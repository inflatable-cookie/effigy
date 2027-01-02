//! The client of a managed run: it starts the run's detached supervisor
//! and is one of its front ends (§5.8 steps 1, 2 and 6).
//!
//! The text front end follows the run's own output and every workload's
//! (`[name] line`) and waits for the run to close; the detached front end returns once the run is active; the TUI
//! renders every workload. Each is the run's owning client until it
//! detaches: its death, by terminal close, SIGHUP or an agent's SIGKILL,
//! stops and settles the run. INT, TERM and HUP to a client send the stop
//! itself and wait for the settle; a second interrupt within two seconds
//! escalates to KILL.

use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use effigy_kernel::ctx::{Deadline, OpenReason};
use effigy_kernel::custody::Stream;
use effigy_kernel::id::RunId;
use effigy_kernel::observe::Observed;
use effigy_kernel::run::RunError;
use effigy_kernel::supervise::{
    start_engine_at, ClientMode, EngineLaunch, Event, SupervisorClient, OUTPUT_SEQUENCE,
};

use super::control::{self, Addressed};
use super::host_tabs::{HostFollower, HostProcessTab};
use super::output::{Cursor, Output, READ_MAX};
use super::wire::{self, EngineEvent, Front, Payload};
use crate::runner::error::RunnerError;
use crate::runner::task_engine::{self, read_run_log};
use effigy_core::managed_waits::EntryState;

/// How long a client waits for one supervisor event before its next turn.
const TURN: Duration = Duration::from_millis(50);

/// What the client knows when it starts a run's supervisor.
pub(in crate::runner) struct ClientStart<'a> {
    pub(in crate::runner) addressed: Addressed<'a>,
    pub(in crate::runner) invocation: &'a effigy_cli::TaskInvocation,
    pub(in crate::runner) cwd: PathBuf,
    pub(in crate::runner) front: Front,
    pub(in crate::runner) terminal: Option<(u16, u16)>,
    /// Values the client resolved for this checkout's scope (an inherited
    /// alias, say), handed to the supervisor so its workloads inherit the
    /// resolved value and the supervisor repeats no proof it cannot make
    /// (effigy#431 review).
    pub(in crate::runner) resolved_env: &'a [(String, String)],
}

/// A started run: its owning client, until it detaches or the run closes.
pub(in crate::runner) struct Started {
    pub(in crate::runner) client: SupervisorClient,
    pub(in crate::runner) run: RunId,
    /// The journal this run writes, bound once: a follower reads this root and
    /// never re-resolves the run by cwd (effigy#339).
    pub(in crate::runner) root: effigy_kernel::root::StateRoot,
}

/// Spawns the run's detached supervisor and waits for its admission. A
/// refusal (the run is already live, its predecessor would not settle, a
/// setup error) is reported here; nothing was started.
pub(in crate::runner) fn start(request: &ClientStart<'_>) -> Result<Started, RunnerError> {
    start_with(request)
}

fn start_with(request: &ClientStart<'_>) -> Result<Started, RunnerError> {
    let home = task_engine::state_home_path().ok_or_else(|| {
        RunnerError::task_invocation(
            "HOME is unset or relative; Effigy keeps run state under $HOME/.effigy/state",
        )
    })?;
    let payload = Payload {
        task: request.invocation.name.clone(),
        args: request.invocation.args.clone(),
        options: request.invocation.options.clone(),
        front: request.front,
        state_home: home.clone(),
        terminal: request.terminal,
        interactive: std::io::stdin().is_terminal() && std::io::stdout().is_terminal(),
    };
    // The supervisor is Effigy's own process, and it is never a workload's
    // environment: it starts without session access, then reads the one-shot
    // grant its spawn hands it on a descriptor (effigy#338, K12).
    let mut env: Vec<(OsString, OsString)> =
        crate::runner::secret_session::workload_ambient_environment()
            .filter(|(key, _)| key != "EFFIGY_CUSTODY_NONCE" && key != "EFFIGY_PROBE_NONCE")
            .collect();
    let grant = crate::runner::secret_session::take_child_grant();
    if let Some(grant) = &grant {
        let (key, value) = grant.env_entry();
        env.push((OsString::from(key), OsString::from(value)));
    }
    env.extend(
        request
            .resolved_env
            .iter()
            .map(|(key, value)| (OsString::from(key), OsString::from(value))),
    );
    let executable = task_engine::startup_executable()?;
    let cx = task_engine::effect_context(OpenReason::DevServer);
    let root = task_engine::checkout_effects_root(&request.addressed.target.root)?;
    let client = start_engine_at(
        &cx,
        root,
        EngineLaunch {
            payload: wire::encode(&payload),
            cwd: request.cwd.clone(),
            env,
            handoff: grant.map(|grant| std::sync::Arc::new(grant.into_reader())),
        },
        &executable,
        ClientMode::Owning,
    )
    .map_err(|error| refusal(&request.addressed, error))?;
    let run = client.run;
    Ok(Started {
        client,
        run,
        root: root.clone(),
    })
}

fn refusal(addressed: &Addressed<'_>, error: RunError) -> RunnerError {
    let detail = error.to_string();
    if crate::runner::error::is_colima_runtime_unresponsive(&detail) {
        return RunnerError::task_invocation(
            if detail.contains(crate::runner::error::COLIMA_UNRESPONSIVE_HEADLINE) {
                detail
            } else {
                crate::runner::error::colima_unresponsive_message(
                    None,
                    "",
                    &format!(
                        "managed task `{}` (profile `{}`) did not start its supervisor: {detail}",
                        addressed.task, addressed.profile
                    ),
                )
            },
        );
    }
    RunnerError::task_invocation(format!(
        "managed task `{}` (profile `{}`) did not start its supervisor: {detail}",
        addressed.task, addressed.profile
    ))
}

/// The run's own output, followed by byte offset (complete, unlike the
/// best-effort event pipe).
struct OutputFollower {
    root: effigy_kernel::root::StateRoot,
    run: RunId,
    cursor: Cursor,
    verbose: bool,
}

impl OutputFollower {
    fn new(root: effigy_kernel::root::StateRoot, run: RunId, verbose: bool) -> Self {
        Self {
            root,
            run,
            cursor: Cursor::default(),
            verbose,
        }
    }

    fn relay(&mut self, text_stream: Option<Stream>, finish: bool) {
        loop {
            // Sequence zero keeps one merged, redacted lifecycle log under
            // the stdout key. Route complete phase records back to stderr.
            let offset = self.cursor.offset;
            let read = read_run_log(
                &self.root,
                self.run,
                OUTPUT_SEQUENCE,
                Stream::Stdout,
                offset,
                READ_MAX,
            );
            let Some(read) = read.verified() else {
                return;
            };
            let mut output = self.cursor.consume(read, false);
            if self.verbose && text_stream != Some(Stream::Stderr) {
                let complete = finish && output.caught_up;
                let lines = self.cursor.lines(&mut output, complete);
                output.text.clear();
                for line in lines {
                    if let Some(stream) = phase_stream(&line, text_stream) {
                        write_stream(stream, &format!("{line}\n"));
                    }
                }
            }
            if let Some(stream) = text_stream {
                write_stream(stream, &render_output(&output));
            }
            if !finish || output.caught_up || self.cursor.offset <= offset {
                return;
            }
        }
    }
}

fn phase_stream(line: &str, text_stream: Option<Stream>) -> Option<Stream> {
    if line.starts_with('{')
        && serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|value| value["kind"] == "container_phase")
    {
        Some(Stream::Stderr)
    } else {
        text_stream
    }
}

/// The text front end's view: the run's own output as it is, then every
/// workload's output as `[name] line`, as v0.14's headless owner printed it.
/// Lines are emitted whole; a final relay flushes what is left.
struct TextFollower {
    output: OutputFollower,
    text_stream: Stream,
    root: effigy_kernel::root::StateRoot,
    run: RunId,
    workloads: Vec<FollowedWorkload>,
    /// The environment's host processes: `[name] [host] status` and
    /// `[name] line`, from the logs their own supervisors write.
    hosts: Vec<HostFollower>,
    /// The wait last printed for each entry. A wait prints when it begins or
    /// changes, not when its elapsed time ticks, and a settled entry prints
    /// nothing (effigy#458, effigy#1407).
    waits: std::collections::BTreeMap<String, EntryState>,
    wait_ledger: crate::runner::managed_wait::WaitLedger,
}

/// The headless wait lines for one read of the run's wait ledger. An entry's
/// wait prints when it begins or changes; a refresh of the same wait, whose
/// elapsed time has advanced, prints nothing. An entry that stops waiting is
/// forgotten, so a later wait prints again (effigy#1407).
fn wait_lines(
    printed: &mut std::collections::BTreeMap<String, EntryState>,
    states: impl IntoIterator<Item = EntryState>,
) -> String {
    let mut lines = String::new();
    for state in states {
        let Some(line) = state.headless_line() else {
            printed.remove(&state.entry);
            continue;
        };
        if printed
            .get(&state.entry)
            .is_some_and(|before| before.means_the_same_wait(&state))
        {
            continue;
        }
        lines.push_str(&line);
        lines.push('\n');
        printed.insert(state.entry.clone(), state);
    }
    lines
}

#[cfg(test)]
mod wait_line_tests {
    use super::wait_lines;
    use effigy_core::managed_waits::{Attribution, EntryPhase, EntryState, WaitOn};
    use std::collections::BTreeMap;

    fn probing(probe: &str, elapsed_ms: u64) -> EntryState {
        EntryState {
            entry: "api".to_owned(),
            phase: EntryPhase::Starting,
            waiting_on: Some(WaitOn::Probe {
                probe: probe.to_owned(),
            }),
            not_started_because: None,
            detail: None,
            elapsed_ms,
        }
    }

    /// A probe refreshed every second prints its wait once, however far its
    /// elapsed time has advanced. A new target prints again.
    #[test]
    fn a_refreshed_probe_prints_once_per_target() {
        let mut printed = BTreeMap::new();
        assert_eq!(
            wait_lines(&mut printed, [probing("GET / -> 200", 12_000)]),
            "[managed] api: waiting for GET / -> 200 (12s)\n"
        );
        for elapsed_ms in [13_000, 14_000, 15_000] {
            assert_eq!(
                wait_lines(&mut printed, [probing("GET / -> 200", elapsed_ms)]),
                "",
                "the same probe at {elapsed_ms}ms prints nothing"
            );
        }
        assert_eq!(
            wait_lines(&mut printed, [probing("GET /health/live -> 200", 15_000)]),
            "[managed] api: waiting for GET /health/live -> 200 (15s)\n"
        );
    }

    /// A delay counts down while it holds the entry; the countdown is one
    /// wait.
    #[test]
    fn a_counting_down_delay_prints_once() {
        let delay = |remaining_ms: u64, elapsed_ms: u64| EntryState {
            entry: "api".to_owned(),
            phase: EntryPhase::Waiting,
            waiting_on: Some(WaitOn::Delay { remaining_ms }),
            not_started_because: None,
            detail: None,
            elapsed_ms,
        };
        let mut printed = BTreeMap::new();
        assert_eq!(
            wait_lines(&mut printed, [delay(3_000, 0)]),
            "[managed] api: scheduled delay: 3s remaining\n"
        );
        assert_eq!(wait_lines(&mut printed, [delay(2_000, 1_000)]), "");
    }

    /// A settled entry prints nothing and is forgotten, so a later wait for it
    /// prints again.
    #[test]
    fn a_settled_entry_is_forgotten_and_a_new_wait_prints_again() {
        let ready = EntryState {
            phase: EntryPhase::Ready,
            waiting_on: None,
            ..probing("GET / -> 200", 0)
        };
        let mut printed = BTreeMap::new();
        assert_eq!(
            wait_lines(&mut printed, [probing("GET / -> 200", 1_000)]),
            "[managed] api: waiting for GET / -> 200 (1s)\n"
        );
        assert_eq!(wait_lines(&mut printed, [ready]), "");
        assert!(printed.is_empty());
        assert_eq!(
            wait_lines(&mut printed, [probing("GET / -> 200", 2_000)]),
            "[managed] api: waiting for GET / -> 200 (2s)\n"
        );
    }

    /// The same probe that stops being a wait and becomes a different phase
    /// is a change, so its new line prints once.
    #[test]
    fn a_phase_change_on_the_same_probe_prints_again() {
        let not_started = EntryState {
            phase: EntryPhase::NotStarted,
            waiting_on: None,
            not_started_because: Some(Attribution::new("db", "failed (exit 1)")),
            ..probing("GET / -> 200", 0)
        };
        let mut printed = BTreeMap::new();
        assert_eq!(
            wait_lines(&mut printed, [probing("GET / -> 200", 1_000)]),
            "[managed] api: waiting for GET / -> 200 (1s)\n"
        );
        assert_eq!(
            wait_lines(&mut printed, [probing("GET / -> 200", 2_000)]),
            ""
        );
        assert_eq!(
            wait_lines(&mut printed, [not_started]),
            "[managed] api: not started — db failed (exit 1)\n"
        );
    }
}

struct FollowedWorkload {
    name: String,
    sequence: i64,
    lines: [Cursor; 2],
}

pub(super) fn render_followed(
    cursor: &mut Cursor,
    name: &str,
    read: Option<&effigy_kernel::run::LogRead>,
    finish: bool,
) -> String {
    let mut output = read
        .map(|read| cursor.consume(read, false))
        .unwrap_or_default();
    let lines = cursor.lines(&mut output, finish);
    render_lines(name, &output, lines)
}

pub(super) fn render_lines(name: &str, output: &Output, lines: Vec<String>) -> String {
    let mut rendered = String::new();
    if output.gap {
        rendered.push_str(&format!(
            "\n[{name}] [effigy] output gap: older canonical bytes expired\n"
        ));
    }
    if output.truncated {
        rendered.push_str(&format!(
            "\n[{name}] [effigy] capture truncated: inspect the run before restarting\n"
        ));
    }
    for line in lines {
        rendered.push_str(&format!("[{name}] {line}\n"));
    }
    if output.failed {
        rendered.push_str(&format!("\n[{name}] [effigy] output follow stopped: invalid plain text or line exceeds 64 KiB; inspect the canonical log\n"));
    }
    rendered
}

pub(super) fn render_output(output: &Output) -> String {
    let mut text = String::new();
    if output.gap {
        text.push_str("\n[effigy] output gap: older canonical bytes expired\n");
    }
    if output.truncated {
        text.push_str("\n[effigy] capture truncated: inspect the run before restarting\n");
    }
    if output.failed {
        text.push_str("\n[effigy] output follow stopped: invalid plain text; inspect the run before reopening\n");
    }
    text.push_str(&output.text);
    text
}

impl TextFollower {
    fn new(
        root: effigy_kernel::root::StateRoot,
        run: RunId,
        hosts: Vec<HostProcessTab>,
        repo: &std::path::Path,
        verbose: bool,
        text_stream: Stream,
    ) -> Self {
        Self {
            output: OutputFollower::new(root.clone(), run, verbose),
            text_stream,
            root,
            run,
            workloads: Vec::new(),
            hosts: hosts
                .into_iter()
                .map(|mut host| {
                    host.wait_ledger = host.wait_ledger.for_parent(run);
                    HostFollower::new(host)
                })
                .collect(),
            waits: std::collections::BTreeMap::new(),
            wait_ledger: crate::runner::managed_wait::WaitLedger::run(repo, run),
        }
    }

    /// Prints the entries whose own wait changed: the same line the TUI tab
    /// shows, so the text and interactive planes never disagree.
    fn relay_waits(&mut self, states: impl IntoIterator<Item = EntryState>) {
        let lines = wait_lines(&mut self.waits, states);
        write_stream(self.text_stream, &lines);
    }

    fn relay(&mut self, finish: bool) {
        if let Some(waits) = self.wait_ledger.read_all() {
            self.relay_waits(waits);
        }
        self.output.relay(Some(self.text_stream), finish);
        let mut host_lines = String::new();
        for host in &mut self.hosts {
            let name = host.tab.name.clone();
            let poll = host.poll();
            for status in poll.statuses {
                host_lines.push_str(&format!("[{name}] [host] {}\n", status.line()));
            }
            for line in poll.lines {
                host_lines.push_str(&format!("[{name}] {line}\n"));
            }
        }
        write_stream(self.text_stream, &host_lines);
        // A restart is a new effect: its output follows under the same name.
        if let Observed::Verified(effects, _) = task_engine::run_effects(&self.root, self.run) {
            for view in control::processes(&effects, false) {
                if !self
                    .workloads
                    .iter()
                    .any(|workload| workload.sequence == view.sequence)
                {
                    self.workloads.push(FollowedWorkload {
                        name: view.name,
                        sequence: view.sequence,
                        lines: Default::default(),
                    });
                }
            }
        }
        let mut rendered = [String::new(), String::new()];
        for workload in &mut self.workloads {
            for (slot, stream) in [Stream::Stdout, Stream::Stderr].into_iter().enumerate() {
                let read = read_run_log(
                    &self.root,
                    self.run,
                    workload.sequence,
                    stream,
                    workload.lines[slot].offset,
                    READ_MAX,
                );
                rendered[slot].push_str(&render_followed(
                    &mut workload.lines[slot],
                    &workload.name,
                    read.verified(),
                    finish,
                ));
            }
        }
        write_stream(self.text_stream, &rendered[0]);
        write_stream(Stream::Stderr, &rendered[1]);
    }
}

/// How the client's view of the run ended.
pub(in crate::runner) struct Closed {
    pub(in crate::runner) error: Option<String>,
    /// The exit status a step's own code decided, when `error` is set.
    pub(in crate::runner) code: Option<i32>,
}

impl Closed {
    /// Append the full-log command to a failed close error without changing
    /// its exit code.
    pub(in crate::runner) fn with_logs_command(mut self, logs_command: &str) -> Self {
        if let Some(error) = self.error.as_mut() {
            error.push_str(&format!("\nnext: run `{logs_command}` for the full log"));
        }
        self
    }

    /// The client's result: a failed run's error, exiting with the step's
    /// own code when one decided it (as v0.14 did).
    pub(in crate::runner) fn into_error(self) -> Option<RunnerError> {
        let error = self.error?;
        Some(match self.code {
            Some(code) if code != 1 => RunnerError::RunControl {
                code,
                details_json: serde_json::json!({ "error": error, "exit_code": code }).to_string(),
                detail: error,
            },
            _ => RunnerError::task_invocation(error),
        })
    }
}

/// Stop requests a client sends on INT, TERM or HUP: the first stops, a
/// second within two seconds escalates.
pub(in crate::runner) struct StopSender {
    sent: Option<Instant>,
}

impl StopSender {
    pub(in crate::runner) fn new() -> Self {
        Self { sent: None }
    }

    pub(in crate::runner) fn requested(&self) -> bool {
        self.sent.is_some()
    }

    /// Sends a stop, or an escalation when one was already sent.
    pub(in crate::runner) fn send(&mut self, client: &SupervisorClient) {
        let Ok(request) = task_engine::fresh_request_id() else {
            return;
        };
        let cx = task_engine::effect_context(OpenReason::Shell);
        let _ = match self.sent {
            Some(at) if at.elapsed() <= Duration::from_secs(2) => client.escalate(&cx, request),
            _ => client.stop(&cx, request),
        };
        self.sent = Some(Instant::now());
    }
}

/// The attached text front end: the run's own output as it arrives, until
/// the run closes. Workload output stays in their logs (`<task> logs`).
pub(in crate::runner) fn attach_text(
    started: Started,
    addressed: &Addressed<'_>,
    hosts: Vec<HostProcessTab>,
    verbose: bool,
    output_json: bool,
) -> Result<Option<String>, RunnerError> {
    task_engine::install_client_router()?;
    let Started {
        mut client,
        run,
        root,
    } = started;
    let text_stream = text_stream(output_json);
    write_stream(
        text_stream,
        &format!(
            "[managed] `{}` (profile `{}`): run {run}; stop with `{}`, or interrupt this client\n",
            addressed.task,
            addressed.profile,
            stop_command(addressed)
        ),
    );
    let mut output = TextFollower::new(
        root,
        run,
        hosts,
        &addressed.target.root,
        verbose,
        text_stream,
    );
    let mut stop = StopSender::new();
    let closed = loop {
        if !task_engine::routed_signals().is_empty() {
            stop.send(&client);
        }
        output.relay(false);
        match next_event(&mut client) {
            Ok(Some(Event::Engine(bytes))) => {
                if let Some(EngineEvent::Outcome { error, code }) = wire::decode(&bytes) {
                    output.relay(false);
                    // Closed follows the outcome on the same pipe.
                    wait_closed(&mut client);
                    output.relay(true);
                    break Closed { error, code };
                }
            }
            Ok(Some(Event::Closed { .. })) => {
                output.relay(true);
                break Closed {
                    error: None,
                    code: None,
                };
            }
            Ok(_) => {}
            Err(lost) => {
                output.relay(true);
                break supervisor_lost(run, addressed, &lost);
            }
        }
    };
    finish(addressed, closed)
}

/// The detached front end: returns once every workload has started, with
/// the run id and the commands that observe and stop it.
pub(in crate::runner) fn detach(
    started: Started,
    addressed: &Addressed<'_>,
    verbose: bool,
    output_json: bool,
) -> Result<Option<String>, RunnerError> {
    task_engine::install_client_router()?;
    let Started {
        mut client,
        run,
        root,
    } = started;
    let mut output = OutputFollower::new(root, run, verbose);
    let text_stream = text_stream(output_json);
    let mut stop = StopSender::new();
    loop {
        if !task_engine::routed_signals().is_empty() {
            // Interrupting a detaching client stops the run it started.
            stop.send(&client);
        }
        match next_event(&mut client) {
            Ok(Some(Event::Active)) if !stop.requested() => break,
            Ok(Some(Event::Engine(bytes))) => {
                if let Some(EngineEvent::Outcome { error, code }) = wire::decode(&bytes) {
                    wait_closed(&mut client);
                    output.relay(Some(text_stream), true);
                    return finish(addressed, Closed { error, code });
                }
            }
            Ok(Some(Event::Closed { .. })) => {
                output.relay(Some(text_stream), true);
                return finish(
                    addressed,
                    Closed {
                        error: None,
                        code: None,
                    },
                );
            }
            Ok(_) => {}
            Err(lost) => {
                output.relay(Some(text_stream), true);
                return finish(addressed, supervisor_lost(run, addressed, &lost));
            }
        }
    }
    let cx = task_engine::effect_context(OpenReason::Shell);
    let request = task_engine::fresh_request_id()?;
    client.detach(&cx, request).map_err(|error| {
        RunnerError::task_invocation(format!(
            "managed run {run} is active but could not detach: {error}; it keeps running \
             until `{}`",
            stop_command(addressed)
        ))
    })?;
    let status = control::status_view(addressed);
    if verbose {
        output.relay(None, true);
    }
    let mut lines = vec![format!(
        "managed task `{}` (profile `{}`) is running detached: run {run}",
        addressed.task, addressed.profile
    )];
    for process in &status.processes {
        lines.push(format!("  {:<12} {}", process.name, process.state));
    }
    lines.push(format!(
        "  status: effigy {} status{}",
        addressed.task,
        profile_suffix(addressed)
    ));
    lines.push(format!(
        "  logs:   effigy {} logs <process> --follow{}",
        addressed.task,
        if addressed.profile == effigy_managed::DEFAULT_MANAGED_PROFILE {
            String::new()
        } else {
            format!(" --profile {}", addressed.profile)
        }
    ));
    lines.push(format!("  stop:   {}", stop_command(addressed)));
    Ok(Some(lines.join("\n")))
}

fn next_event(client: &mut SupervisorClient) -> Result<Option<Event>, String> {
    let op = task_engine::reading_context(Deadline::At(Instant::now() + TURN));
    match client.event(&op) {
        Ok(event) => Ok(Some(event)),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => Err(error.to_string()),
        // The turn's own deadline: nothing arrived.
        Err(_) => Ok(None),
    }
}

fn wait_closed(client: &mut SupervisorClient) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match next_event(client) {
            Ok(Some(Event::Closed { .. })) | Err(_) => return,
            _ => {}
        }
    }
}

fn text_stream(output_json: bool) -> Stream {
    if output_json {
        Stream::Stderr
    } else {
        Stream::Stdout
    }
}

fn write_stream(stream: Stream, text: &str) {
    fn write(mut output: impl Write, text: &str) {
        let _ = output.write_all(text.as_bytes());
        let _ = output.flush();
    }

    if text.is_empty() {
        return;
    }
    match stream {
        Stream::Stdout => write(std::io::stdout().lock(), text),
        Stream::Stderr => write(std::io::stderr().lock(), text),
    }
}

/// The supervisor's pipe closed without its outcome: it died. Its sentinel
/// settles the run; the client reports what the journal says.
fn supervisor_lost(run: RunId, addressed: &Addressed<'_>, detail: &str) -> Closed {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let task_engine::Lookup::Found(record) =
            task_engine::lookup_checkout(&addressed.target.root, run)
        {
            if record.closed() {
                return Closed {
                    error: Some(format!(
                        "the supervisor of run {run} exited before reporting ({detail}); its \
                         sentinel settled the run: {}",
                        record.view.state
                    )),
                    code: None,
                };
            }
        }
        if Instant::now() >= deadline {
            return Closed {
                error: Some(format!(
                    "the supervisor of run {run} exited before reporting ({detail}); the run \
                     is not closed yet. Settle it with `{}`",
                    stop_command(addressed)
                )),
                code: None,
            };
        }
        std::thread::sleep(task_engine::RUN_POLL);
    }
}

fn finish(addressed: &Addressed<'_>, closed: Closed) -> Result<Option<String>, RunnerError> {
    if let Some(error) = closed.into_error() {
        return Err(error);
    }
    Ok(Some(control::render(&control::status_view(addressed))))
}

fn profile_suffix(addressed: &Addressed<'_>) -> String {
    if addressed.profile == effigy_managed::DEFAULT_MANAGED_PROFILE {
        String::new()
    } else {
        format!(" {}", addressed.profile)
    }
}

pub(in crate::runner) fn stop_command(addressed: &Addressed<'_>) -> String {
    format!(
        "effigy {} stop{}",
        addressed.task,
        profile_suffix(addressed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    fn read(from: u64, text: &str) -> effigy_kernel::run::LogRead {
        effigy_kernel::run::LogRead {
            from,
            bytes: text.as_bytes().to_vec(),
            end: from + text.len() as u64,
            truncated: false,
        }
    }

    #[test]
    fn phase_records_go_to_stderr_in_both_front_ends() {
        let phase = r#"{"kind":"container_phase","phase":"compose_up","event":"finished"}"#;
        for text_stream in [None, Some(Stream::Stdout)] {
            assert_eq!(phase_stream(phase, text_stream), Some(Stream::Stderr));
            assert_eq!(
                phase_stream(r#"{"kind":"other"}"#, text_stream),
                text_stream
            );
            assert_eq!(phase_stream("[environment] up", text_stream), text_stream);
        }
    }

    #[test]
    fn text_adapters_preserve_prefixes_and_diagnostics() {
        let mut lines = Cursor::default();
        assert!(render_followed(&mut lines, "api", Some(&read(0, "super")), false).is_empty());
        let text = render_followed(&mut lines, "api", Some(&read(100, "secret\n\nlast")), false);
        assert_eq!(
            text,
            "\n[api] [effigy] output gap: older canonical bytes expired\n[api] secret\n[api] \n"
        );
        assert_eq!(
            render_followed(&mut lines, "api", None, true),
            "[api] last\n"
        );
        let text = render_followed(&mut lines, "api", Some(&read(112, "bad\x1btext")), false);
        assert!(text.contains("output follow stopped") && !text.contains('\x1b'));
        assert!(render_followed(&mut lines, "api", Some(&read(120, "late\n")), true).is_empty());
    }

    #[test]
    fn managed_refusal_keeps_unresponsive_colima_profile_repair_advice() {
        let target = crate::runner::task_engine::TaskTarget {
            root: PathBuf::from("/tmp/demo"),
            catalog: String::new(),
            task: "dev".to_owned(),
            surface: effigy_core::task_selection::TaskSurface::Published,
            profile: Some("default".to_owned()),
            shared_lock: None,
            argument_scope: None,
            label: "dev".to_owned(),
        };
        let addressed = Addressed {
            target: &target,
            task: "dev",
            profile: "default",
        };
        let raw_stderr = "error retrieving current runtime: empty value";

        // Path 1: the supervisor already mapped ContainerExecError through map_container_exec_failure.
        let mapped = RunnerError::from(effigy_containers::exec::ContainerExecError::Failure {
            command: "runtime ps".to_owned(),
            code: Some(1),
            stdout: String::new(),
            stderr: raw_stderr.to_owned(),
        });
        let from_mapped = refusal(
            &addressed,
            RunError::reported(mapped.category(), mapped.to_string()),
        );
        assert_eq!(
            from_mapped.to_string(),
            mapped.to_string(),
            "managed start must show the same message as a plain container command"
        );

        // Path 2: an unwrapped error still carrying Colima's stderr arrives from the supervisor.
        let raw = format!("runtime ps failed (exit code 1)\nstderr:\n{raw_stderr}");
        let from_raw = refusal(&addressed, RunError::unavailable(raw));
        let message = from_raw.to_string();
        assert!(message.contains("stopped responding"), "got: {message}");
        assert!(
            message.contains("effigy container profile repair"),
            "got: {message}"
        );
        assert!(message.contains("keep its data"), "got: {message}");
        assert!(
            message.contains("interrupts every project using the profile"),
            "got: {message}"
        );
        assert!(message.contains(raw_stderr), "got: {message}");
        let lowered = message.to_ascii_lowercase();
        for forbidden in ["delete", "recreate", "purge", "corrupted"] {
            assert!(
                !lowered.contains(forbidden),
                "must not mention `{forbidden}`: {message}"
            );
        }
        let human = from_raw.human_error();
        assert!(
            human
                .next_action_text()
                .is_some_and(|next| next.contains("effigy container profile repair")),
            "{human:?}"
        );
        assert!(
            human
                .evidence_lines()
                .iter()
                .any(|line| line.contains(raw_stderr)),
            "{human:?}"
        );
    }
}
