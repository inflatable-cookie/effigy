//! Built-in command layer for Effigy.
//!
//! Extracted from `src/runner/builtin/**` under card 250. Owns the
//! registry, dispatcher, every built-in arm (doctor, tasks, test,
//! scan, config, completion, init,
//! help, …) plus the test-support fixtures.
//!
//! The narrow [`BuiltinError`] boundary lifts to `RunnerError` at the
//! runner's edge via `impl From<BuiltinError> for RunnerError` in
//! `src/runner/error.rs`. Runtime reach-backs go through the
//! [`BuiltinRuntimePorts`] trait, implemented by `RunnerBuiltinPorts`
//! in the runner tree.

use std::path::{Path, PathBuf};

use effigy_cli::TaskInvocation;
use effigy_manifest::LoadedCatalog;
use effigy_routing::resolve_catalog_by_prefix;
use effigy_tasks::{TaskRuntimeArgs, TaskSelector};

mod arg_parser;
mod command_spec;
mod completion;
mod config;
pub mod constants;
mod doc_render;
mod doctor;
mod error;
mod help;
mod help_text;
mod init;
pub mod ports;
mod prompt_policy;
mod registry;
mod response;
mod scan;
mod support;
mod tasks;
mod test;
pub mod test_support;
mod text_doc;

pub use constants::{builtin_tasks, DEFAULT_BUILTIN_TEST_MAX_PARALLEL};
pub use effigy_core::host_alias::HostAlias as BuiltinHostAlias;
pub use error::BuiltinError;
pub use ports::{
    BuiltinContainerSuiteTarget, BuiltinLockGuards, BuiltinRuntimePorts, BuiltinTestChildEvidence,
    HostSuiteCustody, HostSuiteOutcome, HostSuiteRun, LockScope,
};
pub use prompt_policy::{PromptDecision, PromptPolicy};
pub use test::{test_run_requirement, TestRunRequirement, TestRunSource};

pub(crate) use support::{
    ensure_no_unknown_builtin_args, ensure_no_unknown_builtin_args_with_prefix,
    has_builtin_help_flag, has_builtin_json_flag, render_builtin_general_help,
    render_builtin_help_text, render_builtin_help_topic,
};

fn resolve_builtin_task_target_root(
    selector: &TaskSelector,
    resolved_root: &Path,
    catalogs: &[LoadedCatalog],
    invocation_cwd: &Path,
) -> Option<PathBuf> {
    if let Some(prefix) = selector.prefix.as_ref() {
        return resolve_catalog_by_prefix(prefix, catalogs, invocation_cwd)
            .map(|catalog| catalog.catalog_root.clone());
    }
    Some(resolved_root.to_path_buf())
}

/// Whether `selector` names a built-in this layer would run: a registry
/// name whose target catalog resolves. Runs nothing.
pub fn builtin_handles(
    selector: &TaskSelector,
    catalogs: &[LoadedCatalog],
    invocation_cwd: &Path,
) -> bool {
    registry::builtin_registry_entry(&selector.task_name).is_some()
        && (selector.prefix.is_none()
            || resolve_builtin_task_target_root(selector, Path::new("/"), catalogs, invocation_cwd)
                .is_some())
}

pub fn try_run_builtin_task(
    ports: &dyn BuiltinRuntimePorts,
    selector: &TaskSelector,
    task: &TaskInvocation,
    runtime_args: &TaskRuntimeArgs,
    resolved_root: &Path,
    catalogs: &[LoadedCatalog],
    invocation_cwd: &Path,
) -> Result<Option<String>, BuiltinError> {
    if task
        .options
        .as_ref()
        .is_some_and(|options| options.task_plan)
        && selector.task_name != "test"
    {
        return Err(BuiltinError::task_invocation(format!(
            "unknown argument(s) for built-in `{}`: --plan",
            task.name
        )));
    }
    if task
        .options
        .as_ref()
        .is_some_and(|options| options.task_platform.is_some())
        && selector.task_name != "test"
    {
        return Err(BuiltinError::task_invocation(format!(
            "unknown argument(s) for built-in `{}`: --platform",
            task.name
        )));
    }
    let Some(entry) = registry::builtin_registry_entry(&selector.task_name) else {
        return Ok(None);
    };

    let Some(target_root) =
        resolve_builtin_task_target_root(selector, resolved_root, catalogs, invocation_cwd)
    else {
        return Ok(None);
    };

    entry.run(registry::BuiltinRunContext {
        ports,
        selector,
        task,
        runtime_args,
        target_root: &target_root,
        catalogs,
        invocation_cwd,
    })
}

#[cfg(test)]
#[path = "../../../tests/support/scoped_env.rs"]
mod env_test_support;
