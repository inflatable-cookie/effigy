use std::collections::BTreeSet;
use std::path::Path;

use crate::test::planning::BuiltinTestTargetSet;
use crate::test::suite_selection::render_available_suites;
use crate::BuiltinError;
use effigy_cli::TaskInvocation;
use effigy_core::widgets::{KeyValue, NoticeLevel};
use effigy_ui::{render_utf8, text_renderer, Renderer};

use super::plan_projection::project_target_plan;
use crate::test::render::suite_facts::render_suite_env_files;

fn render_target_runtime_label(runtime: &crate::test::planning::BuiltinTargetRuntime) -> String {
    use crate::test::planning::BuiltinTargetRuntime;
    match runtime {
        BuiltinTargetRuntime::Host => "host".to_owned(),
        BuiltinTargetRuntime::Container { container } => format!("container `{container}`"),
        BuiltinTargetRuntime::Unusable { reason } => format!("unusable ({reason})"),
    }
}

pub(super) fn render_builtin_test_plan_text(
    task: &TaskInvocation,
    root: &Path,
    target_set: &BuiltinTestTargetSet,
    requested_suite: Option<&str>,
    passthrough: &[String],
    runnable_count: usize,
    runtime_mode: &str,
) -> Result<String, BuiltinError> {
    let mut renderer = text_renderer();
    renderer.section("Test Plan")?;
    renderer.key_values(&[
        KeyValue::new("request", task.name.clone()),
        KeyValue::new("root", root.display().to_string()),
        KeyValue::new("targets", runnable_count.to_string()),
        KeyValue::new("runtime", runtime_mode.to_owned()),
    ])?;
    if !target_set.excluded_targets.is_empty() {
        renderer.text("")?;
        renderer.bullet_list("excluded-targets", &target_set.excluded_targets)?;
    }
    if !target_set.warnings.is_empty() {
        renderer.text("")?;
        for warning in &target_set.warnings {
            renderer.notice(NoticeLevel::Warning, warning)?;
        }
    }
    renderer.text("")?;
    renderer.section("Target Summary")?;
    // One projection per target feeds both the summary and the target block.
    let projections = target_set
        .targets
        .iter()
        .map(|target| {
            (
                target,
                project_target_plan(target, requested_suite, passthrough),
            )
        })
        .collect::<Vec<_>>();
    let summary_lines = projections
        .iter()
        .map(|(target, projection)| {
            format!(
                "{}: source={} suites={} defaults={} cargo-env-match={}",
                target.name,
                target.suite_source,
                projection.available_suites.join(", "),
                projection.default_suites.join(", "),
                projection.cargo_env_match
            )
        })
        .collect::<Vec<String>>();
    renderer.bullet_list("targets", &summary_lines)?;
    renderer.text("")?;
    for (target, projection) in projections {
        let available_suites = projection.available_suites.join(", ");
        let default_suites = projection.default_suites.join(", ");
        renderer.section(&format!("Target: {}", target.name))?;
        if !projection.selected_suites.is_empty() {
            let runners = projection.selected_suites.join(", ");
            renderer.key_values(&[
                KeyValue::new("root", target.root.display().to_string()),
                KeyValue::new("runner", runners),
                KeyValue::new("available-suites", available_suites.clone()),
                KeyValue::new("default-suites", default_suites.clone()),
                KeyValue::new("suite-source", target.suite_source.clone()),
                KeyValue::new("cargo-env-match", projection.cargo_env_match.clone()),
                KeyValue::new("runtime", render_target_runtime_label(&target.runtime)),
            ])?;
            renderer.text("")?;
            renderer.bullet_list("command", &projection.commands)?;
            renderer.text("")?;
            renderer.bullet_list("evidence", &projection.evidence)?;
            renderer.text("")?;
            renderer.bullet_list(
                "suite-details",
                &projection
                    .suite_details
                    .iter()
                    .map(|suite| {
                        format!(
                            "{}: default={} platform={} suite-env={} suite-env-files={} setup-steps={} teardown-steps={} teardown-policy={}",
                            suite.suite,
                            suite.is_default,
                            suite.platform,
                            suite.suite_env.as_deref().unwrap_or("<none>"),
                            render_suite_env_files(&suite.suite_env_files, ", "),
                            suite.setup_steps,
                            suite.teardown_steps,
                            suite.teardown_policy.as_str(),
                        )
                    })
                    .collect::<Vec<String>>(),
            )?;
        } else {
            renderer.key_values(&[
                KeyValue::new("root", target.root.display().to_string()),
                KeyValue::new("runner", "<none>".to_owned()),
                KeyValue::new("available-suites", available_suites.clone()),
                KeyValue::new("default-suites", default_suites.clone()),
                KeyValue::new("suite-source", target.suite_source.clone()),
                KeyValue::new("cargo-env-match", projection.cargo_env_match.clone()),
                KeyValue::new("runtime", render_target_runtime_label(&target.runtime)),
                KeyValue::new("command", "<none>".to_owned()),
            ])?;
            renderer.text("")?;
            renderer.notice(
                NoticeLevel::Warning,
                "no supported test runner detected for this target",
            )?;
        }
        renderer.text("")?;
        renderer.bullet_list("fallback-chain", &target.fallback_chain)?;
        renderer.text("")?;
    }
    Ok(render_utf8(renderer.into_inner())?)
}

pub(super) fn render_builtin_test_plan_recovery_text(
    task: &TaskInvocation,
    root: &Path,
    available_runners: &BTreeSet<String>,
    message: &str,
) -> Result<String, BuiltinError> {
    let mut renderer = text_renderer();
    renderer.section("Test Plan")?;
    renderer.key_values(&[
        KeyValue::new("request", task.name.clone()),
        KeyValue::new("root", root.display().to_string()),
        KeyValue::new("runtime", "plan-recovery".to_owned()),
        KeyValue::new(
            "available-suites",
            render_available_suites(available_runners),
        ),
    ])?;
    renderer.text("")?;
    renderer.notice(NoticeLevel::Warning, message)?;
    Ok(render_utf8(renderer.into_inner())?)
}
