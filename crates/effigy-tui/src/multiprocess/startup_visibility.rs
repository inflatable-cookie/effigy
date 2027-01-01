use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use effigy_core::shell::shell_quote as core_shell_quote;
use effigy_process::{ProcessManagerError, ProcessSpec};
use nix::pty::{openpty, Winsize};
use tempfile::TempDir;

use super::MultiProcessTuiOptions;

const CASE_ENV: &str = "EFFIGY_TEST_TUI_STARTUP_CASE";
const ROOT_ENV: &str = "EFFIGY_TEST_TUI_STARTUP_ROOT";
const WAIT_TIMEOUT: Duration = Duration::from_secs(8);
const MODE_MASK: libc::tcflag_t = libc::ICANON | libc::ECHO;

/// Both tabs can turn within one read, and the tab glyph is coloured, so the
/// raw stream never holds `second ◌` as one run of text: only the screen does,
/// and a wait that begins after the read sees the screen the read ended on.
/// The record keeps the states the read passed through, in order.
#[test]
fn screen_record_keeps_the_states_one_read_passed_through() {
    let frame = |first: &str, second: &str| {
        format!("\x1b[H\x1b[2Jfirst\x1b[33m {first}\x1b[0m │ second\x1b[33m {second}\x1b[0m")
    };
    let one_read = [frame("◌", "◌"), frame("●", "◌"), frame("●", "●")].concat();
    let mut record = ScreenRecord::new();
    record.feed(one_read.as_bytes());

    assert!(
        !one_read.contains("second ◌"),
        "the raw stream splits the glyph from its tab"
    );
    assert!(
        !record.parser.screen().contents().contains("second ◌"),
        "the screen the read ended on has lost the starting state"
    );
    let first_starting = record.first_with("first ◌", 0).expect("first starting");
    let first_running = record
        .first_with("first ●", first_starting)
        .expect("first running");
    let second_starting = record
        .first_with("second ◌", first_starting)
        .expect("second starting survives the read that replaced it");
    let second_running = record
        .first_with("second ●", second_starting)
        .expect("second running");
    assert!(first_starting < first_running && second_starting < second_running);
    assert_eq!(
        record.first_with("first ◌", first_running),
        None,
        "a state is only found after the point the query starts from"
    );
    assert_eq!(record.first_with("second ◌", record.mark()), None);
}

#[test]
fn managed_tui_startup_visibility_production_pty() {
    if let Ok(case) = std::env::var(CASE_ENV) {
        let root = PathBuf::from(std::env::var_os(ROOT_ENV).expect("fixture root"));
        run_child_case(&case, &root);
        return;
    }

    let delayed = FixtureWorkspace::new();
    let mut unrelated = FixtureChild::spawn("sleep", "30");
    let mut session = PtySession::spawn("delayed-cancel", delayed.path());
    session.wait_for_or_panic("later ◌");
    assert!(!delayed.path().join("later.started").exists());
    session.wait_for_or_panic("first-output");
    assert!(!delayed.path().join("later.started").exists());
    session.send_key(b"\x03");
    session.finish_successfully();
    wait_for_pid_to_exit(&delayed.path().join("first.pid"));
    assert!(
        unrelated.is_running(),
        "session cleanup touched an unrelated child"
    );
    session.assert_terminal_restored();

    let before = FixtureWorkspace::new();
    let mut session = PtySession::spawn("before-delay-cancel", before.path());
    session.wait_for_or_panic("first ◌");
    session.wait_for_or_panic("startup: pending");
    assert!(!before.path().join("first.started").exists());
    session.send_key(b"\x03");
    session.finish_successfully();
    assert!(!before.path().join("first.started").exists());
    session.assert_terminal_restored();

    let normal = FixtureWorkspace::new();
    let mut session = PtySession::spawn("normal", normal.path());
    // Each tab must show its starting state before its running state. The
    // two tabs turn within milliseconds of each other, so one read can carry
    // both changes: order is checked on the record of every screen the
    // session showed, never on what is still visible when a wait begins.
    let first_starting = session.wait_for_or_panic("first ◌");
    session.wait_after_or_panic("first ●", first_starting);
    let second_starting = session.wait_for_or_panic("second ◌");
    session.wait_after_or_panic("second ●", second_starting);
    session.wait_for_or_panic("first-output");
    let before_switch = session.screens.mark();
    session.send_key(b"\x1b[C");
    session.wait_after_or_panic("second-output", before_switch);
    session.send_key(b"\x03");
    session.finish_successfully();
    wait_for_pid_to_exit(&normal.path().join("first.pid"));
    wait_for_pid_to_exit(&normal.path().join("second.pid"));
    session.assert_terminal_restored();

    let failed = FixtureWorkspace::new();
    let mut unrelated = FixtureChild::spawn("sleep", "30");
    let mut session = PtySession::spawn("partial-failure", failed.path());
    session.wait_for_or_panic("broken ✕");
    session.finish_successfully();
    wait_for_pid_to_exit(&failed.path().join("first.pid"));
    wait_for_pid_to_exit(&failed.path().join("descendant.pid"));
    assert!(
        unrelated.is_running(),
        "startup failure touched an unrelated child"
    );
    session.assert_terminal_restored();

    let controlled = FixtureWorkspace::new();
    let mut session = PtySession::spawn("controlled-stop-after-failure", controlled.path());
    session.wait_for_or_panic("first-output");
    std::thread::sleep(Duration::from_millis(200));
    fs::write(controlled.path().join("stop.requested"), "stop").expect("request owner stop");
    session.finish_successfully();
    assert!(controlled.path().join("before-shutdown").exists());
    assert!(controlled.path().join("after-shutdown").exists());
    wait_for_pid_to_exit(&controlled.path().join("first.pid"));
    session.assert_terminal_restored();

    // A suite that passed before the operator stopped the session keeps its
    // pass; the suite the stop ended is a stop, never a pass.
    let stopped_after_pass = FixtureWorkspace::new();
    let mut session = PtySession::spawn("controlled-stop-after-pass", stopped_after_pass.path());
    session.wait_for_or_panic("slow ●");
    wait_for_path(&stopped_after_pass.path().join("fast.done"));
    fs::write(stopped_after_pass.path().join("stop.requested"), "stop")
        .expect("request owner stop after a pass");
    session.finish_successfully();
    session.assert_terminal_restored();

    let empty = FixtureWorkspace::new();
    let mut session = PtySession::spawn("empty", empty.path());
    session.finish_successfully();
    session.assert_terminal_untouched();
}

fn run_child_case(case: &str, root: &Path) {
    match case {
        "delayed-cancel" => {
            let processes = vec![
                fixture_process("first", &root.join("first.pid"), "first-output", root, 0),
                fixture_process(
                    "later",
                    &root.join("later.pid"),
                    "later-output",
                    root,
                    30_000,
                ),
            ];
            super::run_multiprocess_tui(
                root.to_path_buf(),
                processes,
                Vec::new(),
                MultiProcessTuiOptions::default(),
            )
            .unwrap_or_else(|error| panic!("cancelled managed session: {error}"));
        }
        "before-delay-cancel" => {
            let processes = vec![fixture_process(
                "first",
                &root.join("first.pid"),
                "first-output",
                root,
                30_000,
            )];
            let outcome = super::run_multiprocess_tui(
                root.to_path_buf(),
                processes,
                Vec::new(),
                MultiProcessTuiOptions::default(),
            )
            .unwrap_or_else(|error| panic!("cancelled before first child starts: {error}"));
            // The child never started, so the session records no result for
            // it: a stop before an attempt is not a failure and not a pass.
            assert!(outcome.stopped_by_user);
            assert_eq!(
                outcome.entries,
                vec![super::SessionEntry {
                    name: "first".to_owned(),
                    state: super::SessionEntryState::NotStarted,
                }],
                "a cancelled attempt that never started is not started"
            );
        }
        "normal" => {
            let processes = vec![
                fixture_process("first", &root.join("first.pid"), "first-output", root, 0),
                fixture_process("second", &root.join("second.pid"), "second-output", root, 0),
            ];
            super::run_multiprocess_tui(
                root.to_path_buf(),
                processes,
                Vec::new(),
                MultiProcessTuiOptions::default(),
            )
            .unwrap_or_else(|error| panic!("normal managed session: {error}"));
        }
        "partial-failure" => {
            let first = ProcessSpec {
                name: "first".to_owned(),
                run: format!(
                    "printf '%s\\n' $$ > {}; sleep 30 & printf '%s\\n' $! > {}; wait",
                    shell_quote(&root.join("first.pid")),
                    shell_quote(&root.join("descendant.pid")),
                ),
                cwd: root.to_path_buf(),
                start_after_ms: 0,
                shutdown_on_exit: false,
                pty: false,
                env: Default::default(),
            };
            let processes = vec![
                first,
                ProcessSpec {
                    name: "broken".to_owned(),
                    run: "true".to_owned(),
                    cwd: root.join("missing-cwd"),
                    start_after_ms: 1_000,
                    shutdown_on_exit: false,
                    pty: false,
                    env: Default::default(),
                },
            ];
            assert!(matches!(
                super::run_multiprocess_tui(
                    root.to_path_buf(),
                    processes,
                    Vec::new(),
                    MultiProcessTuiOptions::default(),
                ),
                Err(super::MultiProcessTuiError::Process(
                    ProcessManagerError::Spawn { .. }
                ))
            ));
        }
        "controlled-stop-after-failure" => {
            let mut failed =
                fixture_process("failed", &root.join("failed.pid"), "failed-output", root, 0);
            failed.run = "exit 7".to_owned();
            let processes = vec![
                fixture_process("first", &root.join("first.pid"), "first-output", root, 0),
                failed,
            ];
            let poll = |_: &dyn super::SessionProcesses| Ok(root.join("stop.requested").exists());
            let before = |_: &dyn super::SessionProcesses| {
                fs::write(root.join("before-shutdown"), "owned group cleanup")
                    .map_err(|error| error.to_string())
            };
            let after = |_: &dyn super::SessionProcesses| {
                assert!(root.join("before-shutdown").exists());
                fs::write(root.join("after-shutdown"), "host children ended")
                    .map_err(|error| error.to_string())
            };
            let control = super::MultiProcessTuiControl {
                poll: &poll,
                before_shutdown: &before,
                after_shutdown: &after,
            };
            let outcome = super::run_multiprocess_tui_with_control(
                root.to_path_buf(),
                processes,
                Vec::new(),
                MultiProcessTuiOptions::default(),
                Some(&control),
            )
            .expect("controlled TUI stop");
            assert!(outcome.stopped_by_user);
            assert!(
                outcome.entries.contains(&super::SessionEntry {
                    name: "failed".to_owned(),
                    state: super::SessionEntryState::Failed {
                        detail: "exit=7".to_owned(),
                        exit: Some(7),
                    },
                }),
                "a failed entry keeps its own exit: {:?}",
                outcome.entries
            );
            assert!(
                outcome.entries.iter().any(|entry| entry.name == "first"
                    && matches!(entry.state, super::SessionEntryState::Stopped { .. })),
                "a stopped entry is a stop, never a pass: {:?}",
                outcome.entries
            );
        }
        "controlled-stop-after-pass" => {
            let fast = ProcessSpec {
                name: "fast".to_owned(),
                run: format!("touch {}; exit 0", shell_quote(&root.join("fast.done"))),
                cwd: root.to_path_buf(),
                start_after_ms: 0,
                shutdown_on_exit: false,
                pty: false,
                env: Default::default(),
            };
            let slow = fixture_process("slow", &root.join("slow.pid"), "slow-output", root, 0);
            let poll = |_: &dyn super::SessionProcesses| Ok(root.join("stop.requested").exists());
            let none = |_: &dyn super::SessionProcesses| Ok(());
            let control = super::MultiProcessTuiControl {
                poll: &poll,
                before_shutdown: &none,
                after_shutdown: &none,
            };
            let outcome = super::run_multiprocess_tui_with_control(
                root.to_path_buf(),
                vec![fast, slow],
                Vec::new(),
                MultiProcessTuiOptions::default(),
                Some(&control),
            )
            .expect("controlled TUI stop after a pass");
            assert!(outcome.stopped_by_user);
            assert_eq!(
                outcome
                    .entries
                    .iter()
                    .find(|entry| entry.name == "fast")
                    .map(|entry| &entry.state),
                Some(&super::SessionEntryState::Passed),
                "a suite that finished before the stop keeps its pass: {:?}",
                outcome.entries
            );
            assert!(
                outcome.entries.iter().any(|entry| entry.name == "slow"
                    && matches!(entry.state, super::SessionEntryState::Stopped { .. })),
                "the suite the stop ended is a stop, never a pass: {:?}",
                outcome.entries
            );
        }
        "empty" => assert!(matches!(
            super::run_multiprocess_tui(
                root.to_path_buf(),
                Vec::new(),
                Vec::new(),
                MultiProcessTuiOptions::default(),
            ),
            Err(super::MultiProcessTuiError::NoProcesses)
        )),
        other => panic!("unknown PTY fixture case {other}"),
    }
}

fn fixture_process(
    name: &str,
    pid_path: &Path,
    output: &str,
    root: &Path,
    start_after_ms: u64,
) -> ProcessSpec {
    let started_path = root.join(format!("{name}.started"));
    let run = format!(
        "printf '%s\\n' $$ > {}; touch {}; printf '{}\\n'; exec sleep 30",
        shell_quote(pid_path),
        shell_quote(&started_path),
        output
    );
    ProcessSpec {
        name: name.to_owned(),
        run,
        cwd: root.to_path_buf(),
        start_after_ms,
        shutdown_on_exit: false,
        pty: false,
        env: Default::default(),
    }
}

fn shell_quote(path: &Path) -> String {
    // Single quoting spelling lives in `effigy_core::shell::shell_quote`.
    core_shell_quote(&path.display().to_string())
}

struct PtySession {
    child: Child,
    master: fs::File,
    slave: fs::File,
    initial_modes: libc::tcflag_t,
    output: Vec<u8>,
    screens: ScreenRecord,
    cursor_query_answered: bool,
}

/// Every distinct screen a session has shown, oldest first. A screen is
/// recorded after each byte, so a state that a later byte in the same read
/// replaced is still in the record, and a query can start after a known point
/// in it.
struct ScreenRecord {
    parser: vt100::Parser,
    frames: Vec<String>,
}

impl ScreenRecord {
    fn new() -> Self {
        Self {
            parser: vt100::Parser::new(
                std::num::NonZeroU16::new(24).expect("PTY rows are non-zero"),
                std::num::NonZeroU16::new(100).expect("PTY cols are non-zero"),
                0,
            ),
            frames: Vec::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.parser.process(std::slice::from_ref(byte));
            let contents = self.parser.screen().contents();
            if self.frames.last() != Some(&contents) {
                self.frames.push(contents);
            }
        }
    }

    /// The position after everything recorded so far.
    fn mark(&self) -> usize {
        self.frames.len()
    }

    /// The first recorded screen at or after `from` that contains `needle`.
    fn first_with(&self, needle: &str, from: usize) -> Option<usize> {
        self.frames
            .iter()
            .enumerate()
            .skip(from)
            .find_map(|(at, frame)| frame.contains(needle).then_some(at))
    }
}

impl PtySession {
    fn spawn(case: &str, root: &Path) -> Self {
        let window = Winsize {
            ws_row: 24,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&window), None).expect("open private PTY");
        let master = fs::File::from(pty.master);
        let slave = fs::File::from(pty.slave);
        let initial_modes = terminal_modes(slave.as_raw_fd());
        let child_stdin = slave.try_clone().expect("clone PTY stdin");
        let child_stdout = slave.try_clone().expect("clone PTY stdout");
        let child_stderr = slave.try_clone().expect("clone PTY stderr");
        let child = Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                "multiprocess::startup_visibility::managed_tui_startup_visibility_production_pty",
                "--nocapture",
            ])
            .env(CASE_ENV, case)
            .env(ROOT_ENV, root)
            .stdin(Stdio::from(child_stdin))
            .stdout(Stdio::from(child_stdout))
            .stderr(Stdio::from(child_stderr))
            .spawn()
            .expect("spawn isolated TUI process");
        Self {
            child,
            master,
            slave,
            initial_modes,
            output: Vec::new(),
            screens: ScreenRecord::new(),
            cursor_query_answered: false,
        }
    }

    /// The position of the first recorded screen at or after `from` that
    /// shows `needle`, reading more output until one does. A timeout ends the
    /// session and returns nothing.
    fn wait_after(&mut self, needle: &str, from: usize) -> Option<usize> {
        let deadline = Instant::now() + WAIT_TIMEOUT;
        loop {
            if let Some(at) = self.screens.first_with(needle, from) {
                return Some(at);
            }
            if Instant::now() >= deadline {
                break;
            }
            self.read_chunk(Duration::from_millis(50));
            if self
                .child
                .try_wait()
                .expect("poll PTY test child")
                .is_some()
            {
                self.drain_after_exit();
                return self.screens.first_with(needle, from);
            }
        }
        self.send_key(b"\x03");
        self.finish_with_timeout_cleanup();
        None
    }

    fn wait_for_or_panic(&mut self, needle: &str) -> usize {
        self.wait_after_or_panic(needle, 0)
    }

    fn wait_after_or_panic(&mut self, needle: &str, from: usize) -> usize {
        match self.wait_after(needle, from) {
            Some(at) => at,
            None => panic!(
                "timed out waiting for {needle:?} after screen {from}; PTY output: {}",
                self.output_text(),
            ),
        }
    }

    fn send_key(&mut self, key: &[u8]) {
        self.master.write_all(key).expect("write PTY key");
        self.master.flush().expect("flush PTY key");
    }

    fn finish_successfully(&mut self) {
        let deadline = Instant::now() + WAIT_TIMEOUT;
        loop {
            self.read_chunk(Duration::from_millis(50));
            if let Some(status) = self.child.try_wait().expect("poll PTY test child") {
                self.drain_after_exit();
                assert!(status.success(), "PTY child failed: {}", self.output_text());
                return;
            }
            assert!(
                Instant::now() < deadline,
                "PTY child did not exit: {}",
                self.output_text()
            );
        }
    }

    fn finish_with_timeout_cleanup(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        self.drain_after_exit();
    }

    fn read_chunk(&mut self, timeout: Duration) {
        let mut poll_fd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let wait_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: poll receives one initialized descriptor record and a valid
        // count; its lifetime covers the call.
        let result = unsafe { libc::poll(&mut poll_fd, 1, wait_ms) };
        if result <= 0 || poll_fd.revents & libc::POLLIN == 0 {
            return;
        }
        let mut buffer = [0_u8; 4096];
        match self.master.read(&mut buffer) {
            Ok(read) => {
                self.output.extend_from_slice(&buffer[..read]);
                self.screens.feed(&buffer[..read]);
                if !self.cursor_query_answered
                    && self.output.windows(4).any(|window| window == b"\x1b[6n")
                {
                    self.master
                        .write_all(b"\x1b[1;1R")
                        .expect("answer PTY cursor position query");
                    self.cursor_query_answered = true;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) if error.raw_os_error() == Some(libc::EIO) => {}
            Err(error) => panic!("read PTY output: {error}"),
        }
    }

    fn drain_after_exit(&mut self) {
        for _ in 0..4 {
            self.read_chunk(Duration::from_millis(25));
        }
    }

    fn output_text(&self) -> String {
        String::from_utf8_lossy(&self.output).into_owned()
    }

    fn assert_terminal_restored(&self) {
        assert!(
            self.output_text().contains("\u{1b}[?1049h"),
            "TUI did not enter the alternate screen"
        );
        assert!(
            self.output_text().contains("\u{1b}[?1049l"),
            "TUI did not leave the alternate screen"
        );
        assert_eq!(terminal_modes(self.slave.as_raw_fd()), self.initial_modes);
    }

    fn assert_terminal_untouched(&self) {
        assert!(!self.output_text().contains("\u{1b}[?1049h"));
        assert!(!self.output_text().contains("\u{1b}[?1049l"));
        assert_eq!(terminal_modes(self.slave.as_raw_fd()), self.initial_modes);
    }
}

impl Drop for PtySession {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct FixtureChild(Child);

impl FixtureChild {
    fn spawn(program: &str, argument: &str) -> Self {
        Self(
            Command::new(program)
                .arg(argument)
                .spawn()
                .expect("spawn unrelated private child"),
        )
    }

    fn is_running(&mut self) -> bool {
        self.0
            .try_wait()
            .expect("check unrelated private child")
            .is_none()
    }
}

struct FixtureWorkspace(TempDir);

impl FixtureWorkspace {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("create fresh private fixture directory"))
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for FixtureWorkspace {
    fn drop(&mut self) {
        let Ok(entries) = fs::read_dir(self.path()) else {
            return;
        };
        for entry in entries.flatten() {
            let pid_path = entry.path();
            if !pid_path
                .extension()
                .is_some_and(|extension| extension == "pid")
            {
                continue;
            }
            let Ok(contents) = fs::read_to_string(pid_path) else {
                continue;
            };
            let Ok(pid) = contents.trim().parse::<i32>() else {
                continue;
            };
            // SAFETY: this is an exact PID recorded by a process launched by
            // the private fixture command above.
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

impl Drop for FixtureChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn terminal_modes(fd: i32) -> libc::tcflag_t {
    let mut state = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: tcgetattr initializes the provided termios on success.
    let result = unsafe { libc::tcgetattr(fd, state.as_mut_ptr()) };
    assert_eq!(result, 0, "read PTY terminal attributes");
    // SAFETY: the successful tcgetattr call initialized state.
    unsafe { state.assume_init() }.c_lflag & MODE_MASK
}

fn wait_for_path(path: &Path) {
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while Instant::now() < deadline {
        if path.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {}", path.display());
}

fn wait_for_pid_to_exit(pid_path: &Path) {
    let pid = read_pid(pid_path);
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && process_exists(pid) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !process_exists(pid),
        "owned fixture child {pid} was not reaped"
    );
    let _ = fs::remove_file(pid_path);
}

fn read_pid(path: &Path) -> i32 {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read recorded child PID {}: {error}", path.display()))
        .trim()
        .parse()
        .expect("parse recorded child PID")
}

fn process_exists(pid: i32) -> bool {
    // SAFETY: signal zero probes only the exact PID recorded by this fixture.
    unsafe { libc::kill(pid, 0) == 0 }
}
