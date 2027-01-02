use std::collections::{BTreeMap, BTreeSet};

use super::task_runtime::{
    ManifestEnvFileDirective, ManifestManagedRun, ManifestManagedRunStep, ManifestRunStepEnv,
};

/// Built-in test fanout and execution behavior.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestTestConfig {
    /// Maximum number of test targets to run in parallel.
    #[serde(default)]
    pub max_parallel: Option<usize>,
    /// Cargo env auto-apply matcher: executable-only, prefix-aware, or shell-aware.
    #[serde(default)]
    pub cargo_env_match: ManifestCargoEnvMatchMode,
    /// Catalog aliases omitted from root test fanout; direct alias/test still works.
    #[serde(default)]
    pub exclude_catalogs: BTreeSet<String>,
    /// Per-runner command overrides for built-in detection.
    #[serde(default)]
    pub runners: BTreeMap<String, ManifestTestRunnerOverride>,
    /// Optional named suite commands used as the source of truth.
    #[serde(default)]
    pub suites: BTreeMap<String, ManifestTestSuite>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestCargoEnvMatchMode {
    ExecutableOnly,
    #[default]
    PrefixAware,
    ShellAware,
}

impl ManifestCargoEnvMatchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ManifestCargoEnvMatchMode::ExecutableOnly => "executable-only",
            ManifestCargoEnvMatchMode::PrefixAware => "prefix-aware",
            ManifestCargoEnvMatchMode::ShellAware => "shell-aware",
        }
    }
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestTestRunnerOverride {
    Command(String),
    Config(ManifestTestRunnerOverrideTable),
}

/// Optional nested override for a single test runner.
#[derive(Debug, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestTestRunnerOverrideTable {
    /// Shell command for this runner override.
    #[serde(default)]
    pub command: Option<String>,
}

impl ManifestTestRunnerOverride {
    pub fn command(&self) -> Option<&str> {
        match self {
            ManifestTestRunnerOverride::Command(command) => Some(command.as_str()),
            ManifestTestRunnerOverride::Config(table) => table.command.as_deref(),
        }
    }
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestTestSuite {
    Command(String),
    Config(ManifestTestSuiteTable),
}

/// Optional lifecycle-aware suite for managed test environments.
#[allow(dead_code)]
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestTestSuiteTable {
    /// Command or managed run sequence for this suite.
    pub run: ManifestManagedRun,
    /// Set false for a focused suite that only runs when named explicitly.
    #[serde(default = "default_true")]
    pub default: bool,
    /// Platform constraint for Oxide placement.
    #[serde(default, deserialize_with = "crate::deserialize_platform")]
    pub platform: Option<String>,
    /// Suite environment values or named profile.
    #[serde(default)]
    pub env: Option<ManifestRunStepEnv>,
    /// Dotenv files loaded for this suite.
    #[serde(default)]
    pub env_file: Option<ManifestEnvFileDirective>,
    /// Steps that run before the suite.
    #[serde(default)]
    pub setup: Vec<ManifestManagedRunStep>,
    /// Steps that run after the suite.
    #[serde(default)]
    pub teardown: Vec<ManifestManagedRunStep>,
    /// Whether teardown runs always or only on success.
    #[serde(default)]
    pub teardown_policy: ManifestTestSuiteTeardownPolicy,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestTestSuiteTeardownPolicy {
    Always,
    #[default]
    OnSuccess,
}

impl ManifestTestSuiteTeardownPolicy {
    /// The kebab-case spelling the manifest accepts and the JSON payloads and
    /// text renderings show. One owner for both, so the wire word a manifest
    /// declares is the word a report repeats.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::OnSuccess => "on-success",
        }
    }
}

#[allow(dead_code)]
impl ManifestTestSuite {
    pub fn is_default(&self) -> bool {
        match self {
            ManifestTestSuite::Command(_) => true,
            ManifestTestSuite::Config(table) => table.default,
        }
    }

    pub fn command(&self) -> Option<&str> {
        match self {
            ManifestTestSuite::Command(command) => Some(command.as_str()),
            ManifestTestSuite::Config(_) => None,
        }
    }

    /// The validated platform constraint declared by this suite, if any.
    pub fn platform(&self) -> Option<&String> {
        match self {
            ManifestTestSuite::Command(_) => None,
            ManifestTestSuite::Config(table) => table.platform.as_ref(),
        }
    }

    pub fn managed_run(&self) -> Option<&ManifestManagedRun> {
        match self {
            ManifestTestSuite::Command(_) => None,
            ManifestTestSuite::Config(table) => Some(&table.run),
        }
    }

    pub fn env(&self) -> Option<&ManifestRunStepEnv> {
        match self {
            ManifestTestSuite::Command(_) => None,
            ManifestTestSuite::Config(table) => table.env.as_ref(),
        }
    }

    pub fn env_file(&self) -> Option<&ManifestEnvFileDirective> {
        match self {
            ManifestTestSuite::Command(_) => None,
            ManifestTestSuite::Config(table) => table.env_file.as_ref(),
        }
    }

    pub fn setup(&self) -> &[ManifestManagedRunStep] {
        match self {
            ManifestTestSuite::Command(_) => &[],
            ManifestTestSuite::Config(table) => table.setup.as_slice(),
        }
    }

    pub fn teardown(&self) -> &[ManifestManagedRunStep] {
        match self {
            ManifestTestSuite::Command(_) => &[],
            ManifestTestSuite::Config(table) => table.teardown.as_slice(),
        }
    }

    pub fn teardown_policy(&self) -> ManifestTestSuiteTeardownPolicy {
        match self {
            ManifestTestSuite::Command(_) => ManifestTestSuiteTeardownPolicy::OnSuccess,
            ManifestTestSuite::Config(table) => table.teardown_policy,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ManifestTestSuiteTable, ManifestTestSuiteTeardownPolicy};

    #[test]
    fn the_declared_and_rendered_teardown_policy_spellings_are_one_contract() {
        for (spelling, policy) in [
            ("always", ManifestTestSuiteTeardownPolicy::Always),
            ("on-success", ManifestTestSuiteTeardownPolicy::OnSuccess),
        ] {
            let declared = format!("run = \"cargo nextest run\"\nteardown_policy = \"{spelling}\"");
            let table = toml::from_str::<ManifestTestSuiteTable>(&declared)
                .expect("a declared teardown policy parses");
            assert_eq!(table.teardown_policy, policy);
            // A report repeats the word the manifest accepted, not a second
            // spelling of the same policy.
            assert_eq!(table.teardown_policy.as_str(), spelling);
        }
        // The default a suite that declares nothing gets is the documented
        // `on-success` policy.
        let table = toml::from_str::<ManifestTestSuiteTable>("run = \"cargo nextest run\"")
            .expect("a suite without a policy parses");
        assert_eq!(
            table.teardown_policy,
            ManifestTestSuiteTeardownPolicy::OnSuccess
        );
        assert_eq!(table.teardown_policy.as_str(), "on-success");
    }
}
