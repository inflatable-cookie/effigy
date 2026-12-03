//! Remote placement for a host command whose scope selects a platform
//! (effigy#1213, Barge v2).
//!
//! A command with a non-local platform in its scope is a placement candidate.
//! Barge decides where it runs. A remote placement sends the checkout to that
//! machine and returns its exit status and output. Otherwise the command runs on
//! this host only when this host natively satisfies the requirement. A container
//! match is refused: this dispatcher does not run tasks in containers. A checkout
//! the machine cannot receive takes the same host rule.
//!
//! A stop that arrives before the remote run starts sends nothing. A stop that
//! arrives during the run cancels it through Barge's cancellation flag.
//!
//! Commands that invoke Oxide, or reach a file that does (directly, through a
//! script, or through a package or task manifest), never leave this host yet.
//! Task 2 retires that guard once Oxide runs on the remote targets.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use barge::run::{
    Capabilities, Fallback, MachineLease, PlatformConstraint, PlatformRequirement, Resolution,
    RunOutcome, RunRequest, RunResult, RunSource, RunVersion, SubmoduleMode,
};
use barge::Barge;
use barge_machine::{RunEvent, RunOutputStream};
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
/// The scope variable Oxide reads; it never reaches a remote command.
const OXIDE_PLATFORM: &str = "OXIDE_PLATFORM";
/// A file the Oxide guard reads up to this size. A larger file counts as
/// Oxide-capable, so an unread script keeps the command on this host.
const SCRIPT_SCAN_LIMIT: u64 = 4 * 1024 * 1024;
/// How many files a reference chain is followed through. Past this depth a
/// further reference keeps the command on this host.
const SCAN_DEPTH: usize = 4;
/// How many distinct files one guard decision may read before it keeps the
/// command on this host.
const SCAN_FILES: usize = 128;
/// Commands that run a script or task a manifest defines.
const INVOKERS: &[&str] = &[
    "bun", "bunx", "npm", "npx", "pnpm", "yarn", "make", "just", "effigy", "turbo", "nx",
];
/// The manifests an invoker's scripts and tasks are defined in.
const INVOKER_MANIFESTS: &[&str] = &[
    "package.json",
    "Makefile",
    "makefile",
    "justfile",
    "Justfile",
    "effigy.toml",
    "config/tasks.toml",
];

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
    let Some(platform) = remote_candidate(
        super::spawn_env::platform_override(),
        command.command,
        command.cwd,
    ) else {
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

/// The platform a command's scope names, when that command may leave the host.
fn remote_candidate(scope: Option<Option<String>>, command: &str, cwd: &Path) -> Option<String> {
    let platform = scope.flatten()?;
    if ManifestTaskPlatform::parse(&platform).ok()?.is_local() || uses_oxide_contract(command, cwd)
    {
        return None;
    }
    Some(platform)
}

/// Whether a command invokes Oxide, reads `OXIDE_PLATFORM`, or reaches a file
/// that does. The text match is deliberately wide: any word containing `oxide`
/// keeps the command here. File references are followed through script and
/// manifest contents up to `SCAN_DEPTH`, and a reference the guard cannot follow
/// keeps the command here too.
fn uses_oxide_contract(command: &str, cwd: &Path) -> bool {
    if command.to_ascii_lowercase().contains("oxide") {
        return true;
    }
    let words: Vec<&str> = command_words(command).collect();
    let mut pending: Vec<(PathBuf, usize)> = words.iter().map(|word| (cwd.join(word), 1)).collect();
    if words.iter().any(|word| INVOKERS.contains(word)) {
        pending.extend(INVOKER_MANIFESTS.iter().map(|name| (cwd.join(name), 1)));
    }
    let mut seen = HashSet::new();
    while let Some((path, depth)) = pending.pop() {
        if !path.is_file() || !seen.insert(path.clone()) {
            continue;
        }
        if seen.len() > SCAN_FILES {
            return true;
        }
        let Ok(bytes) = read_scanned(&path) else {
            return true;
        };
        if bytes
            .windows(5)
            .any(|window| window.eq_ignore_ascii_case(b"oxide"))
        {
            return true;
        }
        let text = String::from_utf8_lossy(&bytes);
        let base = path.parent().unwrap_or(cwd);
        for word in command_words(&text) {
            for candidate in [base.join(word), cwd.join(word)] {
                if candidate.is_file() {
                    if depth >= SCAN_DEPTH {
                        return true;
                    }
                    pending.push((candidate, depth + 1));
                }
            }
        }
    }
    false
}

/// The words of a command or a script, split on whitespace and shell punctuation.
fn command_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| {
        character.is_whitespace() || ";&|()<>\"'`${}[],:=".contains(character)
    })
    .filter(|word| !word.is_empty())
}

fn read_scanned(path: &Path) -> std::io::Result<Vec<u8>> {
    if std::fs::metadata(path)?.len() > SCRIPT_SCAN_LIMIT {
        return Err(std::io::Error::other("too large to scan"));
    }
    std::fs::read(path)
}

/// The stop a run has observed, if any: a routed signal, an interrupt, a stop the
/// run recorded, or an exhausted budget. This reads the calling thread's run state,
/// so it is only called from the thread that owns the run.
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

fn place_and_run(
    barge: &Barge,
    label: &str,
    platform: &str,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    let checkout = effigy_core::worktree_scope::checkout_root(command.cwd);
    let owner = barge_leases::resolve_container_owner(barge, &checkout, command.cwd)?;
    let request = placement_request(platform, command, owner)?;
    let wait = barge_leases::lease_wait_budget_for(None)?;
    let resolution =
        barge_machine::run_resolve(barge, &request, Some(wait), &mut |_| {}).map_err(|error| {
            RunnerError::task_invocation(format!("Barge task placement failed: {error}"))
        })?;
    match resolution {
        Resolution::Remote { lease, .. } => {
            dispatch_remote(barge, label, lease, request, wait, command)
        }
        other => host_run(barge, placement_of(other), command.command, None),
    }
}

/// The request placement judges: platform, needs, budget and the command. The
/// source, working directory, environment and patch are added only once a remote
/// machine is chosen, so a local placement never reads the Git state.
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

/// Finish a chosen remote placement. A checkout the machine cannot receive takes
/// the host rule. Otherwise the command is sent, watched for a stop, and its
/// lease returned.
fn dispatch_remote(
    barge: &Barge,
    label: &str,
    lease: MachineLease,
    mut request: RunRequest,
    wait: Duration,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    let transport = BargeTransport { barge };
    // The guard returns the lease on every path out, including the failures
    // below that happen before the machine is asked to run anything.
    let mut held = LeaseGuard::hold(&transport, lease);
    let checkout = effigy_core::worktree_scope::checkout_root(command.cwd);
    let shipment = match shipment(&checkout) {
        Ok(shipment) => shipment,
        Err(reason) => {
            release(&mut held, command.command)?;
            request.fallback = Fallback::LocalOnly;
            let resolution = barge_machine::run_resolve(barge, &request, Some(wait), &mut |_| {})
                .map_err(|error| {
                RunnerError::task_invocation(format!("Barge host placement failed: {error}"))
            })?;
            return host_run(
                barge,
                placement_of(resolution),
                command.command,
                Some(&reason),
            );
        }
    };
    request.submodules = shipment.submodules;
    // Scratch holds the patch until the run has finished.
    let _scratch = request_source(&mut request, &shipment.source, &checkout, command)?;
    let launch = launch(
        &held,
        &mut || pending_stop(label),
        &request,
        command.capture,
    );
    release(&mut held, command.command)?;
    finish(launch, command.command).map(Some)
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
    let note = note.map(|note| format!("{note}; ")).unwrap_or_default();
    Some(RunnerError::task_invocation(format!(
        "`{command}` cannot run on this host or a Barge target: {note}{detail}"
    )))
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

/// What a remote run is given: the checkout's source and the submodule policy the
/// machine needs for it.
#[derive(Debug)]
struct Shipment {
    source: GitSource,
    submodules: Option<SubmoduleMode>,
}

/// The checkout's Git source, or the reason the remote machine cannot receive it.
fn shipment(checkout: &Path) -> Result<Shipment, String> {
    let source = remote_build::git_source(checkout).map_err(|error| error.to_string());
    let closure_submodules = workspace_artifact_source::authorized_source(checkout)
        .map(|closure| !closure.submodules.is_empty())
        .map_err(|error| error.to_string());
    let submodules = submodule_problem(checkout);
    verdict(source, closure_submodules, submodules)
}

/// The source the machine can be given. A checkout with no `origin` or HEAD, or
/// with a submodule the machine would not receive as it is here, is unshippable.
/// A clean, checked-out submodule ships, and the machine materialises it.
fn verdict(
    source: Result<Option<GitSource>, String>,
    closure_submodules: Result<bool, String>,
    submodules: Result<Option<String>, String>,
) -> Result<Shipment, String> {
    let source =
        source?.ok_or_else(|| "the checkout has no `origin` or HEAD to reproduce".to_owned())?;
    let has_submodules = closure_submodules?;
    if let Some(problem) = submodules? {
        return Err(problem);
    }
    Ok(Shipment {
        source,
        submodules: has_submodules.then_some(SubmoduleMode::Checkout),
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

/// Fill the request with the checkout's source, working directory, explicit
/// environment and, for a dirty tree, the patch that completes it.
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
    request
        .set_cwd(relative_cwd(checkout, command.cwd)?.as_deref())
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    request.env = remote_env(command)?;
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

/// The remote command's environment: the scope's explicit entries and the
/// command's own, never this host's ambient environment. Oxide's selector never
/// leaves this host.
fn remote_env(command: &PlainCommand<'_>) -> Result<BTreeMap<String, String>, RunnerError> {
    let mut env = BTreeMap::new();
    let scoped = super::spawn_env::entries()
        .into_iter()
        .chain(command.env.iter().cloned());
    for (key, value) in scoped {
        if key == OXIDE_PLATFORM
            || crate::runner::secret_session::is_session_access_key(OsStr::new(&key))
        {
            continue;
        }
        match value {
            EnvOverride::Plain(value) => {
                env.insert(key, value);
            }
            EnvOverride::Remove => {
                env.remove(&key);
            }
            EnvOverride::Secret(_) => {
                return Err(RunnerError::task_invocation(format!(
                    "secret `{key}` cannot be sent to a remote task yet"
                )));
            }
        }
    }
    Ok(env)
}

/// The outcome of asking the machine to run: the stop that prevented the run, or
/// the run itself with any stop observed while it was in flight.
enum Launch {
    Stopped(StopState),
    Ran {
        result: Result<RunResult, String>,
        collected: Collected,
        stop: Option<StopState>,
    },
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
        Launch::Ran {
            result,
            collected,
            stop,
        }
    })
}

/// The caller's exit for a launch: the stop that prevented the run, a run that a
/// stop cancelled and settles as that stop, or the machine's own outcome.
fn finish(launch: Launch, command: &str) -> Result<PlainExit, RunnerError> {
    match launch {
        Launch::Stopped(stop) => Ok(stopped_exit(stop)),
        Launch::Ran {
            result: Err(error), ..
        } => Err(RunnerError::task_invocation(format!(
            "`{command}` has no confirmed outcome on the remote machine: {error}"
        ))),
        Launch::Ran {
            result: Ok(result),
            collected,
            stop,
        } => match (&result.outcome, stop) {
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

    use barge::run::{LogRef, Platform, RunOwner, RunStage};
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
    fn remote_task_scope_selects_only_non_local_commands_off_the_oxide_contract() {
        let cwd = Path::new("/nonexistent-checkout");
        assert_eq!(
            remote_candidate(linux(), "bun run test", cwd),
            Some("linux-x86_64".to_owned())
        );
        assert_eq!(remote_candidate(linux(), "oxide test", cwd), None);
        assert_eq!(
            remote_candidate(linux(), "cd web && oxide check", cwd),
            None
        );
        assert_eq!(
            remote_candidate(linux(), "printf '%s' ${OXIDE_PLATFORM-unset}", cwd),
            None
        );
        assert_eq!(remote_candidate(Some(None), "bun run test", cwd), None);
        assert_eq!(remote_candidate(None, "bun run test", cwd), None);
        assert_eq!(
            remote_candidate(Some(Some("local".to_owned())), "bun run test", cwd),
            None
        );
    }

    #[test]
    fn remote_task_oxide_guard_covers_wrappers_and_the_repository_selectors() {
        let cwd = Path::new("/nonexistent-checkout");
        assert!(uses_oxide_contract("oxide test", cwd));
        assert!(uses_oxide_contract(
            "bun run build && /usr/local/bin/oxide build",
            cwd
        ));
        assert!(uses_oxide_contract("(oxide run -- x)", cwd));
        assert!(uses_oxide_contract("echo $OXIDE_PLATFORM", cwd));
        // The repository's own wrappers: `oxide` only inside a script path.
        assert!(uses_oxide_contract(
            "sh scripts/focused-executable.sh sh scripts/oxide-selector.sh nextest run",
            cwd
        ));
        assert!(uses_oxide_contract(
            "sh scripts/oxide-selector.sh clippy -p effigy-changelog",
            cwd
        ));
        // Conservative by design: any word containing `oxide` stays local.
        assert!(uses_oxide_contract("bun run oxide-lint", cwd));
        assert!(!uses_oxide_contract("bun run test", cwd));
    }

    #[test]
    fn remote_task_oxide_guard_follows_a_named_script_into_the_checkout() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::create_dir_all(dir.path().join("scripts")).expect("scripts");
        std::fs::write(
            dir.path().join("scripts/build.sh"),
            "#!/bin/sh\nexec oxide build\n",
        )
        .expect("script");
        std::fs::write(
            dir.path().join("scripts/plain.sh"),
            "#!/bin/sh\nbun run test\n",
        )
        .expect("plain script");
        assert!(uses_oxide_contract("sh scripts/build.sh", dir.path()));
        assert!(!uses_oxide_contract("sh scripts/plain.sh", dir.path()));
    }

    #[test]
    fn remote_task_oxide_guard_follows_a_script_that_calls_another_script() {
        let dir = tempfile::tempdir().expect("checkout");
        let scripts = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts).expect("scripts");
        std::fs::write(scripts.join("build.sh"), "sh scripts/inner.sh\n").expect("outer");
        std::fs::write(scripts.join("inner.sh"), "exec oxide build\n").expect("inner");
        assert!(uses_oxide_contract("sh scripts/build.sh", dir.path()));

        std::fs::write(scripts.join("inner.sh"), "exec bun run build\n").expect("plain");
        assert!(!uses_oxide_contract("sh scripts/build.sh", dir.path()));
    }

    #[test]
    fn remote_task_oxide_guard_follows_package_scripts_for_package_manager_commands() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"oxide build"}}"#,
        )
        .expect("manifest");
        assert!(uses_oxide_contract("bun run build", dir.path()));
        assert!(uses_oxide_contract("npm run build", dir.path()));

        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"bun build src/index.ts"}}"#,
        )
        .expect("manifest");
        assert!(!uses_oxide_contract("bun run build", dir.path()));
    }

    #[test]
    fn remote_task_oxide_guard_follows_make_targets() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::write(dir.path().join("Makefile"), "ci:\n\toxide check\n").expect("makefile");
        assert!(uses_oxide_contract("make ci", dir.path()));
    }

    #[test]
    fn remote_task_oxide_guard_stays_local_past_its_bounds() {
        let dir = tempfile::tempdir().expect("checkout");
        let scripts = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts).expect("scripts");
        // A chain deeper than the scan depth: the guard cannot follow it, so it
        // keeps the command on this host.
        for index in 1..=5 {
            std::fs::write(
                scripts.join(format!("s{index}.sh")),
                format!("sh scripts/s{}.sh\n", index + 1),
            )
            .expect("chain");
        }
        assert!(uses_oxide_contract("sh scripts/s1.sh", dir.path()));

        // A large script is not read, so it counts as Oxide-capable.
        let big = vec![b'#'; SCRIPT_SCAN_LIMIT as usize + 1];
        std::fs::write(dir.path().join("big.sh"), big).expect("large script");
        assert!(uses_oxide_contract("sh big.sh", dir.path()));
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
            "no submodule policy until a checkout ships"
        );

        let source = GitSource {
            repo: "git@example.com:org/repo.git".to_owned(),
            base: "a".repeat(40),
            tree: "b".repeat(40),
            dirty: false,
        };
        request_env_fixture(&mut request, &source, root, &spec);
        assert_eq!(request.cwd.as_deref(), Some("web/app"));
        assert_eq!(request.env.get("CI").map(String::as_str), Some("1"));
        assert!(!request.env.contains_key("GONE"));
        assert!(request.source.patch.is_none());
    }

    fn request_env_fixture(
        request: &mut RunRequest,
        source: &GitSource,
        root: &Path,
        spec: &PlainCommand<'_>,
    ) {
        request.source = RunSource {
            repo: source.repo.clone(),
            base: source.base.clone(),
            tree: source.tree.clone(),
            bundle: None,
            archive: None,
            patch: None,
        };
        request
            .set_cwd(relative_cwd(root, spec.cwd).expect("cwd").as_deref())
            .expect("set cwd");
        request.env = remote_env(spec).expect("env");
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

    fn source(dirty: bool) -> GitSource {
        GitSource {
            repo: "git@example.com:org/repo.git".to_owned(),
            base: "a".repeat(40),
            tree: "b".repeat(40),
            dirty,
        }
    }

    #[test]
    fn remote_task_unshippable_checkouts_are_named_by_reason() {
        let missing = verdict(Ok(None), Ok(false), Ok(None)).expect_err("no origin");
        assert!(missing.contains("no `origin`"), "{missing}");

        let closure = verdict(
            Err("authorized source refused".to_owned()),
            Ok(false),
            Ok(None),
        )
        .expect_err("closure refusal");
        assert_eq!(closure, "authorized source refused");

        let dirty = verdict(
            Ok(Some(source(false))),
            Ok(true),
            Ok(Some(
                "submodule `vendor/x` has uncommitted changes".to_owned(),
            )),
        )
        .expect_err("dirty submodule");
        assert!(dirty.contains("uncommitted changes"), "{dirty}");

        let plain = verdict(Ok(Some(source(false))), Ok(false), Ok(None)).expect("ships");
        assert_eq!(plain.submodules, None);
        let with_submodule =
            verdict(Ok(Some(source(false))), Ok(true), Ok(None)).expect("ships a submodule");
        assert_eq!(with_submodule.submodules, Some(SubmoduleMode::Checkout));
        assert!(
            verdict(Ok(Some(source(true))), Ok(false), Ok(None)).is_ok(),
            "dirty trees ship as a patch"
        );
    }

    #[test]
    fn remote_task_ships_a_clean_submodule_with_checkout_mode() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = checkout_with_submodule(dir.path());
        let shipment = shipment(&app).expect("a clean submodule ships");
        assert_eq!(shipment.submodules, Some(SubmoduleMode::Checkout));
    }

    #[test]
    fn remote_task_ships_a_plain_checkout_without_submodule_mode() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = plain_checkout(dir.path());
        let shipment = shipment(&app).expect("a plain checkout ships");
        assert_eq!(shipment.submodules, None);
    }

    #[test]
    fn remote_task_refuses_a_dirty_submodule_before_dispatch() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = checkout_with_submodule(dir.path());
        std::fs::write(app.join("vendor/lib/README"), "changed\n").expect("edit submodule");
        let refused = shipment(&app)
            .err()
            .expect("a dirty submodule is unshippable");
        assert!(refused.contains("uncommitted changes"), "{refused}");
    }

    #[test]
    fn remote_task_refuses_an_uninitialized_submodule_before_dispatch() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = checkout_with_submodule(dir.path());
        git_fixture(
            &app,
            &["submodule", "deinit", "-q", "-f", "--", "vendor/lib"],
        );
        let refused = shipment(&app)
            .err()
            .expect("an uninitialized submodule is unshippable");
        assert!(refused.contains("not checked out"), "{refused}");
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
