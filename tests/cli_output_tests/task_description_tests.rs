use effigy_test_support::process::FixtureCommandExt;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

use super::support::temp_workspace;

const DESCRIPTION: &str = "Hello demo: windowed harness sample";

fn write_description_workspace(name: &str) -> std::path::PathBuf {
    let root = temp_workspace(name);
    fs::write(
        root.join("effigy.toml"),
        format!(
            r#"[tasks."demo:hello"]
group = "Demos"
description = "{DESCRIPTION}"
run = "printf 'ran:%s' {{args}}; touch ran-marker.txt"

[tasks.plain]
run = "printf plain; touch plain-marker.txt"
"#
        ),
    )
    .expect("write manifest");
    root
}

fn run_effigy(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(args)
        .current_dir(root)
        .env("NO_COLOR", "1")
        .env("EFFIGY_ACTIVE_VERSION", env!("CARGO_PKG_VERSION"))
        .output_owned()
        .expect("run effigy")
}

fn stdout_of(output: Output) -> String {
    assert!(output.status.success(), "effigy command failed");
    String::from_utf8(output.stdout).expect("utf8 stdout")
}

#[test]
fn cli_tasks_show_descriptions_in_text_and_json() {
    let root = write_description_workspace("task-description");
    let text = stdout_of(run_effigy(&root, &["tasks"]));
    let lines = [
        "- demo:hello : effigy.toml",
        "      printf 'ran:%s' {args}",
        &format!("      {DESCRIPTION}"),
        "- plain : effigy.toml",
    ];
    let offsets = lines.map(|line| {
        text.find(line)
            .unwrap_or_else(|| panic!("missing {line}: {text}"))
    });
    assert!(offsets.windows(2).all(|pair| pair[0] < pair[1]), "{text}");

    let json = stdout_of(run_effigy(&root, &["--json", "tasks"]));
    let parsed: Value = serde_json::from_str(&json).expect("json output");
    assert_eq!(parsed["result"]["schema"], "effigy.tasks.v1");
    let rows = parsed["result"]["catalog_tasks"]
        .as_array()
        .expect("catalog rows");
    let declared = rows.iter().find(|row| row["task"] == "demo:hello").unwrap();
    assert_eq!(declared["description"], DESCRIPTION);
    assert_eq!(declared["group"], "Demos");
    let plain = rows.iter().find(|row| row["task"] == "plain").unwrap();
    assert_eq!(plain.get("description"), Some(&Value::Null), "{plain}");
}

#[test]
fn cli_task_help_prints_the_declaration_without_running_the_task() {
    let root = write_description_workspace("task-description-help");
    let description = format!("Description: {DESCRIPTION}");
    for (task, marker, described) in [
        ("demo:hello", "ran-marker.txt", true),
        ("plain", "plain-marker.txt", false),
    ] {
        let text = stdout_of(run_effigy(&root, &[task, "--help"]));
        assert!(text.contains(&format!("Task: {task}")), "{text}");
        if described {
            for expected in [
                "Group: Demos",
                &description,
                "Run: printf 'ran:%s' {args}; touch ran-marker.txt",
                "Manifest: ",
            ] {
                assert!(text.contains(expected), "{text}");
            }
        } else {
            assert!(!text.contains("Description:"), "{text}");
        }
        assert!(!root.join(marker).exists(), "{task} must not run");
    }

    let json = stdout_of(run_effigy(&root, &["--json", "demo:hello", "--help"]));
    let parsed: Value = serde_json::from_str(&json).expect("json output");
    assert_eq!(parsed["schema"], "effigy.command.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["result"]["schema"], "effigy.help.v1");
    assert_eq!(parsed["result"]["schema_version"], 1);
    assert_eq!(parsed["result"]["topic"], "demo:hello");
    assert!(
        parsed["result"]["text"]
            .as_str()
            .unwrap()
            .contains(&description),
        "{parsed}"
    );
    assert!(
        !root.join("ran-marker.txt").exists(),
        "JSON help must not run the task"
    );
}
