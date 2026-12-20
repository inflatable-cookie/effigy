use std::path::Path;

use barge_gateway::setup::{ElevatedStep, Resolver, ResolverPlan, MANAGED};
use barge_gateway::{Client, Config, Owner, Route};
use effigy_test_support::Fixture;
use serde_json::{json, Value};

use crate::runner::gateway_client::desired::{upsert_desired_routes, DesiredRoute};
use crate::runner::gateway_client::paths::{host_config, private_paths, HostOptions};
use crate::runner::gateway_client::tests::{gateway_state, RunningHost};

use super::*;

fn private_args(root: &Path) -> GatewayPrivateArgs {
    GatewayPrivateArgs {
        state_root: root.to_owned(),
        dns_addr: None,
        proxy_addr: None,
        https_addr: None,
    }
}

fn run(
    root: &Path,
    subcommand: GatewaySubcommand,
    output_json: bool,
) -> Result<String, RunnerError> {
    run_gateway(GatewayArgs {
        subcommand,
        private: Some(private_args(root)),
        output_json,
    })
}

fn seed(root: &Path, name: &str) {
    let mut route = DesiredRoute::new(name, root.to_str().unwrap(), "container");
    route.target = Some("127.0.0.1:9000".to_owned());
    upsert_desired_routes(root, &[route]).expect("seed private machine database");
}

#[test]
fn up_starts_and_reconciles_a_private_gateway() {
    let root = gateway_state("gc");
    seed(root.path(), "api.test");
    let location = GatewayLocation::resolve(Some(&private_args(root.path()))).unwrap();
    let mut host = None;
    let report = runtime()
        .unwrap()
        .block_on(ensure_connected_and_reconcile(
            &location.paths,
            &location.home,
            || {
                host = Some(RunningHost::spawn(root.path()));
                Ok(())
            },
        ))
        .unwrap();
    assert_eq!(report.registered, ["api.test"]);
    assert!(host.is_some());
    let running = status_json(root.path());
    assert_eq!(running["identity"], "effigy");
    assert_eq!(running["running"], true);
    assert_eq!(running["routes"][0]["domain"], "api.test");
    assert_eq!(running["route_count"], 1);
    assert_eq!(running["desired_route_count"], 1);
    for address in ["dns_addr", "proxy_addr", "https_addr"] {
        assert!(running[address]
            .as_str()
            .unwrap()
            .parse::<std::net::SocketAddr>()
            .is_ok());
    }
    assert_eq!(running["stats"]["routes"], 1);
    let human = run(root.path(), GatewaySubcommand::Status, false).unwrap();
    for expected in [
        "hosted by `effigy`",
        "PID",
        "DNS:",
        "HTTP:",
        "HTTPS:",
        "api.test",
    ] {
        assert!(human.contains(expected), "{human}");
    }

    let down = run(root.path(), GatewaySubcommand::Down, true).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&down).unwrap()["running"],
        false
    );
    assert!(!location.paths.control.exists());
    assert_eq!(
        run(root.path(), GatewaySubcommand::Down, false).unwrap(),
        "Gateway is stopped",
    );
    let stopped = status_json(root.path());
    assert_eq!(stopped["schema"], "effigy.gateway.status.v1");
    assert_eq!(stopped["running"], false);
    assert_eq!(stopped["private"], true);
    assert_eq!(stopped["identity"], Value::Null);
    assert_eq!(stopped["pid"], Value::Null);
    assert_eq!(stopped["stats"], Value::Null);
    assert_eq!(stopped["desired_route_count"], 1);
    assert_eq!(stopped["routes"][0]["domain"], "api.test");
    assert!(run(root.path(), GatewaySubcommand::Status, false)
        .unwrap()
        .contains("Gateway is stopped"));
}

#[test]
fn an_elected_daemon_reconciles_without_an_up_client() {
    use crate::runner::gateway_client::{serve_host, HostOutcome};

    let root = gateway_state("gc");
    seed(root.path(), "daemon.test");
    let location = GatewayLocation::resolve(Some(&private_args(root.path()))).unwrap();
    let config = host_config(
        location.paths.clone(),
        Some(root.path()),
        HostOptions::default(),
    )
    .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = serve_host(
        config,
        Some(location.home),
        crate::runner::gateway_client::desired::AliasBind::Ephemeral,
        async {
            let _ = stopped.await;
        },
    );
    let check = async {
        timeout(Duration::from_secs(5), async {
            loop {
                if let Some(mut client) = connect_optional(&location.paths).await.unwrap() {
                    let routes = client.list().await.unwrap();
                    if routes.iter().any(|route| route.route.name == "daemon.test") {
                        break;
                    }
                }
                sleep(CONTROL_POLL).await;
            }
        })
        .await
        .expect("the elected host publishes its desired routes");
        stop.send(()).unwrap();
    };
    let (outcome, ()) = runtime()
        .unwrap()
        .block_on(async { tokio::join!(server, check) });
    assert_eq!(outcome.unwrap(), HostOutcome::Served);
    assert!(!location.paths.control.exists());
}

#[test]
fn up_reuses_a_barge_host_and_reports_foreign_route_conflicts() {
    let root = gateway_state("gc");
    let location = GatewayLocation::resolve(Some(&private_args(root.path()))).unwrap();
    let mut config = Config::private(root.path());
    config.identity = "barge".to_owned();
    config.control_shutdown = true;
    let runtime = runtime().unwrap();
    runtime.block_on(async {
        let barge_gateway::Election::Host(host) = barge_gateway::elect(config).await.unwrap()
        else {
            panic!("expected a free fixture election");
        };
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let server = async move {
            host.serve(async {
                let _ = stopped.await;
            })
            .await;
        };
        let check = async move {
            let mut client = Client::connect(&location.paths.control).await.unwrap();
            let upstream = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
            let foreign = Route::new(
                "owned.test",
                upstream.local_addr().unwrap().to_string(),
                Owner::new("barge", "fixture"),
            );
            client.register(foreign).await.unwrap();
            seed(root.path(), "api.test");
            seed(root.path(), "owned.test");

            let report = ensure_connected_and_reconcile(&location.paths, &location.home, || {
                panic!("up must reuse the existing Barge host")
            })
            .await
            .unwrap();
            assert_eq!(report.registered, ["api.test"]);
            assert_eq!(report.conflicts[0].0, "owned.test");
            assert!(render_reconcile("up", &report, &location, false)
                .unwrap()
                .contains("Warning: route `owned.test`"));
            let json: Value =
                serde_json::from_str(&status(&location, true).await.unwrap()).unwrap();
            assert_eq!(json["identity"], "barge");
            assert_eq!(json["route_count"], 2);
            assert!(status(&location, false)
                .await
                .unwrap()
                .contains("hosted by `barge`"));

            let error = down(&location, false).await.unwrap_err();
            assert!(error.reason().contains("barge gateway stop"));
            let error = restart(&location.paths, async {
                panic!("restart must refuse a Barge host before starting")
            })
            .await
            .unwrap_err();
            assert!(error.reason().contains("barge gateway serve --replace"));

            assert_eq!(client.status().await.unwrap().identity, "barge");
            let live = client.list().await.unwrap();
            assert_eq!(
                live.iter()
                    .find(|entry| entry.route.name == "owned.test")
                    .unwrap()
                    .route
                    .owner
                    .tool,
                "barge"
            );
            stop.send(()).unwrap();
        };
        tokio::join!(server, check);
    });
}

#[test]
fn restart_refuses_a_fixed_private_port_before_stopping_the_host() {
    let root = gateway_state("gc");
    let original = RunningHost::spawn(root.path());
    original.wait_until_ready();
    let before = status_json(root.path());
    let mut private = private_args(root.path());
    private.proxy_addr = Some("127.0.0.1:9000".parse().unwrap());

    let error = run_gateway(GatewayArgs {
        subcommand: GatewaySubcommand::Restart,
        private: Some(private),
        output_json: true,
    })
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("`--proxy-addr` needs a loopback address with port 0"));
    let after = status_json(root.path());
    assert_eq!(after["pid"], before["pid"]);
    assert_eq!(after["proxy_addr"], before["proxy_addr"]);
}

#[test]
fn restart_reconciles_into_barge_if_it_wins_after_effigy_stops() {
    let root = gateway_state("gc");
    let location = GatewayLocation::resolve(Some(&private_args(root.path()))).unwrap();
    let original = RunningHost::spawn(root.path());
    original.wait_until_ready();
    seed(root.path(), "after-restart.test");

    runtime().unwrap().block_on(async {
        let report = restart(&location.paths, async {
            assert!(connect_optional(&location.paths).await.unwrap().is_none());

            let mut config = Config::private(root.path());
            config.identity = "barge".to_owned();
            let barge_gateway::Election::Host(host) = barge_gateway::elect(config).await.unwrap()
            else {
                panic!("Barge should win the election after Effigy stops");
            };
            let (stop, stopped) = tokio::sync::oneshot::channel();
            let server = host.serve(async {
                let _ = stopped.await;
            });
            let check = async {
                let report =
                    ensure_connected_and_reconcile(&location.paths, &location.home, || {
                        panic!("restart must reuse the new Barge host")
                    })
                    .await
                    .unwrap();
                let mut client = Client::connect(&location.paths.control).await.unwrap();
                assert_eq!(client.status().await.unwrap().identity, "barge");
                assert_eq!(
                    client.list().await.unwrap()[0].route.name,
                    "after-restart.test"
                );
                stop.send(()).unwrap();
                report
            };
            let ((), report) = tokio::join!(server, check);
            Ok(report)
        })
        .await
        .unwrap();
        assert_eq!(report.registered, ["after-restart.test"]);
    });
    assert!(!location.paths.control.exists());
}

fn status_json(root: &Path) -> Value {
    serde_json::from_str(&run(root, GatewaySubcommand::Status, true).unwrap()).unwrap()
}

#[test]
fn setup_and_remove_verify_resolver_files_without_elevation() {
    for resolver in [Resolver::Macos, Resolver::SystemdResolved] {
        let root = Fixture::new("gateway-resolver-").unwrap();
        let suffixes = ["dev.example".to_owned(), "test".to_owned()];
        let install = setup::resolver_plan(root.path(), resolver, &suffixes, false).unwrap();
        let mut commands = Vec::new();
        install
            .apply(|step| fake_elevation(step, &mut commands))
            .unwrap();
        for file in install.files() {
            assert!(file.contents.contains(MANAGED));
            assert!(file.contents.contains("15353"));
            assert!(file.present().unwrap());
        }

        let remove = setup::resolver_plan(root.path(), resolver, &suffixes, true).unwrap();
        remove
            .apply(|step| fake_elevation(step, &mut commands))
            .unwrap();
        assert!(remove.files().iter().all(|file| !file.present().unwrap()));
        assert_eq!(
            commands.len(),
            if resolver == Resolver::SystemdResolved {
                2
            } else {
                0
            }
        );
    }
}

#[test]
fn setup_and_remove_refuse_foreign_resolver_files_before_elevation() {
    for resolver in [Resolver::Macos, Resolver::SystemdResolved] {
        let root = Fixture::new("gateway-conflict-").unwrap();
        let suffixes = ["test".to_owned()];
        let initial = setup::resolver_plan(root.path(), resolver, &suffixes, false).unwrap();
        let path = &initial.files()[0].path;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "foreign resolver configuration").unwrap();
        for remove in [false, true] {
            let error = setup::resolver_plan(root.path(), resolver, &suffixes, remove).unwrap_err();
            assert!(error.to_string().contains("Barge did not install"));
        }
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "foreign resolver configuration"
        );
    }
}

#[test]
fn setup_records_partial_ownership_and_publishes_suffixes_only_after_success() {
    use crate::runner::gateway_client::paths::{read_effigy_setup, EffigySetup};

    let root = Fixture::new("gateway-setup-retry-").unwrap();
    let state = root.path();
    let suffixes = vec!["dev.example".to_owned(), "test".to_owned()];
    let pending = EffigySetup {
        pending: true,
        suffixes: suffixes.clone(),
        #[cfg(target_os = "macos")]
        broker_digest: "fixture".to_owned(),
        ca_root: None,
        ca_external: false,
    };
    let plan = setup::resolver_plan(state, Resolver::Macos, &suffixes, false).unwrap();
    let apply = |plan: &ResolverPlan, refuse_test_suffix: bool| -> Result<(), RunnerError> {
        plan.apply(|step| {
            if refuse_test_suffix
                && matches!(step, ElevatedStep::Create(file) if file.path.ends_with("test"))
            {
                return Err(std::io::Error::other("fixture elevation refused").into());
            }
            fake_elevation(step, &mut Vec::new())
        })
        .map_err(|error| GatewayClientError::new("apply the private resolver plan", error).into())
    };
    let error = setup::install(state, Some(pending), || apply(&plan, true)).unwrap_err();
    assert!(error.to_string().contains("fixture elevation refused"));
    assert!(plan.files()[0].present().unwrap());
    assert!(!plan.files()[1].present().unwrap());

    let receipt = read_effigy_setup(state).unwrap().unwrap();
    assert!(receipt.pending);
    assert_eq!(receipt.suffixes, suffixes);
    let config = || host_config(Paths::new(state), None, HostOptions::default()).unwrap();
    assert_eq!(config().local_tlds, ["test"]);

    let retry = setup::resolver_plan(state, Resolver::Macos, &suffixes, false).unwrap();
    setup::install(state, Some(receipt), || apply(&retry, false)).unwrap();
    retry.verify().unwrap();
    assert!(!read_effigy_setup(state).unwrap().unwrap().pending);
    assert_eq!(config().local_tlds, suffixes);
}

fn fake_elevation(
    step: &ElevatedStep,
    commands: &mut Vec<barge_gateway::setup::Command>,
) -> Result<(), barge_gateway::Error> {
    match step {
        ElevatedStep::Create(file) => {
            std::fs::create_dir_all(file.path.parent().unwrap())?;
            std::fs::write(&file.path, &file.contents)?;
        }
        ElevatedStep::Remove(file) => std::fs::remove_file(&file.path)?,
        ElevatedStep::Run(command) => commands.push(command.clone()),
    }
    Ok(())
}

#[test]
fn setup_mkcert_preflight_requires_an_executable_on_path() {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt as _;

    let empty = Fixture::new("gateway-no-mkcert-").unwrap();
    let error = setup::ensure_mkcert_in_path(Some(empty.path().as_os_str())).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("brew install mkcert"), "{message}");
    assert!(message.contains("package manager"), "{message}");

    let absent = setup::ensure_mkcert_in_path(None).unwrap_err().to_string();
    assert!(absent.contains("brew install mkcert"), "{absent}");

    // A non-executable file or directory named `mkcert` does not satisfy preflight.
    let non_exec = empty.path().join("mkcert");
    std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(setup::ensure_mkcert_in_path(Some(empty.path().as_os_str())).is_err());

    let dir_bin = Fixture::new("gateway-dir-mkcert-").unwrap();
    std::fs::create_dir_all(dir_bin.path().join("mkcert")).unwrap();
    assert!(setup::ensure_mkcert_in_path(Some(dir_bin.path().as_os_str())).is_err());

    // An executable `mkcert` on PATH passes without invoking a subprocess.
    std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path_env = std::env::join_paths([dir_bin.path(), empty.path()]).unwrap();
    setup::ensure_mkcert_in_path(Some(OsStr::new(&path_env))).unwrap();
}

#[test]
fn setup_adopts_existing_mkcert_ca_and_preserves_it_on_remove() {
    use std::os::unix::fs::PermissionsExt as _;

    use crate::runner::gateway_client::paths::{read_effigy_setup, EffigySetup};

    let root = Fixture::new("gateway-ca-adopt-").unwrap();
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).unwrap();

    // Missing CA falls back to managed `<state>/ca` (`ca_external = false`).
    let absent_caroot = root.path().join("missing-caroot");
    assert_eq!(
        setup::discover_existing_ca_root_from(&state, Some(absent_caroot.as_os_str()), None, None),
        None
    );
    assert_eq!(
        setup::resolve_setup_ca_from(&state, None, Some(absent_caroot.as_os_str()), None, None),
        (None, false)
    );

    // A CA with both `rootCA.pem` and owner-controlled `rootCA-key.pem` is adopted.
    let external_ca = root.path().join("existing-mkcert");
    std::fs::create_dir_all(&external_ca).unwrap();
    std::fs::write(external_ca.join("rootCA.pem"), "cert").unwrap();
    std::fs::write(external_ca.join("rootCA-key.pem"), "key").unwrap();
    std::fs::set_permissions(
        external_ca.join("rootCA-key.pem"),
        std::fs::Permissions::from_mode(0o400),
    )
    .unwrap();

    let adopted =
        setup::discover_existing_ca_root_from(&state, Some(external_ca.as_os_str()), None, None)
            .expect("existing CA should be adopted");
    assert_eq!(adopted, std::fs::canonicalize(&external_ca).unwrap());
    assert_eq!(
        setup::resolve_setup_ca_from(&state, None, Some(external_ca.as_os_str()), None, None),
        (Some(adopted.clone()), true)
    );

    // An overly permissive key file is never adopted.
    let insecure_ca = root.path().join("insecure-mkcert");
    std::fs::create_dir_all(&insecure_ca).unwrap();
    std::fs::write(insecure_ca.join("rootCA.pem"), "cert").unwrap();
    std::fs::write(insecure_ca.join("rootCA-key.pem"), "key").unwrap();
    std::fs::set_permissions(
        insecure_ca.join("rootCA-key.pem"),
        std::fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert_eq!(
        setup::discover_existing_ca_root_from(&state, Some(insecure_ca.as_os_str()), None, None),
        None
    );

    // Effigy's own `<state>/ca` is not adopted as external even if `CAROOT` names it.
    let managed_ca = state.join("ca");
    std::fs::create_dir_all(&managed_ca).unwrap();
    std::fs::write(managed_ca.join("rootCA.pem"), "managed-cert").unwrap();
    std::fs::write(managed_ca.join("rootCA-key.pem"), "managed-key").unwrap();
    std::fs::set_permissions(
        managed_ca.join("rootCA-key.pem"),
        std::fs::Permissions::from_mode(0o400),
    )
    .unwrap();
    assert_eq!(
        setup::discover_existing_ca_root_from(&state, Some(managed_ca.as_os_str()), None, None),
        None
    );

    // Record the adopted CA in `effigy-setup.json` and prove `--remove` skips untrust.
    let adopted_setup = EffigySetup {
        pending: true,
        suffixes: vec!["test".to_owned()],
        #[cfg(target_os = "macos")]
        broker_digest: "fixture".to_owned(),
        ca_root: Some(adopted.clone()),
        ca_external: true,
    };
    setup::install(&state, Some(adopted_setup), || Ok(())).unwrap();
    let saved = read_effigy_setup(&state).unwrap().unwrap();
    assert!(!saved.pending);
    assert_eq!(saved.ca_root.as_deref(), Some(adopted.as_path()));
    assert!(saved.ca_external);

    let untrusted = setup::remove_trust(&state, Some(&saved), || {
        panic!("remove must never call mkcert -uninstall on an external CA")
    })
    .unwrap();
    assert!(!untrusted);
    assert!(external_ca.join("rootCA.pem").is_file());

    // Contrast: a managed CA (`ca_external: false`) does invoke untrust on remove.
    let managed_setup = EffigySetup {
        ca_root: None,
        ca_external: false,
        ..saved
    };
    let mut called = false;
    assert!(setup::remove_trust(&state, Some(&managed_setup), || {
        called = true;
        Ok(())
    })
    .unwrap());
    assert!(called);
}

#[test]
fn setup_discovers_existing_ca_from_xdg_data_home_and_home_fallbacks() {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt as _;

    let seed_ca = |dir: &Path| {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("rootCA.pem"), "cert").unwrap();
        std::fs::write(dir.join("rootCA-key.pem"), "key").unwrap();
        std::fs::set_permissions(
            dir.join("rootCA-key.pem"),
            std::fs::Permissions::from_mode(0o400),
        )
        .unwrap();
    };

    let root = Fixture::new("gateway-ca-fallback-").unwrap();
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).unwrap();

    let xdg_home = root.path().join("xdg-data");
    let xdg_ca = xdg_home.join("mkcert");
    seed_ca(&xdg_ca);

    let user_home = root.path().join("user-home");
    let home_ca = if cfg!(target_os = "macos") {
        user_home.join("Library/Application Support/mkcert")
    } else {
        user_home.join(".local/share/mkcert")
    };
    seed_ca(&home_ca);

    // `XDG_DATA_HOME` takes precedence over the platform `HOME` fallback, even
    // when `CAROOT` is present as an empty string.
    assert_eq!(
        setup::discover_existing_ca_root_from(
            &state,
            Some(OsStr::new("")),
            Some(xdg_home.as_os_str()),
            Some(user_home.as_os_str()),
        ),
        Some(std::fs::canonicalize(&xdg_ca).unwrap())
    );

    // Relative `XDG_DATA_HOME` is ignored and falls through to `HOME`.
    assert_eq!(
        setup::discover_existing_ca_root_from(
            &state,
            None,
            Some(OsStr::new("relative/xdg")),
            Some(user_home.as_os_str()),
        ),
        Some(std::fs::canonicalize(&home_ca).unwrap())
    );
}

#[test]
fn start_detached_fails_fast_when_macos_bind_broker_is_missing() {
    let root = gateway_state("gc-broker");
    let location = GatewayLocation {
        paths: private_paths(root.path()),
        home: root.path().to_owned(),
        private_root: None,
        legacy_paths: None,
    };
    let missing_broker = root.path().join("missing-bind-broker.sock");

    let start = std::time::Instant::now();
    let error = start_detached_with(
        &location,
        false,
        || ensure_macos_bind_broker(location.is_private(), &missing_broker),
        || panic!("spawn must not run when bind broker is missing"),
    )
    .unwrap_err();
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "expected fast failure without 15s wait, took {:?}",
        start.elapsed()
    );
    assert!(
        error
            .reason()
            .contains("the macOS gateway bind broker is not installed")
            && error.reason().contains("effigy gateway setup")
            && error.reason().contains("barge gateway install"),
        "{error}"
    );

    // Private mode skips the bind-broker check.
    ensure_macos_bind_broker(true, &missing_broker).unwrap();

    // A present broker socket passes preflight.
    let present_broker = root.path().join("present-bind-broker.sock");
    std::fs::write(&present_broker, "").unwrap();
    ensure_macos_bind_broker(false, &present_broker).unwrap();

    // An already-running gateway on `paths.control` reconciles without consulting the broker.
    let running_host = RunningHost::spawn(root.path());
    running_host.wait_until_ready();
    let report = start_detached_with(
        &location,
        false,
        || ensure_macos_bind_broker(location.is_private(), &missing_broker),
        || panic!("spawn must not run when control socket already answers"),
    )
    .unwrap();
    assert!(report.registered.is_empty());
}

#[test]
fn legacy_gateway_commands_offer_migration_without_spawning() {
    let root = gateway_state("gc");
    let home = root.path().to_owned();
    let state = home.join(".effigy/gateway");
    std::fs::create_dir_all(&state).unwrap();
    let uid = nix::unistd::Uid::effective().as_raw();
    std::fs::write(
        state.join("setup.json"),
        json!({"version": 1, "uid": uid, "suffixes": ["dev.cumberland.co.uk"]}).to_string(),
    )
    .unwrap();
    let location = GatewayLocation {
        paths: private_paths(&home),
        legacy_paths: Some(legacy::LegacyPaths::new(
            &home,
            &home,
            &home,
            Resolver::Macos,
        )),
        home,
        private_root: None,
    };
    let error = start_detached_with(
        &location,
        false,
        || panic!("legacy observation must precede host preflight"),
        || panic!("a legacy setup must not spawn a Barge host"),
    )
    .unwrap_err();
    assert_eq!(error.reason(), legacy::MIGRATION_HINT);

    let runtime = runtime().unwrap();
    runtime.block_on(async {
        let json: Value = serde_json::from_str(&status(&location, true).await.unwrap()).unwrap();
        assert_eq!(json["legacy_gateway_detected"], true);
        assert_eq!(json["running"], false);
        assert!(status(&location, false)
            .await
            .unwrap()
            .starts_with(legacy::MIGRATION_HINT));
        assert_eq!(
            down(&location, false).await.unwrap(),
            legacy::MIGRATION_HINT
        );
        let stopped: Value = serde_json::from_str(&down(&location, true).await.unwrap()).unwrap();
        assert_eq!(stopped["running"], false);
        assert_eq!(stopped["legacy_gateway_detected"], true);
        assert_eq!(stopped["migration_hint"], legacy::MIGRATION_HINT);
    });

    let private_location = GatewayLocation::resolve(Some(&private_args(root.path()))).unwrap();
    let private_status = runtime.block_on(status(&private_location, false)).unwrap();
    assert!(private_status.starts_with("Gateway is stopped"));
}

/// One run of the setup-offer seam with stubbed prompt, setup and start.
struct OfferRun {
    events: Vec<String>,
    prompted: String,
    result: Result<(), RunnerError>,
}

fn offer_run(
    needs_setup: Option<SetupNeeded>,
    interactive: bool,
    output_json: bool,
    answer: &str,
    start_results: Vec<Result<(), RunnerError>>,
) -> OfferRun {
    use std::cell::RefCell;
    use std::io::Cursor;

    let events = RefCell::new(Vec::<String>::new());
    let prompted = RefCell::new(String::new());
    let starts = RefCell::new(start_results.into_iter());
    let root = gateway_state("gc-offer");
    let home = root.path().to_owned();
    let location = GatewayLocation {
        paths: private_paths(&home),
        home,
        private_root: None,
        legacy_paths: None,
    };
    let result = gateway_up_with_setup_offer(
        needs_setup,
        interactive,
        output_json,
        |kind| {
            events.borrow_mut().push("prompt".to_owned());
            let mut output = Vec::new();
            let accepted = prompt_gateway_setup(
                kind,
                &mut Cursor::new(answer.as_bytes().to_vec()),
                &mut output,
            )?;
            *prompted.borrow_mut() = String::from_utf8(output).unwrap();
            Ok(accepted)
        },
        || {
            events.borrow_mut().push("setup".to_owned());
            Ok(())
        },
        || {
            events.borrow_mut().push("start".to_owned());
            starts.borrow_mut().next().expect("start stub result")
        },
        |error| classify_gateway_start_error(&location, error),
    );
    OfferRun {
        events: events.into_inner(),
        prompted: prompted.into_inner(),
        result,
    }
}

#[test]
fn missing_gateway_interactive_yes_runs_setup_then_starts() {
    for answer in ["y\n", "\n"] {
        let run = offer_run(
            Some(SetupNeeded::Missing),
            true,
            false,
            answer,
            vec![Ok(())],
        );
        run.result.unwrap();
        assert_eq!(
            run.events,
            ["prompt", "setup", "start"],
            "answer={answer:?}"
        );
        assert!(
            run.prompted.contains("not set up yet")
                && run
                    .prompted
                    .contains("Run `effigy gateway setup` now (requires sudo)? [Y/n]: "),
            "{}",
            run.prompted
        );
    }
}

#[test]
fn legacy_gateway_interactive_yes_runs_setup_then_starts() {
    let run = offer_run(
        Some(SetupNeeded::Legacy),
        true,
        false,
        "yes\n",
        vec![Ok(())],
    );
    run.result.unwrap();
    assert_eq!(run.events, ["prompt", "setup", "start"]);
    assert!(
        run.prompted.contains("legacy Effigy gateway")
            && run
                .prompted
                .contains("Run `effigy gateway setup` now (requires sudo)? [Y/n]: "),
        "{}",
        run.prompted
    );
}

#[test]
fn interactive_decline_skips_setup_and_names_the_command() {
    let run = offer_run(Some(SetupNeeded::Missing), true, false, "n\n", vec![Ok(())]);
    let error = run.result.unwrap_err();
    assert_eq!(run.events, ["prompt"]);
    let text = error.to_string();
    assert!(
        text.contains("`effigy gateway setup`") && text.contains("Next:"),
        "{text}"
    );
}

#[test]
fn non_interactive_or_json_never_prompts_or_runs_setup() {
    for (interactive, output_json) in [(false, false), (true, true), (false, true)] {
        let run = offer_run(
            Some(SetupNeeded::Missing),
            interactive,
            output_json,
            "y\n",
            vec![Ok(())],
        );
        let error = run.result.unwrap_err();
        assert!(
            run.events.is_empty(),
            "interactive={interactive} json={output_json} events={:?}",
            run.events
        );
        let text = error.to_string();
        assert!(
            text.contains("`effigy gateway setup`") && text.contains("Next:"),
            "{text}"
        );
    }
    // The legacy refusal names the in-place migration instead.
    let run = offer_run(Some(SetupNeeded::Legacy), false, false, "y\n", vec![Ok(())]);
    let text = run.result.unwrap_err().to_string();
    assert!(
        text.contains("migrate it in place") && text.contains("`effigy gateway setup`"),
        "{text}"
    );
}

#[test]
fn start_failure_classified_as_missing_offers_setup_and_retries() {
    let refused =
        RunnerError::task_invocation("the macOS gateway bind broker is not installed here");
    let run = offer_run(None, true, false, "\n", vec![Err(refused), Ok(())]);
    run.result.unwrap();
    assert_eq!(run.events, ["start", "prompt", "setup", "start"]);

    // An unclassified start failure is returned untouched, with no offer.
    let other = RunnerError::task_invocation("some unrelated start failure");
    let run = offer_run(None, true, false, "y\n", vec![Err(other)]);
    assert_eq!(run.events, ["start"]);
    assert!(run
        .result
        .unwrap_err()
        .to_string()
        .contains("some unrelated start failure"));
}

#[test]
fn json_output_alone_refuses_the_setup_prompt_on_a_terminal() {
    // Every fact favourable except the one under test: `--json` refuses.
    assert!(gateway_setup_prompt_allowed(
        false, false, false, false, true, true, true
    ));
    assert!(!gateway_setup_prompt_allowed(
        false, true, false, false, true, true, true
    ));
    assert!(!gateway_setup_prompt_allowed(
        true, false, false, false, true, true, true
    ));
    assert!(!gateway_setup_prompt_allowed(
        false, false, true, false, true, true, true
    ));
    assert!(!gateway_setup_prompt_allowed(
        false, false, false, true, true, true, true
    ));
    assert!(!gateway_setup_prompt_allowed(
        false, false, false, false, false, true, true
    ));
    assert!(!gateway_setup_prompt_allowed(
        false, false, false, false, true, false, true
    ));
    assert!(!gateway_setup_prompt_allowed(
        false, false, false, false, true, true, false
    ));
}

#[test]
fn classify_gateway_start_error_reads_broker_and_legacy_failures() {
    let root = gateway_state("gc-classify");
    let home = root.path().to_owned();
    let mut location = GatewayLocation {
        paths: private_paths(&home),
        home,
        private_root: None,
        legacy_paths: None,
    };
    let broker = RunnerError::task_invocation(
        "the macOS gateway bind broker is not installed (/run missing)",
    );
    assert_eq!(
        classify_gateway_start_error(&location, &broker),
        Some(SetupNeeded::Missing)
    );
    let legacy_error = RunnerError::task_invocation(legacy::MIGRATION_HINT);
    assert_eq!(
        classify_gateway_start_error(&location, &legacy_error),
        Some(SetupNeeded::Legacy)
    );
    let unrelated = RunnerError::task_invocation("some unrelated start failure");
    assert_eq!(classify_gateway_start_error(&location, &unrelated), None);

    // A private root never classifies into a host-state setup offer.
    location.private_root = Some(location.paths.state.clone());
    assert_eq!(classify_gateway_start_error(&location, &broker), None);
    assert_eq!(classify_gateway_start_error(&location, &legacy_error), None);
}

#[test]
fn setup_prompt_parsing_defaults_to_yes_only_on_an_answer() {
    for (answer, accepted) in [
        ("", true),
        ("y", true),
        ("Y", true),
        ("yes", true),
        (" Yes ", true),
        ("n", false),
        ("no", false),
        ("anything else", false),
    ] {
        assert_eq!(parse_setup_confirmation(answer), accepted, "{answer:?}");
    }
    // EOF is not an answer: nothing confirmed a sudo run.
    let mut output = Vec::new();
    let accepted = prompt_gateway_setup(
        SetupNeeded::Missing,
        &mut std::io::Cursor::new(Vec::<u8>::new()),
        &mut output,
    )
    .unwrap();
    assert!(!accepted);
}

#[test]
fn setup_needed_classifies_receipts_and_never_private_roots() {
    use crate::runner::gateway_client::paths::{EffigySetup, EFFIGY_SETUP_RECEIPT};

    let root = gateway_state("gc-setup-needed");
    let home = root.path().to_owned();
    let mut location = GatewayLocation {
        paths: private_paths(&home),
        home: home.clone(),
        private_root: None,
        legacy_paths: None,
    };
    let state = location.paths.state.clone();
    std::fs::create_dir_all(&state).unwrap();

    // A private root never needs host setup.
    location.private_root = Some(state.clone());
    assert_eq!(setup_needed(&location), None);
    location.private_root = None;
    // No receipt at all: the machine gateway was never set up.
    assert_eq!(setup_needed(&location), Some(SetupNeeded::Missing));

    // A pending setup is still missing; completing it counts as set up.
    let pending = EffigySetup {
        pending: true,
        suffixes: vec!["test".to_owned()],
        #[cfg(target_os = "macos")]
        broker_digest: "fixture".to_owned(),
        ca_root: None,
        ca_external: false,
    };
    std::fs::write(
        state.join(EFFIGY_SETUP_RECEIPT),
        serde_json::to_string(&pending).unwrap(),
    )
    .unwrap();
    assert_eq!(setup_needed(&location), Some(SetupNeeded::Missing));
    let complete = EffigySetup {
        pending: false,
        ..pending
    };
    std::fs::write(
        state.join(EFFIGY_SETUP_RECEIPT),
        serde_json::to_string(&complete).unwrap(),
    )
    .unwrap();
    assert_eq!(setup_needed(&location), None);

    // A Barge installation receipt also counts as set up.
    std::fs::remove_file(state.join(EFFIGY_SETUP_RECEIPT)).unwrap();
    std::fs::write(
        state.join(crate::runner::gateway_client::paths::INSTALLATION_RECEIPT),
        "{}",
    )
    .unwrap();
    assert_eq!(setup_needed(&location), None);
}

#[test]
fn a_refused_control_path_is_not_a_settled_stop_while_the_host_runs() {
    // The host closes its listener before it unlinks the path. Between those
    // two steps the path exists and refuses connections, which must keep the
    // stop open until the stopping process is gone.
    assert!(!stop_settled(ControlProbe::Refused, 7, "effigy", true));
    assert!(stop_settled(ControlProbe::Refused, 7, "effigy", false));
}

#[test]
fn probe_after_stop_distinguishes_absent_and_refused_control_paths() {
    use std::os::unix::fs::PermissionsExt;

    let root = gateway_state("gc");
    let paths = private_paths(root.path());
    let runtime = runtime().unwrap();

    assert_eq!(
        runtime.block_on(probe_after_stop(&paths)),
        ControlProbe::Absent
    );

    let listener = std::os::unix::net::UnixListener::bind(&paths.control).unwrap();
    std::fs::set_permissions(&paths.control, std::fs::Permissions::from_mode(0o600)).unwrap();
    drop(listener);
    assert_eq!(
        runtime.block_on(probe_after_stop(&paths)),
        ControlProbe::Refused
    );
}

#[test]
fn probe_after_stop_marks_a_peer_that_closes_during_handshake_as_failed() {
    use std::os::unix::fs::PermissionsExt;

    let root = gateway_state("gc");
    let paths = private_paths(root.path());
    let runtime = runtime().unwrap();

    runtime.block_on(async {
        let listener = tokio::net::UnixListener::bind(&paths.control).unwrap();
        std::fs::set_permissions(&paths.control, std::fs::Permissions::from_mode(0o600)).unwrap();
        let peer = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            drop(stream);
        });

        assert!(matches!(
            probe_after_stop(&paths).await,
            ControlProbe::Failed(_)
        ));
        peer.await.unwrap();
    });
}

#[test]
fn a_stop_settles_only_when_the_path_is_gone_or_another_host_answers() {
    assert!(stop_settled(ControlProbe::Absent, 7, "effigy", true));
    let same_host = ControlProbe::Answered {
        pid: 7,
        identity: "effigy".to_owned(),
    };
    assert!(!stop_settled(same_host, 7, "effigy", true));
    let replacement = ControlProbe::Answered {
        pid: 8,
        identity: "effigy".to_owned(),
    };
    assert!(stop_settled(replacement, 7, "effigy", true));
    let other_identity = ControlProbe::Answered {
        pid: 7,
        identity: "barge".to_owned(),
    };
    assert!(stop_settled(other_identity, 7, "effigy", true));
    assert!(!stop_settled(
        ControlProbe::Failed("connection reset".to_owned()),
        7,
        "effigy",
        true
    ));
    assert!(stop_settled(
        ControlProbe::Failed("connection reset".to_owned()),
        7,
        "effigy",
        false
    ));
}

#[test]
fn stop_wait_timeout_reports_the_last_probe_and_process_state() {
    let runtime = runtime().unwrap();
    let timeout = runtime
        .block_on(wait_for_stop_settled(
            Duration::from_millis(10),
            7,
            "effigy",
            || std::future::ready(ControlProbe::Failed("connection reset".to_owned())),
            |_| true,
        ))
        .expect_err("a failed probe from a live host should time out");

    assert!(timeout.to_string().contains("within 10ms"));
    assert!(timeout
        .to_string()
        .contains("last control probe: Failed(\"connection reset\")"));
    assert!(timeout.to_string().contains("process running: yes"));
}

#[test]
fn stop_wait_timeout_samples_process_when_the_first_probe_never_completes() {
    let runtime = runtime().unwrap();
    let timeout = runtime
        .block_on(wait_for_stop_settled(
            Duration::from_millis(10),
            7,
            "effigy",
            || std::future::pending::<ControlProbe>(),
            |_| true,
        ))
        .expect_err("a pending first probe should time out");

    assert!(timeout
        .to_string()
        .contains("last control probe: not completed"));
    assert!(timeout.to_string().contains("process running: yes"));
}
