//! An ordinary managed listener is ready when its reserved port answers.
//!
//! Effigy waits for the reserved loopback address to answer the declared
//! readiness request, then publishes the route. These proofs run plain servers
//! that know nothing about Effigy beyond `HOST`/`PORT`: a plain
//! `python3 -m http.server` (as Underlay's `effigy profile:api` will), a shipped
//! bundle adapter that needs the report path and generation Effigy supplies and
//! whose report Effigy never reads, one that binds a different address and exits
//! before the reserved port opens, and a reserved port another process already
//! holds. Disposable loopback fixtures, a private gateway and a fake Docker
//! backend only; every child is stopped by the fixture that started it.
use super::fixture_sweep::read_live_process_identity;
use super::*;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};

pub(super) const LISTENER_NAME: &str = "web";

pub(super) fn listener_state_path(checkout: &Path, profile: &str, process: &str) -> PathBuf {
    host_lifecycle::path(checkout, "web", profile, process)
}

pub(super) fn listener_log_path(checkout: &Path, profile: &str, process: &str) -> PathBuf {
    listener_state_path(checkout, profile, process).with_file_name(format!("{process}.log"))
}

/// One route observation a proof may act on: the endpoint store answered and
/// the domain is published, the store answered and the domain has no route, or
/// the store could not answer at all.
#[derive(Debug)]
enum RouteObservation {
    Present(Box<Route>),
    Absent,
    Unreadable(String),
}

impl RouteObservation {
    /// The one-line note a timeout names. An unreadable store names its
    /// refusal, so the reader can tell a refused read from a missing route.
    fn note(&self) -> String {
        match self {
            Self::Present(route) => format!("published target {:?}", route.target),
            Self::Absent => "no route".to_owned(),
            Self::Unreadable(reason) => format!("unreadable: {reason}"),
        }
    }
}

fn observe_published_route(routes_path: &Path, domain: &str) -> RouteObservation {
    match RouteTable::load(routes_path) {
        Ok(table) => match table.lookup(domain) {
            Some(route) => RouteObservation::Present(Box::new(route.clone())),
            None => RouteObservation::Absent,
        },
        Err(error) => RouteObservation::Unreadable(error.to_string()),
    }
}

/// Poll the published route until a readable observation names one that
/// satisfies `wanted`. An unreadable store keeps the wait polling: the main
/// milestone run (f099a12f, effigy#554) showed one refused read settle a
/// republication proof that the store itself describes as retryable, and an
/// unknown never proves presence (effigy#554).
fn wait_for_published_route(
    routes_path: &Path,
    domain: &str,
    deadline: Instant,
    state_path: &Path,
    timeout_message: &str,
    wanted: impl Fn(&Route) -> bool,
) -> Route {
    loop {
        match observe_published_route(routes_path, domain) {
            RouteObservation::Present(route) if wanted(&route) => return *route,
            observation => assert!(
                Instant::now() < deadline,
                "{timeout_message}: last {} and state={:?}",
                observation.note(),
                read_json_file(state_path)
            ),
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Poll until a readable observation shows the route withdrawn. An unreadable
/// store never proves absence, so the wait keeps polling within its deadline
/// and names its last observation when it runs out (effigy#554).
fn wait_for_withdrawn_route(
    routes_path: &Path,
    domain: &str,
    deadline: Instant,
    state_path: &Path,
    timeout_message: &str,
) {
    loop {
        match observe_published_route(routes_path, domain) {
            RouteObservation::Absent => return,
            observation => assert!(
                Instant::now() < deadline,
                "{timeout_message}: last {} and state={:?}",
                observation.note(),
                read_json_file(state_path)
            ),
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Poll the typed lifecycle observation until it records what `wanted` names.
/// The supervisor publishes its route before its lifecycle effect, so a proof
/// that observed the route must also wait out this
/// write-ordering gap instead of reading the stale record once (effigy#554).
fn wait_for_listener_state(
    state_path: &Path,
    deadline: Instant,
    timeout_message: &str,
    wanted: impl Fn(&Value) -> bool,
) -> Value {
    loop {
        let state = read_json_file(state_path);
        if wanted(&state) {
            return state;
        }
        assert!(Instant::now() < deadline, "{timeout_message}: {state}");
        thread::sleep(Duration::from_millis(25));
    }
}

/// One private hybrid environment (one container service plus host processes)
/// whose host-process and listener declarations are `manifest_tail`.
pub(super) fn adapterless_environment(root: &Path, profile: &str, manifest_tail: &str) -> PathBuf {
    let checkout = root.join(profile);
    init_fixture_checkout(
        &checkout,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Adapterless Listener Fixture",
        "adapterless@example.invalid",
    );
    fs::write(
        checkout.join("effigy.toml"),
        format!(
            "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n{manifest_tail}",
            toml_quote(profile)
        ),
    )
    .expect("write adapterless manifest");
    crate::compose_migration::migrate_declared(&checkout);
    checkout
}

/// The listener declaration these proofs use: one plain server, a `/` readiness
/// request, no adapter environment and no report file.
pub(super) fn listener_declaration(domain: &str, bind: &str, timeout_secs: u64) -> String {
    format!(
        "[containers.web.host_processes.listener]\nbind = {}\n\n[containers.web.host_processes.listener.readiness]\npath = \"/\"\nstatus = 200\ntimeout_secs = {timeout_secs}\n\n[containers.web.host_processes.listener.route]\ndomain = {}\ntls = true\n",
        toml_quote(bind),
        toml_quote(domain)
    )
}

/// The fixture's own cleanup for one checkout: a private home, the fake
/// backend, the effect sentinels and the disposable gateway root.
fn adapterless_cleanup(
    effects: &HostEffectSentinels,
    private_gateway: &Path,
    foreign_ca: &Path,
    home: &Path,
    checkout: &Path,
    docker_log: &Path,
) -> ManagedContainerCleanup {
    fs::create_dir_all(home).expect("fixture home");
    ManagedContainerCleanup::new(
        vec![checkout.to_path_buf()],
        home.to_path_buf(),
        private_gateway.to_path_buf(),
        foreign_ca,
        effects,
        docker_log.to_path_buf(),
    )
}

/// Fixture scaffolding shared by these proofs: the fake Docker backend, the
/// foreign CA sentinel and the disposable private gateway. The caller owns the
/// `GatewayCleanup`, so the gateway is stopped even when a proof panics.
pub(super) struct AdapterlessSetup {
    pub(super) fixture: effigy_test_support::Fixture,
    foreign_ca: PathBuf,
    pub(super) private_gateway: PathBuf,
    https_address: SocketAddr,
    /// The daemon's plain-HTTP proxy, whose `/_effigy/routes` view is the
    /// publication it has actually applied.
    proxy_address: SocketAddr,
    ca_path: PathBuf,
    docker_log: PathBuf,
    /// Stops the fixture's recorded generations if this process is killed.
    watchdog: std::process::Child,
}

impl AdapterlessSetup {
    pub(super) fn start(
        fixture: effigy_test_support::Fixture,
        effects: &HostEffectSentinels,
        foreign_ca: &Path,
        gateway_cleanup: &mut GatewayCleanup<'_>,
    ) -> Self {
        let docker_dir = std::env::split_paths(&effects.env_path)
            .next()
            .expect("sentinel PATH directory");
        let docker_log = fixture.path().join("docker-fixture.log");
        write_fake_docker(&docker_dir.join("docker"));
        let (private_gateway, https_address, proxy_address) =
            start_managed_listener_gateway_addresses(
                fixture.path(),
                effects,
                foreign_ca,
                gateway_cleanup,
            );
        let ca_path = private_gateway.join("ca/rootCA.pem");
        let status = private_gateway_status(&private_gateway).expect("private host control");
        let identity = read_live_process_identity(status.pid).expect("owned private host");
        fixture_sweep::record_process(&private_gateway, &identity);
        let watchdog = fixture_sweep::spawn_watchdog(fixture.path());
        Self {
            fixture,
            foreign_ca: foreign_ca.to_path_buf(),
            private_gateway,
            https_address,
            proxy_address,
            ca_path,
            docker_log,
            watchdog,
        }
    }

    /// The gateway daemon has consumed this listener's publication and serves
    /// it over verified TLS. The store is written before the daemon applies it,
    /// so a proof that only read the store could still be answered `503 No
    /// Route`; and a certificate the daemon's SNI resolver has not loaded yet
    /// answers the handshake with a TLS `access_denied` alert (effigy QA
    /// 130acca8). Both are waited for inside the listener readiness budget the
    /// fixture's manifest declares, and neither ends the wait as success.
    pub(super) fn verified_https(&self, domain: &str) -> String {
        self.verified_https_within(domain, "/", listener_readiness_deadline())
    }

    fn verified_https_within(&self, domain: &str, path: &str, deadline: Instant) -> String {
        wait_for_gateway_route(self.proxy_address, domain, None, deadline);
        wait_for_verified_https(
            self.https_address,
            &self.ca_path,
            domain,
            path,
            deadline,
            false,
            |_| true,
        )
    }

    pub(super) fn cleanup(
        &self,
        effects: &HostEffectSentinels,
        checkout: &Path,
        profile: &str,
    ) -> ManagedContainerCleanup {
        adapterless_cleanup(
            effects,
            &self.private_gateway,
            &self.foreign_ca,
            &self.fixture.path().join(format!("home-{profile}")),
            checkout,
            &self.docker_log,
        )
    }
}

/// The fixture directory goes away when this struct's `fixture` field drops,
/// which is after this `Drop`. Stopping the daemon while its private root still
/// exists is what keeps a suite sweep from finding an orphaned gateway; the
/// caller's `GatewayCleanup` covers the panic path and stops the same daemon.
/// Recorded generations are signalled first, by identity, so a failed or
/// unwinding proof cannot leave its plain server running. The watchdog covers
/// the case where this `Drop` never runs at all.
impl Drop for AdapterlessSetup {
    fn drop(&mut self) {
        let status = Command::new(EFFIGY)
            .args([
                "gateway",
                "down",
                "--private-state-root",
                self.private_gateway
                    .to_str()
                    .expect("UTF-8 private gateway root"),
                "--json",
            ])
            .env("HOME", &self.private_gateway)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status_owned();
        if let Err(error) = status {
            eprintln!("adapterless fixture could not stop its private gateway: {error}");
        }
        // The recorded identity covers a failed control-socket shutdown.
        fixture_sweep::terminate_root(self.fixture.path());
        // Nothing is left for the watchdog to guard once the sweeps have run.
        let _ = self.watchdog.kill();
        let _ = self.watchdog.wait();
    }
}

// Keep the standard directory handler and threaded server without its ambient
// reverse-DNS lookup between bind and listen. The fixture owns a numeric HOST.
const DIRECTORY_SERVER: &str = r#"import http.server, os, socketserver
class Server(http.server.ThreadingHTTPServer):
    def server_bind(self):
        socketserver.TCPServer.server_bind(self)
        self.server_name, self.server_port = self.server_address[:2]
http.server.test(HandlerClass=http.server.SimpleHTTPRequestHandler, ServerClass=Server, port=int(os.environ["PORT"]), bind=os.environ["HOST"])
"#;

/// A plain Python directory server reading only `HOST` and `PORT` needs no
/// adapter: Effigy verifies its reserved address against the child generation,
/// publishes the route, keeps the reserved port across a restart and settles on
/// `down`.
#[test]
fn managed_host_adapterless_listener_publishes_a_plain_servers_route_and_restarts() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-plain";
    let domain = "adapterless-plain.host.test";
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = 'exec python3 directory-server.py'\nrestart = \"always\"\nrestart_delay_ms = 100\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    fs::write(checkout.join("directory-server.py"), DIRECTORY_SERVER).expect("directory server");
    let cleanup = setup.cleanup(&effects, &checkout, profile);
    let state_path = listener_state_path(&checkout, profile, LISTENER_NAME);
    let log_path = listener_log_path(&checkout, profile, LISTENER_NAME);

    let report = parse_json_success(run_container_cli(
        &checkout,
        &cleanup,
        &["up", "--detach", "--json"],
    ));
    let listener = &report["managed_host_listeners"][0];
    assert_eq!(listener["status"], "ready", "{listener}");
    assert_eq!(listener["public_url"], format!("https://{domain}"));

    let state = read_json_file(&state_path);
    assert_eq!(state["status"], "ready", "{state}");
    let address = state["address"]
        .as_str()
        .expect("a ready listener publishes its reserved address")
        .parse::<SocketAddr>()
        .expect("reserved address");
    assert!(address.ip().is_loopback(), "{address}");
    assert_ne!(address.port(), 0, "a :0 bind receives a concrete port");
    wait_for_file_contains(&log_path, "is ready at", Duration::from_secs(10));

    let routes_path = setup.private_gateway.to_path_buf();
    let route_owner = state["route_owner"]
        .as_object()
        .expect("a ready listener owns its route");
    assert_eq!(
        route_owner["generation"].as_str(),
        state["generation"].as_str(),
        "{state}"
    );
    assert!(
        RouteTable::load(&routes_path)
            .expect("published routes")
            .lookup(domain)
            .is_some_and(|route| route.target.as_deref() == Some(address.to_string().as_str())),
        "the plain server's route must reach its reserved address"
    );
    let body = setup.verified_https(domain);
    assert!(
        body.contains("Directory listing"),
        "the plain python server did not answer through the published route: {body}"
    );

    // Restarting the child replaces the generation and keeps the reserved
    // port: the successor is ready when that same port answers again.
    let child_pid = state["process"]["identity"]["pid"]
        .as_u64()
        .expect("a ready listener records its child") as u32;
    let old_generation = state["generation"].as_str().unwrap().to_owned();
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child_pid as i32),
        nix::sys::signal::Signal::SIGKILL,
    )
    .expect("restart the plain server by ending its generation");
    let successor = wait_for_listener_generation(
        &state_path,
        &routes_path,
        domain,
        &old_generation,
        Duration::from_secs(30),
    );
    assert_eq!(
        successor["address"].as_str(),
        Some(address.to_string().as_str()),
        "a restart keeps the reserved listener endpoint"
    );
    let restarted_body = setup.verified_https(domain);
    assert!(
        restarted_body.contains("Directory listing"),
        "the successor generation serves the same published route: {restarted_body}"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
    let settled = read_json_file(&state_path);
    assert_eq!(settled["status"], "stopped", "{settled}");
    assert!(
        settled["address"].is_null() && settled["route_owner"].is_null(),
        "a settled listener retains no endpoint claim: {settled}"
    );
    assert!(
        RouteTable::load(&routes_path)
            .expect("settled routes")
            .lookup(domain)
            .is_none(),
        "down withdraws the plain server's route"
    );
    // The reserved port is released and the generation's socket is gone.
    TcpListener::bind(address).expect("down releases the reserved listener port");
}

/// A child that binds a different address (here `0.0.0.0:<other>`) never
/// answers the reserved one. That is phase (a): the child is alive and the
/// reserved port is closed, so the wait carries on past the declared budget
/// instead of failing it. The child exiting is what fails the generation, and
/// the diagnostic names the reserved address, the readiness request it never
/// answered and the exit code (effigy#358).
#[test]
fn managed_host_adapterless_listener_bound_elsewhere_waits_until_the_child_exits() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-elsewhere";
    let domain = "adapterless-elsewhere.host.test";
    let elsewhere =
        fixture_listener_address(&format!("adapterless:{}", setup.fixture.path().display()))
            .parse::<SocketAddr>()
            .expect("fixture listener address");
    // It serves the other address for longer than the declared readiness
    // budget (1s), then exits 4: the child's own exit is the failure signal.
    let bound_elsewhere = "import os, socket, time\ns = socket.socket()\ns.bind((\"0.0.0.0\", int(os.environ[\"OTHER_PORT\"])))\ns.listen(1)\ntime.sleep(2)\nraise SystemExit(4)";
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = {}\nrestart = \"never\"\nenv = {{ OTHER_PORT = {} }}\n\n{}",
        toml_quote(LISTENER_NAME),
        toml_quote(&format!("exec python3 -c '{}'", bound_elsewhere)),
        toml_quote(&elsewhere.port().to_string()),
        listener_declaration(domain, "127.0.0.1:0", 1)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    let cleanup = setup.cleanup(&effects, &checkout, profile);
    let state_path = listener_state_path(&checkout, profile, LISTENER_NAME);

    let failed = run_container_cli(&checkout, &cleanup, &["up", "--detach", "--json"]);
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(
        !failed.status.success(),
        "a listener whose child exits before its port opens must fail startup: {message}"
    );
    let state = read_json_file(&state_path);
    let log = fs::read_to_string(listener_log_path(&checkout, profile, LISTENER_NAME))
        .unwrap_or_else(|error| format!("listener log unavailable: {error}"));
    assert_eq!(
        state["status"], "failed",
        "{state}; startup output: {message}; log: {log}"
    );
    let diagnostic = state["diagnostic"]
        .as_str()
        .expect("the failure is recorded in one line");
    let reserved = diagnostic
        .split(" at ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .unwrap_or_else(|| {
            panic!("the reserved address is named; diagnostic: {diagnostic:?}; state: {state}")
        })
        .parse::<SocketAddr>()
        .expect("reserved address");
    assert!(reserved.ip().is_loopback(), "{reserved}");
    assert_ne!(reserved.port(), elsewhere.port());
    assert!(
        message.contains(&reserved.to_string()),
        "the failure names the reserved address: {message}"
    );
    assert!(
        diagnostic.contains("exited with code 4"),
        "the failure names the child's exit, not a deadline: {diagnostic}"
    );
    assert!(
        RouteTable::load(&setup.private_gateway.to_path_buf())
            .expect("routes after a failed generation")
            .lookup(domain)
            .is_none(),
        "a listener bound elsewhere publishes no route"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
}

/// A reserved port another process already answers fails the start naming that
/// port: the only "someone else owns it" check Effigy makes.
#[test]
fn managed_host_listener_pre_bound_port_fails_the_start_naming_the_port() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-pre-bound";
    let domain = "adapterless-pre-bound.host.test";
    // A sibling process (this test) answers the fixed port the manifest
    // declares before the child starts.
    let held = TcpListener::bind("127.0.0.1:0").expect("foreign listener fixture");
    let held_address = held.local_addr().expect("foreign listener address");
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = 'exec /bin/sleep 60'\nrestart = \"never\"\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, &held_address.to_string(), 3)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    let cleanup = setup.cleanup(&effects, &checkout, profile);
    let state_path = listener_state_path(&checkout, profile, LISTENER_NAME);

    let failed = run_container_cli(&checkout, &cleanup, &["up", "--detach", "--json"]);
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(
        !failed.status.success(),
        "a reserved port that already answers must fail the start: {message}"
    );
    assert!(
        message.contains(&held_address.to_string()),
        "the failure names the reservation: {message}"
    );
    let state = read_json_file(&state_path);
    let log = fs::read_to_string(listener_log_path(&checkout, profile, LISTENER_NAME))
        .unwrap_or_else(|error| format!("listener log unavailable: {error}"));
    assert_eq!(
        state["status"], "failed",
        "{state}; startup output: {message}; log: {log}"
    );
    assert!(
        state["diagnostic"]
            .as_str()
            .is_some_and(|diagnostic| diagnostic.contains(&held_address.to_string())),
        "the recorded failure names the reserved port: {state}"
    );
    assert!(
        RouteTable::load(&setup.private_gateway.to_path_buf())
            .expect("routes after a refused listener")
            .lookup(domain)
            .is_none(),
        "a squatted reservation publishes no route"
    );
    // The sibling keeps its socket: Effigy neither claimed nor closed it.
    assert!(
        TcpStream::connect_timeout(&held_address, Duration::from_secs(2)).is_ok(),
        "the foreign listener still accepts connections"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
    drop(held);
}

/// A plain python server source that answers any request with `body`.
const PLAIN_SERVER_PRELUDE: &str = r#"
import http.server, os
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = BODY
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
"#;

pub(super) fn plain_server(body: &str) -> String {
    PLAIN_SERVER_PRELUDE.replace("BODY", &format!("b{body:?}"))
}

/// A child keeps forking and reaping short-lived processes while it compiles,
/// and only then starts serving: the reserved port answers late, so readiness
/// waits for it instead of inspecting the child's process tree.
#[test]
fn managed_host_listener_is_ready_after_a_compile_with_short_lived_children() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-compile";
    let domain = "adapterless-compile.host.test";
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = 'exec python3 server.py'\nrestart = \"never\"\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    fs::write(
        checkout.join("server.py"),
        format!(
            "{}\nimport subprocess, time\nfor _ in range(50):\n    subprocess.run([\"true\"], check=False)\n    subprocess.run([\"false\"], check=False)\ntime.sleep(0.25)\nhttp.server.HTTPServer((host, int(port)), Handler).serve_forever()\n",
            plain_server("compiled")
        ),
    )
    .expect("fixture server script");
    let cleanup = setup.cleanup(&effects, &checkout, profile);
    let state_path = listener_state_path(&checkout, profile, LISTENER_NAME);
    let routes_path = setup.private_gateway.to_path_buf();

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
    let address = state["address"].as_str().expect("published address");
    assert!(
        RouteTable::load(&routes_path)
            .expect("published routes")
            .lookup(domain)
            .is_some_and(|route| route.target.as_deref() == Some(address)),
        "the route reaches the reserved address"
    );
    let body = setup.verified_https(domain);
    assert!(body.contains("compiled"), "{body}");

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
}

/// Watch-mode respawn: the generation's leader stays, and the process serving
/// the reserved port is replaced again and again. The route stays served.
#[test]
fn managed_host_listener_watch_mode_respawn_keeps_the_route_served() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-watch";
    let domain = "adapterless-watch.host.test";
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = 'exec python3 watch.py'\nrestart = \"never\"\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    fs::write(checkout.join("directory-server.py"), DIRECTORY_SERVER).expect("directory server");
    fs::write(
        checkout.join("watch.py"),
        r#"import os, pathlib, subprocess, sys, time
while True:
    child = subprocess.Popen([sys.executable, "directory-server.py"])
    pathlib.Path("serving.pid.new").write_text(str(child.pid))
    pathlib.Path("serving.pid.new").replace("serving.pid")
    while not pathlib.Path("respawn").exists():
        if child.poll() is not None:
            raise SystemExit(child.returncode)
        time.sleep(0.02)
    pathlib.Path("respawn").unlink()
    child.terminate()
    child.wait()
"#,
    )
    .expect("controlled watch-mode server");
    let cleanup = setup.cleanup(&effects, &checkout, profile);
    let state_path = listener_state_path(&checkout, profile, LISTENER_NAME);
    let routes_path = setup.private_gateway.to_path_buf();

    parse_json_success(run_container_cli(
        &checkout,
        &cleanup,
        &["up", "--detach", "--json"],
    ));
    let state = read_json_file(&state_path);
    let generation = state["generation"].clone();
    let child_pid = state["process"]["identity"]["pid"].clone();
    assert_eq!(state["status"], "ready", "{state}");
    // Hold each server until verified HTTPS has exercised it. A timer can
    // kill a cold Python before it listens on a busy hosted runner.
    let serving_pid = checkout.join("serving.pid");
    let first_server = fs::read_to_string(&serving_pid).expect("initial serving PID");
    let initial_body = setup.verified_https(domain);
    assert!(initial_body.contains("Directory listing"), "{initial_body}");
    fs::write(checkout.join("respawn"), "restart").expect("release first serving process");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let successor = fs::read_to_string(&serving_pid).expect("serving PID");
        if successor != first_server {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "watch mode never replaced its serving process"
        );
        thread::sleep(Duration::from_millis(25));
    }
    let body = setup.verified_https(domain);
    assert!(body.contains("Directory listing"), "{body}");
    let after = read_json_file(&state_path);
    assert_eq!(after["status"], "ready", "{after}");
    assert_eq!(after["generation"], generation, "{after}");
    assert_eq!(after["process"]["identity"]["pid"], child_pid, "{after}");
    assert!(
        RouteTable::load(&routes_path)
            .expect("published routes")
            .lookup(domain)
            .is_some_and(|route| route.managed_listener.is_some()),
        "the route stays published across a watch-mode respawn"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
}

/// A few seconds during which the reserved port does not answer withdraw
/// nothing and restart nothing: the child and its generation stay exactly as
/// they were, and the route resumes when the port answers again.
#[test]
fn managed_host_listener_probe_miss_does_not_restart_the_child() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-probe-miss";
    let domain = "adapterless-probe-miss.host.test";
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = 'exec python3 server.py'\nrestart = \"always\"\nrestart_delay_ms = 100\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    let control = TcpListener::bind("127.0.0.1:0").expect("probe-miss control listener");
    let control_address = control.local_addr().unwrap();
    fs::write(
        checkout.join("server.py"),
        format!(
            "{}\nimport threading, time, socket\ncontrol = socket.create_connection(({:?}, {}))\nstate = {{\"server\": http.server.HTTPServer((host, int(port)), Handler)}}\ndef serve():\n    state[\"server\"].serve_forever()\ndef outage():\n    control.sendall(b'i')\n    assert control.recv(1) == b'o'\n    server = state[\"server\"]\n    server.shutdown()\n    server.server_close()\n    time.sleep(6)\n    state[\"server\"] = http.server.HTTPServer((host, int(port)), Handler)\n    threading.Thread(target=serve, daemon=True).start()\n    control.sendall(b'r')\nthreading.Thread(target=outage, daemon=True).start()\nserve()\nwhile True:\n    time.sleep(1)\n",
            plain_server("steady"),
            control_address.ip().to_string(),
            control_address.port(),
        ),
    )
    .expect("fixture server script");
    let cleanup = setup.cleanup(&effects, &checkout, profile);
    let state_path = listener_state_path(&checkout, profile, LISTENER_NAME);
    let routes_path = setup.private_gateway.to_path_buf();

    parse_json_success(run_container_cli(
        &checkout,
        &cleanup,
        &["up", "--detach", "--json"],
    ));
    let state = read_json_file(&state_path);
    assert_eq!(state["status"], "ready", "{state}");
    let generation = state["generation"].clone();
    let child_pid = state["process"]["identity"]["pid"].clone();
    let (mut control, _) = control.accept().expect("server control connection");
    let mut ready_byte = [0];
    control
        .read_exact(&mut ready_byte)
        .expect("server outage admission boundary");
    assert_eq!(&ready_byte, b"i");
    control
        .write_all(b"o")
        .expect("begin controlled six-second outage");

    // The port goes silent for six seconds, which is at most two consecutive
    // five-second probes: no withdrawal, no restart, no generation change.
    control
        .set_read_timeout(Some(Duration::from_millis(100)))
        .expect("set control read timeout");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut resumed_byte = [0];
    loop {
        let observed = read_json_file(&state_path);
        assert_eq!(observed["status"], "ready", "{observed}");
        assert_eq!(observed["generation"], generation, "{observed}");
        assert_eq!(
            observed["process"]["identity"]["pid"], child_pid,
            "{observed}"
        );
        match control.read(&mut resumed_byte) {
            Ok(1) => {
                assert_eq!(&resumed_byte, b"r");
                break;
            }
            Ok(0) => panic!("probe-miss server control closed unexpectedly"),
            Ok(_) => unreachable!(),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => panic!("probe-miss control read failed: {error}"),
        }
        assert!(
            Instant::now() < deadline,
            "the probe-miss server never resumed after its six-second outage"
        );
    }
    wait_for_published_route(
        &routes_path,
        domain,
        Instant::now() + Duration::from_secs(10),
        &state_path,
        "a momentary probe miss keeps the route published",
        |route| route.managed_listener.is_some(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let body = setup.verified_https(domain);
        if body.contains("steady") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the listener never resumed: {body}"
        );
        thread::sleep(Duration::from_millis(100));
    }

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
}

/// The real producer shared by the lifecycle proof and its ordering control.
fn republication_server(control_address: SocketAddr) -> String {
    format!(
            "{}\nimport threading, time, socket\ncontrol = socket.create_connection(({:?}, {}))\nstate = {{\"server\": http.server.HTTPServer((host, int(port)), Handler)}}\ndef serve():\n    state[\"server\"].serve_forever()\ndef outage():\n    control.sendall(b'i')\n    assert control.recv(1) == b'x'\n    server = state[\"server\"]\n    server.shutdown()\n    server.server_close()\n    control.sendall(b'x')\n    assert control.recv(1) == b'r'\n    state[\"server\"] = http.server.HTTPServer((host, int(port)), Handler)\n    threading.Thread(target=serve, daemon=True).start()\nthreading.Thread(target=outage, daemon=True).start()\nserve()\nwhile True:\n    time.sleep(1)\n",
            plain_server("answered again"),
            control_address.ip().to_string(),
            control_address.port()
        )
}

/// Park the initial consumer at the producer's outage-admission boundary.
/// The fixed producer must still serve there, until initial HTTPS releases it.
/// This uses its real HTTPServer; no gateway or kernel policy is simulated.
#[test]
fn republication_producer_waits_for_its_initial_consumer() {
    let fixture = effigy_test_support::Fixture::new("republish-order-").unwrap();
    let control = TcpListener::bind("127.0.0.1:0").unwrap();
    let script = republication_server(control.local_addr().unwrap()).replace(
        "def serve():",
        "control.sendall((str(state[\"server\"].server_port) + \"\\n\").encode())\ndef serve():",
    );
    let script_path = fixture.path().join("server.py");
    fs::write(&script_path, script).unwrap();
    let mut child = Command::new("python3")
        .arg(&script_path)
        .env("EFFIGY_MANAGED_HOST_LISTENER_BIND", "127.0.0.1:0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            fs::File::create(fixture.path().join("server.stderr")).unwrap(),
        ))
        .spawn_owned()
        .unwrap();
    let identity = read_live_process_identity(child.id()).expect("owned producer identity");
    fs::write(
        fixture.path().join("producer-identity.json"),
        serde_json::to_vec(&serde_json::json!({
            "pid": child.id(), "boot": identity.boot.as_str(), "start": &identity.start
        }))
        .unwrap(),
    )
    .unwrap();
    eprintln!(
        "ordering producer identity={}",
        fs::read_to_string(fixture.path().join("producer-identity.json")).unwrap()
    );
    let (mut control, _) = control.accept().unwrap();
    let mut port = String::new();
    loop {
        let mut byte = [0];
        control.read_exact(&mut byte).unwrap();
        if byte[0] == b'\n' {
            break;
        }
        port.push(char::from(byte[0]));
    }
    let address: SocketAddr = format!("127.0.0.1:{}", port.trim()).parse().unwrap();
    let mut boundary = [0];
    control.read_exact(&mut boundary).unwrap();
    assert_eq!(&boundary, b"i", "producer reached outage admission");
    // The consumer was deliberately unscheduled until this boundary. On the
    // old timer input it is already inside the closed-port window. On the
    // fixed input the producer is parked before closing, awaiting the consumer.
    let response = TcpStream::connect(address).and_then(|mut stream| {
        stream.write_all(b"GET / HTTP/1.0\r\nHost: fixture\r\n\r\n")?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        Ok(response)
    });
    assert_eq!(read_live_process_identity(child.id()).unwrap(), identity);
    child.kill().expect("stop this owned producer");
    let exit = child.wait().expect("reap this owned producer");
    eprintln!("ordering producer reaped; success={}", exit.success());
    assert!(
        response
            .as_ref()
            .is_ok_and(|body| body.contains("answered again")),
        "initial consumer crossed the producer's outage: {response:?}"
    );
}

/// Three consecutive liveness misses withdraw the route; when the port
/// answers again the same generation republishes it. The child is never
/// restarted, so its generation and pid stay the same throughout.
#[test]
fn managed_host_listener_republishes_its_route_when_the_port_answers_again() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-republish";
    let domain = "adapterless-republish.host.test";
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = 'exec python3 server.py'\nrestart = \"always\"\nrestart_delay_ms = 100\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    // Queue the control connection before serving. Initial HTTPS success then
    // proves accept cannot race Python startup. Only this test owns the peer.
    let control = TcpListener::bind("127.0.0.1:0").expect("outage control listener");
    let control_address = control.local_addr().unwrap();
    fs::write(
        checkout.join("server.py"),
        republication_server(control_address),
    )
    .expect("fixture server script");
    let cleanup = setup.cleanup(&effects, &checkout, profile);
    let state_path = listener_state_path(&checkout, profile, LISTENER_NAME);
    let log_path = listener_log_path(&checkout, profile, LISTENER_NAME);
    let routes_path = setup.private_gateway.to_path_buf();

    parse_json_success(run_container_cli(
        &checkout,
        &cleanup,
        &["up", "--detach", "--json"],
    ));
    let state = read_json_file(&state_path);
    assert_eq!(state["status"], "ready", "{state}");
    let generation = state["generation"].clone();
    let child_pid = state["process"]["identity"]["pid"].clone();
    let address = state["address"]
        .as_str()
        .expect("published address")
        .to_owned();
    let (mut control, _) = control.accept().expect("server control connection");
    let mut admission = [0];
    control
        .read_exact(&mut admission)
        .expect("outage admission boundary");
    assert_eq!(&admission, b"i");
    assert_eq!(setup.verified_https(domain), "answered again");

    control
        .write_all(b"x")
        .expect("begin outage after initial HTTPS");
    let mut closed = [0];
    control
        .read_exact(&mut closed)
        .expect("server closed its listener");
    assert_eq!(&closed, b"x");

    // Hold the port silent until three consecutive five-second probes miss
    // and withdrawal is observed; recovery cannot race these assertions. A refused store read is neither
    // withdrawal nor publication evidence: the wait polls until the store
    // answers (effigy#554).
    wait_for_withdrawn_route(
        &routes_path,
        domain,
        Instant::now() + Duration::from_secs(90),
        &state_path,
        "three consecutive probe misses never withdrew the route",
    );
    let withdrawn = wait_for_listener_state(
        &state_path,
        Instant::now() + Duration::from_secs(30),
        "the withdrawn listener never recorded its unavailable generation",
        |state| {
            state["status"] == "unavailable"
                && state["route_owner"].is_null()
                && state["generation"] == generation
                && state["process"]["identity"]["pid"] == child_pid
        },
    );
    assert_eq!(withdrawn["status"], "unavailable", "{withdrawn}");
    assert!(withdrawn["route_owner"].is_null(), "{withdrawn}");
    assert_eq!(withdrawn["generation"], generation, "{withdrawn}");
    assert_eq!(
        withdrawn["process"]["identity"]["pid"], child_pid,
        "{withdrawn}"
    );
    wait_for_file_contains(&log_path, "route withdrawn", Duration::from_secs(10));

    control
        .write_all(b"r")
        .expect("recover after observed withdrawal");

    // The port answers again: the same generation republishes the route. An
    // unreadable store is not readiness either: the wait polls until the store
    // names the reserved address again (effigy#554).
    let republished_target = address.clone();
    wait_for_published_route(
        &routes_path,
        domain,
        Instant::now() + Duration::from_secs(90),
        &state_path,
        "an answering listener never republished its route",
        move |route| route.target.as_deref() == Some(republished_target.as_str()),
    );
    let republished = wait_for_listener_state(
        &state_path,
        Instant::now() + Duration::from_secs(30),
        "the republished listener never recorded its ready generation",
        |state| {
            state["status"] == "ready"
                && state["generation"] == generation
                && state["process"]["identity"]["pid"] == child_pid
                && state["route_owner"]["generation"] == generation
        },
    );
    assert_eq!(republished["status"], "ready", "{republished}");
    assert_eq!(republished["generation"], generation, "{republished}");
    assert_eq!(
        republished["process"]["identity"]["pid"], child_pid,
        "{republished}"
    );
    assert_eq!(
        republished["route_owner"]["generation"], generation,
        "the republished route names the same generation: {republished}"
    );
    wait_for_file_contains(&log_path, "route republished", Duration::from_secs(10));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let body = setup.verified_https(domain);
        if body.contains("answered again") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the republished route never reached the listener: {body}"
        );
        thread::sleep(Duration::from_millis(100));
    }

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
}

/// The main milestone QA run (f099a12f, effigy#554) failed the republication
/// proof here: one route-table read inside its withdrawal wait returned
/// `Unknown` — the store refused the query under concurrent writers, a refusal
/// the store itself describes as "nothing is broken, and retrying once it
/// answers is safe" — and the proof's single-shot `.expect("published
/// routes")` treated that unknown as a test failure. This regression holds the
/// endpoint store's read seam refused for a bounded window while a route wait
/// runs, and requires the wait to keep polling through it: unknown must never
/// settle a wait as absence or readiness; only a readable observation decides.
#[cfg(unix)]
#[test]
fn an_endpoint_store_unknown_never_settles_a_route_wait() {
    use std::os::unix::fs::PermissionsExt;

    let root = effigy_test_support::Fixture::new("g554-").expect("fixture root");
    let domain = "unknown-window.host.test";
    let routes_path = root.path().to_path_buf();
    save_private_routes(
        root.path(),
        &[(
            domain,
            "127.0.0.1:65530".parse().expect("route target"),
            true,
        )],
    );
    let state_directory = root.path().join(".effigy/state");
    let trusted = fs::metadata(&state_directory)
        .expect("endpoint store state directory")
        .permissions();

    // A reader must trust the state directory, so a widened mode refuses every
    // read for the window. The refusal is the same `Unknown` family the
    // milestone run panicked on: an observation the store could not make,
    // never an absence.
    fs::set_permissions(&state_directory, fs::Permissions::from_mode(0o750))
        .expect("refuse the store's reads for the window");
    let refused = RouteTable::load(&routes_path)
        .expect_err("a widened state directory refuses reads")
        .to_string();
    assert!(
        refused.contains("observe fixture machine journal"),
        "the refused read is unknown, never absence: {refused}"
    );

    // The withdrawal wait polls through the refused window. Halfway through,
    // the store becomes readable with the route removed, so a surviving wait
    // ends by observing the real absence from a readable read.
    let remover = {
        let routes_path = routes_path.clone();
        let state_directory = state_directory.clone();
        let trusted = trusted.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            fs::set_permissions(&state_directory, trusted).expect("restore the trusted mode");
            RouteTable::new()
                .save(&routes_path)
                .expect("withdraw the fixture route");
        })
    };
    let withdrawal = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_withdrawn_route(
            &routes_path,
            domain,
            Instant::now() + Duration::from_secs(10),
            &routes_path,
            "the route never withdrew",
        );
    }));
    remover.join().expect("route remover");
    if let Err(payload) = withdrawal {
        let message = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_else(|| "<unlisted panic>".to_owned());
        panic!("a route wait must survive a store unknown and keep polling: {message}");
    }

    // The republication twin: readiness is also only ever a readable
    // observation. The wait polls through a second refused window and ends on
    // the successor target the store names once it answers again.
    fs::set_permissions(&state_directory, fs::Permissions::from_mode(0o750))
        .expect("refuse the store's reads again");
    let republisher = {
        let routes_path = routes_path.clone();
        let state_directory = state_directory.clone();
        let trusted = trusted.clone();
        let project_root = root.path().to_path_buf();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            fs::set_permissions(&state_directory, trusted).expect("restore the trusted mode");
            let mut table = RouteTable::new();
            table.upsert(Route {
                domain: domain.to_owned(),
                target: Some("127.0.0.1:65531".to_owned()),
                dns_ip: None,
                tcp_port: None,
                tcp_target: None,
                source: RouteSource::Manual,
                project: project_root.display().to_string(),
                managed_listener: None,
                tls: true,
                registered: OffsetDateTime::now_utc()
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap(),
            });
            table.save(&routes_path).expect("republish the route");
        })
    };
    let republication = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_published_route(
            &routes_path,
            domain,
            Instant::now() + Duration::from_secs(10),
            &routes_path,
            "the route never republished",
            |route| route.target.as_deref() == Some("127.0.0.1:65531"),
        );
    }));
    republisher.join().expect("route republisher");
    if let Err(payload) = republication {
        let message = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
            .unwrap_or_else(|| "<unlisted panic>".to_owned());
        panic!("a republication wait must survive a store unknown and keep polling: {message}");
    }
}

/// A republication that fails while the port keeps answering is retried by the
/// next liveness probe: the child is healthy, so the route has to come back
/// without another outage. A private root this supervisor refuses is a brief
/// store failure; restoring it is the only thing that changes, and the same
/// generation republishes on the next probe.
#[cfg(unix)]
#[test]
fn managed_host_listener_retries_a_failed_republication_while_the_port_answers() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA sentinel");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let setup = AdapterlessSetup::start(fixture, &effects, &foreign_ca, &mut gateway_cleanup);
    let profile = "adapterless-republish-failure";
    let domain = "adapterless-republish-failure.host.test";
    let manifest = format!(
        "[[containers.web.host_processes]]\nname = {}\nrun = 'exec python3 server.py'\nrestart = \"always\"\nrestart_delay_ms = 100\n\n{}",
        toml_quote(LISTENER_NAME),
        listener_declaration(domain, "127.0.0.1:0", 30)
    );
    let checkout = adapterless_environment(setup.fixture.path(), profile, &manifest);
    let outage_control = TcpListener::bind("127.0.0.1:0").expect("outage control listener");
    let server_script =
        republication_server(outage_control.local_addr().expect("outage control address"))
            .replace("answered again", "republished after a store failure");
    fs::write(checkout.join("server.py"), server_script).expect("fixture server script");
    let cleanup = setup.cleanup(&effects, &checkout, profile);
    let state_path = listener_state_path(&checkout, profile, LISTENER_NAME);
    let log_path = listener_log_path(&checkout, profile, LISTENER_NAME);
    let routes_path = setup.private_gateway.to_path_buf();

    parse_json_success(run_container_cli(
        &checkout,
        &cleanup,
        &["up", "--detach", "--json"],
    ));
    let state = read_json_file(&state_path);
    assert_eq!(state["status"], "ready", "{state}");
    let generation = state["generation"].clone();
    let child_pid = state["process"]["identity"]["pid"].clone();
    let address = state["address"]
        .as_str()
        .expect("published address")
        .to_owned();
    let (mut outage_control, _) = outage_control.accept().expect("server control connection");
    let mut outage_admission = [0];
    outage_control
        .read_exact(&mut outage_admission)
        .expect("server outage admission boundary");
    assert_eq!(&outage_admission, b"i");
    outage_control
        .write_all(b"x")
        .expect("release the owned outage fixture");
    let mut outage_started = [0];
    outage_control
        .read_exact(&mut outage_started)
        .expect("server stopped answering");
    assert_eq!(&outage_started, b"x");

    // The port goes silent long enough for three consecutive probe misses to
    // withdraw the route, while the root still validates. A refused store read
    // is neither withdrawal nor publication evidence: the wait polls until the
    // store answers (effigy#554).
    wait_for_withdrawn_route(
        &routes_path,
        domain,
        Instant::now() + Duration::from_secs(90),
        &state_path,
        "three consecutive probe misses never withdrew the route",
    );

    // A private root this user still owns but no longer keeps at mode 0700 is
    // the brief store failure: the answer's publication cannot validate it.
    let original = fs::metadata(&setup.private_gateway)
        .expect("the private root's metadata")
        .permissions();
    fs::set_permissions(&setup.private_gateway, fs::Permissions::from_mode(0o755))
        .expect("widen the private root for the failed publication");

    // Let the fixture answer again after the failed route was withdrawn.
    // This reaches the publication failure immediately instead of waiting for
    // a fixed outage timer.
    outage_control
        .write_all(b"r")
        .expect("resume the owned listener fixture");
    wait_for_file_contains(
        &log_path,
        "but its route could not be republished",
        Duration::from_secs(120),
    );
    let failed = wait_for_listener_state(
        &state_path,
        Instant::now() + Duration::from_secs(30),
        "the failed republication never recorded its unavailable generation",
        |state| state["status"] == "unavailable" && state["route_owner"].is_null(),
    );
    assert_eq!(failed["status"], "unavailable", "{failed}");
    assert!(failed["route_owner"].is_null(), "{failed}");
    wait_for_withdrawn_route(
        &routes_path,
        domain,
        Instant::now() + Duration::from_secs(10),
        &state_path,
        "a failed republication leaves the route withdrawn",
    );

    // Restoring the root is the only change: the still-answering port is the
    // retry, so the same generation republishes with no further outage.
    fs::set_permissions(&setup.private_gateway, original).expect("restore the private root");
    wait_for_file_contains(&log_path, "route republished", Duration::from_secs(60));
    let republished_target = address.clone();
    wait_for_published_route(
        &routes_path,
        domain,
        Instant::now() + Duration::from_secs(30),
        &state_path,
        "an answering listener never retried its failed publication",
        move |route| route.target.as_deref() == Some(republished_target.as_str()),
    );
    let republished = wait_for_listener_state(
        &state_path,
        Instant::now() + Duration::from_secs(30),
        "the republished listener never recorded its ready generation",
        |state| {
            state["status"] == "ready"
                && state["generation"] == generation
                && state["process"]["identity"]["pid"] == child_pid
        },
    );
    assert_eq!(republished["status"], "ready", "{republished}");
    assert_eq!(republished["generation"], generation, "{republished}");
    assert_eq!(
        republished["process"]["identity"]["pid"], child_pid,
        "{republished}"
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let body = setup.verified_https(domain);
        if body.contains("republished after a store failure") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the retried route never reached the listener: {body}"
        );
        thread::sleep(Duration::from_millis(100));
    }

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
}
