use std::path::PathBuf;

use crate::builtin_names::BUILTIN_COMMAND_NAMES;
use crate::{
    strip_global_json_flag, Command, DoctorArgs, GlobalCliOptions, HelpGroup, HelpTopic,
    RunsAction, RunsArgs, TasksArgs,
};

fn runs(action: RunsAction, output_json: bool) -> Command {
    Command::Runs(RunsArgs {
        repo_override: None,
        output_json,
        action,
    })
}

#[test]
fn strip_global_json_flag_removes_root_json_before_passthrough_delimiter() {
    let (args, json_mode) = strip_global_json_flag(
        ["tasks", "--json", "--repo", "/tmp/repo", "--", "--json"]
            .map(str::to_owned)
            .to_vec(),
    );
    assert!(json_mode);
    assert_eq!(args, ["tasks", "--repo", "/tmp/repo", "--", "--json"]);
}

#[test]
fn help_and_flag_argv_parses() {
    let doc = |repo: &str| {
        Command::Doctor(DoctorArgs {
            repo_override: Some(PathBuf::from(repo)),
            ..super::doctor()
        })
    };
    let cases: &[(&[&str], Command)] = &[
        (
            &["--repo", "/tmp/workspace", "doctor"],
            doc("/tmp/workspace"),
        ),
        (
            &["--repo", "/tmp/global", "doctor", "--repo", "/tmp/local"],
            doc("/tmp/local"),
        ),
        (
            &[
                "--repo",
                "/tmp/workspace",
                "--json",
                "tasks",
                "status",
                "api/dev",
            ],
            Command::Tasks(TasksArgs {
                repo_override: Some("/tmp/workspace".into()),
                status_selector: Some("api/dev".into()),
                output_json: true,
                ..TasksArgs::default()
            }),
        ),
        (&["--version"], Command::Version),
        (&["version"], Command::Version),
        (
            &[
                "--repo",
                "/tmp/workspace",
                "--verbose-root",
                "--env-schema",
                "config/env.schema.toml",
                "snapshot",
                "--plan",
            ],
            super::task_with(
                "snapshot",
                &["--plan"],
                GlobalCliOptions {
                    repo_override: Some("/tmp/workspace".into()),
                    task_verbose_root: true,
                    task_env_schema: Some("config/env.schema.toml".into()),
                    ..Default::default()
                },
            ),
        ),
        (
            &[
                "--repo",
                "/tmp/global",
                "snapshot",
                "--",
                "--repo",
                "/tmp/task",
            ],
            super::task_with(
                "snapshot",
                &["--", "--repo", "/tmp/task"],
                GlobalCliOptions {
                    repo_override: Some("/tmp/global".into()),
                    ..Default::default()
                },
            ),
        ),
        (
            &["--run-id", "ci-1234", "--json", "heavy-check"],
            super::task_with(
                "heavy-check",
                &[],
                GlobalCliOptions {
                    json_mode: true,
                    run_id: Some("ci-1234".into()),
                    ..Default::default()
                },
            ),
        ),
        (
            &["--run-id", "ci-1234", "test", "--", "--no-fail-fast"],
            super::task_with(
                "test",
                &["--", "--no-fail-fast"],
                GlobalCliOptions {
                    run_id: Some("ci-1234".into()),
                    ..Default::default()
                },
            ),
        ),
        (
            &["runs", "--all"],
            runs(
                RunsAction::List {
                    limit: 20,
                    all: true,
                },
                false,
            ),
        ),
        (
            &[
                "run",
                "logs",
                "ci-1234",
                "--follow",
                "--stdout-offset",
                "10",
                "--stderr-offset",
                "3",
            ],
            runs(
                RunsAction::Logs {
                    run: "ci-1234".into(),
                    follow: true,
                    stdout_offset: 10,
                    stderr_offset: 3,
                },
                false,
            ),
        ),
        (
            &["run", "stop", "ci-1234", "--wait-ms", "500"],
            runs(
                RunsAction::Stop {
                    run: "ci-1234".into(),
                    wait_ms: Some(500),
                },
                false,
            ),
        ),
        (
            &["run", "release", "ci-1234", "--wait-ms", "250"],
            runs(
                RunsAction::Release {
                    run: "ci-1234".into(),
                    wait_ms: Some(250),
                },
                false,
            ),
        ),
        (
            &["run", "acknowledge", "ci-1234", "--json"],
            runs(
                RunsAction::Acknowledge {
                    run: "ci-1234".into(),
                },
                true,
            ),
        ),
        (&["run"], Command::Help(HelpTopic::Runs)),
        (&["run", "--help"], Command::Help(HelpTopic::Runs)),
        (
            &["--repo", "/tmp/workspace", "doctor", "--help"],
            Command::Help(HelpTopic::Doctor),
        ),
        (
            &["catalogue", "--help"],
            super::task("catalogue", &["--help"]),
        ),
        (&["migrate", "--help"], super::task("migrate", &["--help"])),
        (&[], Command::Help(HelpTopic::General)),
        (&["help"], Command::Help(HelpTopic::General)),
        (&["help", "--help"], Command::Help(HelpTopic::General)),
        (&["--help"], Command::Help(HelpTopic::General)),
        (&["config", "--help"], super::task("config", &["--help"])),
        (&["help", "config"], super::task("config", &["--help"])),
        (&["scan", "--help"], super::task("scan", &["--help"])),
        (&["help", "scan"], super::task("scan", &["--help"])),
        (&["repo", "docs"], super::task("repo", &["docs"])),
    ];
    super::assert_rows(cases);
}

#[test]
fn help_and_flag_dynamic_groups_and_builtins() {
    for group in HelpGroup::ALL {
        assert_eq!(
            super::parse(&["help", group.slug()]),
            Command::HelpGroup(*group)
        );
        assert_eq!(
            super::parse(&[group.slug()]),
            super::task(group.slug(), &[]),
            "`effigy {}` must keep task routing",
            group.slug()
        );
    }
    for (name, topic) in BUILTIN_COMMAND_NAMES
        .iter()
        .filter_map(|entry| entry.help_topic.map(|topic| (entry.name, topic)))
    {
        assert_eq!(super::parse(&["help", name]), Command::Help(topic));
        assert_eq!(super::parse(&[name, "--help"]), Command::Help(topic));
    }
}

#[test]
fn help_and_flag_argv_refuses() {
    super::assert_err_eq(&[
        (&["--json-envelope"], "unknown argument: --json-envelope"),
        (
            &["--verbose-root", "doctor"],
            "unknown argument: --verbose-root",
        ),
    ]);
    super::assert_err_contains(&[
        (&["--run-id", "ci-1234", "doctor"], &["--run-id"]),
        (&["run", "status"], &["run"]),
        (&["help", "repo", "docs"], &["accepts one topic"]),
        (
            &["help", "not-a-topic"],
            &[
                "unknown help topic `not-a-topic`",
                "effigy help <group>",
                "effigy help <command>",
                "docs",
                "config",
                "scan",
            ],
        ),
    ]);
    let unknown_help = super::parse_err(&["help", "not-a-topic"]);
    for group in HelpGroup::ALL {
        assert!(unknown_help.contains(group.slug()), "{unknown_help}");
    }
}
