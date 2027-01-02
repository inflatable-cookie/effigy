use super::super::support::{
    parse_stdout_json, write_manifest_task, FixtureCommandExt, OwnedCliChild,
};
use super::*;
use std::path::Path;
use std::process::Stdio;
use std::time::Instant;

/// A `dev` run that holds its checkout until the test releases it. The holding
/// task waits for a file, not a clock, so a loaded host cannot end it early.
struct HeldDev {
    root: std::path::PathBuf,
    owner: OwnedCliChild,
}

impl HeldDev {
    fn start(root_name: &str) -> Self {
        let root = temp_workspace(root_name);
        write_manifest_task(&root, "dev", "while [ ! -f release ]; do sleep 0.05; done");
        let owner = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .arg("--repo")
            .arg(&root)
            .arg("dev")
            .env("NO_COLOR", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_owned()
            .expect("spawn holding command");
        let held = Self { root, owner };
        // The owner holds the gate once its run reads `running`.
        let deadline = Instant::now() + Duration::from_secs(15);
        while held.status()["result"]["state"] != "running" {
            assert!(Instant::now() < deadline, "owner never held `dev`");
            std::thread::sleep(Duration::from_millis(50));
        }
        held
    }

    fn status(&self) -> Value {
        parse_stdout_json(&run_json_cli_command(
            &self.root,
            &["tasks", "status", "dev"],
        ))
    }

    /// End the run normally and wait for its process group to go.
    fn release(mut self) -> std::path::PathBuf {
        fs::write(self.root.join("release"), b"released").expect("release the owner");
        assert!(self.owner.wait().expect("owner exit").success());
        assert!(self.owner.group_closed(), "the owner left a process behind");
        self.root
    }
}

#[test]
fn cli_json_mode_task_wraps_task_run_payload() {
    let parsed = run_json_task_success("cli-json-task-success", "build", "printf build-ok");
    assert_eq!(parsed["schema"], "effigy.command.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["command"]["kind"], "task");
    assert_eq!(parsed["command"]["name"], "build");
    assert_eq!(parsed["result"]["schema"], "effigy.task.run.v1");
    assert_eq!(parsed["result"]["task"], "build");
    assert_eq!(parsed["result"]["stdout"], "build-ok");
}

#[test]
fn cli_json_mode_lock_conflict_wraps_runner_failure() {
    let held = HeldDev::start("cli-json-lock-conflict");

    let output = run_json_cli_command(&held.root, &["dev"]);
    assert!(!output.status.success());
    let parsed = parse_stdout_json(&output);
    assert_eq!(parsed["schema"], "effigy.command.v1");
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["command"]["kind"], "task");
    assert_eq!(parsed["command"]["name"], "dev");
    assert_eq!(parsed["error"]["kind"], "refused");
    let message = parsed["error"]["message"]
        .as_str()
        .expect("lock conflict error message");
    // The refusal names the holding run and only commands the CLI accepts
    // (`effigy tasks status` does not resolve a managed profile).
    for fragment in [
        "`dev` is already running",
        "`effigy run status ",
        "`effigy run stop ",
        "`effigy runs`",
    ] {
        assert!(message.contains(fragment), "missed {fragment:?}: {message}");
    }
    assert_eq!(held.status()["result"]["state"], "running");

    let root = held.release();
    let released = run_json_cli_command(&root, &["dev"]);
    assert!(released.status.success(), "still conflicted: {released:?}");
    let released = parse_stdout_json(&released);
    assert_eq!(released["schema"], "effigy.command.v1");
    assert_eq!(released["ok"], true);
    assert_eq!(released["command"]["name"], "dev");
}

#[test]
fn cli_lock_wait_timeout_keeps_owner_on_status_and_omits_json_from_text_stdout() {
    let held = HeldDev::start("cli-lock-wait-timeout-status");

    let text = run_cli_command(&held.root, &["--lock-wait-ms", "150", "dev"]);
    assert!(!text.status.success());
    let stdout = String::from_utf8(text.stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(text.stderr).expect("utf8 stderr");
    assert!(
        !stdout.contains("effigy.lock-wait.v2"),
        "text mode dumped lock-wait JSON: {stdout}"
    );
    assert!(stderr.contains("`dev` is already running"), "{stderr}");
    assert!(stderr.contains("waited"), "{stderr}");
    assert!(
        stderr.contains("`effigy run status ") && stderr.contains("`effigy run stop "),
        "{stderr}"
    );
    assert!(!stderr.contains("effigy tasks status"), "{stderr}");
    assert_eq!(text.status.code(), Some(75), "a lock conflict exits 75");

    let json = run_json_cli_command(&held.root, &["--lock-wait-ms", "150", "dev"]);
    assert!(!json.status.success());
    let parsed = parse_stdout_json(&json);
    assert_eq!(parsed["error"]["details"]["schema"], "effigy.lock-wait.v2");
    assert_eq!(parsed["error"]["details"]["wait_timeout_ms"], 150);
    assert!(parsed["error"]["details"]["holder"]["pid"].is_u64());
    assert!(
        parsed["error"]["details"]["status_command"]
            .as_str()
            .is_some_and(|command| command.starts_with("effigy run status ")),
        "status_command must be a command the CLI accepts: {parsed}"
    );

    // The waiters never started a run of their own: the owner's run stays
    // current.
    let status = held.status();
    assert_eq!(status["result"]["state"], "running");
    assert!(
        status["result"]["current"].is_object(),
        "live owner missing: {status}"
    );
    assert_ne!(status["result"]["current"]["pid"], Value::Null);
    held.release();
}

fn write_failing_rhai_fixture(root: &Path, script: &str) {
    fs::create_dir_all(root.join("scripts")).expect("mkdir scripts");
    fs::write(root.join("scripts/fail.rhai"), script).expect("write rhai script");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.fail-rhai]\nrhai = \"scripts/fail.rhai\"\nrun_in = \"host\"\n",
    )
    .expect("write manifest");
}

#[test]
fn cli_json_mode_failing_rhai_task_preserves_script_output_in_error_details() {
    let root = temp_workspace("cli-json-failing-rhai-task");
    write_failing_rhai_fixture(
        &root,
        "log(\"diagnostic line one\");\nlog_warn(\"warn diagnostic\");\nthrow(\"boom: deliberate failure\");\n",
    );

    let output = run_json_cli_command(&root, &["fail-rhai"]);

    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let parsed: Value = serde_json::from_str(&stdout).expect("json parse");
    assert_eq!(parsed["schema"], "effigy.command.v1");
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["command"]["kind"], "task");
    assert_eq!(parsed["command"]["name"], "fail-rhai");
    assert_eq!(parsed["result"], Value::Null);
    assert_eq!(parsed["error"]["kind"], "refused");
    let details = &parsed["error"]["details"];
    assert_eq!(details["schema"], "effigy.task.run.v1");
    assert_eq!(details["ok"], false);
    assert_eq!(details["task"], "fail-rhai");
    assert_eq!(details["exit_code"], 1);
    assert_eq!(details["stdout"], "diagnostic line one\n");
    assert!(details["stderr"]
        .as_str()
        .is_some_and(|stderr| stderr.contains("warn diagnostic")));
    assert!(details["stderr"]
        .as_str()
        .is_some_and(|stderr| stderr.contains("boom: deliberate failure")));
}

#[test]
fn cli_json_mode_failing_rhai_task_without_output_still_carries_details() {
    let root = temp_workspace("cli-json-failing-rhai-silent");
    write_failing_rhai_fixture(&root, "throw(\"boom: silent failure\");\n");

    let output = run_json_cli_command(&root, &["fail-rhai"]);

    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let parsed: Value = serde_json::from_str(&stdout).expect("json parse");
    assert_eq!(parsed["ok"], false);
    let details = &parsed["error"]["details"];
    assert_eq!(details["schema"], "effigy.task.run.v1");
    assert_eq!(details["stdout"], "");
    assert!(details["stderr"]
        .as_str()
        .is_some_and(|stderr| stderr.contains("boom: silent failure")));
}

#[test]
fn cli_text_mode_failing_rhai_task_streams_output_without_envelope() {
    let root = temp_workspace("cli-text-failing-rhai-task");
    write_failing_rhai_fixture(
        &root,
        "log(\"diagnostic line one\");\nlog_warn(\"warn diagnostic\");\nthrow(\"boom: deliberate failure\");\n",
    );

    let output = run_cli_command(&root, &["fail-rhai"]);

    assert!(!output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert!(stdout.contains("diagnostic line one"));
    assert!(stderr.contains("warn diagnostic"));
    assert!(stderr.contains("boom: deliberate failure"));
    assert!(
        !stdout.contains("effigy.command.v1"),
        "text mode leaked a JSON envelope: {stdout}"
    );
}

#[test]
fn cli_json_mode_tasks_unlock_refuses_with_the_explanation() {
    let root = temp_workspace("cli-json-retired-unlock");
    fs::create_dir_all(root.join(".effigy/locks")).expect("mkdir locks");
    fs::write(root.join(".effigy/locks/task-watch-build.lock"), "{}").expect("write v0.14 lock");

    let output = run_json_cli_command(&root, &["tasks", "unlock", "task:watch:build"]);

    assert!(!output.status.success());
    let parsed = parse_stdout_json(&output);
    assert_eq!(parsed["ok"], false);
    let message = parsed["error"]["message"].as_str().expect("message");
    assert!(message.contains("was removed in v0.15"), "{message}");
    assert!(
        root.join(".effigy/locks/task-watch-build.lock").exists(),
        "the refusal changes nothing"
    );
}
