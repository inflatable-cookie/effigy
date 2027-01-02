//! The run supervisor's strict-fake lifecycle matrix (contract 052 §12.3,
//! effigy#235): front end (TUI, attached text, detached) × stop (request,
//! interrupt, handover, client or owner SIGKILL) against the real binary and a
//! fake Compose backend whose unmodelled calls fail. The full prior × children
//! cross product stays in the kernel model test
//! `run_supervision_matrix_recovery_stop_and_attachment_release_are_idempotent`;
//! each cell here is the one end-to-end representative per front end and stop
//! (Q-013 ruling 2), with a partial prior and one failed child. Every cell
//! asserts exactly one environment down, no surviving owned process, a closed
//! run with complete cleanup, and an immediate restart.
use super::*;
use effigy_test_support::process::FixtureCommandExt;
use std::os::unix::process::CommandExt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Front {
    Tui,
    Text,
    Detached,
}
#[derive(Clone, Copy, Debug)]
enum Stop {
    /// `serve stop`: the kernel stop request.
    Request,
    /// INT to an attached client (it requests the stop and waits); TERM to
    /// the supervisor of a detached run.
    Interrupt,
    /// `container other up` hands the environment over: it settles the
    /// bound run first.
    Handover,
    /// SIGKILL to an attached client (owning-client death); SIGKILL to the
    /// supervisor of a detached run (its sentinel settles).
    Kill,
}

// This is the fake Docker backend's data-plane proxy. Bind port 0 in the
// component that keeps the socket, and publish only after listen succeeds.
// Its real command identifies it as docker-proxy to the unchanged host-listener
// validator; no listener inventory is stubbed or suppressed.
struct MatrixProxy {
    address: SocketAddr,
    /// Kept alive for the case's lifetime and reaped on drop.
    _owner: ManagedSupervisor,
}

impl MatrixProxy {
    fn bind(root: &Path) -> Self {
        let script = root.join("matrix-docker-proxy.pl");
        let report = root.join("matrix-proxy.address");
        let output = root.join("matrix-proxy.log");
        fs::write(&script, PROXY).expect("private Docker proxy script");
        let log = fs::File::create(&output).expect("proxy log");
        // perl is native on macOS and Linux, so the name set here is what `ps`
        // reports; a Python shim on macOS would re-exec and drop it.
        let mut command = Command::new("perl");
        // A container runtime's publisher presents itself as docker-proxy, and
        // the host listener inventory classifies it by that name.
        std::os::unix::process::CommandExt::arg0(&mut command, "docker-proxy");
        command
            .arg(&script)
            .arg(&report)
            .stdin(Stdio::null())
            .stdout(log.try_clone().expect("proxy stdout"))
            .stderr(log)
            .process_group(0);
        let mut owner = ManagedSupervisor(command.spawn_owned().expect("private Docker proxy"));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                owner.0.try_wait().expect("poll proxy").is_none(),
                "proxy exited before publication: {}",
                fs::read_to_string(&output).unwrap_or_default()
            );
            if let Ok(address) = fs::read_to_string(&report) {
                return Self {
                    address: address.parse().expect("bound proxy address"),
                    _owner: owner,
                };
            }
            assert!(
                Instant::now() < deadline,
                "proxy did not publish its address"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

const PROXY: &str = r#"use IO::Socket::INET;
my $report = $ARGV[0];
(my $base = $report) =~ s/\.[^.\/]*$//;
my $server = IO::Socket::INET->new(LocalAddr => '127.0.0.1:0', Listen => 16, ReuseAddr => 1) or die "listen: $!";
open(my $pid_file, '>', "$base.pid") or die "pid: $!";
print $pid_file $$;
close $pid_file;
open(my $next, '>', "$base.next") or die "next: $!";
print $next '127.0.0.1:' . $server->sockport;
close $next;
rename("$base.next", $report) or die "publish: $!";
while (my $connection = $server->accept) {
  my $request = '';
  eval { local $SIG{ALRM} = sub { die "timeout\n" }; alarm 1; $connection->recv($request, 4096); alarm 0; 1 };
  print $connection "HTTP/1.1 200 OK\r\nContent-Length: 12\r\nConnection: close\r\n\r\nmatrix proxy";
  close $connection;
}
"#;

struct Case<'a> {
    root: PathBuf,
    state: PathBuf,
    home: PathBuf,
    // The run's control socket lives under HOME, so HOME stays short enough
    // for a Unix socket path (SUN_LEN).
    _home: effigy_test_support::Fixture,
    gateway: &'a Path,
    effects: &'a HostEffectSentinels,
    foreign_ca: &'a Path,
    log: PathBuf,
    /// The case's PATH: its inventory directory, then the shared sentinels.
    path: std::ffi::OsString,
    _proxy: MatrixProxy,
}
impl<'a> Case<'a> {
    fn new(
        base: &Path,
        gateway: &'a Path,
        effects: &'a HostEffectSentinels,
        foreign_ca: &'a Path,
    ) -> Self {
        fs::create_dir_all(base).expect("case root");
        let root = base.canonicalize().expect("canonical case");
        // A down retains persistent domain ownership. Different checkout
        // cases sharing one private gateway need distinct domains; each
        // case still reuses its domain across restart and handover.
        let domain = format!(
            "{}.matrix.test",
            root.file_name()
                .expect("case directory name")
                .to_string_lossy()
        );
        let proxy = MatrixProxy::bind(&root);
        let port = proxy.address.port();
        // The proxy is the container runtime's publisher for this port, so the
        // host listener inventory must name it as one. This case's `lsof` reports
        // the proxy's own pid on its port and no listener anywhere else; the
        // proxy's command line then reads as `docker-proxy`. Without this the
        // pre-up port check would see an unnamed foreign listener.
        let lsof_bin = root.join("lsof-bin");
        fs::create_dir(&lsof_bin).expect("case inventory directory");
        let lsof = lsof_bin.join("lsof");
        fs::write(
            &lsof,
            format!(
                "#!/bin/sh\ncase \"$*\" in\n  *-iTCP:{port}*)\n    case \"$*\" in\n      *-F*) printf 'p%s\\ncdocker-proxy\\nf3\\n' \"$(cat '{pid}')\" ;;\n      *) printf 'COMMAND PID USER FD TYPE DEVICE SIZE/OFF NODE NAME\\ndocker-proxy %s user 3u IPv4 0 0t0 TCP 127.0.0.1:{port} (LISTEN)\\n' \"$(cat '{pid}')\" ;;\n    esac\n    exit 0 ;;\nesac\nexit 1\n",
                pid = root.join("matrix-proxy.pid").display(),
            ),
        )
        .expect("case inventory");
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&lsof, fs::Permissions::from_mode(0o700))
                .expect("executable inventory");
        }
        let path = std::env::join_paths(
            std::iter::once(lsof_bin.clone()).chain(std::env::split_paths(&effects.env_path)),
        )
        .expect("case PATH");
        let state = root.join("engine");
        let short_home =
            effigy_test_support::Fixture::short_home("e235-").expect("short private home");
        let home = short_home.path().canonicalize().expect("canonical home");
        fs::create_dir(&state).expect("private engine state");
        fs::write(
            home.join(".profile"),
            format!("PATH='{}':$PATH\nexport PATH\n", path.to_string_lossy()),
        )
        .expect("login path");
        let wrapper = root.join("effigy-wrapper");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport PATH='{}':$PATH\nexec '{}' \"$@\"\n",
                path.to_string_lossy(),
                EFFIGY
            ),
        )
        .expect("wrapper");
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700))
            .expect("executable wrapper");
        let mut manifest = String::from("[tasks.serve]\nmode = \"tui\"\nworkspace = \"app\"\ncontainer_lifecycle = true\nconcurrent = [\n  { role = \"lifecycle\", start = 1 },\n");
        for child in ["api", "jobs"] {
            let run = format!(
                "env EFFIGY_INTERNAL_CONTAINER_HANDOFF=1 '{}' hold-{child}",
                wrapper.display()
            );
            manifest.push_str(&format!(
                "  {{ name = \"{child}\", run = {}, start = 2 }},\n",
                toml_quote(&run)
            ));
        }
        manifest.push_str("]\n");
        for child in ["api", "jobs"] {
            let run = format!("printf '%s\\n' \"$$\" > '{root}/work-{child}.pid.tmp' && mv '{root}/work-{child}.pid.tmp' '{root}/work-{child}.pid'; if [ -f '{root}/fail-{child}' ]; then exit 7; fi; exec sleep 3600", root = root.display());
            manifest.push_str(&format!(
                "[tasks.hold-{child}]\nrun_in = \"host\"\nrun = {}\n",
                toml_quote(&run)
            ));
        }
        manifest.push_str("[systems]\ndefault = \"dev\"\n[systems.dev]\ndefault_workspace = \"app\"\n[systems.dev.workspaces.app]\ncontainer = \"stack\"\n[containers]\ndefault = \"stack\"\n");
        for environment in ["stack", "other"] {
            manifest.push_str(&format!("[containers.{environment}]\ndriver = \"colima\"\nstartup = \"detached\"\nprofile = \"matrix\"\nproject_name = \"matrix-{environment}\"\nprimary_service = \"app\"\nworking_dir = {}\n[containers.{environment}.services.app]\ncatalog = \"{environment}-app\"\n[containers.{environment}.services.db]\ncatalog = \"{environment}-db\"\n[containers.{environment}.host]\nports = [\"{port}:8080\"]\n[containers.{environment}.dns]\nroutes = [{{ domain = \"{domain}\", tls = false, service = \"app\", port = {port} }}]\n[containers.{environment}.lifecycle]\non_task_exit = \"stop\"\ndetach_timeout_secs = 1\n", toml_quote(&root.display().to_string())));
            let project = format!("matrix-{environment}");
            let mut rows = String::new();
            let ids = if environment == "stack" {
                [("app", "a".repeat(64)), ("db", "b".repeat(64))]
            } else {
                [("app", "c".repeat(64)), ("db", "d".repeat(64))]
            };
            for (service, id) in ids {
                let name = format!("{project}-{service}-1");
                let ports = if service == "app" {
                    format!("127.0.0.1:{port}->8080/tcp")
                } else {
                    String::new()
                };
                rows.push_str(&format!(
                    "{name}\tUp 1 minute\t{ports}\t{project}\t{}\t{service}\tFalse\n",
                    root.display()
                ));
                let published = if service == "app" {
                    serde_json::json!({"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":port.to_string()}]})
                } else {
                    serde_json::json!({})
                };
                let proof = serde_json::json!([{"Id":id,"Name":format!("/{name}"),"State":{"Status":"running","Running":true},"Config":{"Labels":{"com.docker.compose.project":project,"com.docker.compose.service":service,"com.docker.compose.oneoff":"False","com.effigy.checkout":root}},"NetworkSettings":{"Ports":published}}]);
                fs::write(
                    state.join(format!("inspect-{name}.json")),
                    proof.to_string(),
                )
                .expect("owned proof");
                fs::write(state.join(format!("inspect-{id}.json")), proof.to_string())
                    .expect("owned proof by id");
            }
            fs::write(state.join(format!("ps-{project}.txt")), rows).expect("owned inventory");
        }
        fs::write(root.join("effigy.toml"), manifest).expect("manifest");
        for environment in ["stack", "other"] {
            effigy_test_support::catalog::write_catalog_service(
                &root,
                &format!("{environment}-app"),
                &format!("image: alpine\nports:\n  - \"{port}:8080\"\n"),
            )
            .expect("fixture service");
            effigy_test_support::catalog::write_catalog_service(
                &root,
                &format!("{environment}-db"),
                "image: alpine\n",
            )
            .expect("fixture service");
        }
        fs::write(root.join("volume-data"), "retained matrix data").expect("volume sentinel");
        fs::write(root.join("matrix-adapter.pl"), ADAPTER).expect("private adapter");
        Self {
            log: root.join("docker.log"),
            root,
            state,
            home,
            _home: short_home,
            gateway,
            effects,
            foreign_ca,
            path,
            _proxy: proxy,
        }
    }
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(EFFIGY);
        command
            .env_clear()
            .env("TMPDIR", std::env::temp_dir())
            .env("TMP", std::env::temp_dir())
            .env("TEMP", std::env::temp_dir())
            .args(args)
            .current_dir(&self.root)
            .env("HOME", &self.home)
            .env("EFFIGY_TEST_CONTAINERS_HOME", self.home.join(".effigy"))
            .env("PATH", &self.path)
            .env("EFFIGY_EXECUTABLE", self.root.join("effigy-wrapper"))
            .env("COLIMA_HOME", self.home.join("colima"))
            .env("EFFIGY_COMPOSE_BACKEND", "docker")
            .env("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", "1")
            .env("EFFIGY_GATEWAY_PRIVATE_STATE_ROOT", self.gateway)
            .env("EFFIGY_GATEWAY_MKCERT_BIN", &self.effects.private_mkcert)
            .env("EFFECT_LOG", &self.effects.log)
            .env("MKCERT_CALLS", &self.effects.mkcert_calls)
            .env("CAROOT", self.foreign_ca)
            .env("FOREIGN_CAROOT", self.foreign_ca)
            .env("FAKE_DOCKER_LOG", &self.log)
            .env("FAKE_OWNED_STATE", &self.state)
            .env(
                "MATRIX_TEST_BINARY",
                std::env::current_exe().expect("matrix helper image"),
            )
            .env("MATRIX_EXEC", "1")
            .env("MATRIX_ADAPTER", self.root.join("matrix-adapter.pl"))
            .env("MATRIX_ROOT", &self.root)
            .env("NO_COLOR", "1")
            .env_remove("EFFIGY_MANAGED_HEADLESS")
            .env_remove("EFFIGY_MANAGED_TUI");
        command
    }
    fn run(&self, args: &[&str]) -> Output {
        self.command(args)
            .output_owned()
            .expect("bounded fixture CLI")
    }
    fn success(&self, args: &[&str]) {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{args:?}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    /// A recorded partial prior: the exact admitted inputs, with only the
    /// completion mark removed. That is the state a restart meets most often.
    fn prepare_partial(&self) {
        self.success(&["container", "stack", "up", "--detach"]);
        fn remove_complete(dir: &Path) {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        remove_complete(&path);
                    } else if path
                        .file_name()
                        .is_some_and(|name| name == "stack.complete")
                    {
                        fs::remove_file(path).expect("partial admission");
                    }
                }
            }
        }
        remove_complete(&self.home);
        fs::write(self.state.join("missing-matrix-stack"), "prior owned state")
            .expect("prior state");
    }
    fn spawn(&self, front: Front, name: &str) -> Owner {
        let output = self.root.join(format!("{name}.out"));
        let file = fs::File::create(&output).expect("owner log");
        let mut command = self.command(match front {
            Front::Tui => &["serve"],
            Front::Text => &["serve", "--headless"],
            Front::Detached => &["serve", "--detach"],
        });
        command.process_group(0);
        let previous = self.status()["run"]["run_id"].as_str().map(str::to_owned);
        if front == Front::Tui {
            // Like a terminal emulator, only this side holds the master: a
            // client that inherited it would keep its own terminal open.
            let (master, slave) = private_pty(24, 100);
            command
                .stdin(slave.try_clone().expect("PTY stdin"))
                .stdout(slave.try_clone().expect("PTY stdout"))
                .stderr(slave);
            command.env("EFFIGY_MANAGED_TUI", "1");
            let child = command.spawn_owned().expect("TUI owner");
            let mut master = master;
            let hangup = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let closing = hangup.clone();
            let reader = thread::spawn(move || {
                use std::os::fd::AsRawFd;
                let mut file = file;
                let mut buffer = [0; 4096];
                let mut recent = Vec::new();
                // Dropping the master on hangup is the terminal closing.
                while !closing.load(std::sync::atomic::Ordering::Acquire) {
                    let mut poll = libc::pollfd {
                        fd: master.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: one initialized pollfd for a live descriptor.
                    if unsafe { libc::poll(&mut poll, 1, 50) } <= 0 {
                        continue;
                    }
                    let Ok(count) = master.read(&mut buffer) else {
                        break;
                    };
                    if count == 0 {
                        break;
                    }
                    let _ = file.write_all(&buffer[..count]);
                    recent.extend_from_slice(&buffer[..count]);
                    if recent.windows(4).any(|bytes| bytes == b"\x1b[6n") {
                        let _ = master.write_all(b"\x1b[1;1R");
                        recent.clear();
                    } else if recent.len() > 4 {
                        recent.drain(..recent.len() - 4);
                    }
                }
            });
            Owner {
                front,
                child: ManagedSupervisor(child),
                reader: Some(reader),
                hangup: Some(hangup),
                output,
                previous,
            }
        } else {
            command
                .stdin(Stdio::null())
                .stdout(file.try_clone().expect("stdout"))
                .stderr(file);
            Owner {
                front,
                child: ManagedSupervisor(command.spawn_owned().expect("managed client")),
                reader: None,
                hangup: None,
                output,
                previous,
            }
        }
    }
    /// The managed status projection: journal plus owner gate.
    fn status(&self) -> Value {
        let output = self.run(&["serve", "status", "--json"]);
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
            .unwrap_or(Value::Null)
    }
    /// Newest mtime of the checkout journal files, when present. The run
    /// phase and environment transitions these waits poll on are journaled
    /// writes, so an unchanged stamp usually means another `serve status`
    /// subprocess would re-report the last projection. `poll_due`'s
    /// one-second hedge bounds any status fact that is not journaled
    /// (effigy#1290).
    fn journal_stamp(&self) -> Option<std::time::SystemTime> {
        let state = self.root.join(".effigy/state");
        ["kernel.db", "kernel.db-wal", "kernel.db-shm"]
            .iter()
            .filter_map(|name| fs::metadata(state.join(name)).ok())
            .filter_map(|metadata| metadata.modified().ok())
            .max()
    }
    /// Whether the next status poll may run: the journal changed since the
    /// last poll, or a second passed since it (the hedge for any status
    /// fact not journaled). A `serve status` subprocess costs hundreds of
    /// milliseconds; the projection it decides on is unchanged.
    fn poll_due(
        &self,
        seen: &mut Option<Option<std::time::SystemTime>>,
        last_poll: &mut Option<Instant>,
    ) -> bool {
        let stamp = self.journal_stamp();
        let due = seen.is_none()
            || *seen != Some(stamp)
            || last_poll.is_none_or(|polled| polled.elapsed() >= Duration::from_secs(1));
        if due {
            *seen = Some(stamp);
            *last_poll = Some(Instant::now());
        }
        due
    }
    fn lifecycle_log(&self) -> String {
        String::from_utf8_lossy(&self.run(&["serve", "logs", "lifecycle"]).stdout).into_owned()
    }
    /// Waits for this owner's new run to be active with its environment up
    /// and both children started, `failures` of them already failed.
    /// Returns every owned PID to prove gone after the stop.
    fn ready(&self, owner: &mut Owner, failures: usize) -> Vec<u32> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut seen_stamp = None;
        let mut last_poll = None;
        loop {
            if owner.front != Front::Detached {
                assert!(
                    owner.child.0.try_wait().expect("poll client").is_none(),
                    "client exited: {} lifecycle={} engine={}",
                    fs::read_to_string(&owner.output).unwrap_or_default(),
                    self.lifecycle_log(),
                    fs::read_to_string(&self.log).unwrap_or_default()
                );
            }
            // Cheap local facts first: only once both children started and
            // the environment-up marker stands is a `serve status`
            // subprocess worth its startup cost, and then only when the
            // journal moved (or the one-second hedge elapsed). The status
            // projection still decides readiness below, unchanged.
            if self.root.join("work-api.pid").exists()
                && self.root.join("work-jobs.pid").exists()
                && self.state.join("active-matrix-stack").exists()
                && self.poll_due(&mut seen_stamp, &mut last_poll)
            {
                let status = self.status();
                let new_run = status["run"]["run_id"].as_str().map(str::to_owned);
                let processes = status["processes"].as_array().cloned().unwrap_or_default();
                let failed = processes
                    .iter()
                    .filter(|row| matches!(row["name"].as_str(), Some("api" | "jobs")))
                    .filter(|row| row["exit"].as_i64().is_some_and(|code| code != 0))
                    .count();
                if status["state"] == "running"
                    && new_run.is_some()
                    && new_run != owner.previous
                    && status["environment"]["state"] == "up"
                    && failed == failures
                {
                    let mut pids = processes
                        .iter()
                        .filter_map(|row| row["pid"].as_u64().map(|pid| pid as u32))
                        .collect::<Vec<_>>();
                    if let Some(supervisor) = status["run"]["pid"].as_u64() {
                        pids.push(supervisor as u32);
                    }
                    for entry in fs::read_dir(&self.root).expect("case files").flatten() {
                        if entry
                            .path()
                            .extension()
                            .is_some_and(|extension| extension == "pid")
                        {
                            if let Ok(pid) = fs::read_to_string(entry.path())
                                .unwrap_or_default()
                                .trim()
                                .parse()
                            {
                                pids.push(pid);
                            }
                        }
                    }
                    return pids;
                }
            }
            if Instant::now() >= deadline {
                // One fresh status for the evidence, in case the cheap
                // gates never opened and no poll has run yet.
                let status = self.status();
                panic!(
                    "readiness timed out: status={status} client={} lifecycle={} engine={}",
                    fs::read_to_string(&owner.output).unwrap_or_default(),
                    self.lifecycle_log(),
                    fs::read_to_string(&self.log).unwrap_or_default()
                );
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    /// Waits for the run to close, and returns its status.
    fn closed(&self) -> Value {
        let deadline = Instant::now() + Duration::from_secs(150);
        let mut seen_stamp = None;
        let mut last_poll = None;
        loop {
            // The closed phase is journaled, so poll only on journal
            // movement (or the one-second hedge in `poll_due`).
            if self.poll_due(&mut seen_stamp, &mut last_poll) {
                let status = self.status();
                if status["run"]["phase"] == "closed" {
                    return status;
                }
            }
            if Instant::now() >= deadline {
                let status = self.status();
                panic!(
                    "run did not close: {status} lifecycle={}",
                    self.lifecycle_log()
                );
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    fn down_count(&self) -> usize {
        fs::read_to_string(self.state.join("down-events"))
            .unwrap_or_default()
            .lines()
            .filter(|line| *line == "matrix-stack")
            .count()
    }
    fn assert_down(&self, pids: &[u32]) {
        assert!(
            !self.state.join("active-matrix-stack").exists(),
            "whole environment down"
        );
        assert_eq!(
            fs::read_to_string(self.root.join("volume-data")).expect("volume"),
            "retained matrix data"
        );
        let started = Instant::now();
        let deadline = started + Duration::from_secs(15);
        let mut remaining = pids.to_vec();
        loop {
            remaining.retain(|pid| owned_process_is_live(*pid));
            if remaining.is_empty() || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(
            remaining.is_empty(),
            "owned processes {remaining:?} survived after {:?}: {:?}",
            started.elapsed(),
            remaining
                .iter()
                .map(|pid| Command::new("ps")
                    .args(["-p", &pid.to_string(), "-o", "pid=,ppid=,stat=,command="])
                    .output())
                .collect::<Vec<_>>()
        );
        // No run of this checkout still holds its gate.
        let status = self
            .command(&["--json", "tasks", "status", "--all"])
            .output_owned()
            .expect("status inventory");
        let parsed: serde_json::Value =
            serde_json::from_slice(&status.stdout).expect("status inventory json");
        let held = parsed["result"]["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| matches!(row["state"].as_str(), Some("running" | "stopping")))
            .map(|row| row["selector"].to_string())
            .collect::<Vec<_>>();
        assert!(held.is_empty(), "residual live runs: {held:?}");
        let log = fs::read_to_string(&self.log).expect("runtime calls");
        assert!(
            !log.contains("down -v") && !log.contains("--volumes"),
            "volumes removed"
        );
    }
}
// A detached fake exec can be reparented when its client is deliberately
// killed. Linux CI's PID 1 need not reap it promptly after down; a zombie has
// ended and holds no locks, although kill(pid, 0) still reports its PID.
// Never treat an unknown process observation as proof of termination.
fn owned_process_is_live(pid: u32) -> bool {
    if !effigy_process::process_is_running(pid) {
        return false;
    }
    match Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "stat="])
        .output()
    {
        Ok(output) => is_live_ps_output(output.status.success(), &output.stdout),
        Err(_) => effigy_process::process_is_running(pid),
    }
}

fn is_live_ps_output(status_success: bool, stdout: &[u8]) -> bool {
    let state = String::from_utf8_lossy(stdout);
    status_success && !state.trim().is_empty() && !state.trim_start().starts_with('Z')
}

struct Owner {
    front: Front,
    child: ManagedSupervisor,
    reader: Option<JoinHandle<()>>,
    /// Closes a TUI client's terminal: the PTY master goes away.
    hangup: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    output: PathBuf,
    previous: Option<String>,
}
impl Owner {
    /// Waits for the client to exit; `success` when it must exit 0.
    fn finish(mut self, success: Option<bool>) {
        let deadline = Instant::now() + Duration::from_secs(150);
        let exit = loop {
            if let Some(status) = self.child.0.try_wait().expect("client wait") {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "client did not exit: {}",
                fs::read_to_string(&self.output).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(50));
        };
        if let Some(success) = success {
            assert_eq!(
                exit.success(),
                success,
                "client status {exit}: {}",
                fs::read_to_string(&self.output).unwrap_or_default()
            );
        }
        assert!(
            self.child.0.group_closed(),
            "managed client exited with surviving group members"
        );
        if let Some(reader) = self.reader.take() {
            reader.join().expect("PTY output drained");
        }
    }
    fn close_terminal(&mut self) {
        self.hangup
            .as_ref()
            .expect("a TUI client has a terminal")
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(reader) = self.reader.take() {
            reader.join().expect("PTY closed");
        }
    }
    fn signal(&self, signal: nix::sys::signal::Signal) {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(self.child.0.id() as i32), signal)
            .expect("signal the client");
    }
}

/// A private PTY whose master is close-on-exec from birth. Tests here share
/// one process with threads that spawn children at any moment (CI's shared
/// mode); a child that inherited the master would keep the terminal open.
fn private_pty(rows: u16, cols: u16) -> (fs::File, fs::File) {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::OpenOptionsExt;
    // SAFETY: opens a new PTY master this test owns; flags are plain ints.
    let master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    assert!(
        master >= 0,
        "PTY master: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: owns the descriptor posix_openpt just returned.
    let master = unsafe { fs::File::from_raw_fd(master) };
    let fd = master.as_raw_fd();
    // SAFETY: grant and unlock the slave of the master this test owns.
    assert_eq!(unsafe { libc::grantpt(fd) }, 0, "grantpt");
    assert_eq!(unsafe { libc::unlockpt(fd) }, 0, "unlockpt");
    let mut name = [0 as libc::c_char; 128];
    #[cfg(target_os = "linux")]
    // SAFETY: the reentrant name lookup writes into this test's buffer.
    let named = unsafe { libc::ptsname_r(fd, name.as_mut_ptr(), name.len()) } == 0;
    #[cfg(target_os = "macos")]
    // SAFETY: TIOCPTYGNAME (_IOC(IOC_OUT, 't', 83, 128)) writes the slave
    // name into this 128-byte buffer; ptsname's static one is not reentrant.
    let named = unsafe { libc::ioctl(fd, 0x4080_7453, name.as_mut_ptr()) } == 0;
    assert!(named, "PTY slave name");
    // SAFETY: the buffer now holds a NUL-terminated device path.
    let path = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    // std opens close-on-exec; NOCTTY keeps the test's own session clean.
    let slave = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(&path)
        .expect("PTY slave");
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: sets the size of the slave this test owns.
    let resized = unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &size) };
    assert_eq!(resized, 0, "PTY size");
    (master, slave)
}

fn supervisor_pid(status: &Value) -> i32 {
    status["run"]["pid"].as_i64().expect("supervisor pid") as i32
}

fn matrix(front: Front, stop: Stop) {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let bin = std::env::split_paths(&effects.env_path)
        .next()
        .expect("fake directory");
    write_switch_fake_docker(&bin.join("docker"));
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA");
    let mut cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (gateway, _) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut cleanup);
    // One representative cell per front end and stop (Q-013 ruling 2):
    // partial prior, one failed child. The kernel model test carries the full
    // prior × children cross product.
    let case = Case::new(
        &fixture.path().join("case-representative"),
        &gateway,
        &effects,
        &foreign_ca,
    );
    case.prepare_partial();
    let children = 1;
    for child in ["api", "jobs"].into_iter().take(children) {
        fs::write(case.root.join(format!("fail-{child}")), "fail").expect("child failure");
    }
    eprintln!("matrix front={front:?} stop={stop:?} prior=partial children={children}");
    let mut owner = case.spawn(front, "owner");
    let pids = case.ready(&mut owner, children);
    let down_before = case.down_count();
    let live = case.status();
    let client_success = match stop {
        Stop::Request => {
            case.success(&["serve", "stop"]);
            Some(true)
        }
        Stop::Interrupt => {
            if front == Front::Detached {
                nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(supervisor_pid(&live)),
                    nix::sys::signal::Signal::SIGTERM,
                )
                .expect("TERM the detached supervisor");
            } else {
                owner.signal(nix::sys::signal::Signal::SIGINT);
            }
            Some(true)
        }
        Stop::Handover => {
            case.success(&["container", "other", "up", "--detach"]);
            Some(true)
        }
        Stop::Kill => {
            if front == Front::Detached {
                nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(supervisor_pid(&live)),
                    nix::sys::signal::Signal::SIGKILL,
                )
                .expect("KILL the detached supervisor");
            } else {
                owner.signal(nix::sys::signal::Signal::SIGKILL);
            }
            None
        }
    };
    // A detached client exited 0 once the run was active.
    owner.finish(if front == Front::Detached {
        Some(true)
    } else {
        client_success
    });
    let closed = case.closed();
    assert_eq!(
        closed["run"]["cleanup"],
        "complete",
        "settled truthfully: {closed} lifecycle={}",
        case.lifecycle_log()
    );
    assert_eq!(
        case.down_count(),
        down_before + 1,
        "exactly one down per stop cell: {}",
        case.lifecycle_log()
    );
    case.assert_down(&pids);
    if matches!(stop, Stop::Handover) {
        case.success(&["container", "other", "down"]);
    }
    // The restart recovers immediately with the same declaration.
    for child in ["api", "jobs"] {
        let _ = fs::remove_file(case.root.join(format!("work-{child}.pid")));
    }
    let mut restarted = case.spawn(front, "restart");
    let restarted_pids = case.ready(&mut restarted, children);
    case.success(&["serve", "stop"]);
    restarted.finish(Some(true));
    case.closed();
    assert_eq!(
        case.down_count(),
        down_before + 2,
        "exactly one down for the restarted run"
    );
    case.assert_down(&restarted_pids);
}
macro_rules! matrix_case {
    ($name:ident, $front:ident, $stop:ident) => {
        #[test]
        fn $name() {
            matrix(Front::$front, Stop::$stop);
        }
    };
}
matrix_case!(managed_matrix_tui_request, Tui, Request);
matrix_case!(managed_matrix_tui_interrupt, Tui, Interrupt);
matrix_case!(managed_matrix_tui_handover, Tui, Handover);
matrix_case!(managed_matrix_tui_client_kill, Tui, Kill);
matrix_case!(managed_matrix_text_request, Text, Request);
matrix_case!(managed_matrix_text_interrupt, Text, Interrupt);
matrix_case!(managed_matrix_text_handover, Text, Handover);
matrix_case!(managed_matrix_text_client_kill, Text, Kill);
matrix_case!(managed_matrix_detached_request, Detached, Request);
matrix_case!(managed_matrix_detached_supervisor_term, Detached, Interrupt);
matrix_case!(managed_matrix_detached_handover, Detached, Handover);
matrix_case!(managed_matrix_detached_supervisor_kill, Detached, Kill);

/// How an owning client dies (Tom's ruling 5): its terminal closes, it is
/// hung up or terminated, or an agent KILLs it before its run is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Death {
    TerminalClose,
    Hangup,
    Terminate,
    KillBeforeActive,
}

/// Every owning-client death stops and settles the run: one down, no owned
/// process left, cleanup complete, and the next run starts immediately.
fn client_death(front: Front, death: Death) {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let bin = std::env::split_paths(&effects.env_path)
        .next()
        .expect("fake directory");
    write_switch_fake_docker(&bin.join("docker"));
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("foreign CA");
    let mut cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (gateway, _) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut cleanup);
    let case = Case::new(
        &fixture.path().join("death"),
        &gateway,
        &effects,
        &foreign_ca,
    );
    eprintln!("client death front={front:?} death={death:?}");
    let down_before = case.down_count();
    let mut killed = None;
    let pids = if death == Death::KillBeforeActive {
        // Hold an inspection after compose up, before startup can finish.
        fs::write(case.state.join("hold-inspect"), "hold readiness").expect("hold readiness");
        let owner = case.spawn(front, "owner");
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut seen_stamp = None;
        let mut last_poll = None;
        loop {
            // The held inspection is a cheap local fact; the journaled phase
            // still decides, polled only on journal movement (or hedge).
            if case.state.join("inspect-held").exists()
                && case.poll_due(&mut seen_stamp, &mut last_poll)
            {
                let status = case.status();
                let phase = status["run"]["phase"].as_str().unwrap_or_default();
                if matches!(phase, "admitted" | "starting") {
                    break;
                }
            }
            if Instant::now() >= deadline {
                let status = case.status();
                panic!("no run started: {status}");
            }
            thread::sleep(Duration::from_millis(25));
        }
        owner.signal(nix::sys::signal::Signal::SIGKILL);
        owner.finish(None);
        killed = Some(Instant::now());
        fs::remove_file(case.state.join("hold-inspect")).expect("release inspection");
        Vec::new()
    } else {
        let mut owner = case.spawn(front, "owner");
        let pids = case.ready(&mut owner, 0);
        match death {
            Death::TerminalClose => owner.close_terminal(),
            Death::Hangup => owner.signal(nix::sys::signal::Signal::SIGHUP),
            Death::Terminate => owner.signal(nix::sys::signal::Signal::SIGTERM),
            Death::KillBeforeActive => unreachable!(),
        }
        owner.finish(None);
        pids
    };
    // Cleanup must settle promptly after the inspection barrier is released.
    let closed = case.closed();
    if let Some(killed) = killed {
        assert!(
            killed.elapsed() < Duration::from_secs(30),
            "the stop did not settle promptly"
        );
    }
    assert_eq!(
        closed["run"]["cleanup"],
        "complete",
        "settled truthfully: {closed} lifecycle={}",
        case.lifecycle_log()
    );
    assert_eq!(
        case.down_count(),
        down_before + 1,
        "exactly one down: {}",
        case.lifecycle_log()
    );
    case.assert_down(&pids);
    for child in ["api", "jobs"] {
        let _ = fs::remove_file(case.root.join(format!("work-{child}.pid")));
    }
    let mut restarted = case.spawn(front, "restart");
    let restarted_pids = case.ready(&mut restarted, 0);
    case.success(&["serve", "stop"]);
    restarted.finish(Some(true));
    case.closed();
    case.assert_down(&restarted_pids);
}
macro_rules! death_case {
    ($name:ident, $front:ident, $death:ident) => {
        #[test]
        fn $name() {
            client_death(Front::$front, Death::$death);
        }
    };
}
death_case!(managed_matrix_death_tui_terminal_close, Tui, TerminalClose);
death_case!(managed_matrix_death_tui_hangup, Tui, Hangup);
death_case!(managed_matrix_death_tui_terminate, Tui, Terminate);
death_case!(
    managed_matrix_death_tui_kill_before_active,
    Tui,
    KillBeforeActive
);
death_case!(managed_matrix_death_text_hangup, Text, Hangup);
death_case!(managed_matrix_death_text_terminate, Text, Terminate);
death_case!(
    managed_matrix_death_text_kill_before_active,
    Text,
    KillBeforeActive
);
death_case!(
    managed_matrix_death_detached_kill_before_active,
    Detached,
    KillBeforeActive
);

/// A down that fails leaves the run closed with residue, never `settled`; a
/// following run settles it first (K5) and stops cleanly.
#[test]
fn managed_matrix_failed_down_keeps_residue_until_the_next_run_settles_it() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let bin = std::env::split_paths(&effects.env_path)
        .next()
        .expect("fake directory");
    write_switch_fake_docker(&bin.join("docker"));
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("CA");
    let mut cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (gateway, _) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut cleanup);
    let case = Case::new(
        &fixture.path().join("failed-down"),
        &gateway,
        &effects,
        &foreign_ca,
    );
    let mut owner = case.spawn(Front::Text, "failed-owner");
    let old_pids = case.ready(&mut owner, 0);
    fs::write(case.state.join("deny-down"), "fail down").expect("down fault");
    let down_before = case.down_count();
    let stop = case.run(&["serve", "stop"]);
    let stop_text = format!(
        "{}{}",
        String::from_utf8_lossy(&stop.stdout),
        String::from_utf8_lossy(&stop.stderr)
    );
    assert!(
        stop_text.contains("cleanup incomplete"),
        "a failed down must not report settled: {stop_text}"
    );
    assert!(
        !stop.status.success(),
        "residue is not a clean stop: {stop_text}"
    );
    // The owning client reports the incomplete settle in its exit status.
    owner.finish(Some(false));
    let closed = case.closed();
    assert_eq!(closed["run"]["cleanup"], "incomplete", "{closed}");
    assert_eq!(closed["environment"]["state"], "residue", "{closed}");
    assert_eq!(case.down_count(), down_before + 1, "one attempted down");
    assert!(case.state.join("active-matrix-stack").exists());
    fs::remove_file(case.state.join("deny-down")).expect("clear down fault");
    // The next run settles its predecessor's residue before admission.
    let mut restarted = case.spawn(Front::Text, "recovered-owner");
    let new_pids = case.ready(&mut restarted, 0);
    assert_eq!(
        case.down_count(),
        down_before + 2,
        "the successor's admission retried the predecessor's down"
    );
    restarted.signal(nix::sys::signal::Signal::SIGTERM);
    restarted.finish(Some(true));
    case.closed();
    assert_eq!(case.down_count(), down_before + 3, "one down on the stop");
    case.assert_down(&old_pids);
    case.assert_down(&new_pids);
}

/// A slow down is waited for, never estimated: the stop reports settled
/// only after the environment is down.
#[test]
fn managed_matrix_slow_down_is_awaited_by_the_stop() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let bin = std::env::split_paths(&effects.env_path)
        .next()
        .expect("fake directory");
    write_switch_fake_docker(&bin.join("docker"));
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("CA");
    let mut cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (gateway, _) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut cleanup);
    let case = Case::new(
        &fixture.path().join("slow"),
        &gateway,
        &effects,
        &foreign_ca,
    );
    let mut owner = case.spawn(Front::Text, "slow-owner");
    let pids = case.ready(&mut owner, 0);
    // Two seconds proves the same invariant as eight did - the stop
    // cannot report settled before the slow down completes - at a
    // quarter of the wall time (effigy#1290). The fake down sleeps the
    // full amount before completing, and the stop waits for completion,
    // so the bound stays deterministic under parallel load.
    fs::write(case.state.join("slow-down"), "2").expect("slow cascade");
    let started = Instant::now();
    case.success(&["serve", "stop"]);
    assert!(
        started.elapsed() >= Duration::from_secs(2),
        "the stop returned before the slow down finished"
    );
    owner.finish(Some(true));
    assert_eq!(case.closed()["run"]["cleanup"], "complete");
    case.assert_down(&pids);
}

/// Holder protection (R4): an explicit `container down` does not bring an
/// environment down under its live bound run.
fn authority_matrix() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let bin = std::env::split_paths(&effects.env_path)
        .next()
        .expect("fake directory");
    write_switch_fake_docker(&bin.join("docker"));
    let foreign_ca = fixture.path().join("foreign-ca");
    fs::create_dir(&foreign_ca).expect("CA");
    let mut cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (gateway, _) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut cleanup);
    let case = Case::new(
        &fixture.path().join("authority"),
        &gateway,
        &effects,
        &foreign_ca,
    );
    let mut owner = case.spawn(Front::Text, "live-owner");
    let pids = case.ready(&mut owner, 0);
    let down_before = case.down_count();
    let down = case.run(&["container", "stack", "down"]);
    assert!(!down.status.success(), "down under a live holder");
    assert_eq!(
        case.down_count(),
        down_before,
        "the refusal must issue no down: {}",
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(case.state.join("active-matrix-stack").exists());
    case.success(&["serve", "stop"]);
    owner.finish(Some(true));
    case.closed();
    assert_eq!(
        case.down_count(),
        down_before + 1,
        "only the run's own settle downs, once"
    );
    case.assert_down(&pids);
}

#[test]
fn managed_matrix_explicit_down_refuses_under_live_holder() {
    authority_matrix();
}

const ADAPTER: &str = r#"use JSON::PP ();
use POSIX qw(setsid);
use Text::ParseWords qw(shellwords);
# Perl, not Python: Effigy calls this adapter for nearly every fake Compose
# operation, and a Python interpreter import per call cost more wall time
# than the operations under test (effigy#1290).
my $root = $ENV{MATRIX_ROOT};
my $state = "$root/engine";
my $op = shift @ARGV;
my @args = @ARGV;
sub record_pid {
 my ($path, $pid) = @_;
 open my $fh, '>', "$path.tmp" or die "record pid: $!";
 print $fh $pid or die "record pid: $!";
 close $fh or die "record pid: $!";
 rename("$path.tmp", $path) or die "record pid: $!";
}
sub custody_nonce {
 open my $fh, '<', '/dev/urandom' or die "urandom: $!";
 my $bytes = '';
 read($fh, $bytes, 16) == 16 or die "urandom: $!";
 return unpack('H*', $bytes);
}
sub exit_like {
 my ($status) = @_;
 my $signal = $status & 127;
 # Match the Python adapter's sys.exit(child.wait()): a signal death
 # exits with status 256 - signal, rather than dying by that signal.
 exit($signal ? 256 - $signal : $status >> 8);
}
sub wait_child {
 my ($pid) = @_;
 waitpid($pid, 0);
 exit_like($?);
}
sub kill_group_and_wait {
 my ($pid) = @_;
 kill -9, $pid;
 waitpid($pid, 0);
}
if ($op eq 'prior-parent') {
 my $nonce = custody_nonce();
 # Execute the rendered sh -lc command directly: dash otherwise keeps an
 # extra sh -c parent alive after the controller dies, unlike macOS sh.
 my @cmd = shellwords($args[0]);
 my $pid = fork();
 die "fork: $!" unless defined $pid;
 if ($pid == 0) {
  setsid();
  $ENV{EFFIGY_CUSTODY_NONCE} = $nonce;
  exec { $cmd[0] } @cmd;
  POSIX::_exit(127);
 }
 eval { record_pid("$root/work-$pid.pid", $pid); 1 } or do {
  my $error = $@;
  kill_group_and_wait($pid);
  die $error;
 };
 wait_child($pid);
}
sub kill_recorded {
 # Container death ends every workload the fixture recorded, whether or not
 # that PID leads its own group.
 opendir my $dir, $root or return;
 my @names = grep { /\.pid\z/ } readdir $dir;
 closedir $dir;
 for my $name (@names) {
  my $path = "$root/$name";
  if (open my $fh, '<', $path) {
   my $recorded = <$fh>;
   close $fh;
   if (defined $recorded && $recorded =~ /^\s*(\d+)/) {
    kill 9, $1;
   }
  }
  unlink $path;
 }
}
if ($op eq 'down') {
 open my $events, '>>', "$state/down-events" or die "down-events: $!";
 print $events "$args[0]\n";
 close $events;
 exit 71 if -e "$state/deny-down";
 if (-e "$state/slow-down") {
  open my $fh, '<', "$state/slow-down" or die "slow-down: $!";
  my $seconds = <$fh>;
  sleep $seconds + 0;
 }
 kill_recorded();
 unlink "$state/active-$args[0]";
 exit 0;
}
if ($op eq 'payload' || ($op eq 'exec' && $args[-1] =~ /\.pgid/)) {
 my $payload = $args[-1];
 $payload =~ s{/usr/local/bin/effigy}{$root/effigy-wrapper}g;
 # A container command receives the explicitly forwarded `-e` variables, never
 # the client's environment.
 my $adapter_pid = $$;
 my $nonce = custody_nonce();
 my $pid = fork();
 die "fork: $!" unless defined $pid;
 if ($pid == 0) {
  setsid();
  $ENV{EFFIGY_CUSTODY_NONCE} = $nonce;
  open STDOUT, '>', "$root/remote-$adapter_pid.out" or POSIX::_exit(127);
  open STDERR, '>&', \*STDOUT or POSIX::_exit(127);
  exec 'sh', '-c', $payload;
  POSIX::_exit(127);
 }
 eval { record_pid("$root/remote-$adapter_pid.pid", $pid); 1 } or do {
  my $error = $@;
  # This exact unreaped child created the dedicated group; rollback before reaping.
  kill_group_and_wait($pid);
  die $error;
 };
 wait_child($pid);
}
if ($op eq 'exec') {
 exit 72 if -e "$state/deny-exec";
 if (substr($args[-1], 0, 7) eq 'alive()') {
  system('sh', '-c', $args[-1]);
  exit_like($?);
 }
 exit 0;
}
if ($op eq 'inspect') {
 if (-e "$state/hold-inspect" && -e "$state/active-matrix-stack") {
  open my $held, '>', "$state/inspect-held" or die "inspect marker: $!";
  close $held;
  my $until = time() + 60;
  select undef, undef, undef, 0.05 while -e "$state/hold-inspect" && time() < $until;
 }
 my $path = "$state/inspect-$args[-1].json";
 exit 1 unless -e $path;
 open my $fh, '<', $path or exit 1;
 my $proof = do { local $/; JSON::PP->new->decode(<$fh>) };
 my $project = $proof->[0]{Config}{Labels}{'com.docker.compose.project'};
 exit 1 unless -e "$state/active-$project";
 if (-e "$state/stopped-$project") {
  $proof->[0]{State} = { Status => 'exited', Running => JSON::PP::false };
 }
 print JSON::PP->new->encode($proof), "\n";
 exit 0;
}
if ($op eq 'ps') {
 my ($project, $service);
 for my $arg (@args) {
  $project = $1 if $arg =~ /^label=com\.docker\.compose\.project=(.*)\z/;
  $service = $1 if $arg =~ /^label=com\.docker\.compose\.service=(.*)\z/;
 }
 exit 0 unless $project;
 my $stopped = -e "$state/stopped-$project";
 my $all = grep { $_ eq '--all' } @args;
 exit 0 if !-e "$state/active-$project" || ($stopped && !$all);
 my $fmt = '';
 for my $i (0 .. $#args) {
  if ($args[$i] eq '--format') { $fmt = $args[$i + 1] // ''; last; }
 }
 open my $fh, '<', "$state/ps-$project.txt" or exit 1;
 my @lines = <$fh>;
 close $fh;
 for my $line (@lines) {
  chomp $line;
  my ($name, $status, $ports, $proj, $wd, $svc, $oneoff) = split(/\t/, $line, -1);
  next if $service && $service ne $svc;
  next if -e "$state/missing-$project" && $svc eq 'app';
  $status = 'Exited (1)' if $stopped;
  open my $pf, '<', "$state/inspect-$name.json" or exit 1;
  my $proof = do { local $/; JSON::PP->new->decode(<$pf>) }->[0];
  close $pf;
  my $labels = $proof->{Config}{Labels};
  my @values;
  if ($fmt eq '{{.ID}}') {
   @values = ($proof->{Id});
  } elsif (index($fmt, '{{.ID}}') >= 0) {
   @values = index($fmt, '{{.Status}}') >= 0
    ? ($proof->{Id}, $status, $oneoff, '', $labels->{'com.effigy.checkout'} // '', $labels->{'com.effigy.scope'} // '')
    : ($proof->{Id}, $proj, '', $labels->{'com.effigy.checkout'} // '', $labels->{'com.effigy.scope'} // '');
  } else {
   @values = ($name, $status, $ports, $proj, $wd, $svc, $oneoff);
  }
  print join("\t", @values), "\n";
 }
 exit 0;
}
"#;
