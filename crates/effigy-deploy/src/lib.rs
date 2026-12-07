use std::path::Path;

use effigy_cli::DeploySubcommand;
use serde_json::Value;

mod code_ref;
mod config;
mod error;
mod export;
mod inputs;
mod model;
mod plan;
mod provider;
mod refuse;
mod report;
mod status;
mod text;

pub use error::DeployError;
pub use provider::phase::DeployScriptRunner;

/// Execute a resolved `deploy` subcommand against `repo_root`.
pub fn run_deploy(
    repo_root: &Path,
    subcommand: DeploySubcommand,
    output_json: bool,
    script_runner: &dyn DeployScriptRunner,
) -> Result<String, DeployError> {
    match subcommand {
        DeploySubcommand::Model { env } => run_deploy_model(repo_root, env.as_deref(), output_json),
        DeploySubcommand::Export {
            provider,
            env,
            path,
            plan,
        } => export::run_deploy_export(
            repo_root,
            provider,
            env.as_deref(),
            &path,
            plan,
            output_json,
            script_runner,
        ),
        DeploySubcommand::Plan { env, write_report } => {
            plan::run_deploy_plan(repo_root, &env, write_report, output_json, script_runner)
        }
        DeploySubcommand::Apply { env, .. } => {
            refuse::refuse_deploy_execution("apply", &env, output_json)
        }
        DeploySubcommand::Status { env } => {
            status::run_deploy_status(repo_root, &env, output_json, script_runner)
        }
        DeploySubcommand::History { env, limit } => {
            status::run_deploy_history(repo_root, &env, limit, output_json)
        }
        DeploySubcommand::Redeploy { env, .. } => {
            refuse::refuse_deploy_execution("redeploy", &env, output_json)
        }
    }
}

fn run_deploy_model(
    repo_root: &Path,
    env: Option<&str>,
    output_json: bool,
) -> Result<String, DeployError> {
    if !output_json {
        return Err(DeployError::task_invocation(
            "`deploy model` currently requires `--json`".to_owned(),
        ));
    }

    let model = model::derive::derive_deploy_model(repo_root, env)?;
    serde_json::to_string_pretty(&model).map_err(|error| {
        DeployError::task_invocation(format!("failed to encode deploy model: {error}"))
    })
}

pub(crate) fn render_command_result(
    output_json: bool,
    ok: bool,
    json: Value,
    text: String,
) -> Result<String, DeployError> {
    if output_json {
        let rendered = json.to_string();
        if ok {
            Ok(rendered)
        } else {
            Err(DeployError::task_invocation(rendered))
        }
    } else if ok {
        Ok(text)
    } else {
        Err(DeployError::task_invocation(text))
    }
}
