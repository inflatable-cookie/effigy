use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use effigy_test_support::process::{FixtureCommandExt, OwnedChild};
use serde_json::Value;
use time::OffsetDateTime;

use super::{parse_json_success, private_root, run_fixture_cli, wait_for_process_exit, EFFIGY};
use crate::route_table::{Route, RouteSource, RouteTable};
use crate::route_table_fixture;

/// The response and diagnostics from one verified HTTPS probe.
pub(crate) struct HttpsProbe {
    pub(crate) success: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// The fixture's own bound on a route the gateway daemon consumes
/// asynchronously. It is not read from a manifest: the managed-listener
/// manifests declare readiness windows of 20-30 s
/// (`listener.readiness.timeout_secs`), and this boundary matches the widest
/// one. A proof passes a tighter caller-owned deadline where it has one; this is
/// the default for probes that do not, and it replaces a successful-first-probe
/// assumption and a hidden five-second window, not a production timeout.
pub(crate) const MANAGED_LISTENER_READY_BUDGET: Duration = Duration::from_secs(30);

pub(crate) fn listener_readiness_deadline() -> Instant {
    Instant::now() + MANAGED_LISTENER_READY_BUDGET
}

pub(crate) fn probe_https(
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
pub(crate) fn gateway_diagnostics(ca: &Path) -> String {
    ca.parent()
        .and_then(Path::parent)
        .and_then(|root| fs::read_to_string(root.join("gateway.stderr.log")).ok())
        .unwrap_or_else(|| "private gateway diagnostics unavailable".to_owned())
}

/// Wait for a verified HTTPS response that `wanted` accepts, polling through a
/// handshake the daemon cannot serve yet (a TLS alert for a certificate its SNI
/// resolver has not loaded) and through a route it has not consumed. The
/// deadline is the caller's readiness budget: a probe that never reaches the
/// wanted response fails there, naming the last probe and the daemon record.
pub(crate) fn wait_for_verified_https(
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

/// Wait for the generation's exact body over verified HTTPS inside `deadline`.
/// The route and its certificate are published before the gateway daemon has
/// consumed them: until the daemon's SNI resolver loads the new certificate, a
/// client handshake receives a TLS `access_denied` alert (effigy QA 130acca8).
/// That alert is a not-ready observation the wait polls through; only the
/// wanted verified response ends it.
pub(crate) fn wait_for_listener_https(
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

/// The gateway daemon's own live route table, read over the plain-HTTP proxy
/// it reported. `/_effigy/routes` is served from the daemon's applied snapshot,
/// so it distinguishes "published in the store" from "the proxy serves it".
pub(crate) fn gateway_live_routes(
    proxy: SocketAddr,
) -> Result<Vec<barge_gateway::RouteEntry>, String> {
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

/// A desired row is durable before the live host serves it.
pub(crate) fn wait_for_gateway_route(
    proxy: SocketAddr,
    domain: &str,
    target: Option<&str>,
    deadline: Instant,
) {
    loop {
        let result = gateway_live_routes(proxy);
        if let Ok(entries) = &result {
            if entries.iter().any(|entry| {
                entry.route.name == domain
                    && target.is_none_or(|target| entry.route.upstream.as_deref() == Some(target))
            }) {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "gateway did not serve {domain}: {result:?}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

pub(crate) fn curl_websocket_for_hostname(
    address: SocketAddr,
    ca: &Path,
    hostname: &str,
) -> String {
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

/// Write one private fixture route table: the routes are the whole claim.
pub(crate) fn save_private_routes(root: &Path, routes: &[(&str, SocketAddr, bool)]) {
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
            registered: OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap(),
        });
    }
    table.save(root).expect("write private fixture route table");
}

// Fixture mutations use the same fenced Store transaction as lifecycle writers.
pub(crate) fn edit_live_fixture_routes(home: &Path, edit: impl FnOnce(&mut RouteTable)) {
    route_table_fixture::edit(home, |document| {
        let mut table = serde_json::from_value(document.clone()).expect("fixture route table");
        edit(&mut table);
        *document = serde_json::to_value(table).expect("encode fixture route table");
    })
    .expect("edit the desired routes");
}

pub(crate) fn gateway_command(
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

pub(crate) fn run_gateway(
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
pub(crate) fn run_gateway_with_umask(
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

#[cfg(unix)]
pub(crate) fn spawn_private_gateway_daemon(
    root: &Path,
    effects: &HostEffectSentinels,
    inherit_ignored_term: bool,
) -> OwnedChild {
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
        .env("EFFIGY_GATEWAY_MKCERT_BIN", &effects.private_mkcert)
        .env("EFFECT_LOG", &effects.log)
        .env("MKCERT_CALLS", &effects.mkcert_calls)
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

/// One plain-HTTP `GET /` through `address`, retrying transport failures
/// inside a bounded overall deadline.
///
/// A single 250 ms attempt flaked under parallel load on hosted
/// `macos-latest` runners: through the gateway the probe waits on the
/// daemon accepting, connecting to the upstream, and answering (a 502 while
/// the target is down), and a scheduling stall longer than the attempt
/// window read as a timeout with no retry. Each attempt now gets a realistic
/// 2 s connect/read/write window - the bound the sibling curl probes in this
/// file use - and a failed attempt retries after 25 ms until the 5 s
/// deadline, mirroring `wait_for_verified_https`. Only transport failures
/// retry: a received response returns at once, so a wrong status still
/// reaches the caller's assertion unchanged. The request is a `GET /`, so
/// retrying it has no side effect to duplicate.
///
/// The deadline is enforced while reading, not only between attempts: a
/// socket read timeout is an inactivity limit that each successful read
/// restarts, so `read_to_end` under one fixed timeout lets a peer that
/// trickles a byte before every window keep the attempt alive past the
/// bound. Each read instead re-arms the timeout from the time remaining
/// until the attempt deadline, and reading stops when that time expires.
#[cfg(unix)]
pub(crate) fn private_gateway_http_response(address: SocketAddr) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let attempt_deadline = Instant::now() + remaining.min(Duration::from_secs(2));
        if let Some(response) = private_gateway_http_attempt(address, attempt_deadline) {
            return Some(response);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        thread::sleep(Duration::from_millis(25).min(remaining));
    }
}

#[cfg(unix)]
fn private_gateway_http_attempt(address: SocketAddr, attempt_deadline: Instant) -> Option<String> {
    let remaining = attempt_deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let mut stream = TcpStream::connect_timeout(&address, remaining).ok()?;
    stream.set_write_timeout(Some(remaining)).ok()?;
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .ok()?;
    let mut response = Vec::new();
    let mut chunk = [0_u8; 8192];
    loop {
        let remaining = attempt_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        stream.set_read_timeout(Some(remaining)).ok()?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => response.extend_from_slice(&chunk[..count]),
            Err(_) => return None,
        }
    }
    Some(String::from_utf8_lossy(&response).into_owned())
}

pub(crate) fn socket_field(payload: &Value, field: &str) -> SocketAddr {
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
pub(crate) fn curl_https(address: SocketAddr, ca: &Path, hostname: &str, path: &str) -> String {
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

pub(crate) fn assert_curl_verification_failure(address: SocketAddr, ca: &Path, hostname: &str) {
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

pub(crate) fn wait_for_https_body(address: SocketAddr, ca: &Path, expected: &str) {
    wait_for_verified_https(
        address,
        ca,
        "localhost",
        "/",
        listener_readiness_deadline(),
        false,
        |body| body == expected,
    );
}

pub(crate) struct Upstream {
    pub(crate) address: SocketAddr,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Upstream {
    pub(crate) fn start(body: &str) -> Self {
        Self::from_listener(
            TcpListener::bind("127.0.0.1:0").expect("upstream listener"),
            body,
        )
    }

    pub(crate) fn from_listener(listener: TcpListener, body: &str) -> Self {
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
                        respond_upstream(stream, &body);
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

pub(crate) struct HostEffectSentinels {
    pub(crate) env_path: OsString,
    pub(crate) log: PathBuf,
    pub(crate) mkcert_calls: PathBuf,
    pub(crate) private_mkcert: PathBuf,
}

impl HostEffectSentinels {
    pub(crate) fn new(parent: &Path) -> Self {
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
    fs::write(path, include_str!("../../support/private-mkcert.sh"))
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

pub(crate) fn write_sentinel(path: &Path) {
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

pub(crate) fn fingerprint(root: &Path) -> Vec<(String, Vec<u8>)> {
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

pub(crate) struct GatewayCleanup<'a> {
    effects: &'a HostEffectSentinels,
    foreign_ca_root: &'a Path,
    roots: Vec<PathBuf>,
}

impl<'a> GatewayCleanup<'a> {
    pub(crate) fn new(effects: &'a HostEffectSentinels, foreign_ca_root: &'a Path) -> Self {
        Self {
            effects,
            foreign_ca_root,
            roots: Vec::new(),
        }
    }

    pub(crate) fn track(&mut self, root: &Path) {
        if !self.roots.iter().any(|candidate| candidate == root) {
            self.roots.push(root.to_path_buf());
        }
    }

    pub(crate) fn untrack(&mut self, root: &Path) {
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

/// Starts the disposable private HTTPS gateway shared by managed listener
/// proofs and returns its state root and OS-assigned HTTPS address.
pub(crate) fn start_managed_listener_gateway(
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
pub(crate) fn start_managed_listener_gateway_addresses(
    fixture: &Path,
    effects: &HostEffectSentinels,
    foreign_ca: &Path,
    gateway_cleanup: &mut GatewayCleanup<'_>,
) -> (PathBuf, SocketAddr, SocketAddr) {
    let private_gateway = private_root(fixture, "listener-gw");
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

/// Start one private gateway for a plain-environment case, reporting the exact
/// pid and exit of the control command that prepares and starts it. Those cases
/// do not use the shared starter because their receipt names every child they
/// start (effigy#493).
pub(crate) fn start_plain_environment_gateway(
    fixture: &Path,
    effects: &HostEffectSentinels,
    foreign_ca: &Path,
    gateway_cleanup: &mut GatewayCleanup<'_>,
    scope: &str,
) -> PathBuf {
    let private_gateway = private_root(fixture, "plain-gw");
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
    gateway_cleanup.track(&private_gateway);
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
    private_gateway
}

pub(crate) fn private_gateway_status(
    root: &Path,
) -> Result<barge_gateway::Status, barge_gateway::Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("fixture control runtime")
        .block_on(async {
            let mut client = barge_gateway::Client::connect(root.join("control.sock")).await?;
            client.status().await
        })
}

pub(crate) fn wait_for_gateway_status(
    root: &Path,
    child: &mut OwnedChild,
) -> barge_gateway::Status {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            child.try_wait().unwrap().is_none(),
            "fixture gateway exited early"
        );
        match private_gateway_status(root) {
            Ok(status) => return status,
            Err(error) => assert!(Instant::now() < deadline, "gateway never answered: {error}"),
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// The pid a fixture private gateway recorded for its own daemon.
pub(crate) fn private_gateway_daemon_pid(root: &Path) -> u32 {
    private_gateway_status(root)
        .expect("running private gateway")
        .pid
}

/// Stop one fixture private gateway through its own control path and prove the
/// exact daemon it recorded exited. The gateway is untracked afterwards so the
/// shared cleanup does not race a second `down` (effigy#493).
pub(crate) fn stop_private_gateway(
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
    wait_for_process_exit(
        pid,
        Duration::from_secs(20),
        &format!("{scope}: private gateway daemon {pid} outlived its down"),
    );
    gateway_cleanup.untrack(root);
    println!("[fixture] {scope}: private gateway daemon {pid} exited");
}
