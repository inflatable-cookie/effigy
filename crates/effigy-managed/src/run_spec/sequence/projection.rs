use crate::ManagedError;
use effigy_manifest::ManifestManagedRunStep;

use super::super::command::{wrap_command_with_task_env, wrap_remote_command_with_task_env};
use super::super::run_step::{resolve_remote_task_run_step, resolve_task_run_step};
use super::super::RunSpecContext;
use super::env_resolution::StepEnvAccumulator;

pub struct ProjectedRunSequence {
    pub commands: Vec<String>,
    pub timeouts: Vec<Option<u64>>,
    pub env: std::collections::BTreeMap<String, String>,
}

pub fn project_run_sequence(
    steps: &[ManifestManagedRunStep],
    context: RunSpecContext<'_>,
    env_overrides: &std::collections::BTreeMap<String, Option<String>>,
) -> Result<ProjectedRunSequence, ManagedError> {
    project_run_sequence_for_target(steps, context, env_overrides, false)
}

pub fn project_remote_run_sequence(
    steps: &[ManifestManagedRunStep],
    context: RunSpecContext<'_>,
    env_overrides: &std::collections::BTreeMap<String, Option<String>>,
) -> Result<ProjectedRunSequence, ManagedError> {
    project_run_sequence_for_target(steps, context, env_overrides, true)
}

fn project_run_sequence_for_target(
    steps: &[ManifestManagedRunStep],
    context: RunSpecContext<'_>,
    env_overrides: &std::collections::BTreeMap<String, Option<String>>,
    remote: bool,
) -> Result<ProjectedRunSequence, ManagedError> {
    let mut commands = Vec::<String>::with_capacity(steps.len());
    let mut timeouts = Vec::with_capacity(steps.len());
    let mut env = std::collections::BTreeMap::new();
    let mut env_state =
        StepEnvAccumulator::new(context.task_env_file, context.runtime_env_schema_override)?;

    for step in steps {
        env_state.apply_from_step(
            context.task_name,
            step,
            context.env_profiles,
            context.repo_root,
            context.catalogs,
        )?;
        let command = if remote {
            resolve_remote_task_run_step(step, context)?
        } else {
            resolve_task_run_step(step, context)?
        };
        // A host run in a runtime-scoped checkout resolves the canonical
        // declared backing-service alias in the value each step receives
        // (effigy#431, contract 005).
        let mut step_env = env_state.chained_env().clone();
        effigy_core::host_alias::resolve_env(&mut step_env, context.host_env_aliases);
        for (key, value) in env_overrides {
            match value {
                Some(value) => {
                    step_env.insert(key.clone(), value.clone());
                }
                None => {
                    step_env.remove(key);
                }
            }
        }
        // Chained keys persist in every later statement. Only those present
        // from the first statement are delivered throughout this workload.
        if commands.is_empty() {
            env = step_env.clone();
        }
        let wrapped = if remote {
            wrap_remote_command_with_task_env(command, &step_env, context.task_env)
        } else {
            wrap_command_with_task_env(command, &step_env, context.repo_root)
        };
        commands.push(wrapped);
        timeouts.push(step.timeout_ms());
    }

    Ok(ProjectedRunSequence {
        commands,
        timeouts,
        env,
    })
}
