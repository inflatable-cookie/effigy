use effigy_test_support::process::FixtureCommandExt;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use super::support::{
    parse_stdout_json, run_json_cli_command, temp_execution_workspace, temp_workspace,
};

fn run_from(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(root)
        .args(args)
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run effigy")
}

#[test]
fn cli_delimiter_preserves_task_arguments_and_repo_selection() {
    let home = temp_execution_workspace("cli-passthrough-home");
    let other = temp_execution_workspace("cli-passthrough-other");
    fs::write(
        home.join("effigy.toml"),
        r#"
[tasks.echo]
run = "printf 'root=%s args=%s' {repo} {args}"
[tasks."test:unit"]
run = "printf 'args=%s' {args}"
"#,
    )
    .expect("write home manifest");
    fs::write(
        other.join("effigy.toml"),
        "[tasks.other]\nrun = 'printf switched'\n",
    )
    .expect("write other manifest");
    let home_path = home.to_str().unwrap();
    let other_path = other.to_str().unwrap();
    for (args, success, name, required, absent) in [
        (
            &["--json", "echo", "--", "--repo", other_path][..],
            true,
            "echo",
            &[home_path, "--repo"][..],
            &["switched"][..],
        ),
        (
            &["--json", "--repo", other_path, "echo"][..],
            false,
            "echo",
            &[][..],
            &[][..],
        ),
        (
            &["--json", "test:unit", "--", "src/foo.test.ts"][..],
            true,
            "test:unit",
            &["src/foo.test.ts"][..],
            &["args='--'"][..],
        ),
    ] {
        let output = run_from(&home, args);
        assert_eq!(output.status.success(), success, "{args:?}: {output:?}");
        if success {
            let parsed = parse_stdout_json(&output);
            assert_eq!(parsed["ok"], true);
            assert_eq!(parsed["command"]["name"], name);
            let text = parsed["result"]["stdout"].as_str().unwrap();
            for marker in required {
                assert!(text.contains(marker), "{args:?}: {text}");
            }
            for marker in absent {
                assert!(!text.contains(marker), "{args:?}: {text}");
            }
            if name == "test:unit" {
                assert!(!text.trim_end().ends_with("args="), "{args:?}: {text}");
            }
        }
    }
}

#[test]
fn cli_json_after_passthrough_delimiter_does_not_emit_envelope() {
    let root = temp_workspace("cli-json-after-delimiter");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.echo]\nrun = 'printf home'\n",
    )
    .expect("write manifest");

    for args in [
        &["definitely-not-a-task", "--", "--json"][..],
        &["definitely-not-a-task", "--", "--not-json"][..],
        &["--not-a-global", "--", "--json"][..],
    ] {
        let output = run_from(&root, args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let parsed = serde_json::from_slice::<Value>(&output.stdout);
        assert!(
            !parsed.is_ok_and(|json| json["schema"] == "effigy.command.v1"),
            "{args:?}: {output:?}"
        );
    }
}

#[test]
fn cli_doctor_checks_manifest_keys_and_builtin_task_references() {
    let script = r#"
[tasks.health]
run = "printf healthy"

[tasks.qa]
run = [{ task = "docs check" }]

[tasks.script]
rhai = "scripts/ok.rhai"
run_in = "host""#;
    let defer = r#"
[isolation]
paths = ["vendor"]

[defer]
run = "printf deferred {request} {args}"

[tasks.release]
run = [{ task = "defer release" }]

[tasks.broken]
run = [{ task = "missing-task" }]"#;
    for (name, manifest) in [("docs-rhai", script), ("defer-isolation", defer)] {
        let root = temp_workspace(&format!("doctor-{name}"));
        fs::write(root.join("effigy.toml"), manifest).expect("write manifest");
        if name == "docs-rhai" {
            fs::create_dir(root.join("scripts")).unwrap();
            fs::write(root.join("scripts/ok.rhai"), "print(\"ok\");\n").unwrap();
        }
        let payload = parse_stdout_json(&run_json_cli_command(&root, &["doctor"]));
        let report = match (name, payload["ok"].as_bool()) {
            ("defer-isolation", Some(false)) => &payload["error"]["details"],
            _ => &payload["result"],
        };
        assert_eq!(report["schema"], "effigy.doctor.v1", "{name}: {payload}");
        let findings = report["findings"].as_array().unwrap();
        let evidence = |check| {
            findings
                .iter()
                .filter(move |finding| finding["check_id"] == check)
                .filter_map(|finding| finding["evidence"].as_str())
        };
        if name == "docs-rhai" {
            assert!(
                !evidence("manifest.schema").any(|text| text.contains("tasks.script.rhai")
                    || text.contains("tasks.script.run_in")),
                "{findings:?}"
            );
            assert!(
                !evidence("tasks.references.resolve").any(|text| text.contains("`docs")),
                "{findings:?}"
            );
        } else {
            assert!(
                !findings
                    .iter()
                    .any(|finding| finding["check_id"] == "manifest.schema"),
                "{findings:?}"
            );
            assert!(
                !evidence("tasks.references.resolve").any(|text| text.contains("`defer release`")),
                "{findings:?}"
            );
            assert!(
                evidence("tasks.references.resolve").any(|text| text.contains("`missing-task`")),
                "{findings:?}"
            );
        }
    }
}
