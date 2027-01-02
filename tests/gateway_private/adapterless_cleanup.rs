//! What ends a listener's descendants: the kernel for its own group, the
//! fixture folder for one that left the group, the suite guard for a killed test.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use super::adapterless_listener::{
    adapterless_environment, listener_declaration, listener_state_path, plain_server,
    AdapterlessSetup, LISTENER_NAME,
};
use super::*;

const OWNER_HELPER: &str = "adapterless_cleanup::managed_host_adapterless_cleanup_owner_helper";
const OWNER_OUT_ENV: &str = "EFFIGY_ADAPTERLESS_OWNER_OUT";

/// What the process that left the listener's session and group does.
#[derive(Clone, Copy, PartialEq)]
enum Escaped {
    /// It serves the reserved port, as a daemonizing server would.
    Serves,
    /// It only stays alive, so `down` can settle while it does.
    Idles,
}

/// An environment whose listener double-forks: the grandchild leaves the
/// listener's session and group and writes `escaped.pid`. The leader stays,
/// with a background job in its own group that writes `job.pid`.
fn double_fork_environment(
    setup: &AdapterlessSetup,
    profile: &str,
    domain: &str,
    escaped: Escaped,
) -> PathBuf {
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = '/bin/sleep 600 & echo $! > job.pid; python3 server.py; exec /bin/sleep 600'\nrestart = \"never\"\nshutdown_grace_secs = 1\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.path(), profile, &manifest);
    let serve = "Server((host, int(port)), Handler).serve_forever()";
    let (grandchild, parent) = match escaped {
        Escaped::Serves => (serve, "pass"),
        Escaped::Idles => ("time.sleep(600)", serve),
    };
    let server = plain_server("double-forked")
        + &format!(
            r#"
if os.fork() == 0:
    os.setsid()
    if os.fork() == 0:
        exit_with_fixture()
        for stream in range(3):
            os.dup2(os.open(os.devnull, os.O_RDWR), stream)
        open('escaped.pid', 'w').write(str(os.getpid()))
        {grandchild}
    os._exit(0)
{parent}
"#
        );
    fs::write(checkout.join("server.py"), server).expect("fixture server script");
    checkout
}

/// The PID a fixture process writes into `path` once it has started.
fn read_pid(path: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let text = fs::read_to_string(path).unwrap_or_default();
        if let Ok(pid) = text.trim().parse() {
            return pid;
        }
        assert!(Instant::now() < deadline, "no PID in {}", path.display());
        thread::sleep(Duration::from_millis(20));
    }
}

/// The PIDs of one started double-fork environment.
struct Started {
    gateway: u32,
    leader: u32,
    job: u32,
    escaped: u32,
}

impl Started {
    /// Reads the PIDs of an environment that is up, and checks it is ready.
    fn read(setup: &AdapterlessSetup, checkout: &Path, profile: &str) -> Self {
        let state = read_json_file(&listener_state_path(checkout, profile, LISTENER_NAME));
        assert_eq!(state["status"], "ready", "{state}");
        let leader = state["process"]["identity"]["pid"].as_u64();
        let gateway = private_gateway_status(setup.private_gateway()).expect("private gateway");
        Self {
            gateway: gateway.pid,
            leader: leader.expect("recorded leader") as u32,
            job: read_pid(&checkout.join("job.pid")),
            escaped: read_pid(&checkout.join("escaped.pid")),
        }
    }
}

fn running(pid: u32) -> bool {
    effigy_process::process_is_running(pid)
}

/// The leader and its group are gone, and only the escaped process is left.
fn assert_only_escaped_runs(started: &Started) {
    let exited = Duration::from_secs(10);
    wait_for_process_exit(started.leader, exited, "the leader still runs");
    wait_for_process_exit(started.job, exited, "the job outlived its leader's group");
    assert!(running(started.escaped), "the escaped process already went");
}

fn kill(pid: u32) {
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid as i32),
        nix::sys::signal::Signal::SIGKILL,
    )
    .expect("signal an owned fixture process");
}

/// A server that double-forks before it serves is outside the child's process
/// group; its reserved port answering is the whole readiness proof.
#[test]
fn managed_host_listener_double_forked_server_is_ready() {
    let setup = AdapterlessSetup::new();
    let profile = "adapterless-double-fork";
    let domain = "adapterless-double-fork.host.test";
    let checkout = double_fork_environment(&setup, profile, domain, Escaped::Serves);
    let cleanup = setup.cleanup(&checkout, profile);
    let report = parse_json_success(run_container_cli(
        &checkout,
        &cleanup,
        &["up", "--detach", "--json"],
    ));
    assert_eq!(
        report["managed_host_listeners"][0]["status"], "ready",
        "{report}"
    );
    let state = read_json_file(&listener_state_path(&checkout, profile, LISTENER_NAME));
    assert_eq!(state["status"], "ready", "{state}");
    let body = setup.verified_https(domain);
    assert!(body.contains("double-forked"), "{body}");

    // `down` cannot settle while this server holds the reserved port, and it
    // left the group `down` stops, so the test that started it ends it first.
    let server = read_pid(&checkout.join("escaped.pid"));
    kill(server);
    wait_for_process_exit(
        server,
        Duration::from_secs(10),
        "the double-forked server outlived SIGKILL",
    );
    assert_success(run_container_cli(&checkout, &cleanup, &["down", "--json"]));
}

/// `down` stops the leader and its group and clears the listener's record. A
/// descendant that left the group outlives both, and the fixture's normal
/// `Drop` must end it.
#[test]
fn managed_host_adapterless_cleanup_drop_stops_a_descendant_that_outlived_its_leader() {
    let setup = AdapterlessSetup::new();
    let profile = "adapterless-drop";
    let domain = "adapterless-drop.host.test";
    let checkout = double_fork_environment(&setup, profile, domain, Escaped::Idles);
    let cleanup = setup.cleanup(&checkout, profile);
    let up = run_container_cli(&checkout, &cleanup, &["up", "--detach", "--json"]);
    assert_success(up);
    let started = Started::read(&setup, &checkout, profile);
    assert_success(run_container_cli(&checkout, &cleanup, &["down", "--json"]));
    let record = read_json_file(&listener_state_path(&checkout, profile, LISTENER_NAME));
    assert_eq!(record["status"], "stopped", "{record}");
    assert!(record["address"].is_null(), "`down` kept a claim: {record}");
    assert_only_escaped_runs(&started);

    drop(cleanup);
    drop(setup);

    wait_for_process_exit(
        started.escaped,
        Duration::from_secs(10),
        "the escaped process outlived its fixture",
    );
}

/// A test that panics while an escaped server still holds the reserved port,
/// its leader already gone, unwinds through the same `Drop`s. They must end
/// that server and the gateway.
#[test]
fn managed_host_adapterless_cleanup_stops_an_escaped_server_when_the_test_panics() {
    const FAILURE: &str = "deliberate failure after the leader exited";
    let mut started = None;
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let setup = AdapterlessSetup::new();
        let profile = "adapterless-panic";
        let domain = "adapterless-panic.host.test";
        let checkout = double_fork_environment(&setup, profile, domain, Escaped::Serves);
        let cleanup = setup.cleanup(&checkout, profile);
        let up = run_container_cli(&checkout, &cleanup, &["up", "--detach", "--json"]);
        assert_success(up);
        let started = started.insert(Started::read(&setup, &checkout, profile));
        kill(started.leader);
        assert_only_escaped_runs(started);
        std::panic::panic_any(FAILURE);
    }));
    let failure = unwound.expect_err("the deliberate failure must unwind");
    if failure.downcast_ref::<&str>() != Some(&FAILURE) {
        std::panic::resume_unwind(failure);
    }
    let started = started.expect("the environment started");
    for (pid, survivor) in [
        (started.escaped, "the escaped server outlived the panic"),
        (started.gateway, "the gateway outlived the panic"),
    ] {
        wait_for_process_exit(pid, Duration::from_secs(10), survivor);
    }
}

/// The test the proofs below kill: it starts a gateway, a supervised listener
/// with a background job, a double-forked server, and a job whose own leader
/// has exited. It writes down their PIDs and its fixture folder, then dies by
/// SIGKILL so that no `Drop` runs. A task
/// starts the environment, because kernel custody then closes the guard's
/// descriptor before the environment's supervisor exists.
#[test]
#[ignore = "started by the interrupted-parent cleanup proof"]
fn managed_host_adapterless_cleanup_owner_helper() {
    let out = PathBuf::from(std::env::var_os(OWNER_OUT_ENV).expect("owner output path"));
    let setup = AdapterlessSetup::new();
    let profile = "adapterless-owner";
    let domain = "adapterless-owner.host.test";
    let checkout = double_fork_environment(&setup, profile, domain, Escaped::Serves);
    let manifest = checkout.join("effigy.toml");
    let task = format!(
        "\n[tasks.\"fixture:up\"]\ndurable = true\nrun = {}\n",
        toml_quote(&format!("\"{EFFIGY}\" container web up --detach"))
    );
    let text = fs::read_to_string(&manifest).expect("owner manifest") + &task;
    fs::write(&manifest, text).expect("append the starting task");
    let cleanup = setup.cleanup(&checkout, profile);
    let started = fixture_task_command(&checkout, &cleanup, &["fixture:up"]).output_owned();
    assert_success(started.expect("run the starting task"));
    let started = Started::read(&setup, &checkout, profile);
    let orphan = setup.path().join("orphan.pid");
    let leader = Command::new("/bin/sh")
        .args(["-c", "/bin/sleep 600 & echo $! > \"$0\""])
        .arg(&orphan)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .status();
    assert!(leader.expect("run the orphan's leader").success());
    let orphan = read_pid(&orphan);
    assert!(running(orphan), "the orphan must outlive its leader");
    let started = serde_json::json!({
        "root": setup.path(),
        "gateway": started.gateway,
        "leader": started.leader,
        "background job": started.job,
        "double-forked server": started.escaped,
        "job of an exited leader": orphan,
    });
    fs::write(&out, started.to_string()).expect("record what the owner started");
    kill(std::process::id());
}

/// A killed test runs no cleanup of its own. The suite guard must end every
/// process it started, including a listener that left every recorded group.
#[test]
fn managed_host_adapterless_cleanup_stops_survivors_after_an_interrupted_parent() {
    let scratch = managed_host_fixture();
    let out = scratch.path().join("owner.json");
    let guarded = Command::new("python3")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/suite_guard.py"))
        .args(["--timeout", "75", "--"])
        .arg(std::env::current_exe().expect("test binary"))
        .args(["--exact", OWNER_HELPER, "--ignored", "--nocapture"])
        .env(OWNER_OUT_ENV, &out)
        .output()
        .expect("run the owner under the suite guard");
    assert_killed_owner_left_nothing(&guarded, &out);
}

/// The same killed test under `effigy test`, which starts its own suite. This
/// repository's `[test]` table and scripts run unchanged; only Cargo is
/// replaced, by a script that runs the owner.
#[test]
fn managed_host_adapterless_cleanup_covers_the_builtin_test_route() {
    let scratch = managed_host_fixture();
    let out = scratch.path().join("owner.json");
    let project = scratch.path().join("project");
    let bin = scratch.path().join("bin");
    fs::create_dir_all(&project).expect("route project");
    fs::create_dir_all(&bin).expect("route tools");
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"));
    for folder in ["scripts", "tests"] {
        std::os::unix::fs::symlink(repository.join(folder), project.join(folder))
            .expect("link the selector script and the guard");
    }
    fs::write(project.join("Cargo.toml"), "[workspace]\n").expect("route workspace");
    // Provide the checkout CLI that `scripts/focused-executable.sh` expects so
    // it does not invoke the stand-in `cargo` script outside `suite_guard.py`.
    let target_debug = project.join("target/debug");
    fs::create_dir_all(&target_debug).expect("route target dir");
    std::os::unix::fs::symlink(EFFIGY, target_debug.join("effigy"))
        .expect("link the test binary as the checkout CLI");
    let declared: toml::Value = toml::from_str(
        &fs::read_to_string(repository.join("effigy.toml")).expect("repository manifest"),
    )
    .expect("parse the repository manifest");
    let manifest = toml::Table::from_iter([("test".to_owned(), declared["test"].clone())]);
    fs::write(project.join("effigy.toml"), manifest.to_string()).expect("route manifest");
    let script = format!(
        "#!/bin/sh\nexec '{}' --exact {OWNER_HELPER} --ignored --nocapture\n",
        std::env::current_exe().expect("test binary").display()
    );
    // Detection picks this suite only where nextest is installed.
    for name in ["cargo", "cargo-nextest"] {
        let tool = bin.join(name);
        fs::write(&tool, &script).expect("stand-in Cargo");
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).expect("stand-in mode");
    }
    let home = scratch.path().join("home");
    fs::create_dir(&home).expect("private home");
    let path = std::env::var("PATH").expect("PATH");
    let routed = Command::new(EFFIGY)
        .arg("test")
        .current_dir(&project)
        .env("HOME", &home)
        .env("PATH", format!("{}:{path}", bin.display()))
        .env("EFFIGY_OXIDE_ESCAPE", "cargo")
        .env(OWNER_OUT_ENV, &out)
        .output_owned()
        .expect("run the built-in test route");
    assert_killed_owner_left_nothing(&routed, &out);
}

/// The guarded run must have failed, and nothing its killed owner recorded in
/// `out` may still run.
fn assert_killed_owner_left_nothing(guarded: &Output, out: &Path) {
    let report = command_text(guarded);
    let started: Value =
        serde_json::from_slice(&fs::read(out).unwrap_or_else(|error| panic!("{error}: {report}")))
            .expect("what the owner started");
    assert!(!guarded.status.success(), "the leak was hidden: {report}");

    let started = started.as_object().expect("recorded processes");
    let survivors = || {
        started
            .iter()
            .filter_map(|(name, pid)| Some((name, pid.as_u64()? as u32)))
            .filter(|(_, pid)| running(*pid))
            .collect::<Vec<_>>()
    };
    assert_eq!(started.len(), 6, "{started:?}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !survivors().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
    }
    let survivors = survivors();
    // The killed owner never removed its folder. Removing it also ends a
    // listener the guard missed, so a failing proof leaves no port held.
    let root = Path::new(started["root"].as_str().expect("owner fixture folder"));
    let settled = effigy_test_support::process::close_root(root);
    fs::remove_dir_all(root).expect("remove the killed owner's fixture folder");
    assert!(
        survivors.is_empty(),
        "these outlived the suite guard: {survivors:?}; {report}"
    );
    settled.expect("the killed owner's kernel helpers settled");
}
