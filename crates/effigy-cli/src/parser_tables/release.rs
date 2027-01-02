use std::path::PathBuf;

use crate::{Command, ReleaseArgs, ReleaseSubcommand};

fn rel(subcommand: ReleaseSubcommand, repo: Option<&str>, output_json: bool) -> Command {
    Command::Release(ReleaseArgs {
        subcommand,
        repo_override: repo.map(PathBuf::from),
        output_json,
        task_platform: None,
    })
}

fn run(to: Option<&str>, version: Option<&str>, after_failed: Option<&str>) -> ReleaseSubcommand {
    ReleaseSubcommand::Run {
        to: to.map(str::to_owned),
        version_override: version.map(str::to_owned),
        after_failed: after_failed.map(str::to_owned),
        identities: Vec::new(),
    }
}

fn plan(version: Option<&str>) -> ReleaseSubcommand {
    ReleaseSubcommand::Plan {
        version_override: version.map(str::to_owned),
        identities: Vec::new(),
    }
}

#[test]
fn parse_release_argv_parses() {
    use ReleaseSubcommand as Sub;

    super::assert_cmd_rows(&[
        (
            "release status --repo /tmp/repo --check-gates --json",
            rel(
                Sub::Status {
                    check_gates: true,
                    identities: Vec::new(),
                },
                Some("/tmp/repo"),
                true,
            ),
        ),
        (
            "release gates --repo /tmp/repo --json",
            rel(Sub::Gates, Some("/tmp/repo"), true),
        ),
        (
            "release run --repo /tmp/repo --to certify --json",
            rel(run(Some("certify"), None, None), Some("/tmp/repo"), true),
        ),
        (
            "release run --version 0.12.0",
            rel(run(None, Some("0.12.0"), None), None, false),
        ),
        (
            "release run --to prepare --version 0.12.0 --json",
            rel(run(Some("prepare"), Some("0.12.0"), None), None, true),
        ),
        (
            "release run --version 0.18.0 --to certify",
            rel(run(Some("certify"), Some("0.18.0"), None), None, false),
        ),
        (
            "release run --after-failed failed-run --version 0.18.3 --to certify",
            rel(
                run(Some("certify"), Some("0.18.3"), Some("failed-run")),
                None,
                false,
            ),
        ),
        (
            "release --plan --repo /tmp/repo --json",
            rel(plan(None), Some("/tmp/repo"), true),
        ),
        (
            "release --plan --version 0.2.8 --json",
            rel(plan(Some("0.2.8")), None, true),
        ),
        ("release --dry-run --json", rel(plan(None), None, true)),
        (
            "release resume run-abc",
            rel(
                Sub::ResumeRun {
                    run: "run-abc".into(),
                },
                None,
                false,
            ),
        ),
        (
            "release approve run-abc",
            rel(
                Sub::Approve {
                    run: "run-abc".into(),
                },
                None,
                false,
            ),
        ),
        (
            "release decide run-abc --published",
            rel(
                Sub::Decide {
                    run: "run-abc".into(),
                    published: true,
                },
                None,
                false,
            ),
        ),
        (
            "release decide run-abc --not-published",
            rel(
                Sub::Decide {
                    run: "run-abc".into(),
                    published: false,
                },
                None,
                false,
            ),
        ),
        (
            "release decision run-abc --published",
            rel(
                Sub::Decide {
                    run: "run-abc".into(),
                    published: true,
                },
                None,
                false,
            ),
        ),
        (
            "release receipt",
            rel(Sub::Receipt { run: None }, None, false),
        ),
        (
            "release abort",
            rel(
                Sub::Abort {
                    run: None,
                    yes: false,
                },
                None,
                false,
            ),
        ),
        (
            "release abort run-abc --yes --json",
            rel(
                Sub::Abort {
                    run: Some("run-abc".into()),
                    yes: true,
                },
                None,
                true,
            ),
        ),
        (
            "release settle run-id --json",
            rel(
                Sub::Settle {
                    run: "run-id".into(),
                },
                None,
                true,
            ),
        ),
    ]);
}

#[test]
fn parse_release_argv_refuses() {
    const AFTER_FAILED_NEEDS_BOTH: &str =
        "`release run --after-failed` requires `--version <patch>` and `--to <stage>` (at most certify)";
    super::assert_cmd_err_eq(&[
        ("release run --after-failed", "--after-failed requires a value"),
        (
            "release run --after-failed run-id --to certify",
            AFTER_FAILED_NEEDS_BOTH,
        ),
        (
            "release run --after-failed run-id --version 0.18.3",
            AFTER_FAILED_NEEDS_BOTH,
        ),
        (
            "release run --after-failed run-id --after-failed other",
            "`release run` takes one `--after-failed <run>`",
        ),
        (
            "release resume",
            "`effigy release resume` needs the release Run id to continue, for example `effigy release resume <run>`; `effigy release status` shows the active Run. The pre-v0.15 prepared-state resume is retired with `release prepare` (contract 054 §5)",
        ),
        (
            "release resume --allow-stale",
            "unknown argument: --allow-stale",
        ),
        (
            "release decide run-abc",
            "`effigy release decide` needs `--published` or `--not-published`: the operator records whether the candidate reached the destination before the Run continues",
        ),
        (
            "release abort one two",
            "`effigy release abort` takes at most one release Run id",
        ),
        ("release abort --force", "unknown argument: --force"),
        ("release settle", "`release settle` needs a Run id"),
        ("release settle one two", "`release settle` takes one Run id"),
    ]);
}
