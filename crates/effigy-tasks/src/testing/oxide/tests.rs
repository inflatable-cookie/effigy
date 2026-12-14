use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::{route_rust_plan, ESCAPE_COMMAND, ESCAPE_ENV};
use crate::testing::{TestRunner, TestRunnerPlan};

/// Detected suites read process-wide state (PATH and the escape knob); every
/// test that changes it holds this lock.
fn test_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Restores the environment the test found.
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

fn fixture(name: &str) -> effigy_test_support::Fixture {
    effigy_test_support::Fixture::new(&format!("effigy-oxide-route-{name}-"))
        .expect("create fixture")
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).expect("write executable");
    let mut permissions = fs::metadata(path).expect("stat").permissions();
    use std::os::unix::fs::PermissionsExt;
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("chmod");
}

/// A stub `oxide` whose `pool describe --json` behaves as `pool_body` says.
fn fake_oxide(root: &Path, pool_body: &str) -> PathBuf {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("mkdir bin");
    write_executable(
        &bin.join("oxide"),
        &format!(
            "#!/bin/sh\nif [ \"$1 $2\" = \"pool describe\" ]; then\n{pool_body}\nfi\necho \"oxide: unexpected arguments $*\" >&2\nexit 64\n"
        ),
    );
    bin
}

fn with_path(bin: &Path, extra: &[(&'static str, Option<&'static str>)]) -> EnvGuard {
    let prior = std::env::var("PATH").unwrap_or_default();
    let mut entries = vec![("PATH", Some(format!("{}:{prior}", bin.display())))];
    entries.extend(
        extra
            .iter()
            .map(|(key, value)| (*key, value.map(str::to_owned))),
    );
    EnvGuard::set_many(&entries)
}

fn plan(runner: TestRunner, command: &str) -> TestRunnerPlan {
    TestRunnerPlan {
        runner,
        command: command.to_owned(),
        evidence: vec!["found `Cargo.toml`".to_owned()],
    }
}

const SCHEMA_OK: &str = "  printf '%s\\n' '{\"schema\":\"oxide.pool.describe/1\"}'\n  exit 0";

/// With a usable `oxide`, both Rust suite runners lease a slot through it:
/// nextest keeps its arguments and the plain `cargo test` fallback maps to
/// `oxide test`.
#[test]
fn oxide_route_leases_rust_suites_when_pool_describe_reports_the_schema() {
    for (name, runner, command, routed_command) in [
        (
            "nextest",
            TestRunner::CargoNextest,
            "cargo nextest run --workspace",
            "oxide nextest run --workspace",
        ),
        (
            "cargo-test",
            TestRunner::CargoTest,
            "cargo test",
            "oxide test",
        ),
    ] {
        let workspace = fixture(name);
        let bin = fake_oxide(workspace.path(), SCHEMA_OK);
        let _env = with_path(&bin, &[(ESCAPE_ENV, None)]);

        let routed = route_rust_plan(plan(runner, command)).expect("route");
        assert_eq!(routed.command, routed_command, "{name}");
        assert!(
            routed.evidence[0].contains("oxide.pool.describe/1"),
            "{name}: {:?}",
            routed.evidence
        );
    }
}

#[test]
fn oxide_route_keeps_plain_cargo_without_oxide_on_path() {
    let workspace = fixture("no-oxide");
    let empty = workspace.path().join("empty-bin");
    fs::create_dir_all(&empty).expect("mkdir empty bin");
    // Only the empty fixture directory: the host's real `oxide` must not leak
    // into this route.
    let _env = EnvGuard::set_many(&[
        ("PATH", Some(empty.display().to_string())),
        (ESCAPE_ENV, None),
    ]);

    let routed =
        route_rust_plan(plan(TestRunner::CargoNextest, "cargo nextest run")).expect("route");

    assert_eq!(routed.command, "cargo nextest run");
    assert!(
        routed.evidence[0].contains("no `oxide` on PATH"),
        "{:?}",
        routed.evidence
    );
}

#[test]
fn oxide_route_honours_the_plain_cargo_escape() {
    let workspace = fixture("escape");
    let bin = fake_oxide(workspace.path(), SCHEMA_OK);
    let _env = with_path(&bin, &[(ESCAPE_ENV, Some("cargo"))]);

    let routed =
        route_rust_plan(plan(TestRunner::CargoNextest, "cargo nextest run")).expect("route");

    assert_eq!(routed.command, "cargo nextest run");
    assert!(
        routed.evidence[0].contains(ESCAPE_COMMAND),
        "{:?}",
        routed.evidence
    );
}

#[test]
fn oxide_route_fails_loudly_when_pool_describe_is_unusable() {
    for (name, body, expected) in [
        (
            "pool-failure",
            "  printf '%s\\n' 'oxide: unknown_accounting: the pool ledger is unreadable' >&2\n  exit 1",
            "unknown_accounting",
        ),
        (
            "unknown-schema",
            "  printf '%s\\n' '{\"schema\":\"oxide.pool.describe/9\"}'\n  exit 0",
            "oxide.pool.describe/9",
        ),
        (
            "invalid-escape",
            "  printf '%s\\n' '{\"schema\":\"oxide.pool.describe/1\"}'\n  exit 0",
            "must be `oxide` or `cargo`",
        ),
    ] {
        let workspace = fixture(name);
        let bin = fake_oxide(workspace.path(), body);
        let escape = if name == "invalid-escape" { Some("bogus") } else { None };
        let _env = with_path(&bin, &[(ESCAPE_ENV, escape)]);

        let error = route_rust_plan(plan(TestRunner::CargoNextest, "cargo nextest run"))
            .expect_err("an unusable oxide must not fall back silently");

        let message = error.to_string();
        assert!(message.contains(expected), "{message}");
        assert!(message.contains(ESCAPE_COMMAND), "{message}");
    }
}

#[test]
fn oxide_route_leaves_vitest_alone() {
    let workspace = fixture("vitest");
    let bin = fake_oxide(workspace.path(), SCHEMA_OK);
    let _env = with_path(&bin, &[(ESCAPE_ENV, None)]);

    let routed = route_rust_plan(plan(TestRunner::Vitest, "vitest run")).expect("route");

    assert_eq!(routed.command, "vitest run");
    assert_eq!(routed.evidence, vec!["found `Cargo.toml`".to_owned()]);
}

#[test]
fn oxide_probe_cache_tracks_binary_pool_escape_and_bad_entries() {
    use super::{cache, detect_route, Route};
    let workspace = fixture("cache");
    let count = workspace.path().join("calls");
    let body = format!("  echo x >> '{}';\n{SCHEMA_OK}", count.display());
    let bin = fake_oxide(workspace.path(), &body);
    let cache_home = workspace.path().join("cache");
    let _env = EnvGuard::set_many(&[
        ("PATH", Some(bin.display().to_string())),
        ("XDG_CACHE_HOME", Some(cache_home.display().to_string())),
        ("OXIDE_POOL", Some("first".into())),
        (ESCAPE_ENV, None),
    ]);
    let calls = || {
        fs::read_to_string(&count)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert_eq!(calls(), 1, "warm proof avoids a subprocess");

    fake_oxide(workspace.path(), &format!("{body}\n# changed size"));
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert_eq!(calls(), 2, "binary change invalidates proof");
    std::env::set_var("OXIDE_POOL", "second");
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert_eq!(calls(), 3, "pool change invalidates proof");
    std::env::set_var(ESCAPE_ENV, "cargo");
    assert!(matches!(detect_route(), Ok(Route::Cargo { .. })));
    assert_eq!(calls(), 3, "escape bypasses the cache and probe");
    std::env::remove_var(ESCAPE_ENV);
    let cache_file = cache_home.join("effigy/oxide-pool-probe-v1.json");
    fs::write(&cache_file, "invalid json").unwrap();
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert_eq!(calls(), 4, "corrupt proof triggers a live probe");
    fs::remove_file(&cache_file).unwrap();
    fs::create_dir(&cache_file).unwrap();
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert_eq!(calls(), 5, "unreadable proof triggers a live probe");
    fs::remove_dir(&cache_file).unwrap();
    fake_oxide(
        workspace.path(),
        &format!("  echo x >> '{}'; exit 1", count.display()),
    );
    assert!(detect_route().is_err());
    assert!(detect_route().is_err());
    assert_eq!(calls(), 7, "failed probes are never cached");
    assert!(!cache::hit(&cache::key(&bin.join("oxide")).unwrap()));

    fs::create_dir(workspace.path().join(".git")).unwrap();
    fake_oxide(workspace.path(), &body);
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert_eq!(
        calls(),
        9,
        "a cache directory inside a checkout is never used"
    );
    assert!(!cache_file.exists());
}

#[test]
fn oxide_probe_cache_uses_executable_first_match_with_multiple_oxide_candidates() {
    use super::{detect_route, Route};

    let workspace = fixture("multi-oxide-executable-first");
    let first_calls = workspace.path().join("first-calls");
    let second_calls = workspace.path().join("second-calls");
    let first_bin = fake_oxide(
        workspace.path(),
        &format!("  echo x >> '{}';\n{SCHEMA_OK}", first_calls.display()),
    );
    let second_root = workspace.path().join("second");
    fs::create_dir_all(&second_root).unwrap();
    let second_bin = fake_oxide(
        &second_root,
        &format!("  echo x >> '{}';\n{SCHEMA_OK}", second_calls.display()),
    );
    let cache_home = workspace.path().join("cache");
    let _env = EnvGuard::set_many(&[
        (
            "PATH",
            Some(format!("{}:{}", first_bin.display(), second_bin.display())),
        ),
        ("XDG_CACHE_HOME", Some(cache_home.display().to_string())),
        ("OXIDE_POOL", Some("multi-oxide".into())),
        (ESCAPE_ENV, None),
    ]);

    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert_eq!(fs::read_to_string(first_calls).unwrap().lines().count(), 1);
    assert!(!second_calls.exists(), "the first PATH candidate runs");
}

#[test]
fn oxide_probe_cache_does_not_cache_non_executable_first_match() {
    use super::{detect_route, Route};

    let workspace = fixture("multi-oxide-non-executable-first");
    let first_bin = workspace.path().join("first-bin");
    fs::create_dir_all(&first_bin).unwrap();
    let first_oxide = first_bin.join("oxide");
    fs::write(&first_oxide, "#!/bin/sh\nexit 99\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&first_oxide, fs::Permissions::from_mode(0o644)).unwrap();
    }

    let second_calls = workspace.path().join("second-calls");
    let second_root = workspace.path().join("second");
    fs::create_dir_all(&second_root).unwrap();
    let second_bin = fake_oxide(
        &second_root,
        &format!("  echo x >> '{}';\n{SCHEMA_OK}", second_calls.display()),
    );
    let cache_home = workspace.path().join("cache");
    let _env = EnvGuard::set_many(&[
        (
            "PATH",
            Some(format!("{}:{}", first_bin.display(), second_bin.display())),
        ),
        ("XDG_CACHE_HOME", Some(cache_home.display().to_string())),
        ("OXIDE_POOL", Some("multi-oxide".into())),
        (ESCAPE_ENV, None),
    ]);

    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert!(matches!(detect_route(), Ok(Route::Oxide { .. })));
    assert_eq!(fs::read_to_string(second_calls).unwrap().lines().count(), 2);
    assert!(
        !cache_home.join("effigy/oxide-pool-probe-v1.json").exists(),
        "ambiguous PATH candidates must not leave a cached proof"
    );
}
