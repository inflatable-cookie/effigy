use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use effigy_test_support::process::FixtureCommandExt;
use serde_json::Value;

use super::*;

#[test]
fn fixture_commands_without_a_private_root_refuse_operator_mutations() {
    let fixture = effigy_test_support::Fixture::new("g382-").unwrap();
    for args in [
        vec!["gateway", "up"],
        vec!["gateway", "down"],
        vec!["gateway", "setup", "--remove"],
        vec!["__gateway-run"],
        vec!["__gateway-user-run"],
    ] {
        let output = Command::new(EFFIGY)
            .args(args)
            .env("HOME", fixture.path())
            .env("EFFIGY_TEST_SUITE", "fixture-guard")
            .env_remove("EFFIGY_GATEWAY_PRIVATE_STATE_ROOT")
            .output_owned()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("private gateway root"),
            "{output:?}"
        );
        assert!(!fixture.path().join(".effigy").exists());
    }
}

#[test]
fn private_gateway_start_reuse_and_explicit_down_up_keep_lifecycle_control() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let root = private_root(fixture.path(), "gateway");
    let mut cleanup = GatewayCleanup::new(&effects, fixture.path());
    cleanup.track(&root);
    let run = |subcommand| parse_json_success(run_gateway(&root, subcommand, &effects, None, &[]));
    assert_eq!(run("status")["running"], false);
    let started = run("up");
    assert_eq!(run("up")["pid"], started["pid"]);
    let paths = barge_gateway::Paths::new(&root);
    let endpoints: barge_gateway::Endpoints =
        serde_json::from_slice(&fs::read(paths.snapshot()).unwrap()).unwrap();
    assert_eq!(endpoints.control, paths.control);
    assert_eq!(endpoints.http, socket_field(&started, "proxy_addr"));

    run("down");
    assert_eq!(run("status")["running"], false);
    assert!(!paths.control.exists());
    let started_again = run("up");
    assert_ne!(started_again["pid"], started["pid"]);
    let restarted = run("restart");
    assert_ne!(restarted["pid"], started_again["pid"]);
    assert_eq!(run("status")["pid"], restarted["pid"]);
    run("down");
    assert_eq!(run("status")["running"], false);
}

#[test]
fn private_gateway_setup_and_start_are_safe_under_a_permissive_umask() {
    use std::os::unix::fs::PermissionsExt;

    for umask in [0o002, 0o022] {
        let fixture = managed_host_fixture();
        let effects = HostEffectSentinels::new(fixture.path());
        let root = private_root(fixture.path(), "gateway");
        let mut cleanup = GatewayCleanup::new(&effects, fixture.path());
        cleanup.track(&root);
        let run =
            |subcommand| run_gateway_with_umask(&root, subcommand, &effects, None, &[], umask);
        parse_json_success(run("setup-tls"));
        let up = parse_json_success(run("up"));
        assert_eq!(parse_json_success(run("up"))["pid"], up["pid"]);
        assert_ne!(parse_json_success(run("restart"))["pid"], up["pid"]);
        for name in [
            "ca",
            "ca/rootCA-key.pem",
            "control.sock",
            "host.lock",
            "endpoints.json",
        ] {
            let mode = root.join(name).metadata().unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{name} under umask {umask:o}");
        }
        parse_json_success(run("down"));

        fs::set_permissions(&root, fs::Permissions::from_mode(0o770)).unwrap();
        let refused = run("up");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!refused.status.success(), "{refused:?}");
        assert!(command_text(&refused).contains("owner-only"), "{refused:?}");
    }
}

#[test]
fn private_gateway_shutdown_handles_owned_term_int_and_inherited_ignore() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    let foreign = Upstream::start("foreign-listener");
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    for (index, (signal, ignore_term)) in [
        (Signal::SIGTERM, false),
        (Signal::SIGINT, false),
        (Signal::SIGTERM, true),
    ]
    .into_iter()
    .enumerate()
    {
        let root = private_root(fixture.path(), &format!("g{index}"));
        let mut child = spawn_private_gateway_daemon(&root, &effects, ignore_term);
        let status = wait_for_gateway_status(&root, &mut child);
        assert_eq!(status.pid, child.id());
        kill(Pid::from_raw(child.id().try_into().unwrap()), signal).unwrap();
        assert!(child.wait().expect("reap private host").success());
        assert!(!root.join("control.sock").exists());
        let status = parse_json_success(run_gateway(&root, "status", &effects, None, &[]));
        assert_eq!(status["running"], false);
        assert!(private_gateway_http_response(foreign.address)
            .unwrap()
            .contains("foreign-listener"));
    }
}

#[test]
fn private_gateway_down_returns_only_after_its_control_socket_is_gone() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let root = private_root(fixture.path(), "down-ack");
    let mut child = spawn_private_gateway_daemon(&root, &effects, false);
    let status = wait_for_gateway_status(&root, &mut child);
    assert_eq!(status.pid, child.id());

    // `down` returns success only after the stopping host's socket path is
    // observed gone, so the path must already be absent when it returns.
    let down = run_gateway(&root, "down", &effects, None, &[]);
    assert_success(down.clone());
    assert!(
        !root.join("control.sock").exists(),
        "down returned while the control socket was still present"
    );

    let deadline = Instant::now() + Duration::from_secs(20);
    let exit = loop {
        if let Some(exit) = child.try_wait().expect("poll the private gateway") {
            break exit;
        }
        assert!(
            Instant::now() < deadline,
            "private gateway {} outlived its down",
            status.pid
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert!(exit.success(), "private gateway exited with {exit:?}");
}

#[test]
#[ignore = "needs EFFIGY_PINNED_READER_EFC1478 naming that build's binary; run `effigy proof:gateway:pinned-reader`"]
fn pinned_reader_reads_a_store_this_build_wrote() {
    let pinned = std::env::var_os("EFFIGY_PINNED_READER_EFC1478")
        .expect("EFFIGY_PINNED_READER_EFC1478 must name the pinned build's binary for this proof");
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let root = private_root(fixture.path(), "pinned-reader");
    parse_json_success(run_gateway(&root, "setup-tls", &effects, None, &[]));
    let upstream = Upstream::start("pinned-reader");
    save_private_routes(&root, &[("pinned.test", upstream.address, true)]);

    let output = Command::new(pinned)
        .args([
            "gateway",
            "status",
            "--private-state-root",
            root.to_str().expect("UTF-8 fixture path"),
            "--json",
        ])
        .env_remove("EFFIGY_GATEWAY_PRIVATE_STATE_ROOT")
        .env("HOME", &root)
        .stdin(Stdio::null())
        .output_owned()
        .expect("run the pinned build");
    let rendered = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "the pinned build could not read this store: {rendered}"
    );
    assert!(
        rendered.contains("pinned.test"),
        "the pinned build did not list the route: {rendered}"
    );
}

#[test]
fn private_gateway_keeps_a_route_whose_target_is_down() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let root = private_root(fixture.path(), "gateway");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = listener.local_addr().unwrap();
    drop(listener);
    save_private_routes(&root, &[("localhost", target, false)]);

    let mut cleanup = GatewayCleanup::new(&effects, fixture.path());
    cleanup.track(&root);
    let up = parse_json_success(run_gateway(&root, "up", &effects, None, &[]));
    let proxy = socket_field(&up, "proxy_addr");
    let failure = private_gateway_http_response(proxy).expect("gateway upstream failure");
    assert!(failure.contains("502 Bad Gateway"), "{failure}");
    let listener = TcpListener::bind(target).expect("restart the fixture upstream");
    let _upstream = Upstream::from_listener(listener, "recovered-upstream");
    let response = private_gateway_http_response(proxy).expect("gateway response");
    assert!(response.contains("recovered-upstream"), "{response}");
    parse_json_success(run_gateway(&root, "down", &effects, None, &[]));
}

/// The retry inside `private_gateway_http_response` is what absorbs the
/// macos-latest scheduling stall, so a proof must force a transport failure
/// and then a recovery: with the retry loop removed this probe fails on its
/// first attempt. The failure is forced by the server's connection order,
/// not by timing: it holds the first connection open without answering
/// until the probe abandons it at the attempt deadline, then answers the
/// next connection. Descheduling the test thread cannot skip the failure,
/// because the server only advances when connections arrive; the attempt
/// count assertion proves the recovery arrived on a second connection.
#[test]
fn private_gateway_http_response_retries_until_a_transport_failure_recovers() {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let attempts = Arc::new(AtomicUsize::new(0));
    let server_attempts = Arc::clone(&attempts);
    let server = thread::spawn(move || {
        let server_deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < server_deadline {
            let mut stream = match listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(_) => break,
            };
            stream.set_nonblocking(false).unwrap();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            let attempt = server_attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if attempt == 1 {
                // Hold the first connection without answering until the
                // probe's attempt deadline abandons it (read reaches EOF).
                let mut sink = [0_u8; 1024];
                loop {
                    match stream.read(&mut sink) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                continue;
            }
            // Read the request header before answering, mirroring
            // `respond_upstream`, so the close carries no unread data.
            let mut request = Vec::new();
            let mut chunk = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n")
                && request.len() < 16 * 1024
            {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => request.extend_from_slice(&chunk[..count]),
                }
            }
            let body = "recovered-on-retry";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.shutdown(std::net::Shutdown::Both);
            break;
        }
    });

    let response = private_gateway_http_response(address)
        .expect("probe retries after the first connection fails");
    assert!(response.contains("recovered-on-retry"), "{response}");
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "probe recovered without retrying a failed first connection"
    );
    server.join().expect("recovery server thread");
}

/// A socket read timeout is an inactivity limit each successful read
/// restarts, so a peer trickling one byte per window would keep a
/// `read_to_end` attempt alive indefinitely. The probe re-arms its read
/// timeout from the time remaining, so it gives up at its 5 s overall
/// deadline instead: three attempts bounded at 2 s, 2 s, and the remaining
/// 1 s include no completed response.
#[test]
fn private_gateway_http_response_stops_at_its_deadline_when_the_peer_trickles() {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stopped = Arc::new(AtomicBool::new(false));
    let thread_stopped = Arc::clone(&stopped);
    let server = thread::spawn(move || {
        while !thread_stopped.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Trickle well inside any inactivity window until the
                    // probe drops the connection at its deadline, which
                    // fails the next write.
                    while !thread_stopped.load(Ordering::Relaxed) {
                        if stream.write_all(b"x").is_err() {
                            break;
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let started = Instant::now();
    let response = private_gateway_http_response(address);
    let elapsed = started.elapsed();
    stopped.store(true, Ordering::Relaxed);
    server.join().expect("trickling peer thread");

    assert!(
        response.is_none(),
        "trickled partial response: {response:?}"
    );
    assert!(
        elapsed >= Duration::from_secs(4) && elapsed < Duration::from_secs(10),
        "probe stopped after {elapsed:?}, outside its bounded retries"
    );
}

#[test]
fn private_gateway_prunes_an_orphan_certificate_and_keeps_a_routed_one() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let root = private_root(fixture.path(), "gateway");
    let mut cleanup = GatewayCleanup::new(&effects, fixture.path());
    cleanup.track(&root);
    let run = |subcommand| parse_json_success(run_gateway(&root, subcommand, &effects, None, &[]));
    let upstream = Upstream::start("retained-certificate");
    run("setup-tls");
    save_private_routes(
        &root,
        &[
            ("localhost", upstream.address, true),
            ("orphan.test", upstream.address, true),
        ],
    );
    run("up");
    let kept = root.join("certs/c-localhost");
    let orphan = root.join("certs/c-orphan.test");
    for path in [&kept, &orphan] {
        let old = std::time::SystemTime::now() - Duration::from_secs(31 * 24 * 3600);
        fs::File::open(path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(old))
            .unwrap();
    }
    save_private_routes(&root, &[("localhost", upstream.address, true)]);
    run("up");
    run("down");
    let restarted = run("up");
    assert!(kept.is_file());
    assert!(!orphan.exists());
    wait_for_https_body(
        socket_field(&restarted, "https_addr"),
        &root.join("ca/rootCA.pem"),
        "retained-certificate",
    );
}

#[test]
fn private_gateway_leaves_a_tls_route_desired_until_issuance_succeeds() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let root = private_root(fixture.path(), "gateway");
    let mut cleanup = GatewayCleanup::new(&effects, fixture.path());
    cleanup.track(&root);
    let run = |subcommand| parse_json_success(run_gateway(&root, subcommand, &effects, None, &[]));
    let upstream = Upstream::start("issued-certificate");
    run("setup-tls");
    let up = run("up");
    let domain = "late-certificate.test";
    save_private_routes(&root, &[(domain, upstream.address, true)]);
    let proxy = socket_field(&up, "proxy_addr");
    let https = socket_field(&up, "https_addr");
    let ca = root.join("ca/rootCA.pem");
    let blocked = root.join("mkcert-blocked");
    fs::write(&blocked, "").unwrap();
    let refused = run("up");
    assert_eq!(refused["route_count"], 0, "{refused}");
    assert!(
        refused["warnings"].to_string().contains(domain),
        "{refused}"
    );
    assert_eq!(run("status")["desired_route_count"], 1);
    assert!(gateway_live_routes(proxy).unwrap().is_empty());
    assert_curl_verification_failure(https, &ca, domain);

    fs::remove_file(blocked).unwrap();
    assert_eq!(run("up")["route_count"], 1);
    wait_for_gateway_route(proxy, domain, None, listener_readiness_deadline());
    wait_for_verified_https(
        https,
        &ca,
        domain,
        "/",
        listener_readiness_deadline(),
        false,
        |body| body == "issued-certificate",
    );
}

#[test]
fn private_gateway_cli_serves_verified_https_and_isolates_concurrent_instances() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    write_sentinel(&foreign_ca.join("unchanged"));
    let foreign_before = fingerprint(&foreign_ca);

    let first = private_root(fixture.path(), "first");
    let second = private_root(fixture.path(), "second");
    let first_upstream = Upstream::start("first-response");
    let second_upstream = Upstream::start("second-response");
    let mut cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let run = |root, subcommand| {
        parse_json_success(run_gateway(
            root,
            subcommand,
            &effects,
            Some(&foreign_ca),
            &[],
        ))
    };
    for (root, upstream) in [(&first, &first_upstream), (&second, &second_upstream)] {
        cleanup.track(root);
        assert_eq!(
            run(root, "setup-tls")["client_trust"],
            "explicit_fixture_ca"
        );
        save_private_routes(root, &[("localhost", upstream.address, true)]);
    }
    let first_up = run(&first, "up");
    let second_up = run(&second, "up");
    let first_https = socket_field(&first_up, "https_addr");
    let second_https = socket_field(&second_up, "https_addr");
    let first_ca = first.join("ca/rootCA.pem");
    let second_ca = second.join("ca/rootCA.pem");
    assert_ne!(first_https, second_https);
    wait_for_https_body(first_https, &first_ca, "first-response");
    wait_for_https_body(second_https, &second_ca, "second-response");
    assert_curl_verification_failure(first_https, &second_ca, "localhost");
    assert_curl_verification_failure(second_https, &first_ca, "localhost");
    assert!(
        curl_websocket_for_hostname(first_https, &first_ca, "localhost")
            .contains("101 Switching Protocols")
    );

    // Neither the previous host nor Barge's saved live route table can supply
    // the replacement. The host must reconcile the machine journal on startup.
    run(&first, "down");
    assert_eq!(run(&first, "status")["desired_route_count"], 1);
    let replacement = Upstream::start("reconciled-response");
    save_private_routes(&first, &[("localhost", replacement.address, true)]);
    let mut host = spawn_private_gateway_daemon(&first, &effects, false);
    let status = wait_for_gateway_status(&first, &mut host);
    wait_for_https_body(status.endpoints.https, &first_ca, "reconciled-response");
    wait_for_https_body(second_https, &second_ca, "second-response");
    assert_eq!(run(&second, "status")["pid"], second_up["pid"]);
    run(&first, "down");
    assert!(host.wait().expect("reap restarted private host").success());
    run(&second, "down");

    assert_eq!(fingerprint(&foreign_ca), foreign_before);
    assert!(
        !effects.log.exists(),
        "private gateway attempted a host-side effect"
    );
}

#[cfg(debug_assertions)]
fn blocked_stdout() -> (std::os::unix::net::UnixStream, std::os::fd::OwnedFd) {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let (read, mut write) = UnixStream::pair().expect("fixture stdout socketpair");
    write.set_nonblocking(true).unwrap();
    loop {
        match write.write(&[0; 4096]) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("fill the fixture stdout: {error}"),
        }
    }
    write.set_nonblocking(false).unwrap();
    (read, write.into())
}

#[cfg(debug_assertions)]
pub(crate) fn run_detached_gateway_failure_actor() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let root = private_root(fixture.path(), "listener-gw");
    parse_json_success(run_gateway(
        &root,
        "setup-tls",
        &effects,
        Some(&foreign_ca),
        &[],
    ));
    let (read, write) = blocked_stdout();
    let mut client = gateway_command(&root, "up", &effects, Some(&foreign_ca), &[])
        .current_dir(fixture.path())
        .stdout(Stdio::from(write))
        .spawn_owned()
        .unwrap();
    let pid = wait_for_gateway_status(&root, &mut client).pid;
    assert!(
        client.try_wait().unwrap().is_none(),
        "up client exited before its response"
    );
    // Kill only the held caller we created. The detached daemon must still be
    // recorded even though `up` never returned a successful response.
    client.kill().unwrap();
    assert!(!client.wait().unwrap().success());
    drop(read);
    let identity = effigy_kernel::ident::process_identity(pid)
        .verified()
        .cloned()
        .expect("live fixture daemon identity");
    assert!(fixture_gateway_is_live(&identity));
    println!(
        "detached-gateway-report={}",
        serde_json::json!({"pid": pid, "identity": identity, "root": fixture.path()})
    );
    std::io::Write::flush(&mut std::io::stdout()).unwrap();
    match std::env::var("EFFIGY_GATEWAY_FAILURE_MODE")
        .unwrap()
        .as_str()
    {
        "panic" => panic!("controlled readiness failure before successful up response"),
        "exit" => std::process::exit(0),
        "timeout" => thread::sleep(Duration::from_secs(120)),
        _ => panic!("unknown failure mode"),
    }
}

#[cfg(debug_assertions)]
#[test]
fn detached_gateway_cleanup_covers_failure_exit_and_timeout_before_up_response() {
    let guard = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scripts/suite_guard.py");
    let owner = effigy_test_support::Fixture::workspace("gateway-failure-proof-").unwrap();
    for mode in ["panic", "exit", "timeout"] {
        let mut command = Command::new("python3");
        command.arg(&guard);
        if mode == "timeout" {
            command.args(["--timeout", "20"]);
        }
        let output = command
            .arg("--")
            .arg(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "detached_gateway_failure_actor",
                "--nocapture",
            ])
            .env("EFFIGY_GATEWAY_FAILURE_MODE", mode)
            .current_dir(owner.path())
            .output_owned()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let report: Value = serde_json::from_str(
            stdout
                .lines()
                .find_map(|line| {
                    line.split_once("detached-gateway-report=")
                        .map(|(_, report)| report)
                })
                .unwrap_or_else(|| panic!("{mode}: missing daemon report; {stdout}; {stderr}")),
        )
        .unwrap();
        let root = Path::new(report["root"].as_str().unwrap());
        assert!(!output.status.success(), "{mode}: failure was hidden");
        assert!(
            !fixture_gateway_is_live(&serde_json::from_value(report["identity"].clone()).unwrap()),
            "{mode}: detached gateway survived; {stderr}"
        );
        assert!(
            stderr.contains("leaked test process:"),
            "{mode}: leak not named; {stderr}"
        );
        if mode == "panic" {
            assert!(!root.exists(), "{mode}: fixture survived; {stderr}");
        } else {
            // A skipped destructor leaves the tree in the suite temp root,
            // which the run's scratch owns; it is never outside it.
            let temp = effigy_test_support::Fixture::new("effigy-place-probe-").unwrap();
            let parent = temp.path().parent().unwrap().to_path_buf();
            assert!(
                root.starts_with(&parent),
                "{mode}: fixture scratch outside the run temp root: {root:?}"
            );
            let _ = fs::remove_dir_all(root);
        }
        if mode == "timeout" {
            assert_eq!(output.status.code(), Some(124));
        }
    }
}

#[cfg(debug_assertions)]
fn fixture_gateway_is_live(identity: &effigy_kernel::ident::ProcessIdentity) -> bool {
    use effigy_kernel::{ident::ProcessState, observe::Observed};
    let pid = identity.pid;
    match effigy_kernel::ident::process_identity(pid) {
        Observed::Absent(_) => return false,
        Observed::Verified(current, _) if current != *identity => return false,
        Observed::Verified(..) => (),
        Observed::Unknown(reason) => {
            panic!("fixture gateway identity is unknown for {pid}: {reason:?}")
        }
    }
    match effigy_kernel::ident::process_state(pid) {
        Observed::Absent(_) | Observed::Verified(ProcessState::Zombie, _) => false,
        Observed::Verified(..) => true,
        Observed::Unknown(reason) => {
            panic!("fixture gateway state is unknown for {pid}: {reason:?}")
        }
    }
}
