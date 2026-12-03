use std::ffi::OsString;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use effigy_containers::policy::render::InterpolationFile;
use effigy_containers::{ContainerComposeInvocationPlan, ContainerRuntimeInvocationPlan};
#[cfg(unix)]
use nix::libc;
#[cfg(unix)]
use nix::sys::signal::{kill, Signal};
#[cfg(unix)]
use nix::unistd::{setpgid, Pid};
use signal_hook::consts::signal::{SIGINT, SIGTERM};

use crate::EffigyRuntimeError;

pub enum ComposeRunOutcome {
    Succeeded,
    Failed(ExitStatus),
    Interrupted,
}

pub fn run_compose_plan_capture(
    plan: &ContainerComposeInvocationPlan,
) -> Result<Output, EffigyRuntimeError> {
    run_compose_plan_capture_with_env(plan, &[])
}

pub fn run_compose_plan_capture_with_env(
    plan: &ContainerComposeInvocationPlan,
    env: &[(String, OsString)],
) -> Result<Output, EffigyRuntimeError> {
    effigy_containers::exec::run_compose_invocation_capture_with_env(
        &plan.repo_root,
        &plan.program,
        &plan.args,
        &plan.label,
        env,
    )
    .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))
}

pub fn run_runtime_plan_capture(
    plan: &ContainerRuntimeInvocationPlan,
) -> Result<Output, EffigyRuntimeError> {
    Command::new(&plan.program)
        .current_dir(&plan.repo_root)
        .args(&plan.args)
        .output()
        .map_err(|error| EffigyRuntimeError::TaskCommandLaunch {
            command: format!(
                "{} ({} {})",
                plan.label,
                plan.program.to_string_lossy(),
                format_args(&plan.args)
            ),
            error,
        })
}

/// Keeps any temporary interpolation file and the terminal suspension guard
/// alive for the full lifetime of an inherited-stdio child process.
pub struct InheritedChildGuard {
    _interpolation: Option<InterpolationFile>,
    _terminal: effigy_ui::steps::TerminalGuard,
}

pub fn spawn_runtime_plan_inherit(
    plan: &ContainerRuntimeInvocationPlan,
) -> Result<(std::process::Child, effigy_ui::steps::TerminalGuard), EffigyRuntimeError> {
    spawn_command_inherit_os(
        &plan.repo_root,
        &plan.program.to_string_lossy(),
        &plan.args,
        &plan.label,
        &[],
    )
    .map(|(child, guard)| (child, guard._terminal))
}

/// Spawn Barge-prepared `compose logs` with inherited terminal stdio and
/// session/process-group isolation for graceful signal teardown.
pub fn spawn_compose_logs_inherit(
    repo_root: &Path,
    policy: &effigy_containers::EffectiveContainerPolicy,
    service: &str,
    follow: bool,
    tail: Option<u64>,
) -> Result<(std::process::Child, effigy_ui::steps::TerminalGuard), EffigyRuntimeError> {
    let mut options = effigy_containers::compose::LogsOptions::default();
    options.follow = follow;
    options.tail = tail;
    options.services = vec![service.to_owned()];
    let (program, args) =
        effigy_containers::exec::prepare_compose_logs_command(repo_root, policy, &options)
            .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    let label = if follow {
        "docker compose logs --follow"
    } else {
        "docker compose logs"
    };
    spawn_command_inherit_os(repo_root, &program.to_string_lossy(), &args, label, &[])
        .map(|(child, guard)| (child, guard._terminal))
}

/// The child and, when a VM-hosted backend needed interpolation, the file it
/// reads plus the terminal suspension guard. Keep the guard alive until the
/// child has exited and been reaped.
pub fn spawn_compose_plan_inherit_with_env(
    plan: &ContainerComposeInvocationPlan,
    env: &[(String, OsString)],
) -> Result<(std::process::Child, InheritedChildGuard), EffigyRuntimeError> {
    spawn_command_inherit_os(
        &plan.repo_root,
        &plan.program.to_string_lossy(),
        &plan.args,
        &plan.label,
        env,
    )
}

fn spawn_command_inherit_os(
    repo_root: &Path,
    program: &str,
    args: &[OsString],
    label: &str,
    env: &[(String, OsString)],
) -> Result<(std::process::Child, InheritedChildGuard), EffigyRuntimeError> {
    let launch = |error: std::io::Error| EffigyRuntimeError::TaskCommandLaunch {
        command: format!("{label} ({program} {})", format_args(args)),
        error,
    };
    // A VM-hosted Compose backend cannot inherit the host environment; the
    // shared transform names a file its VM can read. A host backend keeps the
    // process environment unchanged.
    let invocation =
        effigy_containers::policy::render::compose_invocation_args(program.as_ref(), args, env)
            .map_err(&launch)?;
    invocation
        .require_retained_custody_for_interpolation()
        .map_err(launch)?;
    let args = invocation.args;
    let terminal = effigy_ui::steps::suspend_terminal();
    let mut command = Command::new(program);
    command
        .current_dir(repo_root)
        .args(&args)
        .stdin(terminal.inherit_stdio())
        .stdout(terminal.inherit_stdio())
        .stderr(terminal.inherit_stdio());
    for (key, value) in env {
        command.env(key, value);
    }
    #[cfg(unix)]
    // SAFETY: `pre_exec` runs this closure in the forked child before `exec`,
    // where only async-signal-safe work is allowed. `setpgid` is
    // async-signal-safe and places the child in a new process group whose id
    // is the child's own pid; the error path uses the allocation-free
    // `io::Error::from` conversion. `terminate_inherited_child_graceful`
    // signals `kill(-pid, ...)` for that same group.
    unsafe {
        command
            .pre_exec(|| setpgid(Pid::from_raw(0), Pid::from_raw(0)).map_err(std::io::Error::from));
    }
    let child = command
        .spawn()
        .map_err(|error| EffigyRuntimeError::TaskCommandLaunch {
            command: format!("{label} ({program} {})", format_args(&args)),
            error,
        })?;
    Ok((
        child,
        InheritedChildGuard {
            _interpolation: invocation.interpolation,
            _terminal: terminal,
        },
    ))
}

pub fn terminate_inherited_child_graceful(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let process_group_id = child.id() as i32;
        let _ = signal_child_process_group(child, Signal::SIGTERM);
        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline {
            let child_exited = child.try_wait().ok().flatten().is_some();
            if child_exited && !process_group_still_exists(process_group_id) {
                return;
            }
            thread::sleep(Duration::from_millis(40));
        }
        let _ = signal_child_process_group(child, Signal::SIGKILL);
        let _ = child.wait();
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(unix)]
fn signal_child_process_group(
    child: &mut std::process::Child,
    signal: Signal,
) -> Result<(), nix::Error> {
    let pid = child.id() as i32;
    if pid > 0 {
        kill(Pid::from_raw(-pid), signal)
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn process_group_still_exists(process_group_id: i32) -> bool {
    if process_group_id <= 0 {
        return false;
    }
    unsafe {
        let result = libc::kill(-process_group_id, 0);
        if result == 0 {
            true
        } else {
            matches!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::EPERM)
            )
        }
    }
}

pub fn install_stop_requested_flag() -> Result<Arc<AtomicBool>, EffigyRuntimeError> {
    let flag = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        signal_hook::flag::register(SIGTERM, Arc::clone(&flag))
            .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
        signal_hook::flag::register(SIGINT, Arc::clone(&flag))
            .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    }
    spawn_shutdown_ack_watcher(Arc::clone(&flag));
    Ok(flag)
}

static SHUTDOWN_ACK_PRINTED: AtomicBool = AtomicBool::new(false);

fn spawn_shutdown_ack_watcher(flag: Arc<AtomicBool>) {
    thread::spawn(move || loop {
        if flag.load(Ordering::Relaxed) {
            if !SHUTDOWN_ACK_PRINTED.swap(true, Ordering::AcqRel) {
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(
                    stderr,
                    "[info] shutdown requested; stopping container cleanly..."
                );
                let _ = stderr.flush();
            }
            return;
        }
        thread::sleep(Duration::from_millis(80));
    });
}

pub fn run_compose_plan_inherit_with_stop_flag(
    plan: &ContainerComposeInvocationPlan,
    stop_flag: &AtomicBool,
) -> Result<ComposeRunOutcome, EffigyRuntimeError> {
    run_compose_plan_inherit_with_stop_flag_and_env(plan, stop_flag, &[])
}

pub fn run_compose_plan_inherit_with_stop_flag_and_env(
    plan: &ContainerComposeInvocationPlan,
    stop_flag: &AtomicBool,
    env: &[(String, OsString)],
) -> Result<ComposeRunOutcome, EffigyRuntimeError> {
    let (child, _interpolation) = spawn_compose_plan_inherit_with_env(plan, env)?;
    run_compose_inherit_child_with_stop_flag(child, &plan.label, stop_flag)
}

fn run_compose_inherit_child_with_stop_flag(
    mut child: std::process::Child,
    label: &str,
    stop_flag: &AtomicBool,
) -> Result<ComposeRunOutcome, EffigyRuntimeError> {
    loop {
        if stop_flag.load(Ordering::Relaxed) {
            terminate_inherited_child_graceful(&mut child);
            return Ok(ComposeRunOutcome::Interrupted);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(ComposeRunOutcome::Succeeded);
                }
                return Ok(ComposeRunOutcome::Failed(status));
            }
            Ok(None) => thread::sleep(Duration::from_millis(120)),
            Err(error) => {
                return Err(EffigyRuntimeError::task_invocation(format!(
                    "failed to monitor `{label}`: {error}"
                )));
            }
        }
    }
}

fn format_args(args: &[OsString]) -> String {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}
