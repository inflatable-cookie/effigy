//! An intentional stop of a `run`-array step (effigy#1410): a step ended by
//! SIGTERM settles quietly with its signal exit code, while a genuine step
//! failure still retains its output and reports its exit code.

use crate::runner::error::RunnerError;
use crate::runner::tests::prelude::execution::run_manifest_task_with_cwd;
use effigy_cli::{GlobalCliOptions, TaskInvocation};
use effigy_kernel::outcome::WorkloadOutcome;
use std::path::PathBuf;

fn run_host_task(root: &std::path::Path, json: bool) -> Result<String, RunnerError> {
    run_manifest_task_with_cwd(
        &TaskInvocation {
            options: json.then(|| GlobalCliOptions {
                json_mode: true,
                ..GlobalCliOptions::default()
            }),
            name: "host".into(),
            args: vec![],
        },
        root.to_path_buf(),
    )
}

fn workspace(manifest: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("effigy.toml"), manifest).unwrap();
    root
}

/// The retained record a genuine failure's stderr names, when it names one.
fn retained_path(stderr: &str) -> Option<PathBuf> {
    stderr.lines().find_map(|line| {
        line.trim()
            .strip_prefix("full failed-step output: ")
            .map(PathBuf::from)
    })
}

#[test]
fn run_array_step_killed_by_sigterm_settles_quietly_without_a_failure_record() {
    let _guard = crate::contract_test_support::lock_test();
    let root = workspace(
        r#"[tasks.host]
scratch = false
run = ["printf first >> effects", "kill -TERM $$", "printf late >> effects"]
"#,
    );
    let error = run_host_task(root.path(), false).unwrap_err();
    assert!(
        matches!(error, RunnerError::RunSettled { code: 143 }),
        "a SIGTERM-stopped step settles with its signal exit code, not a failure banner: {error:?}"
    );
    assert_eq!(error.task_exit_status(), Some(143));
    assert!(
        matches!(error.workload_outcome(), WorkloadOutcome::Cancelled { .. }),
        "the cancelled outcome reaches the caller: {:?}",
        error.workload_outcome()
    );
    let rendered = error.to_string();
    assert!(
        !rendered.contains("failed with exit code 143"),
        "no false-alarm failure wording: {rendered}"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("effects")).unwrap(),
        "first",
        "no step runs after the stopped one"
    );
}

#[test]
fn run_array_sigterm_step_keeps_no_failed_step_record_in_json() {
    let _guard = crate::contract_test_support::lock_test();
    let root = workspace(
        r#"[tasks.host]
scratch = false
run = ["printf first >> effects", "kill -TERM $$", "printf late >> effects"]
"#,
    );
    let error = run_host_task(root.path(), true).unwrap_err();
    let RunnerError::TaskJsonFailure(failure) = &error else {
        panic!("expected the JSON failure carrying the sequence payload: {error:?}");
    };
    assert_eq!(failure.code, 143);
    assert!(
        matches!(failure.outcome, WorkloadOutcome::Cancelled { .. }),
        "the JSON outcome stays cancelled: {:?}",
        failure.outcome
    );
    let stopped = &failure.payload["steps"][1];
    assert_eq!(stopped["exit_code"], 143);
    let stderr = stopped["stderr"].as_str().unwrap_or_default();
    assert!(
        retained_path(stderr).is_none(),
        "a stopped step retains no failed-step record: {stderr}"
    );
    assert_eq!(failure.payload["steps"][2]["state"], "not_started");
}

#[test]
fn run_array_genuine_step_failure_still_retains_its_output() {
    let _guard = crate::contract_test_support::lock_test();
    let root = workspace(
        r#"[tasks.host]
scratch = false
run = ["printf out-line", "printf err-line >&2; exit 1"]
"#,
    );
    let error = run_host_task(root.path(), false).unwrap_err();
    let RunnerError::TaskCommandFailure { code, stderr, .. } = &error else {
        panic!("a genuine failure keeps the failure report: {error:?}");
    };
    assert_eq!(*code, Some(1));
    assert!(
        error.to_string().contains("exit code 1"),
        "the failure names its exit code: {error}"
    );
    let path = retained_path(stderr).expect("a genuine failure retains its step output");
    let record = std::fs::read_to_string(&path)
        .unwrap_or_else(|why| panic!("retained record {} is readable: {why}", path.display()));
    assert!(
        record.contains("err-line"),
        "the record holds the step's own output: {record}"
    );
}

#[test]
fn run_array_genuine_step_failure_retains_its_record_in_json() {
    let _guard = crate::contract_test_support::lock_test();
    let root = workspace(
        r#"[tasks.host]
scratch = false
run = ["printf out-line", "printf err-line >&2; exit 1"]
"#,
    );
    let error = run_host_task(root.path(), true).unwrap_err();
    let RunnerError::TaskJsonFailure(failure) = &error else {
        panic!("expected the JSON failure carrying the sequence payload: {error:?}");
    };
    assert_eq!(failure.code, 1);
    assert_eq!(failure.outcome, WorkloadOutcome::Failed { code: 1 });
    let failed = &failure.payload["steps"][1];
    assert_eq!(failed["exit_code"], 1);
    let stderr = failed["stderr"].as_str().unwrap_or_default();
    let path = retained_path(stderr).expect("the failed step's record is named in its stderr");
    assert!(
        path.exists(),
        "the retained record exists at {}",
        path.display()
    );
}
