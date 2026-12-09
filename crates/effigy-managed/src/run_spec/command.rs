use std::collections::BTreeMap;
use std::path::Path;

use serde_json;

use super::{RenderedRun, RunSpecContext};
use crate::ManagedError;
use effigy_core::shell::shell_quote;
use effigy_tasks::render_template_args;

const CONTAINER_WORKSPACE_EFFIGY_INSTALL_PATH: &str = "/usr/local/bin/effigy";

pub fn render_task_command(command: &str, context: RunSpecContext<'_>) -> RenderedRun {
    let rendered = render_command_template(
        command,
        context.repo_root,
        context.bundle_root,
        &render_template_args(context.args_raw),
    );
    // A host run in a runtime-scoped checkout receives this checkout's
    // effective backing-service alias where the declaration carries the
    // canonical one (effigy#431, contract 005).
    let mut env = context.task_env.clone();
    effigy_core::host_alias::resolve_env(&mut env, context.host_env_aliases);
    RenderedRun {
        command: wrap_command_with_task_env(rendered, &env, context.repo_root),
        env,
    }
}

pub fn render_step_command(command: &str, context: RunSpecContext<'_>) -> String {
    render_command_template(
        command,
        context.repo_root,
        context.bundle_root,
        &render_template_args(context.args_raw),
    )
}

/// The shell variable a placed command's `{repo}` and `{project}` name: the
/// directory the remote task starts in. Captured once at the top of the script,
/// because a `cd` inside the task moves `$PWD` but not the task's root.
const TASK_ROOT_VAR: &str = "EFFIGY_TASK_ROOT";
/// The braced expansion of `TASK_ROOT_VAR`. Braces keep a following letter from
/// extending the name, as in `{repo}_dir`.
const TASK_ROOT_EXPR: &str = "${EFFIGY_TASK_ROOT}";

/// The suite-planning form: `{project}` and `{repo}` become the machine's
/// `"${PWD}"`. Suites keep this form, so their rendered text does not change.
pub fn render_remote_step_command(command: &str, context: RunSpecContext<'_>) -> String {
    let args_rendered = render_template_args(context.args_raw);
    render_remote_body(command, context.bundle_root, &args_rendered, "${PWD}")
}

/// Renders a command template for a remote placement. `{project}` and `{repo}`
/// become the task's starting directory, quoted for the shell context they
/// appear in, so no host path reaches the machine.
pub fn render_remote_template(
    command: &str,
    bundle_root: Option<&Path>,
    args_rendered: &str,
) -> String {
    with_task_root(render_remote_body(
        command,
        bundle_root,
        args_rendered,
        TASK_ROOT_EXPR,
    ))
}

/// Renders one task command for a remote placement: the body as
/// `render_remote_template` does, and the task's own environment wrapped with the
/// same expansion, so neither carries a host path.
pub fn render_remote_task_command(command: &str, context: RunSpecContext<'_>) -> String {
    let args_rendered = render_template_args(context.args_raw);
    let body = render_remote_body(command, context.bundle_root, &args_rendered, TASK_ROOT_EXPR);
    let mut env = context.task_env.clone();
    effigy_core::host_alias::resolve_env(&mut env, context.host_env_aliases);
    with_task_root(wrap_remote_env(
        body,
        &env,
        &BTreeMap::new(),
        TASK_ROOT_EXPR,
    ))
}

fn render_remote_body(
    command: &str,
    bundle_root: Option<&Path>,
    args_rendered: &str,
    root_expr: &str,
) -> String {
    let rendered =
        replace_remote_project_tokens(command, root_expr).replace("{args}", args_rendered);
    render_bundle_template_tokens(&rendered, bundle_root)
}

/// Captures the task's starting directory before the script runs. Exported, so
/// a nested `sh -c` (the env wrapper's) inherits it. A body without a placeholder
/// gets no preamble, and its text stays exactly as it was.
fn with_task_root(rendered: String) -> String {
    if !rendered.contains(TASK_ROOT_EXPR) {
        return rendered;
    }
    format!("{TASK_ROOT_VAR}=\"$PWD\"\nexport {TASK_ROOT_VAR}\n{rendered}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellQuoteContext {
    Unquoted,
    SingleQuoted,
    DoubleQuoted,
}

/// Replaces `{project}` and `{repo}` with `root_expr`, quoted for each shell
/// context: `"…"` unquoted, bare inside double quotes, and closed and reopened
/// around it inside single quotes.
fn replace_remote_project_tokens(command: &str, root_expr: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut quote = ShellQuoteContext::Unquoted;
    let mut escaped = false;
    let mut index = 0;

    while index < command.len() {
        let rest = &command[index..];
        if !escaped {
            if let Some(token) = rest
                .strip_prefix("{project}")
                .map(|_| "{project}")
                .or_else(|| rest.strip_prefix("{repo}").map(|_| "{repo}"))
            {
                match quote {
                    ShellQuoteContext::Unquoted => out.push_str(&format!("\"{root_expr}\"")),
                    ShellQuoteContext::DoubleQuoted => out.push_str(root_expr),
                    ShellQuoteContext::SingleQuoted => {
                        out.push_str(&format!("'\"{root_expr}\"'"));
                    }
                }
                index += token.len();
                continue;
            }
        }

        let ch = rest.chars().next().expect("non-empty rest");
        out.push(ch);
        index += ch.len_utf8();

        if escaped {
            escaped = false;
            continue;
        }
        match (quote, ch) {
            (ShellQuoteContext::Unquoted, '\\') | (ShellQuoteContext::DoubleQuoted, '\\') => {
                escaped = true;
            }
            (ShellQuoteContext::Unquoted, '\'') => quote = ShellQuoteContext::SingleQuoted,
            (ShellQuoteContext::SingleQuoted, '\'') => quote = ShellQuoteContext::Unquoted,
            (ShellQuoteContext::Unquoted, '"') => quote = ShellQuoteContext::DoubleQuoted,
            (ShellQuoteContext::DoubleQuoted, '"') => quote = ShellQuoteContext::Unquoted,
            _ => {}
        }
    }

    out
}

pub fn render_rhai_step_invocation(
    context: RunSpecContext<'_>,
    script_path: &str,
) -> Result<String, ManagedError> {
    let executable = resolve_internal_effigy_invocation_prefix(context.repo_root)?;
    // Rhai `args` matches a run step's `{args}`: Effigy consumes one leading
    // `--` boundary flag of its own, and later `--` tokens stay the task's.
    let args_json = serde_json::to_string(effigy_tasks::command_passthrough_args(context.args_raw))
        .map_err(|error| ManagedError::task_invocation(error.to_string()))?;
    let env_pairs = vec![
        ("EFFIGY_INTERNAL_SUPPRESS_HEADER", shell_quote("1")),
        ("EFFIGY_RHAI_ARGS_JSON", shell_quote(&args_json)),
        ("EFFIGY_RHAI_TASK_NAME", shell_quote(context.task_name)),
        (
            "EFFIGY_RHAI_REPO_ROOT",
            shell_quote(&context.repo_root.display().to_string()),
        ),
        (
            "EFFIGY_RHAI_CATALOG_ROOT",
            shell_quote(&context.task_scope_cwd.display().to_string()),
        ),
        (
            "EFFIGY_RHAI_INVOCATION_CWD",
            shell_quote(&context.invocation_cwd.display().to_string()),
        ),
    ];

    let rendered_script_path = render_bundle_template_tokens(script_path, context.bundle_root);
    let rendered_script_path = Path::new(&rendered_script_path);
    let rendered_script_path =
        if rendered_script_path.is_absolute() || context.repo_root == context.task_scope_cwd {
            rendered_script_path.to_path_buf()
        } else {
            context.task_scope_cwd.join(rendered_script_path)
        };
    let command = format!(
        "script run --file {}",
        shell_quote(&rendered_script_path.display().to_string())
    );

    let env_rendered = env_pairs
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<String>>()
        .join(" ");
    Ok(format!("env {env_rendered} {executable} {command}"))
}

pub fn render_builtin_task_reference_invocation(
    task_ref: &str,
    args_rendered: &str,
    repo_root: &Path,
) -> Result<String, ManagedError> {
    let executable = resolve_internal_effigy_invocation_prefix(repo_root)?;
    let task = shell_quote(task_ref);
    if args_rendered.is_empty() {
        Ok(format!(
            "env EFFIGY_INTERNAL_SUPPRESS_HEADER=1 {executable} {task}"
        ))
    } else {
        Ok(format!(
            "env EFFIGY_INTERNAL_SUPPRESS_HEADER=1 {executable} {task} {args_rendered}"
        ))
    }
}

pub fn wrap_command_with_cwd(cwd: &Path, command: &str) -> String {
    format!(
        "(cd {} && {})",
        shell_quote(&cwd.display().to_string()),
        command
    )
}

pub fn render_command_template(
    command: &str,
    repo_root: &Path,
    bundle_root: Option<&Path>,
    args_rendered: &str,
) -> String {
    let repo_rendered = shell_quote(&repo_root.display().to_string());
    let rendered = command
        .replace("{project}", &repo_rendered)
        .replace("{repo}", &repo_rendered)
        .replace("{args}", args_rendered);
    render_bundle_template_tokens(&rendered, bundle_root)
}

pub fn wrap_command_with_task_env(
    command: String,
    task_env: &BTreeMap<String, String>,
    project_root: &Path,
) -> String {
    if task_env.is_empty() {
        return command;
    }

    let env_args = task_env
        .iter()
        .map(|(key, value)| {
            let rendered = render_task_env_value(value, project_root);
            shell_quote(&format!("{key}={rendered}"))
        })
        .collect::<Vec<String>>()
        .join(" ");
    format!("env {env_args} sh -c {}", shell_quote(&command))
}

/// Wraps one remote lifecycle step with only the step-level additions or
/// overrides missing or differing from `suite_env`, expanding `{project}` /
/// `{repo}` via `"$PWD"` and preserving Barge place variables for shell
/// expansion on the remote host instead of quoting literal values.
pub fn wrap_remote_command_with_task_env(
    command: String,
    step_env: &BTreeMap<String, String>,
    suite_env: &BTreeMap<String, String>,
) -> String {
    wrap_remote_env(command, step_env, suite_env, "$PWD")
}

fn wrap_remote_env(
    command: String,
    step_env: &BTreeMap<String, String>,
    suite_env: &BTreeMap<String, String>,
    root_expr: &str,
) -> String {
    let env_args = step_env
        .iter()
        .filter(|(key, value)| suite_env.get(*key) != Some(*value))
        .map(|(key, value)| {
            let prefix = shell_quote(&format!("{key}="));
            let expr = shell_expr_with_remote_env_tokens(value, root_expr);
            format!("{prefix}{expr}")
        })
        .collect::<Vec<String>>();
    if env_args.is_empty() {
        return command;
    }
    format!("env {} sh -c {}", env_args.join(" "), shell_quote(&command))
}

const REMOTE_PLACE_VARS: [&str; 4] = [
    "BARGE_WORK_DIR",
    "BARGE_SCRATCH_DIR",
    "BARGE_CACHE_DIR",
    "BARGE_SHARED_CACHE_DIR",
];

fn shell_expr_with_remote_env_tokens(raw: &str, root_expr: &str) -> String {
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
            parts.push(format!("\"{root_expr}\""));
            index += token.len();
            literal_start = index;
            continue;
        }
        if let Some((var, len)) = match_remote_place_var(rest) {
            if index > literal_start {
                parts.push(shell_quote(&raw[literal_start..index]));
            }
            parts.push(format!("\"${{{var}:-}}\""));
            index += len;
            literal_start = index;
            continue;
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

fn render_task_env_value(value: &str, project_root: &Path) -> String {
    let project_rendered = project_root.display().to_string();
    value
        .replace("{project}", &project_rendered)
        .replace("{repo}", &project_rendered)
}

fn render_bundle_template_tokens(value: &str, bundle_root: Option<&Path>) -> String {
    let Some(bundle_root) = bundle_root else {
        return value.to_owned();
    };
    let bundle_root = bundle_root.display().to_string();
    value
        .replace("{{ bundle.root }}", &bundle_root)
        .replace("{{bundle}}", &bundle_root)
}

fn resolve_effigy_invocation_prefix() -> Result<String, ManagedError> {
    effigy_core::effigy_invocation::resolve_effigy_invocation_prefix().map_err(ManagedError::Cwd)
}

fn resolve_internal_effigy_invocation_prefix(repo_root: &Path) -> Result<String, ManagedError> {
    if path_looks_container_local(repo_root) {
        return Ok(CONTAINER_WORKSPACE_EFFIGY_INSTALL_PATH.to_owned());
    }
    resolve_effigy_invocation_prefix()
}

fn path_looks_container_local(path: &Path) -> bool {
    match path.to_str() {
        Some("/workspace") | Some("/workspace-root") => true,
        Some(value) => value.starts_with("/workspace/") || value.starts_with("/workspace-root/"),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use effigy_manifest::ManifestEnvEntry;

    use super::{
        render_builtin_task_reference_invocation, render_command_template,
        render_remote_step_command, render_remote_task_command, render_remote_template,
        render_rhai_step_invocation, wrap_remote_command_with_task_env,
    };
    use crate::RunSpecContext;

    #[test]
    fn remote_task_command_expands_repo_to_the_machine_pwd_in_body_and_env() {
        let env = BTreeMap::from([("ROOT".to_owned(), "{repo}/data".to_owned())]);
        let env_profiles = BTreeMap::<String, ManifestEnvEntry>::new();
        let catalogs = Vec::new();
        let args = Vec::new();
        let host = Path::new("/host/checkout/apps/farmyard");
        let ctx = RunSpecContext {
            task_name: "farmyard/check",
            task_env: &env,
            task_env_file: None,
            env_profiles: &env_profiles,
            args_rendered: "",
            args_raw: &args,
            repo_root: host,
            bundle_root: None,
            catalogs: &catalogs,
            task_scope_cwd: host,
            invocation_cwd: host,
            runtime_env_schema_override: None,
            host_env_aliases: &[],
            depth: 0,
            resolver: &|_, _, _| unreachable!("resolver"),
        };

        let remote = render_remote_task_command(r#"cd {repo} && printf '%s\n' "$ROOT""#, ctx);
        assert!(remote.contains(r#"cd "${EFFIGY_TASK_ROOT}""#), "{remote}");
        assert!(!remote.contains("/host/checkout"), "{remote}");

        let dir = tempfile::tempdir().expect("tempdir");
        let work_dir = dir.path().canonicalize().expect("canonicalize work dir");
        let out = std::process::Command::new("sh")
            .args(["-c", &remote])
            .current_dir(&work_dir)
            .output()
            .expect("run remote command");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("{}/data\n", work_dir.display())
        );
    }

    #[test]
    fn command_template_expands_bundle_root_tokens() {
        let rendered = render_command_template(
            "printf '{{ bundle.root }}/scripts/setup.rhai {{bundle}}/asset {args}'",
            Path::new("/repo"),
            Some(Path::new(
                "/repo/.effigy/runtime/bundles/workspace-app/hash",
            )),
            "--flag",
        );

        assert_eq!(
            rendered,
            "printf '/repo/.effigy/runtime/bundles/workspace-app/hash/scripts/setup.rhai /repo/.effigy/runtime/bundles/workspace-app/hash/asset --flag'"
        );
    }

    #[test]
    fn builtin_task_reference_invocation_suppresses_child_header() {
        let rendered = render_builtin_task_reference_invocation(
            "docs check headings",
            "--strict",
            Path::new("/repo"),
        )
        .expect("render task ref");

        assert!(rendered.contains("env EFFIGY_INTERNAL_SUPPRESS_HEADER=1"));
        assert!(rendered.contains("docs check headings"));
        assert!(rendered.ends_with("--strict"));
        assert!(
            !rendered.contains("/usr/local/bin/effigy"),
            "a host path uses the host effigy, not the container install: {rendered}"
        );
    }

    #[test]
    fn builtin_task_reference_invocation_uses_container_effigy_for_workspace_roots() {
        let exact_workspace = render_builtin_task_reference_invocation(
            "docs check headings",
            "",
            Path::new("/workspace"),
        )
        .expect("exact /workspace");
        assert!(
            exact_workspace.contains("/usr/local/bin/effigy"),
            "exact /workspace: {exact_workspace}"
        );

        let workspace_prefix = render_builtin_task_reference_invocation(
            "docs check headings",
            "",
            Path::new("/workspace/repo"),
        )
        .expect("prefix /workspace/");
        assert!(
            workspace_prefix.contains("/usr/local/bin/effigy"),
            "prefix /workspace/: {workspace_prefix}"
        );

        let exact_root = render_builtin_task_reference_invocation(
            "docs check headings",
            "",
            Path::new("/workspace-root"),
        )
        .expect("exact /workspace-root");
        assert!(
            exact_root.contains("/usr/local/bin/effigy"),
            "exact /workspace-root: {exact_root}"
        );

        let root_prefix = render_builtin_task_reference_invocation(
            "docs check headings",
            "",
            Path::new("/workspace-root/repo"),
        )
        .expect("prefix /workspace-root/");
        assert!(
            root_prefix.contains("/usr/local/bin/effigy"),
            "prefix /workspace-root/: {root_prefix}"
        );
    }

    #[test]
    fn rhai_step_invocation_uses_container_effigy_for_workspace_roots() {
        let env = BTreeMap::<String, String>::new();
        let env_profiles = BTreeMap::<String, ManifestEnvEntry>::new();
        let catalogs = Vec::new();
        let args = Vec::new();
        let rendered = render_rhai_step_invocation(
            RunSpecContext {
                task_name: "admin",
                task_env: &env,
                task_env_file: None,
                env_profiles: &env_profiles,
                args_rendered: "",
                args_raw: &args,
                repo_root: Path::new("/workspace-root/acowtancy"),
                bundle_root: None,
                catalogs: &catalogs,
                task_scope_cwd: Path::new("/workspace-root/acowtancy/dairy"),
                invocation_cwd: Path::new("/workspace-root/acowtancy/dairy"),
                runtime_env_schema_override: None,
                host_env_aliases: &[],
                depth: 0,
                resolver: &|_, _, _| unreachable!("resolver"),
            },
            "/workspace-root/acowtancy/.effigy/cache/script.rhai",
        )
        .expect("render rhai step");

        assert!(rendered.contains("/usr/local/bin/effigy"));
        assert!(rendered.contains("script run --file"));
    }

    #[test]
    fn remote_root_names_the_task_start_after_a_preceding_cd_and_in_each_quote_context() {
        let env = BTreeMap::from([("ROOT".to_owned(), "{repo}/data".to_owned())]);
        let env_profiles = BTreeMap::<String, ManifestEnvEntry>::new();
        let catalogs = Vec::new();
        let args = Vec::new();
        let dir = tempfile::tempdir().expect("tempdir");
        let work_dir = dir.path().canonicalize().expect("canonicalize work dir");
        std::fs::create_dir_all(work_dir.join("sub")).expect("sub dir");
        let host = Path::new("/host/checkout/apps/farmyard");
        let ctx = RunSpecContext {
            task_name: "farmyard/check",
            task_env: &env,
            task_env_file: None,
            env_profiles: &env_profiles,
            args_rendered: "",
            args_raw: &args,
            repo_root: host,
            bundle_root: None,
            catalogs: &catalogs,
            task_scope_cwd: host,
            invocation_cwd: host,
            runtime_env_schema_override: None,
            host_env_aliases: &[],
            depth: 0,
            resolver: &|_, _, _| unreachable!("resolver"),
        };
        let root = work_dir.display().to_string();
        let run = |script: &str| {
            let out = std::process::Command::new("sh")
                .args(["-c", script])
                .current_dir(&work_dir)
                .output()
                .expect("run remote script");
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        // A sequence step: `cd sub` moves `$PWD`, but `{repo}` still names the
        // task's start in every quoting context.
        let step = render_remote_template(
            "cd sub && cd {repo} && printf '%s|%s|%s|%s\\n' '{repo}' \"{repo}\" {repo}/x \"{repo}_y\"",
            None,
            "",
        );
        assert!(!step.contains("/host/checkout"), "{step}");
        assert_eq!(run(&step), format!("{root}|{root}|{root}/x|{root}_y\n"));

        // A task: the body after a preceding `cd`, and the env that the wrapper
        // exports to it, both name the task's start.
        let task = render_remote_task_command(
            "cd sub && cd {repo} && printf '%s|%s\\n' \"$ROOT\" {repo}",
            ctx,
        );
        assert!(!task.contains("/host/checkout"), "{task}");
        assert_eq!(run(&task), format!("{root}/data|{root}\n"));
    }

    #[test]
    fn remote_step_command_preserves_project_placeholder_inside_single_and_double_quotes() {
        let env = BTreeMap::<String, String>::new();
        let env_profiles = BTreeMap::<String, ManifestEnvEntry>::new();
        let catalogs = Vec::new();
        let args = Vec::new();
        let ctx = RunSpecContext {
            task_name: "lifecycle",
            task_env: &env,
            task_env_file: None,
            env_profiles: &env_profiles,
            args_rendered: "",
            args_raw: &args,
            repo_root: Path::new("/host/checkout"),
            bundle_root: None,
            catalogs: &catalogs,
            task_scope_cwd: Path::new("/host/checkout"),
            invocation_cwd: Path::new("/host/checkout"),
            runtime_env_schema_override: None,
            host_env_aliases: &[],
            depth: 0,
            resolver: &|_, _, _| unreachable!("resolver"),
        };

        let template = r#"printf '%s|%s|%s|%s|%s\n' '{project}' 'prefix-{repo}/sub' "{project}" "{repo}_dir" {project}/raw"#;
        let rendered = render_remote_step_command(template, ctx);
        let wrapped = wrap_remote_command_with_task_env(
            rendered,
            &BTreeMap::from([("STEP".to_owned(), "{project}/step".to_owned())]),
            &env,
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let work_dir = dir.path().join("remote with spaces");
        std::fs::create_dir_all(&work_dir).expect("create work dir");
        let work_dir = work_dir.canonicalize().expect("canonicalize work dir");

        let out = std::process::Command::new("sh")
            .args(["-c", &wrapped])
            .current_dir(&work_dir)
            .output()
            .expect("run rendered command");
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let p = work_dir.display().to_string();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("{p}|prefix-{p}/sub|{p}|{p}_dir|{p}/raw\n")
        );
    }
}
