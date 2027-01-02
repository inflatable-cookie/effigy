use effigy_cli::TaskInvocation;
use effigy_manifest::UserContainerBackendPreference;

use super::super::arg_parser::{BuiltinArgParser, ParseLoopAction};
use crate::BuiltinError;

#[derive(Debug, Clone)]
pub(super) struct ConfigRequest {
    pub(super) inspect: bool,
    pub(super) inspect_path: Option<String>,
    pub(super) schema: bool,
    pub(super) output_json: bool,
    pub(super) user_inspect: bool,
    pub(super) user_path: bool,
    pub(super) user_get: Option<UserConfigKey>,
    pub(super) set_container_backend: Option<UserContainerBackendPreference>,
    pub(super) set_container_profile: Option<String>,
    pub(super) set_container_profile_disk_gib: Option<u64>,
    pub(super) unset_container_backend: bool,
    pub(super) unset_container_profile: bool,
    pub(super) unset_container_profile_disk_gib: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UserConfigKey {
    Backend,
    Profile,
    ProfileDiskGib,
}

impl UserConfigKey {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Backend => "containers.backend",
            Self::Profile => "containers.profile",
            Self::ProfileDiskGib => "containers.profile_disk_gib",
        }
    }
}

/// `config --target demos` was removed with the `[demos]` table (Q-009).
fn retired_config_target_demos() -> String {
    format!(
        "`effigy config --target demos` was removed in v0.15 with the `[demos]` table: the demo \
         registry, receipts and browser are gone, and {}. See the v0.15.0 Removed entry in \
         CHANGELOG.md",
        effigy_core::retirement_text::DEMO_TO_TASK_RECIPE
    )
}

fn removed_config_flag_message(flag: &str) -> Option<String> {
    let replacement = match flag {
        "--minimal" => {
            "use `effigy config --schema` for the full JSON Schema or `effigy init --dry-run` for a starter manifest"
        }
        "--runner" => {
            "author `[test.runners]` in effigy.toml; `effigy config --schema` prints the accepted shape"
        }
        "--set-container-backend" => {
            "use `effigy config set containers.backend <containerd|docker>`"
        }
        "--set-container-profile" => "use `effigy config set containers.profile <value>`",
        "--set-container-profile-disk" => {
            "use `effigy config set containers.profile_disk_gib <value>`"
        }
        "--unset-container-backend" => "use `effigy config unset containers.backend`",
        "--unset-container-profile" => "use `effigy config unset containers.profile`",
        "--unset-container-profile-disk" => {
            "use `effigy config unset containers.profile_disk_gib`"
        }
        "--user-path" => "use `effigy config path`",
        _ => return None,
    };
    Some(format!(
        "`{flag}` was removed for built-in `config`: {replacement}"
    ))
}

const CONFIG_USER_BACKEND_CHOICES: [(&str, UserContainerBackendPreference); 3] = [
    ("containerd", UserContainerBackendPreference::Containerd),
    ("colima-nerdctl", UserContainerBackendPreference::Containerd),
    ("docker", UserContainerBackendPreference::Docker),
];

pub(super) fn parse_config_request(
    task: &TaskInvocation,
    args: &[String],
) -> Result<ConfigRequest, BuiltinError> {
    let mut parser = BuiltinArgParser::new(args);
    let mut inspect = false;
    let mut inspect_path: Option<String> = None;
    let mut schema = false;
    let mut output_json = task
        .options
        .as_ref()
        .is_some_and(|options| options.json_mode);
    let mut user_inspect = false;
    let mut user_path = false;
    let mut user_get: Option<UserConfigKey> = None;
    let mut set_container_backend: Option<UserContainerBackendPreference> = None;
    let mut set_container_profile: Option<String> = None;
    let mut set_container_profile_disk_gib: Option<u64> = None;
    let mut unset_container_backend = false;
    let mut unset_container_profile = false;
    let mut unset_container_profile_disk_gib = false;
    match args.first().map(String::as_str) {
        Some("inspect") => {
            let _ = parser.next();
            inspect = true;
        }
        Some("schema") => {
            let _ = parser.next();
            schema = true;
        }
        Some("path") => {
            let _ = parser.next();
            user_path = true;
        }
        Some("get") => {
            let _ = parser.next();
            let key = parser.required_subcommand(
                "config get",
                "`containers.backend`, `containers.profile`, or `containers.profile_disk_gib`",
            )?;
            user_get = Some(parse_user_config_key("config get", key)?);
        }
        Some("set") => {
            let _ = parser.next();
            let key = parser.required_subcommand(
                "config set",
                "`containers.backend`, `containers.profile`, or `containers.profile_disk_gib`",
            )?;
            match parse_user_config_key("config set", key)? {
                UserConfigKey::Backend => {
                    set_container_backend = Some(parser.builtin_choice_flag_value(
                        "config set",
                        "containers.backend",
                        "containerd, docker",
                        |value| {
                            BuiltinArgParser::choice_ignore_ascii_case(
                                value,
                                &CONFIG_USER_BACKEND_CHOICES,
                            )
                        },
                    )?);
                }
                UserConfigKey::Profile => {
                    set_container_profile = Some(parser.mapped_flag_value(
                        "`config set containers.profile` requires a value",
                        |value| {
                            let trimmed = value.trim();
                            if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed.to_owned())
                            }
                        },
                        |_| "invalid `containers.profile` value".to_owned(),
                    )?);
                }
                UserConfigKey::ProfileDiskGib => {
                    set_container_profile_disk_gib = Some(parser.positive_u64_flag_value(
                        "containers.profile_disk_gib",
                        "`config set containers.profile_disk_gib` requires a value",
                    )?);
                }
            }
        }
        Some("unset") => {
            let _ = parser.next();
            let key = parser.required_subcommand(
                "config unset",
                "`containers.backend`, `containers.profile`, or `containers.profile_disk_gib`",
            )?;
            match parse_user_config_key("config unset", key)? {
                UserConfigKey::Backend => unset_container_backend = true,
                UserConfigKey::Profile => unset_container_profile = true,
                UserConfigKey::ProfileDiskGib => {
                    unset_container_profile_disk_gib = true;
                }
            }
        }
        _ => {}
    }
    parser.parse_loop_require_no_unknown(&task.name, |parser, arg| {
        if parser.consume_any_bool_flag(
            arg,
            &mut [
                ("--schema", &mut schema),
                ("--inspect", &mut inspect),
                ("--json", &mut output_json),
                ("--user-inspect", &mut user_inspect),
            ],
        ) {
            return Ok(ParseLoopAction::Handled);
        }
        if arg == "--path" {
            inspect_path = Some(parser.mapped_flag_value(
                "`--path` requires a value",
                |value| Some(value.to_owned()),
                |_| "invalid `--path` value".to_owned(),
            )?);
            return Ok(ParseLoopAction::Handled);
        }
        if arg == "--target" {
            // A retired value earns the retirement reason, not the generic
            // removal notice.
            if parser
                .remaining()
                .first()
                .is_some_and(|value| value.eq_ignore_ascii_case("demos"))
            {
                let _ = parser.next_value("`--target` requires a value for built-in `config`")?;
                return Err(BuiltinError::task_invocation(retired_config_target_demos()));
            }
            return Err(BuiltinError::task_invocation(
                "`--target` was removed for built-in `config`: use `effigy config --schema` for \
                 the full JSON Schema or `effigy config` for the settings reference",
            ));
        }
        if let Some(message) = removed_config_flag_message(arg) {
            return Err(BuiltinError::task_invocation(message));
        }
        Ok(ParseLoopAction::Unknown)
    })?;
    if inspect && schema {
        return Err(BuiltinError::task_invocation(
            "`--inspect` cannot be combined with `--schema` for built-in `config`",
        ));
    }
    let user_mode = user_inspect
        || user_path
        || user_get.is_some()
        || set_container_backend.is_some()
        || set_container_profile.is_some()
        || set_container_profile_disk_gib.is_some()
        || unset_container_backend
        || unset_container_profile
        || unset_container_profile_disk_gib;
    if user_mode && (inspect || schema) {
        return Err(BuiltinError::task_invocation(
            "user-global config flags cannot be combined with `--inspect` or `--schema` for built-in `config`",
        ));
    }
    if user_mode && inspect_path.is_some() {
        return Err(BuiltinError::task_invocation(
            "`--path` cannot be combined with user-global config flags for built-in `config`",
        ));
    }
    if inspect_path.is_some() && !inspect {
        return Err(BuiltinError::task_invocation(
            "`--path` requires `--inspect` for built-in `config`",
        ));
    }
    if user_inspect
        && (user_path
            || user_get.is_some()
            || set_container_backend.is_some()
            || set_container_profile.is_some()
            || set_container_profile_disk_gib.is_some()
            || unset_container_backend
            || unset_container_profile
            || unset_container_profile_disk_gib)
    {
        return Err(BuiltinError::task_invocation(
            "`--user-inspect` cannot be combined with other user-global config operations for built-in `config`",
        ));
    }
    if user_path
        && (user_get.is_some()
            || set_container_backend.is_some()
            || set_container_profile.is_some()
            || set_container_profile_disk_gib.is_some()
            || unset_container_backend
            || unset_container_profile
            || unset_container_profile_disk_gib)
    {
        return Err(BuiltinError::task_invocation(
            "`path` cannot be combined with other user-global config operations for built-in `config`",
        ));
    }
    if user_get.is_some()
        && (set_container_backend.is_some()
            || set_container_profile.is_some()
            || set_container_profile_disk_gib.is_some()
            || unset_container_backend
            || unset_container_profile
            || unset_container_profile_disk_gib)
    {
        return Err(BuiltinError::task_invocation(
            "`get` cannot be combined with user-global config update flags for built-in `config`",
        ));
    }
    if set_container_backend.is_some() && unset_container_backend {
        return Err(BuiltinError::task_invocation(
            "`containers.backend` cannot be set and unset in one built-in `config` operation",
        ));
    }
    if set_container_profile.is_some() && unset_container_profile {
        return Err(BuiltinError::task_invocation(
            "`containers.profile` cannot be set and unset in one built-in `config` operation",
        ));
    }
    if set_container_profile_disk_gib.is_some() && unset_container_profile_disk_gib {
        return Err(BuiltinError::task_invocation(
            "`containers.profile_disk_gib` cannot be set and unset in one built-in `config` operation",
        ));
    }

    Ok(ConfigRequest {
        inspect,
        inspect_path,
        schema,
        output_json,
        user_inspect,
        user_path,
        user_get,
        set_container_backend,
        set_container_profile,
        set_container_profile_disk_gib,
        unset_container_backend,
        unset_container_profile,
        unset_container_profile_disk_gib,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigParseContract {
    pub inspect: bool,
    pub inspect_path: Option<String>,
    pub schema: bool,
    pub output_json: bool,
    pub user_inspect: bool,
    pub user_path: bool,
    pub user_get: Option<&'static str>,
    pub set_container_backend: Option<&'static str>,
    pub set_container_profile: Option<String>,
    pub set_container_profile_disk_gib: Option<u64>,
    pub unset_container_backend: bool,
    pub unset_container_profile: bool,
    pub unset_container_profile_disk_gib: bool,
}

pub fn parse_config_contract_request(
    task: &TaskInvocation,
    args: &[String],
) -> Result<ConfigParseContract, BuiltinError> {
    let parsed = parse_config_request(task, args)?;
    Ok(ConfigParseContract {
        inspect: parsed.inspect,
        inspect_path: parsed.inspect_path,
        schema: parsed.schema,
        output_json: parsed.output_json,
        user_inspect: parsed.user_inspect,
        user_path: parsed.user_path,
        user_get: parsed.user_get.map(UserConfigKey::as_str),
        set_container_backend: parsed.set_container_backend.map(|backend| match backend {
            UserContainerBackendPreference::Containerd => "containerd",
            UserContainerBackendPreference::Docker => "docker",
        }),
        set_container_profile: parsed.set_container_profile,
        set_container_profile_disk_gib: parsed.set_container_profile_disk_gib,
        unset_container_backend: parsed.unset_container_backend,
        unset_container_profile: parsed.unset_container_profile,
        unset_container_profile_disk_gib: parsed.unset_container_profile_disk_gib,
    })
}

fn parse_user_config_key(context: &str, key: &str) -> Result<UserConfigKey, BuiltinError> {
    match key {
        "containers.backend" => Ok(UserConfigKey::Backend),
        "containers.profile" => Ok(UserConfigKey::Profile),
        "containers.profile_disk_gib" => Ok(UserConfigKey::ProfileDiskGib),
        _ => Err(BuiltinError::task_invocation(format!(
            "unknown {context} key `{key}` (expected `containers.backend`, `containers.profile`, or `containers.profile_disk_gib`)"
        ))),
    }
}

#[cfg(test)]
mod retirement_message_tests {
    use super::retired_config_target_demos;
    use effigy_ui::human::MAX_EVIDENCE_BYTES;

    /// A refusal is one human line. Past `MAX_EVIDENCE_BYTES` the renderer
    /// truncates it and the CHANGELOG reference that ends the message is lost,
    /// so the message must fit instead of being cut.
    #[test]
    fn the_retired_config_target_message_fits_one_human_line() {
        let message = retired_config_target_demos();
        assert!(
            message.len() <= MAX_EVIDENCE_BYTES,
            "the retirement message is {} bytes, past the {MAX_EVIDENCE_BYTES}-byte human line: {message}",
            message.len()
        );
        assert!(
            message.ends_with("CHANGELOG.md"),
            "the removal reference must survive: {message}"
        );
    }
}
