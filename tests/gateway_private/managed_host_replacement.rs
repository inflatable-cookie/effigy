use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use time::OffsetDateTime;

use super::*;

#[test]
fn managed_host_dependent_replacement_preserves_routes_and_scope_teardown() {
    // Text failures retain the original error, which detached JSON deliberately
    // reduces to structural state; each front proves its committed claim once.
    managed_host_dependent_replacement_proof(ManagedHostDependentProof::Replacement);
}

#[test]
fn managed_host_startup_failures_and_recovery_settle() {
    managed_host_dependent_replacement_proof(ManagedHostDependentProof::StartupFailures);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManagedHostDependentProof {
    Replacement,
    StartupFailures,
}

fn managed_host_dependent_replacement_proof(proof: ManagedHostDependentProof) {
    let mut phase_started = Instant::now();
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

    let primary = fixture.path().join("primary");
    init_fixture_checkout(
        &primary,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Listener Fixture",
        "listener-fixture@example.invalid",
    );

    let child_binary = std::env::current_exe().expect("integration test binary");
    let mut checkouts = vec![(
        primary.clone(),
        "host-listener-main",
        "main.host.test",
        "primary-body",
    )];
    if proof == ManagedHostDependentProof::Replacement {
        let first_worktree = fixture.path().join("worktree-one");
        git(
            &primary,
            &[
                "worktree",
                "add",
                "-b",
                "listener-fixture-one",
                first_worktree.to_str().unwrap(),
                "HEAD",
            ],
        );
        checkouts.push((
            first_worktree,
            "host-listener-one",
            "one.host.test",
            "worktree-one-body",
        ));
    }
    for (index, (checkout, profile, domain, body)) in checkouts.iter().enumerate() {
        let state_dir = fixture.path().join(format!("listener-control-{index}"));
        fs::create_dir(&state_dir).expect("listener control directory");
        write_listener_fixture_manifest(ListenerFixtureManifest {
            checkout,
            profile,
            domain,
            body,
            child_binary: &child_binary,
            control_dir: &state_dir,
            bind: "127.0.0.1:0",
            readiness_timeout_secs: 20,
            never_ready: false,
            readiness_delay_ms: None,
        });
    }

    // The replacement proof needs one dependent and one independent sibling;
    // startup-failure cases use only the app listener they exercise.
    let dependent_count = usize::from(proof == ManagedHostDependentProof::Replacement);
    for (index, (checkout, _, domain, _)) in checkouts.iter().take(dependent_count).enumerate() {
        let controls = fixture.path().join(format!("dependent-control-{index}"));
        fs::create_dir(&controls).unwrap();
        let path = checkout.join("effigy.toml");
        let mut manifest: toml::Value =
            toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let consumer = &mut manifest["containers"]["web"]["host_processes"][0];
        consumer["run"] = toml::Value::String(
            "printf 'internal=%s public=%s generation=%s\\n' \"$EFFIGY_MANAGED_HOST_APP_INTERNAL_URL\" \"$EFFIGY_MANAGED_HOST_APP_PUBLIC_URL\" \"$EFFIGY_MANAGED_HOST_APP_GENERATION\"; exec \"$FIXTURE_BINARY\" --ignored --exact managed_listener_fixture_child --nocapture".into());
        let mut env = toml::map::Map::new();
        env.insert(
            "FIXTURE_BINARY".into(),
            toml::Value::String(child_binary.display().to_string()),
        );
        env.insert(
            "FIXTURE_BODY".into(),
            toml::Value::String("dependent".into()),
        );
        env.insert(
            "FIXTURE_READINESS_DELAY_MS".into(),
            toml::Value::String("0".into()),
        );
        for (key, file) in [
            ("FIXTURE_PREVIOUS_PORT_FILE", "previous-port"),
            ("FIXTURE_RESTART_FILE", "restart"),
            ("FIXTURE_PAUSED_FILE", "paused"),
            ("FIXTURE_CONTINUE_FILE", "continue"),
            ("FIXTURE_READINESS_REFUSED_FILE", "readiness-refused"),
        ] {
            env.insert(
                key.into(),
                toml::Value::String(controls.join(file).display().to_string()),
            );
        }
        consumer
            .as_table_mut()
            .unwrap()
            .insert("env".into(), toml::Value::Table(env));
        // The dependent exercises replacement/teardown, not dynamic port
        // selection. Keep it outside client ephemeral ports so readiness
        // traffic cannot take its address before its child starts. The app
        // above still proves :0 allocation in every scope and both CLI fronts.
        let bind =
            fixture_listener_address(&format!("dependent:{index}:{}", fixture.path().display()));
        let listener: toml::Value = toml::from_str(&format!(
            "bind = {}\n[readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n[route]\ndomain = {}\ntls = true\n", toml_quote(&bind), toml_quote(&format!("dependent.{domain}")))).unwrap();
        consumer
            .as_table_mut()
            .unwrap()
            .insert("listener".into(), listener);
        fs::write(path, toml::to_string(&manifest).unwrap()).unwrap();
    }

    let mut container_cleanup = ManagedContainerCleanup::new(
        checkouts
            .iter()
            .map(|(checkout, ..)| checkout.clone())
            .collect(),
        home.clone(),
        private_gateway.clone(),
        &foreign_ca,
        &effects,
        docker_log.clone(),
    );
    if proof == ManagedHostDependentProof::StartupFailures {
        managed_host_startup_failure_proof(ManagedHostStartupFailureProof {
            fixture_path: fixture.path(),
            private_gateway: &private_gateway,
            https_address,
            ca_path: &ca_path,
            primary_checkout: &primary,
            primary_profile: "host-listener-main",
            primary_body: "primary-body",
            child_binary: &child_binary,
            container_cleanup: &container_cleanup,
        });
        assert!(
            !effects.log.exists() || fs::read(&effects.log).unwrap_or_default().is_empty(),
            "managed listener proof invoked a host-global effect"
        );
        return;
    }
    // Phase durations are diagnostics for the slow-timeout bound, not product
    // performance claims. Keep each lifecycle proof independently bounded.
    println!("dependent replacement: cold managed listener startups");
    let mut children = checkouts
        .iter()
        .enumerate()
        .map(|(index, (checkout, ..))| {
            // Keep one text-front witness in the same fixture as the complete
            // JSON replacement proof, avoiding a second cold gateway setup.
            let args: &[&str] = if index == 0 {
                &["up", "--detach"]
            } else {
                &["up", "--detach", "--json"]
            };
            spawn_container_cli(checkout, &container_cleanup, args)
        })
        .collect::<Vec<_>>();
    let startup_results = children
        .drain(..)
        .map(|child| child.wait_with_output().expect("wait for container up"))
        .collect::<Vec<_>>();
    for (index, result) in startup_results.iter().enumerate() {
        if !result.status.success() {
            print_listener_owners();
            println!("private activation diagnostic: {result:?}");
            let (checkout, profile, ..) = &checkouts[index];
            let runtime = checkout
                .join(".effigy/runtime/host-processes/web")
                .join(profile);
            for name in [
                "app.log",
                "app.listener.json",
                "consumer.log",
                "consumer.listener.json",
            ] {
                println!(
                    "managed listener startup diagnostic for {profile}/{name}: {}",
                    fs::read_to_string(runtime.join(name))
                        .unwrap_or_else(|error| format!("unavailable: {error}"))
                );
            }
        }
    }
    let mut reports = Vec::with_capacity(2);
    for (index, result) in startup_results.into_iter().enumerate() {
        if index == 0 {
            assert!(
                result.status.success(),
                "cold text startup failed: {result:?}"
            );
        } else {
            reports.push(parse_json_success(result));
        }
    }
    assert_eq!(reports.len(), checkouts.len() - 1);
    println!(
        "dependent replacement phase: cold JSON starts {:?}",
        phase_started.elapsed()
    );
    phase_started = Instant::now();
    println!("dependent replacement: cold scopes published");
    let table =
        RouteTable::load(&private_gateway.to_path_buf()).expect("committed endpoint routes");
    let mut effective_domains = Vec::with_capacity(checkouts.len());
    for (index, (checkout, profile, declared_domain, _)) in checkouts.iter().enumerate() {
        assert!(
            fixture
                .path()
                .join(format!("listener-control-{index}/readiness-refused"))
                .is_file(),
            "fixture listener should not answer readiness until it is ready"
        );
        let state = read_json_file(&host_lifecycle::path(checkout, "web", profile, "app"));
        assert_eq!(state["status"], "ready");
        let route = table
            .routes
            .values()
            .find(|route| {
                route.project == checkout.display().to_string()
                    && route
                        .managed_listener
                        .as_ref()
                        .is_some_and(|owner| owner.owner.ends_with("|app"))
            })
            .expect("each cold scope committed its app endpoint");
        let domain = route.domain.clone();
        if index == 0 {
            assert_eq!(domain, *declared_domain);
        } else {
            // A linked worktree publishes its checkout-scoped name instead.
            assert_ne!(domain, *declared_domain);
            assert!(domain.ends_with(".test"));
            let listener = &reports[index - 1]["managed_host_listeners"][0];
            assert_eq!(listener["status"], "ready");
            assert_eq!(listener["declared_route_domain"], *declared_domain);
            assert_eq!(listener["route_domain"], domain);
            assert_eq!(listener["address"], state["address"]);
            assert_eq!(listener["internal_url"], state["internal_url"]);
            assert_eq!(listener["public_url"], format!("https://{domain}"));
            assert_eq!(listener["route_tls"], true);
        }
        effective_domains.push(domain);
    }
    // The rest of the proof uses each checkout's effective name, so routes,
    // Host headers and dependent URLs are checked against what was published.
    let checkouts = checkouts
        .iter()
        .zip(effective_domains)
        .map(|((checkout, profile, _declared, body), effective)| {
            (checkout.clone(), *profile, effective, *body)
        })
        .collect::<Vec<_>>();

    let listener_state_path = |checkout: &Path, profile: &str, process: &str| {
        host_lifecycle::path(checkout, "web", profile, process)
    };
    let app_states = checkouts
        .iter()
        .map(|(checkout, profile, ..)| {
            read_json_file(&listener_state_path(checkout, profile, "app"))
        })
        .collect::<Vec<_>>();
    let addresses = app_states
        .iter()
        .map(|state| {
            state["address"]
                .as_str()
                .unwrap()
                .parse::<SocketAddr>()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert!(addresses.iter().all(|address| address.ip().is_loopback()));
    assert_eq!(
        addresses
            .iter()
            .map(|address| address.port())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        checkouts.len()
    );

    let mut prior_consumer_logs = Vec::new();
    for (index, ((checkout, profile, domain, body), state)) in
        checkouts.iter().zip(app_states.iter()).enumerate()
    {
        let socket_probe = TcpStream::connect_timeout(&addresses[index], Duration::from_secs(2));
        assert!(
            socket_probe.is_ok(),
            "reported listener {} stopped accepting connections; state={}, log={}",
            addresses[index],
            state,
            fs::read_to_string(
                checkout
                    .join(".effigy/runtime/host-processes/web")
                    .join(profile)
                    .join("app.log")
            )
            .unwrap_or_default()
        );
        let mut socket_probe = socket_probe.expect("asserted managed listener connection");
        let route = RouteTable::load(&private_gateway.to_path_buf())
            .unwrap()
            .lookup(domain)
            .cloned()
            .expect("published managed listener route");
        assert_eq!(
            route.target.as_deref(),
            Some(state["address"].as_str().unwrap())
        );
        write!(
            socket_probe,
            "GET / HTTP/1.1\r\nHost: {domain}\r\nConnection: close\r\n\r\n"
        )
        .expect("write direct managed listener request");
        let mut direct_response = String::new();
        socket_probe
            .read_to_string(&mut direct_response)
            .expect("read direct managed listener response");
        assert!(
            direct_response.contains(&format!("{body}@{}", state["process"]["identity"]["pid"])),
            "the reserved listener returned an unexpected response: {direct_response}"
        );
        let gateway_response = wait_for_listener_https(
            https_address,
            &ca_path,
            domain,
            state,
            body,
            Instant::now() + Duration::from_secs(5),
        );
        let expected_body = format!("{body}@{}", state["process"]["identity"]["pid"]);
        assert!(
            gateway_response.contains("200 OK") && gateway_response.contains(&expected_body),
            "gateway request for {domain} did not reach its owned listener: response={gateway_response}; state={state}; route={route:?}; app_log={}; requests={}; gateway_stderr={}",
            fs::read_to_string(checkout.join(".effigy/runtime/host-processes/web").join(profile).join("app.log"))
                .unwrap_or_default(),
            fs::read_to_string(fixture.path().join(format!("listener-control-{index}/readiness-refused.requests.log")))
                .unwrap_or_default(),
            fs::read_to_string(private_gateway.join("gateway.stderr.log")).unwrap_or_default()
        );
        let consumer_log = checkout
            .join(".effigy/runtime/host-processes/web")
            .join(profile)
            .join("consumer.log");
        wait_for_file_contains(
            &consumer_log,
            &format!(
                "internal={} public=https://{} generation={}",
                state["internal_url"].as_str().unwrap(),
                domain,
                state["generation"].as_str().unwrap()
            ),
            Duration::from_secs(10),
        );
        prior_consumer_logs.push((consumer_log, state.clone()));
    }

    let old_dependent = read_json_file(&listener_state_path(
        &primary,
        "host-listener-main",
        "consumer",
    ));
    assert_eq!(old_dependent["status"], "ready");
    let (primary_checkout, primary_profile, primary_domain, primary_body) = &checkouts[0];
    let old_state = &app_states[0];
    let old_address = addresses[0];
    let state_dir = fixture.path().join("listener-control-0");
    fs::write(state_dir.join("restart"), "restart\n").expect("request real child restart");
    wait_for_path_exists(
        &state_dir.join("listener-paused"),
        Duration::from_secs(10),
        "listener release before foreign reuse",
    );
    // The withdrawn generation no longer serves; its successor binds the same
    // reserved port again.
    fs::write(state_dir.join("continue-exit"), "continue\n").expect("allow old generation to exit");
    let deadline = Instant::now() + Duration::from_secs(20);
    let new_state = wait_for_listener_generation(
        &listener_state_path(primary_checkout, primary_profile, "app"),
        &private_gateway.to_path_buf(),
        primary_domain,
        old_state["generation"].as_str().unwrap(),
        deadline.saturating_duration_since(Instant::now()),
    );
    let new_address = new_state["address"]
        .as_str()
        .unwrap()
        .parse::<SocketAddr>()
        .unwrap();
    assert_eq!(
        new_address, old_address,
        "a restart keeps the port the endpoint store reserved for this listener"
    );
    assert_ne!(new_state["generation"], old_state["generation"]);
    // The superseded generation is settled before the successor is accepted:
    // no published route still names its generation or endpoint, while the
    // successor keeps the same scoped domain (a841af96/b1bf877f).
    assert_generation_withdrawn(
        &private_gateway.to_path_buf(),
        primary_domain,
        old_state,
        &new_state,
        "app restart",
    );
    assert_ne!(
        new_state["process"]["identity"]["pid"],
        old_state["process"]["identity"]["pid"]
    );
    wait_for_listener_https(
        https_address,
        &ca_path,
        primary_domain,
        &new_state,
        primary_body,
        deadline,
    );
    let consumer_log = &prior_consumer_logs[0].0;
    wait_for_file_contains(
        consumer_log,
        &format!(
            "internal={} public=https://{} generation={}",
            new_state["internal_url"].as_str().unwrap(),
            primary_domain,
            new_state["generation"].as_str().unwrap()
        ),
        Duration::from_secs(15),
    );
    // This dependent witness establishes publication and ownership only;
    // the app's actual HTTPS serving witness is checked above.
    let dependent_successor = wait_for_listener_generation(
        &listener_state_path(primary_checkout, primary_profile, "consumer"),
        &private_gateway.to_path_buf(),
        &format!("dependent.{primary_domain}"),
        old_dependent["generation"].as_str().unwrap(),
        Duration::from_secs(20),
    );
    assert_ne!(
        dependent_successor["process"]["identity"]["pid"],
        old_dependent["process"]["identity"]["pid"]
    );
    assert_eq!(dependent_successor["status"], "ready");
    // Handover success is only observed here once the losing dependent scope is
    // settled: the published table no longer names its generation or endpoint,
    // and the successor owns the dependent domain.
    assert_generation_withdrawn(
        &private_gateway.to_path_buf(),
        &format!("dependent.{primary_domain}"),
        &old_dependent,
        &dependent_successor,
        "dependent replacement",
    );
    println!("published dependent replacement: predecessor={} old_child={} successor={} new_child={} dependency_generation={} selected_phase=published native_exit_and_group_settlement=true",
        old_dependent["generation"], old_dependent["process"]["identity"]["pid"], dependent_successor["generation"], dependent_successor["process"]["identity"]["pid"], new_state["generation"]);
    println!(
        "dependent replacement phase: app and dependent replacement {:?}",
        phase_started.elapsed()
    );
    phase_started = Instant::now();
    let websocket = curl_websocket_for_hostname(https_address, &ca_path, primary_domain);
    assert!(
        websocket.contains("101 Switching Protocols"),
        "managed listener WebSocket upgrade did not pass through verified private HTTPS: {websocket}; gateway={}",
        fs::read_to_string(private_gateway.join("gateway.stderr.log")).unwrap_or_default()
    );

    // The sibling worktree's published route keeps serving: replacement in one
    // scope never touches another scope's listener.
    println!("dependent replacement: replacement published and serving");
    let sibling_domain = checkouts[1].2.as_str();
    let sibling_state = &app_states[1];
    let route_path = private_gateway.to_path_buf();
    wait_for_listener_https(
        https_address,
        &ca_path,
        sibling_domain,
        sibling_state,
        checkouts[1].3,
        Instant::now() + Duration::from_secs(5),
    );

    let down = run_container_cli(primary_checkout, &container_cleanup, &["down", "--json"]);
    assert_success(down);
    container_cleanup
        .checkouts
        .retain(|checkout| checkout != primary_checkout);
    assert!(
        RouteTable::load(&private_gateway.to_path_buf())
            .unwrap()
            .lookup(primary_domain)
            .is_none(),
        "scoped stop must remove its exact listener route"
    );
    let primary_stopped_state = read_json_file(&listener_state_path(
        primary_checkout,
        primary_profile,
        "app",
    ));
    assert_eq!(primary_stopped_state["status"], "stopped");
    assert!(
        primary_stopped_state["route_owner"].is_null()
            && primary_stopped_state["process"]["identity"]["pid"].is_null(),
        "scoped stop retained a managed listener generation: {primary_stopped_state}"
    );
    let stopped_dependent = read_json_file(&listener_state_path(
        primary_checkout,
        primary_profile,
        "consumer",
    ));
    assert_eq!(stopped_dependent["status"], "stopped");
    assert!(
        stopped_dependent["process"]["identity"]["pid"].is_null()
            && stopped_dependent["route_owner"].is_null()
    );
    for (checkout, profile, domain, body) in checkouts.iter().skip(1) {
        let state = read_json_file(&listener_state_path(checkout, profile, "app"));
        wait_for_listener_https(
            https_address,
            &ca_path,
            domain,
            &state,
            body,
            Instant::now() + Duration::from_secs(5),
        );
    }
    println!("dependent replacement: scoped stop settled, siblings serving");

    for (checkout, profile, domain, _) in checkouts.iter().skip(1) {
        let down = run_container_cli(checkout, &container_cleanup, &["down", "--json"]);
        assert_success(down);
        container_cleanup
            .checkouts
            .retain(|active| active != checkout);
        let state = read_json_file(&listener_state_path(checkout, profile, "app"));
        assert_eq!(state["status"], "stopped");
        assert!(
            state["route_owner"].is_null() && state["process"]["identity"]["pid"].is_null(),
            "sibling scope teardown retained a listener generation: {state}"
        );
        assert!(
            RouteTable::load(&route_path)
                .unwrap()
                .lookup(domain)
                .is_none(),
            "sibling teardown must remove only its listener route"
        );
    }
    println!(
        "dependent replacement phase: sibling preservation and scope teardown {:?}",
        phase_started.elapsed()
    );

    let generation_receipts = checkouts
        .iter()
        .enumerate()
        .map(|(index, (_, profile, ..))| {
            let state = if index == 0 {
                &new_state
            } else {
                &app_states[index]
            };
            serde_json::json!({
                "profile": profile,
                "runtime_generation": state["runtime_generation"],
                "generation": state["generation"],
                "address": state["address"],
                "supervisor_pid": state["supervisor_pid"],
                "child_pid": state["process"]["identity"]["pid"],
            })
        })
        .collect::<Vec<_>>();

    assert!(
        !effects.log.exists() || fs::read(&effects.log).unwrap_or_default().is_empty(),
        "managed listener proof invoked a host-global effect"
    );
    println!(
        "managed listener proof: profiles={:?}, addresses={addresses:?}, restarted={} -> {new_address}, private_https={}, sibling_routes_preserved=true",
        checkouts.iter().map(|(_, profile, ..)| profile).collect::<Vec<_>>(),
        old_address,
        https_address
    );
    println!(
        "managed listener generation and cleanup receipts: generations={}, primary_route_removed=true, worktree_routes_removed=true, private_host_effects=none",
        serde_json::Value::Array(generation_receipts)
    );
}

struct ManagedHostStartupFailureProof<'a> {
    fixture_path: &'a Path,
    private_gateway: &'a Path,
    https_address: SocketAddr,
    ca_path: &'a Path,
    primary_checkout: &'a Path,
    primary_profile: &'a str,
    primary_body: &'a str,
    child_binary: &'a Path,
    container_cleanup: &'a ManagedContainerCleanup,
}

fn managed_host_startup_failure_proof(proof: ManagedHostStartupFailureProof<'_>) {
    let ManagedHostStartupFailureProof {
        fixture_path,
        private_gateway,
        https_address,
        ca_path,
        primary_checkout,
        primary_profile,
        primary_body,
        child_binary,
        container_cleanup,
    } = proof;
    let mut phase_started = Instant::now();
    let route_path = private_gateway.to_path_buf();
    let listener_state_path = |checkout: &Path, profile: &str, process: &str| {
        host_lifecycle::path(checkout, "web", profile, process)
    };
    let control_dir = fixture_path.join("listener-control-0");
    let fixed_collision = TcpListener::bind("127.0.0.1:0").expect("foreign fixed-port listener");
    let fixed_address = fixed_collision.local_addr().unwrap();
    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: primary_checkout,
        profile: primary_profile,
        domain: "collision.host.test",
        body: primary_body,
        child_binary,
        control_dir: &control_dir,
        bind: &fixed_address.to_string(),
        readiness_timeout_secs: 5,
        never_ready: false,
        readiness_delay_ms: Some(0),
    });
    let collision = run_container_cli(
        primary_checkout,
        container_cleanup,
        &["up", "--detach", "--json"],
    );
    assert!(
        !collision.status.success(),
        "strict fixed-port collision must fail"
    );
    assert_eq!(fixed_collision.local_addr().unwrap(), fixed_address);
    assert!(RouteTable::load(private_gateway)
        .unwrap()
        .lookup("collision.host.test")
        .is_none());
    drop(fixed_collision);
    let collision_down =
        run_container_cli(primary_checkout, container_cleanup, &["down", "--json"]);
    assert_success(collision_down);
    println!("managed host startup failure: fixed-port collision refused");
    let collision_stopped = read_json_file(&listener_state_path(
        primary_checkout,
        primary_profile,
        "app",
    ));
    assert!(
        matches!(
            collision_stopped["status"].as_str(),
            Some("failed" | "stopped")
        ),
        "collision cleanup did not reach a terminal state: {collision_stopped}; supervisor_log={}",
        fs::read_to_string(
            listener_state_path(primary_checkout, primary_profile, "app").with_file_name("app.log")
        )
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("[effigy host-process]"))
        .rev()
        .take(16)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
    );
    assert!(
        collision_stopped["process"]["identity"]["pid"].is_null(),
        "collision cleanup retained its child: {collision_stopped}"
    );
    let collision_generation = collision_stopped["generation"].clone();

    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: primary_checkout,
        profile: primary_profile,
        domain: "delayed.host.test",
        body: primary_body,
        child_binary,
        control_dir: &control_dir,
        bind: "127.0.0.1:0",
        readiness_timeout_secs: 1,
        never_ready: true,
        readiness_delay_ms: None,
    });
    let delayed = run_container_cli_with_env(
        primary_checkout,
        container_cleanup,
        &["up", "--detach", "--json"],
        &[(
            "EFFIGY_TEST_HOST_PROCESS_START_PUBLICATION_DELAY_MS",
            "7000",
        )],
    );
    assert!(
        !delayed.status.success(),
        "a listener that never becomes ready must fail startup"
    );
    // A slow activation publication is supervision admission, not readiness.
    // The partial-exposure failure must carry the supervisor's observed HTTP
    // refusal, rather than substituting the caller's publication deadline.
    let delayed_stdout = String::from_utf8_lossy(&delayed.stdout);
    let delayed_stderr = String::from_utf8_lossy(&delayed.stderr);
    let delayed_report = format!("{delayed_stdout}{delayed_stderr}");
    assert!(
        delayed_report.contains("partial") && delayed_report.contains("status_mismatch"),
        "the caller must report the supervisor's own terminal readiness failure: {delayed_report}"
    );
    assert!(
        !delayed_report.contains("waiting for managed host listener"),
        "the caller substituted its own readiness deadline for the supervisor's terminal record: {delayed_report}"
    );
    assert!(
        delayed_report.contains("503") && delayed_report.contains("/health"),
        "the failure names the observed status and readiness path: {delayed_report}"
    );
    let delayed_state_path = listener_state_path(primary_checkout, primary_profile, "app");
    // The detached `up` returns only after the losing scope is settled, so the
    // terminal publication is read as a settled record, not polled against a
    // fixture clock.
    let delayed_state = read_json_file(&delayed_state_path);
    assert_eq!(
        delayed_state["status"], "failed",
        "the failing startup must settle as a published failure: {delayed_state}; output={delayed_report}"
    );
    assert_ne!(delayed_state["generation"], collision_generation);
    assert!(
        delayed_state["generation"]
            .as_str()
            .is_some_and(|generation| !generation.is_empty()),
        "failed startup dropped its generation provenance: {delayed_state}"
    );
    assert_eq!(delayed_state["route_domain"], "delayed.host.test");
    assert_eq!(
        delayed_state["observed_status"], 503,
        "failed startup dropped the observed refusal status: {delayed_state}"
    );
    assert!(
        delayed_state["diagnostic"]
            .as_str()
            .is_some_and(|diagnostic| diagnostic.contains("status_mismatch")),
        "failed startup dropped its refusal diagnostic: {delayed_state}"
    );
    assert!(
        delayed_state["route_owner"].is_null(),
        "failed startup retained an endpoint owner: {delayed_state}; stderr={}",
        String::from_utf8_lossy(&delayed.stderr)
    );
    assert!(delayed_state["process"]["identity"]["pid"].is_null());
    println!("managed host startup failure: delayed publication settled");
    println!(
        "managed host startup failure phase: collision and delayed publication {:?}",
        phase_started.elapsed()
    );
    phase_started = Instant::now();

    // Another checkout that is still there and still answers owns the domain:
    // its checkout path exists and its target accepts connections, so it is not
    // a dead claim this checkout may reclaim.
    let foreign_checkout = fixture_path.join("foreign-route-owner");
    fs::create_dir_all(&foreign_checkout).expect("foreign checkout fixture");
    let foreign_listener = TcpListener::bind("127.0.0.1:0").expect("foreign live listener");
    let foreign_address = foreign_listener
        .local_addr()
        .expect("foreign live listener address");
    let foreign_claim = Route {
        domain: "claimed.host.test".to_owned(),
        target: Some(foreign_address.to_string()),
        dns_ip: None,
        tcp_port: None,
        tcp_target: None,
        source: RouteSource::Manual,
        project: foreign_checkout.display().to_string(),
        managed_listener: None,
        tls: true,
        registered: OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap(),
    };
    edit_live_fixture_routes(&route_path, |routes| routes.upsert(foreign_claim.clone()));
    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: primary_checkout,
        profile: primary_profile,
        domain: "claimed.host.test",
        body: primary_body,
        child_binary,
        control_dir: &control_dir,
        bind: "127.0.0.1:0",
        readiness_timeout_secs: 10,
        never_ready: false,
        readiness_delay_ms: Some(0),
    });
    let claimed = run_container_cli(
        primary_checkout,
        container_cleanup,
        &["up", "--detach", "--json"],
    );
    assert!(
        !claimed.status.success(),
        "a foreign hostname claim must refuse startup: stdout={} stderr={}",
        String::from_utf8_lossy(&claimed.stdout),
        String::from_utf8_lossy(&claimed.stderr)
    );
    let routes = RouteTable::load(&route_path).unwrap();
    assert_eq!(routes.lookup("claimed.host.test"), Some(&foreign_claim));
    println!("managed host startup failure: foreign route owner kept");
    edit_live_fixture_routes(&route_path, |routes| {
        assert!(routes.routes.remove("claimed.host.test").is_some());
    });
    drop(foreign_listener);

    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: primary_checkout,
        profile: primary_profile,
        domain: "unknown.host.test",
        body: primary_body,
        child_binary,
        control_dir: &control_dir,
        bind: "127.0.0.1:0",
        readiness_timeout_secs: 10,
        never_ready: false,
        readiness_delay_ms: Some(0),
    });
    let unknown_record = primary_checkout
        .join(".effigy/runtime/host-processes/web")
        .join(primary_profile)
        .join("app.pid");
    fs::create_dir_all(unknown_record.parent().unwrap()).unwrap();
    fs::write(&unknown_record, b"leftover v0.14.1 supervisor record\n").unwrap();
    // E1 (#341): the v0.14.1 PID-file supervisors are gone, so a leftover
    // record is not an owner. Nothing reads, deletes or signals it (Q-011), and
    // `up` starts the listener instead of refusing the environment.
    let recovered = run_container_cli(
        primary_checkout,
        container_cleanup,
        &["up", "--detach", "--json"],
    );
    let recovered_report = format!(
        "{}{}",
        String::from_utf8_lossy(&recovered.stdout),
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_success(recovered);
    assert!(
        unknown_record.exists(),
        "a leftover v0.14.1 host-process record is never read or changed: {recovered_report}"
    );
    let recovered_state = read_json_file(&listener_state_path(
        primary_checkout,
        primary_profile,
        "app",
    ));
    assert_eq!(recovered_state["route_domain"], "unknown.host.test");
    assert_eq!(
        curl_https(https_address, ca_path, "unknown.host.test", "/"),
        format!(
            "{primary_body}@{}",
            recovered_state["process"]["identity"]["pid"]
        ),
        "the checkout that replaced its leftover record serves its listener"
    );
    // Leave this checkout as the rest of the proof expects it: stopped, with
    // no published route of its own.
    let recovered_down =
        run_container_cli(primary_checkout, container_cleanup, &["down", "--json"]);
    assert_success(recovered_down);
    assert!(
        RouteTable::load(&route_path)
            .unwrap()
            .lookup("unknown.host.test")
            .is_none(),
        "down withdraws the recovered listener route"
    );

    println!("managed host startup failure and stale-record recovery settled");
    println!(
        "managed host startup failure phase: recovery and route teardown {:?}",
        phase_started.elapsed()
    );
}

/// Terminal readiness failures through the public container CLI. A listener
/// that never answers its readiness request fails startup, and the failure
/// names the reserved address, the path and the status it was asked for.
#[test]
fn managed_host_readiness_terminal_failure_names_the_reserved_port() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let private_gateway = private_root(fixture.path(), "ready-gw");
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let tls = run_gateway(
        &private_gateway,
        "setup-tls",
        &effects,
        Some(&foreign_ca),
        &[],
    );
    assert_eq!(parse_json_success(tls)["private"], true);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    gateway_cleanup.track(&private_gateway);
    let gateway = run_gateway(
        &private_gateway,
        "up",
        &effects,
        Some(&foreign_ca),
        &[
            "--dns-addr",
            "127.0.0.1:0",
            "--proxy-addr",
            "127.0.0.1:0",
            "--https-addr",
            "127.0.0.1:0",
        ],
    );
    parse_json_success(gateway);
    let child_binary = std::env::current_exe().expect("integration test binary");
    let checkout = fixture.path().join("never-ready");
    init_fixture_checkout(
        &checkout,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Listener Fixture",
        "listener-fixture@example.invalid",
    );

    let control_dir = fixture.path().join("never-ready-control");
    fs::create_dir(&control_dir).expect("listener control directory");
    let profile = "host-listener-failure";
    let domain = "never-ready.readiness.host.test";
    let bind = fixture_listener_address(&format!("never-ready:{}", fixture.path().display()));
    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: &checkout,
        profile,
        domain,
        body: "failure-body",
        child_binary: &child_binary,
        control_dir: &control_dir,
        bind: &bind,
        readiness_timeout_secs: 1,
        never_ready: true,
        readiness_delay_ms: None,
    });
    // This proof observes one terminal generation, without a restart racing teardown.
    let manifest = checkout.join("effigy.toml");
    let body = fs::read_to_string(&manifest).expect("listener manifest");
    fs::write(
        &manifest,
        body.replace("restart = \"on-failure\"", "restart = \"never\""),
    )
    .expect("terminal listener policy");
    let cleanup = ManagedContainerCleanup::new(
        vec![checkout.clone()],
        home,
        private_gateway,
        &foreign_ca,
        &effects,
        docker_log,
    );

    let failed = run_container_cli(&checkout, &cleanup, &["up", "--detach", "--json"]);
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(
        !failed.status.success(),
        "a listener that never answers must fail startup: {message}"
    );
    assert!(
        message.contains(&bind),
        "the failure names the reserved address: {message}"
    );
    assert!(
        message.contains("/health") && message.contains("status_mismatch"),
        "the failure names the readiness request and what it answered: {message}"
    );
    let state_path = host_lifecycle::path(&checkout, "web", profile, "app");
    let state = read_json_file(&state_path);
    assert_eq!(state["status"], "failed", "{state}");
    assert!(
        state["custody_nonce"].is_string(),
        "a spawned generation retains its custody reference after failure: {state}"
    );
    assert!(
        state["address"].is_null()
            && state["route_owner"].is_null()
            && state["process"]["identity"]["pid"].is_null(),
        "a terminal failure retains no endpoint or child claim: {state}"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert!(down.status.success(), "explicit teardown failed");
    let after_down = read_json_file(&state_path);
    assert_eq!(after_down["status"], "failed", "{after_down}");
    assert_eq!(after_down["custody_nonce"], state["custody_nonce"]);
    assert_eq!(
        after_down["diagnostic"], state["diagnostic"],
        "teardown preserves the failure that explains the generation"
    );
    assert!(
        after_down["diagnostic"]
            .as_str()
            .is_some_and(|diagnostic| diagnostic.contains(&bind)),
        "the retained failure names the reserved address: {after_down}"
    );
}

/// A leader that exits is replaced per its declared policy: an `on-failure`
/// listener comes back on its reserved port with its route republished, while a
/// `never` listener settles closed and withdraws its route. The exited leader is
/// never counted as a surviving member of its own group (effigy#336).
#[test]
fn managed_host_listener_leader_exit_restarts_by_policy() {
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
    let route_table = private_gateway.to_path_buf();

    let checkout = fixture.path().join("leader-exit");
    init_fixture_checkout(
        &checkout,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Listener Fixture",
        "listener-fixture@example.invalid",
    );

    let profile = "host-listener-leader-exit";
    let child_binary = std::env::current_exe().expect("integration test binary");
    let replaced_control = fixture.path().join("replaced-control");
    let settled_control = fixture.path().join("settled-control");
    for control in [&replaced_control, &settled_control] {
        fs::create_dir(control).expect("listener control directory");
    }
    let replaced_bind = fixture_listener_address(&format!(
        "leader-exit-replaced:{}",
        fixture.path().display()
    ));
    let settled_bind =
        fixture_listener_address(&format!("leader-exit-settled:{}", fixture.path().display()));
    let replaced_domain = "restart.leader-exit.host.test";
    let settled_domain = "settled.leader-exit.host.test";
    write_leader_exit_manifest(
        &checkout,
        profile,
        &child_binary,
        &[
            LeaderExitListener {
                name: "replaced",
                restart: "on-failure",
                bind: &replaced_bind,
                domain: replaced_domain,
                body: "restart-body",
                control_dir: &replaced_control,
            },
            LeaderExitListener {
                name: "settled",
                restart: "never",
                bind: &settled_bind,
                domain: settled_domain,
                body: "settled-body",
                control_dir: &settled_control,
            },
        ],
    );

    let cleanup = ManagedContainerCleanup::new(
        vec![checkout.clone()],
        home,
        private_gateway,
        &foreign_ca,
        &effects,
        docker_log,
    );

    let started = run_container_cli(&checkout, &cleanup, &["up", "--detach", "--json"]);
    if !started.status.success() {
        print_listener_owners();
        for name in ["replaced", "settled"] {
            for suffix in ["listener.json", "log"] {
                let path = checkout
                    .join(".effigy/runtime/host-processes/web")
                    .join(profile)
                    .join(format!("{name}.{suffix}"));
                println!(
                    "leader-exit startup diagnostic for {name}.{suffix}: {:?}",
                    fs::read_to_string(path)
                );
            }
        }
    }
    assert!(
        started.status.success(),
        "leader-exit startup failed: stdout={} stderr={}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );

    let state_path = |name: &str| host_lifecycle::path(&checkout, "web", profile, name);
    let replaced = wait_for_listener_generation(
        &state_path("replaced"),
        &route_table,
        replaced_domain,
        "",
        Duration::from_secs(30),
    );
    let settled = wait_for_listener_generation(
        &state_path("settled"),
        &route_table,
        settled_domain,
        "",
        Duration::from_secs(30),
    );
    let replaced_pid = u32::try_from(
        replaced["process"]["identity"]["pid"]
            .as_u64()
            .expect("recorded leader pid"),
    )
    .expect("leader pid fits a process id");
    let settled_pid = u32::try_from(
        settled["process"]["identity"]["pid"]
            .as_u64()
            .expect("recorded leader pid"),
    )
    .expect("leader pid fits a process id");

    // The lifecycle snapshot and route are published before the initial
    // readiness observation can be consumed by the HTTPS proxy. Confirm both
    // listeners actually serve before the test starts terminating leaders.
    let initial_deadline = Instant::now() + Duration::from_secs(30);
    wait_for_listener_https(
        https_address,
        &ca_path,
        replaced_domain,
        &replaced,
        "restart-body",
        initial_deadline,
    );
    wait_for_listener_https(
        https_address,
        &ca_path,
        settled_domain,
        &settled,
        "settled-body",
        initial_deadline,
    );

    // The operator's own signal ends the child leader: its group is that leader,
    // so the supervisor must apply the policy instead of reporting a group that
    // still contains the exited leader.
    // SAFETY: this test signals only the exact child leader Effigy recorded.
    let sent = unsafe { nix::libc::kill(replaced_pid as i32, nix::libc::SIGTERM) };
    assert_eq!(sent, 0, "terminate the owned listener leader");
    let deadline = Instant::now() + Duration::from_secs(30);
    let successor = wait_for_listener_generation(
        &state_path("replaced"),
        &route_table,
        replaced_domain,
        replaced["generation"]
            .as_str()
            .expect("recorded generation"),
        deadline.saturating_duration_since(Instant::now()),
    );
    assert_eq!(
        successor["address"], replaced["address"],
        "an `on-failure` restart keeps the port the endpoint store reserved"
    );
    assert_ne!(
        successor["process"]["identity"]["pid"], replaced["process"]["identity"]["pid"],
        "the successor generation is a new child generation"
    );
    assert_generation_withdrawn(
        &route_table,
        replaced_domain,
        &replaced,
        &successor,
        "leader exit restart",
    );
    let response = wait_for_listener_https(
        https_address,
        &ca_path,
        replaced_domain,
        &successor,
        "restart-body",
        deadline,
    );
    assert!(
        response.contains("200 OK")
            && response.contains(&format!(
                "restart-body@{}",
                successor["process"]["identity"]["pid"]
            )),
        "the republished route must reach the restarted listener: {response}"
    );

    // SAFETY: this test signals only the exact child leader Effigy recorded.
    let sent = unsafe { nix::libc::kill(settled_pid as i32, nix::libc::SIGTERM) };
    assert_eq!(sent, 0, "terminate the never-policy listener leader");
    let deadline = Instant::now() + Duration::from_secs(20);
    let settled_state = loop {
        let state = read_json_file(&state_path("settled"));
        if state["status"] == "stopped" {
            break state;
        }
        assert!(
            Instant::now() < deadline,
            "a `never` listener settles closed after its leader exits: {state}"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    assert!(
        settled_state["address"].is_null() && settled_state["route_owner"].is_null(),
        "a settled generation retains no endpoint or route claim: {settled_state}"
    );
    let table = RouteTable::load(&route_table).expect("load published route table");
    assert!(
        table.lookup(settled_domain).is_none(),
        "a `never` generation withdraws its route instead of restarting"
    );
    assert!(
        !effigy_process::process_is_running(settled_pid),
        "`never` starts no successor generation: {settled_state}"
    );
    assert_eq!(
        read_json_file(&state_path("replaced"))["status"],
        "ready",
        "the restarted listener keeps serving while the other settles"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert!(
        down.status.success(),
        "explicit teardown failed: stdout={} stderr={}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    let successor_pid = u32::try_from(
        successor["process"]["identity"]["pid"]
            .as_u64()
            .expect("successor pid"),
    )
    .expect("successor pid fits a process id");
    for pid in [successor_pid, settled_pid] {
        wait_for_process_exit(
            pid,
            Duration::from_secs(20),
            &format!("teardown must stop the recorded child generation {pid}"),
        );
    }
}
