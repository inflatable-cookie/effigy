//! A plain task command under kernel custody (contract 052 §5.7, K6, K9).
//!
//! The command always gets its own process group behind the spawn barrier,
//! with its class-appropriate custody receipt before it executes. Signals reach this
//! process through the one router and are forwarded to that group only. The
//! run's settle verifies the group closed, so nothing the task started
//! outlives the run. Text and JSON differ only in how captured output is
//! rendered (K11): text relays it as it arrives, JSON keeps a tail.
//!
//! A run named by `--run-id` captures its output, and so logs it for
//! `effigy run logs`, unless both stdout and stderr are terminals; this
//! process relays it as it arrives. Other text runs keep inheriting the
//! operator's descriptors untouched. A `run stop` request reaches the owner
//! through the journal and stops the task's group as a signal would.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::Path;
use std::time::{Duration, Instant};

use effigy_kernel::ctx::{OpenReason, StopCause};
use effigy_kernel::custody::{
    EnvValue, Exit, Lifetime, OwnedProcess, ProcessSpec, SecretValue, Terminal,
};
use effigy_kernel::observe::Observed;
use effigy_kernel::outcome::WorkloadOutcome;
use effigy_kernel::run::{Request, RequestAction};
use effigy_kernel::signal::RoutedSignal;

use super::kernel::{self, CustodyWait};
use super::run::TaskRun;
use crate::runner::error::RunnerError;

/// TERM to KILL for the task's group at settle or on a forwarded signal.
const GRACE: Duration = Duration::from_secs(3);
/// After a forwarded signal, how long the group gets to exit by itself.
const SIGNAL_EXIT_BUDGET: Duration = Duration::from_secs(10);
use super::tail::Tail;
/// Exit, signal and capture polling interval for a waiting owner.
pub(super) const POLL: Duration = Duration::from_millis(20);
/// The journal label of an env-schema `exec()` command: part of the run,
/// never its workload output.
pub(super) const ENV_EXEC_LABEL: &str = "env-schema exec";
/// How often a waiting owner reads its run's pending stop requests.
const REQUEST_POLL: Duration = Duration::from_millis(250);

pub(in crate::runner) struct PlainCommand<'a> {
    pub(in crate::runner) command: &'a str,
    /// The same command rendered for a remote Barge placement (`"${PWD}"` in
    /// place of `{repo}`). Placement sends this form when set; the local
    /// `command` still runs on this host and labels every error.
    pub(in crate::runner) remote_command: Option<&'a str>,
    pub(in crate::runner) cwd: &'a Path,
    /// Overrides on top of this process's environment. Secrets stay out of
    /// argv and are redacted from any capture (K12).
    pub(in crate::runner) env: Vec<(String, EnvOverride)>,
    pub(in crate::runner) capture: bool,
    pub(in crate::runner) timeout_ms: Option<u64>,
}

/// One environment override. `Template` is a plain value that still names
/// `{repo}` or `{project}`: a local spawn uses `local`, the expansion on this
/// host, while a remote placement sends `raw` and expands it on its own machine.
#[derive(Clone)]
pub(in crate::runner) enum EnvOverride {
    Plain(String),
    Template {
        local: String,
        raw: String,
    },
    /// A spawn-environment override carried as a secret: redacted from every
    /// capture and never placed in argv.
    Secret(String),
    Remove,
}

#[derive(Debug)]
pub(in crate::runner) struct PlainExit {
    pub(in crate::runner) workload: WorkloadOutcome,
    /// The task's exit code; `128 + n` when a signal ended it.
    pub(in crate::runner) code: i32,
    /// A stop of this run ended this workload: it never reported a result of
    /// its own. Recorded per workload, never inferred from an exit status.
    pub(in crate::runner) stopped: bool,
    pub(in crate::runner) stdout: Vec<u8>,
    pub(in crate::runner) stderr: Vec<u8>,
}

pub(in crate::runner) fn run_plain(
    run: &mut TaskRun,
    command: PlainCommand<'_>,
) -> Result<PlainExit, RunnerError> {
    run_plain_inner(run, command, None, false, false, true, true)
}

/// A plain command that stays on this host whatever its scope selects. A
/// suite's custody runs its command so: the environment it carries is the
/// run's host scratch, which a remote machine must never receive.
///
/// Suites run side by side, so none of them takes the terminal: Effigy stays
/// its foreground group, receives Ctrl-C itself and stops every suite, and a
/// suite reads no terminal input.
pub(in crate::runner) fn run_plain_on_host(
    run: &mut TaskRun,
    command: PlainCommand<'_>,
) -> Result<PlainExit, RunnerError> {
    run_plain_inner(run, command, None, false, false, false, false)
}

/// A plain command that is Effigy's own child process (a builtin or a script
/// host). It receives this session's vault access through the one-shot
/// descriptor handoff, so a nested Effigy step resolves without a prompt and
/// without the passphrase in its environment (effigy#338).
pub(in crate::runner) fn run_effigy_child(
    run: &mut TaskRun,
    command: PlainCommand<'_>,
    argv: Vec<OsString>,
    launch: &super::spawn_env::LaunchInputs,
    stream: bool,
) -> Result<PlainExit, RunnerError> {
    let _scope = super::spawn_env::SpawnScope::inherit(launch);
    run_plain_inner(run, command, Some(argv), true, stream, false, true)
}

fn run_plain_inner(
    run: &mut TaskRun,
    command: PlainCommand<'_>,
    argv: Option<Vec<OsString>>,
    effigy_child: bool,
    stream: bool,
    may_place: bool,
    lease_terminal: bool,
) -> Result<PlainExit, RunnerError> {
    let _waiting = CustodyWait::enter();
    // A command under a non-local platform may run on a Barge target instead.
    // Effigy's own child processes and host-bound suites stay on this host.
    if may_place && !effigy_child {
        if let Some(exit) = super::remote_task::try_run(&run.target().label, &command)? {
            return Ok(exit);
        }
    }
    // A step of a sequence keeps a record of what it relays, so a failure has
    // the output the operator watched (effigy#937). A host command whose
    // output is not a terminal passes through the runner for that record, with
    // the same bytes relayed live in the same order. An interactive terminal
    // keeps inheritance: a child still sees the operator's own descriptors, so
    // nothing an operator watches changes to make a record.
    let interactive = std::io::stdout().is_terminal() && std::io::stderr().is_terminal();
    // Only output the caller is not already capturing has to pass through for
    // a record: a captured stream is the caller's own record already.
    let recorded =
        !interactive && !command.capture && crate::runner::scratch::record_relay_active();
    let relay = stream || recorded || (!command.capture && run.keyed() && !interactive);
    let capture = command.capture;
    let terminal = Terminal::Inherit {
        capture: capture || relay,
        lease: lease_terminal,
    };
    let mut process = match Running::start(run, command, argv, effigy_child, terminal)? {
        Started::Running(process) => process,
        Started::Stopped(exit) => return Ok(exit),
    };
    let mut stdout = Tail::default();
    let mut stderr = Tail::default();
    let mut sink = |out: Vec<u8>, err: Vec<u8>| {
        if relay {
            // Observability only: a closed reader never changes the run (K10).
            let _ = effigy_core::output_cap::write(effigy_core::output_cap::Stream::Stdout, &out);
            let _ = effigy_core::output_cap::write(effigy_core::output_cap::Stream::Stderr, &err);
        }
        if capture {
            stdout.push(&out);
            stderr.push(&err);
        } else if relay {
            // The step's own record keeps a bounded tail of what it relayed,
            // so a failure can still show the output the operator watched
            // (effigy#937). A captured stream is already the caller's.
            crate::runner::scratch::record_relayed(&out, &err);
        }
    };
    let exit = loop {
        let routed = kernel::poll_router();
        // Only one owner polling the router receives a signal. A signal
        // another owner consumed still reaches this command, as it does for a
        // pool's members, so a run of several suites stops every one of them.
        if routed.is_empty() {
            if let Some(signal) = kernel::interrupted_by() {
                process.interrupt(signal);
            }
        }
        match process.poll(run, &routed, super::run::stop_requested())? {
            Waiting::Done(exit) => break exit,
            Waiting::Pending => {}
        }
        if !process.drain(&mut sink) {
            std::thread::sleep(POLL);
        }
    };
    let finished = process.finish(run, exit, &mut sink)?;
    Ok(PlainExit {
        stdout: stdout.bytes,
        stderr: stderr.bytes,
        ..finished
    })
}

/// A command under custody that its owner has not finished waiting for. One
/// owner may hold several and poll them in turn, so nothing here blocks.
pub(super) struct Running {
    process: OwnedProcess,
    label: String,
    signalled: Option<(i32, Instant)>,
    timed_out: bool,
    requested: bool,
    /// A `run stop` addressed to this run outside any parent scope: TERM to
    /// the group, then the run records `cancelled` by request, exactly as the
    /// parent-scope path does.
    own_request: Option<(Request, Instant)>,
    requests_read: Instant,
    /// When the owner asked this command to stop because a sibling failed.
    abandoned: Option<Instant>,
}

pub(super) enum Started {
    Running(Box<Running>),
    /// A stop was already pending, so nothing ran.
    Stopped(PlainExit),
}

pub(super) enum Waiting {
    Pending,
    /// The wait is over; `None` means settlement still has to stop the group.
    Done(Option<Exit>),
}

impl Running {
    pub(super) fn start(
        run: &mut TaskRun,
        command: PlainCommand<'_>,
        argv: Option<Vec<OsString>>,
        effigy_child: bool,
        terminal: Terminal,
    ) -> Result<Started, RunnerError> {
        let stopped = |(code, workload)| {
            Started::Stopped(PlainExit {
                code,
                workload,
                stopped: true,
                stdout: Vec::new(),
                stderr: Vec::new(),
            })
        };
        if let Some(pending) = super::pending_stop(&run.target().label) {
            return Ok(stopped(pending));
        }
        let mut overrides = command.env;
        if argv.is_none() && !shell_executable_is_set(&overrides) {
            if let Ok(mut resolved) =
                effigy_core::effigy_invocation::resolve_effigy_invocation_argv()
            {
                if let Some(executable) = resolved.drain(..).next() {
                    overrides.push((
                        "EFFIGY_EXECUTABLE".to_owned(),
                        EnvOverride::Plain(executable),
                    ));
                }
            }
        }
        let mut env = environment(command.cwd, overrides)?;
        effigy_core::run_deadline::note_phase(effigy_core::run_deadline::Phase::Workload);
        let grant = if effigy_child {
            crate::runner::secret_session::take_child_grant()
        } else {
            None
        };
        if let Some(grant) = &grant {
            let (key, value) = grant.env_entry();
            env.insert(OsString::from(key), EnvValue::Plain(OsString::from(value)));
        }
        let spec = ProcessSpec {
            argv: argv.unwrap_or_else(|| {
                vec![
                    OsString::from("/bin/sh"),
                    OsString::from("-c"),
                    OsString::from(command.command),
                ]
            }),
            cwd: command.cwd.to_path_buf(),
            env,
            grace: GRACE,
            lifetime: match (
                command.timeout_ms.map(Duration::from_millis),
                super::spawn_env::remaining(),
            ) {
                (Some(local), Some(parent)) => Lifetime::Finite(local.min(parent)),
                (Some(limit), None) | (None, Some(limit)) => Lifetime::Finite(limit),
                (None, None) => Lifetime::Open(OpenReason::Shell),
            },
            terminal,
            label: run.target().label.clone(),
        };
        let spawned = run.spawn_with_handoff(spec, false, grant.map(|grant| grant.into_reader()));
        let process = match spawned {
            Ok(process) => process,
            // An admission refusal keeps its own error shape: the workload was
            // stopped before `go` because its report was not acknowledged (or the
            // run deadline expired while it waited), and the caller must see
            // `effigy.admission.v1`. It is never reclassified as a workload
            // timeout just because the same deadline also spent the budget.
            Err(refusal @ RunnerError::AdmissionRefused { .. }) => return Err(refusal),
            Err(error) => {
                // Cancellation can win after the spawn barrier releases workload,
                // before spawn returns. Settlement still owns that recorded effect.
                if let Some(pending) = super::pending_stop(&run.target().label) {
                    return Ok(stopped(pending));
                }
                return Err(RunnerError::TaskCommandLaunch {
                    command: command.command.to_owned(),
                    error: std::io::Error::other(format!("{error:?}")),
                });
            }
        };
        Ok(Started::Running(Box::new(Running {
            process,
            label: run.target().label.clone(),
            signalled: None,
            timed_out: false,
            requested: false,
            own_request: None,
            requests_read: Instant::now(),
            abandoned: None,
        })))
    }

    /// Hands any new output to `sink`, reporting whether there was some.
    pub(super) fn drain(&self, sink: &mut impl FnMut(Vec<u8>, Vec<u8>)) -> bool {
        let (out, err) = self.process.take_stream_output();
        let moved = !out.is_empty() || !err.is_empty();
        sink(out, err);
        moved
    }

    /// Forwards `signal` unless this command already received one.
    pub(super) fn interrupt(&mut self, signal: i32) {
        if self.signalled.is_none() {
            let _ = self.process.forward(signal);
            self.signalled = Some((signal, Instant::now()));
        }
    }

    /// Asks the command to stop because the owner no longer wants its result.
    /// A command that already exited keeps the result it reported.
    pub(super) fn abandon(&mut self) {
        if self.abandoned.is_none() && !matches!(self.process.poll(), Observed::Verified(..)) {
            let _ = self.process.forward(libc::SIGTERM);
            self.abandoned = Some(Instant::now());
        }
    }

    /// One non-blocking look at the command, forwarding what the router
    /// received since the owner's last poll. `parent_stop` is a `run stop`
    /// on an enclosing run, which the owner reads once for all its commands.
    pub(super) fn poll(
        &mut self,
        run: &mut TaskRun,
        routed: &[RoutedSignal],
        parent_stop: bool,
    ) -> Result<Waiting, RunnerError> {
        if let Err(error) = run.verify_admission() {
            if let Ok(cleanup) = kernel::cleanup() {
                self.process.stop(&cleanup);
            }
            return Err(error);
        }
        if self.process.expired() {
            self.timed_out = true;
            return Ok(Waiting::Done(None));
        }
        if parent_stop {
            self.requested = true;
            return Ok(Waiting::Done(None));
        }
        for routed in routed {
            let _ = self.process.forward(routed.forward);
            if self.signalled.is_none() {
                self.signalled = Some((routed.received, Instant::now()));
            }
        }
        if self.own_request.is_none() && self.requests_read.elapsed() >= REQUEST_POLL {
            self.requests_read = Instant::now();
            if let Some(request) = stop_request(run) {
                let _ = self.process.forward(libc::SIGTERM);
                self.own_request = Some((request, Instant::now()));
            }
        }
        Ok(match self.process.poll() {
            Observed::Verified(exit, _) => Waiting::Done(Some(exit)),
            _ if self
                .signalled
                .map(|(_, at)| at)
                .or(self.own_request.as_ref().map(|(_, at)| *at))
                .or(self.abandoned)
                .is_some_and(|at| at.elapsed() >= SIGNAL_EXIT_BUDGET) =>
            {
                // Settle escalates TERM to KILL and verifies the group.
                Waiting::Done(None)
            }
            _ => Waiting::Pending,
        })
    }

    /// The recorded result of a finished wait, after one last drain. The
    /// captured streams are the sink's, so the exit carries none.
    pub(super) fn finish(
        self,
        run: &mut TaskRun,
        exit: Option<Exit>,
        sink: &mut impl FnMut(Vec<u8>, Vec<u8>),
    ) -> Result<PlainExit, RunnerError> {
        self.drain(sink);
        let code = exit.map(|exit| exit.code);
        if let Some(exit) = exit {
            // Natural completion is recorded only from the verified exit (R5).
            let _ = run.complete(&self.process, exit);
        }
        let signalled = self.signalled.map(|(signal, _)| signal);
        let workload = if self.timed_out {
            WorkloadOutcome::TimedOut {
                phase: self.label.clone(),
            }
        } else if self.requested || self.abandoned.is_some() {
            // Whatever a stopped command exits with, even 0, is not a result.
            WorkloadOutcome::Cancelled {
                cause: StopCause::Requested,
                signal: None,
            }
        } else if let Some((request, _)) = self.own_request.as_ref().filter(|_| signalled.is_none())
        {
            let _ = run.run_mut()?.resolve_request(request);
            WorkloadOutcome::Cancelled {
                cause: StopCause::Requested,
                signal: None,
            }
        } else {
            workload(code, signalled)
        };
        let code = match (&workload, code) {
            (
                WorkloadOutcome::Cancelled {
                    signal: Some(signal),
                    ..
                },
                _,
            ) => 128 + signal,
            (WorkloadOutcome::TimedOut { .. }, _) => 124,
            // Cancelled by request: the group's own exit (often 143) is not the
            // run's result.
            (
                WorkloadOutcome::Cancelled {
                    cause: StopCause::Requested,
                    signal: None,
                },
                _,
            ) => 1,
            (_, Some(code)) => code,
            (_, None) => 1,
        };
        effigy_core::run_deadline::note_phase(effigy_core::run_deadline::Phase::Workload);
        Ok(PlainExit {
            workload,
            code,
            stopped: self.requested
                || self.abandoned.is_some()
                || self.own_request.is_some()
                || signalled.is_some(),
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
}

/// Runs env-schema `exec()` values as effects of the task's own run: each
/// command is journalled before it starts (K3), bounded by its timeout and
/// its capture limits (K8), and its group is stopped by the run's settle.
pub(in crate::runner) struct RunExec<'r> {
    run: std::cell::RefCell<&'r mut TaskRun>,
}

impl<'r> RunExec<'r> {
    pub(in crate::runner) fn new(run: &'r mut TaskRun) -> Self {
        Self {
            run: std::cell::RefCell::new(run),
        }
    }
}

impl effigy_env::ExecRunner for RunExec<'_> {
    fn run(
        &self,
        command: &str,
        timeout: Duration,
        cwd: &Path,
    ) -> Result<String, effigy_env::EnvSchemaError> {
        let spawn_error = |error: String| effigy_env::EnvSchemaError::ExecSpawn {
            command: command.to_owned(),
            error: std::io::Error::other(error),
        };
        let mut run = self.run.borrow_mut();
        let spec = ProcessSpec {
            argv: vec![
                OsString::from("/bin/sh"),
                OsString::from("-c"),
                OsString::from(command),
            ],
            cwd: cwd.to_path_buf(),
            env: environment(cwd, Vec::new()).map_err(|error| spawn_error(error.to_string()))?,
            grace: Duration::from_secs(1),
            lifetime: Lifetime::Finite(timeout),
            terminal: Terminal::None,
            label: ENV_EXEC_LABEL.to_owned(),
        };
        let _waiting = CustodyWait::enter();
        let mut process = run
            .spawn(spec, true)
            .map_err(|error| spawn_error(format!("{error:?}")))?;
        let mut stdout = Vec::new();
        let mut stderr = Tail::default();
        let exit = loop {
            if let Err(error) = run.verify_admission() {
                if let Ok(cleanup) = kernel::cleanup() {
                    process.stop(&cleanup);
                }
                return Err(spawn_error(error.to_string()));
            }
            if !kernel::poll_router().is_empty() || process.expired() {
                break None;
            }
            let (out, err) = process.take_stream_output();
            stdout.extend_from_slice(&out);
            stderr.push(&err);
            if stdout.len() > effigy_env::STDOUT_MAX_BYTES {
                break None;
            }
            if let Observed::Verified(exit, _) = process.poll() {
                break Some(exit);
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let (out, err) = process.take_stream_output();
        stdout.extend_from_slice(&out);
        stderr.push(&err);
        let Some(exit) = exit else {
            if let Ok(cleanup) = kernel::cleanup() {
                process.stop(&cleanup);
            }
            if stdout.len() > effigy_env::STDOUT_MAX_BYTES {
                return Err(effigy_env::EnvSchemaError::ExecFailed {
                    command: command.to_owned(),
                    code: None,
                    stderr: format!("stdout exceeded {} bytes", effigy_env::STDOUT_MAX_BYTES),
                });
            }
            return Err(effigy_env::EnvSchemaError::ExecTimeout {
                command: command.to_owned(),
                timeout,
            });
        };
        let _ = run.complete(&process, exit);
        if exit.code != 0 {
            let tail = &stderr.bytes[stderr
                .bytes
                .len()
                .saturating_sub(effigy_env::STDERR_TAIL_BYTES)..];
            return Err(effigy_env::EnvSchemaError::ExecFailed {
                command: command.to_owned(),
                code: Some(exit.code),
                stderr: String::from_utf8_lossy(tail).trim().to_owned(),
            });
        }
        Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
    }
}

/// Exit 0 succeeds. A forwarded signal, or a group ended by INT, TERM or
/// HUP, is a cancellation with that signal; anything else is a failure.
pub(in crate::runner) fn workload(code: Option<i32>, forwarded: Option<i32>) -> WorkloadOutcome {
    if let Some(signal) = forwarded {
        return WorkloadOutcome::Cancelled {
            cause: StopCause::Signal(signal),
            signal: Some(signal),
        };
    }
    match code {
        Some(0) => WorkloadOutcome::Succeeded,
        Some(code) if [libc::SIGHUP, libc::SIGINT, libc::SIGTERM].contains(&(code - 128)) => {
            WorkloadOutcome::Cancelled {
                cause: StopCause::Signal(code - 128),
                signal: Some(code - 128),
            }
        }
        Some(code) => WorkloadOutcome::Failed { code },
        None => WorkloadOutcome::Interrupted,
    }
}

/// A pending `run stop` for this run, read from the journal.
fn stop_request(run: &mut TaskRun) -> Option<Request> {
    run.run_mut()
        .ok()?
        .requests()
        .ok()?
        .into_iter()
        .find(|request| matches!(request.action, RequestAction::Stop))
}

/// The spawn environment a run gives a workload in `cwd`, before its own
/// overrides: this process's environment without custody nonces.
pub(in crate::runner) fn spawn_environment(
    cwd: &Path,
) -> Result<BTreeMap<OsString, EnvValue>, RunnerError> {
    environment(cwd, Vec::new())
}

fn shell_executable_is_set(overrides: &[(String, EnvOverride)]) -> bool {
    overrides.iter().any(|(key, _)| key == "EFFIGY_EXECUTABLE")
        || super::spawn_env::entries()
            .iter()
            .any(|(key, _)| key == "EFFIGY_EXECUTABLE")
        || std::env::var_os("EFFIGY_EXECUTABLE")
            .is_some_and(|value| !value.to_string_lossy().trim().is_empty())
}

pub(in crate::runner) fn environment(
    cwd: &Path,
    overrides: Vec<(String, EnvOverride)>,
) -> Result<BTreeMap<OsString, EnvValue>, RunnerError> {
    // A workload's ambient environment never carries session vault access:
    // the passphrase, its local-dev marker and the caller's source stay with
    // Effigy's own processes (effigy#338, K12).
    let mut env: BTreeMap<OsString, EnvValue> =
        crate::runner::secret_session::workload_ambient_environment()
            // Each custody spawn carries its own run's nonce.
            .filter(|(key, _)| key != "EFFIGY_CUSTODY_NONCE" && key != "EFFIGY_PROBE_NONCE")
            .map(|(key, value)| (key, EnvValue::Plain(value)))
            .collect();
    if let Some(platform) = super::spawn_env::explicit_platform_arg() {
        env.insert(
            OsString::from(effigy_cli::PLATFORM_ENV),
            EnvValue::Plain(platform.into()),
        );
    }
    // A child of an admitted run never queues for admission again.
    if let Some(marker) = super::admission::child_marker() {
        env.insert(
            OsString::from(super::admission::ADMITTED_ENV),
            EnvValue::Plain(OsString::from(marker)),
        );
    }
    let local_bin = cwd.join("node_modules/.bin");
    // A program fallback's shim is first: it shadows the program this run named,
    // and a task that sets `PATH` explicitly still replaces both prefixes.
    let mut prefixes: Vec<std::path::PathBuf> = Vec::new();
    if let Some(shims) = crate::runner::program_fallback::path_dir() {
        prefixes.push(shims);
    }
    if local_bin.is_dir() {
        prefixes.push(local_bin);
    }
    if !prefixes.is_empty() {
        let inherited = match env.get(std::ffi::OsStr::new("PATH")) {
            Some(EnvValue::Plain(path)) if !path.is_empty() => Some(path.clone()),
            _ => None,
        };
        let mut path = OsString::new();
        for (index, prefix) in prefixes.iter().enumerate() {
            if index > 0 {
                path.push(":");
            }
            path.push(prefix.as_os_str());
        }
        if let Some(inherited) = inherited {
            path.push(":");
            path.push(inherited);
        }
        env.insert(OsString::from("PATH"), EnvValue::Plain(path));
    }
    // The run's own scratch directory is the only temp directory a host
    // process sees: set only when this run owns it (neither an explicit nor a
    // non-default `TMPDIR` was inherited). Task env and env-schema values are
    // applied after, so an explicit override still wins.
    for (key, value) in crate::runner::scratch::temp_env() {
        env.insert(OsString::from(key), EnvValue::Plain(value.into_os_string()));
    }
    for (key, value) in super::spawn_env::entries().into_iter().chain(overrides) {
        if matches!(value, EnvOverride::Remove) {
            env.remove(std::ffi::OsStr::new(&key));
            continue;
        }
        let value = match value {
            EnvOverride::Remove => unreachable!(),
            EnvOverride::Plain(value) | EnvOverride::Template { local: value, .. } => {
                EnvValue::Plain(OsString::from(value))
            }
            EnvOverride::Secret(value) if value.is_empty() => EnvValue::Plain(OsString::new()),
            EnvOverride::Secret(value) => {
                EnvValue::Secret(SecretValue::new(value.into_bytes()).map_err(|error| {
                    RunnerError::task_invocation(format!("secret `{key}` is not passable: {error}"))
                })?)
            }
        };
        env.insert(OsString::from(key), value);
    }
    // The absolute run deadline never travels verbatim: a child starts its own
    // monotonic clock, so it receives only the parent's remaining workload
    // budget. Inheriting the parent's configured span would restart the clock
    // and extend the ceiling (effigy#992). This is applied last, so neither an
    // inherited value nor a task's own environment can extend it.
    if let Some(ms) = effigy_core::run_deadline::child_env_ms() {
        env.insert(
            OsString::from(effigy_core::run_deadline::RUN_DEADLINE_ENV),
            EnvValue::Plain(OsString::from(ms.to_string())),
        );
    }
    // A declared override cannot hand session access back to a workload
    // either: the route is Effigy's own descriptor, not a name.
    env.retain(|key, _| !crate::runner::secret_session::is_session_access_key(key));
    // When Effigy executes locally (whether `platform = "local"` or Barge
    // placement chose this host), clear any inherited `OXIDE_PLATFORM` so
    // host `oxide` uses the local pool without double-placement.
    if super::spawn_env::platform_override().is_some() {
        env.remove(std::ffi::OsStr::new("OXIDE_PLATFORM"));
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workload_maps_exit_codes_and_signals() {
        assert_eq!(workload(Some(0), None), WorkloadOutcome::Succeeded);
        assert_eq!(workload(Some(2), None), WorkloadOutcome::Failed { code: 2 });
        assert_eq!(
            workload(Some(130), None),
            WorkloadOutcome::Cancelled {
                cause: StopCause::Signal(libc::SIGINT),
                signal: Some(libc::SIGINT)
            }
        );
        assert_eq!(
            workload(Some(0), Some(libc::SIGTERM)),
            WorkloadOutcome::Cancelled {
                cause: StopCause::Signal(libc::SIGTERM),
                signal: Some(libc::SIGTERM)
            }
        );
        assert_eq!(workload(None, None), WorkloadOutcome::Interrupted);
    }
}
