use std::fmt::Write as _;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration;

use barge_gateway::{Client, Owner, Paths, RouteEntry, Stats, Status};
use effigy_cli::{GatewayArgs, GatewayPrivateArgs, GatewaySubcommand};
use serde::Serialize;
use tokio::time::{sleep, timeout};

use super::error::RunnerError;
use super::feedback::live_progress;
use super::gateway_client::paths::{
    active_home, active_paths, read_effigy_setup, selected_private_root, IDENTITY,
    INSTALLATION_RECEIPT, PRIVATE_STATE_ROOT_ENV,
};
use super::gateway_client::{
    connect_optional, desired::load_desired_routes, ensure_connected_and_reconcile, read_status,
    runtime, status_sync, GatewayClientError, ReconcileReport,
};
use super::render::json_text;

mod daemon;
mod elevation;
pub(super) mod legacy;
mod setup;
#[cfg(test)]
mod tests;

pub use daemon::run_internal_gateway;

const STDERR_LOG: &str = "gateway.stderr.log";
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_POLL: Duration = Duration::from_millis(50);

struct GatewayLocation {
    paths: Paths,
    home: PathBuf,
    private_root: Option<PathBuf>,
    legacy_paths: Option<legacy::LegacyPaths>,
}

impl GatewayLocation {
    fn resolve(private: Option<&GatewayPrivateArgs>) -> Result<Self, GatewayClientError> {
        if let Some(private) = private {
            for (flag, address) in [
                ("--dns-addr", private.dns_addr),
                ("--proxy-addr", private.proxy_addr),
                ("--https-addr", private.https_addr),
            ] {
                if address.is_some_and(|addr| !addr.ip().is_loopback() || addr.port() != 0) {
                    return Err(GatewayClientError::new(
                        "configure private gateway listeners",
                        format!("`{flag}` needs a loopback address with port 0"),
                    ));
                }
            }
        }
        let private_root = private
            .map(|private| private.state_root.clone())
            .or_else(selected_private_root);
        let paths = active_paths(private_root.as_deref())?;
        let home = active_home(private_root.as_deref())?;
        #[cfg(test)]
        let private_root = private_root.or_else(|| Some(paths.state.clone()));
        let legacy_paths = private_root
            .is_none()
            .then(|| legacy::LegacyPaths::production(&home));
        Ok(Self {
            paths,
            home,
            private_root,
            legacy_paths,
        })
    }

    fn is_private(&self) -> bool {
        self.private_root.is_some()
    }

    fn private_ca_file(&self) -> Option<PathBuf> {
        let path = self.private_root.as_ref()?.join("ca/rootCA.pem");
        path.is_file().then_some(path)
    }

    fn observe_legacy(&self) -> Option<legacy::LegacyObservation> {
        let paths = self.legacy_paths.as_ref()?;
        let observation = legacy::observe_legacy(paths, nix::unistd::Uid::effective().as_raw());
        observation.is_present().then_some(observation)
    }
}

pub(super) fn run_gateway(args: GatewayArgs) -> Result<String, RunnerError> {
    if let GatewaySubcommand::Setup { suffixes, remove } = args.subcommand {
        return setup::run(&suffixes, remove, args.output_json);
    }
    let location = GatewayLocation::resolve(args.private.as_ref())?;
    if args.subcommand != GatewaySubcommand::Status {
        refuse_fixture_mutation(location.is_private())?;
    }
    match args.subcommand {
        GatewaySubcommand::Setup { .. } => unreachable!("setup dispatched before state resolution"),
        GatewaySubcommand::SetupTls => setup::setup_tls(&location, args.output_json),
        GatewaySubcommand::Up | GatewaySubcommand::Restart => {
            let restarting = args.subcommand == GatewaySubcommand::Restart;
            let (command, action) = if restarting {
                ("restart", "restarting the Effigy gateway")
            } else {
                ("up", "connecting to the gateway")
            };
            let report =
                live_progress(action, "the gateway control socket to answer", |progress| {
                    let report = start_detached(&location, args.private.as_ref(), restarting)?;
                    progress.update(|_| {
                        effigy_ui::steps::ProgressFrame::new("gateway control socket ready")
                    });
                    Ok(report)
                })?;
            render_reconcile(command, &report, &location, args.output_json).map_err(Into::into)
        }
        GatewaySubcommand::Down => runtime()?
            .block_on(down(&location, args.output_json))
            .map_err(Into::into),
        GatewaySubcommand::Status => runtime()?
            .block_on(status(&location, args.output_json))
            .map_err(Into::into),
    }
}

pub(in crate::runner) fn gateway_up_for_managed_task() -> Result<(), RunnerError> {
    let location = GatewayLocation::resolve(None)?;
    refuse_fixture_mutation(location.is_private())?;
    let needs_setup = setup_needed(&location);
    let interactive = interactive_gateway_setup_allowed(location.is_private());
    gateway_up_with_setup_offer(
        needs_setup,
        interactive,
        effigy_ui::steps::json_output(),
        prompt_gateway_setup_offer,
        || setup::run(&[], false, false).map(|_| ()),
        || {
            let report = start_detached(&location, None, false)?;
            report.warn_on_skipped_routes();
            Ok(())
        },
        |error| classify_gateway_start_error(&location, error),
    )
}

/// Why the machine gateway cannot simply be started for a managed task: it
/// was never set up, or a legacy Effigy gateway installation still occupies
/// the machine and must be migrated in place first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetupNeeded {
    Missing,
    Legacy,
}

impl SetupNeeded {
    fn explanation(self) -> &'static str {
        match self {
            Self::Missing => {
                "The machine gateway is not set up yet, so container startup cannot continue."
            }
            Self::Legacy => {
                "A legacy Effigy gateway installation is still in place and must be migrated \
                 in place before container startup can continue."
            }
        }
    }

    fn refusal(self) -> RunnerError {
        let remedy = match self {
            Self::Missing => {
                "the machine gateway is not set up\n\n  Next: Run `effigy gateway setup`, then retry this command"
            }
            Self::Legacy => {
                "a legacy Effigy gateway installation is still in place\n\n  Next: Run `effigy gateway setup` to migrate it in place, then retry this command"
            }
        };
        RunnerError::task_invocation(remedy)
    }
}

/// Whether the machine gateway still needs `effigy gateway setup` (or its
/// in-place legacy migration) before a managed task may start it. A private
/// gateway root never needs host setup, and a complete Effigy setup receipt
/// or a Barge installation receipt both count as set up.
fn setup_needed(location: &GatewayLocation) -> Option<SetupNeeded> {
    if location.is_private() {
        return None;
    }
    if location.observe_legacy().is_some() {
        return Some(SetupNeeded::Legacy);
    }
    match read_effigy_setup(&location.paths.state) {
        Ok(Some(setup)) if !setup.pending => return None,
        Ok(_) => {}
        // A receipt that cannot be read surfaces through the start attempt.
        Err(_) => return None,
    }
    if location
        .paths
        .state
        .join(INSTALLATION_RECEIPT)
        .symlink_metadata()
        .is_ok()
    {
        return None;
    }
    Some(SetupNeeded::Missing)
}

/// A start failure that names a missing bind broker or a legacy gateway is
/// the same setup offer, for a machine whose setup state changed (or was
/// incomplete) after the pre-check above.
fn classify_gateway_start_error(
    location: &GatewayLocation,
    error: &RunnerError,
) -> Option<SetupNeeded> {
    if location.is_private() {
        return None;
    }
    if location.observe_legacy().is_some() {
        return Some(SetupNeeded::Legacy);
    }
    let text = error.to_string();
    if text.contains(legacy::MIGRATION_HINT) {
        return Some(SetupNeeded::Legacy);
    }
    if text.contains("the macOS gateway bind broker is not installed") {
        return Some(SetupNeeded::Missing);
    }
    None
}

/// Whether this invocation may ask, on the terminal, to run gateway setup
/// now. JSON output, a managed pane, fixture mode and any prompt opt-out all
/// refuse the prompt; the caller then fails with the setup remedy instead.
fn interactive_gateway_setup_allowed(is_private: bool) -> bool {
    gateway_setup_prompt_allowed(
        is_private,
        effigy_ui::steps::json_output(),
        in_fixture_process(),
        effigy_ui::steps::in_managed_pane(),
        super::interactive_prompt_allowed(false),
        std::io::IsTerminal::is_terminal(&std::io::stdin()),
        std::io::IsTerminal::is_terminal(&std::io::stderr()),
    )
}

/// The prompt decision behind [`interactive_gateway_setup_allowed`], with
/// every process fact injected so a test can prove `--json` alone refuses
/// the prompt even when both streams are terminals.
#[allow(clippy::too_many_arguments)]
fn gateway_setup_prompt_allowed(
    is_private: bool,
    output_json: bool,
    in_fixture: bool,
    in_managed_pane: bool,
    prompt_allowed: bool,
    stdin_terminal: bool,
    stderr_terminal: bool,
) -> bool {
    !is_private
        && !output_json
        && !in_fixture
        && !in_managed_pane
        && prompt_allowed
        && stdin_terminal
        && stderr_terminal
}

/// Start the gateway for a managed task, offering `effigy gateway setup`
/// first when the machine gateway is missing or legacy. The prompt, setup
/// and start steps are injected so tests never invoke sudo or mutate host
/// gateway state.
fn gateway_up_with_setup_offer(
    needs_setup: Option<SetupNeeded>,
    interactive: bool,
    output_json: bool,
    mut prompt: impl FnMut(SetupNeeded) -> Result<bool, RunnerError>,
    mut run_setup: impl FnMut() -> Result<(), RunnerError>,
    mut start: impl FnMut() -> Result<(), RunnerError>,
    classify_error: impl Fn(&RunnerError) -> Option<SetupNeeded>,
) -> Result<(), RunnerError> {
    if let Some(kind) = needs_setup {
        offer_gateway_setup(kind, interactive, output_json, &mut prompt, &mut run_setup)?;
        return start();
    }
    match start() {
        Ok(()) => Ok(()),
        Err(error) => {
            let Some(kind) = classify_error(&error) else {
                return Err(error);
            };
            offer_gateway_setup(kind, interactive, output_json, &mut prompt, &mut run_setup)?;
            start()
        }
    }
}

fn offer_gateway_setup(
    kind: SetupNeeded,
    interactive: bool,
    output_json: bool,
    prompt: &mut dyn FnMut(SetupNeeded) -> Result<bool, RunnerError>,
    run_setup: &mut dyn FnMut() -> Result<(), RunnerError>,
) -> Result<(), RunnerError> {
    if !interactive || output_json {
        return Err(kind.refusal());
    }
    if !prompt(kind)? {
        return Err(kind.refusal());
    }
    run_setup()
}

fn prompt_gateway_setup_offer(kind: SetupNeeded) -> Result<bool, RunnerError> {
    effigy_ui::steps::prompt_terminal_stderr(|stdin, stderr| {
        prompt_gateway_setup(kind, stdin, stderr)
    })
}

/// Ask on `output` and read the answer from `input`. Empty Enter accepts;
/// EOF (no answer at all) declines, because nothing confirmed the sudo run.
fn prompt_gateway_setup(
    kind: SetupNeeded,
    input: &mut impl std::io::BufRead,
    output: &mut impl std::io::Write,
) -> Result<bool, RunnerError> {
    let mut ask = || -> std::io::Result<bool> {
        writeln!(output, "{}", kind.explanation())?;
        write!(
            output,
            "Run `effigy gateway setup` now (requires sudo)? [Y/n]: "
        )?;
        output.flush()?;
        let mut answer = String::new();
        if input.read_line(&mut answer)? == 0 {
            return Ok(false);
        }
        Ok(parse_setup_confirmation(&answer))
    };
    ask().map_err(|error| {
        RunnerError::task_invocation(format!(
            "could not ask whether to run `effigy gateway setup`: {error}\n\n  Next: Run `effigy gateway setup`, then retry this command"
        ))
    })
}

fn parse_setup_confirmation(answer: &str) -> bool {
    matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "" | "y" | "yes"
    )
}

fn in_fixture_process() -> bool {
    cfg!(test)
        || (cfg!(debug_assertions)
            && std::env::vars_os().any(|(key, _)| {
                key.to_string_lossy().starts_with("EFFIGY_TEST_") || key == "NEXTEST"
            }))
        || std::env::current_exe()
            .ok()
            .is_some_and(|exe| exe.parent().is_some_and(|parent| parent.ends_with("deps")))
}

fn refuse_fixture_mutation(private: bool) -> Result<(), RunnerError> {
    let is_fixture = in_fixture_process();
    if !private && is_fixture {
        return Err(RunnerError::task_invocation(format!(
            "fixture process has no private gateway root; set `{PRIVATE_STATE_ROOT_ENV}` to an owner-only directory"
        )));
    }
    Ok(())
}

fn start_detached(
    location: &GatewayLocation,
    private: Option<&GatewayPrivateArgs>,
    restarting: bool,
) -> Result<ReconcileReport, GatewayClientError> {
    start_detached_with(
        location,
        restarting,
        || {
            #[cfg(target_os = "macos")]
            ensure_macos_bind_broker(
                location.is_private(),
                std::path::Path::new(barge_gateway::bind_broker::SOCKET_PATH),
            )?;
            Ok(())
        },
        || daemon::spawn_detached_host(location, private),
    )
}

fn start_detached_with(
    location: &GatewayLocation,
    restarting: bool,
    preflight_spawn: impl FnOnce() -> Result<(), GatewayClientError>,
    spawn: impl FnOnce() -> Result<Child, GatewayClientError>,
) -> Result<ReconcileReport, GatewayClientError> {
    let mut child = None;
    let result = runtime()?.block_on(async {
        let start = ensure_connected_and_reconcile(&location.paths, &location.home, || {
            if location.observe_legacy().is_some() {
                return Err(GatewayClientError::new(
                    "launch the Effigy gateway host",
                    legacy::MIGRATION_HINT,
                ));
            }
            preflight_spawn()?;
            child = Some(spawn()?);
            Ok(())
        });
        if restarting {
            restart(&location.paths, start).await
        } else {
            start.await
        }
    });
    let Some(mut child): Option<Child> = child else {
        return result;
    };
    // A start can come from a long-lived managed invocation. Reap its child
    // when it ends, while leaving the detached host free to outlive this CLI.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    result.map_err(|error| {
        GatewayClientError::new(
            error.step(),
            format!(
                "{}; host log at {}",
                error.reason(),
                location.paths.state.join(STDERR_LOG).display()
            ),
        )
    })
}

#[cfg(any(target_os = "macos", test))]
fn ensure_macos_bind_broker(
    is_private: bool,
    broker_socket: &std::path::Path,
) -> Result<(), GatewayClientError> {
    if is_private {
        return Ok(());
    }
    match broker_socket.symlink_metadata() {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(GatewayClientError::new(
            "launch the Effigy gateway host",
            format!(
                "the macOS gateway bind broker is not installed ({} missing); run `effigy gateway setup` (or `barge gateway install`) first",
                barge_gateway::bind_broker::SOCKET_PATH,
            ),
        )),
        Err(error) => Err(GatewayClientError::new(
            "check the macOS gateway bind broker",
            format!("{}: {error}", broker_socket.display()),
        )),
    }
}

async fn restart(
    paths: &Paths,
    start: impl std::future::Future<Output = Result<ReconcileReport, GatewayClientError>>,
) -> Result<ReconcileReport, GatewayClientError> {
    stop_effigy_host(paths).await?;
    start.await
}

async fn down(location: &GatewayLocation, output_json: bool) -> Result<String, GatewayClientError> {
    let stopped = stop_effigy_host(&location.paths).await?;
    if stopped.is_none() {
        if let Some(observation) = location.observe_legacy() {
            if observation.daemon.is_some() {
                return Err(GatewayClientError::new(
                    "stop the machine gateway",
                    legacy::MIGRATION_HINT,
                ));
            }
            return Ok(if output_json {
                json_text(&LegacyDownPayload {
                    schema: GATEWAY_COMMAND_SCHEMA,
                    command: "down",
                    running: false,
                    pid: None,
                    legacy_gateway_detected: true,
                    migration_hint: legacy::MIGRATION_HINT,
                })
            } else {
                legacy::MIGRATION_HINT.to_owned()
            });
        }
    }
    Ok(render_down(stopped, output_json))
}

async fn stop_effigy_host(paths: &Paths) -> Result<Option<u32>, GatewayClientError> {
    let Some(mut client) = connect_optional(paths).await? else {
        return Ok(None);
    };
    let status = read_status(&mut client).await?;
    if status.identity != IDENTITY {
        return Err(GatewayClientError::new(
            "stop the machine gateway",
            format!(
                "gateway is hosted by `{}` (PID {}); use `barge gateway stop` to stop it or `barge gateway serve --replace` to restart it",
                status.identity, status.pid,
            ),
        ));
    }
    client
        .stop(IDENTITY)
        .await
        .map_err(|error| GatewayClientError::new("stop the machine gateway", error))?;
    drop(client);
    wait_for_stop_settled(
        STOP_TIMEOUT,
        status.pid,
        &status.identity,
        || probe_after_stop(paths),
        effigy_process::process_is_running,
    )
    .await
    .map_err(|error| GatewayClientError::new("stop the machine gateway", error))?;
    Ok(Some(status.pid))
}

#[derive(Debug, PartialEq, Eq)]
struct StopWaitTimeout {
    pid: u32,
    timeout: Duration,
    last_probe: Option<String>,
    process_running: bool,
}

impl std::fmt::Display for StopWaitTimeout {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Effigy host (PID {}) acknowledged stop but did not settle within {}ms (last control probe: {}; process running: {})",
            self.pid,
            self.timeout.as_millis(),
            self.last_probe.as_deref().unwrap_or("not completed"),
            if self.process_running { "yes" } else { "no" }
        )
    }
}

async fn wait_for_stop_settled<F, Fut>(
    stop_timeout: Duration,
    pid: u32,
    identity: &str,
    mut probe_after_stop: F,
    mut process_is_running: impl FnMut(u32) -> bool,
) -> Result<(), StopWaitTimeout>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ControlProbe>,
{
    let mut last_probe = None;
    if timeout(stop_timeout, async {
        loop {
            let probe = probe_after_stop().await;
            let running = process_is_running(pid);
            let description = probe.to_string();
            if stop_settled(probe, pid, identity, running) {
                break;
            }
            last_probe = Some(description);
            sleep(CONTROL_POLL).await;
        }
    })
    .await
    .is_err()
    {
        // The last probe can still be awaiting a connect or handshake when the
        // deadline expires, so sample liveness independently on this path.
        return Err(StopWaitTimeout {
            pid,
            timeout: stop_timeout,
            last_probe,
            process_running: process_is_running(pid),
        });
    }
    Ok(())
}

/// What one look at the control path found after Stop was acknowledged.
#[derive(Debug, PartialEq, Eq)]
enum ControlProbe {
    /// The path is gone.
    Absent,
    /// The path exists, but nothing is listening on it.
    Refused,
    /// A host answered, with this pid and identity.
    Answered { pid: u32, identity: String },
    /// Any other failure during the probe, including its diagnostic.
    Failed(String),
}

impl std::fmt::Display for ControlProbe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Absent => formatter.write_str("control socket absent"),
            Self::Refused => formatter.write_str("control socket refused connection"),
            Self::Answered { pid, identity } => {
                write!(
                    formatter,
                    "host answered with PID {pid} and identity {identity}"
                )
            }
            Self::Failed(error) => write!(formatter, "probe failed: {error}"),
        }
    }
}

async fn probe_after_stop(paths: &Paths) -> ControlProbe {
    match Client::connect(&paths.control).await {
        Ok(mut client) => match read_status(&mut client).await {
            Ok(live) => ControlProbe::Answered {
                pid: live.pid,
                identity: live.identity,
            },
            Err(error) => ControlProbe::Failed(error.to_string()),
        },
        Err(barge_gateway::Error::Io(error)) => match error.kind() {
            std::io::ErrorKind::NotFound => ControlProbe::Absent,
            std::io::ErrorKind::ConnectionRefused => ControlProbe::Refused,
            _ => ControlProbe::Failed(error.to_string()),
        },
        Err(error) => ControlProbe::Failed(error.to_string()),
    }
}

/// Whether an acknowledged stop has settled.
///
/// The host closes its control listener before it unlinks the path, so a
/// refused connection can mean the path is about to go. That is not settled
/// while the stopping process still runs. A different host answering settles
/// the stop, because it may bind the same pathname.
fn stop_settled(probe: ControlProbe, pid: u32, identity: &str, process_running: bool) -> bool {
    match probe {
        ControlProbe::Absent => true,
        ControlProbe::Answered {
            pid: live_pid,
            identity: live_identity,
        } => live_pid != pid || live_identity != identity,
        ControlProbe::Refused | ControlProbe::Failed(_) => !process_running,
    }
}

/// Every `effigy gateway` command result names this schema. These payloads
/// carry no `schema_version`.
const GATEWAY_COMMAND_SCHEMA: &str = "effigy.gateway.command.v1";

#[derive(Serialize)]
struct LegacyDownPayload {
    schema: &'static str,
    command: &'static str,
    running: bool,
    pid: Option<u32>,
    legacy_gateway_detected: bool,
    migration_hint: &'static str,
}

#[derive(Serialize)]
struct DownPayload {
    schema: &'static str,
    command: &'static str,
    running: bool,
    pid: Option<u32>,
}

#[derive(Serialize)]
struct ReconcilePayload<'a> {
    schema: &'static str,
    command: &'a str,
    running: bool,
    identity: &'a str,
    pid: u32,
    dns_addr: SocketAddr,
    proxy_addr: SocketAddr,
    https_addr: SocketAddr,
    private: bool,
    gateway_dir: &'a Path,
    client_ca_file: Option<PathBuf>,
    route_count: usize,
    registered: usize,
    already_present: usize,
    withdrawn: usize,
    skipped_gone: usize,
    warnings: Vec<String>,
}

/// One route as `gateway status` reports it: the live gateway's record, or the
/// desired route when no gateway is running.
#[derive(Serialize)]
#[serde(untagged)]
enum StatusRoute {
    Live(LiveRouteJson),
    Desired(DesiredRouteJson),
}

impl StatusRoute {
    fn domain(&self) -> &str {
        match self {
            Self::Live(route) => &route.domain,
            Self::Desired(route) => &route.domain,
        }
    }

    /// The HTTP upstream, or the TCP alias target for a TCP-only route.
    fn upstream(&self) -> Option<&str> {
        match self {
            Self::Live(route) => route.target.as_deref().or(route.tcp_target.as_deref()),
            Self::Desired(route) => route.target.as_deref().or(route.tcp_target.as_deref()),
        }
    }

    fn source(&self) -> &str {
        match self {
            Self::Live(route) => &route.source,
            Self::Desired(route) => &route.source,
        }
    }

    fn tls(&self) -> bool {
        match self {
            Self::Live(route) => route.tls,
            Self::Desired(route) => route.tls,
        }
    }
}

#[derive(Serialize)]
struct LiveRouteJson {
    domain: String,
    target: Option<String>,
    source: String,
    project: String,
    owner: Owner,
    tls: bool,
    tcp_addr: Option<SocketAddrV4>,
    dns_ip: Option<Ipv4Addr>,
    tcp_port: Option<u16>,
    tcp_target: Option<String>,
    expires_at_ms: Option<u64>,
}

#[derive(Serialize)]
struct DesiredRouteJson {
    domain: String,
    target: Option<String>,
    project: String,
    source: String,
    dns_ip: Option<Ipv4Addr>,
    tcp_port: Option<u16>,
    tcp_target: Option<String>,
    tls: bool,
}

#[derive(Serialize)]
struct StatusPayload<'a> {
    schema: &'static str,
    running: bool,
    legacy_gateway_detected: bool,
    identity: Option<&'a str>,
    pid: Option<u32>,
    dns_addr: Option<SocketAddr>,
    proxy_addr: Option<SocketAddr>,
    https_addr: Option<SocketAddr>,
    private: bool,
    client_ca_file: Option<PathBuf>,
    route_count: usize,
    desired_route_count: usize,
    routes: Vec<StatusRoute>,
    stats: Option<&'a Stats>,
}

fn render_down(pid: Option<u32>, output_json: bool) -> String {
    if output_json {
        json_text(&DownPayload {
            schema: GATEWAY_COMMAND_SCHEMA,
            command: "down",
            running: false,
            pid,
        })
    } else {
        match pid {
            Some(pid) => format!("Effigy gateway stopped (PID {pid})"),
            None => "Gateway is stopped".to_owned(),
        }
    }
}

fn render_reconcile(
    command: &str,
    report: &ReconcileReport,
    location: &GatewayLocation,
    output_json: bool,
) -> Result<String, GatewayClientError> {
    let warnings = report.warnings().collect::<Vec<_>>();
    if output_json {
        let host = status_sync(&location.paths)?.ok_or_else(|| {
            GatewayClientError::new(
                "report the machine gateway listeners",
                "the host stopped after reconciliation",
            )
        })?;
        return Ok(json_text(&ReconcilePayload {
            schema: GATEWAY_COMMAND_SCHEMA,
            command,
            running: true,
            identity: &host.identity,
            pid: host.pid,
            dns_addr: host.endpoints.dns,
            proxy_addr: host.endpoints.http,
            https_addr: host.endpoints.https,
            private: location.is_private(),
            gateway_dir: &location.paths.state,
            client_ca_file: location.private_ca_file(),
            route_count: host.stats.routes,
            registered: report.registered.len(),
            already_present: report.already_present.len(),
            withdrawn: report.withdrawn.len(),
            skipped_gone: report.skipped_gone.len(),
            warnings,
        }));
    }
    let mut output = format!(
        "Gateway is running\nRoutes: {} registered, {} already present, {} withdrawn, {} skipped for missing checkouts",
        report.registered.len(), report.already_present.len(), report.withdrawn.len(), report.skipped_gone.len(),
    );
    for warning in warnings {
        let _ = write!(output, "\nWarning: {warning}");
    }
    Ok(output)
}

async fn status(
    location: &GatewayLocation,
    output_json: bool,
) -> Result<String, GatewayClientError> {
    let client = connect_optional(&location.paths).await?;
    let legacy_gateway_detected = client.is_none() && location.observe_legacy().is_some();
    let desired = load_desired_routes(&location.home)?;
    let (host, routes) = match client {
        Some(mut client) => {
            let host = read_status(&mut client).await?;
            let routes = client.list().await.map_err(|error| {
                GatewayClientError::new("list the machine gateway routes", error)
            })?;
            (
                Some(host),
                routes
                    .iter()
                    .map(|entry| StatusRoute::Live(live_route(entry)))
                    .collect::<Vec<_>>(),
            )
        }
        None => (
            None,
            desired
                .iter()
                .map(|route| {
                    StatusRoute::Desired(DesiredRouteJson {
                        domain: route.domain.clone(),
                        target: route.target.clone(),
                        project: route.project.clone(),
                        source: route.source.clone(),
                        dns_ip: route.dns_ip,
                        tcp_port: route.tcp_port,
                        tcp_target: route.tcp_target.clone(),
                        tls: route.tls,
                    })
                })
                .collect(),
        ),
    };
    if output_json {
        return Ok(json_text(&StatusPayload {
            schema: "effigy.gateway.status.v1",
            running: host.is_some(),
            legacy_gateway_detected,
            identity: host.as_ref().map(|host| host.identity.as_str()),
            pid: host.as_ref().map(|host| host.pid),
            dns_addr: host.as_ref().map(|host| host.endpoints.dns),
            proxy_addr: host.as_ref().map(|host| host.endpoints.http),
            https_addr: host.as_ref().map(|host| host.endpoints.https),
            private: location.is_private(),
            client_ca_file: location.private_ca_file(),
            route_count: routes.len(),
            desired_route_count: desired.len(),
            routes,
            stats: host.as_ref().map(|host| &host.stats),
        }));
    }
    let mut output = match host {
        Some(host) => render_host(&host),
        None if legacy_gateway_detected => legacy::MIGRATION_HINT.to_owned(),
        None => "Gateway is stopped".to_owned(),
    };
    let _ = write!(
        output,
        "\nRoutes: {} ({} desired by Effigy)",
        routes.len(),
        desired.len()
    );
    for route in routes {
        let _ = write!(
            output,
            "\n- {} -> {} ({}, TLS {})",
            route.domain(),
            route.upstream().unwrap_or("no upstream"),
            route.source(),
            if route.tls() { "on" } else { "off" },
        );
    }
    Ok(output)
}

fn render_host(host: &Status) -> String {
    format!(
        "Gateway is hosted by `{}` (PID {})\nDNS: {}\nHTTP: {}\nHTTPS: {}\nTraffic: {} DNS queries ({} resolved), {} HTTP requests ({} proxied, {} without a route, {} upstream errors), {} WebSocket upgrades\nListeners: {} TCP aliases, {} TLS routes",
        host.identity, host.pid, host.endpoints.dns, host.endpoints.http, host.endpoints.https,
        host.stats.dns_queries, host.stats.dns_resolved, host.stats.http_requests,
        host.stats.proxied_requests, host.stats.no_route_requests, host.stats.upstream_errors,
        host.stats.websocket_upgrades, host.stats.tcp_listeners, host.stats.tls_routes,
    )
}

fn live_route(entry: &RouteEntry) -> LiveRouteJson {
    let route = &entry.route;
    LiveRouteJson {
        domain: route.name.clone(),
        target: route.upstream.clone(),
        source: route.owner.tool.clone(),
        project: route.owner.token.clone(),
        owner: route.owner.clone(),
        tls: route.tls,
        tcp_addr: entry.tcp_addr,
        dns_ip: entry.tcp_addr.map(|address| *address.ip()),
        tcp_port: entry.tcp_addr.map(|address| address.port()),
        tcp_target: route.tcp.as_ref().map(|alias| alias.target.clone()),
        expires_at_ms: entry.expires_at_ms,
    }
}
