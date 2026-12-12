//! Effigy's desired gateway routes, kept where both tools read them.
//!
//! The record lives in the shared machine-facts row `gateway-endpoints` inside
//! `<home>/.effigy/state/machine.db`: a `schema: 1` snapshot whose
//! `documents.routes.routes` map is keyed by domain. The snapshot format is
//! preserved so routes from earlier Effigy builds remain readable.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use effigy_kernel::ctx::{CleanupContext, EffectContext};
use effigy_kernel::gate::Wait;
use effigy_kernel::id::{EndpointKind, ResourceId, Scope};
use effigy_kernel::observe::{Observed, UnknownReason};
use effigy_kernel::outcome::Invocation;
use effigy_kernel::root::StateRoot;
use effigy_kernel::run::{Effect, FactOptions, Fence, MachineFacts, Reconciled, SettlementAdapter};
use effigy_kernel::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::{normalized_name, GatewayClientError, EFFIGY_TOOL};
use crate::runner::task_engine::{
    bounded_effect_context, cleanup_context, uncancelled_observe_context,
};

/// The machine-facts row the gateway's routes live in. Every Effigy checkout
/// shares it, and so does Barge's own gateway when it publishes routes.
const ROW: &str = "gateway-endpoints";

/// The endpoint document that holds the route table.
const ROUTE_DOCUMENT: &str = "routes";

/// The key inside that document whose map is the route table.
const ROUTE_TABLE: &str = "routes";

/// The only snapshot schema this build reads or writes.
const SCHEMA: u64 = 1;

/// Budget for one pure read of the record.
const OBSERVE_BUDGET: Duration = Duration::from_secs(5);

/// Budget for one write of the record, including its kernel transaction.
const WRITE_BUDGET: Duration = Duration::from_secs(30);

/// How long one write waits for another process's transaction on the row.
const WRITE_GATE_WAIT: Duration = Duration::from_secs(20);

/// One route Effigy wants the machine gateway to serve.
///
/// The fields are the ones the existing snapshot writes, so a record is read
/// and returned unchanged. `source`, `registered` and any field a build this one
/// does not name are carried through untouched: the route record is shared, and
/// rewriting it must not quietly drop what another build recorded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct DesiredRoute {
    /// The DNS name the route claims.
    pub(crate) domain: String,
    /// HTTP upstream as `host:port`; absent for a DNS-only TCP alias.
    #[serde(default)]
    pub(crate) target: Option<String>,
    /// The address the DNS layer answers with, when it is not loopback.
    #[serde(default)]
    pub(crate) dns_ip: Option<Ipv4Addr>,
    /// Loopback port for a TCP alias listener.
    #[serde(default)]
    pub(crate) tcp_port: Option<u16>,
    /// Upstream of the TCP alias listener as `host:port`.
    #[serde(default)]
    pub(crate) tcp_target: Option<String>,
    /// How the route was registered (`container`, `task`, `manual`).
    #[serde(default)]
    pub(crate) source: String,
    /// Absolute path of the checkout that wants the route.
    pub(crate) project: String,
    /// The managed listener that owns a route published by a host listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) managed_listener: Option<Value>,
    /// Whether the gateway terminates TLS for this name.
    #[serde(default)]
    pub(crate) tls: bool,
    /// When the route was first registered, as RFC 3339.
    #[serde(default)]
    pub(crate) registered: String,
    /// Fields another build wrote that this one does not name.
    #[serde(flatten)]
    pub(crate) extra: BTreeMap<String, Value>,
}

/// The host-side binding policy for desired TCP aliases.
#[derive(Debug, Clone, Copy)]
pub(crate) enum AliasBind {
    Native,
    Ephemeral,
}

impl AliasBind {
    pub(crate) fn from_private(private: bool) -> Self {
        if private {
            Self::Ephemeral
        } else {
            Self::Native
        }
    }
}

impl DesiredRoute {
    /// The route as Barge's host describes it, or `None` when this record
    /// cannot be expressed there.
    ///
    /// `None` is the honest answer for a legacy row with no upstream and no TCP
    /// alias, or one recorded without a checkout: nothing can be registered for
    /// it, and inventing a target would publish a route nobody asked for.
    pub(crate) fn to_barge_route(
        &self,
        alias_bind: AliasBind,
    ) -> Result<Option<barge_gateway::Route>, GatewayClientError> {
        if self.project.trim().is_empty() {
            return Ok(None);
        }
        let owner = barge_gateway::Owner::new(EFFIGY_TOOL, self.project.as_str());
        let owner = match Path::new(&self.project).is_absolute() {
            true => owner.with_checkout(self.project.as_str()),
            false => owner,
        };
        let tcp = match (self.tcp_port, self.tcp_target.as_deref()) {
            (Some(port), Some(target)) if port > 0 && !target.trim().is_empty() => {
                Some(barge_gateway::TcpAlias {
                    bind: match alias_bind {
                        AliasBind::Native => {
                            SocketAddrV4::new(self.dns_ip.unwrap_or(Ipv4Addr::LOCALHOST), port)
                        }
                        AliasBind::Ephemeral => SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
                    },
                    target: target.to_owned(),
                })
            }
            _ => None,
        };
        let upstream = self
            .target
            .as_deref()
            .filter(|target| !target.trim().is_empty());
        match (upstream, tcp) {
            (Some(upstream), tcp) => {
                let mut route = barge_gateway::Route::new(self.domain.as_str(), upstream, owner);
                route.tls = self.tls;
                route.tcp = tcp;
                Ok(Some(route))
            }
            (None, Some(tcp)) => Ok(Some(barge_gateway::Route::tcp_only(
                self.domain.as_str(),
                tcp,
                owner,
            ))),
            (None, None) => Ok(None),
        }
    }
}

/// Whether the checkout that recorded a route is gone from disk.
///
/// Only a missing path whose parent still exists is gone. An unmounted volume
/// looks exactly like a deleted checkout, so its routes are kept: re-registering
/// a route that is really dead costs a domain, while dropping a live one leaves
/// a running stack unroutable after its remount.
pub(crate) fn checkout_is_gone(project: &str) -> bool {
    let path = Path::new(project);
    matches!(path.try_exists(), Ok(false)) && path.parent().is_some_and(Path::is_dir)
}

/// Every desired route, read without creating or changing anything.
///
/// An absent `machine.db`, an absent row or a row with no state is no routes,
/// not an error: it is the ordinary first run of a machine that never used a
/// gateway.
pub(crate) fn load_desired_routes(home: &Path) -> Result<Vec<DesiredRoute>, GatewayClientError> {
    load_desired_routes_with_budget(home, OBSERVE_BUDGET)
}

pub(crate) fn load_desired_routes_with_budget(
    home: &Path,
    budget: Duration,
) -> Result<Vec<DesiredRoute>, GatewayClientError> {
    // Route withdrawal reads the durable record even after a workload signal.
    let cx = uncancelled_observe_context(budget);
    // A home that does not exist cannot hold a record; do not create it to find
    // out.
    if matches!(
        std::fs::symlink_metadata(home),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    ) {
        return Ok(Vec::new());
    }
    let root = match StateRoot::runtime_machine_observe(&cx, home) {
        Observed::Verified(root, _) => root,
        Observed::Absent(_) => return Ok(Vec::new()),
        Observed::Unknown(reason) => return Err(GatewayClientError::observation(reason)),
    };
    let reader = match Store::read(&cx, &root) {
        Observed::Verified(reader, _) => reader,
        Observed::Absent(_) => return Ok(Vec::new()),
        Observed::Unknown(reason) => return Err(GatewayClientError::observation(reason)),
    };
    let record = match reader.resource(&owner()) {
        Observed::Verified(record, _) => record,
        Observed::Absent(_) => return Ok(Vec::new()),
        Observed::Unknown(reason) => return Err(GatewayClientError::observation(reason)),
    };
    let Some(state) = record.state else {
        return Ok(Vec::new());
    };
    let snapshot: Value = serde_json::from_str(&state).map_err(GatewayClientError::observation)?;
    let snapshot = decode_snapshot(snapshot)?;
    decode_routes(route_table(&snapshot))
}

fn decode_routes(
    table: Option<&Map<String, Value>>,
) -> Result<Vec<DesiredRoute>, GatewayClientError> {
    let mut routes = Vec::new();
    for (domain, entry) in table.into_iter().flatten() {
        let route: DesiredRoute = serde_json::from_value(entry.clone()).map_err(|error| {
            GatewayClientError::observation(format!("route `{domain}`: {error}"))
        })?;
        routes.push(route);
    }
    routes.sort_by(|left, right| left.domain.cmp(&right.domain));
    Ok(routes)
}

#[cfg(test)]
pub(crate) fn upsert_desired_routes(
    home: &Path,
    routes: &[DesiredRoute],
) -> Result<(), GatewayClientError> {
    edit_desired_routes(home, |record| record.apply(routes, &[]))
}

#[cfg(test)]
pub(crate) fn remove_desired_routes(
    home: &Path,
    domains: &[String],
) -> Result<(), GatewayClientError> {
    edit_desired_routes(home, |record| record.apply(&[], domains))
}

/// Hold the machine-facts gate across ownership checks, allocation, and the
/// control request. An older supervisor cannot unregister a newer generation.
pub(super) fn edit_desired_routes<T>(
    home: &Path,
    edit: impl FnOnce(&mut RouteRecord<'_>) -> Result<T, GatewayClientError>,
) -> Result<T, GatewayClientError> {
    let cx = bounded_effect_context(WRITE_BUDGET);
    let cleanup = cleanup_context(WRITE_BUDGET);
    edit_route_record(home, &cx, &cleanup, edit)
}

/// A stopped workload still owns routes until its bounded cleanup removes them.
pub(super) fn withdraw_desired_routes<T>(
    home: &Path,
    edit: impl FnOnce(&mut RouteRecord<'_>) -> Result<T, GatewayClientError>,
) -> Result<T, GatewayClientError> {
    let cleanup = cleanup_context(WRITE_BUDGET);
    let cx = cleanup
        .operation()
        .effects()
        .expect("mutating route cleanup");
    edit_route_record(home, &cx, &cleanup, edit)
}

fn edit_route_record<T>(
    home: &Path,
    cx: &EffectContext,
    cleanup: &CleanupContext,
    edit: impl FnOnce(&mut RouteRecord<'_>) -> Result<T, GatewayClientError>,
) -> Result<T, GatewayClientError> {
    let root = StateRoot::runtime_machine_effects(cx, home)
        .map_err(|error| GatewayClientError::new("prepare the machine gateway state", error))?;
    let mut adapter = RouteRecordAdapter;
    let mut facts = MachineFacts::begin(
        cx,
        &root,
        FactOptions {
            owner: owner(),
            wait: Wait::Until(Instant::now() + WRITE_GATE_WAIT),
            next: next(),
        },
        cleanup,
        &mut adapter,
    )
    .map_err(|error| GatewayClientError::new("lock the machine gateway route record", error))?;
    let snapshot = match facts.state().map_err(GatewayClientError::observation)? {
        Some(value) => decode_snapshot(value)?,
        None => empty_snapshot(),
    };
    edit(&mut RouteRecord {
        facts: &mut facts,
        snapshot,
    })
}

pub(super) struct RouteRecord<'a> {
    facts: &'a mut MachineFacts,
    snapshot: Value,
}

impl RouteRecord<'_> {
    pub(super) fn routes(&self) -> Result<Vec<DesiredRoute>, GatewayClientError> {
        decode_routes(route_table(&self.snapshot))
    }

    pub(super) fn apply(
        &mut self,
        upserts: &[DesiredRoute],
        removals: &[String],
    ) -> Result<(), GatewayClientError> {
        if upserts.is_empty() && removals.is_empty() {
            return Ok(());
        }
        let mut snapshot = self.snapshot.clone();
        let table = route_table_mut(&mut snapshot)?;
        let domains = removals
            .iter()
            .map(|domain| normalized_name(domain))
            .collect::<BTreeSet<_>>();
        table.retain(|domain, _| !domains.contains(&normalized_name(domain)));
        for route in upserts {
            let domain = normalized_name(&route.domain);
            let entry = serde_json::to_value(route).map_err(|error| {
                GatewayClientError::new("encode a machine gateway route", error)
            })?;
            table.retain(|key, _| key == &domain || normalized_name(key) != domain);
            table.insert(domain, entry);
        }
        if snapshot == self.snapshot {
            return Ok(());
        }
        let generation = self.facts.next_generation().map_err(|error| {
            GatewayClientError::new("advance the machine gateway route record", error)
        })?;
        snapshot["revision"] = json!(generation.get());
        let claims = endpoint_claims(&snapshot)?;
        self.facts
            .publish_retained(generation, &claims, &snapshot, Duration::ZERO)
            .map_err(|error| {
                GatewayClientError::new("publish the machine gateway route record", error)
            })?;
        self.snapshot = snapshot;
        Ok(())
    }
}

/// The shared row's identity: one machine-facts store, keyed `gateway-endpoints`.
fn owner() -> ResourceId {
    ResourceId::store(Scope::Machine, ROW).expect("fixed store identity")
}

/// The recovery invocation recorded beside a route-record write.
fn next() -> Invocation {
    let argv = vec![
        std::ffi::OsString::from("gateway"),
        std::ffi::OsString::from("up"),
    ];
    Invocation::validated(argv.clone(), |args| args == argv.as_slice())
        .expect("fixed recovery invocation")
}

/// A route record owns no external effects, so a predecessor's effect is never
/// guessed at: an unknown effect refuses the write instead of settling by
/// assumption.
#[derive(Debug)]
struct RouteRecordAdapter;

impl SettlementAdapter for RouteRecordAdapter {
    fn observe(&mut self, _: &Effect, _: &CleanupContext) -> Observed<Fence> {
        Observed::Unknown(UnknownReason::Inconsistent(
            "unknown gateway route effect".into(),
        ))
    }

    fn release(&mut self, _: &Effect, _: &CleanupContext) -> Observed<()> {
        Observed::Unknown(UnknownReason::Inconsistent(
            "unknown gateway route effect".into(),
        ))
    }

    fn reconcile(&mut self, _: &Effect, _: &CleanupContext) -> Observed<Reconciled> {
        Observed::Unknown(UnknownReason::Inconsistent(
            "unknown gateway route effect".into(),
        ))
    }
}

/// The empty record a first write publishes: the same shape the endpoint store
/// writes, including the retired maps a pinned reader still requires.
fn empty_snapshot() -> Value {
    json!({
        "schema": SCHEMA,
        "revision": 0,
        "documents": {"routes": {"routes": {}}},
        "imported_sha256": {},
        "domains": {},
        "quarantined": {},
    })
}

/// Refuse a record this build cannot read; its schema is the whole contract.
fn decode_snapshot(value: Value) -> Result<Value, GatewayClientError> {
    let invalid = |detail: String| GatewayClientError::observation(detail);
    let Some(snapshot) = value.as_object() else {
        return Err(invalid(
            "the endpoint store record is not an object".to_owned(),
        ));
    };
    match snapshot.get("schema").and_then(Value::as_u64) {
        Some(SCHEMA) => Ok(value),
        Some(other) => Err(invalid(format!(
            "unsupported endpoint store schema {other}; update Effigy"
        ))),
        None => Err(invalid(
            "the endpoint store record has no schema".to_owned(),
        )),
    }
}

/// The route table of a stored record, when it has a readable one.
fn route_table(snapshot: &Value) -> Option<&Map<String, Value>> {
    snapshot
        .get("documents")?
        .get(ROUTE_DOCUMENT)?
        .get(ROUTE_TABLE)?
        .as_object()
}

/// The route table of a stored record, created when a write needs it.
fn route_table_mut(snapshot: &mut Value) -> Result<&mut Map<String, Value>, GatewayClientError> {
    let Some(snapshot) = snapshot.as_object_mut() else {
        return Err(GatewayClientError::new(
            "write the machine gateway route record",
            "the endpoint store record is not an object",
        ));
    };
    let documents = snapshot.entry("documents").or_insert_with(|| json!({}));
    let Some(documents) = documents.as_object_mut() else {
        return Err(GatewayClientError::new(
            "write the machine gateway route record",
            "the endpoint store documents are not an object",
        ));
    };
    let document = documents.entry(ROUTE_DOCUMENT).or_insert_with(|| json!({}));
    let Some(document) = document.as_object_mut() else {
        return Err(GatewayClientError::new(
            "write the machine gateway route record",
            "the endpoint store route document is not an object",
        ));
    };
    let table = document.entry(ROUTE_TABLE).or_insert_with(|| json!({}));
    let Some(table) = table.as_object_mut() else {
        return Err(GatewayClientError::new(
            "write the machine gateway route record",
            "the endpoint store route table is not an object",
        ));
    };
    Ok(table)
}

/// The endpoint claims the route table publishes beside itself.
///
/// The kernel's machine-facts publication replaces the claims its owner holds,
/// so a write of the shared row must publish the same set the endpoint store
/// would: one claim per domain, plus one per loopback DNS address a route
/// answers with other than `127.0.0.1`. A row this build cannot describe
/// degrades only its own claim.
fn endpoint_claims(snapshot: &Value) -> Result<Vec<(ResourceId, Value)>, GatewayClientError> {
    let table = route_table(snapshot).ok_or_else(|| {
        GatewayClientError::new(
            "publish the machine gateway route record",
            "the endpoint store record has no route table",
        )
    })?;
    let mut claims: BTreeMap<String, (ResourceId, Value)> = BTreeMap::new();
    let mut listeners: BTreeMap<(Ipv4Addr, u16), String> = BTreeMap::new();
    for (key, entry) in table {
        let route: DesiredRoute = match serde_json::from_value(entry.clone()) {
            Ok(route) => route,
            Err(_) => {
                skip_row(key, "it is not readable as a route");
                continue;
            }
        };
        if normalized_name(key) != normalized_name(&route.domain) {
            skip_row(&route.domain, "its key does not match its domain");
            continue;
        }
        let Some(name) = add_claim(
            &mut claims,
            EndpointKind::Domain,
            &route.domain,
            &route.project,
            &route.domain,
        ) else {
            continue;
        };
        let details = &mut claims
            .get_mut(&name)
            .expect("the domain claim was just inserted")
            .1;
        details["route"] = entry.clone();
        if let Some(port) = route.tcp_port {
            let target = route.tcp_target.clone().filter(|value| !value.is_empty());
            let Some(target) = target else {
                skip_row(
                    &route.domain,
                    "its TCP alias has no upstream target, so the alias claims nothing",
                );
                continue;
            };
            if port == 0 {
                skip_row(&route.domain, "its TCP alias port is zero");
                continue;
            }
            let endpoint = (route.dns_ip.unwrap_or(Ipv4Addr::LOCALHOST), port);
            if listeners
                .insert(endpoint, target.clone())
                .is_some_and(|previous| previous != target)
            {
                skip_row(
                    &route.domain,
                    "its TCP alias tuple has a conflicting upstream",
                );
                continue;
            }
        }
        if let Some(ip) = route
            .dns_ip
            .filter(|ip| ip.is_loopback() && *ip != Ipv4Addr::LOCALHOST)
        {
            let _ = add_claim(
                &mut claims,
                EndpointKind::Address,
                &ip.to_string(),
                &route.project,
                &route.domain,
            );
        }
    }
    Ok(claims.into_values().collect())
}

/// Add or extend one endpoint claim, or report why this row cannot hold it.
fn add_claim(
    claims: &mut BTreeMap<String, (ResourceId, Value)>,
    kind: EndpointKind,
    key: &str,
    owner: &str,
    member: &str,
) -> Option<String> {
    let resource = match ResourceId::endpoint(kind, key) {
        Ok(resource) => resource,
        Err(_) => {
            skip_row(key, "it is not a valid endpoint identity");
            return None;
        }
    };
    let name = resource.name().to_string();
    if let Some((_, details)) = claims.get_mut(&name) {
        if details["owner"].as_str() != Some(owner) || kind == EndpointKind::Domain {
            skip_row(
                key,
                "the route table holds one owner for it and another row claims it",
            );
            return None;
        }
        let Some(members) = details["members"].as_array_mut() else {
            skip_row(key, "its claim members are not readable");
            return None;
        };
        members.push(Value::String(member.into()));
        members.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
        members.dedup();
    } else {
        let kind = match kind {
            EndpointKind::Address => "address",
            EndpointKind::Domain => "domain",
            EndpointKind::Port => "port",
        };
        claims.insert(
            name.clone(),
            (
                resource,
                json!({"owner": owner, "members": [member], "kind": kind, "key": key}),
            ),
        );
    }
    Some(name)
}

/// One row this table cannot describe degrades only its own claim, never the
/// machine-wide write every checkout shares.
fn skip_row(key: &str, reason: &str) {
    eprintln!("[warn] gateway endpoint row `{key}` skipped: {reason}");
}

/// Metadata preserved in the route record for a managed host listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ManagedListenerRouteOwner {
    pub(crate) owner: String,
    pub(crate) runtime_generation: String,
    pub(crate) generation: String,
    pub(crate) address: String,
    pub(crate) route_tls: bool,
}

impl ManagedListenerRouteOwner {
    pub(crate) fn answers(&self) -> bool {
        self.address.parse::<SocketAddr>().is_ok_and(|address| {
            TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok()
        })
    }
}

impl DesiredRoute {
    pub(crate) fn http(domain: &str, target: &str, project: &str, source: &str) -> Self {
        Self {
            target: Some(target.to_owned()),
            ..Self::new(domain, project, source)
        }
    }

    pub(crate) fn new(domain: &str, project: &str, source: &str) -> Self {
        Self {
            domain: domain.to_owned(),
            target: None,
            dns_ip: None,
            tcp_port: None,
            tcp_target: None,
            source: source.to_owned(),
            project: project.to_owned(),
            managed_listener: None,
            tls: false,
            registered: time::OffsetDateTime::now_utc()
                .format(&time::format_description::well_known::Rfc3339)
                .expect("current time is RFC 3339"),
            extra: BTreeMap::new(),
        }
    }

    pub(crate) fn listener_owner(&self) -> Option<ManagedListenerRouteOwner> {
        serde_json::from_value(self.managed_listener.clone()?).ok()
    }
}

pub(crate) fn lookup_route<'a>(
    routes: &'a [DesiredRoute],
    domain: &str,
) -> Option<&'a DesiredRoute> {
    let name = normalized_name(domain);
    routes
        .iter()
        .find(|route| normalized_name(&route.domain) == name)
}

pub(crate) const TARGET_PROBE_TIMEOUT: Duration = Duration::from_millis(200);

/// A competing owner is dead only if its checkout disappeared or its numeric
/// upstream definitively refused a connection.
pub(crate) fn dead_claim(
    route: &DesiredRoute,
    deadline: Instant,
) -> Result<bool, GatewayClientError> {
    if checkout_is_gone(&route.project) {
        return Ok(true);
    }
    let Some(target) = route.target.as_deref().or(route.tcp_target.as_deref()) else {
        return Ok(false);
    };
    let unknown = |reason| {
        GatewayClientError::observation(format!(
        "cannot determine whether gateway domain `{}` owned by checkout `{}` is closed: {reason}; check target `{target}` (use a numeric socket address), then retry, or run `effigy container down` in that checkout",
        route.domain, route.project
    ))
    };
    let address = target
        .parse::<SocketAddr>()
        .ok()
        .filter(|address| address.port() != 0)
        .ok_or_else(|| {
            unknown("target is not a numeric socket address with a nonzero port".to_owned())
        })?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(unknown("route observation deadline expired".to_owned()));
    }
    match TcpStream::connect_timeout(&address, remaining) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => Ok(true),
        Err(error) => Err(unknown(error.to_string())),
    }
}

fn pool() -> impl Iterator<Item = Ipv4Addr> {
    (1..=250).map(|octet| Ipv4Addr::new(127, 1, 0, octet))
}

pub(crate) fn addresses_in_use(routes: &[DesiredRoute]) -> BTreeSet<Ipv4Addr> {
    let mut in_use = BTreeSet::new();
    for route in routes {
        in_use.extend(route.dns_ip);
        for target in [&route.target, &route.tcp_target].into_iter().flatten() {
            if let Ok(SocketAddr::V4(address)) = target.parse::<SocketAddr>() {
                in_use.insert(*address.ip());
            }
        }
    }
    in_use
}

pub(crate) fn checkout_addresses(routes: &[DesiredRoute], checkout: &str) -> BTreeSet<Ipv4Addr> {
    routes
        .iter()
        .filter(|route| route.project == checkout)
        .filter_map(|route| route.dns_ip)
        .filter(|ip| pool().any(|candidate| candidate == *ip))
        .collect()
}

pub(crate) fn checkout_address(routes: &[DesiredRoute], checkout: &str) -> Option<Ipv4Addr> {
    checkout_addresses(routes, checkout).into_iter().next()
}

pub(crate) fn claim_address(
    routes: &[DesiredRoute],
    checkout: &str,
) -> Result<Ipv4Addr, GatewayClientError> {
    checkout_address(routes, checkout).map_or_else(|| unused_address(&addresses_in_use(routes)), Ok)
}

pub(crate) fn unused_address(used: &BTreeSet<Ipv4Addr>) -> Result<Ipv4Addr, GatewayClientError> {
    pool().find(|ip| !used.contains(ip)).ok_or_else(|| {
        GatewayClientError::new(
            "allocate a gateway TCP alias address",
            "no free loopback address in 127.1.0.1–127.1.0.250",
        )
    })
}

pub(crate) fn tcp_bind_conflicts(
    routes: &[DesiredRoute],
) -> BTreeMap<(Ipv4Addr, u16), Vec<&DesiredRoute>> {
    let mut grouped = BTreeMap::<_, Vec<_>>::new();
    for route in routes {
        if let (Some(port), Some(_)) = (route.tcp_port, route.tcp_target.as_deref()) {
            grouped
                .entry((route.dns_ip.unwrap_or(Ipv4Addr::LOCALHOST), port))
                .or_default()
                .push(route);
        }
    }
    grouped.retain(|_, routes| {
        routes
            .iter()
            .any(|route| route.tcp_target != routes[0].tcp_target)
    });
    grouped
}

pub(crate) fn unbound_tcp_aliases(
    routes: &[DesiredRoute],
) -> impl Iterator<Item = (&DesiredRoute, u16)> {
    routes.iter().filter_map(|route| {
        let port = route.tcp_port?;
        (port == 0
            || !route.tcp_target.as_deref().is_some_and(|target| {
                target
                    .parse::<SocketAddr>()
                    .is_ok_and(|address| address.port() != 0)
            }))
        .then_some((route, port))
    })
}
