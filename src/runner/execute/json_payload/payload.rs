use serde_json::json;

use effigy_manifest::TaskSelection;
use effigy_tasks::TaskSelector;

/// The resolved runtime target a selector plan exposes.
///
/// This is the same authoritative target the execution path routes to, so
/// `--plan` and preflight surfaces cannot disagree with execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) enum PlannedRuntimeTarget {
    Host,
    Container {
        container: String,
        service: String,
        root: std::path::PathBuf,
    },
    InlineContainer,
}

impl PlannedRuntimeTarget {
    pub(in crate::runner) fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Host => json!({ "target": "host" }),
            Self::InlineContainer => json!({ "target": "inline-container" }),
            Self::Container {
                container,
                service,
                root,
            } => json!({
                "target": "container",
                "container": container,
                "service": service,
                "root": root.display().to_string(),
            }),
        }
    }
}

pub(in crate::runner::execute) fn task_run_payload(
    selector: &TaskSelector,
    cwd: &std::path::Path,
    command: &str,
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> serde_json::Value {
    let mut payload = json!({
        "schema": "effigy.task.run.v1",
        "schema_version": 1,
        "ok": exit_code == Some(0),
        "task": selector.task_name,
        "selector": render_selector(selector),
        "command": command,
        "cwd": cwd.display().to_string(),
        "exit_code": exit_code,
        "stdout": stdout,
        "stderr": stderr,
    });
    // The invocation's absolute deadline, if the opt-in is on. Absent by
    // default, so an invocation without it keeps its exact envelope.
    if let Some(deadline) = effigy_core::run_deadline::evidence() {
        if let Some(object) = payload.as_object_mut() {
            object.insert("deadline".to_owned(), deadline);
        }
    }
    payload
}

fn render_selector(selector: &TaskSelector) -> String {
    selector
        .prefix
        .as_ref()
        .map(|prefix| format!("{prefix}/{}", selector.task_name))
        .unwrap_or_else(|| selector.task_name.clone())
}

pub(super) fn task_plan_payload(
    selector: &TaskSelector,
    cwd: &std::path::Path,
    command: &str,
    selection: &TaskSelection<'_>,
    planned: &super::PlannedExecution,
) -> serde_json::Value {
    let mut payload = json!({
        "schema": "effigy.task.plan.v1",
        "schema_version": 1,
        "ok": true,
        "executed": false,
        "task": selector.task_name,
        "selector": render_selector(selector),
        "command": command,
        "cwd": cwd.display().to_string(),
        "catalog": {
            "alias": selection.catalog.alias,
            "root": selection.catalog.catalog_root.display().to_string(),
            "manifest": selection.catalog.manifest_path.display().to_string(),
        },
    });

    if let Some(runtime) = &planned.runtime {
        if let Some(object) = payload.as_object_mut() {
            object.insert("runtime".to_owned(), runtime.to_json());
        }
    }

    // Admission metadata (Q-006): present only for a classified task, so an
    // unclassified plan stays byte-compatible. It changes nothing by itself.
    if let Some(admission) = planned.admission {
        if let Some(object) = payload.as_object_mut() {
            object.insert("admission".to_owned(), json!(admission.as_str()));
        }
    }

    // Present only for a task with a `parallel` step.
    if !planned.parallel.is_empty() {
        if let Some(object) = payload.as_object_mut() {
            let groups = planned
                .parallel
                .iter()
                .map(|group| {
                    json!({
                        "index": group.index,
                        "step": group.step,
                        "concurrency": group.concurrency,
                        "host_concurrency": group.host_concurrency,
                        "effective_concurrency": group.effective_concurrency,
                        "fail_fast": group.fail_fast,
                        "members": group
                            .members
                            .iter()
                            .enumerate()
                            .map(|(index, member)| json!({
                                "index": index,
                                "member": member.label,
                                "kind": member.kind,
                                "target": member.target,
                            }))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>();
            object.insert("parallel".to_owned(), serde_json::Value::Array(groups));
        }
    }

    // The invocation's absolute deadline, if the opt-in is on. Absent by
    // default, so a plan without it keeps its exact envelope.
    if let Some(deadline) = effigy_core::run_deadline::evidence() {
        if let Some(object) = payload.as_object_mut() {
            object.insert("deadline".to_owned(), deadline);
        }
    }

    // A shadowed built-in names the spelling that still reaches it, so the
    // JSON plan answers the same question as the text plan. Absent otherwise,
    // so an unshadowed plan stays byte-compatible.
    if let Some(escape) = super::shadowed_builtin_escape(selector) {
        if let Some(object) = payload.as_object_mut() {
            object.insert(
                "shadowed_builtin".to_owned(),
                json!({ "name": selector.task_name, "escape": escape }),
            );
        }
    }

    payload
}
