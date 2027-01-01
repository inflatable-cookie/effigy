mod ownership;
#[cfg(test)]
pub(super) use ownership::mark_owned;

use super::support::exec_error_means_runtime_not_running;
use effigy_containers::exec::ContainerLifecycle;
#[cfg(test)]
use effigy_containers::exec::PublishedPort;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use crate::runner::error::RunnerError;
use crate::runner::gateway_client::{
    change_routes_sync,
    desired::{
        checkout_address, claim_address, dead_claim, load_desired_routes, lookup_route,
        DesiredRoute, TARGET_PROBE_TIMEOUT,
    },
    foreign_route, list_routes_sync, normalized_name,
    paths::{active_home, active_paths},
    withdraw_routes_sync_retaining, withdraw_routes_verified_sync_retaining, LiveWithdrawalStatus,
};
use crate::runner::gateway_command::gateway_up_for_managed_task;
use effigy_containers::exec::{
    colima_advice_mode, colima_profile_recovery_advice,
    list_compose_containers_for_policy_including_stopped_with_timeout,
    list_running_compose_containers_for_policy,
    list_running_compose_containers_for_policy_with_deadline, run_compose_up_with_env_owner,
    ComposeUpRequest, RetainedComposeOwner, RunningComposeContainer,
};
use effigy_containers::{EffectiveContainerPolicy, EffectiveDnsRoute};
use effigy_ui::steps::ContainerPhase;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const GATEWAY_SERVICE_PORT_READY_TIMEOUT: Duration = Duration::from_secs(60);
const GATEWAY_SERVICE_PORT_POLL_INTERVAL: Duration = Duration::from_millis(500);
const GATEWAY_EXIT_DIAGNOSTIC_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_EPHEMERAL_PORT_REALLOCATION_ATTEMPTS: usize = 3;
fn gateway_runtime_target_error(detail: impl Into<String>) -> RunnerError {
    RunnerError::gateway_runtime_target("validation", detail)
}

fn gateway_loopback_error(phase: &'static str, detail: impl Into<String>) -> RunnerError {
    RunnerError::gateway_loopback(phase, detail)
}

fn gateway_runtime_rows_error(detail: impl Into<String>) -> RunnerError {
    RunnerError::gateway_runtime_target("runtime rows", detail)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct RegisteredGatewayRoute {
    pub(in crate::runner) domain: String,
    pub(in crate::runner) target: Option<String>,
    pub(in crate::runner) dns_ip: Option<std::net::Ipv4Addr>,
    pub(in crate::runner) tcp_port: Option<u16>,
    pub(in crate::runner) tcp_target: Option<String>,
    pub(in crate::runner) tls: bool,
    /// Best-effort result of the post-registration TLS check. Absent for
    /// non-TLS routes and independent of workload readiness.
    pub(in crate::runner) tls_exposure: Option<TlsRouteExposure>,
    pub(in crate::runner) service: Option<String>,
    /// True when the route's target was supplied directly via the
    /// manifest's `target_host = "..."` field, rather than resolved
    /// from a compose-service binding. External targets bypass the
    /// container-runtime validation but still go through the
    /// host-listener collision check.
    pub(in crate::runner) external_target: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runner) enum TlsRouteExposure {
    Verified,
    Pending,
    Unverified,
}

impl TlsRouteExposure {
    pub(in crate::runner) fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Pending => "pending",
            Self::Unverified => "unverified",
        }
    }
}

pub(in crate::runner) fn ensure_gateway_running_for_container(
    policy: &EffectiveContainerPolicy,
) -> Result<(), RunnerError> {
    if crate::runner::container_runtime_prep::container_policy_uses_gateway_surface(policy)
        || policy
            .host_processes
            .iter()
            .any(|process| process.listener.is_some())
    {
        gateway_up_for_managed_task()?;
    }
    Ok(())
}

pub(in crate::runner) fn register_gateway_routes_for_container(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Vec<RegisteredGatewayRoute>, RunnerError> {
    register_gateway_routes_for_verified_container(repo_root, policy, None)
}

/// One gateway domain this environment will claim when it activates, with the
/// shared-service project that backs it when the claim comes from a shared
/// service binding. Two environments of one checkout sharing the same backing
/// shared-service project never conflict on that domain; everything else does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct DeclaredRouteClaim {
    pub(in crate::runner) domain: String,
    pub(in crate::runner) shared_project: Option<String>,
}

/// The gateway domains this environment's activation would claim, resolved
/// from the effective policy alone: DNS routes, managed listener routes,
/// service aliases and shared-service bindings. No runtime or route-table
/// state is read.
pub(in crate::runner) fn declared_route_claims(
    policy: &EffectiveContainerPolicy,
) -> Vec<DeclaredRouteClaim> {
    let mut claims: Vec<DeclaredRouteClaim> = Vec::new();
    let push = |claims: &mut Vec<DeclaredRouteClaim>, claim: DeclaredRouteClaim| {
        if !claims
            .iter()
            .any(|existing| existing.domain == claim.domain)
        {
            claims.push(claim);
        }
    };
    for route in &policy.dns_routes {
        push(
            &mut claims,
            DeclaredRouteClaim {
                domain: route.domain.clone(),
                shared_project: None,
            },
        );
    }
    for process in &policy.host_processes {
        if let Some(listener) = &process.listener {
            push(
                &mut claims,
                DeclaredRouteClaim {
                    domain: listener.route_domain.clone(),
                    shared_project: None,
                },
            );
        }
    }
    if let Some(base_domain) = project_base_domain(policy) {
        for alias in &policy.service_aliases {
            push(
                &mut claims,
                DeclaredRouteClaim {
                    domain: format!("{}.{}", alias.domain_label, base_domain),
                    shared_project: None,
                },
            );
        }
        for shared in &policy.shared_services {
            push(
                &mut claims,
                DeclaredRouteClaim {
                    domain: format!("{}.{}", shared.domain_label, base_domain),
                    shared_project: Some(shared.project_name.clone()),
                },
            );
        }
    }
    claims
}

/// A live same-checkout managed-listener route standing on one of the
/// caller's declared domains. `environment` is the owner environment's
/// manifest name parsed from the stable listener owner token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct LiveListenerConflict {
    pub(in crate::runner) environment: String,
    pub(in crate::runner) domain: String,
}

/// Preflight every gateway claim this activation would make, before any
/// handover or Compose effect:
///
/// - a domain another checkout still serves refuses exactly as registration
///   would, with no effects; a dead owner's domain is taken over at
///   publication instead;
/// - a route held by a live managed listener of this same checkout is returned
///   as a handover conflict, because the container environment takes the
///   domain over and the sibling environment should stop;
/// - the alias and shared-service loopback addresses are resolved here, so an
///   exhausted pool refuses before either environment changes.
pub(in crate::runner) fn preflight_route_claims(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Vec<LiveListenerConflict>, RunnerError> {
    let claims = declared_route_claims(policy);
    let project_path = repo_root.display().to_string();
    let mut conflicts = Vec::new();
    if !claims.is_empty() {
        let table = load_desired_routes(&active_home(None)?)?;
        let live = list_routes_sync(&active_paths(None)?)?.unwrap_or_default();
        let probe_deadline = Instant::now() + TARGET_PROBE_TIMEOUT;
        for claim in &claims {
            if let Some(entry) = live.iter().find(|entry| {
                entry
                    .route
                    .name
                    .eq_ignore_ascii_case(claim.domain.trim_end_matches('.'))
            }) {
                if entry.route.owner.tool != crate::runner::gateway_client::EFFIGY_TOOL {
                    return Err(foreign_route(&claim.domain, &entry.route.owner.tool).into());
                }
            }
            let Some(existing) = lookup_route(&table, &claim.domain) else {
                continue;
            };
            if existing.project != project_path {
                if dead_claim(existing, probe_deadline)? {
                    continue;
                }
                return Err(foreign_route(
                    &claim.domain,
                    format_args!("checkout `{}`", existing.project),
                )
                .into());
            }
            if let Some(owner) = existing.listener_owner() {
                if owner.answers() {
                    conflicts.push(LiveListenerConflict {
                        environment: managed_listener_owner_environment(&owner.owner)
                            .unwrap_or_else(|| owner.owner.clone()),
                        domain: claim.domain.clone(),
                    });
                }
            }
        }
    }
    // Resolve the alias and shared-service addresses now: an exhausted pool
    // must refuse before a handover stops anything. Nothing is written here;
    // the route write decides and records the address.
    let alias_routes = resolve_gateway_service_alias_routes(repo_root, policy, true, None)?;
    resolve_gateway_shared_service_alias_routes(repo_root, policy, true, &alias_routes)?;
    Ok(conflicts)
}

/// The environment name inside a stable managed-listener owner token
/// (`checkout|environment|process`).
pub(in crate::runner) fn managed_listener_owner_environment(owner: &str) -> Option<String> {
    owner.split('|').nth(1).map(str::to_owned)
}

pub(in crate::runner) fn register_gateway_routes_for_verified_container(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    binding: Option<&effigy_containers::exec::VerifiedComposeContainer>,
) -> Result<Vec<RegisteredGatewayRoute>, RunnerError> {
    register_gateway_routes_for_verified_container_observed(repo_root, policy, binding, &mut |_| {})
}

/// One poll of the declared gateway service ports, as the wait observes it: the
/// runtime read now in flight, or that read's answer and what still blocks the
/// ports. A caller that shows progress names the wait it is in rather than the
/// whole stage (effigy#460, Q-017).
pub(in crate::runner) enum GatewayPortWait<'a> {
    /// The runtime container read now in flight.
    Reading { attempt: u64 },
    /// The read answered and the ports are still missing: what blocks them,
    /// naming the service and domain where the detail knows them.
    Blocked { attempt: u64, detail: &'a str },
    /// The ports are published and the primary container's binding is being
    /// re-verified.
    ConfirmingOwnership,
    /// Resolving and validating the declared routes against the published
    /// ports, aliases included.
    ResolvingRoutes,
    /// Writing the reconciled route table.
    ReconcilingRoutes,
    /// The poll timed out and the exited containers are being read for the
    /// timeout diagnostic.
    ReadingExitedContainers,
}

/// The same registration, reporting each poll of the declared service ports.
pub(in crate::runner) fn register_gateway_routes_for_verified_container_observed(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    binding: Option<&effigy_containers::exec::VerifiedComposeContainer>,
    on_wait: &mut dyn FnMut(GatewayPortWait<'_>),
) -> Result<Vec<RegisteredGatewayRoute>, RunnerError> {
    let rows = ContainerPhase::measure("gateway_port_wait", &policy.project_name, || {
        wait_for_gateway_service_ports_ready(repo_root, policy, on_wait)
    })?;
    finish_gateway_route_registration(repo_root, policy, binding, &rows, on_wait)
}

fn build_ephemeral_port_recreate_request(
    services: &[String],
    override_files: &[PathBuf],
    is_colima: bool,
) -> ComposeUpRequest {
    // Do not set `force_recreate`: the rewritten port binding already changes
    // each colliding service's config, so Compose leaves unchanged dependencies
    // alone even on nerdctl (which rejects `--no-deps` and follows depends_on).
    ComposeUpRequest {
        detached: true,
        build: false,
        remove_orphans: false,
        force_recreate: false,
        no_deps: !is_colima,
        services: services.to_vec(),
        compose_files_override: Some(override_files.to_vec()),
    }
}

fn bringup_port_repair_budget(
    policy: &EffectiveContainerPolicy,
    stop_requested: Option<&AtomicBool>,
    deadline: Option<Instant>,
) -> Result<Duration, RunnerError> {
    if stop_requested.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(RunnerError::task_invocation(
            "ephemeral gateway port repair interrupted by stop request",
        ));
    }
    let health_cap = Duration::from_secs(policy.health_timeout_secs.max(1))
        .min(GATEWAY_SERVICE_PORT_READY_TIMEOUT);
    match deadline {
        Some(deadline) => {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(RunnerError::task_invocation(
                    "ephemeral gateway port repair exceeded the bring-up deadline",
                ));
            }
            Ok(remaining.min(health_cap))
        }
        None => Ok(health_cap),
    }
}

fn snapshot_gateway_service_rows(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    stop_requested: Option<&AtomicBool>,
    deadline: Option<Instant>,
) -> Result<Option<Vec<RunningComposeContainer>>, RunnerError> {
    let timeout = bringup_port_repair_budget(policy, stop_requested, deadline)?;
    let read_deadline = Instant::now() + timeout;
    // Query inventory directly with the bounded deadline so a hung runtime is
    // not followed by an extra Colima reachability probe.
    let rows = match list_running_compose_containers_for_policy_with_deadline(
        repo_root,
        policy,
        Some(read_deadline),
    ) {
        Ok(rows) => rows,
        Err(_) => return Ok(None),
    };
    match effigy_containers::exec::verify_owned_running_compose_rows(
        repo_root,
        policy,
        &rows,
        read_deadline,
    ) {
        Ok(verified) => Ok(Some(verified)),
        Err(_) => Ok(None),
    }
}

fn should_guard_primary_recreate(policy: &EffectiveContainerPolicy, services: &[String]) -> bool {
    // Without `--force-recreate`, both Docker (with `--no-deps`) and nerdctl
    // leave unchanged dependencies alone, so the primary is only recreated when
    // it is itself in `services`.
    services
        .iter()
        .any(|service| service == &policy.primary_service)
}

/// Check and repair ephemeral published host-port collisions inside a bring-up
/// `reconcile_owned` run, where `RetainedComposeOwner` and secret env are
/// available if a colliding service must be recreated.
///
/// Stacks without ephemeral published ports, or whose routes are not yet
/// published on the single initial snapshot read, return `Ok(false)` so the
/// normal readiness and `Routes` stages own waiting and diagnostics.
/// Explicit/fixed port collisions are left untouched so `integrations` reports
/// them on its standard `Routes` stage. Returns `true` if any service was
/// recreated.
#[allow(clippy::too_many_arguments)]
pub(in crate::runner) fn repair_ephemeral_gateway_port_collisions_for_bringup(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    compose_env: &[(String, OsString)],
    stop_requested: Option<&AtomicBool>,
    deadline: Option<Instant>,
    owner: &mut RetainedComposeOwner<'_, '_>,
    on_recreate_primary: &mut dyn FnMut() -> Result<(), RunnerError>,
) -> Result<bool, RunnerError> {
    let is_colima = matches!(
        effigy_containers::compose::resolve_compose_backend_for_repo(repo_root, policy),
        effigy_containers::compose::ComposeBackend::ColimaNerdctl
    );
    repair_ephemeral_gateway_port_collisions_for_bringup_with(
        repo_root,
        policy,
        stop_requested,
        deadline,
        || snapshot_gateway_service_rows(repo_root, policy, stop_requested, deadline),
        |override_files, services| {
            let request =
                build_ephemeral_port_recreate_request(services, override_files, is_colima);
            run_compose_up_with_env_owner(
                repo_root,
                policy,
                &request,
                "docker compose recreate ephemeral port",
                compose_env,
                stop_requested,
                &mut |_| {},
                deadline,
                Some(owner),
            )
            .map(|_| ())
            .map_err(|error| RunnerError::task_invocation(error.to_string()))
        },
        || {
            let timeout = bringup_port_repair_budget(policy, stop_requested, deadline)?;
            wait_for_gateway_service_ports_ready_bounded(
                repo_root,
                policy,
                timeout,
                stop_requested,
                ColimaProbeOnError::Skip,
                &mut |_| {},
            )
        },
        on_recreate_primary,
    )
}

#[allow(clippy::too_many_arguments)]
fn repair_ephemeral_gateway_port_collisions_for_bringup_with(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    stop_requested: Option<&AtomicBool>,
    deadline: Option<Instant>,
    mut initial_rows: impl FnMut() -> Result<Option<Vec<RunningComposeContainer>>, RunnerError>,
    mut recreate_services: impl FnMut(&[PathBuf], &[String]) -> Result<(), RunnerError>,
    mut refresh_rows: impl FnMut() -> Result<Vec<RunningComposeContainer>, RunnerError>,
    on_recreate_primary: &mut dyn FnMut() -> Result<(), RunnerError>,
) -> Result<bool, RunnerError> {
    let _ = bringup_port_repair_budget(policy, stop_requested, deadline)?;
    if !effigy_containers::policy::ports::policy_has_ephemeral_published_ports(policy)? {
        return Ok(false);
    }
    let Some(rows) = initial_rows()? else {
        return Ok(false);
    };
    let mut recreated_any = false;
    let outcome = resolve_gateway_routes_recovering_ephemeral_collisions_with(
        repo_root,
        policy,
        rows,
        |override_files, services| {
            let _ = bringup_port_repair_budget(policy, stop_requested, deadline)?;
            if should_guard_primary_recreate(policy, services) {
                on_recreate_primary()?;
            }
            recreate_services(override_files, services)?;
            recreated_any = true;
            Ok(())
        },
        || {
            let _ = bringup_port_repair_budget(policy, stop_requested, deadline)?;
            refresh_rows()
        },
    )?;
    match outcome {
        CollisionResolution::Routes(_) => Ok(recreated_any),
        CollisionResolution::ExplicitDeferred | CollisionResolution::UnpublishedDeferred => {
            Ok(false)
        }
    }
}

/// The work after the declared service ports are published: prove the primary
/// container still owns its binding, resolve every declared route against the
/// published ports and write the table. Each step is reported as it starts, so
/// the last poll frame is never shown for this work (effigy#460, Q-017).
fn finish_gateway_route_registration(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    binding: Option<&effigy_containers::exec::VerifiedComposeContainer>,
    rows: &[RunningComposeContainer],
    on_wait: &mut dyn FnMut(GatewayPortWait<'_>),
) -> Result<Vec<RegisteredGatewayRoute>, RunnerError> {
    if let Some(binding) = binding {
        on_wait(GatewayPortWait::ConfirmingOwnership);
        ContainerPhase::measure("gateway_verify_binding", &policy.project_name, || {
            binding.reverify(
                repo_root,
                policy,
                Instant::now()
                    + crate::runner::container_runtime_prep::OWNED_EXEC_VERIFICATION_TIMEOUT,
            )
        })?;
    }
    on_wait(GatewayPortWait::ResolvingRoutes);
    let mut routes =
        ContainerPhase::measure("gateway_resolve_routes", &policy.project_name, || {
            resolve_gateway_routes_for_registration(repo_root, policy, rows)
        })?;
    on_wait(GatewayPortWait::ReconcilingRoutes);
    ContainerPhase::measure("gateway_publish", &policy.project_name, || {
        reconcile_gateway_routes(&active_home(None)?, repo_root, policy, &mut routes)
    })?;
    Ok(routes)
}

fn resolve_gateway_routes_for_registration(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    rows: &[RunningComposeContainer],
) -> Result<Vec<RegisteredGatewayRoute>, RunnerError> {
    let routes = resolve_gateway_routes_unchecked(repo_root, policy, rows)?;
    validate_gateway_routes_against_host_listeners(policy, &routes)?;
    Ok(routes)
}

fn resolve_gateway_routes_unchecked(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    rows: &[RunningComposeContainer],
) -> Result<Vec<RegisteredGatewayRoute>, RunnerError> {
    let mut routes = match observe_gateway_routes(repo_root, policy, rows)? {
        GatewayRoutes::Published(routes) => routes,
        GatewayRoutes::Unpublished { route, .. } => {
            return Err(unpublished_route_error(policy, route));
        }
    };
    let project_alias_routes =
        resolve_gateway_service_alias_routes(repo_root, policy, true, Some(rows))?;
    let shared_alias_routes = resolve_gateway_shared_service_alias_routes(
        repo_root,
        policy,
        true,
        &project_alias_routes,
    )?;
    routes.extend(project_alias_routes);
    routes.extend(shared_alias_routes);
    validate_gateway_routes_against_rows(repo_root, policy, &routes, rows)?;
    Ok(routes)
}

enum CollisionResolution {
    Routes(
        #[cfg_attr(
            not(test),
            expect(
                dead_code,
                reason = "inspected by unit tests; bring-up only checks whether a service was recreated"
            )
        )]
        Vec<RegisteredGatewayRoute>,
    ),
    ExplicitDeferred,
    UnpublishedDeferred,
}

enum HostListenerCollision {
    Ephemeral { service: String, port: u16 },
    Explicit(RunnerError),
}

fn resolve_gateway_routes_recovering_ephemeral_collisions_with(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    mut rows: Vec<RunningComposeContainer>,
    mut recreate_services: impl FnMut(&[PathBuf], &[String]) -> Result<(), RunnerError>,
    mut refresh_rows: impl FnMut() -> Result<Vec<RunningComposeContainer>, RunnerError>,
) -> Result<CollisionResolution, RunnerError> {
    let mut avoid_ports = BTreeSet::new();
    // Seed from the persisted record (still-ephemeral bindings only) so a
    // second recovery never drops pins saved by an earlier one, keep them
    // across retries so nerdctl does not revert a fixed service, and persist
    // them at stable paths so later ordinary applies keep the recovered ports.
    let mut recovery_tx =
        effigy_containers::policy::ports::PortRecoveryTransaction::begin(repo_root, policy);
    let mut allocations = recovery_tx.active_baseline()?;
    for host_port in allocations.values() {
        avoid_ports.insert(*host_port);
    }
    for attempt in 0..=MAX_EPHEMERAL_PORT_REALLOCATION_ATTEMPTS {
        let routes = match resolve_gateway_routes_unchecked(repo_root, policy, &rows) {
            Ok(routes) => routes,
            Err(_) if attempt == 0 => {
                return Ok(CollisionResolution::UnpublishedDeferred);
            }
            Err(error) => return Err(error),
        };
        let mut ephemeral_collisions = Vec::new();
        let mut first_ephemeral_refusal = None;

        for route in &routes {
            if route.external_target {
                continue;
            }
            let Some(target_port) = route_host_target(route)
                .map(parse_target_host_port)
                .transpose()?
            else {
                continue;
            };
            let Some(listener_command) = non_runtime_listener_for_port(target_port)? else {
                continue;
            };
            match classify_host_listener_collision(
                repo_root,
                policy,
                route,
                target_port,
                &listener_command,
                &rows,
            ) {
                HostListenerCollision::Explicit(_error) => {
                    return Ok(CollisionResolution::ExplicitDeferred);
                }
                HostListenerCollision::Ephemeral { service, port } => {
                    if first_ephemeral_refusal.is_none() {
                        first_ephemeral_refusal = Some(host_listener_refusal(
                            policy,
                            route,
                            target_port,
                            &listener_command,
                        ));
                    }
                    ephemeral_collisions.push((service, port));
                }
            }
        }

        if ephemeral_collisions.is_empty() {
            recovery_tx.commit();
            return Ok(CollisionResolution::Routes(routes));
        }
        if attempt == MAX_EPHEMERAL_PORT_REALLOCATION_ATTEMPTS {
            return Err(first_ephemeral_refusal.expect("at least one ephemeral collision"));
        }

        for (_, port) in &ephemeral_collisions {
            avoid_ports.insert(*port);
        }
        collect_project_published_ports(repo_root, policy, &rows, &mut avoid_ports);

        let services: Vec<String> = ephemeral_collisions
            .into_iter()
            .map(|(service, _)| service)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut targets = Vec::new();
        for service in &services {
            let container_ports =
                effigy_containers::policy::ports::service_ephemeral_container_ports(
                    policy, service,
                )?;
            if container_ports.is_empty() {
                return Err(first_ephemeral_refusal.expect("at least one ephemeral collision"));
            }
            for container_port in container_ports {
                targets.push((service.clone(), container_port));
            }
        }

        let free_ports = effigy_containers::policy::ports::allocate_free_host_loopback_ports(
            targets.len(),
            &avoid_ports,
        )?;
        for ((service, container_port), free_port) in targets.into_iter().zip(free_ports) {
            avoid_ports.insert(free_port);
            allocations.insert((service, container_port), free_port);
        }

        let recovery_files = recovery_tx.stage(&allocations)?;
        recreate_services(&recovery_files, &services)?;
        recovery_tx.record_applied(&allocations);
        rows = refresh_rows()?;
    }

    unreachable!("loop returns on exhaustion or success")
}

fn collect_project_published_ports(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    rows: &[RunningComposeContainer],
    avoid_ports: &mut BTreeSet<u16>,
) {
    for row in rows
        .iter()
        .filter(|row| row_matches_policy_project(row, repo_root, policy))
    {
        for port in &row.ports {
            if let Ok(binding) = port.binding() {
                for host_port in binding.host.0..=binding.host.1 {
                    avoid_ports.insert(host_port);
                }
            }
        }
    }
}

fn classify_host_listener_collision(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    route: &RegisteredGatewayRoute,
    target_port: u16,
    listener_command: &str,
    rows: &[RunningComposeContainer],
) -> HostListenerCollision {
    let refusal = host_listener_refusal(policy, route, target_port, listener_command);
    let is_shared_service = policy.shared_services.iter().any(|shared| {
        route.service.as_deref() == Some(shared.service_name.as_str())
            && route.tcp_port == Some(shared.container_port)
            && shared.host_port == target_port
    });
    if is_shared_service {
        return HostListenerCollision::Explicit(refusal);
    }
    if policy.declared_ports.iter().any(|declared| {
        effigy_containers::policy::ports::pinned_host_port(declared) == Some(target_port)
    }) {
        return HostListenerCollision::Explicit(refusal);
    }
    if policy.ports_declared_explicitly && policy.declared_ports.is_empty() {
        return HostListenerCollision::Explicit(refusal);
    }
    let Some((service, container_port)) =
        find_published_single_port_binding(repo_root, policy, route, rows, target_port)
    else {
        return HostListenerCollision::Explicit(refusal);
    };
    let container_port_pinned = policy.declared_ports.iter().any(|declared| {
        effigy_containers::policy::ports::declared_binding_ports(declared)
            .is_some_and(|(host, container)| host.is_some() && container == container_port)
    });
    if container_port_pinned {
        return HostListenerCollision::Explicit(refusal);
    }
    match effigy_containers::policy::ports::service_publishes_ephemeral_container_port(
        policy,
        &service,
        container_port,
    ) {
        Ok(true) => HostListenerCollision::Ephemeral {
            service,
            port: target_port,
        },
        _ => HostListenerCollision::Explicit(refusal),
    }
}

fn find_published_single_port_binding(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    route: &RegisteredGatewayRoute,
    rows: &[RunningComposeContainer],
    target_port: u16,
) -> Option<(String, u16)> {
    for row in rows
        .iter()
        .filter(|row| row_matches_policy_project(row, repo_root, policy))
        .filter(|row| row.status.lifecycle == ContainerLifecycle::Running)
        .filter(|row| row_matches_route_service(row, route))
    {
        for port in &row.ports {
            let Ok(binding) = port.binding() else {
                continue;
            };
            if binding.host.0 == target_port
                && binding.host.1 == target_port
                && binding.container.0 == binding.container.1
            {
                let service = row.service.clone().or_else(|| route.service.clone())?;
                return Some((service, binding.container.0));
            }
        }
    }
    None
}

pub(super) fn tls_route_exposure(
    desired: &DesiredRoute,
    live: Option<&[crate::runner::gateway_client::RouteEntry]>,
) -> TlsRouteExposure {
    let Some(live) = live else {
        return TlsRouteExposure::Unverified;
    };
    if live.iter().any(|entry| live_route_matches(desired, entry)) {
        TlsRouteExposure::Verified
    } else {
        TlsRouteExposure::Pending
    }
}

fn live_route_matches(
    desired: &DesiredRoute,
    live: &crate::runner::gateway_client::RouteEntry,
) -> bool {
    desired
        .to_barge_route(
            crate::runner::gateway_client::desired::AliasBind::from_private(
                crate::runner::gateway_client::paths::selected_private_root().is_some(),
            ),
        )
        .ok()
        .flatten()
        .is_some_and(|wanted| {
            live.route
                .name
                .eq_ignore_ascii_case(wanted.name.trim_end_matches('.'))
                && crate::runner::gateway_client::already_serves(live, &wanted)
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ColimaProbeOnError {
    Allow,
    Skip,
}

fn wait_for_gateway_service_ports_ready(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    on_wait: &mut dyn FnMut(GatewayPortWait<'_>),
) -> Result<Vec<RunningComposeContainer>, RunnerError> {
    wait_for_gateway_service_ports_ready_bounded(
        repo_root,
        policy,
        GATEWAY_SERVICE_PORT_READY_TIMEOUT,
        None,
        ColimaProbeOnError::Allow,
        on_wait,
    )
}

fn wait_for_gateway_service_ports_ready_bounded(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    timeout: Duration,
    stop_requested: Option<&AtomicBool>,
    colima_probe: ColimaProbeOnError,
    on_wait: &mut dyn FnMut(GatewayPortWait<'_>),
) -> Result<Vec<RunningComposeContainer>, RunnerError> {
    let deadline = Instant::now() + timeout;
    let mut running_rows = |remaining| {
        if stop_requested.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err("interrupted by stop request".to_owned());
        }
        let read_deadline = Instant::now() + remaining;
        let rows = match colima_probe {
            ColimaProbeOnError::Allow => {
                list_running_rows_with_colima_repair(repo_root, policy, Some(read_deadline))
            }
            ColimaProbeOnError::Skip => list_running_compose_containers_for_policy_with_deadline(
                repo_root,
                policy,
                Some(read_deadline),
            )
            .map_err(RunnerError::from),
        };
        rows.map_err(|error| error.to_string()).and_then(|rows| {
            effigy_containers::exec::verify_owned_running_compose_rows(
                repo_root, policy, &rows, deadline,
            )
            .map_err(|error| error.to_string())
        })
    };
    let mut all_rows = |remaining: Duration| {
        let bound = match colima_probe {
            ColimaProbeOnError::Allow => remaining,
            ColimaProbeOnError::Skip => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err("bring-up port repair budget exhausted".to_owned());
                }
                remaining.min(left)
            }
        };
        list_compose_containers_for_policy_including_stopped_with_timeout(repo_root, policy, bound)
            .map_err(|error| error.to_string())
    };
    let mut pause = thread::sleep;
    wait_for_gateway_service_ports_ready_observed(
        repo_root,
        policy,
        timeout,
        GATEWAY_SERVICE_PORT_POLL_INTERVAL,
        on_wait,
        PortPollReads {
            running_rows: &mut running_rows,
            all_rows: &mut all_rows,
            pause: &mut pause,
            stop_requested,
        },
    )
}

#[cfg(test)]
fn wait_for_gateway_service_ports_ready_with(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    timeout: Duration,
    poll_interval: Duration,
    mut running_rows: impl FnMut(Duration) -> Result<Vec<RunningComposeContainer>, String>,
    mut all_rows: impl FnMut(Duration) -> Result<Vec<RunningComposeContainer>, String>,
    mut pause: impl FnMut(Duration),
) -> Result<Vec<RunningComposeContainer>, RunnerError> {
    wait_for_gateway_service_ports_ready_observed(
        repo_root,
        policy,
        timeout,
        poll_interval,
        &mut |_| {},
        PortPollReads {
            running_rows: &mut running_rows,
            all_rows: &mut all_rows,
            pause: &mut pause,
            stop_requested: None,
        },
    )
}

/// The runtime reads one port poll makes, grouped so the observed wait keeps a
/// readable signature and a test can inject each read.
struct PortPollReads<'a> {
    running_rows: &'a mut dyn FnMut(Duration) -> Result<Vec<RunningComposeContainer>, String>,
    all_rows: &'a mut dyn FnMut(Duration) -> Result<Vec<RunningComposeContainer>, String>,
    pause: &'a mut dyn FnMut(Duration),
    stop_requested: Option<&'a AtomicBool>,
}

fn wait_for_gateway_service_ports_ready_observed(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    timeout: Duration,
    poll_interval: Duration,
    on_wait: &mut dyn FnMut(GatewayPortWait<'_>),
    reads: PortPollReads<'_>,
) -> Result<Vec<RunningComposeContainer>, RunnerError> {
    let deadline = Instant::now() + timeout;
    let mut last_detail = None;
    let mut attempts = 0_u64;
    loop {
        if reads
            .stop_requested
            .is_some_and(|flag| flag.load(Ordering::Relaxed))
        {
            return Err(RunnerError::task_invocation(
                "gateway port wait interrupted by stop request",
            ));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        attempts += 1;
        // The frame names the runtime read now in flight, then the blocker that
        // read reported, so a stalled or repeatedly blocked poll is visible
        // (effigy#460, Q-017).
        on_wait(GatewayPortWait::Reading { attempt: attempts });
        let rows = match (reads.running_rows)(remaining) {
            Ok(rows) => rows,
            Err(error) => {
                let detail = format!("could not inspect running Compose services: {error}");
                on_wait(GatewayPortWait::Blocked {
                    attempt: attempts,
                    detail: &detail,
                });
                last_detail = Some(detail);
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                (reads.pause)(poll_interval.min(remaining));
                continue;
            }
        };
        match gateway_routes_readiness_detail(repo_root, policy, &rows) {
            Ok(None) => return Ok(rows),
            Ok(Some(detail)) => {
                on_wait(GatewayPortWait::Blocked {
                    attempt: attempts,
                    detail: &detail,
                });
                last_detail = Some(detail);
            }
            Err(error) => return Err(error),
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        (reads.pause)(poll_interval.min(remaining));
    }

    // The poll has ended without the ports; the diagnostic read of the exited
    // containers is its own wait and names itself (effigy#460, Q-017).
    on_wait(GatewayPortWait::ReadingExitedContainers);
    let exited = (reads.all_rows)(GATEWAY_EXIT_DIAGNOSTIC_TIMEOUT)
        .ok()
        .and_then(|rows| exited_gateway_service_detail(policy, &rows));
    let detail = exited.or(last_detail).unwrap_or_else(|| {
        format!(
            "project `{}` did not publish its declared gateway service ports",
            policy.project_name
        )
    });
    Err(RunnerError::gateway_runtime_target(
        "readiness",
        format!(
            "timed out after {}s waiting for declared Compose gateway services: {detail}",
            timeout.as_secs()
        ),
    ))
}

fn gateway_routes_readiness_detail(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    rows: &[RunningComposeContainer],
) -> Result<Option<String>, RunnerError> {
    let Some(routes) = resolve_gateway_routes_against_rows(repo_root, policy, rows)? else {
        return Ok(Some(format!(
            "container `{}` has not published a host port for every declared gateway route yet",
            policy.name
        )));
    };
    if let Err(error) = validate_gateway_routes_against_rows(repo_root, policy, &routes, rows) {
        return Ok(Some(error.to_string()));
    }

    let project_alias_routes =
        resolve_gateway_service_alias_routes(repo_root, policy, true, Some(rows))?;
    for alias in &project_alias_routes {
        if alias.tcp_target.is_none() {
            return Ok(Some(format!(
                "service `{}` has not published its declared TCP alias port for gateway domain `{}`",
                alias.service.as_deref().unwrap_or("<unknown>"),
                alias.domain
            )));
        }
    }
    Ok(None)
}

fn exited_gateway_service_detail(
    policy: &EffectiveContainerPolicy,
    rows: &[RunningComposeContainer],
) -> Option<String> {
    let mut services = policy
        .dns_routes
        .iter()
        .filter(|route| route.target_host.is_none())
        .map(|route| {
            (
                route.service.as_deref().unwrap_or(&policy.primary_service),
                route.domain.as_str(),
            )
        })
        .chain(
            policy
                .service_aliases
                .iter()
                .map(|alias| (alias.service.as_str(), alias.domain_label.as_str())),
        )
        .collect::<Vec<_>>();
    services.sort_unstable();
    services.dedup();
    services.into_iter().find_map(|(service, domain)| {
        rows.iter()
            .find(|row| {
                row.project_name.as_deref() == Some(policy.project_name.as_str())
                    && row.service.as_deref() == Some(service)
                    && row.status.lifecycle == ContainerLifecycle::Exited
            })
            .map(|row| {
                format!(
                    "service `{service}` for gateway domain `{domain}` exited with status `{}`",
                    row.status
                )
            })
    })
}

pub(in crate::runner) fn gateway_routes_registered_for_container(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<bool, RunnerError> {
    let rows = match list_running_compose_containers_for_policy(repo_root, policy) {
        Ok(rows) => rows,
        Err(error) if exec_error_means_runtime_not_running(&error) => return Ok(false),
        Err(error) => return Err(gateway_runtime_rows_error(error.to_string())),
    };
    gateway_routes_registered_against_rows(repo_root, policy, &rows)
}

fn gateway_routes_registered_against_rows(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    rows: &[RunningComposeContainer],
) -> Result<bool, RunnerError> {
    let mut routes = match observe_gateway_routes(repo_root, policy, rows)? {
        GatewayRoutes::Published(routes) => routes,
        GatewayRoutes::Unpublished {
            route,
            running: true,
        } => return Err(unpublished_route_error(policy, route)),
        GatewayRoutes::Unpublished { running: false, .. } => return Ok(false),
    };
    let project_alias_routes =
        resolve_gateway_service_alias_routes(repo_root, policy, false, Some(rows))?;
    if project_alias_routes.len() != expected_project_alias_route_count(policy) {
        return Ok(false);
    }
    let shared_alias_routes = resolve_gateway_shared_service_alias_routes(
        repo_root,
        policy,
        false,
        &project_alias_routes,
    )?;
    if shared_alias_routes.len()
        != expected_shared_service_alias_route_count(policy, &project_alias_routes)
    {
        return Ok(false);
    }
    routes.extend(project_alias_routes);
    routes.extend(shared_alias_routes);
    let desired = load_desired_routes(&active_home(None)?)?;
    let checkout = repo_root.to_string_lossy();
    if desired.iter().any(|registered| {
        ownership::owns(registered, &checkout, &policy.name)
            && !routes.iter().any(|wanted| {
                normalized_name(&wanted.domain) == normalized_name(&registered.domain)
            })
    }) {
        return Ok(false);
    }
    if routes.is_empty() {
        return Ok(true);
    }
    let Some(live) = list_routes_sync(&active_paths(None)?)? else {
        return Ok(false);
    };
    // Each observed alias can have a different address from the checkout's
    // default. Compare its actual bind while verifying its declared upstream.
    for route in routes.iter_mut().filter(|route| route.dns_ip.is_some()) {
        if let Some(ip) =
            lookup_route(&desired, &route.domain).and_then(|registered| registered.dns_ip)
        {
            route.dns_ip = Some(ip);
        }
    }
    Ok(registered_gateway_routes_match_environment(
        &desired,
        repo_root,
        &policy.name,
        &routes,
        Some(&live),
    ))
}

pub(in crate::runner) fn list_running_rows_with_colima_repair(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    deadline: Option<std::time::Instant>,
) -> Result<Vec<RunningComposeContainer>, RunnerError> {
    list_running_rows_with_colima_repair_and_advice_mode(
        repo_root,
        policy,
        deadline,
        colima_advice_mode(),
    )
}

fn list_running_rows_with_colima_repair_and_advice_mode(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    deadline: Option<std::time::Instant>,
    advice_mode: effigy_containers::exec::ColimaAdviceMode,
) -> Result<Vec<RunningComposeContainer>, RunnerError> {
    match list_running_compose_containers_for_policy_with_deadline(repo_root, policy, deadline) {
        Ok(rows) => Ok(rows),
        Err(_error) if colima_profile_is_running_but_unreachable(repo_root, policy) => {
            let command = format!(
                "colima stop --profile {} && colima start --profile {}",
                policy.profile, policy.profile
            );
            let detail = format!(
                "Colima profile `{}` is running but unreachable, often after a host sleep or crash. {}",
                policy.profile,
                colima_profile_recovery_advice(&policy.profile, advice_mode)
            );
            run_colima_restart_if_confirmed(
                &detail,
                advice_mode == effigy_containers::exec::ColimaAdviceMode::Interactive
                    && crate::runner::interactive_prompt_allowed(false),
                advice_mode == effigy_containers::exec::ColimaAdviceMode::Interactive,
                advice_mode == effigy_containers::exec::ColimaAdviceMode::Automated,
                advice_mode == effigy_containers::exec::ColimaAdviceMode::Automated,
                || {
                    use std::io::BufRead as _;
                    effigy_ui::steps::prompt_terminal_stderr(|stdin, stderr| {
                        write!(stderr, "{detail}\nRestart this profile now? [y/N] ")
                            .and_then(|()| stderr.flush())
                            .map_err(|write_error| {
                                RunnerError::task_invocation(format!(
                                    "{detail}\nfailed to write restart prompt: {write_error}"
                                ))
                            })?;
                        let mut answer = String::new();
                        stdin.read_line(&mut answer).map_err(|read_error| {
                            RunnerError::task_invocation(format!(
                                "{detail}\nfailed to read restart choice: {read_error}"
                            ))
                        })?;
                        Ok(matches!(
                            answer.trim().to_ascii_lowercase().as_str(),
                            "y" | "yes"
                        ))
                    })
                },
                || restart_colima_profile(repo_root, policy, &command, &detail),
            )?;
            list_running_compose_containers_for_policy_with_deadline(
                repo_root,
                policy,
                Some(Instant::now() + Duration::from_secs(30)),
            )
            .map_err(|retry_error| {
                RunnerError::task_invocation(format!(
                    "{detail}\nprofile restarted but runtime rows remain unavailable: {retry_error}"
                ))
            })
        }
        Err(error) => Err(error.into()),
    }
}

fn run_colima_restart_if_confirmed<T>(
    detail: &str,
    stdin_terminal: bool,
    stdout_terminal: bool,
    json: bool,
    in_managed_pane: bool,
    confirm: impl FnOnce() -> Result<bool, RunnerError>,
    restart: impl FnOnce() -> Result<T, RunnerError>,
) -> Result<T, RunnerError> {
    if !stdin_terminal || !stdout_terminal || json || in_managed_pane {
        return Err(RunnerError::task_invocation(detail.to_owned()));
    }
    if !confirm()? {
        return Err(RunnerError::task_invocation(detail.to_owned()));
    }
    restart()
}

fn restart_colima_profile(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    command: &str,
    detail: &str,
) -> Result<(), RunnerError> {
    for args in [
        vec!["stop", "--profile", policy.profile.as_str()],
        vec!["start", "--profile", policy.profile.as_str()],
    ] {
        let mut child = Command::new("colima");
        child.current_dir(repo_root).args(&args);
        if args.first() == Some(&"start") {
            effigy_containers::colima::configure_colima_start(&mut child);
        }
        let output = child.output().map_err(|command_error| {
            RunnerError::task_invocation(format!(
                "{detail}\nfailed to run `{command}`: {command_error}"
            ))
        })?;
        if !output.status.success() {
            return Err(RunnerError::task_invocation(format!(
                "{detail}\nrestart command failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
    }
    Ok(())
}

fn colima_profile_is_running_but_unreachable(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> bool {
    if policy.driver != effigy_manifest::ManifestContainerDriver::Colima
        || effigy_containers::compose::resolve_compose_backend_for_repo(repo_root, policy)
            != effigy_containers::compose::ComposeBackend::ColimaNerdctl
    {
        return false;
    }
    let probe_deadline = Instant::now() + Duration::from_secs(3);
    let list_args = [OsString::from("list"), OsString::from("--json")];
    let Ok(listed) = crate::runner::exec_command::run_command_capture_until(
        repo_root,
        OsStr::new("colima"),
        &list_args,
        None,
        Some(probe_deadline),
    ) else {
        return false;
    };
    let listed_status = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|row| {
            row.get("name").and_then(serde_json::Value::as_str) == Some(policy.profile.as_str())
        })
        .and_then(|row| {
            row.get("status")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    let status_args = [
        OsString::from("status"),
        OsString::from("--profile"),
        OsString::from(policy.profile.as_str()),
    ];
    let status_succeeded = crate::runner::exec_command::run_command_capture_until(
        repo_root,
        OsStr::new("colima"),
        &status_args,
        None,
        Some(Instant::now() + Duration::from_secs(3)),
    )
    .is_ok_and(|status| status.status.success());
    let ssh_reachable = if listed_status
        .as_deref()
        .is_some_and(|status| status.eq_ignore_ascii_case("running"))
        && status_succeeded
    {
        let args = [
            OsString::from("ssh"),
            OsString::from("--profile"),
            OsString::from(policy.profile.as_str()),
            OsString::from("--"),
            OsString::from("true"),
        ];
        Some(
            crate::runner::exec_command::run_command_capture_until(
                repo_root,
                OsStr::new("colima"),
                &args,
                None,
                Some(Instant::now() + Duration::from_secs(3)),
            )
            .is_ok_and(|output| output.status.success()),
        )
    } else {
        None
    };
    effigy_containers::colima::classify_colima_profile_state(
        listed.status.success(),
        listed_status.as_deref(),
        status_succeeded,
        ssh_reachable,
    ) == effigy_containers::colima::ColimaProfileState::RunningUnreachable
}

pub(in crate::runner) fn resolve_gateway_tcp_alias_routes_for_container(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    deadline: Option<std::time::Instant>,
) -> Result<Vec<RegisteredGatewayRoute>, RunnerError> {
    if project_base_domain(policy).is_none()
        || (policy.service_aliases.is_empty() && policy.shared_services.is_empty())
    {
        return Ok(Vec::new());
    }
    let rows = list_running_rows_with_colima_repair(repo_root, policy, deadline)?;
    let mut project_alias_routes =
        resolve_gateway_service_alias_routes(repo_root, policy, true, Some(&rows))?;
    let shared_alias_routes = resolve_gateway_shared_service_alias_routes(
        repo_root,
        policy,
        true,
        &project_alias_routes,
    )?;
    project_alias_routes.extend(shared_alias_routes);
    Ok(project_alias_routes)
}

/// Withdraw the environment's container routes, including domains it no
/// longer declares. Host listener supervisors settle their own generations.
pub(in crate::runner) fn deregister_gateway_routes_for_container(
    policy: &EffectiveContainerPolicy,
) -> Result<Vec<String>, RunnerError> {
    let report = deregister_gateway_routes_for_container_verified(policy)?;
    Ok(report.domains)
}

/// Withdraw the environment's container routes and return the full live
/// verification report for `down` closeout.
pub(in crate::runner) fn deregister_gateway_routes_for_container_verified(
    policy: &EffectiveContainerPolicy,
) -> Result<effigy_runtime::write::GatewayWithdrawalReport, RunnerError> {
    ContainerPhase::measure("gateway_withdraw", &policy.project_name, || {
        withdraw_container_routes_verified(&active_home(None)?, policy)
    })
}

fn declared_container_route_domains(policy: &EffectiveContainerPolicy) -> Vec<String> {
    let mut domains = Vec::new();
    let mut push = |domain: String| {
        if !domains.iter().any(|existing: &String| existing == &domain) {
            domains.push(domain);
        }
    };
    for route in &policy.dns_routes {
        push(route.domain.clone());
    }
    if let Some(base_domain) = project_base_domain(policy) {
        for alias in &policy.service_aliases {
            push(format!("{}.{}", alias.domain_label, base_domain));
        }
        for shared in &policy.shared_services {
            push(format!("{}.{}", shared.domain_label, base_domain));
        }
    }
    domains
}

fn withdraw_container_routes_verified(
    home: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<effigy_runtime::write::GatewayWithdrawalReport, RunnerError> {
    let checkout = policy.repo_root.to_string_lossy();
    let environment = &policy.name;
    let declared_domains = declared_container_route_domains(policy);
    let outcome = withdraw_routes_verified_sync_retaining(
        &active_paths(None)?,
        home,
        &checkout,
        &declared_domains,
        |route| ownership::owns(route, &checkout, environment),
        |route| ownership::release(route, &checkout, environment),
    )?;
    let mut domains = outcome
        .removed_desired
        .into_iter()
        .map(|route| route.domain)
        .collect::<Vec<_>>();
    for live in outcome.withdrawn_live {
        if !domains
            .iter()
            .any(|existing| normalized_name(existing) == normalized_name(&live))
        {
            domains.push(live);
        }
    }
    let live_status = match outcome.live_status {
        LiveWithdrawalStatus::Withdrawn => {
            effigy_runtime::write::GatewayLiveWithdrawalStatus::Withdrawn
        }
        LiveWithdrawalStatus::NonePresent => {
            effigy_runtime::write::GatewayLiveWithdrawalStatus::NonePresent
        }
        LiveWithdrawalStatus::DaemonUnreachable => {
            effigy_runtime::write::GatewayLiveWithdrawalStatus::DaemonUnreachable
        }
        LiveWithdrawalStatus::OwnerConflict => {
            effigy_runtime::write::GatewayLiveWithdrawalStatus::OwnerConflict
        }
    };
    Ok(effigy_runtime::write::GatewayWithdrawalReport {
        domains,
        live_status,
        conflicts: outcome.conflicts,
        error: outcome.daemon_error,
    })
}

fn withdraw_container_routes(
    home: &Path,
    repo_root: &Path,
    environment: &str,
) -> Result<Vec<String>, RunnerError> {
    let checkout = repo_root.to_string_lossy();
    let removed = withdraw_routes_sync_retaining(
        &active_paths(None)?,
        home,
        &checkout,
        |route| ownership::owns(route, &checkout, environment),
        |route| ownership::release(route, &checkout, environment),
    )?;
    Ok(removed.into_iter().map(|route| route.domain).collect())
}

fn reconcile_gateway_routes(
    home: &Path,
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    routes: &mut [RegisteredGatewayRoute],
) -> Result<(), RunnerError> {
    if routes.is_empty() {
        withdraw_container_routes(home, repo_root, &policy.name)?;
        return Ok(());
    }
    let checkout = repo_root.to_string_lossy();
    let (desired, live) = change_routes_sync(&active_paths(None)?, home, |table| {
        ownership::plan(table, &checkout, policy, routes)
    })?;
    for (route, desired) in routes.iter_mut().zip(&desired) {
        route.tls_exposure = route
            .tls
            .then(|| tls_route_exposure(desired, live.as_deref()));
    }
    Ok(())
}

fn registered_gateway_routes_match_environment(
    desired: &[DesiredRoute],
    repo_root: &Path,
    environment: &str,
    routes: &[RegisteredGatewayRoute],
    live: Option<&[crate::runner::gateway_client::RouteEntry]>,
) -> bool {
    let project_path = repo_root.display().to_string();
    routes.iter().all(|route| {
        lookup_route(desired, &route.domain).is_some_and(|registered| {
            ownership::owns(registered, &project_path, environment)
                && registered.target == route.target
                && registered.dns_ip == route.dns_ip
                && registered.tcp_port == route.tcp_port
                && registered.tcp_target == route.tcp_target
                && registered.tls == route.tls
                && live.is_none_or(|entries| {
                    entries
                        .iter()
                        .any(|entry| live_route_matches(registered, entry))
                })
        })
    })
}

/// Resolve each declared route's target from the host port Compose actually
/// published. `None` means a declared route has no published port yet, which
/// the readiness wait keeps retrying; the OS assigns that port at `up`, so
/// there is no earlier value to guess.
fn resolve_gateway_routes_against_rows(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    rows: &[RunningComposeContainer],
) -> Result<Option<Vec<RegisteredGatewayRoute>>, RunnerError> {
    Ok(match observe_gateway_routes(repo_root, policy, rows)? {
        GatewayRoutes::Published(routes) => Some(routes),
        GatewayRoutes::Unpublished { .. } => None,
    })
}

enum GatewayRoutes<'a> {
    Published(Vec<RegisteredGatewayRoute>),
    Unpublished {
        route: &'a EffectiveDnsRoute,
        running: bool,
    },
}

fn unpublished_route_error(
    policy: &EffectiveContainerPolicy,
    route: &EffectiveDnsRoute,
) -> RunnerError {
    gateway_runtime_target_error(format!(
        "gateway route `{}` (service `{}`, selected port {}) published no host port",
        route.domain,
        route.service.as_deref().unwrap_or(&policy.primary_service),
        route
            .port
            .map_or_else(|| "automatic".to_owned(), |port| port.to_string()),
    ))
}

fn observe_gateway_routes<'a>(
    repo_root: &Path,
    policy: &'a EffectiveContainerPolicy,
    rows: &[RunningComposeContainer],
) -> Result<GatewayRoutes<'a>, RunnerError> {
    let mut routes = Vec::new();
    for dns_route in &policy.dns_routes {
        let target = if let Some(host_target) = dns_route.target_host.as_deref() {
            host_target.trim().to_owned()
        } else {
            let Some(host_port) = runtime_host_port_for_route(repo_root, policy, dns_route, rows)?
            else {
                let service_is_running = rows.iter().any(|row| {
                    row_matches_policy_project(row, repo_root, policy)
                        && row.status.lifecycle == ContainerLifecycle::Running
                        && dns_route
                            .service
                            .as_deref()
                            .is_none_or(|service| row.service.as_deref() == Some(service))
                });
                return Ok(GatewayRoutes::Unpublished {
                    route: dns_route,
                    running: service_is_running,
                });
            };
            format!("127.0.0.1:{host_port}")
        };
        routes.push(RegisteredGatewayRoute {
            domain: dns_route.domain.clone(),
            target: Some(target),
            dns_ip: None,
            tcp_port: None,
            tcp_target: None,
            tls: dns_route.tls,
            tls_exposure: None,
            service: dns_route.service.clone(),
            external_target: dns_route.target_host.is_some(),
        });
    }
    Ok(GatewayRoutes::Published(routes))
}

fn resolve_gateway_service_alias_routes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    allocate_if_missing: bool,
    runtime_rows: Option<&[RunningComposeContainer]>,
) -> Result<Vec<RegisteredGatewayRoute>, RunnerError> {
    if policy.service_aliases.is_empty() {
        return Ok(Vec::new());
    }
    let Some(base_domain) = project_base_domain(policy) else {
        return Ok(Vec::new());
    };
    let Some(loopback_ip) = checkout_loopback_ip(repo_root, allocate_if_missing)? else {
        return Ok(Vec::new());
    };
    let explicit_domains = policy
        .dns_routes
        .iter()
        .map(|route| route.domain.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    Ok(policy
        .service_aliases
        .iter()
        .filter(|alias| {
            let domain = format!("{}.{}", alias.domain_label, base_domain);
            !explicit_domains.contains(domain.as_str())
        })
        .map(|alias| {
            let tcp_target = runtime_rows
                .and_then(|rows| {
                    runtime_host_port_for_service_alias(repo_root, policy, rows, &alias.service)
                        .ok()
                        .flatten()
                })
                .map(|port| format!("127.0.0.1:{port}"));
            RegisteredGatewayRoute {
                domain: format!("{}.{}", alias.domain_label, base_domain),
                target: None,
                dns_ip: Some(loopback_ip),
                tcp_port: Some(alias.container_port),
                tcp_target,
                tls: false,
                tls_exposure: None,
                service: Some(alias.service.clone()),
                external_target: false,
            }
        })
        .collect())
}

fn resolve_gateway_shared_service_alias_routes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    allocate_if_missing: bool,
    project_alias_routes: &[RegisteredGatewayRoute],
) -> Result<Vec<RegisteredGatewayRoute>, RunnerError> {
    if policy.shared_services.is_empty() {
        return Ok(Vec::new());
    }
    let Some(base_domain) = project_base_domain(policy) else {
        return Ok(Vec::new());
    };
    let occupied_domains = occupied_service_alias_domains(policy, project_alias_routes);
    let mut routes = Vec::new();
    for shared in &policy.shared_services {
        let domain = format!("{}.{}", shared.domain_label, base_domain);
        if occupied_domains.contains(domain.as_str()) {
            continue;
        }
        let Some(loopback_ip) = checkout_loopback_ip(repo_root, allocate_if_missing)? else {
            continue;
        };
        routes.push(RegisteredGatewayRoute {
            domain,
            target: None,
            dns_ip: Some(loopback_ip),
            tcp_port: Some(shared.container_port),
            tcp_target: Some(format!("127.0.0.1:{}", shared.host_port)),
            tls: false,
            tls_exposure: None,
            service: Some(shared.service_name.clone()),
            external_target: false,
        });
    }
    Ok(routes)
}

fn runtime_host_port_for_route(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    dns_route: &EffectiveDnsRoute,
    rows: &[RunningComposeContainer],
) -> Result<Option<u16>, RunnerError> {
    let matching_rows: Vec<&RunningComposeContainer> = rows
        .iter()
        .filter(|row| row_matches_policy_project(row, repo_root, policy))
        .filter(|row| row.status.lifecycle == ContainerLifecycle::Running)
        .filter(|row| {
            dns_route
                .service
                .as_deref()
                .is_none_or(|service| row.service.as_deref() == Some(service))
        })
        .collect();
    if matching_rows.is_empty() {
        return Ok(None);
    }

    if let Some(selected_port) = dns_route.port {
        for row in &matching_rows {
            if let Some(host_port) = runtime_host_port_for_selected_port(row, selected_port)? {
                return Ok(Some(host_port));
            }
        }
    }

    for row in &matching_rows {
        if let Some(host_port) = first_runtime_http_host_port(row)? {
            return Ok(Some(host_port));
        }
    }

    Ok(None)
}

fn runtime_host_port_for_service_alias(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    rows: &[RunningComposeContainer],
    service: &str,
) -> Result<Option<u16>, RunnerError> {
    let selected_port = policy
        .service_aliases
        .iter()
        .find(|alias| alias.service == service)
        .map(|alias| alias.container_port)
        .ok_or_else(|| {
            gateway_runtime_target_error(format!(
                "container `{}` has no declared service alias for service `{service}`",
                policy.name
            ))
        })?;
    let matching_rows: Vec<&RunningComposeContainer> = rows
        .iter()
        .filter(|row| row_matches_policy_project(row, repo_root, policy))
        .filter(|row| row.service.as_deref() == Some(service))
        .collect();
    for row in &matching_rows {
        if let Some(host_port) = runtime_host_port_for_selected_port(row, selected_port)? {
            return Ok(Some(host_port));
        }
    }
    Ok(None)
}

fn runtime_host_port_for_selected_port(
    row: &RunningComposeContainer,
    selected_port: u16,
) -> Result<Option<u16>, RunnerError> {
    let mut container_match = None;
    for port in &row.ports {
        let binding = port.binding().map_err(gateway_route_shape_error)?;
        let (host_start, host_end) = binding.host;
        let (container_start, container_end) = binding.container;
        if host_start == selected_port && host_end == selected_port {
            return Ok(Some(host_start));
        }
        if (container_start..=container_end).contains(&selected_port) {
            let offset = selected_port - container_start;
            let host_port = host_start.saturating_add(offset);
            if host_port > host_end {
                continue;
            }
            if !binding.loopback_alias {
                return Ok(Some(host_port));
            }
            container_match = Some(host_port);
        }
    }
    Ok(container_match)
}

fn first_runtime_http_host_port(row: &RunningComposeContainer) -> Result<Option<u16>, RunnerError> {
    let mut first_binding = None;
    for port in &row.ports {
        let binding = port.binding().map_err(gateway_route_shape_error)?;
        if binding.loopback_alias {
            continue;
        }
        let (host_start, host_end) = binding.host;
        let (container_start, container_end) = binding.container;
        if host_start != host_end {
            continue;
        }
        if first_binding.is_none() {
            first_binding = Some(host_start);
        }
        if container_start == container_end
            && matches!(container_start, 80 | 3000 | 8025 | 9000 | 9001 | 9200)
        {
            return Ok(Some(host_start));
        }
    }
    Ok(first_binding)
}

fn validate_gateway_routes_against_rows(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    routes: &[RegisteredGatewayRoute],
    rows: &[RunningComposeContainer],
) -> Result<(), RunnerError> {
    for route in routes {
        if route.external_target {
            // The route declared `target_host` directly in the manifest, so it
            // points at a host listener owned by something outside the
            // container project (e.g. a sidecar autossh tunnel started from
            // the dev task). Skip the runtime-binding check — the next
            // validator covers host-listener collisions.
            continue;
        }
        let Some(target_port) = route
            .target
            .as_deref()
            .map(parse_target_host_port)
            .transpose()?
        else {
            continue;
        };
        if rows
            .iter()
            .filter(|row| row_matches_policy_project(row, repo_root, policy))
            .filter(|row| row_matches_route_service(row, route))
            .any(|row| row_publishes_host_port(row, target_port))
        {
            continue;
        }
        return Err(gateway_runtime_target_error(format!(
            "container `{}` selected gateway target `{}` for domain `{}` but no running container in project `{}`{} publishes host port {}; gateway registration refuses to target an unrelated runtime binding",
            policy.name,
            route.target.as_deref().unwrap_or("<dns-only>"),
            route.domain,
            policy.project_name,
            route
                .service
                .as_deref()
                .map(|service| format!(" service `{service}`"))
                .unwrap_or_default(),
            target_port
        )));
    }
    Ok(())
}

fn route_host_target(route: &RegisteredGatewayRoute) -> Option<&str> {
    route.target.as_deref().or(route.tcp_target.as_deref())
}

fn host_listener_refusal(
    policy: &EffectiveContainerPolicy,
    route: &RegisteredGatewayRoute,
    target_port: u16,
    listener_command: &str,
) -> RunnerError {
    gateway_runtime_target_error(format!(
        "container `{}` selected gateway target `{}` for domain `{}` but host port {} is already held by `{}`; gateway registration refuses to target an unrelated host listener",
        policy.name,
        route_host_target(route).unwrap_or("<dns-only>"),
        route.domain,
        target_port,
        listener_command
    ))
}

fn validate_gateway_routes_against_host_listeners(
    policy: &EffectiveContainerPolicy,
    routes: &[RegisteredGatewayRoute],
) -> Result<(), RunnerError> {
    for route in routes {
        if route.external_target {
            // `target_host` explicitly opts in to a host-side listener — that
            // is the whole point of the directive. Skip the safety check that
            // refuses to attach to host processes.
            continue;
        }
        let Some(target_port) = route_host_target(route)
            .map(parse_target_host_port)
            .transpose()?
        else {
            continue;
        };
        let Some(listener_command) = non_runtime_listener_for_port(target_port)? else {
            continue;
        };
        return Err(host_listener_refusal(
            policy,
            route,
            target_port,
            &listener_command,
        ));
    }
    Ok(())
}

fn parse_target_host_port(target: &str) -> Result<u16, RunnerError> {
    let port = target
        .rsplit(':')
        .next()
        .unwrap_or_default()
        .trim()
        .parse::<u16>()
        .map_err(|error| {
            gateway_route_shape_error(format!(
                "gateway route target `{target}` does not end in a valid host port: {error}"
            ))
        })?;
    Ok(port)
}

fn project_base_domain(policy: &EffectiveContainerPolicy) -> Option<String> {
    policy.dns_effective_base_domain()
}

/// The alias address this checkout's routes already answer with, or the
/// lowest pool address no route references. The route table is the only
/// record: nothing is written here, and the route write decides the address
/// that is actually registered.
fn checkout_loopback_ip(
    repo_root: &Path,
    allocate_if_missing: bool,
) -> Result<Option<std::net::Ipv4Addr>, RunnerError> {
    let mut table = load_desired_routes(&active_home(None)?)?;
    table.retain(|route| !crate::runner::gateway_client::desired::checkout_is_gone(&route.project));
    let project_path = repo_root.display().to_string();
    if let Some(address) = checkout_address(&table, &project_path) {
        return Ok(Some(address));
    }
    if !allocate_if_missing {
        return Ok(None);
    }
    claim_address(&table, &project_path)
        .map(Some)
        .map_err(|error| gateway_loopback_error("allocation", error.to_string()))
}

fn occupied_service_alias_domains<'a>(
    policy: &'a EffectiveContainerPolicy,
    project_alias_routes: &'a [RegisteredGatewayRoute],
) -> std::collections::BTreeSet<&'a str> {
    let mut occupied = policy
        .dns_routes
        .iter()
        .map(|route| route.domain.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for route in project_alias_routes {
        occupied.insert(route.domain.as_str());
    }
    occupied
}

fn expected_project_alias_route_count(policy: &EffectiveContainerPolicy) -> usize {
    let explicit_domains = policy
        .dns_routes
        .iter()
        .map(|route| route.domain.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    let Some(base_domain) = project_base_domain(policy) else {
        return 0;
    };
    policy
        .service_aliases
        .iter()
        .filter(|alias| {
            let domain = format!("{}.{}", alias.domain_label, base_domain);
            !explicit_domains.contains(domain.as_str())
        })
        .count()
}

fn expected_shared_service_alias_route_count(
    policy: &EffectiveContainerPolicy,
    project_alias_routes: &[RegisteredGatewayRoute],
) -> usize {
    let Some(base_domain) = project_base_domain(policy) else {
        return 0;
    };
    let occupied_domains = occupied_service_alias_domains(policy, project_alias_routes);
    policy
        .shared_services
        .iter()
        .filter(|shared| {
            let domain = format!("{}.{}", shared.domain_label, base_domain);
            !occupied_domains.contains(domain.as_str())
        })
        .count()
}

fn row_matches_policy_project(
    row: &RunningComposeContainer,
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> bool {
    row.project_name.as_deref() == Some(policy.project_name.as_str())
        && row.working_dir.as_deref().is_none_or(|working_dir| {
            effigy_runtime::read::working_dir_belongs_to_repo(working_dir, repo_root)
        })
}

fn row_publishes_host_port(row: &RunningComposeContainer, target_port: u16) -> bool {
    row.ports.iter().any(|port| {
        port.binding()
            .is_ok_and(|binding| (binding.host.0..=binding.host.1).contains(&target_port))
    })
}

fn row_matches_route_service(
    row: &RunningComposeContainer,
    route: &RegisteredGatewayRoute,
) -> bool {
    route
        .service
        .as_deref()
        .is_none_or(|service| row.service.as_deref() == Some(service))
}

fn gateway_route_shape_error(detail: impl std::fmt::Display) -> RunnerError {
    RunnerError::gateway_route_shape("validation", detail.to_string())
}

#[cfg(test)]
fn parse_published_host_port_range(raw: &str) -> Result<(u16, u16), RunnerError> {
    parse_runtime_port_binding_range(raw).map(|(host, _)| host)
}

#[cfg(test)]
type PortRange = (u16, u16);

#[cfg(test)]
fn parse_runtime_port_binding_range(raw: &str) -> Result<(PortRange, PortRange), RunnerError> {
    PublishedPort::from(raw)
        .binding()
        .map(|binding| (binding.host, binding.container))
        .map_err(gateway_route_shape_error)
}

fn non_runtime_listener_for_port(port: u16) -> Result<Option<String>, RunnerError> {
    let output = Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN"])
        .output();
    let Ok(output) = output else {
        return Ok(None);
    };
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
    {
        let mut fields = line.split_whitespace();
        let command = fields.next().unwrap_or_default().trim();
        let pid = fields.next().and_then(|raw| raw.parse::<u32>().ok());
        if command.is_empty() {
            continue;
        }
        let full_command = pid
            .and_then(effigy_process::process_command_line)
            .unwrap_or_else(|| command.to_owned());
        if !listener_command_looks_runtime_managed(&full_command) {
            return Ok(Some(command.to_owned()));
        }
    }
    Ok(None)
}

fn listener_command_looks_runtime_managed(command: &str) -> bool {
    effigy_containers::policy::ports::listener_command_looks_runtime_managed(command)
}

#[cfg(test)]
mod tests;
