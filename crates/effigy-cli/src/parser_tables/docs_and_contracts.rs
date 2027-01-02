use std::path::PathBuf;

use crate::{
    ChangelogArgs, ChangelogSubcommand, Command, ContractsArgs, ContractsSelectionPrintMode,
    ContractsSubcommand, DocsArgs, DocsBlockRequirement, DocsCheckKind, DocsSubcommand,
};

#[derive(Default)]
struct CheckShape {
    kind: Option<DocsCheckKind>,
    paths: Vec<PathBuf>,
    file: Option<PathBuf>,
    section: Option<String>,
    min_blocks: Option<usize>,
    required_text: Vec<String>,
    required_blocks: Vec<DocsBlockRequirement>,
    required_headings: Vec<String>,
    forbidden_text: Vec<String>,
    policy_index: Option<String>,
    dir: Option<PathBuf>,
    index: Option<PathBuf>,
    policy_name: Option<String>,
    repo_override: Option<PathBuf>,
    output_json: bool,
}

fn check(shape: CheckShape) -> Command {
    Command::Docs(DocsArgs {
        subcommand: DocsSubcommand::Check {
            kind: shape.kind.expect("kind"),
            paths: shape.paths,
            file: shape.file,
            section: shape.section,
            min_blocks: shape.min_blocks,
            required_text: shape.required_text,
            required_blocks: shape.required_blocks,
            required_headings: shape.required_headings,
            forbidden_text: shape.forbidden_text,
            policy_index: Box::new(shape.policy_index),
            dir: Box::new(shape.dir),
            index: Box::new(shape.index),
            policy_name: Box::new(shape.policy_name),
        },
        repo_override: shape.repo_override,
        output_json: shape.output_json,
    })
}

#[test]
fn docs_and_contracts_argv_parses() {
    let repo = Some(PathBuf::from("/tmp/repo"));
    let cases: &[(&[&str], Command)] = &[
        (
            &[
                "docs",
                "check",
                "links",
                "--repo",
                "/tmp/repo",
                "README.md",
                "docs/guides/README.md",
                "--json",
            ],
            check(CheckShape {
                kind: Some(DocsCheckKind::Links),
                paths: vec!["README.md".into(), "docs/guides/README.md".into()],
                repo_override: repo.clone(),
                output_json: true,
                ..Default::default()
            }),
        ),
        (
            &[
                "docs",
                "check",
                "json-examples",
                "--repo",
                "/tmp/repo",
                "--file",
                "docs/guides/examples.md",
                "--section",
                "Examples",
                "--min-blocks",
                "3",
                "--require",
                "\"schema\": \"example\"",
                "--require-block",
                "2:\"cache_state\": \"miss\"",
                "--json",
            ],
            check(CheckShape {
                kind: Some(DocsCheckKind::JsonExamples),
                file: Some("docs/guides/examples.md".into()),
                section: Some("Examples".into()),
                min_blocks: Some(3),
                required_text: vec!["\"schema\": \"example\"".into()],
                required_blocks: vec![DocsBlockRequirement {
                    block_index: 2,
                    needle: "\"cache_state\": \"miss\"".into(),
                }],
                repo_override: repo.clone(),
                output_json: true,
                ..Default::default()
            }),
        ),
        (
            &[
                "docs",
                "check",
                "index",
                "--policy-index",
                "vision",
                "--dir",
                "docs/notes",
                "--index",
                "docs/notes/README.md",
                "--json",
            ],
            check(CheckShape {
                kind: Some(DocsCheckKind::Index),
                policy_index: Some("vision".into()),
                dir: Some("docs/notes".into()),
                index: Some("docs/notes/README.md".into()),
                output_json: true,
                ..Default::default()
            }),
        ),
        (
            &[
                "docs",
                "check",
                "next-action",
                "--repo",
                "/tmp/repo",
                "--policy",
                "vision",
                "--json",
            ],
            check(CheckShape {
                kind: Some(DocsCheckKind::NextAction),
                policy_name: Some("vision".into()),
                repo_override: repo.clone(),
                output_json: true,
                ..Default::default()
            }),
        ),
        (
            &[
                "docs",
                "check",
                "forbidden",
                "--repo",
                "/tmp/repo",
                "AGENTS.md",
                "docs/README.md",
                "--forbid",
                "--repo .",
                "--json",
            ],
            check(CheckShape {
                kind: Some(DocsCheckKind::Forbidden),
                paths: vec!["AGENTS.md".into(), "docs/README.md".into()],
                forbidden_text: vec!["--repo .".into()],
                repo_override: repo.clone(),
                output_json: true,
                ..Default::default()
            }),
        ),
        (
            &[
                "docs",
                "check",
                "headings",
                "--repo",
                "/tmp/repo",
                "docs/guides/024-ci-and-automation-recipes.md",
                "--require-heading",
                "## Vision Alignment",
                "--json",
            ],
            check(CheckShape {
                kind: Some(DocsCheckKind::Headings),
                paths: vec!["docs/guides/024-ci-and-automation-recipes.md".into()],
                required_headings: vec!["## Vision Alignment".into()],
                repo_override: repo.clone(),
                output_json: true,
                ..Default::default()
            }),
        ),
        (
            &[
                "docs",
                "check",
                "paths",
                "--repo",
                "/tmp/repo",
                "README.md",
                "docs/README.md",
                "--json",
            ],
            check(CheckShape {
                kind: Some(DocsCheckKind::Paths),
                paths: vec!["README.md".into(), "docs/README.md".into()],
                repo_override: repo.clone(),
                output_json: true,
                ..Default::default()
            }),
        ),
        (
            &[
                "docs",
                "check",
                "workflow-paths",
                "--repo",
                "/tmp/repo",
                "--dir",
                "docs/guides",
                "--json",
            ],
            check(CheckShape {
                kind: Some(DocsCheckKind::WorkflowPaths),
                dir: Some("docs/guides".into()),
                repo_override: repo.clone(),
                output_json: true,
                ..Default::default()
            }),
        ),
        (
            &[
                "docs",
                "add-log-index",
                "--repo",
                "/tmp/repo",
                "docs/notes/2026-03/02-160000-my-log.md",
                "--json",
            ],
            Command::Docs(DocsArgs {
                subcommand: DocsSubcommand::AddLogIndex {
                    log_path: "docs/notes/2026-03/02-160000-my-log.md".into(),
                },
                repo_override: repo.clone(),
                output_json: true,
            }),
        ),
        (
            &["changelog", "validate", "--repo", "/tmp/repo", "--json"],
            Command::Changelog(ChangelogArgs {
                subcommand: ChangelogSubcommand::Validate,
                file: None,
                repo_override: repo.clone(),
                output_json: true,
            }),
        ),
        (
            &[
                "contracts",
                "check-json",
                "--repo",
                "/tmp/repo",
                "--contract",
                "docs/knowledge/contracts/selection.json",
                "--validate-selection",
                "--artifact",
                "tmp/selected.json",
                "--json",
            ],
            Command::Contracts(ContractsArgs {
                subcommand: ContractsSubcommand::CheckJson {
                    index_path: None,
                    contract_path: Some("docs/knowledge/contracts/selection.json".into()),
                    artifact_path: Some("tmp/selected.json".into()),
                    changed_only_base: None,
                    print_selected: ContractsSelectionPrintMode::None,
                    validate_selection: true,
                },
                repo_override: repo.clone(),
                output_json: true,
            }),
        ),
        (
            &[
                "contracts",
                "check-json",
                "--repo",
                "/tmp/repo",
                "--index",
                "docs/knowledge/contracts/index.json",
                "--changed-only",
                "origin/main",
                "--print-selected=json",
                "--json",
            ],
            Command::Contracts(ContractsArgs {
                subcommand: ContractsSubcommand::CheckJson {
                    index_path: Some("docs/knowledge/contracts/index.json".into()),
                    contract_path: None,
                    artifact_path: None,
                    changed_only_base: Some("origin/main".into()),
                    print_selected: ContractsSelectionPrintMode::Json,
                    validate_selection: false,
                },
                repo_override: repo,
                output_json: true,
            }),
        ),
    ];
    super::assert_rows(cases);
}

#[test]
fn docs_and_contracts_argv_refuses() {
    super::assert_err_eq(&[(&["docs", "check-links"], "unknown argument: check-links")]);
}
