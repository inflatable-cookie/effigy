use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use super::toml_quote;

pub(crate) fn run_managed_listener_fixture_child() {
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
        // A fixture may opt out with FIXTURE_READINESS_DELAY_MS=0 when its
        // proof does not assert the refused first probe; the 1500ms floor
        // exists for proofs that do (effigy#1290).
        let floor_ms = std::env::var("FIXTURE_READINESS_DELAY_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(1500);
        effigy_test_support::load_scaled_guard(Duration::from_millis(floor_ms))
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
    effigy_test_support::process::exit_with_fixture(
        restart_file.parent().expect("listener control directory"),
    );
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
pub(crate) fn fixture_listener_address(seed: &str) -> String {
    fixture_listener_socket(seed)
        .local_addr()
        .expect("bound fixture listener address")
        .to_string()
}

pub(crate) fn fixture_listener_socket(seed: &str) -> TcpListener {
    let start = seed.bytes().fold(0u32, |hash, byte| {
        hash.wrapping_mul(31).wrapping_add(u32::from(byte))
    });
    for offset in 0..1024 {
        let port = 20_000 + (start.wrapping_add(offset) % 4_000);
        let port = u16::try_from(port).expect("fixture listener port");
        if let Ok(listener) = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)) {
            return listener;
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

pub(crate) struct ListenerFixtureManifest<'a> {
    pub(crate) checkout: &'a Path,
    pub(crate) profile: &'a str,
    pub(crate) domain: &'a str,
    pub(crate) body: &'a str,
    pub(crate) child_binary: &'a Path,
    pub(crate) control_dir: &'a Path,
    pub(crate) bind: &'a str,
    pub(crate) readiness_timeout_secs: u64,
    pub(crate) never_ready: bool,
    /// Overrides the fixture child's refused-first-probe delay floor.
    /// `Some(0)` when the proof asserts nothing about a refused probe.
    pub(crate) readiness_delay_ms: Option<u64>,
}

pub(crate) const LISTENER_FIXTURE_RUN: &str =
    "exec \"$FIXTURE_BINARY\" --ignored --exact managed_listener_fixture_child --nocapture";

/// The environment entries every managed listener fixture child expects.
pub(crate) fn listener_fixture_env_pairs(
    child_binary: &Path,
    body: &str,
    control_dir: &Path,
    never_ready: bool,
    readiness_delay_ms: Option<u64>,
) -> Vec<(&'static str, String)> {
    let mut pairs = vec![
        ("FIXTURE_BINARY", child_binary.display().to_string()),
        ("FIXTURE_BODY", body.to_owned()),
        (
            "FIXTURE_PREVIOUS_PORT_FILE",
            control_dir.join("previous-port").display().to_string(),
        ),
        (
            "FIXTURE_RESTART_FILE",
            control_dir.join("restart").display().to_string(),
        ),
        (
            "FIXTURE_PAUSED_FILE",
            control_dir.join("listener-paused").display().to_string(),
        ),
        (
            "FIXTURE_CONTINUE_FILE",
            control_dir.join("continue-exit").display().to_string(),
        ),
        (
            "FIXTURE_READINESS_REFUSED_FILE",
            control_dir.join("readiness-refused").display().to_string(),
        ),
    ];
    if never_ready {
        pairs.push(("FIXTURE_NEVER_READY", "1".to_owned()));
    }
    if let Some(ms) = readiness_delay_ms {
        pairs.push(("FIXTURE_READINESS_DELAY_MS", ms.to_string()));
    }
    pairs
}

/// Format [`listener_fixture_env_pairs`] as TOML key/value lines.
pub(crate) fn listener_fixture_env_toml(
    child_binary: &Path,
    body: &str,
    control_dir: &Path,
    never_ready: bool,
    readiness_delay_ms: Option<u64>,
) -> String {
    listener_fixture_env_pairs(
        child_binary,
        body,
        control_dir,
        never_ready,
        readiness_delay_ms,
    )
    .into_iter()
    .map(|(key, value)| format!("{key} = {}\n", toml_quote(&value)))
    .collect()
}

pub(crate) fn write_listener_fixture_manifest(fixture: ListenerFixtureManifest<'_>) {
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
        readiness_delay_ms,
    } = fixture;
    let consumer_run = "printf 'internal=%s public=%s generation=%s\\n' \"$EFFIGY_MANAGED_HOST_APP_INTERNAL_URL\" \"$EFFIGY_MANAGED_HOST_APP_PUBLIC_URL\" \"$EFFIGY_MANAGED_HOST_APP_GENERATION\"; exec sleep 60";
    let fixture_env = listener_fixture_env_toml(
        child_binary,
        body,
        control_dir,
        never_ready,
        readiness_delay_ms,
    );
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {}\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[containers.web.services.app]\ncatalog = \"web-app\"\n\n[[containers.web.host_processes]]\nname = \"consumer\"\nrun = {}\ndepends_on = [\"app\"]\nrestart = \"always\"\nrestart_delay_ms = 100\n\n[[containers.web.host_processes]]\nname = \"app\"\nrun = {}\nrestart = \"on-failure\"\nrestart_delay_ms = 100\n\n[containers.web.host_processes.env]\n{}\n[containers.web.host_processes.listener]\nbind = {}\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = {}\n\n[containers.web.host_processes.listener.route]\ndomain = {}\ntls = true\n",
        toml_quote(profile),
        toml_quote(consumer_run),
        toml_quote(LISTENER_FIXTURE_RUN),
        fixture_env,
        toml_quote(bind),
        readiness_timeout_secs,
        toml_quote(domain),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write managed listener config");
    effigy_test_support::catalog::write_catalog_service(checkout, "web-app", "image: fixture\n")
        .expect("fixture service");
}

/// One managed listener in the leader-exit fixture: its declared restart
/// policy, its reserved address and route, its response body, and its own
/// control directory (effigy#336).
pub(crate) struct LeaderExitListener<'a> {
    pub(crate) name: &'a str,
    pub(crate) restart: &'a str,
    pub(crate) bind: &'a str,
    pub(crate) domain: &'a str,
    pub(crate) body: &'a str,
    pub(crate) control_dir: &'a Path,
}

/// Each listener runs the fixture child directly (`exec`, so the child is its
/// own group leader), which lets the test signal a leader the way an operator
/// would and observe what the supervisor does next.
pub(crate) fn write_leader_exit_manifest(
    checkout: &Path,
    profile: &str,
    child_binary: &Path,
    listeners: &[LeaderExitListener<'_>],
) {
    let mut manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {}\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[containers.web.services.app]\ncatalog = \"web-app\"\n",
        toml_quote(profile)
    );
    for listener in listeners {
        let env = listener_fixture_env_toml(
            child_binary,
            listener.body,
            listener.control_dir,
            false,
            Some(0),
        );
        manifest.push_str(&format!(
            "\n[[containers.web.host_processes]]\nname = {}\nrun = {}\nrestart = {}\nrestart_delay_ms = 100\n\n[containers.web.host_processes.env]\n{}\n[containers.web.host_processes.listener]\nbind = {}\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n\n[containers.web.host_processes.listener.route]\ndomain = {}\ntls = true\n",
            toml_quote(listener.name),
            toml_quote(LISTENER_FIXTURE_RUN),
            toml_quote(listener.restart),
            env,
            toml_quote(listener.bind),
            toml_quote(listener.domain),
        ));
    }
    fs::write(checkout.join("effigy.toml"), manifest).expect("write leader exit config");
    effigy_test_support::catalog::write_catalog_service(checkout, "web-app", "image: fixture\n")
        .expect("fixture service");
}
