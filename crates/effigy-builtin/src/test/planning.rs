use std::path::Path;

use crate::{BuiltinError, BuiltinRuntimePorts};
use effigy_manifest::LoadedCatalog;
use effigy_tasks::TaskSelector;

#[path = "planning/config.rs"]
mod config;
#[path = "planning/flags.rs"]
mod flags;
#[path = "planning/model.rs"]
mod model;
#[path = "planning/resolve/mod.rs"]
mod resolve;
#[path = "planning/runnable.rs"]
mod runnable;
#[path = "planning/scope.rs"]
mod scope;

pub(super) use model::{
    BuiltinResolvedPlan, BuiltinTargetRuntime, BuiltinTestCliFlags, BuiltinTestRunnable,
    BuiltinTestTarget, BuiltinTestTargetSet,
};
pub(super) use scope::{
    compose_scoped_command, passthrough_has_explicit_package_selection,
    passthrough_has_explicit_workspace_selection,
};

pub(super) fn extract_builtin_test_flags(
    raw_args: &[String],
) -> Result<(BuiltinTestCliFlags, Vec<String>), BuiltinError> {
    flags::extract_builtin_test_flags(raw_args)
}

pub(super) fn collect_builtin_test_runnable_targets(
    targets: &[BuiltinTestTarget],
) -> Vec<BuiltinTestRunnable> {
    runnable::collect_builtin_test_runnable_targets(targets)
}

pub(super) fn apply_cli_platform_override(
    plans: &mut [BuiltinResolvedPlan],
    platform: Option<&str>,
) {
    if let Some(platform) = platform {
        let platform = effigy_manifest::parse_platform_requirement(Some(platform)).to_string();
        for plan in plans {
            plan.platform.clone_from(&platform);
        }
    }
}

pub(super) fn apply_passthrough_to_runnable(
    runnable: Vec<BuiltinTestRunnable>,
    passthrough: &[String],
) -> Vec<BuiltinTestRunnable> {
    runnable::apply_passthrough_to_runnable(runnable, passthrough)
}

pub(super) fn resolve_builtin_test_targets(
    selector: &TaskSelector,
    resolved_root: &Path,
    catalogs: &[LoadedCatalog],
    ports: Option<&dyn BuiltinRuntimePorts>,
) -> Result<BuiltinTestTargetSet, BuiltinError> {
    resolve::resolve_builtin_test_targets(
        selector.prefix.as_deref(),
        resolved_root,
        catalogs,
        ports,
    )
}

pub(super) fn builtin_test_max_parallel(catalogs: &[LoadedCatalog], resolved_root: &Path) -> usize {
    config::builtin_test_max_parallel(catalogs, resolved_root)
}
