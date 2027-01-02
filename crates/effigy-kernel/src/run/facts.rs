//! Atomic machine facts: no external effects, run admission or completed history.
use super::*;
use crate::gate::GateGuard;
use rusqlite::OptionalExtension;
use std::time::Duration;

#[derive(Debug)]
pub struct FactOptions {
    pub owner: ResourceId,
    pub wait: Wait,
    pub next: Invocation,
}

/// Exclusive authority for one shared model. Engine callbacks prepare their
/// complete value outside SQLite; publication changes all conflicts atomically.
#[derive(Debug)]
pub struct MachineFacts {
    store: Store,
    _guard: GateGuard,
    cx: EffectContext,
    owner: ResourceId,
}
impl MachineFacts {
    pub fn begin(
        cx: &EffectContext,
        root: &StateRoot,
        options: FactOptions,
        cleanup: &CleanupContext,
        adapter: &mut impl SettlementAdapter,
    ) -> Result<Self, RunError> {
        cx.require(crate::ctx::Capability::AdapterEffect)
            .map_err(|_| RunError::refused("machine facts require Mutate"))?;
        cx.require(crate::ctx::Capability::HostAuthority)
            .map_err(|_| {
                RunError::refused(
                    "a managed run needs host authority, and this placement is a guest",
                )
            })?;
        if !root.is_machine()
            || !root.writable()
            || !["gateway-endpoints", "ports"].iter().any(|name| {
                ResourceId::store(crate::id::Scope::Machine, name)
                    .ok()
                    .as_ref()
                    == Some(&options.owner)
            })
        {
            return Err(RunError::refused(
                "machine facts require an explicit shared-fact root and owner",
            ));
        }
        let mut guard =
            Gate::acquire(cx, root, std::slice::from_ref(&options.owner), options.wait)?;
        let mut store = Store::open(cx, root)?;
        settle::compact_machine_closed(&mut store, &options.owner, cleanup)?;
        // Upgrade recovery uses the same settlement rules as Run::begin,
        // without manufacturing a successor run merely to edit a fact.
        for predecessor in journal::predecessors(store.conn(), &options.owner)? {
            let mut previous = Run {
                root,
                store,
                guard,
                cx: cx.clone(),
                id: predecessor.id,
                owner: Fence {
                    resource: options.owner.clone(),
                    generation: predecessor.generation,
                },
                next: options.next.clone(),
                poisoned: false,
                completed: Default::default(),
                sentinel: None,
                closed_effects: None,
                machine_startup: None,
                checkout_custody: None,
                ancestor_closure: None,
                prelaunch_interpolations: Default::default(),
                processes: Default::default(),
            };
            previous.settle_inner(cleanup, adapter)?;
            let effects = previous
                .effects()?
                .into_iter()
                .filter(|effect| !effect.state.terminal())
                .collect::<Vec<_>>();
            if !effects.is_empty() && !predecessor.acknowledged {
                return Err(RunError::PredecessorUnsettled {
                    run: predecessor.id,
                    effects,
                });
            }
            store = previous.store;
            guard = previous.guard;
        }
        Ok(Self {
            store,
            _guard: guard,
            cx: cx.clone(),
            owner: options.owner,
        })
    }
    pub fn state(&self) -> Result<Option<Value>, RunError> {
        let state: Option<Option<String>> = self
            .store
            .conn()
            .query_row(
                "SELECT state FROM resources WHERE name=?1",
                [self.owner.name().to_string()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(state
            .flatten()
            .map(|value| serde_json::from_str(&value))
            .transpose()?)
    }
    pub fn next_generation(&self) -> Result<Generation, RunError> {
        let current = self
            .store
            .conn()
            .query_row(
                "SELECT generation FROM resources WHERE name=?1",
                [self.owner.name().to_string()],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0);
        Generation::new(current as u64)
            .next()
            .ok_or_else(|| RunError::broken("machine fact generation overflow"))
    }
    /// Commit the complete snapshot when `generation` advances the stored row.
    /// A refusal leaves the previous value intact.
    pub fn publish(&mut self, generation: Generation, payload: &Value) -> Result<(), RunError> {
        let owner = self.owner.clone();
        crate::fault_point!(ClaimPublishBefore)?;
        self.store
            .transaction(&self.cx.child(Duration::from_secs(30)), |txn| {
                let current = txn.resource(&owner, "machine-facts")?.generation;
                let expected = generation
                    .get()
                    .checked_sub(1)
                    .map(Generation::new)
                    .ok_or_else(|| RunError::broken("machine fact generation must advance"))?;
                if current != expected {
                    return Err(RunError::StaleGeneration {
                        expected: Fence {
                            resource: owner.clone(),
                            generation: expected,
                        },
                        current: Some(current),
                    });
                }
                txn.next_generation(&owner)?;
                txn.conn().execute(
                    "UPDATE resources SET state=?2,updated_at=?3 WHERE name=?1",
                    params![
                        owner.name().to_string(),
                        serde_json::to_string(payload)?,
                        txn.now()
                    ],
                )?;
                Ok::<_, RunError>(())
            })?;
        crate::fault_point!(ClaimPublishAfter)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::{EffectClass, OperationContext, Placement};
    use crate::id::Scope;
    use crate::run::tests::{cleanup, context, next, Fake};
    use serde_json::json;

    fn options(owner: &str) -> FactOptions {
        FactOptions {
            owner: ResourceId::store(Scope::Machine, owner).unwrap(),
            wait: Wait::FailFast,
            next: next(),
        }
    }
    #[test]
    fn guest_read_only_and_non_fact_roots_refuse_before_database_creation() {
        let home = effigy_test_support::Fixture::new("kernel-machine-facts-").unwrap();
        let cx = context();
        let root = StateRoot::runtime_machine_effects(&cx, home.path()).unwrap();
        let guest = OperationContext::new(
            cx.operation().deadline(),
            Default::default(),
            cx.operation().limits().clone(),
            EffectClass::Mutate,
            Placement::Guest,
        )
        .effects()
        .unwrap();
        let mut adapter = Fake::new(home.path());
        assert!(matches!(
            MachineFacts::begin(&guest, &root, options("ports"), &cleanup(&cx), &mut adapter),
            Err(RunError::Refused(rule)) if rule.contains("host authority")
        ));
        let read = StateRoot::machine_observe(&cx.operation().observe().unwrap(), home.path())
            .verified()
            .unwrap()
            .clone();
        assert!(
            MachineFacts::begin(&cx, &read, options("ports"), &cleanup(&cx), &mut adapter).is_err()
        );
        assert!(
            MachineFacts::begin(&cx, &root, options("tasks"), &cleanup(&cx), &mut adapter).is_err()
        );
        let checkout = StateRoot::effects(&cx, home.path()).unwrap();
        assert!(MachineFacts::begin(
            &cx,
            &checkout,
            options("ports"),
            &cleanup(&cx),
            &mut adapter
        )
        .is_err());
        assert!(!root.path().join("machine.db").exists());
        assert!(!root.path().join("kernel.db").exists());
    }
    #[test]
    fn stale_publication_cannot_advance_the_model() {
        let home = effigy_test_support::Fixture::new("kernel-machine-facts-").unwrap();
        let cx = context();
        let root = StateRoot::runtime_machine_effects(&cx, home.path()).unwrap();
        let mut facts = MachineFacts::begin(
            &cx,
            &root,
            options("gateway-endpoints"),
            &cleanup(&cx),
            &mut Fake::new(home.path()),
        )
        .unwrap();
        let generation = facts.next_generation().unwrap();
        facts.publish(generation, &json!({"revision":1})).unwrap();
        assert!(matches!(
            facts.publish(generation, &json!({"revision":0})),
            Err(RunError::StaleGeneration { .. })
        ));
        assert_eq!(facts.state().unwrap(), Some(json!({"revision":1})));
        let runs: i64 = facts
            .store
            .conn()
            .query_row("SELECT count(*) FROM runs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(runs, 0);
        let claims: i64 = facts
            .store
            .conn()
            .query_row("SELECT count(*) FROM claims", [], |row| row.get(0))
            .unwrap();
        assert_eq!(claims, 0);
    }
}
