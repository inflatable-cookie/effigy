use std::path::PathBuf;

use crate::{Command, HelpTopic, SecretsArgs, SecretsExportFormat, SecretsSubcommand};

fn sec(subcommand: SecretsSubcommand, repo: Option<&str>, output_json: bool) -> Command {
    Command::Secrets(SecretsArgs {
        subcommand,
        repo_override: repo.map(PathBuf::from),
        output_json,
    })
}

#[test]
fn secrets_argv_parses() {
    use SecretsSubcommand as Sub;

    let cases: &[(&[&str], Command)] = &[
        (&["secrets"], Command::Help(HelpTopic::Secrets)),
        (
            &["secrets", "list", "--repo", "/tmp/repo", "--json"],
            sec(Sub::List, Some("/tmp/repo"), true),
        ),
        (
            &["secrets", "doctor", "--json"],
            sec(Sub::Doctor, None, true),
        ),
        (
            &["secrets", "init", "--repo", "/tmp/repo", "--json"],
            sec(Sub::Init { if_missing: false }, Some("/tmp/repo"), true),
        ),
        (
            &["secrets", "init", "--if-missing", "--json"],
            sec(Sub::Init { if_missing: true }, None, true),
        ),
        (
            &["secrets", "unlock", "--json"],
            sec(Sub::Unlock, None, true),
        ),
        (&["secrets", "lock", "--json"], sec(Sub::Lock, None, true)),
        (
            &["secrets", "import", "--json"],
            sec(
                Sub::Import {
                    input: ".env".into(),
                },
                None,
                true,
            ),
        ),
        (
            &["secrets", "import", "infra/dev.env", "--repo", "/tmp/repo"],
            sec(
                Sub::Import {
                    input: "infra/dev.env".into(),
                },
                Some("/tmp/repo"),
                false,
            ),
        ),
        (
            &["secrets", "set", "database_url", "--json"],
            sec(
                Sub::Set {
                    name: "database_url".into(),
                },
                None,
                true,
            ),
        ),
        (
            &["secrets", "get", "database_url", "--json"],
            sec(
                Sub::Get {
                    name: "database_url".into(),
                },
                None,
                true,
            ),
        ),
        (
            &["secrets", "unset", "database_url"],
            sec(
                Sub::Unset {
                    name: "database_url".into(),
                },
                None,
                false,
            ),
        ),
        (
            &["secrets", "change-passphrase", "--json"],
            sec(Sub::ChangePassphrase, None, true),
        ),
        (
            &[
                "secrets",
                "export",
                "--format",
                "env",
                "--output",
                ".effigy/runtime/secrets/local.env",
                "--yes",
                "--repo",
                "/tmp/repo",
                "--json",
            ],
            sec(
                Sub::Export {
                    format: SecretsExportFormat::Env,
                    output: ".effigy/runtime/secrets/local.env".into(),
                    yes: true,
                },
                Some("/tmp/repo"),
                true,
            ),
        ),
    ];
    super::assert_rows(cases);
}

#[test]
fn secrets_argv_refuses() {
    super::assert_err_eq(&[
        (&["secrets", "set"], "unknown argument: missing secret name"),
        (
            &["secrets", "import", ".env", "other.env"],
            "unknown argument: too many import paths",
        ),
        (&["secrets", "wat"], "unknown argument: wat"),
    ]);
}
