//! One typed, ordered sequence engine. Output mode chooses sinks only. A
//! `parallel` step is one step of the sequence whose members run concurrently.
#[path = "sequence_run/parallel.rs"]
mod parallel;

use effigy_ui::steps::ProgressFrame;

use super::host_alias::{host_alias_resolver, secret_env_slice, HostAliasResolver};
use super::{context::ExecutionTaskContext, preflight::ExecutionPreflight};
use crate::runner::command_context::{command_repo_override, EmbeddedRepoOverrideMode};
use crate::runner::error::RunnerError;
use crate::runner::task_engine::{
    run_effigy_child, run_plain, CustodyWait, EnvOverride, PlainCommand, SpawnScope, TaskRun,
};
use effigy_cli::{Command, TaskInvocation};
use effigy_env::{resolver::ResolvedEnv, secret::SecretString};
use effigy_kernel::outcome::WorkloadOutcome;
use effigy_managed::run_spec::render_remote_template;
use effigy_managed::{render_step_command_template, StepEnvAccumulator};
use effigy_manifest::{
    ManifestManagedRun, ManifestManagedRunStep, ManifestTaskAdmission, TaskSelection,
};
use effigy_routing::resolve_catalog_by_prefix;
use effigy_tasks::{parse_task_reference_invocation, render_task_selector};
use effigy_ui::steps::{live_step, streaming_step, streams_output, ProgressSource};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

pub(super) fn maybe_run_in_process_sequence(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    context: &ExecutionTaskContext<'_>,
    env_schema: &Option<ResolvedEnv>,
    secrets: Option<&[(&str, &SecretString)]>,
    execution: (&mut TaskRun, &mut Option<WorkloadOutcome>),
    tree: ResolvedSteps,
) -> Result<Option<String>, RunnerError> {
    let (run, workload) = execution;
    match selection.task.run.as_ref() {
        Some(ManifestManagedRun::Sequence(_)) => {}
        Some(ManifestManagedRun::Command(command)) if command.starts_with("task:") => {}
        _ => return Ok(None),
    }
    let report = run_steps(
        preflight,
        selection,
        env_schema,
        secrets,
        (
            &preflight.selector.task_name,
            &preflight.runtime_args_exec.passthrough,
        ),
        run,
        tree,
    )?;
    *workload = Some(report.outcome.clone());
    if preflight.output_json {
        let mut payload = super::json_payload::task_run_payload(
            &preflight.selector,
            context.repo_for_task(),
            context.command(),
            Some(report.code),
            &report.stdout,
            &report.stderr,
        );
        payload["steps"] = serde_json::Value::Array(report.steps);
        payload["failed_step"] = serde_json::json!(report.failed_step);
        return if report.code == 0 {
            Ok(Some(effigy_ui::encode_json(&payload, true)?))
        } else {
            Err(RunnerError::task_json_failure(
                payload,
                &preflight.selector.task_name,
                report.code,
                report.outcome,
                &report.stdout,
                &report.stderr,
            ))
        };
    }
    if report.code != 0 {
        if let Some(settled) = cancelled_settlement(report.code, &report.outcome) {
            return Err(settled);
        }
        return Err(RunnerError::TaskCommandFailure {
            command: format!(
                "{} step `{}`",
                preflight.selector.task_name,
                report.failed_step.unwrap_or_default()
            ),
            code: Some(report.code),
            stdout: report.stdout,
            stderr: report.stderr,
        });
    }
    Ok(Some(if preflight.runtime_args_raw.verbose_root {
        context.render_resolution_trace()
    } else {
        String::new()
    }))
}

pub(super) fn run_in_process_sequence_steps(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    steps: &[ManifestManagedRunStep],
    env_schema: &Option<ResolvedEnv>,
    secrets: Option<&[(&str, &SecretString)]>,
    owner: (&str, &[String]),
    run: &TaskRun,
) -> Result<(), RunnerError> {
    // The managed run is admitted before its setup is read, so a group here
    // could not be covered by that one admission.
    if steps
        .iter()
        .any(|step| matches!(step, ManifestManagedRunStep::Parallel(_)))
    {
        return Err(RunnerError::task_invocation(format!(
            "{} declares a `parallel` step in managed setup; declare it in a task's `run` and reference that task with `task = ...`",
            owner.0
        )));
    }
    let tree = resolve_steps(preflight, selection, steps, owner.1, &mut Vec::new())?;
    let report = run_steps(preflight, selection, env_schema, secrets, owner, run, tree)?;
    if report.code == 0 {
        Ok(())
    } else if let Some(settled) = cancelled_settlement(report.code, &report.outcome) {
        Err(settled)
    } else {
        Err(RunnerError::TaskCommandFailure {
            command: format!(
                "{} step `{}`",
                owner.0,
                report.failed_step.unwrap_or_default()
            ),
            code: Some(report.code),
            stdout: report.stdout,
            stderr: report.stderr,
        })
    }
}

/// The execution actions and their admission class share one resolved tree.
pub(in crate::runner::execute) struct ResolvedSteps {
    pub(super) foreground: bool,
    steps: Vec<ResolvedStep>,
}

impl ResolvedSteps {
    /// A composed task with a heavy `parallel` member is admitted as heavy
    /// once, before its first step, so its members never ask for themselves.
    pub(in crate::runner::execute) fn parallel_admission(&self) -> Option<ManifestTaskAdmission> {
        self.steps
            .iter()
            .filter_map(|step| match &step.action {
                StepAction::Parallel(group) => Some(&group.members),
                _ => None,
            })
            .flatten()
            .find_map(declared_admission)
    }

    /// The `parallel` steps of this tree, as a plan reports them.
    pub(in crate::runner::execute) fn parallel_plan(&self) -> Vec<PlannedParallelGroup> {
        let total = self.steps.len();
        self.steps
            .iter()
            .enumerate()
            .filter_map(|(index, step)| {
                let StepAction::Parallel(group) = &step.action else {
                    return None;
                };
                Some(PlannedParallelGroup {
                    index,
                    total,
                    step: step
                        .declaration
                        .id()
                        .map_or_else(|| (index + 1).to_string(), str::to_owned),
                    concurrency: group.limits.declared,
                    host_concurrency: group.limits.host,
                    effective_concurrency: group.limits.effective,
                    fail_fast: group.fail_fast,
                    members: group
                        .members
                        .iter()
                        .map(|member| {
                            let (kind, target) =
                                step_target(&member.declaration).unwrap_or(("run", String::new()));
                            PlannedParallelMember {
                                label: parallel::member_label(&member.declaration),
                                kind,
                                target,
                            }
                        })
                        .collect(),
                })
            })
            .collect()
    }
}

/// The class a member declares itself or through any task it composes.
fn declared_admission(step: &ResolvedStep) -> Option<ManifestTaskAdmission> {
    match &step.action {
        StepAction::Task(child) => child
            .task
            .admission
            .or_else(|| child.tree.steps.iter().find_map(declared_admission)),
        StepAction::Parallel(group) => group.members.iter().find_map(declared_admission),
        _ => None,
    }
}

pub(in crate::runner::execute) struct PlannedParallelGroup {
    pub(in crate::runner::execute) index: usize,
    pub(in crate::runner::execute) total: usize,
    pub(in crate::runner::execute) step: String,
    pub(in crate::runner::execute) concurrency: NonZeroUsize,
    pub(in crate::runner::execute) host_concurrency: Option<NonZeroUsize>,
    pub(in crate::runner::execute) effective_concurrency: NonZeroUsize,
    pub(in crate::runner::execute) fail_fast: bool,
    pub(in crate::runner::execute) members: Vec<PlannedParallelMember>,
}

pub(in crate::runner::execute) struct PlannedParallelMember {
    pub(in crate::runner::execute) label: String,
    pub(in crate::runner::execute) kind: &'static str,
    pub(in crate::runner::execute) target: String,
}

/// What a single step table or command runs: its kind and declared text.
fn step_target(step: &ManifestManagedRunStep) -> Option<(&'static str, String)> {
    match step {
        ManifestManagedRunStep::Command(command) => {
            Some(match command.strip_prefix("task:").map(str::trim) {
                Some(task) if !task.is_empty() => ("task", task.to_owned()),
                _ => ("run", command.clone()),
            })
        }
        ManifestManagedRunStep::Step(table) => table
            .task
            .as_ref()
            .map(|task| ("task", task.clone()))
            .or_else(|| table.run.as_ref().map(|run| ("run", run.clone())))
            .or_else(|| table.rhai.as_ref().map(|path| ("rhai", path.clone()))),
        ManifestManagedRunStep::Parallel(_) => None,
    }
}

struct ResolvedStep {
    action: StepAction,
    // Environment directives, label and timeout remain declarative inputs;
    // only `action` decides the execution target.
    declaration: ManifestManagedRunStep,
}

pub(in crate::runner::execute) fn resolve_tree(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
) -> Result<ResolvedSteps, RunnerError> {
    resolve_tree_from(preflight, selection, &mut Vec::new())
}

pub(in crate::runner::execute) fn foreground_test_sources(
    preflight: &ExecutionPreflight,
    sources: Vec<effigy_builtin::TestRunSource>,
) -> Result<bool, RunnerError> {
    classify_test_sources(preflight, sources, &mut Vec::new())
}

fn classify_test_sources(
    preflight: &ExecutionPreflight,
    sources: Vec<effigy_builtin::TestRunSource>,
    ancestors: &mut Vec<(PathBuf, String)>,
) -> Result<bool, RunnerError> {
    for source in sources {
        let Some(catalog) = preflight
            .catalogs
            .iter()
            .find(|catalog| catalog.catalog_root == source.root)
        else {
            // Auto-detected suites outside a manifest are ordinary shell
            // commands. They have no declared Effigy descendants to resolve.
            continue;
        };
        let task = effigy_manifest::ManifestTask {
            run: Some(source.run),
            run_in: Some(effigy_manifest::ManifestTaskRunIn::Host),
            scratch: Some(false),
            ..Default::default()
        };
        let selection = TaskSelection {
            catalog,
            task: &task,
            mode: effigy_core::task_selection::CatalogSelectionMode::CwdNearest,
            evidence: Vec::new(),
            surface: effigy_core::task_selection::TaskSurface::Published,
        };
        if !resolve_tree_from(preflight, &selection, ancestors)?.foreground {
            return Ok(false);
        }
    }
    Ok(true)
}

fn resolve_tree_from(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    ancestors: &mut Vec<(PathBuf, String)>,
) -> Result<ResolvedSteps, RunnerError> {
    let identity = (
        selection.catalog.catalog_root.clone(),
        preflight.selector.task_name.clone(),
    );
    if ancestors.len() >= 64 || ancestors.contains(&identity) {
        return Err(RunnerError::task_invocation(
            "task tree is cyclic or exceeds 64 declared levels",
        ));
    }
    let foreground = !selection.task.durable
        && selection.task.mode.as_deref() != Some("tui")
        && selection.task.concurrent.is_empty()
        && super::pipeline::standard::checked_host_binding(
            preflight,
            selection,
            &preflight.selector.task_name,
        )?
        && !(selection.task.uses_scratch() && crate::runner::scratch::wanted())
        && !crate::runner::task_secrets::startup_can_run_vault_generate_hook(preflight, selection)?;
    ancestors.push(identity);
    let result = match selection.task.run.as_ref() {
        Some(ManifestManagedRun::Command(command)) => resolve_steps(
            preflight,
            selection,
            &[ManifestManagedRunStep::Command(command.clone())],
            &preflight.runtime_args_exec.passthrough,
            ancestors,
        ),
        Some(ManifestManagedRun::Sequence(steps)) => resolve_steps(
            preflight,
            selection,
            steps,
            &preflight.runtime_args_exec.passthrough,
            ancestors,
        ),
        None => Ok(ResolvedSteps {
            foreground: false,
            steps: Vec::new(),
        }),
    };
    ancestors.pop();
    result.map(|mut tree| {
        tree.foreground &= foreground;
        tree
    })
}

fn resolve_steps(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    steps: &[ManifestManagedRunStep],
    passthrough: &[String],
    ancestors: &mut Vec<(PathBuf, String)>,
) -> Result<ResolvedSteps, RunnerError> {
    let steps = steps
        .iter()
        .map(|step| {
            Ok(ResolvedStep {
                action: resolve_step_action(step, preflight, selection, passthrough, ancestors)?,
                declaration: step.clone(),
            })
        })
        .collect::<Result<Vec<_>, RunnerError>>()?;
    let foreground = steps.iter().all(|step| match &step.action {
        StepAction::Command { .. } | StepAction::Noop => true,
        StepAction::Rhai { .. } => false,
        StepAction::Helper { foreground, .. } => *foreground,
        StepAction::Exec { .. } => false,
        StepAction::Task(child) => child.tree.foreground,
        // Each member is a process with a run of its own.
        StepAction::Parallel(_) => false,
    });
    Ok(ResolvedSteps { steps, foreground })
}

fn classify_builtin(command: &Command) -> bool {
    use effigy_cli::{RunsAction, TasksQaCommand};
    match command {
        Command::Version | Command::Help(_) | Command::HelpGroup(_) => true,
        Command::Doctor(args) => !args.fix && !args.deep,
        Command::Tasks(args) => matches!(
            args.qa,
            None | Some(
                TasksQaCommand::GroupsList { .. }
                    | TasksQaCommand::GroupStatus { .. }
                    | TasksQaCommand::GroupLogs { .. }
                    | TasksQaCommand::GroupRun { plan: true, .. }
            )
        ),
        Command::Runs(args) => matches!(
            args.action,
            RunsAction::List { .. } | RunsAction::Status { .. } | RunsAction::Logs { .. }
        ),
        Command::Gateway(args) => matches!(args.subcommand, effigy_cli::GatewaySubcommand::Status),
        Command::Deps(args) => matches!(args.subcommand, effigy_cli::DepsSubcommand::Status { .. }),
        Command::Bundle(args) => matches!(args.subcommand, effigy_cli::BundleSubcommand::Inspect),
        Command::Service(args) => matches!(args.subcommand, effigy_cli::ServiceSubcommand::List),
        Command::Changelog(args) => !matches!(
            args.subcommand,
            effigy_cli::ChangelogSubcommand::Format { write: true }
        ),
        Command::Skill(args) => {
            matches!(args.subcommand, effigy_cli::SkillSubcommand::Tasks { .. })
        }
        _ => false,
    }
}

struct SequenceReport {
    code: i32,
    stdout: String,
    stderr: String,
    steps: Vec<serde_json::Value>,
    failed_step: Option<String>,
    outcome: WorkloadOutcome,
}

/// How a finished step ends: success, a genuine failure to report, or an
/// intentional stop the operator (or a supervisor) asked for.
#[derive(Debug, PartialEq, Eq)]
enum StepDisposition {
    Succeeded,
    Failed,
    Cancelled,
}

/// The silent settlement a cancelled sequence reports: its own exit code
/// (143/130 for a signal), so the caller exits with the cancelled outcome
/// and no failure banner. `None` for every other outcome, which reports as
/// a failure. The step output was already relayed under custody.
fn cancelled_settlement(code: i32, outcome: &WorkloadOutcome) -> Option<RunnerError> {
    matches!(outcome, WorkloadOutcome::Cancelled { .. }).then_some(RunnerError::RunSettled { code })
}

fn step_disposition(code: i32, workload: &WorkloadOutcome) -> StepDisposition {
    if matches!(workload, WorkloadOutcome::Cancelled { .. }) {
        StepDisposition::Cancelled
    } else if code == 0 {
        StepDisposition::Succeeded
    } else {
        StepDisposition::Failed
    }
}

fn run_steps(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    env_schema: &Option<ResolvedEnv>,
    secrets: Option<&[(&str, &SecretString)]>,
    owner: (&str, &[String]),
    run: &TaskRun,
    tree: ResolvedSteps,
) -> Result<SequenceReport, RunnerError> {
    let (task_name, passthrough) = owner;
    let _signals = CustodyWait::enter();
    if tree.steps.is_empty() {
        return Err(RunnerError::task_invocation(
            "a run sequence must contain at least one step",
        ));
    }
    let mut labels = std::collections::BTreeSet::new();
    for step in &tree.steps {
        if let Some(label) = step.declaration.id() {
            if label.trim().is_empty() || !labels.insert(label.to_owned()) {
                return Err(RunnerError::task_invocation(format!(
                    "task `{task_name}` has an empty or duplicate step id `{label}`"
                )));
            }
        }
    }
    let root = preflight.task_execution_root(&selection.catalog.catalog_root);
    let mut task_env = env_schema
        .as_ref()
        .map(|env| env.plain_env())
        .unwrap_or_default();
    task_env.extend(selection.task.env.clone());
    let mut env = StepEnvAccumulator::new(
        selection.task.env_file.as_ref(),
        preflight.runtime_args_raw.env_schema_override.as_deref(),
    )?;
    // A host sequence in a runtime-scoped checkout resolves the canonical
    // declared backing-service alias in every environment it delivers,
    // including the values a step inherits from the task and chains from its
    // predecessors (contract 005).
    let host_aliases = host_alias_resolver(preflight, selection)?;
    let mut environment = StepEnvironment {
        preflight,
        selection,
        task_name,
        root,
        task_env,
        host_aliases,
        secrets,
    };
    let mut planned = Vec::with_capacity(tree.steps.len());
    for (
        index,
        ResolvedStep {
            action,
            declaration: step,
        },
    ) in tree.steps.into_iter().enumerate()
    {
        let label = step
            .id()
            .map_or_else(|| (index + 1).to_string(), str::to_owned);
        let subject = step_subject(&step);
        let (forms, step_secrets) = environment.apply(&mut env, &step)?;
        let work = match action {
            StepAction::Parallel(group) => {
                let members = group
                    .members
                    .into_iter()
                    .map(|member| {
                        // A member's own environment stays its own: it never
                        // reaches a sibling or a later step.
                        let mut env = env.clone();
                        let (forms, member_secrets) =
                            environment.apply(&mut env, &member.declaration)?;
                        let secrets = match member_secrets {
                            Some(secrets) => secrets,
                            None => owned_secrets(secrets),
                        };
                        Ok(parallel::PlannedMember {
                            action: member.action,
                            declaration: member.declaration,
                            env: forms.local,
                            secrets,
                        })
                    })
                    .collect::<Result<Vec<_>, RunnerError>>()?;
                Work::Parallel(parallel::PlannedParallel {
                    limits: group.limits,
                    fail_fast: group.fail_fast,
                    members,
                })
            }
            action => Work::Single(action),
        };
        planned.push(PlannedStep {
            work,
            env: forms.local,
            // A parallel group runs as pool processes, which never place
            // remotely; its members keep their own environment.
            templates: forms.remote,
            label,
            timeout_ms: step.timeout_ms(),
            subject,
            secrets: step_secrets,
        });
    }
    let mut report = SequenceReport {
        code: 0,
        stdout: String::new(),
        stderr: String::new(),
        steps: Vec::new(),
        failed_step: None,
        outcome: WorkloadOutcome::Succeeded,
    };
    let total = planned.len();
    // A nested task has its own journal, associated with the managed run by
    // its existing token. Publish pre-workload steps and container activation.
    let gate = std::env::var(crate::runner::managed_wait::MANAGED_TAB_ENV)
        .ok()
        .filter(|name| !name.is_empty())
        .zip(crate::runner::managed_wait::WaitPublisher::from_run(run, None).ok());
    for (index, step) in planned.into_iter().enumerate() {
        let PlannedStep {
            work,
            env,
            templates,
            label,
            timeout_ms: timeout,
            subject,
            secrets: step_secrets,
        } = step;
        if report.code != 0 {
            report
                .steps
                .push(serde_json::json!({"index":index, "step":label, "state":"not_started"}));
            continue;
        }
        if let Some((code, outcome)) = crate::runner::task_engine::pending_stop(&label) {
            report.code = code;
            report.outcome = outcome;
            report.failed_step = Some(label.clone());
            report
                .steps
                .push(serde_json::json!({"index":index, "step":label, "state":"not_started"}));
            continue;
        }
        // A step can run for minutes, so each one is a live step that names
        // which step of how many is running, what it waits on and how long it
        // has waited, instead of redrawing one fixed ordinal (effigy#454,
        // Q-017).
        let position = index + 1;
        let startup_gate = match &work {
            Work::Single(action) => gates_startup(action, position, total),
            Work::Parallel(_) => position < total,
        };
        if startup_gate {
            if let Some((name, publisher)) = &gate {
                publisher.publish(&effigy_core::managed_waits::EntryState {
                    entry: name.clone(),
                    phase: effigy_core::managed_waits::EntryPhase::Starting,
                    waiting_on: None,
                    not_started_because: None,
                    detail: Some(crate::runner::managed_wait::SEQUENCE_GATE_DETAIL.to_owned()),
                    elapsed_ms: 0,
                });
            }
        }
        let description = selection
            .task
            .description
            .as_deref()
            .filter(|value| !value.trim().is_empty());
        let subject = if total == 1 {
            description
        } else {
            subject.as_deref()
        };
        let progress = sequence_step_label(task_name, position, total, subject);
        let source = sequence_step_progress(&progress, &label);
        let step = if streams_output() && !preflight.output_json {
            streaming_step(source.clone())
        } else {
            live_step(source.clone())
        };
        let mut child = run.step(index, &label)?;
        let child_id = child.id();
        // A step's output can reach the operator without being captured: it is
        // relayed live. Record what it relays, so a failure leaves the real
        // output in its retained record instead of an empty file (effigy#937).
        let relayed = crate::runner::scratch::record_relay();
        let mut parallel_record = None;
        let result = {
            let _parent = child.enter();
            // A step that overrides a key does not deliver the secret of that
            // name, so only the secrets this step delivers reach it.
            let step_secret_refs = step_secrets
                .as_deref()
                .map(secret_env_slice)
                .unwrap_or_default();
            let step_secret_slice = if step_secrets.is_some() {
                Some(step_secret_refs.as_slice())
            } else {
                secrets
            };
            let _env = SpawnScope::enter(
                &env,
                step_secret_slice,
                &templates,
                preflight.output_json,
                timeout,
            );
            let launch = SpawnScope::capture();
            match work {
                Work::Single(action) => execute_step(
                    action,
                    preflight,
                    selection,
                    root,
                    (task_name, passthrough),
                    &launch,
                    &mut child,
                ),
                Work::Parallel(group) => parallel::execute(
                    group,
                    &parallel::GroupContext {
                        preflight,
                        selection,
                        root,
                        task_name,
                        passthrough,
                        step: &label,
                    },
                    &mut child,
                )
                .map(|(exit, record)| {
                    parallel_record = Some(record);
                    exit
                }),
            }
        };
        let relayed = relayed.finish();
        let (code, stdout, mut stderr, workload) = match result {
            Ok(exit) => exit,
            Err(error) => {
                let pending = crate::runner::task_engine::pending_stop(&label);
                let code = pending
                    .as_ref()
                    .map(|(code, _)| *code)
                    .or_else(|| error.task_exit_status())
                    .unwrap_or_else(|| error.process_exit_code());
                let (stdout, stderr) = match &error {
                    RunnerError::TaskJsonFailure(failure) => {
                        (failure.stdout.clone(), failure.stderr.clone())
                    }
                    RunnerError::CommandJsonFailure(failure) => match failure.value.as_ref() {
                        Some(value) => (
                            value["stdout"].as_str().unwrap_or_default().to_owned(),
                            value["stderr"].as_str().unwrap_or_default().to_owned(),
                        ),
                        None => (String::new(), error.human_error().render_text_body()),
                    },
                    RunnerError::TaskCommandFailure { stdout, stderr, .. }
                        if !stdout.is_empty() || !stderr.is_empty() =>
                    {
                        (stdout.clone(), stderr.clone())
                    }
                    _ => {
                        let human = error.human_error();
                        let mut lines = vec![human.what_failed().to_owned()];
                        lines.extend(human.evidence_lines().iter().cloned());
                        (String::new(), lines.join("\n"))
                    }
                };
                let workload = pending.map(|(_, outcome)| outcome).unwrap_or_else(|| {
                    if let RunnerError::TaskJsonFailure(failure) = &error {
                        failure.outcome.clone()
                    } else if code == 124 {
                        WorkloadOutcome::TimedOut {
                            phase: label.clone(),
                        }
                    } else {
                        crate::runner::task_engine::workload_for_exit(code)
                    }
                });
                (code, stdout, stderr, workload)
            }
        };
        let disposition = step_disposition(code, &workload);
        // A cancelled step keeps no failed-step record: the stop was asked
        // for, so its output is not failure evidence.
        if disposition == StepDisposition::Failed && !streams_output() {
            // A step that captured its output keeps that capture; a step whose
            // output was relayed keeps what it relayed. Either way the record
            // holds the output this step produced, and a relayed record also
            // names its failing lines in the summary.
            let (recorded_stdout, recorded_stderr) = if relayed.is_empty() {
                (stdout.as_str(), stderr.to_owned())
            } else {
                // The relayed stream is the step's real output; the rendered
                // failure Effigy folded from it follows, so the record keeps
                // both the raw panic and the sentence around it.
                let recorded_stderr = if stderr.trim().is_empty() {
                    relayed.stderr.clone()
                } else {
                    format!("{}\n{stderr}", relayed.stderr)
                };
                (relayed.stdout.as_str(), recorded_stderr)
            };
            let retained = crate::runner::scratch::retain_step_output(
                &run.id(),
                recorded_stdout,
                &recorded_stderr,
                !relayed.is_empty(),
            );
            stderr.push_str(&format!("\n{retained}\n"));
        }
        if startup_gate {
            if let Some((name, publisher)) = &gate {
                publisher.settle(name);
                if let Some(error) = publisher.take_recording_failure() {
                    eprintln!("warning: startup focus observation could not be recorded: {error}");
                }
            }
        }
        let outcome_label = progress.strip_prefix("running ").unwrap_or(&progress);
        match disposition {
            StepDisposition::Succeeded => {
                step.succeed(&format!("{outcome_label} finished"));
            }
            // An intentional stop ends the progress without a failure line:
            // the run record carries the cancelled outcome and its code.
            StepDisposition::Cancelled => step.finish_clear(),
            StepDisposition::Failed => {
                step.fail(&format!("{outcome_label} failed with exit code {code}"));
            }
        }
        for warning in child.close(workload.clone()) {
            let _ = effigy_core::output_cap::write(
                effigy_core::output_cap::Stream::Stderr,
                format!("warning: step `{label}`: {warning}\n").as_bytes(),
            );
        }
        let mut entry = serde_json::json!({"index":index, "step":label, "run_id":child_id.to_string(), "outcome":workload, "exit_code":code, "stdout":stdout, "stderr":stderr});
        if let Some(record) = parallel_record {
            entry["parallel"] = record;
        }
        report.steps.push(entry);
        report.stdout.push_str(&stdout);
        report.stderr.push_str(&stderr);
        if code != 0 {
            report.code = code;
            report.outcome = workload;
            report.failed_step = Some(label);
        }
    }
    Ok(report)
}

/// What one sequence step runs, once every environment is resolved.
enum Work {
    Single(StepAction),
    Parallel(parallel::PlannedParallel),
}

/// One planned step beside the environment it receives and the raw values a
/// remote placement re-renders on the machine it runs on.
struct PlannedStep {
    work: Work,
    /// The environment the step spawns with: this host's checkout path resolved.
    env: BTreeMap<String, String>,
    /// The values that still name `{repo}` or `{project}` raw, so a remote
    /// placement expands them there instead of receiving a host path.
    templates: Vec<(String, String)>,
    label: String,
    timeout_ms: Option<u64>,
    subject: Option<String>,
    secrets: StepSecrets,
}

fn owned_secrets(secrets: Option<&[(&str, &SecretString)]>) -> Vec<(String, SecretString)> {
    secrets
        .unwrap_or_default()
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).clone()))
        .collect()
}

/// What every step's delivered environment is resolved against.
struct StepEnvironment<'a> {
    preflight: &'a ExecutionPreflight,
    selection: &'a TaskSelection<'a>,
    task_name: &'a str,
    root: &'a Path,
    task_env: BTreeMap<String, String>,
    host_aliases: Option<HostAliasResolver>,
    secrets: Option<&'a [(&'a str, &'a SecretString)]>,
}

type StepSecrets = Option<Vec<(String, SecretString)>>;

/// A step's environment in the two forms it is delivered in: `local` names
/// this host's checkout, `remote` keeps `{repo}` and `{project}` raw for the
/// machine a placement picks.
struct StepEnvForms {
    local: BTreeMap<String, String>,
    remote: Vec<(String, String)>,
}

impl StepEnvironment<'_> {
    /// Adds `step`'s directives to `chain` and returns what the step receives.
    /// The secrets are `None` when the task's own delivery applies unchanged.
    fn apply(
        &mut self,
        chain: &mut StepEnvAccumulator,
        step: &ManifestManagedRunStep,
    ) -> Result<(StepEnvForms, StepSecrets), RunnerError> {
        chain.apply_from_step(
            self.task_name,
            step,
            &self.selection.catalog.manifest.env,
            self.root,
            &self.preflight.catalogs,
        )?;
        let mut forms = step_env_forms(
            &self.task_env,
            chain.chained_env(),
            self.root,
            self.preflight
                .task_source
                .as_ref()
                .map(|source| source.source_root.as_path()),
        );
        if let Some(resolver) = self.host_aliases.as_mut() {
            resolver.resolve_plain_env(&mut forms.local)?;
        }
        // A step whose own environment delivers a key wins over a secret of
        // the same name, so that secret is neither delivered again nor proved
        // (effigy#431 review). The alias owner resolves the delivered
        // environment, so no step, host run or session keeps its own copy.
        let mut step_secrets = None;
        let delivered = match self.host_aliases.as_mut() {
            Some(resolver) => Some(resolver.resolve_delivered_env(
                &forms.local.keys().cloned().collect::<BTreeSet<_>>(),
                self.secrets.unwrap_or_default(),
                std::iter::empty(),
                true,
            )?),
            None => None,
        };
        if let Some((secret_env, inherited)) = delivered {
            if self.secrets.is_some() {
                step_secrets = Some(secret_env);
            }
            for (key, value) in inherited {
                forms.local.entry(key).or_insert(value);
            }
        }
        Ok((forms, step_secrets))
    }
}

/// A step's environment resolved twice: once for this host, where `{repo}` and
/// `{project}` name its checkout, and once as the raw placeholders a remote
/// placement expands to its own checkout. `{skill}` names a source only this
/// host has, so it stays resolved in both forms.
fn step_env_forms(
    task_env: &BTreeMap<String, String>,
    chained: &BTreeMap<String, String>,
    root: &Path,
    skill_root: Option<&Path>,
) -> StepEnvForms {
    let mut merged = task_env.clone();
    merged.extend(
        chained
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    let skill_root = skill_root.map(|path| path.display().to_string());
    let host = root.display().to_string();
    let mut local = BTreeMap::new();
    let mut remote = Vec::new();
    for (key, value) in merged {
        let raw = match &skill_root {
            Some(skill_root) => value.replace("{skill}", skill_root),
            None => value,
        };
        if contains_project_placeholder(&raw) {
            remote.push((key.clone(), raw.clone()));
        }
        local.insert(
            key,
            raw.replace("{repo}", &host).replace("{project}", &host),
        );
    }
    StepEnvForms { local, remote }
}

fn contains_project_placeholder(value: &str) -> bool {
    value.contains("{project}") || value.contains("{repo}")
}

/// A human subject from an explicit ID, task reference or command.
fn step_subject(step: &ManifestManagedRunStep) -> Option<String> {
    let command = match step {
        ManifestManagedRunStep::Command(command) => Some(command.as_str()),
        ManifestManagedRunStep::Step(table) => {
            if let Some(id) = table.id.as_deref().filter(|id| !id.trim().is_empty()) {
                return Some(id.to_owned());
            }
            if let Some(task) = table.task.as_deref() {
                return Some(task.to_owned());
            }
            table.run.as_deref().or(table.rhai.as_deref())
        }
        ManifestManagedRunStep::Parallel(group) => {
            return Some(
                group
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("{} parallel members", group.parallel.len())),
            );
        }
    };
    command
        .and_then(|text| text.split_whitespace().next())
        .map(str::to_owned)
}

pub(in crate::runner::execute) fn sequence_step_label(
    task_name: &str,
    position: usize,
    total: usize,
    subject: Option<&str>,
) -> String {
    let mut label = format!("running {task_name}");
    if total > 1 {
        label.push_str(&format!(" step {position}/{total}"));
    }
    if let Some(subject) = subject {
        label.push_str(&format!(": {subject}"));
    }
    label
}

/// The live state of one running sequence step: the step's own label and
/// ordinal, then the exact child it waits on and the elapsed wait. Nothing
/// observes the child's inside, so the frame names that wait rather than
/// animating a fixed label (effigy#467, Q-017).
fn sequence_step_progress(label: &str, step_id: &str) -> ProgressSource {
    ProgressSource::new(ProgressFrame::new(label).waiting_for(format!("step `{step_id}` to exit")))
}

type StepExit = (i32, String, String, WorkloadOutcome);

fn execute_step(
    action: StepAction,
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    root: &Path,
    owner: (&str, &[String]),
    launch: &crate::runner::task_engine::LaunchInputs,
    run: &mut TaskRun,
) -> Result<StepExit, RunnerError> {
    match action {
        StepAction::Noop => Ok((0, String::new(), String::new(), WorkloadOutcome::Succeeded)),
        StepAction::Task(child) => {
            let output = child.run(launch)?;
            nested_exit(output, preflight.output_json)
        }
        StepAction::Exec { args, cwd, .. } => {
            let context = effigy_context::EffigyRuntimeContext::capture_lossy(
                Some(cwd),
                args.repo_override.clone(),
            )
            .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
            let exit = crate::runner::command_context::with_runtime_context(&context, || {
                crate::runner::exec_command::run_exec_step(&args, run, preflight.output_json)
            })?;
            Ok((
                exit.code,
                String::from_utf8_lossy(&exit.stdout).into_owned(),
                String::from_utf8_lossy(&exit.stderr).into_owned(),
                exit.workload,
            ))
        }
        StepAction::Command { command, .. }
            if !super::pipeline::standard::runs_plain_host_command(preflight, selection) =>
        {
            super::pipeline::standard::run_sequence_container_command(
                preflight, selection, &command, run,
            )
            .and_then(|output| nested_exit(output, preflight.output_json))
        }
        action => {
            let helper = matches!(action, StepAction::Rhai { .. } | StepAction::Helper { .. });
            let PreparedCommand {
                command,
                remote_command,
                cwd,
                mut overrides,
                effigy_argv,
            } = prepare_command(action, preflight, selection, root, owner)?;
            // A builtin or script step is Effigy's own child process: it
            // receives the session grant. A user command is a workload and
            // never does.
            let relay_helper =
                !preflight.output_json && (streams_output() || effigy_ui::steps::in_managed_pane());
            // A relayed helper's stdio is a pipe, so it would otherwise see no
            // terminal and drop its colour. Ask for colour only when this
            // terminal has it and the operator has set no preference.
            if helper && relay_helper && streams_output() {
                overrides.extend(
                    crate::runner::managed_color::relayed_helper_color()
                        .into_iter()
                        .map(|(key, value)| (key.to_owned(), EnvOverride::Plain(value.to_owned()))),
                );
            }
            let plain = PlainCommand {
                command: &command,
                remote_command: remote_command.as_deref(),
                cwd: &cwd,
                env: overrides,
                capture: preflight.output_json || helper,
                // The scope already carries the absolute local/parent minimum.
                timeout_ms: None,
            };
            let exit = match effigy_argv {
                Some(argv) => run_effigy_child(run, plain, argv, launch, relay_helper)?,
                None => run_plain(run, plain)?,
            };
            let streamed_live = helper && relay_helper && streams_output();
            if helper && !preflight.output_json && !relay_helper {
                print!("{}", String::from_utf8_lossy(&exit.stdout));
                if exit.code == 0 {
                    eprint!("{}", String::from_utf8_lossy(&exit.stderr));
                }
            }
            Ok((
                exit.code,
                if streamed_live {
                    String::new()
                } else {
                    String::from_utf8_lossy(&exit.stdout).into_owned()
                },
                if streamed_live {
                    String::new()
                } else {
                    String::from_utf8_lossy(&exit.stderr).into_owned()
                },
                exit.workload,
            ))
        }
    }
}

/// One step as a process to spawn.
struct PreparedCommand {
    /// The shell command, or the display form of `effigy_argv`.
    command: String,
    /// The remote-placement form of a shell command; `None` for Effigy's own
    /// child processes, which never place remotely.
    remote_command: Option<String>,
    cwd: PathBuf,
    overrides: Vec<(String, EnvOverride)>,
    /// Set when the process is Effigy's own child.
    effigy_argv: Option<Vec<std::ffi::OsString>>,
}

/// A task reference is prepared only for a `parallel` member; a sequential one
/// runs inside this process.
fn prepare_command(
    action: StepAction,
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    root: &Path,
    owner: (&str, &[String]),
) -> Result<PreparedCommand, RunnerError> {
    let (task_name, passthrough) = owner;
    let mut overrides = Vec::new();
    if matches!(
        action,
        StepAction::Rhai { .. } | StepAction::Helper { .. } | StepAction::Task(_)
    ) {
        overrides.push((
            "EFFIGY_INTERNAL_SUPPRESS_HEADER".to_owned(),
            EnvOverride::Plain("1".to_owned()),
        ));
    }
    let rhai = matches!(action, StepAction::Rhai { .. });
    let mut cwd = root.to_path_buf();
    let mut argv = Vec::new();
    let mut remote_command = None;
    let command = match action {
        StepAction::Command {
            command,
            remote_command: remote,
        } => {
            remote_command = Some(remote);
            command
        }
        StepAction::Helper {
            argv: resolved,
            cwd: selected,
            ..
        } => {
            argv = resolved;
            cwd = selected;
            format!("effigy {}", argv.join(" "))
        }
        StepAction::Task(child) => {
            let child = child.preflight;
            // A parallel member runs as its own process: it carries the
            // explicit platform ahead of its selector, like a CLI invocation.
            let platform = child
                .invocation
                .options
                .as_ref()
                .and_then(|options| options.task_platform.clone())
                .or_else(crate::runner::task_engine::explicit_platform_arg);
            let StepAction::Helper {
                argv: resolved,
                cwd: selected,
                ..
            } = helper_step_with_platform(
                Some(child.resolved.resolved_root),
                &child.invocation.name,
                &child.invocation.args,
                child.invocation_cwd,
                false,
                platform,
            )?
            else {
                unreachable!("helper_step always builds a helper");
            };
            argv = resolved;
            cwd = selected;
            format!("effigy {}", argv.join(" "))
        }
        StepAction::Rhai { path } => {
            argv = effigy_core::effigy_invocation::resolve_effigy_invocation_argv()
                .map_err(RunnerError::Cwd)?;
            let path = path.display().to_string();
            argv.extend([
                "script".to_owned(),
                "run".to_owned(),
                "--file".to_owned(),
                path.clone(),
                "--repo-root".to_owned(),
                root.display().to_string(),
                "--task-name".to_owned(),
                task_name.to_owned(),
            ]);
            format!("script run {path}")
        }
        StepAction::Exec { .. } | StepAction::Parallel(_) | StepAction::Noop => {
            return Err(RunnerError::task_invocation(format!(
                "task `{task_name}` has a step that cannot run as its own process"
            )));
        }
    };
    if rhai {
        // Rhai `args` must match what a run step's `{args}` template
        // receives: Effigy consumes one leading `--` boundary flag of
        // its own, and later `--` tokens stay the task's.
        for (key, value) in [
            (
                "EFFIGY_RHAI_ARGS_JSON",
                serde_json::to_string(effigy_tasks::command_passthrough_args(passthrough))
                    .map_err(|error| RunnerError::task_invocation(error.to_string()))?,
            ),
            (
                "EFFIGY_RHAI_CATALOG_ROOT",
                selection.catalog.catalog_root.display().to_string(),
            ),
            (
                "EFFIGY_RHAI_INVOCATION_CWD",
                preflight.invocation_cwd.display().to_string(),
            ),
        ] {
            overrides.push((key.to_owned(), EnvOverride::Plain(value)));
        }
    }
    Ok(PreparedCommand {
        command,
        remote_command,
        cwd,
        overrides,
        effigy_argv: (!argv.is_empty())
            .then(|| argv.into_iter().map(std::ffi::OsString::from).collect()),
    })
}

fn nested_exit(output: String, capture: bool) -> Result<StepExit, RunnerError> {
    if capture {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&output) {
            if value["schema"] != "effigy.task.run.v1" {
                return Ok((0, output, String::new(), WorkloadOutcome::Succeeded));
            }
            let code = value["exit_code"].as_i64().unwrap_or(0) as i32;
            return Ok((
                code,
                value["stdout"].as_str().unwrap_or_default().to_owned(),
                value["stderr"].as_str().unwrap_or_default().to_owned(),
                crate::runner::task_engine::workload_for_exit(code),
            ));
        }
    } else if !output.is_empty() {
        print!("{output}");
    }
    Ok((
        0,
        if capture { output } else { String::new() },
        String::new(),
        WorkloadOutcome::Succeeded,
    ))
}

enum StepAction {
    Command {
        command: String,
        /// The same step rendered for a remote placement: `{repo}` is `"${EFFIGY_TASK_ROOT}"`.
        remote_command: String,
    },
    Task(Box<ResolvedTask>),
    Helper {
        argv: Vec<String>,
        cwd: PathBuf,
        foreground: bool,
    },
    Exec {
        args: effigy_cli::ExecArgs,
        cwd: PathBuf,
        /// The reference's own arguments, for running it as a child process.
        reference_args: Vec<String>,
    },
    Rhai {
        path: PathBuf,
    },
    Noop,
    Parallel(Box<parallel::ResolvedParallel>),
}
fn gates_startup(action: &StepAction, position: usize, total: usize) -> bool {
    position < total
        || matches!(action, StepAction::Helper { argv, .. }
        if argv.iter().any(|arg| arg == "container") && argv.iter().any(|arg| arg == "up"))
}

/// A shell step in its local form, with the remote-placement form of the same
/// template beside it. `{repo}` in the remote form is the machine's `"${EFFIGY_TASK_ROOT}"`.
fn shell_step(
    template: &str,
    local: String,
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    args: &str,
) -> StepAction {
    let remote = render_remote_template(template, selection.catalog.bundle_root.as_deref(), args);
    StepAction::Command {
        command: render_skill_token(local, preflight),
        remote_command: render_skill_token(remote, preflight),
    }
}

fn resolve_step_action(
    step: &ManifestManagedRunStep,
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    passthrough: &[String],
    ancestors: &mut Vec<(PathBuf, String)>,
) -> Result<StepAction, RunnerError> {
    match step {
        ManifestManagedRunStep::Parallel(group) => {
            parallel::resolve(group, preflight, selection, passthrough, ancestors)
                .map(|group| StepAction::Parallel(Box::new(group)))
        }
        ManifestManagedRunStep::Command(command) => {
            if let Some(task_ref) = command
                .strip_prefix("task:")
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                return resolve_task_step(task_ref, preflight, selection, ancestors);
            }
            let args = effigy_tasks::render_template_args(passthrough);
            let rendered = render_step_command_template(
                command,
                preflight.task_execution_root(&selection.catalog.catalog_root),
                selection.catalog.bundle_root.as_deref(),
                &args,
            );
            Ok(shell_step(command, rendered, preflight, selection, &args))
        }
        ManifestManagedRunStep::Step(table) => {
            let table = table.as_ref();
            match (
                table.run.as_deref(),
                table.task.as_deref(),
                table.rhai.as_deref(),
            ) {
                (Some(run), None, None) => {
                    let args = effigy_tasks::render_template_args(passthrough);
                    let rendered = render_step_command_template(
                        run,
                        preflight.task_execution_root(&selection.catalog.catalog_root),
                        selection.catalog.bundle_root.as_deref(),
                        &args,
                    );
                    Ok(shell_step(run, rendered, preflight, selection, &args))
                }
                (None, Some(task_ref), None) => {
                    resolve_task_step(task_ref, preflight, selection, ancestors)
                }
                (None, None, Some(path)) => Ok(StepAction::Rhai {
                    path: PathBuf::from(render_script_path(
                        path,
                        &selection.catalog.catalog_root,
                        selection.catalog.bundle_root.as_deref(),
                        preflight.task_source.is_some(),
                    )),
                }),
                (None, None, None) if table.env.is_some() || table.env_file.is_some() => {
                    Ok(StepAction::Noop)
                }
                _ => Err(RunnerError::task_invocation(format!(
                    "task `{}` run step is invalid: define exactly one of `run`, `task`, or `rhai`",
                    preflight.selector.task_name
                ))),
            }
        }
    }
}

/// A selected descendant owns the preflight and actions used at execution.
struct ResolvedTask {
    preflight: ExecutionPreflight,
    task: effigy_manifest::ManifestTask,
    surface: effigy_tasks::TaskSurface,
    catalog_root: std::path::PathBuf,
    mode: effigy_core::task_selection::CatalogSelectionMode,
    evidence: Vec<String>,
    tree: ResolvedSteps,
}
impl ResolvedTask {
    fn run(self, launch: &crate::runner::task_engine::LaunchInputs) -> Result<String, RunnerError> {
        let _scope = SpawnScope::inherit(launch);
        let _local_dev_secrets = crate::runner::secret_session::activate_local_dev_secret_access(
            !self.preflight.plan && self.preflight.selector.task_name == "dev",
        );
        let catalog = self
            .preflight
            .catalogs
            .iter()
            .find(|catalog| catalog.catalog_root == self.catalog_root)
            .ok_or_else(|| RunnerError::task_invocation("resolved step catalog disappeared"))?;
        let selection = TaskSelection {
            catalog,
            task: &self.task,
            mode: self.mode,
            evidence: self.evidence.clone(),
            surface: self.surface,
        };
        super::entry::run_selected_task(&self.preflight, &selection, None, Some(self.tree))
    }
}

fn resolve_task_step(
    task_ref: &str,
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    ancestors: &mut Vec<(PathBuf, String)>,
) -> Result<StepAction, RunnerError> {
    let task_ref = effigy_managed::references::expand_reference_placeholders(
        task_ref,
        preflight.task_execution_root(&selection.catalog.catalog_root),
        &selection.catalog.catalog_root,
    );
    let (mut selector, mut args) = parse_task_reference_invocation(&task_ref).map_err(|error| {
        RunnerError::task_invocation(format!("run step task ref `{task_ref}`: {error}"))
    })?;
    args.extend(preflight.runtime_args_exec.passthrough.clone());
    if selector.prefix.is_none() {
        selector.prefix = Some(selection.catalog.alias.clone());
    }
    let catalog = resolve_catalog_by_prefix(
        selector.prefix.as_deref().unwrap_or_default(),
        &preflight.catalogs,
        &preflight.invocation_cwd,
    )
    .ok_or_else(|| {
        RunnerError::task_invocation(format!("unknown catalog prefix for task `{task_ref}`"))
    })?;
    let cwd = preflight
        .task_execution_root(&catalog.catalog_root)
        .to_path_buf();
    // An explicit CLI `--platform` on the enclosing invocation (or inherited
    // from an enclosing explicit scope) outranks this subtask's manifest
    // platform: carry it into the child's own options so its run resolves
    // the operator's platform, not the platform it declares.
    let inherited_platform = preflight
        .invocation
        .options
        .as_ref()
        .and_then(|options| options.task_platform.clone())
        .or_else(crate::runner::task_engine::explicit_platform_arg);
    let invocation = TaskInvocation {
        options: inherited_platform
            .as_ref()
            .map(|platform| effigy_cli::GlobalCliOptions {
                task_platform: Some(platform.clone()),
                ..effigy_cli::GlobalCliOptions::default()
            }),
        name: render_task_selector(&selector),
        args,
    };
    let input = effigy_execution::ExecutionPreflightInput::new(
        invocation.name.clone(),
        invocation.args.clone(),
        preflight.resolved.resolved_root.clone(),
        effigy_execution::ExecutionSurface::RunArray,
    )
    .with_task_options(invocation.options.clone())
    .with_task_source(preflight.task_source.clone())
    .with_output_mode(preflight.output_mode);
    let mut child = super::preflight::build_execution_preflight_from_input(input)?;
    child.output_json |= preflight.output_json;
    let route = super::route::resolve_reference_route(&invocation, &child);
    match route {
        Ok(super::route::Route::Task { selection }) => {
            let tree = if child.help || child.plan {
                ResolvedSteps {
                    foreground: true,
                    steps: Vec::new(),
                }
            } else {
                resolve_tree_from(&child, &selection, ancestors)?
            };
            let task = selection.task.clone();
            let surface = selection.surface;
            Ok(StepAction::Task(Box::new(ResolvedTask {
                catalog_root: selection.catalog.catalog_root.clone(),
                mode: selection.mode,
                evidence: selection.evidence.clone(),
                preflight: child,
                task,
                surface,
                tree,
            })))
        }
        Ok(super::route::Route::Defer { .. } | super::route::Route::ExecAlias) => helper_step(
            Some(child.resolved.resolved_root),
            &invocation.name,
            &invocation.args,
            child.invocation_cwd,
            false,
        ),
        Ok(super::route::Route::Builtin) => {
            let parsed = parse_builtin_step_command(&selector.task_name, &invocation.args, &cwd)?;
            if matches!(parsed, Command::Task(_)) {
                let foreground = if child.selector.task_name == "test" {
                    match effigy_builtin::test_run_requirement(
                        &child.selector,
                        &child.runtime_args_exec,
                        &child.invocation_cwd,
                        &child.catalogs,
                    )? {
                        effigy_builtin::TestRunRequirement::Observe => true,
                        effigy_builtin::TestRunRequirement::Local(sources) => {
                            classify_test_sources(&child, sources, ancestors)?
                        }
                        _ => false,
                    }
                } else {
                    false
                };
                helper_step_with_platform(
                    Some(cwd.clone()),
                    &selector.task_name,
                    &invocation.args,
                    cwd,
                    foreground,
                    inherited_platform.clone(),
                )
            } else {
                if let Command::Exec(args) = parsed {
                    if !crate::runner::container_runtime::inside_container_handoff() {
                        return Ok(StepAction::Exec {
                            args,
                            cwd,
                            reference_args: invocation.args,
                        });
                    }
                    return helper_step(
                        args.repo_override.clone(),
                        &selector.task_name,
                        &invocation.args,
                        cwd,
                        false,
                    );
                }
                let foreground = classify_builtin(&parsed);
                helper_step(
                    command_repo_override(&parsed),
                    &selector.task_name,
                    &invocation.args,
                    cwd,
                    foreground,
                )
            }
        }
        Err(error) => Err(error),
    }
}

/// Keep one executable argv. The admission parse supplies class and target,
/// then is discarded; the supervised child performs its ordinary CLI ingress.
fn helper_step(
    repo: Option<PathBuf>,
    name: &str,
    args: &[String],
    cwd: PathBuf,
    foreground: bool,
) -> Result<StepAction, RunnerError> {
    helper_step_with_platform(repo, name, args, cwd, foreground, None)
}

/// A helper child that is a task invocation also carries an explicit CLI
/// `--platform` from the enclosing run, ahead of the selector, so the child
/// process resolves the operator's platform rather than the subtask's
/// manifest platform. Non-task helpers must not receive it: their command
/// forms refuse `--platform`.
fn helper_step_with_platform(
    repo: Option<PathBuf>,
    name: &str,
    args: &[String],
    cwd: PathBuf,
    foreground: bool,
    platform: Option<String>,
) -> Result<StepAction, RunnerError> {
    let mut argv = effigy_core::effigy_invocation::resolve_effigy_invocation_argv()
        .map_err(RunnerError::Cwd)?;
    if let Some(platform) = platform {
        argv.extend(["--platform".to_owned(), platform]);
    }
    if let Some(repo) = repo {
        // Leading globals never enter a builtin's trailing payload or grammar.
        argv.extend(["--repo".to_owned(), repo.display().to_string()]);
    }
    argv.push(name.to_owned());
    argv.extend(args.iter().cloned());
    Ok(StepAction::Helper {
        argv,
        cwd,
        foreground,
    })
}

pub(in crate::runner) fn render_script_path(
    path: &str,
    repo_root: &Path,
    bundle_root: Option<&Path>,
    absolute_source_path: bool,
) -> String {
    let repo = repo_root.display().to_string();
    let mut rendered = path.replace("{project}", &repo).replace("{repo}", &repo);
    if let Some(bundle_root) = bundle_root {
        let bundle = bundle_root.display().to_string();
        rendered = rendered
            .replace("{{ bundle.root }}", &bundle)
            .replace("{{bundle}}", &bundle);
    }
    let rendered = PathBuf::from(rendered);
    if rendered.is_absolute() || !absolute_source_path {
        rendered.display().to_string()
    } else {
        repo_root.join(rendered).display().to_string()
    }
}

fn render_skill_token(rendered: String, preflight: &ExecutionPreflight) -> String {
    let Some(source) = preflight.task_source.as_ref() else {
        return rendered;
    };
    rendered.replace(
        "{skill}",
        &effigy_core::shell::shell_quote(&source.source_root.display().to_string()),
    )
}

fn parse_builtin_step_command(
    task_name: &str,
    args: &[String],
    repo_root: &Path,
) -> Result<Command, RunnerError> {
    let mut argv = vec![task_name.to_owned()];
    argv.extend(args.iter().cloned());
    let (argv, requested_json) = effigy_cli::strip_global_json_flags(argv);
    let parsed = effigy_cli::parse_command(argv)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    // Documentation checks own checkout-wide defaults and cwd-relative paths.
    // Keep their explicit --repo, if any, exactly as the CLI parsed it.
    let parsed = match parsed {
        Command::Docs(ref args)
            if matches!(args.subcommand, effigy_cli::DocsSubcommand::Check { .. }) =>
        {
            parsed
        }
        parsed => crate::runner::command_context::apply_repo_target_to_embedded_command(
            parsed,
            repo_root,
            EmbeddedRepoOverrideMode::Force,
        ),
    };
    Ok(effigy_cli::apply_global_json_flag(parsed, requested_json))
}

#[cfg(test)]
mod tests {
    use super::parse_builtin_step_command;
    use super::{gates_startup, resolve_task_step, resolve_tree, sequence_step_label, StepAction};
    use effigy_cli::Command;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_sequence_step_names_the_task_its_position_and_its_label() {
        assert_eq!(
            sequence_step_label("dev", 2, 4, Some("build")),
            "running dev step 2/4: build"
        );
    }

    #[test]
    fn single_step_labels_omit_ordinals_and_prefer_description() {
        assert_eq!(sequence_step_label("dev", 1, 1, None), "running dev");
        assert_eq!(
            sequence_step_label("dev", 1, 1, Some("starting services")),
            "running dev: starting services"
        );
    }

    #[test]
    fn a_signal_stopped_step_is_cancelled_not_failed() {
        use super::{step_disposition, StepDisposition};
        use effigy_kernel::ctx::StopCause;
        use effigy_kernel::outcome::WorkloadOutcome;
        for (code, signal) in [(143, libc::SIGTERM), (130, libc::SIGINT)] {
            assert_eq!(
                step_disposition(
                    code,
                    &WorkloadOutcome::Cancelled {
                        cause: StopCause::Signal(signal),
                        signal: Some(signal),
                    },
                ),
                StepDisposition::Cancelled,
                "exit {code} from signal {signal}"
            );
        }
        assert_eq!(
            step_disposition(
                1,
                &WorkloadOutcome::Cancelled {
                    cause: StopCause::Requested,
                    signal: None,
                },
            ),
            StepDisposition::Cancelled,
            "a requested stop is cancelled even though its exit is forced to 1"
        );
    }

    #[test]
    fn a_genuine_step_failure_stays_failed() {
        use super::{step_disposition, StepDisposition};
        use effigy_kernel::outcome::WorkloadOutcome;
        for code in [1, 2, 101] {
            assert_eq!(
                step_disposition(code, &WorkloadOutcome::Failed { code }),
                StepDisposition::Failed,
                "exit {code}"
            );
        }
        assert_eq!(
            step_disposition(
                124,
                &WorkloadOutcome::TimedOut {
                    phase: "step".to_owned(),
                },
            ),
            StepDisposition::Failed,
            "a timeout is still reported as a failure"
        );
        assert_eq!(
            step_disposition(0, &WorkloadOutcome::Succeeded),
            StepDisposition::Succeeded
        );
    }

    #[test]
    fn a_sequence_step_frame_moves_with_elapsed_and_names_the_child_it_waits_for() {
        let progress = super::sequence_step_progress(
            &sequence_step_label("dev", 2, 4, Some("build")),
            "db:migrate",
        );
        let first = progress.detailed_frame_at(std::time::Duration::from_secs(0));
        assert_eq!(
            first,
            "running dev step 2/4: build; waiting for step `db:migrate` to exit; 0s elapsed"
        );
    }

    fn classify_manifest(body: &str) -> bool {
        classify_selector("start", body, None)
    }

    fn classify_selector(selector: &str, body: &str, child: Option<&str>) -> bool {
        let fixture = effigy_test_support::Fixture::new("q010-classification-").unwrap();
        if let Some(child_body) = child {
            std::fs::create_dir_all(fixture.path().join("apps/desktop")).unwrap();
            std::fs::write(
                fixture.path().join("effigy.toml"),
                format!(
                    "[catalog]\nalias = 'root'\n[catalog.members]\ndesktop = 'apps/desktop'\n{body}"
                ),
            )
            .unwrap();
            std::fs::write(fixture.path().join("apps/desktop/effigy.toml"), child_body).unwrap();
        } else {
            std::fs::write(fixture.path().join("effigy.toml"), body).unwrap();
        }
        let invocation = effigy_cli::TaskInvocation {
            options: None,
            name: selector.into(),
            args: Vec::new(),
        };
        let preflight =
            super::super::preflight::build_execution_preflight(&invocation, fixture.path().into())
                .unwrap();
        let selection = effigy_routing::select_catalog_and_task(
            &preflight.selector,
            &preflight.catalogs,
            &preflight.invocation_cwd,
        )
        .unwrap();
        super::resolve_tree(&preflight, &selection)
            .unwrap()
            .foreground
    }

    #[test]
    fn opaque_durable_descendants_are_declared_before_tree_admission() {
        assert!(classify_manifest(
            "[tasks.start]\nscratch = false\nrun = 'true'\n"
        ));
        assert!(!classify_manifest(
            "[tasks.start]\nscratch = false\ndurable = true\nrun = 'effigy --run-id child inner'\n"
        ));
        assert!(!classify_manifest(
            "[tasks.start]\nscratch = false\nrun = [{task = 'inner'}]\n[tasks.inner]\ndurable = true\nrun = 'true'\n"
        ));
    }

    #[test]
    fn nested_config_reference_classifies_the_declared_override() {
        let prefix = "[tasks.start]\nscratch = false\nrun = [{task = 'config'}]\n";
        assert!(classify_manifest(&format!(
            "{prefix}[tasks.config]\nscratch = false\nrun = 'true'\n"
        )));
        assert!(!classify_manifest(&format!(
            "{prefix}[tasks.config]\nmode = 'tui'\nrun = 'true'\n"
        )));
    }

    #[test]
    fn deferred_config_reference_stays_durable_before_execution() {
        assert!(!classify_manifest(
            "[defer]\nrun = 'true'\nbuiltins = ['config']\n[tasks.start]\nscratch = false\nrun = [{task = 'config'}]\n"
        ));
    }

    fn vault_generate_prelude(generate: Option<&str>) -> String {
        let generate = generate.map(|line| format!("{line}\n")).unwrap_or_default();
        format!(
            "[secrets]\nbackend = 'effigy-vault'\n[secrets.vault]\npath = '.effigy/secrets/local.vault'\n{generate}[secrets.keys.api_token]\nrequired = true\ntargets = ['tasks']\n"
        )
    }

    #[test]
    fn declared_vault_generate_hook_selects_durability_before_task_startup() {
        let hook = vault_generate_prelude(Some("generate = { task = 'secrets:generate-dev' }"));
        let start = "[tasks.start]\nscratch = false\nsecrets = 'required'\nrun = 'true'\n";
        assert!(
            !classify_manifest(&format!("{hook}{start}")),
            "a task whose required-secret startup can run the declared hook is durable"
        );
        assert!(
            classify_manifest(&format!(
                "{hook}[tasks.start]\nscratch = false\nrun = 'true'\n"
            )),
            "without `secrets = 'required'` startup never resolves the hook"
        );
        assert!(
            classify_manifest(&format!(
                "{hook}[tasks.start]\nscratch = false\nsecrets = 'required'\nrun = [{{task = 'other'}}]\n[tasks.other]\nscratch = false\nrun = 'true'\n"
            )),
            "a task reference is not a direct shell, so secret startup never runs"
        );
        assert!(
            classify_manifest(&format!(
                "{}[tasks.start]\nscratch = false\nsecrets = 'required'\nrun = 'true'\n",
                vault_generate_prelude(None)
            )),
            "a manifest without a declared hook earns no durable admission"
        );
        assert!(
            classify_manifest(&format!(
                "{}[tasks.start]\nscratch = false\nsecrets = 'required'\nrun = 'true'\n",
                vault_generate_prelude(Some("generate = { task = 'secrets:generate-dev' }"))
                    .replace("targets = ['tasks']", "targets = ['containers']")
            )),
            "a key outside the task targets never reaches the hook"
        );

        let child_hook = format!(
            "[catalog]\nalias = 'desktop'\n{hook}{start}",
            hook = vault_generate_prelude(Some("generate = { task = 'secrets:generate-dev' }")),
            start = start
        );
        assert!(
            !classify_selector(
                "desktop/start",
                "[tasks.root]\nscratch = false\nrun = 'true'\n",
                Some(&child_hook)
            ),
            "a selected child catalog's declared generate hook is durable, including from a root prefix"
        );
        let child_without_hook = format!(
            "[catalog]\nalias = 'desktop'\n{}{start}",
            vault_generate_prelude(None)
        );
        assert!(
            classify_selector(
                "desktop/start",
                &format!(
                    "{hook}[tasks.root]\nscratch = false\nsecrets = 'required'\nrun = 'true'\n",
                    hook = vault_generate_prelude(Some(
                        "generate = { task = 'secrets:generate-dev' }"
                    ))
                ),
                Some(&child_without_hook)
            ),
            "a child without a generate hook is not durable just because the root catalog declares one"
        );
    }

    #[test]
    fn startup_gate_covers_pre_workload_and_terminal_container_activation() {
        let command = StepAction::Command {
            command: "serve".into(),
            remote_command: "serve".into(),
        };
        assert!(gates_startup(&command, 1, 2));
        assert!(!gates_startup(&command, 2, 2));
        let activation = StepAction::Helper {
            argv: vec![
                "effigy".into(),
                "container".into(),
                "hybrid".into(),
                "up".into(),
                "--detach".into(),
            ],
            cwd: PathBuf::from("."),
            foreground: false,
        };
        assert!(gates_startup(&activation, 1, 1));
    }

    #[test]
    fn diagnostic_builtin_sequence_is_foreground_but_qa_execution_is_durable() {
        assert!(classify_manifest(
            "[tasks.start]\nscratch = false\nrun = [{task = 'tasks'}, {task = 'help test'}, {task = 'gateway status'}]\n"
        ));
        assert!(!classify_manifest(
            "[tasks.start]\nscratch = false\nrun = [{task = 'tasks qa-group run checks'}]\n"
        ));
    }

    #[test]
    fn parse_builtin_step_command_applies_repo_override_to_builtin_command() {
        let command = parse_builtin_step_command(
            "container",
            &["up".to_owned(), "--detach".to_owned()],
            Path::new("/tmp/repo"),
        )
        .expect("parse builtin step command");

        assert!(matches!(
            command,
            Command::Container(args)
                if args.repo_override == Some(PathBuf::from("/tmp/repo"))
        ));
    }

    fn parse_helper_argv(argv: &[String]) -> Command {
        let (args, options) = effigy_cli::strip_global_cli_flags(argv[1..].to_vec()).unwrap();
        let parsed = effigy_cli::parse_command(args).unwrap();
        effigy_cli::apply_global_cli_flags(parsed, &options).unwrap()
    }

    #[test]
    fn resolved_builtins_keep_catalog_target_cwd_and_payload() {
        let _executable =
            effigy_core::executable_override::set_scoped(Some("/fixture/effigy".into()));
        let fixture = effigy_test_support::Fixture::new("resolved-references-").unwrap();
        let root = fixture.path();
        let catalog = root.join("apps/desktop");
        std::fs::create_dir_all(&catalog).unwrap();
        std::fs::write(
            root.join("effigy.toml"),
            "[catalog]\nalias = 'root'\n[catalog.members]\ndesktop = 'apps/desktop'\n",
        )
        .unwrap();
        std::fs::write(catalog.join("effigy.toml"), "[catalog]\nalias = 'desktop'\n[tasks.preflight]\nrun = 'true'\n[tasks.\"db:migrate\"]\nrun = 'true'\n").unwrap();
        let invocation = effigy_cli::TaskInvocation {
            options: None,
            name: "desktop/preflight".into(),
            args: Vec::new(),
        };
        let preflight =
            super::super::preflight::build_execution_preflight(&invocation, root.into()).unwrap();
        let selection = effigy_routing::select_catalog_and_task(
            &preflight.selector,
            &preflight.catalogs,
            &preflight.invocation_cwd,
        )
        .unwrap();
        let resolve = |reference| {
            resolve_task_step(reference, &preflight, &selection, &mut Vec::new()).unwrap()
        };
        type BuiltinCase = (&'static str, fn(&Command) -> bool);
        let cases: &[BuiltinCase] = &[
            (
                "secrets init",
                |command| matches!(command, Command::Secrets(args) if matches!(args.subcommand, effigy_cli::SecretsSubcommand::Init { .. })),
            ),
            (
                "secrets set API_KEY",
                |command| matches!(command, Command::Secrets(args) if matches!(&args.subcommand, effigy_cli::SecretsSubcommand::Set { name } if name == "API_KEY")),
            ),
            (
                "tasks --json",
                |command| matches!(command, Command::Tasks(args) if args.output_json),
            ),
            ("deps", |command| matches!(command, Command::Deps(_))),
            ("changelog validate", |command| {
                matches!(command, Command::Changelog(_))
            }),
            ("doctor", |command| matches!(command, Command::Doctor(_))),
            ("release status", |command| {
                matches!(command, Command::Release(_))
            }),
            ("deploy model", |command| {
                matches!(command, Command::Deploy(_))
            }),
            (
                "bundle inspect",
                |command| matches!(command, Command::Bundle(args) if matches!(args.subcommand, effigy_cli::BundleSubcommand::Inspect)),
            ),
            (
                "docs add-log-index run.log",
                |command| matches!(command, Command::Docs(args) if matches!(&args.subcommand, effigy_cli::DocsSubcommand::AddLogIndex { log_path } if log_path == Path::new("run.log"))),
            ),
            (
                "exec true",
                |command| matches!(command, Command::Exec(args) if args.command.as_slice() == ["true"]),
            ),
            (
                "docs check links README.md knowledge/README.md",
                |command| matches!(command, Command::Docs(args) if matches!(&args.subcommand, effigy_cli::DocsSubcommand::Check { kind: effigy_cli::DocsCheckKind::Links, paths, .. } if paths == &[PathBuf::from("README.md"), PathBuf::from("knowledge/README.md")])),
            ),
            (
                "docs check links",
                |command| matches!(command, Command::Docs(args) if matches!(&args.subcommand, effigy_cli::DocsSubcommand::Check { kind: effigy_cli::DocsCheckKind::Links, paths, .. } if paths.is_empty())),
            ),
            (
                "bundle sync",
                |command| matches!(command, Command::Bundle(args) if matches!(args.subcommand, effigy_cli::BundleSubcommand::Sync)),
            ),
        ];
        for &(reference, expected) in cases {
            let (parsed, cwd) = match resolve(reference) {
                StepAction::Helper { argv, cwd, .. } => (parse_helper_argv(&argv), cwd),
                StepAction::Exec { args, cwd, .. } => (Command::Exec(args), cwd),
                _ => panic!("expected builtin: {reference}"),
            };
            assert!(expected(&parsed), "{reference}: {parsed:?}");
            assert_eq!(cwd, catalog);
            assert_eq!(
                crate::runner::command_context::command_repo_override(&parsed),
                if matches!(&parsed, Command::Docs(args) if matches!(args.subcommand, effigy_cli::DocsSubcommand::Check { .. }))
                {
                    None
                } else {
                    Some(catalog.clone())
                },
                "{reference}"
            );
        }
        for name in [
            "docs",
            "secrets",
            "release",
            "state",
            "deploy",
            "service",
            "changelog",
        ] {
            let StepAction::Helper { argv, cwd, .. } = resolve(name) else {
                panic!("expected help: {name}");
            };
            let parsed = parse_helper_argv(&argv);
            assert_eq!(cwd, catalog);
            assert!(matches!(parsed, Command::Help(_)));
            assert_eq!(
                crate::runner::command_context::command_repo_override(&parsed),
                None
            );
        }
        let StepAction::Task(child) = resolve("db:migrate") else {
            panic!("expected task");
        };
        assert_eq!(child.preflight.invocation.name, "desktop/db:migrate");
        assert_eq!(child.preflight.invocation_cwd, root);
    }

    #[test]
    fn shell_steps_carry_a_placement_form_that_names_the_machine_pwd_not_the_host() {
        use crate::runner::execute::api::build_execution_preflight;
        use crate::runner::execute::selection::{resolve_task_selection, SelectionResolution};
        use effigy_cli::TaskInvocation;

        let dir = tempfile::tempdir().expect("fixture");
        let root = std::fs::canonicalize(dir.path()).expect("canonical fixture");
        std::fs::create_dir_all(root.join("apps/farmyard")).expect("catalog");
        std::fs::write(
            root.join("effigy.toml"),
            "[catalog.members]\nfarmyard = \"apps/farmyard\"\n",
        )
        .expect("root manifest");
        std::fs::write(
            root.join("apps/farmyard/effigy.toml"),
            r#"[catalog]
alias = "farmyard"
[tasks.lifecycle]
run_in = "host"
run = ["cd {repo} && printf '%s\n' ready", { run = "cd {repo} && printf '%s\n' step" }]
"#,
        )
        .expect("nested manifest");
        let invocation = TaskInvocation {
            options: None,
            name: "farmyard/lifecycle".to_owned(),
            args: Vec::new(),
        };
        let preflight =
            build_execution_preflight(&invocation, root.clone()).expect("read-only preflight");
        let SelectionResolution::Selected { selection, .. } =
            resolve_task_selection(&invocation, &preflight).expect("select task")
        else {
            panic!("expected selected fixture task");
        };
        let tree = resolve_tree(&preflight, &selection).expect("resolve steps");

        let host = root.display().to_string();
        assert_eq!(tree.steps.len(), 2);
        for step in &tree.steps {
            let StepAction::Command {
                command,
                remote_command,
            } = &step.action
            else {
                panic!("expected a shell step");
            };
            assert!(command.contains(&host), "{command}");
            assert!(
                remote_command.contains(r#"cd "${EFFIGY_TASK_ROOT}""#),
                "{remote_command}"
            );
            assert!(!remote_command.contains(&host), "{remote_command}");
        }
    }

    #[test]
    fn sequence_step_env_keeps_host_paths_local_and_sends_places_remotely() {
        use crate::runner::execute::api::build_execution_preflight;
        use crate::runner::execute::selection::{resolve_task_selection, SelectionResolution};
        use crate::runner::task_engine::{remote_env_for_tests, PlainCommand, SpawnScope};
        use effigy_cli::TaskInvocation;
        use effigy_managed::StepEnvAccumulator;

        let dir = tempfile::tempdir().expect("fixture");
        let root = std::fs::canonicalize(dir.path()).expect("canonical fixture");
        std::fs::write(
            root.join("effigy.toml"),
            r#"[tasks.farming]
run_in = "host"
run = [{ run = "printf '%s\n' seeded", env = { DATA_DIR = "{repo}/data", ROOT = "{project}" } }]
"#,
        )
        .expect("root manifest");
        let invocation = TaskInvocation {
            options: None,
            name: "farming".to_owned(),
            args: Vec::new(),
        };
        let preflight =
            build_execution_preflight(&invocation, root.clone()).expect("read-only preflight");
        let SelectionResolution::Selected { selection, .. } =
            resolve_task_selection(&invocation, &preflight).expect("select task")
        else {
            panic!("expected the fixture task");
        };
        let tree = resolve_tree(&preflight, &selection).expect("resolve steps");

        let mut chain = StepEnvAccumulator::new(None, None).expect("accumulator");
        chain
            .apply_from_step(
                &invocation.name,
                &tree.steps[0].declaration,
                &selection.catalog.manifest.env,
                &root,
                &preflight.catalogs,
            )
            .expect("step environment");
        let forms = super::step_env_forms(
            &std::collections::BTreeMap::new(),
            chain.chained_env(),
            &root,
            None,
        );

        // The local step keeps this host's checkout path, exactly as before.
        let host = root.display().to_string();
        let local = std::process::Command::new("sh")
            .args(["-c", r#"printf '%s\n' "$DATA_DIR" "$ROOT""#])
            .envs(&forms.local)
            .output()
            .expect("run the local step environment");
        assert!(local.status.success(), "{local:?}");
        assert_eq!(
            String::from_utf8_lossy(&local.stdout),
            format!("{host}/data\n{host}\n")
        );
        // The remote form still names the placeholders, so no host path travels.
        assert!(
            forms.remote.iter().all(|(_, value)| !value.contains(&host)),
            "{:?}",
            forms.remote
        );

        // The step's scope carries its raw placeholders beside its local values.
        let _scope = SpawnScope::enter(&forms.local, None, &forms.remote, false, None);
        let spec = PlainCommand {
            command: "printf '%s\n' seeded",
            remote_command: None,
            cwd: &root,
            env: Vec::new(),
            capture: true,
            timeout_ms: None,
        };

        // A daemon that places env values in the request rewrites them there.
        let (places_env, _) = remote_env_for_tests(&root, &spec, true);
        assert_eq!(
            places_env.get("DATA_DIR").map(String::as_str),
            Some("${BARGE_WORK_DIR}/data")
        );
        assert_eq!(
            places_env.get("ROOT").map(String::as_str),
            Some("${BARGE_WORK_DIR}")
        );
        assert!(
            places_env.values().all(|value| !value.contains(&host)),
            "{places_env:?}"
        );

        // A daemon that cannot place them runs the shell preamble instead,
        // selecting the machine's working directory at execution time.
        let (preamble_env, script) = remote_env_for_tests(&root, &spec, false);
        assert!(!preamble_env.contains_key("DATA_DIR"), "{preamble_env:?}");
        assert!(!preamble_env.contains_key("ROOT"), "{preamble_env:?}");
        for expected in [
            r#"DATA_DIR="${BARGE_WORK_DIR:-}"'/data'"#,
            r#"DATA_DIR="$PWD"'/data'"#,
            r#"ROOT="${BARGE_WORK_DIR:-}""#,
            r#"ROOT="$PWD""#,
        ] {
            assert!(script.contains(expected), "{expected}: {script}");
        }
        assert!(!script.contains(&host), "{script}");
    }

    #[test]
    fn a_task_reference_step_hands_its_raw_env_to_the_nested_run() {
        use crate::runner::execute::api::build_execution_preflight;
        use crate::runner::execute::selection::{resolve_task_selection, SelectionResolution};
        use crate::runner::task_engine::{
            remote_env_for_tests, spawn_plain_env, PlainCommand, SpawnScope,
        };
        use effigy_cli::TaskInvocation;
        use effigy_managed::StepEnvAccumulator;

        let dir = tempfile::tempdir().expect("fixture");
        let root = std::fs::canonicalize(dir.path()).expect("canonical fixture");
        std::fs::write(
            root.join("effigy.toml"),
            r#"[tasks.build]
run_in = "host"
run = "printf '%s\n' built"

[tasks.farming]
run_in = "host"
run = [{ task = "build", env = { DATA_DIR = "{repo}/data", ROOT = "{project}" } }]
"#,
        )
        .expect("root manifest");
        let invocation = TaskInvocation {
            options: None,
            name: "farming".to_owned(),
            args: Vec::new(),
        };
        let preflight =
            build_execution_preflight(&invocation, root.clone()).expect("read-only preflight");
        let SelectionResolution::Selected { selection, .. } =
            resolve_task_selection(&invocation, &preflight).expect("select task")
        else {
            panic!("expected the fixture task");
        };
        let tree = resolve_tree(&preflight, &selection).expect("resolve steps");
        assert!(
            matches!(tree.steps[0].action, StepAction::Task(_)),
            "the step must run its referenced task"
        );

        let mut chain = StepEnvAccumulator::new(None, None).expect("accumulator");
        chain
            .apply_from_step(
                &invocation.name,
                &tree.steps[0].declaration,
                &selection.catalog.manifest.env,
                &root,
                &preflight.catalogs,
            )
            .expect("step environment");
        let forms = super::step_env_forms(
            &std::collections::BTreeMap::new(),
            chain.chained_env(),
            &root,
            None,
        );
        let host = root.display().to_string();
        assert_eq!(
            forms.local.get("DATA_DIR").map(String::as_str),
            Some(format!("{host}/data").as_str())
        );

        // `run_steps` enters the step's scope, then `ResolvedTask::run` inherits
        // the captured launch for the nested task.
        let scope = SpawnScope::enter(&forms.local, None, &forms.remote, false, None);
        let launch = SpawnScope::capture();
        let nested = SpawnScope::inherit(&launch);
        assert_eq!(
            spawn_plain_env().get("DATA_DIR").map(String::as_str),
            Some(format!("{host}/data").as_str()),
            "the nested run still delivers this host's checkout path locally"
        );
        // The nested task's own placement reads those raw values from the scope.
        let spec = PlainCommand {
            command: "printf '%s\n' built",
            remote_command: None,
            cwd: &root,
            env: Vec::new(),
            capture: true,
            timeout_ms: None,
        };
        let (env, _) = remote_env_for_tests(&root, &spec, true);
        assert_eq!(
            env.get("DATA_DIR").map(String::as_str),
            Some("${BARGE_WORK_DIR}/data")
        );
        assert_eq!(
            env.get("ROOT").map(String::as_str),
            Some("${BARGE_WORK_DIR}")
        );
        assert!(env.values().all(|value| !value.contains(&host)), "{env:?}");
        let (_, script) = remote_env_for_tests(&root, &spec, false);
        assert!(!script.contains(&host), "{script}");
        drop(nested);

        // A step of the nested run that sets the key to a plain value replaces the
        // inherited placeholder, so the machine never gets a stale expansion.
        let shadowed =
            std::collections::BTreeMap::from([("DATA_DIR".to_owned(), format!("{host}/shadow"))]);
        let _nested_step = SpawnScope::enter(&shadowed, None, &[], false, None);
        let (shadow_env, _) = remote_env_for_tests(&root, &spec, true);
        assert_eq!(
            shadow_env.get("DATA_DIR").map(String::as_str),
            Some(format!("{host}/shadow").as_str()),
            "{shadow_env:?}"
        );
        drop(_nested_step);
        drop(scope);
    }
}
