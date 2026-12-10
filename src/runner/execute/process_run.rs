use super::context::ExecutionTaskContext;
use crate::runner::error::RunnerError;
use crate::runner::task_engine::{run_plain, EnvOverride, PlainCommand, TaskRun};
use effigy_env::secret::SecretString;
use effigy_kernel::outcome::WorkloadOutcome;

/// A plain host command under kernel custody. Text and JSON run the same
/// way; JSON only captures stdout and stderr for its envelope (K11).
pub(super) fn run_task_process(
    output_json: bool,
    verbose_root: bool,
    context: &ExecutionTaskContext<'_>,
    secret_env: Option<&[(&str, &SecretString)]>,
    inherited_env: &[(String, String)],
    run: &mut TaskRun,
    workload: &mut Option<WorkloadOutcome>,
) -> Result<String, RunnerError> {
    // An inherited value Effigy resolved is delivered plainly, exactly as the
    // child would have inherited it.
    let mut env = inherited_env
        .iter()
        .map(|(key, value)| (key.clone(), EnvOverride::Plain(value.clone())))
        .collect::<std::collections::BTreeMap<_, _>>();
    env.extend(secret_env.unwrap_or_default().iter().map(|(key, secret)| {
        (
            (*key).to_owned(),
            EnvOverride::Secret(secret.expose().to_owned()),
        )
    }));
    // Task-level and env-schema plain entries outrank secrets and inherited values.
    env.extend(
        context
            .env()
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    let env = env.into_iter().collect::<Vec<_>>();
    // A sequence step's raw `{repo}`/`{project}` values reach a nested task the
    // same way its expanded environment does: through the spawn scope. A remote
    // placement expands them on the machine instead of sending a host path.
    let exit = run_plain(
        run,
        PlainCommand {
            command: context.command(),
            remote_command: context.remote_command(),
            cwd: context.repo_for_task(),
            env,
            capture: output_json,
            timeout_ms: None,
        },
    )?;
    *workload = Some(exit.workload.clone());
    if output_json {
        let stdout = String::from_utf8_lossy(&exit.stdout);
        let stderr = String::from_utf8_lossy(&exit.stderr);
        let payload = super::json_payload::task_run_payload(
            context.selector,
            context.repo_for_task(),
            context.command(),
            Some(exit.code),
            &stdout,
            &stderr,
        );
        if exit.workload == WorkloadOutcome::Succeeded {
            return Ok(effigy_ui::encode_json(&payload, true)?);
        }
        return Err(RunnerError::task_json_failure(
            payload,
            &context.selector.task_name,
            exit.code,
            exit.workload,
            &stdout,
            &stderr,
        ));
    }
    if exit.workload == WorkloadOutcome::Succeeded {
        if verbose_root {
            return Ok(context.render_resolution_trace());
        }
        return Ok(String::new());
    }
    Err(RunnerError::TaskCommandFailure {
        command: context.command().to_owned(),
        code: Some(exit.code),
        stdout: String::new(),
        stderr: String::new(),
    })
}
