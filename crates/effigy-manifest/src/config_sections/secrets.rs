use std::collections::BTreeMap;
use std::path::Path;

use crate::{ManifestContainersConfig, ManifestError, ManifestInlineTaskDefinition};

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestSecretsConfig {
    #[serde(default)]
    pub backend: Option<ManifestSecretsBackend>,
    #[serde(default)]
    pub vault: Option<ManifestSecretsVaultConfig>,
    #[serde(default)]
    pub external: Option<ManifestSecretsExternalConfig>,
    #[serde(default)]
    pub keys: BTreeMap<String, ManifestSecretKeyConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestSecretsBackend {
    EffigyVault,
    External,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(from = "VaultConfig")]
pub struct ManifestSecretsVaultConfig {
    pub path: Option<String>,
    pub generate: Option<ManifestInlineTaskDefinition>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct VaultConfig {
    path: Option<String>,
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
    #[serde(default)]
    pub adapter: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestSecretKeyConfig {
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub targets: Vec<ManifestSecretTarget>,
    /// Allowlist of named container environments that receive this key. Omit to allow all environments.
    #[serde(default)]
    #[schemars(length(min = 1))]
    pub container_environments: Option<Vec<String>>,
    #[serde(default)]
    pub description: Option<String>,
}

impl ManifestSecretKeyConfig {
    pub fn targets_container(&self, environment: Option<&str>) -> bool {
        self.targets.contains(&ManifestSecretTarget::Containers)
            && self.container_environments.as_ref().is_none_or(|names| {
                environment.is_some_and(|name| names.iter().any(|allowed| allowed == name))
            })
    }
}

impl ManifestSecretsConfig {
    pub(crate) fn validate_container_environments(
        &self,
        manifest_path: &Path,
        containers: Option<&ManifestContainersConfig>,
    ) -> Result<(), ManifestError> {
        for (name, key) in &self.keys {
            let Some(environments) = &key.container_environments else {
                continue;
            };
            let invalid = |detail: &str| ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!("`[secrets.keys.{name}].container_environments` {detail}"),
            };
            if !key.targets.contains(&ManifestSecretTarget::Containers) {
                return Err(invalid(
                    "requires `containers` in `targets`; add the target or remove the allowlist",
                ));
            }
            if environments.is_empty() {
                return Err(invalid(
                    "must list at least one `[containers.<name>]` environment",
                ));
            }
            let mut seen = std::collections::BTreeSet::new();
            for environment in environments {
                if environment.is_empty()
                    || matches!(environment.as_str(), "." | "..")
                    || environment.contains(['/', '\\', ':', '*', '?', '[', ']'])
                    || environment
                        .chars()
                        .any(|ch| ch.is_whitespace() || ch.is_control())
                {
                    return Err(invalid(&format!(
                        "contains invalid environment name \"{}\"; use an exact `[containers.<name>]` name",
                        environment.escape_debug()
                    )));
                }
                if !seen.insert(environment) {
                    return Err(invalid(&format!(
                        "lists environment `{environment}` more than once; remove the duplicate"
                    )));
                }
                if !containers.is_some_and(|config| config.environments.contains_key(environment)) {
                    return Err(invalid(&format!("names unknown environment `{environment}`; use a `[containers.<name>]` name from the composed manifest")));
                }
            }
            let env_name = secret_env_name(name);
            if let Some((other, _)) = self.keys.iter().find(|(other, config)| {
                *other != name
                    && config.targets.contains(&ManifestSecretTarget::Containers)
                    && secret_env_name(other) == env_name
            }) {
                return Err(invalid(&format!("cannot distinguish `{name}` from container secret `{other}` because both use `{env_name}`; rename one of the keys")));
            }
        }
        Ok(())
    }
}

pub(crate) fn is_container_secret_scope_path(path: &str) -> bool {
    path.strip_prefix("secrets.keys.")
        .and_then(|key| key.strip_suffix(".container_environments"))
        .is_some_and(|key| !key.is_empty())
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
