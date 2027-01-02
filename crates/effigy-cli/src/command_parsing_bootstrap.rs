use std::path::PathBuf;

use crate::value_parsing::next_required_value;
use crate::{BootstrapArgs, CliParseError, Command, HelpTopic};

use super::unknown_argument;

/// `effigy bootstrap [<git-url>] [--path <dir>] [--branch <b>] [--no-start]
/// [--plan] [--json]`.
///
/// Without a URL the existing checkout in the current directory (or `--path`)
/// is used in place. The retired subcommands and flags fail with the
/// replacement an operator can act on; nothing is silently ignored.
pub(super) fn parse_bootstrap_command<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter().collect::<Vec<String>>().into_iter();
    let Some(first) = args.next() else {
        return Ok(Command::Bootstrap(BootstrapArgs {
            repo_url: None,
            path: None,
            branch: None,
            no_start: false,
            seed: false,
            no_seed: false,
            ephemeral: false,
            plan: false,
            output_json: false,
        }));
    };
    if matches!(first.as_str(), "--help" | "-h") {
        return Ok(Command::Help(HelpTopic::Bootstrap));
    }
    let mut repo_url = None;
    let mut pending = vec![first];
    pending.extend(args);
    let mut args = pending.into_iter();

    let mut path: Option<PathBuf> = None;
    let mut branch: Option<String> = None;
    let mut no_start = false;
    let mut seed = false;
    let mut no_seed = false;
    let mut ephemeral = false;
    let mut plan = false;
    let mut output_json = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => output_json = true,
            "--no-start" => no_start = true,
            "--seed" => seed = true,
            "--no-seed" => no_seed = true,
            "--ephemeral" => ephemeral = true,
            "--plan" => plan = true,
            "--path" => {
                path = Some(PathBuf::from(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--path".to_owned(),
                    },
                )?));
            }
            "--branch" => {
                branch = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--branch".to_owned(),
                    },
                )?);
            }
            other if other.starts_with('-') => {
                return Err(crate::retired::error_for(&format!("bootstrap {other}"))
                    .unwrap_or_else(|| unknown_argument(other)))
            }
            other => {
                if repo_url.is_some() {
                    return Err(unknown_argument(other));
                }
                if let Some(error) = crate::retired::error_for(&format!("bootstrap {other}")) {
                    return Err(error);
                }
                if !looks_like_git_url(other) {
                    return Err(CliParseError::InvalidArguments(format!(
                        "`effigy bootstrap {other}` is not a git URL; pass a clone URL, or run `effigy bootstrap` with no argument to use this checkout (see CHANGELOG.md)"
                    )));
                }
                repo_url = Some(other.to_owned());
            }
        }
    }

    if seed && no_seed {
        return Err(CliParseError::InvalidArguments(
            "`--seed` and `--no-seed` cannot be combined".to_owned(),
        ));
    }

    Ok(Command::Bootstrap(BootstrapArgs {
        repo_url,
        path,
        branch,
        no_start,
        seed,
        no_seed,
        ephemeral,
        plan,
        output_json,
    }))
}

/// A clone URL, or a path to a local repository. A bare word is not one.
fn looks_like_git_url(value: &str) -> bool {
    value.contains("://")
        || value.contains(':')
        || value.starts_with('/')
        || value.starts_with("./")
        || value.starts_with("../")
        || value.starts_with("~/")
        || value.ends_with(".git")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, CliParseError> {
        parse_bootstrap_command(args.iter().map(|arg| (*arg).to_owned()))
    }

    fn bootstrap(command: Command) -> BootstrapArgs {
        match command {
            Command::Bootstrap(args) => args,
            other => panic!("expected bootstrap command, got {other:?}"),
        }
    }

    #[test]
    fn seed_flags_are_exclusive() {
        assert!(bootstrap(parse(&["--seed"]).expect("seed")).seed);
        assert!(bootstrap(parse(&["--no-seed"]).expect("no seed")).no_seed);
        assert!(parse(&["--seed", "--no-seed"]).is_err());
    }

    #[test]
    fn a_bare_bootstrap_uses_the_existing_checkout() {
        let args = bootstrap(parse(&[]).expect("parse bootstrap"));
        assert_eq!(args.repo_url, None);
        assert!(!args.no_start);
        assert!(!args.plan);
    }

    #[test]
    fn a_url_with_the_kept_flags_parses() {
        let args = bootstrap(
            parse(&[
                "git@github.com:acme/app.git",
                "--path",
                "./app",
                "--branch",
                "main",
                "--no-start",
                "--plan",
                "--json",
            ])
            .expect("parse bootstrap"),
        );
        assert_eq!(
            args.repo_url.as_deref(),
            Some("git@github.com:acme/app.git")
        );
        assert_eq!(args.path, Some(PathBuf::from("./app")));
        assert_eq!(args.branch.as_deref(), Some("main"));
        assert!(args.no_start);
        assert!(args.plan);
        assert!(args.output_json);
    }

    #[test]
    fn flags_may_precede_the_url() {
        let args = bootstrap(parse(&["--no-start", "./local-repo"]).expect("parse bootstrap"));
        assert_eq!(args.repo_url.as_deref(), Some("./local-repo"));
        assert_eq!(args.path, None);
        assert_eq!(args.branch, None);
        assert!(args.no_start);
        assert!(!args.plan);
        assert!(!args.output_json);
    }

    #[test]
    fn the_help_topic_is_scoped() {
        assert_eq!(
            parse(&["--help"]).expect("parse help"),
            Command::Help(HelpTopic::Bootstrap)
        );
    }

    #[test]
    fn a_bare_word_is_not_a_git_url() {
        let error = parse(&["loophole"]).expect_err("bare word");
        assert!(error.to_string().contains("is not a git URL"), "{error}");
    }
}
