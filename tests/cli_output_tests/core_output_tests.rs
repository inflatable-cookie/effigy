use serde_json::Value;
use std::fs;
use std::process::Command;

use super::support::{parse_stdout_json, run_json_cli_command, temp_workspace};
use effigy_test_support::process::FixtureCommandExt;

#[test]
fn cli_parse_error_includes_usage_in_stderr() {
    for (forced, no_color) in [(false, true), (true, false), (true, true)] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
        command
            .args(["tasks", "--repo"])
            .env_remove("NO_COLOR")
            .env_remove("EFFIGY_COLOR");
        if forced {
            command.env("EFFIGY_COLOR", "always");
        }
        if no_color {
            command.env("NO_COLOR", "1");
        }
        let output = command.output_owned().expect("run effigy");
        assert!(!output.status.success());
        let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
        assert!(stderr.contains("Invalid command arguments"), "{stderr}");
        assert_eq!(stderr.contains('\u{1b}'), !no_color, "{stderr:?}");
        if forced {
            assert!(
                stderr.starts_with('\n') && stderr.ends_with("\n\n"),
                "{stderr:?}"
            );
        } else {
            for marker in [
                "EFFIGY",
                "╭",
                "hint: Run `effigy tasks --help` for every form",
                "Usage",
                "effigy tasks [--all] [--repo <PATH>]",
            ] {
                assert!(stderr.contains(marker), "missing {marker}: {stderr}");
            }
            assert!(!stderr.contains("Work Commands"), "{stderr}");
            let usage_lines = stderr
                .lines()
                .filter(|line| line.starts_with("effigy "))
                .count();
            assert!(
                (1..=2).contains(&usage_lines),
                "{usage_lines} usage lines: {stderr}"
            );
        }
    }
}

#[test]
fn cli_parse_error_and_runner_refusals_use_json_envelopes() {
    let root = temp_workspace("cli-json-runner-error");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.build]\nrun = 'printf build'\n",
    )
    .unwrap();
    let parse = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["--json", "tasks", "--repo"])
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run effigy");
    let runner = run_json_cli_command(&root, &["missing-task"]);

    for (output, kind, name, message) in [
        (parse, "cli", "parse", "--repo requires a value"),
        (runner, "task", "missing-task", "missing-task"),
    ] {
        assert!(!output.status.success(), "{name}: {output:?}");
        let parsed = parse_stdout_json(&output);
        assert_eq!(parsed["schema"], "effigy.command.v1");
        assert_eq!(parsed["schema_version"], 1);
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["command"]["kind"], kind);
        assert_eq!(parsed["command"]["name"], name);
        assert_eq!(parsed["error"]["kind"], "refused");
        assert!(
            parsed["error"]["message"]
                .as_str()
                .unwrap()
                .contains(message),
            "{parsed}"
        );
        if kind == "cli" {
            assert_eq!(parsed["error"]["type"], "CliParseError");
            let details = &parsed["error"]["details"];
            assert_eq!(details["hint"], "Run `effigy tasks --help` for every form");
            assert!(details["usage"]
                .as_array()
                .is_some_and(|lines| !lines.is_empty()));
            assert_eq!(details["did_you_mean"], Value::Null);
        }
    }
}

#[test]
fn capped_plain_host_task_writes_footer_after_foreground_settlement() {
    let root = temp_workspace("output-cap-foreground-settled");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.probe]\nrun = \"printf 'workload\\\\n'\"\n",
    )
    .expect("write manifest");

    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--repo")
        .arg(&root)
        .arg("probe")
        .env("NO_COLOR", "1")
        // The checkout path in the header can consume the cap by itself.
        .env("EFFIGY_INTERNAL_SUPPRESS_HEADER", "1")
        .env("EFFIGY_OUTPUT_CAP_BYTES", "1024")
        .output_owned()
        .expect("run capped task");

    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"workload\n");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("output complete"),
        "{output:?}"
    );
}

#[cfg(unix)]
#[test]
fn capped_plain_host_task_omits_footer_when_a_descendant_escapes_custody() {
    let root = temp_workspace("output-cap-foreground-descendant");
    let leaker = root.join("leaker.py");
    let pid_file = root.join("child.pid");
    fs::write(
        &leaker,
        format!(
            "import subprocess\n\nchild = subprocess.Popen(\n    [\"/usr/bin/python3\", \"-c\", \"import time; time.sleep(3)\"],\n    start_new_session=True,\n    close_fds=False,\n    stdout=subprocess.DEVNULL,\n    stderr=subprocess.DEVNULL,\n)\nopen(\"{}\", \"w\").write(str(child.pid))\nprint(\"workload\")\n",
            pid_file.display()
        ),
    )
    .expect("write descendant fixture");
    fs::write(
        root.join("effigy.toml"),
        format!(
            "[tasks.probe]\nrun = \"/usr/bin/python3 {}\"\n",
            leaker.display()
        ),
    )
    .expect("write manifest");

    let mut child = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--repo")
        .arg(&root)
        .arg("probe")
        .env("NO_COLOR", "1")
        .env("EFFIGY_INTERNAL_SUPPRESS_HEADER", "1")
        .env("EFFIGY_OUTPUT_CAP_BYTES", "1024")
        .spawn_owned()
        .expect("spawn capped task");
    let status = child
        .wait_for_leader()
        .expect("wait for capped task leader");

    // The fixture's descendant is deliberately outside the owned process
    // group. Stop only its recorded PID, even if the CLI assertion fails.
    let pid = fs::read_to_string(pid_file)
        .ok()
        .and_then(|pid| pid.trim().parse::<u32>().ok());
    if let Some(pid) = pid {
        let stopped = Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .expect("stop fixture descendant by recorded pid");
        if !stopped.success() {
            let still_alive = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .expect("check fixture descendant by recorded pid after kill");
            assert!(
                !still_alive.success(),
                "fixture descendant {pid} survived SIGKILL: {stopped}"
            );
        }
    }
    let output = child
        .wait_with_output()
        .expect("wait for capped task helpers");
    assert!(
        status.success(),
        "task failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(pid.is_some(), "fixture did not record its descendant pid");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("output_truncated"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("output complete"));
}
