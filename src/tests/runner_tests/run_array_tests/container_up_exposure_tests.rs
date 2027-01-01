//! End-to-end detached exposure proof (effigy#455).
//!
//! A real `effigy container up --detach` runs through the production policy
//! load, admission guard, Compose apply, owned-binding verification, gateway
//! route registration and managed host listener startup. Only the container
//! runtime (`docker`/`colima`) is scripted. Route assertions read the desired
//! routes in the fixture's machine database after the command returns. A
//! private Barge host serves the live routes over ephemeral listeners.
//!
//! The proof covers the brief's acceptance for a hybrid environment: one ready
//! container service plus a listener that answers 500 keeps only the container
//! route, the withheld listener's status and bounded redacted child-output tail
//! appear in both detached failure formats, the definite status is refused
//! without spending the declared readiness budget, a cold build outlives the
//! container observation budget and its actual progress emits the same bounded
//! redacted evidence, actual exit and readiness timeout still withhold routes,
//! a second activation replaces a healthy listener, an uncertain identity publishes
//! no route, and a retry after the listener recovers publishes its own route
//! without duplicating the container route.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use effigy_cli::{ContainerArgs, ContainerSubcommand};
use effigy_kernel::ident::{process_state, ProcessState};
use effigy_kernel::observe::Observed;

use crate::contract_test_support::{clean_fixture_environment, EnvGuard};
use crate::runner::container_command::run_container_command;
use crate::runner::gateway_client::{
    desired::{load_desired_routes_with_budget, DesiredRoute},
    list_routes_sync,
    paths::{private_paths, PRIVATE_STATE_ROOT_ENV},
    tests::{gateway_state, RunningHost},
};
use crate::runner::host_process::take_listener_progress;

// Leave room for runtime verification before the host phase. A cold listener
// deliberately builds longer than this container-only observation window.
const LISTENER_OBSERVATION_BUDGET_SECS: u64 = 15;

/// A listener child that answers every request with 500. Its output also
/// carries a secret-shaped value and far more text than a report may keep, so
/// the failure has to bound and redact the child's own words.
const REFUSING_CHILD: &str = r#"
import http.server, os
print("noise " * 300, flush=True)
print("vite: internal server error", flush=True)
print("DB_PASSWORD=hunter2", flush=True)
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(500)
        self.send_header("Content-Length", "0")
        self.end_headers()
    def log_message(self, *args):
        pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
"#;

/// A listener child that answers the declared status.
const READY_CHILD: &str = r#"
import http.server, os
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"ok"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
"#;

/// Accepts the readiness connection but closes it without an HTTP status.
const NO_STATUS_CHILD: &str = r#"
import pathlib, socket, os
host, port = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"].rsplit(":", 1)
pathlib.Path("deadline-env").write_text(os.environ.get("EFFIGY_RUN_DEADLINE_MS", "<unset>"))
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind((host, int(port)))
server.listen(8)
print("listener: waiting for an HTTP response", flush=True)
while True:
    connection, _ = server.accept()
    connection.recv(4096)
    connection.close()
"#;

/// A build that exits before binding. Progress and the eventual failure carry
/// a bounded, redacted tail of its output.
const CLOSED_PORT_CHILD: &str = r#"
import time
print("noise " * 300, flush=True)
print("vite: still booting", flush=True)
print("EFFIGY_TOKEN=abcd1234", flush=True)
time.sleep(2)
raise SystemExit(17)
"#;

/// A listener child that answers the declared `/health` with 200 and any other
/// readiness path with 503, so a changed declaration's live probe refuses it.
const PATH_SENSITIVE_CHILD: &str = r#"
import http.server, os
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        status = 200 if self.path == "/health" else 503
        self.send_response(status)
        self.send_header("Content-Length", "0")
        self.end_headers()
    def log_message(self, *args):
        pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
"#;

/// A listener child that exits if its bind barrier is not released. Releasing
/// the barrier after failure must not let a settled generation publish late.
const LATE_BIND_CHILD: &str = r#"
import http.server, os, pathlib, time
pathlib.Path("listener-started.tmp").write_text(str(os.getpid()))
os.replace("listener-started.tmp", "listener-started")
deadline = time.monotonic() + 2
while not pathlib.Path("allow-listener-bind").exists():
    if time.monotonic() >= deadline:
        raise SystemExit(17)
    time.sleep(0.05)
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"ok"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
"#;

/// A 500 listener whose secret-shaped value is longer than the log window the
/// tail reads: the value's `key=` marker is outside that window.
const LONG_SECRET_REFUSING_CHILD: &str = r#"
import http.server, os
print("vite: internal server error", flush=True)
print("DB_PASSWORD=" + "s3cr3tvalue" * 2000, flush=True)
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(500)
        self.send_header("Content-Length", "0")
        self.end_headers()
    def log_message(self, *args):
        pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
"#;

/// A never-binding listener whose secret-shaped value is longer than the log
/// window the progress tail reads.
const LONG_SECRET_CLOSED_CHILD: &str = r#"
import time
print("vite: still booting", flush=True)
print("EFFIGY_TOKEN=" + "s3cr3tvalue" * 2000, flush=True)
time.sleep(2)
raise SystemExit(17)
"#;

// Fully captured values straddling the 320-byte suffix boundary.
const BOUNDARY_315_REFUSING: &str = r#"
import http.server, os
print("EFFIGY_TOKEN=" + "canary" * 52 + "xyz", flush=True)
host, port = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"].rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(500)
        self.end_headers()
    def log_message(self, *args): pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
"#;
const CONTAINER_DOMAIN: &str = "app.exposure.test";
const FRONT_DOMAIN: &str = "front.exposure.test";
const API_DOMAIN: &str = "api.exposure.test";
const CHANGED_API_DOMAIN: &str = "api-new.exposure.test";

/// The most a report keeps of a child-output tail (`bound_text` keeps the head
/// and the tail of at most 320 bytes).
const TAIL_BOUND_BYTES: usize = 400;

/// One declared managed host listener in the fixture environment.
struct FixtureListener {
    name: &'static str,
    domain: &'static str,
    child: &'static str,
}

/// Fake container runtime. `up` records the labels Compose would apply, `ps`
/// reports the running service publishing the declared port, and `inspect`
/// reports that container's exact identity and fresh published binding.
///
/// `docker-state/mode=uncertain` reports a foreign working-directory label on
/// inspect, which is an identity the registration must never route.
const FAKE_DOCKER: &str = r#"#!/bin/sh
set -eu
state="@STATE@"
printf '%s\n' "$*" >> "$state/args.log"
mode=$(cat "$state/mode" 2>/dev/null || printf 'verified')
subcmd=""
for arg in "$@"; do
  case "$arg" in
    up|down|ps|inspect|exec|kill|update|logs|info|start|stop|create) subcmd="$arg"; break ;;
  esac
done
case "$subcmd" in
  "")
    case "$*" in
      *version*) printf 'Docker Compose version v2.30.0\n' ;;
    esac
    exit 0
    ;;
  info|update|kill|logs|start|stop|create) exit 0 ;;
  up)
    : > "$state/running"
    printf 'compose-up\n'
    ;;
  ps)
    if [ -f "$state/running" ]; then
      printf '%s\tUp 1 second\t127.0.0.1:%s->80/tcp\t%s\t%s\tapp\tFalse\n' \
        "$EFFIGY_TEST_CONTAINER" "$EFFIGY_TEST_PORT" "$EFFIGY_TEST_PROJECT" \
        "$EFFIGY_TEST_WORKDIR"
    fi
    ;;
  inspect)
    checkout="$EFFIGY_TEST_CHECKOUT"
    workdir="$EFFIGY_TEST_WORKDIR"
    if [ "$mode" = "uncertain" ]; then
      workdir="/elsewhere/not-this-checkout"
    fi
    id=$(printf '%064d' 0 | tr 0 a)
    printf '[{"Id":"%s","Name":"/%s","State":{"Status":"running","Running":true,"ExitCode":0},"Config":{"Labels":{"com.docker.compose.project":"%s","com.docker.compose.service":"app","com.docker.compose.oneoff":"False","com.docker.compose.project.working_dir":"%s","com.effigy.checkout":"%s"}},"Mounts":[],"NetworkSettings":{"Ports":{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"%s"}]}}}]\n' \
      "$id" "$EFFIGY_TEST_CONTAINER" "$EFFIGY_TEST_PROJECT" "$workdir" \
      "$checkout" "$EFFIGY_TEST_PORT"
    ;;
  exec) exit 0 ;;
  down)
    rm -f "$state/running"
    printf 'compose-down\n'
    ;;
esac
"#;

/// HTTPServer normally resolves its own bound address before listen. This
/// fixture owns a numeric loopback endpoint and never needs host reverse DNS.
fn fixture_child_source(child: &str) -> String {
    format!(
        "import http.server, socketserver\nclass NoReverseDnsServer(http.server.HTTPServer):\n    def server_bind(self):\n        socketserver.TCPServer.server_bind(self)\n        self.server_name, self.server_port = self.server_address[:2]\n{}",
        child.trim().replace("http.server.HTTPServer", "NoReverseDnsServer")
    )
}

/// One private fixture checkout with a hybrid environment: one routed container
/// service and the given managed host listeners.
struct ExposureFixture {
    _gateway: RunningHost,
    gateway_state: effigy_test_support::Fixture,
    _temp: effigy_test_support::Fixture,
    root: PathBuf,
    container_host_port: u16,
    state: PathBuf,
    /// The declared declaration in order: name, route domain, bind port, and
    /// the observation budget. A rewrite re-renders the manifest from it, so a
    /// changed declaration keeps every other field exactly as it was.
    declared: Vec<(String, String, u16, String)>,
    /// Declared `depends_on` edges, by process name. Empty for a process with
    /// no declared dependency.
    depends_on: BTreeMap<String, Vec<String>>,
    health_timeout_secs: u64,
    // The runner classifies inherited agent metadata as secret; keep it out of
    // listener argv matching and output redaction for these behavior proofs.
    _ambient_env: EnvGuard,
    _env: EnvGuard,
}

/// The manifest for one fixture checkout: a routed container service and the
/// given host listeners, declared in order.
fn render_manifest(
    listeners: &[(String, String, u16, String)],
    depends_on: &BTreeMap<String, Vec<String>>,
    health_timeout_secs: u64,
) -> String {
    let mut host_processes = String::new();
    for (name, domain, bind, readiness_path) in listeners {
        let depends_on = match depends_on.get(name) {
            Some(dependencies) if !dependencies.is_empty() => format!(
                "depends_on = [{}]\n",
                dependencies
                    .iter()
                    .map(|dependency| format!("\"{dependency}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            _ => String::new(),
        };
        host_processes.push_str(&format!(
            r#"
[[containers.e2e.host_processes]]
name = "{name}"
run = "exec python3 scripts/{name}.py"
{depends_on}restart = "never"
shutdown_grace_secs = 1

[containers.e2e.host_processes.listener]
bind = "127.0.0.1:{bind}"

[containers.e2e.host_processes.listener.readiness]
path = "{readiness_path}"
status = 200
timeout_secs = 300

[containers.e2e.host_processes.listener.route]
domain = "{domain}"
tls = false
"#
        ));
    }
    format!(
        r#"
[containers]
default = "e2e"

[containers.e2e]
compose_file = "docker-compose.yml"
primary_service = "app"
project_name = "fixture-exposure-dev"
working_dir = "/workspace"

[containers.e2e.host]
mounts = ["./:/workspace"]

[containers.e2e.health]
timeout_secs = {health_timeout_secs}

[containers.e2e.dns]
domains = ["{CONTAINER_DOMAIN}"]
domain_defaults = {{ tls = false }}
{host_processes}"#
    )
}

impl ExposureFixture {
    /// `listeners` are declared in order; `health_timeout_secs` is the
    /// bring-up's observation budget.
    fn new(label: &str, listeners: &[FixtureListener], health_timeout_secs: u64) -> Self {
        use std::os::unix::fs::PermissionsExt;

        let ambient_env = clean_fixture_environment();
        let temp = effigy_test_support::Fixture::workspace(&format!("effigy-exposure-{label}-"))
            .expect("fresh private root");
        let root = std::fs::canonicalize(temp.path()).expect("canonical private root");
        let repo = root.join("checkout");
        std::fs::create_dir_all(&repo).expect("mkdir checkout");
        let status = std::process::Command::new("git")
            .args(["init", "-q", "--initial-branch=main"])
            .current_dir(&repo)
            .status()
            .expect("git");
        assert!(status.success(), "fixture git init");
        effigy_core::worktree_scope::prepare_checkout_token(&repo)
            .expect("checkout runtime identity");

        let container_host_port = free_loopback_port();
        std::fs::write(
            repo.join("docker-compose.yml"),
            format!(
                "services:\n  app:\n    image: example:one\n    restart: \"no\"\n    ports:\n      - \"127.0.0.1:{container_host_port}:80\"\n"
            ),
        )
        .expect("write compose");

        std::fs::create_dir_all(repo.join("scripts")).expect("mkdir scripts");
        let mut declared = Vec::new();
        for listener in listeners {
            std::fs::write(
                repo.join(format!("scripts/{}.py", listener.name)),
                fixture_child_source(listener.child),
            )
            .expect("write listener child");
            declared.push((
                listener.name.to_owned(),
                listener.domain.to_owned(),
                free_loopback_port(),
                "/health".to_owned(),
            ));
        }
        let depends_on = BTreeMap::new();
        std::fs::write(
            repo.join("effigy.toml"),
            render_manifest(&declared, &depends_on, health_timeout_secs),
        )
        .expect("write manifest");
        crate::runner::test_support::migrate_declared_compose_files(&repo);

        let gateway_state = gateway_state("exposure-gw");
        let gateway = RunningHost::spawn(gateway_state.path());
        gateway.wait_until_ready();

        let state = root.join("docker-state");
        std::fs::create_dir_all(&state).expect("mkdir docker state");
        std::fs::write(state.join("mode"), "verified").expect("write the fake runtime mode");

        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).expect("mkdir bin");
        let docker = bin.join("docker");
        std::fs::write(
            &docker,
            FAKE_DOCKER.replace("@STATE@", &state.display().to_string()),
        )
        .expect("write fake docker");
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake docker");
        let colima = bin.join("colima");
        std::fs::write(
            &colima,
            "#!/bin/sh\ncase \"${1:-}\" in\n  status) printf 'Running\\n' ;;\nesac\nexit 0\n",
        )
        .expect("write fake colima");
        std::fs::set_permissions(&colima, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake colima");
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("mkdir private HOME");
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").expect("PATH"));
        let env = EnvGuard::set_many(&[
            ("HOME", Some(home.display().to_string())),
            ("PATH", Some(path)),
            ("EFFIGY_COMPOSE_BACKEND", Some("docker".to_owned())),
            (
                PRIVATE_STATE_ROOT_ENV,
                Some(gateway_state.path().display().to_string()),
            ),
            // A proof cannot wait out the production thirty-second progress
            // interval; the interval is the only thing this shortens.
            (
                "EFFIGY_TEST_HOST_PROCESS_PROGRESS_INTERVAL_MS",
                Some("150".to_owned()),
            ),
            (
                "EFFIGY_TEST_CONTAINER",
                Some("fixture-exposure-dev-app-1".to_owned()),
            ),
            (
                "EFFIGY_TEST_PROJECT",
                Some("fixture-exposure-dev".to_owned()),
            ),
            ("EFFIGY_TEST_WORKDIR", Some(repo.display().to_string())),
            ("EFFIGY_TEST_CHECKOUT", Some(repo.display().to_string())),
            ("EFFIGY_TEST_PORT", Some(container_host_port.to_string())),
        ]);
        ExposureFixture {
            _gateway: gateway,
            gateway_state,
            _temp: temp,
            root,
            container_host_port,
            state,
            declared,
            depends_on,
            health_timeout_secs,
            _ambient_env: ambient_env,
            _env: env,
        }
    }

    fn repo(&self) -> PathBuf {
        self.root.join("checkout")
    }

    /// Run `container up --detach` exactly as the command plane does.
    fn up(&self, output_json: bool) -> Result<String, crate::runner::error::RunnerError> {
        run_container_command(ContainerArgs {
            subcommand: ContainerSubcommand::Up {
                name: Some("e2e".to_owned()),
                system: None,
                attach: false,
                detach: true,
                no_vm_cache_drop: false,
                require_fresh_volumes: false,
            },
            repo_override: Some(self.repo()),
            output_json,
        })
    }

    fn routes(&self) -> BTreeMap<String, DesiredRoute> {
        // This is fixture observation after the command, not its production
        // route-read budget; allow a loaded host to open the private store.
        load_desired_routes_with_budget(self.gateway_state.path(), Duration::from_secs(30))
            .expect("read desired gateway routes")
            .into_iter()
            .map(|route| (route.domain.clone(), route))
            .collect()
    }

    fn live_domains(&self) -> Vec<String> {
        list_routes_sync(&private_paths(self.gateway_state.path()))
            .expect("list live gateway routes")
            .expect("fixture gateway is running")
            .into_iter()
            .map(|entry| entry.route.name)
            .collect()
    }

    /// The fake runtime reads the identity it reports from this file, exactly
    /// as a real backend reports the labels its containers carry.
    fn set_mode(&self, mode: &str) {
        std::fs::write(self.state.join("mode"), mode).expect("write the fake runtime mode");
    }

    /// Replace a listener's own program, as an edited checkout would.
    fn set_listener_child(&self, name: &str, child: &str) {
        std::fs::write(
            self.repo().join(format!("scripts/{name}.py")),
            fixture_child_source(child),
        )
        .expect("write the listener child");
    }

    /// Shorten the bring-up's observation budget for the next activation.
    fn set_health_budget(&mut self, secs: u64) {
        self.health_timeout_secs = secs;
        self.rewrite_manifest();
    }

    /// Change one listener's declared route domain, as an edited manifest
    /// would: every other declared field, the bind included, stays as it was.
    fn set_listener_domain(&mut self, name: &str, domain: &str) {
        let listener = self
            .declared
            .iter_mut()
            .find(|(listener, _, _, _)| listener == name)
            .unwrap_or_else(|| panic!("the fixture declares `{name}`"));
        listener.1 = domain.to_owned();
        self.rewrite_manifest();
    }

    /// Change one listener's declared readiness path.
    fn set_listener_readiness_path(&mut self, name: &str, path: &str) {
        let listener = self
            .declared
            .iter_mut()
            .find(|(listener, _, _, _)| listener == name)
            .unwrap_or_else(|| panic!("the fixture declares `{name}`"));
        listener.3 = path.to_owned();
        self.rewrite_manifest();
    }

    fn rewrite_manifest(&self) {
        std::fs::write(
            self.repo().join("effigy.toml"),
            render_manifest(&self.declared, &self.depends_on, self.health_timeout_secs),
        )
        .expect("rewrite manifest");
        // The template says `compose_file`; the checkout keeps the catalog
        // fragments its migration wrote, as a migrated consumer's does.
        crate::runner::test_support::migrate_declared_compose_files(&self.repo());
    }

    /// Declare that one listener depends on another, as an edited manifest
    /// would.
    fn set_listener_dependency(&mut self, name: &str, dependencies: &[&str]) {
        self.depends_on.insert(
            name.to_owned(),
            dependencies
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
        );
        self.rewrite_manifest();
    }

    /// Stop everything this fixture started: host processes first, so no
    /// supervisor or child outlives the test.
    fn down(&self) {
        let stopped = run_container_command(ContainerArgs {
            subcommand: ContainerSubcommand::Down {
                name: Some("e2e".to_owned()),
                system: None,
                global: false,
                project: None,
                profile: None,
                volumes: false,
                no_vm_cache_drop: false,
                expect_lease_id: None,
                expect_lease_revision: None,
            },
            repo_override: Some(self.repo()),
            output_json: false,
        });
        assert!(
            stopped.is_ok(),
            "the fixture's own down must settle: {stopped:?}"
        );
    }
}

impl Drop for ExposureFixture {
    /// Nothing the fixture started outlives it, even when an assertion panics.
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut directories = vec![self.repo().join(".effigy/runtime/host-processes")];
            while let Some(directory) = directories.pop() {
                for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        directories.push(path);
                    } else if path.file_name().is_some_and(|name| {
                        let name = name.to_string_lossy();
                        name.ends_with(".log") || name.ends_with(".listener.json")
                    }) {
                        eprintln!(
                            "exposure listener {}: {:?}",
                            path.display(),
                            std::fs::read_to_string(&path)
                        );
                    }
                }
            }
        }
        let _ = run_container_command(ContainerArgs {
            subcommand: ContainerSubcommand::Down {
                name: Some("e2e".to_owned()),
                system: None,
                global: false,
                project: None,
                profile: None,
                volumes: false,
                no_vm_cache_drop: false,
                expect_lease_id: None,
                expect_lease_revision: None,
            },
            repo_override: Some(self.repo()),
            output_json: false,
        });
    }
}

fn fixture_process_exited(pid: u32) -> bool {
    matches!(
        process_state(pid),
        Observed::Absent(_) | Observed::Verified(ProcessState::Zombie, _)
    )
}

fn free_loopback_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .expect("reserve a loopback port")
        .local_addr()
        .expect("reserved address")
        .port()
}

fn one_listener(child: &'static str) -> [FixtureListener; 1] {
    [FixtureListener {
        name: "front",
        domain: FRONT_DOMAIN,
        child,
    }]
}

/// The child-output tail a failure text or progress line carries, bounded and
/// with the secret-shaped value replaced.
fn assert_bounded_redacted_tail(where_: &str, text: &str) {
    let mut segments = text.split("last child output: ");
    segments.next();
    let tails: Vec<_> = segments.collect();
    assert!(
        !tails.is_empty(),
        "{where_} names the child's output tail: {text}"
    );
    for tail in tails {
        // Strip trailing report prose after each named tail layer so the bound
        // measures the child-output excerpt itself rather than the enclosing
        // partial-exposure summary.
        let tail = tail
            .split("; its generation was settled")
            .next()
            .unwrap()
            .split("\nDetached activation settled")
            .next()
            .unwrap()
            .split("\n[withheld] ")
            .next()
            .unwrap();
        assert!(
            tail.len() <= TAIL_BOUND_BYTES,
            "{where_} bounds each tail: {tail}"
        );
        assert!(
            tail.contains("DB_PASSWORD=<redacted>") || tail.contains("EFFIGY_TOKEN=<redacted>"),
            "{where_} redacts each tail: {tail}"
        );
        assert!(
            !tail.contains("hunter2") && !tail.contains("abcd1234"),
            "{where_} never prints a secret: {tail}"
        );
    }
}

/// The brief's core case, through the real command: one ready container
/// service and one listener answering 500. Only the container route survives,
/// and the failure text names the withheld route, its status and the child's
/// own bounded, redacted output.
#[test]
fn detached_up_keeps_the_container_route_and_reports_the_withheld_listener() {
    let fixture = ExposureFixture::new("text", &one_listener(REFUSING_CHILD), 30);
    let started = Instant::now();
    let error = fixture
        .up(false)
        .expect_err("a withheld listener route fails the detached invocation");
    let elapsed = started.elapsed();
    let text = error.to_string();
    assert!(
        elapsed < Duration::from_secs(60),
        "a definite 500 is a terminal refusal, not a 300s readiness wait: {elapsed:?}"
    );
    assert!(
        text.contains("partial exposure"),
        "the failure reports partial exposure: {text}"
    );
    assert!(
        text.contains(CONTAINER_DOMAIN),
        "the container's published route is named: {text}"
    );
    assert!(
        text.contains(&format!("`front` kept route {FRONT_DOMAIN} withheld")),
        "the withheld listener route is named: {text}"
    );
    assert!(
        text.contains("status_mismatch") && text.contains("500"),
        "the observed status is named: {text}"
    );
    assert_bounded_redacted_tail("the detached failure text", &text);
    assert!(
        text.len() <= 2_500,
        "the whole refusal stays bounded, got {} bytes: {text}",
        text.len()
    );
    assert!(
        !text.contains("readiness and exposure are unverified"),
        "a settled partial exposure is not an unverified activation: {text}"
    );

    let table = fixture.routes();
    let container = table
        .get(CONTAINER_DOMAIN)
        .unwrap_or_else(|| panic!("the verified container route stays published: {table:?}"));
    assert_eq!(
        container.target.as_deref(),
        Some(format!("127.0.0.1:{}", fixture.container_host_port).as_str())
    );
    assert!(
        !table.contains_key(FRONT_DOMAIN),
        "the withheld listener has no route: {table:?}"
    );
    assert_eq!(fixture.live_domains(), [CONTAINER_DOMAIN]);
    fixture.down();
    assert!(
        !fixture.routes().contains_key(CONTAINER_DOMAIN),
        "down withdraws the environment's routes"
    );
    assert!(fixture.live_domains().is_empty());
}

/// The same failure in JSON: a partial exposure envelope, not an unavailable
/// activation, carrying both sides of the route decision and the same bounded,
/// redacted tail.
#[test]
fn detached_up_json_names_partial_exposure_and_the_withheld_listener() {
    let fixture = ExposureFixture::new("json", &one_listener(REFUSING_CHILD), 30);
    let error = fixture
        .up(true)
        .expect_err("a withheld listener route fails the detached invocation");
    let rendered = error
        .json_error_details()
        .unwrap_or_else(|| panic!("the JSON failure carries its envelope: {error}"));
    let document: serde_json::Value = serde_json::from_str(rendered).expect("json failure");
    assert_eq!(document["state"], "partial");
    assert_eq!(document["phase"], "listener_exposure");
    assert_eq!(document["failure_kind"], "managed_listener_exposure");
    assert_eq!(document["exposure"], "partial");
    assert_eq!(document["readiness"], "verified");
    let exposed = document["exposed_routes"]
        .as_array()
        .expect("exposed routes");
    assert!(
        exposed.iter().any(|route| route
            .as_str()
            .is_some_and(|route| route.contains(CONTAINER_DOMAIN))),
        "the published container route is named: {document}"
    );
    let withheld = document["withheld_routes"]
        .as_array()
        .expect("withheld routes");
    assert_eq!(withheld.len(), 1, "{document}");
    assert_eq!(withheld[0]["listener"], "front");
    assert_eq!(withheld[0]["route_domain"], FRONT_DOMAIN);
    assert_eq!(withheld[0]["observed_status"], 500);
    let tail = withheld[0]["output_tail"]
        .as_str()
        .unwrap_or_else(|| panic!("the JSON withheld route carries the tail: {document}"));
    assert!(
        tail.len() <= TAIL_BOUND_BYTES,
        "the JSON tail is bounded, got {} bytes: {tail}",
        tail.len()
    );
    assert!(
        tail.contains("DB_PASSWORD=<redacted>") && !tail.contains("hunter2"),
        "the JSON tail keeps the key and redacts the value: {tail}"
    );
    let detail = withheld[0]["detail"].as_str().unwrap_or_default();
    assert!(
        !detail.contains("hunter2") && !detail.contains("abcd1234"),
        "the JSON detail is redacted too: {detail}"
    );
    assert!(
        detail.len() <= 1_000,
        "the JSON detail is bounded, got {} bytes",
        detail.len()
    );
    assert!(
        !fixture.routes().contains_key(FRONT_DOMAIN),
        "the listener route stays absent"
    );
    fixture.down();
}

/// A retry policy cannot keep a withheld start alive. In particular, a port
/// collision fails before the first child emits Active, so trying to detach
/// that supervisor would wait indefinitely for an event it never publishes.
#[test]
fn detached_up_settles_retrying_failures_before_detaching_healthy_listeners() {
    for collision in [true, false] {
        let fixture = ExposureFixture::new(
            "retrying-failure",
            &[
                FixtureListener {
                    name: "front",
                    domain: FRONT_DOMAIN,
                    child: REFUSING_CHILD,
                },
                FixtureListener {
                    name: "api",
                    domain: API_DOMAIN,
                    child: READY_CHILD,
                },
            ],
            30,
        );
        let manifest_path = fixture.repo().join("effigy.toml");
        let manifest = std::fs::read_to_string(&manifest_path).expect("fixture manifest");
        std::fs::write(
            &manifest_path,
            manifest.replace("restart = \"never\"", "restart = \"on-failure\""),
        )
        .expect("declare retrying listeners");
        let foreign = collision.then(|| {
            TcpListener::bind((Ipv4Addr::LOCALHOST, fixture.declared[0].2))
                .expect("foreign listener on the declared port")
        });
        let started = Instant::now();
        let error = fixture.up(true).expect_err("front is withheld");
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "a failed pre-child start must not wait for Active at detach"
        );
        let document: serde_json::Value =
            serde_json::from_str(error.json_error_details().expect("partial exposure JSON"))
                .expect("JSON document");
        assert_eq!(document["withheld_routes"][0]["listener"], "front");
        let detail = document["withheld_routes"][0]["detail"].as_str().unwrap();
        assert!(
            detail.contains(if collision {
                "already answers"
            } else {
                "status_mismatch"
            }),
            "the original refusal is retained: {document}"
        );
        let state = crate::runner::host_process::listener_observation_for_test(
            &fixture
                .repo()
                .join(".effigy/runtime/host-processes/e2e/effigy/front.listener.json"),
        );
        assert_eq!(state["status"], "failed");
        assert_eq!(state["custody_nonce"].is_null(), collision);
        assert!(state["route_owner"].is_null());
        let run = state["run"]
            .as_str()
            .expect("failed run id")
            .parse()
            .expect("exact failed run");
        let crate::runner::task_engine::Lookup::Found(record) =
            crate::runner::task_engine::lookup_checkout(&fixture.repo(), run)
        else {
            panic!("failed listener run is retained");
        };
        assert!(record.closed());
        assert_eq!(record.view.cleanup, Some("complete"));
        let table = fixture.routes();
        assert!(!table.contains_key(FRONT_DOMAIN), "{table:?}");
        assert!(table.contains_key(API_DOMAIN), "{table:?}");
        assert!(table.contains_key(CONTAINER_DOMAIN), "{table:?}");
        drop(foreign);
        fixture.down();
    }
}

/// Cold builds outlive the container observation window without losing custody.
/// The dependent starts only after the slow listener publishes verified readiness.
#[test]
fn detached_up_waits_for_a_cold_listener_and_starts_its_dependent() {
    let slow = format!(
        "import time\nprint('Compiling fixture-api', flush=True)\ntime.sleep(18)\n{READY_CHILD}"
    );
    let mut fixture = ExposureFixture::new(
        "cold-listener",
        &[
            FixtureListener {
                name: "front",
                domain: FRONT_DOMAIN,
                child: READY_CHILD,
            },
            FixtureListener {
                name: "api",
                domain: API_DOMAIN,
                child: READY_CHILD,
            },
        ],
        LISTENER_OBSERVATION_BUDGET_SECS,
    );
    fixture.set_listener_dependency("api", &["front"]);
    fixture.set_listener_child("front", &slow);
    let _ = take_listener_progress();
    let started = Instant::now();
    let result = fixture.up(false);
    let progress = take_listener_progress();
    let table = fixture.routes();
    fixture.down();
    result.expect("a listener building past the container budget becomes ready");
    assert!(started.elapsed() > Duration::from_secs(LISTENER_OBSERVATION_BUDGET_SECS));
    assert!(table.contains_key(FRONT_DOMAIN), "{table:?}");
    assert!(
        table.contains_key(API_DOMAIN),
        "the dependent publishes too: {table:?}"
    );
    assert!(table.contains_key(CONTAINER_DOMAIN), "{table:?}");
    assert!(
        progress
            .iter()
            .any(|line| line.contains("Compiling fixture-api")
                && line.contains("timeout has not started")),
        "{progress:?}"
    );
}

/// A child that exits before binding fails honestly, with bounded, redacted
/// progress and no listener route.
#[test]
fn detached_up_reports_a_build_exit_and_redacted_progress() {
    let fixture = ExposureFixture::new(
        "closed-port",
        &one_listener(CLOSED_PORT_CHILD),
        LISTENER_OBSERVATION_BUDGET_SECS,
    );
    let _ = take_listener_progress();
    let started = Instant::now();
    let error = fixture
        .up(false)
        .expect_err("a listener that never binds has no route");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(60),
        "the child exit ends the wait: {elapsed:?}"
    );
    let text = error.to_string();
    assert!(
        text.contains("exited with code 17"),
        "the failure names the child's exit: {text}"
    );

    // The wait itself printed the child's evidence, not just a formatter.
    let progress = take_listener_progress();
    assert!(
        !progress.is_empty(),
        "the closed-port wait reports progress while it waits"
    );
    assert!(
        progress
            .iter()
            .any(|line| line.contains("still starting") && line.contains("last child output:")),
        "the progress names the waiting listener and its child's output: {progress:?}"
    );
    // The first tick can precede the child's first write; every line that
    // carries the tail must carry the bounded, redacted one.
    for line in progress
        .iter()
        .filter(|line| line.contains("last child output:"))
    {
        assert_bounded_redacted_tail("the closed-port progress line", line);
    }

    let table = fixture.routes();
    assert!(
        table.contains_key(CONTAINER_DOMAIN),
        "the container's verified route stays published: {table:?}"
    );
    assert!(
        !table.contains_key(FRONT_DOMAIN),
        "the still-closed listener has no route: {table:?}"
    );
    fixture.down();
}

/// An open socket without a status spends its own readiness timeout even past
/// the container observation window. Progress names the supervisor's probe.
#[test]
fn detached_up_honors_the_listeners_own_readiness_timeout() {
    let fixture = ExposureFixture::new(
        "open-no-status",
        &one_listener(NO_STATUS_CHILD),
        LISTENER_OBSERVATION_BUDGET_SECS,
    );
    let _deadline_env = EnvGuard::set_many(&[(
        effigy_core::run_deadline::RUN_DEADLINE_ENV,
        Some("120000".to_owned()),
    )]);
    let manifest = fixture.repo().join("effigy.toml");
    let contents = std::fs::read_to_string(&manifest).expect("fixture manifest");
    std::fs::write(
        &manifest,
        contents.replace("timeout_secs = 300", "timeout_secs = 18"),
    )
    .expect("declare the listener's own timeout");
    let _ = take_listener_progress();
    let started = Instant::now();
    let error = fixture
        .up(false)
        .expect_err("no HTTP status means no route");
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(
        std::fs::read_to_string(fixture.repo().join("deadline-env"))
            .expect("listener startup records its inherited deadline"),
        "<unset>",
        "the detached listener child does not inherit the invoking command's deadline"
    );
    let text = error.to_string();
    assert!(text.contains("timed out after 18s"), "{text}");
    assert!(!text.contains("observation budget expired"), "{text}");
    assert!(text.contains("no_status_line"), "{text}");
    assert!(text.contains("once its port opened"), "{text}");
    assert!(!text.contains("port is closed"), "{text}");
    assert!(!text.contains("had not opened its port"), "{text}");
    assert!(!text.contains("timeout has not started"), "{text}");

    let progress = take_listener_progress();
    let observed_open = progress
        .iter()
        .position(|line| line.contains("no_status_line"))
        .unwrap_or_else(|| panic!("the actual wait reports its observed probe: {progress:?}"));
    for line in &progress[observed_open..] {
        assert!(line.contains("readiness timeout is running"), "{line}");
        assert!(!line.contains("port is closed"), "{line}");
        assert!(!line.contains("timeout has not started"), "{line}");
    }
    let table = fixture.routes();
    assert!(table.contains_key(CONTAINER_DOMAIN), "{table:?}");
    assert!(!table.contains_key(FRONT_DOMAIN), "{table:?}");
    fixture.down();
}

/// An actual sibling failure does not prevent a later independent listener
/// from restarting and publishing its new generation.
#[test]
fn detached_up_second_activation_restarts_a_healthy_listener_after_sibling_failure() {
    let mut fixture = ExposureFixture::new(
        "reconcile",
        &[
            FixtureListener {
                name: "front",
                domain: FRONT_DOMAIN,
                child: READY_CHILD,
            },
            FixtureListener {
                name: "api",
                domain: API_DOMAIN,
                child: READY_CHILD,
            },
        ],
        30,
    );
    let first = fixture
        .up(false)
        .expect("the first activation exposes both listeners");
    assert!(first.contains("front"), "{first}");
    let published = fixture
        .routes()
        .get(API_DOMAIN)
        .expect("the first activation publishes the api route")
        .managed_listener
        .clone();
    assert!(published.is_some(), "the api route names its generation");

    // The next activation: the first child exits, and the independent api
    // still restarts rather than being skipped by a spent container budget.
    fixture.set_listener_child("front", CLOSED_PORT_CHILD);
    fixture.set_health_budget(LISTENER_OBSERVATION_BUDGET_SECS);
    let error = fixture
        .up(false)
        .expect_err("the listener that never binds withholds only its own route");
    let text = error.to_string();
    assert!(
        text.contains("partial exposure"),
        "the second activation reports partial exposure: {text}"
    );
    assert!(
        text.contains(&format!("`front` kept route {FRONT_DOMAIN} withheld")),
        "the listener that never opened is withheld: {text}"
    );
    assert!(
        !text.contains("`api` kept route"),
        "a listener the previous activation published is never called withheld: {text}"
    );
    assert!(
        text.contains(&format!("{API_DOMAIN} ->")),
        "the healthy listener stays in the exposed routes: {text}"
    );

    let table = fixture.routes();
    assert!(
        table.contains_key(CONTAINER_DOMAIN),
        "the container's verified route stays published: {table:?}"
    );
    let api = table
        .get(API_DOMAIN)
        .unwrap_or_else(|| panic!("the healthy listener keeps its route: {table:?}"));
    assert_ne!(
        api.managed_listener, published,
        "the independent listener publishes its replacement generation"
    );
    assert!(
        !table.contains_key(FRONT_DOMAIN),
        "the listener that never opened has no route: {table:?}"
    );
    fixture.down();
}

/// A listener that actually exits is settled before the command returns.
/// Releasing its bind barrier after the failure cannot publish a late route.
#[test]
fn detached_up_never_publishes_a_failed_listener_after_return() {
    let fixture = ExposureFixture::new(
        "late-bind",
        &one_listener(LATE_BIND_CHILD),
        LISTENER_OBSERVATION_BUDGET_SECS,
    );
    let started = Instant::now();
    let error = fixture
        .up(false)
        .expect_err("a listener that exits before binding withholds its route");
    let text = error.to_string();
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "the child's exit ends the wait"
    );
    assert!(
        text.contains("exited with code 17"),
        "the failure names the child's exit: {text}"
    );
    assert!(
        text.contains("settled before this activation returned"),
        "the failure says the failed generation was settled: {text}"
    );
    let child_pid: u32 = std::fs::read_to_string(fixture.repo().join("listener-started"))
        .expect("the failed listener recorded its child")
        .parse()
        .expect("recorded fixture child PID");
    // If the generation survived settlement, it is now permitted to bind. Its
    // recorded PID must be gone as well as its route, so a delayed scheduling
    // tick cannot turn the absent route into false evidence of settlement.
    std::fs::write(fixture.repo().join("allow-listener-bind"), "released\n")
        .expect("release the fixture child's bind barrier");
    std::thread::sleep(Duration::from_secs(1));
    let table = fixture.routes();
    assert!(
        !table.contains_key(FRONT_DOMAIN),
        "a settled generation publishes no late route: {table:?}"
    );
    assert!(table.contains_key(CONTAINER_DOMAIN), "{table:?}");
    assert!(
        fixture_process_exited(child_pid),
        "the recorded listener child must be stopped before the report"
    );
    let state = crate::runner::host_process::listener_observation_for_test(
        &fixture
            .repo()
            .join(".effigy/runtime/host-processes/e2e/effigy/front.listener.json"),
    );
    assert_eq!(
        state["status"], "failed",
        "the settled generation retains its actual failure: {state}"
    );
    let run = state["run"]
        .as_str()
        .expect("failed run")
        .parse()
        .expect("run id");
    let crate::runner::task_engine::Lookup::Found(record) =
        crate::runner::task_engine::lookup_checkout(&fixture.repo(), run)
    else {
        panic!("the failed run is retained");
    };
    assert!(
        record.closed(),
        "the failed run is settled before reporting"
    );
    fixture.down();
}

/// A replacement publishes the current domain and withdraws the old one even
/// when an independent sibling failed during the same activation.
#[test]
fn detached_up_reconciles_only_the_current_declaration() {
    let mut fixture = ExposureFixture::new(
        "changed-declaration",
        &[
            FixtureListener {
                name: "front",
                domain: FRONT_DOMAIN,
                child: READY_CHILD,
            },
            FixtureListener {
                name: "api",
                domain: API_DOMAIN,
                child: READY_CHILD,
            },
        ],
        30,
    );
    fixture
        .up(false)
        .expect("the first activation exposes both listeners");
    assert!(fixture.routes().contains_key(API_DOMAIN));

    // The second listener's declared domain changes; the first child exits.
    // The second listener still replaces its old generation.
    fixture.set_listener_domain("api", CHANGED_API_DOMAIN);
    fixture.set_listener_child("front", CLOSED_PORT_CHILD);
    fixture.set_health_budget(LISTENER_OBSERVATION_BUDGET_SECS);
    let error = fixture
        .up(false)
        .expect_err("the sibling failure is reported with partial exposure");
    let text = error.to_string();
    assert!(
        text.contains(&format!("`front` kept route {FRONT_DOMAIN} withheld")),
        "the listener that never bound is withheld: {text}"
    );
    assert!(
        !text.contains(&format!("`api` kept route {CHANGED_API_DOMAIN} withheld")),
        "the replacement is exposed: {text}"
    );
    let table = fixture.routes();
    assert!(table.contains_key(CHANGED_API_DOMAIN), "{table:?}");
    assert!(
        !table.contains_key(API_DOMAIN),
        "the settled generation no longer serves the route it published: {table:?}"
    );
    fixture.down();
}

/// A replacement that fails its current readiness is withheld and settled,
/// withdrawing its previous route and naming the observed status.
#[test]
fn detached_up_withholds_a_listener_that_fails_its_current_readiness() {
    let mut fixture = ExposureFixture::new(
        "changed-readiness",
        &[
            FixtureListener {
                name: "front",
                domain: FRONT_DOMAIN,
                child: READY_CHILD,
            },
            FixtureListener {
                name: "api",
                domain: API_DOMAIN,
                child: PATH_SENSITIVE_CHILD,
            },
        ],
        30,
    );
    fixture
        .up(false)
        .expect("the first activation exposes both listeners");
    assert!(fixture.routes().contains_key(API_DOMAIN));

    // The second listener's new readiness path answers 503; the first child
    // exits. The second listener must still verify its current declaration.
    fixture.set_listener_readiness_path("api", "/health-broken");
    fixture.set_listener_child("front", CLOSED_PORT_CHILD);
    fixture.set_health_budget(LISTENER_OBSERVATION_BUDGET_SECS);
    let error = fixture
        .up(false)
        .expect_err("a listener that fails its current readiness has no route");
    let text = error.to_string();
    assert!(
        text.contains(&format!("`api` kept route {API_DOMAIN} withheld")),
        "the current declaration's route is withheld: {text}"
    );
    assert!(
        text.contains("/health-broken") && text.contains("status_mismatch"),
        "the refusal names the current readiness request: {text}"
    );
    assert!(
        text.contains("HTTP 503"),
        "the refusal carries the status it observed: {text}"
    );
    assert!(
        text.contains("settled before this activation returned"),
        "the generation that failed the current readiness is settled: {text}"
    );

    let table = fixture.routes();
    assert!(
        !table.contains_key(API_DOMAIN),
        "the withheld listener's route is withdrawn from the store: {table:?}"
    );
    assert!(
        table.contains_key(CONTAINER_DOMAIN),
        "the container's verified route stays published: {table:?}"
    );
    fixture.down();
}

/// A secret-shaped value longer than the log window never leaks through the
/// failure or the progress surface, because a line whose marker is outside the
/// window is dropped instead of printed unredacted (effigy#455).
#[test]
fn detached_up_never_prints_a_secret_whose_marker_left_the_window() {
    let fixture =
        ExposureFixture::new("long-secret", &one_listener(LONG_SECRET_REFUSING_CHILD), 30);
    let error = fixture
        .up(false)
        .expect_err("the refusing listener withholds its route");
    let text = error.to_string();
    assert!(
        !text.contains("s3cr3tvalue"),
        "the failure text never prints a value whose marker was cut: {text}"
    );

    let fixture = ExposureFixture::new(
        "long-secret-json",
        &one_listener(LONG_SECRET_REFUSING_CHILD),
        30,
    );
    let error = fixture
        .up(true)
        .expect_err("the refusing listener withholds its route");
    let rendered = error
        .json_error_details()
        .unwrap_or_else(|| panic!("the JSON failure carries its envelope: {error}"));
    assert!(
        !rendered.contains("s3cr3tvalue"),
        "the JSON failure never prints a value whose marker was cut: {rendered}"
    );

    let fixture = ExposureFixture::new(
        "long-secret-progress",
        &one_listener(LONG_SECRET_CLOSED_CHILD),
        LISTENER_OBSERVATION_BUDGET_SECS,
    );
    let _ = take_listener_progress();
    let _ = fixture
        .up(false)
        .expect_err("the never-binding listener withholds its route");
    let progress = take_listener_progress();
    assert!(
        !progress.is_empty(),
        "the closed-port wait still reports progress"
    );
    for line in &progress {
        assert!(
            !line.contains("s3cr3tvalue"),
            "a progress line never prints a value whose marker was cut: {line}"
        );
    }
    fixture.down();
}

#[test]
fn detached_up_redacts_fully_captured_boundary_values_on_all_surfaces() {
    let fixture = ExposureFixture::new("boundary-secret", &one_listener(BOUNDARY_315_REFUSING), 30);
    let _ = take_listener_progress();
    let error = fixture
        .up(true)
        .expect_err("listener refuses readiness after its output is captured");
    let human = error.to_string();
    let json = error.json_error_details().expect("JSON details");
    let progress = take_listener_progress();
    let document: serde_json::Value = serde_json::from_str(json).expect("JSON failure envelope");
    let captured_tail = document["withheld_routes"][0]["output_tail"]
        .as_str()
        .expect("JSON carries the final captured listener tail");
    assert!(json.contains("EFFIGY_TOKEN=<redacted>"), "{json}");
    assert!(
        captured_tail.contains("EFFIGY_TOKEN=<redacted>"),
        "{captured_tail}"
    );

    // Progress is sampled, so it is a negative-only safety check. The final
    // failure envelope and the captured run log are deterministic witnesses.
    for (surface, value) in [
        ("progress", progress.join("\n")),
        ("human output", human),
        ("JSON", json.to_owned()),
        ("captured listener tail", captured_tail.to_owned()),
    ] {
        assert!(
            !value.contains("canary"),
            "raw secret on {surface}: {value}"
        );
    }
    fixture.down();
}

/// A dependent whose dependency is withheld withholds its own route, and the
/// generation it used to run is settled: a dependency declaration that changed
/// since that generation started must not leave its old route served behind a
/// report that withholds it (effigy#455).
#[test]
fn detached_up_withholds_a_dependent_whose_dependency_is_withheld() {
    let mut fixture = ExposureFixture::new(
        "dependent",
        &[
            FixtureListener {
                name: "front",
                domain: FRONT_DOMAIN,
                child: READY_CHILD,
            },
            FixtureListener {
                name: "api",
                domain: API_DOMAIN,
                child: READY_CHILD,
            },
        ],
        30,
    );
    fixture
        .up(false)
        .expect("the first activation exposes both listeners independently");
    assert!(fixture.routes().contains_key(API_DOMAIN));

    // The next declaration chains api on front, and front refuses readiness.
    fixture.set_listener_dependency("api", &["front"]);
    fixture.set_listener_child("front", REFUSING_CHILD);
    let error = fixture
        .up(false)
        .expect_err("a withheld dependency withholds its dependent");
    let text = error.to_string();
    assert!(
        text.contains(&format!("`front` kept route {FRONT_DOMAIN} withheld")),
        "the failing dependency is withheld: {text}"
    );
    assert!(
        text.contains(&format!("`api` kept route {API_DOMAIN} withheld")),
        "the dependent is withheld: {text}"
    );
    assert!(
        text.contains("its dependency `front`"),
        "the dependent names the dependency that withheld it: {text}"
    );
    assert!(
        text.contains("no longer serves a route this activation does not expose"),
        "the dependent's previous generation is settled: {text}"
    );

    let table = fixture.routes();
    assert!(
        !table.contains_key(FRONT_DOMAIN),
        "the withheld dependency has no route: {table:?}"
    );
    assert!(
        !table.contains_key(API_DOMAIN),
        "the dependent's previous generation no longer serves its route: {table:?}"
    );
    assert!(
        table.contains_key(CONTAINER_DOMAIN),
        "the container's verified route stays published: {table:?}"
    );
    fixture.down();
}

#[test]
fn detached_up_stops_a_previous_process_when_its_new_dependency_is_withheld() {
    let mut fixture = ExposureFixture::new(
        "plain-dependent",
        &[
            FixtureListener {
                name: "front",
                domain: FRONT_DOMAIN,
                child: READY_CHILD,
            },
            FixtureListener {
                name: "api",
                domain: API_DOMAIN,
                child: READY_CHILD,
            },
        ],
        30,
    );
    // Start api as a plain process, independently of front.
    let declare_plain_api = |fixture: &ExposureFixture| {
        let path = fixture.repo().join("effigy.toml");
        let mut manifest: toml::Value =
            toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let api = manifest["containers"]["e2e"]["host_processes"][1]
            .as_table_mut()
            .unwrap();
        api.remove("listener");
        api.insert("run".into(), toml::Value::String(
            "exec python3 -c 'import os, time; open(\"api.pid\", \"w\").write(str(os.getpid())); time.sleep(300)'".into(),
        ));
        std::fs::write(path, toml::to_string(&manifest).unwrap()).unwrap();
    };
    declare_plain_api(&fixture);
    fixture.up(false).expect("independent processes start");
    let pid_file = fixture.repo().join("api.pid");
    let deadline = Instant::now() + Duration::from_secs(10);
    let pid: u32 = loop {
        if let Some(pid) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.parse().ok())
        {
            break pid;
        }
        assert!(Instant::now() < deadline, "plain process wrote its PID");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(matches!(
        process_state(pid),
        Observed::Verified(ProcessState::Active, _)
    ));
    // Give the existing process a dependency it never recorded before.
    fixture.set_listener_dependency("api", &["front"]);
    declare_plain_api(&fixture);
    fixture.set_listener_child("front", REFUSING_CHILD);
    fixture.up(false).expect_err("front is withheld");
    assert!(
        fixture_process_exited(pid),
        "the plain dependent's previous generation must stop too"
    );
    assert!(fixture.routes().contains_key(CONTAINER_DOMAIN));
    fixture.down();
}

/// An actual prerequisite exit withholds a newly declared dependent and
/// settles the independent generation it ran before.
#[test]
fn detached_up_build_exit_settles_a_withheld_dependents_old_generation() {
    let mut fixture = ExposureFixture::new(
        "dependent-budget",
        &[
            FixtureListener {
                name: "front",
                domain: FRONT_DOMAIN,
                child: READY_CHILD,
            },
            FixtureListener {
                name: "api",
                domain: API_DOMAIN,
                child: READY_CHILD,
            },
        ],
        30,
    );
    fixture
        .up(false)
        .expect("the first activation exposes both listeners independently");
    assert!(fixture.routes().contains_key(API_DOMAIN));

    // The next declaration chains api on front, whose build now exits before
    // binding. The dependent's previous generation must be settled too.
    fixture.set_listener_dependency("api", &["front"]);
    fixture.set_listener_child("front", CLOSED_PORT_CHILD);
    fixture.set_health_budget(LISTENER_OBSERVATION_BUDGET_SECS);
    let error = fixture
        .up(false)
        .expect_err("the declared chain withholds both routes");
    let text = error.to_string();
    assert!(
        text.contains(&format!("`front` kept route {FRONT_DOMAIN} withheld")),
        "the listener that never bound is withheld: {text}"
    );
    assert!(
        text.contains(&format!("`api` kept route {API_DOMAIN} withheld")),
        "the dependent is withheld, not reconciled: {text}"
    );
    assert!(
        !text.contains(&format!("{API_DOMAIN} ->")),
        "the dependent is never reported exposed: {text}"
    );
    assert!(
        text.contains("its dependency `front` did not become ready"),
        "the dependent names the withheld dependency: {text}"
    );

    let table = fixture.routes();
    assert!(
        !table.contains_key(FRONT_DOMAIN),
        "the settled listener has no route: {table:?}"
    );
    assert!(
        !table.contains_key(API_DOMAIN),
        "the dependent's old generation no longer serves its route: {table:?}"
    );
    assert!(
        table.contains_key(CONTAINER_DOMAIN),
        "the container's verified route stays published: {table:?}"
    );
    fixture.down();
}

/// An uncertain container identity publishes no route at all: the refusal comes
/// before any route write.
#[test]
fn detached_up_with_an_uncertain_identity_publishes_no_route() {
    let fixture = ExposureFixture::new("uncertain", &one_listener(READY_CHILD), 30);
    fixture.set_mode("uncertain");
    let error = fixture
        .up(false)
        .expect_err("an uncertain container identity must not be routed");
    let text = error.to_string();
    assert!(
        text.contains(
            "full-ID/project/service/oneoff/running/checkout/scope ownership does not match"
        ),
        "the refusal names the identity it could not verify: {text}"
    );
    let table = fixture.routes();
    assert!(
        !table.contains_key(CONTAINER_DOMAIN),
        "an uncertain identity publishes no container route: {table:?}"
    );
    assert!(
        !table.contains_key(FRONT_DOMAIN),
        "no listener route is published either: {table:?}"
    );
    fixture.down();
}

/// A retry after the listener recovers publishes its own route and leaves the
/// container's verified route exactly as it was: a route is replaced only by its
/// own owner, never duplicated.
#[test]
fn detached_up_retry_after_listener_recovery_publishes_its_own_route() {
    let fixture = ExposureFixture::new("retry", &one_listener(REFUSING_CHILD), 30);
    let _ = fixture
        .up(false)
        .expect_err("the first attempt withholds the listener route");
    assert!(!fixture.routes().contains_key(FRONT_DOMAIN));

    // The listener's own child now answers the declared status.
    fixture.set_listener_child("front", READY_CHILD);

    let rendered = fixture
        .up(false)
        .expect("a recovered listener exposes every declared route");
    assert!(
        rendered.contains("front"),
        "the bring-up reports the listener it published: {rendered}"
    );
    let table = fixture.routes();
    assert!(
        table.contains_key(FRONT_DOMAIN),
        "the recovered listener registers its own route: {table:?}"
    );
    let container = table
        .get(CONTAINER_DOMAIN)
        .expect("the container route is still published");
    assert_eq!(
        container.target.as_deref(),
        Some(format!("127.0.0.1:{}", fixture.container_host_port).as_str())
    );
    assert_eq!(
        table
            .values()
            .filter(|route| route.source == "container")
            .count(),
        1,
        "exactly one container route, not a duplicate: {table:?}"
    );
    fixture.down();
}
