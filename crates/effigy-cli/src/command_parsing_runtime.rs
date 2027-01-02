use std::path::PathBuf;

use crate::value_parsing::{next_required_value, parse_repo_path};
use crate::{
    Command, ExecArgs, GatewayArgs, GatewayPrivateArgs, GatewaySubcommand, HelpTopic, ServiceArgs,
    ServiceSubcommand, WorkspaceArgs,
};

use super::common::{shared_flag_arm, CommonArgs, CommonFlag};
use super::{unknown_argument, CliParseError};

pub(super) fn parse_gateway_command<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let Some(subcmd) = args.next() else {
        return Ok(Command::Help(HelpTopic::Gateway));
    };

    let mut output_json = false;
    let mut subcommand = match subcmd.as_str() {
        "--help" | "-h" => return Ok(Command::Help(HelpTopic::Gateway)),
        "setup" => GatewaySubcommand::Setup {
            suffixes: vec![],
            remove: false,
        },
        "up" => GatewaySubcommand::Up,
        "down" => GatewaySubcommand::Down,
        "restart" => GatewaySubcommand::Restart,
        "status" => GatewaySubcommand::Status,
        "setup-tls" => GatewaySubcommand::SetupTls,
        other => {
            return Err(crate::retired::error_for(&format!("gateway {other}"))
                .unwrap_or_else(|| unknown_argument(other)))
        }
    };

    let mut private_state_root = None;
    let mut dns_addr = None;
    let mut proxy_addr = None;
    let mut https_addr = None;
    let mut args = args.peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--suffix" if matches!(subcommand, GatewaySubcommand::Setup { .. }) => {
                let value = next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--suffix".into(),
                    },
                )?;
                if let GatewaySubcommand::Setup { suffixes, .. } = &mut subcommand {
                    suffixes.push(value);
                }
            }
            "--remove" if matches!(subcommand, GatewaySubcommand::Setup { .. }) => {
                if let GatewaySubcommand::Setup { remove, .. } = &mut subcommand {
                    *remove = true;
                }
            }
            "--json" => output_json = true,
            "--private-state-root"
                if matches!(
                    subcommand,
                    GatewaySubcommand::Up
                        | GatewaySubcommand::Down
                        | GatewaySubcommand::Restart
                        | GatewaySubcommand::Status
                        | GatewaySubcommand::SetupTls
                ) && private_state_root.is_none() =>
            {
                private_state_root = Some(PathBuf::from(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--private-state-root".to_owned(),
                    },
                )?));
            }
            "--dns-addr"
                if matches!(
                    subcommand,
                    GatewaySubcommand::Up | GatewaySubcommand::Restart
                ) && dns_addr.is_none() =>
            {
                dns_addr = Some(parse_gateway_addr(
                    "--dns-addr",
                    next_required_value(
                        &mut args,
                        CliParseError::MissingFlagValue {
                            flag: "--dns-addr".to_owned(),
                        },
                    )?,
                )?);
            }
            "--proxy-addr"
                if matches!(
                    subcommand,
                    GatewaySubcommand::Up | GatewaySubcommand::Restart
                ) && proxy_addr.is_none() =>
            {
                proxy_addr = Some(parse_gateway_addr(
                    "--proxy-addr",
                    next_required_value(
                        &mut args,
                        CliParseError::MissingFlagValue {
                            flag: "--proxy-addr".to_owned(),
                        },
                    )?,
                )?);
            }
            "--https-addr"
                if matches!(
                    subcommand,
                    GatewaySubcommand::Up | GatewaySubcommand::Restart
                ) && https_addr.is_none() =>
            {
                https_addr = Some(parse_gateway_addr(
                    "--https-addr",
                    next_required_value(
                        &mut args,
                        CliParseError::MissingFlagValue {
                            flag: "--https-addr".to_owned(),
                        },
                    )?,
                )?);
            }
            "--help" | "-h" => return Ok(Command::Help(HelpTopic::Gateway)),
            other => return Err(unknown_argument(other)),
        }
    }

    if private_state_root.is_none()
        && (dns_addr.is_some() || proxy_addr.is_some() || https_addr.is_some())
    {
        return Err(CliParseError::InvalidArguments(
            "gateway bind overrides require `--private-state-root`".to_owned(),
        ));
    }

    Ok(Command::Gateway(GatewayArgs {
        subcommand,
        private: private_state_root.map(|state_root| GatewayPrivateArgs {
            state_root,
            dns_addr,
            proxy_addr,
            https_addr,
        }),
        output_json,
    }))
}

pub(super) fn parse_gateway_addr(
    flag: &str,
    value: String,
) -> Result<std::net::SocketAddr, CliParseError> {
    value.parse().map_err(|error| {
        CliParseError::InvalidArguments(format!(
            "{flag} expects an IP socket address, got {value:?}: {error}"
        ))
    })
}

/// `effigy system` retired in v0.15: every old spelling names its exact
/// `effigy container` replacement before the argument is rejected.
pub(super) fn parse_system_command<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let first = args.into_iter().next();
    let key = match first.as_deref() {
        Some("up") => "system up",
        Some("down") => "system down",
        Some("status") => "system status",
        Some("logs" | "--follow") => "system logs",
        Some("repair") => "system repair",
        Some("reset-runtime") => "system reset-runtime",
        Some("--help" | "-h") => "system --help",
        _ => "system",
    };
    let row = crate::retired::find(key).expect("system row in table");
    let display = match first.as_deref() {
        Some(word) if !word.starts_with('-') => format!("system {word}"),
        _ => "system".to_owned(),
    };
    Err(if key == "system" {
        crate::retired::error_for_display(row, &display)
    } else {
        CliParseError::InvalidArguments(crate::retired::message(row))
    })
}

pub(super) fn parse_workspace_command<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut workspace = None;
    let mut system = None;
    let mut repo_override = None;
    let mut output_json = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(Command::Help(HelpTopic::Workspace)),
            "--system" => {
                system = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--system".to_owned(),
                    },
                )?)
            }
            "--repo" => repo_override = Some(parse_repo_path(&mut args)?),
            "--json" => output_json = true,
            other if other.starts_with('-') => return Err(unknown_argument(other)),
            _ if workspace.is_none() => workspace = Some(arg),
            _ => return Err(unknown_argument(arg)),
        }
    }

    Ok(Command::Workspace(WorkspaceArgs {
        workspace,
        system,
        repo_override,
        output_json,
    }))
}

pub(super) fn parse_exec_command<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut repo_override: Option<PathBuf> = None;
    let mut output_json = false;
    let mut service: Option<String> = None;
    let mut command = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--repo" => repo_override = Some(parse_repo_path(&mut args)?),
            "--json" => output_json = true,
            "--service" => {
                service = Some(next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--service".to_owned(),
                    },
                )?);
            }
            "--help" | "-h" => return Ok(Command::Help(HelpTopic::Exec)),
            "--" => {
                command.extend(args);
                break;
            }
            other if other.starts_with('-') => return Err(unknown_argument(other)),
            _ => {
                command.push(arg);
                command.extend(args);
                break;
            }
        }
    }

    if command.is_empty() {
        return Ok(Command::Help(HelpTopic::Exec));
    }

    Ok(Command::Exec(ExecArgs {
        repo_override,
        output_json,
        service,
        command,
    }))
}

pub(super) fn parse_service_command<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let Some(subcmd) = args.next() else {
        return Ok(Command::Help(HelpTopic::Service));
    };

    match subcmd.as_str() {
        "--help" | "-h" => Ok(Command::Help(HelpTopic::Service)),
        "list" => parse_service_list(args),
        "extract" => parse_service_extract(args),
        other => Err(crate::retired::error_for(&format!("service {other}"))
            .unwrap_or_else(|| unknown_argument(other))),
    }
}

fn parse_service_list<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let mut common = CommonArgs::default();

    while let Some(arg) = args.next() {
        shared_flag_arm!(arg.as_str(), &mut args, common, HelpTopic::Service);
    }

    Ok(Command::Service(ServiceArgs {
        subcommand: ServiceSubcommand::List,
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}

fn parse_service_extract<I>(args: I) -> Result<Command, CliParseError>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let Some(service) = args.next() else {
        return Err(CliParseError::MissingFlagValue {
            flag: "<SERVICE>".to_owned(),
        });
    };

    let mut common = CommonArgs::default();
    let mut dir: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => {
                let value = next_required_value(
                    &mut args,
                    CliParseError::MissingFlagValue {
                        flag: "--dir".to_owned(),
                    },
                )?;
                dir = Some(PathBuf::from(value));
            }
            other => shared_flag_arm!(other, &mut args, common, HelpTopic::Service),
        }
    }

    Ok(Command::Service(ServiceArgs {
        subcommand: ServiceSubcommand::Extract { service, dir },
        repo_override: common.repo_override,
        output_json: common.output_json,
    }))
}
