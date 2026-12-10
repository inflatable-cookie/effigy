//! The environment one remote placement sends, and the shell preamble that
//! resolves it on the machine.
//!
//! ## Containment: the external `barged` `env_places`/`PATH` protocol
//!
//! Two workarounds here compensate for `barged`, not for Effigy, and both can be
//! removed once its daemon reports its `env_places` capability before the first
//! run instead of only after a wake:
//!
//! 1. `PATH` is reserved by `barged`: it never accepts `PATH` in `RunRequest.env`,
//!    so an explicit `PATH` (and every `{project}`/`{repo}` value that depends on
//!    the machine's own root) is deferred to a shell preamble that selects the
//!    value at execution time.
//! 2. The `EFFIGY_INTERNAL_ENV_PLACES` marker branches that preamble after the
//!    wake: the marker is sent as an `env_place_default`, so the shell sees it
//!    only when Barge woke the daemon and applied place defaults, and the
//!    `else` branch keeps the pre-wake `${BARGE_*_DIR}`-free fallback working.
//!
//! Both are chosen in `RemoteEnvPlan`/`remote_effective_env_preamble` and
//! nowhere else: no other module reads `EFFIGY_INTERNAL_ENV_PLACES` or branches
//! a remote command's `PATH`.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::path::Path;

use effigy_core::shell::shell_quote;

use crate::runner::error::RunnerError;

use super::relative_cwd;
use crate::runner::task_engine::process::{EnvOverride, PlainCommand};
use crate::runner::task_engine::spawn_env;

/// The scope variable Oxide formerly read; it never reaches a remote command.
pub(super) const OXIDE_PLATFORM: &str = "OXIDE_PLATFORM";
/// Persistent cache defaults Barge applies when a v2 target advertises `env_places`.
pub(super) const CACHE_ENV_DEFAULTS: [(&str, &str); 6] = [
    ("BUN_INSTALL_CACHE_DIR", "${BARGE_SHARED_CACHE_DIR}/bun"),
    ("npm_config_cache", "${BARGE_SHARED_CACHE_DIR}/npm"),
    ("pnpm_config_store_dir", "${BARGE_SHARED_CACHE_DIR}/pnpm"),
    ("COREPACK_HOME", "${BARGE_SHARED_CACHE_DIR}/corepack"),
    ("CARGO_HOME", "${BARGE_SHARED_CACHE_DIR}/cargo"),
    ("CARGO_TARGET_DIR", "${BARGE_CACHE_DIR}/target"),
];

/// How a run's `PATH` reaches the machine: Barge's own default plus remote
/// `node_modules/.bin`, an explicit override, or no `PATH` at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ExplicitPath {
    Default,
    Set(String),
    Remove,
}

/// One remote command's environment, split where Barge's protocol requires it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RemoteEnvPlan {
    pub(super) env: BTreeMap<String, String>,
    pub(super) env_place_defaults: BTreeMap<String, String>,
    pub(super) explicit_path: ExplicitPath,
    pub(super) deferred_shell_env: Vec<(String, String)>,
}

const REMOTE_PLACE_VARS: [&str; 4] = [
    "BARGE_WORK_DIR",
    "BARGE_SCRATCH_DIR",
    "BARGE_CACHE_DIR",
    "BARGE_SHARED_CACHE_DIR",
];

fn remote_project_root_place(rel_cwd: Option<&str>) -> String {
    match rel_cwd {
        Some(rel) => format!("${{BARGE_WORK_DIR}}/{rel}"),
        None => "${BARGE_WORK_DIR}".to_owned(),
    }
}

pub(super) fn env_places_marker_key(env_plan: &RemoteEnvPlan) -> Option<String> {
    let needs_marker = !env_plan.deferred_shell_env.is_empty()
        || match &env_plan.explicit_path {
            ExplicitPath::Set(path) => {
                let place_expr =
                    shell_expr_with_remote_tokens(path, "\"${BARGE_WORK_DIR:-}\"", true);
                let fallback_expr = shell_expr_with_remote_tokens(path, "\"$PWD\"", false);
                place_expr != fallback_expr
            }
            ExplicitPath::Default | ExplicitPath::Remove => false,
        };
    if !needs_marker {
        return None;
    }

    let mut marker = "EFFIGY_INTERNAL_ENV_PLACES".to_owned();
    while env_plan.env.contains_key(&marker)
        || env_plan
            .deferred_shell_env
            .iter()
            .any(|(key, _)| key == &marker)
    {
        marker.push('_');
    }
    Some(marker)
}

fn contains_project_placeholder(value: &str) -> bool {
    value.contains("{project}") || value.contains("{repo}")
}

/// The remote command's explicit environment and capability-gated cache defaults.
///
/// `PATH` is reserved by `barged` and never sent in `RunRequest.env`; instead
/// any explicit `PATH` override is captured for the shell preamble, while
/// default runs prepend remote `node_modules/.bin` after `prepare`.
///
/// A `Template` override travels as its raw `{repo}`/`{project}` value, so this
/// host's checkout path never reaches the machine; a local spawn uses `local`.
/// A scope template outranks any command override of the same key on a remote
/// request, so an inherited value the command carries (a resolved host alias,
/// say) cannot replace the placeholder the step declared.
pub(super) fn remote_env_for_request(
    checkout: &Path,
    command: &PlainCommand<'_>,
    supports_env_places: bool,
) -> Result<RemoteEnvPlan, RunnerError> {
    let mut env = BTreeMap::new();
    let mut removed = HashSet::new();
    let mut explicit_path = ExplicitPath::Default;
    let mut deferred_shell_env = Vec::<(String, String)>::new();
    let rel_cwd = relative_cwd(checkout, command.cwd)?;
    let remote_project_place = remote_project_root_place(rel_cwd.as_deref());

    let scope = spawn_env::entries();
    let templated: HashSet<String> = scope
        .iter()
        .filter(|(_, value)| matches!(value, EnvOverride::Template { .. }))
        .map(|(key, _)| key.clone())
        .collect();
    // A secret override still reaches the refusal below, even under a template.
    let scoped = scope.into_iter().chain(
        command
            .env
            .iter()
            .filter(|(key, value)| {
                !templated.contains(key) || matches!(value, EnvOverride::Secret(_))
            })
            .cloned(),
    );
    for (key, value) in scoped {
        if key == OXIDE_PLATFORM
            || crate::runner::secret_session::is_session_access_key(OsStr::new(&key))
        {
            continue;
        }
        if key == "PATH" {
            match value {
                EnvOverride::Plain(path) | EnvOverride::Template { raw: path, .. } => {
                    explicit_path = ExplicitPath::Set(path);
                }
                EnvOverride::Remove => explicit_path = ExplicitPath::Remove,
                EnvOverride::Secret(_) => {
                    return Err(RunnerError::task_invocation(
                        "secret `PATH` cannot be sent to a remote task yet".to_owned(),
                    ));
                }
            }
            continue;
        }
        match value {
            EnvOverride::Plain(value) | EnvOverride::Template { raw: value, .. } => {
                removed.remove(&key);
                deferred_shell_env.retain(|(existing, _)| existing != &key);
                if contains_project_placeholder(&value) {
                    if supports_env_places {
                        let rendered = value
                            .replace("{project}", &remote_project_place)
                            .replace("{repo}", &remote_project_place);
                        env.insert(key, rendered);
                    } else {
                        env.remove(&key);
                        deferred_shell_env.push((key, value));
                    }
                } else {
                    env.insert(key, value);
                }
            }
            EnvOverride::Remove => {
                env.remove(&key);
                deferred_shell_env.retain(|(existing, _)| existing != &key);
                removed.insert(key);
            }
            EnvOverride::Secret(_) => {
                return Err(RunnerError::task_invocation(format!(
                    "secret `{key}` cannot be sent to a remote task yet"
                )));
            }
        }
    }
    let env_place_defaults = CACHE_ENV_DEFAULTS
        .into_iter()
        .filter(|(key, _)| !removed.contains(*key))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
    Ok(RemoteEnvPlan {
        env,
        env_place_defaults,
        explicit_path,
        deferred_shell_env,
    })
}

/// The environment and shell script one remote placement sends for `command`,
/// for the test that proves a sequence step's placeholders reach the machine
/// as places instead of this host's checkout path.
#[cfg(test)]
pub(in crate::runner) fn remote_env_for_tests(
    checkout: &Path,
    command: &PlainCommand<'_>,
    supports_env_places: bool,
) -> (BTreeMap<String, String>, String) {
    let plan = remote_env_for_request(checkout, command, supports_env_places).expect("env plan");
    let rel_cwd = relative_cwd(checkout, command.cwd).expect("cwd");
    let marker = env_places_marker_key(&plan);
    let preamble = remote_effective_env_preamble(
        &plan.explicit_path,
        &plan.deferred_shell_env,
        rel_cwd.as_deref(),
        marker.as_deref(),
        false,
    );
    let mut env = plan.env;
    if let Some(marker) = marker {
        env.insert(marker, "1".to_owned());
    }
    (env, join_shell_preamble(&preamble, remote_script(command)))
}

pub(super) fn remote_effective_env_preamble(
    explicit_path: &ExplicitPath,
    deferred_shell_env: &[(String, String)],
    rel_cwd: Option<&str>,
    env_places_marker: Option<&str>,
    include_local_node_bin: bool,
) -> Vec<String> {
    let mut preamble = Vec::new();
    for (key, raw_value) in deferred_shell_env {
        if is_valid_shell_var_name(key) {
            let place_value =
                shell_expr_with_remote_tokens(raw_value, &shell_project_place_expr(rel_cwd), true);
            let fallback_value = shell_expr_with_remote_tokens(raw_value, "\"$PWD\"", false);
            preamble.push(env_assignment(
                key,
                place_value,
                fallback_value,
                env_places_marker,
            ));
        }
    }

    match explicit_path {
        ExplicitPath::Default if include_local_node_bin => {
            if let Some(rel) = rel_cwd {
                let depth = rel.split('/').filter(|part| !part.is_empty()).count();
                for up in (1..=depth).rev() {
                    let parents = std::iter::repeat_n("..", up).collect::<Vec<_>>().join("/");
                    let bin_dir = format!("\"$PWD/{parents}/node_modules/.bin\"");
                    preamble.push(format!(
                        "if [ -d {bin_dir} ]; then\n  PATH=\"$(CDPATH= cd -- {bin_dir} && pwd)${{PATH:+:$PATH}}\"\n  export PATH\nfi"
                    ));
                }
            }
            preamble.push(
                "if [ -d \"$PWD/node_modules/.bin\" ]; then\n  PATH=\"$PWD/node_modules/.bin${PATH:+:$PATH}\"\n  export PATH\nfi"
                    .to_owned(),
            );
        }
        ExplicitPath::Default => {}
        ExplicitPath::Set(raw_path) => {
            let place_value =
                shell_expr_with_remote_tokens(raw_path, &shell_project_place_expr(rel_cwd), true);
            let fallback_value = shell_expr_with_remote_tokens(raw_path, "\"$PWD\"", false);
            preamble.push(env_assignment(
                "PATH",
                place_value,
                fallback_value,
                env_places_marker,
            ));
        }
        ExplicitPath::Remove => {
            preamble.push("unset PATH".to_owned());
        }
    }
    if let Some(marker) = env_places_marker {
        preamble.push(format!("unset {marker}"));
    }
    preamble
}

fn shell_project_place_expr(rel_cwd: Option<&str>) -> String {
    match rel_cwd {
        Some(rel) => format!("\"${{BARGE_WORK_DIR:-}}\"/{}", shell_quote(rel)),
        None => "\"${BARGE_WORK_DIR:-}\"".to_owned(),
    }
}

fn env_assignment(
    key: &str,
    place_value: String,
    fallback_value: String,
    env_places_marker: Option<&str>,
) -> String {
    if let Some(marker) = env_places_marker {
        format!(
            "if [ \"${{{marker}:-}}\" = 1 ]; then\n  {key}={place_value}\nelse\n  {key}={fallback_value}\nfi\nexport {key}"
        )
    } else {
        format!("{key}={fallback_value}\nexport {key}")
    }
}

/// The shell text a remote machine runs: the placement form when the run has
/// one, so `{repo}` is the machine's own `"${EFFIGY_TASK_ROOT}"` rather than this host's path.
pub(super) fn remote_script<'a>(command: &PlainCommand<'a>) -> &'a str {
    command.remote_command.unwrap_or(command.command)
}

pub(super) fn join_shell_preamble(preamble: &[String], command: &str) -> String {
    if preamble.is_empty() {
        return command.to_owned();
    }
    let mut script = preamble.join("\n");
    script.push('\n');
    script.push_str(command);
    script
}

#[cfg(test)]
pub(super) fn remote_command_script(
    command: &str,
    rel_cwd: Option<&str>,
    explicit_path: &ExplicitPath,
    deferred_shell_env: &[(String, String)],
) -> String {
    let preamble =
        remote_effective_env_preamble(explicit_path, deferred_shell_env, rel_cwd, None, true);
    join_shell_preamble(&preamble, command)
}

fn is_valid_shell_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

fn shell_expr_with_remote_tokens(raw: &str, project_expr: &str, expand_place_vars: bool) -> String {
    if raw.is_empty() {
        return "''".to_owned();
    }
    let mut parts = Vec::<String>::new();
    let mut literal_start = 0;
    let mut index = 0;
    while index < raw.len() {
        let rest = &raw[index..];
        if let Some(token) = rest
            .strip_prefix("{project}")
            .map(|_| "{project}")
            .or_else(|| rest.strip_prefix("{repo}").map(|_| "{repo}"))
        {
            if index > literal_start {
                parts.push(shell_quote(&raw[literal_start..index]));
            }
            parts.push(project_expr.to_owned());
            index += token.len();
            literal_start = index;
            continue;
        }
        if expand_place_vars {
            if let Some((var, len)) = match_remote_place_var(rest) {
                if index > literal_start {
                    parts.push(shell_quote(&raw[literal_start..index]));
                }
                parts.push(format!("\"${{{var}:-}}\""));
                index += len;
                literal_start = index;
                continue;
            }
        }
        let ch = rest.chars().next().expect("non-empty rest");
        index += ch.len_utf8();
    }
    if literal_start < raw.len() {
        parts.push(shell_quote(&raw[literal_start..]));
    }
    parts.concat()
}

fn match_remote_place_var(rest: &str) -> Option<(&'static str, usize)> {
    if let Some(braced) = rest.strip_prefix("${") {
        return REMOTE_PLACE_VARS.iter().find_map(|name| {
            braced
                .strip_prefix(name)
                .filter(|after| after.starts_with('}'))
                .map(|_| (*name, name.len() + 3))
        });
    }
    let after_dollar = rest.strip_prefix('$')?;
    REMOTE_PLACE_VARS.iter().find_map(|name| {
        let after_name = after_dollar.strip_prefix(name)?;
        let next = after_name.as_bytes().first().copied();
        (next.is_none_or(|byte| !byte.is_ascii_alphanumeric() && byte != b'_'))
            .then_some((*name, name.len() + 1))
    })
}
