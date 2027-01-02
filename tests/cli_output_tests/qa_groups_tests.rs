//! End-to-end proofs for bounded QA groups (contract 051).
//!
//! These tests exercise the compiled binary so grammar validation, group
//! routing restricted to the group surface, scope comparison, run records,
//! logs/status honesty, and scheduler execution metadata are proven through
//! the real command surface.

use effigy_test_support::process::FixtureCommandExt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use effigy_secrets::{
    local_dev_unlock_key_path, LocalDevUnlockKey, SecretValue, VaultPlaintextPayload,
    VaultSecretRecord,
};
use serde_json::Value;

use super::support::{temp_execution_workspace, temp_workspace};

fn fixture_command(root: &Path, args: &[&str]) -> Command {
    let home = root.join(".fixture-home");
    fs::create_dir_all(&home).expect("private QA-group home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
    command
        .args(["--repo"])
        .arg(root)
        .args(args)
        .env("HOME", &home)
        .env("NO_COLOR", "1");
    for key in [
        "EFFIGY_CUSTODY_NONCE",
        "EFFIGY_PROBE_NONCE",
        "EFFIGY_ADMITTED",
        "EFFIGY_ADMISSION_HOOK",
        "EFFIGY_MANAGED_RUN_TOKEN",
    ] {
        command.env_remove(key);
    }
    command
}

fn run_effigy(root: &Path, args: &[&str]) -> Output {
    fixture_command(root, args)
        .output_owned()
        .expect("run effigy")
}

fn run_effigy_json(root: &Path, args: &[&str]) -> Value {
    run_effigy_json_with_env(root, args, &[])
}

fn run_effigy_json_with_env(root: &Path, args: &[&str], envs: &[(&str, &Path)]) -> Value {
    let args = [&["--json"][..], args].concat();
    let output = fixture_command(root, &args)
        .envs(envs.iter().copied())
        .output_owned()
        .expect("run effigy json");
    assert_json_stdout(&output, true, &format!("{args:?}"))
}

fn assert_json_stdout(output: &Output, expected_success: bool, command: &str) -> Value {
    assert_eq!(
        output.status.success(),
        expected_success,
        "{command} exit: {:?} | stdout: {} | stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!("{command} stdout must be exactly one JSON document: {error}; stdout={stdout:?}")
    })
}

fn private_qa_json_workspace(name: &str) -> PathBuf {
    let root = temp_execution_workspace(name);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
            .expect("make private fixture root");
    }
    root
}

fn write_manifest(root: &Path, body: &str) {
    fs::write(root.join("effigy.toml"), body).expect("write manifest");
}

struct Member<'a> {
    id: &'a str,
    kind: &'a str,
    task: &'a str,
    surface: &'a str,
    args: &'a [&'a str],
    covers: &'a [&'a str],
    limit: &'a str,
}

fn member<'a>(id: &'a str, kind: &'a str, task: &'a str) -> Member<'a> {
    Member {
        id,
        kind,
        task,
        surface: "published",
        args: &[],
        covers: &[],
        limit: "nothing",
    }
}

fn group(name: &str, members: &[Member<'_>]) -> String {
    group_with_settings(name, members, "")
}

fn group_with_settings(name: &str, members: &[Member<'_>], settings: &str) -> String {
    group_definition(
        &format!("qa.groups.{name}"),
        "maintained",
        name,
        "advisory",
        "none",
        members,
        settings,
    )
}

fn group_definition(
    section: &str,
    lifecycle: &str,
    purpose: &str,
    scope: &str,
    limit: &str,
    members: &[Member<'_>],
    settings: &str,
) -> String {
    let members = members.iter().map(|m| format!(
        "{{ id = {:?}, kind = {:?}, surface = {:?}, task = {:?}, args = {:?}, targets = [\"workspace:root\"], covers = {:?}, limits = [{:?}] }}",
        m.id, m.kind, m.surface, m.task, m.args, m.covers, m.limit,
    )).collect::<Vec<_>>().join(",\n");
    format!(
        r#"
[{section}]
lifecycle = "{lifecycle}"
purpose = "{purpose}"
scope_policy = "{scope}"
proof_limits = ["{limit}"]
members = [
{members}
]
{settings}
"#
    )
}

const ROOT_CATALOG: &str = "[catalog]\nalias = \"root\"\n";
const OK_TASK: &str = "[tasks.ok]\nrun = \"echo member-ok\"\n";

fn group_manifest() -> String {
    let cli = group_definition(
        "qa.groups.cli",
        "maintained",
        "CLI checks",
        "advisory",
        "Only the CLI crate",
        &[
            Member {
                covers: &["cargo-package:cli", "path:crates/cli/**"],
                ..member("one", "test", "ok")
            },
            Member {
                args: &["compiled"],
                covers: &["path:docs/**"],
                ..member("two", "compile", "echo-args")
            },
        ],
        "expected_wall_ms = 120000\nexpectation_basis = \"warm runs on the contributor host\"",
    );
    let needy = group_definition(
        "qa.groups.needy",
        "maintained",
        "Requires explicit scope",
        "required",
        "none",
        &[Member {
            covers: &["cargo-package:cli"],
            ..member("only", "proof", "ok")
        }],
        r#"coverage_gaps = [{ input = "input:generator-closure", reason = "Generator transitive compile closure is not enumerated" }]"#,
    );
    let failing = group(
        "failing",
        &[
            member("first", "test", "fail"),
            member("second", "test", "ok"),
        ],
    );
    let duplicate = group("cli-dup-name", &[member("m", "docs", "ok")]);
    let tasks = r#"
[tasks.echo-args]
run = "echo args={args}"
[tasks.fail]
run = "echo boom >&2; exit 7"
"#;
    [
        ROOT_CATALOG,
        &cli,
        &needy,
        &failing,
        &duplicate,
        OK_TASK,
        tasks,
    ]
    .concat()
}

type Refusal<'a> = (&'a [&'a str], &'a [&'a str]);

fn assert_group_refusals(root: &Path, cases: &[Refusal<'_>]) {
    for &(args, expected) in cases {
        let output = run_effigy(root, args);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}: {stdout}{stderr}");
        for marker in expected {
            assert!(
                stdout.contains(marker) || stderr.contains(marker),
                "{args:?}: missing {marker}: {stdout}{stderr}"
            );
        }
    }
}

fn temp_group_file(root: &Path, name: &str, member_task: &str, surface: &str) -> PathBuf {
    let (created, expires, scope, covers) = if name == "stale" {
        ("2026-09-01", "2026-09-02", "advisory", &[][..])
    } else {
        (
            "2026-10-02",
            "2026-10-09",
            "required",
            &["workspace:root"][..],
        )
    };
    let directory = root.join("config/qa-groups");
    fs::create_dir_all(&directory).expect("mkdir qa-groups");
    let file = directory.join(format!("{created}-{name}.toml"));
    let settings = format!(
        "name = {name:?}\ncatalog = \"root\"\ncreated = {created:?}\nexpires = {expires:?}"
    );
    fs::write(
        &file,
        group_definition(
            "qa_group",
            "temporary",
            "One-off check",
            scope,
            "One-off only",
            &[Member {
                surface,
                covers,
                ..member("t1", "proof", member_task)
            }],
            &settings,
        ),
    )
    .expect("write temp group");
    file
}

#[test]
fn qa_groups_list_reports_maintained_groups_and_temporary_file_only() {
    let root = temp_workspace("qa-groups-list");
    write_manifest(&root, &group_manifest());

    let output = run_effigy(&root, &["tasks", "qa-groups", "list"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("root/cli"), "{text}");
    assert!(text.contains("no directory scan"), "{text}");

    let payload = run_effigy_json(&root, &["tasks", "qa-groups", "list"]);
    let body = &payload["result"];
    assert_eq!(body["schema"], "effigy.qa-groups.v1");
    assert_eq!(body["count"], 4);
    assert!(body["qa_groups"][0]["selector"]
        .as_str()
        .unwrap()
        .starts_with("root/"));
    // Maintained groups carry definition provenance too: a digest over the
    // canonical rendering of the validated definition.
    for row in body["qa_groups"].as_array().unwrap() {
        let digest = row["definition_sha256"].as_str().unwrap_or_default();
        assert!(
            digest.starts_with("sha256:") && digest.len() > "sha256:".len(),
            "row {} lacks a definition digest",
            row["selector"]
        );
    }

    // --file adds exactly one temporary definition, not a directory scan.
    let file = temp_group_file(&root, "binding-check", "ok", "published");
    let relative = file
        .strip_prefix(&root)
        .unwrap()
        .to_string_lossy()
        .to_string();
    let payload = run_effigy_json(
        &root,
        &["tasks", "qa-groups", "list", "--file", relative.as_str()],
    );
    let body = &payload["result"];
    assert_eq!(body["count"], 5);
    assert!(!body["file"]["definition_sha256"]
        .as_str()
        .unwrap()
        .is_empty());
    assert!(body["file"]["tracking"].is_null() || body["file"]["tracking"] == "unknown");
}

#[test]
fn qa_group_json_forms_emit_one_banner_free_document() {
    let root = private_qa_json_workspace("qa-groups-json-clean");
    let light = group("light", &[member("member", "test", "ok")]);
    let failing = group("failing", &[member("member", "test", "fail")]);
    let fail_task = "[tasks.fail]\nrun = 'echo member-failed >&2; exit 7'\n";
    write_manifest(
        &root,
        &[ROOT_CATALOG, &light, &failing, OK_TASK, fail_task].concat(),
    );

    let human_list = run_effigy(&root, &["tasks", "qa-groups", "list"]);
    assert!(human_list.status.success());
    assert!(
        String::from_utf8_lossy(&human_list.stdout).contains("EFFIGY"),
        "human mode retains the CLI banner: {}",
        String::from_utf8_lossy(&human_list.stdout)
    );

    for global in [true, false] {
        let json = |args: &[&str], schema: &str| {
            let args = if global {
                [&["--json"][..], args].concat()
            } else {
                [args, &["--json"][..]].concat()
            };
            let mut payload =
                assert_json_stdout(&run_effigy(&root, &args), true, &format!("{args:?}"));
            if global {
                assert_eq!(payload["schema"], "effigy.command.v1", "{args:?}");
                payload = payload["result"].take();
            }
            assert_eq!(payload["schema"], schema, "{args:?}");
            payload
        };
        json(&["tasks", "qa-groups", "list"], "effigy.qa-groups.v1");
        json(
            &["tasks", "qa-group", "run", "light", "--plan"],
            "effigy.qa-group-plan.v1",
        );
        let run = json(
            &["tasks", "qa-group", "run", "light"],
            "effigy.qa-group-run.v1",
        );
        let run_id = run["run_id"].as_str().unwrap();
        json(
            &["tasks", "qa-group", "status", run_id],
            "effigy.qa-group-status.v1",
        );
        if global {
            let logs = assert_json_stdout(
                &run_effigy(&root, &["--json", "tasks", "qa-group", "logs", run_id]),
                true,
                "global JSON logs",
            );
            assert_eq!(logs["schema"], "effigy.command.v1");
            assert!(logs["result"]["text"]
                .as_str()
                .unwrap()
                .contains("member-ok"));
            let refusal = run_effigy(&root, &["tasks", "qa-group", "logs", run_id, "--json"]);
            assert_eq!(refusal.status.code(), Some(2));
            assert!(String::from_utf8_lossy(&refusal.stderr).contains("renders text"));
        }
    }

    let local_failure = assert_json_stdout(
        &run_effigy(&root, &["tasks", "qa-group", "run", "failing", "--json"]),
        false,
        "local JSON failed run",
    );
    assert_eq!(local_failure["schema"], "effigy.qa-group-run.v1");
    assert_eq!(local_failure["outcome"], "failed");

    let failed_status = run_effigy(
        &root,
        &["--json", "tasks", "qa-group", "status", "qa-missing-run"],
    );
    let global_error = assert_json_stdout(&failed_status, false, "global JSON status failure");
    assert_eq!(global_error["schema"], "effigy.command.v1");
    assert_eq!(global_error["ok"], false);
    assert!(global_error["error"]["message"]
        .as_str()
        .unwrap()
        .contains("no qa-group run named"));

    let local_status_failure = run_effigy(
        &root,
        &["tasks", "qa-group", "status", "qa-missing-run", "--json"],
    );
    assert!(!local_status_failure.status.success());
    assert!(local_status_failure.stdout.is_empty());

    assert!(
        String::from_utf8_lossy(&local_status_failure.stderr).contains("no qa-group run named"),
        "meaningful error detail stays on stderr: {}",
        String::from_utf8_lossy(&local_status_failure.stderr)
    );
    assert!(!String::from_utf8_lossy(&local_status_failure.stderr).contains("EFFIGY"));
}

#[test]
fn qa_group_selector_never_falls_through_to_same_named_task() {
    let root = temp_execution_workspace("qa-groups-no-fallback");
    let definition = group("smoke", &[member("m", "test", "ok")]);
    let tasks = "[tasks.smoke]\nrun = 'echo task-smoke'\n[tasks.absent-group]\nrun = 'echo should-not-run'\n";
    write_manifest(&root, &[&definition, OK_TASK, tasks].concat());

    // The task surface still resolves its own selector.
    let output = run_effigy(&root, &["smoke", "--plan"]);
    assert!(output.status.success(), "task selector still resolves");

    assert_group_refusals(
        &root,
        &[(
            &["tasks", "qa-group", "run", "absent-group"],
            &["no effective catalog declares"],
        )],
    );

    // The group surface selects only the group (one member, its own list)
    // even though a task shares related names.
    let payload = run_effigy_json(&root, &["tasks", "qa-group", "run", "smoke"]);
    let body = &payload["result"];
    assert_eq!(body["group"]["name"], "smoke");
    assert_eq!(body["members"].as_array().unwrap().len(), 1);
    assert_eq!(body["outcome"], "passed");
}

#[test]
fn qa_group_run_passes_all_members_and_records_the_ledger() {
    let root = temp_execution_workspace("qa-groups-run-pass");
    write_manifest(&root, &group_manifest());

    let payload = run_effigy_json(&root, &["tasks", "qa-group", "run", "cli"]);
    let body = &payload["result"];
    assert_eq!(body["schema"], "effigy.qa-group-run.v1");
    assert_eq!(body["state"], "completed");
    assert_eq!(body["outcome"], "passed");
    assert_eq!(body["scope_assessment"], "not_requested");
    assert_eq!(body["budget_state"], "within_budget");
    assert_eq!(body["members"].as_array().unwrap().len(), 2);
    for member in body["members"].as_array().unwrap() {
        assert_eq!(member["state"], "passed");
        assert_eq!(member["exit_code"], 0);
        assert!(member["log_ref"].as_str().is_some());
    }
    let run_id = body["run_id"].as_str().unwrap().to_owned();
    for task in ["ok", "echo-args"] {
        let member = run_effigy_json(&root, &["tasks", "status", task]);
        assert_eq!(member["result"]["schema"], "effigy.tasks-status.v3");
        assert!(
            !member["result"]["latest"].is_null(),
            "group member lost durable history: {member}"
        );
    }

    // Timing: execution measured, admission null for a non-heavy group.
    assert!(body["timing"]["execution_wall_ms"].as_u64().is_some());
    assert!(body["timing"]["admission_wait_ms"].is_null());
    assert_eq!(body["timing"]["expected_wall_ms"], 120000);

    // Status reads the finalized record; JSON carries the status schema.
    let status = run_effigy_json(&root, &["tasks", "qa-group", "status", run_id.as_str()]);
    let status_body = &status["result"];
    assert_eq!(status_body["schema"], "effigy.qa-group-status.v1");
    assert_eq!(status_body["run"]["outcome"], "passed");
    assert_eq!(status_body["live"], false);

    // Logs show per-member boundaries with the pipeline-redacted captures.
    let logs = run_effigy(&root, &["tasks", "qa-group", "logs", run_id.as_str()]);
    assert!(logs.status.success());
    let text = String::from_utf8_lossy(&logs.stdout);
    assert!(text.contains("=== member one [passed] ==="), "{text}");
    assert!(text.contains("member-ok"), "{text}");
    assert!(text.contains("args=compiled"), "{text}");
}

#[test]
fn qa_group_scope_comparison_blocks_on_gaps_and_unmatched_tokens() {
    let root = temp_execution_workspace("qa-groups-scope");
    write_manifest(&root, &group_manifest());

    assert_group_refusals(
        &root,
        &[
            (&["tasks", "qa-group", "run", "needy"], &[]),
            (
                &[
                    "tasks",
                    "qa-group",
                    "run",
                    "needy",
                    "--scope",
                    "input:generator-closure",
                ],
                &["known-gap", "Generator transitive compile closure"],
            ),
            (
                &[
                    "tasks",
                    "qa-group",
                    "run",
                    "needy",
                    "--scope",
                    "bun-package:demo",
                ],
                &["bun-package:demo"],
            ),
        ],
    );
    let runs_before = fs::read_dir(root.join(".effigy/reports/qa-groups"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(runs_before, 0, "needs_planner creates no run record");

    // Declared match runs every member and records the disclaimer. Scope
    // matching never filters: the group still runs its single member.
    let payload = run_effigy_json(
        &root,
        &[
            "tasks",
            "qa-group",
            "run",
            "needy",
            "--scope",
            "cargo-package:cli",
        ],
    );
    let body = &payload["result"];
    assert_eq!(body["scope_assessment"], "declared_match");
    assert_eq!(body["members"].as_array().unwrap().len(), 1);
    assert_eq!(body["members"][0]["state"], "passed");
}

#[test]
fn qa_group_failure_marks_later_members_not_started_and_fails() {
    let root = temp_execution_workspace("qa-groups-run-fail");
    write_manifest(&root, &group_manifest());

    let output = run_effigy(&root, &["tasks", "qa-group", "run", "failing"]);
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("first [failed]"), "{text}");
    assert!(text.contains("second [not_started]"), "{text}");

    // The failed run keeps its final record with honest evidence.
    let run_dir = only_group_run(&root);
    let record = read_run_record(&run_dir);
    assert_eq!(record["outcome"], "failed");
    assert_eq!(record["members"][1]["state"], "not_started");
    assert!(record["members"][1]["not_started_reason"]
        .as_str()
        .unwrap()
        .contains("later members did not start"));

    // The failing member's log captured stderr.
    let log = fs::read_to_string(run_dir.join("members").join(format!(
        "{}.log",
        record["members"][0]["id"].as_str().unwrap()
    )))
    .expect("failure log");
    assert!(log.contains("boom"), "{log}");
}

#[test]
fn temporary_groups_require_explicit_files_and_stay_inside_the_repository() {
    let root = temp_execution_workspace("qa-groups-temp");
    write_manifest(&root, &group_manifest());
    let file = temp_group_file(&root, "binding-check", "ok", "published");
    let relative = file
        .strip_prefix(&root)
        .unwrap()
        .to_string_lossy()
        .to_string();

    assert_group_refusals(
        &root,
        &[
            (
                &[
                    "tasks",
                    "qa-group",
                    "run",
                    "other-name",
                    "--file",
                    &relative,
                ],
                &["must equal the file's declared `name`"],
            ),
            (
                &[
                    "tasks",
                    "qa-group",
                    "run",
                    "binding-check",
                    "--file",
                    "config/qa-groups/../qa-groups/2026-10-02-binding-check.toml",
                ],
                &[],
            ),
        ],
    );
    #[cfg(unix)]
    {
        let fixture = effigy_test_support::Fixture::new("effigy-foreign-group-").unwrap();
        let outside = fixture.path().join("escape.toml");
        fs::copy(&file, &outside).unwrap();
        std::os::unix::fs::symlink(outside, root.join("config/qa-groups/escape.toml")).unwrap();
        assert_group_refusals(
            &root,
            &[(
                &[
                    "tasks",
                    "qa-group",
                    "run",
                    "binding-check",
                    "--file",
                    "config/qa-groups/escape.toml",
                ],
                &["outside the selected repository"],
            )],
        );
    }

    // The explicit file runs with required scope satisfied.
    let payload = run_effigy_json(
        &root,
        &[
            "tasks",
            "qa-group",
            "run",
            "binding-check",
            "--file",
            relative.as_str(),
            "--scope",
            "workspace:root",
        ],
    );
    let body = &payload["result"];
    assert_eq!(body["group"]["surface"], "temporary");
    assert_eq!(body["group"]["lifecycle"], "temporary");
    assert!(body["group"]["definition_sha256"].as_str().is_some());
    assert_eq!(body["outcome"], "passed");
    // A temporary file without git tracking carries the untracked notice in
    // inventory (tracking is unknown outside a git repository here).
}

#[test]
fn heavy_internal_task_metadata_is_reported_for_selection() {
    let root = temp_workspace("qa-groups-internal-heavy");
    write_manifest(
        &root,
        r#"
[tasks.heavy-probe]
visibility = "internal"
admission = "heavy"
run = "echo heavy-ok"

[tasks.light-probe]
visibility = "internal"
run = "echo light-ok"
"#,
    );

    let payload = run_effigy_json(&root, &["tasks", "--json"]);
    let rows = payload["result"]["catalog_tasks"].as_array().unwrap();
    for name in ["heavy-probe", "light-probe"] {
        let row = rows.iter().find(|row| row["task"] == name).unwrap();
        assert_eq!(row["visibility"], "internal");
    }
    let heavy = rows
        .iter()
        .find(|row| row["task"] == "heavy-probe")
        .unwrap();
    assert_eq!(heavy["admission"], "heavy");
}

#[test]
fn heavy_group_plan_reports_classification_and_capabilities() {
    let root = temp_workspace("qa-groups-heavy");
    let definition = group(
        "heavy-group",
        &[
            member("heavy-one", "proof", "heavy-task"),
            member("plain", "test", "ok"),
        ],
    );
    let tasks =
        "[tasks.heavy-task]\nadmission = 'heavy'\nrun = [{ task = 'ok' }, { task = 'ok' }]\n";
    write_manifest(&root, &[&definition, OK_TASK, tasks].concat());

    // The plan reports the admission shape without acquiring anything.
    let payload = run_effigy_json(
        &root,
        &["tasks", "qa-group", "run", "heavy-group", "--plan"],
    );
    let body = &payload["result"];
    assert_eq!(body["admission"]["required"], true);
    assert_eq!(
        body["admission"]["member_ids"],
        serde_json::json!(["heavy-one"])
    );
}

#[test]
fn member_exit_codes_are_recorded_honestly_including_cancellation() {
    for (group_name, id, outcome, code) in [
        ("fails", "boom", "failed", 7),
        ("interrupted", "cancel", "cancelled", 130),
    ] {
        let root = temp_execution_workspace("qa-groups-exit-codes");
        let definition = group(
            group_name,
            &[member(id, "test", "exit"), member("after", "test", "ok")],
        );
        write_manifest(
            &root,
            &format!("{definition}{OK_TASK}[tasks.exit]\nrun = 'exit {code}'\n"),
        );
        let run_dir =
            run_group_and_capture_with_env(&root, &["tasks", "qa-group", "run", group_name], &[]);
        let record = read_run_record(&run_dir);
        assert_eq!(record["outcome"], outcome, "{group_name}");
        assert_eq!(record["members"][0]["state"], outcome, "{group_name}");
        assert_eq!(record["members"][0]["exit_code"], code, "{group_name}");
        assert_eq!(record["members"][1]["state"], "not_started", "{group_name}");
        let view = read_kernel_run_view(&root, record["run_id"].as_str().unwrap());
        assert_eq!(view["state"], outcome, "{group_name}: {view}");
        if group_name == "fails" {
            assert_eq!(view["exit_code"], 1);
        }
    }
}

/// A builtin test whose suite reports an interrupted-looking status on its own
/// is a failed member in every durable view: the member ledger, the group
/// outcome, the member log and the kernel run closeout all say failed, never
/// cancelled. Only a stop the run records makes a suite a cancellation.
#[test]
fn a_builtin_test_suite_failure_stays_failed_in_every_durable_view() {
    for code in [130, 143] {
        let root = temp_execution_workspace("qa-groups-builtin-test-own-status");
        let definition = group(
            "cancels",
            &[
                member("test", "test", "suitecheck"),
                member("after", "test", "ok"),
            ],
        );
        let tasks = format!(
            r#"[tasks.suitecheck]
run = '"$QA_TEST_BIN" test'
[test.suites.interrupted]
run = "exit {code}"
"#
        );
        write_manifest(&root, &[&definition, OK_TASK, &tasks].concat());

        let run_dir = run_group_and_capture_with_env(
            root.as_path(),
            &["tasks", "qa-group", "run", "cancels"],
            &[("QA_TEST_BIN", env!("CARGO_BIN_EXE_effigy"))],
        );
        let record: Value = read_run_record(&run_dir);
        assert_eq!(record["outcome"], "failed");
        assert_eq!(record["members"][0]["state"], "failed");
        assert_eq!(record["members"][0]["exit_code"], 1);
        assert_eq!(record["members"][1]["state"], "not_started");

        // The member log keeps the running suite's own status, never a
        // cancellation the run never recorded.
        let log = fs::read_to_string(run_dir.join("members/test.log")).expect("member log");
        assert!(
            log.contains(&format!("exit={code}")),
            "the member log keeps the suite's own status: {log}"
        );
        assert!(
            !log.contains("cancelled"),
            "an ordinary suite status is not a cancellation: {log}"
        );

        let run_id = record["run_id"].as_str().expect("group run id").to_owned();
        let view = read_kernel_run_view(root.as_path(), &run_id);
        assert_eq!(
            view["state"], "failed",
            "the run closeout agrees with the failed member: {view}"
        );
    }
}

/// The suite sends a real interrupt to its invoking builtin, which must stop
/// its waiting child and publish the same cancellation through every view.
#[test]
fn a_stopped_builtin_reaches_the_group_ledger_and_run_view() {
    for json in [false, true] {
        let root = temp_execution_workspace("qa-groups-stopped-builtin");
        let flags = if json { "--json" } else { "" };
        let definition = group("stopped", &[member("test", "test", "suitecheck")]);
        let tasks = format!(
            r#"[tasks.suitecheck]
run = 'echo $$ > builtin-pid; exec "$QA_TEST_BIN" {flags} test'
[test.suites.waiting]
run = 'kill -INT "$(cat builtin-pid)"; exec sleep 60'
"#
        );
        write_manifest(&root, &format!("{definition}{tasks}"));
        let run_dir = run_group_and_capture_with_env(
            &root,
            &["tasks", "qa-group", "run", "stopped"],
            &[("QA_TEST_BIN", env!("CARGO_BIN_EXE_effigy"))],
        );
        let record = read_run_record(&run_dir);
        assert_eq!(record["outcome"], "cancelled", "{record}");
        assert_eq!(record["members"][0]["state"], "cancelled");
        assert_eq!(record["members"][0]["exit_code"], 130);
        let log = fs::read_to_string(run_dir.join("members/test.log")).expect("member log");
        assert!(log.contains("cancelled"), "{log}");
        if json {
            assert!(log.contains("\"success\": false"), "{log}");
            assert!(log.contains("\"outcome\": \"cancelled\""), "{log}");
        }
        let view = read_kernel_run_view(&root, record["run_id"].as_str().expect("run id"));
        assert_eq!(view["state"], "cancelled", "{view}");
    }
}

/// Run the group and read its only finalized record.
fn run_group_and_capture_with_env(root: &Path, args: &[&str], envs: &[(&str, &str)]) -> PathBuf {
    let output = fixture_command(root, args)
        .envs(envs.iter().copied())
        .output_owned()
        .expect("run group");
    assert!(
        !output.status.success(),
        "expected a failing group run: {args:?}"
    );
    only_group_run(root)
}

fn only_group_run(root: &Path) -> PathBuf {
    let mut runs = fs::read_dir(root.join(".effigy/reports/qa-groups")).expect("reports dir");
    let run = runs.next().expect("one finalized run").unwrap().path();
    assert!(runs.next().is_none(), "fixture created multiple runs");
    run
}

/// The durable kernel run record for `run_id`, read through the surface an
/// operator uses, so a test proves the persisted view rather than a file
/// layout.
fn read_kernel_run_view(root: &Path, run_id: &str) -> Value {
    let output = run_effigy(root, &["--json", "run", "status", run_id]);
    assert!(
        output.status.success(),
        "effigy run status {run_id}: {:?} | stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope: Value =
        serde_json::from_slice(&output.stdout).expect("run status is one JSON document");
    envelope["result"]["run"].clone()
}

fn read_run_record(run_dir: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(run_dir.join("run.json")).expect("run json"))
        .expect("valid run record")
}

#[test]
fn over_budget_pass_preserves_the_check_outcome() {
    let root = temp_execution_workspace("qa-groups-over-budget");
    let definition = group_with_settings(
        "hopeful",
        &[
            member("sleeper", "setup", "pause"),
            member("after", "test", "ok"),
        ],
        "expected_wall_ms = 1\nexpectation_basis = 'deliberately impossible expectation'",
    );
    let tasks = "[tasks.pause]\nrun = 'sleep 0.4'\n";
    write_manifest(&root, &[&definition, OK_TASK, tasks].concat());

    // A passing group can be over budget: the evidence never changes the
    // outcome and never truncates the member list.
    let output = run_effigy(&root, &["tasks", "qa-group", "run", "hopeful"]);
    assert!(output.status.success(), "{output:?}");
    let record = read_run_record(&only_group_run(&root));
    assert_eq!(record["outcome"], "passed");
    assert_eq!(record["budget_state"], "over_budget");
    assert!(record["timing"]["execution_wall_ms"].as_u64().unwrap() >= 400);
    assert_eq!(record["members"].as_array().unwrap().len(), 2);
    assert_eq!(record["members"][1]["state"], "passed");
}

#[test]
fn member_logs_inherit_pipeline_secret_redaction() {
    let root = temp_execution_workspace("qa-groups-secret-logs");
    let definition = group("leaky", &[member("prints-secret", "proof", "dev")]);
    let vault = r#"
[secrets]
backend = "effigy-vault"
[secrets.vault]
path = ".effigy/secrets/local.vault"
[secrets.keys.api_token]
required = true
targets = ["tasks"]
[tasks.dev]
run = 'printf %s "$API_TOKEN"'
"#;
    write_manifest(&root, &[&definition, vault].concat());
    write_vault_fixture(&root);
    const SECRET: &str = "tok-local-dev-zebra";

    let payload = run_effigy_json(&root, &["tasks", "qa-group", "run", "leaky"]);
    let body = &payload["result"];
    assert_eq!(body["outcome"], "passed");

    // The member printed its secret; the pipeline redacts captures before
    // they reach any payload, and the run-scoped log inherits that.
    let log = fs::read_to_string(root.join(body["members"][0]["log_ref"].as_str().unwrap()))
        .expect("member log");
    assert!(log.contains("[REDACTED]"), "{log}");
    assert!(
        !log.contains(SECRET),
        "plaintext secret leaked into the log: {log}"
    );

    // The ledger itself carries no environment or secret material.
    let record: Value = read_run_record(
        &root
            .join(".effigy/reports/qa-groups")
            .join(body["run_id"].as_str().unwrap()),
    );
    let serialized = record.to_string();
    assert!(!serialized.contains(SECRET));
    assert!(
        !serialized.contains("\"env\""),
        "the ledger must not carry environment material: {serialized}"
    );
}

/// Write a passphrase vault with a local-dev unlock key so a task named
/// `dev` resolves `$API_TOKEN` non-interactively (documented local-dev
/// path; see `secrets_local_dev_cli_tests`).
fn write_vault_fixture(root: &Path) {
    let mut payload = VaultPlaintextPayload::empty();
    payload.records.insert(
        "api_token".to_owned(),
        VaultSecretRecord::new(SecretValue::new("tok-local-dev-zebra")),
    );
    let local_dev_key = LocalDevUnlockKey::generate().expect("generate local-dev key");
    let envelope = payload
        .encrypt_with_passphrase_and_local_dev_key("vault-passphrase", &local_dev_key)
        .expect("encrypt vault");
    let vault_path = root.join(".effigy/secrets/local.vault");
    fs::create_dir_all(vault_path.parent().expect("vault parent")).expect("mkdir vault parent");
    fs::write(
        &vault_path,
        envelope.to_json_pretty().expect("serialize vault"),
    )
    .expect("write vault");
    let key_path = local_dev_unlock_key_path(&vault_path);
    fs::write(&key_path, local_dev_key.expose()).expect("write local-dev key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))
            .expect("secure local-dev key");
    }
}

#[test]
fn qa_group_refuses_unavailable_controls_and_invalid_definitions() {
    let root = temp_execution_workspace("qa-group-refusals");
    let deadline = group_with_settings(
        "deadline",
        &[member("m", "test", "ok")],
        "hard_timeout_ms = 1000",
    );
    let draft = group(
        "bad",
        &[Member {
            surface: "draft",
            ..member("m", "test", "probe")
        }],
    );
    let direct = group("broken", &[member("m", "test", "ghost")]);
    let nested = group("broken-nested", &[member("m", "test", "outer")]);
    let nested_task = "[tasks.outer]\nrun = [{ task = 'ghost-step' }]\n";
    let temporary = temp_group_file(&root, "draft-proof", "probe", "draft");
    let temporary = temporary.to_str().unwrap();

    let cases: &[(&str, Refusal<'_>)] = &[
        (
            &group_manifest(),
            (
                &["tasks", "qa-group", "stop", "qa-some-run"],
                &["contract 052", "Nothing was signalled"],
            ),
        ),
        (
            &[&deadline, OK_TASK].concat(),
            (
                &["tasks", "qa-groups", "list"],
                &["contract 052", "hard_timeout_ms"],
            ),
        ),
        (
            &[ROOT_CATALOG, &draft].concat(),
            (
                &["tasks", "qa-group", "run", "bad"],
                &["was removed in v0.15", "surface = \"published\""],
            ),
        ),
        (
            ROOT_CATALOG,
            (
                &[
                    "tasks",
                    "qa-group",
                    "run",
                    "draft-proof",
                    "--file",
                    temporary,
                ],
                &["was removed in v0.15"],
            ),
        ),
        (
            &direct,
            (
                &["tasks", "qa-group", "run", "broken", "--plan"],
                &["does not resolve", "before any run"],
            ),
        ),
        (
            &[&nested, nested_task].concat(),
            (
                &["tasks", "qa-group", "run", "broken-nested", "--plan"],
                &["admission shape cannot be resolved"],
            ),
        ),
    ];
    for (manifest, case) in cases {
        write_manifest(&root, manifest);
        assert_group_refusals(&root, &[*case]);
    }
}

#[test]
fn expired_temporary_group_warns_but_still_runs() {
    let root = temp_execution_workspace("qa-groups-expired");
    write_manifest(&root, &group_manifest());
    let file = temp_group_file(&root, "stale", "ok", "published");
    let relative = file
        .strip_prefix(&root)
        .unwrap()
        .to_string_lossy()
        .to_string();

    let payload = run_effigy_json(
        &root,
        &["tasks", "qa-groups", "list", "--file", relative.as_str()],
    );
    let rows = payload["result"]["qa_groups"].as_array().unwrap();
    let stale = rows.iter().find(|row| row["name"] == "stale").unwrap();
    assert_eq!(stale["expired"], true);
    assert!(stale["notices"]
        .as_array()
        .unwrap()
        .iter()
        .any(|notice| notice.as_str().unwrap().contains("advisory only")));

    // Expiry is advisory: the explicit run remains available.
    let payload = run_effigy_json(
        &root,
        &[
            "tasks",
            "qa-group",
            "run",
            "stale",
            "--file",
            relative.as_str(),
        ],
    );
    assert_eq!(payload["result"]["outcome"], "passed");
}

#[test]
fn duplicate_group_keys_fail_regardless_of_include_order() {
    let root = temp_workspace("qa-groups-dupes");
    let files = ["fragment-a.toml", "fragment-b.toml"];
    for (file, limit) in files.into_iter().zip(["A", "B"]) {
        let definition = group_definition(
            "qa.groups.shared",
            "maintained",
            "Included group",
            "advisory",
            limit,
            &[member("m", "test", "ok")],
            "",
        );
        fs::write(root.join(file), definition).expect("write group fragment");
    }
    for include in [files, [files[1], files[0]]] {
        write_manifest(&root, &format!("[manifest]\ninclude = {include:?}\n"));
        assert_group_refusals(
            &root,
            &[(&["tasks", "qa-groups", "list"], &["qa.groups.shared"])],
        );
    }
}

#[test]
fn nested_heavy_reference_classifies_the_group_heavy() {
    let root = temp_workspace("qa-groups-nested-heavy");
    let group = group("indirect", &[member("m", "test", "wrapper")]);
    let tasks = r#"[tasks.wrapper]
run = [{ task = "inner" }]

[tasks.inner]
admission = "heavy"
run = "echo inner"
"#;
    write_manifest(&root, &[&group, tasks].concat());
    let payload = run_effigy_json(&root, &["tasks", "qa-group", "run", "indirect", "--plan"]);
    let body = &payload["result"];
    assert_eq!(body["admission"]["required"], true);
    assert_eq!(body["members"][0]["admission"], "heavy");
    assert!(body["members"][0]["heavy_reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reason| reason.as_str().unwrap().contains("nested")));
}
