use crate::{Command, DoctorArgs, TaskInvocation, TasksArgs};

#[test]
fn doctor_and_tasks_argv_parses() {
    let cases: &[(&[&str], Command)] = &[
        (
            &["doctor", "--repo", "/tmp/repo", "--fix", "--json"],
            Command::Doctor(DoctorArgs {
                repo_override: Some("/tmp/repo".into()),
                output_json: true,
                fix: true,
                ..super::doctor()
            }),
        ),
        (
            &["doctor", "--verbose"],
            Command::Doctor(DoctorArgs {
                verbose: true,
                ..super::doctor()
            }),
        ),
        (
            &["doctor", "catalog_a/build", "--", "--watch"],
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
            &["doctor", "--deep", "--catalog", "api"],
            Command::Doctor(DoctorArgs {
                deep: true,
                catalog: Some("api".into()),
                ..super::doctor()
            }),
        ),
        (
            &["tasks", "--repo", "/tmp/repo", "--task", "db:reset"],
            Command::Tasks(TasksArgs {
                repo_override: Some("/tmp/repo".into()),
                task_name: Some("db:reset".into()),
                ..TasksArgs::default()
            }),
        ),
        (
            &["tasks", "--json"],
            Command::Tasks(TasksArgs {
                output_json: true,
                ..TasksArgs::default()
            }),
        ),
        (
            &["tasks", "status", "catalog_a/api", "--json"],
            Command::Tasks(TasksArgs {
                status_selector: Some("catalog_a/api".into()),
                output_json: true,
                ..TasksArgs::default()
            }),
        ),
        (
            &["tasks", "status", "--all", "--json"],
            Command::Tasks(TasksArgs {
                status_all: true,
                output_json: true,
                ..TasksArgs::default()
            }),
        ),
    ];
    super::assert_rows(cases);
}

#[test]
fn doctor_and_tasks_argv_refuses() {
    super::assert_err_eq(&[(
        &["tasks", "status", "--json"],
        "`tasks status` requires a selector",
    )]);
    super::assert_err_contains(&[
        (&["doctor", "--all-catalogs"], &["require `--deep`"]),
        (
            &["doctor", "--deep", "--catalog", "api", "--all-catalogs"],
            &["mutually exclusive"],
        ),
        (
            &["doctor", "build", "--deep"],
            &["explanation mode cannot combine"],
        ),
    ]);
}
