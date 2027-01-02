use crate::runner::error::RunnerError;
use effigy_containers::{load_container_policy_with_workspace, EffectiveContainerPolicy};

/// The one execution-binding vocabulary. The runner names the shared enum
/// rather than decoding a second one beside it (effigy#971).
pub(in crate::runner) use effigy_execution::ExecutionBindingKind;
use effigy_manifest::{
    resolve_task_execution_binding_from_parts, ManifestContainersConfig, ManifestSystemsConfig,
    ManifestTask, ManifestWorkspaceConfig, ResolvedTaskExecutionBinding,
};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(in crate::runner) enum ContainerExecutionBinding {
    None,
    Host,
    Container {
        name: Option<String>,
        workspace: Option<ManifestWorkspaceConfig>,
    },
}

impl ContainerExecutionBinding {
    pub(in crate::runner) fn container_name(&self) -> Option<&str> {
        match self {
            Self::Container { name, .. } => name.as_deref(),
            Self::None | Self::Host => None,
        }
    }

    pub(in crate::runner) fn requested_container_name(&self) -> Option<Option<&str>> {
        match self {
            Self::Container { name, .. } => Some(name.as_deref()),
            Self::None | Self::Host => None,
        }
    }

    pub(in crate::runner) fn load_effective_policy(
        &self,
        repo_root: &Path,
    ) -> Result<Option<EffectiveContainerPolicy>, RunnerError> {
        match self {
            Self::Container { name, workspace } => {
                load_container_policy_with_workspace(repo_root, name.as_deref(), workspace.as_ref())
                    .map(Some)
                    .map_err(|error| RunnerError::task_invocation(error.to_string()))
            }
            Self::None | Self::Host => Ok(None),
        }
    }

    pub(in crate::runner) fn exec_working_dir(
        &self,
        repo_root: &Path,
    ) -> Result<Option<PathBuf>, RunnerError> {
        match self {
            Self::Container { name, .. } => {
                effigy_containers::load_container_exec_working_dir(repo_root, name.as_deref())
                    .map(Some)
                    .map_err(|error| RunnerError::task_invocation(error.to_string()))
            }
            Self::None | Self::Host => Ok(None),
        }
    }
}

#[derive(Debug, Clone)]
pub(in crate::runner) struct ExecutionBindingResolution {
    binding: ContainerExecutionBinding,
    kind: ExecutionBindingKind,
    requested_container_name: Option<String>,
}

impl ExecutionBindingResolution {
    pub(in crate::runner) fn binding(&self) -> &ContainerExecutionBinding {
        &self.binding
    }

    pub(in crate::runner) fn kind(&self) -> ExecutionBindingKind {
        self.kind
    }

    pub(in crate::runner) fn requested_container_name(&self) -> Option<&str> {
        self.requested_container_name.as_deref()
    }

    pub(in crate::runner) fn effective_policy(
        &self,
        repo_root: &Path,
    ) -> Result<Option<EffectiveContainerPolicy>, RunnerError> {
        self.binding.load_effective_policy(repo_root)
    }

    pub(in crate::runner) fn exec_working_dir(
        &self,
        repo_root: &Path,
    ) -> Result<Option<PathBuf>, RunnerError> {
        self.binding.exec_working_dir(repo_root)
    }
}

pub(in crate::runner) fn resolve_container_execution_binding(
    default_run_in: Option<effigy_manifest::ManifestTaskRunIn>,
    systems: Option<&ManifestSystemsConfig>,
    containers: Option<&ManifestContainersConfig>,
    task_name: &str,
    task: &ManifestTask,
    runtime_surface: &str,
) -> Result<ContainerExecutionBinding, RunnerError> {
    match resolve_task_execution_binding_from_parts(
        default_run_in,
        systems,
        containers,
        task_name,
        task,
    )
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?
    {
        Some(ResolvedTaskExecutionBinding::Workspace(binding)) => {
            match binding.container {
                Some(name) => Ok(
                    ContainerExecutionBinding::Container {
                        name: Some(name),
                        workspace: Some(binding.workspace_config),
                    },
                ),
                None => Err(RunnerError::task_invocation(format!(
                    "task `{task_name}` uses workspace execution binding `{}.{}`, but {runtime_surface} requires that workspace to declare a backing container",
                    binding.system, binding.workspace
                ))),
            }
        }
        Some(ResolvedTaskExecutionBinding::Host) => Ok(ContainerExecutionBinding::Host),
        None => Ok(ContainerExecutionBinding::None),
    }
}

pub(in crate::runner) fn resolve_execution_binding_resolution(
    default_run_in: Option<effigy_manifest::ManifestTaskRunIn>,
    systems: Option<&ManifestSystemsConfig>,
    containers: Option<&ManifestContainersConfig>,
    task_name: &str,
    task: &ManifestTask,
    runtime_surface: &str,
) -> Result<ExecutionBindingResolution, RunnerError> {
    let binding = resolve_container_execution_binding(
        default_run_in,
        systems,
        containers,
        task_name,
        task,
        runtime_surface,
    )?;
    let kind = match &binding {
        ContainerExecutionBinding::None => ExecutionBindingKind::None,
        ContainerExecutionBinding::Host => ExecutionBindingKind::Host,
        ContainerExecutionBinding::Container { .. } => ExecutionBindingKind::NamedContainer,
    };
    let requested_container_name = binding
        .requested_container_name()
        .flatten()
        .map(str::to_owned);
    Ok(ExecutionBindingResolution {
        binding,
        kind,
        requested_container_name,
    })
}
