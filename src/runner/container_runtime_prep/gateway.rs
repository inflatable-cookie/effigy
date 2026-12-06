use std::path::Path;

use effigy_containers::EffectiveContainerPolicy;

use crate::runner::container_command::register_gateway_routes_for_container;
use crate::runner::error::RunnerError;
use crate::runner::gateway_client::reconcile_running_gateway_sync;

pub(in crate::runner) fn container_policy_uses_gateway_surface(
    policy: &EffectiveContainerPolicy,
) -> bool {
    !(policy.dns_routes.is_empty()
        && policy.service_aliases.is_empty()
        && policy.shared_services.is_empty())
}

pub(super) fn ensure_runtime_gateway_readiness_stage(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), RunnerError> {
    ensure_runtime_gateway_readiness_stage_using(
        repo_root,
        policy,
        || reconcile_running_gateway_sync().map_err(Into::into),
        |repo_root, policy| register_gateway_routes_for_container(repo_root, policy).map(|_| ()),
    )
}

pub(super) fn ensure_runtime_gateway_readiness_stage_using(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    ensure_gateway: impl FnOnce() -> Result<(), RunnerError>,
    register_routes: impl FnOnce(&Path, &EffectiveContainerPolicy) -> Result<(), RunnerError>,
) -> Result<(), RunnerError> {
    if !container_policy_uses_gateway_surface(policy) {
        return Ok(());
    }
    ensure_gateway()?;
    register_routes(repo_root, policy)
}
