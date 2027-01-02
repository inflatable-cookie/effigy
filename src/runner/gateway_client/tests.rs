//! Proofs for the gateway client, run against a private `barge_gateway` host.
//!
//! Every fixture owns its gateway state root and its Effigy home. Nothing here
//! reads or writes the operator's gateway, `~/.effigy`, `/etc/resolver`, or a
//! launchd unit: the private configuration binds ephemeral loopback listeners
//! and the kernel store is an ordinary fixture home.

use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::path::{Path, PathBuf};
use std::time::Duration;

use barge_gateway::{Certificate, CertificateIssuer, Client, Owner};
use base64::Engine as _;
use effigy_kernel::id::{EndpointKind, ResourceId, Scope};
use effigy_test_support::{env::ScopedEnv, Fixture};
use serde_json::{json, Value};

use super::desired::{
    checkout_is_gone, load_desired_routes, remove_desired_routes, tcp_bind_conflicts,
    unbound_tcp_aliases, upsert_desired_routes, AliasBind, DesiredRoute,
};
use super::paths::{host_config, private_paths, production_paths};
use super::{
    deregister_routes_sync, ensure_connected_and_reconcile, list_routes_sync,
    reconcile_desired_routes, register_routes_sync, serve_host, HostOutcome,
};

/// The store row every Effigy checkout shares.
const ROW: &str = "gateway-endpoints";

// ---- fixtures ---------------------------------------------------------------

/// An isolated CA for a private host's TLS routes. The key never leaves the
/// fixture, and no trust store is touched.
struct TestCa {
    issuer: rcgen::CertifiedIssuer<'static, rcgen::KeyPair>,
}

impl std::fmt::Debug for TestCa {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("TestCa").finish_non_exhaustive()
    }
}

impl TestCa {
    fn new() -> Self {
        let mut params = rcgen::CertificateParams::default();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        Self {
            issuer: rcgen::CertifiedIssuer::self_signed(
                params,
                rcgen::KeyPair::generate().unwrap(),
            )
            .expect("fixture CA"),
        }
    }
}

impl CertificateIssuer for TestCa {
    fn issue(&self, name: &str) -> io::Result<Certificate> {
        // One name the fixture host always refuses, so the refusal path is
        // reached without breaking the CA for every other route.
        if name.contains("broken") {
            return Err(io::Error::other(
                "the fixture CA does not sign broken names",
            ));
        }
        let key = rcgen::KeyPair::generate().map_err(io::Error::other)?;
        let certificate = rcgen::CertificateParams::new(vec![name.to_owned()])
            .map_err(io::Error::other)?
            .signed_by(&key, &self.issuer)
            .map_err(io::Error::other)?;
        Ok(Certificate::from_pem(
            pem("CERTIFICATE", certificate.der().as_ref()),
            pem("PRIVATE KEY", &key.serialize_der()),
        ))
    }
}

/// PEM armouring for the fixture issuer, which keeps its keys in memory.
fn pem(label: &str, der: &[u8]) -> Vec<u8> {
    let encoded = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ASCII"));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out.into_bytes()
}

/// One private gateway host running on its own thread and runtime, so the test
/// drives a real control socket exactly as production does.
#[derive(Debug)]
pub(in crate::runner) struct RunningHost {
    control: PathBuf,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// A gateway state root of its own, short enough for Barge's control socket.
///
/// Barge refuses a control socket path that does not fit `sun_path`, and a
/// nested directory under the run's own temporary root is enough to overflow
/// it, so every host gets a top-level fixture instead.
pub(in crate::runner) fn gateway_state(prefix: &str) -> Fixture {
    Fixture::short_home(prefix).expect("gateway state fixture")
}

/// The longest `sun_path` Barge accepts, less the terminating byte.
const CONTROL_PATH_LIMIT: usize = 103;

impl RunningHost {
    /// Start a host in `state`, which must be an empty fixture directory.
    pub(in crate::runner) fn spawn(state: &Path) -> Self {
        let paths = private_paths(state);
        let control = paths.control.clone();
        assert!(
            control.as_os_str().len() <= CONTROL_PATH_LIMIT,
            "the fixture control socket {} does not fit sun_path",
            control.display()
        );
        let config = host_config(paths, Some(state))
            .expect("private host configuration")
            .with_issuer(TestCa::new());
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let worker = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("fixture host runtime");
            let outcome =
                runtime.block_on(serve_host(config, None, AliasBind::Ephemeral, async move {
                    let _ = stopped.await;
                }));
            assert_eq!(
                outcome.expect("serve the private gateway"),
                HostOutcome::Served,
                "the fixture host always wins its own empty election"
            );
        });
        Self {
            control,
            stop: Some(stop),
            worker: Some(worker),
        }
    }

    pub(in crate::runner) fn wait_until_ready(&self) {
        block_on(connect(&self.control));
    }

    /// Wait for the control socket to answer, then hand the host back.
    async fn ready(self) -> Self {
        let _ = connect(&self.control).await;
        self
    }

    async fn connect(&self) -> Client {
        connect(&self.control).await
    }

    pub(in crate::runner) fn finish(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for RunningHost {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Connect to a host that is still binding its socket.
async fn connect(control: &Path) -> Client {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        match Client::connect(control).await {
            Ok(client) => return client,
            Err(error) => {
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "the fixture gateway never answered on {}: {error}",
                    control.display()
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Run one async scenario on its own fixture runtime.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("fixture runtime")
        .block_on(future)
}

/// One desired route owned by a live checkout under `root`.
fn route(root: &Path, domain: &str, name: &str) -> DesiredRoute {
    let project = root.join("checkouts").join(name);
    std::fs::create_dir_all(&project).expect("checkout fixture");
    DesiredRoute {
        domain: domain.to_owned(),
        target: Some("127.0.0.1:1".to_owned()),
        dns_ip: None,
        tcp_port: None,
        tcp_target: None,
        source: "task".to_owned(),
        project: project.to_string_lossy().into_owned(),
        managed_listener: None,
        tls: false,
        registered: "2026-12-06T00:00:00Z".to_owned(),
        extra: BTreeMap::new(),
    }
}

/// The machine-facts database of one Effigy home.
fn database(home: &Path) -> PathBuf {
    home.join(".effigy/state/machine.db")
}

/// Publish a fixture record: create the row through the public write path, then
/// replace its payload with bytes an older build wrote.
fn seed_record(home: &Path, record: &Value) {
    upsert_desired_routes(
        home,
        &[DesiredRoute {
            domain: "seed.test".to_owned(),
            target: Some("127.0.0.1:1".to_owned()),
            dns_ip: None,
            tcp_port: None,
            tcp_target: None,
            source: "manual".to_owned(),
            project: home.to_string_lossy().into_owned(),
            managed_listener: None,
            tls: false,
            registered: "2026-12-05T00:00:00Z".to_owned(),
            extra: BTreeMap::new(),
        }],
    )
    .expect("create the route record");
    let connection = rusqlite::Connection::open(database(home)).expect("open machine.db");
    let name = ResourceId::store(Scope::Machine, ROW)
        .expect("fixed row identity")
        .name()
        .to_string();
    let updated = connection
        .execute(
            "UPDATE resources SET state=?1 WHERE name=?2",
            rusqlite::params![record.to_string(), name],
        )
        .expect("seed the route payload");
    assert_eq!(updated, 1, "the route row exists");
}

/// The record as it stands in the fixture database.
fn stored_record(home: &Path) -> Value {
    let connection = rusqlite::Connection::open(database(home)).expect("open machine.db");
    let name = ResourceId::store(Scope::Machine, ROW)
        .expect("fixed row identity")
        .name()
        .to_string();
    let state: String = connection
        .query_row("SELECT state FROM resources WHERE name=?1", [name], |row| {
            row.get(0)
        })
        .expect("read the route payload");
    serde_json::from_str(&state).expect("the stored record is JSON")
}

/// The routes of a stored record, keyed by domain.
fn stored_routes(home: &Path) -> serde_json::Map<String, Value> {
    stored_record(home)["documents"]["routes"]["routes"]
        .as_object()
        .cloned()
        .expect("the record holds a route table")
}

/// A snapshot as an Effigy build before the Barge migration wrote it: HTTP+TLS,
/// two DNS-only TCP aliases and one dual route, plus the retired documents.
fn legacy_snapshot() -> Value {
    json!({
        "schema": 1,
        "revision": 7,
        "documents": {
            "routes": {"routes": {
                "app.test": {
                    "domain": "app.test",
                    "target": "127.0.0.1:3000",
                    "dns_ip": null,
                    "tcp_port": null,
                    "tcp_target": null,
                    "source": "task",
                    "project": "/work/app",
                    "tls": true,
                    "registered": "2026-12-05T10:00:00Z",
                },
                "mysql.test": {
                    "domain": "mysql.test",
                    "target": null,
                    "dns_ip": "127.1.0.1",
                    "tcp_port": 3306,
                    "tcp_target": "127.0.0.1:3307",
                    "source": "container",
                    "project": "/work/db",
                    "tls": false,
                    "registered": "2026-12-05T10:01:00Z",
                },
                "memcached.test": {
                    "domain": "memcached.test",
                    "target": null,
                    "dns_ip": "127.1.0.1",
                    "tcp_port": 11211,
                    "tcp_target": "127.0.0.1:11212",
                    "source": "container",
                    "project": "/work/cache",
                    "tls": false,
                    "registered": "2026-12-05T10:02:00Z",
                },
                "both.test": {
                    "domain": "both.test",
                    "target": "127.0.0.1:8080",
                    "dns_ip": "127.1.0.2",
                    "tcp_port": 5433,
                    "tcp_target": "127.0.0.1:5432",
                    "source": "manual",
                    "project": "/work/dual",
                    "tls": false,
                    "registered": "2026-12-05T10:03:00Z",
                },
            }},
            "ports": {"ports": {"3000": "app"}},
            "loopback": {"loopback": {"127.1.0.1": "db"}},
        },
        "imported_sha256": {},
        "domains": {"app.test": {"project": "/work/app"}},
        "quarantined": {},
    })
}

// ---- the durable record -----------------------------------------------------

#[test]
fn a_legacy_record_reads_losslessly_and_rewrites_in_place() {
    let home = Fixture::short_home("ef-gw-db-").expect("fixture home");
    let legacy = legacy_snapshot();
    seed_record(home.path(), &legacy);

    let routes = load_desired_routes(home.path()).expect("read the legacy record");
    assert_eq!(
        routes
            .iter()
            .map(|route| route.domain.as_str())
            .collect::<Vec<_>>(),
        vec!["app.test", "both.test", "memcached.test", "mysql.test"]
    );

    let app = &routes[0];
    assert_eq!(app.target.as_deref(), Some("127.0.0.1:3000"));
    assert!(app.tls);
    assert_eq!(app.source, "task");
    assert_eq!(app.project, "/work/app");
    assert_eq!(app.registered, "2026-12-05T10:00:00Z");

    let dual = &routes[1];
    assert_eq!(dual.target.as_deref(), Some("127.0.0.1:8080"));
    assert_eq!(dual.dns_ip, Some(Ipv4Addr::new(127, 1, 0, 2)));
    assert_eq!(dual.tcp_port, Some(5433));
    assert_eq!(dual.tcp_target.as_deref(), Some("127.0.0.1:5432"));

    let mysql = &routes[3];
    assert_eq!(mysql.target, None);
    assert_eq!(mysql.dns_ip, Some(Ipv4Addr::new(127, 1, 0, 1)));
    assert_eq!(mysql.tcp_port, Some(3306));

    // The record becomes a Barge route with Effigy's ownership, including the
    // checkout the host may later use to take the domain over.
    let wanted = app
        .to_barge_route(AliasBind::Native)
        .expect("convert")
        .expect("a route");
    assert_eq!(wanted.name, "app.test");
    assert_eq!(wanted.upstream.as_deref(), Some("127.0.0.1:3000"));
    assert!(wanted.tls);
    assert_eq!(wanted.owner.tool, "effigy");
    assert_eq!(wanted.owner.token, "/work/app");
    assert_eq!(
        wanted.owner.checkout.as_deref(),
        Some(Path::new("/work/app"))
    );

    let wanted = mysql
        .to_barge_route(AliasBind::Native)
        .expect("convert")
        .expect("a route");
    assert_eq!(wanted.upstream, None);
    assert_eq!(
        wanted.tcp.expect("alias").bind,
        SocketAddrV4::new(Ipv4Addr::new(127, 1, 0, 1), 3306)
    );

    // Writing the same routes back keeps every field the record already had,
    // including the documents a pinned build still writes.
    upsert_desired_routes(home.path(), &routes).expect("rewrite the record");
    let stored = stored_record(home.path());
    assert_eq!(stored["schema"], json!(1));
    assert_eq!(stored["documents"]["ports"], legacy["documents"]["ports"]);
    assert_eq!(
        stored["documents"]["loopback"],
        legacy["documents"]["loopback"]
    );
    assert_eq!(stored["domains"], legacy["domains"]);
    assert_eq!(
        stored_routes(home.path()),
        legacy["documents"]["routes"]["routes"]
            .as_object()
            .cloned()
            .expect("the fixture holds a table")
    );
}

#[test]
fn a_home_without_a_record_desires_nothing() {
    let home = Fixture::short_home("ef-gw-none-").expect("fixture home");
    assert!(load_desired_routes(home.path())
        .expect("read an absent record")
        .is_empty());
    let missing = home.path().join("never-created");
    assert!(load_desired_routes(&missing)
        .expect("a missing home reads as no routes")
        .is_empty());
    assert!(!missing.exists(), "reading never creates the home");
}

#[test]
fn remove_desired_routes_drops_only_the_named_domains() {
    let home = Fixture::short_home("ef-gw-remove-").expect("fixture home");
    let root = home.path().join("workspace");
    let kept = route(&root, "kept.test", "kept");
    let removed = route(&root, "removed.test", "removed");
    upsert_desired_routes(home.path(), &[kept.clone(), removed.clone()]).expect("write two routes");

    remove_desired_routes(home.path(), &["removed.test".to_owned()]).expect("remove one route");
    let routes = load_desired_routes(home.path()).expect("read the record");
    assert_eq!(routes, vec![kept]);
}

#[test]
fn a_fully_qualified_domain_normalizes_without_writing_endpoint_claims() {
    let home = gateway_state("gw-fqdn");
    let wanted = route(home.path(), "App.Test.", "checkout");
    upsert_desired_routes(home.path(), &[wanted]).expect("record a fully qualified route");
    assert!(stored_routes(home.path()).contains_key("app.test"));

    let claims: i64 = rusqlite::Connection::open(database(home.path()))
        .unwrap()
        .query_row("SELECT count(*) FROM claims", [], |row| row.get(0))
        .expect("read claims count");
    assert_eq!(claims, 0, "route writes no longer publish endpoint claims");
}

#[test]
fn a_database_with_existing_endpoint_claims_still_opens_and_updates() {
    let home = gateway_state("gw-legacy-claims");
    let first = route(home.path(), "app.test", "checkout");
    upsert_desired_routes(home.path(), std::slice::from_ref(&first)).expect("seed route");

    // Simulate a database written by an older release that populated an
    // endpoint resource row and live claim beside the route table.
    let endpoint = ResourceId::endpoint(EndpointKind::Domain, "app.test").unwrap();
    let owner = ResourceId::store(Scope::Machine, ROW).unwrap();
    let conn = rusqlite::Connection::open(database(home.path())).unwrap();
    conn.execute(
        "INSERT INTO resources(name, canonical, kind, scope, label, authority, generation, updated_at) VALUES (?1, ?2, ?3, 'machine', ?4, 'claims', 1, 0)",
        rusqlite::params![
            endpoint.name().to_string(),
            endpoint.canonical(),
            endpoint.kind() as i64,
            endpoint.label()
        ],
    )
    .expect("insert legacy endpoint resource");
    conn.execute(
        "INSERT INTO claims(resource, holder, run_id, reservation_token, state, generation, revision, details) VALUES (?1, ?2, NULL, NULL, 'live', 1, 1, '{}')",
        rusqlite::params![endpoint.name().to_string(), owner.name().to_string()],
    )
    .expect("insert legacy claim");
    drop(conn);

    let loaded = load_desired_routes(home.path()).expect("read db holding claims");
    assert_eq!(loaded, vec![first.clone()]);

    let second = route(home.path(), "api.test", "checkout");
    upsert_desired_routes(home.path(), std::slice::from_ref(&second))
        .expect("update db holding claims");
    let loaded = load_desired_routes(home.path()).expect("re-read updated db");
    assert_eq!(loaded, vec![second, first]);
}

#[test]
fn tcp_alias_diagnostics_distinguish_conflicting_binds_and_unbound_routes() {
    let alias = |domain, ip, port, target: Option<&str>| DesiredRoute {
        dns_ip: ip,
        tcp_port: port,
        tcp_target: target.map(str::to_owned),
        ..DesiredRoute::new(domain, "fixture", "container")
    };
    let other_ip = Ipv4Addr::new(127, 1, 0, 1);
    let routes = [
        alias("one.test", None, Some(5432), Some("127.0.0.1:15432")),
        alias(
            "two.test",
            Some(Ipv4Addr::LOCALHOST),
            Some(5432),
            Some("127.0.0.1:25432"),
        ),
        alias(
            "three.test",
            Some(other_ip),
            Some(5432),
            Some("127.0.0.1:15432"),
        ),
        alias(
            "four.test",
            Some(other_ip),
            Some(5432),
            Some("127.0.0.1:15432"),
        ),
        alias("missing.test", None, Some(5432), None),
        alias("invalid.test", None, Some(6379), Some("unknown")),
        alias("zero.test", None, Some(0), Some("127.0.0.1:6379")),
        alias("http.test", None, None, None),
    ];
    let conflicts = tcp_bind_conflicts(&routes);
    assert_eq!(conflicts.len(), 1);
    assert_eq!(
        conflicts[&(Ipv4Addr::LOCALHOST, 5432)],
        [&routes[0], &routes[1]]
    );
    let unbound = unbound_tcp_aliases(&routes)
        .map(|(route, port)| (route.domain.as_str(), port))
        .collect::<Vec<_>>();
    assert_eq!(
        unbound,
        [
            ("missing.test", 5432),
            ("invalid.test", 6379),
            ("zero.test", 0)
        ]
    );
}

#[test]
fn a_live_conflict_keeps_acknowledged_routes_and_restores_unsent_desired_routes() {
    let home = gateway_state("gw-rollback");
    let paths = private_paths(home.path());
    let host = RunningHost::spawn(home.path());
    host.wait_until_ready();

    let occupied = TcpListener::bind("127.0.0.1:0").expect("live foreign target");
    block_on(async {
        host.connect()
            .await
            .register(barge_gateway::Route::new(
                "occupied.test",
                occupied.local_addr().unwrap().to_string(),
                Owner::new("barge", "foreign"),
            ))
            .await
            .expect("publish the foreign route");
    });
    let first = route(home.path(), "first.test", "checkout");
    let refused = route(home.path(), "occupied.test", "checkout");
    let previous = route(home.path(), "unsent.test", "checkout");
    register_routes_sync(&paths, home.path(), std::slice::from_ref(&previous))
        .expect("publish the previous unsent route");
    let unsent = DesiredRoute {
        target: Some("127.0.0.1:2".to_owned()),
        ..previous.clone()
    };

    let error = register_routes_sync(&paths, home.path(), &[first.clone(), refused, unsent])
        .expect_err("the Barge host refuses the occupied name");
    assert!(error.reason().contains("foreign route"), "{error}");
    assert!(error.reason().contains("occupied.test"), "{error}");
    assert_eq!(
        load_desired_routes(home.path()).unwrap(),
        [first, previous.clone()]
    );
    let live = list_routes_sync(&paths).unwrap().unwrap();
    assert_eq!(live.len(), 3);
    let occupied = live
        .iter()
        .find(|entry| entry.route.name == "occupied.test")
        .unwrap();
    assert_eq!(occupied.route.owner.tool, "barge");
    let unsent = live
        .iter()
        .find(|entry| entry.route.name == "unsent.test")
        .unwrap();
    assert_eq!(unsent.route.upstream, previous.target);
}

#[test]
fn deregistration_with_no_host_withdraws_only_the_named_checkout_route() {
    let home = gateway_state("gw-offline");
    let paths = private_paths(home.path());
    let kept = route(home.path(), "kept.test", "other");
    let removed = route(home.path(), "removed.test", "checkout");
    let same_checkout = route(home.path(), "another.test", "checkout");
    upsert_desired_routes(
        home.path(),
        &[kept.clone(), removed.clone(), same_checkout.clone()],
    )
    .expect("seed desired routes");

    let names = [removed.domain.clone(), kept.domain.clone()];
    let withdrawn = deregister_routes_sync(&paths, home.path(), &removed.project, &names)
        .expect("no listening host is needed to clear desired routes");
    assert_eq!(withdrawn, [removed]);
    assert_eq!(
        load_desired_routes(home.path()).unwrap(),
        [same_checkout, kept]
    );
}

#[test]
fn deregistration_with_a_cancelled_workload_clears_live_and_desired_routes() {
    use crate::contract_test_support::run_in_isolated_test_process;
    use effigy_kernel::ctx::StopCause;
    use effigy_kernel::signal::{RouterPolicy, SignalRouter};

    if run_in_isolated_test_process(
        "runner::gateway_client::tests::deregistration_with_a_cancelled_workload_clears_live_and_desired_routes",
    ) {
        return;
    }

    let router = SignalRouter::install(RouterPolicy::Inline).expect("private test signal router");
    let cancelled = router.root_cancel();
    crate::runner::adopt_signal_router(router);

    let home = gateway_state("gw");
    let paths = private_paths(home.path());
    let host = RunningHost::spawn(home.path());
    host.wait_until_ready();
    let removed = route(home.path(), "stopped.test", "stopped");
    let retained = route(home.path(), "retained.test", "retained");
    register_routes_sync(&paths, home.path(), &[removed.clone(), retained.clone()]).unwrap();

    cancelled.cancel(StopCause::Signal(libc::SIGTERM));

    let unpublished = route(home.path(), "cancelled.test", "stopped");
    let error = register_routes_sync(&paths, home.path(), &[unpublished]).unwrap_err();
    assert!(
        error.to_string().contains("cancelled by SIGTERM"),
        "{error}"
    );

    let withdrawn = deregister_routes_sync(
        &paths,
        home.path(),
        &removed.project,
        std::slice::from_ref(&removed.domain),
    )
    .expect("settle the stopped route under the cleanup context");
    assert_eq!(withdrawn, [removed]);
    assert_eq!(
        load_desired_routes(home.path()).unwrap().as_slice(),
        std::slice::from_ref(&retained)
    );
    let live = list_routes_sync(&paths).unwrap().unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].route.name, retained.domain);
}

#[test]
fn an_unexportable_row_is_not_a_barge_route() {
    let route = DesiredRoute {
        domain: "legacy.test".to_owned(),
        target: None,
        dns_ip: None,
        tcp_port: None,
        tcp_target: None,
        source: "manual".to_owned(),
        project: "/work/legacy".to_owned(),
        managed_listener: None,
        tls: false,
        registered: "2026-12-05T00:00:00Z".to_owned(),
        extra: BTreeMap::new(),
    };
    assert!(route
        .to_barge_route(AliasBind::Native)
        .expect("convert")
        .is_none());

    let no_checkout = DesiredRoute {
        project: String::new(),
        ..route
    };
    assert!(no_checkout
        .to_barge_route(AliasBind::Native)
        .expect("convert")
        .is_none());
}

#[test]
fn a_gone_checkout_needs_its_parent_to_still_exist() {
    let root = Fixture::short_home("ef-gw-gone-").expect("fixture home");
    let parent = root.path().join("worktrees");
    std::fs::create_dir_all(&parent).expect("worktrees");
    let deleted = parent.join("deleted-checkout");
    assert!(checkout_is_gone(&deleted.to_string_lossy()));
    std::fs::create_dir_all(&deleted).expect("checkout");
    assert!(!checkout_is_gone(&deleted.to_string_lossy()));
    let unmounted = root.path().join("AbsentVolume/checkout");
    assert!(!checkout_is_gone(&unmounted.to_string_lossy()));
    assert!(!checkout_is_gone("relative/checkout"));
}

// ---- host configuration -----------------------------------------------------

#[test]
fn a_production_host_follows_barge_paths_and_its_installation_receipt() {
    let fixture = Fixture::short_home("ef-gw-prod-").expect("fixture home");
    let state_dir = fixture.path().join("barge-state");
    let _env = ScopedEnv::set("BARGE_STATE_DIR", &state_dir);

    let paths = production_paths().expect("Barge resolves the machine gateway");
    assert_eq!(paths.state, state_dir.join("gateway"));
    let config = host_config(paths, None).expect("production host configuration");
    assert_eq!(config.identity, "effigy");
    assert!(config.control_shutdown);
    assert_eq!(config.status_prefix.as_deref(), Some("/_effigy"));
    assert_eq!(config.local_tlds, vec!["test".to_owned()]);
    assert_eq!(config.idle_grace, None);

    let state = state_dir.join("gateway");
    std::fs::create_dir_all(&state).expect("gateway state");
    std::fs::write(
        state.join("installation.json"),
        r#"{"executable":"/usr/local/bin/barge","high_ports":true,"mkcert":"/opt/homebrew/bin/mkcert","suffixes":["test","dev.example"]}"#,
    )
    .expect("installation receipt");
    let paths = production_paths().expect("Barge resolves the machine gateway");
    let config = host_config(paths, None).expect("production host configuration");
    assert_eq!(
        config.local_tlds,
        vec!["test".to_owned(), "dev.example".to_owned()]
    );
    assert_eq!(config.idle_grace, None);

    // An unreadable receipt is not a reason to refuse a host: the built-in
    // defaults still describe a working gateway.
    std::fs::write(state.join("installation.json"), b"not json").expect("broken receipt");
    let paths = production_paths().expect("Barge resolves the machine gateway");
    let config = host_config(paths, None).expect("a broken receipt keeps the defaults");
    assert_eq!(config.local_tlds, vec!["test".to_owned()]);
}

#[test]
fn effigy_setup_receipt_honors_adopted_ca_and_legacy_defaults() {
    use std::os::unix::fs::PermissionsExt as _;

    use super::paths::{
        gateway_ca_file_in, gateway_issuer, read_effigy_setup, EffigySetup, EFFIGY_SETUP_RECEIPT,
        INSTALLATION_RECEIPT,
    };

    let fixture = Fixture::short_home("ef-gw-setup-ca-").expect("fixture home");
    let state = fixture.path().join("gateway");
    std::fs::create_dir_all(&state).expect("gateway state");

    // Legacy `effigy-setup.json` without `ca_root` / `ca_external` still parses cleanly.
    std::fs::write(
        state.join(EFFIGY_SETUP_RECEIPT),
        r#"{"pending":false,"suffixes":["test"],"broker_digest":"abc"}"#,
    )
    .expect("legacy setup receipt");
    let legacy = read_effigy_setup(&state)
        .expect("read legacy receipt")
        .expect("receipt present");
    assert_eq!(legacy.ca_root, None);
    assert!(!legacy.ca_external);
    gateway_issuer(&state).expect("legacy receipt uses managed <state>/ca");

    // Adopted external CA in `effigy-setup.json` is resolved by both `gateway_issuer` and `gateway_ca_file_in`.
    let external_ca = fixture.path().join("mkcert-caroot");
    std::fs::create_dir_all(&external_ca).expect("external ca dir");
    let pem = external_ca.join("rootCA.pem");
    let key = external_ca.join("rootCA-key.pem");
    std::fs::write(
        &pem,
        "-----BEGIN CERTIFICATE-----\nfake\n-----END CERTIFICATE-----\n",
    )
    .expect("rootCA.pem");
    std::fs::write(
        &key,
        "-----BEGIN PRIVATE KEY-----\nfake\n-----END PRIVATE KEY-----\n",
    )
    .expect("rootCA-key.pem");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o400)).expect("chmod key");

    let adopted = EffigySetup {
        pending: false,
        suffixes: vec!["test".to_owned()],
        #[cfg(target_os = "macos")]
        broker_digest: "abc".to_owned(),
        ca_root: Some(external_ca.clone()),
        ca_external: true,
    };
    std::fs::write(
        state.join(EFFIGY_SETUP_RECEIPT),
        serde_json::to_vec(&adopted).expect("serialize adopted setup"),
    )
    .expect("write adopted receipt");

    let round_tripped = read_effigy_setup(&state)
        .expect("read adopted receipt")
        .expect("adopted receipt present");
    assert_eq!(
        round_tripped.ca_root.as_deref(),
        Some(external_ca.as_path())
    );
    assert!(round_tripped.ca_external);
    assert_eq!(gateway_ca_file_in(&state).as_deref(), Some(pem.as_path()));
    gateway_issuer(&state).expect("adopted external CA validates and loads");

    // If the external CA key goes missing, `gateway_issuer` refuses rather than replacing it.
    std::fs::remove_file(&key).expect("remove external key");
    let error = gateway_issuer(&state).expect_err("missing external key must be refused");
    assert!(
        error
            .step()
            .contains("adopt the installed machine gateway CA"),
        "{error}"
    );

    // Barge's `installation.json` still takes precedence over `effigy-setup.json`.
    let barge_ca = fixture.path().join("barge-ca");
    std::fs::create_dir_all(&barge_ca).expect("barge ca dir");
    let barge_pem = barge_ca.join("rootCA.pem");
    std::fs::write(
        &barge_pem,
        "-----BEGIN CERTIFICATE-----\nbarge\n-----END CERTIFICATE-----\n",
    )
    .expect("barge rootCA.pem");
    std::fs::write(
        state.join(INSTALLATION_RECEIPT),
        serde_json::json!({
            "ca_root": barge_ca,
            "ca_external": false,
            "suffixes": ["test"],
        })
        .to_string(),
    )
    .expect("write installation receipt");
    assert_eq!(
        gateway_ca_file_in(&state).as_deref(),
        Some(barge_pem.as_path())
    );
}

#[test]
fn a_private_host_is_ephemeral_and_identified_as_effigy() {
    let fixture = Fixture::short_home("ef-gw-private-").expect("fixture home");
    let config = host_config(private_paths(fixture.path()), Some(fixture.path()))
        .expect("private host configuration");
    assert_eq!(config.identity, "effigy");
    assert!(config.control_shutdown);
    assert_eq!(config.dns_bind.port(), 0);
    assert_eq!(config.http_bind.port(), 0);
    assert_eq!(config.https_bind.port(), 0);
    assert_eq!(
        config.paths.control,
        fixture.path().join("control.sock"),
        "a private host keeps its socket in its own root"
    );
}

// ---- reconciliation against a live host -------------------------------------

/// The live route table of one host, keyed by domain.
async fn listed(client: &mut Client) -> BTreeMap<String, barge_gateway::RouteEntry> {
    client
        .list()
        .await
        .expect("list the live routes")
        .into_iter()
        .map(|entry| (entry.route.name.clone(), entry))
        .collect()
}

#[test]
fn reconciliation_registers_live_routes_and_records_every_skip() {
    block_on(async {
        let home = Fixture::short_home("ef-gw-live-").expect("fixture home");
        let workspace = home.path().join("workspace");
        let gateway = gateway_state("ef-gw-live-gw-");
        let host = RunningHost::spawn(gateway.path()).ready().await;
        let mut client = host.connect().await;

        // A route another tool already holds, with a live upstream: Barge only
        // lets a claim be taken over when the incumbent's target is dead.
        let incumbent = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("a live upstream for the other tool's route");
        let incumbent = incumbent.local_addr().expect("the incumbent address");
        client
            .register(barge_gateway::Route::new(
                "held.test",
                incumbent.to_string(),
                Owner::new("barge", "barge"),
            ))
            .await
            .expect("the other tool registers its own route");

        let mut app = route(&workspace, "app.test", "app");
        app.tls = true;
        // A private host only accepts ephemeral alias ports, and a desired
        // route names a concrete one, so this alias-only row is not a route a
        // host can be asked for. Its conversion is proven directly instead.
        let mut db = route(&workspace, "db.test", "db");
        db.target = None;
        db.dns_ip = Some(Ipv4Addr::new(127, 1, 0, 1));
        db.tcp_port = Some(0);
        db.tcp_target = Some("127.0.0.1:3307".to_owned());
        let mut dual = route(&workspace, "dual.test", "dual");
        dual.tcp_port = Some(0);
        dual.tcp_target = Some("127.0.0.1:5432".to_owned());

        let mut gone = route(&workspace, "gone.test", "gone");
        let gone_path = PathBuf::from(&gone.project);
        std::fs::remove_dir_all(&gone_path).expect("delete the checkout");
        gone.project = gone_path.to_string_lossy().into_owned();

        let mut unmounted = route(&workspace, "unmounted.test", "unmounted");
        unmounted.project = workspace
            .join("AbsentVolume/checkout")
            .to_string_lossy()
            .into_owned();

        let mut invalid = route(&workspace, "invalid.test", "invalid");
        invalid.target = None;
        let mut no_project = route(&workspace, "noproject.test", "noproject");
        no_project.project = String::new();

        let mut held = route(&workspace, "held.test", "held");
        held.tls = false;
        held.target = Some("127.0.0.1:2".to_owned());
        let after = route(&workspace, "after.test", "after");

        let desired = vec![
            app.clone(),
            db.clone(),
            dual.clone(),
            gone.clone(),
            unmounted.clone(),
            invalid,
            no_project,
            held,
            after.clone(),
        ];
        upsert_desired_routes(home.path(), &desired).expect("write the desired routes");
        let stored = load_desired_routes(home.path()).expect("read the desired routes");
        assert_eq!(stored.len(), desired.len());

        let first = reconcile_desired_routes(&mut client, &stored, AliasBind::Ephemeral)
            .await
            .expect("reconcile the desired routes");
        assert_eq!(
            first.registered,
            vec![
                "after.test".to_owned(),
                "app.test".to_owned(),
                "dual.test".to_owned(),
                "unmounted.test".to_owned(),
            ]
        );
        assert!(first.already_present.is_empty());
        assert_eq!(first.skipped_gone, vec!["gone.test".to_owned()]);
        assert_eq!(
            first
                .skipped_invalid
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            vec!["db.test", "invalid.test", "noproject.test"]
        );
        assert!(
            first
                .skipped_invalid
                .iter()
                .all(|(_, reason)| !reason.is_empty()),
            "a skipped route names why it was skipped"
        );
        assert_eq!(first.conflicts.len(), 1);
        assert_eq!(first.conflicts[0].0, "held.test");
        assert!(
            !first.conflicts[0].1.is_empty(),
            "the conflict names Barge's own reason"
        );

        let live = listed(&mut client).await;
        assert_eq!(live.len(), 5, "four Effigy routes and one foreign route");
        assert_eq!(live["held.test"].route.owner.tool, "barge");
        assert_eq!(
            live["held.test"].route.upstream.as_deref(),
            Some(incumbent.to_string().as_str()),
            "a route another tool owns is never touched"
        );
        for domain in ["app.test", "dual.test", "unmounted.test", "after.test"] {
            let entry = &live[domain];
            assert_eq!(entry.route.owner.tool, "effigy", "{domain}");
            assert_eq!(
                entry.route.owner.checkout.as_deref(),
                Some(Path::new(&stored_project(&stored, domain))),
                "{domain} records the checkout it belongs to"
            );
        }
        assert!(live["app.test"].route.tls);
        assert!(
            live["dual.test"].route.tcp.is_none(),
            "a zero-port alias is not a route a host can be asked for"
        );
        assert!(!live.contains_key("db.test"));
        assert!(!live.contains_key("gone.test"));
        assert!(!live.contains_key("invalid.test"));

        // A second pass changes nothing and re-registers nothing.
        let second = reconcile_desired_routes(&mut client, &stored, AliasBind::Ephemeral)
            .await
            .expect("reconcile again");
        assert!(second.registered.is_empty(), "{second:?}");
        assert_eq!(
            second.already_present,
            vec![
                "after.test".to_owned(),
                "app.test".to_owned(),
                "dual.test".to_owned(),
                "unmounted.test".to_owned(),
            ]
        );
        assert_eq!(second.skipped_gone, first.skipped_gone);
        assert_eq!(second.skipped_invalid, first.skipped_invalid);
        assert_eq!(second.conflicts.len(), 1);
        assert_eq!(second.conflicts[0].0, "held.test");
        assert_eq!(listed(&mut client).await.len(), 5);
    });
}

/// The recorded checkout of one desired route, by domain.
fn stored_project(routes: &[DesiredRoute], domain: &str) -> String {
    routes
        .iter()
        .find(|route| route.domain == domain)
        .expect("the route is in the fixture")
        .project
        .clone()
}

#[test]
fn a_reinstalled_host_gets_every_live_route_back() {
    block_on(async {
        let home = Fixture::short_home("ef-gw-reinstall-").expect("fixture home");
        let workspace = home.path().join("workspace");
        let first_gateway = gateway_state("ef-gw-re1-");
        let second_gateway = gateway_state("ef-gw-re2-");
        let desired = vec![
            route(&workspace, "app.test", "app"),
            route(&workspace, "api.test", "api"),
        ];
        upsert_desired_routes(home.path(), &desired).expect("write the desired routes");

        // The first gateway serves the routes from Effigy's record.
        let first = RunningHost::spawn(first_gateway.path()).ready().await;
        let mut client = first.connect().await;
        let stored = load_desired_routes(home.path()).expect("read the desired routes");
        let report = reconcile_desired_routes(&mut client, &stored, AliasBind::Ephemeral)
            .await
            .expect("reconcile into the first host");
        assert_eq!(report.registered, vec!["api.test", "app.test"]);
        assert_eq!(listed(&mut client).await.len(), 2);

        // A reinstall starts an empty host with a brand-new state directory.
        client.stop("effigy").await.expect("stop the first host");
        drop(client);
        drop(first);
        let mut spawned: Option<RunningHost> = None;
        let report = ensure_connected_and_reconcile(
            &private_paths(second_gateway.path()),
            home.path(),
            || {
                spawned = Some(RunningHost::spawn(second_gateway.path()));
                Ok(())
            },
        )
        .await
        .expect("start and reconcile the reinstalled host");
        let second = spawned
            .expect("the reconciliation started a host")
            .ready()
            .await;
        assert_eq!(report.registered, vec!["api.test", "app.test"]);
        let mut client = second.connect().await;
        let live = listed(&mut client).await;
        assert_eq!(live.len(), 2, "every live Effigy route came back");
        assert_eq!(live["app.test"].route.owner.tool, "effigy");
        assert_eq!(live["api.test"].route.owner.tool, "effigy");
    });
}

#[test]
fn a_removed_route_does_not_come_back_after_a_reinstall() {
    block_on(async {
        let home = Fixture::short_home("ef-gw-forget-").expect("fixture home");
        let workspace = home.path().join("workspace");
        let kept = route(&workspace, "kept.test", "kept");
        let removed = route(&workspace, "removed.test", "removed");
        upsert_desired_routes(home.path(), &[kept.clone(), removed.clone()])
            .expect("write the desired routes");

        let first_gateway = gateway_state("ef-gw-fg1-");
        let second_gateway = gateway_state("ef-gw-fg2-");
        let first = RunningHost::spawn(first_gateway.path()).ready().await;
        let mut client = first.connect().await;
        let stored = load_desired_routes(home.path()).expect("read the desired routes");
        let report = reconcile_desired_routes(&mut client, &stored, AliasBind::Ephemeral)
            .await
            .expect("reconcile into the first host");
        assert_eq!(report.registered, vec!["kept.test", "removed.test"]);

        client.stop("effigy").await.expect("stop the first host");
        drop(client);
        drop(first);
        // A stopped host still has its saved routes. Reconciliation withdraws
        // the Effigy route even when the removal happened while it was down.
        remove_desired_routes(home.path(), &["removed.test".to_owned()])
            .expect("forget the desired route");
        let mut restarted = RunningHost::spawn(first_gateway.path()).ready().await;
        let mut client = restarted.connect().await;
        let stored = load_desired_routes(home.path()).expect("desired routes after down");
        let report = reconcile_desired_routes(&mut client, &stored, AliasBind::Ephemeral)
            .await
            .expect("reconcile after restart");
        assert_eq!(report.withdrawn, vec!["removed.test"]);
        assert!(!listed(&mut client).await.contains_key("removed.test"));
        restarted.finish();

        let second = RunningHost::spawn(second_gateway.path()).ready().await;
        let mut client = second.connect().await;
        let stored = load_desired_routes(home.path()).expect("read the desired routes");
        let report = reconcile_desired_routes(&mut client, &stored, AliasBind::Ephemeral)
            .await
            .expect("reconcile into the reinstalled host");
        assert_eq!(report.registered, vec!["kept.test"]);
        let live = listed(&mut client).await;
        assert_eq!(live.len(), 1);
        assert!(live.contains_key("kept.test"));
        assert!(
            !live.contains_key("removed.test"),
            "a forgotten route is not resurrected"
        );
    });
}

/// One row the host refuses, beside rows it accepts, must not stop the pass.
/// Barge rejects a label with a character outside letters, digits and hyphens,
/// and refuses a certificate it cannot issue; both are properties of that row.
#[test]
fn a_refused_route_does_not_stop_the_rest_of_the_pass() {
    block_on(async {
        let home = Fixture::short_home("ef-gw-refuse-").expect("fixture home");
        let workspace = home.path().join("workspace");
        let gateway = gateway_state("ef-gw-refuse-gw-");
        let host = RunningHost::spawn(gateway.path()).ready().await;
        let mut client = host.connect().await;

        let mut bad_name = route(&workspace, "bad_name.test", "bad-name");
        bad_name.target = Some("127.0.0.1:1".to_owned());
        let mut bad_certificate = route(&workspace, "tls.broken.test", "bad-certificate");
        bad_certificate.tls = true;
        let before = route(&workspace, "before.test", "before");
        let after = route(&workspace, "after.test", "after");
        let desired = vec![before.clone(), bad_name, bad_certificate, after.clone()];
        upsert_desired_routes(home.path(), &desired).expect("write the desired routes");
        let stored = load_desired_routes(home.path()).expect("read the desired routes");

        let report = reconcile_desired_routes(&mut client, &stored, AliasBind::Ephemeral)
            .await
            .expect("a refused row does not end the pass");
        assert_eq!(
            report.registered,
            vec!["after.test".to_owned(), "before.test".to_owned()]
        );
        assert_eq!(
            report
                .skipped_invalid
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            vec!["bad_name.test", "tls.broken.test"]
        );
        assert!(
            report.skipped_invalid[0].1.contains("invalid DNS name"),
            "the host's refusal is kept: {:?}",
            report.skipped_invalid[0].1
        );
        assert!(
            report.skipped_invalid[1].1.contains("certificate"),
            "the host's refusal is kept: {:?}",
            report.skipped_invalid[1].1
        );
        assert!(report.conflicts.is_empty());

        let live = listed(&mut client).await;
        assert_eq!(live.len(), 2, "the valid rows still register");
        assert!(live.contains_key("before.test"));
        assert!(live.contains_key("after.test"));
        assert!(!live.contains_key("bad_name.test"));
        assert!(!live.contains_key("tls.broken.test"));
    });
}

#[test]
fn a_running_host_is_never_taken_over_by_the_client() {
    block_on(async {
        let gateway = gateway_state("ef-gw-elect-gw-");
        let state = gateway.path().to_path_buf();
        let host = RunningHost::spawn(&state).ready().await;
        let paths = private_paths(&state);
        let config = host_config(paths.clone(), Some(&state)).expect("private host configuration");
        let outcome = serve_host(
            config,
            None,
            AliasBind::Ephemeral,
            std::future::pending::<()>(),
        )
        .await
        .expect("elect the running host");
        assert_eq!(outcome, HostOutcome::AlreadyServing);
        drop(host);
        assert!(paths.state.exists());
    });
}

#[test]
fn verified_withdrawal_removes_live_routes_when_desired_routes_are_absent_and_surfaces_conflicts_and_unreachable_daemon(
) {
    let home = Fixture::short_home("ef-gw-verify-").expect("fixture home");
    let workspace = home.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("mkdir workspace");
    let checkout = workspace.display().to_string();
    let gateway = gateway_state("ef-gw-verify-gw-");
    let paths = private_paths(gateway.path());

    // 1. Live daemon running, desired routes empty, live route owned by this checkout -> Withdrawn.
    let host = block_on(async { RunningHost::spawn(gateway.path()).ready().await });
    block_on(async {
        let mut client = host.connect().await;
        let own_route = barge_gateway::Route::new(
            "orphan-live.test",
            "127.0.0.1:18081",
            Owner::new(super::EFFIGY_TOOL, &checkout),
        );
        client
            .register(own_route)
            .await
            .expect("seed live route without desired row");
    });

    let outcome = super::withdraw_routes_verified_sync_retaining(
        &paths,
        home.path(),
        &checkout,
        &["orphan-live.test".to_owned()],
        |_| true,
        |_| None,
    )
    .expect("verified withdrawal succeeds");
    assert_eq!(
        outcome.live_status,
        effigy_runtime::write::GatewayLiveWithdrawalStatus::Withdrawn
    );
    assert_eq!(outcome.withdrawn_live, vec!["orphan-live.test".to_owned()]);
    assert!(outcome.conflicts.is_empty());
    assert!(outcome.daemon_error.is_none());

    // 2. Second withdrawal sees no live route -> NonePresent.
    let second = super::withdraw_routes_verified_sync_retaining(
        &paths,
        home.path(),
        &checkout,
        &["orphan-live.test".to_owned()],
        |_| true,
        |_| None,
    )
    .expect("second withdrawal succeeds");
    assert_eq!(
        second.live_status,
        effigy_runtime::write::GatewayLiveWithdrawalStatus::NonePresent
    );
    assert!(second.withdrawn_live.is_empty());
    assert!(second.conflicts.is_empty());

    // 3. Live route owned by another checkout -> OwnerConflict (not silently Ok).
    block_on(async {
        let mut client = host.connect().await;
        let foreign_route = barge_gateway::Route::new(
            "orphan-live.test",
            "127.0.0.1:18082",
            Owner::new(super::EFFIGY_TOOL, "/other/checkout"),
        );
        client
            .register(foreign_route)
            .await
            .expect("seed foreign live route");
    });
    let conflict = super::withdraw_routes_verified_sync_retaining(
        &paths,
        home.path(),
        &checkout,
        &["orphan-live.test".to_owned()],
        |_| true,
        |_| None,
    )
    .expect("withdrawal reports conflict outcome");
    assert_eq!(
        conflict.live_status,
        effigy_runtime::write::GatewayLiveWithdrawalStatus::OwnerConflict
    );
    assert_eq!(conflict.conflicts.len(), 1);
    assert!(
        conflict.conflicts[0].contains("/other/checkout"),
        "{:?}",
        conflict.conflicts
    );

    // 4. Stop host and leave a stale control socket -> DaemonUnreachable with daemon_error.
    drop(host);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !paths.control.exists() {
            let listener =
                std::os::unix::net::UnixListener::bind(&paths.control).expect("stale socket");
            std::fs::set_permissions(&paths.control, std::fs::Permissions::from_mode(0o600))
                .expect("chmod stale socket");
            drop(listener);
        }
        let stale = super::withdraw_routes_verified_sync_retaining(
            &paths,
            home.path(),
            &checkout,
            &["orphan-live.test".to_owned()],
            |_| true,
            |_| None,
        )
        .expect("stale socket reports DaemonUnreachable");
        assert_eq!(
            stale.live_status,
            effigy_runtime::write::GatewayLiveWithdrawalStatus::DaemonUnreachable
        );
        assert!(
            stale.daemon_error.is_some(),
            "existing unreachable socket must carry daemon_error"
        );
        let _ = std::fs::remove_file(&paths.control);
    }

    // 5. No gateway socket at all -> DaemonUnreachable without daemon_error (clean for unconfigured hosts).
    let absent = super::withdraw_routes_verified_sync_retaining(
        &paths,
        home.path(),
        &checkout,
        &["orphan-live.test".to_owned()],
        |_| true,
        |_| None,
    )
    .expect("absent socket reports DaemonUnreachable cleanly");
    assert_eq!(
        absent.live_status,
        effigy_runtime::write::GatewayLiveWithdrawalStatus::DaemonUnreachable
    );
    assert!(
        absent.daemon_error.is_none(),
        "absent socket on unconfigured host must not error"
    );
}
