//! `effigy runs` and `effigy run status|logs|stop <run>`: generic run
//! control for every run (Q-006), on the kernel run journal.
//!
//! A follower binds to one exact run id and reads each stream's log by byte
//! offset. Losing the follower loses nothing: a new follower resumes at the
//! offsets the first one delivered, and the run itself is never touched or
//! resubmitted. When the run is terminal and its log is gone, the follower
//! still reports the settled outcome from the journal. What cannot be
//! verified — the journal, the run's workload evidence, or one stream's log
//! read — is retried within a bounded budget and then reported as `unknown`
//! with the reason it saw, never as a drained success (R3).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine as _;
use effigy_cli::{RunsAction, RunsArgs};
use effigy_kernel::custody::Stream;
use effigy_kernel::id::RunId;
use effigy_kernel::observe::Observed;
use effigy_kernel::supervise::park::{ParkedHolder, PipePolicy, ReleaseOutcome};
use serde::Serialize;

use super::command_context::resolve_active_command_context;
use super::error::RunnerError;
use super::render::json_text;
use super::task_engine::{
    acknowledge_run, checkout_effects_root, list_runs, lookup_checkout, request_stop, resolve_in,
    signal_owner, Lookup, ParkedSnapshot, RetainedCustody, RunRecord, RunView, StopStarted,
    RUN_POLL,
};

const RUN_SCHEMA: &str = "effigy.run.v1";
const RUNS_SCHEMA: &str = "effigy.runs.v1";
const LOGS_SCHEMA: &str = "effigy.run.logs.v1";
/// One log read; a follower loops until it reaches the log's end.
const READ_MAX: usize = 256 * 1024;
/// How long a follower keeps retrying an observation it cannot verify — the
/// journal, the run's workload evidence, or one stream's log read — before
/// it reports the outcome unknown with the reason it saw.
const UNKNOWN_BUDGET: Duration = Duration::from_secs(30);
/// How long `run stop` waits for the owner to act on its request before it
/// signals an owner that does not read requests.
const PICKUP: Duration = Duration::from_secs(2);
const STOP_WAIT_DEFAULT: Duration = Duration::from_secs(30);

pub(in crate::runner) fn run_runs(args: RunsArgs) -> Result<String, RunnerError> {
    let json = args.output_json;
    let repo_override = args.repo_override.clone();
    match args.action {
        RunsAction::List { limit, all } => list(repo_override, limit, all, json),
        // A run lookup reads the journal of the checkout this query belongs
        // to and nothing else, resolved once here (effigy#339, Q-011).
        RunsAction::Status { run } => status(&checkout(repo_override)?, &run, json),
        RunsAction::Logs {
            run,
            follow,
            stdout_offset,
            stderr_offset,
        } => logs(
            &checkout(repo_override)?,
            &run,
            follow,
            Offsets {
                stdout: stdout_offset,
                stderr: stderr_offset,
            },
            json,
        ),
        RunsAction::Stop {
            run,
            wait_ms,
            abandon_pipe_holders,
        } => stop(
            &checkout(repo_override)?,
            &run,
            wait_ms.map_or(STOP_WAIT_DEFAULT, Duration::from_millis),
            if abandon_pipe_holders {
                PipePolicy::AbandonEscaped
            } else {
                PipePolicy::RefuseEscaped
            },
            json,
        ),
    }
}

/// The checkout a run query belongs to: its journal is the only one the query
/// reads (effigy#339, Q-011).
fn checkout(repo_override: Option<PathBuf>) -> Result<PathBuf, RunnerError> {
    Ok(resolve_active_command_context(repo_override)?
        .resolved
        .resolved_root)
}

/// A `--run-id` repeat: attach to the named run from its first byte, follow
/// it to settle and exit with its own result. Nothing new starts.
pub(in crate::runner) fn attach(run: &str, json: bool) -> Result<String, RunnerError> {
    if !json {
        eprintln!("effigy: attaching to run {run}; this invocation starts nothing");
    }
    logs(&checkout(None)?, run, true, Offsets::default(), json)
}

fn list(
    repo_override: Option<std::path::PathBuf>,
    limit: usize,
    all: bool,
    json: bool,
) -> Result<String, RunnerError> {
    let root = if all {
        None
    } else {
        Some(checkout(repo_override)?)
    };
    let listing = list_runs(root.as_deref(), limit)?;
    let runs = &listing.runs;
    if json {
        return Ok(json_text(&RunsPayload {
            schema: RUNS_SCHEMA,
            schema_version: 1,
            scope: if all { "host" } else { "checkout" },
            runs: runs.iter().map(RunJson::of).collect(),
            coverage: RunsCoverage {
                kind: if all { "bounded-discovery" } else { "checkout" },
                observed_roots: listing.observed_roots,
                complete: !all && listing.omitted.is_empty(),
                omitted: &listing.omitted,
            },
        }));
    }
    if runs.is_empty() && listing.omitted.is_empty() {
        return Ok("No retained runs or live foreground holders found.".to_owned());
    }
    let mut lines = vec![format!(
        "{:<26}  {:<14}  {:<9}  {}",
        "RUN", "STATE", "EXIT", "TASK"
    )];
    for run in runs {
        lines.push(format!(
            "{:<26}  {:<14}  {:<9}  {}",
            run.view.run_id,
            run.view.state,
            run.view
                .exit_code
                .map_or_else(|| "-".to_owned(), |code| code.to_string()),
            run.task
        ));
    }
    for reason in &listing.omitted {
        lines.push(format!("warning: runtime view omitted {reason}"));
    }
    if all {
        lines.push("Coverage: bounded filesystem discovery; unlisted checkouts may exist.".into());
    }
    Ok(lines.join("\n"))
}

fn status(checkout: &Path, selector: &str, json: bool) -> Result<String, RunnerError> {
    let record = find(checkout, selector)?;
    if json {
        return Ok(json_text(&RunPayload {
            schema: RUN_SCHEMA,
            schema_version: 1,
            run: RunJson::of(&record),
        }));
    }
    let mut lines = vec![
        format!("run      {}", record.view.run_id),
        format!("task     {}", record.task),
        format!("state    {}", record.view.state),
    ];
    if let Some(code) = record.view.exit_code {
        lines.push(format!("exit     {code}"));
    }
    if let Some(cleanup) = record.view.cleanup {
        lines.push(format!("cleanup  {cleanup}"));
    }
    if let Some(pid) = record.view.pid {
        lines.push(format!("owner    pid {pid}"));
    }
    if record.is_terminal_record() {
        lines.push(format!("evidence {}", record.view.evidence_source));
        if let Some(checkout) = &record.view.checkout_id {
            lines.push(format!("checkout {checkout}"));
        }
        if let Some(boot) = &record.view.boot {
            lines.push(format!("boot     {boot}"));
        }
    }
    if let Some(holder) = parked_holder(checkout, &record.view.run_id) {
        lines.push(format!("holder   {}", holder.named()));
        lines.push(format!(
            "next     {}  (parked sentinel; never signals task processes)",
            holder.stop_command()
        ));
    } else if record.view.state == "interrupted" {
        if record.foreground() {
            // A foreground run has no replay: its surviving sentinel settles it
            // and records what it can prove (effigy#986).
            lines.push(format!(
                "next     effigy run stop {}  (settle through the run's sentinel; its owner is gone)",
                record.view.run_id
            ));
        } else {
            lines.push(format!(
                "next     effigy {}  (or `effigy run stop {}` to settle it now)",
                record.task, record.view.run_id
            ));
        }
    } else if is_unacknowledged_residue(&record) {
        lines.push(format!(
            "next     effigy run stop {}  (after verifying no processes from this run remain)",
            record.view.run_id
        ));
    }
    Ok(lines.join("\n"))
}

fn is_unacknowledged_residue(record: &RunRecord) -> bool {
    record.summary().is_some_and(|summary| {
        summary.phase == effigy_kernel::run::Phase::Closed
            && summary.cleanup_complete == Some(false)
            && !summary.acknowledged
    })
}

fn stop(
    checkout: &Path,
    selector: &str,
    wait: Duration,
    policy: PipePolicy,
    json: bool,
) -> Result<String, RunnerError> {
    let record = match resolve_in(checkout, selector)? {
        Lookup::Found(record) => *record,
        Lookup::NotFound => {
            if parked_holder(checkout, selector).is_some() {
                return stop_parked(checkout, selector, None, wait, policy, json);
            }
            return Err(not_found(selector));
        }
        Lookup::Unknown(reason) => return Err(unknown(selector, &reason)),
    };
    if record.foreground() {
        return stop_foreground(checkout, &record, wait, policy, json);
    }
    if record.is_terminal_record() {
        if parked_holder(checkout, &record.view.run_id).is_some() {
            return stop_parked(
                checkout,
                &record.view.run_id,
                Some(&record),
                wait,
                policy,
                json,
            );
        }
        return Err(RunnerError::task_invocation(format!(
            "run {} is settled ({}) from its foreground terminal record; there is no live owner to stop and its reported identity grants no signal",
            record.id, record.view.state
        )));
    }
    if parked_holder(checkout, &record.view.run_id).is_some() {
        return stop_parked(
            checkout,
            &record.view.run_id,
            Some(&record),
            wait,
            policy,
            json,
        );
    }
    if is_unacknowledged_residue(&record) {
        return clear_residue(&record, json);
    }
    let started = Instant::now();
    let how = request_stop(&record)?;
    let mut signalled = false;
    let settled = loop {
        match record.refresh() {
            Lookup::Found(now) if now.closed() => break *now,
            Lookup::Found(now) => {
                // An owner that reads no requests (a sequence, managed or
                // container run) gets TERM through its verified gate holder.
                if how == StopStarted::Requested
                    && !signalled
                    && started.elapsed() >= PICKUP
                    && now.view.state == "running"
                {
                    signalled = signal_owner(&now);
                }
                if now.view.state == "interrupted" {
                    let _ = request_stop(&now);
                }
            }
            Lookup::NotFound => {
                return Err(not_found(selector));
            }
            Lookup::Unknown(_) => {}
        }
        if started.elapsed() >= wait {
            return Err(RunnerError::RunControl {
                code: 1,
                detail: format!(
                    "run {} did not settle within {} ms after the stop request; inspect it with \
                     `effigy run status {}`",
                    record.view.run_id,
                    wait.as_millis(),
                    record.view.run_id
                ),
                details_json: json_text(&RunStopPayload::simple(&record, "pending")),
            });
        }
        std::thread::sleep(RUN_POLL);
    };
    let how = match how {
        StopStarted::AlreadyClosed => "already-closed",
        StopStarted::Requested if signalled => "signalled-owner",
        StopStarted::Requested => "requested",
        StopStarted::Settled => "settled-interrupted",
    };
    if json {
        return Ok(json_text(&RunStopPayload::simple(&settled, how)));
    }
    Ok(format!(
        "run {} is {} (stop: {how})",
        settled.view.run_id, settled.view.state
    ))
}

fn stop_foreground(
    checkout: &Path,
    record: &RunRecord,
    wait: Duration,
    policy: PipePolicy,
    json: bool,
) -> Result<String, RunnerError> {
    // The only foreground signal target is a freshly verified live owner.
    if record.view.state == "running" {
        if !signal_owner(record) {
            return Err(parked_or_unknown(
                record,
                "foreground owner is no longer verified; no signal was sent",
            ));
        }
        let started = Instant::now();
        while !record.foreground_released() {
            if started.elapsed() >= wait {
                return Err(signalled_pending_custody(
                    record,
                    wait,
                    "the verified foreground owner was signalled but custody has not released its \
                     gate",
                ));
            }
            std::thread::sleep(RUN_POLL);
        }
        if json {
            return Ok(json_text(&ForegroundStopPayload {
                schema: RUN_SCHEMA,
                schema_version: 1,
                run: UnrecordedRunJson {
                    run: RunJson::of(record),
                    state: "not-recorded",
                    pid: None,
                },
                stop: "signalled-owner",
                custody: "released",
                outcome: "not-recorded",
            }));
        }
        return Ok(format!(
            "run {}: owner signalled, custody released; outcome not recorded (foreground)",
            record.id
        ));
    }
    if matches!(
        record.parked_snapshot_observed(),
        ParkedSnapshot::Present(_)
    ) {
        return stop_parked(
            checkout,
            &record.view.run_id,
            Some(record),
            wait,
            policy,
            json,
        );
    }
    if record.view.state != "interrupted" {
        // Nothing was verified about the owner, so nothing may be signalled and
        // no settlement can be claimed.
        return Err(parked_or_unknown(
            record,
            "foreground owner is no longer verified; no signal was sent",
        ));
    }
    // The recorded owner is verifiably gone: there is no owner to signal. The
    // run's own memory sentinel settles it, and this command waits for that
    // settlement and reports the record it wrote — never a signal, never an
    // inferred success (effigy#986).
    let started = Instant::now();
    while !record.foreground_released() {
        if matches!(
            record.parked_snapshot_observed(),
            ParkedSnapshot::Present(_)
        ) {
            return stop_parked(
                checkout,
                &record.view.run_id,
                Some(record),
                wait.saturating_sub(started.elapsed()),
                policy,
                json,
            );
        }
        if started.elapsed() >= wait {
            return Err(parked_or_unknown(
                record,
                "the run's owner is gone and its sentinel has not released custody; no signal was \
                 sent",
            ));
        }
        std::thread::sleep(RUN_POLL);
    }
    let settled = loop {
        match record.refresh() {
            Lookup::Found(now) if now.is_terminal_record() => break Some(*now),
            _ => {}
        }
        if started.elapsed() >= wait {
            break None;
        }
        std::thread::sleep(RUN_POLL);
    };
    let Some(settled) = settled else {
        if json {
            return Ok(json_text(&SentinelStopPayload {
                schema: RUN_SCHEMA,
                schema_version: 1,
                run: RunJson::of(record),
                stop: "settled-by-sentinel",
                custody: "released",
                settlement: "not-recorded",
            }));
        }
        return Ok(format!(
            "run {}: custody released by its sentinel; no outcome was recorded",
            record.id
        ));
    };
    if json {
        return Ok(json_text(&SentinelStopPayload {
            schema: RUN_SCHEMA,
            schema_version: 1,
            run: RunJson::of(&settled),
            stop: "settled-by-sentinel",
            custody: "released",
            settlement: "recorded",
        }));
    }
    Ok(format!(
        "run {} settled by its sentinel: {} (cleanup {})",
        settled.view.run_id,
        settled.view.state,
        settled.view.cleanup.unwrap_or("unknown")
    ))
}

/// Byte offsets already delivered for each stream of the run's workload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::runner) struct Offsets {
    pub(in crate::runner) stdout: u64,
    pub(in crate::runner) stderr: u64,
}

impl Offsets {
    fn get(&self, stream: Stream) -> u64 {
        match stream {
            Stream::Stdout => self.stdout,
            Stream::Stderr => self.stderr,
        }
    }
    fn set(&mut self, stream: Stream, value: u64) {
        match stream {
            Stream::Stdout => self.stdout = value,
            Stream::Stderr => self.stderr = value,
        }
    }
}

/// What a follower hands its sink.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::runner) enum Event<'a> {
    Bytes {
        stream: Stream,
        offset: u64,
        bytes: &'a [u8],
    },
    /// Bytes `from..to` were rotated or retained away before they were read.
    Expired { stream: Stream, from: u64, to: u64 },
    /// A log write failed; output after this offset was not kept.
    Truncated { stream: Stream, at: u64 },
    /// The terminal run kept no log, or retention removed it.
    LogsGone,
}

/// How a follow ended.
#[derive(Debug)]
pub(in crate::runner) enum Ending {
    /// Terminal: closed, or interrupted with its owner gone.
    Settled(Box<RunRecord>),
    /// Not following, and the run is still open.
    Open(Box<RunRecord>),
}

#[derive(Debug)]
pub(in crate::runner) enum FollowError {
    /// The sink, or the follower's own stream, was lost. `Offsets` holds
    /// exactly what was delivered; a new follower resumes there.
    Lost(std::io::Error),
    NotFound,
    /// An observation — the journal, the run's workload evidence, or one
    /// stream's log read — could not be verified within the budget (R3).
    Unknown(String),
}

/// Which observation a retry deadline tracks. Every observation owns its
/// deadline: one stage's success retires only its own deadline, so a follow
/// cannot hang on an observation that stays unverifiable while a cheaper one
/// keeps answering on every poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Observation {
    /// The journal lookup.
    Journal,
    /// The run's workload process, read from its own journal rows.
    Workload,
    /// One stream's log read.
    Log(Stream),
}

impl Observation {
    fn slot(self) -> usize {
        match self {
            Self::Journal => 0,
            Self::Workload => 1,
            Self::Log(stream) => 2 + stream as usize,
        }
    }
}

/// Per-observation retry deadlines. An observation that keeps coming back
/// `Unknown` spends one `UNKNOWN_BUDGET` and then ends the follow with the
/// reason it saw; a completed observation — a value or a proven absence —
/// retires only its own deadline.
#[derive(Default)]
struct RetryDeadlines([Option<Instant>; 4]);

impl RetryDeadlines {
    /// Records a failed observation: starts its deadline on the first
    /// failure, waits one poll toward it, and past the budget ends the
    /// follow with that observation's reason.
    fn retrying(&mut self, stage: Observation, reason: String) -> Result<(), FollowError> {
        let since = self.0[stage.slot()].get_or_insert_with(Instant::now);
        if since.elapsed() >= unknown_budget() {
            return Err(FollowError::Unknown(reason));
        }
        std::thread::sleep(RUN_POLL);
        Ok(())
    }

    /// A completed observation retires its own deadline and nothing else's.
    fn observed(&mut self, stage: Observation) {
        self.0[stage.slot()] = None;
    }
}

/// The follow's retry budget. A proof may shrink only its own thread's budget;
/// the shipped budget stays `UNKNOWN_BUDGET` of real clock.
fn unknown_budget() -> Duration {
    #[cfg(test)]
    if let Some(budget) = TEST_UNKNOWN_BUDGET.with(std::cell::Cell::get) {
        return budget;
    }
    UNKNOWN_BUDGET
}

#[cfg(test)]
std::thread_local! {
    static TEST_UNKNOWN_BUDGET: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// Reads the run's workload logs from `offsets`, handing every byte to
/// `sink` once and in order, until the log end (or, when following, until
/// the run is terminal and its logs are drained). `offsets` always holds
/// what the sink accepted. An observation that stays unverifiable — journal,
/// workload evidence, or one stream's read — ends the follow as `Unknown`
/// within the retry budget; a stream is never reported as drained when its
/// read could not be verified.
pub(in crate::runner) fn follow(
    checkout: &Path,
    id: RunId,
    offsets: &mut Offsets,
    keep_following: bool,
    sink: &mut dyn FnMut(Event<'_>) -> std::io::Result<()>,
) -> Result<Ending, FollowError> {
    let mut deadlines = RetryDeadlines::default();
    let mut truncated = [false, false];
    loop {
        let record = match lookup_checkout(checkout, id) {
            Lookup::Found(record) => {
                deadlines.observed(Observation::Journal);
                record
            }
            Lookup::NotFound => return Err(FollowError::NotFound),
            Lookup::Unknown(reason) => {
                deadlines.retrying(Observation::Journal, reason)?;
                continue;
            }
        };
        if record.foreground() {
            sink(Event::LogsGone).map_err(FollowError::Lost)?;
            return Ok(Ending::Open(record));
        }
        // Observed before the drain: a run terminal now has all of its
        // output in its logs, so the drain below is the last one.
        let terminal = record.terminal();
        if terminal {
            fault_point("FollowSettled").map_err(FollowError::Lost)?;
        }
        let process = match record.workload_process() {
            Observed::Verified(process, _) => {
                deadlines.observed(Observation::Workload);
                process
            }
            Observed::Absent(_) => {
                deadlines.observed(Observation::Workload);
                None
            }
            Observed::Unknown(reason) => {
                // The lookup above can keep answering on every poll; this
                // deadline belongs to the workload observation itself, so a
                // persistent failure still ends the follow within the budget
                // instead of polling forever. The run is unaffected.
                deadlines.retrying(Observation::Workload, reason.to_string())?;
                continue;
            }
        };
        let mut moved = false;
        let mut gone = false;
        if let Some(sequence) = process {
            for (index, stream) in [Stream::Stdout, Stream::Stderr].into_iter().enumerate() {
                loop {
                    let offset = offsets.get(stream);
                    let read = match record.read_log(sequence, stream, offset, READ_MAX) {
                        Observed::Verified(read, _) => {
                            deadlines.observed(Observation::Log(stream));
                            read
                        }
                        Observed::Absent(_) => {
                            deadlines.observed(Observation::Log(stream));
                            gone = true;
                            break;
                        }
                        Observed::Unknown(reason) => {
                            // An unverifiable read is not a drained stream:
                            // retry the exact offset, and end the follow with
                            // the reason rather than report the bytes that
                            // could not be read as delivered.
                            deadlines.retrying(Observation::Log(stream), reason.to_string())?;
                            continue;
                        }
                    };
                    if read.from > offset {
                        sink(Event::Expired {
                            stream,
                            from: offset,
                            to: read.from,
                        })
                        .map_err(FollowError::Lost)?;
                        offsets.set(stream, read.from);
                    }
                    if read.truncated
                        && !truncated[index]
                        && read.from + read.bytes.len() as u64 >= read.end
                    {
                        truncated[index] = true;
                        sink(Event::Truncated {
                            stream,
                            at: read.end,
                        })
                        .map_err(FollowError::Lost)?;
                    }
                    if read.bytes.is_empty() {
                        break;
                    }
                    fault_point("FollowRead").map_err(FollowError::Lost)?;
                    sink(Event::Bytes {
                        stream,
                        offset: read.from,
                        bytes: &read.bytes,
                    })
                    .map_err(FollowError::Lost)?;
                    offsets.set(stream, read.from + read.bytes.len() as u64);
                    moved = true;
                }
            }
        } else if terminal {
            gone = true;
        }
        if terminal {
            if gone && offsets.stdout == 0 && offsets.stderr == 0 {
                sink(Event::LogsGone).map_err(FollowError::Lost)?;
            }
            fault_point("FollowDone").map_err(FollowError::Lost)?;
            return Ok(Ending::Settled(record));
        }
        if !keep_following {
            return Ok(Ending::Open(record));
        }
        if !moved {
            std::thread::sleep(RUN_POLL);
        }
    }
}

/// Engine fault points for stream-loss proofs; inert without the
/// `fault-injection` feature, and no environment variable arms them.
fn fault_point(name: &'static str) -> std::io::Result<()> {
    #[cfg(feature = "fault-injection")]
    {
        effigy_kernel::fault_injection::point(name)
    }
    #[cfg(not(feature = "fault-injection"))]
    {
        let _ = name;
        Ok(())
    }
}

fn logs(
    checkout: &Path,
    selector: &str,
    keep_following: bool,
    from: Offsets,
    json: bool,
) -> Result<String, RunnerError> {
    let record = find(checkout, selector)?;
    if record.foreground() || record.is_terminal_record() {
        return Ok(if json {
            json_text(&ForegroundLogsPayload {
                schema: LOGS_SCHEMA,
                schema_version: 1,
                run: RunJson::of(&record),
                settled: record.closed(),
                logs_available: false,
                reason: "foreground-no-retained-log",
                stdout: StreamJson::new(from.stdout).view(from.stdout),
                stderr: StreamJson::new(from.stderr).view(from.stderr),
            })
        } else if record.is_terminal_record() {
            format!(
                "run {} settled as {} (foreground terminal record); no retained log",
                record.id, record.view.state
            )
        } else {
            format!("run {} is foreground; no retained log", record.id)
        });
    }
    let id = record.id;
    let mut offsets = from;
    let ending = if json {
        let mut streams = [StreamJson::new(from.stdout), StreamJson::new(from.stderr)];
        let mut logs_gone = false;
        let ending = follow(checkout, id, &mut offsets, keep_following, &mut |event| {
            match event {
                Event::Bytes { stream, bytes, .. } => {
                    streams[stream as usize].bytes.extend_from_slice(bytes)
                }
                Event::Expired { stream, from, to } => {
                    streams[stream as usize].expired.push((from, to))
                }
                Event::Truncated { stream, at } => streams[stream as usize].truncated_at = Some(at),
                Event::LogsGone => logs_gone = true,
            }
            Ok(())
        });
        let ending = ending.map_err(|error| follow_error(selector, error))?;
        let record = match &ending {
            Ending::Settled(record) | Ending::Open(record) => record,
        };
        let payload = serde_json::to_value(LogsPayload {
            schema: LOGS_SCHEMA,
            schema_version: 1,
            run: RunJson::of(record),
            settled: matches!(ending, Ending::Settled(_)),
            logs_available: !logs_gone,
            stdout: streams[0].view(offsets.stdout),
            stderr: streams[1].view(offsets.stderr),
        })
        .unwrap_or_default();
        return match ending {
            Ending::Settled(record) if keep_following && record.exit_code() != 0 => {
                Err(RunnerError::RunControl {
                    code: record.exit_code(),
                    detail: format!(
                        "run {} settled as {} (exit {})",
                        record.view.run_id,
                        record.view.state,
                        record.exit_code()
                    ),
                    details_json: payload.to_string(),
                })
            }
            _ => Ok(payload.to_string()),
        };
    } else {
        let mut stdout = std::io::stdout();
        let mut stderr = std::io::stderr();
        follow(
            checkout,
            id,
            &mut offsets,
            keep_following,
            &mut |event| match event {
                Event::Bytes { stream, bytes, .. } => {
                    let out: &mut dyn Write = match stream {
                        Stream::Stdout => &mut stdout,
                        Stream::Stderr => &mut stderr,
                    };
                    out.write_all(bytes).and_then(|()| out.flush())
                }
                Event::Expired { stream, from, to } => {
                    eprintln!(
                        "effigy: run {id} {} bytes {from}..{to} expired before they were read",
                        stream.name()
                    );
                    Ok(())
                }
                Event::Truncated { stream, at } => {
                    eprintln!(
                        "effigy: run {id} {} log is truncated at byte {at}: a log write failed",
                        stream.name()
                    );
                    Ok(())
                }
                Event::LogsGone => {
                    eprintln!(
                        "effigy: run {id} kept no output log (it ran without `--run-id`, its \
                     output went to a terminal, or retention removed it); its outcome is below"
                    );
                    Ok(())
                }
            },
        )
        .map_err(|error| follow_error(selector, error))?
    };
    match ending {
        Ending::Settled(record) if keep_following => {
            let code = record.exit_code();
            if code != 0 {
                eprintln!(
                    "effigy: run {} settled as {} (exit {code})",
                    record.view.run_id, record.view.state
                );
                return Err(RunnerError::RunSettled { code });
            }
            Ok(String::new())
        }
        _ => Ok(String::new()),
    }
}

struct StreamJson {
    from: u64,
    bytes: Vec<u8>,
    expired: Vec<(u64, u64)>,
    truncated_at: Option<u64>,
}

impl StreamJson {
    fn new(from: u64) -> Self {
        Self {
            from,
            bytes: Vec::new(),
            expired: Vec::new(),
            truncated_at: None,
        }
    }

    fn view(&self, next: u64) -> StreamView {
        StreamView {
            from: self.from,
            next_offset: next,
            data_base64: base64::engine::general_purpose::STANDARD.encode(&self.bytes),
            expired: self
                .expired
                .iter()
                .map(|&(from, to)| ExpiredRange { from, to })
                .collect(),
            truncated_at: self.truncated_at,
        }
    }
}

/// Handle a parked sentinel inside `effigy run stop <run>`: re-inventory its
/// process groups and, only when they are proven empty, clear a dead sentinel's
/// snapshot or ask a live sentinel to drop its gates. Never signals task
/// processes.
fn stop_parked(
    checkout: &Path,
    run_id: &str,
    record: Option<&RunRecord>,
    wait: Duration,
    policy: PipePolicy,
    json: bool,
) -> Result<String, RunnerError> {
    let root = checkout_effects_root(checkout)?;
    match effigy_kernel::supervise::park::request_release(root, run_id, policy) {
        Ok(ReleaseOutcome::ClearedDeadSentinel {
            run,
            task,
            checkout: _,
            sentinel_pid,
        }) => {
            if let Some(record) = record {
                let refreshed = match record.refresh() {
                    Lookup::Found(now) => Some(*now),
                    _ => None,
                };
                let target = refreshed.as_ref().unwrap_or(record);
                if is_unacknowledged_residue(target) {
                    return clear_residue(target, json);
                }
                if json {
                    return Ok(json_text(&RunStopPayload::simple(
                        target,
                        "cleared-dead-sentinel",
                    )));
                }
            } else if json {
                return Ok(json_text(&ParkedStopPayload {
                    schema: RUN_SCHEMA,
                    schema_version: 1,
                    run: ParkedRunJson {
                        run_id: &run,
                        task: &task,
                        state: "cleared",
                    },
                    stop: "cleared-dead-sentinel",
                    sentinel_pid,
                    abandoned_pipe_holders: None,
                }));
            }
            Ok(format!(
                "run {run} cleared (task {task}, dead sentinel pid {sentinel_pid}); stale parked snapshot removed"
            ))
        }
        Ok(ReleaseOutcome::Requested {
            run,
            task,
            checkout: holder_checkout,
            sentinel_pid,
            abandoned_pipe_holders,
        }) => {
            if effigy_kernel::supervise::park::wait_released(root, &run, wait) {
                if let Some(record) = record {
                    let refreshed = match record.refresh() {
                        Lookup::Found(now) => Some(*now),
                        _ => None,
                    };
                    let target = refreshed.as_ref().unwrap_or(record);
                    if is_unacknowledged_residue(target) {
                        return clear_residue(target, json);
                    }
                    if json {
                        return Ok(json_text(&RunStopPayload {
                            schema: RUN_SCHEMA,
                            schema_version: 1,
                            run: RunJson::of(target),
                            stop: "released-parked",
                            abandoned_pipe_holders: abandoned_pipe_holders.then_some(true),
                            acknowledged_at_epoch_ms: None,
                            legacy_interpolation_notice: None,
                        }));
                    }
                } else if json {
                    return Ok(json_text(&ParkedStopPayload {
                        schema: RUN_SCHEMA,
                        schema_version: 1,
                        run: ParkedRunJson {
                            run_id: &run,
                            task: &task,
                            state: "released",
                        },
                        stop: "released-parked",
                        sentinel_pid,
                        abandoned_pipe_holders: abandoned_pipe_holders.then_some(true),
                    }));
                }
                return Ok(format!(
                    "run {run} released (task {task}, sentinel pid {sentinel_pid}); custody dropped"
                ));
            }
            let holder = parked_holder(checkout, &run);
            let named = holder
                .as_ref()
                .map(|holder| holder.named())
                .unwrap_or_else(|| {
                    format!("run {run} sentinel pid {sentinel_pid} still holds the gate")
                });
            let command = holder
                .as_ref()
                .map(ParkedHolder::stop_command)
                .unwrap_or_else(|| format!("effigy run stop {run}"));
            Err(RunnerError::RunControl {
                code: 1,
                detail: format!(
                    "{named}; the release request was written and no signal was sent. Wait for \
                     that sentinel to drop its gates, or retry `{command}`. An older sentinel \
                     that never wrote a parked snapshot cannot handle the request"
                ),
                details_json: json_text(&ParkedPendingPayload {
                    schema: RUN_SCHEMA,
                    schema_version: 1,
                    run: &run,
                    task: &task,
                    checkout: &holder_checkout,
                    sentinel_pid,
                    stop: "pending",
                    holder: holder.as_ref().map(HolderView::of),
                    stop_command: &command,
                }),
            })
        }
        Err(error) => Err(RunnerError::task_invocation(error.to_string())),
    }
}

/// Clear verified-dead `closed` + `incomplete` residue on a durable run inside
/// `effigy run stop <run>` by recording `runs.residue_ack`. Never signals.
fn clear_residue(record: &RunRecord, json: bool) -> Result<String, RunnerError> {
    let outcome = acknowledge_run(record)?;
    let legacy_notice = outcome.legacy_interpolation_recorded.then_some(
        "the journal records retired Compose interpolation; run `effigy doctor` for manual cleanup instructions",
    );
    let refreshed = match record.refresh() {
        Lookup::Found(now) => Some(*now),
        _ => None,
    };
    let target = refreshed.as_ref().unwrap_or(record);
    if json {
        return Ok(json_text(&RunStopPayload {
            schema: RUN_SCHEMA,
            schema_version: 1,
            run: RunJson::of(target),
            stop: "cleared-residue",
            abandoned_pipe_holders: None,
            acknowledged_at_epoch_ms: Some(outcome.acknowledged_at_ms),
            legacy_interpolation_notice: legacy_notice,
        }));
    }
    let task_note = if record.task.is_empty() {
        String::new()
    } else {
        format!(" (task {})", record.task)
    };
    let mut text = format!(
        "run {}{} residue cleared (stop: cleared-residue)",
        outcome.run, task_note
    );
    if let Some(notice) = legacy_notice {
        text.push_str(&format!("\nwarning: {notice}"));
    }
    Ok(text)
}

fn parked_holder(
    checkout: &Path,
    run: &str,
) -> Option<effigy_kernel::supervise::park::ParkedHolder> {
    let root = checkout_effects_root(checkout).ok()?;
    effigy_kernel::supervise::park::read_snapshot(root, run)
        .ok()
        .flatten()
}

/// Custody as observed now, not as the caller's retained record observed
/// it at lookup (effigy#1361): `stop_foreground` keeps its record across
/// signalling and waiting, so an owner that exits in between must not be
/// reported from the stale observation. A refresh that cannot answer
/// keeps the recorded gate and holder but states the owner unverified,
/// never the stale live/gone verdict.
fn fresh_retained_custody(record: &RunRecord) -> Option<RetainedCustody> {
    match record.refresh() {
        Lookup::Found(now) if now.foreground() => now.retained_custody(),
        _ => record.retained_custody().map(|mut custody| {
            custody.owner = "unverified";
            custody
        }),
    }
}

/// The retained-custody sentence for a held foreground gate with no
/// readable parked snapshot (effigy#1361): what still holds the gate, what
/// the snapshot read proved (absent or unreadable), and the supported next
/// step. The cause is qualified: a held gate and a gone owner do not prove
/// which processes, if any, still delay the sentinel, so the child-process
/// recovery is offered conditionally and never as a signal target. Names
/// only custody the record observed; it fabricates no sentinel pid.
fn retained_custody_note(
    record: &RunRecord,
    snapshot: &ParkedSnapshot,
) -> Option<(String, RetainedCustody, &'static str)> {
    let custody = fresh_retained_custody(record)?;
    let run = &record.view.run_id;
    let (snapshot_state, snapshot_clause) = match snapshot {
        ParkedSnapshot::Present(_) => return None,
        ParkedSnapshot::Absent => (
            "absent",
            format!(
                "no parked snapshot was found, so parked release via `effigy run stop {run}` \
                 applies only once the sentinel has parked and published one"
            ),
        ),
        ParkedSnapshot::Unreadable(error) => (
            "unreadable",
            format!(
                "the parked snapshot could not be read ({error}), so parked release via \
                 `effigy run stop {run}` may apply if the sentinel has parked"
            ),
        ),
    };
    let cause = if custody.owner == "gone" {
        ". The sentinel may still be holding custody while it settles the run, for example \
         waiting for surviving child processes that still hold its watch-pipe peer. If such \
         processes remain, stopping them through their own owner may let the sentinel settle \
         and release custody cleanly"
    } else {
        ""
    };
    Some((
        format!(
            "Retained custody: foreground gate `{}` for task `{}` is still held (recorded \
             holder pid {}, owner {}); {snapshot_clause}{cause}. Inspect live custody with \
             `effigy run status {run}`",
            custody.gate, custody.task, custody.holder_pid, custody.owner,
        ),
        custody,
        snapshot_state,
    ))
}

fn parked_or_unknown(record: &RunRecord, reason: &str) -> RunnerError {
    let run = record.view.run_id.clone();
    let snapshot = record.parked_snapshot_observed();
    if let ParkedSnapshot::Present(holder) = &snapshot {
        return RunnerError::RunControl {
            code: 1,
            detail: format!(
                "run `{run}`: outcome unknown, because runtime evidence cannot be verified ({reason}). \
                 Holder: {}. No signal was sent. Recheck or release with `{}`",
                holder.named(),
                holder.stop_command()
            ),
            details_json: json_text(&UnknownHolderPayload {
                schema: RUN_SCHEMA,
                schema_version: 1,
                selector: &run,
                state: "unknown",
                reason,
                holder: HolderView::of(holder),
                stop_command: holder.stop_command(),
            }),
        };
    }
    if let Some((note, custody, snapshot_state)) = retained_custody_note(record, &snapshot) {
        return RunnerError::RunControl {
            code: 1,
            detail: format!(
                "run `{run}`: outcome unknown, because runtime evidence cannot be verified \
                 ({reason}). {note}"
            ),
            details_json: json_text(&UnknownCustodyPayload {
                schema: RUN_SCHEMA,
                schema_version: 1,
                selector: &run,
                state: "unknown",
                reason,
                retained_custody: CustodyView::of(&custody, snapshot_state),
            }),
        };
    }
    unknown(&run, reason)
}

/// A foreground stop whose signal was delivered to the verified owner, but
/// whose custody gate is still held past the wait window. Unlike the
/// un-signalled `parked_or_unknown` / `unknown` paths, this must never claim
/// the run is unaffected or that no signal was sent: the signal went out,
/// and the caller must recheck cancellation with `effigy run status`.
/// (effigy#1259)
fn signalled_pending_custody(record: &RunRecord, wait: Duration, reason: &str) -> RunnerError {
    let run = record.view.run_id.clone();
    let snapshot = record.parked_snapshot_observed();
    if let ParkedSnapshot::Present(holder) = &snapshot {
        return RunnerError::RunControl {
            code: 1,
            detail: format!(
                "run `{run}`: outcome unknown, because runtime evidence cannot be verified ({reason}). \
                 The stop signal was delivered to the verified foreground owner, but custody has not \
                 released its gate within {} ms; recheck cancellation with `effigy run status {run}`. \
                 Holder: {}. Recheck or release with `{}`",
                wait.as_millis(),
                holder.named(),
                holder.stop_command()
            ),
            details_json: json_text(&UnknownHolderPayload {
                schema: RUN_SCHEMA,
                schema_version: 1,
                selector: &run,
                state: "unknown",
                reason,
                holder: HolderView::of(holder),
                stop_command: holder.stop_command(),
            }),
        };
    }
    if let Some((note, custody, snapshot_state)) = retained_custody_note(record, &snapshot) {
        return RunnerError::RunControl {
            code: 1,
            detail: format!(
                "run `{run}`: outcome unknown, because runtime evidence cannot be verified \
                 ({reason}). The stop signal was delivered to the verified foreground owner, \
                 but custody has not released its gate within {} ms; recheck cancellation \
                 with `effigy run status {run}`. {note}",
                wait.as_millis(),
            ),
            details_json: json_text(&UnknownCustodyPayload {
                schema: RUN_SCHEMA,
                schema_version: 1,
                selector: &run,
                state: "unknown",
                reason,
                retained_custody: CustodyView::of(&custody, snapshot_state),
            }),
        };
    }
    RunnerError::RunControl {
        code: 1,
        detail: format!(
            "run `{run}`: outcome unknown, because runtime evidence cannot be verified ({reason}). \
             The stop signal was delivered to the verified foreground owner, but custody has not \
             released its gate within {} ms; recheck cancellation with `effigy run status {run}`",
            wait.as_millis(),
        ),
        details_json: json_text(&UnknownPayload {
            schema: RUN_SCHEMA,
            schema_version: 1,
            selector: &run,
            state: "unknown",
            reason,
        }),
    }
}

fn find(checkout: &Path, selector: &str) -> Result<RunRecord, RunnerError> {
    match resolve_in(checkout, selector)? {
        Lookup::Found(record) => Ok(*record),
        Lookup::NotFound => Err(not_found(selector)),
        Lookup::Unknown(reason) => Err(unknown(selector, &reason)),
    }
}

fn follow_error(selector: &str, error: FollowError) -> RunnerError {
    match error {
        FollowError::NotFound => not_found(selector),
        FollowError::Unknown(reason) => unknown(selector, &reason),
        FollowError::Lost(error) => RunnerError::RunControl {
            code: 1,
            detail: format!(
                "the output stream for run `{selector}` closed ({error}); the run is unaffected. \
                 Resume with `effigy run logs {selector} --follow` and the offsets you received"
            ),
            details_json: String::new(),
        },
    }
}

fn not_found(selector: &str) -> RunnerError {
    RunnerError::RunControl {
        code: 1,
        detail: format!(
            "run `{selector}`: not recorded (foreground or expired); no live holder or retained journal record was found"
        ),
        details_json: json_text(&NotFoundPayload {
            schema: RUN_SCHEMA,
            schema_version: 1,
            selector,
            state: "not-found",
            recording: "not-recorded",
        }),
    }
}

fn unknown(selector: &str, reason: &str) -> RunnerError {
    RunnerError::RunControl {
        code: 1,
        detail: format!(
            "run `{selector}`: outcome unknown, because runtime evidence cannot be verified ({reason}). \
             The run itself is unaffected; check it with `effigy run status {selector}`"
        ),
        details_json: json_text(&UnknownPayload {
            schema: RUN_SCHEMA,
            schema_version: 1,
            selector,
            state: "unknown",
            reason,
        }),
    }
}

/// A run as the envelopes report it: the journal view, plus its task and the
/// exit code the record proves. `exit_code` is always present (null when
/// unproven), so it replaces the view's skipped-when-absent key.
#[derive(Serialize)]
struct RunJson<'a> {
    #[serde(flatten)]
    view: &'a RunView,
    task: &'a str,
    exit_code: Option<i32>,
}

impl<'a> RunJson<'a> {
    fn of(record: &'a RunRecord) -> Self {
        Self {
            view: &record.view,
            task: &record.task,
            exit_code: if record.is_terminal_record() {
                record.view.exit_code
            } else if record.terminal() {
                Some(record.exit_code())
            } else {
                None
            },
        }
    }
}

/// A run after a foreground stop. The owner was signalled, so no state or pid
/// is recorded: these keys replace the view's own.
#[derive(Serialize)]
struct UnrecordedRunJson<'a> {
    #[serde(flatten)]
    run: RunJson<'a>,
    state: &'static str,
    pid: Option<u32>,
}

/// The host or checkout listing. `coverage` says what the listing could see.
#[derive(Serialize)]
struct RunsPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    scope: &'static str,
    runs: Vec<RunJson<'a>>,
    coverage: RunsCoverage<'a>,
}

#[derive(Serialize)]
struct RunsCoverage<'a> {
    kind: &'static str,
    observed_roots: usize,
    complete: bool,
    omitted: &'a [String],
}

#[derive(Serialize)]
struct RunPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    run: RunJson<'a>,
}

/// A stop response, or the pending stop a timed-out wait reports.
#[derive(Serialize)]
struct RunStopPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    run: RunJson<'a>,
    stop: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    abandoned_pipe_holders: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acknowledged_at_epoch_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy_interpolation_notice: Option<&'static str>,
}

impl<'a> RunStopPayload<'a> {
    fn simple(record: &'a RunRecord, stop: &'static str) -> Self {
        Self {
            schema: RUN_SCHEMA,
            schema_version: 1,
            run: RunJson::of(record),
            stop,
            abandoned_pipe_holders: None,
            acknowledged_at_epoch_ms: None,
            legacy_interpolation_notice: None,
        }
    }
}

/// A foreground run settled by its sentinel, which may not have recorded an outcome.
#[derive(Serialize)]
struct SentinelStopPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    run: RunJson<'a>,
    stop: &'static str,
    custody: &'static str,
    settlement: &'static str,
}

#[derive(Serialize)]
struct ForegroundStopPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    run: UnrecordedRunJson<'a>,
    stop: &'static str,
    custody: &'static str,
    outcome: &'static str,
}

#[derive(Serialize)]
struct StreamView {
    from: u64,
    next_offset: u64,
    data_base64: String,
    expired: Vec<ExpiredRange>,
    truncated_at: Option<u64>,
}

#[derive(Serialize)]
struct ExpiredRange {
    from: u64,
    to: u64,
}

#[derive(Serialize)]
struct ForegroundLogsPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    run: RunJson<'a>,
    settled: bool,
    logs_available: bool,
    reason: &'static str,
    stdout: StreamView,
    stderr: StreamView,
}

#[derive(Serialize)]
struct LogsPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    run: RunJson<'a>,
    settled: bool,
    logs_available: bool,
    stdout: StreamView,
    stderr: StreamView,
}

#[derive(Serialize)]
struct ParkedRunJson<'a> {
    run_id: &'a str,
    task: &'a str,
    state: &'static str,
}

#[derive(Serialize)]
struct ParkedStopPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    run: ParkedRunJson<'a>,
    stop: &'static str,
    sentinel_pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    abandoned_pipe_holders: Option<bool>,
}

#[derive(Serialize)]
struct ParkedPendingPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    run: &'a str,
    task: &'a str,
    checkout: &'a str,
    sentinel_pid: u32,
    stop: &'static str,
    holder: Option<HolderView<'a>>,
    stop_command: &'a str,
}

/// The parked holder a pending release or an unknown outcome names.
#[derive(Serialize)]
struct HolderView<'a> {
    run: &'a str,
    task: &'a str,
    sentinel_pid: u32,
    owner_pid: u32,
    checkout: &'a str,
    state: &'a str,
}

impl<'a> HolderView<'a> {
    fn of(holder: &'a ParkedHolder) -> Self {
        Self {
            run: &holder.run,
            task: &holder.task,
            sentinel_pid: holder.sentinel_pid,
            owner_pid: holder.owner_pid,
            checkout: &holder.checkout,
            state: &holder.state,
        }
    }
}

/// Retained foreground custody for an unknown outcome with no readable
/// parked snapshot (effigy#1361). Additive over the unknown envelope:
/// `selector`, `state` and `reason` keep their existing meanings.
#[derive(Serialize)]
struct UnknownCustodyPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    selector: &'a str,
    state: &'static str,
    reason: &'a str,
    retained_custody: CustodyView<'a>,
}

/// The still-held foreground gate and its recorded holder. Diagnostics
/// only: no pid here is a signal target. `parked_snapshot` is what the
/// snapshot read proved: `absent` or `unreadable` on this branch.
#[derive(Serialize)]
struct CustodyView<'a> {
    holder_pid: u32,
    owner: &'a str,
    gate: &'a str,
    task: &'a str,
    parked_snapshot: &'a str,
}

impl<'a> CustodyView<'a> {
    fn of(custody: &'a RetainedCustody, parked_snapshot: &'a str) -> Self {
        Self {
            holder_pid: custody.holder_pid,
            owner: custody.owner,
            gate: &custody.gate,
            task: &custody.task,
            parked_snapshot,
        }
    }
}

#[derive(Serialize)]
struct UnknownHolderPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    selector: &'a str,
    state: &'static str,
    reason: &'a str,
    holder: HolderView<'a>,
    stop_command: String,
}

#[derive(Serialize)]
struct NotFoundPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    selector: &'a str,
    state: &'static str,
    recording: &'static str,
}

#[derive(Serialize)]
struct UnknownPayload<'a> {
    schema: &'static str,
    schema_version: u8,
    selector: &'a str,
    state: &'static str,
    reason: &'a str,
}

#[cfg(test)]
mod tests;
