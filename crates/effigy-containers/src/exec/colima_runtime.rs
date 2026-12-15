//! Effigy's runtime-backend seam over `barge_containers::colima`.
//!
//! Docker and Colima-nerdctl selection, and the policy-scoped runtime command
//! runners, stay here. Colima lifecycle, observation, recovery and maintenance
//! go through the one Barge handle that `crate::colima::colima_handle` builds.

use std::ffi::OsString;
use std::io::IsTerminal as _;
use std::path::Path;
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use barge_containers::colima::compose_service_mounts_host_ssh_agent;
use barge_containers::colima::{
    colima_profile_force_stop_advice_for, colima_profile_recovery_advice as barge_recovery_advice,
    nerdctl_profile_names_for_all_states, ssh_agent_bring_up_decision_for, CallerContext,
    ColimaError, ColimaProfileBringupGuard as BargeBringupGuard,
};

pub use barge_containers::colima::{
    format_timeout_duration, ColimaAdviceMode, ColimaProfileEntry, ColimaRecoveryPhase,
    ColimaRecoveryProgress, ColimaRecoveryReport, HealthCheckPidFilePrune, SshAgentSocketHealth,
    SshAgentSocketOutcome, SshAgentSymlinkRepair, HEALTHCHECK_PIDFILE_PATTERN,
    HEALTHCHECK_PIDFILE_STALE_MINUTES, HEALTHCHECK_TASK_ROOT,
};

use super::implementation::ContainerExecError;
use super::process::{
    format_args, run_command_capture_allow_failure_with_deadline,
    run_command_capture_with_absolute_deadline, run_command_capture_with_timeout,
};
use crate::{
    compose::{resolve_compose_backend_for_repo, resolve_host_cli_program, ComposeBackend},
    user_global_colima_profile, BackendId, ContainerBackendDetection, ContainerManager,
    ContainerManagerError, EffectiveContainerPolicy, DEFAULT_COLIMA_PROFILE,
};

/// Bound for the `container up` prune of leaked nerdctl health-check pid
/// files. A profile holding the leak needs a few seconds to walk and delete
/// its files; a clean profile walks a handful.
const HEALTHCHECK_PIDFILE_PRUNE_TIMEOUT: Duration = Duration::from_secs(30);

/// Held shared advisory lock guarding a Colima profile against concurrent
/// lifecycle changes while a container bring-up or Compose activation is in
/// flight. Empty when the repository does not use Colima.
#[derive(Debug)]
pub struct ColimaProfileBringupGuard(Option<BargeBringupGuard>);

impl ColimaProfileBringupGuard {
    fn none() -> Self {
        Self(None)
    }

    /// Whether this guard holds a profile lock.
    pub fn is_locked(&self) -> bool {
        self.0.as_ref().is_some_and(BargeBringupGuard::is_locked)
    }
}

/// What one managed-profile ensure did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColimaEnsureReport {
    /// The profile was not running, so this call started it.
    pub started: bool,
    /// The profile was created by this call. Every owned container admitted
    /// against the previous profile is gone or stale, so a retained container
    /// admission recorded earlier is void.
    pub profile_created_or_restarted: bool,
}

impl ColimaEnsureReport {
    fn from_barge(report: &barge_containers::colima::ColimaEnsureReport) -> Self {
        Self {
            started: report.started,
            profile_created_or_restarted: report.profile_created_or_restarted,
        }
    }
}

/// Runtime and VM state for a named Colima profile, including profiles that
/// cannot be used with nerdctl.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColimaProfileInfo {
    /// Colima's profile status, compared case-insensitively with `running`.
    pub status: String,
    /// Explicit Colima runtime, or `None` for older/mocked output.
    pub runtime: Option<String>,
}

impl ColimaProfileInfo {
    /// Whether this profile can be used through Colima's nerdctl interface.
    pub fn supports_nerdctl(&self) -> bool {
        self.runtime
            .as_deref()
            .is_none_or(|runtime| runtime.is_empty() || runtime.eq_ignore_ascii_case("containerd"))
    }

    /// Whether Colima reports the profile's VM as running.
    pub fn is_running(&self) -> bool {
        self.status.eq_ignore_ascii_case("running")
    }
}

/// Runtime and VM state observed for the policy's backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeObservation {
    Running,
    Stopped,
    Unavailable { detail: String },
}

/// Whether Colima recovery guidance targets a person at a terminal or an automated caller.
pub fn colima_advice_mode() -> ColimaAdviceMode {
    let flag = |name: &str| std::env::args_os().any(|arg| arg == name);
    let mut context = CallerContext::default();
    context.stdin_is_terminal = std::io::stdin().is_terminal();
    context.stdout_is_terminal = std::io::stdout().is_terminal();
    context.json_output = flag("--json");
    context.in_ci = std::env::var_os("CI").is_some();
    context.in_managed_pane = effigy_ui::steps::in_managed_pane();
    context.prompt_allowed = !flag("--no-prompt") && effigy_ui::steps::interactive_prompt_allowed();
    ColimaAdviceMode::for_caller(context)
}

/// Renders a guarded force-stop hint for refusals that require manual cleanup.
pub fn colima_profile_force_stop_advice(profile: &str, mode: ColimaAdviceMode) -> String {
    colima_profile_force_stop_advice_for("Effigy", profile, mode)
}

/// Renders recovery guidance without suggesting profile-wide actions to automation.
pub fn colima_profile_recovery_advice(profile: &str, mode: ColimaAdviceMode) -> String {
    barge_recovery_advice(profile, mode)
}

fn colima_for() -> Result<barge_containers::colima::Colima, ContainerExecError> {
    crate::colima::colima_handle().map_err(|detail| ContainerExecError::Failure {
        command: "Colima managed profile".to_owned(),
        code: None,
        stdout: String::new(),
        stderr: detail,
    })
}

/// Map a Barge Colima error onto Effigy's container failure. Timeouts keep the
/// `command timed out` wording that Effigy's timeout classification reads.
fn colima_error(error: ColimaError) -> ContainerExecError {
    match error {
        ColimaError::CommandFailed {
            operation,
            status,
            stdout,
            stderr,
        } => match status.code() {
            Some(code) => ContainerExecError::Failure {
                command: operation.to_owned(),
                code: Some(code),
                stdout,
                stderr,
            },
            None => ContainerExecError::Terminated {
                command: operation.to_owned(),
                status,
                stdout,
                stderr,
            },
        },
        ColimaError::Timeout { operation, timeout } => ContainerExecError::Failure {
            command: operation.to_owned(),
            code: None,
            stdout: String::new(),
            stderr: format!(
                "command timed out after {}",
                format_timeout_duration(timeout)
            ),
        },
        ColimaError::Refused { operation, message } => ContainerExecError::Failure {
            command: operation.to_owned(),
            code: None,
            stdout: String::new(),
            stderr: message,
        },
        other => ContainerExecError::Failure {
            command: "colima".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: other.to_string(),
        },
    }
}

/// Barge refuses Colima probes off macOS. A host with no macOS Colima has no
/// managed runtime to observe, so the probe reports it unavailable, as a missing
/// `colima` binary always did, instead of a failed command.
fn unsupported_platform_observation(error: &ColimaError) -> Option<RuntimeObservation> {
    match error {
        ColimaError::UnsupportedPlatform { .. } => Some(RuntimeObservation::Unavailable {
            detail: error.to_string(),
        }),
        _ => None,
    }
}

/// Take the bring-up lock for a Colima-backed repository; other backends hold none.
pub fn acquire_colima_profile_bringup_guard(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<ColimaProfileBringupGuard, ContainerExecError> {
    if resolve_compose_backend_for_repo(repo_root, policy) != ComposeBackend::ColimaNerdctl {
        return Ok(ColimaProfileBringupGuard::none());
    }
    let guard = colima_for()?
        .acquire_bringup_guard(&policy.profile)
        .map_err(colima_error)?;
    Ok(ColimaProfileBringupGuard(Some(guard)))
}

pub fn ensure_colima_running(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<bool, ContainerExecError> {
    Ok(ensure_colima_running_report(policy, repo_root)?.started)
}

/// The one entry point for a managed Colima profile: create it when it does not
/// exist and start it when stopped. A running profile is never stopped or
/// restarted here unless interactive idle `mountInotify` migration applies.
pub fn ensure_colima_running_report(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<ColimaEnsureReport, ContainerExecError> {
    Ok(ensure_colima_profile(policy, repo_root, colima_advice_mode())?.0)
}

/// Ensure the managed profile and print what Barge reports: warnings, then the
/// creation or start notice. The health-check pid-file prune never fails the
/// bring-up.
fn ensure_colima_profile(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
    advice_mode: ColimaAdviceMode,
) -> Result<(ColimaEnsureReport, ColimaProfileBringupGuard), ContainerExecError> {
    let (report, guard) = colima_for()?
        .ensure_profile_running(&policy.profile, None, advice_mode)
        .map_err(colima_error)?;
    for warning in &report.warnings {
        eprintln!("[warn] {warning}");
    }
    if report.profile_created_or_restarted {
        eprintln!(
            "[info] {}",
            crate::colima::colima_profile_creation_notice(&policy.profile)
        );
    } else if report.started {
        eprintln!(
            "[info] {}",
            crate::colima::colima_profile_start_notice(&policy.profile)
        );
    }
    maintain_health_check_pid_files(policy, repo_root);
    Ok((
        ColimaEnsureReport::from_barge(&report),
        ColimaProfileBringupGuard(Some(guard)),
    ))
}

/// `container up`'s bounded prune of the pid files nerdctl 2.3.1 health checks
/// leak into the VM's `/run` (effigy#291). It never fails the bring-up and says
/// nothing when it succeeds: a failed prune warns, and the explicit
/// `container profile prune-health-pid-files` reports the counts.
fn maintain_health_check_pid_files(policy: &EffectiveContainerPolicy, repo_root: &Path) {
    let deadline = Instant::now() + HEALTHCHECK_PIDFILE_PRUNE_TIMEOUT;
    if let Err(error) = prune_stale_health_check_pidfiles(&policy.profile, repo_root, deadline) {
        eprintln!(
            "[warn] Colima profile `{}`: stale nerdctl health-check pid-file prune skipped: {error}. `effigy container profile prune-health-pid-files --profile {}` runs it on request",
            policy.profile, policy.profile
        );
    }
}

/// Prune stale nerdctl health-check pid files in the profile, bounded by `deadline`.
pub fn prune_stale_health_check_pidfiles(
    profile: &str,
    repo_root: &Path,
    deadline: Instant,
) -> Result<HealthCheckPidFilePrune, ContainerExecError> {
    let timeout = deadline.saturating_duration_since(Instant::now());
    colima_for()?
        .prune_health_check_pidfiles(profile, repo_root, timeout)
        .map_err(colima_error)
}

pub fn ensure_runtime_backend_running(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<bool, ContainerExecError> {
    Ok(ensure_runtime_backend_running_report(policy, repo_root)?.started)
}

pub fn ensure_runtime_backend_running_for_bringup(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<(bool, ColimaProfileBringupGuard), ContainerExecError> {
    let (report, guard) = ensure_runtime_backend_running_report_for_bringup(policy, repo_root)?;
    Ok((report.started, guard))
}

pub fn ensure_runtime_backend_running_report(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<ColimaEnsureReport, ContainerExecError> {
    Ok(ensure_runtime_backend_running_report_for_bringup(policy, repo_root)?.0)
}

pub fn ensure_runtime_backend_running_report_for_bringup(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<(ColimaEnsureReport, ColimaProfileBringupGuard), ContainerExecError> {
    match resolve_compose_backend_for_repo(repo_root, policy) {
        ComposeBackend::Docker => {
            let output = run_runtime_command_capture_for_policy_allow_failure(
                repo_root,
                policy,
                &[OsString::from("ps")],
            )?;
            if output.status.success() {
                Ok((
                    ColimaEnsureReport::default(),
                    ColimaProfileBringupGuard::none(),
                ))
            } else {
                let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
                let raw_stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                let stderr = if crate::exec::EngineAbsence::observed_in(&stdout, &raw_stderr)
                    == Some(crate::exec::EngineAbsence::DockerDaemon)
                {
                    let mut lines = vec!["Docker daemon is not running".to_owned()];
                    let trimmed = raw_stderr.trim();
                    if !trimmed.is_empty() {
                        lines.push(format!("stderr: {trimmed}"));
                    }
                    lines.push(
                        "next: start Docker Desktop or the Docker daemon, then retry".to_owned(),
                    );
                    lines.join("\n")
                } else {
                    raw_stderr
                };
                Err(ContainerExecError::Failure {
                    command: "docker ps".to_owned(),
                    code: output.status.code(),
                    stdout,
                    stderr,
                })
            }
        }
        ComposeBackend::ColimaNerdctl => {
            ensure_colima_profile(policy, repo_root, colima_advice_mode())
        }
    }
}

pub fn verify_runtime_backend_no_change(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<ColimaEnsureReport, ContainerExecError> {
    match resolve_compose_backend_for_repo(repo_root, policy) {
        ComposeBackend::Docker => ensure_runtime_backend_running_report(policy, repo_root),
        ComposeBackend::ColimaNerdctl => colima_for()?
            .verify_profile_no_change(&policy.profile, colima_advice_mode())
            .map(|report| ColimaEnsureReport::from_barge(&report))
            .map_err(colima_error),
    }
}

pub fn runtime_backend_is_running(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<bool, ContainerExecError> {
    runtime_backend_is_running_with_deadline(policy, repo_root, None)
}

pub fn runtime_backend_is_running_with_deadline(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
    deadline: Option<Instant>,
) -> Result<bool, ContainerExecError> {
    match resolve_compose_backend_for_repo(repo_root, policy) {
        ComposeBackend::Docker => {
            let output = run_runtime_command_capture_for_policy_allow_failure_with_deadline(
                repo_root,
                policy,
                &[OsString::from("ps")],
                "docker ps",
                deadline,
            )?;
            Ok(output.status.success())
        }
        ComposeBackend::ColimaNerdctl => {
            colima_is_running_with_deadline(policy, repo_root, deadline)
        }
    }
}

pub fn observe_runtime_backend(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<RuntimeObservation, ContainerExecError> {
    match resolve_compose_backend_for_repo(repo_root, policy) {
        ComposeBackend::Docker => {
            let output = run_runtime_command_capture_for_policy_allow_failure(
                repo_root,
                policy,
                &[OsString::from("ps")],
            )?;
            if output.status.success() {
                return Ok(RuntimeObservation::Running);
            }
            // Only the engine's own "daemon is not running" answer reads as
            // Stopped. Any other failure (permission denied, API errors) is a
            // probe failure the caller must see, never a silent Stopped.
            let failure = ContainerExecError::Failure {
                command: "docker ps".to_owned(),
                code: output.status.code(),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            };
            if failure.engine_absence().is_some() {
                Ok(RuntimeObservation::Stopped)
            } else {
                Err(failure)
            }
        }
        ComposeBackend::ColimaNerdctl => {
            use barge_containers::colima::ColimaObservationDetail;
            let observed = match colima_for()?.observe_detail(&policy.profile) {
                Ok(observed) => observed,
                Err(error) => {
                    return match unsupported_platform_observation(&error) {
                        Some(observation) => Ok(observation),
                        None => Err(colima_error(error)),
                    };
                }
            };
            Ok(match observed {
                ColimaObservationDetail::Running => RuntimeObservation::Running,
                ColimaObservationDetail::Stopped => RuntimeObservation::Stopped,
                ColimaObservationDetail::Unavailable { detail } => {
                    RuntimeObservation::Unavailable { detail }
                }
                _ => RuntimeObservation::Unavailable {
                    detail: "colima status produced no usable observation".to_owned(),
                },
            })
        }
    }
}

pub fn colima_is_running(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<bool, ContainerExecError> {
    colima_is_running_with_deadline(policy, repo_root, None)
}

pub fn colima_is_running_with_deadline(
    policy: &EffectiveContainerPolicy,
    _repo_root: &Path,
    deadline: Option<Instant>,
) -> Result<bool, ContainerExecError> {
    match colima_for()?.is_running_with_deadline(&policy.profile, deadline) {
        Ok(running) => Ok(running),
        // No managed Colima on this host: nothing is running (see
        // `unsupported_platform_observation`).
        Err(ColimaError::UnsupportedPlatform { .. }) => Ok(false),
        Err(error) => Err(colima_error(error)),
    }
}

/// Warnings about the policy's managed Colima profile: the shared `default`
/// name, and a running profile below Effigy's recommended resources.
pub fn colima_profile_warnings(policy: &EffectiveContainerPolicy, repo_root: &Path) -> Vec<String> {
    if resolve_compose_backend_for_repo(repo_root, policy) != ComposeBackend::ColimaNerdctl {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    if policy.profile == "default" {
        warnings.push(
            "Colima profile `default` is shared with unrelated Colima workloads; Effigy now reserves the implicit profile name `effigy`. Keep `default` only if that sharing is intentional.".to_owned(),
        );
    }
    if !policy.has_selected_workspace_service() {
        return warnings;
    }
    let Some(resources) = crate::colima::managed_colima_profile_resources(&policy.profile) else {
        return warnings;
    };
    let Some(entry) = colima_profile_entry(&policy.profile) else {
        return warnings;
    };
    if !entry.status.eq_ignore_ascii_case("running") {
        return warnings;
    }
    let host_memory = resources
        .host_memory_gib
        .map(|value| format!(" on this {value}GiB host"))
        .unwrap_or_default();
    let expected_memory_bytes = resources.memory_gib.saturating_mul(1024 * 1024 * 1024);
    if entry.memory < expected_memory_bytes {
        let actual_memory_gib = entry.memory / (1024 * 1024 * 1024);
        warnings.push(format!(
            "Colima profile `{}` is running with {}GiB RAM; Effigy recommends {}GiB memory and {}GiB swap{} for workspace-heavy Rust builds. Run `effigy container profile resize` to stop and restart it; the command may irreversibly grow disk when below the managed target.",
            policy.profile,
            actual_memory_gib.max(1),
            resources.memory_gib,
            resources.swap_gib,
            host_memory,
        ));
    }
    let expected_disk_bytes = resources.disk_gib.saturating_mul(1024 * 1024 * 1024);
    if entry.disk < expected_disk_bytes {
        let actual_disk_gib = entry.disk / (1024 * 1024 * 1024);
        warnings.push(format!(
            "Colima profile `{}` is running with {}GiB disk; Effigy recommends {}GiB disk for multi-repo Rust/container workspaces. Run `effigy container profile resize` to grow it explicitly; disk growth is irreversible.",
            policy.profile,
            actual_disk_gib.max(1),
            resources.disk_gib,
        ));
    }
    warnings
}

pub fn selected_backend_label(policy: &EffectiveContainerPolicy, repo_root: &Path) -> &'static str {
    match resolve_compose_backend_for_repo(repo_root, policy) {
        ComposeBackend::Docker => "docker",
        ComposeBackend::ColimaNerdctl => "containerd",
    }
}

pub(super) fn detect_container_backend() -> Result<BackendId, ContainerExecError> {
    let mut detection =
        crate::backend::ambient_detection(ContainerBackendDetection::from_env_and_path());
    if detection.backend_override.is_none() && !running_colima_profiles(Path::new("."))?.is_empty()
    {
        detection.backend_override = Some(BackendId::colima_nerdctl());
    }
    ContainerManager::defaults()
        .registry()
        .detect_backend(&detection)
        .map_err(container_manager_error)
}

fn colima_profile_entry(profile: &str) -> Option<ColimaProfileEntry> {
    colima_for()
        .ok()?
        .list_profiles()
        .ok()?
        .into_iter()
        .find(|entry| entry.name == profile)
}

pub fn running_colima_profiles(_repo_root: &Path) -> Result<Vec<String>, ContainerExecError> {
    colima_for()?
        .running_nerdctl_profiles()
        .map_err(colima_error)
}

/// Read the runtime and state for a named Colima profile, including profiles
/// that cannot be used with nerdctl.
///
/// # Errors
///
/// Returns an error when Colima cannot list or parse its profiles.
pub fn colima_profile_info(
    _repo_root: &Path,
    profile: &str,
) -> Result<Option<ColimaProfileInfo>, ContainerExecError> {
    Ok(colima_for()?
        .profile_info(profile)
        .map_err(colima_error)?
        .map(|info| ColimaProfileInfo {
            status: info.status,
            runtime: info.runtime,
        }))
}

pub(super) fn colima_profiles_for_all_states_inventory(
) -> Result<(Vec<String>, Vec<String>), ContainerExecError> {
    let entries = colima_for()?.list_profiles().map_err(colima_error)?;
    Ok(nerdctl_profile_names_for_all_states(&entries))
}

pub(crate) fn default_runtime_profile() -> String {
    user_global_colima_profile().unwrap_or_else(|| DEFAULT_COLIMA_PROFILE.to_owned())
}

pub fn recover_colima_runtime(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<ColimaRecoveryReport, ContainerExecError> {
    recover_colima_runtime_with_progress(policy, repo_root, &mut |_| {})
}

/// Recover the profile, reporting the phase now in flight to `progress`.
pub fn recover_colima_runtime_with_progress(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
    progress: ColimaRecoveryProgress<'_>,
) -> Result<ColimaRecoveryReport, ContainerExecError> {
    recover_colima_runtime_with_progress_and_advice_mode(
        policy,
        repo_root,
        progress,
        colima_advice_mode(),
    )
}

pub(super) fn recover_colima_runtime_with_progress_and_advice_mode(
    policy: &EffectiveContainerPolicy,
    _repo_root: &Path,
    progress: ColimaRecoveryProgress<'_>,
    advice_mode: ColimaAdviceMode,
) -> Result<ColimaRecoveryReport, ContainerExecError> {
    colima_for()?
        .recover_profile(&policy.profile, advice_mode, progress)
        .map_err(colima_error)
}

pub fn reset_colima_runtime(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> Result<ColimaRecoveryReport, ContainerExecError> {
    reset_colima_runtime_with_progress(policy, repo_root, &mut |_| {})
}

/// Reset the profile, reporting each phase to `progress`.
pub fn reset_colima_runtime_with_progress(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
    progress: ColimaRecoveryProgress<'_>,
) -> Result<ColimaRecoveryReport, ContainerExecError> {
    reset_colima_runtime_with_progress_and_advice_mode(
        policy,
        repo_root,
        progress,
        colima_advice_mode(),
    )
}

pub(super) fn reset_colima_runtime_with_progress_and_advice_mode(
    policy: &EffectiveContainerPolicy,
    _repo_root: &Path,
    progress: ColimaRecoveryProgress<'_>,
    advice_mode: ColimaAdviceMode,
) -> Result<ColimaRecoveryReport, ContainerExecError> {
    colima_for()?
        .reset_profile(&policy.profile, advice_mode, progress)
        .map_err(colima_error)
}

/// Drop the profile's guest VirtioFS dentry caches, bounded by `deadline`.
pub fn drop_colima_virtiofs_dentry_caches(
    profile: &str,
    deadline: Instant,
) -> Result<Output, ContainerExecError> {
    let timeout = deadline.saturating_duration_since(Instant::now());
    colima_for()?
        .drop_virtiofs_dentry_caches(profile, timeout)
        .map_err(colima_error)
}

/// After a teardown on a Colima-backed policy, release the profile's VirtioFS
/// references and show any handles that survived.
pub fn release_colima_virtiofs_references_after_teardown(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) {
    if resolve_compose_backend_for_repo(repo_root, policy) != ComposeBackend::ColimaNerdctl {
        return;
    }
    let Ok(colima) = crate::colima::colima_handle() else {
        return;
    };
    let timing = effigy_ui::steps::ContainerPhase::start("virtiofs_release", &policy.project_name);
    for warning in colima.release_virtiofs_references_after_teardown(&policy.profile, repo_root) {
        eprintln!(
            "{}",
            reword_colima_virtiofs_teardown_warning(&warning, &policy.profile)
        );
    }
    timing.complete();
}

fn reword_colima_virtiofs_teardown_warning(warning: &str, profile: &str) -> String {
    const RESTART_HINT: &str = ". Run `colima restart ";
    let Some((details, _)) = warning.rsplit_once(RESTART_HINT) else {
        return warning.to_owned();
    };

    format!(
        "{details}. The stack stopped cleanly; only residual VirtioFS handles remain in the shared Colima VM. Any restart of profile `{profile}` is for the operator to consider, and only after confirming no other stacks are active on the shared profile."
    )
}

#[cfg(test)]
mod virtiofs_warning_tests {
    use super::reword_colima_virtiofs_teardown_warning;

    #[test]
    fn colima_virtiofs_warning_routes_restart_to_operator_after_clean_teardown() {
        let warning = reword_colima_virtiofs_teardown_warning(
            "[warn] Colima profile `dev` still has 5 open VirtioFS handles under `/work` after teardown (Virtualization PID 42). Paths include `/work`, `/work/runtime`. Run `colima restart dev` to release them.",
            "dev",
        );

        assert!(warning.contains("5 open VirtioFS handles"), "{warning}");
        assert!(warning.contains("Virtualization PID 42"), "{warning}");
        assert!(
            warning.contains("Paths include `/work`, `/work/runtime`"),
            "{warning}"
        );
        assert!(warning.contains("stack stopped cleanly"), "{warning}");
        assert!(
            warning.contains("only residual VirtioFS handles remain in the shared Colima VM"),
            "{warning}"
        );
        assert!(
            warning.contains("for the operator to consider"),
            "{warning}"
        );
        assert!(
            warning.contains("no other stacks are active on the shared profile"),
            "{warning}"
        );
        assert!(!warning.contains("colima restart"), "{warning}");
    }
}

/// Inspect the policy's profile for a usable forwarded SSH agent socket.
pub fn inspect_colima_ssh_agent_socket(
    policy: &EffectiveContainerPolicy,
    repo_root: &Path,
) -> SshAgentSocketHealth {
    inspect_colima_ssh_agent_socket_for_profile(&policy.profile, repo_root)
}

pub fn inspect_colima_ssh_agent_socket_for_profile(
    profile: &str,
    repo_root: &Path,
) -> SshAgentSocketHealth {
    inspect_colima_ssh_agent_socket_for_profile_with_deadline(profile, repo_root, None)
}

pub fn inspect_colima_ssh_agent_socket_for_profile_with_deadline(
    profile: &str,
    _repo_root: &Path,
    deadline: Option<Instant>,
) -> SshAgentSocketHealth {
    match crate::colima::colima_handle() {
        Ok(colima) => colima.inspect_ssh_agent_socket_with_deadline(profile, deadline),
        Err(_) => SshAgentSocketHealth::Unknown,
    }
}

/// Repair the profile's SSH agent symlink, reporting the failure as text.
pub fn repair_colima_ssh_agent_symlink(
    profile: &str,
    _repo_root: &Path,
) -> Result<SshAgentSymlinkRepair, String> {
    crate::colima::colima_handle()?
        .repair_ssh_agent_symlink(profile)
        .map_err(|error| error.to_string())
}

/// Decide whether the profile's SSH agent can be mounted for this bring-up.
pub fn ssh_agent_bring_up_decision(
    profile: &str,
    mounts_agent: bool,
    probe: impl FnOnce() -> SshAgentSocketHealth,
    repair: impl FnOnce() -> Result<SshAgentSymlinkRepair, String>,
    advice_mode: ColimaAdviceMode,
) -> SshAgentSocketOutcome {
    ssh_agent_bring_up_decision_for(
        "Effigy",
        profile,
        mounts_agent,
        probe,
        || {
            repair().map_err(|message| ColimaError::Refused {
                operation: "colima ssh-agent repair",
                message,
            })
        },
        advice_mode,
    )
}

/// Run one bounded runtime command on the policy's exact backend.
/// Launch, exit and timeout failures are propagated without runtime recovery.
pub fn run_runtime_command_capture_for_policy_with_timeout(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    docker_args: &[OsString],
    label: &str,
    timeout: Duration,
) -> Result<Output, ContainerExecError> {
    let detection = runtime_detection_for_policy(repo_root, policy);
    let (program, args) = ContainerManager::defaults()
        .runtime_process_invocation(&detection, policy.profile.as_str(), "docker", docker_args)
        .map_err(container_manager_error)?;
    let program = program.to_string_lossy().into_owned();
    let rendered = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    run_command_capture_with_timeout(
        repo_root,
        &program,
        &rendered.iter().map(String::as_str).collect::<Vec<_>>(),
        label,
        timeout,
    )
}

/// Absolute-deadline runtime capture. The caller's monotonic deadline is the
/// single supervision origin; it is never converted to a fresh relative
/// timeout after spawn, so a slow spawn cannot extend it.
pub(super) fn run_runtime_command_capture_for_policy_with_absolute_deadline(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    docker_args: &[OsString],
    label: &str,
    deadline: Instant,
    reported_timeout: Duration,
) -> Result<Output, ContainerExecError> {
    let detection = runtime_detection_for_policy(repo_root, policy);
    let (program, args) = ContainerManager::defaults()
        .runtime_process_invocation(&detection, policy.profile.as_str(), "docker", docker_args)
        .map_err(container_manager_error)?;
    let program = program.to_string_lossy().into_owned();
    let rendered = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    run_command_capture_with_absolute_deadline(
        repo_root,
        &program,
        &rendered.iter().map(String::as_str).collect::<Vec<_>>(),
        label,
        deadline,
        reported_timeout,
    )
}

/// Deadline-aware allow-failure runtime capture on the policy's exact backend.
/// One caller-visible deadline supervises the spawn; with none the unbounded
/// path keeps its current behavior.
pub(super) fn run_runtime_command_capture_for_policy_allow_failure_with_deadline(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    docker_args: &[OsString],
    label: &str,
    deadline: Option<Instant>,
) -> Result<Output, ContainerExecError> {
    let detection = runtime_detection_for_policy(repo_root, policy);
    let (program, args) = ContainerManager::defaults()
        .runtime_process_invocation(&detection, policy.profile.as_str(), "docker", docker_args)
        .map_err(container_manager_error)?;
    let program = program.to_string_lossy().into_owned();
    let rendered = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    run_command_capture_allow_failure_with_deadline(
        repo_root,
        &program,
        &rendered.iter().map(String::as_str).collect::<Vec<_>>(),
        label,
        deadline,
    )
}

pub(super) fn run_runtime_command_capture_for_policy_allow_failure(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    docker_args: &[OsString],
) -> Result<Output, ContainerExecError> {
    let detection = runtime_detection_for_policy(repo_root, policy);
    let (program, args) = ContainerManager::defaults()
        .runtime_process_invocation(&detection, policy.profile.as_str(), "docker", docker_args)
        .map_err(container_manager_error)?;
    let program = program.to_string_lossy().into_owned();
    let resolved_program = resolve_host_cli_program(&program);
    Command::new(&resolved_program)
        .current_dir(repo_root)
        .args(args.iter())
        .output()
        .map_err(|error| ContainerExecError::Launch {
            command: format!("{program} {}", format_args(&args)),
            error,
        })
}

fn runtime_detection_for_policy(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> ContainerBackendDetection {
    let mut detection = ContainerBackendDetection::from_env_and_path();
    if detection.backend_override.is_none() {
        detection.backend_override =
            Some(match resolve_compose_backend_for_repo(repo_root, policy) {
                ComposeBackend::Docker => BackendId::docker_compose(),
                ComposeBackend::ColimaNerdctl => BackendId::colima_nerdctl(),
            });
    }
    detection
}

fn container_manager_error(error: ContainerManagerError) -> ContainerExecError {
    ContainerExecError::Failure {
        command: "container manager backend selection".to_owned(),
        code: None,
        stdout: String::new(),
        stderr: error.to_string(),
    }
}

pub fn policy_mounts_host_ssh_agent(policy: &EffectiveContainerPolicy) -> bool {
    let mut defined = false;
    let mut mounted = false;
    for path in &policy.compose_files {
        let Ok(content) = policy.read_compose(path) else {
            continue;
        };
        if let Some(mount) =
            compose_service_mounts_host_ssh_agent(&content, &policy.primary_service)
        {
            defined = true;
            mounted |= mount;
        }
    }
    if defined {
        mounted
    } else {
        true
    }
}

#[cfg(all(test, unix))]
#[path = "colima_runtime/lifecycle_tests.rs"]
mod lifecycle_tests;

#[cfg(test)]
mod error_mapping_tests {
    use super::colima_error;
    use crate::exec::{error_is_timeout, ContainerExecError};
    use barge_containers::colima::ColimaError;

    #[cfg(unix)]
    fn exit_status(raw: i32) -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(raw)
    }

    #[test]
    #[cfg(unix)]
    fn barge_command_failures_keep_effigys_failure_fields() {
        let error = colima_error(ColimaError::CommandFailed {
            operation: "colima status",
            status: exit_status(2 << 8),
            stdout: "out".to_owned(),
            stderr: "err".to_owned(),
        });
        match error {
            ContainerExecError::Failure {
                command,
                code,
                stdout,
                stderr,
            } => {
                assert_eq!(command, "colima status");
                assert_eq!(code, Some(2));
                assert_eq!((stdout.as_str(), stderr.as_str()), ("out", "err"));
            }
            other => panic!("expected a failure, got {other}"),
        }
    }

    #[test]
    #[cfg(unix)]
    fn signal_terminated_colima_failure_keeps_signal_and_output() {
        let error = colima_error(ColimaError::CommandFailed {
            operation: "colima delete",
            status: exit_status(9),
            stdout: "out".to_owned(),
            stderr: "err".to_owned(),
        });
        let message = error.to_string();
        assert!(message.contains("signal: 9"), "{message}");
        assert!(message.contains("stdout:\nout"), "{message}");
        assert!(message.contains("stderr:\nerr"), "{message}");
    }

    #[test]
    #[cfg(unix)]
    fn missing_program_and_directory_diagnostics_survive_colima_mapping() {
        use barge_containers::Invocation;
        use std::process::Command;
        use std::time::Duration;

        let missing_program = Invocation::new(
            Command::new("effigy-test-missing-program-1303"),
            "colima",
            Duration::from_secs(1),
        )
        .output()
        .expect_err("missing program");
        let message = colima_error(ColimaError::Engine(missing_program)).to_string();
        assert!(
            message.contains("program effigy-test-missing-program-1303 was not found"),
            "{message}"
        );

        let dir = tempfile::tempdir().expect("temporary directory");
        let missing_dir = dir.path().join("missing");
        let mut command = Command::new("/bin/sh");
        command.current_dir(&missing_dir);
        let missing_cwd = Invocation::new(command, "colima", Duration::from_secs(1))
            .output()
            .expect_err("missing directory");
        let message = colima_error(ColimaError::Engine(missing_cwd)).to_string();
        assert!(
            message.contains("working directory") && message.contains("is missing"),
            "{message}"
        );
        assert!(
            message.contains(&missing_dir.display().to_string()),
            "{message}"
        );
    }

    #[test]
    fn barge_timeouts_stay_classified_as_timeouts() {
        let error = colima_error(ColimaError::Timeout {
            operation: "colima status",
            timeout: std::time::Duration::from_secs(3),
        });
        assert!(error_is_timeout(&error), "{error}");
    }

    #[test]
    fn a_platform_refusal_observes_unavailable_not_a_failed_command() {
        use super::{unsupported_platform_observation, RuntimeObservation};

        let observed = unsupported_platform_observation(&ColimaError::UnsupportedPlatform {
            operation: "colima status",
        });
        assert_eq!(
            observed,
            Some(RuntimeObservation::Unavailable {
                detail: "colima status is only supported on macOS".to_owned(),
            })
        );
        assert_eq!(
            unsupported_platform_observation(&ColimaError::Refused {
                operation: "colima status",
                message: "refused".to_owned(),
            }),
            None,
            "only a platform refusal reads as unavailable"
        );
    }
}
