use crate::{
    BoundedExecLimits, Command, ContainerArgs, ContainerCacheSubcommand,
    ContainerProfileSubcommand, ContainerSubcommand, ContainerVolumeSubcommand, HelpTopic,
};

use crate::value_parsing::next_required_value;

use super::common::{shared_flag_arm, shared_output_flag_arm, CommonArgs, CommonFlag};
use super::container_data::parse_container_data;
use super::{unknown_argument, CliParseError};

const FS_RELAY: &str = "__fs-relay";

const CONTAINER_EJECT_RETIRED_ERROR: &str = "`effigy container eject` is retired in v0.15 with `compose_file`: generated Compose stays internal. Run `effigy container render <NAME>` to read the exact render, and customise a service with a project catalog fragment under `infra/dev/catalog/`";

const NAMED_CONTAINER_RETIRE_ERROR: &str = "`effigy container <NAME> retire` is unsupported; use `effigy container retire` for the checkout or `effigy container retire --scope <TOKEN>` for one recorded scope";

pub(super) fn parse_container_command<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    const ACTIONS: [&str; 20] = [
        "up", "down", "status", "stats", "logs", "restart", "shell", "reset", "cache", "volume",
        "data", "profile", "eject", "hosts", "retire", "prune", "scope", "render", "migrate",
        FS_RELAY,
    ];

    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Ok(Command::Help(HelpTopic::Container));
    };

    if matches!(first.as_str(), "--help" | "-h") {
        return Ok(Command::Help(HelpTopic::Container));
    }

    let (name, action) = if ACTIONS.contains(&first.as_str()) {
        (None, first)
    } else {
        let Some(action) = args.next() else {
            return Err(unknown_argument(first));
        };
        (Some(first), action)
    };

    match action.as_str() {
        "render" => parse_container_render(name, args, |name| ContainerSubcommand::Render { name }),
        // Internal: the stack-owned file-event relay's own process. It takes
        // only a name and `--repo`, as `render` does.
        FS_RELAY => {
            parse_container_render(name, args, |name| ContainerSubcommand::FsRelay { name })
        }
        "migrate" => {
            parse_container_render(name, args, |name| ContainerSubcommand::Migrate { name })
        }
        "up" => parse_container_up(name, args),
        "down" => parse_container_down(name, args),
        "status" => parse_container_status(name, args),
        "stats" => parse_container_stats(name, args),
        "logs" => parse_container_logs(name, args),
        "restart" => parse_container_restart(name, args),
        "shell" => parse_container_shell(name, args),
        "reset" => parse_container_reset(name, args),
        "cache" => parse_container_cache(name, args),
        "volume" => parse_container_volume(name, args),
        "profile" => parse_container_profile(name, args),
        "data" => parse_container_data(name, args),
        "eject" => Err(CliParseError::InvalidArguments(
            CONTAINER_EJECT_RETIRED_ERROR.to_owned(),
        )),
        "scope" => parse_container_scope(name, args),
        "hosts" => parse_container_hosts(name, args),
        "retire" => parse_container_retire(name, args),
        "prune" => parse_container_prune(name, args),
        other => Err(unknown_argument(other)),
    }
}

fn parse_container_up<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut attach = false;
    let mut detach = false;
    let mut no_vm_cache_drop = false;
    let mut require_fresh_volumes = false;
    let mut system: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--attach" => attach = true,
            "--detach" => detach = true,
            "--no-vm-cache-drop" => no_vm_cache_drop = true,
            "--require-fresh-volumes" => require_fresh_volumes = true,
            "--system" => system = Some(parse_system_selector(&mut args, name.as_deref())?),
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Up {
            name,
            system,
            attach,
            detach,
            no_vm_cache_drop,
            require_fresh_volumes,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_down<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut global = false;
    let mut system: Option<String> = None;
    let mut project: Option<String> = None;
    let mut profile: Option<String> = None;
    let mut volumes = false;
    let mut no_vm_cache_drop = false;
    let mut expect_lease_id: Option<String> = None;
    let mut expect_lease_revision: Option<u64> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--global" => global = true,
            "--system" => system = Some(parse_system_selector(&mut args, name.as_deref())?),
            "--project" => {
                project = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--project".to_owned(),
                    },
                )?)
            }
            "--profile" => {
                profile = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--profile".to_owned(),
                    },
                )?)
            }
            "--volumes" => volumes = true,
            "--no-vm-cache-drop" => no_vm_cache_drop = true,
            "--expect-lease-id" => {
                expect_lease_id = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--expect-lease-id".to_owned(),
                    },
                )?)
            }
            "--expect-lease-revision" => {
                let raw = next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--expect-lease-revision".to_owned(),
                    },
                )?;
                let parsed = raw.trim().parse::<u64>().map_err(|_| {
                    CliParseError::InvalidArguments(format!(
                        "`--expect-lease-revision` expects a non-negative integer, got `{raw}`"
                    ))
                })?;
                expect_lease_revision = Some(parsed);
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    let expect_lease_id = non_blank_down_flag("--expect-lease-id", expect_lease_id)?;
    if expect_lease_revision.is_some() && expect_lease_id.is_none() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container down --expect-lease-revision` requires `--expect-lease-id <ID>`"
                .to_owned(),
        ));
    }
    if global && expect_lease_id.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container down --global` does not accept `--expect-lease-id`; lease fencing applies to one stack".to_owned(),
        ));
    }

    if global && name.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> down` does not accept `--global`; use `effigy container down --global` for cross-project shutdown".to_owned(),
        ));
    }
    if global && system.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container down --global` does not accept `--system`; it stops every project, not one system".to_owned(),
        ));
    }

    let project = non_blank_down_flag("--project", project)?;
    let profile = non_blank_down_flag("--profile", profile)?;
    if project.is_some() || profile.is_some() || volumes {
        if expect_lease_id.is_some() {
            return Err(CliParseError::InvalidArguments(
                "`effigy container down --project <PROJECT> --profile <PROFILE>` does not accept `--expect-lease-id`; lease fencing requires a checkout".to_owned(),
            ));
        }
        validate_down_project_selection(DownProjectSelection {
            name: name.as_deref(),
            system: system.as_deref(),
            global,
            project: project.as_deref(),
            profile: profile.as_deref(),
            volumes,
            repo_override: common.repo_override.is_some(),
        })?;
        return Ok(Command::Container(ContainerArgs {
            subcommand: ContainerSubcommand::Down {
                name: None,
                system: None,
                global: false,
                project,
                profile,
                volumes,
                no_vm_cache_drop,
                expect_lease_id: None,
                expect_lease_revision: None,
            },
            repo_override: common.repo_override,
            output_json: common.output_json,
        }));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Down {
            name,
            system,
            global,
            project: None,
            profile: None,
            volumes: false,
            no_vm_cache_drop,
            expect_lease_id,
            expect_lease_revision,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

/// The `container down --project` selection as the parser read it.
struct DownProjectSelection<'a> {
    name: Option<&'a str>,
    system: Option<&'a str>,
    global: bool,
    project: Option<&'a str>,
    profile: Option<&'a str>,
    volumes: bool,
    repo_override: bool,
}

/// `--project` and `--profile` select one project's stack on one profile, from
/// any directory. They must come together, take no name, system, global or
/// repo selector, and `--volumes` needs both.
fn validate_down_project_selection(
    selection: DownProjectSelection<'_>,
) -> Result<(), CliParseError> {
    let invalid = |message: &str| Err(CliParseError::InvalidArguments(message.to_owned()));
    match (selection.project, selection.profile) {
        (Some(_), None) => {
            return invalid(
                "`effigy container down --project <PROJECT>` also needs `--profile <PROFILE>`",
            )
        }
        (None, Some(_)) => {
            return invalid(
                "`effigy container down --profile <PROFILE>` also needs `--project <PROJECT>`",
            )
        }
        (None, None) if selection.volumes => {
            return invalid(
                "`effigy container down --volumes` needs `--project <PROJECT>` and `--profile <PROFILE>`",
            )
        }
        _ => {}
    }
    if selection.name.is_some() {
        return invalid(
            "`effigy container down --project <PROJECT> --profile <PROFILE>` selects a stack by profile, so it does not take `<NAME>`",
        );
    }
    if selection.system.is_some() {
        return invalid(
            "`effigy container down --project <PROJECT> --profile <PROFILE>` selects a stack by profile, so it does not accept `--system`",
        );
    }
    if selection.global {
        return invalid(
            "`effigy container down --project <PROJECT> --profile <PROFILE>` selects one project, so it does not accept `--global`",
        );
    }
    if selection.repo_override {
        return invalid(
            "`effigy container down --project <PROJECT> --profile <PROFILE>` works from any directory, so it does not accept `--repo`",
        );
    }
    Ok(())
}

fn non_blank_down_flag(flag: &str, value: Option<String>) -> Result<Option<String>, CliParseError> {
    match value {
        None => Ok(None),
        Some(value) if value.trim().is_empty() => Err(CliParseError::InvalidArguments(format!(
            "`{flag}` needs a non-empty value"
        ))),
        Some(value) => Ok(Some(value.trim().to_owned())),
    }
}

fn parse_container_status<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut global = false;
    let mut system: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--global" => global = true,
            "--system" => system = Some(parse_system_selector(&mut args, name.as_deref())?),
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    if global && name.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> status` does not accept `--global`; use `effigy container status --global` for cross-project discovery".to_owned(),
        ));
    }
    if global && system.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container status --global` does not accept `--system`; it discovers every project, not one system".to_owned(),
        ));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Status {
            name,
            system,
            global,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_reset<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut keep_data = false;
    let mut wipe_data = false;
    let mut yes = false;
    let mut no_vm_cache_drop = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--keep-data" => keep_data = true,
            "--wipe-data" => wipe_data = true,
            "--yes" => yes = true,
            "--no-vm-cache-drop" => no_vm_cache_drop = true,
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }
    if keep_data && wipe_data {
        return Err(CliParseError::InvalidArguments(
            "`effigy container reset` does not accept both `--keep-data` and `--wipe-data`"
                .to_owned(),
        ));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Reset {
            name,
            keep_data,
            wipe_data,
            yes,
            no_vm_cache_drop,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_stats<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut global = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--global" => global = true,
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    if name.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> stats` is not supported yet; use `effigy container stats --global` for the bounded cross-project resource view".to_owned(),
        ));
    }
    if !global {
        return Err(CliParseError::InvalidArguments(
            "`effigy container stats` currently requires `--global`; use `effigy container stats --global` for cross-project resource discovery".to_owned(),
        ));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Stats { global },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

/// `render` and `migrate` share one grammar: an optional name, `--repo`, `--json`.
fn parse_container_render<I>(
    mut name: Option<String>,
    args: I,
    subcommand: impl FnOnce(Option<String>) -> ContainerSubcommand,
) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    while let Some(arg) = args.next() {
        match common.take(&arg, &mut args, HelpTopic::Container)? {
            CommonFlag::Help(topic) => return Ok(Command::Help(topic)),
            CommonFlag::Consumed => continue,
            CommonFlag::Unclaimed => {}
        }
        match arg.as_str() {
            other if !other.starts_with('-') && name.is_none() => name = Some(arg),
            _ => return Err(unknown_argument(arg)),
        }
    }
    Ok(Command::Container(ContainerArgs {
        subcommand: subcommand(name),
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_hosts<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    parse_named_container_simple_subcommand(name, args, |name| ContainerSubcommand::Hosts { name })
}

fn parse_container_scope<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    if name.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> scope` is not supported; use `effigy container scope` for checkout identity".to_owned(),
        ));
    }

    let mut args = args.into_iter();
    let mut common = CommonArgs::default();

    while let Some(arg) = args.next() {
        shared_flag_arm!(arg.as_str(), &mut args, common, HelpTopic::Container);
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Scope,
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_retire<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut yes = false;
    let mut dead = false;
    let mut worktree = false;
    let mut keep_data = false;
    let mut scope: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--yes" => yes = true,
            "--dead" => dead = true,
            "--worktree" => worktree = true,
            "--keep-data" => keep_data = true,
            "--scope" => {
                scope = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--scope".to_owned(),
                    },
                )?)
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    if name.is_some() {
        return Err(CliParseError::InvalidArguments(
            NAMED_CONTAINER_RETIRE_ERROR.to_owned(),
        ));
    }

    if dead && scope.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container retire --dead` discovers scopes of deleted checkouts on the selected backend; it cannot be combined with `--scope`".to_owned(),
        ));
    }

    if dead && worktree {
        return Err(CliParseError::InvalidArguments(
            "`effigy container retire --worktree` retires the current scoped worktree; it cannot be combined with `--dead`".to_owned(),
        ));
    }

    if worktree && scope.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container retire --worktree` resolves the worktree's own scope; it cannot be combined with `--scope`".to_owned(),
        ));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Retire {
            name,
            scope,
            dead,
            worktree,
            keep_data,
            yes,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_prune<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    if name.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> prune` is not supported; use `effigy container prune` to sweep ended and orphaned container leases"
                .to_owned(),
        ));
    }

    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut profile: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--profile" => {
                profile = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--profile".to_owned(),
                    },
                )?)
            }
            "--repo" => {
                return Err(CliParseError::InvalidArguments(
                    "`effigy container prune` works from any directory without a manifest, so it does not accept `--repo`"
                        .to_owned(),
                ));
            }
            other => shared_output_flag_arm!(other, common, HelpTopic::Container),
        }
    }

    let profile = non_blank_down_flag("--profile", profile)?;

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Prune { profile },
        repo_override: None,
        output_json: common.output_json,
    }))
}

fn parse_container_cache<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let Some(subcmd) = args.next() else {
        return Err(CliParseError::InvalidArguments(
            "`effigy container cache` requires a subcommand; use `list` or `prune`".to_owned(),
        ));
    };

    match subcmd.as_str() {
        "--help" | "-h" => Ok(Command::Help(HelpTopic::Container)),
        "list" => parse_container_cache_list(name, args),
        "prune" => parse_container_cache_prune(name, args),
        other => Err(unknown_argument(other)),
    }
}

fn parse_container_profile<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    if name.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> profile` is not supported; use `effigy container profile status` for Colima profile sizing, or `effigy container profile repair --system <NAME>` for runtime recovery".to_owned(),
        ));
    }

    let mut args = args.into_iter();
    let Some(subcmd) = args.next() else {
        return Err(CliParseError::InvalidArguments(
            "`effigy container profile` requires a subcommand; use `status`, `resize`, `purge`, `recreate`, `repair`, `reset-runtime`, or `prune-health-pid-files`"
                .to_owned(),
        ));
    };

    match subcmd.as_str() {
        "--help" | "-h" => Ok(Command::Help(HelpTopic::Container)),
        "status" => parse_container_profile_status(args),
        "resize" => parse_container_profile_resize(args),
        "purge" => parse_container_profile_purge(args),
        "recreate" => parse_container_profile_recreate(args),
        "repair" => parse_container_profile_runtime_recovery(args, false),
        "reset-runtime" => parse_container_profile_runtime_recovery(args, true),
        "prune-health-pid-files" => parse_container_profile_prune_health_pid_files(args),
        other => Err(unknown_argument(other)),
    }
}

/// `repair` and `reset-runtime` keep the repository and system selection the
/// retired `effigy system` recovery verbs accepted.
fn parse_container_profile_runtime_recovery<I>(
    args: I,
    reset_runtime: bool,
) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut system: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--system" => system = Some(parse_system_selector(&mut args, None)?),
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    let subcommand = if reset_runtime {
        ContainerProfileSubcommand::ResetRuntime { system }
    } else {
        ContainerProfileSubcommand::Repair { system }
    };

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Profile { subcommand },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

/// `prune-health-pid-files` is machine-level runtime maintenance: it takes a
/// profile and never a repository.
fn parse_container_profile_prune_health_pid_files<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut profile: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--profile" => {
                profile = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--profile".to_owned(),
                    },
                )?)
            }
            other => shared_output_flag_arm!(other, common, HelpTopic::Container),
        }
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Profile {
            subcommand: ContainerProfileSubcommand::PruneHealthPidFiles { profile },
        },
        repo_override: None,
        output_json: common.output_json,
    }))
}

/// `--system <NAME>` selects an environment through `[systems.<NAME>]` instead
/// of naming its container. A directly named container cannot be combined with
/// it.
fn parse_system_selector<I>(
    args: &mut I,
    named_container: Option<&str>,
) -> Result<String, CliParseError>
where
    I: Iterator<Item = String>,
{
    if let Some(name) = named_container {
        return Err(CliParseError::InvalidArguments(format!(
            "`effigy container {name} ...` does not accept `--system`; the container is already named"
        )));
    }
    next_required_value(
        args,
        CliParseError::MissingFlagValue {
            flag: "--system".to_owned(),
        },
    )
}

fn parse_container_volume<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    if name.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> volume` is not supported; use `effigy container volume list` for global Effigy-managed volume inventory".to_owned(),
        ));
    }

    let mut args = args.into_iter();
    let Some(subcmd) = args.next() else {
        return Err(CliParseError::InvalidArguments(
            "`effigy container volume` requires a subcommand; use `list`".to_owned(),
        ));
    };

    match subcmd.as_str() {
        "--help" | "-h" => Ok(Command::Help(HelpTopic::Container)),
        "list" => parse_container_volume_list(args),
        "prune" => parse_container_volume_prune(args),
        other => Err(unknown_argument(other)),
    }
}

fn parse_container_profile_status<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut profile: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--profile" => {
                profile = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--profile".to_owned(),
                    },
                )?)
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Profile {
            subcommand: ContainerProfileSubcommand::Status { profile },
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_profile_recreate<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut profile: Option<String> = None;
    let mut disk_gib: Option<u64> = None;
    let mut yes = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--yes" => yes = true,
            "--disk" => disk_gib = Some(parse_positive_u64(&mut args, "--disk")?),
            "--profile" => {
                profile = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--profile".to_owned(),
                    },
                )?)
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Profile {
            subcommand: ContainerProfileSubcommand::Recreate {
                profile,
                disk_gib,
                yes,
            },
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_profile_purge<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut profile: Option<String> = None;
    let mut yes = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--yes" => yes = true,
            "--profile" => {
                profile = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--profile".to_owned(),
                    },
                )?)
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Profile {
            subcommand: ContainerProfileSubcommand::Purge { profile, yes },
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_positive_u64<I>(args: &mut I, flag: &str) -> Result<u64, CliParseError>
where
    I: Iterator<Item = String>,
{
    let raw = next_required_value(
        args,
        CliParseError::MissingFlagValue {
            flag: flag.to_owned(),
        },
    )?;
    let value = raw.parse::<u64>().map_err(|_| {
        CliParseError::InvalidArguments(format!("`{flag}` must be a positive integer, got `{raw}`"))
    })?;
    if value == 0 {
        return Err(CliParseError::InvalidArguments(format!(
            "`{flag}` must be a positive integer, got `0`"
        )));
    }
    Ok(value)
}

fn parse_container_profile_resize<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut profile: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--profile" => {
                profile = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--profile".to_owned(),
                    },
                )?)
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Profile {
            subcommand: ContainerProfileSubcommand::Resize { profile },
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_volume_list<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut global = false;
    let mut orphans = false;
    let mut dormant = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--global" => global = true,
            "--orphans" => orphans = true,
            "--dormant" => dormant = true,
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    if orphans && !global {
        return Err(CliParseError::InvalidArguments(
            "`effigy container volume list --orphans` requires `--global`; use `--dormant` for repo-scoped stale volumes"
                .to_owned(),
        ));
    }
    if dormant && global {
        return Err(CliParseError::InvalidArguments(
            "`effigy container volume list --dormant` does not accept `--global`; use `--orphans` for global ownerless volumes"
                .to_owned(),
        ));
    }
    if dormant && orphans {
        return Err(CliParseError::InvalidArguments(
            "`effigy container volume list` does not accept both `--orphans` and `--dormant`"
                .to_owned(),
        ));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Volume {
            subcommand: ContainerVolumeSubcommand::List {
                global,
                orphans,
                dormant,
            },
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_volume_prune<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut global = false;
    let mut yes = false;
    let mut orphans = false;
    let mut dormant = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--global" => global = true,
            "--yes" => yes = true,
            "--orphans" => orphans = true,
            "--dormant" => dormant = true,
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    if orphans && !global {
        return Err(CliParseError::InvalidArguments(
            "`effigy container volume prune --orphans` requires `--global`; use `--dormant` for repo-scoped stale volumes"
                .to_owned(),
        ));
    }
    if dormant && global {
        return Err(CliParseError::InvalidArguments(
            "`effigy container volume prune --dormant` does not accept `--global`; use `--orphans` for global ownerless volumes"
                .to_owned(),
        ));
    }
    if dormant && orphans {
        return Err(CliParseError::InvalidArguments(
            "`effigy container volume prune` does not accept both `--orphans` and `--dormant`"
                .to_owned(),
        ));
    }
    if !orphans && !dormant {
        return Err(CliParseError::InvalidArguments(
            "`effigy container volume prune` requires either `--dormant` or `--global --orphans`"
                .to_owned(),
        ));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Volume {
            subcommand: ContainerVolumeSubcommand::Prune {
                global,
                yes,
                orphans,
                dormant,
            },
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_cache_list<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut global = false;
    let mut project: Option<String> = None;
    let mut kind: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--global" => global = true,
            "--project" => {
                project = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--project".to_owned(),
                    },
                )?)
            }
            "--kind" => {
                kind = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--kind".to_owned(),
                    },
                )?)
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    if project.is_some() || kind.is_some() {
        global = true;
    }

    if global && name.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> cache list` does not accept `--global`; use `effigy container cache list --global` for cross-project cache discovery".to_owned(),
        ));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Cache {
            name,
            subcommand: ContainerCacheSubcommand::List {
                global,
                project,
                kind,
            },
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_cache_prune<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut global = false;
    let mut yes = false;
    let mut project: Option<String> = None;
    let mut kind: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--global" => global = true,
            "--yes" => yes = true,
            "--project" => {
                project = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--project".to_owned(),
                    },
                )?)
            }
            "--kind" => {
                kind = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--kind".to_owned(),
                    },
                )?)
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    if project.is_some() || kind.is_some() {
        global = true;
    }

    if global && name.is_some() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> cache prune` does not accept `--global`; use `effigy container cache prune --global` for profile-wide cache cleanup".to_owned(),
        ));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Cache {
            name,
            subcommand: ContainerCacheSubcommand::Prune {
                global,
                yes,
                project,
                kind,
            },
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_logs<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut service: Option<String> = None;
    let mut system: Option<String> = None;
    let mut follow = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--system" => system = Some(parse_system_selector(&mut args, name.as_deref())?),
            "--service" => {
                service = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--service".to_owned(),
                    },
                )?);
            }
            "--follow" => follow = true,
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Logs {
            name,
            system,
            service,
            follow,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

/// `restart <process>...` names at least one environment-owned host process.
fn parse_container_restart<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut processes: Vec<String> = Vec::new();

    while let Some(arg) = args.next() {
        match common.take(&arg, &mut args, HelpTopic::Container)? {
            CommonFlag::Help(topic) => return Ok(Command::Help(topic)),
            CommonFlag::Consumed => continue,
            CommonFlag::Unclaimed => {}
        }
        match arg.as_str() {
            other if other.starts_with('-') => return Err(unknown_argument(other)),
            _ => processes.push(arg),
        }
    }

    if processes.is_empty() {
        return Err(CliParseError::InvalidArguments(
            "`effigy container <NAME> restart` requires at least one host process name".to_owned(),
        ));
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Restart { name, processes },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_container_shell<I>(name: Option<String>, args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();
    let mut service: Option<String> = None;
    let mut command: Option<String> = None;
    let mut bounded = false;
    let mut deadline_ms: Option<u64> = None;
    let mut stdout_limit_bytes: Option<u64> = None;
    let mut stderr_limit_bytes: Option<u64> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bounded" => bounded = true,
            "--service" => {
                service = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--service".to_owned(),
                    },
                )?);
            }
            "--command" => {
                command = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--command".to_owned(),
                    },
                )?);
            }
            "--deadline-ms" => deadline_ms = Some(parse_bounded_u64(&mut args, "--deadline-ms")?),
            "--stdout-limit-bytes" => {
                stdout_limit_bytes = Some(parse_bounded_u64(&mut args, "--stdout-limit-bytes")?);
            }
            "--stderr-limit-bytes" => {
                stderr_limit_bytes = Some(parse_bounded_u64(&mut args, "--stderr-limit-bytes")?);
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Container),
        }
    }

    let limits = if bounded {
        if command.is_none() {
            return Err(CliParseError::InvalidArguments(
                "`effigy container <NAME> shell --bounded` requires `--command <CMD>`".to_owned(),
            ));
        }
        let limits = BoundedExecLimits {
            deadline_ms: deadline_ms.ok_or_else(|| {
                CliParseError::InvalidArguments(
                    "`--bounded` requires `--deadline-ms <MS>`".to_owned(),
                )
            })?,
            stdout_limit_bytes: stdout_limit_bytes.ok_or_else(|| {
                CliParseError::InvalidArguments(
                    "`--bounded` requires `--stdout-limit-bytes <N>`".to_owned(),
                )
            })?,
            stderr_limit_bytes: stderr_limit_bytes.ok_or_else(|| {
                CliParseError::InvalidArguments(
                    "`--bounded` requires `--stderr-limit-bytes <N>`".to_owned(),
                )
            })?,
        };
        limits.validate().map_err(CliParseError::InvalidArguments)?;
        Some(limits)
    } else {
        if deadline_ms.is_some() || stdout_limit_bytes.is_some() || stderr_limit_bytes.is_some() {
            return Err(CliParseError::InvalidArguments(
                "`--deadline-ms`, `--stdout-limit-bytes` and `--stderr-limit-bytes` require `--bounded`"
                    .to_owned(),
            ));
        }
        None
    };

    Ok(Command::Container(ContainerArgs {
        subcommand: ContainerSubcommand::Shell {
            name,
            service,
            command,
            bounded: limits,
        },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_bounded_u64<I>(args: &mut I, flag: &str) -> Result<u64, CliParseError>
where
    I: Iterator<Item = String>,
{
    let raw = next_required_value(
        args,
        CliParseError::MissingFlagValue {
            flag: flag.to_owned(),
        },
    )?;
    raw.parse::<u64>()
        .map_err(|_| CliParseError::InvalidFlagValue {
            flag: flag.to_owned(),
            value: raw,
            expected: "a positive integer".to_owned(),
        })
}

fn parse_named_container_simple_subcommand<I, F>(
    name: Option<String>,
    args: I,
    build: F,
) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
    F: FnOnce(Option<String>) -> ContainerSubcommand,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();

    while let Some(arg) = args.next() {
        shared_flag_arm!(arg.as_str(), &mut args, common, HelpTopic::Container);
    }

    Ok(Command::Container(ContainerArgs {
        subcommand: build(name),
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

#[cfg(test)]
mod tests {
    use crate::{parse_command, Command, ContainerSubcommand};

    fn restart(args: &[&str]) -> Result<ContainerSubcommand, crate::CliParseError> {
        let mut argv = vec!["container", "web", "restart"];
        argv.extend_from_slice(args);
        match parse_command(argv.into_iter().map(str::to_owned))? {
            Command::Container(container) => Ok(container.subcommand),
            other => panic!("unexpected command {other:?}"),
        }
    }

    #[test]
    fn restart_takes_one_or_more_named_processes() {
        match restart(&["api", "farmyard-jobs", "--json"]).expect("restart parses") {
            ContainerSubcommand::Restart { name, processes } => {
                assert_eq!(name.as_deref(), Some("web"));
                assert_eq!(processes, vec!["api", "farmyard-jobs"]);
            }
            other => panic!("unexpected restart shape {other:?}"),
        }
    }

    #[test]
    fn restart_requires_a_process_name() {
        let missing = restart(&[]).expect_err("restart without a process is refused");
        assert!(missing.to_string().contains("process"), "{missing}");
        let option = restart(&["--repo", "."]).expect_err("repo is not a process name");
        assert!(option.to_string().contains("process"), "{option}");
    }

    #[test]
    fn restart_rejects_flags_it_does_not_take() {
        for flag in ["--detach", "--system", "--global", "--follow"] {
            let error = restart(&["api", flag, "web"]).expect_err(flag);
            assert!(
                error.to_string().contains(flag),
                "unexpected refusal for {flag}: {error}"
            );
        }
    }

    fn shell(args: &[&str]) -> Result<ContainerSubcommand, crate::CliParseError> {
        let mut argv = vec!["container", "web", "shell"];
        argv.extend_from_slice(args);
        match parse_command(argv.into_iter().map(str::to_owned))? {
            Command::Container(container) => Ok(container.subcommand),
            other => panic!("unexpected command {other:?}"),
        }
    }

    fn bounded(args: &[&str]) -> Result<crate::BoundedExecLimits, crate::CliParseError> {
        match shell(args)? {
            ContainerSubcommand::Shell {
                bounded: Some(limits),
                ..
            } => Ok(limits),
            other => panic!("expected bounded shell, got {other:?}"),
        }
    }

    #[test]
    fn bounded_shell_parses_explicit_limits() {
        let limits = bounded(&[
            "--command",
            "true",
            "--bounded",
            "--deadline-ms",
            "1500",
            "--stdout-limit-bytes",
            "2048",
            "--stderr-limit-bytes",
            "4096",
        ])
        .expect("bounded limits parse");
        assert_eq!(limits.deadline_ms, 1500);
        assert_eq!(limits.stdout_limit_bytes, 2048);
        assert_eq!(limits.stderr_limit_bytes, 4096);
    }

    #[test]
    fn bounded_shell_requires_a_command_and_every_bound() {
        assert!(shell(&[
            "--bounded",
            "--deadline-ms",
            "1",
            "--stdout-limit-bytes",
            "1",
            "--stderr-limit-bytes",
            "1"
        ])
        .is_err());
        assert!(shell(&[
            "--command",
            "true",
            "--bounded",
            "--stdout-limit-bytes",
            "1",
            "--stderr-limit-bytes",
            "1"
        ])
        .is_err());
        assert!(shell(&[
            "--command",
            "true",
            "--bounded",
            "--deadline-ms",
            "1",
            "--stderr-limit-bytes",
            "1"
        ])
        .is_err());
        assert!(shell(&[
            "--command",
            "true",
            "--bounded",
            "--deadline-ms",
            "1",
            "--stdout-limit-bytes",
            "1"
        ])
        .is_err());
    }

    #[test]
    fn bounded_flags_require_explicit_opt_in() {
        assert!(shell(&["--command", "true", "--deadline-ms", "1"]).is_err());
        assert!(shell(&["--command", "true", "--stdout-limit-bytes", "1"]).is_err());
        assert!(shell(&["--command", "true", "--stderr-limit-bytes", "1"]).is_err());
    }

    #[test]
    fn bounded_shell_rejects_zero_negative_and_garbage_bounds() {
        for value in ["0", "-1", "1_000", "abc", ""] {
            assert!(
                shell(&[
                    "--command",
                    "true",
                    "--bounded",
                    "--deadline-ms",
                    value,
                    "--stdout-limit-bytes",
                    "1",
                    "--stderr-limit-bytes",
                    "1",
                ])
                .is_err(),
                "deadline {value:?} must be refused"
            );
            assert!(
                shell(&[
                    "--command",
                    "true",
                    "--bounded",
                    "--deadline-ms",
                    "1",
                    "--stdout-limit-bytes",
                    value,
                    "--stderr-limit-bytes",
                    "1",
                ])
                .is_err(),
                "stdout limit {value:?} must be refused"
            );
        }
    }

    #[test]
    fn bounded_shell_rejects_out_of_range_bounds() {
        assert!(shell(&[
            "--command",
            "true",
            "--bounded",
            "--deadline-ms",
            "3600001",
            "--stdout-limit-bytes",
            "1",
            "--stderr-limit-bytes",
            "1",
        ])
        .is_err());
        assert!(shell(&[
            "--command",
            "true",
            "--bounded",
            "--deadline-ms",
            "1",
            "--stdout-limit-bytes",
            "67108865",
            "--stderr-limit-bytes",
            "1",
        ])
        .is_err());
    }

    #[test]
    fn shell_without_bounded_flags_stays_unbounded() {
        match shell(&["--command", "true"]).expect("plain command shell parses") {
            ContainerSubcommand::Shell {
                bounded: None,
                command: Some(command),
                ..
            } => assert_eq!(command, "true"),
            other => panic!("unexpected shell shape {other:?}"),
        }
    }
}

#[cfg(test)]
mod down_project_tests {
    use crate::{parse_command, Command, ContainerSubcommand};

    fn down(args: &[&str]) -> Result<Command, crate::CliParseError> {
        let mut argv = vec!["container", "down"];
        argv.extend_from_slice(args);
        parse_command(argv.into_iter().map(str::to_owned))
    }

    #[test]
    fn container_down_project_parses_project_profile_and_volumes() {
        let Command::Container(container) = down(&[
            "--project",
            "acme-web",
            "--profile",
            "work",
            "--volumes",
            "--json",
        ])
        .expect("project down parses") else {
            panic!("expected a container command");
        };
        assert!(container.output_json);
        assert_eq!(
            container.subcommand,
            ContainerSubcommand::Down {
                name: None,
                system: None,
                global: false,
                project: Some("acme-web".to_owned()),
                profile: Some("work".to_owned()),
                volumes: true,
                no_vm_cache_drop: false,
                expect_lease_id: None,
                expect_lease_revision: None,
            }
        );
    }

    #[test]
    fn container_down_project_without_volumes_keeps_them() {
        let Command::Container(container) =
            down(&["--project", "acme-web", "--profile", "work"]).expect("parses")
        else {
            panic!("expected a container command");
        };
        assert!(matches!(
            container.subcommand,
            ContainerSubcommand::Down {
                project: Some(_),
                profile: Some(_),
                volumes: false,
                ..
            }
        ));
    }

    #[test]
    fn container_down_project_and_profile_must_come_together() {
        let project_only = down(&["--project", "acme-web"]).expect_err("profile is missing");
        assert!(
            project_only.to_string().contains("--profile"),
            "{project_only}"
        );
        let profile_only = down(&["--profile", "work"]).expect_err("project is missing");
        assert!(
            profile_only.to_string().contains("--project"),
            "{profile_only}"
        );
    }

    #[test]
    fn container_down_volumes_needs_project_and_profile() {
        let error = down(&["--volumes"]).expect_err("volumes alone is refused");
        assert!(error.to_string().contains("--volumes"), "{error}");
        let partial = down(&["--project", "acme-web", "--volumes"]).expect_err("no profile");
        assert!(partial.to_string().contains("--profile"), "{partial}");
    }

    #[test]
    fn container_down_project_rejects_name_system_global_and_repo() {
        let named = parse_command(
            [
                "container",
                "web",
                "down",
                "--project",
                "a",
                "--profile",
                "p",
            ]
            .into_iter()
            .map(str::to_owned),
        )
        .expect_err("a name is refused");
        assert!(named.to_string().contains("<NAME>"), "{named}");
        for flag in [
            vec!["--system", "web"],
            vec!["--global"],
            vec!["--repo", "."],
        ] {
            let mut args = vec!["--project", "a", "--profile", "p"];
            args.extend(flag.iter().copied());
            let error = down(&args).expect_err("selector refused");
            assert!(
                error.to_string().contains(flag[0]),
                "unexpected refusal for {flag:?}: {error}"
            );
        }
    }

    #[test]
    fn container_down_project_rejects_blank_values() {
        let blank_project = down(&["--project", "  ", "--profile", "work"]).expect_err("blank");
        assert!(
            blank_project.to_string().contains("--project"),
            "{blank_project}"
        );
        let blank_profile = down(&["--project", "acme", "--profile", ""]).expect_err("blank");
        assert!(
            blank_profile.to_string().contains("--profile"),
            "{blank_profile}"
        );
    }
}

#[cfg(test)]
mod prune_tests {
    use crate::{parse_command, Command, ContainerSubcommand};

    fn prune(args: &[&str]) -> Result<Command, crate::CliParseError> {
        let mut argv = vec!["container", "prune"];
        argv.extend_from_slice(args);
        parse_command(argv.into_iter().map(str::to_owned))
    }

    #[test]
    fn container_prune_parses_without_profile_or_manifest() {
        let Command::Container(container) = prune(&[]).expect("prune parses") else {
            panic!("expected a container command");
        };
        assert!(!container.output_json);
        assert_eq!(container.repo_override, None);
        assert_eq!(
            container.subcommand,
            ContainerSubcommand::Prune { profile: None }
        );
    }

    #[test]
    fn container_prune_parses_profile_and_json() {
        let Command::Container(container) =
            prune(&["--profile", "effigy", "--json"]).expect("prune with profile parses")
        else {
            panic!("expected a container command");
        };
        assert!(container.output_json);
        assert_eq!(container.repo_override, None);
        assert_eq!(
            container.subcommand,
            ContainerSubcommand::Prune {
                profile: Some("effigy".to_owned())
            }
        );
    }

    #[test]
    fn container_prune_rejects_name_repo_and_blank_profile() {
        let named = parse_command(["container", "web", "prune"].into_iter().map(str::to_owned))
            .expect_err("named prune is refused");
        assert!(named.to_string().contains("<NAME>"), "{named}");

        let with_repo = prune(&["--repo", "."]).expect_err("--repo is refused");
        assert!(with_repo.to_string().contains("--repo"), "{with_repo}");

        let blank_profile = prune(&["--profile", "  "]).expect_err("blank profile is refused");
        assert!(
            blank_profile.to_string().contains("--profile"),
            "{blank_profile}"
        );

        let missing_profile = prune(&["--profile"]).expect_err("missing profile value is refused");
        assert!(
            missing_profile.to_string().contains("--profile"),
            "{missing_profile}"
        );
    }
}

#[cfg(test)]
mod no_vm_cache_drop_tests {
    use crate::{parse_command, Command, ContainerSubcommand};

    fn parse(args: &[&str]) -> Command {
        parse_command(args.iter().copied().map(str::to_owned)).expect("command parses")
    }

    #[test]
    fn container_up_parses_no_vm_cache_drop_flag() {
        for (argv, expected_name, expected_flag) in [
            (&["container", "up"][..], None, false),
            (
                &["container", "up", "--attach", "--no-vm-cache-drop"],
                None,
                true,
            ),
            (
                &["container", "web", "up", "--attach", "--no-vm-cache-drop"],
                Some("web"),
                true,
            ),
        ] {
            let Command::Container(container) = parse(argv) else {
                panic!("expected container command for {argv:?}");
            };
            assert!(matches!(
                container.subcommand,
                ContainerSubcommand::Up { name, no_vm_cache_drop, .. }
                    if name.as_deref() == expected_name && no_vm_cache_drop == expected_flag
            ));
        }
    }

    #[test]
    fn container_up_parses_require_fresh_volumes_flag_and_help_lists_it() {
        for (argv, expected_name, expected_flag) in [
            (&["container", "up"][..], None, false),
            (
                &["container", "up", "--detach", "--require-fresh-volumes"],
                None,
                true,
            ),
            (
                &[
                    "container",
                    "web",
                    "up",
                    "--detach",
                    "--require-fresh-volumes",
                ],
                Some("web"),
                true,
            ),
        ] {
            let Command::Container(container) = parse(argv) else {
                panic!("expected container command for {argv:?}");
            };
            assert!(matches!(
                container.subcommand,
                ContainerSubcommand::Up {
                    name,
                    require_fresh_volumes,
                    ..
                } if name.as_deref() == expected_name && require_fresh_volumes == expected_flag
            ));
        }

        #[derive(Default)]
        struct Capture(String);
        impl crate::help::HelpRenderer for Capture {
            fn text(&mut self, body: &str) -> crate::help::HelpResult<()> {
                self.0.push_str(body);
                self.0.push('\n');
                Ok(())
            }
            fn section(&mut self, title: &str) -> crate::help::HelpResult<()> {
                self.0.push_str(title);
                self.0.push('\n');
                Ok(())
            }
            fn notice(
                &mut self,
                _level: crate::help::NoticeLevel,
                body: &str,
            ) -> crate::help::HelpResult<()> {
                self.0.push_str(body);
                self.0.push('\n');
                Ok(())
            }
            fn bullet_list(
                &mut self,
                title: &str,
                items: &[String],
            ) -> crate::help::HelpResult<()> {
                self.0.push_str(title);
                for item in items {
                    self.0.push_str(item);
                    self.0.push('\n');
                }
                Ok(())
            }
            fn table(&mut self, spec: &crate::help::TableSpec) -> crate::help::HelpResult<()> {
                for row in &spec.rows {
                    for cell in row {
                        self.0.push_str(cell);
                        self.0.push(' ');
                    }
                    self.0.push('\n');
                }
                Ok(())
            }
            fn key_values(
                &mut self,
                items: &[crate::help::KeyValue],
            ) -> crate::help::HelpResult<()> {
                for kv in items {
                    self.0.push_str(&kv.key);
                    self.0.push_str(&kv.value);
                    self.0.push('\n');
                }
                Ok(())
            }
        }
        let mut capture = Capture::default();
        crate::help::render_help(&mut capture, crate::HelpTopic::Container)
            .expect("render container help");
        assert!(
            capture.0.contains("--require-fresh-volumes"),
            "container help must list --require-fresh-volumes:\n{}",
            capture.0
        );
    }

    #[test]
    fn container_down_parses_no_vm_cache_drop_flag() {
        for (argv, expected_name, expected_global, expected_flag) in [
            (&["container", "down"][..], None, false, false),
            (
                &["container", "down", "--no-vm-cache-drop"],
                None,
                false,
                true,
            ),
            (
                &["container", "web", "down", "--no-vm-cache-drop"],
                Some("web"),
                false,
                true,
            ),
            (
                &["container", "down", "--global", "--no-vm-cache-drop"],
                None,
                true,
                true,
            ),
        ] {
            let Command::Container(container) = parse(argv) else {
                panic!("expected container command for {argv:?}");
            };
            assert!(
                matches!(
                    container.subcommand,
                    ContainerSubcommand::Down {
                        ref name,
                        global,
                        no_vm_cache_drop,
                        ..
                    } if name.as_deref() == expected_name
                        && global == expected_global
                        && no_vm_cache_drop == expected_flag
                ),
                "unexpected parse for {argv:?}: {:?}",
                container.subcommand
            );
        }
    }

    #[test]
    fn container_down_project_accepts_no_vm_cache_drop_flag() {
        let Command::Container(container) = parse(&[
            "container",
            "down",
            "--project",
            "acme-web",
            "--profile",
            "work",
            "--no-vm-cache-drop",
        ]) else {
            panic!("expected container command");
        };
        assert_eq!(
            container.subcommand,
            ContainerSubcommand::Down {
                name: None,
                system: None,
                global: false,
                project: Some("acme-web".to_owned()),
                profile: Some("work".to_owned()),
                volumes: false,
                no_vm_cache_drop: true,
                expect_lease_id: None,
                expect_lease_revision: None,
            }
        );
    }

    #[test]
    fn container_down_parses_and_validates_lease_fence_flags() {
        let Command::Container(container) = parse(&[
            "container",
            "web",
            "down",
            "--expect-lease-id",
            "lease-0001",
            "--expect-lease-revision",
            "3",
        ]) else {
            panic!("expected container command");
        };
        assert_eq!(
            container.subcommand,
            ContainerSubcommand::Down {
                name: Some("web".to_owned()),
                system: None,
                global: false,
                project: None,
                profile: None,
                volumes: false,
                no_vm_cache_drop: false,
                expect_lease_id: Some("lease-0001".to_owned()),
                expect_lease_revision: Some(3),
            }
        );

        let Command::Container(id_only) =
            parse(&["container", "down", "--expect-lease-id", "lease-0002"])
        else {
            panic!("expected container command");
        };
        assert!(matches!(
            id_only.subcommand,
            ContainerSubcommand::Down {
                expect_lease_id: Some(ref id),
                expect_lease_revision: None,
                ..
            } if id == "lease-0002"
        ));

        for (argv, expected_fragment) in [
            (
                &["container", "down", "--expect-lease-revision", "2"][..],
                "--expect-lease-id",
            ),
            (
                &[
                    "container",
                    "down",
                    "--expect-lease-id",
                    "lease-1",
                    "--expect-lease-revision",
                    "abc",
                ],
                "non-negative integer",
            ),
            (
                &["container", "down", "--expect-lease-id", "   "],
                "non-empty",
            ),
            (
                &[
                    "container",
                    "down",
                    "--global",
                    "--expect-lease-id",
                    "lease-1",
                ],
                "--global",
            ),
            (
                &[
                    "container",
                    "down",
                    "--project",
                    "acme",
                    "--profile",
                    "work",
                    "--expect-lease-id",
                    "lease-1",
                ],
                "--project",
            ),
        ] {
            let err = parse_command(argv.iter().copied().map(str::to_owned))
                .expect_err("expected parse rejection");
            assert!(
                err.to_string().contains(expected_fragment),
                "for {argv:?}, expected `{expected_fragment}` in `{err}`"
            );
        }
    }

    #[test]
    fn container_reset_parses_no_vm_cache_drop_flag() {
        for (argv, expected_flag) in [
            (&["container", "web", "reset"][..], false),
            (&["container", "web", "reset", "--no-vm-cache-drop"], true),
            (
                &["container", "reset", "--keep-data", "--no-vm-cache-drop"],
                true,
            ),
        ] {
            let Command::Container(container) = parse(argv) else {
                panic!("expected container command for {argv:?}");
            };
            assert!(
                matches!(
                    container.subcommand,
                    ContainerSubcommand::Reset {
                        no_vm_cache_drop,
                        ..
                    } if no_vm_cache_drop == expected_flag
                ),
                "unexpected parse for {argv:?}: {:?}",
                container.subcommand
            );
        }
    }
}
