use crate::{Command, DoctorArgs, TaskInvocation, TasksArgs};

#[test]
fn doctor_and_tasks_argv_parses() {
    super::assert_cmd_rows(&[
        (
            "doctor --repo /tmp/repo --fix --json",
            Command::Doctor(DoctorArgs {
                repo_override: Some("/tmp/repo".into()),
                output_json: true,
                fix: true,
                ..super::doctor()
            }),
        ),
        (
            "doctor --verbose",
            Command::Doctor(DoctorArgs {
                verbose: true,
                ..super::doctor()
            }),
        ),
        (
            "doctor catalog_a/build -- --watch",
            Command::Doctor(DoctorArgs {
                explain: Some(TaskInvocation {
                    options: None,
                    name: "catalog_a/build".into(),
                    args: vec!["--".into(), "--watch".into()],
                }),
                ..super::doctor()
            }),
        ),
        (
            "doctor --deep --catalog api",
            Command::Doctor(DoctorArgs {
                deep: true,
                catalog: Some("api".into()),
                ..super::doctor()
            }),
        ),
        (
            "tasks --repo /tmp/repo --task db:reset",
            Command::Tasks(TasksArgs {
                repo_override: Some("/tmp/repo".into()),
                task_name: Some("db:reset".into()),
                ..TasksArgs::default()
            }),
        ),
        (
            "tasks --json",
            Command::Tasks(TasksArgs {
                output_json: true,
                ..TasksArgs::default()
            }),
        ),
        (
            "tasks status catalog_a/api --json",
            Command::Tasks(TasksArgs {
                status_selector: Some("catalog_a/api".into()),
                output_json: true,
                ..TasksArgs::default()
            }),
        ),
        (
            "tasks status --all --json",
            Command::Tasks(TasksArgs {
                status_all: true,
                output_json: true,
                ..TasksArgs::default()
            }),
        ),
    ]);
}

#[test]
fn doctor_and_tasks_argv_refuses() {
    super::assert_cmd_err_eq(&[
        ("tasks status --json", "`tasks status` requires a selector"),
        (
            "doctor --all-catalogs",
            "`--catalog` and `--all-catalogs` require `--deep`",
        ),
        (
            "doctor --deep --catalog api --all-catalogs",
            "`--catalog` and `--all-catalogs` are mutually exclusive",
        ),
        (
            "doctor build --deep",
            "doctor explanation mode cannot combine with `--deep`, `--catalog`, or `--all-catalogs`",
        ),
    ]);
}
