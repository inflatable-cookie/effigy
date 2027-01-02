//! Environment membership inside the checkout's gateway claims.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;

use serde::{Deserialize, Serialize};

use super::{declared_routes, RegisteredGatewayRoute};
use crate::runner::gateway_client::{
    desired::{addresses_in_use, checkout_addresses, lookup_route, unused_address, DesiredRoute},
    normalized_name, GatewayClientError, RouteChanges,
};
use effigy_containers::EffectiveContainerPolicy;

const OWNERSHIP_FIELD: &str = "container_ownership";

/// The checkout is still the gateway's owner. Only routes backed by the same
/// shared-service project can carry multiple environment memberships.
#[derive(Serialize, Deserialize)]
struct ContainerOwnership {
    environments: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared_project: Option<String>,
}

impl ContainerOwnership {
    fn read(route: &DesiredRoute, checkout: &str) -> Option<Self> {
        if route.project != checkout
            || route.source != "container"
            || route.managed_listener.is_some()
        {
            return None;
        }
        serde_json::from_value(route.extra.get(OWNERSHIP_FIELD)?.clone()).ok()
    }

    fn write(&self, route: &mut DesiredRoute) {
        route.extra.insert(
            OWNERSHIP_FIELD.to_owned(),
            serde_json::to_value(self).expect("container ownership is JSON"),
        );
    }
}

pub(super) fn owns(route: &DesiredRoute, checkout: &str, environment: &str) -> bool {
    ContainerOwnership::read(route, checkout)
        .is_some_and(|ownership| ownership.environments.contains(environment))
}

pub(super) fn release(
    route: &DesiredRoute,
    checkout: &str,
    environment: &str,
) -> Option<DesiredRoute> {
    let mut ownership = ContainerOwnership::read(route, checkout)?;
    ownership.environments.remove(environment);
    if ownership.environments.is_empty() {
        return None;
    }
    let mut retained = route.clone();
    ownership.write(&mut retained);
    Some(retained)
}

pub(super) fn plan(
    table: &[DesiredRoute],
    checkout: &str,
    policy: &EffectiveContainerPolicy,
    routes: &mut [RegisteredGatewayRoute],
) -> Result<RouteChanges, GatewayClientError> {
    let mut changes = RouteChanges::default();
    let wanted: BTreeSet<_> = routes
        .iter()
        .map(|route| normalized_name(&route.domain))
        .collect();
    for route in table.iter().filter(|route| {
        owns(route, checkout, &policy.name) && !wanted.contains(&normalized_name(&route.domain))
    }) {
        if let Some(retained) = release(route, checkout, &policy.name) {
            changes.retain.push(retained);
        } else {
            changes.withdraw.push(route.domain.clone());
        }
    }

    let mut replaced = wanted;
    replaced.extend(
        changes
            .withdraw
            .iter()
            .map(|domain| normalized_name(domain)),
    );
    assign_alias_addresses(table, checkout, &replaced, routes)?;

    let shared_projects: BTreeMap<_, _> = declared_routes(policy)
        .into_iter()
        .filter_map(|claim| {
            Some((
                normalized_name(&claim.domain),
                claim.shared_project()?.to_owned(),
            ))
        })
        .collect();
    for route in routes {
        let name = normalized_name(&route.domain);
        let previous = lookup_route(table, &name);
        let shared_project = shared_projects.get(&name).cloned();
        let mut ownership = previous
            .and_then(|route| ContainerOwnership::read(route, checkout))
            .filter(|old| shared_project.is_some() && old.shared_project == shared_project)
            .unwrap_or(ContainerOwnership {
                environments: BTreeSet::new(),
                shared_project,
            });
        ownership.environments.insert(policy.name.clone());
        let mut desired = DesiredRoute {
            target: route.target.clone(),
            dns_ip: route.dns_ip,
            tcp_port: route.tcp_port,
            tcp_target: route.tcp_target.clone(),
            tls: route.tls,
            ..DesiredRoute::new(&route.domain, checkout, "container")
        };
        ownership.write(&mut desired);
        changes.publish.push(desired);
    }
    Ok(changes)
}

/// Reuse each surviving alias's address first. Siblings can share the same
/// checkout address until the same port needs to reach a different upstream.
fn assign_alias_addresses(
    table: &[DesiredRoute],
    checkout: &str,
    replaced: &BTreeSet<String>,
    routes: &mut [RegisteredGatewayRoute],
) -> Result<(), GatewayClientError> {
    if !routes.iter().any(|route| route.dns_ip.is_some()) {
        return Ok(());
    }

    let mut requested = BTreeMap::new();
    for route in routes.iter() {
        if let (Some(port), Some(target)) = (route.tcp_port, route.tcp_target.as_deref()) {
            if let Some((other_domain, other_target)) =
                requested.insert(port, (&route.domain, target))
            {
                if other_target != target {
                    return Err(GatewayClientError::new(
                        "validate gateway TCP aliases",
                        format!("gateway TCP alias port {port} is ambiguous: `{other_domain}` targets `{other_target}` but `{}` targets `{target}`; raw TCP listeners cannot dispatch by hostname", route.domain),
                    ));
                }
            }
        }
    }

    let mut checkout_ips = checkout_addresses(table, checkout);
    checkout_ips.retain(|ip| {
        !table
            .iter()
            .any(|route| route.project != checkout && route.dns_ip == Some(*ip))
    });
    let mut used = addresses_in_use(table);
    let mut bindings = BTreeMap::<_, BTreeSet<_>>::new();
    for route in table
        .iter()
        .filter(|route| !replaced.contains(&normalized_name(&route.domain)))
    {
        if let (Some(port), Some(target)) = (route.tcp_port, route.tcp_target.as_deref()) {
            let ip = route.dns_ip.unwrap_or(Ipv4Addr::LOCALHOST);
            bindings.entry((ip, port)).or_default().insert(target);
        }
    }
    for route in routes.iter_mut().filter(|route| route.dns_ip.is_some()) {
        let previous = lookup_route(table, &route.domain)
            .filter(|old| old.project == checkout)
            .and_then(|old| old.dns_ip)
            .filter(|ip| checkout_ips.contains(ip));
        let address = previous
            .into_iter()
            .chain(checkout_ips.iter().copied())
            .find(|ip| {
                route
                    .tcp_port
                    .and_then(|port| bindings.get(&(*ip, port)))
                    .is_none_or(|targets| {
                        targets
                            .iter()
                            .all(|target| Some(*target) == route.tcp_target.as_deref())
                    })
            })
            .map_or_else(|| unused_address(&used), Ok)?;
        route.dns_ip = Some(address);
        checkout_ips.insert(address);
        used.insert(address);
    }
    Ok(())
}

#[cfg(test)]
pub(in crate::runner::container_command) fn mark_owned(
    mut route: DesiredRoute,
    environment: &str,
) -> DesiredRoute {
    ContainerOwnership {
        environments: BTreeSet::from([environment.to_owned()]),
        shared_project: None,
    }
    .write(&mut route);
    route
}
