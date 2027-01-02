use effigy_core::builtin_tasks::builtin_tasks;
use effigy_test_support::process::FixtureCommandExt;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(relative: &str) -> String {
    fs::read_to_string(repo_root().join(relative))
        .unwrap_or_else(|error| panic!("read {relative}: {error}"))
}

fn collect_relative_files(root: &Path, current: &Path, files: &mut BTreeSet<PathBuf>) {
    for entry in fs::read_dir(current)
        .unwrap_or_else(|error| panic!("read directory {}: {error}", current.display()))
    {
        let path = entry.expect("read directory entry").path();
        if path.is_dir() {
            collect_relative_files(root, &path, files);
        } else {
            files.insert(
                path.strip_prefix(root)
                    .expect("relative skill path")
                    .to_owned(),
            );
        }
    }
}

fn skill_files(root: &Path) -> BTreeSet<PathBuf> {
    let mut files = BTreeSet::new();
    collect_relative_files(root, root, &mut files);
    files
}

fn without_internal_metadata(contents: &str) -> String {
    contents.replacen("metadata:\n  internal: true\n", "", 1)
}

fn assert_contains_all(surface: &str, contents: &str, required: &[&str]) {
    for token in required {
        assert!(
            contents.contains(token),
            "{surface} is missing required documentation token `{token}`"
        );
    }
}

#[test]
fn project_local_and_distributed_effigy_skills_have_semantic_parity() {
    let local_root = repo_root().join(".agents/skills/effigy");
    let distributed_root = repo_root().join("skills/effigy");
    let local_files = skill_files(&local_root);
    let distributed_files = skill_files(&distributed_root);

    assert_eq!(
        local_files, distributed_files,
        "skill file inventories drifted"
    );

    for relative in local_files {
        let local = fs::read_to_string(local_root.join(&relative)).expect("read local skill file");
        let distributed = fs::read_to_string(distributed_root.join(&relative))
            .expect("read distributed skill file");
        if relative == Path::new("SKILL.md") {
            assert_eq!(
                without_internal_metadata(&local),
                distributed,
                "skill instructions drifted outside the local internal metadata block"
            );
        } else {
            assert_eq!(local, distributed, "skill reference drifted: {relative:?}");
        }
    }
}

#[test]
fn public_help_families_and_current_contract_paths_are_documented() {
    const MATRIX: &str = "docs/guides/025-command-reference-matrix.md";
    const HEADLESS: &[&str] = &["--headless", "EFFIGY_MANAGED_HEADLESS=1"];
    const OWNERSHIP: &[&str] = &["container.workspace-ownership", "non-console"];
    const HELP: &[&str] = &["effigy help <group>", "effigy help <command>"];
    const RETIRED_GROUPED_FORMS: &[&str] = &[
        "`effigy repo scan`",
        "`effigy local container`",
        "`effigy deliver release`",
        "`effigy extend skill`",
        "`effigy admin config`",
    ];

    let matrix = read(MATRIX);
    for (name, _) in builtin_tasks() {
        assert_contains_all(MATRIX, &matrix, &[&format!("`effigy {name}")]);
    }
    let required: &[(&str, &[&str])] = &[
        (
            MATRIX,
            &[
                "no top-level `effigy distribution` command",
                "`effigy version",
                "`effigy uninstall",
                "`effigy config completion",
                "`effigy changelog",
                "`effigy scan",
                "`effigy rhai",
                "docs check",
                "## Help-First Discovery",
                "effigy help work",
                "effigy help local",
                "effigy help repo",
                "effigy help deliver",
                "effigy help extend",
                "effigy help admin",
                "`effigy <group> <command>`",
                "status",
                "logs",
                "stop",
                "health_wait_timeout_secs",
            ],
        ),
        (
            "README.md",
            &[
                "Route by job",
                "`effigy tasks` for selector inventory",
                "`effigy doctor` when routing or repo health is unclear",
                "`effigy test --plan` when test execution shape matters",
                ".result.catalog_tasks[].task",
                ".result.targets[].name",
                "012-dev-process-manager-tui.md",
            ],
        ),
        ("docs/README.md", &["012-dev-process-manager-tui.md"]),
        (
            "docs/guides/021-quick-start-and-command-cookbook.md",
            &["effigy help repo", "effigy help docs", "effigy help config"],
        ),
    ];
    for &(path, tokens) in required {
        assert_contains_all(path, &read(path), tokens);
    }
    for (paths, tokens) in [
        (
            &[
                MATRIX,
                ".agents/skills/effigy/SKILL.md",
                "README.md",
                "docs/guides/023-troubleshooting-and-failure-recipes.md",
            ][..],
            HEADLESS,
        ),
        (
            &[
                MATRIX,
                ".agents/skills/effigy/SKILL.md",
                "docs/guides/023-troubleshooting-and-failure-recipes.md",
            ][..],
            OWNERSHIP,
        ),
        (
            &[
                MATRIX,
                ".agents/skills/effigy/references/built-in-surfaces.md",
                "skills/effigy/references/built-in-surfaces.md",
            ][..],
            HELP,
        ),
    ] {
        for path in paths {
            assert_contains_all(path, &read(path), tokens);
        }
    }
    for path in [
        ".agents/skills/effigy/SKILL.md",
        "docs/guides/023-troubleshooting-and-failure-recipes.md",
    ] {
        assert_contains_all(path, &read(path), &["health_wait_timeout_secs"]);
    }
    assert_contains_all(
        "project-local skill",
        &read(".agents/skills/effigy/SKILL.md"),
        &["status", "logs", "stop"],
    );
    for (paths, forbidden) in [
        (&[MATRIX][..], &["has no `effigy help` panel"][..]),
        (
            &["README.md"][..],
            &[
                "start with `doctor`, `tasks`, and `test --plan`",
                ".tasks[].name",
                ".selected_runner",
            ][..],
        ),
        (
            &[
                "AGENTS.md",
                "README.md",
                MATRIX,
                "skills/effigy/SKILL.md",
                ".agents/skills/effigy/SKILL.md",
            ][..],
            RETIRED_GROUPED_FORMS,
        ),
    ] {
        for path in paths {
            assert_omits_all(path, &read(path), forbidden);
        }
    }

    for skill in ["skills/effigy", ".agents/skills/effigy"] {
        let envelope = format!("{skill}/references/json-envelope.md");
        let contents = read(&envelope);
        assert_contains_all(&envelope, &contents, &[".result.findings[]", ".error.kind"]);
        assert_omits_all(
            &envelope,
            &contents,
            &[
                ".result.payload.checks[]",
                "effigy --json completion candidates",
            ],
        );
        let shortcuts = format!("{skill}/references/workflow-shortcuts.md");
        let contents = read(&shortcuts);
        assert_contains_all(&shortcuts, &contents, &["effigy --json changelog extract"]);
        assert_omits_all(&shortcuts, &contents, &["effigy changelog --json extract"]);
    }
}

fn assert_omits_all(path: &str, contents: &str, forbidden: &[&str]) {
    for token in forbidden {
        assert!(!contents.contains(token), "{path} still contains {token}");
    }
}

/// Q-008's acceptance condition: the per-program fallback's conditions are in
/// `effigy help` and in both shipped Effigy skill copies. Whitespace is
/// normalised so a wrapped line does not hide a condition.
#[test]
fn program_fallback_conditions_are_documented_in_help_and_both_skill_copies() {
    fn normalized(contents: &str) -> String {
        contents.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("help")
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run effigy help");
    assert!(output.status.success(), "effigy help failed");
    let help = normalized(&String::from_utf8_lossy(&output.stdout));

    let shared = [
        "not an executable on the inherited PATH",
        "`force = true`",
        "unrestricted exact argv",
        "exact first arguments",
        "before exec",
        "exact argv",
        "`oxide clean` becomes `cargo clean`",
        "cargo plugins and cargo-subcommand exec",
        "absolute paths, a replaced PATH",
        "shell aliases and shell functions",
    ];
    assert_contains_all("effigy help", &help, &shared);
    assert_contains_all(
        "effigy help",
        &help,
        &["Program Fallbacks", "never retries"],
    );

    for relative in ["skills/effigy/SKILL.md", ".agents/skills/effigy/SKILL.md"] {
        let skill = normalized(&read(relative));
        assert_contains_all(relative, &skill, &shared);
        assert_contains_all(relative, &skill, &["Program fallbacks", "no retry"]);
    }
}
