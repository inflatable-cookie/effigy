use std::path::Path;

use barge_gateway::setup::{ElevatedStep, Resolver, ResolverPlan, MANAGED};
use barge_gateway::{Client, Config, Owner, Route};
use effigy_test_support::Fixture;

use crate::runner::gateway_client::desired::{upsert_desired_routes, DesiredRoute};
use crate::runner::gateway_client::paths::{host_config, HostOptions};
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
