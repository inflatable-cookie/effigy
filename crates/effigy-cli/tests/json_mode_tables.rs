use effigy_cli::{
    apply_global_json_flag, command_requests_json, parse_command, BootstrapArgs, Command,
    DoctorArgs, GatewayArgs, GatewaySubcommand, GlobalCliOptions, ReleaseArgs, ReleaseSubcommand,
    TaskInvocation, TasksArgs,
};

#[test]
fn json_mode_application_preserves_the_complete_command() {
    let task = |name: &str, args: &[&str], json_mode| {
        Command::Task(TaskInvocation {
            options: if json_mode {
                Some(GlobalCliOptions {
                    json_mode: true,
                    ..GlobalCliOptions::default()
                })
            } else {
                None
            },
            name: name.into(),
            args: args.iter().map(|arg| (*arg).into()).collect(),
        })
    };
    let tasks = |output_json| {
        Command::Tasks(TasksArgs {
            all: false,
            repo_override: None,
            task_name: None,
            resolve_selector: None,
            status_selector: None,
            status_all: false,
            output_json,
            pretty_json: true,
            qa: None,
        })
    };
    let doctor = |output_json| {
        Command::Doctor(DoctorArgs {
            repo_override: None,
            output_json,
            fix: false,
            verbose: false,
            deep: false,
            catalog: None,
            all_catalogs: false,
            explain: None,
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
            task("tasks", &["--resolve", "catalog-a/api"], false),
            task("tasks", &["--resolve", "catalog-a/api"], true),
        ),
        (
            task("config", &["completion", "bash", "--export"], false),
            task("config", &["completion", "bash", "--export"], true),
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
    let task = |name: &str, args: &[&str]| {
        Command::Task(TaskInvocation {
            options: None,
            name: name.into(),
            args: args.iter().map(|arg| (*arg).into()).collect(),
        })
    };
    for (command, global, expected) in [
        (Command::Version, false, false),
        (Command::Version, true, true),
        (task("tasks", &["--resolve", "catalog-a/api"]), false, false),
        (task("tasks", &["--resolve", "catalog-a/api"]), true, true),
        (task("tasks", &["--json"]), false, true),
        (task("snapshot", &["--", "--json"]), false, false),
        (task("snapshot", &["--", "--json"]), true, true),
    ] {
        assert_eq!(
            command_requests_json(&command, global),
            expected,
            "{command:?}"
        );
    }
    assert_eq!(
        parse_command(["--json", "doctor"].map(str::to_owned)).unwrap(),
        Command::Doctor(DoctorArgs {
            repo_override: None,
            output_json: true,
            fix: false,
            verbose: false,
            deep: false,
            catalog: None,
            all_catalogs: false,
            explain: None,
        })
    );
}
