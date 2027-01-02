//! Ctrl-C during `effigy test` stops every running suite and leaves nothing
//! behind. The run sits on a real terminal, with its own session and
//! controlling terminal, and Ctrl-C is the byte a keyboard sends: the terminal
//! driver, not the test, decides which processes receive the signal.

#![cfg(unix)]

use nix::pty::{openpty, Winsize};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SUITES: [&str; 3] = ["one", "two", "three"];

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only probes for the process.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn recorded_pids(repo: &Path) -> Option<Vec<i32>> {
    SUITES
        .iter()
        .map(|name| {
            fs::read_to_string(repo.join(format!("{name}.pid")))
                .ok()?
                .trim()
                .parse()
                .ok()
        })
        .collect()
}

#[test]
fn ctrl_c_on_a_terminal_stops_every_concurrent_suite_and_reports_them_cancelled() {
    let home = effigy_test_support::Fixture::short_home("test-interrupt-").expect("home");
    let repo = effigy_test_support::Fixture::workspace("effigy-test-interrupt-").expect("repo");
    let manifest = SUITES
        .iter()
        .map(|name| {
            format!("[test.suites.{name}]\nrun = \"echo $$ > {name}.pid; exec sleep 300\"\n")
        })
        .collect::<String>();
    fs::write(repo.path().join("effigy.toml"), manifest).expect("manifest");
    let tmp = repo.path().join("tmp");
    fs::create_dir(&tmp).expect("tmp dir");

    let window = Winsize {
        ws_row: 40,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = openpty(Some(&window), None).expect("open private PTY");
    let mut master = fs::File::from(pty.master);
    let slave = fs::File::from(pty.slave);
    let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
    command
        .arg("test")
        .current_dir(repo.path())
        .env("HOME", home.path())
        .env("NO_COLOR", "1")
        .env("TMPDIR", &tmp)
        .env_remove("CI")
        .env_remove("EFFIGY_TASK_CONCURRENCY")
        .env_remove("EFFIGY_ADMISSION_HOOK")
        .env_remove("EFFIGY_ADMITTED")
        .env_remove("EFFIGY_LOCK_WAIT_MS")
        .env_remove("EFFIGY_MANAGED_RUN_TOKEN")
        .env_remove("EFFIGY_CUSTODY_NONCE")
        .env_remove("EFFIGY_RUN_DEADLINE_MS")
        .stdin(Stdio::from(slave.try_clone().expect("stdin")))
        .stdout(Stdio::from(slave.try_clone().expect("stdout")))
        .stderr(Stdio::from(slave.try_clone().expect("stderr")));
    // SAFETY: only async-signal-safe calls run between fork and exec. The run
    // leads a session whose controlling terminal is the PTY, as a login shell's
    // job does.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().expect("spawn effigy test");
    drop(slave);
    let mut reader_master = master.try_clone().expect("clone PTY master");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut buffer = [0_u8; 4096];
        while let Ok(read) = reader_master.read(&mut buffer) {
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&buffer[..read]);
        }
        bytes
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    let pids = loop {
        if let Some(pids) = recorded_pids(repo.path()) {
            break pids;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("the suites never all started");
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    master.write_all(&[0x03]).expect("press Ctrl-C");
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll effigy") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            for pid in &pids {
                // SAFETY: each pid is a suite this test started.
                unsafe { libc::kill(*pid, libc::SIGKILL) };
            }
            panic!("effigy test kept running after Ctrl-C");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(master);
    let text = String::from_utf8_lossy(&reader.join().expect("PTY reader")).into_owned();

    for pid in pids {
        assert!(!alive(pid), "suite process {pid} survived Ctrl-C:\n{text}");
    }
    for name in SUITES {
        assert!(
            text.contains(&format!("/{name}: cancelled")),
            "{name} is cancelled, not failed:\n{text}"
        );
    }
    assert_eq!(status.code(), Some(130), "{text}");
}
