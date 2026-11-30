use std::collections::HashMap;
use std::path::{Path, PathBuf};

use effigy_containers::{
    exec::runtime_backend_is_running, validate_container_policy, EffectiveContainerPolicy,
};
use effigy_exec::{CwdMapper, ExecAlias, ExecAliasTable};
use effigy_manifest::{
    resolve_task_execution_binding_from_parts, ManifestContainerConfig,
    ManifestContainerServiceConfig, ManifestTask, ResolvedTaskExecutionBinding,
    ResolvedWorkspaceContainer, TASK_MANIFEST_FILE,
};
use minijinja::{Environment, Value};

use crate::runner::container_command::support::validate_running_container_runtime_match;
use crate::runner::error::RunnerError;
use crate::runner::manifest::load_task_manifest;

pub(super) fn exec_alias_surface_absent(error: &RunnerError) -> bool {
    matches!(
        error,
        RunnerError::TaskManifestRead { path, error }
            if path.file_name().and_then(|name| name.to_str()) == Some(TASK_MANIFEST_FILE)
                && error.kind() == std::io::ErrorKind::NotFound
    ) || matches!(
        error,
        RunnerError::ContainerSurfaceRegistryMissing
            | RunnerError::ContainerSurfaceDefaultTargetMissing
    )
}

pub(super) fn resolve_default_exec_surface(
    repo_root: &Path,
) -> Result<ResolvedExecSurface, RunnerError> {
    let manifest_path = repo_root.join(TASK_MANIFEST_FILE);
    let manifest = load_task_manifest(&manifest_path)?;
    let container_name = resolve_default_exec_container_name(&manifest)?;
    resolve_named_exec_surface(repo_root, &container_name)
}

pub(super) fn load_named_container_config(
    repo_root: &Path,
    container_name: &str,
) -> Result<ManifestContainerConfig, RunnerError> {
    let manifest = load_task_manifest(&repo_root.join(TASK_MANIFEST_FILE))?;
    let containers = manifest
        .containers
        .ok_or(RunnerError::ContainerSurfaceRegistryMissing)?;
    containers
        .environments
        .get(container_name)
        .cloned()
        .ok_or_else(|| RunnerError::container_surface_not_defined(container_name))
}

pub(super) fn resolve_named_exec_surface(
    repo_root: &Path,
    container_name: &str,
) -> Result<ResolvedExecSurface, RunnerError> {
    let config = load_named_container_config(repo_root, container_name)?;
    let policy = effigy_containers::load_container_policy(repo_root, Some(container_name))
        .map_err(|error| {
            RunnerError::container_surface_policy("policy load", container_name, error.to_string())
        })?;
    validate_container_policy(repo_root, &policy).map_err(|error| {
        RunnerError::container_surface_policy(
            "policy validation",
            container_name,
            error.to_string(),
        )
    })?;
    // Exec surfaces attach to containers of an already-running stack; the
    // surface starts nothing itself, so the apply-time backend preflight has
    // no effect to admit here.
    Ok(ResolvedExecSurface {
        container_name: container_name.to_owned(),
        config,
        policy,
    })
}

pub(super) fn resolve_running_named_exec_surface(
    repo_root: &Path,
    container_name: &str,
) -> Result<ResolvedExecSurface, RunnerError> {
    let surface = resolve_named_exec_surface(repo_root, container_name)?;
    ensure_container_running(repo_root, &surface.policy, &surface.container_name)?;
    Ok(surface)
}

pub(super) fn build_alias_table(
    config: &ManifestContainerConfig,
) -> Result<ExecAliasTable, RunnerError> {
    let aliases = config
        .aliases
        .iter()
        .map(|(name, alias)| {
            Ok((
                name.clone(),
                ExecAlias {
                    service: alias.service().to_owned(),
                    command: render_alias_command(name, alias.command(name), config)?,
                },
            ))
        })
        .collect::<Result<HashMap<_, _>, RunnerError>>()?;
    Ok(ExecAliasTable::from_map(aliases))
}

pub(super) fn build_raw_exec_args(
    repo_root: &Path,
    invocation_cwd: &Path,
    container_name: &str,
    config: &ManifestContainerConfig,
    service: &str,
    command: &[String],
    options: RawExecOptions<'_>,
) -> Result<Vec<std::ffi::OsString>, RunnerError> {
    if command.is_empty() {
        return Err(RunnerError::task_invocation(
            "`effigy exec` requires a command to run",
        ));
    }
    let mapped_cwd = map_host_cwd(repo_root, invocation_cwd, container_name, config)?;
    let mut args = vec![std::ffi::OsString::from("exec")];
    if !options.allocate_tty {
        args.push(std::ffi::OsString::from("-T"));
    }
    if let Some((user, home)) = options.workspace_identity {
        args.push(std::ffi::OsString::from("-u"));
        args.push(std::ffi::OsString::from(user));
        if let Some(home) = home {
            args.push(std::ffi::OsString::from("-e"));
            args.push(std::ffi::OsString::from(format!("HOME={home}")));
        }
    }
    args.push(std::ffi::OsString::from("-w"));
    args.push(std::ffi::OsString::from(mapped_cwd));
    args.push(std::ffi::OsString::from(service));
    args.extend(command.iter().cloned().map(std::ffi::OsString::from));
    Ok(args)
}

pub(super) struct RawExecOptions<'a> {
    pub(super) workspace_identity: Option<(&'a str, Option<&'a str>)>,
    pub(super) allocate_tty: bool,
}

pub(super) fn resolve_exec_working_dir(
    repo_root: &Path,
    container_name: &str,
    _config: &ManifestContainerConfig,
) -> Result<PathBuf, RunnerError> {
    effigy_containers::load_container_exec_working_dir(repo_root, Some(container_name))
        .map_err(|error| RunnerError::task_invocation(error.to_string()))
}

pub(super) fn ensure_container_running(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    container_name: &str,
) -> Result<(), RunnerError> {
    if runtime_backend_is_running(policy, repo_root)? {
        validate_running_container_runtime_match(repo_root, policy)?;
        return Ok(());
    }
    Err(RunnerError::container_surface_not_running(container_name))
}

#[derive(Debug, Clone)]
pub(in crate::runner) struct ResolvedExecSurface {
    pub(in crate::runner) container_name: String,
    pub(in crate::runner) config: ManifestContainerConfig,
    pub(in crate::runner) policy: EffectiveContainerPolicy,
}

fn resolve_default_exec_container_name(
    manifest: &effigy_manifest::TaskManifest,
) -> Result<String, RunnerError> {
    if manifest.containers.is_none() {
        return Err(RunnerError::ContainerSurfaceRegistryMissing);
    }
    let binding = resolve_task_execution_binding_from_parts(
        manifest
            .task_defaults
            .as_ref()
            .and_then(|defaults| defaults.run_in),
        manifest.systems.as_ref(),
        manifest.containers.as_ref(),
        "exec",
        &ManifestTask::default(),
    )
    .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    let Some(ResolvedTaskExecutionBinding::Workspace(binding)) = binding else {
        return Err(RunnerError::ContainerSurfaceDefaultTargetMissing);
    };
    match binding.container {
        Some(ResolvedWorkspaceContainer::Named(name)) => Ok(name),
        Some(ResolvedWorkspaceContainer::Inline(_)) => Err(RunnerError::task_invocation(
            "`effigy exec` does not support inline workspace containers yet",
        )),
        None => Err(RunnerError::ContainerSurfaceDefaultTargetMissing),
    }
}

pub(super) fn map_host_cwd(
    repo_root: &Path,
    invocation_cwd: &Path,
    container_name: &str,
    config: &ManifestContainerConfig,
) -> Result<String, RunnerError> {
    let working_dir = resolve_exec_working_dir(repo_root, container_name, config)?;
    let mapper = CwdMapper::new(repo_root.to_path_buf(), working_dir);
    mapper
        .host_to_container(invocation_cwd)
        .map(|path| path.to_string_lossy().into_owned())
        .map_err(|error| RunnerError::task_invocation(error.to_string()))
}

fn render_alias_command(
    alias_name: &str,
    command: &str,
    config: &ManifestContainerConfig,
) -> Result<String, RunnerError> {
    if !command.contains("{{") && !command.contains("{%") && !command.contains("{#") {
        return Ok(command.to_owned());
    }

    let mut env = Environment::new();
    env.add_template("alias", command).map_err(|error| {
        RunnerError::task_invocation(format!(
            "failed to parse command template for alias `{alias_name}`: {error}"
        ))
    })?;

    let template = env.get_template("alias").map_err(|error| {
        RunnerError::task_invocation(format!(
            "failed to load command template for alias `{alias_name}`: {error}"
        ))
    })?;

    let context = AliasTemplateContext::from_config(config);
    template
        .render(context.to_template_value())
        .map_err(|error| {
            RunnerError::task_invocation(format!(
                "failed to render command template for alias `{alias_name}`: {error}"
            ))
        })
}

struct AliasTemplateContext {
    services: HashMap<String, AliasTemplateService>,
}

impl AliasTemplateContext {
    fn from_config(config: &ManifestContainerConfig) -> Self {
        Self {
            services: config
                .services
                .iter()
                .map(|(name, service)| (name.clone(), AliasTemplateService::from_service(service)))
                .collect(),
        }
    }

    fn to_template_value(&self) -> Value {
        let services: HashMap<String, Value> = self
            .services
            .iter()
            .map(|(name, service)| (name.clone(), service.to_template_value()))
            .collect();
        Value::from(HashMap::from([(
            "services".to_owned(),
            Value::from(services),
        )]))
    }
}

struct AliasTemplateService {
    catalog: String,
    params: HashMap<String, Value>,
}

impl AliasTemplateService {
    fn from_service(service: &ManifestContainerServiceConfig) -> Self {
        Self {
            catalog: service.catalog.clone(),
            params: service
                .params
                .iter()
                .map(|(key, value)| (key.clone(), toml_to_minijinja(value)))
                .collect(),
        }
    }

    fn to_template_value(&self) -> Value {
        Value::from(HashMap::from([
            ("catalog".to_owned(), Value::from(self.catalog.as_str())),
            ("params".to_owned(), Value::from(self.params.clone())),
        ]))
    }
}

fn toml_to_minijinja(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(value) => Value::from(value.as_str()),
        toml::Value::Integer(value) => Value::from(*value),
        toml::Value::Float(value) => Value::from(*value),
        toml::Value::Boolean(value) => Value::from(*value),
        toml::Value::Array(values) => {
            Value::from(values.iter().map(toml_to_minijinja).collect::<Vec<_>>())
        }
        toml::Value::Table(values) => Value::from(
            values
                .iter()
                .map(|(key, value)| (key.clone(), toml_to_minijinja(value)))
                .collect::<HashMap<String, Value>>(),
        ),
        toml::Value::Datetime(value) => Value::from(value.to_string()),
    }
}
