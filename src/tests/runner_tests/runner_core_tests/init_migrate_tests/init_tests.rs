use crate::runner::tests::prelude::{
    assert_output_contains_all, assert_task_invocation_error_contains, run_builtin_err,
    run_builtin_ok, temp_workspace,
};

#[test]
fn init_creates_only_starter_and_refuses_overwrite() {
    let root = temp_workspace("builtin-init-create");
    std::fs::write(root.join("README.md"), "readme").unwrap();
    std::fs::write(root.join("AGENTS.md"), "agents").unwrap();
    let out = run_builtin_ok(root.clone(), "init", &[]);
    assert_output_contains_all(
        &out,
        &[
            "Created effigy.toml",
            "npx skills add inflatable-cookie/effigy -g",
        ],
    );
    let starter = std::fs::read_to_string(root.join("effigy.toml")).unwrap();
    assert!(starter.contains("ping ="));
    let err = run_builtin_err(root.clone(), "init", &[]);
    assert_task_invocation_error_contains(err, &["already exists", "--force"]);
    assert_eq!(
        std::fs::read_to_string(root.join("effigy.toml")).unwrap(),
        starter
    );
    assert_eq!(
        std::fs::read_to_string(root.join("README.md")).unwrap(),
        "readme"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("AGENTS.md")).unwrap(),
        "agents"
    );
    assert!(!root.join(".gitignore").exists());
}

#[test]
fn init_force_and_dry_run() {
    let root = temp_workspace("builtin-init-force");
    std::fs::write(root.join("effigy.toml"), "[tasks]\nold = \"printf old\"\n").unwrap();
    let out = run_builtin_ok(root.clone(), "init", &["--dry-run"]);
    assert_output_contains_all(&out, &["=== effigy.toml ===", "ping"]);
    assert_eq!(
        std::fs::read_to_string(root.join("effigy.toml")).unwrap(),
        "[tasks]\nold = \"printf old\"\n"
    );
    run_builtin_ok(root.clone(), "init", &["--force"]);
    assert!(std::fs::read_to_string(root.join("effigy.toml"))
        .unwrap()
        .contains("ping"));
}

#[test]
fn init_removed_arguments_write_nothing() {
    for arg in [
        "--check",
        "--apply",
        "--repair",
        "--checklist",
        "--apply-actions",
        "--list",
        "minimal",
    ] {
        let root = temp_workspace("builtin-init-removed");
        let err = run_builtin_err(root.clone(), "init", &[arg]);
        assert_task_invocation_error_contains(
            err,
            &[if arg.starts_with('-') {
                "unknown flag(s)"
            } else {
                "unexpected argument"
            }],
        );
        assert!(!root.join("effigy.toml").exists());
    }
}
