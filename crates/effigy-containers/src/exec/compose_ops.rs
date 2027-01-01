//! Route Compose execution (`up`, `down`, `kill`, `ps`, `logs`, `exec`)
//! through [`barge_containers::compose::Compose`].
//!
//! Direct-child Docker and empty-env Colima invocations execute through Barge's
//! `Compose` API while mirroring streaming lines into Effigy's
//! [`DetachedOutputRecord`]. Secret-bearing Colima launches (`compose-env`)
//! prepare their argv via [`Compose::up_invocation`] and spawn through
//! [`super::retained`] under Effigy kernel custody (`RetainedComposeOwner`).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io::Write as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use barge_containers::compose::{
    Compose, ComposeContainer, ComposeSpec, ComposeTarget, DownOptions, ExecSpec, KillOptions,
    LogsOptions, ProgressEvent, ProgressKind, PsScope, PullPolicy, UpOptions,
};
use effigy_ui::steps::ContainerPhase;

use super::implementation::{
    name_store_conflict, take_stale_owned_container, ContainerExecError, CONTAINER_SHUTDOWN_TIMEOUT,
};
use super::process::{detached_failure, error_is_timeout, DetachedOutputRecord};
use super::retained::{detached as retained_detached, launch_budget, RetainedComposeOwner};
use super::volume_ownership::{
    admit_compose_volume_effect, admit_compose_volume_up, UpVolumeEntry, VolumeReusePolicy,
};
use effigy_manifest::ManifestContainerShutdownMode;

use crate::compose::{compose_fileless_for_repo, compose_for_repo, compose_target_for_repo};
use crate::EffectiveContainerPolicy;

const DEFAULT_COMPOSE_CAPTURE_TIMEOUT: Duration = Duration::from_secs(600);
const DEFAULT_STOP_GRACE_SECS: u64 = 10;
const SHUTDOWN_SERVICE_OVERHEAD_SECS: u64 = 15;
const SHUTDOWN_BASE_BUFFER_SECS: u64 = 60;
const MAX_CONTAINER_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(300);

fn declared_service_count_for_policy(policy: &EffectiveContainerPolicy) -> usize {
    let mut services = BTreeSet::new();
    let mut had_unreadable = false;
    for file in &policy.compose_files {
        let Ok(body) = policy.read_compose(file) else {
            had_unreadable = true;
            continue;
        };
        if crate::policy::restart::visit_compose_services(&body, |name, _| {
            services.insert(name.to_owned());
        })
        .is_err()
        {
            had_unreadable = true;
        }
    }
    if services.is_empty() && had_unreadable {
        1
    } else {
        services.len()
    }
}

/// Compute the Compose shutdown timeout scaled by unique declared services.
///
/// Floors at [`CONTAINER_SHUTDOWN_TIMEOUT`] (60s) and caps at 300s.
pub fn shutdown_timeout_for_policy(policy: &EffectiveContainerPolicy) -> Duration {
    shutdown_timeout_for_policy_with_grace(policy, None)
}

pub(super) fn shutdown_timeout_for_policy_with_grace(
    policy: &EffectiveContainerPolicy,
    grace_secs: Option<u32>,
) -> Duration {
    let service_count =
        u64::try_from(declared_service_count_for_policy(policy)).unwrap_or(u64::MAX);
    let per_service_grace = grace_secs.map_or(DEFAULT_STOP_GRACE_SECS, u64::from);
    let per_service_budget = per_service_grace.saturating_add(SHUTDOWN_SERVICE_OVERHEAD_SECS);
    let scaled_secs = service_count
        .saturating_mul(per_service_budget)
        .saturating_add(SHUTDOWN_BASE_BUFFER_SECS);
    Duration::from_secs(scaled_secs)
        .clamp(CONTAINER_SHUTDOWN_TIMEOUT, MAX_CONTAINER_SHUTDOWN_TIMEOUT)
}

fn compose_down_timeout_recovery(policy: &EffectiveContainerPolicy) -> String {
    if policy.is_inline_workspace() {
        return format!(
            "some containers for inline workspace `{}` (compose project `{}`) may still finish stopping in the background; verify remaining containers for project `{}` before retrying",
            policy.name, policy.project_name, policy.project_name
        );
    }
    let trimmed = policy.name.trim();
    let retry_command = if trimmed.is_empty() {
        "effigy container down".to_owned()
    } else {
        format!("effigy container {trimmed} down")
    };
    format!(
        "some containers may still finish stopping in the background; re-running `{retry_command}` settles state and removes any remaining gateway routes"
    )
}

fn map_compose_down_error(
    command: &str,
    policy: &EffectiveContainerPolicy,
    timeout: Duration,
    error: barge_containers::Error,
) -> ContainerExecError {
    match error {
        barge_containers::Error::Deadline(operation) => {
            let timeout_label = super::colima_runtime::format_timeout_duration(timeout);
            let recovery = compose_down_timeout_recovery(policy);
            ContainerExecError::Failure {
                command: command.to_owned(),
                code: None,
                stdout: String::new(),
                stderr: format!(
                    "[effigy] command timed out after {timeout_label}: {operation} exceeded its deadline\n{recovery}"
                ),
            }
        }
        other => map_barge_error(command, other),
    }
}

/// Map a Barge error into [`ContainerExecError`], preserving Effigy's
/// `"command timed out"` classification text and bounded captured output.
pub(super) fn map_barge_error(command: &str, error: barge_containers::Error) -> ContainerExecError {
    match error {
        barge_containers::Error::Io { operation, source } => ContainerExecError::Launch {
            command: operation.to_owned(),
            error: source,
        },
        barge_containers::Error::InvalidSpec(reason)
        | barge_containers::Error::InvalidOutput(reason) => ContainerExecError::Failure {
            command: command.to_owned(),
            code: None,
            stdout: String::new(),
            stderr: reason.to_owned(),
        },
        barge_containers::Error::Deadline(operation) => ContainerExecError::Failure {
            command: command.to_owned(),
            code: None,
            stdout: String::new(),
            stderr: format!("{operation} command timed out"),
        },
        barge_containers::Error::Cancelled(operation) => ContainerExecError::Failure {
            command: command.to_owned(),
            code: None,
            stdout: String::new(),
            stderr: format!("{operation} was cancelled"),
        },
        barge_containers::Error::Failed { status, output, .. } => ContainerExecError::Failure {
            command: command.to_owned(),
            code: status.code(),
            stdout: output
                .as_ref()
                .map(|bytes| String::from_utf8_lossy(bytes.stdout()).into_owned())
                .unwrap_or_default(),
            stderr: output
                .as_ref()
                .map(|bytes| String::from_utf8_lossy(bytes.stderr()).into_owned())
                .unwrap_or_default(),
        },
    }
}

fn build_compose(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    command: &str,
) -> Result<Compose, ContainerExecError> {
    compose_for_repo(repo_root, policy).map_err(|reason| ContainerExecError::Failure {
        command: command.to_owned(),
        code: None,
        stdout: String::new(),
        stderr: reason,
    })
}

fn compose_spec_for_up(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    request: &ComposeUpRequest,
) -> Result<ComposeSpec, String> {
    let mut spec = crate::compose::compose_spec_for_repo(repo_root, policy)?;
    if let Some(files) = &request.compose_files_override {
        spec.files = files.clone();
    }
    Ok(spec)
}

fn build_compose_for_up(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    request: &ComposeUpRequest,
    command: &str,
) -> Result<Compose, ContainerExecError> {
    let spec = compose_spec_for_up(repo_root, policy, request).map_err(|reason| {
        ContainerExecError::Failure {
            command: command.to_owned(),
            code: None,
            stdout: String::new(),
            stderr: reason,
        }
    })?;
    Compose::new(spec).map_err(|error| map_barge_error(command, error))
}

fn success_output() -> Output {
    Output {
        status: ExitStatus::from_raw(0),
        stdout: Vec::new(),
        stderr: Vec::new(),
    }
}

fn timeout_from_deadline(
    deadline: Option<Instant>,
    label: &str,
) -> Result<Duration, ContainerExecError> {
    match deadline {
        Some(limit) => launch_budget(limit, label).map_err(|error| match error {
            ContainerExecError::Launch { error: io_err, .. }
                if io_err.to_string().contains("deadline expired") =>
            {
                ContainerExecError::Failure {
                    command: label.to_owned(),
                    code: None,
                    stdout: String::new(),
                    stderr: format!("{label} command timed out"),
                }
            }
            other => other,
        }),
        None => Ok(DEFAULT_COMPOSE_CAPTURE_TIMEOUT),
    }
}

/// Tear down a Compose stack via Barge `Compose::{kill, down_with_progress}`.
///
/// This performs no Colima VirtioFS release: teardown callers run
/// post-teardown inventory and volume commands after this returns, then
/// release exactly once at the very end of their own sequence (effigy#1241).
/// Only the direct [`super::implementation::shutdown_container`] wrapper,
/// which owns no post-teardown steps, releases after this returns.
pub fn shutdown_container_with_progress(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    remove_volumes: bool,
    progress: &mut dyn FnMut(ProgressEvent),
) -> Result<(), ContainerExecError> {
    let _volumes = if remove_volumes {
        Some(admit_compose_volume_effect(repo_root, policy, true, None)?)
    } else {
        None
    };
    let compose = build_compose(repo_root, policy, "docker compose down")?;
    if policy.shutdown == ManifestContainerShutdownMode::Immediate && !remove_volumes {
        compose
            .kill(&KillOptions::default(), CONTAINER_SHUTDOWN_TIMEOUT)
            .map_err(|error| map_barge_error("docker compose kill", error))?;
    }
    let mut down_options = DownOptions::default();
    down_options.remove_volumes = remove_volumes;
    down_options.remove_orphans = true;
    let shutdown_timeout = shutdown_timeout_for_policy_with_grace(policy, down_options.grace_secs);
    let timing = ContainerPhase::start("compose_down", &policy.project_name);
    let result = compose
        .down_with_progress(&down_options, shutdown_timeout, |event| {
            let action = match event.kind {
                ProgressKind::Stopping => Some("stopping"),
                ProgressKind::Stopped => Some("stopped"),
                ProgressKind::Removing => Some("removing"),
                ProgressKind::Removed => Some("removed"),
                _ => None,
            };
            if let Some(action) = action {
                timing.progress(action, &event.subject);
            }
            progress(event);
        })
        .map_err(|error| {
            map_compose_down_error("docker compose down", policy, shutdown_timeout, error)
        });
    if result.is_ok() {
        crate::policy::ports::clear_ephemeral_port_recovery(repo_root, policy);
    }
    timing.finish(result)
}

/// Query Compose container inventory for `policy` through Barge [`Compose::ps`].
pub fn compose_ps_for_policy(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    scope: PsScope,
    timeout: Duration,
) -> Result<Vec<ComposeContainer>, ContainerExecError> {
    let compose = if policy.compose_files.is_empty() {
        compose_fileless_for_repo(repo_root, policy)
    } else {
        compose_for_repo(repo_root, policy)
    }
    .map_err(|reason| ContainerExecError::Failure {
        command: "docker compose ps".to_owned(),
        code: None,
        stdout: String::new(),
        stderr: reason,
    })?;
    compose
        .ps(scope, timeout)
        .map_err(|error| map_barge_error("docker compose ps", error))
}

/// Execute a Compose service command through Barge [`Compose::exec`].
pub fn run_compose_exec_for_policy(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    spec: &ExecSpec,
    timeout: Duration,
) -> Result<Output, ContainerExecError> {
    let compose = build_compose(repo_root, policy, "docker compose exec")?;
    compose
        .exec(spec, timeout)
        .map_err(|error| map_barge_error("docker compose exec", error))
}

/// Prepare a Compose logs command via Barge [`Compose::logs_invocation`] so
/// streaming callers retain terminal stdio/process-group supervision while
/// sharing Barge's Compose argument builder.
pub fn prepare_compose_logs_command(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    options: &LogsOptions,
) -> Result<(OsString, Vec<OsString>), ContainerExecError> {
    let compose = build_compose(repo_root, policy, "docker compose logs")?;
    let invocation = compose
        .logs_invocation(options, DEFAULT_COMPOSE_CAPTURE_TIMEOUT)
        .map_err(|error| map_barge_error("docker compose logs", error))?;
    Ok((
        invocation.program().to_os_string(),
        invocation
            .arguments()
            .map(OsStr::to_os_string)
            .collect::<Vec<_>>(),
    ))
}

/// Read Compose service logs through Barge [`Compose::logs`].
pub fn run_compose_logs_for_policy(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    options: &LogsOptions,
    timeout: Duration,
) -> Result<Output, ContainerExecError> {
    let compose = build_compose(repo_root, policy, "docker compose logs")?;
    compose
        .logs(options, timeout)
        .map_err(|error| map_barge_error("docker compose logs", error))
}

/// Typed `compose up` request routed through Barge [`Compose`].
#[derive(Debug, Clone, Default)]
pub struct ComposeUpRequest {
    pub detached: bool,
    pub build: bool,
    pub remove_orphans: bool,
    pub force_recreate: bool,
    pub no_deps: bool,
    pub services: Vec<String>,
    pub compose_files_override: Option<Vec<PathBuf>>,
}

/// Run `compose up` via Barge, preserving Colima bring-up serialization, K12
/// kernel-custody interpolation when `env` carries VM values, raw line
/// streaming, [`DetachedOutputRecord`] log retention, and cancellation.
#[allow(clippy::too_many_arguments)]
pub fn run_compose_up_with_env_owner(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    request: &ComposeUpRequest,
    label: &str,
    env: &[(String, OsString)],
    stop_requested: Option<&AtomicBool>,
    on_line: &mut dyn FnMut(&str),
    deadline: Option<Instant>,
    owner: Option<&mut RetainedComposeOwner<'_, '_>>,
) -> Result<Output, ContainerExecError> {
    run_compose_up_with_volumes(
        repo_root,
        policy,
        request,
        VolumeReusePolicy::AllowExisting,
        label,
        env,
        stop_requested,
        on_line,
        deadline,
        owner,
        None,
    )
    .map(|(output, _volumes)| output)
}

/// Callback invoked with the admitted persistent volume dispositions right
/// before Compose executes.
pub type VolumeAdmissionCallback<'a> = &'a mut dyn FnMut(&[UpVolumeEntry]);

/// Like [`run_compose_up_with_env_owner`], enforcing `reuse_policy` under the
/// volume gate, invoking `on_admitted` right before Compose runs, and returning
/// the persistent named volume dispositions captured under that gate.
#[allow(clippy::too_many_arguments)]
pub fn run_compose_up_with_volumes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    request: &ComposeUpRequest,
    reuse_policy: VolumeReusePolicy,
    label: &str,
    env: &[(String, OsString)],
    stop_requested: Option<&AtomicBool>,
    on_line: &mut dyn FnMut(&str),
    deadline: Option<Instant>,
    owner: Option<&mut RetainedComposeOwner<'_, '_>>,
    on_admitted: Option<VolumeAdmissionCallback<'_>>,
) -> Result<(Output, Vec<UpVolumeEntry>), ContainerExecError> {
    let _bringup_guard =
        super::colima_runtime::acquire_colima_profile_bringup_guard(policy, repo_root)?;
    let admission = admit_compose_volume_up(repo_root, policy, reuse_policy, deadline)?;
    if let Some(callback) = on_admitted {
        callback(&admission.volumes);
    }
    let is_colima = matches!(
        compose_target_for_repo(repo_root, policy),
        Ok(ComposeTarget::Nerdctl(_))
    );
    let compose = build_compose_for_up(repo_root, policy, request, label)?;
    let timeout = timeout_from_deadline(deadline, label)?;
    let mut up_options = UpOptions::default();
    up_options.detached = request.detached;
    up_options.build = request.build;
    up_options.pull = PullPolicy::Default;
    up_options.remove_orphans = request.remove_orphans;
    up_options.force_recreate = request.force_recreate;
    up_options.no_deps = request.no_deps;
    up_options.services = request.services.clone();

    let output = if is_colima && !env.is_empty() {
        let invocation = compose
            .up_invocation(&up_options, timeout)
            .map_err(|error| map_barge_error(label, error))?;
        let program = invocation.program().to_os_string();
        let args = invocation
            .arguments()
            .map(OsStr::to_os_string)
            .collect::<Vec<_>>();
        let Some(owner) = owner else {
            // Direct-child callers without kernel Run custody must still refuse
            // VM interpolation before spawning.
            crate::policy::render::compose_invocation_args(&program, &args, env)
                .and_then(|prepared| prepared.require_retained_custody_for_interpolation())
                .map_err(|error| ContainerExecError::Launch {
                    command: label.to_owned(),
                    error,
                })?;
            unreachable!("colima with non-empty env always requires retained custody");
        };
        let deadline = deadline.unwrap_or_else(|| Instant::now() + DEFAULT_COMPOSE_CAPTURE_TIMEOUT);
        ContainerPhase::measure("compose_up", &policy.project_name, || {
            retained_detached(
                repo_root,
                &program,
                &args,
                label,
                env,
                stop_requested,
                on_line,
                deadline,
                owner,
            )
        })?
    } else {
        run_barge_compose_up_observed(
            repo_root,
            policy,
            &compose,
            request,
            label,
            env,
            stop_requested,
            on_line,
            deadline,
            is_colima,
        )?
    };
    Ok((output, admission.volumes))
}

#[allow(clippy::too_many_arguments)]
fn run_barge_compose_up_observed(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    compose: &Compose,
    request: &ComposeUpRequest,
    label: &str,
    env: &[(String, OsString)],
    stop_requested: Option<&AtomicBool>,
    on_line: &mut dyn FnMut(&str),
    deadline: Option<Instant>,
    is_colima: bool,
) -> Result<Output, ContainerExecError> {
    // Re-attach host env into the spec when Docker runs with non-empty secret env.
    let compose_with_env = if !env.is_empty() {
        let mut spec = compose_spec_for_up(repo_root, policy, request).map_err(|reason| {
            ContainerExecError::Failure {
                command: label.to_owned(),
                code: None,
                stdout: String::new(),
                stderr: reason,
            }
        })?;
        let mut env_map = BTreeMap::new();
        for (key, value) in env {
            let text = value.to_str().ok_or_else(|| ContainerExecError::Failure {
                command: label.to_owned(),
                code: None,
                stdout: String::new(),
                stderr: format!("environment override `{key}` must be valid UTF-8"),
            })?;
            env_map.insert(key.clone(), text.to_owned());
        }
        spec.env = barge_containers::Environment::from(env_map);
        Some(Compose::new(spec).map_err(|error| map_barge_error(label, error))?)
    } else {
        None
    };
    let compose_ref = compose_with_env.as_ref().unwrap_or(compose);

    let attempt = |sink: &mut dyn FnMut(&str)| -> Result<Output, ContainerExecError> {
        let remaining = timeout_from_deadline(deadline, label)?;
        let record = DetachedOutputRecord::for_project(repo_root, &policy.project_name).map_err(
            |error| ContainerExecError::Launch {
                command: label.to_owned(),
                error,
            },
        )?;
        let file = record
            .open_file()
            .map_err(|error| ContainerExecError::Launch {
                command: format!("{label} ({})", record.path.display()),
                error,
            })?;
        let file_cell = RefCell::new(file);
        let sink_cell = RefCell::new(sink);
        let callback = |_stream: barge_containers::compose::OutputStream, bytes: &[u8]| {
            if let Ok(mut guard) = file_cell.try_borrow_mut() {
                let _ = guard.write_all(bytes);
                let _ = guard.write_all(b"\n");
            }
            let text = String::from_utf8_lossy(bytes);
            if let Ok(mut guard) = sink_cell.try_borrow_mut() {
                (*guard)(&text);
            }
        };
        let mut options = UpOptions::default();
        options.detached = request.detached;
        options.build = request.build;
        options.pull = PullPolicy::Default;
        options.remove_orphans = request.remove_orphans;
        options.force_recreate = request.force_recreate;
        options.no_deps = request.no_deps;
        options.services = request.services.clone();
        options.on_output_line = Some(&callback);
        options.stop_requested = stop_requested;
        let result = ContainerPhase::measure("compose_up", &policy.project_name, || {
            compose_ref.up(&options, remaining, |_| {})
        });
        let retention_error = record.retain_tail().err();
        match result {
            Ok(()) => Ok(success_output()),
            Err(barge_containers::Error::Failed { status, output, .. }) => {
                let stdout = output
                    .as_ref()
                    .map(|bytes| String::from_utf8_lossy(bytes.stdout()).into_owned())
                    .unwrap_or_default();
                let mut stderr = detached_failure(&record, status.code(), retention_error);
                if stderr.contains("wrote no output") {
                    if let Some(bytes) = output.as_ref() {
                        let raw_err = String::from_utf8_lossy(bytes.stderr());
                        if !raw_err.trim().is_empty() {
                            stderr.push('\n');
                            stderr.push_str(raw_err.trim());
                        }
                    }
                }
                Err(ContainerExecError::Failure {
                    command: label.to_owned(),
                    code: status.code(),
                    stdout,
                    stderr,
                })
            }
            Err(error) => Err(map_barge_error(label, error)),
        }
    };

    match attempt(on_line) {
        Ok(output) => Ok(output),
        Err(error) => {
            if !is_colima {
                if let ContainerExecError::Failure { stdout, stderr, .. } = &error {
                    if !error_is_timeout(&error)
                        && name_store_conflict(&format!("{stdout}\n{stderr}")).is_some()
                    {
                        let _ = timeout_from_deadline(deadline, label)?;
                        if take_stale_owned_container(repo_root, policy, stdout, stderr, deadline)?
                        {
                            return attempt(on_line);
                        }
                    }
                }
            }
            Err(error)
        }
    }
}

/// Dispatch an existing raw Compose argument slice (`compose -f ... -p ... <subcommand> ...`)
/// through Barge [`Compose`] when its subcommand maps directly onto Barge's Compose API.
pub(super) enum ParsedComposeSubcommand {
    Up(ComposeUpRequest),
    Down {
        remove_volumes: bool,
        remove_orphans: bool,
        grace_secs: Option<u32>,
    },
    Kill(KillOptions),
    Ps {
        scope: PsScope,
    },
    Logs(LogsOptions),
}

pub(super) fn parse_compose_subcommand(args: &[OsString]) -> Option<ParsedComposeSubcommand> {
    let mut index = 0;
    if args.first().is_some_and(|arg| arg == "compose") {
        index = 1;
    }
    while index < args.len() {
        let token = args[index].to_string_lossy();
        match token.as_ref() {
            "-f"
            | "--file"
            | "-p"
            | "--project-name"
            | "--project-directory"
            | "--env-file"
            | "--profile" => {
                index += 2;
            }
            "--ansi" | "--ansi=never" | "--ansi=auto" | "--ansi=always" => {
                if token == "--ansi" {
                    index += 2;
                } else {
                    index += 1;
                }
            }
            t if t.starts_with('-') => {
                index += 1;
            }
            _ => break,
        }
    }
    let subcommand = args.get(index)?.to_string_lossy();
    let tail = &args[index + 1..];
    match subcommand.as_ref() {
        "up" => {
            let mut req = ComposeUpRequest::default();
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].to_string_lossy();
                match arg.as_ref() {
                    "-d" | "--detach" => req.detached = true,
                    "--build" => req.build = true,
                    "--remove-orphans" => req.remove_orphans = true,
                    "--force-recreate" => req.force_recreate = true,
                    "--no-deps" => req.no_deps = true,
                    s if !s.starts_with('-') => req.services.push(s.to_owned()),
                    _ => return None,
                }
                i += 1;
            }
            Some(ParsedComposeSubcommand::Up(req))
        }
        "down" => {
            let mut remove_volumes = false;
            let mut remove_orphans = false;
            let mut grace_secs = None;
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].to_string_lossy();
                match arg.as_ref() {
                    "-v" | "--volumes" => remove_volumes = true,
                    "--remove-orphans" => remove_orphans = true,
                    "-t" | "--timeout" => {
                        let raw = tail.get(i + 1)?.to_string_lossy();
                        grace_secs = raw.parse::<u32>().ok();
                        i += 1;
                    }
                    s if s.starts_with("--timeout=") => {
                        grace_secs = s["--timeout=".len()..].parse::<u32>().ok();
                    }
                    _ => return None,
                }
                i += 1;
            }
            Some(ParsedComposeSubcommand::Down {
                remove_volumes,
                remove_orphans,
                grace_secs,
            })
        }
        "kill" => {
            let mut options = KillOptions::default();
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].to_string_lossy();
                match arg.as_ref() {
                    "-s" | "--signal" => {
                        options.signal = Some(tail.get(i + 1)?.to_string_lossy().into_owned());
                        i += 1;
                    }
                    s if !s.starts_with('-') => options.services.push(s.to_owned()),
                    _ => return None,
                }
                i += 1;
            }
            Some(ParsedComposeSubcommand::Kill(options))
        }
        "ps" => {
            let mut scope = PsScope::Running;
            for arg in tail {
                match arg.to_string_lossy().as_ref() {
                    "-a" | "--all" => scope = PsScope::All,
                    _ => return None,
                }
            }
            Some(ParsedComposeSubcommand::Ps { scope })
        }
        "logs" => {
            let mut options = LogsOptions::default();
            let mut i = 0;
            while i < tail.len() {
                let arg = tail[i].to_string_lossy();
                match arg.as_ref() {
                    "-f" | "--follow" => options.follow = true,
                    "-t" | "--timestamps" => options.timestamps = true,
                    "--tail" => {
                        let raw = tail.get(i + 1)?.to_string_lossy();
                        options.tail = raw.parse::<u64>().ok();
                        i += 1;
                    }
                    s if s.starts_with("--tail=") => {
                        options.tail = s["--tail=".len()..].parse::<u64>().ok();
                    }
                    "--no-color" => {}
                    s if !s.starts_with('-') => options.services.push(s.to_owned()),
                    _ => return None,
                }
                i += 1;
            }
            Some(ParsedComposeSubcommand::Logs(options))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_parsed_compose_via_barge(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    parsed: ParsedComposeSubcommand,
    label: &str,
    env: &[(String, OsString)],
    stop_requested: Option<&AtomicBool>,
    on_line: &mut dyn FnMut(&str),
    deadline: Option<Instant>,
    owner: Option<&mut RetainedComposeOwner<'_, '_>>,
) -> Result<Output, ContainerExecError> {
    let timeout = timeout_from_deadline(deadline, label)?;
    match parsed {
        ParsedComposeSubcommand::Up(request) => run_compose_up_with_env_owner(
            repo_root,
            policy,
            &request,
            label,
            env,
            stop_requested,
            on_line,
            deadline,
            owner,
        ),
        ParsedComposeSubcommand::Down {
            remove_volumes,
            remove_orphans,
            grace_secs,
        } => {
            let _volumes = if remove_volumes {
                Some(admit_compose_volume_effect(
                    repo_root, policy, true, deadline,
                )?)
            } else {
                None
            };
            let compose = build_compose(repo_root, policy, label)?;
            let mut down_options = DownOptions::default();
            down_options.remove_volumes = remove_volumes;
            down_options.remove_orphans = remove_orphans;
            down_options.grace_secs = grace_secs;
            let down_timeout = match deadline {
                Some(_) => timeout,
                None => shutdown_timeout_for_policy_with_grace(policy, down_options.grace_secs),
            };
            compose
                .down_with_progress(&down_options, down_timeout, |_| {})
                .map(|()| {
                    crate::policy::ports::clear_ephemeral_port_recovery(repo_root, policy);
                    success_output()
                })
                .map_err(|error| map_compose_down_error(label, policy, down_timeout, error))
        }
        ParsedComposeSubcommand::Kill(options) => {
            let compose = build_compose(repo_root, policy, label)?;
            compose
                .kill(&options, timeout)
                .map(|()| success_output())
                .map_err(|error| map_barge_error(label, error))
        }
        ParsedComposeSubcommand::Ps { scope } => {
            let rows = compose_ps_for_policy(repo_root, policy, scope, timeout)?;
            let rendered = rows
                .into_iter()
                .map(|row| format!("{}\t{}\t{}", row.name, row.service, row.state.as_str()))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(Output {
                status: ExitStatus::from_raw(0),
                stdout: rendered.into_bytes(),
                stderr: Vec::new(),
            })
        }
        ParsedComposeSubcommand::Logs(options) => {
            run_compose_logs_for_policy(repo_root, policy, &options, timeout)
        }
    }
}

#[cfg(test)]
#[path = "compose_ops_tests.rs"]
pub(super) mod tests;
