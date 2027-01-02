use crate::{
    apply_global_json_flag, command_requests_json, BootstrapArgs, Command, DoctorArgs, GatewayArgs,
    GatewaySubcommand, GlobalCliOptions, ReleaseArgs, ReleaseSubcommand, TaskInvocation, TasksArgs,
};

fn raw_task(name: &str, args: &[&str], json_mode: bool) -> Command {
    Command::Task(TaskInvocation {
        options: json_mode.then(|| GlobalCliOptions {
            json_mode: true,
            ..GlobalCliOptions::default()
        }),
        name: name.into(),
        args: args.iter().map(|arg| (*arg).into()).collect(),
    })
}

#[test]
fn json_mode_application_preserves_the_complete_command() {
    let tasks = |output_json| {
        Command::Tasks(TasksArgs {
            output_json,
            ..TasksArgs::default()
        })
    };
    let doctor = |output_json| {
        Command::Doctor(DoctorArgs {
            output_json,
            ..super::doctor()
        })
    };
    let gateway = |output_json| {
        Command::Gateway(GatewayArgs {
            subcommand: GatewaySubcommand::Status,
            private: None,
            output_json,
        })
    };
    let bootstrap = |output_json| {
        Command::Bootstrap(BootstrapArgs {
            repo_url: Some("git@github.com:inflatable-cookie/effigy.git".into()),
            path: None,
            branch: None,
            no_start: false,
            seed: false,
            no_seed: false,
            ephemeral: false,
            plan: true,
            output_json,
        })
    };
    let release = |output_json| {
        Command::Release(ReleaseArgs {
            subcommand: ReleaseSubcommand::Status {
                check_gates: false,
                identities: Vec::new(),
            },
            repo_override: None,
            output_json,
            task_platform: None,
        })
    };
    let rows = [
        (
            raw_task("tasks", &["--resolve", "catalog-a/api"], false),
            raw_task("tasks", &["--resolve", "catalog-a/api"], true),
        ),
        (
            raw_task("config", &["completion", "bash", "--export"], false),
            raw_task("config", &["completion", "bash", "--export"], true),
        ),
        (Command::Version, Command::Version),
        (tasks(false), tasks(true)),
        (doctor(false), doctor(true)),
        (gateway(false), gateway(true)),
        (bootstrap(false), bootstrap(true)),
        (release(false), release(true)),
    ];
    for (input, expected) in rows {
        let applied = apply_global_json_flag(input, true);
        assert_eq!(applied, expected);
        if applied != Command::Version {
            assert!(command_requests_json(&applied, false), "{applied:?}");
        }
    }
}

#[test]
fn json_mode_detection_and_parsing() {
    for (command, global, expected) in [
        (Command::Version, false, false),
        (Command::Version, true, true),
        (
            raw_task("tasks", &["--resolve", "catalog-a/api"], false),
            false,
            false,
        ),
        (
            raw_task("tasks", &["--resolve", "catalog-a/api"], false),
            true,
            true,
        ),
        (raw_task("tasks", &["--json"], false), false, true),
        (raw_task("snapshot", &["--", "--json"], false), false, false),
        (raw_task("snapshot", &["--", "--json"], false), true, true),
    ] {
        assert_eq!(
            command_requests_json(&command, global),
            expected,
            "{command:?}"
        );
    }
    super::assert_rows(&[(
        &["--json", "doctor"],
        Command::Doctor(DoctorArgs {
            output_json: true,
            ..super::doctor()
        }),
    )]);
}
