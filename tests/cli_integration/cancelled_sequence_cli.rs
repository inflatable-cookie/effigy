//! A `run`-array step stopped on purpose, through the real binary on a PTY
//! (effigy#1410): step progress lines only render on a terminal, so the
//! in-process tests cannot observe them. These run the built `effigy` with
//! its stderr on a pseudo-terminal and assert on the text an operator sees.

#![cfg(unix)]

use crate::cli::{command, remove_env, ADMISSION_ENV, NESTED_RUN_ENV};
use crate::terminal::{Terminal, TerminalMode};
use effigy_test_support::process::FixtureCommandExt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::time::Duration;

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

    fn host(&self) -> Command {
        let mut host = command(&self.repo, &["host"]);
        host.env("HOME", &self.home)
            .env("NO_COLOR", "1")
            .env("TMPDIR", &self.tmp);
        remove_env(
            &mut host,
            &["CI", "EFFIGY_TASK_CONCURRENCY", "EFFIGY_RUN_DEADLINE_MS"],
        );
        remove_env(&mut host, ADMISSION_ENV);
        remove_env(&mut host, NESTED_RUN_ENV);
        host
    }

    /// Runs `host` with stdout and stderr on a private PTY, so step lines
    /// render exactly as they do for an operator.
    fn run_host_on_pty(&self) -> (ExitStatus, String) {
        let mut terminal = Terminal::spawn(self.host(), TerminalMode::Stdio);
        let status = terminal.finish(Duration::from_secs(60));
        (status, terminal.output().into_owned())
    }

    /// Runs `host` with piped stdio: step lines stay silent, but a genuine
    /// failure retains its failed-step record.
    fn run_host_piped(&self) -> (ExitStatus, String) {
        let output = self.host().output_owned().expect("run effigy piped");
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
