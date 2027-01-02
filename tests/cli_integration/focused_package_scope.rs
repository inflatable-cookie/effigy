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
fn only_scoped_package_filters_reach_nextest() {
    const CONTAINERS: &[&str] = &["effigy-containers"];
    const ROOT: &[&str] = &["effigy"];
    const FILTER: &str = "package(effigy-containers)";
    const INTERSECTION: &str = "package(effigy-containers) & test(signal_terminated)";
    const UNION: &str = "package(effigy) | package(effigy-containers)";
    const REGEX: &str = "package(/containers/)";
    type Refusal = (
        &'static [&'static str],
        &'static [&'static str],
        &'static [&'static str],
    );

    let refused: &[Refusal] = &[
        (&["--locked", "--lib", "-E", INTERSECTION], CONTAINERS, &[]),
        (
            &[
                "--lib",
                "-E",
                "package(effigy-containers) | test(secrets_tests::)",
            ],
            CONTAINERS,
            &[],
        ),
        (&["-Epackage(effigy-containers)"], CONTAINERS, &[]),
        (&["--filterset=package(effigy-containers)"], CONTAINERS, &[]),
        (&["-p", "effigy", "--lib", "-E", UNION], CONTAINERS, ROOT),
        (&["-E", REGEX], &[], &[]),
        (&["-p", "effigy-containers", "-E", REGEX], &[], &[]),
        (
            &["-E", "package (effigy-containers) | test(secrets_tests::)"],
            CONTAINERS,
            &[],
        ),
        (
            &["-E", "package\t(effigy-containers) | test(secrets_tests::)"],
            CONTAINERS,
            &[],
        ),
        (
            &["-E", "package\n(effigy-containers) | test(secrets_tests::)"],
            CONTAINERS,
            &[],
        ),
        (
            &[
                "-p",
                "effigy",
                "-E",
                "package (effigy) | package (effigy-containers)",
            ],
            CONTAINERS,
            ROOT,
        ),
    ];
    for &(args, needs, not_needed) in refused {
        Recorder::new().assert_refused(args, needs, not_needed);
    }

    let allowed: &[&[&str]] = &[
        &["-p", "effigy-containers", "--lib", "-E", INTERSECTION],
        &[
            "-peffigy-containers",
            "--filterset=package(effigy-containers)",
        ],
        &["--package=effigy-containers", "-E", FILTER],
        &[
            "-p",
            "effigy",
            "-p",
            "effigy-containers",
            "--lib",
            "-E",
            "package(effigy) | package(effigy-containers) | test(secrets_tests::)",
        ],
        &["--workspace", "--lib", "-E", FILTER],
        &["--lib", "-E", "test(signal_terminated)"],
        &["api"],
        &["--lib", "--", "-E", FILTER],
        &["--workspace", "-E", REGEX],
        &["-p=effigy-containers", "--lib", "-E", FILTER],
    ];
    for args in allowed {
        Recorder::new().assert_runs(args);
    }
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
