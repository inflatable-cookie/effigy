//! Where Effigy's container lifecycle takes, holds and returns Barge leases.
//!
//! A lease is reserved before Compose applies a stack, its ID is recorded so
//! every render labels the stack with `barge.lease`, and it is returned in the
//! same step as any teardown Effigy performs. A held lease lives in this
//! process, so a crash releases it for the sweep. Without a Barge account or a
//! declared profile every entry point here does nothing.

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use barge::container::{ContainerLease, ContainerLeaseOutcome, ContainerLeaseRequest};
use barge::Barge;
use effigy_containers::environment::Retention;
use effigy_containers::{EffectiveComposeSource, EffectiveContainerPolicy};
use effigy_core::worktree_scope::ScopeKind;

use super::barge_leases::{self, ContainerClassContext, LeaseAcquireOutcome};
use super::barge_remote_build::{self as remote_build, RemotePlacement};
use super::RunnerError;

const INVENTORY_BUDGET: Duration = Duration::from_secs(15);
const HANDOFF_BUDGET: Duration = Duration::from_secs(5);
/// Names the file an idle reaper writes once it holds its parent's lease.
pub(in crate::runner) const HANDOFF_ENV: &str = "EFFIGY_INTERNAL_CONTAINER_LEASE_HANDOFF";

/// `(profile, project)`, Barge's key for one stack.
type StackKey = (String, String);

/// The leases this process holds. Dropping one releases its hold.
static HELD: Mutex<BTreeMap<StackKey, ContainerLease>> = Mutex::new(BTreeMap::new());

fn held() -> MutexGuard<'static, BTreeMap<StackKey, ContainerLease>> {
    HELD.lock().unwrap_or_else(PoisonError::into_inner)
}

fn stack_key(policy: &EffectiveContainerPolicy) -> StackKey {
    (policy.profile.clone(), policy.project_name.clone())
}

/// How one bring-up uses its stack, which decides whether its lease is held.
#[derive(Debug, Clone, Copy)]
pub(in crate::runner) struct LeaseIntent {
    /// The retention the bring-up asks for.
    pub(in crate::runner) retention: Retention,
    /// This command lives as long as it uses the stack: an attached `up` or a
    /// release build.
    pub(in crate::runner) session: bool,
    /// An explicit detached `container up`, which is a worker's when no
    /// terminal drives it.
    pub(in crate::runner) explicit_detached: bool,
}

/// A lease reserved, or already held, for the stack being brought up.
#[derive(Debug)]
pub(in crate::runner) struct Reservation {
    request: ContainerLeaseRequest,
    id: String,
    /// The stack had no lease before this reservation.
    fresh: bool,
    /// An outer holder in this process owns the lease and settles it.
    borrowed: bool,
}

fn recorded_retention(policy: &EffectiveContainerPolicy) -> Option<Retention> {
    crate::runner::environment::record(policy)
        .and_then(|record| record.engine().map(|engine| engine.retention))
}

/// Leases are the host's: a guest run neither takes one nor touches the label
/// record it can see through the checkout mount.
fn inside_guest() -> bool {
    effigy_core::container_detection::process_is_inside_effigy_workspace_container()
}

/// The ID of the lease this process still holds for the stack. A guard whose
/// lease a teardown elsewhere returned is dropped, so a long-lived process
/// reserves again.
fn held_lease_id(
    barge: &Barge,
    policy: &EffectiveContainerPolicy,
) -> Result<Option<String>, RunnerError> {
    let key = stack_key(policy);
    let Some(id) = held().get(&key).map(|lease| lease.id().to_owned()) else {
        return Ok(None);
    };
    let current = barge_leases::find_lease(barge, &policy.profile, &policy.project_name)?;
    if current.is_some_and(|lease| lease.id == id) {
        return Ok(Some(id));
    }
    held().remove(&key);
    Ok(None)
}

/// The Barge account the lifecycle uses, or `None` when this machine has no
/// container leases. It never creates an account on a machine without one.
pub(in crate::runner) fn open_wired_barge() -> Result<Option<Barge>, RunnerError> {
    if inside_guest() {
        return Ok(None);
    }
    // Unit tests reach only an account they name themselves.
    if cfg!(test) && std::env::var_os("BARGE_STATE_DIR").is_none() {
        return Ok(None);
    }
    let Some(probe) = barge_leases::classify_open_barge_result(Barge::open_read_only())? else {
        return Ok(None);
    };
    for name in [
        "container-profiles.json",
        "container-leases",
        "run-targets.json",
    ] {
        let path = probe.state_dir().join(name);
        if path.try_exists().map_err(|error| {
            RunnerError::task_invocation(format!(
                "cannot inspect Barge state `{}`: {error}",
                path.display()
            ))
        })? {
            return barge_leases::open_host_barge();
        }
    }
    Ok(None)
}

/// Placement of the checkout's Linux artifact builder.
pub(in crate::runner) enum BuilderPlacement {
    Native,
    Container(Reservation),
    /// A declared remote machine holds the build. Its lease is returned once
    /// the remote build settles, on every path.
    Remote(Box<RemotePlacement>),
}

/// Resolve placement. When run targets declare a remote machine and the
/// checkout has a Git identity to reproduce, a remote machine is preferred and
/// local placement is the fallback; otherwise only local placement is resolved.
/// The returned reservation joins the normal stack lifecycle so the retained
/// builder and its label keep the same lease.
#[cfg(test)]
pub(in crate::runner) fn resolve_builder(
    policy: &EffectiveContainerPolicy,
    triple: &str,
    command: &[String],
) -> Result<Option<BuilderPlacement>, RunnerError> {
    resolve_builder_placement(policy, triple, command, true, false)
}

/// Resolve local placement only. A remote build that fell back to local uses
/// this so the local placement cannot itself choose a remote machine.
pub(in crate::runner) fn resolve_builder_local(
    policy: &EffectiveContainerPolicy,
    triple: &str,
    command: &[String],
) -> Result<Option<BuilderPlacement>, RunnerError> {
    resolve_builder_placement(policy, triple, command, false, false)
}

/// Resolve placement, optionally deferring the container. With
/// `defer_container`, a placement that would reserve the Colima builder returns
/// `None` and reserves nothing, so the caller can try an Oxide cross-build
/// first and then ask `resolve_builder_local` for the container.
pub(in crate::runner) fn resolve_builder_placement(
    policy: &EffectiveContainerPolicy,
    triple: &str,
    command: &[String],
    allow_remote: bool,
    defer_container: bool,
) -> Result<Option<BuilderPlacement>, RunnerError> {
    resolve_builder_inner(
        policy,
        triple,
        command,
        &lease_runtime(),
        allow_remote,
        defer_container,
    )
}

/// The Barge machine a Linux `label` build would be placed on, if one is
/// declared and matches. This is a read-only preview: it places nothing and
/// takes no lease, so `None` leaves the caller's Oxide tier unplaced.
pub(in crate::runner) fn has_remote_cross_target(
    policy: &EffectiveContainerPolicy,
    label: &str,
) -> Result<Option<String>, RunnerError> {
    use barge::run::{
        Capabilities, Fallback, PlatformConstraint, RunPreview, RunRequest, RunSource,
    };

    let Some(barge) = open_wired_barge()? else {
        return Ok(None);
    };
    let checkout = effigy_core::worktree_scope::checkout_root(&policy.repo_root);
    let Some(source) = remote_build::git_source(&checkout)? else {
        return Ok(None);
    };
    let invocation_cwd = crate::runner::command_context::active_invocation_cwd()?;
    let owner = barge_leases::resolve_container_owner(&barge, &checkout, &invocation_cwd)?;
    let mut needs = Capabilities::default();
    needs.labels = vec![label.to_owned()];
    let request = RunRequest {
        platform: PlatformConstraint::Os("linux".into()),
        needs,
        image: None,
        source: RunSource {
            repo: source.repo.clone(),
            base: source.base.clone(),
            tree: source.tree.clone(),
            bundle: None,
            archive: None,
            patch: None,
        },
        version: Default::default(),
        prepare: None,
        command: vec![
            "oxide".into(),
            "build".into(),
            "--platform".into(),
            format!("linux+label={label}"),
        ],
        cwd: None,
        command_offline: false,
        env: Default::default(),
        env_place_defaults: Default::default(),
        budget: Duration::from_secs(3600),
        fallback: Fallback::RemoteOnly,
        container_project: Some(policy.project_name.clone()),
        owner,
        outputs: Vec::new(),
        outputs_max_bytes: None,
        secrets: Vec::new(),
        submodules: None,
    };
    let preview = barge.run_preview(&request).map_err(|error| {
        RunnerError::task_invocation(format!("Barge cross-build preview failed: {error}"))
    })?;
    Ok(match preview {
        RunPreview::Remote { machine, .. } => Some(machine),
        _ => None,
    })
}

#[cfg(test)]
fn resolve_builder_with_runtime(
    policy: &EffectiveContainerPolicy,
    triple: &str,
    command: &[String],
    runtime: &dyn barge_leases::LeaseRuntime,
    allow_remote: bool,
) -> Result<Option<BuilderPlacement>, RunnerError> {
    resolve_builder_inner(policy, triple, command, runtime, allow_remote, false)
}

fn resolve_builder_inner(
    policy: &EffectiveContainerPolicy,
    triple: &str,
    command: &[String],
    runtime: &dyn barge_leases::LeaseRuntime,
    allow_remote: bool,
    defer_container: bool,
) -> Result<Option<BuilderPlacement>, RunnerError> {
    use barge::run::{DenyReason, Fallback, Resolution, RunPreview, RunRequest, RunSource};

    let Some(barge) = open_wired_barge()? else {
        return Ok(None);
    };
    // Barge reads run-targets.json; `None` means this account declares no run
    // targets, so there is no placement to consult and the local builder runs.
    let Some(targets) = barge.run_targets().map_err(|error| {
        RunnerError::task_invocation(format!("cannot read Barge run targets: {error}"))
    })?
    else {
        return Ok(None);
    };
    let checkout = effigy_core::worktree_scope::checkout_root(&policy.repo_root);
    // Git work is only worth doing when a remote machine could take the build.
    let remote = if allow_remote && remote_build::remote_targets_declared(&targets) {
        remote_build::git_source(&checkout)?
    } else {
        None
    };
    let remote_offered = remote.is_some();
    let invocation_cwd = crate::runner::command_context::active_invocation_cwd()?;
    let owner = barge_leases::resolve_container_owner(&barge, &checkout, &invocation_cwd)?;
    let request = match &remote {
        Some(source) => remote_build::run_request(
            source,
            owner.clone(),
            &policy.project_name,
            triple,
            command,
            Fallback::LocalAllowed,
        ),
        None => {
            let arch = triple.split('-').next().unwrap_or_default();
            RunRequest {
                platform: barge::run::PlatformConstraint::Exact {
                    os: "linux".into(),
                    arch: arch.into(),
                },
                needs: barge::run::Capabilities::default(),
                image: None,
                source: RunSource {
                    repo: String::new(),
                    base: String::new(),
                    tree: String::new(),
                    bundle: None,
                    archive: None,
                    patch: None,
                },
                version: Default::default(),
                prepare: None,
                command: command.to_vec(),
                cwd: None,
                command_offline: false,
                env: Default::default(),
                env_place_defaults: Default::default(),
                budget: Duration::from_secs(3600),
                fallback: Fallback::LocalOnly,
                container_project: Some(policy.project_name.clone()),
                owner: owner.clone(),
                outputs: Vec::new(),
                outputs_max_bytes: None,
                secrets: Vec::new(),
                submodules: None,
            }
        }
    };
    let before = barge
        .container_status()
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    // A retained stack outlives the resolving process. A new run_resolve
    // lease is hold-ended, so first reserve an unheld persistent slot for the
    // supported profile; resolution then adopts and holds that same slot.
    // Preview is advisory: resolve still decides placement, and a reservation
    // this call made is returned if that decision changes.
    let preview = barge.run_preview(&request).map_err(|error| {
        RunnerError::task_invocation(format!("Barge builder preview failed: {error}"))
    })?;
    let no_local_match = matches!(
        &preview,
        RunPreview::Denied {
            reason: DenyReason::NoMatchingPlatform,
            ..
        }
    );
    let ended_builder_lease = before.iter().find(|lease| {
        lease.profile == policy.profile
            && lease.project == policy.project_name
            && lease.ended.is_some()
    });
    if no_local_match {
        return Ok(None);
    }
    // Oxide's cross tiers come before the container. Returning here reserves
    // nothing; the caller then owns the container reservation if it declines.
    if defer_container && matches!(&preview, RunPreview::LocalContainer { .. }) {
        return Ok(None);
    }
    let mut created = None;
    if matches!(&preview, RunPreview::LocalContainer { profile, .. } if profile == "effigy-release")
        && (ended_builder_lease.is_some()
            || !before.iter().any(|lease| {
                lease.profile == policy.profile && lease.project == policy.project_name
            }))
    {
        if let Some(ended) = ended_builder_lease {
            let sweep = barge_leases::sweep_ended_profile_leases_with(
                Some(&barge),
                runtime,
                &policy.profile,
            )
            .map_err(|error| {
                RunnerError::task_invocation(format!(
                    "the existing Barge builder lease has ended and could not be reclaimed: {error}; recover it with `effigy container prune --profile effigy-release`"
                ))
            })?;
            if !sweep
                .returned_leases
                .iter()
                .any(|lease| lease.id == ended.id)
            {
                let recovery = if sweep.stopped_profiles.contains(&policy.profile) {
                    "start it with `colima start --profile effigy-release`, then retry `effigy container prune --profile effigy-release`"
                } else {
                    "recover it with `effigy container prune --profile effigy-release`"
                };
                let detail = sweep
                    .retained_failures
                    .iter()
                    .find(|failure| failure.lease_id == ended.id)
                    .map(|failure| format!(": {}", failure.error))
                    .unwrap_or_default();
                return Err(RunnerError::task_invocation(format!(
                    "the existing Barge builder lease has ended and could not be reclaimed{detail}; {recovery}"
                )));
            }
        }
        let persistent = ContainerLeaseRequest {
            profile: policy.profile.clone(),
            project: policy.project_name.clone(),
            owner: owner.clone(),
            class: barge::container::ContainerClass::Worker,
            hold: false,
            wait: Some(barge_leases::lease_wait_budget_for(None)?),
        };
        match barge_leases::acquire_container_lease_with(
            Some(&barge),
            runtime,
            &persistent,
            barge_leases::lease_wait_budget_for(None)?,
            barge_leases::DEFAULT_LEASE_WAIT_SLICE,
        )? {
            LeaseAcquireOutcome::Leased(lease) => created = Some(lease.id().to_owned()),
            LeaseAcquireOutcome::NotManaged => {
                return Err(RunnerError::task_invocation(
                    "Barge builder profile is no longer managed",
                ))
            }
            _ => {
                return Err(RunnerError::task_invocation(
                    "Barge returned an unsupported builder lease outcome",
                ))
            }
        }
    }
    let resolution = barge.run_resolve(
        &request,
        Some(barge_leases::lease_wait_budget_for(None)?),
        &mut |_| {},
    );
    let resolution = match resolution {
        Ok(resolution) => resolution,
        Err(error) => {
            if let Some(id) = &created {
                barge.container_return(id).map_err(|return_error| RunnerError::task_invocation(format!("Barge builder placement failed: {error}; cannot return reservation `{id}`: {return_error}")))?;
            }
            return Err(RunnerError::task_invocation(format!(
                "Barge builder placement failed: {error}"
            )));
        }
    };
    let selected_id = match &resolution {
        Resolution::LocalContainer { lease, .. } => Some(lease.id()),
        _ => None,
    };
    if let Some(id) = &created {
        if selected_id != Some(id.as_str()) {
            barge.container_return(id).map_err(|error| {
                RunnerError::task_invocation(format!(
                    "cannot return unused builder reservation `{id}`: {error}"
                ))
            })?;
        }
    }
    match resolution {
        Resolution::LocalNative { .. } => Ok(Some(BuilderPlacement::Native)),
        Resolution::LocalContainer { lease, .. } => {
            let fresh = !before.iter().any(|existing| existing.id == lease.id());
            if lease.profile() != "effigy-release" {
                let profile = lease.profile().to_owned();
                let id = lease.id().to_owned();
                drop(lease);
                if fresh {
                    barge.container_return(&id).map_err(|error| {
                        RunnerError::task_invocation(format!(
                            "cannot return unsupported profile lease `{id}`: {error}"
                        ))
                    })?;
                }
                return Err(RunnerError::task_invocation(format!("Barge selected profile `{profile}`; only the managed `effigy-release` Colima builder profile is supported")));
            }
            let reservation = Reservation {
                request: ContainerLeaseRequest {
                    profile: policy.profile.clone(),
                    project: policy.project_name.clone(),
                    owner,
                    class: barge::container::ContainerClass::Worker,
                    hold: true,
                    wait: None,
                },
                id: lease.id().to_owned(),
                fresh,
                borrowed: false,
            };
            keep(policy, lease);
            if let Err(error) = label_renders(policy, Some(&reservation.id)) {
                reservation.settle_resolved_failure(policy);
                release_hold(policy);
                return Err(error);
            }
            Ok(Some(BuilderPlacement::Container(reservation)))
        }
        Resolution::Remote { lease, .. } => {
            let Some(source) = remote else {
                return Err(RunnerError::task_invocation(
                    "Barge placed the Linux builder remotely without a Git source to reproduce",
                ));
            };
            Ok(Some(BuilderPlacement::Remote(Box::new(RemotePlacement {
                barge: barge.clone(),
                machine: lease.machine().to_owned(),
                lease,
                request,
                source,
            }))))
        }
        Resolution::Denied { reason, .. } => {
            // A declared remote that is full or held is a confirmed refusal of
            // remote placement; the standard local builder takes the build, as
            // it does when no target matches the platform.
            let remote_refused = remote_offered
                && matches!(reason, DenyReason::MachinesFull | DenyReason::MachinesHeld);
            if reason == DenyReason::NoMatchingPlatform || remote_refused {
                return Ok(None);
            }
            let detail = match reason {
                DenyReason::NoMatchingPlatform => "no matching local platform".to_owned(),
                DenyReason::UnmetCapability => {
                    "local capabilities do not meet the request".to_owned()
                }
                DenyReason::ProfileFull {
                    profile,
                    max,
                    active,
                } => format!("profile `{profile}` is full ({active}/{max} in use)"),
                DenyReason::NoDisplayAvailable { .. } => "no local display is available".to_owned(),
                DenyReason::FallbackForbidden => "local placement is forbidden".to_owned(),
                DenyReason::MachinesFull => "machine capacity is full".to_owned(),
                DenyReason::MachinesHeld => "machines are held".to_owned(),
                DenyReason::MachinesFiltered { detail } => {
                    format!("machines were filtered: {detail}")
                }
            };
            Err(RunnerError::task_invocation(format!(
                "Barge builder placement denied: {detail}"
            )))
        }
        _ => Err(RunnerError::task_invocation(
            "Barge returned an unexpected non-local builder placement",
        )),
    }
}

#[cfg(not(test))]
fn lease_runtime() -> impl barge_leases::LeaseRuntime {
    barge_leases::RealLeaseRuntime
}

/// A unit test's sweep never reads or tears down a host runtime.
#[cfg(test)]
fn lease_runtime() -> impl barge_leases::LeaseRuntime {
    tests::NoProfiles
}

/// Record the ID the next render labels this stack with.
fn label_renders(policy: &EffectiveContainerPolicy, id: Option<&str>) -> Result<(), RunnerError> {
    let repo = &policy.repo_root;
    let current =
        effigy_containers::recorded_barge_lease(repo, &policy.profile, &policy.project_name);
    if current.as_deref() == id {
        return Ok(());
    }
    effigy_containers::record_barge_lease(repo, &policy.profile, &policy.project_name, id).map_err(
        |error| {
            RunnerError::task_invocation(format!(
                "cannot record the Barge lease of project `{}`: {error}",
                policy.project_name
            ))
        },
    )
}

/// Reserve this stack's slot before Compose applies it, sweeping and waiting
/// while the profile is full. `None` when the stack is not lease-managed.
///
/// Only a generated stack is leased: its render carries the `barge.lease`
/// label a sweep finds it by. An inline workspace stack has neither the label
/// nor a teardown that returns a lease.
pub(in crate::runner) fn reserve(
    policy: &EffectiveContainerPolicy,
    intent: LeaseIntent,
) -> Result<Option<Reservation>, RunnerError> {
    if policy.compose_source != EffectiveComposeSource::Generated || inside_guest() {
        return Ok(None);
    }
    let Some(barge) = open_wired_barge()? else {
        label_renders(policy, None)?;
        return Ok(None);
    };
    let checkout = effigy_core::worktree_scope::checkout_root(&policy.repo_root);
    let invocation_cwd = crate::runner::command_context::active_invocation_cwd()?;
    let owner = barge_leases::resolve_container_owner(&barge, &checkout, &invocation_cwd)?;
    let scope = effigy_core::worktree_scope::scope_kind(&checkout)
        .ok()
        .flatten();
    // A session and a task's own stack hold their lease, so a crash releases
    // it. A persistent stack outlives its command, and a task's ensure never
    // demotes it.
    let hold = intent.session
        || (intent.retention == Retention::Held
            && recorded_retention(policy) != Some(Retention::Persistent));
    let class = barge_leases::resolve_container_class(ContainerClassContext {
        profile: &policy.profile,
        is_worktree: scope == Some(ScopeKind::LinkedWorktree)
            || matches!(owner, barge::container::ContainerOwner::Worktree(_)),
        is_ephemeral: scope == Some(ScopeKind::EphemeralClone),
        is_ci: barge_leases::is_ci_environment(),
        is_detached_worker: intent.explicit_detached && !std::io::stdin().is_terminal(),
        is_release_builder: false,
    });
    let request = ContainerLeaseRequest {
        profile: policy.profile.clone(),
        project: policy.project_name.clone(),
        owner,
        class,
        hold,
        wait: None,
    };
    if let Some(id) = held_lease_id(&barge, policy)? {
        label_renders(policy, Some(&id))?;
        return Ok(Some(Reservation {
            request,
            id,
            fresh: false,
            borrowed: true,
        }));
    }
    let fresh = barge_leases::find_lease(&barge, &policy.profile, &policy.project_name)?.is_none();
    let outcome = barge_leases::acquire_container_lease_with(
        Some(&barge),
        &lease_runtime(),
        &request,
        barge_leases::lease_wait_budget_for(None)?,
        barge_leases::DEFAULT_LEASE_WAIT_SLICE,
    )?;
    let LeaseAcquireOutcome::Leased(lease) = outcome else {
        label_renders(policy, None)?;
        return Ok(None);
    };
    let reservation = Reservation {
        id: lease.id().to_owned(),
        request,
        fresh,
        borrowed: false,
    };
    keep(policy, lease);
    if let Err(error) = label_renders(policy, Some(&reservation.id)) {
        reservation.settle_failed(policy, false);
        return Err(error);
    }
    Ok(Some(reservation))
}

/// Keep a held lease for as long as this process lives; an unheld one needs no
/// guard.
fn keep(policy: &EffectiveContainerPolicy, lease: ContainerLease) {
    if lease.is_held() {
        held().insert(stack_key(policy), lease);
    }
}

impl Reservation {
    /// A resolution may adopt a reservation owned by an existing stack. Only
    /// a fresh reservation may be settled when this attempt fails.
    pub(in crate::runner) fn settle_resolved_failure(&self, policy: &EffectiveContainerPolicy) {
        if self.fresh {
            self.settle_failed(policy, true);
        }
    }

    /// After a failed bring-up, free the slot at once unless the stack still
    /// runs. `applied` is whether Compose may have changed anything.
    pub(in crate::runner) fn settle_failed(
        &self,
        policy: &EffectiveContainerPolicy,
        applied: bool,
    ) {
        if self.borrowed || ((applied || !self.fresh) && stack_may_be_running(policy)) {
            return;
        }
        held().remove(&stack_key(policy));
        let returned = open_wired_barge()
            .and_then(|barge| barge_leases::return_lease_by_id_with(barge.as_ref(), &self.id));
        if let Err(error) = returned {
            eprintln!(
                "[warn] Barge lease `{}` of project `{}` was not returned: {error}",
                self.id, policy.project_name
            );
        }
    }

    /// A teardown that ran while this bring-up waited for the environment
    /// returned the lease; reserve the stack that is now running again, so no
    /// sweep mistakes it for an orphan.
    pub(in crate::runner) fn confirm(&self, policy: &EffectiveContainerPolicy) {
        if self.borrowed {
            return;
        }
        let renewed = open_wired_barge().and_then(|barge| {
            let Some(barge) = barge else {
                return Ok(());
            };
            if barge_leases::find_lease(&barge, &policy.profile, &policy.project_name)?.is_some() {
                return Ok(());
            }
            match barge
                .container_lease(&self.request)
                .map_err(|error| RunnerError::task_invocation(error.to_string()))?
            {
                ContainerLeaseOutcome::Leased(lease) => {
                    label_renders(policy, Some(lease.id()))?;
                    keep(policy, lease);
                    Ok(())
                }
                ContainerLeaseOutcome::NotManaged => Ok(()),
                ContainerLeaseOutcome::Full { max, active, .. } => {
                    Err(RunnerError::task_invocation(format!(
                        "profile `{}` is full ({active}/{max} in use)",
                        policy.profile
                    )))
                }
            }
        });
        if let Err(error) = renewed {
            eprintln!(
                "[warn] project `{}` is running without a Barge lease: {error}",
                policy.project_name
            );
        }
    }

    /// Promote the running stack before releasing this session's hold. A
    /// borrowed hold still belongs to its original task and stays held there.
    pub(in crate::runner) fn keep_after_session(
        &self,
        policy: &EffectiveContainerPolicy,
    ) -> Result<(), RunnerError> {
        let mut request = self.request.clone();
        request.hold = false;
        let barge = open_wired_barge()?.ok_or_else(|| {
            RunnerError::task_invocation(
                "Barge became unavailable while retaining the running stack",
            )
        })?;
        match barge.container_lease(&request).map_err(|error| {
            RunnerError::task_invocation(format!(
                "cannot retain Barge lease for the running stack: {error}"
            ))
        })? {
            ContainerLeaseOutcome::Leased(lease) if lease.id() == self.id => {}
            ContainerLeaseOutcome::Leased(_) => {
                return Err(RunnerError::task_invocation(
                    "Barge returned a different lease while retaining the running stack",
                ))
            }
            ContainerLeaseOutcome::NotManaged => {
                return Err(RunnerError::task_invocation(
                    "Barge profile became unmanaged while retaining the running stack",
                ))
            }
            ContainerLeaseOutcome::Full { .. } => {
                return Err(RunnerError::task_invocation(
                    "Barge profile became full while retaining the running stack",
                ))
            }
        }
        if !self.borrowed && self.request.hold {
            held().remove(&stack_key(policy));
        }
        Ok(())
    }
}

/// Whether any container of the project may still run. An unreadable inventory
/// answers yes, so a running stack never loses its lease.
fn stack_may_be_running(policy: &EffectiveContainerPolicy) -> bool {
    let rows =
        effigy_containers::exec::list_compose_containers_for_policy_including_stopped_with_deadline(
            &policy.repo_root,
            policy,
            Some(Instant::now() + INVENTORY_BUDGET),
        );
    rows.map_or(true, |rows| {
        rows.iter().any(|row| {
            row.project_name.as_deref() == Some(policy.project_name.as_str())
                && !row.oneoff
                && row.status.is_running()
        })
    })
}

/// Return the lease of a stack Effigy just tore down. The teardown already
/// succeeded, so a failed return only warns.
pub(in crate::runner) fn return_torn_down_stack(profile: &str, project: &str) {
    held().remove(&(profile.to_owned(), project.to_owned()));
    let returned = open_wired_barge().and_then(|barge| {
        barge_leases::return_lease_for_project_with(barge.as_ref(), profile, project)
    });
    if let Err(error) = returned {
        eprintln!(
            "[warn] the Barge lease of project `{project}` on profile `{profile}` was not returned: {error}"
        );
    }
}

/// Return every lease of a profile whose VM Effigy just deleted, with all the
/// stacks on it.
pub(in crate::runner) fn return_destroyed_profile(profile: &str) {
    held().retain(|(held_profile, _), _| held_profile != profile);
    let returned = open_wired_barge().and_then(|barge| {
        let Some(barge) = barge else {
            return Ok(());
        };
        let leases = barge
            .container_status()
            .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
        for lease in leases.iter().filter(|lease| lease.profile == profile) {
            barge_leases::return_lease_by_id_with(Some(&barge), &lease.id)?;
        }
        Ok(())
    });
    if let Err(error) = returned {
        eprintln!(
            "[warn] the Barge leases of deleted profile `{profile}` were not all returned: {error}"
        );
    }
}

/// A session that uses a held stack holds its lease, so a sweep leaves the
/// stack alone while it is in use. A stack without a lease gains none here.
pub(in crate::runner) fn hold_for_session(policy: &EffectiveContainerPolicy) {
    let adopted = open_wired_barge().and_then(|barge| {
        let Some(barge) = barge else {
            return Ok(());
        };
        if held_lease_id(&barge, policy)?.is_some() {
            return Ok(());
        }
        if barge_leases::find_lease(&barge, &policy.profile, &policy.project_name)?.is_none()
            || recorded_retention(policy) != Some(Retention::Held)
        {
            return Ok(());
        }
        let checkout = effigy_core::worktree_scope::checkout_root(&policy.repo_root);
        let invocation_cwd = crate::runner::command_context::active_invocation_cwd()?;
        let owner = barge_leases::resolve_container_owner(&barge, &checkout, &invocation_cwd)?;
        if let Some(lease) = barge_leases::hold_existing_lease_with(
            &barge,
            &policy.profile,
            &policy.project_name,
            &owner,
        )? {
            label_renders(policy, Some(lease.id()))?;
            keep(policy, lease);
        }
        Ok(())
    });
    if let Err(error) = adopted {
        eprintln!(
            "[warn] the Barge lease of project `{}` could not be held: {error}",
            policy.project_name
        );
    }
}

/// Stop holding this stack's lease in this process. The reservation stays, and
/// a sweep may reclaim it.
pub(in crate::runner) fn release_hold(policy: &EffectiveContainerPolicy) {
    held().remove(&stack_key(policy));
}

/// Whether the lease `id` was returned: its stack was torn down by Effigy.
pub(in crate::runner) fn lease_was_returned(id: &str) -> Result<bool, RunnerError> {
    let Some(barge) = open_wired_barge()? else {
        return Ok(false);
    };
    let leases = barge
        .container_status()
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    Ok(!leases.iter().any(|lease| lease.id == id))
}

/// The file an idle reaper signals on, when this process holds the lease it
/// hands over.
pub(in crate::runner) fn handoff_file(
    policy: &EffectiveContainerPolicy,
    token: &str,
) -> Option<PathBuf> {
    held().contains_key(&stack_key(policy)).then(|| {
        effigy_core::worktree_scope::checkout_root(&policy.repo_root)
            .join(".effigy/runtime/barge-lease")
            .join(format!("handoff-{token}"))
    })
}

/// Keep this process's hold until the reaper has taken its own, so the lease
/// never reads as ended between them. A reaper that exits or stalls only
/// leaves the lease to the sweep.
pub(in crate::runner) fn await_handoff(path: &Path, reaper: &mut Child) {
    let deadline = Instant::now() + HANDOFF_BUDGET;
    while !path.exists() && Instant::now() < deadline && matches!(reaper.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = effigy_containers::record_file::remove(path);
}

#[cfg(test)]
pub(in crate::runner) mod tests {
    use super::super::barge_leases::LeaseRuntime;
    use super::*;
    use barge_containers::leases::{LeaseError, ObservedContainer, TeardownOutcome};

    /// A runtime with no profile, for unit tests that reach the lifecycle.
    pub(super) struct NoProfiles;

    #[derive(Default)]
    struct SweepFake {
        torn_down: std::sync::Mutex<Vec<String>>,
    }

    pub(in crate::runner) fn resolve_with_fake_sweep(
        policy: &effigy_containers::EffectiveContainerPolicy,
        triple: &str,
        command: &[String],
    ) -> Result<(Option<super::BuilderPlacement>, Vec<String>), RunnerError> {
        let runtime = SweepFake::default();
        let placement =
            super::resolve_builder_with_runtime(policy, triple, command, &runtime, true)?;
        let torn_down = runtime.torn_down.into_inner().expect("sweep test lock");
        Ok((placement, torn_down))
    }

    pub(in crate::runner) fn resolve_with_stopped_profile(
        policy: &effigy_containers::EffectiveContainerPolicy,
        triple: &str,
        command: &[String],
    ) -> Result<Option<super::BuilderPlacement>, RunnerError> {
        super::resolve_builder_with_runtime(policy, triple, command, &NoProfiles, true)
    }

    impl LeaseRuntime for SweepFake {}
    impl barge_containers::leases::LeaseRuntime for SweepFake {
        fn running_profiles(&self) -> Result<Vec<String>, LeaseError> {
            Ok(vec!["effigy-release".to_owned()])
        }

        fn list_containers(&self, _profile: &str) -> Result<Vec<ObservedContainer>, LeaseError> {
            Ok(Vec::new())
        }

        fn teardown_project(
            &self,
            _profile: &str,
            project: &str,
            _remove_volumes: bool,
        ) -> Result<TeardownOutcome, LeaseError> {
            self.torn_down
                .lock()
                .expect("sweep test lock")
                .push(project.to_owned());
            Ok(TeardownOutcome::default())
        }
    }

    impl LeaseRuntime for NoProfiles {}
    impl barge_containers::leases::LeaseRuntime for NoProfiles {
        fn running_profiles(&self) -> Result<Vec<String>, LeaseError> {
            Ok(Vec::new())
        }

        fn list_containers(&self, _profile: &str) -> Result<Vec<ObservedContainer>, LeaseError> {
            Ok(Vec::new())
        }

        fn teardown_project(
            &self,
            _profile: &str,
            _project: &str,
            _remove_volumes: bool,
        ) -> Result<TeardownOutcome, LeaseError> {
            Ok(TeardownOutcome::default())
        }
    }
}
