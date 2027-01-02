use std::ffi::OsString;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use effigy_test_support::process::{FixtureCommandExt, OwnedChild};
use serde_json::Value;

use super::{fixture_sweep, host_lifecycle, route_table::RouteTable};

pub(crate) mod fake_docker;
pub(crate) mod gateway;
pub(crate) mod listener_fixture;

pub(crate) use fake_docker::*;
pub(crate) use gateway::*;
pub(crate) use listener_fixture::*;

pub(crate) const EFFIGY: &str = env!("CARGO_BIN_EXE_effigy");

// Container-facing CLI fixtures need an external shared parent on macOS.
pub(crate) fn managed_host_fixture() -> effigy_test_support::Fixture {
    effigy_test_support::Fixture::short_home("gw-").expect("owned external managed host fixture")
}

/// One shared stand for private-gateway tests: owns the fixture root,
/// host-effect sentinels, fake Docker, private home, foreign CA, and gateway
/// cleanup in explicit teardown order (effigy#617).
///
/// Field declaration order IS drop order:
/// 1. `gateway_cleanup` stops every tracked private gateway while the
///    sentinels, foreign CA, and fixture directory still exist.
/// 2. `fixture` removes the temporary directory only after every tracked
///    gateway (and any `ManagedContainerCleanup` declared after this stand)
///    has stopped.
pub(crate) struct GatewayFixture {
    pub(crate) gateway_cleanup: GatewayCleanup,
    pub(crate) effects: HostEffectSentinels,
    pub(crate) home: PathBuf,
    pub(crate) foreign_ca: PathBuf,
    pub(crate) docker_log: PathBuf,
    pub(crate) gateway: PathBuf,
    pub(crate) https_addr: Option<SocketAddr>,
    pub(crate) proxy_addr: Option<SocketAddr>,
    pub(crate) fixture: effigy_test_support::Fixture,
}

impl GatewayFixture {
    /// Bare stand with host-effect sentinels, foreign CA, and gateway cleanup
    /// (no fake Docker or running gateway yet).
    pub(crate) fn bare() -> Self {
        let fixture = managed_host_fixture();
        let effects = HostEffectSentinels::new(fixture.path());
        let home = fixture.path().join("home");
        private_directory(&home);
        let foreign_ca = fixture.path().join("foreign-ca");
        private_directory(&foreign_ca);
        let gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
        let docker_log = fixture.path().join("docker-fixture.log");
        Self {
            gateway_cleanup,
            effects,
            home,
            foreign_ca,
            docker_log,
            gateway: PathBuf::new(),
            https_addr: None,
            proxy_addr: None,
            fixture,
        }
    }

    /// Stand with the unified fake Docker installed and a running private
    /// managed-listener gateway.
    pub(crate) fn with_gateway() -> Self {
        let mut stand = Self::bare();
        write_fake_docker(&stand.bin_dir().join("docker"));
        let (gateway, https_addr, proxy_addr) = start_managed_listener_gateway_addresses(
            stand.fixture.path(),
            &stand.effects,
            &stand.foreign_ca,
            &mut stand.gateway_cleanup,
        );
        stand.gateway = gateway;
        stand.https_addr = Some(https_addr);
        stand.proxy_addr = Some(proxy_addr);
        stand
    }

    /// Stand with the unified fake Docker installed and a running
    /// plain-environment private gateway (reporting control CLI PIDs).
    pub(crate) fn with_plain_gateway(scope: &str) -> Self {
        let mut stand = Self::bare();
        write_fake_docker(&stand.bin_dir().join("docker"));
        stand.gateway = start_plain_environment_gateway(
            stand.fixture.path(),
            &stand.effects,
            &stand.foreign_ca,
            &mut stand.gateway_cleanup,
            scope,
        );
        stand
    }

    pub(crate) fn path(&self) -> &Path {
        self.fixture.path()
    }

    pub(crate) fn bin_dir(&self) -> PathBuf {
        self.effects.bin_dir()
    }

    pub(crate) fn ca_path(&self) -> PathBuf {
        self.gateway.join("ca/rootCA.pem")
    }

    pub(crate) fn https_addr(&self) -> SocketAddr {
        self.https_addr.expect("private gateway was started")
    }

    pub(crate) fn proxy_addr(&self) -> SocketAddr {
        self.proxy_addr.expect("private gateway was started")
    }

    pub(crate) fn container_cleanup(&self, checkouts: Vec<PathBuf>) -> ManagedContainerCleanup {
        self.container_cleanup_with_home(checkouts, self.home.clone())
    }

    pub(crate) fn container_cleanup_with_home(
        &self,
        checkouts: Vec<PathBuf>,
        home: PathBuf,
    ) -> ManagedContainerCleanup {
        ManagedContainerCleanup::new(
            checkouts,
            home,
            self.gateway.clone(),
            &self.foreign_ca,
            &self.effects,
            self.docker_log.clone(),
        )
    }

    pub(crate) fn stop_gateway(&mut self, scope: &str) {
        stop_private_gateway(
            &mut self.gateway_cleanup,
            &self.effects,
            &self.foreign_ca,
            &self.gateway,
            scope,
        );
    }
}

pub(crate) fn print_listener_owners() {
    for (program, args) in [
        ("lsof", vec!["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"]),
        ("ss", vec!["-tanp"]),
    ] {
        match Command::new(program).args(args).output_owned() {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                println!(
                    "listener owner inventory ({program}) status={}:\n{stdout}\nstderr: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                #[cfg(target_os = "linux")]
                if program == "lsof" {
                    for pid in stdout.lines().filter_map(|line| line.strip_prefix('p')) {
                        if let Ok(pid) = pid.parse::<u32>() {
                            println!(
                                "listener owner {pid} cwd: {:?}",
                                fs::read_link(format!("/proc/{pid}/cwd"))
                            );
                        }
                    }
                }
            }
            Err(error) => println!("listener owner inventory ({program}) unavailable: {error}"),
        }
    }
}

pub(crate) fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create fixture directory");
    for entry in fs::read_dir(src).expect("read fixture source") {
        let entry = entry.expect("fixture entry");
        let dest = dst.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_all(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), &dest).expect("copy fixture file");
        }
    }
}

pub(crate) fn command_text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

pub(crate) fn private_root(parent: &Path, name: &str) -> PathBuf {
    let root = parent.join(name);
    private_directory(&root);
    fs::canonicalize(root).expect("canonical private root")
}

/// Create a fixture directory whose mode is stated rather than inherited from
/// the ambient umask. A Linux caller with umask `0002` would otherwise get a
/// group-writable directory, which private-root rules refuse.
pub(crate) fn private_directory(path: &Path) {
    fs::create_dir(path).expect("create fixture directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("fixture directory mode");
    }
}

pub(crate) fn toml_quote(value: &str) -> String {
    serde_json::to_string(value).expect("TOML basic string encoding")
}

pub(crate) fn git(checkout: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(checkout)
        .output()
        .expect("run fixture git command");
    assert!(
        output.status.success(),
        "fixture git {:?} failed: stdout={} stderr={}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Initialize a disposable git checkout seeded with `compose.yml` (if provided)
/// and a minimal `effigy.toml` naming `default_env`.
pub(crate) fn init_fixture_checkout(
    checkout: &Path,
    default_env: &str,
    compose_yml: Option<&str>,
    git_user: &str,
    git_email: &str,
) {
    fs::create_dir(checkout).expect("fixture checkout");
    let mut staged = Vec::new();
    if let Some(compose) = compose_yml {
        fs::write(checkout.join("compose.yml"), compose).expect("write fixture compose file");
        staged.push("compose.yml");
    }
    fs::write(
        checkout.join("effigy.toml"),
        format!("[containers]\ndefault = {}\n", toml_quote(default_env)),
    )
    .expect("seed manifest before git commit");
    staged.push("effigy.toml");
    git(checkout, &["init", "--initial-branch=main"]);
    git(checkout, &["config", "user.name", git_user]);
    git(checkout, &["config", "user.email", git_email]);
    git(checkout, &{
        let mut args = vec!["add"];
        args.extend(staged);
        args
    });
    git(checkout, &["commit", "-m", "fixture base"]);
}

pub(crate) struct ManagedContainerCleanup {
    pub(crate) checkouts: Vec<PathBuf>,
    pub(crate) home: PathBuf,
    pub(crate) private_gateway: PathBuf,
    pub(crate) foreign_ca: PathBuf,
    pub(crate) effects_path: OsString,
    pub(crate) mkcert: PathBuf,
    pub(crate) effect_log: PathBuf,
    pub(crate) mkcert_calls: PathBuf,
    pub(crate) docker_log: PathBuf,
}

impl ManagedContainerCleanup {
    pub(crate) fn new(
        checkouts: Vec<PathBuf>,
        home: PathBuf,
        private_gateway: PathBuf,
        foreign_ca: &Path,
        effects: &HostEffectSentinels,
        docker_log: PathBuf,
    ) -> Self {
        Self {
            checkouts,
            home,
            private_gateway,
            foreign_ca: foreign_ca.to_path_buf(),
            effects_path: effects.env_path.clone(),
            mkcert: effects.private_mkcert.clone(),
            effect_log: effects.log.clone(),
            mkcert_calls: effects.mkcert_calls.clone(),
            docker_log,
        }
    }
}

impl Drop for ManagedContainerCleanup {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "private Docker adapter log: {}",
                fs::read_to_string(&self.docker_log).unwrap_or_default()
            );
        }
        // A settled generation clears its own record during `down`, so the
        // recorded groups are captured first and swept after the stop.
        let recorded = fixture_sweep::snapshot_checkouts(&self.checkouts);
        for checkout in &self.checkouts {
            // Best-effort: down every declared environment, so manifests with
            // several environments still leave nothing running behind.
            let environments =
                effigy_manifest::load_task_manifest_with_inspection(&checkout.join("effigy.toml"))
                    .map(|loaded| {
                        loaded
                            .manifest
                            .containers
                            .iter()
                            .flat_map(|containers| containers.environments.keys().cloned())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
            for environment in environments {
                let mut child = container_command_for_env(checkout, self, &environment);
                child
                    .args(["down", "--json"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                if let Ok(mut child) = child.spawn_owned() {
                    let _ = child.wait();
                }
            }
        }
        fixture_sweep::terminate_records(&recorded);
    }
}

/// The headless managed supervisor stays alive while its session runs and its
/// lifecycle child outlives the test on panic, so the guard stops the whole
/// owned process tree on drop.
pub(crate) struct ManagedSupervisor(pub(crate) OwnedChild);

pub(crate) fn container_command_for_env(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    environment: &str,
) -> Command {
    let mut command = fixture_task_command_for_env(checkout, cleanup, environment, &[]);
    command.args(["container", environment]);
    command
}

/// One private fixture environment command with the caller's own arguments.
/// A container command and a managed task start from the same identity: the
/// private home, the fake backend, the effect sentinels and the exact-owned
/// proof the fake adapter reports.
pub(crate) fn fixture_task_command(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    args: &[&str],
) -> Command {
    fixture_task_command_for_env(checkout, cleanup, "web", args)
}

pub(crate) fn fixture_task_command_for_env(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    environment: &str,
    args: &[&str],
) -> Command {
    // These are fixture setup effects, before writing exact-owned backend proofs.
    fs::create_dir_all(checkout.join(".effigy")).expect("private fake runtime state");
    effigy_core::worktree_scope::prepare_checkout_token(checkout).expect("fixture identity");
    let policy = effigy_containers::load_container_policy(checkout, Some(environment))
        .expect("private declared container policy");
    let mut labels = serde_json::json!({
        "com.docker.compose.project": policy.project_name,
        "com.docker.compose.service": policy.primary_service,
        "com.docker.compose.oneoff": "False",
        "com.effigy.checkout": fs::canonicalize(checkout).expect("private checkout"),
    });
    if let Some(scope) = effigy_core::worktree_scope::resolve(checkout).expect("private scope") {
        if let Ok(token) = fs::read_to_string(
            scope
                .token_dir
                .join(effigy_core::worktree_scope::SCOPE_FILE),
        ) {
            labels["com.effigy.scope"] = serde_json::json!(token.trim());
        }
    }
    let proof = serde_json::json!({
        "Id": "a".repeat(64),
        "Name": format!("/{}-{}-1", policy.project_name, policy.primary_service),
        "State": {"Status": "running", "Running": true},
        "Config": {"Labels": labels}, "NetworkSettings": {"Ports": {}},
    });
    let mut command = fixture_environment_command(checkout, cleanup);
    command
        .env("FAKE_OWNED_CONTAINER", proof.to_string())
        .env(
            "FAKE_OWNED_ACTIVE",
            checkout.join(".effigy/private-fake-active"),
        )
        .args(args)
        .env_remove("EFFIGY_MANAGED_HEADLESS");
    command
}

/// Apply the shared private fixture environment (home, backend, effect
/// sentinels, gateway root, and fake Docker log) to any Effigy command.
pub(crate) fn apply_fixture_env(
    command: &mut Command,
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
) {
    command
        .current_dir(checkout)
        .env("HOME", &cleanup.home)
        .env("EFFIGY_TEST_CONTAINERS_HOME", cleanup.home.join(".effigy"))
        .env("PATH", &cleanup.effects_path)
        .env("EFFIGY_COMPOSE_BACKEND", "docker")
        .env(
            "EFFIGY_GATEWAY_PRIVATE_STATE_ROOT",
            &cleanup.private_gateway,
        )
        .env("EFFIGY_GATEWAY_MKCERT_BIN", &cleanup.mkcert)
        .env("EFFECT_LOG", &cleanup.effect_log)
        .env("MKCERT_CALLS", &cleanup.mkcert_calls)
        .env("CAROOT", &cleanup.foreign_ca)
        .env("FOREIGN_CAROOT", &cleanup.foreign_ca)
        .env("FAKE_DOCKER_LOG", &cleanup.docker_log);
}

/// One private fixture environment: a home, backend, effect sentinels and
/// gateway root, with the caller's own arguments.
pub(crate) fn fixture_environment_command(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
) -> Command {
    let mut command = Command::new(EFFIGY);
    command
        .env_clear()
        .env("TMPDIR", std::env::temp_dir())
        .env("TMP", std::env::temp_dir())
        .env("TEMP", std::env::temp_dir());
    apply_fixture_env(&mut command, checkout, cleanup);
    command
}

pub(crate) fn container_command(checkout: &Path, cleanup: &ManagedContainerCleanup) -> Command {
    container_command_for_env(checkout, cleanup, "web")
}

// The fake backend derives its ownership proof from the actual Compose up,
// after Effigy has prepared the checkout identity.
pub(crate) fn fresh_container_command(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
) -> Command {
    let scope = effigy_core::worktree_scope::resolve(checkout)
        .unwrap()
        .unwrap();
    let mut command = fixture_environment_command(checkout, cleanup);
    command
        .env(
            "FAKE_DYNAMIC_PROOF",
            checkout.join(".effigy/private-fake-proof.json"),
        )
        .env(
            "FAKE_OWNED_ACTIVE",
            checkout.join(".effigy/private-fake-active"),
        )
        .env("FAKE_CHECKOUT", fs::canonicalize(checkout).unwrap())
        .env(
            "FAKE_SCOPE_FILE",
            scope
                .token_dir
                .join(effigy_core::worktree_scope::SCOPE_FILE),
        );
    command
}

pub(crate) fn spawn_container_cli(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    args: &[&str],
) -> OwnedChild {
    container_command(checkout, cleanup)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_owned()
        .expect("spawn public container CLI")
}

pub(crate) fn run_container_cli(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    args: &[&str],
) -> Output {
    run_container_cli_with_env(checkout, cleanup, args, &[])
}

pub(crate) fn run_container_cli_with_env(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    args: &[&str],
    env: &[(&str, &str)],
) -> Output {
    container_command(checkout, cleanup)
        .args(args)
        .envs(env.iter().copied())
        .output_owned()
        .expect("run public container CLI")
}

/// Run one fixture CLI child, reporting its exact pid and exit: every process a
/// fixture starts leaves a receipt naming the pid and what became of it
/// (effigy#493).
pub(crate) fn run_fixture_cli(scope: &str, command: &mut Command) -> Output {
    // Capture the child's own output exactly as `output_owned` does, while
    // keeping the retained leader so its pid can be reported.
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn_owned().expect("spawn fixture CLI");
    let pid = child.id();
    let output = child.wait_with_output().expect("wait for fixture CLI");
    println!(
        "[fixture] {scope}: pid {pid} exited ({}, code {:?})",
        output.status,
        output.status.code()
    );
    output
}

pub(crate) fn parse_json_success(output: Output) -> Value {
    assert_success(output.clone());
    let value = serde_json::from_slice::<Value>(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "expected one JSON result, got {error}; stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    if value["schema"] == "effigy.command.v1" {
        value["result"].clone()
    } else {
        value
    }
}

pub(crate) fn assert_success(output: Output) {
    assert!(
        output.status.success(),
        "command failed ({:?}): stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

pub(crate) fn read_json_file(path: &Path) -> Value {
    if path.to_string_lossy().ends_with(".listener.json") {
        assert!(
            !path.exists(),
            "current supervisors publish lifecycle effects, not {}",
            path.display()
        );
        return host_lifecycle::at_path(path)
            .unwrap_or_else(|| panic!("no lifecycle observation for {}", path.display()));
    }
    host_lifecycle::read(path).unwrap_or_else(|| panic!("state {} is unavailable", path.display()))
}

pub(crate) fn wait_for_listener_generation(
    path: &Path,
    route_table_path: &Path,
    route_domain: &str,
    previous: &str,
    timeout: Duration,
) -> Value {
    let log_path = path.with_file_name(
        path.file_name()
            .expect("listener state filename")
            .to_string_lossy()
            .replace(".listener.json", ".log"),
    );
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(state) = host_lifecycle::read(path) {
            if state["status"] == "ready" && state["generation"] != previous {
                if let Ok(routes) = RouteTable::load(route_table_path) {
                    if routes.lookup(route_domain).is_some_and(|route| {
                        route.target.as_deref() == state["address"].as_str()
                            && route.managed_listener.as_ref().is_some_and(|owner| {
                                Some(owner.generation.as_str()) == state["generation"].as_str()
                                    && serde_json::to_value(owner).ok().as_ref()
                                        == Some(&state["route_owner"])
                            })
                    }) {
                        return state;
                    }
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "successor generation did not become ready: state={:?}; log={:?}; routes={:?}",
            host_lifecycle::read(path),
            fs::read_to_string(&log_path),
            RouteTable::load(route_table_path)
        );
        thread::sleep(Duration::from_millis(25));
    }
}

pub(crate) fn wait_for_file_contains(path: &Path, expected: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let content = fs::read_to_string(path).unwrap_or_default();
        if content.contains(expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{} did not contain {:?}; current content: {:?}",
            path.display(),
            expected,
            content
        );
        thread::sleep(Duration::from_millis(25));
    }
}

pub(crate) fn wait_for_path_exists(path: &Path, timeout: Duration, label: &str) {
    let deadline = Instant::now() + timeout;
    while !path.exists() && host_lifecycle::at_path(path).is_none() {
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        thread::sleep(Duration::from_millis(25));
    }
}

pub(crate) fn wait_for_process_exit(pid: u32, timeout: Duration, message: &str) {
    let deadline = Instant::now() + timeout;
    while effigy_process::process_is_running(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!effigy_process::process_is_running(pid), "{message}");
}

/// No published route may still name a superseded generation or its endpoint,
/// while the successor keeps the same scoped domain published.
pub(crate) fn assert_generation_withdrawn(
    route_table_path: &Path,
    domain: &str,
    state: &Value,
    successor: &Value,
    label: &str,
) {
    let table = RouteTable::load(route_table_path).expect("load published route table");
    let old_generation = state["generation"].as_str().expect("recorded generation");
    let old_address = state["address"]
        .as_str()
        .expect("recorded listener address");
    for route in table.routes.values() {
        assert!(
            route
                .managed_listener
                .as_ref()
                .is_none_or(|owner| owner.generation != old_generation),
            "{label}: a published route still records the superseded generation {old_generation}: {route:?}"
        );
        // The endpoint store retains a listener's reserved port across a
        // restart, so a route may still target it only when it names the
        // successor generation.
        if route.target.as_deref() == Some(old_address) {
            assert_eq!(
                route
                    .managed_listener
                    .as_ref()
                    .map(|owner| owner.generation.as_str()),
                successor["generation"].as_str(),
                "{label}: a route on the retained listener endpoint must name the successor generation: {route:?}"
            );
        }
    }
    let current = table
        .lookup(domain)
        .expect("the successor keeps the scoped domain published");
    assert_eq!(
        current
            .managed_listener
            .as_ref()
            .map(|owner| owner.generation.as_str()),
        successor["generation"].as_str(),
        "{label}: the published route names the successor generation"
    );
    assert_eq!(
        current.target.as_deref(),
        successor["address"].as_str(),
        "{label}: the published route targets the successor listener"
    );
}

/// At most the last `max` bytes of a fixture log, rounded to a UTF-8
/// boundary. Evidence stays bounded without flooding the runner's capture.
pub(crate) fn bounded_tail(path: &Path, max: usize) -> String {
    match fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let mut start = text.len().saturating_sub(max);
            while !text.is_char_boundary(start) {
                start += 1;
            }
            let mut tail = text[start..].to_owned();
            if start > 0 {
                tail.insert(0, '…');
            }
            tail
        }
        Err(error) => format!("<unreadable: {error}>"),
    }
}
