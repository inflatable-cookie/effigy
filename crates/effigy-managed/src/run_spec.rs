use std::collections::BTreeMap;
use std::path::Path;

use effigy_manifest::{
    ManifestEnvEntry, ManifestEnvFileDirective, ManifestManagedRunStep, ManifestRunStepEnv,
};

use effigy_manifest::TaskResolverFn;

pub use effigy_core::host_alias::HostAlias;

use crate::ManagedError;
use effigy_manifest::LoadedCatalog;
use effigy_manifest::ManifestManagedRun;
#[path = "run_spec/command.rs"]
mod command;
#[path = "run_spec/run_step.rs"]
mod run_step;
#[path = "run_spec/sequence/mod.rs"]
mod sequence;

pub use sequence::StepEnvAccumulator;

use command::{
    render_builtin_task_reference_invocation, render_builtin_task_reference_invocation_with_repo,
    render_command_template, render_remote_step_command, render_task_command,
    wrap_command_with_cwd, wrap_command_with_task_env,
};
pub use command::{render_remote_template, render_unwrapped_task_command};

#[derive(Clone, Copy)]
pub struct RunSpecContext<'a> {
    pub task_name: &'a str,
    pub task_env: &'a BTreeMap<String, String>,
    pub task_env_file: Option<&'a ManifestEnvFileDirective>,
    pub env_profiles: &'a BTreeMap<String, ManifestEnvEntry>,
    pub args_rendered: &'a str,
    pub args_raw: &'a [String],
    pub repo_root: &'a Path,
    pub bundle_root: Option<&'a Path>,
    pub catalogs: &'a [LoadedCatalog],
    pub task_scope_cwd: &'a Path,
    pub invocation_cwd: &'a Path,
    pub runtime_env_schema_override: Option<&'a Path>,
    /// Declared backing-service aliases this host run resolves to its own
    /// checkout's effective aliases (effigy#431, contract 005). Empty for a
    /// checkout that keeps its declared names and for every render that is not
    /// a host execution environment.
    pub host_env_aliases: &'a [HostAlias],
    pub depth: usize,
    pub resolver: TaskResolverFn<'a>,
}

impl RunSpecContext<'_> {
    fn with_depth(self, depth: usize) -> Self {
        Self { depth, ..self }
    }
}

/// A rendered command and the environment its renderer delivers to the workload.
/// Keep the declaration beside its shell projection so callers never parse shell
/// text to decide which inherited values a workload still needs.
#[derive(Debug)]
pub struct RenderedRun {
    pub command: String,
    pub env: BTreeMap<String, String>,
}

pub fn render_task_run_spec(
    run: &ManifestManagedRun,
    context: RunSpecContext<'_>,
) -> Result<String, ManagedError> {
    Ok(resolve_task_run_spec(run, context)?.command)
}

pub fn resolve_task_run_spec(
    run: &ManifestManagedRun,
    context: RunSpecContext<'_>,
) -> Result<RenderedRun, ManagedError> {
    resolve_task_run_spec_with_env_overrides(run, context, &BTreeMap::new())
}

/// Resolves a run spec after applying environment overrides to each step.
/// `Some(value)` sets a key and `None` removes it after step env resolution.
///
/// # Errors
///
/// Returns an error when a step's command or environment cannot be resolved.
pub fn resolve_task_run_spec_with_env_overrides(
    run: &ManifestManagedRun,
    context: RunSpecContext<'_>,
    env_overrides: &BTreeMap<String, Option<String>>,
) -> Result<RenderedRun, ManagedError> {
    if context.depth > 12 {
        return Err(ManagedError::task_invocation(format!(
            "task `{}` run expansion exceeded maximum nested task references (12)",
            context.task_name
        )));
    }
    match run {
        ManifestManagedRun::Command(command) => Ok(render_task_command(command, context)),
        ManifestManagedRun::Sequence(steps) => sequence::render_run_sequence_with_env_overrides(
            steps,
            context.with_depth(context.depth + 1),
            env_overrides,
        ),
    }
}

/// Resolves a managed run spec for remote Barge execution so step-level env
/// entries render `{project}`/`{repo}` against `"$PWD"` and preserve Barge
/// place variables instead of quoting host paths or reapplying suite env.
pub fn resolve_remote_task_run_spec_with_env_overrides(
    run: &ManifestManagedRun,
    context: RunSpecContext<'_>,
    env_overrides: &BTreeMap<String, Option<String>>,
) -> Result<RenderedRun, ManagedError> {
    if context.depth > 12 {
        return Err(ManagedError::task_invocation(format!(
            "task `{}` run expansion exceeded maximum nested task references (12)",
            context.task_name
        )));
    }
    match run {
        ManifestManagedRun::Command(command) => Ok(RenderedRun {
            command: render_remote_step_command(command, context),
            env: BTreeMap::new(),
        }),
        ManifestManagedRun::Sequence(steps) => {
            sequence::render_remote_run_sequence_with_env_overrides(
                steps,
                context.with_depth(context.depth + 1),
                env_overrides,
            )
        }
    }
}

pub fn render_builtin_reference_invocation(
    task_ref: &str,
    args_rendered: &str,
    repo_root: &Path,
) -> Result<String, ManagedError> {
    render_builtin_task_reference_invocation(task_ref, args_rendered, repo_root)
}

pub fn render_builtin_reference_invocation_with_repo(
    task_ref: &str,
    args_rendered: &str,
    repo_root: &Path,
    repo_override: Option<&Path>,
) -> Result<String, ManagedError> {
    render_builtin_task_reference_invocation_with_repo(
        task_ref,
        args_rendered,
        repo_root,
        repo_override,
    )
}

pub fn render_step_command_template(
    command: &str,
    repo_root: &Path,
    bundle_root: Option<&Path>,
    args_rendered: &str,
) -> String {
    render_command_template(command, repo_root, bundle_root, args_rendered)
}

pub fn wrap_reference_command_in_cwd(cwd: &Path, command: &str) -> String {
    wrap_command_with_cwd(cwd, command)
}

pub fn wrap_command_with_env(
    command: String,
    env: &BTreeMap<String, String>,
    repo_root: &Path,
) -> String {
    wrap_command_with_task_env(command, env, repo_root)
}

// One resolved environment from one declaration: the shape predates the scoped
// alias input, and splitting it would move every caller's arguments around.
#[allow(clippy::too_many_arguments)]
pub fn resolve_run_step_env(
    owner_label: &str,
    env: Option<&ManifestRunStepEnv>,
    env_file: Option<&ManifestEnvFileDirective>,
    env_profiles: &BTreeMap<String, ManifestEnvEntry>,
    repo_root: &Path,
    catalogs: &[LoadedCatalog],
    runtime_env_schema_override: Option<&Path>,
    host_env_aliases: &[HostAlias],
) -> Result<BTreeMap<String, String>, ManagedError> {
    let mut resolved = sequence::resolve_standalone_env(
        owner_label,
        env,
        env_file,
        env_profiles,
        repo_root,
        catalogs,
        runtime_env_schema_override,
    )?;
    effigy_core::host_alias::resolve_env(&mut resolved, host_env_aliases);
    Ok(resolved)
}

#[derive(Clone, Copy)]
pub struct RunStepSequenceContext<'a> {
    pub owner_label: &'a str,
    pub task_env: &'a BTreeMap<String, String>,
    pub task_env_file: Option<&'a ManifestEnvFileDirective>,
    pub env_profiles: &'a BTreeMap<String, ManifestEnvEntry>,
    pub repo_root: &'a Path,
    pub bundle_root: Option<&'a Path>,
    pub catalogs: &'a [LoadedCatalog],
    pub task_scope_cwd: &'a Path,
    pub runtime_env_schema_override: Option<&'a Path>,
    /// Declared backing-service aliases this host run resolves to its own
    /// checkout's effective aliases (effigy#431, contract 005).
    pub host_env_aliases: &'a [HostAlias],
    pub resolver: TaskResolverFn<'a>,
}

pub fn render_run_step_sequence<'a>(
    steps: &[ManifestManagedRunStep],
    context: RunStepSequenceContext<'a>,
) -> Result<String, ManagedError> {
    render_run_step_sequence_with_env_overrides(steps, context, &BTreeMap::new())
}

/// Renders lifecycle steps after applying environment overrides to each step.
/// `Some(value)` sets a key and `None` removes it after step env resolution.
///
/// # Errors
///
/// Returns an error when a step's command or environment cannot be resolved.
pub fn render_run_step_sequence_with_env_overrides<'a>(
    steps: &[ManifestManagedRunStep],
    context: RunStepSequenceContext<'a>,
    env_overrides: &BTreeMap<String, Option<String>>,
) -> Result<String, ManagedError> {
    render_run_step_sequence_internal(steps, context, env_overrides, false)
}

/// Renders remote lifecycle steps using remote-aware `{project}`/`{repo}`
/// and Barge place variable expansion without re-wrapping `context.task_env`.
pub fn render_remote_run_step_sequence_with_env_overrides<'a>(
    steps: &[ManifestManagedRunStep],
    context: RunStepSequenceContext<'a>,
    env_overrides: &BTreeMap<String, Option<String>>,
) -> Result<String, ManagedError> {
    render_run_step_sequence_internal(steps, context, env_overrides, true)
}

fn render_run_step_sequence_internal<'a>(
    steps: &[ManifestManagedRunStep],
    context: RunStepSequenceContext<'a>,
    env_overrides: &BTreeMap<String, Option<String>>,
    remote: bool,
) -> Result<String, ManagedError> {
    let RunStepSequenceContext {
        owner_label,
        task_env,
        task_env_file,
        env_profiles,
        repo_root,
        bundle_root,
        catalogs,
        task_scope_cwd,
        runtime_env_schema_override,
        host_env_aliases,
        resolver,
    } = context;
    let spec_ctx = RunSpecContext {
        task_name: owner_label,
        task_env,
        task_env_file,
        env_profiles,
        args_rendered: "",
        args_raw: &[],
        repo_root,
        bundle_root,
        catalogs,
        task_scope_cwd,
        invocation_cwd: task_scope_cwd,
        runtime_env_schema_override,
        host_env_aliases,
        depth: 1,
        resolver,
    };
    let rendered = if remote {
        sequence::render_remote_run_sequence_with_env_overrides(steps, spec_ctx, env_overrides)?
    } else {
        sequence::render_run_sequence_with_env_overrides(steps, spec_ctx, env_overrides)?
    };
    Ok(rendered.command)
}
