use super::prelude::{
    apply_global_json_flag, command_requests_json, parse_command, BootstrapArgs, Command,
    DeployArgs, DeploySubcommand, DoctorArgs, GatewayArgs, GatewaySubcommand, ReleaseArgs,
    ReleaseSubcommand, TaskInvocation, TasksArgs,
};

#[test]
fn apply_global_json_flag_sets_task_json_option_without_mutating_args() {
    let cmd = Command::Task(TaskInvocation {
        options: None,
        name: "tasks".to_owned(),
        args: vec!["--resolve".to_owned(), "catalog-a/api".to_owned()],
    });
    let applied = apply_global_json_flag(cmd, true);
    assert!(command_requests_json(&applied, false));
    match applied {
        Command::Task(task) => {
            assert!(task.options.is_some_and(|options| options.json_mode));
            assert_eq!(
                task.args,
                vec!["--resolve".to_owned(), "catalog-a/api".to_owned()]
            );
        }
        other => panic!("expected task command, got: {other:?}"),
    }
}

#[test]
fn apply_global_json_flag_preserves_config_completion_args_and_sets_json_option() {
    let cmd = Command::Task(TaskInvocation {
        options: None,
        name: "config".to_owned(),
        args: vec![
            "completion".to_owned(),
            "bash".to_owned(),
            "--export".to_owned(),
        ],
    });
    let applied = apply_global_json_flag(cmd, true);
    assert!(command_requests_json(&applied, false));
    match applied {
        Command::Task(task) => {
            assert!(task.options.is_some_and(|options| options.json_mode));
            assert_eq!(
                task.args,
                vec![
                    "completion".to_owned(),
                    "bash".to_owned(),
                    "--export".to_owned(),
                ]
            );
        }
        other => panic!("expected task command, got: {other:?}"),
    }
}

#[test]
fn command_requests_json_checks_task_or_global_mode() {
    let version_cmd = Command::Version;
    let cmd = Command::Task(TaskInvocation {
        options: None,
        name: "tasks".to_owned(),
        args: vec!["--resolve".to_owned(), "catalog-a/api".to_owned()],
    });
    assert!(!command_requests_json(&version_cmd, false));
    assert!(command_requests_json(&version_cmd, true));
    assert!(!command_requests_json(&cmd, false));
    assert!(command_requests_json(&cmd, true));

    let cmd_with_json = Command::Task(TaskInvocation {
        options: None,
        name: "tasks".to_owned(),
        args: vec!["--json".to_owned()],
    });
    assert!(command_requests_json(&cmd_with_json, false));

    let cmd_json_after_delimiter = Command::Task(TaskInvocation {
        options: None,
        name: "snapshot".to_owned(),
        args: vec!["--".to_owned(), "--json".to_owned()],
    });
    assert!(!command_requests_json(&cmd_json_after_delimiter, false));
    assert!(command_requests_json(&cmd_json_after_delimiter, true));

    let cmd_tasks = Command::Tasks(TasksArgs {
        all: false,
        repo_override: None,
        task_name: None,
        resolve_selector: None,
        status_selector: None,
        status_all: false,
        output_json: true,
        pretty_json: true,
        qa: None,
    });
    assert!(command_requests_json(&cmd_tasks, false));

    let cmd_doctor = Command::Doctor(DoctorArgs {
        repo_override: None,
        output_json: true,
        fix: false,
        verbose: false,
        deep: false,
        catalog: None,
        all_catalogs: false,
        explain: None,
    });
    let cmd_gateway = Command::Gateway(GatewayArgs {
        subcommand: GatewaySubcommand::Status,
        private: None,
        output_json: true,
    });
    let cmd_bootstrap = Command::Bootstrap(BootstrapArgs {
        repo_url: Some("git@github.com:inflatable-cookie/effigy.git".to_owned()),
        path: None,
        branch: None,
        no_start: false,
        seed: false,
        no_seed: false,
        ephemeral: false,
        plan: true,
        output_json: true,
    });
    let cmd_release = Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Status {
            check_gates: false,
            identities: Vec::new(),
        },
        repo_override: None,
        output_json: true,
        task_platform: None,
    });
    let cmd_deploy = Command::Deploy(DeployArgs {
        subcommand: DeploySubcommand::Model { env: None },
        repo_override: None,
        output_json: true,
    });
    assert!(command_requests_json(&cmd_doctor, false));
    assert!(command_requests_json(&cmd_gateway, false));
    assert!(command_requests_json(&cmd_bootstrap, false));
    assert!(command_requests_json(&cmd_release, false));
    assert!(command_requests_json(&cmd_deploy, false));
}

#[test]
fn apply_global_json_flag_sets_non_task_command_json_mode() {
    let version_cmd = Command::Version;
    let tasks_cmd = Command::Tasks(TasksArgs {
        all: false,
        repo_override: None,
        task_name: None,
        resolve_selector: None,
        status_selector: None,
        status_all: false,
        output_json: false,
        pretty_json: true,
        qa: None,
    });
    let doctor_cmd = Command::Doctor(DoctorArgs {
        repo_override: None,
        output_json: false,
        fix: false,
        verbose: false,
        deep: false,
        catalog: None,
        all_catalogs: false,
        explain: None,
    });
    let gateway_cmd = Command::Gateway(GatewayArgs {
        subcommand: GatewaySubcommand::Status,
        private: None,
        output_json: false,
    });
    let bootstrap_cmd = Command::Bootstrap(BootstrapArgs {
        repo_url: Some("git@github.com:inflatable-cookie/effigy.git".to_owned()),
        path: None,
        branch: None,
        no_start: false,
        seed: false,
        no_seed: false,
        ephemeral: false,
        plan: true,
        output_json: false,
    });
    let release_cmd = Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Status {
            check_gates: false,
            identities: Vec::new(),
        },
        repo_override: None,
        output_json: false,
        task_platform: None,
    });
    let deploy_cmd = Command::Deploy(DeployArgs {
        subcommand: DeploySubcommand::Model { env: None },
        repo_override: None,
        output_json: false,
    });

    let version_applied = apply_global_json_flag(version_cmd, true);
    let tasks_applied = apply_global_json_flag(tasks_cmd, true);
    let doctor_applied = apply_global_json_flag(doctor_cmd, true);
    let gateway_applied = apply_global_json_flag(gateway_cmd, true);
    let bootstrap_applied = apply_global_json_flag(bootstrap_cmd, true);
    let release_applied = apply_global_json_flag(release_cmd, true);
    let deploy_applied = apply_global_json_flag(deploy_cmd, true);
    assert_eq!(version_applied, Command::Version);
    match tasks_applied {
        Command::Tasks(args) => assert!(args.output_json),
        other => panic!("expected tasks command, got: {other:?}"),
    }
    match doctor_applied {
        Command::Doctor(args) => assert!(args.output_json),
        other => panic!("expected doctor command, got: {other:?}"),
    }
    match gateway_applied {
        Command::Gateway(args) => assert!(args.output_json),
        other => panic!("expected gateway command, got: {other:?}"),
    }
    match bootstrap_applied {
        Command::Bootstrap(args) => assert!(args.output_json),
        other => panic!("expected bootstrap command, got: {other:?}"),
    }
    match release_applied {
        Command::Release(args) => assert!(args.output_json),
        other => panic!("expected release command, got: {other:?}"),
    }
    match deploy_applied {
        Command::Deploy(args) => assert!(args.output_json),
        other => panic!("expected deploy command, got: {other:?}"),
    }
}

#[test]
fn parse_command_applies_leading_json_to_builtin_commands() {
    let command = parse_command(vec!["--json".to_owned(), "doctor".to_owned()])
        .expect("parse should succeed");

    assert!(matches!(
        command,
        Command::Doctor(DoctorArgs {
            output_json: true,
            ..
        })
    ));
}
