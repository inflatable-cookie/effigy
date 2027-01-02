//! Test-runner detection helpers shared across Effigy subsystems.
//!
//! Given a repo root, these helpers detect whether Vitest, cargo-nextest,
//! or `cargo test` should be used as the default test runner, along with
//! evidence strings for operator-facing rendering.

use std::path::Path;

mod js_config;
mod oxide;
mod rust;
mod vitest;

use rust::detect_rust;
use vitest::detect_vitest;

pub use oxide::{route_rust_plan, OxideRouteError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestRunner {
    Vitest,
    CargoNextest,
    CargoTest,
}

impl TestRunner {
    pub fn label(self) -> &'static str {
        match self {
            TestRunner::Vitest => "vitest",
            TestRunner::CargoNextest => "cargo-nextest",
            TestRunner::CargoTest => "cargo-test",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRunnerPlan {
    pub runner: TestRunner,
    pub command: String,
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRunnerCandidate {
    pub runner: TestRunner,
    pub command: String,
    pub available: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestRunnerDetection {
    pub selected: Option<TestRunnerPlan>,
    pub candidates: Vec<TestRunnerCandidate>,
}

pub fn detect_test_runner(repo_root: &Path) -> Option<TestRunnerPlan> {
    detect_test_runner_detailed(repo_root).selected
}

/// Detected runner plans before any route is chosen. Callers that execute a
/// Rust plan route it with [`route_rust_plan`].
pub fn detect_test_runner_plans(repo_root: &Path) -> Vec<TestRunnerPlan> {
    let (vitest_plan, _) = detect_vitest(repo_root);
    let (nextest_plan, _, fallback_plan, _) = detect_rust(repo_root);
    let mut plans = Vec::<TestRunnerPlan>::new();
    if let Some(plan) = vitest_plan {
        plans.push(plan);
    }
    if let Some(plan) = nextest_plan.or(fallback_plan) {
        plans.push(plan);
    }
    plans
}

pub fn detect_test_runner_detailed(repo_root: &Path) -> TestRunnerDetection {
    let (vitest_plan, vitest_candidate) = detect_vitest(repo_root);
    let (nextest_plan, nextest_candidate, fallback_plan, fallback_candidate) =
        detect_rust(repo_root);
    let selected = vitest_plan.or(nextest_plan).or(fallback_plan);
    TestRunnerDetection {
        selected,
        candidates: vec![vitest_candidate, nextest_candidate, fallback_candidate],
    }
}

/// Plan note when Vitest is skipped despite an installed binary.
pub fn vitest_transitive_bin_skip_reason(repo_root: &Path) -> Option<String> {
    let (_, candidate) = detect_vitest(repo_root);
    if candidate.available {
        return None;
    }
    if candidate
        .reason
        .contains("installed `node_modules/.bin/vitest` is not package intent")
    {
        Some(candidate.reason)
    } else {
        None
    }
}

#[cfg(test)]
pub(super) fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::{detect_test_runner, detect_test_runner_detailed, env_lock, TestRunner};

    struct PathGuard {
        original: Option<std::ffi::OsString>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl PathGuard {
        fn set(value: String) -> Self {
            let lock = env_lock();
            let original = std::env::var_os("PATH");
            std::env::set_var("PATH", value);
            Self {
                original,
                _lock: lock,
            }
        }
    }

    impl Drop for PathGuard {
        fn drop(&mut self) {
            match self.original.take() {
                Some(value) => std::env::set_var("PATH", value),
                None => std::env::remove_var("PATH"),
            }
        }
    }

    fn fixture(label: &str) -> effigy_test_support::Fixture {
        effigy_test_support::Fixture::new(&format!("effigy-test-detect-{label}-"))
            .expect("create fixture")
    }

    fn write_nextest_stub(bin_dir: &std::path::Path) {
        fs::create_dir_all(bin_dir).expect("mkdir bin");
        let nextest = bin_dir.join("cargo-nextest");
        fs::write(&nextest, "#!/bin/sh\nexit 0\n").expect("write nextest");
        let mut perms = fs::metadata(&nextest).expect("stat").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&nextest, perms).expect("chmod");
    }

    #[test]
    fn detect_test_runner_selects_nextest_cargo_fallback_and_workspace_members() {
        let root = fixture("rust-selection");
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("write cargo toml");

        let bin_dir = root.path().join("bin");
        write_nextest_stub(&bin_dir);
        let old_path = std::env::var("PATH").unwrap_or_default();
        let _env = PathGuard::set(format!("{}:{old_path}", bin_dir.display()));
        let plan = detect_test_runner(root.path()).expect("nextest plan");
        assert_eq!(plan.runner, TestRunner::CargoNextest);
        assert_eq!(plan.command, "cargo nextest run");

        fs::write(
            root.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/member\"]\n\n[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("write workspace cargo toml");
        let report = detect_test_runner_detailed(root.path());
        let plan = report.selected.expect("workspace plan");
        assert_eq!(plan.runner, TestRunner::CargoNextest);
        assert_eq!(plan.command, "cargo nextest run --workspace");
        assert!(plan
            .evidence
            .iter()
            .any(|line| line.contains("full workspace")));
        assert_eq!(report.candidates[2].command, "cargo test --workspace");
        drop(_env);

        let empty_bin = root.path().join("empty-bin");
        fs::create_dir_all(&empty_bin).expect("mkdir empty");
        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("write cargo toml");
        let _env = PathGuard::set(empty_bin.display().to_string());
        let report = detect_test_runner_detailed(root.path());
        let plan = report.selected.expect("fallback plan");
        assert_eq!(plan.runner, TestRunner::CargoTest);
        assert_eq!(plan.command, "cargo test");
        assert!(plan
            .evidence
            .iter()
            .any(|line| line.contains("falling back to `cargo test`")));
        assert_eq!(report.candidates.len(), 3);
        assert_eq!(report.candidates[0].runner, TestRunner::Vitest);
        assert!(!report.candidates[0].available);
        assert_eq!(report.candidates[1].runner, TestRunner::CargoNextest);
        assert!(!report.candidates[1].available);
        assert_eq!(report.candidates[2].runner, TestRunner::CargoTest);
        assert!(report.candidates[2].available);
    }

    #[test]
    fn detect_test_runner_prefers_vitest_over_rust_unless_binary_is_transitive() {
        let root = fixture("priority");
        let empty_bin = root.path().join("empty-bin");
        fs::create_dir_all(&empty_bin).expect("mkdir empty");
        let _env = PathGuard::set(empty_bin.display().to_string());

        assert!(detect_test_runner(root.path()).is_none());

        fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
        )
        .expect("write cargo toml");
        fs::write(root.path().join("package.json"), r#"{ "name": "app" }"#).expect("write package");
        let local_bin = root.path().join("node_modules/.bin");
        fs::create_dir_all(&local_bin).expect("mkdir local bin");
        fs::write(local_bin.join("vitest"), "#!/bin/sh\nexit 0\n").expect("write vitest");
        let plan = detect_test_runner(root.path()).expect("rust fallback plan");
        assert_eq!(plan.runner, TestRunner::CargoTest);

        fs::write(
            root.path().join("package.json"),
            r#"{ "scripts": { "test": "vitest run" } }"#,
        )
        .expect("write package with vitest script");
        let plan = detect_test_runner(root.path()).expect("vitest plan");
        assert_eq!(plan.runner, TestRunner::Vitest);
        assert_eq!(plan.command, "vitest run");
    }
}
