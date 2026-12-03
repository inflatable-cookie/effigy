#[path = "support/compose_migration.rs"]
mod compose_migration;
#[path = "support/host_lifecycle.rs"]
mod host_lifecycle;
#[path = "support/route_table_fixture.rs"]
mod route_table_fixture;
use effigy_test_support::process::{FixtureCommandExt, OwnedChild};
use route_table_fixture::RouteTableFixture;
#[path = "support/scoped_env.rs"]
mod env_test_support;

#[path = "gateway_private/managed_matrix.rs"]
mod managed_matrix;

#[path = "gateway_private/adapterless_listener.rs"]
mod adapterless_listener;

#[path = "gateway_private/fixture_sweep.rs"]
mod fixture_sweep;

use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use effigy_gateway::routes::{Route, RouteSource, RouteTable};
use serde_json::Value;
use time::{macros::format_description, OffsetDateTime};

const EFFIGY: &str = env!("CARGO_BIN_EXE_effigy");

// Container-facing CLI fixtures need an external shared parent on macOS.
fn managed_host_fixture() -> effigy_test_support::Fixture {
    effigy_test_support::Fixture::workspace("effigy-parent-fixtures-gateway-")
        .expect("owned external managed host fixture")
}

fn print_listener_owners() {
    for (program, args) in [
        ("lsof", vec!["-nP", "-iTCP", "-sTCP:LISTEN", "-Fpcn"]),
        ("ss", vec!["-tanp"]),
    ] {
        match Command::new(program).args(args).output_owned() {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                println!(
                    "listener owner inventory ({program}) status={}:\n{stdout}\nstderr: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                #[cfg(target_os = "linux")]
                if program == "lsof" {
                    for pid in stdout.lines().filter_map(|line| line.strip_prefix('p')) {
                        if let Ok(pid) = pid.parse::<u32>() {
                            println!(
                                "listener owner {pid} cwd: {:?}",
                                fs::read_link(format!("/proc/{pid}/cwd"))
                            );
                        }
                    }
                }
            }
            Err(error) => println!("listener owner inventory ({program}) unavailable: {error}"),
        }
    }
}

fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create fixture directory");
    for entry in fs::read_dir(src).expect("read fixture source") {
        let entry = entry.expect("fixture entry");
        let dest = dst.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_all(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), &dest).expect("copy fixture file");
        }
    }
}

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
    let fixture = effigy_test_support::Fixture::new("g382-").unwrap();
    let effects = HostEffectSentinels::new(fixture.path());
    let root = private_root(fixture.path(), "gateway");
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    parse_json_success(run_gateway(
        &root,
        "setup-tls",
        &effects,
        Some(&foreign_ca),
        &[],
    ));
    let mut cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    cleanup.track(&root);
    let started = parse_json_success(run_gateway(&root, "up", &effects, Some(&foreign_ca), &[]));
    let reused = parse_json_success(run_gateway(&root, "up", &effects, Some(&foreign_ca), &[]));
    assert_eq!(started["pid"], reused["pid"]);
    parse_json_success(run_gateway(&root, "down", &effects, Some(&foreign_ca), &[]));
    assert!(!root.join("gateway.pid").exists());
    let restarted = parse_json_success(run_gateway(&root, "up", &effects, Some(&foreign_ca), &[]));
    assert_ne!(started["pid"], restarted["pid"]);
    parse_json_success(run_gateway(&root, "down", &effects, Some(&foreign_ca), &[]));
    cleanup.untrack(&root);
}

/// A permissive Linux umask must not leave private gateway state that its own
/// trust validator refuses. First setup, start, reuse and restart create the CA,
/// the serial file, the certificate pair and every private directory with a
/// safe explicit mode, under `0002` and under `0022` alike, while a foreign
/// group-writable file and a symlinked entry are still refused.
#[cfg(unix)]
#[test]
fn private_gateway_setup_and_start_are_safe_under_a_permissive_umask() {
    use std::os::unix::fs::PermissionsExt;

    for umask in [0o002, 0o022] {
        let fixture = effigy_test_support::Fixture::new("g382-").unwrap();
        let effects = HostEffectSentinels::new(fixture.path());
        let root = private_root(fixture.path(), "gateway");
        let foreign_ca = fixture.path().join("foreign-ca");
        private_directory(&foreign_ca);

        let setup = parse_json_success(run_gateway_with_umask(
            &root,
            "setup-tls",
            &effects,
            Some(&foreign_ca),
            &[],
            umask,
        ));
        assert_eq!(setup["result"], "private_ca_created", "umask {umask:o}");
        let mut cleanup = GatewayCleanup::new(&effects, &foreign_ca);
        cleanup.track(&root);
        assert_private_state_modes(&root, umask);

        let started = parse_json_success(run_gateway_with_umask(
            &root,
            "up",
            &effects,
            Some(&foreign_ca),
            &[],
            umask,
        ));
        let reused = parse_json_success(run_gateway_with_umask(
            &root,
            "up",
            &effects,
            Some(&foreign_ca),
            &[],
            umask,
        ));
        assert_eq!(started["pid"], reused["pid"], "umask {umask:o}");
        for record in ["gateway.pid", "gateway.identity", "gateway.addresses.json"] {
            let mode = fs::metadata(root.join(record))
                .unwrap_or_else(|error| panic!("record {record} missing: {error}"))
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                mode & 0o077,
                0,
                "record {record} must deny group and other access under umask {umask:o}: {mode:o}"
            );
            assert_ne!(mode & 0o400, 0, "record {record} stays owner-readable");
        }
        // Reusing an existing private CA validates the same artifacts again.
        let reused_setup = parse_json_success(run_gateway_with_umask(
            &root,
            "setup-tls",
            &effects,
            Some(&foreign_ca),
            &[],
            umask,
        ));
        assert_eq!(
            reused_setup["result"], "already_configured",
            "umask {umask:o}"
        );

        parse_json_success(run_gateway_with_umask(
            &root,
            "down",
            &effects,
            Some(&foreign_ca),
            &[],
            umask,
        ));
        assert!(!root.join("gateway.pid").exists(), "umask {umask:o}");
        let restarted = parse_json_success(run_gateway_with_umask(
            &root,
            "up",
            &effects,
            Some(&foreign_ca),
            &[],
            umask,
        ));
        assert_ne!(started["pid"], restarted["pid"], "umask {umask:o}");
        parse_json_success(run_gateway_with_umask(
            &root,
            "down",
            &effects,
            Some(&foreign_ca),
            &[],
            umask,
        ));
        cleanup.untrack(&root);

        // The validator still refuses externally unsafe state: creation paths
        // must not have loosened it.
        let foreign_write = root.join("foreign-note.txt");
        fs::write(&foreign_write, b"group writable fixture\n").unwrap();
        fs::set_permissions(&foreign_write, fs::Permissions::from_mode(0o664)).unwrap();
        let loose =
            run_gateway_with_umask(&root, "setup-tls", &effects, Some(&foreign_ca), &[], umask);
        assert!(
            !loose.status.success(),
            "group-writable state must be refused under umask {umask:o}: {loose:?}"
        );
        assert!(
            command_text(&loose).contains("group and other writes"),
            "refusal must name the mode rule: {}",
            command_text(&loose)
        );
        fs::remove_file(&foreign_write).unwrap();

        let linked_entry = root.join("linked-entry");
        std::os::unix::fs::symlink(root.join("certs"), &linked_entry).unwrap();
        let linked =
            run_gateway_with_umask(&root, "setup-tls", &effects, Some(&foreign_ca), &[], umask);
        assert!(
            !linked.status.success(),
            "symlinked state must be refused under umask {umask:o}: {linked:?}"
        );
        assert!(
            command_text(&linked).contains("symlinks are not supported"),
            "refusal must name the symlink rule: {}",
            command_text(&linked)
        );
        fs::remove_file(&linked_entry).unwrap();
    }
}

/// Assert the modes first private setup leaves behind, independent of the
/// umask the caller ran with.
#[cfg(unix)]
fn assert_private_state_modes(root: &Path, umask: u32) {
    use std::os::unix::fs::PermissionsExt;

    for directory in [root.to_path_buf(), root.join("ca"), root.join("certs")] {
        let mode = fs::metadata(&directory)
            .unwrap_or_else(|error| panic!("directory {} missing: {error}", directory.display()))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode,
            0o700,
            "private directory {} under umask {umask:o}",
            directory.display()
        );
    }
    for artifact in [
        "ca/rootCA.pem",
        "ca/rootCA-key.pem",
        "ca/rootCA.srl",
        "certs/localhost.pem",
        "certs/localhost-key.pem",
    ] {
        let path = root.join(artifact);
        let mode = fs::metadata(&path)
            .unwrap_or_else(|error| panic!("artifact {artifact} missing: {error}"))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o600,
            "generated artifact {artifact} under umask {umask:o}"
        );
    }
}

/// Both streams of one fixture command, for a refusal assertion.
fn command_text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}
#[cfg(unix)]
#[test]
fn private_gateway_shutdown_handles_owned_term_int_and_inherited_ignore() {
    let fixture = effigy_test_support::Fixture::new("effigy-private-")
        .expect("fresh private shutdown fixture");
    let effects = HostEffectSentinels::new(fixture.path());
    let upstream = Upstream::start("private-gateway-ready");
    let foreign_listener = ForeignListener::bind("127.0.0.1:0".parse().unwrap());

    for (name, signal, inherit_ignored_term) in [
        ("term", nix::libc::SIGTERM, false),
        ("int", nix::libc::SIGINT, false),
        ("inherited-term", nix::libc::SIGTERM, true),
    ] {
        let root = private_root(fixture.path(), name);
        let setup = run_gateway(&root, "setup-tls", &effects, None, &[]);
        parse_json_success(setup);
        save_plain_localhost_route(&root, upstream.address);
        let store =
            effigy_gateway::endpoint_store::EndpointStore::for_routes(&root.join("routes.json"));
        let route_before = store
            .snapshot()
            .expect("authoritative endpoint snapshot")
            .routes()
            .expect("trusted private route table")
            .lookup("localhost")
            .expect("trusted localhost route")
            .clone();
        assert_eq!(
            route_before.target.as_deref(),
            Some(upstream.address.to_string()).as_deref(),
            "persisted route target before signal {signal}"
        );
        assert_eq!(
            route_before.project,
            root.display().to_string(),
            "persisted route owner before signal {signal}"
        );

        let mut child = spawn_private_gateway_daemon(&root, inherit_ignored_term);
        let addresses = wait_for_private_gateway_http_ready(
            &mut child,
            &root,
            "private-gateway-ready",
            Duration::from_secs(10),
        );
        let recorded_pid = fs::read_to_string(root.join("gateway.pid"))
            .expect("daemon PID record")
            .trim()
            .parse::<u32>()
            .expect("numeric daemon PID");
        assert_eq!(
            recorded_pid,
            child.id(),
            "the test signals its owned daemon"
        );
        assert_eq!(addresses["pid"].as_u64(), Some(u64::from(child.id())));

        // SAFETY: this test signals only the exact child process it spawned.
        let sent = unsafe { nix::libc::kill(child.id() as i32, signal) };
        assert_eq!(sent, 0, "send signal {signal} to owned private daemon");
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = child.try_wait().expect("reap signalled daemon") {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "private daemon did not finish signal {signal}; log={}",
                fs::read_to_string(root.join("daemon.log")).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "signal {signal} exited with {status}");
        for record in [
            "gateway.pid",
            "gateway.identity",
            "gateway.version",
            "gateway.addresses.json",
        ] {
            assert!(
                !root.join(record).exists(),
                "graceful signal shutdown left owned record {record}"
            );
        }
        let route_after = store
            .snapshot()
            .expect("authoritative endpoint snapshot after shutdown")
            .routes()
            .expect("retained route table")
            .lookup("localhost")
            .expect("retained localhost route")
            .clone();
        assert_eq!(
            route_after, route_before,
            "graceful signal shutdown must retain the route and its owner"
        );
    }

    let mut foreign_probe =
        TcpStream::connect_timeout(&foreign_listener.address, Duration::from_secs(2))
            .expect("foreign listener remains bound after private gateway shutdown");
    foreign_probe
        .write_all(b"still-owned\n")
        .expect("probe foreign listener");
    // The receipt is written by the fixture's own accept thread, so wait for
    // that event under a guard that keeps its original floor and stretches with
    // the host's measured load; a second of wall clock can be spent by the
    // scheduler alone.
    let deadline = Instant::now() + effigy_test_support::load_scaled_guard(Duration::from_secs(1));
    while !foreign_listener.received_request() {
        assert!(
            Instant::now() < deadline,
            "foreign listener stopped receiving"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        fs::read_to_string(&effects.log)
            .unwrap_or_default()
            .is_empty(),
        "private startup or shutdown touched a host effect"
    );
}

/// Certificates are a cache keyed by domain, and the daemon prunes an orphan
/// once it is older than the cache age. A route's certificate stays.
#[cfg(unix)]
#[test]
fn private_gateway_prunes_an_orphan_certificate_and_keeps_a_routed_one() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-private-").expect("fresh private fixture");
    let effects = HostEffectSentinels::new(fixture.path());
    let root = private_root(fixture.path(), "cert-cache");
    parse_json_success(run_gateway(&root, "setup-tls", &effects, None, &[]));
    let upstream = Upstream::start("private-gateway-cert-cache");
    save_private_routes(&root, &[("kept.test", upstream.address, true)]);

    let certs = root.join("certs");
    let old = std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 60 * 60);
    for (domain, modified) in [("kept.test", old), ("orphan.test", old)] {
        write_self_signed_cert_pair(&certs, domain, modified);
    }

    let mut child = spawn_private_gateway_daemon(&root, false);
    let deadline = Instant::now() + Duration::from_secs(20);
    // The daemon prunes the pair it did not route, and the pair is the two
    // files under `certs/`, so the wait checks both of them there.
    while certs.join("orphan.test.pem").exists() || certs.join("orphan.test-key.pem").exists() {
        if let Some(status) = child.try_wait().expect("check private daemon") {
            panic!(
                "private daemon exited before pruning ({status}); log={}",
                fs::read_to_string(root.join("daemon.log")).unwrap_or_default()
            );
        }
        assert!(
            Instant::now() < deadline,
            "the daemon did not prune the orphaned certificate; log={}",
            fs::read_to_string(root.join("daemon.log")).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !certs.join("orphan.test.pem").exists() && !certs.join("orphan.test-key.pem").exists(),
        "the orphaned pair is gone from certs/"
    );
    assert!(
        certs.join("kept.test.pem").exists() && certs.join("kept.test-key.pem").exists(),
        "a routed domain keeps its cached certificate"
    );
    child.terminate_and_wait().expect("stop private daemon");
}

/// A store this build writes is readable by a pinned build. Queue and Oxide
/// run `efc1478`, whose decoder requires the empty `imported_sha256` and
/// `quarantined` maps; the vendored shape is checked in the crate's own tests.
/// This proof runs when `EFFIGY_PINNED_READER_EFC1478` names that build's
/// binary, because the pinned build is not part of this suite.
#[cfg(unix)]
#[test]
#[ignore = "needs EFFIGY_PINNED_READER_EFC1478 naming that build's binary; run `effigy proof:gateway:pinned-reader`"]
fn pinned_reader_reads_a_store_this_build_wrote() {
    let pinned = std::env::var_os("EFFIGY_PINNED_READER_EFC1478")
        .expect("EFFIGY_PINNED_READER_EFC1478 must name the pinned build's binary for this proof");
    let fixture =
        effigy_test_support::Fixture::new("effigy-private-").expect("fresh private fixture");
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
        .env_remove(effigy_gateway::private_state::PRIVATE_STATE_ROOT_ENV)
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

/// An old route survives a failed upstream request and serves again when its
/// target returns, without re-registration.
#[cfg(unix)]
#[test]
fn private_gateway_keeps_a_route_whose_target_is_down() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-private-").expect("fresh private fixture");
    let effects = HostEffectSentinels::new(fixture.path());
    let root = private_root(fixture.path(), "route-survival");
    parse_json_success(run_gateway(&root, "setup-tls", &effects, None, &[]));
    let listener = TcpListener::bind("127.0.0.1:0").expect("bound probe port");
    let down = listener.local_addr().expect("probe address");
    drop(listener);
    save_private_routes(&root, &[("localhost", down, false)]);
    // Cross the retired sweep's age threshold without spending wall time.
    edit_live_fixture_routes(&root.join("routes.json"), |routes| {
        routes.routes.get_mut("localhost").unwrap().registered =
            OffsetDateTime::now_utc() - time::Duration::days(1);
    });

    let mut child = spawn_private_gateway_daemon(&root, false);
    wait_for_private_gateway_http_ready(
        &mut child,
        &root,
        "502 Bad Gateway",
        Duration::from_secs(20),
    );
    let routed = || {
        let status = parse_json_success(run_gateway(&root, "status", &effects, None, &[]));
        status["routes"]
            .as_array()
            .is_some_and(|routes| routes.iter().any(|route| route["domain"] == "localhost"))
    };
    assert!(routed(), "the route is listed while its target is down");

    let _upstream = Upstream::from_listener(
        TcpListener::bind(down).expect("return the target on its recorded address"),
        "target returned",
    );
    wait_for_private_gateway_http_ready(
        &mut child,
        &root,
        "target returned",
        Duration::from_secs(20),
    );

    assert!(
        routed(),
        "a route whose target is briefly down must survive: {}",
        fs::read_to_string(root.join("daemon.log")).unwrap_or_default()
    );
    child.terminate_and_wait().expect("stop private daemon");
}

#[cfg(unix)]
fn spawn_private_gateway_daemon(root: &Path, inherit_ignored_term: bool) -> PrivateGatewayChild {
    use std::os::unix::process::CommandExt;

    let log = fs::File::create(root.join("daemon.log")).expect("private daemon log");
    let stderr = log.try_clone().expect("clone private daemon log");
    let mut command = Command::new(EFFIGY);
    command
        .args([
            "__gateway-run",
            "--private-state-root",
            root.to_str().expect("UTF-8 fixture path"),
            "--dns-addr",
            "127.0.0.1:0",
            "--proxy-addr",
            "127.0.0.1:0",
            "--https-addr",
            "127.0.0.1:0",
        ])
        .env("EFFIGY_INTERNAL_SUPPRESS_HEADER", "1")
        .env("HOME", root)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr));
    // SAFETY: the pre-exec hook changes only this test-owned child's inherited
    // SIGTERM disposition before exec; the parent's signal state is untouched.
    unsafe {
        command.pre_exec(move || {
            if inherit_ignored_term
                && nix::libc::signal(nix::libc::SIGTERM, nix::libc::SIG_IGN) == nix::libc::SIG_ERR
            {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
        .spawn_owned()
        .expect("spawn private production gateway daemon")
}

#[cfg(unix)]
fn wait_for_private_gateway_http_ready(
    child: &mut PrivateGatewayChild,
    root: &Path,
    expected_body: &str,
    timeout: Duration,
) -> Value {
    let address_path = root.join("gateway.addresses.json");
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().expect("check private daemon startup") {
            panic!(
                "private daemon exited before readiness ({status}); log={}",
                fs::read_to_string(root.join("daemon.log")).unwrap_or_default()
            );
        }
        if let Ok(bytes) = fs::read(&address_path) {
            if let Ok(addresses) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(proxy_addr) = addresses["proxy_addr"].as_str() {
                    if private_gateway_http_response(proxy_addr.parse().expect("proxy address"))
                        .is_some_and(|response| response.contains(expected_body))
                    {
                        return addresses;
                    }
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "private daemon did not serve the route before timeout; log={}",
            fs::read_to_string(root.join("daemon.log")).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(15));
    }
}

#[cfg(unix)]
type PrivateGatewayChild = OwnedChild;

#[cfg(unix)]
fn private_gateway_http_response(address: SocketAddr) -> Option<String> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_millis(250)).ok()?;
    stream
        .set_read_timeout(Some(Duration::from_millis(250)))
        .ok()?;
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).ok()?;
    Some(String::from_utf8_lossy(&response).into_owned())
}

#[test]
fn private_gateway_cli_serves_verified_https_and_isolates_concurrent_instances() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-private-").expect("fresh private fixture");
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca_root = fixture.path().join("default-ca-sentinel");
    private_directory(&foreign_ca_root);
    fs::write(foreign_ca_root.join("sentinel.pem"), b"preserve me\n")
        .expect("write foreign sentinel");
    let foreign_before = fingerprint(&foreign_ca_root);

    let address_override_without_private_root = Command::new(EFFIGY)
        .args(["gateway", "status", "--json"])
        .env_remove(effigy_gateway::private_state::PRIVATE_STATE_ROOT_ENV)
        .env_remove("EFFIGY_GATEWAY_DNS_ADDR")
        .env_remove("EFFIGY_GATEWAY_PROXY_ADDR")
        .env_remove("EFFIGY_GATEWAY_HTTPS_ADDR")
        .env("EFFIGY_GATEWAY_PROXY_ADDR", "127.0.0.1:0")
        .output_owned()
        .expect("reject operator-mode address override");
    let address_override_output = format!(
        "{}{}",
        String::from_utf8_lossy(&address_override_without_private_root.stdout),
        String::from_utf8_lossy(&address_override_without_private_root.stderr)
    );
    assert!(!address_override_without_private_root.status.success());
    assert!(
        address_override_output.contains("gateway address overrides require"),
        "unexpected address override error: {address_override_output}"
    );

    let first_root = private_root(fixture.path(), "first");
    let second_root = private_root(fixture.path(), "second");
    let first_tls = run_gateway(
        &first_root,
        "setup-tls",
        &effects,
        Some(&foreign_ca_root),
        &[],
    );
    let second_tls = run_gateway(
        &second_root,
        "setup-tls",
        &effects,
        Some(&foreign_ca_root),
        &[],
    );
    let first_tls_json = parse_json_success(first_tls);
    let second_tls_json = parse_json_success(second_tls);
    for payload in [&first_tls_json, &second_tls_json] {
        assert_eq!(payload["private"], true);
        assert_eq!(payload["client_trust"], "explicit_fixture_ca");
        assert!(payload["client_ca_file"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_file()));
    }
    assert_ne!(
        fs::read(first_root.join("ca/rootCA.pem")).expect("first private CA"),
        fs::read(second_root.join("ca/rootCA.pem")).expect("second private CA"),
        "concurrent roots must own distinct trust anchors"
    );

    let first_upstream = Upstream::start("first-response");
    let second_upstream = Upstream::start("second-response");
    save_localhost_route(&first_root, first_upstream.address);
    save_localhost_route(&second_root, second_upstream.address);

    // Each path selects its private endpoint store; routes are no longer a
    // standalone JSON file.
    let first_routes =
        RouteTable::load(&first_root.join("routes.json")).expect("first private route table");
    let second_routes =
        RouteTable::load(&second_root.join("routes.json")).expect("second private route table");
    let first_route = first_routes
        .lookup("localhost")
        .expect("first private route");
    let second_route = second_routes
        .lookup("localhost")
        .expect("second private route");
    let first_target = first_upstream.address.to_string();
    let second_target = second_upstream.address.to_string();
    assert_eq!(first_route.target.as_deref(), Some(first_target.as_str()));
    assert_eq!(second_route.target.as_deref(), Some(second_target.as_str()));
    assert_ne!(first_route.project.as_str(), second_route.project.as_str());

    let missing_cert_root = private_root(fixture.path(), "missing-cert");
    make_private_subdirectory(&missing_cert_root, "ca");
    fs::copy(
        first_root.join("ca/rootCA.pem"),
        missing_cert_root.join("ca/rootCA.pem"),
    )
    .expect("copy only the public fixture CA");
    RouteTable::new()
        .save(&missing_cert_root.join("routes.json"))
        .expect("save missing-certificate route table");
    let missing_cert = run_gateway(
        &missing_cert_root,
        "up",
        &effects,
        Some(&foreign_ca_root),
        &[],
    );
    assert!(
        !missing_cert.status.success(),
        "missing server certificate must refuse startup"
    );
    assert!(!missing_cert_root.join("gateway.pid").exists());
    assert!(!missing_cert_root.join("gateway.addresses.json").exists());

    let mismatched_root = private_root(fixture.path(), "mismatched-cert");
    make_private_subdirectory(&mismatched_root, "ca");
    make_private_subdirectory(&mismatched_root, "certs");
    fs::copy(
        first_root.join("ca/rootCA.pem"),
        mismatched_root.join("ca/rootCA.pem"),
    )
    .expect("copy private fixture CA certificate");
    fs::copy(
        first_root.join("certs/localhost.pem"),
        mismatched_root.join("certs/localhost.pem"),
    )
    .expect("copy first fixture certificate");
    fs::copy(
        second_root.join("certs/localhost-key.pem"),
        mismatched_root.join("certs/localhost-key.pem"),
    )
    .expect("copy a mismatched fixture key");
    RouteTable::new()
        .save(&mismatched_root.join("routes.json"))
        .expect("save mismatched-certificate route table");
    let mismatched_cert = run_gateway(
        &mismatched_root,
        "up",
        &effects,
        Some(&foreign_ca_root),
        &[],
    );
    assert!(
        !mismatched_cert.status.success(),
        "mismatched certificate and key must refuse startup"
    );
    assert!(!mismatched_root.join("gateway.pid").exists());
    assert!(!mismatched_root.join("gateway.addresses.json").exists());

    let orphan_root = private_root(fixture.path(), "orphan-receipt");
    make_private_subdirectory(&orphan_root, "ca");
    make_private_subdirectory(&orphan_root, "certs");
    fs::copy(
        first_root.join("ca/rootCA.pem"),
        orphan_root.join("ca/rootCA.pem"),
    )
    .expect("copy orphan fixture CA");
    fs::copy(
        first_root.join("certs/localhost.pem"),
        orphan_root.join("certs/localhost.pem"),
    )
    .expect("copy orphan fixture certificate");
    fs::copy(
        first_root.join("certs/localhost-key.pem"),
        orphan_root.join("certs/localhost-key.pem"),
    )
    .expect("copy orphan fixture key");
    RouteTable::new()
        .save(&orphan_root.join("routes.json"))
        .expect("save orphan fixture routes");
    let orphan_receipt = orphan_root.join("gateway.addresses.json");
    fs::write(&orphan_receipt, b"unknown prior private ownership\n")
        .expect("write orphan ownership sentinel");
    let orphan_bytes = fs::read(&orphan_receipt).expect("orphan receipt bytes");
    let orphan_start = run_gateway(&orphan_root, "up", &effects, Some(&foreign_ca_root), &[]);
    assert!(
        !orphan_start.status.success(),
        "orphaned ownership must refuse startup"
    );
    assert_eq!(
        fs::read(&orphan_receipt).expect("preserved orphan"),
        orphan_bytes
    );
    assert!(!orphan_root.join("gateway.pid").exists());

    let dns_probe = UdpSocket::bind("127.0.0.1:0").expect("private DNS port probe");
    let dns_addr = dns_probe.local_addr().expect("private DNS probe address");
    drop(dns_probe);
    let occupied_proxy = TcpListener::bind("127.0.0.1:0").expect("collision sentinel listener");
    let proxy_addr = occupied_proxy
        .local_addr()
        .expect("collision listener address");
    let collision = run_gateway(
        &second_root,
        "up",
        &effects,
        Some(&foreign_ca_root),
        &[
            "--dns-addr",
            &dns_addr.to_string(),
            "--proxy-addr",
            &proxy_addr.to_string(),
        ],
    );
    assert!(!collision.status.success(), "a startup collision must fail");
    assert!(!second_root.join("gateway.pid").exists());
    assert!(!second_root.join("gateway.addresses.json").exists());
    assert_eq!(
        occupied_proxy
            .local_addr()
            .expect("foreign listener remains"),
        proxy_addr
    );
    assert!(
        UdpSocket::bind(dns_addr).is_ok(),
        "partially bound DNS listener must be released"
    );

    let mut cleanup = GatewayCleanup::new(&effects, &foreign_ca_root);
    let first_up = run_gateway(&first_root, "up", &effects, Some(&foreign_ca_root), &[]);
    if first_up.status.success() {
        cleanup.track(&first_root);
    }
    let first_up_json = parse_json_success(first_up);
    let second_up = run_gateway(&second_root, "up", &effects, Some(&foreign_ca_root), &[]);
    if second_up.status.success() {
        cleanup.track(&second_root);
    }
    let second_up_json = parse_json_success(second_up);

    let first_https = socket_field(&first_up_json, "https_addr");
    let second_https = socket_field(&second_up_json, "https_addr");
    assert!(first_https.ip().is_loopback() && first_https.port() >= 1024);
    assert!(second_https.ip().is_loopback() && second_https.port() >= 1024);
    assert_ne!(first_https, second_https);
    assert_ne!(first_up_json["pid"], second_up_json["pid"]);
    assert_eq!(first_up_json["private"], true);
    assert_eq!(second_up_json["private"], true);

    assert_eq!(
        curl_https(
            first_https,
            &first_root.join("ca/rootCA.pem"),
            "localhost",
            "/"
        ),
        "first-response"
    );
    assert_eq!(
        curl_https(
            second_https,
            &second_root.join("ca/rootCA.pem"),
            "localhost",
            "/"
        ),
        "second-response"
    );
    assert_curl_verification_failure(first_https, &second_root.join("ca/rootCA.pem"), "localhost");
    assert_curl_verification_failure(
        first_https,
        &first_root.join("ca/rootCA.pem"),
        "wrong-name.invalid",
    );

    let first_status = parse_json_success(run_gateway(
        &first_root,
        "status",
        &effects,
        Some(&foreign_ca_root),
        &[],
    ));
    assert_eq!(socket_field(&first_status, "https_addr"), first_https);
    assert_eq!(first_status["private"], true);

    // The managed container handoff uses this same generated `gateway up`
    // command and inherits the private root as environment configuration.
    // Stop first so the command must exercise private startup, then prove the
    // real HTTPS listener serves again through the handed-off process.
    assert_success(run_gateway(
        &first_root,
        "down",
        &effects,
        Some(&foreign_ca_root),
        &[],
    ));
    cleanup.untrack(&first_root);
    let managed_command = effigy_containers::session::managed_gateway_command(EFFIGY);
    let managed = Command::new("sh")
        .args(["-lc", &managed_command])
        .env(
            effigy_gateway::private_state::PRIVATE_STATE_ROOT_ENV,
            &first_root,
        )
        .env(
            "EFFIGY_GATEWAY_MKCERT_BIN",
            effects.private_mkcert.as_os_str(),
        )
        .env("EFFECT_LOG", effects.log.as_os_str())
        .env("MKCERT_CALLS", effects.mkcert_calls.as_os_str())
        .env("CAROOT", &foreign_ca_root)
        .env("FOREIGN_CAROOT", &foreign_ca_root)
        .env("PATH", &effects.env_path)
        .output_owned()
        .expect("run managed gateway command");
    if managed.status.success() {
        cleanup.track(&first_root);
    }
    assert_success(managed);
    let managed_status = parse_json_success(run_gateway(
        &first_root,
        "status",
        &effects,
        Some(&foreign_ca_root),
        &[],
    ));
    let managed_https = socket_field(&managed_status, "https_addr");
    assert_eq!(
        curl_https(
            managed_https,
            &first_root.join("ca/rootCA.pem"),
            "localhost",
            "/"
        ),
        "first-response"
    );

    let replacement_upstream = Upstream::start("reloaded-response");
    save_localhost_route(&first_root, replacement_upstream.address);
    wait_for_https_body(
        managed_https,
        &first_root.join("ca/rootCA.pem"),
        "reloaded-response",
    );
    let websocket = curl_websocket(managed_https, &first_root.join("ca/rootCA.pem"));
    assert!(
        websocket.contains("101 Switching Protocols"),
        "WebSocket upgrade did not pass through the private HTTPS proxy: {websocket}"
    );

    assert_eq!(
        curl_https(
            second_https,
            &second_root.join("ca/rootCA.pem"),
            "localhost",
            "/"
        ),
        "second-response",
        "stopping and restarting the first root must not affect its neighbor"
    );
    assert_success(run_gateway(
        &second_root,
        "down",
        &effects,
        Some(&foreign_ca_root),
        &[],
    ));
    cleanup.untrack(&second_root);
    assert_success(run_gateway(
        &first_root,
        "down",
        &effects,
        Some(&foreign_ca_root),
        &[],
    ));
    cleanup.untrack(&first_root);

    assert!(!first_root.join("gateway.pid").exists());
    assert!(!first_root.join("gateway.addresses.json").exists());
    assert!(!second_root.join("gateway.pid").exists());
    assert!(!second_root.join("gateway.addresses.json").exists());
    assert_eq!(fingerprint(&foreign_ca_root), foreign_before);
    assert!(
        !effects.log.exists() || fs::read(&effects.log).expect("effect log").is_empty(),
        "private startup invoked a blocked host-effect command: {}",
        fs::read_to_string(&effects.log).unwrap_or_default()
    );
    let mkcert_calls = fs::read_to_string(&effects.mkcert_calls).expect("private mkcert calls");
    let expected_mkcert_calls = format!(
        "{}|localhost\n{}|localhost\n",
        first_root.join("ca").display(),
        second_root.join("ca").display()
    );
    assert_eq!(
        mkcert_calls, expected_mkcert_calls,
        "private TLS must use the explicit fixture executable and keep CAROOT inside each instance"
    );

    println!(
        "private gateway proof: first root={} pid={} dns={} proxy={} https={}, second root={} pid={} dns={} proxy={} https={}, managed root={} pid={} dns={} proxy={} https={}",
        first_up_json["gateway_dir"].as_str().expect("first private root"),
        first_up_json["pid"],
        first_up_json["dns_addr"].as_str().expect("first DNS address"),
        first_up_json["proxy_addr"].as_str().expect("first proxy address"),
        first_https,
        second_up_json["gateway_dir"].as_str().expect("second private root"),
        second_up_json["pid"],
        second_up_json["dns_addr"].as_str().expect("second DNS address"),
        second_up_json["proxy_addr"].as_str().expect("second proxy address"),
        second_https,
        managed_status["gateway_dir"].as_str().expect("managed private root"),
        managed_status["pid"],
        managed_status["dns_addr"].as_str().expect("managed DNS address"),
        managed_status["proxy_addr"].as_str().expect("managed proxy address"),
        managed_https
    );
}

#[test]
fn managed_host_dependent_replacement_preserves_routes_and_scope_teardown() {
    // Text failures retain the original error, which detached JSON deliberately
    // reduces to structural state; each front proves its committed claim once.
    managed_host_dependent_replacement_proof(ManagedHostDependentProof::Replacement);
}

#[test]
fn managed_host_startup_failures_and_recovery_settle() {
    managed_host_dependent_replacement_proof(ManagedHostDependentProof::StartupFailures);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManagedHostDependentProof {
    Replacement,
    StartupFailures,
}

fn managed_host_dependent_replacement_proof(proof: ManagedHostDependentProof) {
    let mut phase_started = Instant::now();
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
    let ca_path = private_gateway.join("ca/rootCA.pem");

    let primary = fixture.path().join("primary");
    fs::create_dir(&primary).expect("primary fixture checkout");
    fs::write(
        primary.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n",
    )
    .expect("write fixture compose file");
    fs::write(
        primary.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed manifest before git commit");
    git(&primary, &["init", "--initial-branch=main"]);
    git(&primary, &["config", "user.name", "Listener Fixture"]);
    git(
        &primary,
        &["config", "user.email", "listener-fixture@example.invalid"],
    );
    git(&primary, &["add", "compose.yml", "effigy.toml"]);
    git(&primary, &["commit", "-m", "fixture base"]);

    let child_binary = std::env::current_exe().expect("integration test binary");
    let mut checkouts = vec![(
        primary.clone(),
        "host-listener-main",
        "main.host.test",
        "primary-body",
    )];
    if proof == ManagedHostDependentProof::Replacement {
        let first_worktree = fixture.path().join("worktree-one");
        git(
            &primary,
            &[
                "worktree",
                "add",
                "-b",
                "listener-fixture-one",
                first_worktree.to_str().unwrap(),
                "HEAD",
            ],
        );
        checkouts.push((
            first_worktree,
            "host-listener-one",
            "one.host.test",
            "worktree-one-body",
        ));
    }
    for (index, (checkout, profile, domain, body)) in checkouts.iter().enumerate() {
        let state_dir = fixture.path().join(format!("listener-control-{index}"));
        fs::create_dir(&state_dir).expect("listener control directory");
        write_listener_fixture_manifest(ListenerFixtureManifest {
            checkout,
            profile,
            domain,
            body,
            child_binary: &child_binary,
            control_dir: &state_dir,
            bind: "127.0.0.1:0",
            readiness_timeout_secs: 20,
            never_ready: false,
        });
    }

    // The replacement proof needs one dependent and one independent sibling;
    // startup-failure cases use only the app listener they exercise.
    let dependent_count = usize::from(proof == ManagedHostDependentProof::Replacement);
    for (index, (checkout, _, domain, _)) in checkouts.iter().take(dependent_count).enumerate() {
        let controls = fixture.path().join(format!("dependent-control-{index}"));
        fs::create_dir(&controls).unwrap();
        let path = checkout.join("effigy.toml");
        let mut manifest: toml::Value =
            toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let consumer = &mut manifest["containers"]["web"]["host_processes"][0];
        consumer["run"] = toml::Value::String(
            "printf 'internal=%s public=%s generation=%s\\n' \"$EFFIGY_MANAGED_HOST_APP_INTERNAL_URL\" \"$EFFIGY_MANAGED_HOST_APP_PUBLIC_URL\" \"$EFFIGY_MANAGED_HOST_APP_GENERATION\"; exec \"$FIXTURE_BINARY\" --ignored --exact managed_listener_fixture_child --nocapture".into());
        let mut env = toml::map::Map::new();
        env.insert(
            "FIXTURE_BINARY".into(),
            toml::Value::String(child_binary.display().to_string()),
        );
        env.insert(
            "FIXTURE_BODY".into(),
            toml::Value::String("dependent".into()),
        );
        for (key, file) in [
            ("FIXTURE_PREVIOUS_PORT_FILE", "previous-port"),
            ("FIXTURE_RESTART_FILE", "restart"),
            ("FIXTURE_PAUSED_FILE", "paused"),
            ("FIXTURE_CONTINUE_FILE", "continue"),
            ("FIXTURE_READINESS_REFUSED_FILE", "readiness-refused"),
        ] {
            env.insert(
                key.into(),
                toml::Value::String(controls.join(file).display().to_string()),
            );
        }
        consumer
            .as_table_mut()
            .unwrap()
            .insert("env".into(), toml::Value::Table(env));
        // The dependent exercises replacement/teardown, not dynamic port
        // selection. Keep it outside client ephemeral ports so readiness
        // traffic cannot take its address before its child starts. The app
        // above still proves :0 allocation in every scope and both CLI fronts.
        let bind =
            fixture_listener_address(&format!("dependent:{index}:{}", fixture.path().display()));
        let listener: toml::Value = toml::from_str(&format!(
            "bind = {}\n[readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n[route]\ndomain = {}\ntls = true\n", toml_quote(&bind), toml_quote(&format!("dependent.{domain}")))).unwrap();
        consumer
            .as_table_mut()
            .unwrap()
            .insert("listener".into(), listener);
        fs::write(path, toml::to_string(&manifest).unwrap()).unwrap();
    }

    let mut container_cleanup = ManagedContainerCleanup {
        checkouts: checkouts
            .iter()
            .map(|(checkout, ..)| checkout.clone())
            .collect(),
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };
    if proof == ManagedHostDependentProof::StartupFailures {
        managed_host_startup_failure_proof(ManagedHostStartupFailureProof {
            fixture_path: fixture.path(),
            private_gateway: &private_gateway,
            https_address,
            ca_path: &ca_path,
            primary_checkout: &primary,
            primary_profile: "host-listener-main",
            primary_body: "primary-body",
            child_binary: &child_binary,
            container_cleanup: &container_cleanup,
        });
        assert!(
            !effects.log.exists() || fs::read(&effects.log).unwrap_or_default().is_empty(),
            "managed listener proof invoked a host-global effect"
        );
        return;
    }
    // Phase durations are diagnostics for the slow-timeout bound, not product
    // performance claims. Keep each lifecycle proof independently bounded.
    println!("dependent replacement: cold managed listener startups");
    let mut children = checkouts
        .iter()
        .enumerate()
        .map(|(index, (checkout, ..))| {
            // Keep one text-front witness in the same fixture as the complete
            // JSON replacement proof, avoiding a second cold gateway setup.
            let args: &[&str] = if index == 0 {
                &["up", "--detach"]
            } else {
                &["up", "--detach", "--json"]
            };
            spawn_container_cli(checkout, &container_cleanup, args)
        })
        .collect::<Vec<_>>();
    let startup_results = children
        .drain(..)
        .map(|child| child.wait_with_output().expect("wait for container up"))
        .collect::<Vec<_>>();
    for (index, result) in startup_results.iter().enumerate() {
        if !result.status.success() {
            print_listener_owners();
            println!("private activation diagnostic: {result:?}");
            let (checkout, profile, ..) = &checkouts[index];
            let runtime = checkout
                .join(".effigy/runtime/host-processes/web")
                .join(profile);
            for name in [
                "app.log",
                "app.listener.json",
                "consumer.log",
                "consumer.listener.json",
            ] {
                println!(
                    "managed listener startup diagnostic for {profile}/{name}: {}",
                    fs::read_to_string(runtime.join(name))
                        .unwrap_or_else(|error| format!("unavailable: {error}"))
                );
            }
        }
    }
    let mut reports = Vec::with_capacity(2);
    for (index, result) in startup_results.into_iter().enumerate() {
        if index == 0 {
            assert!(
                result.status.success(),
                "cold text startup failed: {result:?}"
            );
        } else {
            reports.push(parse_json_success(result));
        }
    }
    assert_eq!(reports.len(), checkouts.len() - 1);
    println!(
        "dependent replacement phase: cold JSON starts {:?}",
        phase_started.elapsed()
    );
    phase_started = Instant::now();
    println!("dependent replacement: cold scopes published");
    let table = effigy_gateway::routes::RouteTable::load(&private_gateway.join("routes.json"))
        .expect("committed endpoint routes");
    let mut effective_domains = Vec::with_capacity(checkouts.len());
    for (index, (checkout, profile, declared_domain, _)) in checkouts.iter().enumerate() {
        assert!(
            fixture
                .path()
                .join(format!("listener-control-{index}/readiness-refused"))
                .is_file(),
            "fixture listener should not answer readiness until it is ready"
        );
        let state = read_json_file(&host_lifecycle::path(checkout, "web", profile, "app"));
        assert_eq!(state["status"], "ready");
        let route = table
            .routes
            .values()
            .find(|route| {
                route.project == checkout.display().to_string()
                    && route
                        .managed_listener
                        .as_ref()
                        .is_some_and(|owner| owner.owner.ends_with("|app"))
            })
            .expect("each cold scope committed its app endpoint");
        let domain = route.domain.clone();
        if index == 0 {
            assert_eq!(domain, *declared_domain);
        } else {
            // A linked worktree publishes its checkout-scoped name instead.
            assert_ne!(domain, *declared_domain);
            assert!(domain.ends_with(".test"));
            let listener = &reports[index - 1]["managed_host_listeners"][0];
            assert_eq!(listener["status"], "ready");
            assert_eq!(listener["declared_route_domain"], *declared_domain);
            assert_eq!(listener["route_domain"], domain);
            assert_eq!(listener["address"], state["address"]);
            assert_eq!(listener["internal_url"], state["internal_url"]);
            assert_eq!(listener["public_url"], format!("https://{domain}"));
            assert_eq!(listener["route_tls"], true);
        }
        effective_domains.push(domain);
    }
    // The rest of the proof uses each checkout's effective name, so routes,
    // Host headers and dependent URLs are checked against what was published.
    let checkouts = checkouts
        .iter()
        .zip(effective_domains)
        .map(|((checkout, profile, _declared, body), effective)| {
            (checkout.clone(), *profile, effective, *body)
        })
        .collect::<Vec<_>>();

    let listener_state_path = |checkout: &Path, profile: &str, process: &str| {
        checkout
            .join(".effigy/runtime/host-processes/web")
            .join(profile)
            .join(format!("{process}.listener.json"))
    };
    let app_states = checkouts
        .iter()
        .map(|(checkout, profile, ..)| {
            read_json_file(&listener_state_path(checkout, profile, "app"))
        })
        .collect::<Vec<_>>();
    let addresses = app_states
        .iter()
        .map(|state| {
            state["address"]
                .as_str()
                .unwrap()
                .parse::<SocketAddr>()
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert!(addresses.iter().all(|address| address.ip().is_loopback()));
    assert_eq!(
        addresses
            .iter()
            .map(|address| address.port())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        checkouts.len()
    );

    let mut prior_consumer_logs = Vec::new();
    for (index, ((checkout, profile, domain, body), state)) in
        checkouts.iter().zip(app_states.iter()).enumerate()
    {
        let socket_probe = TcpStream::connect_timeout(&addresses[index], Duration::from_secs(2));
        assert!(
            socket_probe.is_ok(),
            "reported listener {} stopped accepting connections; state={}, log={}",
            addresses[index],
            state,
            fs::read_to_string(
                checkout
                    .join(".effigy/runtime/host-processes/web")
                    .join(profile)
                    .join("app.log")
            )
            .unwrap_or_default()
        );
        let mut socket_probe = socket_probe.expect("asserted managed listener connection");
        let route = effigy_gateway::routes::RouteTable::load(&private_gateway.join("routes.json"))
            .unwrap()
            .lookup(domain)
            .cloned()
            .expect("published managed listener route");
        assert_eq!(
            route.target.as_deref(),
            Some(state["address"].as_str().unwrap())
        );
        write!(
            socket_probe,
            "GET / HTTP/1.1\r\nHost: {domain}\r\nConnection: close\r\n\r\n"
        )
        .expect("write direct managed listener request");
        let mut direct_response = String::new();
        socket_probe
            .read_to_string(&mut direct_response)
            .expect("read direct managed listener response");
        assert!(
            direct_response.contains(&format!("{body}@{}", state["process"]["identity"]["pid"])),
            "the reserved listener returned an unexpected response: {direct_response}"
        );
        let gateway_response = wait_for_listener_https(
            https_address,
            &ca_path,
            domain,
            state,
            body,
            Instant::now() + Duration::from_secs(5),
        );
        let expected_body = format!("{body}@{}", state["process"]["identity"]["pid"]);
        assert!(
            gateway_response.contains("200 OK") && gateway_response.contains(&expected_body),
            "gateway request for {domain} did not reach its owned listener: response={gateway_response}; state={state}; route={route:?}; app_log={}; requests={}; gateway_stderr={}",
            fs::read_to_string(checkout.join(".effigy/runtime/host-processes/web").join(profile).join("app.log"))
                .unwrap_or_default(),
            fs::read_to_string(fixture.path().join(format!("listener-control-{index}/readiness-refused.requests.log")))
                .unwrap_or_default(),
            fs::read_to_string(private_gateway.join("gateway.stderr.log")).unwrap_or_default()
        );
        let consumer_log = checkout
            .join(".effigy/runtime/host-processes/web")
            .join(profile)
            .join("consumer.log");
        wait_for_file_contains(
            &consumer_log,
            &format!(
                "internal={} public=https://{} generation={}",
                state["internal_url"].as_str().unwrap(),
                domain,
                state["generation"].as_str().unwrap()
            ),
            Duration::from_secs(10),
        );
        prior_consumer_logs.push((consumer_log, state.clone()));
    }

    let old_dependent = read_json_file(&listener_state_path(
        &primary,
        "host-listener-main",
        "consumer",
    ));
    assert_eq!(old_dependent["status"], "ready");
    let (primary_checkout, primary_profile, primary_domain, primary_body) = &checkouts[0];
    let old_state = &app_states[0];
    let old_address = addresses[0];
    let state_dir = fixture.path().join("listener-control-0");
    fs::write(state_dir.join("restart"), "restart\n").expect("request real child restart");
    wait_for_path_exists(
        &state_dir.join("listener-paused"),
        Duration::from_secs(10),
        "listener release before foreign reuse",
    );
    // The withdrawn generation no longer serves; its successor binds the same
    // reserved port again.
    fs::write(state_dir.join("continue-exit"), "continue\n").expect("allow old generation to exit");
    let deadline = Instant::now() + Duration::from_secs(20);
    let new_state = wait_for_listener_generation(
        &listener_state_path(primary_checkout, primary_profile, "app"),
        &private_gateway.join("routes.json"),
        primary_domain,
        old_state["generation"].as_str().unwrap(),
        deadline.saturating_duration_since(Instant::now()),
    );
    let new_address = new_state["address"]
        .as_str()
        .unwrap()
        .parse::<SocketAddr>()
        .unwrap();
    assert_eq!(
        new_address, old_address,
        "a restart keeps the port the endpoint store reserved for this listener"
    );
    assert_ne!(new_state["generation"], old_state["generation"]);
    // The superseded generation is settled before the successor is accepted:
    // no published route still names its generation or endpoint, while the
    // successor keeps the same scoped domain (a841af96/b1bf877f).
    assert_generation_withdrawn(
        &private_gateway.join("routes.json"),
        primary_domain,
        old_state,
        &new_state,
        "app restart",
    );
    assert_ne!(
        new_state["process"]["identity"]["pid"],
        old_state["process"]["identity"]["pid"]
    );
    wait_for_listener_https(
        https_address,
        &ca_path,
        primary_domain,
        &new_state,
        primary_body,
        deadline,
    );
    let consumer_log = &prior_consumer_logs[0].0;
    wait_for_file_contains(
        consumer_log,
        &format!(
            "internal={} public=https://{} generation={}",
            new_state["internal_url"].as_str().unwrap(),
            primary_domain,
            new_state["generation"].as_str().unwrap()
        ),
        Duration::from_secs(15),
    );
    // This dependent witness establishes publication and ownership only;
    // the app's actual HTTPS serving witness is checked above.
    let dependent_successor = wait_for_listener_generation(
        &listener_state_path(primary_checkout, primary_profile, "consumer"),
        &private_gateway.join("routes.json"),
        &format!("dependent.{primary_domain}"),
        old_dependent["generation"].as_str().unwrap(),
        Duration::from_secs(20),
    );
    assert_ne!(
        dependent_successor["process"]["identity"]["pid"],
        old_dependent["process"]["identity"]["pid"]
    );
    assert_eq!(dependent_successor["status"], "ready");
    // Handover success is only observed here once the losing dependent scope is
    // settled: the published table no longer names its generation or endpoint,
    // and the successor owns the dependent domain.
    assert_generation_withdrawn(
        &private_gateway.join("routes.json"),
        &format!("dependent.{primary_domain}"),
        &old_dependent,
        &dependent_successor,
        "dependent replacement",
    );
    println!("published dependent replacement: predecessor={} old_child={} successor={} new_child={} dependency_generation={} selected_phase=published native_exit_and_group_settlement=true",
        old_dependent["generation"], old_dependent["process"]["identity"]["pid"], dependent_successor["generation"], dependent_successor["process"]["identity"]["pid"], new_state["generation"]);
    println!(
        "dependent replacement phase: app and dependent replacement {:?}",
        phase_started.elapsed()
    );
    phase_started = Instant::now();
    let websocket = curl_websocket_for_hostname(https_address, &ca_path, primary_domain);
    assert!(
        websocket.contains("101 Switching Protocols"),
        "managed listener WebSocket upgrade did not pass through verified private HTTPS: {websocket}; gateway={}",
        fs::read_to_string(private_gateway.join("gateway.stderr.log")).unwrap_or_default()
    );

    // The sibling worktree's published route keeps serving: replacement in one
    // scope never touches another scope's listener.
    println!("dependent replacement: replacement published and serving");
    let sibling_domain = checkouts[1].2.as_str();
    let sibling_state = &app_states[1];
    let route_path = private_gateway.join("routes.json");
    wait_for_listener_https(
        https_address,
        &ca_path,
        sibling_domain,
        sibling_state,
        checkouts[1].3,
        Instant::now() + Duration::from_secs(5),
    );

    let down = run_container_cli(primary_checkout, &container_cleanup, &["down", "--json"]);
    assert_success(down);
    container_cleanup
        .checkouts
        .retain(|checkout| checkout != primary_checkout);
    assert!(
        effigy_gateway::routes::RouteTable::load(&private_gateway.join("routes.json"))
            .unwrap()
            .lookup(primary_domain)
            .is_none(),
        "scoped stop must remove its exact listener route"
    );
    let primary_stopped_state = read_json_file(&listener_state_path(
        primary_checkout,
        primary_profile,
        "app",
    ));
    assert_eq!(primary_stopped_state["status"], "stopped");
    assert!(
        primary_stopped_state["route_owner"].is_null()
            && primary_stopped_state["process"]["identity"]["pid"].is_null(),
        "scoped stop retained a managed listener generation: {primary_stopped_state}"
    );
    let stopped_dependent = read_json_file(&listener_state_path(
        primary_checkout,
        primary_profile,
        "consumer",
    ));
    assert_eq!(stopped_dependent["status"], "stopped");
    assert!(
        stopped_dependent["process"]["identity"]["pid"].is_null()
            && stopped_dependent["route_owner"].is_null()
    );
    for (checkout, profile, domain, body) in checkouts.iter().skip(1) {
        let state = read_json_file(&listener_state_path(checkout, profile, "app"));
        wait_for_listener_https(
            https_address,
            &ca_path,
            domain,
            &state,
            body,
            Instant::now() + Duration::from_secs(5),
        );
    }
    println!("dependent replacement: scoped stop settled, siblings serving");

    for (checkout, profile, domain, _) in checkouts.iter().skip(1) {
        let down = run_container_cli(checkout, &container_cleanup, &["down", "--json"]);
        assert_success(down);
        container_cleanup
            .checkouts
            .retain(|active| active != checkout);
        let state = read_json_file(&listener_state_path(checkout, profile, "app"));
        assert_eq!(state["status"], "stopped");
        assert!(
            state["route_owner"].is_null() && state["process"]["identity"]["pid"].is_null(),
            "sibling scope teardown retained a listener generation: {state}"
        );
        assert!(
            effigy_gateway::routes::RouteTable::load(&route_path)
                .unwrap()
                .lookup(domain)
                .is_none(),
            "sibling teardown must remove only its listener route"
        );
    }
    println!(
        "dependent replacement phase: sibling preservation and scope teardown {:?}",
        phase_started.elapsed()
    );

    let generation_receipts = checkouts
        .iter()
        .enumerate()
        .map(|(index, (_, profile, ..))| {
            let state = if index == 0 {
                &new_state
            } else {
                &app_states[index]
            };
            serde_json::json!({
                "profile": profile,
                "runtime_generation": state["runtime_generation"],
                "generation": state["generation"],
                "address": state["address"],
                "supervisor_pid": state["supervisor_pid"],
                "child_pid": state["process"]["identity"]["pid"],
            })
        })
        .collect::<Vec<_>>();

    assert!(
        !effects.log.exists() || fs::read(&effects.log).unwrap_or_default().is_empty(),
        "managed listener proof invoked a host-global effect"
    );
    println!(
        "managed listener proof: profiles={:?}, addresses={addresses:?}, restarted={} -> {new_address}, private_https={}, sibling_routes_preserved=true",
        checkouts.iter().map(|(_, profile, ..)| profile).collect::<Vec<_>>(),
        old_address,
        https_address
    );
    println!(
        "managed listener generation and cleanup receipts: generations={}, primary_route_removed=true, worktree_routes_removed=true, private_host_effects=none",
        serde_json::Value::Array(generation_receipts)
    );
}

struct ManagedHostStartupFailureProof<'a> {
    fixture_path: &'a Path,
    private_gateway: &'a Path,
    https_address: SocketAddr,
    ca_path: &'a Path,
    primary_checkout: &'a Path,
    primary_profile: &'a str,
    primary_body: &'a str,
    child_binary: &'a Path,
    container_cleanup: &'a ManagedContainerCleanup,
}

fn managed_host_startup_failure_proof(proof: ManagedHostStartupFailureProof<'_>) {
    let ManagedHostStartupFailureProof {
        fixture_path,
        private_gateway,
        https_address,
        ca_path,
        primary_checkout,
        primary_profile,
        primary_body,
        child_binary,
        container_cleanup,
    } = proof;
    let mut phase_started = Instant::now();
    let route_path = private_gateway.join("routes.json");
    let listener_state_path = |checkout: &Path, profile: &str, process: &str| {
        checkout
            .join(".effigy/runtime/host-processes/web")
            .join(profile)
            .join(format!("{process}.listener.json"))
    };
    let control_dir = fixture_path.join("listener-control-0");
    let fixed_collision = TcpListener::bind("127.0.0.1:0").expect("foreign fixed-port listener");
    let fixed_address = fixed_collision.local_addr().unwrap();
    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: primary_checkout,
        profile: primary_profile,
        domain: "collision.host.test",
        body: primary_body,
        child_binary,
        control_dir: &control_dir,
        bind: &fixed_address.to_string(),
        readiness_timeout_secs: 5,
        never_ready: false,
    });
    let collision = run_container_cli(
        primary_checkout,
        container_cleanup,
        &["up", "--detach", "--json"],
    );
    assert!(
        !collision.status.success(),
        "strict fixed-port collision must fail"
    );
    assert_eq!(fixed_collision.local_addr().unwrap(), fixed_address);
    assert!(
        effigy_gateway::routes::RouteTable::load(&private_gateway.join("routes.json"))
            .unwrap()
            .lookup("collision.host.test")
            .is_none()
    );
    drop(fixed_collision);
    let collision_down =
        run_container_cli(primary_checkout, container_cleanup, &["down", "--json"]);
    assert_success(collision_down);
    println!("managed host startup failure: fixed-port collision refused");
    let collision_stopped = read_json_file(&listener_state_path(
        primary_checkout,
        primary_profile,
        "app",
    ));
    assert!(
        matches!(
            collision_stopped["status"].as_str(),
            Some("failed" | "stopped")
        ),
        "collision cleanup did not reach a terminal state: {collision_stopped}; supervisor_log={}",
        fs::read_to_string(
            listener_state_path(primary_checkout, primary_profile, "app").with_file_name("app.log")
        )
        .unwrap_or_default()
        .lines()
        .filter(|line| line.starts_with("[effigy host-process]"))
        .rev()
        .take(16)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n")
    );
    assert!(
        collision_stopped["process"]["identity"]["pid"].is_null(),
        "collision cleanup retained its child: {collision_stopped}"
    );
    let collision_generation = collision_stopped["generation"].clone();

    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: primary_checkout,
        profile: primary_profile,
        domain: "delayed.host.test",
        body: primary_body,
        child_binary,
        control_dir: &control_dir,
        bind: "127.0.0.1:0",
        readiness_timeout_secs: 1,
        never_ready: true,
    });
    let delayed = run_container_cli_with_env(
        primary_checkout,
        container_cleanup,
        &["up", "--detach", "--json"],
        &[(
            "EFFIGY_TEST_HOST_PROCESS_START_PUBLICATION_DELAY_MS",
            "7000",
        )],
    );
    assert!(
        !delayed.status.success(),
        "a listener that never becomes ready must fail startup"
    );
    // A slow activation publication is supervision admission, not readiness.
    // The partial-exposure failure must carry the supervisor's observed HTTP
    // refusal, rather than substituting the caller's publication deadline.
    let delayed_stdout = String::from_utf8_lossy(&delayed.stdout);
    let delayed_stderr = String::from_utf8_lossy(&delayed.stderr);
    let delayed_report = format!("{delayed_stdout}{delayed_stderr}");
    assert!(
        delayed_report.contains("partial") && delayed_report.contains("status_mismatch"),
        "the caller must report the supervisor's own terminal readiness failure: {delayed_report}"
    );
    assert!(
        !delayed_report.contains("waiting for managed host listener"),
        "the caller substituted its own readiness deadline for the supervisor's terminal record: {delayed_report}"
    );
    assert!(
        delayed_report.contains("503") && delayed_report.contains("/health"),
        "the failure names the observed status and readiness path: {delayed_report}"
    );
    let delayed_state_path = listener_state_path(primary_checkout, primary_profile, "app");
    // The detached `up` returns only after the losing scope is settled, so the
    // terminal publication is read as a settled record, not polled against a
    // fixture clock.
    let delayed_state = read_json_file(&delayed_state_path);
    assert_eq!(
        delayed_state["status"], "failed",
        "the failing startup must settle as a published failure: {delayed_state}; output={delayed_report}"
    );
    assert_ne!(delayed_state["generation"], collision_generation);
    assert!(
        delayed_state["generation"]
            .as_str()
            .is_some_and(|generation| !generation.is_empty()),
        "failed startup dropped its generation provenance: {delayed_state}"
    );
    assert_eq!(delayed_state["route_domain"], "delayed.host.test");
    assert_eq!(
        delayed_state["observed_status"], 503,
        "failed startup dropped the observed refusal status: {delayed_state}"
    );
    assert!(
        delayed_state["diagnostic"]
            .as_str()
            .is_some_and(|diagnostic| diagnostic.contains("status_mismatch")),
        "failed startup dropped its refusal diagnostic: {delayed_state}"
    );
    assert!(
        delayed_state["route_owner"].is_null(),
        "failed startup retained an endpoint owner: {delayed_state}; stderr={}",
        String::from_utf8_lossy(&delayed.stderr)
    );
    assert!(delayed_state["process"]["identity"]["pid"].is_null());
    println!("managed host startup failure: delayed publication settled");
    println!(
        "managed host startup failure phase: collision and delayed publication {:?}",
        phase_started.elapsed()
    );
    phase_started = Instant::now();

    // Another checkout that is still there and still answers owns the domain:
    // its checkout path exists and its target accepts connections, so it is not
    // a dead claim this checkout may reclaim.
    let foreign_checkout = fixture_path.join("foreign-route-owner");
    fs::create_dir_all(&foreign_checkout).expect("foreign checkout fixture");
    let foreign_listener = TcpListener::bind("127.0.0.1:0").expect("foreign live listener");
    let foreign_address = foreign_listener
        .local_addr()
        .expect("foreign live listener address");
    let foreign_claim = effigy_gateway::routes::Route {
        domain: "claimed.host.test".to_owned(),
        target: Some(foreign_address.to_string()),
        dns_ip: None,
        tcp_port: None,
        tcp_target: None,
        source: RouteSource::Manual,
        project: foreign_checkout.display().to_string(),
        managed_listener: None,
        tls: true,
        registered: OffsetDateTime::now_utc(),
    };
    edit_live_fixture_routes(&route_path, |routes| routes.upsert(foreign_claim.clone()));
    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: primary_checkout,
        profile: primary_profile,
        domain: "claimed.host.test",
        body: primary_body,
        child_binary,
        control_dir: &control_dir,
        bind: "127.0.0.1:0",
        readiness_timeout_secs: 10,
        never_ready: false,
    });
    let claimed = run_container_cli(
        primary_checkout,
        container_cleanup,
        &["up", "--detach", "--json"],
    );
    assert!(
        !claimed.status.success(),
        "a foreign hostname claim must refuse startup: stdout={} stderr={}",
        String::from_utf8_lossy(&claimed.stdout),
        String::from_utf8_lossy(&claimed.stderr)
    );
    let routes = effigy_gateway::routes::RouteTable::load(&route_path).unwrap();
    assert_eq!(routes.lookup("claimed.host.test"), Some(&foreign_claim));
    println!("managed host startup failure: foreign route owner kept");
    edit_live_fixture_routes(&route_path, |routes| {
        routes.deregister("claimed.host.test").unwrap();
    });
    drop(foreign_listener);

    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: primary_checkout,
        profile: primary_profile,
        domain: "unknown.host.test",
        body: primary_body,
        child_binary,
        control_dir: &control_dir,
        bind: "127.0.0.1:0",
        readiness_timeout_secs: 10,
        never_ready: false,
    });
    let unknown_record = primary_checkout
        .join(".effigy/runtime/host-processes/web")
        .join(primary_profile)
        .join("app.pid");
    fs::create_dir_all(unknown_record.parent().unwrap()).unwrap();
    fs::write(&unknown_record, b"leftover v0.14.1 supervisor record\n").unwrap();
    // E1 (#341): the v0.14.1 PID-file supervisors are gone, so a leftover
    // record is not an owner. Nothing reads, deletes or signals it (Q-011), and
    // `up` starts the listener instead of refusing the environment.
    let recovered = run_container_cli(
        primary_checkout,
        container_cleanup,
        &["up", "--detach", "--json"],
    );
    let recovered_report = format!(
        "{}{}",
        String::from_utf8_lossy(&recovered.stdout),
        String::from_utf8_lossy(&recovered.stderr)
    );
    assert_success(recovered);
    assert!(
        unknown_record.exists(),
        "a leftover v0.14.1 host-process record is never read or changed: {recovered_report}"
    );
    let recovered_state = read_json_file(&listener_state_path(
        primary_checkout,
        primary_profile,
        "app",
    ));
    assert_eq!(recovered_state["route_domain"], "unknown.host.test");
    assert_eq!(
        curl_https(https_address, ca_path, "unknown.host.test", "/"),
        format!(
            "{primary_body}@{}",
            recovered_state["process"]["identity"]["pid"]
        ),
        "the checkout that replaced its leftover record serves its listener"
    );
    // Leave this checkout as the rest of the proof expects it: stopped, with
    // no published route of its own.
    let recovered_down =
        run_container_cli(primary_checkout, container_cleanup, &["down", "--json"]);
    assert_success(recovered_down);
    assert!(
        effigy_gateway::routes::RouteTable::load(&route_path)
            .unwrap()
            .lookup("unknown.host.test")
            .is_none(),
        "down withdraws the recovered listener route"
    );

    println!("managed host startup failure and stale-record recovery settled");
    println!(
        "managed host startup failure phase: recovery and route teardown {:?}",
        phase_started.elapsed()
    );
}

// Fixture mutations use the same fenced Store transaction as lifecycle writers.
fn edit_live_fixture_routes(path: &Path, edit: impl FnOnce(&mut RouteTable)) {
    effigy_gateway::endpoint_store::EndpointStore::for_routes(path)
        .routes::<_, effigy_gateway::GatewayError>(|routes| {
            edit(routes);
            Ok(())
        })
        .expect("private fixture endpoint transaction");
}

/// A checkout can switch container -> hybrid -> container in either direction
/// without refusal: the checkout path is the whole route owner, so its own
/// route is always replaced. Another checkout that still serves the domain is
/// refused by name. Every mutation goes through the production route-table
/// transaction, which takes the route-table lock.
#[test]
fn container_hybrid_container_switch_hands_over_routes_and_refuses_a_live_foreign_owner() {
    use effigy_gateway::registration::{
        deregister_managed_listener_route, register_managed_listener_route, register_route,
        RouteRegistration,
    };
    use effigy_gateway::routes::ManagedListenerRouteOwner;

    let fixture =
        effigy_test_support::Fixture::new("effigy-private-").expect("private route switch fixture");
    let route_path = fixture.path().join("routes.json");
    let project = fixture.path().display().to_string();
    let listener_owner = |owner: &str, generation: &str, address: &str| ManagedListenerRouteOwner {
        owner: owner.to_owned(),
        runtime_generation: "runtime-1".to_owned(),
        generation: generation.to_owned(),
        address: address.to_owned(),
        route_tls: false,
    };
    let container_registration = |target: &str| RouteRegistration {
        domain: "switch.example.test".to_owned(),
        target: Some(target.to_owned()),
        dns_ip: None,
        tcp_port: None,
        tcp_target: None,
        tls: false,
        project_path: project.clone(),
        source: RouteSource::Container,
    };

    // Container -> hybrid: the same checkout's container route is replaced by
    // the listener publication, with no process proof beyond the address.
    register_route(&route_path, &container_registration("127.0.0.1:48081")).unwrap();
    register_managed_listener_route(
        &route_path,
        &project,
        "switch.example.test",
        "127.0.0.1:48082",
        false,
        listener_owner(&format!("{project}|web|app"), "child-1", "127.0.0.1:48082"),
    )
    .expect("the same checkout's container route is replaced by its listener route");
    assert_eq!(
        RouteTable::load(&route_path)
            .unwrap()
            .lookup("switch.example.test")
            .and_then(|route| route.managed_listener.clone()),
        Some(listener_owner(
            &format!("{project}|web|app"),
            "child-1",
            "127.0.0.1:48082"
        ))
    );

    // Hybrid -> container: the same checkout always replaces its own route,
    // whether the recorded listener generation is alive or dead.
    register_route(&route_path, &container_registration("127.0.0.1:48083"))
        .expect("the same checkout replaces its own listener route");
    let reclaimed = RouteTable::load(&route_path)
        .unwrap()
        .lookup("switch.example.test")
        .cloned()
        .expect("reclaimed container route");
    assert_eq!(reclaimed.source, RouteSource::Container);
    assert!(reclaimed.managed_listener.is_none());
    assert_eq!(reclaimed.target.as_deref(), Some("127.0.0.1:48083"));
    assert!(!deregister_managed_listener_route(
        &route_path,
        &project,
        "switch.example.test",
        &format!("{project}|web|app"),
        "child-1",
    )
    .unwrap());

    // Another checkout that still serves the domain is a live owner: the
    // refusal names it and the command that stops it.
    let foreign = fixture.path().join("foreign");
    fs::create_dir_all(&foreign).expect("foreign checkout fixture");
    let listener = TcpListener::bind("127.0.0.1:0").expect("live listener fixture");
    let live_address = listener.local_addr().expect("live listener address");
    let live_owner = listener_owner(
        &format!("{}|web|app", foreign.display()),
        "child-live",
        &live_address.to_string(),
    );
    register_managed_listener_route(
        &route_path,
        &foreign.display().to_string(),
        "switch.example.test",
        &live_address.to_string(),
        false,
        live_owner,
    )
    .unwrap();
    let conflict = register_route(&route_path, &container_registration("127.0.0.1:48084"))
        .expect_err("a live foreign checkout keeps the domain");
    let rendered = conflict.to_string();
    assert!(
        rendered.contains(&foreign.display().to_string()),
        "{rendered}"
    );
    assert!(rendered.contains("effigy container down"), "{rendered}");
    assert!(
        !rendered.contains(&format!("checkout `{project}`")),
        "{rendered}"
    );
    drop(listener);
}

/// One primary checkout and linked worktrees, all committed from one base.
/// Each caller writes its own uncommitted listener manifest.
fn create_listener_worktree_fixture(
    root: &Path,
    worktree_names: &[&str],
) -> (PathBuf, Vec<PathBuf>) {
    let primary = root.join("primary");
    fs::create_dir(&primary).expect("scoped primary fixture checkout");
    fs::write(
        primary.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n",
    )
    .expect("write scoped fixture compose file");
    fs::write(
        primary.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed scoped manifest before git commit");
    git(&primary, &["init", "--initial-branch=main"]);
    git(&primary, &["config", "user.name", "Listener Fixture"]);
    git(
        &primary,
        &["config", "user.email", "listener-fixture@example.invalid"],
    );
    git(&primary, &["add", "compose.yml", "effigy.toml"]);
    git(&primary, &["commit", "-m", "fixture base"]);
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
    let mut cleanup = ManagedContainerCleanup {
        checkouts: vec![primary.clone(), linked.clone()],
        home,
        private_gateway: gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log,
    };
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
            read_json_file(&checkout.join(
                ".effigy/runtime/host-processes/z374proof/scope-fixture/listener.listener.json",
            ))["process"]["identity"]["pid"]
                .as_u64()
                .unwrap() as u32
        })
        .collect::<Vec<_>>();
    let gateway_pid: u32 = fs::read_to_string(gateway.join("gateway.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let token = effigy_core::worktree_scope::load_scoped(linked)
        .unwrap()
        .unwrap()
        .1;
    let apex = format!("z374-consumer-shapes-w{}.test", &token[..8]);
    let alias = format!("mysql.{apex}");
    let routes_path = gateway.join("routes.json");
    let routes = RouteTable::load(&routes_path).unwrap();
    let primary_alias = routes.lookup("mysql.z374-consumer-shapes.test").unwrap();
    assert_eq!(primary_alias.project, primary.display().to_string());
    assert_eq!(
        primary_alias.tcp_target.as_deref(),
        Some(target.local_addr().unwrap().to_string().as_str())
    );
    let linked_alias = routes.lookup(&alias).unwrap();
    assert_eq!(linked_alias.project, linked.display().to_string());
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
    assert!(RouteTable::load(&routes_path)
        .unwrap()
        .all_routes()
        .is_empty());
    for pid in &listener_pids {
        let deadline = Instant::now() + Duration::from_secs(20);
        while effigy_process::process_is_running(*pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !effigy_process::process_is_running(*pid),
            "listener {pid} survived down"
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
        !gateway.join("gateway.pid").exists(),
        "gateway {gateway_pid} survived down"
    );
    assert!(!effects.log.exists() || fs::read(&effects.log).unwrap_or_default().is_empty());
    println!("fixture cleanup: listener pids={listener_pids:?}; gateway pid={gateway_pid}");
}

/// Starts the disposable private HTTPS gateway shared by managed listener
/// proofs and returns its state root and OS-assigned HTTPS address.
fn start_managed_listener_gateway(
    fixture: &Path,
    effects: &HostEffectSentinels,
    foreign_ca: &Path,
    gateway_cleanup: &mut GatewayCleanup<'_>,
) -> (PathBuf, SocketAddr) {
    let (private_gateway, https_address, _) =
        start_managed_listener_gateway_addresses(fixture, effects, foreign_ca, gateway_cleanup);
    (private_gateway, https_address)
}

/// The same private gateway including the plain-HTTP proxy address. That
/// listener serves the daemon's own `/_effigy/routes` view, which is the
/// publication the daemon has actually consumed - the fact a proof needs when
/// the store (written first) is not enough evidence that the proxy serves it.
fn start_managed_listener_gateway_addresses(
    fixture: &Path,
    effects: &HostEffectSentinels,
    foreign_ca: &Path,
    gateway_cleanup: &mut GatewayCleanup<'_>,
) -> (PathBuf, SocketAddr, SocketAddr) {
    let private_gateway = private_root(fixture, "managed-listener-gateway");
    let tls = run_gateway(
        &private_gateway,
        "setup-tls",
        effects,
        Some(foreign_ca),
        &[],
    );
    let tls_json = parse_json_success(tls);
    assert_eq!(tls_json["private"], true);
    gateway_cleanup.track(&private_gateway);
    let gateway = run_gateway(
        &private_gateway,
        "up",
        effects,
        Some(foreign_ca),
        &[
            "--dns-addr",
            "127.0.0.1:0",
            "--proxy-addr",
            "127.0.0.1:0",
            "--https-addr",
            "127.0.0.1:0",
        ],
    );
    let gateway_json = parse_json_success(gateway);
    let https_address = socket_field(&gateway_json, "https_addr");
    let proxy_address = socket_field(&gateway_json, "proxy_addr");
    (private_gateway, https_address, proxy_address)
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
    let gateway_pid: u32 = fs::read_to_string(private_gateway.join("gateway.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let ca_path = private_gateway.join("ca/rootCA.pem");
    let routes_path = private_gateway.join("routes.json");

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
        });
        if name == "stack" {
            let path = worktrees[index].join("effigy.toml");
            let source = fs::read_to_string(&path).unwrap();
            // The migrated manifest names its service fragments `web-app`;
            // rename only the environment's own tables.
            fs::write(path, source.replace("containers.web", "containers.stack")).unwrap();
        }
    }

    let mut container_cleanup = ManagedContainerCleanup {
        checkouts: checkouts
            .iter()
            .map(|(checkout, ..)| checkout.clone())
            .chain(worktrees[2..].iter().cloned())
            .collect(),
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };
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
    let stack_pid =
        read_json_file(&stack.join(".effigy/runtime/host-processes/stack/stack/app.listener.json"))
            ["process"]["identity"]["pid"]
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
        let deadline = Instant::now() + Duration::from_secs(20);
        while effigy_process::process_is_running(*pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !effigy_process::process_is_running(*pid),
            "fixture listener {pid} survived down"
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
    assert!(!private_gateway.join("gateway.pid").exists());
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
    let gateway_pid: u32 = fs::read_to_string(private_gateway.join("gateway.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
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
        });
    }
    let manifest = linked.join("effigy.toml");
    let mut source = fs::read_to_string(&manifest).unwrap();
    source.push_str(
        "\n[tasks.dev]\nmode = \"tui\"\nworkspace = \"app\"\nrun = \"sleep 60\"\n\n[systems]\ndefault = \"dev\"\n\n[systems.dev]\ndefault_workspace = \"app\"\n\n[systems.dev.workspaces.app]\ncontainer = \"web\"\nworking_dir = \"/workspace\"\nuser = \"dev\"\nhome = \"/home/dev\"\n",
    );
    fs::write(&manifest, source).unwrap();
    let mut cleanup = ManagedContainerCleanup {
        checkouts: vec![primary.clone(), linked.clone()],
        home,
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log,
    };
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
    let state = read_json_file(
        &linked.join(".effigy/runtime/host-processes/web/dev-linked/app.listener.json"),
    );
    let listener_pid = state["process"]["identity"]["pid"].as_u64().unwrap() as u32;
    assert!(RouteTable::load(&private_gateway.join("routes.json"))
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
    let deadline = Instant::now() + Duration::from_secs(20);
    while effigy_process::process_is_running(listener_pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(!effigy_process::process_is_running(listener_pid));
    assert!(RouteTable::load(&private_gateway.join("routes.json"))
        .unwrap()
        .lookup(effective)
        .is_none());
    assert!(RouteTable::load(&private_gateway.join("routes.json"))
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
    assert!(!private_gateway.join("gateway.pid").exists());
    println!("hybrid fixture cleanup: dev pid={dev_pid}, listener pid={listener_pid}, gateway pid={gateway_pid}; session and listener stopped, gateway down, primary and linked routes removed");
}

#[test]
#[ignore = "launched only by the managed host listener public CLI proof"]
fn managed_listener_fixture_child() {
    let bind_preference = std::env::var("EFFIGY_MANAGED_HOST_LISTENER_BIND")
        .expect("Effigy supplies the listener bind preference")
        .parse::<SocketAddr>()
        .expect("valid listener bind preference");
    // A never-ready listener answers a definite wrong status, which the
    // listener contract now refuses at once. A merely slow listener has not
    // opened its readiness answer yet, so it answers nothing and the declared
    // readiness budget continues.
    let never_ready = std::env::var("FIXTURE_NEVER_READY").is_ok();
    // The delay is what makes the first readiness probe *refused*, not an
    // assertion about promptness: it must outlast the product's own path to
    // its first probe, which a loaded host stretches. It keeps its 1500ms floor
    // on a quiet host and scales with measured load, capped well inside the
    // declared 20s readiness budget so the window itself never spends that
    // budget (effigy#998).
    let readiness_delay = if never_ready {
        Duration::from_secs(60 * 60)
    } else {
        effigy_test_support::load_scaled_guard(Duration::from_millis(1500))
            .min(Duration::from_secs(5))
    };
    let ready_at = Instant::now() + readiness_delay;
    let previous_port_file = std::env::var("FIXTURE_PREVIOUS_PORT_FILE").unwrap();
    let previous_port = fs::read_to_string(previous_port_file)
        .ok()
        .and_then(|value| value.trim().parse::<u16>().ok());
    let served = bind_managed_listener_fixture(bind_preference, previous_port);
    let body = std::env::var("FIXTURE_BODY").expect("fixture body");
    let restart_file = PathBuf::from(std::env::var("FIXTURE_RESTART_FILE").unwrap());
    let paused_file = PathBuf::from(std::env::var("FIXTURE_PAUSED_FILE").unwrap());
    let continue_file = PathBuf::from(std::env::var("FIXTURE_CONTINUE_FILE").unwrap());
    let readiness_refused_file =
        PathBuf::from(std::env::var("FIXTURE_READINESS_REFUSED_FILE").unwrap());
    let requests_log_file = readiness_refused_file.with_extension("requests.log");
    let (listener, _) = served;
    loop {
        if restart_file.exists() {
            let _ = fs::remove_file(&restart_file);
            drop(listener);
            fs::write(paused_file, "listener released\n").expect("write paused marker");
            while !continue_file.exists() {
                thread::sleep(Duration::from_millis(10));
            }
            std::process::exit(17);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let body = format!("{body}@{}", std::process::id());
                let readiness_refused_file = readiness_refused_file.clone();
                let requests_log_file = requests_log_file.clone();
                if let Ok(mut log) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&requests_log_file)
                {
                    let _ = writeln!(log, "accepted");
                }
                thread::spawn(move || {
                    respond_managed_listener_fixture(
                        stream,
                        &body,
                        ready_at,
                        never_ready,
                        &readiness_refused_file,
                        &requests_log_file,
                    )
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("managed fixture listener failed: {error}"),
        }
    }
}

/// A loopback address for a fixture listener, outside the OS ephemeral range
/// (49152 and above on macOS) and below Effigy's generated ranges' upper
/// reaches, so only another explicit listener can hold it. The seed carries
/// the fixture's own unique directory and the case name, so two fixtures
/// running in parallel probe different ports, and a port a live process
/// already holds is skipped rather than handed to an adapter that must bind
/// it strictly.
fn fixture_listener_address(seed: &str) -> String {
    let start = seed.bytes().fold(0u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    for offset in 0..1024 {
        let port = 20_000 + (start.wrapping_add(offset) % 4_000);
        let port = u16::try_from(port).expect("fixture listener port");
        if TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok() {
            return format!("127.0.0.1:{port}");
        }
    }
    panic!("no free fixture listener port outside the ephemeral range");
}

/// Bind the declared loopback preference exactly. A `:0` preference asks the
/// OS for a fresh port, and a restart avoids the port it has just released.
fn bind_managed_listener_fixture(
    bind_preference: SocketAddr,
    previous_port: Option<u16>,
) -> (TcpListener, SocketAddr) {
    for _ in 0..32 {
        let candidate = TcpListener::bind(bind_preference)
            .expect("strictly bind the declared loopback preference");
        let address = candidate
            .local_addr()
            .expect("read assigned socket address");
        // Effigy reserves a concrete port from the endpoint store, so a
        // restart deliberately reuses it. Only an unstipulated `:0`
        // preference still asks the OS for a fresh port.
        if bind_preference.port() == 0 && previous_port == Some(address.port()) {
            drop(candidate);
            continue;
        }
        candidate
            .set_nonblocking(true)
            .expect("nonblocking listener");
        return (candidate, address);
    }
    panic!("OS assigned a fresh dynamic port");
}

/// Terminal readiness failures through the public container CLI. A listener
/// that never answers its readiness request fails startup, and the failure
/// names the reserved address, the path and the status it was asked for.
#[test]
fn managed_host_readiness_terminal_failure_names_the_reserved_port() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let private_gateway = private_root(fixture.path(), "readiness-failure-gateway");
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let tls = run_gateway(
        &private_gateway,
        "setup-tls",
        &effects,
        Some(&foreign_ca),
        &[],
    );
    assert_eq!(parse_json_success(tls)["private"], true);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let gateway = run_gateway(
        &private_gateway,
        "up",
        &effects,
        Some(&foreign_ca),
        &[
            "--dns-addr",
            "127.0.0.1:0",
            "--proxy-addr",
            "127.0.0.1:0",
            "--https-addr",
            "127.0.0.1:0",
        ],
    );
    parse_json_success(gateway);
    gateway_cleanup.track(&private_gateway);
    let child_binary = std::env::current_exe().expect("integration test binary");
    let checkout = fixture.path().join("never-ready");
    fs::create_dir(&checkout).expect("readiness case checkout");
    fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n",
    )
    .expect("write fixture compose file");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Listener Fixture"]);
    git(
        &checkout,
        &["config", "user.email", "listener-fixture@example.invalid"],
    );
    git(&checkout, &["add", "compose.yml", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);

    let control_dir = fixture.path().join("never-ready-control");
    fs::create_dir(&control_dir).expect("listener control directory");
    let profile = "host-listener-failure";
    let domain = "never-ready.readiness.host.test";
    let bind = fixture_listener_address(&format!("never-ready:{}", fixture.path().display()));
    write_listener_fixture_manifest(ListenerFixtureManifest {
        checkout: &checkout,
        profile,
        domain,
        body: "failure-body",
        child_binary: &child_binary,
        control_dir: &control_dir,
        bind: &bind,
        readiness_timeout_secs: 1,
        never_ready: true,
    });
    // This proof observes one terminal generation, without a restart racing teardown.
    let manifest = checkout.join("effigy.toml");
    let body = fs::read_to_string(&manifest).expect("listener manifest");
    fs::write(
        &manifest,
        body.replace("restart = \"on-failure\"", "restart = \"never\""),
    )
    .expect("terminal listener policy");
    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };

    let failed = run_container_cli(&checkout, &cleanup, &["up", "--detach", "--json"]);
    let message = format!(
        "{}{}",
        String::from_utf8_lossy(&failed.stdout),
        String::from_utf8_lossy(&failed.stderr)
    );
    assert!(
        !failed.status.success(),
        "a listener that never answers must fail startup: {message}"
    );
    assert!(
        message.contains(&bind),
        "the failure names the reserved address: {message}"
    );
    assert!(
        message.contains("/health") && message.contains("status_mismatch"),
        "the failure names the readiness request and what it answered: {message}"
    );
    let state_path = host_lifecycle::path(&checkout, "web", profile, "app");
    let state = read_json_file(&state_path);
    assert_eq!(state["status"], "failed", "{state}");
    assert!(
        state["custody_nonce"].is_string(),
        "a spawned generation retains its custody reference after failure: {state}"
    );
    assert!(
        state["address"].is_null()
            && state["route_owner"].is_null()
            && state["process"]["identity"]["pid"].is_null(),
        "a terminal failure retains no endpoint or child claim: {state}"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert!(down.status.success(), "explicit teardown failed");
    let after_down = read_json_file(&state_path);
    assert_eq!(after_down["status"], "failed", "{after_down}");
    assert_eq!(after_down["custody_nonce"], state["custody_nonce"]);
    assert_eq!(
        after_down["diagnostic"], state["diagnostic"],
        "teardown preserves the failure that explains the generation"
    );
    assert!(
        after_down["diagnostic"]
            .as_str()
            .is_some_and(|diagnostic| diagnostic.contains(&bind)),
        "the retained failure names the reserved address: {after_down}"
    );
}

/// A leader that exits is replaced per its declared policy: an `on-failure`
/// listener comes back on its reserved port with its route republished, while a
/// `never` listener settles closed and withdraws its route. The exited leader is
/// never counted as a surviving member of its own group (effigy#336).
#[test]
fn managed_host_listener_leader_exit_restarts_by_policy() {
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
    let ca_path = private_gateway.join("ca/rootCA.pem");
    let route_table = private_gateway.join("routes.json");

    // Hold the consumer at an empty snapshot while the actual supervisor
    // publishes. This controls consumption, not the producer or its replies.
    let held_routes = effigy_gateway::routes::LiveRouteTable::new(route_table.clone())
        .expect("initial empty consumer snapshot");
    assert!(held_routes.read().is_empty());

    let checkout = fixture.path().join("leader-exit");
    fs::create_dir(&checkout).expect("leader exit checkout");
    fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n",
    )
    .expect("write fixture compose file");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Listener Fixture"]);
    git(
        &checkout,
        &["config", "user.email", "listener-fixture@example.invalid"],
    );
    git(&checkout, &["add", "compose.yml", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);

    let profile = "host-listener-leader-exit";
    let child_binary = std::env::current_exe().expect("integration test binary");
    let replaced_control = fixture.path().join("replaced-control");
    let settled_control = fixture.path().join("settled-control");
    for control in [&replaced_control, &settled_control] {
        fs::create_dir(control).expect("listener control directory");
    }
    let replaced_bind = fixture_listener_address(&format!(
        "leader-exit-replaced:{}",
        fixture.path().display()
    ));
    let settled_bind =
        fixture_listener_address(&format!("leader-exit-settled:{}", fixture.path().display()));
    let replaced_domain = "restart.leader-exit.host.test";
    let settled_domain = "settled.leader-exit.host.test";
    write_leader_exit_manifest(
        &checkout,
        profile,
        &child_binary,
        &[
            LeaderExitListener {
                name: "replaced",
                restart: "on-failure",
                bind: &replaced_bind,
                domain: replaced_domain,
                body: "restart-body",
                control_dir: &replaced_control,
            },
            LeaderExitListener {
                name: "settled",
                restart: "never",
                bind: &settled_bind,
                domain: settled_domain,
                body: "settled-body",
                control_dir: &settled_control,
            },
        ],
    );

    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };

    let started = run_container_cli(&checkout, &cleanup, &["up", "--detach", "--json"]);
    if !started.status.success() {
        print_listener_owners();
        for name in ["replaced", "settled"] {
            for suffix in ["listener.json", "log"] {
                let path = checkout
                    .join(".effigy/runtime/host-processes/web")
                    .join(profile)
                    .join(format!("{name}.{suffix}"));
                println!(
                    "leader-exit startup diagnostic for {name}.{suffix}: {:?}",
                    fs::read_to_string(path)
                );
            }
        }
    }
    assert!(
        started.status.success(),
        "leader-exit startup failed: stdout={} stderr={}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );

    let state_path = |name: &str| {
        checkout
            .join(".effigy/runtime/host-processes/web")
            .join(profile)
            .join(format!("{name}.listener.json"))
    };
    let replaced = wait_for_listener_generation(
        &state_path("replaced"),
        &route_table,
        replaced_domain,
        "",
        Duration::from_secs(30),
    );
    let settled = wait_for_listener_generation(
        &state_path("settled"),
        &route_table,
        settled_domain,
        "",
        Duration::from_secs(30),
    );
    let replaced_pid = u32::try_from(
        replaced["process"]["identity"]["pid"]
            .as_u64()
            .expect("recorded leader pid"),
    )
    .expect("leader pid fits a process id");
    let settled_pid = u32::try_from(
        settled["process"]["identity"]["pid"]
            .as_u64()
            .expect("recorded leader pid"),
    )
    .expect("leader pid fits a process id");

    // The lifecycle snapshot and route are published before the initial
    // readiness observation can be consumed by the HTTPS proxy. Confirm both
    // listeners actually serve before the test starts terminating leaders.
    let initial_deadline = Instant::now() + Duration::from_secs(30);
    wait_for_listener_https(
        https_address,
        &ca_path,
        replaced_domain,
        &replaced,
        "restart-body",
        initial_deadline,
    );
    wait_for_listener_https(
        https_address,
        &ca_path,
        settled_domain,
        &settled,
        "settled-body",
        initial_deadline,
    );

    let controlled = HeldListenerProxy::start(&private_gateway, held_routes.shared_table());

    // The operator's own signal ends the child leader: its group is that leader,
    // so the supervisor must apply the policy instead of reporting a group that
    // still contains the exited leader.
    // SAFETY: this test signals only the exact child leader Effigy recorded.
    let sent = unsafe { nix::libc::kill(replaced_pid as i32, nix::libc::SIGTERM) };
    assert_eq!(sent, 0, "terminate the owned listener leader");
    let deadline = Instant::now() + Duration::from_secs(30);
    let successor = wait_for_listener_generation(
        &state_path("replaced"),
        &route_table,
        replaced_domain,
        replaced["generation"]
            .as_str()
            .expect("recorded generation"),
        deadline.saturating_duration_since(Instant::now()),
    );
    assert_eq!(
        successor["address"], replaced["address"],
        "an `on-failure` restart keeps the port the endpoint store reserved"
    );
    assert_ne!(
        successor["process"]["identity"]["pid"], replaced["process"]["identity"]["pid"],
        "the successor generation is a new child generation"
    );
    assert_generation_withdrawn(
        &route_table,
        replaced_domain,
        &replaced,
        &successor,
        "leader exit restart",
    );
    // The old witness has passed against the real publication, but the real
    // TLS proxy still serves its withheld snapshot: publication is not serving.
    let stale = curl_https_response_with_timeout(
        controlled.address,
        &ca_path,
        replaced_domain,
        "/",
        deadline.saturating_duration_since(Instant::now()),
    );
    assert!(
        stale.contains("503 Service Unavailable") && stale.contains("No Route"),
        "{stale}"
    );
    // Use the production live-view snapshot loader/installer, then exercise
    // the same proxy and upstream. No fabricated status or body is involved.
    held_routes
        .reload()
        .expect("install committed successor snapshot");
    wait_for_listener_https(
        controlled.address,
        &ca_path,
        replaced_domain,
        &successor,
        "restart-body",
        deadline,
    );
    let response = wait_for_listener_https(
        https_address,
        &ca_path,
        replaced_domain,
        &successor,
        "restart-body",
        deadline,
    );
    assert!(
        response.contains("200 OK")
            && response.contains(&format!(
                "restart-body@{}",
                successor["process"]["identity"]["pid"]
            )),
        "the republished route must reach the restarted listener: {response}"
    );

    // SAFETY: this test signals only the exact child leader Effigy recorded.
    let sent = unsafe { nix::libc::kill(settled_pid as i32, nix::libc::SIGTERM) };
    assert_eq!(sent, 0, "terminate the never-policy listener leader");
    let deadline = Instant::now() + Duration::from_secs(20);
    let settled_state = loop {
        let state = read_json_file(&state_path("settled"));
        if state["status"] == "stopped" {
            break state;
        }
        assert!(
            Instant::now() < deadline,
            "a `never` listener settles closed after its leader exits: {state}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    assert!(
        settled_state["address"].is_null() && settled_state["route_owner"].is_null(),
        "a settled generation retains no endpoint or route claim: {settled_state}"
    );
    let table = RouteTable::load(&route_table).expect("load published route table");
    assert!(
        table.lookup(settled_domain).is_none(),
        "a `never` generation withdraws its route instead of restarting"
    );
    assert!(
        !effigy_process::process_is_running(settled_pid),
        "`never` starts no successor generation: {settled_state}"
    );
    assert_eq!(
        read_json_file(&state_path("replaced"))["status"],
        "ready",
        "the restarted listener keeps serving while the other settles"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert!(
        down.status.success(),
        "explicit teardown failed: stdout={} stderr={}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    let successor_pid = u32::try_from(
        successor["process"]["identity"]["pid"]
            .as_u64()
            .expect("successor pid"),
    )
    .expect("successor pid fits a process id");
    for pid in [successor_pid, settled_pid] {
        let deadline = Instant::now() + Duration::from_secs(20);
        while effigy_process::process_is_running(pid) {
            assert!(
                Instant::now() < deadline,
                "teardown must stop the recorded child generation {pid}"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
}

// A real TLS proxy whose snapshot advances only when this fixture installs it.
// The production daemon's notify watcher remains unmodified and is checked too.
struct HeldListenerProxy {
    address: SocketAddr,
    stop: tokio::sync::watch::Sender<bool>,
    thread: Option<JoinHandle<()>>,
}

impl HeldListenerProxy {
    fn start(root: &Path, routes: Arc<std::sync::RwLock<RouteTable>>) -> Self {
        let resolver = effigy_gateway::tls::build_sni_resolver_from_dir(&root.join("certs"))
            .expect("fixture certificates");
        let tls = Arc::new(resolver.into_server_config());
        let reservation = TcpListener::bind("127.0.0.1:0").expect("reserve control proxy address");
        let address = reservation.local_addr().expect("control proxy address");
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        drop(reservation);
        let thread = thread::spawn(move || {
            tokio::runtime::Runtime::new()
                .expect("control proxy runtime")
                .block_on(effigy_gateway::proxy::run_tls_proxy_server(
                    address,
                    tls,
                    routes,
                    Arc::new(effigy_gateway::stats::GatewayStats::new()),
                    effigy_gateway::proxy::ProxyConfig::default(),
                    shutdown,
                ))
                .expect("control proxy exits cleanly");
        });
        let proxy = Self {
            address,
            stop,
            thread: Some(thread),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while TcpStream::connect(address).is_err() {
            assert!(Instant::now() < deadline, "control proxy did not bind");
            thread::sleep(Duration::from_millis(25));
        }
        proxy
    }
}

impl Drop for HeldListenerProxy {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            if !thread::panicking() {
                result.expect("control proxy thread");
            }
        }
    }
}

/// One fixed HTTP response from a real loopback upstream.
struct CannedUpstream {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CannedUpstream {
    fn start(body: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("canned upstream address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking canned upstream");
        let address = listener.local_addr().expect("canned upstream address");
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let mut request = [0u8; 4096];
                            let _ = stream.read(&mut request);
                            let response = format!(
                                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(response.as_bytes());
                            let _ = stream.shutdown(Shutdown::Both);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Self {
            address,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for CannedUpstream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A real TLS proxy - the production acceptor, proxy server and live route
/// snapshot loader - whose consumed route snapshot and SNI certificates this
/// fixture installs. That lets a proof hold exactly what the gateway daemon
/// consumes asynchronously: the route it has applied and the certificate its
/// resolver has loaded.
struct ControlledTlsProxy {
    address: SocketAddr,
    routes: Arc<effigy_gateway::routes::LiveRouteTable>,
    resolver: Arc<effigy_gateway::tls::SniCertResolver>,
    stop: tokio::sync::watch::Sender<bool>,
    thread: Option<JoinHandle<()>>,
}

impl ControlledTlsProxy {
    fn start(root: &Path) -> Self {
        let certs_dir = root.join("certs");
        let resolver = Arc::new(
            effigy_gateway::tls::build_sni_resolver_from_dir(&certs_dir)
                .expect("fixture certificate resolver"),
        );
        let server_config = Arc::new(effigy_gateway::tls::server_config_from_resolver(
            Arc::clone(&resolver),
        ));
        let routes = Arc::new(
            effigy_gateway::routes::LiveRouteTable::new(root.join("routes.json"))
                .expect("consumed route snapshot"),
        );
        let table = routes.shared_table();
        let reservation =
            TcpListener::bind("127.0.0.1:0").expect("reserve controlled proxy address");
        let address = reservation.local_addr().expect("controlled proxy address");
        drop(reservation);
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let thread = thread::spawn(move || {
            tokio::runtime::Runtime::new()
                .expect("controlled proxy runtime")
                .block_on(effigy_gateway::proxy::run_tls_proxy_server(
                    address,
                    server_config,
                    table,
                    Arc::new(effigy_gateway::stats::GatewayStats::new()),
                    effigy_gateway::proxy::ProxyConfig::default(),
                    shutdown,
                ))
                .expect("controlled proxy exits cleanly");
        });
        let proxy = Self {
            address,
            routes,
            resolver,
            stop,
            thread: Some(thread),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while TcpStream::connect(address).is_err() {
            assert!(Instant::now() < deadline, "controlled proxy did not bind");
            thread::sleep(Duration::from_millis(25));
        }
        proxy
    }

    /// Install the published store snapshot the way the daemon's watcher does.
    fn consume_published_route(&self) {
        self.routes
            .reload()
            .expect("install the published route snapshot");
    }
}

impl Drop for ControlledTlsProxy {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            if !thread::panicking() {
                result.expect("controlled proxy thread");
            }
        }
    }
}

/// QA 130acca8's probe failures, made deterministic: a route publication and a
/// certificate exist before the gateway daemon has consumed either, so a probe
/// can observe `503 No Route` or a TLS `access_denied` alert first. The waits
/// must follow that evidence - the production route snapshot loader, TLS
/// acceptor and certificate producer are the real ones - and only the wanted
/// verified response ends them.
#[test]
fn milestone_130acca8_https_waits_poll_through_a_missing_certificate_and_an_unconsumed_route() {
    let fixture = effigy_test_support::Fixture::new("milestone-130acca8-waits-").unwrap();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let root = private_root(fixture.path(), "gateway");
    parse_json_success(run_gateway(
        &root,
        "setup-tls",
        &effects,
        Some(&foreign_ca),
        &[],
    ));
    gateway_cleanup.track(&root);
    let ca_path = root.join("ca/rootCA.pem");
    let certs_dir = root.join("certs");

    let domain = "milestone-130acca8.host.test";
    let body = "controlled-body";
    let generation = serde_json::json!({ "process": { "identity": { "pid": 4242u32 } }, "generation": "milestone" });
    let upstream = CannedUpstream::start("controlled-body@4242");
    save_private_routes(&root, &[(domain, upstream.address, true)]);
    let proxy = ControlledTlsProxy::start(&root);

    // The fixture's private certificate producer is the real one; it runs in
    // this process, so its explicit override and effect files are inherited.
    let _env = env_test_support::EnvGuard::set_many(&[
        (
            "EFFIGY_GATEWAY_MKCERT_BIN",
            Some(effects.private_mkcert.as_os_str()),
        ),
        ("EFFECT_LOG", Some(effects.log.as_os_str())),
        ("MKCERT_CALLS", Some(effects.mkcert_calls.as_os_str())),
        ("FOREIGN_CAROOT", Some(foreign_ca.as_os_str())),
    ]);

    // Phase 1: the daemon consumed the route, but its SNI resolver has no
    // certificate for the domain yet. Every probe until the certificate loads
    // answers with a TLS `access_denied` alert - exactly what the milestone's
    // `wait_for_listener_https` aborted on instead of polling through.
    proxy.consume_published_route();
    assert!(!certs_dir.join(format!("{domain}.pem")).exists());
    let producer = {
        let certs_dir = certs_dir.clone();
        let private_root = root.clone();
        let domain = domain.to_owned();
        let resolver = Arc::clone(&proxy.resolver);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            effigy_gateway::tls::TlsConfig::new(certs_dir.clone())
                .with_ca_root(private_root.join("ca"))
                .generate_cert(&domain)
                .expect("private certificate producer");
            let loaded = effigy_gateway::tls::sync_sni_resolver_from_dir(&resolver, &certs_dir)
                .expect("load the produced certificate");
            assert!(
                loaded >= 1 && certs_dir.join(format!("{domain}.pem")).is_file(),
                "the produced certificate must load"
            );
        })
    };
    let response = wait_for_listener_https(
        proxy.address,
        &ca_path,
        domain,
        &generation,
        body,
        listener_readiness_deadline(),
    );
    producer.join().expect("certificate producer");
    assert!(
        response.contains(&format!("{body}@4242")),
        "the wait must return the verified generation body: {response}"
    );

    // Phase 2: the store publishes a route while the daemon's consumed snapshot
    // still has none. Consumption is held beyond the hidden five-second window
    // the fixtures used to assume and well inside the declared budget.
    let unconsumed = "milestone-130acca8-unconsumed.host.test";
    let unconsumed_body = "unconsumed-body";
    let second_upstream = CannedUpstream::start(unconsumed_body);
    effigy_gateway::tls::TlsConfig::new(certs_dir.clone())
        .with_ca_root(root.join("ca"))
        .generate_cert(unconsumed)
        .expect("private certificate producer");
    let loaded = effigy_gateway::tls::sync_sni_resolver_from_dir(&proxy.resolver, &certs_dir)
        .expect("load the produced certificate");
    assert!(
        loaded >= 2 && certs_dir.join(format!("{unconsumed}.pem")).is_file(),
        "both certificates load"
    );
    save_private_routes(
        &root,
        &[
            (domain, upstream.address, true),
            (unconsumed, second_upstream.address, true),
        ],
    );
    let published = RouteTable::load(&root.join("routes.json")).expect("published routes");
    assert!(
        published.lookup(unconsumed).is_some(),
        "the store publishes the route before the daemon consumes it"
    );
    assert!(
        proxy.routes.read().lookup(unconsumed).is_none(),
        "the daemon's consumed snapshot still has no such route"
    );
    let releaser = {
        let routes = Arc::clone(&proxy.routes);
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(6));
            routes.reload().expect("install the published snapshot");
        })
    };
    let started = Instant::now();
    let response = wait_for_verified_https(
        proxy.address,
        &ca_path,
        unconsumed,
        "/",
        listener_readiness_deadline(),
        false,
        |body| body == unconsumed_body,
    );
    releaser.join().expect("route consumer");
    assert_eq!(response, unconsumed_body);
    assert!(
        started.elapsed() >= Duration::from_secs(6),
        "the wait returned before the daemon consumed the route: {:?}",
        started.elapsed()
    );

    // Phase 3: against the real gateway daemon, the live view is the
    // consumption evidence the listener proofs wait for. An unpublished route is
    // absent; the same store publication appears once the daemon applies it.
    let (daemon_root, _https, proxy_address) = start_managed_listener_gateway_addresses(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
    );
    let live_domain = "milestone-130acca8-live.host.test";
    let early = gateway_live_routes(proxy_address).expect("daemon live route view");
    assert!(
        live_route_target(&early, live_domain).is_none(),
        "an unpublished route is never in the daemon's live view: {early}"
    );
    let target = upstream.address.to_string();
    save_private_routes(&daemon_root, &[(live_domain, upstream.address, false)]);
    let consumed = wait_for_gateway_route(
        proxy_address,
        live_domain,
        Some(&target),
        listener_readiness_deadline(),
    );
    assert_eq!(
        live_route_target(&consumed, live_domain),
        Some(Some(target)),
        "the daemon's live view names the consumed route: {consumed}"
    );
}

/// QA cbef4a23: a wildcard certificate produced in the private root is served
/// over verified HTTPS once the daemon applies the route, even when the
/// cert-directory watcher never delivers an event. The seven integrated-QA
/// failures had already consumed the route (`/_effigy/routes`) and then
/// spent the listener budget on `tlsv1 alert access denied`.
#[test]
fn milestone_cbef4a23_applied_route_serves_verified_https_from_a_late_certificate() {
    let fixture = effigy_test_support::Fixture::new("milestone-cbef4a23-https-").unwrap();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (root, https_address, proxy_address) = start_managed_listener_gateway_addresses(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
    );
    let ca_path = root.join("ca/rootCA.pem");
    let domain = "app.cbef4a23.host.test";
    let certificate = "*.cbef4a23.host.test";
    let body = "cbef4a23-body";
    let upstream = CannedUpstream::start(body);
    let _env = env_test_support::EnvGuard::set_many(&[
        (
            "EFFIGY_GATEWAY_MKCERT_BIN",
            Some(effects.private_mkcert.as_os_str()),
        ),
        ("EFFECT_LOG", Some(effects.log.as_os_str())),
        ("MKCERT_CALLS", Some(effects.mkcert_calls.as_os_str())),
        ("FOREIGN_CAROOT", Some(foreign_ca.as_os_str())),
    ]);
    effigy_gateway::tls::TlsConfig::new(root.join("certs"))
        .with_ca_root(root.join("ca"))
        .generate_cert(certificate)
        .expect("produce the private certificate before publication");
    assert!(
        root.join("certs")
            .join(format!("{certificate}.pem"))
            .is_file(),
        "the selected private root holds the produced certificate"
    );
    save_private_routes(&root, &[(domain, upstream.address, true)]);
    let target = upstream.address.to_string();
    let consumed = wait_for_gateway_route(
        proxy_address,
        domain,
        Some(&target),
        listener_readiness_deadline(),
    );
    assert_eq!(
        live_route_target(&consumed, domain),
        Some(Some(target)),
        "the daemon applied the route before the HTTPS probe: {consumed}"
    );
    let response = wait_for_verified_https(
        https_address,
        &ca_path,
        domain,
        "/",
        listener_readiness_deadline(),
        false,
        |response| response == body,
    );
    assert_eq!(response, body);
    assert_eq!(
        gateway_live_routes(proxy_address).unwrap()["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|route| route["domain"] == domain)
            .unwrap()["tls_available"],
        true
    );

    let unknown = probe_https(
        https_address,
        &ca_path,
        "unknown.host.test",
        "/",
        Duration::from_secs(5),
        true,
        false,
    );
    assert!(
        !unknown.success && unknown.stdout.is_empty(),
        "an unknown SNI still fails closed: stderr {:?} response {:?}",
        unknown.stderr,
        unknown.stdout
    );
    assert!(
        unknown.stderr.contains("access denied") || unknown.stderr.contains("alert"),
        "the unknown handshake is a TLS refusal, not a verified response: {}",
        unknown.stderr
    );
}

/// Wait for the generation's exact body over verified HTTPS inside `deadline`.
/// The route and its certificate are published before the gateway daemon has
/// consumed them: until the daemon's SNI resolver loads the new certificate, a
/// client handshake receives a TLS `access_denied` alert (effigy QA 130acca8).
/// That alert is a not-ready observation the wait polls through; only the
/// wanted verified response ends it.
fn wait_for_listener_https(
    address: SocketAddr,
    ca: &Path,
    domain: &str,
    generation: &Value,
    body: &str,
    deadline: Instant,
) -> String {
    let pid = generation["process"]["identity"]["pid"]
        .as_u64()
        .expect("listener child pid");
    let expected = format!("{body}@{pid}");
    wait_for_verified_https(address, ca, domain, "/", deadline, true, |response| {
        response.starts_with("HTTP/1.1 200 OK\r\n")
            && response
                .split_once("\r\n\r\n")
                .is_some_and(|(_, body)| body == expected)
    })
}

fn private_root(parent: &Path, name: &str) -> PathBuf {
    let root = parent.join(name);
    private_directory(&root);
    fs::canonicalize(root).expect("canonical private root")
}

/// Create a fixture directory whose mode is stated rather than inherited from
/// the ambient umask. A Linux caller with umask `0002` would otherwise get a
/// group-writable directory, which private-root rules refuse.
fn private_directory(path: &Path) {
    fs::create_dir(path).expect("create fixture directory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("fixture directory mode");
    }
}

fn write_fake_docker(path: &Path) {
    fs::write(
        path,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$FAKE_DOCKER_LOG"
if [ -n "${FAKE_DYNAMIC_PROOF-}" ] && [ -f "$FAKE_DYNAMIC_PROOF" ]; then
  FAKE_OWNED_CONTAINER=$(cat "$FAKE_DYNAMIC_PROOF")
fi
# The environment view's own reads prefix the backend's global `--context`
# before the subcommand; a fixture dispatches on what follows it.
if [ "${1-}" = --context ]; then shift 2; fi
if [ "${1-}" = container ] && [ "${2-}" = inspect ]; then shift 2; set -- inspect "$@"; fi
if [ "${1-}" = ps ]; then
  [ -f "${FAKE_OWNED_ACTIVE-}" ] || exit 0
  python3 - "$FAKE_OWNED_CONTAINER" <<'PYOWNED'
import json,sys
r=json.loads(sys.argv[1]); p=r['Config']['Labels']
print(r['Name'].lstrip('/')+'\tUp 1 minute\t\t'+p['com.docker.compose.project']+'\t'+p['com.effigy.checkout']+'\t'+p['com.docker.compose.service']+'\tFalse')
PYOWNED
elif [ "${1-}" = inspect ]; then
  [ -f "${FAKE_OWNED_ACTIVE-}" ] || exit 1
  python3 - "$FAKE_OWNED_CONTAINER" "${2-}" <<'PYOWNED'
import json,sys
r=json.loads(sys.argv[1])
if sys.argv[2] not in [r['Id'],r['Name'].lstrip('/')]: sys.exit(1)
print(json.dumps([r]))
PYOWNED
elif [ "${1-}" = exec ]; then
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -i|-t|--tty=false) shift ;;
      -w|-e|-u|--user|--env|--workdir) shift 2 ;;
      *) break ;;
    esac
  done
  [ "${1-}" = aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa ] || exit 96
elif [ "${1-}" = compose ]; then
  shift
  # The detached bring-up pins the project directory to the rendered Compose
  # directory, so a value-taking long option is two tokens; a bare `--*` shift
  # would strand its value here and never reach the `up` case.
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -p|--project-name) project=$2; shift 2 ;;
      -f|--file|--project-directory|--env-file|--profile) shift 2 ;;
      --*) shift ;;
      *) break ;;
    esac
  done
  case "${1-}" in
    up)
      if [ -n "${FAKE_DYNAMIC_PROOF-}" ]; then
        python3 - "$FAKE_DYNAMIC_PROOF" "$project" "$FAKE_CHECKOUT" "$FAKE_SCOPE_FILE" <<'PYDYNAMIC'
import json,sys
path,project,checkout,scope = sys.argv[1:]
labels = {'com.docker.compose.project': project, 'com.docker.compose.service': 'app', 'com.docker.compose.oneoff': 'False', 'com.effigy.checkout': checkout}
with open(scope) as token: labels['com.effigy.scope'] = token.read().strip()
with open(path, 'w') as out: json.dump({'Id':'a'*64, 'Name':'/'+project+'-app-1', 'State':{'Status':'running','Running':True}, 'Config':{'Labels':labels}, 'NetworkSettings':{'Ports':{}}}, out)
PYDYNAMIC
      fi
      : > "$FAKE_OWNED_ACTIVE" ;;
    down) rm -f "$FAKE_OWNED_ACTIVE" ;;
    ps) printf '[]\n' ;;
    exec)
      if [ "${FAKE_WORKSPACE_PERMISSION_PROOF-}" = 1 ]; then
        shift
        args="$*"
        case "$args" in
          *effigy-named-volume-mounts*)
            record=0
            for arg in "$@"; do
              if [ "$arg" = effigy-named-volume-mounts ]; then record=1; continue; fi
              if [ "$record" -eq 1 ]; then printf "1 0 0:1 / %s rw - ext4 /dev/vdb rw\n" "$arg"; fi
            done
            ;;
          *effigy-perm-inspect-batch*)
            record=0
            for arg in "$@"; do
              if [ "$arg" = effigy-perm-inspect-batch ]; then record=1; continue; fi
              if [ "$record" -eq 1 ]; then printf "dir 501 20 755\n"; fi
            done
            ;;
          *effigy-perm-find-batch*)
            record=0; skip=2
            for arg in "$@"; do
              if [ "$arg" = effigy-perm-find-batch ]; then record=1; continue; fi
              if [ "$record" -eq 1 ]; then
                if [ "$skip" -gt 0 ]; then skip=$((skip - 1)); else printf "clean\n"; fi
              fi
            done
            ;;
          *effigy-perm-access-batch*)
            record=0; directory=0
            for arg in "$@"; do
              if [ "$arg" = effigy-perm-access-batch ]; then record=1; continue; fi
              if [ "$record" -eq 1 ]; then
                if [ "$directory" -eq 0 ]; then directory=1; else printf "ready\n"; directory=0; fi
              fi
            done
            ;;
          *effigy-workspace-identity*|*"id -u"*) printf "501\n20\n" ;;
        esac
      fi
      ;;
  esac
fi
exit 0
"#,
    )
    .expect("write disposable Docker command adapter");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("make fake Docker executable");
    }
}

struct ListenerFixtureManifest<'a> {
    checkout: &'a Path,
    profile: &'a str,
    domain: &'a str,
    body: &'a str,
    child_binary: &'a Path,
    control_dir: &'a Path,
    bind: &'a str,
    readiness_timeout_secs: u64,
    never_ready: bool,
}

fn write_listener_fixture_manifest(fixture: ListenerFixtureManifest<'_>) {
    let ListenerFixtureManifest {
        checkout,
        profile,
        domain,
        body,
        child_binary,
        control_dir,
        bind,
        readiness_timeout_secs,
        never_ready,
    } = fixture;
    let consumer_run = "printf 'internal=%s public=%s generation=%s\\n' \"$EFFIGY_MANAGED_HOST_APP_INTERNAL_URL\" \"$EFFIGY_MANAGED_HOST_APP_PUBLIC_URL\" \"$EFFIGY_MANAGED_HOST_APP_GENERATION\"; exec sleep 60";
    let app_run =
        "exec \"$FIXTURE_BINARY\" --ignored --exact managed_listener_fixture_child --nocapture";
    let never_ready_env = if never_ready {
        "FIXTURE_NEVER_READY = \"1\"\n"
    } else {
        ""
    };
    let fixture_env = format!(
        "FIXTURE_READINESS_REFUSED_FILE = {}\n{never_ready_env}",
        toml_quote(&control_dir.join("readiness-refused").display().to_string()),
    );
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[[containers.web.host_processes]]\nname = \"consumer\"\nrun = {}\ndepends_on = [\"app\"]\nrestart = \"always\"\nrestart_delay_ms = 100\n\n[[containers.web.host_processes]]\nname = \"app\"\nrun = {}\nrestart = \"on-failure\"\nrestart_delay_ms = 100\n\n[containers.web.host_processes.env]\nFIXTURE_BINARY = {}\nFIXTURE_BODY = {}\nFIXTURE_PREVIOUS_PORT_FILE = {}\nFIXTURE_RESTART_FILE = {}\nFIXTURE_PAUSED_FILE = {}\nFIXTURE_CONTINUE_FILE = {}\n{}\n[containers.web.host_processes.listener]\nbind = {}\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = {}\n\n[containers.web.host_processes.listener.route]\ndomain = {}\ntls = true\n",
        toml_quote(profile),
        toml_quote(consumer_run),
        toml_quote(app_run),
        toml_quote(&child_binary.display().to_string()),
        toml_quote(body),
        toml_quote(&control_dir.join("previous-port").display().to_string()),
        toml_quote(&control_dir.join("restart").display().to_string()),
        toml_quote(&control_dir.join("listener-paused").display().to_string()),
        toml_quote(&control_dir.join("continue-exit").display().to_string()),
        fixture_env,
        toml_quote(bind),
        readiness_timeout_secs,
        toml_quote(domain),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write managed listener config");
    crate::compose_migration::migrate_declared(checkout);
}

/// One managed listener in the leader-exit fixture: its declared restart
/// policy, its reserved address and route, its response body, and its own
/// control directory (effigy#336).
struct LeaderExitListener<'a> {
    name: &'a str,
    restart: &'a str,
    bind: &'a str,
    domain: &'a str,
    body: &'a str,
    control_dir: &'a Path,
}

/// Each listener runs the fixture child directly (`exec`, so the child is its
/// own group leader), which lets the test signal a leader the way an operator
/// would and observe what the supervisor does next.
fn write_leader_exit_manifest(
    checkout: &Path,
    profile: &str,
    child_binary: &Path,
    listeners: &[LeaderExitListener<'_>],
) {
    let mut manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n",
        toml_quote(profile)
    );
    for listener in listeners {
        manifest.push_str(&format!(
            "\n[[containers.web.host_processes]]\nname = {}\nrun = {}\nrestart = {}\nrestart_delay_ms = 100\n\n[containers.web.host_processes.env]\nFIXTURE_BINARY = {}\nFIXTURE_BODY = {}\nFIXTURE_PREVIOUS_PORT_FILE = {}\nFIXTURE_RESTART_FILE = {}\nFIXTURE_PAUSED_FILE = {}\nFIXTURE_CONTINUE_FILE = {}\nFIXTURE_READINESS_REFUSED_FILE = {}\n\n[containers.web.host_processes.listener]\nbind = {}\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n\n[containers.web.host_processes.listener.route]\ndomain = {}\ntls = true\n",
            toml_quote(listener.name),
            toml_quote(
                "exec \"$FIXTURE_BINARY\" --ignored --exact managed_listener_fixture_child --nocapture"
            ),
            toml_quote(listener.restart),
            toml_quote(&child_binary.display().to_string()),
            toml_quote(listener.body),
            toml_quote(&listener.control_dir.join("previous-port").display().to_string()),
            toml_quote(&listener.control_dir.join("restart").display().to_string()),
            toml_quote(
                &listener
                    .control_dir
                    .join("listener-paused")
                    .display()
                    .to_string()
            ),
            toml_quote(
                &listener
                    .control_dir
                    .join("continue-exit")
                    .display()
                    .to_string()
            ),
            toml_quote(
                &listener
                    .control_dir
                    .join("readiness-refused")
                    .display()
                    .to_string()
            ),
            toml_quote(listener.bind),
            toml_quote(listener.domain),
        ));
    }
    fs::write(checkout.join("effigy.toml"), manifest).expect("write leader exit config");
    crate::compose_migration::migrate_declared(checkout);
}

fn toml_quote(value: &str) -> String {
    serde_json::to_string(value).expect("TOML basic string encoding")
}

/// The `workspace-app` bundle declares pinned sibling sources. Seed their
/// working copies, as a consumer of that bundle has them, so the fixture never
/// clones a repository: these proofs are about managed listeners, and a private
/// fixture must not need network or credentials to reach them.
/// `prepare_pinned_sources` inspects an existing checkout and reports drift
/// instead of cloning it.
fn seed_bundle_pinned_sources(fixture: &Path) {
    for (name, origin) in [
        ("platform", "git@github.com:example/platform.git"),
        ("poodle", "git@github.com:inflatable-cookie/poodle.git"),
    ] {
        let path = fixture.join(name);
        fs::create_dir_all(&path).expect("pinned source directory");
        git(&path, &["init", "--initial-branch=main"]);
        git(&path, &["config", "user.name", "Pinned Source Fixture"]);
        git(
            &path,
            &["config", "user.email", "pinned-source@example.invalid"],
        );
        fs::write(
            path.join("README.md"),
            format!("{name} fixture pinned source\n"),
        )
        .expect("pinned source content");
        git(&path, &["add", "README.md"]);
        git(&path, &["commit", "-m", "fixture pinned source"]);
        git(&path, &["remote", "add", "origin", origin]);
    }
}

fn git(checkout: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(checkout)
        .output()
        .expect("run fixture git command");
    assert!(
        output.status.success(),
        "fixture git {:?} failed: stdout={} stderr={}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

struct ManagedContainerCleanup {
    checkouts: Vec<PathBuf>,
    home: PathBuf,
    private_gateway: PathBuf,
    foreign_ca: PathBuf,
    effects_path: OsString,
    mkcert: PathBuf,
    effect_log: PathBuf,
    mkcert_calls: PathBuf,
    docker_log: PathBuf,
}

impl Drop for ManagedContainerCleanup {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "private Docker adapter log: {}",
                fs::read_to_string(&self.docker_log).unwrap_or_default()
            );
        }
        // A settled generation clears its own record during `down`, so the
        // recorded groups are captured first and swept after the stop.
        let recorded = fixture_sweep::snapshot(&self.checkouts, &self.private_gateway);
        for checkout in &self.checkouts {
            // Best-effort: down every declared environment, so manifests with
            // several environments still leave nothing running behind.
            let environments =
                effigy_manifest::load_task_manifest_with_inspection(&checkout.join("effigy.toml"))
                    .map(|loaded| {
                        loaded
                            .manifest
                            .containers
                            .iter()
                            .flat_map(|containers| containers.environments.keys().cloned())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
            for environment in environments {
                let mut child = container_command_for_env(checkout, self, &environment);
                child
                    .args(["down", "--json"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                if let Ok(mut child) = child.spawn_owned() {
                    let _ = child.wait();
                }
            }
        }
        fixture_sweep::terminate_records(&recorded);
    }
}

fn container_command_for_env(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    environment: &str,
) -> Command {
    let mut command = fixture_task_command_for_env(checkout, cleanup, environment, &[]);
    command.args(["container", environment]);
    command
}

/// One private fixture environment command with the caller's own arguments.
/// A container command and a managed task start from the same identity: the
/// private home, the fake backend, the effect sentinels and the exact-owned
/// proof the fake adapter reports.
fn fixture_task_command(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    args: &[&str],
) -> Command {
    fixture_task_command_for_env(checkout, cleanup, "web", args)
}

fn fixture_task_command_for_env(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    environment: &str,
    args: &[&str],
) -> Command {
    // These are fixture setup effects, before writing exact-owned backend proofs.
    fs::create_dir_all(checkout.join(".effigy")).expect("private fake runtime state");
    effigy_core::worktree_scope::prepare_checkout_token(checkout).expect("fixture identity");
    let policy = effigy_containers::load_container_policy(checkout, Some(environment))
        .expect("private declared container policy");
    let mut labels = serde_json::json!({
        "com.docker.compose.project": policy.project_name,
        "com.docker.compose.service": policy.primary_service,
        "com.docker.compose.oneoff": "False",
        "com.effigy.checkout": fs::canonicalize(checkout).expect("private checkout"),
    });
    if let Some(scope) = effigy_core::worktree_scope::resolve(checkout).expect("private scope") {
        if let Ok(token) = fs::read_to_string(
            scope
                .token_dir
                .join(effigy_core::worktree_scope::SCOPE_FILE),
        ) {
            labels["com.effigy.scope"] = serde_json::json!(token.trim());
        }
    }
    let proof = serde_json::json!({
        "Id": "a".repeat(64),
        "Name": format!("/{}-{}-1", policy.project_name, policy.primary_service),
        "State": {"Status": "running", "Running": true},
        "Config": {"Labels": labels}, "NetworkSettings": {"Ports": {}},
    });
    let mut command = fixture_environment_command(checkout, cleanup);
    command
        .env("FAKE_OWNED_CONTAINER", proof.to_string())
        .env(
            "FAKE_OWNED_ACTIVE",
            checkout.join(".effigy/private-fake-active"),
        )
        .args(args)
        .env_remove("EFFIGY_MANAGED_HEADLESS");
    command
}

/// One private fixture environment: a home, backend, effect sentinels and
/// gateway root, with the caller's own arguments.
fn fixture_environment_command(checkout: &Path, cleanup: &ManagedContainerCleanup) -> Command {
    let mut command = Command::new(EFFIGY);
    command
        .env_clear()
        .env("TMPDIR", std::env::temp_dir())
        .env("TMP", std::env::temp_dir())
        .env("TEMP", std::env::temp_dir())
        .current_dir(checkout)
        .env("HOME", &cleanup.home)
        .env("EFFIGY_TEST_CONTAINERS_HOME", cleanup.home.join(".effigy"))
        .env("PATH", &cleanup.effects_path)
        .env("EFFIGY_COMPOSE_BACKEND", "docker")
        .env(
            effigy_gateway::private_state::PRIVATE_STATE_ROOT_ENV,
            &cleanup.private_gateway,
        )
        .env("EFFIGY_GATEWAY_MKCERT_BIN", &cleanup.mkcert)
        .env("EFFECT_LOG", &cleanup.effect_log)
        .env("MKCERT_CALLS", &cleanup.mkcert_calls)
        .env("CAROOT", &cleanup.foreign_ca)
        .env("FOREIGN_CAROOT", &cleanup.foreign_ca)
        .env("FAKE_DOCKER_LOG", &cleanup.docker_log);
    command
}

fn container_command(checkout: &Path, cleanup: &ManagedContainerCleanup) -> Command {
    container_command_for_env(checkout, cleanup, "web")
}

// The fake backend derives its ownership proof from the actual Compose up,
// after Effigy has prepared the checkout identity.
fn fresh_container_command(checkout: &Path, cleanup: &ManagedContainerCleanup) -> Command {
    let scope = effigy_core::worktree_scope::resolve(checkout)
        .unwrap()
        .unwrap();
    let mut command = fixture_environment_command(checkout, cleanup);
    command
        .env(
            "FAKE_DYNAMIC_PROOF",
            checkout.join(".effigy/private-fake-proof.json"),
        )
        .env(
            "FAKE_OWNED_ACTIVE",
            checkout.join(".effigy/private-fake-active"),
        )
        .env("FAKE_CHECKOUT", fs::canonicalize(checkout).unwrap())
        .env(
            "FAKE_SCOPE_FILE",
            scope
                .token_dir
                .join(effigy_core::worktree_scope::SCOPE_FILE),
        );
    command
}

fn spawn_container_cli(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    args: &[&str],
) -> OwnedChild {
    container_command(checkout, cleanup)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_owned()
        .expect("spawn public container CLI")
}

fn run_container_cli(checkout: &Path, cleanup: &ManagedContainerCleanup, args: &[&str]) -> Output {
    run_container_cli_with_env(checkout, cleanup, args, &[])
}

fn run_container_cli_with_env(
    checkout: &Path,
    cleanup: &ManagedContainerCleanup,
    args: &[&str],
    env: &[(&str, &str)],
) -> Output {
    container_command(checkout, cleanup)
        .args(args)
        .envs(env.iter().copied())
        .output_owned()
        .expect("run public container CLI")
}

/// No published route may still name a superseded generation or its endpoint,
/// while the successor keeps the same scoped domain published.
fn assert_generation_withdrawn(
    route_table_path: &Path,
    domain: &str,
    state: &Value,
    successor: &Value,
    label: &str,
) {
    let table = RouteTable::load(route_table_path).expect("load published route table");
    let old_generation = state["generation"].as_str().expect("recorded generation");
    let old_address = state["address"]
        .as_str()
        .expect("recorded listener address");
    for route in table.routes.values() {
        assert!(
            route
                .managed_listener
                .as_ref()
                .is_none_or(|owner| owner.generation != old_generation),
            "{label}: a published route still records the superseded generation {old_generation}: {route:?}"
        );
        // The endpoint store retains a listener's reserved port across a
        // restart, so a route may still target it only when it names the
        // successor generation.
        if route.target.as_deref() == Some(old_address) {
            assert_eq!(
                route
                    .managed_listener
                    .as_ref()
                    .map(|owner| owner.generation.as_str()),
                successor["generation"].as_str(),
                "{label}: a route on the retained listener endpoint must name the successor generation: {route:?}"
            );
        }
    }
    let current = table
        .lookup(domain)
        .expect("the successor keeps the scoped domain published");
    assert_eq!(
        current
            .managed_listener
            .as_ref()
            .map(|owner| owner.generation.as_str()),
        successor["generation"].as_str(),
        "{label}: the published route names the successor generation"
    );
    assert_eq!(
        current.target.as_deref(),
        successor["address"].as_str(),
        "{label}: the published route targets the successor listener"
    );
}

fn read_json_file(path: &Path) -> Value {
    if path.to_string_lossy().ends_with(".listener.json") {
        assert!(
            !path.exists(),
            "current supervisors publish lifecycle effects, not {}",
            path.display()
        );
        return host_lifecycle::at_path(path)
            .unwrap_or_else(|| panic!("no lifecycle observation for {}", path.display()));
    }
    host_lifecycle::read(path).unwrap_or_else(|| panic!("state {} is unavailable", path.display()))
}

fn wait_for_listener_generation(
    path: &Path,
    route_table_path: &Path,
    route_domain: &str,
    previous: &str,
    timeout: Duration,
) -> Value {
    let log_path = path.with_file_name(
        path.file_name()
            .expect("listener state filename")
            .to_string_lossy()
            .replace(".listener.json", ".log"),
    );
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(state) = host_lifecycle::read(path) {
            if state["status"] == "ready" && state["generation"] != previous {
                if let Ok(routes) = RouteTable::load(route_table_path) {
                    if routes.lookup(route_domain).is_some_and(|route| {
                        route.target.as_deref() == state["address"].as_str()
                            && route.managed_listener.as_ref().is_some_and(|owner| {
                                Some(owner.generation.as_str()) == state["generation"].as_str()
                                    && serde_json::to_value(owner).ok().as_ref()
                                        == Some(&state["route_owner"])
                            })
                    }) {
                        return state;
                    }
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "successor generation did not become ready: state={:?}; log={:?}; routes={:?}",
            host_lifecycle::read(path),
            fs::read_to_string(&log_path),
            RouteTable::load(route_table_path)
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_file_contains(path: &Path, expected: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let content = fs::read_to_string(path).unwrap_or_default();
        if content.contains(expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{} did not contain {:?}; current content: {:?}",
            path.display(),
            expected,
            content
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_path_exists(path: &Path, timeout: Duration, label: &str) {
    let deadline = Instant::now() + timeout;
    while !path.exists() && host_lifecycle::at_path(path).is_none() {
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        thread::sleep(Duration::from_millis(25));
    }
}

/// At most the last `max` bytes of a fixture log, rounded to a UTF-8
/// boundary. Evidence stays bounded without flooding the runner's capture.
fn bounded_tail(path: &Path, max: usize) -> String {
    match fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let mut start = text.len().saturating_sub(max);
            while !text.is_char_boundary(start) {
                start += 1;
            }
            let mut tail = text[start..].to_owned();
            if start > 0 {
                tail.insert(0, '…');
            }
            tail
        }
        Err(error) => format!("<unreadable: {error}>"),
    }
}

/// The nested-effigy proof's pid wait. A timeout must carry the evidence the
/// main milestone run lacked (f099a12f, effigy#554): the host-process
/// supervisor's own log, the fixture sweep ledger's recorded generations, the
/// control directory's state and the bring-up adapter log. All of it is
/// fixture-owned and bounded, so the failure names what the nested run
/// actually did instead of reporting an assumed cause from the timeout.
/// task567: every host-process log the fixture actually holds, wherever its
/// checkout materialized the runtime directory, with a bounded tail of each.
/// The plain (non-listener) supervisor writes to
/// `host-processes/<container>/<name>.log`, the managed (listener) one to
/// `host-processes/<container>/<profile>/<name>.log`; the timeout evidence
/// must name whichever exists instead of one assumed shape.
fn nested_host_process_log_evidence(fixture_root: &Path) -> String {
    let mut logs: Vec<PathBuf> = Vec::new();
    let mut stack = vec![fixture_root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        visited += 1;
        if visited > 20_000 || logs.len() > 16 {
            break;
        }
        let already_inside = dir
            .components()
            .any(|component| component.as_os_str() == "host-processes");
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if already_inside
                    || name == "host-processes"
                    || name == ".effigy"
                    || name == "runtime"
                    || name == "home"
                    || name == "checkout"
                {
                    stack.push(path);
                }
            } else if already_inside
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(".log"))
            {
                logs.push(path);
            }
        }
    }
    if logs.is_empty() {
        return "<no host-process log exists anywhere under the fixture>".to_owned();
    }
    logs.sort();
    logs.iter()
        .map(|log| format!("{}={:?}", log.display(), bounded_tail(log, 4_000)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// task567 diagnostic: process-table rows whose command names the fixture, so
/// a supervisor or workload that is alive, zombie or gone says so itself.
fn nested_fixture_process_evidence(fixture_root: &Path) -> String {
    let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,pgid=,stat=,command="])
        .output()
    else {
        return "<process table unreadable>".to_owned();
    };
    let root = fixture_root.display().to_string();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains(&root))
        .map(|line| line.trim().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn wait_for_nested_app_pid(
    pid_file: &Path,
    fixture_root: &Path,
    control: &Path,
    host_process_log: &Path,
    docker_log: &Path,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    while !pid_file.exists() {
        if Instant::now() >= deadline {
            let control_inventory = if control.is_dir() {
                let mut names: Vec<String> = fs::read_dir(control)
                    .expect("control directory")
                    .filter_map(|entry| entry.ok())
                    .map(|entry| {
                        let path = entry.path();
                        format!(
                            "{} ({} bytes)",
                            path.file_name().unwrap_or_default().to_string_lossy(),
                            entry.metadata().map(|meta| meta.len()).unwrap_or(0)
                        )
                    })
                    .collect();
                names.sort();
                names.join(", ")
            } else {
                "<absent>".to_owned()
            };
            panic!(
                "timed out waiting for the nested task's app ({}); host-process log={}\nsweep ledger={}\ncontrol directory: {control_inventory}\nbring-up adapter log={}\nhost-process logs found under the fixture:\n{}\nfixture-owned process rows:\n{}",
                pid_file.display(),
                bounded_tail(host_process_log, 8_000),
                bounded_tail(&fixture_root.join("sweep-ledger.json"), 4_000),
                bounded_tail(docker_log, 2_000),
                nested_host_process_log_evidence(fixture_root),
                nested_fixture_process_evidence(fixture_root),
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
}

struct ForeignListener {
    address: SocketAddr,
    received: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ForeignListener {
    fn bind(address: SocketAddr) -> Self {
        let listener = TcpListener::bind(address).expect("foreign listener claims released port");
        let address = listener.local_addr().expect("foreign listener address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking foreign listener");
        let received = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_received = Arc::clone(&received);
        let thread_stop = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream
                            .set_nonblocking(false)
                            .expect("blocking sentinel receive");
                        stream
                            .set_read_timeout(Some(Duration::from_millis(250)))
                            .expect("bounded sentinel receive");
                        let mut bytes = [0; 1];
                        if stream.read(&mut bytes).is_ok_and(|count| count > 0) {
                            thread_received.store(true, Ordering::Relaxed);
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            received,
            stop,
            thread: Some(thread),
        }
    }

    fn received_request(&self) -> bool {
        self.received.load(Ordering::Relaxed)
    }
}

impl Drop for ForeignListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// One verified HTTPS probe's whole answer. A probe that has not succeeded is
/// evidence a wait keeps polling, not a test failure: publication is consumed
/// by the gateway daemon asynchronously, and a missing SNI certificate answers
/// the handshake with a TLS `access_denied` alert while an unconsumed route
/// answers `503 No Route` (effigy QA 130acca8).
struct HttpsProbe {
    success: bool,
    stdout: String,
    stderr: String,
}

/// The fixture's own bound on a route the gateway daemon consumes
/// asynchronously. It is not read from a manifest: the managed-listener
/// manifests declare readiness windows of 20-30 s
/// (`listener.readiness.timeout_secs`), and this boundary matches the widest
/// one. A proof passes a tighter caller-owned deadline where it has one; this is
/// the default for probes that do not, and it replaces a successful-first-probe
/// assumption and a hidden five-second window, not a production timeout.
const MANAGED_LISTENER_READY_BUDGET: Duration = Duration::from_secs(30);

fn listener_readiness_deadline() -> Instant {
    Instant::now() + MANAGED_LISTENER_READY_BUDGET
}

fn probe_https(
    address: SocketAddr,
    ca: &Path,
    hostname: &str,
    path: &str,
    timeout: Duration,
    fail_on_status: bool,
    include_headers: bool,
) -> HttpsProbe {
    let max_time = timeout
        .max(Duration::from_millis(50))
        .min(Duration::from_secs(5))
        .as_secs_f64()
        .to_string();
    let resolve = format!("{hostname}:{}:127.0.0.1", address.port());
    let url = format!("https://{hostname}:{}{path}", address.port());
    let mut command = Command::new("curl");
    command.args([
        "--silent",
        "--show-error",
        "--max-time",
        &max_time,
        "--noproxy",
        "*",
    ]);
    if include_headers {
        command.arg("--include");
    }
    if fail_on_status {
        command.arg("--fail");
    }
    let output = command
        .arg("--cacert")
        .arg(ca)
        .arg("--resolve")
        .arg(resolve)
        .arg(url)
        .output()
        .expect("run HTTPS response probe");
    HttpsProbe {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    }
}

/// The gateway's own diagnostic record beside a private root, for a failure
/// message that names what the daemon recorded instead of only the probe.
fn gateway_diagnostics(ca: &Path) -> String {
    ca.parent()
        .and_then(Path::parent)
        .and_then(|root| fs::read_to_string(root.join("gateway.stderr.log")).ok())
        .unwrap_or_else(|| "private gateway diagnostics unavailable".to_owned())
}

fn curl_https_response_with_timeout(
    address: SocketAddr,
    ca: &Path,
    hostname: &str,
    path: &str,
    timeout: Duration,
) -> String {
    assert!(!timeout.is_zero(), "HTTPS readiness deadline expired");
    let probe = probe_https(address, ca, hostname, path, timeout, false, true);
    assert!(
        probe.success || !probe.stdout.is_empty(),
        "HTTPS response probe failed: {}; gateway={}",
        probe.stderr,
        gateway_diagnostics(ca)
    );
    probe.stdout
}

/// Wait for a verified HTTPS response that `wanted` accepts, polling through a
/// handshake the daemon cannot serve yet (a TLS alert for a certificate its SNI
/// resolver has not loaded) and through a route it has not consumed. The
/// deadline is the caller's readiness budget: a probe that never reaches the
/// wanted response fails there, naming the last probe and the daemon record.
fn wait_for_verified_https(
    address: SocketAddr,
    ca: &Path,
    hostname: &str,
    path: &str,
    deadline: Instant,
    include_headers: bool,
    wanted: impl Fn(&str) -> bool,
) -> String {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let probe = probe_https(
            address,
            ca,
            hostname,
            path,
            remaining,
            true,
            include_headers,
        );
        if probe.success && wanted(&probe.stdout) {
            return probe.stdout;
        }
        if Instant::now() >= deadline {
            panic!(
                "verified HTTPS request to {hostname} never reached the wanted response inside the \
                 listener readiness budget: last probe stderr {:?}, last response {:?}; gateway={}",
                probe.stderr,
                probe
                    .stdout
                    .lines()
                    .take(6)
                    .collect::<Vec<_>>()
                    .join("\n"),
                gateway_diagnostics(ca)
            );
        }
        thread::sleep(Duration::from_millis(25).min(remaining));
    }
}

/// The gateway daemon's own live route table, read over the plain-HTTP proxy
/// it reported. `/_effigy/routes` is served from the daemon's applied snapshot,
/// so it distinguishes "published in the store" from "the proxy serves it".
fn gateway_live_routes(proxy: SocketAddr) -> Result<Value, String> {
    let output = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--fail",
            "--max-time",
            "2",
            "--noproxy",
            "*",
        ])
        .arg(format!("http://127.0.0.1:{}/_effigy/routes", proxy.port()))
        .output()
        .expect("read the gateway daemon's live route view");
    if !output.status.success() {
        return Err(format!(
            "live route view unavailable: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("live route view is not JSON: {error}"))
}

fn live_route_target(view: &Value, domain: &str) -> Option<Option<String>> {
    view["routes"].as_array()?.iter().find_map(|route| {
        (route["domain"].as_str() == Some(domain))
            .then(|| route["target"].as_str().map(str::to_owned))
    })
}

/// Wait until the gateway daemon's live table names `domain` (and `target`,
/// when the caller knows it). A store read is publication evidence, not
/// consumption evidence; the daemon consumes asynchronously and answers 503
/// until it has. Observed consumption within `deadline` is the only success.
fn wait_for_gateway_route(
    proxy: SocketAddr,
    domain: &str,
    target: Option<&str>,
    deadline: Instant,
) -> Value {
    let wanted = |view: &Value| match live_route_target(view, domain) {
        Some(live) => target.is_none_or(|target| live.as_deref() == Some(target)),
        None => false,
    };
    loop {
        let last = match gateway_live_routes(proxy) {
            Ok(view) if wanted(&view) => return view,
            Ok(view) => format!(
                "the daemon's live view has no matching route yet: {}",
                view["routes"].as_array().map_or_else(
                    || "<no routes array>".to_owned(),
                    |routes| {
                        routes
                            .iter()
                            .map(|route| {
                                format!(
                                    "{} -> {:?}",
                                    route["domain"].as_str().unwrap_or("<unnamed>"),
                                    route["target"].as_str()
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                )
            ),
            Err(error) => error,
        };
        assert!(
            Instant::now() < deadline,
            "the gateway daemon never consumed the publication of {domain} inside the listener \
             readiness budget: {last}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn curl_websocket_for_hostname(address: SocketAddr, ca: &Path, hostname: &str) -> String {
    let resolve = format!("{hostname}:{}:127.0.0.1", address.port());
    let url = format!("https://{hostname}:{}/ws", address.port());
    let output = Command::new("curl")
        .args([
            "--include",
            "--silent",
            "--show-error",
            "--max-time",
            "5",
            "--http1.1",
            "--noproxy",
            "*",
            "--cacert",
        ])
        .arg(ca)
        .arg("--resolve")
        .arg(resolve)
        .args([
            "-H",
            "Connection: Upgrade",
            "-H",
            "Upgrade: websocket",
            "-H",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
            "-H",
            "Sec-WebSocket-Version: 13",
        ])
        .arg(url)
        .output()
        .expect("run managed listener WebSocket request");
    let response = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() || response.contains("101 Switching Protocols"),
        "WebSocket request failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    response
}

fn make_private_subdirectory(root: &Path, name: &str) {
    let directory = root.join(name);
    fs::create_dir(&directory).expect("create private state subdirectory");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .expect("private subdirectory mode");
    }
}

fn save_localhost_route(root: &Path, target: SocketAddr) {
    let mut routes = RouteTable::new();
    routes.upsert(Route {
        domain: "localhost".to_owned(),
        target: Some(target.to_string()),
        dns_ip: None,
        tcp_port: None,
        tcp_target: None,
        source: RouteSource::Manual,
        project: root.display().to_string(),
        managed_listener: None,
        tls: true,
        registered: OffsetDateTime::now_utc(),
    });
    routes
        .save(&root.join("routes.json"))
        .expect("write trusted private fixture route");
}

/// Write one private fixture route table: the routes are the whole claim.
fn save_private_routes(root: &Path, routes: &[(&str, SocketAddr, bool)]) {
    let mut table = RouteTable::new();
    for (domain, target, tls) in routes {
        table.upsert(Route {
            domain: (*domain).to_owned(),
            target: Some(target.to_string()),
            dns_ip: None,
            tcp_port: None,
            tcp_target: None,
            source: RouteSource::Manual,
            project: root.display().to_string(),
            managed_listener: None,
            tls: *tls,
            registered: OffsetDateTime::now_utc(),
        });
    }
    table
        .save(&root.join("routes.json"))
        .expect("write private fixture route table");
}

/// A certificate pair the private resolver can load, with a chosen age.
fn write_self_signed_cert_pair(certs: &Path, domain: &str, modified: std::time::SystemTime) {
    let cert = certs.join(format!("{domain}.pem"));
    let key = certs.join(format!("{domain}-key.pem"));
    let output = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-sha256",
            "-days",
            "30",
            "-subj",
            &format!("/CN={domain}"),
            "-addext",
            &format!("subjectAltName=DNS:{domain}"),
            "-keyout",
            key.to_str().expect("UTF-8 key path"),
            "-out",
            cert.to_str().expect("UTF-8 cert path"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .expect("run openssl for a fixture certificate");
    assert!(
        output.status.success(),
        "openssl failed for {domain}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for path in [&cert, &key] {
        // The pair is a fixture-created private-root artifact, so its mode is
        // stated rather than inherited from the ambient umask: a Linux caller
        // with umask 0002 would otherwise write group-writable files that
        // private state validation refuses.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .expect("private fixture certificate mode");
        }
        fs::File::options()
            .write(true)
            .open(path)
            .expect("open fixture certificate")
            .set_modified(modified)
            .expect("age the fixture certificate");
    }
}

fn save_plain_localhost_route(root: &Path, target: SocketAddr) {
    let mut routes = RouteTable::new();
    routes.upsert(Route {
        domain: "localhost".to_owned(),
        target: Some(target.to_string()),
        dns_ip: None,
        tcp_port: None,
        tcp_target: None,
        source: RouteSource::Manual,
        project: root.display().to_string(),
        managed_listener: None,
        tls: false,
        registered: OffsetDateTime::now_utc(),
    });
    routes
        .save(&root.join("routes.json"))
        .expect("write trusted private fixture route");
}

fn gateway_command(
    root: &Path,
    subcommand: &str,
    effects: &HostEffectSentinels,
    foreign_ca_root: Option<&Path>,
    extra: &[&str],
) -> Command {
    let mut command = Command::new(EFFIGY);
    command
        .arg("gateway")
        .arg(subcommand)
        .arg("--private-state-root")
        .arg(root)
        .args(extra)
        .arg("--json")
        .env("HOME", root)
        .env(
            "EFFIGY_GATEWAY_MKCERT_BIN",
            effects.private_mkcert.as_os_str(),
        )
        .env("EFFECT_LOG", effects.log.as_os_str())
        .env("MKCERT_CALLS", effects.mkcert_calls.as_os_str())
        .env("PATH", &effects.env_path);
    if let Some(foreign_ca_root) = foreign_ca_root {
        command.env("CAROOT", foreign_ca_root);
        command.env("FOREIGN_CAROOT", foreign_ca_root);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn run_gateway(
    root: &Path,
    subcommand: &str,
    effects: &HostEffectSentinels,
    foreign_ca_root: Option<&Path>,
    extra: &[&str],
) -> Output {
    gateway_command(root, subcommand, effects, foreign_ca_root, extra)
        .spawn_owned()
        .expect("public gateway CLI")
        .wait_with_output()
        .expect("run public effigy CLI")
}

/// Run the public gateway CLI with a chosen inherited umask.
///
/// `umask` is per-process kernel state, so the value is set in the forked child
/// before `exec`: the fixture process and every descendant inherit it, and no
/// other test thread in this runner is affected.
#[cfg(unix)]
fn run_gateway_with_umask(
    root: &Path,
    subcommand: &str,
    effects: &HostEffectSentinels,
    foreign_ca_root: Option<&Path>,
    extra: &[&str],
    umask: u32,
) -> Output {
    use std::os::unix::process::CommandExt;

    let mut command = gateway_command(root, subcommand, effects, foreign_ca_root, extra);
    // SAFETY: `umask` is async-signal-safe and `pre_exec` runs in the child
    // between fork and exec, so only this CLI process and its descendants are
    // affected.
    unsafe {
        command.pre_exec(move || {
            libc::umask(umask as libc::mode_t);
            Ok(())
        });
    }
    command
        .spawn_owned()
        .expect("public gateway CLI")
        .wait_with_output()
        .expect("run public effigy CLI")
}

fn parse_json_success(output: Output) -> Value {
    assert_success(output.clone());
    let value = serde_json::from_slice::<Value>(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "expected one JSON result, got {error}; stdout={:?}; stderr={:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    if value["schema"] == "effigy.command.v1" {
        value["result"].clone()
    } else {
        value
    }
}

fn assert_success(output: Output) {
    assert!(
        output.status.success(),
        "command failed ({:?}): stdout={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn socket_field(payload: &Value, field: &str) -> SocketAddr {
    payload[field]
        .as_str()
        .unwrap_or_else(|| panic!("missing {field} in {payload}"))
        .parse()
        .unwrap_or_else(|error| panic!("invalid {field} in {payload}: {error}"))
}

/// A verified HTTPS request inside the fixture's 30-second managed-listener
/// readiness bound. The route a caller proved published in the store is
/// consumed by the gateway daemon asynchronously, so this waits for the
/// response it can verify instead of failing the proof on a probe the daemon
/// cannot serve yet.
fn curl_https(address: SocketAddr, ca: &Path, hostname: &str, path: &str) -> String {
    wait_for_verified_https(
        address,
        ca,
        hostname,
        path,
        listener_readiness_deadline(),
        false,
        |_| true,
    )
}

fn assert_curl_verification_failure(address: SocketAddr, ca: &Path, hostname: &str) {
    let resolve = format!("{hostname}:{}:127.0.0.1", address.port());
    let url = format!("https://{hostname}:{}/", address.port());
    let output = Command::new("curl")
        .args(["--silent", "--show-error", "--noproxy", "*", "--cacert"])
        .arg(ca)
        .arg("--resolve")
        .arg(resolve)
        .arg(url)
        .output()
        .expect("run negative TLS verification request");
    assert!(
        !output.status.success(),
        "TLS verification unexpectedly succeeded for {hostname}"
    );
}

fn wait_for_https_body(address: SocketAddr, ca: &Path, expected: &str) {
    let deadline = listener_readiness_deadline();
    loop {
        if curl_https(address, ca, "localhost", "/") == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "route table reload was not observed"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

fn curl_websocket(address: SocketAddr, ca: &Path) -> String {
    let resolve = format!("localhost:{}:127.0.0.1", address.port());
    let url = format!("https://localhost:{}/ws", address.port());
    let output = Command::new("curl")
        .args([
            "--include",
            "--silent",
            "--show-error",
            "--max-time",
            "5",
            "--http1.1",
            "--noproxy",
            "*",
            "--cacert",
        ])
        .arg(ca)
        .arg("--resolve")
        .arg(resolve)
        .args([
            "-H",
            "Connection: Upgrade",
            "-H",
            "Upgrade: websocket",
            "-H",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
            "-H",
            "Sec-WebSocket-Version: 13",
        ])
        .arg(url)
        .output()
        .expect("run verified HTTPS WebSocket request");
    let response = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success() || response.contains("101 Switching Protocols"),
        "WebSocket request failed: status={:?}, stdout={response}, stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    response
}

struct Upstream {
    address: SocketAddr,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Upstream {
    fn start(body: &str) -> Self {
        Self::from_listener(
            TcpListener::bind("127.0.0.1:0").expect("upstream listener"),
            body,
        )
    }

    fn from_listener(listener: TcpListener, body: &str) -> Self {
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let address = listener.local_addr().expect("upstream address");
        let body = body.to_owned();
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = Arc::clone(&stopped);
        let thread = thread::spawn(move || {
            while !thread_stopped.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let body = body.clone();
                        thread::spawn(move || respond_upstream(stream, &body));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            stopped,
            thread: Some(thread),
        }
    }
}

impl Drop for Upstream {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn respond_upstream(mut stream: TcpStream, body: &str) {
    stream
        .set_nonblocking(false)
        .expect("blocking bounded upstream fixture reader");
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") && request.len() < 16 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) => return,
            Ok(count) => request.extend_from_slice(&chunk[..count]),
            Err(_) => return,
        }
    }
    if String::from_utf8_lossy(&request)
        .to_ascii_lowercase()
        .contains("upgrade: websocket")
    {
        let _ = stream.write_all(
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n",
        );
        let _ = stream.flush();
        let _ = stream.shutdown(Shutdown::Both);
    } else {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        let _ = stream.shutdown(Shutdown::Both);
    }
}

fn respond_managed_listener_fixture(
    mut stream: TcpStream,
    body: &str,
    readiness_ready_at: Instant,
    readiness_refuses: bool,
    readiness_refused_file: &Path,
    requests_log_file: &Path,
) {
    // Some platforms carry the nonblocking accept mode onto accepted sockets;
    // this adapter reads synchronously in a dedicated thread.
    let _ = stream.set_nonblocking(false);
    // Gateway-side process/socket ownership checks can take a few seconds
    // on hosts with many same-user processes, so keep the neutral adapter
    // open while the gateway proves ownership before forwarding bytes.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let mut request = Vec::new();
    let mut chunk = [0_u8; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") && request.len() < 16 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) => {
                if let Ok(mut log) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(requests_log_file)
                {
                    let _ = writeln!(log, "eof before request headers");
                }
                return;
            }
            Ok(count) => request.extend_from_slice(&chunk[..count]),
            Err(error) => {
                if let Ok(mut log) = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(requests_log_file)
                {
                    let _ = writeln!(log, "read error before request headers: {error}");
                }
                return;
            }
        }
    }
    let request = String::from_utf8_lossy(&request).to_ascii_lowercase();
    if let Ok(mut log) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(requests_log_file)
    {
        let _ = writeln!(log, "{request:?}");
    }
    if request.starts_with("get /health ") && Instant::now() < readiness_ready_at {
        let _ = fs::write(readiness_refused_file, b"readiness not answered yet\n");
        if readiness_refuses {
            // A definite wrong status is a terminal refusal under the listener
            // contract, which is exactly what the never-ready proof needs.
            let response = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(response);
            let _ = stream.flush();
        }
        // A slow listener answers nothing: the probe reads no status line and
        // the declared readiness budget keeps waiting for it.
        let _ = stream.shutdown(Shutdown::Both);
    } else if request.contains("upgrade: websocket") {
        let _ = stream.write_all(
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n",
        );
        let _ = stream.flush();
        let _ = stream.shutdown(Shutdown::Both);
    } else {
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
        let _ = stream.shutdown(Shutdown::Both);
    }
}

struct HostEffectSentinels {
    env_path: OsString,
    log: PathBuf,
    mkcert_calls: PathBuf,
    private_mkcert: PathBuf,
}

impl HostEffectSentinels {
    fn new(parent: &Path) -> Self {
        let path = parent.join("sentinel-bin");
        fs::create_dir(&path).expect("sentinel command directory");
        let log = parent.join("host-effects.log");
        let mkcert_calls = parent.join("private-mkcert-calls.log");
        let private_mkcert = path.join("mkcert-fixture");
        for name in ["sudo", "osascript", "ifconfig", "networksetup", "scutil"] {
            write_sentinel(&path.join(name));
        }
        write_sentinel(&path.join("mkcert"));
        write_private_mkcert(&private_mkcert);
        // A private fixture never reads the operator's real listeners. Gateway
        // registration lsof-probes the port a route targets, and the
        // operator's own user gateway holds loopback aliases for ordinary
        // bundle ports (silo 9000, dbgate 3000, ...), so a real probe would
        // borrow the machine's state and refuse the fixture. The quiet stub
        // answers "no host listeners" and records nothing in the host-effect
        // log those proofs require to stay empty.
        write_private_listener_probe(&path.join("lsof"));
        let env_path =
            std::env::join_paths(std::iter::once(path.clone()).chain(std::env::split_paths(
                &std::env::var_os("PATH").expect("PATH must be available to tests"),
            )))
            .expect("join sentinel PATH");
        Self {
            env_path,
            log,
            mkcert_calls,
            private_mkcert,
        }
    }
}

fn write_private_mkcert(path: &Path) {
    fs::write(
        path,
        r#"#!/bin/sh
set -eu
if [ "${1-}" = "-help" ]; then
    exit 0
fi
if [ "${1-}" = "-install" ]; then
    printf '%s %s\n' "$0" "$*" >> "$EFFECT_LOG"
    exit 97
fi
if [ -z "${CAROOT-}" ] || [ "$CAROOT" = "${FOREIGN_CAROOT-}" ]; then
    printf '%s %s\n' "$0" "unexpected CAROOT=${CAROOT-}" >> "$EFFECT_LOG"
    exit 97
fi
cert=
key=
domain=
while [ "$#" -gt 0 ]; do
    case "$1" in
        -cert-file) cert=$2; shift 2 ;;
        -key-file) key=$2; shift 2 ;;
        *) domain=$1; shift ;;
    esac
done
if [ -z "$cert" ] || [ -z "$key" ] || [ -z "$domain" ]; then
    printf '%s\n' "unsupported mkcert fixture arguments" >> "$EFFECT_LOG"
    exit 97
fi
mkdir -p "$CAROOT"
if [ ! -f "$CAROOT/rootCA.pem" ] || [ ! -f "$CAROOT/rootCA-key.pem" ]; then
    ca_config="$CAROOT/rootCA.cnf"
    cat > "$ca_config" <<'EOF'
[req]
distinguished_name=dn
x509_extensions=v3_ca
prompt=no
[dn]
CN=Effigy disposable fixture CA
[v3_ca]
basicConstraints=critical,CA:TRUE
keyUsage=critical,keyCertSign,cRLSign
EOF
    openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 3650 \
        -keyout "$CAROOT/rootCA-key.pem" -out "$CAROOT/rootCA.pem" \
        -config "$ca_config"
    rm -f "$ca_config"
fi
csr="$cert.csr"
ext="$cert.ext"
cat > "$ext" <<EOF
[req]
distinguished_name=dn
req_extensions=v3_req
prompt=no
[dn]
CN=$domain
[v3_req]
subjectAltName=DNS:$domain
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature,keyEncipherment
extendedKeyUsage=serverAuth
EOF
openssl req -newkey rsa:2048 -nodes -sha256 \
    -keyout "$key" -out "$csr" -config "$ext"
openssl x509 -req -in "$csr" -CA "$CAROOT/rootCA.pem" \
    -CAkey "$CAROOT/rootCA-key.pem" -CAcreateserial -sha256 -days 365 \
    -extfile "$ext" -extensions v3_req -out "$cert"
rm -f "$csr" "$ext"
printf '%s|%s\n' "$CAROOT" "$domain" >> "$MKCERT_CALLS"
"#,
    )
    .expect("write fixture mkcert executable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("make fixture mkcert executable");
    }
}

fn write_private_listener_probe(path: &Path) {
    fs::write(path, "#!/bin/sh\nexit 1\n").expect("write private listener probe");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("make private listener probe executable");
    }
}

fn write_sentinel(path: &Path) {
    fs::write(
        path,
        "#!/bin/sh\nprintf '%s %s\\n' \"$0\" \"$*\" >> \"$EFFECT_LOG\"\nexit 97\n",
    )
    .expect("write host-effect sentinel");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("make sentinel executable");
    }
}

fn fingerprint(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut entries = fs::read_dir(root)
        .expect("read fingerprint fixture")
        .map(|entry| {
            let entry = entry.expect("fingerprint entry");
            (
                entry.file_name().to_string_lossy().into_owned(),
                fs::read(entry.path()).unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    entries
}

struct GatewayCleanup<'a> {
    effects: &'a HostEffectSentinels,
    foreign_ca_root: &'a Path,
    roots: Vec<PathBuf>,
}

impl<'a> GatewayCleanup<'a> {
    fn new(effects: &'a HostEffectSentinels, foreign_ca_root: &'a Path) -> Self {
        Self {
            effects,
            foreign_ca_root,
            roots: Vec::new(),
        }
    }

    fn track(&mut self, root: &Path) {
        if !self.roots.iter().any(|candidate| candidate == root) {
            self.roots.push(root.to_path_buf());
        }
    }

    fn untrack(&mut self, root: &Path) {
        self.roots.retain(|candidate| candidate != root);
    }
}

impl Drop for GatewayCleanup<'_> {
    fn drop(&mut self) {
        for root in &self.roots {
            let _ = run_gateway(root, "down", self.effects, Some(self.foreign_ca_root), &[]);
        }
    }
}

/// Switching between a checkout's container and hybrid environments is one
/// preflighted handover: the live environment comes down whole (containers,
/// listener routes, data kept) before the requested environment starts, in
/// both directions, three round trips, with no refusal and no orphan routes.
/// effigy#321 brief item 5: a service whose health still reads `starting`
/// holds the bring-up, so a host process starts only after the service reports
/// healthy. The wait is the environment's own readiness gate (no glue loop):
/// `container up` waits for every declared service before it starts host
/// processes.
#[test]
fn container_up_waits_for_slow_service_health_before_host_processes() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_slow_health_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);

    let checkout = fixture.path().join("slow-health");
    fs::create_dir(&checkout).expect("slow-health checkout");
    fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n    ports:\n      - \"127.0.0.1:48091:80\"\n    healthcheck:\n      test: [\"CMD\", \"true\"]\n      interval: 1s\n",
    )
    .expect("write fixture compose file");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Slow Health Fixture"]);
    git(
        &checkout,
        &[
            "config",
            "user.email",
            "slow-health-fixture@example.invalid",
        ],
    );
    git(&checkout, &["add", "compose.yml", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);
    let checkout = checkout
        .canonicalize()
        .expect("canonical slow-health checkout");

    let started_marker = fixture.path().join("host-process-started");
    let healthy_marker = fixture.path().join("service-healthy");
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n\
[containers.web]\ndriver = \"colima\"\nprofile = \"slow-health\"\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n\
[[containers.web.host_processes]]\nname = \"worker\"\nrun = {}\nrestart = \"never\"\n\n\
[containers.web.host_processes.env]\nHOST_PROCESS_START_FILE = {}\n",
        toml_quote("printf started > \"$HOST_PROCESS_START_FILE\"; exec /bin/sleep 20"),
        toml_quote(&started_marker.display().to_string()),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write slow-health manifest");
    crate::compose_migration::migrate_declared(&checkout);

    let mut cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };

    let up_stdout_path = fixture.path().join("up-stdout.json");
    let up_stderr_path = fixture.path().join("up-stderr.txt");
    let up_stdout = Stdio::from(fs::File::create(&up_stdout_path).expect("up stdout file"));
    let up_stderr = Stdio::from(fs::File::create(&up_stderr_path).expect("up stderr file"));
    let mut up = container_command(&checkout, &cleanup)
        .args(["up", "--detach", "--json"])
        .env("FAKE_HEALTHY", &healthy_marker)
        .stdout(up_stdout)
        .stderr(up_stderr)
        .spawn_owned()
        .expect("spawn container up");
    let up_report = || {
        format!(
            "stdout={} stderr={} docker={}",
            fs::read_to_string(&up_stdout_path).unwrap_or_default(),
            fs::read_to_string(&up_stderr_path).unwrap_or_default(),
            fs::read_to_string(&docker_log).unwrap_or_default()
        )
    };

    // The bring-up has reached the service health wait, and it is still there:
    // the service reports `starting` until the test writes the marker.
    let probe_deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let log = fs::read_to_string(&docker_log).unwrap_or_default();
        if log.contains("inspect") {
            break;
        }
        assert!(
            up.try_wait().expect("poll container up").is_none(),
            "`container up` finished before it read the service's health: {}",
            up_report()
        );
        assert!(
            Instant::now() < probe_deadline,
            "the bring-up never read the service's health: {}",
            up_report()
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !started_marker.exists(),
        "a host process started while its service still reported `starting`: {}",
        up_report()
    );

    fs::write(&healthy_marker, "healthy\n").expect("report the service healthy");
    let status = up.wait_with_output().expect("wait for container up").status;
    assert!(status.success(), "container up failed: {}", up_report());
    wait_for_path_exists(
        &started_marker,
        Duration::from_secs(20),
        "the host process to start after the service reported healthy",
    );

    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    assert_success(down);
    cleanup.checkouts.clear();
}

/// The fixture effigy#322 needs in both placements: one container service and
/// two environment host processes, and a plain `[tasks.dev]` bound to that
/// environment that lists no `concurrent` entry per process.
struct PlainEnvironmentFixture {
    checkout: PathBuf,
    home: PathBuf,
    private_gateway: PathBuf,
    foreign_ca: PathBuf,
    effects_path: OsString,
    mkcert: PathBuf,
    effect_log: PathBuf,
    mkcert_calls: PathBuf,
    docker_log: PathBuf,
    healthy: PathBuf,
    api_pid: PathBuf,
    worker_pid: PathBuf,
}

impl PlainEnvironmentFixture {
    fn build(
        fixture: &Path,
        effects: &HostEffectSentinels,
        private_gateway: &Path,
        foreign_ca: &Path,
    ) -> Self {
        let docker_dir = std::env::split_paths(&effects.env_path)
            .next()
            .expect("sentinel PATH directory");
        let docker_log = fixture.join("docker-fixture.log");
        write_slow_health_fake_docker(&docker_dir.join("docker"));

        let home = fixture.join("home");
        private_directory(&home);
        let checkout = fixture.join("plain-environment");
        fs::create_dir(&checkout).expect("plain environment checkout");
        fs::write(
            checkout.join("compose.yml"),
            "services:\n  app:\n    image: fixture\n    ports:\n      - \"127.0.0.1:48092:80\"\n",
        )
        .expect("write fixture compose file");
        fs::write(
            checkout.join("effigy.toml"),
            "[containers]\ndefault = \"web\"\n",
        )
        .expect("seed manifest before git commit");
        git(&checkout, &["init", "--initial-branch=main"]);
        git(
            &checkout,
            &["config", "user.name", "Plain Environment Fixture"],
        );
        git(
            &checkout,
            &[
                "config",
                "user.email",
                "plain-environment-fixture@example.invalid",
            ],
        );
        git(&checkout, &["add", "compose.yml", "effigy.toml"]);
        git(&checkout, &["commit", "-m", "fixture base"]);
        let checkout = checkout.canonicalize().expect("canonical checkout");

        // The fixture adapter reports the service healthy only once this exists.
        let healthy = fixture.join("service-healthy");
        fs::write(&healthy, "healthy\n").expect("report the service healthy");
        let api_pid = fixture.join("api.pid");
        let worker_pid = fixture.join("worker.pid");
        let manifest = format!(
            "[tasks.dev]\nmode = \"tui\"\nworkspace = \"app\"\nrun = \"printf 'service up\\n'; echo $$ > service.pid; while true; do sleep 1; done\"\n\n\
[systems]\ndefault = \"dev\"\n\n\
[systems.dev]\ndefault_workspace = \"app\"\n\n\
[systems.dev.workspaces.app]\ncontainer = \"web\"\nworking_dir = \"/workspace\"\n\n\
[containers]\ndefault = \"web\"\n\n\
[containers.web]\ndriver = \"colima\"\nprofile = \"plain-environment\"\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n\
[[containers.web.host_processes]]\nname = \"api\"\nrun = {api_run}\nrestart = \"never\"\n\n\
[containers.web.host_processes.env]\nAPI_PID_FILE = {api_pid}\n\n\
[[containers.web.host_processes]]\nname = \"worker\"\nrun = {worker_run}\nrestart = \"never\"\n\n\
[containers.web.host_processes.env]\nWORKER_PID_FILE = {worker_pid}\n",
            api_run = toml_quote("printf 'api serving\\n'; echo $$ > \"$API_PID_FILE\"; exec sleep 60"),
            worker_run =
                toml_quote("printf 'worker up\\n'; echo $$ > \"$WORKER_PID_FILE\"; exec sleep 60"),
            api_pid = toml_quote(&api_pid.display().to_string()),
            worker_pid = toml_quote(&worker_pid.display().to_string()),
        );
        fs::write(checkout.join("effigy.toml"), manifest).expect("write session manifest");
        crate::compose_migration::migrate_declared(&checkout);
        Self {
            checkout,
            home,
            private_gateway: private_gateway.to_path_buf(),
            foreign_ca: foreign_ca.to_path_buf(),
            effects_path: effects.env_path.clone(),
            mkcert: effects.private_mkcert.clone(),
            effect_log: effects.log.clone(),
            mkcert_calls: effects.mkcert_calls.clone(),
            docker_log,
            healthy,
            api_pid,
            worker_pid,
        }
    }

    fn cleanup(&self) -> ManagedContainerCleanup {
        ManagedContainerCleanup {
            checkouts: vec![self.checkout.clone()],
            home: self.home.clone(),
            private_gateway: self.private_gateway.clone(),
            foreign_ca: self.foreign_ca.clone(),
            effects_path: self.effects_path.clone(),
            mkcert: self.mkcert.clone(),
            effect_log: self.effect_log.clone(),
            mkcert_calls: self.mkcert_calls.clone(),
            docker_log: self.docker_log.clone(),
        }
    }

    /// The headless session, logged where the test reads what it showed.
    fn session(&self, cleanup: &ManagedContainerCleanup, log: &Path) -> Command {
        let mut command = self.command(cleanup, &["dev", "--headless"]);
        command
            .env("FAKE_HEALTHY", &self.healthy)
            .stdout(Stdio::from(
                fs::File::create(log).expect("headless session log"),
            ))
            .stderr(Stdio::from(
                fs::File::create(log.with_extension("err")).expect("headless session errors"),
            ));
        command
    }

    /// This environment's lifecycle CLI. The Linux workspace artifact is not
    /// this fixture's subject: readiness probes exercise the exec path, and
    /// the environment stays plain because its declared workspace publishes
    /// no guest here.
    fn command(&self, cleanup: &ManagedContainerCleanup, args: &[&str]) -> Command {
        let mut command = fixture_task_command(&self.checkout, cleanup, args);
        command.env("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", "1");
        command
    }

    /// The environment's CLI with this fixture's own inputs, so its status and
    /// teardown resolve the same plain environment the session did.
    fn container_cli(
        &self,
        cleanup: &ManagedContainerCleanup,
        scope: &str,
        args: &[&str],
    ) -> Output {
        let mut command = container_command_for_env(&self.checkout, cleanup, "web");
        command
            .args(args)
            .env("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", "1");
        run_fixture_cli(scope, &mut command)
    }
}

fn assert_host_process_stopped(pid_file: &Path, report: &dyn Fn() -> String) {
    let pid: u32 = fs::read_to_string(pid_file)
        .expect("recorded host process pid")
        .trim()
        .parse()
        .expect("host process pid");
    let deadline = Instant::now() + Duration::from_secs(20);
    while effigy_process::process_is_running(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !effigy_process::process_is_running(pid),
        "host process {pid} outlived its session: {}",
        report()
    );
    println!(
        "[fixture] host process {pid} (from {}) exited",
        pid_file.display()
    );
}

/// Run one fixture CLI child, reporting its exact pid and exit: every process a
/// fixture starts leaves a receipt naming the pid and what became of it
/// (effigy#493).
fn run_fixture_cli(scope: &str, command: &mut Command) -> Output {
    // Capture the child's own output exactly as `output_owned` does, while
    // keeping the retained leader so its pid can be reported.
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = command.spawn_owned().expect("spawn fixture CLI");
    let pid = child.id();
    let output = child.wait_with_output().expect("wait for fixture CLI");
    println!(
        "[fixture] {scope}: pid {pid} exited ({}, code {:?})",
        output.status,
        output.status.code()
    );
    output
}

/// Start one private gateway for a plain-environment case, reporting the exact
/// pid and exit of the control command that prepares and starts it. Those cases
/// do not use the shared starter because their receipt names every child they
/// start (effigy#493).
fn start_plain_environment_gateway(
    fixture: &Path,
    effects: &HostEffectSentinels,
    foreign_ca: &Path,
    gateway_cleanup: &mut GatewayCleanup<'_>,
    scope: &str,
) -> PathBuf {
    let private_gateway = private_root(fixture, &format!("{}-gateway", scope.replace(' ', "-")));
    let tls = run_fixture_cli(
        &format!("{scope}: private gateway setup-tls"),
        &mut gateway_command(
            &private_gateway,
            "setup-tls",
            effects,
            Some(foreign_ca),
            &[],
        ),
    );
    assert!(
        tls.status.success(),
        "{scope}: private gateway setup-tls: {tls:?}"
    );
    let up = run_fixture_cli(
        &format!("{scope}: private gateway up"),
        &mut gateway_command(
            &private_gateway,
            "up",
            effects,
            Some(foreign_ca),
            &[
                "--dns-addr",
                "127.0.0.1:0",
                "--proxy-addr",
                "127.0.0.1:0",
                "--https-addr",
                "127.0.0.1:0",
            ],
        ),
    );
    assert!(up.status.success(), "{scope}: private gateway up: {up:?}");
    gateway_cleanup.track(&private_gateway);
    private_gateway
}

/// The pid a fixture private gateway recorded for its own daemon.
fn private_gateway_daemon_pid(root: &Path) -> u32 {
    let path = root.join("gateway.pid");
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("private gateway pid record {}: {error}", path.display()));
    raw.trim()
        .parse()
        .unwrap_or_else(|error| panic!("private gateway pid record {}: {error}", path.display()))
}

/// Stop one fixture private gateway through its own control path and prove the
/// exact daemon it recorded exited. The gateway is untracked afterwards so the
/// shared cleanup does not race a second `down` (effigy#493).
fn stop_private_gateway(
    gateway_cleanup: &mut GatewayCleanup<'_>,
    effects: &HostEffectSentinels,
    foreign_ca: &Path,
    root: &Path,
    scope: &str,
) {
    let pid = private_gateway_daemon_pid(root);
    let down = run_fixture_cli(
        &format!("{scope}: private gateway down"),
        &mut gateway_command(root, "down", effects, Some(foreign_ca), &[]),
    );
    assert!(
        down.status.success(),
        "{scope}: private gateway down failed: {}",
        String::from_utf8_lossy(&down.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while effigy_process::process_is_running(pid) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !effigy_process::process_is_running(pid),
        "{scope}: private gateway daemon {pid} outlived its down"
    );
    gateway_cleanup.untrack(root);
    println!("[fixture] {scope}: private gateway daemon {pid} exited");
}

/// Report the exact fixture PIDs the session's own log recorded — its
/// supervisor and every workload start — and prove each exited once the session
/// settled (effigy#493). Host processes are covered by their own pid files, so a
/// borrowed environment's still-running processes are never asserted stopped.
fn report_session_processes_absent(log: &Path, scope: &str) {
    let shown = fs::read_to_string(log).unwrap_or_default();
    let mut pids = Vec::new();
    for line in shown.lines() {
        let recorded = line
            .split_once("supervised by pid ")
            .map(|(_, rest)| rest.split_whitespace().next().unwrap_or_default())
            .or_else(|| {
                line.contains("[managed] started `")
                    .then(|| line.split_once("(pid ").map(|(_, rest)| rest))
                    .flatten()
                    .map(|rest| rest.split(')').next().unwrap_or_default())
            });
        if let Some(pid) = recorded
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .filter(|pid| !pids.contains(pid))
        {
            pids.push(pid);
        }
    }
    assert!(
        !pids.is_empty(),
        "{scope}: the session recorded no pid, so its cleanup cannot be proved"
    );
    for pid in pids {
        let deadline = Instant::now() + Duration::from_secs(20);
        while effigy_process::process_is_running(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !effigy_process::process_is_running(pid),
            "{scope}: fixture pid {pid} outlived its session"
        );
        println!("[fixture] {scope}: pid {pid} exited");
    }
}

/// effigy#322 acceptance, through the real binary: a plain `[tasks.dev]`
/// bound to a hybrid environment (one container service, two host processes)
/// shows both host processes and its workload in `--headless`, and closing it
/// stops everything the session started. No `*:tui` selector, no `concurrent`
/// entry per process, no wrapper task.
#[test]
fn managed_plain_environment_session_shows_host_processes_and_stops_them() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let private_gateway = start_plain_environment_gateway(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        "plain environment",
    );
    let plain =
        PlainEnvironmentFixture::build(fixture.path(), &effects, &private_gateway, &foreign_ca);
    let mut cleanup = plain.cleanup();
    let output_path = fixture.path().join("dev-headless.log");
    let report = || {
        format!(
            "stdout={} stderr={} docker={}",
            fs::read_to_string(&output_path).unwrap_or_default(),
            fs::read_to_string(output_path.with_extension("err")).unwrap_or_default(),
            fs::read_to_string(&plain.docker_log).unwrap_or_default()
        )
    };

    let dev = plain
        .session(&cleanup, &output_path)
        .spawn_owned()
        .expect("spawn managed session");
    let dev_pid = dev.id();

    // The session shows the environment's host processes, with their status
    // and their live output, and its own workload starts beside them. The
    // fake backend does not run the workload's command, so the workload is
    // proven by its start line.
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let shown = fs::read_to_string(&output_path).unwrap_or_default();
        let complete = ["[api] [host] running", "[worker] [host] running"]
            .iter()
            .all(|needle| shown.contains(needle))
            && shown.contains("api serving")
            && shown.contains("worker up")
            && shown.contains("[managed] started `dev`");
        if complete {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the session never showed its host processes and workload: {}",
            report()
        );
        thread::sleep(Duration::from_millis(50));
    }

    let stop = run_fixture_cli(
        "plain environment dev stop",
        &mut plain.command(&cleanup, &["dev", "stop"]),
    );
    assert_success(stop);
    let status = dev.wait_with_output().expect("wait for the session client");
    assert!(
        status.status.success(),
        "the stopped session did not exit cleanly: {}",
        report()
    );
    println!(
        "[fixture] plain environment session client: pid {dev_pid} exited ({})",
        status.status
    );
    report_session_processes_absent(&output_path, "plain environment");

    for pid_file in [&plain.api_pid, &plain.worker_pid] {
        assert_host_process_stopped(pid_file, &report);
    }
    let status_json =
        plain.container_cli(&cleanup, "plain environment status", &["status", "--json"]);
    assert!(
        status_json.status.success(),
        "container status failed: {}",
        String::from_utf8_lossy(&status_json.stderr)
    );
    let stopped: Value =
        serde_json::from_slice(&status_json.stdout).expect("container status json");
    assert_eq!(
        stopped["result"]["environment"]["record"]["state"].as_str(),
        Some("stopped"),
        "the environment the session started was not brought down: {stopped}"
    );
    for process in stopped["result"]["host_processes"]
        .as_array()
        .expect("host process rows")
    {
        assert_eq!(
            process["state"].as_str(),
            Some("closed"),
            "the environment's host processes are stopped: {process}"
        );
    }
    cleanup.checkouts.clear();
    stop_private_gateway(
        &mut gateway_cleanup,
        &effects,
        &foreign_ca,
        &private_gateway,
        "plain environment",
    );
}

/// The same session over an environment an explicit `container up` already
/// started: it borrows it, and closing the session leaves the environment and
/// its host processes running (contract 053 §5). Placement is the
/// environment's property, so a container placement behaves the same way.
#[test]
fn managed_plain_environment_session_leaves_a_borrowed_environment_running() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let private_gateway = start_plain_environment_gateway(
        fixture.path(),
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        "borrowed plain environment",
    );
    let plain =
        PlainEnvironmentFixture::build(fixture.path(), &effects, &private_gateway, &foreign_ca);
    let cleanup = plain.cleanup();
    let report = || {
        format!(
            "docker={} api={}",
            fs::read_to_string(&plain.docker_log).unwrap_or_default(),
            fs::read_to_string(&plain.api_pid).unwrap_or_default()
        )
    };

    let up = run_fixture_cli(
        "borrowed plain environment container up",
        plain
            .command(&cleanup, &["container", "up", "--detach"])
            .env("FAKE_HEALTHY", &plain.healthy),
    );
    assert_success(up);
    wait_for_path_exists(&plain.api_pid, Duration::from_secs(60), "the host process");

    let output_path = fixture.path().join("borrowed-headless.log");
    let dev = plain
        .session(&cleanup, &output_path)
        .spawn_owned()
        .expect("spawn managed session");
    let dev_pid = dev.id();
    let deadline = Instant::now() + Duration::from_secs(120);
    while !fs::read_to_string(&output_path)
        .unwrap_or_default()
        .contains("[managed] started `dev`")
    {
        assert!(
            Instant::now() < deadline,
            "the session never started: {}",
            fs::read_to_string(&output_path).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(50));
    }
    let stop = run_fixture_cli(
        "borrowed plain environment dev stop",
        &mut plain.command(&cleanup, &["dev", "stop"]),
    );
    assert_success(stop);
    let status = dev.wait_with_output().expect("wait for the session client");
    assert!(
        status.status.success(),
        "the stopped session did not exit cleanly: {}",
        fs::read_to_string(&output_path).unwrap_or_default()
    );
    println!(
        "[fixture] borrowed plain environment session client: pid {dev_pid} exited ({})",
        status.status
    );
    report_session_processes_absent(&output_path, "borrowed plain environment");

    let api: u32 = fs::read_to_string(&plain.api_pid)
        .expect("recorded host process pid")
        .trim()
        .parse()
        .expect("host process pid");
    assert!(
        effigy_process::process_is_running(api),
        "a borrowed environment's host process survived the session's stop: {}",
        report()
    );
    println!(
        "[fixture] borrowed plain environment host process {api} keeps running after the session's stop"
    );
    let status_json = plain.container_cli(
        &cleanup,
        "borrowed plain environment status",
        &["status", "--json"],
    );
    assert!(
        status_json.status.success(),
        "container status failed: {}",
        String::from_utf8_lossy(&status_json.stderr)
    );
    let borrowed: Value =
        serde_json::from_slice(&status_json.stdout).expect("container status json");
    assert_eq!(
        borrowed["result"]["runtime_running"].as_bool(),
        Some(true),
        "the borrowed environment is left running: {borrowed}"
    );
    assert_eq!(
        borrowed["result"]["environment"]["record"]["state"].as_str(),
        Some("active"),
        "the borrowed environment keeps its active record: {borrowed}"
    );
    for process in borrowed["result"]["host_processes"]
        .as_array()
        .expect("host process rows")
    {
        assert_eq!(
            process["state"].as_str(),
            Some("running"),
            "a borrowed environment's host process keeps running: {process}"
        );
    }
    let down = plain.container_cli(
        &cleanup,
        "borrowed plain environment down",
        &["down", "--json"],
    );
    assert_success(down);
    for pid_file in [&plain.api_pid, &plain.worker_pid] {
        assert_host_process_stopped(pid_file, &report);
    }
    stop_private_gateway(
        &mut gateway_cleanup,
        &effects,
        &foreign_ca,
        &private_gateway,
        "borrowed plain environment",
    );
}

/// A foreign route owner still refuses before any effect.
#[test]
fn container_hybrid_environment_switch_hands_the_whole_environment_over() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_switch_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);
    let routes_path = private_gateway.join("routes.json");

    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout).expect("switch checkout");
    fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n    ports:\n      - \"127.0.0.1:48081:80\"\n",
    )
    .expect("write fixture compose file");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"stack\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Switch Fixture"]);
    git(
        &checkout,
        &["config", "user.email", "switch-fixture@example.invalid"],
    );
    git(&checkout, &["add", "compose.yml", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);
    let checkout = checkout.canonicalize().expect("canonical switch checkout");

    let control = fixture.path().join("switch-control");
    fs::create_dir(&control).expect("listener control directory");
    let child_binary = std::env::current_exe().expect("integration test binary");
    let listener_env = format!(
        "FIXTURE_BINARY = {}\nFIXTURE_BODY = \"hybrid-body\"\nFIXTURE_PREVIOUS_PORT_FILE = {}\nFIXTURE_RESTART_FILE = {}\nFIXTURE_PAUSED_FILE = {}\nFIXTURE_CONTINUE_FILE = {}\nFIXTURE_READINESS_REFUSED_FILE = {}\n",
        toml_quote(&child_binary.display().to_string()),
        toml_quote(&control.join("previous-port").display().to_string()),
        toml_quote(&control.join("restart").display().to_string()),
        toml_quote(&control.join("listener-paused").display().to_string()),
        toml_quote(&control.join("continue-exit").display().to_string()),
        toml_quote(&control.join("readiness-refused").display().to_string()),
    );
    let manifest = format!(
        "[containers]\ndefault = \"stack\"\n\n\
[containers.stack]\ndriver = \"colima\"\nprofile = \"switch\"\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n\
[containers.stack.dns]\nroutes = [{{ domain = \"switch.test\", port = 80, service = \"app\" }}]\n\n\
[containers.hybrid]\ndriver = \"colima\"\nprofile = \"switch\"\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n\
[[containers.hybrid.host_processes]]\nname = \"app\"\nrun = \"exec \\\"$FIXTURE_BINARY\\\" --ignored --exact managed_listener_fixture_child --nocapture\"\nrestart = \"never\"\n\n\
[containers.hybrid.host_processes.env]\n{listener_env}\n\
[containers.hybrid.host_processes.listener]\nbind = \"127.0.0.1:0\"\n\n\
[containers.hybrid.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n\n\
[containers.hybrid.host_processes.listener.route]\ndomain = \"switch.test\"\n"
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write switch manifest");
    crate::compose_migration::migrate_declared(&checkout);

    let stack_project = effigy_containers::load_container_policy(&checkout, Some("stack"))
        .expect("stack policy")
        .project_name;
    let hybrid_project = effigy_containers::load_container_policy(&checkout, Some("hybrid"))
        .expect("hybrid policy")
        .project_name;
    // The scope token must exist before the proofs are written, so the
    // ownership labels match what the activation flow resolves later.
    // A primary checkout is unscoped: like the shared fixture helpers, the
    // proof carries the scope label only when this checkout resolves one.
    let scope_token = effigy_core::worktree_scope::load_or_create(&checkout)
        .expect("checkout scope")
        .map(|token| token.trim().to_owned());
    let state = fixture.path().join("switch-docker-state");
    fs::create_dir(&state).expect("switch docker state directory");
    for project in [&stack_project, &hybrid_project] {
        let container = format!("{project}-app-1");
        fs::write(
            state.join(format!("ps-{project}.txt")),
            format!(
                "{container}\tUp 1 minute\t127.0.0.1:48081->80/tcp\t{project}\t{}\tapp\tFalse\n",
                checkout.display()
            ),
        )
        .expect("write ps row");
        let labels = serde_json::json!({
            "com.docker.compose.project": project,
            "com.docker.compose.service": "app",
            "com.docker.compose.oneoff": "False",
            "com.effigy.checkout": checkout,
        });
        let labels = if let Some(token) = &scope_token {
            let mut labels = labels.as_object().expect("labels object").clone();
            labels.insert(
                "com.effigy.scope".to_owned(),
                serde_json::Value::String(token.clone()),
            );
            serde_json::Value::Object(labels)
        } else {
            labels
        };
        let proof = serde_json::json!([{
            "Id": "a".repeat(64),
            "Name": format!("/{container}"),
            "State": {"Status": "running", "Running": true},
            "Config": {"Labels": labels},
            "NetworkSettings": {"Ports": {
                "80/tcp": [{"HostIp": "127.0.0.1", "HostPort": "48081"}]
            }},
        }]);
        fs::write(
            state.join(format!("inspect-{container}.json")),
            serde_json::to_vec(&proof).expect("proof json"),
        )
        .expect("write owned proof");
    }

    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };

    let container = |env: &str| {
        let policy = effigy_containers::load_container_policy(&checkout, Some(env))
            .expect("switch env policy");
        let mut command = Command::new(EFFIGY);
        command
            .env("FAKE_OWNED_STATE", &state)
            .args(["container", env])
            .current_dir(&checkout)
            .env("HOME", &cleanup.home)
            .env("EFFIGY_TEST_CONTAINERS_HOME", cleanup.home.join(".effigy"))
            .env("PATH", &cleanup.effects_path)
            .env("EFFIGY_COMPOSE_BACKEND", "docker")
            .env(
                effigy_gateway::private_state::PRIVATE_STATE_ROOT_ENV,
                &cleanup.private_gateway,
            )
            .env("EFFIGY_GATEWAY_MKCERT_BIN", &cleanup.mkcert)
            .env("EFFECT_LOG", &cleanup.effect_log)
            .env("MKCERT_CALLS", &cleanup.mkcert_calls)
            .env("CAROOT", &cleanup.foreign_ca)
            .env("FOREIGN_CAROOT", &cleanup.foreign_ca)
            .env("FAKE_DOCKER_LOG", &cleanup.docker_log);
        let _ = policy;
        command
    };
    let switch_up = |env: &str| {
        let output = container(env)
            .args(["up", "--detach"])
            .output_owned()
            .expect("run switch container up");
        assert!(
            output.status.success(),
            "`container {env} up --detach` must succeed without refusal: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let active = |project: &str| state.join(format!("active-{project}")).exists();
    let route_source = |domain: &str| {
        RouteTable::load(&routes_path)
            .expect("route table")
            .lookup(domain)
            .map(|route| route.source)
    };
    let route_owner_environment = |domain: &str| -> Option<String> {
        RouteTable::load(&routes_path)
            .expect("route table")
            .lookup(domain)
            .and_then(|route| route.managed_listener.clone())
            .map(|owner| owner.owner)
    };

    // Round trips: stack (container) live -> hybrid up -> stack up, three times.
    for round in 1..=3 {
        eprintln!("gateway switch round {round}: stack up");
        let stack_up = switch_up("stack");
        assert!(
            !stack_up.contains("[handover]"),
            "the first bring-up has nothing to hand over: {stack_up}"
        );
        assert!(active(&stack_project), "stack's containers are live");
        assert_eq!(
            route_source("switch.test"),
            Some(RouteSource::Container),
            "stack holds the domain as a container route"
        );

        // Hybrid up hands the whole stack environment over: containers stopped,
        // container route taken by the listener, data kept.
        eprintln!("gateway switch round {round}: hybrid up");
        let hybrid_up = switch_up("hybrid");
        assert_eq!(
            hybrid_up.matches("[handover]").count(),
            1,
            "one handover line: {hybrid_up}"
        );
        assert!(
            hybrid_up.contains("stopping environment `stack`"),
            "{hybrid_up}"
        );
        assert!(
            !active(&stack_project),
            "the handed-over stack containers are stopped"
        );
        assert!(active(&hybrid_project), "hybrid's containers are live");
        assert_eq!(
            route_source("switch.test"),
            Some(RouteSource::Task),
            "the live hybrid listener holds the domain"
        );
        let owner = route_owner_environment("switch.test").expect("managed listener owner");
        assert_eq!(
            owner.split('|').nth(1),
            Some("hybrid"),
            "the listener owner names the hybrid environment: {owner}"
        );
        assert!(owner.ends_with("|app"), "{owner}");

        // Stack up takes the domain back from the live listener without
        // refusing: the whole hybrid environment is handed over first.
        eprintln!("gateway switch round {round}: stack return");
        let back = switch_up("stack");
        assert_eq!(
            back.matches("[handover]").count(),
            1,
            "one handover line: {back}"
        );
        assert!(back.contains("stopping environment `hybrid`"), "{back}");
        assert!(
            !active(&hybrid_project),
            "the handed-over hybrid containers are stopped"
        );
        assert!(active(&stack_project), "stack's containers are live again");
        assert_eq!(
            route_source("switch.test"),
            Some(RouteSource::Container),
            "stack holds the domain again, with no orphan listener route"
        );
    }

    // The handover keeps every volume: no `-v` teardown ever ran.
    let log = fs::read_to_string(&docker_log).expect("docker fixture log");
    assert!(
        !log.contains(" down -v") && !log.contains("down --volumes"),
        "the handover never removes volumes: {log}"
    );
    assert!(
        log.contains(&format!("-p {stack_project}"))
            || log.contains(&format!("--project-name {stack_project}")),
        "the stack project was torn down in its own project: {log}"
    );
    assert!(
        log.contains(&format!("-p {hybrid_project}"))
            || log.contains(&format!("--project-name {hybrid_project}")),
        "the hybrid project was torn down in its own project: {log}"
    );

    // A foreign checkout holding the domain refuses before any effect: both
    // environments stay exactly as they were.
    let foreign = fixture.path().join("foreign-checkout");
    fs::create_dir_all(&foreign).expect("foreign checkout dir");
    let foreign_scope = effigy_core::worktree_scope::load_or_create(&foreign)
        .expect("foreign scope")
        .unwrap_or_else(|| "main".to_owned());
    let _keep_foreign_scope = foreign_scope;
    // A foreign checkout that still serves the domain refuses the handover.
    let manifest = fs::read_to_string(checkout.join("effigy.toml")).unwrap();
    fs::write(
        checkout.join("effigy.toml"),
        manifest.replace("switch.test", "foreign-switch.test"),
    )
    .unwrap();
    let foreign_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("foreign listener");
    let foreign_target = foreign_listener
        .local_addr()
        .expect("foreign listener address")
        .to_string();
    effigy_gateway::registration::register_route(
        &routes_path,
        &effigy_gateway::registration::RouteRegistration {
            domain: "foreign-switch.test".to_owned(),
            target: Some(foreign_target.clone()),
            dns_ip: None,
            tcp_port: None,
            tcp_target: None,
            tls: false,
            project_path: foreign.display().to_string(),
            source: RouteSource::Container,
        },
    )
    .expect("register foreign route");
    let refused = container("hybrid")
        .args(["up", "--detach"])
        .output_owned()
        .expect("run refused hybrid up");
    assert!(
        !refused.status.success(),
        "a foreign route owner must refuse: {} {}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    let rendered = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        rendered.contains("switch.test"),
        "the refusal names the held domain: {rendered}"
    );
    assert!(
        active(&stack_project),
        "the refused handover leaves the live environment untouched"
    );
    assert!(
        !active(&hybrid_project),
        "the refused handover starts nothing"
    );
    drop(foreign_listener);

    // Leave the checkout stopped: idempotent downs stop any live environment.
    for env in ["stack", "hybrid"] {
        let _ = container(env)
            .args(["down", "--json"])
            .output_owned()
            .expect("run switch container down");
    }
}

/// One fake Docker project's live service rows: (service, full id, published
/// container ports).
type ServiceRows<'a> = (&'a String, Vec<(&'static str, &'static str, Vec<u16>)>);

/// A scoped (ephemeral) clone must admit and publish its first detached `up`
/// of an environment with a managed host listener without refusal: the #196
/// regression refused every such environment there. The stack ↔ hybrid
/// handover round trip also runs in the scoped checkout, including the live
/// reverse transition (hybrid running → stack up, no manual down). Both
/// environments use the bundle-driven generated compose shape a published
/// consumer reference repo uses.
#[test]
fn container_scoped_clone_first_listener_up_and_switch_round_trip_hands_over() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_switch_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let guest_adapter = write_switch_fake_guest(fixture.path());
    let local_host = seed_local_effigy_host(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);
    let routes_path = private_gateway.join("routes.json");

    let bundle_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/effigy-manifest/tests/fixtures/workspace-app-bundle");
    copy_dir_all(&bundle_src, &fixture.path().join("bundles/workspace-app"));
    seed_bundle_pinned_sources(fixture.path());

    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout).expect("switch checkout");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"stack\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Switch Fixture"]);
    git(
        &checkout,
        &["config", "user.email", "switch-fixture@example.invalid"],
    );
    git(&checkout, &["add", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);
    // The checkout is an ephemeral-scoped clone: like Nucleus task workspaces.
    git(&checkout, &["config", "effigy.runtimeScope", "ephemeral"]);
    let checkout = checkout.canonicalize().expect("canonical switch checkout");

    let control = fixture.path().join("switch-control");
    fs::create_dir(&control).expect("listener control directory");
    let child_binary = std::env::current_exe().expect("integration test binary");
    let listener_env = format!(
        "FIXTURE_BINARY = {}\nFIXTURE_BODY = \"hybrid-body\"\nFIXTURE_PREVIOUS_PORT_FILE = {}\nFIXTURE_RESTART_FILE = {}\nFIXTURE_PAUSED_FILE = {}\nFIXTURE_CONTINUE_FILE = {}\nFIXTURE_READINESS_REFUSED_FILE = {}\n",
        toml_quote(&child_binary.display().to_string()),
        toml_quote(&control.join("previous-port").display().to_string()),
        toml_quote(&control.join("restart").display().to_string()),
        toml_quote(&control.join("listener-paused").display().to_string()),
        toml_quote(&control.join("continue-exit").display().to_string()),
        toml_quote(&control.join("readiness-refused").display().to_string()),
    );
    let manifest = format!(
        "[bundle]\nbase = {{ type = \"path\", dir = \"../bundles/workspace-app\" }}\nhost = \"switch.test\"\nproject_name = \"scoped-reference-dev\"\nworkspace_subdir = \"scoped-reference\"\ndatabases = [\"acme\"]\n\n\
[containers.stack.dns]\nroutes = [{{ domain = \"switch.test\", tls = true, port = 41003, service = \"workspace\" }}]\n\n\
[containers.hybrid]\nprimary_service = \"workspace\"\nstartup = \"detached\"\nworking_dir = \"/workspace-root/scoped-reference\"\n\n\
[containers.hybrid.services.workspace]\ncatalog = \"workspace-rust-bun\"\nworking_subdir = \"scoped-reference\"\nhost_ports = [\"41003:41003\"]\n\n\
[[containers.hybrid.host_processes]]\nname = \"app\"\nrun = \"exec \\\"$FIXTURE_BINARY\\\" --ignored --exact managed_listener_fixture_child --nocapture\"\nrestart = \"never\"\n\n\
[containers.hybrid.host_processes.env]\n{listener_env}\
[containers.hybrid.host_processes.listener]\nbind = \"127.0.0.1:0\"\n\n\
[containers.hybrid.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n\n\
[containers.hybrid.host_processes.listener.route]\ndomain = \"switch.test\"\n"
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write switch manifest");
    crate::compose_migration::migrate_declared(&checkout);

    effigy_core::worktree_scope::prepare_checkout_token(&checkout).expect("fixture identity");
    let stack_policy =
        effigy_containers::load_container_policy(&checkout, Some("stack")).expect("stack policy");
    let hybrid_policy =
        effigy_containers::load_container_policy(&checkout, Some("hybrid")).expect("hybrid policy");
    let stack_project = stack_policy.project_name.clone();
    let hybrid_project = hybrid_policy.project_name.clone();
    let stack_domain = stack_policy.dns_routes[0].domain.clone();
    let hybrid_listener_domain = hybrid_policy
        .host_processes
        .iter()
        .find_map(|process| process.listener.as_ref())
        .expect("hybrid listener")
        .route_domain
        .clone();
    assert_eq!(
        stack_domain, hybrid_listener_domain,
        "both environments claim the same (scoped) domain"
    );
    // The scope token must exist before the proofs are written, so the
    // ownership labels match what the activation flow resolves later.
    let scope_token = effigy_core::worktree_scope::load_or_create(&checkout)
        .expect("checkout scope")
        .expect("an ephemeral clone is runtime-scoped");
    let scope_token = scope_token.trim().to_owned();
    let state = fixture.path().join("switch-docker-state");
    fs::create_dir(&state).expect("switch docker state directory");
    // One published loopback binding per declared container port, so every
    // route the bundle declares can resolve its runtime target. The stack
    // environment declares the full bundle service set; the hybrid twin only
    // declares the workspace service, and its rows stay within that.
    let workspace = (
        "workspace",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        vec![41001, 41002, 41003],
    );
    let postgres = (
        "postgres",
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
        vec![5432],
    );
    let silo = (
        "silo",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        vec![9000, 9001],
    );
    let dbgate = (
        "dbgate",
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
        vec![3000],
    );
    let mailpit = (
        "mailpit",
        "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
        vec![1025, 8025],
    );
    let project_services: [ServiceRows; 2] = [
        (
            &stack_project,
            vec![
                workspace.clone(),
                postgres.clone(),
                silo.clone(),
                dbgate.clone(),
                mailpit.clone(),
            ],
        ),
        (&hybrid_project, vec![workspace.clone()]),
    ];
    for (project, services) in project_services {
        let mut ps_rows = String::new();
        for (service, id, ports) in services {
            let container = format!("{project}-{service}-1");
            let bindings = ports
                .iter()
                .map(|port| format!("127.0.0.1:{port}->{port}/tcp"))
                .collect::<Vec<_>>()
                .join(", ");
            ps_rows.push_str(&format!(
                "{container}\tUp 1 minute\t{bindings}\t{project}\t{}\t{service}\tFalse\n",
                checkout.display()
            ));
            let inspect_ports = ports
                .iter()
                .map(|port| {
                    (
                        format!("{port}/tcp"),
                        serde_json::json!([{"HostIp": "127.0.0.1", "HostPort": port.to_string()}]),
                    )
                })
                .collect::<serde_json::Map<String, Value>>();
            let labels = serde_json::json!({
                "com.docker.compose.project": project,
                "com.docker.compose.service": service,
                "com.docker.compose.oneoff": "False",
                "com.effigy.checkout": checkout,
                "com.effigy.scope": scope_token,
            });
            let proof = serde_json::json!([{
                "Id": id,
                "Name": format!("/{container}"),
                "State": {"Status": "running", "Running": true},
                "Config": {"Labels": labels},
                "NetworkSettings": {"Ports": inspect_ports},
            }]);
            fs::write(
                state.join(format!("inspect-{container}.json")),
                serde_json::to_vec(&proof).expect("proof json"),
            )
            .expect("write owned proof");
        }
        fs::write(state.join(format!("ps-{project}.txt")), ps_rows).expect("write ps rows");
    }

    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };

    let container = |env: &str| {
        // This run's own build, at the checkout-shaped private host where the
        // local guest artifact and its producer receipts live.
        let mut command = Command::new(&local_host.binary);
        command
            .env("FAKE_OWNED_STATE", &state)
            .env("FAKE_GUEST_ADAPTER", &guest_adapter)
            .env("FAKE_GUEST_ROOT", fixture.path().join("guest"))
            .env_remove("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF")
            .env("EFFIGY_WORKSPACE_EFFIGY_ARTIFACT_SOURCE", "local")
            .args(["container", env])
            .current_dir(&checkout)
            .env("HOME", &cleanup.home)
            .env("EFFIGY_TEST_CONTAINERS_HOME", cleanup.home.join(".effigy"))
            .env("PATH", &cleanup.effects_path)
            .env("EFFIGY_COMPOSE_BACKEND", "docker")
            .env(
                effigy_gateway::private_state::PRIVATE_STATE_ROOT_ENV,
                &cleanup.private_gateway,
            )
            .env("EFFIGY_GATEWAY_MKCERT_BIN", &cleanup.mkcert)
            .env("EFFECT_LOG", &cleanup.effect_log)
            .env("MKCERT_CALLS", &cleanup.mkcert_calls)
            .env("CAROOT", &cleanup.foreign_ca)
            .env("FOREIGN_CAROOT", &cleanup.foreign_ca)
            .env("FAKE_DOCKER_LOG", &cleanup.docker_log)
            .env("EFFIGY_DEBUG_DETACHED_VERIFY", "1")
            .env("EFFIGY_EXECUTABLE", &local_host.binary);
        command
    };
    let switch_up = |env: &str| {
        let output = container(env)
            .args(["up", "--detach"])
            .output_owned()
            .expect("run switch container up");
        if !output.status.success() {
            let table = RouteTable::load(&routes_path)
                .map(|table| format!("{table:?}"))
                .unwrap_or_else(|error| error.to_string());
            let markers: Vec<String> = fs::read_dir(&state)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            panic!(
                "`container {env} up --detach` refused: stdout={} stderr={}\\nroutes={table}\\nstate markers={markers:?}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            );
        }
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let active = |project: &str| state.join(format!("active-{project}")).exists();
    let route_source = |domain: &str| {
        RouteTable::load(&routes_path)
            .expect("route table")
            .lookup(domain)
            .map(|route| route.source)
    };
    let route_owner_environment = |domain: &str| -> Option<String> {
        RouteTable::load(&routes_path)
            .expect("route table")
            .lookup(domain)
            .and_then(|route| route.managed_listener.clone())
            .map(|owner| owner.owner)
    };

    // The very first bring-up in this scoped clone is the listener
    // environment: nothing is live, so nothing is handed over, and the
    // detached activation must admit and publish without refusal.
    let hybrid_up = switch_up("hybrid");
    assert!(
        !hybrid_up.contains("[handover]"),
        "the first bring-up has nothing to hand over: {hybrid_up}"
    );
    assert!(active(&hybrid_project), "hybrid's containers are live");
    assert_eq!(
        route_source(&hybrid_listener_domain),
        Some(RouteSource::Task),
        "the live hybrid listener holds the domain"
    );
    assert_eq!(
        route_owner_environment(&hybrid_listener_domain)
            .as_deref()
            .and_then(|owner| owner.split('|').nth(1))
            .map(str::to_owned),
        Some("hybrid".to_owned()),
        "the listener owner names the hybrid environment"
    );

    // The live reverse transition: hybrid is running and stack comes up with
    // no manual down. The whole hybrid environment is handed over first.
    let stack_up = switch_up("stack");
    assert_eq!(
        stack_up.matches("[handover]").count(),
        1,
        "one handover line: {stack_up}"
    );
    assert!(
        stack_up.contains("stopping environment `hybrid`"),
        "{stack_up}"
    );
    assert!(
        !active(&hybrid_project),
        "the handed-over hybrid containers are stopped"
    );
    assert!(active(&stack_project), "stack's containers are live");
    assert_eq!(
        route_source(&stack_domain),
        Some(RouteSource::Container),
        "stack holds the domain again, with no orphan listener route"
    );

    // And back: stack live -> hybrid up hands the whole stack environment
    // over, so the scoped round trip works in both directions.
    let back = switch_up("hybrid");
    assert_eq!(
        back.matches("[handover]").count(),
        1,
        "one handover line: {back}"
    );
    assert!(back.contains("stopping environment `stack`"), "{back}");
    assert!(
        !active(&stack_project),
        "the handed-over stack containers are stopped"
    );
    assert!(
        active(&hybrid_project),
        "hybrid's containers are live again"
    );
    assert_eq!(
        route_source(&hybrid_listener_domain),
        Some(RouteSource::Task),
        "the live hybrid listener holds the domain again"
    );

    // The handover keeps every volume: no `-v` teardown ever ran.
    let log = fs::read_to_string(&docker_log).expect("docker fixture log");
    assert!(
        !log.contains(" down -v") && !log.contains("down --volumes"),
        "the handover never removes volumes: {log}"
    );

    // Leave the checkout stopped: idempotent downs stop any live environment.
    for env in ["stack", "hybrid"] {
        let _ = container(env)
            .args(["down", "--json"])
            .output_owned()
            .expect("run switch container down");
    }
}

/// The headless managed `dev:container` lifecycle — the path Acowtancy's
/// adoption proof (#625) drove — must publish its environment's routes in a
/// scoped `data_from` clone and hand the environment over to a following
/// hybrid `up` (#195). While the lifecycle runs, the managed shell and exec
/// readiness probes resolve the same container policy once per second, so the
/// test also hammers policy resolution concurrently: a truncating rewrite of
/// the admitted runtime Compose inputs tore them under that race and the
/// strict publication verify refused (#197). Deterministic bounded policy
/// loads stand in for the probes; the teardown keeps volumes.
#[test]
fn container_headless_managed_lifecycle_publishes_routes_in_scoped_data_from_clone() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_switch_fake_docker(&docker_dir.join("docker"));

    // A short private HOME: the run's control socket path must fit the
    // platform's Unix socket limit.
    let short_home =
        effigy_test_support::Fixture::short_home("e235g.").expect("short private home");
    let home = short_home.path().to_path_buf();
    let guest_adapter = write_switch_fake_guest(fixture.path());
    let local_host = seed_local_effigy_host(fixture.path());
    // Managed process commands run through `sh -lc`, whose login profile
    // reorders PATH behind the developer's real docker; the fixture home's
    // profile pins the sentinel docker first for every spawned shell.
    fs::write(
        home.join(".profile"),
        format!("PATH='{}':$PATH\nexport PATH\n", docker_dir.display()),
    )
    .expect("write fixture login profile");
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);
    let routes_path = private_gateway.join("routes.json");

    let bundle_src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/effigy-manifest/tests/fixtures/workspace-app-bundle");
    copy_dir_all(&bundle_src, &fixture.path().join("bundles/workspace-app"));
    // The bundle declares pinned sibling sources. Seed their working copies,
    // as a consumer of that bundle has them, so this private fixture never
    // needs the network or credentials to reach them.
    seed_bundle_pinned_sources(fixture.path());

    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout).expect("managed clone checkout");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"stack\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Managed Clone Fixture"]);
    git(
        &checkout,
        &[
            "config",
            "user.email",
            "managed-clone-fixture@example.invalid",
        ],
    );
    git(&checkout, &["add", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);
    git(&checkout, &["config", "effigy.runtimeScope", "ephemeral"]);
    let checkout = checkout.canonicalize().expect("canonical managed clone");

    let manifest = "\
[bundle]\nbase = { type = \"path\", dir = \"../bundles/workspace-app\" }\nhost = \"managed.test\"\nproject_name = \"managed-clone-dev\"\nworkspace_subdir = \"managed-reference\"\ndatabases = [\"acme\"]\n\n\
[containers.hybrid]\ndata_from = \"stack\"\nprimary_service = \"workspace\"\nstartup = \"detached\"\nworking_dir = \"/workspace-root/managed-reference\"\n\n\
[containers.hybrid.services.workspace]\ncatalog = \"workspace-rust-bun\"\nworking_subdir = \"managed-reference\"\nhost_ports = [\"41003:41003\"]\n\n\
[containers.hybrid.dns]\nroutes = [{ domain = \"managed.test\", tls = true, port = 41003, service = \"workspace\" }]\n\n\
[tasks.\"dev:container\"]\nmode = \"tui\"\ncontainer_lifecycle = true\ngateway = true\nhealth_wait = false\nconcurrent = [\n  { role = \"shell\", service = \"workspace\", start = 2 },\n  { role = \"lifecycle\", start = 1 },\n]\n";
    fs::write(checkout.join("effigy.toml"), manifest).expect("write managed clone manifest");
    crate::compose_migration::migrate_declared(&checkout);

    effigy_core::worktree_scope::prepare_checkout_token(&checkout).expect("fixture identity");
    let stack_policy =
        effigy_containers::load_container_policy(&checkout, Some("stack")).expect("stack policy");
    let hybrid_policy = effigy_containers::load_container_policy(&checkout, Some("hybrid"))
        .expect("hybrid policy with data_from");
    assert_eq!(
        hybrid_policy.data_from.as_deref(),
        Some("stack"),
        "the fixture is a data_from pair"
    );
    let stack_project = stack_policy.project_name.clone();
    let hybrid_project = hybrid_policy.project_name.clone();
    let managed_domain = stack_policy.dns_routes[0].domain.clone();
    let scope_token = effigy_core::worktree_scope::load_or_create(&checkout)
        .expect("checkout scope")
        .expect("an ephemeral clone is runtime-scoped");
    let scope_token = scope_token.trim().to_owned();
    let state = fixture.path().join("managed-docker-state");
    fs::create_dir(&state).expect("managed docker state directory");

    let workspace = (
        "workspace",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        vec![41001, 41002, 41003],
    );
    let postgres = (
        "postgres",
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
        vec![5432],
    );
    let silo = (
        "silo",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        vec![9000, 9001],
    );
    let dbgate = (
        "dbgate",
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
        vec![3000],
    );
    let mailpit = (
        "mailpit",
        "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
        vec![1025, 8025],
    );
    let project_services: [ServiceRows; 2] = [
        (
            &stack_project,
            vec![
                workspace.clone(),
                postgres.clone(),
                silo.clone(),
                dbgate.clone(),
                mailpit.clone(),
            ],
        ),
        (&hybrid_project, vec![workspace.clone()]),
    ];
    for (project, services) in project_services {
        let mut ps_rows = String::new();
        for (service, id, ports) in services {
            let container = format!("{project}-{service}-1");
            let bindings = ports
                .iter()
                .map(|port| format!("127.0.0.1:{port}->{port}/tcp"))
                .collect::<Vec<_>>()
                .join(", ");
            ps_rows.push_str(&format!(
                "{container}\tUp 1 minute\t{bindings}\t{project}\t{}\t{service}\tFalse\n",
                checkout.display()
            ));
            let inspect_ports = ports
                .iter()
                .map(|port| {
                    (
                        format!("{port}/tcp"),
                        serde_json::json!([{"HostIp": "127.0.0.1", "HostPort": port.to_string()}]),
                    )
                })
                .collect::<serde_json::Map<String, Value>>();
            let labels = serde_json::json!({
                "com.docker.compose.project": project,
                "com.docker.compose.service": service,
                "com.docker.compose.oneoff": "False",
                "com.effigy.checkout": checkout,
                "com.effigy.scope": scope_token,
            });
            let proof = serde_json::json!([{
                "Id": id,
                "Name": format!("/{container}"),
                "State": {"Status": "running", "Running": true},
                "Config": {"Labels": labels},
                "NetworkSettings": {"Ports": inspect_ports},
            }]);
            fs::write(
                state.join(format!("inspect-{container}.json")),
                serde_json::to_vec(&proof).expect("proof json"),
            )
            .expect("write owned proof");
        }
        fs::write(state.join(format!("ps-{project}.txt")), ps_rows).expect("write ps rows");
    }

    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };

    // Deterministic DNS rendering across the test process and the CLI
    // children: an empty COLIMA_HOME makes every policy resolution use the
    // fallback resolver list, so the admitted DNS override never depends on
    // the developer's Colima configuration.
    let colima_home = fixture.path().join("empty-colima-home");
    fs::create_dir(&colima_home).expect("empty colima home");
    let containers_home = cleanup.home.join(".effigy");
    let _env = env_test_support::EnvGuard::set_many(&[
        ("COLIMA_HOME", Some(colima_home.as_os_str())),
        (
            "EFFIGY_TEST_CONTAINERS_HOME",
            Some(containers_home.as_os_str()),
        ),
        ("HOME", Some(cleanup.home.as_os_str())),
    ]);

    let managed_env = |command: &mut Command| {
        command
            .env("FAKE_OWNED_STATE", &state)
            .env("FAKE_GUEST_ADAPTER", &guest_adapter)
            .env("FAKE_GUEST_ROOT", fixture.path().join("guest"))
            .env_remove("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF")
            .env("EFFIGY_WORKSPACE_EFFIGY_ARTIFACT_SOURCE", "local")
            .current_dir(&checkout)
            .env("HOME", &cleanup.home)
            .env("EFFIGY_TEST_CONTAINERS_HOME", cleanup.home.join(".effigy"))
            .env("PATH", &cleanup.effects_path)
            .env("COLIMA_HOME", &colima_home)
            .env("EFFIGY_COMPOSE_BACKEND", "docker")
            .env(
                effigy_gateway::private_state::PRIVATE_STATE_ROOT_ENV,
                &cleanup.private_gateway,
            )
            .env("EFFIGY_GATEWAY_MKCERT_BIN", &cleanup.mkcert)
            .env("EFFECT_LOG", &cleanup.effect_log)
            .env("MKCERT_CALLS", &cleanup.mkcert_calls)
            .env("CAROOT", &cleanup.foreign_ca)
            .env("FOREIGN_CAROOT", &cleanup.foreign_ca)
            .env("FAKE_DOCKER_LOG", &cleanup.docker_log)
            // The managed run's process and lifecycle children re-exec through
            // this variable, and an outer `effigy test` sets it to the QA binary.
            .env("EFFIGY_EXECUTABLE", &local_host.binary);
    };

    // The managed shell/exec readiness probes resolve the container policy
    // once per second while the lifecycle admits and publishes; this loop
    // exercises the same rewrite path at a much higher rate.
    let hammer_stop = Arc::new(AtomicBool::new(false));
    let hammer_handle = {
        let stop = hammer_stop.clone();
        let hammer_checkout = checkout.clone();
        thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if effigy_containers::load_container_policy(&hammer_checkout, Some("stack"))
                    .is_err()
                {
                    break;
                }
            }
        })
    };

    let managed_out = fs::File::create(fixture.path().join("managed-supervisor.out"))
        .expect("managed supervisor output file");
    let managed_err = managed_out
        .try_clone()
        .expect("clone managed supervisor output file");
    // The run's own build at the checkout-shaped private host, whose local
    // guest artifact and producer receipts this lifecycle acquires.
    let mut managed = Command::new(&local_host.binary);
    managed.args(["dev:container", "--headless"]);
    managed_env(&mut managed);
    managed.env("EFFIGY_DEBUG_ADMISSION_REFUSAL", "1");
    managed
        .stdin(Stdio::null())
        .stdout(managed_out)
        .stderr(managed_err);
    let mut managed_guard = ManagedSupervisor(
        managed
            .spawn_owned()
            .expect("spawn headless managed dev:container supervisor"),
    );
    let managed = &mut managed_guard.0;

    let supervisor_output =
        || fs::read_to_string(fixture.path().join("managed-supervisor.out")).unwrap_or_default();
    // Environment publication alone precedes guest preparation. Wait for
    // the owning managed run to finish startup before attempting takeover.
    let managed_status = || {
        let mut status = Command::new(EFFIGY);
        status.args(["dev:container", "status", "--json"]);
        managed_env(&mut status);
        let output = status.output_owned().expect("managed status");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<serde_json::Value>(line.trim()).ok())
            .unwrap_or_default()
    };
    let lifecycle_log = || {
        let mut logs = Command::new(EFFIGY);
        logs.args(["dev:container", "logs", "lifecycle"]);
        managed_env(&mut logs);
        logs.output_owned()
            .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
            .unwrap_or_default()
    };
    let route_count = || {
        RouteTable::load(&routes_path)
            .map(|table| table.all_routes().len())
            .unwrap_or(0)
    };
    let deadline = Instant::now() + Duration::from_secs(120);
    let published = loop {
        if managed
            .try_wait()
            .expect("poll managed supervisor")
            .is_some()
        {
            let _ = managed.wait();
            panic!(
                "the managed supervisor exited before becoming active: lifecycle_log={} supervisor_output={}",
                lifecycle_log(),
                supervisor_output()
            );
        }
        let status = managed_status();
        if status["state"] == "running"
            && status["run"]["phase"] == "active"
            && status["environment"]["state"] == "up"
            && route_count() > 0
        {
            break route_count();
        }
        assert!(
            Instant::now() < deadline,
            "the managed owner did not become active in time: status={status} routes={} lifecycle_log={} supervisor_output={}",
            route_count(),
            lifecycle_log(),
            supervisor_output()
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert!(
        published >= 6,
        "the stack's declared routes are published: {published}"
    );
    // The seeded private artifact is admitted as it is: no producer build ran
    // in any checkout, and no host effect was touched on the way to active.
    let managed_trace = format!("{}{}", supervisor_output(), lifecycle_log());
    assert!(
        !managed_trace.contains("building linux effigy artifact"),
        "the managed run rebuilt the artifact instead of admitting the private host's: {managed_trace}"
    );
    assert_eq!(
        fs::read(&local_host.artifact).expect("private guest artifact"),
        LOCAL_GUEST_BYTES,
        "the private guest artifact is the one published"
    );
    assert!(
        !effects.log.exists() || fs::read(&effects.log).expect("effect log").is_empty(),
        "the managed run touched a host effect: {}",
        fs::read_to_string(&effects.log).unwrap_or_default()
    );
    assert!(
        state.join(format!("active-{stack_project}")).exists(),
        "the managed lifecycle's stack containers are live"
    );
    let stack_route = RouteTable::load(&routes_path)
        .expect("route table")
        .lookup(&managed_domain)
        .cloned()
        .expect("the managed domain is published");
    assert_eq!(
        stack_route.source,
        RouteSource::Container,
        "the container environment itself holds the domain"
    );

    // A following hybrid `up` takes over per #195 while the supervisor is
    // still running, under the same concurrent policy-resolution load.
    assert!(
        managed
            .try_wait()
            .expect("poll active managed owner")
            .is_none(),
        "the managed owner exited before takeover: {}",
        supervisor_output()
    );
    let mut takeover = Command::new(EFFIGY);
    takeover.args(["container", "hybrid", "up", "--detach"]);
    managed_env(&mut takeover);
    let takeover = takeover.output_owned().expect("run hybrid takeover");
    let takeover_text = format!(
        "{}{}",
        String::from_utf8_lossy(&takeover.stdout),
        String::from_utf8_lossy(&takeover.stderr)
    );
    assert!(
        takeover.status.success(),
        "the hybrid takeover refused under concurrent policy load: {takeover_text}; supervisor_output={}",
        supervisor_output()
    );
    assert!(
        takeover_text.contains("stopping environment `stack`"),
        "the takeover hands the whole stack environment over: {takeover_text}; supervisor_output={}",
        supervisor_output()
    );
    assert!(
        !state.join(format!("active-{stack_project}")).exists(),
        "the handed-over stack containers are stopped"
    );
    assert!(
        state.join(format!("active-{hybrid_project}")).exists(),
        "the hybrid environment is live"
    );
    let hybrid_route = RouteTable::load(&routes_path)
        .expect("route table")
        .lookup(&managed_domain)
        .cloned()
        .expect("the domain stays published under hybrid");
    assert_eq!(hybrid_route.source, RouteSource::Container);

    hammer_stop.store(true, Ordering::Relaxed);
    hammer_handle.join().expect("hammer joins");

    let mut stop = Command::new(EFFIGY);
    stop.args(["dev:container", "stop"]);
    managed_env(&mut stop);
    let _ = stop.output_owned();

    let log = fs::read_to_string(&docker_log).expect("docker fixture log");
    assert!(
        !log.contains(" down -v") && !log.contains("down --volumes"),
        "the handover never removes volumes: {log}"
    );

    // Leave the checkout stopped: idempotent downs stop any live environment.
    for env in ["stack", "hybrid"] {
        let mut down = Command::new(EFFIGY);
        down.args(["container", env, "down", "--json"]);
        managed_env(&mut down);
        let _ = down.output_owned();
    }
}

/// Regression (effigy#332, Acow #756). `container <env> up --detach` runs as a
/// step of a task. The environment-owned supervisor belongs to the
/// environment, not to that `up`: after the task exits it keeps restarting and
/// publishing its listener generation, reusing the port Effigy reserved, and
/// `down` settles it and releases the port.
#[test]
fn environment_owned_supervisor_outlives_the_task_that_started_it() {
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
    let ca_path = private_gateway.join("ca/rootCA.pem");
    let routes_path = private_gateway.join("routes.json");

    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout).expect("task-owned listener checkout");
    fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n",
    )
    .expect("write fixture compose file");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Task Lease Fixture"]);
    git(
        &checkout,
        &["config", "user.email", "task-lease-fixture@example.invalid"],
    );
    git(&checkout, &["add", "compose.yml", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);

    let control = fixture.path().join("listener-control");
    fs::create_dir(&control).expect("listener control directory");
    let child_binary = std::env::current_exe().expect("integration test binary");
    let body = "task-lease-body";
    let domain = "task-lease.host.test";
    let profile = "fixture";
    let task = "fixture:up";
    let listener_run =
        "exec \"$FIXTURE_BINARY\" --ignored --exact managed_listener_fixture_child --nocapture";
    let task_run = format!("\"{EFFIGY}\" container web up --detach");
    let fixture_env = format!(
        "FIXTURE_BINARY = {}\nFIXTURE_BODY = {}\nFIXTURE_PREVIOUS_PORT_FILE = {}\nFIXTURE_RESTART_FILE = {}\nFIXTURE_PAUSED_FILE = {}\nFIXTURE_CONTINUE_FILE = {}\nFIXTURE_READINESS_REFUSED_FILE = {}\n",
        toml_quote(&child_binary.display().to_string()),
        toml_quote(body),
        toml_quote(&control.join("previous-port").display().to_string()),
        toml_quote(&control.join("restart").display().to_string()),
        toml_quote(&control.join("listener-paused").display().to_string()),
        toml_quote(&control.join("continue-exit").display().to_string()),
        toml_quote(&control.join("readiness-refused").display().to_string()),
    );
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n\
         [containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n\
         [[containers.web.host_processes]]\nname = \"app\"\nrun = {listener_run}\nrestart = \"on-failure\"\nrestart_delay_ms = 100\n\n\
         [containers.web.host_processes.env]\n{fixture_env}\n\
         [containers.web.host_processes.listener]\nbind = \"127.0.0.1:0\"\n\n\
         [containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n\n\
         [containers.web.host_processes.listener.route]\ndomain = {domain}\ntls = true\n\n\
         [tasks.\"{task}\"]\ndurable = true\nrun = {task_run}\n",
        profile = toml_quote(profile),
        listener_run = toml_quote(listener_run),
        fixture_env = fixture_env,
        domain = toml_quote(domain),
        task = task,
        task_run = toml_quote(&task_run),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write task-owned listener config");
    crate::compose_migration::migrate_declared(&checkout);

    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };
    let state_path = host_lifecycle::path(&checkout, "web", profile, "app");
    let log_path = state_path.with_file_name("app.log");

    // The task's step is the only thing that starts the environment. The task
    // runs with the same private fixture identity a container command would,
    // because its step runs one.
    let started = fixture_task_command(&checkout, &cleanup, &[task])
        .output_owned()
        .expect("run the starting task");
    let started_text = format!(
        "{}{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    assert!(
        started.status.success(),
        "the task that starts the environment failed: {started_text}\nlog={}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );
    // The task's custody is over: its lease is revoked, and the supervisor
    // still owns the listener because the environment owns it.
    let deadline = Instant::now() + Duration::from_secs(30);
    let first = wait_for_listener_generation(
        &state_path,
        &routes_path,
        domain,
        "",
        deadline.saturating_duration_since(Instant::now()),
    );
    let first_address = first["address"]
        .as_str()
        .expect("first listener address")
        .parse::<SocketAddr>()
        .expect("first listener socket address");
    assert_ne!(first_address.port(), 0);
    // Publication precedes asynchronous proxy consumption. Both witnesses
    // share the original readiness window rather than starting another one.
    wait_for_listener_https(https_address, &ca_path, domain, &first, body, deadline);

    // A generation that ends after the task's lease is gone still settles its
    // own route and restarts: both are endpoint-store work.
    fs::write(control.join("restart"), "restart\n").expect("ask the listener to restart");
    wait_for_path_exists(
        &control.join("listener-paused"),
        Duration::from_secs(30),
        "the first listener generation to release its port",
    );
    fs::write(control.join("continue-exit"), "exit\n").expect("let the generation exit");
    let deadline = Instant::now() + Duration::from_secs(60);
    let successor = wait_for_listener_generation(
        &state_path,
        &routes_path,
        domain,
        first["generation"].as_str().unwrap(),
        deadline.saturating_duration_since(Instant::now()),
    );
    assert_eq!(
        successor["address"], first["address"],
        "a restart reuses the port Effigy reserved"
    );
    assert_ne!(
        successor["process"]["identity"]["pid"], first["process"]["identity"]["pid"],
        "the successor must be a fresh listener process"
    );
    wait_for_listener_https(https_address, &ca_path, domain, &successor, body, deadline);
    let log = fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        !log.contains("is not a valid run request"),
        "a supervisor store failure never reads as an invalid request: {log}"
    );

    // `down` settles the run through the kernel and releases the reserved port.
    let down = run_container_cli(&checkout, &cleanup, &["down", "--json"]);
    let down_text = format!(
        "{}{}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(
        down.status.success(),
        "`container web down` failed: {down_text}"
    );
    assert!(
        RouteTable::load(&routes_path)
            .expect("route table")
            .lookup(domain)
            .is_none(),
        "down withdraws the listener route: {down_text}"
    );
    assert_eq!(
        read_json_file(&state_path)["status"],
        "stopped",
        "down records the terminal listener state"
    );
}

/// The app one nested-effigy host process serves: it records its pid and, on
/// SIGTERM, takes three seconds to finish before it exits. That drain is longer
/// than the outer supervisor's escalation is comfortable with, so the stop has
/// to observe the whole closure rather than cut the workload short or call the
/// evidence inconsistent. The pid and the drain mark publish by rename, so a
/// waiter never sees an empty file in the window between creation and the
/// write reaching the filesystem (effigy#559: a loaded runner polled the
/// file's existence inside that window and read an empty pid). The QA
/// failure had no pid file; this hardening does not explain that failure.
const NESTED_EFFIGY_APP: &str = r#"
import os, signal, sys, time
pid_file, drained = sys.argv[1], sys.argv[2]
staged = pid_file + ".staged"
with open(staged, "w") as handle:
    handle.write(str(os.getpid()))
os.replace(staged, pid_file)
def stop(*_):
    time.sleep(3)
    with open(drained + ".staged", "w") as handle:
        handle.write("drained\n")
    os.replace(drained + ".staged", drained)
    sys.exit(0)
signal.signal(signal.SIGTERM, stop)
while True:
    time.sleep(1)
"#;

/// Acow's API shape: the host process's `run` is a real nested `effigy` task,
/// so the stop crosses two custody layers - the outer supervisor's group and
/// the nested run's own workload group. The stop reports closure verified,
/// never "the evidence contradicts itself", and the workload drains rather
/// than being cut short by the requester's own window (effigy#357, #370).
#[test]
fn nested_effigy_host_process_stops_with_closure_verified() {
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
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);

    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout).expect("nested effigy checkout");
    fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n",
    )
    .expect("write fixture compose file");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Nested Effigy Fixture"]);
    git(
        &checkout,
        &["config", "user.email", "nested-effigy@example.invalid"],
    );
    git(&checkout, &["add", "compose.yml", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);

    let control = fixture.path().join("nested-effigy-control");
    fs::create_dir(&control).expect("nested effigy control directory");
    let app = control.join("app.py");
    fs::write(&app, NESTED_EFFIGY_APP).expect("write the fixture app");
    let pid_file = control.join("app-pid");
    let drained = control.join("drained");
    let profile = "fixture";
    let task = "fixture:api";
    let task_run = format!(
        "exec python3 {} {} {}",
        toml_quote(&app.display().to_string()),
        toml_quote(&pid_file.display().to_string()),
        toml_quote(&drained.display().to_string())
    );
    // The Acow shape: the process Effigy supervises is Effigy itself.
    let host_run = format!("exec '{}' {task}", EFFIGY);
    let host_process = format!(
        "[[containers.web.host_processes]]\nname = \"api\"\nrun = {}\nrestart = \"never\"\nshutdown_grace_secs = 6\n\n",
        toml_quote(&host_run)
    );
    let task_declaration = format!(
        "[tasks.{}]\ndurable = true\nrun = {}\n",
        toml_quote(task),
        toml_quote(&task_run)
    );
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n{host_process}{task_declaration}",
        profile = toml_quote(profile),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write the nested effigy config");
    crate::compose_migration::migrate_declared(&checkout);

    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };
    // This environment's only host process declares no listener, so the
    // runtime directory is the plain `host-processes/<container>` shape the
    // supervisor writes for it (effigy#567: the timeout evidence used to read
    // the managed `<container>/<profile>` shape and reported a log that could
    // never exist).
    let log_path = checkout
        .join(".effigy/runtime/host-processes/web")
        .join("api.log");

    // The fixture supplies its own environment, so unknown runner values
    // cannot collide with the synthetic workload's argv.
    let mut isolated = container_command(&checkout, &cleanup);
    let fixture_env: Vec<_> = isolated
        .get_envs()
        .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value.to_owned())))
        .collect();
    let up = isolated
        .env_clear()
        .envs(fixture_env)
        .env("TMPDIR", std::env::temp_dir())
        .env("TMP", std::env::temp_dir())
        .env("TEMP", std::env::temp_dir())
        .args(["up", "--detach"])
        .output_owned()
        .expect("run isolated container CLI");
    let fixture_root = fixture.path().to_path_buf();
    let up_text = format!(
        "{}{}",
        String::from_utf8_lossy(&up.stdout),
        String::from_utf8_lossy(&up.stderr)
    );
    assert!(
        up.status.success(),
        "`container web up --detach` failed: {up_text}\nlog={}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );
    wait_for_nested_app_pid(
        &pid_file,
        &fixture_root,
        &control,
        &log_path,
        &docker_log,
        Duration::from_secs(60),
    );
    let app_pid: i32 = fs::read_to_string(&pid_file)
        .expect("the app records its pid")
        .trim()
        .parse()
        .expect("the app pid is a number");

    let started = Instant::now();
    let down = run_container_cli(&checkout, &cleanup, &["down"]);
    let elapsed = started.elapsed();
    let down_text = format!(
        "{}{}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(
        down.status.success(),
        "`container web down` failed: {down_text}\nlog={}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );
    assert!(
        !down_text.contains("contradicts itself")
            && !down_text.contains("group closure unverified"),
        "a stop within its grace reports closure, not inconsistent evidence: {down_text}"
    );
    assert!(
        elapsed <= Duration::from_secs(11),
        "the stop settles within its grace plus five seconds: {elapsed:?}\n{down_text}"
    );
    assert!(
        drained.exists(),
        "the nested workload drained instead of being cut short: {down_text}\nlog={}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(app_pid), None).is_err(),
        "the nested task's app is gone after the stop"
    );
}

/// The nested proof's pid wait is its own negative control: when the nested
/// task's app never appears, the timeout must name the child and owner
/// evidence the milestone run lacked (effigy#554) — the host-process
/// supervisor's log, the sweep ledger's recorded generations, the control
/// directory and the bring-up adapter log — never a bare assumed cause.
#[test]
fn nested_app_pid_timeout_carries_child_owner_and_error_evidence() {
    let fixture = effigy_test_support::Fixture::new("g554-").expect("fixture root");
    let control = fixture.path().join("control");
    fs::create_dir(&control).expect("control directory");
    let app = control.join("app.py");
    fs::write(&app, "import os, signal\n").expect("fixture app");
    let pid_file = control.join("app-pid");
    let nested_log = fixture
        .path()
        .join("checkout/.effigy/runtime/host-processes/web/api.log");
    fs::create_dir_all(nested_log.parent().unwrap()).expect("nested log directory");
    fs::write(&nested_log, "nested supervisor evidence").expect("nested log");
    assert!(nested_host_process_log_evidence(fixture.path()).contains("nested supervisor evidence"));
    let log = fixture.path().join("api.log");
    let suffix = "[effigy host-process] started `api` (pid 50645)\n\
         [effigy host-process] `api` exited (code 1)\n";
    let padding = if suffix.len().is_multiple_of(2) {
        "x"
    } else {
        ""
    };
    let long_log = format!("{}{padding}{suffix}", "é".repeat(4_001));
    assert!(!long_log.is_char_boundary(long_log.len() - 8_000));
    fs::write(&log, long_log).expect("fixture host-process log");
    let ledger = fixture.path().join("sweep-ledger.json");
    fs::write(
        &ledger,
        r#"{"generations":[{"pid":50645,"boot":"fixture-boot"}]}"#,
    )
    .expect("fixture sweep ledger");
    let docker_log = fixture.path().join("docker-fixture.log");
    fs::write(&docker_log, "ps\ncompose up -d\n").expect("fixture adapter log");

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_nested_app_pid(
            &pid_file,
            fixture.path(),
            &control,
            &log,
            &docker_log,
            Duration::from_secs(1),
        );
    }));
    let Err(payload) = outcome else {
        panic!("a missing nested app must fail its pid wait");
    };
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_default();
    assert!(
        message.contains("timed out waiting for the nested task's app"),
        "the timeout names its wait: {message}"
    );
    assert!(
        message.contains("`api` exited (code 1)"),
        "the timeout carries the host-process supervisor's own record: {message}"
    );
    assert!(
        message.contains("50645"),
        "the timeout carries the recorded child identity: {message}"
    );
    assert!(
        message.contains("app-pid") && message.contains("app.py"),
        "the timeout carries the control directory's state: {message}"
    );
    assert!(
        message.contains("compose up -d"),
        "the timeout carries the bring-up adapter log: {message}"
    );
}

/// A refused supervisor start must fail both activation modes and name its
/// cause. The gate reproduces a refusal deterministically; it does not claim
/// to identify the trigger behind the missing QA workload.
#[test]
fn plain_host_process_start_refusal_handles_both_activation_modes() {
    for detached in [true, false] {
        check_plain_host_process_start_refusal(detached);
    }
}

fn check_plain_host_process_start_refusal(detached: bool) {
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
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);

    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout).expect("refusal checkout");
    fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n",
    )
    .expect("write fixture compose file");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Refusal Fixture"]);
    git(
        &checkout,
        &["config", "user.email", "refusal-fixture@example.invalid"],
    );
    git(&checkout, &["add", "compose.yml", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[[containers.web.host_processes]]\nname = \"api\"\nrun = \"exec sleep 1000\"\nrestart = \"never\"\n\n",
        profile = toml_quote("fixture"),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write the refusal manifest");
    crate::compose_migration::migrate_declared(&checkout);

    // The same identity work the fixture CLI performs before every run, so
    // the gate this test holds names the resource the supervisor child will
    // try to admit under.
    effigy_core::worktree_scope::prepare_checkout_token(&checkout).expect("fixture identity");
    let policy = effigy_containers::load_container_policy(&checkout, Some("web"))
        .expect("declared container policy");
    let checkout_id = effigy_containers::environment::EnvRef::for_policy(&policy)
        .expect("environment reference")
        .checkout;
    let resource =
        effigy_kernel::id::ResourceId::host_process(checkout_id, "web", "fixture", "api")
            .expect("host process resource");
    let context = effigy_kernel::ctx::OperationContext::new(
        effigy_kernel::ctx::Deadline::Open(effigy_kernel::ctx::OpenReason::DevServer),
        effigy_kernel::ctx::CancelToken::default(),
        effigy_kernel::ctx::Limits {
            capture_tail: 64 * 1024,
            log_rotate: 1 << 20,
            log_keep: 3,
            line_max: 64 * 1024,
            queue_bytes: 1 << 20,
            probe_concurrency: 1,
        },
        effigy_kernel::ctx::EffectClass::Mutate,
        effigy_kernel::ctx::Placement::Host,
    )
    .effects()
    .expect("mutate context");
    let root = effigy_kernel::root::StateRoot::checkout_effects(
        &context,
        &home,
        &effigy_kernel::location::CheckoutLocation {
            root: effigy_core::worktree_scope::checkout_root(&checkout),
        },
    )
    .expect("checkout state root");
    let _gate = effigy_kernel::gate::Gate::acquire(
        &context,
        &root,
        std::slice::from_ref(&resource),
        effigy_kernel::gate::Wait::FailFast,
    )
    .expect("hold the host process admission gate");

    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };

    let args: &[&str] = if detached {
        &["up", "--detach"]
    } else {
        &["up"]
    };
    let up = run_container_cli(&checkout, &cleanup, args);
    let up_text = format!(
        "{}{}",
        String::from_utf8_lossy(&up.stdout),
        String::from_utf8_lossy(&up.stderr)
    );
    assert!(
        !up.status.success(),
        "a refused host-process start must fail the detached activation: {up_text}"
    );
    assert!(
        up_text.contains("host process `api`"),
        "the refusal names the host process: {up_text}"
    );
    assert!(
        up_text.contains("held"),
        "the refusal names the held admission gate as its cause: {up_text}"
    );
    if !detached {
        let log = fs::read_to_string(&docker_log).expect("docker fixture log");
        assert!(
            log.lines().any(|line| line.contains(" down")),
            "attached activation tears down compose: {log}"
        );
    }
}

/// A plain workload the kernel refuses before its first exec — a controlled
/// ambient value with no provenance whose bytes occur in the run string, so
/// the classifier marks it secret and the argv guard refuses it — must fail
/// its `up` with the redacted key-only refusal, and the same bring-up without
/// that value must start the workload for real (effigy#574). Before the
/// activation carried the refusal, the detached `up` reported success while
/// the workload settled failed; the synthetic value is unproven by policy, so
/// this control changes no classification and no guard (effigy#567 kept both).
#[test]
fn plain_host_workload_refused_before_exec_fails_up_then_a_clean_up_starts() {
    const CANARY: &str = "fixture-canary-token-7c41a9";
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
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);

    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout).expect("preflight checkout");
    fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n",
    )
    .expect("write fixture compose file");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Preflight Fixture"]);
    git(
        &checkout,
        &["config", "user.email", "preflight-fixture@example.invalid"],
    );
    git(&checkout, &["add", "compose.yml", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);

    let control = fixture.path().join("preflight-control");
    fs::create_dir(&control).expect("preflight control directory");
    let pid_file = control.join("api-pid");
    // The workload records its own pid and then sleeps, so the passing phase
    // proves a genuine positive start. The canary's bytes sit in the run
    // string (a shell comment still reaches ps-visible argv), which is what
    // the refusal reproduces; the run string is identical in both phases and
    // only the ambient value changes.
    let run = format!(
        "printf '%s\\n' \"$$\" > {}; exec sleep 120 # {CANARY}",
        toml_quote(&pid_file.display().to_string())
    );
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[[containers.web.host_processes]]\nname = \"api\"\nrun = {run}\nrestart = \"never\"\n\n",
        profile = toml_quote("fixture"),
        run = toml_quote(&run),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write the preflight manifest");
    crate::compose_migration::migrate_declared(&checkout);

    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home: home.clone(),
        private_gateway: private_gateway.clone(),
        foreign_ca: foreign_ca.clone(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log: docker_log.clone(),
    };
    let log_path = checkout
        .join(".effigy/runtime/host-processes/web")
        .join("api.log");
    let host_log = || fs::read_to_string(&log_path).unwrap_or_default();

    // Failed before: the ambient value is unproven, its bytes occur in the
    // run string, and the bring-up must refuse instead of reporting success.
    let refused = run_container_cli_with_env(
        &checkout,
        &cleanup,
        &["up", "--detach"],
        &[("FIXTURE_AMBIENT_TOKEN", CANARY)],
    );
    let refused_text = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        !refused.status.success(),
        "a workload refused before its first exec must fail the bring-up: {refused_text}\nlog={}",
        host_log()
    );
    assert!(
        refused_text.contains("host process `api`"),
        "the refusal names the host process: {refused_text}"
    );
    assert!(
        refused_text
            .contains("secret in argv from classified environment key `FIXTURE_AMBIENT_TOKEN`"),
        "the refusal carries the kernel's key-only diagnostic: {refused_text}"
    );
    assert!(
        !refused_text.contains(CANARY),
        "the redacted refusal never names the synthetic value: {refused_text}"
    );
    assert!(
        !pid_file.exists(),
        "a refused workload never launched: {}",
        host_log()
    );

    // Passed after: the identical manifest without the colliding ambient
    // value starts the workload for real, and the exact owned stop settles
    // it again.
    let up = run_container_cli(&checkout, &cleanup, &["up", "--detach"]);
    let up_text = format!(
        "{}{}",
        String::from_utf8_lossy(&up.stdout),
        String::from_utf8_lossy(&up.stderr)
    );
    assert!(
        up.status.success(),
        "the clean bring-up must start its workload: {up_text}\nlog={}",
        host_log()
    );
    let fixture_root = fixture.path().to_path_buf();
    wait_for_nested_app_pid(
        &pid_file,
        &fixture_root,
        &control,
        &log_path,
        &docker_log,
        Duration::from_secs(60),
    );
    let app_pid: i32 = fs::read_to_string(&pid_file)
        .expect("the workload records its pid")
        .trim()
        .parse()
        .expect("the workload pid is a number");
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(app_pid), None).is_ok(),
        "the workload is genuinely running after the clean bring-up"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down"]);
    let down_text = format!(
        "{}{}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(
        down.status.success(),
        "`container web down` failed: {down_text}\nlog={}",
        host_log()
    );
    assert!(
        !down_text.contains("contradicts itself")
            && !down_text.contains("group closure unverified"),
        "the owned stop reports verified closure: {down_text}"
    );
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(app_pid), None).is_err(),
        "the workload is gone after the owned stop: {down_text}"
    );
}

/// A hung child - alive, port never opens - must not hold a bring-up: `down`
/// from a second shell stops the run and ends the wait instead of blocking on
/// the environment for its whole gate wait (effigy#370). This is the shape a
/// consumer's API takes when it waits on a database that never comes up.
#[test]
fn hung_listener_does_not_block_down_from_another_shell() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (cleanup, checkout, state_path) = hung_listener_scaffold(
        &fixture,
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        &hung_listener_manifest("hung.host.test"),
    );

    let state_now = || host_lifecycle::read(&state_path);
    let mut up = spawn_container_cli(&checkout, &cleanup, &["up", "--detach"]);
    let deadline = Instant::now() + Duration::from_secs(90);
    while state_now().is_none_or(|state| state["status"] != "starting") {
        assert!(
            Instant::now() < deadline,
            "the hung listener never published its starting generation: {:?}",
            state_now()
        );
        thread::sleep(Duration::from_millis(50));
    }

    let started = Instant::now();
    let down = run_container_cli(&checkout, &cleanup, &["down"]);
    let elapsed = started.elapsed();
    let down_text = format!(
        "{}{}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(
        down.status.success(),
        "`container web down` failed against a hung start: {down_text}"
    );
    assert!(
        elapsed < Duration::from_secs(60),
        "`down` waits out the environment instead of stopping the start: {elapsed:?}\n{down_text}"
    );
    assert!(
        !down_text.contains("holds its gate") && !down_text.contains("busy"),
        "the stop is taken, not refused as busy: {down_text}"
    );
    assert_eq!(
        read_json_file(&state_path)["status"],
        "stopped",
        "the waiting start settles its listener state"
    );
    // The waiting `up` saw the stop and returned instead of waiting forever.
    let status = up.wait().expect("the waiting `up` returns");
    assert!(
        !status.success(),
        "a bring-up stopped before readiness does not report success"
    );
}

/// A restart holds `Gate(Env)` for its replace step only, so its readiness wait
/// is as preemptible as `up`'s: a restart of a listener that never opens its
/// port still lets `down` from another shell settle the environment instead of
/// waiting out the restart's gate budget.
#[test]
fn hung_restart_does_not_block_down_from_another_shell() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (cleanup, checkout, state_path) = hung_listener_scaffold(
        &fixture,
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        &hung_listener_base_manifest(),
    );

    // The environment comes up first, so the restart has a record to hold.
    let up = run_container_cli(&checkout, &cleanup, &["up", "--detach"]);
    assert!(
        up.status.success(),
        "`container web up --detach` failed: {}{}",
        String::from_utf8_lossy(&up.stdout),
        String::from_utf8_lossy(&up.stderr)
    );

    // The same environment now declares a listener that never opens its port;
    // `restart` replaces only that process.
    fs::write(
        checkout.join("effigy.toml"),
        hung_listener_manifest("hung-restart.host.test"),
    )
    .expect("declare the hung listener before the restart");
    // The rewritten manifest declares the retired `compose_file` again; the
    // checkout keeps the migration's project catalog fragments, as a migrated
    // consumer's does.
    crate::compose_migration::migrate_declared(&checkout);
    let state_now = || host_lifecycle::read(&state_path);
    let mut restart = spawn_container_cli(&checkout, &cleanup, &["restart", "api"]);
    let deadline = Instant::now() + Duration::from_secs(90);
    while state_now().is_none_or(|state| state["status"] != "starting") {
        assert!(
            Instant::now() < deadline,
            "the restarted listener never published its starting generation: {:?}",
            state_now()
        );
        thread::sleep(Duration::from_millis(50));
    }

    // `down` from this shell must be taken while the restart waits, not held
    // behind the restart's gate.
    let started = Instant::now();
    let mut down = spawn_container_cli(&checkout, &cleanup, &["down"]);
    let status = loop {
        if let Some(status) = down.try_wait().expect("poll the owned down") {
            break status;
        }
        if started.elapsed() > Duration::from_secs(60) {
            let _ = down.kill();
            panic!(
                "`container web down` waited on the restart's gate instead of stopping it: {:?}",
                started.elapsed()
            );
        }
        thread::sleep(Duration::from_millis(50));
    };
    let mut down_text = String::new();
    if let Some(mut stdout) = down.stdout.take() {
        let _ = stdout.read_to_string(&mut down_text);
    }
    if let Some(mut stderr) = down.stderr.take() {
        let _ = stderr.read_to_string(&mut down_text);
    }
    assert!(
        status.success(),
        "`container web down` failed against a hung restart: {down_text}"
    );
    assert!(
        !down_text.contains("holds its gate") && !down_text.contains("busy"),
        "the stop is taken, not refused as busy: {down_text}"
    );
    assert_eq!(
        read_json_file(&state_path)["status"],
        "stopped",
        "the waiting restart settles its listener state"
    );
    // The restart saw the stop and returned instead of waiting for readiness.
    let status = restart.wait().expect("the waiting restart returns");
    assert!(
        !status.success(),
        "a restart stopped before readiness does not report success"
    );
}

/// The environment part of a hung-listener fixture, with no host process yet.
fn hung_listener_base_manifest() -> String {
    let profile = "fixture";
    format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n",
        profile = toml_quote(profile),
    )
}

/// One host process named `api` that is a listener and never opens its port.
fn hung_listener_manifest(domain: &str) -> String {
    let profile = "fixture";
    let hung_run = "exec python3 -c 'import time\ntime.sleep(120)'";
    let listener = format!(
        "[containers.web.host_processes.listener]\nbind = \"127.0.0.1:0\"\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 60\n\n[containers.web.host_processes.listener.route]\ndomain = {}\ntls = false\n",
        toml_quote(domain)
    );
    format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[[containers.web.host_processes]]\nname = \"api\"\nrun = {hung_run}\nrestart = \"never\"\n\n{listener}",
        profile = toml_quote(profile),
        hung_run = toml_quote(hung_run),
    )
}

/// The shared scaffold for the hung-listener proofs: the fake backend, a
/// disposable private gateway and one git checkout whose manifest is
/// `manifest`. Returns the owned cleanup, the checkout and `api`'s listener
/// state file.
fn hung_listener_scaffold(
    fixture: &effigy_test_support::Fixture,
    effects: &HostEffectSentinels,
    foreign_ca: &Path,
    gateway_cleanup: &mut GatewayCleanup<'_>,
    manifest: &str,
) -> (ManagedContainerCleanup, PathBuf, PathBuf) {
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), effects, foreign_ca, gateway_cleanup);

    let checkout = fixture.path().join("checkout");
    fs::create_dir(&checkout).expect("hung listener checkout");
    fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: fixture\n",
    )
    .expect("write fixture compose file");
    fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n",
    )
    .expect("seed manifest before git commit");
    git(&checkout, &["init", "--initial-branch=main"]);
    git(&checkout, &["config", "user.name", "Hung Listener Fixture"]);
    git(
        &checkout,
        &["config", "user.email", "hung-listener@example.invalid"],
    );
    git(&checkout, &["add", "compose.yml", "effigy.toml"]);
    git(&checkout, &["commit", "-m", "fixture base"]);
    fs::write(checkout.join("effigy.toml"), manifest).expect("write the hung listener config");
    crate::compose_migration::migrate_declared(&checkout);

    let cleanup = ManagedContainerCleanup {
        checkouts: vec![checkout.clone()],
        home,
        private_gateway,
        foreign_ca: foreign_ca.to_path_buf(),
        effects_path: effects.env_path.clone(),
        mkcert: effects.private_mkcert.clone(),
        effect_log: effects.log.clone(),
        mkcert_calls: effects.mkcert_calls.clone(),
        docker_log,
    };
    let state_path = checkout
        .join(".effigy/runtime/host-processes/web")
        .join("fixture")
        .join("api.listener.json");
    (cleanup, checkout, state_path)
}

/// The headless managed supervisor stays alive while its session runs and its
/// lifecycle child outlives the test on panic, so the guard stops the whole
/// owned process tree on drop.
struct ManagedSupervisor(OwnedChild);

/// A per-project fake Docker adapter: each environment's containers are live
/// only while its `active-<project>` marker exists, `compose up`/`down`
/// maintain the markers, and `ps` reports the project's owned container with a
/// published loopback port for gateway route readiness.
/// A Docker adapter whose one service reports `starting` until the test writes
/// the `FAKE_HEALTHY` marker, then `healthy`. Everything else mirrors
/// `write_fake_docker`, so a real `container up` reaches the service readiness
/// wait and stays there until the service itself says it is ready.
fn write_slow_health_fake_docker(path: &Path) {
    fs::write(
        path,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$FAKE_DOCKER_LOG"
# The environment view's own reads prefix the backend's global `--context`
# before the subcommand; a fixture dispatches on what follows it.
if [ "${1-}" = --context ]; then shift 2; fi
if [ "${1-}" = container ] && [ "${2-}" = inspect ]; then shift 2; set -- inspect "$@"; fi
if [ "${1-}" = ps ]; then
  [ -f "${FAKE_OWNED_ACTIVE-}" ] || exit 0
  python3 - "$FAKE_OWNED_CONTAINER" <<'PYOWNED'
import json,sys
r=json.loads(sys.argv[1]); p=r['Config']['Labels']
print(r['Name'].lstrip('/')+'\tUp 1 minute\t\t'+p['com.docker.compose.project']+'\t'+p['com.effigy.checkout']+'\t'+p['com.docker.compose.service']+'\tFalse')
PYOWNED
elif [ "${1-}" = inspect ]; then
  [ -f "${FAKE_OWNED_ACTIVE-}" ] || exit 1
  python3 - "$FAKE_OWNED_CONTAINER" "${2-}" "${FAKE_HEALTHY-}" <<'PYOWNED'
import json,os,sys
r=json.loads(sys.argv[1])
if sys.argv[2] not in [r['Id'],r['Name'].lstrip('/')]: sys.exit(1)
state=dict(r.get('State') or {})
healthy=bool(sys.argv[3]) and os.path.exists(sys.argv[3])
state['Health']={'Status':'healthy' if healthy else 'starting','FailingStreak':0,'Log':[]}
r['State']=state
print(json.dumps([r]))
PYOWNED
elif [ "${1-}" = exec ]; then
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -i|-t|--tty=false) shift ;;
      -w|-e|-u|--user|--env|--workdir) shift 2 ;;
      *) break ;;
    esac
  done
  [ "${1-}" = aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa ] || exit 96
elif [ "${1-}" = compose ]; then
  shift
  # The detached bring-up pins the project directory to the rendered Compose
  # directory, so a value-taking long option is two tokens; a bare `--*` shift
  # would strand its value here and never reach the `up` case.
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -f|-p|--file|--project-name|--project-directory|--env-file|--profile) shift 2 ;;
      --*) shift ;;
      *) break ;;
    esac
  done
  case "${1-}" in
    up) : > "$FAKE_OWNED_ACTIVE" ;;
    down) rm -f "$FAKE_OWNED_ACTIVE" ;;
    ps) printf '[]\n' ;;
    exec)
      shift
      # Compose exec tail: `exec -T [-u USER] [-w DIR] [-e VAR] <service>
      # sh -c <script> <marker> [...]`. The workspace permission preparation
      # that `container up` runs answers marker-driven batches; everything else
      # stays silent success.
      args="$*"
      case "$args" in
        *effigy-named-volume-mounts*)
          record=0
          for arg in "$@"; do
            if [ "$arg" = effigy-named-volume-mounts ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then printf "1 0 0:1 / %s rw - ext4 /dev/vdb rw\n" "$arg"; fi
          done
          ;;
        *effigy-perm-inspect-batch*)
          record=0
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-inspect-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              case "$arg" in
                */.cargo-build-lock) printf "file 501 20 644\n" ;;
                *) printf "dir 501 20 755\n" ;;
              esac
            fi
          done
          ;;
        *effigy-perm-find-batch*)
          record=0; skip=2
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-find-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              if [ "$skip" -gt 0 ]; then skip=$((skip - 1)); else printf "clean\n"; fi
            fi
          done
          ;;
        *effigy-perm-access-batch*)
          record=0; directory=0
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-access-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              if [ "$directory" -eq 0 ]; then directory=1; else printf "ready\n"; directory=0; fi
            fi
          done
          ;;
      esac
      ;;
  esac
fi
exit 0
"#,
    )
    .expect("write slow-health Docker command adapter");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("make slow-health fake Docker executable");
    }
}

/// The checkout-shaped private host whose build is this run's Effigy, with the
/// Linux guest artifact and the producer-shaped receipt that authenticates it.
///
/// The workspace handoff takes the guest artifact from the local checkout on a
/// development host; it refuses to substitute the published release for a local
/// build (effigy#701). A hard link (a copy when the volumes differ) at
/// `<root>/target/debug/effigy` makes this run's own build look exactly like a
/// developer checkout's build output, so provenance is genuine and nothing is
/// downloaded. The artifact bytes are never executed - the private guest adapter
/// stands in for the guest - and its receipt carries the field set the local
/// producer writes (`scripts/build-linux-workspace-artifact.rhai`): the two
/// paths, the target, the digest of those exact bytes,
/// `build_kind=workspace-artifact` and `completed_at`.
struct LocalEffigyHost {
    binary: PathBuf,
    artifact: PathBuf,
}

const LOCAL_GUEST_TARGET: &str = "x86_64-unknown-linux-gnu";
const LOCAL_GUEST_BYTES: &[u8] = b"private local guest artifact, never executed\n";

fn seed_local_effigy_host(fixture: &Path) -> LocalEffigyHost {
    use sha2::{Digest, Sha256};

    let root = fixture.join("effigy-local-host");
    fs::create_dir_all(root.join("config")).expect("local host config directory");
    fs::create_dir_all(root.join("target/debug")).expect("local host build directory");
    // The markers a checkout carries, so discovery resolves this private root
    // instead of the developer's real checkout behind the test binary.
    fs::write(root.join("effigy.toml"), "").expect("local host manifest");
    crate::compose_migration::migrate_declared(&root);
    fs::write(root.join("config/tasks.toml"), "").expect("local host tasks");
    fs::write(root.join("config/containers.toml"), "").expect("local host containers");
    let binary = root.join("target/debug/effigy");
    if fs::hard_link(EFFIGY, &binary).is_err() {
        // Separate volumes cannot share an inode; a copy is the same build.
        fs::copy(EFFIGY, &binary).expect("copy this run's Effigy build into the private host");
    }

    // The local artifact's install identity is its freshness anchor's size and
    // modification time, exactly what `workspace_effigy_local_install_identity`
    // records. The anchor is this private host's `target/debug/effigy`: there is
    // no `.local-install` install here.
    let anchor = fs::metadata(&binary).expect("local host build metadata");
    let modified = anchor
        .modified()
        .expect("local host build mtime")
        .duration_since(std::time::UNIX_EPOCH)
        .expect("local host build mtime after the epoch")
        .as_nanos();
    let identity = format!(
        "local:v{}:{}:{}",
        effigy_core::build_info::active_version(),
        anchor.len(),
        modified
    );
    let artifact = root
        .join(".effigy/linux-release/artifacts")
        .join(format!("effigy-{LOCAL_GUEST_TARGET}"));
    fs::create_dir_all(artifact.parent().expect("private artifact parent"))
        .expect("private local artifact directory");
    let digest = Sha256::digest(LOCAL_GUEST_BYTES)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    fs::write(&artifact, LOCAL_GUEST_BYTES).expect("private local guest artifact");
    fs::write(
        artifact.with_extension("active-version"),
        effigy_core::build_info::active_version(),
    )
    .expect("local artifact version");
    fs::write(artifact.with_extension("install-identity"), &identity)
        .expect("local artifact install identity");
    // The same field set the local producer writes
    // (`scripts/build-linux-workspace-artifact.rhai`): the two paths, the
    // target, the digest, `build_kind=workspace-artifact` and its completion
    // time. A receipt with invented fields or kinds would not be the producer's.
    let completed_at = OffsetDateTime::now_utc()
        .format(format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second]Z"
        ))
        .expect("UTC RFC 3339 timestamp formats");
    fs::write(
        artifact.with_extension("receipt"),
        format!(
            "binary={binary}\ncopied_binary={artifact}\nrelease_triple={LOCAL_GUEST_TARGET}\nsha256={digest}\nbuild_kind=workspace-artifact\ncompleted_at={completed_at}\n",
            binary = binary.display(),
            artifact = artifact.display(),
        ),
    )
    .expect("local artifact producer receipt");
    LocalEffigyHost { binary, artifact }
}

/// A private guest store for the scoped handover cases. Preparation
/// publishes real context bytes and verifies their digests; the fake never
/// executes the guest artifact or writes to host paths named by guest scripts.
///
/// The artifact it is handed is [`seed_local_effigy_host`]'s: a local
/// development host's own build, never the published release. This fixture used
/// to seed a release-shaped cache and force `download`; a local Effigy build
/// refusing that substitute is product truth (effigy#701), so the fixture
/// acquires the artifact from a private local checkout instead.
fn write_switch_fake_guest(root: &Path) -> PathBuf {
    let adapter = root.join("guest-adapter.py");
    fs::create_dir(root.join("guest")).expect("private guest store");
    fs::write(
        &adapter,
        r#"import hashlib, os, pathlib, shlex, shutil, sys
root = pathlib.Path(os.environ['FAKE_GUEST_ROOT']).resolve()
identity = 'a' * 64
def guest(name):
    path = pathlib.PurePosixPath(name)
    assert path.is_absolute() and '..' not in path.parts, name
    assert name == '/usr/local/bin' or name.startswith(('/run/effigy/', '/tmp/effigy-host-', '/usr/local/bin/effigy')), name
    local = root.joinpath(*path.parts[1:])
    assert local.resolve().is_relative_to(root), name
    return local
def read(path):
    if not path.is_file(): sys.exit(3)
    return path.read_bytes()
args = sys.argv[1:]
if args[0] == 'cp':
    target, dest = args[2].split(':', 1)
    assert target == identity, target
    dest = guest(dest)
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(args[1], dest)
    sys.exit(0)
assert args[:3] == [identity, 'sh', '-lc'], args
script = args[3]
probe = '''printf 'boot=%s\\n' "$(cat /proc/sys/kernel/random/boot_id)"
printf 'platform=%s\\n' "$(uname -m)"
printf 'libc_musl=%s\\n' "$(ls /lib/ld-musl-*.so.1 2>/dev/null | head -n1)"
printf 'libc_glibc=%s\\n' "$(ls /lib/*-linux-gnu*/libc.so.6 /lib/libc.so.6 /lib64/libc.so.6 2>/dev/null | head -n1)"'''
if script == probe:
    # The full container id is proven by the exec target, never a guest claim.
    print('boot=fake-handover-boot\nplatform=x86_64\nlibc_musl=\nlibc_glibc=/lib/x86_64-linux-gnu/libc.so.6')
elif script.startswith('set -eu\npatch_alias()'):
    pass  # DNS alias preparation, also modeled by the switch fake.
elif script.startswith('p=') and 'sha256sum' in script:
    path = guest(shlex.split(script.splitlines()[0])[0][2:])
    if path.is_file():
        print('P\n' + hashlib.sha256(read(path)).hexdigest())
    else:
        print('A')
elif script.startswith('p=') and 'cat "$p"' in script:
    path = guest(shlex.split(script.splitlines()[0])[0][2:])
    sys.stdout.buffer.write(b'P\n' + path.read_bytes() if path.exists() else b'A\n')
elif script.startswith('if [ -L '):
    path = guest(shlex.split(script)[3])
    if path.is_symlink():
        print('P\n/' + str(path.resolve().relative_to(root)))
    else:
        print('A')
else:
    words = shlex.split(script)
    if words[:5] == ['mkdir', '-p', '-m', '0755', '--'] and words[6] == '&&':
        guest(words[5]).mkdir(parents=True, exist_ok=True)
        words = words[7:]
    if words[:1] == ['cat'] and words[2:] == ['2>/dev/null', '||', 'exit', '3']:
        sys.stdout.buffer.write(read(guest(words[1])))
    elif words[:2] == ['mkdir', '-p'] and words[3:5] == ['&&', 'chmod']:
        guest(words[2]).mkdir(parents=True, exist_ok=True)
    elif words[:2] == ['install', '-m'] and words[5:8] == ['&&', 'rm', '-f']:
        dest = guest(words[4])
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(guest(words[3]), dest)
        guest(words[3]).unlink()
    elif (len(words) == 17 and words[0] == 'object=$(mktemp'
          and words[2:5] == ['||', 'exit', '1;'] and words[5] == 'trap'
          and words[7] == 'EXIT;' and words[8] == 'install' and words[9] == '-m'
          and words[12] == '$object' and words[13:15] == ['&&', 'ln']
          and words[15] == '$object'):
        # `install_immutable`: mktemp a fresh object beside the target, install
        # the staged bytes into it, then hard-link it into place (effigy#1014
        # publishes the pinned active version this way). Modelled as one
        # no-replace copy, which is the outcome the guest observes.
        dest = guest(words[16])
        dest.parent.mkdir(parents=True, exist_ok=True)
        if dest.exists() or dest.is_symlink(): sys.exit(3)
        shutil.copyfile(guest(words[11]), dest)
        dest.chmod(int(words[10], 8))
        guest(words[11]).unlink()
    elif words[:2] == ['printf', '%s\\n'] and words[3] == '>' and words[5:8] == ['&&', 'mv', '-f']:
        dest = guest(words[-1])
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_text(words[2] + '\n')
    elif words[:2] == ['ln', '-sfn'] and words[4:7] == ['&&', 'mv', '-Tf']:
        dest = guest(words[-1])
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.unlink(missing_ok=True)
        dest.symlink_to(guest(words[2]))
    elif words[:2] == ['[', '-L'] and words[3:] == [']', '||', 'exit', '3', 'readlink', words[2]]:
        path = guest(words[2])
        if not path.is_symlink(): sys.exit(3)
        print('/' + str(path.resolve().relative_to(root)))
    else:
        sys.exit('unmodeled guest preparation command: ' + repr(script))
"#,
    )
    .expect("write private guest adapter");
    adapter
}

fn write_switch_fake_docker(path: &Path) {
    fs::write(
        path,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$FAKE_DOCKER_LOG"
# The environment view's own reads prefix the backend's global `--context`
# before the subcommand; a fixture dispatches on what follows it.
if [ "${1-}" = --context ]; then shift 2; fi
if [ "${1-}" = container ] && [ "${2-}" = inspect ]; then shift 2; set -- inspect "$@"; fi
state="$FAKE_OWNED_STATE"
project_from_filters() {
  requested=""
  for arg in "$@"; do
    case "$arg" in
      label=com.docker.compose.project=*) requested="${arg#label=com.docker.compose.project=}" ;;
    esac
  done
  printf '%s' "$requested"
}
if [ "${1-}" = ps ]; then
  requested=$(project_from_filters "$@")
  if [ -n "${MATRIX_EXEC:-}" ]; then
    python3 "$MATRIX_ADAPTER" ps "$@"
    exit $?
  fi
  if [ -n "$requested" ] && [ -f "$state/active-$requested" ]; then
    case "$*" in
        *"--format {{.ID}}"*) python3 - "$state" "$requested" <<'LABELS'
import sys,json,pathlib
state=pathlib.Path(sys.argv[1]);project=sys.argv[2]
for row in (state/('ps-'+project+'.txt')).read_text().splitlines():
 name=row.split('\t')[0]
 proof=json.loads((state/('inspect-'+name+'.json')).read_text())[0]
 print(proof['Id'])
LABELS
          ;;
        *"{{.ID}}"*) python3 - "$state" "$requested" "$*" <<'LABELS'
import sys,json,pathlib
state=pathlib.Path(sys.argv[1]);project=sys.argv[2];args=sys.argv[3]
service=next((a.rsplit('=',1)[1] for a in args.split() if a.startswith('label=com.docker.compose.service=')),None)
for row in (state/('ps-'+project+'.txt')).read_text().splitlines():
 name,status,ports,project,wd,svc,oneoff=row.split('\t')
 if service and service!=svc: continue
 proof=json.loads((state/('inspect-'+name+'.json')).read_text())[0];labels=proof['Config']['Labels'];ident=proof['Id']
 values=[ident,status,labels.get('com.docker.compose.oneoff',''),labels.get('com.docker.compose.project.working_dir',''),labels.get('com.effigy.checkout',''),labels.get('com.effigy.scope','')] if '{{.Status}}' in args else [ident,project,labels.get('com.docker.compose.project.working_dir',''),labels.get('com.effigy.checkout',''),labels.get('com.effigy.scope','')]
 print('\t'.join(values))
LABELS
          ;;
        *) cat "$state/ps-$requested.txt" ;;
    esac
  fi
  exit 0
elif [ "${1-}" = inspect ]; then
  if [ -n "${MATRIX_EXEC:-}" ]; then python3 "$MATRIX_ADAPTER" inspect "$@"; exit $?; fi
  [ -f "$state/inspect-${2-}.json" ] && cat "$state/inspect-${2-}.json"
  exit 0
elif [ "${1-}" = exec ]; then
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      -i|-t|--tty=false) shift ;;
      -w|-e|-u|--user|--env|--workdir) shift 2 ;;
      *) break ;;
    esac
  done
  if [ -n "${MATRIX_EXEC:-}" ]; then python3 "$MATRIX_ADAPTER" exec "$@"; exit $?; fi
  [ "${1-}" = aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa ] || exit 96
  if [ -n "${FAKE_GUEST_ADAPTER:-}" ]; then exec python3 "$FAKE_GUEST_ADAPTER" "$@"; fi
  exit 0
elif [ "${1-}" = cp ] && [ -n "${FAKE_GUEST_ADAPTER:-}" ]; then
  exec python3 "$FAKE_GUEST_ADAPTER" "$@"
elif [ "${1-}" = compose ]; then
  shift
  project=""
  # The detached bring-up pins the project directory to the rendered Compose
  # directory, so a value-taking long option is two tokens; a bare `--*` shift
  # would strand its value here and never reach the `up` case.
  while [ "$#" -gt 1 ]; do
    case "$1" in
      -f|--file|--project-directory|--env-file|--profile) shift 2 ;;
      -p|--project-name) project="$2"; shift 2 ;;
      --*) shift ;;
      *) break ;;
    esac
  done
  case "${1-}" in
    up)
      : > "$state/active-$project"
      if [ -n "${MATRIX_EXEC:-}" ]; then rm -f "$state/missing-$project" "$state/stopped-$project"; fi
      ;;
    down)
      if [ -n "${MATRIX_EXEC:-}" ]; then python3 "$MATRIX_ADAPTER" down "$project"; else rm -f "$state/active-$project"; fi
      ;;
    ps) printf '[]\n' ;;
    exec)
      shift
      # Compose exec tail: `exec -T [-u USER] [-w DIR] [-e VAR] <service>
      # sh -c <script> <marker> [...]`. The workspace permission
      # preparation that `container up` runs answers marker-driven batches
      # (numeric identity, metadata, bounded ownership scan, numeric-user
      # access); everything else stays silent success like the other
      # non-modeled calls.
      args="$*"
      if [ -n "${MATRIX_EXEC:-}" ]; then
        case "$args" in
          *".pgid"*) python3 "$MATRIX_ADAPTER" payload "$@"; exit $? ;;
        esac
      fi
      case "$args" in
        *effigy-named-volume-mounts*)
          record=0
          for arg in "$@"; do
            if [ "$arg" = effigy-named-volume-mounts ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then printf "1 0 0:1 / %s rw - ext4 /dev/vdb rw\n" "$arg"; fi
          done
          ;;
        *effigy-perm-inspect-batch*)
          record=0
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-inspect-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              case "$arg" in
                */.cargo-build-lock) printf "file 501 20 644\n" ;;
                *) printf "dir 501 20 755\n" ;;
              esac
            fi
          done
          ;;
        *effigy-perm-find-batch*)
          record=0; skip=2
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-find-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              if [ "$skip" -gt 0 ]; then skip=$((skip - 1)); else printf "clean\n"; fi
            fi
          done
          ;;
        *effigy-perm-access-batch*)
          record=0; directory=0
          for arg in "$@"; do
            if [ "$arg" = effigy-perm-access-batch ]; then record=1; continue; fi
            if [ "$record" -eq 1 ]; then
              if [ "$directory" -eq 0 ]; then directory=1; else printf "ready\n"; directory=0; fi
            fi
          done
          ;;
        *effigy-workspace-identity*|*"id -u"*)
          printf "501\n20\n"
          ;;
      esac
      ;;
  esac
fi
exit 0
"#,
    )
    .expect("write disposable switch Docker adapter");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("make switch fake Docker executable");
    }
}

#[cfg(debug_assertions)]
#[test]
#[ignore = "failure actor; launched only by its fixture cleanup proof"]
fn detached_gateway_failure_actor() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let root = private_root(fixture.path(), "managed-listener-gateway");
    parse_json_success(run_gateway(
        &root,
        "setup-tls",
        &effects,
        Some(&foreign_ca),
        &[],
    ));
    let mut client = gateway_command(
        &root,
        "up",
        &effects,
        Some(&foreign_ca),
        &[
            "--dns-addr",
            "127.0.0.1:0",
            "--proxy-addr",
            "127.0.0.1:0",
            "--https-addr",
            "127.0.0.1:0",
        ],
    )
    .env("EFFIGY_TEST_GATEWAY_STARTUP_HOLD", "1")
    .current_dir(fixture.path())
    .spawn_owned()
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let addresses = loop {
        assert!(
            client.try_wait().unwrap().is_none(),
            "up client exited before held response"
        );
        if root.join(".fixture-client-held").exists() {
            if let Ok(bytes) = fs::read(root.join("gateway.addresses.json")) {
                if let Ok(addresses) = serde_json::from_slice::<Value>(&bytes) {
                    if private_gateway_http_response(socket_field(&addresses, "proxy_addr"))
                        .is_some()
                    {
                        break addresses;
                    }
                }
            }
        }
        assert!(
            Instant::now() < deadline,
            "fixture gateway never reached held startup; log={:?}",
            fs::read_to_string(root.join("gateway.stderr.log"))
        );
        thread::sleep(Duration::from_millis(10));
    };
    let pid = u32::try_from(addresses["pid"].as_u64().unwrap()).unwrap();
    // Kill only the held caller we created. The detached daemon must still be
    // recorded even though `up` never returned a successful response.
    client.kill().unwrap();
    assert!(!client.wait().unwrap().success());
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
    let owner = effigy_test_support::Fixture::workspace("effigy-gateway-failure-proof-").unwrap();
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
