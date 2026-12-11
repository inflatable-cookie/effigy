//! Remote placement for a host command or test suite whose scope selects a
//! platform (effigy#1213, effigy#1216, Barge v2).
//!
//! Any command or test suite with a non-local platform in its scope is a
//! placement candidate. Barge decides where it runs. The checkout's working
//! directory and submodule needs are part of the placement request, so Barge
//! only chooses a machine that can take them. A remote placement sends the
//! checkout to that machine, offers persistent cache defaults to targets that
//! advertise `"env_places"`, attaches an ecosystem `prepare` command for
//! detected JS/Rust lockfiles, and returns its exit status and output.
//! Otherwise the command runs on this host only when this host natively
//! satisfies the requirement, with any inherited `OXIDE_PLATFORM` cleared.
//! A container match is refused: this dispatcher does not run tasks in
//! containers. A checkout the machine cannot receive takes the same host rule.
//!
//! A stop that arrives before the remote run starts sends nothing. A stop that
//! arrives during the run cancels it through Barge's cancellation flag.
//!
//! A portable `platform = "any"` placement whose machine fails at a stage
//! before the command starts (waking or connecting an unreachable machine,
//! for example) falls back to this host with a warning, after its lease is
//! returned: the command provably never ran there. A failure at or after
//! the running stage, and any non-portable platform, stays fail-closed.
//!
//! The module is split by concern: this file holds the entrypoints, Barge
//! placement and lease lifecycle, Git/submodule preflight, and dispatch, launch
//! and finish; [`env`] owns the remote environment and the contained `barged`
//! `env_places`/`PATH` protocol; [`prepare`] owns lockfile detection and the
//! ecosystem `prepare` command; `tests.rs` holds the suite.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use barge::run::{
    Capabilities, Fallback, MachineLease, PlatformConstraint, PlatformRequirement, Resolution,
    RunOutcome, RunRequest, RunResult, RunSource, RunStage, RunVersion, SubmoduleMode,
};
use barge::Barge;
use barge_machine::{RunEvent, RunOutputStream};
use effigy_kernel::ctx::StopCause;
use effigy_kernel::outcome::WorkloadOutcome;
use effigy_manifest::ManifestTaskPlatform;

use super::process::{workload, PlainCommand, PlainExit};
use crate::runner::container_command::barge_remote_build::{
    self as remote_build, BargeTransport, GitSource, LeaseGuard, RemoteTransport,
};
use crate::runner::container_command::workspace_artifact_source;
use crate::runner::container_command::{barge_leases, barge_lifecycle};
use crate::runner::error::RunnerError;

mod env;
mod prepare;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(in crate::runner) use env::remote_env_for_tests;
use env::{
    env_places_marker_key, join_shell_preamble, remote_effective_env_preamble,
    remote_env_for_request, remote_script,
};
use prepare::prepare_command_with_preamble;

const DEFAULT_BUDGET: Duration = Duration::from_secs(3600);
/// The exit status of a remote run that outlived its budget, as `timeout(1)` reports it.
const TIMED_OUT_CODE: i32 = 124;
/// How often the waiting caller reads the stop state while the remote run is in flight.
const POLL: Duration = Duration::from_millis(20);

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
    try_run_with_scope(label, super::spawn_env::platform_override(), command, None)
}

/// Run `command` on the Barge target `platform` selects. Used by `[test.suites]`
/// so each suite's own resolved platform goes through the unified v2 path, and
/// refuses unsupported remote lifecycle steps only if placed on a remote target.
pub(in crate::runner) fn try_run_for_platform_checked(
    label: &str,
    platform: &str,
    command: &PlainCommand<'_>,
    remote_error: Option<&str>,
) -> Result<Option<PlainExit>, RunnerError> {
    try_run_with_scope(
        label,
        Some(Some(platform.to_owned())),
        command,
        remote_error,
    )
}

fn try_run_with_scope(
    label: &str,
    scope: Option<Option<String>>,
    command: &PlainCommand<'_>,
    remote_error: Option<&str>,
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
    place_and_run(&barge, label, &platform, command, remote_error)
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
    let closure = workspace_artifact_source::working_tree_source(checkout)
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
    remote_error: Option<&str>,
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
    PlacementContext {
        barge,
        label,
        command,
        request,
        wait,
        resolution,
        note,
        remote_error,
        platform: platform.to_owned(),
    }
    .resolve()
}

/// Everything Barge's answer is settled with: the request it judged, the budget
/// and machine it judged it for, the answer itself, and why the checkout could
/// not be staged when it could not.
struct PlacementContext<'c, 'a> {
    barge: &'c Barge,
    label: &'c str,
    command: &'c PlainCommand<'a>,
    request: RunRequest,
    wait: Duration,
    resolution: Resolution,
    note: Option<String>,
    remote_error: Option<&'c str>,
    platform: String,
}

impl PlacementContext<'_, '_> {
    /// Dispatch to the chosen machine, return a lease this placement may not
    /// use, or apply the host rule.
    fn resolve(self) -> Result<Option<PlainExit>, RunnerError> {
        let Self {
            barge,
            label,
            command,
            request,
            wait,
            resolution,
            note,
            remote_error,
            platform,
        } = self;
        match (resolution, note) {
            (Resolution::Remote { lease, .. }, None) => {
                if let Some(reason) = remote_error {
                    let id = lease.id().to_owned();
                    drop(lease);
                    barge.machine_return(&id).map_err(|error| {
                        RunnerError::task_invocation(format!(
                            "cannot return machine lease `{id}` after an unsupported remote step refusal: {error}"
                        ))
                    })?;
                    return Err(RunnerError::task_invocation(reason));
                }
                dispatch_remote(barge, label, lease, request, wait, command, &platform)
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
        image: None,
        source: empty_source(),
        version: RunVersion::V2,
        prepare: None,
        command: vec![
            "sh".to_owned(),
            "-c".to_owned(),
            remote_script(command).to_owned(),
        ],
        cwd: None,
        command_offline: false,
        env: BTreeMap::new(),
        env_place_defaults: BTreeMap::new(),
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
    platform: &str,
) -> Result<Option<PlainExit>, RunnerError> {
    let transport = BargeTransport { barge };
    // The guard returns the lease on every path out, including the failures
    // below that happen before the machine is asked to run anything.
    let mut held = LeaseGuard::hold(&transport, lease);
    let checkout = effigy_core::worktree_scope::checkout_root(command.cwd);
    let source = match remote_build::git_source_for_remote_task(&checkout) {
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
    // Scratch holds the patch until the run has finished.
    let _scratch = request_source(&mut request, &source, &checkout, command)?;
    let launch = launch(
        &held,
        &mut || pending_stop(label),
        &request,
        command.capture,
    );
    release(&mut held, command.command)?;
    // A portable `platform = "any"` placement whose machine never started
    // the command (unreachable at waking/connecting, or another stage
    // before the running stage) falls back to this host: the lease is
    // already returned above, so the caller runs the command locally.
    if let Some(warning) = local_fallback_warning(platform, &launch) {
        eprintln!("warning: {warning}");
        return Ok(None);
    }
    finish(launch, command.command).map(Some)
}

/// The warning for a local fallback, when this launch qualifies for one: a
/// portable `any` platform, a confirmed infrastructure failure at a stage
/// before the command started running, and no stop observed. Everything
/// else keeps the fail-closed remote outcome: a started command's exit,
/// signal, budget expiry or cancellation, a failure while running, an
/// unknown stage, a transport error with no confirmed outcome, and any
/// platform this host does not natively satisfy (such as `linux-x86_64`
/// on a macOS host) never fall back.
fn local_fallback_warning(platform: &str, launch: &Launch) -> Option<String> {
    let Launch::Ran(run) = launch else {
        return None;
    };
    if run.stop.is_some() {
        return None;
    }
    let result = run.result.as_ref().ok()?;
    let RunOutcome::Infrastructure { stage, reason } = &result.outcome else {
        return None;
    };
    if !is_pre_execution_stage(*stage) {
        return None;
    }
    let parsed = ManifestTaskPlatform::parse(platform).ok()?;
    if !parsed.is_portable_any() {
        return None;
    }
    Some(format!(
        "remote task on `{}` failed at {}: {reason}; falling back to local execution \
         because platform `{platform}` is portable to this host",
        result.machine,
        remote_build::stage_label(*stage),
    ))
}

/// Whether a remote stage runs before the command itself starts. A failure
/// there proves the command never ran, so a portable placement may run it
/// here instead. The running stage and stages this Effigy does not know
/// prove no such thing and stay fail-closed.
fn is_pre_execution_stage(stage: RunStage) -> bool {
    matches!(
        stage,
        RunStage::Connecting
            | RunStage::Waking
            | RunStage::Syncing
            | RunStage::Fetching
            | RunStage::Preparing
            | RunStage::Toolchain
    )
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
    // The checkout could not be staged for a remote target, and this host cannot run
    // it either. The staging refusal is the cause, after the contract phrase. Barge's
    // own refusal is left out: for a host mismatch it reads as an unexplained denial.
    if let (Placement::Refused { .. }, Some(note)) = (placement, note) {
        return Some(RunnerError::task_invocation(format!(
            "`{command}` cannot run on this host or a Barge target: could not stage source for the remote Barge target: {note} (this host does not match the requested platform)"
        )));
    }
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

/// Fill the request with the checkout's source, explicit environment and
/// capability-gated cache defaults, remote command `PATH` setup, ecosystem
/// `prepare` command when lockfiles are present, and any dirty-tree patch.
fn request_source(
    request: &mut RunRequest,
    source: &GitSource,
    checkout: &Path,
    command: &PlainCommand<'_>,
) -> Result<Option<tempfile::TempDir>, RunnerError> {
    request.source = RunSource {
        repo: source.repo.clone(),
        base: source.base.clone(),
        tree: source.tree.clone(),
        bundle: None,
        archive: None,
        patch: None,
    };
    // Barge only learns the live daemon capability after wake, so keep explicit
    // place-dependent values in preambles that select a path at execution time.
    let env_plan = remote_env_for_request(checkout, command, false)?;
    let env_places_marker = if request.version == RunVersion::V2 {
        env_places_marker_key(&env_plan)
    } else {
        None
    };
    request.env = env_plan.env;
    request.env_place_defaults = env_plan.env_place_defaults.clone();
    if let Some(marker) = &env_places_marker {
        request
            .env_place_defaults
            .insert(marker.clone(), "1".to_owned());
    }
    let rel_cwd = relative_cwd(checkout, command.cwd)?;
    let command_preamble = remote_effective_env_preamble(
        &env_plan.explicit_path,
        &env_plan.deferred_shell_env,
        rel_cwd.as_deref(),
        env_places_marker.as_deref(),
        true,
    );
    let script = join_shell_preamble(&command_preamble, remote_script(command));
    request.command = vec!["sh".to_owned(), "-c".to_owned(), script];
    let prepare_preamble = remote_effective_env_preamble(
        &env_plan.explicit_path,
        &env_plan.deferred_shell_env,
        rel_cwd.as_deref(),
        env_places_marker.as_deref(),
        false,
    );
    // Preparation reads targets from the local command: its literal paths map
    // to the same checkout the machine holds. The remote form names its root by
    // a variable, which target detection cannot resolve.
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

/// The checkout-relative working directory, `None` at the checkout root.
pub(super) fn relative_cwd(checkout: &Path, cwd: &Path) -> Result<Option<String>, RunnerError> {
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
