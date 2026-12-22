//! The environment's host processes as a managed session sees them
//! (effigy#322).
//!
//! A managed run bound to an environment shows the environment's
//! `[[containers.<env>.host_processes]]` entries beside its workloads: one tab
//! per process with a status line and its live log. The processes are
//! environment-owned kernel runs started by the environment's `up` (contract
//! 052 §10.2), so this module owns only what a front end needs:
//!
//! - where the supervisor writes the process's output
//!   ([`crate::runner::host_process::host_process_log_path`]) and, for a
//!   listener, the old reader path for an already-running older supervisor;
//! - the status line, derived from the owner journal and a generation-bound
//!   lifecycle observation, never child log text or a process-tree scrape;
//! - the shared output cursor, a bounded incremental reader for the log file, shared by the
//!   TUI tabs and the `--headless` front end so both show the same lines.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::runner::host_process::{HostLifecycleStatus, HostPaneIdentity, HostPaneObservation};
use effigy_containers::{EffectiveContainerPolicy, HostProcessRestart};
use effigy_core::managed_waits::{EntryPhase, EntryState};
use effigy_kernel::custody::{FileIdentity, MergedLog, PlainLog, PlainRead};
use effigy_kernel::run::LogRead;

use super::output::{pane_color, Cursor, Output, READ_MAX};
/// How often a front end reads the host owner's lifecycle observation.
const LISTENER_POLL: Duration = Duration::from_millis(250);
/// The bytes an attach reads back from the end of a log it did not start.
const ATTACH_TAIL: u64 = 8 * 1024;
/// A writer mid-commit reports `WouldBlock`; a capture waits that out briefly.
const CAPTURE_RETRY: Duration = Duration::from_millis(10);
const CAPTURE_ATTEMPTS: u32 = 10;

/// Where a host process's followed log starts reading (effigy#1405). The
/// canonical log is append-only across runs, so a fresh bring-up must not
/// start at byte zero, or every prior run's output replays into its tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runner) enum HostStart {
    /// A bring-up that starts this process reads from the log's committed end
    /// as it stood before the run's supervisor started. `None` when no
    /// canonical log existed yet: the run creates it, and it reads from zero.
    Fresh(Option<PlainLog>),
    /// An attach to a log this session did not start: its bounded recent
    /// tail, aligned to a line boundary.
    Attach,
}

impl Default for HostStart {
    /// A follower built without a pre-run capture attaches to the live tail.
    fn default() -> Self {
        Self::Attach
    }
}

impl HostStart {
    /// Captures the log's committed end. Callers take this before the run
    /// starts, because the run's own output is what follows it.
    fn capture(path: &Path) -> Self {
        for _ in 0..CAPTURE_ATTEMPTS {
            match MergedLog::identity(path) {
                Ok(log) => return Self::Fresh(Some(log)),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(CAPTURE_RETRY)
                }
                Err(_) => break,
            }
        }
        Self::Fresh(None)
    }
}

/// Where an attach starts reading: the first complete line inside the last
/// [`ATTACH_TAIL`] bytes, so a log of days of history shows only its recent
/// lines. `window` holds the bytes from `from` (see [`attach_tail_start`]).
fn attach_offset(from: u64, window: &[u8]) -> u64 {
    if from == 0 {
        return 0;
    }
    match window.iter().position(|byte| *byte == b'\n') {
        Some(newline) => from + newline as u64 + 1,
        None => from + window.len() as u64,
    }
}

/// Where the bounded tail of a log with `length` committed bytes begins.
fn attach_tail_start(length: u64) -> u64 {
    length.saturating_sub(ATTACH_TAIL)
}

/// One environment host process, as a tab and as a followed log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct HostProcessTab {
    pub(in crate::runner) name: String,
    pub(in crate::runner) identity: Option<HostPaneIdentity>,
    pub(in crate::runner) log: PathBuf,
    /// Where this tab's reading starts: a bring-up's pre-run capture.
    pub(in crate::runner) start: HostStart,
    /// The legacy reader path; new owners publish lifecycle observations in the journal.
    pub(in crate::runner) listener_state: Option<PathBuf>,
    pub(in crate::runner) restart: HostProcessRestart,
    pub(in crate::runner) restart_delay_ms: u64,
    /// The activation observations for this environment. Attached clients bind
    /// this reader to their exact parent run before polling it.
    pub(in crate::runner) wait_ledger: crate::runner::managed_wait::WaitLedger,
}

impl HostProcessTab {
    /// Every declared host process of `policy`, in declaration order.
    pub(in crate::runner) fn for_environment(
        repo_root: &Path,
        policy: &EffectiveContainerPolicy,
    ) -> Vec<Self> {
        policy
            .host_processes
            .iter()
            .map(|process| {
                // Captured here, before the session's run starts this process.
                let log = crate::runner::host_process::host_process_log_path(
                    repo_root,
                    policy,
                    &process.name,
                );
                Self {
                    name: process.name.clone(),
                    identity: HostPaneIdentity::new(repo_root, policy, &process.name),
                    start: HostStart::capture(&log),
                    log,
                    listener_state: process.listener.as_ref().map(|_| {
                        crate::runner::host_process::host_process_listener_state_path(
                            repo_root,
                            policy,
                            &process.name,
                        )
                    }),
                    restart: process.restart,
                    restart_delay_ms: process.restart_delay_ms,
                    wait_ledger: crate::runner::managed_wait::WaitLedger::environment(
                        repo_root,
                        &policy.name,
                    ),
                }
            })
            .collect()
    }

    /// Whether the declared restart policy replaces this process after it
    /// exits with `code`.
    fn restarts_after(&self, code: i32) -> bool {
        match self.restart {
            HostProcessRestart::Always => true,
            HostProcessRestart::OnFailure => code != 0,
            HostProcessRestart::Never => false,
        }
    }
}

/// What a host process's status line says, in the session's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) enum HostStatus {
    /// The supervisor has not reported a generation yet.
    Starting,
    LogReplaced,
    LogUnavailable,
    LogTruncated,
    /// A generation is running; a listener that is not serving yet waits here.
    Running,
    Unavailable,
    Failed,
    Stopped,
    Stopping,
    /// A listener reported its route: its live URL.
    Ready(String),
    /// The last generation exited and the restart policy replaces it.
    Restarting,
    /// The last generation exited and nothing replaces it.
    Exited(i32),
    /// The bring-up has not started this process yet, and names what it waits
    /// for.
    Waiting(String),
    /// A prerequisite failed, so this process never started.
    NotStarted(String),
}

impl HostStatus {
    /// Whether this status is evidence that a process actually started. A
    /// missing wait record is no evidence either way, so only a supervisor's
    /// own report or a settled record may announce a start (effigy#458).
    fn reports_a_start(&self) -> bool {
        matches!(
            self,
            Self::Running | Self::Ready(_) | Self::Restarting | Self::Exited(_)
        )
    }

    /// The line a tab or the headless front end shows for this status.
    pub(in crate::runner) fn line(&self) -> String {
        match self {
            Self::Starting => "starting".to_owned(),
            Self::LogUnavailable => "output unavailable: canonical provenance is missing or changed; restart the host owner, then reopen this follower".to_owned(),
            Self::LogReplaced => "output log replaced; reopened at byte zero (reopen older attached followers)".to_owned(),
            Self::LogTruncated => "output follow stopped: invalid text or line buffer exceeded; inspect the canonical log before reopening".to_owned(),
            Self::Running => "running".to_owned(),
            Self::Unavailable => "unavailable: no current ready owner generation".to_owned(),
            Self::Failed => "failed".to_owned(),
            Self::Stopped => "stopped".to_owned(),
            Self::Stopping => "stopping".to_owned(),
            Self::Ready(url) => format!("ready on {url}"),
            Self::Restarting => "restarting".to_owned(),
            Self::Exited(code) => format!("exited {code}"),
            Self::Waiting(what) => what.clone(),
            Self::NotStarted(what) => what.clone(),
        }
    }
}

/// Map a host process's published wait and observed status to a failure
/// summary. Exits caused by stop signals (`128 + signal` for HUP/INT/KILL/TERM)
/// during teardown are not reported as failures.
pub(in crate::runner) fn host_failed_detail(
    wait: Option<&EntryState>,
    status: &HostStatus,
) -> Option<(String, Option<i32>)> {
    if wait.is_some_and(|state| state.phase == EntryPhase::Failed) {
        return Some(("failed".to_owned(), None));
    }
    match status {
        HostStatus::Failed => Some(("failed".to_owned(), None)),
        HostStatus::Exited(code)
            if *code != 0 && !(*code > 128 && effigy_process::interrupted_signal(*code - 128)) =>
        {
            Some((format!("exit={code}"), Some(*code)))
        }
        _ => None,
    }
}

/// Only typed owner/journal observations can change a pane's status.
fn observed_status(tab: &HostProcessTab, view: &HostPaneObservation) -> HostStatus {
    use effigy_kernel::run::Phase;
    if matches!(view.lifecycle, Some((HostLifecycleStatus::Failed, _))) {
        return HostStatus::Failed;
    }
    if view.phase == Phase::Closed {
        return view
            .exit
            .map(HostStatus::Exited)
            .unwrap_or(HostStatus::Stopped);
    }
    if view.phase == Phase::Stopping {
        return HostStatus::Stopping;
    }
    if !view.live {
        return HostStatus::Unavailable;
    }
    if let Some(code) = view.exit {
        return if tab.restarts_after(code) {
            HostStatus::Restarting
        } else {
            HostStatus::Exited(code)
        };
    }
    if let Some((status, url)) = &view.lifecycle {
        match status {
            HostLifecycleStatus::Ready => {
                return url
                    .clone()
                    .map(HostStatus::Ready)
                    .unwrap_or(HostStatus::Unavailable)
            }
            HostLifecycleStatus::Unavailable | HostLifecycleStatus::OwnerGone => {
                return HostStatus::Unavailable
            }
            HostLifecycleStatus::Failed => return HostStatus::Failed,
            HostLifecycleStatus::Stopped => return HostStatus::Stopped,
            HostLifecycleStatus::Starting => return HostStatus::Starting,
            HostLifecycleStatus::Running => return HostStatus::Running,
        }
    }
    if matches!(view.phase, Phase::Admitted | Phase::Starting) {
        HostStatus::Starting
    } else {
        HostStatus::Running
    }
}

/// The entry phase (and any detail) an observed post-startup status maps
/// to for its tab (effigy#1413). Bring-up waits and log-follow notices are
/// not live states: the wait ledger owns the first, and the second never
/// becomes the stored status.
fn live_entry_phase(status: &HostStatus) -> Option<(EntryPhase, Option<String>)> {
    Some(match status {
        HostStatus::Ready(_) => (EntryPhase::Ready, None),
        HostStatus::Running => (EntryPhase::Running, None),
        HostStatus::Starting | HostStatus::Restarting | HostStatus::Stopping => {
            (EntryPhase::Starting, None)
        }
        HostStatus::Failed => (EntryPhase::Failed, None),
        HostStatus::Exited(code) => (EntryPhase::Exited, Some(code.to_string())),
        HostStatus::Stopped | HostStatus::Unavailable => (EntryPhase::Exited, None),
        HostStatus::Waiting(_)
        | HostStatus::NotStarted(_)
        | HostStatus::LogReplaced
        | HostStatus::LogUnavailable
        | HostStatus::LogTruncated => return None,
    })
}

/// One host process's followed log and status, as a front end renders it.
#[derive(Debug)]
pub(in crate::runner) struct HostFollower {
    pub(in crate::runner) tab: HostProcessTab,
    tail: Cursor,
    /// The canonical file this follower last read. A replacement is a new
    /// identity, and the canonical reader cuts over to byte zero for it.
    identity: Option<FileIdentity>,
    /// Whether the reading position is settled. A fresh capture settles at
    /// construction; an attach settles at its first read.
    positioned: bool,
    status: HostStatus,
    announced: bool,
    log_refused: bool,
    /// Whether the tab has been told this process exists, so its startup
    /// projection stops waiting for it.
    started: bool,
    next_poll: std::time::Instant,
    /// The bring-up's published wait, while it holds this process.
    wait: Option<EntryState>,
    /// Whether this process has been observed at all: one of its own published
    /// wait records, a settled launch or a typed owner observation. Before
    /// the first observation the tab reports no status, so no front end claims
    /// a process is starting while the bring-up has not reached it
    /// (effigy#458).
    evidence: bool,
    /// Whether the owner journal has ever yielded a typed observation. The
    /// no-observation default ([`HostStatus::Unavailable`]) must not read as
    /// an observed unavailable owner (effigy#1413).
    observed: bool,
    /// When the current status was first observed, so a synthesized entry
    /// state carries its own elapsed time.
    status_since: std::time::Instant,
}

impl HostFollower {
    pub(in crate::runner) fn new(tab: HostProcessTab) -> Self {
        let (identity, offset, positioned) = match tab.start {
            HostStart::Fresh(Some(log)) => (Some(log.identity), log.length, true),
            HostStart::Fresh(None) => (None, 0, true),
            HostStart::Attach => (None, 0, false),
        };
        let mut tail = Cursor::default();
        tail.offset = offset;
        Self {
            tab,
            tail,
            identity,
            positioned,
            status: HostStatus::Starting,
            announced: false,
            log_refused: false,
            started: false,
            next_poll: std::time::Instant::now(),
            wait: None,
            evidence: false,
            observed: false,
            status_since: std::time::Instant::now(),
        }
    }

    /// Marks this host process as announced to the session. `true` when it
    /// already was.
    pub(in crate::runner) fn announce_started(&mut self) -> bool {
        std::mem::replace(&mut self.started, true)
    }

    /// Whether this process may be announced as started. It needs evidence
    /// that it did start — the supervisor's own report, or a published record
    /// the planner settled after launching it. A missing record, including the
    /// window before an activation publishes its observation, is no evidence, so a tab
    /// never claims a process ran because its wait is not visible yet
    /// (effigy#458).
    pub(in crate::runner) fn may_announce_started(&self) -> bool {
        self.wait_state().is_none() && (self.wait.is_some() || self.status.reports_a_start())
    }

    /// The wait the bring-up published for this process, if it still holds
    /// it: the dependency and its phase, the listener's own probe, or the
    /// prerequisite that failed.
    pub(in crate::runner) fn wait_state(&self) -> Option<&EntryState> {
        self.wait.as_ref().filter(|state| {
            matches!(
                state.phase,
                EntryPhase::Waiting
                    | EntryPhase::Starting
                    | EntryPhase::NotStarted
                    | EntryPhase::Failed
            )
        })
    }

    /// The entry state this process's observed status maps to, once it has
    /// started and no bring-up wait holds its tab (effigy#1413). A tab whose
    /// process later fails, exits, stops or restarts follows that transition
    /// instead of keeping its first running glyph. `None` before the start
    /// was announced, while a published wait is authoritative, and for a
    /// no-observation `Unavailable` default that no owner observation backs.
    pub(in crate::runner) fn live_entry_state(&self, entry: &str) -> Option<EntryState> {
        if !self.started || self.wait_state().is_some() {
            return None;
        }
        if matches!(self.status, HostStatus::Unavailable) && !self.observed {
            return None;
        }
        let (phase, detail) = live_entry_phase(&self.status)?;
        Some(EntryState {
            entry: entry.to_owned(),
            phase,
            waiting_on: None,
            not_started_because: None,
            detail,
            elapsed_ms: self.status_since.elapsed().as_millis() as u64,
        })
    }

    /// This follower's status line, and whether it changed since the last
    /// call. The first observed state reports; no record is not a start.
    fn take_status_change(&mut self, now: std::time::Instant) -> Option<HostStatus> {
        if now < self.next_poll {
            return None;
        }
        self.next_poll = now + LISTENER_POLL;
        let previous = self.wait.take();
        self.wait = self.tab.wait_ledger.read(&self.tab.name);
        self.evidence |= self.wait.is_some();
        // A wait that is still the same wait keeps its announced status. Its
        // elapsed time ticks every poll, so re-rendering its line would read
        // as a new transition each second (effigy#1407).
        let unchanged_wait = matches!(self.status, HostStatus::Waiting(_))
            && previous
                .as_ref()
                .zip(self.wait.as_ref())
                .is_some_and(|(before, current)| before.means_the_same_wait(current));
        let waiting = if unchanged_wait {
            Some(self.status.clone())
        } else {
            self.wait.as_ref().and_then(|state| match state.phase {
                EntryPhase::NotStarted | EntryPhase::Failed => {
                    Some(HostStatus::NotStarted(state.status_line()))
                }
                _ if state.waiting_on.is_some() => Some(HostStatus::Waiting(state.status_line())),
                _ => None,
            })
        };
        let observed = if waiting.is_none() {
            let view = self
                .tab
                .identity
                .as_ref()
                .and_then(|identity| identity.read(self.tab.listener_state.as_deref()));
            self.evidence |= view.is_some();
            self.observed |= view.is_some();
            view
        } else {
            None
        };
        let status = waiting.unwrap_or_else(|| {
            observed
                .map(|view| observed_status(&self.tab, &view))
                .unwrap_or(HostStatus::Unavailable)
        });
        let changed = status != self.status;
        if changed {
            self.status_since = now;
        }
        self.status = status;
        if !self.evidence || (self.announced && !changed) {
            return None;
        }
        self.announced = true;
        Some(self.status.clone())
    }

    /// Final unthrottled status and log drain after the run closes, so a host
    /// failure state and trailing output bytes reach the summary.
    pub(in crate::runner) fn poll_final(&mut self) -> Vec<HostPoll> {
        const MAX_FINAL_CHUNKS: usize = 64;
        self.next_poll = std::time::Instant::now();
        let mut polls = Vec::new();
        for _ in 0..MAX_FINAL_CHUNKS {
            let poll = self.poll();
            let empty = poll.statuses.is_empty() && poll.styled.is_empty() && poll.lines.is_empty();
            if !empty {
                polls.push(poll);
            }
            if empty {
                break;
            }
        }
        polls
    }

    /// Failure summary `(detail, exit_code)` when this host process failed.
    /// Exits caused by stop signals (128 + HUP/INT/KILL/TERM) during teardown
    /// are not reported as failures.
    pub(in crate::runner) fn failed_detail(&self) -> Option<(String, Option<i32>)> {
        host_failed_detail(self.wait.as_ref(), &self.status)
    }

    /// New complete log lines, each with the status it reports (if any), and
    /// the status changes the owner observation announced.
    pub(in crate::runner) fn poll(&mut self) -> HostPoll {
        let now = std::time::Instant::now();
        let mut poll = HostPoll::default();
        if let Some(status) = self.take_status_change(now) {
            poll.statuses.push(status);
        }
        let (mut output, chunk) = match self.read_log() {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return poll,
            Err(_) => {
                if !self.evidence || self.wait_state().is_some() {
                    return poll;
                }
                if !self.log_refused {
                    poll.statuses.push(HostStatus::LogUnavailable);
                }
                self.log_refused = true;
                return poll;
            }
        };
        if std::mem::take(&mut self.log_refused) {
            poll.statuses.push(self.status.clone());
        }
        let finish = matches!(
            self.status,
            HostStatus::Exited(_) | HostStatus::Stopped | HostStatus::Failed
        ) && output.caught_up;
        poll.lines = self.tail.lines(&mut output, finish);
        if !output.text.is_empty() {
            poll.styled.push(chunk);
        }
        if output.replaced {
            poll.statuses.push(HostStatus::LogReplaced);
        }
        if output.failed {
            poll.statuses.push(HostStatus::LogTruncated);
        }
        poll
    }

    /// Reads the next canonical bytes from this follower's position. The
    /// canonical reader owns identity and replacement; no raw file is opened.
    fn read_log(&mut self) -> std::io::Result<(Output, effigy_core::terminal_text::StyledChunk)> {
        if !self.positioned {
            self.position_attach()?;
        }
        let (read, spans) =
            MergedLog::read_styled(&self.tab.log, self.identity, self.tail.offset, READ_MAX)?;
        Ok(self.absorb(read, spans))
    }

    /// Settles an attach at the first complete line of the log's bounded tail.
    fn position_attach(&mut self) -> std::io::Result<()> {
        let log = MergedLog::identity(&self.tab.log)?;
        let from = attach_tail_start(log.length);
        let window = MergedLog::read_plain(
            &self.tab.log,
            Some(log.identity),
            from,
            ATTACH_TAIL as usize,
        )?;
        // A file replaced since its identity was read starts over at byte zero.
        self.tail.offset = if window.cutover {
            0
        } else {
            attach_offset(window.from, &window.bytes)
        };
        self.identity = Some(window.log.identity);
        self.positioned = true;
        Ok(())
    }

    /// Applies one canonical read: the position moves to its end, and the
    /// output is what the follower shows, in the styles `spans` gives the same
    /// text. A cutover restarts at byte zero.
    fn absorb(
        &mut self,
        read: PlainRead,
        spans: Vec<effigy_core::terminal_text::StyledSpan>,
    ) -> (Output, effigy_core::terminal_text::StyledChunk) {
        self.identity = Some(read.log.identity);
        let output = self.tail.consume(
            &LogRead {
                from: read.from,
                bytes: read.bytes,
                end: read.log.length,
                truncated: false,
            },
            read.cutover,
        );
        let chunk = output.styled_chunk(spans, pane_color());
        (output, chunk)
    }
}

/// One poll of a host process: log lines and status transitions, in order.
#[derive(Debug, Default)]
pub(in crate::runner) struct HostPoll {
    pub(in crate::runner) lines: Vec<String>,
    pub(in crate::runner) statuses: Vec<HostStatus>,
    pub(in crate::runner) styled: Vec<effigy_core::terminal_text::StyledChunk>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(entry: &str) -> EntryState {
        EntryState {
            entry: entry.to_owned(),
            phase: EntryPhase::Ready,
            waiting_on: None,
            not_started_because: None,
            detail: None,
            elapsed_ms: 0,
        }
    }

    fn tab(restart: HostProcessRestart, listener_state: Option<PathBuf>) -> HostProcessTab {
        HostProcessTab {
            name: "api".to_owned(),
            identity: None,
            log: PathBuf::from("/nonexistent/api.log"),
            start: HostStart::Attach,
            listener_state,
            restart,
            restart_delay_ms: 100,
            wait_ledger: crate::runner::managed_wait::WaitLedger::environment(
                Path::new("/nonexistent"),
                "app",
            ),
        }
    }

    #[test]
    fn typed_owner_status_clears_ready_for_unavailable_and_terminal_states() {
        let tab = tab(HostProcessRestart::OnFailure, None);
        let mut view = HostPaneObservation {
            phase: effigy_kernel::run::Phase::Active,
            live: true,
            exit: None,
            lifecycle: Some((HostLifecycleStatus::Ready, Some("https://api.test".into()))),
        };
        assert_eq!(
            observed_status(&tab, &view),
            HostStatus::Ready("https://api.test".into())
        );
        view.lifecycle = Some((HostLifecycleStatus::Unavailable, None));
        assert_eq!(observed_status(&tab, &view), HostStatus::Unavailable);
        view.lifecycle = Some((HostLifecycleStatus::Ready, Some("https://api.test".into())));
        assert_eq!(
            observed_status(&tab, &view),
            HostStatus::Ready("https://api.test".into())
        );
        for (state, status) in [
            (HostLifecycleStatus::Failed, HostStatus::Failed),
            (HostLifecycleStatus::Stopped, HostStatus::Stopped),
            (HostLifecycleStatus::OwnerGone, HostStatus::Unavailable),
        ] {
            view.lifecycle = Some((state, None));
            assert_eq!(observed_status(&tab, &view), status);
        }
        view.lifecycle = None;
        assert_eq!(observed_status(&tab, &view), HostStatus::Running);
    }
    #[test]
    fn a_journaled_launch_refusal_never_announces_a_start_without_an_event() {
        let tab = tab(HostProcessRestart::Never, None);
        let view = HostPaneObservation {
            phase: effigy_kernel::run::Phase::Closed,
            live: false,
            exit: Some(127),
            lifecycle: Some((HostLifecycleStatus::Failed, None)),
        };
        let status = observed_status(&tab, &view);
        assert_eq!(status, HostStatus::Failed);
        assert!(!status.reports_a_start());
        let mut follower = HostFollower::new(tab);
        follower.status = status;
        assert!(!follower.may_announce_started());
    }

    #[test]
    fn child_owner_marker_spoofs_never_change_status() {
        let mut follower = HostFollower::new(tab(HostProcessRestart::Never, None));
        let marker = "[effigy host-process] `api` exited (code 0)\n";
        let mut output = follower.tail.consume(
            &effigy_kernel::run::LogRead {
                from: 0,
                bytes: marker.as_bytes().to_vec(),
                end: marker.len() as u64,
                truncated: false,
            },
            false,
        );
        // Verified display bytes cannot supply an owner lifecycle observation.
        assert_eq!(follower.tail.lines(&mut output, false), [marker.trim_end()]);
        assert_eq!(follower.status, HostStatus::Starting);
    }

    /// No observation is not a start: a host the bring-up has not reached yet
    /// reports no status at all, so neither the headless text nor a tab can
    /// claim it is starting before the planner launched it (effigy#458).
    #[test]
    fn an_unobserved_host_process_reports_no_starting_status() {
        let dir = tempfile::tempdir().expect("wait dir");
        let publisher =
            crate::runner::managed_wait::WaitPublisher::fixture(dir.path(), Some("app"));
        let ledger = publisher.environment_source(dir.path(), "app");
        let mut tab = tab(HostProcessRestart::Never, None);
        tab.name = "api".to_owned();
        tab.wait_ledger = ledger.clone();
        let mut follower = HostFollower::new(tab);

        // The pre-publication window: nothing has been said about this host.
        assert!(
            follower.poll().statuses.is_empty(),
            "an unobserved host is not reported as starting"
        );
        assert!(follower.poll().statuses.is_empty());
        assert!(
            !follower.may_announce_started(),
            "and it may not be announced as started"
        );
    }

    /// A host process that has not started is held by the bring-up, and the
    /// tab says exactly what it waits for; a prerequisite failure is terminal
    /// and attributed (effigy#458).
    #[test]
    fn a_published_wait_names_the_dependency_and_a_failure_is_attributed() {
        use effigy_core::managed_waits::{Attribution, EntryPhase, EntryState, WaitOn};

        let dir = tempfile::tempdir().expect("wait dir");
        let publisher =
            crate::runner::managed_wait::WaitPublisher::fixture(dir.path(), Some("app"));
        let ledger = publisher.environment_source(dir.path(), "app");
        let mut tab = tab(HostProcessRestart::Never, None);
        tab.name = "front".to_owned();
        tab.wait_ledger = ledger.clone();

        publisher.publish_hosts(&[EntryState {
            entry: "front".to_owned(),
            phase: EntryPhase::Waiting,
            waiting_on: Some(WaitOn::Entry {
                name: "api".to_owned(),
                phase: EntryPhase::Starting,
            }),
            not_started_because: None,
            detail: None,
            elapsed_ms: 4_000,
        }]);
        let mut follower = HostFollower::new(tab.clone());
        assert_eq!(
            follower.poll().statuses,
            vec![HostStatus::Waiting(
                "waiting for api (starting) (4s)".to_owned()
            )]
        );
        assert_eq!(
            follower
                .wait_state()
                .and_then(|state| state.waiting_on.clone()),
            Some(WaitOn::Entry {
                name: "api".to_owned(),
                phase: EntryPhase::Starting,
            })
        );

        assert!(
            follower.poll().statuses.is_empty(),
            "no repeat before the poll interval"
        );
        std::thread::sleep(ListenerPollWait::value());
        assert!(
            follower.poll().statuses.is_empty(),
            "an unchanged wait is announced once"
        );

        publisher.publish_hosts(&[EntryState {
            entry: "front".to_owned(),
            phase: EntryPhase::NotStarted,
            waiting_on: None,
            not_started_because: Some(Attribution::new("api", "failed (status 500)")),
            detail: None,
            elapsed_ms: 0,
        }]);
        // The poll interval must pass before the record is re-read.
        std::thread::sleep(ListenerPollWait::value());
        assert_eq!(
            follower.poll().statuses,
            vec![HostStatus::NotStarted(
                "not started — api failed (status 500)".to_owned()
            )]
        );
    }

    /// The poll interval, as a duration a test may wait.
    struct ListenerPollWait;

    impl ListenerPollWait {
        fn value() -> std::time::Duration {
            LISTENER_POLL + std::time::Duration::from_millis(20)
        }
    }

    /// A settled record is not a wait: once the listener is ready the owner
    /// records that it settled, and the tab stops naming the probe
    /// (effigy#458).
    #[test]
    fn a_settled_record_names_no_wait() {
        let dir = tempfile::tempdir().expect("wait dir");
        let publisher =
            crate::runner::managed_wait::WaitPublisher::fixture(dir.path(), Some("app"));
        let ledger = publisher.environment_source(dir.path(), "app");
        let mut tab = tab(HostProcessRestart::Never, None);
        tab.wait_ledger = ledger.clone();
        publisher.publish_hosts(&[effigy_core::managed_waits::EntryState {
            entry: "api".to_owned(),
            phase: effigy_core::managed_waits::EntryPhase::Starting,
            waiting_on: Some(effigy_core::managed_waits::WaitOn::Probe {
                probe: "GET / -> 200".to_owned(),
            }),
            not_started_because: None,
            detail: None,
            elapsed_ms: 12_000,
        }]);
        let mut follower = HostFollower::new(tab.clone());
        assert_eq!(
            follower.poll().statuses,
            vec![HostStatus::Waiting(
                "waiting for GET / -> 200 (12s)".to_owned()
            )]
        );
        // The entry settled: the bring-up records that, and the tab stops
        // naming the probe.
        publisher.publish_hosts(&[settled("api")]);
        std::thread::sleep(ListenerPollWait::value());
        follower.poll();
        assert_eq!(
            follower.wait_state(),
            None,
            "a record that no longer says the process is waiting is no wait"
        );
    }

    /// A probe that keeps waiting ticks its elapsed time every second, but it
    /// is one wait: the tab announces it once, and a new probe target is a new
    /// wait that is announced once (effigy#1407).
    #[test]
    fn a_probe_wait_ticking_its_elapsed_time_is_announced_once_per_target() {
        use effigy_core::managed_waits::{EntryPhase, EntryState, WaitOn};
        let dir = tempfile::tempdir().expect("wait dir");
        let publisher =
            crate::runner::managed_wait::WaitPublisher::fixture(dir.path(), Some("app"));
        let mut tab = tab(HostProcessRestart::Never, None);
        tab.wait_ledger = publisher.environment_source(dir.path(), "app");
        let probe = |target: &str, elapsed_ms: u64| {
            publisher.publish_hosts(&[EntryState {
                entry: "api".to_owned(),
                phase: EntryPhase::Starting,
                waiting_on: Some(WaitOn::Probe {
                    probe: target.to_owned(),
                }),
                not_started_because: None,
                detail: None,
                elapsed_ms,
            }]);
        };

        probe("GET / -> 200", 12_000);
        let mut follower = HostFollower::new(tab.clone());
        assert_eq!(
            follower.poll().statuses,
            vec![HostStatus::Waiting(
                "waiting for GET / -> 200 (12s)".to_owned()
            )]
        );
        for elapsed_ms in [13_000, 14_000, 15_000] {
            probe("GET / -> 200", elapsed_ms);
            std::thread::sleep(ListenerPollWait::value());
            assert!(
                follower.poll().statuses.is_empty(),
                "the same probe at {elapsed_ms}ms is not a new transition"
            );
        }

        probe("GET /health/live -> 200", 15_000);
        std::thread::sleep(ListenerPollWait::value());
        assert_eq!(
            follower.poll().statuses,
            vec![HostStatus::Waiting(
                "waiting for GET /health/live -> 200 (15s)".to_owned()
            )],
            "a different probe target is a new wait"
        );
    }

    /// A delay counts its remaining time down while it holds the process; the
    /// countdown is one wait, announced once (effigy#1407).
    #[test]
    fn a_counting_down_delay_is_announced_once() {
        use effigy_core::managed_waits::{EntryPhase, EntryState, WaitOn};
        let dir = tempfile::tempdir().expect("wait dir");
        let publisher =
            crate::runner::managed_wait::WaitPublisher::fixture(dir.path(), Some("app"));
        let mut tab = tab(HostProcessRestart::Never, None);
        tab.wait_ledger = publisher.environment_source(dir.path(), "app");
        let delay = |remaining_ms: u64, elapsed_ms: u64| {
            publisher.publish_hosts(&[EntryState {
                entry: "api".to_owned(),
                phase: EntryPhase::Waiting,
                waiting_on: Some(WaitOn::Delay { remaining_ms }),
                not_started_because: None,
                detail: None,
                elapsed_ms,
            }]);
        };

        delay(3_000, 0);
        let mut follower = HostFollower::new(tab.clone());
        assert_eq!(
            follower.poll().statuses,
            vec![HostStatus::Waiting(
                "scheduled delay: 3s remaining".to_owned()
            )]
        );
        delay(2_000, 1_000);
        std::thread::sleep(ListenerPollWait::value());
        assert!(
            follower.poll().statuses.is_empty(),
            "a delay counting down is the same wait"
        );
    }

    /// A late TUI attach reads the record named by its own tab, even when two
    /// accepted names differ only by a character a lossy file name would have
    /// folded together (effigy#458).
    #[test]
    fn a_late_attach_reads_the_entry_its_tab_names() {
        use effigy_core::managed_waits::WaitOn;
        let dir = tempfile::tempdir().expect("wait dir");
        let publisher =
            crate::runner::managed_wait::WaitPublisher::fixture(dir.path(), Some("app"));
        let ledger = publisher.environment_source(dir.path(), "app");
        let cases = [("api v1", "GET / -> 200"), ("api-v1", "GET /health -> 204")];
        publisher.publish_hosts(&cases.map(|(entry, probe)| EntryState {
            phase: EntryPhase::Starting,
            waiting_on: Some(WaitOn::Probe {
                probe: probe.to_owned(),
            }),
            ..settled(entry)
        }));
        for (entry, probe) in cases {
            let mut tab = tab(HostProcessRestart::Never, None);
            tab.name = entry.to_owned();
            tab.wait_ledger = ledger.clone();
            let mut follower = HostFollower::new(tab);
            follower.poll();
            assert_eq!(
                follower
                    .wait_state()
                    .and_then(|state| state.waiting_on.clone()),
                Some(WaitOn::Probe {
                    probe: probe.to_owned()
                }),
                "the tab reads its own entry's wait"
            );
        }
    }

    /// A host that is still waiting for the environment (or for a reader) is
    /// never announced as started, so its tab cannot claim it ran; a process
    /// with no wait is (effigy#458).
    #[test]
    fn a_blocked_host_is_not_announced_as_started() {
        use effigy_core::managed_waits::{EntryPhase, EntryState, WaitOn};

        let dir = tempfile::tempdir().expect("wait dir");
        let publisher =
            crate::runner::managed_wait::WaitPublisher::fixture(dir.path(), Some("app"));
        let ledger = publisher.environment_source(dir.path(), "app");
        let mut tab = tab(HostProcessRestart::Never, None);
        tab.name = "front".to_owned();
        tab.wait_ledger = ledger.clone();

        publisher.publish_hosts(&[EntryState {
            entry: "front".to_owned(),
            phase: EntryPhase::Waiting,
            waiting_on: Some(WaitOn::Environment {
                healthy: Some(3),
                total: Some(4),
            }),
            not_started_because: None,
            detail: None,
            elapsed_ms: 0,
        }]);
        let mut follower = HostFollower::new(tab.clone());
        assert_eq!(
            follower.poll().statuses,
            vec![HostStatus::Waiting(
                "waiting for environment (containers 3/4 healthy) (0s)".to_owned()
            )]
        );
        assert!(
            !follower.may_announce_started(),
            "a host that waits for the environment has not started"
        );

        // The planner launched it and settled its wait.
        publisher.publish_hosts(&[settled("front")]);
        std::thread::sleep(ListenerPollWait::value());
        follower.poll();
        assert!(
            follower.may_announce_started(),
            "a process with no wait is the one to announce"
        );
    }

    /// After a host process has started, every post-startup transition maps
    /// to the tab state the TUI glyphs read (effigy#1413).
    #[test]
    fn a_started_hosts_live_transitions_map_to_its_tab_state() {
        let mut follower = HostFollower::new(tab(HostProcessRestart::Never, None));
        follower.started = true;
        follower.observed = true;
        for (status, phase, detail) in [
            (
                HostStatus::Ready("https://api.test".to_owned()),
                EntryPhase::Ready,
                None,
            ),
            (HostStatus::Running, EntryPhase::Running, None),
            (HostStatus::Starting, EntryPhase::Starting, None),
            (HostStatus::Restarting, EntryPhase::Starting, None),
            (HostStatus::Stopping, EntryPhase::Starting, None),
            (HostStatus::Failed, EntryPhase::Failed, None),
            (HostStatus::Exited(0), EntryPhase::Exited, Some("0")),
            (HostStatus::Exited(1), EntryPhase::Exited, Some("1")),
            (HostStatus::Stopped, EntryPhase::Exited, None),
            (HostStatus::Unavailable, EntryPhase::Exited, None),
        ] {
            follower.status = status.clone();
            let state = follower
                .live_entry_state("api")
                .expect("a started host reports its live state");
            assert_eq!(state.entry, "api");
            assert_eq!(state.phase, phase, "{status:?}");
            assert_eq!(state.detail.as_deref(), detail, "{status:?}");
            assert_eq!(state.waiting_on, None, "{status:?} names no wait");
        }
    }

    /// One started host through exit, restart, recovery, stop and failure:
    /// its live entry state follows every observed transition, in order
    /// (effigy#1413).
    #[test]
    fn live_state_follows_a_host_through_exit_restart_recovery_and_stop() {
        let mut follower = HostFollower::new(tab(HostProcessRestart::Always, None));
        follower.started = true;
        follower.observed = true;
        for (status, phase, detail) in [
            (HostStatus::Exited(1), EntryPhase::Exited, Some("1")),
            (HostStatus::Restarting, EntryPhase::Starting, None),
            (
                HostStatus::Ready("https://api.test".to_owned()),
                EntryPhase::Ready,
                None,
            ),
            (HostStatus::Stopped, EntryPhase::Exited, None),
            (HostStatus::Failed, EntryPhase::Failed, None),
            (HostStatus::Running, EntryPhase::Running, None),
        ] {
            follower.status = status.clone();
            let state = follower
                .live_entry_state("api")
                .expect("a started host reports its live state");
            assert_eq!(state.phase, phase, "{status:?}");
            assert_eq!(state.detail.as_deref(), detail, "{status:?}");
        }
    }

    /// Before its start was announced a host reports no live state, a
    /// bring-up wait that holds the tab stays authoritative over it, and the
    /// no-observation `Unavailable` default is not an observed state
    /// (effigy#1413).
    #[test]
    fn live_state_waits_for_the_start_announcement_and_a_holding_wait() {
        use effigy_core::managed_waits::{EntryPhase, WaitOn};
        let mut follower = HostFollower::new(tab(HostProcessRestart::Never, None));
        follower.observed = true;
        follower.status = HostStatus::Failed;
        assert_eq!(
            follower.live_entry_state("api"),
            None,
            "not announced as started yet"
        );

        follower.started = true;
        follower.wait = Some(EntryState {
            entry: "api".to_owned(),
            phase: EntryPhase::Starting,
            waiting_on: Some(WaitOn::Probe {
                probe: "GET / -> 200".to_owned(),
            }),
            not_started_because: None,
            detail: None,
            elapsed_ms: 12_000,
        });
        assert_eq!(
            follower.live_entry_state("api"),
            None,
            "the bring-up wait holds the tab"
        );
        assert!(follower.wait_state().is_some());

        follower.wait = None;
        follower.observed = false;
        follower.status = HostStatus::Unavailable;
        assert_eq!(
            follower.live_entry_state("api"),
            None,
            "no owner observation backs the unavailable default"
        );
    }

    /// A fresh bring-up reads from the committed end its log had before the
    /// run started, so an earlier run's output never replays into its tab
    /// (effigy#1405).
    #[test]
    fn a_fresh_bring_up_shows_only_its_own_run() {
        let previous = FileIdentity {
            device: 1,
            inode: 7,
        };
        let mut tab = tab(HostProcessRestart::Never, None);
        tab.start = HostStart::Fresh(Some(PlainLog {
            identity: previous,
            length: 12,
        }));
        let mut follower = HostFollower::new(tab);
        assert_eq!(
            (follower.tail.offset, follower.identity),
            (12, Some(previous))
        );

        let (mut output, _) = follower.absorb(
            PlainRead {
                log: PlainLog {
                    identity: previous,
                    length: 30,
                },
                from: 12,
                bytes: b"api ready\n".to_vec(),
                cutover: false,
            },
            Vec::new(),
        );
        assert_eq!(
            (output.from, output.gap, output.replaced),
            (12, false, false)
        );
        assert_eq!(output.text, "api ready\n");
        assert_eq!(follower.tail.lines(&mut output, false), ["api ready"]);
        assert_eq!(follower.tail.offset, 22);
    }

    /// A log the bring-up creates is followed from its first byte.
    #[test]
    fn a_fresh_bring_up_without_a_log_reads_from_byte_zero() {
        let mut tab = tab(HostProcessRestart::Never, None);
        tab.start = HostStart::Fresh(None);
        let mut follower = HostFollower::new(tab);
        assert_eq!((follower.tail.offset, follower.identity), (0, None));

        let (mut output, _) = follower.absorb(
            PlainRead {
                log: PlainLog {
                    identity: FileIdentity {
                        device: 1,
                        inode: 9,
                    },
                    length: 6,
                },
                from: 0,
                bytes: b"first\n".to_vec(),
                cutover: false,
            },
            Vec::new(),
        );
        assert_eq!(follower.tail.lines(&mut output, false), ["first"]);
    }

    /// A replaced log is a new identity: the reader cuts over to byte zero
    /// and says so, rather than seeking into the new file at the old offset.
    #[test]
    fn a_replaced_log_cuts_over_to_byte_zero() {
        let previous = FileIdentity {
            device: 1,
            inode: 7,
        };
        let replacement = FileIdentity {
            device: 1,
            inode: 8,
        };
        let mut tab = tab(HostProcessRestart::Never, None);
        tab.start = HostStart::Fresh(Some(PlainLog {
            identity: previous,
            length: 12,
        }));
        let mut follower = HostFollower::new(tab);

        let (mut output, _) = follower.absorb(
            PlainRead {
                log: PlainLog {
                    identity: replacement,
                    length: 6,
                },
                from: 0,
                bytes: b"fresh\n".to_vec(),
                cutover: true,
            },
            Vec::new(),
        );
        assert!(output.replaced);
        assert_eq!(output.from, 0);
        assert_eq!(follower.tail.lines(&mut output, false), ["fresh"]);
        assert_eq!(
            (follower.tail.offset, follower.identity),
            (6, Some(replacement))
        );
    }

    /// An attach to a log it did not start begins at the first complete line
    /// of its last few kilobytes, never at byte zero of a long history.
    #[test]
    fn an_attach_starts_at_a_bounded_line_aligned_tail() {
        let length = 13 * 1024 * 1024;
        let from = attach_tail_start(length);
        assert_eq!(length - from, ATTACH_TAIL);
        assert_eq!(attach_tail_start(ATTACH_TAIL), 0);

        // The window begins mid-line; the attach starts at the line after it.
        let window = b"ial line of the old run\nnew run line\nlast\n";
        let offset = attach_offset(from, window);
        assert_eq!(offset, from + 24);
        assert_eq!(&window[(offset - from) as usize..], b"new run line\nlast\n");
        assert_eq!(attach_offset(0, b"whole\nfile\n"), 0);
        assert_eq!(attach_offset(500, b"partial"), 507);

        let attached = HostFollower::new(tab(HostProcessRestart::Never, None));
        assert!(!attached.positioned);
        assert_eq!(HostStart::default(), HostStart::Attach);
    }

    /// A log without canonical provenance, or none at all, captures as absent:
    /// the run that follows creates or refuses it, and nothing is replayed.
    #[test]
    fn a_capture_of_no_canonical_log_starts_at_byte_zero() {
        let dir = tempfile::tempdir().expect("log dir");
        let legacy = dir.path().join("api.log");
        std::fs::write(&legacy, b"old run\n").expect("legacy log");
        assert_eq!(HostStart::capture(&legacy), HostStart::Fresh(None));
        assert_eq!(
            HostStart::capture(&dir.path().join("absent.log")),
            HostStart::Fresh(None)
        );
    }

    #[test]
    fn host_teardown_signal_exit_is_not_reported_as_failed() {
        for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGKILL, libc::SIGTERM] {
            let code = 128 + signal;
            assert_eq!(
                super::host_failed_detail(None, &super::HostStatus::Exited(code)),
                None,
                "stop signal exit {code} must not be reported as failed"
            );
        }
        assert_eq!(
            super::host_failed_detail(None, &super::HostStatus::Exited(0)),
            None
        );
        assert_eq!(
            super::host_failed_detail(None, &super::HostStatus::Exited(2)),
            Some(("exit=2".to_owned(), Some(2)))
        );
        // Crash signal (SIGSEGV = 11 -> 139) remains a failure.
        assert_eq!(
            super::host_failed_detail(None, &super::HostStatus::Exited(128 + libc::SIGSEGV)),
            Some((
                format!("exit={}", 128 + libc::SIGSEGV),
                Some(128 + libc::SIGSEGV)
            ))
        );
        assert_eq!(
            super::host_failed_detail(None, &super::HostStatus::Failed),
            Some(("failed".to_owned(), None))
        );
    }
}
