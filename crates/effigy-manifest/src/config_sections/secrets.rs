use std::collections::BTreeMap;

use crate::ManifestInlineTaskDefinition;

/// Secret declarations with consumer targets (tasks, containers, rhai, deploy, state, artifacts).
#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestSecretsConfig {
    /// Declared secrets backend; `effigy-vault` is the default local backend.
    #[serde(default)]
    pub backend: Option<ManifestSecretsBackend>,
    /// Local encrypted Effigy vault configuration.
    #[serde(default)]
    pub vault: Option<ManifestSecretsVaultConfig>,
    /// External secret backend adapter configuration.
    #[serde(default)]
    pub external: Option<ManifestSecretsExternalConfig>,
    /// Named secret declarations and their consumer targets.
    #[serde(default)]
    pub keys: BTreeMap<String, ManifestSecretKeyConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestSecretsBackend {
    EffigyVault,
    External,
}

/// Local encrypted Effigy vault configuration. The vault uses a passphrase by default; `effigy dev` uses a separate ignored local-dev key after vault setup.
#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(from = "VaultConfig")]
pub struct ManifestSecretsVaultConfig {
    /// Local encrypted vault file path.
    pub path: Option<String>,
    /// Optional local/dev bootstrap hook used by `effigy secrets init` and required-secret task startup.
    pub generate: Option<ManifestInlineTaskDefinition>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct VaultConfig {
    /// Local encrypted vault file path.
    path: Option<String>,
    /// Optional local/dev bootstrap hook used by `effigy secrets init` and required-secret task startup.
    generate: Option<ManifestInlineTaskDefinition>,
    #[serde(
        default,
        rename = "identity",
        alias = "unlock",
        alias = "external",
        deserialize_with = "reject_vault_policy"
    )]
    #[schemars(skip)]
    _retired_policy: Option<toml::Value>,
}

impl From<VaultConfig> for ManifestSecretsVaultConfig {
    fn from(config: VaultConfig) -> Self {
        Self {
            path: config.path,
            generate: config.generate,
        }
    }
}

/// The `[secrets.vault]` policy keys retired in v0.15 (#351), in the order an
/// error names them.
pub(crate) const RETIRED_VAULT_POLICY_KEYS: [&str; 3] = ["identity", "unlock", "external"];

/// The first retired `[secrets.vault]` policy key declared in `raw`, whether it
/// is written as a table, a dotted key or an inline table.
pub(crate) fn retired_vault_policy_key(raw: &toml::Value) -> Option<&'static str> {
    let vault = raw.get("secrets")?.get("vault")?;
    RETIRED_VAULT_POLICY_KEYS
        .iter()
        .copied()
        .find(|key| vault.get(*key).is_some())
}

/// Check before composition discards source spans or overrides a retired key.
pub(crate) fn reject_retired_vault_keys(
    manifest_path: &std::path::Path,
    source: &str,
    raw: &toml::Value,
) -> Result<(), crate::ManifestError> {
    if retired_vault_policy_key(raw).is_none() {
        return Ok(());
    }
    probe_retired_vault_policy(source).map_err(|error| crate::ManifestError::Parse {
        path: manifest_path.to_path_buf(),
        error,
    })
}

/// The 1-based line of a retired `[secrets.vault]` policy key, taken from the
/// probe error's span so a bundle export names the exact line.
pub(crate) fn retired_vault_policy_line(source: &str) -> Option<usize> {
    let span = probe_retired_vault_policy(source).err()?.span()?;
    Some(source.get(..span.start)?.matches('\n').count() + 1)
}

/// Deserialize the real config shape so a retired key keeps the declaring
/// file's line and column instead of only a field name.
fn probe_retired_vault_policy(source: &str) -> Result<(), toml::de::Error> {
    #[derive(serde::Deserialize)]
    struct SecretsProbe {
        #[serde(rename = "secrets")]
        _secrets: ManifestSecretsConfig,
    }
    toml::from_str::<SecretsProbe>(source).map(|_| ())
}

fn reject_vault_policy<'de, D: serde::Deserializer<'de>>(
    _deserializer: D,
) -> Result<Option<toml::Value>, D::Error> {
    Err(serde::de::Error::custom(
        "`[secrets.vault]` identity, unlock and external keys are retired; delete this line; it only restated the passphrase default",
    ))
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestSecretsExternalConfig {
    /// External adapter name.
    #[serde(default)]
    pub adapter: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestSecretKeyConfig {
    /// Whether task/consumer startup requires this secret.
    #[serde(default)]
    pub required: bool,
    /// Consumers that may read this secret: tasks, containers, rhai, deploy, or artifacts.
    #[serde(default)]
    pub targets: Vec<ManifestSecretTarget>,
    /// Human description of the secret's purpose.
    #[serde(default)]
    pub description: Option<String>,
}

/// Reject the unreleased allowlist at its source, before defaults or overlays
/// can obscure which declaration must change.
pub(crate) fn reject_retired_container_secret_scope(
    path: &std::path::Path,
    raw: &toml::Value,
) -> Result<(), crate::ManifestError> {
    let Some(keys) = raw
        .get("secrets")
        .and_then(|secrets| secrets.get("keys"))
        .and_then(toml::Value::as_table)
    else {
        return Ok(());
    };
    if let Some((name, _)) = keys
        .iter()
        .find(|(_, key)| key.get("container_environments").is_some())
    {
        return Err(crate::ManifestError::Compose {
            path: path.to_path_buf(),
            detail: format!(
                "`container_environments` in `[secrets.keys.{name}]` was removed. \
                 Delete the field here and remove `containers` from `targets` if the key is only \
                 used by tasks. Keeping `containers` makes the key eligible in every container environment."
            ),
        });
    }
    Ok(())
}

/// The environment name a declared secret or named host process is delivered
/// under: ASCII alphanumerics upper-cased, other characters underscore.
pub fn secret_env_name(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestSecretTarget {
    Tasks,
    Containers,
    Rhai,
    Deploy,
    Artifacts,
}
