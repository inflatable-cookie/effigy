use std::path::Path;

use effigy_cli::DeployArgs;
use effigy_deploy::{DeployError, DeployScriptRunner};
use effigy_rhai::RhaiSecretPolicy;

use super::command_context::resolve_active_repo_root;
use super::error::RunnerError;
use super::manifest::map_manifest_error_with_stale;
use super::script_command::execute_repo_rhai_script_with_secret_policy_and_env;

struct RunnerDeployScriptRunner;

impl DeployScriptRunner for RunnerDeployScriptRunner {
    fn run_script(
        &self,
        repo_root: &Path,
        task_name: &str,
        file: &Path,
        args: &[String],
        env: &[(String, String)],
        policy: RhaiSecretPolicy<'_>,
    ) -> Result<(), DeployError> {
        execute_repo_rhai_script_with_secret_policy_and_env(
            repo_root, task_name, file, args, policy, env,
        )
        .map_err(|error| DeployError::task_invocation(error.to_string()))
    }
}

impl From<DeployError> for RunnerError {
    fn from(value: DeployError) -> Self {
        match value {
            DeployError::TaskInvocation(message) => Self::TaskInvocation(message),
            DeployError::Manifest {
                error,
                stale_local_install,
            } => map_manifest_error_with_stale(error, stale_local_install),
            DeployError::StructuredJson(failure) => {
                Self::structured_json(failure.payload, failure.pretty, failure.human, None)
            }
        }
    }
}

pub(super) fn run_deploy(args: DeployArgs) -> Result<String, RunnerError> {
    let resolved = resolve_active_repo_root(args.repo_override)?;
    effigy_deploy::run_deploy(
        &resolved.resolved_root,
        args.subcommand,
        args.output_json,
        &RunnerDeployScriptRunner,
    )
    .map_err(RunnerError::from)
}
