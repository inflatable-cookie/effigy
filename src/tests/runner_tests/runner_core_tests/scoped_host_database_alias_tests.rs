//! The host-native half of the scoped database alias (effigy#264, effigy#431,
//! contract 005).
//!
//! A linked worktree keeps the canonical declared alias in its configuration
//! (`postgres.acme.test`) and answers its own backing service on the scope's
//! effective alias (`postgres.acme-w<key>.test`). A host process resolving the
//! canonical name reaches the gateway route that published it — normally the
//! primary checkout's — so Effigy resolves the declared alias in the
//! environment it delivers to a host run, and refuses when this checkout has
//! no published backing service to resolve it to.
//!
//! The fixtures hold one primary checkout and two marked linked worktrees of
//! one manifest. Nothing starts a container runtime: each scope's published
//! alias route is written to a private gateway route table, which is exactly
//! the record `container up` leaves behind.

use std::io::{ErrorKind, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::runner::gateway_client::{
    desired::{load_desired_routes, lookup_route, upsert_desired_routes, AliasBind, DesiredRoute},
    paths::{active_home, set_test_gateway_home},
};
use crate::runner::tests::prelude::*;
use crate::runner::RunnerError;

/// One manifest for every checkout: a declared apex, one HTTP route and the
/// catalog `postgres` backing service. The task keeps the canonical declared
/// alias in its `env`, exactly as consumer configuration does.
const MANIFEST: &str = r#"
[containers]
default = "web"

[containers.web]
project_name = "app-dev"
primary_service = "postgres"

[containers.web.dns]
base_domain = "acme.test"
routes = [
  { domain = "app.acme.test", tls = false, service = "postgres" },
]

[containers.web.services.postgres]
catalog = "postgres"

[tasks.check]
run_in = "host"
run = "sh -lc 'printf \"%s\\n\" \"$DATABASE_URL\" > \"$OUT\"'"
env = { DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app", OUT = "{repo}/database-url.txt" }

[tasks.steps]
run_in = "host"
run = [
  { id = "declare", env = { DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app" } },
  { id = "record", run = "sh -lc 'printf \"\\n%s\\n\" \"$DATABASE_URL\" > \"$OUT\"'" },
]
env = { OUT = "{repo}/database-url.txt" }

[tasks.remote]
run_in = "container"
run = "sh -lc 'printf \"%s\\n\" \"$DATABASE_URL\" > \"$OUT\"'"
env = { DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app", OUT = "{repo}/database-url.txt" }
"#;

/// One fixture root with a primary checkout that declares the canonical alias.
fn primary_checkout(name: &str) -> PathBuf {
    let root = temp_workspace(name);
    let primary = root.join("primary");
    fs::create_dir_all(primary.join(".git/worktrees")).expect("primary git directory");
    fs::write(primary.join("effigy.toml"), MANIFEST).expect("primary manifest");
    primary
}

/// A marked linked worktree of the primary, with its own scope token, exactly
/// as `git worktree add` plus a first Effigy run leaves it.
fn linked_worktree(primary: &Path, name: &str) -> PathBuf {
    let checkout = linked_worktree_checkout(primary, name);
    effigy_core::worktree_scope::prepare_checkout_token(&checkout).expect("scope token");
    checkout
}

/// The same worktree before its first Effigy run: the checkout exists but no
/// scope token has been recorded yet.
fn linked_worktree_checkout(primary: &Path, name: &str) -> PathBuf {
    let checkout = primary.parent().expect("fixture root").join(name);
    let private = primary.join(".git/worktrees").join(name);
    fs::create_dir_all(&checkout).expect("worktree checkout");
    fs::create_dir_all(&private).expect("worktree private state");
    fs::write(
        checkout.join(".git"),
        format!("gitdir: {}\n", private.display()),
    )
    .expect("worktree git link");
    fs::write(private.join("commondir"), "../..\n").expect("worktree commondir");
    fs::write(checkout.join("effigy.toml"), MANIFEST).expect("worktree manifest");
    checkout
}

/// The effective apex this checkout's aliases answer on.
fn effective_alias(checkout: &Path, label: &str) -> String {
    effective_alias_in(checkout, None, label)
}

/// The same, for one named container environment.
fn effective_alias_in(checkout: &Path, environment: Option<&str>, label: &str) -> String {
    effigy_core::worktree_scope::load(checkout)
        .expect("read scope token")
        .expect("a marked checkout has a token");
    let policy = crate::runner::test_support::load_fixture_policy(checkout, environment)
        .expect("policy loads");
    let base = policy
        .dns_effective_base_domain()
        .expect("declared base domain");
    assert_ne!(base, "acme.test", "a scoped checkout rewrites the apex");
    format!("{label}.{base}")
}

/// Publish one alias route for a scope, the record `container up` leaves
/// behind once the backing service has a published host port. The published
/// service listens on an OS-assigned port and answers, because the proof asks
/// the recorded upstream whether it is alive. Only the end-to-end forwarding
/// fixtures bind the DNS address on port 5432.
fn publish_alias_route(checkout: &Path, domain: &str) -> u16 {
    let database = fake_database("alias-service");
    publish_alias_route_with_endpoint(checkout, domain, Ipv4Addr::LOCALHOST, 5432, database.port);
    database.port
}

/// A loopback port nothing listens on: a published service that is gone.
fn closed_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("probe a free port");
    let port = listener.local_addr().expect("probe address").port();
    drop(listener);
    port
}

/// The route `container up` publishes: the checkout's loopback address, the
/// declared container port and the backing service's published host port.
fn publish_alias_route_with_endpoint(
    checkout: &Path,
    domain: &str,
    address: Ipv4Addr,
    container_port: u16,
    host_port: u16,
) {
    let home = active_home(None).expect("fixture gateway home");
    let route = DesiredRoute {
        dns_ip: Some(address),
        tcp_port: Some(container_port),
        tcp_target: Some(format!("127.0.0.1:{host_port}")),
        ..DesiredRoute::new(domain, &checkout.to_string_lossy(), "container")
    };
    upsert_desired_routes(&home, &[route]).expect("publish the scope's alias route");
}

/// A real backing service: it answers every connection with its own token, so
/// a client can tell which scope's database it reached.
struct FakeDatabase {
    port: u16,
    token: &'static str,
}

fn fake_database(token: &'static str) -> FakeDatabase {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the fake database");
    let port = listener.local_addr().expect("fake database address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.write_all(format!("{token}\n").as_bytes());
            let _ = stream.flush();
        }
    });
    FakeDatabase { port, token }
}

/// A private DNS resolver and TCP-alias gateway over this fixture's own
/// routes: the same two hops a client takes, without touching the operator's
/// gateway or machine-wide DNS.
struct PrivateGateway {
    shutdown: tokio::sync::watch::Sender<bool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

fn start_private_gateway(dns_port: u16) -> PrivateGateway {
    let home = active_home(None).expect("fixture gateway home");
    // The workflow uses the native database port on fixture-only loopback
    // aliases. Configure explicit listeners and paths for this in-process host.
    let mut config = barge_gateway::Config::new(barge_gateway::Paths::new(&home));
    config.dns_bind = (Ipv4Addr::LOCALHOST, dns_port).into();
    config.http_bind = (Ipv4Addr::LOCALHOST, 0).into();
    config.https_bind = (Ipv4Addr::LOCALHOST, 0).into();
    let (shutdown, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let worker = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("fixture gateway runtime")
            .block_on(crate::runner::gateway_client::serve_host(
                config,
                Some(home),
                AliasBind::Native,
                async {
                    let _ = shutdown_rx.changed().await;
                },
            ))
            .expect("serve fixture gateway");
    });
    PrivateGateway {
        shutdown,
        worker: Some(worker),
    }
}

impl PrivateGateway {
    /// Wait until every scope address answers on the declared container port,
    /// so a task's connect is the gateway's forwarding and not a race.
    fn wait_until_ready(&self, addresses: &[Ipv4Addr]) {
        let deadline = Instant::now() + Duration::from_secs(20);
        for address in addresses {
            loop {
                if TcpStream::connect((*address, 5432)).is_ok() {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "the TCP alias listener never bound {address}:5432"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

impl Drop for PrivateGateway {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// A free UDP port for the private resolver.
fn free_udp_port() -> u16 {
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").expect("probe a free UDP port");
    let port = socket.local_addr().expect("probe address").port();
    drop(socket);
    port
}

fn database_url(checkout: &Path) -> String {
    fs::read_to_string(checkout.join("database-url.txt"))
        .expect("the task recorded the URL it received")
        .trim()
        .to_owned()
}

/// A private gateway route table for one fixture. Fixtures themselves live in
/// the harness's configured root (the run's own temporary directory), so this
/// suite creates nothing outside it.
fn with_private_gateway<T>(name: &str, run: impl FnOnce() -> T) -> T {
    // Policy loading reads HOME and gateway environment before run_task locks.
    // Keep setup and the assertion in the same declared fixture environment.
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let home = effigy_test_support::Fixture::short_home(name).expect("fixture gateway home");
    let guard = set_test_gateway_home(home.path());
    let result = run();
    drop(guard);
    result
}

/// Locate three scope addresses that can listen on the declared database port.
/// The caller holds the environment lock through listener teardown.
fn native_alias_addresses(test_name: &str) -> Option<Vec<Ipv4Addr>> {
    const REQUIRED_ALIASES: usize = 3;
    const PREREQUISITE: &str = "configured native loopback aliases in 127.1.0.1–127.1.0.250";

    let mut addresses = Vec::with_capacity(REQUIRED_ALIASES);
    let mut occupied = 0;
    let mut unavailable = 0;
    for address in (1..=250).map(|octet| Ipv4Addr::new(127, 1, 0, octet)) {
        match TcpListener::bind((address, 5432)) {
            Ok(_) => {
                addresses.push(address);
                if addresses.len() == REQUIRED_ALIASES {
                    return Some(addresses);
                }
            }
            Err(error) if error.kind() == ErrorKind::AddrNotAvailable => unavailable += 1,
            Err(error) if error.kind() == ErrorKind::AddrInUse => occupied += 1,
            Err(error) => panic!("cannot probe {address}:5432: {error}"),
        }
    }

    let detection = format!(
        "requires {REQUIRED_ALIASES} free aliases on port 5432, found {} free ({occupied} in use, {unavailable} unconfigured)",
        addresses.len()
    );
    if cfg!(target_os = "macos") && unavailable > 0 {
        if !crate::contract_test_support::hosted_prerequisite_skip(
            test_name,
            PREREQUISITE,
            &detection,
        ) {
            eprintln!("[host-prerequisite-skip] {test_name}: {detection}");
        }
        return None;
    }
    panic!("{test_name}: {detection}");
}

/// A private gateway, a primary checkout and one linked worktree of it,
/// `run` with the primary, the worktree and the worktree's effective alias.
fn in_scoped_checkout(name: &str, run: impl FnOnce(&Path, &Path, &str)) {
    with_private_gateway(name, || {
        let primary = primary_checkout(name);
        let checkout = linked_worktree(&primary, "worktree-one");
        let alias = effective_alias(&checkout, "postgres");
        run(&primary, &checkout, &alias)
    });
}

/// The shared manifest plus `extra`.
fn write_fixture_manifest(checkout: &Path, extra: &str) {
    fs::write(checkout.join("effigy.toml"), format!("{MANIFEST}\n{extra}"))
        .expect("write the fixture manifest");
}

/// What a command recorded, without its trailing newline.
fn recorded(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("{} was not recorded: {error}", path.display()))
        .trim()
        .to_owned()
}

/// The caller's own `DATABASE_URL`: the declared canonical alias, which no
/// route answers for a scoped checkout.
fn inherited_url() -> EnvGuard {
    EnvGuard::set_many(&[(
        "DATABASE_URL",
        Some("postgres://app@postgres.acme.test:5432/app".to_owned()),
    )])
}

/// A step that sets the URL on its own, leaving the command's environment alone.
const SEED_OTHER_URL: &str = r#"{ id = "seed", run = "sh -lc 'echo $DATABASE_URL > /dev/null'", env = { DATABASE_URL = "postgres://other.example/db" } }"#;

/// The host surfaces that deliver an environment to a command.
#[derive(Clone, Copy, Debug)]
enum Surface {
    HostTask,
    ManagedSession,
    Suite,
}

const SURFACES: [Surface; 3] = [Surface::HostTask, Surface::ManagedSession, Surface::Suite];

impl Surface {
    /// Where this surface's command records what it received.
    fn out(self, checkout: &Path) -> PathBuf {
        checkout.join(format!("{self:?}.txt"))
    }

    /// The command: `printf`s the `DATABASE_URL` it received into `out`,
    /// after `prefix`.
    fn record_url(self, checkout: &Path, prefix: &str) -> String {
        format!(
            "{prefix}printf %s $DATABASE_URL > {}",
            self.out(checkout).display()
        )
    }

    /// Manifest lines for a surface whose command is `body`. `env` is the
    /// command's own environment; `setup` is a step that runs first on the
    /// session entry or the suite.
    fn manifest(self, body: &str, env: Option<&str>, setup: Option<&str>) -> String {
        let command = format!("run = \"sh -lc '{body}'\"\n");
        let env = env.map_or(String::new(), |env| format!("env = {{ {env} }}\n"));
        match self {
            Surface::HostTask => {
                assert!(setup.is_none(), "a host task has no setup step");
                format!("[tasks.probe]\nrun_in = \"host\"\n{command}{env}\n")
            }
            Surface::ManagedSession => {
                let setup = setup.map_or(String::new(), |step| format!(", setup = [{step}]"));
                format!(
                    "[tasks.record]\nrun_in = \"host\"\n{command}{env}\n\
                     [tasks.dev]\nmode = \"tui\"\nconcurrent = [\n  \
                     {{ name = \"record\", task = \"record\", run_in = \"host\", start = 1{setup} }},\n]\n\n"
                )
            }
            Surface::Suite => {
                let setup = setup.map_or(String::new(), |step| format!("setup = [{step}]\n"));
                format!("[test.suites.unit]\n{command}{env}{setup}\n")
            }
        }
    }

    fn run(self, checkout: &Path) -> Result<String, RunnerError> {
        match self {
            Surface::HostTask => run_task(checkout, "probe", &[]),
            Surface::ManagedSession => run_task(checkout, "dev", &["--headless"]),
            Surface::Suite => run_task(checkout, "test", &["unit"]),
        }
    }
}

#[test]
fn each_scoped_host_task_reaches_only_its_own_declared_database_alias() {
    with_private_gateway("scoped-host-alias", || {
        let primary = primary_checkout("scoped-host-alias");
        let one = linked_worktree(&primary, "worktree-one");
        let two = linked_worktree(&primary, "worktree-two");
        let one_alias = effective_alias(&one, "postgres");
        let two_alias = effective_alias(&two, "postgres");
        assert_ne!(one_alias, two_alias, "each scope keeps its own apex");

        // Each scope's own backing service, with a distinct published port.
        publish_alias_route(&one, &one_alias);
        publish_alias_route(&two, &two_alias);

        run_task(&one, "check", &[]).expect("the first worktree's task runs");
        run_task(&two, "check", &[]).expect("the second worktree's task runs");

        let one_url = database_url(&one);
        let two_url = database_url(&two);
        assert_eq!(
            one_url,
            format!("postgres://app:secret@{one_alias}:5432/app"),
            "the first worktree's task reached its own alias"
        );
        assert_eq!(
            two_url,
            format!("postgres://app:secret@{two_alias}:5432/app"),
            "the second worktree's task reached its own alias"
        );
        for (name, url, other) in [("one", &one_url, &two_alias), ("two", &two_url, &one_alias)] {
            assert!(
                !url.contains(other.as_str()),
                "worktree {name} never names its sibling's alias: {url}"
            );
            assert!(
                !url.contains("@postgres.acme.test:"),
                "worktree {name} never keeps the canonical name, which would reach the primary: {url}"
            );
        }

        // The primary checkout keeps its declared name: it is the route that
        // name belongs to, so nothing is rewritten there.
        run_task(&primary, "check", &[]).expect("the primary checkout's task runs");
        assert_eq!(
            database_url(&primary),
            "postgres://app:secret@postgres.acme.test:5432/app",
            "a primary checkout keeps its declared alias"
        );
    });
}

/// Write the task that connects: it resolves the host of the URL Effigy
/// delivered through the private resolver, then connects to that host on the
/// URL's own port and records what it reached.
fn write_connect_manifest(checkout: &Path, dns_port: u16) {
    let manifest = connect_task_manifest(checkout, dns_port);
    fs::write(checkout.join("effigy.toml"), manifest).expect("manifest with a connecting task");
}

/// The connecting task itself: it resolves the host of its delivered URL through
/// the private resolver, connects on that URL's own port, and records the host,
/// port, address and token it reached. A client retries a momentarily absent
/// listener: this machine shares its loopback pool with other work, and fixture
/// timing is not the thing under test.
fn connect_task_manifest(checkout: &Path, dns_port: u16) -> String {
    // /dev/tcp is Bash syntax; /bin/sh is dash on hosted Ubuntu. Avoid login
    // startup files changing the fixture's declared environment.
    let out = checkout.join("reached.txt");
    format!(
        r#"{MANIFEST}
[tasks.connect]
run_in = "host"
run = "/bin/bash -c 'url=$DATABASE_URL; rest=$(printf %s $url | cut -d@ -f2); host=$(printf %s $rest | cut -d: -f1); port=$(printf %s $rest | cut -d: -f2 | cut -d/ -f1); ip=$(dig +short +time=2 +tries=3 @127.0.0.1 -p $DNS_PORT $host | head -1); echo $host > $OUT; echo $port >> $OUT; echo $ip >> $OUT; if [ -z $ip ]; then exit 4; fi; tries=0; while [ $tries -lt 50 ]; do if exec 3<>/dev/tcp/$ip/$port 2>/dev/null; then head -c 128 <&3 >> $OUT; exit 0; fi; tries=$((tries+1)); sleep 0.1; done; exit 5'"
env = {{ DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app", DNS_PORT = "{dns_port}", OUT = "{}" }}
"#,
        out.display()
    )
}

/// A managed session whose only host workload connects: the session carries no
/// `DATABASE_URL` of its own, so the declared alias comes from the session
/// manifest's task env exactly as a consumer's configuration would.
fn write_connect_session_manifest(checkout: &Path, dns_port: u16) {
    let connect = connect_task_manifest(checkout, dns_port);
    let manifest = format!(
        "{connect}\n[tasks.dev]\nmode = \"tui\"\nconcurrent = [\n  {{ name = \"connect\", task = \"connect\", run_in = \"host\", start = 1 }},\n]\n"
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("manifest with a connecting session");
}

/// Read what a connecting task recorded: the host and port it used, the
/// address it resolved, and the token its backing service answered with.
fn reached(checkout: &Path) -> (String, String, String, String) {
    let recorded = fs::read_to_string(checkout.join("reached.txt"))
        .expect("the task recorded what it reached");
    let fields = recorded.lines().collect::<Vec<_>>();
    assert_eq!(fields.len(), 4, "host, port, address and token: {recorded}");
    (
        fields[0].to_owned(),
        fields[1].to_owned(),
        fields[2].to_owned(),
        fields[3].trim().to_owned(),
    )
}

/// The reachability half of the proof, for one surface: each scope's command
/// receives its own alias, the gateway forwards that alias to that scope's own
/// backing service, and no scope ever reaches its sibling's database. Three
/// real TCP backing services and the gateway's own TCP alias manager do the
/// forwarding; only DNS and the container runtime are fixtures.
fn each_scope_reaches_only_its_own_database(test: &str, fixture: &str, surface: Surface) {
    let _environment = crate::contract_test_support::lock_test();
    let Some(addresses) = native_alias_addresses(&format!("{}::{test}", module_path!())) else {
        return;
    };
    // `with_private_gateway` owns the home's socket budget: `short_home` keeps
    // `<home>/control.sock` inside macOS's 104-byte `SUN_LEN` even under a
    // `/var/folders/.../T/` temp root, shortening the name if it has to
    // (effigy#1275). The name only has to identify the proof.
    with_private_gateway(fixture, || {
        let primary = primary_checkout(fixture);
        let one = linked_worktree(&primary, "worktree-one");
        let two = linked_worktree(&primary, "worktree-two");
        let primary_alias = "postgres.acme.test".to_owned();
        let one_alias = effective_alias(&one, "postgres");
        let two_alias = effective_alias(&two, "postgres");
        assert_ne!(one_alias, two_alias, "each scope keeps its own apex");

        let databases = [
            fake_database("database-primary"),
            fake_database("database-one"),
            fake_database("database-two"),
        ];
        for (((checkout, alias), address), database) in [
            (&primary, &primary_alias),
            (&one, &one_alias),
            (&two, &two_alias),
        ]
        .iter()
        .zip(addresses.iter())
        .zip(databases.iter())
        {
            publish_alias_route_with_endpoint(checkout, alias, *address, 5432, database.port);
        }
        let dns_port = free_udp_port();
        let gateway = start_private_gateway(dns_port);
        gateway.wait_until_ready(&addresses);
        for checkout in [&primary, &one, &two] {
            match surface {
                Surface::ManagedSession => write_connect_session_manifest(checkout, dns_port),
                _ => write_connect_manifest(checkout, dns_port),
            }
        }

        for (name, checkout, alias, own, siblings) in [
            (
                "the primary checkout",
                &primary,
                &primary_alias,
                databases[0].token,
                [databases[1].token, databases[2].token],
            ),
            (
                "worktree one",
                &one,
                &one_alias,
                databases[1].token,
                [databases[0].token, databases[2].token],
            ),
            (
                "worktree two",
                &two,
                &two_alias,
                databases[2].token,
                [databases[0].token, databases[1].token],
            ),
        ] {
            gateway.wait_until_ready(&addresses);
            match surface {
                Surface::ManagedSession => run_task(checkout, "dev", &["--headless"]),
                _ => run_task(checkout, "connect", &[]),
            }
            .unwrap_or_else(|error| panic!("{name}'s {surface:?} runs: {error}"));
            let (host, port, _address, token) = reached(checkout);
            assert_eq!(host, *alias, "{name} connected with its own alias");
            assert_eq!(
                port, "5432",
                "{name} connected on the port its delivered URL declared"
            );
            assert_eq!(
                token, own,
                "{name}'s {surface:?} reached its own backing service, not a sibling's"
            );
            for sibling in siblings {
                assert_ne!(token, sibling, "{name} never reaches a sibling");
            }
        }
    });
}

/// Each scope's host task connects with the URL Effigy delivered it — the same
/// host, and the declared port 5432 — and reaches only its own backing
/// service. The primary checkout keeps the declared name; the two linked
/// worktrees use their own effective aliases. The private resolver and the
/// gateway's own TCP alias manager are the two hops a client takes; only the
/// container runtime is a fixture.
#[test]
fn each_scoped_host_task_connects_to_only_its_own_test_database() {
    each_scope_reaches_only_its_own_database(
        "each_scoped_host_task_connects_to_only_its_own_test_database",
        "scoped-host-database-reach",
        Surface::HostTask,
    );
}

/// The same three-scope proof for a managed session: each scope's `effigy dev
/// --headless` workload connects with the URL Effigy delivered it, on the
/// declared port 5432, and reaches only its own backing service.
#[test]
fn each_scoped_managed_session_connects_to_only_its_own_test_database() {
    each_scope_reaches_only_its_own_database(
        "each_scoped_managed_session_connects_to_only_its_own_test_database",
        "smdb-reach",
        Surface::ManagedSession,
    );
}

/// A caller's inherited URL could reach a child unchanged and name another
/// checkout's service, so every host surface must refuse before publication
/// and resolve to its own alias afterward. A configured suite inherits the
/// caller's environment like any host task (effigy#431 review).
#[test]
fn an_inherited_database_url_is_refused_then_resolved_on_every_host_surface() {
    in_scoped_checkout("scoped-host-alias-inherited", |_, checkout, alias| {
        let manifest: String = SURFACES
            .iter()
            .map(|surface| surface.manifest(&surface.record_url(checkout, ""), None, None))
            .collect();
        write_fixture_manifest(checkout, &manifest);
        let _env = inherited_url();

        for surface in SURFACES {
            let error = surface
                .run(checkout)
                .expect_err("the host surface must refuse");
            assert_task_invocation_error_contains(
                error,
                &["DATABASE_URL", alias, "effigy container web up"],
            );
            assert!(
                !surface.out(checkout).exists(),
                "the refused {surface:?} never ran"
            );
        }

        publish_alias_route(checkout, alias);
        for surface in SURFACES {
            surface
                .run(checkout)
                .unwrap_or_else(|error| panic!("{surface:?} reaches its own service: {error}"));
            assert_eq!(
                recorded(&surface.out(checkout)),
                format!("postgres://app@{alias}:5432/app"),
                "an inherited value is resolved for the {surface:?}"
            );
        }
    });
}

/// A host workload whose own entry delivers a key never inherits it, so an
/// inherited alias that entry overrides must neither refuse nor replace it
/// (effigy#431 review).
#[test]
fn a_session_entry_override_keeps_the_inherited_value_out() {
    in_scoped_checkout("scoped-host-alias-entry-override", |_, checkout, _| {
        let surface = Surface::ManagedSession;
        let own = "postgres://app@elsewhere.example:5432/db";
        let env = format!("DATABASE_URL = \"{own}\"");
        let manifest = surface.manifest(&surface.record_url(checkout, ""), Some(&env), None);
        write_fixture_manifest(checkout, &manifest);
        let _env = inherited_url();

        // No route is published: the inherited value cannot reach the only host
        // workload, which delivers its own value for that key.
        surface.run(checkout).expect("the session runs");
        assert_eq!(
            recorded(&surface.out(checkout)),
            own,
            "the entry's own value reached the workload"
        );
    });
}

/// Both session placements keep their own plan projection: host entries receive
/// the scoped alias, while the container-bound entry keeps its declared name.
#[test]
fn session_plans_scope_aliases_to_host_entries() {
    in_scoped_checkout("scoped-host-alias-session-plans", |_, checkout, alias| {
        write_container_bound_session(checkout);
        let mut manifest = fs::read_to_string(checkout.join("effigy.toml"))
            .expect("read container-bound session manifest");
        manifest.push_str(
            "\n[tasks.host-dev]\nmode = \"tui\"\nrun_in = \"host\"\nconcurrent = [\n  { name = \"inherited\", task = \"record-db-url\", start = 1 },\n]\n",
        );
        fs::write(checkout.join("effigy.toml"), manifest)
            .expect("add the host-bound session to the shared fixture");

        let container_plan = run_task(checkout, "dev", &["--plan"])
            .expect("the container-bound session plan renders");
        let host_entry = plan_entry(&container_plan, "host-entry");
        assert!(host_entry.contains(alias), "{host_entry}");
        let container_entry = plan_entry(&container_plan, "box-entry");
        assert!(!container_entry.contains(alias), "{container_entry}");
        assert!(
            container_entry.contains("postgres.acme.test"),
            "{container_entry}"
        );

        let host_plan = run_task(checkout, "host-dev", &["--plan"])
            .expect("the host-bound session plan renders");
        let inherited = plan_entry(&host_plan, "inherited");
        assert!(
            inherited.contains(alias),
            "an entry that inherits host placement resolves the alias: {inherited}"
        );
    });
}

/// One entry of a rendered session plan: the plan's `Command:` line lists each
/// process as `<name>: <command>`, separated by `; `.
fn plan_entry<'a>(plan: &'a str, name: &str) -> &'a str {
    // Only the `Command:` line lists the entries. A managed plan table may
    // follow it, and its rows are not entries.
    let command = plan
        .lines()
        .find_map(|line| line.strip_prefix("Command: "))
        .unwrap_or_else(|| panic!("the plan has a `Command:` line: {plan}"));
    command
        .split("; ")
        .find(|entry| entry.contains(&format!("{name}: ")))
        .unwrap_or_else(|| panic!("the `{name}` entry renders: {plan}"))
}

/// The container-bound session fixture: the task binds to a workspace, one
/// entry opts out to the host, and one keeps the container's placement.
fn write_container_bound_session(checkout: &Path) {
    let out = checkout.join("session-database-url.txt");
    let manifest = format!(
        r#"[containers]
default = "web"

[containers.web]
project_name = "app-dev"
primary_service = "postgres"

[containers.web.dns]
base_domain = "acme.test"

[containers.web.services.postgres]
catalog = "postgres"

[systems]
default = "web"

[systems.web]
default_workspace = "app"

[systems.web.workspaces.app]
container = "web"
working_dir = "/workspace"

[tasks.record-db-url]
run_in = "host"
run = "sh -lc 'echo $DATABASE_URL > $OUT'"
env = {{ DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app", OUT = "{}" }}

[tasks.dev]
mode = "tui"
workspace = "app"
concurrent = [
  {{ name = "host-entry", task = "record-db-url", run_in = "host", start = 1 }},
  {{ name = "box-entry", run = "printf %s postgres.acme.test", start = 2 }},
]
"#,
        out.display()
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("manifest with a container session");
}

/// A worktree's first host run has no scope token yet. Effigy records it before
/// resolving, so that run is scoped: the declared alias resolves to this
/// worktree's own service and refuses when nothing is published, instead of
/// quietly reaching the primary database (effigy#431 review).
#[test]
fn a_worktrees_first_host_run_is_scoped() {
    with_private_gateway("scoped-host-alias-first-run", || {
        let primary = primary_checkout("scoped-host-alias-first-run");
        let checkout = linked_worktree_checkout(&primary, "worktree-one");
        assert_eq!(
            effigy_core::worktree_scope::load(&checkout).expect("read scope token"),
            None,
            "the fixture starts before any Effigy run"
        );

        let error = run_task(&checkout, "check", &[]).expect_err("the first run must refuse");
        let token = effigy_core::worktree_scope::load(&checkout)
            .expect("read scope token")
            .expect("the first run recorded this worktree's scope");
        let alias = effective_alias(&checkout, "postgres");
        assert!(
            error.to_string().contains(&alias),
            "the first run already resolved its own scope ({alias}): {error}"
        );
        assert!(!checkout.join("database-url.txt").exists());

        publish_alias_route(&checkout, &alias);
        run_task(&checkout, "check", &[]).expect("the first run reaches its own service");
        assert_eq!(
            database_url(&checkout),
            format!("postgres://app:secret@{alias}:5432/app")
        );
        assert_eq!(
            effigy_core::worktree_scope::load(&checkout)
                .expect("read scope token")
                .as_deref(),
            Some(token.as_str()),
            "the recorded token stays the checkout's generation"
        );
    });
}

/// A route can outlive its service. Emptying the stack leaves the record
/// behind, and a stale record must not authorize a run that cannot connect
/// (effigy#431 review).
#[test]
fn a_stale_alias_route_refuses() {
    in_scoped_checkout("scoped-host-alias-stale", |_, checkout, alias| {
        // A published port nothing listens on: the stack stopped after the
        // route was written.
        let empty = closed_loopback_port();
        publish_alias_route_with_endpoint(checkout, alias, Ipv4Addr::LOCALHOST, 5432, empty);

        let error = run_task(checkout, "check", &[]).expect_err("the stale route must refuse");
        let rendered = error.to_string();
        assert!(rendered.contains(alias), "{rendered}");
        assert!(
            rendered.contains(&format!("127.0.0.1:{empty}")),
            "the refusal names the published upstream nothing answers on: {rendered}"
        );
        assert!(!checkout.join("database-url.txt").exists());
    });
}

/// How a scoped checkout's alias route is wrong before a run.
#[derive(Clone, Copy)]
enum Route {
    /// Nothing is published.
    Absent,
    /// The route answers, but it records the primary checkout: resolving this
    /// alias would reach another scope's database.
    OwnedByPrimary,
    /// The route is recorded with its published port withdrawn.
    NoPublishedPort,
}

/// One refusal: a surface, a broken route, and what the error names. The
/// alias itself is always named, and nothing may have run.
struct Refusal {
    claim: &'static str,
    route: Route,
    /// Replaces the shared manifest with the surface's own, when it is not the
    /// host task `check`.
    manifest: Option<fn(&Path)>,
    task: &'static str,
    args: &'static [&'static str],
    out: &'static str,
    expect: &'static [&'static str],
}

impl Refusal {
    /// The shared manifest's host task `check`.
    fn host_task(claim: &'static str, route: Route, expect: &'static [&'static str]) -> Self {
        Self {
            claim,
            route,
            manifest: None,
            task: "check",
            args: &[],
            out: "database-url.txt",
            expect,
        }
    }

    /// A headless `dev` session with no published backing service.
    fn session(claim: &'static str, manifest: fn(&Path)) -> Self {
        Self {
            claim,
            route: Route::Absent,
            manifest: Some(manifest),
            task: "dev",
            args: &["--headless"],
            out: "session-database-url.txt",
            expect: &["postgres.acme.test", "effigy container web up"],
        }
    }
}

/// A managed session needs a `concurrent` entry; this one renders a host task
/// through a task reference, which is the shape a real session uses for a host
/// workload.
fn write_managed_session_manifest(checkout: &Path) {
    write_fixture_manifest(
        checkout,
        "[tasks.record-db-url]\n\
         run_in = \"host\"\n\
         run = \"sh -lc 'printf \\\"%s\\\\n\\\" \\\"$DATABASE_URL\\\" > \\\"$OUT\\\"'\"\n\
         env = { DATABASE_URL = \"postgres://app:secret@postgres.acme.test:5432/app\", OUT = \"{repo}/session-database-url.txt\" }\n\
         \n\
         [tasks.dev]\n\
         mode = \"tui\"\n\
         concurrent = [\n\
           { name = \"record\", task = \"record-db-url\", run_in = \"host\", start = 1 },\n\
         ]\n",
    );
}

/// Every refusal happens before the command starts, and names the alias it
/// could not resolve.
#[test]
fn a_scoped_host_surface_refuses_before_it_runs_without_a_usable_backing_service() {
    let refusals = [
        Refusal::host_task(
            "a host task with no published backing service",
            Route::Absent,
            &[
                "DATABASE_URL",
                "postgres.acme.test",
                "no route for it is recorded",
                "effigy container web up",
            ],
        ),
        Refusal::host_task(
            "a host task whose alias route another checkout owns",
            Route::OwnedByPrimary,
            &["belongs to"],
        ),
        Refusal::host_task(
            "a host task whose alias route has no published port",
            Route::NoPublishedPort,
            &["names no published upstream port"],
        ),
        Refusal::session(
            "a managed session with no published backing service",
            write_managed_session_manifest,
        ),
        Refusal::session(
            "a container-bound session's host entry",
            write_container_bound_session,
        ),
    ];
    for (index, refusal) in refusals.iter().enumerate() {
        let fixture = format!("scoped-host-alias-refusal-{index}");
        in_scoped_checkout(&fixture, |primary, checkout, alias| {
            if let Some(write) = refusal.manifest {
                write(checkout);
            }
            match refusal.route {
                Route::Absent => {}
                Route::OwnedByPrimary => {
                    publish_alias_route(primary, alias);
                }
                Route::NoPublishedPort => {
                    publish_alias_route(checkout, alias);
                    let home = active_home(None).expect("fixture gateway home");
                    let routes = load_desired_routes(&home).expect("published routes");
                    let mut route = lookup_route(&routes, alias)
                        .expect("published alias")
                        .clone();
                    route.tcp_target = None;
                    upsert_desired_routes(&home, &[route]).expect("withdraw the published port");
                }
            }

            let error = run_task(checkout, refusal.task, refusal.args)
                .expect_err(&format!("{} must refuse", refusal.claim));
            let mut expected = refusal.expect.to_vec();
            expected.push(alias);
            assert_task_invocation_error_contains(error, &expected);
            assert!(
                !checkout.join(refusal.out).exists(),
                "{}: the refused command never ran",
                refusal.claim
            );
        });
    }
}

/// A scoped checkout whose container policy cannot load refuses rather than
/// delivering the canonical alias from a scope Effigy cannot identify
/// (effigy#431 review).
#[test]
fn a_scoped_checkout_with_an_unreadable_policy_refuses() {
    in_scoped_checkout("scoped-host-alias-policy-error", |_, checkout, _| {
        write_fixture_manifest(
            checkout,
            "[containers.broken]\nprimary_service = \"postgres\"\n\n\
             [containers.broken.services.postgres]\ncatalog = \"no-such-catalog-service\"\n",
        );

        let error = run_task(checkout, "check", &[]).expect_err("the run must refuse");
        let rendered = error.to_string();
        assert!(
            rendered.contains("no-such-catalog-service"),
            "the refusal names the policy error: {rendered}"
        );
        assert!(
            rendered.contains("container policy did not load"),
            "the refusal says what could not be resolved: {rendered}"
        );
        assert!(
            !checkout.join("database-url.txt").exists(),
            "nothing ran, so no canonical alias was delivered"
        );
    });
}

/// The checkout's own manifest declares no container registry; its one member
/// declares a registry and owns the host task. The scope root has no registry
/// to resolve aliases from, so the member's host run must not refuse.
const NO_REGISTRY_ROOT: &str = r#"[catalog]
alias = "root"

[catalog.members]
pen = "pen"
"#;

const PEN_WITH_REGISTRY: &str = r#"[catalog]
alias = "pen"

[containers]
default = "sty"

[containers.sty]
project_name = "pen-sty"
primary_service = "sty"

[tasks.check]
run_in = "host"
run = "sh -lc 'printf member > \"$OUT\"'"
env = { OUT = "OUT_PATH" }
"#;

/// A host task runs when the checkout has no alias to resolve: its root
/// declares no container registry and a member owns the task (effigy#431
/// follow-up, v0.15 P1), or a declared registry has no environments, services
/// or aliases. Absence of the registry is not a runtime-scope failure.
#[test]
fn a_host_task_runs_when_the_checkout_has_no_alias_to_resolve() {
    with_private_gateway("scoped-host-alias-no-registry", || {
        let primary = primary_checkout("scoped-host-alias-no-registry");

        let member = linked_worktree(&primary, "worktree-member");
        let member_out = member.join("member-ran.txt");
        fs::write(member.join("effigy.toml"), NO_REGISTRY_ROOT).expect("root manifest");
        fs::create_dir_all(member.join("pen")).expect("member directory");
        fs::write(
            member.join("pen/effigy.toml"),
            PEN_WITH_REGISTRY.replace("OUT_PATH", &member_out.display().to_string()),
        )
        .expect("member manifest");
        run_task(&member, "pen/check", &[])
            .expect("the member's host task runs without a registry at the scope root");
        assert_eq!(recorded(&member_out), "member");

        let empty = linked_worktree(&primary, "worktree-empty");
        let empty_out = empty.join("empty-registry.txt");
        fs::write(
            empty.join("effigy.toml"),
            format!(
                "[containers]\ndefault = \"web\"\n\n\
                 [tasks.check]\nrun_in = \"host\"\nrun = \"sh -lc 'printf empty > \\\"$OUT\\\"'\"\n\
                 env = {{ OUT = \"{}\" }}\n",
                empty_out.display()
            ),
        )
        .expect("manifest with an empty registry");
        run_task(&empty, "check", &[]).expect("an empty registry resolves no alias and runs");
        assert_eq!(recorded(&empty_out), "empty");
    });
}

/// A sensitive value the command's own environment overrides is never
/// delivered, so proving its alias would refuse a run that never uses it. A
/// sequence step that overrides it does not deliver the secret of that name
/// either (effigy#431 review).
#[test]
fn an_overridden_sensitive_value_is_not_proved() {
    in_scoped_checkout("scoped-host-alias-overridden-secret", |_, checkout, _| {
        let out = checkout.join("overridden-url.txt");
        fs::write(
            checkout.join(".env.schema"),
            "# The declared backing service @type=url @sensitive\nDATABASE_URL=\n",
        )
        .expect("env schema");
        // The `@sensitive` environment carries the declared alias, but the
        // command's own `env` wins and points somewhere else entirely.
        fs::write(
            checkout.join(".env"),
            "DATABASE_URL=postgres://app@postgres.acme.test:5432/from-dotenv\n",
        )
        .expect("dotenv");
        let own = "postgres://app@elsewhere.example:5432/app";
        let command = format!("sh -lc 'printf %s $DATABASE_URL > {}'", out.display());
        let overridden = format!("DATABASE_URL = \"{own}\"");
        for (claim, task, body) in [
            (
                "task",
                "override",
                format!(
                    "[tasks.override]\nrun_in = \"host\"\nrun = \"{command}\"\nenv = {{ {overridden} }}\n"
                ),
            ),
            (
                "sequence step",
                "override-step",
                format!(
                    "[tasks.override-step]\nrun_in = \"host\"\nrun = [\n  {{ id = \"override\", run = \"{command}\", env = {{ {overridden} }} }},\n]\n"
                ),
            ),
        ] {
            write_fixture_manifest(
                checkout,
                &format!("[env_schema]\nschema = \".env.schema\"\n\n{body}"),
            );

            // No route is published: the secret's declared alias must not
            // refuse a run whose own environment overrides it.
            run_task(checkout, task, &[])
                .unwrap_or_else(|error| panic!("the overriding {claim} proceeds: {error}"));
            assert_eq!(
                recorded(&out),
                own,
                "the {claim}'s own env value reached the child"
            );
            fs::remove_file(&out).expect("clear the recorded URL");
        }
    });
}

/// A session or suite still refuses an inherited URL that no route answers
/// when the command only mentions the key (not an environment assignment, so
/// nothing is delivered), or when a `setup` step sets the URL for itself alone
/// (effigy#431 review).
#[test]
fn a_session_or_suite_still_refuses_an_inherited_url_its_own_text_does_not_replace() {
    let mention = "echo DATABASE_URL=only-a-log; ";
    in_scoped_checkout(
        "scoped-host-alias-inherited-refusals",
        |_, checkout, alias| {
            let _env = inherited_url();
            for (claim, surface, prefix, setup) in [
                (
                    "a workload that only mentions the key",
                    Surface::ManagedSession,
                    mention,
                    None,
                ),
                (
                    "a suite that only mentions the key",
                    Surface::Suite,
                    mention,
                    None,
                ),
                (
                    "a session whose setup sets the URL",
                    Surface::ManagedSession,
                    "",
                    Some(SEED_OTHER_URL),
                ),
                (
                    "a suite whose setup sets the URL",
                    Surface::Suite,
                    "",
                    Some(SEED_OTHER_URL),
                ),
            ] {
                let body = surface.record_url(checkout, prefix);
                write_fixture_manifest(checkout, &surface.manifest(&body, None, setup));

                let error = surface
                    .run(checkout)
                    .expect_err(&format!("{claim} inherits the caller's value"));
                assert_task_invocation_error_contains(error, &["DATABASE_URL", alias]);
                assert!(
                    !surface.out(checkout).exists(),
                    "{claim}: the refused command never ran"
                );
            }
        },
    );
}

#[test]
fn a_scoped_host_task_resolves_an_env_schema_secret_and_keeps_the_task_env_precedence() {
    in_scoped_checkout("scoped-host-alias-schema", |_, checkout, alias| {
        fs::write(
            checkout.join(".env.schema"),
            "# The declared backing service @type=url\nDATABASE_URL=\n\n# A second backing service @type=url @sensitive\nSECONDARY_DATABASE_URL=\n",
        )
        .expect("env schema");
        // `.env` carries the canonical declared names, exactly as consumer
        // configuration does. The schema's own defaults lose to it.
        fs::write(
            checkout.join(".env"),
            "SECONDARY_DATABASE_URL=postgres://schema@postgres.acme.test:5432/secondary\n\
             DATABASE_URL=postgres://schema@postgres.acme.test:5432/schema-default\n",
        )
        .expect("dotenv");
        write_fixture_manifest(
            checkout,
            "[env_schema]\nschema = \".env.schema\"\n\n\
             [tasks.check-schema]\n\
             run_in = \"host\"\n\
             run = \"sh -lc 'printf \\\"%s|%s\\\" \\\"$DATABASE_URL\\\" \\\"$SECONDARY_DATABASE_URL\\\" > \\\"$OUT\\\"'\"\n\
             env = { DATABASE_URL = \"postgres://app:secret@postgres.acme.test:5432/app\", OUT = \"{repo}/database-url.txt\" }\n",
        );
        publish_alias_route(checkout, alias);

        run_task(checkout, "check-schema", &[]).expect("the task runs");
        assert_eq!(
            database_url(checkout),
            format!(
                "postgres://app:secret@{alias}:5432/app|postgres://schema@{alias}:5432/secondary"
            ),
            "the task's own env wins over the env-schema default, and the sensitive `.env` value \
             resolves by the same rule"
        );
    });
}

#[test]
fn a_sequence_step_environment_resolves_the_same_declared_alias() {
    in_scoped_checkout("scoped-host-alias-sequence", |_, checkout, alias| {
        publish_alias_route(checkout, alias);

        run_task(checkout, "steps", &[]).expect("the sequence runs");
        assert_eq!(
            database_url(checkout),
            format!("postgres://app:secret@{alias}:5432/app"),
            "a step that inherits a declared alias resolves it like the task's own env"
        );
    });
}

/// A managed session (`mode = "tui"`) renders its own process plan, so it
/// resolves the same declared alias: its workload receives this checkout's own
/// effective alias.
#[test]
fn a_managed_session_resolves_the_scoped_database_alias() {
    in_scoped_checkout("scoped-host-alias-managed", |_, checkout, alias| {
        publish_alias_route(checkout, alias);
        write_managed_session_manifest(checkout);

        run_task(checkout, "dev", &["--headless"]).expect("the managed session runs");
        assert_eq!(
            recorded(&checkout.join("session-database-url.txt")),
            format!("postgres://app:secret@{alias}:5432/app"),
            "the managed session's workload received this checkout's own alias"
        );
    });
}

/// A host task resolves every environment's declared alias, not only the
/// default environment's: this checkout declares `first` (the default) and
/// `second`, and the task carries both declared URLs.
#[test]
fn a_task_resolves_a_second_environments_declared_alias() {
    const ENVIRONMENTS: &str = r#"
[containers.first]
project_name = "app-first"
primary_service = "postgres"

[containers.first.dns]
base_domain = "first.test"

[containers.first.services.postgres]
catalog = "postgres"

[containers.second]
project_name = "app-second"
primary_service = "postgres"

[containers.second.dns]
base_domain = "second.test"

[containers.second.services.postgres]
catalog = "postgres"
"#;
    in_scoped_checkout("scoped-host-alias-environments", |_, checkout, _| {
        let first_out = checkout.join("first-url.txt");
        let second_out = checkout.join("second-url.txt");
        // `[containers] default = "web"` from the shared manifest would point
        // at the wrong environment; name the default explicitly instead.
        let shared = MANIFEST.replace(
            "[containers]\ndefault = \"web\"",
            "[containers]\ndefault = \"first\"",
        );
        let manifest = format!(
            "{shared}{ENVIRONMENTS}\n[tasks.check-both]\nrun_in = \"host\"\nrun = \"sh -lc 'echo $FIRST_URL > $FIRST_OUT; echo $SECOND_URL > $SECOND_OUT'\"\nenv = {{ FIRST_URL = \"postgres://app:secret@postgres.first.test:5432/app\", SECOND_URL = \"postgres://app:secret@postgres.second.test:5432/app\", FIRST_OUT = \"{}\", SECOND_OUT = \"{}\" }}\n",
            first_out.display(),
            second_out.display(),
        );
        fs::write(checkout.join("effigy.toml"), manifest).expect("manifest with two environments");

        let first_alias = effective_alias_in(checkout, Some("first"), "postgres");
        let second_alias = effective_alias_in(checkout, Some("second"), "postgres");
        assert!(
            first_alias.starts_with("postgres.") && first_alias.contains("first-w"),
            "the first environment keeps its own scoped apex: {first_alias}"
        );
        assert!(
            second_alias.contains("second-w"),
            "the second environment keeps its own scoped apex: {second_alias}"
        );

        // Neither environment is published yet: the default environment's
        // alias refuses first.
        let rendered = run_task(checkout, "check-both", &[])
            .expect_err("the task must refuse")
            .to_string();
        assert!(rendered.contains("postgres.first.test"), "{rendered}");
        assert!(rendered.contains(&first_alias), "{rendered}");
        assert!(!first_out.exists() && !second_out.exists());

        // With only the default environment published, the second
        // environment's declared alias is proved exactly like the default's.
        publish_alias_route(checkout, &first_alias);
        let rendered = run_task(checkout, "check-both", &[])
            .expect_err("the task must refuse")
            .to_string();
        assert!(
            rendered.contains("postgres.second.test"),
            "a second environment's declared alias is proved too: {rendered}"
        );
        assert!(rendered.contains(&second_alias), "{rendered}");
        assert!(!second_out.exists());

        publish_alias_route(checkout, &second_alias);
        run_task(checkout, "check-both", &[]).expect("the task runs");
        assert_eq!(
            recorded(&first_out),
            format!("postgres://app:secret@{first_alias}:5432/app")
        );
        assert_eq!(
            recorded(&second_out),
            format!("postgres://app:secret@{second_alias}:5432/app"),
            "the second environment's declared alias resolved"
        );
    });
}

/// A URL that only carries the declared name in its credentials, or that names
/// an unrelated server, is neither rewritten nor proved: it keeps its bytes and
/// reaches the server it names, with no route published at all.
#[test]
fn a_task_targeting_an_unrelated_server_keeps_its_url() {
    with_private_gateway("scoped-host-alias-credentials", || {
        let primary = primary_checkout("scoped-host-alias-credentials");
        let checkout = linked_worktree(&primary, "worktree-one");
        let out = checkout.join("credentials.txt");
        let credential_url =
            "postgres://postgres.acme.test:secret@database.elsewhere.test:5432/app";
        let password_url = "postgres://user:postgres.acme.test@database.elsewhere.test:5432/app";
        let username_url = "postgres://postgres.acme.test@database.elsewhere.test:5432/app";
        // A numeric username reads as `host:port` unless the authority is read
        // properly; a numeric password does the same after the colon.
        let numeric_username_url = "postgres://postgres.acme.test:123@other.example:5432/db";
        let numeric_password_url = "postgres://user:postgres.acme.test:123@other.example:5432/db";
        let manifest = format!(
            r#"{MANIFEST}
[tasks.elsewhere]
run_in = "host"
run = "sh -lc 'echo $CREDENTIAL_URL > {out}; echo $PASSWORD_URL >> {out}; echo $USERNAME_URL >> {out}; echo $NUMERIC_USERNAME_URL >> {out}; echo $NUMERIC_PASSWORD_URL >> {out}'"
env = {{ CREDENTIAL_URL = "{credential_url}", PASSWORD_URL = "{password_url}", USERNAME_URL = "{username_url}", NUMERIC_USERNAME_URL = "{numeric_username_url}", NUMERIC_PASSWORD_URL = "{numeric_password_url}" }}
"#,
            out = out.display(),
        );
        fs::write(checkout.join("effigy.toml"), manifest).expect("manifest with an unrelated task");

        run_task(&checkout, "elsewhere", &[]).expect("the task runs without a published alias");
        assert_eq!(
            fs::read_to_string(&out)
                .expect("the task recorded the URLs it received")
                .trim_end(),
            format!(
                "{credential_url}\n{password_url}\n{username_url}\n{numeric_username_url}\n{numeric_password_url}"
            ),
            "a URL whose credentials contain the declared name keeps its exact bytes"
        );
    });
}

/// A configured test suite is a host environment too: its own `env`, its
/// rendered command and its `setup`/`teardown` steps receive this checkout's
/// effective alias, and an unpublished one refuses before any suite starts.
/// A suite this run does not select is neither proved nor run.
#[test]
fn a_configured_test_suite_resolves_and_proves_its_scoped_alias() {
    with_private_gateway("scoped-host-alias-suite", || {
        let primary = primary_checkout("scoped-host-alias-suite");
        let checkout = linked_worktree(&primary, "worktree-one");
        let alias = effective_alias(&checkout, "postgres");
        let suite = checkout.join("suite-database-url.txt");
        let setup = checkout.join("setup-database-url.txt");
        let teardown = checkout.join("teardown-database-url.txt");
        let unselected = checkout.join("unselected-database-url.txt");
        let manifest = format!(
            r#"{MANIFEST}
[test.suites.unit]
run = "sh -lc 'printf %s $DATABASE_URL > {suite}'"
env = {{ DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app" }}
setup = [
  {{ id = "seed", run = "sh -lc 'printf %s $DATABASE_URL > {setup}'", env = {{ DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app" }} }},
]
teardown = [
  {{ id = "clear", run = "sh -lc 'printf %s $DATABASE_URL > {teardown}'", env = {{ DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app" }} }},
]

[test.suites.unselected]
run = "sh -lc 'printf %s $DATABASE_URL > {unselected}'"
env = {{ DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app" }}
"#,
            suite = suite.display(),
            setup = setup.display(),
            teardown = teardown.display(),
            unselected = unselected.display(),
        );
        fs::write(checkout.join("effigy.toml"), manifest).expect("manifest with test suites");

        let error = run_task(&checkout, "test", &["unit"]).expect_err("the suite must refuse");
        assert_task_invocation_error_contains(
            error,
            &[
                "test.suites.unit",
                "postgres.acme.test",
                &alias,
                "effigy container web up",
            ],
        );
        for path in [&suite, &setup, &teardown, &unselected] {
            assert!(
                !path.exists(),
                "the refused suite never ran {}",
                path.display()
            );
        }

        publish_alias_route(&checkout, &alias);
        run_task(&checkout, "test", &["unit"]).expect("the suite runs");
        let expected = format!("postgres://app:secret@{alias}:5432/app");
        for (name, path) in [
            ("suite", &suite),
            ("setup", &setup),
            ("teardown", &teardown),
        ] {
            assert_eq!(
                fs::read_to_string(path)
                    .unwrap_or_else(|_| panic!("the {name} recorded the URL it received"))
                    .trim(),
                expected,
                "the {name} environment received this checkout's own alias"
            );
        }
        assert!(
            !unselected.exists(),
            "a suite this run did not select neither ran nor was proved"
        );
    });
}

/// The proof follows the delivered endpoints, not the text around them: a
/// suite that merely mentions the effective alias in prose runs without a
/// published route, and a suite this run did not select is never proved.
#[test]
fn a_suite_alias_in_prose_or_in_unselected_suite_is_not_proved() {
    with_private_gateway("scoped-host-alias-suite-prose", || {
        let primary = primary_checkout("scoped-host-alias-suite-prose");
        let checkout = linked_worktree(&primary, "worktree-one");
        let alias = effective_alias(&checkout, "postgres");
        let prose = checkout.join("prose.txt");
        let unselected = checkout.join("unselected-database-url.txt");
        let manifest = format!(
            r#"{MANIFEST}
[test.suites.prose]
run = "sh -lc 'printf %s searching-{alias}-now > {prose}'"

[test.suites.other]
run = "sh -lc 'printf %s $DATABASE_URL > {unselected}'"
env = {{ DATABASE_URL = "postgres://app:secret@postgres.acme.test:5432/app" }}
"#,
            alias = alias,
            prose = prose.display(),
            unselected = unselected.display(),
        );
        fs::write(checkout.join("effigy.toml"), manifest).expect("manifest with prose suite");

        run_task(&checkout, "test", &["prose"]).expect("a prose mention refuses nothing");
        assert_eq!(
            fs::read_to_string(&prose)
                .expect("the prose suite ran")
                .trim(),
            format!("searching-{alias}-now"),
            "text that merely names the alias keeps its bytes and proves nothing"
        );
        assert!(
            !unselected.exists(),
            "the unselected suite was neither proved nor run"
        );
    });
}

/// The command Effigy renders for one task, without dispatching anything.
fn rendered_command(root: &Path, selector: &str) -> crate::runner::execute::TaskCommand {
    use crate::runner::execute::api::build_execution_preflight;
    use crate::runner::execute::{build_task_command, resolve_task_selection, SelectionResolution};
    let invocation = effigy_cli::TaskInvocation {
        options: None,
        name: selector.to_owned(),
        args: Vec::new(),
    };
    let preflight =
        build_execution_preflight(&invocation, root.to_path_buf()).expect("read-only preflight");
    let SelectionResolution::Selected { selection, .. } =
        resolve_task_selection(&invocation, &preflight).expect("select the task")
    else {
        panic!("expected a selected fixture task");
    };
    build_task_command(&preflight, &selection, &None).expect("render the task command")
}

#[test]
fn a_container_task_keeps_the_canonical_alias_the_scope_network_answers() {
    with_private_gateway("scoped-host-alias-container", || {
        let primary = primary_checkout("scoped-host-alias-container");
        let checkout = linked_worktree(&primary, "worktree-one");
        // A container-bound task needs a system and workspace binding; the
        // host task keeps its explicit `run_in = "host"`.
        fs::write(
            checkout.join("effigy.toml"),
            format!(
                "{MANIFEST}\n[systems]\ndefault = \"web\"\n\n\
                 [systems.web]\ndefault_workspace = \"postgres\"\n\n\
                 [systems.web.workspaces.postgres]\ncontainer = \"web\"\nworking_dir = \"/workspace\"\n"
            ),
        )
        .expect("manifest with a workspace binding");
        let alias = effective_alias(&checkout, "postgres");
        publish_alias_route(&checkout, &alias);

        let host = rendered_command(&checkout, "check");
        assert!(
            matches!(
                host.env.get("DATABASE_URL"),
                Some(crate::runner::task_engine::EnvOverride::Plain(value))
                    if value.contains(&format!("@{alias}:5432/app"))
            ),
            "the host run receives this scope's alias in structured env"
        );
        assert!(
            host.host_aliases.is_some(),
            "the host run carries its alias resolution for the secret values it delivers"
        );

        // The container target keeps the canonical declared name: the scope's
        // own Compose network answers it next to the effective alias
        // (`linked_worktree_container_target_resolves_its_own_declared_database_alias`).
        let remote = rendered_command(&checkout, "remote");
        assert!(
            matches!(
                remote.env.get("DATABASE_URL"),
                Some(crate::runner::task_engine::EnvOverride::Plain(value))
                    if value.contains("@postgres.acme.test:5432/app")
            ),
            "a container task keeps the declared alias in structured env"
        );
        assert!(
            remote.host_aliases.is_none(),
            "a container task owes no host-side alias resolution"
        );
    });
}

#[test]
fn host_alias_allows_host_only_task_with_unrelated_staged_container_missing_colima_mount() {
    with_private_gateway("host-alias-unrelated-staged-mount", || {
        let primary = primary_checkout("host-alias-unrelated-staged-mount");
        let checkout = linked_worktree(&primary, "worktree-one");
        let colima = primary.parent().expect("fixture root").join("colima-home");
        fs::create_dir_all(colima.join("effigy-release")).expect("colima profile dir");
        fs::write(
            colima.join("effigy-release/colima.yaml"),
            format!(
                "mounts:\n  - location: {}\n    writable: true\n",
                checkout.join("nonexistent-release-source").display()
            ),
        )
        .expect("colima config");
        let _colima_guard = crate::contract_test_support::EnvGuard::set_many(&[(
            "COLIMA_HOME",
            Some(colima.display().to_string()),
        )]);

        fs::create_dir_all(checkout.join("infra/dev/catalog/builder")).expect("catalog dir");
        fs::write(
            checkout.join("infra/dev/catalog/builder/service.toml"),
            "[service]\nname = \"builder\"\n",
        )
        .expect("service.toml");
        fs::write(
            checkout.join("infra/dev/catalog/builder/compose.fragment.yml"),
            "services:\n  '{{ service_name }}':\n    image: example.invalid/builder\n    volumes:\n      - '{{ repo_root }}:/workspace:ro'\n",
        )
        .expect("compose fragment");

        let host_only_out = checkout.join("host-only.txt");
        fs::write(
            checkout.join("effigy.toml"),
            format!(
                "{MANIFEST}\n\
                 [containers.\"linux-release\"]\n\
                 driver = \"colima\"\n\
                 profile = \"effigy-release\"\n\
                 workspace_source = \"staged\"\n\
                 project_name = \"effigy-artifact-builder-v1\"\n\
                 primary_service = \"builder\"\n\n\
                 [containers.\"linux-release\".services.builder]\n\
                 catalog = \"builder\"\n\n\
                 [tasks.host-only]\n\
                 run_in = \"host\"\n\
                 run = \"sh -lc 'printf ok > \\\"$OUT\\\"'\"\n\
                 env = {{ OUT = \"{}\" }}\n",
                host_only_out.display(),
            ),
        )
        .expect("manifest with staged container and host-only task");

        run_task(&checkout, "host-only", &[])
            .expect("host-only task must run in linked worktree despite absent staged mount");
        assert_eq!(
            fs::read_to_string(&host_only_out).expect("host-only output"),
            "ok"
        );

        let unpublished = run_task(&checkout, "check", &[])
            .expect_err("task using declared backing-service alias still refuses when unpublished");
        assert!(
            unpublished
                .to_string()
                .contains("no route for it is recorded"),
            "unexpected error for unpublished alias: {unpublished}"
        );

        let alias = effective_alias(&checkout, "postgres");
        let database = fake_database("alias-service");
        publish_alias_route_with_endpoint(
            &checkout,
            &alias,
            Ipv4Addr::LOCALHOST,
            5432,
            database.port,
        );
        let rendered = rendered_command(&checkout, "check");
        assert!(
            matches!(
                rendered.env.get("DATABASE_URL"),
                Some(crate::runner::task_engine::EnvOverride::Plain(value))
                    if value.contains(&format!("@{alias}:5432/app"))
            ),
            "backing-service alias on unrelated environment still resolves in the linked worktree"
        );
    });
}
