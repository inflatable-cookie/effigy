//! Which value a run step's `env` entry, `env_file` and catalog reference
//! resolve to, and the refusals for one that resolves to nothing.

use crate::runner::tests::prelude::{
    assert_task_output_equals, fs, run_builtin_err, temp_workspace, write_manifest, RunnerError,
};

/// What the case's task must do: write this text to the marker, or fail with
/// exactly this task-invocation message.
enum Expect {
    Output(&'static str),
    /// `{root}/.cargo/home|{root}/.cargo/target` under the canonical root.
    CargoPaths,
    Error(&'static str),
}

struct Case {
    name: &'static str,
    /// `(path, contents)` under the fixture root. `{capture}` in a manifest
    /// becomes a shell command writing `vars` to the marker.
    files: &'static [(&'static str, &'static str)],
    vars: &'static [&'static str],
    task: &'static str,
    expect: Expect,
}

const ROOT_CATALOG: &str = "[catalog]\nalias = \"root\"\n";

/// A root `api` task whose first step is `env = <step>`, then the capture.
macro_rules! api_task {
    ($prelude:literal, $step:literal) => {
        concat!(
            $prelude,
            "[tasks]\napi = [\n  { env = ",
            $step,
            " },\n  { run = \"{capture}\" }\n]\n"
        )
    };
}

#[test]
fn run_manifest_task_run_array_env_resolution_contract_table() {
    let cases = [
        // Catalog references: `../<dir>/<KEY>` reads the sibling catalog.
        Case {
            name: "relative catalog reference reads the sibling manifest env",
            files: &[
                ("effigy.toml", ROOT_CATALOG),
                (
                    "sub-project1/effigy.toml",
                    "[catalog]\nalias = \"project1\"\n[env]\nMY_VAR = \"my value\"\n",
                ),
                (
                    "sub-project2/effigy.toml",
                    concat!(
                        "[catalog]\nalias = \"project2\"\n",
                        api_task!("", "\"../sub-project1/MY_VAR\"")
                    ),
                ),
            ],
            vars: &["MY_VAR"],
            task: "project2/api",
            expect: Expect::Output("my value"),
        },
        Case {
            name: "relative catalog reference falls back to the sibling dotenv",
            files: &[
                ("effigy.toml", ROOT_CATALOG),
                (
                    "sub-project1/effigy.toml",
                    "[catalog]\nalias = \"project1\"\n",
                ),
                ("sub-project1/.env", "MY_VAR=from-dotenv\n"),
                (
                    "sub-project2/effigy.toml",
                    concat!(
                        "[catalog]\nalias = \"project2\"\n",
                        api_task!("", "\"../sub-project1/MY_VAR\"")
                    ),
                ),
            ],
            vars: &["MY_VAR"],
            task: "project2/api",
            expect: Expect::Output("from-dotenv"),
        },
        Case {
            name: "a missing catalog reference is a stable refusal",
            files: &[
                ("effigy.toml", ROOT_CATALOG),
                (
                    "sub-project1/effigy.toml",
                    "[catalog]\nalias = \"project1\"\n[env]\nMY_VAR = \"my value\"\n",
                ),
                (
                    "sub-project2/effigy.toml",
                    "[catalog]\nalias = \"project2\"\n[tasks]\napi = [\n  { env = \"../sub-project1/MISSING_VAR\" },\n  { run = \"printf unreachable\" }\n]\n",
                ),
            ],
            vars: &[],
            task: "project2/api",
            expect: Expect::Error(
                "task `api` run step references unknown env entry `../sub-project1/MISSING_VAR`",
            ),
        },
        // A named value falls back through the manifest, `.env` and the schema.
        Case {
            name: "a named value falls back to dotenv",
            files: &[
                ("effigy.toml", api_task!("", "\"DATABASE_URL\"")),
                (
                    ".env",
                    "DATABASE_URL=postgres://postgres:postgres@localhost:5432/acowtancy\n",
                ),
            ],
            vars: &["DATABASE_URL"],
            task: "api",
            expect: Expect::Output("postgres://postgres:postgres@localhost:5432/acowtancy"),
        },
        Case {
            name: "the manifest value beats dotenv",
            files: &[
                (
                    "effigy.toml",
                    api_task!("[env]\nDATABASE_URL = \"postgres://from-manifest\"\n\n", "\"DATABASE_URL\""),
                ),
                (".env", "DATABASE_URL=postgres://from-dotenv\n"),
            ],
            vars: &["DATABASE_URL"],
            task: "api",
            expect: Expect::Output("postgres://from-manifest"),
        },
        Case {
            name: "a named value falls back to the env schema",
            files: &[
                ("effigy.toml", api_task!("", "\"DATABASE_URL\"")),
                (".env.schema", "DATABASE_URL=postgres://from-env-schema\n"),
            ],
            vars: &["DATABASE_URL"],
            task: "api",
            expect: Expect::Output("postgres://from-env-schema"),
        },
        Case {
            name: "an unknown profile is a stable refusal",
            files: &[(
                "effigy.toml",
                "[tasks.validate]\nrun = [\n  { env = \"missing-profile\" },\n  { run = \"printf unreachable\" }\n]\n",
            )],
            vars: &[],
            task: "validate",
            expect: Expect::Error(
                "task `validate` run step references unknown env entry `missing-profile`",
            ),
        },
        // The three directive shapes that set Cargo's two variables.
        Case {
            name: "a compact env directive sets both variables",
            files: &[(
                "effigy.toml",
                api_task!("", "{ CARGO_HOME = \"{project}/.cargo/home\", CARGO_TARGET_DIR = \"{project}/.cargo/target\" }"),
            )],
            vars: &["CARGO_HOME", "CARGO_TARGET_DIR"],
            task: "api",
            expect: Expect::CargoPaths,
        },
        Case {
            name: "a named env profile sets both variables",
            files: &[(
                "effigy.toml",
                api_task!("[env]\ncargo = [\n  { CARGO_HOME = \"{project}/.cargo/home\" },\n  { CARGO_TARGET_DIR = \"{project}/.cargo/target\" }\n]\n\n", "\"cargo\""),
            )],
            vars: &["CARGO_HOME", "CARGO_TARGET_DIR"],
            task: "api",
            expect: Expect::CargoPaths,
        },
        Case {
            name: "two named value entries set both variables",
            files: &[(
                "effigy.toml",
                "[env]\nCARGO_HOME = \"{project}/.cargo/home\"\nCARGO_TARGET_DIR = \"{project}/.cargo/target\"\n\n[tasks]\napi = [\n  { env = \"CARGO_HOME\" },\n  { env = \"CARGO_TARGET_DIR\" },\n  { run = \"{capture}\" }\n]\n",
            )],
            vars: &["CARGO_HOME", "CARGO_TARGET_DIR"],
            task: "api",
            expect: Expect::CargoPaths,
        },
        // `env_file` on the task and on a step, single and array, and their order.
        Case {
            name: "a task env_file beats the default dotenv",
            files: &[
                ("effigy.toml", TASK_ENV_FILE_DEFAULT),
                (".env", "DATABASE_URL=postgres://from-default\n"),
                (".env.test", "DATABASE_URL=postgres://from-test\n"),
            ],
            vars: &["DATABASE_URL"],
            task: "api",
            expect: Expect::Output("postgres://from-test"),
        },
        Case {
            name: "a step env_file beats the default dotenv",
            files: &[
                ("effigy.toml", STEP_ENV_FILE_DEFAULT),
                (".env", "DATABASE_URL=postgres://from-default\n"),
                (".env.test", "DATABASE_URL=postgres://from-test\n"),
            ],
            vars: &["DATABASE_URL"],
            task: "api",
            expect: Expect::Output("postgres://from-test"),
        },
        Case {
            name: "a step env_file beats the task env_file",
            files: &[
                (
                    "effigy.toml",
                    "[tasks.api]\nenv_file = \".env.test\"\nrun = [\n  { env_file = \".env.local\" },\n  { env = \"DATABASE_URL\" },\n  { run = \"{capture}\" }\n]\n",
                ),
                (".env.test", "DATABASE_URL=postgres://from-test\n"),
                (".env.local", "DATABASE_URL=postgres://from-local\n"),
            ],
            vars: &["DATABASE_URL"],
            task: "api",
            expect: Expect::Output("postgres://from-local"),
        },
        Case {
            name: "an earlier task env_file entry wins",
            files: &[
                (
                    "effigy.toml",
                    "[tasks.api]\nenv_file = [\".env.local\", \".env.test\"]\nrun = [\n  { env = \"DATABASE_URL\" },\n  { run = \"{capture}\" }\n]\n",
                ),
                (".env.test", "DATABASE_URL=postgres://from-test\n"),
                (".env.local", "DATABASE_URL=postgres://from-local\n"),
            ],
            vars: &["DATABASE_URL"],
            task: "api",
            expect: Expect::Output("postgres://from-local"),
        },
        Case {
            name: "an earlier step env_file entry wins",
            files: &[
                (
                    "effigy.toml",
                    "[tasks.api]\nrun = [\n  { env_file = [\".env.local\", \".env.test\"] },\n  { env = \"DATABASE_URL\" },\n  { run = \"{capture}\" }\n]\n",
                ),
                (".env.test", "DATABASE_URL=postgres://from-test\n"),
                (".env.local", "DATABASE_URL=postgres://from-local\n"),
            ],
            vars: &["DATABASE_URL"],
            task: "api",
            expect: Expect::Output("postgres://from-local"),
        },
        Case {
            name: "an empty env_file entry is a stable refusal",
            files: &[(
                "effigy.toml",
                "[tasks.api]\nenv_file = [\".env.test\", \"   \"]\nrun = [\n  { env = \"DATABASE_URL\" },\n  { run = \"printf unreachable\" }\n]\n",
            )],
            vars: &[],
            task: "api",
            expect: Expect::Error("task env_file[1] is invalid: value cannot be empty"),
        },
    ];

    for case in cases {
        let root = temp_workspace("run-array-env-resolution");
        let marker = root.join("capture.out");
        let capture = capture_command(case.vars, &marker);
        for (path, contents) in case.files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("fixture parent")).expect("mkdir fixture");
            write_manifest(&path, &contents.replace("{capture}", &capture));
        }
        match case.expect {
            Expect::Output(expected) => {
                assert_task_output_equals(&root, case.task, &marker, expected);
            }
            Expect::CargoPaths => {
                let canonical = fs::canonicalize(&root).expect("canonicalize root");
                let expected = format!("{0}/.cargo/home|{0}/.cargo/target", canonical.display());
                assert_task_output_equals(&root, case.task, &marker, &expected);
            }
            Expect::Error(message) => match run_builtin_err(root, case.task, &[]) {
                RunnerError::TaskInvocation(actual) => {
                    assert_eq!(actual, message, "{}", case.name);
                }
                other => panic!("{}: unexpected error: {other}", case.name),
            },
        }
    }
}

const TASK_ENV_FILE_DEFAULT: &str = "[tasks.api]\nenv_file = \".env.test\"\nrun = [\n  { env = \"DATABASE_URL\" },\n  { run = \"{capture}\" }\n]\n";
const STEP_ENV_FILE_DEFAULT: &str = "[tasks.api]\nrun = [\n  { env_file = \".env.test\" },\n  { env = \"DATABASE_URL\" },\n  { run = \"{capture}\" }\n]\n";

/// The TOML-escaped shell command that writes the named variables to `marker`.
fn capture_command(vars: &[&str], marker: &std::path::Path) -> String {
    let format = vec!["%s"; vars.len()].join("|");
    let values = vars
        .iter()
        .map(|var| format!("\\\"${var}\\\""))
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "sh -lc 'printf \\\"{format}\\\" {values} > \\\"{}\\\"'",
        marker.display()
    )
}
