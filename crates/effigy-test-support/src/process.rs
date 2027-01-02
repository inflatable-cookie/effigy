//! Fixture children: one owned process group, stopped when its guard drops.
//!
//! Ownership stays local to the test. A suite-wide sweep in
//! `tests/scripts/suite_guard.py` covers what `Drop` cannot: a killed runner,
//! or a fixture that deliberately leaves its group.
pub use crate::kernel_helpers::{wait_kernel_helpers, wait_kernel_helpers_within};
use effigy_kernel::ident::{self, ProcessIdentity, ProcessState};
use effigy_kernel::observe::Observed;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Output};
use std::time::{Duration, Instant};

/// How long a dropped fixture group has to honour TERM before KILL.
const STOP_GRACE: Duration = Duration::from_millis(300);
const POLL: Duration = Duration::from_millis(10);
const OUTPUT_DEADLINE: Duration = Duration::from_secs(180);

/// Shell tail for a fixture that must stop when its runner's pipe closes.
/// The runner owns the pipe writer; its death closes it without polling.
pub fn parent_exit_guard() -> &'static str {
    "cat >/dev/null"
}

/// How long a listener fixture may serve, whatever else happens to its test.
/// It is above every per-test limit that applies to a listener proof.
const LISTENER_LIMIT: Duration = Duration::from_secs(600);

/// The suite guard's identity, for a fixture command that clears its
/// environment. Without it the guard cannot find what that command starts.
pub fn suite_identity() -> impl Iterator<Item = (&'static str, std::ffi::OsString)> {
    ["EFFIGY_TEST_SUITE", "EFFIGY_TEST_SUITE_MARKER"]
        .into_iter()
        .filter_map(|key| Some((key, std::env::var_os(key)?)))
}

/// End this listener fixture once `folder` or the suite guard's marker is gone,
/// or after [`LISTENER_LIMIT`]. Kernel custody closes the guard's descriptor in
/// every managed child, so on macOS the guard cannot see a listener directly.
pub fn exit_with_fixture(folder: &Path) {
    let mut paths = vec![folder.to_path_buf()];
    paths.extend(std::env::var_os("EFFIGY_TEST_SUITE_MARKER").map(Into::into));
    let deadline = Instant::now() + LISTENER_LIMIT;
    std::thread::spawn(move || {
        while Instant::now() < deadline && paths.iter().all(|path| path.exists()) {
            std::thread::sleep(Duration::from_millis(250));
        }
        std::process::exit(3);
    });
}

/// [`exit_with_fixture`] for a Python listener, watching its working directory.
/// A forked child keeps no threads, so it calls `exit_with_fixture()` again.
pub fn python_exit_with_fixture() -> String {
    format!(
        r#"import os, threading, time
def exit_with_fixture():
    paths = [os.getcwd()] + [p for p in [os.environ.get("EFFIGY_TEST_SUITE_MARKER")] if p]
    def watch():
        deadline = time.monotonic() + {}
        while time.monotonic() < deadline and all(map(os.path.exists, paths)):
            time.sleep(0.25)
        os._exit(3)
    threading.Thread(target=watch, daemon=True).start()
exit_with_fixture()
"#,
        LISTENER_LIMIT.as_secs()
    )
}

/// Observe kernel-owned writers before removing a private fixture HOME.
///
/// A fixture's kernel journal is not always at its own root: a fixture that
/// makes its checkout a child directory records the runs and their helpers in
/// that checkout's journal, so waiting only at the root would remove the tree
/// while a recorded supervisor is still writing into it. Every journal this
/// fixture can own is waited for, by the process identities the runs recorded:
/// nothing is guessed, signalled or pattern-matched.
pub fn close_root(owner: &Path) -> io::Result<()> {
    wait_kernel_helpers(owner)?;
    let children = match std::fs::read_dir(owner) {
        Ok(children) => children,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for child in children {
        let child = child?;
        // `file_type` never follows a link: a fixture's own directory is the
        // only thing whose journal is waited for here.
        if !child.file_type()?.is_dir() {
            continue;
        }
        wait_kernel_helpers(&child.path())?;
    }
    Ok(())
}

pub trait FixtureCommandExt {
    fn spawn_owned(&mut self) -> io::Result<OwnedChild>;
    /// Spawn while preserving a process group or session the caller set up.
    /// That group must be the child's PID, so this guard can own it precisely.
    fn spawn_owned_preserving_group(&mut self) -> io::Result<OwnedChild>;
    fn output_owned(&mut self) -> io::Result<Output>;
    fn status_owned(&mut self) -> io::Result<ExitStatus>;
}

impl FixtureCommandExt for Command {
    fn output_owned(&mut self) -> io::Result<Output> {
        self.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn_owned()?
            .wait_with_output()
    }
    fn spawn_owned(&mut self) -> io::Result<OwnedChild> {
        spawn_owned_inner(self, true)
    }
    fn spawn_owned_preserving_group(&mut self) -> io::Result<OwnedChild> {
        spawn_owned_inner(self, false)
    }
    fn status_owned(&mut self) -> io::Result<ExitStatus> {
        self.stdin(std::process::Stdio::null())
            .spawn_owned()?
            .wait()
    }
}

fn spawn_owned_inner(command: &mut Command, establish_group: bool) -> io::Result<OwnedChild> {
    let watches_helpers = is_effigy_executable(command.get_program());
    if watches_helpers
        && !command
            .get_envs()
            .any(|(key, _)| key == std::ffi::OsStr::new("NEXTEST_TEST_NAME"))
    {
        let test_name = std::env::var_os("NEXTEST_TEST_NAME").or_else(|| {
            std::thread::current()
                .name()
                .filter(|name| !name.is_empty())
                .map(std::ffi::OsString::from)
        });
        if let Some(mut test_name) = test_name {
            // Effigy repeats this name in each helper's arguments. The token
            // lets the guard find a helper that lost its descriptor.
            if let Some(suite) = std::env::var_os("EFFIGY_TEST_SUITE") {
                test_name.push("@");
                test_name.push(suite);
            }
            let marker = test_name.to_string_lossy();
            let arg0 = format!(
                "{} --effigy-suite-test={marker}",
                command.get_program().to_string_lossy()
            );
            command.env("NEXTEST_TEST_NAME", test_name).arg0(arg0);
        }
    }
    if establish_group {
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let pid = child.id();
    Ok(OwnedChild {
        stdin: child.stdin.take(),
        stdout: child.stdout.take(),
        stderr: child.stderr.take(),
        group: pid,
        reaped: None,
        child,
        deadline: Instant::now() + OUTPUT_DEADLINE,
        helpers: Vec::new(),
        watches_helpers,
    })
}

/// Whether a recorded process is still running. Only a reading that shows it
/// gone, replaced or a zombie says no: an unreadable process counts as running.
pub fn still_running(recorded: &ProcessIdentity) -> bool {
    runs_as(
        recorded,
        &ident::process_identity(recorded.pid),
        &ident::process_state(recorded.pid),
    )
}

fn runs_as(
    recorded: &ProcessIdentity,
    current: &Observed<ProcessIdentity>,
    state: &Observed<ProcessState>,
) -> bool {
    match current {
        Observed::Absent(_) => false,
        Observed::Verified(current, _) if current != recorded => false,
        _ => !matches!(
            state,
            Observed::Absent(_) | Observed::Verified(ProcessState::Zombie, _)
        ),
    }
}

fn is_effigy_executable(program: &std::ffi::OsStr) -> bool {
    Path::new(program)
        .file_name()
        .is_some_and(|name| name == "effigy")
}

/// Signal the whole group of a fixture launch. Only a group this guard created
/// is ever named, and never after the leader has been reaped.
fn signal_group(group: u32, signal: i32) {
    if let Ok(group) = i32::try_from(group) {
        // SAFETY: the group belongs to a child this guard launched.
        unsafe {
            libc::kill(-group, signal);
        }
    }
}

/// A fixture child that leads its own group; dropping it stops the group.
#[derive(Debug)]
pub struct OwnedChild {
    child: Child,
    group: u32,
    reaped: Option<ExitStatus>,
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
    deadline: Instant,
    helpers: Vec<ProcessIdentity>,
    watches_helpers: bool,
}

impl OwnedChild {
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Signal only this retained native leader, matching `std::process::Child`.
    pub fn kill(&mut self) -> io::Result<()> {
        self.child.kill()
    }

    /// Whether the fixture's whole group has ended. Reads the live group, so a
    /// member that outlived its leader is reported.
    pub fn group_closed(&self) -> bool {
        group_members(self.group).is_ok_and(|members| members.is_empty())
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if self.reaped.is_some() {
            return Ok(self.reaped);
        }
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.reaped = status;
        }
        Ok(status)
    }

    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        loop {
            self.capture_kernel_helpers()?;
            if let Some(status) = self.try_wait()? {
                self.wait_for_helpers()?;
                return Ok(status);
            }
            if Instant::now() >= self.deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "fixture child deadline",
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Reap the fixture's direct child without waiting for kernel helpers.
    ///
    /// Use this only when a fixture must release an escaped process after its
    /// owner exits. The helpers remain owned by this guard and are still
    /// observed by `wait_with_output` or `Drop` after the fixture releases the
    /// escaped process.
    pub fn wait_for_leader(&mut self) -> io::Result<ExitStatus> {
        if let Some(status) = self.reaped {
            return Ok(status);
        }
        loop {
            self.capture_kernel_helpers()?;
            if let Some(status) = self.try_wait()? {
                self.capture_kernel_helpers()?;
                return Ok(status);
            }
            if Instant::now() >= self.deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "fixture child deadline",
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Stop the group within its grace, then escalate, and reap the leader.
    pub fn terminate_and_wait(&mut self) -> io::Result<ExitStatus> {
        self.capture_kernel_helpers()?;
        signal_group(self.group, libc::SIGTERM);
        let grace = Instant::now() + STOP_GRACE;
        while Instant::now() < grace {
            self.capture_kernel_helpers()?;
            if self.try_wait()?.is_some() && self.group_closed() {
                break;
            }
            std::thread::sleep(POLL);
        }
        signal_group(self.group, libc::SIGKILL);
        let status = match self.reaped {
            Some(status) => status,
            None => self.child.wait()?,
        };
        self.reaped = Some(status);
        self.wait_for_helpers()?;
        Ok(status)
    }

    pub fn wait_with_output(self) -> io::Result<Output> {
        self.wait_with_output_inner()
    }

    fn capture_kernel_helpers(&mut self) -> io::Result<()> {
        if !self.watches_helpers {
            return Ok(());
        }
        let owner_marker = format!("--effigy-suite-parent={}", self.child.id());
        let output = Command::new("ps")
            .args(["-axo", "pid=,ppid=,args="])
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other("process table listing command failed"));
        }
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut fields = line.split_whitespace();
            let Some(pid) = fields.next().and_then(|field| field.parse::<u32>().ok()) else {
                continue;
            };
            let Some(parent) = fields.next().and_then(|field| field.parse::<u32>().ok()) else {
                continue;
            };
            let args = fields.collect::<Vec<_>>();
            let is_kernel_helper = args
                .iter()
                .any(|arg| matches!(*arg, "__kernel-sentinel" | "__kernel-guard"));
            let belongs_to_fixture =
                parent == self.child.id() || args.contains(&owner_marker.as_str());
            if !is_kernel_helper || !belongs_to_fixture {
                continue;
            }
            match ident::process_identity(pid) {
                Observed::Absent(_) => {}
                Observed::Verified(identity, _) => {
                    if !self.helpers.contains(&identity) {
                        self.helpers.push(identity);
                    }
                }
                Observed::Unknown(_) => {
                    return Err(io::Error::other(format!(
                        "test {}: cannot establish Effigy helper identity for PID {pid}",
                        current_test_name().as_deref().unwrap_or("unknown test")
                    )));
                }
            }
        }
        Ok(())
    }

    fn wait_for_helpers(&mut self) -> io::Result<()> {
        loop {
            self.capture_kernel_helpers()?;
            self.helpers.retain(still_running);
            if self.helpers.is_empty() {
                return Ok(());
            }
            if Instant::now() >= self.deadline {
                let pids = self
                    .helpers
                    .iter()
                    .map(|identity| identity.pid)
                    .collect::<Vec<_>>();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "test {}: Effigy helper PID(s) {pids:?} did not exit before the fixture deadline",
                        current_test_name().as_deref().unwrap_or("unknown test")
                    ),
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    fn wait_with_output_inner(mut self) -> io::Result<Output> {
        use std::io::Read;
        fn reader<R: Read + Send + 'static>(
            stream: Option<R>,
        ) -> std::thread::JoinHandle<io::Result<Vec<u8>>> {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut stream) = stream {
                    stream.read_to_end(&mut bytes)?;
                }
                Ok(bytes)
            })
        }
        drop(self.stdin.take());
        let stdout = reader(self.stdout.take());
        let stderr = reader(self.stderr.take());
        loop {
            self.capture_kernel_helpers()?;
            if Instant::now() >= self.deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "fixture output deadline",
                ));
            }
            if stdout.is_finished() && stderr.is_finished() {
                if let Some(status) = self.try_wait()? {
                    if !self.group_closed() {
                        wait_group_members(self.group, self.deadline)?;
                    }
                    self.wait_for_helpers()?;
                    let join = |reader: std::thread::JoinHandle<io::Result<Vec<u8>>>| {
                        reader
                            .join()
                            .map_err(|_| io::Error::other("fixture reader panicked"))?
                    };
                    return Ok(Output {
                        status,
                        stdout: join(stdout)?,
                        stderr: join(stderr)?,
                    });
                }
            }
            std::thread::sleep(POLL);
        }
    }
}

fn current_test_name() -> Option<String> {
    std::thread::current()
        .name()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| std::env::var("NEXTEST_TEST_NAME").ok())
}

/// Current live members of an owned process group. A zombie has exited and
/// cannot retain fixture resources; `kill(-pgid, 0)` incorrectly counts it
/// until its parent reaps it.
fn group_members(group: u32) -> io::Result<Vec<u32>> {
    let output = Command::new("ps")
        .args(["-Ao", "pid=,pgid=,stat="])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("process table listing command failed"));
    }
    let mut members = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace();
        let pid = fields
            .next()
            .and_then(|field| field.parse::<u32>().ok())
            .ok_or_else(|| io::Error::other("process table listing contains a malformed row"))?;
        let process_group = fields
            .next()
            .and_then(|field| field.parse::<u32>().ok())
            .ok_or_else(|| io::Error::other("process table listing contains a malformed row"))?;
        let state = fields
            .next()
            .ok_or_else(|| io::Error::other("process table listing contains a malformed row"))?;
        if pid > 0 && process_group == group && !state.starts_with('Z') {
            members.push(pid);
        }
    }
    Ok(members)
}

/// Wait for a live owned-group member's exit notification, then re-read the
/// group. The process exit event avoids sampling the narrow interval between
/// a child closing its pipes and the kernel recording its exit.
fn wait_group_members(group: u32, deadline: Instant) -> io::Result<()> {
    loop {
        let members = group_members(group)?;
        if members.is_empty() {
            return Ok(());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "fixture child exited with surviving group members",
            ));
        }
        wait_for_process_exit(&members, remaining)?;
    }
}

#[cfg(target_os = "macos")]
fn wait_for_process_exit(pids: &[u32], timeout: Duration) -> io::Result<()> {
    use std::os::fd::RawFd;

    // SAFETY: kqueue has no pointer arguments or caller preconditions.
    let queue: RawFd = unsafe { libc::kqueue() };
    if queue < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut watched = 0;
    for pid in pids {
        let change = libc::kevent {
            ident: usize::try_from(*pid).unwrap_or(usize::MAX),
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: queue is open; `change` is initialized and readable. The
        // output pointer is null with a zero event count, and the timeout is
        // null for this nonblocking registration operation.
        let result =
            unsafe { libc::kevent(queue, &change, 1, std::ptr::null_mut(), 0, std::ptr::null()) };
        if result == 0 {
            watched += 1;
        } else {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                // The registration may or may not have taken effect. Closing
                // this queue and resnapshotting makes the next pass exact.
                // SAFETY: queue is the descriptor returned by kqueue above.
                unsafe { libc::close(queue) };
                return Ok(());
            }
            if error.raw_os_error() != Some(libc::ESRCH) {
                // SAFETY: queue is the descriptor returned by kqueue above.
                unsafe { libc::close(queue) };
                return Err(error);
            }
        }
    }
    if watched == 0 {
        // SAFETY: queue is the descriptor returned by kqueue above.
        unsafe { libc::close(queue) };
        return Ok(());
    }
    let timeout = libc::timespec {
        tv_sec: timeout.as_secs().try_into().unwrap_or(libc::time_t::MAX),
        tv_nsec: i64::from(timeout.subsec_nanos()),
    };
    let mut event = std::mem::MaybeUninit::<libc::kevent>::uninit();
    // SAFETY: queue is open; the output pointer addresses one writable event,
    // and timeout points to an initialized timespec for this wait.
    let result =
        unsafe { libc::kevent(queue, std::ptr::null(), 0, event.as_mut_ptr(), 1, &timeout) };
    let error = if result < 0 {
        let error = io::Error::last_os_error();
        (error.kind() != io::ErrorKind::Interrupted).then_some(error)
    } else if result == 0 {
        Some(io::Error::new(
            io::ErrorKind::TimedOut,
            "fixture process exit event",
        ))
    } else {
        None
    };
    // SAFETY: queue is the descriptor returned by kqueue above.
    unsafe { libc::close(queue) };
    error.map_or(Ok(()), Err)
}

#[cfg(target_os = "linux")]
fn wait_for_process_exit(pids: &[u32], timeout: Duration) -> io::Result<()> {
    let mut descriptors = Vec::new();
    for pid in pids {
        // SAFETY: pidfd_open takes only the positive PID from the process
        // table and flags by value; neither argument points into caller memory.
        let descriptor = unsafe { libc::syscall(libc::SYS_pidfd_open, *pid as libc::pid_t, 0) };
        if descriptor >= 0 {
            descriptors.push(libc::pollfd {
                fd: descriptor as libc::c_int,
                events: libc::POLLIN,
                revents: 0,
            });
        } else if io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            let error = io::Error::last_os_error();
            for descriptor in descriptors {
                // SAFETY: each descriptor is a pidfd opened above.
                unsafe { libc::close(descriptor.fd) };
            }
            return Err(error);
        }
    }
    if descriptors.is_empty() {
        return Ok(());
    }
    let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
    // SAFETY: poll receives the initialized descriptor slice for its length.
    let result = unsafe {
        libc::poll(
            descriptors.as_mut_ptr(),
            descriptors.len() as libc::nfds_t,
            millis,
        )
    };
    let error = if result < 0 {
        let error = io::Error::last_os_error();
        (error.kind() != io::ErrorKind::Interrupted).then_some(error)
    } else if result == 0 {
        Some(io::Error::new(
            io::ErrorKind::TimedOut,
            "fixture process exit event",
        ))
    } else {
        None
    };
    for descriptor in descriptors {
        // SAFETY: each descriptor is a pidfd opened above.
        unsafe { libc::close(descriptor.fd) };
    }
    error.map_or(Ok(()), Err)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn wait_for_process_exit(_pids: &[u32], _timeout: Duration) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "fixture process exit events are unsupported on this platform",
    ))
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        // A reaped leader can still have live group members. Check the group
        // before treating this launch as settled; unwinding stops survivors.
        if self.reaped.is_some() && self.group_closed() {
            if let Err(error) = self.wait_for_helpers() {
                if std::thread::panicking() {
                    eprintln!("fixture helper cleanup failed: {error}");
                } else {
                    panic!("fixture helper cleanup failed: {error}");
                }
            }
            return;
        }
        if let Err(error) = self.terminate_and_wait() {
            if std::thread::panicking() {
                eprintln!("fixture process cleanup failed: {error}");
            } else {
                panic!("fixture process cleanup failed: {error}");
            }
        }
    }
}

/// Fake remote exec: the payload's group is the fixture's, so a settled launch
/// is proved to have ended before a completion marker is published.
pub fn run_recorded(command: &mut Command, done: &Path) -> io::Result<()> {
    let mut child = command.spawn_owned()?;
    child.wait()?;
    if !child.group_closed() {
        return Err(io::Error::other(
            "fake remote exited with surviving group members",
        ));
    }
    std::fs::write(done, b"")
}

#[cfg(test)]
mod tests {
    use super::{runs_as, still_running, FixtureCommandExt, Observed};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::time::{Duration, Instant};

    #[test]
    fn waits_for_a_kernel_helper_reparented_before_the_cli_exits() {
        let fixture = tempfile::Builder::new()
            .prefix("effigy-helper-wait-")
            .tempdir()
            .expect("fixture directory");
        let executable = fixture.path().join("effigy");
        fs::write(
            &executable,
            "#!/bin/sh\n/bin/sh -c 'sleep 0.1; exec /bin/sh -c \"sleep 0.3\" __kernel-sentinel \"$2\"' delayed \"$$\" \"--effigy-suite-parent=$$\" &\nexit 0\n",
        )
        .expect("fixture executable");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))
            .expect("executable mode");

        let started = Instant::now();
        let status = Command::new(executable)
            .spawn_owned()
            .expect("fixture launch")
            .wait()
            .expect("wait for CLI and its helper");

        assert!(status.success());
        assert!(
            started.elapsed() >= Duration::from_millis(300),
            "the owned waiter returned before the reparented helper exited"
        );
    }

    #[test]
    fn an_unreadable_process_counts_as_running() {
        use effigy_kernel::{ident, observe::UnknownReason as Reason};
        let Observed::Verified(own, _) = ident::process_identity(std::process::id()) else {
            panic!("this process has an identity");
        };
        for reason in [Reason::PermissionDenied, Reason::Injected] {
            assert!(runs_as(
                &own,
                &Observed::Unknown(reason.clone()),
                &Observed::Unknown(reason),
            ));
        }
    }

    #[test]
    fn an_exited_child_is_not_running_before_it_is_reaped() {
        let mut child = Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("owned child");
        let Observed::Verified(identity, _) = effigy_kernel::ident::process_identity(child.id())
        else {
            panic!("live child identity");
        };
        assert!(still_running(&identity));
        drop(child.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        while still_running(&identity) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let running = still_running(&identity);
        child.wait().expect("reap owned child");
        assert!(!running, "an unreaped child counted as running");
    }
}
