//! End-to-end fixtures for card `1110`: former namespace words execute as
//! manifest tasks, unowned grouped spellings never reach a child built-in, and
//! existing selector precedence holds.

use effigy_test_support::process::FixtureCommandExt;
use serde_json::Value;
use std::fs;
use std::process::Output;
use std::time::Duration;

use super::support::{parse_stdout_json, run_cli_command, run_json_cli_command, temp_workspace};

use crate::sentinel::Sentinels;

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

fn assert_json_has_no_warnings(payload: &Value) {
    // v0.15's envelope always carries `warnings` (guide 017); a direct route
    // simply contributes none.
    assert_eq!(
        payload["warnings"],
        Value::Array(Vec::new()),
        "command envelope must not carry warning metadata: {payload}"
    );
}

#[test]
fn flat_selectors_keep_manifest_precedence_and_arguments() {
    let root = temp_workspace("flat-selectors");
    let former_groups = ["local", "repo", "deliver", "extend", "admin"];
    let mut manifest = String::from(
        r#"
[catalog.members]
admin = "sub"

[tasks]
docs = "printf REPO-DOCS-TASK"
fmt = "printf 'repo-fmt:%s\n' {args}"
"#,
    );
    for word in former_groups {
        manifest.push_str(&format!(
            "{word} = \"printf '{word}-TASK args=%s\\n' {{args}}\"\n"
        ));
    }
    fs::write(root.join("effigy.toml"), manifest).expect("write manifest");
    fs::create_dir(root.join("sub")).expect("mkdir sub");
    fs::write(
        root.join("sub/effigy.toml"),
        "[catalog]\nalias = 'admin'\n[tasks.hello]\nrun = 'printf SLASH-HELLO'\n",
    )
    .expect("write sub manifest");

    let check_task = |args: &[&str], markers: &[&str]| {
        let output = run_cli_command(&root, args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        let text = stdout_of(&output);
        for marker in markers {
            assert!(text.contains(marker), "{args:?}: missing {marker}: {text}");
        }
    };
    for word in former_groups {
        check_task(
            &[word, "extra", "args"],
            &[&format!("{word}-TASK"), "extra"],
        );
    }
    for (args, markers) in [
        (&["docs"][..], &["REPO-DOCS-TASK"][..]),
        (&["admin/hello"][..], &["SLASH-HELLO"][..]),
        (&["fmt"][..], &["repo-fmt:"][..]),
        (&["fmt", "--check"][..], &["repo-fmt:", "--check"][..]),
        (
            &["fmt", "rust", "src/main.rs"][..],
            &["repo-fmt:", "rust", "src/main.rs"][..],
        ),
        (
            &["--plan", "fmt"][..],
            &[
                "Task: fmt",
                "repo-fmt",
                "Built-in shadowed: `fmt`",
                "`effigy fmt-rust`",
            ][..],
        ),
    ] {
        check_task(args, markers);
    }
    // Keep this case unowned: the repo-task row above already protects its own precedence.
    let unowned = temp_workspace("flat-shadowed-docs");
    fs::write(
        unowned.join("effigy.toml"),
        "[tasks.docs]\nrun = 'printf REPO-DOCS-TASK'\n",
    )
    .unwrap();
    let grouped = run_cli_command(&unowned, &["repo", "docs", "check", "links", "."]);
    assert!(
        !stdout_of(&grouped).contains("link check passed"),
        "{grouped:?}"
    );

    let payload = parse_stdout_json(&run_json_cli_command(&root, &["--plan", "fmt"]));
    let result = &payload["result"];
    assert_eq!(result["schema"], "effigy.task.plan.v1", "{payload}");
    assert_eq!(result["task"], "fmt");
    assert_eq!(result["shadowed_builtin"]["name"], "fmt");
    assert_eq!(result["shadowed_builtin"]["escape"], "fmt-rust");
}

#[test]
fn flat_route_refusals_keep_their_json_identity() {
    let root = temp_workspace("flat-refusals");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.dev]\nrun = 'printf dev'\n",
    )
    .unwrap();
    for (args, code, command, reason) in [
        (
            &["repo", "scan", "god-files"][..],
            None,
            Some(("task", "repo")),
            None,
        ),
        (
            &["scan", "god-files", "--bogus"][..],
            Some(1),
            None,
            Some("built-in `scan`"),
        ),
        (&["release", "status"][..], Some(1), None, None),
        (&["graph"][..], Some(2), None, Some("removed in v0.15")),
        (
            &["graph", "explore", "x"][..],
            Some(2),
            None,
            Some("removed in v0.15"),
        ),
    ] {
        let output = run_json_cli_command(&root, args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let payload = parse_stdout_json(&output);
        assert_eq!(payload["ok"], false, "{args:?}");
        if let Some(code) = code {
            assert_eq!(output.status.code(), Some(code), "{args:?}: {payload}");
        }
        if let Some((kind, name)) = command {
            assert_eq!(payload["command"]["kind"], kind, "{payload}");
            assert_eq!(payload["command"]["name"], name, "{payload}");
        }
        if let Some(reason) = reason {
            assert!(
                payload["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains(reason),
                "{args:?}: {payload}"
            );
        }
        match code {
            Some(1) => assert_eq!(payload["error"]["kind"], "refused", "{payload}"),
            Some(2) => assert!(
                payload.to_string().contains("effigy test --plan"),
                "{payload}"
            ),
            _ => {}
        }
        assert_json_has_no_warnings(&payload);
    }
}

/// With no `fmt` task the built-in keeps handling `fmt rust <FILE>...`.
#[test]
fn fmt_builtin_still_checks_rust_files_without_a_fmt_task() {
    let root = temp_workspace("flat-fmt-builtin");
    fs::write(root.join("effigy.toml"), "[tasks.build]\nrun = \"true\"\n").expect("write manifest");
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    fs::write(root.join("src/main.rs"), "pub fn main( )->u32{1}\n").expect("write source");

    // Paths are cwd-relative, so this fixture names them absolutely rather
    // than changing the test process's working directory.
    let source = root.join("src/main.rs");
    let source_arg = source.display().to_string();

    for args in [
        &["fmt", "rust", &source_arg, "--check"][..],
        &["fmt-rust", &source_arg, "--check"][..],
    ] {
        let output = run_cli_command(&root, args);
        assert!(
            !output.status.success() && stderr_of(&output).contains("needs formatting"),
            "{args:?}: {output:?}"
        );
    }

    fs::write(&source, "pub fn main() -> u32 {\n    1\n}\n").expect("write formatted source");
    let clean = run_cli_command(&root, &["fmt", "rust", &source_arg, "--check"]);
    assert!(clean.status.success(), "formatted file: {clean:?}");
    assert!(stdout_of(&clean).contains("Rust formatting clean"));
}

/// Every built-in a repository task may shadow loses to that task, so a new
/// built-in cannot silently take a consumer's task name.
#[test]
fn every_shadowable_builtin_loses_to_a_same_named_manifest_task() {
    let root = temp_workspace("flat-shadowable-builtins");
    let names = effigy_cli::builtin_names::shadowable_builtin_names().collect::<Vec<_>>();
    assert!(
        names.len() > 20,
        "the shadowable inventory should cover the whole built-in surface: {names:?}"
    );

    let mut manifest = String::new();
    for name in &names {
        manifest.push_str(&format!(
            "[tasks.\"{name}\"]\nrun = \"printf 'repo-task-{name}\\n'\"\n"
        ));
    }
    fs::write(root.join("effigy.toml"), manifest).expect("write manifest");

    // Each `--plan` is an independent read-only process over the same
    // manifest, so four run at a time. Every name keeps its own assertions.
    for chunk in names.chunks(4) {
        let plans: Vec<(&str, Output)> = std::thread::scope(|scope| {
            let workers: Vec<_> = chunk
                .iter()
                .map(|&name| {
                    let root = &root;
                    scope.spawn(move || (name, run_json_cli_command(root, &["--plan", name])))
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().expect("plan worker"))
                .collect()
        });
        for (name, output) in plans {
            assert!(output.status.success(), "`{name}` plan: {output:?}");
            let payload = parse_stdout_json(&output);
            let result = &payload["result"];
            assert_eq!(
                result["schema"], "effigy.task.plan.v1",
                "`effigy {name}` must resolve the repository task: {payload}"
            );
            assert_eq!(result["task"], name, "{payload}");
            let command = result["command"].as_str().unwrap_or_default();
            assert!(
                command.contains(&format!("repo-task-{name}")),
                "`effigy {name}` planned `{command}` instead of the repository task"
            );
        }
    }
}

#[test]
fn nested_builtin_failure_keeps_nextest_identity_in_human_error() {
    let root = temp_workspace("nested-nextest-evidence");
    fs::write(
        root.join("effigy.toml"),
        r#"[tasks.qa]
run = [{ task = "test" }]

[test.suites.synthetic]
run = "sh runner.sh"
"#,
    )
    .expect("write manifest");
    fs::write(
        root.join("runner.sh"),
        r#"#!/bin/sh
i=0
while [ "$i" -lt 30 ]; do
  printf '        PASS [ 0.001s] suite::test_%s\n' "$i" >&2
  printf 'progress %s\n' "$i"
  if [ "$i" -eq 15 ]; then
    printf '        FAIL [ 0.123s] example::tests::broken\n' >&2
    printf 'assertion failed: token=supersecret\n' >&2
  fi
  i=$((i + 1))
done
printf 'error: test run failed\n' >&2
exit 100
"#,
    )
    .expect("write synthetic runner");
    let output = run_cli_command(&root, &["qa"]);
    assert_eq!(output.status.code(), Some(1));
    let stderr = stderr_of(&output);
    assert!(stderr.contains("example::tests::broken"), "{stderr}");
    assert!(
        stderr.contains("assertion failed: token=<redacted>"),
        "{stderr}"
    );
    assert!(!stderr.contains("supersecret"), "{stderr}");
    assert!(stderr.contains("lines omitted"), "{stderr}");
    assert!(stdout_of(&output).contains("progress 29"));
}

/// A suite's own exit status is never evidence of an operator cancellation. A
/// suite that reports the interrupted convention (`kill -INT $$` → 130) on its
/// own is a failed check in the text, in the JSON payload, in the task's exit
/// code, and in the step record a caller would persist.
#[test]
fn a_suite_that_reports_an_interrupted_status_on_its_own_stays_a_failure() {
    let root = temp_workspace("builtin-own-interrupted-status");
    fs::write(
        root.join("effigy.toml"),
        r#"
[tasks.qa]
run = [{ task = "test" }]

[test.suites.interrupted]
run = "kill -INT $$"
"#,
    )
    .expect("write manifest");

    // The machine contract: a failed suite with its own code, not a
    // cancellation, and the ordinary failed exit for the task.
    let json = run_json_cli_command(&root, &["test"]);
    assert_eq!(
        json.status.code(),
        Some(1),
        "an ordinary suite failure keeps the failed exit: {json:?}"
    );
    let payload = parse_stdout_json(&json);
    assert_eq!(payload["ok"], false);
    // The error details are the builtin's own results document.
    let results = &payload["error"]["details"];
    assert_eq!(results["schema"], "effigy.test.results.v1");
    let target = results["targets"]
        .as_array()
        .and_then(|targets| targets.first())
        .unwrap_or_else(|| panic!("targets in {results}"));
    assert_eq!(target["outcome"], "failed", "{results}");
    assert_eq!(target["success"], false);
    assert_eq!(target["code"], 130);
    assert_eq!(results["failures"][0]["code"], 130);

    // A caller that runs it as a step records the ordinary failure too.
    let step = std::process::Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--json")
        .arg("--repo")
        .arg(&root)
        .arg("qa")
        .env("NO_COLOR", "1")
        .env("EFFIGY_EXECUTABLE", env!("CARGO_BIN_EXE_effigy"))
        .output_owned()
        .expect("run effigy");
    assert_eq!(step.status.code(), Some(1), "{step:?}");
    let step_payload = parse_stdout_json(&step);
    let details = &step_payload["error"]["details"];
    assert_eq!(details["schema"], "effigy.task.run.v1");
    assert_eq!(details["exit_code"], 1);
    let recorded = &details["steps"][0];
    assert_eq!(recorded["exit_code"], 1);
    assert_eq!(recorded["outcome"]["Failed"]["code"], 1);
    let stdout = recorded["stdout"].as_str().unwrap_or_default();
    assert!(
        stdout.contains("exit=130"),
        "the step keeps the suite's own status: {stdout}"
    );
    assert!(
        !stdout.contains("cancelled"),
        "an ordinary exit status is never reported as a cancellation: {stdout}"
    );
}

/// A run the operator actually stopped is still a cancellation end to end: the
/// builtin step reports `cancelled`, the step record keeps the interrupted code
/// and outcome, and the caller exits 130.
#[test]
#[cfg(unix)]
fn a_stopped_builtin_test_step_records_the_stop_as_cancelled() {
    let root = temp_workspace("builtin-step-stopped");
    fs::write(
        root.join("effigy.toml"),
        r#"
[tasks.qa]
run = [{ task = "test" }]

[test.suites.slow]
run = "touch started; exec sleep 30"
"#,
    )
    .expect("write manifest");

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--json")
        .arg("--repo")
        .arg(&root)
        .arg("qa")
        .env("NO_COLOR", "1")
        .env("EFFIGY_EXECUTABLE", env!("CARGO_BIN_EXE_effigy"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn_owned()
        .expect("spawn effigy");

    let started = root.join("started");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !started.exists() {
        assert!(
            child.try_wait().expect("poll").is_none(),
            "the run ended before its suite started"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "the suite never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _sentinels = Sentinels::for_owner(child.id(), Duration::from_secs(10));
    // Only this proof's own recorded child PID is signalled.
    let signalled = unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    assert_eq!(signalled, 0, "signal the run this proof started");

    let output = child.wait_with_output().expect("wait for effigy");
    assert_eq!(
        output.status.code(),
        Some(130),
        "a stopped run keeps the interrupted code: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let payload: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("one JSON document");
    let details = &payload["error"]["details"];
    assert_eq!(details["schema"], "effigy.task.run.v1");
    assert_eq!(details["exit_code"], 130);
    let recorded = &details["steps"][0];
    assert_eq!(recorded["exit_code"], 130);
    assert!(
        !recorded["outcome"]["Cancelled"].is_null(),
        "the stopped step is recorded as cancelled: {recorded}"
    );
}
