use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use effigy_test_support::process::FixtureCommandExt;

use super::*;

/// One primary checkout and linked worktrees, all committed from one base.
/// Each caller writes its own uncommitted listener manifest.
fn create_listener_worktree_fixture(
    root: &Path,
    worktree_names: &[&str],
) -> (PathBuf, Vec<PathBuf>) {
    let primary = root.join("primary");
    init_fixture_checkout(
        &primary,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Listener Fixture",
        "listener-fixture@example.invalid",
    );
    let worktrees = worktree_names
        .iter()
        .map(|name| {
            let path = root.join(name);
            let branch = format!("listener-{name}");
            git(
                &primary,
                &[
                    "worktree",
                    "add",
                    "-b",
                    branch.as_str(),
                    path.to_str().expect("fixture path is UTF-8"),
                    "HEAD",
                ],
            );
            path
        })
        .collect();
    (primary, worktrees)
}

#[test]
fn linked_base_domain_alias_with_dns_route() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path).next().unwrap();
    let docker_log = fixture.path().join("docker.log");
    let docker = docker_dir.join("docker");
    fs::copy("tests/fixtures/gateway-scope-docker.py", &docker).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let home = fixture.path().join("home");
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&home).unwrap();
    fs::create_dir(&foreign_ca).unwrap();
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (gateway, _) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);
    let (primary, linked) = create_listener_worktree_fixture(fixture.path(), &["linked"]);
    let linked = &linked[0];
    for checkout in [&primary, linked] {
        let catalog = checkout.join("infra/dev/catalog/z374-client");
        fs::create_dir_all(&catalog).unwrap();
        fs::write(catalog.join("service.toml"), "[service]\nname = \"z374-client\"\ndescription = \"Consumer-shapes proof client: a small build image and a shared-service client.\"\n\n[params.working_dir]\ntype = \"string\"\ndefault = \"/workspace\"\ndescription = \"Directory the checkout is mounted at\"\n\n[capabilities]\nexec_target = true\nshell = \"/bin/sh\"\n").unwrap();
        fs::write(catalog.join("compose.fragment.yml"), "services:\n  {{ service_name }}:\n    build:\n      context: {{ repo_root }}\n      dockerfile: {{ catalog_path }}/Dockerfile\n      args:\n        MARKER: \"z374-build\"\n        SUFFIX: \"{{ project_name }}\"\n    working_dir: {{ working_dir }}\n    volumes:\n      - {{ repo_root }}:{{ working_dir }}\n").unwrap();
        fs::write(catalog.join("Dockerfile"), "FROM busybox:latest\nARG MARKER=unset\nARG SUFFIX=none\nRUN printf '%s/%s/%s' \"$MARKER\" \"${SUFFIX}\" \"$PWD\" > /z374-build-proof\nCMD [\"sh\", \"-c\", \"sleep infinity\"]\n").unwrap();
        let manifest = r#"[containers]
default = "z374proof"
[containers.z374proof]
primary_service = "client"
working_dir = "/workspace"
profile = "scope-fixture"
[containers.z374proof.services.client]
catalog = "z374-client"
[containers.z374proof.services.db]
catalog = "mariadb"
[containers.z374proof.services.backing]
catalog = "mariadb"
shared = true
[containers.z374proof.services.backing.params]
database = "z374proof"
[containers.z374proof.dns]
base_domain = "z374-consumer-shapes.test"
routes = [{ domain = "app.z374-consumer-shapes.test", service = "client", port = 3306 }]
[[containers.z374proof.host_processes]]
name = "listener"
run = 'exec python3 -m http.server "$PORT" --bind "$HOST"'
[containers.z374proof.host_processes.listener]
bind = "127.0.0.1:0"
[containers.z374proof.host_processes.listener.readiness]
path = "/"
status = 200
timeout_secs = 120
[containers.z374proof.host_processes.listener.route]
domain = "z374-consumer-shapes.test"
tls = false
"#
        .to_owned();
        fs::write(checkout.join("effigy.toml"), manifest).unwrap();
        crate::compose_migration::migrate_declared(checkout);
    }
    let mut cleanup = ManagedContainerCleanup::new(
        vec![primary.clone(), linked.clone()],
        home,
        gateway.clone(),
        &foreign_ca,
        &effects,
        docker_log,
    );
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    fs::write(
        cleanup.home.join("fake-db-port"),
        target.local_addr().unwrap().port().to_string(),
    )
    .unwrap();
    let primary_up = fixture_environment_command(&primary, &cleanup)
        .env("FAKE_CHECKOUT", fs::canonicalize(&primary).unwrap())
        .args(["container", "z374proof", "up", "--detach", "--json"])
        .output_owned()
        .unwrap();
    assert!(
        primary_up.status.success(),
        "primary stdout={} stderr={}",
        String::from_utf8_lossy(&primary_up.stdout),
        String::from_utf8_lossy(&primary_up.stderr)
    );
    let before = read_json_file(&cleanup.home.join("fake-runtime.json"));
    let shared_before = before
        .as_object()
        .unwrap()
        .values()
        .filter(|r| r["project"].as_str().unwrap().starts_with("effigy-shared-"))
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(shared_before.len(), 1, "{before}");
    assert!(effigy_core::worktree_scope::load_scoped(linked)
        .unwrap()
        .is_none());
    for action in ["hosts", "render", "status"] {
        let result = fixture_environment_command(linked, &cleanup)
            .args(["container", "z374proof", action, "--json"])
            .output_owned()
            .unwrap();
        assert!(result.status.success(), "{action}: {result:?}");
        assert!(effigy_core::worktree_scope::load_scoped(linked)
            .unwrap()
            .is_none());
    }
    let output = fresh_container_command(linked, &cleanup)
        .args(["container", "z374proof", "up", "--detach", "--json"])
        .output_owned()
        .unwrap();
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let listener_pids = [&primary, linked]
        .iter()
        .map(|checkout| {
            read_json_file(&host_lifecycle::path(
                checkout,
                "z374proof",
                "scope-fixture",
                "listener",
            ))["process"]["identity"]["pid"]
                .as_u64()
                .unwrap() as u32
        })
        .collect::<Vec<_>>();
    let gateway_pid: u32 = private_gateway_daemon_pid(&gateway);
    let token = effigy_core::worktree_scope::load_scoped(linked)
        .unwrap()
        .unwrap()
        .1;
    let apex = format!("z374-consumer-shapes-w{}.test", &token[..8]);
    let alias = format!("mysql.{apex}");
    let routes_path = gateway.to_path_buf();
    let routes = RouteTable::load(&routes_path).unwrap();
    let primary_alias = routes.lookup("mysql.z374-consumer-shapes.test").unwrap();
    assert_eq!(primary_alias.project, primary.display().to_string());
    assert_eq!(
        primary_alias.tcp_target.as_deref(),
        Some(target.local_addr().unwrap().to_string().as_str())
    );
    let linked_alias = routes.lookup(&alias).unwrap();
    assert_eq!(linked_alias.project, linked.display().to_string());
    let status = private_gateway_status(&gateway).expect("live private gateway");
    let live = gateway_live_routes(status.endpoints.http).expect("live Barge routes");
    let tcp_endpoint = |domain| {
        live.iter()
            .find(|entry| entry.route.name == domain)
            .and_then(|entry| entry.tcp_addr)
            .expect("checkout's live TCP alias")
    };
    let primary_endpoint = tcp_endpoint("mysql.z374-consumer-shapes.test");
    let linked_endpoint = tcp_endpoint(&alias);
    assert!(primary_endpoint.ip().is_loopback() && linked_endpoint.ip().is_loopback());
    assert_ne!(primary_endpoint, linked_endpoint);
    let after = read_json_file(&cleanup.home.join("fake-runtime.json"));
    let local_projects = after
        .as_object()
        .unwrap()
        .values()
        .filter(|r| r["service"] == "db")
        .map(|r| r["project"].as_str().unwrap())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(local_projects.len(), 2, "{after}");
    let shared_after = after
        .as_object()
        .unwrap()
        .values()
        .filter(|r| r["project"].as_str().unwrap().starts_with("effigy-shared-"))
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(shared_before, shared_after, "{after}");
    let hosts = parse_json_success(
        fixture_environment_command(linked, &cleanup)
            .args(["container", "z374proof", "hosts", "--json"])
            .output_owned()
            .unwrap(),
    );
    assert!(
        hosts["routes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|route| route["effective"] == alias && route["service"] == "db"),
        "{hosts}"
    );
    let render = parse_json_success(
        fixture_environment_command(linked, &cleanup)
            .args(["container", "z374proof", "render", "--json"])
            .output_owned()
            .unwrap(),
    );
    let content = render["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["content"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        content.contains(&alias),
        "compose missing {alias}: {content}"
    );
    let again = fresh_container_command(linked, &cleanup)
        .args(["container", "z374proof", "up", "--detach", "--json"])
        .output_owned()
        .unwrap();
    assert!(
        again.status.success(),
        "{} {}",
        String::from_utf8_lossy(&again.stdout),
        String::from_utf8_lossy(&again.stderr)
    );
    assert_eq!(
        after,
        read_json_file(&cleanup.home.join("fake-runtime.json"))
    );
    let down = fixture_environment_command(linked, &cleanup)
        .args(["container", "z374proof", "down", "--json"])
        .output_owned()
        .unwrap();
    assert!(
        down.status.success(),
        "{}",
        String::from_utf8_lossy(&down.stdout)
    );
    let routes = RouteTable::load(&routes_path).unwrap();
    assert!(routes.lookup(&alias).is_none());
    assert!(routes.lookup("mysql.z374-consumer-shapes.test").is_some());
    let down = fixture_environment_command(&primary, &cleanup)
        .args(["container", "z374proof", "down", "--json"])
        .output_owned()
        .unwrap();
    assert!(
        down.status.success(),
        "{}",
        String::from_utf8_lossy(&down.stdout)
    );
    assert!(RouteTable::load(&routes_path).unwrap().routes.is_empty());
    for pid in &listener_pids {
        wait_for_process_exit(
            *pid,
            Duration::from_secs(20),
            &format!("listener {pid} survived down"),
        );
    }
    cleanup.checkouts.clear();
    assert_success(run_gateway(
        &gateway,
        "down",
        &effects,
        Some(&foreign_ca),
        &[],
    ));
    gateway_cleanup.untrack(&gateway);
    assert!(
        !gateway.join("control.sock").exists(),
        "gateway {gateway_pid} survived down"
    );
    assert!(!effects.log.exists() || fs::read(&effects.log).unwrap_or_default().is_empty());
    println!("fixture cleanup: listener pids={listener_pids:?}; gateway pid={gateway_pid}");
}

/// Identical declared listener hosts in the primary checkout and two linked
/// worktrees must each publish their checkout's scoped name. A shared-identity
/// sibling keeps the declared name and is refused before any child starts.
#[test]
fn managed_host_listeners_scoped_host_routes_follow_checkout_identity() {
    const DECLARED_HOST: &str = "api.acme.test";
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
    let gateway_pid: u32 = private_gateway_daemon_pid(&private_gateway);
    let ca_path = private_gateway.join("ca/rootCA.pem");
    let routes_path = private_gateway.to_path_buf();

    let (primary, worktrees) = create_listener_worktree_fixture(
        fixture.path(),
        &[
            "worktree-one",
            "worktree-two",
            "worktree-shared",
            "worktree-restart",
            "worktree-stack",
        ],
    );
    let child_binary = std::env::current_exe().expect("integration test binary");
    let checkouts = [
        (primary.clone(), "scoped-primary", "primary-body"),
        (worktrees[0].clone(), "scoped-one", "one-body"),
        (worktrees[1].clone(), "scoped-two", "two-body"),
    ];
    for (index, (checkout, profile, body)) in checkouts.iter().enumerate() {
        let control_dir = fixture.path().join(format!("scoped-control-{index}"));
        fs::create_dir(&control_dir).expect("scoped listener control directory");
        write_listener_fixture_manifest(ListenerFixtureManifest {
            checkout,
            profile,
            domain: DECLARED_HOST,
            body,
            child_binary: &child_binary,
            control_dir: &control_dir,
            bind: "127.0.0.1:0",
            readiness_timeout_secs: 20,
            never_ready: false,
            // This proof asserts the effective Host on the readiness
            // request, which is logged for every request; it does not
            // assert a refused first probe, so the child answers at once
            // instead of spending its delay floor on every startup.
            readiness_delay_ms: Some(0),
        });
    }
    let shared_checkout = &worktrees[2];
    let shared_control = fixture.path().join("scoped-control-shared");
    fs::create_dir(&shared_control).expect("shared control directory");
    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: shared_checkout,
        profile: "scoped-shared",
        domain: DECLARED_HOST,
        body: "shared-body",
        child_binary: &child_binary,
        control_dir: &shared_control,
        bind: "127.0.0.1:0",
        readiness_timeout_secs: 20,
        never_ready: false,
        readiness_delay_ms: Some(0),
    });
    let shared_manifest = fs::read_to_string(shared_checkout.join("effigy.toml"))
        .expect("read shared-identity manifest");
    fs::write(
        shared_checkout.join("effigy.toml"),
        shared_manifest.replace(
            "[containers.web]\n",
            "[containers.web]\nshare_runtime_identity = true\n",
        ),
    )
    .expect("write shared-identity manifest");

    for (index, name) in [(3, "restart"), (4, "stack")] {
        let control = fixture.path().join(format!("scoped-control-{name}"));
        fs::create_dir(&control).unwrap();
        write_listener_fixture_manifest(ListenerFixtureManifest {
            checkout: &worktrees[index],
            profile: name,
            domain: DECLARED_HOST,
            body: name,
            child_binary: &child_binary,
            control_dir: &control,
            bind: "127.0.0.1:0",
            readiness_timeout_secs: 20,
            never_ready: false,
            readiness_delay_ms: Some(0),
        });
        if name == "stack" {
            let path = worktrees[index].join("effigy.toml");
            let source = fs::read_to_string(&path).unwrap();
            // The migrated manifest names its service fragments `web-app`;
            // rename only the environment's own tables.
            fs::write(path, source.replace("containers.web", "containers.stack")).unwrap();
        }
    }

    let mut container_cleanup = ManagedContainerCleanup::new(
        checkouts
            .iter()
            .map(|(checkout, ..)| checkout.clone())
            .chain(worktrees[2..].iter().cloned())
            .collect(),
        home,
        private_gateway.clone(),
        &foreign_ca,
        &effects,
        docker_log,
    );
    // The primary must already own the declared route before the fresh linked
    // checkout first resolves its policy. No preparatory scope command runs.
    assert!(effigy_core::worktree_scope::load_scoped(&checkouts[1].0)
        .unwrap()
        .is_none());
    for args in [
        vec!["container", "web", "render", "--json"],
        vec!["container", "web", "status", "--json"],
        vec!["container", "web", "hosts", "--json"],
        vec!["container", "scope", "--json"],
        vec!["--plan", "container", "web", "up"],
    ] {
        let output = fixture_environment_command(&checkouts[1].0, &container_cleanup)
            .args(&args)
            .output_owned()
            .expect("read-only command");
        if args[0] == "--plan" {
            assert!(!output.status.success(), "container up has no plan form");
        } else {
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        if args.contains(&"hosts") || args.contains(&"scope") {
            let report = parse_json_success(output);
            assert!(report["scope"]["token"].is_null(), "{args:?}: {report}");
        }
        assert!(
            effigy_core::worktree_scope::load_scoped(&checkouts[1].0)
                .unwrap()
                .is_none(),
            "{args:?} created a token"
        );
    }
    let primary_report = parse_json_success(run_container_cli(
        &checkouts[0].0,
        &container_cleanup,
        &["up", "--detach", "--json"],
    ));
    let children = checkouts[1..]
        .iter()
        .enumerate()
        .map(|(index, (checkout, ..))| {
            let args = if index == 0 {
                vec!["container", "web", "up", "--detach", "--json"]
            } else {
                vec!["container", "up", "--detach", "--json"]
            };
            fresh_container_command(checkout, &container_cleanup)
                .args(args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn_owned()
                .unwrap()
        })
        .collect::<Vec<_>>();
    let mut reports = vec![primary_report];
    reports.extend(
        children
            .into_iter()
            .map(|child| parse_json_success(child.wait_with_output().unwrap())),
    );
    let other_token = effigy_core::worktree_scope::load_scoped(&checkouts[2].0)
        .unwrap()
        .expect("concurrent first up prepares second scope")
        .1;
    let linked_token = effigy_core::worktree_scope::load_scoped(&checkouts[1].0)
        .unwrap()
        .expect("first up prepares linked scope")
        .1;
    assert_ne!(linked_token, other_token);
    let repeated = run_container_cli(
        &checkouts[1].0,
        &container_cleanup,
        &["up", "--detach", "--json"],
    );
    assert_success(repeated);
    assert_eq!(
        effigy_core::worktree_scope::load_scoped(&checkouts[1].0)
            .unwrap()
            .unwrap()
            .1,
        linked_token
    );

    let state_path =
        |checkout: &Path, profile: &str| host_lifecycle::path(checkout, "web", profile, "app");
    let effective = reports
        .iter()
        .map(|report| {
            let listener = &report["managed_host_listeners"][0];
            assert_eq!(listener["status"], "ready");
            assert_eq!(listener["route_tls"], true);
            listener["route_domain"]
                .as_str()
                .expect("route domain")
                .to_owned()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        effective[0], DECLARED_HOST,
        "primary keeps its declared host"
    );
    for name in &effective[1..] {
        assert!(
            name.starts_with("api.acme-w") && name.ends_with(".test"),
            "linked worktree must publish a scoped name, got {name}"
        );
    }
    assert_ne!(effective[1], effective[2]);

    let mut generations = Vec::new();
    let mut child_pids = Vec::new();
    for (index, (checkout, profile, body)) in checkouts.iter().enumerate() {
        let listener = &reports[index]["managed_host_listeners"][0];
        let state = read_json_file(&state_path(checkout, profile));
        let generation = state["generation"].as_str().expect("ready generation");
        assert_eq!(state["route_domain"], effective[index]);
        assert_eq!(listener["address"], state["address"]);
        assert_eq!(listener["internal_url"], state["internal_url"]);
        assert_eq!(
            listener["public_url"],
            format!("https://{}", effective[index])
        );
        let route = RouteTable::load(&routes_path)
            .unwrap()
            .lookup(&effective[index])
            .cloned()
            .expect("published scoped listener route");
        assert_eq!(route.target.as_deref(), state["address"].as_str());
        wait_for_listener_https(
            https_address,
            &ca_path,
            &effective[index],
            &state,
            body,
            Instant::now() + Duration::from_secs(5),
        );
        let requests = fs::read_to_string(fixture.path().join(format!(
            "scoped-control-{index}/readiness-refused.requests.log"
        )))
        .unwrap_or_default();
        assert!(
            requests.contains(&format!("host: {}", effective[index])),
            "readiness must probe the effective host; requests={requests}"
        );
        wait_for_file_contains(
            &checkout
                .join(".effigy/runtime/host-processes/web")
                .join(profile)
                .join("consumer.log"),
            &format!(
                "internal={} public=https://{} generation={generation}",
                state["internal_url"].as_str().unwrap(),
                effective[index]
            ),
            Duration::from_secs(10),
        );
        generations.push(generation.to_owned());
        child_pids.push(state["process"]["identity"]["pid"].clone());
    }
    let primary_state = read_json_file(&state_path(&checkouts[0].0, checkouts[0].1));
    assert_eq!(primary_state["process"]["identity"]["pid"], child_pids[0]);
    wait_for_listener_https(
        https_address,
        &ca_path,
        DECLARED_HOST,
        &primary_state,
        "primary-body",
        Instant::now() + Duration::from_secs(5),
    );

    // The inventory reports the listener-only declaration as declared -> effective.
    let hosts = run_container_cli(&checkouts[1].0, &container_cleanup, &["hosts", "--json"]);
    let hosts_json = parse_json_success(hosts);
    let primary_hosts = parse_json_success(run_container_cli(
        &checkouts[0].0,
        &container_cleanup,
        &["hosts", "--json"],
    ));
    assert_eq!(primary_hosts["scope"]["kind"], "primary");
    assert_eq!(hosts_json["scope"]["kind"], "worktree");
    assert_eq!(hosts_json["scope"]["token"], linked_token);
    println!("hosts JSON primary={primary_hosts} linked={hosts_json}");
    for (checkout, ..) in &checkouts {
        let policy = effigy_containers::load_container_policy(checkout, Some("web")).unwrap();
        assert!(!policy.project_name.contains("unprepared"));
        if checkout != &checkouts[0].0 {
            let suffix = policy
                .project_name
                .rsplit_once("-wt-")
                .expect("scoped project")
                .1;
            assert_eq!(suffix.len(), 12);
            assert!(suffix.chars().all(|c| c.is_ascii_hexdigit()));
        }
    }
    let origin = format!("https://{}", effective[1]);
    assert!(
        hosts_json["routes"]
            .as_array()
            .expect("host inventory routes")
            .iter()
            .any(|route| {
                route["declared"].as_str() == Some(DECLARED_HOST)
                    && route["effective"].as_str() == Some(effective[1].as_str())
                    && route["origin"].as_str() == Some(origin.as_str())
            }),
        "container hosts must list the scoped listener route: {hosts_json}"
    );

    // The shared-identity sibling claims the primary's declared host. Preflight
    // refuses it before the child starts, so it leaves no listener state.
    let shared = fresh_container_command(shared_checkout, &container_cleanup)
        .args(["container", "web", "up", "--detach", "--json"])
        .output_owned()
        .expect("run refused first up");
    assert!(
        !shared.status.success(),
        "explicit shared identity must not take the primary's declared host"
    );
    assert!(
        !state_path(shared_checkout, "scoped-shared").exists()
            && host_lifecycle::at_path(&state_path(shared_checkout, "scoped-shared")).is_none(),
        "a refused shared-identity listener must leave no runtime state"
    );
    assert_eq!(
        RouteTable::load(&routes_path)
            .unwrap()
            .lookup(DECLARED_HOST)
            .and_then(|route| route.managed_listener.as_ref())
            .map(|owner| owner.generation.clone()),
        Some(generations[0].clone()),
        "refused foreign claim must not replace the primary's route"
    );

    // A fresh named restart can start host processes without a stack, and
    // must still publish its own scoped listener rather than the primary's.
    let restart = &worktrees[3];
    assert!(effigy_core::worktree_scope::load_scoped(restart)
        .unwrap()
        .is_none());
    assert_success(
        fresh_container_command(restart, &container_cleanup)
            .args(["container", "web", "restart", "app", "--json"])
            .output_owned()
            .unwrap(),
    );
    let restart_hosts = parse_json_success(run_container_cli(
        restart,
        &container_cleanup,
        &["hosts", "--json"],
    ));
    assert_eq!(restart_hosts["scope"]["kind"], "worktree");
    assert_ne!(restart_hosts["routes"][0]["effective"], DECLARED_HOST);
    let restart_pid = read_json_file(&state_path(restart, "restart"))["process"]["identity"]["pid"]
        .as_u64()
        .unwrap() as u32;
    assert_success(run_container_cli(
        restart,
        &container_cleanup,
        &["down", "--json"],
    ));

    let stack = &worktrees[4];
    assert!(effigy_core::worktree_scope::load_scoped(stack)
        .unwrap()
        .is_none());
    assert_success(
        fresh_container_command(stack, &container_cleanup)
            .args(["container", "stack", "up", "--detach", "--json"])
            .output_owned()
            .unwrap(),
    );
    assert!(effigy_core::worktree_scope::load_scoped(stack)
        .unwrap()
        .is_some());
    let stack_pid = read_json_file(&host_lifecycle::path(stack, "stack", "stack", "app"))["process"]
        ["identity"]["pid"]
        .as_u64()
        .unwrap() as u32;
    assert_success(
        container_command_for_env(stack, &container_cleanup, "stack")
            .args(["down", "--json"])
            .output_owned()
            .unwrap(),
    );

    let failed_token = effigy_core::worktree_scope::load_scoped(shared_checkout)
        .unwrap()
        .expect("failed up keeps its scope")
        .1;
    fs::write(shared_checkout.join("effigy.toml"), shared_manifest).unwrap();
    assert_success(run_container_cli(
        shared_checkout,
        &container_cleanup,
        &["up", "--detach", "--json"],
    ));
    assert_eq!(
        effigy_core::worktree_scope::load_scoped(shared_checkout)
            .unwrap()
            .unwrap()
            .1,
        failed_token
    );
    let retry_pid = read_json_file(&state_path(shared_checkout, "scoped-shared"))["process"]
        ["identity"]["pid"]
        .as_u64()
        .unwrap() as u32;
    assert_success(run_container_cli(
        shared_checkout,
        &container_cleanup,
        &["down", "--json"],
    ));

    // Restart one worktree: its scoped generation moves while the reserved
    // endpoint stays and the primary and sibling worktree keep their
    // generations.
    let (restart_checkout, restart_profile, restart_body) = &checkouts[1];
    let restart_control = fixture.path().join("scoped-control-1");
    let old_state = read_json_file(&state_path(restart_checkout, restart_profile));
    fs::write(restart_control.join("restart"), "restart\n").expect("request real child restart");
    wait_for_path_exists(
        &restart_control.join("listener-paused"),
        Duration::from_secs(10),
        "scoped listener release before restart",
    );
    fs::write(restart_control.join("continue-exit"), "continue\n")
        .expect("allow old scoped generation to exit");
    let deadline = Instant::now() + Duration::from_secs(20);
    let new_state = wait_for_listener_generation(
        &state_path(restart_checkout, restart_profile),
        &routes_path,
        &effective[1],
        old_state["generation"].as_str().unwrap(),
        deadline.saturating_duration_since(Instant::now()),
    );
    assert_eq!(
        new_state["address"], old_state["address"],
        "a restart keeps the reserved listener endpoint"
    );
    let new_generation = new_state["generation"].as_str().unwrap();
    let new_child_pid = new_state["process"]["identity"]["pid"].clone();
    // The scoped successor keeps the worktree's domain published while the
    // superseded generation's route and endpoint are withdrawn (a841af96).
    assert_generation_withdrawn(
        &routes_path,
        &effective[1],
        &old_state,
        &new_state,
        "scoped successor",
    );
    assert_ne!(new_child_pid, old_state["process"]["identity"]["pid"]);
    wait_for_listener_https(
        https_address,
        &ca_path,
        &effective[1],
        &new_state,
        restart_body,
        deadline,
    );
    wait_for_file_contains(
        &restart_checkout
            .join(".effigy/runtime/host-processes/web")
            .join(restart_profile)
            .join("consumer.log"),
        &format!(
            "internal={} public=https://{} generation={new_generation}",
            new_state["internal_url"].as_str().unwrap(),
            effective[1]
        ),
        Duration::from_secs(15),
    );
    for index in [0, 2] {
        let (checkout, profile, body) = &checkouts[index];
        let state = read_json_file(&state_path(checkout, profile));
        assert_eq!(
            state["generation"].as_str(),
            Some(generations[index].as_str()),
            "a sibling restart must not change this generation"
        );
        assert_eq!(state["process"]["identity"]["pid"], child_pids[index]);
        wait_for_listener_https(
            https_address,
            &ca_path,
            &effective[index],
            &state,
            body,
            Instant::now() + Duration::from_secs(5),
        );
    }

    // Stopping the restarted worktree removes only its scoped route.
    let down = run_container_cli(restart_checkout, &container_cleanup, &["down", "--json"]);
    assert_success(down);
    assert!(
        RouteTable::load(&routes_path)
            .unwrap()
            .lookup(&effective[1])
            .is_none(),
        "scoped stop must remove its own listener route"
    );
    for index in [0, 2] {
        let (checkout, profile, body) = &checkouts[index];
        let state = read_json_file(&state_path(checkout, profile));
        assert_eq!(state["process"]["identity"]["pid"], child_pids[index]);
        wait_for_listener_https(
            https_address,
            &ca_path,
            &effective[index],
            &state,
            body,
            Instant::now() + Duration::from_secs(5),
        );
    }
    assert!(
        !effects.log.exists() || fs::read(&effects.log).unwrap_or_default().is_empty(),
        "scoped listener proof invoked a host-global effect"
    );
    for index in [0, 2] {
        assert_success(run_container_cli(
            &checkouts[index].0,
            &container_cleanup,
            &["down", "--json"],
        ));
        assert!(RouteTable::load(&routes_path)
            .unwrap()
            .lookup(&effective[index])
            .is_none());
    }
    let mut pids = child_pids
        .iter()
        .map(|pid| pid.as_u64().unwrap() as u32)
        .collect::<Vec<_>>();
    pids.extend([
        new_child_pid.as_u64().unwrap() as u32,
        restart_pid,
        stack_pid,
        retry_pid,
    ]);
    for pid in &pids {
        wait_for_process_exit(
            *pid,
            Duration::from_secs(20),
            &format!("fixture listener {pid} survived down"),
        );
    }
    container_cleanup.checkouts.clear();
    assert_success(run_gateway(
        &private_gateway,
        "down",
        &effects,
        Some(&foreign_ca),
        &[],
    ));
    gateway_cleanup.untrack(&private_gateway);
    assert!(!private_gateway.join("control.sock").exists());
    println!("scoped listener proof: declared={DECLARED_HOST}, effective={effective:?}, shared_refused=true, private_host_effects=none; listener pids={pids:?} stopped, gateway pid={gateway_pid} down, routes removed");
}

#[test]
fn fresh_linked_hybrid_dev_prepares_scope_before_policy() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path).next().unwrap();
    let docker_log = fixture.path().join("docker-fixture.log");
    write_fake_docker(&docker_dir.join("docker"));
    let home = fixture.path().join("home");
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&home);
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);
    let gateway_pid: u32 = private_gateway_daemon_pid(&private_gateway);
    let (primary, worktrees) = create_listener_worktree_fixture(fixture.path(), &["dev-linked"]);
    let linked = &worktrees[0];
    let binary = std::env::current_exe().unwrap();
    for (checkout, profile) in [(&primary, "primary"), (linked, "dev-linked")] {
        let control = fixture.path().join(format!("control-{profile}"));
        fs::create_dir(&control).unwrap();
        write_listener_fixture_manifest(ListenerFixtureManifest {
            checkout,
            profile,
            domain: "dev.acme.test",
            body: profile,
            child_binary: &binary,
            control_dir: &control,
            bind: "127.0.0.1:0",
            readiness_timeout_secs: 20,
            never_ready: false,
            readiness_delay_ms: Some(0),
        });
    }
    let manifest = linked.join("effigy.toml");
    let mut source = fs::read_to_string(&manifest).unwrap();
    source.push_str(
        "\n[tasks.dev]\nmode = \"tui\"\nworkspace = \"app\"\nrun = \"sleep 60\"\n\n[systems]\ndefault = \"dev\"\n\n[systems.dev]\ndefault_workspace = \"app\"\n\n[systems.dev.workspaces.app]\ncontainer = \"web\"\nworking_dir = \"/workspace\"\nuser = \"dev\"\nhome = \"/home/dev\"\n",
    );
    fs::write(&manifest, source).unwrap();
    let mut cleanup = ManagedContainerCleanup::new(
        vec![primary.clone(), linked.clone()],
        home,
        private_gateway.clone(),
        &foreign_ca,
        &effects,
        docker_log,
    );
    assert!(
        effigy_core::worktree_scope::load_scoped(linked)
            .unwrap()
            .is_none(),
        "fresh linked checkout starts without a runtime scope"
    );
    assert_success(run_container_cli(
        &primary,
        &cleanup,
        &["up", "--detach", "--json"],
    ));
    assert!(
        effigy_core::worktree_scope::load_scoped(linked)
            .unwrap()
            .is_none(),
        "primary startup must not allocate the linked scope"
    );
    let output_path = fixture.path().join("dev.log");
    let mut dev = fresh_container_command(linked, &cleanup)
        .env("FAKE_WORKSPACE_PERMISSION_PROOF", "1")
        .env("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", "1")
        .args(["dev", "--headless"])
        .stdout(Stdio::from(fs::File::create(&output_path).unwrap()))
        .stderr(Stdio::from(
            fs::File::create(fixture.path().join("dev.err")).unwrap(),
        ))
        .spawn_owned()
        .unwrap();
    let dev_pid = dev.id();
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let output = fs::read_to_string(&output_path).unwrap_or_default();
        if output.contains("[managed] started `dev`") {
            break;
        }
        assert!(
            dev.try_wait().unwrap().is_none(),
            "dev exited: {output}; stderr={}",
            fs::read_to_string(fixture.path().join("dev.err")).unwrap_or_default()
        );
        assert!(Instant::now() < deadline, "dev did not start: {output}");
        thread::sleep(Duration::from_millis(50));
    }
    let token = effigy_core::worktree_scope::load_scoped(linked)
        .unwrap()
        .unwrap()
        .1;
    let hosts = parse_json_success(run_container_cli(linked, &cleanup, &["hosts", "--json"]));
    assert_eq!(hosts["scope"]["token"], token);
    let effective = hosts["routes"][0]["effective"].as_str().unwrap();
    assert_ne!(effective, "dev.acme.test");
    let state = read_json_file(&host_lifecycle::path(linked, "web", "dev-linked", "app"));
    let listener_pid = state["process"]["identity"]["pid"].as_u64().unwrap() as u32;
    assert!(RouteTable::load(&private_gateway.to_path_buf())
        .unwrap()
        .lookup(effective)
        .is_some());
    assert_success(
        fixture_environment_command(linked, &cleanup)
            .args(["dev", "stop"])
            .output_owned()
            .unwrap(),
    );
    assert!(dev.wait().unwrap().success());
    wait_for_process_exit(
        listener_pid,
        Duration::from_secs(20),
        "hybrid listener survived dev stop",
    );
    assert!(RouteTable::load(&private_gateway.to_path_buf())
        .unwrap()
        .lookup(effective)
        .is_none());
    assert!(RouteTable::load(&private_gateway.to_path_buf())
        .unwrap()
        .lookup("dev.acme.test")
        .is_some());
    assert_success(run_container_cli(&primary, &cleanup, &["down", "--json"]));
    cleanup.checkouts.clear();
    assert_success(run_gateway(
        &private_gateway,
        "down",
        &effects,
        Some(&foreign_ca),
        &[],
    ));
    gateway_cleanup.untrack(&private_gateway);
    assert!(!private_gateway.join("control.sock").exists());
    println!("hybrid fixture cleanup: dev pid={dev_pid}, listener pid={listener_pid}, gateway pid={gateway_pid}; session and listener stopped, gateway down, primary and linked routes removed");
}
