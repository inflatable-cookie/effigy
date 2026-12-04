//! Remote placement for a host command or test suite whose scope selects a
//! platform (effigy#1213, effigy#1216, Barge v2).
//!
//! Any command or test suite with a non-local platform in its scope is a
//! placement candidate. Barge decides where it runs. The checkout's working
//! directory and submodule needs are part of the placement request, so Barge
//! only chooses a machine that can take them. A remote placement sends the
//! checkout to that machine, injects persistent cache defaults when the target
//! advertises `"env_places"`, attaches an ecosystem `prepare` command for
//! detected JS/Rust lockfiles, and returns its exit status and output.
//! Otherwise the command runs on this host only when this host natively
//! satisfies the requirement, with any inherited `OXIDE_PLATFORM` cleared.
//! A container match is refused: this dispatcher does not run tasks in
//! containers. A checkout the machine cannot receive takes the same host rule.
//!
//! A stop that arrives before the remote run starts sends nothing. A stop that
//! arrives during the run cancels it through Barge's cancellation flag.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use barge::run::{
    Capabilities, Fallback, MachineLease, PlatformConstraint, PlatformRequirement, RemoteLiveState,
    Resolution, RunOutcome, RunRequest, RunResult, RunSource, RunVersion, SubmoduleMode,
};
use barge::Barge;
use barge_machine::{
    wake_configured, DaemonClient, DaemonStateProbe, ErrorKind as BargeMachineErrorKind,
    MachineLink, PowerState, Registry, RunEvent, RunOutputStream, State as BargeMachineState,
    UdpSender,
};
use effigy_core::shell::shell_quote;
use effigy_kernel::ctx::StopCause;
use effigy_kernel::outcome::WorkloadOutcome;
use effigy_manifest::ManifestTaskPlatform;

use super::process::{workload, EnvOverride, PlainCommand, PlainExit};
use crate::runner::container_command::barge_remote_build::{
    self as remote_build, BargeTransport, GitSource, LeaseGuard, RemoteTransport,
};
use crate::runner::container_command::workspace_artifact_source;
use crate::runner::container_command::{barge_leases, barge_lifecycle};
use crate::runner::error::RunnerError;

/// The budget a remote run gets when neither the command nor its scope bounds it.
const DEFAULT_BUDGET: Duration = Duration::from_secs(3600);
/// The exit status of a remote run that outlived its budget, as `timeout(1)` reports it.
const TIMED_OUT_CODE: i32 = 124;
/// How often the waiting caller reads the stop state while the remote run is in flight.
const POLL: Duration = Duration::from_millis(20);
/// The scope variable Oxide formerly read; it never reaches a remote command.
const OXIDE_PLATFORM: &str = "OXIDE_PLATFORM";
/// Daemon run capability indicating v2 `${BARGE_*}` place expansion in `RunRequest.env`.
const ENV_PLACES_CAPABILITY: &str = "env_places";
/// Persistent cache defaults injected when the target advertises `env_places`.
const CACHE_ENV_DEFAULTS: [(&str, &str); 6] = [
    ("BUN_INSTALL_CACHE_DIR", "${BARGE_SHARED_CACHE_DIR}/bun"),
    ("npm_config_cache", "${BARGE_SHARED_CACHE_DIR}/npm"),
    ("pnpm_config_store_dir", "${BARGE_SHARED_CACHE_DIR}/pnpm"),
    ("COREPACK_HOME", "${BARGE_SHARED_CACHE_DIR}/corepack"),
    ("CARGO_HOME", "${BARGE_SHARED_CACHE_DIR}/cargo"),
    ("CARGO_TARGET_DIR", "${BARGE_CACHE_DIR}/target"),
];
/// Directory flags whose following value names a directory a command runs in.
const DIRECTORY_FLAGS: &[&str] = &["-C", "--cwd", "--prefix", "--dir", "--working-directory"];

/// A stop the run observed: its exit status and the workload it settles as.
type StopState = (i32, WorkloadOutcome);

/// Where Barge placed a command that does not reach a remote machine.
#[derive(Debug, PartialEq, Eq)]
enum Placement {
    /// This host natively satisfies the requirement.
    Host,
    /// Only a container profile matches. The container lease is returned.
    Container { lease_id: String },
    /// Barge refused the placement.
    Refused { why: String },
}

/// Run `command` on the Barge target its scope selects. `None` means the caller
/// runs it on this host. `label` names the run whose stop state governs it.
pub(super) fn try_run(
    label: &str,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    try_run_with_scope(label, super::spawn_env::platform_override(), command)
}

/// Run `command` on the Barge target `platform` selects. Used by `[test.suites]`
/// so each suite's own resolved platform goes through the unified v2 path.
pub(in crate::runner) fn try_run_for_platform(
    label: &str,
    platform: &str,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    try_run_with_scope(label, Some(Some(platform.to_owned())), command)
}

fn try_run_with_scope(
    label: &str,
    scope: Option<Option<String>>,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    let Some(platform) = remote_platform(scope) else {
        return Ok(None);
    };
    // Accounts with no Barge state keep their existing local behavior.
    let Some(barge) = barge_lifecycle::open_wired_barge()? else {
        return Ok(None);
    };
    // A stop already pending means the command does not start, here or elsewhere.
    if let Some(stop) = pending_stop(label) {
        return Ok(Some(stopped_exit(stop)));
    }
    place_and_run(&barge, label, &platform, command)
}

/// The non-local platform a scope names, or `None` when the command stays local.
fn remote_platform(scope: Option<Option<String>>) -> Option<String> {
    let platform = scope.flatten()?;
    if ManifestTaskPlatform::parse(&platform).ok()?.is_local() {
        return None;
    }
    Some(platform)
}

fn pending_stop(label: &str) -> Option<StopState> {
    super::pending_stop(label)
}

fn stopped_exit((code, workload): StopState) -> PlainExit {
    PlainExit {
        code,
        workload,
        stopped: true,
        stdout: Vec::new(),
        stderr: Vec::new(),
    }
}

/// The checkout's needs, computed before Barge chooses a machine. A machine must
/// be able to take the working directory and any submodule checkout.
#[derive(Debug, PartialEq, Eq)]
struct Requirements {
    cwd: Option<String>,
    submodules: Option<SubmoduleMode>,
}

/// The checkout's requirements from its read-only Git state. Its error is the
/// reason a remote machine cannot receive the checkout.
fn preflight(checkout: &Path, cwd: &Path) -> Result<Requirements, String> {
    let origin = git(checkout, &["remote", "get-url", "origin"])
        .ok()
        .filter(|url| !url.trim().is_empty());
    if origin.is_none()
        || git(
            checkout,
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        )
        .is_err()
    {
        return Err("the checkout has no `origin` or HEAD to reproduce".to_owned());
    }
    let closure = workspace_artifact_source::authorized_source(checkout)
        .map_err(|error| error.to_string())?;
    if let Some(problem) = submodule_problem(checkout)? {
        return Err(problem);
    }
    Ok(Requirements {
        cwd: relative_cwd(checkout, cwd).map_err(|error| error.to_string())?,
        submodules: (!closure.submodules.is_empty()).then_some(SubmoduleMode::Checkout),
    })
}

/// Put the checkout's requirements on the placement request.
fn require(request: &mut RunRequest, requirements: &Requirements) -> Result<(), RunnerError> {
    request
        .set_cwd(requirements.cwd.as_deref())
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    request.submodules = requirements.submodules;
    Ok(())
}

fn place_and_run(
    barge: &Barge,
    label: &str,
    platform: &str,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    let checkout = effigy_core::worktree_scope::checkout_root(command.cwd);
    let owner = barge_leases::resolve_container_owner(barge, &checkout, command.cwd)?;
    let mut request = placement_request(platform, command, owner)?;
    let wait = barge_leases::lease_wait_budget_for(None)?;
    // A checkout that cannot be shipped is placed on this host only, so Barge
    // never chooses a remote machine for it.
    let note = match preflight(&checkout, command.cwd) {
        Ok(requirements) => {
            require(&mut request, &requirements)?;
            None
        }
        Err(reason) => {
            request.fallback = Fallback::LocalOnly;
            Some(reason)
        }
    };
    let resolution =
        barge_machine::run_resolve(barge, &request, Some(wait), &mut |_| {}).map_err(|error| {
            RunnerError::task_invocation(format!("Barge task placement failed: {error}"))
        })?;
    match (resolution, note) {
        (Resolution::Remote { lease, .. }, None) => {
            dispatch_remote(barge, label, lease, request, wait, command)
        }
        // A local-only placement cannot be remote. A lease that arrives anyway is returned.
        (Resolution::Remote { lease, .. }, Some(reason)) => {
            let id = lease.id().to_owned();
            drop(lease);
            barge.machine_return(&id).map_err(|error| {
                RunnerError::task_invocation(format!(
                    "cannot return machine lease `{id}` after a refused placement: {error}"
                ))
            })?;
            Err(refusal(
                command.command,
                Some(&reason),
                "a remote placement was not allowed",
            ))
        }
        (other, note) => host_run(barge, placement_of(other), command.command, note.as_deref()),
    }
}

/// The request placement judges: platform, needs, budget and the command. The
/// source, environment, prepare step and patch are added only once a remote
/// machine is chosen, so a local placement never reads the Git state or lockfiles.
fn placement_request(
    platform: &str,
    command: &PlainCommand<'_>,
    owner: barge::run::RunOwner,
) -> Result<RunRequest, RunnerError> {
    let requirement = PlatformRequirement::parse(platform).map_err(|error| {
        RunnerError::task_invocation(format!("invalid task platform `{platform}`: {error}"))
    })?;
    let mut request = RunRequest {
        platform: PlatformConstraint::Local,
        needs: Capabilities::default(),
        source: empty_source(),
        version: RunVersion::V2,
        prepare: None,
        command: vec!["sh".to_owned(), "-c".to_owned(), command.command.to_owned()],
        cwd: None,
        command_offline: false,
        env: BTreeMap::new(),
        budget: budget(command.timeout_ms),
        fallback: Fallback::LocalAllowed,
        container_project: None,
        owner,
        outputs: Vec::new(),
        outputs_max_bytes: None,
        secrets: Vec::new(),
        submodules: None,
    };
    request.set_platform(requirement);
    Ok(request)
}

fn empty_source() -> RunSource {
    RunSource {
        repo: String::new(),
        base: String::new(),
        tree: String::new(),
        bundle: None,
        archive: None,
        patch: None,
    }
}

/// The tighter of the command's timeout and the scope's remaining time.
fn budget(timeout_ms: Option<u64>) -> Duration {
    timeout_ms
        .map(Duration::from_millis)
        .into_iter()
        .chain(super::spawn_env::remaining())
        .min()
        .unwrap_or(DEFAULT_BUDGET)
}

/// Run the command on the machine Barge chose. A checkout that cannot be read
/// into a source takes the host rule.
fn dispatch_remote(
    barge: &Barge,
    label: &str,
    lease: MachineLease,
    mut request: RunRequest,
    wait: Duration,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    let machine = lease.machine().to_owned();
    let transport = BargeTransport { barge };
    // The guard returns the lease on every path out, including the failures
    // below that happen before the machine is asked to run anything.
    let mut held = LeaseGuard::hold(&transport, lease);
    let checkout = effigy_core::worktree_scope::checkout_root(command.cwd);
    let source = match remote_build::git_source(&checkout) {
        Ok(Some(source)) => source,
        Ok(None) => {
            return fall_back(
                barge,
                &mut held,
                request,
                wait,
                command,
                "the checkout has no `origin` or HEAD to reproduce",
            )
        }
        Err(error) => {
            return fall_back(barge, &mut held, request, wait, command, &error.to_string())
        }
    };
    let supports_env_places = match resolve_machine_env_places(barge, label, &machine)? {
        WakeCapability::SupportsEnvPlaces(supported) => supported,
        WakeCapability::Stopped(stop) => return Ok(Some(stopped_exit(stop))),
    };
    // Scratch holds the patch until the run has finished.
    let _scratch = request_source(
        &mut request,
        &source,
        &checkout,
        command,
        supports_env_places,
    )?;
    let launch = launch(
        &held,
        &mut || pending_stop(label),
        &request,
        command.capture,
    );
    release(&mut held, command.command)?;
    finish(launch, command.command).map(Some)
}

/// Return the remote lease and apply the host rule to a local-only placement.
fn fall_back(
    barge: &Barge,
    held: &mut LeaseGuard<'_, BargeTransport<'_>>,
    mut request: RunRequest,
    wait: Duration,
    command: &PlainCommand<'_>,
    reason: &str,
) -> Result<Option<PlainExit>, RunnerError> {
    release(held, command.command)?;
    request.fallback = Fallback::LocalOnly;
    let resolution =
        barge_machine::run_resolve(barge, &request, Some(wait), &mut |_| {}).map_err(|error| {
            RunnerError::task_invocation(format!("Barge host placement failed: {error}"))
        })?;
    host_run(
        barge,
        placement_of(resolution),
        command.command,
        Some(reason),
    )
}

/// The placement's host rule. Only a native match runs here. A container match
/// is refused, and its lease is returned. Any other placement is refused with
/// Barge's reason.
fn placement_of(resolution: Resolution) -> Placement {
    match resolution {
        Resolution::LocalNative { .. } | Resolution::LocalDisplay { .. } => Placement::Host,
        Resolution::LocalContainer { lease, .. } => Placement::Container {
            lease_id: lease.id().to_owned(),
        },
        Resolution::Denied { why, .. } => Placement::Refused {
            why: why.to_string(),
        },
        _ => Placement::Refused {
            why: "Barge did not place the command on this host or a remote target".to_owned(),
        },
    }
}

/// Run the command here when the placement is a native host match. Otherwise
/// return any container lease and refuse with the reason.
fn host_run(
    barge: &Barge,
    placement: Placement,
    command: &str,
    note: Option<&str>,
) -> Result<Option<PlainExit>, RunnerError> {
    let Some(error) = host_refusal(&placement, command, note) else {
        return Ok(None);
    };
    if let Placement::Container { lease_id } = &placement {
        barge.container_return(lease_id).map_err(|error| {
            RunnerError::task_invocation(format!(
                "cannot return container lease `{lease_id}` after a task placement: {error}"
            ))
        })?;
    }
    Err(error)
}

/// The refusal for a placement that does not run on this host, or `None` when
/// this host natively satisfies it.
fn host_refusal(placement: &Placement, command: &str, note: Option<&str>) -> Option<RunnerError> {
    let detail = match placement {
        Placement::Host => return None,
        Placement::Container { .. } => {
            "its only match is a container placement, which this dispatcher does not run".to_owned()
        }
        Placement::Refused { why } => why.clone(),
    };
    Some(refusal(command, note, &detail))
}

fn refusal(command: &str, note: Option<&str>, detail: &str) -> RunnerError {
    let note = note.map(|note| format!("{note}; ")).unwrap_or_default();
    RunnerError::task_invocation(format!(
        "`{command}` cannot run on this host or a Barge target: {note}{detail}"
    ))
}

fn release(
    held: &mut LeaseGuard<'_, BargeTransport<'_>>,
    command: &str,
) -> Result<(), RunnerError> {
    held.release().map_err(|error| {
        RunnerError::task_invocation(format!(
            "the Barge machine lease was not returned after `{command}`: {error}"
        ))
    })
}

/// The first submodule the machine would not receive as it is here: not checked
/// out, at a commit the superproject does not record, in conflict, or with
/// uncommitted changes.
fn submodule_problem(checkout: &Path) -> Result<Option<String>, String> {
    let status = git(checkout, &["submodule", "status", "--recursive"])?;
    for line in status.lines() {
        let Some(marker) = line.chars().next() else {
            continue;
        };
        let path = line[marker.len_utf8()..]
            .split_whitespace()
            .nth(1)
            .unwrap_or_default();
        let problem = match marker {
            ' ' => {
                let dirty = git(&checkout.join(path), &["status", "--porcelain"])?;
                (!dirty.trim().is_empty())
                    .then(|| format!("submodule `{path}` has uncommitted changes"))
            }
            '-' => Some(format!("submodule `{path}` is not checked out")),
            '+' => Some(format!(
                "submodule `{path}` is checked out at a commit the superproject does not record"
            )),
            'U' => Some(format!("submodule `{path}` has a merge conflict")),
            _ => None,
        };
        if problem.is_some() {
            return Ok(problem);
        }
    }
    Ok(None)
}

/// Stdout of a Git command that succeeds.
fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let output = effigy_core::git_exec::git_capture(Some(cwd), &[], args)
        .map_err(|error| format!("cannot run git for a remote task: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Fill the request with the checkout's source, explicit environment (plus
/// persistent cache defaults when the target advertises `"env_places"`),
/// remote command `PATH` setup (`node_modules/.bin` after `prepare`, or explicit
/// `PATH` override), ecosystem `prepare` command when lockfiles are present, and
/// for a dirty tree, the patch that completes it.
fn request_source(
    request: &mut RunRequest,
    source: &GitSource,
    checkout: &Path,
    command: &PlainCommand<'_>,
    supports_env_places: bool,
) -> Result<Option<tempfile::TempDir>, RunnerError> {
    request.source = RunSource {
        repo: source.repo.clone(),
        base: source.base.clone(),
        tree: source.tree.clone(),
        bundle: None,
        archive: None,
        patch: None,
    };
    let env_plan = remote_env_for_request(checkout, command, supports_env_places)?;
    request.env = env_plan.env;
    let rel_cwd = relative_cwd(checkout, command.cwd)?;
    let command_preamble = remote_effective_env_preamble(
        &env_plan.explicit_path,
        &env_plan.deferred_shell_env,
        rel_cwd.as_deref(),
        supports_env_places,
        true,
    );
    let script = join_shell_preamble(&command_preamble, command.command);
    request.command = vec!["sh".to_owned(), "-c".to_owned(), script];
    let prepare_preamble = remote_effective_env_preamble(
        &env_plan.explicit_path,
        &env_plan.deferred_shell_env,
        rel_cwd.as_deref(),
        supports_env_places,
        false,
    );
    request.prepare =
        prepare_command_with_preamble(checkout, command.cwd, command.command, &prepare_preamble)?;
    if !source.dirty {
        return Ok(None);
    }
    let scratch = tempfile::Builder::new()
        .prefix("effigy-remote-task-")
        .tempdir_in(crate::runner::scratch::current_dir().unwrap_or_else(std::env::temp_dir))
        .map_err(|error| {
            RunnerError::task_invocation(format!("cannot create remote task scratch: {error}"))
        })?;
    let patch = scratch.path().join("source.patch");
    remote_build::write_patch(checkout, source, &patch)?;
    request.source.patch = Some(patch);
    Ok(Some(scratch))
}

#[derive(Debug)]
enum WakeCapability {
    SupportsEnvPlaces(bool),
    Stopped(StopState),
}

const DEFAULT_WAKE_TIMEOUT: Duration = Duration::from_secs(60);

fn resolve_machine_env_places(
    barge: &Barge,
    label: &str,
    machine: &str,
) -> Result<WakeCapability, RunnerError> {
    let probe = DaemonStateProbe::new(barge.state_dir());
    let live = barge::run::RemoteStateProbe::probe(&probe, machine);
    match live {
        RemoteLiveState::Awake { .. } | RemoteLiveState::Unknown => Ok(
            WakeCapability::SupportsEnvPlaces(live_state_supports_env_places(&live)),
        ),
        RemoteLiveState::Asleep => wake_and_probe_env_places(barge.state_dir(), label, machine),
    }
}

fn wake_and_probe_env_places(
    state_dir: &Path,
    label: &str,
    machine: &str,
) -> Result<WakeCapability, RunnerError> {
    if let Some(stop) = pending_stop(label) {
        return Ok(WakeCapability::Stopped(stop));
    }
    let Ok(registry) = Registry::open_read_only(state_dir) else {
        return Ok(WakeCapability::SupportsEnvPlaces(false));
    };
    let Ok(record) = registry.get(machine) else {
        return Ok(WakeCapability::SupportsEnvPlaces(false));
    };
    let credentials = registry.credentials(record.name()).map_err(|error| {
        RunnerError::task_invocation(format!(
            "cannot read Barge machine `{machine}` credentials: {error}"
        ))
    })?;
    let link = MachineLink::for_machine(&record, credentials);
    match link.run(DaemonClient::state_with_runs) {
        Ok(reached) if reached.value.power == PowerState::Awake => {
            return Ok(WakeCapability::SupportsEnvPlaces(
                daemon_state_supports_env_places(&reached.value),
            ));
        }
        Ok(reached) if reached.value.power == PowerState::Unknown => {
            return Ok(WakeCapability::SupportsEnvPlaces(false));
        }
        Err(error) if error.kind() != BargeMachineErrorKind::Unreachable => {
            return Err(RunnerError::task_invocation(format!(
                "cannot inspect Barge target `{machine}` capabilities: {error}"
            )));
        }
        _ => {}
    }

    if let Some(stop) = pending_stop(label) {
        return Ok(WakeCapability::Stopped(stop));
    }
    if let Err(error) = wake_configured(&record, &UdpSender) {
        if let Ok(reached) = link.run(DaemonClient::state_with_runs) {
            if reached.value.power == PowerState::Awake {
                return Ok(WakeCapability::SupportsEnvPlaces(
                    daemon_state_supports_env_places(&reached.value),
                ));
            }
        }
        return Err(RunnerError::task_invocation(format!(
            "cannot wake Barge target `{machine}` before run: {error}"
        )));
    }

    let timeout = record
        .wake_timeout_s()
        .map_or(DEFAULT_WAKE_TIMEOUT, Duration::from_secs);
    let deadline = Instant::now() + timeout;
    let mut last_error: Option<String> = None;
    let mut polls: u32 = 0;
    loop {
        if let Some(stop) = pending_stop(label) {
            return Ok(WakeCapability::Stopped(stop));
        }
        match link.run(DaemonClient::state_with_runs) {
            Ok(reached) if reached.value.power == PowerState::Awake => {
                return Ok(WakeCapability::SupportsEnvPlaces(
                    daemon_state_supports_env_places(&reached.value),
                ));
            }
            Ok(reached) if reached.value.power == PowerState::Unknown => {
                return Ok(WakeCapability::SupportsEnvPlaces(false));
            }
            Ok(_) => {}
            Err(error) if error.kind() == BargeMachineErrorKind::Unreachable => {
                last_error = Some(error.message().to_owned());
            }
            Err(error) => {
                return Err(RunnerError::task_invocation(format!(
                    "cannot inspect Barge target `{machine}` capabilities after wake: {error}"
                )));
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            let detail = last_error
                .as_deref()
                .map_or_else(String::new, |error| format!(": {error}"));
            return Err(RunnerError::task_invocation(format!(
                "Barge target `{machine}` did not answer after wake{detail}"
            )));
        }
        let step = if polls < 5 {
            Duration::from_millis(50)
        } else {
            Duration::from_secs(1)
        };
        polls = polls.saturating_add(1);
        std::thread::sleep(remaining.min(step));
    }
}

fn daemon_state_supports_env_places(state: &BargeMachineState) -> bool {
    state.mode.is_some()
        && state
            .run_capabilities
            .iter()
            .any(|cap| cap == ENV_PLACES_CAPABILITY)
}

fn live_state_supports_env_places(state: &RemoteLiveState) -> bool {
    match state {
        RemoteLiveState::Awake {
            run_capabilities, ..
        } => run_capabilities
            .iter()
            .any(|cap| cap == ENV_PLACES_CAPABILITY),
        RemoteLiveState::Asleep | RemoteLiveState::Unknown => false,
    }
}

/// The checkout-relative working directory, `None` at the checkout root.
fn relative_cwd(checkout: &Path, cwd: &Path) -> Result<Option<String>, RunnerError> {
    let relative = cwd.strip_prefix(checkout).map_err(|_| {
        RunnerError::task_invocation(format!(
            "working directory `{}` is outside the checkout `{}`",
            cwd.display(),
            checkout.display()
        ))
    })?;
    let parts = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    Ok((!parts.is_empty()).then(|| parts.join("/")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExplicitPath {
    Default,
    Set(String),
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteEnvPlan {
    env: BTreeMap<String, String>,
    explicit_path: ExplicitPath,
    deferred_shell_env: Vec<(String, String)>,
}

const REMOTE_PLACE_VARS: [&str; 4] = [
    "BARGE_WORK_DIR",
    "BARGE_SCRATCH_DIR",
    "BARGE_CACHE_DIR",
    "BARGE_SHARED_CACHE_DIR",
];

fn remote_project_root_place(rel_cwd: Option<&str>) -> String {
    match rel_cwd {
        Some(rel) => format!("${{BARGE_WORK_DIR}}/{rel}"),
        None => "${BARGE_WORK_DIR}".to_owned(),
    }
}

fn contains_project_placeholder(value: &str) -> bool {
    value.contains("{project}") || value.contains("{repo}")
}

/// The remote command's environment: the scope's explicit entries and the
/// command's own, never this host's ambient environment, plus persistent cache
/// defaults when the target supports `env_places`.
///
/// `PATH` is reserved by `barged` and never sent in `RunRequest.env`; instead
/// any explicit `PATH` override is captured for the shell preamble, while
/// default runs prepend remote `node_modules/.bin` after `prepare`.
fn remote_env_for_request(
    checkout: &Path,
    command: &PlainCommand<'_>,
    supports_env_places: bool,
) -> Result<RemoteEnvPlan, RunnerError> {
    let mut env = BTreeMap::new();
    let mut removed = HashSet::new();
    let mut explicit_path = ExplicitPath::Default;
    let mut deferred_shell_env = Vec::<(String, String)>::new();
    let rel_cwd = relative_cwd(checkout, command.cwd)?;
    let remote_project_place = remote_project_root_place(rel_cwd.as_deref());

    let scoped = super::spawn_env::entries()
        .into_iter()
        .chain(command.env.iter().cloned());
    for (key, value) in scoped {
        if key == OXIDE_PLATFORM
            || crate::runner::secret_session::is_session_access_key(OsStr::new(&key))
        {
            continue;
        }
        if key == "PATH" {
            match value {
                EnvOverride::Plain(path) => explicit_path = ExplicitPath::Set(path),
                EnvOverride::Remove => explicit_path = ExplicitPath::Remove,
                EnvOverride::Secret(_) => {
                    return Err(RunnerError::task_invocation(
                        "secret `PATH` cannot be sent to a remote task yet".to_owned(),
                    ));
                }
            }
            continue;
        }
        match value {
            EnvOverride::Plain(value) => {
                removed.remove(&key);
                deferred_shell_env.retain(|(existing, _)| existing != &key);
                if contains_project_placeholder(&value) {
                    if supports_env_places {
                        let rendered = value
                            .replace("{project}", &remote_project_place)
                            .replace("{repo}", &remote_project_place);
                        env.insert(key, rendered);
                    } else {
                        env.remove(&key);
                        deferred_shell_env.push((key, value));
                    }
                } else {
                    env.insert(key, value);
                }
            }
            EnvOverride::Remove => {
                env.remove(&key);
                deferred_shell_env.retain(|(existing, _)| existing != &key);
                removed.insert(key);
            }
            EnvOverride::Secret(_) => {
                return Err(RunnerError::task_invocation(format!(
                    "secret `{key}` cannot be sent to a remote task yet"
                )));
            }
        }
    }
    if supports_env_places {
        for (key, default_value) in CACHE_ENV_DEFAULTS {
            if !removed.contains(key) {
                env.entry(key.to_owned())
                    .or_insert_with(|| default_value.to_owned());
            }
        }
    }
    Ok(RemoteEnvPlan {
        env,
        explicit_path,
        deferred_shell_env,
    })
}

fn remote_effective_env_preamble(
    explicit_path: &ExplicitPath,
    deferred_shell_env: &[(String, String)],
    rel_cwd: Option<&str>,
    supports_env_places: bool,
    include_local_node_bin: bool,
) -> Vec<String> {
    let mut preamble = Vec::new();
    for (key, raw_value) in deferred_shell_env {
        if is_valid_shell_var_name(key) {
            let expr = shell_expr_with_remote_tokens(raw_value, "\"$PWD\"", supports_env_places);
            preamble.push(format!("{key}={expr}\nexport {key}"));
        }
    }

    match explicit_path {
        ExplicitPath::Default if include_local_node_bin => {
            if let Some(rel) = rel_cwd {
                let depth = rel.split('/').filter(|part| !part.is_empty()).count();
                for up in (1..=depth).rev() {
                    let parents = std::iter::repeat_n("..", up).collect::<Vec<_>>().join("/");
                    let bin_dir = format!("\"$PWD/{parents}/node_modules/.bin\"");
                    preamble.push(format!(
                        "if [ -d {bin_dir} ]; then\n  PATH=\"$(CDPATH= cd -- {bin_dir} && pwd)${{PATH:+:$PATH}}\"\n  export PATH\nfi"
                    ));
                }
            }
            preamble.push(
                "if [ -d \"$PWD/node_modules/.bin\" ]; then\n  PATH=\"$PWD/node_modules/.bin${PATH:+:$PATH}\"\n  export PATH\nfi"
                    .to_owned(),
            );
        }
        ExplicitPath::Default => {}
        ExplicitPath::Set(raw_path) => {
            let project_expr = if supports_env_places {
                match rel_cwd {
                    Some(rel) => format!("\"${{BARGE_WORK_DIR:-}}\"/{}", shell_quote(rel)),
                    None => "\"${BARGE_WORK_DIR:-}\"".to_owned(),
                }
            } else {
                "\"$PWD\"".to_owned()
            };
            let expr = shell_expr_with_remote_tokens(raw_path, &project_expr, supports_env_places);
            preamble.push(format!("PATH={expr}\nexport PATH"));
        }
        ExplicitPath::Remove => {
            preamble.push("unset PATH".to_owned());
        }
    }
    preamble
}

fn join_shell_preamble(preamble: &[String], command: &str) -> String {
    if preamble.is_empty() {
        return command.to_owned();
    }
    let mut script = preamble.join("\n");
    script.push('\n');
    script.push_str(command);
    script
}

#[cfg(test)]
fn remote_command_script(
    command: &str,
    rel_cwd: Option<&str>,
    supports_env_places: bool,
    explicit_path: &ExplicitPath,
    deferred_shell_env: &[(String, String)],
) -> String {
    let preamble = remote_effective_env_preamble(
        explicit_path,
        deferred_shell_env,
        rel_cwd,
        supports_env_places,
        true,
    );
    join_shell_preamble(&preamble, command)
}

fn is_valid_shell_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn shell_expr_with_remote_tokens(raw: &str, project_expr: &str, expand_place_vars: bool) -> String {
    if raw.is_empty() {
        return "''".to_owned();
    }
    let mut parts = Vec::<String>::new();
    let mut literal_start = 0;
    let mut index = 0;
    while index < raw.len() {
        let rest = &raw[index..];
        if let Some(token) = rest
            .strip_prefix("{project}")
            .map(|_| "{project}")
            .or_else(|| rest.strip_prefix("{repo}").map(|_| "{repo}"))
        {
            if index > literal_start {
                parts.push(shell_quote(&raw[literal_start..index]));
            }
            parts.push(project_expr.to_owned());
            index += token.len();
            literal_start = index;
            continue;
        }
        if expand_place_vars {
            if let Some((var, len)) = match_remote_place_var(rest) {
                if index > literal_start {
                    parts.push(shell_quote(&raw[literal_start..index]));
                }
                parts.push(format!("\"${{{var}:-}}\""));
                index += len;
                literal_start = index;
                continue;
            }
        }
        let ch = rest.chars().next().expect("non-empty rest");
        index += ch.len_utf8();
    }
    if literal_start < raw.len() {
        parts.push(shell_quote(&raw[literal_start..]));
    }
    parts.concat()
}

fn match_remote_place_var(rest: &str) -> Option<(&'static str, usize)> {
    if let Some(braced) = rest.strip_prefix("${") {
        return REMOTE_PLACE_VARS.iter().find_map(|name| {
            braced
                .strip_prefix(name)
                .filter(|after| after.starts_with('}'))
                .map(|_| (*name, name.len() + 3))
        });
    }
    let after_dollar = rest.strip_prefix('$')?;
    REMOTE_PLACE_VARS.iter().find_map(|name| {
        let after_name = after_dollar.strip_prefix(name)?;
        let next = after_name.as_bytes().first().copied();
        (next.is_none_or(|byte| !byte.is_ascii_alphanumeric() && byte != b'_'))
            .then_some((*name, name.len() + 1))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum JsLockfile {
    Bun,
    Pnpm,
    Npm,
}

#[cfg(test)]
fn prepare_command(
    checkout: &Path,
    cwd: &Path,
    command: &str,
) -> Result<Option<Vec<String>>, RunnerError> {
    prepare_command_with_preamble(checkout, cwd, command, &[])
}

/// Automatically build a Barge v2 `prepare` command for JS/TS and Rust
/// lockfiles present in `cwd` or `checkout` (or referenced via `--manifest-path`
/// / literal `cd`). Returns `None` when no known lockfile applies.
fn prepare_command_with_preamble(
    checkout: &Path,
    cwd: &Path,
    command: &str,
    preamble: &[String],
) -> Result<Option<Vec<String>>, RunnerError> {
    let mut steps = Vec::new();
    let target_dirs = command_target_dirs(checkout, cwd, command);
    let rust_manifests = detect_rust_manifests(checkout, cwd, command, &target_dirs)?;
    for rel_manifest in rust_manifests {
        let is_root_from_root =
            rel_manifest == "Cargo.toml" && relative_cwd(checkout, cwd)?.is_none();
        if is_root_from_root {
            steps.push(
                "if command -v cargo >/dev/null 2>&1; then CARGO_NET_GIT_FETCH_WITH_CLI=\"${CARGO_NET_GIT_FETCH_WITH_CLI:-true}\" cargo fetch --locked; fi"
                    .to_owned(),
            );
        } else {
            let quoted = shell_quote(&rel_manifest);
            steps.push(format!(
                "if command -v cargo >/dev/null 2>&1; then CARGO_NET_GIT_FETCH_WITH_CLI=\"${{CARGO_NET_GIT_FETCH_WITH_CLI:-true}}\" cargo fetch --locked --manifest-path \"$BARGE_WORK_DIR\"/{quoted}; fi"
            ));
        }
    }

    let js_targets = detect_js_lockfiles(checkout, cwd, command, &target_dirs)?;
    for (rel_dir, lockfile) in js_targets {
        let dir_expr = match rel_dir {
            Some(rel) => format!("\"$BARGE_WORK_DIR\"/{}", shell_quote(&rel)),
            None => "\"$BARGE_WORK_DIR\"".to_owned(),
        };
        let step = match lockfile {
            JsLockfile::Bun => format!(
                "if command -v bun >/dev/null 2>&1; then (cd {dir_expr} && bun install --frozen-lockfile); fi"
            ),
            JsLockfile::Pnpm => format!(
                "if command -v pnpm >/dev/null 2>&1; then (cd {dir_expr} && pnpm install --frozen-lockfile); elif command -v corepack >/dev/null 2>&1; then (cd {dir_expr} && corepack pnpm install --frozen-lockfile); fi"
            ),
            JsLockfile::Npm => format!(
                "if command -v npm >/dev/null 2>&1; then (cd {dir_expr} && npm ci --prefer-offline); fi"
            ),
        };
        steps.push(step);
    }

    if steps.is_empty() {
        return Ok(None);
    }
    let mut script = String::from("set -eu\n");
    if !preamble.is_empty() {
        script.push_str(&preamble.join("\n"));
        script.push('\n');
    }
    script.push_str(&steps.join("\n"));
    Ok(Some(vec!["sh".to_owned(), "-c".to_owned(), script]))
}

fn detect_rust_manifests(
    checkout: &Path,
    cwd: &Path,
    command: &str,
    target_dirs: &[PathBuf],
) -> Result<BTreeSet<String>, RunnerError> {
    let mut manifests = BTreeSet::new();
    for raw_path in extract_manifest_paths(command) {
        if raw_path.contains(['$', '`', '~', '*', '?', '[', '{']) {
            continue;
        }
        let resolved = normalize_lexical(&cwd.join(&raw_path));
        if resolved.starts_with(checkout)
            && resolved.is_file()
            && has_cargo_lock_in_ancestors(&resolved, checkout)
        {
            if let Some(rel) = relative_cwd(checkout, &resolved)? {
                manifests.insert(rel);
            }
        }
    }
    if !manifests.is_empty() {
        return Ok(manifests);
    }

    if cwd.join("Cargo.lock").is_file() && cwd.join("Cargo.toml").is_file() {
        manifests.insert(
            relative_cwd(checkout, &cwd.join("Cargo.toml"))?.unwrap_or_else(|| "Cargo.toml".into()),
        );
        return Ok(manifests);
    }
    if cwd.join("Cargo.toml").is_file() {
        if let Some(lock_dir) = find_ancestor_with_file(cwd, checkout, "Cargo.lock") {
            let manifest = if lock_dir.join("Cargo.toml").is_file() {
                lock_dir.join("Cargo.toml")
            } else {
                cwd.join("Cargo.toml")
            };
            manifests
                .insert(relative_cwd(checkout, &manifest)?.unwrap_or_else(|| "Cargo.toml".into()));
            return Ok(manifests);
        }
    }

    for dir in target_dirs {
        if dir.join("Cargo.lock").is_file() && dir.join("Cargo.toml").is_file() {
            manifests.insert(
                relative_cwd(checkout, &dir.join("Cargo.toml"))?
                    .unwrap_or_else(|| "Cargo.toml".into()),
            );
        } else if dir.join("Cargo.toml").is_file() {
            if let Some(lock_dir) = find_ancestor_with_file(dir, checkout, "Cargo.lock") {
                let manifest = if lock_dir.join("Cargo.toml").is_file() {
                    lock_dir.join("Cargo.toml")
                } else {
                    dir.join("Cargo.toml")
                };
                manifests.insert(
                    relative_cwd(checkout, &manifest)?.unwrap_or_else(|| "Cargo.toml".into()),
                );
            }
        }
    }
    if !manifests.is_empty() {
        return Ok(manifests);
    }

    let dedicated_js_subdir = cwd != checkout
        && (cwd.join("package.json").is_file() || js_lockfile_in(cwd).is_some())
        && !command_mentions_rust(command);
    if !dedicated_js_subdir
        && checkout.join("Cargo.lock").is_file()
        && checkout.join("Cargo.toml").is_file()
    {
        manifests.insert("Cargo.toml".to_owned());
    }
    Ok(manifests)
}

fn detect_js_lockfiles(
    checkout: &Path,
    cwd: &Path,
    command: &str,
    target_dirs: &[PathBuf],
) -> Result<BTreeMap<Option<String>, JsLockfile>, RunnerError> {
    let mut found = BTreeMap::new();
    if let Some(lockfile) = js_lockfile_in(cwd) {
        found.insert(relative_cwd(checkout, cwd)?, lockfile);
        return Ok(found);
    }
    for dir in target_dirs {
        if let Some(lockfile) = js_lockfile_in(dir) {
            found.insert(relative_cwd(checkout, dir)?, lockfile);
        }
    }
    if !found.is_empty() {
        return Ok(found);
    }

    let wants_js = cwd == checkout
        || cwd.join("package.json").is_file()
        || target_dirs
            .iter()
            .any(|dir| dir.join("package.json").is_file())
        || command_mentions_js(command);
    if wants_js {
        for ancestor in cwd.ancestors() {
            if let Some(lockfile) = js_lockfile_in(ancestor) {
                found.insert(relative_cwd(checkout, ancestor)?, lockfile);
                break;
            }
            if ancestor == checkout {
                break;
            }
        }
    }
    Ok(found)
}

fn js_lockfile_in(dir: &Path) -> Option<JsLockfile> {
    if dir.join("bun.lock").is_file() || dir.join("bun.lockb").is_file() {
        Some(JsLockfile::Bun)
    } else if dir.join("pnpm-lock.yaml").is_file() {
        Some(JsLockfile::Pnpm)
    } else if dir.join("package-lock.json").is_file() {
        Some(JsLockfile::Npm)
    } else {
        None
    }
}

fn has_cargo_lock_in_ancestors(manifest: &Path, checkout: &Path) -> bool {
    let Some(start) = manifest.parent() else {
        return false;
    };
    find_ancestor_with_file(start, checkout, "Cargo.lock").is_some()
}

fn find_ancestor_with_file(start: &Path, checkout: &Path, file: &str) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        if ancestor.join(file).is_file() {
            return Some(ancestor.to_path_buf());
        }
        if ancestor == checkout {
            break;
        }
    }
    None
}

fn extract_manifest_paths(command: &str) -> Vec<String> {
    let tokens = shell_tokens(command);
    let mut paths = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        if let Some(value) = token.strip_prefix("--manifest-path=") {
            if !value.is_empty() {
                paths.push(value.to_owned());
            }
            index += 1;
            continue;
        }
        if token == "--manifest-path" {
            if let Some(value) = tokens.get(index + 1) {
                paths.push(value.clone());
                index += 2;
                continue;
            }
        }
        index += 1;
    }
    paths
}

fn command_target_dirs(checkout: &Path, cwd: &Path, command: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for segment in command.split(['\n', ';', '&', '|']) {
        let tokens = shell_tokens(segment);
        if let [word, target] = tokens.as_slice() {
            if matches!(word.as_str(), "cd" | "pushd") {
                if let Some(dir) = resolve_literal_subdir(checkout, cwd, target) {
                    dirs.push(dir);
                }
            }
        }
        let mut index = 0;
        while index < tokens.len() {
            if DIRECTORY_FLAGS.contains(&tokens[index].as_str()) {
                if let Some(target) = tokens.get(index + 1) {
                    if let Some(dir) = resolve_literal_subdir(checkout, cwd, target) {
                        dirs.push(dir);
                    }
                    index += 2;
                    continue;
                }
            }
            index += 1;
        }
    }
    dirs
}

fn resolve_literal_subdir(checkout: &Path, cwd: &Path, value: &str) -> Option<PathBuf> {
    if value.contains(['$', '~', '*', '?', '[', '{']) {
        return None;
    }
    let resolved = normalize_lexical(&cwd.join(value));
    (resolved.starts_with(checkout) && resolved.is_dir()).then_some(resolved)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    normalized.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_)) | None
                ) {
                    normalized.pop();
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn shell_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;
    for ch in text.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if !in_single && ch == '\\' {
            escaped = true;
            has_token = true;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            has_token = true;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            has_token = true;
            continue;
        }
        if !in_single && !in_double && ch.is_whitespace() {
            if has_token {
                tokens.push(std::mem::take(&mut current));
                has_token = false;
            }
            continue;
        }
        current.push(ch);
        has_token = true;
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

fn command_mentions_rust(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    lower.contains("cargo") || lower.contains("oxide") || lower.contains("rustc")
}

fn command_mentions_js(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    [
        "bun",
        "npm",
        "pnpm",
        "yarn",
        "vitest",
        "vite",
        "node",
        "npx",
        "tsx",
        "svelte-kit",
        "svelte-check",
    ]
    .iter()
    .any(|tool| lower.contains(tool))
}

/// The outcome of asking the machine to run: the stop that prevented the run, or
/// the run itself with any stop observed while it was in flight.
enum Launch {
    Stopped(StopState),
    // Boxed: a run's result and captured output are far larger than a stop.
    Ran(Box<Ran>),
}

/// A run the machine carried out: its result, the output the caller captured, and
/// any stop observed while it was in flight.
struct Ran {
    result: Result<RunResult, String>,
    collected: Collected,
    stop: Option<StopState>,
}

/// Ask the machine to run, while the caller watches for a stop. The stop is
/// probed on this thread, which owns the run state. A stop before launch sends
/// nothing. A stop during the run sets the flag Barge checks, and the run settles
/// as cancelled.
fn launch<T: RemoteTransport + Sync>(
    held: &LeaseGuard<'_, T>,
    probe: &mut dyn FnMut() -> Option<StopState>,
    request: &RunRequest,
    capture: bool,
) -> Launch
where
    T::Lease: Sync,
{
    if let Some(stop) = probe() {
        return Launch::Stopped(stop);
    }
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut collected = Collected::new(capture);
            let result = held.run(request, &cancel, &mut |event| collected.event(event));
            (result, collected)
        });
        let mut stop = None;
        while !worker.is_finished() {
            if stop.is_none() {
                stop = probe();
                if stop.is_some() {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
            std::thread::sleep(POLL);
        }
        let (result, collected) = worker
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        Launch::Ran(Box::new(Ran {
            result,
            collected,
            stop,
        }))
    })
}

/// The caller's exit for a launch: the stop that prevented the run, a run that a
/// stop cancelled and settles as that stop, or the machine's own outcome.
fn finish(launch: Launch, command: &str) -> Result<PlainExit, RunnerError> {
    match launch {
        Launch::Stopped(stop) => Ok(stopped_exit(stop)),
        Launch::Ran(run) => {
            let Ran {
                result,
                collected,
                stop,
            } = *run;
            match result {
                Err(error) => Err(RunnerError::task_invocation(format!(
                    "`{command}` has no confirmed outcome on the remote machine: {error}"
                ))),
                Ok(result) => match (&result.outcome, stop) {
                    (RunOutcome::Cancelled, Some((code, workload))) => Ok(PlainExit {
                        code,
                        workload,
                        stopped: true,
                        stdout: collected.stdout,
                        stderr: collected.stderr,
                    }),
                    _ => collected.settle(&result),
                },
            }
        }
    }
}

/// One remote run's streams, relayed or kept for the caller.
struct Collected {
    capture: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Collected {
    fn new(capture: bool) -> Self {
        Self {
            capture,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    fn event(&mut self, event: RunEvent) {
        let RunEvent::Output { stream, data } = event else {
            return;
        };
        if self.capture {
            match stream {
                RunOutputStream::Stdout => self.stdout.extend_from_slice(&data),
                RunOutputStream::Stderr => self.stderr.extend_from_slice(&data),
                _ => {}
            }
        } else {
            // Output the caller does not keep goes straight to the operator. A
            // closed terminal never changes the run's outcome.
            let _ = match stream {
                RunOutputStream::Stdout => std::io::stdout().write_all(&data),
                RunOutputStream::Stderr => std::io::stderr().write_all(&data),
                _ => Ok(()),
            };
        }
    }

    fn settle(self, result: &RunResult) -> Result<PlainExit, RunnerError> {
        let (code, workload, stopped) = exit_of(&result.outcome, &result.machine)?;
        Ok(PlainExit {
            workload,
            code,
            stopped,
            stdout: self.stdout,
            stderr: self.stderr,
        })
    }
}

/// The exit status, workload outcome and stop fact of a remote run. Only an
/// infrastructure or unknown outcome is an error: the command's own failure is
/// its exit status.
fn exit_of(
    outcome: &RunOutcome,
    machine: &str,
) -> Result<(i32, WorkloadOutcome, bool), RunnerError> {
    match outcome {
        RunOutcome::Exited { code } => Ok((*code, workload(Some(*code), None), false)),
        RunOutcome::Signalled { signal } => {
            Ok((128 + signal, workload(None, Some(*signal)), false))
        }
        RunOutcome::Cancelled => Ok((
            1,
            WorkloadOutcome::Cancelled {
                cause: StopCause::Requested,
                signal: None,
            },
            true,
        )),
        RunOutcome::BudgetExpired => Ok((
            TIMED_OUT_CODE,
            WorkloadOutcome::TimedOut {
                phase: "remote task".to_owned(),
            },
            false,
        )),
        RunOutcome::Infrastructure { stage, reason } => Err(RunnerError::task_invocation(format!(
            "remote task on `{machine}` failed at {}: {reason}",
            remote_build::stage_label(*stage)
        ))),
        _ => Err(RunnerError::task_invocation(format!(
            "remote task on `{machine}` returned an outcome this Effigy does not know"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use barge::run::{
        LogRef, Platform, RemoteLiveState, RemoteStateProbe, RunOwner, RunPreview, RunStage,
    };
    use barge_machine::{FetchedOutput, OutputSelector};

    use super::*;

    fn command<'a>(command: &'a str, cwd: &'a Path) -> PlainCommand<'a> {
        PlainCommand {
            command,
            cwd,
            env: Vec::new(),
            capture: true,
            timeout_ms: None,
        }
    }

    fn linux() -> Option<Option<String>> {
        Some(Some("linux-x86_64".to_owned()))
    }

    fn git_fixture(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "protocol.file.allow=always",
                "-c",
                "user.name=effigy-test",
                "-c",
                "user.email=effigy-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} in {}", dir.display());
    }

    /// A plain checkout with an origin, so the Git source is named.
    fn plain_checkout(root: &Path) -> PathBuf {
        let app = root.join("app");
        std::fs::create_dir_all(&app).expect("app");
        git_fixture(&app, &["init", "-q"]);
        std::fs::write(app.join("README"), "app\n").expect("app file");
        git_fixture(&app, &["add", "."]);
        git_fixture(&app, &["commit", "-q", "-m", "app"]);
        git_fixture(
            &app,
            &["remote", "add", "origin", "https://example.invalid/app.git"],
        );
        app
    }

    /// A checkout that tracks `vendor/lib` as a clean, checked-out submodule.
    fn checkout_with_submodule(root: &Path) -> PathBuf {
        let lib = root.join("lib");
        std::fs::create_dir_all(&lib).expect("lib");
        git_fixture(&lib, &["init", "-q"]);
        std::fs::write(lib.join("README"), "lib\n").expect("lib file");
        git_fixture(&lib, &["add", "."]);
        git_fixture(&lib, &["commit", "-q", "-m", "lib"]);

        let app = plain_checkout(root);
        git_fixture(
            &app,
            &[
                "submodule",
                "add",
                "-q",
                lib.to_str().expect("utf-8 path"),
                "vendor/lib",
            ],
        );
        git_fixture(&app, &["commit", "-q", "-m", "add submodule"]);
        app
    }

    #[test]
    fn remote_task_scope_unifies_rust_oxide_and_other_languages() {
        assert_eq!(remote_platform(linux()), Some("linux-x86_64".to_owned()));
        assert_eq!(remote_platform(Some(None)), None);
        assert_eq!(remote_platform(None), None);
        assert_eq!(remote_platform(Some(Some("local".to_owned()))), None);
        assert_eq!(remote_platform(Some(Some("local+gpu".to_owned()))), None);

        // Rust / Oxide commands, wrapper scripts, and compound chains all use the
        // same placement request path as JS/TS and shell commands.
        let root = Path::new("/repo");
        let owner = || RunOwner::Checkout(root.to_path_buf());
        for text in [
            "bun run test",
            "oxide test",
            "cd web && oxide check",
            "sh scripts/oxide-selector.sh clippy -p effigy-changelog",
            "oxide check && bun test",
        ] {
            let spec = command(text, root);
            let request = placement_request("linux-x86_64", &spec, owner()).expect("request");
            assert_eq!(request.version, RunVersion::V2);
            assert_eq!(
                request.command,
                vec!["sh", "-c", text],
                "unified v2 dispatch keeps command `{text}`"
            );
        }
    }

    #[test]
    fn remote_task_env_places_injects_cache_defaults_without_overriding_explicit_env() {
        assert!(live_state_supports_env_places(&RemoteLiveState::Awake {
            load: None,
            labels: Vec::new(),
            run_capabilities: vec!["cwd".into(), "submodules".into(), "env_places".into()],
        }));
        assert!(!live_state_supports_env_places(&RemoteLiveState::Awake {
            load: None,
            labels: Vec::new(),
            run_capabilities: vec!["cwd".into(), "submodules".into()],
        }));
        assert!(
            !live_state_supports_env_places(&RemoteLiveState::Asleep),
            "sleeping or unreachable targets must not be assumed to support env_places before wake"
        );
        assert!(!live_state_supports_env_places(&RemoteLiveState::Unknown));

        let root = Path::new("/repo");
        let mut spec = command("bun test", root);
        spec.env = vec![
            (
                "CARGO_TARGET_DIR".to_owned(),
                EnvOverride::Plain("/custom/target".to_owned()),
            ),
            ("NPM_CONFIG_CACHE_REMOVED".to_owned(), EnvOverride::Remove),
            ("COREPACK_HOME".to_owned(), EnvOverride::Remove),
            (
                "OXIDE_PLATFORM".to_owned(),
                EnvOverride::Plain("linux-x86_64".to_owned()),
            ),
            (
                "PATH".to_owned(),
                EnvOverride::Plain("/custom/bin:/usr/bin".to_owned()),
            ),
        ];

        let with_places = remote_env_for_request(root, &spec, true).expect("env with defaults");
        assert_eq!(
            with_places
                .env
                .get("BUN_INSTALL_CACHE_DIR")
                .map(String::as_str),
            Some("${BARGE_SHARED_CACHE_DIR}/bun")
        );
        assert_eq!(
            with_places.env.get("npm_config_cache").map(String::as_str),
            Some("${BARGE_SHARED_CACHE_DIR}/npm")
        );
        assert_eq!(
            with_places
                .env
                .get("pnpm_config_store_dir")
                .map(String::as_str),
            Some("${BARGE_SHARED_CACHE_DIR}/pnpm")
        );
        assert_eq!(
            with_places.env.get("CARGO_HOME").map(String::as_str),
            Some("${BARGE_SHARED_CACHE_DIR}/cargo")
        );
        assert_eq!(
            with_places.env.get("CARGO_TARGET_DIR").map(String::as_str),
            Some("/custom/target"),
            "explicit task/suite env must win over env_places default"
        );
        assert!(
            !with_places.env.contains_key("COREPACK_HOME"),
            "explicit EnvOverride::Remove must not be re-inserted"
        );
        assert!(!with_places.env.contains_key("OXIDE_PLATFORM"));
        assert!(
            !with_places.env.contains_key("PATH"),
            "PATH is reserved by barged and handled in the remote command script"
        );
        assert_eq!(
            with_places.explicit_path,
            ExplicitPath::Set("/custom/bin:/usr/bin".to_owned())
        );

        let without_places =
            remote_env_for_request(root, &spec, false).expect("env without defaults");
        assert!(!without_places.env.contains_key("BUN_INSTALL_CACHE_DIR"));
        assert!(!without_places.env.contains_key("CARGO_HOME"));
        assert_eq!(
            without_places
                .env
                .get("CARGO_TARGET_DIR")
                .map(String::as_str),
            Some("/custom/target")
        );
    }

    #[test]
    fn remote_task_wakes_sleeping_target_to_probe_env_places_for_new_and_old_daemons() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        assert!(!live_state_supports_env_places(&RemoteLiveState::Asleep));

        for (machine_name, post_wake_caps, expected_env_places) in [
            (
                "sleeping-current",
                vec!["cwd", "submodules", "env_places"],
                true,
            ),
            ("sleeping-old", vec!["cwd", "submodules"], false),
        ] {
            let dir = tempfile::tempdir().expect("barge state");
            let state_dir = dir.path().join("state");
            std::fs::create_dir_all(&state_dir).expect("state dir");
            let wake_marker = dir.path().join("awake.marker");
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
            let port = listener.local_addr().expect("addr").port();

            let marker_server = wake_marker.clone();
            let caps_owned: Vec<String> =
                post_wake_caps.iter().map(|cap| (*cap).to_owned()).collect();
            let server = std::thread::spawn(move || {
                // Handle initial state probe (Asleep) + probe after wake (Awake) + up to 4 polls.
                let mut served = 0;
                while served < 5 {
                    let (mut stream, _) = match listener.accept() {
                        Ok(conn) => conn,
                        Err(_) => break,
                    };
                    let mut buf = [0_u8; 2048];
                    let _ = stream.read(&mut buf);
                    let awake = marker_server.is_file();
                    let body = serde_json::json!({
                        "schema": barge_machine::STATE_SCHEMA,
                        "power": if awake { "awake" } else { "asleep" },
                        "observed_at_unix_ms": 1_u64,
                        "machine_id": "machine-id-1",
                        "mode": "host",
                        "run_capabilities": if awake { caps_owned.clone() } else { Vec::<String>::new() },
                    })
                    .to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    served += 1;
                    if awake && served >= 3 {
                        break;
                    }
                }
            });

            std::fs::write(
                state_dir.join("run-targets.json"),
                serde_json::json!({
                    "remote": [{"machine": machine_name, "platform": "linux-x86_64", "max": 1}]
                })
                .to_string(),
            )
            .expect("targets");

            let record = barge_machine::Machine::new_without_mac(machine_name, "127.0.0.1")
                .expect("machine")
                .with_daemon_port(port)
                .expect("port")
                .with_wake_command(Some(vec![
                    "sh".to_owned(),
                    "-c".to_owned(),
                    format!("touch {}", shell_quote(&wake_marker.display().to_string())),
                ]))
                .expect("wake command")
                .with_wake_timeout_s(Some(10))
                .expect("wake timeout");
            let registry = barge_machine::Registry::open(&state_dir).expect("registry");
            registry.add(record).expect("add");

            let barge = Barge::open_with(
                state_dir.clone(),
                barge::os::platform(),
                Arc::new(barge::SystemClock::new()),
            )
            .expect("barge");

            let wake_result = resolve_machine_env_places(&barge, "wake-test", machine_name)
                .expect("resolve after wake");
            let WakeCapability::SupportsEnvPlaces(supported) = wake_result else {
                panic!("expected capability answer, got stopped");
            };
            assert_eq!(supported, expected_env_places, "machine={machine_name}");
            assert!(
                wake_marker.is_file(),
                "wake command ran for sleeping target"
            );

            let checkout = dir.path().join("checkout");
            std::fs::create_dir_all(&checkout).expect("checkout");
            let mut spec = command("vitest run", &checkout);
            spec.env = vec![("CI".to_owned(), EnvOverride::Plain("1".to_owned()))];
            let mut request =
                placement_request("linux-x86_64", &spec, RunOwner::Checkout(checkout.clone()))
                    .expect("request");
            let source = GitSource {
                repo: "git@example.com:org/repo.git".to_owned(),
                base: "a".repeat(40),
                tree: "b".repeat(40),
                dirty: false,
            };
            request_source(&mut request, &source, &checkout, &spec, supported)
                .expect("request source");

            assert_eq!(request.env.get("CI").map(String::as_str), Some("1"));
            if expected_env_places {
                for (key, default_value) in CACHE_ENV_DEFAULTS {
                    assert_eq!(
                        request.env.get(key).map(String::as_str),
                        Some(default_value),
                        "sleeping current target must get cache default `{key}` on wake-up run"
                    );
                }
            } else {
                for (key, _) in CACHE_ENV_DEFAULTS {
                    assert!(
                        !request.env.contains_key(key),
                        "sleeping older target must not receive `{key}` placeholder: {:?}",
                        request.env
                    );
                }
            }
            server.join().expect("server thread");
        }
    }

    #[test]
    fn remote_task_prepare_receives_explicit_path_and_deferred_project_env() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("checkout");
        let root = dir.path();
        std::fs::write(root.join("pnpm-lock.yaml"), "").expect("pnpm lock");
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"app\"\n").expect("Cargo.toml");
        std::fs::write(root.join("Cargo.lock"), "").expect("Cargo.lock");

        // Place fake `pnpm` and `cargo` ONLY in a custom bin directory absent
        // from the baseline `/usr/bin:/bin` PATH.
        let custom_bin = tempfile::tempdir().expect("custom bin");
        let log_file = dir.path().join("prepare.log");
        let fake_pnpm = custom_bin.path().join("pnpm");
        std::fs::write(
            &fake_pnpm,
            format!(
                "#!/bin/sh\nprintf 'pnpm:%s\\n' \"$*\" >> '{}'\n",
                log_file.display()
            ),
        )
        .expect("write pnpm");
        std::fs::set_permissions(&fake_pnpm, std::fs::Permissions::from_mode(0o755))
            .expect("chmod pnpm");

        let fake_cargo = custom_bin.path().join("cargo");
        std::fs::write(
            &fake_cargo,
            format!(
                "#!/bin/sh\nprintf 'cargo:%s|CARGO_HOME=%s\\n' \"$*\" \"${{CARGO_HOME-unset}}\" >> '{}'\n",
                log_file.display()
            ),
        )
        .expect("write cargo");
        std::fs::set_permissions(&fake_cargo, std::fs::Permissions::from_mode(0o755))
            .expect("chmod cargo");

        // Simulate a target WITHOUT `env_places`: `PATH` and `CARGO_HOME={project}/.effigy/cargo`
        // must both reach `prepare` as well as `command`.
        let mut spec = command("cargo test && pnpm test", root);
        spec.env = vec![
            (
                "PATH".to_owned(),
                EnvOverride::Plain(format!("{}:/usr/bin:/bin", custom_bin.path().display())),
            ),
            (
                "CARGO_HOME".to_owned(),
                EnvOverride::Plain("{project}/.effigy/cargo-home".to_owned()),
            ),
        ];
        let mut request = placement_request(
            "linux-x86_64",
            &spec,
            RunOwner::Checkout(root.to_path_buf()),
        )
        .expect("request");
        let source = GitSource {
            repo: "git@example.com:org/repo.git".to_owned(),
            base: "a".repeat(40),
            tree: "b".repeat(40),
            dirty: false,
        };
        request_source(&mut request, &source, root, &spec, false).expect("request source");

        assert!(!request.env.contains_key("PATH"));
        assert!(!request.env.contains_key("CARGO_HOME"));
        let prepare = request.prepare.as_ref().expect("prepare present");
        let prep_out = std::process::Command::new(&prepare[0])
            .args(&prepare[1..])
            .current_dir(root)
            .env("BARGE_WORK_DIR", root)
            .env("PATH", "/usr/bin:/bin")
            .env_remove("CARGO_HOME")
            .output()
            .expect("run prepare");
        assert!(
            prep_out.status.success(),
            "prepare stderr={}",
            String::from_utf8_lossy(&prep_out.stderr)
        );

        let expected = format!(
            "cargo:fetch --locked|CARGO_HOME={}/.effigy/cargo-home\npnpm:install --frozen-lockfile\n",
            root.display()
        );
        assert_eq!(std::fs::read_to_string(&log_file).expect("log"), expected);
    }

    #[test]
    fn remote_task_env_renders_project_placeholders_for_remote_checkout() {
        let dir = tempfile::tempdir().expect("checkout");
        let root = dir.path();
        let nested = root.join("packages/web");
        let mut spec = command("vitest run", &nested);
        spec.env = vec![
            (
                "DATA_DIR".to_owned(),
                EnvOverride::Plain("{project}/fixtures".to_owned()),
            ),
            (
                "REPO_DIR".to_owned(),
                EnvOverride::Plain("{repo}/shared".to_owned()),
            ),
            (
                "CUSTOM_CACHE".to_owned(),
                EnvOverride::Plain("${BARGE_CACHE_DIR}/vitest".to_owned()),
            ),
        ];

        let with_places = remote_env_for_request(root, &spec, true).expect("env with env_places");
        assert_eq!(
            with_places.env.get("DATA_DIR").map(String::as_str),
            Some("${BARGE_WORK_DIR}/packages/web/fixtures")
        );
        assert_eq!(
            with_places.env.get("REPO_DIR").map(String::as_str),
            Some("${BARGE_WORK_DIR}/packages/web/shared")
        );
        assert_eq!(
            with_places.env.get("CUSTOM_CACHE").map(String::as_str),
            Some("${BARGE_CACHE_DIR}/vitest")
        );

        let without_places =
            remote_env_for_request(root, &spec, false).expect("env without env_places");
        assert!(!without_places.env.contains_key("DATA_DIR"));
        assert!(!without_places.env.contains_key("REPO_DIR"));
        let script = remote_command_script(
            spec.command,
            Some("packages/web"),
            false,
            &without_places.explicit_path,
            &without_places.deferred_shell_env,
        );
        assert!(script.contains("DATA_DIR=\"$PWD\"'/fixtures'"), "{script}");
        assert!(script.contains("REPO_DIR=\"$PWD\"'/shared'"), "{script}");
    }

    #[test]
    fn remote_task_path_prepends_node_modules_after_prepare_and_respects_explicit_override() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("checkout");
        let root = dir.path();
        let remote_work = tempfile::tempdir().expect("simulated remote work dir");
        let remote_checkout = remote_work.path().join("checkout");
        let remote_pkg = remote_checkout.join("packages/web");
        std::fs::create_dir_all(&remote_pkg).expect("remote pkg");
        let shared_bin = tempfile::tempdir().expect("custom bin");
        let log_file = remote_work.path().join("invocations.log");

        // Local bare executable created by `prepare` at workspace root and package cwd.
        let install_bins = || {
            for bin_dir in [
                remote_checkout.join("node_modules/.bin"),
                remote_pkg.join("node_modules/.bin"),
            ] {
                std::fs::create_dir_all(&bin_dir).expect("bin dir");
            }
            let root_tool = remote_checkout.join("node_modules/.bin/workspace-tool");
            std::fs::write(
                &root_tool,
                format!(
                    "#!/bin/sh\nprintf 'root:%s\\n' \"$*\" >> '{}'\n",
                    log_file.display()
                ),
            )
            .expect("write root tool");
            std::fs::set_permissions(&root_tool, std::fs::Permissions::from_mode(0o755))
                .expect("chmod root tool");

            let pkg_vitest = remote_pkg.join("node_modules/.bin/vitest");
            std::fs::write(
                &pkg_vitest,
                format!(
                    "#!/bin/sh\nprintf 'pkg:%s\\n' \"$*\" >> '{}'\n",
                    log_file.display()
                ),
            )
            .expect("write vitest");
            std::fs::set_permissions(&pkg_vitest, std::fs::Permissions::from_mode(0o755))
                .expect("chmod vitest");

            let custom_vitest = shared_bin.path().join("vitest");
            std::fs::write(
                &custom_vitest,
                format!(
                    "#!/bin/sh\nprintf 'custom:%s\\n' \"$*\" >> '{}'\n",
                    log_file.display()
                ),
            )
            .expect("write custom vitest");
            std::fs::set_permissions(&custom_vitest, std::fs::Permissions::from_mode(0o755))
                .expect("chmod custom vitest");
        };
        install_bins();

        let source = GitSource {
            repo: "git@example.com:org/repo.git".to_owned(),
            base: "a".repeat(40),
            tree: "b".repeat(40),
            dirty: false,
        };
        let nested = root.join("packages/web");
        std::fs::create_dir_all(&nested).expect("local nested dir");

        // Case 1: Default PATH finds bare local `vitest` (cwd) and hoisted `workspace-tool` (root).
        let default_spec = command("vitest run && workspace-tool --ok", &nested);
        let mut default_req = placement_request(
            "linux-x86_64",
            &default_spec,
            RunOwner::Checkout(root.to_path_buf()),
        )
        .expect("req");
        require(
            &mut default_req,
            &Requirements {
                cwd: relative_cwd(root, &nested).expect("rel"),
                submodules: None,
            },
        )
        .expect("require");
        request_source(&mut default_req, &source, root, &default_spec, true).expect("source");
        assert!(!default_req.env.contains_key("PATH"));

        let out = std::process::Command::new(&default_req.command[0])
            .args(&default_req.command[1..])
            .current_dir(&remote_pkg)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .expect("run default script");
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(&log_file).expect("log"),
            "pkg:run\nroot:--ok\n"
        );

        // Case 2: Explicit PATH override does NOT prepend node_modules/.bin.
        std::fs::write(&log_file, "").expect("truncate");
        let mut override_spec = command("vitest run", &nested);
        override_spec.env = vec![(
            "PATH".to_owned(),
            EnvOverride::Plain(format!("{}:/usr/bin:/bin", shared_bin.path().display())),
        )];
        let mut override_req = placement_request(
            "linux-x86_64",
            &override_spec,
            RunOwner::Checkout(root.to_path_buf()),
        )
        .expect("req");
        require(
            &mut override_req,
            &Requirements {
                cwd: relative_cwd(root, &nested).expect("rel"),
                submodules: None,
            },
        )
        .expect("require");
        request_source(&mut override_req, &source, root, &override_spec, true).expect("source");
        assert!(
            !override_req.env.contains_key("PATH"),
            "PATH stays out of RunRequest.env"
        );
        let out = std::process::Command::new(&override_req.command[0])
            .args(&override_req.command[1..])
            .current_dir(&remote_pkg)
            .env("PATH", "/usr/bin:/bin")
            .output()
            .expect("run override script");
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(&log_file).expect("log"),
            "custom:run\n",
            "explicit PATH override wins over node_modules/.bin"
        );
    }

    #[test]
    fn remote_task_prepare_detects_js_and_rust_lockfiles() {
        let dir = tempfile::tempdir().expect("checkout");
        let root = dir.path();
        assert_eq!(
            prepare_command(root, root, "printf ok").expect("no lockfiles"),
            None
        );

        // Bun lockfile at root.
        std::fs::write(root.join("bun.lock"), "").expect("bun.lock");
        let bun_prep = prepare_command(root, root, "bun test")
            .expect("bun prep")
            .expect("some");
        assert!(bun_prep[2].contains("bun install --frozen-lockfile"));
        assert!(!bun_prep[2].contains("cargo fetch"));
        std::fs::remove_file(root.join("bun.lock")).expect("rm");

        // bun.lockb at root.
        std::fs::write(root.join("bun.lockb"), "").expect("bun.lockb");
        let bunb_prep = prepare_command(root, root, "bun test")
            .expect("bunb prep")
            .expect("some");
        assert!(bunb_prep[2].contains("bun install --frozen-lockfile"));
        std::fs::remove_file(root.join("bun.lockb")).expect("rm");

        // pnpm lockfile at root: uses env pnpm_config_store_dir instead of forcing --store-dir.
        std::fs::write(root.join("pnpm-lock.yaml"), "").expect("pnpm");
        let pnpm_prep = prepare_command(root, root, "pnpm test")
            .expect("pnpm prep")
            .expect("some");
        assert!(pnpm_prep[2].contains("pnpm install --frozen-lockfile"));
        assert!(
            !pnpm_prep[2].contains("--store-dir"),
            "pnpm prepare must rely on pnpm_config_store_dir env precedence: {}",
            pnpm_prep[2]
        );
        std::fs::remove_file(root.join("pnpm-lock.yaml")).expect("rm");

        // npm lockfile at root.
        std::fs::write(root.join("package-lock.json"), "{}").expect("npm");
        let npm_prep = prepare_command(root, root, "npm test")
            .expect("npm prep")
            .expect("some");
        assert!(npm_prep[2].contains("npm ci --prefer-offline"));
        std::fs::remove_file(root.join("package-lock.json")).expect("rm");

        // Rust lockfile at root + nested Cargo.toml via --manifest-path.
        std::fs::write(root.join("Cargo.toml"), "[workspace]\n").expect("Cargo.toml");
        std::fs::write(root.join("Cargo.lock"), "").expect("Cargo.lock");
        let rust_root = prepare_command(root, root, "oxide nextest run")
            .expect("rust root")
            .expect("some");
        assert!(rust_root[2].contains("cargo fetch --locked"));
        assert!(rust_root[2].contains("CARGO_NET_GIT_FETCH_WITH_CLI"));

        let nested_crate = root.join("crates/app");
        std::fs::create_dir_all(&nested_crate).expect("nested");
        std::fs::write(
            nested_crate.join("Cargo.toml"),
            "[package]\nname = \"app\"\n",
        )
        .expect("nested manifest");
        let rust_manifest = prepare_command(
            root,
            root,
            "cargo test --manifest-path crates/app/Cargo.toml",
        )
        .expect("manifest-path")
        .expect("some");
        assert!(
            rust_manifest[2]
                .contains("--manifest-path \"$BARGE_WORK_DIR\"/'crates/app/Cargo.toml'"),
            "{}",
            rust_manifest[2]
        );

        // Compound repo: both Cargo.lock and bun.lock at root.
        std::fs::write(root.join("bun.lock"), "").expect("bun.lock");
        let compound = prepare_command(root, root, "oxide check && bun test")
            .expect("compound")
            .expect("some");
        assert!(compound[2].contains("cargo fetch --locked"));
        assert!(compound[2].contains("bun install --frozen-lockfile"));

        // Subdirectory scoped: web/ has package.json + bun.lock, no Cargo.toml -> JS only.
        let web = root.join("web");
        std::fs::create_dir_all(&web).expect("web");
        std::fs::write(web.join("package.json"), "{}").expect("web pkg");
        std::fs::write(web.join("bun.lock"), "").expect("web lock");
        let web_only = prepare_command(root, &web, "bun test")
            .expect("web")
            .expect("some");
        assert!(web_only[2].contains("bun install --frozen-lockfile"));
        assert!(web_only[2].contains("\"$BARGE_WORK_DIR\"/'web'"));
        assert!(!web_only[2].contains("cargo fetch"));
    }

    #[test]
    fn remote_task_pnpm_prepare_honors_default_and_explicit_store_dir() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("checkout");
        let root = dir.path();
        std::fs::write(root.join("pnpm-lock.yaml"), "").expect("pnpm lock");

        let bin_dir = tempfile::tempdir().expect("bin");
        let recorded = root.join("pnpm-args-store.txt");
        let fake_pnpm = bin_dir.path().join("pnpm");
        std::fs::write(
            &fake_pnpm,
            format!(
                "#!/bin/sh\nprintf '%s|%s\\n' \"$*\" \"${{pnpm_config_store_dir-unset}}\" > '{}'\n",
                recorded.display()
            ),
        )
        .expect("write fake pnpm");
        std::fs::set_permissions(&fake_pnpm, std::fs::Permissions::from_mode(0o755))
            .expect("chmod pnpm");

        let prep = prepare_command(root, root, "pnpm test")
            .expect("prep")
            .expect("some");

        // Simulated Barge env_places expansion for default vs explicit pnpm_config_store_dir.
        let default_spec = command("pnpm test", root);
        let default_plan = remote_env_for_request(root, &default_spec, true).expect("default env");
        let expanded_default_store = default_plan
            .env
            .get("pnpm_config_store_dir")
            .expect("default store")
            .replace("${BARGE_SHARED_CACHE_DIR}", "/remote/shared-cache");

        let out_default = std::process::Command::new(&prep[0])
            .args(&prep[1..])
            .env("BARGE_WORK_DIR", root)
            .env("BARGE_SHARED_CACHE_DIR", "/remote/shared-cache")
            .env("pnpm_config_store_dir", &expanded_default_store)
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", bin_dir.path().display()),
            )
            .output()
            .expect("run default pnpm prep");
        assert!(out_default.status.success());
        assert_eq!(
            std::fs::read_to_string(&recorded).expect("recorded default"),
            "install --frozen-lockfile|/remote/shared-cache/pnpm\n"
        );

        let mut override_spec = command("pnpm test", root);
        override_spec.env = vec![(
            "pnpm_config_store_dir".to_owned(),
            EnvOverride::Plain("/custom/explicit/pnpm-store".to_owned()),
        )];
        let override_plan =
            remote_env_for_request(root, &override_spec, true).expect("override env");
        let out_override = std::process::Command::new(&prep[0])
            .args(&prep[1..])
            .env("BARGE_WORK_DIR", root)
            .env("BARGE_SHARED_CACHE_DIR", "/remote/shared-cache")
            .env(
                "pnpm_config_store_dir",
                override_plan
                    .env
                    .get("pnpm_config_store_dir")
                    .expect("override"),
            )
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", bin_dir.path().display()),
            )
            .output()
            .expect("run override pnpm prep");
        assert!(out_override.status.success());
        assert_eq!(
            std::fs::read_to_string(&recorded).expect("recorded override"),
            "install --frozen-lockfile|/custom/explicit/pnpm-store\n"
        );
    }

    #[test]
    fn remote_task_request_is_v2_with_cwd_and_explicit_env_only() {
        let root = Path::new("/repo");
        let app = root.join("web/app");
        let mut spec = command("bun run test", &app);
        spec.env = vec![
            ("CI".to_owned(), EnvOverride::Plain("1".to_owned())),
            ("GONE".to_owned(), EnvOverride::Remove),
        ];
        let owner = RunOwner::Checkout(root.to_path_buf());
        let mut request = placement_request("linux-x86_64+display", &spec, owner).expect("request");
        assert_eq!(request.version, RunVersion::V2);
        assert_eq!(
            request.command,
            vec!["sh", "-c", "bun run test"],
            "the rendered command runs through sh"
        );
        assert!(request.needs.display);
        assert_eq!(request.fallback, Fallback::LocalAllowed);
        assert_eq!(
            request.submodules, None,
            "no submodule policy until a checkout needs one"
        );

        let source = GitSource {
            repo: "git@example.com:org/repo.git".to_owned(),
            base: "a".repeat(40),
            tree: "b".repeat(40),
            dirty: false,
        };
        request.source = RunSource {
            repo: source.repo.clone(),
            base: source.base.clone(),
            tree: source.tree.clone(),
            bundle: None,
            archive: None,
            patch: None,
        };
        require(
            &mut request,
            &Requirements {
                cwd: relative_cwd(root, &app).expect("cwd"),
                submodules: None,
            },
        )
        .expect("requirements");
        request.env = remote_env_for_request(root, &spec, false).expect("env").env;
        assert_eq!(request.cwd.as_deref(), Some("web/app"));
        assert_eq!(request.env.get("CI").map(String::as_str), Some("1"));
        assert!(!request.env.contains_key("GONE"));
        assert!(request.source.patch.is_none());
    }

    #[test]
    fn remote_task_cwd_stays_inside_the_checkout() {
        let root = Path::new("/repo");
        assert_eq!(relative_cwd(root, root).expect("root"), None);
        assert_eq!(
            relative_cwd(root, &root.join("a/b")).expect("nested"),
            Some("a/b".to_owned())
        );
        assert!(relative_cwd(root, Path::new("/elsewhere")).is_err());
    }

    #[test]
    fn remote_task_a_container_match_is_not_a_host_match() {
        let command = "bun run test";
        assert!(host_refusal(&Placement::Host, command, None).is_none());

        let container = host_refusal(
            &Placement::Container {
                lease_id: "lease-1".to_owned(),
            },
            command,
            None,
        )
        .expect("a container-only match is refused");
        assert!(
            container.to_string().contains("container placement"),
            "{container}"
        );

        let refused = host_refusal(
            &Placement::Refused {
                why: "no target matches".to_owned(),
            },
            command,
            Some("the checkout cannot be sent"),
        )
        .expect("a refused placement is refused");
        let text = refused.to_string();
        assert!(text.contains("no target matches"), "{text}");
        assert!(text.contains("the checkout cannot be sent"), "{text}");
    }

    #[test]
    fn remote_task_preflight_names_a_plain_checkout_and_its_cwd() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = plain_checkout(dir.path());
        std::fs::create_dir_all(app.join("web/app")).expect("nested");
        assert_eq!(
            preflight(&app, &app).expect("ships"),
            Requirements {
                cwd: None,
                submodules: None
            }
        );
        assert_eq!(
            preflight(&app, &app.join("web/app")).expect("ships"),
            Requirements {
                cwd: Some("web/app".to_owned()),
                submodules: None
            }
        );
    }

    #[test]
    fn remote_task_preflight_refuses_a_checkout_without_origin() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).expect("app");
        git_fixture(&app, &["init", "-q"]);
        std::fs::write(app.join("README"), "app\n").expect("file");
        git_fixture(&app, &["add", "."]);
        git_fixture(&app, &["commit", "-q", "-m", "app"]);
        let refused = preflight(&app, &app).expect_err("no origin");
        assert!(refused.contains("no `origin`"), "{refused}");
    }

    #[test]
    fn remote_task_preflight_ships_a_clean_submodule_with_checkout_mode() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = checkout_with_submodule(dir.path());
        let requirements = preflight(&app, &app).expect("a clean submodule ships");
        assert_eq!(requirements.submodules, Some(SubmoduleMode::Checkout));
    }

    #[test]
    fn remote_task_preflight_refuses_a_dirty_submodule() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = checkout_with_submodule(dir.path());
        std::fs::write(app.join("vendor/lib/README"), "changed\n").expect("edit submodule");
        let refused = preflight(&app, &app).expect_err("a dirty submodule is unshippable");
        assert!(refused.contains("uncommitted changes"), "{refused}");
    }

    #[test]
    fn remote_task_preflight_refuses_an_uninitialized_submodule() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = checkout_with_submodule(dir.path());
        git_fixture(
            &app,
            &["submodule", "deinit", "-q", "-f", "--", "vendor/lib"],
        );
        let refused = preflight(&app, &app).expect_err("an uninitialized submodule is unshippable");
        assert!(refused.contains("not checked out"), "{refused}");
    }

    /// A Barge account whose remote targets all run linux-x86_64, in the order named.
    fn barge_with_targets(root: &Path, machines: &[&str]) -> Barge {
        let state = root.join("state");
        std::fs::create_dir_all(&state).expect("state");
        let remotes: Vec<serde_json::Value> = machines
            .iter()
            .map(|machine| {
                serde_json::json!({"machine": machine, "platform": "linux-x86_64", "max": 1})
            })
            .collect();
        std::fs::write(
            state.join("run-targets.json"),
            serde_json::json!({ "remote": remotes }).to_string(),
        )
        .expect("targets");
        Barge::open_with(
            state,
            barge::os::platform(),
            Arc::new(barge::SystemClock::new()),
        )
        .expect("account")
    }

    /// Reports each machine's run capabilities, as its daemon would.
    struct TargetCapabilities(BTreeMap<String, Vec<String>>);

    impl TargetCapabilities {
        fn new(machines: &[(&str, &[&str])]) -> Self {
            Self(
                machines
                    .iter()
                    .map(|(machine, capabilities)| {
                        (
                            (*machine).to_owned(),
                            capabilities.iter().map(|cap| (*cap).to_owned()).collect(),
                        )
                    })
                    .collect(),
            )
        }
    }

    impl RemoteStateProbe for TargetCapabilities {
        fn probe(&self, machine: &str) -> RemoteLiveState {
            RemoteLiveState::Awake {
                load: None,
                labels: Vec::new(),
                run_capabilities: self.0.get(machine).cloned().unwrap_or_default(),
            }
        }
    }

    /// The machine Barge would choose for `request`, or `None` when no remote wins.
    fn chosen_machine(
        barge: &Barge,
        request: &RunRequest,
        probe: &TargetCapabilities,
    ) -> Option<String> {
        match barge
            .run_preview_with_probe(request, probe)
            .expect("preview")
        {
            RunPreview::Remote { machine, .. } => Some(machine),
            _ => None,
        }
    }

    #[test]
    fn remote_task_placement_chooses_only_a_target_that_can_take_the_checkout() {
        let dir = tempfile::tempdir().expect("account");
        // `old` is listed first, so it wins any tie that the requirements do not break.
        let barge = barge_with_targets(dir.path(), &["old", "new"]);
        let probe = TargetCapabilities::new(&[("old", &[]), ("new", &["cwd", "submodules"])]);
        let spec = command("bun run test", Path::new("/repo"));
        let owner = || RunOwner::Checkout(PathBuf::from("/repo"));
        let cwd_needs = Requirements {
            cwd: Some("web/app".to_owned()),
            submodules: None,
        };
        let submodule_needs = Requirements {
            cwd: None,
            submodules: Some(SubmoduleMode::Checkout),
        };

        let mut plain = placement_request("linux-x86_64", &spec, owner()).expect("request");
        require(
            &mut plain,
            &Requirements {
                cwd: None,
                submodules: None,
            },
        )
        .expect("no needs");
        assert_eq!(
            chosen_machine(&barge, &plain, &probe).as_deref(),
            Some("old"),
            "without a need, the first target wins: the choice the requirements must change"
        );

        let mut in_subdirectory =
            placement_request("linux-x86_64", &spec, owner()).expect("request");
        require(&mut in_subdirectory, &cwd_needs).expect("cwd need");
        assert_eq!(
            chosen_machine(&barge, &in_subdirectory, &probe).as_deref(),
            Some("new"),
            "a working directory skips the target that cannot take it"
        );

        let mut with_submodules =
            placement_request("linux-x86_64", &spec, owner()).expect("request");
        require(&mut with_submodules, &submodule_needs).expect("submodule need");
        assert_eq!(
            chosen_machine(&barge, &with_submodules, &probe).as_deref(),
            Some("new"),
            "a submodule checkout skips the target that cannot take it"
        );
    }

    #[test]
    fn remote_task_placement_refuses_when_no_target_can_take_the_checkout() {
        let dir = tempfile::tempdir().expect("account");
        let barge = barge_with_targets(dir.path(), &["old"]);
        let probe = TargetCapabilities::new(&[("old", &[])]);
        let spec = command("bun run test", Path::new("/repo"));
        let mut request = placement_request(
            "linux-x86_64",
            &spec,
            RunOwner::Checkout(PathBuf::from("/repo")),
        )
        .expect("request");
        require(
            &mut request,
            &Requirements {
                cwd: Some("web/app".to_owned()),
                submodules: Some(SubmoduleMode::Checkout),
            },
        )
        .expect("needs");
        assert_eq!(
            chosen_machine(&barge, &request, &probe),
            None,
            "a target that lacks the needs is never chosen"
        );
    }

    /// A transport whose run lives until it is cancelled, as Barge's own does.
    struct Fake {
        runs: AtomicUsize,
        saw_cancel: AtomicBool,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                runs: AtomicUsize::new(0),
                saw_cancel: AtomicBool::new(false),
            }
        }
    }

    fn run_result(outcome: RunOutcome) -> RunResult {
        RunResult {
            machine: "bazzite".into(),
            platform: Platform {
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            repo: "https://example.invalid/effigy.git".into(),
            base: "a".repeat(40),
            patch_digest: None,
            tree: "b".repeat(40),
            toolchain: None,
            command: Vec::new(),
            cwd: None,
            started_ms: 1,
            finished_ms: 2,
            waking_ms: None,
            outcome,
            failed_stage: None,
            log: LogRef {
                digest: "sha256:log".into(),
                location: "/v1/runs/logs/run-1".into(),
            },
            area: None,
            outputs: Vec::new(),
            source_mode: None,
            image: None,
            mode: None,
            labels: Vec::new(),
        }
    }

    impl RemoteTransport for Fake {
        type Lease = ();

        fn lease_id(&self, _lease: &()) -> String {
            "fake".to_owned()
        }

        fn run(
            &self,
            _lease: &(),
            _request: &RunRequest,
            cancel: &AtomicBool,
            _events: &mut dyn FnMut(RunEvent),
        ) -> Result<RunResult, String> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let started = std::time::Instant::now();
            while !cancel.load(Ordering::SeqCst) {
                if started.elapsed() > Duration::from_secs(10) {
                    return Err("the run was never cancelled".to_owned());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            self.saw_cancel.store(true, Ordering::SeqCst);
            Ok(run_result(RunOutcome::Cancelled))
        }

        fn fetch(
            &self,
            _log: &LogRef,
            _output: OutputSelector<'_>,
            _dest: &Path,
        ) -> Result<FetchedOutput, String> {
            Err("unused by these tests".to_owned())
        }

        fn return_lease(&self, _lease: &()) -> Result<(), String> {
            Ok(())
        }
    }

    fn fake_request() -> RunRequest {
        let spec = command("bun run test", Path::new("/repo"));
        placement_request(
            "linux-x86_64",
            &spec,
            RunOwner::Checkout(PathBuf::from("/repo")),
        )
        .expect("request")
    }

    fn cancelled(code: i32) -> StopState {
        (
            code,
            WorkloadOutcome::Cancelled {
                cause: StopCause::Requested,
                signal: None,
            },
        )
    }

    #[test]
    fn remote_task_exit_status_propagates_from_the_machine() {
        let machine = "bazzite";
        let exited = exit_of(&RunOutcome::Exited { code: 0 }, machine).expect("exit");
        assert_eq!(
            (exited.0, exited.1, exited.2),
            (0, WorkloadOutcome::Succeeded, false)
        );

        let failed = exit_of(&RunOutcome::Exited { code: 3 }, machine).expect("failure");
        assert_eq!(
            (failed.0, failed.1),
            (3, WorkloadOutcome::Failed { code: 3 })
        );

        let signalled = exit_of(&RunOutcome::Signalled { signal: 9 }, machine).expect("signal");
        assert_eq!(signalled.0, 137);

        let timed_out = exit_of(&RunOutcome::BudgetExpired, machine).expect("budget");
        assert_eq!(timed_out.0, TIMED_OUT_CODE);
        assert!(matches!(timed_out.1, WorkloadOutcome::TimedOut { .. }));

        let stopped = exit_of(&RunOutcome::Cancelled, machine).expect("cancelled");
        assert!(stopped.2, "a stop the run recorded is a stopped workload");

        assert!(exit_of(
            &RunOutcome::Infrastructure {
                stage: RunStage::Syncing,
                reason: "no route".to_owned(),
            },
            machine,
        )
        .is_err());
    }

    #[test]
    fn remote_task_stop_before_launch_sends_nothing_to_the_machine() {
        let fake = Fake::new();
        let held = LeaseGuard::hold(&fake, ());
        let launch = launch(&held, &mut || Some(cancelled(1)), &fake_request(), true);
        let exit = finish(launch, "bun run test").expect("stopped exit");
        assert!(exit.stopped);
        assert_eq!(exit.workload, cancelled(1).1);
        assert_eq!(fake.runs.load(Ordering::SeqCst), 0, "no run was sent");
    }

    #[test]
    fn remote_task_stop_during_the_run_cancels_the_machine_and_settles_as_stopped() {
        let fake = Fake::new();
        let held = LeaseGuard::hold(&fake, ());
        // Quiet before launch, then a stop observed while the run is in flight.
        let probes = Cell::new(0);
        let mut probe = || {
            probes.set(probes.get() + 1);
            (probes.get() >= 2).then(|| cancelled(1))
        };
        let launch = launch(&held, &mut probe, &fake_request(), true);
        let exit = finish(launch, "bun run test").expect("cancelled exit");
        assert!(
            fake.saw_cancel.load(Ordering::SeqCst),
            "Barge observed the cancellation"
        );
        assert!(exit.stopped);
        assert_eq!(exit.workload, cancelled(1).1);
        assert_eq!(exit.code, 1);
        assert_eq!(fake.runs.load(Ordering::SeqCst), 1);
    }
}
