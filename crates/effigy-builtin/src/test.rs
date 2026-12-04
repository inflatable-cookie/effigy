use effigy_cli::TaskInvocation;
use std::path::Path;

use crate::BuiltinError;
use crate::BuiltinRuntimePorts;
use effigy_manifest::LoadedCatalog;
use effigy_tasks::{TaskRuntimeArgs, TaskSelector};

mod execution;
mod planning;
mod render;
mod requirement;
pub use requirement::{test_run_requirement, TestRunRequirement, TestRunSource};
mod suite_selection;
mod sweep;

pub(super) fn try_run_builtin_test(
    ports: &dyn BuiltinRuntimePorts,
    selector: &TaskSelector,
    task: &TaskInvocation,
    runtime_args: &TaskRuntimeArgs,
    resolved_root: &Path,
    catalogs: &[LoadedCatalog],
) -> Result<Option<String>, BuiltinError> {
    let (mut flags, passthrough) = planning::extract_builtin_test_flags(&runtime_args.passthrough);
    if let Some(options) = &task.options {
        flags.output_json |= options.json_mode;
        flags.plan_mode |= options.task_plan;
    }
    // A plan runs nothing, so it neither resolves a scoped backing-service
    // alias nor refuses for one (effigy#431).
    let planning_ports = match flags.plan_mode {
        true => None,
        false => Some(ports),
    };
    let mut target_set =
        planning::resolve_builtin_test_targets(selector, resolved_root, catalogs, planning_ports)?;
    let cli_platform = task
        .options
        .as_ref()
        .and_then(|options| options.task_platform.as_deref());
    for target in &mut target_set.targets {
        planning::apply_cli_platform_override(&mut target.plans, cli_platform);
    }
    let runnable = planning::collect_builtin_test_runnable_targets(&target_set.targets);
    if runnable.is_empty() {
        return Ok(None);
    }
    let suite_selection = match suite_selection::select_builtin_test_suite(runnable, passthrough) {
        Ok(selection) => selection,
        Err(selection_error) => {
            return render::render_suite_selection_failure(
                task,
                resolved_root,
                flags,
                selection_error,
            );
        }
    };
    target_set.targets.retain(|target| {
        suite_selection
            .runnable
            .iter()
            .any(|entry| entry.root == target.root)
    });

    if flags.plan_mode {
        return render::render_builtin_test_plan(
            task,
            resolved_root,
            &target_set,
            suite_selection.requested_suite.as_deref(),
            &suite_selection.passthrough,
            suite_selection.runnable.len(),
            flags,
        )
        .map(Some);
    }

    let mut runnable = planning::apply_passthrough_to_runnable(
        suite_selection.runnable,
        &suite_selection.passthrough,
    );
    check_js_hydration(&runnable, resolved_root)?;
    reject_unusable_suite_runtimes(&runnable)?;
    // Every alias a selected host suite would use is proved before any suite
    // starts: its own environment, its rendered command and both lifecycle
    // commands (effigy#431, contract 005). A suite this run does not select is
    // never proved, and an alias that only appears in prose is never proved
    // either.
    for suite in &mut runnable {
        if !matches!(suite.runtime, planning::BuiltinTargetRuntime::Host) {
            continue;
        }
        let label = format!("test.suites.{}", suite.runner);
        let mut texts = vec![suite.command.as_str()];
        texts.extend(suite.env.values().map(String::as_str));
        if let Some(setup) = suite.setup_command.as_deref() {
            texts.push(setup);
        }
        if let Some(teardown) = suite.teardown_command.as_deref() {
            texts.push(teardown);
        }
        ports.prove_host_suite_aliases(&suite.root, &label, &texts)?;
        // A value the suite would otherwise inherit unchanged names the
        // declared alias just as its own `env` does: resolve and prove it, and
        // deliver what Effigy resolved (effigy#431 review). Only the suite's own
        // `env` reaches every invocation; a step's `env` and a command's own
        // assignment apply to that invocation alone, so they never hide an
        // inherited value from the primary command.
        let delivered = suite
            .env
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        for (key, value) in
            ports.resolve_host_suite_inherited_env(&suite.root, &label, &delivered)?
        {
            suite.env.entry(key).or_insert(value);
        }
    }
    let max_parallel = planning::builtin_test_max_parallel(catalogs, resolved_root);
    // The TUI spawns its own processes, so it cannot put suites behind the
    // caller's process custody or dispatch non-local suites through Barge.
    // A caller that owns host suites runs them through that custody instead.
    let has_non_local_host_suite = runnable.iter().any(|suite| {
        execution::is_remote_placement_eligible(suite)
            && !effigy_manifest::ManifestTaskPlatform::parse(&suite.platform)
                .is_ok_and(|platform| platform.is_local())
    });
    let should_tui = !has_non_local_host_suite
        && (!ports.custody_holds_host_suites() || ports.has_test_tui_source())
        && execution::should_run_builtin_test_tui(flags.tui, runnable.len(), flags.output_json);
    // The noninteractive path has no operator session to stop, so only the
    // interactive one can contribute the session-level cancellation fact.
    let session = if should_tui {
        execution::run_builtin_test_targets_tui(ports, runnable)?
    } else {
        execution::BuiltinTestSession {
            results: execution::run_builtin_test_targets_parallel(
                ports,
                runnable,
                max_parallel,
                flags.output_json,
            )?,
            stopped_by_user: false,
        }
    };
    render::finalize_builtin_test_outcome(
        &session.results,
        &target_set.targets,
        suite_selection.requested_suite.as_deref(),
        &suite_selection.passthrough,
        flags.verbose_results,
        flags.output_json,
        session.stopped_by_user,
    )
}

/// Fail before executing when a selected suite's owning catalog declares a
/// runtime target builtin test suites cannot use. Without this the suite
/// would silently run on the host despite the declared container target.
fn reject_unusable_suite_runtimes(
    runnable: &[planning::BuiltinTestRunnable],
) -> Result<(), BuiltinError> {
    for suite in runnable {
        let crate::test::planning::BuiltinTargetRuntime::Unusable { reason } = &suite.runtime
        else {
            continue;
        };
        return Err(BuiltinError::task_invocation(reason.clone()));
    }
    Ok(())
}

fn check_js_hydration(
    runnable: &[planning::BuiltinTestRunnable],
    resolved_root: &Path,
) -> Result<(), BuiltinError> {
    let mut missing = Vec::new();
    for suite in runnable {
        let is_local = effigy_manifest::ManifestTaskPlatform::parse(&suite.platform)
            .is_ok_and(|platform| platform.is_local());
        if !is_local && execution::is_remote_placement_eligible(suite) {
            continue;
        }
        if !suite.command.contains("bun ")
            || !suite.root.join("package.json").is_file()
            || suite
                .setup_command
                .as_deref()
                .is_some_and(|setup| setup.contains("bun install"))
        {
            continue;
        }
        let Some(install_root) = suite
            .root
            .ancestors()
            .take_while(|path| path.starts_with(resolved_root))
            .find(|path| path.join("bun.lock").is_file() || path.join("bun.lockb").is_file())
        else {
            continue;
        };
        if install_root.join("node_modules").is_dir() {
            continue;
        }
        let route = install_root
            .strip_prefix(resolved_root)
            .ok()
            .filter(|path| !path.as_os_str().is_empty())
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| ".".to_owned());
        if !missing.contains(&route) {
            missing.push(route);
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    missing.sort();
    missing.truncate(3);
    Err(BuiltinError::task_invocation(format!(
        "JavaScript dependencies are missing for {}; prepare {} with the repo's own dependency task (the one `[bootstrap].setup` selects, normally a frozen Bun install), then rerun the test",
        missing.join(", "),
        missing[0]
    )))
}

pub(crate) fn builtin_test_max_parallel(catalogs: &[LoadedCatalog], resolved_root: &Path) -> usize {
    planning::builtin_test_max_parallel(catalogs, resolved_root)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuiltinTestOutcome {
    /// The suite ran and reported success.
    Passed,
    /// The suite ran and reported a failure.
    Failed,
    /// The operator stopped the run before this suite reported a result.
    Cancelled,
    /// The suite never started, so it proved nothing.
    NotStarted,
}

impl BuiltinTestOutcome {
    /// Only a suite that ran and passed is a success. A cancelled or
    /// never-started suite is not, and no projection may turn it into one.
    pub(crate) fn success(self) -> bool {
        matches!(self, Self::Passed)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::NotStarted => "not_started",
        }
    }
}

#[derive(Debug)]
pub(crate) struct BuiltinTestExecResult {
    pub(crate) name: String,
    pub(crate) runner: String,
    pub(crate) root: std::path::PathBuf,
    pub(crate) command: String,
    pub(crate) outcome: BuiltinTestOutcome,
    pub(crate) code: Option<i32>,
}

impl BuiltinTestExecResult {
    pub(crate) fn success(&self) -> bool {
        self.outcome.success()
    }
}

#[cfg(test)]
mod hydration_tests {
    use super::*;

    #[test]
    fn fresh_bun_worktree_reports_frozen_preparation_route() {
        let root = effigy_test_support::Fixture::process_lifetime(&format!(
            "effigy-bun-hydration-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
        .expect("fixture directory");
        let app = root.join("app");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(root.join("bun.lock"), "").unwrap();
        std::fs::write(app.join("package.json"), "{}").unwrap();
        let suite = planning::BuiltinTestRunnable {
            name: "app".into(),
            runner: "bun".into(),
            root: app,
            command: "bun test".into(),
            remote_command: None,
            remote_render_error: None,
            platform: "local".into(),
            auto_workspace_scope: false,
            cargo_env: Default::default(),
            remote_cargo_env: Default::default(),
            cargo_env_match: Default::default(),
            env: Default::default(),
            setup_command: None,
            remote_setup_command: None,
            teardown_command: None,
            remote_teardown_command: None,
            teardown_policy: Default::default(),
            is_default: true,
            runtime: planning::BuiltinTargetRuntime::Host,
            nested_invocation: false,
        };
        let error = check_js_hydration(std::slice::from_ref(&suite), &root).unwrap_err();
        assert!(error.to_string().contains("[bootstrap].setup"));
        assert!(error.to_string().contains("frozen Bun install"));
        std::fs::create_dir(root.join("node_modules")).unwrap();
        check_js_hydration(&[suite], &root).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
}
