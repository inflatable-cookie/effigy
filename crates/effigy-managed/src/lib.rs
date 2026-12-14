//! Managed task orchestration for Effigy.
//!
//! Moved out of the runner binary in batch 240. Owns the managed task
//! run-spec rendering, env resolution, references, profiles,
//! the runtime session loop, and the plan-shape structs.

use std::path::{Path, PathBuf};

use effigy_core::path_error_text::{
    failed_to_parse_path, failed_to_read_path, failed_to_render_path, failed_to_write_path,
};
use effigy_env::schema_support::SchemaSupportError;
use effigy_manifest::ManifestManagedRunStep;
use effigy_process::ProcessManagerError;
use effigy_ui::{PlainRenderer, UiError};

pub mod command;
pub mod invocation;
pub mod plan;
pub mod presentation;
pub mod profiles;
pub mod references;
pub mod render_support;
pub mod run_spec;
pub mod runtime;

pub use command::resolve_managed_task_plan;
pub use effigy_core::builtin_tasks::builtin_tasks;
pub use invocation::{parse_managed_invocation, ManagedInvocation, ParsedManagedInvocation};
pub use plan::{
    invalid_managed_process_definition, resolve_managed_concurrent_task_plan,
    task_has_environment_binding, ManagedConcurrentPlanInput,
};
pub use presentation::{managed_execution_mode, render_managed_plan, ManagedExecutionMode};
pub use profiles::{
    available_concurrent_profiles, environment_only_profile, environment_only_profile_for,
    has_concurrent_profile, has_concurrent_schema, has_managed_profile, resolve_concurrent_profile,
    select_concurrent_profile, ResolvedConcurrentProfile, DEFAULT_MANAGED_PROFILE,
};
pub use run_spec::{
    render_builtin_reference_invocation, render_remote_run_step_sequence_with_env_overrides,
    render_run_step_sequence, render_step_command_template, render_task_run_spec,
    resolve_remote_task_run_spec_with_env_overrides, resolve_run_step_env, wrap_command_with_env,
    wrap_reference_command_in_cwd, RunSpecContext, StepEnvAccumulator,
};

/// Pure-data plan shapes moved in from `runner::model::managed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedProcessRole {
    Standard,
    Lifecycle,
    Shell,
}

#[derive(Debug, Clone)]
pub struct ManagedProcessSpec {
    pub name: String,
    pub role: ManagedProcessRole,
    pub run: String,
    /// The declared environment carried beside its command rendering. Used to
    /// decide which inherited host values still need resolution and proof.
    pub delivered_env: std::collections::BTreeMap<String, String>,
    /// Secret values injected through the child environment for host process
    /// launches. Kept separate from `run` so they never enter command argv.
    pub secret_env: std::collections::BTreeMap<String, String>,
    pub setup: Option<String>,
    pub setup_steps: Vec<ManifestManagedRunStep>,
    pub cwd: PathBuf,
    pub service: Option<String>,
    pub start_after_ms: u64,
    /// What this entry declared it waits for (`after`). `environment` names
    /// the run's environment phase, which already precedes every workload;
    /// host processes order among themselves through `depends_on`.
    pub after: Vec<String>,
    pub shutdown_on_exit: bool,
    /// When `true`, the runner skips the parent task's container wrap
    /// (compose exec / handoff prefix) for this process and runs the
    /// raw `run` command on the host. Sourced from
    /// `[[tasks.<name>.concurrent]].run_in = "host"`.
    pub run_on_host: bool,
}

/// Environment variable that carries the owning managed run's token into
/// every process the run starts, on the host and through the exec surface.
/// Runs those processes start record the token's digest, so the run's stop
/// and settle find them through their live gates.
pub const RUN_TOKEN_ENV: &str = "EFFIGY_MANAGED_RUN_TOKEN";

#[derive(Debug)]
pub struct ManagedTaskPlan {
    pub mode: String,
    pub profile: String,
    pub processes: Vec<ManagedProcessSpec>,
    /// Whether this session owns (or borrows) the environment its task is
    /// bound to: an explicit `role = "lifecycle"` entry, `container_lifecycle
    /// = true`, or a plain bound session that declares no entries of its own
    /// (effigy#322). Placement is the environment's; this decides only
    /// whether the session runs its phase and shows its host processes.
    pub owns_environment: bool,
    pub tab_order: Vec<String>,
    pub fail_on_non_zero: bool,
    pub passthrough: Vec<String>,
    pub gateway_auto_start: bool,
    pub readiness: ManagedTaskReadiness,
}

#[derive(Debug, Clone)]
pub struct ManagedTaskReadiness {
    pub health_wait: bool,
    pub timeout_secs: u64,
    /// `true` when the manifest explicitly set `health_wait_timeout_secs`,
    /// keeping a hard deadline from workload start rather than waiting on
    /// cold-build liveness before the backend listener opens.
    pub timeout_explicit: bool,
    pub ready_message: Option<String>,
}

pub const DEFAULT_MANAGED_HEALTH_WAIT_TIMEOUT_SECS: u64 = 60;

impl Default for ManagedTaskReadiness {
    fn default() -> Self {
        Self {
            health_wait: false,
            timeout_secs: DEFAULT_MANAGED_HEALTH_WAIT_TIMEOUT_SECS,
            timeout_explicit: false,
            ready_message: None,
        }
    }
}

/// Default shell command used when a managed profile's `shell` entry
/// omits `run`. Mirrors the runner-local default from before the
/// extraction.
pub const DEFAULT_MANAGED_SHELL_RUN: &str = "exec ${SHELL:-/bin/zsh} -i";

/// The one ordering dependency a `concurrent` entry's `after` may name: the
/// managed run's environment phase.
pub const MANAGED_ENTRY_AFTER_ENVIRONMENT: &str = "environment";

/// Error raised by the managed orchestration crate.
///
/// The runner provides `From<ManagedError> for RunnerError` so managed
/// failures surface with the same shape they had when managed code
/// lived inside the runner binary.
#[derive(Debug)]
pub enum ManagedError {
    Cwd(std::io::Error),
    TaskInvocation(String),
    Ui(String),
    Process(ProcessManagerError),
    TaskManagedUnsupportedMode {
        task: String,
        mode: String,
    },
    TaskHasConcurrentWithoutMode {
        task: String,
    },
    TaskManagedProfileNotFound {
        task: String,
        profile: String,
        available: Vec<String>,
    },
    TaskManagedProfileEmpty {
        task: String,
        profile: String,
    },
    TaskManagedProcessInvalidDefinition {
        task: String,
        process: String,
        detail: String,
    },
    TaskManagedTaskReferenceInvalid {
        task: String,
        process: String,
        reference: String,
        detail: String,
    },
    TaskManagedNonZeroExit {
        task: String,
        profile: String,
        processes: Vec<(String, String)>,
    },
}

impl ManagedError {
    pub fn task_invocation(message: impl Into<String>) -> Self {
        Self::TaskInvocation(message.into())
    }

    pub fn task_invocation_failed_read(path: &Path, error: impl std::fmt::Display) -> Self {
        Self::task_invocation(failed_to_read_path(path, error))
    }

    pub fn task_invocation_failed_parse(path: &Path, error: impl std::fmt::Display) -> Self {
        Self::task_invocation(failed_to_parse_path(path, error))
    }

    pub fn task_invocation_failed_write(path: &Path, error: impl std::fmt::Display) -> Self {
        Self::task_invocation(failed_to_write_path(path, error))
    }

    pub fn task_invocation_failed_render(path: &Path, error: impl std::fmt::Display) -> Self {
        Self::task_invocation(failed_to_render_path(path, error))
    }
}

impl std::fmt::Display for ManagedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cwd(error) => write!(f, "failed to read current directory: {error}"),
            Self::TaskInvocation(message) => write!(f, "{message}"),
            Self::Ui(message) => write!(f, "{message}"),
            Self::Process(error) => write!(f, "{error}"),
            Self::TaskManagedUnsupportedMode { task, mode } => {
                write!(f, "task '{task}' has unsupported managed mode '{mode}'")
            }
            Self::TaskHasConcurrentWithoutMode { task } => write!(
                f,
                "task '{task}' declares `concurrent = [...]` but does not set `mode = \"tui\"`; \
                 either add `mode = \"tui\"` (TUI runs concurrent entries as tabs) or move the \
                 concurrent entries to `[[containers.<name>.host_processes]]` for non-TUI \
                 lifecycle-bound supervisors"
            ),
            Self::TaskManagedProfileNotFound {
                task,
                profile,
                available,
            } => write!(
                f,
                "task '{task}' has no managed profile '{profile}' (available: {})",
                available.join(", ")
            ),
            Self::TaskManagedProfileEmpty { task, profile } => write!(
                f,
                "task '{task}' managed profile '{profile}' has no processes"
            ),
            Self::TaskManagedProcessInvalidDefinition {
                task,
                process,
                detail,
            } => write!(
                f,
                "task '{task}' managed process '{process}' is invalid: {detail}"
            ),
            Self::TaskManagedTaskReferenceInvalid {
                task,
                process,
                reference,
                detail,
            } => write!(
                f,
                "task '{task}' managed process '{process}' has invalid task reference '{reference}': {detail}"
            ),
            Self::TaskManagedNonZeroExit {
                task,
                profile,
                processes,
            } => {
                let summaries = processes
                    .iter()
                    .map(|(name, detail)| format!("{name}: {detail}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                write!(
                    f,
                    "task '{task}' managed profile '{profile}' exited non-zero ({summaries})"
                )
            }
        }
    }
}

impl std::error::Error for ManagedError {}

impl From<UiError> for ManagedError {
    fn from(value: UiError) -> Self {
        Self::Ui(value.to_string())
    }
}

impl From<ProcessManagerError> for ManagedError {
    fn from(value: ProcessManagerError) -> Self {
        Self::Process(value)
    }
}

impl From<SchemaSupportError> for ManagedError {
    fn from(value: SchemaSupportError) -> Self {
        Self::task_invocation(value.to_string())
    }
}

// -- small render utilities duplicated from `runner::render` --

pub(crate) fn text_renderer() -> PlainRenderer<Vec<u8>> {
    PlainRenderer::new(Vec::<u8>::new(), text_color_enabled())
}

pub(crate) fn text_color_enabled() -> bool {
    // `effigy-ui` owns the one colour-enable decision (`NO_COLOR` first, then
    // `EFFIGY_COLOR`, then the terminal). Managed rendering used to keep a
    // second copy that let `EFFIGY_COLOR=always` override `NO_COLOR`.
    effigy_ui::output::text_color_enabled()
}

pub(crate) fn render_utf8(out: Vec<u8>) -> Result<String, ManagedError> {
    String::from_utf8(out)
        .map_err(|error| ManagedError::Ui(format!("invalid utf-8 in rendered output: {error}")))
}

/// Adapter that shapes `effigy-env`'s `resolve_catalog_env_schema`
/// against a `ManifestEnvSchemaConfig`. Managed code used to reach
/// `runner::env_schema_support` for this; now the shared resolver is
/// public, and this adapter lives where managed can reach it.
pub(crate) fn resolve_catalog_env_schema_from_manifest(
    catalog_root: &Path,
    config: Option<&effigy_manifest::ManifestEnvSchemaConfig>,
    runtime_override: Option<&Path>,
) -> Result<Option<effigy_env::resolver::ResolvedEnv>, ManagedError> {
    let shared_config = effigy_env::schema_support::SchemaSupportConfig {
        config_schema: config.and_then(|c| c.schema.as_deref()),
        config_enabled: config.and_then(|c| c.enabled),
        config_exec_timeout_secs: config.and_then(|c| c.exec_timeout),
    };
    effigy_env::schema_support::resolve_catalog_env_schema(
        catalog_root,
        shared_config,
        runtime_override,
    )
    .map_err(Into::into)
}

/// Resolves the env schema for `catalog_root`, falling back to the nearest
/// ancestor catalog that declares `[env_schema]` when the catalog itself
/// does not. The schema path still resolves against the catalog that
/// declared it, and a runtime override still wins everywhere.
pub(crate) fn resolve_catalog_env_schema_with_ancestors(
    catalogs: &[effigy_manifest::LoadedCatalog],
    catalog_root: &Path,
    runtime_override: Option<&Path>,
) -> Result<Option<effigy_env::resolver::ResolvedEnv>, ManagedError> {
    let declaring = effigy_manifest::env_schema_declaring_catalog(catalogs, catalog_root);
    resolve_catalog_env_schema_from_manifest(
        declaring.map_or(catalog_root, |catalog| catalog.catalog_root.as_path()),
        declaring.and_then(|catalog| catalog.manifest.env_schema.as_ref()),
        runtime_override,
    )
}
