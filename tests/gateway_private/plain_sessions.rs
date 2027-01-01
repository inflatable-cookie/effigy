use std::ffi::OsString;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use effigy_test_support::process::FixtureCommandExt;
use serde_json::Value;

use super::*;

/// effigy#321 brief item 5: a service whose health still reads `starting`
/// holds the bring-up, so a host process starts only after the service reports
/// healthy. The wait is the environment's own readiness gate (no glue loop):
/// `container up` waits for every declared service before it starts host
/// processes.
#[test]
fn container_up_waits_for_slow_service_health_before_host_processes() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_slow_health_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);

    let checkout = fixture.path().join("slow-health");
    init_fixture_checkout(
        &checkout,
        "web",
        Some("services:\n  app:\n    image: fixture\n    ports:\n      - \"127.0.0.1:48091:80\"\n    healthcheck:\n      test: [\"CMD\", \"true\"]\n      interval: 1s\n"),
        "Slow Health Fixture",
        "slow-health-fixture@example.invalid",
    );
    let checkout = checkout
        .canonicalize()
        .expect("canonical slow-health checkout");

    let started_marker = fixture.path().join("host-process-started");
    let healthy_marker = fixture.path().join("service-healthy");
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n\
[containers.web]\ndriver = \"colima\"\nprofile = \"slow-health\"\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n\
[[containers.web.host_processes]]\nname = \"worker\"\nrun = {}\nrestart = \"never\"\n\n\
[containers.web.host_processes.env]\nHOST_PROCESS_START_FILE = {}\n",
        toml_quote("printf started > \"$HOST_PROCESS_START_FILE\"; exec /bin/sleep 20"),
        toml_quote(&started_marker.display().to_string()),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write slow-health manifest");
    crate::compose_migration::migrate_declared(&checkout);

    let mut cleanup = ManagedContainerCleanup::new(
        vec![checkout.clone()],
        home,
        private_gateway,
        &foreign_ca,
        &effects,
        docker_log.clone(),
    );

    let up_stdout_path = fixture.path().join("up-stdout.json");
    let up_stderr_path = fixture.path().join("up-stderr.txt");
    let up_stdout = Stdio::from(fs::File::create(&up_stdout_path).expect("up stdout file"));
    let up_stderr = Stdio::from(fs::File::create(&up_stderr_path).expect("up stderr file"));
    let mut up = container_command(&checkout, &cleanup)
        .args(["up", "--detach", "--json"])
        .env("FAKE_HEALTHY", &healthy_marker)
        .stdout(up_stdout)
        .stderr(up_stderr)
        .spawn_owned()
        .expect("spawn container up");
    let up_report = || {
        format!(
            "stdout={} stderr={} docker={}",
            fs::read_to_string(&up_stdout_path).unwrap_or_default(),
            fs::read_to_string(&up_stderr_path).unwrap_or_default(),
            fs::read_to_string(&docker_log).unwrap_or_default()
        )
    };

    // The bring-up has reached the service health wait, and it is still there:
    // the service reports `starting` until the test writes the marker.
    let probe_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let log = fs::read_to_string(&docker_log).unwrap_or_default();
        if log.contains("inspect") {
            break;
        }
        assert!(
            up.try_wait().expect("poll container up").is_none(),
            "`container up` finished before it read the service's health: {}",
            up_report()
        );
        assert!(
            Instant::now() < probe_deadline,
            "the bring-up never read the service's health: {}",
            up_report()
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !started_marker.exists(),
        "a host process started while its service still reported `starting`: {}",
        up_report()
    );

    fs::write(&healthy_marker, "healthy\n").expect("report the service healthy");
    let status = up.wait_with_output().expect("wait for container up").status;
    assert!(status.success(), "container up failed: {}", up_report());
    wait_for_path_exists(
        &started_marker,
        Duration::from_secs(20),
        "the host process to start after the service reported healthy",
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
    cleanup.checkouts.clear();
}

/// The fixture effigy#322 needs in both placements: one container service and
/// two environment host processes, and a plain `[tasks.dev]` bound to that
/// environment that lists no `concurrent` entry per process.
struct PlainEnvironmentFixture {
    checkout: PathBuf,
    home: PathBuf,
    private_gateway: PathBuf,
    foreign_ca: PathBuf,
    effects_path: OsString,
    mkcert: PathBuf,
    effect_log: PathBuf,
    mkcert_calls: PathBuf,
    docker_log: PathBuf,
    healthy: PathBuf,
    api_pid: PathBuf,
    worker_pid: PathBuf,
}

impl PlainEnvironmentFixture {
    fn build(
        fixture: &Path,
        effects: &HostEffectSentinels,
        private_gateway: &Path,
        foreign_ca: &Path,
    ) -> Self {
        let api_run = "printf 'api serving\\n'; echo $$ > \"$API_PID_FILE\"; exec sleep 60";
        let worker_run = "printf 'worker up\\n'; echo $$ > \"$WORKER_PID_FILE\"; exec sleep 60";
        Self::build_with(
            fixture,
            effects,
            private_gateway,
            foreign_ca,
            api_run,
            worker_run,
        )
    }

    /// [`Self::build`] with the two host processes' own commands.
    fn build_with(
        fixture: &Path,
        effects: &HostEffectSentinels,
        private_gateway: &Path,
        foreign_ca: &Path,
        api_run: &str,
        worker_run: &str,
    ) -> Self {
        let docker_dir = std::env::split_paths(&effects.env_path)
            .next()
            .expect("sentinel PATH directory");
        let docker_log = fixture.join("docker-fixture.log");
        write_slow_health_fake_docker(&docker_dir.join("docker"));

        let home = fixture.join("home");
        private_directory(&home);
        let checkout = fixture.join("plain-environment");
        init_fixture_checkout(
            &checkout,
            "web",
            Some("services:\n  app:\n    image: fixture\n    ports:\n      - \"127.0.0.1:48092:80\"\n"),
            "Plain Environment Fixture",
            "plain-environment-fixture@example.invalid",
        );
        let checkout = checkout.canonicalize().expect("canonical checkout");

        // The fixture adapter reports the service healthy only once this exists.
        let healthy = fixture.join("service-healthy");
        fs::write(&healthy, "healthy\n").expect("report the service healthy");
        let api_pid = fixture.join("api.pid");
        let worker_pid = fixture.join("worker.pid");
        let manifest = format!(
            "[tasks.dev]\nmode = \"tui\"\nworkspace = \"app\"\nrun = \"printf 'service up\\n'; echo $$ > service.pid; while true; do sleep 1; done\"\n\n\
[systems]\ndefault = \"dev\"\n\n\
[systems.dev]\ndefault_workspace = \"app\"\n\n\
[systems.dev.workspaces.app]\ncontainer = \"web\"\nworking_dir = \"/workspace\"\n\n\
[containers]\ndefault = \"web\"\n\n\
[containers.web]\ndriver = \"colima\"\nprofile = \"plain-environment\"\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n\
[[containers.web.host_processes]]\nname = \"api\"\nrun = {api_run}\nrestart = \"never\"\n\n\
[containers.web.host_processes.env]\nAPI_PID_FILE = {api_pid}\n\n\
[[containers.web.host_processes]]\nname = \"worker\"\nrun = {worker_run}\nrestart = \"never\"\n\n\
[containers.web.host_processes.env]\nWORKER_PID_FILE = {worker_pid}\n",
            api_run = toml_quote(api_run),
            worker_run = toml_quote(worker_run),
            api_pid = toml_quote(&api_pid.display().to_string()),
            worker_pid = toml_quote(&worker_pid.display().to_string()),
        );
        fs::write(checkout.join("effigy.toml"), manifest).expect("write session manifest");
        crate::compose_migration::migrate_declared(&checkout);
        Self {
            checkout,
            home,
            private_gateway: private_gateway.to_path_buf(),
            foreign_ca: foreign_ca.to_path_buf(),
            effects_path: effects.env_path.clone(),
            mkcert: effects.private_mkcert.clone(),
            effect_log: effects.log.clone(),
            mkcert_calls: effects.mkcert_calls.clone(),
            docker_log,
            healthy,
            api_pid,
            worker_pid,
        }
    }

    fn cleanup(&self) -> ManagedContainerCleanup {
        ManagedContainerCleanup {
            checkouts: vec![self.checkout.clone()],
            home: self.home.clone(),
            private_gateway: self.private_gateway.clone(),
            foreign_ca: self.foreign_ca.clone(),
            effects_path: self.effects_path.clone(),
            mkcert: self.mkcert.clone(),
            effect_log: self.effect_log.clone(),
            mkcert_calls: self.mkcert_calls.clone(),
            docker_log: self.docker_log.clone(),
        }
    }

    /// The headless session, logged where the test reads what it showed.
    fn session(&self, cleanup: &ManagedContainerCleanup, log: &Path) -> Command {
        let mut command = self.command(cleanup, &["dev", "--headless"]);
        command
            .env("FAKE_HEALTHY", &self.healthy)
            .stdout(Stdio::from(
                fs::File::create(log).expect("headless session log"),
            ))
            .stderr(Stdio::from(
                fs::File::create(log.with_extension("err")).expect("headless session errors"),
            ));
        command
    }

    /// This environment's lifecycle CLI. The Linux workspace artifact is not
    /// this fixture's subject: readiness probes exercise the exec path, and
    /// the environment stays plain because its declared workspace publishes
    /// no guest here.
    fn command(&self, cleanup: &ManagedContainerCleanup, args: &[&str]) -> Command {
        let mut command = fixture_task_command(&self.checkout, cleanup, args);
        command.env("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", "1");
        command
    }

    /// The environment's CLI with this fixture's own inputs, so its status and
    /// teardown resolve the same plain environment the session did.
    fn container_cli(
        &self,
        cleanup: &ManagedContainerCleanup,
        scope: &str,
        args: &[&str],
    ) -> Output {
        let mut command = container_command_for_env(&self.checkout, cleanup, "web");
        command
            .args(args)
            .env("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", "1");
        run_fixture_cli(scope, &mut command)
    }
}

fn assert_host_process_stopped(pid_file: &Path, report: &dyn Fn() -> String) {
    let pid: u32 = fs::read_to_string(pid_file)
        .expect("recorded host process pid")
        .trim()
        .parse()
        .expect("host process pid");
    wait_for_process_exit(
        pid,
        Duration::from_secs(20),
        &format!("host process {pid} outlived its session: {}", report()),
    );
    println!(
        "[fixture] host process {pid} (from {}) exited",
        pid_file.display()
    );
}

/// Report the exact fixture PIDs the session's own log recorded — its
/// supervisor and every workload start — and prove each exited once the session
/// settled (effigy#493). Host processes are covered by their own pid files, so a
/// borrowed environment's still-running processes are never asserted stopped.
fn report_session_processes_absent(log: &Path, scope: &str) {
    let shown = fs::read_to_string(log).unwrap_or_default();
    let mut pids = Vec::new();
    for line in shown.lines() {
        let recorded = line
            .split_once("supervised by pid ")
            .map(|(_, rest)| rest.split_whitespace().next().unwrap_or_default())
            .or_else(|| {
                line.contains("[managed] started `")
                    .then(|| line.split_once("(pid ").map(|(_, rest)| rest))
                    .flatten()
                    .map(|rest| rest.split(')').next().unwrap_or_default())
            });
        if let Some(pid) = recorded
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .filter(|pid| !pids.contains(pid))
        {
            pids.push(pid);
        }
    }
    assert!(
        !pids.is_empty(),
        "{scope}: the session recorded no pid, so its cleanup cannot be proved"
    );
    for pid in pids {
        wait_for_process_exit(
            pid,
            Duration::from_secs(20),
            &format!("{scope}: fixture pid {pid} outlived its session"),
        );
        println!("[fixture] {scope}: pid {pid} exited");
    }
}

/// effigy#322 acceptance, through the real binary: a plain `[tasks.dev]`
/// bound to a hybrid environment (one container service, two host processes)
/// shows both host processes and its workload in `--headless`, and closing it
/// stops everything the session started. No `*:tui` selector, no `concurrent`
/// entry per process, no wrapper task.
#[test]
fn managed_plain_environment_session_shows_host_processes_and_stops_them() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let private_gateway = start_plain_environment_gateway(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        "plain environment",
    );
    let plain =
        PlainEnvironmentFixture::build(fixture.path(), &effects, &private_gateway, &foreign_ca);
    let mut cleanup = plain.cleanup();
    let output_path = fixture.path().join("dev-headless.log");
    let report = || {
        format!(
            "stdout={} stderr={} docker={}",
            fs::read_to_string(&output_path).unwrap_or_default(),
            fs::read_to_string(output_path.with_extension("err")).unwrap_or_default(),
            fs::read_to_string(&plain.docker_log).unwrap_or_default()
        )
    };

    let dev = plain
        .session(&cleanup, &output_path)
        .spawn_owned()
        .expect("spawn managed session");
    let dev_pid = dev.id();

    // The session shows the environment's host processes, with their status
    // and their live output, and its own workload starts beside them. The
    // fake backend does not run the workload's command, so the workload is
    // proven by its start line.
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let shown = fs::read_to_string(&output_path).unwrap_or_default();
        let complete = ["[api] [host] running", "[worker] [host] running"]
            .iter()
            .all(|needle| shown.contains(needle))
            && shown.contains("api serving")
            && shown.contains("worker up")
            && shown.contains("[managed] started `dev`");
        if complete {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the session never showed its host processes and workload: {}",
            report()
        );
        thread::sleep(Duration::from_millis(50));
    }

    let stop = run_fixture_cli(
        "plain environment dev stop",
        &mut plain.command(&cleanup, &["dev", "stop"]),
    );
    assert_success(stop);
    let status = dev.wait_with_output().expect("wait for the session client");
    assert!(
        status.status.success(),
        "the stopped session did not exit cleanly: {}",
        report()
    );
    println!(
        "[fixture] plain environment session client: pid {dev_pid} exited ({})",
        status.status
    );
    report_session_processes_absent(&output_path, "plain environment");

    for pid_file in [&plain.api_pid, &plain.worker_pid] {
        assert_host_process_stopped(pid_file, &report);
    }
    let status_json =
        plain.container_cli(&cleanup, "plain environment status", &["status", "--json"]);
    assert!(
        status_json.status.success(),
        "container status failed: {}",
        String::from_utf8_lossy(&status_json.stderr)
    );
    let stopped: Value =
        serde_json::from_slice(&status_json.stdout).expect("container status json");
    assert_eq!(
        stopped["result"]["environment"]["record"]["state"].as_str(),
        Some("stopped"),
        "the environment the session started was not brought down: {stopped}"
    );
    for process in stopped["result"]["host_processes"]
        .as_array()
        .expect("host process rows")
    {
        assert_eq!(
            process["state"].as_str(),
            Some("closed"),
            "the environment's host processes are stopped: {process}"
        );
    }
    cleanup.checkouts.clear();
    stop_private_gateway(
        &mut gateway_cleanup,
        &effects,
        &foreign_ca,
        &private_gateway,
        "plain environment",
    );
}

/// effigy#1414: a headless session with only `EFFIGY_SECRET_PASSPHRASE` hands
/// its access, through `up`, to the host process that is one `effigy` command.
/// The other host process is a user workload and sees none of it.
#[test]
fn a_headless_session_passphrase_reaches_an_effigy_host_process_only() {
    const PASSPHRASE: &str = "host-vault-passphrase";
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let private_gateway = start_plain_environment_gateway(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        "host process passphrase",
    );
    let plain = PlainEnvironmentFixture::build_with(
        fixture.path(),
        &effects,
        &private_gateway,
        &foreign_ca,
        "exec effigy probe",
        "printf 'worker up\\n'; /usr/bin/env > worker-env; echo $$ > \"$WORKER_PID_FILE\"; exec sleep 60",
    );
    // `effigy` resolves on the fixture's PATH, as it would for an operator.
    let bin = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    std::os::unix::fs::symlink(EFFIGY, bin.join("effigy")).expect("effigy on PATH");
    let manifest_path = plain.checkout.join("effigy.toml");
    let mut manifest = fs::read_to_string(&manifest_path).expect("session manifest");
    manifest.push_str(
        r#"
[tasks.probe]
run_in = "host"
secrets = "required"
run = "/usr/bin/env > probe-env; echo $$ > \"$API_PID_FILE\"; exec sleep 60"

[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.database_url]
required = true
targets = ["tasks"]
"#,
    );
    fs::write(&manifest_path, manifest).expect("write session manifest");
    let mut payload = effigy_secrets::VaultPlaintextPayload::empty();
    payload.records.insert(
        "database_url".to_owned(),
        effigy_secrets::VaultSecretRecord::new(effigy_secrets::SecretValue::new(
            "postgres://host-process-value",
        )),
    );
    let vault = plain.checkout.join(".effigy/secrets/local.vault");
    fs::create_dir_all(vault.parent().expect("vault parent")).expect("vault directory");
    fs::write(
        &vault,
        payload
            .encrypt_with_passphrase(PASSPHRASE)
            .expect("encrypt vault")
            .to_json_pretty()
            .expect("serialize vault"),
    )
    .expect("write vault");

    let mut cleanup = plain.cleanup();
    let output_path = fixture.path().join("dev-headless.log");
    let api_log = plain
        .checkout
        .join(".effigy/runtime/host-processes/web/api.log");
    let report = || {
        format!(
            "stdout={} stderr={} api={}",
            fs::read_to_string(&output_path).unwrap_or_default(),
            fs::read_to_string(output_path.with_extension("err")).unwrap_or_default(),
            fs::read_to_string(&api_log).unwrap_or_default(),
        )
    };
    let dev = plain
        .session(&cleanup, &output_path)
        .env("EFFIGY_SECRET_PASSPHRASE", PASSPHRASE)
        .stdin(Stdio::null())
        .spawn_owned()
        .expect("spawn managed session");

    let worker_env = plain.checkout.join("worker-env");
    let probe_env = plain.checkout.join("probe-env");
    let deadline = Instant::now() + Duration::from_secs(120);
    while !(plain.api_pid.exists() && plain.worker_pid.exists()) {
        assert!(
            Instant::now() < deadline,
            "the host processes never started: {}",
            report()
        );
        thread::sleep(Duration::from_millis(50));
    }

    let probe = fs::read_to_string(&probe_env).expect("probe environment");
    assert!(
        probe.contains("DATABASE_URL=postgres://host-process-value"),
        "the nested task did not resolve its secret: {}",
        report()
    );
    let worker = fs::read_to_string(&worker_env).expect("worker environment");
    assert!(
        !worker.contains("postgres://host-process-value"),
        "a user host process received the secret"
    );
    for seen in [&probe, &worker, &report()] {
        assert!(!seen.contains(PASSPHRASE), "the passphrase leaked: {seen}");
    }
    for environment in [&probe, &worker] {
        for key in ["EFFIGY_SECRET_PASSPHRASE", "EFFIGY_INTERNAL_SECRET_GRANT"] {
            assert!(!environment.contains(key), "`{key}` reached a workload");
        }
    }

    let stop = run_fixture_cli(
        "host process passphrase dev stop",
        &mut plain.command(&cleanup, &["dev", "stop"]),
    );
    assert_success(stop);
    let status = dev.wait_with_output().expect("wait for the session client");
    assert!(status.status.success(), "session exit: {}", report());
    for pid_file in [&plain.api_pid, &plain.worker_pid] {
        assert_host_process_stopped(pid_file, &report);
    }
    cleanup.checkouts.clear();
    stop_private_gateway(
        &mut gateway_cleanup,
        &effects,
        &foreign_ca,
        &private_gateway,
        "host process passphrase",
    );
}

/// The same session over an environment an explicit `container up` already
/// started: it borrows it, and closing the session leaves the environment and
/// its host processes running (contract 053 §5). Placement is the
/// environment's property, so a container placement behaves the same way.
#[test]
fn managed_plain_environment_session_leaves_a_borrowed_environment_running() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let private_gateway = start_plain_environment_gateway(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        "borrowed plain environment",
    );
    let plain =
        PlainEnvironmentFixture::build(fixture.path(), &effects, &private_gateway, &foreign_ca);
    let cleanup = plain.cleanup();
    let report = || {
        format!(
            "docker={} api={}",
            fs::read_to_string(&plain.docker_log).unwrap_or_default(),
            fs::read_to_string(&plain.api_pid).unwrap_or_default()
        )
    };

    let up = run_fixture_cli(
        "borrowed plain environment container up",
        plain
            .command(&cleanup, &["container", "up", "--detach"])
            .env("FAKE_HEALTHY", &plain.healthy),
    );
    assert_success(up);
    wait_for_path_exists(&plain.api_pid, Duration::from_secs(60), "the host process");

    let output_path = fixture.path().join("borrowed-headless.log");
    let dev = plain
        .session(&cleanup, &output_path)
        .spawn_owned()
        .expect("spawn managed session");
    let dev_pid = dev.id();
    let deadline = Instant::now() + Duration::from_secs(120);
    while !fs::read_to_string(&output_path)
        .unwrap_or_default()
        .contains("[managed] started `dev`")
    {
        assert!(
            Instant::now() < deadline,
            "the session never started: {}",
            fs::read_to_string(&output_path).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(50));
    }
    let stop = run_fixture_cli(
        "borrowed plain environment dev stop",
        &mut plain.command(&cleanup, &["dev", "stop"]),
    );
    assert_success(stop);
    let status = dev.wait_with_output().expect("wait for the session client");
    assert!(
        status.status.success(),
        "the stopped session did not exit cleanly: {}",
        fs::read_to_string(&output_path).unwrap_or_default()
    );
    println!(
        "[fixture] borrowed plain environment session client: pid {dev_pid} exited ({})",
        status.status
    );
    report_session_processes_absent(&output_path, "borrowed plain environment");

    let api: u32 = fs::read_to_string(&plain.api_pid)
        .expect("recorded host process pid")
        .trim()
        .parse()
        .expect("host process pid");
    assert!(
        effigy_process::process_is_running(api),
        "a borrowed environment's host process survived the session's stop: {}",
        report()
    );
    println!(
        "[fixture] borrowed plain environment host process {api} keeps running after the session's stop"
    );
    let status_json = plain.container_cli(
        &cleanup,
        "borrowed plain environment status",
        &["status", "--json"],
    );
    assert!(
        status_json.status.success(),
        "container status failed: {}",
        String::from_utf8_lossy(&status_json.stderr)
    );
    let borrowed: Value =
        serde_json::from_slice(&status_json.stdout).expect("container status json");
    assert_eq!(
        borrowed["result"]["runtime_running"].as_bool(),
        Some(true),
        "the borrowed environment is left running: {borrowed}"
    );
    assert_eq!(
        borrowed["result"]["environment"]["record"]["state"].as_str(),
        Some("active"),
        "the borrowed environment keeps its active record: {borrowed}"
    );
    for process in borrowed["result"]["host_processes"]
        .as_array()
        .expect("host process rows")
    {
        assert_eq!(
            process["state"].as_str(),
            Some("running"),
            "a borrowed environment's host process keeps running: {process}"
        );
    }
    let down = plain.container_cli(
        &cleanup,
        "borrowed plain environment down",
        &["down", "--json"],
    );
    assert_success(down);
    for pid_file in [&plain.api_pid, &plain.worker_pid] {
        assert_host_process_stopped(pid_file, &report);
    }
    stop_private_gateway(
        &mut gateway_cleanup,
        &effects,
        &foreign_ca,
        &private_gateway,
        "borrowed plain environment",
    );
}

/// Regression (effigy#332, Acow #756). `container <env> up --detach` runs as a
/// step of a task. The environment-owned supervisor belongs to the
/// environment, not to that `up`: after the task exits it keeps restarting and
/// publishing its listener generation, reusing the port Effigy reserved, and
/// `down` settles it and releases the port.
#[test]
fn environment_owned_supervisor_outlives_the_task_that_started_it() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);
    let ca_path = private_gateway.join("ca/rootCA.pem");
    let routes_path = private_gateway.to_path_buf();

    let checkout = fixture.path().join("checkout");
    init_fixture_checkout(
        &checkout,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Task Lease Fixture",
        "task-lease-fixture@example.invalid",
    );

    let control = fixture.path().join("listener-control");
    fs::create_dir(&control).expect("listener control directory");
    let child_binary = std::env::current_exe().expect("integration test binary");
    let body = "task-lease-body";
    let domain = "task-lease.host.test";
    let profile = "fixture";
    let task = "fixture:up";
    let listener_run =
        "exec \"$FIXTURE_BINARY\" --ignored --exact managed_listener_fixture_child --nocapture";
    let task_run = format!("\"{EFFIGY}\" container web up --detach");
    let fixture_env = format!(
        "FIXTURE_BINARY = {}\nFIXTURE_BODY = {}\nFIXTURE_READINESS_DELAY_MS = \"0\"\nFIXTURE_PREVIOUS_PORT_FILE = {}\nFIXTURE_RESTART_FILE = {}\nFIXTURE_PAUSED_FILE = {}\nFIXTURE_CONTINUE_FILE = {}\nFIXTURE_READINESS_REFUSED_FILE = {}\n",
        toml_quote(&child_binary.display().to_string()),
        toml_quote(body),
        toml_quote(&control.join("previous-port").display().to_string()),
        toml_quote(&control.join("restart").display().to_string()),
        toml_quote(&control.join("listener-paused").display().to_string()),
        toml_quote(&control.join("continue-exit").display().to_string()),
        toml_quote(&control.join("readiness-refused").display().to_string()),
    );
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n\
         [containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n\
         [[containers.web.host_processes]]\nname = \"app\"\nrun = {listener_run}\nrestart = \"on-failure\"\nrestart_delay_ms = 100\n\n\
         [containers.web.host_processes.env]\n{fixture_env}\n\
         [containers.web.host_processes.listener]\nbind = \"127.0.0.1:0\"\n\n\
         [containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n\n\
         [containers.web.host_processes.listener.route]\ndomain = {domain}\ntls = true\n\n\
         [tasks.\"{task}\"]\ndurable = true\nrun = {task_run}\n",
        profile = toml_quote(profile),
        listener_run = toml_quote(listener_run),
        fixture_env = fixture_env,
        domain = toml_quote(domain),
        task = task,
        task_run = toml_quote(&task_run),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write task-owned listener config");
    crate::compose_migration::migrate_declared(&checkout);

    let cleanup = ManagedContainerCleanup::new(
        vec![checkout.clone()],
        home,
        private_gateway,
        &foreign_ca,
        &effects,
        docker_log,
    );
    let state_path = host_lifecycle::path(&checkout, "web", profile, "app");
    let log_path = state_path.with_file_name("app.log");

    // The task's step is the only thing that starts the environment. The task
    // runs with the same private fixture identity a container command would,
    // because its step runs one.
    let started = fixture_task_command(&checkout, &cleanup, &[task])
        .output_owned()
        .expect("run the starting task");
    let started_text = format!(
        "{}{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    assert!(
        started.status.success(),
        "the task that starts the environment failed: {started_text}\nlog={}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );
    // The task's custody is over: its lease is revoked, and the supervisor
    // still owns the listener because the environment owns it.
    let deadline = Instant::now() + Duration::from_secs(30);
    let first = wait_for_listener_generation(
        &state_path,
        &routes_path,
        domain,
        "",
        deadline.saturating_duration_since(Instant::now()),
    );
    let first_address = first["address"]
        .as_str()
        .expect("first listener address")
        .parse::<SocketAddr>()
        .expect("first listener socket address");
    assert_ne!(first_address.port(), 0);
    // Publication precedes asynchronous proxy consumption. Both witnesses
    // share the original readiness window rather than starting another one.
    wait_for_listener_https(https_address, &ca_path, domain, &first, body, deadline);

    // A generation that ends after the task's lease is gone still settles its
    // own route and restarts: both are endpoint-store work.
    fs::write(control.join("restart"), "restart\n").expect("ask the listener to restart");
    wait_for_path_exists(
        &control.join("listener-paused"),
        Duration::from_secs(30),
        "the first listener generation to release its port",
    );
    fs::write(control.join("continue-exit"), "exit\n").expect("let the generation exit");
    let deadline = Instant::now() + Duration::from_secs(60);
    let successor = wait_for_listener_generation(
        &state_path,
        &routes_path,
        domain,
        first["generation"].as_str().unwrap(),
        deadline.saturating_duration_since(Instant::now()),
    );
    assert_eq!(
        successor["address"], first["address"],
        "a restart reuses the port Effigy reserved"
    );
    assert_ne!(
        successor["process"]["identity"]["pid"], first["process"]["identity"]["pid"],
        "the successor must be a fresh listener process"
    );
    wait_for_listener_https(https_address, &ca_path, domain, &successor, body, deadline);
    let log = fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        !log.contains("is not a valid run request"),
        "a supervisor store failure never reads as an invalid request: {log}"
    );

    // `down` settles the run through the kernel and releases the reserved port.
    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    let down_text = format!(
        "{}{}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(
        down.status.success(),
        "`container web down` failed: {down_text}"
    );
    assert!(
        RouteTable::load(&routes_path)
            .expect("route table")
            .lookup(domain)
            .is_none(),
        "down withdraws the listener route: {down_text}"
    );
    assert_eq!(
        read_json_file(&state_path)["status"],
        "stopped",
        "down records the terminal listener state"
    );
}

const HOST_SECRET: &str = "postgres://wrapped-host-value";
const HOST_PASSPHRASE: &str = "wrapped-host-passphrase";

/// The access a session opens its vault with.
#[derive(Clone, Copy, PartialEq)]
enum VaultAccess {
    LocalDevKey,
    Environment,
    Typed,
}

/// A `dev` session that used only the local-dev key.
#[test]
fn a_wrapped_host_process_gets_its_secrets_from_the_local_dev_key() {
    prove_wrapped_host_process_secrets(VaultAccess::LocalDevKey);
}

/// A headless session with only `EFFIGY_SECRET_PASSPHRASE`.
#[test]
fn a_wrapped_host_process_gets_its_secrets_from_a_supplied_passphrase() {
    prove_wrapped_host_process_secrets(VaultAccess::Environment);
}

/// A session whose passphrase was typed once at its terminal.
#[test]
fn a_wrapped_host_process_gets_its_secrets_from_a_typed_passphrase() {
    prove_wrapped_host_process_secrets(VaultAccess::Typed);
}

/// Declares `secrets = "required"` on the `api` host process only, lets it
/// restart, and writes a fixture vault.
fn declare_host_process_secrets(plain: &PlainEnvironmentFixture, local_dev_key: bool) {
    let manifest_path = plain.checkout.join("effigy.toml");
    let manifest = fs::read_to_string(&manifest_path).expect("session manifest");
    let (before, api) = manifest
        .split_once("name = \"api\"\n")
        .expect("the api host process");
    let api = api.replacen(
        "restart = \"never\"",
        "restart = \"on-failure\"\nrestart_delay_ms = 10",
        1,
    );
    fs::write(
        &manifest_path,
        format!(
            r#"{before}name = "api"
secrets = "required"
{api}
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.database_url]
required = true
targets = ["tasks"]
"#
        ),
    )
    .expect("write session manifest");

    let mut payload = effigy_secrets::VaultPlaintextPayload::empty();
    payload.records.insert(
        "database_url".to_owned(),
        effigy_secrets::VaultSecretRecord::new(effigy_secrets::SecretValue::new(HOST_SECRET)),
    );
    let vault = plain.checkout.join(".effigy/secrets/local.vault");
    fs::create_dir_all(vault.parent().expect("vault parent")).expect("vault directory");
    let envelope = if local_dev_key {
        let key = effigy_secrets::LocalDevUnlockKey::generate().expect("local-dev key");
        effigy_test_support::write_private_fixture(
            &effigy_secrets::local_dev_unlock_key_path(&vault),
            key.expose(),
        )
        .expect("write local-dev key");
        payload.encrypt_with_passphrase_and_local_dev_key(HOST_PASSPHRASE, &key)
    } else {
        payload.encrypt_with_passphrase(HOST_PASSPHRASE)
    };
    fs::write(
        &vault,
        envelope
            .expect("encrypt vault")
            .to_json_pretty()
            .expect("serialize vault"),
    )
    .expect("write vault");
}

/// Every file under `root` that holds one of `needles`.
fn files_holding(root: &Path, needles: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(entry.path());
            } else if kind.is_file() {
                let bytes = fs::read(entry.path()).unwrap_or_default();
                if needles.iter().any(|needle| {
                    bytes
                        .windows(needle.len())
                        .any(|window| window == needle.as_bytes())
                }) {
                    found.push(entry.path());
                }
            }
        }
    }
    found
}

fn clear_vault_sources(command: &mut Command) {
    for key in [
        "EFFIGY_SECRET_PASSPHRASE",
        "EFFIGY_TEST_SECRETS_PASSPHRASE",
        "EFFIGY_INTERNAL_SECRET_GRANT",
    ] {
        command.env_remove(key);
    }
    command.stdin(Stdio::null());
}

/// Runs the session, crashes the wrapped process once, restarts it by name and
/// reads everything the session left behind.
fn prove_wrapped_host_process_secrets(access: VaultAccess) {
    use std::io::{Read as _, Write as _};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::process::CommandExt as _;

    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let scope = "host process secrets";
    let private_gateway = start_plain_environment_gateway(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        scope,
    );
    // What the processes saw goes outside the tree the leak scan reads.
    let seen = effigy_test_support::Fixture::workspace("host-secret-seen-").expect("seen");
    let seen = seen.path().canonicalize().expect("canonical seen");
    let quoted = seen.display().to_string();
    let plain = PlainEnvironmentFixture::build_with(
        fixture.path(),
        &effects,
        &private_gateway,
        &foreign_ca,
        // The first generation crashes; each later one stays up.
        &format!(
            "n=$(ls '{quoted}' | grep -c '^api-env'); \
             /bin/ps -axww -o args= > '{quoted}/argv-'$n; \
             /usr/bin/env > '{quoted}/api-env-'$n; \
             printf 'api saw %s\\n' \"$DATABASE_URL\"; \
             [ $n = 0 ] && exit 3; \
             echo $$ > \"$API_PID_FILE\"; exec sleep 120"
        ),
        &format!(
            "/usr/bin/env > '{quoted}/worker-env'; echo $$ > \"$WORKER_PID_FILE\"; exec sleep 120"
        ),
    );
    declare_host_process_secrets(&plain, access == VaultAccess::LocalDevKey);
    let mut cleanup = plain.cleanup();
    let output_path = fixture.path().join("dev-headless.log");
    let api_log = plain
        .checkout
        .join(".effigy/runtime/host-processes/web/api.log");
    let report = || {
        format!(
            "stdout={} stderr={} api={}",
            fs::read_to_string(&output_path).unwrap_or_default(),
            fs::read_to_string(output_path.with_extension("err")).unwrap_or_default(),
            fs::read_to_string(&api_log).unwrap_or_default(),
        )
    };
    let wait_for_file = |path: &Path| {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !path.exists() {
            assert!(
                Instant::now() < deadline,
                "{} never appeared: {}",
                path.display(),
                report()
            );
            thread::sleep(Duration::from_millis(50));
        }
    };

    let mut command = plain.session(&cleanup, &output_path);
    clear_vault_sources(&mut command);
    let mut terminal = None;
    match access {
        VaultAccess::Environment => {
            command.env("EFFIGY_SECRET_PASSPHRASE", HOST_PASSPHRASE);
        }
        VaultAccess::Typed => {
            let pty = nix::pty::openpty(None, None).expect("open private PTY");
            command.stdin(Stdio::from(pty.slave));
            // SAFETY: async-signal-safe calls in the forked child; descriptor 0
            // is the slave this child was given as its stdin.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            terminal = Some(fs::File::from(pty.master));
        }
        VaultAccess::LocalDevKey => {}
    }
    let dev = if terminal.is_some() {
        command.spawn_owned_preserving_group()
    } else {
        command.spawn_owned()
    }
    .expect("spawn managed session");
    if let Some(mut terminal) = terminal {
        // The prompt discards what was typed before it, so wait for it.
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut shown = String::new();
        while !shown.contains("Vault passphrase") {
            assert!(Instant::now() < deadline, "no prompt: {shown}{}", report());
            let mut ready = libc::pollfd {
                fd: terminal.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one initialized descriptor record and its valid count.
            if unsafe { libc::poll(&mut ready, 1, 100) } > 0 {
                let mut buffer = [0_u8; 1024];
                let read = terminal.read(&mut buffer).expect("read the prompt");
                shown.push_str(&String::from_utf8_lossy(&buffer[..read]));
            }
        }
        terminal
            .write_all(format!("{HOST_PASSPHRASE}\n").as_bytes())
            .expect("type the passphrase");
        // A session leader cannot exit while its terminal holds unread output.
        thread::spawn(move || {
            let mut buffer = [0_u8; 1024];
            while matches!(terminal.read(&mut buffer), Ok(read) if read > 0) {}
        });
    }

    wait_for_file(&plain.api_pid);
    wait_for_file(&plain.worker_pid);
    let crashed = fs::read_to_string(seen.join("api-env-0")).expect("first generation");
    let restarted = fs::read_to_string(seen.join("api-env-1")).expect("restarted generation");
    let worker = fs::read_to_string(seen.join("worker-env")).expect("worker environment");

    // A named restart opens the vault with its own access. The local-dev key
    // is a `dev` session's factor, so without a passphrase it refuses and the
    // running generation is left alone.
    let api_pid = fs::read_to_string(&plain.api_pid).expect("api pid");
    let mut locked = container_command_for_env(&plain.checkout, &cleanup, "web");
    clear_vault_sources(&mut locked);
    let locked = run_fixture_cli(scope, locked.args(["restart", "api"]));
    let refusal = String::from_utf8_lossy(&locked.stderr).into_owned();
    assert!(!locked.status.success(), "{refusal}");
    assert!(refusal.contains("effigy secrets unlock"), "{refusal}");
    assert_eq!(fs::read_to_string(&plain.api_pid).unwrap(), api_pid);
    assert!(!seen.join("api-env-2").exists());

    let mut restart = container_command_for_env(&plain.checkout, &cleanup, "web");
    clear_vault_sources(&mut restart);
    let restart = run_fixture_cli(
        scope,
        restart
            .args(["restart", "api", "--json"])
            .env("EFFIGY_SECRET_PASSPHRASE", HOST_PASSPHRASE),
    );
    assert!(restart.status.success(), "restart: {}", report());
    wait_for_file(&seen.join("api-env-2"));
    let replaced = fs::read_to_string(seen.join("api-env-2")).expect("replaced generation");

    for environment in [&crashed, &restarted, &replaced] {
        assert!(
            environment.contains(&format!("DATABASE_URL={HOST_SECRET}")),
            "a generation started without its secret: {}",
            report()
        );
    }
    assert!(!worker.contains(HOST_SECRET) && !worker.contains("DATABASE_URL"));
    for environment in [&crashed, &restarted, &replaced, &worker] {
        for forbidden in [
            HOST_PASSPHRASE,
            "EFFIGY_SECRET_PASSPHRASE",
            "EFFIGY_INTERNAL_",
        ] {
            assert!(!environment.contains(forbidden), "`{forbidden}` reached it");
        }
    }
    for generation in 0..3 {
        let argv = fs::read_to_string(seen.join(format!("argv-{generation}"))).expect("argv");
        assert!(!argv.is_empty());
        assert!(!argv.contains(HOST_SECRET) && !argv.contains(HOST_PASSPHRASE));
    }
    assert!(
        report().contains("api saw [REDACTED]"),
        "captured output is redacted: {}",
        report()
    );
    let status = plain.container_cli(&cleanup, scope, &["status", "--json"]);
    for output in [&status, &restart] {
        for bytes in [&output.stdout, &output.stderr] {
            let text = String::from_utf8_lossy(bytes);
            assert!(!text.contains(HOST_SECRET) && !text.contains(HOST_PASSPHRASE));
        }
    }

    let stop = run_fixture_cli(scope, &mut plain.command(&cleanup, &["dev", "stop"]));
    assert_success(stop);
    let ended = dev.wait_with_output().expect("wait for the session client");
    assert!(ended.status.success(), "session exit: {}", report());
    for pid_file in [&plain.api_pid, &plain.worker_pid] {
        assert_host_process_stopped(pid_file, &report);
    }
    // State, receipts, journals and logs, for the checkout and the home.
    assert_eq!(
        files_holding(fixture.path(), &[HOST_SECRET, HOST_PASSPHRASE]),
        Vec::<PathBuf>::new()
    );
    cleanup.checkouts.clear();
    stop_private_gateway(
        &mut gateway_cleanup,
        &effects,
        &foreign_ca,
        &private_gateway,
        scope,
    );
}

/// With no access and no terminal nothing starts, for a session and for an
/// explicit bring-up, and the refusal names the next command. The local-dev key
/// alone does not open task secrets for `container up`.
#[test]
fn host_process_secrets_without_access_refuse_before_anything_starts() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let scope = "host process secrets without access";
    let private_gateway = start_plain_environment_gateway(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        scope,
    );
    let plain =
        PlainEnvironmentFixture::build(fixture.path(), &effects, &private_gateway, &foreign_ca);
    let cleanup = plain.cleanup();
    for local_dev_key in [false, true] {
        if local_dev_key {
            fs::remove_file(plain.checkout.join(".effigy/secrets/local.vault")).unwrap();
            let manifest = plain.checkout.join("effigy.toml");
            let text = fs::read_to_string(&manifest).unwrap();
            let text = text.split("\n[secrets]").next().unwrap();
            fs::write(
                &manifest,
                text.replacen("secrets = \"required\"\n", "", 1)
                    .replacen("restart = \"on-failure\"", "restart = \"never\"", 1)
                    .replacen("\nrestart_delay_ms = 10", "", 1),
            )
            .unwrap();
        }
        declare_host_process_secrets(&plain, local_dev_key);
        let mut attempts = vec![vec!["container", "web", "up", "--detach"]];
        if !local_dev_key {
            attempts.push(vec!["dev", "--headless"]);
        }
        for args in attempts {
            let mut command = plain.command(&cleanup, &args);
            clear_vault_sources(&mut command);
            command.env("FAKE_HEALTHY", &plain.healthy);
            let output = run_fixture_cli(scope, &mut command);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{args:?}: {stderr}");
            assert!(
                stderr.contains("effigy secrets unlock")
                    && stderr.contains("EFFIGY_SECRET_PASSPHRASE"),
                "{args:?}: {stderr}"
            );
            assert!(!plain.api_pid.exists() && !plain.worker_pid.exists());
            let docker = fs::read_to_string(&plain.docker_log).unwrap_or_default();
            assert!(!docker.contains(" up "), "{args:?}: {docker}");
        }
    }
    drop(cleanup);
    stop_private_gateway(
        &mut gateway_cleanup,
        &effects,
        &foreign_ca,
        &private_gateway,
        scope,
    );
}
