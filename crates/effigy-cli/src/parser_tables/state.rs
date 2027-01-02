use std::path::PathBuf;

use crate::{Command, HelpTopic, StateArgs, StateSubcommand};

fn st(subcommand: StateSubcommand, repo: Option<&str>, output_json: bool) -> Command {
    Command::State(StateArgs {
        subcommand,
        repo_override: repo.map(PathBuf::from),
        output_json,
    })
}

#[test]
fn state_argv_parses() {
    use StateSubcommand as Sub;

    let cases: &[(&[&str], Command)] = &[
        (
            &[
                "state",
                "artifact",
                "inspect",
                "oci://ghcr.io/acme/private-data:uat",
                "--repo",
                "/tmp/repo",
                "--farmyard-handoff",
                "--json",
            ],
            st(
                Sub::ArtifactInspect {
                    source: "oci://ghcr.io/acme/private-data:uat".into(),
                    farmyard_handoff: true,
                },
                Some("/tmp/repo"),
                true,
            ),
        ),
        (
            &["state", "artifact", "stage", "data/legacy.sql.gz"],
            st(
                Sub::ArtifactStage {
                    source: "data/legacy.sql.gz".into(),
                    farmyard_handoff: false,
                },
                None,
                false,
            ),
        ),
        (
            &[
                "state",
                "artifact",
                "capture",
                "./dumps/uat.sql.gz",
                "--ref",
                "oci://ghcr.io/acme/uat-content:2026-05-06",
                "--kind",
                "uat-content-snapshot",
                "--environment",
                "uat",
                "--farmyard-handoff",
                "--json",
            ],
            st(
                Sub::ArtifactCapture {
                    source: "./dumps/uat.sql.gz".into(),
                    destination: "oci://ghcr.io/acme/uat-content:2026-05-06".into(),
                    kind: Some("uat-content-snapshot".into()),
                    environment_label: Some("uat".into()),
                    farmyard_handoff: true,
                    push: false,
                },
                None,
                true,
            ),
        ),
        (&["state", "artifact"], Command::Help(HelpTopic::State)),
        (
            &["state", "artifact", "--help"],
            Command::Help(HelpTopic::State),
        ),
        (
            &["state", "artifact", "inspect", "--help"],
            Command::Help(HelpTopic::State),
        ),
    ];
    super::assert_rows(cases);
}

#[test]
fn state_argv_refuses() {
    super::assert_err_contains(&[(
        &["state", "nonsense"],
        &["only `effigy state artifact` remains"],
    )]);
}
