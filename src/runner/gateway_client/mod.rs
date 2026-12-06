//! Effigy's client for the machine-wide Barge gateway.
//!
//! Barge owns the one gateway for this machine (`crates/barge-gateway` in the
//! Barge repository). Effigy keeps its desired routes in the shared
//! `gateway-endpoints` machine-facts row and, whenever it is about to use the
//! gateway, re-registers every live route that the running host does not
//! already hold. A reinstalled or restarted gateway therefore loses nothing
//! that Effigy still wants: the record is the durable half, the host is the
//! live half, and this module is the seam between them.
//!
//! * [`paths`] resolves the gateway's state directory and the configuration an
//!   `effigy`-identified host serves with.
//! * [`desired`] reads and writes `<home>/.effigy/state/machine.db` directly
//!   through `effigy-kernel`, with no dependency on the retiring
//!   `crates/effigy-gateway`.
//! * This module holds the control-plane work: reconciliation, ensuring a host
//!   exists, and serving it when this process wins the election.
//!
//! Every function takes its home and paths from the caller. Nothing here reads
//! `HOME`, a fixed gateway path, or a real operator store, so a private
//! `barge_gateway::Config::private` fixture exercises the same code as a
//! production host.
//!
//! Phase 1B proves this seam against a private host; Phase 2A moves the live
//! gateway callers onto it, and that is the first code outside the fixtures to
//! use these items.
#![allow(dead_code)]

pub(crate) mod desired;
pub(crate) mod paths;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use barge_gateway::{
    elect, elect_replacing, Client, Config, Election, Owner, Paths, Route, RouteEntry,
};

use self::desired::{checkout_is_gone, load_desired_routes, DesiredRoute};

/// Effigy's route owner tool, the identity a Barge host reports for routes
/// Effigy registered.
pub(crate) const EFFIGY_TOOL: &str = "effigy";

/// How long a started host has to answer on its control socket before the
/// caller gives up and names the failure.
const HOST_START_TIMEOUT: Duration = Duration::from_secs(15);

/// How often a starting host's control socket is retried.
const HOST_START_POLL: Duration = Duration::from_millis(50);

/// One gateway-client failure: the step that failed and Barge's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GatewayClientError {
    step: &'static str,
    reason: String,
}

impl GatewayClientError {
    pub(crate) fn new(step: &'static str, reason: impl fmt::Display) -> Self {
        Self {
            step,
            reason: reason.to_string(),
        }
    }

    /// The step this failure happened in, as a person reads it.
    pub(crate) fn step(&self) -> &'static str {
        self.step
    }

    /// Barge's own reason, with no wrapping added.
    pub(crate) fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for GatewayClientError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.step, self.reason)
    }
}

impl std::error::Error for GatewayClientError {}

/// What one reconciliation of the durable record against a running host found.
///
/// Every desired route is accounted for exactly once. Nothing here is an error:
/// a route held by another tool, a checkout that is gone and a row this build
/// cannot express as a Barge route are all expected on a real machine.
///
/// Every name is the host's own form: lower case, without a trailing dot.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReconcileReport {
    /// Routes this pass registered on the host.
    pub(crate) registered: Vec<String>,
    /// Routes the host already held, unchanged, under Effigy's ownership.
    pub(crate) already_present: Vec<String>,
    /// Routes skipped because their recorded checkout is gone from disk.
    pub(crate) skipped_gone: Vec<String>,
    /// Routes skipped because the record names nothing Barge can serve, with
    /// the reason it cannot: the record cannot express the row, or the host
    /// refused it. A refused row stays refused on every pass, so it is recorded
    /// here rather than stopping the routes that come after it.
    pub(crate) skipped_invalid: Vec<(String, String)>,
    /// Routes another owner holds: the domain and Barge's reason.
    pub(crate) conflicts: Vec<(String, String)>,
}

/// What one host-loop attempt found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostOutcome {
    /// This process held the election and served the gateway until shutdown.
    Served,
    /// Another process already serves this gateway; nothing was taken over.
    AlreadyServing,
}

/// Re-register every desired route the host does not already hold.
///
/// A route is Effigy's own when the host records tool `effigy` and the same
/// token, and it is already correct when its upstream, TLS flag and TCP alias
/// match. Anything else is re-registered under Effigy's ownership, which
/// replaces Effigy's own stale claim.
///
/// One row never stops the others: a domain another tool owns is recorded as a
/// conflict, and a route the host refuses (an invalid name, or a certificate it
/// cannot issue) is recorded with its reason. Only a failure of the connection
/// or of the host itself ends the pass, because then nothing after it could be
/// registered either.
pub(crate) async fn reconcile_desired_routes(
    client: &mut Client,
    desired: &[DesiredRoute],
) -> Result<ReconcileReport, GatewayClientError> {
    let existing = client
        .list()
        .await
        .map_err(|error| GatewayClientError::new("list the machine gateway routes", error))?;
    let mut live = BTreeMap::new();
    for entry in &existing {
        live.insert(normalized_name(&entry.route.name), entry);
    }
    let mut report = ReconcileReport::default();
    for route in desired {
        let recorded = normalized_name(&route.domain);
        if checkout_is_gone(&route.project) {
            report.skipped_gone.push(recorded);
            continue;
        }
        let Some(wanted) = route.to_barge_route()? else {
            report.skipped_invalid.push((
                recorded,
                "the record has no upstream and no TCP alias Barge can serve".to_owned(),
            ));
            continue;
        };
        let name = normalized_name(&wanted.name);
        if live
            .get(&name)
            .is_some_and(|entry| already_serves(entry, &wanted))
        {
            report.already_present.push(name);
            continue;
        }
        match client.register(wanted).await {
            Ok(_) => report.registered.push(name),
            Err(barge_gateway::Error::Conflict { name, reason }) => {
                report.conflicts.push((name, reason));
            }
            Err(error) if route_refused(&error) => {
                report.skipped_invalid.push((name, error.to_string()));
            }
            Err(error) => {
                return Err(GatewayClientError::new(
                    "register a machine gateway route",
                    error,
                ))
            }
        }
    }
    Ok(report)
}

/// Connect to the running gateway, starting one with `spawn_host` if none is
/// listening, then reconcile the durable record into it.
///
/// A gateway that is not running is not a failure: an absent control socket is
/// the ordinary state after a reinstall, and the caller supplies the way to
/// start one (a daemon, a supervisor, or the host loop in this process).
pub(crate) async fn ensure_connected_and_reconcile(
    paths: &Paths,
    home: &Path,
    spawn_host: impl FnOnce() -> Result<(), GatewayClientError>,
) -> Result<ReconcileReport, GatewayClientError> {
    let mut client = match Client::connect(&paths.control).await {
        Ok(client) => client,
        Err(error) if gateway_absent(&error) => {
            spawn_host()?;
            connect_when_ready(&paths.control).await?
        }
        Err(error) => {
            return Err(GatewayClientError::new(
                "connect to the machine gateway",
                error,
            ))
        }
    };
    let desired = load_desired_routes(home)?;
    reconcile_desired_routes(&mut client, &desired).await
}

/// Serve the gateway when this process wins the election, or return at once
/// when another process already serves it.
///
/// `replace` asks a running host to hand its listeners over, which is how an
/// upgraded Effigy takes its own gateway back. `shutdown` ends this process's
/// host loop; the caller owns what "shut down" means here.
pub(crate) async fn serve_host(
    config: Config,
    replace: bool,
    shutdown: impl std::future::Future<Output = ()>,
) -> Result<HostOutcome, GatewayClientError> {
    let election = if replace {
        elect_replacing(config).await
    } else {
        elect(config).await
    }
    .map_err(|error| GatewayClientError::new("elect the machine gateway host", error))?;
    match election {
        Election::Host(host) => {
            host.serve(shutdown).await;
            Ok(HostOutcome::Served)
        }
        Election::Client(_client) => Ok(HostOutcome::AlreadyServing),
        // Barge's election owns outcomes this build does not serve; nothing
        // about it is Effigy's to describe, so the refusal never prints it.
        _ => Err(GatewayClientError::new(
            "elect the machine gateway host",
            "the election returned an outcome this build does not serve; upgrade Effigy",
        )),
    }
}

/// Whether the host refused this one route rather than failing the connection.
///
/// An invalid name or a certificate the host cannot issue is a property of the
/// row, so the same pass can still register the rest and the next pass will see
/// the same refusal.
fn route_refused(error: &barge_gateway::Error) -> bool {
    matches!(
        error,
        barge_gateway::Error::Invalid(_) | barge_gateway::Error::Certificate { .. }
    )
}

/// Whether an election failure means nobody is listening yet.
fn gateway_absent(error: &barge_gateway::Error) -> bool {
    matches!(
        error,
        barge_gateway::Error::Io(io_error)
            if matches!(
                io_error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            )
    )
}

/// Retry the control connection while a just-started host binds it.
async fn connect_when_ready(control: &Path) -> Result<Client, GatewayClientError> {
    let deadline = tokio::time::Instant::now() + HOST_START_TIMEOUT;
    let mut first_failure: Option<String> = None;
    loop {
        match Client::connect(control).await {
            Ok(client) => return Ok(client),
            // The first answer says why nothing is listening yet; a later one
            // usually just repeats it.
            Err(error) => {
                first_failure.get_or_insert_with(|| error.to_string());
            }
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(HOST_START_POLL).await;
    }
    let reason =
        first_failure.unwrap_or_else(|| "the host did not answer before the deadline".to_owned());
    Err(GatewayClientError::new(
        "connect to the machine gateway",
        reason,
    ))
}

/// Whether a live host entry is exactly what Effigy wants, under Effigy's own
/// ownership.
fn already_serves(existing: &RouteEntry, wanted: &Route) -> bool {
    existing.route.upstream == wanted.upstream
        && existing.route.tls == wanted.tls
        && existing.route.tcp == wanted.tcp
        && owner_is_effigy(&existing.route.owner, wanted)
}

fn owner_is_effigy(existing: &Owner, wanted: &Route) -> bool {
    existing.tool == EFFIGY_TOOL
        && wanted.owner.tool == EFFIGY_TOOL
        && existing.token == wanted.owner.token
}

/// A DNS name as the host compares it: no trailing dot, lower case.
fn normalized_name(name: &str) -> String {
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}
