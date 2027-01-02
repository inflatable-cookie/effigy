//! Docker Compose backend resolution, command building, and Barge compose delegation.
//!
//! Extracted from `src/runner/container_command.rs` — these are
//! container-domain decisions about how to invoke Docker/Colima,
//! not runner shell behavior.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

pub use barge_containers::compose::{
    parse_progress, Compose, ComposeContainer, ComposePort, ComposeSpec, ComposeTarget,
    DownOptions, ExecSpec, KillOptions, LogsOptions, OutputLineCallback, OutputStream,
    ProgressEvent, ProgressKind, PsScope, PullPolicy, UpOptions,
};
use barge_containers::{Docker, DockerTarget, Nerdctl};
use effigy_kernel::observe::Observed;
use effigy_manifest::{ManifestContainerOnTaskExit, ManifestContainerShutdownMode};

use crate::environment::select_backend;
#[cfg(test)]
use crate::environment::BackendKind;
use crate::BackendId;
use crate::EffectiveContainerPolicy;

pub use crate::backend::resolve_host_cli_program;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerInvocation {
    pub backend_id: BackendId,
    pub repo_root: PathBuf,
    pub profile: String,
    pub program: OsString,
    pub args: Vec<OsString>,
    pub label: String,
}

pub fn runtime_invocation_plan(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    docker_program: impl Into<OsString>,
    args: &[OsString],
    label: &str,
) -> ContainerInvocation {
    let backend = select_backend(repo_root, policy);
    let (program, args) = backend.cli_invocation(docker_program, args);
    ContainerInvocation {
        backend_id: backend.engine,
        repo_root: repo_root.to_owned(),
        profile: policy.profile.clone(),
        program,
        args,
        label: label.to_owned(),
    }
}

pub fn compose_invocation_plan(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    label: &str,
) -> ContainerInvocation {
    let args = args
        .into_iter()
        .map(|arg| arg.as_ref().to_owned())
        .collect::<Vec<_>>();
    runtime_invocation_plan(
        repo_root,
        policy,
        "docker",
        &normalize_compose_command_args(policy, &args),
        label,
    )
}

/// The explicit per-invocation backend, if any.
pub(crate) fn environment_backend_override() -> Option<BackendId> {
    #[cfg(test)]
    if let Some(backend) = tests::test_compose_backend_override() {
        return Some(if backend == BackendKind::Colima {
            BackendId::colima_nerdctl()
        } else {
            BackendId::docker_compose()
        });
    }
    crate::backend::backend_override_from_env()
}

#[cfg(test)]
pub(crate) fn with_test_compose_backend<T>(backend: BackendKind, run: impl FnOnce() -> T) -> T {
    tests::with_test_compose_backend(backend, run)
}

/// Build docker compose arguments for a given policy and subcommand.
///
/// Prepends `compose -f <file>... -p <project>` before the caller's args.
pub fn compose_args<'a>(
    policy: &EffectiveContainerPolicy,
    tail: impl IntoIterator<Item = &'a str>,
) -> Vec<OsString> {
    compose_project_args(
        policy,
        &policy.project_name,
        tail.into_iter().map(OsString::from),
    )
}

pub fn compose_project_args(
    policy: &EffectiveContainerPolicy,
    project: &str,
    tail: impl IntoIterator<Item = OsString>,
) -> Vec<OsString> {
    let mut args = vec![OsString::from("compose")];
    for compose_file in &policy.compose_files {
        args.push(OsString::from("-f"));
        args.push(compose_file.as_os_str().to_os_string());
    }
    args.push(OsString::from("-p"));
    args.push(OsString::from(project));
    args.extend(tail);
    args
}

fn normalize_compose_command_args(
    policy: &EffectiveContainerPolicy,
    args: &[OsString],
) -> Vec<OsString> {
    if args.first().is_some_and(|arg| arg == "compose") {
        args.to_vec()
    } else {
        compose_project_args(policy, &policy.project_name, args.iter().cloned())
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
/// Docker uses the arguments directly. Colima wraps them in
/// `colima nerdctl --profile <p> -- <args>`.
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
    let backend = select_backend(repo_root, policy);
    let (_, resolved_args) = backend.cli_invocation("docker", &normalized_args);
    let program = if backend.is_colima() {
        "colima"
    } else {
        "docker"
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

/// Build a Barge [`ComposeTarget`] for `policy` using Effigy's resolved backend
/// and recorded Docker target or Colima handle.
pub fn compose_target_for_repo(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<ComposeTarget, String> {
    if !select_backend(repo_root, policy).is_colima() {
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

#[cfg(test)]
#[path = "compose/tests.rs"]
mod tests;
