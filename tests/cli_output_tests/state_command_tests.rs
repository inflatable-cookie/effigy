use effigy_test_support::process::FixtureCommandExt;
use std::fs;
use std::process::Command;

use super::support::{parse_stdout_json, temp_workspace};

#[test]
fn cli_state_artifact_inspect_and_stage_report_the_moved_payloads() {
    let root = temp_workspace("state-artifact-inspect");
    fs::write(root.join("seed.sql"), "select 1;\n").expect("write seed");

    let inspect = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(&root)
        .arg("--repo")
        .arg(&root)
        .arg("--json")
        .args(["state", "artifact", "inspect", "seed.sql"])
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run effigy");
    assert!(
        inspect.status.success(),
        "state artifact inspect failed: {}",
        String::from_utf8_lossy(&inspect.stderr)
    );
    let inspect_payload = parse_stdout_json(&inspect);
    assert_eq!(inspect_payload["command"]["kind"], "state");
    assert_eq!(
        inspect_payload["result"]["schema"],
        "effigy.artifact.inspect.v1"
    );
    assert_eq!(inspect_payload["result"]["source_type"], "local");
    assert_eq!(inspect_payload["result"]["exists"], true);

    let stage = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(&root)
        .arg("--repo")
        .arg(&root)
        .arg("--json")
        .args(["state", "artifact", "stage", "seed.sql"])
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run effigy");
    assert!(
        stage.status.success(),
        "state artifact stage failed: {}",
        String::from_utf8_lossy(&stage.stderr)
    );
    let stage_payload = parse_stdout_json(&stage);
    assert_eq!(
        stage_payload["result"]["schema"],
        "effigy.artifact.stage.v1"
    );
    let metadata_path = stage_payload["result"]["metadata_path"]
        .as_str()
        .expect("metadata path");
    assert!(root.join(metadata_path).exists(), "missing {metadata_path}");
}
