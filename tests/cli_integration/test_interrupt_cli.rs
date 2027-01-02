//! Ctrl-C during `effigy test` stops every running suite and leaves nothing
//! behind. The run sits on a real terminal, with its own session and
//! controlling terminal, and Ctrl-C is the byte a keyboard sends: the terminal
//! driver, not the test, decides which processes receive the signal.

#![cfg(unix)]

use crate::cli::{command, remove_env, NESTED_RUN_ENV};
use crate::process::{wait_for, OwnedPids};
use crate::terminal::{Terminal, TerminalMode};
use std::fs;
use std::path::Path;
use std::time::Duration;

const SUITES: [&str; 3] = ["one", "two", "three"];

fn recorded_pids(repo: &Path) -> Option<Vec<u32>> {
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

    let mut invocation = command(repo.path(), &["test"]);
    invocation
        .env("HOME", home.path())
        .env("NO_COLOR", "1")
        .env("TMPDIR", &tmp);
    remove_env(
        &mut invocation,
        &[
            "CI",
            "EFFIGY_TASK_CONCURRENCY",
            "EFFIGY_ADMISSION_HOOK",
            "EFFIGY_ADMITTED",
            "EFFIGY_RUN_DEADLINE_MS",
        ],
    );
    remove_env(&mut invocation, NESTED_RUN_ENV);
    let mut terminal = Terminal::spawn(invocation, TerminalMode::Controlling);
    let pids = wait_for(Duration::from_secs(60), || {
        let pids = recorded_pids(repo.path());
        assert!(
            pids.is_some() || terminal.try_wait().is_none(),
            "the suites never all started:\n{}",
            terminal.output()
        );
        pids
    })
    .unwrap_or_else(|| panic!("the suites never all started:\n{}", terminal.output()));
    let mut suites = OwnedPids::default();
    for &pid in &pids {
        suites.track(pid);
    }

    terminal.send(&[0x03]);
    let status = terminal.finish(Duration::from_secs(30));
    let text = terminal.output();

    for pid in pids {
        suites.assert_gone(pid, Duration::ZERO);
    }
    for name in SUITES {
        assert!(
            text.contains(&format!("/{name}: cancelled")),
            "{name} is cancelled, not failed:\n{text}"
        );
    }
    assert_eq!(status.code(), Some(130), "{text}");
}
