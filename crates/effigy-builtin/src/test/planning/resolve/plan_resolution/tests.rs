use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::test::planning::apply_cli_platform_override;
use effigy_manifest::{LoadedCatalog, TaskManifest};

use super::resolve_target_test_plans;

/// Detection reads process-wide state (PATH and the plain-Cargo escape), so
/// every test that changes it holds this lock.
fn test_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct EnvGuard {
    original: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: MutexGuard<'static, ()>,
}

impl EnvGuard {
    fn set_many(entries: &[(&'static str, Option<String>)]) -> Self {
        let lock = test_lock();
        let mut original = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            original.push((*key, std::env::var_os(key)));
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        Self {
            original,
            _lock: lock,
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.original.drain(..) {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

fn write_executable(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, body).expect("write executable");
    let mut permissions = fs::metadata(path).expect("stat").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("chmod");
}

/// A Cargo workspace root plus a stub `oxide` and `cargo-nextest`.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    bin: PathBuf,
}

const POOL_OK: &str = "  printf '%s\\n' '{\"schema\":\"oxide.pool.describe/1\"}'\n  exit 0";

fn fixture(name: &str, oxide_body: &str) -> Fixture {
    let dir = tempfile::Builder::new()
        .prefix(&format!("effigy-builtin-oxide-{name}-"))
        .tempdir()
        .expect("create fixture");
    let root = dir.path().join("repo");
    fs::create_dir_all(&root).expect("mkdir repo");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"crate\"]\n",
    )
    .expect("write cargo toml");
    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("mkdir bin");
    write_executable(&bin.join("cargo-nextest"), "#!/bin/sh\nexit 0\n");
    write_executable(
        &bin.join("oxide"),
        &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = \"pool describe\" ]; then\n{oxide_body}\nfi\nexit 64\n"
        ),
    );
    Fixture {
        _dir: dir,
        root,
        bin,
    }
}

fn with_fixture_path(fixture: &Fixture) -> EnvGuard {
    let prior = std::env::var("PATH").unwrap_or_default();
    EnvGuard::set_many(&[
        ("PATH", Some(format!("{}:{prior}", fixture.bin.display()))),
        ("EFFIGY_OXIDE_ESCAPE", None),
    ])
}

#[test]
fn host_target_routes_the_detected_rust_suite_through_oxide() {
    let fixture = fixture("host", POOL_OK);
    let _env = with_fixture_path(&fixture);

    let (plans, _, _, _, _) =
        resolve_target_test_plans(&[], &fixture.root, true, None).expect("test plans");

    assert_eq!(plans[0].command, "oxide nextest run --workspace");
    assert!(
        plans[0]
            .evidence
            .iter()
            .any(|line| line.contains("oxide.pool.describe/1")),
        "{:?}",
        plans[0].evidence
    );
}

#[test]
fn container_target_keeps_the_plain_cargo_route() {
    let fixture = fixture("container", POOL_OK);
    let _env = with_fixture_path(&fixture);

    let (plans, _, _, _, _) =
        resolve_target_test_plans(&[], &fixture.root, false, None).expect("test plans");

    assert_eq!(plans[0].command, "cargo nextest run --workspace");
}

#[test]
fn configured_suite_platform_precedence_is_cli_then_suite_then_task_default_then_local() {
    let root = tempfile::tempdir().expect("fixture");
    let manifest: TaskManifest = toml::from_str(
        r#"
[task_defaults]
platform = "linux"

[test.suites.rust]
run = "printf rust"
platform = "arm64+gpu"

[test.suites.js]
run = "printf js"

[test.suites.local]
run = "printf local"
platform = "local"

[test.suites.host]
run = "printf host"
platform = "host"
"#,
    )
    .expect("manifest");
    let catalog = LoadedCatalog::for_test("fixture", root.path(), manifest, 0);
    let (mut plans, _, _, _, _) =
        resolve_target_test_plans(std::slice::from_ref(&catalog), root.path(), false, None)
            .expect("test plans");
    let platform = |suite: &str| {
        plans
            .iter()
            .find(|plan| plan.suite == suite)
            .expect("suite plan")
            .platform
            .as_str()
    };

    assert_eq!(
        platform("rust"),
        "any-aarch64+gpu",
        "suite override retains needs"
    );
    assert_eq!(platform("js"), "linux-any", "task default applies");
    assert_eq!(platform("local"), "local", "suite can select local");
    assert_eq!(
        platform("host"),
        format!(
            "{}-{}",
            if cfg!(target_os = "macos") {
                "darwin"
            } else {
                std::env::consts::OS
            },
            std::env::consts::ARCH
        ),
        "host resolves to this runner's platform"
    );

    apply_cli_platform_override(&mut plans, Some("darwin-any"));
    assert!(
        plans.iter().all(|plan| plan.platform == "darwin-any"),
        "CLI platform replaces each suite's resolved value: {plans:?}"
    );

    apply_cli_platform_override(&mut plans, Some("linux+label=oxide+display+memory=1024m"));
    assert!(plans
        .iter()
        .all(|plan| plan.platform == "linux-any+display+memory=1g+label=oxide"));

    let no_default =
        toml::from_str::<TaskManifest>("[test.suites.local_default]\nrun = 'printf local'\n")
            .expect("manifest without defaults");
    let catalog = LoadedCatalog::for_test("fixture", root.path(), no_default, 0);
    let (plans, _, _, _, _) =
        resolve_target_test_plans(std::slice::from_ref(&catalog), root.path(), false, None)
            .expect("test plans without defaults");
    assert_eq!(
        plans[0].platform, "local",
        "omitted platform defaults local"
    );
}

#[test]
fn suite_and_step_environments_cannot_override_the_selected_platform() {
    let fixture = fixture("suite-platform-env", POOL_OK);
    let _env = EnvGuard::set_many(&[("OXIDE_PLATFORM", None)]);
    fs::write(
        fixture.root.join(".env.test"),
        "OXIDE_PLATFORM=darwin-aarch64\nREVIEW_UNIQUE_FOO=found\n",
    )
    .expect("write suite env file");
    let manifest: TaskManifest = toml::from_str(
        r#"
[test.suites.rust]
run = "printf run"
platform = "linux"
env_file = ".env.test"
env = "OXIDE_PLATFORM"
setup = [{ run = "printf setup", env = "REVIEW_UNIQUE_FOO" }]
teardown = [{ run = "printf teardown", env = "REVIEW_UNIQUE_FOO" }]

[test.suites.inline]
run = [{ run = "printf run", env = { OXIDE_PLATFORM = "darwin-aarch64", FROM_RUN = "kept" } }]
platform = "linux"
env = { OXIDE_PLATFORM = "darwin-aarch64", FROM_SUITE = "kept" }
setup = [{ run = "printf setup", env = { OXIDE_PLATFORM = "darwin-aarch64", FROM_STEP = "kept" } }]
teardown = [{ run = "printf teardown", env = { OXIDE_PLATFORM = "darwin-aarch64", FROM_STEP = "kept" } }]
"#,
    )
    .expect("manifest");
    let catalog = LoadedCatalog::for_test("fixture", &fixture.root, manifest, 0);
    let (plans, _, _, _, _) =
        resolve_target_test_plans(std::slice::from_ref(&catalog), &fixture.root, false, None)
            .expect("test plans");
    let plan_for = |suite: &str| {
        plans
            .iter()
            .find(|plan| plan.suite == suite)
            .expect("suite plan")
    };
    for suite in ["rust", "inline"] {
        let plan = plan_for(suite);
        assert_eq!(plan.platform, "linux-any", "suite={suite}");
        assert!(!plan.env.contains_key("OXIDE_PLATFORM"), "suite={suite}");
        assert!(
            !plan
                .setup_command
                .as_deref()
                .unwrap_or_default()
                .contains("OXIDE_PLATFORM"),
            "suite={suite}"
        );
        assert!(
            !plan
                .teardown_command
                .as_deref()
                .unwrap_or_default()
                .contains("OXIDE_PLATFORM"),
            "suite={suite}"
        );
    }
    assert_eq!(
        plan_for("inline").env.get("FROM_SUITE").map(String::as_str),
        Some("kept")
    );
    assert!(plan_for("inline")
        .setup_command
        .as_deref()
        .unwrap_or_default()
        .contains("FROM_SUITE=kept"));
    assert!(plan_for("inline").command.contains("FROM_RUN=kept"));
    assert!(!plan_for("inline").command.contains("OXIDE_PLATFORM"));
    assert!(plan_for("rust")
        .setup_command
        .as_deref()
        .unwrap_or_default()
        .contains("REVIEW_UNIQUE_FOO=found"));
    assert!(plan_for("rust")
        .teardown_command
        .as_deref()
        .unwrap_or_default()
        .contains("REVIEW_UNIQUE_FOO=found"));
    for phase in [
        plan_for("inline")
            .setup_command
            .as_deref()
            .unwrap_or_default(),
        plan_for("inline")
            .teardown_command
            .as_deref()
            .unwrap_or_default(),
    ] {
        assert!(phase.contains("FROM_STEP=kept"));
        assert!(!phase.contains("OXIDE_PLATFORM"));
    }

    for cli_platform in ["local", "darwin-any"] {
        let mut overridden = plans.clone();
        apply_cli_platform_override(&mut overridden, Some(cli_platform));
        for plan in &overridden {
            assert_eq!(plan.platform, cli_platform, "suite={}", plan.suite);
            assert!(
                !plan.command.contains("OXIDE_PLATFORM"),
                "suite={}",
                plan.suite
            );
            assert!(
                !plan.env.contains_key("OXIDE_PLATFORM"),
                "suite={}",
                plan.suite
            );
            assert!(
                !plan
                    .setup_command
                    .as_deref()
                    .unwrap_or_default()
                    .contains("OXIDE_PLATFORM"),
                "suite={}",
                plan.suite
            );
            assert!(
                !plan
                    .teardown_command
                    .as_deref()
                    .unwrap_or_default()
                    .contains("OXIDE_PLATFORM"),
                "suite={}",
                plan.suite
            );
        }
    }
}

#[test]
fn remote_cargo_env_preserves_manifest_entries_and_excludes_host_fallbacks() {
    let fixture = fixture("remote-cargo-env", POOL_OK);
    let _env = EnvGuard::set_many(&[
        ("CARGO_HOME", Some("/ambient/host/cargo".to_owned())),
        ("CARGO_TARGET_DIR", Some("/ambient/host/target".to_owned())),
    ]);
    let manifest: TaskManifest = toml::from_str(
        r#"
[env]
CARGO_BUILD_TARGET = "x86_64-unknown-linux-gnu"
CARGO_REGISTRIES_CRATES_IO_PROTOCOL = "sparse"
CARGO_HOME = "{project}/.effigy/cargo-home"

[test.suites.rust]
run = "cargo test"
"#,
    )
    .expect("manifest");
    let catalog = LoadedCatalog::for_test("fixture", &fixture.root, manifest, 0);
    let (_, _, host_cargo_env, remote_cargo_env, _) =
        resolve_target_test_plans(std::slice::from_ref(&catalog), &fixture.root, false, None)
            .expect("plans");

    // Host fallback picks up host ambient CARGO_TARGET_DIR when manifest omits it.
    assert_eq!(
        host_cargo_env.get("CARGO_TARGET_DIR").map(String::as_str),
        Some("/ambient/host/target")
    );
    // Remote cargo_env keeps explicit manifest settings and omits host ambient fallbacks.
    assert_eq!(
        remote_cargo_env
            .get("CARGO_BUILD_TARGET")
            .map(String::as_str),
        Some("x86_64-unknown-linux-gnu")
    );
    assert_eq!(
        remote_cargo_env
            .get("CARGO_REGISTRIES_CRATES_IO_PROTOCOL")
            .map(String::as_str),
        Some("sparse")
    );
    assert_eq!(
        remote_cargo_env.get("CARGO_HOME").map(String::as_str),
        Some("{project}/.effigy/cargo-home")
    );
    assert!(
        !remote_cargo_env.contains_key("CARGO_TARGET_DIR"),
        "host ambient fallback must not enter remote_cargo_env: {remote_cargo_env:?}"
    );
}
