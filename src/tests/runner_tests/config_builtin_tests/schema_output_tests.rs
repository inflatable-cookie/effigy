use crate::runner::tests::prelude::{
    assert_output_contains_all, assert_output_excludes_all, run_config_ok,
    workspace_with_empty_manifest,
};

#[test]
fn run_manifest_task_builtin_config_schema_prints_generated_json_schema() {
    let root = workspace_with_empty_manifest("builtin-config-schema");

    let out = run_config_ok(root, &["--schema"]);
    let parsed: serde_json::Value =
        serde_json::from_str(&out).expect("config --schema prints one JSON document");
    assert_eq!(parsed["title"], "effigy.toml");
    assert_eq!(
        parsed["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert!(parsed["$defs"]["ManifestTask"].is_object());
    assert!(parsed["properties"]["containers"].is_object());
    assert_output_contains_all(
        &out,
        &[
            "\"$schema\": \"https://json-schema.org/draft/2020-12/schema\"",
            "\"ManifestTask\": {",
            "\"containers\": {",
        ],
    );
    assert_output_excludes_all(
        &out,
        &[
            "Canonical strict-valid effigy.toml schema template",
            "Minimal strict-valid effigy.toml starter",
            "[manifest]",
        ],
    );
}

#[test]
fn run_manifest_task_builtin_config_schema_json_reports_schema_mode() {
    let root = workspace_with_empty_manifest("builtin-config-schema-json");

    let out = run_config_ok(root, &["--schema", "--json"]);
    let parsed: serde_json::Value =
        serde_json::from_str(&out).expect("config --schema --json prints one JSON envelope");
    assert_eq!(parsed["schema"], "effigy.config.v1");
    assert_eq!(parsed["mode"], "schema");
    assert!(parsed["text"]
        .as_str()
        .is_some_and(|text| text.contains("\"title\": \"effigy.toml\"")));
}
