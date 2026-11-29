mod bootstrap_command;
mod builtin_ports;
pub(crate) mod bundle_command;
mod changelog_command;
mod command_context;
mod container_command;
mod container_runtime;
mod container_runtime_prep;
mod contracts_command;
mod db_seed;
mod db_services;
mod defer_command;
mod deferral;
mod deploy_command;
mod deps_command;
mod docs_command;
mod doctor_ports;
mod embedded_runner;
mod entrypoints;
mod environment;
mod error;
mod exec_command;
mod execute;
mod feedback;
mod format_command;
mod fs_relay;
mod gateway_command;
mod host_process;
mod interactive_session;
mod managed_color;
mod managed_listener_readiness;
mod managed_run;
mod managed_secrets;
mod managed_shell;
mod managed_wait;
mod manifest;
mod owned_children;
mod program_fallback;
mod qa_group_command;
mod release_command;
mod render;
mod rhai_command;
mod run_control;
mod runtime_session_context;
mod scratch;
mod script_command;
#[cfg(test)]
mod scripted_doctor;
mod secret_environment;
mod secret_session;
mod secret_vault;
mod secrets_command;
mod service_command;
mod skill_command;
mod state_command;
mod state_command_artifact;
mod task_engine;
mod task_secrets;
mod tasks_command;
#[cfg(test)]
mod test_support;
mod uninstall_command;
mod util;
mod workspace_client;
mod workspace_command;

pub(in crate::runner) use bundle_command::run_bundle;
pub(in crate::runner) use changelog_command::run_changelog;
pub use command_context::command_repo_override_for_context;
pub(in crate::runner) use container_command::run_container_command;
pub(in crate::runner) use contracts_command::run_contracts;
pub(in crate::runner) use defer_command::run_defer;
pub(crate) use deferral::{
    deferred_builtins_for_root, deferred_builtins_from_catalogs, root_manifest_declares_task,
};
pub(in crate::runner) use deploy_command::run_deploy;
pub(in crate::runner) use deps_command::run_deps;
pub(in crate::runner) use docs_command::run_docs;
pub use entrypoints::resolve_command_root;
pub use error::RunnerError;

/// Whether this invocation may ask the operator an interactive question.
///
/// Explicit no-prompt settings and orchestrated runs suppress terminal prompts
/// even when an agent happens to inherit a PTY.
pub(in crate::runner) fn interactive_prompt_allowed(no_prompt_flag: bool) -> bool {
    interactive_prompt_allowed_with(
        no_prompt_flag,
        std::env::var("EFFIGY_NO_PROMPT").ok().as_deref(),
        std::env::var("EFFIGY_NON_INTERACTIVE").ok().as_deref(),
        std::env::var_os("EFFIGY_ADMISSION_HOOK").is_some(),
    )
}

fn interactive_prompt_allowed_with(
    no_prompt_flag: bool,
    no_prompt_env: Option<&str>,
    non_interactive_env: Option<&str>,
    admission_hook_set: bool,
) -> bool {
    let truthy = |value: Option<&str>| {
        value.is_some_and(|value| {
            let value = value.trim();
            value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
        })
    };

    !no_prompt_flag && !truthy(no_prompt_env) && !truthy(non_interactive_env) && !admission_hook_set
}

#[cfg(test)]
mod interactive_prompt_tests {
    use super::interactive_prompt_allowed_with;

    #[test]
    fn interactive_prompts_respect_opt_out_environment_and_cli_flag() {
        assert!(interactive_prompt_allowed_with(false, None, None, false));
        for (no_prompt_env, non_interactive_env, admission_hook_set, no_prompt_flag) in [
            (Some("1"), None, false, false),
            (None, Some("1"), false, false),
            (None, None, true, false),
            (None, None, false, true),
        ] {
            assert!(!interactive_prompt_allowed_with(
                no_prompt_flag,
                no_prompt_env,
                non_interactive_env,
                admission_hook_set,
            ));
        }
        assert!(interactive_prompt_allowed_with(
            false,
            Some("0"),
            Some("false"),
            false
        ));
    }
}

/// Refuses an environment that still sets a retired v0.15 switch, before any
/// command runs, so the change is named rather than silent.
pub fn check_retired_switches() -> Result<(), RunnerError> {
    task_engine::retired_switches()
}
pub(in crate::runner) use exec_command::run_exec;
pub(in crate::runner) use format_command::run_fmt;
pub(in crate::runner) use gateway_command::{
    run_gateway, run_internal_gateway, run_internal_gateway_identity,
};
pub(in crate::runner) use release_command::run_release;
pub(in crate::runner) use rhai_command::run_rhai;
pub(in crate::runner) use script_command::run_internal_script_run;
pub use secret_session::adopt_session_secret_access;
pub(in crate::runner) use secrets_command::run_secrets;
pub(in crate::runner) use service_command::run_service;
pub(in crate::runner) use skill_command::{run_skill, run_skill_passthrough};
pub(in crate::runner) use state_command::run_state;
pub use task_engine::{adopt_signal_router, capture_startup_executable, run_internal_kernel_entry};
pub(in crate::runner) use tasks_command::run_tasks;
pub(in crate::runner) use uninstall_command::run_uninstall;
pub(in crate::runner) use workspace_command::run_workspace;

/// Run one CLI command.
///
/// A container-mode workspace guest serves its static reads from the published
/// context and sends everything with authority over the one host channel
/// (contract 052 §8, §8), so the guest dispatch runs first. Anything else
/// is an ordinary host command and takes the host dispatch unchanged. A typed
/// Task retains its full argument tail; built-in guest requests need the original
/// CLI arguments through [`run_command_with_context_and_args`].
pub fn run_command(cmd: effigy_cli::Command) -> Result<String, RunnerError> {
    let context = effigy_context::EffigyRuntimeContext::capture_lossy(
        None,
        command_context::command_repo_override_for_context(&cmd),
    )
    .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    run_command_with_context(cmd, &context)
}

/// [`run_command`] with an already-captured runtime context. Built-in guest
/// requests without original arguments fail closed; use the argv-aware entry
/// for those requests.
pub fn run_command_with_context(
    cmd: effigy_cli::Command,
    context: &effigy_context::EffigyRuntimeContext,
) -> Result<String, RunnerError> {
    run_command_in(cmd, context, None)
}

/// Run a command with the original CLI arguments captured by its caller.
/// Task invocations retain their parsed argument tail; built-in guest requests
/// require this original array rather than arguments from the ambient process.
pub fn run_command_with_context_and_args(
    cmd: effigy_cli::Command,
    context: &effigy_context::EffigyRuntimeContext,
    original_args: &[String],
) -> Result<String, RunnerError> {
    run_command_in(cmd, context, Some(original_args))
}

fn run_command_in(
    cmd: effigy_cli::Command,
    context: &effigy_context::EffigyRuntimeContext,
    original_args: Option<&[String]>,
) -> Result<String, RunnerError> {
    if let Some(rendered) =
        workspace_client::guest_command(&cmd, original_args, context.invocation_cwd())?
    {
        return Ok(rendered);
    }
    entrypoints::run_command_with_context(cmd, context)
}

/// Run a resolved `effigy skill run --stdio passthrough` command and return the
/// task's exit status.
///
/// The caller must not render Effigy output around this result: the task owns
/// raw stdin/stdout/stderr, and only preflight or launch failures surface as
/// `Err` for a stderr diagnostic.
pub fn run_skill_passthrough_with_context(
    cmd: effigy_cli::Command,
    context: &effigy_context::EffigyRuntimeContext,
) -> Result<i32, RunnerError> {
    entrypoints::run_skill_passthrough_with_context(cmd, context)
}

#[cfg(test)]
#[path = "../tests/runner_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/json_contract_tests/mod.rs"]
mod json_contract_tests;

#[cfg(test)]
#[path = "../tests/task_ref_parser_tests.rs"]
mod task_ref_parser_tests;

/// Dispose only provably stale managed secret deliveries at CLI startup.
pub(crate) fn cleanup_managed_secrets() -> std::io::Result<()> {
    managed_secrets::sweep()
}
