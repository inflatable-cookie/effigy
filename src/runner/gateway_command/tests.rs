use super::*;
use effigy_gateway::linux_operator::{BindOutcome, BindProbe, BindProbeReport, BIND_PROBE_SCHEMA};
use effigy_gateway::routes::{Route, RouteSource};
use effigy_ui::steps::ProgressFrame;
use time::OffsetDateTime;

/// A fixture child this test started, stopped by its own recorded PID.
#[cfg(unix)]
struct OwnedChild(std::process::Child);

#[cfg(unix)]
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

#[test]
fn private_gateway_publication_can_finish_after_the_old_one_second_window() {
    let operation = effigy_gateway::operator::context(
        std::time::Duration::from_secs(15),
        effigy_kernel::ctx::EffectClass::Observe,
    );
    let started = std::time::Instant::now();
    daemon::wait_for_private_gateway_ready_with_probe(
        &operation,
        &readiness_progress(),
        readiness_listener(),
        || {
            if started.elapsed() < std::time::Duration::from_millis(1100) {
                Err(effigy_gateway::GatewayError::NotRunning)
            } else {
                Ok(())
            }
        },
    )
    .expect("durable initialization may exceed one second before verified publication");
}

#[test]
fn private_gateway_publication_obeys_its_finite_kernel_budget() {
    let operation = effigy_gateway::operator::context(
        std::time::Duration::from_millis(20),
        effigy_kernel::ctx::EffectClass::Observe,
    );
    let error = daemon::wait_for_private_gateway_ready_with_probe(
        &operation,
        &readiness_progress(),
        readiness_listener(),
        || Err(effigy_gateway::GatewayError::NotRunning),
    )
    .unwrap_err();
    // Before: `private gateway startup interrupted: TimedOut { phase:
    // "private gateway verified listener publication", elapsed: 22ms }`.
    let rendered = error.to_string();
    assert!(
        rendered.starts_with("private gateway startup interrupted: timed out after "),
        "{rendered}"
    );
    assert!(
        rendered.contains("during private gateway verified listener publication"),
        "{rendered}"
    );
    assert!(
        rendered.contains("; the daemon was not confirmed ready"),
        "{rendered}"
    );
    assert!(!rendered.contains("TimedOut {"), "{rendered}");
}

#[test]
fn private_gateway_publication_retries_record_lock_timeout() {
    let operation = effigy_gateway::operator::context(
        std::time::Duration::from_secs(1),
        effigy_kernel::ctx::EffectClass::Observe,
    );
    let mut probes = 0;
    daemon::wait_for_private_gateway_ready_with_probe(
        &operation,
        &readiness_progress(),
        readiness_listener(),
        || {
            probes += 1;
            if probes == 1 {
                Err(effigy_gateway::GatewayError::RecordLockTimeout)
            } else {
                Ok(())
            }
        },
    )
    .expect("publication can finish after the record lock timeout");
    assert_eq!(probes, 2);
}

#[test]
fn private_gateway_publication_never_retries_an_unverified_permission_refusal() {
    let operation = effigy_gateway::operator::context(
        std::time::Duration::from_secs(15),
        effigy_kernel::ctx::EffectClass::Observe,
    );
    let mut probes = 0;
    let result = daemon::wait_for_private_gateway_ready_with_probe(
        &operation,
        &readiness_progress(),
        readiness_listener(),
        || {
            probes += 1;
            Err(effigy_gateway::GatewayError::Io(
                std::io::ErrorKind::PermissionDenied.into(),
            ))
        },
    );
    assert!(result.is_err());
    assert_eq!(probes, 1);
}

fn tls_summary() -> GatewayTlsSummary {
    GatewayTlsSummary {
        https_addr: Some("127.0.0.1:443".parse().expect("https")),
        route_count: 0,
        cert_ready_count: 0,
        missing_domains: Vec::new(),
        mkcert_available: true,
        ca_installed: true,
    }
}

#[test]
fn render_gateway_status_json_includes_routes_when_stopped() {
    let table = RouteTable {
        revision: 0,
        routes: [(
            "demo.test".to_owned(),
            Route {
                domain: "demo.test".to_owned(),
                target: Some("127.0.0.1:8080".to_owned()),
                dns_ip: None,
                tcp_port: None,
                tcp_target: None,
                source: RouteSource::Manual,
                project: "/tmp/demo".to_owned(),
                tls: false,
                managed_listener: None,
                registered: OffsetDateTime::parse(
                    "2026-04-16T10:00:00Z",
                    &time::format_description::well_known::Rfc3339,
                )
                .expect("valid RFC 3339 timestamp"),
            },
        )]
        .into_iter()
        .collect(),
    };
    let config = GatewayConfig::standard(PathBuf::from("/tmp/effigy/gateway"));
    let tls = gateway_tls_summary(&config, route_certificate_summary(&config, &table));

    let rendered = serde_json::to_string(&render_routes_json(&gateway_route_dashboard(
        &config, &table, &tls,
    )))
    .expect("json");
    assert!(rendered.contains("demo.test"));
    assert!(rendered.contains("\"project\":\"/tmp/demo\""));
    assert!(rendered.contains("\"cert_ready\":false"));
    assert!(
        rendered.contains("\"registered\":\"2026-04-16T10:00:00Z\""),
        "{rendered}"
    );
}

fn started_status(proxy_port: u16) -> GatewayStatus {
    GatewayStatus {
        pid: 1234,
        dns_addr: "127.0.0.1:15353".parse().expect("dns"),
        proxy_addr: format!("127.0.0.1:{proxy_port}").parse().expect("proxy"),
        https_addr: Some("127.0.0.1:443".parse().expect("https")),
        route_count: 0,
        routes: Vec::new(),
        binary_version: Some("v0.3.2+local.test".to_owned()),
    }
}

#[test]
fn render_gateway_up_text_carries_the_state_dir_and_each_warning() {
    let config = GatewayConfig::standard(PathBuf::from("/tmp/effigy/gateway"));
    let cases: &[(&[&str], &[&str])] = &[
        (
            &[],
            &[
                "gateway started",
                "/tmp/effigy/gateway",
                "https: 127.0.0.1:443",
                "binary_version: v0.3.2+local.test",
            ],
        ),
        (
            &["resolver setup skipped"],
            &["[warn] resolver setup skipped"],
        ),
    ];
    for (warnings, needles) in cases {
        let warnings = warnings.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        let rendered = render_gateway_up_result(
            &config,
            GatewayUpState::Started(started_status(8080)),
            &tls_summary(),
            &warnings,
            false,
        )
        .expect("render");
        for needle in *needles {
            assert!(rendered.contains(needle), "{needle}: {rendered}");
        }
    }
}

#[test]
fn probe_state_resolver_cases() {
    // Unknown stays an error: an unavailable probe never reads as stopped.
    let dir = tempfile::tempdir().expect("probe fixture");
    let config = GatewayConfig::standard(dir.path().to_path_buf());
    assert!(
        resolve_gateway_status_for_config(
            &config,
            Err(effigy_gateway::GatewayError::ProcessStateUnknown { pid: 4242 }),
        )
        .is_err(),
        "an unavailable probe must not resolve to a stopped gateway"
    );
    // A confirmed absence is a stopped gateway.
    assert!(matches!(
        resolve_gateway_status_for_config(&config, Err(effigy_gateway::GatewayError::NotRunning)),
        Ok(None)
    ));
    // A confirmed running gateway keeps its pid.
    let (_dir, status) = gateway_status_fixture(4242);
    let pid_path = status.snapshot.pid_path().to_path_buf();
    let config =
        GatewayConfig::standard(pid_path.parent().expect("gateway directory").to_path_buf());
    let resolved =
        resolve_gateway_status_for_config(&config, Ok(status)).expect("running status resolves");
    assert_eq!(resolved.map(|status| status.pid), Some(4242));
}

#[test]
fn gateway_status_match_rejects_missing_binary_identity() {
    let missing = GatewayStatus {
        pid: 1234,
        dns_addr: "127.0.0.1:15353".parse().expect("dns"),
        proxy_addr: "127.0.0.1:80".parse().expect("proxy"),
        https_addr: Some("127.0.0.1:443".parse().expect("https")),
        route_count: 0,
        routes: Vec::new(),
        binary_version: None,
    };

    assert!(!gateway_status_matches_current_binary(&missing));
}

#[test]
fn normalize_gateway_daemon_output_drops_error_block_prefix() {
    let rendered = normalize_gateway_daemon_output(
            "[error] Task failed\n  HTTP proxy failed to bind on 127.0.0.1:80: Permission denied (os error 13)",
        );
    assert!(!rendered.contains("[error] Task failed"));
    assert!(rendered.contains("Permission denied"));
    assert!(rendered.contains("requires elevated privileges"));
}

#[test]
fn prepare_gateway_state_leaves_endpoint_import_to_the_writer() {
    let root = tempfile::tempdir().expect("fresh private root");
    let config = GatewayConfig::standard(root.path().join("gateway"));
    prepare_gateway_state_for_elevated_run(&config).expect("prepare");

    assert!(config.tls.as_ref().expect("TLS config").certs_dir.is_dir());
    assert!(
        !effigy_gateway::endpoint_store::EndpointStore::for_routes(&config.route_table_path)
            .database_path()
            .exists()
    );
    assert!(!config.route_table_path.exists());
}

#[test]
fn gateway_tcp_bind_conflicts_lists_only_divergent_targets() {
    let route = |domain: &str, target: &str| {
        (
            domain.to_owned(),
            Route {
                domain: domain.to_owned(),
                target: None,
                dns_ip: Some("127.1.0.7".parse().expect("ip")),
                tcp_port: Some(5432),
                tcp_target: Some(target.to_owned()),
                source: RouteSource::Container,
                project: "/tmp/app".to_owned(),
                tls: false,
                managed_listener: None,
                registered: OffsetDateTime::now_utc(),
            },
        )
    };
    let table = RouteTable {
        revision: 0,
        routes: [
            route("postgres.one.test", "127.0.0.1:15432"),
            route("postgres.two.test", "127.0.0.1:25432"),
        ]
        .into_iter()
        .collect(),
    };
    let conflicts = gateway_tcp_bind_conflicts(&table);
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].bind_port, 5432);
    assert_eq!(conflicts[0].routes.len(), 2);

    let matching = RouteTable {
        revision: 0,
        routes: [
            route("postgres.one.test", "127.0.0.1:15432"),
            route("postgres.two.test", "127.0.0.1:15432"),
        ]
        .into_iter()
        .collect(),
    };
    assert!(gateway_tcp_bind_conflicts(&matching).is_empty());
}

fn tcp_alias_route(domain: &str, tcp_target: Option<&str>) -> (String, Route) {
    (
        domain.to_owned(),
        Route {
            domain: domain.to_owned(),
            target: None,
            dns_ip: Some("127.1.0.9".parse().expect("ip")),
            tcp_port: Some(5432),
            tcp_target: tcp_target.map(str::to_owned),
            source: RouteSource::Container,
            project: "/tmp/owner".to_owned(),
            tls: false,
            managed_listener: None,
            registered: OffsetDateTime::now_utc(),
        },
    )
}

#[test]
fn gateway_tcp_alias_unbound_routes_flags_missing_and_invalid_fallbacks() {
    let table = RouteTable {
        revision: 0,
        routes: [
            tcp_alias_route("healthy.test", Some("127.0.0.1:15432")),
            tcp_alias_route("missing.test", None),
            tcp_alias_route("broken.test", Some("not-a-socket")),
            (
                "http.test".to_owned(),
                Route {
                    domain: "http.test".to_owned(),
                    target: Some("127.0.0.1:18080".to_owned()),
                    dns_ip: None,
                    tcp_port: None,
                    tcp_target: None,
                    source: RouteSource::Container,
                    project: "/tmp/owner".to_owned(),
                    tls: false,
                    managed_listener: None,
                    registered: OffsetDateTime::now_utc(),
                },
            ),
        ]
        .into_iter()
        .collect(),
    };

    let unbound = gateway_tcp_alias_unbound_routes(&table);

    assert_eq!(unbound.len(), 2);
    assert_eq!(unbound[0].domain, "broken.test");
    assert!(unbound[0].reason.contains("invalid mapped-port fallback"));
    assert_eq!(unbound[1].domain, "missing.test");
    assert!(unbound[1].reason.contains("missing mapped-port fallback"));

    // The rendered lines name each alias and its fallback socket or
    // `<missing>` (the unbound_lines row folded in here).
    let lines = render_gateway_tcp_alias_unbound_lines(&unbound);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("`broken.test`"), "{}", lines[0]);
    assert!(lines[0].contains("not-a-socket"), "{}", lines[0]);
    assert!(lines[1].contains("`missing.test`"), "{}", lines[1]);
    assert!(lines[1].contains("127.1.0.9:5432"), "{}", lines[1]);
    assert!(lines[1].contains("<missing>"), "{}", lines[1]);
}

fn gateway_status_fixture(pid: u32) -> (tempfile::TempDir, VerifiedGatewayStatus) {
    let dir = tempfile::tempdir().expect("fixture directory");
    let pid_path = dir.path().join("gateway.pid");
    let start_identity = if cfg!(target_os = "macos") {
        serde_json::json!({"platform":"macos","start_seconds":1,"start_microseconds":0})
    } else {
        serde_json::json!({"platform":"linux","start_ticks":1})
    };
    std::fs::write(&pid_path, pid.to_string()).expect("write fixture PID");
    let identity_path = pid_path.with_extension("identity");
    std::fs::write(
        &identity_path,
        serde_json::to_vec(&serde_json::json!({
            "format_version": 1,
            "pid": pid,
            "boot_identity": "test-boot",
            "start_identity": start_identity,
        }))
        .expect("serialize fixture identity"),
    )
    .expect("write fixture identity");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&identity_path, std::fs::Permissions::from_mode(0o600))
            .expect("protect fixture identity");
    }
    let snapshot = identity::read_snapshot(&pid_path)
        .expect("read fixture snapshot")
        .expect("snapshot exists");
    (
        dir,
        VerifiedGatewayStatus {
            status: GatewayStatus {
                pid,
                dns_addr: "127.0.0.1:15353".parse().expect("dns"),
                proxy_addr: "127.0.0.1:80".parse().expect("proxy"),
                https_addr: Some("127.0.0.1:443".parse().expect("https")),
                route_count: 0,
                routes: Vec::new(),
                binary_version: Some("v0.3.2+local.test".to_owned()),
            },
            snapshot,
        },
    )
}

#[test]
fn probe_state_up_refuses_unknown_without_starting_a_replacement() {
    // `run_gateway_up` only reaches `spawn_gateway_daemon` after
    // `inspect_existing_gateway` returns `Absent`, so a
    // `GatewayProcessProbe::Unknown` must surface as `Err`.
    let dir = tempfile::tempdir().expect("private unknown-state fixture");
    let config = GatewayConfig::standard(dir.path().to_path_buf());
    let unknown = inspect_existing_gateway(
        &config,
        Err(effigy_gateway::GatewayError::ProcessStateUnknown { pid: 4242 }),
    );
    assert!(
        unknown.is_err(),
        "up must not start a replacement when the probe is unknown"
    );

    let stopped = inspect_existing_gateway(&config, Err(effigy_gateway::GatewayError::NotRunning));
    assert!(matches!(stopped, Ok(ExistingGateway::Absent)));
}

#[cfg(unix)]
#[test]
fn gateway_identity_legacy_records_refused_by_status_up_down_and_managed_start() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    // The gateway library's operator fence requires an explicit fixture mark.
    // This proof must not depend on nextest supplying its own ambient marker.
    let _fixture = crate::contract_test_support::EnvGuard::set_many(&[(
        "EFFIGY_TEST_GATEWAY_LEGACY_FIXTURE",
        Some("1".to_owned()),
    )]);
    struct OwnedChild(std::process::Child);

    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                let _ = self.0.kill();
            }
            let _ = self.0.wait();
        }
    }

    // Shared four-way refusal probe: status, up, down and managed start must
    // all refuse the legacy record without running or staging anything.
    fn assert_legacy_refused(
        gateway_home: &std::path::Path,
        marker: &std::path::Path,
        status_ok: bool,
    ) {
        if status_ok {
            let status = run_gateway_status(false).expect("bounded migration diagnosis");
            assert!(status.contains("gateway setup"), "{status}");
        } else {
            let status = run_gateway_status(false)
                .expect_err("status must refuse the legacy record")
                .to_string();
            assert!(
                status.contains("version") || status.contains("unsafe"),
                "{status}"
            );
        }
        let up = run_gateway_up_with_config(&gateway_config().expect("gateway config"), false)
            .expect_err("up must refuse the legacy record")
            .to_string();
        let down = run_gateway_down(false)
            .expect_err("down must refuse the legacy record")
            .to_string();
        let command = format!("touch '{}'", marker.display());
        let managed = gateway_up_for_managed_task(&command)
            .expect_err("managed start must refuse the legacy record")
            .to_string();
        for message in [&up, &down, &managed] {
            assert!(message.contains("private gateway root"), "{message}");
        }
        assert!(!marker.exists(), "managed startup command must not run");
        assert!(
            !gateway_home.join("routes.json").exists(),
            "up must not stage elevated state before refusing legacy identity"
        );
    }

    // Row 1: an active legacy record (live PID, version, no identity).
    {
        let root = tempfile::tempdir().expect("private fixture directory");
        let home = root.path().join("home");
        let gateway_home = home.join(GATEWAY_DIR_NAME);
        std::fs::create_dir_all(&gateway_home).expect("create private gateway directory");
        let _home_guard = set_test_gateway_home(&home);

        let mut child = OwnedChild(
            std::process::Command::new("sleep")
                .arg("60")
                .spawn()
                .expect("start private process fixture"),
        );
        let pid_path = gateway_home.join("gateway.pid");
        let version_path = gateway_home.join("gateway.version");
        let identity_path = gateway_home.join("gateway.identity");
        std::fs::write(&pid_path, child.0.id().to_string()).expect("write legacy PID record");
        std::fs::write(&version_path, "v0.13.1+local.6774846\n")
            .expect("write legacy version record");
        let before_pid = std::fs::read(&pid_path).expect("read PID fixture");
        let before_version = std::fs::read(&version_path).expect("read version fixture");

        let status_json = run_gateway_status(true).expect("JSON migration diagnosis");
        assert!(status_json.contains("setup_required"));
        assert_legacy_refused(&gateway_home, &root.path().join("managed-start-ran"), true);

        assert_eq!(std::fs::read(&pid_path).expect("PID remains"), before_pid);
        assert_eq!(
            std::fs::read(&version_path).expect("version remains"),
            before_version
        );
        assert!(!identity_path.exists(), "no identity may be synthesized");
        assert!(child.0.try_wait().expect("probe private child").is_none());
    }

    // Row 2: a version-only record with no live process behind it.
    {
        let root = tempfile::tempdir().expect("private fixture directory");
        let home = root.path().join("home");
        let gateway_home = home.join(GATEWAY_DIR_NAME);
        std::fs::create_dir_all(&gateway_home).expect("create private gateway directory");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gateway_home, std::fs::Permissions::from_mode(0o700))
                .expect("restrict private gateway directory");
        }
        let _home_guard = set_test_gateway_home(&home);
        let version_path = gateway_home.join("gateway.version");
        let pid_path = gateway_home.join("gateway.pid");
        let identity_path = gateway_home.join("gateway.identity");
        std::fs::write(&version_path, "v0.13.1+local.version-only\n").expect("write version-only");
        let before_version = std::fs::read(&version_path).expect("read version fixture");

        assert_legacy_refused(&gateway_home, &root.path().join("managed-start-ran"), false);

        assert!(
            !pid_path.exists(),
            "start must not publish a PID over version-only"
        );
        assert!(!identity_path.exists(), "no identity may be synthesized");
        assert_eq!(
            std::fs::read(&version_path).expect("version remains"),
            before_version
        );
    }

    // Row 3: a version record that is a symlink to outside the gateway home.
    {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().expect("private fixture directory");
        let home = root.path().join("home");
        let gateway_home = home.join(GATEWAY_DIR_NAME);
        std::fs::create_dir_all(&gateway_home).expect("create private gateway directory");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&gateway_home, std::fs::Permissions::from_mode(0o700))
                .expect("restrict private gateway directory");
        }
        let _home_guard = set_test_gateway_home(&home);
        let version_path = gateway_home.join("gateway.version");
        let pid_path = gateway_home.join("gateway.pid");
        let outside = root.path().join("outside-version");
        std::fs::write(&outside, b"sentinel").expect("outside version target");
        symlink(&outside, &version_path).expect("symlink version record");

        assert_legacy_refused(&gateway_home, &root.path().join("managed-start-ran"), false);

        assert!(
            !pid_path.exists(),
            "start must not publish a PID over a symlink version"
        );
        assert_eq!(
            std::fs::read(&outside).expect("outside remains"),
            b"sentinel"
        );
        assert!(std::fs::symlink_metadata(&version_path)
            .expect("version symlink remains")
            .file_type()
            .is_symlink());
    }
}

#[cfg(unix)]
#[test]
fn gateway_up_preflight_does_not_mutate_before_lock() {
    let root = tempfile::tempdir().expect("private fixture directory");
    let home = root.path().join("home");
    let gateway_home = home.join(GATEWAY_DIR_NAME);
    std::fs::create_dir_all(&gateway_home).expect("create private gateway directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gateway_home, std::fs::Permissions::from_mode(0o700))
            .expect("restrict private gateway directory");
    }
    let _home_guard = set_test_gateway_home(&home);

    let mut child = OwnedChild(
        std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("start private process fixture"),
    );
    let pid = child.0.id();
    let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while server::probe_gateway_process(pid) != GatewayProcessProbe::Running {
        assert!(
            std::time::Instant::now() < ready_deadline,
            "private child was never observed running"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let live = identity::read_live_process_identity(pid).expect("live identity");
    let pid_path = gateway_home.join("gateway.pid");
    let version_path = gateway_home.join("gateway.version");
    let identity_path = gateway_home.join("gateway.identity");
    std::fs::write(&pid_path, pid.to_string()).expect("write PID record");
    std::fs::write(&version_path, "v0.13.1+local.test\n").expect("write mismatched version");
    std::fs::write(
        &identity_path,
        serde_json::to_vec(&serde_json::json!({
            "format_version": 1,
            "pid": pid,
            "boot_identity": live.boot_identity,
            "start_identity": live.start_identity,
        }))
        .expect("serialize identity"),
    )
    .expect("write identity");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&identity_path, std::fs::Permissions::from_mode(0o600))
            .expect("protect identity");
        std::fs::set_permissions(&pid_path, std::fs::Permissions::from_mode(0o600))
            .expect("protect PID");
        std::fs::set_permissions(&version_path, std::fs::Permissions::from_mode(0o600))
            .expect("protect version");
    }
    let before_pid = std::fs::read(&pid_path).expect("read PID");
    let before_version = std::fs::read(&version_path).expect("read version");
    let before_identity = std::fs::read(&identity_path).expect("read identity");
    let config = gateway_config().expect("config");

    let classified =
        inspect_existing_gateway(&config, verified_gateway_status_for_up(&config).status)
            .expect("unlocked classify");
    assert!(
        matches!(classified, ExistingGateway::Running(_)),
        "mismatched generation must be classified running"
    );
    assert!(
        child.0.try_wait().expect("probe private child").is_none(),
        "unlocked classify must not signal"
    );
    assert_eq!(std::fs::read(&pid_path).expect("PID"), before_pid);
    assert_eq!(
        std::fs::read(&version_path).expect("version"),
        before_version
    );
    assert_eq!(
        std::fs::read(&identity_path).expect("identity"),
        before_identity
    );
    assert!(
        !gateway_home.join("routes.json").exists(),
        "unlocked classify must not stage elevated state"
    );

    let _lock =
        effigy_gateway::transition_lock::GatewayTransitionLock::try_acquire(&config.pid_file_path)
            .expect("transition lock");
    match inspect_existing_gateway(&config, verified_gateway_status_for_up(&config).status)
        .expect("locked recheck")
    {
        ExistingGateway::Running(status) => {
            stop_existing_gateway(&status).expect("locked stop");
        }
        other => panic!("expected running mismatched generation, got {other:?}"),
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && child.0.try_wait().expect("reap probe").is_none()
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        child.0.try_wait().expect("reap").is_some(),
        "locked recheck must stop the mismatched generation"
    );
}

#[cfg(unix)]
#[test]
fn gateway_identity_legacy_replacement_reconciles_unknown_process_probes() {
    use nix::sys::signal::Signal;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    fn records(status: &VerifiedGatewayStatus) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let pid_path = status.snapshot.pid_path();
        let version_path = pid_path.with_extension("version");
        let identity_path = pid_path.with_extension("identity");
        (
            std::fs::read(pid_path).expect("PID record"),
            std::fs::read(version_path).expect("version record"),
            std::fs::read(identity_path).expect("identity record"),
        )
    }

    let (_failed_dir, failed) = gateway_status_fixture(4242);
    let failed_version = failed.snapshot.pid_path().with_extension("version");
    std::fs::write(&failed_version, "older-build\n").expect("write old build marker");
    let failed_before = records(&failed);
    let failed_config = GatewayConfig::standard(
        failed
            .snapshot
            .pid_path()
            .parent()
            .expect("gateway directory")
            .to_path_buf(),
    );
    let _failed_lock = effigy_gateway::transition_lock::GatewayTransitionLock::try_acquire(
        &failed_config.pid_file_path,
    )
    .expect("failed lock");
    let mut failed_process_states = VecDeque::from([GatewayProcessProbe::Running]);
    let failed_signals = RefCell::new(Vec::new());
    let failed_start = RefCell::new(false);
    let failed_result = stop_existing_gateway_with(&failed, |snapshot| {
        daemon::stop_gateway_process_with_test_control(
            snapshot.pid(),
            |_| {
                failed_process_states
                    .pop_front()
                    .unwrap_or(GatewayProcessProbe::Unknown)
            },
            || GatewayIdentityProbe::Matched,
            |_, signal| {
                failed_signals.borrow_mut().push(signal);
                Ok(())
            },
            |_| {},
        )
    });
    if failed_result.is_ok() {
        *failed_start.borrow_mut() = true;
    }
    assert!(
        failed_result.is_err(),
        "persistent unknown must refuse cleanup"
    );
    assert_eq!(*failed_signals.borrow(), [Signal::SIGTERM]);
    assert!(
        !*failed_start.borrow(),
        "unknown stop must not launch replacement"
    );
    assert_eq!(records(&failed), failed_before);

    let (_reconciled_dir, reconciled) = gateway_status_fixture(4243);
    let reconciled_version = reconciled.snapshot.pid_path().with_extension("version");
    std::fs::write(&reconciled_version, "older-build\n").expect("write old build marker");
    let reconciled_config = GatewayConfig::standard(
        reconciled
            .snapshot
            .pid_path()
            .parent()
            .expect("gateway directory")
            .to_path_buf(),
    );
    let _reconciled_lock = effigy_gateway::transition_lock::GatewayTransitionLock::try_acquire(
        &reconciled_config.pid_file_path,
    )
    .expect("reconciliation lock");
    let mut process_states = VecDeque::from([
        GatewayProcessProbe::Running,
        GatewayProcessProbe::Unknown,
        GatewayProcessProbe::ConfirmedAbsent,
    ]);
    let signals = RefCell::new(Vec::new());
    stop_existing_gateway_with(&reconciled, |snapshot| {
        daemon::stop_gateway_process_with_test_control(
            snapshot.pid(),
            |_| {
                process_states
                    .pop_front()
                    .unwrap_or(GatewayProcessProbe::Unknown)
            },
            || GatewayIdentityProbe::Matched,
            |_, signal| {
                signals.borrow_mut().push(signal);
                Ok(())
            },
            |_| {},
        )
    })
    .expect("confirmed absence must allow unchanged-record cleanup");
    assert_eq!(*signals.borrow(), [Signal::SIGTERM]);
    assert!(!reconciled.snapshot.pid_path().exists());
    assert!(!reconciled_version.exists());
    // A replacement start is only reachable behind the locked stop and
    // cleanup above; nothing else records its outcome here.
}

#[cfg(unix)]
#[test]
fn gateway_status_preflight_preserves_stale_records() {
    let root = tempfile::tempdir().expect("private fixture directory");
    let home = root.path().join("home");
    let gateway_home = home.join(GATEWAY_DIR_NAME);
    std::fs::create_dir_all(&gateway_home).expect("create private gateway directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gateway_home, std::fs::Permissions::from_mode(0o700))
            .expect("restrict private gateway directory");
    }
    let _home_guard = set_test_gateway_home(&home);
    let config = gateway_config().expect("config");
    let pid_path = config.pid_file_path.clone();
    let version_path = pid_path.with_extension("version");
    let identity_path = pid_path.with_extension("identity");
    std::fs::write(&pid_path, "4242\n").expect("write PID");
    std::fs::write(&version_path, "v0.13.1+local.test\n").expect("write version");
    let live = identity::read_live_process_identity(std::process::id()).expect("self identity");
    std::fs::write(
        &identity_path,
        serde_json::to_vec(&serde_json::json!({
            "format_version": 1,
            "pid": 4242,
            "boot_identity": live.boot_identity,
            "start_identity": live.start_identity,
        }))
        .expect("serialize identity"),
    )
    .expect("write identity");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&pid_path, std::fs::Permissions::from_mode(0o600))
            .expect("protect PID");
        std::fs::set_permissions(&version_path, std::fs::Permissions::from_mode(0o600))
            .expect("protect version");
        std::fs::set_permissions(&identity_path, std::fs::Permissions::from_mode(0o600))
            .expect("protect identity");
    }
    let before_pid = std::fs::read(&pid_path).expect("PID");
    let before_version = std::fs::read(&version_path).expect("version");
    let before_identity = std::fs::read(&identity_path).expect("identity");

    let classified = inspect_existing_gateway(&config, verified_gateway_status(&config))
        .expect("unlocked classify");
    assert!(
        matches!(classified, ExistingGateway::Absent),
        "confirmed-absent authenticated record must classify absent"
    );
    assert_eq!(std::fs::read(&pid_path).expect("PID"), before_pid);
    assert_eq!(
        std::fs::read(&version_path).expect("version"),
        before_version
    );
    assert_eq!(
        std::fs::read(&identity_path).expect("identity"),
        before_identity
    );
    assert!(
        !gateway_home.join("routes.json").exists(),
        "status preflight must not stage elevated state"
    );
}

#[cfg(unix)]
#[test]
fn gateway_up_for_managed_task_startup_notice_is_state_accurate() {
    assert!(managed_startup_notice(ManagedStartState::Stopped).contains("stopped"));
    let unverified = managed_startup_notice(ManagedStartState::Unverified);
    assert!(unverified.contains("starting"));
    assert!(!unverified.contains("down"), "{unverified}");
    assert!(!unverified.contains("stopped"), "{unverified}");
}

/// A fixture process or a test harness never drives the machine gateway; a
/// private root is the fixture's own, and an installed binary outside a fixture
/// keeps the operator's gateway lifecycle.
#[test]
fn only_an_installed_binary_outside_a_fixture_drives_the_machine_gateway() {
    assert!(!may_drive_the_operator_gateway(false, true, false));
    assert!(!may_drive_the_operator_gateway(false, false, true));
    assert!(!may_drive_the_operator_gateway(false, true, true));
    assert!(may_drive_the_operator_gateway(true, true, true));
    assert!(may_drive_the_operator_gateway(false, false, false));
}

/// A managed start uses the gateway that runs, whichever build started it: one
/// warning names both builds, nothing stops or replaces it, and the running
/// process keeps its PID (papercut 01530b7e).
#[cfg(unix)]
#[test]
fn managed_start_reuses_a_running_gateway_of_another_build() {
    let root = tempfile::tempdir().expect("private fixture directory");
    let home = root.path().join("home");
    let gateway_home = home.join(GATEWAY_DIR_NAME);
    std::fs::create_dir_all(&gateway_home).expect("create private gateway directory");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gateway_home, std::fs::Permissions::from_mode(0o700))
            .expect("restrict private gateway directory");
    }
    let _home_guard = set_test_gateway_home(&home);

    let mut child = OwnedChild(
        std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("start private process fixture"),
    );
    let pid = child.0.id();
    let ready_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while server::probe_gateway_process(pid) != GatewayProcessProbe::Running {
        assert!(
            std::time::Instant::now() < ready_deadline,
            "private child was never observed running"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let live = identity::read_live_process_identity(pid).expect("live identity");
    let pid_path = gateway_home.join("gateway.pid");
    let version_path = gateway_home.join("gateway.version");
    let identity_path = gateway_home.join("gateway.identity");
    std::fs::write(&pid_path, pid.to_string()).expect("write PID record");
    std::fs::write(&version_path, "v0.13.1+local.test\n").expect("write another build");
    std::fs::write(
        &identity_path,
        serde_json::to_vec(&serde_json::json!({
            "format_version": 1,
            "pid": pid,
            "boot_identity": live.boot_identity,
            "start_identity": live.start_identity,
        }))
        .expect("serialize identity"),
    )
    .expect("write identity");
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&pid_path, &version_path, &identity_path] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .expect("protect record");
        }
    }

    let config = gateway_config().expect("config");
    let running = verified_gateway_status_for_up(&config)
        .status
        .expect("a running gateway is observable");
    let note = gateway_build_mismatch_warning(running.status.binary_version.as_deref())
        .expect("another build is named");
    assert!(
        note.contains("v0.13.1+local.test"),
        "warning must name the running build: {note}"
    );
    assert!(
        note.contains(effigy_core::build_info::active_version().as_str()),
        "warning must name this build: {note}"
    );
    assert!(
        note.contains("effigy gateway restart"),
        "warning must name the one reload command: {note}"
    );
    let before = [
        std::fs::read(&pid_path).expect("PID"),
        std::fs::read(&version_path).expect("version"),
        std::fs::read(&identity_path).expect("identity"),
    ];

    let marker = root.path().join("managed-start-ran");
    let command = format!("touch '{}'", marker.display());
    gateway_up_for_managed_task_with(&command, verified_gateway_status_for_up)
        .expect("a managed start must use the running gateway");

    assert!(
        !marker.exists(),
        "a managed start must not run its start command while a gateway runs"
    );
    assert_eq!(
        std::fs::read_to_string(&pid_path).expect("PID is preserved"),
        pid.to_string(),
        "the running gateway must keep its PID"
    );
    assert_eq!(std::fs::read(&pid_path).expect("PID"), before[0]);
    assert_eq!(std::fs::read(&version_path).expect("version"), before[1]);
    assert_eq!(std::fs::read(&identity_path).expect("identity"), before[2]);
    assert!(
        child.0.try_wait().expect("probe private child").is_none(),
        "the running gateway process must keep running"
    );
}

#[cfg(unix)]
const MANAGED_TTY_CASE_ENV: &str = "EFFIGY_TEST_GATEWAY_MANAGED_TTY_CASE";
#[cfg(unix)]
const MANAGED_TTY_ROOT_ENV: &str = "EFFIGY_TEST_GATEWAY_MANAGED_TTY_ROOT";
#[cfg(unix)]
const MANAGED_TTY_CHILD_TEST: &str =
    "runner::gateway_command::tests::gateway_up_for_managed_task_preserves_terminal_stdin_and_diagnostics";

/// The private-gateway subprocess transport keeps the operator terminal on stdin
/// for its fixture command, while
/// stdout/stderr stay captured for diagnostics. Noninteractive control must
/// refuse without running the replacement body.
///
/// The test binary re-execs itself under a private PTY (interactive case) or
/// with a null stdin (noninteractive controls) so the transport under test is
/// the real production `sh -lc` child, not a boolean stand-in.
#[cfg(unix)]
#[test]
fn gateway_up_for_managed_task_preserves_terminal_stdin_and_diagnostics() {
    if let Ok(case) = std::env::var(MANAGED_TTY_CASE_ENV) {
        run_managed_tty_child_case(&case);
        return;
    }

    let interactive_root = tempfile::tempdir().expect("private fixture directory");
    let mut session = ManagedTtySession::spawn("interactive", interactive_root.path());
    let status = session.wait_for_exit(std::time::Duration::from_secs(30));
    assert!(
        status.success(),
        "interactive managed child failed: {}",
        session.output_text()
    );
    assert!(
        interactive_root.path().join("managed-started").exists(),
        "interactive child must run the fixture with a terminal on stdin"
    );
    assert!(
        !session.output_text().contains(" is down"),
        "startup text must not call the managed start simply down: {}",
        session.output_text()
    );

    for case in [
        "noninteractive-refuse",
        "noninteractive-stderr",
        "noninteractive-stdout",
    ] {
        let root = tempfile::tempdir().expect("private fixture directory");
        let output = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", MANAGED_TTY_CHILD_TEST, "--nocapture"])
            .env(MANAGED_TTY_CASE_ENV, case)
            .env(MANAGED_TTY_ROOT_ENV, root.path())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .expect("spawn noninteractive managed child");
        assert!(
            output.status.success(),
            "noninteractive case {case} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !root.path().join("managed-started").exists(),
            "noninteractive case {case} must not run the replacement body"
        );
    }
}

#[cfg(unix)]
fn run_managed_tty_child_case(case: &str) {
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    let root = PathBuf::from(std::env::var_os(MANAGED_TTY_ROOT_ENV).expect("fixture root"));
    let home = root.join("home");
    let gateway_home = home.join(GATEWAY_DIR_NAME);
    std::fs::create_dir_all(&gateway_home).expect("create private gateway directory");
    std::fs::set_permissions(&gateway_home, std::fs::Permissions::from_mode(0o700))
        .expect("restrict private gateway directory");
    let _home_guard = set_test_gateway_home(&home);

    let marker = root.join("managed-started");
    if case == "noninteractive-refuse" {
        // A present but unusable identity makes the preflight Unknown - the
        // same class a declined or noninteractive elevated identity read
        // produces. The managed lifecycle must refuse before launching.
        let pid_path = gateway_home.join("gateway.pid");
        let identity_path = gateway_home.join("gateway.identity");
        std::fs::write(&pid_path, "4242").expect("write PID record");
        std::fs::write(&identity_path, b"{broken").expect("write malformed identity record");
        std::fs::set_permissions(&pid_path, std::fs::Permissions::from_mode(0o600))
            .expect("protect PID record");
        std::fs::set_permissions(&identity_path, std::fs::Permissions::from_mode(0o600))
            .expect("protect identity record");
    }
    let script = root.join("fixture-gateway-up.sh");
    let body = match case {
        "interactive" => format!(
            "#!/bin/sh\nif [ -t 0 ]; then\n  : > '{marker}'\n  printf 'fixture gateway up observed a terminal\\n'\n  exit 0\nfi\nprintf 'fixture gateway up refused: no terminal\\n' >&2\nexit 3\n",
            marker = marker.display()
        ),
        "noninteractive-refuse" => format!(
            "#!/bin/sh\n: > '{marker}'\nexit 0\n",
            marker = marker.display()
        ),
        "noninteractive-stderr" => {
            "#!/bin/sh\nprintf 'fixture gateway up refused: no terminal\\n' >&2\nexit 3\n".to_owned()
        }
        "noninteractive-stdout" => {
            "#!/bin/sh\nprintf 'fixture gateway up refused stdout diagnostic\\n'\nexit 7\n"
                .to_owned()
        }
        other => panic!("unknown managed tty case {other}"),
    };
    std::fs::write(&script, body).expect("write fixed fixture executable");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("make fixture executable");
    let command = format!("'{}'", script.display());
    let result = gateway_up_for_managed_task_with(&command, verified_gateway_status_for_up);
    match case {
        "interactive" => {
            result.expect("interactive managed start must succeed");
            assert!(
                marker.exists(),
                "fixture must observe the inherited terminal"
            );
        }
        "noninteractive-refuse" => {
            result.expect("an unavailable observation warns and proceeds");
            assert!(
                !marker.exists(),
                "managed start must not launch the replacement command after an \
                 unknown/declined identity read"
            );
        }
        "noninteractive-stderr" => {
            let error = result
                .expect_err("noninteractive managed start must refuse")
                .to_string();
            assert!(
                error.contains("fixture gateway up refused: no terminal"),
                "captured stderr diagnostic missing: {error}"
            );
            assert!(
                !marker.exists(),
                "refused start must not run the fixture body"
            );
        }
        "noninteractive-stdout" => {
            let error = result
                .expect_err("noninteractive managed start must refuse")
                .to_string();
            assert!(
                error.contains("fixture gateway up refused stdout diagnostic"),
                "captured stdout diagnostic missing: {error}"
            );
            assert!(
                !marker.exists(),
                "refused start must not run the fixture body"
            );
        }
        _ => unreachable!("validated above"),
    }
}

#[cfg(unix)]
struct ManagedTtySession {
    child: std::process::Child,
    master: std::fs::File,
    output: Vec<u8>,
}

#[cfg(unix)]
impl ManagedTtySession {
    fn spawn(case: &str, root: &std::path::Path) -> Self {
        let window = nix::pty::Winsize {
            ws_row: 24,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = nix::pty::openpty(Some(&window), None).expect("open private PTY");
        let master = std::fs::File::from(pty.master);
        let slave = std::fs::File::from(pty.slave);
        let stdin = slave.try_clone().expect("clone PTY stdin");
        let stdout = slave.try_clone().expect("clone PTY stdout");
        let stderr = slave.try_clone().expect("clone PTY stderr");
        let child = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", MANAGED_TTY_CHILD_TEST, "--nocapture"])
            .env(MANAGED_TTY_CASE_ENV, case)
            .env(MANAGED_TTY_ROOT_ENV, root)
            .stdin(std::process::Stdio::from(stdin))
            .stdout(std::process::Stdio::from(stdout))
            .stderr(std::process::Stdio::from(stderr))
            .spawn()
            .expect("spawn managed tty child under a private PTY");
        drop(slave);
        Self {
            child,
            master,
            output: Vec::new(),
        }
    }

    fn wait_for_exit(&mut self, timeout: std::time::Duration) -> std::process::ExitStatus {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let mut poll_fd = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `poll` receives one initialized descriptor record and a
            // valid count; the record's lifetime covers the call.
            let _ = unsafe { libc::poll(&mut poll_fd, 1, 50) };
            if poll_fd.revents & libc::POLLIN != 0 {
                let mut buffer = [0_u8; 4096];
                match self.master.read(&mut buffer) {
                    Ok(0) => {}
                    Ok(read) => self.output.extend_from_slice(&buffer[..read]),
                    Err(error) if error.raw_os_error() == Some(libc::EIO) => {}
                    Err(error) => panic!("read managed tty output: {error}"),
                }
            }
            if let Some(status) = self.child.try_wait().expect("poll managed tty child") {
                self.drain();
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "managed tty child did not exit: {}",
                self.output_text()
            );
        }
    }

    fn drain(&mut self) {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        loop {
            let mut poll_fd = libc::pollfd {
                fd: self.master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `poll` receives one initialized descriptor record and a
            // valid count; the record's lifetime covers the call.
            let _ = unsafe { libc::poll(&mut poll_fd, 1, 50) };
            if poll_fd.revents & libc::POLLIN == 0 {
                return;
            }
            let mut buffer = [0_u8; 4096];
            match self.master.read(&mut buffer) {
                Ok(0) => return,
                Ok(read) => self.output.extend_from_slice(&buffer[..read]),
                Err(error) if error.raw_os_error() == Some(libc::EIO) => return,
                Err(error) => panic!("drain managed tty output: {error}"),
            }
        }
    }

    fn output_text(&self) -> String {
        String::from_utf8_lossy(&self.output).into_owned()
    }
}

#[cfg(unix)]
#[test]
fn permission_reuse_denied_reader_stays_unknown_and_preserves_records() {
    let (_dir, verified) = gateway_status_fixture(4242);
    let record = verified.snapshot.record().unwrap().clone();
    let pid_path = verified.snapshot.pid_path().to_path_buf();
    let identity_path = pid_path.with_extension("identity");
    let before_pid = std::fs::read(&pid_path).expect("PID fixture");
    let before_identity = std::fs::read(&identity_path).expect("identity fixture");

    // Local kernel denies access and the bounded reader is declined or
    // unavailable: the generation stays unknown, never running or stopped.
    for unavailable in [None, Some(GatewayIdentityProbe::PermissionDenied)] {
        let result = gateway_identity_probe_with(
            &record,
            &verified.snapshot,
            |_| GatewayIdentityProbe::PermissionDenied,
            |_, _, _| unavailable,
        );
        assert_eq!(result, GatewayIdentityProbe::Unknown);
    }
    assert_eq!(std::fs::read(&pid_path).expect("PID preserved"), before_pid);
    assert_eq!(
        std::fs::read(&identity_path).expect("identity preserved"),
        before_identity
    );

    // A positively verified matching generation reuses without signals or
    // replacement; a substituted record never reaches elevation.
    let matched = gateway_identity_probe_with(
        &record,
        &verified.snapshot,
        |_| GatewayIdentityProbe::PermissionDenied,
        |_, _, _| Some(GatewayIdentityProbe::Matched),
    );
    assert_eq!(matched, GatewayIdentityProbe::Matched);
    let (_other_dir, other) = gateway_status_fixture(9999);
    let substituted = other.snapshot.record().unwrap().clone();
    let refused = gateway_identity_probe_with(
        &substituted,
        &verified.snapshot,
        |_| GatewayIdentityProbe::PermissionDenied,
        |_, _, _| panic!("substituted records must not invoke elevation"),
    );
    assert_eq!(refused, GatewayIdentityProbe::Unknown);
}

#[cfg(unix)]
#[test]
fn permission_reuse_diagnosis_hint_distinguishes_gates_without_raw_leak() {
    // Self-reference makes production diagnosis skip native probes.
    // Keep typed denial coverage without touching an arbitrary host PID.
    let pid = std::process::id();
    let dir = tempfile::tempdir().expect("diagnosis fixture");
    let config = GatewayConfig::standard(dir.path().to_path_buf());
    std::fs::write(&config.pid_file_path, format!("{pid}\n")).expect("write fixture PID");
    let start_identity = if cfg!(target_os = "macos") {
        serde_json::json!({"platform":"macos","start_seconds":1,"start_microseconds":0})
    } else {
        serde_json::json!({"platform":"linux","start_ticks":1})
    };
    std::fs::write(
        config.pid_file_path.with_extension("identity"),
        serde_json::to_vec(&serde_json::json!({
            "format_version": 1,
            "pid": pid,
            "boot_identity": "test-boot",
            "start_identity": start_identity,
        }))
        .expect("serialize fixture identity"),
    )
    .expect("write fixture identity");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            config.pid_file_path.with_extension("identity"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("protect fixture identity");
    }
    let error = resolve_gateway_status_for_config(
        &config,
        Err(effigy_gateway::GatewayError::ProcessStateUnknown { pid }),
    )
    .expect_err("unknown stays an error");
    let message = error.to_string();
    assert!(message.contains("cannot determine gateway state"));
    assert!(message.contains(
        "current diagnosis: record=self-reference process=not-probed identity=not-checked"
    ));
    assert!(message.contains("no signal was sent"));
    assert!(message.contains("left in place for reconciliation"));
    // Labels only: no raw ps bytes, digests, paths, or credentials.
    assert!(!message.contains("digest"));
    assert!(!message.contains("target_digest"));
    assert!(!message.contains("argv"));
    assert!(message.len() < 4096, "diagnosis stays bounded");

    // Confirmed absence still resolves to stopped, not unknown.
    let stopped =
        resolve_gateway_status_for_config(&config, Err(effigy_gateway::GatewayError::NotRunning))
            .expect("absence resolves");
    assert!(stopped.is_none());
}

#[cfg(unix)]
#[test]
fn permission_reuse_headless_flag_grants_no_privilege_and_implies_no_tty() {
    // The headless UI flag selects the managed runtime, not privilege: the
    // bounded reader still requires a real terminal on stdin, and elevation
    // selection still refuses root/escalated callers the same way.
    let digest = "a".repeat(64);
    let target = "b".repeat(64);
    assert!(!elevation::identity_reader_invocation_allowed_for_test(
        false, &digest, &target
    ));
    assert!(elevation::identity_reader_invocation_allowed_for_test(
        true, &digest, &target
    ));
    assert!(!elevation::identity_reader_invocation_allowed_for_test(
        true, "short", &target
    ));
    // Setting the managed headless marker must not change the gate.
    let _env = crate::contract_test_support::EnvGuard::set_many(&[(
        "EFFIGY_MANAGED_HEADLESS",
        Some("1".to_owned()),
    )]);
    let gated = elevation::identity_reader_invocation_allowed_for_test(false, &digest, &target);
    assert!(!gated, "headless flag must not grant noninteractive reads");
}
#[test]
fn permission_reuse_managed_unavailable_observations_warn_and_proceed_without_launch() {
    let root = tempfile::tempdir().unwrap();
    let _home = set_test_gateway_home(root.path());
    let marker = root.path().join("started");
    for denied in [false, true] {
        gateway_up_for_managed_task_with(&format!("touch '{}'", marker.display()), |_| {
            GatewayUpStatusProbe {
                status: Err(effigy_gateway::GatewayError::ProcessStateUnknown {
                    pid: std::process::id(),
                }),
                identity_permission_denied: denied,
            }
        })
        .unwrap();
        assert!(!marker.exists());
    }
}

/// A positively stopped gateway is started through the managed command. The
/// container `up` path runs this before it registers any route, so a gateway
/// that a route withdrawal or reboot left down comes back first (effigy#480).
#[test]
fn managed_start_launches_the_gateway_when_it_is_positively_stopped() {
    let root = tempfile::tempdir().unwrap();
    let _home = set_test_gateway_home(root.path());
    let marker = root.path().join("started");
    gateway_up_for_managed_task_with(&format!("touch '{}'", marker.display()), |_| {
        GatewayUpStatusProbe {
            status: Err(effigy_gateway::GatewayError::NotRunning),
            identity_permission_denied: false,
        }
    })
    .unwrap();
    assert!(marker.exists(), "a stopped gateway must be started");
}

fn machine_probe(
    status: Result<VerifiedGatewayStatus, effigy_gateway::GatewayError>,
) -> GatewayUpStatusProbe {
    GatewayUpStatusProbe {
        status,
        identity_permission_denied: false,
    }
}

fn verified_running_start() -> ManagedStartOutcome {
    ManagedStartOutcome {
        status: "running",
        ready: true,
        reason: None,
    }
}

/// The machine gateway is what `container up` starts. A positively stopped
/// machine gateway starts once through the operator lifecycle, after the same
/// preflight every managed start runs. The live machine gateway is never
/// touched: both starts are injected (effigy#480).
#[test]
fn managed_start_for_the_machine_gateway_takes_the_operator_start_when_stopped() {
    let root = tempfile::tempdir().unwrap();
    let _home = set_test_gateway_home(root.path());
    let config = gateway_config().expect("config");
    assert!(
        !config.is_private(),
        "the machine gateway is not a private root"
    );
    let starts = std::cell::Cell::new(0);
    managed_gateway_up(
        &config,
        "touch never-run",
        |_| {
            starts.set(starts.get() + 1);
            Ok(verified_running_start())
        },
        |_| machine_probe(Err(effigy_gateway::GatewayError::NotRunning)),
    )
    .unwrap();
    assert_eq!(
        starts.get(),
        1,
        "the stopped machine gateway starts once through the operator"
    );
}

/// A refused operator start is an error for `container up`, never a silent
/// success claim.
#[test]
fn managed_start_for_the_machine_gateway_surfaces_a_refused_operator_start() {
    let root = tempfile::tempdir().unwrap();
    let _home = set_test_gateway_home(root.path());
    let config = gateway_config().expect("config");
    let refused = managed_gateway_up(
        &config,
        "touch never-run",
        |_| Err(RunnerError::task_invocation("operator start refused")),
        |_| machine_probe(Err(effigy_gateway::GatewayError::NotRunning)),
    );
    assert!(
        refused.is_err(),
        "a refused operator start must fail `container up`"
    );
}

/// A start the operator lifecycle ran without verifying a ready gateway is a
/// refusal: `container up` never registers routes behind an unverified
/// identity, and the status it did observe is named (effigy#480).
#[test]
fn managed_start_for_the_machine_gateway_refuses_an_unverified_start_outcome() {
    let root = tempfile::tempdir().unwrap();
    let _home = set_test_gateway_home(root.path());
    let config = gateway_config().expect("config");
    let refused = managed_gateway_up(
        &config,
        "touch never-run",
        |_| {
            Ok(ManagedStartOutcome {
                status: "unknown",
                ready: false,
                reason: Some("gateway observation unknown: no owner".to_owned()),
            })
        },
        |_| machine_probe(Err(effigy_gateway::GatewayError::NotRunning)),
    )
    .expect_err("an unverified start is never claimed up");
    let message = refused.to_string();
    assert!(message.contains("did not verify a running gateway"));
    assert!(message.contains("operator status `unknown`"));
    assert!(message.contains("gateway observation unknown"));
    assert!(message.contains("effigy gateway status"));
}

/// A machine gateway whose identity cannot be verified is never started by a
/// managed start, and the start reports that gap instead of claiming the
/// gateway up (effigy#480).
#[test]
fn managed_start_for_the_machine_gateway_never_starts_an_unverifiable_gateway() {
    let root = tempfile::tempdir().unwrap();
    let _home = set_test_gateway_home(root.path());
    let config = gateway_config().expect("config");
    let starts = std::cell::Cell::new(0);
    managed_gateway_up(
        &config,
        "touch never-run",
        |_| {
            starts.set(starts.get() + 1);
            Ok(verified_running_start())
        },
        |_| {
            machine_probe(Err(effigy_gateway::GatewayError::ProcessStateUnknown {
                pid: std::process::id(),
            }))
        },
    )
    .expect("an ambiguous observation warns and proceeds without a start");
    assert_eq!(starts.get(), 0, "an unverifiable gateway is never started");
}

/// An unreadable or malformed identity is not a positive absence: the managed
/// start defers to the operator lifecycle, and the observation that lifecycle
/// reports is checked. A start that did not verify a ready gateway refuses
/// instead of proceeding as a running gateway (effigy#480).
#[test]
fn managed_start_for_the_machine_gateway_checks_the_operator_observation_for_an_unreadable_identity(
) {
    let root = tempfile::tempdir().unwrap();
    let _home = set_test_gateway_home(root.path());
    let config = gateway_config().expect("config");
    let lifecycle = std::cell::Cell::new(0);
    let refused = managed_gateway_up(
        &config,
        "touch never-run",
        |_| {
            lifecycle.set(lifecycle.get() + 1);
            Ok(ManagedStartOutcome {
                status: "unknown",
                ready: false,
                reason: Some("gateway observation unknown: identity unreadable".to_owned()),
            })
        },
        |_| {
            machine_probe(Err(effigy_gateway::GatewayError::Io(
                std::io::Error::other("identity unreadable"),
            )))
        },
    )
    .expect_err("an unreadable identity is never a running claim");
    assert_eq!(
        lifecycle.get(),
        1,
        "the operator lifecycle decides the start"
    );
    let message = refused.to_string();
    assert!(message.contains("did not verify a running gateway"));
    assert!(message.contains("operator status `unknown`"));
}

/// A legacy numeric-only identity is deferred to the operator lifecycle, whose
/// explicit refusal reaches `container up`; no start body runs (effigy#480).
#[test]
fn managed_start_for_the_machine_gateway_defers_a_legacy_identity_refusal() {
    let root = tempfile::tempdir().unwrap();
    let _home = set_test_gateway_home(root.path());
    let config = gateway_config().expect("config");
    let lifecycle = std::cell::Cell::new(0);
    let refused = managed_gateway_up(
        &config,
        "touch never-run",
        |_| {
            lifecycle.set(lifecycle.get() + 1);
            Err(RunnerError::task_invocation(
                "legacy gateway identity migration required; refusing the managed start",
            ))
        },
        |_| {
            machine_probe(Err(effigy_gateway::GatewayError::LegacyIdentityRequired {
                pid: 4242,
            }))
        },
    )
    .expect_err("a legacy identity is a refusal, never a start");
    assert!(refused.to_string().contains("legacy gateway identity"));
    assert_eq!(
        lifecycle.get(),
        1,
        "the operator lifecycle owns the refusal"
    );
}

/// Papercut 0694ef12: a headless caller cannot read a root-owned gateway's
/// identity. Status must keep that truth (`ok: false`, exit non-zero, status
/// unknown) and additionally expose the supported observation labels, so a
/// plan gates on `record=authenticated` + `process=running` + a recorded PID
/// instead of on exit 0.
#[test]
fn gateway_status_refusal_exposes_headless_observations_without_claiming_known() {
    use effigy_gateway::server::{
        GatewayIdentityOutcome, GatewayProcessProbe, GatewayRecordKind, GatewayStatusDiagnosis,
    };
    let diagnosis = GatewayStatusDiagnosis {
        pid: Some(75661),
        record: GatewayRecordKind::Authenticated,
        process_probe: Some(GatewayProcessProbe::Running),
        identity: GatewayIdentityOutcome::PermissionDenied,
    };
    let refusal = gateway_status_refusal_json(
        "gateway_status_unverified",
        "I/O error: identity is unreadable to this user",
        &diagnosis,
        unverified_gateway_recovery(),
    );
    assert_eq!(refusal["ok"], false);
    assert_eq!(refusal["exit_code"], 1);
    assert_eq!(refusal["status"], "unknown");
    assert_eq!(refusal["error"], "gateway_status_unverified");
    assert_eq!(refusal["pid"], 75661);
    assert_eq!(refusal["observations"]["record"], "authenticated");
    assert_eq!(refusal["observations"]["process"], "running");
    assert_eq!(refusal["observations"]["identity"], "permission-denied");
    assert_eq!(refusal["headless"]["satisfied"], true);
    assert_eq!(refusal["headless"]["requires_exit_zero"], false);
    assert!(refusal["headless"]["precondition"]
        .as_str()
        .expect("precondition text")
        .contains("record=authenticated"));

    // An unreadable record stays unknown: no PID, nothing probed, and the
    // headless gate stays unsatisfied (the unreadable_record row).
    let unreadable = GatewayStatusDiagnosis {
        pid: None,
        record: GatewayRecordKind::Unreadable,
        process_probe: None,
        identity: GatewayIdentityOutcome::NotChecked,
    };
    let denied = gateway_status_refusal_json(
        "gateway_status_unverified",
        "I/O error: permission denied",
        &unreadable,
        unverified_gateway_recovery(),
    );
    assert_eq!(denied["status"], "unknown");
    assert_eq!(denied["observations"]["record"], "unreadable");
    assert_eq!(denied["observations"]["process"], "not-probed");
    assert_eq!(denied["headless"]["satisfied"], false);
    assert_eq!(denied["pid"], serde_json::Value::Null);
}

/// The private status command renders the same structured refusal, so one
/// document shape carries the headless observations in both gateway modes.
#[cfg(unix)]
#[test]
fn private_status_json_refusal_carries_observation_labels() {
    let root = tempfile::tempdir().expect("private fixture directory");
    // A private state root must be its own canonical path with owner-only
    // permissions.
    let private_root = root.path().canonicalize().expect("canonical root");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&private_root, std::fs::Permissions::from_mode(0o700))
            .expect("owner-only private root");
    }
    let config = GatewayConfig::private(private_root);
    std::fs::create_dir_all(config.pid_file_path.parent().expect("gateway directory"))
        .expect("create gateway directory");
    std::fs::write(&config.pid_file_path, "4242").expect("legacy PID record");
    let error = resolve_status_for_status_command(&config, verified_gateway_status(&config), true)
        .expect_err("a legacy record is not a provable status");
    let rendered = error.rendered_output().expect("structured refusal");
    let refusal: serde_json::Value = serde_json::from_str(rendered).expect("status refusal JSON");
    assert_eq!(refusal["schema"], "effigy.gateway.status.v1");
    assert_eq!(refusal["ok"], false);
    assert_eq!(refusal["status"], "unknown");
    assert_eq!(refusal["error"], "legacy_identity_required", "{rendered}");
    assert_eq!(refusal["pid"], 4242);
    assert_eq!(refusal["observations"]["record"], "legacy-pid-only");
    assert_eq!(refusal["headless"]["satisfied"], false);
}

#[test]
fn setup_elevation_passes_the_operator_environment_through_sudo() {
    // The elevated child authenticates the operator from the escalation
    // marker, the UID claim and HOME equal to the operator's passwd home.
    // `sudo` strips the environment, so all three travel through `env` (#403).
    let argv = setup_elevation_argv(
        std::path::Path::new("/opt/fixture/bin/effigy"),
        501,
        std::path::Path::new("/Users/fixture"),
        false,
        &["test".to_owned(), "acowtancy.test".to_owned()],
    );
    let expected: Vec<std::ffi::OsString> = vec![
        "/usr/bin/sudo".into(),
        "--".into(),
        "/usr/bin/env".into(),
        "HOME=/Users/fixture".into(),
        "EFFIGY_GATEWAY_ESCALATED=1".into(),
        "EFFIGY_GATEWAY_OPERATOR_UID=501".into(),
        "/opt/fixture/bin/effigy".into(),
        "gateway".into(),
        "setup".into(),
        "--suffix".into(),
        "test".into(),
        "--suffix".into(),
        "acowtancy.test".into(),
    ];
    assert_eq!(argv, expected);

    // Teardown names its mode before the suffixes.
    let removing = setup_elevation_argv(
        std::path::Path::new("/opt/fixture/bin/effigy"),
        501,
        std::path::Path::new("/Users/fixture"),
        true,
        &["test".to_owned()],
    );
    assert_eq!(
        removing[9..],
        [
            std::ffi::OsString::from("--remove"),
            std::ffi::OsString::from("--suffix"),
            std::ffi::OsString::from("test"),
        ]
    );
}

#[test]
fn setup_installs_mkcert_from_an_absolute_program_path() {
    // Custody spawns only absolute programs: a bare `mkcert` name made
    // `effigy gateway setup` fail before the elevated child ran (#392).
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mkcert = dir.path().join("mkcert");
    std::fs::write(&mkcert, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&mkcert, std::fs::Permissions::from_mode(0o755)).unwrap();
    let _env = crate::contract_test_support::EnvGuard::set_many(&[(
        effigy_gateway::tls::MKCERT_BIN_ENV,
        Some(mkcert.display().to_string()),
    )]);
    let argv = mkcert_install_argv().expect("fixture mkcert resolves");
    assert_eq!(argv, vec![mkcert.into_os_string(), "-install".into()]);
    assert!(std::path::Path::new(&argv[0]).is_absolute());
    // A relative override is never handed to custody as-is.
    drop(_env);
    let _relative = crate::contract_test_support::EnvGuard::set_many(&[(
        effigy_gateway::tls::MKCERT_BIN_ENV,
        Some("mkcert".to_owned()),
    )]);
    if let Ok(argv) = mkcert_install_argv() {
        assert!(
            std::path::Path::new(&argv[0]).is_absolute(),
            "{:?}",
            argv[0]
        );
    }
}

#[test]
fn gateway_down_names_each_step_it_takes() {
    let dir = tempfile::tempdir().expect("private gateway fixture");
    // A private root must already be canonical: macOS tempdirs are symlinked.
    let root = std::fs::canonicalize(dir.path()).expect("canonical private root");
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .expect("private root mode");
    let config = GatewayConfig::private(root);
    let (outcome, lines) =
        effigy_ui::steps::capture_lines(|| run_gateway_down_with_config(&config, false));
    let text = outcome.expect("a stopped private gateway reports the stop");
    assert!(text.contains("gateway already stopped"), "{text}");
    assert_eq!(
        lines,
        vec!["✓ the gateway is already stopped".to_owned()],
        "{lines:?}"
    );
}

/// Reusing a running private gateway still reads what it serves as its own
/// observable step: the per-route progress is not skipped just because nothing
/// needs starting, and the render still reports the gateway as already running.
#[test]
fn reusing_a_running_private_gateway_reads_the_route_table_as_its_own_step() {
    let dir = tempfile::tempdir().expect("private gateway fixture");
    let root = std::fs::canonicalize(dir.path()).expect("canonical private root");
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .expect("private root mode");
    let config = GatewayConfig::private(root.clone());
    std::fs::create_dir_all(config.route_table_path.parent().expect("gateway directory"))
        .expect("private gateway directory");

    // An empty table still ends the step with what it read.
    let (rendered, lines) = effigy_ui::steps::capture_lines(|| {
        report_reused_private_gateway(&config, started_status(8080), false)
    });
    let text = rendered.expect("an already-running private gateway renders");
    assert!(text.contains("gateway already running"), "{text}");
    assert_eq!(
        lines,
        vec!["✓ the route table has no routes registered yet".to_owned()],
        "{lines:?}"
    );

    // Two routes already in the table are read as that same step, and the reuse
    // reports them without starting or replacing anything.
    effigy_gateway::endpoint_store::EndpointStore::for_routes(&config.route_table_path)
        .routes::<_, effigy_gateway::GatewayError>(|table| {
            for domain in ["api.test", "web.test"] {
                table.upsert(Route {
                    domain: domain.to_owned(),
                    target: Some("127.0.0.1:8080".to_owned()),
                    dns_ip: None,
                    tcp_port: None,
                    tcp_target: None,
                    source: RouteSource::Manual,
                    project: root.display().to_string(),
                    tls: false,
                    managed_listener: None,
                    registered: OffsetDateTime::now_utc(),
                });
            }
            Ok(())
        })
        .expect("the existing routes are on record");
    let (rendered, lines) = effigy_ui::steps::capture_lines(|| {
        report_reused_private_gateway(&config, started_status(8080), false)
    });
    rendered.expect("the reuse renders with the existing routes");
    assert_eq!(
        lines,
        vec!["✓ read 2 existing routes from the route table".to_owned()],
        "{lines:?}"
    );

    // The same reuse renders the JSON action without starting anything.
    let json = report_reused_private_gateway(&config, started_status(8080), true)
        .expect("the JSON render");
    assert!(json.contains("\"result\":\"already_running\""), "{json}");
}

/// An `up` from a command line records exactly one event, at the boundary, and
/// the shared lifecycle it calls records none (effigy#450 review).
/// Each gateway boundary records exactly its own event: an operator `up`
/// records one `gateway_up` command event with its cause and caller, a
/// task-run managed start records its own cause (effigy#450 review), and a
/// successful `setup` emits only its setup event across operator up/down
/// plus a named removal event.
#[test]
fn gateway_boundaries_record_exactly_their_own_events() {
    // Operator `gateway up`: the command refuses (nothing is set up), but
    // its request is recorded.
    let home = tempfile::tempdir().expect("gateway fixture");
    let config = GatewayConfig::standard(home.path().join(".effigy/gateway"));
    let directory = config.pid_file_path.parent().unwrap();
    std::fs::create_dir_all(directory).expect("gateway directory");
    let _ = run_gateway_up_with_config(&config, false);
    let log = std::fs::read_to_string(directory.join("gateway.stderr.log"))
        .expect("the up request is recorded beside the gateway records");
    let events = log
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(events.len(), 1, "{log}");
    assert_eq!(events[0]["event"], "gateway_up", "{log}");
    assert_eq!(events[0]["cause"], "gateway up command", "{log}");
    // Contract 005: the one event carries the invoking pid and the fixed
    // caller identifier, never an argv token or an ancestor chain.
    assert_eq!(events[0]["pid"], std::process::id(), "{log}");
    assert_eq!(events[0]["caller"], "effigy", "{log}");

    // Managed start: a task run that starts the gateway in-process says so.
    let dir = tempfile::tempdir().expect("private gateway fixture");
    let root = std::fs::canonicalize(dir.path()).expect("canonical private root");
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .expect("private root mode");
    let managed_config = GatewayConfig::private(root.clone());
    record_managed_gateway_start(&managed_config);
    let managed_log = std::fs::read_to_string(root.join("gateway.stderr.log"))
        .expect("the managed start is recorded beside the gateway records");
    let record: serde_json::Value = serde_json::from_str(managed_log.trim()).unwrap();
    assert_eq!(record["event"], "gateway_up", "{managed_log}");
    assert_eq!(record["cause"], "managed gateway start", "{managed_log}");
    assert_ne!(record["cause"], "gateway up command", "{managed_log}");

    // Setup: its own event only, no extra `gateway up`/`gateway down`
    // command events from its platform and lifecycle steps.
    let setup_dir = tempfile::tempdir().expect("private gateway fixture");
    let setup_root = std::fs::canonicalize(setup_dir.path()).expect("canonical private root");
    std::fs::set_permissions(
        &setup_root,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .expect("private root mode");
    let setup_gateway = GatewayConfig::private(setup_root.clone());
    record_gateway_setup(&setup_gateway, false);
    let before =
        std::fs::read_to_string(setup_root.join("gateway.stderr.log")).expect("setup event");
    let _ = effigy_gateway::operator::up(&setup_gateway);
    let _ = effigy_gateway::operator::down(&setup_gateway);
    let after =
        std::fs::read_to_string(setup_root.join("gateway.stderr.log")).expect("setup event");
    assert_eq!(before, after, "setup's own steps add no command event");
    let setup_events = after
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(setup_events.len(), 1, "{after}");
    assert_eq!(setup_events[0]["event"], "gateway_setup", "{after}");
    assert_eq!(setup_events[0]["cause"], "gateway setup command", "{after}");
    // A removed setup is still one setup action, named as removal.
    record_gateway_setup(&setup_gateway, true);
    let after_remove =
        std::fs::read_to_string(setup_root.join("gateway.stderr.log")).expect("setup event");
    let last = after_remove
        .lines()
        .last()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .unwrap();
    assert_eq!(last["event"], "gateway_setup", "{after_remove}");
    assert_eq!(
        last["cause"], "gateway setup remove command",
        "{after_remove}"
    );
}

/// Every `down` request is attributable, including one that finds nothing to
/// stop: the request is recorded in the private root's own gateway log before
/// the first read (effigy#450).
#[test]
fn gateway_down_records_its_caller_before_it_reads_any_state() {
    let dir = tempfile::tempdir().expect("private gateway fixture");
    let root = std::fs::canonicalize(dir.path()).expect("canonical private root");
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .expect("private root mode");
    let config = GatewayConfig::private(root.clone());
    run_gateway_down_with_config(&config, false)
        .expect("a stopped private gateway reports the stop");
    let log = std::fs::read_to_string(root.join("gateway.stderr.log"))
        .expect("the down request is recorded beside the gateway records");
    let record: serde_json::Value = serde_json::from_str(log.trim()).expect("one event line");
    assert_eq!(record["event"], "gateway_stop");
    assert_eq!(record["action"], "down");
    assert_eq!(record["cause"], "gateway down command");
    assert_eq!(record["pid"], std::process::id());
    assert_eq!(record["caller"], "effigy");
}

#[test]
fn setup_stages_end_with_what_now_holds_or_what_is_wrong() {
    let (done, lines) = effigy_ui::steps::capture_lines(|| {
        setup_step(
            "trusting mkcert's local CA",
            "mkcert's local CA in this user's trust store",
            |progress| {
                progress.update(|_| ProgressFrame::new("the mkcert CA is trusted for this user"));
                Ok(())
            },
        )
    });
    done.expect("a finished stage");
    assert_eq!(lines, vec!["✓ the mkcert CA is trusted for this user"]);

    let (failed, lines) = effigy_ui::steps::capture_lines(|| {
        setup_step::<()>(
            "applying platform setup",
            "the DNS, certificate trust and broker setup for test",
            |_| {
                Err(std::io::Error::other(
                    "the administrator declined the elevation prompt",
                ))
            },
        )
    });
    assert!(failed.is_err());
    assert_eq!(
        lines,
        vec!["✗ the administrator declined the elevation prompt"]
    );
}

/// A platform phase reported by the elevated child (or by a direct root run)
/// becomes the current object, and the child it waits on stays named. Approval
/// is over; the frame says which resolver, trust or broker operation is running,
/// and the step ends by saying what now holds.
#[test]
fn platform_phase_frames_name_the_operation_while_the_child_runs() {
    let awaited = "the administrator-approved setup child to apply DNS, trust and broker for test";
    let progress = ProgressSource::new(
        ProgressFrame::new(
            "applying platform setup (approve the administrator prompt if it appears)",
        )
        .waiting_for(awaited),
    );
    observe_platform_phase(&progress, "writing the resolver files for test");
    assert!(progress.detailed_frame_at(fake_clock(4)).contains(awaited));
    assert_eq!(
        progress.frame_at(fake_clock(4)),
        "writing the resolver files for test · 4s".to_owned()
    );
    observe_platform_phase(&progress, "installing the privileged bind broker");
    assert_eq!(
        progress.frame_at(fake_clock(9)),
        "installing the privileged bind broker · 9s".to_owned()
    );

    // The stage ends with what now holds, not with whichever phase ran last.
    let (done, lines) = effigy_ui::steps::capture_lines(|| {
        setup_step(
            "applying platform setup (approve the administrator prompt if it appears)",
            awaited,
            |progress| {
                observe_platform_phase(progress, "installing the privileged bind broker");
                progress.update(|_| ProgressFrame::new("applied the platform setup for test"));
                Ok(())
            },
        )
    });
    done.expect("a finished stage");
    assert_eq!(lines, vec!["✓ applied the platform setup for test"]);
}

#[test]
fn setup_foreground_step_does_not_animate_spinner_and_preserves_summary() {
    let (done, lines) = effigy_ui::steps::capture_lines(|| {
        setup_foreground_step(
            "applying platform setup (approve the administrator prompt if it appears)",
            "the administrator-approved setup child to apply DNS, trust and broker for test",
            |progress| {
                assert_eq!(
                    progress.frame_at(Duration::ZERO),
                    "Applying gateway setup (approve the administrator prompt if it appears)"
                );
                progress.update(|_| ProgressFrame::new("applied the platform setup for test"));
                Ok(())
            },
        )
    });
    done.expect("foreground setup stage");
    assert_eq!(lines, vec!["✓ applied the platform setup for test"]);

    let (failed, lines) = effigy_ui::steps::capture_lines(|| {
        setup_foreground_step::<()>(
            "removing platform setup (approve the administrator prompt if it appears)",
            "the administrator-approved setup child to remove DNS, trust and broker for test",
            |progress| {
                assert_eq!(
                    progress.frame_at(Duration::ZERO),
                    "Removing gateway setup (approve the administrator prompt if it appears)"
                );
                Err(std::io::Error::other(
                    "the administrator declined the elevation prompt",
                ))
            },
        )
    });
    assert!(failed.is_err());
    assert_eq!(
        lines,
        vec!["✗ the administrator declined the elevation prompt"]
    );
}

/// The progress the readiness probes in these tests report into, shaped the
/// way `wait_for_private_gateway_ready` builds it: the listener address lives
/// in the probe's sub-step, not in the awaited sentence.
fn readiness_progress() -> ProgressSource {
    ProgressSource::waiting_for("the gateway to answer")
}

fn readiness_listener() -> std::net::SocketAddr {
    "127.0.0.1:8080".parse().expect("listener")
}

/// Fake-clock frames while the listener is not yet answering: each refusal
/// becomes the last event, and every frame keeps the exact listener address
/// and the elapsed count as it goes.
#[test]
fn listener_readiness_frames_keep_the_listener_address_as_blockers_arrive() {
    let operation = effigy_gateway::operator::context(
        std::time::Duration::from_secs(15),
        effigy_kernel::ctx::EffectClass::Observe,
    );
    let progress = readiness_progress();
    let mut frames = Vec::new();
    let mut probes = 0;
    daemon::wait_for_private_gateway_ready_with_probe(
        &operation,
        &progress,
        readiness_listener(),
        || {
            probes += 1;
            frames.push(progress.frame_at(std::time::Duration::from_secs(probes)));
            match probes {
                1 => Err(effigy_gateway::GatewayError::NotRunning),
                2 => Err(effigy_gateway::GatewayError::Io(
                    std::io::ErrorKind::NotFound.into(),
                )),
                _ => Ok(()),
            }
        },
    )
    .expect("the listener answers on the third probe");
    assert_eq!(
        frames,
        vec![
            "Checking gateway on 127.0.0.1:8080",
            "Checking gateway on 127.0.0.1:8080 · the gateway is not answering yet · 2s",
            "Checking gateway on 127.0.0.1:8080 · the gateway record is not published yet · 3s",
        ]
    );
}

/// A probe that refuses for good names what is wrong and stops the wait, with
/// the listener it refused on still in the frame.
#[test]
fn listener_readiness_failure_keeps_the_probe_it_refused_on() {
    let operation = effigy_gateway::operator::context(
        std::time::Duration::from_secs(15),
        effigy_kernel::ctx::EffectClass::Observe,
    );
    let progress = readiness_progress();
    let result = daemon::wait_for_private_gateway_ready_with_probe(
        &operation,
        &progress,
        readiness_listener(),
        || {
            Err(effigy_gateway::GatewayError::Io(
                std::io::ErrorKind::PermissionDenied.into(),
            ))
        },
    );
    assert!(result.is_err());
    assert_eq!(
        progress.frame_at(std::time::Duration::from_secs(5)),
        "Checking gateway on 127.0.0.1:8080 · 5s"
    );
}

fn bind_report(addresses: &[(&str, BindOutcome)]) -> BindProbeReport {
    BindProbeReport {
        schema: BIND_PROBE_SCHEMA.to_string(),
        effective_uid: 501,
        root: false,
        capability_effective: true,
        addresses: addresses
            .iter()
            .map(|(address, outcome)| BindProbe {
                address: (*address).to_string(),
                outcome: outcome.clone(),
            })
            .collect(),
    }
}

fn fake_clock(seconds: u64) -> std::time::Duration {
    std::time::Duration::from_secs(seconds)
}

/// Fake-clock frames for an operator start: the supervisor admits the run,
/// then the daemon's own self-test reports the status it is in.
#[test]
fn operator_start_frames_follow_the_supervisor_then_the_self_test() {
    let progress = ProgressSource::new(
        ProgressFrame::new("starting the gateway process")
            .waiting_for("the gateway process to start"),
    );
    observe_start(&progress, "127.0.0.1:80", StartPhase::Admitting);
    assert_eq!(progress.frame_at(fake_clock(1)), "Starting gateway");
    observe_start(
        &progress,
        "127.0.0.1:80",
        StartPhase::SelfTest {
            status: "starting",
            reason: None,
        },
    );
    assert_eq!(
        progress.frame_at(fake_clock(4)),
        "Checking gateway on 127.0.0.1:80 · gateway status is starting · 4s"
    );
}

/// The self-test's own blocker reaches the operator frame, word for word.
#[test]
fn operator_start_frame_carries_the_self_test_blocker() {
    let progress = ProgressSource::new(
        ProgressFrame::new("starting the gateway process")
            .waiting_for("the gateway process to start"),
    );
    observe_start(
        &progress,
        "127.0.0.1:80",
        StartPhase::SelfTest {
            status: "starting",
            reason: Some("the listener on 127.0.0.1:80 is not bound yet".into()),
        },
    );
    assert_eq!(
        progress.frame_at(fake_clock(6)),
        "Checking gateway on 127.0.0.1:80 · gateway status is starting: the listener on 127.0.0.1:80 is not bound yet · 6s"
    );
}

/// A status that cannot be read on this pass is the step's event, not silence.
#[test]
fn operator_start_frame_names_an_unreadable_status() {
    let progress = ProgressSource::new(
        ProgressFrame::new("starting the gateway process")
            .waiting_for("the gateway process to start"),
    );
    observe_start(
        &progress,
        "127.0.0.1:80",
        StartPhase::Unobserved {
            reason: "permission denied reading the gateway record".into(),
        },
    );
    assert_eq!(
        progress.frame_at(fake_clock(3)),
        "Checking gateway on 127.0.0.1:80 · cannot read the gateway status: permission denied reading the gateway record · 3s"
    );
}

/// Fake-clock frames for an operator stop, with the daemon's blocker while it
/// winds down.
#[test]
fn operator_stop_frames_follow_the_request_then_the_daemon_winding_down() {
    let progress = ProgressSource::new(
        ProgressFrame::new("stopping the gateway process")
            .waiting_for("the gateway process to exit"),
    );
    observe_stop(&progress, StopPhase::Requested);
    assert_eq!(
        progress.frame_at(fake_clock(2)),
        "requesting the gateway stop · 2s"
    );
    observe_stop(
        &progress,
        StopPhase::Settling {
            status: "stopping",
            reason: Some("the daemon is closing its listeners".into()),
        },
    );
    assert_eq!(
        progress.frame_at(fake_clock(5)),
        "waiting for the gateway to stop · gateway status is stopping: the daemon is closing its listeners · 5s"
    );
}

/// Fake-clock frames through the real per-address probe: each address is named
/// while it is probed, and its outcome is the event that follows.
#[test]
fn bind_probe_frames_name_each_address_as_it_is_probed() {
    let awaited = "the bind probe for 127.0.0.1:53, 127.0.0.1:80, 127.0.0.1:443";
    let progress = ProgressSource::waiting_for(awaited);
    let outcomes = [BindOutcome::Bound, BindOutcome::InUse, BindOutcome::Bound];
    let addresses = ["127.0.0.1:53", "127.0.0.1:80", "127.0.0.1:443"].map(str::to_owned);
    let mut frames = Vec::new();
    let mut calls = 0;
    let result = probe_bind_addresses(&addresses, &progress, |address| {
        calls += 1;
        frames.push(progress.frame_at(fake_clock(calls)));
        let outcome = outcomes[calls as usize - 1].clone();
        Ok(bind_probe_child(&[(address, outcome)], 0))
    });
    result.expect("no address refused");
    assert_eq!(
        frames,
        vec![
            "probing 127.0.0.1:53 (1/3)".to_owned(),
            "probing 127.0.0.1:80 (2/3) · 127.0.0.1:53 bound · 2s".to_owned(),
            "probing 127.0.0.1:443 (3/3) · 127.0.0.1:80 already in use · 3s".to_owned(),
        ]
    );
    assert_eq!(
        progress.frame_at(fake_clock(4)),
        "probing 127.0.0.1:443 (3/3) · 127.0.0.1:443 bound · 4s".to_owned()
    );
}

/// Negative: a denied bind refuses setup at the real child-result boundary. The
/// child prints its report, writes its own reason and exits non-zero, so the
/// report is still read: the refused address and its count reach the operator
/// frame before the error, and the error is the refusal's own sentence.
#[test]
fn bind_probe_refusal_reports_the_child_refusal_before_returning_it() {
    let awaited = "the bind probe for 127.0.0.1:53, 127.0.0.1:80, 127.0.0.1:443";
    let progress = ProgressSource::waiting_for(awaited);
    let addresses = ["127.0.0.1:53", "127.0.0.1:80", "127.0.0.1:443"].map(str::to_owned);
    let mut probed = Vec::new();
    let result = probe_bind_addresses(&addresses, &progress, |address| {
        probed.push(address.to_owned());
        let outcome = if address == "127.0.0.1:80" {
            BindOutcome::Denied
        } else {
            BindOutcome::Bound
        };
        let code = i32::from(address == "127.0.0.1:80");
        Ok(bind_probe_child(&[(address, outcome)], code))
    });
    let error = result.expect_err("a denied bind refuses setup");
    assert_eq!(probed, vec!["127.0.0.1:53", "127.0.0.1:80"]);
    assert_eq!(
        error.to_string(),
        "the installed gateway binary still cannot bind 127.0.0.1:80 as the operator: CAP_NET_BIND_SERVICE is not effective. Run `effigy gateway setup` again; if the binary moved, install it again first"
    );
    assert_eq!(
        progress.frame_at(fake_clock(5)),
        "probing 127.0.0.1:80 (2/3) · 127.0.0.1:80 denied · 5s"
    );
}

/// The same boundary for a failed bind: the failed address and its count are
/// the last event, and the refusal keeps the child's own reason.
#[test]
fn bind_probe_failure_names_the_address_and_keeps_its_reason() {
    let progress = ProgressSource::waiting_for("the bind probe for 127.0.0.1:53");
    let addresses = ["127.0.0.1:53"].map(str::to_owned);
    let result = probe_bind_addresses(&addresses, &progress, |address| {
        Ok(bind_probe_child(
            &[(
                address,
                BindOutcome::Failed("Address already in use (os error 48)".into()),
            )],
            1,
        ))
    });
    let error = result.expect_err("a failed bind refuses setup");
    assert_eq!(
        error.to_string(),
        "the low-port probe for 127.0.0.1:53 failed: Address already in use (os error 48)"
    );
    assert_eq!(
        progress.frame_at(fake_clock(2)),
        "probing 127.0.0.1:53 (1/1) · 127.0.0.1:53 failed: Address already in use (os error 48) · 2s"
    );
}

/// The custody tail keeps both child streams in arrival order, so the report is
/// the output line that parses as one; a child that printed no readable report
/// keeps the adapter's own refusal.
#[test]
fn a_bind_probe_child_result_is_read_from_its_own_output() {
    let report = bind_report(&[("127.0.0.1:80", BindOutcome::Bound)]);
    let json = serde_json::to_string(&report).expect("report JSON");
    for output in [format!("{json}\n"), format!("a startup warning\n{json}\n")] {
        let child = BindProbeChildResult {
            code: 0,
            output: output.into_bytes(),
        };
        assert_eq!(child.report().expect("the report line"), report);
    }
    let child = BindProbeChildResult {
        code: 2,
        output: b"cannot spawn the probe\n".to_vec(),
    };
    assert!(child.report().is_err());
    assert_eq!(
        child.adapter_failure().to_string(),
        "gateway setup adapter failed (exit 2): cannot spawn the probe\n"
    );
}

fn bind_probe_child(addresses: &[(&str, BindOutcome)], code: i32) -> BindProbeChildResult {
    let report = bind_report(addresses);
    let mut output = serde_json::to_vec(&report).expect("report JSON");
    output.push(b'\n');
    if let Some(reason) = report.refusal() {
        // `probe_entry` writes its reason after printing the report.
        output.extend(reason.as_bytes());
        output.push(b'\n');
    }
    BindProbeChildResult { code, output }
}

/// Fake-clock frames through the real route summary: each route is named as it
/// is read, with the certificate state the summary found for it.
#[test]
fn route_frames_name_each_route_as_it_is_read() {
    let home = tempfile::tempdir().expect("gateway fixture");
    let config = GatewayConfig::standard(home.path().join(".effigy/gateway"));
    let mut route_table = RouteTable::new();
    for domain in ["b.test", "a.test"] {
        route_table.routes.insert(
            domain.to_owned(),
            Route {
                domain: domain.to_owned(),
                target: Some("127.0.0.1:8080".to_owned()),
                dns_ip: None,
                tcp_port: None,
                tcp_target: None,
                source: RouteSource::Manual,
                project: "/tmp/demo".to_owned(),
                tls: true,
                managed_listener: None,
                registered: OffsetDateTime::now_utc(),
            },
        );
    }
    let awaited = "the route table at /state/routes.json";
    let progress =
        ProgressSource::new(ProgressFrame::new("reading the route table").waiting_for(awaited));
    let summary = summarize_published_routes(&config, &route_table, &progress);
    // No certificate store exists here, so both TLS routes are missing one.
    assert_eq!(summary.route_count, 2);
    assert_eq!(summary.cert_ready_count, 0);
    assert_eq!(summary.missing_domains, vec!["a.test", "b.test"]);
    assert_eq!(
        progress.frame_at(fake_clock(5)),
        "reading route b.test (2/2) · b.test has no certificate yet · 5s"
    );
}

/// Fake-clock frames through the real route summary. Each route becomes the
/// current object, with its position, before its certificate is looked up; the
/// outcome is the event that follows, and the next route's frame keeps it as
/// the last event. The frame while a lookup runs never names the route before
/// it.
#[test]
fn route_frames_name_each_route_before_its_certificate_lookup() {
    let home = tempfile::tempdir().expect("gateway fixture");
    let config = GatewayConfig::standard(home.path().join(".effigy/gateway"));
    let mut route_table = RouteTable::new();
    for domain in ["b.test", "a.test", "c.test"] {
        route_table.routes.insert(
            domain.to_owned(),
            Route {
                domain: domain.to_owned(),
                target: Some("127.0.0.1:8080".to_owned()),
                dns_ip: None,
                tcp_port: None,
                tcp_target: None,
                source: RouteSource::Manual,
                project: "/tmp/demo".to_owned(),
                tls: true,
                managed_listener: None,
                registered: OffsetDateTime::now_utc(),
            },
        );
    }
    let awaited = format!("the route table at {}", config.route_table_path.display());
    let progress = ProgressSource::new(
        ProgressFrame::new("reading the existing route table").waiting_for(&awaited),
    );
    let mut frames = Vec::new();
    let mut lookups = 0;
    let summary = summarize_routes(&config, &route_table, &progress, |_, domain| {
        lookups += 1;
        frames.push(progress.frame_at(fake_clock(lookups)));
        // a.test and c.test have their certificate; b.test does not.
        domain != "b.test"
    });
    assert_eq!(
        frames,
        vec![
            "reading route a.test (1/3)".to_owned(),
            "reading route b.test (2/3) · a.test has its certificate · 2s".to_owned(),
            "reading route c.test (3/3) · b.test has no certificate yet · 3s".to_owned(),
        ]
    );
    assert_eq!(
        progress.frame_at(fake_clock(4)),
        "reading route c.test (3/3) · c.test has its certificate · 4s".to_owned()
    );
    assert_eq!(lookups, 3);
    assert_eq!(summary.route_count, 3);
    assert_eq!(summary.cert_ready_count, 2);
    assert_eq!(summary.missing_domains, vec!["b.test"]);
}

/// A route table with no routes is stated, not left as a stale label: there is
/// nothing to read, and the step says so.
#[test]
fn an_empty_route_table_is_read_without_a_route_frame() {
    let home = tempfile::tempdir().expect("gateway fixture");
    let config = GatewayConfig::standard(home.path().join(".effigy/gateway"));
    let progress = ProgressSource::new(
        ProgressFrame::new("reading the existing route table")
            .waiting_for("the gateway to answer on 127.0.0.1:80"),
    );
    let mut lookups = 0;
    let summary = summarize_routes(&config, &RouteTable::new(), &progress, |_, _| {
        lookups += 1;
        false
    });
    assert_eq!(lookups, 0);
    assert_eq!(summary.route_count, 0);
    assert_eq!(
        progress.frame_at(fake_clock(2)),
        "reading the existing route table · 2s"
    );
}

/// The operator path reads through the real loader. An absent table is no
/// routes yet; an unreadable one returns the exact read error so the caller can
/// finish its step with that cause.
#[test]
fn reading_existing_routes_reports_an_absent_table_and_a_read_failure() {
    let home = tempfile::tempdir().expect("gateway fixture");
    let config = GatewayConfig::standard(home.path().join(".effigy/gateway"));
    std::fs::create_dir_all(config.route_table_path.parent().expect("gateway directory"))
        .expect("an empty gateway directory");
    let progress = ProgressSource::new(
        ProgressFrame::new("checking the gateway self-test").waiting_for("the gateway to answer"),
    );
    let count = read_existing_routes(&config, &progress).expect("an absent table reads as empty");
    assert_eq!(count, 0);
    assert_eq!(
        progress.summary(),
        "the route table has no routes registered yet"
    );
    assert_eq!(
        progress.frame_at(fake_clock(2)),
        "the route table has no routes registered yet · 2s"
    );

    // A table path under a regular file cannot be read: the read error comes
    // back so the step can finish with it.
    let blocked = home.path().join("not-a-directory");
    std::fs::write(&blocked, b"not a directory").expect("blocking file");
    let unreadable = GatewayConfig::standard(blocked.join("gateway"));
    let progress = ProgressSource::new(
        ProgressFrame::new("checking the gateway self-test").waiting_for("the gateway to answer"),
    );
    let error = read_existing_routes(&unreadable, &progress)
        .expect_err("a table under a regular file cannot be read");
    assert!(!error.to_string().is_empty(), "{error}");
}

/// The route-read step reads the table and each certificate and nothing else.
/// mkcert and the trust store are status-only probes: a fixture mkcert that
/// records every invocation proves the step never spawns it, while the status
/// summary still asks.
#[test]
fn the_route_read_step_runs_no_mkcert_or_trust_probe() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().expect("gateway fixture");
    let config = GatewayConfig::standard(home.path().join(".effigy/gateway"));
    std::fs::create_dir_all(config.route_table_path.parent().expect("gateway directory"))
        .expect("an empty gateway directory");
    let marker = home.path().join("mkcert-ran");
    let mkcert = home.path().join("mkcert");
    std::fs::write(
        &mkcert,
        format!("#!/bin/sh\n: > '{}'\nexit 1\n", marker.display()),
    )
    .expect("fixture mkcert");
    std::fs::set_permissions(&mkcert, std::fs::Permissions::from_mode(0o755)).expect("executable");
    let _env = crate::contract_test_support::EnvGuard::set_many(&[(
        effigy_gateway::tls::MKCERT_BIN_ENV,
        Some(mkcert.display().to_string()),
    )]);

    let progress = ProgressSource::waiting_for("the route table at /state/routes.json");
    read_existing_routes(&config, &progress).expect("an absent table reads as empty");
    assert!(
        !marker.exists(),
        "reading the existing table must not run mkcert or the trust store"
    );

    // The status summary is where the operator's mkcert state belongs.
    let tls = gateway_tls_summary(&config, RouteCertificateSummary::default());
    assert!(!tls.mkcert_available);
    assert!(
        marker.exists(),
        "the status summary still asks the operator's mkcert"
    );
}

/// The read step ends with what it read, and a read failure ends the step with
/// its exact cause instead of a success mark: the command's own outcome is
/// unaffected because this step only reads published state.
#[test]
fn the_route_read_step_finishes_with_what_it_read_or_why_it_could_not() {
    let home = tempfile::tempdir().expect("gateway fixture");
    let config = GatewayConfig::standard(home.path().join(".effigy/gateway"));
    std::fs::create_dir_all(config.route_table_path.parent().expect("gateway directory"))
        .expect("an empty gateway directory");
    let ((), lines) = effigy_ui::steps::capture_lines(|| read_existing_routes_step(&config));
    assert_eq!(
        lines,
        vec!["✓ the route table has no routes registered yet"]
    );

    let blocked = home.path().join("not-a-directory");
    std::fs::write(&blocked, b"not a directory").expect("blocking file");
    let unreadable = GatewayConfig::standard(blocked.join("gateway"));
    let progress = ProgressSource::new(
        ProgressFrame::new("checking the gateway self-test").waiting_for("the gateway to answer"),
    );
    let cause = read_existing_routes(&unreadable, &progress)
        .expect_err("a table under a regular file cannot be read")
        .to_string();
    let ((), lines) = effigy_ui::steps::capture_lines(|| read_existing_routes_step(&unreadable));
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert!(
        line.starts_with(&format!(
            "✗ cannot read the route table at {}: ",
            unreadable.route_table_path.display()
        )),
        "{line}"
    );
    assert!(line.contains(&cause), "{line}");
}

fn operator_status(binary_version: Option<&str>, ready: bool) -> effigy_gateway::operator::Status {
    effigy_gateway::operator::Status {
        status: if ready { "running" } else { "stopped" },
        ready,
        run: None,
        control_socket: None,
        binary_version: binary_version.map(str::to_owned),
        reason: None,
        launcher: None,
    }
}

/// `gateway status` text names the build the daemon reports and, when that
/// build is not this binary, prints the structured reload warning.
#[test]
fn gateway_status_text_names_the_running_build_and_warns_when_it_differs() {
    let current = effigy_core::build_info::active_version();
    let matching = render_gateway_status_text(&operator_status(Some(current.as_str()), true));
    assert!(
        matching.contains(&format!("binary_version: {current}")),
        "{matching}"
    );
    assert!(!matching.contains("[warning]"), "{matching}");

    let older = render_gateway_status_text(&operator_status(Some("v0.14.1+local.d7fc077"), true));
    assert!(
        older.contains("binary_version: v0.14.1+local.d7fc077"),
        "{older}"
    );
    assert!(
        older.contains("[warning] Gateway is running a different Effigy build"),
        "{older}"
    );
    assert!(
        older.contains(
            "Next: Run `effigy gateway restart` to reload the gateway on the current build"
        ),
        "{older}"
    );
    assert!(older.contains("running:"), "{older}");
    assert!(older.contains("v0.14.1+local.d7fc077"), "{older}");
    assert!(older.contains("current:"), "{older}");
    assert!(older.contains(current.as_str()), "{older}");

    // A stopped gateway has no build to compare and prints no warning.
    let stopped =
        render_gateway_status_text(&operator_status(Some("v0.14.1+local.d7fc077"), false));
    assert!(!stopped.contains("[warning]"), "{stopped}");
}

/// The status JSON payload keeps its own fields: the mismatch warning is text
/// only, so no consumer schema moves.
#[test]
fn gateway_status_json_keeps_its_fields_on_a_build_mismatch() {
    let status = operator_status(Some("v0.14.1+local.d7fc077"), true);
    let rendered: serde_json::Value = serde_json::to_value(&status).expect("json payload");
    let object = rendered.as_object().expect("status is an object");
    assert_eq!(
        object.get("binary_version"),
        Some(&serde_json::json!("v0.14.1+local.d7fc077"))
    );
    assert_eq!(object.get("ready"), Some(&serde_json::json!(true)));
    assert_eq!(object.get("status"), Some(&serde_json::json!("running")));
    assert!(
        object.get("warning").is_none(),
        "the text warning must never enter the status payload: {rendered}"
    );
}

/// `gateway restart` reports both builds: the one that ran and the one this
/// binary started.
#[test]
fn gateway_restart_reports_the_previous_and_current_build() {
    let config = GatewayConfig::standard(PathBuf::from("/tmp/effigy/gateway"));
    let text = render_gateway_restart_result(
        &config,
        Some("v0.14.1+local.d7fc077"),
        Some("v0.15.0+local.abc".to_owned()),
        false,
    )
    .expect("restart text");
    assert!(text.contains("[ok] gateway restarted"), "{text}");
    assert!(
        text.contains("previous_build: v0.14.1+local.d7fc077"),
        "{text}"
    );
    assert!(text.contains("binary_version: v0.15.0+local.abc"), "{text}");
    assert!(text.contains("state: /tmp/effigy/gateway"), "{text}");

    let json: serde_json::Value = serde_json::from_str(
        &render_gateway_restart_result(&config, None, Some("v0.15.0+local.abc".to_owned()), true)
            .expect("restart json"),
    )
    .expect("restart payload parses");
    assert_eq!(json["schema"], "effigy.gateway.command.v1");
    assert_eq!(json["action"], "restart");
    assert_eq!(json["running"], true);
    assert!(json["previous_binary_version"].is_null());
    assert_eq!(json["binary_version"], "v0.15.0+local.abc");
}

/// The one reload question: Enter, `y` and `yes` reload; `n`, `no`, any other
/// word, EOF and an unreadable stdin keep the gateway.
#[test]
fn gateway_reload_answers_default_to_reloading_and_keep_everything_else() {
    for answer in [
        Some(""),
        Some("\n"),
        Some("y"),
        Some("Y\n"),
        Some("yes"),
        Some(" YES "),
    ] {
        assert_eq!(
            parse_gateway_reload_answer(answer),
            GatewayReloadAnswer::Reload,
            "{answer:?}"
        );
    }
    for answer in [Some("n"), Some("no"), Some("N\n"), Some("later"), None] {
        assert_eq!(
            parse_gateway_reload_answer(answer),
            GatewayReloadAnswer::Keep,
            "{answer:?}"
        );
    }
}

/// The prompt is offered only to a person: never in a JSON or CI run, never
/// without a terminal on both streams, and never from a fixture or test build.
#[test]
fn only_an_interactive_person_is_asked_to_reload_the_gateway() {
    let human_terminal = GatewayReloadPromptFacts {
        stdin_is_terminal: true,
        stderr_is_terminal: true,
        ..GatewayReloadPromptFacts::default()
    };
    assert!(gateway_reload_may_prompt(human_terminal, true));
    for (output_json, stdin_tty, stderr_tty, ci, test_harness, fixture, managed_pane) in [
        (true, true, true, false, false, false, false),
        (false, false, true, false, false, false, false),
        (false, true, false, false, false, false, false),
        (false, true, true, true, false, false, false),
        (false, true, true, false, true, false, false),
        (false, true, true, false, false, true, false),
        (false, true, true, false, false, false, true),
    ] {
        let facts = GatewayReloadPromptFacts {
            output_json,
            stdin_is_terminal: stdin_tty,
            stderr_is_terminal: stderr_tty,
            ci,
            test_harness,
            fixture,
            in_managed_pane: managed_pane,
        };
        assert!(
            !gateway_reload_may_prompt(facts, true),
            "json={output_json} stdin={stdin_tty} stderr={stderr_tty} ci={ci} test={test_harness} fixture={fixture} managed_pane={managed_pane}"
        );
    }
}

/// A managed start (`dev`, `container up`) never prompts in a JSON run, even
/// with every stream a terminal: it reads the CLI's process-wide `--json`
/// answer, never a stream's terminal state. A plain terminal run is asked.
#[test]
fn a_managed_start_never_prompts_in_a_json_run_on_a_terminal() {
    let human_terminal = GatewayReloadPromptFacts {
        stdin_is_terminal: true,
        stderr_is_terminal: true,
        ..GatewayReloadPromptFacts::default()
    };
    assert!(
        !managed_gateway_reload_interactive_with(
            GatewayReloadPromptFacts {
                output_json: true,
                stdin_is_terminal: true,
                stderr_is_terminal: true,
                ..GatewayReloadPromptFacts::default()
            },
            |_| None
        ),
        "a terminal `--json` run must never be asked"
    );
    assert!(
        managed_gateway_reload_interactive_with(human_terminal, |_| None),
        "a person at a plain terminal is asked"
    );
    for (output_json, stdin_tty, stderr_tty, ci, test_harness, fixture, managed_pane) in [
        (false, false, true, false, false, false, false),
        (false, true, false, false, false, false, false),
        (false, true, true, true, false, false, false),
        (false, true, true, false, true, false, false),
        (false, true, true, false, false, true, false),
        (false, true, true, false, false, false, true),
    ] {
        let facts = GatewayReloadPromptFacts {
            output_json,
            stdin_is_terminal: stdin_tty,
            stderr_is_terminal: stderr_tty,
            ci,
            test_harness,
            fixture,
            in_managed_pane: managed_pane,
        };
        assert!(
            !managed_gateway_reload_interactive_with(facts, |_| None),
            "json={output_json} stdin={stdin_tty} stderr={stderr_tty} ci={ci} test={test_harness} fixture={fixture} managed_pane={managed_pane}"
        );
    }
}

#[test]
fn managed_gateway_reload_suppresses_prompts_when_shared_policy_denies_them() {
    for (name, value) in [
        ("EFFIGY_NO_PROMPT", "1"),
        ("EFFIGY_NON_INTERACTIVE", "1"),
        ("EFFIGY_ADMISSION_HOOK", "agent"),
    ] {
        let human_terminal = GatewayReloadPromptFacts {
            stdin_is_terminal: true,
            stderr_is_terminal: true,
            ..GatewayReloadPromptFacts::default()
        };
        let warning =
            gateway_build_mismatch_warning(Some("running-build")).expect("mismatched builds warn");
        assert!(
            warning.contains("effigy gateway restart"),
            "the warning names the manual restart action: {warning}"
        );
        assert!(
            !managed_gateway_reload_interactive_with(human_terminal, |key| {
                (key == name).then(|| std::ffi::OsString::from(value))
            }),
            "{name}={value} must suppress prompts despite a PTY"
        );
        assert_eq!(
            settle_outdated_gateway(
                "running-build",
                "current-build",
                warning,
                managed_gateway_reload_interactive_with(human_terminal, |key| {
                    (key == name).then(|| std::ffi::OsString::from(value))
                }),
                |_, _| panic!("automated callers must never prompt"),
                || panic!("automated callers must never reload"),
            ),
            GatewayReloadOutcome::Kept
        );
    }
}

/// Yes, Enter and `y` all reload the outdated gateway exactly once.
#[test]
fn a_person_agreeing_reloads_the_outdated_gateway_once() {
    let reloads = std::cell::Cell::new(0);
    let outcome = settle_outdated_gateway(
        "v0.14.1+local.d7fc077",
        "v0.15.0+local.abc",
        "warning".to_owned(),
        true,
        |running, current| {
            assert_eq!(running, "v0.14.1+local.d7fc077");
            assert_eq!(current, "v0.15.0+local.abc");
            GatewayReloadAnswer::Reload
        },
        || {
            reloads.set(reloads.get() + 1);
            Ok(())
        },
    );
    assert_eq!(outcome, GatewayReloadOutcome::Reloaded);
    assert_eq!(reloads.get(), 1, "one answer reloads once");
}

/// `n` keeps the running gateway and nothing is stopped or started.
#[test]
fn a_person_declining_keeps_the_running_gateway() {
    let outcome = settle_outdated_gateway(
        "v0.14.1+local.d7fc077",
        "v0.15.0+local.abc",
        "warning".to_owned(),
        true,
        |_, _| GatewayReloadAnswer::Keep,
        || panic!("declining must not reload the gateway"),
    );
    assert_eq!(outcome, GatewayReloadOutcome::Kept);
}

/// A non-interactive caller never prompts: the running gateway stays, the
/// structured warning names both builds, and no reload is attempted.
#[test]
fn a_non_interactive_caller_never_prompts_and_keeps_the_gateway() {
    let outcome = settle_outdated_gateway(
        "v0.14.1+local.d7fc077",
        "v0.15.0+local.abc",
        gateway_build_mismatch_warning(Some("v0.14.1+local.d7fc077")).expect("another build warns"),
        false,
        |_, _| panic!("a non-interactive caller must never prompt"),
        || panic!("a non-interactive caller must never reload the gateway"),
    );
    assert_eq!(outcome, GatewayReloadOutcome::Kept);
}

/// A reload that fails keeps the gateway and reports the failure instead of
/// claiming a reload.
#[test]
fn a_failed_reload_is_reported_and_never_claimed() {
    let outcome = settle_outdated_gateway(
        "v0.14.1+local.d7fc077",
        "v0.15.0+local.abc",
        "warning".to_owned(),
        true,
        |_, _| GatewayReloadAnswer::Reload,
        || Err("the gateway supervisor refused admission".to_owned()),
    );
    assert_eq!(outcome, GatewayReloadOutcome::ReloadFailed);
}

/// A fixture or test process may not restart the machine gateway: the refusal
/// comes before any effect and writes no action record.
#[test]
fn gateway_restart_refuses_a_fixture_process_before_any_effect() {
    let home = tempfile::tempdir().expect("fresh gateway home");
    let config = GatewayConfig::standard(home.path().join(GATEWAY_DIR_NAME));
    let refused = run_gateway_restart_with(
        &config,
        false,
        |config| refuse_a_fixtures_operator_gateway_mutation_with(config, false, true),
        |_| panic!("a refused restart must not stop the gateway"),
        |_| panic!("a refused restart must not start the gateway"),
    )
    .expect_err("a fixture process may not restart the machine gateway");
    let message = refused.to_string();
    assert!(message.contains("fixture process"), "{message}");
    assert!(
        message.contains("refusing to start, stop or replace the machine gateway"),
        "{message}"
    );
    assert!(
        !config
            .pid_file_path
            .parent()
            .expect("gateway directory")
            .join("gateway.stderr.log")
            .exists(),
        "a refused restart writes no action record"
    );
}

/// A restart reads the build that runs before the stop clears its records,
/// stops before it starts, records one `up` action, and reports both builds.
#[test]
fn gateway_restart_stops_before_it_starts_and_reports_both_builds() {
    let dir = tempfile::tempdir().expect("private gateway fixture");
    let root = std::fs::canonicalize(dir.path()).expect("canonical private root");
    std::fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .expect("private root mode");
    let config = GatewayConfig::private(root.clone());
    let version_path = config.pid_file_path.with_extension("version");
    std::fs::write(&version_path, "v0.14.1+local.d7fc077\n").expect("running build record");
    std::fs::set_permissions(
        &version_path,
        std::os::unix::fs::PermissionsExt::from_mode(0o600),
    )
    .expect("running build record mode");

    let order = std::cell::RefCell::new(Vec::new());
    let reported = run_gateway_restart_with(
        &config,
        false,
        |_| Ok(()),
        |config| {
            order.borrow_mut().push("stop");
            assert!(
                config.pid_file_path.with_extension("version").is_file(),
                "the stop runs after the running build was read, and before its record is cleared"
            );
            std::fs::remove_file(config.pid_file_path.with_extension("version"))
                .expect("the stop clears the old build record");
            Ok(())
        },
        |config| {
            order.borrow_mut().push("start");
            let current = effigy_core::build_info::active_version();
            let version_path = config.pid_file_path.with_extension("version");
            std::fs::write(&version_path, format!("{current}\n")).expect("started build record");
            std::fs::set_permissions(
                &version_path,
                std::os::unix::fs::PermissionsExt::from_mode(0o600),
            )
            .expect("started build record mode");
            Ok(())
        },
    )
    .expect("a restart reports what it did");
    assert_eq!(*order.borrow(), ["stop", "start"]);
    assert!(
        reported.contains("previous_build: v0.14.1+local.d7fc077"),
        "{reported}"
    );
    assert!(
        reported.contains(&format!(
            "binary_version: {}",
            effigy_core::build_info::active_version()
        )),
        "{reported}"
    );

    let log = std::fs::read_to_string(root.join("gateway.stderr.log"))
        .expect("the restart is recorded beside the gateway records");
    let record: serde_json::Value = serde_json::from_str(log.trim()).expect("one event line");
    assert_eq!(record["event"], "gateway_up");
    assert_eq!(record["action"], "up");
    assert_eq!(record["cause"], "gateway restart command");
}

/// A stop that fails ends the restart: the start never runs and no reload is
/// claimed.
#[test]
fn gateway_restart_never_starts_after_a_failed_stop() {
    let home = tempfile::tempdir().expect("fresh gateway home");
    let config = GatewayConfig::private(home.path().to_path_buf());
    let refused = run_gateway_restart_with(
        &config,
        false,
        |_| Ok(()),
        |_| Err(RunnerError::task_invocation("the gateway stop was refused")),
        |_| panic!("a failed stop must not be followed by a start"),
    )
    .expect_err("a failed stop ends the restart");
    assert!(
        refused.to_string().contains("the gateway stop was refused"),
        "{refused}"
    );
}

/// `run_gateway` routes `restart` into the restart command itself: the answer is
/// the gateway lifecycle's own refusal, never a routing or argument error, and
/// the machine gateway is never touched. In `nextest` the run is a fixture
/// process, so the library's isolation guard is what refuses the stop before any
/// effect; without it the start reaches its own setup refusal.
#[test]
fn gateway_restart_dispatches_to_the_restart_command() {
    let home = tempfile::tempdir().expect("fresh gateway home");
    let _home_guard = set_test_gateway_home(home.path());
    let error = run_gateway(GatewayArgs {
        subcommand: GatewaySubcommand::Restart,
        private: None,
        output_json: false,
    })
    .expect_err("a test process cannot restart the machine gateway");
    let message = error.to_string();
    assert!(
        !message.contains("unknown argument") && !message.contains("unknown subcommand"),
        "restart must be routed, not refused as an argument: {message}"
    );
    assert!(
        message.contains("refusing operator gateway mutation")
            || message.contains("effigy gateway setup")
            || message.contains("gateway.setup"),
        "the gateway lifecycle itself must answer a restart: {message}"
    );
    assert!(
        !home
            .path()
            .join(GATEWAY_DIR_NAME)
            .join("gateway.pid")
            .exists(),
        "a refused restart leaves no PID record: {message}"
    );
}
