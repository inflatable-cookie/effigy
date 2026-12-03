//! Remote placement for a host command whose scope selects a platform
//! (effigy#1213, Barge v2).
//!
//! A command with a non-local platform in its scope is a placement candidate.
//! Barge decides where it runs. A remote placement sends the checkout to that
//! machine and returns its exit status and output. Every local placement, and
//! an account without run targets, returns `None` and the caller runs the
//! command here, as it always has.
//!
//! Commands that invoke Oxide, or read the `OXIDE_PLATFORM` contract, never
//! leave this host yet. They keep that contract until Oxide's in-slot binary is
//! deployed on the remote targets; Task 2 retires this guard.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use barge::run::{
    Capabilities, Fallback, MachineLease, PlatformConstraint, PlatformRequirement, Resolution,
    RunOutcome, RunRequest, RunResult, RunSource, RunVersion,
};
use barge::Barge;
use barge_machine::{RunEvent, RunOutputStream};
use effigy_kernel::ctx::StopCause;
use effigy_kernel::outcome::WorkloadOutcome;
use effigy_manifest::ManifestTaskPlatform;

use super::process::{workload, EnvOverride, PlainCommand, PlainExit};
use crate::runner::container_command::barge_remote_build::{
    self as remote_build, BargeTransport, GitSource, LeaseGuard,
};
use crate::runner::container_command::{barge_leases, barge_lifecycle};
use crate::runner::error::RunnerError;

/// The budget a remote run gets when neither the command nor its scope bounds it.
const DEFAULT_BUDGET: Duration = Duration::from_secs(3600);
/// The exit status of a remote run that outlived its budget, as `timeout(1)` reports it.
const TIMED_OUT_CODE: i32 = 124;
/// The one scope variable Oxide reads; it never reaches a remote command.
const OXIDE_PLATFORM: &str = "OXIDE_PLATFORM";

/// Run `command` on the Barge target its scope selects. `None` means the
/// caller runs it on this host.
pub(super) fn try_run(command: &PlainCommand<'_>) -> Result<Option<PlainExit>, RunnerError> {
    let Some(platform) = remote_candidate(super::spawn_env::platform_override(), command.command)
    else {
        return Ok(None);
    };
    let Some(barge) = barge_lifecycle::open_wired_barge()? else {
        return Ok(None);
    };
    place_when_targeted(&barge, &platform, command)
}

/// Placement is asked only when the account declares run targets. Without
/// them the command runs here, exactly as it did before remote placement.
fn place_when_targeted(
    barge: &Barge,
    platform: &str,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    let targets = barge.run_targets().map_err(|error| {
        RunnerError::task_invocation(format!("cannot read Barge run targets: {error}"))
    })?;
    if targets.is_none() {
        return Ok(None);
    }
    place_and_run(barge, platform, command)
}

/// The platform a command's scope names, when that command may leave the host.
fn remote_candidate(scope: Option<Option<String>>, command: &str) -> Option<String> {
    let platform = scope.flatten()?;
    if ManifestTaskPlatform::parse(&platform).ok()?.is_local() || uses_oxide_contract(command) {
        return None;
    }
    Some(platform)
}

/// Whether a shell command invokes `oxide` or reads `OXIDE_PLATFORM`. Both
/// stay on this host until Task 2 retires the contract.
fn uses_oxide_contract(command: &str) -> bool {
    command.contains(OXIDE_PLATFORM)
        || command
            .split(|character: char| {
                character.is_whitespace() || ";&|()<>\"'`$/".contains(character)
            })
            .any(|word| word == "oxide")
}

fn place_and_run(
    barge: &Barge,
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
        // The local placement's reservation, if any, is released as it drops.
        Resolution::LocalNative { .. } | Resolution::LocalDisplay { .. } => Ok(None),
        Resolution::Remote { lease, .. } => run_on_lease(barge, lease, request, command).map(Some),
        // A container placement is a build's workspace, not a place for this
        // task. Return its lease, and the command runs here as it always has.
        Resolution::LocalContainer { lease, .. } => {
            let id = lease.id().to_owned();
            drop(lease);
            barge.container_return(&id).map_err(|error| {
                RunnerError::task_invocation(format!(
                    "cannot return container lease `{id}` after a task placement: {error}"
                ))
            })?;
            Ok(None)
        }
        Resolution::Denied { why, .. } => Err(RunnerError::task_invocation(format!(
            "Barge cannot place `{}` on platform `{platform}`: {why}",
            command.command
        ))),
        _ => Err(RunnerError::task_invocation(
            "Barge returned an unsupported task placement",
        )),
    }
}

/// The request placement judges: platform, needs, budget and the command. The
/// source, working directory, environment and patch are added only once a
/// remote machine is chosen, so a local placement never reads the Git state.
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

/// Finish a chosen remote placement: describe the checkout to the machine,
/// run the command, return the lease, and report the outcome.
fn run_on_lease(
    barge: &Barge,
    lease: MachineLease,
    mut request: RunRequest,
    command: &PlainCommand<'_>,
) -> Result<PlainExit, RunnerError> {
    let transport = BargeTransport { barge };
    // The guard returns the lease on every path out, including the failures
    // below that happen before the machine is asked to run anything.
    let mut held = LeaseGuard::hold(&transport, lease);
    let checkout = effigy_core::worktree_scope::checkout_root(command.cwd);
    let Some(source) = remote_build::git_source(&checkout)? else {
        return Err(RunnerError::task_invocation(format!(
            "`{}` needs a remote target, but the checkout has no `origin` or HEAD to reproduce",
            command.command
        )));
    };
    // The chosen machine receives the checkout. Scratch holds the patch until
    // the run has finished.
    let _scratch = request_source(&mut request, &source, &checkout, command)?;
    let mut collected = Collected::new(command.capture);
    let cancel = AtomicBool::new(false);
    let run = held.run(&request, &cancel, &mut |event| collected.event(event));
    if let Err(error) = held.release() {
        return Err(RunnerError::task_invocation(format!(
            "the Barge machine lease was not returned after `{}`: {error}",
            command.command
        )));
    }
    let result = run.map_err(|error| {
        RunnerError::task_invocation(format!(
            "`{}` has no confirmed outcome on the remote machine: {error}",
            command.command
        ))
    })?;
    collected.settle(&result)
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
/// command's own, never this host's ambient environment. Barge's place
/// variables are its own, and Oxide's selector never leaves this host.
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
            // Output the caller does not keep goes straight to the operator.
            // A closed terminal never changes the run's outcome.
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

    #[test]
    fn remote_task_scope_selects_only_non_local_commands_off_the_oxide_contract() {
        let linux = Some(Some("linux-x86_64".to_owned()));
        assert_eq!(
            remote_candidate(linux.clone(), "bun run test"),
            Some("linux-x86_64".to_owned())
        );
        assert_eq!(remote_candidate(linux.clone(), "oxide test"), None);
        assert_eq!(
            remote_candidate(linux.clone(), "cd web && oxide check"),
            None
        );
        assert_eq!(
            remote_candidate(linux.clone(), "printf '%s' ${OXIDE_PLATFORM-unset}"),
            None
        );
        assert_eq!(remote_candidate(Some(None), "bun run test"), None);
        assert_eq!(remote_candidate(None, "bun run test"), None);
        assert_eq!(
            remote_candidate(Some(Some("local".to_owned())), "bun run test"),
            None
        );
    }

    #[test]
    fn remote_task_oxide_contract_detection_matches_the_executable_only() {
        assert!(uses_oxide_contract("oxide test"));
        assert!(uses_oxide_contract(
            "bun run build && /usr/local/bin/oxide build"
        ));
        assert!(uses_oxide_contract("(oxide run -- x)"));
        assert!(uses_oxide_contract("echo $OXIDE_PLATFORM"));
        assert!(!uses_oxide_contract("echo oxidefront"));
        assert!(!uses_oxide_contract("bun run oxide-lint"));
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
        let owner = barge::run::RunOwner::Checkout(root.to_path_buf());
        let mut request = placement_request("linux-x86_64+display", &spec, owner).expect("request");
        assert_eq!(request.version, RunVersion::V2);
        assert_eq!(
            request.command,
            vec!["sh", "-c", "bun run test"],
            "the rendered command runs through sh"
        );
        assert!(request.needs.display);
        assert_eq!(request.fallback, Fallback::LocalAllowed);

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
    fn remote_task_exit_status_propagates_from_the_machine() {
        let machine = "bazzite";
        let exited = exit_of(&RunOutcome::Exited { code: 0 }, machine).expect("exit");
        assert_eq!(
            (exited.0, exited.1.clone(), exited.2),
            (0, WorkloadOutcome::Succeeded, false)
        );

        let failed = exit_of(&RunOutcome::Exited { code: 3 }, machine).expect("failure");
        assert_eq!(failed.0, 3);
        assert_eq!(failed.1, WorkloadOutcome::Failed { code: 3 });

        let signalled = exit_of(&RunOutcome::Signalled { signal: 9 }, machine).expect("signal");
        assert_eq!(signalled.0, 137);

        let timed_out = exit_of(&RunOutcome::BudgetExpired, machine).expect("budget");
        assert_eq!(timed_out.0, TIMED_OUT_CODE);
        assert!(matches!(timed_out.1, WorkloadOutcome::TimedOut { .. }));

        let stopped = exit_of(&RunOutcome::Cancelled, machine).expect("cancelled");
        assert!(stopped.2, "a stop the run recorded is a stopped workload");

        assert!(exit_of(
            &RunOutcome::Infrastructure {
                stage: barge::run::RunStage::Syncing,
                reason: "no route".to_owned(),
            },
            machine,
        )
        .is_err());
    }
}
