//! The TUI front end of a managed run (I-SV3): it renders the run's logs,
//! read by offset from the journal's log files, and sends its owning
//! client's input, restart and stop commands. Shell tabs are the human's
//! interactive terminals, so they run here, beside the TUI, and never in the
//! run. Quitting, closing the terminal or killing the client stops and
//! settles the run.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, IsTerminal, Write as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use effigy_core::managed_waits::EntryState;
use effigy_kernel::ctx::Deadline;
use effigy_kernel::custody::Stream;
use effigy_kernel::id::RunId;
use effigy_kernel::observe::Observed;
use effigy_kernel::supervise::{Event, SupervisorClient, OUTPUT_SEQUENCE};
use effigy_process::{
    ProcessEvent, ProcessEventKind, ProcessManagerError, ProcessSpec, ProcessSupervisor,
    ShutdownProgress,
};
use effigy_tui::multiprocess::{
    run_multiprocess_tui_with_source, MultiProcessTuiControl, MultiProcessTuiOptions,
    SessionEntryState, SessionProcesses, SessionTab,
};

use super::client::{Closed, Started, StopSender};
use super::control::{Addressed, EnvironmentView};
use super::engine::SETTLE_BUDGET;
use super::host_tabs::{HostFollower, HostProcessTab, HostStatus};
use super::output::{Cursor, READ_MAX};
use super::wire::{self, ClientFrame, EngineEvent};
use crate::runner::error::RunnerError;
use crate::runner::task_engine::{self, read_run_log};

/// One tab's source: the run's own output, an environment host process's
/// status and log, a workload's log, or a local interactive shell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) enum TabSource {
    Output,
    HostProcess(Box<HostProcessTab>),
    Workload,
    Shell,
}

#[derive(Debug, Clone)]
pub(in crate::runner) struct ManagedTab {
    pub(in crate::runner) name: String,
    pub(in crate::runner) source: TabSource,
    pub(in crate::runner) pty: bool,
    pub(in crate::runner) shutdown_on_exit: bool,
}

struct Follower {
    sequence: i64,
    cursors: [Cursor; 2],
    // None means the independent output tab or an exited workload.
    ready_through: Option<u64>,
}

struct Shared {
    client: SupervisorClient,
    /// The journal this run writes, bound once: log polls read it directly
    /// (effigy#339).
    root: effigy_kernel::root::StateRoot,
    run: RunId,
    followers: BTreeMap<String, Follower>,
    /// The environment's host processes, with generation-bound observations
    /// and live canonical logs from their own supervisors.
    hosts: BTreeMap<String, HostFollower>,
    queue: VecDeque<ProcessEvent>,
    exits: BTreeMap<String, SessionEntryState>,
    /// Log offset already delivered as live styled output per tab, so the log
    /// follower does not repeat those bytes plain.
    styled_through: BTreeMap<String, u64>,
    startup_finished: bool,
    closed: Option<Closed>,
    socket_closed: bool,
    stop: StopSender,
}

/// The run's workloads as a TUI session source.
struct RunSource {
    shared: Arc<Mutex<Shared>>,
    shells: Option<ProcessSupervisor>,
    shell_names: Vec<String>,
    startup_tab: Option<String>,
    sequence_focus: Mutex<(Instant, Option<String>)>,
    /// Set once the TUI's quit path (the run's stop) has begun.
    ending: Arc<AtomicBool>,
    /// Where the run's workloads publish their waits, and which tabs they
    /// are, so a front end that attached late still names every wait.
    wait_ledger: crate::runner::managed_wait::WaitLedger,
}

impl RunSource {
    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn sequence_gate(
        &self,
        root: &effigy_kernel::root::StateRoot,
        parent: RunId,
    ) -> Option<String> {
        let mut cached = self
            .sequence_focus
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cached.0.elapsed() >= Duration::from_millis(500) {
            if let Some(observed) = crate::runner::managed_wait::sequence_gate(root, parent) {
                cached.1 = observed;
            }
            cached.0 = Instant::now();
        }
        cached.1.clone()
    }

    fn is_shell(&self, process: &str) -> bool {
        self.shell_names.iter().any(|name| name == process)
    }

    /// Every entry's own wait: the run's published state, the environment's
    /// host-process records, and the run's own record for a tab that attached
    /// after its event.
    fn wait_states(&self) -> Vec<EntryState> {
        let shared = self.shared();
        let mut states = self
            .wait_ledger
            .read_all()
            .unwrap_or_default()
            .into_iter()
            .filter(EntryState::holds_a_wait)
            .collect::<Vec<_>>();
        for (tab_name, host) in &shared.hosts {
            // A published bring-up wait is authoritative while it holds the
            // tab; after it settles, the observed live status is (effigy#1413).
            // The tab may be renamed beside a workload of the same name.
            let state = host
                .wait_state()
                .map(|state| {
                    let mut state = state.clone();
                    state.entry = tab_name.clone();
                    state
                })
                .or_else(|| host.live_entry_state(tab_name));
            if let Some(state) = state {
                states.push(state);
            }
        }
        states
    }

    fn frame(&self, frame: &ClientFrame) -> Result<(), ProcessManagerError> {
        let process = match frame {
            ClientFrame::Input { process, .. }
            | ClientFrame::Restart { process }
            | ClientFrame::Terminate { process } => process.clone(),
        };
        self.shared()
            .client
            .send_frame(&wire::encode(frame))
            .map_err(|error| ProcessManagerError::InputWrite { process, error })
    }
}

impl Shared {
    /// One turn: supervisor events, then new log bytes for every tab.
    fn pump(&mut self) {
        if !self.socket_closed {
            let op = task_engine::reading_context(Deadline::At(
                Instant::now() + Duration::from_millis(5),
            ));
            loop {
                match self.client.event(&op) {
                    Ok(Event::Engine(bytes)) => match wire::decode::<EngineEvent>(&bytes) {
                        Some(EngineEvent::Started { process, sequence }) => {
                            self.followers.insert(
                                process.clone(),
                                Follower {
                                    sequence,
                                    cursors: Default::default(),
                                    ready_through: Some(0),
                                },
                            );
                            self.exits.remove(&process);
                            // A restart writes a fresh log from offset zero, so no
                            // earlier style coverage applies to it.
                            self.styled_through.remove(&process);
                            self.queue
                                .push_back(event(&process, ProcessEventKind::Started, ""));
                        }
                        Some(EngineEvent::Exited { process, code }) => {
                            // The final read includes bytes committed after the last poll.
                            if let Some(follower) = self.followers.get_mut(&process) {
                                follower.ready_through = None;
                            }
                            self.read_logs();
                            let payload = format!("exit={code}");
                            self.exits
                                .insert(process.clone(), SessionEntryState::from_exit_code(code));
                            self.queue
                                .push_back(event(&process, ProcessEventKind::Exit, &payload));
                        }
                        Some(EngineEvent::Styled { process, chunk }) => {
                            let end = chunk.offset
                                + chunk
                                    .spans
                                    .iter()
                                    .map(|span| span.text.len() as u64)
                                    .sum::<u64>();
                            let cursor = self
                                .followers
                                .get(&process)
                                .map(|follower| follower.cursors[0].offset)
                                .unwrap_or(0);
                            let through = self.styled_through.entry(process.clone()).or_insert(0);
                            if !accept_style(through, cursor, chunk.offset, end) {
                                continue;
                            }
                            self.queue.push_back(event(
                                &process,
                                ProcessEventKind::Styled,
                                &serde_json::to_string(&chunk).expect("typed style event"),
                            ));
                        }
                        Some(EngineEvent::OutputReady { process, through }) => {
                            if let Some(follower) = self.followers.get_mut(&process) {
                                if let Some(ready) = &mut follower.ready_through {
                                    *ready = (*ready).max(through);
                                }
                            }
                        }
                        Some(EngineEvent::WaitsChanged) => {}
                        Some(EngineEvent::StartupFinished) => self.startup_finished = true,
                        Some(EngineEvent::Outcome { error, code }) => {
                            self.closed = Some(Closed { error, code });
                        }
                        _ => {}
                    },
                    Ok(Event::Closed { .. }) => {
                        self.startup_finished = true;
                        self.socket_closed = true;
                        if self.closed.is_none() {
                            self.closed = Some(Closed {
                                error: None,
                                code: None,
                            });
                        }
                        break;
                    }
                    Ok(Event::Active) => self.startup_finished = true,
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                        self.startup_finished = true;
                        self.socket_closed = true;
                        if self.closed.is_none() {
                            self.closed = Some(Closed {
                                error: Some(format!(
                                    "the supervisor of run {} exited before reporting; its \
                                     sentinel settles the run",
                                    self.run
                                )),
                                code: None,
                            });
                        }
                        break;
                    }
                    Err(_) => break,
                }
            }
        }
        self.read_logs();
        self.poll_host_processes();
    }

    /// Final drain after the run closes: clear `ready_through` caps so bytes
    /// written right before close reach the summary even without a trailing
    /// `OutputReady` event, then read until caught up (bounded).
    fn drain_all_logs(&mut self) {
        let root = &self.root;
        let run = self.run;
        drain_follower_logs(
            &mut self.followers,
            &self.styled_through,
            &mut self.queue,
            |sequence, stream, offset, max| read_run_log(root, run, sequence, stream, offset, max),
        );
    }

    /// Unthrottled final status and log poll for every environment host process.
    fn poll_host_processes_final(&mut self) {
        let names = self.hosts.keys().cloned().collect::<Vec<_>>();
        for name in names {
            let Some(host) = self.hosts.get_mut(&name) else {
                continue;
            };
            let polls = host.poll_final();
            if host.may_announce_started() && !host.announce_started() {
                self.queue
                    .push_back(event(&name, ProcessEventKind::Started, ""));
            }
            for poll in polls {
                for status in poll.statuses {
                    if let Some(line) = host_status_event(&name, &status) {
                        self.queue.push_back(line);
                    }
                }
                for chunk in poll.styled {
                    self.queue.push_back(event(
                        &name,
                        ProcessEventKind::Styled,
                        &serde_json::to_string(&chunk).expect("typed host style event"),
                    ));
                }
            }
        }
    }

    /// One status/log poll per environment host process. A tab starts with its
    /// current status, then receives every transition and new log line.
    fn poll_host_processes(&mut self) {
        let names = self.hosts.keys().cloned().collect::<Vec<_>>();
        for name in names {
            let Some(host) = self.hosts.get_mut(&name) else {
                continue;
            };
            // The status poll also reads the process's published wait, so a
            // blocked host is announced as started only once that wait is
            // over (effigy#458).
            let poll = host.poll();
            if host.may_announce_started() && !host.announce_started() {
                self.queue
                    .push_back(event(&name, ProcessEventKind::Started, ""));
            }
            for status in poll.statuses {
                if let Some(line) = host_status_event(&name, &status) {
                    self.queue.push_back(line);
                }
            }
            for chunk in poll.styled {
                self.queue.push_back(event(
                    &name,
                    ProcessEventKind::Styled,
                    &serde_json::to_string(&chunk).expect("typed host style event"),
                ));
            }
        }
    }

    fn read_logs(&mut self) {
        let root = &self.root;
        let run = self.run;
        read_follower_logs(
            &mut self.followers,
            &self.styled_through,
            &mut self.queue,
            |sequence, stream, offset, max| read_run_log(root, run, sequence, stream, offset, max),
        );
    }
}

fn drain_follower_logs(
    followers: &mut BTreeMap<String, Follower>,
    styled_through: &BTreeMap<String, u64>,
    queue: &mut VecDeque<ProcessEvent>,
    mut read: impl FnMut(i64, Stream, u64, usize) -> Observed<effigy_kernel::run::LogRead>,
) {
    const MAX_FINAL_PASSES: usize = 64;
    for follower in followers.values_mut() {
        follower.ready_through = None;
    }
    for _ in 0..MAX_FINAL_PASSES {
        let before = queue.len();
        read_follower_logs(followers, styled_through, queue, &mut read);
        if queue.len() == before {
            break;
        }
    }
}

fn read_follower_logs(
    followers: &mut BTreeMap<String, Follower>,
    styled_through: &BTreeMap<String, u64>,
    queue: &mut VecDeque<ProcessEvent>,
    mut read: impl FnMut(i64, Stream, u64, usize) -> Observed<effigy_kernel::run::LogRead>,
) {
    for (name, follower) in followers {
        for (slot, stream) in [Stream::Stdout, Stream::Stderr].into_iter().enumerate() {
            let max = readable_bytes(follower.ready_through, follower.cursors[slot].offset);
            if max == 0 {
                continue;
            }
            let Observed::Verified(log_read, _) = read(
                follower.sequence,
                stream,
                follower.cursors[slot].offset,
                max,
            ) else {
                continue;
            };
            let mut output = follower.cursors[slot].consume(&log_read, false);
            if output.truncated {
                queue.push_back(event(name, ProcessEventKind::Stdout, "[effigy] capture truncated: log append failed; inspect this run before restarting"));
            }
            if output.failed {
                queue.push_back(event(name, ProcessEventKind::Stdout, "[effigy] output follow stopped: invalid plain UTF-8 or control bytes; restart the producer"));
            }
            if output.gap {
                queue.push_back(event(
                    name,
                    ProcessEventKind::Stdout,
                    "[effigy] output gap: older canonical bytes expired; resuming the retained log",
                ));
            }
            // Bytes already sent as live styles keep their colour; only
            // the rest of a followed log renders as plain text.
            let covered = styled_through.get(name).copied().unwrap_or(0);
            if let Some(cut) = covered.checked_sub(output.from).filter(|cut| *cut > 0) {
                let cut = cut as usize;
                if cut >= output.text.len() {
                    continue;
                }
                output.text = output.text[cut..].to_owned();
                output.from = covered;
            }
            if output.text.is_empty() {
                continue;
            }
            let chunk = output.chunk();
            queue.push_back(event(
                name,
                ProcessEventKind::Styled,
                &serde_json::to_string(&chunk).expect("typed style event"),
            ));
        }
    }
}

// A live workload only follows the extent whose styles were offered first.
fn readable_bytes(ready: Option<u64>, cursor: u64) -> usize {
    ready.map_or(READ_MAX, |end| {
        end.saturating_sub(cursor).min(READ_MAX as u64) as usize
    })
}

// Only suppress canonical bytes that were actually delivered, in order.
fn accept_style(through: &mut u64, cursor: u64, start: u64, end: u64) -> bool {
    if start != (*through).max(cursor) || end < start {
        return false;
    }
    *through = end;
    true
}

/// The log line a host status adds to its tab, if any. A published wait is
/// not one: the tab shows it live in the tab bar and the pinned banner, and a
/// line per wait change would split the build output around it (effigy#1407).
/// A coded exit keeps its log line here; its tab glyph comes from the live
/// entry state, which carries the code itself (effigy#1413).
fn host_status_event(process: &str, status: &HostStatus) -> Option<ProcessEvent> {
    if matches!(status, HostStatus::Waiting(_)) {
        return None;
    }
    Some(ProcessEvent {
        process: process.to_owned(),
        kind: ProcessEventKind::Stdout,
        payload: format!("[effigy] {}", status.line()),
        chunk: None,
    })
}

fn event(process: &str, kind: ProcessEventKind, payload: &str) -> ProcessEvent {
    ProcessEvent {
        process: process.to_owned(),
        kind,
        payload: payload.to_owned(),
        chunk: None,
    }
}

impl SessionProcesses for RunSource {
    fn startup_focus(&self) -> Option<String> {
        let shared = self.shared();
        if shared.closed.is_some() {
            return None;
        }
        let parent = shared.run;
        let root = shared.root.clone();
        let startup_finished = shared.startup_finished;
        drop(shared);
        if let Some(tab) = self.sequence_gate(&root, parent) {
            return Some(tab);
        }
        if startup_finished {
            return None;
        }
        self.wait_ledger.read(super::OUTPUT_LOG).and_then(|state| {
            (state.phase == effigy_core::managed_waits::EntryPhase::Starting)
                .then(|| self.startup_tab.clone())
                .flatten()
        })
    }

    fn entry_waits(&self) -> Vec<EntryState> {
        self.wait_states()
    }

    fn next_event_timeout(&self, timeout: Duration) -> Option<ProcessEvent> {
        if let Some(shells) = &self.shells {
            if let Some(event) = shells.next_event_timeout(Duration::ZERO) {
                return Some(event);
            }
        }
        let deadline = Instant::now() + timeout;
        loop {
            {
                let mut shared = self.shared();
                if let Some(event) = shared.queue.pop_front() {
                    return Some(event);
                }
                shared.pump();
                if let Some(event) = shared.queue.pop_front() {
                    return Some(event);
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn send_input(&self, process: &str, input: &str) -> Result<(), ProcessManagerError> {
        if self.is_shell(process) {
            return match &self.shells {
                Some(shells) => shells.send_input(process, input),
                None => Ok(()),
            };
        }
        self.frame(&ClientFrame::Input {
            process: process.to_owned(),
            bytes: input.as_bytes().to_vec(),
        })
    }

    fn terminate_process(&self, process: &str) -> Result<(), ProcessManagerError> {
        if self.is_shell(process) {
            return match &self.shells {
                Some(shells) => shells.terminate_process(process),
                None => Ok(()),
            };
        }
        self.frame(&ClientFrame::Terminate {
            process: process.to_owned(),
        })
    }

    fn restart_process(&self, process: &str) -> Result<(), ProcessManagerError> {
        if self.is_shell(process) {
            return match &self.shells {
                Some(shells) => shells.restart_process(process),
                None => Ok(()),
            };
        }
        self.frame(&ClientFrame::Restart {
            process: process.to_owned(),
        })
    }

    fn startup_finished(&self) -> bool {
        let shells = self
            .shells
            .as_ref()
            .is_none_or(ProcessSupervisor::startup_finished);
        shells && self.shared().startup_finished
    }

    fn cancel_startup(&self) {
        if let Some(shells) = &self.shells {
            shells.cancel_startup();
        }
    }

    fn take_startup_error(&self) -> Option<ProcessManagerError> {
        self.shells
            .as_ref()
            .and_then(ProcessSupervisor::take_startup_error)
    }

    fn entry_states(&self) -> Vec<(String, SessionEntryState)> {
        // The run's own engine reports an entry's exit as the typed code it
        // recorded; the shell processes this client supervises report theirs.
        let shared = self.shared();
        let host_failures = shared
            .hosts
            .iter()
            .filter_map(|(name, host)| host.failed_detail().map(|detail| (name.clone(), detail)))
            .collect::<Vec<_>>();
        let mut entries = session_entry_states(
            &shared.exits,
            &host_failures,
            self.startup_tab.as_deref(),
            shared.startup_finished,
            shared.closed.as_ref(),
        );
        drop(shared);
        if let Some(shells) = &self.shells {
            entries.extend(shells.entry_states());
        }
        entries
    }

    /// Quit is the run's stop: one request, then the run's own settle,
    /// observed until it closes. Local shells end with the client.
    fn terminate_all_graceful_with_progress(
        &self,
        timeout: Duration,
        on_progress: &mut dyn FnMut(ShutdownProgress),
    ) {
        const MAX_BUFFERED_EVENTS: usize = 4096;
        self.ending.store(true, Ordering::Release);
        if let Some(shells) = &self.shells {
            shells.terminate_all_graceful(timeout);
        }
        on_progress(ShutdownProgress::SendingTerm);
        {
            let mut shared = self.shared();
            if shared.closed.is_none() {
                let Shared { client, stop, .. } = &mut *shared;
                stop.send(client);
            }
        }
        on_progress(ShutdownProgress::Waiting);
        let settle_deadline = Instant::now() + SETTLE_BUDGET + Duration::from_secs(30);
        let mut close_grace_deadline: Option<Instant> = None;
        loop {
            let mut shared = self.shared();
            shared.pump();
            if shared.queue.len() > MAX_BUFFERED_EVENTS {
                // Keep the earliest events (which hold startup errors) and drop
                // newer overflow during teardown.
                shared.queue.truncate(MAX_BUFFERED_EVENTS);
            }
            if shared.socket_closed {
                shared.drain_all_logs();
                shared.poll_host_processes_final();
                break;
            }
            if shared.closed.is_some() {
                let deadline = *close_grace_deadline
                    .get_or_insert_with(|| Instant::now() + Duration::from_secs(2));
                if Instant::now() >= deadline {
                    shared.drain_all_logs();
                    shared.poll_host_processes_final();
                    break;
                }
            } else if Instant::now() >= settle_deadline {
                shared.drain_all_logs();
                shared.poll_host_processes_final();
                break;
            }
            drop(shared);
            std::thread::sleep(Duration::from_millis(20));
        }
        on_progress(ShutdownProgress::Complete {
            total: self.shared().followers.len(),
            forced: 0,
        });
    }
}

/// Whether a closed error represents a failed start (including `health_wait`,
/// which runs after `StartupFinished` is emitted).
fn is_startup_failure(closed: &Closed) -> bool {
    closed
        .error
        .as_deref()
        .is_some_and(|error| error.contains(" did not start: "))
}

/// Build the session entry states reported in Process Results.
/// When the run itself failed to start, mark the output tab and any failed
/// host process tabs as failed so their output is surfaced after the TUI
/// closes. A post-startup workload crash leaves the output tab unmarked, and a
/// normal quit or Ctrl+C (`closed` without an error) marks neither failed.
fn session_entry_states(
    exits: &BTreeMap<String, SessionEntryState>,
    host_failures: &[(String, (String, Option<i32>))],
    startup_tab: Option<&str>,
    startup_finished: bool,
    closed: Option<&Closed>,
) -> Vec<(String, SessionEntryState)> {
    let mut entries = exits.clone();
    if let Some(closed) = closed {
        if closed.error.is_some() {
            if !startup_finished || is_startup_failure(closed) {
                if let Some(tab) = startup_tab {
                    let detail = closed
                        .code
                        .map_or_else(|| "failed".to_owned(), |code| format!("exit={code}"));
                    entries.insert(
                        tab.to_owned(),
                        SessionEntryState::Failed {
                            detail,
                            exit: closed.code,
                        },
                    );
                }
            }
            for (name, (detail, exit)) in host_failures {
                entries.insert(
                    name.clone(),
                    SessionEntryState::Failed {
                        detail: detail.clone(),
                        exit: *exit,
                    },
                );
            }
        }
    }
    entries.into_iter().collect()
}

/// How long a closed terminal may go unnoticed by the TUI's own loop.
const HANGUP_GRACE: Duration = Duration::from_secs(2);

/// Backstop for a closed terminal. The TUI notices a hangup itself and quits,
/// which stops and settles the run. If the hangup lands while crossterm is
/// inside its own read, crossterm retries the zero-byte read forever and the
/// loop never returns. Then this client exits: its death is the run's stop
/// (the supervisor settles it as owner-lost), as for any dead client.
fn hangup_watchdog(ending: Arc<AtomicBool>) {
    // Only a terminal hangs up; a pipe at EOF also polls POLLHUP.
    // SAFETY: isatty on this process's standard input.
    if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1 {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("effigy-tui-hangup".into())
        .spawn(move || {
            while !ending.load(Ordering::Acquire) {
                if stdin_hung_up() {
                    let deadline = Instant::now() + HANGUP_GRACE;
                    while Instant::now() < deadline {
                        if ending.load(Ordering::Acquire) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    // 128 + SIGHUP, the status of a client its terminal hung up.
                    std::process::exit(129);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
}

fn stdin_hung_up() -> bool {
    let mut input = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one initialized pollfd for this process's stdin; no wait.
    let ready = unsafe { libc::poll(&mut input, 1, 0) };
    ready > 0 && input.revents & (libc::POLLHUP | libc::POLLNVAL) != 0
}

/// The borrowed named environment this run left running, if any. A run only
/// ever borrows a named persistent environment: the pipeline marks an
/// environment borrowed only when it is not inline and its record is active
/// and persistent, so `borrowed` here already excludes owned runs and
/// inline environments with no named container to bring down.
fn borrowed_environment_name(environment: Option<&EnvironmentView>) -> Option<String> {
    let environment = environment?;
    (environment.ownership == "borrowed" && !environment.name.is_empty())
        .then(|| environment.name.clone())
}

/// Whether this exit followed a terminal hangup: the first routed signal
/// was SIGHUP, or a SIGHUP is still pending. The TUI's poll drains routed
/// signals as it runs, so the pending half alone would miss a hangup the
/// poll already consumed; `interrupted_by` keeps the first signal.
fn hung_up(interrupted_by: Option<i32>, received: &[i32]) -> bool {
    interrupted_by == Some(libc::SIGHUP) || received.contains(&libc::SIGHUP)
}

fn terminal_hung_up() -> bool {
    let received = task_engine::routed_signals()
        .iter()
        .map(|signal| signal.received)
        .collect::<Vec<_>>();
    hung_up(task_engine::interrupted_by(), &received)
}

/// Whether the operator may be asked at exit: prompting is allowed, both
/// streams are terminals, and the terminal did not hang up. This is the
/// same TTY gating as the container-shell exit prompt, plus the hangup
/// exclusion: a closed terminal has nobody to answer.
fn borrowed_exit_prompt_supported(
    stdin_is_tty: bool,
    stdout_is_tty: bool,
    prompt_allowed: bool,
    hung_up: bool,
) -> bool {
    prompt_allowed && stdin_is_tty && stdout_is_tty && !hung_up
}

/// Ask whether to bring the borrowed environment down now, defaulting to
/// leaving it running. Returns `None` without asking when prompting is not
/// supported here.
pub(in crate::runner) fn maybe_confirm_borrowed_environment_exit(
    environment_name: &str,
    hung_up: bool,
) -> Result<Option<bool>, RunnerError> {
    if !borrowed_exit_prompt_supported(
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
        crate::runner::interactive_prompt_allowed(false),
        hung_up,
    ) {
        return Ok(None);
    }

    effigy_ui::steps::prompt_terminal_stdio(|stdin, stdout| {
        confirm_borrowed_environment_exit_from_io(environment_name, stdin, stdout)
    })
    .map(Some)
}

/// Parse one exit-prompt answer: only an explicit `y`/`yes` brings the
/// environment down. Empty input, EOF, `n`/`no` and anything unrecognised
/// leave it running, so an ambiguous answer never tears a stack down.
fn parse_borrowed_exit_answer(line: &str) -> bool {
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

fn confirm_borrowed_environment_exit_from_io<R: BufRead, W: std::io::Write>(
    environment_name: &str,
    input: &mut R,
    output: &mut W,
) -> Result<bool, RunnerError> {
    output
        .write_all(
            format!(
                "Environment '{environment_name}' was borrowed (persistent) and is still \
                 running. Bring it down now? [y/N]: "
            )
            .as_bytes(),
        )
        .and_then(|()| output.flush())
        .map_err(|error| {
            RunnerError::task_invocation(format!(
                "failed to render interactive borrowed-environment exit prompt: {error}"
            ))
        })?;

    let mut line = String::new();
    input.read_line(&mut line).map_err(|error| {
        RunnerError::task_invocation(format!(
            "failed to read interactive borrowed-environment exit input: {error}"
        ))
    })?;
    Ok(parse_borrowed_exit_answer(&line))
}

fn borrowed_left_running_notice(environment_name: &str) -> String {
    format!(
        "environment '{environment_name}' was borrowed (persistent) and left running; \
         run 'effigy container {environment_name} down' to stop it"
    )
}

/// The exit output once the TUI has closed over a borrowed environment:
/// bring it down when the operator said yes, otherwise name the running
/// environment and the command that stops it. A failed bring-down is
/// reported in the output with the same notice rather than failing an
/// exit that already quit and settled cleanly. `prompt` and `bring_down`
/// are only called when they apply: never for an owned run, and `prompt`
/// never when `may_prompt` is false.
fn borrowed_exit_output(
    rendered: &str,
    borrowed: Option<&str>,
    may_prompt: bool,
    prompt: impl FnOnce(&str) -> Result<bool, RunnerError>,
    bring_down: impl FnOnce(&str) -> Result<String, RunnerError>,
) -> Result<String, RunnerError> {
    let Some(environment_name) = borrowed else {
        return Ok(rendered.to_owned());
    };
    if may_prompt && prompt(environment_name)? {
        return match bring_down(environment_name) {
            Ok(down_output) if !down_output.is_empty() => Ok(format!("{rendered}\n{down_output}")),
            Ok(_) => Ok(rendered.to_owned()),
            Err(error) => Ok(format!(
                "{rendered}\n[warn] failed to bring down borrowed environment \
                 '{environment_name}': {error}\n{}",
                borrowed_left_running_notice(environment_name)
            )),
        };
    }
    Ok(format!(
        "{rendered}\n{}",
        borrowed_left_running_notice(environment_name)
    ))
}

/// Runs the TUI over a started run until it closes.
/// The initial complete wait snapshot is in the admitted run's journal.
pub(in crate::runner) fn attach_tui(
    started: Started,
    addressed: &Addressed<'_>,
    repo_root: PathBuf,
    tabs: Vec<ManagedTab>,
    tab_order: Vec<String>,
    shells: Vec<ProcessSpec>,
) -> Result<Option<String>, RunnerError> {
    task_engine::install_client_router()?;
    let Started { client, run, root } = started;
    let mut followers = BTreeMap::new();
    let mut hosts = BTreeMap::new();
    let mut queue = VecDeque::new();
    for tab in &tabs {
        match &tab.source {
            TabSource::Output => {
                followers.insert(
                    tab.name.clone(),
                    Follower {
                        sequence: OUTPUT_SEQUENCE,
                        cursors: Default::default(),
                        ready_through: None,
                    },
                );
                queue.push_back(event(&tab.name, ProcessEventKind::Started, ""));
            }
            TabSource::HostProcess(host) => {
                let mut host = (**host).clone();
                host.wait_ledger = host.wait_ledger.for_parent(run);
                hosts.insert(tab.name.clone(), HostFollower::new(host));
            }
            TabSource::Workload | TabSource::Shell => {}
        }
    }
    let shared = Arc::new(Mutex::new(Shared {
        client,
        root,
        run,
        followers,
        hosts,
        queue,
        exits: BTreeMap::new(),
        styled_through: BTreeMap::new(),
        startup_finished: false,
        closed: None,
        socket_closed: false,
        stop: StopSender::new(),
    }));
    let shell_names = shells.iter().map(|shell| shell.name.clone()).collect();
    let ending = Arc::new(AtomicBool::new(false));
    let source = RunSource {
        shared: shared.clone(),
        shells: (!shells.is_empty())
            .then(|| ProcessSupervisor::spawn_progressively(repo_root.clone(), shells)),
        shell_names,
        sequence_focus: Mutex::new((Instant::now() - Duration::from_secs(1), None)),
        startup_tab: tabs
            .iter()
            .find(|tab| matches!(tab.source, TabSource::Output))
            .map(|tab| tab.name.clone()),
        ending: ending.clone(),
        wait_ledger: crate::runner::managed_wait::WaitLedger::run(&addressed.target.root, run),
    };
    hangup_watchdog(ending.clone());
    let session_tabs = tabs
        .iter()
        .map(|tab| SessionTab {
            name: tab.name.clone(),
            pty: tab.pty,
            shutdown_on_exit: tab.shutdown_on_exit,
        })
        .collect();
    // INT, TERM or HUP to the client ends the TUI, which stops the run; so
    // does its terminal closing (the TUI's own input wait sees the hangup).
    let poll = |_: &dyn SessionProcesses| -> Result<bool, String> {
        Ok(!task_engine::routed_signals().is_empty()
            || shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .closed
                .is_some())
    };
    // Hide existing progress before the TUI draws, then retire it before
    // shutdown takes ownership of the status area.
    let terminal = effigy_ui::steps::suspend_terminal();
    let retire = |_: &dyn SessionProcesses| -> Result<(), String> {
        terminal.retire_running();
        Ok(())
    };
    let none = |_: &dyn SessionProcesses| -> Result<(), String> { Ok(()) };
    let control = MultiProcessTuiControl {
        poll: &poll,
        before_shutdown: &retire,
        after_shutdown: &none,
    };
    let rendered = run_multiprocess_tui_with_source(
        Box::new(source),
        session_tabs,
        tab_order,
        MultiProcessTuiOptions::default(),
        Some(&control),
    );
    drop(terminal);
    let tui_rendered_ok = rendered.is_ok();
    ending.store(true, Ordering::Release);
    let closed = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .closed
        .take();
    if let Err(error) = rendered {
        // The run is already stopping or stopped through the source's
        // shutdown; report the terminal failure after its outcome.
        // The terminal may be gone (client death): never panic writing.
        let _ = writeln!(std::io::stderr(), "warning: managed TUI: {error}");
    }
    let logs_command = addressed.logs_command();
    match closed
        .map(|closed| closed.with_logs_command(&logs_command))
        .and_then(Closed::into_error)
    {
        Some(error) => Err(error),
        None => {
            let status = super::control::status_view(addressed);
            let rendered_text = super::control::render(&status);
            // Only a normal operator quit asks about a borrowed
            // environment: a fatal TUI error already reported itself
            // above, and a hangup has nobody to answer (it still gets
            // the leave-running notice, without a prompt).
            if !tui_rendered_ok {
                return Ok(Some(rendered_text));
            }
            let borrowed = borrowed_environment_name(status.environment.as_ref());
            let hung_up = terminal_hung_up();
            let may_prompt = borrowed_exit_prompt_supported(
                std::io::stdin().is_terminal(),
                std::io::stdout().is_terminal(),
                crate::runner::interactive_prompt_allowed(false),
                hung_up,
            );
            let down_repo_root = repo_root.clone();
            borrowed_exit_output(
                &rendered_text,
                borrowed.as_deref(),
                may_prompt,
                |environment_name| {
                    Ok(
                        maybe_confirm_borrowed_environment_exit(environment_name, hung_up)?
                            .unwrap_or(false),
                    )
                },
                |environment_name| {
                    crate::runner::container_command::run_container_down_command(
                        Some(down_repo_root.clone()),
                        Some(environment_name),
                        false,
                        false,
                        None,
                        false,
                    )
                },
            )
            .map(Some)
        }
    }
}

#[cfg(test)]
mod style_coverage_tests {
    use super::{accept_style, readable_bytes};

    #[test]
    fn committed_bytes_wait_for_live_style_before_plain_following() {
        let mut through = 0;
        let mut cursor = 0;
        // The producer commits bytes before the engine publishes its event.
        assert_eq!(readable_bytes(Some(0), cursor), 0);
        assert!(accept_style(&mut through, cursor, 0, 5));
        // The engine publishes the watermark only after the style event.
        assert_eq!(readable_bytes(Some(5), cursor), 5);
        cursor += 5;
        assert_eq!(through, cursor); // the plain follower suppresses these bytes
        assert_eq!(readable_bytes(Some(5), cursor), 0);
        // A missing style event is recovered as plain at the next watermark.
        assert_eq!(readable_bytes(Some(9), cursor), 4);
    }

    #[test]
    fn evicted_prefix_falls_back_to_plain_log_before_styles_resume() {
        let mut through = 0;
        assert!(!accept_style(&mut through, 0, 4, 8));
        assert_eq!(through, 0);
        // The follower delivers the missing canonical bytes through offset 8.
        assert!(accept_style(&mut through, 8, 8, 12));
        assert_eq!(through, 12);
        assert!(!accept_style(&mut through, 8, 4, 8));
    }
}

#[cfg(test)]
mod host_status_event_tests {
    use super::*;

    /// A published wait is shown in the tab bar and the pinned banner, so the
    /// build log gets no line for it, however often it is re-announced
    /// (effigy#1407).
    #[test]
    fn a_wait_is_not_injected_into_the_tui_log() {
        let waiting = HostStatus::Waiting("waiting for GET / -> 200 (12s)".to_owned());
        assert_eq!(host_status_event("api", &waiting), None);
    }

    /// Lifecycle transitions still reach the tab's log as before.
    #[test]
    fn lifecycle_statuses_still_reach_the_tab_log() {
        assert_eq!(
            host_status_event("api", &HostStatus::Ready("https://api.test".to_owned())),
            Some(ProcessEvent {
                process: "api".to_owned(),
                kind: ProcessEventKind::Stdout,
                payload: "[effigy] ready on https://api.test".to_owned(),
                chunk: None,
            })
        );
        assert_eq!(
            host_status_event(
                "api",
                &HostStatus::NotStarted("not started — db failed".to_owned())
            )
            .map(|event| event.payload),
            Some("[effigy] not started — db failed".to_owned())
        );
        for (status, payload) in [
            (HostStatus::Failed, "[effigy] failed"),
            (HostStatus::Stopped, "[effigy] stopped"),
            (HostStatus::Restarting, "[effigy] restarting"),
            (HostStatus::Stopping, "[effigy] stopping"),
            (HostStatus::Exited(0), "[effigy] exited 0"),
            (HostStatus::Exited(2), "[effigy] exited 2"),
        ] {
            assert_eq!(
                host_status_event("api", &status).map(|event| event.payload),
                Some(payload.to_owned()),
                "{status:?}"
            );
        }
    }
}

#[cfg(test)]
mod borrowed_exit_tests {
    use super::super::control::EnvironmentView;
    use super::{
        borrowed_environment_name, borrowed_exit_output, borrowed_exit_prompt_supported,
        confirm_borrowed_environment_exit_from_io, hung_up, parse_borrowed_exit_answer,
    };
    use crate::runner::error::RunnerError;
    use std::io::Cursor;

    fn environment(name: &str, ownership: &'static str) -> EnvironmentView {
        EnvironmentView {
            name: name.to_owned(),
            ownership,
            state: "left running",
        }
    }

    #[test]
    fn prompt_parsing_accepts_only_explicit_yes() {
        for answer in ["y\n", "yes\n", "Y\n", "YES\n", "  yes  \n"] {
            assert!(parse_borrowed_exit_answer(answer), "{answer:?}");
        }
        // Empty, EOF, an explicit no and an ambiguous answer all leave the
        // environment running: the default is No.
        for answer in ["\n", "", "n\n", "no\n", "No\n", "maybe\n"] {
            assert!(!parse_borrowed_exit_answer(answer), "{answer:?}");
        }
    }

    #[test]
    fn prompt_from_io_defaults_to_no_on_empty_and_eof() {
        for (input, expected) in [
            (Cursor::new(b"y\n".as_slice()), true),
            (Cursor::new(b"yes\n".as_slice()), true),
            (Cursor::new(b"\n".as_slice()), false),
            (Cursor::new(b"".as_slice()), false),
            (Cursor::new(b"n\n".as_slice()), false),
        ] {
            let mut output = Vec::new();
            let mut input = input;
            let confirmed =
                confirm_borrowed_environment_exit_from_io("web", &mut input, &mut output)
                    .expect("prompt reading");
            assert_eq!(confirmed, expected);
            let rendered = String::from_utf8(output).expect("utf8 prompt");
            assert_eq!(
                rendered,
                "Environment 'web' was borrowed (persistent) and is still running. \
                 Bring it down now? [y/N]: "
            );
        }
    }

    #[test]
    fn prompt_support_requires_allowed_tty_io_without_hangup() {
        assert!(borrowed_exit_prompt_supported(true, true, true, false));
        assert!(!borrowed_exit_prompt_supported(true, true, false, false));
        assert!(!borrowed_exit_prompt_supported(false, true, true, false));
        assert!(!borrowed_exit_prompt_supported(true, false, true, false));
        assert!(!borrowed_exit_prompt_supported(true, true, true, true));
    }

    #[test]
    fn hangup_is_the_first_signal_or_a_pending_sighup() {
        assert!(hung_up(Some(libc::SIGHUP), &[]));
        assert!(hung_up(Some(libc::SIGINT), &[libc::SIGHUP]));
        assert!(hung_up(None, &[libc::SIGINT, libc::SIGHUP]));
        assert!(!hung_up(Some(libc::SIGINT), &[libc::SIGINT]));
        assert!(!hung_up(None, &[]));
    }

    #[test]
    fn owned_environments_are_never_borrowed_candidates() {
        assert_eq!(
            borrowed_environment_name(Some(&environment("web", "owned"))),
            None
        );
        assert_eq!(borrowed_environment_name(None), None);
        assert_eq!(
            borrowed_environment_name(Some(&environment("", "borrowed"))),
            None
        );
        assert_eq!(
            borrowed_environment_name(Some(&environment("web", "borrowed"))).as_deref(),
            Some("web")
        );
    }

    #[test]
    fn owned_exit_output_is_unchanged_and_never_prompts() {
        let output = borrowed_exit_output(
            "status",
            None,
            true,
            |_| panic!("an owned run must not prompt"),
            |_| panic!("an owned run must not be brought down"),
        )
        .expect("owned exit");
        assert_eq!(output, "status");
    }

    #[test]
    fn non_interactive_exit_leaves_the_borrowed_notice_without_prompting() {
        let output = borrowed_exit_output(
            "status",
            Some("web"),
            false,
            |_| panic!("a non-interactive run must not prompt"),
            |_| panic!("a non-interactive run must not be brought down"),
        )
        .expect("non-interactive exit must not block");
        assert_eq!(
            output,
            "status\nenvironment 'web' was borrowed (persistent) and left running; \
             run 'effigy container web down' to stop it"
        );
    }

    #[test]
    fn declined_prompt_leaves_the_borrowed_notice() {
        let output = borrowed_exit_output(
            "status",
            Some("web"),
            true,
            |name| {
                assert_eq!(name, "web");
                Ok(false)
            },
            |_| panic!("a declined prompt must not be brought down"),
        )
        .expect("declined exit");
        assert!(output.contains("environment 'web' was borrowed (persistent) and left running"));
        assert!(output.contains("run 'effigy container web down' to stop it"));
    }

    #[test]
    fn accepted_prompt_includes_the_down_output() {
        let output = borrowed_exit_output(
            "status",
            Some("web"),
            true,
            |_| Ok(true),
            |name| {
                assert_eq!(name, "web");
                Ok("container `web` stopped".to_owned())
            },
        )
        .expect("accepted exit");
        assert_eq!(output, "status\ncontainer `web` stopped");
    }

    #[test]
    fn a_failed_bring_down_warns_and_leaves_the_notice() {
        let output = borrowed_exit_output(
            "status",
            Some("web"),
            true,
            |_| Ok(true),
            |_| Err(RunnerError::task_invocation("compose refused")),
        )
        .expect("a failed bring-down reports in the exit output");
        assert!(output.contains("[warn] failed to bring down borrowed environment 'web'"));
        assert!(output.contains("compose refused"));
        assert!(output.contains("environment 'web' was borrowed (persistent) and left running"));
    }
}

#[cfg(test)]
mod startup_failure_summary_tests {
    use super::super::client::Closed;
    use super::session_entry_states;
    use effigy_tui::multiprocess::SessionEntryState;
    use std::collections::BTreeMap;

    #[test]
    fn failed_start_marks_output_tab_and_failed_host_process() {
        let mut exits = BTreeMap::new();
        exits.insert(
            "worker".to_owned(),
            SessionEntryState::Stopped {
                detail: "signal=15".to_owned(),
            },
        );
        let host_failures = vec![("api".to_owned(), ("failed".to_owned(), None))];
        let closed = Closed {
            error: Some(
                "managed task `dev` (profile `default`) did not start: `up` exited 1".to_owned(),
            ),
            code: Some(1),
        };

        let states: BTreeMap<String, SessionEntryState> = session_entry_states(
            &exits,
            &host_failures,
            Some("lifecycle"),
            false,
            Some(&closed),
        )
        .into_iter()
        .collect();

        assert_eq!(
            states.get("lifecycle"),
            Some(&SessionEntryState::Failed {
                detail: "exit=1".to_owned(),
                exit: Some(1),
            })
        );
        assert_eq!(
            states.get("api"),
            Some(&SessionEntryState::Failed {
                detail: "failed".to_owned(),
                exit: None,
            })
        );
        assert_eq!(
            states.get("worker"),
            Some(&SessionEntryState::Stopped {
                detail: "signal=15".to_owned(),
            })
        );
    }

    #[test]
    fn operator_quit_marks_neither_output_tab_nor_host_process_failed() {
        let mut exits = BTreeMap::new();
        exits.insert(
            "worker".to_owned(),
            SessionEntryState::Stopped {
                detail: "signal=15".to_owned(),
            },
        );
        let host_failures = vec![("api".to_owned(), ("exit=1".to_owned(), Some(1)))];
        let clean_close = Closed {
            error: None,
            code: None,
        };

        for closed in [None, Some(&clean_close)] {
            let states: BTreeMap<String, SessionEntryState> =
                session_entry_states(&exits, &host_failures, Some("lifecycle"), true, closed)
                    .into_iter()
                    .collect();
            assert!(!states.contains_key("lifecycle"));
            assert!(!states.contains_key("api"));
            assert!(states
                .values()
                .all(|state| !matches!(state, SessionEntryState::Failed { .. })));
        }
    }

    #[test]
    fn post_startup_workload_crash_does_not_mark_output_tab_failed() {
        let mut exits = BTreeMap::new();
        exits.insert(
            "api".to_owned(),
            SessionEntryState::Failed {
                detail: "exit=1".to_owned(),
                exit: Some(1),
            },
        );
        let closed = Closed {
            error: Some("managed task `dev` (profile `default`) exited non-zero: api".to_owned()),
            code: Some(1),
        };

        let states: BTreeMap<String, SessionEntryState> =
            session_entry_states(&exits, &[], Some("lifecycle"), true, Some(&closed))
                .into_iter()
                .collect();
        assert!(
            !states.contains_key("lifecycle"),
            "output tab should not be marked failed for a post-startup workload crash"
        );
        assert!(matches!(
            states.get("api"),
            Some(SessionEntryState::Failed { .. })
        ));

        // A `health_wait` failure occurs after `StartupFinished` but carries
        // ` did not start: `, so it still marks the output tab failed.
        let health_closed = Closed {
            error: Some(
                "managed task `dev` (profile `default`) did not start: route not ready".to_owned(),
            ),
            code: None,
        };
        let health_states: BTreeMap<String, SessionEntryState> =
            session_entry_states(&exits, &[], Some("lifecycle"), true, Some(&health_closed))
                .into_iter()
                .collect();
        assert!(matches!(
            health_states.get("lifecycle"),
            Some(SessionEntryState::Failed { .. })
        ));
    }

    #[test]
    fn drain_follower_logs_reads_bytes_written_after_last_output_ready() {
        use super::{drain_follower_logs, Follower};
        use effigy_kernel::custody::Stream;
        use effigy_kernel::observe::{Evidence, Observed};
        use effigy_kernel::run::LogRead;
        use std::collections::VecDeque;

        let initial = b"[environment] starting\n";
        let trailing = b"[error] late failure\n  Next: fix it\n";
        let mut full = Vec::from(initial.as_slice());
        full.extend_from_slice(trailing.as_slice());

        let mut followers = BTreeMap::from([(
            "api".to_owned(),
            Follower {
                sequence: 1,
                cursors: Default::default(),
                // Simulate missing `OutputReady` for the trailing bytes.
                ready_through: Some(initial.len() as u64),
            },
        )]);
        let styled_through = BTreeMap::from([("api".to_owned(), initial.len() as u64)]);
        let mut queue = VecDeque::new();

        drain_follower_logs(
            &mut followers,
            &styled_through,
            &mut queue,
            |_seq, stream, offset, max| {
                let data = match stream {
                    Stream::Stdout => full.as_slice(),
                    Stream::Stderr => &[],
                };
                let start = (offset as usize).min(data.len());
                let end = (start + max).min(data.len());
                Observed::Verified(
                    LogRead {
                        from: offset,
                        bytes: data[start..end].to_vec(),
                        end: data.len() as u64,
                        truncated: false,
                    },
                    Evidence::new("test-log".to_owned(), None).expect("evidence"),
                )
            },
        );

        let texts: String = queue
            .iter()
            .filter_map(|event| {
                serde_json::from_str::<effigy_core::terminal_text::StyledChunk>(&event.payload).ok()
            })
            .flat_map(|chunk| chunk.spans.into_iter().map(|span| span.text))
            .collect();
        assert_eq!(texts, String::from_utf8_lossy(trailing));
    }

    #[test]
    fn logs_command_suffix_preserves_exit_code() {
        let error = Closed {
            error: Some("startup failed".to_owned()),
            code: Some(7),
        }
        .with_logs_command("effigy dev logs --profile admin")
        .into_error()
        .expect("error");

        match error {
            crate::runner::error::RunnerError::RunControl { code, detail, .. } => {
                assert_eq!(code, 7);
                assert!(detail.contains("startup failed"));
                assert!(detail
                    .ends_with("next: run `effigy dev logs --profile admin` for the full log"));
            }
            other => panic!("expected RunControl preserving exit code, got {other}"),
        }
    }
}
