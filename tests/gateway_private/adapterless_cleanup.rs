//! A double-forked listener, and what the suite guard owes a killed test.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use super::adapterless_listener::{
    adapterless_environment, listener_declaration, listener_state_path, plain_server,
    AdapterlessSetup, LISTENER_NAME,
};
use super::*;

const OWNER_HELPER: &str = "adapterless_cleanup::managed_host_adapterless_cleanup_owner_helper";
const OWNER_OUT_ENV: &str = "EFFIGY_ADAPTERLESS_OWNER_OUT";

/// An environment whose listener double-forks. The serving grandchild leaves
/// the listener's session and process group and writes `server.pid`; the
/// leader stays, with a background job in its group that writes `job.pid`.
fn double_fork_environment(setup: &AdapterlessSetup, profile: &str, domain: &str) -> PathBuf {
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = '/bin/sleep 600 & echo $! > job.pid; python3 server.py; exec /bin/sleep 600'\nrestart = \"never\"\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.path(), profile, &manifest);
    let server = plain_server("double-forked")
        + r#"
if os.fork() == 0:
    os.setsid()
    if os.fork() == 0:
        exit_with_fixture()
        open('server.pid', 'w').write(str(os.getpid()))
        Server((host, int(port)), Handler).serve_forever()
os._exit(0)
"#;
    fs::write(checkout.join("server.py"), server).expect("fixture server script");
    checkout
}

fn read_pid(path: &Path) -> u32 {
    let text = fs::read_to_string(path).expect("a ready listener wrote its PID files");
    text.trim().parse().expect("fixture PID")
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
    let checkout = double_fork_environment(&setup, profile, domain);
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
    let server = read_pid(&checkout.join("server.pid"));
    kill(server);
    wait_for_process_exit(
        server,
        Duration::from_secs(10),
        "the double-forked server outlived SIGKILL",
    );
    assert_success(run_container_cli(&checkout, &cleanup, &["down", "--json"]));
}

/// The test the proof below kills: it starts a gateway, a supervised listener
/// with a background job, and a double-forked server, writes down their PIDs
/// and its fixture folder, then dies by SIGKILL so that no `Drop` runs. A task
/// starts the environment, because kernel custody then closes the guard's
/// descriptor before the environment's supervisor exists.
#[test]
#[ignore = "started by the interrupted-parent cleanup proof"]
fn managed_host_adapterless_cleanup_owner_helper() {
    let out = PathBuf::from(std::env::var_os(OWNER_OUT_ENV).expect("owner output path"));
    let setup = AdapterlessSetup::new();
    let profile = "adapterless-owner";
    let checkout = double_fork_environment(&setup, profile, "adapterless-owner.host.test");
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
    let state = read_json_file(&listener_state_path(&checkout, profile, LISTENER_NAME));
    assert_eq!(state["status"], "ready", "{state}");
    let gateway = private_gateway_status(setup.private_gateway()).expect("private gateway");
    let started = serde_json::json!({
        "root": setup.path(),
        "gateway": gateway.pid,
        "leader": state["process"]["identity"]["pid"],
        "background job": read_pid(&checkout.join("job.pid")),
        "double-forked server": read_pid(&checkout.join("server.pid")),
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
    let report = command_text(&guarded);
    let started: Value =
        serde_json::from_slice(&fs::read(&out).unwrap_or_else(|error| panic!("{error}: {report}")))
            .expect("what the owner started");
    assert!(!guarded.status.success(), "the leak was hidden: {report}");

    let started = started.as_object().expect("recorded processes");
    let survivors = || {
        started
            .iter()
            .filter_map(|(name, pid)| Some((name, pid.as_u64()? as u32)))
            .filter(|(_, pid)| effigy_process::process_is_running(*pid))
            .collect::<Vec<_>>()
    };
    assert_eq!(started.len(), 5, "{started:?}");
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
