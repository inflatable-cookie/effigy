#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use std::thread;
use std::time::{Duration, Instant};

use effigy_test_support::Fixture;
use serde_json::Value;

struct PrivateGateway(Fixture);

impl PrivateGateway {
    fn new() -> Self {
        Self(Fixture::short_home("gc").expect("private gateway root"))
    }

    fn root(&self) -> &Path {
        self.0.path()
    }

    fn command(&self, subcommand: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_effigy"))
            .args(["gateway", subcommand, "--json", "--private-state-root"])
            .arg(self.root())
            .output()
            .expect("run checkout Effigy")
    }

    fn run(&self, subcommand: &str) -> Value {
        let output = self.command(subcommand);
        assert!(
            output.status.success(),
            "{subcommand}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["result"].clone()
    }
}

impl Drop for PrivateGateway {
    fn drop(&mut self) {
        // Both detached children are scoped to this owner-only fixture root.
        // This also covers a panic after the new host starts.
        let output = self.command("down");
        if !output.status.success() && !thread::panicking() {
            panic!(
                "private gateway cleanup: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

#[test]
fn gateway_command_stops_and_restarts_a_detached_effigy_host() {
    let gateway = PrivateGateway::new();
    let up = gateway.run("up");
    assert_eq!(up["running"], true);
    assert_eq!(up["private"], true);
    let original = gateway.run("status");
    assert_eq!(original["identity"], "effigy");
    assert_eq!(up["pid"], original["pid"]);
    for field in ["dns_addr", "proxy_addr", "https_addr"] {
        let held = up[field].as_str().expect("bound listener in gateway up");
        assert_eq!(held, original[field].as_str().unwrap());
    }
    let original_pid = original["pid"].as_i64().expect("original host PID") as i32;

    assert_eq!(gateway.run("restart")["running"], true);
    let replacement = gateway.run("status");
    assert_eq!(replacement["identity"], "effigy");
    let replacement_pid = replacement["pid"].as_i64().expect("replacement host PID") as i32;
    assert_ne!(original_pid, replacement_pid);
    let log = gateway.root().join("effigy-gateway.stderr.log");
    assert_eq!(log.metadata().unwrap().permissions().mode() & 0o777, 0o600);

    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(replacement_pid),
        nix::sys::signal::Signal::SIGTERM,
    )
    .expect("signal the recorded private host");
    let deadline = Instant::now() + Duration::from_secs(5);
    while gateway.root().join("control.sock").exists() {
        assert!(
            Instant::now() < deadline,
            "SIGTERM left the control socket open"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(gateway.run("status")["running"], false);
}

#[test]
fn gateway_command_private_tls_uses_the_explicit_mkcert() {
    let root = Fixture::short_home("gctls").expect("private gateway root");
    let mkcert = root.path().join("private-mkcert");
    std::fs::write(
        &mkcert,
        r#"#!/bin/sh
set -eu
[ "$1" = "-cert-file" ] && [ "$3" = "-key-file" ] && [ "$5" = "localhost" ]
mkdir -p "$CAROOT"
printf 'fixture certificate' > "$2"
printf 'fixture key' > "$4"
printf 'fixture CA' > "$CAROOT/rootCA.pem"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&mkcert, std::fs::Permissions::from_mode(0o700)).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["gateway", "setup-tls", "--json", "--private-state-root"])
        .arg(root.path())
        .env("EFFIGY_GATEWAY_MKCERT_BIN", mkcert)
        .env("CAROOT", root.path().join("wrong-ca-root"))
        .output()
        .expect("run checkout Effigy");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let result = serde_json::from_slice::<Value>(&output.stdout).unwrap();
    assert_eq!(result["result"]["client_trust"], "explicit_fixture_ca");
    let ca = root.path().join("ca/rootCA.pem");
    assert_eq!(result["result"]["client_ca_file"].as_str(), ca.to_str());
    assert_eq!(std::fs::read_to_string(ca).unwrap(), "fixture CA");
    assert!(!root.path().join("wrong-ca-root").exists());
}
