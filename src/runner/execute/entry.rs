use std::collections::BTreeMap;

use effigy_cli::TaskInvocation;
use effigy_execution::{ExecutionDispatchPlan, ExecutionPreflightInput, TaskExecutionRequest};
use effigy_manifest::TaskSelection;

use super::pipeline::run_execution_pipeline;
use super::planning::build_execution_preflight_from_input;
use crate::runner::error::RunnerError;
use crate::runner::task_engine::RunKey;

fn run_manifest_task_with_preflight_input(
    task: &TaskInvocation,
    mut input: ExecutionPreflightInput,
) -> Result<String, RunnerError> {
    let (task, run_key) = task_without_run_key(task)?;
    if run_key.is_some() {
        input.args = task.args.clone();
        input.task_options = task.options.clone();
    }
    let preflight = build_execution_preflight_from_input(input)?;
    let _local_dev_secrets = crate::runner::secret_session::activate_local_dev_secret_access(
        !preflight.plan && preflight.selector.task_name == "dev",
    );
    if preflight.plan {
        refuse_key_without_run(run_key.as_ref(), "`--plan` starts no run")?;
        return run_execution_pipeline(&task, preflight);
    }
    let selection = match resolve_selection_with_key(&task, &preflight, run_key.as_ref())? {
        super::selection::SelectionResolution::Selected { selection } => selection,
        super::selection::SelectionResolution::Output(output) => {
            return Ok(output);
        }
    };
    run_selected_task(&preflight, &selection, run_key.as_ref(), None)
}

fn run_manifest_task_with_preflight_input_and_env(
    task: &TaskInvocation,
    mut input: ExecutionPreflightInput,
    env_overrides: &BTreeMap<String, String>,
) -> Result<String, RunnerError> {
    let (task, run_key) = task_without_run_key(task)?;
    if run_key.is_some() {
        input.args = task.args.clone();
        input.task_options = task.options.clone();
    }
    let preflight = build_execution_preflight_from_input(input)?;
    let _local_dev_secrets = crate::runner::secret_session::activate_local_dev_secret_access(
        !preflight.plan && preflight.selector.task_name == "dev",
    );
    if preflight.plan {
        refuse_key_without_run(run_key.as_ref(), "`--plan` starts no run")?;
        return run_execution_pipeline(&task, preflight);
    }
    let selection = match resolve_selection_with_key(&task, &preflight, run_key.as_ref())? {
        super::selection::SelectionResolution::Selected { selection } => selection,
        super::selection::SelectionResolution::Output(output) => {
            return Ok(output);
        }
    };

    let mut overridden_task = selection.task.clone();
    for (key, value) in env_overrides {
        overridden_task.env.insert(key.clone(), value.clone());
    }
    let overridden_selection = effigy_manifest::TaskSelection {
        catalog: selection.catalog,
        task: &overridden_task,
        mode: selection.mode,
        evidence: selection.evidence,
        surface: selection.surface,
    };
    run_selected_task(&preflight, &overridden_selection, run_key.as_ref(), None)
}

/// Runs the selected task. A `--run-id` key that already names a run
/// attaches to that run and exits with its result: a repeat never starts a
/// second run (Q-006). Heavy admission happens inside the run's admission.
pub(super) fn run_selected_task(
    preflight: &super::planning::ExecutionPreflight,
    selection: &TaskSelection<'_>,
    run_key: Option<&RunKey>,
    tree: Option<super::sequence_run::ResolvedSteps>,
) -> Result<String, RunnerError> {
    // A workspace guest runs this task here like any other, except the one
    // declaration it cannot run: a task bound to the host.
    crate::runner::workspace_client::legacy::refuse_host_bound_task(
        &preflight.selector.task_name,
        selection.task,
    )?;
    // A task's own `--help` is answered from its declaration before any run,
    // gate or managed supervisor starts, exactly like a built-in's.
    if preflight.help {
        return super::pipeline::render_selected_task_help(preflight, selection);
    }
    if preflight.plan {
        return super::pipeline::render_resolved_selector_plan(preflight, selection);
    }
    let (platform, platform_explicit) = task_platform_for_run(
        preflight
            .invocation
            .options
            .as_ref()
            .and_then(|options| options.task_platform.as_deref()),
        crate::runner::task_engine::explicit_platform(),
        selection.catalog.manifest.task_platform(selection.task),
    );
    let _platform_scope = crate::runner::task_engine::SpawnScope::platform_with_explicit(
        (!platform.is_local()).then(|| platform.to_string()),
        platform_explicit,
    );

    let result = super::pipeline::managed::run_managed_task(preflight, selection, run_key)
        .and_then(|output| match output {
            Some(output) => Ok(output),
            None => {
                super::pipeline::standard::run_standard_task(preflight, selection, run_key, tree)
            }
        });
    match result {
        Err(RunnerError::RunKeyExists { run }) => {
            crate::runner::run_control::attach(&run, preflight.output_json)
        }
        other => other,
    }
}

/// The platform a task run uses, and whether an explicit CLI `--platform`
/// chose it. Precedence: this invocation's `--platform`, then an explicit
/// platform inherited from an enclosing run (a nested `run`-array subtask
/// keeps the operator's override instead of its own manifest platform),
/// then the task's manifest platform.
fn task_platform_for_run(
    cli_platform: Option<&str>,
    inherited_explicit: Option<Option<String>>,
    manifest_platform: effigy_manifest::ManifestTaskPlatform,
) -> (effigy_manifest::ManifestTaskPlatform, bool) {
    if let Some(value) = cli_platform {
        return (
            effigy_manifest::ManifestTaskPlatform::parse(value)
                .expect("CLI platform was validated"),
            true,
        );
    }
    if let Some(inherited) = inherited_explicit {
        let platform = match inherited {
            Some(value) => effigy_manifest::ManifestTaskPlatform::parse(&value)
                .expect("inherited explicit platform was validated when its scope was entered"),
            None => effigy_manifest::ManifestTaskPlatform::default(),
        };
        return (platform, true);
    }
    (manifest_platform, false)
}

fn resolve_selection_with_key<'a>(
    task: &TaskInvocation,
    preflight: &'a super::planning::ExecutionPreflight,
    key: Option<&RunKey>,
) -> Result<super::selection::SelectionResolution<'a>, RunnerError> {
    match super::selection::resolve_task_selection_with_key(task, preflight, key) {
        Err(RunnerError::RunKeyExists { run }) => {
            crate::runner::run_control::attach(&run, preflight.output_json)
                .map(super::selection::SelectionResolution::Output)
        }
        other => other,
    }
}

fn refuse_key_without_run(run_key: Option<&RunKey>, why: &str) -> Result<(), RunnerError> {
    match run_key {
        Some(key) => Err(RunnerError::task_invocation(format!(
            "`--run-id {}` names a task run, but {why}",
            key.key()
        ))),
        None => Ok(()),
    }
}

fn task_without_run_key(
    task: &TaskInvocation,
) -> Result<(TaskInvocation, Option<RunKey>), RunnerError> {
    if let Some(options) = &task.options {
        let key = options.run_id.as_deref().map(RunKey::parse).transpose()?;
        let mut task = task.clone();
        task.options.as_mut().expect("options present").run_id = None;
        return Ok((task, key));
    }
    Ok((task.clone(), None))
}

pub(in crate::runner) fn run_manifest_task_request(
    request: TaskExecutionRequest,
) -> Result<String, RunnerError> {
    let runtime_context = request.runtime_context.clone();
    if runtime_context.task_source().is_some() {
        crate::runner::command_context::with_runtime_context(&runtime_context, || {
            run_manifest_task_request_inner(request)
        })
    } else {
        run_manifest_task_request_inner(request)
    }
}

fn run_manifest_task_request_inner(request: TaskExecutionRequest) -> Result<String, RunnerError> {
    let plan = ExecutionDispatchPlan::from_request(request)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    let invocation = TaskInvocation {
        options: plan.request.task_options.clone(),
        name: plan.selector.clone(),
        args: plan.args.clone(),
    };
    let preflight_input = plan.preflight_input();

    if plan.request.environment.env.is_empty() {
        return run_manifest_task_with_preflight_input(&invocation, preflight_input);
    }

    let mut env_overrides = BTreeMap::new();
    for (key, value) in plan.request.environment.env {
        let value = value.into_string().map_err(|_| {
            RunnerError::task_invocation(format!(
                "execution request env override `{key}` is not valid UTF-8"
            ))
        })?;
        env_overrides.insert(key, value);
    }
    run_manifest_task_with_preflight_input_and_env(&invocation, preflight_input, &env_overrides)
}

#[cfg(test)]
mod tests {
    use super::task_platform_for_run;
    use effigy_manifest::ManifestTaskPlatform;

    fn manifest(value: &str) -> ManifestTaskPlatform {
        ManifestTaskPlatform::parse(value).expect("manifest platform")
    }

    #[test]
    fn an_explicit_cli_platform_outranks_a_nested_tasks_manifest_platform() {
        // `effigy --platform local validate` where a step runs a subtask
        // declaring `platform = "any"`: the subtask stays local.
        let (platform, explicit) = task_platform_for_run(Some("local"), None, manifest("any"));
        assert!(platform.is_local(), "{platform}");
        assert!(explicit);

        // The same override arriving through the enclosing run's explicit
        // scope (the in-process nested path carries no CLI options).
        let (platform, explicit) = task_platform_for_run(None, Some(None), manifest("any"));
        assert!(platform.is_local(), "{platform}");
        assert!(explicit);

        let (platform, explicit) =
            task_platform_for_run(None, Some(Some("linux-any".to_owned())), manifest("any"));
        assert_eq!(platform.to_string(), "linux-any");
        assert!(explicit);
    }

    #[test]
    fn without_an_explicit_platform_a_task_keeps_its_manifest_platform() {
        let (platform, explicit) = task_platform_for_run(None, None, manifest("any"));
        assert_eq!(platform.to_string(), "any");
        assert!(!explicit);

        // This invocation's own `--platform` still beats an inherited one.
        let (platform, explicit) = task_platform_for_run(
            Some("local"),
            Some(Some("linux-any".to_owned())),
            manifest("any"),
        );
        assert!(platform.is_local(), "{platform}");
        assert!(explicit);
    }
}
