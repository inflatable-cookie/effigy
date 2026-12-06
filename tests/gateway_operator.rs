#![cfg(unix)]

use std::os::unix::fs::DirBuilderExt;

use std::path::Path;
use std::process::{Command, Output};

use barge_gateway::{Client, Config, Election, Paths};
use effigy_test_support::{process::FixtureCommandExt, Fixture};
use serde_json::Value;

fn command(root: &Path, action: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["gateway", action, "--json"])
        .env("HOME", root)
        .env("BARGE_STATE_DIR", root.join("barge"))
        .env("EFFIGY_GATEWAY_PRIVATE_STATE_ROOT", root)
        .output_owned()
        .expect("run the isolated gateway command")
}

fn result(output: Output) -> Value {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice::<Value>(&output.stdout).expect("gateway JSON")["result"].clone()
}

#[test]
fn operator_joins_a_barge_host_and_leaves_its_shutdown_to_barge() {
    let root = Fixture::short_home("go-").expect("isolated gateway root");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("fixture runtime");
    let mut config = Config::private(root.path());
    config.identity = "barge".to_owned();
    config.control_shutdown = true;
    let Election::Host(host) = runtime.block_on(barge_gateway::elect(config)).unwrap() else {
        panic!("fixture must win the private host election");
    };
    let server = runtime.spawn(host.serve(std::future::pending()));
    let paths = Paths::new(root.path());

    let endpoints: barge_gateway::Endpoints =
        serde_json::from_slice(&std::fs::read(paths.snapshot()).unwrap()).unwrap();
    assert_eq!(endpoints.control, paths.control);
    assert!(endpoints.dns.ip().is_loopback());
    assert!(endpoints.http.ip().is_loopback());
    assert!(endpoints.https.ip().is_loopback());

    let up = result(command(root.path(), "up"));
    assert_eq!(up["identity"], "barge");
    assert_eq!(up["pid"], std::process::id());
    assert_eq!(up["private"], true);
    for action in ["down", "restart"] {
        let refused = command(root.path(), action);
        assert!(!refused.status.success(), "{refused:?}");
        let refusal: Value = serde_json::from_slice(&refused.stdout).expect("JSON refusal");
        assert!(
            refusal["error"]["message"]
                .as_str()
                .unwrap()
                .contains("barge gateway stop"),
            "{refusal}"
        );
        let live = result(command(root.path(), "status"));
        assert_eq!(live["pid"], up["pid"]);
        assert_eq!(live["https_addr"], up["https_addr"]);
    }

    runtime.block_on(async {
        let mut client = Client::connect(paths.control).await.unwrap();
        client.stop("barge").await.unwrap();
        server.await.unwrap();
    });
    assert_eq!(result(command(root.path(), "status"))["running"], false);
}

#[test]
fn operator_rejects_an_overlong_private_control_socket_path_before_startup() {
    let fixture = Fixture::short_home("go-").expect("isolated gateway root");
    let root = fixture.path().join("long-".repeat(24));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&root)
        .expect("overlong fixture root");

    let output = command(&root, "up");
    assert!(!output.status.success(), "{output:?}");
    let refusal: Value = serde_json::from_slice(&output.stdout).expect("JSON refusal");
    let message = refusal["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("resolve the gateway control socket"),
        "{output:?}"
    );
    assert!(message.contains("control.sock"), "{output:?}");
    assert!(!root.join("gateway.stderr.log").exists());
    assert!(!root.join("endpoints.json").exists());
}
