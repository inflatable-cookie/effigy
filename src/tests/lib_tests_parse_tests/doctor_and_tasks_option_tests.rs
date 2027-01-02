use crate::tests::prelude::{
    parse_command, Command, DoctorArgs, PathBuf, TaskInvocation, TasksArgs,
};

/// The default `DoctorArgs` shape; rows name the fields they set.
fn base_doctor() -> DoctorArgs {
    DoctorArgs {
        repo_override: None,
        output_json: false,
        fix: false,
        verbose: false,
        deep: false,
        catalog: None,
        all_catalogs: false,
        explain: None,
    }
}

/// One row per distinct `doctor` flag mapping in `parse_doctor`: the
/// `--repo`/`--fix`/`--json` combination, `--verbose`, the explanation
/// target with its `--` passthrough and the deep-catalog pair.
#[test]
fn parse_doctor_flags_map_their_fields() {
    let cases: &[(&[&str], Command)] = &[
        (
            &["doctor", "--repo", "/tmp/repo", "--fix", "--json"],
            Command::Doctor(DoctorArgs {
                repo_override: Some(PathBuf::from("/tmp/repo")),
                output_json: true,
                fix: true,
                ..base_doctor()
            }),
        ),
        (
            &["doctor", "--verbose"],
            Command::Doctor(DoctorArgs {
                verbose: true,
                ..base_doctor()
            }),
        ),
        (
            &["doctor", "catalog_a/build", "--", "--watch"],
            Command::Doctor(DoctorArgs {
                explain: Some(TaskInvocation {
                    options: None,
                    name: "catalog_a/build".to_owned(),
                    args: vec!["--".to_owned(), "--watch".to_owned()],
                }),
                ..base_doctor()
            }),
        ),
        (
            &["doctor", "--deep", "--catalog", "api"],
            Command::Doctor(DoctorArgs {
                deep: true,
                catalog: Some("api".to_owned()),
                ..base_doctor()
            }),
        ),
    ];
    for (args, expected) in cases {
        assert_eq!(
            &parse_command(args.iter().map(|arg| (*arg).to_owned())).expect("parse should succeed"),
            expected,
            "{args:?}"
        );
    }
}

/// The three `validate_doctor_flags` refusals stay distinct: deep-only
/// flags without `--deep`, `--catalog` with `--all-catalogs`, and deep
/// flags after an explanation selector.
#[test]
fn parse_doctor_refuses_invalid_flag_combinations() {
    let cases: &[(&[&str], &str)] = &[
        (&["doctor", "--all-catalogs"], "require `--deep`"),
        (
            &["doctor", "--deep", "--catalog", "api", "--all-catalogs"],
            "mutually exclusive",
        ),
        (
            &["doctor", "build", "--deep"],
            "explanation mode cannot combine",
        ),
    ];
    for (args, needle) in cases {
        let error =
            parse_command(args.iter().map(|arg| (*arg).to_owned())).expect_err("parse should fail");
        assert!(error.to_string().contains(needle), "{args:?}: {error}");
    }
}

/// One row per distinct `tasks` route: listing filters, bare `--json`,
/// `status` with a selector, the missing-selector refusal route and
/// `status --all`. Full-struct equality pins `qa: None` on every row —
/// qa-group routes never leak into plain status results.
#[test]
fn parse_tasks_routes_map_their_filters() {
    let cases: &[(&[&str], Command)] = &[
        (
            &["tasks", "--repo", "/tmp/repo", "--task", "db:reset"],
            Command::Tasks(TasksArgs {
                all: false,
                repo_override: Some(PathBuf::from("/tmp/repo")),
                task_name: Some("db:reset".to_owned()),
                resolve_selector: None,
                status_selector: None,
                status_all: false,
                output_json: false,
                pretty_json: true,
                qa: None,
            }),
        ),
        (
            &["tasks", "--json"],
            Command::Tasks(TasksArgs {
                all: false,
                repo_override: None,
                task_name: None,
                resolve_selector: None,
                status_selector: None,
                status_all: false,
                output_json: true,
                pretty_json: true,
                qa: None,
            }),
        ),
        (
            &["tasks", "status", "catalog_a/api", "--json"],
            Command::Tasks(TasksArgs {
                all: false,
                repo_override: None,
                task_name: None,
                resolve_selector: None,
                status_selector: Some("catalog_a/api".to_owned()),
                status_all: false,
                output_json: true,
                pretty_json: true,
                qa: None,
            }),
        ),
        (
            &["tasks", "status", "--all", "--json"],
            Command::Tasks(TasksArgs {
                all: false,
                repo_override: None,
                task_name: None,
                resolve_selector: None,
                status_selector: None,
                status_all: true,
                output_json: true,
                pretty_json: true,
                qa: None,
            }),
        ),
    ];
    for (args, expected) in cases {
        assert_eq!(
            &parse_command(args.iter().map(|arg| (*arg).to_owned())).expect("parse should succeed"),
            expected,
            "{args:?}"
        );
    }
    let error = parse_command(vec![
        "tasks".to_owned(),
        "status".to_owned(),
        "--json".to_owned(),
    ])
    .expect_err("parse should fail");
    assert_eq!(error.to_string(), "`tasks status` requires a selector");
}

#[test]
fn parse_deploy_refuses_as_removed() {
    for args in [
        vec!["deploy".to_owned()],
        vec!["deploy".to_owned(), "model".to_owned()],
        vec!["deploy".to_owned(), "plan".to_owned(), "uat".to_owned()],
    ] {
        let error = parse_command(args).expect_err("deploy must fail when no project task exists");
        assert!(
            error.to_string().contains("`effigy deploy` was removed"),
            "unexpected error: {error}"
        );
        assert!(
            error.to_string().contains("[tasks.deploy]"),
            "must explain project task option: {error}"
        );
    }
}
