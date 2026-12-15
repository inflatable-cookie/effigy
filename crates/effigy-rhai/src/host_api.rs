use rhai::{Dynamic, Engine, EvalAltResult, ImmutableString, Map};
use std::sync::Arc;

use crate::surface::*;

use super::{
    active_rhai_has_secret, active_rhai_secret, active_rhai_set_secret, active_rhai_set_secrets,
    allocate_temp_dir, configure_process_command, dynamic_array_to_strings, effigy_result_map,
    emit_host_log, generate_jwt_env_keys_dynamic, generate_random_base64, host_command_output_map,
    map_to_json, module_feature_get_value, module_feature_no_args, module_feature_options,
    module_feature_string, module_feature_string_options, module_feature_two_strings,
    process_result_map, reject_recursive_effigy_process, resolve_runtime_path, rhai_runtime_error,
    run_feature_dynamic, run_process_streaming, run_process_streaming_with_options,
    run_process_teeing, run_process_teeing_with_options, with_local_node_bin_path, HostCallbacks,
    RhaiHostPaths, ScriptContext,
};

#[path = "host_api/container.rs"]
mod container;
#[path = "host_api/exec.rs"]
mod exec;
#[path = "host_api/feature_core.rs"]
mod feature_core;
#[path = "host_api/feature_misc.rs"]
mod feature_misc;
#[path = "host_api/forge.rs"]
mod forge;
#[path = "host_api/fs.rs"]
mod fs;
#[path = "host_api/git.rs"]
mod git;
#[path = "host_api/http.rs"]
mod http;
#[path = "host_api/process.rs"]
mod process;
#[path = "host_api/prompt.rs"]
mod prompt;
#[path = "host_api/search.rs"]
mod search;
#[path = "host_api/semver.rs"]
mod semver;
#[path = "host_api/state.rs"]
mod state;
#[path = "host_api/utility.rs"]
mod utility;

pub(super) fn register_host_api(
    engine: &mut Engine,
    context: Arc<ScriptContext>,
    callbacks: HostCallbacks,
    host_paths: RhaiHostPaths,
) {
    // Flat registrations (most commonly used)
    engine.register_fn("log", |message: ImmutableString| {
        let _ = emit_host_log(message.as_str(), false);
    });
    engine.register_fn("log_warn", |message: ImmutableString| {
        let _ = emit_host_log(message.as_str(), true);
    });
    engine.register_fn("env", |name: ImmutableString| -> String {
        // Resolve through the same per-run host-env overrides as the deploy
        // provider helpers, so `env("EFFIGY_DEPLOY_PROVIDER_CONTEXT")` sees
        // this run's context path rather than only the process environment.
        crate::lookup_host_env(name.as_str()).unwrap_or_default()
    });

    // Register all modules
    utility::register_utility_modules(engine, context.clone());
    engine.register_static_module(
        MODULE_RUNTIME,
        std::rc::Rc::new(build_runtime_module(context.clone(), host_paths)),
    );
    fs::register_fs_module(engine, context.clone());
    git::register_git_module(engine, context.clone());
    forge::register_forge_module(engine, context.clone());
    process::register_process_module(engine, context.clone());
    prompt::register_prompt_module(engine);
    semver::register_semver_module(engine);
    exec::register_exec_module(engine, context.clone(), callbacks.clone());
    http::register_http_module(engine, context.clone());
    search::register_search_module(engine, context.clone());
    state::register_state_module(engine, context.clone(), callbacks.clone());
    feature_core::register_core_feature_modules(engine, context.clone(), callbacks.clone());
    container::register_container_module(engine, context.clone(), callbacks.clone());
    feature_misc::register_misc_feature_modules(engine, context.clone(), callbacks.clone());
}

// Module builders

fn build_runtime_module(context: Arc<ScriptContext>, host_paths: RhaiHostPaths) -> rhai::Module {
    let mut module = rhai::Module::new();
    module.set_native_fn("paths", move || -> Result<Dynamic, Box<EvalAltResult>> {
        Ok(host_paths.to_rhai_map().into())
    });
    module.set_native_fn("context", move || -> Result<Dynamic, Box<EvalAltResult>> {
        let runtime_context = super::active_runtime_context_for_script(&context)
            .map_err(|error| rhai_runtime_error(error.to_string()))?;
        let mut host = Map::new();
        host.insert("os".into(), runtime_context.host().os.clone().into());
        host.insert("arch".into(), runtime_context.host().arch.clone().into());
        host.insert("no_color".into(), runtime_context.host().no_color.into());
        host.insert("ci".into(), runtime_context.host().ci.into());

        let mut value = Map::new();
        value.insert(
            "invocation_cwd".into(),
            runtime_context
                .invocation_cwd()
                .display()
                .to_string()
                .into(),
        );
        value.insert(
            "command_root".into(),
            runtime_context.command_root().display().to_string().into(),
        );
        value.insert(
            "repo_override".into(),
            runtime_context
                .repo_override()
                .map(|path| path.display().to_string())
                .unwrap_or_default()
                .into(),
        );
        value.insert(
            "task_source_root".into(),
            runtime_context
                .task_source()
                .map(|source| source.source_root.display().to_string())
                .unwrap_or_default()
                .into(),
        );
        value.insert(
            "task_source_manifest".into(),
            runtime_context
                .task_source()
                .map(|source| source.manifest_path.display().to_string())
                .unwrap_or_default()
                .into(),
        );
        value.insert(
            "invocation_mode".into(),
            match runtime_context.invocation_mode() {
                effigy_context::RuntimeInvocationMode::Host => "host",
                effigy_context::RuntimeInvocationMode::ContainerHandoff => "container_handoff",
            }
            .into(),
        );
        value.insert(
            "inside_container_handoff".into(),
            runtime_context.container().inside_container_handoff.into(),
        );
        value.insert("host".into(), host.into());
        Ok(value.into())
    });
    module
}
