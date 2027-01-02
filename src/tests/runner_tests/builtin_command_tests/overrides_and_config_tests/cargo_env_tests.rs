//! Which environment the built-in `test` hands a suite command: the manifest's
//! Cargo variables where the command is Cargo, the process and `.env` values
//! where the manifest is silent, and a suite's own `env`.

use crate::runner::tests::prelude::{
    assert_output_contains_all, fs, lock_test, plain_cargo_route, read_file_text, run_builtin_ok,
    setup_path_with_probes, temp_workspace, write_multi_suite_cargo_manifest, write_root_manifest,
    EnvGuard,
};
use std::path::Path;

/// Writes `CARGO_HOME|CARGO_TARGET_DIR|TEST_DATABASE_URL|DATABASE_URL`.
const PROBE_SCRIPT: &str = "#!/bin/sh\nprintf \"%s|%s|%s|%s\" \"$CARGO_HOME\" \"$CARGO_TARGET_DIR\" \"$TEST_DATABASE_URL\" \"$DATABASE_URL\" > \"$EFFIGY_TEST_CARGO_ENV_FILE\"\n";
const NOOP_SCRIPT: &str = "#!/bin/sh\nexit 0\n";

/// What one probe field must hold. `Ends` compares the tail, because
/// `{project}` resolves against the fixture's canonical root.
enum Want {
    Any,
    Empty,
    Is(&'static str),
    Ends(&'static str),
    /// Exactly the fixture root joined with this path.
    Under(&'static str),
}

use Want::{Any, Empty, Ends, Is, Under};

struct Case {
    name: &'static str,
    manifest: &'static str,
    /// Contents of `.env`, when the case has one.
    dotenv: Option<&'static str>,
    /// Other files the case writes at the fixture root: `(file, contents)`.
    files: &'static [(&'static str, &'static str)],
    /// The probes put on PATH, by executable name.
    probes: &'static [&'static str],
    /// Process environment set for the run. Cargo's two variables are cleared
    /// first, so only a case that lists them has them.
    process_env: &'static [(&'static str, &'static str)],
    /// The detected-suite fixture: a Cargo package with the plain route.
    detected_cargo_package: bool,
    /// `CARGO_HOME`, `CARGO_TARGET_DIR`, `TEST_DATABASE_URL`, `DATABASE_URL`.
    expect: [Want; 4],
}

const CARGO_SUITE: &str = "[test.suites]\nintegration = \"cargo nextest run --workspace\"\n";
const DOTENV_CARGO: &str =
    "CARGO_HOME=/tmp/effigy-dotenv-home\nCARGO_TARGET_DIR=/tmp/effigy-dotenv-target\n";
const PROCESS_CARGO: &[(&str, &str)] = &[
    ("CARGO_HOME", "/tmp/effigy-process-home"),
    ("CARGO_TARGET_DIR", "/tmp/effigy-process-target"),
];

#[test]
fn run_manifest_task_builtin_test_cargo_env_table() {
    let cases = [
        // Fallbacks when the manifest declares no Cargo variable.
        Case {
            name: "process env fills a missing manifest value",
            manifest: CARGO_SUITE,
            dotenv: None,
            files: &[],
            probes: &["cargo"],
            process_env: PROCESS_CARGO,
            detected_cargo_package: false,
            expect: [
                Is("/tmp/effigy-process-home"),
                Is("/tmp/effigy-process-target"),
                Any,
                Any,
            ],
        },
        Case {
            name: "dotenv fills a missing manifest and process value",
            manifest: CARGO_SUITE,
            dotenv: Some(DOTENV_CARGO),
            files: &[],
            probes: &["cargo"],
            process_env: &[],
            detected_cargo_package: false,
            expect: [
                Is("/tmp/effigy-dotenv-home"),
                Is("/tmp/effigy-dotenv-target"),
                Any,
                Any,
            ],
        },
        Case {
            name: "precedence is manifest, then process, then dotenv",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/manifest-home\"\n\n[test.suites]\nintegration = \"cargo nextest run --workspace\"\n",
            dotenv: Some(DOTENV_CARGO),
            files: &[],
            probes: &["cargo"],
            process_env: PROCESS_CARGO,
            detected_cargo_package: false,
            expect: [
                Ends("/.cache/cargo/manifest-home"),
                Is("/tmp/effigy-process-target"),
                Any,
                Any,
            ],
        },
        // Which commands count as Cargo.
        Case {
            name: "shell-aware match applies to a shell-wrapped command",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/shell-aware-home\"\nCARGO_TARGET_DIR = \"{project}/.cache/cargo/shell-aware-target\"\n\n[test]\ncargo_env_match = \"shell-aware\"\n\n[test.suites]\nintegration = \"sh -c 'cargo nextest run --workspace'\"\n",
            dotenv: None,
            files: &[],
            probes: &["cargo"],
            process_env: &[],
            detected_cargo_package: false,
            expect: [
                Ends("/.cache/cargo/shell-aware-home"),
                Ends("/.cache/cargo/shell-aware-target"),
                Any,
                Any,
            ],
        },
        Case {
            name: "executable-only match skips a prefixed command",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/executable-only-home\"\nCARGO_TARGET_DIR = \"{project}/.cache/cargo/executable-only-target\"\n\n[test]\ncargo_env_match = \"executable-only\"\n\n[test.suites]\nintegration = \"env RUST_BACKTRACE=1 cargo nextest run --workspace\"\n",
            dotenv: None,
            files: &[],
            probes: &["cargo"],
            process_env: &[],
            detected_cargo_package: false,
            expect: [Empty, Empty, Any, Any],
        },
        Case {
            name: "default match skips a shell-wrapped command",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/should-not-apply-home\"\nCARGO_TARGET_DIR = \"{project}/.cache/cargo/should-not-apply-target\"\n\n[test.suites]\nintegration = \"sh -c 'cargo nextest run --workspace'\"\n",
            dotenv: None,
            files: &[],
            probes: &["cargo"],
            process_env: &[],
            detected_cargo_package: false,
            expect: [Empty, Empty, Any, Any],
        },
        Case {
            name: "a non-Cargo binary gets no Cargo variables",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/should-not-apply-home\"\nCARGO_TARGET_DIR = \"{project}/.cache/cargo/should-not-apply-target\"\n\n[test.suites]\nintegration = \"ct nextest run --workspace\"\n",
            dotenv: None,
            files: &[],
            probes: &["ct"],
            process_env: &[],
            detected_cargo_package: false,
            expect: [Empty, Empty, Any, Any],
        },
        Case {
            name: "a configured cargo suite takes the manifest values",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/configured-home\"\nCARGO_TARGET_DIR = \"{project}/.cache/cargo/configured-target\"\n\n[test.suites]\nintegration = \"cargo nextest run --workspace\"\n",
            dotenv: None,
            files: &[],
            probes: &["cargo"],
            process_env: &[],
            detected_cargo_package: false,
            expect: [
                Ends("/.cache/cargo/configured-home"),
                Ends("/.cache/cargo/configured-target"),
                Any,
                Any,
            ],
        },
        Case {
            name: "a prefixed cargo command takes the manifest values",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/prefixed-home\"\nCARGO_TARGET_DIR = \"{project}/.cache/cargo/prefixed-target\"\n\n[test.suites]\nintegration = \"env RUST_BACKTRACE=1 cargo nextest run --workspace\"\n",
            dotenv: None,
            files: &[],
            probes: &["cargo"],
            process_env: &[],
            detected_cargo_package: false,
            expect: [
                Ends("/.cache/cargo/prefixed-home"),
                Ends("/.cache/cargo/prefixed-target"),
                Any,
                Any,
            ],
        },
        Case {
            name: "a cargo-nextest binary takes the manifest values",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/nextest-home\"\nCARGO_TARGET_DIR = \"{project}/.cache/cargo/nextest-target\"\n\n[test.suites]\nintegration = \"cargo-nextest run --workspace\"\n",
            dotenv: None,
            files: &[],
            probes: &["cargo-nextest"],
            process_env: &[],
            detected_cargo_package: false,
            expect: [
                Ends("/.cache/cargo/nextest-home"),
                Ends("/.cache/cargo/nextest-target"),
                Any,
                Any,
            ],
        },
        // Manifest shapes on a detected Cargo suite.
        Case {
            name: "a grouped `cargo` entry applies to a detected suite",
            manifest: "[env]\ncargo = [\n  { CARGO_HOME = \"{project}/.cache/cargo/home\" },\n  { CARGO_TARGET_DIR = \"{repo}/.cache/cargo/target\" }\n]\n",
            dotenv: None,
            files: &[],
            probes: &["cargo", "cargo-nextest"],
            process_env: &[],
            detected_cargo_package: true,
            expect: [
                Ends("/.cache/cargo/home"),
                Ends("/.cache/cargo/target"),
                Any,
                Any,
            ],
        },
        Case {
            name: "a direct key beats a grouped entry",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/direct-home\"\nCARGO_TARGET_DIR = \"{project}/.cache/cargo/direct-target\"\ncargo = [\n  { CARGO_HOME = \"{project}/.cache/cargo/profile-home\" },\n  { CARGO_TARGET_DIR = \"{project}/.cache/cargo/profile-target\" }\n]\n",
            dotenv: None,
            files: &[],
            probes: &["cargo", "cargo-nextest"],
            process_env: &[],
            detected_cargo_package: true,
            expect: [
                Ends("/.cache/cargo/direct-home"),
                Ends("/.cache/cargo/direct-target"),
                Any,
                Any,
            ],
        },
        // A suite's own `env` layers with the manifest's Cargo variables and
        // never replaces the process environment it does not name.
        Case {
            name: "a configured suite env layers with the manifest Cargo env",
            manifest: "[env]\nCARGO_HOME = \"{project}/.cache/cargo/suite-home\"\nCARGO_TARGET_DIR = \"{project}/.cache/cargo/suite-target\"\n\n[test.suites.integration]\nrun = \"cargo nextest run --workspace\"\nenv = { TEST_DATABASE_URL = \"{project}/db/test.sqlite\" }\n",
            dotenv: None,
            files: &[],
            probes: &["cargo"],
            process_env: &[],
            detected_cargo_package: true,
            expect: [
                Ends("/.cache/cargo/suite-home"),
                Ends("/.cache/cargo/suite-target"),
                Ends("/db/test.sqlite"),
                Any,
            ],
        },
        Case {
            name: "a suite env key resolves from its env_file",
            manifest: "[test.suites.managed]\nrun = \"suite-probe\"\nenv = \"TEST_DATABASE_URL\"\nenv_file = \".env.test\"\n",
            dotenv: None,
            files: &[(
                ".env.test",
                "TEST_DATABASE_URL={project}/db/from-dotenv.sqlite\n",
            )],
            probes: &["suite-probe"],
            process_env: &[("DATABASE_URL", "postgres://process-database-url")],
            detected_cargo_package: false,
            expect: [
                Any,
                Any,
                Under("db/from-dotenv.sqlite"),
                Is("postgres://process-database-url"),
            ],
        },
        Case {
            name: "a suite env key resolves from the env schema",
            manifest: "[test.suites.managed]\nrun = \"suite-probe\"\nenv = \"TEST_DATABASE_URL\"\n",
            dotenv: None,
            files: &[(
                ".env.schema",
                "TEST_DATABASE_URL={project}/db/from-env-schema.sqlite\n",
            )],
            probes: &["suite-probe"],
            process_env: &[("DATABASE_URL", "postgres://process-database-url")],
            detected_cargo_package: false,
            expect: [
                Any,
                Any,
                Under("db/from-env-schema.sqlite"),
                Is("postgres://process-database-url"),
            ],
        },
    ];

    for case in cases {
        let _guard = lock_test();
        let _route = case.detected_cargo_package.then(plain_cargo_route);
        let root = temp_workspace("builtin-test-cargo-env");
        write_root_manifest(&root, case.manifest);
        if case.detected_cargo_package {
            write_multi_suite_cargo_manifest(&root);
        }
        if let Some(dotenv) = case.dotenv {
            fs::write(root.join(".env"), dotenv).expect("write .env");
        }
        for (file, contents) in case.files {
            fs::write(root.join(file), contents).expect("write suite env file");
        }
        let marker = root.join("cargo-env.log");
        let probes = case
            .probes
            .iter()
            .map(|name| {
                let script = if *name == "cargo-nextest" && case.detected_cargo_package {
                    NOOP_SCRIPT
                } else {
                    PROBE_SCRIPT
                };
                (*name, script)
            })
            .collect::<Vec<_>>();
        let _path = setup_path_with_probes(&root, &probes, &marker, true);
        let process_env = case
            .process_env
            .iter()
            .map(|(key, value)| (*key, Some((*value).to_owned())))
            .collect::<Vec<_>>();
        let _process = EnvGuard::set_many(&process_env);

        let out = run_builtin_ok(root.clone(), "test", &[]);
        assert_output_contains_all(&out, &["Test Results", "root"]);
        assert_probe(case.name, &root, &marker, &case.expect);
    }
}

fn assert_probe(case: &str, root: &Path, marker: &Path, expect: &[Want; 4]) {
    let rendered = read_file_text(marker);
    let parts = rendered.split('|').collect::<Vec<&str>>();
    assert_eq!(
        parts.len(),
        4,
        "{case}: expected probe format `home|target|test_database_url|database_url`, got {rendered:?}"
    );
    for (index, (want, got)) in expect.iter().zip(&parts).enumerate() {
        let ok = match want {
            Any => true,
            Empty => got.is_empty(),
            Is(value) => got == value,
            Ends(suffix) => got.ends_with(suffix),
            Under(path) => *got == root.join(path).display().to_string(),
        };
        assert!(
            ok,
            "{case}: probe field {index} was {got:?} in {rendered:?}"
        );
    }
}
