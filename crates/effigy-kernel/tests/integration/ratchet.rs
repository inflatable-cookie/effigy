#[path = "../../qa/ratchet.rs"]
mod qa_ratchet;
use qa_ratchet::*;
fn counts(source: &str) -> std::collections::BTreeMap<String, usize> {
    scan_source(source, false).unwrap().0
}

/// Merged proof: ratchet_negative_added_command_alias_and_macro_fail, ratchet_counts_aliases_and_all_boundary_families, ratchet_test_exclusion_is_syntax_aware_and_not_cfg_any_loophole.
#[test]
fn ratchet_counts_every_construct_and_loophole() {
    // ratchet_negative_added_command_alias_and_macro_fail

    for source in [
        r#"fn added() { std::process::Command::new("true").status(); }"#,
        r#"use std::process::Command as Cmd; fn added() { let mut cmd=Cmd::new("true");cmd.spawn(); }"#,
        r#"fn added() { assert!(std::process::Command::new("true").output().is_ok()); }"#,
    ] {
        let production =
            std::collections::BTreeMap::from([("src/added.rs".into(), counts(source))]);
        assert!(!production["src/added.rs"].is_empty());
        assert!(Inventory {
            schema: 1,
            production,
            tests: Default::default()
        }
        .compare(&Inventory {
            schema: 1,
            ..Default::default()
        })
        .unwrap_err()
        .contains("rose"));
    }

    // ratchet_counts_aliases_and_all_boundary_families

    let source = r#"
        use std::{process::Command as Cmd, fs::{self as disk, File as F, OpenOptions as O}, env as environment};
        use fs2::FileExt;
        fn work() {
            let state=".effigy/state";
            let mut child=Cmd::new("true"); child.output();
            libc::kill(1,0); libc::killpg(1,0); libc::flock(1,0);
            nix::sys::signal::kill(1,0); nix::sys::signal::killpg(1,0);
            environment::set_var("a","b"); environment::remove_var("a");
            disk::write(state,"a"); disk::rename(state,state); disk::remove_file(state);
            F::create(state); let f=F::open(state).unwrap(); f.lock_exclusive();
            O::new().write(true).create(true).open(state);
            signal_hook::flag::register(1,flag);
            let shell="pkill -f thing; killall thing";
        }
    "#;
    let found = counts(source);
    for construct in [
        "std.process.Command.new",
        "std.process.Command.output",
        "libc::kill",
        "libc::killpg",
        "libc::flock",
        "nix::sys::signal::kill",
        "nix::sys::signal::killpg",
        "std::env::set_var",
        "std::env::remove_var",
        "std::fs::write",
        "std::fs::rename",
        "std::fs::remove_file",
        "std::fs::File::create",
        "fs2.FileExt.lock",
        "std.fs.OpenOptions.write",
        "signal_hook.registration",
        "literal.pkill",
        "literal.killall",
    ] {
        assert!(
            found.contains_key(construct),
            "missing {construct}: {found:?}"
        );
    }
    assert_eq!(found["std.fs.OpenOptions.write"], 2);

    // ratchet_test_exclusion_is_syntax_aware_and_not_cfg_any_loophole

    let (production, tests) = scan_source(
        r#"
      // std::process::Command::new("comment");
      const DOC:&str="std::process::Command::new(fake)";
      #[cfg(test)] mod tests { fn test() { std::process::Command::new("true"); } }
      #[cfg(all(unix,test))] fn test2() { std::process::Command::new("true"); }
      #[cfg(any(test,unix))] fn product() { std::process::Command::new("true"); }
    "#,
        false,
    )
    .unwrap();
    assert_eq!(production["std.process.Command.new"], 1);
    assert_eq!(tests["std.process.Command.new"], 2);
    let (production, tests) =
        scan_source("fn test(){std::process::Command::new(\"true\");}", true).unwrap();
    assert!(production.is_empty());
    assert_eq!(tests["std.process.Command.new"], 1);
    assert!(
        counts("use std::fs; fn ordinary_file(){fs::write(\"user.txt\",\"data\");}").is_empty()
    );
    assert!(scan_source("this is not rust", false).is_err());
}
/// Merged proof: ratchet_baseline_allows_a_safe_fall_and_a_verified_move, ratchet_type_aliases_function_references_and_typed_parameters_are_counted, ratchet_child_file_inherits_parent_state_path_without_gating_ordinary_files.
#[test]
fn ratchet_compares_baselines_and_semantics() {
    // ratchet_baseline_allows_a_safe_fall_and_a_verified_move

    let old = Inventory {
        schema: 1,
        production: std::collections::BTreeMap::from([(
            "src/a.rs".into(),
            counts("fn f(){std::process::Command::new(\"true\");}"),
        )]),
        tests: Default::default(),
    };
    assert!(old.compare(&old).is_ok());
    let empty = Inventory {
        schema: 1,
        ..Default::default()
    };
    // A count that falls is an improvement, not baseline churn.
    assert!(empty.compare(&old).is_ok());
    let moved = Inventory {
        schema: 1,
        production: std::collections::BTreeMap::from([(
            "src/b.rs".into(),
            old.production["src/a.rs"].clone(),
        )]),
        tests: Default::default(),
    };
    // A verified move keeps the construct's total, so it is not new authority.
    assert!(moved.compare(&old).is_ok());
    let risen = Inventory {
        schema: 1,
        production: std::collections::BTreeMap::from([(
            "src/b.rs".into(),
            counts(
                "fn f(){std::process::Command::new(\"true\");}\nfn g(){std::process::Command::new(\"true\");}",
            ),
        )]),
        tests: Default::default(),
    };
    let error = risen.compare(&old).unwrap_err();
    assert!(error.contains("rose 1 -> 2"), "{error}");
    assert!(error.contains("src/b.rs (2)"), "{error}");
    assert!(empty.compare(&empty).is_ok());

    // ratchet_type_aliases_function_references_and_typed_parameters_are_counted

    let found = counts(
        r#"
        type Cmd=std::process::Command;
        fn run(cmd: &mut Cmd) { cmd.spawn(); }
        fn other(){ let constructor=<std::process::Command>::new; let spawn=Cmd::spawn; }
    "#,
    );
    assert_eq!(found["std.process.Command.new"], 1);
    assert_eq!(found["std.process.Command.spawn"], 2);

    // ratchet_child_file_inherits_parent_state_path_without_gating_ordinary_files

    // tempfile uses a fresh mkdtemp directory; every fixture write stays in it.
    let tree = tempfile::tempdir().unwrap();
    let root = tree.path();
    for dir in ["src/cache", "src/ordinary", "crates"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    std::fs::write(
        root.join("src/cache.rs"),
        r#"const ROOT:&str=".effigy/cache"; mod store;"#,
    )
    .unwrap();
    std::fs::write(
        root.join("src/cache/store.rs"),
        r#"use std::fs; fn write(){fs::write(super::ROOT,"data");}"#,
    )
    .unwrap();
    std::fs::write(root.join("src/ordinary.rs"), "mod store;").unwrap();
    std::fs::write(
        root.join("src/ordinary/store.rs"),
        r#"use std::fs; fn write(){fs::write("user.txt","data");}"#,
    )
    .unwrap();
    let found = inventory(root).unwrap();
    assert_eq!(found.production["src/cache/store.rs"]["std::fs::write"], 1);
    assert!(!found.production.contains_key("src/ordinary/store.rs"));
    assert!(counts("/// pkill and .effigy are documentation, not code.\nfn f(){std::fs::write(\"user.txt\",\"data\");}").is_empty());
}

#[test]
fn ratchet_uses_the_file_cfg_for_test_only_modules() {
    let root = tempfile::tempdir().expect("fresh checkout");
    std::fs::create_dir(root.path().join("src")).expect("source directory");
    std::fs::create_dir(root.path().join("crates")).expect("crates directory");
    let command = r#"fn run() { std::process::Command::new("true"); }"#;
    for (name, cfg) in [
        ("test_only.rs", "#![cfg(all(test, unix))]"),
        ("mixed.rs", "#![cfg(any(test, unix))]"),
    ] {
        std::fs::write(
            root.path().join("src").join(name),
            format!("{cfg}\n{command}"),
        )
        .expect("fixture module");
    }

    let found = inventory(root.path()).expect("inventory");
    assert_eq!(found.production.len(), 1);
    assert_eq!(
        found.production["src/mixed.rs"]["std.process.Command.new"],
        1
    );
    assert_eq!(found.tests.len(), 1);
    assert_eq!(
        found.tests["src/test_only.rs"]["std.process.Command.new"],
        1
    );
}

/// Regression (effigy#1188): `*_tests.rs` modules and `#[cfg(test)] mod x;`
/// children count as test code, never as production.
#[test]
fn ratchet_classifies_test_modules_by_name_and_declaration() {
    let root = tempfile::tempdir().expect("fresh checkout");
    let command = root.path().join("src/runner/container_command");
    std::fs::create_dir_all(command.join("lifecycle/barge_tests")).expect("module directory");
    std::fs::create_dir_all(root.path().join("crates")).expect("workspace root");
    let files = [
        (
            "src/runner/container_command/lifecycle.rs",
            "#[cfg(test)]\nmod barge_tests;\nmod down;\n#[cfg(test)]\nmod fs_relay_tests;\n",
        ),
        (
            "src/runner/container_command/lifecycle/barge_tests.rs",
            "mod nested;\nfn t() { std::process::Command::new(\"true\").status(); }",
        ),
        (
            "src/runner/container_command/lifecycle/barge_tests/nested.rs",
            "fn n() { let p = \".effigy/runtime\"; std::fs::write(p, \"x\"); }",
        ),
        (
            "src/runner/container_command/lifecycle/fs_relay_tests.rs",
            "fn t() { let p = \".effigy/runtime\"; std::fs::write(p, \"x\"); }",
        ),
        (
            "src/runner/container_command/lifecycle/down.rs",
            "fn down() { let p = \".effigy/runtime\"; std::fs::write(p, \"x\"); }",
        ),
        (
            "src/widget_tests.rs",
            "fn w() { std::process::Command::new(\"true\").output(); }",
        ),
    ];
    for (relative, source) in files {
        let path = root.path().join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(path, source).expect("fixture module");
    }

    let found = inventory(root.path()).expect("inventory");
    assert_eq!(
        found.production.keys().collect::<Vec<_>>(),
        vec!["src/runner/container_command/lifecycle/down.rs"],
        "{found:?}"
    );
    assert_eq!(
        found.tests.keys().collect::<Vec<_>>(),
        vec![
            "src/runner/container_command/lifecycle/barge_tests.rs",
            "src/runner/container_command/lifecycle/barge_tests/nested.rs",
            "src/runner/container_command/lifecycle/fs_relay_tests.rs",
            "src/widget_tests.rs",
        ],
        "{found:?}"
    );
    assert_eq!(
        found.tests["src/runner/container_command/lifecycle/barge_tests.rs"]
            ["std.process.Command.status"],
        1
    );
    assert_eq!(
        found.tests["src/runner/container_command/lifecycle/barge_tests/nested.rs"]
            ["std::fs::write"],
        1
    );
    assert_eq!(
        found.production["src/runner/container_command/lifecycle/down.rs"]["std::fs::write"],
        1
    );
}

/// Regression (effigy#1188 review): a module declared by a `*_tests.rs` file is
/// test code even with no `#[cfg(test)]` declaration anywhere above it.
#[test]
fn ratchet_name_classified_test_files_propagate_to_their_children() {
    let root = tempfile::tempdir().expect("fresh checkout");
    std::fs::create_dir_all(root.path().join("src/widget_tests")).expect("module directory");
    std::fs::create_dir_all(root.path().join("crates")).expect("workspace root");
    let files = [
        (
            "src/widget_tests.rs",
            "mod nested;\nfn t() { std::process::Command::new(\"true\").status(); }",
        ),
        (
            "src/widget_tests/nested.rs",
            "fn n() { let p = \".effigy/runtime\"; std::fs::write(p, \"x\"); }",
        ),
    ];
    for (relative, source) in files {
        std::fs::write(root.path().join(relative), source).expect("fixture module");
    }

    let found = inventory(root.path()).expect("inventory");
    assert!(found.production.is_empty(), "{found:?}");
    assert_eq!(
        found.tests.keys().collect::<Vec<_>>(),
        vec!["src/widget_tests.rs", "src/widget_tests/nested.rs"],
        "{found:?}"
    );
    assert_eq!(
        found.tests["src/widget_tests/nested.rs"]["std::fs::write"],
        1
    );
}

/// Merged proof: ratchet_vault_parameter_paths_cannot_hide_raw_writes,ratchet_accounts_for_external_boundaries_by_name_and_ceiling, ratchet_inventory_refuses_an_external_boundary_above_its_ceiling.
#[test]
fn ratchet_reports_each_command_shape() {
    // ratchet_vault_parameter_paths_cannot_hide_raw_writes

    let root = tempfile::tempdir().expect("fresh checkout");
    for relative in [
        "src/runner/secret_vault.rs",
        "crates/effigy-rhai/src/rhai_secrets.rs",
        "crates/effigy-secrets/src/storage.rs",
    ] {
        let path = root.path().join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(
            path,
            "fn write(vault_path: &std::path::Path) { std::fs::write(vault_path, b\"torn\"); }",
        )
        .expect("source");
    }
    let found = inventory(root.path()).expect("inventory");
    assert_eq!(found.production.len(), 3);
    for counts in found.production.values() {
        assert_eq!(counts["std::fs::write"], 1);
    }
    assert!(found
        .compare(&Inventory {
            schema: 1,
            ..Default::default()
        })
        .is_err());

    // ratchet_accounts_for_external_boundaries_by_name_and_ceiling

    let one = counts(
        "fn write(d: &std::path::Path) { let _ = std::fs::File::create(d.join(\".effigy-marker\")); }",
    );
    assert_eq!(one["std::fs::File::create"], 1);
    assert_eq!(
        enforce_external_ceilings("src/runner/scratch.rs", &one),
        Ok(())
    );

    let two = counts(
        "fn write(d: &std::path::Path) { let _ = std::fs::File::create(d.join(\".effigy-a\")); let _ = std::fs::File::create(d.join(\".effigy-b\")); }",
    );
    assert_eq!(
        enforce_external_ceilings("src/runner/scratch.rs", &two),
        Err(
            "src/runner/scratch.rs: std::fs::File::create exceeds its accounted ceiling (2 > 1)"
                .into()
        )
    );

    // A construct the boundary does not account for fails by name, so a new
    // raw write cannot ride in on the existing allowance.
    let unlisted =
        counts("fn w(d: &std::path::Path) { std::fs::write(d.join(\".effigy-x\"), b\"x\"); }");
    assert!(
        enforce_external_ceilings("src/runner/scratch.rs", &unlisted)
            .unwrap_err()
            .contains("not an accounted external boundary")
    );

    // Files outside the table are unaffected.
    assert_eq!(
        enforce_external_ceilings("src/runner/other.rs", &two),
        Ok(())
    );

    // ratchet_inventory_refuses_an_external_boundary_above_its_ceiling

    let root = tempfile::tempdir().expect("fresh checkout");
    std::fs::create_dir_all(root.path().join("crates")).expect("workspace root");
    let path = root.path().join("src/runner/scratch.rs");
    std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
    std::fs::write(
        &path,
        "fn write(d: &std::path::Path) { let _ = std::fs::File::create(d.join(\".effigy-a\")); let _ = std::fs::File::create(d.join(\".effigy-b\")); }",
    )
    .expect("source");
    let error = inventory(root.path()).expect_err("two raw writes exceed the ceiling");
    assert!(error.contains("exceeds its accounted ceiling"), "{error}");
}
