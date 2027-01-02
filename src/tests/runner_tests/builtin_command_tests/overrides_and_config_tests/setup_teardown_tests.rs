use crate::runner::tests::prelude::assert_builtin_test_non_zero;
use crate::runner::tests::prelude::{
    fs, lock_test, read_file_text, run_builtin_err, run_builtin_ok, temp_workspace,
    write_executable, write_root_manifest, EnvGuard,
};

fn setup_suite_runner(root: &std::path::Path, script: &str) -> EnvGuard {
    let bin_dir = root.join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    write_executable(&bin_dir.join("suite-run"), script);

    let prior_path = std::env::var("PATH").ok().unwrap_or_default();
    EnvGuard::set_many(&[("PATH", Some(format!("{}:{prior_path}", bin_dir.display())))])
}

fn assert_event_lines(case: &str, root: &std::path::Path, expected: &[&str]) {
    let rendered = read_file_text(&root.join("events.log"));
    let actual = rendered
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<&str>>();
    assert_eq!(actual, expected, "{case}");
}

/// Setup, the suite and teardown run in that order, and the teardown policy
/// decides whether a failure still runs teardown.
#[test]
fn run_manifest_task_builtin_test_lifecycle_order_follows_teardown_policy() {
    const SETUP: &str = "setup = [{ run = \"printf 'setup\\n' >> events.log\" }]\n";
    const SETUP_FAILS: &str = "setup = [{ run = \"printf 'setup\\n' >> events.log && exit 2\" }]\n";
    const TEARDOWN: &str = "teardown = [{ run = \"printf 'teardown\\n' >> events.log\" }]\n";
    const ALWAYS: &str = "teardown_policy = \"always\"\n";
    const RUN_OK: &str = "#!/bin/sh\nprintf 'run\\n' >> events.log\nexit 0\n";
    const RUN_FAILS: &str = "#!/bin/sh\nprintf 'run\\n' >> events.log\nexit 1\n";

    struct Case {
        name: &'static str,
        /// Manifest lines after `run`: setup, teardown and the policy.
        manifest: [&'static str; 3],
        script: &'static str,
        /// The suite's failing exit code; `None` when the run succeeds.
        failing_code: Option<i32>,
        events: &'static [&'static str],
    }
    let cases = [
        Case {
            name: "default teardown runs after success",
            manifest: [SETUP, TEARDOWN, ""],
            script: RUN_OK,
            failing_code: None,
            events: &["setup", "run", "teardown"],
        },
        Case {
            name: "always teardown runs after a suite failure",
            manifest: [SETUP, TEARDOWN, ALWAYS],
            script: RUN_FAILS,
            failing_code: Some(1),
            events: &["setup", "run", "teardown"],
        },
        Case {
            name: "default teardown is skipped after a suite failure",
            manifest: [SETUP, TEARDOWN, ""],
            script: RUN_FAILS,
            failing_code: Some(1),
            events: &["setup", "run"],
        },
        Case {
            name: "always teardown runs after a setup failure and the suite is skipped",
            manifest: [SETUP_FAILS, TEARDOWN, ALWAYS],
            script: RUN_OK,
            failing_code: Some(2),
            events: &["setup", "teardown"],
        },
    ];

    for Case {
        name: case,
        manifest: manifest_lines,
        script,
        failing_code,
        events,
    } in cases
    {
        let _guard = lock_test();
        let root = temp_workspace("builtin-test-suite-lifecycle");
        write_root_manifest(
            &root,
            &format!(
                "[test.suites.integration]\nrun = \"suite-run\"\n{}",
                manifest_lines.concat()
            ),
        );
        let _env = setup_suite_runner(&root, script);

        match failing_code {
            None => {
                let out = run_builtin_ok(root.clone(), "test", &[]);
                assert!(out.contains("Test Results"), "{case}");
            }
            Some(code) => assert_builtin_test_non_zero(
                run_builtin_err(root.clone(), "test", &[]),
                Some(vec![("root".to_owned(), Some(code))]),
                &["Test Results", "root", &format!("exit={code}")],
                &[],
            ),
        }
        assert_event_lines(case, &root, events);
    }
}

#[test]
fn run_manifest_task_builtin_test_preserves_passthrough_args_for_lifecycle_enabled_suite() {
    let _guard = lock_test();
    let root = temp_workspace("builtin-test-suite-lifecycle-passthrough");
    write_root_manifest(
        &root,
        r#"[test.suites.managed]
run = "suite-run"
env = { TEST_DATABASE_URL = "db://fixture" }
setup = [{ run = "printf 'setup\n' >> events.log" }]
teardown = [{ run = "printf 'teardown\n' >> events.log" }]
"#,
    );
    let _env = setup_suite_runner(
        &root,
        "#!/bin/sh\nprintf '%s\n' \"$*\" > args.log\nprintf 'run\n' >> events.log\nexit 0\n",
    );

    let out = run_builtin_ok(
        root.clone(),
        "test",
        &["managed", "--exact", "module_admin"],
    );
    assert!(out.contains("Test Results"));
    assert_eq!(
        read_file_text(&root.join("args.log")).trim(),
        "--exact module_admin"
    );
    assert_event_lines("passthrough", &root, &["setup", "run", "teardown"]);
}
