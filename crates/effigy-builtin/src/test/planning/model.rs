use std::collections::BTreeMap;
use std::path::PathBuf;

use effigy_manifest::{ManifestCargoEnvMatchMode, ManifestTestSuiteTeardownPolicy};

#[derive(Debug, Clone)]
pub(crate) struct BuiltinResolvedPlan {
    pub(crate) suite: String,
    pub(crate) command: String,
    pub(crate) remote_command: Option<String>,
    pub(crate) remote_render_error: Option<String>,
    pub(crate) platform: String,
    /// True when the command's `--workspace` flag was added by built-in Rust
    /// detection rather than repo-owned configuration. Only this auto flag
    /// yields when passthrough selects Cargo packages explicitly.
    pub(crate) auto_workspace_scope: bool,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) suite_env: Option<String>,
    pub(crate) suite_env_files: Vec<String>,
    pub(crate) setup_command: Option<String>,
    pub(crate) remote_setup_command: Option<String>,
    pub(crate) setup_steps: usize,
    pub(crate) teardown_command: Option<String>,
    pub(crate) remote_teardown_command: Option<String>,
    pub(crate) teardown_steps: usize,
    pub(crate) teardown_policy: ManifestTestSuiteTeardownPolicy,
    pub(crate) is_default: bool,
    pub(crate) evidence: Vec<String>,
    /// True when the rendered suite carries a nested effigy re-entry
    /// (`task:`/`draft:` reference). Those re-entries own their routing; the
    /// owning catalog's container target must not wrap them again.
    pub(crate) nested_invocation: bool,
}

/// The owning catalog's declared runtime target for a builtin test target.
///
/// Resolved with the same execution-binding grammar tasks use
/// (`[systems]` default → workspace → named container). A target without a
/// declared named-container runtime stays on the host; a declared but
/// unusable target is surfaced instead of silently running on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BuiltinTargetRuntime {
    Host,
    Container {
        container: String,
    },
    /// The catalog declares a runtime target builtin test suites cannot
    /// execute (inline workspace container, container-less workspace, or a
    /// malformed binding). Execution fails instead of running on the host.
    Unusable {
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct BuiltinTestTarget {
    pub(crate) name: String,
    pub(crate) root: PathBuf,
    pub(crate) plans: Vec<BuiltinResolvedPlan>,
    pub(crate) fallback_chain: Vec<String>,
    pub(crate) suite_source: String,
    pub(crate) cargo_env: BTreeMap<String, String>,
    pub(crate) remote_cargo_env: BTreeMap<String, String>,
    pub(crate) cargo_env_match: ManifestCargoEnvMatchMode,
    pub(crate) runtime: BuiltinTargetRuntime,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BuiltinTestCliFlags {
    pub(crate) plan_mode: bool,
    pub(crate) verbose_results: bool,
    pub(crate) tui: bool,
    pub(crate) output_json: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct BuiltinTestRunnable {
    pub(crate) name: String,
    pub(crate) runner: String,
    pub(crate) root: PathBuf,
    pub(crate) command: String,
    pub(crate) remote_command: Option<String>,
    pub(crate) remote_render_error: Option<String>,
    pub(crate) platform: String,
    pub(crate) auto_workspace_scope: bool,
    pub(crate) cargo_env: BTreeMap<String, String>,
    pub(crate) remote_cargo_env: BTreeMap<String, String>,
    pub(crate) cargo_env_match: ManifestCargoEnvMatchMode,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) setup_command: Option<String>,
    pub(crate) remote_setup_command: Option<String>,
    pub(crate) teardown_command: Option<String>,
    pub(crate) remote_teardown_command: Option<String>,
    pub(crate) teardown_policy: ManifestTestSuiteTeardownPolicy,
    pub(crate) is_default: bool,
    pub(crate) runtime: BuiltinTargetRuntime,
    pub(crate) nested_invocation: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct BuiltinTestTargetSet {
    pub(crate) targets: Vec<BuiltinTestTarget>,
    pub(crate) excluded_targets: Vec<String>,
    pub(crate) warnings: Vec<String>,
}
