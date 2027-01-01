//! Whole-environment handover between a checkout's own container
//! environments.
//!
//! Starting one environment while another environment of the same checkout
//! and scope is live is one safe handover: `up` first preflights everything
//! that can refuse (route claims and loopback allocation here; manifest,
//! policy, ownership and backend validation earlier in preparation), then
//! brings every conflicting environment down with the ordinary
//! `container down` semantics — host processes and listeners stopped, routes
//! withdrawn, containers stopped, volumes kept — and finally starts the
//! requested environment. A handover never refuses because a same-checkout
//! environment is live: it refuses only when stopping that environment itself
//! fails, and it records the handover so the stopped environment's own `up`
//! restarts it instead of refusing an unknown partial state.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::runner::gateway_client::{
    desired::{load_desired_routes, lookup_route, DesiredRoute},
    paths::active_home,
};
use effigy_containers::exec::{
    ensure_borrowed_data_volumes_with_dispositions,
    list_running_compose_containers_for_policy_with_deadline,
    list_running_compose_containers_for_project_with_deadline,
    verify_compose_volume_reuse_with_policy, UpVolumeDisposition, VolumeReusePolicy,
};
use effigy_containers::{
    load_container_policy, plan_volume_data_handover, ContainerAction, EffectiveContainerPolicy,
};

use super::gateway_registration::{
    declared_route_claims, managed_listener_owner_environment, preflight_route_claims,
};
use crate::runner::environment;
use crate::runner::error::RunnerError;
use effigy_containers::environment::Operation;

const ENVIRONMENT_INSPECTION_TIMEOUT: Duration = Duration::from_secs(15);

/// One live environment of this checkout that must come down before the
/// requested environment starts.
pub(super) struct PendingHandover {
    /// The peer environment's manifest name.
    environment: String,
    /// The peer environment's resolved policy in this checkout and scope.
    policy: EffectiveContainerPolicy,
    /// The requested environment's gateway domains the peer holds live.
    domains: Vec<String>,
    /// Whether the pair shares data volumes through `data_from`.
    data_from: bool,
}

impl PendingHandover {
    /// What the handover moves, for the one-line note and the record.
    fn summary(&self) -> String {
        let mut reasons = Vec::new();
        if self.data_from {
            reasons.push("shared data services (data_from)".to_owned());
        }
        if !self.domains.is_empty() {
            reasons.push(format!("gateway domains {}", self.domains.join(", ")));
        }
        reasons.join(" and ")
    }
}

/// Hand over every live environment of this checkout that conflicts with
/// `policy`, returning one note line per handover that ran.
///
/// The preflight resolves every refusal before the first effect: a route
/// claim this checkout may not take (foreign checkout, scope or source), a
/// peer that cannot be inspected, or a conflicting environment whose policy
/// cannot be resolved for a clean stop. Only a failure while stopping a peer
/// refuses after effects have begun, and it leaves that peer recoverable by
/// its own `up` or `down`.
pub(super) struct HandoverOutcome {
    pub(super) notes: Vec<String>,
    pub(super) borrowed_volume_dispositions: BTreeMap<String, UpVolumeDisposition>,
}

#[cfg(test)]
pub(super) fn hand_over_conflicting_environments<G>(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    deregister_gateway_routes: impl Fn(
        &EffectiveContainerPolicy,
    ) -> Result<G, effigy_runtime::EffigyRuntimeError>,
) -> Result<Vec<String>, RunnerError>
where
    G: Into<effigy_runtime::write::GatewayWithdrawalReport>,
{
    hand_over_conflicting_environments_with_volume_policy(
        repo_root,
        policy,
        VolumeReusePolicy::AllowExisting,
        deregister_gateway_routes,
    )
    .map(|outcome| outcome.notes)
}

pub(super) fn hand_over_conflicting_environments_with_volume_policy<G>(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    reuse_policy: VolumeReusePolicy,
    deregister_gateway_routes: impl Fn(
        &EffectiveContainerPolicy,
    ) -> Result<G, effigy_runtime::EffigyRuntimeError>,
) -> Result<HandoverOutcome, RunnerError>
where
    G: Into<effigy_runtime::write::GatewayWithdrawalReport>,
{
    verify_compose_volume_reuse_with_policy(repo_root, policy, reuse_policy)?;
    // Foreign route claims and loopback exhaustion refuse here, before any
    // effect, exactly as the later registration would.
    let listener_conflicts = preflight_route_claims(repo_root, policy)?;
    let data_peers: Vec<String> = plan_volume_data_handover(policy)
        .into_iter()
        .map(|handover| handover.environment)
        .collect();
    let route_table = SameCheckoutRoutes::load(repo_root)?;
    let mut targets = BTreeMap::<String, PendingHandover>::new();
    let mut narrow_stop_fallback = false;

    // 1. `data_from` pairs: a live peer must come down whole, so its shared
    //    data services stop with the rest of it instead of a services-only
    //    stop.
    for peer in &data_peers {
        if peer == &policy.name {
            continue;
        }
        match load_container_policy(repo_root, Some(peer)) {
            Ok(peer_policy) => {
                if environment_is_live(repo_root, &peer_policy, route_table.as_ref())? {
                    targets.insert(
                        peer.clone(),
                        PendingHandover {
                            environment: peer.clone(),
                            policy: peer_policy,
                            domains: Vec::new(),
                            data_from: true,
                        },
                    );
                }
            }
            // A peer whose policy cannot be resolved keeps the previous
            // behavior: its still-running shared data services stop narrowly,
            // and a failed stop refuses as before.
            Err(_) => narrow_stop_fallback = true,
        }
    }

    // 2. Live managed-listener routes standing on this environment's claimed
    //    domains: the owner environment comes down instead of refusing the
    //    claim.
    for conflict in listener_conflicts {
        if conflict.environment == policy.name {
            continue;
        }
        if let Some(target) = targets.get_mut(&conflict.environment) {
            if !target.domains.contains(&conflict.domain) {
                target.domains.push(conflict.domain);
            }
            continue;
        }
        let peer_policy =
            load_container_policy(repo_root, Some(&conflict.environment)).map_err(|error| {
                RunnerError::task_invocation(format!(
                    "cannot hand over environment `{}`, which holds gateway domain `{}`: {error}",
                    conflict.environment, conflict.domain
                ))
            })?;
        targets.insert(
            conflict.environment.clone(),
            PendingHandover {
                environment: conflict.environment.clone(),
                domains: vec![conflict.domain],
                data_from: data_peers.iter().any(|peer| peer == &conflict.environment),
                policy: peer_policy,
            },
        );
    }

    // 3. Any other live environment of this checkout whose declared claims
    //    collide with this environment's claims (for example two plain
    //    container environments sharing one domain). Two environments backed
    //    by the same shared-service project never collide on that domain.
    for name in declared_environment_names(repo_root, policy)? {
        if targets.contains_key(&name) {
            continue;
        }
        let Ok(peer_policy) = load_container_policy(repo_root, Some(&name)) else {
            continue;
        };
        if !environment_is_live(repo_root, &peer_policy, route_table.as_ref())? {
            continue;
        }
        let domains = colliding_domains(policy, &peer_policy);
        if domains.is_empty() {
            continue;
        }
        let data_from = data_peers.iter().any(|peer| peer == &name);
        targets.insert(
            name.clone(),
            PendingHandover {
                environment: name,
                domains,
                data_from,
                policy: peer_policy,
            },
        );
    }

    // The borrowing environment's volumes must exist before Compose resolves
    // its `external` entries; creation is idempotent and never touches an
    // existing volume's data.
    let borrowed_volume_dispositions =
        ensure_borrowed_data_volumes_with_dispositions(repo_root, policy)?;

    let mut notes = Vec::new();
    for target in targets.values() {
        notes.extend(execute_handover(
            repo_root,
            target,
            &policy.name,
            &deregister_gateway_routes,
        )?);
    }
    if narrow_stop_fallback {
        notes.extend(stop_peer_data_services(repo_root, policy)?);
    }
    Ok(HandoverOutcome {
        notes,
        borrowed_volume_dispositions,
    })
}

/// Gateway domains both environments claim, excluding domains backed by the
/// same shared-service project.
fn colliding_domains(
    policy: &EffectiveContainerPolicy,
    peer_policy: &EffectiveContainerPolicy,
) -> Vec<String> {
    let own = declared_route_claims(policy);
    let peer = declared_route_claims(peer_policy);
    let mut domains = Vec::new();
    for claim in &peer {
        // Two environments backed by the same shared-service project never
        // conflict on that domain; every other co-claim does.
        let mirrored = own.iter().any(|own_claim| {
            own_claim.domain == claim.domain
                && !matches!(
                    (own_claim.shared_project.as_deref(), claim.shared_project.as_deref()),
                    (Some(own_project), Some(claim_project)) if own_project == claim_project
                )
        });
        if mirrored && !domains.contains(&claim.domain) {
            domains.push(claim.domain.clone());
        }
    }
    domains
}

fn declared_environment_names(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Vec<String>, RunnerError> {
    let declared =
        effigy_manifest::load_task_manifest_with_inspection(&repo_root.join("effigy.toml"))
            .map_err(|_| RunnerError::task_invocation("container manifest unavailable"))?;
    Ok(declared
        .manifest
        .containers
        .iter()
        .flat_map(|containers| containers.environments.keys().cloned())
        .filter(|name| name != &policy.name)
        .collect())
}

/// Read-only view of the checkout's route table for liveness questions.
struct SameCheckoutRoutes {
    table: Vec<DesiredRoute>,
    project_path: String,
}

impl SameCheckoutRoutes {
    fn load(repo_root: &Path) -> Result<Option<Self>, RunnerError> {
        let project_path = repo_root.display().to_string();
        let table = load_desired_routes(&active_home(None)?)?;
        Ok(Some(Self {
            table,
            project_path,
        }))
    }

    /// Whether any of the environment's claimed domains is held by a live
    /// managed listener owned by that same environment.
    fn holds_live_listener(&self, policy: &EffectiveContainerPolicy) -> Result<bool, RunnerError> {
        for claim in declared_route_claims(policy) {
            let Some(route) = lookup_route(&self.table, &claim.domain) else {
                continue;
            };
            if route.project != self.project_path {
                continue;
            }
            let Some(owner) = route.listener_owner() else {
                continue;
            };
            if managed_listener_owner_environment(&owner.owner).as_deref()
                == Some(policy.name.as_str())
                && owner.answers()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Whether an environment is live: running Compose services or a live managed
/// listener route it owns. An environment that cannot be inspected refuses
/// the handover before any effect.
fn environment_is_live(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    routes: Option<&SameCheckoutRoutes>,
) -> Result<bool, RunnerError> {
    let deadline = Instant::now() + ENVIRONMENT_INSPECTION_TIMEOUT;
    let rows =
        list_running_compose_containers_for_policy_with_deadline(repo_root, policy, Some(deadline))
            .map_err(|error| {
                RunnerError::task_invocation(format!(
                    "cannot inspect environment `{}` before handover: {error}",
                    policy.name
                ))
            })?;
    if rows
        .iter()
        .any(|row| !row.oneoff && row.status.is_running())
    {
        return Ok(true);
    }
    routes.map_or(Ok(false), |routes| routes.holds_live_listener(policy))
}

/// Stop each peer environment's shared data services that are still running,
/// for peers whose own policy cannot be resolved for a whole-environment
/// handover. Stopping is a `compose stop` against the peer's project; a
/// failure refuses the activation instead of racing for the volumes. Returns
/// one note line per handover that actually moved a running service.
pub(super) fn stop_peer_data_services(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Vec<String>, RunnerError> {
    let mut notes = Vec::new();
    for handover in plan_volume_data_handover(policy) {
        let running = list_running_compose_containers_for_project_with_deadline(
            repo_root,
            policy,
            &handover.project_name,
            Some(Instant::now() + ENVIRONMENT_INSPECTION_TIMEOUT),
        )
        .map_err(|error| {
            RunnerError::task_invocation(format!(
                "cannot inspect `{}` data services before handover: {error}",
                handover.environment
            ))
        })?;
        let active = running
            .iter()
            .filter(|row| !row.oneoff)
            .filter(|row| row.status.is_running())
            .filter_map(|row| row.service.clone())
            .filter(|service| handover.services.contains(service))
            .collect::<std::collections::BTreeSet<_>>();
        if active.is_empty() {
            continue;
        }
        let services = active.into_iter().collect::<Vec<_>>();
        let mut tail = vec![std::ffi::OsString::from("stop")];
        tail.extend(services.iter().map(std::ffi::OsString::from));
        let stop_plan = effigy_runtime::container_manager::compose_invocation_plan_for_project(
            repo_root,
            policy,
            &handover.project_name,
            tail,
            ContainerAction::Shutdown,
            "docker compose stop",
        )
        .map_err(RunnerError::from)?;
        // The narrow stop is still the peer's transition: it refuses while
        // any run holds the peer (R4).
        environment::stop_peer(
            repo_root,
            policy,
            &handover.environment,
            &handover.project_name,
            |_| {
                effigy_runtime::signals::run_compose_plan_capture(&stop_plan)
                    .map(|_| ())
                    .map_err(|error| {
                        RunnerError::task_invocation(format!(
                            "cannot hand over {} data service{} of `{}` (project `{}`): {error}",
                            services.join(", "),
                            if services.len() == 1 { "" } else { "s" },
                            handover.environment,
                            handover.project_name
                        ))
                    })
            },
        )?;
        notes.push(handover.note);
    }
    Ok(notes)
}

/// End every live managed run that holds `environment` (contract 053 §4:
/// the environment record's holders), through the same kernel stop path as
/// `effigy <task> stop`. A failure refuses before the handover's transition;
/// the stop already requested settles or fails on its own. The run's whole
/// settle, including its own stop of the environment, finishes first.
fn end_headless_managed_owners(
    repo_root: &Path,
    target: &PendingHandover,
) -> Result<Vec<String>, RunnerError> {
    let holding = match environment::record(&target.policy) {
        Some(record) => match record.holders {
            effigy_kernel::observe::Observed::Verified(holders, _) => {
                holders.into_iter().map(|holder| holder.run).collect()
            }
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    let mut notes = Vec::new();
    for holder in crate::runner::task_engine::live_holders(repo_root) {
        let Some(run) = holder.managed_run.as_ref().and(holder.run) else {
            continue;
        };
        if !holding.contains(&run) {
            continue;
        }
        let label = holder.scope_label();
        let owning_checkout = holder.checkout_root.as_deref().ok_or_else(|| {
            RunnerError::task_invocation("managed holder has no verified owning checkout")
        })?;
        crate::runner::managed_run::stop_run(owning_checkout, run).map_err(|error| {
            RunnerError::task_invocation(format!(
                "cannot hand over environment `{}`: failed to end managed run {run} (`{label}`) holding it: {error}. The stop the handover requested is already in progress and settles or fails on its own; environment `{}` stays in a state its own `effigy container up` or `effigy container down` recovers",
                target.environment, target.environment,
            ))
        })?;
        notes.push(format!(
            "[handover] ended managed run {run} (`{label}`) holding environment `{}`",
            target.environment,
        ));
    }
    Ok(notes)
}

/// Bring one environment down with the ordinary `container down` semantics:
/// host processes and managed listeners stopped, gateway routes withdrawn,
/// Compose containers stopped, all volumes kept. Live managed owners bound
/// to it end first through their own stop; the stop itself is one handover
/// transition of the peer, refused while any other run still holds it.
fn execute_handover<G>(
    repo_root: &Path,
    target: &PendingHandover,
    _stopped_by: &str,
    deregister_gateway_routes: &impl Fn(
        &EffectiveContainerPolicy,
    ) -> Result<G, effigy_runtime::EffigyRuntimeError>,
) -> Result<Vec<String>, RunnerError>
where
    G: Into<effigy_runtime::write::GatewayWithdrawalReport>,
{
    let detail = target.summary();
    let note = format!(
        "[handover] stopping environment `{}` (host processes, routes and containers; data kept){}",
        target.environment,
        if detail.is_empty() {
            String::new()
        } else {
            format!(" for {detail}")
        },
    );
    // Holders settle themselves: every live headless managed owner bound to
    // the losing environment ends through its own stop before the handover's
    // transition asks for a permit.
    let owner_notes = end_headless_managed_owners(repo_root, target)?;
    let ordinary_down = || {
        effigy_runtime::write::run_container_down(
            repo_root,
            Some(&target.environment),
            false,
            false,
            deregister_gateway_routes,
            environment::down_hook(Operation::Handover, None),
        )
        .map(|_| ())
    };
    // The owners' cascades already brought the environment down through
    // their own stop transitions. Withdraw any routes an inline cascade could
    // not (it stops Compose only), then verify instead of racing a second
    // down; a live remainder still takes the handover transition.
    let down_result = if owner_notes.is_empty() {
        ordinary_down()
    } else {
        let _ = deregister_gateway_routes(&target.policy)?;
        let routes = SameCheckoutRoutes::load(repo_root)?;
        match environment_is_live(repo_root, &target.policy, routes.as_ref()) {
            Ok(false) => Ok(()),
            _ => ordinary_down(),
        }
    };
    down_result.map_err(|error| {
        RunnerError::task_invocation(format!(
            "{note} failed: {error}. Environment `{}` stays in a state its own `effigy container up` or `effigy container down` recovers from",
            target.environment
        ))
    })?;
    let mut notes = vec![note];
    notes.extend(owner_notes);
    Ok(notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract_test_support::EnvGuard;
    use crate::runner::gateway_client::desired::{
        upsert_desired_routes, ManagedListenerRouteOwner,
    };
    use crate::runner::gateway_client::paths::set_test_gateway_home;
    use effigy_containers::EffectiveDnsRoute;
    use effigy_manifest::{
        ManifestContainerDriver, ManifestContainerSecretDelivery, ManifestContainerShutdownMode,
        ManifestContainerStartup,
    };
    use std::fs;
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// Two plain container environments, `stack` and `web`, with a fake
    /// `docker` that reports no running rows and logs every invocation.
    struct RouteFixture {
        _temp: tempfile::TempDir,
        repo_root: PathBuf,
        parent: PathBuf,
        _env: EnvGuard,
        _gateway_home: crate::runner::gateway_client::paths::TestGatewayHomeGuard,
    }

    impl RouteFixture {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;

            let temp = tempfile::tempdir().expect("temporary fixture root");
            let parent = temp.path().canonicalize().expect("canonical fixture root");
            let repo_root = parent.join("repo");
            fs::create_dir_all(&repo_root).expect("mkdir repo");
            fs::write(
                repo_root.join("effigy.toml"),
                r#"
[containers]
default = "stack"

[containers.stack]
primary_service = "app"
project_name = "acme-stack"
compose_file = "compose.yml"

[containers.stack.dns]
routes = [{ domain = "switch.test", tls = false, port = 80, service = "app" }]

[containers.web]
primary_service = "app"
project_name = "acme-web"
compose_file = "compose.yml"

[[containers.web.host_processes]]
name = "front"
run = "true"
restart = "never"

[containers.web.host_processes.listener]
bind = "127.0.0.1:0"

[containers.web.host_processes.listener.readiness]
path = "/health"
status = 200

[containers.web.host_processes.listener.route]
domain = "switch.test"
"#,
            )
            .expect("write manifest");
            fs::write(
                repo_root.join("compose.yml"),
                "services:\n  app:\n    image: alpine:latest\n",
            )
            .expect("write compose");

            let bin = parent.join("bin");
            fs::create_dir_all(&bin).expect("mkdir bin");
            let docker = bin.join("docker");
            fs::write(
                &docker,
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$EFFIGY_TEST_DOCKER_LOG\"\nfor arg in \"$@\"; do\n  if [ \"$arg\" = \"--format\" ]; then\n    exit 0\n  fi\ndone\nexit 0\n",
            )
            .expect("write fake docker");
            let mut perms = fs::metadata(&docker)
                .expect("stat fake docker")
                .permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&docker, perms).expect("chmod fake docker");
            let colima = bin.join("colima");
            fs::write(&colima, "#!/bin/sh\nexit 0\n").expect("write fake colima");
            let mut perms = fs::metadata(&colima)
                .expect("stat fake colima")
                .permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&colima, perms).expect("chmod fake colima");

            let home = parent.join("home");
            fs::create_dir_all(&home).expect("mkdir fake home");
            let path = std::env::join_paths(
                std::env::split_paths(&bin).chain(
                    ["/usr/bin", "/bin", "/usr/sbin", "/sbin"]
                        .into_iter()
                        .map(PathBuf::from),
                ),
            )
            .expect("fixture path");
            let env = EnvGuard::set_many(&[
                ("PATH", Some(path.display().to_string())),
                ("HOME", Some(home.display().to_string())),
                ("DOCKER_HOST", Some("tcp://127.0.0.1:1".to_owned())),
                ("EFFIGY_COMPOSE_BACKEND", Some("docker".to_owned())),
                (
                    "EFFIGY_TEST_DOCKER_LOG",
                    Some(parent.join("docker.log").display().to_string()),
                ),
            ]);
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(parent.join("gateway-home"))
                .expect("private gateway home");
            let gateway_home = set_test_gateway_home(&parent.join("gateway-home"));
            RouteFixture {
                _temp: temp,
                repo_root,
                parent,
                _env: env,
                _gateway_home: gateway_home,
            }
        }

        fn policy(&self, name: &str) -> EffectiveContainerPolicy {
            crate::runner::test_support::load_fixture_policy(&self.repo_root, Some(name))
                .expect("fixture policy")
        }

        fn docker_log(&self) -> String {
            fs::read_to_string(self.parent.join("docker.log")).unwrap_or_default()
        }

        fn route_home(&self) -> PathBuf {
            active_home(None).expect("gateway home")
        }
    }

    /// Publish a live managed-listener route for the `web` environment on
    /// `switch.test`, owned by this test process with a real loopback socket,
    /// so the production liveness check finds it answering.
    fn register_live_web_listener(fixture: &RouteFixture) -> TcpListener {
        register_live_listener(fixture, "web")
    }

    fn register_live_listener(fixture: &RouteFixture, environment: &str) -> TcpListener {
        let checkout = fixture.repo_root.display().to_string();
        let listener = TcpListener::bind("127.0.0.1:0").expect("live listener fixture");
        let address = listener.local_addr().expect("live listener address");
        let owner = ManagedListenerRouteOwner {
            owner: format!("{checkout}|{environment}|front"),
            runtime_generation: "runtime-1".to_owned(),
            generation: "child-live".to_owned(),
            address: address.to_string(),
            route_tls: false,
        };
        let route = DesiredRoute {
            managed_listener: Some(serde_json::json!(owner)),
            ..DesiredRoute::http("switch.test", &address.to_string(), &checkout, "task")
        };
        upsert_desired_routes(&fixture.route_home(), &[route])
            .expect("register live listener route");
        listener
    }

    /// Empty Compose inventory cannot strand an owned route, or grant a
    /// stopped environment authority over a live/foreign successor route.
    #[test]
    fn empty_backend_stop_withdraws_owned_routes_and_preserves_successors() {
        use super::super::gateway_registration::{
            deregister_gateway_routes_for_container, mark_owned,
        };
        for case in ["owned", "live", "foreign"] {
            let fixture = RouteFixture::new();
            fs::write(
                fixture.repo_root.join("compose.yml"),
                "services:\n  app:\n    image: alpine:latest\n    ports: ['8100:80']\n",
            )
            .unwrap();
            let policy = fixture.policy("stack");
            let foreign = fixture.parent.join("foreign");
            fs::create_dir_all(&foreign).unwrap();
            let listener = if case == "live" {
                Some(register_live_web_listener(&fixture))
            } else {
                None
            };
            if case != "live" {
                upsert_desired_routes(
                    &fixture.route_home(),
                    &[mark_owned(
                        DesiredRoute {
                            target: Some("127.0.0.1:8100".into()),
                            ..DesiredRoute::new(
                                "switch.test",
                                if case == "foreign" {
                                    foreign.to_str().unwrap()
                                } else {
                                    policy.repo_root.to_str().unwrap()
                                },
                                "container",
                            )
                        },
                        &policy.name,
                    )],
                )
                .unwrap();
            }
            effigy_runtime::write::run_container_down(
                &fixture.repo_root,
                Some("stack"),
                false,
                false,
                |policy| {
                    deregister_gateway_routes_for_container(policy).map_err(|error| {
                        effigy_runtime::EffigyRuntimeError::task_invocation(error.to_string())
                    })
                },
                |_, _, effect| {
                    effect(&effigy_ui::steps::ProgressSource::waiting_for(
                        "the test backend to stop",
                    ))?;
                    Ok(effigy_runtime::write::BargeLeaseReturn::Unmanaged)
                },
            )
            .expect("ordinary stop");
            let table = load_desired_routes(&fixture.route_home()).unwrap();
            match case {
                "owned" => assert!(table
                    .iter()
                    .find(|route| route.domain == "switch.test")
                    .is_none()),
                "live" => {
                    let route = lookup_route(&table, "switch.test").expect("live sibling route");
                    assert!(route.listener_owner().is_some());
                    assert!(
                        std::net::TcpStream::connect(listener.unwrap().local_addr().unwrap())
                            .is_ok(),
                        "the sibling listener still answers"
                    );
                }
                "foreign" => assert_eq!(
                    table
                        .iter()
                        .find(|route| route.domain == "switch.test")
                        .unwrap()
                        .project,
                    foreign.display().to_string()
                ),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn shared_data_bytes_survive_replacement_and_stack_hybrid_handover() {
        use crate::runner::container_command::{
            gateway_registration::deregister_gateway_routes_for_container,
            support::ensure_shared_services_running,
        };
        use std::ffi::OsString;

        let fixture = RouteFixture::new();
        let mut manifest = "[containers]\ndefault = \"stack\"\n".to_owned();
        for env in ["stack", "hybrid"] {
            let borrowing = if env == "hybrid" {
                "data_from = \"stack\"\n"
            } else {
                ""
            };
            manifest.push_str(&format!(
                r#"
[containers.{env}]
primary_service = "app"
working_dir = "/workspace"
{borrowing}
[containers.{env}.dns]
routes = [{{ domain = "switch.test", tls = false, port = 80, service = "app" }}]
[containers.{env}.services.app]
catalog = "php-fpm"
version = "8.3"
[containers.{env}.services.mysql]
catalog = "mariadb"
version = "10.11"
shared = true
"#
            ));
        }
        fs::write(fixture.repo_root.join("effigy.toml"), manifest).unwrap();
        let stack = crate::runner::test_support::load_fixture_policy_for_creation(
            &fixture.repo_root,
            Some("stack"),
        )
        .unwrap()
        .0;
        let hybrid = crate::runner::test_support::load_fixture_policy_for_creation(
            &fixture.repo_root,
            Some("hybrid"),
        )
        .unwrap()
        .0;
        assert_eq!(hybrid.data_from.as_deref(), Some("stack"));
        let shared = &stack.shared_services[0];
        assert_eq!(shared.project_name, hybrid.shared_services[0].project_name);
        assert_eq!(
            shared.render_digest,
            hybrid.shared_services[0].render_digest
        );
        let old = shared
            .compose_file
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("previous-render");
        fs::create_dir_all(old).unwrap();
        let volume = fixture.parent.join("shared-mariadb-data");
        fs::create_dir(&volume).unwrap();
        let captures: [(&str, &[u8]); 2] = [
            ("rows", b"account=840\0balance=123.45\n"),
            ("seed.sql", b"INSERT INTO captures VALUES (840, 'kept');\n"),
        ];
        for (name, bytes) in captures {
            fs::write(volume.join(name), bytes).unwrap();
        }
        let digest = fixture.parent.join("shared-render");
        fs::write(&digest, "previous-render").unwrap();
        let borrowed = fixture.parent.join("borrowed-volume-metadata");
        fs::create_dir(&borrowed).unwrap();
        // Model the volume-destroying operations, not just their logged shape.
        // Container replacement and ordinary environment down retain the bytes.
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
case " $* " in
  *' volume rm '*|*' down -v '*|*' down --volumes '*|*' rm -f -v '*) rm -rf '{volume}' ;;
  *' volume ls --quiet '*) for path in '{borrowed}'/*; do
      [ ! -f "$path" ] || printf '%s\n' "${{path##*/}}"
    done ;;
  *' volume create '*) for name do :; done
    printf '{{"Name":"%s","Labels":{{"com.effigy.repo-root":"{checkout}"}}}}' "$name" > '{borrowed}'/"$name" ;;
  *' volume inspect '*) printf '['
    separator=''
    for name do
      if [ -f '{borrowed}'/"$name" ]; then
        printf '%s' "$separator"
        /bin/cat '{borrowed}'/"$name"
        separator=','
      fi
    done
    printf ']\n' ;;
  *com.effigy.shared-render*) printf 'shared-db\tUp 1 minute\t%s\t{project}\tmysql\n' "$(cat '{digest}')" ;;
  *' up '*) case " $* " in *' -p {project} '*|*' --project-name {project} '*) printf '%s' '{render}' > '{digest}' ;; esac ;;
esac
"#,
            log = fixture.parent.join("docker.log").display(),
            volume = volume.display(),
            digest = digest.display(),
            borrowed = borrowed.display(),
            checkout = stack.repo_root.display(),
            project = shared.project_name,
            render = shared.render_digest
        );
        fs::write(fixture.parent.join("bin/docker"), script).unwrap();
        let assert_data = || {
            for (name, bytes) in captures {
                assert_eq!(fs::read(volume.join(name)).unwrap(), bytes, "{name}");
            }
        };
        let apply = |policy: &EffectiveContainerPolicy| {
            environment::reconcile(
                &fixture.repo_root,
                policy,
                effigy_containers::environment::Retention::Persistent,
                || {
                    effigy_containers::exec::run_compose_capture(
                        &fixture.repo_root,
                        policy,
                        &[OsString::from("up"), OsString::from("-d")],
                        "start handover target",
                    )
                    .map(|_| ())
                    .map_err(|error| {
                        effigy_containers::environment::BackendError::Uncertain(error.to_string())
                    })
                },
            )
            .unwrap();
            effigy_containers::environment::activate(
                &environment::context(&fixture.repo_root).unwrap(),
                &environment::env_ref(policy).unwrap(),
                &[],
            )
            .unwrap();
        };
        let notes = ensure_shared_services_running(&stack).unwrap();
        assert!(notes[0].contains("replaced shared mysql"));
        assert_eq!(fs::read_to_string(&digest).unwrap(), shared.render_digest);
        assert_data();
        apply(&stack);
        for (loser, winner) in [(&stack, &hybrid), (&hybrid, &stack)] {
            let _listener = register_live_listener(&fixture, &loser.name);
            ensure_shared_services_running(winner).unwrap();
            let notes = hand_over_conflicting_environments(&fixture.repo_root, winner, |policy| {
                deregister_gateway_routes_for_container(policy).map_err(|error| {
                    effigy_runtime::EffigyRuntimeError::task_invocation(error.to_string())
                })
            })
            .unwrap();
            assert_eq!(notes.len(), 1);
            assert!(notes[0].contains(&format!("stopping environment `{}`", loser.name)));
            assert!(
                fixture.docker_log().lines().any(|line| {
                    line.contains(&format!("-p {} down", loser.project_name))
                        || (line.contains(&format!("--project-name {}", loser.project_name))
                            && line.contains(" down"))
                }),
                "handover must actually stop {}",
                loser.name
            );
            assert_data();
            apply(winner);
            assert_data();
        }
        let log = fixture.docker_log();
        assert!(
            log.contains("stop shared-db") && log.contains("rm -f shared-db"),
            "{log}"
        );
        assert!(
            !log.lines()
                .any(|line| line.contains(&format!("-p {} down", shared.project_name))),
            "{log}"
        );
        // Negative control: the same adapter's destructive volume operation
        // really removes the stored bytes in this fixture.
        effigy_containers::exec::run_runtime_command_capture_for_policy_with_timeout(
            &fixture.repo_root,
            &stack,
            &["volume", "rm", "shared-mariadb-data"].map(OsString::from),
            "fixture destructive control",
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(!volume.exists());
    }

    #[test]
    fn live_sibling_listener_hands_its_environment_over() {
        let fixture = RouteFixture::new();
        let _listener = register_live_web_listener(&fixture);
        let stack = fixture.policy("stack");
        let withdrawn = Arc::new(Mutex::new(Vec::new()));
        let sink = withdrawn.clone();

        let notes = hand_over_conflicting_environments(&fixture.repo_root, &stack, move |policy| {
            sink.lock().expect("sink lock").push(policy.name.clone());
            Ok(Vec::new())
        })
        .expect("the live sibling hands over instead of refusing");

        assert_eq!(notes.len(), 1, "one line for one handover");
        assert!(
            notes[0].contains("stopping environment `web`") && notes[0].contains("switch.test"),
            "{}",
            notes[0]
        );
        assert_eq!(
            *withdrawn.lock().expect("sink lock"),
            vec!["web".to_owned()],
            "route withdrawal runs against the handed-over environment only"
        );
        let log = fixture.docker_log();
        assert!(
            (log.contains("-p acme-web") || log.contains("--project-name acme-web"))
                && log.contains(" down"),
            "the sibling's containers stop in its own project: {log}"
        );
        assert!(
            !log.contains(" down -v") && !log.contains("down --volumes"),
            "the handover keeps volumes: {log}"
        );
        assert_eq!(
            log.lines()
                .filter(|line| line.split_whitespace().any(|arg| arg == "down"))
                .count(),
            1,
            "{log}"
        );
    }

    #[test]
    fn foreign_route_owner_refuses_before_any_effect() {
        let fixture = RouteFixture::new();
        // A foreign checkout holds the domain stack would claim.
        let foreign = fixture.parent.join("foreign-checkout");
        fs::create_dir_all(&foreign).expect("foreign checkout dir");
        let foreign_scope = effigy_core::worktree_scope::load_or_create(&foreign)
            .expect("foreign scope")
            .unwrap_or_else(|| "main".to_owned());
        // The foreign checkout still serves the domain, so its claim is live.
        let foreign_listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("foreign listener fixture");
        let foreign_target = foreign_listener
            .local_addr()
            .expect("foreign listener address")
            .to_string();
        upsert_desired_routes(
            &fixture.route_home(),
            &[DesiredRoute {
                target: Some(foreign_target),
                ..DesiredRoute::new("switch.test", &foreign.display().to_string(), "container")
            }],
        )
        .expect("register foreign route");
        let _keep_scope = foreign_scope;
        let stack = fixture.policy("stack");

        let error =
            hand_over_conflicting_environments(&fixture.repo_root, &stack, |_| Ok(Vec::new()))
                .expect_err("a foreign route owner refuses the activation");

        let rendered = error.to_string();
        assert!(rendered.contains("switch.test"), "{rendered}");
        assert!(
            rendered.contains(&foreign.display().to_string()),
            "the refusal names the owning checkout: {rendered}"
        );
        assert!(
            !fixture.docker_log().contains("acme-web"),
            "no effect touches the sibling environment: {}",
            fixture.docker_log()
        );
        drop(foreign_listener);
    }

    #[test]
    fn listener_owner_token_yields_the_environment_name() {
        assert_eq!(
            managed_listener_owner_environment("main|web|default|front").as_deref(),
            Some("web")
        );
        assert_eq!(managed_listener_owner_environment("web"), None);
    }

    fn claim_policy(repo_root: &Path, shared: Option<(&str, &str)>) -> EffectiveContainerPolicy {
        claim_policy_on(repo_root, shared, Some("switch.test"))
    }

    fn claim_policy_on(
        repo_root: &Path,
        shared: Option<(&str, &str)>,
        domain: Option<&str>,
    ) -> EffectiveContainerPolicy {
        EffectiveContainerPolicy {
            render: None,
            repo_root: repo_root.to_path_buf(),
            name: "web".to_owned(),
            driver: ManifestContainerDriver::Colima,
            startup: ManifestContainerStartup::Detached,
            profile: "effigy".to_owned(),
            compose_source: effigy_containers::EffectiveComposeSource::Generated,
            compose_files: vec![],
            managed_volumes: vec![],
            borrowed_volumes: vec![],
            data_peers: vec![],
            data_from: None,
            shared_services: shared
                .map(|(service, project)| {
                    vec![effigy_containers::SharedServiceBinding {
                        service_name: service.to_owned(),
                        catalog: "postgres".to_owned(),
                        domain_label: "db".to_owned(),
                        project_name: project.to_owned(),
                        compose_file: repo_root.join("shared-compose.yml"),
                        host: "127.0.0.1".to_owned(),
                        host_port: 55432,
                        container_port: 5432,
                        host_env_vars: vec![],
                        port_env_vars: vec![],
                        render_digest: "shared-render".to_owned(),
                    }]
                })
                .unwrap_or_default(),
            project_name: "acme-web".to_owned(),
            primary_service: "app".to_owned(),
            dns_domain: Some("switch.test".to_owned()),
            dns_base_domain: None,
            runtime_host_key: None,
            dns_tls: false,
            dns_port: Some(80),
            dns_routes: domain
                .map(|domain| {
                    vec![EffectiveDnsRoute {
                        domain: domain.to_owned(),
                        declared_domain: domain.to_owned(),
                        tls: false,
                        port: Some(80),
                        service: Some("app".to_owned()),
                        target_host: None,
                    }]
                })
                .unwrap_or_default(),
            service_aliases: vec![],
            declared_ports: vec![],
            ports_declared_explicitly: false,
            declared_mounts: vec![],
            declared_media_mounts: vec![],
            workspace_source: effigy_containers::artifact_source::WorkspaceSource::Checkout,
            pull_production_hook: None,
            health_check: None,
            health_timeout_secs: 60,
            secret_delivery: ManifestContainerSecretDelivery::ComposeEnv,
            secret_runtime_dir: None,
            source_secret_runtime_for_deferrals: false,
            workspace_user: None,
            workspace_home: None,
            on_task_exit: effigy_manifest::ManifestContainerOnTaskExit::Stop,
            shutdown: ManifestContainerShutdownMode::Graceful,
            detach_timeout_secs: 10,
            host_processes: Vec::new(),
            fs_events: Default::default(),
        }
    }

    #[test]
    fn same_shared_service_project_never_collides_on_its_domain() {
        let root = PathBuf::from("/fixture/handover-shared");
        let one = claim_policy_on(&root, Some(("db", "effigy-shared-postgres-1a2b3c4d")), None);
        let two = claim_policy_on(&root, Some(("db", "effigy-shared-postgres-1a2b3c4d")), None);
        assert_eq!(colliding_domains(&one, &two), Vec::<String>::new());
    }

    #[test]
    fn distinct_backings_on_one_domain_still_collide() {
        let root = PathBuf::from("/fixture/handover-collide");
        let one = claim_policy_on(&root, Some(("db", "effigy-shared-postgres-1a2b3c4d")), None);
        let two = claim_policy_on(&root, Some(("db", "effigy-shared-postgres-9f8e7d6c")), None);
        assert_eq!(colliding_domains(&one, &two), vec!["db.switch.test"]);
        // A per-environment claim (no shared backing) always collides.
        let plain = claim_policy(&root, None);
        assert_eq!(colliding_domains(&plain, &plain), vec!["switch.test"]);
    }
}
