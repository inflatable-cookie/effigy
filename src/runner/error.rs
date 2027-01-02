use std::path::PathBuf;

use effigy_core::build_info::{stale_repo_local_install, StaleLocalInstall};
use effigy_core::path_error_text::{
    failed_to_parse_path, failed_to_read_path, failed_to_render_path, failed_to_write_path,
};
use effigy_core::resolver::ResolveError;
use effigy_core::task_lock::TaskLockConflict;
use effigy_env::error::EnvSchemaError;
use effigy_managed::ManagedError;
use effigy_manifest::ManifestError;
use effigy_process::ProcessManagerError;
use effigy_routing::RoutingError;
use effigy_runtime::EffigyRuntimeError;
use effigy_scan::ScanError;
use effigy_tasks::TaskError;

#[path = "error/display.rs"]
mod display;
#[path = "error/human.rs"]
mod human;
#[path = "error/rendered_output.rs"]
mod rendered_output;

/// Facts adapted once from an external or older command payload.
#[derive(Debug)]
pub struct LegacyCommandFailure {
    pub(in crate::runner) rendered: String,
    pub(in crate::runner) value: Option<serde_json::Value>,
    human: effigy_ui::HumanError,
}

#[derive(Debug)]
pub enum RunnerError {
    Cwd(std::io::Error),
    Resolve(ResolveError),
    Task(TaskError),
    Ui(String),
    TaskInvocation(String),
    StagedContainerSecrets {
        detail: String,
        remediation: String,
    },
    DetachedNamedVolumes {
        mounts: Vec<String>,
        detail: String,
    },
    /// A managed host process was refused because the installed JavaScript
    /// dependencies disagree with the checkout lockfile.
    HostDependencyDrift {
        detail: String,
        remediation: String,
    },
    /// Diagnostic contains only closed-vocabulary observations, never raw stdio.
    /// `observed_status` is the HTTP status a listener actually answered when
    /// its readiness declared another one, so a refusal names the exact
    /// observation that ended it (effigy#455).
    ManagedHostReadiness {
        process: String,
        diagnostic: String,
        observed_status: Option<u16>,
    },
    /// A detached activation settled the environment and published every route
    /// it verified, while one or more managed host listeners kept their own
    /// routes withheld. Exposure is partial and attributed per declared route
    /// target, so an unrelated ready container route is never withdrawn with a
    /// failing listener (effigy#455).
    ManagedListenerExposure {
        environment: String,
        /// `domain -> target` for each route this activation published.
        exposed: Vec<String>,
        /// The listeners that failed, with their bounded, redacted evidence.
        failures: Vec<crate::runner::host_process::ManagedHostListenerFailure>,
    },
    /// A container bring-up ended in a wait it could not finish: services that
    /// never reported ready, a declared health check, or a shared service step.
    /// The display sentence is the human diagnostic; `details_json` carries
    /// `failure_kind` and the machine-readable `waiting_on` list, one entry per
    /// wait the bring-up was still in (effigy#460, Q-017).
    ContainerWaitRefused {
        environment: String,
        diagnostic: String,
        details: serde_json::Value,
        details_json: std::sync::OnceLock<String>,
    },
    /// A detached container activation that did not finish. `cause` is the
    /// refusal that stopped it, kept typed so its own kind, evidence and
    /// readiness facts reach the human view and `--json` without being
    /// flattened into a sentence first (effigy#1105).
    DetachedActivationFailure {
        container: Option<String>,
        cause: Box<RunnerError>,
    },
    ContainerSurfaceRegistryMissing,
    ContainerSurfaceDefaultTargetMissing,
    ContainerSurfaceNotDefined {
        container: String,
    },
    ContainerSurfaceNotRunning {
        container: String,
    },
    ContainerSurfacePolicy {
        phase: &'static str,
        container: String,
        detail: String,
    },
    WorkspaceSessionCleanup {
        shell_error: String,
        cleanup_error: String,
    },
    /// An attached or followed run settled; its output was already written,
    /// so the caller exits with that run's own result and prints nothing.
    RunSettled {
        code: i32,
    },
    RunSettledJson {
        code: i32,
        output: String,
    },
    /// A `--run-id` key already names this run: the invocation attaches to
    /// it instead of starting another.
    RunKeyExists {
        run: String,
    },
    /// A run could not be admitted. `message` is the sentence a person reads
    /// and `category` is the kernel's own read of it, so a supervisor relaying
    /// this refusal never calls a busy store a refusal (K4, effigy#360).
    RunAdmission {
        category: effigy_kernel::human::Category,
        message: String,
    },
    /// The admission hook denied, failed or timed out: the heavy task did
    /// not run (Q-006). Details carry `effigy.admission.v1`.
    AdmissionRefused {
        detail: String,
        details_json: String,
    },
    /// The invocation's absolute run deadline expired while Effigy settled
    /// the run (effigy#992). Settlement is incomplete with residue, the
    /// workload result cannot be certified, and the details carry
    /// `effigy.run-deadline.v1`.
    RunDeadline {
        detail: String,
        details_json: String,
    },
    /// A run-control read or request that could not be answered, with its
    /// `effigy.run.v1` details.
    RunControl {
        code: i32,
        detail: String,
        details_json: String,
    },
    /// A closed predecessor run left unacknowledged cleanup residue (K5).
    PredecessorUnsettled {
        run: String,
        effects: usize,
        context: Option<&'static str>,
    },
    GatewayRouteTable {
        phase: &'static str,
        path: PathBuf,
        detail: String,
    },
    GatewayRouteRegistration {
        phase: &'static str,
        domain: String,
        detail: String,
    },
    GatewayRouteShape {
        phase: &'static str,
        detail: String,
    },
    GatewayLoopback {
        phase: &'static str,
        detail: String,
    },
    GatewayRuntimeTarget {
        phase: &'static str,
        detail: String,
    },
    /// The gateway's endpoint store refused. `kind` is the store's own answer:
    /// an unobservable store changed nothing, while a refusal names its reason.
    /// A caller classifies this without reading the message (effigy#933).
    GatewayClient {
        operation: &'static str,
        detail: String,
        observation_unknown: bool,
    },
    ContainerRuntimePolicy {
        phase: &'static str,
        detail: String,
    },
    /// A capability the command needs is missing from this environment, so
    /// retrying unchanged asks the same question again (effigy#972). Nothing
    /// ran, so this never invents a command name or an exit code.
    EnvironmentUnavailable {
        capability: &'static str,
        detail: String,
    },
    TaskCatalogsMissing {
        root: PathBuf,
    },
    TaskManifestRead {
        path: PathBuf,
        error: std::io::Error,
    },
    TaskManifestParse {
        path: PathBuf,
        error: toml::de::Error,
        stale_local_install: Option<Box<StaleLocalInstall>>,
    },
    TaskManifestCompose {
        path: PathBuf,
        detail: String,
    },
    TaskCatalogAliasConflict {
        alias: String,
        first_path: PathBuf,
        second_path: PathBuf,
    },
    TaskCatalogPrefixNotFound {
        prefix: String,
        available: Vec<String>,
    },
    TaskNotFound {
        name: String,
        path: PathBuf,
    },
    TaskNotFoundAny {
        name: String,
        catalogs: Vec<String>,
    },
    TaskAmbiguous {
        name: String,
        candidates: Vec<String>,
    },
    TaskCommandLaunch {
        command: String,
        error: std::io::Error,
    },
    TaskCommandFailure {
        command: String,
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },
    TaskLockConflict(Box<TaskLockConflict>),
    CommandJsonFailure(Box<LegacyCommandFailure>),
    StructuredCommandFailure(Box<effigy_kernel::outcome::CommandFailure>),
    TaskJsonFailure(Box<effigy_kernel::outcome::TaskFailure>),
    /// An opt-in bounded container command did not produce a complete,
    /// in-budget capture. Carries a safe machine-readable reason/count
    /// diagnostic; never raw command output, arguments or credentials.
    BoundedExecFailure {
        code: i32,
        message: String,
        json_details: String,
    },
    DepsOperationNonZero {
        command: &'static str,
        outcome: &'static str,
        error_count: usize,
        rendered: String,
    },
    ManagedProcess(ProcessManagerError),
    TaskManagedUnsupportedMode {
        task: String,
        mode: String,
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
    TaskManagedProcessNotFound {
        task: String,
        profile: String,
        process: String,
    },
    TaskManagedProcessInvalidDefinition {
        task: String,
        process: String,
        detail: String,
    },
    TaskManagedProfileTabOrderInvalid {
        task: String,
        profile: String,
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
    TaskMissingRunCommand {
        task: String,
        path: PathBuf,
    },
    BuiltinTestNonZero {
        failures: Vec<(String, Option<i32>)>,
        cancelled: bool,
        rendered: String,
    },
    BuiltinScanNonZero {
        finding_count: usize,
        rendered: String,
    },
    DoctorNonZero {
        error_count: usize,
        rendered: String,
    },
    DeferLoopDetected {
        depth: u8,
    },
    EnvSchema(EnvSchemaError),
    /// A workspace guest adapter operation did not complete.
    ///
    /// `operation` is the adapter's own fixed name for what it was doing and
    /// `kind` is a closed classification; `message` is the diagnostic a person
    /// standing in the container needs. A *host* diagnostic shows `operation`
    /// and `kind` only: `message` can carry the guest's stream, the paths it
    /// touched and the bytes it moved (effigy#1014).
    WorkspaceGuest {
        operation: &'static str,
        kind: WorkspaceGuestFailure,
        message: String,
    },
}

/// How a workspace guest adapter operation failed, and what the host can
/// actually observe of it (effigy#1014).
///
/// A class is asserted only where it is really observable. Colima/nerdctl
/// collapses a non-zero guest exit to host exit 1, so a guest command's
/// semantic cause (permission, read-only, missing path) never crosses that
/// boundary: for those calls this reports the *status the host saw* and says
/// exactly that. Only the host's own file operations and the bounded deadline
/// carry a real class.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceGuestFailure {
    /// A host-side file operation's own error kind. Staging bytes for the guest
    /// is the one publication step that runs on the host, so this class is
    /// asserted only there.
    HostIo(std::io::ErrorKind),
    /// The bounded command ran to the caller's deadline.
    TimedOut,
    /// The guest command answered with the status the host could read. `None`
    /// is a status the host could not read.
    Exit(Option<i32>),
    /// The command could not be started, or its output could not be read.
    Unavailable,
    /// The guest image provides no SHA-256 utility. Observable because the
    /// adapter's own guest script selects this exit for it.
    NoDigestTool,
}

impl WorkspaceGuestFailure {
    /// The one fixed sentence a host diagnostic may show for this class.
    ///
    /// Every sentence is Effigy's own vocabulary, and an `Exit` sentence states
    /// only the status the host observed.
    pub fn sentence(&self) -> String {
        match self {
            Self::HostIo(kind) => {
                let detail = match kind {
                    std::io::ErrorKind::NotFound => "the host has no such path",
                    std::io::ErrorKind::PermissionDenied => "the host refused permission",
                    std::io::ErrorKind::AlreadyExists => {
                        "the host already holds another object at that path"
                    }
                    std::io::ErrorKind::ReadOnlyFilesystem => {
                        "the host filesystem refused the write"
                    }
                    std::io::ErrorKind::TimedOut => "the host file operation ran out of time",
                    std::io::ErrorKind::Interrupted => "the host file operation was interrupted",
                    _ => "the host file operation failed",
                };
                detail.to_owned()
            }
            Self::TimedOut => "the guest command ran out of time".to_owned(),
            Self::Exit(Some(code)) => format!("the guest command failed (exit {code})"),
            Self::Exit(None) => "the guest command failed (status unavailable)".to_owned(),
            Self::Unavailable => "the guest command could not be started or read".to_owned(),
            Self::NoDigestTool => "the guest image has no SHA-256 utility".to_owned(),
        }
    }

    /// A host-side file operation's own kind, carried verbatim.
    pub fn from_io(kind: std::io::ErrorKind) -> Self {
        Self::HostIo(kind)
    }

    /// The status a guest command left behind, carried verbatim. A collapsed
    /// status is reported as the status it is, never interpreted.
    pub fn from_status(status: std::process::ExitStatus) -> Self {
        Self::Exit(status.code())
    }
}

impl std::fmt::Display for RunnerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        display::fmt_runner_error(self, f)
    }
}

impl std::error::Error for RunnerError {}

impl RunnerError {
    pub fn rendered_output(&self) -> Option<&str> {
        rendered_output::runner_error_rendered_output(self)
    }

    /// The process exit code for this error: an attached run's own result,
    /// a task command's code (128 + n when a signal ended it), 75 when the
    /// task's gate is held by a live run, otherwise 1.
    pub fn process_exit_code(&self) -> i32 {
        match self {
            RunnerError::RunSettled { code }
            | RunnerError::RunSettledJson { code, .. }
            | RunnerError::RunControl { code, .. } => *code,
            RunnerError::TaskJsonFailure(failure) if (1..=255).contains(&failure.code) => {
                failure.code
            }
            // The invocation's absolute deadline cut settlement short: the
            // interrupted convention, never a success (effigy#992).
            RunnerError::RunDeadline { .. } => 124,
            RunnerError::TaskCommandFailure {
                code: Some(code), ..
            } if (1..=255).contains(code) => *code,
            RunnerError::CommandJsonFailure(failure)
                if failure
                    .value
                    .as_ref()
                    .is_some_and(|value| value["schema"] == "effigy.task.run.v1") =>
            {
                legacy_exit_status(failure)
                    .filter(|code| (1..=255).contains(code))
                    .unwrap_or(1)
            }
            // An operator stop is the interrupted convention (128 + SIGINT),
            // the same code a cancelled QA-group member records, so text, JSON
            // and durable run records agree that the run was cancelled.
            RunnerError::BuiltinTestNonZero {
                cancelled: true, ..
            } => 130,
            RunnerError::TaskLockConflict(_) => 75,
            _ => 1,
        }
    }

    /// The workload outcome this error records for the run that owns it.
    ///
    /// A cancellation the error itself names stays a cancellation, a command's
    /// own exit code becomes the run's result, and everything else is a failed
    /// check. A run closeout that guessed `Failed { code: 1 }` instead would
    /// record a cancelled builtin test as a failure.
    pub fn workload_outcome(&self) -> effigy_kernel::outcome::WorkloadOutcome {
        use effigy_kernel::outcome::WorkloadOutcome;
        if let RunnerError::TaskJsonFailure(failure) = self {
            return failure.outcome.clone();
        }
        if let RunnerError::StructuredCommandFailure(failure) = self {
            if let Some(outcome) = &failure.outcome {
                return outcome.clone();
            }
        }
        if matches!(self, RunnerError::RunDeadline { .. }) {
            // No workload result can be certified when settlement did not
            // finish inside the deadline: the honest outcome is interrupted.
            return WorkloadOutcome::Interrupted;
        }
        if matches!(
            self,
            RunnerError::BuiltinTestNonZero {
                cancelled: true,
                ..
            }
        ) {
            return WorkloadOutcome::Cancelled {
                cause: effigy_kernel::ctx::StopCause::Requested,
                signal: None,
            };
        }
        let code = self
            .task_exit_status()
            .unwrap_or_else(|| self.process_exit_code());
        crate::runner::task_engine::workload_for_exit(code)
    }

    /// The kernel's category a person reads for this failure. An admission
    /// refusal keeps the category the kernel read for the run it could not
    /// start; every other failure belongs to one of the three kinds (K4, F16):
    /// a refusal is the request, its wiring or a holder; unavailable is a step
    /// or a service that did not answer; broken is Effigy's own invariant.
    pub fn category(&self) -> effigy_kernel::human::Category {
        use effigy_kernel::human::Category;
        match self {
            RunnerError::RunAdmission { category, .. } => *category,
            // A request, its manifest or catalog wiring, a holder, a policy or
            // a placement said no.
            RunnerError::Resolve(_)
            | RunnerError::Task(_)
            | RunnerError::Ui(_)
            | RunnerError::TaskInvocation(_)
            | RunnerError::StagedContainerSecrets { .. }
            | RunnerError::DetachedNamedVolumes { .. }
            | RunnerError::HostDependencyDrift { .. }
            | RunnerError::ContainerWaitRefused { .. }
            | RunnerError::DetachedActivationFailure { .. }
            | RunnerError::ContainerSurfaceRegistryMissing
            | RunnerError::ContainerSurfaceDefaultTargetMissing
            | RunnerError::ContainerSurfaceNotDefined { .. }
            | RunnerError::ContainerSurfaceNotRunning { .. }
            | RunnerError::ContainerSurfacePolicy { .. }
            | RunnerError::ContainerRuntimePolicy { .. }
            | RunnerError::GatewayClient { .. }
            | RunnerError::GatewayRouteShape { .. }
            | RunnerError::RunSettled { .. }
            | RunnerError::RunSettledJson { .. }
            | RunnerError::RunKeyExists { .. }
            | RunnerError::PredecessorUnsettled { .. }
            | RunnerError::AdmissionRefused { .. }
            | RunnerError::RunDeadline { .. }
            | RunnerError::TaskLockConflict(_)
            | RunnerError::TaskCatalogsMissing { .. }
            | RunnerError::TaskManifestParse { .. }
            | RunnerError::TaskManifestCompose { .. }
            | RunnerError::TaskCatalogAliasConflict { .. }
            | RunnerError::TaskCatalogPrefixNotFound { .. }
            | RunnerError::TaskNotFound { .. }
            | RunnerError::TaskNotFoundAny { .. }
            | RunnerError::TaskAmbiguous { .. }
            | RunnerError::TaskMissingRunCommand { .. }
            | RunnerError::TaskManagedUnsupportedMode { .. }
            | RunnerError::TaskManagedProfileNotFound { .. }
            | RunnerError::TaskManagedProfileEmpty { .. }
            | RunnerError::TaskManagedProcessNotFound { .. }
            | RunnerError::TaskManagedProcessInvalidDefinition { .. }
            | RunnerError::TaskManagedProfileTabOrderInvalid { .. }
            | RunnerError::TaskManagedTaskReferenceInvalid { .. }
            | RunnerError::DeferLoopDetected { .. }
            // A command that reported its own outcome carries the next step in
            // its own document.
            | RunnerError::CommandJsonFailure(_)
            | RunnerError::StructuredCommandFailure(_)
            | RunnerError::TaskJsonFailure(_)
            | RunnerError::EnvSchema(_) => Category::Refused,
            // A step, a backend, a file, a service or a supervisor did not
            // answer, or the work it ran failed.
            RunnerError::Cwd(_)
            | RunnerError::ManagedHostReadiness { .. }
            | RunnerError::ManagedListenerExposure { .. }
            | RunnerError::WorkspaceSessionCleanup { .. }
            | RunnerError::RunControl { .. }
            | RunnerError::GatewayRouteTable { .. }
            | RunnerError::GatewayRouteRegistration { .. }
            | RunnerError::GatewayLoopback { .. }
            | RunnerError::GatewayRuntimeTarget { .. }
            | RunnerError::TaskManifestRead { .. }
            | RunnerError::TaskCommandLaunch { .. }
            | RunnerError::TaskCommandFailure { .. }
            | RunnerError::EnvironmentUnavailable { .. }
            | RunnerError::BoundedExecFailure { .. }
            | RunnerError::WorkspaceGuest { .. }
            | RunnerError::DepsOperationNonZero { .. }
            | RunnerError::ManagedProcess(_)
            | RunnerError::TaskManagedNonZeroExit { .. }
            | RunnerError::BuiltinTestNonZero { .. }
            | RunnerError::BuiltinScanNonZero { .. }
            | RunnerError::DoctorNonZero { .. } => Category::Unavailable,
        }
    }

    pub fn json_error_details(&self) -> Option<&str> {
        rendered_output::runner_error_json_details(self)
    }

    /// A structured payload when its producer supplied one.
    pub fn json_error_value(&self) -> Option<serde_json::Value> {
        match self {
            RunnerError::TaskJsonFailure(failure) => Some(failure.payload.clone()),
            RunnerError::StructuredCommandFailure(failure) => Some(failure.json_value()),
            RunnerError::ContainerWaitRefused { details, .. } => Some(details.clone()),
            RunnerError::CommandJsonFailure(failure) => Some(
                failure
                    .value
                    .clone()
                    .unwrap_or_else(|| serde_json::Value::String(failure.rendered.clone())),
            ),
            _ => None,
        }
    }

    /// The three facts a person needs from this refusal: what failed, the
    /// evidence, and the next action. The top-level printer renders this as
    /// text, and `--json` carries the same value as `error.human`.
    ///
    /// Every refusal already renders its own sentence through `Display`, so
    /// this lifts that sentence: its first line says what failed, an explicit
    /// `next:` line becomes the next action, and the rest is evidence. A
    /// command failure additionally names its exit code and output tail.
    pub fn human_error(&self) -> effigy_ui::HumanError {
        match self {
            RunnerError::TaskJsonFailure(failure) => failure.human.clone(),
            RunnerError::StructuredCommandFailure(failure) => failure.human.clone(),
            RunnerError::TaskCommandFailure {
                command,
                code,
                stdout,
                stderr,
            } => task_command_failure_human(command, *code, stdout, stderr),
            // A lock conflict's remediation is already the sentence a person
            // reads: what holds the lock, and the commands that stop it. The
            // structured details are for `--json`; lifting them by key lost the
            // advice entirely (effigy#313).
            RunnerError::TaskLockConflict(details) => lock_conflict_human(details),
            // An admission refusal's display sentence already names the task,
            // the run, the hook's own reason and the next command. Its
            // `effigy.admission.v1` details carry `decision`/`reason` but no
            // `cause` or `message`, so lifting them by key reduced a deny or a
            // timeout to ``task `heavy` failed`` and hid why the heavy task
            // never ran (effigy#328).
            RunnerError::AdmissionRefused { detail, .. } => human_error_from_display(detail),
            RunnerError::CommandJsonFailure(failure) => failure.human.clone(),
            // The day-to-day refusals name their own headline, reason and next
            // action, and keep the paths, catalog lists and backend
            // diagnostics in a separated `Details:` block (effigy#1090).
            other => match human::mapped(other) {
                Some(human) => human,
                None => human_error_from_display(&other.to_string()),
            },
        }
    }

    pub(in crate::runner) fn structured_json(
        payload: serde_json::Value,
        pretty: bool,
        human: effigy_ui::HumanError,
        outcome: Option<effigy_kernel::outcome::WorkloadOutcome>,
    ) -> Self {
        Self::StructuredCommandFailure(Box::new(effigy_kernel::outcome::CommandFailure::json(
            payload, pretty, human, outcome,
        )))
    }

    pub(in crate::runner) fn structured_text(
        text: String,
        human: effigy_ui::HumanError,
        outcome: Option<effigy_kernel::outcome::WorkloadOutcome>,
    ) -> Self {
        Self::StructuredCommandFailure(Box::new(effigy_kernel::outcome::CommandFailure::text(
            text, human, outcome,
        )))
    }

    pub(in crate::runner) fn legacy_command_failure(rendered: String) -> Self {
        let value = serde_json::from_str::<serde_json::Value>(&rendered).ok();
        let human = legacy_payload_human(&rendered, value.as_ref());
        Self::CommandJsonFailure(Box::new(LegacyCommandFailure {
            rendered,
            value,
            human,
        }))
    }

    pub(in crate::runner) fn task_json_failure(
        payload: serde_json::Value,
        task: &str,
        code: i32,
        outcome: effigy_kernel::outcome::WorkloadOutcome,
        stdout: &str,
        stderr: &str,
    ) -> Self {
        let human = effigy_ui::HumanError::new(format!("task `{task}` failed"))
            .evidence(format!("exit_code: {code}"))
            .evidence_output("stderr", stderr)
            .evidence_output("stdout", stdout)
            .next_action(TASK_COMMAND_FAILURE_NEXT);
        Self::TaskJsonFailure(Box::new(effigy_kernel::outcome::TaskFailure {
            payload,
            rendered: std::sync::OnceLock::new(),
            code,
            outcome,
            human,
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        }))
    }

    pub(in crate::runner) fn task_invocation(message: impl Into<String>) -> Self {
        Self::TaskInvocation(message.into())
    }

    pub(in crate::runner) fn host_dependency_drift(
        detail: impl Into<String>,
        remediation: impl Into<String>,
    ) -> Self {
        Self::HostDependencyDrift {
            detail: detail.into(),
            remediation: remediation.into(),
        }
    }

    /// A container wait that ended unfinished: its human `diagnostic`, and the
    /// machine-readable `details` (`failure_kind`, `waiting_on`) for `--json`.
    pub(in crate::runner) fn container_wait_refused(
        environment: &str,
        diagnostic: String,
        mut details: serde_json::Value,
    ) -> Self {
        details["environment"] = environment.into();
        Self::ContainerWaitRefused {
            environment: environment.to_owned(),
            diagnostic,
            details,
            details_json: std::sync::OnceLock::new(),
        }
    }

    /// Wrap a detached activation's refusal once. Wrapping an already-wrapped
    /// failure keeps the first wrapper, so the human view never states the
    /// same paragraph twice (effigy#1105).
    pub(in crate::runner) fn wrap_detached_activation(
        container: Option<String>,
        cause: RunnerError,
    ) -> Self {
        match cause {
            wrapped @ RunnerError::DetachedActivationFailure { .. } => wrapped,
            cause => RunnerError::DetachedActivationFailure {
                container,
                cause: Box::new(cause),
            },
        }
    }

    /// The refusal a detached activation wrapper carries, or the error itself
    /// when it is not wrapped. `--json` classifies by this, never by the wrapper.
    pub(in crate::runner) fn detached_activation_cause(&self) -> &RunnerError {
        match self {
            RunnerError::DetachedActivationFailure { cause, .. } => cause.as_ref(),
            other => other,
        }
    }

    pub(in crate::runner) fn container_runtime_policy(
        phase: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self::ContainerRuntimePolicy {
            phase,
            detail: detail.into(),
        }
    }

    /// A capability this environment does not have: the detail says which and
    /// what to do about it.
    pub(in crate::runner) fn environment_unavailable(
        capability: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self::EnvironmentUnavailable {
            capability,
            detail: detail.into(),
        }
    }

    pub(in crate::runner) fn container_surface_not_defined(container: impl Into<String>) -> Self {
        Self::ContainerSurfaceNotDefined {
            container: container.into(),
        }
    }

    pub(in crate::runner) fn container_surface_not_running(container: impl Into<String>) -> Self {
        Self::ContainerSurfaceNotRunning {
            container: container.into(),
        }
    }

    pub(in crate::runner) fn container_surface_policy(
        phase: &'static str,
        container: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self::ContainerSurfacePolicy {
            phase,
            container: container.into(),
            detail: detail.into(),
        }
    }

    pub(in crate::runner) fn workspace_session_cleanup(
        shell_error: impl Into<String>,
        cleanup_error: impl Into<String>,
    ) -> Self {
        Self::WorkspaceSessionCleanup {
            shell_error: shell_error.into(),
            cleanup_error: cleanup_error.into(),
        }
    }

    #[cfg(test)]
    pub(in crate::runner) fn gateway_route_table(
        phase: &'static str,
        path: impl Into<PathBuf>,
        detail: impl Into<String>,
    ) -> Self {
        Self::GatewayRouteTable {
            phase,
            path: path.into(),
            detail: detail.into(),
        }
    }

    #[cfg(test)]
    pub(in crate::runner) fn gateway_route_registration(
        phase: &'static str,
        domain: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self::GatewayRouteRegistration {
            phase,
            domain: domain.into(),
            detail: detail.into(),
        }
    }

    pub(in crate::runner) fn gateway_route_shape(
        phase: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self::GatewayRouteShape {
            phase,
            detail: detail.into(),
        }
    }

    pub(in crate::runner) fn gateway_loopback(
        phase: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self::GatewayLoopback {
            phase,
            detail: detail.into(),
        }
    }

    pub(in crate::runner) fn gateway_runtime_target(
        phase: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self::GatewayRuntimeTarget {
            phase,
            detail: detail.into(),
        }
    }

    pub(in crate::runner) fn task_invocation_failed_read(
        path: &std::path::Path,
        error: impl std::fmt::Display,
    ) -> Self {
        Self::task_invocation(failed_to_read_path(path, error))
    }

    pub(in crate::runner) fn task_invocation_failed_parse(
        path: &std::path::Path,
        error: impl std::fmt::Display,
    ) -> Self {
        Self::task_invocation(failed_to_parse_path(path, error))
    }

    pub(in crate::runner) fn task_invocation_failed_write(
        path: &std::path::Path,
        error: impl std::fmt::Display,
    ) -> Self {
        Self::task_invocation(failed_to_write_path(path, error))
    }

    pub(in crate::runner) fn task_invocation_failed_render(
        path: &std::path::Path,
        error: impl std::fmt::Display,
    ) -> Self {
        Self::task_invocation(failed_to_render_path(path, error))
    }

    // The task owns raw stdio in passthrough mode; the only exit-status signal
    // Effigy preserves is the launched child's status.
    pub fn task_exit_status(&self) -> Option<i32> {
        match self {
            RunnerError::RunSettled { code }
            | RunnerError::RunSettledJson { code, .. }
            | RunnerError::RunControl { code, .. } => Some(*code),
            RunnerError::RunDeadline { .. } => Some(124),
            RunnerError::TaskCommandFailure { code, .. } => Some(code.unwrap_or(1)),
            RunnerError::TaskJsonFailure(failure) => Some(failure.code),
            RunnerError::CommandJsonFailure(failure) => {
                Some(legacy_exit_status(failure).unwrap_or(1))
            }
            RunnerError::BoundedExecFailure { code, .. } => Some(*code),
            _ => None,
        }
    }
}

/// A child command's failure, as the three facts a person needs: the command
/// and its exit code, the bounded tail of its own output, and the next action.
/// Both the `Display` sentence and the human renderer use this, so the text a
/// wrapper quotes and the text a person reads cannot drift apart.
pub(in crate::runner) fn task_command_failure_human(
    command: &str,
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> effigy_ui::HumanError {
    // Effigy's own deadline ended the command. That is a timeout, not a signal
    // the command received, so it gets its own plain sentence (effigy#1105).
    if code.is_none() {
        if let Some((duration, output)) = command_timeout(stderr) {
            return task_command_timeout_human(command, stdout, duration.as_deref(), &output);
        }
    }
    let mut error = effigy_ui::HumanError::new(format!("command `{command}` failed"));
    error = error.evidence(match code {
        Some(code) => format!("exit code {code}"),
        None => "a signal stopped it before it reported an exit code".to_owned(),
    });
    // The failing output is the evidence: its first lines name the failure and
    // its last lines say how it ended. Both streams are shown when both said
    // something, because a runner that prints progress to stderr and failures
    // to stdout would otherwise hide its own cause (effigy#364).
    if !stderr.trim().is_empty() {
        error = error.evidence_output("stderr", stderr);
    }
    if !stdout.trim().is_empty() {
        error = error.evidence_output("stdout", stdout);
    }
    error.next_action(TASK_COMMAND_FAILURE_NEXT)
}

/// The next step for a failed task command. The text `next:` line and the
/// `--json` `error.human.next_action` both take it from here.
pub(in crate::runner) const TASK_COMMAND_FAILURE_NEXT: &str =
    "read the output above, fix the cause, then run the command again";

/// The line Effigy's exec layer writes to stderr when its own deadline stops a
/// command. The rest of that line (the duration, the reaper note) is noise to
/// a person.
const COMMAND_TIMEOUT_MARKER: &str = "[effigy] command timed out";

/// The next step after a command hit its deadline.
const COMMAND_TIMEOUT_NEXT: &str =
    "run the command again; if it keeps timing out, check what it is waiting on";

/// Whether a next step is one of the generic advice lines a failed command
/// carries. A wrapper that states its own next step drops these.
pub(in crate::runner) fn is_generic_command_next(next: &str) -> bool {
    next == TASK_COMMAND_FAILURE_NEXT || next == COMMAND_TIMEOUT_NEXT
}

/// The deadline marker in stderr, read as the timeout it reports: the duration
/// Effigy stopped after, when the marker names one, and the stderr that is
/// left. A retained-output path stays, because a person can open that file.
/// The reaper note and the bare `stderr:` header of Effigy's own sentence do
/// not.
fn command_timeout(stderr: &str) -> Option<(Option<String>, String)> {
    let mut duration = None;
    let mut timed_out = false;
    let mut kept = Vec::new();
    for line in stderr.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(COMMAND_TIMEOUT_MARKER) {
            timed_out = true;
            duration = rest
                .trim_start()
                .strip_prefix("after ")
                .and_then(|after| after.split(':').next())
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            if let Some((_, path)) = trimmed.split_once("output retained at ") {
                kept.push(format!("output retained at {path}"));
            }
        } else if !trimmed.is_empty() && trimmed != "stderr:" && trimmed != "stdout:" {
            kept.push(line.to_owned());
        }
    }
    timed_out.then(|| (duration, kept.join("\n")))
}

fn task_command_timeout_human(
    command: &str,
    stdout: &str,
    duration: Option<&str>,
    stderr: &str,
) -> effigy_ui::HumanError {
    let reason = match duration {
        Some(duration) => {
            format!("it did not finish before its deadline, so Effigy stopped it after {duration}")
        }
        None => "it did not finish before its deadline, so Effigy stopped it".to_owned(),
    };
    let mut error =
        effigy_ui::HumanError::new(format!("command `{command}` timed out")).evidence(reason);
    if !stderr.trim().is_empty() {
        error = error.evidence_output("stderr", stderr);
    }
    if !stdout.trim().is_empty() {
        error = error.evidence_output("stdout", stdout);
    }
    error.next_action(COMMAND_TIMEOUT_NEXT)
}

/// A wrapper's sentence around a child failure: what the wrapper was doing,
/// the child's own failure as evidence, and the next action. Sections stay on
/// their own lines so a reader (and `human_error`) can tell them apart.
pub(in crate::runner) fn child_failure_text(
    context: &str,
    child: &effigy_ui::HumanError,
    next: &str,
) -> String {
    let mut text = format!("{context}: {}", child.what_failed());
    for line in child.evidence_lines() {
        text.push_str("\n  ");
        text.push_str(line);
    }
    text.push_str("\nnext: ");
    text.push_str(next);
    text
}

/// The lock refusal as three facts: the holder and the wait, then the next
/// commands. `remediation` is the one rendering both paths share, so the text a
/// person reads can never drift from the text `Display` produces.
fn lock_conflict_human(
    details: &effigy_core::task_lock::TaskLockConflict,
) -> effigy_ui::HumanError {
    match details.remediation.split_once(". ") {
        Some((what_failed, next)) => effigy_ui::HumanError::new(what_failed).next_action(next),
        None => effigy_ui::HumanError::new(&details.remediation),
    }
}

/// Adapter for command envelopes produced by older or external binaries.
fn legacy_payload_human(
    rendered: &str,
    details: Option<&serde_json::Value>,
) -> effigy_ui::HumanError {
    let Some(details) = details else {
        return text_payload_human(rendered);
    };
    if let Some(human) = details
        .get("error")
        .and_then(|error| error.get("human"))
        .filter(|human| human.is_object())
    {
        return embedded_human_error(human);
    }
    match details.get("schema").and_then(serde_json::Value::as_str) {
        Some("effigy.task.run.v1") => {
            let task = details
                .get("task")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("task");
            let mut human = effigy_ui::HumanError::new(format!("task `{task}` failed"));
            if let Some(code) = details.get("exit_code").and_then(serde_json::Value::as_i64) {
                human = human.evidence(format!("exit_code: {code}"));
            }
            if let Some(stderr) = details.get("stderr").and_then(serde_json::Value::as_str) {
                human = human.evidence_output("stderr", stderr);
            }
            if let Some(stdout) = details.get("stdout").and_then(serde_json::Value::as_str) {
                human = human.evidence_output("stdout", stdout);
            }
            human.next_action(TASK_COMMAND_FAILURE_NEXT)
        }
        Some("effigy.run.v1" | "effigy.deploy.apply.v1") => {
            let message = details
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("command failed (json output available)");
            let human = effigy_ui::HumanError::new(effigy_ui::human::bound_text(
                message,
                effigy_ui::human::RELAY_MAX_BYTES,
            ));
            match details
                .get("next_action")
                .and_then(serde_json::Value::as_str)
            {
                Some(action) => human.next_action(action),
                None => human,
            }
        }
        Some("effigy.gateway.status.v1") => {
            let message = details
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("gateway status failed");
            let human = effigy_ui::HumanError::new(effigy_ui::human::bound_text(
                message,
                effigy_ui::human::RELAY_MAX_BYTES,
            ));
            match details.get("recovery").and_then(serde_json::Value::as_str) {
                Some(action) => human.next_action(action),
                None => human,
            }
        }
        Some("effigy.container.activation.v1") | None
            if details.get("phase").and_then(serde_json::Value::as_str)
                == Some("detached_activation") =>
        {
            let cause = details
                .get("cause")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("container activation failed");
            let mut human = effigy_ui::HumanError::new(effigy_ui::human::bound_text(
                cause,
                effigy_ui::human::RELAY_MAX_BYTES,
            ));
            if let Some(message) = details.get("message").and_then(serde_json::Value::as_str) {
                human = human.evidence(message);
            }
            if let Some(phase) = details.get("phase").and_then(serde_json::Value::as_str) {
                human = human.evidence(format!("phase: {phase}"));
            }
            if let Some(stop) = details.get("stop").and_then(serde_json::Value::as_str) {
                human = human.next_action(stop);
            }
            human
        }
        _ => effigy_ui::HumanError::new("command failed (json output available)"),
    }
}

fn legacy_exit_status(failure: &LegacyCommandFailure) -> Option<i32> {
    failure
        .value
        .as_ref()?
        .get("exit_code")?
        .as_i64()
        .and_then(|code| i32::try_from(code).ok())
        .filter(|code| *code != 0)
}

/// The three facts a payload already carries as its own rendered human block.
///
/// A payload that is a whole `--json` envelope names what failed, its evidence
/// and its next step under `error.human`; reading that block is the same value
/// the inner command printed, so the outer form cannot drift from it.
fn embedded_human_error(human: &serde_json::Value) -> effigy_ui::HumanError {
    let text = |key: &str| {
        human
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let mut error = effigy_ui::HumanError::new(effigy_ui::human::bound_text(
        text("what_failed").unwrap_or("the command failed"),
        effigy_ui::human::RELAY_MAX_BYTES,
    ));
    for line in human
        .get("evidence")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        error = error.evidence(line);
    }
    // A structured producer's `Details:` entries travel with the block, so a
    // relay re-renders the same machine facts instead of dropping them
    // (effigy#1090). An older payload simply has no `details` key.
    for entry in human
        .get("details")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let field = |key: &str| {
            entry
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
        };
        error = error.detail(field("label"), field("value"));
    }
    match text("next_action") {
        Some(action) => error.next_action(action),
        None => error,
    }
}

/// A command payload that is text, not a JSON object. The text prints as
/// written, so the first line says what failed and the last `next:` line is
/// the action. The `--json` form carries that same action, not `null`.
fn text_payload_human(rendered: &str) -> effigy_ui::HumanError {
    human_error_from_lines(rendered, false)
}

/// Lift a rendered refusal into the three facts without inventing any.
fn human_error_from_display(rendered: &str) -> effigy_ui::HumanError {
    human_error_from_lines(rendered, true)
}

fn human_error_from_lines(rendered: &str, include_evidence: bool) -> effigy_ui::HumanError {
    let mut lines = rendered.lines();
    let first = if include_evidence {
        lines.next()
    } else {
        lines.by_ref().find(|line| !line.trim().is_empty())
    };
    let raw_what_failed = first
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .unwrap_or("the command failed");
    let what_failed = raw_what_failed
        .strip_prefix("[error]")
        .map(str::trim_start)
        .filter(|line| !line.is_empty())
        .unwrap_or(raw_what_failed);
    let mut error = effigy_ui::HumanError::new(effigy_ui::human::bound_text(
        what_failed,
        effigy_ui::human::RELAY_MAX_BYTES,
    ));
    if !include_evidence {
        if let Some(action) = first.and_then(|line| line.trim().strip_prefix("next:")) {
            if !action.trim().is_empty() {
                error = error.next_action(action.trim());
            }
        }
    }
    for line in lines.map(str::trim).filter(|line| !line.is_empty()) {
        match line.strip_prefix("next:") {
            Some(action) if include_evidence || !action.trim().is_empty() => {
                error = error.next_action(action.trim())
            }
            Some(_) => {}
            None if include_evidence => {
                let mut cleaned = line;
                while let Some(rest) = cleaned.strip_prefix("cause:") {
                    cleaned = rest.trim_start();
                }
                if !cleaned.is_empty() {
                    error = error.evidence(cleaned);
                }
            }
            None => {}
        }
    }
    error
}

impl From<TaskError> for RunnerError {
    fn from(value: TaskError) -> Self {
        Self::Task(value)
    }
}

impl From<effigy_ui::UiError> for RunnerError {
    fn from(value: effigy_ui::UiError) -> Self {
        Self::Ui(value.to_string())
    }
}

/// The tasks crate's two failure classes keep their runner class: a refused
/// request stays `TaskInvocation`; a renderer refusal stays `Ui`.
impl From<effigy_tasks::EffigyTasksError> for RunnerError {
    fn from(value: effigy_tasks::EffigyTasksError) -> Self {
        match value {
            effigy_tasks::EffigyTasksError::Message(message) => Self::task_invocation(message),
            effigy_tasks::EffigyTasksError::Render(error) => Self::from(error),
        }
    }
}

impl From<ResolveError> for RunnerError {
    fn from(value: ResolveError) -> Self {
        Self::Resolve(value)
    }
}

impl From<ProcessManagerError> for RunnerError {
    fn from(value: ProcessManagerError) -> Self {
        Self::ManagedProcess(value)
    }
}

impl From<EnvSchemaError> for RunnerError {
    fn from(value: EnvSchemaError) -> Self {
        Self::EnvSchema(value)
    }
}

impl From<EffigyRuntimeError> for RunnerError {
    fn from(value: EffigyRuntimeError) -> Self {
        match value {
            EffigyRuntimeError::Cwd(error) => Self::Cwd(error),
            EffigyRuntimeError::Ui(message) => Self::Ui(message),
            EffigyRuntimeError::TaskInvocation(message) => {
                if is_colima_runtime_unresponsive(&message)
                    && !message.contains(COLIMA_UNRESPONSIVE_HEADLINE)
                {
                    Self::TaskInvocation(colima_unresponsive_message(None, "", &message))
                } else {
                    Self::TaskInvocation(message)
                }
            }
            EffigyRuntimeError::PartialVolumeCleanup {
                report,
                output_json,
            } => {
                let human = effigy_ui::HumanError::new("volume cleanup was partial");
                if output_json {
                    Self::structured_json(report.json, true, human, None)
                } else {
                    Self::structured_text(report.success_text, human, None)
                }
            }
            EffigyRuntimeError::PartialContainerDown {
                report,
                errors,
                output_json,
            } => {
                let human = errors.iter().fold(
                    effigy_ui::HumanError::new("container teardown did not complete")
                        .evidence(&report.success_text),
                    |human, error| human.evidence(error),
                );
                if output_json {
                    Self::structured_json(report.json, false, human, None)
                } else {
                    let text = format!("{}\n{}", report.success_text, errors.join("\n"));
                    Self::structured_text(text, human, None)
                }
            }
            EffigyRuntimeError::Unavailable { capability, detail } => {
                Self::environment_unavailable(capability.label(), detail)
            }
            EffigyRuntimeError::TaskCommandLaunch { command, error } => {
                Self::TaskCommandLaunch { command, error }
            }
        }
    }
}

impl From<ManagedError> for RunnerError {
    fn from(value: ManagedError) -> Self {
        match value {
            ManagedError::Cwd(error) => Self::Cwd(error),
            ManagedError::TaskInvocation(message) => Self::TaskInvocation(message),
            ManagedError::Ui(message) => Self::Ui(message),
            ManagedError::Process(error) => Self::ManagedProcess(error),
            ManagedError::TaskManagedUnsupportedMode { task, mode } => {
                Self::TaskManagedUnsupportedMode { task, mode }
            }
            ManagedError::TaskHasConcurrentWithoutMode { task } => Self::TaskInvocation(format!(
                "task '{task}' declares `concurrent = [...]` but does not set `mode = \"tui\"`; \
                     either add `mode = \"tui\"` (TUI runs concurrent entries as tabs) or move \
                     the concurrent entries to `[[containers.<name>.host_processes]]` for non-TUI \
                     lifecycle-bound supervisors"
            )),
            ManagedError::TaskManagedProfileNotFound {
                task,
                profile,
                available,
            } => Self::TaskManagedProfileNotFound {
                task,
                profile,
                available,
            },
            ManagedError::TaskManagedProfileEmpty { task, profile } => {
                Self::TaskManagedProfileEmpty { task, profile }
            }
            ManagedError::TaskManagedProcessInvalidDefinition {
                task,
                process,
                detail,
            } => Self::TaskManagedProcessInvalidDefinition {
                task,
                process,
                detail,
            },
            ManagedError::TaskManagedTaskReferenceInvalid {
                task,
                process,
                reference,
                detail,
            } => Self::TaskManagedTaskReferenceInvalid {
                task,
                process,
                reference,
                detail,
            },
            ManagedError::TaskManagedNonZeroExit {
                task,
                profile,
                processes,
            } => Self::TaskManagedNonZeroExit {
                task,
                profile,
                processes,
            },
        }
    }
}

impl From<effigy_containers::ContainerPolicyError> for RunnerError {
    fn from(value: effigy_containers::ContainerPolicyError) -> Self {
        match value {
            effigy_containers::ContainerPolicyError::Manifest(error) => {
                Self::task_invocation(error.to_string())
            }
            effigy_containers::ContainerPolicyError::Catalog(error) => {
                Self::task_invocation(error.to_string())
            }
            effigy_containers::ContainerPolicyError::TaskInvocation(message) => {
                Self::task_invocation(message)
            }
            effigy_containers::ContainerPolicyError::PredecessorUnsettled { run, effects } => {
                Self::PredecessorUnsettled {
                    run,
                    effects,
                    context: Some("container render"),
                }
            }
            effigy_containers::ContainerPolicyError::Read { path, error } => {
                Self::task_invocation_failed_read(&path, error)
            }
        }
    }
}

impl From<effigy_release::ReleaseError> for RunnerError {
    fn from(value: effigy_release::ReleaseError) -> Self {
        Self::task_invocation(value.to_string())
    }
}

/// Lifts `RoutingError` from the `catalog/**` routing surface into the
/// existing `RunnerError::Task*` variants. Shapes are kept identical so
/// this is a mechanical variant-to-variant map; the `Manifest` wrapper
/// variant bridges catalog's own load path (card `245` Part B) by
/// delegating through the existing `ManifestError` → `RunnerError`
/// mapping. Card `246` will move this impl to a shim once `catalog/**`
/// extracts into `effigy-routing`.
impl From<RoutingError> for RunnerError {
    fn from(value: RoutingError) -> Self {
        match value {
            RoutingError::TaskCatalogsMissing { root } => Self::TaskCatalogsMissing { root },
            RoutingError::TaskCatalogAliasConflict {
                alias,
                first_path,
                second_path,
            } => Self::TaskCatalogAliasConflict {
                alias,
                first_path,
                second_path,
            },
            RoutingError::TaskCatalogMemberInvalid { .. } => {
                Self::TaskInvocation(value.to_string())
            }
            RoutingError::TaskCatalogPrefixNotFound { prefix, available } => {
                Self::TaskCatalogPrefixNotFound { prefix, available }
            }
            RoutingError::TaskNotFound { name, path } => Self::TaskNotFound { name, path },
            RoutingError::TaskNotFoundAny { name, catalogs } => {
                Self::TaskNotFoundAny { name, catalogs }
            }
            RoutingError::TaskAmbiguous { name, candidates } => {
                Self::TaskAmbiguous { name, candidates }
            }
            RoutingError::Manifest(error) => map_manifest_error(error),
        }
    }
}

/// Lifts `ScanError` from `effigy-scan` into `RunnerError` at the
/// runner's edge. Job-8 pattern — see also `effigy-process`,
/// `effigy-ui`, `effigy-managed`, `effigy-env`, `effigy-routing`.
/// The `Invocation` variant covers the 20 call sites that previously
/// constructed `RunnerError::task_invocation(...)` directly. The
/// `Manifest` variant bridges scan's option-loading path through the
/// existing `ManifestError` → `RunnerError` mapping.
impl From<ScanError> for RunnerError {
    fn from(value: ScanError) -> Self {
        match value {
            ScanError::Invocation(message) => Self::TaskInvocation(message),
            ScanError::Manifest(error) => map_manifest_error(error),
            ScanError::BudgetExhausted { .. }
            | ScanError::NonUtf8Path { .. }
            | ScanError::NonUtf8Contents { .. }
            | ScanError::ReadFailed { .. } => Self::TaskInvocation(value.to_string()),
        }
    }
}

impl From<ManifestError> for RunnerError {
    fn from(value: ManifestError) -> Self {
        map_manifest_error(value)
    }
}

fn map_manifest_error(error: ManifestError) -> RunnerError {
    match error {
        ManifestError::Read { path, error } => RunnerError::TaskManifestRead { path, error },
        ManifestError::Parse { path, error } => {
            let stale_local_install = stale_repo_local_install(&path).map(Box::new);
            RunnerError::TaskManifestParse {
                path,
                error,
                stale_local_install,
            }
        }
        ManifestError::Compose { path, detail } => {
            RunnerError::TaskManifestCompose { path, detail }
        }
        ManifestError::Render { path, detail } => {
            RunnerError::task_invocation_failed_render(&path, detail)
        }
    }
}

/// Lifts `BuiltinError` from `effigy-builtin` into `RunnerError` at
/// the runner's edge. Variant shapes mirror one-for-one (card 250),
/// with the `Manifest` variant bridging through
/// `map_manifest_error` to match the pattern used by `ScanError` and
/// `RoutingError`.
impl From<effigy_builtin::BuiltinError> for RunnerError {
    fn from(value: effigy_builtin::BuiltinError) -> Self {
        use effigy_builtin::BuiltinError as B;
        match value {
            B::TaskInvocation(message) => Self::TaskInvocation(message),
            B::Ui(message) => Self::Ui(message),
            B::TaskManifestCompose { path, detail } => Self::TaskManifestCompose { path, detail },
            B::TaskCommandLaunch { command, error } => Self::TaskCommandLaunch { command, error },
            B::TaskLockConflict(details) => Self::TaskLockConflict(details),
            B::BuiltinTestNonZero {
                failures,
                cancelled,
                rendered,
            } => Self::BuiltinTestNonZero {
                failures,
                cancelled,
                rendered,
            },
            B::BuiltinScanNonZero {
                finding_count,
                rendered,
            } => Self::BuiltinScanNonZero {
                finding_count,
                rendered,
            },
            B::DoctorNonZero {
                error_count,
                rendered,
            } => Self::DoctorNonZero {
                error_count,
                rendered,
            },
            B::CommandJsonFailure { rendered } => Self::legacy_command_failure(rendered),
            B::StructuredCommandFailure(failure) => Self::StructuredCommandFailure(failure),
            B::TaskJsonFailure(failure) => Self::TaskJsonFailure(failure),
            B::Manifest(error) => map_manifest_error(error),
            B::Managed(error) => Self::from(error),
            B::Routing(error) => Self::from(error),
            B::Scan(error) => Self::from(error),
        }
    }
}

/// Lifts `DoctorError` from `effigy-doctor` into `RunnerError` at the
/// runner's edge (card 254). Mirrors the `From<BuiltinError>` pattern.
impl From<effigy_doctor::DoctorError> for RunnerError {
    fn from(value: effigy_doctor::DoctorError) -> Self {
        use effigy_doctor::DoctorError as D;
        match value {
            D::DoctorNonZero {
                error_count,
                rendered,
            } => Self::DoctorNonZero {
                error_count,
                rendered,
            },
            D::TaskInvocation(message) => Self::TaskInvocation(message),
            D::Ui(message) => Self::Ui(message),
            D::CommandJsonFailure { rendered } => Self::legacy_command_failure(rendered),
            D::StructuredCommandFailure(failure) => Self::StructuredCommandFailure(failure),
            D::TaskJsonFailure(failure) => Self::TaskJsonFailure(failure),
            D::Manifest(error) => map_manifest_error(error),
            D::Scan(error) => Self::from(error),
            D::Routing(error) => Self::from(error),
            D::BudgetExhausted { phase } => {
                Self::TaskInvocation(format!("doctor budget exhausted during {phase}"))
            }
        }
    }
}

impl From<effigy_containers::exec::ContainerExecError> for RunnerError {
    fn from(value: effigy_containers::exec::ContainerExecError) -> Self {
        match value {
            effigy_containers::exec::ContainerExecError::Launch { command, error } => {
                Self::TaskCommandLaunch { command, error }
            }
            effigy_containers::exec::ContainerExecError::Refusal { command, reason } => {
                Self::TaskInvocation(format!("{command} refused: {reason}"))
            }
            failure @ effigy_containers::exec::ContainerExecError::Terminated { .. } => {
                Self::TaskInvocation(failure.to_string())
            }
            effigy_containers::exec::ContainerExecError::Failure {
                command,
                code,
                stdout,
                stderr,
            } => map_container_exec_failure(command, code, stdout, stderr),
        }
    }
}

/// Colima prints this when a profile is still listed as running but its
/// runtime state can no longer be read (for example after an external disk
/// briefly dropped off).
const COLIMA_UNRESPONSIVE_MARKER: &str = "error retrieving current runtime: empty value";

pub(in crate::runner) const COLIMA_UNRESPONSIVE_HEADLINE: &str =
    "The Colima container machine stopped responding";

pub(in crate::runner) const COLIMA_UNRESPONSIVE_NEXT: &str =
    "run `effigy container profile repair` to restart it and keep its data. This interrupts every project using the profile.";

pub(in crate::runner) fn is_colima_runtime_unresponsive(text: &str) -> bool {
    text.to_ascii_lowercase()
        .contains(COLIMA_UNRESPONSIVE_MARKER)
}

pub(in crate::runner) fn colima_unresponsive_message(
    command: Option<&str>,
    stdout: &str,
    stderr: &str,
) -> String {
    let mut message = match command {
        Some(command) => format!("{COLIMA_UNRESPONSIVE_HEADLINE} while running `{command}`."),
        None => format!("{COLIMA_UNRESPONSIVE_HEADLINE}."),
    };
    message.push_str("\nnext: ");
    message.push_str(COLIMA_UNRESPONSIVE_NEXT);
    effigy_ui::human::push_non_empty_streams(&mut message, stdout, stderr);
    message
}

fn map_container_exec_failure(
    command: String,
    code: Option<i32>,
    stdout: String,
    stderr: String,
) -> RunnerError {
    let lowered = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    if lowered.contains(COLIMA_UNRESPONSIVE_MARKER) {
        return RunnerError::TaskInvocation(colima_unresponsive_message(
            Some(&command),
            &stdout,
            &stderr,
        ));
    }
    if lowered.contains("no space left on device") {
        let mut message = format!(
            "Container runtime storage is out of space or inodes while running `{command}`.\nnext: check `effigy container profile status`; `effigy container profile resize` stops and restarts the managed profile and may irreversibly grow a disk below target. Then retry the Effigy command. If disk pressure remains, inspect `effigy container cache list --global` and prune purge-safe caches with `effigy container cache prune --global --yes`."
        );
        effigy_ui::human::push_non_empty_streams(&mut message, &stdout, &stderr);
        return RunnerError::TaskInvocation(message);
    }

    if let Some(absence) = effigy_containers::exec::EngineAbsence::observed_in(&stdout, &stderr) {
        return map_engine_absence_failure(&command, absence, &stdout, &stderr);
    }
    if code.is_none() && stderr.contains("\nnext:") {
        return RunnerError::TaskInvocation(stderr.trim().to_owned());
    }

    RunnerError::TaskCommandFailure {
        command,
        code,
        stdout,
        stderr,
    }
}

fn map_engine_absence_failure(
    command: &str,
    absence: effigy_containers::exec::EngineAbsence,
    stdout: &str,
    stderr: &str,
) -> RunnerError {
    if stderr.contains("\nnext:") {
        return RunnerError::TaskInvocation(stderr.trim().to_owned());
    }
    let (headline, next) = match absence {
        effigy_containers::exec::EngineAbsence::Colima {
            profile: Some(profile),
        } => (
            format!("Colima profile `{profile}` is not running"),
            format!(
                "start it with `colima start --profile {profile}` or run `effigy container up`"
            ),
        ),
        effigy_containers::exec::EngineAbsence::Colima { profile: None } => (
            "Colima is not running".to_owned(),
            "start it with `colima start` or run `effigy container up`".to_owned(),
        ),
        effigy_containers::exec::EngineAbsence::DockerDaemon => (
            "Docker daemon is not running".to_owned(),
            "start Docker Desktop or the Docker daemon, then retry".to_owned(),
        ),
        other => (
            format!("{other} is not running"),
            "start the container runtime, then retry".to_owned(),
        ),
    };
    let mut message = format!("{headline}\ncommand: `{command}`");
    effigy_ui::human::push_non_empty_streams(&mut message, stdout, stderr);
    message.push_str(&format!("\nnext: {next}"));
    RunnerError::TaskInvocation(message)
}

#[cfg(test)]
#[path = "error/tests.rs"]
mod tests;

impl From<super::gateway_client::GatewayClientError> for RunnerError {
    fn from(error: super::gateway_client::GatewayClientError) -> Self {
        Self::GatewayClient {
            operation: error.step(),
            detail: error.reason().to_owned(),
            observation_unknown: error.observation_unknown(),
        }
    }
}
