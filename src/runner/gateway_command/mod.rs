use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration;

use barge_gateway::{Paths, RouteEntry, Status};
use effigy_cli::{GatewayArgs, GatewayPrivateArgs, GatewaySubcommand};
use serde_json::{json, Value};
use tokio::time::{sleep, timeout};

use super::error::RunnerError;
use super::feedback::live_progress;
use super::gateway_client::paths::{
    active_home, active_paths, selected_private_root, IDENTITY, PRIVATE_STATE_ROOT_ENV,
};
use super::gateway_client::{
    connect_optional, desired::load_desired_routes, effigy_host_for_restart,
    ensure_connected_and_reconcile, read_status, reconcile_record, runtime, GatewayClientError,
    ReconcileReport,
};

mod daemon;
mod elevation;
mod setup;
#[cfg(test)]
mod tests;

pub use daemon::run_internal_gateway;

const STDERR_LOG: &str = "effigy-gateway.stderr.log";
const START_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const CONTROL_POLL: Duration = Duration::from_millis(50);

struct GatewayLocation {
    paths: Paths,
    home: PathBuf,
    private_root: Option<PathBuf>,
}

impl GatewayLocation {
    fn resolve(private: Option<&GatewayPrivateArgs>) -> Result<Self, GatewayClientError> {
        let private_root = private
            .map(|private| private.state_root.clone())
            .or_else(selected_private_root);
        let paths = active_paths(private_root.as_deref())?;
        let home = active_home(private_root.as_deref())?;
        #[cfg(test)]
        let private_root = private_root.or_else(|| Some(paths.state.clone()));
        Ok(Self {
            paths,
            home,
            private_root,
        })
    }

    fn is_private(&self) -> bool {
        self.private_root.is_some()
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
            let replace = args.subcommand == GatewaySubcommand::Restart;
            let (command, action) = if replace {
                ("restart", "replacing the Effigy gateway")
            } else {
                ("up", "connecting to the gateway")
            };
            let report =
                live_progress(action, "the gateway control socket to answer", |progress| {
                    let report = start_detached(&location, args.private.as_ref(), replace)?;
                    progress.update(|_| {
                        effigy_ui::steps::ProgressFrame::new("gateway control socket ready")
                    });
                    Ok(report)
                })?;
            Ok(render_reconcile(command, &report, args.output_json))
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
    let report = start_detached(&location, None, false)?;
    report.warn_on_skipped_routes();
    Ok(())
}

fn refuse_fixture_mutation(private: bool) -> Result<(), RunnerError> {
    let is_fixture = cfg!(test)
        || (cfg!(debug_assertions)
            && std::env::vars_os().any(|(key, _)| {
                key.to_string_lossy().starts_with("EFFIGY_TEST_") || key == "NEXTEST"
            }))
        || std::env::current_exe()
            .ok()
            .is_some_and(|exe| exe.parent().is_some_and(|parent| parent.ends_with("deps")));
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
    replace: bool,
) -> Result<ReconcileReport, GatewayClientError> {
    let mut child = None;
    let result = runtime()?.block_on(async {
        let mut spawn = |replace| {
            let process = daemon::spawn_detached_host(location, private, replace)?;
            let pid = process.id();
            child = Some(process);
            Ok(pid)
        };
        if replace {
            restart(location, spawn).await
        } else {
            ensure_connected_and_reconcile(&location.paths, &location.home, || {
                spawn(false).map(|_| ())
            })
            .await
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

async fn restart(
    location: &GatewayLocation,
    spawn: impl FnOnce(bool) -> Result<u32, GatewayClientError>,
) -> Result<ReconcileReport, GatewayClientError> {
    let replacing = effigy_host_for_restart(&location.paths).await?.is_some();
    let pid = spawn(replacing)?;
    let client = timeout(START_TIMEOUT, async {
        loop {
            if let Ok(Some(mut client)) = connect_optional(&location.paths).await {
                if let Ok(status) = read_status(&mut client).await {
                    if status.pid == pid && status.identity == IDENTITY {
                        return client;
                    }
                }
            }
            sleep(CONTROL_POLL).await;
        }
    })
    .await
    .map_err(|_| {
        GatewayClientError::new(
            "restart the machine gateway",
            format!("the new Effigy host (PID {pid}) did not publish a ready control socket"),
        )
    })?;
    reconcile_record(client, &location.home).await
}

async fn down(location: &GatewayLocation, output_json: bool) -> Result<String, GatewayClientError> {
    let Some(mut client) = connect_optional(&location.paths).await? else {
        return Ok(render_down(None, output_json));
    };
    let status = read_status(&mut client).await?;
    if status.identity != IDENTITY {
        return Err(GatewayClientError::new(
            "stop the machine gateway",
            format!(
                "gateway is hosted by `{}` (PID {}); run `barge gateway stop` to stop it",
                status.identity, status.pid,
            ),
        ));
    }
    client
        .stop(IDENTITY)
        .await
        .map_err(|error| GatewayClientError::new("stop the machine gateway", error))?;
    drop(client);
    timeout(STOP_TIMEOUT, async {
        // Wait for the stopping host to remove the socket. A new host may
        // bind the same pathname, so a different PID also settles this stop.
        loop {
            match connect_optional(&location.paths).await {
                Ok(None) => break,
                Ok(Some(mut client)) => {
                    if read_status(&mut client)
                        .await
                        .is_ok_and(|live| live.pid != status.pid)
                    {
                        break;
                    }
                }
                Err(_) => {}
            }
            sleep(CONTROL_POLL).await;
        }
    })
    .await
    .map_err(|_| {
        GatewayClientError::new(
            "stop the machine gateway",
            format!(
                "Effigy host (PID {}) acknowledged stop and its control socket is still open",
                status.pid
            ),
        )
    })?;
    Ok(render_down(Some(status.pid), output_json))
}

fn render_down(pid: Option<u32>, output_json: bool) -> String {
    if output_json {
        json!({
            "schema": "effigy.gateway.command.v1",
            "command": "down",
            "running": false,
            "pid": pid,
        })
        .to_string()
    } else {
        match pid {
            Some(pid) => format!("Effigy gateway stopped (PID {pid})"),
            None => "Gateway is stopped".to_owned(),
        }
    }
}

fn render_reconcile(command: &str, report: &ReconcileReport, output_json: bool) -> String {
    let warnings = report.warnings().collect::<Vec<_>>();
    if output_json {
        return json!({
            "schema": "effigy.gateway.command.v1",
            "command": command,
            "running": true,
            "registered": report.registered.len(),
            "already_present": report.already_present.len(),
            "withdrawn": report.withdrawn.len(),
            "skipped_gone": report.skipped_gone.len(),
            "warnings": warnings,
        })
        .to_string();
    }
    let mut output = format!(
        "Gateway is running\nRoutes: {} registered, {} already present, {} withdrawn, {} skipped for missing checkouts",
        report.registered.len(), report.already_present.len(), report.withdrawn.len(), report.skipped_gone.len(),
    );
    for warning in warnings {
        let _ = write!(output, "\nWarning: {warning}");
    }
    output
}

async fn status(
    location: &GatewayLocation,
    output_json: bool,
) -> Result<String, GatewayClientError> {
    let desired = load_desired_routes(&location.home)?;
    let (host, routes) = match connect_optional(&location.paths).await? {
        Some(mut client) => {
            let host = read_status(&mut client).await?;
            let routes = client.list().await.map_err(|error| {
                GatewayClientError::new("list the machine gateway routes", error)
            })?;
            (
                Some(host),
                routes.iter().map(live_route_json).collect::<Vec<_>>(),
            )
        }
        None => (
            None,
            desired
                .iter()
                .map(|route| {
                    json!({
                        "domain": route.domain,
                        "target": route.target,
                        "project": route.project,
                        "source": route.source,
                        "dns_ip": route.dns_ip,
                        "tcp_port": route.tcp_port,
                        "tcp_target": route.tcp_target,
                        "tls": route.tls,
                    })
                })
                .collect(),
        ),
    };
    if output_json {
        return Ok(json!({
            "schema": "effigy.gateway.status.v1",
            "running": host.is_some(),
            "identity": host.as_ref().map(|host| &host.identity),
            "pid": host.as_ref().map(|host| host.pid),
            "dns_addr": host.as_ref().map(|host| host.endpoints.dns),
            "proxy_addr": host.as_ref().map(|host| host.endpoints.http),
            "https_addr": host.as_ref().map(|host| host.endpoints.https),
            "private": location.is_private(),
            "route_count": routes.len(),
            "desired_route_count": desired.len(),
            "routes": routes,
            "stats": host.as_ref().map(|host| &host.stats),
        })
        .to_string());
    }
    let mut output = match host {
        Some(host) => render_host(&host),
        None => "Gateway is stopped".to_owned(),
    };
    let _ = write!(
        output,
        "\nRoutes: {} ({} desired by Effigy)",
        routes.len(),
        desired.len()
    );
    for route in routes {
        let target = route["target"]
            .as_str()
            .or_else(|| route["tcp_target"].as_str())
            .unwrap_or("no upstream");
        let _ = write!(
            output,
            "\n- {} -> {} ({}, TLS {})",
            route["domain"].as_str().unwrap_or_default(),
            target,
            route["source"].as_str().unwrap_or_default(),
            if route["tls"] == true { "on" } else { "off" },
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

fn live_route_json(entry: &RouteEntry) -> Value {
    let route = &entry.route;
    json!({
        "domain": route.name,
        "target": route.upstream,
        "source": route.owner.tool,
        "project": route.owner.token,
        "owner": route.owner,
        "tls": route.tls,
        "tcp_addr": entry.tcp_addr,
        "dns_ip": entry.tcp_addr.map(|address| *address.ip()),
        "tcp_port": entry.tcp_addr.map(|address| address.port()),
        "tcp_target": route.tcp.as_ref().map(|alias| &alias.target),
        "expires_at_ms": entry.expires_at_ms,
    })
}
