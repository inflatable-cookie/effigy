use super::*;

#[test]
fn unreachable_profile_advice_is_safe_for_automated_callers_and_actionable_for_people() {
    let interactive = effigy_containers::exec::colima_profile_recovery_advice(
        "fixture",
        effigy_containers::exec::ColimaAdviceMode::Interactive,
    );
    assert!(interactive.contains("colima stop --profile fixture"));
    assert!(interactive.contains("stops every container on that profile"));

    let automated = effigy_containers::exec::colima_profile_recovery_advice(
        "fixture",
        effigy_containers::exec::ColimaAdviceMode::Automated,
    );
    assert!(automated.contains("shared across checkouts"));
    assert!(automated.contains("must not stop or restart it"));
    assert!(automated.contains("report the degraded profile to the host operator"));
    assert!(!automated.contains("colima stop"));
    assert!(!automated.contains("effigy container profile repair"));
    assert!(!automated.contains("effigy container profile reset-runtime"));
}

#[test]
fn gateway_unreachable_profile_failure_uses_injected_automated_advice() {
    let _lock = crate::contract_test_support::lock_test();
    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let bin = fixture.path().join("bin");
    std::fs::create_dir_all(&bin).expect("fixture bin");
    let colima = bin.join("colima");
    std::fs::write(
        &colima,
        "#!/bin/sh\ncase \"$1\" in\n  list) printf '%s\\n' '{\"name\":\"effigy\",\"status\":\"Running\"}' ;;\n  status) exit 0 ;;\n  ssh) exit 255 ;;\n  *) exit 99 ;;\nesac\n",
    )
    .expect("fake Colima");
    let nerdctl = bin.join("nerdctl");
    std::fs::write(&nerdctl, "#!/bin/sh\nexit 1\n").expect("fake nerdctl");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for executable in [&colima, &nerdctl] {
            let mut permissions = std::fs::metadata(executable)
                .expect("fake executable metadata")
                .permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(executable, permissions).expect("make executable");
        }
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let _env = crate::contract_test_support::EnvGuard::set_many(&[
        ("PATH", Some(format!("{}:{path}", bin.display()))),
        ("EFFIGY_COMPOSE_BACKEND", Some("colima".to_owned())),
    ]);
    let mut policy = test_policy();
    policy.repo_root = fixture.path().to_owned();

    let error = list_running_rows_with_colima_repair_and_advice_mode(
        fixture.path(),
        &policy,
        None,
        effigy_containers::exec::ColimaAdviceMode::Automated,
    )
    .expect_err("unreachable shared profile is reported without restart advice");
    let message = error.to_string();
    assert!(message.contains("shared across checkouts"), "{message}");
    assert!(message.contains("report the degraded profile to the host operator"));
    assert!(!message.contains("colima stop"));
    assert!(!message.contains("effigy container profile repair"));
    assert!(!message.contains("effigy container profile reset-runtime"));
}

#[test]
fn unreachable_profile_wrapper_never_restarts_without_interactive_non_json_yes() {
    let detail = "profile is running but unreachable; repair command; stops every container";
    for (stdin_tty, stdout_tty, json, managed_pane) in [
        (false, true, false, false),
        (true, false, false, false),
        (true, true, true, false),
        (true, true, false, true),
    ] {
        let mut restart_called = false;
        let result = run_colima_restart_if_confirmed(
            detail,
            stdin_tty,
            stdout_tty,
            json,
            managed_pane,
            || panic!("must not prompt for non-interactive or JSON calls"),
            || {
                restart_called = true;
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(!restart_called, "the wrapper ran a real restart path");
    }

    let mut restart_called = false;
    let declined = run_colima_restart_if_confirmed(
        detail,
        true,
        true,
        false,
        false,
        || Ok(false),
        || {
            restart_called = true;
            Ok(())
        },
    );
    assert!(declined.is_err());
    assert!(!restart_called, "default No must leave the profile running");

    let accepted = run_colima_restart_if_confirmed(
        detail,
        true,
        true,
        false,
        false,
        || Ok(true),
        || {
            restart_called = true;
            Ok(())
        },
    );
    assert!(accepted.is_ok());
    assert!(restart_called, "an explicit yes invokes the restart path");
}

#[test]
fn unreachable_profile_restart_runs_stop_and_start_for_the_selected_profile() {
    let _lock = crate::contract_test_support::lock_test();
    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let bin = fixture.path().join("bin");
    std::fs::create_dir_all(&bin).expect("create fake command directory");
    let colima = bin.join("colima");
    std::fs::write(
        &colima,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$COLIMA_CALL_LOG\"\nif [ \"$1\" = start ]; then printf '%s\\n' \"$PWD\" \"${TMPDIR-unset}\" \"${TMP-unset}\" \"${TEMP-unset}\" > \"$COLIMA_START_LOG\"; fi\n",
    )
    .expect("write fake Colima");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&colima)
            .expect("fake Colima metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&colima, permissions).expect("make fake Colima executable");
    }
    let call_log = fixture.path().join("colima-calls.log");
    let start_log = fixture.path().join("colima-start.log");
    let home = fixture.path().join("home");
    std::fs::create_dir(&home).expect("create host home");
    let home = home.canonicalize().expect("canonical host home");
    let path = std::env::var("PATH").unwrap_or_default();
    let _env = crate::contract_test_support::EnvGuard::set_many(&[
        ("PATH", Some(format!("{}:{path}", bin.display()))),
        ("COLIMA_CALL_LOG", Some(call_log.display().to_string())),
        ("COLIMA_START_LOG", Some(start_log.display().to_string())),
        ("HOME", Some(home.display().to_string())),
        ("TMPDIR", Some(fixture.path().display().to_string())),
        ("TMP", Some(fixture.path().display().to_string())),
        ("TEMP", Some(fixture.path().display().to_string())),
    ]);
    let mut policy = test_policy();
    policy.profile = "mac-4f6a-test".to_owned();

    restart_colima_profile(
        fixture.path(),
        &policy,
        "colima stop --profile mac-4f6a-test && colima start --profile mac-4f6a-test",
        "profile is running but unreachable",
    )
    .expect("restart selected profile");

    assert_eq!(
        std::fs::read_to_string(call_log).expect("read Colima calls"),
        "stop --profile mac-4f6a-test\nstart --profile mac-4f6a-test\n"
    );
    assert_eq!(
        std::fs::read_to_string(start_log).expect("read start environment"),
        format!("{}\nunset\nunset\nunset\n", home.display())
    );
}

#[test]
fn running_colima_profile_with_refused_ssh_probe_is_classified_unreachable() {
    let _lock = crate::contract_test_support::lock_test();
    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let bin = fixture.path().join("bin");
    std::fs::create_dir_all(&bin).expect("fixture bin");
    let colima = bin.join("colima");
    std::fs::write(
        &colima,
        "#!/bin/sh\ncase \"$1\" in\n  list) printf '%s\\n' '{\"name\":\"effigy\",\"status\":\"Running\"}' ;;\n  status) exit 0 ;;\n  ssh) exit 255 ;;\n  *) exit 99 ;;\nesac\n",
    )
    .expect("fake Colima");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(&colima).expect("metadata").permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&colima, permissions).expect("chmod");
    }
    let path = std::env::var("PATH").unwrap_or_default();
    let _env = crate::contract_test_support::EnvGuard::set_many(&[
        ("PATH", Some(format!("{}:{path}", bin.display()))),
        ("EFFIGY_COMPOSE_BACKEND", Some("colima".to_owned())),
    ]);
    let mut policy = test_policy();
    policy.repo_root = fixture.path().to_owned();

    assert!(colima_profile_is_running_but_unreachable(
        fixture.path(),
        &policy
    ));
}
use crate::runner::gateway_client::{
    deregister_routes_sync,
    desired::{upsert_desired_routes, ManagedListenerRouteOwner},
    paths::set_test_gateway_home,
    tests::{gateway_state, RunningHost},
};
#[cfg(test)]
use effigy_containers::exec::{ContainerExecError, RunningComposeContainer};
use effigy_containers::{EffectiveComposeSource, EffectiveServiceAlias, SharedServiceBinding};
use effigy_manifest::{
    ManifestContainerDriver, ManifestContainerOnTaskExit, ManifestContainerShutdownMode,
    ManifestContainerStartup,
};
use std::path::PathBuf;

fn with_test_home<T>(name: &str, op: impl FnOnce() -> T) -> T {
    let home = effigy_test_support::Fixture::short_home(name).expect("fixture gateway home");
    let _guard = set_test_gateway_home(home.path());
    op()
}

fn gateway_home() -> PathBuf {
    active_home(None).expect("gateway home")
}

fn dns_route(domain: &str) -> effigy_containers::EffectiveDnsRoute {
    effigy_containers::EffectiveDnsRoute {
        domain: domain.to_owned(),
        declared_domain: domain.to_owned(),
        tls: true,
        port: None,
        service: None,
        target_host: None,
    }
}

fn test_policy() -> EffectiveContainerPolicy {
    EffectiveContainerPolicy {
        render: None,
        repo_root: std::path::PathBuf::from("/tmp"),
        name: "web".to_owned(),
        driver: ManifestContainerDriver::Colima,
        startup: ManifestContainerStartup::Detached,
        profile: "effigy".to_owned(),
        compose_source: EffectiveComposeSource::Direct,
        compose_files: vec![PathBuf::from("/tmp/docker-compose.yml")],
        managed_volumes: vec![],
        borrowed_volumes: Vec::new(),
        data_peers: Vec::new(),
        data_from: None,
        shared_services: vec![],
        project_name: "demo-web-dev".to_owned(),
        primary_service: "app".to_owned(),
        dns_domain: Some("clientname.test".to_owned()),
        dns_base_domain: None,
        runtime_host_key: None,
        dns_tls: true,
        dns_port: None,
        dns_routes: vec![effigy_containers::EffectiveDnsRoute {
            domain: "clientname.test".to_owned(),
            declared_domain: "clientname.test".to_owned(),
            tls: true,
            port: None,
            service: None,
            target_host: None,
        }],
        service_aliases: vec![EffectiveServiceAlias {
            service: "db".to_owned(),
            domain_label: "postgres".to_owned(),
            container_port: 5432,
        }],
        declared_ports: vec!["8080:80".to_owned()],
        ports_declared_explicitly: true,
        declared_mounts: vec![],
        declared_media_mounts: vec![],
        workspace_source: effigy_containers::artifact_source::WorkspaceSource::Checkout,
        pull_production_hook: None,
        health_check: None,
        health_timeout_secs: 60,
        secret_delivery: effigy_manifest::ManifestContainerSecretDelivery::ComposeEnv,
        secret_runtime_dir: None,
        source_secret_runtime_for_deferrals: false,
        workspace_user: None,
        workspace_home: None,
        on_task_exit: ManifestContainerOnTaskExit::Stop,
        shutdown: ManifestContainerShutdownMode::Graceful,
        detach_timeout_secs: 10,
        host_processes: Vec::new(),
        fs_events: Default::default(),
    }
}

fn shared_service(
    service_name: &str,
    catalog: &str,
    project_name: &str,
    host_port: u16,
    container_port: u16,
) -> SharedServiceBinding {
    SharedServiceBinding {
        service_name: service_name.to_owned(),
        catalog: catalog.to_owned(),
        domain_label: match catalog {
            "mariadb" => "mysql".to_owned(),
            "postgres" => "postgres".to_owned(),
            "redis" => "redis".to_owned(),
            "memcached" => "memcached".to_owned(),
            other => panic!("unexpected shared catalog {other}"),
        },
        project_name: project_name.to_owned(),
        compose_file: PathBuf::from(format!("/tmp/{project_name}/docker-compose.shared.yml")),
        host: "127.0.0.1".to_owned(),
        host_port,
        container_port,
        host_env_vars: Vec::new(),
        port_env_vars: Vec::new(),
        render_digest: "shared-render".to_owned(),
    }
}

/// One runtime row per (host, container) binding the OS assigned to
/// `policy`'s services. Compose publishes the port; this is how a route
/// learns it.
#[cfg(test)]
// Native ps columns: name, status, publications, project, working dir, service, oneoff.
fn runtime_row(row: &str) -> RunningComposeContainer {
    effigy_containers::exec::parse_running_compose_containers(row)
        .unwrap()
        .pop()
        .unwrap()
}

fn published_rows(
    policy: &EffectiveContainerPolicy,
    bindings: &[(u16, u16)],
    service: Option<&str>,
) -> Vec<RunningComposeContainer> {
    vec![RunningComposeContainer {
        container_name: format!("{}-app-1", policy.project_name),
        status: "Up 10 seconds".into(),
        ports: bindings
            .iter()
            .map(|(host, container)| format!("0.0.0.0:{host}->{container}/tcp").into())
            .collect(),
        project_name: Some(policy.project_name.clone()),
        working_dir: None,
        service: Some(service.unwrap_or(&policy.primary_service).to_owned()),
        oneoff: false,
    }]
}

#[test]
fn resolves_gateway_route_from_the_published_host_port() {
    for (label, explicit, service, bindings, expected) in [
        ("declared", true, None, vec![80], 41001),
        ("ephemeral", false, None, vec![80], 41001),
        (
            "service-specific ephemeral",
            false,
            Some("web"),
            vec![80, 9001],
            41002,
        ),
    ] {
        let mut policy = test_policy();
        policy.ports_declared_explicitly = explicit;
        policy.declared_ports = bindings
            .iter()
            .map(|port| format!("{}:{port}", if explicit { 8080 } else { 0 }))
            .collect();
        policy.dns_routes[0].service = service.map(str::to_owned);
        let mut rows = published_rows(&policy, &[(41001, 80)], service.map(|_| "admin"));
        if service.is_some() {
            rows.extend(published_rows(&policy, &[(41002, 80)], service));
        }
        let routes = resolve_gateway_routes_against_rows(Path::new("/tmp/repo"), &policy, &rows)
            .expect(label)
            .expect("published");
        assert_eq!(routes.len(), 1, "{label}");
        let route = &routes[0];
        assert_eq!(route.domain, "clientname.test", "{label}");
        assert_eq!(
            route.target,
            Some(format!("127.0.0.1:{expected}")),
            "{label}"
        );
        assert_eq!(route.dns_ip, None, "{label}");
        assert!(route.tls, "{label}");
        assert_eq!(route.service.as_deref(), service, "{label}");
    }
}

#[test]
fn a_container_without_dns_routes_resolves_no_gateway_route() {
    let mut policy = test_policy();
    policy.dns_domain = None;
    policy.dns_routes.clear();
    let rows = published_rows(&policy, &[(41001, 80)], None);

    assert!(
        resolve_gateway_routes_against_rows(Path::new("/tmp/repo"), &policy, &rows)
            .expect("routes")
            .expect("nothing to wait for")
            .is_empty()
    );
}

#[test]
fn an_unpublished_declared_route_waits_instead_of_guessing_a_port() {
    let mut policy = test_policy();
    policy.declared_ports.clear();
    let rows = published_rows(&policy, &[], None);

    assert_eq!(
        resolve_gateway_routes_against_rows(Path::new("/tmp/repo"), &policy, &rows)
            .expect("resolution is not an error"),
        None,
        "no published port means the readiness wait keeps polling"
    );
}

#[test]
fn an_explicit_dns_port_selects_the_matching_published_binding() {
    let mut policy = test_policy();
    policy.dns_port = Some(9001);
    policy.dns_routes[0].port = Some(9001);
    policy.declared_ports = vec!["127.0.0.1::5432".to_owned(), "127.0.0.1::9001".to_owned()];
    let rows = published_rows(&policy, &[(41001, 5432), (41002, 9001)], None);

    let routes = resolve_gateway_routes_against_rows(Path::new("/tmp/repo"), &policy, &rows)
        .expect("routes")
        .expect("published");
    assert_eq!(routes[0].target.as_deref(), Some("127.0.0.1:41002"));
}

#[test]
fn a_selected_port_the_row_does_not_publish_uses_its_published_http_port() {
    let mut policy = test_policy();
    policy.dns_port = Some(9001);
    policy.dns_routes[0].port = Some(9001);
    let rows = published_rows(&policy, &[(41001, 80)], None);

    let routes = resolve_gateway_routes_against_rows(Path::new("/tmp/repo"), &policy, &rows)
        .expect("resolution is not an error")
        .expect("the row publishes an HTTP port");
    assert_eq!(routes[0].target.as_deref(), Some("127.0.0.1:41001"));
}

#[test]
fn an_os_assigned_container_port_is_read_back_for_the_route() {
    let mut policy = test_policy();
    policy.ports_declared_explicitly = false;
    policy.dns_port = Some(8025);
    policy.dns_routes[0].port = Some(8025);
    policy.declared_ports = vec!["127.0.0.1::1025".to_owned(), "127.0.0.1::8025".to_owned()];
    let rows = published_rows(&policy, &[(41001, 1025), (41002, 8025)], None);

    let routes = resolve_gateway_routes_against_rows(Path::new("/tmp/repo"), &policy, &rows)
        .expect("routes")
        .expect("published");
    assert_eq!(routes[0].target.as_deref(), Some("127.0.0.1:41002"));
}

#[test]
fn a_service_route_reads_that_services_own_published_port() {
    let mut policy = test_policy();
    policy.compose_source = EffectiveComposeSource::Generated;
    policy.ports_declared_explicitly = false;
    policy.declared_ports = vec!["127.0.0.1::80".to_owned(), "127.0.0.1::80".to_owned()];
    policy.dns_routes[0].service = Some("web".to_owned());
    let repo_root = Path::new("/tmp/repo");
    let rows = vec![
        runtime_row(
            "demo-web-dev-pma-1\tUp 10 seconds\t0.0.0.0:18900->80/tcp\tdemo-web-dev\t\tpma\tfalse",
        ),
        runtime_row(
            "demo-web-dev-web-1\tUp 10 seconds\t0.0.0.0:18901->80/tcp\tdemo-web-dev\t\tweb\tfalse",
        ),
    ];

    let routes = resolve_gateway_routes_against_rows(repo_root, &policy, &rows)
        .expect("routes")
        .expect("published");
    assert_eq!(routes[0].target.as_deref(), Some("127.0.0.1:18901"));
}

#[test]
fn register_and_deregister_gateway_route_roundtrip() {
    let root = gateway_state("gr");
    let _home = set_test_gateway_home(root.path());
    let host = RunningHost::spawn(root.path());
    host.wait_until_ready();
    let repo_root = root.path().join("repo");
    std::fs::create_dir(&repo_root).expect("mkdir repo");
    let policy = test_policy();
    let rows = published_rows(&policy, &[(8080, 80)], None);
    let mut routes = resolve_gateway_routes_against_rows(&repo_root, &policy, &rows)
        .expect("routes")
        .expect("published");

    reconcile_gateway_routes(root.path(), &repo_root, &policy, &mut routes).expect("register");
    assert_eq!(routes[0].tls_exposure, Some(TlsRouteExposure::Verified));
    let desired = load_desired_routes(root.path()).unwrap();
    let registered = lookup_route(&desired, "clientname.test").expect("registered route");
    assert_eq!(registered.target.as_deref(), Some("127.0.0.1:8080"));
    assert!(registered.tls);

    let paths = active_paths(None).unwrap();
    let live = list_routes_sync(&paths).unwrap().unwrap();
    assert!(registered_gateway_routes_match_environment(
        &desired,
        &repo_root,
        &policy.name,
        &routes,
        Some(&live)
    ));
    let domains = ["clientname.test".to_owned()];
    let project = repo_root.to_string_lossy();
    deregister_routes_sync(&paths, root.path(), &project, &domains).expect("withdraw live");
    assert!(list_routes_sync(&paths).unwrap().unwrap().is_empty());
    reconcile_gateway_routes(root.path(), &repo_root, &policy, &mut routes)
        .expect("register again");
    drop(host);
    let removed = deregister_routes_sync(
        &paths,
        root.path(),
        &repo_root.to_string_lossy(),
        &["clientname.test".to_owned()],
    )
    .expect("withdraw while the host is stopped");
    assert_eq!(removed.len(), routes.len());
    assert!(load_desired_routes(root.path()).unwrap().is_empty());
}

/// `down` withdraws owned domains even after a rename. A legacy row with no
/// environment evidence survives until it is republished or explicitly retired.
#[test]
fn down_withdraws_only_routes_owned_by_the_environment() {
    with_test_home("down-withdraws-path", || {
        let root = tempfile::tempdir().expect("fixture");
        let checkout = root.path().join("checkout");
        let other = root.path().join("other");
        std::fs::create_dir_all(&checkout).expect("checkout directory");
        std::fs::create_dir_all(&other).expect("other checkout directory");
        let path = gateway_home();
        let mut policy = test_policy();
        policy.repo_root = checkout.clone();
        policy.dns_routes = vec![dns_route("current.test")];
        for (domain, project, owner) in [
            ("renamed.test", &checkout, Some(policy.name.as_str())),
            ("current.test", &checkout, Some(policy.name.as_str())),
            ("sibling.test", &checkout, Some("sibling")),
            ("legacy.test", &checkout, None),
            ("other.test", &other, Some(policy.name.as_str())),
        ] {
            let route = DesiredRoute {
                tls: true,
                ..DesiredRoute::http(
                    domain,
                    "127.0.0.1:18801",
                    &project.to_string_lossy(),
                    "container",
                )
            };
            let route = match owner {
                Some(owner) => mark_owned(route, owner),
                None => route,
            };
            upsert_desired_routes(&path, &[route]).expect("register route");
        }
        let certs = gateway_home().join("certs");
        std::fs::create_dir_all(&certs).expect("certs directory");
        for domain in ["renamed.test", "current.test"] {
            std::fs::write(certs.join(format!("{domain}.pem")), "cert").expect("cert file");
            std::fs::write(certs.join(format!("{domain}-key.pem")), "key").expect("key file");
        }
        let removed = deregister_gateway_routes_for_container(&policy).expect("withdraw");
        assert_eq!(removed, ["current.test", "renamed.test"]);
        let table = load_desired_routes(&path).expect("route table");
        assert_eq!(
            table
                .iter()
                .map(|route| route.domain.as_str())
                .collect::<Vec<_>>(),
            ["legacy.test", "other.test", "sibling.test"],
        );
        for domain in ["renamed.test", "current.test"] {
            assert!(
                certs.join(format!("{domain}.pem")).exists(),
                "a certificate survives `down`"
            );
            assert!(certs.join(format!("{domain}-key.pem")).exists());
        }
        assert_eq!(
            deregister_gateway_routes_for_container(&policy).expect("withdraw again"),
            Vec::<String>::new(),
            "a route that is already gone is not an error"
        );
    });
}

#[test]
fn registered_gateway_routes_match_environment_requires_exact_project_owned_routes() {
    let dir = tempfile::Builder::new()
        .prefix("gateway-registration-match-")
        .tempdir()
        .expect("mkdir tempdir");
    let repo_root = dir.path().join("repo");
    let other_repo_root = dir.path().join("other-repo");
    std::fs::create_dir_all(&repo_root).expect("mkdir repo");
    std::fs::create_dir_all(&other_repo_root).expect("mkdir other repo");
    let policy = test_policy();
    let rows = published_rows(&policy, &[(8080, 80)], None);
    let desired_routes = resolve_gateway_routes_against_rows(&repo_root, &policy, &rows)
        .expect("routes")
        .expect("published");
    let desired = desired_routes.first().expect("some route").clone();

    let original = mark_owned(
        DesiredRoute {
            target: desired.target.clone(),
            dns_ip: desired.dns_ip,
            tcp_port: desired.tcp_port,
            tcp_target: desired.tcp_target.clone(),
            tls: desired.tls,
            ..DesiredRoute::new(&desired.domain, &repo_root.to_string_lossy(), "container")
        },
        &policy.name,
    );
    assert!(registered_gateway_routes_match_environment(
        std::slice::from_ref(&original),
        &repo_root,
        &policy.name,
        std::slice::from_ref(&desired),
        None,
    ));
    for field in [
        "project",
        "source",
        "environment",
        "target",
        "dns_ip",
        "tcp_port",
        "tcp_target",
        "tls",
    ] {
        let mut changed = original.clone();
        match field {
            "project" => changed.project = other_repo_root.display().to_string(),
            "source" => changed.source = "manual".to_owned(),
            "environment" => changed = mark_owned(changed, "sibling"),
            "target" => changed.target = Some("127.0.0.1:1".into()),
            "dns_ip" => changed.dns_ip = Some(std::net::Ipv4Addr::LOCALHOST),
            "tcp_port" => changed.tcp_port = Some(5432),
            "tcp_target" => changed.tcp_target = Some("127.0.0.1:5432".into()),
            "tls" => changed.tls = !changed.tls,
            _ => unreachable!(),
        }
        assert!(
            !registered_gateway_routes_match_environment(
                &[changed],
                &repo_root,
                &policy.name,
                std::slice::from_ref(&desired),
                None,
            ),
            "{field}"
        );
    }
}

#[test]
fn prune_stale_container_routes_removes_old_domains_for_same_project() {
    let dir = tempfile::Builder::new()
        .prefix("gateway-prune-")
        .tempdir()
        .expect("mkdir tempdir");
    let route_table_path = dir.path().to_path_buf();
    let repo_root = dir.path().join("repo");
    std::fs::create_dir_all(&repo_root).expect("mkdir repo");

    upsert_desired_routes(
        &route_table_path,
        &[mark_owned(
            DesiredRoute {
                target: None,
                dns_ip: Some(std::net::Ipv4Addr::new(127, 1, 0, 7)),
                tcp_port: Some(3306),
                tcp_target: Some("127.0.0.1:21306".to_owned()),
                ..DesiredRoute::new(
                    "db.legacy.test",
                    &repo_root.display().to_string(),
                    "container",
                )
            },
            &test_policy().name,
        )],
    )
    .expect("seed stale route");

    let mut desired = vec![RegisteredGatewayRoute {
        domain: "db.contact-patch.legacy.test".to_owned(),
        target: None,
        dns_ip: Some(std::net::Ipv4Addr::new(127, 1, 0, 7)),
        tcp_port: Some(3306),
        tcp_target: Some("127.0.0.1:21306".to_owned()),
        tls: false,
        tls_exposure: None,
        service: Some("db".to_owned()),
        external_target: false,
    }];

    reconcile_gateway_routes(&route_table_path, &repo_root, &test_policy(), &mut desired)
        .expect("the write prunes the stale route");

    let table = load_desired_routes(&route_table_path).expect("load pruned route table");
    assert!(table
        .iter()
        .find(|route| route.domain == "db.legacy.test")
        .is_none());
    let current = table
        .iter()
        .find(|route| route.domain == "db.contact-patch.legacy.test")
        .expect("replacement route persists");
    assert_eq!(current.project, repo_root.display().to_string());
    assert_eq!(current.tcp_target.as_deref(), Some("127.0.0.1:21306"));
}

#[test]
fn resolves_multiple_gateway_routes_from_their_own_published_ports() {
    let mut policy = test_policy();
    policy
        .dns_routes
        .push(effigy_containers::EffectiveDnsRoute {
            domain: "admin.clientname.test".to_owned(),
            declared_domain: "admin.clientname.test".to_owned(),
            tls: false,
            port: Some(9001),
            service: Some("admin".to_owned()),
            target_host: None,
        });
    policy.declared_ports = vec!["8080:80".to_owned(), "9001:9001".to_owned()];
    let repo_root = Path::new("/tmp/repo");
    let mut rows = published_rows(&policy, &[(8080, 80)], None);
    rows.extend(published_rows(&policy, &[(9001, 9001)], Some("admin")));

    let routes = resolve_gateway_routes_against_rows(repo_root, &policy, &rows)
        .expect("routes")
        .expect("published");
    assert_eq!(routes.len(), 2);
    assert_eq!(routes[0].domain, "clientname.test");
    assert_eq!(routes[0].target.as_deref(), Some("127.0.0.1:8080"));
    assert_eq!(routes[1].domain, "admin.clientname.test");
    assert_eq!(routes[1].target.as_deref(), Some("127.0.0.1:9001"));
    assert_eq!(routes[1].service.as_deref(), Some("admin"));
}

#[test]
fn validates_gateway_route_against_matching_runtime_port() {
    let policy = test_policy();
    let repo_root = PathBuf::from("/tmp/repo");
    let rows = vec![runtime_row(
        "demo-web-dev-app-1\tUp 10 seconds\t0.0.0.0:8080->80/tcp, :::8080->80/tcp\tdemo-web-dev\t\tapp\tfalse",
    )];
    let routes = resolve_gateway_routes_against_rows(&repo_root, &policy, &rows)
        .expect("routes")
        .expect("published");

    validate_gateway_routes_against_rows(&repo_root, &policy, &routes, &rows)
        .expect("matching published port should validate");
    let mut wrong = routes.clone();
    wrong[0].target = Some("127.0.0.1:1".into());
    assert!(matches!(
        validate_gateway_routes_against_rows(&repo_root, &policy, &wrong, &rows),
        Err(RunnerError::GatewayRuntimeTarget { .. })
    ));
}

#[test]
fn gateway_readiness_waits_for_declared_service_ports_before_returning_rows() {
    let policy = test_policy();
    let repo_root = PathBuf::from("/tmp");
    let delayed_rows = [
        Vec::new(),
        vec![
            runtime_row(
                "demo-web-dev-app-1\tUp 10 seconds\t0.0.0.0:8080->80/tcp\tdemo-web-dev\t/tmp\tapp\tfalse",
            ),
            runtime_row(
                "demo-web-dev-db-1\tUp 10 seconds\t127.0.0.1:15432->5432/tcp\tdemo-web-dev\t/tmp\tdb\tfalse",
            ),
        ],
    ];
    let mut calls = 0;
    let rows = wait_for_gateway_service_ports_ready_with(
        &repo_root,
        &policy,
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(1),
        |_| {
            let rows = delayed_rows[calls.min(delayed_rows.len() - 1)].clone();
            calls += 1;
            Ok(rows)
        },
        |_| Ok(Vec::new()),
        |_| {},
    )
    .expect("published service ports should eventually become ready");

    assert_eq!(calls, 2);
    assert_eq!(
        rows.iter()
            .map(|row| row.container_name.as_str())
            .collect::<Vec<_>>(),
        ["demo-web-dev-app-1", "demo-web-dev-db-1"]
    );
}

/// One observed gateway-port wait, as a stable string for assertions.
fn described(wait: GatewayPortWait<'_>) -> String {
    match wait {
        GatewayPortWait::Reading { attempt } => format!("reading {attempt}"),
        GatewayPortWait::Blocked { attempt, detail } => format!("blocked {attempt}: {detail}"),
        GatewayPortWait::ConfirmingOwnership => "confirming ownership".to_owned(),
        GatewayPortWait::ResolvingRoutes => "resolving routes".to_owned(),
        GatewayPortWait::ReconcilingRoutes => "reconciling routes".to_owned(),
        GatewayPortWait::ReadingExitedContainers => "reading exited containers".to_owned(),
    }
}

/// A poll that is blocked once and then ready names both reads, and reports no
/// blocker once the ports are published (effigy#460, Q-017).
#[test]
fn gateway_readiness_reports_a_blocked_poll_then_the_ready_one() {
    let policy = test_policy();
    let repo_root = PathBuf::from("/tmp");
    let blocked = vec![RunningComposeContainer {
        container_name: "demo-web-dev-app-1".to_owned(),
        status: "Up 10 seconds".into(),
        ports: Vec::new(),
        project_name: Some("demo-web-dev".to_owned()),
        working_dir: Some("/tmp".to_owned()),
        service: Some("app".to_owned()),
        oneoff: false,
    }];
    let ready = vec![
        runtime_row(
            "demo-web-dev-app-1\tUp 10 seconds\t0.0.0.0:8080->80/tcp\tdemo-web-dev\t/tmp\tapp\tfalse",
        ),
        runtime_row(
            "demo-web-dev-db-1\tUp 10 seconds\t127.0.0.1:15432->5432/tcp\tdemo-web-dev\t/tmp\tdb\tfalse",
        ),
    ];
    let mut observed = Vec::new();
    let mut calls = 0;
    let mut running_rows = |_: std::time::Duration| {
        let rows = if calls == 0 {
            blocked.clone()
        } else {
            ready.clone()
        };
        calls += 1;
        Ok(rows)
    };
    let mut all_rows = |_: std::time::Duration| Ok(Vec::new());
    let mut pause = |_: std::time::Duration| {};
    let rows = wait_for_gateway_service_ports_ready_observed(
        &repo_root,
        &policy,
        std::time::Duration::from_secs(1),
        std::time::Duration::from_millis(1),
        &mut |wait| observed.push(described(wait)),
        PortPollReads {
            running_rows: &mut running_rows,
            all_rows: &mut all_rows,
            pause: &mut pause,
            stop_requested: None,
        },
    )
    .expect("published service ports become ready");
    assert_eq!(
        rows.iter()
            .map(|row| row.container_name.as_str())
            .collect::<Vec<_>>(),
        ["demo-web-dev-app-1", "demo-web-dev-db-1"]
    );
    assert_eq!(observed[0], "reading 1", "{observed:?}");
    assert!(
        observed[1].starts_with("blocked 1: "),
        "the blocked poll names its blocker: {observed:?}"
    );
    assert_eq!(observed[2], "reading 2", "{observed:?}");
    assert_eq!(
        observed.len(),
        3,
        "a ready poll reports no blocker and no diagnostic read: {observed:?}"
    );
}

/// The post-poll work is reported as its own stages, so the frame never claims
/// the container read is still running while routes are resolved and written.
#[test]
fn route_registration_reports_its_post_poll_stages() {
    with_test_home("post-poll-stages", || {
        let route_table_path = gateway_home();
        std::fs::create_dir_all(route_table_path.parent().expect("route table parent"))
            .expect("mkdir route table parent");
        let checkout = tempfile::tempdir().expect("checkout");
        let project_path = checkout.path().display().to_string();
        let mut policy = test_policy();
        policy.repo_root = PathBuf::from(&project_path);
        let rows = vec![
            runtime_row(&format!(
                "demo-web-dev-app-1\tUp 10 seconds\t0.0.0.0:8080->80/tcp\tdemo-web-dev\t{project_path}\tapp\tfalse"
            )),
            runtime_row(&format!(
                "demo-web-dev-db-1\tUp 10 seconds\t127.0.0.1:15432->5432/tcp\tdemo-web-dev\t{project_path}\tdb\tfalse"
            )),
        ];
        let mut observed = Vec::new();
        let routes = finish_gateway_route_registration(
            &policy.repo_root,
            &policy,
            None,
            &rows,
            &mut |wait| observed.push(described(wait)),
        )
        .expect("published ports register their declared routes");
        assert!(registered_gateway_routes_match_environment(
            &load_desired_routes(&route_table_path).expect("persisted routes"),
            &policy.repo_root,
            &policy.name,
            &routes,
            None,
        ));
        assert!(routes.iter().any(|route| route.domain == "clientname.test"
            && route.target.as_deref() == Some("127.0.0.1:8080")));
        assert_eq!(
            observed,
            vec![
                "resolving routes".to_owned(),
                "reconciling routes".to_owned()
            ],
            "the post-poll work names its own stages"
        );
    });
}

/// The wait reports each poll it makes: the runtime read in flight, then the
/// blocker that read returned, so a stalled or repeatedly blocked poll is
/// visible while it runs (effigy#460, Q-017).
#[test]
fn gateway_readiness_reports_each_poll_and_its_blocker() {
    let policy = test_policy();
    let repo_root = PathBuf::from("/tmp");
    let mut waits = Vec::new();
    let mut running_rows = |_: std::time::Duration| {
        // One running service that has published no port for its declared
        // gateway route yet: the poll is blocked, not complete.
        Ok(vec![RunningComposeContainer {
            container_name: "demo-web-dev-db-1".to_owned(),
            status: "Up 10 seconds".into(),
            ports: Vec::new(),
            project_name: Some("demo-web-dev".to_owned()),
            working_dir: Some("/tmp".to_owned()),
            service: Some("db".to_owned()),
            oneoff: false,
        }])
    };
    let mut all_rows = |_: std::time::Duration| Ok(Vec::new());
    let mut pause = |_: std::time::Duration| {};
    let error = wait_for_gateway_service_ports_ready_observed(
        &repo_root,
        &policy,
        std::time::Duration::from_millis(20),
        std::time::Duration::from_millis(1),
        &mut |wait| waits.push(described(wait)),
        PortPollReads {
            running_rows: &mut running_rows,
            all_rows: &mut all_rows,
            pause: &mut pause,
            stop_requested: None,
        },
    )
    .expect_err("ports that never publish are a timeout");
    assert!(matches!(
        error,
        RunnerError::GatewayRuntimeTarget {
            phase: "readiness",
            ..
        }
    ));

    assert!(
        waits.len() >= 2,
        "each poll reports a read and its answer: {waits:?}"
    );
    assert_eq!(waits[0], "reading 1", "{waits:?}");
    assert!(
        waits[1].starts_with("blocked 1: "),
        "the read's answer names what blocks it: {waits:?}"
    );
    assert_eq!(
        waits.last().map(String::as_str),
        Some("reading exited containers"),
        "the timeout diagnostic read is reported as its own wait: {waits:?}"
    );
    assert!(
        error.to_string().contains("gateway"),
        "the timeout still names the wait: {error}"
    );
}

#[test]
fn gateway_readiness_reports_a_declared_service_exit() {
    let policy = test_policy();
    let repo_root = PathBuf::from("/tmp");
    let error = wait_for_gateway_service_ports_ready_with(
        &repo_root,
        &policy,
        std::time::Duration::from_millis(5),
        std::time::Duration::from_millis(1),
        |_| Ok(Vec::new()),
        |_| {
            Ok(vec![RunningComposeContainer {
                container_name: "demo-web-dev-app-1".to_owned(),
                status: "Exited (1) 2 seconds ago".into(),
                ports: Vec::new(),
                project_name: Some("demo-web-dev".to_owned()),
                working_dir: Some("/tmp".to_owned()),
                service: Some("app".to_owned()),
                oneoff: false,
            }])
        },
        |_| {},
    )
    .expect_err("an exited declared service must fail readiness");
    assert!(matches!(
        error,
        RunnerError::GatewayRuntimeTarget {
            phase: "readiness",
            ..
        }
    ));

    let detail = error.to_string();
    assert!(detail.contains("service `app`"), "got: {detail}");
    assert!(
        detail.contains("exited with status `Exited (1)"),
        "got: {detail}"
    );
}

/// An uncertain container identity refuses before any route is written: the
/// readiness wait never returns rows the registration could resolve a target
/// from, so the domain stays unrouted (effigy#455).
#[test]
fn uncertain_container_identity_refuses_before_any_route_is_published() {
    with_test_home("uncertain-identity", || {
        let policy = test_policy();
        let route_table = gateway_home();
        let error = wait_for_gateway_service_ports_ready_with(
            Path::new("/tmp/repo"),
            &policy,
            std::time::Duration::from_millis(10),
            std::time::Duration::from_millis(1),
            |_| {
                Err(
                    "binding unavailable: full-ID/project/service/oneoff/running/checkout ownership changed or is unknown"
                        .to_owned(),
                )
            },
            |_| Ok(Vec::new()),
            |_| {},
        )
        .expect_err("an uncertain identity is never a row to route");
        let detail = error.to_string();
        assert!(
            detail.contains("ownership changed or is unknown"),
            "the refusal names the identity it could not verify: {detail}"
        );
        let table = load_desired_routes(&route_table).expect("route table");
        assert!(
            table
                .iter()
                .find(|route| route.domain == "clientname.test")
                .is_none(),
            "an uncertain identity publishes no route: {table:?}"
        );
    });
}

#[test]
fn gateway_readiness_permanent_port_failure_is_bounded_and_diagnostic() {
    let policy = test_policy();
    let repo_root = PathBuf::from("/tmp");
    let started = std::time::Instant::now();
    let error = wait_for_gateway_service_ports_ready_with(
        &repo_root,
        &policy,
        std::time::Duration::from_millis(10),
        std::time::Duration::from_millis(1),
        |_| Ok(Vec::new()),
        |_| Ok(Vec::new()),
        |_| {},
    )
    .expect_err("missing published ports must time out");
    assert!(matches!(
        error,
        RunnerError::GatewayRuntimeTarget {
            phase: "readiness",
            ..
        }
    ));
    let elapsed = started.elapsed();

    assert!(elapsed < std::time::Duration::from_millis(250));
    let detail = error.to_string();
    assert!(detail.contains("timed out after 0s"), "got: {detail}");
    assert!(
        detail.contains("has not published a host port"),
        "got: {detail}"
    );
}

#[test]
fn validates_gateway_route_against_matching_runtime_service_when_declared() {
    let mut policy = test_policy();
    policy.dns_routes[0].service = Some("app".to_owned());
    let repo_root = PathBuf::from("/tmp/repo");
    let rows = published_rows(&policy, &[(8080, 80)], None);
    let routes = resolve_gateway_routes_against_rows(&repo_root, &policy, &rows)
        .expect("routes")
        .expect("published");

    validate_gateway_routes_against_rows(&repo_root, &policy, &routes, &rows)
        .expect("matching service should validate");
    let mut wrong = routes.clone();
    wrong[0].target = Some("127.0.0.1:1".into());
    assert!(matches!(
        validate_gateway_routes_against_rows(&repo_root, &policy, &wrong, &rows),
        Err(RunnerError::GatewayRuntimeTarget { .. })
    ));
}

#[test]
fn rejects_gateway_route_when_declared_service_does_not_match_runtime_service() {
    let mut policy = test_policy();
    policy.dns_routes[0].service = Some("admin".to_owned());
    let repo_root = PathBuf::from("/tmp/repo");
    let rows = published_rows(&policy, &[(8080, 80)], None);

    assert_eq!(
        resolve_gateway_routes_against_rows(&repo_root, &policy, &rows)
            .expect("resolution is not an error"),
        None,
        "a route whose declared service published nothing keeps waiting"
    );
}

#[test]
fn rejects_gateway_route_when_runtime_does_not_publish_selected_port() {
    let policy = test_policy();
    let repo_root = PathBuf::from("/tmp/repo");
    let rows = vec![runtime_row(
        "demo-web-dev-app-1\tUp 10 seconds\t0.0.0.0:9090->80/tcp\tdemo-web-dev\t\tapp\tfalse",
    )];
    let routes = resolve_gateway_routes_against_rows(&repo_root, &policy, &rows)
        .expect("routes")
        .expect("published");

    assert_eq!(
        routes[0].target.as_deref(),
        Some("127.0.0.1:9090"),
        "the route follows the port the container actually publishes"
    );
    validate_gateway_routes_against_rows(&repo_root, &policy, &routes, &rows)
        .expect("the published port validates");
}

#[test]
fn parse_published_host_port_supports_ipv6_and_ipv4_bindings() {
    assert_eq!(
        parse_published_host_port_range("0.0.0.0:8080->80/tcp").expect("ipv4 host port"),
        (8080, 8080)
    );
    assert_eq!(
        parse_published_host_port_range(":::8080->80/tcp").expect("ipv6 host port"),
        (8080, 8080)
    );
    assert_eq!(
        parse_published_host_port_range("0.0.0.0:41001-41003->41001-41003/tcp")
            .expect("host port range"),
        (41001, 41003)
    );
}

#[test]
fn listener_command_runtime_detection_is_narrow() {
    assert!(listener_command_looks_runtime_managed("docker-proxy"));
    assert!(listener_command_looks_runtime_managed("colima"));
    assert!(!listener_command_looks_runtime_managed("Python"));
}

#[test]
fn colima_ssh_mux_listener_is_runtime_managed_but_a_plain_ssh_forward_is_not() {
    // The full command line macOS reports for Colima/Lima's own ControlMaster:
    // OpenSSH's setproctitle rewrites argv[0] to this title. Before the kernel
    // read, a sandboxed run could only fall back to lsof's short `ssh` column
    // and refused the container's own port forwarder as an unrelated listener.
    assert!(listener_command_looks_runtime_managed(
        "ssh: /Users/tom/.colima/_lima/colima-effigy/ssh.sock [mux]"
    ));
    // Neither the short name nor an unrelated forward carries a runtime marker.
    assert!(!listener_command_looks_runtime_managed("ssh"));
    assert!(!listener_command_looks_runtime_managed(
        "ssh -N -L 49178:127.0.0.1:80 user@host"
    ));
}

#[test]
fn parse_runtime_port_binding_range_tracks_host_and_container_ports() {
    assert_eq!(
        parse_runtime_port_binding_range("0.0.0.0:41001->80/tcp").expect("binding"),
        ((41001, 41001), (80, 80))
    );
    assert_eq!(
        parse_runtime_port_binding_range("0.0.0.0:41001-41003->80-82/tcp").expect("binding range"),
        ((41001, 41003), (80, 82))
    );
}

#[test]
fn parse_runtime_port_binding_range_uses_typed_route_shape_error() {
    let error = parse_runtime_port_binding_range("invalid-binding")
        .expect_err("invalid binding should fail");
    match error {
        RunnerError::GatewayRouteShape { phase, detail } => {
            assert_eq!(phase, "validation");
            assert!(
                detail.contains("published-port"),
                "unexpected detail: {detail}"
            );
        }
        other => panic!("unexpected error variant: {other}"),
    }
}

#[test]
fn parse_target_host_port_uses_typed_route_shape_error() {
    let error = parse_target_host_port("127.0.0.1:not-a-port")
        .expect_err("invalid target host port should fail");
    match error {
        RunnerError::GatewayRouteShape { phase, detail } => {
            assert_eq!(phase, "validation");
            assert!(detail.contains("does not end in a valid host port"));
        }
        other => panic!("unexpected error variant: {other}"),
    }
}

/// A real checkout with the worktree metadata the route scope token reads.
fn checkout_dir(root: &Path, name: &str) -> PathBuf {
    let checkout = root.join(name);
    let private = root.join("primary/.git/worktrees").join(name);
    std::fs::create_dir_all(&checkout).expect("checkout");
    std::fs::create_dir_all(&private).expect("private worktree state");
    std::fs::write(
        checkout.join(".git"),
        format!("gitdir: {}\n", private.display()),
    )
    .expect("git link");
    std::fs::write(private.join("commondir"), "../..\n").expect("commondir");
    checkout
}

fn alias_route(
    domain: &str,
    address: std::net::Ipv4Addr,
    port: u16,
    target: &str,
) -> RegisteredGatewayRoute {
    RegisteredGatewayRoute {
        domain: domain.to_owned(),
        target: None,
        dns_ip: Some(address),
        tcp_port: Some(port),
        tcp_target: Some(target.to_owned()),
        tls: false,
        tls_exposure: None,
        service: Some("db".to_owned()),
        external_target: false,
    }
}

#[test]
fn a_new_checkout_takes_the_lowest_address_no_live_route_references() {
    with_test_home("loopback-live-sibling", || {
        let root = tempfile::tempdir().expect("fixture");
        let sibling = checkout_dir(root.path(), "sibling");
        let newcomer = checkout_dir(root.path(), "newcomer");
        let table_path = gateway_home();

        // A live checkout's routes already answer for 127.1.0.1 and
        // 127.1.0.2, exactly as a parallel environment leaves the table.
        let routes = [
            ("postgres.sibling.test", 1, 5432, "127.0.0.1:5432"),
            ("mysql.sibling.test", 2, 3306, "127.0.0.1:3306"),
        ]
        .map(|(domain, ip, port, target)| DesiredRoute {
            dns_ip: Some(std::net::Ipv4Addr::new(127, 1, 0, ip)),
            tcp_port: Some(port),
            tcp_target: Some(target.to_owned()),
            ..DesiredRoute::new(domain, &sibling.to_string_lossy(), "container")
        });
        upsert_desired_routes(&table_path, &routes).expect("the sibling's routes are on record");

        let address = checkout_loopback_ip(&newcomer, true)
            .expect("resolve")
            .expect("an address");
        assert_ne!(address, std::net::Ipv4Addr::new(127, 1, 0, 2));
        assert_eq!(address, std::net::Ipv4Addr::new(127, 1, 0, 3));

        // The newcomer's `up` succeeds: no conflicting endpoint owners, and the
        // address it took is the one recorded on its own routes.
        reconcile_gateway_routes(
            &table_path,
            &newcomer,
            &test_policy(),
            &mut [alias_route(
                "postgres.newcomer.test",
                address,
                5432,
                "127.0.0.1:5432",
            )],
        )
        .expect("the newcomer registers its alias route");
        let table = load_desired_routes(&table_path).expect("routes");
        assert_eq!(
            table
                .iter()
                .find(|route| route.domain == "postgres.newcomer.test")
                .and_then(|route| route.dns_ip),
            Some(address)
        );
        assert_eq!(
            table
                .iter()
                .find(|route| route.domain == "postgres.sibling.test")
                .and_then(|route| route.dns_ip),
            Some(std::net::Ipv4Addr::new(127, 1, 0, 1)),
            "the live sibling keeps its address"
        );
        assert_eq!(
            table
                .iter()
                .find(|route| route.domain == "mysql.sibling.test")
                .and_then(|route| route.dns_ip),
            Some(std::net::Ipv4Addr::new(127, 1, 0, 2)),
            "the live sibling keeps its address"
        );
    });
}

#[test]
fn a_registered_alias_route_is_where_the_next_up_reads_it() {
    with_test_home("loopback-route-record", || {
        let root = tempfile::tempdir().expect("fixture");
        let checkout = checkout_dir(root.path(), "checkout");
        let table_path = gateway_home();
        let address = checkout_loopback_ip(&checkout, true)
            .expect("resolve")
            .expect("an address");
        reconcile_gateway_routes(
            &table_path,
            &checkout,
            &test_policy(),
            &mut [alias_route(
                "postgres.app.test",
                address,
                5432,
                "127.0.0.1:5432",
            )],
        )
        .expect("register the alias route");

        assert_eq!(
            checkout_loopback_ip(&checkout, false)
                .expect("read")
                .expect("the recorded address"),
            address
        );
        assert_eq!(
            checkout_loopback_ip(&checkout, true).expect("reallocate"),
            Some(address)
        );

        // Removing the routes frees the address for the next checkout, with no
        // separate release step.
        deregister_routes_sync(
            &active_paths(None).unwrap(),
            &table_path,
            &checkout.to_string_lossy(),
            &["postgres.app.test".to_owned()],
        )
        .expect("down removes the route");
        assert_eq!(checkout_loopback_ip(&checkout, false).expect("read"), None);
        assert_eq!(
            checkout_loopback_ip(&checkout, true).expect("reclaim"),
            Some(address)
        );
    });
}

#[test]
fn runtime_host_port_for_service_alias_uses_typed_runtime_target_error_for_missing_alias() {
    let policy = test_policy();
    let repo_root = PathBuf::from("/tmp/repo");
    let rows = Vec::new();

    let error = runtime_host_port_for_service_alias(&repo_root, &policy, &rows, "cache")
        .expect_err("missing service alias should fail");
    match error {
        RunnerError::GatewayRuntimeTarget { phase, detail } => {
            assert_eq!(phase, "validation");
            assert!(detail.contains("has no declared service alias for service `cache`"));
        }
        other => panic!("unexpected error variant: {other}"),
    }
}

#[test]
fn resolves_dns_only_service_alias_routes_on_project_loopback_ip() {
    with_test_home("service-alias-loopback", || {
        let policy = test_policy();
        let repo_root = PathBuf::from("/tmp/repo");

        let routes = resolve_gateway_service_alias_routes(&repo_root, &policy, true, None)
            .expect("service alias routes");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].domain, "postgres.clientname.test");
        assert_eq!(routes[0].target, None);
        assert_eq!(
            routes[0].dns_ip,
            Some(std::net::Ipv4Addr::new(127, 1, 0, 1))
        );
    });
}

#[test]
fn expected_alias_route_counts_drop_domains_shadowed_by_explicit_dns_routes() {
    let mut policy = test_policy();
    policy.shared_services = vec![shared_service(
        "postgres",
        "postgres",
        "shared-postgres-dev",
        5432,
        5432,
    )];
    assert_eq!(expected_project_alias_route_count(&policy), 1);
    assert_eq!(expected_shared_service_alias_route_count(&policy, &[]), 1);
    policy
        .dns_routes
        .push(effigy_containers::EffectiveDnsRoute {
            domain: "postgres.clientname.test".to_owned(),
            declared_domain: "postgres.clientname.test".to_owned(),
            tls: false,
            port: Some(9001),
            service: Some("dbadmin".to_owned()),
            target_host: None,
        });

    let project_routes =
        resolve_gateway_service_alias_routes(Path::new("/tmp/repo"), &policy, true, None)
            .expect("project routes");

    assert_eq!(expected_project_alias_route_count(&policy), 0);
    assert_eq!(
        expected_shared_service_alias_route_count(&policy, &project_routes),
        0
    );
}

#[test]
fn explicit_dns_routes_win_over_derived_service_alias_domains() {
    with_test_home("service-alias-explicit", || {
        let mut policy = test_policy();
        policy
            .dns_routes
            .push(effigy_containers::EffectiveDnsRoute {
                domain: "postgres.clientname.test".to_owned(),
                declared_domain: "postgres.clientname.test".to_owned(),
                tls: false,
                port: Some(9001),
                service: Some("dbadmin".to_owned()),
                target_host: None,
            });

        let routes =
            resolve_gateway_service_alias_routes(Path::new("/tmp/repo"), &policy, true, None)
                .expect("service alias routes");
        assert!(routes.is_empty());
        policy.dns_routes.pop();
        let unshadowed =
            resolve_gateway_service_alias_routes(Path::new("/tmp/repo"), &policy, true, None)
                .expect("unshadowed alias");
        assert_eq!(unshadowed.len(), 1);
        assert_eq!(unshadowed[0].domain, "postgres.clientname.test");
    });
}

#[test]
fn shared_service_aliases_reuse_one_loopback_ip_across_project_domains() {
    with_test_home("shared-service-alias-reuse", || {
        let repo_root = PathBuf::from("/tmp/repo");

        let mut first = test_policy();
        first.dns_domain = Some("app1.test".to_owned());
        first.dns_routes = vec![dns_route("app1.test")];
        first.service_aliases.clear();
        first.shared_services = vec![shared_service(
            "postgres",
            "postgres",
            "shared-postgres-dev",
            5432,
            5432,
        )];
        let first_project_routes =
            resolve_gateway_service_alias_routes(&repo_root, &first, true, None)
                .expect("project routes");
        let first_routes = resolve_gateway_shared_service_alias_routes(
            &repo_root,
            &first,
            true,
            &first_project_routes,
        )
        .expect("shared routes");

        let mut second = test_policy();
        second.dns_domain = Some("app2.test".to_owned());
        second.dns_routes = vec![dns_route("app2.test")];
        second.project_name = "demo-api-dev".to_owned();
        second.service_aliases.clear();
        second.shared_services = vec![shared_service(
            "postgres",
            "postgres",
            "shared-postgres-dev",
            15432,
            5432,
        )];
        let second_project_routes =
            resolve_gateway_service_alias_routes(&repo_root, &second, true, None)
                .expect("project routes");
        let second_routes = resolve_gateway_shared_service_alias_routes(
            &repo_root,
            &second,
            true,
            &second_project_routes,
        )
        .expect("shared routes");

        assert_eq!(first_routes.len(), 1);
        assert_eq!(second_routes.len(), 1);
        assert_eq!(first_routes[0].domain, "postgres.app1.test");
        assert_eq!(second_routes[0].domain, "postgres.app2.test");
        assert_eq!(first_routes[0].target, None);
        assert_eq!(second_routes[0].target, None);
        assert_eq!(first_routes[0].dns_ip, second_routes[0].dns_ip);
        assert_eq!(
            first_routes[0].dns_ip,
            Some(std::net::Ipv4Addr::new(127, 1, 0, 1))
        );
    });
}

#[test]
fn service_aliases_keep_full_multi_label_project_domain() {
    with_test_home("service-alias-multi-label-domain", || {
        let mut policy = test_policy();
        policy.dns_domain = Some("contact-patch.legacy.test".to_owned());
        policy.dns_routes = vec![dns_route("contact-patch.legacy.test")];

        let routes =
            resolve_gateway_service_alias_routes(Path::new("/tmp/repo"), &policy, true, None)
                .expect("service alias routes");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].domain, "postgres.contact-patch.legacy.test");
    });
}

#[test]
fn explicit_dns_routes_win_over_derived_shared_service_alias_domains() {
    with_test_home("shared-service-alias-explicit", || {
        let mut policy = test_policy();
        policy.service_aliases.clear();
        policy.shared_services = vec![shared_service(
            "postgres",
            "postgres",
            "shared-postgres-dev",
            5432,
            5432,
        )];
        policy
            .dns_routes
            .push(effigy_containers::EffectiveDnsRoute {
                domain: "postgres.clientname.test".to_owned(),
                declared_domain: "postgres.clientname.test".to_owned(),
                tls: false,
                port: Some(9001),
                service: Some("dbadmin".to_owned()),
                target_host: None,
            });

        let project_routes =
            resolve_gateway_service_alias_routes(Path::new("/tmp/repo"), &policy, true, None)
                .expect("project routes");
        let routes = resolve_gateway_shared_service_alias_routes(
            Path::new("/tmp/repo"),
            &policy,
            true,
            &project_routes,
        )
        .expect("shared routes");
        assert!(routes.is_empty());
        policy.dns_routes.pop();
        let unshadowed =
            resolve_gateway_shared_service_alias_routes(Path::new("/tmp/repo"), &policy, true, &[])
                .expect("unshadowed alias");
        assert_eq!(unshadowed.len(), 1);
        assert_eq!(unshadowed[0].domain, "postgres.clientname.test");
    });
}

#[test]
fn deregister_gateway_routes_removes_owned_service_aliases() {
    with_test_home("deregister-service-alias-domains", || {
        let mut policy = test_policy();
        policy.shared_services = vec![shared_service(
            "cache",
            "memcached",
            "shared-mail-dev",
            2525,
            2525,
        )];
        let route_table_path = gateway_home();
        let checkout = tempfile::tempdir().expect("checkout");
        let project_path = checkout.path().display().to_string();
        policy.repo_root = PathBuf::from(&project_path);
        std::fs::create_dir_all(route_table_path.parent().expect("route table parent"))
            .expect("mkdir route table parent");
        upsert_desired_routes(
            &route_table_path,
            &[mark_owned(
                DesiredRoute {
                    target: Some("127.0.0.1:8080".to_owned()),
                    tls: true,
                    ..DesiredRoute::new("clientname.test", &project_path, "container")
                },
                &policy.name,
            )],
        )
        .expect("seed http route");
        for (domain, tcp_port, target_port) in [
            ("postgres.clientname.test", 5432, "127.0.0.1:15432"),
            ("memcached.clientname.test", 2525, "127.0.0.1:2525"),
        ] {
            upsert_desired_routes(
                &route_table_path,
                &[mark_owned(
                    DesiredRoute {
                        target: None,
                        dns_ip: Some(std::net::Ipv4Addr::new(127, 1, 0, 1)),
                        tcp_port: Some(tcp_port),
                        tcp_target: Some(target_port.to_owned()),
                        ..DesiredRoute::new(domain, &project_path, "container")
                    },
                    &policy.name,
                )],
            )
            .expect("seed route");
        }

        let removed = deregister_gateway_routes_for_container(&policy).expect("deregister routes");
        let table = load_desired_routes(&route_table_path).expect("load route table");

        assert!(table
            .iter()
            .find(|route| route.domain == "postgres.clientname.test")
            .is_none());
        assert!(table
            .iter()
            .find(|route| route.domain == "memcached.clientname.test")
            .is_none());
        assert!(removed.contains(&"postgres.clientname.test".to_owned()));
        assert!(removed.contains(&"memcached.clientname.test".to_owned()));
    });
}

#[test]
fn foreign_teardown_preserves_tls_material_and_tcp_alias() {
    with_test_home("foreign-teardown-tls-tcp", || {
        let root = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for name in ["one", "two"] {
            let checkout = root.path().join(name);
            let private = root.path().join("primary/.git/worktrees").join(name);
            std::fs::create_dir_all(&checkout).unwrap();
            std::fs::create_dir_all(&private).unwrap();
            std::fs::write(
                checkout.join(".git"),
                format!("gitdir: {}\n", private.display()),
            )
            .unwrap();
            std::fs::write(private.join("commondir"), "../..\n").unwrap();
            paths.push(checkout);
        }
        let route_table_path = gateway_home();
        for (domain, tls, tcp_port) in [
            ("clientname.test", true, None),
            ("postgres.clientname.test", false, Some(5432)),
        ] {
            upsert_desired_routes(
                &route_table_path,
                &[mark_owned(
                    DesiredRoute {
                        target: (!domain.starts_with("postgres"))
                            .then(|| "127.0.0.1:8100".to_owned()),
                        dns_ip: tcp_port.map(|_| std::net::Ipv4Addr::new(127, 1, 0, 1)),
                        tcp_port,
                        tcp_target: tcp_port.map(|_| "127.0.0.1:8132".to_owned()),
                        tls,
                        ..DesiredRoute::new(domain, &paths[0].to_string_lossy(), "container")
                    },
                    &test_policy().name,
                )],
            )
            .unwrap();
        }
        let certs = gateway_home().join("certs");
        std::fs::create_dir_all(&certs).unwrap();
        let cert = certs.join("clientname.test.pem");
        let key = certs.join("clientname.test-key.pem");
        std::fs::write(&cert, "cert").unwrap();
        std::fs::write(&key, "key").unwrap();

        let mut policy = test_policy();
        policy.repo_root = paths[1].clone();
        assert!(deregister_gateway_routes_for_container(&policy)
            .unwrap()
            .is_empty());
        let table = load_desired_routes(&route_table_path).unwrap();
        assert_eq!(table.len(), 2);
        assert!(cert.exists() && key.exists());

        policy.repo_root = paths[0].clone();
        let removed = deregister_gateway_routes_for_container(&policy).unwrap();
        assert_eq!(removed.len(), 2);
        assert!(load_desired_routes(&route_table_path).unwrap().is_empty());
        assert!(
            cert.exists() && key.exists(),
            "a certificate is a cache keyed by domain and survives withdrawal"
        );
    });
}

#[test]
fn container_down_preserves_the_listener_successor_and_the_next_up_can_take_the_domain() {
    with_test_home("container-down-after-handover", || {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("primary");
        std::fs::create_dir_all(&checkout).unwrap();
        let table_path = gateway_home();
        let route = |domain: &str| RegisteredGatewayRoute {
            domain: domain.to_owned(),
            target: Some("127.0.0.1:8100".to_owned()),
            dns_ip: None,
            tcp_port: None,
            tcp_target: None,
            tls: false,
            tls_exposure: None,
            service: Some("web".to_owned()),
            external_target: false,
        };
        let mut policy = test_policy();
        policy.repo_root = checkout.clone();

        // The container publishes `clientname.test`, then hybrid mode hands the
        // route to a managed listener while the container keeps running.
        reconcile_gateway_routes(
            &table_path,
            &checkout,
            &policy,
            &mut [route("clientname.test")],
        )
        .unwrap();
        let owner = ManagedListenerRouteOwner {
            owner: "main|web|test|app".to_owned(),
            runtime_generation: "runtime-1".to_owned(),
            generation: "child-1".to_owned(),
            address: "127.0.0.1:43123".to_owned(),
            route_tls: false,
        };
        // Seed a previously committed generation; this test exercises teardown.
        let managed = DesiredRoute {
            managed_listener: Some(serde_json::json!(owner)),
            ..DesiredRoute::http(
                "clientname.test",
                &owner.address,
                &checkout.to_string_lossy(),
                "task",
            )
        };
        upsert_desired_routes(&table_path, &[managed])
            .expect("previously committed successor fixture");

        assert!(deregister_gateway_routes_for_container(&policy)
            .unwrap()
            .is_empty());
        assert_eq!(
            lookup_route(
                &load_desired_routes(&table_path).unwrap(),
                "clientname.test"
            )
            .and_then(DesiredRoute::listener_owner),
            Some(owner),
            "stopping the previous environment preserves the listener successor",
        );

        // Starting the container again takes the domain at once.
        reconcile_gateway_routes(
            &table_path,
            &checkout,
            &policy,
            &mut [route("clientname.test")],
        )
        .unwrap();
        let back = load_desired_routes(&table_path).unwrap();
        let restored = back
            .iter()
            .find(|route| route.domain == "clientname.test")
            .unwrap();
        assert_eq!(restored.source, "container");
        assert!(restored.managed_listener.is_none());
    });
}

#[test]
fn two_live_worktrees_cannot_register_one_fixed_domain() {
    with_test_home("live-sibling-fixed-domain", || {
        let root = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for name in ["one", "two"] {
            let checkout = root.path().join(name);
            let private = root.path().join("primary/.git/worktrees").join(name);
            std::fs::create_dir_all(&checkout).unwrap();
            std::fs::create_dir_all(&private).unwrap();
            std::fs::write(
                checkout.join(".git"),
                format!("gitdir: {}\n", private.display()),
            )
            .unwrap();
            std::fs::write(private.join("commondir"), "../..\n").unwrap();
            paths.push(checkout);
        }
        let table_path = gateway_home();
        // The first checkout still serves the domain, so its claim is live.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live = listener.local_addr().unwrap().to_string();
        let route = |domain: &str| RegisteredGatewayRoute {
            domain: domain.to_owned(),
            target: Some(live.clone()),
            dns_ip: None,
            tcp_port: None,
            tcp_target: None,
            tls: false,
            tls_exposure: None,
            service: Some("web".to_owned()),
            external_target: false,
        };
        reconcile_gateway_routes(
            &table_path,
            &paths[0],
            &test_policy(),
            &mut [route("app.test")],
        )
        .unwrap();
        let error = reconcile_gateway_routes(
            &table_path,
            &paths[1],
            &test_policy(),
            &mut [route("app.test")],
        )
        .expect_err("live sibling domain must remain owned");
        assert!(error.to_string().contains("app.test"));
        assert!(
            error
                .to_string()
                .contains(paths[0].to_string_lossy().as_ref()),
            "the refusal names the owning checkout: {error}"
        );
        let other_target = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut different_target = route("app.test");
        different_target.target = Some(other_target.local_addr().unwrap().to_string());
        let error = reconcile_gateway_routes(
            &table_path,
            &paths[1],
            &test_policy(),
            &mut [different_target],
        )
        .expect_err("a different target cannot adopt a live sibling domain");
        assert!(error
            .to_string()
            .contains(paths[0].to_string_lossy().as_ref()));
        let first = load_desired_routes(&table_path).unwrap();
        assert_eq!(
            first
                .iter()
                .find(|route| route.domain == "app.test")
                .unwrap()
                .project,
            paths[0].display().to_string()
        );
        reconcile_gateway_routes(
            &table_path,
            &paths[1],
            &test_policy(),
            &mut [route("app-wsecond.test")],
        )
        .unwrap();
        let both = load_desired_routes(&table_path).unwrap();
        assert_eq!(
            both.iter()
                .find(|route| route.domain == "app.test")
                .unwrap()
                .project,
            paths[0].display().to_string()
        );
        assert_eq!(
            both.iter()
                .find(|route| route.domain == "app-wsecond.test")
                .unwrap()
                .project,
            paths[1].display().to_string()
        );
    });
}

#[test]
fn stale_tcp_alias_can_be_reclaimed_without_live_listener_takeover() {
    with_test_home("stale-tcp-alias", || {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("worker");
        let private = root.path().join("primary/.git/worktrees/worker");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(
            checkout.join(".git"),
            format!("gitdir: {}\n", private.display()),
        )
        .unwrap();
        std::fs::write(private.join("commondir"), "../..\n").unwrap();
        let path = gateway_home();
        upsert_desired_routes(
            &path,
            &[DesiredRoute {
                target: None,
                dns_ip: Some(std::net::Ipv4Addr::new(127, 1, 0, 1)),
                tcp_port: Some(5432),
                tcp_target: Some("127.0.0.1:8132".to_owned()),
                tls: true,
                ..DesiredRoute::new(
                    "postgres.example.test",
                    &checkout.to_string_lossy(),
                    "container",
                )
            }],
        )
        .unwrap();
        let certs = gateway_home().join("certs");
        std::fs::create_dir_all(&certs).unwrap();
        let cert = certs.join("postgres.example.test.pem");
        let key = certs.join("postgres.example.test-key.pem");
        std::fs::write(&cert, "cert").unwrap();
        std::fs::write(&key, "key").unwrap();
        std::fs::remove_dir_all(&private).unwrap();
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(private.join("commondir"), "../..\n").unwrap();
        reconcile_gateway_routes(
            &path,
            &checkout,
            &test_policy(),
            &mut [RegisteredGatewayRoute {
                domain: "postgres.example.test".to_owned(),
                target: None,
                dns_ip: Some(std::net::Ipv4Addr::new(127, 1, 0, 1)),
                tcp_port: Some(5432),
                tcp_target: Some("127.0.0.1:8232".to_owned()),
                tls: false,
                tls_exposure: None,
                service: Some("db".to_owned()),
                external_target: false,
            }],
        )
        .unwrap();
        let current = load_desired_routes(&path)
            .unwrap()
            .iter()
            .find(|route| route.domain == "postgres.example.test")
            .unwrap()
            .clone();
        assert_eq!(current.tcp_target.as_deref(), Some("127.0.0.1:8232"));
        assert!(
            cert.exists() && key.exists(),
            "a certificate is a cache keyed by domain and outlives its route"
        );
    });
}

#[test]
fn sibling_tcp_aliases_share_an_address_until_their_bindings_conflict() {
    with_test_home("sibling-alias-bindings", || {
        let checkout = tempfile::tempdir().expect("checkout");
        let home = gateway_home();
        let mut first = test_policy();
        first.repo_root = checkout.path().to_owned();
        let mut second = first.clone();
        second.name = "sibling".to_owned();
        let address = std::net::Ipv4Addr::new(127, 1, 0, 1);
        let mut first_alias = alias_route("first.test", address, 5432, "127.0.0.1:15432");
        let compatible = alias_route("compatible.test", address, 6379, "127.0.0.1:16379");
        let conflicting = alias_route("conflicting.test", address, 5432, "127.0.0.1:25432");
        reconcile_gateway_routes(
            &home,
            checkout.path(),
            &first,
            std::slice::from_mut(&mut first_alias),
        )
        .expect("first owner");
        let mut aliases = [compatible, conflicting];
        reconcile_gateway_routes(&home, checkout.path(), &second, &mut aliases)
            .expect("both sibling bindings fit the checkout");
        assert_eq!(aliases[0].dns_ip, first_alias.dns_ip);
        assert_ne!(aliases[1].dns_ip, first_alias.dns_ip);
        let sibling_address = aliases[1].dns_ip;
        deregister_gateway_routes_for_container(&first).expect("remove first owner");
        reconcile_gateway_routes(&home, checkout.path(), &second, &mut aliases)
            .expect("keep the sibling's addresses on re-up");
        assert_eq!(aliases[0].dns_ip, Some(address));
        assert_eq!(aliases[1].dns_ip, sibling_address);
        deregister_gateway_routes_for_container(&second).expect("remove last owner");
        assert!(load_desired_routes(&home).unwrap().is_empty());
    });
}

#[test]
fn runtime_not_running_errors_degrade_gateway_probe_to_not_ready() {
    let colima_stopped = ContainerExecError::Failure {
        command: "colima nerdctl ps".to_owned(),
        code: Some(1),
        stdout: String::new(),
        stderr: "time=\"2026-05-21T07:27:30+01:00\" level=fatal msg=\"colima [profile=effigy] is not running\""
            .to_owned(),
    };
    let docker_stopped = ContainerExecError::Failure {
        command: "docker ps".to_owned(),
        code: Some(1),
        stdout: String::new(),
        stderr: "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?"
            .to_owned(),
    };

    assert!(exec_error_means_runtime_not_running(&colima_stopped));
    assert!(exec_error_means_runtime_not_running(&docker_stopped));
}

#[test]
fn two_checkouts_with_one_project_name_get_two_addresses() {
    with_test_home("loopback-distinct-repos-same-project-name", || {
        let fixture = tempfile::tempdir().expect("fixture");
        let first_repo = checkout_dir(fixture.path(), "acowtancy-new");
        let second_repo = checkout_dir(fixture.path(), "acowtancy-legacy");
        let table_path = gateway_home();

        let first = checkout_loopback_ip(&first_repo, true)
            .expect("allocate first")
            .expect("first alias");
        reconcile_gateway_routes(
            &table_path,
            &first_repo,
            &test_policy(),
            &mut [alias_route(
                "postgres.new.test",
                first,
                5432,
                "127.0.0.1:5432",
            )],
        )
        .expect("first checkout registers");
        let second = checkout_loopback_ip(&second_repo, true)
            .expect("allocate second")
            .expect("second alias");

        assert_ne!(first, second, "one address per checkout path");
    });
}

#[test]
fn service_alias_claims_use_the_inferred_apex_not_the_front_route() {
    let mut policy = test_policy();
    policy.dns_domain = Some("s3.acme.test".to_owned());
    policy.dns_routes = vec![
        effigy_containers::EffectiveDnsRoute {
            domain: "s3.acme.test".to_owned(),
            declared_domain: "s3.acme.test".to_owned(),
            tls: true,
            port: None,
            service: None,
            target_host: None,
        },
        effigy_containers::EffectiveDnsRoute {
            domain: "admin.acme.test".to_owned(),
            declared_domain: "admin.acme.test".to_owned(),
            tls: true,
            port: None,
            service: None,
            target_host: None,
        },
        effigy_containers::EffectiveDnsRoute {
            domain: "acme.test".to_owned(),
            declared_domain: "acme.test".to_owned(),
            tls: true,
            port: None,
            service: None,
            target_host: None,
        },
    ];

    for declared in [false, true] {
        if declared {
            policy.dns_base_domain = Some("acme.test".into());
            policy.dns_routes.truncate(1);
        }
        let claims = declared_route_claims(&policy);
        assert!(
            claims
                .iter()
                .any(|claim| claim.domain == "postgres.acme.test"),
            "the alias claim uses the shallowest route host: {claims:?}"
        );
        assert!(
            !claims
                .iter()
                .any(|claim| claim.domain == "postgres.s3.acme.test"),
            "the front route is not the apex: {claims:?}"
        );
    }
}

#[test]
fn container_gateway_readiness_reuses_a_running_host() {
    let root = gateway_state("gu");
    let _home = set_test_gateway_home(root.path());
    let policy = test_policy();
    let host = RunningHost::spawn(root.path());
    host.wait_until_ready();
    ensure_gateway_running_for_container(&policy).expect("reuse the running gateway");
}

// The handoff preflight must allow dev to start an absent or stopped stack,
// including the workspace service's Zest route on an ephemeral host port.
#[test]
fn dev_handoff_gateway_readiness_for_absent_stopped_and_registered_stacks() {
    let root = gateway_state("gh");
    let _home = set_test_gateway_home(root.path());
    let host = RunningHost::spawn(root.path());
    host.wait_until_ready();
    {
        let checkout = tempfile::tempdir().expect("checkout");
        let mut policy = test_policy();
        policy.repo_root = checkout.path().to_owned();
        policy.service_aliases.clear();
        policy.dns_routes[0].service = Some(policy.primary_service.clone());
        policy.dns_routes[0].port = Some(80);
        let mut zest = dns_route("zest.clientname.test");
        zest.service = Some(policy.primary_service.clone());
        zest.port = Some(3769);
        policy.dns_routes.push(zest);
        let repo = checkout.path();
        let rows = published_rows(&policy, &[(41001, 80), (41002, 3769)], None);
        assert!(!gateway_routes_registered_against_rows(repo, &policy, &[]).unwrap());
        let mut stopped = rows.clone();
        stopped[0].status = "Exited (0) 2 days ago".into();
        assert!(!gateway_routes_registered_against_rows(repo, &policy, &stopped).unwrap());
        assert!(!gateway_routes_registered_against_rows(repo, &policy, &rows).unwrap());
        finish_gateway_route_registration(repo, &policy, None, &rows, &mut |_| {})
            .expect("register running workspace and Zest routes");
        assert!(gateway_routes_registered_against_rows(repo, &policy, &rows).unwrap());
        // Matching registered routes must not make a stopped stack ready.
        assert!(!gateway_routes_registered_against_rows(repo, &policy, &stopped).unwrap());
        assert_eq!(
            resolve_gateway_routes_against_rows(repo, &policy, &stopped).unwrap(),
            None,
            "stopped rows cannot supply the registered route targets"
        );

        let mut starting = rows.clone();
        starting[0].status = "Up 10 seconds (health: starting)".into();
        let routes = resolve_gateway_routes_against_rows(repo, &policy, &starting)
            .expect("health-starting resolution")
            .expect("running ports remain published while health starts");
        assert_eq!(routes[0].target.as_deref(), Some("127.0.0.1:41001"));
        assert_eq!(routes[1].target.as_deref(), Some("127.0.0.1:41002"));
        assert_eq!(
            gateway_routes_readiness_detail(repo, &policy, &starting).unwrap(),
            None
        );
        assert!(gateway_routes_registered_against_rows(repo, &policy, &starting).unwrap());
    }
}

#[test]
fn dev_handoff_and_registration_refuse_running_route_without_published_port() {
    let checkout = tempfile::tempdir().expect("checkout");
    let mut policy = test_policy();
    policy.repo_root = checkout.path().to_owned();
    policy.service_aliases.clear();
    let mut zest = dns_route("zest.clientname.test");
    zest.service = Some(policy.primary_service.clone());
    zest.port = Some(3769);
    policy.dns_routes = vec![zest];
    let mut rows = published_rows(&policy, &[], None);
    rows[0].status = "Up 10 seconds (health: starting)".into();
    let handoff = gateway_routes_registered_against_rows(checkout.path(), &policy, &rows)
        .expect_err("running service has no published route port");
    let registration =
        finish_gateway_route_registration(checkout.path(), &policy, None, &rows, &mut |_| {})
            .expect_err("registration must refuse too");
    for error in [handoff, registration] {
        let message = error.to_string();
        for expected in [
            "zest.clientname.test",
            "service `app`",
            "selected port 3769",
            "no host port",
        ] {
            assert!(message.contains(expected), "{message}");
        }
    }
}

#[test]
fn tls_exposure_comes_from_the_live_route_matching_the_desired_owner_and_target() {
    let root = gateway_state("gt");
    let _home = set_test_gateway_home(root.path());
    let checkout = tempfile::tempdir().unwrap();
    let desired = DesiredRoute {
        tls: true,
        ..DesiredRoute::http(
            "app.test",
            "127.0.0.1:8080",
            &checkout.path().to_string_lossy(),
            "container",
        )
    };
    assert_eq!(
        tls_route_exposure(&desired, None),
        TlsRouteExposure::Unverified
    );
    let host = RunningHost::spawn(root.path());
    host.wait_until_ready();
    let paths = active_paths(None).unwrap();
    let empty = list_routes_sync(&paths).unwrap().unwrap();
    assert_eq!(
        tls_route_exposure(&desired, Some(&empty)),
        TlsRouteExposure::Pending
    );
    let live = crate::runner::gateway_client::register_routes_sync(
        &paths,
        root.path(),
        std::slice::from_ref(&desired),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        tls_route_exposure(&desired, Some(&live)),
        TlsRouteExposure::Verified
    );
    let changed = DesiredRoute {
        target: Some("127.0.0.1:9090".to_owned()),
        ..desired
    };
    assert_eq!(
        tls_route_exposure(&changed, Some(&live)),
        TlsRouteExposure::Pending
    );
}

#[test]
fn sibling_environment_reconciliation_preserves_existing_routes() {
    with_test_home("sibling-environment-reconcile", || {
        let checkout = tempfile::tempdir().expect("checkout");
        let path = gateway_home();
        let mut first = test_policy();
        first.repo_root = checkout.path().to_owned();
        first.dns_routes = vec![dns_route("web.test")];
        let mut second = first.clone();
        second.name = "test-db".to_owned();
        second.dns_routes = vec![dns_route("db.test")];

        for policy in [&first, &second] {
            let rows = published_rows(policy, &[(8080, 80)], None);
            let mut routes = resolve_gateway_routes_against_rows(checkout.path(), policy, &rows)
                .expect("resolve routes")
                .expect("published routes");
            reconcile_gateway_routes(&path, checkout.path(), policy, &mut routes)
                .expect("register");
        }
        let table = load_desired_routes(&path).expect("route table");
        assert!(
            lookup_route(&table, "web.test").is_some(),
            "sibling up removed web.test: {table:?}"
        );
        assert!(lookup_route(&table, "db.test").is_some());

        reconcile_gateway_routes(&path, checkout.path(), &second, &mut []).expect("zero-route up");
        let after_empty = load_desired_routes(&path).expect("route table");
        assert!(lookup_route(&after_empty, "web.test").is_some());
        assert!(lookup_route(&after_empty, "db.test").is_none());
        let rows = published_rows(&second, &[(8080, 80)], None);
        let mut routes = resolve_gateway_routes_against_rows(checkout.path(), &second, &rows)
            .unwrap()
            .unwrap();
        reconcile_gateway_routes(&path, checkout.path(), &second, &mut routes)
            .expect("sibling re-up");
        deregister_gateway_routes_for_container(&second).expect("sibling down");
        let table = load_desired_routes(&path).expect("route table");
        assert!(
            lookup_route(&table, "web.test").is_some(),
            "sibling down removed web.test"
        );
        assert!(lookup_route(&table, "db.test").is_none());
    });
}

#[test]
fn shared_alias_stays_live_until_the_last_environment_releases_it() {
    let root = gateway_state("gsh");
    let _home = set_test_gateway_home(root.path());
    let host = RunningHost::spawn(root.path());
    host.wait_until_ready();
    let checkout = root.path().join("repo");
    std::fs::create_dir(&checkout).expect("checkout");
    let mut first = test_policy();
    first.repo_root = checkout.clone();
    first.service_aliases.clear();
    first.shared_services = vec![shared_service("db", "postgres", "shared-db", 15432, 5432)];
    let mut second = first.clone();
    second.name = "sibling".to_owned();
    let alias = "postgres.clientname.test";
    let paths = active_paths(None).unwrap();
    let live_alias = || {
        list_routes_sync(&paths)
            .unwrap()
            .unwrap()
            .into_iter()
            .find(|entry| entry.route.name == alias)
    };

    for policy in [&first, &second, &first] {
        let mut routes = resolve_gateway_shared_service_alias_routes(&checkout, policy, true, &[])
            .expect("resolve shared alias");
        reconcile_gateway_routes(root.path(), &checkout, policy, &mut routes).expect("publish");
    }
    let published = live_alias().expect("alias is live");
    reconcile_gateway_routes(root.path(), &checkout, &first, &mut [])
        .expect("zero routes on re-up");
    assert_eq!(
        live_alias(),
        Some(published),
        "the remaining member keeps its live bind"
    );
    assert!(deregister_gateway_routes_for_container(&first)
        .unwrap()
        .is_empty());
    let removed = deregister_gateway_routes_for_container(&second).expect("last member releases");
    assert_eq!(removed, [alias]);
    assert!(live_alias().is_none());
    assert_eq!(checkout_loopback_ip(&checkout, false).unwrap(), None);
}

#[test]
fn ephemeral_gateway_port_recovers_from_busy_host_loopback_listener() {
    with_test_home("ephemeral-port-recovery", || {
        let repo = tempfile::tempdir().expect("temp repo");
        let compose_path = repo.path().join("docker-compose.yml");
        std::fs::write(
            &compose_path,
            r#"services:
  web:
    image: nginx
    ports:
      - "127.0.0.1:18080:80"
  mailpit:
    image: axllent/mailpit
    ports:
      - "127.0.0.1::1025"
      - "127.0.0.1::8025"
"#,
        )
        .expect("write compose");

        // Hold an ephemeral loopback port to simulate an unrelated host listener
        // (such as cloudflared) holding the port the guest VM picked.
        let busy_listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind busy");
        let busy_port = busy_listener.local_addr().expect("busy addr").port();

        let mut policy = test_policy();
        policy.repo_root = repo.path().to_path_buf();
        policy.compose_files = vec![compose_path];
        policy.service_aliases.clear();
        policy.ports_declared_explicitly = false;
        policy.declared_ports = vec![
            "18080:80".to_owned(),
            "127.0.0.1::1025".to_owned(),
            "127.0.0.1::8025".to_owned(),
        ];
        policy.dns_routes = vec![
            effigy_containers::EffectiveDnsRoute {
                domain: "clientname.test".to_owned(),
                declared_domain: "clientname.test".to_owned(),
                tls: true,
                port: Some(80),
                service: Some("web".to_owned()),
                target_host: None,
            },
            effigy_containers::EffectiveDnsRoute {
                domain: "mail.clientname.test".to_owned(),
                declared_domain: "mail.clientname.test".to_owned(),
                tls: true,
                port: Some(8025),
                service: Some("mailpit".to_owned()),
                target_host: None,
            },
        ];

        let initial_rows = vec![
            RunningComposeContainer {
                container_name: format!("{}-web-1", policy.project_name),
                status: "Up 10 seconds".into(),
                ports: vec!["127.0.0.1:18080->80/tcp".into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("web".to_owned()),
                oneoff: false,
            },
            RunningComposeContainer {
                container_name: format!("{}-mailpit-1", policy.project_name),
                status: "Up 10 seconds".into(),
                ports: vec![
                    "0.0.0.0:49100->1025/tcp".into(),
                    format!("0.0.0.0:{busy_port}->8025/tcp").into(),
                ],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("mailpit".to_owned()),
                oneoff: false,
            },
        ];

        let mut recreate_calls = 0usize;
        let reallocated_mailpit_port = std::cell::Cell::new(None);
        let resolution = resolve_gateway_routes_recovering_ephemeral_collisions_with(
            repo.path(),
            &policy,
            initial_rows,
            |override_files, services| {
                recreate_calls += 1;
                assert_eq!(services, ["mailpit"]);
                assert_eq!(override_files.len(), 1);
                let rewritten =
                    std::fs::read_to_string(&override_files[0]).expect("read override compose");
                let doc: serde_yaml::Value =
                    serde_yaml::from_str(&rewritten).expect("parse override yaml");
                let mailpit_ports = doc["services"]["mailpit"]["ports"]
                    .as_sequence()
                    .expect("mailpit ports");
                let smtp_port = mailpit_ports[0]
                    .as_str()
                    .and_then(effigy_containers::policy::ports::pinned_host_port)
                    .expect("allocated smtp host port");
                let http_port = mailpit_ports[1]
                    .as_str()
                    .and_then(effigy_containers::policy::ports::pinned_host_port)
                    .expect("allocated http host port");
                assert_ne!(smtp_port, busy_port);
                assert_ne!(http_port, busy_port);
                assert_ne!(smtp_port, http_port);
                assert_ne!(http_port, 49100);
                assert!(effigy_containers::policy::ports::port_holder(http_port).is_none());
                assert_eq!(
                    doc["services"]["web"]["ports"][0].as_str(),
                    Some("127.0.0.1:18080:80")
                );
                reallocated_mailpit_port.set(Some((smtp_port, http_port)));
                Ok(())
            },
            || {
                let (smtp_port, http_port) =
                    reallocated_mailpit_port.get().expect("reallocated ports");
                Ok(vec![
                    RunningComposeContainer {
                        container_name: format!("{}-web-1", policy.project_name),
                        status: "Up 10 seconds".into(),
                        ports: vec!["127.0.0.1:18080->80/tcp".into()],
                        project_name: Some(policy.project_name.clone()),
                        working_dir: None,
                        service: Some("web".to_owned()),
                        oneoff: false,
                    },
                    RunningComposeContainer {
                        container_name: format!("{}-mailpit-1", policy.project_name),
                        status: "Up 2 seconds".into(),
                        ports: vec![
                            format!("127.0.0.1:{smtp_port}->1025/tcp").into(),
                            format!("127.0.0.1:{http_port}->8025/tcp").into(),
                        ],
                        project_name: Some(policy.project_name.clone()),
                        working_dir: None,
                        service: Some("mailpit".to_owned()),
                        oneoff: false,
                    },
                ])
            },
        )
        .expect("ephemeral port collision should recover with free host port");

        let CollisionResolution::Routes(routes) = resolution else {
            panic!("expected resolved routes");
        };
        assert_eq!(recreate_calls, 1);
        let (_, http_port) = reallocated_mailpit_port
            .get()
            .expect("reallocated http port");
        assert_eq!(routes[0].target.as_deref(), Some("127.0.0.1:18080"));
        assert_eq!(
            routes[1].target.as_deref(),
            Some(format!("127.0.0.1:{http_port}").as_str())
        );
        drop(busy_listener);
    });
}

#[test]
fn ephemeral_gateway_port_recovery_refuses_after_bounded_retries_without_routing_to_busy_port() {
    with_test_home("ephemeral-port-exhausted", || {
        let repo = tempfile::tempdir().expect("temp repo");
        let compose_path = repo.path().join("docker-compose.yml");
        std::fs::write(
            &compose_path,
            "services:\n  mailpit:\n    image: axllent/mailpit\n    ports:\n      - \"127.0.0.1::8025\"\n",
        )
        .expect("write compose");

        let busy_listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind busy");
        let busy_port = busy_listener.local_addr().expect("busy addr").port();

        let mut policy = test_policy();
        policy.repo_root = repo.path().to_path_buf();
        policy.compose_files = vec![compose_path];
        policy.service_aliases.clear();
        policy.ports_declared_explicitly = false;
        policy.declared_ports = vec!["127.0.0.1::8025".to_owned()];
        policy.dns_routes = vec![effigy_containers::EffectiveDnsRoute {
            domain: "mail.clientname.test".to_owned(),
            declared_domain: "mail.clientname.test".to_owned(),
            tls: false,
            port: Some(8025),
            service: Some("mailpit".to_owned()),
            target_host: None,
        }];

        let stubborn_rows = vec![RunningComposeContainer {
            container_name: format!("{}-mailpit-1", policy.project_name),
            status: "Up 2 seconds".into(),
            ports: vec![format!("0.0.0.0:{busy_port}->8025/tcp").into()],
            project_name: Some(policy.project_name.clone()),
            working_dir: None,
            service: Some("mailpit".to_owned()),
            oneoff: false,
        }];

        let mut recreate_calls = 0usize;
        let error = match resolve_gateway_routes_recovering_ephemeral_collisions_with(
            repo.path(),
            &policy,
            stubborn_rows.clone(),
            |_, _| {
                recreate_calls += 1;
                Ok(())
            },
            || Ok(stubborn_rows.clone()),
        ) {
            Ok(_) => panic!("exhausted ephemeral retries must refuse"),
            Err(error) => error,
        };

        assert_eq!(recreate_calls, MAX_EPHEMERAL_PORT_REALLOCATION_ATTEMPTS);
        let message = error.to_string();
        assert!(
            message.contains(&format!("host port {busy_port} is already held by")),
            "{message}"
        );
        assert!(
            message.contains("gateway registration refuses to target an unrelated host listener"),
            "{message}"
        );
        drop(busy_listener);
    });
}

#[test]
fn explicit_and_fixed_port_collisions_with_host_listeners_are_refused_without_recreate() {
    with_test_home("explicit-port-refusal", || {
        let busy_listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind busy");
        let busy_port = busy_listener.local_addr().expect("busy addr").port();

        let repo = tempfile::tempdir().expect("temp repo");
        let compose_path = repo.path().join("docker-compose.yml");
        std::fs::write(
            &compose_path,
            format!(
                "services:\n  app:\n    image: nginx\n    ports:\n      - \"127.0.0.1:{busy_port}:80\"\n"
            ),
        )
        .expect("write compose");

        // Case 1: explicit [host].ports pin.
        let mut explicit_policy = test_policy();
        explicit_policy.repo_root = repo.path().to_path_buf();
        explicit_policy.compose_files = vec![compose_path.clone()];
        explicit_policy.service_aliases.clear();
        explicit_policy.ports_declared_explicitly = true;
        explicit_policy.declared_ports = vec![format!("{busy_port}:80")];
        let rows = published_rows(&explicit_policy, &[(busy_port, 80)], None);

        // Case 2: stable_ports-derived pin (ports_declared_explicitly = false, concrete host port).
        let mut stable_policy = explicit_policy.clone();
        stable_policy.ports_declared_explicitly = false;

        // Case 3: shared_service fixed port colliding on TCP alias.
        let mut shared_policy = test_policy();
        shared_policy.repo_root = repo.path().to_path_buf();
        shared_policy.compose_files = vec![compose_path];
        shared_policy.service_aliases.clear();
        shared_policy.dns_routes.clear();
        shared_policy.shared_services = vec![shared_service(
            "db",
            "postgres",
            "shared-postgres-dev",
            busy_port,
            5432,
        )];

        for (label, policy, case_rows) in [
            ("explicit pin", explicit_policy, rows.clone()),
            ("stable_ports pin", stable_policy, rows),
            ("shared service", shared_policy, Vec::new()),
        ] {
            let mut recreate_calls = 0usize;
            let resolution = resolve_gateway_routes_recovering_ephemeral_collisions_with(
                repo.path(),
                &policy,
                case_rows.clone(),
                |_, _| {
                    recreate_calls += 1;
                    Ok(())
                },
                || unreachable!("explicit collision must never recreate"),
            )
            .expect("explicit collision defers cleanly during bring-up recovery");
            assert!(
                matches!(resolution, CollisionResolution::ExplicitDeferred),
                "{label} must defer to Routes stage"
            );
            assert_eq!(recreate_calls, 0, "{label} must never trigger recreate");

            let error = finish_gateway_route_registration(
                repo.path(),
                &policy,
                None,
                &case_rows,
                &mut |_| {},
            )
            .expect_err("registration path must refuse explicit host listener collision");
            let message = error.to_string();
            assert!(
                message.contains(&format!("host port {busy_port} is already held by")),
                "{label}: {message}"
            );
            assert!(
                message
                    .contains("gateway registration refuses to target an unrelated host listener"),
                "{label}: {message}"
            );
        }

        drop(busy_listener);
    });
}

#[test]
fn build_ephemeral_port_recreate_request_omits_force_recreate_and_sets_no_deps_per_backend() {
    let services = vec!["mailpit".to_owned()];
    let override_files = vec![PathBuf::from("/tmp/recovery.yml")];

    let docker = build_ephemeral_port_recreate_request(&services, &override_files, false);
    assert!(docker.detached);
    assert!(!docker.build);
    assert!(!docker.remove_orphans);
    assert!(!docker.force_recreate);
    assert!(docker.no_deps);
    assert_eq!(docker.services, services);
    assert_eq!(docker.compose_files_override, Some(override_files.clone()));

    let colima = build_ephemeral_port_recreate_request(&services, &override_files, true);
    assert!(!colima.force_recreate);
    assert!(!colima.no_deps);
    assert_eq!(colima.services, services);
    assert_eq!(colima.compose_files_override, Some(override_files));
}

#[test]
fn bringup_port_repair_skips_when_no_ephemeral_ports_unpublished_unreadable_or_explicit() {
    with_test_home("bringup-port-repair-skips", || {
        let repo = tempfile::tempdir().expect("temp repo");
        let pinned_compose = repo.path().join("pinned.yml");
        std::fs::write(
            &pinned_compose,
            "services:\n  web:\n    image: nginx\n    ports:\n      - \"127.0.0.1:18080:80\"\n",
        )
        .expect("write pinned compose");
        let mut pinned_policy = test_policy();
        pinned_policy.repo_root = repo.path().to_path_buf();
        pinned_policy.compose_files = vec![pinned_compose];
        pinned_policy.service_aliases.clear();
        pinned_policy.declared_ports = vec!["18080:80".to_owned()];

        let mut initial_reads = 0usize;
        let repaired = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &pinned_policy,
            None,
            None,
            || {
                initial_reads += 1;
                Ok(None)
            },
            |_, _| unreachable!("pinned-only stack must never recreate"),
            || unreachable!("pinned-only stack must never refresh"),
            &mut || unreachable!("pinned-only stack must never guard primary"),
        )
        .expect("pinned stack skips cleanly");
        assert!(!repaired);
        assert_eq!(initial_reads, 0, "pinned stack skips runtime read");

        // Now use a stack with an ephemeral port.
        let ephemeral_compose = repo.path().join("ephemeral.yml");
        std::fs::write(
            &ephemeral_compose,
            "services:\n  mailpit:\n    image: axllent/mailpit\n    ports:\n      - \"127.0.0.1::8025\"\n",
        )
        .expect("write ephemeral compose");
        let mut ephemeral_policy = test_policy();
        ephemeral_policy.repo_root = repo.path().to_path_buf();
        ephemeral_policy.compose_files = vec![ephemeral_compose];
        ephemeral_policy.service_aliases.clear();
        ephemeral_policy.ports_declared_explicitly = false;
        ephemeral_policy.declared_ports = vec!["127.0.0.1::8025".to_owned()];
        ephemeral_policy.dns_routes = vec![effigy_containers::EffectiveDnsRoute {
            domain: "mail.clientname.test".to_owned(),
            declared_domain: "mail.clientname.test".to_owned(),
            tls: false,
            port: Some(8025),
            service: Some("mailpit".to_owned()),
            target_host: None,
        }];

        // Initial read returns None (snapshot unavailable).
        let repaired = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &ephemeral_policy,
            None,
            None,
            || Ok(None),
            |_, _| unreachable!("unavailable snapshot must not recreate"),
            || unreachable!("unavailable snapshot must not wait"),
            &mut || unreachable!("unavailable snapshot must not guard primary"),
        )
        .expect("unavailable snapshot defers to normal readiness");
        assert!(!repaired);

        // Initial read returns running container with no published ports yet.
        let unpublished_rows = vec![RunningComposeContainer {
            container_name: format!("{}-mailpit-1", ephemeral_policy.project_name),
            status: "Up 1 second".into(),
            ports: Vec::new(),
            project_name: Some(ephemeral_policy.project_name.clone()),
            working_dir: None,
            service: Some("mailpit".to_owned()),
            oneoff: false,
        }];
        let repaired = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &ephemeral_policy,
            None,
            None,
            || Ok(Some(unpublished_rows.clone())),
            |_, _| unreachable!("unpublished ports must not recreate during bring-up"),
            || unreachable!("unpublished ports must not wait during bring-up"),
            &mut || unreachable!("unpublished ports must not guard primary"),
        )
        .expect("unpublished ports defer to normal readiness");
        assert!(!repaired);

        // Explicit port collision yields ExplicitDeferred -> Ok(false).
        let busy_listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind busy");
        let busy_port = busy_listener.local_addr().expect("busy addr").port();
        let explicit_compose = repo.path().join("explicit.yml");
        std::fs::write(
            &explicit_compose,
            format!(
                "services:\n  mailpit:\n    image: axllent/mailpit\n    ports:\n      - \"127.0.0.1::8025\"\n      - \"127.0.0.1:{busy_port}:1025\"\n"
            ),
        )
        .expect("write explicit compose");
        let mut explicit_policy = ephemeral_policy.clone();
        explicit_policy.compose_files = vec![explicit_compose];
        explicit_policy.declared_ports = vec![
            "127.0.0.1::8025".to_owned(),
            format!("127.0.0.1:{busy_port}:1025"),
        ];
        explicit_policy.dns_routes = vec![effigy_containers::EffectiveDnsRoute {
            domain: "mail.clientname.test".to_owned(),
            declared_domain: "mail.clientname.test".to_owned(),
            tls: false,
            port: Some(1025),
            service: Some("mailpit".to_owned()),
            target_host: None,
        }];
        let explicit_rows = vec![RunningComposeContainer {
            container_name: format!("{}-mailpit-1", explicit_policy.project_name),
            status: "Up 2 seconds".into(),
            ports: vec![format!("127.0.0.1:{busy_port}->1025/tcp").into()],
            project_name: Some(explicit_policy.project_name.clone()),
            working_dir: None,
            service: Some("mailpit".to_owned()),
            oneoff: false,
        }];
        let repaired = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &explicit_policy,
            None,
            None,
            || Ok(Some(explicit_rows.clone())),
            |_, _| unreachable!("explicit collision must defer to Routes stage"),
            || unreachable!("explicit collision must not refresh"),
            &mut || unreachable!("explicit collision must not guard primary"),
        )
        .expect("explicit collision returns Ok(false) so Routes stage refuses it");
        assert!(!repaired);
        drop(busy_listener);
    });
}

#[test]
fn bringup_port_repair_honors_stop_flag_deadline_recreate_failure_and_primary_dep_guard() {
    with_test_home("bringup-port-repair-guards", || {
        let repo = tempfile::tempdir().expect("temp repo");
        let compose_path = repo.path().join("docker-compose.yml");
        std::fs::write(
            &compose_path,
            r#"services:
  app:
    image: nginx
    ports:
      - "127.0.0.1:18080:80"
  mailpit:
    image: axllent/mailpit
    depends_on:
      - app
    ports:
      - "127.0.0.1::8025"
"#,
        )
        .expect("write compose");

        let busy_listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind busy");
        let busy_port = busy_listener.local_addr().expect("busy addr").port();

        let mut policy = test_policy();
        policy.repo_root = repo.path().to_path_buf();
        policy.compose_files = vec![compose_path];
        policy.primary_service = "app".to_owned();
        policy.service_aliases.clear();
        policy.ports_declared_explicitly = false;
        policy.declared_ports = vec!["18080:80".to_owned(), "127.0.0.1::8025".to_owned()];
        policy.dns_routes = vec![
            effigy_containers::EffectiveDnsRoute {
                domain: "app.clientname.test".to_owned(),
                declared_domain: "app.clientname.test".to_owned(),
                tls: false,
                port: Some(80),
                service: Some("app".to_owned()),
                target_host: None,
            },
            effigy_containers::EffectiveDnsRoute {
                domain: "mail.clientname.test".to_owned(),
                declared_domain: "mail.clientname.test".to_owned(),
                tls: false,
                port: Some(8025),
                service: Some("mailpit".to_owned()),
                target_host: None,
            },
        ];

        let rows = vec![
            RunningComposeContainer {
                container_name: format!("{}-app-1", policy.project_name),
                status: "Up 2 seconds".into(),
                ports: vec!["127.0.0.1:18080->80/tcp".into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("app".to_owned()),
                oneoff: false,
            },
            RunningComposeContainer {
                container_name: format!("{}-mailpit-1", policy.project_name),
                status: "Up 2 seconds".into(),
                ports: vec![format!("127.0.0.1:{busy_port}->8025/tcp").into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("mailpit".to_owned()),
                oneoff: false,
            },
        ];

        // Stop request stops before reading runtime.
        let stop = AtomicBool::new(true);
        let err = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &policy,
            Some(&stop),
            None,
            || unreachable!("stop flag must short-circuit"),
            |_, _| unreachable!(),
            || unreachable!(),
            &mut || unreachable!(),
        )
        .expect_err("stop flag must fail promptly");
        assert!(err.to_string().contains("stop request"), "{err}");

        // Expired deadline stops before reading runtime.
        let err = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &policy,
            None,
            Some(Instant::now()),
            || unreachable!("expired deadline must short-circuit"),
            |_, _| unreachable!(),
            || unreachable!(),
            &mut || unreachable!(),
        )
        .expect_err("expired deadline must fail promptly");
        assert!(err.to_string().contains("deadline"), "{err}");

        // Failing recreate propagates error, rolls back staged recovery files,
        // and does not guard primary when only a dependent service collides.
        let mut non_primary_guards = 0usize;
        let err = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &policy,
            None,
            None,
            || Ok(Some(rows.clone())),
            |_, services| {
                assert_eq!(services, ["mailpit"]);
                Err(RunnerError::task_invocation("compose recreate boom"))
            },
            || unreachable!("refresh must not run after recreate failure"),
            &mut || {
                non_primary_guards += 1;
                Ok(())
            },
        )
        .expect_err("recreate failure must propagate");
        assert!(err.to_string().contains("compose recreate boom"), "{err}");
        assert_eq!(non_primary_guards, 0);
        assert_eq!(
            effigy_containers::policy::ports::resolved_ephemeral_port_recovery_compose_files(
                repo.path(),
                &policy,
            )
            .expect("resolve after failed recreate"),
            None,
            "failed recreate must roll back unapplied recovery override"
        );

        // Successful recovery of mailpit (even with `depends_on: [app]`) does
        // not falsely guard primary because `--force-recreate` is disabled, and
        // persists the exact recovered Compose file path for later ordinary applies.
        let mut primary_guards = 0usize;
        let reallocated = std::cell::Cell::new(None);
        let staged_path = std::cell::RefCell::new(None);
        let repaired = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &policy,
            None,
            None,
            || Ok(Some(rows.clone())),
            |override_files, services| {
                assert_eq!(services, ["mailpit"]);
                *staged_path.borrow_mut() = Some(override_files[0].clone());
                let doc: serde_yaml::Value = serde_yaml::from_str(
                    &std::fs::read_to_string(&override_files[0]).expect("read override"),
                )
                .expect("parse override");
                let port = doc["services"]["mailpit"]["ports"][0]
                    .as_str()
                    .and_then(effigy_containers::policy::ports::pinned_host_port)
                    .expect("allocated port");
                reallocated.set(Some(port));
                Ok(())
            },
            || {
                let port = reallocated.get().expect("allocated");
                Ok(vec![
                    rows[0].clone(),
                    RunningComposeContainer {
                        container_name: format!("{}-mailpit-1", policy.project_name),
                        status: "Up 1 second".into(),
                        ports: vec![format!("127.0.0.1:{port}->8025/tcp").into()],
                        project_name: Some(policy.project_name.clone()),
                        working_dir: None,
                        service: Some("mailpit".to_owned()),
                        oneoff: false,
                    },
                ])
            },
            &mut || {
                primary_guards += 1;
                Ok(())
            },
        )
        .expect("repair succeeds");
        assert!(repaired);
        assert_eq!(primary_guards, 0);
        let recovered_file = staged_path.into_inner().expect("staged path");
        let spec = effigy_containers::compose::compose_spec_for_repo(repo.path(), &policy)
            .expect("ordinary compose_spec_for_repo after recovery");
        assert_eq!(spec.files, vec![recovered_file.clone()]);
        let allocated_port = reallocated.get().expect("allocated port");
        let persisted_yaml = std::fs::read_to_string(&spec.files[0]).expect("read persisted");
        assert!(
            persisted_yaml.contains(&format!("127.0.0.1:{allocated_port}:8025")),
            "{persisted_yaml}"
        );
        effigy_containers::policy::ports::clear_ephemeral_port_recovery(repo.path(), &policy);
        let spec_after_clear =
            effigy_containers::compose::compose_spec_for_repo(repo.path(), &policy)
                .expect("compose_spec_for_repo after clear");
        assert_eq!(spec_after_clear.files, policy.compose_files);
        assert!(!recovered_file.exists());

        drop(busy_listener);
    });
}

#[test]
fn ephemeral_gateway_port_recovery_preserves_prior_allocations_across_retries() {
    with_test_home("ephemeral-port-cumulative-allocations", || {
        let repo = tempfile::tempdir().expect("temp repo");
        let compose_path = repo.path().join("docker-compose.yml");
        std::fs::write(
            &compose_path,
            r#"services:
  mailpit:
    image: axllent/mailpit
    ports:
      - "127.0.0.1::8025"
  silo:
    image: minio/minio
    ports:
      - "127.0.0.1::9000"
"#,
        )
        .expect("write compose");

        let busy_mailpit =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind mailpit");
        let busy_mailpit_port = busy_mailpit.local_addr().expect("addr").port();
        let busy_silo =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind silo");
        let busy_silo_port = busy_silo.local_addr().expect("addr").port();
        // Silo's initial advertisement must name a port this fixture knows
        // is free, not a hardcoded one another host process may hold
        // (effigy#1425): reserve an OS-assigned port while both busy
        // listeners are held (so it differs from theirs), then release it.
        let initial_silo_listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind silo");
        let initial_silo_port = initial_silo_listener.local_addr().expect("addr").port();
        drop(initial_silo_listener);

        let mut policy = test_policy();
        policy.repo_root = repo.path().to_path_buf();
        policy.compose_files = vec![compose_path];
        policy.service_aliases.clear();
        policy.ports_declared_explicitly = false;
        policy.declared_ports = vec!["127.0.0.1::8025".to_owned(), "127.0.0.1::9000".to_owned()];
        policy.dns_routes = vec![
            effigy_containers::EffectiveDnsRoute {
                domain: "mail.clientname.test".to_owned(),
                declared_domain: "mail.clientname.test".to_owned(),
                tls: false,
                port: Some(8025),
                service: Some("mailpit".to_owned()),
                target_host: None,
            },
            effigy_containers::EffectiveDnsRoute {
                domain: "silo.clientname.test".to_owned(),
                declared_domain: "silo.clientname.test".to_owned(),
                tls: false,
                port: Some(9000),
                service: Some("silo".to_owned()),
                target_host: None,
            },
        ];

        let attempt = std::cell::Cell::new(0usize);
        let mailpit_port = std::cell::Cell::new(None);
        let silo_port = std::cell::Cell::new(None);

        let initial_rows = vec![
            RunningComposeContainer {
                container_name: format!("{}-mailpit-1", policy.project_name),
                status: "Up 2 seconds".into(),
                ports: vec![format!("127.0.0.1:{busy_mailpit_port}->8025/tcp").into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("mailpit".to_owned()),
                oneoff: false,
            },
            RunningComposeContainer {
                container_name: format!("{}-silo-1", policy.project_name),
                status: "Up 2 seconds".into(),
                ports: vec![format!("127.0.0.1:{initial_silo_port}->9000/tcp").into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("silo".to_owned()),
                oneoff: false,
            },
        ];

        let resolution = resolve_gateway_routes_recovering_ephemeral_collisions_with(
            repo.path(),
            &policy,
            initial_rows,
            |override_files, services| {
                let doc: serde_yaml::Value = serde_yaml::from_str(
                    &std::fs::read_to_string(&override_files[0]).expect("read override"),
                )
                .expect("parse override");
                let current = attempt.get();
                attempt.set(current + 1);
                if current == 0 {
                    assert_eq!(services, ["mailpit"]);
                    let allocated_mail = doc["services"]["mailpit"]["ports"][0]
                        .as_str()
                        .and_then(effigy_containers::policy::ports::pinned_host_port)
                        .expect("allocated mailpit port");
                    mailpit_port.set(Some(allocated_mail));
                } else {
                    assert_eq!(services, ["silo"]);
                    let kept_mail = doc["services"]["mailpit"]["ports"][0]
                        .as_str()
                        .and_then(effigy_containers::policy::ports::pinned_host_port)
                        .expect("mailpit port must remain pinned on retry");
                    assert_eq!(Some(kept_mail), mailpit_port.get());
                    let allocated_silo = doc["services"]["silo"]["ports"][0]
                        .as_str()
                        .and_then(effigy_containers::policy::ports::pinned_host_port)
                        .expect("allocated silo port");
                    silo_port.set(Some(allocated_silo));
                }
                Ok(())
            },
            || {
                let mail = mailpit_port.get().expect("mailpit port");
                let silo = silo_port.get().unwrap_or(busy_silo_port);
                Ok(vec![
                    RunningComposeContainer {
                        container_name: format!("{}-mailpit-1", policy.project_name),
                        status: "Up 1 second".into(),
                        ports: vec![format!("127.0.0.1:{mail}->8025/tcp").into()],
                        project_name: Some(policy.project_name.clone()),
                        working_dir: None,
                        service: Some("mailpit".to_owned()),
                        oneoff: false,
                    },
                    RunningComposeContainer {
                        container_name: format!("{}-silo-1", policy.project_name),
                        status: "Up 1 second".into(),
                        ports: vec![format!("127.0.0.1:{silo}->9000/tcp").into()],
                        project_name: Some(policy.project_name.clone()),
                        working_dir: None,
                        service: Some("silo".to_owned()),
                        oneoff: false,
                    },
                ])
            },
        )
        .expect("cumulative recovery succeeds");
        assert!(matches!(resolution, CollisionResolution::Routes(_)));
        assert_eq!(attempt.get(), 2);

        drop(busy_mailpit);
        drop(busy_silo);
    });
}

#[test]
fn gateway_registration_path_refuses_colliding_ephemeral_port_without_recreating() {
    with_test_home("registration-remains-strict", || {
        let repo = tempfile::tempdir().expect("temp repo");
        let compose_path = repo.path().join("docker-compose.yml");
        std::fs::write(
            &compose_path,
            "services:\n  mailpit:\n    image: axllent/mailpit\n    ports:\n      - \"127.0.0.1::8025\"\n",
        )
        .expect("write compose");

        let busy_listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind busy");
        let busy_port = busy_listener.local_addr().expect("busy addr").port();

        let mut policy = test_policy();
        policy.repo_root = repo.path().to_path_buf();
        policy.compose_files = vec![compose_path];
        policy.service_aliases.clear();
        policy.ports_declared_explicitly = false;
        policy.declared_ports = vec!["127.0.0.1::8025".to_owned()];
        policy.dns_routes = vec![effigy_containers::EffectiveDnsRoute {
            domain: "mail.clientname.test".to_owned(),
            declared_domain: "mail.clientname.test".to_owned(),
            tls: false,
            port: Some(8025),
            service: Some("mailpit".to_owned()),
            target_host: None,
        }];
        let rows = vec![RunningComposeContainer {
            container_name: format!("{}-mailpit-1", policy.project_name),
            status: "Up 2 seconds".into(),
            ports: vec![format!("127.0.0.1:{busy_port}->8025/tcp").into()],
            project_name: Some(policy.project_name.clone()),
            working_dir: None,
            service: Some("mailpit".to_owned()),
            oneoff: false,
        }];

        let err = finish_gateway_route_registration(repo.path(), &policy, None, &rows, &mut |_| {})
            .expect_err("registration path must refuse unrelated host listener");
        let message = err.to_string();
        assert!(
            message.contains(&format!("host port {busy_port} is already held by")),
            "{message}"
        );
        assert!(
            message.contains("gateway registration refuses to target an unrelated host listener"),
            "{message}"
        );
        drop(busy_listener);
    });
}

#[test]
fn two_separate_ephemeral_port_recoveries_preserve_earlier_pins_and_drop_stale_ones() {
    with_test_home("sequential-ephemeral-port-recoveries", || {
        let repo = tempfile::tempdir().expect("temp repo");
        let compose_path = repo.path().join("docker-compose.yml");
        std::fs::write(
            &compose_path,
            r#"services:
  mailpit:
    image: axllent/mailpit
    ports:
      - "127.0.0.1::8025"
  silo:
    image: minio/minio
    ports:
      - "127.0.0.1::9000"
  web:
    image: nginx
    ports:
      - "127.0.0.1:18080:80"
"#,
        )
        .expect("write compose");

        let busy_mailpit =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind mailpit");
        let busy_mailpit_port = busy_mailpit.local_addr().expect("addr").port();
        let busy_silo =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind silo");
        let busy_silo_port = busy_silo.local_addr().expect("addr").port();
        // Same fixture-controlled free initial silo port as
        // `ephemeral_gateway_port_recovery_preserves_prior_allocations_across_retries`
        // (effigy#1425): reserve an OS-assigned port while both busy
        // listeners are held, then release it.
        let initial_silo_listener =
            std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("bind silo");
        let initial_silo_port = initial_silo_listener.local_addr().expect("addr").port();
        drop(initial_silo_listener);

        let mut policy = test_policy();
        policy.repo_root = repo.path().to_path_buf();
        policy.compose_files = vec![compose_path];
        policy.service_aliases.clear();
        policy.ports_declared_explicitly = false;
        policy.declared_ports = vec![
            "127.0.0.1::8025".to_owned(),
            "127.0.0.1::9000".to_owned(),
            "18080:80".to_owned(),
        ];
        policy.dns_routes = vec![
            effigy_containers::EffectiveDnsRoute {
                domain: "mail.clientname.test".to_owned(),
                declared_domain: "mail.clientname.test".to_owned(),
                tls: false,
                port: Some(8025),
                service: Some("mailpit".to_owned()),
                target_host: None,
            },
            effigy_containers::EffectiveDnsRoute {
                domain: "silo.clientname.test".to_owned(),
                declared_domain: "silo.clientname.test".to_owned(),
                tls: false,
                port: Some(9000),
                service: Some("silo".to_owned()),
                target_host: None,
            },
            effigy_containers::EffectiveDnsRoute {
                domain: "clientname.test".to_owned(),
                declared_domain: "clientname.test".to_owned(),
                tls: false,
                port: Some(80),
                service: Some("web".to_owned()),
                target_host: None,
            },
        ];

        // Run 1: seed a stale pinned entry (`web:80 -> 59999`) alongside no
        // ephemeral recovery, then collide on `mailpit`.
        let mailpit_port = std::cell::Cell::new(None);
        let run1_rows = vec![
            RunningComposeContainer {
                container_name: format!("{}-mailpit-1", policy.project_name),
                status: "Up 2 seconds".into(),
                ports: vec![format!("127.0.0.1:{busy_mailpit_port}->8025/tcp").into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("mailpit".to_owned()),
                oneoff: false,
            },
            RunningComposeContainer {
                container_name: format!("{}-silo-1", policy.project_name),
                status: "Up 2 seconds".into(),
                ports: vec![format!("127.0.0.1:{initial_silo_port}->9000/tcp").into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("silo".to_owned()),
                oneoff: false,
            },
            RunningComposeContainer {
                container_name: format!("{}-web-1", policy.project_name),
                status: "Up 2 seconds".into(),
                ports: vec!["127.0.0.1:18080->80/tcp".into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("web".to_owned()),
                oneoff: false,
            },
        ];
        let repaired1 = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &policy,
            None,
            None,
            || Ok(Some(run1_rows.clone())),
            |override_files, services| {
                assert_eq!(services, ["mailpit"]);
                let doc: serde_yaml::Value = serde_yaml::from_str(
                    &std::fs::read_to_string(&override_files[0]).expect("read run1 override"),
                )
                .expect("parse run1 override");
                let port = doc["services"]["mailpit"]["ports"][0]
                    .as_str()
                    .and_then(effigy_containers::policy::ports::pinned_host_port)
                    .expect("allocated mailpit port");
                mailpit_port.set(Some(port));
                Ok(())
            },
            || {
                let port = mailpit_port.get().expect("mailpit port");
                Ok(vec![
                    RunningComposeContainer {
                        container_name: format!("{}-mailpit-1", policy.project_name),
                        status: "Up 1 second".into(),
                        ports: vec![format!("127.0.0.1:{port}->8025/tcp").into()],
                        project_name: Some(policy.project_name.clone()),
                        working_dir: None,
                        service: Some("mailpit".to_owned()),
                        oneoff: false,
                    },
                    run1_rows[1].clone(),
                    run1_rows[2].clone(),
                ])
            },
            &mut || Ok(()),
        )
        .expect("run 1 recovers mailpit");
        assert!(repaired1);
        let kept_mailpit = mailpit_port.get().expect("mailpit port");

        // Also inject a stale non-ephemeral entry (`web:80 -> 59999`) into the
        // saved record to prove Run 2 filters it out while keeping `mailpit`.
        let record_path = repo
            .path()
            .join(".effigy/runtime/port-recovery")
            .join(format!("{}.json", policy.project_name));
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record_path).expect("read record"))
                .expect("parse record");
        record["allocations"]["web"] = serde_json::json!({ "80": 59999 });
        std::fs::write(&record_path, serde_json::to_vec(&record).expect("encode"))
            .expect("write record with stale entry");

        // Run 2: only `silo` collides; `mailpit` must stay pinned to `kept_mailpit`
        // both during Run 2's recreate and in subsequent ordinary applies.
        let silo_port = std::cell::Cell::new(None);
        let run2_rows = vec![
            RunningComposeContainer {
                container_name: format!("{}-mailpit-1", policy.project_name),
                status: "Up 10 seconds".into(),
                ports: vec![format!("127.0.0.1:{kept_mailpit}->8025/tcp").into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("mailpit".to_owned()),
                oneoff: false,
            },
            RunningComposeContainer {
                container_name: format!("{}-silo-1", policy.project_name),
                status: "Up 2 seconds".into(),
                ports: vec![format!("127.0.0.1:{busy_silo_port}->9000/tcp").into()],
                project_name: Some(policy.project_name.clone()),
                working_dir: None,
                service: Some("silo".to_owned()),
                oneoff: false,
            },
            run1_rows[2].clone(),
        ];
        let repaired2 = repair_ephemeral_gateway_port_collisions_for_bringup_with(
            repo.path(),
            &policy,
            None,
            None,
            || Ok(Some(run2_rows.clone())),
            |override_files, services| {
                assert_eq!(services, ["silo"]);
                let doc: serde_yaml::Value = serde_yaml::from_str(
                    &std::fs::read_to_string(&override_files[0]).expect("read run2 override"),
                )
                .expect("parse run2 override");
                assert_eq!(
                    doc["services"]["mailpit"]["ports"][0].as_str(),
                    Some(format!("127.0.0.1:{kept_mailpit}:8025").as_str()),
                    "run 2 must preserve mailpit's earlier recovered port"
                );
                assert_eq!(
                    doc["services"]["web"]["ports"][0].as_str(),
                    Some("127.0.0.1:18080:80"),
                    "stale pinned entry must never override web"
                );
                let port = doc["services"]["silo"]["ports"][0]
                    .as_str()
                    .and_then(effigy_containers::policy::ports::pinned_host_port)
                    .expect("allocated silo port");
                assert_ne!(port, kept_mailpit);
                assert_ne!(port, busy_silo_port);
                silo_port.set(Some(port));
                Ok(())
            },
            || {
                let port = silo_port.get().expect("silo port");
                Ok(vec![
                    run2_rows[0].clone(),
                    RunningComposeContainer {
                        container_name: format!("{}-silo-1", policy.project_name),
                        status: "Up 1 second".into(),
                        ports: vec![format!("127.0.0.1:{port}->9000/tcp").into()],
                        project_name: Some(policy.project_name.clone()),
                        working_dir: None,
                        service: Some("silo".to_owned()),
                        oneoff: false,
                    },
                    run2_rows[2].clone(),
                ])
            },
            &mut || Ok(()),
        )
        .expect("run 2 recovers silo while keeping mailpit");
        assert!(repaired2);
        let kept_silo = silo_port.get().expect("silo port");

        // Verify the saved record dropped the stale `web` entry and kept both
        // `mailpit` and `silo`.
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record_path).expect("read final record"))
                .expect("parse final record");
        assert!(saved["allocations"].get("web").is_none(), "{saved}");
        assert_eq!(saved["allocations"]["mailpit"]["8025"], kept_mailpit);
        assert_eq!(saved["allocations"]["silo"]["9000"], kept_silo);

        let spec = effigy_containers::compose::compose_spec_for_repo(repo.path(), &policy)
            .expect("compose_spec_for_repo after two recoveries");
        let persisted_yaml = std::fs::read_to_string(&spec.files[0]).expect("read persisted");
        assert!(
            persisted_yaml.contains(&format!("127.0.0.1:{kept_mailpit}:8025")),
            "{persisted_yaml}"
        );
        assert!(
            persisted_yaml.contains(&format!("127.0.0.1:{kept_silo}:9000")),
            "{persisted_yaml}"
        );

        drop(busy_mailpit);
        drop(busy_silo);
    });
}

#[test]
fn bringup_port_repair_budget_respects_health_timeout_and_tighter_deadline() {
    let mut policy = test_policy();
    policy.health_timeout_secs = 4;

    // Even with no deadline or a far-future apply deadline, the budget is
    // capped by the declared health timeout.
    assert_eq!(
        bringup_port_repair_budget(&policy, None, None).expect("health cap with no deadline"),
        Duration::from_secs(4)
    );
    let far = Instant::now() + Duration::from_secs(120);
    assert!(
        bringup_port_repair_budget(&policy, None, Some(far)).expect("health cap with far deadline")
            <= Duration::from_secs(4)
    );

    // A tighter caller deadline wins over a larger health timeout.
    policy.health_timeout_secs = 60;
    let tight = Instant::now() + Duration::from_secs(2);
    assert!(
        bringup_port_repair_budget(&policy, None, Some(tight)).expect("tight deadline wins")
            <= Duration::from_secs(2)
    );
}
