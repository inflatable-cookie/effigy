use std::path::PathBuf;

use crate::{Command, SkillArgs, SkillStdioMode, SkillSubcommand, TaskInvocation};

fn skill_run(
    path: Option<&str>,
    stdio: SkillStdioMode,
    name: &str,
    args: &[&str],
    repo: Option<&str>,
    output_json: bool,
) -> Command {
    Command::Skill(SkillArgs {
        subcommand: SkillSubcommand::Run {
            path: path.map(PathBuf::from),
            stdio,
            task: TaskInvocation {
                options: None,
                name: name.into(),
                args: args.iter().map(|arg| (*arg).into()).collect(),
            },
            repo_override: repo.map(PathBuf::from),
        },
        output_json,
    })
}

#[test]
fn skill_argv_parses() {
    let cases: &[(&[&str], Command)] = &[
        (
            &["skill", "tasks", "--path", "/opt/skills/example", "--json"],
            Command::Skill(SkillArgs {
                subcommand: SkillSubcommand::Tasks {
                    path: "/opt/skills/example".into(),
                },
                output_json: true,
            }),
        ),
        (
            &[
                "skill",
                "run",
                "--path",
                "/opt/skills/example/effigy.toml",
                "example/check",
                "--repo",
                "/work/consumer",
                "--json",
                "--",
                "--repo",
                "literal-task-arg",
            ],
            skill_run(
                Some("/opt/skills/example/effigy.toml"),
                SkillStdioMode::Default,
                "example/check",
                &["--", "--repo", "literal-task-arg"],
                Some("/work/consumer"),
                true,
            ),
        ),
        (
            &["skill", "run", "northstar/check-links"],
            skill_run(
                None,
                SkillStdioMode::Default,
                "northstar/check-links",
                &[],
                None,
                false,
            ),
        ),
        (
            &[
                "skill",
                "run",
                "northstar/check-links",
                "--stdio",
                "passthrough",
            ],
            skill_run(
                None,
                SkillStdioMode::Passthrough,
                "northstar/check-links",
                &[],
                None,
                false,
            ),
        ),
    ];
    super::assert_rows(cases);
}

#[test]
fn skill_argv_refuses() {
    super::assert_err_contains(&[
        (&["skill", "run", "identity"], &["qualified"]),
        (&["skill", "tasks"], &["requires --path"]),
        (
            &["skill", "run", "--path", "/opt/skills/example"],
            &["requires a task selector"],
        ),
        (
            &["skill", "run", "northstar/check-links", "--stdio", "raw"],
            &["passthrough"],
        ),
        (
            &[
                "skill",
                "run",
                "northstar/check-links",
                "--stdio",
                "passthrough",
                "--json",
            ],
            &["incompatible"],
        ),
        (
            &[
                "--json",
                "skill",
                "run",
                "northstar/check-links",
                "--stdio",
                "passthrough",
            ],
            &["incompatible"],
        ),
    ]);
    for selector in ["northstar/", "/hook", "../escape/hook"] {
        let message = super::parse_err(&["skill", "run", selector]);
        assert!(
            message.contains("qualified") || message.contains("invalid skill"),
            "{selector}: {message}"
        );
    }
}
