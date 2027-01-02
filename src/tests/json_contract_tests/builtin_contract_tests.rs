use crate::runner::json_contract_tests::prelude::{execution::*, harness::*, json::*, runtime::*};
use effigy_cli::{BootstrapArgs, Command};

#[test]
fn builtin_help_json_contract_has_versioned_shape() {
    let parsed = run_invocation_json(temp_workspace("help-json-contract"), "help", &["--json"]);
    assert_schema_v1(&parsed, "effigy.help.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["topic"], "general");
    assert!(parsed["text"]
        .as_str()
        .is_some_and(|text| text.contains("Commands")));
}

#[test]
fn builtin_config_json_contract_has_versioned_shape() {
    let parsed = run_invocation_json(
        temp_workspace("config-json-contract"),
        "config",
        &["--json"],
    );
    assert_schema_v1(&parsed, "effigy.config.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["mode"], "reference");
    assert!(parsed["text"]
        .as_str()
        .is_some_and(|text| text.contains("# 086 - Manifest Key Reference")));
}

#[test]
fn bootstrap_plan_json_contract_has_versioned_shape() {
    let _lock = lock_test();
    let root = temp_workspace("bootstrap-plan-json-contract");
    write_manifest(
        &root.join("effigy.toml"),
        "[bootstrap]\nsetup = [\"prepare\"]\nstart = \"dev\"\n\n[tasks.prepare]\nrun = \"true\"\n\n[tasks.dev]\nrun = \"true\"\n",
    );

    let original_cwd = std::env::current_dir().expect("current dir");
    std::env::set_current_dir(&root).expect("set cwd");
    let parsed = parse_json(
        &run_command(Command::Bootstrap(BootstrapArgs {
            repo_url: None,
            path: None,
            branch: None,
            no_start: false,
            seed: false,
            no_seed: false,
            ephemeral: false,
            plan: true,
            output_json: true,
        }))
        .expect("run bootstrap plan"),
    );
    std::env::set_current_dir(original_cwd).expect("restore cwd");
    assert_schema_v1(&parsed, "effigy.bootstrap.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["phase"], "plan");
    assert_eq!(parsed["plan"]["setup"][0], "prepare");
    assert_eq!(parsed["plan"]["start"], "dev");
    assert!(parsed["plan"]["sources"].is_array());
}

#[test]
fn builtin_config_inspect_json_contract_has_versioned_shape() {
    let root = temp_workspace("config-inspect-json-contract");
    write_manifest(
        &root.join("effigy.toml"),
        r#"
[manifest]
include = ["effigy.tasks.toml", "effigy.docs.toml"]
"#,
    );
    write_manifest(
        &root.join("effigy.tasks.toml"),
        r#"
[tasks.dev]
run = "printf dev"
"#,
    );
    write_manifest(
        &root.join("effigy.docs.toml"),
        r#"
[docs_policy.indexes.topic]
file = "docs/knowledge/README.md"
dir = "docs/knowledge"
"#,
    );

    let parsed = run_invocation_json(root, "config", &["--inspect", "--json"]);
    assert_schema_v1(&parsed, "effigy.config.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["mode"], "inspect");
    assert_eq!(parsed["manifest_path"], "effigy.toml");
    assert!(parsed["evaluation_order"].is_array());
    assert!(parsed["include_graph"].is_array());
    assert!(parsed["value_sources"].is_array());
    assert!(parsed["effective_manifest"]
        .as_str()
        .is_some_and(|text| text.contains("[docs_policy.indexes.topic]")));
    assert!(parsed["selected_path"].is_null());
    assert!(parsed["selected_value"].is_null());
}

#[test]
fn builtin_config_inspect_path_json_contract_has_versioned_shape() {
    let root = temp_workspace("config-inspect-path-json-contract");
    write_manifest(
        &root.join("effigy.toml"),
        r#"
[manifest]
include = ["effigy.tasks.toml", "effigy.override.toml"]
"#,
    );
    write_manifest(
        &root.join("effigy.tasks.toml"),
        r#"
[tasks.qa]
run = "printf tasks"
"#,
    );
    write_manifest(
        &root.join("effigy.override.toml"),
        r#"
[tasks.docs]
run = "printf docs"
"#,
    );

    let parsed = run_invocation_json(
        root,
        "config",
        &["--inspect", "--path", "tasks.docs.run", "--json"],
    );
    assert_schema_v1(&parsed, "effigy.config.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["mode"], "inspect");
    assert_eq!(parsed["selected_path"], "tasks.docs.run");
    assert_eq!(parsed["selected_value"]["path"], "tasks.docs.run");
    assert_eq!(parsed["selected_value"]["source"], "effigy.override.toml");
    assert_eq!(parsed["selected_value"]["value"], "printf docs");
    assert!(parsed["selected_value"]["overrides"].is_array());
}

#[test]
fn builtin_init_json_contract_has_versioned_shape() {
    let root = temp_workspace("init-json-contract");
    let parsed = run_invocation_json(root, "init", &["--json"]);
    assert_schema_v1(&parsed, "effigy.init.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["written"], true);
    assert_eq!(parsed["dry_run"], false);
    assert_eq!(parsed["files"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["files"][0]["target"], "effigy.toml");
}

#[test]
fn retired_tasks_unlock_and_cache_refuse_with_the_explanation() {
    for (word, needle) in [("unlock", "--lock-wait-ms"), ("cache", "task cache")] {
        let root = temp_workspace(&format!("retired-tasks-{word}"));
        let error = run_manifest_task_with_cwd(
            &TaskInvocation {
                options: None,
                name: "tasks".to_owned(),
                args: vec![word.to_owned(), "--json".to_owned()],
            },
            root,
        )
        .expect_err("a retired tasks command refuses");
        let message = error.to_string();
        assert!(message.contains("was removed in v0.15"), "{message}");
        assert!(message.contains(needle), "{message}");
    }
}
