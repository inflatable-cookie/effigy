//! `effigy <task> status|logs|stop [PROFILE]` for a managed run: a pure
//! projection of the run journal, its owner gate and its logs (R2), and the
//! kernel stop path. No session file, marker or PID is read as authority.

use std::io::Write;
use std::time::{Duration, Instant};

use effigy_core::managed_waits::EntryState;
use effigy_kernel::custody::Stream;
use effigy_kernel::id::RunId;
use effigy_kernel::observe::Observed;
use effigy_kernel::run::{Effect, EffectState};
use effigy_kernel::supervise::OUTPUT_SEQUENCE;
use serde::Serialize;

use super::engine::SETTLE_BUDGET;
use super::settlement::{self, EnvironmentEffect};
use crate::runner::error::RunnerError;
use crate::runner::task_engine::{
    self, lookup_checkout, request_stop, task_status, Lookup, RunView, StopStarted, TaskTarget,
    HISTORY_LIMIT,
};

const STATUS_SCHEMA: &str = "effigy.managed.status.v1";
/// The log name that reads the run's own output: setup, environment,
/// readiness and every workload start and exit.
pub(in crate::runner) const OUTPUT_LOG: &str = "lifecycle";
const LABEL_ENVIRONMENT_UP: &str = "environment up";
const READ_MAX: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize)]
pub(in crate::runner) struct ProcessView {
    pub(in crate::runner) name: String,
    pub(in crate::runner) state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::runner) pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::runner) exit: Option<i32>,
    pub(in crate::runner) starts: usize,
    /// What this process waits for, when it is starting against a named wait
    /// (effigy#458). A started process usually has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::runner) waiting_on: Option<effigy_core::managed_waits::WaitOn>,
    #[serde(skip)]
    pub(in crate::runner) sequence: i64,
}

#[derive(Debug, Clone, Serialize)]
pub(in crate::runner) struct EnvironmentView {
    pub(in crate::runner) name: String,
    /// `borrowed` environments are left running when the run stops.
    pub(in crate::runner) ownership: &'static str,
    pub(in crate::runner) state: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub(in crate::runner) struct ManagedStatus {
    pub(in crate::runner) schema: &'static str,
    pub(in crate::runner) task: String,
    pub(in crate::runner) profile: String,
    /// `running`, `starting`, `stopping`, `interrupted`, a closed outcome,
    /// `never-run` or `unknown`.
    pub(in crate::runner) state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::runner) run: Option<RunView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::runner) environment: Option<EnvironmentView>,
    pub(in crate::runner) processes: Vec<ProcessView>,
    pub(in crate::runner) next: Vec<String>,
    /// Effects the run's settle could not prove released: what `cleanup
    /// incomplete` refers to, as `kind: reason`.
    /// Bundle or catalog sources the Prepare path refreshed before this run
    /// started (contract 020).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(in crate::runner) notes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(in crate::runner) residue: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(in crate::runner) warnings: Vec<String>,
    /// Every managed entry that has not started or is waiting — the run's
    /// workloads and its environment's host processes — with the exact
    /// dependency, probe or delay it waits for, the scope that published it,
    /// and the prerequisite that stopped it (effigy#458). Started processes
    /// carry `waiting_on` instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::runner) waits: Vec<ManagedWaitView>,
}

/// One waiting entry as `status` reports it: the state every front end renders,
/// and the scope that published it.
#[derive(Debug, Clone, Serialize)]
pub(in crate::runner) struct ManagedWaitView {
    /// `workload`, `host` or `environment`.
    pub(in crate::runner) scope: &'static str,
    #[serde(flatten)]
    pub(in crate::runner) state: EntryState,
}

/// Every waiting entry of one managed task: the run's own record and, when it
/// has an environment, that environment's host processes and phase. The same
/// facts the tabs and the headless text show, in one public projection.
pub(in crate::runner) fn wait_views(
    repo_root: &std::path::Path,
    run: RunId,
    environment: Option<&str>,
) -> Vec<ManagedWaitView> {
    let mut views = super::super::managed_wait::WaitLedger::run(repo_root, run)
        .read_all()
        .unwrap_or_default()
        .into_iter()
        .filter(EntryState::holds_a_wait)
        .map(|state| ManagedWaitView {
            scope: "workload",
            state,
        })
        .collect::<Vec<_>>();
    if let Some(environment) = environment {
        let ledger = super::super::managed_wait::WaitLedger::environment(repo_root, environment)
            .for_parent(run);
        // The phase has its own storage key, so a host process an operator
        // named `environment` is a host — never the phase (effigy#458).
        if let Some(phase) = ledger.read_phase().filter(EntryState::holds_a_wait) {
            views.push(ManagedWaitView {
                scope: "environment",
                state: phase,
            });
        }
        for state in ledger.read_all().unwrap_or_default() {
            if !state.holds_a_wait() {
                continue;
            }
            views.push(ManagedWaitView {
                scope: "host",
                state,
            });
        }
    }
    views
}

/// One managed task and profile, addressed as the user typed it.
pub(in crate::runner) struct Addressed<'a> {
    pub(in crate::runner) target: &'a TaskTarget,
    pub(in crate::runner) task: &'a str,
    pub(in crate::runner) profile: &'a str,
}

impl Addressed<'_> {
    fn command(&self, verb: &str) -> String {
        if self.profile == effigy_managed::DEFAULT_MANAGED_PROFILE {
            format!("effigy {} {verb}", self.task).trim_end().to_owned()
        } else {
            format!("effigy {} {verb} {}", self.task, self.profile)
                .replace("  ", " ")
                .to_owned()
        }
    }

    pub(in crate::runner) fn logs_command(&self) -> String {
        if self.profile == effigy_managed::DEFAULT_MANAGED_PROFILE {
            format!("effigy {} logs", self.task)
        } else {
            format!("effigy {} logs --profile {}", self.task, self.profile)
        }
    }
}

/// A managed run is long-lived: a stop it was asked for is its normal end,
/// so a cancelled run reads `stopped` everywhere it is shown.
fn shown_state(state: &str) -> &str {
    match state {
        "cancelled" => "stopped",
        other => other,
    }
}

/// The newest run of this task and profile, projected from the journal.
pub(in crate::runner) fn status_view(addressed: &Addressed<'_>) -> ManagedStatus {
    let view = task_status(addressed.target, HISTORY_LIMIT);
    let state = if view.state == crate::runner::task_engine::TaskState::NotRecorded {
        view.latest
            .as_ref()
            .map_or(view.state.as_str(), |run| run.state.as_str())
    } else {
        view.state.as_str()
    };
    let state = shown_state(state).to_owned();
    let mut status = ManagedStatus {
        schema: STATUS_SCHEMA,
        task: addressed.task.to_owned(),
        profile: addressed.profile.to_owned(),
        state,
        run: view
            .current
            .clone()
            .or_else(|| view.history.first().cloned()),
        environment: None,
        processes: Vec::new(),
        next: Vec::new(),
        notes: effigy_manifest::bundle_update_notes(),
        residue: Vec::new(),
        warnings: view.warnings.clone(),
        waits: Vec::new(),
    };
    if let Some(run) = &status.run {
        match run.run_id.parse::<RunId>() {
            Ok(id) => match lookup_checkout(&addressed.target.root, id) {
                Lookup::Found(record) => match record.effects() {
                    Observed::Verified(effects, _) => {
                        status.processes = processes(&effects, run.state == "running");
                        status.environment = environment(&effects);
                        status.residue = effects
                            .iter()
                            .filter(|effect| {
                                matches!(effect.state, EffectState::Residue | EffectState::Unknown)
                            })
                            .map(|effect| match &effect.reason {
                                Some(reason) => format!("{}: {reason}", effect.spec.kind),
                                None => effect.spec.kind.clone(),
                            })
                            .collect();
                    }
                    Observed::Absent(_) => {}
                    Observed::Unknown(reason) => status
                        .warnings
                        .push(format!("run effects are unreadable: {reason}")),
                },
                Lookup::NotFound => status
                    .warnings
                    .push("run is absent from its owning checkout".into()),
                Lookup::Unknown(reason) => status
                    .warnings
                    .push(format!("run effects are unreadable: {reason}")),
            },
            Err(_) => status.warnings.push("run id is unreadable".to_owned()),
        }
    }
    // Bind every workload and environment wait to this exact run. A newer
    // task invocation cannot lend its waits to a historical status record.
    if let Some(id) = status
        .run
        .as_ref()
        .and_then(|run| run.run_id.parse::<RunId>().ok())
    {
        let task_waits = super::super::managed_wait::WaitLedger::run(&addressed.target.root, id);
        for process in &mut status.processes {
            process.waiting_on = task_waits
                .read(&process.name)
                .filter(EntryState::holds_a_wait)
                .and_then(|state| state.waiting_on);
        }
        let environment_name = status
            .environment
            .as_ref()
            .map(|environment| environment.name.clone())
            .or_else(|| task_waits.environment_identity());
        status.waits = wait_views(&addressed.target.root, id, environment_name.as_deref());
    }
    status.next = match status.state.as_str() {
        "running" | "stopping" => vec![addressed.logs_command(), addressed.command("stop")],
        "interrupted" => vec![addressed.command("stop")],
        "not-recorded" => vec![format!("effigy {}", addressed.task)],
        "failed" | "failed-cleanup" => vec![
            addressed.logs_command(),
            format!("effigy {} --headless", addressed.task),
        ],
        _ => vec![format!("effigy {} --headless", addressed.task)],
    };
    status
}

/// Workloads by name, newest start of each, in first-start order.
pub(in crate::runner) fn processes(effects: &[Effect], live: bool) -> Vec<ProcessView> {
    let mut views: Vec<ProcessView> = Vec::new();
    for effect in effects
        .iter()
        .filter(|effect| effect.spec.kind == "kernel:process")
    {
        let Some(label) = effect.spec.payload.get("label").and_then(|v| v.as_str()) else {
            continue;
        };
        if label == LABEL_ENVIRONMENT_UP {
            continue;
        }
        let receipt = effect.receipt.as_ref();
        let exit = receipt
            .and_then(|receipt| receipt.get("exit"))
            .and_then(|exit| exit.as_i64())
            .map(|exit| exit as i32);
        let pid = receipt
            .and_then(|receipt| receipt.pointer("/identity/pid"))
            .and_then(|pid| pid.as_u64())
            .map(|pid| pid as u32);
        let state = match (effect.state, exit) {
            (EffectState::Intended, _) => {
                if live {
                    "starting"
                } else {
                    "unknown"
                }
            }
            (EffectState::Applied, None) if live => "running",
            (EffectState::Applied, None) => "unknown",
            (_, Some(_)) => "exited",
            (EffectState::Released, None) => "stopped",
            (EffectState::Failed, None) => "not-started",
            (EffectState::Residue | EffectState::Unknown, None) => "residue",
            (EffectState::Retained | EffectState::Irreversible, None) => "stopped",
        };
        let view = ProcessView {
            name: label.to_owned(),
            state,
            pid: (state == "running" || state == "starting")
                .then_some(pid)
                .flatten(),
            exit,
            starts: 1,
            waiting_on: None,
            sequence: effect.sequence,
        };
        match views.iter_mut().find(|known| known.name == label) {
            Some(known) => {
                let starts = known.starts + 1;
                *known = ProcessView { starts, ..view };
            }
            None => views.push(view),
        }
    }
    views
}

fn environment(effects: &[Effect]) -> Option<EnvironmentView> {
    let effect = effects
        .iter()
        .rev()
        .find(|effect| effect.spec.kind == settlement::ENVIRONMENT)?;
    let payload: EnvironmentEffect = serde_json::from_value(effect.spec.payload.clone()).ok()?;
    Some(EnvironmentView {
        name: payload.environment,
        ownership: if payload.borrowed {
            "borrowed"
        } else {
            "owned"
        },
        state: match effect.state {
            EffectState::Intended => "starting",
            EffectState::Applied => "up",
            EffectState::Released => "down",
            EffectState::Retained => "left running",
            EffectState::Residue | EffectState::Unknown => "residue",
            EffectState::Failed => "not started",
            EffectState::Irreversible => "irreversible",
        },
    })
}

pub(in crate::runner) fn status(
    addressed: &Addressed<'_>,
    json: bool,
) -> Result<String, RunnerError> {
    let status = status_view(addressed);
    if json {
        return serde_json::to_string(&status)
            .map_err(|error| RunnerError::task_invocation(format!("status encoding: {error}")));
    }
    Ok(render(&status))
}

pub(in crate::runner) fn render(status: &ManagedStatus) -> String {
    let mut lines = vec![format!(
        "managed task `{}` (profile `{}`): {}",
        status.task, status.profile, status.state
    )];
    if let Some(run) = &status.run {
        let mut line = format!("  run          {}", run.run_id);
        if let Some(pid) = run.pid {
            line.push_str(&format!("  supervisor pid {pid}"));
        }
        if let Some(cleanup) = run.cleanup {
            line.push_str(&format!("  cleanup {cleanup}"));
        }
        lines.push(line);
    }
    if let Some(environment) = &status.environment {
        lines.push(format!(
            "  environment  `{}`: {} ({})",
            environment.name, environment.state, environment.ownership
        ));
    }
    for process in &status.processes {
        let mut line = format!("  {:<12} {}", process.name, process.state);
        if let Some(pid) = process.pid {
            line.push_str(&format!("  pid {pid}"));
        }
        if let Some(exit) = process.exit {
            line.push_str(&format!("  exit={exit}"));
        }
        if process.starts > 1 {
            line.push_str(&format!("  starts {}", process.starts));
        }
        lines.push(line);
    }
    // When multiple `not started` entries share the same attribution (for
    // example, every workload blocked by a failed environment), print the
    // cause once instead of repeating it on every entry.
    let mut cause_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut shared_causes: Vec<String> = Vec::new();
    for wait in &status.waits {
        if wait.state.phase == effigy_core::managed_waits::EntryPhase::NotStarted {
            if let Some(attr) = &wait.state.not_started_because {
                let text = attr.text();
                let count = cause_counts.entry(text.clone()).or_insert(0);
                *count += 1;
                if *count == 2 {
                    shared_causes.push(text);
                }
            }
        }
    }
    for cause in &shared_causes {
        lines.push(format!("  cause        {cause}"));
    }
    for wait in &status.waits {
        let line = if wait.state.phase == effigy_core::managed_waits::EntryPhase::NotStarted
            && wait
                .state
                .not_started_because
                .as_ref()
                .is_some_and(|attr| cause_counts.get(&attr.text()).copied().unwrap_or(0) > 1)
        {
            format!("  {:<12} not started ({})", wait.state.entry, wait.scope)
        } else {
            format!(
                "  {:<12} {} ({})",
                wait.state.entry,
                wait.state.status_line(),
                wait.scope
            )
        };
        lines.push(line);
    }
    for residue in &status.residue {
        lines.push(format!("  residue: {residue}"));
    }
    for warning in &status.warnings {
        lines.push(format!("  warning: {warning}"));
    }
    if !status.next.is_empty() {
        lines.push(format!("  next: {}", status.next.join(" | ")));
    }
    lines.join("\n")
}

/// The run's logs: one workload, the run's own output (`lifecycle`), or
/// every workload. `follow` streams until the run closes.
pub(in crate::runner) fn logs(
    addressed: &Addressed<'_>,
    process: Option<&str>,
    follow: bool,
) -> Result<String, RunnerError> {
    let status = status_view(addressed);
    let Some(run) = &status.run else {
        return Err(not_running(addressed, &status));
    };
    let id = run
        .run_id
        .parse::<RunId>()
        .map_err(|_| RunnerError::task_invocation("run id is unreadable"))?;
    let record = match lookup_checkout(&addressed.target.root, id) {
        Lookup::Found(record) => record,
        _ => return Err(not_running(addressed, &status)),
    };
    let mut sources: Vec<(String, i64)> = match process {
        Some(name) if name == OUTPUT_LOG => vec![(name.to_owned(), OUTPUT_SEQUENCE)],
        Some(name) => {
            let found = status
                .processes
                .iter()
                .filter(|view| view.name == name)
                .map(|view| (view.name.clone(), view.sequence))
                .collect::<Vec<_>>();
            if found.is_empty() {
                let known = status
                    .processes
                    .iter()
                    .map(|view| view.name.as_str())
                    .chain(std::iter::once(OUTPUT_LOG))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(RunnerError::task_invocation(format!(
                    "managed task `{}` (profile `{}`) has no process `{name}` in run {}; known: {known}",
                    addressed.task, addressed.profile, run.run_id
                )));
            }
            found
        }
        None => status
            .processes
            .iter()
            .map(|view| (view.name.clone(), view.sequence))
            .collect(),
    };
    if sources.is_empty() {
        sources.push((OUTPUT_LOG.to_owned(), OUTPUT_SEQUENCE));
    }
    let prefix = sources.len() > 1;
    let mut partials: Vec<[super::output::Cursor; 2]> =
        sources.iter().map(|_| Default::default()).collect();
    let mut text = String::new();
    loop {
        let mut moved = false;
        for (index, (name, sequence)) in sources.iter().enumerate() {
            for (slot, stream) in [Stream::Stdout, Stream::Stderr].into_iter().enumerate() {
                let Observed::Verified(read, _) =
                    record.read_log(*sequence, stream, partials[index][slot].offset, READ_MAX)
                else {
                    continue;
                };
                let cursor = &mut partials[index][slot];
                let mut output = cursor.consume(&read, false);
                if output.text.is_empty() && !output.gap && !output.truncated && !output.failed {
                    continue;
                }
                moved = true;
                if output.failed {
                    return Err(RunnerError::task_invocation("managed output contains invalid plain text; inspect the run before reopening"));
                }
                let rendered = if prefix {
                    let lines = cursor.lines(&mut output, false);
                    super::client::render_lines(name, &output, lines)
                } else {
                    super::client::render_output(&output)
                };
                if follow {
                    let mut out = std::io::stdout().lock();
                    let _ = out.write_all(rendered.as_bytes());
                    let _ = out.flush();
                } else {
                    text.push_str(&rendered);
                }
            }
        }
        if !follow {
            if prefix {
                for (index, (name, _)) in sources.iter().enumerate() {
                    for partial in &mut partials[index] {
                        text.push_str(&super::client::render_followed(partial, name, None, true));
                    }
                }
            }
            return Ok(text);
        }
        let closed = matches!(record.refresh(), Lookup::Found(record) if record.closed() || record.view.state == "interrupted");
        if closed && !moved {
            if prefix {
                let mut out = std::io::stdout().lock();
                for (index, (name, _)) in sources.iter().enumerate() {
                    for partial in &mut partials[index] {
                        out.write_all(
                            super::client::render_followed(partial, name, None, true).as_bytes(),
                        )
                        .map_err(|e| {
                            RunnerError::task_invocation(format!("managed log output: {e}"))
                        })?;
                    }
                }
                out.flush().map_err(|e| {
                    RunnerError::task_invocation(format!("managed log output: {e}"))
                })?;
            }
            return Ok(String::new());
        }
        if !moved {
            std::thread::sleep(task_engine::RUN_POLL);
        }
    }
}

/// The kernel stop path, then a wait for the run's own settle: workloads,
/// remote groups, and the environment the run started. Idempotent: a closed
/// run reports its outcome; an interrupted one is settled here.
pub(in crate::runner) fn stop(addressed: &Addressed<'_>) -> Result<String, RunnerError> {
    let status = status_view(addressed);
    let Some(run) = &status.run else {
        return Ok(format!(
            "managed task `{}` (profile `{}`) is not running",
            addressed.task, addressed.profile
        ));
    };
    let id = run
        .run_id
        .parse::<RunId>()
        .map_err(|_| RunnerError::task_invocation("run id is unreadable"))?;
    let record = match lookup_checkout(&addressed.target.root, id) {
        Lookup::Found(record) => *record,
        Lookup::NotFound => return Err(not_running(addressed, &status)),
        Lookup::Unknown(reason) => {
            return Err(RunnerError::task_invocation(format!(
                "the run journal is unreadable ({reason}); nothing was stopped"
            )))
        }
    };
    let started = Instant::now();
    let how = request_stop(&record)?;
    let deadline = SETTLE_BUDGET + Duration::from_secs(30);
    let settled = loop {
        match record.refresh() {
            Lookup::Found(now) if now.closed() => break *now,
            Lookup::Found(now) if now.view.state == "interrupted" => {
                // The supervisor died with the stop in flight; settle here.
                let _ = request_stop(&now);
            }
            _ => {}
        }
        if started.elapsed() >= deadline {
            let now = status_view(addressed);
            return Err(RunnerError::task_invocation(format!(
                "managed task `{}` (profile `{}`) is still settling after {}s: {}. The stop \
                 continues on its own; watch it with `{}`",
                addressed.task,
                addressed.profile,
                deadline.as_secs(),
                now.state,
                addressed.command("status")
            )));
        }
        std::thread::sleep(task_engine::RUN_POLL);
    };
    let now = status_view(addressed);
    let mut summary = format!(
        "settled managed task `{}` (profile `{}`): {}{}",
        addressed.task,
        addressed.profile,
        shown_state(&settled.view.state),
        match settled.view.cleanup {
            Some("incomplete") => ", cleanup incomplete (residue is listed by status)",
            _ => "",
        }
    );
    if how == StopStarted::AlreadyClosed {
        summary.push_str(" (it had already stopped)");
    }
    if let Some(environment) = &now.environment {
        summary.push_str(&format!(
            "; environment `{}` {}",
            environment.name, environment.state
        ));
    }
    // Residue is not a clean stop: the exit status says so (R5).
    if settled.view.cleanup == Some("incomplete") {
        return Err(RunnerError::task_invocation(format!(
            "{summary}. Run `{}` to retry its settle",
            addressed.command("stop")
        )));
    }
    Ok(summary)
}

/// Stops one managed run by id and waits for its settle: the handover and
/// `container down` path for a run bound to the environment they change.
pub(in crate::runner) fn stop_run(
    checkout: &std::path::Path,
    id: RunId,
) -> Result<String, RunnerError> {
    let record = match lookup_checkout(checkout, id) {
        Lookup::Found(record) => *record,
        Lookup::NotFound => {
            return Err(RunnerError::task_invocation(format!(
                "managed holder {id} is not readable in its owning checkout; nothing was stopped"
            )))
        }
        Lookup::Unknown(reason) => {
            return Err(RunnerError::task_invocation(format!(
                "run {id} is unreadable ({reason}); nothing was stopped"
            )))
        }
    };
    request_stop(&record)?;
    let budget = SETTLE_BUDGET + Duration::from_secs(30);
    let deadline = Instant::now() + budget;
    loop {
        match record.refresh() {
            Lookup::Found(now) if now.closed() => {
                if now.view.cleanup == Some("incomplete") {
                    return Err(RunnerError::task_invocation(format!(
                        "run {id} settled ({}) with cleanup incomplete; its residue is listed by its status",
                        shown_state(&now.view.state)
                    )));
                }
                return Ok(format!(
                    "run {id} settled: {}",
                    shown_state(&now.view.state)
                ));
            }
            Lookup::Found(now) if now.view.state == "interrupted" => {
                let _ = request_stop(&now);
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err(RunnerError::task_invocation(format!(
                "run {id} did not settle within {}s of its stop request",
                budget.as_secs()
            )));
        }
        std::thread::sleep(task_engine::RUN_POLL);
    }
}

fn not_running(addressed: &Addressed<'_>, status: &ManagedStatus) -> RunnerError {
    RunnerError::task_invocation(format!(
        "managed task `{}` (profile `{}`) has no run ({}). Start it with `effigy {}` (TUI) or \
         `effigy {} --headless`",
        addressed.task, addressed.profile, status.state, addressed.task, addressed.task
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::managed_wait::WaitPublisher;
    use effigy_core::managed_waits::{Attribution, EntryPhase, WaitOn};

    fn waiting(entry: &str, waiting_on: WaitOn) -> EntryState {
        EntryState {
            entry: entry.to_owned(),
            phase: EntryPhase::Waiting,
            waiting_on: Some(waiting_on),
            not_started_because: None,
            detail: None,
            elapsed_ms: 4_000,
        }
    }

    /// `status` reports a managed run's own waits and its environment's host
    /// waits in one projection, with the scope that published each one
    /// (effigy#458).
    #[test]
    fn status_reports_the_run_and_its_environment_waits_with_their_scope() {
        let dir = tempfile::tempdir().expect("fixture directory");
        let repo = dir.path();
        let task = WaitPublisher::fixture(repo, Some("app"));
        task.publish(&waiting(
            "jobs",
            WaitOn::Environment {
                healthy: Some(1),
                total: Some(2),
            },
        ));
        // A settled record is not a wait and is never reported.
        task.settle("api");

        let environment = WaitPublisher::fixture_child(repo, "app", task.run_id());
        let hosts = vec![
            waiting(
                "front",
                WaitOn::Entry {
                    name: "api".to_owned(),
                    phase: EntryPhase::Starting,
                },
            ),
            EntryState {
                entry: "admin".to_owned(),
                phase: EntryPhase::NotStarted,
                waiting_on: None,
                not_started_because: Some(Attribution::new(
                    "api",
                    "failed: readiness probe GET / returned 500",
                )),
                detail: None,
                elapsed_ms: 0,
            },
            EntryState {
                entry: "api".to_owned(),
                phase: EntryPhase::Starting,
                waiting_on: Some(WaitOn::Probe {
                    probe: "GET / -> 200".to_owned(),
                }),
                not_started_because: None,
                detail: None,
                elapsed_ms: 12_000,
            },
            EntryState {
                entry: "stale-host".into(),
                phase: EntryPhase::Ready,
                waiting_on: None,
                not_started_because: None,
                detail: None,
                elapsed_ms: 0,
            },
        ];
        environment.publish_hosts(&hosts);

        let views = wait_views(repo, task.run_id(), Some("app"));
        let described = views
            .iter()
            .map(|view| (view.scope, view.state.entry.as_str(), view.state.phase))
            .collect::<Vec<_>>();
        assert_eq!(
            described,
            vec![
                ("workload", "jobs", EntryPhase::Waiting),
                ("host", "admin", EntryPhase::NotStarted),
                ("host", "api", EntryPhase::Starting),
                ("host", "front", EntryPhase::Waiting),
            ]
        );
        assert_eq!(
            views[1].state.status_line(),
            "not started — api failed: readiness probe GET / returned 500"
        );
        assert_eq!(
            views[3].state.status_line(),
            "waiting for api (starting) (4s)"
        );

        // The public JSON keeps the state's fields and adds the scope.
        let json = serde_json::to_value(&views[3]).expect("view json");
        assert_eq!(json["scope"], "host");
        assert_eq!(json["entry"], "front");
        assert_eq!(json["phase"], "waiting");
        assert_eq!(json["waiting_on"]["kind"], "entry");
        assert_eq!(json["waiting_on"]["name"], "api");
        assert_eq!(json["waiting_on"]["phase"], "starting");

        // Without an environment, only the run's own waits are reported.
        let only_run = wait_views(repo, task.run_id(), None);
        assert_eq!(only_run.len(), 1);
        assert_eq!(only_run[0].state.entry, "jobs");
    }

    /// A host process named `environment` is reported as a host, and the
    /// environment phase as the phase: they never share a record or a scope
    /// (effigy#458).
    #[test]
    fn status_keeps_a_host_named_environment_apart_from_the_phase() {
        let dir = tempfile::tempdir().expect("fixture directory");
        let repo = dir.path();
        let environment = WaitPublisher::fixture(repo, Some("app"));
        environment.publish_phase(&EntryState {
            entry: "environment".to_owned(),
            phase: EntryPhase::Waiting,
            waiting_on: Some(WaitOn::Environment {
                healthy: Some(3),
                total: Some(4),
            }),
            not_started_because: None,
            detail: None,
            elapsed_ms: 0,
        });
        environment.publish_hosts(&[waiting(
            "environment",
            WaitOn::Probe {
                probe: "GET / -> 200".to_owned(),
            },
        )]);

        let described = wait_views(repo, environment.run_id(), Some("app"))
            .into_iter()
            .map(|view| (view.scope, view.state.entry))
            .collect::<Vec<_>>();
        assert_eq!(
            described,
            vec![
                ("environment", "environment".to_owned()),
                ("host", "environment".to_owned()),
            ]
        );
    }

    /// Status reports every waiting entry, including two names that a lossy
    /// file name would have merged into one record (effigy#458).
    #[test]
    fn status_reports_distinctly_named_entries_separately() {
        let dir = tempfile::tempdir().expect("fixture directory");
        let repo = dir.path();
        let task = WaitPublisher::fixture(repo, Some("app"));
        task.publish(&waiting(
            "api v1",
            WaitOn::Entry {
                name: "api".to_owned(),
                phase: EntryPhase::Starting,
            },
        ));
        task.publish(&waiting(
            "api-v1",
            WaitOn::Entry {
                name: "api".to_owned(),
                phase: EntryPhase::Starting,
            },
        ));
        let described = wait_views(repo, task.run_id(), None)
            .into_iter()
            .map(|view| view.state.entry)
            .collect::<Vec<_>>();
        assert_eq!(described, vec!["api v1", "api-v1"]);
    }

    /// No engine wake is delivered: text, panes and status poll the exact
    /// owner observation through each transition, including its final drain.
    #[test]
    fn every_frontend_reads_the_same_snapshot_when_the_wait_wake_is_lost() {
        let dir = tempfile::tempdir().expect("fixture directory");
        let publisher = WaitPublisher::fixture(dir.path(), None);
        let source = publisher.source(dir.path());
        let mut state = waiting(
            "api",
            WaitOn::Environment {
                healthy: Some(3),
                total: Some(4),
            },
        );
        for (phase, wait, detail, expected, label) in [
            (
                EntryPhase::Waiting,
                state.waiting_on.clone(),
                None,
                "waiting for environment (containers 3/4 healthy) (4s)",
                "api [waiting: environment]",
            ),
            (
                EntryPhase::Starting,
                Some(WaitOn::Probe {
                    probe: "GET / -> 200".into(),
                }),
                None,
                "waiting for GET / -> 200 (4s)",
                "api [starting: GET / -> 200 (4s)]",
            ),
            (
                EntryPhase::Failed,
                None,
                Some("readiness probe returned 500".to_owned()),
                "failed: readiness probe returned 500",
                "api [failed]",
            ),
            (EntryPhase::Ready, None, None, "ready", "api [ready]"),
        ] {
            state.phase = phase;
            state.waiting_on = wait;
            state.detail = detail;
            publisher.publish(&state);
            let pane = source.read("api").expect("pane observation");
            assert_eq!(pane, state);
            assert_eq!(pane.status_line(), expected);
            assert_eq!(pane.tab_label(), label);
            let text = source
                .read_all()
                .expect("observed run")
                .into_iter()
                .find_map(|state| state.headless_line());
            assert_eq!(
                text,
                state
                    .holds_a_wait()
                    .then(|| format!("[managed] api: {expected}"))
            );
            let status = wait_views(dir.path(), publisher.run_id(), None);
            if state.holds_a_wait() {
                assert_eq!(status.len(), 1);
                assert_eq!(status[0].state, state);
            } else {
                assert!(status.is_empty(), "a ready entry keeps no stale wait");
            }
        }
    }

    fn target(root: &std::path::Path) -> crate::runner::task_engine::TaskTarget {
        crate::runner::task_engine::TaskTarget {
            root: root.to_path_buf(),
            catalog: String::new(),
            task: "dev".to_owned(),
            surface: effigy_core::task_selection::TaskSurface::Published,
            profile: Some("default".to_owned()),
            shared_lock: None,
            argument_scope: None,
            label: "dev".to_owned(),
        }
    }

    /// The public status path while the environment is still coming up: the
    /// run has recorded no `ENVIRONMENT` effect yet, but it published its
    /// environment identity before the phase could block, so `status --json`
    /// reports the host waits and the environment's own counts (effigy#458).
    #[test]
    fn status_reports_the_host_waits_while_the_environment_is_still_coming_up() {
        let dir = tempfile::tempdir().expect("fixture directory");
        let repo = dir.path();
        let target = target(repo);
        let run = task_engine::TaskRun::begin(task_engine::TaskRunRequest {
            target: &target,
            lock_wait_ms: 0,
            custody: false,
            scratch: false,
            managed_run_token: None,
            args: &[],
            key: None,
            admission: None,
            cwd: None,
        })
        .expect("managed run");
        let task = WaitPublisher::from_run(&run, Some("app")).expect("wait publisher");
        task.publish_environment_identity("app");
        let environment = task.clone();
        let mut hosts = Vec::new();
        hosts.push(waiting(
            "api",
            WaitOn::Probe {
                probe: "GET / -> 200".to_owned(),
            },
        ));
        hosts.push(waiting(
            "front",
            WaitOn::Entry {
                name: "api".to_owned(),
                phase: EntryPhase::Starting,
            },
        ));
        hosts.push(waiting(
            "admin",
            WaitOn::Entry {
                name: "api".to_owned(),
                phase: EntryPhase::Starting,
            },
        ));

        environment.publish_hosts(&hosts);
        let addressed = Addressed {
            target: &target,
            task: "dev",
            profile: "default",
        };
        let status = status_view(&addressed);
        assert!(
            status.environment.is_none(),
            "the environment effect is not recorded while its phase runs"
        );
        let described = status
            .waits
            .iter()
            .map(|view| (view.scope, view.state.entry.as_str(), view.state.phase))
            .collect::<Vec<_>>();
        assert_eq!(
            described,
            vec![
                ("host", "admin", EntryPhase::Waiting),
                ("host", "api", EntryPhase::Waiting),
                ("host", "front", EntryPhase::Waiting),
            ]
        );
        // The JSON carries the identity and the phase of what each waits for.
        let json = serde_json::to_value(&status).expect("status json");
        assert_eq!(json["waits"][2]["scope"], "host");
        assert_eq!(json["waits"][2]["entry"], "front");
        assert_eq!(json["waits"][2]["waiting_on"]["kind"], "entry");
        assert_eq!(json["waits"][2]["waiting_on"]["name"], "api");
        assert_eq!(json["waits"][2]["waiting_on"]["phase"], "starting");
        let rendered = render(&status);
        assert!(
            rendered.contains("waiting for api (starting) (4s) (host)"),
            "{rendered}"
        );

        // The environment reported ready and the planner settled every wait.
        for state in &mut hosts {
            state.phase = EntryPhase::Ready;
            state.waiting_on = None;
        }
        environment.publish_hosts(&hosts);
        let status = status_view(&addressed);
        assert!(status.waits.is_empty(), "{:?}", status.waits);
    }

    #[test]
    fn failed_status_shows_shared_cause_once_and_lists_logs_command_in_next() {
        let dir = tempfile::tempdir().expect("fixture directory");
        let repo = dir.path();
        let mut target = target(repo);
        target.profile = Some("admin".to_owned());
        let run = task_engine::TaskRun::begin(task_engine::TaskRunRequest {
            target: &target,
            lock_wait_ms: 0,
            custody: false,
            scratch: false,
            managed_run_token: None,
            args: &[],
            key: None,
            admission: None,
            cwd: None,
        })
        .expect("managed run");
        let task = WaitPublisher::from_run(&run, Some("hybrid")).expect("wait publisher");
        let cause = effigy_core::managed_waits::Attribution::new(
            "environment",
            "`hybrid` did not come up: `up` exited 1 after 1s",
        );
        task.publish(&EntryState {
            entry: "api".to_owned(),
            phase: EntryPhase::NotStarted,
            waiting_on: None,
            not_started_because: Some(cause.clone()),
            detail: None,
            elapsed_ms: 0,
        });
        task.publish(&EntryState {
            entry: "web".to_owned(),
            phase: EntryPhase::NotStarted,
            waiting_on: None,
            not_started_because: Some(cause),
            detail: None,
            elapsed_ms: 0,
        });
        let _ = run.close(effigy_kernel::outcome::WorkloadOutcome::Failed { code: 1 });

        let addressed = Addressed {
            target: &target,
            task: "dev",
            profile: "admin",
        };
        let status = status_view(&addressed);
        assert_eq!(status.state, "failed");
        assert!(
            status
                .next
                .iter()
                .any(|item| item == "effigy dev logs --profile admin"),
            "next should include the profile-specific logs command: {:?}",
            status.next
        );
        let rendered = render(&status);
        let cause_text = "environment `hybrid` did not come up: `up` exited 1 after 1s";
        assert_eq!(
            rendered.matches(cause_text).count(),
            1,
            "shared cause should appear once:\n{rendered}"
        );
        assert!(
            !rendered.contains("environment environment"),
            "must not double `environment`:\n{rendered}"
        );
        assert!(
            rendered.contains("effigy dev logs --profile admin"),
            "rendered status should include the logs command:\n{rendered}"
        );
    }
}
