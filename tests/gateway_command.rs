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
        // This also covers a panic after a replacement has already committed.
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
fn gateway_command_restarts_a_detached_effigy_host_without_rebinding() {
    let gateway = PrivateGateway::new();
    assert_eq!(gateway.run("up")["running"], true);
    let original = gateway.run("status");
    assert_eq!(original["identity"], "effigy");
    let original_pid = original["pid"].as_i64().expect("original host PID") as i32;

    assert_eq!(gateway.run("restart")["running"], true);
    let replacement = gateway.run("status");
    assert_eq!(replacement["identity"], "effigy");
    let replacement_pid = replacement["pid"].as_i64().expect("replacement host PID") as i32;
    assert_ne!(original_pid, replacement_pid);
    for address in ["dns_addr", "proxy_addr", "https_addr"] {
        assert_eq!(replacement[address], original[address], "{address}");
    }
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
