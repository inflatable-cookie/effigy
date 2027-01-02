use crate::{apply_global_json_flag, BootstrapArgs, Command};

fn boot(
    repo_url: Option<&str>,
    seed: bool,
    ephemeral: bool,
    plan: bool,
    output_json: bool,
) -> Command {
    Command::Bootstrap(BootstrapArgs {
        repo_url: repo_url.map(str::to_owned),
        path: None,
        branch: None,
        no_start: false,
        seed,
        no_seed: false,
        ephemeral,
        plan,
        output_json,
    })
}

#[test]
fn bootstrap_argv_parses() {
    let cases: &[(&[&str], Command)] = &[
        (
            &["bootstrap", "--ephemeral"],
            boot(None, false, true, false, false),
        ),
        (
            &["bootstrap", "--ephemeral", "--plan"],
            boot(None, false, true, true, false),
        ),
        (
            &[
                "bootstrap",
                "https://example.com/app.git",
                "--seed",
                "--ephemeral",
            ],
            boot(
                Some("https://example.com/app.git"),
                true,
                true,
                false,
                false,
            ),
        ),
    ];
    super::assert_rows(cases);
    assert_eq!(
        apply_global_json_flag(super::parse(&["bootstrap", "--plan"]), true),
        boot(None, false, false, true, true),
    );
}

#[test]
fn bootstrap_argv_refuses() {
    super::assert_err_contains(&[
        (&["bootstrap", "./repo", "--path"], &["requires a value"]),
        (&["bootstrap", "./repo", "--branch"], &["requires a value"]),
        (&["bootstrap", "--bogus"], &["--bogus"]),
    ]);
}
