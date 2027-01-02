use super::*;
use std::net::{Ipv4Addr, UdpSocket};

#[test]
fn sibling_environment_routes_survive_up_reset_and_down_in_both_orders() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    write_switch_fake_docker(&docker_dir.join("docker"));
    let home = private_root(fixture.path(), "home");
    let foreign_ca = private_root(fixture.path(), "foreign-ca");
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (gateway, https, proxy) = start_managed_listener_gateway_addresses(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
    );
    let dns = private_gateway_status(&gateway)
        .expect("private gateway status")
        .endpoints
        .dns;
    let ca = gateway.join("ca/rootCA.pem");
    let checkout = private_root(fixture.path(), "checkout");
    let state = private_root(fixture.path(), "docker-state");
    let upstreams = [
        Upstream::start("hybrid-upstream"),
        Upstream::start("test-db-upstream"),
    ];
    let names = ["hybrid", "test-db"];
    let mut manifest = "[containers]\ndefault = \"hybrid\"\n".to_owned();
    for (name, upstream) in names.into_iter().zip(&upstreams) {
        manifest.push_str(&format!(
            r#"
[containers.{name}]
driver = "colima"
profile = "siblings"
primary_service = "postgres"
working_dir = "/workspace"
startup = "detached"
[containers.{name}.services.postgres]
catalog = "postgres"
[containers.{name}.dns]
base_domain = "{name}.test"
routes = [{{ domain = "ui.{name}.test", target_host = "{}", tls = true }}]
"#,
            upstream.address,
        ));
    }
    // Keep the two listeners on distinct ports outside the client ephemeral
    // range, and hold each reservation until its activation can take over.
    let listener_seed = format!("sibling:listener:{}", checkout.display());
    let _occupied = fixture_listener_socket(&listener_seed);
    let listener = fixture_listener_socket(&listener_seed);
    let broken = fixture_listener_socket(&format!("sibling:broken:{}", checkout.display()));
    manifest.push_str(&listener_manifest(
        &checkout,
        "listener",
        listener.local_addr().expect("listener reservation"),
        false,
    ));
    fs::write(checkout.join("effigy.toml"), &manifest).expect("write sibling manifest");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["add", "effigy.toml"]);
    git(
        &checkout,
        &[
            "-c",
            "user.name=Gateway Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "fixture",
        ],
    );
    for (name, upstream) in names.into_iter().zip(&upstreams) {
        let policy =
            effigy_containers::load_container_policy(&checkout, Some(name)).expect("policy");
        seed_postgres(
            &checkout,
            &state,
            &policy.project_name,
            upstream.address.port(),
        );
    }
    let mut cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home,
        private_gateway: gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: fixture.path().join("docker.log"),
    };
    let container = |name: &str, args: &[&str]| {
        let mut command = Command::new(EFFIGY);
        command
            .current_dir(&checkout)
            .args(["container", name])
            .args(args)
            .env("HOME", &cleanup.home)
            .env("EFFIGY_TEST_CONTAINERS_HOME", cleanup.home.join(".effigy"))
            .env("PATH", &cleanup.effects_path)
            .env("EFFIGY_COMPOSE_BACKEND", "docker")
            .env("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", "1")
            .env(
                "EFFIGY_GATEWAY_PRIVATE_STATE_ROOT",
                &cleanup.private_gateway,
            )
            .env("EFFIGY_GATEWAY_MKCERT_BIN", &cleanup.mkcert)
            .env("EFFECT_LOG", &cleanup.effect_log)
            .env("MKCERT_CALLS", &cleanup.mkcert_calls)
            .env("CAROOT", &cleanup.foreign_ca)
            .env("FOREIGN_CAROOT", &cleanup.foreign_ca)
            .env("FAKE_DOCKER_LOG", &cleanup.docker_log)
            .env("FAKE_OWNED_STATE", &state)
            .env("EFFIGY_EXECUTABLE", EFFIGY);
        run_fixture_cli(
            &format!("sibling environment {name} {}", args[0]),
            &mut command,
        )
    };
    let up = |name: &str| assert_success(container(name, &["up", "--detach"]));
    let table = || RouteTable::load(&gateway).expect("desired routes");
    let assert_served = |name: &str| {
        let http = format!("ui.{name}.test");
        let tcp = format!("postgres.{name}.test");
        let body = format!("{name}-upstream");
        let live = gateway_live_routes(proxy).expect("live routes");
        let endpoint = |domain: &str| {
            live.iter()
                .find(|entry| entry.route.name == domain)
                .unwrap_or_else(|| panic!("{domain} disappeared from live routes: {live:?}"))
        };
        endpoint(&http);
        assert_eq!(dns_answer(dns, &http), Ipv4Addr::LOCALHOST);
        assert_eq!(curl_https(https, &ca, &http, "/"), body);
        let tcp_addr = endpoint(&tcp).tcp_addr.expect("bound TCP endpoint");
        assert_eq!(dns_answer(dns, &tcp), *tcp_addr.ip());
        let mut stream = TcpStream::connect_timeout(&tcp_addr.into(), Duration::from_secs(2))
            .expect("connect to the live TCP alias");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        stream.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("read TCP upstream response");
        assert_eq!(
            response
                .split_once("\r\n\r\n")
                .expect("upstream response")
                .1,
            body
        );
        if name == "hybrid" {
            let listener = "listener.hybrid.test";
            endpoint(listener);
            assert_eq!(dns_answer(dns, listener), Ipv4Addr::LOCALHOST);
            assert!(curl_https(https, &ca, listener, "/").starts_with("hybrid-listener@"));
        }
    };
    let assert_withdrawn = |name: &str| {
        let domains = [format!("ui.{name}.test"), format!("postgres.{name}.test")];
        let live = gateway_live_routes(proxy).expect("live routes");
        for domain in &domains {
            assert!(
                table().lookup(domain).is_none(),
                "desired route {domain} survived"
            );
            assert!(
                live.iter().all(|entry| &entry.route.name != domain),
                "live route {domain} survived"
            );
        }
        if name == "hybrid" {
            assert!(table().lookup("listener.hybrid.test").is_none());
            assert!(live
                .iter()
                .all(|entry| entry.route.name != "listener.hybrid.test"));
        }
    };
    drop(listener);
    for (first, second) in [(names[0], names[1]), (names[1], names[0])] {
        up(first);
        let first_alias = format!("postgres.{first}.test");
        let initial = table();
        let first_ip = initial.lookup(&first_alias).expect("first alias").dns_ip;
        let listener = initial.lookup("listener.hybrid.test");
        let assert_first_unchanged = || {
            assert_served(first);
            let current = table();
            assert_eq!(
                current
                    .lookup(&first_alias)
                    .expect("surviving alias")
                    .dns_ip,
                first_ip
            );
            if first == "hybrid" {
                assert_eq!(current.lookup("listener.hybrid.test"), listener);
            }
        };
        assert_first_unchanged();
        up(second);
        assert_first_unchanged();
        assert_served(second);
        assert_ne!(
            first_ip,
            table()
                .lookup(&format!("postgres.{second}.test"))
                .expect("second alias")
                .dns_ip,
            "different upstreams require different native bindings of port 5432",
        );

        up(second);
        assert_first_unchanged();
        assert_served(second);
        assert_success(container(second, &["reset", "--keep-data", "--json"]));
        assert_withdrawn(second);
        assert_first_unchanged();
        up(second);
        assert_first_unchanged();
        assert_served(second);
        assert_success(container(second, &["down", "--json"]));
        assert_withdrawn(second);
        assert_first_unchanged();
        assert_success(container(first, &["down", "--json"]));
        assert_withdrawn(first);
        assert!(
            table().routes.is_empty(),
            "last owner removed its remaining routes"
        );
    }
    // In attached mode a readiness refusal cleans up the attempted
    // environment, including the other listener that became ready.
    up("test-db");
    manifest.push_str(&listener_manifest(
        &checkout,
        "broken",
        broken.local_addr().expect("broken listener reservation"),
        true,
    ));
    fs::write(checkout.join("effigy.toml"), &manifest).expect("add a failing hybrid listener");
    drop(broken);
    let failed = container("hybrid", &["up", "--attach"]);
    let failure = format!(
        "{}{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr),
    );
    assert!(
        !failed.status.success()
            && failure.contains("broken.hybrid.test")
            && failure.contains("listener.hybrid.test"),
        "{failure}",
    );
    assert_withdrawn("hybrid");
    assert!(table().lookup("broken.hybrid.test").is_none());
    let recorded = fixture_sweep::snapshot_checkouts(std::slice::from_ref(&checkout));
    assert!(
        !fixture_sweep::any_alive(&recorded),
        "fixture processes outlived the failed activation: {recorded:?}",
    );
    assert_served("test-db");
    assert_success(container("test-db", &["down", "--json"]));
    assert!(table().routes.is_empty());
    cleanup.checkouts.clear();
    stop_private_gateway(
        &mut gateway_cleanup,
        &effects,
        &foreign_ca,
        &gateway,
        "sibling environments",
    );
    assert!(fs::read(&effects.log).unwrap_or_default().is_empty());
}

fn listener_manifest(checkout: &Path, name: &str, bind: SocketAddr, fails: bool) -> String {
    let readiness_override = if fails {
        "FIXTURE_NEVER_READY = \"1\"
"
    } else {
        ""
    };
    format!(
        r#"
[[containers.hybrid.host_processes]]
name = "{name}"
run = "exec \"$FIXTURE_BINARY\" --ignored --exact managed_listener_fixture_child --nocapture"
restart = "never"
[containers.hybrid.host_processes.env]
FIXTURE_BINARY = {}
FIXTURE_BODY = "hybrid-listener"
FIXTURE_READINESS_DELAY_MS = "0"
{readiness_override}FIXTURE_PREVIOUS_PORT_FILE = {}
FIXTURE_RESTART_FILE = {}
FIXTURE_PAUSED_FILE = {}
FIXTURE_CONTINUE_FILE = {}
FIXTURE_READINESS_REFUSED_FILE = {}
[containers.hybrid.host_processes.listener]
bind = "{bind}"
[containers.hybrid.host_processes.listener.readiness]
path = "/health"
status = 200
timeout_secs = 20
[containers.hybrid.host_processes.listener.route]
domain = "{name}.hybrid.test"
tls = true
"#,
        toml_quote(
            &std::env::current_exe()
                .expect("test binary")
                .display()
                .to_string()
        ),
        toml_quote(
            &checkout
                .join(format!("{name}-previous-port"))
                .display()
                .to_string()
        ),
        toml_quote(
            &checkout
                .join(format!("{name}-restart"))
                .display()
                .to_string()
        ),
        toml_quote(
            &checkout
                .join(format!("{name}-paused"))
                .display()
                .to_string()
        ),
        toml_quote(
            &checkout
                .join(format!("{name}-continue"))
                .display()
                .to_string()
        ),
        toml_quote(
            &checkout
                .join(format!("{name}-readiness-refused"))
                .display()
                .to_string()
        ),
    )
}

fn seed_postgres(checkout: &Path, state: &Path, project: &str, port: u16) {
    let container = format!("{project}-postgres-1");
    fs::write(
        state.join(format!("ps-{project}.txt")),
        format!("{container}\tUp 1 minute\t127.0.0.1:{port}->5432/tcp\t{project}\t{}\tpostgres\tFalse\n", checkout.display()),
    ).expect("write fake Postgres row");
    let proof = serde_json::json!([{
        "Id": "a".repeat(64),
        "Name": format!("/{container}"),
        "State": {"Status": "running", "Running": true},
        "Config": {"Labels": {
            "com.docker.compose.project": project,
            "com.docker.compose.service": "postgres",
            "com.docker.compose.oneoff": "False",
            "com.effigy.checkout": checkout,
        }},
        "NetworkSettings": {"Ports": {"5432/tcp": [
            {"HostIp": "127.0.0.1", "HostPort": port.to_string()}
        ]}},
    }]);
    fs::write(
        state.join(format!("inspect-{container}.json")),
        proof.to_string(),
    )
    .expect("write fake Postgres ownership proof");
}

fn dns_answer(dns: SocketAddr, domain: &str) -> Ipv4Addr {
    let socket = UdpSocket::bind("127.0.0.1:0").expect("DNS probe socket");
    socket.connect(dns).expect("private DNS endpoint");
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    // One DNS A/IN question. The private gateway replies with one IPv4 RDATA.
    let mut query = vec![0, 42, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in domain.split('.') {
        query.push(label.len().try_into().unwrap());
        query.extend(label.as_bytes());
    }
    query.extend([0, 0, 1, 0, 1]);
    socket.send(&query).expect("send DNS question");
    let mut response = [0; 512];
    let count = socket
        .recv(&mut response)
        .expect("receive private DNS answer");
    assert!(count >= query.len() + 4, "short DNS response for {domain}");
    assert_eq!(response[..2], [0, 42], "DNS question ID for {domain}");
    assert_eq!(response[6..8], [0, 1], "one A answer for {domain}");
    Ipv4Addr::from(<[u8; 4]>::try_from(&response[count - 4..count]).unwrap())
}
