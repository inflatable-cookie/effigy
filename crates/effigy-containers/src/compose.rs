//! Docker Compose backend resolution, command building, and Barge compose delegation.
//!
//! Extracted from `src/runner/container_command.rs` — these are
//! container-domain decisions about how to invoke Docker/Colima,
//! not runner shell behavior.

use std::ffi::OsString;
use std::path::Path;

pub use barge_containers::compose::{
    parse_progress, Compose, ComposeContainer, ComposePort, ComposeSpec, ComposeTarget,
    DownOptions, ExecSpec, KillOptions, LogsOptions, OutputLineCallback, OutputStream,
    ProgressEvent, ProgressKind, PsScope, PullPolicy, UpOptions,
};
use barge_containers::{Docker, DockerTarget, Nerdctl};
use effigy_kernel::observe::Observed;
use effigy_manifest::{
    ManifestContainerDriver, ManifestContainerOnTaskExit, ManifestContainerShutdownMode,
};

use crate::EffectiveContainerPolicy;
use crate::{
    resolve_host_cli_program as manager_resolve_host_cli_program, BackendId,
    ContainerBackendDetection, ContainerManager,
};

/// The backend used to run Docker Compose commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeBackend {
    /// Docker CLI with compose plugin (`docker compose`).
    Docker,
    /// Colima nerdctl fallback (`colima nerdctl -- compose`).
    ColimaNerdctl,
}

/// Resolve which compose backend to use.
///
/// Precedence:
/// - explicit env override
/// - user-global backend preference
/// - ambient runtime detection
pub fn resolve_compose_backend() -> ComposeBackend {
    #[cfg(test)]
    if let Some(backend) = tests::test_compose_backend_override() {
        return backend;
    }
    let detection = crate::backend::ambient_detection(compose_backend_detection());
    let backend_id = crate::backend::detected_backend(&detection);
    ComposeBackend::from_backend_id(&backend_id)
}

pub fn resolve_compose_backend_for_policy(policy: &EffectiveContainerPolicy) -> ComposeBackend {
    resolve_compose_backend_for_repo(Path::new("."), policy)
}

pub fn resolve_compose_backend_for_repo(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> ComposeBackend {
    resolve_declared_backend(repo_root, &policy.name, policy.driver)
}

pub(crate) fn resolve_declared_backend(
    repo_root: &Path,
    name: &str,
    driver: ManifestContainerDriver,
) -> ComposeBackend {
    ComposeBackend::from_backend_id(&crate::backend::exact_backend(repo_root, name, driver).id)
}

/// The explicit per-invocation backend, if any.
pub(crate) fn environment_backend_override() -> Option<BackendId> {
    compose_backend_detection().backend_override
}

#[cfg(test)]
pub(crate) fn with_test_compose_backend<T>(backend: ComposeBackend, run: impl FnOnce() -> T) -> T {
    tests::with_test_compose_backend(backend, run)
}

/// Build docker compose arguments for a given policy and subcommand.
///
/// Prepends `compose -f <file>... -p <project>` before the caller's args.
pub fn compose_args<'a>(
    policy: &EffectiveContainerPolicy,
    tail: impl IntoIterator<Item = &'a str>,
) -> Vec<OsString> {
    let mut args = vec![OsString::from("compose")];
    for compose_file in &policy.compose_files {
        args.push(OsString::from("-f"));
        args.push(compose_file.as_os_str().to_os_string());
    }
    args.push(OsString::from("-p"));
    args.push(OsString::from(policy.project_name.as_str()));
    args.extend(tail.into_iter().map(OsString::from));
    args
}

pub fn normalize_compose_command_args(
    policy: &EffectiveContainerPolicy,
    args: &[OsString],
) -> Vec<OsString> {
    match args.first().map(|value| value.to_string_lossy()) {
        Some(first) if first == "compose" => args.to_vec(),
        _ => {
            let mut normalized = vec![OsString::from("compose")];
            for compose_file in &policy.compose_files {
                normalized.push(OsString::from("-f"));
                normalized.push(compose_file.as_os_str().to_os_string());
            }
            normalized.push(OsString::from("-p"));
            normalized.push(OsString::from(policy.project_name.as_str()));
            normalized.extend(args.iter().cloned());
            normalized
        }
    }
}

/// Build standard detached bring-up args.
///
/// The one apply: bring the project up without a recreate flag (`--build` is
/// not one: it keeps a changed Dockerfile built). Compose recreates exactly
/// the services whose rendered configuration changed.
pub fn compose_up_args(policy: &EffectiveContainerPolicy) -> Vec<OsString> {
    let mut args = compose_args(policy, ["up", "-d", "--build", "--remove-orphans"]);
    if let Some(directory) = policy
        .compose_files
        .first()
        .and_then(|file| file.parent())
        .filter(|_| policy.render.is_some())
    {
        args.splice(
            1..1,
            [
                OsString::from("--project-directory"),
                directory.as_os_str().to_owned(),
            ],
        );
    }
    args
}

/// Resolve the final program and arguments for a compose invocation.
///
/// For `ComposeBackend::Docker`, returns `("docker", args)`.
/// For `ComposeBackend::ColimaNerdctl`, wraps in `colima nerdctl --profile <p> -- <args>`.
pub fn compose_invocation(
    policy: &EffectiveContainerPolicy,
    args: &[OsString],
) -> (&'static str, Vec<OsString>) {
    compose_invocation_for_repo(Path::new("."), policy, args)
}

pub fn compose_invocation_for_repo(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    args: &[OsString],
) -> (&'static str, Vec<OsString>) {
    let normalized_args = normalize_compose_command_args(policy, args);
    let detection = compose_backend_detection_for_policy(repo_root, policy);
    let (program, resolved_args) = ContainerManager::defaults()
        .compose_process_invocation(&detection, policy.profile.as_str(), &normalized_args)
        .unwrap_or_else(|_| {
            (
                OsString::from("colima"),
                colima_nerdctl_args(policy, &normalized_args),
            )
        });
    let program = if program == "docker" {
        "docker"
    } else {
        "colima"
    };
    (program, resolved_args)
}

/// Human-readable label for a shutdown mode.
pub fn shutdown_label(mode: ManifestContainerShutdownMode) -> &'static str {
    match mode {
        ManifestContainerShutdownMode::Graceful => "graceful",
        ManifestContainerShutdownMode::Immediate => "immediate",
    }
}

/// Human-readable label for the on_task_exit policy.
pub fn on_task_exit_label(mode: ManifestContainerOnTaskExit) -> &'static str {
    match mode {
        ManifestContainerOnTaskExit::Stop => "stop",
        ManifestContainerOnTaskExit::LeaveRunning => "leave-running",
    }
}

pub fn resolve_host_cli_program(program: &str) -> OsString {
    manager_resolve_host_cli_program(program)
}

/// Build a Barge [`ComposeTarget`] for `policy` using Effigy's resolved backend
/// and recorded Docker target or Colima handle.
pub fn compose_target_for_repo(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<ComposeTarget, String> {
    let backend_id = resolve_compose_backend_id(repo_root, policy);
    if backend_id == BackendId::docker_compose() {
        let mut docker = Docker::new().with_program(resolve_host_cli_program("docker"));
        if let Observed::Verified(Some(record), _) =
            crate::policy::render::recorded_backend(repo_root, &policy.name)
        {
            if record.engine == BackendId::docker_compose().as_str()
                && !record.context.trim().is_empty()
            {
                docker = docker.with_target(DockerTarget::parse(&record.context));
            }
        }
        return Ok(ComposeTarget::from(docker));
    }
    let colima = crate::colima::colima_handle()?;
    Nerdctl::colima(colima, &policy.profile)
        .map(ComposeTarget::from)
        .map_err(|error| error.to_string())
}

/// Build a Barge [`ComposeSpec`] for `policy`.
pub fn compose_spec_for_repo(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<ComposeSpec, String> {
    let target = compose_target_for_repo(repo_root, policy)?;
    let is_nerdctl = matches!(target, ComposeTarget::Nerdctl(_));
    let mut spec = ComposeSpec::new(target, &policy.project_name, policy.compose_files.clone());
    spec.working_dir = if is_nerdctl && policy.render.is_some() {
        policy
            .compose_files
            .first()
            .and_then(|file| file.parent())
            .filter(|dir| dir.is_dir())
            .map(Path::to_path_buf)
            .or_else(|| {
                (!repo_root.as_os_str().is_empty() && repo_root.is_dir())
                    .then(|| repo_root.to_path_buf())
            })
    } else if !repo_root.as_os_str().is_empty() && repo_root.is_dir() {
        Some(repo_root.to_path_buf())
    } else {
        None
    };
    if let Some(recovery_files) =
        crate::policy::ports::resolved_ephemeral_port_recovery_compose_files(repo_root, policy)
            .map_err(|error| error.to_string())?
    {
        spec.files = recovery_files;
    }
    Ok(spec)
}

/// Build a validated Barge [`Compose`] handle for `policy`.
pub fn compose_for_repo(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Compose, String> {
    Compose::new(compose_spec_for_repo(repo_root, policy)?).map_err(|error| error.to_string())
}

/// Build a validated fileless Barge [`Compose`] handle for project-scoped `ps`
/// queries without opening compose files.
pub fn compose_fileless_for_repo(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Compose, String> {
    let target = compose_target_for_repo(repo_root, policy)?;
    let spec = ComposeSpec::new(target, &policy.project_name, Vec::new());
    Compose::new(spec).map_err(|error| error.to_string())
}

fn resolve_compose_backend_id(repo_root: &Path, policy: &EffectiveContainerPolicy) -> BackendId {
    #[cfg(test)]
    if let Some(backend) = tests::test_compose_backend_override() {
        if environment_backend_override().is_none() {
            return backend.backend_id();
        }
    }
    crate::backend::exact_backend(repo_root, &policy.name, policy.driver).id
}

fn colima_nerdctl_args(policy: &EffectiveContainerPolicy, args: &[OsString]) -> Vec<OsString> {
    let mut resolved = vec![
        OsString::from("nerdctl"),
        OsString::from("--profile"),
        OsString::from(policy.profile.as_str()),
        OsString::from("--"),
    ];
    resolved.extend(args.iter().cloned());
    resolved
}

#[cfg(not(test))]
fn compose_backend_detection() -> ContainerBackendDetection {
    ContainerBackendDetection::from_env_and_path()
}

#[cfg(test)]
fn compose_backend_detection() -> ContainerBackendDetection {
    let mut detection = ContainerBackendDetection::from_env_and_path();
    if let Some(backend) = tests::test_compose_backend_override() {
        detection.backend_override = Some(backend.backend_id());
    }
    detection
}

fn compose_backend_detection_for_policy(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> ContainerBackendDetection {
    let mut detection = compose_backend_detection();
    detection.backend_override =
        Some(crate::backend::exact_backend(repo_root, &policy.name, policy.driver).id);
    detection
}

impl ComposeBackend {
    #[cfg(test)]
    fn backend_id(self) -> BackendId {
        match self {
            Self::Docker => BackendId::docker_compose(),
            Self::ColimaNerdctl => BackendId::colima_nerdctl(),
        }
    }

    fn from_backend_id(value: &BackendId) -> Self {
        if *value == BackendId::docker_compose() {
            Self::Docker
        } else {
            Self::ColimaNerdctl
        }
    }
}

#[cfg(test)]
#[path = "compose/tests.rs"]
mod tests;
