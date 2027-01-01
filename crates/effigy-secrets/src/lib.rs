//! Secret vault domain models.
//!
//! This crate owns the storage and redaction types for Effigy's built-in
//! secret vault. It deliberately does not expose CLI behavior or runtime
//! injection. File persistence uses the runtime kernel.

pub mod storage;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::Path;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

pub const VAULT_SCHEMA: &str = "effigy.secrets.vault.v1";
pub const VAULT_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_MAX_UNIX_MODE: u32 = 0o600;
pub const DEFAULT_KDF: &str = "argon2id";
pub const DEFAULT_CIPHER: &str = "xchacha20poly1305";
pub const DEFAULT_SALT_LEN: usize = 32;
pub const XCHACHA20POLY1305_NONCE_LEN: usize = 24;
pub const VAULT_KEY_LEN: usize = 32;
pub const LOCAL_DEV_KEY_SUFFIX: &str = ".local-dev-key";
pub const LOCAL_UNLOCK_SUFFIX: &str = ".local-unlock";
const LOCAL_UNLOCK_SCHEMA: &str = "effigy.secrets.local-unlock.v1";
pub const ARGON2_M_COST_KIB: u32 = 19_456;
pub const ARGON2_T_COST: u32 = 2;
pub const ARGON2_P_COST: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum VaultFileError {
    #[error("failed to parse vault document: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported vault schema `{actual}` (expected `{expected}`)")]
    UnsupportedSchema {
        expected: &'static str,
        actual: String,
    },
    #[error("unsupported vault schema version `{actual}` (expected `{expected}`)")]
    UnsupportedSchemaVersion { expected: u32, actual: u32 },
    #[error("vault ciphertext is empty")]
    EmptyCiphertext,
    #[error("vault salt is empty")]
    EmptySalt,
    #[error("vault nonce is empty")]
    EmptyNonce,
    #[error("unsupported vault kdf `{actual}` (expected `{expected}`)")]
    UnsupportedKdf {
        expected: &'static str,
        actual: String,
    },
    #[error("unsupported vault cipher `{actual}` (expected `{expected}`)")]
    UnsupportedCipher {
        expected: &'static str,
        actual: String,
    },
    #[error("invalid vault nonce length `{actual}` (expected `{expected}`)")]
    InvalidNonceLength { expected: usize, actual: usize },
    #[error("invalid local-dev unlock key length `{actual}` (expected `{expected}`)")]
    InvalidLocalDevKeyLength { expected: usize, actual: usize },
    #[error("vault has no local-dev encrypted payload")]
    MissingLocalDevPayload,
    #[error("failed to derive vault key")]
    KeyDerivation,
    #[error("failed to encrypt vault payload")]
    Encrypt,
    #[error("failed to decrypt vault payload")]
    Decrypt,
    #[error("failed to obtain operating-system randomness")]
    Randomness,
    #[error("failed to decode vault payload: {0}")]
    PayloadJson(serde_json::Error),
    #[error("failed to read local unlock state: {0}")]
    LocalUnlockIo(#[source] std::io::Error),
    #[error("local unlock state has unsafe permissions")]
    UnsafeLocalUnlockPermissions,
    #[error("invalid local unlock credential")]
    InvalidLocalUnlockCredential,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultEnvelope {
    pub schema: String,
    pub schema_version: u32,
    pub algorithms: VaultAlgorithms,
    pub kdf: VaultKdf,
    pub cipher: VaultCipher,
    pub payload: EncryptedVaultPayload,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_dev: Option<VaultLocalDevPayload>,
}

impl VaultEnvelope {
    pub fn new(
        algorithms: VaultAlgorithms,
        kdf: VaultKdf,
        cipher: VaultCipher,
        payload: EncryptedVaultPayload,
    ) -> Self {
        Self {
            schema: VAULT_SCHEMA.to_owned(),
            schema_version: VAULT_SCHEMA_VERSION,
            algorithms,
            kdf,
            cipher,
            payload,
            local_dev: None,
        }
    }

    pub fn from_json(input: &str) -> Result<Self, VaultFileError> {
        let envelope: Self = serde_json::from_str(input)?;
        envelope.validate()?;
        Ok(envelope)
    }

    pub fn to_json_pretty(&self) -> Result<String, VaultFileError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    /// Whether this envelope carries a local-dev payload. When it does and
    /// the adjacent local-dev key file is absent, the vault is locked until an
    /// explicit `effigy secrets unlock`.
    pub fn has_local_dev_payload(&self) -> bool {
        self.local_dev.is_some()
    }

    pub fn validate(&self) -> Result<(), VaultFileError> {
        if self.schema != VAULT_SCHEMA {
            return Err(VaultFileError::UnsupportedSchema {
                expected: VAULT_SCHEMA,
                actual: self.schema.clone(),
            });
        }
        if self.schema_version != VAULT_SCHEMA_VERSION {
            return Err(VaultFileError::UnsupportedSchemaVersion {
                expected: VAULT_SCHEMA_VERSION,
                actual: self.schema_version,
            });
        }
        if self.kdf.salt.is_empty() {
            return Err(VaultFileError::EmptySalt);
        }
        if self.cipher.nonce.is_empty() {
            return Err(VaultFileError::EmptyNonce);
        }
        if self.payload.ciphertext.is_empty() {
            return Err(VaultFileError::EmptyCiphertext);
        }
        if self.algorithms.kdf != DEFAULT_KDF || self.kdf.name != DEFAULT_KDF {
            return Err(VaultFileError::UnsupportedKdf {
                expected: DEFAULT_KDF,
                actual: self.kdf.name.clone(),
            });
        }
        if self.algorithms.cipher != DEFAULT_CIPHER || self.cipher.name != DEFAULT_CIPHER {
            return Err(VaultFileError::UnsupportedCipher {
                expected: DEFAULT_CIPHER,
                actual: self.cipher.name.clone(),
            });
        }
        if self.cipher.nonce.len() != XCHACHA20POLY1305_NONCE_LEN {
            return Err(VaultFileError::InvalidNonceLength {
                expected: XCHACHA20POLY1305_NONCE_LEN,
                actual: self.cipher.nonce.len(),
            });
        }
        if let Some(local_dev) = &self.local_dev {
            if local_dev.cipher.name != DEFAULT_CIPHER {
                return Err(VaultFileError::UnsupportedCipher {
                    expected: DEFAULT_CIPHER,
                    actual: local_dev.cipher.name.clone(),
                });
            }
            if local_dev.cipher.nonce.len() != XCHACHA20POLY1305_NONCE_LEN {
                return Err(VaultFileError::InvalidNonceLength {
                    expected: XCHACHA20POLY1305_NONCE_LEN,
                    actual: local_dev.cipher.nonce.len(),
                });
            }
            if local_dev.payload.ciphertext.is_empty() {
                return Err(VaultFileError::EmptyCiphertext);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultAlgorithms {
    pub kdf: String,
    pub cipher: String,
}

impl VaultAlgorithms {
    pub fn new(kdf: impl Into<String>, cipher: impl Into<String>) -> Self {
        Self {
            kdf: kdf.into(),
            cipher: cipher.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultKdf {
    pub name: String,
    #[serde(default)]
    pub params: BTreeMap<String, serde_json::Value>,
    pub salt: Vec<u8>,
}

impl VaultKdf {
    pub fn new(name: impl Into<String>, salt: Vec<u8>) -> Self {
        Self {
            name: name.into(),
            params: BTreeMap::new(),
            salt,
        }
    }

    pub fn argon2id_default(salt: Vec<u8>) -> Self {
        let mut params = BTreeMap::new();
        params.insert(
            "m_cost_kib".to_owned(),
            serde_json::Value::from(ARGON2_M_COST_KIB),
        );
        params.insert("t_cost".to_owned(), serde_json::Value::from(ARGON2_T_COST));
        params.insert("p_cost".to_owned(), serde_json::Value::from(ARGON2_P_COST));
        Self {
            name: DEFAULT_KDF.to_owned(),
            params,
            salt,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultCipher {
    pub name: String,
    pub nonce: Vec<u8>,
}

impl VaultCipher {
    pub fn new(name: impl Into<String>, nonce: Vec<u8>) -> Self {
        Self {
            name: name.into(),
            nonce,
        }
    }

    pub fn xchacha20poly1305(nonce: Vec<u8>) -> Self {
        Self {
            name: DEFAULT_CIPHER.to_owned(),
            nonce,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedVaultPayload {
    pub ciphertext: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultLocalDevPayload {
    pub cipher: VaultCipher,
    pub payload: EncryptedVaultPayload,
}

#[derive(Clone, PartialEq, Eq)]
pub struct LocalDevUnlockKey {
    inner: Zeroizing<Vec<u8>>,
}

impl LocalDevUnlockKey {
    pub fn generate() -> Result<Self, VaultFileError> {
        let mut bytes = vec![0; VAULT_KEY_LEN];
        getrandom::fill(&mut bytes).map_err(|_| VaultFileError::Randomness)?;
        Ok(Self {
            inner: Zeroizing::new(bytes),
        })
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, VaultFileError> {
        if bytes.len() != VAULT_KEY_LEN {
            return Err(VaultFileError::InvalidLocalDevKeyLength {
                expected: VAULT_KEY_LEN,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            inner: Zeroizing::new(bytes),
        })
    }

    pub fn expose(&self) -> &[u8] {
        &self.inner
    }
}

impl fmt::Debug for LocalDevUnlockKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalDevUnlockKey([REDACTED])")
    }
}

pub fn local_dev_unlock_key_path(vault_path: &Path) -> std::path::PathBuf {
    let mut path = vault_path.as_os_str().to_os_string();
    path.push(LOCAL_DEV_KEY_SUFFIX);
    path.into()
}

pub fn local_unlock_credential_path(vault_path: &Path) -> std::path::PathBuf {
    let mut path = vault_path.as_os_str().to_os_string();
    path.push(LOCAL_UNLOCK_SUFFIX);
    path.into()
}

#[derive(Serialize, Deserialize)]
struct LocalUnlockCredential {
    schema: String,
    nonce: Vec<u8>,
    ciphertext: Vec<u8>,
}

pub fn seal_local_unlock_passphrase(
    key: &LocalDevUnlockKey,
    passphrase: &str,
) -> Result<Vec<u8>, VaultFileError> {
    let mut nonce = vec![0; XCHACHA20POLY1305_NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|_| VaultFileError::Randomness)?;
    let cipher = XChaCha20Poly1305::new(&local_dev_aead_key(key)?);
    let xnonce = <&XNonce>::try_from(nonce.as_slice())
        .map_err(|_| VaultFileError::InvalidLocalUnlockCredential)?;
    let ciphertext = cipher
        .encrypt(xnonce, passphrase.as_bytes())
        .map_err(|_| VaultFileError::Encrypt)?;
    serde_json::to_vec(&LocalUnlockCredential {
        schema: LOCAL_UNLOCK_SCHEMA.to_owned(),
        nonce,
        ciphertext,
    })
    .map_err(VaultFileError::Json)
}

#[cfg(unix)]
fn read_local_unlock_credential(path: &Path) -> Result<Option<Vec<u8>>, VaultFileError> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    let mut file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(VaultFileError::UnsafeLocalUnlockPermissions);
        }
        Err(error) => return Err(VaultFileError::LocalUnlockIo(error)),
    };
    let metadata = file.metadata().map_err(VaultFileError::LocalUnlockIo)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let owner = unsafe { libc::geteuid() };
    let mode = metadata.permissions().mode() & 0o777;
    if !metadata.is_file() || metadata.uid() != owner || mode & !DEFAULT_MAX_UNIX_MODE != 0 {
        return Err(VaultFileError::UnsafeLocalUnlockPermissions);
    }
    let mut raw = Vec::new();
    file.read_to_end(&mut raw)
        .map_err(VaultFileError::LocalUnlockIo)?;
    Ok(Some(raw))
}

#[cfg(not(unix))]
fn read_local_unlock_credential(path: &Path) -> Result<Option<Vec<u8>>, VaultFileError> {
    match fs::read(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(VaultFileError::LocalUnlockIo(error)),
    }
}

pub fn read_local_unlock_passphrase(
    vault_path: &Path,
) -> Result<Option<SecretValue>, VaultFileError> {
    let credential_path = local_unlock_credential_path(vault_path);
    let raw = match read_local_unlock_credential(&credential_path)? {
        Some(raw) => raw,
        None => return Ok(None),
    };
    let key_path = local_dev_unlock_key_path(vault_path);
    match fs::symlink_metadata(&key_path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // A vault with a local-dev payload and no key file was locked (e.g.
            // the operator deleted only the key file by hand). A leftover
            // `.local-unlock` credential cannot open it and must not turn the
            // locked state into an I/O error before prompting or reporting.
            if matches!(
                crate::storage::read_envelope(vault_path),
                Ok(envelope) if envelope.has_local_dev_payload()
            ) {
                return Ok(None);
            }
            return Err(VaultFileError::LocalUnlockIo(error));
        }
        Err(error) => return Err(VaultFileError::LocalUnlockIo(error)),
    }
    match inspect_vault_permissions(&key_path).map_err(VaultFileError::LocalUnlockIo)? {
        VaultPermissionStatus::Safe | VaultPermissionStatus::UnsupportedPlatform => {}
        VaultPermissionStatus::Unsafe { .. } => {
            return Err(VaultFileError::UnsafeLocalUnlockPermissions);
        }
    }
    let key =
        LocalDevUnlockKey::from_bytes(fs::read(&key_path).map_err(VaultFileError::LocalUnlockIo)?)?;
    let credential: LocalUnlockCredential = serde_json::from_slice(&raw)?;
    if credential.schema != LOCAL_UNLOCK_SCHEMA
        || credential.nonce.len() != XCHACHA20POLY1305_NONCE_LEN
    {
        return Err(VaultFileError::InvalidLocalUnlockCredential);
    }
    let cipher = XChaCha20Poly1305::new(&local_dev_aead_key(&key)?);
    let nonce = <&XNonce>::try_from(credential.nonce.as_slice())
        .map_err(|_| VaultFileError::InvalidLocalUnlockCredential)?;
    let plaintext = cipher
        .decrypt(nonce, credential.ciphertext.as_ref())
        .map_err(|_| VaultFileError::Decrypt)?;
    let passphrase =
        String::from_utf8(plaintext).map_err(|_| VaultFileError::InvalidLocalUnlockCredential)?;
    Ok(Some(SecretValue::new(passphrase)))
}

impl EncryptedVaultPayload {
    pub fn new(ciphertext: Vec<u8>) -> Self {
        Self { ciphertext }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue {
    inner: Zeroizing<String>,
}

impl SecretValue {
    pub fn new(value: impl Into<String>) -> Self {
        Self {
            inner: Zeroizing::new(value.into()),
        }
    }

    pub fn expose(&self) -> &str {
        &self.inner
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue([REDACTED])")
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Serialize for SecretValue {
    /// Serializes as `[REDACTED]`, never the plaintext.
    ///
    /// This is deliberate: a `SecretValue` reachable through a generic
    /// `serde_json::to_string`/`to_vec` of some enclosing struct (logs, JSON
    /// output, debug dumps) must not leak the secret. The only place that needs
    /// the real bytes serialized — the encrypted vault payload — opts in
    /// explicitly via [`secret_plaintext_serde`] on `VaultSecretRecord::value`.
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str("[REDACTED]")
    }
}

/// Explicit plaintext (de)serialization for a `SecretValue`.
///
/// Used **only** by the vault payload, where the real secret bytes must be
/// serialized so they can be encrypted. Every other serialization of a
/// `SecretValue` goes through its redacting [`Serialize`] impl, so a secret can
/// only reach serialized output through this deliberate, vault-internal path.
pub(crate) mod secret_plaintext_serde {
    use super::SecretValue;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(value: &SecretValue, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(value.expose())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<SecretValue, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer).map(SecretValue::new)
    }
}

impl<'de> Deserialize<'de> for SecretValue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer).map(Self::new)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultPlaintextPayload {
    pub records: BTreeMap<String, VaultSecretRecord>,
}

impl VaultPlaintextPayload {
    pub fn empty() -> Self {
        Self {
            records: BTreeMap::new(),
        }
    }

    pub fn encrypt_with_passphrase(
        &self,
        passphrase: &str,
    ) -> Result<VaultEnvelope, VaultFileError> {
        let mut salt = vec![0; DEFAULT_SALT_LEN];
        getrandom::fill(&mut salt).map_err(|_| VaultFileError::Randomness)?;
        let mut nonce = vec![0; XCHACHA20POLY1305_NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| VaultFileError::Randomness)?;
        self.encrypt_with_material(passphrase, salt, nonce)
    }

    pub fn encrypt_with_material(
        &self,
        passphrase: &str,
        salt: Vec<u8>,
        nonce: Vec<u8>,
    ) -> Result<VaultEnvelope, VaultFileError> {
        let kdf = VaultKdf::argon2id_default(salt);
        let cipher = VaultCipher::xchacha20poly1305(nonce);
        let key = derive_vault_key(passphrase, &kdf)?;
        let plaintext =
            Zeroizing::new(serde_json::to_vec(self).map_err(VaultFileError::PayloadJson)?);
        let nonce = xnonce_from_cipher(&cipher)?;
        let key = Key::from(*key);
        let aead = XChaCha20Poly1305::new(&key);
        let ciphertext = aead
            .encrypt(nonce, plaintext.as_slice())
            .map_err(|_| VaultFileError::Encrypt)?;
        Ok(VaultEnvelope::new(
            VaultAlgorithms::new(DEFAULT_KDF, DEFAULT_CIPHER),
            kdf,
            cipher,
            EncryptedVaultPayload::new(ciphertext),
        ))
    }

    pub fn encrypt_with_passphrase_and_local_dev_key(
        &self,
        passphrase: &str,
        local_dev_key: &LocalDevUnlockKey,
    ) -> Result<VaultEnvelope, VaultFileError> {
        let mut envelope = self.encrypt_with_passphrase(passphrase)?;
        let mut nonce = vec![0; XCHACHA20POLY1305_NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|_| VaultFileError::Randomness)?;
        let cipher = VaultCipher::xchacha20poly1305(nonce);
        let plaintext =
            Zeroizing::new(serde_json::to_vec(self).map_err(VaultFileError::PayloadJson)?);
        let encrypted = encrypt_with_local_dev_key(plaintext.as_slice(), &cipher, local_dev_key)?;
        envelope.local_dev = Some(VaultLocalDevPayload {
            cipher,
            payload: EncryptedVaultPayload::new(encrypted),
        });
        Ok(envelope)
    }
}

impl VaultEnvelope {
    pub fn decrypt_with_passphrase(
        &self,
        passphrase: &str,
    ) -> Result<VaultPlaintextPayload, VaultFileError> {
        self.validate()?;
        let key = derive_vault_key(passphrase, &self.kdf)?;
        let nonce = xnonce_from_cipher(&self.cipher)?;
        let key = Key::from(*key);
        let aead = XChaCha20Poly1305::new(&key);
        let plaintext = Zeroizing::new(
            aead.decrypt(nonce, self.payload.ciphertext.as_ref())
                .map_err(|_| VaultFileError::Decrypt)?,
        );
        serde_json::from_slice(plaintext.as_slice()).map_err(VaultFileError::PayloadJson)
    }

    pub fn decrypt_with_local_dev_key(
        &self,
        local_dev_key: &LocalDevUnlockKey,
    ) -> Result<VaultPlaintextPayload, VaultFileError> {
        self.validate()?;
        let local_dev = self
            .local_dev
            .as_ref()
            .ok_or(VaultFileError::MissingLocalDevPayload)?;
        let nonce = xnonce_from_cipher(&local_dev.cipher)?;
        let key = local_dev_aead_key(local_dev_key)?;
        let aead = XChaCha20Poly1305::new(&key);
        let plaintext = Zeroizing::new(
            aead.decrypt(nonce, local_dev.payload.ciphertext.as_ref())
                .map_err(|_| VaultFileError::Decrypt)?,
        );
        serde_json::from_slice(plaintext.as_slice()).map_err(VaultFileError::PayloadJson)
    }
}

fn encrypt_with_local_dev_key(
    plaintext: &[u8],
    cipher: &VaultCipher,
    local_dev_key: &LocalDevUnlockKey,
) -> Result<Vec<u8>, VaultFileError> {
    let nonce = xnonce_from_cipher(cipher)?;
    let key = local_dev_aead_key(local_dev_key)?;
    let aead = XChaCha20Poly1305::new(&key);
    aead.encrypt(nonce, plaintext)
        .map_err(|_| VaultFileError::Encrypt)
}

fn local_dev_aead_key(local_dev_key: &LocalDevUnlockKey) -> Result<Key, VaultFileError> {
    let bytes: &[u8; VAULT_KEY_LEN] = local_dev_key.expose().try_into().map_err(|_| {
        VaultFileError::InvalidLocalDevKeyLength {
            expected: VAULT_KEY_LEN,
            actual: local_dev_key.expose().len(),
        }
    })?;
    Ok(Key::from(*bytes))
}

fn derive_vault_key(
    passphrase: &str,
    kdf: &VaultKdf,
) -> Result<Zeroizing<[u8; VAULT_KEY_LEN]>, VaultFileError> {
    if kdf.name != DEFAULT_KDF {
        return Err(VaultFileError::UnsupportedKdf {
            expected: DEFAULT_KDF,
            actual: kdf.name.clone(),
        });
    }
    if kdf.salt.is_empty() {
        return Err(VaultFileError::EmptySalt);
    }
    let params = Params::new(
        ARGON2_M_COST_KIB,
        ARGON2_T_COST,
        ARGON2_P_COST,
        Some(VAULT_KEY_LEN),
    )
    .map_err(|_| VaultFileError::KeyDerivation)?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0_u8; VAULT_KEY_LEN]);
    argon2
        .hash_password_into(passphrase.as_bytes(), &kdf.salt, &mut key[..])
        .map_err(|_| VaultFileError::KeyDerivation)?;
    Ok(key)
}

fn xnonce_from_cipher(cipher: &VaultCipher) -> Result<&XNonce, VaultFileError> {
    if cipher.name != DEFAULT_CIPHER {
        return Err(VaultFileError::UnsupportedCipher {
            expected: DEFAULT_CIPHER,
            actual: cipher.name.clone(),
        });
    }
    <&XNonce>::try_from(cipher.nonce.as_slice()).map_err(|_| VaultFileError::InvalidNonceLength {
        expected: XCHACHA20POLY1305_NONCE_LEN,
        actual: cipher.nonce.len(),
    })
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultSecretRecord {
    #[serde(with = "secret_plaintext_serde")]
    pub value: SecretValue,
}

impl VaultSecretRecord {
    pub fn new(value: SecretValue) -> Self {
        Self { value }
    }
}

impl fmt::Debug for VaultSecretRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultSecretRecord")
            .field("value", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VaultPermissionStatus {
    Safe,
    Unsafe { mode: u32, max_mode: u32 },
    UnsupportedPlatform,
}

impl VaultPermissionStatus {
    pub fn is_safe(&self) -> bool {
        matches!(self, Self::Safe | Self::UnsupportedPlatform)
    }
}

#[cfg(unix)]
pub fn inspect_vault_permissions(path: &Path) -> std::io::Result<VaultPermissionStatus> {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(path)?.permissions().mode() & 0o777;
    if mode & !DEFAULT_MAX_UNIX_MODE == 0 {
        Ok(VaultPermissionStatus::Safe)
    } else {
        Ok(VaultPermissionStatus::Unsafe {
            mode,
            max_mode: DEFAULT_MAX_UNIX_MODE,
        })
    }
}

#[cfg(not(unix))]
pub fn inspect_vault_permissions(_path: &Path) -> std::io::Result<VaultPermissionStatus> {
    Ok(VaultPermissionStatus::UnsupportedPlatform)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope_fixture() -> VaultEnvelope {
        VaultEnvelope::new(
            VaultAlgorithms::new(DEFAULT_KDF, DEFAULT_CIPHER),
            VaultKdf::argon2id_default(vec![1, 2, 3, 4]),
            VaultCipher::xchacha20poly1305(vec![5; XCHACHA20POLY1305_NONCE_LEN]),
            EncryptedVaultPayload::new(vec![8, 9, 10]),
        )
    }

    #[test]
    fn vault_envelope_round_trips_through_json() {
        let envelope = envelope_fixture();
        let json = envelope.to_json_pretty().expect("serialize");
        let parsed = VaultEnvelope::from_json(&json).expect("parse");
        assert_eq!(parsed, envelope);
    }

    #[test]
    fn vault_envelope_rejects_wrong_schema() {
        let mut envelope = envelope_fixture();
        envelope.schema = "wrong.schema".to_owned();
        let json = envelope.to_json_pretty().expect("serialize");
        let error = VaultEnvelope::from_json(&json).expect_err("schema should fail");
        assert_eq!(
            error.to_string(),
            "unsupported vault schema `wrong.schema` (expected `effigy.secrets.vault.v1`)"
        );
    }

    #[test]
    fn vault_envelope_rejects_unsupported_schema_version() {
        // The documented forward-compat gate: a vault written by a newer
        // schema must refuse at parse with the exact version diagnostic,
        // never attempt a decrypt it cannot name.
        let mut envelope = envelope_fixture();
        envelope.schema_version = 2;
        let json = envelope.to_json_pretty().expect("serialize");
        let error = VaultEnvelope::from_json(&json).expect_err("version should fail");
        assert_eq!(
            error.to_string(),
            "unsupported vault schema version `2` (expected `1`)"
        );
    }

    #[test]
    fn vault_envelope_rejects_empty_ciphertext() {
        let mut envelope = envelope_fixture();
        envelope.payload.ciphertext.clear();
        let error = envelope.validate().expect_err("ciphertext should fail");
        assert_eq!(error.to_string(), "vault ciphertext is empty");
    }

    #[test]
    fn vault_envelope_rejects_unsupported_kdf_metadata() {
        // Both header fields that name the KDF must agree with the one
        // supported algorithm; algorithm confusion refuses at parse. The
        // refusal reports the actual `kdf.name` field, so the algorithms
        // header mismatch below shows the supported name in the message.
        let mut envelope = envelope_fixture();
        envelope.kdf.name = "pbkdf2".to_owned();
        let error = envelope.validate().expect_err("kdf name should fail");
        assert_eq!(
            error.to_string(),
            "unsupported vault kdf `pbkdf2` (expected `argon2id`)"
        );

        let mut envelope = envelope_fixture();
        envelope.algorithms.kdf = "pbkdf2".to_owned();
        let error = envelope.validate().expect_err("algorithms kdf should fail");
        assert_eq!(
            error.to_string(),
            "unsupported vault kdf `argon2id` (expected `argon2id`)"
        );
    }

    #[test]
    fn vault_envelope_rejects_empty_salt() {
        // An empty KDF salt is a cryptographic degeneracy (same passphrase
        // plus empty salt derives the same key everywhere): refuse it.
        let mut envelope = envelope_fixture();
        envelope.kdf.salt.clear();
        let error = envelope.validate().expect_err("empty salt should fail");
        assert_eq!(error.to_string(), "vault salt is empty");
    }

    #[test]
    fn vault_envelope_rejects_wrong_nonce_length() {
        // The AEAD nonce must be exactly 24 bytes; degenerate lengths refuse
        // with their own diagnostics at parse, not inside a decrypt.
        let mut envelope = envelope_fixture();
        envelope.cipher.nonce.clear();
        let error = envelope.validate().expect_err("empty nonce should fail");
        assert_eq!(error.to_string(), "vault nonce is empty");

        let mut envelope = envelope_fixture();
        envelope.cipher.nonce = vec![5; 16];
        let error = envelope.validate().expect_err("short nonce should fail");
        assert_eq!(
            error.to_string(),
            "invalid vault nonce length `16` (expected `24`)"
        );
    }

    #[test]
    fn secret_values_redact_display_and_debug() {
        let secret = SecretValue::new("postgres://secret-value");
        assert_eq!(secret.to_string(), "[REDACTED]");
        assert_eq!(format!("{secret:?}"), "SecretValue([REDACTED])");
        assert_eq!(secret.expose(), "postgres://secret-value");
    }

    #[test]
    fn vault_record_debug_redacts_value() {
        let record = VaultSecretRecord::new(SecretValue::new("hunter2"));
        let debug = format!("{record:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("hunter2"));
    }

    #[test]
    fn secret_value_serialize_redacts_plaintext() {
        let secret = SecretValue::new("sk-live-do-not-leak");
        let json = serde_json::to_string(&secret).expect("serialize");
        assert_eq!(json, "\"[REDACTED]\"");
        assert!(!json.contains("sk-live-do-not-leak"));
    }

    #[test]
    fn enclosing_struct_serialize_does_not_leak_secret() {
        // A struct that derives Serialize and happens to hold a SecretValue —
        // the exact accidental-egress shape the redacting impl guards against.
        #[derive(Serialize)]
        struct Diagnostic {
            name: String,
            token: SecretValue,
        }

        let payload = Diagnostic {
            name: "api".to_owned(),
            token: SecretValue::new("sk-live-do-not-leak"),
        };
        let json = serde_json::to_string(&payload).expect("serialize");
        assert!(json.contains("[REDACTED]"));
        assert!(
            !json.contains("sk-live-do-not-leak"),
            "generic serialization must not emit plaintext: {json}"
        );
    }

    #[test]
    fn vault_secret_record_serializes_plaintext_for_encryption() {
        // The one deliberate exposure path: the vault payload must serialize the
        // real bytes (so they can be encrypted), via the explicit field serde.
        let record = VaultSecretRecord::new(SecretValue::new("plaintext-for-vault"));
        let json = serde_json::to_string(&record).expect("serialize");
        assert!(
            json.contains("plaintext-for-vault"),
            "vault record must expose plaintext for encryption: {json}"
        );
        let back: VaultSecretRecord = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.value.expose(), "plaintext-for-vault");
    }

    #[test]
    fn vault_payload_encrypts_and_decrypts_with_correct_passphrase() {
        let mut payload = VaultPlaintextPayload::empty();
        payload.records.insert(
            "database_url".to_owned(),
            VaultSecretRecord::new(SecretValue::new("postgres://secret-value")),
        );

        let mut envelope = payload
            .encrypt_with_material(
                "correct horse battery staple",
                vec![42; DEFAULT_SALT_LEN],
                vec![7; XCHACHA20POLY1305_NONCE_LEN],
            )
            .expect("encrypt");
        // Fixed v0.13.0 / argon2 0.5.3 vector. Reuse its ciphertext to
        // check that a vault written before the upgrade still opens.
        assert_eq!(
            *derive_vault_key("correct horse battery staple", &envelope.kdf).expect("derive"),
            [
                0x9a, 0xe3, 0x66, 0xcc, 0x91, 0xb4, 0x7b, 0xa2, 0x59, 0x8b, 0x19, 0x14, 0x00, 0x35,
                0xcd, 0xe0, 0xe8, 0x6a, 0x49, 0xdc, 0x71, 0x98, 0x11, 0x96, 0x59, 0x43, 0xb1, 0x6e,
                0xb2, 0xc8, 0x59, 0x8d,
            ]
        );
        let old_ciphertext = vec![
            251, 114, 83, 167, 232, 137, 224, 105, 97, 227, 249, 226, 189, 148, 135, 31, 197, 240,
            150, 134, 234, 167, 171, 98, 103, 177, 144, 40, 174, 229, 133, 147, 14, 181, 176, 226,
            239, 125, 130, 114, 61, 133, 115, 246, 182, 236, 1, 165, 137, 80, 81, 69, 25, 7, 21,
            13, 180, 55, 87, 0, 61, 110, 247, 31, 110, 150, 178, 24, 53, 206, 242, 62, 56, 211,
            244, 211, 46, 51, 128, 191,
        ];
        assert_eq!(envelope.payload.ciphertext, old_ciphertext);
        envelope.payload.ciphertext = old_ciphertext;
        let decrypted = envelope
            .decrypt_with_passphrase("correct horse battery staple")
            .expect("decrypt");

        assert_eq!(
            decrypted
                .records
                .get("database_url")
                .expect("record")
                .value
                .expose(),
            "postgres://secret-value"
        );
        assert_ne!(
            envelope.payload.ciphertext,
            serde_json::to_vec(&payload).expect("plaintext json")
        );
    }

    #[test]
    fn vault_payload_rejects_wrong_passphrase_without_plaintext() {
        let mut payload = VaultPlaintextPayload::empty();
        payload.records.insert(
            "api_key".to_owned(),
            VaultSecretRecord::new(SecretValue::new("sk-live-secret")),
        );
        let envelope = payload
            .encrypt_with_material(
                "right passphrase",
                vec![11; DEFAULT_SALT_LEN],
                vec![12; XCHACHA20POLY1305_NONCE_LEN],
            )
            .expect("encrypt");

        let error = envelope
            .decrypt_with_passphrase("wrong passphrase")
            .expect_err("wrong passphrase should fail");

        assert_eq!(error.to_string(), "failed to decrypt vault payload");
        assert!(!error.to_string().contains("sk-live-secret"));
    }

    #[test]
    fn vault_payload_supports_separate_local_dev_unlock() {
        let mut payload = VaultPlaintextPayload::empty();
        payload.records.insert(
            "api_key".to_owned(),
            VaultSecretRecord::new(SecretValue::new("sk-local-dev")),
        );
        let local_dev_key = LocalDevUnlockKey::generate().expect("generate local-dev key");
        let envelope = payload
            .encrypt_with_passphrase_and_local_dev_key("vault-passphrase", &local_dev_key)
            .expect("encrypt");

        let decrypted = envelope
            .decrypt_with_local_dev_key(&local_dev_key)
            .expect("decrypt with local-dev key");

        assert_eq!(decrypted.records["api_key"].value.expose(), "sk-local-dev");
        assert!(envelope
            .decrypt_with_passphrase("wrong-passphrase")
            .is_err());
    }

    #[test]
    fn passphrase_only_vault_has_no_local_dev_unlock() {
        let envelope = VaultPlaintextPayload::empty()
            .encrypt_with_passphrase("vault-passphrase")
            .expect("encrypt");
        let local_dev_key = LocalDevUnlockKey::generate().expect("generate local-dev key");

        let error = envelope
            .decrypt_with_local_dev_key(&local_dev_key)
            .expect_err("legacy vault should need upgrade");

        assert_eq!(
            error.to_string(),
            "vault has no local-dev encrypted payload"
        );
    }

    #[test]
    fn vault_envelope_rejects_tampered_local_dev_payload() {
        // The convenience-unlock wrap must meet the same structural
        // strictness as the main payload: cipher name, nonce length and
        // ciphertext presence are all validated before a decrypt is tried.
        let key = LocalDevUnlockKey::generate().expect("generate local-dev key");
        let base = VaultPlaintextPayload::empty()
            .encrypt_with_passphrase_and_local_dev_key("vault-passphrase", &key)
            .expect("encrypt");

        let mut envelope = base.clone();
        envelope
            .local_dev
            .as_mut()
            .expect("local-dev block")
            .cipher
            .name = "rot13".to_owned();
        let error = envelope
            .validate()
            .expect_err("local-dev cipher should fail");
        assert_eq!(
            error.to_string(),
            "unsupported vault cipher `rot13` (expected `xchacha20poly1305`)"
        );

        let mut envelope = base.clone();
        envelope
            .local_dev
            .as_mut()
            .expect("local-dev block")
            .cipher
            .nonce = vec![5; 8];
        // The validate() arm is the discriminating assertion: the unlock
        // path re-derives the identical diagnostic from xnonce_from_cipher,
        // so only this assertion fails if the local_dev nonce check alone
        // is dropped.
        let error = envelope
            .validate()
            .expect_err("local-dev nonce length should fail");
        assert_eq!(
            error.to_string(),
            "invalid vault nonce length `8` (expected `24`)"
        );
        // Through the unlock path itself: decrypt_with_local_dev_key
        // validates the wrap before touching the AEAD.
        let error = envelope
            .decrypt_with_local_dev_key(&key)
            .expect_err("local-dev nonce length should fail");
        assert_eq!(
            error.to_string(),
            "invalid vault nonce length `8` (expected `24`)"
        );

        let mut envelope = base.clone();
        envelope
            .local_dev
            .as_mut()
            .expect("local-dev block")
            .payload
            .ciphertext
            .clear();
        let error = envelope
            .validate()
            .expect_err("local-dev ciphertext should fail");
        assert_eq!(error.to_string(), "vault ciphertext is empty");
    }

    #[cfg(unix)]
    #[test]
    fn local_unlock_credential_rejects_symlink_and_broad_mode_before_reading() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = tempfile::tempdir().expect("tempdir");
        let vault_path = root.path().join("local.vault");
        let key = LocalDevUnlockKey::generate().expect("key");
        let key_path = local_dev_unlock_key_path(&vault_path);
        let credential_path = local_unlock_credential_path(&vault_path);
        fs::write(&key_path, key.expose()).expect("key file");
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).expect("key mode");

        let sealed = seal_local_unlock_passphrase(&key, "vault-passphrase").expect("seal");
        let target = root.path().join("real-unlock");
        fs::write(&target, &sealed).expect("target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).expect("target mode");
        symlink(&target, &credential_path).expect("symlink");
        assert!(matches!(
            read_local_unlock_passphrase(&vault_path),
            Err(VaultFileError::UnsafeLocalUnlockPermissions)
        ));

        fs::remove_file(&credential_path).expect("remove symlink");
        fs::write(&credential_path, &sealed).expect("credential");
        fs::set_permissions(&credential_path, fs::Permissions::from_mode(0o640))
            .expect("broad mode");
        assert!(matches!(
            read_local_unlock_passphrase(&vault_path),
            Err(VaultFileError::UnsafeLocalUnlockPermissions)
        ));
    }

    #[test]
    fn local_unlock_credential_requires_matching_key_and_private_files() {
        let root = tempfile::tempdir().expect("tempdir");
        let vault_path = root.path().join("local.vault");
        let key = LocalDevUnlockKey::generate().expect("key");
        let key_path = local_dev_unlock_key_path(&vault_path);
        let credential_path = local_unlock_credential_path(&vault_path);
        fs::write(&key_path, key.expose()).expect("key file");
        fs::write(
            &credential_path,
            seal_local_unlock_passphrase(&key, "vault-passphrase").expect("seal"),
        )
        .expect("credential file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600)).expect("key mode");
            fs::set_permissions(&credential_path, fs::Permissions::from_mode(0o600))
                .expect("credential mode");
        }
        assert_eq!(
            read_local_unlock_passphrase(&vault_path)
                .expect("read credential")
                .expect("present")
                .expose(),
            "vault-passphrase"
        );
        fs::write(
            &key_path,
            LocalDevUnlockKey::generate().expect("other key").expose(),
        )
        .expect("replace key");
        assert!(read_local_unlock_passphrase(&vault_path).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::write(&key_path, key.expose()).expect("restore key");
            fs::set_permissions(&credential_path, fs::Permissions::from_mode(0o644))
                .expect("make credential unsafe");
            assert!(matches!(
                read_local_unlock_passphrase(&vault_path),
                Err(VaultFileError::UnsafeLocalUnlockPermissions)
            ));
            fs::set_permissions(&credential_path, fs::Permissions::from_mode(0o600))
                .expect("restore credential mode");
            // The key file itself is the long-lived capability: a
            // group/world-readable key refuses even with a private
            // credential.
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644))
                .expect("make key unsafe");
            assert!(matches!(
                read_local_unlock_passphrase(&vault_path),
                Err(VaultFileError::UnsafeLocalUnlockPermissions)
            ));
        }
    }

    #[test]
    fn local_unlock_without_credential_reads_as_none() {
        let root = tempfile::tempdir().expect("tempdir");
        let vault_path = root.path().join("local.vault");
        // No credential file at all: the vault is simply locked, not in
        // error. Callers treat None as "prompt or refuse", so this branch
        // must stay a None, not a failure.
        assert_eq!(
            read_local_unlock_passphrase(&vault_path).expect("absent credential"),
            None
        );

        // A credential without its key is corrupt state, not an unlock:
        // reading the missing key file fails as I/O, not as permissions.
        let key = LocalDevUnlockKey::generate().expect("key");
        let credential_path = local_unlock_credential_path(&vault_path);
        fs::write(
            &credential_path,
            seal_local_unlock_passphrase(&key, "vault-passphrase").expect("seal"),
        )
        .expect("credential file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&credential_path, fs::Permissions::from_mode(0o600))
                .expect("credential mode");
        }
        assert!(matches!(
            read_local_unlock_passphrase(&vault_path),
            Err(VaultFileError::LocalUnlockIo(_))
        ));
    }

    #[test]
    fn local_unlock_leftover_credential_on_locked_vault_reads_as_none() {
        let root = tempfile::tempdir().expect("tempdir");
        let vault_path = root.path().join("local.vault");
        let key = LocalDevUnlockKey::generate().expect("key");
        let envelope = VaultPlaintextPayload::empty()
            .encrypt_with_passphrase_and_local_dev_key("vault-passphrase", &key)
            .expect("encrypt locked vault");
        fs::write(
            &vault_path,
            envelope.to_json_pretty().expect("serialize locked vault"),
        )
        .expect("write locked vault");

        let credential_path = local_unlock_credential_path(&vault_path);
        fs::write(
            &credential_path,
            seal_local_unlock_passphrase(&key, "vault-passphrase").expect("seal"),
        )
        .expect("credential file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&credential_path, fs::Permissions::from_mode(0o600))
                .expect("credential mode");
        }

        // Key file is absent while the vault carries a local-dev payload:
        // treat the leftover credential as absent so callers prompt/report locked.
        assert_eq!(
            read_local_unlock_passphrase(&vault_path).expect("locked vault ignores stale cred"),
            None
        );

        // A dangling symlink at the key path is still an error, not a lock.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let key_path = local_dev_unlock_key_path(&vault_path);
            symlink(root.path().join("missing-key"), &key_path).expect("dangling key link");
            assert!(matches!(
                read_local_unlock_passphrase(&vault_path),
                Err(VaultFileError::LocalUnlockIo(_))
            ));
        }
    }

    #[test]
    fn vault_payload_rejects_corrupt_ciphertext() {
        let payload = VaultPlaintextPayload::empty();
        let mut envelope = payload
            .encrypt_with_material(
                "passphrase",
                vec![21; DEFAULT_SALT_LEN],
                vec![22; XCHACHA20POLY1305_NONCE_LEN],
            )
            .expect("encrypt");
        envelope.payload.ciphertext[0] ^= 0xff;

        let error = envelope
            .decrypt_with_passphrase("passphrase")
            .expect_err("corrupt payload should fail");

        assert_eq!(error.to_string(), "failed to decrypt vault payload");
    }

    #[test]
    fn vault_payload_rejects_unsupported_cipher() {
        let payload = VaultPlaintextPayload::empty();
        let mut envelope = payload
            .encrypt_with_material(
                "passphrase",
                vec![31; DEFAULT_SALT_LEN],
                vec![32; XCHACHA20POLY1305_NONCE_LEN],
            )
            .expect("encrypt");
        envelope.cipher.name = "rot13".to_owned();

        let error = envelope
            .decrypt_with_passphrase("passphrase")
            .expect_err("unsupported cipher should fail");

        assert_eq!(
            error.to_string(),
            "unsupported vault cipher `rot13` (expected `xchacha20poly1305`)"
        );

        // The algorithms header must agree with the payload cipher too; the
        // refusal reports the payload's cipher name.
        let mut envelope = envelope_fixture();
        envelope.algorithms.cipher = "rot13".to_owned();
        let error = envelope
            .validate()
            .expect_err("algorithms cipher should fail");
        assert_eq!(
            error.to_string(),
            "unsupported vault cipher `xchacha20poly1305` (expected `xchacha20poly1305`)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn permission_check_flags_group_or_world_bits() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("local.vault");
        fs::write(&path, "{}").expect("write vault");

        let mut permissions = fs::metadata(&path).expect("metadata").permissions();
        permissions.set_mode(0o644);
        fs::set_permissions(&path, permissions).expect("chmod");

        assert_eq!(
            inspect_vault_permissions(&path).expect("inspect"),
            VaultPermissionStatus::Unsafe {
                mode: 0o644,
                max_mode: DEFAULT_MAX_UNIX_MODE,
            }
        );
    }
}
