//! The task engine against the real binary (contract 052 §5.7 proof, §10.1).
//!
//! Kill matrix: a plain task that leaves a background grandchild in its
//! group, with its Effigy owner sent INT, TERM, HUP or KILL. Nothing the task
//! started survives, and status stops reporting the run live, never
//! `running` or a previous outcome. Reclaim race: two waiters and a sentinel
//! race for a SIGKILLed holder's gate; runs never overlap and every durable
//! run is accounted for.
//!
//! Two run classes meet here, and each case proves its own (contract 052,
//! `effigy.tasks-status.v3`):
//!
//! - a plain foreground tree holds a verified gate while it lives. After
//!   release, task status shows no current run or durable history. Run status
//!   shows the owner's cancellation and signal, or the surviving sentinel's
//!   interrupted or unknown cleanup evidence after owner death (contract 052).
//! - a declared `durable = true` tree keeps the checkout journal, so its proof
//!   is the closed row: `cancelled` for a signalled owner and `interrupted`
//!   for one whose sentinel had to settle it.

#![cfg(unix)]

use effigy_test_support::process::{FixtureCommandExt, OwnedChild as Child};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[path = "support/sentinel.rs"]
mod sentinel;
use sentinel::Sentinels;

const TASK: &str = r#"[tasks.hold]
run = "sleep 300 & echo $! > grandchild.pid; echo $$ > leader.pid; wait"

[tasks.serial]
durable = true
run = "echo start >> runs.log; if [ \"${EFFIGY_FIXTURE_HOLD_SERIAL:-0}\" = 1 ]; then echo ready > holder.ready; while :; do sleep 1; done; fi; sleep 1; echo end >> runs.log"
"#;

/// Cargo doc/check invocations can relink the shared target while this matrix
/// is running. Hold the exact candidate bytes in a private, immutable fixture
/// image so ordinary cases exercise custody, not repeated image replacement.
/// The explicit replacement test below still replaces its own executable.
fn matrix_binary() -> &'static Path {
    static IMAGE: OnceLock<PathBuf> = OnceLock::new();
    IMAGE.get_or_init(|| {
        let dir = effigy_test_support::Fixture::process_lifetime("effigy-kill-matrix-image-")
            .expect("private candidate image");
        let path = dir.as_path().join("effigy");
        copy_binary(Path::new(env!("CARGO_BIN_EXE_effigy")), &path);
        // Let the platform load this fresh image before starting a workload's
        // readiness deadline. No task or state mutation happens here.
        let version = Command::new(&path)
            .arg("--version")
            .env("HOME", dir.as_path())
            .output_owned()
            .expect("load candidate image");
        assert!(version.status.success(), "candidate load: {version:?}");
        path
    })
}

// Isolate the writable image descriptor from concurrent libtest forks. A child
// that inherited it could otherwise hold Linux's ETXTBSY past `fs::copy`.
fn copy_binary(source: &Path, target: &Path) {
    let copy = Command::new("/bin/cp")
        .args([source, target])
        .output_owned()
        .expect("copy binary");
    assert!(copy.status.success(), "copy binary: {copy:?}");
}

struct Fixture {
    _home: effigy_test_support::Fixture,
    home: PathBuf,
    _repo: effigy_test_support::Fixture,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = effigy_test_support::Fixture::short_home("ekm-").expect("home");
        let repo = effigy_test_support::Fixture::workspace("effigy-kill-matrix-repo-")
            .expect("external task fixture");
        fs::write(repo.path().join("effigy.toml"), TASK).expect("manifest");
        Self {
            home: fs::canonicalize(home.path()).expect("home path"),
            _home: home,
            repo: fs::canonicalize(repo.path()).expect("repo path"),
            _repo: repo,
        }
    }

    fn effigy(&self, args: &[&str]) -> Command {
        let mut command = Command::new(matrix_binary());
        command
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env_remove("EFFIGY_MANAGED_RUN_TOKEN")
            .env_remove("EFFIGY_CUSTODY_NONCE")
            .env_remove("EFFIGY_LOCK_WAIT_MS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn status(&self, task: &str) -> serde_json::Value {
        let output = self
            .effigy(&["tasks", "status", task, "--json"])
            .output_owned()
            .expect("status");
        let text = String::from_utf8_lossy(&output.stdout);
        let value: serde_json::Value = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("status json ({error}): {text}"));
        value.get("result").cloned().unwrap_or(value)
    }

    fn read_sequence_pid(&self, name: &str, owner: &mut Child, cell: &str) -> i32 {
        let started = Instant::now();
        loop {
            if let Some(pid) = fs::read_to_string(self.repo.join(name))
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            let exit = owner.try_wait().expect("fixture owner status");
            if exit.is_some() || started.elapsed() >= Duration::from_secs(20) {
                if exit.is_none() {
                    // Our recorded direct child; its sentinel settles its effects.
                    owner.kill().expect("stop stalled fixture owner");
                    owner.wait().expect("reap stalled fixture owner");
                }
                let mut stdout = String::new();
                let mut stderr = String::new();
                owner
                    .stdout
                    .take()
                    .unwrap()
                    .read_to_string(&mut stdout)
                    .unwrap();
                owner
                    .stderr
                    .take()
                    .unwrap()
                    .read_to_string(&mut stderr)
                    .unwrap();
                panic!("{cell}: {name} missing, exit={exit:?}, stdout={stdout}, stderr={stderr}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn read_pid(&self, name: &str, timeout: Duration) -> i32 {
        let path = self.repo.join(name);
        let started = Instant::now();
        loop {
            if let Some(pid) = fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
            {
                return pid;
            }
            assert!(started.elapsed() < timeout, "{name} was not written");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only probes the pid.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn wait_gone(pid: i32, timeout: Duration) -> bool {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    !alive(pid)
}

fn wait_exit(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let started = Instant::now();
    while started.elapsed() < timeout {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

fn wait_state(
    fixture: &Fixture,
    task: &str,
    wanted: &[&str],
    timeout: Duration,
) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let status = fixture.status(task);
        if status["state"]
            .as_str()
            .is_some_and(|state| wanted.contains(&state))
        {
            return status;
        }
        assert!(
            started.elapsed() < timeout,
            "`{task}` never reached {wanted:?}: {status}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Task status has no current foreground run after the gate is released.
/// Its terminal record is available separately through run status.
fn wait_foreground_settled(fixture: &Fixture, task: &str, timeout: Duration) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let status = fixture.status(task);
        if status["state"].as_str() == Some("not-recorded") && status["current"].is_null() {
            return status;
        }
        assert!(
            started.elapsed() < timeout,
            "`{task}` never released its foreground gate: {status}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// One `run status` readback of the exact run, as the CLI renders it.
fn run_status(fixture: &Fixture, run_id: &str, cell: &str) -> (bool, serde_json::Value, String) {
    let output = fixture
        .effigy(&["run", "status", run_id, "--json"])
        .output_owned()
        .expect("run status");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{cell}: run status ({error}): {text}"));
    (output.status.success(), envelope, text)
}

/// An owner-death row is the settling sentinel's own evidence, so it may state
/// only what that guard still proved (contract 052, effigy#986): a non-success
/// outcome with the custody it actually closed, and no exit code, signal or
/// process identity to signal, reclaim or replay from.
fn assert_honest_owner_death_record(run: &serde_json::Value, cell: &str) {
    assert_eq!(
        run["evidence_source"], "foreground-terminal-record.v1",
        "{cell}: only the sentinel's terminal record can exist here: {run}"
    );
    let state = run["state"].as_str().unwrap_or_default();
    assert!(
        matches!(state, "interrupted" | "unknown"),
        "{cell}: an owner death is never a result: {run}"
    );
    assert_eq!(
        run["cleanup"],
        if state == "interrupted" {
            "complete"
        } else {
            "incomplete"
        },
        "{cell}: the outcome names the custody the guard proved: {run}"
    );
    assert!(
        run["exit_code"].is_null(),
        "{cell}: no exit code was observed: {run}"
    );
    assert!(
        run["signal"].is_null(),
        "{cell}: no signal was recorded: {run}"
    );
    assert!(
        run["pid"].is_null(),
        "{cell}: the record carries no process identity: {run}"
    );
}

/// The owner writes its settled result before it exits.
fn assert_owner_cancellation_record(fixture: &Fixture, run_id: &str, signal: i32, cell: &str) {
    let (success, envelope, text) = run_status(fixture, run_id, cell);
    assert!(success, "{cell}: run status: {text}");
    let run = &envelope["result"]["run"];
    assert_eq!(run["run_id"], run_id, "{cell}: {run}");
    assert_eq!(
        run["evidence_source"], "foreground-terminal-record.v1",
        "{cell}: {run}"
    );
    assert_eq!(run["state"], "cancelled", "{cell}: {run}");
    assert_eq!(run["signal"], signal, "{cell}: {run}");
    assert_eq!(run["cleanup"], "complete", "{cell}: {run}");
    assert!(run["exit_code"].is_null(), "{cell}: {run}");
    assert!(run["pid"].is_null(), "{cell}: {run}");
}

/// A SIGKILLed owner cannot settle, so its sentinel must take the settlement
/// over and record the honest row. The record follows the gate release, so a
/// read during that window may still see no record or unverifiable custody:
/// both are bounded waits here, never absence.
fn assert_owner_death_record(fixture: &Fixture, run_id: &str, cell: &str) {
    let started = Instant::now();
    let timeout = effigy_test_support::load_scaled_guard(Duration::from_secs(20));
    loop {
        let (success, envelope, text) = run_status(fixture, run_id, cell);
        if success {
            let run = &envelope["result"]["run"];
            assert_eq!(run["run_id"], run_id, "{cell}: {run}");
            assert_honest_owner_death_record(run, cell);
            return;
        }
        assert!(
            started.elapsed() < timeout,
            "{cell}: the sentinel never recorded its owner-death row (last: {text})"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Foreground runs intentionally have no persisted live row. Prime and verify
/// their terminal-record store before the owner-death case, so the sentinel
/// does not have to create the checkout journal and schema while settling the
/// killed run under CI load.
fn prime_foreground_terminal_store(fixture: &Fixture, cell: &str) {
    let primed = fixture
        .effigy(&["prime"])
        .output_owned()
        .expect("prime run");
    assert!(
        primed.status.success(),
        "{cell}: prime run failed: {primed:?}"
    );

    let output = fixture
        .effigy(&["runs", "--json"])
        .output_owned()
        .expect("list primed terminal records");
    assert!(
        output.status.success(),
        "{cell}: list runs failed: {output:?}"
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let envelope: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("{cell}: runs JSON ({error}): {text}"));
    let listing = envelope.get("result").unwrap_or(&envelope);
    let prime = listing["runs"]
        .as_array()
        .and_then(|runs| {
            runs.iter().find(|run| {
                run["task"] == "prime"
                    && run["state"] == "succeeded"
                    && run["evidence_source"] == "foreground-terminal-record.v1"
            })
        })
        .unwrap_or_else(|| panic!("{cell}: foreground terminal was not persisted: {listing}"));
    let run_id = prime["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{cell}: primed terminal has no run id: {prime}"));
    let (success, status, text) = run_status(fixture, run_id, cell);
    assert!(success, "{cell}: primed terminal is not readable: {text}");
    assert_eq!(
        status["result"]["run"]["evidence_source"], "foreground-terminal-record.v1",
        "{cell}: terminal record is the persisted evidence: {status}"
    );
}

/// Wait until a journaled task has `wanted` closed rows, then return its view.
/// A durable run commits its row before its successor's gate is released, so
/// a bounded wait here is the barrier, not a guess about settle speed.
fn wait_history_len(
    fixture: &Fixture,
    task: &str,
    wanted: usize,
    timeout: Duration,
) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let status = fixture.status(task);
        if status["history"]
            .as_array()
            .is_some_and(|history| history.len() >= wanted)
        {
            return status;
        }
        assert!(
            started.elapsed() < timeout,
            "`{task}` never recorded {wanted} runs: {status}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn kill_case(signal: i32) {
    let fixture = Fixture::new();
    let mut owner = fixture.effigy(&["hold"]).spawn_owned().expect("owner");
    let grandchild = fixture.read_pid("grandchild.pid", Duration::from_secs(15));
    let leader = fixture.read_pid("leader.pid", Duration::from_secs(15));
    // Ready/go barrier: the live gate names our owner, so its signal router and
    // admission already exist. A signal sent earlier could end the process by
    // signal before it could route a stop, which is not this case's subject.
    let live = wait_state(&fixture, "hold", &["running"], Duration::from_secs(10));
    assert_eq!(
        live["current"]["pid"].as_u64(),
        Some(u64::from(owner.id())),
        "the live run names its owner: {live}"
    );
    let run_id = live["current"]["run_id"]
        .as_str()
        .expect("live run id")
        .to_owned();
    let _sentinels = Sentinels::for_owner(owner.id(), Duration::from_secs(10));

    // SAFETY: our own direct child.
    assert_eq!(unsafe { libc::kill(owner.id() as i32, signal) }, 0);
    let exit = wait_exit(&mut owner, Duration::from_secs(30)).expect("owner exits");
    assert_eq!(
        exit.code(),
        (signal != libc::SIGKILL).then(|| 128 + signal),
        "only a routed signal exits 128+n; KILL ends the owner: {exit:?}"
    );

    assert!(
        wait_gone(leader, Duration::from_secs(20)),
        "task shell {leader} survived signal {signal}"
    );
    assert!(
        wait_gone(grandchild, Duration::from_secs(20)),
        "background grandchild {grandchild} survived signal {signal}"
    );

    let settled = wait_foreground_settled(&fixture, "hold", Duration::from_secs(40));
    assert!(
        settled["latest"].is_null(),
        "a foreground completion keeps no history: {settled}"
    );
    let cell = format!("signal={signal}");
    if signal == libc::SIGKILL {
        assert_owner_death_record(&fixture, &run_id, &cell);
    } else {
        assert_owner_cancellation_record(&fixture, &run_id, signal, &cell);
    }
}

#[test]
fn task_engine_kill_matrix_int_leaves_no_orphans_and_releases_the_gate() {
    kill_case(libc::SIGINT);
}

#[test]
fn task_engine_kill_matrix_term_leaves_no_orphans_and_releases_the_gate() {
    kill_case(libc::SIGTERM);
}

#[test]
fn task_engine_kill_matrix_hup_leaves_no_orphans_and_releases_the_gate() {
    kill_case(libc::SIGHUP);
}

/// The owner cannot settle; its sentinel does, releases the gate and records
/// one honest interrupted owner-death row: never the dead run live, never a
/// success (effigy#986).
#[test]
fn task_engine_kill_matrix_kill_is_settled_by_the_sentinel() {
    kill_case(libc::SIGKILL);
}

/// A SIGKILLed holder's gate is raced by two waiting successors and its
/// sentinel. Exactly one holder runs at a time: the runs log alternates
/// start/end, and every durable run is accounted for in status history. The
/// fixture declares `durable = true` because only a journaled run keeps the
/// history this case proves; a plain foreground run retains none.
#[test]
fn task_engine_reclaim_race_after_holder_kill_never_overlaps_runs() {
    let fixture = Fixture::new();
    let mut holder = fixture
        .effigy(&["serial"])
        .env("EFFIGY_FIXTURE_HOLD_SERIAL", "1")
        .spawn_owned()
        .expect("holder");
    let log = fixture.repo.join("runs.log");
    let started = Instant::now();
    while !fixture.repo.join("holder.ready").exists() {
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "holder never started"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let _sentinels = Sentinels::for_owner(holder.id(), Duration::from_secs(10));
    let mut waiters = (0..2)
        .map(|_| {
            fixture
                .effigy(&["--lock-wait-ms", "30000", "serial"])
                .spawn_owned()
                .expect("waiter")
        })
        .collect::<Vec<_>>();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["start"]
    );
    assert!(
        holder.try_wait().unwrap().is_none(),
        "first holder remains at its barrier"
    );
    // SAFETY: our own direct child, still held at the explicit barrier.
    assert_eq!(unsafe { libc::kill(holder.id() as i32, libc::SIGKILL) }, 0);
    let _ = holder.wait();

    for waiter in &mut waiters {
        let status = wait_exit(waiter, Duration::from_secs(60)).expect("waiter exits");
        assert!(status.success(), "waiter failed: {status:?}");
    }

    let lines = fs::read_to_string(&log).expect("runs log");
    let lines = lines.lines().collect::<Vec<_>>();
    // The killed holder started and never ended; its group was stopped
    // before either successor was admitted, so nothing interleaves.
    assert_eq!(lines.first(), Some(&"start"), "{lines:?}");
    let successors = &lines[1..];
    assert_eq!(
        successors,
        ["start", "end", "start", "end"],
        "runs overlapped: {lines:?}"
    );

    let status = wait_history_len(&fixture, "serial", 3, Duration::from_secs(40));
    let history = status["history"].as_array().expect("history");
    let states = history
        .iter()
        .map(|run| run["state"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(states.len(), 3, "{status}");
    assert_eq!(states[0], "succeeded");
    assert_eq!(states[1], "succeeded");
    assert_eq!(
        states[2], "interrupted",
        "the killed run is settled, not lost"
    );
}

/// Equivalent spellings from two processes share one gate.
#[test]
fn task_engine_equivalent_spellings_from_two_processes_serialize() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.repo.join("apps/api")).expect("catalog dir");
    fs::write(
        fixture.repo.join("effigy.toml"),
        format!("[catalog.members]\napi = \"apps/api\"\n\n{TASK}"),
    )
    .expect("root manifest");
    fs::write(
        fixture.repo.join("apps/api/effigy.toml"),
        "[catalog]\nalias = \"api\"\n\n[tasks.hold]\nrun = \"sleep 5\"\n",
    )
    .expect("catalog manifest");
    let mut first = fixture.effigy(&["api/hold"]).spawn_owned().expect("first");
    let started = Instant::now();
    loop {
        let output = fixture
            .effigy(&["tasks", "status", "api/hold", "--json"])
            .output_owned()
            .expect("status");
        if String::from_utf8_lossy(&output.stdout).contains("\"running\"") {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "first never ran"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _sentinels = Sentinels::for_owner(first.id(), Duration::from_secs(10));
    let second = fixture
        .effigy(&["hold"])
        .current_dir(fixture.repo.join("apps/api"))
        .output_owned()
        .expect("second spelling");
    assert!(!second.status.success(), "the second spelling must not run");
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains("already running"), "{stderr}");
    assert!(stderr.contains(&format!("pid {}", first.id())), "{stderr}");
    let _ = first.kill();
    let _ = first.wait();
}

/// A sequence whose step rebuilds the running binary (as `cargo run` of
/// Effigy inside Effigy does) still starts its later runs: helpers exec
/// whatever binary the path names, and the handshake protocol matches.
#[test]
fn task_engine_runs_after_the_running_binary_is_replaced_on_disk() {
    let fixture = Fixture::new();
    let bin = fixture.home.join("bin");
    fs::create_dir_all(&bin).expect("bin dir");
    let copy = bin.join("effigy");
    copy_binary(matrix_binary(), &copy);
    fs::write(
        fixture.repo.join("effigy.toml"),
        r#"[tasks.rebuild]
durable = true
run = [
  { run = "cp \"$EFFIGY_UNDER_TEST\" \"$EFFIGY_UNDER_TEST.new\" && mv \"$EFFIGY_UNDER_TEST.new\" \"$EFFIGY_UNDER_TEST\"" },
  { task = "after" },
]

[tasks.after]
run = "echo after >> runs.log"
"#,
    )
    .expect("manifest");
    let output = Command::new(&copy)
        .arg("rebuild")
        .current_dir(&fixture.repo)
        .env("HOME", &fixture.home)
        .env("EFFIGY_UNDER_TEST", &copy)
        .env_remove("EFFIGY_MANAGED_RUN_TOKEN")
        .env_remove("EFFIGY_CUSTODY_NONCE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("run rebuild");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(fixture.repo.join("runs.log")).expect("runs log"),
        "after\n"
    );
    let leftovers = fs::read_dir(fixture.repo.join(".effigy/state"))
        .expect("state root")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("helper-"))
        .count();
    assert_eq!(leftovers, 0, "helper logs are removed after use");
}

/// One sequence cell: owned leader + grandchild, no later step, foreground
/// gate released. The owner records routed cancellation. After SIGKILL the
/// surviving sentinel records owner loss.
fn sequence_signal_cell(step: usize, signal: i32, json: bool) {
    let fixture = Fixture::new();
    let steps = (0..3)
        .map(|index| {
            let command = if index == step {
                "sleep 300 & echo $! > grandchild.pid; echo $$ > leader.pid; wait".to_owned()
            } else {
                format!("echo {index} >> effects")
            };
            format!(
                "{{ id = 'step-{index}', run = {} }}",
                toml::Value::String(command)
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    fs::write(
        fixture.repo.join("effigy.toml"),
        format!("[tasks.prime]\nrun = 'true'\n\n[tasks.hold]\nrun = [{steps}]\n"),
    )
    .unwrap();
    let args = if json {
        vec!["--json", "hold"]
    } else {
        vec!["hold"]
    };
    let cell = format!("step={step}, signal={signal}, json={json}");
    eprintln!("sequence matrix {cell}");
    prime_foreground_terminal_store(&fixture, &cell);
    let mut owner = fixture.effigy(&args).spawn_owned().unwrap();
    let grandchild = fixture.read_sequence_pid("grandchild.pid", &mut owner, &cell);
    let leader = fixture.read_sequence_pid("leader.pid", &mut owner, &cell);
    // Ready/go barrier: the live gate names this owner, so the
    // signal below interrupts an admitted run whose router exists
    // instead of guessing that startup has finished.
    let live = wait_state(&fixture, "hold", &["running"], Duration::from_secs(15));
    assert_eq!(
        live["current"]["pid"].as_u64(),
        Some(u64::from(owner.id())),
        "{cell}: the live run names its owner: {live}"
    );
    let run_id = live["current"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{cell}: live run id: {live}"))
        .to_owned();
    let _sentinels = Sentinels::for_owner(owner.id(), Duration::from_secs(10));
    // SAFETY: our direct fixture child, never a pattern or foreign PID.
    assert_eq!(unsafe { libc::kill(owner.id() as i32, signal) }, 0);
    let exit = wait_exit(&mut owner, Duration::from_secs(40)).expect("sequence exits");
    let output = owner.wait_with_output().expect("drain owner output");
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            (exit.code(), exit.signal()),
            (
                (signal != libc::SIGKILL).then(|| 128 + signal),
                (signal == libc::SIGKILL).then_some(signal),
            ),
            "{cell}: {output:?}"
        );
    }
    if json && signal != libc::SIGKILL {
        let envelope: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("one cancellation envelope");
        assert_eq!(
            envelope["error"]["details"]["steps"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            envelope["error"]["details"]["failed_step"],
            format!("step-{step}")
        );
    }
    assert!(
        wait_gone(grandchild, Duration::from_secs(30)),
        "grandchild survived step {step}, signal {signal}, json={json}"
    );
    assert!(
        wait_gone(leader, Duration::from_secs(30)),
        "leader survived"
    );
    let settled = wait_foreground_settled(&fixture, "hold", Duration::from_secs(40));
    let effects = fs::read_to_string(fixture.repo.join("effects")).unwrap_or_default();
    assert_eq!(
        effects.lines().count(),
        step,
        "{cell}: later steps must not start: {settled}"
    );
    assert!(
        settled["history"].as_array().is_some_and(Vec::is_empty),
        "{cell}: a foreground completion keeps no history: {settled}"
    );
    if signal == libc::SIGKILL {
        assert_owner_death_record(&fixture, &run_id, &cell);
    } else {
        assert_owner_cancellation_record(&fixture, &run_id, signal, &cell);
    }
}

/// Each cell settles the whole tree: first and last step, INT and KILL, and
/// one JSON cell for the cancellation envelope. Text/JSON exit, effects, env
/// and nested-gate parity is `sequence_text_json_exit_effects_env_and_nested_gate_parity`.
/// Dedicated sequence TERM/HUP cells are the two tests below. The four
/// `kill_case` tests remain the plain-path receipts.
#[test]
fn sequence_signal_matrix_each_step_text_and_json_settles_the_entire_tree() {
    let cells = [
        (0usize, libc::SIGINT, false),
        (2, libc::SIGKILL, false),
        (1, libc::SIGINT, true),
    ];
    for (step, signal, json) in cells {
        sequence_signal_cell(step, signal, json);
    }
}

/// Dedicated sequence × TERM: first-step hold with a background grandchild.
/// Extra subprocess starts: one fixture owner, its leader, and that grandchild.
#[test]
fn sequence_signal_matrix_term_settles_owned_descendants_and_skips_later_steps() {
    sequence_signal_cell(0, libc::SIGTERM, false);
}

/// Dedicated sequence × HUP: first-step hold with a background grandchild.
/// Extra subprocess starts: one fixture owner, its leader, and that grandchild.
#[test]
fn sequence_signal_matrix_hup_settles_owned_descendants_and_skips_later_steps() {
    sequence_signal_cell(0, libc::SIGHUP, false);
}

/// Text and JSON agree on exit, effects, env and nested gates. The fixture
/// tree is declared durable because the nested step row this case reads
/// (`latest.steps[1].steps[0]`) is journal-only; plain foreground steps keep
/// no rows, and their `effects` file is the proof elsewhere in this file.
#[test]
fn sequence_text_json_exit_effects_env_and_nested_gate_parity() {
    for json in [false, true] {
        let fixture = Fixture::new();
        fs::write(
            fixture.repo.join("effigy.toml"),
            r#"
[tasks.hold]
durable = true
lock = "shared"
run = [
  { env = { SEQUENCE_VALUE = "from-step" } },
  { task = "child" },
  { id = "failed", run = "exit 7" },
  "touch should-not-exist",
]
[tasks.child]
lock = "shared"
run = "printf '%s' \"$SEQUENCE_VALUE\" > effects"
"#,
        )
        .unwrap();
        let args = if json {
            vec!["--json", "hold"]
        } else {
            vec!["hold"]
        };
        let output = fixture.effigy(&args).output_owned().unwrap();
        assert_eq!(output.status.code(), Some(7), "{output:?}");
        assert_eq!(
            fs::read_to_string(fixture.repo.join("effects")).unwrap(),
            "from-step"
        );
        assert!(!fixture.repo.join("should-not-exist").exists());
        if json {
            let envelope: serde_json::Value =
                serde_json::from_slice(&output.stdout).expect("one JSON envelope");
            let result = envelope
                .get("error")
                .and_then(|error| error.get("details"))
                .unwrap_or(&envelope);
            assert_eq!(result["exit_code"], 7);
            assert_eq!(result["failed_step"], "failed");
            assert_eq!(result["steps"][3]["state"], "not_started");
        }
        let status = fixture.status("hold");
        assert_eq!(
            status["latest"]["steps"][1]["steps"][0]["state"], "succeeded",
            "{status}"
        );
    }
}

#[test]
fn sequence_reference_cycles_fail_before_waiting_on_ancestor_gate() {
    let fixture = Fixture::new();
    fs::write(
        fixture.repo.join("effigy.toml"),
        "[tasks.hold]\nrun = [{task='child'}]\n[tasks.child]\nrun = [{task='hold'}]\n",
    )
    .unwrap();
    let mut child = fixture
        .effigy(&["--lock-wait-ms", "600000", "hold"])
        .spawn_owned()
        .unwrap();
    assert!(
        wait_exit(&mut child, Duration::from_secs(20)).is_some(),
        "recursive reference deadlocked"
    );
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("cyclic"),
        "{output:?}"
    );
}

#[test]
fn sequence_timeout_settles_descendants_before_skipping_remaining_steps() {
    for json in [false, true] {
        let fixture = Fixture::new();
        fs::write(
            fixture.repo.join("effigy.toml"),
            r#"[tasks.hold]
run = [{ task = "child", timeout_ms = 2000 }, "touch should-not-exist"]
[tasks.child]
run = "sleep 300 & echo $! > grandchild.pid; echo $$ > leader.pid; wait"
"#,
        )
        .unwrap();
        let args = if json {
            vec!["--json", "hold"]
        } else {
            vec!["hold"]
        };
        let mut owner = fixture.effigy(&args).spawn_owned().unwrap();
        let grandchild = fixture.read_pid("grandchild.pid", Duration::from_secs(20));
        let exit = wait_exit(&mut owner, Duration::from_secs(30)).unwrap();
        assert_eq!(exit.code(), Some(124));
        assert!(wait_gone(grandchild, Duration::from_secs(20)));
        assert!(!fixture.repo.join("should-not-exist").exists());
    }
}

#[test]
fn host_managed_setup_failure_records_child_and_parent_exit_and_skips_launch() {
    for json in [false, true] {
        let fixture = Fixture::new();
        fs::write(fixture.repo.join("effigy.toml"), r#"[tasks.dev]
mode = "tui"
concurrent = [{name = "api", setup = [{id = "prepare", run = "echo setup >> effects"}, {id = "failed", run = "exit 7"}], run = "touch should-not-exist", start = 1}]
"#).unwrap();
        let args = if json {
            vec!["--json", "dev", "--headless"]
        } else {
            vec!["dev", "--headless"]
        };
        let output = fixture.effigy(&args).output_owned().unwrap();
        assert_eq!(output.status.code(), Some(7), "{output:?}");
        assert_eq!(
            fs::read_to_string(fixture.repo.join("effects")).unwrap(),
            "setup\n"
        );
        assert!(!fixture.repo.join("should-not-exist").exists());
        let status = fixture.status("dev");
        assert_eq!(status["latest"]["exit_code"], 7, "{status}");
        assert_eq!(status["latest"]["steps"][1]["step"], "failed");
        assert_eq!(status["latest"]["steps"][1]["exit_code"], 7);
        assert_eq!(status["latest"]["steps"][1]["cleanup"], "complete");
    }
}
