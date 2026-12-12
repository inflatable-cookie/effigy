use effigy_ui::steps::ProgressFrame;
use std::path::Path;

use effigy_core::resolver::ResolvedTarget;
use effigy_release::{
    active_release_version_override, collect_release_gate_run,
    collect_release_status as collect_release_status_via_release, gate_outcome_word, git_head_sha,
    plan_release_pipeline_with_version as plan_release_pipeline_with_version_via_release,
    release_home as release_home_via_release, release_receipt_for_run,
    run_release_gates_with_observer, run_release_with_observer, GateExecutionReport, GateObserver,
    GateResult, GitEffects, ReleaseAction, ReleaseGateRun, ReleasePipelinePlan, ReleaseRunOutcome,
    ReleaseRunRequest, ReleaseStage, ReleaseStatus, ResolvedGate,
};

use effigy_ui::steps::{finish_line, live_step, ProgressSource, Step};

use super::*;

/// What a release Run waits on between gates and stages.
pub(super) const NEXT_GATE_OR_STAGE: &str = "the next gate or stage";

pub(super) fn collect_release_status(
    resolved: &ResolvedTarget,
    check_gates: bool,
    platform: Option<&str>,
) -> Result<ReleaseStatus, RunnerError> {
    // Status resolves the pipeline instead of the shorthand context, so a
    // release with no `semver` identity (contract 054 §4.3) still reports.
    // An unfinished Run planned with its recorded `--version`; status reports
    // that candidate, not the changelog's suggestion. Status is a diagnostic,
    // so an unavailable home or unreadable record leaves the override unknown
    // here, and the status payload reports that state itself.
    let version_override = release_home_via_release().ok().and_then(|home| {
        active_release_version_override(&home, &resolved.resolved_root)
            .ok()
            .flatten()
    });
    let plan = plan_release_pipeline_with_version_via_release(
        &resolved.resolved_root,
        version_override.as_ref(),
    )?;
    if check_gates && !plan.gates.is_empty() {
        emit_release_progress_line("checking release gates for status");
    }
    let gate_report = if check_gates {
        run_release_gates(&resolved.resolved_root, &plan.gates, true, platform)
    } else {
        GateExecutionReport::empty()
    };
    Ok(collect_release_status_via_release(
        &plan,
        check_gates,
        gate_report,
    ))
}

pub(super) fn collect_release_plan(
    resolved: &ResolvedTarget,
    version_override: Option<semver::Version>,
) -> Result<ReleasePipelinePlan, RunnerError> {
    Ok(plan_release_pipeline_with_version_via_release(
        &resolved.resolved_root,
        version_override.as_ref(),
    )?)
}

/// Run, resume or approve a release Run (contract 054 §3, §5).
pub(super) fn release_run_action(
    resolved: &ResolvedTarget,
    action: ReleaseAction,
    to: Option<ReleaseStage>,
    version_override: Option<semver::Version>,
    platform: Option<&str>,
) -> Result<ReleaseRunOutcome, RunnerError> {
    let home = release_home_via_release()?;
    let progress = ProgressSource::new(
        ProgressFrame::new(release_run_label(&action, to)).waiting_for(NEXT_GATE_OR_STAGE),
    );
    let step = live_step(progress.clone());
    let action_label = action_name(&action);
    let request = ReleaseRunRequest {
        repo_root: resolved.resolved_root.clone(),
        home,
        action,
        to,
        version_override,
    };
    let mut effects = GitEffects::new(&resolved.resolved_root).with_platform(platform);
    let mut observer = ReleaseRunSteps {
        root: step.clone(),
        progress,
        gate: None,
        platform: platform.map(str::to_owned),
    };
    let result = run_release_with_observer(&request, &mut effects, &mut observer);
    let outcome = match result {
        Ok(outcome) => {
            step.succeed(&release_run_summary(&outcome));
            outcome
        }
        Err(error) => {
            step.fail(&format!(
                "release {action_label} stopped: {}",
                effigy_ui::HumanError::new(error.to_string()).what_failed()
            ));
            return Err(error.into());
        }
    };
    for message in &outcome.messages {
        emit_release_progress_line(message);
    }
    Ok(outcome)
}

/// Draws a release Run's stages and gates on one live step. The root names the
/// stage, the gate now running and the last gate's outcome; each gate also has
/// its own live step, which names the exact command it waits on.
pub(super) struct ReleaseRunSteps {
    pub(super) root: Step,
    pub(super) progress: ProgressSource,
    pub(super) gate: Option<Step>,
    pub(super) platform: Option<String>,
}

impl Drop for ReleaseRunSteps {
    fn drop(&mut self) {
        if let Some(gate) = self.gate.take() {
            gate.finish_clear();
        }
    }
}

impl GateObserver for ReleaseRunSteps {
    fn gate_platform(&self) -> Option<&str> {
        self.platform.as_deref()
    }
    fn gate_started(&mut self, position: usize, total: usize, gate: &ResolvedGate) {
        if let Some(previous) = self.gate.take() {
            previous.finish_clear();
        }
        self.progress.update(|_| gate_frame(position, total, gate));
        self.gate = Some(self.root.live_step(gate_progress(position, total, gate)));
    }

    fn gate_finished(&mut self, position: usize, total: usize, result: &GateResult) {
        let summary = release_gate_summary(position, total, result);
        match self.gate.take() {
            Some(step) if result.passed => step.succeed(&summary),
            Some(step) => step.fail(&summary),
            None => {}
        }
        self.progress.update(|_| {
            ProgressFrame::new("checking the next gate or stage")
                .count(Some((position as u64, total as u64)))
                .event(Some(summary))
                .waiting_for(NEXT_GATE_OR_STAGE)
        });
    }

    fn stage(&mut self, stage: &str) {
        self.progress.update(|_| {
            ProgressFrame::new(format!("running stage {stage}")).waiting_for(NEXT_GATE_OR_STAGE)
        });
    }
}

/// The live label while a release Run works: what this invocation is doing,
/// not which internal stage it is in.
fn release_run_label(action: &ReleaseAction, to: Option<ReleaseStage>) -> String {
    let mut label = match action {
        ReleaseAction::Run => "running the release".to_owned(),
        ReleaseAction::AfterFailed { run } => {
            format!("starting a patch after failed release run {run}")
        }
        ReleaseAction::Resume { run } => format!("resuming release run {run}"),
        ReleaseAction::Approve { run } => format!("approving release run {run}"),
        ReleaseAction::Decide { run, .. } => {
            format!("recording the decision for release run {run}")
        }
    };
    if let Some(to) = to {
        label.push_str(&format!(" through {}", to.label()));
    }
    label
}

fn action_name(action: &ReleaseAction) -> &'static str {
    match action {
        ReleaseAction::Run | ReleaseAction::AfterFailed { .. } => "run",
        ReleaseAction::Resume { .. } => "resume",
        ReleaseAction::Approve { .. } => "approve",
        ReleaseAction::Decide { .. } => "decide",
    }
}

/// One line when a release invocation ends: the stage it reached and whether
/// it is waiting for something.
fn release_run_summary(outcome: &ReleaseRunOutcome) -> String {
    let stage = if outcome.record.stage.is_empty() {
        "validate"
    } else {
        outcome.record.stage.as_str()
    };
    release_run_summary_text(
        stage,
        outcome.record.status.label(),
        outcome.record.waiting_on.as_deref(),
    )
}

/// The one-line end of a Run, naming what a paused Run waits on.
pub(super) fn release_run_summary_text(
    stage: &str,
    status: &str,
    waiting_on: Option<&str>,
) -> String {
    match waiting_on {
        Some(waiting) => {
            format!("release reached stage `{stage}` ({status}); waiting on `{waiting}`")
        }
        None => format!("release reached stage `{stage}` ({status})"),
    }
}

/// The release receipt for a Run id, or the active Run's receipt.
pub(super) fn release_receipt(
    resolved: &ResolvedTarget,
    run: Option<&str>,
) -> Result<effigy_release::ReleaseReceipt, RunnerError> {
    let home = release_home_via_release()?;
    Ok(release_receipt_for_run(
        &home,
        &resolved.resolved_root,
        run,
    )?)
}

pub(super) fn run_standalone_release_gates(
    resolved: &ResolvedTarget,
    platform: Option<&str>,
) -> Result<ReleaseGateRun, RunnerError> {
    // A standalone gate run executes commands only: it resolves no version and
    // runs no pipeline stage, so gates load without the single-identity
    // shorthand refusal. A multi-identity release runs every configured gate.
    let gates = load_release_gates(&resolved.resolved_root)?;
    // The inventory is printed before the first gate starts, so an operator can
    // tell a slow gate from a hung command. Each line names the gate's stage
    // and command, not only its name.
    emit_release_gate_inventory(&gates);
    if !gates.is_empty() {
        emit_release_progress_line("running standalone release gates");
    }
    let report = run_release_gates(&resolved.resolved_root, &gates, true, platform);
    Ok(collect_release_gate_run(
        resolved.resolved_root.clone(),
        gates,
        report,
    ))
}

/// Print the configured gate inventory, one line per gate.
fn emit_release_gate_inventory(gates: &[ResolvedGate]) {
    if gates.is_empty() {
        emit_release_progress_line("no gates configured");
        return;
    }
    emit_release_progress_line(&format!("configured gates ({}):", gates.len()));
    for (index, gate) in gates.iter().enumerate() {
        emit_release_progress_line(&format!(
            "  {}/{} `{}` ({}) - {}",
            index + 1,
            gates.len(),
            gate.name,
            gate.stage.stage_name(),
            gate.command
        ));
    }
}

fn run_release_gates(
    root: &Path,
    gates: &[ResolvedGate],
    fail_fast: bool,
    platform: Option<&str>,
) -> GateExecutionReport {
    let mut observer = ReleaseGateSteps {
        platform: platform.map(str::to_owned),
        running: None,
    };
    // A one-off gate run has no release Run record, so the gates it checks
    // gate the work tree's HEAD (contract 054 §3).
    let commit = git_head_sha(root).ok();
    run_release_gates_with_observer(root, gates, fail_fast, commit.as_deref(), &mut observer)
}

/// Draw each gate as a live step: `running gate cargo test (2/5)` while it
/// runs, then one line saying whether it passed, how long it took and, when it
/// failed, that the log is where the detail is.
#[derive(Default)]
struct ReleaseGateSteps {
    running: Option<Step>,
    platform: Option<String>,
}

impl ReleaseGateSteps {
    fn clear(&mut self) {
        if let Some(step) = self.running.take() {
            step.finish_clear();
        }
    }
}

impl Drop for ReleaseGateSteps {
    fn drop(&mut self) {
        self.clear();
    }
}

impl GateObserver for ReleaseGateSteps {
    fn gate_platform(&self) -> Option<&str> {
        self.platform.as_deref()
    }
    fn gate_started(&mut self, position: usize, total: usize, gate: &ResolvedGate) {
        self.clear();
        self.running = Some(live_step(gate_progress(position, total, gate)));
    }

    fn gate_finished(&mut self, position: usize, total: usize, result: &GateResult) {
        let summary = release_gate_summary(position, total, result);
        match self.running.take() {
            Some(step) if result.passed => step.succeed(&summary),
            Some(step) => step.fail(&summary),
            None => finish_line(result.passed, &summary),
        }
    }
}

/// A gate's live step, for example `running gate cargo test (2/5); waiting for
/// `effigy test` to exit; 3s elapsed`.
pub(super) fn gate_progress(position: usize, total: usize, gate: &ResolvedGate) -> ProgressSource {
    ProgressSource::new(gate_frame(position, total, gate))
}

/// Show one gate on a progress source: its sub-step and count, and the exact
/// command it is waiting on.
fn gate_frame(position: usize, total: usize, gate: &ResolvedGate) -> ProgressFrame {
    ProgressFrame::new(format!("running gate {}", gate.name))
        .count(Some((position as u64, total as u64)))
        .waiting_for(format!("`{}` to exit", gate.command))
}

/// The line a finished gate leaves: the outcome word, the timing, and where
/// the gate's own output went.
pub(super) fn release_gate_summary(position: usize, total: usize, result: &GateResult) -> String {
    let outcome = gate_outcome_word(result);
    let duration = effigy_kernel::human::human_duration(std::time::Duration::from_millis(
        result.duration_ms as u64,
    ));
    match result.log_path.as_deref() {
        Some(path) if !result.passed => format!(
            "gate `{}` {outcome} after {duration} ({position}/{total}); its output is in {}",
            result.name,
            path.display()
        ),
        _ => format!(
            "gate `{}` {outcome} after {duration} ({position}/{total})",
            result.name
        ),
    }
}

pub(super) fn emit_release_progress_line(message: &str) {
    eprintln!("[release] {message}");
}
