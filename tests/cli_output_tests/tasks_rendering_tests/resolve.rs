use super::*;

#[test]
fn cli_tasks_resolve_text_output_matches_canonical_fixture_tail() {
    let member_catalog = write_catalog_build_workspace("cli-resolve-catalog");
    let root = temp_workspace("cli-resolve-root");
    fs::write(
        root.join("effigy.toml"),
        r#"[catalog]
alias = "root"

[tasks.dev]
mode = "tui"
concurrent = [{ run = "printf default-ok" }]

[tasks.dev.profiles.front]
concurrent = [{ run = "printf front-ok" }]

[tasks.api]
run = "printf api"
lock = "backend"
"#,
    )
    .expect("write manifest");

    let root_evidence = "- selected shallowest catalog `root` by depth 0 from workspace root";
    let cases = [
        (&member_catalog, "cattle-grid/build", "ok", "cattle-grid", "build", "task:cattle-grid/build",
            "evidence:\n- selected catalog via explicit prefix `cattle-grid`".to_owned(), false),
        (&root, "dev front", "ok", "root", "dev", "task:dev",
            format!("evidence:\n{root_evidence}\n- managed profile `front` resolved via invocation `dev front`"), true),
        (&root, "dev missing-profile", "error", "<none>", "dev", "<none>",
            "• warn: managed profile `missing-profile` not found for task `dev`; available: default, front".to_owned(), true),
        (&root, "api", "ok", "root", "api", "task:api, shared:backend",
            format!("evidence:\n{root_evidence}"), false),
        (&root, "doctor", "ok", "<none>", "doctor", "<none>",
            "evidence:\n- `doctor` is the built-in command `effigy doctor`; it runs before any catalog task of that name".to_owned(), true),
        (&root, "config", "ok", "<none>", "config", "<none>",
            "evidence:\n- no task matched; built-in `config` runs".to_owned(), true),
    ];
    for (repo, selector, status, catalog, task, locks, evidence, concise) in cases {
        let text = run_effigy(&["tasks", "--resolve", selector], Some(repo), false);
        let heading = format!("Resolution: {selector}");
        let border = "─".repeat(heading.len());
        let expected = format!("{heading}\n{border}\nstatus: {status}\ncatalog: {catalog}\ntask: {task}\nlock_scopes: {locks}\n{evidence}\n\n");
        assert_eq!(extract_tail(&text, &format!("\n{heading}\n")), expected);
        if concise {
            assert!(
                !text.contains("\nCatalogs\n") && !text.contains("\nTasks\n"),
                "{text}"
            );
        }
    }
}
