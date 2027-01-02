use std::path::PathBuf;

use crate::{
    apply_global_cli_flags, Command, DepsArgs, DepsManager, DepsSubcommand, GlobalCliOptions,
};

fn deps(subcommand: DepsSubcommand, repo: Option<&str>, output_json: bool) -> Command {
    Command::Deps(DepsArgs {
        subcommand,
        repo_override: repo.map(PathBuf::from),
        output_json,
    })
}

#[test]
fn deps_argv_parses() {
    use DepsManager as Mgr;
    use DepsSubcommand as Sub;

    let status_none = deps(Sub::Status { manager: None }, None, false);
    let cases: &[(&[&str], Command)] = &[
        (&["deps"], status_none.clone()),
        (&["deps", "status"], status_none),
        (
            &[
                "deps",
                "status",
                "cargo",
                "--repo",
                "/tmp/consumer",
                "--json",
            ],
            deps(
                Sub::Status {
                    manager: Some(Mgr::Cargo),
                },
                Some("/tmp/consumer"),
                true,
            ),
        ),
        (
            &["deps", "link", "cargo", "../signal", "--dry-run"],
            deps(
                Sub::Link {
                    manager: Mgr::Cargo,
                    library_path: "../signal".into(),
                    dry_run: true,
                },
                None,
                false,
            ),
        ),
        (
            &["deps", "unlink", "bun", "../poodle"],
            deps(
                Sub::Unlink {
                    manager: Mgr::Bun,
                    library_path: "../poodle".into(),
                    dry_run: false,
                },
                None,
                false,
            ),
        ),
        (
            &["deps", "pin", "bun", "../poodle", "--dry-run"],
            deps(
                Sub::Pin {
                    manager: Mgr::Bun,
                    library_path: "../poodle".into(),
                    dry_run: true,
                },
                None,
                false,
            ),
        ),
        (
            &["deps", "unpin", "cargo", "../poodle"],
            deps(
                Sub::Unpin {
                    manager: Mgr::Cargo,
                    library_path: "../poodle".into(),
                    dry_run: false,
                },
                None,
                false,
            ),
        ),
    ];
    super::assert_rows(cases);

    let applied = apply_global_cli_flags(
        super::parse(&["deps"]),
        &GlobalCliOptions {
            json_mode: true,
            repo_override: Some("/tmp/global-consumer".into()),
            ..GlobalCliOptions::default()
        },
    )
    .unwrap();
    assert_eq!(
        applied,
        deps(
            Sub::Status { manager: None },
            Some("/tmp/global-consumer"),
            true
        )
    );
}

#[test]
fn deps_argv_refuses() {
    super::assert_err_contains(&[
        (
            &["deps", "link", "npm", "../library"],
            &["expected `cargo` or `bun`"],
        ),
        (
            &["deps", "status", "--dry-run"],
            &["accepted only by dependency mutation commands"],
        ),
    ]);
}
