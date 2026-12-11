use crate::runner::tests::prelude::{
    fs, install_fake_container_runtime, lock_test, managed_tui_env, run_dev_with_repo,
    temp_workspace, write_managed_tui_container_lifecycle_manifest, EnvGuard,
};

/// Operator ruling (Tom Wright, 2026-12-11): a managed run without an
/// interactive terminal, `--headless` or `--detach` exits non-zero before it
/// starts or stops any environment, and names both flags to use instead.
#[test]
fn run_manifest_task_managed_tui_refuses_without_terminal_before_starting_environment() {
    let _guard = lock_test();
    let _env = managed_tui_env();
    assert_refuses_before_environment("managed-non-tty-refusal");
}

/// A forced `EFFIGY_MANAGED_TUI=1` is not a terminal. The test runner gives
/// the process no stdin and captures its stdout, so the forced TUI has no
/// terminal and must refuse just like the default.
#[test]
fn run_manifest_task_managed_forced_tui_without_terminal_refuses_before_environment() {
    let _guard = lock_test();
    let _env = EnvGuard::set_many(&[("EFFIGY_MANAGED_TUI", Some("1".to_owned()))]);
    assert_refuses_before_environment("managed-forced-tui-refusal");
}

fn assert_refuses_before_environment(workspace: &str) {
    let root = temp_workspace(workspace);
    write_managed_tui_container_lifecycle_manifest(
        &root,
        r#"[
  { role = "lifecycle", start = 1, tab = 1 },
  { name = "api", run = "printf api", start = 2, tab = 2, shutdown_on_exit = true }
]"#,
        "",
        "",
    );
    let _runtime = install_fake_container_runtime(&root);

    let err = run_dev_with_repo(&root, &[]).expect_err("a run without a terminal must refuse");

    let message = err.to_string();
    assert!(message.contains("--headless"), "{message}");
    assert!(message.contains("--detach"), "{message}");
    // The fake runtime logs every call; a refusal before any start makes none.
    let runtime_calls = fs::read_to_string(root.join("fake-docker.log")).unwrap_or_default();
    assert!(
        runtime_calls.is_empty(),
        "the refusal must precede every container call: {runtime_calls}"
    );
}
