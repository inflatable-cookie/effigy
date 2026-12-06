//! Effigy's desired gateway routes, kept where both tools read them.
//!
//! The record lives in the shared machine-facts row `gateway-endpoints` inside
//! `<home>/.effigy/state/machine.db`: a `schema: 1` snapshot whose
//! `documents.routes.routes` map is keyed by domain. That is the same record
//! `crates/effigy-gateway` publishes today, so routes a running older build
//! wrote are read losslessly here, and a route table this module writes stays
//! readable there.
//!
//! This module deliberately depends on `effigy-kernel` only. The route record
//! outlives the crate that used to own the endpoint store, and the adapter in
//! [`super`] must not pull that crate in.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::Path;
use std::time::{Duration, Instant};

use effigy_kernel::ctx::CleanupContext;
use effigy_kernel::gate::Wait;
use effigy_kernel::id::{EndpointKind, ResourceId, Scope};
use effigy_kernel::observe::{Observed, UnknownReason};
use effigy_kernel::outcome::Invocation;
use effigy_kernel::root::StateRoot;
use effigy_kernel::run::{
    Effect, FactOptions, Fence, MachineFacts, Reconciled, SettlementAdapter,
};
use effigy_kernel::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::{GatewayClientError, EFFIGY_TOOL};
use crate::runner::task_engine::{bounded_effect_context, cleanup_context, observe_context};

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

impl DesiredRoute {
    /// The route as Barge's host describes it, or `None` when this record
    /// cannot be expressed there.
    ///
    /// `None` is the honest answer for a legacy row with no upstream and no TCP
    /// alias, or one recorded without a checkout: nothing can be registered for
    /// it, and inventing a target would publish a route nobody asked for.
    pub(crate) fn to_barge_route(
        &self,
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
                    bind: SocketAddrV4::new(self.dns_ip.unwrap_or(Ipv4Addr::LOCALHOST), port),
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
    let cx = observe_context(OBSERVE_BUDGET);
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
        Observed::Unknown(reason) => {
            return Err(GatewayClientError::new(
                "read the machine gateway route record",
                format!("{reason:?}"),
            ))
        }
    };
    let reader = match Store::read(&cx, &root) {
        Observed::Verified(reader, _) => reader,
        Observed::Absent(_) => return Ok(Vec::new()),
        Observed::Unknown(reason) => {
            return Err(GatewayClientError::new(
                "read the machine gateway route record",
                format!("{reason:?}"),
            ))
        }
    };
    let record = match reader.resource(&owner()) {
        Observed::Verified(record, _) => record,
        Observed::Absent(_) => return Ok(Vec::new()),
        Observed::Unknown(reason) => {
            return Err(GatewayClientError::new(
                "read the machine gateway route record",
                format!("{reason:?}"),
            ))
        }
    };
    let Some(state) = record.state else {
        return Ok(Vec::new());
    };
    let snapshot: Value = serde_json::from_str(&state).map_err(|error| {
        GatewayClientError::new("read the machine gateway route record", error)
    })?;
    let snapshot = decode_snapshot(snapshot)?;
    let table = route_table(&snapshot)?;
    let mut routes = Vec::with_capacity(table.len());
    for (domain, entry) in table {
        let route: DesiredRoute = serde_json::from_value(entry.clone()).map_err(|error| {
            GatewayClientError::new(
                "read the machine gateway route record",
                format!("route `{domain}`: {error}"),
            )
        })?;
        routes.push(route);
    }
    routes.sort_by(|left, right| left.domain.cmp(&right.domain));
    Ok(routes)
}

/// Insert or replace these routes in the record, leaving every other route —
/// and every other field of the record — as it was.
pub(crate) fn upsert_desired_routes(
    home: &Path,
    routes: &[DesiredRoute],
) -> Result<(), GatewayClientError> {
    let entries = routes
        .iter()
        .map(|route| {
            Ok((
                route.domain.clone(),
                serde_json::to_value(route).map_err(|error| {
                    GatewayClientError::new("encode a machine gateway route", error)
                })?,
            ))
        })
        .collect::<Result<Vec<_>, GatewayClientError>>()?;
    write_routes(home, |table| {
        for (domain, entry) in entries {
            table.insert(domain, entry);
        }
    })
}

/// Remove these domains from the record, leaving every other route in place.
pub(crate) fn remove_desired_routes(
    home: &Path,
    domains: &[String],
) -> Result<(), GatewayClientError> {
    let domains = domains
        .iter()
        .map(|domain| domain.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    write_routes(home, |table| {
        table.retain(|domain, _| !domains.contains(&domain.to_ascii_lowercase()));
    })
}

/// One atomic edit of the route table, published with its endpoint claims.
fn write_routes(
    home: &Path,
    edit: impl FnOnce(&mut Map<String, Value>),
) -> Result<(), GatewayClientError> {
    let cx = bounded_effect_context(WRITE_BUDGET);
    let cleanup = cleanup_context(WRITE_BUDGET);
    let root = StateRoot::runtime_machine_effects(&cx, home).map_err(|error| {
        GatewayClientError::new("prepare the machine gateway state", error)
    })?;
    let mut adapter = RouteRecordAdapter;
    let mut facts = MachineFacts::begin(
        &cx,
        &root,
        FactOptions {
            owner: owner(),
            wait: Wait::Until(Instant::now() + WRITE_GATE_WAIT),
            next: next(),
        },
        &cleanup,
        &mut adapter,
    )
    .map_err(|error| GatewayClientError::new("lock the machine gateway route record", error))?;
    let mut snapshot = match facts.state().map_err(|error| {
        GatewayClientError::new("read the machine gateway route record", error)
    })? {
        Some(value) => decode_snapshot(value)?,
        None => empty_snapshot(),
    };
    let before = snapshot.clone();
    {
        let table = route_table_mut(&mut snapshot)?;
        edit(table);
    }
    if snapshot == before {
        return Ok(());
    }
    let generation = facts.next_generation().map_err(|error| {
        GatewayClientError::new("advance the machine gateway route record", error)
    })?;
    snapshot["revision"] = json!(generation.get());
    let claims = endpoint_claims(&snapshot)?;
    facts
        .publish_retained(generation, &claims, &snapshot, Duration::ZERO)
        .map_err(|error| {
            GatewayClientError::new("publish the machine gateway route record", error)
        })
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
        "documents": {ROUTE_DOCUMENT: {ROUTE_TABLE: {}}},
        "imported_sha256": {},
        "domains": {},
        "quarantined": {},
    })
}

/// Validate a stored record and give it the documents a write needs.
fn decode_snapshot(value: Value) -> Result<Value, GatewayClientError> {
    let unsupported = |detail: &str| {
        GatewayClientError::new("read the machine gateway route record", detail.to_owned())
    };
    let Some(snapshot) = value.as_object() else {
        return Err(unsupported("the endpoint store record is not an object"));
    };
    match snapshot.get("schema").and_then(Value::as_u64) {
        Some(SCHEMA) => {}
        Some(other) => {
            return Err(unsupported(&format!(
                "unsupported endpoint store schema {other}; update Effigy"
            )))
        }
        None => return Err(unsupported("the endpoint store record has no schema")),
    }
    let mut value = value;
    let routes = route_table_mut(&mut value)?;
    let _ = routes;
    Ok(value)
}

/// The route table of a stored record, read only.
fn route_table(snapshot: &Value) -> Result<&Map<String, Value>, GatewayClientError> {
    snapshot
        .get("documents")
        .and_then(|documents| documents.get(ROUTE_DOCUMENT))
        .and_then(|document| document.get(ROUTE_TABLE))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            GatewayClientError::new(
                "read the machine gateway route record",
                "the endpoint store record has no route table",
            )
        })
}

/// The route table of a stored record, created when a write needs it.
fn route_table_mut(snapshot: &mut Value) -> Result<&mut Map<String, Value>, GatewayClientError> {
    let Some(snapshot) = snapshot.as_object_mut() else {
        return Err(GatewayClientError::new(
            "write the machine gateway route record",
            "the endpoint store record is not an object",
        ));
    };
    let documents = snapshot
        .entry("documents")
        .or_insert_with(|| json!({}));
    let Some(documents) = documents.as_object_mut() else {
        return Err(GatewayClientError::new(
            "write the machine gateway route record",
            "the endpoint store documents are not an object",
        ));
    };
    let document = documents
        .entry(ROUTE_DOCUMENT)
        .or_insert_with(|| json!({}));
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
/// would: one claim per domain, plus one per non-loopback DNS address a route
/// answers with. A row this build cannot describe degrades only its own claim.
fn endpoint_claims(snapshot: &Value) -> Result<Vec<(ResourceId, Value)>, GatewayClientError> {
    let mut claims: BTreeMap<String, (ResourceId, Value)> = BTreeMap::new();
    let mut listeners: BTreeMap<(Ipv4Addr, u16), String> = BTreeMap::new();
    for (key, entry) in route_table(snapshot)? {
        let route: DesiredRoute = match serde_json::from_value(entry.clone()) {
            Ok(route) => route,
            Err(_) => {
                skip_row(key, "it is not readable as a route");
                continue;
            }
        };
        if !key.eq_ignore_ascii_case(&route.domain) {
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
