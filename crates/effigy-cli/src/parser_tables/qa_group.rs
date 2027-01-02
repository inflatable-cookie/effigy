use std::path::PathBuf;

use crate::{Command, HelpTopic, TasksArgs, TasksQaCommand};

fn qa(cmd: TasksQaCommand, repo: Option<&str>) -> Command {
    Command::Tasks(TasksArgs {
        repo_override: repo.map(PathBuf::from),
        qa: Some(cmd),
        ..TasksArgs::default()
    })
}

#[test]
fn qa_group_argv_parses() {
    use TasksQaCommand as Qa;

    let cases: &[(&[&str], Command)] = &[
        (
            &[
                "tasks",
                "qa-groups",
                "list",
                "agent",
                "--file",
                "config/qa-groups/2026-10-02-check.toml",
                "--json",
            ],
            qa(
                Qa::GroupsList {
                    filter: Some("agent".into()),
                    file: Some("config/qa-groups/2026-10-02-check.toml".into()),
                    output_json: true,
                    pretty_json: true,
                },
                None,
            ),
        ),
        (
            &[
                "tasks",
                "qa-group",
                "run",
                "agent-cli",
                "--scope",
                "cargo-package:effigy-cli",
                "--scope",
                "path:crates/effigy-cli/src/main.rs",
                "--plan",
                "--json",
                "--repo",
                "/tmp/repo",
            ],
            qa(
                Qa::GroupRun {
                    selector: "agent-cli".into(),
                    file: None,
                    scopes: vec![
                        "cargo-package:effigy-cli".into(),
                        "path:crates/effigy-cli/src/main.rs".into(),
                    ],
                    plan: true,
                    output_json: true,
                },
                Some("/tmp/repo"),
            ),
        ),
        (
            &["tasks", "qa-group", "status", "qa-1-2-3", "--json"],
            qa(
                Qa::GroupStatus {
                    run_id: "qa-1-2-3".into(),
                    output_json: true,
                },
                None,
            ),
        ),
        (
            &["tasks", "qa-group", "logs", "qa-1-2-3", "--follow"],
            qa(
                Qa::GroupLogs {
                    run_id: "qa-1-2-3".into(),
                    follow: true,
                },
                None,
            ),
        ),
        (
            &["tasks", "qa-group", "stop", "qa-1-2-3"],
            qa(
                Qa::GroupStop {
                    run_id: "qa-1-2-3".into(),
                    output_json: false,
                },
                None,
            ),
        ),
        (&["qa-groups"], super::task("qa-groups", &[])),
        (&["qa-group"], super::task("qa-group", &[])),
        (
            &["tasks", "qa-group", "run", "--help"],
            Command::Help(HelpTopic::Tasks),
        ),
    ];
    super::assert_rows(cases);
}

#[test]
fn qa_group_argv_refuses() {
    super::assert_err_contains(&[
        (&["tasks", "qa-groups"], &["supports only `list`"]),
        (
            &["tasks", "qa-group", "run", "--plan"],
            &["requires a group selector"],
        ),
        (
            &["tasks", "qa-group", "prune"],
            &["run, status, logs, and stop"],
        ),
    ]);
}
