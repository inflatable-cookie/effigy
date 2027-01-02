//! The outer Rhai helper must relay build bytes before the producer closes.
//! A PTY is essential: pipe and JSON output deliberately retain capture.
use std::fs;
use std::time::{Duration, Instant};

use crate::cli::{command, remove_env, EFFIGY};
use crate::terminal::{Terminal, TerminalMode};

use super::support::temp_execution_workspace;

#[test]
fn rhai_build_output_streams_before_closure_and_receipt_parses_afterward() {
    let root = temp_execution_workspace("live-build-output");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.build]\ndescription = \"Building Linux fixture\"\nrun = [{ rhai = \"build.rhai\" }]\n",
    )
    .expect("manifest");
    fs::write(
        root.join("build.rhai"),
        r#"
let result = process::stream("sh", ["build.sh"]);
if !result["success"] { throw "build failed"; }
if fs::file_size("build.receipt") > 65536 { throw "receipt over cap"; }
let receipt = fs::env_file_map("build.receipt");
if receipt["binary"] != "fixture" || receipt["sha256"] != "fixture-digest" {
    throw "invalid receipt";
}
fs::write_file("receipt-parsed", "ok");
"#,
    )
    .expect("Rhai producer");
    fs::write(
        root.join("build.sh"),
        "set -eu\nprintf 'BUILD-STDOUT-LIVE\\n'\nprintf 'BUILD-STDERR-LIVE\\n' >&2\nwhile [ ! -f release-build ]; do sleep 0.02; done\nprintf 'binary=fixture\\nsha256=fixture-digest\\n' > build.receipt\n",
    )
    .expect("build producer");

    let mut invocation = command(&root, &["build"]);
    remove_env(
        &mut invocation,
        &["CI", "EFFIGY_MANAGED_PANE", "EFFIGY_INTERNAL_MANAGED_PANE"],
    );
    invocation
        .env("EFFIGY_EXECUTABLE", EFFIGY)
        .env("TERM", "xterm-256color");
    let mut terminal = Terminal::spawn(invocation, TerminalMode::Output);

    // This handshake proves the producer's bytes arrive while it is waiting.
    let started = Instant::now();
    let timeout = Duration::from_secs(30);
    terminal.wait_for_output(timeout, |text| {
        text.contains("BUILD-STDOUT-LIVE") && text.contains("BUILD-STDERR-LIVE")
    });
    assert!(terminal.try_wait().is_none(), "{}", terminal.output());
    assert!(
        !root.join("build.receipt").exists(),
        "{}",
        terminal.output()
    );
    fs::write(root.join("release-build"), "release").expect("release producer");

    let status = terminal.finish(timeout.saturating_sub(started.elapsed()));
    let text = terminal.output();
    assert!(status.success(), "{text}");
    assert_eq!(
        fs::read_to_string(root.join("receipt-parsed")).unwrap(),
        "ok"
    );
    assert_eq!(text.matches("BUILD-STDOUT-LIVE").count(), 1, "{text}");
    assert_eq!(text.matches("BUILD-STDERR-LIVE").count(), 1, "{text}");
    assert!(text.contains('✓') && text.contains("finished"), "{text}");
}
