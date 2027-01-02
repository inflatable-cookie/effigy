use crate::{
    parse_command, Command, DocsArgs, DocsCheckKind, DocsSubcommand, ReleaseArgs,
    ReleaseSubcommand, ServiceArgs, ServiceSubcommand,
};

#[test]
fn selector_restoration_argv_parses() {
    let cases: &[(&[&str], Command)] = &[
        (
            &["local", "up", "--attach"],
            super::task("local", &["up", "--attach"]),
        ),
        (
            &["repo", "scan", "god-files"],
            super::task("repo", &["scan", "god-files"]),
        ),
        (
            &["deliver", "release", "gates"],
            super::task("deliver", &["release", "gates"]),
        ),
        (
            &["extend", "skill", "tasks"],
            super::task("extend", &["skill", "tasks"]),
        ),
        (
            &["admin", "config", "get", "key"],
            super::task("admin", &["config", "get", "key"]),
        ),
        (&["admin", "config"], super::task("admin", &["config"])),
        (&["admin/test"], super::task("admin/test", &[])),
        (
            &["repo/graph", "status"],
            super::task("repo/graph", &["status"]),
        ),
        (
            &["docs", "check", "links"],
            Command::Docs(DocsArgs {
                subcommand: DocsSubcommand::Check {
                    kind: DocsCheckKind::Links,
                    paths: Vec::new(),
                    file: None,
                    section: None,
                    min_blocks: None,
                    required_text: Vec::new(),
                    required_blocks: Vec::new(),
                    required_headings: Vec::new(),
                    forbidden_text: Vec::new(),
                    policy_index: Box::new(None),
                    dir: Box::new(None),
                    index: Box::new(None),
                    policy_name: Box::new(None),
                },
                repo_override: None,
                output_json: false,
            }),
        ),
        (
            &["release", "gates"],
            Command::Release(ReleaseArgs {
                subcommand: ReleaseSubcommand::Gates,
                repo_override: None,
                output_json: false,
                task_platform: None,
            }),
        ),
        (
            &["service", "extract", "redis"],
            Command::Service(ServiceArgs {
                subcommand: ServiceSubcommand::Extract {
                    service: "redis".into(),
                    dir: None,
                },
                repo_override: None,
                output_json: false,
            }),
        ),
    ];
    super::assert_rows(cases);

    for (grouped, direct) in [
        (
            &["repo", "scan", "god-files"][..],
            &["scan", "god-files"][..],
        ),
        (&["deliver", "release", "gates"], &["release", "gates"]),
        (&["local", "exec", "--json"], &["exec", "--json"]),
        (&["extend", "skill", "tasks"], &["skill", "tasks"]),
    ] {
        assert_ne!(
            parse_command(grouped.iter().map(|s| (*s).to_owned())),
            parse_command(direct.iter().map(|s| (*s).to_owned())),
            "{grouped:?} vs {direct:?}"
        );
    }
}
