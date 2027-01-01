use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use effigy_context::external_task_source_isolation_active;
use effigy_manifest::{
    ManifestSecretTarget, ManifestSecretsBackend, ManifestSecretsConfig, TASK_MANIFEST_FILE,
};
use effigy_secrets::{
    inspect_vault_permissions, local_dev_unlock_key_path, read_local_unlock_passphrase,
    LocalDevUnlockKey, SecretValue, VaultPermissionStatus, VaultPlaintextPayload,
    VaultSecretRecord,
};
use rhai::{EvalAltResult, ImmutableString, Map};

use crate::{RhaiHostError, RhaiSecretStore, RhaiSecretTarget};

pub(crate) fn with_rhai_secret_store<T>(store: RhaiSecretStore, run: impl FnOnce() -> T) -> T {
    super::ACTIVE_RHAI_SECRETS.with(|active| {
        let previous = active.replace(Some(store));
        let output = run();
        active.replace(previous);
        output
    })
}

pub(crate) fn rhai_script_consumes_secrets(script: &str) -> bool {
    rhai_code_mentions_secrets_module(script.as_bytes(), 0, false).0
}

/// Scan executable Rhai source for the `secrets` module path, skipping
/// comments and string literals. Interpolated `` `${...}` `` expressions are
/// scanned as code. A longer identifier such as `mysecrets::` does not match.
fn rhai_code_mentions_secrets_module(
    bytes: &[u8],
    mut index: usize,
    stop_on_unmatched_brace: bool,
) -> (bool, usize) {
    let mut brace_depth = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'/') {
            index += 2;
            while index < bytes.len() && bytes[index] != b'\n' {
                index += 1;
            }
            continue;
        }
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index += 2;
            while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                index += 1;
            }
            index = (index + 2).min(bytes.len());
            continue;
        }
        if bytes[index] == b'"' {
            index = skip_rhai_double_quoted(bytes, index);
            continue;
        }
        if bytes[index] == b'`' {
            index += 1;
            while index < bytes.len() {
                if bytes[index] == b'`' {
                    index += 1;
                    break;
                }
                if bytes[index] == b'$' && bytes.get(index + 1) == Some(&b'{') {
                    let (found, next) = rhai_code_mentions_secrets_module(bytes, index + 2, true);
                    if found {
                        return (true, next);
                    }
                    index = next;
                    continue;
                }
                index += 1;
            }
            continue;
        }
        if bytes[index..].starts_with(b"secrets::")
            && (index == 0 || !rhai_ident_continue(bytes[index - 1]))
        {
            return (true, index);
        }
        if stop_on_unmatched_brace {
            match bytes[index] {
                b'{' => brace_depth += 1,
                b'}' if brace_depth == 0 => return (false, index + 1),
                b'}' => brace_depth -= 1,
                _ => {}
            }
        }
        index += 1;
    }
    (false, index)
}

fn rhai_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn skip_rhai_double_quoted(bytes: &[u8], mut index: usize) -> usize {
    index += 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index = (index + 2).min(bytes.len()),
            b'"' => return index + 1,
            _ => index += 1,
        }
    }
    index
}

pub(crate) fn resolve_rhai_secret_store(
    repo_root: &Path,
    secret_targets: &[RhaiSecretTarget],
    consume_secrets: bool,
) -> Result<RhaiSecretStore, RhaiHostError> {
    if external_task_source_isolation_active() {
        return Ok(isolated_rhai_secret_store());
    }
    let manifest_path = repo_root.join(TASK_MANIFEST_FILE);
    if !manifest_path.exists() {
        return Ok(RhaiSecretStore::default());
    }
    let manifest = effigy_manifest::load_task_manifest(&manifest_path)
        .map_err(|error| RhaiHostError::new(error.to_string()))?;
    let Some(secrets) = manifest.secrets.as_ref() else {
        return Ok(RhaiSecretStore::default());
    };
    let allowed_targets = secret_targets
        .iter()
        .copied()
        .map(RhaiSecretTarget::manifest_target)
        .collect::<Vec<_>>();
    let mut store = RhaiSecretStore::default();
    for (name, key) in &secrets.keys {
        if key
            .targets
            .iter()
            .any(|target| allowed_targets.contains(target))
        {
            store.declared_rhai.insert(name.clone());
        } else {
            store.declared_other_target.insert(name.clone());
        }
    }
    if store.declared_rhai.is_empty() || !consume_secrets {
        return Ok(store);
    }

    let required = secrets
        .keys
        .iter()
        .filter(|(_, key)| {
            key.required
                && key
                    .targets
                    .iter()
                    .any(|target| allowed_targets.contains(target))
        })
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    if !matches!(secrets.backend, Some(ManifestSecretsBackend::EffigyVault)) {
        if required.is_empty() {
            return Ok(store);
        }
        return Err(RhaiHostError::new(
            "required Rhai secrets need `[secrets].backend = \"effigy-vault\"`",
        ));
    }

    if !required.is_empty() {
        let vault_path = resolve_shared_rhai_secret_vault_path(repo_root, secrets)?;
        if !vault_path.exists() {
            return Err(RhaiHostError::new(format!(
                "required Rhai secrets are declared but the vault is missing at {}",
                vault_path.display()
            )));
        }

        let (payload, passphrase) = if should_use_rhai_local_dev_key(&vault_path)? {
            (read_rhai_local_dev_vault_payload(&vault_path)?, None)
        } else {
            let passphrase = read_rhai_secret_passphrase(&vault_path, false)?
                .ok_or_else(|| RhaiHostError::new("vault passphrase is required"))?;
            let payload = read_rhai_secret_vault_payload(&vault_path, passphrase.expose())?;
            (payload, Some(passphrase))
        };
        store.unlocked_passphrase = passphrase;
        store.vault_loaded = true;
        for name in &store.declared_rhai {
            if let Some(record) = payload.records.get(name) {
                store
                    .values
                    .insert(name.clone(), record.value.expose().to_owned());
            }
        }

        let missing_required = required
            .into_iter()
            .filter(|name| !store.values.contains_key(name))
            .collect::<Vec<_>>();
        // The `[secrets.vault].generate` hook exists to create missing
        // secrets, so it must not demand them before it runs.
        if !missing_required.is_empty() && !vault_generation_active() {
            return Err(RhaiHostError::new(format!(
                "required Rhai secret(s) missing from the vault: {}",
                missing_required.join(", ")
            )));
        }
    }

    Ok(store)
}

/// Set by the runner while `[secrets.vault].generate` runs.
const TASK_SECRET_GENERATION_ACTIVE_ENV: &str = "EFFIGY_INTERNAL_TASK_SECRET_GENERATION_ACTIVE";

fn vault_generation_active() -> bool {
    std::env::var_os(TASK_SECRET_GENERATION_ACTIVE_ENV).is_some()
}

/// An empty store that refuses every consumer secret operation.
///
/// `vault_loaded` is pre-set so the lazy loader never reaches the consumer
/// manifest or vault for an isolated external task source.
fn isolated_rhai_secret_store() -> RhaiSecretStore {
    RhaiSecretStore {
        isolated: true,
        vault_loaded: true,
        ..RhaiSecretStore::default()
    }
}

fn isolated_secret_access_message(name: &str) -> String {
    format!(
        "secret `{name}` is unavailable: external skill tasks do not inherit consumer secrets; move the secret into the consumer task that owns it"
    )
}

/// An empty store that refuses every secret operation with the caller's reason.
///
/// `vault_loaded` and `isolated` are pre-set so neither the lazy loader nor the
/// isolation check can reach the consumer manifest or vault first. Plan-mode
/// deploy phases use this to stay secret-free while still naming the secret a
/// provider asked for.
pub(crate) fn refused_rhai_secret_store(reason: &str) -> RhaiSecretStore {
    RhaiSecretStore {
        isolated: true,
        refusal: Some(reason.to_owned()),
        vault_loaded: true,
        ..RhaiSecretStore::default()
    }
}

fn refused_secret_access_message(reason: &str, name: &str) -> String {
    format!("secret `{name}` is unavailable: {reason}")
}

fn active_rhai_secret_store_is_isolated() -> bool {
    super::ACTIVE_RHAI_SECRETS
        .with(|active| active.borrow().as_ref().is_some_and(|store| store.isolated))
}

fn active_rhai_refusal_reason() -> Option<String> {
    super::ACTIVE_RHAI_SECRETS.with(|active| {
        active
            .borrow()
            .as_ref()
            .and_then(|store| store.refusal.clone())
    })
}

fn resolve_rhai_secret_vault_path(
    repo_root: &Path,
    secrets: &ManifestSecretsConfig,
) -> Result<PathBuf, RhaiHostError> {
    let declared = declared_rhai_secret_vault_path(secrets)?;
    if declared.is_absolute() {
        Ok(declared)
    } else {
        Ok(repo_root.join(declared))
    }
}

/// The vault every Rhai secret operation acts on, shared across worktrees.
///
/// The local vault is machine-local state outside version control, so a fresh
/// `git worktree` has none. Reads *and* mutations resolve through here so a
/// linked worktree operates on the one machine-local vault: resolving reads
/// and writes differently would let `secrets::set` fork a partial worktree
/// vault that then shadows every primary-only record.
///
/// Only vault *creation* uses [`resolve_rhai_secret_vault_path`] directly.
fn resolve_shared_rhai_secret_vault_path(
    repo_root: &Path,
    secrets: &ManifestSecretsConfig,
) -> Result<PathBuf, RhaiHostError> {
    let declared = declared_rhai_secret_vault_path(secrets)?;
    let resolved = resolve_rhai_secret_vault_path(repo_root, secrets)?;
    if resolved.exists() || declared.is_absolute() {
        return Ok(resolved);
    }
    Ok(
        effigy_core::git_worktree::primary_checkout_fallback(repo_root, &declared)
            .unwrap_or(resolved),
    )
}

fn declared_rhai_secret_vault_path(
    secrets: &ManifestSecretsConfig,
) -> Result<PathBuf, RhaiHostError> {
    let vault = secrets.vault.as_ref().ok_or_else(|| {
        RhaiHostError::new("`[secrets]` selects `effigy-vault` but `[secrets.vault]` is missing")
    })?;
    let path = vault
        .path
        .as_deref()
        .ok_or_else(|| RhaiHostError::new("`[secrets.vault].path` is required for Rhai secrets"))?;
    Ok(PathBuf::from(path))
}

// The vault passphrase a same-process test injected into *this thread*.
//
// The process environment is shared, unsynchronised mutable state, so a
// fixture that leaves a secret there does not own it: another fixture's
// restore can take the value away between the write and the read, and the
// reader then reports a locked vault (papercut 8de0a24a). Contract 052 K12
// keeps secrets out of the global environment; an in-process test keeps its
// passphrase in thread-local memory for the length of the scope instead. The
// seam exists only in test builds, so it neither weakens nor extends the
// production readers.
#[cfg(test)]
thread_local! {
    static TEST_SECRET_PASSPHRASE: std::cell::RefCell<Option<SecretValue>> =
        const { std::cell::RefCell::new(None) };
}

/// Clears the thread's injected passphrase when the test scope ends, on success
/// or on unwinding.
#[cfg(test)]
pub(crate) struct TestRhaiSecretPassphraseGuard {
    _scope: (),
}

#[cfg(test)]
impl Drop for TestRhaiSecretPassphraseGuard {
    fn drop(&mut self) {
        TEST_SECRET_PASSPHRASE.with(|active| *active.borrow_mut() = None);
    }
}

#[cfg(test)]
pub(crate) fn install_test_rhai_secret_passphrase(value: &str) -> TestRhaiSecretPassphraseGuard {
    TEST_SECRET_PASSPHRASE.with(|active| *active.borrow_mut() = Some(SecretValue::new(value)));
    TestRhaiSecretPassphraseGuard { _scope: () }
}

#[cfg(test)]
pub(crate) fn active_test_rhai_secret_passphrase() -> Option<SecretValue> {
    TEST_SECRET_PASSPHRASE.with(|active| active.borrow().clone())
}

/// The session access the hosting binary adopted at startup: the vault
/// passphrase and local-dev marker it read from its own descriptor. A script
/// resolves with this instead of any global environment, so no passphrase is
/// ever a process environment value (contract 032, 052 K12). The provider is
/// a function, not a snapshot, because a binary's local-dev access is
/// activated after startup.
type SessionAccessProvider = fn() -> (Option<SecretValue>, bool);
static SESSION_ACCESS: std::sync::OnceLock<SessionAccessProvider> = std::sync::OnceLock::new();

/// Registers the hosting binary's session access. Idempotent: the first
/// registration wins, and a process that registers none resolves from the
/// caller-supplied and test sources only.
pub fn install_session_access_provider(provider: SessionAccessProvider) {
    let _ = SESSION_ACCESS.set(provider);
}

fn session_access() -> Option<(Option<SecretValue>, bool)> {
    SESSION_ACCESS.get().map(|provider| provider())
}

/// The passphrase the hosting binary holds in memory, if any.
pub(crate) fn session_access_passphrase() -> Option<SecretValue> {
    session_access().and_then(|(passphrase, _)| passphrase)
}

/// Whether the hosting binary holds active local-dev secret access.
pub(crate) fn session_access_local_dev() -> bool {
    session_access().is_some_and(|(_, local_dev)| local_dev)
}

pub(crate) fn read_rhai_secret_passphrase(
    vault_path: &Path,
    optional_only: bool,
) -> Result<Option<SecretValue>, RhaiHostError> {
    #[cfg(test)]
    {
        if let Some(passphrase) = active_test_rhai_secret_passphrase() {
            return Ok(Some(passphrase));
        }
    }
    if let Ok(value) = std::env::var("EFFIGY_TEST_SECRETS_PASSPHRASE") {
        return Ok(Some(SecretValue::new(value)));
    }
    if let Some(passphrase) = session_access_passphrase() {
        return Ok(Some(passphrase));
    }
    if let Some(passphrase) = read_local_unlock_passphrase(vault_path)
        .map_err(|error| RhaiHostError::new(error.to_string()))?
    {
        return Ok(Some(passphrase));
    }
    // A managed pane captures this script's output: a prompt written into it
    // is a question nobody can see, and the read waits forever (effigy#1036).
    if effigy_ui::steps::in_managed_pane() {
        if optional_only {
            return Ok(None);
        }
        return Err(RhaiHostError::new(format!(
            "Rhai secrets require an unlocked vault passphrase, and this run's output is captured \
             by a managed pane so Effigy cannot show a prompt; {}",
            "run `effigy secrets unlock` once at a terminal"
        )));
    }
    if !std::io::stdin().is_terminal() {
        if optional_only {
            return Ok(None);
        }
        return Err(RhaiHostError::new(
            "Rhai secrets require an unlocked vault passphrase and secret input requires an interactive TTY",
        ));
    }
    // The progress display is cleared for the prompt: a question hidden under
    // a live spinner is a question nobody answers (effigy#1036).
    let value = effigy_ui::steps::prompt_terminal_password("Vault passphrase: ")
        .map_err(|error| RhaiHostError::new(format!("failed to read secret input: {error}")))?;
    Ok(Some(SecretValue::new(value)))
}

fn read_rhai_secret_vault_payload(
    vault_path: &Path,
    passphrase: &str,
) -> Result<VaultPlaintextPayload, RhaiHostError> {
    let envelope = effigy_secrets::storage::read_envelope(vault_path)
        .map_err(|error| RhaiHostError::new(error.to_string()))?;
    envelope
        .decrypt_with_passphrase(passphrase)
        .map_err(|error| RhaiHostError::new(error.to_string()))
}

fn local_dev_secret_access_active() -> bool {
    session_access_local_dev()
}

fn should_use_rhai_local_dev_key(vault_path: &Path) -> Result<bool, RhaiHostError> {
    if !local_dev_secret_access_active() {
        return Ok(false);
    }
    let key_path = local_dev_unlock_key_path(vault_path);
    match std::fs::symlink_metadata(&key_path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(RhaiHostError::new(format!(
            "failed to inspect local-dev unlock key {}: {error}",
            key_path.display()
        ))),
    }
}

fn read_rhai_local_dev_vault_payload(
    vault_path: &Path,
) -> Result<VaultPlaintextPayload, RhaiHostError> {
    let envelope = effigy_secrets::storage::read_envelope(vault_path)
        .map_err(|error| RhaiHostError::new(error.to_string()))?;
    let key_path = local_dev_unlock_key_path(vault_path);
    match inspect_vault_permissions(&key_path) {
        Ok(VaultPermissionStatus::Safe) | Ok(VaultPermissionStatus::UnsupportedPlatform) => {}
        Ok(VaultPermissionStatus::Unsafe { mode, max_mode }) => {
            return Err(RhaiHostError::new(format!(
                "local-dev unlock key permissions are unsafe: mode {mode:o}, expected at most {max_mode:o}"
            )));
        }
        Err(error) => {
            return Err(RhaiHostError::new(format!(
                "failed to inspect local-dev unlock key {}: {error}",
                key_path.display()
            )));
        }
    }
    let key = std::fs::read(&key_path).map_err(|error| {
        RhaiHostError::new(format!(
            "failed to read local-dev unlock key {}: {error}",
            key_path.display()
        ))
    })?;
    let key = LocalDevUnlockKey::from_bytes(key)
        .map_err(|error| RhaiHostError::new(error.to_string()))?;
    envelope
        .decrypt_with_local_dev_key(&key)
        .map_err(|error| RhaiHostError::new(error.to_string()))
}

pub(crate) fn active_rhai_secret(
    repo_root: &Path,
    name: &str,
) -> Result<String, Box<EvalAltResult>> {
    active_rhai_validate_secret_name(name)?;
    active_rhai_load_vault_if_needed(repo_root, true)
        .map_err(|error| crate::rhai_runtime_error(error.to_string()))?;
    super::ACTIVE_RHAI_SECRETS.with(|active| {
        let store = active.borrow();
        let store = store
            .as_ref()
            .ok_or_else(|| crate::rhai_runtime_error("Rhai secret store is not active"))?;
        store.values.get(name).cloned().ok_or_else(|| {
            crate::rhai_runtime_error(format!("Rhai secret `{name}` is missing from the vault"))
        })
    })
}

pub(crate) fn active_rhai_has_secret(
    repo_root: &Path,
    name: &str,
) -> Result<bool, Box<EvalAltResult>> {
    active_rhai_validate_secret_name(name)?;
    active_rhai_load_vault_if_needed(repo_root, false)
        .map_err(|error| crate::rhai_runtime_error(error.to_string()))?;
    super::ACTIVE_RHAI_SECRETS.with(|active| {
        let store = active.borrow();
        let store = store
            .as_ref()
            .ok_or_else(|| crate::rhai_runtime_error("Rhai secret store is not active"))?;
        Ok(store.values.contains_key(name))
    })
}

fn active_rhai_validate_secret_name(name: &str) -> Result<(), Box<EvalAltResult>> {
    super::ACTIVE_RHAI_SECRETS.with(|active| {
        let store = active.borrow();
        let store = store
            .as_ref()
            .ok_or_else(|| crate::rhai_runtime_error("Rhai secret store is not active"))?;
        if let Some(reason) = store.refusal.as_deref() {
            return Err(crate::rhai_runtime_error(refused_secret_access_message(
                reason, name,
            )));
        }
        if store.isolated {
            return Err(crate::rhai_runtime_error(isolated_secret_access_message(
                name,
            )));
        }
        if !store.declared_rhai.contains(name) {
            if store.declared_other_target.contains(name) {
                return Err(crate::rhai_runtime_error(format!(
                    "secret `{name}` is not declared for the `rhai` target"
                )));
            }
            return Err(crate::rhai_runtime_error(format!(
                "secret `{name}` is not declared under `[secrets.keys]`"
            )));
        }
        Ok(())
    })
}

fn active_rhai_load_vault_if_needed(
    repo_root: &Path,
    require_unlock: bool,
) -> Result<(), RhaiHostError> {
    let should_load = super::ACTIVE_RHAI_SECRETS.with(|active| {
        let store = active.borrow();
        let store = store
            .as_ref()
            .ok_or_else(|| RhaiHostError::new("Rhai secret store is not active"))?;
        if store.isolated {
            return Err(RhaiHostError::new(
                "external skill tasks do not inherit consumer secrets",
            ));
        }
        Ok(!store.vault_loaded)
    })?;
    if !should_load {
        return Ok(());
    }

    let manifest_path = repo_root.join(TASK_MANIFEST_FILE);
    let manifest = effigy_manifest::load_task_manifest(&manifest_path)
        .map_err(|error| RhaiHostError::new(error.to_string()))?;
    let secrets = manifest
        .secrets
        .as_ref()
        .ok_or_else(|| RhaiHostError::new("`[secrets]` is not declared"))?;
    if !matches!(secrets.backend, Some(ManifestSecretsBackend::EffigyVault)) {
        return Err(RhaiHostError::new(
            "Rhai secrets require `[secrets].backend = \"effigy-vault\"`",
        ));
    }
    let vault_path = resolve_shared_rhai_secret_vault_path(repo_root, secrets)?;
    if !vault_path.exists() {
        if require_unlock {
            return Err(RhaiHostError::new(format!(
                "secrets vault is missing at {}",
                vault_path.display()
            )));
        }
        super::ACTIVE_RHAI_SECRETS.with(|active| {
            if let Some(store) = active.borrow_mut().as_mut() {
                store.vault_loaded = true;
            }
        });
        return Ok(());
    }

    let (payload, passphrase) = if should_use_rhai_local_dev_key(&vault_path)? {
        (read_rhai_local_dev_vault_payload(&vault_path)?, None)
    } else {
        let Some(passphrase) = read_rhai_secret_passphrase(&vault_path, !require_unlock)? else {
            super::ACTIVE_RHAI_SECRETS.with(|active| {
                if let Some(store) = active.borrow_mut().as_mut() {
                    store.vault_loaded = true;
                }
            });
            return Ok(());
        };
        let payload = read_rhai_secret_vault_payload(&vault_path, passphrase.expose())?;
        (payload, Some(passphrase))
    };
    super::ACTIVE_RHAI_SECRETS.with(|active| {
        if let Some(store) = active.borrow_mut().as_mut() {
            for name in &store.declared_rhai {
                if let Some(record) = payload.records.get(name) {
                    store
                        .values
                        .insert(name.clone(), record.value.expose().to_owned());
                }
            }
            store.unlocked_passphrase = passphrase;
            store.vault_loaded = true;
        }
    });
    Ok(())
}

pub(crate) fn active_rhai_set_secret(
    repo_root: &Path,
    name: &str,
    value: &str,
) -> Result<(), Box<EvalAltResult>> {
    active_rhai_set_secret_records(repo_root, vec![(name.to_owned(), SecretValue::new(value))])
}

pub(crate) fn active_rhai_set_secrets(
    repo_root: &Path,
    values: Map,
) -> Result<(), Box<EvalAltResult>> {
    let records = values
        .into_iter()
        .map(|(name, value)| {
            let Some(value) = value.try_cast::<ImmutableString>() else {
                return Err(crate::rhai_runtime_error(format!(
                    "secret `{name}` value must be a string"
                )));
            };
            Ok((name.to_string(), SecretValue::new(value.as_str())))
        })
        .collect::<Result<Vec<_>, Box<EvalAltResult>>>()?;
    active_rhai_set_secret_records(repo_root, records)
}

fn active_rhai_set_secret_records(
    repo_root: &Path,
    records: impl IntoIterator<Item = (String, SecretValue)>,
) -> Result<(), Box<EvalAltResult>> {
    let records = records.into_iter().collect::<Vec<_>>();
    if records.is_empty() {
        return Ok(());
    }
    if let Some(reason) = active_rhai_refusal_reason() {
        let (name, _) = &records[0];
        return Err(crate::rhai_runtime_error(refused_secret_access_message(
            &reason, name,
        )));
    }
    if active_rhai_secret_store_is_isolated() {
        let (name, _) = &records[0];
        return Err(crate::rhai_runtime_error(isolated_secret_access_message(
            name,
        )));
    }

    let manifest_path = repo_root.join(TASK_MANIFEST_FILE);
    let manifest = effigy_manifest::load_task_manifest(&manifest_path)
        .map_err(|error| crate::rhai_runtime_error(error.to_string()))?;
    let secrets = manifest
        .secrets
        .as_ref()
        .ok_or_else(|| crate::rhai_runtime_error("`[secrets]` is not declared"))?;
    if !matches!(secrets.backend, Some(ManifestSecretsBackend::EffigyVault)) {
        return Err(crate::rhai_runtime_error(
            "secret mutation requires `[secrets].backend = \"effigy-vault\"`",
        ));
    }
    for (name, _) in &records {
        let Some(key) = secrets.keys.get(name) else {
            return Err(crate::rhai_runtime_error(format!(
                "secret `{name}` is not declared under `[secrets.keys]`"
            )));
        };
        if !key.targets.contains(&ManifestSecretTarget::Rhai) {
            return Err(crate::rhai_runtime_error(format!(
                "secret `{name}` is not declared for the `rhai` target"
            )));
        }
    }

    let vault_path = resolve_shared_rhai_secret_vault_path(repo_root, secrets)
        .map_err(|error| crate::rhai_runtime_error(error.to_string()))?;
    let passphrase = match active_rhai_unlocked_passphrase()
        .map_err(|error| crate::rhai_runtime_error(error.to_string()))?
    {
        Some(passphrase) => passphrase,
        None => read_rhai_secret_passphrase(&vault_path, false)
            .map_err(|error| crate::rhai_runtime_error(error.to_string()))?
            .ok_or_else(|| crate::rhai_runtime_error("vault passphrase is required"))?,
    };
    let write = effigy_secrets::storage::VaultWrite::acquire(&vault_path)
        .map_err(|error| crate::rhai_runtime_error(error.to_string()))?;
    let existing_envelope = match write.read() {
        Ok(envelope) => Some(envelope),
        Err(effigy_secrets::storage::VaultStorageError::Io(error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            None
        }
        Err(error) => return Err(crate::rhai_runtime_error(error.to_string())),
    };
    let mut payload = match &existing_envelope {
        Some(envelope) => envelope
            .decrypt_with_passphrase(passphrase.expose())
            .map_err(|error| crate::rhai_runtime_error(error.to_string()))?,
        None => VaultPlaintextPayload::empty(),
    };
    for (name, value) in &records {
        payload
            .records
            .insert(name.clone(), VaultSecretRecord::new(value.clone()));
    }
    let local_dev_key_path = local_dev_unlock_key_path(&vault_path);
    let key = match std::fs::symlink_metadata(&local_dev_key_path) {
        Ok(_) => Some(
            LocalDevUnlockKey::from_bytes(std::fs::read(&local_dev_key_path).map_err(|error| {
                crate::rhai_runtime_error(format!(
                    "failed to read local-dev unlock key {}: {error}",
                    local_dev_key_path.display()
                ))
            })?)
            .map_err(|error| crate::rhai_runtime_error(error.to_string()))?,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(crate::rhai_runtime_error(format!(
                "failed to inspect local-dev unlock key {}: {error}",
                local_dev_key_path.display()
            )));
        }
    };
    let envelope = match key {
        Some(key) => payload
            .encrypt_with_passphrase_and_local_dev_key(passphrase.expose(), &key)
            .map_err(|error| crate::rhai_runtime_error(error.to_string()))?,
        None if existing_envelope
            .as_ref()
            .is_some_and(effigy_secrets::VaultEnvelope::has_local_dev_payload) =>
        {
            // Keep a locked vault locked without creating a key file; an
            // ephemeral key also prevents a revoked copy of the old key from
            // opening the new generation.
            let ephemeral = LocalDevUnlockKey::generate()
                .map_err(|error| crate::rhai_runtime_error(error.to_string()))?;
            payload
                .encrypt_with_passphrase_and_local_dev_key(passphrase.expose(), &ephemeral)
                .map_err(|error| crate::rhai_runtime_error(error.to_string()))?
        }
        None => payload
            .encrypt_with_passphrase(passphrase.expose())
            .map_err(|error| crate::rhai_runtime_error(error.to_string()))?,
    };
    write
        .commit(&envelope)
        .map_err(|error| crate::rhai_runtime_error(error.to_string()))?;

    super::ACTIVE_RHAI_SECRETS.with(|active| {
        if let Some(store) = active.borrow_mut().as_mut() {
            store.unlocked_passphrase = Some(passphrase);
            for (name, value) in records {
                store.values.insert(name, value.expose().to_owned());
            }
        }
    });

    Ok(())
}

fn active_rhai_unlocked_passphrase() -> Result<Option<SecretValue>, RhaiHostError> {
    super::ACTIVE_RHAI_SECRETS.with(|active| {
        let store = active.borrow();
        let store = store
            .as_ref()
            .ok_or_else(|| RhaiHostError::new("Rhai secret store is not active"))?;
        Ok(store.unlocked_passphrase.clone())
    })
}

pub(crate) fn redact_active_rhai_secrets(input: &str) -> String {
    super::ACTIVE_RHAI_SECRETS.with(|active| {
        let Some(store) = active.borrow().as_ref().cloned() else {
            return input.to_owned();
        };
        let mut redacted = input.to_owned();
        for value in store.values.values() {
            if !value.is_empty() {
                redacted = redacted.replace(value, "[REDACTED]");
            }
        }
        redacted
    })
}
