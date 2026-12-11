use std::path::PathBuf;

use crate::{unknown_argument, CliParseError, Command};

/// The environment name a task run reads its lock wait from. `--lock-wait-ms`
/// is exported under this name so every nested Effigy a task step starts
/// inherits the same wait (effigy#1018).
pub const LOCK_WAIT_ENV: &str = "EFFIGY_LOCK_WAIT_MS";

/// The environment name an explicit `--platform` is exported under, so a
/// nested Effigy invocation (a run-array child process, a release gate
/// task) resolves the operator's platform instead of its own manifest
/// platform. A nested invocation's own `--platform` flag wins over it.
pub const PLATFORM_ENV: &str = "EFFIGY_PLATFORM";

const LOCK_WAIT_SUPPORTED_FORMS: &str = "`--lock-wait-ms` applies to a task or a skill run: `effigy --lock-wait-ms <MS> <task>` or `effigy --lock-wait-ms <MS> skill run <skill>/<task>`";

pub use effigy_core::task_args::GlobalCliOptions;

pub fn strip_global_cli_flags(
    args: Vec<String>,
) -> Result<(Vec<String>, GlobalCliOptions), CliParseError> {
    let mut stripped = Vec::with_capacity(args.len());
    let mut options = GlobalCliOptions::default();
    let mut args = args.into_iter();
    let mut parsing_leading_globals = true;

    while let Some(arg) = args.next() {
        if !parsing_leading_globals {
            stripped.push(arg);
            stripped.extend(args);
            break;
        }

        match arg.as_str() {
            "--json" => options.json_mode = true,
            "--verbose" => options.verbose = true,
            "--repo" => {
                options.repo_override = Some(PathBuf::from(args.next().ok_or(
                    CliParseError::MissingFlagValue {
                        flag: "--repo".to_owned(),
                    },
                )?));
            }
            "--env-schema" => {
                options.task_env_schema = Some(PathBuf::from(args.next().ok_or(
                    CliParseError::MissingFlagValue {
                        flag: "--env-schema".to_owned(),
                    },
                )?));
            }
            "--host-run-request-id" => {
                return Err(CliParseError::InvalidArguments(
                    crate::RETIRED_HOST_RUN_REQUEST_ID.to_owned(),
                ));
            }
            "--run-id" => {
                if options.run_id.is_some() {
                    return Err(CliParseError::InvalidArguments(
                        "`--run-id` may be supplied only once".to_owned(),
                    ));
                }
                options.run_id = Some(args.next().ok_or(CliParseError::MissingFlagValue {
                    flag: "--run-id".to_owned(),
                })?);
            }
            "--verbose-root" => options.task_verbose_root = true,
            "--lock-wait-ms" => {
                let wait = args.next().ok_or(CliParseError::MissingFlagValue {
                    flag: "--lock-wait-ms".to_owned(),
                })?;
                options.task_lock_wait_ms = Some(wait.trim().parse::<u64>().map_err(|_| {
                    CliParseError::InvalidArguments(format!(
                        "`--lock-wait-ms` takes a non-negative integer millisecond count, not `{wait}`"
                    ))
                })?);
            }
            "--platform" => {
                let value = args.next().ok_or(CliParseError::MissingFlagValue {
                    flag: "--platform".to_owned(),
                })?;
                options.task_platform = Some(parse_platform(&value)?);
            }
            other if other.starts_with("--platform=") => {
                options.task_platform = Some(parse_platform(&other[11..])?);
            }
            "--plan" => options.task_plan = true,
            "--help" | "-h" => {
                parsing_leading_globals = false;
                stripped.push(arg);
            }
            "--version" => {
                parsing_leading_globals = false;
                stripped.push(arg);
            }
            "--" => {
                parsing_leading_globals = false;
                stripped.push(arg);
            }
            other if other.starts_with('-') => return Err(unknown_argument(other)),
            _ => {
                parsing_leading_globals = false;
                stripped.push(arg);
            }
        }
    }

    Ok((stripped, options))
}

/// Exports `--lock-wait-ms` as `EFFIGY_LOCK_WAIT_MS` for this process and
/// every child it spawns, so a nested `effigy <selector>` a task step runs
/// waits on the same lock as the outer run. Only an explicit flag writes the
/// variable: an inherited value stays unless the flag names a wait.
///
/// The flag's value is validated by `strip_global_cli_flags`. Call once,
/// before any task runs and while the process is still single-threaded.
pub fn export_lock_wait_env(options: &GlobalCliOptions) {
    if let Some(wait) = options.task_lock_wait_ms {
        std::env::set_var(LOCK_WAIT_ENV, wait.to_string());
    }
}

/// Exports an explicit `--platform` for nested Effigy invocations, like
/// [`export_lock_wait_env`] exports the lock wait. Only an explicit flag
/// (or an already-inherited value) writes the variable.
pub fn export_platform_env(options: &GlobalCliOptions) {
    if let Some(platform) = options.task_platform.as_ref() {
        export_platform_value(platform);
    }
}

/// Exports one platform value for nested Effigy invocations.
pub fn export_platform_value(platform: &str) {
    std::env::set_var(PLATFORM_ENV, platform);
}

/// Fills `options.task_platform` from [`PLATFORM_ENV`] when the invocation
/// named no `--platform` itself and its command form accepts one (`eligible`:
/// a task or a release command). An explicit flag always wins. The variable
/// is only ever written from a validated `--platform`, so a value that does
/// not parse is refused like a bad flag.
pub fn apply_inherited_platform_env(
    options: &mut GlobalCliOptions,
    eligible: bool,
) -> Result<(), CliParseError> {
    if !eligible || options.task_platform.is_some() {
        return Ok(());
    }
    let inherited = match std::env::var(PLATFORM_ENV) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => return Ok(()),
    };
    options.task_platform = Some(parse_platform(inherited.trim())?);
    Ok(())
}

pub(super) fn strip_global_json_flags(args: Vec<String>) -> (Vec<String>, bool) {
    let mut stripped = Vec::with_capacity(args.len());
    let mut json_mode = false;
    let mut passthrough_mode = false;
    for arg in args {
        if arg == "--" {
            passthrough_mode = true;
            stripped.push(arg);
            continue;
        }
        if !passthrough_mode && arg == "--json" {
            json_mode = true;
            continue;
        }
        stripped.push(arg);
    }
    (stripped, json_mode)
}

pub fn apply_global_cli_options(
    mut cmd: Command,
    options: &GlobalCliOptions,
) -> Result<Command, CliParseError> {
    // Task arguments retain their original boundaries; globals travel separately.
    if let Command::Task(task) = &mut cmd {
        if options.run_id.is_some()
            && task.name.rsplit('/').next().unwrap_or(&task.name) != "test"
            && effigy_core::builtin_tasks::is_builtin_task_name(
                task.name.rsplit('/').next().unwrap_or(&task.name),
            )
        {
            return Err(CliParseError::InvalidArguments(
                "`--run-id` names one repository task run: `effigy --run-id <key> <task>`"
                    .to_owned(),
            ));
        }
        task.options = Some(options.clone());
        return Ok(cmd);
    }
    if options.task_lock_wait_ms.is_some()
        && !matches!(&cmd, Command::Skill(args) if matches!(args.subcommand, crate::SkillSubcommand::Run { .. }))
    {
        return Err(CliParseError::InvalidArguments(
            LOCK_WAIT_SUPPORTED_FORMS.to_owned(),
        ));
    }
    if let Some(platform) = options.task_platform.clone() {
        // A release invocation carries the explicit platform into its gate
        // tasks; every other non-task form keeps refusing it.
        match &mut cmd {
            Command::Release(args) => args.task_platform = Some(platform),
            _ => return Err(unknown_argument("--platform")),
        }
    }
    if options.task_plan {
        return Err(unknown_argument("--plan"));
    }
    if let Some(repo_override) = options.repo_override.as_ref() {
        match &mut cmd {
            Command::Bundle(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Changelog(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Fmt(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Deploy(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Deps(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Secrets(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Defer(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Exec(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::State(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Workspace(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Service(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Rhai(_) => return Err(unknown_argument("--repo")),
            Command::Skill(args) => match &mut args.subcommand {
                crate::SkillSubcommand::Run {
                    repo_override: slot,
                    ..
                } => {
                    slot.get_or_insert_with(|| repo_override.clone());
                }
                crate::SkillSubcommand::Tasks { .. } => return Err(unknown_argument("--repo")),
            },
            Command::Docs(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Contracts(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Container(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Release(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Doctor(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Tasks(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Runs(args) => {
                args.repo_override
                    .get_or_insert_with(|| repo_override.clone());
            }
            Command::Task(_) => unreachable!("tasks return above"),
            Command::Version
            | Command::Bootstrap(_)
            | Command::Uninstall(_)
            | Command::Gateway(_)
            | Command::InternalGateway(_)
            | Command::InternalGuestProbe(_)
            | Command::InternalScriptRun(_)
            | Command::InternalContainerLeaseReaper(_) => return Err(unknown_argument("--repo")),
            Command::Help(_) | Command::HelpGroup(_) => {}
        }
    }

    if options.task_verbose_root {
        return Err(unknown_argument("--verbose-root"));
    }
    if options.task_env_schema.is_some() {
        return Err(unknown_argument("--env-schema"));
    }

    if options.run_id.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`--run-id` names one repository task run: `effigy --run-id <key> <task>`".to_owned(),
        ));
    }

    if options.json_mode {
        if let Command::Skill(args) = &cmd {
            if args.stdio_passthrough() {
                return Err(CliParseError::InvalidArguments(
                    "`--json` and `--stdio passthrough` are incompatible: JSON mode lets Effigy own a versioned envelope while passthrough lets the task own raw stdio; choose one".to_owned(),
                ));
            }
        }
        cmd = apply_global_json_flag(cmd, true);
    }

    Ok(cmd)
}

pub(super) fn apply_global_json_flag(mut cmd: Command, json_mode: bool) -> Command {
    if !json_mode {
        return cmd;
    }

    match &mut cmd {
        Command::Version => {}
        Command::Bundle(args) => args.output_json = true,
        Command::Deploy(args) => args.output_json = true,
        Command::Deps(args) => args.output_json = true,
        Command::Secrets(args) => args.output_json = true,
        Command::Defer(args) => args.output_json = true,
        Command::Exec(args) => args.output_json = true,
        Command::State(args) => args.output_json = true,
        Command::Workspace(args) => args.output_json = true,
        Command::Gateway(args) => args.output_json = true,
        Command::Service(args) => args.output_json = true,
        Command::Task(task) => {
            task.options
                .get_or_insert_with(GlobalCliOptions::default)
                .json_mode = true;
        }
        Command::Changelog(args) => args.output_json = true,
        Command::Fmt(args) => args.output_json = true,
        Command::Rhai(args) => args.output_json = true,
        Command::Skill(args) => args.output_json = true,
        Command::Docs(args) => args.output_json = true,
        Command::Contracts(args) => args.output_json = true,
        Command::Container(args) => args.output_json = true,
        Command::Bootstrap(args) => args.output_json = true,
        Command::Uninstall(args) => args.output_json = true,
        Command::Release(args) => args.output_json = true,
        Command::Tasks(args) => args.output_json = true,
        Command::Runs(args) => args.output_json = true,
        Command::Doctor(args) => args.output_json = true,
        Command::InternalGateway(_) => {}
        Command::InternalGuestProbe(_) => {}
        Command::InternalScriptRun(_) => {}
        Command::InternalContainerLeaseReaper(_) => {}
        Command::Help(_) | Command::HelpGroup(_) => {}
    }
    cmd
}

pub(super) fn command_requests_json(cmd: &Command, global_json_mode: bool) -> bool {
    if global_json_mode {
        return true;
    }
    match cmd {
        Command::Version => false,
        Command::Bundle(args) => args.output_json,
        Command::Deploy(args) => args.output_json,
        Command::Deps(args) => args.output_json,
        Command::Secrets(args) => args.output_json,
        Command::Defer(args) => args.output_json,
        Command::Exec(args) => args.output_json,
        Command::State(args) => args.output_json,
        Command::Workspace(args) => args.output_json,
        Command::Gateway(args) => args.output_json,
        Command::Service(args) => args.output_json,
        Command::Changelog(args) => args.output_json,
        Command::Fmt(args) => args.output_json,
        Command::Rhai(args) => args.output_json,
        Command::Skill(args) => args.output_json,
        Command::Docs(args) => args.output_json,
        Command::Contracts(args) => args.output_json,
        Command::Container(args) => args.output_json,
        Command::Bootstrap(args) => args.output_json,
        Command::Uninstall(args) => args.output_json,
        Command::Release(args) => args.output_json,
        Command::Tasks(args) => args.output_json,
        Command::Runs(args) => args.output_json,
        Command::Doctor(args) => args.output_json,
        Command::Task(task) => match &task.options {
            Some(options) => {
                options.json_mode
                    || (effigy_core::builtin_tasks::is_builtin_task_name(
                        task.name.rsplit('/').next().unwrap_or(&task.name),
                    ) && runtime_flag_present_before_passthrough(&task.args, "--json"))
                    || task
                        .args
                        .iter()
                        .take_while(|arg| {
                            effigy_core::task_args::COMPAT_TRAILING_FLAGS.contains(&arg.as_str())
                        })
                        .any(|arg| arg == "--json")
            }
            None => runtime_flag_present_before_passthrough(&task.args, "--json"),
        },
        Command::InternalGateway(_) => false,
        Command::InternalGuestProbe(_) => false,
        Command::InternalScriptRun(_) => false,
        Command::InternalContainerLeaseReaper(_) => false,
        Command::Help(_) | Command::HelpGroup(_) => false,
    }
}

pub fn runtime_flag_present_before_passthrough(args: &[String], flag: &str) -> bool {
    args.iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| arg == flag)
}

#[cfg(test)]
mod progress_verbose_tests {
    use super::*;

    #[test]
    fn leading_verbose_is_global_and_task_arguments_stay_untouched() {
        let (args, options) =
            strip_global_cli_flags(vec!["--verbose".into(), "container".into(), "up".into()])
                .unwrap();
        assert!(options.verbose);
        assert_eq!(args, ["container", "up"]);
        let (args, options) =
            strip_global_cli_flags(vec!["build".into(), "--verbose".into()]).unwrap();
        assert!(!options.verbose);
        assert_eq!(args, ["build", "--verbose"]);
    }
}

#[cfg(test)]
mod lock_wait_flag_tests {
    use crate::{parse_command, CliParseError, Command, SkillSubcommand};

    #[test]
    fn builtin_task_globals_do_not_reconstruct_arguments() {
        let command = crate::parse_command(
            [
                "--json",
                "--repo",
                "/checkout",
                "catalog/config",
                "completion",
                "--export",
                "bash",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .unwrap();
        let crate::Command::Task(task) = command else {
            panic!("expected task route")
        };
        assert_eq!(task.args, ["completion", "--export", "bash"]);
        let options = task.options.unwrap();
        assert!(options.json_mode);
        assert_eq!(
            options.repo_override.as_deref(),
            Some(std::path::Path::new("/checkout"))
        );
    }

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn lock_wait_flag_is_accepted_before_a_skill_run() {
        let command = parse_command(argv(&[
            "--lock-wait-ms",
            "600000",
            "skill",
            "run",
            "--path",
            "/opt/skills/example",
            "example/check",
        ]))
        .expect("skill run takes the lock wait");
        assert!(
            matches!(
                command,
                Command::Skill(ref args) if matches!(args.subcommand, SkillSubcommand::Run { .. })
            ),
            "{command:?}"
        );
    }

    #[test]
    fn lock_wait_flag_is_refused_with_its_supported_forms_where_it_cannot_apply() {
        let error = parse_command(argv(&[
            "--lock-wait-ms",
            "5",
            "skill",
            "tasks",
            "--path",
            "/opt/skills/example",
        ]))
        .expect_err("skill tasks runs no task");
        let message = error.to_string();
        assert!(message.contains("skill run"), "{message}");
        assert!(!message.contains("unknown argument"), "{message}");
    }

    #[test]
    fn lock_wait_flag_must_name_a_millisecond_count() {
        let error = crate::strip_global_cli_flags(argv(&["--lock-wait-ms", "soon", "build"]))
            .expect_err("a non-numeric wait is refused at parse time");
        assert!(
            matches!(error, CliParseError::InvalidArguments(ref message) if message.contains("non-negative")),
            "{error:?}"
        );
    }
}

fn parse_platform(value: &str) -> Result<String, CliParseError> {
    let requirement = barge::run::PlatformRequirement::parse(value)
        .map_err(|error| CliParseError::InvalidArguments(format!("invalid --platform: {error}")))?;
    let mut platform = requirement.platform.to_string();
    if let Some((_, needs)) = value.split_once('+') {
        platform.push('+');
        platform.push_str(needs);
    }
    Ok(platform)
}

#[cfg(test)]
mod platform_tests {
    use super::*;

    #[test]
    fn platform_options_validate_and_refuse_non_tasks() {
        for args in [
            vec!["--platform", "linux", "build"],
            vec!["--platform=linux", "build"],
        ] {
            let (remaining, options) =
                strip_global_cli_flags(args.into_iter().map(str::to_owned).collect())
                    .expect("valid");
            assert_eq!(remaining, ["build"]);
            assert_eq!(options.task_platform.as_deref(), Some("linux-any"));
        }
        for (input, expected) in [
            ("any+display", "any+display".to_owned()),
            ("linux-x86_64+gpu", "linux-x86_64+gpu".to_owned()),
            ("linux+label=oxide", "linux-any+label=oxide".to_owned()),
            (
                "host+cores=8+memory=16g",
                format!(
                    "{}-{}+cores=8+memory=16g",
                    if cfg!(target_os = "macos") {
                        "darwin"
                    } else {
                        std::env::consts::OS
                    },
                    std::env::consts::ARCH
                ),
            ),
        ] {
            let args = vec!["--platform".into(), input.into(), "build".into()];
            let (remaining, options) = strip_global_cli_flags(args).expect("valid requirement");
            assert_eq!(remaining, ["build"]);
            assert_eq!(options.task_platform.as_deref(), Some(expected.as_str()));
        }
        for (architecture, expected) in [
            ("arm64", "any-aarch64"),
            ("aarch64", "any-aarch64"),
            ("x86_64", "any-x86_64"),
            ("amd64", "any-x86_64"),
        ] {
            let args = vec!["--platform".into(), architecture.into(), "build".into()];
            let (remaining, options) = strip_global_cli_flags(args).expect("bare architecture");
            assert_eq!(remaining, ["build"]);
            assert_eq!(options.task_platform.as_deref(), Some(expected));
        }
        for args in [
            vec!["--platform"],
            vec!["--platform", "bogus", "build"],
            vec!["--platform=bogus", "build"],
            vec!["--platform", "linux+dispaly", "build"],
            vec!["--platform=linux+cores=0", "build"],
        ] {
            assert!(strip_global_cli_flags(args.into_iter().map(str::to_owned).collect()).is_err());
        }
        let (_, options) =
            strip_global_cli_flags(vec!["--platform=linux".into(), "--version".into()])
                .expect("flags");
        assert!(apply_global_cli_options(Command::Version, &options).is_err());
    }

    #[test]
    fn platform_is_carried_into_a_release_invocation() {
        let (_, mut options) =
            strip_global_cli_flags(vec!["--platform=local".into(), "release".into()])
                .expect("flags");
        let applied = apply_global_cli_options(
            Command::Release(crate::ReleaseArgs {
                subcommand: crate::ReleaseSubcommand::Gates,
                repo_override: None,
                output_json: false,
                task_platform: None,
            }),
            &options,
        )
        .expect("a release invocation accepts --platform");
        match applied {
            Command::Release(args) => {
                assert_eq!(args.task_platform.as_deref(), Some("local"));
            }
            other => panic!("expected release command, got {other:?}"),
        }
        // Without the flag the release keeps no platform.
        options.task_platform = None;
        assert!(apply_global_cli_options(Command::Version, &options).is_ok());
    }

    #[test]
    fn an_inherited_platform_env_fills_only_an_absent_flag_on_eligible_forms() {
        std::env::set_var(PLATFORM_ENV, "local");
        let mut inherited = GlobalCliOptions::default();
        apply_inherited_platform_env(&mut inherited, true).expect("inherit");
        assert_eq!(inherited.task_platform.as_deref(), Some("local"));

        // An explicit flag on this invocation wins over the inherited value.
        let mut flagged = GlobalCliOptions {
            task_platform: Some("linux-any".to_owned()),
            ..GlobalCliOptions::default()
        };
        apply_inherited_platform_env(&mut flagged, true).expect("flag wins");
        assert_eq!(flagged.task_platform.as_deref(), Some("linux-any"));

        // A form that refuses `--platform` never sees the inherited value.
        let mut ineligible = GlobalCliOptions::default();
        apply_inherited_platform_env(&mut ineligible, false).expect("ineligible");
        assert_eq!(ineligible.task_platform, None);
        std::env::remove_var(PLATFORM_ENV);
    }
}
