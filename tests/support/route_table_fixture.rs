//! Read or seed desired routes in a disposable gateway's machine journal.
use std::path::Path;
use std::time::{Duration, Instant};

use effigy_kernel::ctx::{CleanupContext, EffectClass};
use effigy_kernel::gate::Wait;
use effigy_kernel::id::{EndpointKind, ResourceId, Scope};
use effigy_kernel::observe::{Observed, UnknownReason};
use effigy_kernel::outcome::Invocation;
use effigy_kernel::root::StateRoot;
use effigy_kernel::run::{Effect, FactOptions, Fence, MachineFacts, Reconciled, SettlementAdapter};
use effigy_kernel::store::Store;
use serde_json::{json, Value};

const BUDGET: Duration = Duration::from_secs(10);

fn owner() -> ResourceId {
    ResourceId::store(Scope::Machine, "gateway-endpoints").expect("gateway store identity")
}

pub(super) fn read(home: &Path) -> Result<Value, String> {
    fn optional<T>(result: Observed<T>) -> Result<Option<T>, String> {
        match result {
            Observed::Verified(value, _) => Ok(Some(value)),
            Observed::Absent(_) => Ok(None),
            Observed::Unknown(reason) => {
                Err(format!("observe fixture machine journal: {reason:?}"))
            }
        }
    }
    let cx = effigy_test_support::kernel_context(BUDGET, EffectClass::Observe)
        .observe()
        .expect("fixture read context");
    let document = || json!({"routes": {}});
    let Some(root) = optional(StateRoot::runtime_machine_observe(&cx, home))? else {
        return Ok(document());
    };
    let Some(reader) = optional(Store::read(&cx, &root))? else {
        return Ok(document());
    };
    let Some(state) = optional(reader.resource(&owner()))?.and_then(|row| row.state) else {
        return Ok(document());
    };
    let store: Value = serde_json::from_str(&state).map_err(|error| error.to_string())?;
    Ok(store
        .pointer("/documents/routes")
        .cloned()
        .unwrap_or_else(document))
}

pub(super) fn write(home: &Path, document: Value) -> Result<(), String> {
    edit(home, |routes| *routes = document)
}

pub(super) fn edit(home: &Path, update: impl FnOnce(&mut Value)) -> Result<(), String> {
    let op = effigy_test_support::kernel_context(BUDGET, EffectClass::Mutate);
    let cx = op.effects().expect("fixture effect context");
    let cleanup = op.cleanup(BUDGET).expect("fixture cleanup context");
    let root = StateRoot::runtime_machine_effects(&cx, home).map_err(|error| error.to_string())?;
    let mut facts = MachineFacts::begin(
        &cx,
        &root,
        FactOptions {
            owner: owner(),
            wait: Wait::Until(Instant::now() + BUDGET),
            next: Invocation::validated(vec!["gateway".into(), "up".into()], |argv| {
                argv == ["gateway", "up"]
            })
            .expect("fixture reconciliation invocation"),
        },
        &cleanup,
        &mut FixtureSettlement,
    )
    .map_err(|error| error.to_string())?;
    let mut state = facts.state().map_err(|error| error.to_string())?.unwrap_or_else(|| {
        json!({"schema": 1, "documents": {"routes": {"routes": {}}}, "imported_sha256": {}, "domains": {}, "quarantined": {}})
    });
    let document = &mut state["documents"]["routes"];
    update(document);
    let mut claims = Vec::new();
    for (domain, route) in document["routes"]
        .as_object()
        .ok_or("missing fixture route map")?
    {
        let resource = ResourceId::endpoint(EndpointKind::Domain, domain)
            .map_err(|error| error.to_string())?;
        claims.push((
            resource,
            json!({
                "owner": route["project"], "members": [domain], "kind": "domain",
                "key": domain, "route": route,
            }),
        ));
    }
    let generation = facts.next_generation().map_err(|error| error.to_string())?;
    state["revision"] = json!(generation.get());
    facts
        .publish_retained(generation, &claims, &state, Duration::ZERO)
        .map_err(|error| error.to_string())
}

struct FixtureSettlement;
impl SettlementAdapter for FixtureSettlement {
    fn observe(&mut self, _: &Effect, _: &CleanupContext) -> Observed<Fence> {
        Observed::Unknown(UnknownReason::Injected)
    }

    fn release(&mut self, _: &Effect, _: &CleanupContext) -> Observed<()> {
        Observed::Unknown(UnknownReason::Injected)
    }

    fn reconcile(&mut self, _: &Effect, _: &CleanupContext) -> Observed<Reconciled> {
        Observed::Unknown(UnknownReason::Injected)
    }
}
