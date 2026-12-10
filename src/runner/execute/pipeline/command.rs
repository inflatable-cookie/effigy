use std::collections::BTreeMap;

use crate::runner::error::RunnerError;
use crate::runner::execute::binding::resolve_execution_binding_resolution;
use crate::runner::execute::host_alias::{
    host_alias_resolver, host_plan_env_aliases, HostAliasResolver,
};
use crate::runner::execute::planning::ExecutionPreflight;
use crate::runner::execute::runtime_inputs::effective_runtime_inputs;
use crate::runner::execute::workspace_seeded::inside_container_handoff;
use crate::runner::task_engine::EnvOverride;
use crate::runner::util::render_passthrough_args;
use effigy_env::resolver::ResolvedEnv;
use effigy_managed::run_spec::{
    render_remote_template, render_task_run_spec, render_unwrapped_task_command, RunSpecContext,
};
use effigy_manifest::{ManifestManagedRun, TaskSelection};
use std::path::PathBuf;

/// The rendered command one task run dispatches, plus the structured plain
/// environment and scoped alias resolution for the run.
pub(in crate::runner) struct TaskCommand {
    pub(in crate::runner) command: String,
    /// The same run rendered for a remote Barge placement: `{repo}` and
    /// `{project}` expand to `"${EFFIGY_TASK_ROOT}"`, so no host path is sent.
    /// `None` for a `task:` reference, a sequence, a `--plan`, or a command
    /// whose body names neither `{repo}` nor `{project}`.
    pub(in crate::runner) remote_command: Option<String>,
    /// Resolved plain environment entries for single-command execution,
    /// carrying raw `{repo}`/`{project}` templates via [`EnvOverride::Template`].
    pub(in crate::runner) env: BTreeMap<String, EnvOverride>,
    pub(in crate::runner) host_aliases: Option<HostAliasResolver>,
}

pub(in crate::runner) fn build_task_command(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
    env_schema_resolved: &Option<ResolvedEnv>,
) -> Result<TaskCommand, RunnerError> {
    let args_rendered = render_passthrough_args(&preflight.runtime_args_exec.passthrough);

    // Merge env-schema plain (non-sensitive) values into the task env.
    // Task-level `env = { KEY = "value" }` from effigy.toml takes priority.
    let mut merged_env = merge_env_schema_plain(&selection.task.env, env_schema_resolved.as_ref());
    let runtime_env_schema_override = preflight.runtime_args_raw.env_schema_override.as_deref();
    let task_execution_root = task_command_root(preflight, selection)?;

    let run_spec =
        selection
            .task
            .run
            .as_ref()
            .ok_or_else(|| RunnerError::TaskMissingRunCommand {
                task: preflight.selector.task_name.clone(),
                path: selection.catalog.manifest_path.clone(),
            })?;
    if let ManifestManagedRun::Command(reference) = run_spec {
        if reference.starts_with("task:") && !preflight.plan {
            return Ok(TaskCommand {
                command: reference.clone(),
                remote_command: None,
                env: BTreeMap::new(),
                host_aliases: None,
            });
        }
    }
    // A sequence is an executable plan, never a generated shell program. Each
    // step resolves its own environment when it runs.
    if let ManifestManagedRun::Sequence(steps) = run_spec {
        return Ok(TaskCommand {
            host_aliases: None,
            env: BTreeMap::new(),
            remote_command: None,
            command: format!(
                "sequence ({} ordered steps): {}",
                steps.len(),
                steps
                    .iter()
                    .map(describe_step)
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        });
    }
    // A host run in a runtime-scoped checkout resolves the canonical declared
    // backing-service alias in the environment it delivers, so the task
    // reaches this checkout's own service instead of whoever published the
    // declared name (effigy#264). A container-bound run keeps the declared
    // name: the scope's own Compose network answers it, and a plan runs
    // nothing, so it renders the aliases it would deliver and refuses nothing.
    let mut host_aliases = match preflight.plan {
        true => None,
        false => host_alias_resolver(preflight, selection)?,
    };
    if let Some(resolver) = host_aliases.as_mut() {
        resolver.resolve_plain_env(&mut merged_env)?;
    }
    let host_env_aliases = match (&host_aliases, preflight.plan) {
        (Some(resolver), _) => resolver.hosts(),
        (None, true) => host_plan_env_aliases(preflight, selection)?,
        (None, false) => Vec::new(),
    };
    let spec_ctx = RunSpecContext {
        task_name: &preflight.selector.task_name,
        task_env: &merged_env,
        task_env_file: selection.task.env_file.as_ref(),
        env_profiles: &selection.catalog.manifest.env,
        args_rendered: &args_rendered,
        args_raw: &preflight.runtime_args_exec.passthrough,
        repo_root: &task_execution_root,
        bundle_root: selection.catalog.bundle_root.as_deref(),
        catalogs: &preflight.catalogs,
        task_scope_cwd: &selection.catalog.catalog_root,
        invocation_cwd: &preflight.invocation_cwd,
        runtime_env_schema_override,
        host_env_aliases: &host_env_aliases,
        depth: 0,
        resolver: &effigy_routing::resolve_task_selection,
    };
    let source_root = preflight
        .task_source
        .as_ref()
        .map(|source| source.source_root.as_path());
    if preflight.plan {
        let command = render_task_run_spec(run_spec, spec_ctx).map_err(RunnerError::from)?;
        return Ok(TaskCommand {
            host_aliases,
            env: BTreeMap::new(),
            command: render_skill_placeholder(command, source_root),
            remote_command: None,
        });
    }
    let ManifestManagedRun::Command(raw) = run_spec else {
        unreachable!("sequence handled above");
    };
    let rendered = render_unwrapped_task_command(raw, spec_ctx);
    // Barge may place this command on another machine, where `{repo}` is not
    // this checkout's path. Only bodies that name `{repo}` or `{project}` need
    // a separate remote form (`"${EFFIGY_TASK_ROOT}"`); task env travels in
    // `TaskCommand.env` as structured `EnvOverride::Template` entries.
    let remote_command = (raw.contains("{repo}") || raw.contains("{project}")).then(|| {
        let args_rendered = effigy_tasks::render_template_args(spec_ctx.args_raw);
        render_skill_placeholder(
            render_remote_template(raw, spec_ctx.bundle_root, &args_rendered),
            source_root,
        )
    });
    let env = build_task_env_overrides(rendered.env, &task_execution_root, source_root);
    Ok(TaskCommand {
        host_aliases,
        env,
        command: render_skill_placeholder(rendered.command, source_root),
        remote_command,
    })
}

fn build_task_env_overrides(
    resolved_env: BTreeMap<String, String>,
    project_root: &std::path::Path,
    source_root: Option<&std::path::Path>,
) -> BTreeMap<String, EnvOverride> {
    let skill_root = source_root.map(|path| path.display().to_string());
    let project_rendered = project_root.display().to_string();
    resolved_env
        .into_iter()
        .map(|(key, value)| {
            let raw = match &skill_root {
                Some(skill_root) => value.replace("{skill}", skill_root),
                None => value,
            };
            let override_value = if raw.contains("{project}") || raw.contains("{repo}") {
                let local = raw
                    .replace("{project}", &project_rendered)
                    .replace("{repo}", &project_rendered);
                EnvOverride::Template { local, raw }
            } else {
                EnvOverride::Plain(raw)
            };
            (key, override_value)
        })
        .collect()
}

fn task_command_root(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
) -> Result<PathBuf, RunnerError> {
    let root = preflight.task_execution_root(&selection.catalog.catalog_root);
    // Sequences retain their reference/control-path rendering. An in-container
    // invocation already resolves catalogs in its own filesystem.
    if !matches!(selection.task.run, Some(ManifestManagedRun::Command(_)))
        || inside_container_handoff()
    {
        return Ok(root.to_path_buf());
    }
    let inputs =
        effective_runtime_inputs(&preflight.invocation_cwd, &preflight.catalogs, selection);
    let binding = resolve_execution_binding_resolution(
        inputs.default_run_in,
        inputs.systems.as_ref(),
        inputs.containers.as_ref(),
        &preflight.selector.task_name,
        selection.task,
        "command path substitution",
    )?;
    let Some(working_dir) = binding.exec_working_dir(&inputs.scope_root)? else {
        return Ok(root.to_path_buf());
    };
    effigy_exec::CwdMapper::new(inputs.scope_root, working_dir)
        .host_to_container(root)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))
}

fn render_skill_placeholder(command: String, source_root: Option<&std::path::Path>) -> String {
    let Some(source_root) = source_root else {
        return command;
    };
    command.replace(
        "{skill}",
        &effigy_core::shell::shell_quote(&source_root.display().to_string()),
    )
}

/// Merge env-schema plain values into the task env map.
/// Task-level declarations in effigy.toml take priority over env-schema values.
fn merge_env_schema_plain(
    task_env: &BTreeMap<String, String>,
    env_schema_resolved: Option<&ResolvedEnv>,
) -> BTreeMap<String, String> {
    let Some(resolved) = env_schema_resolved else {
        return task_env.clone();
    };

    let mut merged = resolved.plain_env();
    // Task-level env takes priority — overwrite any env-schema values
    for (key, value) in task_env {
        merged.insert(key.clone(), value.clone());
    }
    merged
}

fn describe_step(step: &effigy_manifest::ManifestManagedRunStep) -> String {
    match step {
        effigy_manifest::ManifestManagedRunStep::Command(command) => command.clone(),
        effigy_manifest::ManifestManagedRunStep::Step(table) => table
            .run
            .clone()
            .or_else(|| table.task.as_ref().map(|task| format!("task {task}")))
            .or_else(|| table.rhai.as_ref().map(|path| format!("rhai {path}")))
            .unwrap_or_else(|| "environment directive".to_owned()),
        effigy_manifest::ManifestManagedRunStep::Parallel(group) => format!(
            "parallel [{}]",
            group
                .parallel
                .iter()
                .map(describe_step)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::execute::api::build_execution_preflight;
    use crate::runner::execute::selection::{resolve_task_selection, SelectionResolution};
    use effigy_cli::TaskInvocation;
    use std::fs;
    use std::path::Path;

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("private manifest fixture");
        fs::create_dir_all(dir.path().join("packages/leaf with 'quote")).expect("catalog");
        fs::write(
            dir.path().join("compose.yml"),
            "services:\n  app:\n    image: private\n",
        )
        .expect("compose");
        fs::write(
            dir.path().join("effigy.toml"),
            r#"[catalog.members]
leaf = "packages/leaf with 'quote"
[containers]
default = "web"
[containers.web]
compose_file = "compose.yml"
primary_service = "app"
working_dir = "/workspace with 'quote"
[systems]
default = "web"
[systems.web]
default_workspace = "app"
[systems.web.workspaces.app]
container = "web"
[task_defaults]
run_in = "container"
[tasks.check]
run = "printf '%s\\n' {repo} {project} {args} /literal/host/path"
env = { ROOT = "{repo}/data", ALIAS = "{project}", LITERAL = "/literal/host/path" }
[tasks.local]
run_in = "host"
run = "printf '%s\\n' {repo} {project} {args}"
env = { ROOT = "{repo}/data" }
[tasks.sequence]
run = [{ task = "local" }]
run_in = "host"
"#,
        )
        .expect("root manifest");
        // The manifest predates the `compose_file` retirement; migrate it once
        // to the project catalog fragments a migrated consumer's checkout has.
        crate::runner::test_support::migrate_declared_compose_files(dir.path());
        fs::write(
            dir.path().join("packages/leaf with 'quote/effigy.toml"),
            r#"[catalog]
alias = "leaf"
[task_defaults]
run_in = "container"
[tasks.check]
run = "printf '%s\\n' {repo} {project} {args} /literal/host/path"
env = { ROOT = "{repo}/data", ALIAS = "{project}" }
"#,
        )
        .expect("nested manifest");
        dir
    }

    fn command(root: &Path, selector: &str, args: Vec<String>) -> String {
        built_command(root, selector, args).command
    }

    fn built_command(root: &Path, selector: &str, args: Vec<String>) -> TaskCommand {
        let invocation = TaskInvocation {
            options: None,
            name: selector.to_owned(),
            args,
        };
        let preflight = build_execution_preflight(&invocation, root.to_path_buf())
            .expect("read-only preflight");
        let SelectionResolution::Selected { selection, .. } =
            resolve_task_selection(&invocation, &preflight).expect("select task")
        else {
            panic!("expected selected fixture task");
        };
        build_task_command(&preflight, &selection, &None).expect("render task command")
    }

    #[test]
    fn container_command_root_maps_both_aliases_and_env_before_quoting() {
        let fixture = fixture();
        let literal_arg = format!("{}/argument with 'quote", fixture.path().display());
        let built = built_command(fixture.path(), "check", vec![literal_arg.clone()]);
        assert!(!built.command.starts_with("env "), "{}", built.command);
        assert!(
            built.command.contains("/literal/host/path"),
            "{}",
            built.command
        );
        assert!(
            built
                .command
                .contains(&fixture.path().display().to_string()),
            "literal argument retained"
        );
        assert!(!built.command.contains("{repo}"));
        assert!(!built.command.contains("{project}"));
        assert!(matches!(
            built.env.get("ROOT"),
            Some(EnvOverride::Template { local, raw })
                if local == "/workspace with 'quote/data" && raw == "{repo}/data"
        ));
        assert!(matches!(
            built.env.get("ALIAS"),
            Some(EnvOverride::Template { local, raw })
                if local == "/workspace with 'quote" && raw == "{project}"
        ));
        assert!(matches!(
            built.env.get("LITERAL"),
            Some(EnvOverride::Plain(value)) if value == "/literal/host/path"
        ));
        // Run only the already rendered printf, without any container runtime.
        // This exercises shell quoting of the selected runtime path and args.
        let output = std::process::Command::new("sh")
            .args(["-c", &built.command])
            .output()
            .expect("private quoting control");
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).expect("utf8");
        assert_eq!(
            stdout.lines().collect::<Vec<_>>(),
            [
                "/workspace with 'quote",
                "/workspace with 'quote",
                &literal_arg,
                "/literal/host/path"
            ]
        );
    }

    #[test]
    fn container_command_root_maps_inherited_nested_catalog_suffix() {
        let fixture = fixture();
        let rendered = command(fixture.path(), "leaf/check", vec![]);
        let output = std::process::Command::new("sh")
            .args(["-c", &rendered])
            .output()
            .expect("private quoting control");
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).expect("utf8");
        assert_eq!(
            stdout.lines().next(),
            Some("/workspace with 'quote/packages/leaf with 'quote")
        );
        assert!(!rendered.contains(&fixture.path().display().to_string()));
    }

    #[test]
    fn container_command_root_keeps_host_task_and_reference_control_paths() {
        let fixture = fixture();
        let root = fs::canonicalize(fixture.path()).expect("canonical fixture");
        let host = command(&root, "local", vec![]);
        assert!(host.contains(&root.display().to_string()), "{host}");
        assert!(!host.contains("/workspace with"));
        let sequence = command(&root, "sequence", vec![]);
        assert_eq!(sequence, "sequence (1 ordered steps): task local");
        assert!(!sequence.contains("/workspace with"));
    }

    #[test]
    fn container_command_root_uses_catalog_owned_runtime_namespace() {
        let fixture = fixture();
        let manifest = fixture.path().join("packages/leaf with 'quote/effigy.toml");
        let mut contents = fs::read_to_string(&manifest).expect("nested manifest");
        contents.push_str(
            r#"[containers]
default = "owned"
[containers.owned]
compose_file = "compose.yml"
primary_service = "worker"
working_dir = "/owned-catalog"
[systems]
default = "owned"
[systems.owned]
default_workspace = "worker"
[systems.owned.workspaces.worker]
container = "owned"
"#,
        );
        fs::write(&manifest, contents).expect("catalog-owned runtime");
        fs::write(
            manifest.parent().expect("catalog").join("compose.yml"),
            "services:\n  worker:\n    image: private\n",
        )
        .expect("owned compose");
        let built = built_command(fixture.path(), "leaf/check", vec![]);
        assert!(matches!(
            built.env.get("ROOT"),
            Some(EnvOverride::Template { local, raw })
                if local == "/owned-catalog/data" && raw == "{repo}/data"
        ));
        assert!(!built.command.contains("/workspace with"));
        assert!(!built.command.contains("/owned-catalog/packages"));
    }

    #[test]
    fn plan_command_keeps_env_wrapper_for_display_while_execution_delivers_structured_env() {
        let fixture = remote_fixture();
        let root = fs::canonicalize(fixture.path()).expect("canonical fixture");
        let built_exec = built_command(&root, "farmyard/check", vec![]);
        assert!(!built_exec.command.starts_with("env "));
        assert!(matches!(
            built_exec.env.get("ROOT"),
            Some(EnvOverride::Template { local, raw })
                if local == &format!("{}/data", root.join("apps/farmyard").display())
                    && raw == "{repo}/data"
        ));

        let built_plan = built_command(&root, "farmyard/check", vec!["--plan".to_owned()]);
        assert!(
            built_plan.command.starts_with("env "),
            "{}",
            built_plan.command
        );
        assert!(
            built_plan.command.contains("ROOT="),
            "{}",
            built_plan.command
        );
        assert!(built_plan.env.is_empty());
        assert!(built_plan.remote_command.is_none());
    }

    #[test]
    fn remote_command_is_absent_when_body_has_no_repo_or_project_placeholder() {
        let dir = tempfile::tempdir().expect("fixture");
        let root = fs::canonicalize(dir.path()).expect("canonical fixture");
        fs::write(
            root.join("effigy.toml"),
            r#"[tasks.check]
platform = "any"
run_in = "host"
run = "cd sub && cargo test"
env = { DATA_DIR = "{repo}/data" }
"#,
        )
        .expect("manifest");
        let built = built_command(&root, "check", vec![]);
        assert_eq!(built.command, "cd sub && cargo test");
        assert!(built.remote_command.is_none());
        assert!(matches!(
            built.env.get("DATA_DIR"),
            Some(EnvOverride::Template { local, raw })
                if local == &format!("{}/data", root.display()) && raw == "{repo}/data"
        ));
    }

    /// A platform-any shell task in a nested catalog, the shape that sent a
    /// Mac worktree path to a Linux machine (effigy#1262).
    fn remote_fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("private manifest fixture");
        fs::create_dir_all(dir.path().join("apps/farmyard")).expect("catalog");
        fs::write(
            dir.path().join("effigy.toml"),
            "[catalog.members]\nfarmyard = \"apps/farmyard\"\n",
        )
        .expect("root manifest");
        fs::write(
            dir.path().join("apps/farmyard/effigy.toml"),
            r#"[catalog]
alias = "farmyard"
[tasks.check]
platform = "any"
run_in = "host"
run = "cd {repo} && bun ../scripts/tasks/host-rust-runner.ts {args}"
env = { ROOT = "{repo}/data" }
"#,
        )
        .expect("nested manifest");
        dir
    }

    #[test]
    fn remote_command_renders_repo_as_the_machine_pwd_while_local_keeps_the_host_path() {
        let fixture = remote_fixture();
        let root = fs::canonicalize(fixture.path()).expect("canonical fixture");
        let built = built_command(&root, "farmyard/check", vec![]);
        // The task runs from its nested catalog, so `{repo}` is that catalog.
        let host = root.join("apps/farmyard").display().to_string();

        assert!(built.command.contains(&host), "{}", built.command);
        assert!(!built.command.starts_with("env "), "{}", built.command);
        assert!(matches!(
            built.env.get("ROOT"),
            Some(EnvOverride::Template { local, raw })
                if local == &format!("{host}/data") && raw == "{repo}/data"
        ));
        let remote = built
            .remote_command
            .expect("a shell task with `{repo}` has a remote form");
        assert!(remote.contains(r#"cd "${EFFIGY_TASK_ROOT}""#), "{remote}");
        assert!(remote.contains("host-rust-runner.ts"), "{remote}");
        assert!(!remote.contains(&host), "no host path in {remote}");
        assert!(!remote.contains(&root.display().to_string()), "{remote}");
    }
}
