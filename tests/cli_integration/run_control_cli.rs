//! Generic heavy-task controls and run control against the real binary
//! (Q-006): the `EFFIGY_ADMISSION_HOOK` protocol, `--run-id` idempotency,
//! `run logs --follow`, `run stop`, and the retired host-run surfaces.
//! Every fixture has a private `HOME` and repository.

#![cfg(unix)]

use effigy_test_support::process::{FixtureCommandExt, OwnedChild};
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::sentinel::Sentinels;

use effigy_kernel::observe::Observed;

const MANIFEST: &str = r#"[tasks.heavy]
admission = "heavy"
run = "cat \"$HOOK_LOG\" > during.txt 2>/dev/null; printf '%s' \"$EFFIGY_ADMITTED\" > marker.txt; touch ran.txt"

[tasks.outer]
admission = "heavy"
run = "\"$EFFIGY_TEST_BIN\" inner"

[tasks.inner]
admission = "heavy"
run = "touch inner.txt"

[tasks.steps]
admission = "heavy"
run = [{ task = "inner" }, { task = "heavy" }]

[tasks.light]
run = "touch light.txt"

[tasks.durable]
durable = true
run = "touch durable.txt"

[tasks.report]
admission = "heavy"
run = "echo $$ > leader.pid; touch ran.txt"

[tasks.step1]
run = "echo $$ > step1.pid; touch step1.txt"

[tasks.step2]
run = "echo $$ > step2.pid; touch step2.txt"

[tasks.step3]
run = "echo $$ > step3.pid; touch step3.txt"

[tasks.chain]
admission = "heavy"
run = [{ task = "step1" }, { task = "step2" }, { task = "step3" }]

[tasks.qa]
run = "touch qa.txt"

[tasks.ci]
run = "touch ci.txt"

[tasks."ci:fresh"]
run = "touch ci-fresh.txt"

[tasks.slow]
run = "echo start >> runs.log; sleep 1; echo done"

[tasks.failing]
run = "echo start >> runs.log; echo out; echo err >&2; exit 4"

[tasks.hold]
run = "sleep 300 & echo $! > child.pid; wait"

[tasks.ticker]
run = "touch ticker-started.txt; for i in 1 2 3 4 5; do echo tick-$i; sleep 0.3; done; exit 2"

[tasks.chatty]
run = "touch chatty-started.txt; i=1; while [ $i -le 60 ]; do echo line-$i; echo eline-$i >&2; i=$((i+1)); sleep 0.02; done; while [ ! -f release.txt ]; do sleep 0.05; done"

[tasks.foreground-durable]
run = "\"$EFFIGY_TEST_BIN\" --run-id nested-durable nested"

[tasks.nested]
run = "touch nested.txt"

[tasks.nine-closed]
run = "exec 9>&-; \"$EFFIGY_TEST_BIN\" nested"

[tasks.nine-file]
run = "exec 9>/dev/null; \"$EFFIGY_TEST_BIN\" nested"

[tasks.nine-leaked]
run = "EFFIGY_PARENT_CAPABILITY=memory-v1:9:0000000000000000000000000000000000000000000000000000000000000000 \"$EFFIGY_TEST_BIN\" nested"

[tasks.sleepy-child]
run = "sleep 300 & echo $! > child.pid; echo $$ > leader.pid; wait"

[tasks.deadline-env]
run = "printf '%s' \"$EFFIGY_RUN_DEADLINE_MS\" > child-deadline.txt"

[tasks.stubborn]
admission = "heavy"
run = "trap '' TERM; echo $$ > leader.pid; sleep 300"

[tasks.owner-loss]
run = "sleep 300 & echo $! > child.pid; echo $$ > leader.pid; wait"
"#;

/// Admits, then holds its slot until Effigy stops it at the run's end.
const HOLD_HOOK: &str = r#"#!/bin/sh
echo "$EFFIGY_ADMISSION_REQUEST" >> "$HOOK_LOG"
trap 'echo released >> "$HOOK_LOG"; exit 0' TERM
echo "waiting for capacity, position 1" >&2
echo admit
while :; do sleep 0.1; done
"#;

struct Fixture {
    _home: effigy_test_support::Fixture,
    home: PathBuf,
    _repo: effigy_test_support::Fixture,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = effigy_test_support::Fixture::new("effigy-run-control-home-").expect("home");
        let repo = effigy_test_support::Fixture::new("effigy-run-control-repo-").expect("repo");
        fs::write(repo.path().join("effigy.toml"), MANIFEST).expect("manifest");
        Self {
            home: fs::canonicalize(home.path()).expect("home path"),
            _home: home,
            repo: fs::canonicalize(repo.path()).expect("repo path"),
            _repo: repo,
        }
    }

    /// A hook command. It runs through `sh <script>`, never by exec of the
    /// file just written: a sibling test's fork can still hold that file's
    /// write descriptor, and exec would wait on `ETXTBSY`. Replace the command
    /// shell so it cannot retain a second reader when the hook closes stdin.
    fn hook(&self, name: &str, body: &str) -> String {
        let path = self.repo.join(name);
        fs::write(&path, body).expect("hook");
        format!("exec /bin/sh '{}'", path.display())
    }

    fn effigy(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
        command
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("HOOK_LOG", self.repo.join("hook.log"))
            .env("EFFIGY_TEST_BIN", env!("CARGO_BIN_EXE_effigy"))
            .env_remove("EFFIGY_ADMISSION_HOOK")
            .env_remove("EFFIGY_ADMISSION_HOOK_TIMEOUT_MS")
            .env_remove("EFFIGY_ADMITTED")
            .env_remove("EFFIGY_MANAGED_RUN_TOKEN")
            .env_remove("EFFIGY_CUSTODY_NONCE")
            .env_remove("EFFIGY_LOCK_WAIT_MS")
            .env_remove("EFFIGY_RUN_DEADLINE_MS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.effigy(args)
            .output_owned()
            .expect("effigy runs and its helpers exit")
    }

    fn with_hook(&self, hook: &str, args: &[&str]) -> Output {
        self.effigy(args)
            .env("EFFIGY_ADMISSION_HOOK", hook)
            .output_owned()
            .expect("effigy runs and its helpers exit")
    }

    fn has_journal(&self) -> bool {
        self.repo.join(".effigy/state/kernel.db").exists()
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.repo.join(name)).unwrap_or_default()
    }

    fn exists(&self, name: &str) -> bool {
        self.repo.join(name).exists()
    }

    fn wait_for(&self, what: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn status_json(&self, run: &str) -> serde_json::Value {
        let output = self.run(&["--json", "run", "status", run]);
        assert!(output.status.success(), "{}", text(&output));
        let envelope: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("status envelope");
        envelope["result"]["run"].clone()
    }
}

fn text(output: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn alive(pid: u32) -> bool {
    matches!(
        effigy_kernel::ident::process_identity(pid),
        Observed::Verified(..)
    )
}

/// True when every gate file under this checkout's state root takes a shared
/// lock: gate holders hold `LOCK_EX` and a child spawned but never given `go`
/// inherits the flock until its barrier releases it, so an unlockable gate is
/// the kernel's own evidence that no foreground holder remains (the same
/// acquirable-shared-lock probe `Gate::foreground_holders` treats as absent).
fn gates_drained(repo: &std::path::Path) -> bool {
    fn walk(dir: &std::path::Path) -> std::io::Result<bool> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                if !walk(&entry.path())? {
                    return Ok(false);
                }
            } else if file_type.is_file() {
                let file = fs::File::open(entry.path())?;
                // SAFETY: live fd owned by `file`; LOCK_NB never blocks.
                let held =
                    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0;
                if held {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    match walk(&repo.join(".effigy/state/gates")) {
        // Errors deep in the tree mean the check could not verify a file, so
        // the caller keeps waiting; a missing gates root is drained.
        Ok(drained) => drained,
        Err(_) if !repo.join(".effigy/state/gates").exists() => true,
        Err(_) => false,
    }
}

fn wait_child(child: &mut OwnedChild) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            return status;
        }
        assert!(Instant::now() < deadline, "child did not exit");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Tracks only process incarnations observed from this fixture's run. Cleanup
/// signals an exact PID only while its boot and start identity still match.
#[derive(Default)]
struct OwnedPids(Vec<effigy_kernel::ident::ProcessIdentity>);

impl OwnedPids {
    fn track(&mut self, pid: u32) {
        let identity = effigy_kernel::ident::process_identity(pid)
            .verified()
            .cloned()
            .unwrap_or_else(|| panic!("fixture-owned pid {pid} is not verified"));
        assert_eq!(identity.pid, pid);
        if !self.0.contains(&identity) {
            self.0.push(identity);
        }
    }

    fn signal(&self, pid: u32) {
        self.signal_with(pid, libc::SIGKILL);
    }

    fn signal_with(&self, pid: u32, signal: i32) {
        let identity = self
            .0
            .iter()
            .find(|identity| identity.pid == pid)
            .unwrap_or_else(|| panic!("pid {pid} was not tracked"));
        if effigy_kernel::ident::process_identity(pid).verified() == Some(identity) {
            // SAFETY: this is an exact, freshly revalidated fixture-owned pid.
            let result = unsafe { libc::kill(pid as i32, signal) };
            assert!(
                result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
                "could not stop fixture-owned pid {pid}: {}",
                std::io::Error::last_os_error()
            );
        }
    }

    fn wait_gone(&self, identity: &effigy_kernel::ident::ProcessIdentity) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while effigy_kernel::ident::process_identity(identity.pid).verified() == Some(identity) {
            assert!(
                Instant::now() < deadline,
                "fixture-owned pid {} did not exit",
                identity.pid
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for OwnedPids {
    fn drop(&mut self) {
        for identity in self.0.iter().rev() {
            if effigy_kernel::ident::process_identity(identity.pid).verified() != Some(identity) {
                continue;
            }
            // SAFETY: cleanup revalidates the exact process incarnation and
            // never signals a PID merely because it appears in a process list.
            let result = unsafe { libc::kill(identity.pid as i32, libc::SIGKILL) };
            if result != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                eprintln!(
                    "could not stop fixture-owned pid {} during cleanup: {}",
                    identity.pid,
                    std::io::Error::last_os_error()
                );
                continue;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while effigy_kernel::ident::process_identity(identity.pid).verified() == Some(identity)
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            if effigy_kernel::ident::process_identity(identity.pid).verified() == Some(identity) {
                eprintln!("fixture-owned pid {} survived cleanup", identity.pid);
            }
        }
    }
}

fn managed_status_from(fixture: &Fixture, root: &std::path::Path) -> serde_json::Value {
    let output = fixture
        .effigy(&[])
        .arg("--repo")
        .arg(root)
        .args(["dev", "status", "--json"])
        .output_owned()
        .expect("managed status");
    assert!(output.status.success(), "{}", text(&output));
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).expect("status JSON");
    envelope.get("result").cloned().unwrap_or(envelope)
}

/// Finds the run sentinel only among the known supervisor's direct children.
/// The returned PID is still identity-checked before any signal.
fn sentinel_children(supervisor: u32) -> Vec<u32> {
    let output = Command::new("ps")
        .args(["-axo", "pid=,ppid=,command="])
        .output()
        .expect("list process ancestry");
    assert!(output.status.success(), "ps failed: {}", text(&output));
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse::<u32>().ok()?;
            let parent = fields.next()?.parse::<u32>().ok()?;
            let command = fields.collect::<Vec<_>>().join(" ");
            (parent == supervisor && command.contains("__kernel-sentinel")).then_some(pid)
        })
        .collect()
}

/// Q-012 §3 (Tom 2026-10-26): v0.14's `.effigy/locks/*.lock` records are
/// ignored, never read for liveness. A lock naming a live, unrelated pid used
/// to refuse the task after a reboot reused the pid; it must now refuse
/// nothing, and the record itself is never changed.
#[test]
fn a_v014_lock_naming_a_live_unrelated_pid_refuses_nothing() {
    let fixture = Fixture::new();
    let locks = fixture.repo.join(".effigy/locks");
    fs::create_dir_all(&locks).expect("locks");
    let lock = locks.join("task-light.lock");
    let mut live = Command::new("sleep")
        .arg("120")
        .spawn()
        .expect("live fixture process");
    fs::write(
        &lock,
        format!(
            r#"{{"scope":"task:light","pid":{},"started_at_epoch_ms":1}}"#,
            live.id()
        ),
    )
    .expect("v0.14 lock record");
    assert!(alive(live.id()), "the fixture pid is live");

    let output = fixture.run(&["light"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(fixture.exists("light.txt"), "the task ran");
    assert!(lock.is_file(), "a v0.14 lock record is never changed");
    let _ = live.kill();
    let _ = live.wait();
}

/// Papercut 9e5134a4: v0.14 `effigy state` left `.effigy/state/` at the process
/// umask, and Q-010 made that the kernel's private root. Both effect paths —
/// the foreground tree (`foreground_effects`) and a retained run
/// (`checkout_effects`) — must reach the one-release
/// adoption that tightens it to 0700 instead of refusing every task with an
/// unreadable journal.
#[test]
fn a_legacy_open_state_root_mode_is_adopted_by_foreground_and_retained_runs() {
    let fixture = Fixture::new();
    let state = fixture.repo.join(".effigy/state");
    let legacy = state.join("capture-context/acme/uat/legacy.json");
    fs::create_dir_all(legacy.parent().expect("legacy parent")).expect("legacy context dir");
    fs::write(&legacy, b"{}\n").expect("legacy context");
    let mode = || {
        fs::symlink_metadata(&state)
            .expect("state root")
            .permissions()
            .mode()
            & 0o777
    };

    // A foreground task tree.
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).expect("legacy mode");
    let output = fixture.run(&["light"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(fixture.exists("light.txt"));
    assert_eq!(mode(), 0o700, "the foreground effect adopts the mode");

    // A retained run follows the same direct state-root adoption path.
    fs::set_permissions(&state, fs::Permissions::from_mode(0o755)).expect("legacy mode");
    let output = fixture.run(&["--run-id", "open-mode-adopted", "slow"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(fixture.exists("runs.log"));
    assert_eq!(mode(), 0o700, "the retained run adopts the mode");
    assert!(legacy.is_file(), "adoption keeps the legacy content");
}

/// Contract 052 §7.1: durable checkout state belongs to the checkout that owns
/// the invocation root, so a nested catalog directory with no Git metadata of
/// its own declares no second checkout. The kernel refuses a root whose own Git
/// marker disagrees with the resolved Git directory, so both must resolve
/// through the enclosing checkout instead of refusing the run (effigy#328).
#[test]
fn a_nested_catalog_run_uses_the_enclosing_checkouts_journal() {
    let fixture = Fixture::new();
    git(&fixture.repo, &["init", "-q"]);
    let nested = fixture.repo.join("catalogs/nested");
    fs::create_dir_all(&nested).expect("nested catalog");
    fs::write(
        nested.join("effigy.toml"),
        "[catalog]\nalias = \"nested-catalog\"\n\n[tasks.nested]\nrun = \"touch nested.txt\"\n",
    )
    .expect("nested manifest");

    let output = fixture
        .effigy(&["--run-id", "nested-catalog-1", "nested"])
        .current_dir(&nested)
        .output_owned()
        .expect("effigy runs");
    assert!(output.status.success(), "{}", text(&output));
    assert!(nested.join("nested.txt").is_file());
    assert!(
        fixture.repo.join(".effigy/state/kernel.db").is_file(),
        "the retained journal belongs to the enclosing checkout"
    );
    assert!(
        !nested.join(".effigy/state/kernel.db").exists(),
        "a nested catalog never declares a second checkout"
    );
}

fn git(cwd: &std::path::Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn an_admitted_heavy_run_holds_the_hook_until_it_ends_and_marks_its_children() {
    let fixture = Fixture::new();
    let hook = fixture.hook("hold.sh", HOLD_HOOK);
    let output = fixture.with_hook(&hook, &["--run-id", "admitted-1", "heavy"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(fixture.exists("ran.txt"));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("waiting for capacity, position 1"),
        "the hook's progress reaches the operator: {}",
        text(&output)
    );

    let during = fixture.read("during.txt");
    let request: serde_json::Value =
        serde_json::from_str(during.lines().next().expect("request")).expect("request JSON");
    assert_eq!(request["schema"], "effigy.admission-request.v1");
    assert_eq!(request["task"], "heavy");
    assert_eq!(request["class"], "heavy");
    assert_eq!(request["cwd"], fixture.repo.display().to_string());
    let run_id = request["run_id"].as_str().expect("run id");
    assert!(
        !during.contains("released"),
        "the admission is held while the task runs"
    );
    assert_eq!(
        fixture.read("marker.txt"),
        run_id,
        "children get the admitted marker"
    );
    assert!(
        fixture.read("hook.log").contains("released"),
        "the run's settle stopped the hook, releasing the slot"
    );
    assert_eq!(fixture.status_json(run_id)["state"], "succeeded");
}

#[test]
fn a_denied_heavy_run_fails_closed_and_never_starts_its_task() {
    let fixture = Fixture::new();
    let hook = fixture.hook("deny.sh", "#!/bin/sh\necho 'deny host is busy'\n");
    let output = fixture.with_hook(&hook, &["heavy"]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(!fixture.exists("ran.txt"), "the task never ran");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("denied admission: host is busy"),
        "{stderr}"
    );

    let output = fixture.with_hook(&hook, &["--json", "heavy"]);
    let envelope: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("error envelope");
    let details = &envelope["error"]["details"];
    assert_eq!(details["schema"], "effigy.admission.v1", "{envelope}");
    assert_eq!(details["decision"], "deny");
    assert!(!fixture.exists("ran.txt"));
}

#[test]
fn a_hook_timeout_or_crash_fails_closed_and_the_hook_never_outlives_the_run() {
    let fixture = Fixture::new();
    let slow = fixture.hook("slow.sh", "#!/bin/sh\necho $$ > hook.pid\nsleep 30\n");
    let started = Instant::now();
    let output = fixture
        .effigy(&["heavy"])
        .env("EFFIGY_ADMISSION_HOOK", slow)
        .env("EFFIGY_ADMISSION_HOOK_TIMEOUT_MS", "5000")
        .output_owned()
        .expect("effigy runs");
    assert!(!output.status.success(), "{}", text(&output));
    assert!(started.elapsed() < Duration::from_secs(40), "bounded wait");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no decision within 5000 ms"),
        "{}",
        text(&output)
    );
    assert!(!fixture.exists("ran.txt"));
    let hook_pid: u32 = fixture.read("hook.pid").trim().parse().expect("hook pid");
    assert!(!alive(hook_pid), "custody stopped the timed-out hook");

    let crash = fixture.hook("crash.sh", "#!/bin/sh\necho oops >&2\nexit 7\n");
    let output = fixture.with_hook(&crash, &["heavy"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("exited with code 7 before admitting or denying"),
        "{}",
        text(&output)
    );
    assert!(!fixture.exists("ran.txt"));
}

/// Q-011: a nested run is an ordinary invocation. A durable child of a
/// foreground task step journals in this checkout; under parent-capability
/// inheritance this was refused as a late durable effect in a foreground tree.
#[test]
fn a_nested_durable_run_from_a_foreground_task_step_journals() {
    let fixture = Fixture::new();
    git(&fixture.repo, &["init", "-q"]);
    assert!(
        !fixture.has_journal(),
        "the new checkout has no journal yet"
    );
    let output = fixture.run(&["foreground-durable"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(fixture.exists("nested.txt"), "the nested run executed");
    assert!(
        fixture.has_journal(),
        "the nested durable run journalled in this checkout"
    );
    let listed = fixture.run(&["--json", "runs"]);
    assert!(listed.status.success(), "{}", text(&listed));
    let envelope: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("runs");
    let runs = envelope["result"]["runs"].as_array().expect("runs");
    assert!(
        runs.iter()
            .any(|run| run["task"] == "nested" && run["state"] == "succeeded"),
        "{envelope}"
    );
}

/// Q-011: the mechanism left no residue. A nested run whose slot 9 is closed,
/// holds an unrelated descriptor, or was handed a leaked selector from an
/// older launcher runs normally instead of refusing.
#[test]
fn a_nested_run_ignores_descriptor_nine_and_a_leaked_selector() {
    for task in ["nine-closed", "nine-file", "nine-leaked"] {
        let fixture = Fixture::new();
        let output = fixture.run(&[task]);
        assert!(output.status.success(), "{task}: {}", text(&output));
        assert!(
            fixture.exists("nested.txt"),
            "{task}: the nested run executed"
        );
    }
}

/// Q-011: a child whose launcher was SIGKILLed still runs a nested Effigy
/// normally, with an unrelated descriptor at slot 9 and a leaked selector in
/// its environment. Both used to make the child refuse.
#[test]
fn a_nested_run_survives_a_sigkilled_launcher() {
    let fixture = Fixture::new();
    let script = fixture.repo.join("launcher.sh");
    fs::write(
        &script,
        format!(
            "exec 9>/dev/null\n( sleep 1; exec \"{}\" --run-id killed-parent nested ) &\nsleep 1\nkill -9 $$\n",
            env!("CARGO_BIN_EXE_effigy")
        ),
    )
    .expect("launcher script");
    let mut command = Command::new("/bin/sh");
    command
        .arg(&script)
        .current_dir(&fixture.repo)
        .env("HOME", &fixture.home)
        .env("EFFIGY_TEST_BIN", env!("CARGO_BIN_EXE_effigy"))
        .env(
            "EFFIGY_PARENT_CAPABILITY",
            format!("memory-v1:9:{}", "0".repeat(64)),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut launcher = command.spawn_owned().expect("launcher starts");
    let status = wait_child(&mut launcher);
    assert_eq!(status.signal(), Some(9), "the launcher was killed");
    fixture.wait_for("the orphaned nested run", || fixture.exists("nested.txt"));
    assert!(
        fixture.has_journal(),
        "the orphaned durable run journalled in this checkout"
    );
}

#[test]
fn a_nested_heavy_invocation_runs_inside_its_parent_admission() {
    let fixture = Fixture::new();
    let hook = fixture.hook("hold.sh", HOLD_HOOK);
    let output = fixture.with_hook(&hook, &["outer"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(fixture.exists("inner.txt"));
    let requests = fixture
        .read("hook.log")
        .lines()
        .filter(|line| line.starts_with('{'))
        .count();
    assert_eq!(requests, 1, "the nested heavy run never queued twice");
}

#[test]
fn nested_heavy_task_steps_run_inside_the_sequence_admission() {
    let fixture = Fixture::new();
    let hook = fixture.hook("hold.sh", HOLD_HOOK);
    let output = fixture.with_hook(&hook, &["steps"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(fixture.exists("inner.txt") && fixture.exists("ran.txt"));
    let log = fixture.read("hook.log");
    let requests: Vec<&str> = log.lines().filter(|line| line.starts_with('{')).collect();
    assert_eq!(requests.len(), 1, "heavy steps never queue again: {log}");
    let request: serde_json::Value = serde_json::from_str(requests[0]).expect("request");
    assert_eq!(request["task"], "steps");
    assert_eq!(
        fixture.read("marker.txt"),
        request["run_id"].as_str().expect("run id"),
        "a step's children carry the sequence's admitted marker"
    );
    assert!(
        log.contains("released"),
        "settle released the one admission"
    );
}

#[test]
fn a_root_task_named_run_still_owns_the_word() {
    let fixture = Fixture::new();
    fs::write(
        fixture.repo.join("effigy.toml"),
        "[tasks.run]\nrun = \"echo ran >> run-task.txt\"\n",
    )
    .expect("manifest");
    let output = fixture.run(&["run"]);
    assert!(output.status.success(), "{}", text(&output));
    let keyed = fixture.run(&["--run-id", "own-run-1", "run"]);
    assert!(keyed.status.success(), "{}", text(&keyed));
    assert_eq!(
        fixture.read("run-task.txt"),
        "ran\nran\n",
        "the root task ran twice"
    );
    let runs = fixture.run(&["--json", "runs"]);
    let envelope: serde_json::Value = serde_json::from_slice(&runs.stdout).expect("runs");
    let runs = envelope["result"]["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(runs.iter().all(|run| run["task"] == "run"), "{runs:?}");
    for source in ["checkout-journal", "foreground-terminal-record.v1"] {
        assert_eq!(
            runs.iter()
                .filter(|run| run["evidence_source"] == source)
                .count(),
            1,
            "{runs:?}"
        );
    }
}

#[test]
fn heavy_and_qa_ci_selectors_need_no_admission_without_a_hook_or_a_class() {
    let fixture = Fixture::new();
    let output = fixture.run(&["heavy"]);
    assert!(output.status.success(), "no hook: {}", text(&output));
    assert!(fixture.exists("ran.txt"));

    // `qa`, `ci` and `ci:fresh` are no longer heavy by name: a denying hook
    // never sees them.
    let deny = fixture.hook("deny.sh", "#!/bin/sh\necho deny\n");
    for (task, marker) in [
        ("qa", "qa.txt"),
        ("ci", "ci.txt"),
        ("ci:fresh", "ci-fresh.txt"),
        ("light", "light.txt"),
    ] {
        let output = fixture.with_hook(&deny, &[task]);
        assert!(output.status.success(), "{task}: {}", text(&output));
        assert!(fixture.exists(marker), "{task} ran");
    }
}

#[test]
fn tasks_and_plan_json_expose_the_admission_class() {
    let fixture = Fixture::new();
    let output = fixture.run(&["--json", "tasks"]);
    assert!(output.status.success(), "{}", text(&output));
    let tasks = String::from_utf8_lossy(&output.stdout);
    let tasks: serde_json::Value = serde_json::from_str(&tasks).expect("tasks JSON");
    let rows = tasks["result"]["catalog_tasks"]
        .as_array()
        .or_else(|| tasks["catalog_tasks"].as_array())
        .expect("catalog task rows");
    let heavy = rows
        .iter()
        .find(|row| row["task"] == "heavy")
        .expect("heavy row");
    assert_eq!(heavy["admission"], "heavy");
    let light = rows
        .iter()
        .find(|row| row["task"] == "light")
        .expect("light row");
    assert!(
        light.get("admission").is_none(),
        "unclassified rows keep their shape"
    );

    let output = fixture.run(&["--json", "--plan", "heavy"]);
    assert!(output.status.success(), "{}", text(&output));
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).expect("plan JSON");
    let plan = if plan.get("result").is_some() {
        &plan["result"]
    } else {
        &plan
    };
    assert_eq!(plan["admission"], "heavy", "{plan}");
    assert_eq!(plan["executed"], false);
}

#[test]
fn racing_invocations_with_one_run_id_start_one_run() {
    let fixture = Fixture::new();
    let mut racers = (0..2)
        .map(|_| {
            fixture
                .effigy(&["--run-id", "race-1", "slow"])
                .spawn_owned()
                .expect("racer")
        })
        .collect::<Vec<_>>();
    let outputs = racers
        .drain(..)
        .map(|racer| racer.wait_with_output().expect("racer output"))
        .collect::<Vec<_>>();
    for output in &outputs {
        assert!(output.status.success(), "{}", text(output));
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("done"),
            "both see the one run's output: {}",
            text(output)
        );
    }
    assert_eq!(fixture.read("runs.log"), "start\n", "one run started");
    let run = fixture.status_json("race-1");
    assert_eq!(run["state"], "succeeded");
}

#[test]
fn a_run_id_repeat_after_settle_attaches_with_the_real_result_and_never_reruns() {
    let fixture = Fixture::new();
    let first = fixture.run(&["--run-id", "repeat-1", "failing"]);
    assert_eq!(first.status.code(), Some(4), "{}", text(&first));
    let repeat = fixture.run(&["--run-id", "repeat-1", "failing"]);
    assert_eq!(repeat.status.code(), Some(4), "{}", text(&repeat));
    assert!(String::from_utf8_lossy(&repeat.stdout).contains("out"));
    assert!(String::from_utf8_lossy(&repeat.stderr).contains("err"));
    assert_eq!(fixture.read("runs.log"), "start\n", "never resubmitted");

    let other = fixture.run(&["--run-id", "repeat-1", "slow"]);
    assert!(!other.status.success());
    assert!(
        String::from_utf8_lossy(&other.stderr).contains("already names run"),
        "{}",
        text(&other)
    );
}

#[test]
fn builtin_test_run_id_records_outcome_and_attaches_without_rerunning() {
    let fixture = Fixture::new();
    fs::write(
        fixture.repo.join("effigy.toml"),
        format!("{MANIFEST}\n[test.suites.unit]\nrun = \"echo start >> runs.log; echo suite-out; echo suite-err >&2\"\n"),
    )
    .expect("manifest with test suite");

    let first = fixture.run(&["--run-id", "test-key", "test"]);
    assert!(first.status.success(), "{}", text(&first));
    assert_eq!(fixture.status_json("test-key")["state"], "succeeded");
    let logs = fixture.run(&["run", "logs", "test-key"]);
    assert!(logs.status.success(), "{}", text(&logs));
    assert!(
        text(&logs).contains("kept no output log"),
        "{}",
        text(&logs)
    );
    let repeat = fixture.run(&["--run-id", "test-key", "test"]);
    assert!(repeat.status.success(), "{}", text(&repeat));
    assert_eq!(fixture.read("runs.log"), "start\n");
}

#[test]
fn builtin_test_run_id_refuses_observation_and_non_run_builtins() {
    let fixture = Fixture::new();
    for args in [
        &["--run-id", "not-a-run", "test", "--plan"][..],
        &["--run-id", "not-a-run", "test", "--help"][..],
        &["--run-id", "not-a-run", "doctor"][..],
        &["--run-id", "not-a-run", "tasks"][..],
        &["--run-id", "not-a-run", "help"][..],
    ] {
        let result = fixture.run(args);
        assert!(!result.status.success(), "{}", text(&result));
        assert!(text(&result).contains("--run-id"), "{}", text(&result));
    }
}

#[test]
fn run_stop_settles_a_running_task_and_its_children() {
    let fixture = Fixture::new();
    let mut owner = fixture
        .effigy(&["--run-id", "stop-1", "hold"])
        .spawn_owned()
        .expect("owner");
    fixture.wait_for("the task's child", || {
        fixture.read("child.pid").ends_with('\n')
    });
    let child: u32 = fixture.read("child.pid").trim().parse().expect("pid");
    let stop = fixture.run(&["run", "stop", "stop-1"]);
    assert!(stop.status.success(), "{}", text(&stop));
    assert!(
        String::from_utf8_lossy(&stop.stdout).contains("cancelled"),
        "{}",
        text(&stop)
    );
    assert_eq!(
        wait_child(&mut owner).code(),
        Some(1),
        "a requested stop records `cancelled`, exit 1"
    );
    assert!(!alive(child), "the task's child was stopped with its group");
    let run = fixture.status_json("stop-1");
    assert_eq!(run["state"], "cancelled");
    assert_eq!(run["cleanup"], "complete");
}

#[test]
fn an_interrupted_deferred_selector_recovers_from_a_parent_directory() {
    let fixture = Fixture::new();
    git(&fixture.repo, &["init", "-q"]);
    let app = fixture.repo.join("catalogs/app");
    fs::create_dir_all(&app).expect("nested catalog");
    fs::write(
        app.join("effigy.toml"),
        r#"[tasks.dev]
mode = "tui"
concurrent = [{ name = "worker", run = "echo $$ > worker.pid; exec sleep 300" }]
"#,
    )
    .expect("managed selector manifest");
    let alias = fixture.repo.join("app-alias");
    std::os::unix::fs::symlink(&app, &alias).expect("catalog path alias");

    // `dev` is a deferred built-in name. Start through the symlinked catalog
    // path so the persisted recovery root must canonicalize back to `app`.
    let start = fixture
        .effigy(&["dev", "--detach"])
        .current_dir(&alias)
        .output_owned()
        .expect("detached managed selector");
    assert!(start.status.success(), "{}", text(&start));

    let status = managed_status_from(&fixture, &alias);
    assert_eq!(status["state"], "running", "{status}");
    let run_id = status["run"]["run_id"]
        .as_str()
        .expect("managed run id")
        .to_owned();
    let supervisor = status["run"]["pid"].as_u64().expect("supervisor pid") as u32;
    let worker = status["processes"]
        .as_array()
        .expect("managed process list")
        .iter()
        .find(|process| process["name"] == "worker")
        .and_then(|process| process["pid"].as_u64())
        .expect("worker pid") as u32;
    let written_worker: u32 = fs::read_to_string(app.join("worker.pid"))
        .expect("worker pid marker")
        .trim()
        .parse()
        .expect("worker pid number");
    assert_eq!(worker, written_worker, "status names this workload leader");

    let mut owned = OwnedPids::default();
    owned.track(supervisor);
    owned.track(worker);
    let sentinels = sentinel_children(supervisor);
    assert_eq!(sentinels.len(), 1, "the supervisor owns one sentinel");
    owned.track(sentinels[0]);
    assert_ne!(supervisor, worker, "supervisor and workload are distinct");
    assert!(alive(worker), "the workload starts before interruption");

    // Stop the sentinel and actual detached supervisor by their exact tracked
    // identities, leaving the journal open for the other-directory recovery.
    owned.signal_with(supervisor, libc::SIGSTOP);
    owned.signal(sentinels[0]);
    owned.signal(supervisor);
    for pid in [sentinels[0], supervisor] {
        let identity = owned
            .0
            .iter()
            .find(|identity| identity.pid == pid)
            .expect("tracked custody process");
        owned.wait_gone(identity);
    }

    // This lookup is from the checkout root, not the original nested catalog
    // (or its symlink). It must retain the `dev` task's original recovery root.
    let interrupted = fixture.run(&["run", "status", &run_id, "--json"]);
    assert!(interrupted.status.success(), "{}", text(&interrupted));
    let interrupted: serde_json::Value =
        serde_json::from_slice(&interrupted.stdout).expect("interrupted status JSON");
    assert_eq!(
        interrupted["result"]["run"]["state"], "interrupted",
        "{interrupted}"
    );
    assert_ne!(
        interrupted["result"]["run"]["phase"], "closed",
        "{interrupted}"
    );

    let recovered = fixture
        .effigy(&[])
        .args(["run", "stop"])
        .arg(&run_id)
        .arg("--json")
        .output_owned()
        .expect("recover interrupted run");
    assert!(recovered.status.success(), "{}", text(&recovered));
    let recovered: serde_json::Value =
        serde_json::from_slice(&recovered.stdout).expect("recovery JSON");
    assert_eq!(
        recovered["result"]["stop"], "settled-interrupted",
        "{recovered}"
    );
    assert_eq!(
        recovered["result"]["run"]["cleanup"], "complete",
        "{recovered}"
    );
    assert!(
        !alive(worker),
        "recovery stopped the verified owned workload"
    );

    let final_status = fixture.run(&["run", "status", &run_id, "--json"]);
    assert!(final_status.status.success(), "{}", text(&final_status));
    let final_status: serde_json::Value =
        serde_json::from_slice(&final_status.stdout).expect("settled status JSON");
    assert_eq!(
        final_status["result"]["run"]["phase"], "closed",
        "{final_status}"
    );
    assert_eq!(
        final_status["result"]["run"]["cleanup"], "complete",
        "{final_status}"
    );
}

/// Q-014 (Tom 2026-10-27): a completed run leaves no custody anchor. This is a
/// direct, hand-run invocation outside any suite marker, so only settlement can
/// retire the anchor; the workload's recorded group is the proof that it did.
#[test]
fn a_completed_hand_run_leaves_no_custody_group_behind() {
    let fixture = Fixture::new();
    let run = fixture.run(&["--run-id", "anchor-settled-1", "report"]);
    assert!(run.status.success(), "{}", text(&run));
    assert!(fixture.exists("ran.txt"), "the task ran");
    let leader: u32 = fixture
        .read("leader.pid")
        .trim()
        .parse()
        .expect("leader pid");
    let group_present = || {
        // SAFETY: signal 0 only observes the recorded workload group.
        unsafe { libc::kill(-(leader as i32), 0) == 0 }
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while group_present() {
        assert!(
            Instant::now() < deadline,
            "settled run {} left a live custody group {leader}",
            run.status
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn logs_follow_ends_on_settle_with_the_runs_result() {
    let fixture = Fixture::new();
    let mut owner = fixture
        .effigy(&["--run-id", "tick-1", "ticker"])
        .spawn_owned()
        .expect("owner");
    // The durable run row commits before the workload spawns, so the task's
    // own marker is a spawn-free witness that `run logs` can attach to a
    // live record.
    fixture.wait_for("the run", || fixture.exists("ticker-started.txt"));
    let follow = fixture.run(&["run", "logs", "tick-1", "--follow"]);
    assert_eq!(follow.status.code(), Some(2), "{}", text(&follow));
    let stdout = String::from_utf8_lossy(&follow.stdout);
    for n in 1..=5 {
        assert_eq!(
            stdout.matches(&format!("tick-{n}\n")).count(),
            1,
            "{stdout}"
        );
    }
    assert_eq!(wait_child(&mut owner).code(), Some(2));
}

#[test]
fn a_killed_follower_process_reattaches_by_offset_without_gap_or_duplicate() {
    let fixture = Fixture::new();
    let mut owner = fixture
        .effigy(&["--run-id", "chatty-1", "chatty"])
        .spawn_owned()
        .expect("owner");
    // The durable run row commits before the workload spawns, so the task's
    // own marker is a spawn-free witness that followers can attach to a
    // live record.
    fixture.wait_for("the run", || fixture.exists("chatty-started.txt"));
    let mut first = fixture
        .effigy(&["run", "logs", "chatty-1", "--follow"])
        .spawn_owned()
        .expect("first follower");
    // The follower is killed only after it has delivered bytes, and the task
    // holds the run open until `release.txt` exists, so the kill lands
    // mid-stream on a loaded host too instead of within a fixed sleep
    // (effigy#328).
    let stdout = first.stdout.take().expect("stdout");
    let stderr = first.stderr.take().expect("stderr");
    let (out, err) = (
        Arc::new(Mutex::new(Vec::new())),
        Arc::new(Mutex::new(Vec::new())),
    );
    let (out_reader, err_reader) = (Arc::clone(&out), Arc::clone(&err));
    let (out_thread, err_thread) = (
        std::thread::spawn(move || drain(stdout, &out_reader)),
        std::thread::spawn(move || drain(stderr, &err_reader)),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while out.lock().expect("stdout sink").is_empty() {
        assert!(
            Instant::now() < deadline,
            "the first follower never read part of the run"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    first.kill().expect("SIGKILL the follower");
    let status = wait_child(&mut first);
    assert_eq!(status.signal(), Some(9));
    out_thread.join().expect("stdout reader");
    err_thread.join().expect("stderr reader");
    let mut out = std::mem::take(&mut *out.lock().expect("stdout sink"));
    let mut err = std::mem::take(&mut *err.lock().expect("stderr sink"));
    assert!(!out.is_empty(), "the first follower saw part of the run");

    // The task ends the run on the test's barrier, so the second follower
    // resumes a live record and drains the rest to its settle.
    fs::write(fixture.repo.join("release.txt"), b"release\n").expect("release the task");
    let second = fixture.run(&[
        "run",
        "logs",
        "chatty-1",
        "--follow",
        "--stdout-offset",
        &out.len().to_string(),
        "--stderr-offset",
        &err.len().to_string(),
    ]);
    assert!(second.status.success(), "{}", text(&second));
    out.extend_from_slice(&second.stdout);
    err.extend_from_slice(&second.stderr);
    let expected = |prefix: &str| {
        (1..=60)
            .map(|n| format!("{prefix}-{n}\n"))
            .collect::<String>()
    };
    assert_eq!(String::from_utf8_lossy(&out), expected("line"));
    assert_eq!(String::from_utf8_lossy(&err), expected("eline"));
    assert!(
        wait_child(&mut owner).success(),
        "the run was never touched"
    );
}

/// Reads one follower stream to its end into a shared sink, so the test can
/// observe what was delivered before it killed the follower.
fn drain(mut stream: impl Read, sink: &Arc<Mutex<Vec<u8>>>) {
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return,
            Ok(read) => sink
                .lock()
                .expect("stream sink")
                .extend_from_slice(&buf[..read]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

#[test]
fn an_unreadable_journal_is_unknown_and_names_the_run() {
    let fixture = Fixture::new();
    assert!(fixture
        .run(&["--run-id", "dark-1", "light"])
        .status
        .success());
    let state = fixture.repo.join(".effigy/state");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o000)).expect("hide journal");
    let status = fixture.run(&["run", "status", "dark-1"]);
    let follow = fixture.run(&["run", "logs", "dark-1", "--follow"]);
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("restore");
    for output in [status, follow] {
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("outcome unknown"), "{stderr}");
        assert!(stderr.contains("effigy run status dark-1"), "{stderr}");
    }
}

/// A damaged journal does not prevent foreground work and remains intact.
/// `runs` reports the unreadable journal (K1, F11).
#[test]
fn a_damaged_journal_does_not_stop_the_task() {
    let fixture = Fixture::new();
    assert!(fixture
        .run(&["--run-id", "durable-1", "light"])
        .status
        .success());
    let journal = fixture.repo.join(".effigy/state/kernel.db");
    assert!(journal.exists(), "the durable run kept no journal");
    fs::remove_file(fixture.repo.join("light.txt")).expect("clear the marker");
    fs::write(&journal, b"not a store").expect("damage the journal");
    let output = fixture.run(&["light"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(fixture.exists("light.txt"), "the task never ran");
    // `runs` answers with the journal reported as unreadable.
    let listing = fixture.run(&["runs"]);
    assert!(listing.status.success(), "{}", text(&listing));
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&listing.stdout),
        String::from_utf8_lossy(&listing.stderr)
    );
    assert!(printed.contains("journal unavailable"), "{printed}");
    // Neither command rewrote the journal behind the operator's back.
    assert_eq!(
        fs::read(&journal).expect("journal"),
        b"not a store".to_vec()
    );
    // The fixture's own hygiene proof reads the journal before removing HOME;
    // a damaged one would hold it for the whole budget, so leave none behind.
    fs::remove_file(&journal).expect("clear the damaged journal");
}

#[test]
fn runs_lists_this_checkouts_runs_and_retired_surfaces_refuse() {
    let fixture = Fixture::new();
    assert!(fixture
        .run(&["--run-id", "list-1", "light"])
        .status
        .success());
    let output = fixture.run(&["--json", "runs"]);
    assert!(output.status.success(), "{}", text(&output));
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).expect("runs");
    let runs = envelope["result"]["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 1, "{envelope}");
    assert_eq!(runs[0]["task"], "light");
    assert_eq!(runs[0]["state"], "succeeded");

    let retired = fixture.run(&["--host-run-request-id", "x", "light"]);
    assert_eq!(retired.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&retired.stderr).contains("--run-id <key>"));
    let retired = fixture.run(&["tasks", "request", "status"]);
    assert_eq!(retired.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&retired.stderr).contains("effigy run status <key>"));
}

#[test]
fn equal_keys_are_owned_by_their_checkout_and_only_runs_all_spans_checkouts() {
    let first = Fixture::new();
    // Both checkouts and discovery configuration live under this fixture's
    // fresh HOME. They share neither a token nor a journal.
    let second = first.home.join("second");
    let observer = first.home.join("observer");
    fs::create_dir(&second).unwrap();
    fs::create_dir(&observer).unwrap();
    fs::write(second.join("effigy.toml"), MANIFEST).unwrap();
    fs::write(observer.join("effigy.toml"), "").unwrap();
    for checkout in [&first.repo, &second] {
        let result = first
            .effigy(&["--run-id", "equal-key", "light"])
            .current_dir(checkout)
            .output_owned()
            .unwrap();
        assert!(result.status.success(), "{}", text(&result));
    }
    let current = first.status_json("equal-key");
    let result = first
        .effigy(&["--json", "run", "status", "equal-key"])
        .current_dir(&second)
        .output_owned()
        .unwrap();
    assert!(result.status.success(), "{}", text(&result));
    let peer: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_ne!(current["run_id"], peer["result"]["run"]["run_id"]);
    assert!(first.repo.join(".effigy/state/kernel.db").is_file());
    assert!(second.join(".effigy/state/kernel.db").is_file());
    assert!(!first.home.join(".effigy/state/kernel.db").exists());
    fs::create_dir_all(first.home.join(".effigy")).unwrap();
    fs::write(
        first.home.join(".effigy/config.toml"),
        format!(
            "[runtime]\ncheckout_roots = [{:?}, {:?}]\n",
            first.repo, second
        ),
    )
    .unwrap();
    // A lookup in a checkout with no journal of its own resolves nothing: it
    // never scans the configured peers (effigy#339, Q-011). `runs --all` is
    // the one cross-checkout view, and it does report both runs.
    let result = first
        .effigy(&["run", "status", "equal-key"])
        .current_dir(&observer)
        .output_owned()
        .unwrap();
    assert!(
        !result.status.success(),
        "a peer key must not select another checkout's run"
    );
    let message = text(&result);
    assert!(
        !message.contains("ambiguous") && !message.contains("incomplete"),
        "{message}"
    );
    let all = first
        .effigy(&["--json", "runs", "--all"])
        .current_dir(&observer)
        .output_owned()
        .unwrap();
    assert!(all.status.success(), "{}", text(&all));
    let listing: serde_json::Value = serde_json::from_slice(&all.stdout).unwrap();
    let listed = listing["result"]["runs"].as_array().expect("runs");
    assert_eq!(listed.len(), 2, "{listing}");
}

/// `effigy runs` succeeds while another process holds a write transaction on
/// the journal (effigy#339, Q-011).
#[test]
fn runs_reads_beside_a_writer_holding_a_transaction() {
    let fixture = Fixture::new();
    assert!(fixture
        .run(&["--run-id", "written-1", "light"])
        .status
        .success());
    let journal = fixture.repo.join(".effigy/state/kernel.db");
    let connection = rusqlite::Connection::open(&journal).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE churn (id INTEGER PRIMARY KEY, blob BLOB);\
             INSERT INTO churn(id, blob) VALUES (1, randomblob(4096));",
        )
        .unwrap();
    drop(connection);
    let (held_tx, held_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        let connection = rusqlite::Connection::open(&journal).unwrap();
        connection
            .execute_batch(
                "BEGIN IMMEDIATE; UPDATE churn SET blob = randomblob(4096) WHERE id = 1;",
            )
            .unwrap();
        held_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        connection.execute_batch("COMMIT").unwrap();
    });
    held_rx.recv().expect("writer holds its pending write");
    let mut child = fixture
        .effigy(&["--json", "runs"])
        .spawn_owned()
        .expect("start effigy runs");
    let hang_guard = Instant::now() + Duration::from_secs(30);
    loop {
        if child.try_wait().expect("poll effigy runs").is_some() {
            break;
        }
        if Instant::now() >= hang_guard {
            child
                .terminate_and_wait()
                .expect("stop effigy runs after hang guard");
            release_tx.send(()).unwrap();
            writer.join().unwrap();
            panic!("effigy runs exceeded the 30s hang guard while the writer held its transaction");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().expect("collect effigy runs");
    release_tx.send(()).unwrap();
    writer.join().unwrap();
    assert!(output.status.success(), "{}", text(&output));
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).expect("runs");
    assert!(
        envelope["result"]["runs"]
            .as_array()
            .is_some_and(|runs| !runs.is_empty()),
        "{envelope}"
    );
}

/// A run lookup reads this checkout's own journal and nothing else. Fifty
/// sibling worktrees carry their own journals, one of them a real run with a
/// key of its own; a local poll resolves the local run and never finds the
/// peer's, and damaged peer journals remain untouched (effigy#339, Q-011).
#[test]
fn a_run_lookup_reads_only_this_checkouts_journal_with_fifty_worktree_peers() {
    let fixture = Fixture::new();
    assert!(fixture
        .run(&["--run-id", "local-key", "light"])
        .status
        .success());
    let peers = fixture.home.join("peers");
    fs::create_dir(&peers).unwrap();
    let mut peer_paths = Vec::new();
    for index in 0..50 {
        let peer = peers.join(format!("peer-{index:02}"));
        fs::create_dir_all(peer.join(".effigy/state")).unwrap();
        fs::write(peer.join("effigy.toml"), MANIFEST).unwrap();
        // A damaged journal is the cheapest proof that nothing reads it: a
        // read would surface as an unreadable journal, not as silence. The
        // first peer keeps a usable one for the run below.
        if index > 0 {
            fs::write(peer.join(".effigy/state/kernel.db"), b"not a store").unwrap();
        }
        peer_paths.push(peer);
    }
    // One peer holds a real run of its own under its own key.
    assert!(fixture
        .effigy(&["--run-id", "peer-key", "light"])
        .current_dir(&peer_paths[0])
        .output_owned()
        .unwrap()
        .status
        .success());
    fs::create_dir_all(fixture.home.join(".effigy")).unwrap();
    fs::write(
        fixture.home.join(".effigy/config.toml"),
        format!("[runtime]\ncheckout_roots = [{:?}]\n", peers),
    )
    .unwrap();
    // Repeated status polls, each one journal read of this checkout: the
    // local key resolves every time, the peer's key never does, and no poll
    // reports an unreadable or incomplete runtime view.
    for _ in 0..2 {
        let local = fixture.run(&["--json", "run", "status", "local-key"]);
        assert!(local.status.success(), "{}", text(&local));
        let peer = fixture.run(&["run", "status", "peer-key"]);
        assert!(
            !peer.status.success(),
            "a peer worktree's key selected a run: {}",
            text(&peer)
        );
        for poll in [&local, &peer] {
            let stderr = String::from_utf8_lossy(&poll.stderr);
            assert!(
                !stderr.contains("unreadable") && !stderr.contains("omitted"),
                "a poll read a peer journal: {stderr}"
            );
        }
    }
}

/// Papercut 727a4d82 (effigy#536): a registered Git worktree whose directory
/// vanished — and one that exists but cannot be opened — must not turn an
/// exact run query in the healthy checkout into an outcome unknown. The query
/// reads this checkout's journal only (effigy#339, Q-011): a recorded run is
/// answered from it, a live foreground holder is still reported, the vanished
/// sibling's own run id is `not recorded`, never unknown, and `runs --all` is
/// the one surface that reports the unavailable candidates as omissions.
#[test]
fn a_vanished_registered_worktree_does_not_disturb_exact_run_lookups() {
    let fixture = Fixture::new();
    git(&fixture.repo, &["init", "-q"]);
    git(&fixture.repo, &["add", "effigy.toml"]);
    git(
        &fixture.repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "init",
        ],
    );
    let gone = fixture.home.join("gone");
    let locked = fixture.home.join("locked");
    git(
        &fixture.repo,
        &["worktree", "add", gone.to_str().expect("gone path")],
    );
    git(
        &fixture.repo,
        &["worktree", "add", locked.to_str().expect("locked path")],
    );

    // The vanished sibling holds a real run of its own, so the queries below
    // have custody evidence the healthy checkout cannot answer.
    let recorded = fixture
        .effigy(&["--run-id", "gone-key", "light"])
        .current_dir(&gone)
        .output_owned()
        .expect("the sibling's run");
    assert!(recorded.status.success(), "{}", text(&recorded));
    let sibling = fixture
        .effigy(&["--json", "run", "status", "gone-key"])
        .current_dir(&gone)
        .output_owned()
        .expect("the sibling's status");
    assert!(sibling.status.success(), "{}", text(&sibling));
    let sibling_id: String = serde_json::from_slice::<serde_json::Value>(&sibling.stdout)
        .expect("sibling status")["result"]["run"]["run_id"]
        .as_str()
        .expect("run id")
        .to_owned();
    assert!(fixture
        .run(&["--run-id", "local-key", "light"])
        .status
        .success());
    let mut owner = fixture
        .effigy(&["--run-id", "live-key", "hold"])
        .spawn_owned()
        .expect("owner");
    fixture.wait_for("the task's child", || {
        fixture.read("child.pid").ends_with('\n')
    });
    let child: u32 = fixture.read("child.pid").trim().parse().expect("pid");

    // One sibling is positively gone; the other exists but cannot be opened.
    fs::remove_dir_all(&gone).expect("vanish the registered sibling");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("seal the sibling");

    // Every exact query in the healthy checkout, then the one host-scoped
    // view, are collected before the sibling is unsealed so a failed assert
    // never leaves the sealed directory behind for the fixture's cleanup.
    let local = fixture.status_json("local-key");
    let live = fixture.status_json("live-key");
    let logs = fixture.run(&["run", "logs", "local-key"]);
    let missing = fixture.run(&["run", "status", &sibling_id]);
    let absent = fixture.run(&["run", "status", "absent-key"]);
    let scoped = fixture.run(&["--json", "runs"]);
    let all = fixture.run(&["--json", "runs", "--all"]);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).expect("unseal the sibling");

    assert_eq!(local["state"], "succeeded", "{local}");
    assert_eq!(local["evidence_source"], "checkout-journal", "{local}");
    // The live run's own evidence — its journal row or its foreground holder —
    // still reads `running`; the point is that the healthy checkout answers
    // with live evidence at all, never unknown because a peer is gone.
    assert_eq!(live["state"], "running", "{live}");
    assert!(logs.status.success(), "{}", text(&logs));
    assert!(!missing.status.success(), "{}", text(&missing));
    let missing_message = text(&missing);
    assert!(
        missing_message.contains("not recorded"),
        "{missing_message}"
    );
    assert!(
        !missing_message.contains("unknown") && !missing_message.contains("unreadable"),
        "a vanished sibling must not refuse the healthy checkout's query: {missing_message}"
    );
    assert!(!absent.status.success(), "{}", text(&absent));
    assert!(text(&absent).contains("not recorded"), "{}", text(&absent));

    // The checkout-scoped listing is complete: peer state never enters it.
    let scoped_json = json_of(&String::from_utf8_lossy(&scoped.stdout));
    assert_eq!(
        scoped_json["result"]["coverage"]["complete"], true,
        "{scoped_json}"
    );
    let scoped_runs = scoped_json["result"]["runs"]
        .as_array()
        .expect("scoped runs");
    assert_eq!(scoped_runs.len(), 2, "{scoped_json}");

    // The host-scoped view still answers and names every unavailable
    // candidate as an omission; it does not refuse repository-wide.
    assert!(all.status.success(), "{}", text(&all));
    let all_json = json_of(&String::from_utf8_lossy(&all.stdout));
    let omitted = all_json["result"]["coverage"]["omitted"]
        .as_array()
        .expect("omissions");
    for vanished in ["gone", "locked"] {
        assert!(
            omitted
                .iter()
                .any(|row| row.as_str().is_some_and(|row| row.contains(vanished))),
            "the {vanished} sibling is missing from the omissions: {omitted:?}"
        );
    }
    let listed = all_json["result"]["runs"].as_array().expect("runs");
    let listed_ids: Vec<&str> = listed
        .iter()
        .filter_map(|row| row["run_id"].as_str())
        .collect();
    assert!(
        listed_ids.contains(&local["run_id"].as_str().expect("local id")),
        "{listed_ids:?}"
    );
    assert!(
        listed_ids.contains(&live["run_id"].as_str().expect("live id")),
        "{listed_ids:?}"
    );

    // Settle the foreground run so the fixture keeps no live process.
    let stop = fixture.run(&["run", "stop", "live-key"]);
    assert!(stop.status.success(), "{}", text(&stop));
    assert_eq!(
        wait_child(&mut owner).code(),
        Some(1),
        "a requested stop records `cancelled`, exit 1"
    );
    assert!(!alive(child), "the task's child was stopped with its group");
}

fn json_of(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("json ({error}): {text}"))
}

/// A strict v1 consumer keeps its exact request: no new schema, no `protocol`
/// field, and its stdin at EOF. The run leaves one foreground terminal row.
#[test]
fn admission_protocol_v1_stays_byte_identical_without_the_opt_in() {
    let fixture = Fixture::new();
    let hook = fixture.hook(
        "strict-v1.sh",
        r#"#!/bin/sh
printf '%s' "$EFFIGY_ADMISSION_REQUEST" > "$HOOK_LOG"
cat > "$HOOK_LOG.stdin"
trap 'echo released >> "$HOOK_LOG.release"; exit 0' TERM
echo admit
while :; do sleep 0.1; done
"#,
    );
    let output = fixture.with_hook(&hook, &["heavy"]);
    assert!(output.status.success(), "{}", text(&output));
    assert!(fixture.exists("ran.txt"), "the workload ran");

    let request = json_of(&fixture.read("hook.log"));
    assert_eq!(request["schema"], "effigy.admission-request.v1");
    let keys: Vec<&str> = request
        .as_object()
        .expect("request object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["class", "cwd", "root", "run_id", "schema", "task"],
        "the v1 request is unchanged: {request}"
    );
    assert_eq!(fixture.read("hook.log.stdin"), "", "v1 stdin stays at EOF");
    let status = fixture.run(&[
        "--json",
        "run",
        "status",
        request["run_id"].as_str().expect("run id"),
    ]);
    assert!(status.status.success(), "{}", text(&status));
    let envelope = json_of(&String::from_utf8_lossy(&status.stdout));
    assert_eq!(envelope["result"]["run"]["state"], "succeeded");
    let listing = fixture.run(&["--json", "runs"]);
    let envelope = json_of(&String::from_utf8_lossy(&listing.stdout));
    let runs = envelope["result"]["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 1, "{envelope}");
    assert_eq!(runs[0]["state"], "succeeded");
}

#[test]
fn foreground_failure_has_one_terminal_record() {
    let fixture = Fixture::new();
    let output = fixture.run(&["failing"]);
    assert_eq!(output.status.code(), Some(4), "{}", text(&output));
    let listing = fixture.run(&["--json", "runs"]);
    let envelope = json_of(&String::from_utf8_lossy(&listing.stdout));
    let runs = envelope["result"]["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 1, "{envelope}");
    assert_eq!(runs[0]["state"], "failed");
    let run = fixture.status_json(runs[0]["run_id"].as_str().expect("run id"));
    assert_eq!(run["state"], "failed");
    assert_eq!(run["exit_code"], 4);
}

/// Q-015 through the real binary: `test:focused` keys its exclusion by the
/// arguments its command receives. Two filters run together, and the
/// identical invocation is the one that waits — or refuses when an explicit
/// zero wait says not to.
const ARGUMENT_SCOPED_MANIFEST: &str = r#"
[tasks."test:focused"]
durable = true
run = 'printf "%s start\n" {args} >> runs.log; while [ ! -f release-{args} ]; do sleep 0.02; done; printf "%s end\n" {args} >> runs.log'
"#;

#[test]
fn focused_test_filters_are_one_lock_per_normalized_invocation() {
    let fixture = Fixture::new();
    fs::write(fixture.repo.join("effigy.toml"), ARGUMENT_SCOPED_MANIFEST).expect("manifest");

    let mut first = fixture
        .effigy(&["test:focused", "--", "api"])
        .spawn_owned()
        .expect("first filter");
    fixture.wait_for("the first filter to start", || {
        fixture.read("runs.log").contains("api start")
    });

    let mut other = fixture
        .effigy(&["test:focused", "--", "web"])
        .spawn_owned()
        .expect("second filter");
    fixture.wait_for("the second filter to start", || {
        fixture.read("runs.log").contains("web start")
    });
    assert!(
        !fixture.read("runs.log").contains("api end"),
        "different filters must overlap, not serialize: {}",
        fixture.read("runs.log")
    );

    // The identical invocation is refused at once only because the explicit
    // zero wait says so; without it the task's own ~120s default waits.
    let duplicate = fixture
        .effigy(&["--json", "--lock-wait-ms", "0", "test:focused", "--", "api"])
        .output_owned()
        .expect("duplicate invocation");
    assert_eq!(duplicate.status.code(), Some(75), "{}", text(&duplicate));
    let envelope: serde_json::Value =
        serde_json::from_slice(&duplicate.stdout).expect("json envelope");
    assert_eq!(
        envelope["error"]["details"]["schema"], "effigy.lock-wait.v2",
        "{envelope}"
    );
    assert_eq!(
        envelope["error"]["details"]["scope"], "task:test:focused",
        "{envelope}"
    );

    fs::write(fixture.repo.join("release-api"), b"release").expect("release the first filter");
    fs::write(fixture.repo.join("release-web"), b"release").expect("release the second filter");
    assert!(
        wait_child(&mut first).success(),
        "the first filter completes"
    );
    assert!(
        wait_child(&mut other).success(),
        "the second filter completes"
    );
    let runs = fixture.read("runs.log");
    assert!(
        runs.contains("api end") && runs.contains("web end"),
        "{runs}"
    );
}

// ---------------------------------------------------------------------------
// One absolute deadline for the whole invocation (effigy#992)
// ---------------------------------------------------------------------------

/// True when no process of `pgid` remains, by `kill(-pgid, 0)` returning
/// `ESRCH`. A surviving member keeps the group reachable.
fn group_gone(pgid: i32) -> bool {
    // SAFETY: signal 0 only probes existence; it delivers nothing.
    let result = unsafe { libc::kill(-pgid, 0) };
    result != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[test]
fn a_deadline_without_a_workload_budget_refuses_before_anything_starts() {
    let fixture = Fixture::new();
    let output = fixture
        .effigy(&["light"])
        .env("EFFIGY_RUN_DEADLINE_MS", "5000")
        .output_owned()
        .expect("effigy runs");
    assert_eq!(output.status.code(), Some(2), "{}", text(&output));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("EFFIGY_RUN_DEADLINE_MS=5000"), "{stderr}");
    assert!(stderr.contains("settlement"), "{stderr}");
    assert!(
        !fixture.exists("light.txt"),
        "a refused deadline must not start the task"
    );
}

#[test]
fn a_run_deadline_cuts_a_hung_admission_before_the_task_runs() {
    let fixture = Fixture::new();
    let hook = fixture.hook(
        "hung-hook.sh",
        "#!/bin/sh\necho 'waiting for capacity' >&2\nwhile :; do sleep 0.1; done\n",
    );
    let started = Instant::now();
    let output = fixture
        .effigy(&["--json", "heavy"])
        .env("EFFIGY_ADMISSION_HOOK", hook)
        .env("EFFIGY_ADMISSION_HOOK_TIMEOUT_MS", "60000")
        .env("EFFIGY_RUN_DEADLINE_MS", "11000")
        .output_owned()
        .expect("effigy runs");
    let elapsed = started.elapsed();
    let rendered = text(&output);
    assert!(!output.status.success(), "{rendered}");
    assert!(
        elapsed < Duration::from_millis(11_000),
        "admission outlived the run deadline: {elapsed:?}"
    );
    let envelope: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{rendered}"));
    assert_eq!(
        envelope["error"]["details"]["schema"],
        "effigy.admission.v1"
    );
    assert_eq!(
        envelope["error"]["details"]["decision"], "deadline",
        "the refusal must be the deadline's, not the hook timeout: {rendered}"
    );
    assert!(
        envelope["error"]["details"]["deadline"]["phases"]["admission"].is_object(),
        "the admission refusal carries its phase readback: {rendered}"
    );
    let admission_since = envelope["error"]["details"]["deadline"]["phases"]["admission"]
        ["since_origin_ms"]
        .as_u64()
        .unwrap_or_default();
    assert!(
        admission_since >= 900,
        "the refusal captures the elapsed admission wait, not only its start: {admission_since}ms"
    );
    assert!(
        !fixture.exists("ran.txt"),
        "the workload started despite the refused admission"
    );
}

#[test]
fn a_late_admission_grant_after_the_deadline_never_starts_the_task() {
    let fixture = Fixture::new();
    let hook = fixture.hook(
        "late-hook.sh",
        "#!/bin/sh\nsleep 2\necho admit\nwhile :; do sleep 0.1; done\n",
    );
    let started = Instant::now();
    let output = fixture
        .effigy(&["--json", "heavy"])
        .env("EFFIGY_ADMISSION_HOOK", hook)
        .env("EFFIGY_ADMISSION_HOOK_TIMEOUT_MS", "60000")
        .env("EFFIGY_RUN_DEADLINE_MS", "11000")
        .output_owned()
        .expect("effigy runs");
    let elapsed = started.elapsed();
    let rendered = text(&output);
    assert!(!output.status.success(), "{rendered}");
    assert!(
        elapsed < Duration::from_millis(11_000),
        "admission outlived the run deadline: {elapsed:?}"
    );
    let envelope: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{rendered}"));
    assert_eq!(
        envelope["error"]["details"]["decision"], "deadline",
        "a late grant is the deadline's refusal: {rendered}"
    );
    assert!(
        !fixture.exists("ran.txt"),
        "a late grant started the workload"
    );
}

#[test]
fn a_run_deadline_stops_a_sleeping_workload_inside_the_ceiling() {
    let fixture = Fixture::new();
    let started = Instant::now();
    let output = fixture
        .effigy(&["--json", "sleepy-child"])
        .env("EFFIGY_RUN_DEADLINE_MS", "12000")
        .output_owned()
        .expect("effigy runs");
    let elapsed = started.elapsed();
    let rendered = text(&output);
    assert!(
        elapsed < Duration::from_millis(12_000),
        "the run outlived its ceiling: {elapsed:?}\n{rendered}"
    );
    assert_eq!(output.status.code(), Some(124), "{rendered}");
    let envelope: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{rendered}"));
    let details = &envelope["error"]["details"];
    assert_eq!(details["exit_code"], 124, "{rendered}");
    assert_eq!(details["deadline"]["clock"], "monotonic");
    assert_eq!(details["deadline"]["origin"], "process_start");
    assert_eq!(details["deadline"]["ceiling_ms"], 12000);
    assert_eq!(details["deadline"]["settlement_allowance_ms"], 10000);
    assert_eq!(details["deadline"]["workload_budget_ms"], 2000);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("run deadline 12000ms"),
        "the run's deadline evidence is written: {stderr}"
    );
    assert!(
        stderr.contains("run deadline settled")
            && stderr.contains("\"settlement\"")
            && stderr.contains("\"terminal\""),
        "the completed run's phase readback is written after settlement: {stderr}"
    );

    let leader: i32 = fixture
        .read("leader.pid")
        .trim()
        .parse()
        .expect("leader pid");
    let child: i32 = fixture.read("child.pid").trim().parse().expect("child pid");
    assert!(
        leader > 1 && child > 1,
        "the workload recorded its own group: {leader} {child}"
    );
    assert!(!alive(leader as u32), "the leader survived: {leader}");
    assert!(!alive(child as u32), "the owned child survived: {child}");
    assert!(
        group_gone(leader),
        "the workload group {} was not closed",
        leader
    );
}

#[test]
fn a_nested_effigy_child_receives_the_remaining_budget_not_the_configured_span() {
    let fixture = Fixture::new();
    let output = fixture
        .effigy(&["deadline-env"])
        .env("EFFIGY_RUN_DEADLINE_MS", "20000")
        .output_owned()
        .expect("effigy runs");
    assert!(output.status.success(), "{}", text(&output));
    let inherited: u64 = fixture
        .read("child-deadline.txt")
        .trim()
        .parse()
        .expect("inherited deadline");
    assert!(inherited > 0, "the child inherited no deadline");
    assert!(
        inherited < 10_000,
        "the child inherited the configured span instead of the workload budget: {inherited}"
    );
}

#[test]
fn a_run_deadline_owner_loss_is_settled_by_the_surviving_custodian() {
    let fixture = Fixture::new();
    let spawned = Instant::now();
    let mut owner = fixture
        .effigy(&["owner-loss"])
        .env("EFFIGY_RUN_DEADLINE_MS", "12000")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_owned()
        .expect("effigy starts");
    fixture.wait_for("the workload group", || {
        fixture.exists("leader.pid") && fixture.exists("child.pid")
    });
    let leader: i32 = fixture
        .read("leader.pid")
        .trim()
        .parse()
        .expect("leader pid");
    let child: i32 = fixture.read("child.pid").trim().parse().expect("child pid");
    let _sentinels = Sentinels::for_owner(owner.id(), Duration::from_secs(10));
    owner.kill().expect("the owning process is killed");
    let _ = owner.wait();
    let deadline = Instant::now() + Duration::from_secs(10);
    while (alive(leader as u32) || alive(child as u32) || !group_gone(leader))
        && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !alive(leader as u32),
        "the surviving custodian did not settle leader {leader}"
    );
    assert!(
        !alive(child as u32),
        "the surviving custodian did not settle child {child}"
    );
    assert!(group_gone(leader), "the group {leader} remains");
    assert!(
        matches!(
            effigy_kernel::ident::process_identity(leader as u32),
            Observed::Absent(_)
        ),
        "the surviving custodian did not reap the direct leader {leader}"
    );
    fixture.wait_for("the guard to drain", || gates_drained(&fixture.repo));
    assert!(
        spawned.elapsed() < Duration::from_secs(13),
        "the guard outlived the run's original ceiling: {:?}",
        spawned.elapsed()
    );
}

#[test]
fn the_opt_in_changes_no_workload_output() {
    let fixture = Fixture::new();
    let off = fixture
        .effigy(&["deadline-env"])
        .output_owned()
        .expect("effigy runs");
    let off_again = fixture
        .effigy(&["deadline-env"])
        .output_owned()
        .expect("effigy runs");
    let on = fixture
        .effigy(&["deadline-env"])
        .env("EFFIGY_RUN_DEADLINE_MS", "20000")
        .output_owned()
        .expect("effigy runs");
    // Complete no-option output: two unset runs are byte-identical, and the
    // opt-in changes no workload stdout, stderr payload or exit code.
    assert_eq!(off.status.code(), off_again.status.code());
    assert_eq!(
        off.stdout, off_again.stdout,
        "no-option stdout is byte-stable"
    );
    assert_eq!(
        off.stderr, off_again.stderr,
        "no-option stderr is byte-stable"
    );
    assert_eq!(off.status.code(), on.status.code());
    assert_eq!(
        off.stdout, on.stdout,
        "the opt-in changes no workload stdout"
    );
    let off_err = String::from_utf8_lossy(&off.stderr);
    let on_err = String::from_utf8_lossy(&on.stderr);
    assert!(
        !off_err.contains("run deadline"),
        "the no-option path writes no deadline evidence: {off_err}"
    );
    assert!(
        on_err.contains("run deadline"),
        "the opted-in path names its deadline: {on_err}"
    );
    assert!(
        on_err.len() > off_err.len(),
        "the only difference is the deadline evidence"
    );
}

/// Old usage gets one actionable message, never a silent change: a launcher
/// that still sets a retired v0.15 switch is refused before any command runs,
/// and `run prepare` names what replaced it.
#[test]
fn retired_v015_switches_refuse_with_one_actionable_message() {
    let fixture = Fixture::new();
    for (name, value) in [
        ("EFFIGY_STRICT_PERSISTENCE", "1"),
        ("EFFIGY_ADMISSION_PROTOCOL", "2"),
    ] {
        let output = fixture
            .effigy(&["tasks"])
            .env(name, value)
            .output_owned()
            .expect("effigy runs and its helpers exit");
        let message = text(&output);
        assert!(!output.status.success(), "{message}");
        assert!(
            message.contains(name) && message.contains("retired in v0.16"),
            "{message}"
        );
    }
    let prepare = fixture.run(&["run", "prepare"]);
    let message = text(&prepare);
    assert!(!prepare.status.success(), "{message}");
    assert!(
        message.contains("`effigy run prepare` was retired in v0.16"),
        "{message}"
    );
}

#[test]
fn unknown_field_warns_in_tasks_json() {
    let fixture = Fixture::new();
    let manifest = fixture.repo.join("effigy.toml");
    let mut source = fs::read_to_string(&manifest).expect("manifest");
    source.push_str("\n[tasks.future]\nrun = 'true'\nfuture_hint = true\n");
    fs::write(manifest, source).expect("write manifest");
    let output = fixture.run(&["--json", "tasks"]);
    assert!(output.status.success(), "{}", text(&output));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON envelope");
    assert!(
        json["warnings"].to_string().contains("future_hint"),
        "{json}"
    );
}
