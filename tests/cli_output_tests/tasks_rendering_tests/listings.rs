use super::*;

#[test]
fn cli_tasks_text_output_matches_canonical_fixture_tail() {
    let root = write_catalog_build_workspace("cli-text-fixture-tail");

    let stdout = run_effigy(&["tasks"], Some(&root), false);
    // The CLI header block must stay separated from the listing by a blank
    // line (the #556-era spacing-shape entry's one distinct claim, folded
    // here by effigy#602; every other claim it made lives in the exact tail
    // below).
    assert!(
        stdout.contains("\n\nCatalogs\n"),
        "the CLI header must separate from the Catalogs section: {stdout}"
    );
    let expected = format!(
        "\
Catalogs
────────
count: 2
- root : effigy.toml
- cattle-grid : cattle-grid/effigy.toml

Tasks
─────
General
───────
- cattle-grid/build : cattle-grid/effigy.toml
      tsc -p tsconfig.json {{args}}

{}",
        BUILTIN_TASKS_SECTION
    );
    assert_eq!(extract_tail(&stdout, "\nCatalogs\n────────\n"), expected);
    let filtered = run_effigy(&["tasks", "--task", "build"], Some(&root), false);
    let expected = "\
Task Matches: build
───────────────────
General
───────
- cattle-grid/build : cattle-grid/effigy.toml
      tsc -p tsconfig.json {args}

";
    assert_eq!(
        extract_tail(&filtered, "\nTask Matches: build\n───────────────────\n"),
        expected,
        "filtered task output must retain only the matching canonical task"
    );
}

#[test]
fn cli_tasks_listing_groups_and_filters_catalog_entries() {
    for (name, manifest, required, absent) in [
        (
            "deferred",
            "[catalog]\nalias = 'root'\n[defer]\nrun = 'printf deferred'\nbuiltins = ['release']\n",
            &["\n\nBuilt-in Tasks\n", "- doctor :"][..],
            &["- release :"][..],
        ),
        (
            "general",
            "[tasks.one]\nrun = 'printf one'\n[tasks.two]\nrun = 'printf two'\ngroup = 'General'\n",
            &["- one :", "- two :"][..],
            &[][..],
        ),
        (
            "internal",
            "[tasks.hidden]\nrun = 'printf hidden'\nvisibility = 'internal'\n",
            &["no public tasks", "effigy tasks --all"][..],
            &["- hidden :"][..],
        ),
    ] {
        let root = temp_workspace(name);
        fs::write(root.join("effigy.toml"), manifest).expect("write manifest");
        let text = run_effigy(&["tasks"], Some(&root), false);
        for marker in required {
            assert!(text.contains(marker), "{name}: missing {marker}: {text}");
        }
        for marker in absent {
            assert!(
                !text.contains(marker),
                "{name}: unexpected {marker}: {text}"
            );
        }
        if name == "general" {
            assert_eq!(text.matches("\nGeneral\n").count(), 1, "{text}");
        }
    }
}
