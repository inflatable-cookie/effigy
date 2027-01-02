use std::ffi::{OsStr, OsString};
use std::io::{Read, Seek, SeekFrom};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::sys::signal::{kill, Signal};
#[cfg(unix)]
use nix::unistd::{setpgid, Pid};

use crate::compose::resolve_host_cli_program;

use super::implementation::ContainerExecError;

pub fn run_command_capture(
    repo_root: &Path,
    program: &str,
    args: &[&str],
    label: &str,
) -> Result<Output, ContainerExecError> {
    let args = args.iter().map(OsString::from).collect::<Vec<_>>();
    run_command_capture_os(repo_root, program, &args, label)
}

pub fn run_command_capture_allow_failure(
    repo_root: &Path,
    program: &str,
    args: &[&str],
) -> Result<Output, ContainerExecError> {
    let resolved_program = resolve_host_cli_program(program);
    let borrowed = args.iter().map(OsString::from).collect::<Vec<_>>();
    let invocation = compose_invocation_args(&resolved_program, &borrowed, &[])?;
    let args = invocation.args;
    let mut command = Command::new(&resolved_program);
    command
        .current_dir(repo_root)
        .args(&args)
        .output()
        .map_err(|error| ContainerExecError::Launch {
            command: format!("{program} {}", format_args(&args)),
            error,
        })
}

pub(super) fn run_command_capture_os(
    repo_root: &Path,
    program: &str,
    args: &[OsString],
    label: &str,
) -> Result<Output, ContainerExecError> {
    run_command_capture_os_with_env(repo_root, program, args, label, &[])
}

pub(super) fn run_command_capture_os_with_env(
    repo_root: &Path,
    program: &str,
    args: &[OsString],
    label: &str,
    env: &[(String, OsString)],
) -> Result<Output, ContainerExecError> {
    let resolved_program = resolve_host_cli_program(program);
    let invocation = compose_invocation_args(&resolved_program, args, env)?;
    let args = invocation.args;
    let mut command = Command::new(&resolved_program);
    command.current_dir(repo_root).args(&args);
    for (key, value) in env {
        command.env(key, value);
    }
    let output = capture_output_after_exit(command, PIPE_EOF_GRACE).map_err(|error| {
        ContainerExecError::Launch {
            command: format!("{program} {}", format_args(&args)),
            error,
        }
    })?;
    if !output.status.success() {
        return Err(ContainerExecError::Failure {
            command: label.to_owned(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(output)
}

/// [`run_command_capture_os_with_env`] bounded by the caller's absolute
/// deadline: the same one deadline supervises the child, so an engine that
/// stops answering cannot hold the caller past it (effigy#510).
pub(super) fn run_command_capture_os_with_env_until(
    repo_root: &Path,
    program: &str,
    args: &[OsString],
    label: &str,
    env: &[(String, OsString)],
    deadline: Instant,
) -> Result<Output, ContainerExecError> {
    // An expired deadline never spawns a child: it reports the same timeout an
    // observed one does instead of buying the invocation fresh time.
    let reported_timeout = remaining_until_deadline(deadline, label)?;
    let (child, _interpolation) =
        spawn_capture_child_with_env(repo_root, program, args, false, env).map_err(|error| {
            ContainerExecError::Launch {
                command: format!("{program} {}", format_args(args)),
                error,
            }
        })?;
    let rendered: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let rendered: Vec<&str> = rendered.iter().map(String::as_str).collect();
    let output =
        supervise_capture_child(child, program, &rendered, label, deadline, reported_timeout)?;
    require_success(label, output)
}

/// Private fixture clock for the caller's capture deadline only. EOF drain,
/// termination and process settlement continue to use the real clock.
#[cfg(any(test, feature = "test-support"))]
pub mod capture_test_clock {
    use std::cell::RefCell;
    use std::marker::PhantomData;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::Instant;

    static SERIAL: Mutex<()> = Mutex::new(());
    thread_local! {
        static NOW: RefCell<Option<Arc<Mutex<Instant>>>> = const { RefCell::new(None) };
    }

    /// One serialized fixture clock, bound only to its controlling thread.
    #[derive(Debug)]
    pub struct Guard {
        clock: Shared,
        _binding: Binding,
        _serial: MutexGuard<'static, ()>,
    }

    /// A fixture clock that a capture worker explicitly opts into.
    #[derive(Clone, Debug)]
    pub struct Shared(Arc<Mutex<Instant>>);

    /// A thread-local binding; it must be dropped on the thread that entered it.
    #[derive(Debug)]
    pub struct Binding {
        _thread: PhantomData<Rc<()>>,
    }

    /// Freeze this fixture's capture clock. A thread cannot nest bindings.
    pub fn control(start: Instant) -> Guard {
        NOW.with(|now| assert!(now.borrow().is_none(), "capture clock already bound"));
        let serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
        let clock = Shared(Arc::new(Mutex::new(start)));
        let binding = clock.enter();
        Guard {
            clock,
            _binding: binding,
            _serial: serial,
        }
    }

    impl Guard {
        /// Link a worker to this clock without affecting other test threads.
        pub fn shared(&self) -> Shared {
            self.clock.clone()
        }

        /// Advance only this fixture's clock, preserving monotonicity.
        pub fn advance(&self, to: Instant) {
            let mut now = self
                .clock
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            assert!(to >= *now);
            *now = to;
        }
    }

    impl Shared {
        /// Bind a capture worker until the returned guard drops.
        /// Panics if that thread already has a controlled capture clock.
        pub fn enter(&self) -> Binding {
            NOW.with(|now| {
                let mut now = now.borrow_mut();
                assert!(now.is_none(), "capture clock already bound");
                *now = Some(self.0.clone());
            });
            Binding {
                _thread: PhantomData,
            }
        }
    }

    impl Drop for Binding {
        fn drop(&mut self) {
            NOW.with(|now| *now.borrow_mut() = None);
        }
    }

    pub(super) fn now() -> Instant {
        NOW.with(|now| {
            now.borrow()
                .as_ref()
                .map(|clock| *clock.lock().unwrap_or_else(|error| error.into_inner()))
        })
        .unwrap_or_else(Instant::now)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::Duration;

        #[test]
        fn only_linked_workers_observe_and_advance_the_fixture_clock() {
            let frozen = Instant::now() + Duration::from_secs(3600);
            let clock = control(frozen);
            assert_eq!(now(), frozen);
            assert!(std::thread::spawn(now).join().unwrap() < frozen);
            let shared = clock.shared();
            let (ready, wait_ready) = std::sync::mpsc::sync_channel(0);
            let (advanced, wait_advanced) = std::sync::mpsc::sync_channel(0);
            std::thread::scope(|scope| {
                let worker = scope.spawn(move || {
                    let _binding = shared.enter();
                    assert_eq!(now(), frozen);
                    ready.send(()).unwrap();
                    wait_advanced.recv().unwrap();
                    assert_eq!(now(), frozen + Duration::from_secs(1));
                });
                wait_ready.recv().unwrap();
                clock.advance(frozen + Duration::from_secs(1));
                advanced.send(()).unwrap();
                worker.join().unwrap();
            });
            drop(clock);
            assert!(
                now() < frozen,
                "dropping the binding restores the real clock"
            );
        }
    }
}

fn capture_deadline_now() -> Instant {
    #[cfg(any(test, feature = "test-support"))]
    {
        capture_test_clock::now()
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        Instant::now()
    }
}

/// One post-exit drain budget for both streams, without retained reader threads.
const PIPE_EOF_GRACE: Duration = Duration::from_secs(2);
const CAPTURE_LIMIT: usize = 1024 * 1024;

/// Bytes retained for one detached backend run, and the smaller tail that
/// enters a failure message.
const DETACHED_OUTPUT_LIMIT: u64 = 64 * 1024;
const DETACHED_OUTPUT_TAIL: usize = 4 * 1024;

pub(super) fn run_detached_command_with_env(
    repo_root: &Path,
    program: &str,
    args: &[OsString],
    label: &str,
    env: &[(String, OsString)],
) -> Result<Output, ContainerExecError> {
    // One spawn path for a detached invocation, watched or not: a caller that
    // shows progress must not cost a second host-process boundary.
    run_detached_command_streaming_with_env(repo_root, program, args, label, env, None, &mut |_| {})
}

/// [`run_detached_command_with_env`], reporting each line as it arrives.
///
/// The child still writes to the retained record file, never to an
/// Effigy-owned pipe (a detached service must not inherit one). While the
/// child runs, this reads the bytes it has appended so the caller can show
/// what is happening; nothing is retried and no line is invented.
pub(super) fn run_detached_command_streaming_with_env(
    repo_root: &Path,
    program: &str,
    args: &[OsString],
    label: &str,
    env: &[(String, OsString)],
    stop_requested: Option<&std::sync::atomic::AtomicBool>,
    on_line: &mut dyn FnMut(&str),
) -> Result<Output, ContainerExecError> {
    run_detached_command_controlled(
        repo_root,
        program,
        args,
        label,
        env,
        DetachedControl {
            stop_requested,
            deadline: None,
        },
        on_line,
    )
}

pub(super) fn run_detached_command_with_env_until(
    repo_root: &Path,
    program: &str,
    args: &[OsString],
    label: &str,
    env: &[(String, OsString)],
    deadline: Instant,
) -> Result<Output, ContainerExecError> {
    run_detached_command_controlled(
        repo_root,
        program,
        args,
        label,
        env,
        DetachedControl {
            stop_requested: None,
            deadline: Some(deadline),
        },
        &mut |_| {},
    )
}

struct DetachedControl<'a> {
    stop_requested: Option<&'a std::sync::atomic::AtomicBool>,
    deadline: Option<Instant>,
}

fn run_detached_command_controlled(
    repo_root: &Path,
    program: &str,
    args: &[OsString],
    label: &str,
    env: &[(String, OsString)],
    control: DetachedControl<'_>,
    on_line: &mut dyn FnMut(&str),
) -> Result<Output, ContainerExecError> {
    let DetachedControl {
        stop_requested,
        deadline,
    } = control;
    let invocation = compose_invocation_args(program.as_ref(), args, env)?;
    let args = invocation.args;
    let record = DetachedOutputRecord::for_invocation(repo_root, &args).map_err(|error| {
        ContainerExecError::Launch {
            command: label.to_owned(),
            error,
        }
    })?;
    let (stdout, stderr) = record.open().map_err(|error| ContainerExecError::Launch {
        command: label.to_owned(),
        error: std::io::Error::new(
            error.kind(),
            format!("{} ({})", error, record.path.display()),
        ),
    })?;
    let mut command = Command::new(resolve_host_cli_program(program));
    command
        .current_dir(repo_root)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    for (key, value) in env {
        command.env(key, value);
    }
    if deadline.is_some_and(|until| Instant::now() >= until) {
        return Err(timeout_error(label));
    }
    #[cfg(unix)]
    if deadline.is_some() || stop_requested.is_some() {
        // SAFETY: only async-signal-safe setpgid runs between fork and exec.
        // The new group's ID is this child's PID; timeout and stop cleanup
        // signal only that owned group, never the caller's or another task's
        // group.
        unsafe {
            command.pre_exec(|| {
                setpgid(Pid::from_raw(0), Pid::from_raw(0)).map_err(std::io::Error::from)
            });
        }
    }
    let mut child = command
        .spawn()
        .map_err(|error| ContainerExecError::Launch {
            command: label.to_owned(),
            error,
        })?;
    let mut offset = 0_u64;
    let mut stop_settlement = None;
    let status = loop {
        if deadline.is_some_and(|until| Instant::now() >= until) {
            let settlement = terminate_child_process_tree(&mut child);
            let _ = child.wait();
            record.report_new_lines(&mut offset, on_line);
            let _ = record.retain_tail();
            return Err(ContainerExecError::Failure {
                command: label.to_owned(),
                code: None,
                stdout: String::new(),
                stderr: with_cleanup_detail(
                    format!(
                        "[effigy] command timed out; output retained at {}",
                        record.path.display()
                    ),
                    settlement.err(),
                ),
            });
        }
        if stop_requested.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            let settlement = terminate_child_process_tree(&mut child);
            let waited = match child.wait() {
                Ok(status) => status,
                Err(error) => {
                    return Err(ContainerExecError::Launch {
                        command: label.to_owned(),
                        error: io_with_cleanup(error, settlement.err()),
                    })
                }
            };
            stop_settlement = settlement.err();
            break waited;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                record.report_new_lines(&mut offset, on_line);
                thread::sleep(Duration::from_millis(60));
            }
            Err(error) => {
                let cleanup = if deadline.is_some() || stop_requested.is_some() {
                    let settlement = terminate_child_process_tree(&mut child);
                    let _ = child.wait();
                    settlement.err()
                } else {
                    None
                };
                return Err(ContainerExecError::Launch {
                    command: label.to_owned(),
                    error: io_with_cleanup(error, cleanup),
                });
            }
        }
    };
    // The last bytes may land after the child exits; report them once more.
    record.report_new_lines(&mut offset, on_line);
    let retained = record.retain_tail();
    if let Some(error) = stop_settlement {
        let stderr = if status.success() {
            format!("[effigy] {error}")
        } else {
            format!(
                "{}\n[effigy] {error}",
                detached_failure(&record, status.code(), retained.err())
            )
        };
        return Err(ContainerExecError::Failure {
            command: label.to_owned(),
            code: status.code(),
            stdout: String::new(),
            stderr,
        });
    }
    if !status.success() {
        return Err(ContainerExecError::Failure {
            command: label.to_owned(),
            code: status.code(),
            stdout: String::new(),
            stderr: detached_failure(&record, status.code(), retained.err()),
        });
    }
    Ok(Output {
        status,
        stdout: Vec::new(),
        stderr: Vec::new(),
    })
}

/// The bounded failure text: the retained file's name and its own tail. No
/// raw backend bytes enter a JSON failure detail; this text belongs to the
/// operator-facing error only.
pub(super) fn detached_failure(
    record: &DetachedOutputRecord,
    code: Option<i32>,
    retention_error: Option<std::io::Error>,
) -> String {
    let mut message = format!(
        "[effigy] detached backend failed ({}); its output was isolated from service writers and retained at {}",
        effigy_ui::human::exit_code(code),
        record.path.display()
    );
    if let Some(error) = retention_error {
        message.push_str(&format!(
            "\n[effigy] retaining the bounded tail failed: {error}"
        ));
    }
    match record.tail(DETACHED_OUTPUT_TAIL) {
        Ok(Some(tail)) if !tail.trim().is_empty() => {
            message.push_str("\n[effigy] backend output tail:\n");
            message.push_str(tail.trim_end());
        }
        Ok(_) => message.push_str("\n[effigy] the backend wrote no output"),
        Err(error) => message.push_str(&format!(
            "\n[effigy] reading the retained output failed: {error}"
        )),
    }
    message
}

/// The retained output of one detached backend run. The file is rewritten by
/// every run of the same project and bounded to its last
/// [`DETACHED_OUTPUT_LIMIT`] bytes, so it stays a record rather than a log.
pub(super) struct DetachedOutputRecord {
    pub(super) path: PathBuf,
    cx: effigy_kernel::ctx::EffectContext,
    gate: effigy_kernel::gate::GateGuard,
    directory: effigy_kernel::fs::DirFd,
    name: effigy_kernel::fs::FileName,
}

impl DetachedOutputRecord {
    pub(super) fn for_invocation(repo_root: &Path, args: &[OsString]) -> std::io::Result<Self> {
        let project = compose_project(args).unwrap_or("compose");
        Self::for_project(repo_root, project)
    }

    pub(super) fn for_project(repo_root: &Path, project: &str) -> std::io::Result<Self> {
        use effigy_kernel::{
            fs::{DirFd, FileName},
            gate::{Gate, Wait},
            id::{ResourceId, Scope},
            root::StateRoot,
        };
        let error = |e| std::io::Error::other(format!("detached output authority: {e}"));
        let op = crate::environment::operation(
            effigy_kernel::ctx::EffectClass::Mutate,
            effigy_kernel::ctx::CancelToken::default(),
            Duration::from_secs(120),
        );
        let cx = op
            .effects()
            .map_err(|e| std::io::Error::other(format!("detached output authority: {e}")))?;
        let location = crate::environment::location(repo_root);
        let root =
            StateRoot::foreground_effects(&cx, &location).map_err(|e| error(e.to_string()))?;
        let path = retained_backend_log_path(repo_root, project);
        let resource = ResourceId::store(
            Scope::Checkout(
                StateRoot::filesystem_checkout(
                    &op.observe().map_err(|e| error(e.to_string()))?,
                    &location,
                )
                .map_err(|e| error(e.to_string()))?,
            ),
            &format!("detached-output {}", sanitize(project)),
        )
        .map_err(|e| error(e.to_string()))?;
        let gate = Gate::acquire(
            &cx,
            &root,
            &[resource],
            Wait::Until(Instant::now() + Duration::from_secs(120)),
        )
        .map_err(|e| error(e.to_string()))?;
        let mut directory = DirFd::open(repo_root).map_err(|e| error(e.to_string()))?;
        for part in [".effigy", "runtime"] {
            directory = directory
                .prepare_child(&cx, &FileName::new(part).map_err(|e| error(e.to_string()))?)
                .map_err(|e| error(e.to_string()))?;
        }
        directory = directory
            .prepare_private_child(
                &cx,
                &FileName::new("logs").map_err(|e| error(e.to_string()))?,
            )
            .map_err(|e| error(e.to_string()))?;
        let name = FileName::new(
            path.file_name()
                .and_then(OsStr::to_str)
                .ok_or_else(|| error("invalid output filename".into()))?,
        )
        .map_err(|e| error(e.to_string()))?;
        Ok(Self {
            path,
            cx,
            gate,
            directory,
            name,
        })
    }

    fn open(&self) -> std::io::Result<(Stdio, Stdio)> {
        let file = self.open_file()?;
        Ok((Stdio::from(file.try_clone()?), Stdio::from(file)))
    }

    /// The record's one writable handle. A direct child's stdio used it; a
    /// retained launch relays the captured output into it instead.
    pub(super) fn open_file(&self) -> std::io::Result<std::fs::File> {
        effigy_kernel::record::open_output(&self.cx, &self.gate, &self.directory, &self.name)
            .map_err(std::io::Error::other)
    }

    /// Keep the last bounded bytes of a run that wrote more than the record
    /// holds. The marker makes the loss visible instead of silent.
    pub(super) fn retain_tail(&self) -> std::io::Result<()> {
        let length = std::fs::metadata(&self.path)?.len();
        if length <= DETACHED_OUTPUT_LIMIT {
            return Ok(());
        }
        let bytes = self.read_tail(DETACHED_OUTPUT_LIMIT as usize)?;
        let marker = format!(
            "[effigy] earlier backend output was dropped; keeping the last {} KiB\n",
            DETACHED_OUTPUT_LIMIT / 1024
        );
        let mut retained = marker.into_bytes();
        retained.extend_from_slice(&bytes);
        // Retention gets a fresh finite cleanup budget after an open backend wait.
        let cleanup = self
            .cx
            .operation()
            .cleanup(Duration::from_secs(30))
            .map_err(|e| std::io::Error::other(format!("detached output authority: {e}")))?;
        let effects = cleanup
            .operation()
            .effects()
            .map_err(|e| std::io::Error::other(format!("detached output authority: {e}")))?;
        effigy_kernel::record::atomic_replace(
            &effects,
            &self.gate,
            &self.directory,
            &self.name,
            &retained,
            Default::default(),
        )
        .map(|_| ())
        .map_err(std::io::Error::other)
    }

    /// The record's last `limit` bytes, or `None` when the run wrote nothing.
    fn tail(&self, limit: usize) -> std::io::Result<Option<String>> {
        let length = std::fs::metadata(&self.path)?.len();
        if length == 0 {
            return Ok(None);
        }
        let bytes = self.read_tail(limit)?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// Report the complete lines this run has appended since `offset`.
    ///
    /// Only newline-terminated lines are reported: a half-written line is
    /// read again on the next poll rather than shown truncated.
    pub(super) fn report_new_lines(&self, offset: &mut u64, on_line: &mut dyn FnMut(&str)) {
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return;
        };
        let Ok(length) = file.metadata().map(|metadata| metadata.len()) else {
            return;
        };
        if length <= *offset {
            return;
        }
        if file.seek(SeekFrom::Start(*offset)).is_err() {
            return;
        }
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return;
        }
        let Some(last_newline) = bytes.iter().rposition(|byte| *byte == b'\n') else {
            return;
        };
        let complete = String::from_utf8_lossy(&bytes[..=last_newline]).into_owned();
        *offset += (last_newline + 1) as u64;
        for line in complete.lines() {
            on_line(line);
        }
    }

    fn read_tail(&self, limit: usize) -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(&self.path)?;
        let length = file.metadata()?.len();
        let start = length.saturating_sub(limit as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

/// The Compose project this invocation selects, so its record has one name.
fn compose_project(args: &[OsString]) -> Option<&str> {
    let mut arguments = args.iter();
    while let Some(argument) = arguments.next() {
        if argument == "-p" || argument == "--project-name" {
            return arguments.next().and_then(|project| project.to_str());
        }
    }
    None
}

fn sanitize(name: &str) -> String {
    name.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

/// The retained output file of the last detached backend run for one Compose
/// project. Every activation attempt rewrites it with that run's stdout and
/// stderr, bounded to its last bytes (effigy#277).
pub fn retained_backend_log_path(repo_root: &Path, project_name: &str) -> PathBuf {
    repo_root
        .join(".effigy/runtime/logs")
        .join(format!("{}.compose.log", sanitize(project_name)))
}

/// What to tell an operator when Compose has created no container for a
/// project. The retained backend record from the last activation attempt is
/// the only place that attempt's output survives, so name it when it exists
/// rather than sending the reader back to a backend that shows nothing.
pub fn no_containers_diagnostic(repo_root: &Path, project_name: &str) -> Vec<String> {
    let mut lines = vec![format!(
        "no container exists for compose project `{project_name}`; `effigy container up` creates them"
    )];
    let retained = retained_backend_log_path(repo_root, project_name);
    if retained.is_file() {
        lines.push(format!(
            "the last up attempt's retained backend log is at {}",
            retained.display()
        ));
    } else {
        lines.push("no retained backend log exists for a previous up attempt".to_owned());
    }
    lines
}

/// The one shared Compose invocation transform. A VM-hosted backend cannot
/// inherit the host environment, so its interpolation values travel in a file;
/// a host backend keeps the process environment.
fn compose_invocation_args(
    program: &OsStr,
    args: &[impl AsRef<OsStr>],
    env: &[(String, OsString)],
) -> Result<crate::policy::render::ComposeInvocation, ContainerExecError> {
    let owned = args
        .iter()
        .map(|argument| argument.as_ref().to_os_string())
        .collect::<Vec<_>>();
    crate::policy::render::compose_invocation_args(program, &owned, env)
        .and_then(|invocation| {
            invocation.require_retained_custody_for_interpolation()?;
            Ok(invocation)
        })
        .map_err(|error| ContainerExecError::Launch {
            command: format!("{} {}", program.to_string_lossy(), format_args(&owned)),
            error,
        })
}

fn capture_output_after_exit(mut command: Command, eof_grace: Duration) -> std::io::Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.process_group(0);
    capture_child(command.spawn()?, None, eof_grace)
}

#[cfg(unix)]
fn make_nonblocking(pipe: &impl std::os::fd::AsFd) -> std::io::Result<()> {
    use nix::fcntl::{fcntl, FcntlArg, OFlag};
    let flags = fcntl(pipe, FcntlArg::F_GETFL).map_err(std::io::Error::from)?;
    fcntl(
        pipe,
        FcntlArg::F_SETFL(OFlag::from_bits_truncate(flags) | OFlag::O_NONBLOCK),
    )
    .map_err(std::io::Error::from)?;
    Ok(())
}

fn drain_pipe(
    pipe: &mut impl Read,
    bytes: &mut Vec<u8>,
    eof: &mut bool,
    overflow: &mut bool,
    retention_limit: usize,
) -> std::io::Result<()> {
    // Limit work per pass as well as retained bytes, so a continuously writing
    // stream cannot starve cancellation or the other stream.
    for _ in 0..32 {
        let mut chunk = [0_u8; 8192];
        match pipe.read(&mut chunk) {
            Ok(0) => {
                *eof = true;
                break;
            }
            Ok(read) => {
                let retained = read.min(retention_limit.saturating_sub(bytes.len()));
                bytes.extend_from_slice(&chunk[..retained]);
                *overflow |= retained < read;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn capture_child(
    mut child: std::process::Child,
    deadline: Option<Instant>,
    eof_grace: Duration,
) -> std::io::Result<Output> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| std::io::Error::other("capture stdout missing"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| std::io::Error::other("capture stderr missing"))?;
    if let Err(error) = make_nonblocking(&stdout).and_then(|()| make_nonblocking(&stderr)) {
        let settlement = terminate_child_process_tree(&mut child);
        let _ = child.wait();
        return Err(io_with_cleanup(error, settlement.err()));
    }
    let retention_limit = if deadline.is_some() {
        CAPTURE_LIMIT
    } else {
        usize::MAX
    };
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (mut out_eof, mut err_eof, mut overflow) = (false, false, false);
    let mut exited = None;
    let mut drain_deadline = None;
    let mut timed_out = false;
    let mut termination = None;
    loop {
        if let Err(error) = drain_pipe(
            &mut stdout,
            &mut out,
            &mut out_eof,
            &mut overflow,
            retention_limit,
        )
        .and_then(|()| {
            drain_pipe(
                &mut stderr,
                &mut err,
                &mut err_eof,
                &mut overflow,
                retention_limit,
            )
        }) {
            if exited.is_none() {
                let settlement = terminate_child_process_tree(&mut child);
                if let Some(error) = settlement.err() {
                    termination = Some(match termination.take() {
                        Some(earlier) => io_with_cleanup(earlier, Some(error)),
                        None => error,
                    });
                }
            }
            let _ = child.wait();
            return Err(io_with_cleanup(error, termination.take()));
        }
        if exited.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exited = Some(status);
                    drain_deadline = Some(Instant::now() + eof_grace);
                }
                Ok(None) if deadline.is_some_and(|deadline| capture_deadline_now() >= deadline) => {
                    let settlement = terminate_child_process_tree(&mut child);
                    termination = settlement.err();
                    exited = Some(match child.wait() {
                        Ok(status) => status,
                        Err(error) => return Err(io_with_cleanup(error, termination.take())),
                    });
                    drain_deadline = Some(Instant::now() + eof_grace);
                    timed_out = true;
                }
                Ok(None) => {}
                Err(error) => {
                    let settlement = terminate_child_process_tree(&mut child);
                    let _ = child.wait();
                    return Err(io_with_cleanup(error, settlement.err()));
                }
            }
        }
        if let Some(status) = exited {
            if out_eof && err_eof {
                if timed_out {
                    return Err(io_with_cleanup(
                        std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "owned capture child terminated and reaped; stdout/stderr EOF verified",
                        ),
                        termination.take(),
                    ));
                }
                if overflow {
                    return Err(std::io::Error::other(
                        "capture exceeded the per-stream retention limit; output is unavailable",
                    ));
                }
                return Ok(Output {
                    status,
                    stdout: out,
                    stderr: err,
                });
            }
            if drain_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(io_with_cleanup(
                    std::io::Error::new(std::io::ErrorKind::TimedOut, "capture unavailable: child exited but inherited pipe EOF was not verified; writer provenance and settlement unknown"),
                    termination.take(),
                ));
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(not(unix))]
fn capture_child(
    mut child: std::process::Child,
    _deadline: Option<Instant>,
    _eof_grace: Duration,
) -> std::io::Result<Output> {
    let _ = child.kill();
    let _ = child.wait();
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "bounded container capture requires a nonblocking pipe adapter on this platform",
    ))
}

pub(super) fn format_args(args: &[OsString]) -> String {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Format a timeout budget without truncating positive sub-second values to `0s`.
pub(super) fn format_timeout_duration(duration: Duration) -> String {
    if duration.is_zero() {
        return "0s".to_owned();
    }
    if duration < Duration::from_secs(1) {
        let millis = duration.as_millis();
        return if millis == 0 {
            "<1ms".to_owned()
        } else {
            format!("{millis}ms")
        };
    }
    format!("{}s", duration.as_secs())
}

pub(super) fn run_command_capture_with_timeout(
    repo_root: &Path,
    program: &str,
    args: &[&str],
    label: &str,
    timeout: Duration,
) -> Result<Output, ContainerExecError> {
    run_command_capture_with_timeout_and_env(repo_root, program, args, label, timeout, &[])
}

/// [`run_command_capture_with_timeout`] carrying values the child cannot
/// inherit from a VM-hosted Compose backend. A teardown supplies its
/// interpolation values this way (effigy#286).
pub(super) fn run_command_capture_with_timeout_and_env(
    repo_root: &Path,
    program: &str,
    args: &[&str],
    label: &str,
    timeout: Duration,
    env: &[(String, OsString)],
) -> Result<Output, ContainerExecError> {
    // The timeout origin is fixed before the spawn, so a slow fork/exec cannot
    // extend the budget the caller asked for.
    let deadline = Instant::now() + timeout;
    let output = spawn_and_supervise_capture_with_env(
        repo_root, program, args, label, deadline, timeout, env,
    )?;
    require_success(label, output)
}

/// Absolute-deadline capture. The caller's monotonic deadline is supervised
/// unchanged: the origin is never recomputed after spawn, so a slow spawn
/// cannot rebase it. When spawn returns past the deadline the owned child is
/// terminated and reaped immediately rather than being granted fresh time.
pub(super) fn run_command_capture_with_absolute_deadline(
    repo_root: &Path,
    program: &str,
    args: &[&str],
    label: &str,
    deadline: Instant,
    reported_timeout: Duration,
) -> Result<Output, ContainerExecError> {
    let output =
        spawn_and_supervise_capture(repo_root, program, args, label, deadline, reported_timeout)?;
    require_success(label, output)
}

/// Build the canonical timeout failure without spawning a child. A shared
/// monotonic deadline that has already elapsed must never spawn the
/// subprocess; callers see the same "timed out" verdict they get after a
/// real timeout, and never a false success.
pub(super) fn deadline_already_elapsed(label: &str) -> ContainerExecError {
    timeout_error(label)
}

/// Resolve the remaining slice of a shared monotonic deadline, failing closed
/// when it has nothing left. Each probe converts the deadline exactly once,
/// immediately before it spawns, so sibling probes share one budget instead of
/// receiving a fresh per-subprocess timeout.
pub(super) fn remaining_until_deadline(
    deadline: Instant,
    label: &str,
) -> Result<Duration, ContainerExecError> {
    let remaining = deadline.saturating_duration_since(capture_deadline_now());
    if remaining.is_zero() {
        return Err(deadline_already_elapsed(label));
    }
    Ok(remaining)
}

/// Deadline-aware variant of [`run_command_capture_allow_failure`]. With no
/// deadline it keeps the unbounded production behavior; with one the same
/// absolute deadline supervises the spawn, so it is never rebased after spawn.
pub(super) fn run_command_capture_allow_failure_with_deadline(
    repo_root: &Path,
    program: &str,
    args: &[&str],
    label: &str,
    deadline: Option<Instant>,
) -> Result<Output, ContainerExecError> {
    let Some(deadline) = deadline else {
        return run_command_capture_allow_failure(repo_root, program, args);
    };
    let reported_timeout = remaining_until_deadline(deadline, label)?;
    run_command_capture_allow_failure_with_absolute_deadline(
        repo_root,
        program,
        args,
        label,
        deadline,
        reported_timeout,
    )
}

/// Capture a command that may fail, bounded by the caller's absolute
/// deadline: the deadline is the single supervision origin.
pub(super) fn run_command_capture_allow_failure_with_absolute_deadline(
    repo_root: &Path,
    program: &str,
    args: &[&str],
    label: &str,
    deadline: Instant,
    reported_timeout: Duration,
) -> Result<Output, ContainerExecError> {
    spawn_and_supervise_capture(repo_root, program, args, label, deadline, reported_timeout)
}

/// Spawn once and supervise the child against an already-resolved absolute
/// `deadline`. The deadline is never re-derived from the post-spawn clock, so
/// every caller on this path shares the same origin.
fn spawn_and_supervise_capture(
    repo_root: &Path,
    program: &str,
    args: &[&str],
    label: &str,
    deadline: Instant,
    reported_timeout: Duration,
) -> Result<Output, ContainerExecError> {
    spawn_and_supervise_capture_with_env(
        repo_root,
        program,
        args,
        label,
        deadline,
        reported_timeout,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_and_supervise_capture_with_env(
    repo_root: &Path,
    program: &str,
    args: &[&str],
    label: &str,
    deadline: Instant,
    reported_timeout: Duration,
    env: &[(String, OsString)],
) -> Result<Output, ContainerExecError> {
    let (child, _interpolation) =
        spawn_capture_child_with_env(repo_root, program, args, false, env).map_err(|error| {
            ContainerExecError::Launch {
                command: format!("{program} {}", args.join(" ")),
                error,
            }
        })?;
    supervise_capture_child(child, program, args, label, deadline, reported_timeout)
}

fn supervise_capture_child(
    child: std::process::Child,
    program: &str,
    args: &[&str],
    label: &str,
    deadline: Instant,
    reported_timeout: Duration,
) -> Result<Output, ContainerExecError> {
    match capture_child(child, Some(deadline), PIPE_EOF_GRACE) {
        Ok(output) => Ok(output),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            Err(ContainerExecError::Failure {
                command: label.to_owned(),
                code: None,
                stdout: String::new(),
                stderr: format!(
                    "[effigy] command timed out after {}: {error}",
                    format_timeout_duration(reported_timeout)
                ),
            })
        }
        Err(error) => Err(ContainerExecError::Launch {
            command: format!("{program} {}", args.join(" ")),
            error,
        }),
    }
}

/// One bounded helper invocation whose private input arrives on stdin, never
/// in argv. The caller's absolute deadline supervises the spawn unchanged;
/// expiry terminates the helper's process group. A non-zero exit is returned,
/// not an error: the helper's own output is the observation.
pub fn run_input_capture_until(
    workdir: &Path,
    program: &str,
    args: &[std::ffi::OsString],
    input: &[u8],
    deadline: Instant,
) -> Result<Output, ContainerExecError> {
    let launch = |error| ContainerExecError::Launch {
        command: format!("{program} {}", format_args(args)),
        error,
    };
    if capture_deadline_now() >= deadline {
        return Err(deadline_already_elapsed(program));
    }
    let mut child = spawn_capture_child(workdir, program, args, true).map_err(launch)?;
    let stdin = child.stdin.take();
    let input = input.to_vec();
    // A helper that never reads must not block the supervisor: the writer
    // ends with the pipe when the helper exits or is terminated.
    let writer = thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            use std::io::Write;
            let _ = stdin.write_all(&input);
        }
    });
    let output = capture_child(child, Some(deadline), PIPE_EOF_GRACE);
    let _ = writer.join();
    match output {
        Ok(output) => Ok(output),
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => Err(timeout_error(program)),
        Err(error) => Err(launch(error)),
    }
}

fn require_success(label: &str, output: Output) -> Result<Output, ContainerExecError> {
    if !output.status.success() {
        return Err(ContainerExecError::Failure {
            command: label.to_owned(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(output)
}

fn timeout_error(label: &str) -> ContainerExecError {
    ContainerExecError::Failure {
        command: label.to_owned(),
        code: None,
        stdout: String::new(),
        stderr: "[effigy] command timed out".to_owned(),
    }
}

#[cfg(test)]
fn run_command_stream_with_timeout(
    repo_root: &Path,
    program: &str,
    args: &[&str],
    label: &str,
    timeout: Duration,
) -> Result<(), ContainerExecError> {
    let (mut child, _terminal) = spawn_stream_child(repo_root, program, args).map_err(|error| {
        ContainerExecError::Launch {
            command: format!("{program} {}", args.join(" ")),
            error,
        }
    })?;

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(ContainerExecError::Failure {
                    command: label.to_owned(),
                    code: status.code(),
                    stdout: String::new(),
                    stderr: format!(
                        "[effigy] `{label}` failed after streaming output directly to the terminal"
                    ),
                });
            }
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(100)),
            Ok(None) => {
                let settlement = terminate_child_process_tree(&mut child);
                let status = match child.wait() {
                    Ok(status) => status,
                    Err(error) => {
                        return Err(ContainerExecError::Launch {
                            command: format!("{program} {}", args.join(" ")),
                            error: io_with_cleanup(error, settlement.err()),
                        })
                    }
                };
                return Err(ContainerExecError::Failure {
                    command: label.to_owned(),
                    code: status.code(),
                    stdout: String::new(),
                    stderr: with_cleanup_detail(
                        format!(
                            "[effigy] `{label}` timed out after {} while streaming output directly to the terminal",
                            format_timeout_duration(timeout)
                        ),
                        settlement.err(),
                    ),
                });
            }
            Err(error) => {
                let settlement = terminate_child_process_tree(&mut child);
                let _ = child.wait();
                return Err(ContainerExecError::Launch {
                    command: format!("{program} {}", args.join(" ")),
                    error: io_with_cleanup(error, settlement.err()),
                });
            }
        }
    }
}

/// Test-only seam for a controlled spawn delay. Kept thread-local so it never
/// leaks into another test thread, and always absent in production builds.
#[cfg(test)]
mod test_spawn_delay {
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        static DELAY: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    pub(super) fn get() -> Option<Duration> {
        DELAY.with(Cell::get)
    }

    fn set(delay: Option<Duration>) {
        DELAY.with(|cell| cell.set(delay));
    }

    /// RAII guard that clears the seam on drop, even after a panic.
    pub(super) struct SpawnDelayGuard;

    impl SpawnDelayGuard {
        pub(super) fn set(delay: Duration) -> Self {
            set(Some(delay));
            Self
        }
    }

    impl Drop for SpawnDelayGuard {
        fn drop(&mut self) {
            set(None);
        }
    }
}

fn spawn_capture_child(
    repo_root: &Path,
    program: &str,
    args: &[impl AsRef<std::ffi::OsStr>],
    input: bool,
) -> Result<std::process::Child, std::io::Error> {
    spawn_capture_child_with_env(repo_root, program, args, input, &[]).map(|(child, _)| child)
}

fn spawn_capture_child_with_env(
    repo_root: &Path,
    program: &str,
    args: &[impl AsRef<std::ffi::OsStr>],
    input: bool,
    env: &[(String, OsString)],
) -> Result<
    (
        std::process::Child,
        Option<crate::policy::render::InterpolationFile>,
    ),
    std::io::Error,
> {
    // Private timing seam: simulates a slow fork/exec at the spawn boundary so
    // a test can prove the supervision deadline is not rebased after spawn.
    // Always zero in production and unset in every other test thread.
    #[cfg(test)]
    if let Some(delay) = test_spawn_delay::get() {
        thread::sleep(delay);
    }
    let resolved_program = resolve_host_cli_program(program);
    let invocation = compose_invocation_args(&resolved_program, args, env)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let args = invocation.args;
    let mut command = Command::new(&resolved_program);
    for (key, value) in env {
        command.env(key, value);
    }
    command
        .current_dir(repo_root)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(if input { Stdio::piped() } else { Stdio::null() });
    if program == "colima" && args.first().is_some_and(|arg| arg == "start") {
        crate::colima::configure_colima_start(&mut command);
    }
    #[cfg(unix)]
    // SAFETY: `pre_exec` runs this closure in the forked child before `exec`,
    // where only async-signal-safe work is allowed. `setpgid` is
    // async-signal-safe and places the child in a new process group whose id
    // is the child's own pid; the error path uses the allocation-free
    // `io::Error::from` conversion. `terminate_child_process_tree` signals
    // `kill(-pid, ...)` for that same group, so timeout cleanup owns the child
    // and every descendant still in its group.
    unsafe {
        command
            .pre_exec(|| setpgid(Pid::from_raw(0), Pid::from_raw(0)).map_err(std::io::Error::from));
    }
    let child = command.spawn()?;
    Ok((child, invocation.interpolation))
}

#[cfg(test)]
fn spawn_stream_child(
    repo_root: &Path,
    program: &str,
    args: &[&str],
) -> Result<(std::process::Child, effigy_ui::steps::TerminalGuard), std::io::Error> {
    let resolved_program = resolve_host_cli_program(program);
    let borrowed = args.iter().map(OsString::from).collect::<Vec<_>>();
    let invocation = compose_invocation_args(&resolved_program, &borrowed, &[])
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let args = invocation.args;
    let terminal = effigy_ui::steps::suspend_terminal();
    let mut command = Command::new(&resolved_program);
    command
        .current_dir(repo_root)
        .args(&args)
        .stdout(terminal.inherit_stdio())
        .stderr(terminal.inherit_stdio())
        .stdin(Stdio::null());
    #[cfg(unix)]
    // SAFETY: same contract as `spawn_capture_child`: `pre_exec` runs before
    // `exec` where only async-signal-safe calls are permitted, `setpgid` is
    // async-signal-safe, the error conversion allocates nothing, and the new
    // child-owned process group is what `terminate_child_process_tree` targets
    // with `kill(-pid, ...)`.
    unsafe {
        command
            .pre_exec(|| setpgid(Pid::from_raw(0), Pid::from_raw(0)).map_err(std::io::Error::from));
    }
    let child = command.spawn()?;
    Ok((child, terminal))
}

/// Keep a caller's existing failure text unchanged when the group settled,
/// and append the unconfirmed-settlement detail when it did not.
fn with_cleanup_detail(detail: String, cleanup: Option<std::io::Error>) -> String {
    match cleanup {
        Some(error) => format!("{detail}\n[effigy] {error}"),
        None => detail,
    }
}

/// Same for an I/O error: preserve its kind (timeout callers depend on it) and
/// append the cleanup failure only when settlement could not be confirmed.
fn io_with_cleanup(error: std::io::Error, cleanup: Option<std::io::Error>) -> std::io::Error {
    match cleanup {
        Some(cleanup) => std::io::Error::new(error.kind(), format!("{error}; {cleanup}")),
        None => error,
    }
}

/// How long an owned group gets to stop after SIGTERM before force-stop, and
/// how long the kernel gets to confirm the force-stop left no running member.
#[cfg(unix)]
const TERMINATE_GRACE: Duration = Duration::from_millis(800);
#[cfg(unix)]
const TERMINATE_CONFIRM: Duration = Duration::from_millis(800);
#[cfg(unix)]
const TERMINATE_POLL: Duration = Duration::from_millis(20);

/// Stop every running process in the child's owned group without reaping the
/// child. The unreaped child pins the group id against reuse, so escalation
/// can never signal another process's group. The leader exiting is not enough:
/// a background member can defer or ignore TERM and outlive it. Ask the group
/// to stop, keep the existing 800ms grace, then force-stop what remains and
/// return only when the kernel confirms no member is running (or report that
/// the group could not be confirmed).
#[cfg(unix)]
fn terminate_child_process_tree(child: &mut std::process::Child) -> std::io::Result<()> {
    let pid = i32::try_from(child.id())
        .ok()
        .filter(|pid| *pid > 0)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "owned child has no process id",
            )
        })?;
    let pgid = pid as u32;
    let group = Pid::from_raw(-pid);
    let _ = kill(group, Signal::SIGTERM);
    let mut grace = Some(Instant::now() + TERMINATE_GRACE);
    let mut confirmation = None;
    let mut last;
    loop {
        match effigy_kernel::supervise::park::inventory_groups(&[pgid]) {
            Ok(inventory) if inventory.proved_empty() => return Ok(()),
            Ok(inventory) => {
                let live = inventory
                    .live_pids
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                last = if inventory.unproven {
                    if live.is_empty() {
                        "unproven members remain".to_owned()
                    } else {
                        format!("unproven members alongside live pids {live}")
                    }
                } else {
                    format!("live members remain: {live}")
                };
            }
            Err(error) => last = format!("group inventory failed: {error}"),
        }
        let now = Instant::now();
        if let Some(until) = grace {
            if now >= until {
                let _ = kill(group, Signal::SIGKILL);
                grace = None;
                confirmation = Some(now + TERMINATE_CONFIRM);
                continue;
            }
            thread::sleep(TERMINATE_POLL.min(until.saturating_duration_since(now)));
        } else if let Some(until) = confirmation {
            if now >= until {
                return Err(std::io::Error::other(format!(
                    "could not confirm process group {pgid} stopped: {last}"
                )));
            }
            thread::sleep(TERMINATE_POLL.min(until.saturating_duration_since(now)));
        }
    }
}

#[cfg(not(unix))]
fn terminate_child_process_tree(child: &mut std::process::Child) -> std::io::Result<()> {
    child.kill()
}

pub(crate) fn error_is_timeout(error: &ContainerExecError) -> bool {
    match error {
        ContainerExecError::Failure { stderr, .. } => stderr.contains("command timed out"),
        // An observation that refused its evidence never timed out a child.
        ContainerExecError::Launch { .. }
        | ContainerExecError::Refusal { .. }
        | ContainerExecError::Terminated { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_with_no_containers_names_the_retained_up_attempt() {
        let checkout = tempfile::tempdir().expect("private checkout");
        let diagnostic = no_containers_diagnostic(checkout.path(), "demo-project");
        assert!(diagnostic[0].contains("no container exists for compose project `demo-project`"));
        assert!(diagnostic[1].contains("no retained backend log exists"));

        let retained = retained_backend_log_path(checkout.path(), "demo-project");
        assert_eq!(
            retained,
            checkout
                .path()
                .join(".effigy/runtime/logs/demo-project.compose.log")
        );
        std::fs::create_dir_all(retained.parent().expect("log parent")).expect("log dir");
        std::fs::write(&retained, "compose said no").expect("retained log");
        let diagnostic = no_containers_diagnostic(checkout.path(), "demo-project");
        assert!(
            diagnostic[1].contains(&retained.display().to_string()),
            "{:?}",
            diagnostic
        );
    }

    #[test]
    fn a_failed_command_names_its_exit_status_in_words() {
        let failure = ContainerExecError::Failure {
            command: "docker compose up".to_owned(),
            code: Some(1),
            stdout: String::new(),
            stderr: "boom".to_owned(),
        };
        assert_eq!(
            failure.to_string(),
            "docker compose up failed (exit code 1)\nstderr:\nboom"
        );
        // A child that ended on a signal has no exit code, and it says so
        // instead of printing a `None` (effigy#402).
        let signalled = ContainerExecError::Failure {
            command: "docker compose up".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: "boom".to_owned(),
        };
        assert_eq!(
            signalled.to_string(),
            "docker compose up failed (no exit code: the command ended on a signal)\nstderr:\nboom"
        );
        // Empty stdout and stderr omit both headers.
        let silent = ContainerExecError::Failure {
            command: "docker compose up".to_owned(),
            code: Some(2),
            stdout: String::new(),
            stderr: "   \n".to_owned(),
        };
        assert_eq!(silent.to_string(), "docker compose up failed (exit code 2)");
    }

    /// A refused deadline reports the same exact failure: the caller's
    /// label, no exit code, no output, and the bare timeout text (no child
    /// ran long enough to name a reaped process).
    fn assert_exact_deadline_refusal(error: &ContainerExecError, command: &str) {
        assert_eq!(
            error.to_string(),
            format!(
                "{command} failed (no exit code: the command ended on a signal)\nstderr:\n[effigy] command timed out"
            )
        );
    }

    /// Both capture paths report a deadline kill with the same exact
    /// failure: the caller's label, no exit code, no output, and the full
    /// timeout text naming the reaped child.
    fn assert_exact_timeout_failure(error: &ContainerExecError, command: &str, timeout: &str) {
        assert_eq!(
            error.to_string(),
            format!(
                "{command} failed (no exit code: the command ended on a signal)\nstderr:\n[effigy] command timed out after {timeout}: owned capture child terminated and reaped; stdout/stderr EOF verified"
            )
        );
    }

    #[test]
    fn command_timeout_message_mentions_elapsed_seconds() {
        let error = run_command_capture_with_timeout(
            Path::new("."),
            "/bin/sh",
            &["-c", "/bin/sleep 2"],
            "sleep test",
            Duration::from_millis(200),
        )
        .expect_err("sleep should time out");

        assert_exact_timeout_failure(&error, "sleep test", "200ms");
    }

    /// A nonzero exit kept as output, on both the captured and the streamed
    /// paths: the exact status, the exact bytes, and — for streaming — the
    /// footer that says where the output went.
    #[test]
    fn nonzero_exits_are_kept_as_output_with_their_streams() {
        // Captured allow-failure: exit 7 stays output with its stderr.
        let timeout = Duration::from_secs(2);
        let output = run_command_capture_allow_failure_with_absolute_deadline(
            Path::new("."),
            "/bin/sh",
            &["-c", "printf 'warn\\n' >&2; exit 7"],
            "start test",
            Instant::now() + timeout,
            timeout,
        )
        .expect("nonzero start should be captured");
        assert_eq!(output.status.code(), Some(7));
        assert!(output.stdout.is_empty());
        assert_eq!(String::from_utf8_lossy(&output.stderr), "warn\n");

        // Streamed: exit 7 keeps the streaming footer naming the label.
        let error = run_command_stream_with_timeout(
            Path::new("."),
            "/bin/sh",
            &[
                "-c",
                "echo streamed-output; echo streamed-error >&2; exit 7",
            ],
            "stream test",
            Duration::from_secs(1),
        )
        .expect_err("command should fail");
        assert_eq!(
            error.to_string(),
            "stream test failed (exit code 7)\nstderr:\n[effigy] `stream test` failed after streaming output directly to the terminal"
        );
    }

    #[test]
    fn allow_failure_timeout_reports_elapsed_seconds() {
        let timeout = Duration::from_millis(200);
        let error = run_command_capture_allow_failure_with_absolute_deadline(
            Path::new("."),
            "/bin/sh",
            &["-c", "/bin/sleep 2"],
            "start hang",
            Instant::now() + timeout,
            timeout,
        )
        .expect_err("sleep should time out");

        assert_exact_timeout_failure(&error, "start hang", "200ms");
    }

    #[test]
    fn timeout_detection_matches_timeout_footer() {
        let error = ContainerExecError::Failure {
            command: "colima stop".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: "[effigy] command timed out after 45s".to_owned(),
        };
        assert!(error_is_timeout(&error));
    }

    #[test]
    fn timeout_detection_ignores_non_timeout_failures() {
        let error = ContainerExecError::Failure {
            command: "colima stop".to_owned(),
            code: Some(1),
            stdout: String::new(),
            stderr: "plain failure".to_owned(),
        };
        assert!(!error_is_timeout(&error));
    }

    #[cfg(unix)]
    #[test]
    fn timeout_terminates_background_descendants() {
        use effigy_kernel::ident::ProcessState;
        use effigy_kernel::observe::Observed;
        use nix::sys::signal::kill;
        use nix::unistd::Pid;
        use std::fs;

        let fixture = tempfile::tempdir().expect("fresh descendant fixture");
        let root = fixture.path();
        let pid_file = root.join("descendant.pid");
        // The descendant installs its TERM handler before publishing its pid,
        // so the deadline can only expire once a signal after readiness will
        // make it exit promptly. A shell sitting in a foreground sleep defers
        // its trap until that sleep ends, racing the timeout signal.
        let descendant_script = root.join("descendant.py");
        fs::write(
            &descendant_script,
            r#"import os, signal, sys, time
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
with open(sys.argv[1], "w") as pid_file:
    pid_file.write(str(os.getpid()))
time.sleep(5)
"#,
        )
        .expect("write descendant script");
        let script = format!(
            "/bin/sh -c 'python3 \"{}\" \"{}\" & wait'",
            descendant_script.display(),
            pid_file.display()
        );

        let timeout = Duration::from_millis(200);
        let clock = capture_test_clock::control(Instant::now());
        let shared = clock.shared();
        let error = std::thread::scope(|scope| {
            let capture = scope.spawn(|| {
                let _binding = shared.enter();
                run_command_capture_with_timeout(
                    root,
                    "/bin/sh",
                    &["-c", script.as_str()],
                    "descendant test",
                    timeout,
                )
            });
            struct Expire<'a>(&'a capture_test_clock::Guard, Duration);
            impl Drop for Expire<'_> {
                fn drop(&mut self) {
                    self.0.advance(Instant::now() + self.1);
                }
            }
            let expire = Expire(&clock, timeout);
            let ready_bound = Instant::now() + Duration::from_secs(20);
            loop {
                if let Some(pid) = fs::read_to_string(&pid_file)
                    .ok()
                    .and_then(|text| text.trim().parse::<i32>().ok())
                {
                    assert!(
                        kill(Pid::from_raw(pid), None).is_ok(),
                        "descendant is live before expiry"
                    );
                    break;
                }
                assert!(
                    Instant::now() < ready_bound,
                    "descendant did not publish its identity"
                );
                thread::sleep(Duration::from_millis(10));
            }
            drop(expire);
            capture.join().expect("descendant capture")
        })
        .expect_err("script should time out");
        assert!(error_is_timeout(&error));

        match error {
            super::super::implementation::ContainerExecError::Failure { command, .. } => {
                assert_eq!(command, "descendant test");
            }
            other => panic!("expected failure, got {other}"),
        }

        let descendant_pid = fs::read_to_string(&pid_file)
            .expect("pid file")
            .trim()
            .parse::<i32>()
            .expect("pid");
        let descendant_pid =
            u32::try_from(descendant_pid).expect("descendant pid is a positive process id");
        // The descendant is already signalled when the capture returns. A
        // finished process still waiting for the system to clear it (a zombie)
        // is gone; one that can still run is not. The bound only stops a wait
        // for a descendant that never goes, so it keeps its 150ms floor on a
        // quiet host and stretches with measured load rather than letting the
        // scheduler decide the proof (effigy#998).
        let gone_bound =
            Instant::now() + effigy_test_support::load_scaled_guard(Duration::from_millis(150));
        loop {
            match effigy_kernel::ident::process_state(descendant_pid) {
                Observed::Absent(_) | Observed::Verified(ProcessState::Zombie, _) => break,
                state => assert!(
                    Instant::now() < gone_bound,
                    "expected descendant pid {descendant_pid} to be gone; last observation: {state:?}"
                ),
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[cfg(unix)]
    #[test]
    fn termination_stops_ignoring_descendant_after_the_leader_exits() {
        use effigy_kernel::ident::ProcessState;
        use effigy_kernel::observe::Observed;
        use nix::sys::signal::{kill, Signal};
        use nix::unistd::Pid;
        use std::fs;

        struct OwnedGroup {
            child: Option<std::process::Child>,
            pgid: i32,
        }
        impl OwnedGroup {
            fn reap(&mut self) -> std::process::ExitStatus {
                self.child
                    .take()
                    .expect("owned child")
                    .wait()
                    .expect("reap leader")
            }
        }
        impl Drop for OwnedGroup {
            fn drop(&mut self) {
                if let Some(mut child) = self.child.take() {
                    let _ = kill(Pid::from_raw(-self.pgid), Signal::SIGKILL);
                    let _ = child.wait();
                }
            }
        }

        let fixture = tempfile::tempdir().expect("fresh termination fixture");
        let root = fixture.path();
        let pid_file = root.join("descendant.pid");
        let script = root.join("descendant.py");
        fs::write(
            &script,
            r#"import os, signal, sys, time
signal.signal(signal.SIGTERM, signal.SIG_IGN)
reader, writer = os.pipe()
child = os.fork()
if child == 0:
    os.close(reader)
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    with open(sys.argv[1], "w") as pid_file:
        pid_file.write(str(os.getpid()))
    os.write(writer, b"r")
    os.close(writer)
    time.sleep(60)
    os._exit(0)
os.close(writer)
assert os.read(reader, 1) == b"r"
os.close(reader)
sys.exit(42)
"#,
        )
        .expect("write descendant script");
        let mut command = Command::new("python3");
        command.arg(&script).arg(&pid_file);
        command.process_group(0);
        let child = command.spawn().expect("owned child group");
        let leader_pid = child.id();
        let mut owned = OwnedGroup {
            child: Some(child),
            pgid: leader_pid as i32,
        };

        let ready_bound = Instant::now() + Duration::from_secs(20);
        let descendant_pid = loop {
            if let Some(pid) = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                break pid;
            }
            assert!(
                Instant::now() < ready_bound,
                "descendant did not publish its identity"
            );
            thread::sleep(Duration::from_millis(10));
        };
        loop {
            match effigy_kernel::ident::process_state(leader_pid) {
                Observed::Verified(ProcessState::Zombie, _) => break,
                state => {
                    assert!(
                        Instant::now() < ready_bound,
                        "leader did not exit first; last observation: {state:?}"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        assert!(
            matches!(
                effigy_kernel::ident::process_state(descendant_pid),
                Observed::Verified(ProcessState::Active | ProcessState::Stopped, _)
            ),
            "descendant is running before the stop request"
        );

        let started = Instant::now();
        terminate_child_process_tree(owned.child.as_mut().expect("owned child"))
            .expect("owned group settled");
        let settled_for = started.elapsed();
        assert!(
            matches!(
                effigy_kernel::ident::process_state(descendant_pid),
                Observed::Absent(_) | Observed::Verified(ProcessState::Zombie, _)
            ),
            "a descendant that ignored TERM is stopped before return"
        );
        let status = owned.reap();
        assert_eq!(
            status.code(),
            Some(42),
            "the leader's own exit status is still reported"
        );
        assert!(
            settled_for >= Duration::from_millis(700),
            "the group got its TERM grace before force-stop: {settled_for:?}"
        );
        assert!(
            settled_for < Duration::from_secs(5),
            "termination stayed bounded: {settled_for:?}"
        );
    }

    // ------------------------------------------------------------------
    // Deadline continuity (task effigy#093). A caller's absolute deadline is
    // the single supervision origin: a slow spawn cannot rebase it, an expired
    // deadline never spawns, and a child that returns after the deadline is
    // promptly terminated and reaped. The spawn delay is a private thread-local
    // seam; real process supervision is retained throughout.
    // ------------------------------------------------------------------

    #[cfg(unix)]
    const DEADLINE_MARKER_SCRIPT: &str =
        "PATH=; export PATH; case \"$PATH\" in '') : > spawned ;; *) exit 97 ;; esac";

    fn deadline_fixture_root(label: &str) -> std::path::PathBuf {
        use std::fs;
        let root = effigy_test_support::Fixture::process_lifetime(&format!(
            "effigy-containers-deadline-{label}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ))
        .expect("fixture directory");
        fs::create_dir_all(&root).expect("mkdir deadline fixture");
        root
    }

    /// A caller's absolute deadline is the single supervision origin across
    /// all four shapes: an in-time child returns ordinary output, no deadline
    /// keeps unbounded allow-failure semantics, an expired deadline never
    /// spawns, and a slow spawn cannot rebase the origin.
    #[cfg(unix)]
    #[test]
    fn absolute_deadlines_govern_spawn_and_completion() {
        // Phase 1: a child that finishes in time returns ordinary output.
        let output = run_command_capture_allow_failure_with_deadline(
            Path::new("."),
            "/bin/sh",
            &["-c", "printf parsed-ok"],
            "ordinary absolute probe",
            Some(Instant::now() + Duration::from_secs(5)),
        )
        .expect("in-time child must succeed");
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(String::from_utf8_lossy(&output.stdout), "parsed-ok");
        assert!(output.stderr.is_empty());

        // Phase 2: no deadline keeps the unbounded production path.
        let output = run_command_capture_allow_failure_with_deadline(
            Path::new("."),
            "/bin/sh",
            &["-c", "printf none-ok; exit 3"],
            "none compatibility",
            None,
        )
        .expect("no deadline keeps allow-failure semantics");
        assert_eq!(output.status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&output.stdout), "none-ok");
        assert!(output.stderr.is_empty());

        // Phase 3: an expired deadline never spawns.
        let root = deadline_fixture_root("expired");
        let marker = root.join("spawned");
        let expired = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("expired instant");
        let error = run_command_capture_allow_failure_with_deadline(
            &root,
            "/bin/sh",
            &["-c", DEADLINE_MARKER_SCRIPT],
            "expired absolute probe",
            Some(expired),
        )
        .expect_err("expired deadline must fail closed");
        assert_exact_deadline_refusal(&error, "expired absolute probe");
        assert!(
            !marker.exists(),
            "an expired absolute deadline must never spawn the child"
        );
        let _ = std::fs::remove_dir_all(&root);

        // Phase 4: a slow spawn cannot rebase the absolute deadline; the
        // child is reaped before it finishes.
        let root = deadline_fixture_root("no-rebase");
        let marker = root.join("child-finished");
        let script = format!("sleep 1; printf done > '{}'", marker.display());
        let deadline = Instant::now() + Duration::from_millis(300);
        let guard = test_spawn_delay::SpawnDelayGuard::set(Duration::from_millis(400));
        let error = run_command_capture_allow_failure_with_deadline(
            &root,
            "/bin/sh",
            &["-c", script.as_str()],
            "slow spawn absolute probe",
            Some(deadline),
        )
        .expect_err("a deadline already past at spawn must fail closed");
        drop(guard);
        let rendered = error.to_string();
        assert!(
            rendered.starts_with(
                "slow spawn absolute probe failed (no exit code: the command ended on a signal)\nstderr:\n[effigy] command timed out after "
            ),
            "{rendered}"
        );
        assert!(
            rendered.ends_with(
                "ms: owned capture child terminated and reaped; stdout/stderr EOF verified"
            ),
            "{rendered}"
        );
        assert!(!rendered.contains("after 0s"), "{rendered}");
        assert!(
            !marker.exists(),
            "the origin must not be reset after spawn: the child must be reaped before it finishes"
        );
    }
}

#[cfg(all(test, unix))]
mod detached_capture_tests {
    use super::{run_command_capture_os_with_env, run_command_capture_with_timeout};
    use std::fs;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    struct Sentinel(std::process::Child);
    impl Drop for Sentinel {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn detached_output_record_and_inventory_cancel_preserve_independent_pipe_writer() {
        let fixture = tempfile::tempdir().expect("fresh pipe ownership fixture");
        let sentinel_program = fixture.path().join("sentinel.py");
        fs::write(&sentinel_program, r#"import os,sys,json,stat
json.dump({'pid':os.getpid(),'group':os.getpgrp(),'stdout_inode':os.fstat(1).st_ino,'stdout_fifo':stat.S_ISFIFO(os.fstat(1).st_mode)},open(sys.argv[1],'w'))
for line in sys.stdin:
 print('sentinel:'+line.strip(),flush=True)
"#).expect("private writer program");
        let mut sentinel = Sentinel(
            Command::new("python3")
                .arg("-u")
                .arg(&sentinel_program)
                .arg(fixture.path().join("sentinel.json"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("own independent writer"),
        );
        let mut reader = BufReader::new(sentinel.0.stdout.take().expect("sentinel read endpoint"));
        fn probe(
            sentinel: &mut Sentinel,
            reader: &mut BufReader<std::process::ChildStdout>,
            message: &str,
        ) {
            writeln!(
                sentinel.0.stdin.as_mut().expect("owned control"),
                "{message}"
            )
            .expect("send control");
            let mut response = String::new();
            reader
                .read_line(&mut response)
                .expect("writer acknowledgement");
            assert_eq!(response.trim(), format!("sentinel:{message}"));
            assert!(sentinel.0.try_wait().expect("owned status").is_none());
        }
        probe(&mut sentinel, &mut reader, "before");
        let compose = fixture.path().join("compose.py");
        fs::write(&compose, r#"import os,json,stat,sys
def shape(fd):
    st=os.fstat(fd)
    return {'inode':st.st_ino,'regular':stat.S_ISREG(st.st_mode),'fifo':stat.S_ISFIFO(st.st_mode),'char':stat.S_ISCHR(st.st_mode)}
json.dump({'pid':os.getpid(),'stdout':shape(1),'stderr':shape(2),'devnull':os.stat(os.devnull).st_ino},open('compose-identities.json','w'))
print('detached output')
print('detached diagnostic',file=sys.stderr)
"#).expect("private detached CLI");
        let mut policy = crate::with_test_effigy_home(&fixture.path().join("home"), || {
            fs::write(fixture.path().join("effigy.toml"),"[containers]\ndefault = \"web\"\n[containers.web]\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\n").expect("manifest");
            fs::write(
                fixture.path().join("compose.yml"),
                "services:\n  app:\n    image: fixture.invalid/app\n",
            )
            .expect("compose");
            crate::tests::fixture_policy(fixture.path(), None).expect("private policy")
        });
        policy.shared_services.clear();
        let logs_dir = fixture.path().join(".effigy/runtime/logs");
        fs::create_dir_all(&logs_dir).unwrap();
        fs::set_permissions(&logs_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let prior_record = logs_dir.join("private-probe.compose.log");
        fs::write(&prior_record, b"old record").unwrap();
        fs::set_permissions(&prior_record, fs::Permissions::from_mode(0o644)).unwrap();
        let args = [
            compose.into_os_string(),
            "-p".into(),
            "private-probe".into(),
            "up".into(),
            "-d".into(),
        ];
        let output = super::super::implementation::run_backend_invocation_until(
            fixture.path(),
            std::ffi::OsStr::new("python3"),
            &args,
            "private detached up",
            &[],
            Instant::now() + Duration::from_secs(10),
        )
        .expect("production detached adapter completes");
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
        let identity: serde_json::Value = serde_json::from_slice(
            &fs::read(fixture.path().join("compose-identities.json")).expect("actual FD receipt"),
        )
        .expect("identity JSON");
        // The detached backend writes to one retained record file: a regular
        // file has no reader lifetime, so it never inherits an Effigy pipe.
        assert_eq!(identity["stdout"]["regular"], true);
        assert_eq!(identity["stderr"]["regular"], true);
        assert_eq!(identity["stdout"]["fifo"], false);
        assert_eq!(identity["stderr"]["fifo"], false);
        assert_eq!(identity["stdout"]["char"], false);
        assert_eq!(identity["stderr"]["char"], false);
        assert_eq!(
            identity["stdout"]["inode"], identity["stderr"]["inode"],
            "stdout and stderr share the one retained record"
        );
        let record = fixture
            .path()
            .join(".effigy/runtime/logs/private-probe.compose.log");
        let retained = fs::read_to_string(&record).expect("retained detached output");
        assert_eq!(
            fs::metadata(&logs_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&record).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(retained.contains("detached output"), "{retained}");
        assert!(retained.contains("detached diagnostic"), "{retained}");
        let inventory = fixture.path().join("inventory.py");
        fs::write(&inventory,r#"import os,json,time,stat
record = {'pid':os.getpid(),'group':os.getpgrp(),'stdout_fifo':stat.S_ISFIFO(os.fstat(1).st_mode),'stdout_inode':os.fstat(1).st_ino}
json.dump(record,open('inventory-identities.json.tmp','w'))
os.replace('inventory-identities.json.tmp','inventory-identities.json')
while True:
 os.write(1,b'x'*8192)
 os.write(2,b'y'*8192)
"#).expect("private hung inventory");
        // Every fact this proof reads is published by the inventory itself, so
        // the caller's deadline is held at a frozen reading until that
        // publication exists and only then spent: the cancellation, the reap
        // and the EOF drain stay real, while a loaded host can no longer kill
        // the workload before its first statement runs.
        let bound = Duration::from_millis(500);
        let root = fixture.path().to_path_buf();
        let capture_clock = super::capture_test_clock::control(Instant::now());
        let shared = capture_clock.shared();
        let published = fixture.path().join("inventory-identities.json");
        let (failure, cancelled_for) = std::thread::scope(|scope| {
            let capture = scope.spawn(move || {
                let _binding = shared.enter();
                run_command_capture_with_timeout(
                    &root,
                    "python3",
                    &[inventory.to_str().expect("private path")],
                    "private inventory",
                    bound,
                )
            });
            let publication_guard = Instant::now() + Duration::from_secs(60);
            while !published.exists() {
                assert!(
                    Instant::now() < publication_guard,
                    "the inventory never published its identity"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            // Past every deadline the capture could have derived from the
            // frozen reading: the same 500ms bound is spent here, not extended.
            capture_clock.advance(Instant::now() + bound + Duration::from_secs(1));
            // The bound below measures this cancellation, not the workload's
            // start or the publication wait that preceded it.
            let cancelled = Instant::now();
            let failure = capture.join().expect("bounded inventory thread");
            (failure, cancelled.elapsed())
        });
        let failure = failure.expect_err("bounded inventory refuses");
        assert!(
            failure
                .to_string()
                .contains("terminated and reaped; stdout/stderr EOF verified"),
            "{failure}"
        );
        assert!(
            cancelled_for < Duration::from_secs(5),
            "the cancelled capture took {cancelled_for:?} to reap and drain"
        );
        probe(&mut sentinel, &mut reader, "after-inventory");
        let inventory_identity: serde_json::Value = serde_json::from_slice(
            &fs::read(fixture.path().join("inventory-identities.json"))
                .expect("inventory FD receipt"),
        )
        .expect("JSON");
        let sentinel_identity: serde_json::Value = serde_json::from_slice(
            &fs::read(fixture.path().join("sentinel.json")).expect("sentinel FD receipt"),
        )
        .expect("JSON");
        assert_eq!(inventory_identity["pid"], inventory_identity["group"]);
        assert_ne!(inventory_identity["group"], sentinel_identity["group"]);
        assert_eq!(inventory_identity["stdout_fifo"], true);
        assert_ne!(
            inventory_identity["stdout_inode"],
            sentinel_identity["stdout_inode"]
        );
        assert_eq!(sentinel_identity["stdout_fifo"], true);
        println!("actual detached FD={identity}; inventory={inventory_identity}; independent writer={sentinel_identity}; {failure}");
        drop(sentinel.0.stdin.take());
        assert!(sentinel
            .0
            .wait()
            .expect("positively reap independent writer")
            .success());
    }

    /// Detached backends keep their records bounded and name them on
    /// failure: a failing backend reports its exit, its record path and its
    /// own diagnostic tail, and a chatty backend retains only the bounded
    /// tail with a visible drop marker.
    #[test]
    fn detached_backends_name_their_record_and_keep_only_the_bounded_tail() {
        // Phase 1: a failed detached backend names its record and keeps the
        // output tail.
        let fixture = tempfile::tempdir().expect("fresh detached failure fixture");
        let program = fixture.path().join("failing.py");
        fs::write(
            &program,
            "import sys\nprint('build failed: missing base image', file=sys.stderr)\nsys.exit(7)\n",
        )
        .expect("private failing backend");
        let args = [
            program.into_os_string(),
            "-p".into(),
            "private-failure".into(),
            "up".into(),
            "-d".into(),
        ];
        let error = super::super::implementation::run_backend_invocation(
            fixture.path(),
            std::ffi::OsStr::new("python3"),
            &args,
            "private detached up",
            &[],
        )
        .expect_err("a failing detached backend must fail");
        let record = fixture
            .path()
            .join(".effigy/runtime/logs/private-failure.compose.log");
        assert_eq!(
            error.to_string(),
            format!(
                "private detached up failed (exit code 7)\nstderr:\n[effigy] detached backend failed (exit code 7); its output was isolated from service writers and retained at {}\n[effigy] backend output tail:\nbuild failed: missing base image",
                record.display()
            )
        );

        // Phase 2: a chatty detached backend retains only its bounded tail.
        let fixture = tempfile::tempdir().expect("fresh bounded record fixture");
        let program = fixture.path().join("chatty.py");
        fs::write(
            &program,
            "import sys\nfor index in range(20000):\n    print('line %d' % index, file=sys.stderr)\n",
        )
        .expect("private chatty backend");
        let args = [
            program.into_os_string(),
            "-p".into(),
            "private-chatty".into(),
            "up".into(),
            "-d".into(),
        ];
        super::super::implementation::run_backend_invocation(
            fixture.path(),
            std::ffi::OsStr::new("python3"),
            &args,
            "private detached up",
            &[],
        )
        .expect("a chatty detached backend still succeeds");
        let record = fixture
            .path()
            .join(".effigy/runtime/logs/private-chatty.compose.log");
        let retained = fs::read_to_string(&record).expect("bounded record");
        let limit = super::DETACHED_OUTPUT_LIMIT as usize;
        assert!(
            retained.len() <= limit + 128,
            "the retained record stays bounded: {} bytes",
            retained.len()
        );
        assert!(
            retained.starts_with("[effigy] earlier backend output was dropped"),
            "the bound is visible, not silent"
        );
        assert!(
            retained.trim_end().ends_with("line 19999"),
            "the retained record keeps the end of the run"
        );
    }

    #[test]
    fn detached_deadline_reaps_only_the_owned_process_and_retains_regular_file_output() {
        use super::error_is_timeout;
        use nix::{sys::signal::kill, unistd::Pid};
        use std::ffi::OsStr;
        let fixture = effigy_test_support::Fixture::new("detached-deadline-").unwrap();
        let script = fixture.path().join("backend.py");
        fs::write(&script, r#"import json,os,signal,stat,time
reader,writer=os.pipe()
child=os.fork()
if child==0:
 os.close(reader)
 signal.signal(signal.SIGTERM,signal.SIG_IGN)
 os.write(writer,b'ready')
 os.close(writer)
 time.sleep(60)
 os._exit(0)
os.close(writer)
assert os.read(reader,5)==b'ready'
os.close(reader)
json.dump({'pid':os.getpid(),'group':os.getpgrp(),'descendant':child,'descendant_group':os.getpgid(child),'regular':stat.S_ISREG(os.fstat(1).st_mode)},open('identity.json','w'))
print('before deadline',flush=True)
time.sleep(60)
"#).unwrap();
        let args = [
            script.into_os_string(),
            "-p".into(),
            "owned-timeout".into(),
            "up".into(),
            "-d".into(),
        ];
        let error = super::super::implementation::run_backend_invocation_until(
            fixture.path(),
            OsStr::new("python3"),
            &args,
            "bounded detached up",
            &[],
            Instant::now() + Duration::from_secs(2),
        )
        .expect_err("timeout refuses apply");
        assert!(error_is_timeout(&error));
        let identity: serde_json::Value =
            serde_json::from_slice(&fs::read(fixture.path().join("identity.json")).unwrap())
                .unwrap();
        let descendant = i32::try_from(identity["descendant"].as_i64().unwrap()).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        while kill(Pid::from_raw(descendant), None).is_ok() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        let gone = matches!(
            kill(Pid::from_raw(descendant), None),
            Err(nix::errno::Errno::ESRCH)
        );
        if !gone
            && nix::unistd::getpgid(Some(Pid::from_raw(descendant)))
                .ok()
                .map(|id| i64::from(id.as_raw()))
                == identity["group"].as_i64()
        {
            // Only this fixture's positively identified descendant is eligible
            // for emergency cleanup if the production cleanup regresses.
            let _ = kill(Pid::from_raw(descendant), nix::sys::signal::Signal::SIGKILL);
        }
        assert!(
            gone,
            "TERM-ignoring descendant survived owned-group escalation"
        );
        assert_eq!(identity["regular"], true);
        assert_eq!(identity["group"], identity["pid"]);
        assert_eq!(identity["descendant_group"], identity["pid"]);
        let pid = i32::try_from(identity["pid"].as_i64().unwrap()).unwrap();
        assert!(
            kill(Pid::from_raw(pid), None).is_err(),
            "owned child was not reaped"
        );
        let record = fixture
            .path()
            .join(".effigy/runtime/logs/owned-timeout.compose.log");
        assert!(fs::read_to_string(&record)
            .unwrap()
            .contains("before deadline"));
        assert!(error.to_string().contains(record.to_str().unwrap()));
        fs::remove_file(fixture.path().join("identity.json")).unwrap();
        let error = super::super::implementation::run_backend_invocation_until(
            fixture.path(),
            OsStr::new("python3"),
            &args,
            "expired detached up",
            &[],
            Instant::now(),
        )
        .expect_err("expired caller never spawns");
        assert!(error_is_timeout(&error));
        assert!(!fixture.path().join("identity.json").exists());
    }

    #[test]
    fn bounded_capture_distinguishes_eof_from_child_exit_and_refuses_overflow() {
        let fixture = tempfile::tempdir().expect("fresh capture fixture");
        let started = Instant::now();
        let output = run_command_capture_os_with_env(
            fixture.path(),
            "python3",
            &[
                "-c".into(),
                "import os,time; os.close(1); os.close(2); time.sleep(0.3)".into(),
            ],
            "EOF before exit",
            &[],
        )
        .expect("child settled");
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        assert!(started.elapsed() >= Duration::from_millis(250));
        let error = run_command_capture_with_timeout(
            fixture.path(),
            "python3",
            &["-c", "import os; os.write(1,b'x'*(1024*1024+8192))"],
            "overflow",
            Duration::from_secs(5),
        )
        .expect_err("overflow never success");
        assert_eq!(
            error.to_string(),
            "failed to launch `python3 -c import os; os.write(1,b'x'*(1024*1024+8192))`: capture exceeded the per-stream retention limit; output is unavailable"
        );
    }
}
