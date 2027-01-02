use effigy_test_support::process::FixtureCommandExt;
use serde::Deserialize;
use std::fs;
use std::process::Command;

use super::support::{
    parse_stdout_json, run_json_cli_command, temp_workspace, write_release_cargo_fixture,
    write_release_changelog, write_release_manifest,
};

#[derive(Deserialize)]
struct ReleasedSurfaceBaseline {
    release_status_schema: String,
    release_plan_schema: String,
    smoke_success_text: String,
    release_source_cases: Vec<ReleaseSourceCase>,
}

#[derive(Deserialize)]
struct ReleaseSourceCase {
    name: String,
    current_version: String,
    next_version: String,
    tag: String,
}

fn load_baseline() -> ReleasedSurfaceBaseline {
    let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/released_surface/v0.2.13/baseline.json");
    let fixture = fs::read_to_string(&fixture_path).expect("read released surface fixture");
    serde_json::from_str(&fixture).expect("parse released surface fixture")
}

fn write_release_source_fixture(root: &std::path::Path, name: &str) {
    match name {
        "cargo" => {
            write_release_cargo_fixture(
                root,
                "0.2.13",
                "Fixed",
                "Regression guard for the released surface",
            );
            write_release_manifest(
                root,
                "[release]\nchangelog = \"CHANGELOG.md\"\ntag-format = \"v{version}\"\n",
            );
        }
        "node" => {
            fs::write(
                root.join("package.json"),
                "{\n  \"name\": \"fixture-node\",\n  \"version\": \"0.2.13\"\n}\n",
            )
            .expect("write package");
            write_release_changelog(
                root,
                "Fixed",
                "Regression guard for node release support",
                "0.2.13",
            );
            write_release_manifest(
                root,
                "[release]\nchangelog = \"CHANGELOG.md\"\ntag-format = \"node-v{version}\"\n",
            );
        }
        "python" => {
            fs::remove_file(root.join("package.json")).ok();
            fs::write(
                root.join("pyproject.toml"),
                "[project]\nname = \"fixture-python\"\nversion = \"0.2.13\"\n",
            )
            .expect("write pyproject");
            write_release_changelog(
                root,
                "Fixed",
                "Regression guard for python release support",
                "0.2.13",
            );
            write_release_manifest(
                root,
                "[release]\nchangelog = \"CHANGELOG.md\"\ntag-format = \"py-v{version}\"\n",
            );
        }
        "version-file" => {
            fs::write(root.join("VERSION"), "0.2.13\n").expect("write version");
            write_release_changelog(
                root,
                "Fixed",
                "Regression guard for VERSION release support",
                "0.2.13",
            );
            write_release_manifest(
                root,
                "[release]\nversion-file = \"VERSION\"\nchangelog = \"CHANGELOG.md\"\ntag-format = \"version-{version}\"\n",
            );
        }
        other => panic!("unsupported release source case `{other}`"),
    }
}

#[test]
fn v0_2_13_release_status_supports_known_version_sources() {
    let baseline = load_baseline();

    for case in &baseline.release_source_cases {
        let root = temp_workspace(&format!("released-surface-v0-2-13-{}", case.name));
        write_release_source_fixture(&root, &case.name);

        let status = run_json_cli_command(&root, &["release", "status"]);
        assert!(
            status.status.success(),
            "release status failed for {}: {status:?}",
            case.name
        );
        let status_json = parse_stdout_json(&status);
        assert_eq!(
            status_json["result"]["schema"],
            baseline.release_status_schema
        );
        assert_eq!(
            status_json["result"]["current_version"],
            case.current_version
        );
        assert_eq!(status_json["result"]["next_version"], case.next_version);
        assert_eq!(status_json["result"]["tag"], case.tag);

        // The per-source simulate refusal is covered once by
        // `command_behavior_tests::cli_release_plan_replaces_the_retired_simulate_command`.
        let plan = run_json_cli_command(&root, &["release", "--plan"]);
        assert!(
            plan.status.success(),
            "release --plan failed for {}: {plan:?}",
            case.name
        );
        let plan_json = parse_stdout_json(&plan);
        assert_eq!(plan_json["result"]["schema"], baseline.release_plan_schema);
        assert_eq!(
            plan_json["result"]["identities"][0]["current_version"],
            case.current_version
        );
        assert_eq!(
            plan_json["result"]["identities"][0]["next_version"],
            case.next_version
        );
        assert_eq!(plan_json["result"]["identities"][0]["tag"], case.tag);
    }
}

#[test]
fn v0_2_13_repo_owned_smoke_task_runs_against_the_binary() {
    let baseline = load_baseline();
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let binary = env!("CARGO_BIN_EXE_effigy");
    let home = temp_workspace("released-surface-v0-2-13-smoke-home");
    let output = Command::new(binary)
        .env("HOME", &home)
        .arg("--repo")
        .arg(repo_root)
        // The run lock belongs to the checkout, and a suite running alongside
        // this one may already hold `smoke:release` here. Wait for its owner
        // like any other caller instead of failing on the lock: the released
        // surface this proof carries is the task's output, not which process
        // reached the checkout first.
        .arg("--lock-wait-ms")
        .arg("60000")
        .arg("smoke:release")
        .arg(binary)
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run release smoke task");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert!(
        stdout.contains(&baseline.smoke_success_text),
        "got: {stdout}"
    );
}

// Removed with effigy#1486:
// - core help/tasks/test-plan surfaces are covered by the help, tasks and
//   builtin test suites;
// - `release verify-install` retirement is covered by
//   `effigy_cli::parser_tables::retired::retired_spellings_refuse_with_exact_messages`.
