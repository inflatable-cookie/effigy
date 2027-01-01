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
//!   through `effigy-kernel`.
//! * This module holds the control-plane work: reconciliation, ensuring a host
//!   exists, and serving it when this process wins the election.
//!
pub(crate) mod desired;
pub(crate) mod paths;
#[cfg(test)]
pub(super) mod tests;

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub(crate) use barge_gateway::RouteEntry;
use barge_gateway::{elect, Client, Config, Election, Owner, Paths, Route, Status};

use self::desired::{
    checkout_is_gone, dead_claim, edit_desired_routes, lookup_route, withdraw_desired_routes,
    AliasBind, DesiredRoute, TARGET_PROBE_TIMEOUT,
};
use self::paths::{
    active_paths, selected_private_root, validate_control_socket, PRIVATE_STATE_ROOT_ENV,
};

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
    observation_unknown: bool,
}

impl GatewayClientError {
    pub(crate) fn new(step: &'static str, reason: impl fmt::Display) -> Self {
        Self {
            step,
            reason: reason.to_string(),
            observation_unknown: false,
        }
    }

    pub(crate) fn observation(reason: impl fmt::Display) -> Self {
        Self {
            observation_unknown: true,
            ..Self::new("read the machine gateway route record", reason)
        }
    }

    pub(crate) fn observation_unknown(&self) -> bool {
        self.observation_unknown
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
    /// Effigy routes withdrawn because they no longer have a desired owner.
    pub(crate) withdrawn: Vec<String>,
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

impl ReconcileReport {
    pub(super) fn warnings(&self) -> impl Iterator<Item = String> + '_ {
        self.conflicts
            .iter()
            .map(|(domain, reason)| {
                format!("route `{domain}` conflicts with another owner ({reason})")
            })
            .chain(self.skipped_invalid.iter().map(|(domain, reason)| {
                format!("route `{domain}` could not be registered ({reason})")
            }))
    }

    pub(super) fn warn_on_skipped_routes(&self) {
        for warning in self.warnings() {
            eprintln!("[gateway] {warning}");
        }
    }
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
    alias_bind: AliasBind,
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
    for entry in &existing {
        let route = &entry.route;
        if route.owner.tool == EFFIGY_TOOL
            && lookup_route(desired, &route.name)
                .is_none_or(|wanted| checkout_is_gone(&wanted.project))
        {
            match client.unregister(&route.name, &route.owner).await {
                Ok(true) => report.withdrawn.push(route.name.clone()),
                Ok(false) | Err(barge_gateway::Error::Conflict { .. }) => {}
                Err(error) => {
                    return Err(GatewayClientError::new(
                        "withdraw a stale machine gateway route",
                        error,
                    ));
                }
            }
        }
    }
    for route in desired {
        let recorded = normalized_name(&route.domain);
        if checkout_is_gone(&route.project) {
            report.skipped_gone.push(recorded);
            continue;
        }
        let Some(wanted) = route.to_barge_route(alias_bind)? else {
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
                ));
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
    validate_control_socket(&paths.control)?;
    let client = match Client::connect(&paths.control).await {
        Ok(client) => client,
        Err(error) if gateway_absent(&error) => {
            spawn_host()?;
            connect_when_ready(&paths.control).await?
        }
        Err(error) => {
            return Err(GatewayClientError::new(
                "connect to the machine gateway",
                error,
            ));
        }
    };
    reconcile_record(client, home, paths_alias_bind(paths, home)).await
}

/// Hold the same Store gate as route publication so an earlier snapshot
/// cannot undo a route another Effigy invocation has just published.
async fn reconcile_record(
    mut client: Client,
    home: &Path,
    alias_bind: AliasBind,
) -> Result<ReconcileReport, GatewayClientError> {
    let runtime = tokio::runtime::Handle::current();
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || {
        edit_desired_routes(&home, |record| {
            runtime.block_on(reconcile_desired_routes(
                &mut client,
                &record.routes()?,
                alias_bind,
            ))
        })
    })
    .await
    .map_err(|error| GatewayClientError::new("reconcile the machine gateway routes", error))?
}

/// Serve the gateway after election and reconcile the same desired record
/// when another host has already won.
pub(crate) async fn serve_host(
    config: Config,
    home: Option<PathBuf>,
    alias_bind: AliasBind,
    shutdown: impl std::future::Future<Output = ()>,
) -> Result<HostOutcome, GatewayClientError> {
    let paths = config.paths.clone();
    validate_control_socket(&paths.control)?;
    let election = elect(config)
        .await
        .map_err(|error| GatewayClientError::new("elect the machine gateway host", error))?;
    match election {
        Election::Host(host) => {
            let server = host.serve(shutdown);
            let Some(home) = home else {
                server.await;
                return Ok(HostOutcome::Served);
            };
            let reconcile = async {
                let client = connect_when_ready(&paths.control).await?;
                reconcile_record(client, &home, alias_bind).await
            };
            tokio::pin!(server);
            tokio::select! {
                () = &mut server => {}
                result = reconcile => {
                    match result {
                        Ok(report) => report.warn_on_skipped_routes(),
                        Err(error) => eprintln!("[gateway] {error}"),
                    }
                    server.await;
                }
            }
            Ok(HostOutcome::Served)
        }
        Election::Client(client) => {
            if let Some(home) = home {
                reconcile_record(client, &home, alias_bind)
                    .await?
                    .warn_on_skipped_routes();
            }
            Ok(HostOutcome::AlreadyServing)
        }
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
pub(super) fn gateway_absent(error: &barge_gateway::Error) -> bool {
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
pub(super) fn already_serves(existing: &RouteEntry, wanted: &Route) -> bool {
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
pub(crate) fn normalized_name(name: &str) -> String {
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}

pub(super) fn runtime() -> Result<tokio::runtime::Runtime, GatewayClientError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| GatewayClientError::new("prepare the gateway control connection", error))
}

/// Barge checks whether the socket exists before connecting, so an absent
/// host still permits durable route edits under a long private root.
pub(super) async fn connect_optional(paths: &Paths) -> Result<Option<Client>, GatewayClientError> {
    match Client::connect(&paths.control).await {
        Ok(client) => Ok(Some(client)),
        Err(error) if gateway_absent(&error) => Ok(None),
        Err(error) => Err(GatewayClientError::new(
            "connect to the machine gateway",
            error,
        )),
    }
}

pub(super) async fn read_status(client: &mut Client) -> Result<Status, GatewayClientError> {
    client
        .status()
        .await
        .map_err(|error| GatewayClientError::new("read the machine gateway status", error))
}

pub(crate) fn status_sync(paths: &Paths) -> Result<Option<Status>, GatewayClientError> {
    runtime()?.block_on(async {
        let Some(mut client) = connect_optional(paths).await? else {
            return Ok(None);
        };
        read_status(&mut client).await.map(Some)
    })
}

pub(crate) fn gateway_https_port() -> Option<u16> {
    let paths = active_paths(None).ok()?;
    Some(status_sync(&paths).ok()??.endpoints.https.port())
}

pub(crate) fn list_routes_sync(
    paths: &Paths,
) -> Result<Option<Vec<RouteEntry>>, GatewayClientError> {
    runtime()?.block_on(async {
        let Some(mut client) = connect_optional(paths).await? else {
            return Ok(None);
        };
        client
            .list()
            .await
            .map(Some)
            .map_err(|error| GatewayClientError::new("list the machine gateway routes", error))
    })
}

pub(crate) fn private_route_probe_listener(
    https: bool,
) -> Result<Option<std::net::SocketAddr>, String> {
    private_route_probe_listener_at(selected_private_root().as_deref(), https)
}

pub(super) fn private_route_probe_listener_at(
    root: Option<&Path>,
    https: bool,
) -> Result<Option<std::net::SocketAddr>, String> {
    let Some(root) = root else {
        return Ok(None);
    };
    let status = active_paths(Some(root)).and_then(|paths| status_sync(&paths))
        .and_then(|status| status.ok_or_else(|| GatewayClientError::new(
            "read the private gateway status", "no host is listening on its control socket",
        )))
        .map_err(|error| format!(
            "the private gateway selected by `{PRIVATE_STATE_ROOT_ENV}` has no verified state ({error})"
        ))?;
    Ok(Some(if https {
        status.endpoints.https
    } else {
        status.endpoints.http
    }))
}

/// Resolves the live upstream `SocketAddr` registered for `domain` on the
/// active machine (or selected private) gateway, if any.
pub(crate) fn route_upstream_target(domain: &str) -> Option<std::net::SocketAddr> {
    let paths = active_paths(selected_private_root().as_deref()).ok()?;
    let routes = list_routes_sync(&paths).ok()??;
    let wanted = normalized_name(domain);
    routes
        .into_iter()
        .find(|entry| normalized_name(&entry.route.name) == wanted)
        .and_then(|entry| entry.route.upstream.as_deref()?.parse().ok())
}

pub(crate) fn foreign_route(domain: &str, owner: impl fmt::Display) -> GatewayClientError {
    GatewayClientError::new(
        "register a machine gateway route",
        format!("gateway domain `{domain}` is claimed by a foreign route from {owner}"),
    )
}

pub(crate) fn register_routes_sync(
    paths: &Paths,
    home: &Path,
    routes: &[DesiredRoute],
) -> Result<Option<Vec<RouteEntry>>, GatewayClientError> {
    if routes.is_empty() {
        return Ok(None);
    }
    change_routes_sync(paths, home, |_| {
        Ok(RouteChanges {
            publish: routes.to_vec(),
            ..RouteChanges::default()
        })
    })
    .map(|(_, live)| live)
}

fn paths_alias_bind(paths: &Paths, home: &Path) -> AliasBind {
    // Only a private root uses the same directory for the control socket and
    // its machine journal home.
    AliasBind::from_private(paths.control.parent() == Some(home))
}

#[derive(Default)]
pub(crate) struct RouteChanges {
    pub(crate) publish: Vec<DesiredRoute>,
    pub(crate) withdraw: Vec<String>,
    /// Membership changes to routes whose live endpoint stays in use.
    pub(crate) retain: Vec<DesiredRoute>,
}

/// Plan a container registration against the locked route table so concurrent
/// checkouts cannot allocate the same alias or replace each other's claims.
pub(crate) fn change_routes_sync(
    paths: &Paths,
    home: &Path,
    plan: impl FnOnce(&[DesiredRoute]) -> Result<RouteChanges, GatewayClientError>,
) -> Result<(Vec<DesiredRoute>, Option<Vec<RouteEntry>>), GatewayClientError> {
    let runtime = runtime()?;
    let alias_bind = paths_alias_bind(paths, home);
    edit_desired_routes(home, |record| {
        let previous = record.routes()?;
        let (active, gone): (Vec<_>, Vec<_>) = previous
            .iter()
            .cloned()
            .partition(|route| !checkout_is_gone(&route.project));
        let RouteChanges {
            publish: routes,
            withdraw: mut stale,
            retain,
        } = plan(&active)?;
        stale.extend(
            gone.into_iter()
                .filter(|route| lookup_route(&routes, &route.domain).is_none())
                .map(|route| route.domain),
        );
        stale.sort();
        stale.dedup();
        let deadline = Instant::now() + TARGET_PROBE_TIMEOUT;
        let mut wanted = Vec::with_capacity(routes.len());
        for route in &routes {
            if let Some(existing) = lookup_route(&previous, &route.domain) {
                if existing.project != route.project && !dead_claim(existing, deadline)? {
                    return Err(foreign_route(
                        &route.domain,
                        format_args!("checkout `{}`", existing.project),
                    ));
                }
            }
            let request = route.to_barge_route(alias_bind)?.ok_or_else(|| {
                GatewayClientError::new(
                    "register a machine gateway route",
                    format!(
                        "route `{}` has no upstream or bound TCP alias",
                        route.domain
                    ),
                )
            })?;
            wanted.push(request);
        }
        let mut client = runtime.block_on(connect_optional(paths))?;
        if let Some(client) = client.as_mut() {
            // A renamed alias can reuse the old listener tuple with a new
            // upstream, so withdraw obsolete names before registering it.
            for route in stale
                .iter()
                .filter_map(|domain| lookup_route(&previous, domain))
            {
                runtime.block_on(unregister(client, route))?;
            }
        }
        let upserts = routes.iter().chain(&retain).cloned().collect::<Vec<_>>();
        record.apply(&upserts, &stale)?;
        if let Some(client) = client.as_mut() {
            let mut live = Vec::with_capacity(wanted.len());
            for (index, request) in wanted.into_iter().enumerate() {
                match runtime.block_on(client.register(request)) {
                    Ok(entry) => live.push(entry),
                    Err(error) => {
                        // Explicit refusals leave this name unchanged on the
                        // host. Keep the acknowledged prefix and restore the
                        // refused route and the suffix we never sent.
                        if route_refused(&error)
                            || matches!(error, barge_gateway::Error::Conflict { .. })
                        {
                            let unsent = &routes[index..];
                            let previous = unsent
                                .iter()
                                .filter_map(|route| lookup_route(&previous, &route.domain).cloned())
                                .collect::<Vec<_>>();
                            let names = unsent
                                .iter()
                                .map(|route| route.domain.clone())
                                .collect::<Vec<_>>();
                            record.apply(&previous, &names)?;
                        }
                        return Err(match error {
                            barge_gateway::Error::Conflict { name, reason } => {
                                foreign_route(&name, reason)
                            }
                            error => {
                                GatewayClientError::new("register a machine gateway route", error)
                            }
                        });
                    }
                }
            }
            return Ok((routes, Some(live)));
        }
        Ok((routes, None))
    })
}

pub(crate) fn deregister_routes_sync(
    paths: &Paths,
    home: &Path,
    project: &str,
    domains: &[String],
) -> Result<Vec<DesiredRoute>, GatewayClientError> {
    withdraw_routes_sync(paths, home, project, |route| {
        domains
            .iter()
            .any(|domain| normalized_name(domain) == normalized_name(&route.domain))
    })
}

/// The predicate is evaluated under the same gate as publication and live
/// withdrawal. For listeners it also fences the exact generation.
pub(crate) fn withdraw_routes_sync(
    paths: &Paths,
    home: &Path,
    project: &str,
    matches: impl Fn(&DesiredRoute) -> bool,
) -> Result<Vec<DesiredRoute>, GatewayClientError> {
    withdraw_routes_sync_retaining(paths, home, project, matches, |_| None)
}

/// Live gateway daemon withdrawal status for a checkout's route teardown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LiveWithdrawalStatus {
    Withdrawn,
    NonePresent,
    DaemonUnreachable,
    OwnerConflict,
}

/// Verified outcome of withdrawing desired and live gateway routes.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RouteWithdrawalOutcome {
    pub(crate) removed_desired: Vec<DesiredRoute>,
    pub(crate) withdrawn_live: Vec<String>,
    pub(crate) live_status: LiveWithdrawalStatus,
    pub(crate) conflicts: Vec<String>,
    pub(crate) daemon_error: Option<String>,
}

/// Relinquish ownership under the withdrawal gate. Updating a route's
/// membership alone leaves its live endpoint in place.
pub(crate) fn withdraw_routes_sync_retaining(
    paths: &Paths,
    home: &Path,
    project: &str,
    matches: impl Fn(&DesiredRoute) -> bool,
    retain: impl Fn(&DesiredRoute) -> Option<DesiredRoute>,
) -> Result<Vec<DesiredRoute>, GatewayClientError> {
    let outcome =
        withdraw_routes_verified_sync_retaining(paths, home, project, &[], matches, retain)?;
    Ok(outcome.removed_desired)
}

/// Relinquish ownership under the withdrawal gate and verify live daemon route
/// removal for both removed desired routes and any `declared_domains` not
/// retained by another environment in this checkout.
pub(crate) fn withdraw_routes_verified_sync_retaining(
    paths: &Paths,
    home: &Path,
    project: &str,
    declared_domains: &[String],
    matches: impl Fn(&DesiredRoute) -> bool,
    retain: impl Fn(&DesiredRoute) -> Option<DesiredRoute>,
) -> Result<RouteWithdrawalOutcome, GatewayClientError> {
    let runtime = runtime()?;
    withdraw_desired_routes(home, |record| {
        let all_routes = record.routes()?;
        let mut retained = Vec::new();
        let mut removed = Vec::new();
        let mut still_desired_for_project = std::collections::BTreeSet::new();

        for route in all_routes {
            if route.project == project && matches(&route) {
                if let Some(updated) = retain(&route) {
                    still_desired_for_project.insert(normalized_name(&updated.domain));
                    retained.push(updated);
                } else {
                    removed.push(route);
                }
            } else if route.project == project {
                still_desired_for_project.insert(normalized_name(&route.domain));
            }
        }

        let mut target_domains = std::collections::BTreeSet::new();
        for route in &removed {
            target_domains.insert(normalized_name(&route.domain));
        }
        for domain in declared_domains {
            let normalized = normalized_name(domain);
            if !still_desired_for_project.contains(&normalized) {
                target_domains.insert(normalized);
            }
        }

        let removed_domains = removed
            .iter()
            .map(|route| route.domain.clone())
            .collect::<Vec<_>>();

        if target_domains.is_empty() {
            if !retained.is_empty() || !removed_domains.is_empty() {
                record.apply(&retained, &removed_domains)?;
            }
            return Ok(RouteWithdrawalOutcome {
                removed_desired: removed,
                withdrawn_live: Vec::new(),
                live_status: LiveWithdrawalStatus::NonePresent,
                conflicts: Vec::new(),
                daemon_error: None,
            });
        }

        let owner = Owner::new(EFFIGY_TOOL, project);
        let outcome = match runtime.block_on(Client::connect(&paths.control)) {
            Ok(mut client) => {
                let live_entries = runtime.block_on(client.list()).map_err(|error| {
                    GatewayClientError::new("list the machine gateway routes", error)
                })?;
                let mut withdrawn_live = Vec::new();
                let mut conflicts = Vec::new();

                for domain in &target_domains {
                    let Some(entry) = live_entries
                        .iter()
                        .find(|entry| normalized_name(&entry.route.name) == *domain)
                    else {
                        continue;
                    };
                    if entry.route.owner.tool != EFFIGY_TOOL || entry.route.owner.token != project {
                        conflicts.push(format!(
                            "`{domain}` is owned by `{}:{}`",
                            entry.route.owner.tool, entry.route.owner.token
                        ));
                        continue;
                    }
                    match runtime.block_on(client.unregister(&entry.route.name, &owner)) {
                        Ok(true) => withdrawn_live.push(entry.route.name.clone()),
                        Ok(false) => {}
                        Err(barge_gateway::Error::Conflict { name, reason }) => {
                            conflicts.push(format!("`{name}`: {reason}"));
                        }
                        Err(error) => {
                            return Err(GatewayClientError::new(
                                "withdraw a machine gateway route",
                                format!("`{domain}`: {error}"),
                            ));
                        }
                    }
                }

                let live_status = if !conflicts.is_empty() {
                    LiveWithdrawalStatus::OwnerConflict
                } else if !withdrawn_live.is_empty() {
                    LiveWithdrawalStatus::Withdrawn
                } else {
                    LiveWithdrawalStatus::NonePresent
                };

                RouteWithdrawalOutcome {
                    removed_desired: removed,
                    withdrawn_live,
                    live_status,
                    conflicts,
                    daemon_error: None,
                }
            }
            Err(error) if gateway_absent(&error) => {
                let daemon_error = if paths.control.exists() {
                    Some(format!(
                        "gateway control socket `{}` is unreachable: {error}",
                        paths.control.display()
                    ))
                } else {
                    None
                };
                RouteWithdrawalOutcome {
                    removed_desired: removed,
                    withdrawn_live: Vec::new(),
                    live_status: LiveWithdrawalStatus::DaemonUnreachable,
                    conflicts: Vec::new(),
                    daemon_error,
                }
            }
            Err(error) => {
                return Err(GatewayClientError::new(
                    "connect to the machine gateway",
                    error,
                ));
            }
        };

        if !retained.is_empty() || !removed_domains.is_empty() {
            record.apply(&retained, &removed_domains)?;
        }
        Ok(outcome)
    })
}

async fn unregister(client: &mut Client, route: &DesiredRoute) -> Result<(), GatewayClientError> {
    let owner = Owner::new(EFFIGY_TOOL, &route.project);
    match client.unregister(&route.domain, &owner).await {
        // A different tool or checkout has already replaced the live route.
        Ok(_) | Err(barge_gateway::Error::Conflict { .. }) => Ok(()),
        Err(error) => Err(GatewayClientError::new(
            "withdraw a machine gateway route",
            format!("`{}`: {error}", route.domain),
        )),
    }
}
