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
    super::assert_cmd_rows(&[
        (
            "skill tasks --path /opt/skills/example --json",
            Command::Skill(SkillArgs {
                subcommand: SkillSubcommand::Tasks {
                    path: "/opt/skills/example".into(),
                },
                output_json: true,
            }),
        ),
        (
            "skill run --path /opt/skills/example/effigy.toml example/check --repo /work/consumer --json -- --repo literal-task-arg",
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
            "skill run northstar/check-links",
            skill_run(None, SkillStdioMode::Default, "northstar/check-links", &[], None, false),
        ),
        (
            "skill run northstar/check-links --stdio passthrough",
            skill_run(None, SkillStdioMode::Passthrough, "northstar/check-links", &[], None, false),
        ),
    ]);
}

#[test]
fn skill_argv_refuses() {
    const JSON_PASSTHROUGH_CONFLICT: &str = "`--json` and `--stdio passthrough` are incompatible: JSON mode lets Effigy own a versioned envelope while passthrough lets the task own raw stdio; choose one";
    super::assert_cmd_err_eq(&[
        (
            "skill run identity",
            "`effigy skill run identity` needs `--path <SKILL_DIR|EFFIGY_TOML>` or a qualified `<skill>/<task>` selector naming an installed agent skill",
        ),
        (
            "skill tasks",
            "`effigy skill tasks` requires --path <SKILL_DIR|EFFIGY_TOML>",
        ),
        (
            "skill run --path /opt/skills/example",
            "`effigy skill run` requires a task selector",
        ),
        (
            "skill run northstar/check-links --stdio raw",
            "--stdio value `raw` is invalid (expected `passthrough`)",
        ),
        (
            "skill run northstar/check-links --stdio passthrough --json",
            JSON_PASSTHROUGH_CONFLICT,
        ),
        (
            "--json skill run northstar/check-links --stdio passthrough",
            JSON_PASSTHROUGH_CONFLICT,
        ),
        (
            "skill run northstar/",
            "`effigy skill run northstar/` is not a qualified `<skill>/<task>` selector; name one installed agent skill and its task",
        ),
        (
            "skill run /hook",
            "`effigy skill run /hook` is not a qualified `<skill>/<task>` selector; name one installed agent skill and its task",
        ),
        (
            "skill run ../escape/hook",
            "`effigy skill run ../escape/hook` names an invalid skill segment `..`; use one plain installed agent skill directory name",
        ),
    ]);
}
