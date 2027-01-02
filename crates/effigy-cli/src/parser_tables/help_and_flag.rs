use std::path::PathBuf;
use crate::{
    parse_command, strip_global_json_flag, Command, DoctorArgs, HelpGroup, HelpTopic,
    TaskInvocation, TasksArgs,
};
use crate::builtin_names::BUILTIN_COMMAND_NAMES;
use crate::{GlobalCliOptions, RunsAction, RunsArgs};

fn parse(args: &[&str]) -> Command {
    parse_command(args.iter().map(|arg| (*arg).to_owned())).expect("parse should succeed")
}

fn parse_error(args: &[&str]) -> String {
    parse_command(args.iter().map(|arg| (*arg).to_owned()))
        .expect_err("parse should fail")
        .to_string()
}

#[test]
fn strip_global_json_flag_removes_root_json_before_passthrough_delimiter() {
    let (args, json_mode) = strip_global_json_flag(vec![
        "tasks".to_owned(),
        "--json".to_owned(),
        "--repo".to_owned(),
        "/tmp/repo".to_owned(),
        "--".to_owned(),
        "--json".to_owned(),
    ]);
    assert!(json_mode);
    assert_eq!(
        args,
        vec![
            "tasks".to_owned(),
            "--repo".to_owned(),
            "/tmp/repo".to_owned(),
            "--".to_owned(),
            "--json".to_owned(),
        ]
    );
}
#[test]
fn leading_repo_and_version_argv_parse() {
    let doctor = |repo: &str| {
        Command::Doctor(DoctorArgs {
            repo_override: Some(PathBuf::from(repo)),
            output_json: false,
            fix: false,
            verbose: false,
            deep: false,
            catalog: None,
            all_catalogs: false,
            explain: None,
        })
    };
    let cases: &[(&[&str], Command)] = &[
        (
            &["--repo", "/tmp/workspace", "doctor"],
            doctor("/tmp/workspace"),
        ),
        (
            &["--repo", "/tmp/global", "doctor", "--repo", "/tmp/local"],
            doctor("/tmp/local"),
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
                all: false,
                repo_override: Some(PathBuf::from("/tmp/workspace")),
                task_name: None,
                resolve_selector: None,
                status_selector: Some("api/dev".to_owned()),
                status_all: false,
                output_json: true,
                pretty_json: true,
                qa: None,
            }),
        ),
        (&["--version"], Command::Version),
        (&["version"], Command::Version),
    ];
    for (args, expected) in cases {
        assert_eq!(
            &parse_command(args.iter().map(|arg| (*arg).to_owned())).expect("parse should succeed"),
            expected,
            "{args:?}"
        );
    }
}

#[test]
fn parse_command_rejects_unknown_global_flag_token() {
    let err = parse_command(vec!["--json-envelope".to_owned()]).expect_err("parse should fail");
    assert_eq!(err.to_string(), "unknown argument: --json-envelope");
}
#[test]
fn parse_command_applies_leading_task_runtime_flags_to_task_selectors() {
    let cmd = parse_command(
        vec![
            "--repo",
            "/tmp/workspace",
            "--verbose-root",
            "--env-schema",
            "config/env.schema.toml",
            "snapshot",
            "--plan",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    assert_eq!(
        cmd,
        Command::Task(TaskInvocation {
            options: Some(GlobalCliOptions {
                repo_override: Some(PathBuf::from("/tmp/workspace")),
                task_verbose_root: true,
                task_env_schema: Some(PathBuf::from("config/env.schema.toml")),
                ..Default::default()
            }),
            name: "snapshot".into(),
            args: vec!["--plan".into()],
        })
    );
}

#[test]
fn parse_command_keeps_task_repo_after_passthrough_delimiter() {
    let cmd = parse_command(
        vec![
            "--repo",
            "/tmp/global",
            "snapshot",
            "--",
            "--repo",
            "/tmp/task",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    assert_eq!(
        cmd,
        Command::Task(TaskInvocation {
            options: Some(GlobalCliOptions {
                repo_override: Some(PathBuf::from("/tmp/global")),
                ..Default::default()
            }),
            name: "snapshot".into(),
            args: vec!["--".into(), "--repo".into(), "/tmp/task".into()],
        })
    );
}

#[test]
fn parse_command_rejects_task_only_global_flags_for_builtin_commands() {
    let err = parse_command(vec!["--verbose-root".to_owned(), "doctor".to_owned()])
        .expect_err("parse should fail");
    assert_eq!(err.to_string(), "unknown argument: --verbose-root");
}

#[test]
fn parse_command_carries_the_run_id_key_only_to_a_selector() {
    let cmd = parse_command(vec![
        "--run-id".to_owned(),
        "ci-1234".to_owned(),
        "--json".to_owned(),
        "heavy-check".to_owned(),
    ])
    .expect("parse selector run key");
    assert_eq!(
        cmd,
        Command::Task(TaskInvocation {
            options: Some(GlobalCliOptions {
                json_mode: true,
                run_id: Some("ci-1234".into()),
                ..Default::default()
            }),
            name: "heavy-check".into(),
            args: Vec::new(),
        })
    );
    let test = parse_command(vec![
        "--run-id".into(),
        "ci-1234".into(),
        "test".into(),
        "--".into(),
        "--no-fail-fast".into(),
    ])
    .expect("built-in test accepts a run key");
    assert_eq!(test, Command::Task(TaskInvocation {
        options: Some(GlobalCliOptions { run_id: Some("ci-1234".into()), ..Default::default() }),
        name: "test".into(), args: vec!["--".into(), "--no-fail-fast".into()],
    }));
    let error = parse_command(vec![
        "--run-id".to_owned(),
        "ci-1234".to_owned(),
        "doctor".to_owned(),
    ])
    .expect_err("a run key names a task run");
    assert!(error.to_string().contains("--run-id"), "{error}");
}

#[test]
fn retired_host_run_request_surfaces_refuse_with_the_replacement() {
    let flag = parse_command(vec![
        "--host-run-request-id".to_owned(),
        "00000000-0000-4000-8000-000000000001".to_owned(),
        "heavy-check".to_owned(),
    ])
    .expect_err("the request flag is retired");
    assert!(flag.to_string().contains("--run-id <key>"), "{flag}");
    let request = parse_command(vec![
        "tasks".to_owned(),
        "request".to_owned(),
        "status".to_owned(),
    ])
    .expect_err("tasks request is retired");
    assert!(
        request.to_string().contains("effigy run status <key>"),
        "{request}"
    );
}

#[test]
fn parse_command_parses_run_control() {
    assert_eq!(
        parse_command(["runs".to_owned(), "--all".to_owned()]).expect("runs"),
        Command::Runs(RunsArgs {
            repo_override: None,
            output_json: false,
            action: RunsAction::List {
                limit: 20,
                all: true
            },
        })
    );
    assert_eq!(
        parse_command(
            [
                "run",
                "logs",
                "ci-1234",
                "--follow",
                "--stdout-offset",
                "10",
                "--stderr-offset",
                "3"
            ]
            .map(str::to_owned)
        )
        .expect("run logs"),
        Command::Runs(RunsArgs {
            repo_override: None,
            output_json: false,
            action: RunsAction::Logs {
                run: "ci-1234".to_owned(),
                follow: true,
                stdout_offset: 10,
                stderr_offset: 3,
            },
        })
    );
    assert_eq!(
        parse_command(["run", "stop", "ci-1234", "--wait-ms", "500"].map(str::to_owned))
            .expect("run stop"),
        Command::Runs(RunsArgs {
            repo_override: None,
            output_json: false,
            action: RunsAction::Stop {
                run: "ci-1234".to_owned(),
                wait_ms: Some(500),
            },
        })
    );
    assert_eq!(
        parse_command(["run", "release", "ci-1234", "--wait-ms", "250"].map(str::to_owned))
            .expect("run release"),
        Command::Runs(RunsArgs {
            repo_override: None,
            output_json: false,
            action: RunsAction::Release {
                run: "ci-1234".to_owned(),
                wait_ms: Some(250),
            },
        })
    );
    assert_eq!(
        parse_command(["run", "acknowledge", "ci-1234", "--json"].map(str::to_owned))
            .expect("run acknowledge"),
        Command::Runs(RunsArgs {
            repo_override: None,
            output_json: true,
            action: RunsAction::Acknowledge {
                run: "ci-1234".to_owned(),
            },
        })
    );
    assert!(parse_command(["run".to_owned(), "status".to_owned()]).is_err());
    assert_eq!(
        parse_command(["run".to_owned()]).expect("bare run"),
        Command::Help(HelpTopic::Runs),
        "bare `run` is the panel, so a root task named `run` stays a valid selector"
    );
    assert_eq!(
        parse_command(["run".to_owned(), "--help".to_owned()]).expect("help"),
        Command::Help(HelpTopic::Runs)
    );
}

#[test]
fn parse_command_allows_leading_repo_on_builtin_help() {
    let cmd = parse_command(vec![
        "--repo".to_owned(),
        "/tmp/workspace".to_owned(),
        "doctor".to_owned(),
        "--help".to_owned(),
    ])
    .expect("parse should succeed");
    assert_eq!(cmd, Command::Help(HelpTopic::Doctor));
}
#[test]
fn parse_graph_is_retired_even_with_help() {
    for args in [
        vec!["graph".to_owned()],
        vec!["graph".to_owned(), "--help".to_owned()],
        vec!["graph".to_owned(), "explore".to_owned(), "x".to_owned()],
    ] {
        let error = parse_command(args).expect_err("retired graph must fail");
        let message = error.to_string();
        assert!(message.contains("was removed in v0.15"), "{message}");
        assert!(message.contains("effigy test --plan"), "{message}");
        assert!(message.contains("CHANGELOG.md"), "{message}");
    }
}
#[test]
fn parse_catalogue_help_alias_falls_back_to_task_routing() {
    // Retired command words whose help is now task-owned keep `--help` in
    // the task args instead of rendering a help panel.
    for word in ["catalogue", "migrate"] {
        let cmd = parse_command(vec![word.to_owned(), "--help".to_owned()])
            .expect("retired word should route as a task selector");
        assert_eq!(
            cmd,
            Command::Task(TaskInvocation {
                options: Some(GlobalCliOptions::default()),
                name: word.to_owned(),
                args: vec!["--help".to_owned()],
            }),
            "`effigy {word} --help` must stay a task selector"
        );
    }
}
#[test]
fn parse_migrate_tasks_word_is_retired_with_guidance() {
    let error = parse_command(vec!["tasks".to_owned(), "migrate".to_owned()])
        .expect_err("tasks migrate is retired");
    assert!(
        error
            .to_string()
            .contains("`effigy tasks migrate` is retired"),
        "{error}"
    );
}

#[test]
fn parse_bare_help_renders_general_help() {
    // No argv at all, the `help` word, its own --help, and the global
    // --help all render the general panel.
    assert_eq!(
        parse_command(Vec::<String>::new()).expect("parse should succeed"),
        Command::Help(HelpTopic::General)
    );
    assert_eq!(parse(&["help"]), Command::Help(HelpTopic::General));
    assert_eq!(
        parse(&["help", "--help"]),
        Command::Help(HelpTopic::General)
    );
    assert_eq!(parse(&["--help"]), Command::Help(HelpTopic::General));
}

#[test]
fn parse_help_group_topics_resolve_to_discovery_panels() {
    for group in HelpGroup::ALL {
        assert_eq!(parse(&["help", group.slug()]), Command::HelpGroup(*group));
    }
}

#[test]
fn parse_help_command_matches_direct_command_help() {
    for (name, topic) in BUILTIN_COMMAND_NAMES
        .iter()
        .filter_map(|entry| entry.help_topic.map(|topic| (entry.name, topic)))
    {
        assert_eq!(
            parse(&["help", name]),
            Command::Help(topic),
            "`effigy help {name}` should render the typed panel"
        );
        assert_eq!(
            parse(&[name, "--help"]),
            Command::Help(topic),
            "`effigy {name} --help` should render the same typed panel"
        );
    }
}

#[test]
fn parse_unknown_help_topic_fails_with_group_and_command_guidance() {
    let message = parse_error(&["help", "not-a-topic"]);
    assert!(
        message.contains("unknown help topic `not-a-topic`"),
        "{message}"
    );
    for group in HelpGroup::ALL {
        assert!(message.contains(group.slug()), "{message}");
    }
    assert!(message.contains("effigy help <group>"), "{message}");
    assert!(message.contains("effigy help <command>"), "{message}");
    for name in ["docs", "config", "scan"] {
        assert!(message.contains(name), "guidance omits `{name}`: {message}");
    }
}

#[test]
fn parse_help_topic_for_builtin_owned_help_mirrors_the_direct_command() {
    for name in ["config", "scan"] {
        let expected = Command::Task(TaskInvocation {
            options: Some(Default::default()),
            name: name.to_owned(),
            args: vec!["--help".to_owned()],
        });
        assert_eq!(parse(&[name, "--help"]), expected);
        assert_eq!(
            parse(&["help", name]),
            expected,
            "`effigy help {name}` must reuse the built-in's own help owner"
        );
    }
}

#[test]
fn parse_help_rejects_more_than_one_topic() {
    let message = parse_error(&["help", "repo", "docs"]);
    assert!(message.contains("accepts one topic"), "{message}");
}

#[test]
fn parse_help_group_words_stay_available_to_task_selectors() {
    for group in HelpGroup::ALL {
        assert_eq!(
            parse(&[group.slug()]),
            Command::Task(TaskInvocation {
                options: Some(GlobalCliOptions::default()),
                name: group.slug().to_owned(),
                args: vec![],
            }),
            "`effigy {}` must keep task routing",
            group.slug()
        );
    }

    assert_eq!(
        parse(&["repo", "docs"]),
        Command::Task(TaskInvocation {
            options: Some(GlobalCliOptions::default()),
            name: "repo".to_owned(),
            args: vec!["docs".to_owned(),],
        })
    );
}
