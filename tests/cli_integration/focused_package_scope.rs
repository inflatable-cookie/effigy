//! `test:focused` package scope (#1306). `scripts/focused-package-scope.sh`
//! refuses a `package()` filter that names a package its run does not build,
//! before anything builds, and passes explicit scopes and ordinary filters
//! through unchanged. Each fixture wraps a recorder that writes the arguments it
//! receives, so a pass proves both the selection and the verbatim pass-through.

#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

const GUARD: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/scripts/focused-package-scope.sh"
);

/// True when `stderr` names `-p <name>` as a whole token, so `-p effigy` does
/// not match `-p effigy-containers`.
fn names_package_flag(stderr: &str, name: &str) -> bool {
    stderr
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(2)
        .any(|pair| pair[0] == "-p" && pair[1] == name)
}

struct Recorder {
    _dir: tempfile::TempDir,
    record: PathBuf,
    argv: PathBuf,
}

impl Recorder {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record.sh");
        let argv = dir.path().join("argv");
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", argv.display());
        fs::write(&record, script).unwrap();
        Self {
            _dir: dir,
            record,
            argv,
        }
    }

    /// Runs the guard in front of the recorder, as `test:focused` does in front
    /// of its nextest command.
    fn run(&self, args: &[&str]) -> Output {
        Command::new("sh")
            .arg(GUARD)
            .arg("sh")
            .arg(&self.record)
            .args(args)
            .output()
            .unwrap()
    }

    /// The wrapped command ran and received exactly `args`.
    fn assert_runs(&self, args: &[&str]) {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "guard refused {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let received = fs::read_to_string(&self.argv).unwrap();
        let expected: String = args.iter().map(|arg| format!("{arg}\n")).collect();
        assert_eq!(received, expected, "arguments for {args:?}");
    }

    /// The guard refused before the wrapped command ran, and its message names
    /// each package that needs a `-p` (and never a package already scoped).
    fn assert_refused(&self, args: &[&str], needs: &[&str], not_needed: &[&str]) {
        let _ = fs::remove_file(&self.argv);
        let output = self.run(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(!self.argv.exists(), "{args:?} reached the wrapped command");
        for name in needs {
            assert!(
                names_package_flag(&stderr, name),
                "{args:?} should name `-p {name}`: {stderr}"
            );
        }
        for name in not_needed {
            assert!(
                !names_package_flag(&stderr, name),
                "{args:?} should not ask for `-p {name}`: {stderr}"
            );
        }
        assert!(stderr.contains("--workspace"), "{stderr}");
    }
}

#[test]
fn unscoped_single_package_filter_is_refused() {
    Recorder::new().assert_refused(
        &[
            "--locked",
            "--lib",
            "-E",
            "package(effigy-containers) & test(signal_terminated)",
        ],
        &["effigy-containers"],
        &[],
    );
}

#[test]
fn unscoped_union_with_a_root_test_is_refused() {
    Recorder::new().assert_refused(
        &[
            "--lib",
            "-E",
            "package(effigy-containers) | test(secrets_tests::)",
        ],
        &["effigy-containers"],
        &[],
    );
}

#[test]
fn unscoped_attached_and_long_filterset_forms_are_refused() {
    let recorder = Recorder::new();
    recorder.assert_refused(
        &["-Epackage(effigy-containers)"],
        &["effigy-containers"],
        &[],
    );
    recorder.assert_refused(
        &["--filterset=package(effigy-containers)"],
        &["effigy-containers"],
        &[],
    );
}

#[test]
fn explicit_package_scope_runs_the_filter_unchanged() {
    Recorder::new().assert_runs(&[
        "-p",
        "effigy-containers",
        "--lib",
        "-E",
        "package(effigy-containers) & test(signal_terminated)",
    ]);
}

#[test]
fn explicit_scope_in_attached_forms_runs_the_filter() {
    let recorder = Recorder::new();
    recorder.assert_runs(&[
        "-peffigy-containers",
        "--filterset=package(effigy-containers)",
    ]);
    recorder.assert_runs(&[
        "--package=effigy-containers",
        "-E",
        "package(effigy-containers)",
    ]);
}

#[test]
fn mixed_union_needs_a_scope_for_each_named_package() {
    Recorder::new().assert_refused(
        &[
            "-p",
            "effigy",
            "--lib",
            "-E",
            "package(effigy) | package(effigy-containers)",
        ],
        &["effigy-containers"],
        &["effigy"],
    );
}

#[test]
fn union_with_every_named_package_scoped_runs() {
    Recorder::new().assert_runs(&[
        "-p",
        "effigy",
        "-p",
        "effigy-containers",
        "--lib",
        "-E",
        "package(effigy) | package(effigy-containers) | test(secrets_tests::)",
    ]);
}

#[test]
fn workspace_scope_runs_any_package_filter() {
    Recorder::new().assert_runs(&["--workspace", "--lib", "-E", "package(effigy-containers)"]);
}

#[test]
fn ordinary_filters_run_unchanged() {
    let recorder = Recorder::new();
    recorder.assert_runs(&["--lib", "-E", "test(signal_terminated)"]);
    recorder.assert_runs(&["api"]);
}

#[test]
fn arguments_after_the_separator_are_not_package_scope() {
    Recorder::new().assert_runs(&["--lib", "--", "-E", "package(effigy-containers)"]);
}

#[test]
fn regex_package_filter_needs_workspace() {
    let recorder = Recorder::new();
    recorder.assert_refused(&["-E", "package(/containers/)"], &[], &[]);
    recorder.assert_refused(
        &["-p", "effigy-containers", "-E", "package(/containers/)"],
        &[],
        &[],
    );
    recorder.assert_runs(&["--workspace", "-E", "package(/containers/)"]);
}

#[test]
fn whitespace_between_package_and_its_parenthesis_is_refused() {
    let recorder = Recorder::new();
    recorder.assert_refused(
        &["-E", "package (effigy-containers) | test(secrets_tests::)"],
        &["effigy-containers"],
        &[],
    );
    recorder.assert_refused(
        &["-E", "package\t(effigy-containers) | test(secrets_tests::)"],
        &["effigy-containers"],
        &[],
    );
    recorder.assert_refused(
        &["-E", "package\n(effigy-containers) | test(secrets_tests::)"],
        &["effigy-containers"],
        &[],
    );
    recorder.assert_refused(
        &[
            "-p",
            "effigy",
            "-E",
            "package (effigy) | package (effigy-containers)",
        ],
        &["effigy-containers"],
        &["effigy"],
    );
}

#[test]
fn equals_attached_package_scope_runs_the_filter() {
    Recorder::new().assert_runs(&[
        "-p=effigy-containers",
        "--lib",
        "-E",
        "package(effigy-containers)",
    ]);
}

#[test]
fn a_package_named_twice_is_listed_once_in_the_guidance() {
    let output = Recorder::new().run(&[
        "-E",
        "package(effigy-containers) | package(effigy-containers)",
    ]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let add = stderr
        .lines()
        .find(|line| line.starts_with("Add one -p"))
        .expect("guidance names the -p to add");
    assert_eq!(add.matches("-p effigy-containers").count(), 1, "{add}");
}
