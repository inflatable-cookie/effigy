//! The Run owner alone records custody identities and owns its death pipe.
use super::*;
use crate::ctx::ObserveContext;
use crate::ident::{self, ProcessIdentity, ProcessState};
use crate::observe::{Observed, UnknownReason};
use crate::supervise::{LifecyclePlan, SentinelLease};

#[derive(Debug, Clone)]
pub struct RunMetadata {
    pub owner: Option<ProcessIdentity>,
    pub supervisor: Option<ProcessIdentity>,
    pub sentinel: Option<ProcessIdentity>,
    pub sentinel_status: SentinelStatus,
    pub placement: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SentinelStatus {
    NotPlanned,
    Closed,
    Live,
    Gap(UnknownReason),
}
/// The gates one run shares with its sentinel, and what each copy locks.
pub(crate) struct SharedGates {
    pub(crate) ids: Vec<ResourceId>,
    pub(crate) scopes: Vec<String>,
    pub(crate) copies: Vec<std::os::fd::OwnedFd>,
}
impl<'a> Run<'a> {
    pub(crate) fn anchor_image(&self) -> Result<crate::supervise::anchor::Image, RunError> {
        let lease = self
            .sentinel
            .as_ref()
            .ok_or_else(|| RunError::broken("custody needs its sentinel"))?;
        crate::supervise::anchor::Image::prepare(&lease.executable)
    }
}
impl Run<'_> {
    /// The lease is transferred only after the one fenced transaction commits.
    /// On refusal its sole write end closes, so an unregistered helper cannot
    /// outlive the failed registration. No second journal writer is exposed.
    pub(crate) fn register_lifecycle(
        &mut self,
        lease: SentinelLease,
        plan: &LifecyclePlan,
    ) -> Result<(), RunError> {
        if self.sentinel.is_some() {
            return Err(RunError::broken("sentinel already registered"));
        }
        let identity = (|| {
            self.can_effect()?;
            if !self.holds_owner_gate()? {
                return Err(RunError::broken("registration needs owner gate"));
            }
            ident::process_identity(std::process::id())
                .verified()
                .cloned()
                .ok_or_else(|| RunError::unavailable("owner identity unavailable"))
        })();
        let identity = match identity {
            Ok(identity) => identity,
            Err(error) => {
                // The helper already started. Retain it for cleanup even when
                // the original operation can no longer register it.
                self.poisoned = true;
                self.sentinel = Some(lease);
                return Err(error);
            }
        };
        if let Some(startup) = self.machine_startup.as_mut() {
            startup.lifecycle = Some((identity, lease.identity.clone(), plan.placement));
            self.sentinel = Some(lease);
            return Ok(());
        }
        let mut lease = Some(lease);
        let result: Result<(), RunError> = (|| {
            crate::fault_point!(LifecycleBefore)?;
            self.store.transaction(&self.cx.child(std::time::Duration::from_secs(30)),|txn| {
                check_workspace_fence(txn.conn(), &self.owner)?;
                txn.conn().execute("UPDATE runs SET kind='custody',placement=?2,owner_identity=?3,supervisor_identity=?4,sentinel_identity=?5 WHERE run_id=?1",
                    params![self.id.to_string(),plan.placement.name(),serde_json::to_string(&identity)?,
                    if plan.placement == crate::supervise::Placement::Detached {Some(serde_json::to_string(&identity)?)}else{None},serde_json::to_string(&lease.as_ref().expect("registration owns lease").identity)?])?;
                crate::fault_point!(LifecycleCommit)?;
                Ok::<_,RunError>(())
            })?;
            // Assignment is infallible. A kill in this window closes the local
            // writer as well; the already-recorded helper recovers the run.
            self.sentinel = lease.take();
            crate::fault_point!(LifecycleAfter)?;
            Ok(())
        })();
        if result.is_err() {
            self.poisoned = true;
            if let Some(mut lease) = lease {
                let cleanup = match self
                    .cx
                    .operation()
                    .cleanup(std::time::Duration::from_secs(30))
                {
                    Ok(cleanup) => cleanup,
                    Err(_) => {
                        self.sentinel = Some(lease);
                        return Err(RunError::broken("cleanup overflow"));
                    }
                };
                if let Err(error) = lease.close(&cleanup) {
                    // A failed close is not proof that the exact helper has
                    // exited. Keep its lease in the original gated Run so a
                    // recoverable settlement can continue owning it.
                    self.sentinel = Some(lease);
                    return Err(error);
                }
            }
        }
        result
    }

    /// The sentinel holds this exact receipt before its process may run, so an
    /// owner death at any later point leaves someone able to stop it, even
    /// when the checkout and its journal are already gone.
    pub(crate) fn register_receipt(&mut self, ticket: &EffectTicket) -> Result<(), RunError> {
        if self.root.is_machine() {
            return Ok(());
        }
        let effect = journal::effect(self.store.conn(), self.id, ticket.sequence)?;
        self.sentinel
            .as_mut()
            .ok_or_else(|| RunError::broken("custody needs its sentinel"))?
            .register(&effect, &self.cx)
    }

    /// The closure pin this run's workloads carry, if it has one.
    pub(crate) fn workload_pin(&self) -> Option<crate::closure::ClosurePin> {
        self.sentinel
            .as_ref()
            .filter(|_| self.pins_workloads)
            .and_then(|sentinel| sentinel.closure.clone())
            .or_else(|| self.ancestor_closure.clone())
    }

    /// Open copies of the gates this run holds, for its sentinel to inherit.
    pub(crate) fn share_gates(&mut self) -> std::io::Result<SharedGates> {
        let (ids, scopes) = self.guard.custody_names();
        Ok(SharedGates {
            ids,
            scopes,
            copies: self.guard.share_custody()?,
        })
    }

    /// The helper that would have inherited the gates is positively gone.
    pub(crate) fn reclaim_gates(&mut self) {
        self.guard.release_closed_custody();
    }
}
/// Pure reads of persisted identities plus fresh process facts. A dead,
/// replaced, unreadable or unrecorded planned sentinel is always a visible gap.
pub fn metadata(cx: &ObserveContext, root: &StateRoot, id: RunId) -> Observed<RunMetadata> {
    let reader = match Store::read(cx, root) {
        Observed::Verified(reader, _) => reader,
        Observed::Absent(proof) => return Observed::Absent(proof),
        Observed::Unknown(reason) => return Observed::Unknown(reason),
    };
    let read = (|| -> Result<RunMetadata, RunError> {
        let (owner,supervisor,sentinel,kind,phase,placement)=reader.conn().query_row(
            "SELECT owner_identity,supervisor_identity,sentinel_identity,kind,phase,placement FROM runs WHERE run_id=?1",[id.to_string()],
            |row|Ok((row.get::<_,Option<String>>(0)?,row.get::<_,Option<String>>(1)?,row.get::<_,Option<String>>(2)?,row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,String>(5)?)))?;
        let parse = |s: Option<String>| -> Result<Option<ProcessIdentity>, RunError> {
            Ok(s.map(|s| serde_json::from_str(&s)).transpose()?)
        };
        let sentinel = parse(sentinel)?;
        let sentinel_status = if phase == "closed" {
            SentinelStatus::Closed
        } else if kind != "custody" {
            SentinelStatus::NotPlanned
        } else {
            match sentinel.as_ref() {
                Some(identity)
                    if ident::process_identity(identity.pid).verified() == Some(identity)
                        && matches!(
                            ident::process_state(identity.pid),
                            Observed::Verified(ProcessState::Active | ProcessState::Stopped, _)
                        ) =>
                {
                    SentinelStatus::Live
                }
                _ => SentinelStatus::Gap(UnknownReason::GuardUnavailable),
            }
        };
        Ok(RunMetadata {
            owner: parse(owner)?,
            supervisor: parse(supervisor)?,
            sentinel,
            sentinel_status,
            placement,
        })
    })();
    match read {
        Ok(value) => Observed::Verified(value, super::settle::evidence()),
        Err(error) => Observed::Unknown(UnknownReason::Inconsistent(error.to_string())),
    }
}

#[cfg(all(test, feature = "fault-injection"))]
#[path = "lifecycle/tests.rs"]
mod tests;
