use std::fs;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use effigy_test_support::process::FixtureCommandExt;
use time::OffsetDateTime;

use super::*;

/// Switching between a checkout's container and hybrid environments is one
/// preflighted handover: the live environment comes down whole (containers,
/// listener routes, data kept) before the requested environment starts, in
/// both directions, with no refusal and no orphan routes. Covers both an
/// unscoped checkout (including a foreign route owner refusal) and a scoped
/// ephemeral clone whose first detached `up` is the listener environment (#196).
#[test]
fn container_hybrid_environment_switch_hands_the_whole_environment_over() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_switch_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let guest_adapter = write_switch_fake_guest(fixture.path());
    let local_host = seed_local_effigy_host(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);
    let routes_path = private_gateway.to_path_buf();

    let control = fixture.path().join("switch-control");
    fs::create_dir(&control).expect("listener control directory");
    let child_binary = std::env::current_exe().expect("integration test binary");
    let listener_env = format!(
        "FIXTURE_BINARY = {}\nFIXTURE_BODY = \"hybrid-body\"\nFIXTURE_READINESS_DELAY_MS = \"0\"\nFIXTURE_PREVIOUS_PORT_FILE = {}\nFIXTURE_RESTART_FILE = {}\nFIXTURE_PAUSED_FILE = {}\nFIXTURE_CONTINUE_FILE = {}\nFIXTURE_READINESS_REFUSED_FILE = {}\n",
        toml_quote(&child_binary.display().to_string()),
        toml_quote(&control.join("previous-port").display().to_string()),
        toml_quote(&control.join("restart").display().to_string()),
        toml_quote(&control.join("listener-paused").display().to_string()),
        toml_quote(&control.join("continue-exit").display().to_string()),
        toml_quote(&control.join("readiness-refused").display().to_string()),
    );

    let unscoped = fixture.path().join("checkout-unscoped");
    init_fixture_checkout(
        &unscoped,
        "stack",
        "Switch Fixture",
        "switch-fixture@example.invalid",
    );
    let unscoped = unscoped.canonicalize().expect("canonical switch checkout");
    let unscoped_manifest = format!(
        "[containers]\ndefault = \"stack\"\n\n\
[containers.stack]\ndriver = \"colima\"\nprofile = \"switch\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[containers.stack.services.app]\ncatalog = \"stack-app\"\n\n\
[containers.stack.dns]\nroutes = [{{ domain = \"switch.test\", port = 80, service = \"app\" }}]\n\n\
[containers.hybrid]\ndriver = \"colima\"\nprofile = \"switch\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[containers.hybrid.services.app]\ncatalog = \"hybrid-app\"\n\n\
[[containers.hybrid.host_processes]]\nname = \"app\"\nrun = \"exec \\\"$FIXTURE_BINARY\\\" --ignored --exact managed_listener_fixture_child --nocapture\"\nrestart = \"never\"\n\n\
[containers.hybrid.host_processes.env]\n{listener_env}\n\
[containers.hybrid.host_processes.listener]\nbind = \"127.0.0.1:0\"\n\n\
[containers.hybrid.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n\n\
[containers.hybrid.host_processes.listener.route]\ndomain = \"switch.test\"\n"
    );
    fs::write(unscoped.join("effigy.toml"), unscoped_manifest).expect("write switch manifest");
    for fragment in ["stack-app", "hybrid-app"] {
        effigy_test_support::catalog::write_catalog_service(
            &unscoped,
            fragment,
            "image: fixture\nports:\n  - \"48081:80\"\n",
        )
        .expect("fixture service");
    }

    let stack_project = effigy_containers::load_container_policy(&unscoped, Some("stack"))
        .expect("stack policy")
        .project_name;
    let hybrid_project = effigy_containers::load_container_policy(&unscoped, Some("hybrid"))
        .expect("hybrid policy")
        .project_name;
    let unscoped_token = effigy_core::worktree_scope::load_or_create(&unscoped)
        .expect("checkout scope")
        .map(|token| token.trim().to_owned());
    let unscoped_state = fixture.path().join("switch-docker-state-unscoped");
    fs::create_dir(&unscoped_state).expect("switch docker state directory");
    for project in [&stack_project, &hybrid_project] {
        let container = format!("{project}-app-1");
        fs::write(
            unscoped_state.join(format!("ps-{project}.txt")),
            format!(
                "{container}\tUp 1 minute\t127.0.0.1:48081->80/tcp\t{project}\t{}\tapp\tFalse\n",
                unscoped.display()
            ),
        )
        .expect("write ps row");
        let mut labels = serde_json::json!({
            "com.docker.compose.project": project,
            "com.docker.compose.service": "app",
            "com.docker.compose.oneoff": "False",
            "com.effigy.checkout": unscoped,
        });
        if let Some(token) = &unscoped_token {
            labels.as_object_mut().expect("labels object").insert(
                "com.effigy.scope".to_owned(),
                serde_json::Value::String(token.clone()),
            );
        }
        let proof = serde_json::json!([{
            "Id": "a".repeat(64),
            "Name": format!("/{container}"),
            "State": {"Status": "running", "Running": true},
            "Config": {"Labels": labels},
            "NetworkSettings": {"Ports": {
                "80/tcp": [{"HostIp": "127.0.0.1", "HostPort": "48081"}]
            }},
        }]);
        fs::write(
            unscoped_state.join(format!("inspect-{container}.json")),
            serde_json::to_vec(&proof).expect("proof json"),
        )
        .expect("write owned proof");
    }

    let bundle_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/effigy-manifest/tests/fixtures/workspace-app-bundle");
    copy_dir_all(&bundle_src, &fixture.path().join("bundles/workspace-app"));
    seed_bundle_pinned_sources(fixture.path());

    let scoped = fixture.path().join("checkout-scoped");
    init_fixture_checkout(
        &scoped,
        "stack",
        "Switch Fixture",
        "switch-fixture@example.invalid",
    );
    git(&scoped, &["config", "effigy.runtimeScope", "ephemeral"]);
    let scoped = scoped.canonicalize().expect("canonical scoped checkout");
    let scoped_manifest = format!(
        "[bundle]\nbase = {{ type = \"path\", dir = \"../bundles/workspace-app\" }}\nhost = \"switch.test\"\nproject_name = \"scoped-reference-dev\"\nworkspace_subdir = \"scoped-reference\"\ndatabases = [\"acme\"]\n\n\
[containers.stack.dns]\nroutes = [{{ domain = \"switch.test\", tls = true, port = 41003, service = \"workspace\" }}]\n\n\
[containers.hybrid]\nprimary_service = \"workspace\"\nstartup = \"detached\"\nworking_dir = \"/workspace-root/scoped-reference\"\n\n\
[containers.hybrid.services.workspace]\ncatalog = \"workspace-rust-bun\"\nworking_subdir = \"scoped-reference\"\nhost_ports = [\"41003:41003\"]\n\n\
[[containers.hybrid.host_processes]]\nname = \"app\"\nrun = \"exec \\\"$FIXTURE_BINARY\\\" --ignored --exact managed_listener_fixture_child --nocapture\"\nrestart = \"never\"\n\n\
[containers.hybrid.host_processes.env]\n{listener_env}\
[containers.hybrid.host_processes.listener]\nbind = \"127.0.0.1:0\"\n\n\
[containers.hybrid.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n\n\
[containers.hybrid.host_processes.listener.route]\ndomain = \"switch.test\"\n"
    );
    fs::write(scoped.join("effigy.toml"), scoped_manifest).expect("write scoped manifest");

    effigy_core::worktree_scope::prepare_checkout_token(&scoped).expect("fixture identity");
    let scoped_stack_policy =
        effigy_containers::load_container_policy(&scoped, Some("stack")).expect("stack policy");
    let scoped_hybrid_policy =
        effigy_containers::load_container_policy(&scoped, Some("hybrid")).expect("hybrid policy");
    let scoped_stack_project = scoped_stack_policy.project_name.clone();
    let scoped_hybrid_project = scoped_hybrid_policy.project_name.clone();
    let scoped_domain = scoped_stack_policy.dns_routes[0].domain.clone();
    let scoped_listener_domain = scoped_hybrid_policy
        .host_processes
        .iter()
        .find_map(|process| process.listener.as_ref())
        .expect("hybrid listener")
        .route_domain
        .clone();
    assert_eq!(
        scoped_domain, scoped_listener_domain,
        "both environments claim the same (scoped) domain"
    );
    let scoped_token = effigy_core::worktree_scope::load_or_create(&scoped)
        .expect("checkout scope")
        .expect("an ephemeral clone is runtime-scoped")
        .trim()
        .to_owned();
    let scoped_state = fixture.path().join("switch-docker-state-scoped");
    fs::create_dir(&scoped_state).expect("scoped docker state directory");
    seed_bundle_docker_state(
        &scoped_state,
        &scoped,
        &scoped_token,
        &scoped_stack_project,
        &scoped_hybrid_project,
    );

    let cleanup = ManagedContainerCleanup::new(
        vec![unscoped.clone(), scoped.clone()],
        home,
        private_gateway,
        &foreign_ca,
        &effects,
        docker_log.clone(),
    );

    let build_container =
        |checkout: &std::path::Path, state: &std::path::Path, use_local_host: bool, env: &str| {
            let mut command = if use_local_host {
                Command::new(&local_host.binary)
            } else {
                Command::new(EFFIGY)
            };
            command
                .env("FAKE_OWNED_STATE", state)
                .args(["container", env])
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
            if use_local_host {
                command
                    .env("FAKE_GUEST_ADAPTER", &guest_adapter)
                    .env("FAKE_GUEST_ROOT", fixture.path().join("guest"))
                    .env("FAKE_GUEST_BOOT_ID", "fake-handover-boot")
                    .env("FAKE_GUEST_CONTAINER_ID", "a".repeat(64))
                    .env_remove("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF")
                    .env("EFFIGY_WORKSPACE_EFFIGY_ARTIFACT_SOURCE", "local")
                    .env("EFFIGY_DEBUG_DETACHED_VERIFY", "1")
                    .env("EFFIGY_EXECUTABLE", &local_host.binary);
            }
            command
        };
    let switch_up =
        |checkout: &std::path::Path, state: &std::path::Path, use_local_host: bool, env: &str| {
            let output = build_container(checkout, state, use_local_host, env)
                .args(["up", "--detach"])
                .output_owned()
                .expect("run switch container up");
            assert!(
                output.status.success(),
                "`container {env} up --detach` refused: stdout={} stderr={}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
    let active =
        |state: &std::path::Path, project: &str| state.join(format!("active-{project}")).exists();
    let route_source = |domain: &str| {
        RouteTable::load(&routes_path)
            .expect("route table")
            .lookup(domain)
            .map(|route| route.source)
    };
    let route_owner_environment = |domain: &str| -> Option<String> {
        RouteTable::load(&routes_path)
            .expect("route table")
            .lookup(domain)
            .and_then(|route| route.managed_listener.clone())
            .map(|owner| owner.owner)
    };

    // Unscoped leg: stack -> hybrid -> stack, then foreign route owner refusal.
    let stack_up = switch_up(&unscoped, &unscoped_state, false, "stack");
    assert!(!stack_up.contains("[handover]"), "{stack_up}");
    assert!(active(&unscoped_state, &stack_project));
    assert_eq!(route_source("switch.test"), Some(RouteSource::Container));

    let hybrid_up = switch_up(&unscoped, &unscoped_state, false, "hybrid");
    assert_eq!(hybrid_up.matches("[handover]").count(), 1, "{hybrid_up}");
    assert!(
        hybrid_up.contains("stopping environment `stack`"),
        "{hybrid_up}"
    );
    assert!(!active(&unscoped_state, &stack_project));
    assert!(active(&unscoped_state, &hybrid_project));
    assert_eq!(route_source("switch.test"), Some(RouteSource::Task));
    let owner = route_owner_environment("switch.test").expect("managed listener owner");
    assert_eq!(owner.split('|').nth(1), Some("hybrid"), "{owner}");
    assert!(owner.ends_with("|app"), "{owner}");

    let back = switch_up(&unscoped, &unscoped_state, false, "stack");
    assert_eq!(back.matches("[handover]").count(), 1, "{back}");
    assert!(back.contains("stopping environment `hybrid`"), "{back}");
    assert!(!active(&unscoped_state, &hybrid_project));
    assert!(active(&unscoped_state, &stack_project));
    assert_eq!(route_source("switch.test"), Some(RouteSource::Container));

    let foreign = fixture.path().join("foreign-checkout");
    fs::create_dir_all(&foreign).expect("foreign checkout dir");
    let manifest = fs::read_to_string(unscoped.join("effigy.toml")).unwrap();
    fs::write(
        unscoped.join("effigy.toml"),
        manifest.replace("switch.test", "foreign-switch.test"),
    )
    .unwrap();
    let foreign_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("foreign listener");
    let foreign_target = foreign_listener.local_addr().unwrap().to_string();
    edit_live_fixture_routes(&routes_path, |routes| {
        routes.upsert(Route {
            domain: "foreign-switch.test".to_owned(),
            target: Some(foreign_target.clone()),
            dns_ip: None,
            tcp_port: None,
            tcp_target: None,
            tls: false,
            project: foreign.display().to_string(),
            source: RouteSource::Container,
            managed_listener: None,
            registered: OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap(),
        })
    });
    let refused = build_container(&unscoped, &unscoped_state, false, "hybrid")
        .args(["up", "--detach"])
        .output_owned()
        .expect("run refused hybrid up");
    assert!(
        !refused.status.success(),
        "a foreign route owner must refuse"
    );
    let rendered = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(rendered.contains("switch.test"), "{rendered}");
    assert!(active(&unscoped_state, &stack_project));
    assert!(!active(&unscoped_state, &hybrid_project));
    drop(foreign_listener);
    for env in ["stack", "hybrid"] {
        let _ = build_container(&unscoped, &unscoped_state, false, env)
            .args(["down", "--json"])
            .output_owned();
    }

    // Scoped ephemeral clone leg (#196): first detached up is hybrid, then
    // hybrid -> stack -> hybrid round trip.
    let scoped_hybrid = switch_up(&scoped, &scoped_state, true, "hybrid");
    assert!(!scoped_hybrid.contains("[handover]"), "{scoped_hybrid}");
    assert!(active(&scoped_state, &scoped_hybrid_project));
    assert_eq!(
        route_source(&scoped_listener_domain),
        Some(RouteSource::Task)
    );
    assert_eq!(
        route_owner_environment(&scoped_listener_domain)
            .as_deref()
            .and_then(|owner| owner.split('|').nth(1)),
        Some("hybrid"),
    );

    let scoped_stack = switch_up(&scoped, &scoped_state, true, "stack");
    assert_eq!(
        scoped_stack.matches("[handover]").count(),
        1,
        "{scoped_stack}"
    );
    assert!(
        scoped_stack.contains("stopping environment `hybrid`"),
        "{scoped_stack}"
    );
    assert!(!active(&scoped_state, &scoped_hybrid_project));
    assert!(active(&scoped_state, &scoped_stack_project));
    assert_eq!(route_source(&scoped_domain), Some(RouteSource::Container));

    let scoped_back = switch_up(&scoped, &scoped_state, true, "hybrid");
    assert_eq!(
        scoped_back.matches("[handover]").count(),
        1,
        "{scoped_back}"
    );
    assert!(
        scoped_back.contains("stopping environment `stack`"),
        "{scoped_back}"
    );
    assert!(!active(&scoped_state, &scoped_stack_project));
    assert!(active(&scoped_state, &scoped_hybrid_project));
    assert_eq!(
        route_source(&scoped_listener_domain),
        Some(RouteSource::Task)
    );

    let log = fs::read_to_string(&docker_log).expect("docker fixture log");
    assert!(
        !log.contains(" down -v") && !log.contains("down --volumes"),
        "the handover never removes volumes: {log}"
    );
    for project in [&stack_project, &hybrid_project] {
        assert!(
            log.contains(&format!("-p {project}"))
                || log.contains(&format!("--project-name {project}")),
            "project {project} was torn down in its own project: {log}"
        );
    }
    for env in ["stack", "hybrid"] {
        let _ = build_container(&scoped, &scoped_state, true, env)
            .args(["down", "--json"])
            .output_owned();
    }
}

/// The headless managed `dev:container` lifecycle — the path Acowtancy's
/// adoption proof (#625) drove — must publish its environment's routes in a
/// scoped `data_from` clone and hand the environment over to a following
/// hybrid `up` (#195). While the lifecycle runs, the managed shell and exec
/// readiness probes resolve the same container policy once per second, so the
/// test also hammers policy resolution concurrently: a truncating rewrite of
/// the admitted runtime Compose inputs tore them under that race and the
/// strict publication verify refused (#197). Deterministic bounded policy
/// loads stand in for the probes; the teardown keeps volumes.
#[test]
fn container_headless_managed_lifecycle_publishes_routes_in_scoped_data_from_clone() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_switch_fake_docker(&docker_dir.join("docker"));

    // A short private HOME: the run's control socket path must fit the
    // platform's Unix socket limit.
    let short_home =
        effigy_test_support::Fixture::short_home("e235g.").expect("short private home");
    let home = short_home.path().to_path_buf();
    let guest_adapter = write_switch_fake_guest(fixture.path());
    let local_host = seed_local_effigy_host(fixture.path());
    // Managed process commands run through `sh -lc`, whose login profile
    // reorders PATH behind the developer's real docker; the fixture home's
    // profile pins the sentinel docker first for every spawned shell.
    fs::write(
        home.join(".profile"),
        format!("PATH='{}':$PATH\nexport PATH\n", docker_dir.display()),
    )
    .expect("write fixture login profile");
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);
    let routes_path = private_gateway.to_path_buf();

    let bundle_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/effigy-manifest/tests/fixtures/workspace-app-bundle");
    copy_dir_all(&bundle_src, &fixture.path().join("bundles/workspace-app"));
    // The bundle declares pinned sibling sources. Seed their working copies,
    // as a consumer of that bundle has them, so this private fixture never
    // needs the network or credentials to reach them.
    seed_bundle_pinned_sources(fixture.path());

    let checkout = fixture.path().join("checkout");
    init_fixture_checkout(
        &checkout,
        "stack",
        "Managed Clone Fixture",
        "managed-clone-fixture@example.invalid",
    );
    git(&checkout, &["config", "effigy.runtimeScope", "ephemeral"]);
    let checkout = checkout.canonicalize().expect("canonical managed clone");

    let manifest = "\
[bundle]\nbase = { type = \"path\", dir = \"../bundles/workspace-app\" }\nhost = \"managed.test\"\nproject_name = \"managed-clone-dev\"\nworkspace_subdir = \"managed-reference\"\ndatabases = [\"acme\"]\n\n\
[containers.hybrid]\ndata_from = \"stack\"\nprimary_service = \"workspace\"\nstartup = \"detached\"\nworking_dir = \"/workspace-root/managed-reference\"\n\n\
[containers.hybrid.services.workspace]\ncatalog = \"workspace-rust-bun\"\nworking_subdir = \"managed-reference\"\nhost_ports = [\"41003:41003\"]\n\n\
[containers.hybrid.dns]\nroutes = [{ domain = \"managed.test\", tls = true, port = 41003, service = \"workspace\" }]\n\n\
[tasks.\"dev:container\"]\nmode = \"tui\"\ncontainer_lifecycle = true\ngateway = true\nhealth_wait = false\nconcurrent = [\n  { role = \"shell\", service = \"workspace\", start = 2 },\n  { role = \"lifecycle\", start = 1 },\n]\n";
    fs::write(checkout.join("effigy.toml"), manifest).expect("write managed clone manifest");

    effigy_core::worktree_scope::prepare_checkout_token(&checkout).expect("fixture identity");
    let stack_policy =
        effigy_containers::load_container_policy(&checkout, Some("stack")).expect("stack policy");
    let hybrid_policy = effigy_containers::load_container_policy(&checkout, Some("hybrid"))
        .expect("hybrid policy with data_from");
    assert_eq!(
        hybrid_policy.data_from.as_deref(),
        Some("stack"),
        "the fixture is a data_from pair"
    );
    let stack_project = stack_policy.project_name.clone();
    let hybrid_project = hybrid_policy.project_name.clone();
    let managed_domain = stack_policy.dns_routes[0].domain.clone();
    let scope_token = effigy_core::worktree_scope::load_or_create(&checkout)
        .expect("checkout scope")
        .expect("an ephemeral clone is runtime-scoped");
    let scope_token = scope_token.trim().to_owned();
    let state = fixture.path().join("managed-docker-state");
    fs::create_dir(&state).expect("managed docker state directory");
    seed_bundle_docker_state(
        &state,
        &checkout,
        &scope_token,
        &stack_project,
        &hybrid_project,
    );

    let cleanup = ManagedContainerCleanup::new(
        vec![checkout.clone()],
        home,
        private_gateway,
        &foreign_ca,
        &effects,
        docker_log.clone(),
    );

    // Deterministic DNS rendering across the test process and the CLI
    // children: an empty COLIMA_HOME makes every policy resolution use the
    // fallback resolver list, so the admitted DNS override never depends on
    // the developer's Colima configuration.
    let colima_home = fixture.path().join("empty-colima-home");
    fs::create_dir(&colima_home).expect("empty colima home");
    let containers_home = cleanup.home.join(".effigy");
    let _env = env_test_support::EnvGuard::set_many(&[
        ("COLIMA_HOME", Some(colima_home.as_os_str())),
        (
            "EFFIGY_TEST_CONTAINERS_HOME",
            Some(containers_home.as_os_str()),
        ),
        ("HOME", Some(cleanup.home.as_os_str())),
    ]);

    let managed_env = |command: &mut Command| {
        command
            .env("FAKE_OWNED_STATE", &state)
            .env("FAKE_GUEST_ADAPTER", &guest_adapter)
            .env("FAKE_GUEST_ROOT", fixture.path().join("guest"))
            .env("FAKE_GUEST_BOOT_ID", "fake-handover-boot")
            .env("FAKE_GUEST_CONTAINER_ID", "a".repeat(64))
            .env_remove("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF")
            .env("EFFIGY_WORKSPACE_EFFIGY_ARTIFACT_SOURCE", "local")
            .current_dir(&checkout)
            .env("HOME", &cleanup.home)
            .env("EFFIGY_TEST_CONTAINERS_HOME", cleanup.home.join(".effigy"))
            .env("PATH", &cleanup.effects_path)
            .env("COLIMA_HOME", &colima_home)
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
            .env("FAKE_DOCKER_LOG", &cleanup.docker_log)
            // The managed run's process and lifecycle children re-exec through
            // this variable, and an outer `effigy test` sets it to the QA binary.
            .env("EFFIGY_EXECUTABLE", &local_host.binary);
    };

    // The managed shell/exec readiness probes resolve the container policy
    // once per second while the lifecycle admits and publishes; this loop
    // exercises the same rewrite path at a much higher rate.
    let hammer_stop = Arc::new(AtomicBool::new(false));
    let hammer_handle = {
        let stop = hammer_stop.clone();
        let hammer_checkout = checkout.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if effigy_containers::load_container_policy(&hammer_checkout, Some("stack"))
                    .is_err()
                {
                    break;
                }
            }
        })
    };

    let managed_out = fs::File::create(fixture.path().join("managed-supervisor.out"))
        .expect("managed supervisor output file");
    let managed_err = managed_out
        .try_clone()
        .expect("clone managed supervisor output file");
    // The run's own build at the checkout-shaped private host, whose local
    // guest artifact and producer receipts this lifecycle acquires.
    let mut managed = Command::new(&local_host.binary);
    managed.args(["dev:container", "--headless"]);
    managed_env(&mut managed);
    managed.env("EFFIGY_DEBUG_ADMISSION_REFUSAL", "1");
    managed
        .stdin(Stdio::null())
        .stdout(managed_out)
        .stderr(managed_err);
    let mut managed_guard = ManagedSupervisor(
        managed
            .spawn_owned()
            .expect("spawn headless managed dev:container supervisor"),
    );
    let managed = &mut managed_guard.0;

    let supervisor_output =
        || fs::read_to_string(fixture.path().join("managed-supervisor.out")).unwrap_or_default();
    // Environment publication alone precedes guest preparation. Wait for
    // the owning managed run to finish startup before attempting takeover.
    let managed_status = || {
        let mut status = Command::new(EFFIGY);
        status.args(["dev:container", "status", "--json"]);
        managed_env(&mut status);
        let output = status.output_owned().expect("managed status");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
            .unwrap_or_default()
    };
    let lifecycle_log = || {
        let mut logs = Command::new(EFFIGY);
        logs.args(["dev:container", "logs", "lifecycle"]);
        managed_env(&mut logs);
        logs.output_owned()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default()
    };
    let route_count = || {
        RouteTable::load(&routes_path)
            .map(|table| table.routes.len())
            .unwrap_or(0)
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    let published = loop {
        if managed
            .try_wait()
            .expect("poll managed supervisor")
            .is_some()
        {
            let _ = managed.wait();
            panic!(
                "the managed supervisor exited before becoming active: lifecycle_log={} supervisor_output={}",
                lifecycle_log(),
                supervisor_output()
            );
        }
        let status = managed_status();
        if status["state"] == "running"
            && status["run"]["phase"] == "active"
            && status["environment"]["state"] == "up"
            && route_count() > 0
        {
            break route_count();
        }
        assert!(
            Instant::now() < deadline,
            "the managed owner did not become active in time: status={status} routes={} lifecycle_log={} supervisor_output={}",
            route_count(),
            lifecycle_log(),
            supervisor_output()
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert!(
        published >= 6,
        "the stack's declared routes are published: {published}"
    );
    // The seeded private artifact is admitted as it is: no producer build ran
    // in any checkout, and no host effect was touched on the way to active.
    let managed_trace = format!("{}{}", supervisor_output(), lifecycle_log());
    assert!(
        !managed_trace.contains("building linux effigy artifact"),
        "the managed run rebuilt the artifact instead of admitting the private host's: {managed_trace}"
    );
    assert_eq!(
        fs::read(&local_host.artifact).expect("private guest artifact"),
        LOCAL_GUEST_BYTES,
        "the private guest artifact is the one published"
    );
    assert!(
        !effects.log.exists() || fs::read(&effects.log).expect("effect log").is_empty(),
        "the managed run touched a host effect: {}",
        fs::read_to_string(&effects.log).unwrap_or_default()
    );
    assert!(
        state.join(format!("active-{stack_project}")).exists(),
        "the managed lifecycle's stack containers are live"
    );
    let stack_route = RouteTable::load(&routes_path)
        .expect("route table")
        .lookup(&managed_domain)
        .cloned()
        .expect("the managed domain is published");
    assert_eq!(
        stack_route.source,
        RouteSource::Container,
        "the container environment itself holds the domain"
    );

    // A following hybrid `up` takes over per #195 while the supervisor is
    // still running, under the same concurrent policy-resolution load.
    assert!(
        managed
            .try_wait()
            .expect("poll active managed owner")
            .is_none(),
        "the managed owner exited before takeover: {}",
        supervisor_output()
    );
    let mut takeover = Command::new(EFFIGY);
    takeover.args(["container", "hybrid", "up", "--detach"]);
    managed_env(&mut takeover);
    let takeover = takeover.output_owned().expect("run hybrid takeover");
    let takeover_text = format!(
        "{}{}",
        String::from_utf8_lossy(&takeover.stdout),
        String::from_utf8_lossy(&takeover.stderr)
    );
    assert!(
        takeover.status.success(),
        "the hybrid takeover refused under concurrent policy load: {takeover_text}; supervisor_output={}",
        supervisor_output()
    );
    assert!(
        takeover_text.contains("stopping environment `stack`"),
        "the takeover hands the whole stack environment over: {takeover_text}; supervisor_output={}",
        supervisor_output()
    );
    assert!(
        !state.join(format!("active-{stack_project}")).exists(),
        "the handed-over stack containers are stopped"
    );
    assert!(
        state.join(format!("active-{hybrid_project}")).exists(),
        "the hybrid environment is live"
    );
    let hybrid_route = RouteTable::load(&routes_path)
        .expect("route table")
        .lookup(&managed_domain)
        .cloned()
        .expect("the domain stays published under hybrid");
    assert_eq!(hybrid_route.source, RouteSource::Container);

    hammer_stop.store(true, Ordering::Relaxed);
    hammer_handle.join().expect("hammer joins");

    let mut stop = Command::new(EFFIGY);
    stop.args(["dev:container", "stop"]);
    managed_env(&mut stop);
    let _ = stop.output_owned();

    let log = fs::read_to_string(&docker_log).expect("docker fixture log");
    assert!(
        !log.contains(" down -v") && !log.contains("down --volumes"),
        "the handover never removes volumes: {log}"
    );

    // Leave the checkout stopped: idempotent downs stop any live environment.
    for env in ["stack", "hybrid"] {
        let mut down = Command::new(EFFIGY);
        down.args(["container", env, "down", "--json"]);
        managed_env(&mut down);
        let _ = down.output_owned();
    }
}
