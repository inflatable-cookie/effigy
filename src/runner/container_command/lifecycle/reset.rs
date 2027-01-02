use crate::runner::command_context::resolve_active_command_context;
use crate::runner::container_command::closeout::maybe_confirm_container_reset_wipe_data;
use crate::runner::container_command::{
    deregister_runtime_gateway_routes, runtime_error_from_runner, support, RunnerError,
};
use crate::runner::environment;
use effigy_containers::load_container_policy;
use effigy_runtime::write::run_container_reset;
use std::path::Path;

pub(in crate::runner) fn run_container_reset_adapter(
    repo_root: &Path,
    name: Option<&str>,
    keep_data: bool,
    wipe_data: bool,
    yes: bool,
    no_vm_cache_drop: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    let policy = load_container_policy(repo_root, name)?;
    maybe_confirm_container_reset_wipe_data(&policy, wipe_data, output_json, yes)?;
    let shutdown = environment::shutdown_hook(environment::Stop::Reset, output_json);
    run_container_reset(
        repo_root,
        name,
        keep_data,
        wipe_data,
        no_vm_cache_drop,
        output_json,
        deregister_runtime_gateway_routes,
        |repo_root, policy, classification| {
            support::remove_reset_volumes(repo_root, policy, classification)
                .map_err(runtime_error_from_runner)
        },
        |repo_root, policy, effect| shutdown(repo_root, policy, effect).map(|_| ()),
    )
    .map_err(Into::into)
}

pub(in crate::runner) fn run_container_reset_command(
    repo_override: Option<std::path::PathBuf>,
    name: Option<&str>,
    keep_data: bool,
    wipe_data: bool,
    yes: bool,
    no_vm_cache_drop: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    let context = resolve_active_command_context(repo_override)?;
    run_container_reset_adapter(
        &context.resolved.resolved_root,
        name,
        keep_data,
        wipe_data,
        yes,
        no_vm_cache_drop,
        output_json,
    )
}
