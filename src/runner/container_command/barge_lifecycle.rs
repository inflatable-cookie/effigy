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

use barge::container::{
    ContainerLease, ContainerLeaseOutcome, ContainerLeaseRequest, ContainerLeaseStatus,
};
use barge::Barge;
use effigy_containers::environment::Retention;
use effigy_containers::{EffectiveComposeSource, EffectiveContainerPolicy};
use effigy_core::worktree_scope::ScopeKind;
use effigy_runtime::write::BargeLeaseReturn;
use serde::Serialize;
use serde_json::Value;

use super::barge_leases::{self, ContainerClassContext, LeaseAcquireOutcome};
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
    match open_wired_barge_read_only()? {
        Some(_) => barge_leases::open_host_barge(),
        None => Ok(None),
    }
}

fn open_wired_barge_read_only() -> Result<Option<Barge>, RunnerError> {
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
            return Ok(Some(probe));
        }
    }
    Ok(None)
}

/// The status read and the pre-teardown fence use the same read-only observation.
pub(in crate::runner) enum LeaseObservation {
    Unmanaged,
    None,
    Leased(ContainerLeaseStatus),
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum LeaseEvidence<'a> {
    None,
    Unmanaged {
        profile: &'a str,
        project: &'a str,
    },
    Unreadable {
        error: String,
    },
    Leased {
        lease_id: &'a str,
        revision: u64,
        owner: &'a barge::container::ContainerOwner,
        ended: Option<barge::container::ContainerEnding>,
        held: bool,
        #[serde(flatten)]
        up: Option<UpLeaseEvidence<'a>>,
    },
}

#[derive(Serialize)]
struct UpLeaseEvidence<'a> {
    profile: &'a str,
    project: &'a str,
    fresh: bool,
    borrowed: bool,
}

impl LeaseEvidence<'_> {
    fn json(&self) -> Value {
        serde_json::to_value(self).expect("lease evidence serializes")
    }
}

#[derive(Serialize)]
struct LeaseFenceDetails<'a> {
    mismatch: &'a str,
    reason: &'a str,
    expected_lease_id: &'a str,
    expected_lease_revision: Option<u64>,
    expected_owner: Option<&'a barge::container::ContainerOwner>,
    observed: Value,
}

fn leased_evidence(lease: &ContainerLeaseStatus) -> LeaseEvidence<'_> {
    LeaseEvidence::Leased {
        lease_id: &lease.id,
        revision: lease.revision,
        owner: &lease.owner,
        ended: lease.ended,
        held: lease.held,
        up: None,
    }
}

/// Expected Barge lease identity supplied by a caller fencing `container down`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct ExpectedLease {
    pub(in crate::runner) id: String,
    pub(in crate::runner) revision: Option<u64>,
}

/// Verified pre-teardown Barge lease identity carried into `container_return_if`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct VerifiedLeaseFence {
    pub(in crate::runner) id: String,
    pub(in crate::runner) revision: u64,
    pub(in crate::runner) owner: barge::container::ContainerOwner,
    pub(in crate::runner) held: bool,
}

/// Structured refusal when `--expect-lease-id` / `--expect-lease-revision`
/// does not match the observed Barge lease for the current checkout.
#[derive(Debug, Clone)]
pub(in crate::runner) struct LeaseFenceRefusal {
    pub(in crate::runner) reason: String,
    pub(in crate::runner) observed_lease_id: Option<String>,
    pub(in crate::runner) details: Value,
}

pub(in crate::runner) fn verify_expected_lease(
    policy: &EffectiveContainerPolicy,
    observed: &Result<LeaseObservation, RunnerError>,
    expected: &ExpectedLease,
) -> Result<VerifiedLeaseFence, LeaseFenceRefusal> {
    let make_refusal =
        |mismatch: &str,
         reason: String,
         observed_lease_id: Option<String>,
         observed_json: Value,
         expected_owner: Option<&barge::container::ContainerOwner>| {
            LeaseFenceRefusal {
                details: serde_json::to_value(LeaseFenceDetails {
                    mismatch,
                    reason: &reason,
                    expected_lease_id: &expected.id,
                    expected_lease_revision: expected.revision,
                    expected_owner,
                    observed: observed_json,
                })
                .expect("lease fence details serialize"),
                observed_lease_id,
                reason,
            }
        };

    if policy.compose_source != EffectiveComposeSource::Generated {
        return Err(make_refusal(
            "unmanaged",
            format!(
                "container `{}` is not managed by a Barge lease; refusing teardown for expected lease `{}`",
                policy.name, expected.id
            ),
            None,
            unmanaged_evidence(policy),
            None,
        ));
    }

    let barge = match open_wired_barge_read_only() {
        Ok(Some(barge)) => barge,
        Ok(None) => {
            return Err(make_refusal(
                "unmanaged",
                format!(
                    "Barge container leases are not configured on this machine; refusing teardown for expected lease `{}`",
                    expected.id
                ),
                None,
                unmanaged_evidence(policy),
                None,
            ));
        }
        Err(error) => {
            return Err(make_refusal(
                "unreadable",
                format!(
                    "cannot read Barge state to verify expected lease `{}`: {error}",
                    expected.id
                ),
                None,
                unreadable_evidence(&error),
                None,
            ));
        }
    };

    let checkout = effigy_core::worktree_scope::checkout_root(&policy.repo_root);
    let invocation_cwd = crate::runner::command_context::active_invocation_cwd()
        .unwrap_or_else(|_| policy.repo_root.clone());
    let expected_owner =
        match barge_leases::resolve_container_owner(&barge, &checkout, &invocation_cwd) {
            Ok(owner) => owner,
            Err(error) => {
                return Err(make_refusal(
                    "unreadable",
                    format!(
                    "cannot resolve current checkout owner to verify expected lease `{}`: {error}",
                    expected.id
                ),
                    None,
                    unreadable_evidence(&error),
                    None,
                ));
            }
        };

    match observed {
        Err(error) => Err(make_refusal(
            "unreadable",
            format!(
                "cannot read Barge lease for project `{}` on profile `{}` to verify expected lease `{}`: {error}",
                policy.project_name, policy.profile, expected.id
            ),
            None,
            unreadable_evidence(error),
            Some(&expected_owner),
        )),
        Ok(LeaseObservation::Unmanaged) => Err(make_refusal(
            "unmanaged",
            format!(
                "profile `{}` is unmanaged by Barge; refusing teardown for expected lease `{}`",
                policy.profile, expected.id
            ),
            None,
            unmanaged_evidence(policy),
            Some(&expected_owner),
        )),
        Ok(LeaseObservation::None) => Err(make_refusal(
            "absent",
            format!(
                "no active Barge lease found for project `{}` on profile `{}`; refusing teardown for expected lease `{}`",
                policy.project_name, policy.profile, expected.id
            ),
            None,
            LeaseEvidence::None.json(),
            Some(&expected_owner),
        )),
        Ok(LeaseObservation::Leased(lease)) => {
            let observed_json = leased_evidence(lease).json();
            if lease.id != expected.id {
                return Err(make_refusal(
                    "lease_id_mismatch",
                    format!(
                        "observed Barge lease `{}` does not match expected lease `{}`; refusing teardown without stopping containers",
                        lease.id, expected.id
                    ),
                    Some(lease.id.clone()),
                    observed_json,
                    Some(&expected_owner),
                ));
            }
            if let Some(expected_rev) = expected.revision {
                if lease.revision != expected_rev {
                    return Err(make_refusal(
                        "revision_mismatch",
                        format!(
                            "observed Barge lease `{}` revision {} does not match expected revision {}; refusing teardown without stopping containers",
                            lease.id, lease.revision, expected_rev
                        ),
                        Some(lease.id.clone()),
                        observed_json,
                        Some(&expected_owner),
                    ));
                }
            }
            if lease.owner != expected_owner {
                return Err(make_refusal(
                    "owner_mismatch",
                    format!(
                        "observed Barge lease `{}` belongs to a different owner than this checkout; refusing teardown without stopping containers",
                        lease.id
                    ),
                    Some(lease.id.clone()),
                    observed_json,
                    Some(&expected_owner),
                ));
            }
            Ok(VerifiedLeaseFence {
                id: lease.id.clone(),
                revision: lease.revision,
                owner: lease.owner.clone(),
                held: lease.held,
            })
        }
    }
}

pub(in crate::runner) fn observe_stack_lease(
    profile: &str,
    project: &str,
) -> Result<LeaseObservation, RunnerError> {
    let Some(barge) = open_wired_barge_read_only()? else {
        return Ok(LeaseObservation::Unmanaged);
    };
    if let Some(lease) = barge_leases::find_lease(&barge, profile, project)? {
        return Ok(LeaseObservation::Leased(lease));
    }
    // Barge checks profile declarations before refusing writes on a read-only
    // account. This distinguishes an unmanaged profile from a managed one with
    // no lease, using Barge's own declaration validation.
    let request = ContainerLeaseRequest {
        profile: profile.to_owned(),
        project: project.to_owned(),
        owner: barge::container::ContainerOwner::Checkout(PathBuf::from("/")),
        class: barge::container::ContainerClass::Worker,
        hold: false,
        wait: None,
    };
    match barge.container_lease(&request) {
        Ok(ContainerLeaseOutcome::NotManaged) => Ok(LeaseObservation::Unmanaged),
        Err(error) if error.kind() == barge::ErrorKind::Refused => Ok(LeaseObservation::None),
        Err(error) => Err(RunnerError::task_invocation(error.to_string())),
        Ok(_) => Err(RunnerError::task_invocation(
            "Barge returned a reservation outcome from a read-only account",
        )),
    }
}

pub(super) fn unmanaged_evidence(policy: &EffectiveContainerPolicy) -> Value {
    LeaseEvidence::Unmanaged {
        profile: &policy.profile,
        project: &policy.project_name,
    }
    .json()
}

pub(super) fn unreadable_evidence(error: impl std::fmt::Display) -> Value {
    LeaseEvidence::Unreadable {
        error: effigy_ui::human::bound_text(&error.to_string(), 1200),
    }
    .json()
}

pub(super) fn status_evidence(policy: &EffectiveContainerPolicy) -> Value {
    if policy.compose_source != EffectiveComposeSource::Generated {
        return unmanaged_evidence(policy);
    }
    match observe_stack_lease(&policy.profile, &policy.project_name) {
        Ok(LeaseObservation::Unmanaged) => unmanaged_evidence(policy),
        Ok(LeaseObservation::None) => LeaseEvidence::None.json(),
        Ok(LeaseObservation::Leased(lease)) => leased_evidence(&lease).json(),
        Err(error) => unreadable_evidence(error),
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
    /// Only attest to the reservation whose ID was rendered into this apply.
    pub(super) fn up_evidence(&self, policy: &EffectiveContainerPolicy) -> Value {
        match observe_stack_lease(&policy.profile, &policy.project_name) {
            Ok(LeaseObservation::Leased(lease)) if lease.id == self.id => LeaseEvidence::Leased {
                lease_id: &self.id,
                revision: lease.revision,
                owner: &lease.owner,
                ended: lease.ended,
                held: held()
                    .get(&stack_key(policy))
                    .is_some_and(|guard| guard.id() == self.id),
                up: Some(UpLeaseEvidence {
                    profile: &self.request.profile,
                    project: &self.request.project,
                    fresh: self.fresh && lease.revision == 0,
                    borrowed: self.borrowed,
                }),
            }
            .json(),
            Ok(_) => unreadable_evidence(format!(
                "the reservation `{}` used to render the stack is no longer current",
                self.id
            )),
            Err(error) => unreadable_evidence(error),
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

/// Return only the reservation observed before stopping the stack. A parallel
/// bring-up may renew the same ID before it can acquire the environment gate.
pub(in crate::runner) fn return_observed_lease(
    profile: &str,
    project: &str,
    observed: Result<LeaseObservation, RunnerError>,
) -> BargeLeaseReturn {
    return_observed_lease_fenced(profile, project, observed, None)
}

/// Return the reservation observed before stopping the stack, fencing on the
/// exact `(id, revision, owner)` verified prior to teardown when supplied.
pub(in crate::runner) fn return_observed_lease_fenced(
    profile: &str,
    project: &str,
    observed: Result<LeaseObservation, RunnerError>,
    fence: Option<&VerifiedLeaseFence>,
) -> BargeLeaseReturn {
    let (lease_id, expected_revision, expected_owner, was_held) = match fence {
        Some(fence) => (
            fence.id.clone(),
            fence.revision,
            fence.owner.clone(),
            fence.held,
        ),
        None => match observed {
            Ok(LeaseObservation::Leased(lease)) => {
                (lease.id, lease.revision, lease.owner, lease.held)
            }
            Ok(LeaseObservation::Unmanaged) => return BargeLeaseReturn::Unmanaged,
            Ok(LeaseObservation::None) => return BargeLeaseReturn::None,
            Err(error) => {
                return BargeLeaseReturn::Error {
                    lease_id: None,
                    error: error.to_string(),
                }
            }
        },
    };
    let returned = open_wired_barge().and_then(|barge| {
        let barge = barge.ok_or_else(|| {
            RunnerError::task_invocation(
                "Barge became unavailable before the reservation could be returned",
            )
        })?;
        barge
            .container_return_if(&lease_id, |current| match current {
                Some(current)
                    if current.revision != expected_revision
                        || current.owner != expected_owner
                        || (current.held && !was_held) =>
                {
                    Err(barge::Error::refused(format!(
                        "Barge lease `{lease_id}` changed during teardown and was kept"
                    )))
                }
                _ => Ok(()),
            })
            .map_err(|error| RunnerError::task_invocation(error.to_string()))
    });
    match returned {
        Ok(()) => {
            let mut held = held();
            let key = (profile.to_owned(), project.to_owned());
            if held.get(&key).is_some_and(|guard| guard.id() == lease_id) {
                held.remove(&key);
            }
            BargeLeaseReturn::Returned { lease_id }
        }
        Err(error) => BargeLeaseReturn::Error {
            lease_id: Some(lease_id),
            error: error.to_string(),
        },
    }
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
#[cfg(test)]
pub(in crate::runner) fn release_hold(policy: &EffectiveContainerPolicy) {
    held().remove(&stack_key(policy));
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
    use barge_containers::leases::{LeaseError, ObservedContainer, TeardownOutcome};

    /// A runtime with no profile, for unit tests that reach the lifecycle.
    pub(super) struct NoProfiles;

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
