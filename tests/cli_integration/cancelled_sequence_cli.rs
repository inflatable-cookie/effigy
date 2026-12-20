//! A `run`-array step stopped on purpose, through the real binary on a PTY
//! (effigy#1410): step progress lines only render on a terminal, so the
//! in-process tests cannot observe them. These run the built `effigy` with
//! its stderr on a pseudo-terminal and assert on the text an operator sees.

#![cfg(unix)]

use nix::fcntl::{fcntl, FcntlArg, OFlag};
use nix::pty::{openpty, Winsize};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Fixture {
    _home: effigy_test_support::Fixture,
    home: PathBuf,
    _repo: effigy_test_support::Fixture,
    repo: PathBuf,
    tmp: PathBuf,
}

impl Fixture {
    fn new(manifest: &str) -> Self {
        let home = effigy_test_support::Fixture::short_home("cancelled-seq-").expect("home");
        let repo =
            effigy_test_support::Fixture::workspace("effigy-cancelled-sequence-").expect("repo");
        fs::write(repo.path().join("effigy.toml"), manifest).expect("manifest");
        let tmp = repo.path().join("tmp");
        fs::create_dir(&tmp).expect("tmp dir");
        Self {
            home: home.path().to_path_buf(),
            _home: home,
            repo: repo.path().to_path_buf(),
            _repo: repo,
            tmp,
        }
    }

    /// Runs `host` with stdout and stderr on a private PTY, so step lines
    /// render exactly as they do for an operator. Returns the exit status
    /// and everything the terminal received.
    fn run_host_on_pty(&self) -> (ExitStatus, String) {
        let window = Winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&window), None).expect("open private PTY");
        let master = fs::File::from(pty.master);
        let slave = fs::File::from(pty.slave);
        let child_stdin = slave.try_clone().expect("clone PTY stdin");
        let child_stdout = slave.try_clone().expect("clone PTY stdout");
        let child_stderr = slave.try_clone().expect("clone PTY stderr");
        let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
        command
            .args(["host"])
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("NO_COLOR", "1")
            .env("TMPDIR", &self.tmp)
            .env_remove("CI")
            .env_remove("EFFIGY_TASK_CONCURRENCY")
            .env_remove("EFFIGY_ADMISSION_HOOK")
            .env_remove("EFFIGY_ADMISSION_HOOK_TIMEOUT_MS")
            .env_remove("EFFIGY_ADMITTED")
            .env_remove("EFFIGY_LOCK_WAIT_MS")
            .env_remove("EFFIGY_MANAGED_RUN_TOKEN")
            .env_remove("EFFIGY_CUSTODY_NONCE")
            .env_remove("EFFIGY_RUN_DEADLINE_MS")
            .stdin(Stdio::from(child_stdin))
            .stdout(Stdio::from(child_stdout))
            .stderr(Stdio::from(child_stderr));
        let mut child = command.spawn().expect("spawn effigy on the PTY");
        drop(slave);
        // The master reads without blocking, and the reader stops on request:
        // a leftover fd holder on the slave side must not hang the test at
        // EOF after the child has already exited.
        fcntl(&master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).expect("master nonblocking");
        let stop = Arc::new(AtomicBool::new(false));
        let mut reader_master = master.try_clone().expect("clone PTY master");
        let reader_stop = Arc::clone(&stop);
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                match reader_master.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => bytes.extend_from_slice(&buffer[..read]),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if reader_stop.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            bytes
        });
        let deadline = Instant::now() + Duration::from_secs(60);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll effigy") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                panic!("timed out waiting for effigy to exit on the PTY");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // Drain what the terminal still holds, briefly, then stop the reader.
        std::thread::sleep(Duration::from_millis(300));
        stop.store(true, Ordering::Relaxed);
        let output = reader.join().expect("PTY reader");
        (status, String::from_utf8_lossy(&output).into_owned())
    }

    /// Runs `host` with piped stdio: step lines stay silent, but a genuine
    /// failure retains its failed-step record (streaming output does not).
    fn run_host_piped(&self) -> (ExitStatus, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
        command
            .args(["host"])
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("NO_COLOR", "1")
            .env("TMPDIR", &self.tmp)
            .env_remove("CI")
            .env_remove("EFFIGY_TASK_CONCURRENCY")
            .env_remove("EFFIGY_ADMISSION_HOOK")
            .env_remove("EFFIGY_ADMISSION_HOOK_TIMEOUT_MS")
            .env_remove("EFFIGY_ADMITTED")
            .env_remove("EFFIGY_LOCK_WAIT_MS")
            .env_remove("EFFIGY_MANAGED_RUN_TOKEN")
            .env_remove("EFFIGY_CUSTODY_NONCE")
            .env_remove("EFFIGY_RUN_DEADLINE_MS")
            .stdin(Stdio::null());
        let output = command.output().expect("run effigy piped");
        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        (output.status, combined)
    }

    /// Every retained failed-step record under the run's TMPDIR.
    fn failed_step_records(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
            let Ok(entries) = fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("failed-step-"))
                {
                    found.push(path);
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.tmp, &mut found);
        found
    }

    fn effects(&self) -> String {
        fs::read_to_string(self.repo.join("effects")).unwrap_or_default()
    }
}

const SIGTERM_STEP: &str = r#"
[tasks.host]
scratch = false
run = ["printf first >> effects", "kill -TERM $$", "printf late >> effects"]
"#;

#[test]
fn a_sigterm_stopped_sequence_step_exits_143_without_a_failure_banner() {
    let fixture = Fixture::new(SIGTERM_STEP);
    let (status, output) = fixture.run_host_on_pty();
    assert_eq!(
        status.code(),
        Some(143),
        "the signal exit code is preserved:\n{output}"
    );
    assert!(
        !output.contains("failed with exit code 143"),
        "no false-alarm step failure line:\n{output}"
    );
    assert!(!output.contains("[error]"), "no failure banner:\n{output}");
    assert!(
        !output.contains("failed-step"),
        "no retained-record note:\n{output}"
    );
    assert!(
        fixture.failed_step_records().is_empty(),
        "no failed-step record was written: {:?}",
        fixture.failed_step_records()
    );
    assert_eq!(
        fixture.effects(),
        "first",
        "no step runs after the stopped one"
    );
}

#[test]
fn a_step_exiting_143_on_its_own_is_classified_the_same_way() {
    // Inherited classifier policy (task_engine `workload()`): a child exit of
    // 128+signal reads as that signal's cancellation, signalled or not.
    let fixture = Fixture::new(
        r#"
[tasks.host]
scratch = false
run = ["printf first >> effects", "exit 143"]
"#,
    );
    let (status, output) = fixture.run_host_on_pty();
    assert_eq!(status.code(), Some(143), "output:\n{output}");
    assert!(
        !output.contains("failed with exit code 143"),
        "no step failure line:\n{output}"
    );
    assert!(fixture.failed_step_records().is_empty());
}

#[test]
fn a_genuinely_failing_sequence_step_still_reports_its_failure_on_a_terminal() {
    // The contrast case: it proves the PTY really renders step lines, so the
    // absences above cannot pass vacuously.
    let fixture = Fixture::new(
        r#"
[tasks.host]
scratch = false
run = ["printf first >> effects", "printf boom >&2; exit 1"]
"#,
    );
    let (status, output) = fixture.run_host_on_pty();
    assert_eq!(status.code(), Some(1), "output:\n{output}");
    assert!(
        output.contains("failed with exit code 1"),
        "the step failure line renders:\n{output}"
    );
    assert!(
        output.contains("[error]"),
        "the failure banner renders:\n{output}"
    );
    // Streaming output keeps no failed-step record even for a genuine
    // failure; the piped cases below cover the record itself.
}

#[test]
fn a_sigterm_stopped_sequence_step_writes_no_failed_step_record_when_piped() {
    let fixture = Fixture::new(SIGTERM_STEP);
    let (status, output) = fixture.run_host_piped();
    assert_eq!(
        status.code(),
        Some(143),
        "the signal exit code is preserved:\n{output}"
    );
    assert!(!output.contains("[error]"), "no failure banner:\n{output}");
    assert!(
        !output.contains("failed-step"),
        "no retained-record note:\n{output}"
    );
    assert!(
        fixture.failed_step_records().is_empty(),
        "no failed-step record was written: {:?}",
        fixture.failed_step_records()
    );
    assert_eq!(fixture.effects(), "first");
}

#[test]
fn a_genuinely_failing_sequence_step_retains_its_record_when_piped() {
    // The contrast case for the record: piped (non-streaming) output retains
    // a genuine failure's record, so the absence above cannot pass vacuously.
    let fixture = Fixture::new(
        r#"
[tasks.host]
scratch = false
run = ["printf first >> effects", "printf boom >&2; exit 1"]
"#,
    );
    let (status, output) = fixture.run_host_piped();
    assert_eq!(status.code(), Some(1), "output:\n{output}");
    assert!(
        output.contains("[error]"),
        "the failure banner renders:\n{output}"
    );
    assert!(
        output.contains("failed-step"),
        "the retained record is named:\n{output}"
    );
    assert_eq!(
        fixture.failed_step_records().len(),
        1,
        "exactly one record was retained: {:?}",
        fixture.failed_step_records()
    );
}
