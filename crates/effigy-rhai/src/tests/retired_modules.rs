use super::*;
use crate::{rhai_surface_functions, rhai_surface_json};

/// Calls into retired script surface. Each must fail as an unknown module or
/// function that names `module` before anything runs, so no stub can dial out.
/// Rows are `(label, module, script)`; the label appears in every failure.
const RETIRED_CALLS: &[(&str, &str, &str)] = &[
    ("storage.provider", "storage", "storage::provider()"),
    (
        "storage.provider-options",
        "storage",
        "storage::provider(#{ provider: \"s3\" })",
    ),
    ("storage.status", "storage", "storage::status()"),
    (
        "storage.ls",
        "storage",
        "storage::ls(#{ bucket: \"assets\" })",
    ),
    (
        "storage.head",
        "storage",
        "storage::head(#{ bucket: \"assets\", key: \"a.txt\" })",
    ),
    (
        "storage.get",
        "storage",
        "storage::get(#{ bucket: \"assets\", key: \"a.txt\" })",
    ),
    (
        "storage.put",
        "storage",
        "storage::put(#{ bucket: \"assets\", key: \"a.txt\", body: \"x\" })",
    ),
    (
        "storage.delete",
        "storage",
        "storage::delete(#{ bucket: \"assets\", key: \"a.txt\" })",
    ),
    (
        "storage.status-endpoint",
        "storage",
        "storage::status(#{ bucket: \"assets\", endpoint: \"http://127.0.0.1:9\", path_style: true });",
    ),
    (
        "storage.get-endpoint",
        "storage",
        "storage::get(#{ bucket: \"assets\", key: \"a.txt\", endpoint: \"http://127.0.0.1:9\" });",
    ),
    (
        "storage.put-endpoint",
        "storage",
        "storage::put(#{ bucket: \"assets\", key: \"a.txt\", body: \"x\", endpoint: \"http://127.0.0.1:9\" });",
    ),
    (
        "storage.delete-endpoint",
        "storage",
        "storage::delete(#{ bucket: \"assets\", key: \"a.txt\", endpoint: \"http://127.0.0.1:9\" });",
    ),
    (
        "cache.inspect",
        "cache",
        "cache::inspect(#{ selector: \"build\" });",
    ),
    (
        "unlock.scopes",
        "unlock",
        "unlock::scopes(#{ \"all\": true });",
    ),
    (
        "scan.generated_assets",
        "scan",
        "scan::generated_assets(#{})",
    ),
    (
        "scan.generated_in_src",
        "scan",
        "scan::generated_in_src(#{})",
    ),
    ("scan.comment_ratio", "scan", "scan::comment_ratio(#{})"),
    (
        "scan.attention_markers",
        "scan",
        "scan::attention_markers(#{})",
    ),
    (
        "scan.stale_suppressions",
        "scan",
        "scan::stale_suppressions(#{})",
    ),
];

/// Modules that no longer exist at all, as opposed to `scan`, which keeps
/// other functions.
const RETIRED_MODULE_NAMES: &[&str] = &["storage", "cache", "unlock"];

#[test]
fn retired_script_calls_fail_as_unknown() {
    let root = temp_root("retired-calls");
    let context = ScriptContext {
        cwd: root.clone(),
        repo_root: root,
        task_name: "retired-calls".to_owned(),
        stop_requested: install_stop_requested_flag().expect("stop flag"),
    };
    for (label, module, call) in RETIRED_CALLS {
        let error = execute_rhai_script(&context, call, &[], &callbacks())
            .expect_err(&format!("{label}: a retired call must fail"));
        let message = error.to_string().to_lowercase();
        assert!(
            message.contains(module),
            "{label}: the error should name the retired module: {error}"
        );
        assert!(
            message.contains("not found"),
            "{label}: the error should be an unknown module or function failure: {error}"
        );
    }
}

#[test]
fn retired_modules_are_absent_from_the_listed_surface() {
    let functions = rhai_surface_functions();
    let surface = rhai_surface_json();
    let modules = surface["modules"].as_array().expect("modules array");
    let listed = surface["functions"].as_array().expect("functions array");
    for module in RETIRED_MODULE_NAMES {
        assert!(
            !MODULE_NAMES.contains(module),
            "{module}: still a registered module name"
        );
        assert!(
            functions.iter().all(|function| function.module != *module),
            "{module}: the surface inventory still lists its functions"
        );
        assert!(
            !modules.iter().any(|listed| listed == module),
            "{module}: the surface JSON still lists the module"
        );
        assert!(
            listed.iter().all(|function| function["module"] != *module),
            "{module}: the surface JSON still lists its functions"
        );
        let prefix = format!("{module}.");
        for descriptor in rhai_feature_descriptors() {
            assert!(
                !descriptor.id.starts_with(&prefix),
                "{module}: `{}` is retired and must not be dispatched",
                descriptor.id
            );
        }
    }
}
