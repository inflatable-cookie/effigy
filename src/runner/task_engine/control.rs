//! Generic run control over checkout journals and live foreground gates.
//! Durable runs retain outcomes and logs; foreground diagnostics exist only
//! while custody holds a gate. Reads are pure (R2). Foreground stop never
//! opens a journal or reconstructs signalling authority from old gate bytes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use effigy_kernel::custody::Stream;
use effigy_kernel::gate::{ForegroundHolder, Gate};
use effigy_kernel::id::{ResourceKind, RunId};
use effigy_kernel::observe::Observed;
use effigy_kernel::run::{Fence, LogRead, Phase, Request, RequestAction, RunSummary};
use effigy_kernel::store::Store;

use super::kernel::{self, TaskSettlement};
use super::status::{project_foreground, project_run, project_terminal, RunView};
use super::RunKey;
use crate::runner::error::RunnerError;

const KERNEL_PROCESS: &str = "kernel:process";

/// One run as the journal and its owner gate report it now.
#[derive(Debug, Clone)]
pub(in crate::runner) struct RunRecord {
    pub(in crate::runner) id: RunId,
    /// Bound once by lookup; stop and logs retain this checkout generation.
    pub(super) root: effigy_kernel::root::StateRoot,
    /// The root used to address the run, which may differ from its state owner.
    invocation_root: Option<PathBuf>,
    source: RunSource,
    pub(in crate::runner) view: RunView,
    /// The selector the run was admitted for.
    pub(in crate::runner) task: String,
}

/// Foreground custody a held gate still proves: which gate, for which task,
/// naming which recorded holder pid, and whether that holder is live, gone
/// or unverified. Diagnostics only; it grants no signal authority.
#[derive(Debug, Clone)]
pub(in crate::runner) struct RetainedCustody {
    pub(in crate::runner) holder_pid: u32,
    /// `live`, `gone`, or `unverified`, as the holder observation proved.
    pub(in crate::runner) owner: &'static str,
    pub(in crate::runner) gate: String,
    pub(in crate::runner) task: String,
}

/// What a parked-snapshot read proved for one run.
#[derive(Debug, Clone)]
pub(in crate::runner) enum ParkedSnapshot {
    Present(effigy_kernel::supervise::park::ParkedHolder),
    /// No snapshot file was found.
    Absent,
    /// A snapshot read failed; its holder can neither be named nor ruled out.
    Unreadable(String),
}

#[derive(Debug, Clone)]
enum RunSource {
    Journal(RunSummary),
    Foreground(ForegroundHolder),
    /// A foreground run's terminal evidence from its checkout journal.
    Terminal(effigy_kernel::run::TerminalRecord),
}

impl RunRecord {
    pub(in crate::runner) fn summary(&self) -> Option<&RunSummary> {
        match &self.source {
            RunSource::Journal(summary) => Some(summary),
            RunSource::Foreground(_) | RunSource::Terminal(_) => None,
        }
    }
    pub(in crate::runner) fn foreground(&self) -> bool {
        matches!(self.source, RunSource::Foreground(_))
    }

    /// Live foreground custody this record still carries, when its gate is
    /// held and no parked snapshot names the holder (effigy#1361). The
    /// recorded holder pid is the gate body's writer, verified afresh by the
    /// holder observation; it is never presented as a sentinel pid or a
    /// signal target.
    pub(in crate::runner) fn retained_custody(&self) -> Option<RetainedCustody> {
        let RunSource::Foreground(holder) = &self.source else {
            return None;
        };
        let owner = match &holder.holder.state {
            Observed::Verified(
                effigy_kernel::ident::ProcessState::Active
                | effigy_kernel::ident::ProcessState::Stopped,
                _,
            ) => "live",
            // A zombie has exited and cannot act; only its parent's reap
            // is outstanding, so it is gone, not unverified (contract 018).
            Observed::Absent(_)
            | Observed::Verified(effigy_kernel::ident::ProcessState::Zombie, _) => "gone",
            _ => "unverified",
        };
        Some(RetainedCustody {
            holder_pid: holder.holder.pid,
            owner,
            gate: holder.coordinates.gate.label(),
            task: holder.coordinates.task.task().to_owned(),
        })
    }

    /// What a read of the parked snapshot proved. A read error is unreadable
    /// evidence, never absence: the sentinel may already be parked while
    /// snapshot publication or reading fails (effigy#1361).
    pub(in crate::runner) fn parked_snapshot_observed(&self) -> ParkedSnapshot {
        match effigy_kernel::supervise::park::read_snapshot(&self.root, &self.view.run_id) {
            Ok(Some(holder)) => ParkedSnapshot::Present(holder),
            Ok(None) => ParkedSnapshot::Absent,
            Err(error) => ParkedSnapshot::Unreadable(error.to_string()),
        }
    }
    /// A terminal-record run: settled, with no live owner and no recoverable
    /// process identity.
    pub(in crate::runner) fn is_terminal_record(&self) -> bool {
        matches!(self.source, RunSource::Terminal(_))
    }
    pub(in crate::runner) fn closed(&self) -> bool {
        match &self.source {
            RunSource::Terminal(_) => true,
            _ => self
                .summary()
                .is_some_and(|summary| summary.phase == Phase::Closed),
        }
    }
    /// The time this run is ordered by in `effigy runs`.
    pub(in crate::runner) fn sort_time(&self) -> i64 {
        match &self.source {
            RunSource::Journal(summary) => summary.created_at_ms,
            RunSource::Foreground(_) => i64::MAX,
            RunSource::Terminal(record) => record.closed_at_ms,
        }
    }
    /// This observation says only that custody released its gate, never
    /// that the foreground workload succeeded or produced a retained result.
    pub(in crate::runner) fn foreground_released(&self) -> bool {
        let RunSource::Foreground(holder) = &self.source else {
            return false;
        };
        matches!(
            holder.released(&kernel::observe()),
            Observed::Verified(true, _)
        )
    }
    pub(in crate::runner) fn refresh(&self) -> Lookup {
        lookup_at(&kernel::observe(), &self.root, self.id)
            .with_invocation_root(self.invocation_root.as_deref())
    }
    /// The run's workload process, read from this record's own journal: a poll
    /// pays one read here, not another lookup (effigy#339).
    pub(in crate::runner) fn workload_process(&self) -> Observed<Option<i64>> {
        workload_process_in(&self.root, self.id)
    }
    pub(in crate::runner) fn effects(&self) -> Observed<Vec<effigy_kernel::run::Effect>> {
        effects_in(&self.root, self.id)
    }
    pub(in crate::runner) fn read_log(
        &self,
        sequence: i64,
        stream: Stream,
        offset: u64,
        max: usize,
    ) -> Observed<LogRead> {
        effigy_kernel::run::read_log(
            &kernel::observe(),
            &self.root,
            self.id,
            sequence,
            stream,
            offset,
            max,
        )
    }

    /// Closed, or open with a free owner gate: either way it will make no
    /// more progress by itself.
    pub(in crate::runner) fn terminal(&self) -> bool {
        matches!(self.view.state.as_str(), "interrupted") || self.closed()
    }

    /// The run's own result as a process exit code.
    pub(in crate::runner) fn exit_code(&self) -> i32 {
        match self.view.exit_code {
            Some(code) if self.closed() => code,
            _ => 1,
        }
    }
}

#[derive(Debug)]
pub(in crate::runner) enum Lookup {
    Found(Box<RunRecord>),
    NotFound,
    /// The journal could not be observed (R3).
    Unknown(String),
}

impl Lookup {
    fn with_invocation_root(mut self, root: Option<&Path>) -> Self {
        if let (Self::Found(record), Some(root)) = (&mut self, root) {
            record.invocation_root = Some(root.to_path_buf());
        }
        self
    }
}

/// A run id, else a `--run-id` key, in `checkout`. A string that is a valid
/// run id is read as one; a key is read through the id it derives.
pub(in crate::runner) fn resolve_in(
    checkout: &Path,
    selector: &str,
) -> Result<Lookup, RunnerError> {
    if let Ok(id) = selector.parse::<RunId>() {
        match lookup_checkout(checkout, id) {
            Lookup::NotFound => {}
            result => return Ok(result),
        }
    }
    match RunKey::parse(selector) {
        Ok(key) => Ok(lookup_key_in(checkout, &key)),
        Err(_) => selector
            .parse::<RunId>()
            .map(|_| Lookup::NotFound)
            .map_err(|_| {
                RunnerError::task_invocation(format!(
                    "`{selector}` is neither a run id nor a run key"
                ))
            }),
    }
}

fn lookup_key_at(
    cx: &effigy_kernel::ctx::ObserveContext,
    root: &effigy_kernel::root::StateRoot,
    key: &RunKey,
) -> Lookup {
    let namespace = match key.namespace(cx, root) {
        Ok(namespace) => namespace,
        Err(error) => return Lookup::Unknown(error.to_string()),
    };
    // One read answers every id the key derives: a poll is one cheap read.
    let reader = match Store::read(cx, root) {
        Observed::Verified(reader, _) => reader,
        Observed::Absent(_) => return Lookup::NotFound,
        Observed::Unknown(reason) => return Lookup::Unknown(journal_unknown(root, &reason)),
    };
    let mut found = None;
    for id in namespace.ids {
        match effigy_kernel::run::summary(&reader, id) {
            Observed::Verified(summary, _) => {
                if found.is_some() {
                    return Lookup::Unknown(format!(
                        "key `{}` names multiple retained runs in {}",
                        key.key(),
                        root.owning_directory().path().display()
                    ));
                }
                found = Some(record(cx, root, summary));
            }
            Observed::Absent(_) => {}
            Observed::Unknown(reason) => return Lookup::Unknown(journal_unknown(root, &reason)),
        }
    }
    found.map_or(Lookup::NotFound, |row| Lookup::Found(Box::new(row)))
}

/// A journal read that could not answer, named by its checkout.
fn journal_unknown(
    root: &effigy_kernel::root::StateRoot,
    reason: &effigy_kernel::observe::UnknownReason,
) -> String {
    format!("{}: {reason}", root.path().display())
}

/// A key's run in one checkout. Peer worktrees are never scanned: a lookup
/// that read every sibling journal held a poll at 90% CPU for 75 minutes
/// (effigy#339, Q-011). `runs --all` is the cross-checkout view.
fn lookup_key_in(checkout: &Path, key: &RunKey) -> Lookup {
    let cx = kernel::observe();
    match kernel::observe_root(&cx, checkout) {
        Observed::Verified(root, _) => {
            lookup_key_at(&cx, &root, key).with_invocation_root(Some(checkout))
        }
        Observed::Absent(_) => Lookup::NotFound,
        Observed::Unknown(reason) => Lookup::Unknown(format!("{}: {reason}", checkout.display())),
    }
}

/// A caller already resolved the owning checkout. Absence or uncertainty
/// there never falls through to another checkout or the machine store.
pub(in crate::runner) fn lookup_checkout(checkout: &Path, id: RunId) -> Lookup {
    let cx = kernel::observe();
    match kernel::observe_root(&cx, checkout) {
        Observed::Verified(root, _) => {
            lookup_at(&cx, &root, id).with_invocation_root(Some(checkout))
        }
        Observed::Absent(_) => Lookup::NotFound,
        Observed::Unknown(reason) => Lookup::Unknown(format!("{}: {reason}", checkout.display())),
    }
}

/// One run in one journal: one `Store::read`, then the run's row and, when
/// there is none, its terminal record from that same reader.
fn lookup_at(
    cx: &effigy_kernel::ctx::ObserveContext,
    root: &effigy_kernel::root::StateRoot,
    id: RunId,
) -> Lookup {
    let foreground = match foreground_records(cx, root) {
        Ok(rows) => rows.into_iter().find(|row| row.id == id),
        Err(reason) => return Lookup::Unknown(reason),
    };
    let reader = match Store::read(cx, root) {
        Observed::Verified(reader, _) => reader,
        Observed::Absent(_) => {
            return match foreground {
                Some(row) => Lookup::Found(Box::new(row)),
                None => Lookup::NotFound,
            }
        }
        Observed::Unknown(reason) => {
            return match foreground {
                Some(row) => Lookup::Found(Box::new(row)),
                // The journal is unreadable, so the observation stays unknown,
                // never absent.
                None => Lookup::Unknown(journal_unknown(root, &reason)),
            };
        }
    };
    let durable = match effigy_kernel::run::summary(&reader, id) {
        Observed::Verified(summary, _) => Some(record(cx, root, summary)),
        Observed::Absent(_) => None,
        Observed::Unknown(reason) => return Lookup::Unknown(journal_unknown(root, &reason)),
    };
    match (foreground, durable) {
        (Some(_), Some(_)) => Lookup::Unknown(format!(
            "run {id} has conflicting foreground and journal evidence"
        )),
        (Some(row), None) => Lookup::Found(Box::new(row)),
        (None, Some(record)) => Lookup::Found(Box::new(record)),
        // The terminal record is the foreground run's post-exit evidence.
        (None, None) => match effigy_kernel::run::terminal_record(&reader, id) {
            Observed::Verified(Some(record), _) => Lookup::Found(Box::new(RunRecord {
                id,
                root: root.clone(),
                invocation_root: None,
                view: project_terminal(&record),
                task: record.task.clone(),
                source: RunSource::Terminal(record),
            })),
            Observed::Verified(None, _) | Observed::Absent(_) => Lookup::NotFound,
            Observed::Unknown(reason) => Lookup::Unknown(journal_unknown(root, &reason)),
        },
    }
}

/// Project a checkout journal's terminal record into the run listing.
fn terminal_record(
    state: &effigy_kernel::root::StateRoot,
    terminal: effigy_kernel::run::TerminalRecord,
) -> RunRecord {
    RunRecord {
        id: terminal
            .run_id
            .parse::<RunId>()
            .unwrap_or_else(|_| RunId::new(0, [0; 10]).expect("fixed run id")),
        root: state.clone(),
        invocation_root: None,
        view: project_terminal(&terminal),
        task: terminal.task.clone(),
        source: RunSource::Terminal(terminal),
    }
}

fn foreground_records(
    cx: &effigy_kernel::ctx::ObserveContext,
    root: &effigy_kernel::root::StateRoot,
) -> Result<Vec<RunRecord>, String> {
    let rows = match Gate::foreground_holders(cx, root) {
        Observed::Verified(rows, _) => rows,
        Observed::Absent(_) => return Ok(Vec::new()),
        Observed::Unknown(reason) => {
            return Err(format!(
                "{}: foreground custody unavailable: {reason}",
                root.path().display()
            ))
        }
    };
    let mut unique = std::collections::BTreeMap::new();
    for row in rows {
        let Some(id) = row
            .holder
            .run
            .as_ref()
            .and_then(|run| run.parse::<RunId>().ok())
        else {
            return Err("foreground holder has no readable run id".into());
        };
        if let Some(previous) = unique.get(&id.to_string()) {
            let previous: &RunRecord = previous;
            if let RunSource::Foreground(old) = &previous.source {
                if old.coordinates.owner != row.coordinates.owner
                    || old.holder.pid != row.holder.pid
                    || old.holder.start != row.holder.start
                    || old.holder.boot != row.holder.boot
                {
                    return Err(format!("run {id} has conflicting foreground holders"));
                }
            }
            continue;
        }
        unique.insert(
            id.to_string(),
            RunRecord {
                id,
                root: root.clone(),
                invocation_root: None,
                view: project_foreground(&row, id.to_string()),
                task: row.coordinates.task.task().to_owned(),
                source: RunSource::Foreground(row),
            },
        );
    }
    Ok(unique.into_values().collect())
}

fn record(
    cx: &effigy_kernel::ctx::ObserveContext,
    root: &effigy_kernel::root::StateRoot,
    summary: RunSummary,
) -> RunRecord {
    let gate = match (&summary.invocation, summary.phase) {
        (_, Phase::Closed) => None,
        (Some(invocation), _) => Some(Gate::probe(cx, root, &invocation.spec().owner)),
        (None, _) => Some(Observed::Unknown(
            effigy_kernel::observe::UnknownReason::Inconsistent(
                "run invocation is unreadable".to_owned(),
            ),
        )),
    };
    let view = project_run(&summary, gate.as_ref());
    let task = summary
        .invocation
        .as_ref()
        .and_then(|invocation| invocation.spec().argv.first())
        .map(|label| label.to_string_lossy().into_owned())
        .unwrap_or_default();
    RunRecord {
        id: summary.id,
        root: root.clone(),
        invocation_root: None,
        source: RunSource::Journal(summary),
        view,
        task,
    }
}

/// The newest runs of tasks and QA groups, in the checkout at `root`, or on
/// the whole host when `root` is `None`. Internal lock sections are hidden.
#[derive(Debug)]
pub(in crate::runner) struct RunListing {
    pub runs: Vec<RunRecord>,
    pub omitted: Vec<String>,
    pub observed_roots: usize,
}

pub(in crate::runner) fn list(
    root: Option<&Path>,
    limit: usize,
) -> Result<RunListing, RunnerError> {
    let cx = kernel::observe();
    let mut omitted = Vec::new();
    let roots = match root {
        Some(path) => match kernel::observe_root(&cx, path) {
            Observed::Verified(root, _) => vec![root],
            Observed::Absent(_) => Vec::new(),
            Observed::Unknown(reason) => return Err(unreadable(&format!("{reason}"))),
        },
        None => {
            let view = kernel::known_roots_view(&cx)?;
            omitted = view.omitted;
            view.roots
        }
    };
    list_roots(&cx, roots, omitted, limit)
}

fn list_roots(
    cx: &effigy_kernel::ctx::ObserveContext,
    roots: Vec<effigy_kernel::root::StateRoot>,
    mut omitted: Vec<String>,
    limit: usize,
) -> Result<RunListing, RunnerError> {
    let observed_roots = roots.len();
    let mut records = Vec::new();
    for state in roots {
        match foreground_records(cx, &state) {
            Ok(rows) => records.extend(rows.into_iter().filter(|record| match &record.source {
                RunSource::Foreground(row) => {
                    row.coordinates.owner.kind() == ResourceKind::Task || row.coordinates.root
                }
                RunSource::Journal(_) | RunSource::Terminal(_) => false,
            })),
            Err(reason) => omitted.push(reason),
        }
        let reader = match Store::read(cx, &state) {
            Observed::Verified(reader, _) => Some(reader),
            Observed::Absent(_) => None,
            Observed::Unknown(reason) => {
                omitted.push(format!(
                    "{}: journal unavailable: {reason}",
                    state.path().display()
                ));
                None
            }
        };
        if let Some(reader) = &reader {
            match effigy_kernel::run::recent(reader, None, limit.saturating_mul(4).max(64)) {
                Observed::Verified(rows, _) => {
                    records.extend(
                        rows.into_iter()
                            .map(|summary| record(cx, &state, summary))
                            .filter(|record| {
                                record
                                    .summary()
                                    .and_then(|summary| summary.invocation.as_ref())
                                    .is_some_and(|invocation| {
                                        invocation.spec().owner.kind() == ResourceKind::Task
                                    })
                                    || record.task.starts_with("qa-group:")
                            }),
                    );
                }
                Observed::Absent(_) => {}
                Observed::Unknown(reason) => omitted.push(format!(
                    "{}: journal unavailable: {reason}",
                    state.path().display()
                )),
            }
            match effigy_kernel::run::terminal_records(reader, limit.max(64)) {
                Observed::Verified(terminals, _) => {
                    for terminal in terminals {
                        records.push(terminal_record(&state, terminal));
                    }
                }
                Observed::Absent(_) => {}
                Observed::Unknown(reason) => omitted.push(format!(
                    "{}: foreground terminal records unavailable: {reason}",
                    state.path().display()
                )),
            }
        }
    }
    records.sort_by_key(|record| std::cmp::Reverse((record.sort_time(), record.id.to_string())));
    records.truncate(limit);
    Ok(RunListing {
        runs: records,
        omitted,
        observed_roots,
    })
}

fn unreadable(reason: &str) -> RunnerError {
    RunnerError::task_invocation(format!("the run journal is unreadable: {reason}"))
}

/// A run's effects from one checkout's journal: a pure read (R2). A follower
/// binds the root once and keeps reading it, so a poll never re-resolves the
/// run (effigy#339).
pub(in crate::runner) fn effects_in(
    root: &effigy_kernel::root::StateRoot,
    id: RunId,
) -> Observed<Vec<effigy_kernel::run::Effect>> {
    match Store::read(&kernel::observe(), root) {
        Observed::Verified(reader, _) => effigy_kernel::run::effects(&reader, id),
        Observed::Absent(proof) => Observed::Absent(proof),
        Observed::Unknown(reason) => Observed::Unknown(reason),
    }
}

/// The last workload intent. Only pre-purpose journals interpret helper labels.
/// `None` until the workload has started.
fn workload_process_in(root: &effigy_kernel::root::StateRoot, id: RunId) -> Observed<Option<i64>> {
    effects_in(root, id).map(|effects| {
        effects
            .iter()
            .filter(|effect| effect.spec.kind == KERNEL_PROCESS)
            .filter(|effect| workload_intent(&effect.spec.payload))
            .map(|effect| effect.sequence)
            .next_back()
    })
}

// A present but unfamiliar purpose never falls back to a display label.
fn workload_intent(payload: &serde_json::Value) -> bool {
    match payload.get("purpose") {
        Some(purpose) => purpose == "workload",
        None => !matches!(
            payload.get("label").and_then(|v| v.as_str()),
            Some(super::admission::HOOK_LABEL | super::process::ENV_EXEC_LABEL)
        ),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn purpose_overrides_labels_and_only_missing_purpose_uses_legacy_labels() {
        use serde_json::json;
        for (payload, expected) in [
            (
                json!({"purpose":"workload", "label":"admission hook"}),
                true,
            ),
            (
                json!({"purpose":"workload", "label":"env-schema exec"}),
                true,
            ),
            (json!({"purpose":"auxiliary", "label":"build"}), false),
            (json!({"purpose":"setup", "label":"build"}), false),
            (json!({"purpose":null, "label":"build"}), false),
            (json!({"label":"admission hook"}), false),
            (json!({"label":"env-schema exec"}), false),
            (json!({"label":"build"}), true),
            (json!({}), true),
        ] {
            assert_eq!(super::workload_intent(&payload), expected, "{payload}");
        }
    }
}

/// Reads one stream of the run's workload process from an exact offset.
pub(in crate::runner) fn read_log(
    root: &effigy_kernel::root::StateRoot,
    id: RunId,
    sequence: i64,
    stream: Stream,
    offset: u64,
    max: usize,
) -> Observed<LogRead> {
    effigy_kernel::run::read_log(&kernel::observe(), root, id, sequence, stream, offset, max)
}

/// What `stop` did to reach the run's owner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runner) enum StopStarted {
    /// The run was already closed.
    AlreadyClosed,
    /// A fenced stop request is in the journal for the live owner.
    Requested,
    /// The owner was gone; the run was settled here, by the gate's holder.
    Settled,
}

fn effects_for_record(record: &RunRecord) -> Result<effigy_kernel::root::StateRoot, RunnerError> {
    let root = if record.root.is_machine() {
        let home = kernel::state_home()
            .ok_or_else(|| RunnerError::task_invocation("HOME is unset or relative"))?;
        effigy_kernel::root::StateRoot::runtime_machine_effects(&kernel::effects(), &home)
            .map_err(|error| RunnerError::task_invocation(error.to_string()))?
    } else {
        kernel::effects_root(record.root.owning_directory().path())?.clone()
    };
    let identity = |dir: &effigy_kernel::fs::DirFd| {
        dir.identity()
            .map_err(|error| RunnerError::task_invocation(error.to_string()))
    };
    if identity(root.owning_directory())? != identity(record.root.owning_directory())?
        || identity(root.state_directory())? != identity(record.root.state_directory())?
    {
        return Err(RunnerError::task_invocation(
            "bound run checkout was replaced before the action",
        ));
    }
    Ok(root)
}

fn recovery_next(record: &RunRecord) -> Result<effigy_kernel::outcome::Invocation, RunnerError> {
    let root = record
        .summary()
        .and_then(|summary| summary.invocation.as_ref())
        .and_then(|invocation| invocation.recovery_root())
        .or(record.invocation_root.as_deref())
        .ok_or_else(|| {
            RunnerError::task_invocation(
                "the invocation root is unavailable; address the run from its task root",
            )
        })?;
    kernel::next_invocation(&record.task, root)
}

/// The kernel stop path: a generation-fenced `Stop` request the live owner
/// acts on, or, when the owner is gone, the one settle under its gate.
pub(in crate::runner) fn request_stop(record: &RunRecord) -> Result<StopStarted, RunnerError> {
    let summary = record.summary().ok_or_else(|| {
        RunnerError::task_invocation("foreground runs accept only a verified live-owner signal")
    })?;
    if record.closed() {
        return Ok(StopStarted::AlreadyClosed);
    }
    let invocation = summary.invocation.as_ref().ok_or_else(|| {
        RunnerError::task_invocation(format!(
            "run {} has no readable invocation; it cannot be addressed",
            record.id
        ))
    })?;
    let owner = invocation.spec().owner.clone();
    let root = effects_for_record(record)?;
    let cx = kernel::effects();
    if record.view.state == "interrupted" {
        let cleanup = kernel::cleanup()?;
        let next = recovery_next(record)?;
        return effigy_kernel::run::settle_interrupted(
            &cx,
            &root,
            &owner,
            record.id,
            next,
            &cleanup,
            &mut TaskSettlement::default(),
        )
        .map(|_| StopStarted::Settled)
        .map_err(|error| {
            RunnerError::task_invocation(format!("run {} could not be settled: {error}", record.id))
        });
    }
    let request = Request {
        id: super::run::fresh_run_id()?,
        run: record.id,
        expected: Fence {
            resource: owner,
            generation: summary.generation,
        },
        action: RequestAction::Stop,
    };
    match effigy_kernel::run::request(&cx, &root, &request) {
        Ok(()) => Ok(StopStarted::Requested),
        // The run settled between this record's snapshot and the request: a
        // concurrent stop, owner death or recovery already closed the exact
        // run this command addressed. That is the idempotent outcome, not a
        // refusal (the supervisor fault matrix crosses this boundary at every
        // journal commit).
        Err(effigy_kernel::run::RunError::Refused(reason))
            if reason == "request run is not current" =>
        {
            Ok(StopStarted::AlreadyClosed)
        }
        Err(error) => Err(RunnerError::task_invocation(format!(
            "run {} did not accept a stop request: {error}",
            record.id
        ))),
    }
}

/// For an owner that does not read stop requests (a sequence, managed or
/// container run): TERM to the gate holder named by the owner gate, whose
/// start identity the gate probe verified. Its signal router forwards the
/// stop to its own process groups. Never a pattern kill.
pub(in crate::runner) fn signal_owner(record: &RunRecord) -> bool {
    if let RunSource::Foreground(holder) = &record.source {
        // Revalidate the checkout generation and holder before signalling.
        // The gate operation checks the run, native start and boot again.
        let Lookup::Found(now) = record.refresh() else {
            return false;
        };
        if !now.foreground() || now.view.state != "running" {
            return false;
        }
        return matches!(
            Gate::signal_holder(
                &kernel::effects(),
                &record.root,
                &holder.coordinates.gate,
                &record.id,
                libc::SIGTERM
            ),
            Observed::Verified(..)
        );
    }
    let Some(invocation) = record
        .summary()
        .and_then(|summary| summary.invocation.as_ref())
    else {
        return false;
    };
    let Ok(root) = effects_for_record(record) else {
        return false;
    };
    matches!(
        Gate::signal_holder(
            &kernel::effects(),
            &root,
            &invocation.spec().owner,
            &record.id,
            libc::SIGTERM,
        ),
        Observed::Verified(..)
    )
}

/// Acknowledge verified-dead `closed` + `incomplete` residue on a durable run
/// through the kernel store, removing any orphaned temporary interpolation file.
pub(in crate::runner) fn acknowledge_run(
    record: &RunRecord,
) -> Result<effigy_kernel::run::AcknowledgeOutcome, RunnerError> {
    if record.foreground() {
        return Err(RunnerError::task_invocation(format!(
            "run {} is a foreground run with no durable residue record to acknowledge",
            record.id
        )));
    }
    if record.is_terminal_record() {
        return Err(RunnerError::task_invocation(format!(
            "run {} has only a terminal marker with no durable residue record to acknowledge",
            record.id
        )));
    }
    let root = effects_for_record(record)?;
    let cx = kernel::effects();
    let effigy_home = effigy_containers::effigy_home()
        .or_else(|| kernel::state_home_path().map(|home| home.join(".effigy")));
    effigy_kernel::run::acknowledge_residue(&cx, &root, record.id, effigy_home.as_deref()).map_err(
        |error| match error {
            effigy_kernel::run::RunError::Refused(detail) => RunnerError::task_invocation(detail),
            other => RunnerError::task_invocation(other.to_string()),
        },
    )
}

/// Bound for one journal poll while following or stopping: one cheap read of
/// the run's own journal per interval, never a tight spin.
pub(in crate::runner) const POLL: Duration = Duration::from_millis(250);

#[cfg(test)]
mod interrupted_recovery_tests {
    use super::*;
    use crate::runner::task_engine::{TaskRun, TaskRunRequest, TaskTarget};
    use effigy_core::task_selection::TaskSurface;

    #[test]
    fn interrupted_stop_uses_the_nested_task_root_for_recovery() {
        let fixture = tempfile::tempdir().unwrap();
        std::fs::create_dir(fixture.path().join(".git")).unwrap();
        let app = fixture.path().join("app");
        std::fs::create_dir(&app).unwrap();
        std::fs::write(app.join("effigy.toml"), "[tasks.demo]\nmode = 'tui'\nconcurrent = [{ name = 'finite', run = 'true', shutdown_on_exit = true }]\n").unwrap();
        let target = TaskTarget {
            root: app.clone(),
            catalog: String::new(),
            task: "demo".into(),
            surface: TaskSurface::Published,
            profile: None,
            shared_lock: None,
            argument_scope: None,
            label: "demo".into(),
        };
        let run = TaskRun::begin(TaskRunRequest {
            target: &target,
            lock_wait_ms: 0,
            custody: false,
            scratch: false,
            managed_run_token: Some("managed-fixture"),
            args: &[],
            key: None,
            admission: None,
            cwd: None,
        })
        .unwrap();
        let id = run.id();
        run.abandon_for_tests();
        // A run ID may be addressed via the parent, which shares the journal.
        let Lookup::Found(record) = lookup_checkout(fixture.path(), id) else {
            panic!("missing run")
        };
        assert_eq!(record.view.state, "interrupted");
        assert_eq!(
            std::fs::canonicalize(record.root.owning_directory().path()).unwrap(),
            std::fs::canonicalize(fixture.path()).unwrap()
        );
        let Lookup::Found(refreshed) = record.refresh() else {
            panic!("missing refreshed run")
        };
        let next = recovery_next(&refreshed).unwrap();
        assert_eq!(
            next.argv(),
            ["effigy", "--repo", app.to_str().unwrap(), "demo"]
        );
        let command = crate::cli::entrypoint::parse_command_with_builtin_deferral(
            vec!["demo".into()],
            fixture.path(),
            &effigy_cli::GlobalCliOptions {
                repo_override: Some(app.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(command, effigy_cli::Command::Task(task) if task.name == "demo"));
        assert_eq!(request_stop(&refreshed).unwrap(), StopStarted::Settled);
        let Lookup::Found(settled) = refreshed.refresh() else {
            panic!("missing settled run")
        };
        assert!(settled.closed());
    }
}
