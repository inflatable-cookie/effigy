//! An explicit `--json` is the machine contract, wherever the invocation runs.
//!
//! `EFFIGY_INTERNAL_SUPPRESS_HEADER` marks a nested Effigy invocation so the
//! parent's header and retired-config notice are not repeated. It hides that
//! human furniture and nothing else: a caller that asked for JSON still gets
//! one `effigy.command.v1` document, including a workload that inherited the
//! marker from a host-process supervisor (effigy#330).

use super::temp_workspace;
use crate::support::private_effigy_home;
use effigy_test_support::process::FixtureCommandExt;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

const MARKER: &str = "EFFIGY_INTERNAL_SUPPRESS_HEADER";
/// The CLI header's top border. It is the one glyph no payload contains, so
/// its absence proves the header was suppressed rather than merely reworded.
const HEADER_GLYPH: &str = "╭";

fn effigy_command(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
    command
        .current_dir(root)
        .arg("--repo")
        .arg(root)
        .args(args)
        .env("NO_COLOR", "1")
        .env(MARKER, "1")
        .env("EFFIGY_TEST_CONTAINERS_HOME", private_effigy_home())
        .stdin(std::process::Stdio::null());
    command
}

fn run(root: &Path, args: &[&str]) -> Output {
    effigy_command(root, args)
        .output_owned()
        .expect("run effigy")
}

fn assert_suppressed_header(output: &Output, label: &str) {
    for (stream, bytes) in [("stdout", &output.stdout), ("stderr", &output.stderr)] {
        let text = String::from_utf8_lossy(bytes);
        assert!(
            !text.contains(HEADER_GLYPH),
            "{label}: header on {stream}: {text}"
        );
    }
}

fn checked_envelope(output: &Output, kind: &str, label: &str) -> Value {
    assert_suppressed_header(output, label);
    let parsed: Value =
        serde_json::from_slice(&output.stdout).expect("stdout is one JSON document");
    assert_eq!(parsed["schema"], "effigy.command.v1", "{label}: {parsed}");
    assert_eq!(parsed["schema_version"], 1, "{label}: {parsed}");
    assert_eq!(parsed["command"]["kind"], kind, "{label}: {parsed}");
    parsed
}

fn workspace_with_task(name: &str) -> std::path::PathBuf {
    let root = temp_workspace(name);
    fs::write(
        root.join("effigy.toml"),
        "[tasks.dev]\nrun = \"printf dev\"\n",
    )
    .expect("write manifest");
    root
}

fn container_hosts_workspace() -> std::path::PathBuf {
    let root = temp_workspace("cli-json-marker-container-hosts");
    fs::write(
        root.join("compose.yml"),
        "services:\n  app:\n    image: alpine\n",
    )
    .expect("write compose file");
    fs::write(
        root.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n\n\
[containers.web]\ndriver = \"colima\"\nprofile = \"effigy\"\ncompose_file = \"compose.yml\"\nworking_dir = \"/workspace\"\nprimary_service = \"app\"\n\n\
[containers.web.dns]\nroutes = [{ domain = \"app.test\", port = 80, service = \"app\" }]\n\n\
[[containers.web.host_processes]]\nname = \"worker\"\nrun = \"true\"\n",
    )
    .expect("write manifest");
    crate::compose_migration::migrate_declared(&root);

    root
}

#[test]
fn the_internal_header_marker_never_strips_json_envelopes() {
    for (label, args, kind, schema) in [
        (
            "tasks-local",
            &["tasks", "--json"][..],
            "tasks",
            Some("effigy.tasks.v1"),
        ),
        (
            "tasks-global",
            &["--json", "tasks"][..],
            "tasks",
            Some("effigy.tasks.v1"),
        ),
        (
            "doctor",
            &["doctor", "--json"][..],
            "doctor",
            Some("effigy.doctor.v1"),
        ),
        (
            "hosts",
            &["container", "web", "hosts", "--json"][..],
            "container",
            Some("effigy.container.hosts.v1"),
        ),
        (
            "missing-run",
            &["--json", "run", "status", "missing-run"][..],
            "runs",
            None,
        ),
    ] {
        let root = if kind == "container" {
            container_hosts_workspace()
        } else {
            workspace_with_task(&format!("cli-json-marker-{label}"))
        };
        let output = run(&root, args);
        let parsed = checked_envelope(&output, kind, label);
        if let Some(schema) = schema {
            assert!(output.status.success(), "{label}: {output:?}");
            assert_eq!(parsed["ok"], true, "{label}");
            assert_eq!(parsed["result"]["schema"], schema, "{label}");
        } else {
            assert!(!output.status.success(), "{label}: {output:?}");
            assert_eq!(parsed["ok"], false, "{label}: {parsed}");
            assert!(!parsed["error"]["message"].is_null(), "{label}: {parsed}");
        }
    }
}

/// A workload inherits whatever environment its supervisor was started with.
/// That is how a host process ran `effigy … --json` and saw a bare payload
/// (effigy#330, Acowtancy #756): the marker must not change the schema.
#[test]
fn a_workload_that_inherits_the_marker_still_gets_the_envelope() {
    let root = workspace_with_task("cli-json-marker-workload");

    let output = Command::new("/bin/sh")
        .arg("-c")
        .arg("exec \"$0\" tasks --json")
        .arg(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(&root)
        .env("NO_COLOR", "1")
        .env(MARKER, "1")
        .output_owned()
        .expect("run the workload");

    assert!(output.status.success(), "{output:?}");
    let parsed = checked_envelope(&output, "tasks", "workload tasks --json");
    assert_eq!(parsed["result"]["schema"], "effigy.tasks.v1");
}

/// The marker's documented job survives: a nested invocation that did not ask
/// for JSON stays quiet and prints no envelope.
#[test]
fn a_nested_text_invocation_stays_quiet_and_unenveloped() {
    let root = workspace_with_task("cli-json-marker-text");

    let output = run(&root, &["tasks"]);

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("\"schema\": \"effigy.command.v1\""),
        "a text invocation gets no JSON envelope: {stdout}"
    );
    assert_suppressed_header(&output, "tasks");
}
