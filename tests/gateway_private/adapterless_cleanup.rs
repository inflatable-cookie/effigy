//! Owned-identity and double-fork cleanup proofs for adapterless listeners.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use effigy_kernel::ident::ProcessStartIdentity;

use super::adapterless_listener::{
    adapterless_environment, listener_declaration, listener_state_path, plain_server,
    AdapterlessSetup, LISTENER_NAME,
};
use super::fixture_sweep::read_live_process_identity;
use super::*;

/// The interrupted-parent proof's owner helper, and the file it writes its
/// fixture root to once its listener is ready.
const OWNER_HELPER: &str = "adapterless_cleanup::managed_host_adapterless_cleanup_owner_helper";
const OWNER_OUT_ENV: &str = "EFFIGY_ADAPTERLESS_OWNER_OUT";

/// The double-fork server script: the middle process leaves the generation's
/// session and process group on purpose, and the serving grandchild publishes
/// its own PID before it listens. `server.pid` is that grandchild, which no
/// recorded group can name afterwards.
fn double_fork_server_script(body: &str) -> String {
    format!(
        "{}\nif os.fork() == 0:\n    os.setsid()\n    if os.fork() == 0:\n        open('server.pid', 'w').write(str(os.getpid()))\n        http.server.HTTPServer((host, int(port)), Handler).serve_forever()\n    os._exit(0)\nos._exit(0)\n",
        plain_server(body)
    )
}

/// How long a recorded process may take to disappear once signalled.
const DOUBLE_FORK_EXIT_BUDGET: Duration = Duration::from_secs(10);

/// One process a fixture started outside every recorded generation, with the
/// live boot and start identity it held while serving.
#[derive(Clone, Debug)]
struct RecordedProcess {
    pid: u32,
    boot: String,
    start: ProcessStartIdentity,
}

/// The terminal facts of one owned-identity close.
struct ClosedProcess {
    closed: bool,
    terminal: String,
}

/// Close a process by the identity the fixture recorded while it was alive.
/// A PID that no longer holds that boot and start identity is someone else's
/// (the kernel reused it), so it is never signalled; only a process that still
/// holds its own recorded identity is ended, and the wait reports the exact
/// terminal observation instead of claiming an exit it did not see.
fn close_recorded_process(recorded: &RecordedProcess) -> ClosedProcess {
    let holds_now = read_live_process_identity(recorded.pid)
        .is_ok_and(|live| live.boot.as_str() == recorded.boot && live.start == recorded.start);
    if !holds_now {
        return ClosedProcess {
            closed: false,
            terminal: format!(
                "pid {} no longer holds its recorded start identity; left alone",
                recorded.pid
            ),
        };
    }
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(recorded.pid as i32),
        nix::sys::signal::Signal::SIGKILL,
    );
    let deadline = Instant::now() + DOUBLE_FORK_EXIT_BUDGET;
    while pid_alive(recorded.pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let closed = !pid_alive(recorded.pid);
    ClosedProcess {
        closed,
        terminal: if closed {
            format!(
                "pid {} (start identity {:?}) is absent after the owned SIGKILL",
                recorded.pid, recorded.start
            )
        } else {
            format!(
                "pid {} still names a live process after the owned SIGKILL",
                recorded.pid
            )
        },
    }
}

/// A server the managed command started outside the listener generation's
/// process group: it double-forked and called `setsid`, so neither the recorded
/// leader's group nor the fixture sweep can name it (QA 130acca8 leaked exactly
/// such a server when the proof panicked before its own stop).
///
/// This guard records the PID its server publishes while that process is alive,
/// together with the live boot and start identity, and closes it by that identity
/// on the success path and on an unwinding or failing proof alike. A PID the
/// kernel reused is a different identity and is never signalled.
struct DoubleForkServer {
    state: Arc<std::sync::Mutex<Option<RecordedProcess>>>,
    stop: Arc<AtomicBool>,
    watcher: Option<JoinHandle<()>>,
}

impl DoubleForkServer {
    /// Start recording the server whose PID appears in `pid_file`.
    fn watch(pid_file: &Path) -> Self {
        let state = Arc::new(std::sync::Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let watcher = {
            let state = Arc::clone(&state);
            let stop = Arc::clone(&stop);
            let pid_file = pid_file.to_path_buf();
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if let Some(pid) = fs::read_to_string(&pid_file)
                        .ok()
                        .and_then(|text| text.trim().parse::<u32>().ok())
                    {
                        if let Ok(live) = read_live_process_identity(pid) {
                            let mut recorded = state.lock().expect("recorded server state");
                            if recorded.is_none() {
                                *recorded = Some(RecordedProcess {
                                    pid,
                                    boot: live.boot.as_str().to_owned(),
                                    start: live.start,
                                });
                                return;
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            })
        };
        Self {
            state,
            stop,
            watcher: Some(watcher),
        }
    }

    /// Wait until the published PID was recorded while its process lived, so
    /// the proof knows exactly which process it owns.
    fn wait_recorded(&self, budget: Duration) -> RecordedProcess {
        let deadline = Instant::now() + budget;
        loop {
            if let Some(recorded) = self.state.lock().expect("recorded server state").clone() {
                return recorded;
            }
            assert!(
                Instant::now() < deadline,
                "the double-fork server never published a PID whose live identity could be recorded"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Close the recorded server by its identity and report the terminal fact.
    fn close(&mut self) -> Option<ClosedProcess> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
        let recorded = self.state.lock().expect("recorded server state").clone()?;
        let closed = close_recorded_process(&recorded);
        eprintln!("double-fork fixture teardown: {}", closed.terminal);
        Some(closed)
    }
}

impl Drop for DoubleForkServer {
    fn drop(&mut self) {
        // The same owned close runs on an unwinding proof: this is the only
        // cleanup a double-forked server ever gets, because no recorded group
        // contains it and the fixture sweep must leave an unrecorded PID alone.
        let _ = self.close();
    }
}

/// A server that double-forks before it serves is outside the child's process
/// group; its reserved port answering is the whole readiness proof.
#[test]
fn managed_host_listener_double_forked_server_is_ready() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-double-fork";
    let domain = "adapterless-double-fork.host.test";
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = 'python3 server.py; exec /bin/sleep 600'\nrestart = \"never\"\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    fs::write(
        checkout.join("server.py"),
        double_fork_server_script("double-forked"),
    )
    .expect("fixture server script");
    let cleanup = setup.cleanup(&effects, &checkout, profile);
    let state_path = listener_state_path(&checkout, profile, LISTENER_NAME);
    // Record the server's live identity before any probe runs, so this proof
    // (and its unwinding path) owns the exact process and never a reused PID.
    let mut server = DoubleForkServer::watch(&checkout.join("server.pid"));

    let report = parse_json_success(run_container_cli(
        &checkout,
        &cleanup,
        &["up", "--detach", "--json"],
    ));
    assert_eq!(
        report["managed_host_listeners"][0]["status"], "ready",
        "{report}"
    );
    let state = read_json_file(&state_path);
    assert_eq!(state["status"], "ready", "{state}");
    let recorded = server.wait_recorded(Duration::from_secs(10));
    let body = setup.verified_https(domain);
    assert!(body.contains("double-forked"), "{body}");

    // The server left the listener's process group on purpose, so `down` cannot
    // settle while it still holds the reserved port (it waits out the shutdown
    // grace, about 35s). The proof ends that server by the identity it recorded:
    // success and failure take the same path.
    let closed = server.close().expect("the double-fork server was recorded");
    assert!(
        closed.closed,
        "the owned double-fork server must be absent before `down`: {}",
        closed.terminal
    );
    assert!(
        !pid_alive(recorded.pid),
        "the recorded double-fork server is gone before `down`"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
}

/// The failure path: a proof that panics after the double-fork server published
/// its PID must still close that server by its recorded identity, through the
/// same real script and no `effigy` stack. This is the QA 130acca8 leak: the
/// server had left every recorded group, so only its own identity could end it.
#[test]
fn milestone_130acca8_double_fork_server_cleanup_stops_the_recorded_server_when_the_proof_panics() {
    let fixture = effigy_test_support::Fixture::new("milestone-130acca8-double-fork-").unwrap();
    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout).expect("panic-path checkout");
    fs::write(
        checkout.join("server.py"),
        double_fork_server_script("panic-path"),
    )
    .expect("fixture server script");
    let mut launcher = Command::new("python3")
        .arg("server.py")
        .current_dir(&checkout)
        .env("EFFIGY_MANAGED_HOST_LISTENER_BIND", "127.0.0.1:0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the fixture double-fork server");
    let launcher_pid = launcher.id();
    let server = DoubleForkServer::watch(&checkout.join("server.pid"));
    let recorded = server.wait_recorded(Duration::from_secs(10));
    // The server's own session and group prove the sweep has no group window
    // that could name it.
    assert!(
        !fixture_sweep::process_group_members(launcher_pid).contains(&recorded.pid),
        "the double-fork server must leave the launcher's group"
    );

    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _server = server;
        panic!("deliberate proof failure after the double-fork server was recorded");
    }));
    assert!(unwound.is_err(), "the deliberate failure must unwind");
    launcher
        .wait()
        .expect("reap the launcher that double-forked");

    let deadline = Instant::now() + DOUBLE_FORK_EXIT_BUDGET;
    while pid_alive(recorded.pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let stopped = !pid_alive(recorded.pid);
    if !stopped {
        // Backstop for a failing proof: this test started that server.
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(recorded.pid as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    assert!(
        stopped,
        "an unwinding proof must close its recorded double-fork server (pid {})",
        recorded.pid
    );
}

/// Negative control: a record whose PID no longer holds the recorded boot and
/// start identity names someone else's process. The owned close must leave it
/// running; this test then stops the sleeper it started itself.
#[test]
fn milestone_130acca8_double_fork_server_cleanup_leaves_a_foreign_identity_alone() {
    let mut sleeper = spawn_owned_sleeper();
    let live = read_live_process_identity(sleeper.id()).expect("sleeper identity");
    let stale = match live.start {
        ProcessStartIdentity::LinuxTicks(_) => ProcessStartIdentity::LinuxTicks(0),
        ProcessStartIdentity::MacOs { .. } => ProcessStartIdentity::MacOs {
            seconds: 0,
            microseconds: 0,
        },
    };
    let recorded = RecordedProcess {
        pid: sleeper.id(),
        boot: live.boot.as_str().to_owned(),
        start: stale,
    };
    let closed = close_recorded_process(&recorded);
    assert!(
        !closed.closed,
        "a foreign start identity is not this fixture's to signal: {}",
        closed.terminal
    );
    assert!(
        pid_alive(sleeper.id()),
        "the process whose identity changed is still running"
    );
    sleeper.kill().expect("stop our own sleeper");
    sleeper.wait().expect("reap our own sleeper");
}

/// A plain sleeper in its own process group, standing in for a listener
/// generation the proof started. The test keeps its `Child`, so the exit status
/// is reaped here and no zombie hides a survivor.
fn spawn_owned_sleeper() -> std::process::Child {
    use std::os::unix::process::CommandExt;
    Command::new("sleep")
        .arg("300")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn owned sleeper")
}

/// Record `child` in the listener state layout the fixture reads, with the
/// identity the live process reports unless `start` overrides it.
fn record_listener_child(
    checkout: &Path,
    child: &std::process::Child,
    start: Option<ProcessStartIdentity>,
) {
    let mut identity =
        read_live_process_identity(child.id()).expect("live identity of the sleeper");
    if let Some(start) = start {
        identity.start = start;
    }
    let record = listener_record_path(checkout);
    let dir = record.parent().expect("listener fixture parent");
    fs::create_dir_all(dir).expect("listener fixture directory");
    fixture_sweep::record_process(dir, &identity);
}

/// Runs the same sweeps `AdapterlessSetup::drop` runs, so a panicking proof
/// reaches the same cleanup on unwind.
struct SurvivorSweep<'a>(&'a Path);

impl Drop for SurvivorSweep<'_> {
    fn drop(&mut self) {
        fixture_sweep::terminate_root(self.0);
    }
}

/// Failure path: a proof that panics after its generation is recorded must
/// leave no descendant. The sleeper's PID, PGID and identity are logged so the
/// evidence names the exact process that was stopped.
#[test]
fn managed_host_adapterless_cleanup_stops_a_recorded_survivor_when_the_proof_panics() {
    let fixture = managed_host_fixture();
    let checkout = fixture.path().join("checkout-cleanup");
    fs::create_dir(&checkout).expect("cleanup checkout");
    let mut child = spawn_owned_sleeper();
    record_listener_child(&checkout, &child, None);
    let mut daemon = spawn_owned_sleeper();
    record_gateway_daemon(fixture.path(), &daemon);
    for (role, proc) in [("listener child", &child), ("gateway daemon", &daemon)] {
        let pid = proc.id();
        let pgid = nix::unistd::getpgid(Some(nix::unistd::Pid::from_raw(pid as i32)))
            .expect("sleeper process group");
        eprintln!("cleanup proof: {role} pid {pid} pgid {pgid}");
        assert_eq!(pgid.as_raw() as u32, pid, "the {role} leads its own group");
    }

    let root = fixture.path().to_path_buf();
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _sweep = SurvivorSweep(&root);
        panic!("deliberate proof failure after the generation was recorded");
    }));
    assert!(unwound.is_err(), "the deliberate failure must unwind");

    // SIGKILL is delivered before the sweep returns, but the kernel may take a
    // moment to finish the exit, so poll for the reaped status briefly.
    let deadline = Instant::now() + Duration::from_secs(5);
    for proc in [&mut child, &mut daemon] {
        let status = loop {
            if let Some(status) = proc.try_wait().expect("reap the sleeper") {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the unwinding sweep must stop every recorded sleeper"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(9),
            "the sleeper ended by the sweep's SIGKILL: {status:?}"
        );
    }
}

fn record_gateway_daemon(root: &Path, child: &std::process::Child) {
    let identity = read_live_process_identity(child.id()).expect("owned fixture daemon identity");
    let dir = root.join("private-gateway");
    fs::create_dir_all(&dir).expect("private gateway state directory");
    fixture_sweep::record_process(&dir, &identity);
}

/// Owned identity: a recorded PID whose live start identity no longer matches
/// is someone else's process. The sweep must leave it running.
#[test]
fn managed_host_adapterless_cleanup_leaves_a_reused_pid_alone() {
    let fixture = managed_host_fixture();
    let checkout = fixture.path().join("checkout-reused");
    fs::create_dir(&checkout).expect("reused checkout");
    let mut child = spawn_owned_sleeper();
    let live = read_live_process_identity(child.id()).expect("live identity of the sleeper");
    let stale = match live.start {
        ProcessStartIdentity::LinuxTicks(_) => ProcessStartIdentity::LinuxTicks(0),
        ProcessStartIdentity::MacOs { .. } => ProcessStartIdentity::MacOs {
            seconds: 0,
            microseconds: 0,
        },
    };
    record_listener_child(&checkout, &child, Some(stale));

    fixture_sweep::terminate_root(fixture.path());

    assert!(
        child.try_wait().expect("poll the sleeper").is_none(),
        "a PID with a different start identity is not this fixture's process"
    );
    child.kill().expect("stop our own sleeper");
    child.wait().expect("reap our own sleeper");
}

/// A group leader that runs `script` under `sh -c`, so a backgrounded job stays
/// in the leader's group after the leader exits.
fn spawn_shell_group(script: &str) -> std::process::Child {
    use std::os::unix::process::CommandExt;
    Command::new("sh")
        .args(["-c", script])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn owned shell group")
}

/// Waits for a PID that a fixture wrote into `path`.
fn wait_for_pid(path: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(pid) = fs::read_to_string(path)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "no pid written to {}",
            path.display()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

/// How long the interrupted proof waits for the owner's watchdog exit receipt.
const WATCHDOG_EXIT_BUDGET: Duration = Duration::from_secs(20);

/// Waits until the watchdog's ledger under `root` captures `pid` as a member.
fn wait_for_ledger_member(root: &Path, pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !fixture_sweep::ledger_has_member(root, pid) {
        assert!(
            Instant::now() < deadline,
            "the watchdog never captured {pid} in its ledger"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// Whether `pid` still names a process that the kernel has not reaped.
fn pid_alive(pid: u32) -> bool {
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None).is_ok()
}

/// A recorded leader exits while its background job keeps running in the same
/// group. The job is captured while the leader still lives, so the sweep stops
/// it by its own identity after the leader is gone.
#[test]
fn managed_host_adapterless_cleanup_stops_a_captured_descendant_after_its_leader_exits() {
    let fixture = managed_host_fixture();
    let checkout = fixture.path().join("checkout-descendant");
    fs::create_dir(&checkout).expect("descendant checkout");
    let pidfile = checkout.join("descendant.pid");
    let mut leader = spawn_shell_group(&format!(
        "sleep 300 & echo $! > '{}'; sleep 300",
        pidfile.display()
    ));
    record_listener_child(&checkout, &leader, None);
    let leader_pid = leader.id();
    let descendant = wait_for_pid(&pidfile);
    // Captured while the leader lives: the only moment its group proves who
    // belongs to it.
    let records = fixture_sweep::snapshot_root(fixture.path());
    assert!(
        records
            .iter()
            .any(|record| record.members.iter().any(|member| member.pid == descendant)),
        "the descendant must be captured while its leader lives: {records:?}"
    );
    leader.kill().expect("end the recorded leader");
    leader.wait().expect("reap the recorded leader");
    assert!(
        pid_alive(descendant),
        "the descendant outlives its leader before the sweep"
    );

    fixture_sweep::terminate_records(&records);

    let deadline = Instant::now() + Duration::from_secs(10);
    while pid_alive(descendant) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !pid_alive(descendant),
        "the sweep must stop a captured descendant after its leader exited"
    );
    eprintln!(
        "descendant proof: leader {leader_pid} exited; captured descendant {descendant} was stopped"
    );
}

/// A descendant the sweep never captured survives its leader's exit. Once the
/// leader has gone there is no group window left to prove the descendant is this
/// record's, so the sweep must leave it alone. The test stops it itself.
#[test]
fn managed_host_adapterless_cleanup_leaves_an_uncaptured_descendant_after_its_leader_exits() {
    let fixture = managed_host_fixture();
    let checkout = fixture.path().join("checkout-uncaptured");
    fs::create_dir(&checkout).expect("uncaptured checkout");
    let pidfile = checkout.join("descendant.pid");
    let mut leader = spawn_shell_group(&format!(
        "sleep 300 & echo $! > '{}'; sleep 1",
        pidfile.display()
    ));
    record_listener_child(&checkout, &leader, None);
    let leader_pid = leader.id();
    let descendant = wait_for_pid(&pidfile);
    leader.wait().expect("the recorded leader exits");
    assert!(
        fixture_sweep::process_group_members(leader_pid).contains(&descendant),
        "the descendant stays in the leader's group"
    );

    // Nothing was captured while the leader lived, so this sweep has no identity
    // window for the descendant.
    fixture_sweep::terminate_root(fixture.path());

    assert!(
        pid_alive(descendant),
        "an uncaptured descendant is not this record's to stop once its leader exited"
    );
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(descendant as i32),
        nix::sys::signal::Signal::SIGKILL,
    )
    .expect("stop the descendant this test started");
}

/// The owner an interrupted-parent proof starts. It runs the real adapterless
/// path: a plain server whose command leaves a background job in its group, a
/// private gateway, and the watchdog `AdapterlessSetup::start` starts. Once the
/// listener is ready it writes its fixture root to `EFFIGY_ADAPTERLESS_OWNER_OUT`
/// and waits to be killed. Only the interrupted-parent proof runs it.
#[test]
#[ignore = "started by the interrupted-parent cleanup proof"]
fn managed_host_adapterless_cleanup_owner_helper() {
    let out = PathBuf::from(std::env::var_os(OWNER_OUT_ENV).expect("owner output path"));
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-owner";
    let domain = "adapterless-owner.host.test";
    let pidfile = setup.fixture.path().join("owner-descendant.pid");
    let run = format!(
        "sleep 300 & echo $! > '{}'; exec python3 -m http.server \"$PORT\" --bind \"$HOST\"",
        pidfile.display()
    );
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = {}\nrestart = \"never\"\n\n{}",
        toml_quote(LISTENER_NAME),
        toml_quote(&run),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    let cleanup = setup.cleanup(&effects, &checkout, profile);

    let report = parse_json_success(run_container_cli(
        &checkout,
        &cleanup,
        &["up", "--detach", "--json"],
    ));
    assert_eq!(
        report["managed_host_listeners"][0]["status"], "ready",
        "{report}"
    );
    wait_for_pid(&pidfile);
    fs::write(&out, setup.fixture.path().display().to_string()).expect("owner fixture root");
    // No `Drop` runs in a killed process, so this owner just waits to be killed.
    thread::sleep(Duration::from_secs(300));
}

/// Backstop for the interrupted-parent proof: kills the owner it started and
/// stops every generation the owner recorded, if the proof fails before its own
/// cleanup runs.
struct InterruptedOwner {
    child: std::process::Child,
    root: Option<PathBuf>,
}

impl Drop for InterruptedOwner {
    fn drop(&mut self) {
        // A child already reaped is not signalled again, so no stale PID is hit.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(root) = &self.root {
            fixture_sweep::terminate_root(root);
        }
    }
}

/// Interrupted parent: the owner runs the real adapterless path and is SIGKILLed,
/// so its `Drop` never runs. The watchdog it started must stop every generation
/// it recorded: the listener child, its background job and the gateway daemon.
/// The root is removed only after the watchdog's exit receipt and the kernel
/// helper settlement, because recorded liveness alone cannot prove a
/// still-settling writer has stopped (effigy#617).
#[test]
fn managed_host_adapterless_cleanup_stops_survivors_after_an_interrupted_parent() {
    let scratch = managed_host_fixture();
    let out = scratch.path().join("owner-root.txt");
    let log = fs::File::create(scratch.path().join("owner.log")).expect("owner log");
    let child = Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", OWNER_HELPER, "--ignored", "--nocapture"])
        .env(OWNER_OUT_ENV, &out)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone().expect("owner log handle")))
        .stderr(Stdio::from(log))
        .spawn()
        .expect("start the owner helper");
    let mut owner = InterruptedOwner { child, root: None };
    let owner_pid = owner.child.id();

    let deadline = Instant::now() + Duration::from_secs(60);
    let root = loop {
        if let Some(text) = fs::read_to_string(&out)
            .ok()
            .filter(|text| !text.is_empty())
        {
            break PathBuf::from(text);
        }
        assert!(
            Instant::now() < deadline,
            "the owner helper never reached a ready listener"
        );
        thread::sleep(Duration::from_millis(50));
    };
    owner.root = Some(root.clone());

    // The background job must be in the watchdog's ledger before the owner dies,
    // so the proof measures the watchdog and not a race with its first tick.
    let descendant = wait_for_pid(&root.join("owner-descendant.pid"));
    wait_for_ledger_member(&root, descendant);
    let recorded = fixture_sweep::snapshot_root(&root);
    assert!(
        recorded.len() >= 2 && recorded.iter().any(|record| !record.members.is_empty()),
        "the owner must record its listener, gateway and background job before it is interrupted: {recorded:?}"
    );

    owner.child.kill().expect("interrupt the owner");
    owner.child.wait().expect("reap the interrupted owner");

    // Observe the watchdog's completed stop pass before asking whether its
    // recorded members remain. An in-flight identity sample can disappear
    // during exit and appear again as an unreaped zombie on Linux.
    fixture_sweep::wait_for_watchdog_exit(&root, owner_pid, WATCHDOG_EXIT_BUDGET)
        .expect("the owner's watchdog finished its ledger writes and its stop pass");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if !fixture_sweep::any_alive(&recorded) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the watchdog must stop every recorded generation after its owner was interrupted: {recorded:?}"
        );
        thread::sleep(Duration::from_millis(50));
    }
    eprintln!(
        "interrupted-parent proof: owner interrupted; watchdog stopped {} recorded generations",
        recorded.len()
    );
    // Recorded liveness is not writer quiescence. The watchdog may only just
    // have finished its stop pass, and the owner's detached host-process
    // supervisor may still owe its stop report and kernel settlement after the
    // watchdog killed the listener child. Which writer won QA 918de4a0's race
    // is not proven: the DirectoryNotEmpty panic proves the ordering gap, not
    // the racer (effigy#617). The owner's fixture never dropped, so its tree
    // is removed here, only after the watchdog's identity-bound exit receipt
    // and the kernel helper settlement both name this root quiescent.
    effigy_test_support::process::close_root(&root)
        .expect("the owner's kernel helpers settled before its fixture root is removed");
    fs::remove_dir_all(&root).expect("remove the interrupted owner's fixture root");
    eprintln!(
        "interrupted-parent proof: removal followed the watchdog receipt and kernel helper settlement"
    );
}

/// How long the discriminator's negative control waits while the writer is
/// provably held: no receipt can appear, so the wait must fail within this.
const HELD_RECEIPT_BUDGET: Duration = Duration::from_secs(2);
/// How long the released watchdog may take to finish its tick, stop pass and
/// receipt before the discriminator names the wait a failure.
const RELEASED_RECEIPT_BUDGET: Duration = Duration::from_secs(20);

/// One phase of the removal-ordering discriminator: a fresh root, a real
/// recorded generation, and the real watchdog helper frozen at its
/// ledger-write boundary behind a sacrificial owner. `Drop` stops every child
/// this phase started and removes the hold, so a failing phase leaves nothing
/// running and nothing parked.
struct HeldWatchdog {
    owner: std::process::Child,
    owner_pid: u32,
    leader: std::process::Child,
    watchdog: Option<std::process::Child>,
    hold: PathBuf,
    held: PathBuf,
    recorded: Vec<fixture_sweep::Record>,
    fixture: effigy_test_support::Fixture,
}

impl HeldWatchdog {
    /// The guarded root. Reading it through the fixture keeps the fixture
    /// alive for its own cleanup Drop.
    fn root(&self) -> &Path {
        self.fixture.path()
    }

    fn start(holds_dir: &Path, name: &str) -> Self {
        let fixture = effigy_test_support::Fixture::new(&format!("sweep-discriminator-{name}-"))
            .expect("discriminator fixture");
        let root = fixture.path().to_path_buf();
        let checkout = root.join(format!("checkout-{name}"));
        fs::create_dir(&checkout).expect("discriminator checkout");
        let leader = spawn_owned_sleeper();
        record_listener_child(&checkout, &leader, None);
        let recorded = fixture_sweep::snapshot_root(&root);
        assert!(
            recorded.iter().any(|record| record.pid == leader.id()),
            "the discriminator's generation must be recorded while its leader lives: {recorded:?}"
        );
        let owner = spawn_owned_sleeper();
        let owner_pid = owner.id();
        let hold = holds_dir.join(format!("{name}.hold"));
        let held = holds_dir.join(format!("{name}.held"));
        fs::write(&hold, b"hold at the ledger boundary").expect("hold control file");
        let watchdog = fixture_sweep::spawn_watchdog_for(&root, owner_pid, Some(&hold));
        wait_for_path_exists(
            &held,
            Duration::from_secs(15),
            "the watchdog never reached its ledger-write boundary",
        );
        Self {
            owner,
            owner_pid,
            leader,
            watchdog: Some(watchdog),
            hold,
            held,
            recorded,
            fixture,
        }
    }

    /// Kills and reaps the sacrificial owner and the recorded leader while the
    /// writer stays frozen, so the boundary state matches an interrupted owner
    /// whose recorded generations are already dead.
    fn interrupt_around_the_held_writer(&mut self) {
        self.owner
            .kill()
            .expect("interrupt the discriminator's owner");
        self.owner.wait().expect("reap the discriminator's owner");
        self.leader.kill().expect("stop the recorded leader");
        self.leader.wait().expect("reap the recorded leader");
        assert!(
            !fixture_sweep::any_alive(&self.recorded),
            "the recorded generation must be quiescent while the writer is held: {:?}",
            self.recorded
        );
    }

    fn release(&self) {
        fs::remove_file(&self.hold).expect("release the held writer");
    }

    fn reap_watchdog(&mut self) -> std::process::ExitStatus {
        self.watchdog
            .take()
            .expect("the watchdog is reaped once")
            .wait()
            .expect("reap the discriminator's watchdog")
    }
}

impl Drop for HeldWatchdog {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.hold);
        let _ = fs::remove_file(&self.held);
        // A child this phase already reaped errors on kill and wait; only
        // this phase's own children are ever touched.
        let _ = self.owner.kill();
        let _ = self.owner.wait();
        let _ = self.leader.kill();
        let _ = self.leader.wait();
        if let Some(mut watchdog) = self.watchdog.take() {
            let _ = watchdog.kill();
            let _ = watchdog.wait();
        }
    }
}

/// The violated ordering behind the interrupted-parent proof's DirectoryNotEmpty
/// removal (QA 918de4a0, effigy#617): a removal gated only on recorded-generation
/// liveness can proceed while a real owned writer is still held at its write.
/// This discriminator establishes that legal interleaving deterministically —
/// it does not claim the historical schedule — with the actual watchdog helper
/// frozen at its ledger-write boundary behind a sacrificial owner.
///
/// Old ordering: with the writer frozen and the recorded generation quiescent,
/// removal proceeds; the released writer then dies at its ledger write against
/// the removed root, which is reaped here as retained evidence.
/// Corrected ordering: removal cannot proceed before the writer's identity-bound
/// exit receipt; after release the writer completes its real ledger write,
/// publishes the receipt, exits cleanly, and only then is the root removed.
#[test]
fn managed_host_adapterless_cleanup_removal_follows_owned_writer_quiescence() {
    let holds = effigy_test_support::Fixture::new("sweep-hold-files-").expect("hold fixture");

    let mut old = HeldWatchdog::start(holds.path(), "old");
    old.interrupt_around_the_held_writer();
    fs::remove_dir_all(old.root()).expect("old ordering removes the root before quiescence");
    assert!(
        !old.root().exists(),
        "old ordering removed the root while the writer was held"
    );
    old.release();
    let status = old.reap_watchdog();
    assert!(
        !status.success(),
        "the released writer must die at its ledger write against the removed root: {status}"
    );

    let mut corrected = HeldWatchdog::start(holds.path(), "corrected");
    corrected.interrupt_around_the_held_writer();
    let while_held = fixture_sweep::wait_for_watchdog_exit(
        corrected.root(),
        corrected.owner_pid,
        HELD_RECEIPT_BUDGET,
    );
    assert!(
        while_held.is_err(),
        "no receipt can exist while the writer is held: {while_held:?}"
    );
    assert!(
        corrected.root().exists(),
        "corrected cleanup must not remove the root before the writer settles"
    );
    corrected.release();
    let exit = fixture_sweep::wait_for_watchdog_exit(
        corrected.root(),
        corrected.owner_pid,
        RELEASED_RECEIPT_BUDGET,
    )
    .expect("the released writer settles with its exit receipt");
    assert_eq!(
        exit.owner, corrected.owner_pid,
        "the receipt names this owner"
    );
    let status = corrected.reap_watchdog();
    assert!(
        status.success(),
        "the settled writer exits cleanly: {status}"
    );
    effigy_test_support::process::close_root(corrected.root())
        .expect("no kernel helpers remain under the discriminator's root");
    fs::remove_dir_all(corrected.root()).expect("corrected removal follows writer quiescence");
    assert!(!corrected.root().exists());
}

/// Normal cleanup after a settled `down`: the listener's record is gone and its
/// leader is stopped, yet the background job the watchdog captured while the
/// leader lived is still stopped, by its identity, from the ledger.
#[test]
fn managed_host_adapterless_cleanup_stops_a_descendant_captured_before_its_leader_stopped() {
    let fixture = managed_host_fixture();
    let checkout = fixture.path().join("checkout-ledger");
    fs::create_dir(&checkout).expect("ledger checkout");
    let pidfile = checkout.join("descendant.pid");
    let mut leader = spawn_shell_group(&format!(
        "sleep 300 & echo $! > '{}'; sleep 300",
        pidfile.display()
    ));
    record_listener_child(&checkout, &leader, None);
    let descendant = wait_for_pid(&pidfile);
    let mut watchdog = fixture_sweep::spawn_watchdog(fixture.path());
    wait_for_ledger_member(fixture.path(), descendant);

    // A settled `down` stops the leader and clears its listener record.
    leader.kill().expect("end the recorded leader");
    leader.wait().expect("reap the recorded leader");
    fs::remove_file(listener_record_path(&checkout)).expect("clear the settled record");
    assert!(
        pid_alive(descendant),
        "the descendant outlives the stopped leader"
    );

    fixture_sweep::terminate_root(fixture.path());

    let deadline = Instant::now() + Duration::from_secs(10);
    while pid_alive(descendant) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let stopped = !pid_alive(descendant);
    if !stopped {
        // Backstop for a failing proof: the test started this descendant.
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(descendant as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    watchdog.kill().expect("stop the fixture watchdog");
    watchdog.wait().expect("reap the fixture watchdog");
    assert!(
        stopped,
        "normal cleanup must stop a descendant the watchdog captured before its leader stopped"
    );
}

/// The actual fixture's normal `Drop`: `AdapterlessSetup` is dropped, not a
/// sweep called by hand. A descendant the watchdog captured while its leader
/// lived must still be stopped after the leader is gone and its record cleared.
#[test]
fn managed_host_adapterless_cleanup_drop_stops_a_descendant_captured_before_its_leader_stopped() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let checkout = setup.fixture.path().join("checkout-drop");
    fs::create_dir(&checkout).expect("drop checkout");
    let pidfile = checkout.join("descendant.pid");
    let mut leader = spawn_shell_group(&format!(
        "sleep 300 & echo $! > '{}'; sleep 300",
        pidfile.display()
    ));
    record_listener_child(&checkout, &leader, None);
    let descendant = wait_for_pid(&pidfile);
    wait_for_ledger_member(setup.fixture.path(), descendant);

    // A settled `down` stops the leader and clears its listener record.
    leader.kill().expect("end the recorded leader");
    leader.wait().expect("reap the recorded leader");
    fs::remove_file(listener_record_path(&checkout)).expect("clear the settled record");
    assert!(
        pid_alive(descendant),
        "the descendant outlives the stopped leader"
    );

    drop(setup);

    let deadline = Instant::now() + Duration::from_secs(10);
    while pid_alive(descendant) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    let stopped = !pid_alive(descendant);
    if !stopped {
        // Backstop for a failing proof: the test started this descendant.
        let _ = nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(descendant as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    assert!(
        stopped,
        "AdapterlessSetup::drop must stop a descendant the watchdog captured before its leader stopped"
    );
}

fn listener_record_path(checkout: &Path) -> PathBuf {
    checkout.join(".effigy/runtime/host-processes/web/cleanup/sweep-process.json")
}
