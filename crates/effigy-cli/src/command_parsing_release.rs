use crate::value_parsing::next_required_value;
use crate::{CliParseError, Command, HelpTopic, ReleaseArgs, ReleaseSubcommand};

use super::common::{shared_flag_arm, CommonArgs, CommonFlag};
use super::unknown_argument;

pub(super) fn parse_release_command<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let Some(subcmd) = args.next() else {
        return Ok(Command::Help(HelpTopic::Release));
    };

    match subcmd.as_str() {
        "--help" | "-h" => Ok(Command::Help(HelpTopic::Release)),
        "status" => parse_release_status(args),
        "gates" => parse_release_gates(args),
        "run" => parse_release_run(args),
        "resume" => parse_release_resume(args),
        "settle" => parse_release_settle(args),
        "approve" => parse_release_approve(args),
        "decide" | "decision" => parse_release_decide(args),
        "receipt" => parse_release_receipt(args),
        "abort" => parse_release_abort(args),
        "validate" => Err(CliParseError::InvalidArguments(
            "`effigy release validate` is retired in v0.15: Effigy's own release metadata check is the repo task `effigy release:metadata`, which the `metadata` certify gate runs. A project keeps its own checks in `[tasks]` wired as `[release.gates]` or a target's `verify` (contract 054 §4.4). See the v0.15.0 Removed entry in CHANGELOG.md".to_owned(),
        )),
        "preflight" => Err(CliParseError::InvalidArguments(
            "`effigy release preflight` is retired in v0.15: Effigy's own preflight is the repo task `effigy release:preflight`, which the `preflight` pre gate runs in the `pre-gates` stage before `prepare` writes a version. A project keeps its own checks in `[tasks]` wired as `[release.gates]` or a target's `verify` (contract 054 §4.4). See the v0.15.0 Removed entry in CHANGELOG.md".to_owned(),
        )),
        "proof" => Err(CliParseError::InvalidArguments(
            "`effigy release proof` is retired in v0.15: Effigy's own artifact proof is the repo task `effigy release:proof`; `effigy release run` certifies the artifacts and `effigy release receipt <run>` records their digests (contract 054 §3, §6, §5). See the v0.15.0 Removed entry in CHANGELOG.md".to_owned(),
        )),
        "check-binary" => Err(CliParseError::InvalidArguments(
            "`effigy release check-binary` is retired in v0.15: Effigy's own GLIBC floor check is the repo task `effigy release:check-binary -- <bin> --glibc-floor <VER>`. See the v0.15.0 Removed entry in CHANGELOG.md".to_owned(),
        )),
        "verify-install" => Err(CliParseError::InvalidArguments(
            "`effigy release verify-install` is retired in v0.15: Effigy's own tagged-install proof is the repo task `effigy release:verify:install --tag <TAG>`, wired as a release target's `verify` (contract 054 §4.4). See the v0.15.0 Removed entry in CHANGELOG.md".to_owned(),
        )),
        "evidence" => Err(CliParseError::InvalidArguments(
            "`effigy release evidence` is retired in v0.15: `effigy release receipt <run> [--json]` prints what a Run recorded, and `effigy release:evidence:validate` / `effigy release:evidence:closeout` are Effigy repo tasks for artifact evidence (contract 054 §5). See the v0.15.0 Removed entry in CHANGELOG.md".to_owned(),
        )),
        "--plan" | "--dry-run" => parse_release_plan(args),
        "simulate" => Err(CliParseError::InvalidArguments(
            "`effigy release simulate` is retired in v0.15: use `effigy release --plan`, which shows the whole pipeline (next versions, files, gates by stage, artifacts, targets and approval checkpoints) and still mutates nothing. See the v0.15.0 Removed entry in CHANGELOG.md".to_owned(),
        )),
        "prepare" | "execute" => Err(CliParseError::InvalidArguments(format!(
            "`effigy release {subcmd}` is retired in v0.15: `effigy release run` prepares, certifies and publishes the release as one durable Run with a checkpoint at every stage boundary, and `effigy release resume <run>` continues an interrupted one (contract 054 §5). See the v0.15.0 Removed entry in CHANGELOG.md"
        ))),
        other => Err(unknown_argument(other)),
    }
}

fn parse_release_status<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut check_gates = false;
    let mut identities = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--check-gates" => check_gates = true,
            "--identity" => identities.push(identity_value(&mut args)?),
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Release),
        }
    }

    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Status {
            check_gates,
            identities,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

fn parse_release_gates<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();

    while let Some(arg) = args.next() {
        shared_flag_arm!(arg.as_str(), &mut args, common, HelpTopic::Release);
    }

    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Gates,
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

fn parse_release_run<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut to: Option<String> = None;
    let mut version_override: Option<String> = None;
    let mut after_failed = None;
    let mut identities = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--identity" => identities.push(identity_value(&mut args)?),
            "--after-failed" => {
                let run = next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--after-failed".to_owned(),
                    },
                )?;
                if after_failed.replace(run).is_some() {
                    return Err(CliParseError::InvalidArguments(
                        "`release run` takes one `--after-failed <run>`".into(),
                    ));
                }
            }
            "--to" => {
                to = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--to".to_owned(),
                    },
                )?);
            }
            "--version" => {
                version_override = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--version".to_owned(),
                    },
                )?);
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Release),
        }
    }

    if after_failed.is_some() && (version_override.is_none() || to.is_none()) {
        return Err(CliParseError::InvalidArguments(
            "`release run --after-failed` requires `--version <patch>` and `--to <stage>` (at most certify)".into(),
        ));
    }
    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Run {
            to,
            version_override,
            after_failed,
            identities,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

/// A release Run id is positional. The retired `--allow-stale` prepared-state
/// resume has no Run to name, so it fails with the replacement instead.
fn parse_release_resume<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut run: Option<String> = None;

    while let Some(arg) = args.next() {
        match common.take(&arg, &mut args, HelpTopic::Release)? {
            CommonFlag::Help(topic) => return Ok(Command::Help(topic)),
            CommonFlag::Consumed => continue,
            CommonFlag::Unclaimed => {}
        }
        match arg.as_str() {
            other if other.starts_with("--") => return Err(unknown_argument(other)),
            other => {
                if run.replace(other.to_owned()).is_some() {
                    return Err(CliParseError::InvalidArguments(
                        "`effigy release resume` takes one release Run id".to_owned(),
                    ));
                }
            }
        }
    }

    let Some(run) = run else {
        return Err(CliParseError::InvalidArguments(
            "`effigy release resume` needs the release Run id to continue, for example `effigy release resume <run>`; `effigy release status` shows the active Run. The pre-v0.15 prepared-state resume is retired with `release prepare` (contract 054 §5)".to_owned(),
        ));
    };

    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::ResumeRun { run },
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

fn parse_release_settle<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut run = None;
    while let Some(arg) = args.next() {
        match common.take(&arg, &mut args, HelpTopic::Release)? {
            CommonFlag::Help(topic) => return Ok(Command::Help(topic)),
            CommonFlag::Consumed => continue,
            CommonFlag::Unclaimed => {}
        }
        match arg.as_str() {
            other if other.starts_with('-') => return Err(unknown_argument(other)),
            other if run.is_none() => run = Some(other.to_owned()),
            _ => {
                return Err(CliParseError::InvalidArguments(
                    "`release settle` takes one Run id".into(),
                ))
            }
        }
    }
    let run = run
        .ok_or_else(|| CliParseError::InvalidArguments("`release settle` needs a Run id".into()))?;
    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Settle { run },
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

fn parse_release_approve<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut run: Option<String> = None;

    while let Some(arg) = args.next() {
        match common.take(&arg, &mut args, HelpTopic::Release)? {
            CommonFlag::Help(topic) => return Ok(Command::Help(topic)),
            CommonFlag::Consumed => continue,
            CommonFlag::Unclaimed => {}
        }
        match arg.as_str() {
            other if other.starts_with("--") => return Err(unknown_argument(other)),
            other => {
                if run.replace(other.to_owned()).is_some() {
                    return Err(CliParseError::InvalidArguments(
                        "`effigy release approve` takes one release Run id".to_owned(),
                    ));
                }
            }
        }
    }

    let Some(run) = run else {
        return Err(CliParseError::InvalidArguments(
            "`effigy release approve` needs the release Run id waiting at an approval checkpoint; `effigy release status` shows it".to_owned(),
        ));
    };

    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Approve { run },
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

/// `effigy release decide <run> --published|--not-published` records the
/// operator's ruling on a publish whose outcome is unknown (contract 054 §7).
fn parse_release_decide<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut run: Option<String> = None;
    let mut published: Option<bool> = None;

    while let Some(arg) = args.next() {
        match common.take(&arg, &mut args, HelpTopic::Release)? {
            CommonFlag::Help(topic) => return Ok(Command::Help(topic)),
            CommonFlag::Consumed => continue,
            CommonFlag::Unclaimed => {}
        }
        match arg.as_str() {
            "--published" => {
                if published.replace(true).is_some() {
                    return Err(CliParseError::InvalidArguments(
                        "`effigy release decide` takes one of `--published` or `--not-published`"
                            .to_owned(),
                    ));
                }
            }
            "--not-published" => {
                if published.replace(false).is_some() {
                    return Err(CliParseError::InvalidArguments(
                        "`effigy release decide` takes one of `--published` or `--not-published`"
                            .to_owned(),
                    ));
                }
            }
            other if other.starts_with('-') => return Err(unknown_argument(other)),
            other => {
                if run.replace(other.to_owned()).is_some() {
                    return Err(CliParseError::InvalidArguments(
                        "`effigy release decide` takes one release Run id".to_owned(),
                    ));
                }
            }
        }
    }

    let Some(run) = run else {
        return Err(CliParseError::InvalidArguments(
            "`effigy release decide` needs the release Run id stopped at `awaiting-decision`; `effigy release status` shows it"
                .to_owned(),
        ));
    };
    let Some(published) = published else {
        return Err(CliParseError::InvalidArguments(
            "`effigy release decide` needs `--published` or `--not-published`: the operator records whether the candidate reached the destination before the Run continues"
                .to_owned(),
        ));
    };

    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Decide { run, published },
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

/// `effigy release abort [<run>] [--yes]`: the Run is optional, and defaults to
/// this checkout's active release Run. `--yes` confirms the discard.
fn parse_release_abort<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut run: Option<String> = None;
    let mut yes = false;

    while let Some(arg) = args.next() {
        match common.take(&arg, &mut args, HelpTopic::Release)? {
            CommonFlag::Help(topic) => return Ok(Command::Help(topic)),
            CommonFlag::Consumed => continue,
            CommonFlag::Unclaimed => {}
        }
        match arg.as_str() {
            "--yes" => yes = true,
            other if other.starts_with('-') => return Err(unknown_argument(other)),
            other => {
                if run.replace(other.to_owned()).is_some() {
                    return Err(CliParseError::InvalidArguments(
                        "`effigy release abort` takes at most one release Run id".to_owned(),
                    ));
                }
            }
        }
    }

    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Abort { run, yes },
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

fn parse_release_receipt<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut run: Option<String> = None;

    while let Some(arg) = args.next() {
        match common.take(&arg, &mut args, HelpTopic::Release)? {
            CommonFlag::Help(topic) => return Ok(Command::Help(topic)),
            CommonFlag::Consumed => continue,
            CommonFlag::Unclaimed => {}
        }
        match arg.as_str() {
            other if other.starts_with("--") => return Err(unknown_argument(other)),
            other => {
                if run.replace(other.to_owned()).is_some() {
                    return Err(CliParseError::InvalidArguments(
                        "`effigy release receipt` takes one release Run id".to_owned(),
                    ));
                }
            }
        }
    }

    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Receipt { run },
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

fn parse_release_plan<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut version_override: Option<String> = None;
    let mut identities = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--identity" => identities.push(identity_value(&mut args)?),
            "--version" => {
                version_override = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--version".to_owned(),
                    },
                )?);
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Release),
        }
    }

    Ok(Command::Release(ReleaseArgs {
        subcommand: ReleaseSubcommand::Plan {
            version_override,
            identities,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
        task_platform: None,
    }))
}

/// One `--identity <name>` value. The flag repeats to select several.
fn identity_value(args: &mut impl Iterator<Item = String>) -> Result<String, CliParseError> {
    let name = next_required_value(
        args,
        CliParseError::MissingFlagValue {
            flag: "--identity".to_owned(),
        },
    )?;
    let name = name.trim();
    if name.is_empty() || name.starts_with('-') {
        return Err(CliParseError::MissingFlagValue {
            flag: "--identity".to_owned(),
        });
    }
    Ok(name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<ReleaseSubcommand, CliParseError> {
        parse_release_command(args.iter().map(|arg| (*arg).to_owned())).map(|command| match command
        {
            Command::Release(args) => args.subcommand,
            other => panic!("expected a release command, got {other:?}"),
        })
    }

    #[test]
    fn release_identity_repeats_on_status_plan_and_run() {
        let flags = ["--identity", "rust", "--identity", "ts"];
        let expected = vec!["rust".to_owned(), "ts".to_owned()];
        for verb in ["status", "--plan", "run"] {
            let args = [&[verb][..], &flags].concat();
            let identities = match parse(&args).expect("parse --identity") {
                ReleaseSubcommand::Status { identities, .. }
                | ReleaseSubcommand::Plan { identities, .. }
                | ReleaseSubcommand::Run { identities, .. } => identities,
                other => panic!("unexpected subcommand {other:?}"),
            };
            assert_eq!(identities, expected, "{verb}");
        }
    }

    #[test]
    fn release_identity_needs_a_name_and_continuations_take_none() {
        for args in [
            &["run", "--identity"][..],
            &["run", "--identity", " "],
            &["status", "--identity", "--json"],
        ] {
            assert!(
                matches!(parse(args), Err(CliParseError::MissingFlagValue { .. })),
                "{args:?}"
            );
        }
        for verb in ["resume", "approve", "decide", "abort", "receipt", "gates"] {
            assert!(parse(&[verb, "--identity", "rust"]).is_err(), "{verb}");
        }
    }
}
