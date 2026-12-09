//! The `parallel` run step: resolve its members before admission, run each as
//! its own process under custody, and report them one whole block at a time.
//!
//! Members never run in this process. A task or built-in reference becomes an
//! Effigy child, so concurrent members share no thread state and no output
//! stream, and the composed task's one admission covers all of them.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use effigy_core::output_cap;
use effigy_env::secret::SecretString;
use effigy_kernel::outcome::WorkloadOutcome;
use effigy_manifest::{ManifestManagedRunStep, ManifestParallelStep, TaskSelection};

use super::{
    helper_step, prepare_command, resolve_step_action, step_target, PreparedCommand, ResolvedStep,
    StepAction, StepExit,
};
use crate::runner::error::RunnerError;
use crate::runner::execute::preflight::ExecutionPreflight;
use crate::runner::task_engine::{
    run_pool, EnvOverride, MemberResult, MemberState, MemberStream, OnFailure, PoolMember,
    PoolResult, TaskRun,
};

/// A host's upper bound on the workers of any `parallel` step.
pub(super) const CONCURRENCY_ENV: &str = "EFFIGY_TASK_CONCURRENCY";

/// How many members of one group may be in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runner::execute) struct Limits {
    pub(in crate::runner::execute) declared: NonZeroUsize,
    pub(in crate::runner::execute) host: Option<NonZeroUsize>,
    /// The declared bound, lowered to the host's bound and the member count.
    pub(in crate::runner::execute) effective: NonZeroUsize,
}

impl Limits {
    fn new(declared: NonZeroUsize, host: Option<NonZeroUsize>, members: NonZeroUsize) -> Self {
        let effective = host
            .map_or(declared, |host| declared.min(host))
            .min(members);
        Self {
            declared,
            host,
            effective,
        }
    }

    /// The bound each member inherits, so groups nested inside members cannot
    /// multiply past the host's bound.
    fn member_share(self) -> Option<NonZeroUsize> {
        self.host
            .map(|host| NonZeroUsize::new(host.get() / self.effective).unwrap_or(NonZeroUsize::MIN))
    }
}

fn host_bound(raw: Option<OsString>) -> Result<Option<NonZeroUsize>, RunnerError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let text = raw.to_string_lossy();
    if text.trim().is_empty() {
        return Ok(None);
    }
    text.trim().parse::<NonZeroUsize>().map(Some).map_err(|_| {
        RunnerError::task_invocation(format!(
            "`{CONCURRENCY_ENV}` must be a worker count of at least 1, not `{text}`"
        ))
    })
}

pub(super) struct ResolvedParallel {
    pub(super) limits: Limits,
    pub(super) fail_fast: bool,
    pub(super) members: Vec<ResolvedStep>,
}

/// A resolved group whose members carry their delivered environments.
pub(super) struct PlannedParallel {
    pub(super) limits: Limits,
    pub(super) fail_fast: bool,
    pub(super) members: Vec<PlannedMember>,
}

pub(super) struct PlannedMember {
    pub(super) action: StepAction,
    pub(super) declaration: ManifestManagedRunStep,
    pub(super) env: BTreeMap<String, String>,
    pub(super) secrets: Vec<(String, SecretString)>,
}

pub(super) fn resolve(
    group: &ManifestParallelStep,
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    passthrough: &[String],
    ancestors: &mut Vec<(PathBuf, String)>,
) -> Result<ResolvedParallel, RunnerError> {
    let task_name = &preflight.selector.task_name;
    let invalid = |reason: String| {
        RunnerError::task_invocation(format!("task `{task_name}` parallel step {reason}"))
    };
    let declared = group.validate().map_err(invalid)?;
    let count = NonZeroUsize::new(group.parallel.len()).unwrap_or(NonZeroUsize::MIN);
    let limits = Limits::new(
        declared,
        host_bound(std::env::var_os(CONCURRENCY_ENV))?,
        count,
    );
    let members = group
        .parallel
        .iter()
        .enumerate()
        .map(|(index, member)| {
            let position = index + 1;
            let action =
                match resolve_step_action(member, preflight, selection, passthrough, ancestors)? {
                    StepAction::Command { .. }
                        if !crate::runner::execute::pipeline::standard::runs_plain_host_command(
                            preflight, selection,
                        ) =>
                    {
                        return Err(invalid(format!(
                            "member {position} is a shell command in a container-bound task; parallel commands run on the host, so declare it as its own task and reference it with `task = ...`"
                        )));
                    }
                    StepAction::Task(_) if preflight.task_source.is_some() => {
                        return Err(invalid(format!(
                            "member {position} is a task reference in an external skill task, which cannot run in its own process; run it as a sequential step"
                        )));
                    }
                    // A container exec normally runs inside this process.
                    StepAction::Exec {
                        args,
                        cwd,
                        reference_args,
                    } => helper_step(args.repo_override, "exec", &reference_args, cwd, false)?,
                    action => action,
                };
            Ok(ResolvedStep {
                action,
                declaration: member.clone(),
            })
        })
        .collect::<Result<Vec<_>, RunnerError>>()?;
    refuse_shared_exclusions(&members, selection.task.lock.as_deref()).map_err(invalid)?;
    Ok(ResolvedParallel {
        limits,
        fail_fast: group.fail_fast,
        members,
    })
}

/// A lock a member's process holds while it runs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Exclusion {
    /// A task's own lock: its catalog, name and any argument scope.
    Task(String, String, Option<String>),
    /// A declared `lock = "<name>"`.
    Shared(String),
}

impl std::fmt::Display for Exclusion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Task(_, task, _) => write!(f, "run task `{task}`"),
            Self::Shared(lock) => write!(f, "take lock `{lock}`"),
        }
    }
}

/// Members hold their locks in separate processes, so two that need the same
/// one would race to fail. Refuse that before anything runs.
fn refuse_shared_exclusions(
    members: &[ResolvedStep],
    group_lock: Option<&str>,
) -> Result<(), String> {
    let mut taken = BTreeMap::new();
    if let Some(lock) = group_lock.map(str::trim).filter(|lock| !lock.is_empty()) {
        taken.insert(Exclusion::Shared(lock.to_owned()), None);
    }
    for (index, member) in members.iter().enumerate() {
        let position = index + 1;
        let mut held = BTreeSet::new();
        collect_exclusions(member, &mut held);
        for exclusion in held {
            match taken.insert(exclusion.clone(), Some(position)) {
                None => {}
                Some(Some(other)) => {
                    return Err(format!(
                        "members {other} and {position} both {exclusion}, which only one process can do at a time; give them separate tasks or locks, use `run` commands, or run them as sequential steps"
                    ));
                }
                Some(None) => {
                    return Err(format!(
                        "member {position} would {exclusion}, which the composed task already holds"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn collect_exclusions(step: &ResolvedStep, held: &mut BTreeSet<Exclusion>) {
    match &step.action {
        StepAction::Task(child) => {
            let name = &child.preflight.selector.task_name;
            let scope = (name == crate::runner::task_engine::ARGUMENT_SCOPED_TASK
                && !child.preflight.runtime_args_exec.passthrough.is_empty())
            .then(|| {
                crate::runner::util::render_passthrough_args(
                    &child.preflight.runtime_args_exec.passthrough,
                )
            });
            held.insert(Exclusion::Task(
                child.catalog_root.display().to_string(),
                name.clone(),
                scope,
            ));
            if let Some(lock) = child.task.lock.as_deref().map(str::trim) {
                if !lock.is_empty() {
                    held.insert(Exclusion::Shared(lock.to_owned()));
                }
            }
            for step in &child.tree.steps {
                collect_exclusions(step, held);
            }
        }
        StepAction::Parallel(group) => {
            for member in &group.members {
                collect_exclusions(member, held);
            }
        }
        _ => {}
    }
}

/// A member's name in output and records: its `id`, else what it runs.
pub(in crate::runner::execute) fn member_label(member: &ManifestManagedRunStep) -> String {
    const MAX: usize = 60;
    let label = member
        .id()
        .map(str::to_owned)
        .or_else(|| step_target(member).map(|(_, target)| target))
        .unwrap_or_default();
    let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if label.chars().count() <= MAX {
        label
    } else {
        format!("{}...", label.chars().take(MAX - 3).collect::<String>())
    }
}

pub(super) struct GroupContext<'a> {
    pub(super) preflight: &'a ExecutionPreflight,
    pub(super) selection: &'a TaskSelection<'a>,
    pub(super) root: &'a Path,
    pub(super) task_name: &'a str,
    pub(super) passthrough: &'a [String],
    /// The group step's own label.
    pub(super) step: &'a str,
}

/// Runs one group as the step `run`, returning the step's exit and its record.
pub(super) fn execute(
    group: PlannedParallel,
    context: &GroupContext<'_>,
    run: &mut TaskRun,
) -> Result<(StepExit, serde_json::Value), RunnerError> {
    let PlannedParallel {
        limits,
        fail_fast,
        members,
    } = group;
    let share = limits.member_share();
    let mut labels = Vec::with_capacity(members.len());
    let mut commands = Vec::with_capacity(members.len());
    for member in members {
        let PlannedMember {
            action,
            declaration,
            env,
            secrets,
        } = member;
        let label = member_label(&declaration);
        // Parallel members run as pool processes, which never place remotely.
        let PreparedCommand {
            command,
            cwd,
            mut overrides,
            effigy_argv,
            ..
        } = prepare_command(
            action,
            context.preflight,
            context.selection,
            context.root,
            (context.task_name, context.passthrough),
        )?;
        if let Some(share) = share {
            overrides.push((
                CONCURRENCY_ENV.to_owned(),
                EnvOverride::Plain(share.to_string()),
            ));
        }
        commands.push(PoolMember {
            label: label.clone(),
            command,
            effigy_argv,
            cwd,
            env,
            secrets,
            overrides,
            timeout_ms: declaration.timeout_ms(),
        });
        labels.push(label);
    }

    let report = Report {
        task_name: context.task_name,
        labels: &labels,
    };
    let text = !context.preflight.output_json;
    let on_failure = if fail_fast {
        OnFailure::StopOthers
    } else {
        OnFailure::RunAll
    };
    let outcome = run_pool(
        run,
        limits.effective,
        on_failure,
        commands,
        |index, result| {
            for warning in &result.warnings {
                let _ = output_cap::write(
                    output_cap::Stream::Stderr,
                    format!("warning: member `{}`: {warning}\n", report.labels[index]).as_bytes(),
                );
            }
            if text {
                print(&report.completion(index, result));
            }
        },
    )?;

    // A signal, a stop request or the group's deadline decides the result of a
    // group it cut short; otherwise a failed member does.
    let passed = outcome
        .members
        .iter()
        .all(|member| member.state == MemberState::Passed);
    let (code, workload) = if passed {
        (0, WorkloadOutcome::Succeeded)
    } else {
        crate::runner::task_engine::pending_stop(context.step)
            .unwrap_or_else(|| deciding_exit(&outcome, on_failure))
    };

    let (stdout, stderr) = if text {
        if !passed {
            let summary = report.summary(&outcome);
            print(&summary);
            // The step's retained failure record holds what the summary showed.
            crate::runner::scratch::record_relayed(&summary, &[]);
        } else {
            print(report.tally("passed", &outcome).as_bytes());
        }
        (String::new(), String::new())
    } else {
        report.captured(&outcome)
    };
    let record = serde_json::json!({
        "concurrency": limits.declared,
        "host_concurrency": limits.host,
        "effective_concurrency": limits.effective,
        "fail_fast": fail_fast,
        "members": outcome
            .members
            .iter()
            .enumerate()
            .map(|(index, member)| report.member_record(index, member))
            .collect::<Vec<_>>(),
    });
    Ok(((code, stdout, stderr, workload), record))
}

/// The exit a failed group reports: under `fail_fast` the member that failed
/// first, otherwise the first failed member as declared.
fn deciding_exit(outcome: &PoolResult, on_failure: OnFailure) -> (i32, WorkloadOutcome) {
    let by_state = |state: MemberState| {
        outcome
            .members
            .iter()
            .position(|member| member.state == state)
    };
    let index = match on_failure {
        OnFailure::StopOthers => outcome.first_failure,
        OnFailure::RunAll => by_state(MemberState::Failed),
    }
    .or_else(|| by_state(MemberState::Cancelled));
    match index.map(|index| &outcome.members[index]) {
        Some(member) => (member.code.unwrap_or(1), member.workload.clone()),
        None => (1, WorkloadOutcome::Failed { code: 1 }),
    }
}

fn print(bytes: &[u8]) {
    // Observability only: a closed reader never changes the run (K10). Whole
    // blocks go to one stream so a member's output stays under its label.
    let _ = output_cap::write(output_cap::Stream::Stdout, bytes);
}

struct Report<'a> {
    task_name: &'a str,
    labels: &'a [String],
}

impl Report<'_> {
    fn heading(&self, index: usize, state: &str) -> String {
        format!(
            "==> {} [{}/{}] {}: {state}\n",
            self.task_name,
            index + 1,
            self.labels.len(),
            self.labels[index]
        )
    }

    /// What the operator sees as a member ends. A failed member's output
    /// waits for the summary, so it appears once and with its peers.
    fn completion(&self, index: usize, member: &MemberResult) -> Vec<u8> {
        let seconds = member.elapsed.as_secs_f64();
        match member.state {
            MemberState::Passed => block(
                self.heading(index, &format!("passed in {seconds:.1}s")),
                member,
                &member.output.merged(),
            ),
            MemberState::Failed => self
                .heading(
                    index,
                    &format!(
                        "failed with exit code {} in {seconds:.1}s; output follows in the summary",
                        member.code.unwrap_or(1)
                    ),
                )
                .into_bytes(),
            MemberState::Cancelled | MemberState::NotStarted => self
                .heading(index, &format!("cancelled after {seconds:.1}s"))
                .into_bytes(),
        }
    }

    fn tally(&self, verdict: &str, outcome: &PoolResult) -> String {
        let count = |state| {
            outcome
                .members
                .iter()
                .filter(|member| member.state == state)
                .count()
        };
        format!(
            "==> {} parallel step {verdict}: {} passed, {} failed, {} cancelled, {} not started\n",
            self.task_name,
            count(MemberState::Passed),
            count(MemberState::Failed),
            count(MemberState::Cancelled),
            count(MemberState::NotStarted),
        )
    }

    /// Every member that did not pass: failures with their exit code and
    /// output, then the ones that were stopped or never started.
    fn summary(&self, outcome: &PoolResult) -> Vec<u8> {
        let mut summary = self.tally("failed", outcome).into_bytes();
        let members = || outcome.members.iter().enumerate();
        for (index, member) in members().filter(|(_, m)| m.state == MemberState::Failed) {
            summary.extend(block(
                self.heading(
                    index,
                    &format!("failed with exit code {}", member.code.unwrap_or(1)),
                ),
                member,
                &member.output.merged(),
            ));
        }
        for (index, member) in members() {
            let state = match member.state {
                MemberState::Cancelled => "cancelled",
                MemberState::NotStarted => "not started",
                MemberState::Passed | MemberState::Failed => continue,
            };
            summary.extend(self.heading(index, state).into_bytes());
        }
        summary
    }

    /// Labelled captures for machine output, in declaration order.
    fn captured(&self, outcome: &PoolResult) -> (String, String) {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        for (index, member) in outcome.members.iter().enumerate() {
            let state = match (member.state, member.code) {
                (MemberState::Failed, Some(code)) => format!("failed with exit code {code}"),
                (state, _) => state.as_str().replace('_', " "),
            };
            stdout.extend(block(
                self.heading(index, &state),
                member,
                &member.output.stream(MemberStream::Stdout),
            ));
            let errors = member.output.stream(MemberStream::Stderr);
            if member.state == MemberState::Failed || !errors.is_empty() {
                stderr.extend(block(self.heading(index, &state), member, &errors));
            }
        }
        if outcome
            .members
            .iter()
            .any(|member| member.state != MemberState::Passed)
        {
            stderr.extend(self.tally("failed", outcome).into_bytes());
        }
        (
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        )
    }

    fn member_record(&self, index: usize, member: &MemberResult) -> serde_json::Value {
        let text = |stream| String::from_utf8_lossy(&member.output.stream(stream)).into_owned();
        serde_json::json!({
            "index": index,
            "member": self.labels[index],
            "state": member.state.as_str(),
            "run_id": member.run.map(|run| run.to_string()),
            "exit_code": member.code,
            "outcome": member.workload,
            "elapsed_ms": u64::try_from(member.elapsed.as_millis()).unwrap_or(u64::MAX),
            "stdout": text(MemberStream::Stdout),
            "stderr": text(MemberStream::Stderr),
            "omitted_bytes": member.output.omitted,
        })
    }
}

/// A heading and the output under it, always ending on a line boundary.
fn block(heading: String, member: &MemberResult, output: &[u8]) -> Vec<u8> {
    let mut block = heading.into_bytes();
    if member.output.omitted > 0 {
        block.extend(
            format!(
                "[{} bytes of earlier output omitted]\n",
                member.output.omitted
            )
            .into_bytes(),
        );
    }
    block.extend_from_slice(output);
    if !block.ends_with(b"\n") {
        block.push(b'\n');
    }
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(value: usize) -> NonZeroUsize {
        NonZeroUsize::new(value).expect("a positive count")
    }

    #[test]
    fn the_effective_bound_is_the_lowest_of_declared_host_and_member_count() {
        for (declared, host, members, effective, share) in [
            (4, None, 10, 4, None),
            (4, Some(2), 10, 2, Some(1)),
            (2, Some(8), 10, 2, Some(4)),
            (8, Some(4), 2, 2, Some(2)),
            (3, Some(8), 10, 3, Some(2)),
        ] {
            let limits = Limits::new(count(declared), host.map(count), count(members));
            assert_eq!(limits.effective, count(effective), "{declared} {host:?}");
            assert_eq!(
                limits.member_share(),
                share.map(count),
                "{declared} {host:?}"
            );
        }
    }

    #[test]
    fn the_host_bound_is_optional_and_refuses_anything_but_a_positive_count() {
        assert_eq!(host_bound(None).unwrap(), None);
        assert_eq!(host_bound(Some("  ".into())).unwrap(), None);
        assert_eq!(host_bound(Some(" 3 ".into())).unwrap(), Some(count(3)));
        for invalid in ["0", "-1", "many"] {
            let error = host_bound(Some(invalid.into())).expect_err(invalid);
            assert!(error.to_string().contains(CONCURRENCY_ENV), "{error}");
        }
    }
}
