use super::harness::{
    write_executable, write_manifest, write_package_json_with_test_script, write_root_manifest,
    EnvGuard,
};
use super::output::assert_output_contains_all;
use super::runtime::{fs, Path, PathBuf, RunnerError};

/// Force the plain-Cargo route for a detected Rust suite.
///
/// Which route a suite takes is a property of the host (`oxide` on PATH),
/// never of the fixture these tests prove. A fixture workspace is disposable
/// and outside any Oxide-managed checkout, so the tests that execute a
/// detected Cargo suite take the documented escape instead of leasing a slot;
/// the routed command itself is proven by `oxide_route_tests`.
pub(in crate::runner::tests) fn plain_cargo_route() -> EnvGuard {
    EnvGuard::set_many(&[("EFFIGY_OXIDE_ESCAPE", Some("cargo".to_owned()))])
}

/// Force the plain-Cargo route and isolate the fixture's Cargo home and outer
/// build variables so detected Rust suites never write to `~/.cargo` or the
/// caller's target/Oxide build directory.
pub(in crate::runner::tests) fn isolated_cargo_route(fixture_root: &Path) -> EnvGuard {
    let mut entries = effigy_test_support::cargo::isolated_env_entries(
        &effigy_test_support::cargo::fixture_cargo_home(fixture_root),
    );
    entries.push(("EFFIGY_OXIDE_ESCAPE", Some("cargo".to_owned())));
    EnvGuard::set_many(&entries)
}

pub(in crate::runner::tests) fn setup_fanout_catalog_repo(root: &Path) -> (PathBuf, PathBuf) {
    let catalog_a = root.join("catalog_a");
    let catalog_b = root.join("catalog_b");
    fs::create_dir_all(&catalog_a).expect("mkdir catalog_a");
    fs::create_dir_all(&catalog_b).expect("mkdir catalog_b");
    write_root_manifest(
        root,
        "[catalog.members]\ncatalog_a = \"catalog_a\"\ncatalog_b = \"catalog_b\"\n\n[tasks.dev]\nrun = \"printf root\"\n",
    );
    write_manifest(
        &catalog_a.join("effigy.toml"),
        "[catalog]\nalias = \"catalog_a\"\n[tasks.ping]\nrun = \"printf ok\"\n",
    );
    write_manifest(
        &catalog_b.join("effigy.toml"),
        "[catalog]\nalias = \"catalog_b\"\n[tasks.ping]\nrun = \"printf ok\"\n",
    );
    write_package_json_with_test_script(&catalog_a);
    write_package_json_with_test_script(&catalog_b);
    (catalog_a, catalog_b)
}

pub(in crate::runner::tests) fn assert_builtin_test_non_zero(
    err: RunnerError,
    expected_failures: Option<Vec<(String, Option<i32>)>>,
    expected_rendered_snippets: &[&str],
    unexpected_rendered_snippets: &[&str],
) {
    match err {
        RunnerError::BuiltinTestNonZero {
            failures, rendered, ..
        } => {
            if let Some(expected) = expected_failures {
                assert_eq!(failures, expected);
            }
            assert_output_contains_all(&rendered, expected_rendered_snippets);
            super::output::assert_output_excludes_all(&rendered, unexpected_rendered_snippets);
        }
        other => panic!("unexpected error: {other}"),
    }
}

pub(in crate::runner::tests) fn setup_path_with_probes(
    root: &Path,
    probe_scripts: &[(&str, &str)],
    marker: &Path,
    clear_cargo_env: bool,
) -> EnvGuard {
    let bin_dir = root.join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    for (name, script) in probe_scripts {
        write_executable(&bin_dir.join(name), script);
    }

    let prior_path = std::env::var("PATH").ok().unwrap_or_default();
    let path = format!("{}:{}", bin_dir.display(), prior_path);

    let mut env_entries = vec![
        ("PATH", Some(path)),
        (
            "EFFIGY_TEST_CARGO_ENV_FILE",
            Some(marker.display().to_string()),
        ),
    ];
    if clear_cargo_env {
        env_entries.push(("CARGO_HOME", None));
        env_entries.push(("CARGO_TARGET_DIR", None));
    }
    EnvGuard::set_many(&env_entries)
}
