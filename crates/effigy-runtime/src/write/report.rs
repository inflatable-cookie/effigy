use effigy_containers::{ContainerCommandReport, EffectiveContainerPolicy};

use super::BargeLeaseReturn;
use crate::EffigyRuntimeError;

pub(super) struct DownCloseout {
    gateway: Result<Vec<String>, String>,
    barge_lease: BargeLeaseReturn,
}

impl DownCloseout {
    pub(super) fn new(
        gateway: Result<Vec<String>, EffigyRuntimeError>,
        barge_lease: BargeLeaseReturn,
    ) -> Self {
        Self {
            gateway: gateway.map_err(|error| error.to_string()),
            barge_lease,
        }
    }

    fn errors(&self) -> impl Iterator<Item = String> + '_ {
        self.gateway
            .as_ref()
            .err()
            .map(|error| format!("gateway route withdrawal failed: {error}"))
            .into_iter()
            .chain(
                self.barge_lease
                    .error()
                    .map(|error| format!("Barge reservation return failed: {error}")),
            )
    }

    fn annotate_json(&self, json: &mut serde_json::Value) {
        json["gateway_routes_removed"] = serde_json::json!(self.gateway.is_ok());
        if let Err(error) = &self.gateway {
            json["gateway_withdrawal_error"] = serde_json::json!(error);
        }
        json["barge_lease"] = serde_json::json!(self.barge_lease);
        json["volume_disposition"] = serde_json::json!("preserved");
    }

    pub(super) fn finish(
        self,
        mut report: ContainerCommandReport,
        output_json: bool,
    ) -> Result<String, EffigyRuntimeError> {
        self.annotate_json(&mut report.json);
        if let Ok(domains) = &self.gateway {
            annotate_removed_gateway_routes(&mut report, domains);
        }
        finish_down_report(report, self.errors().collect(), output_json)
    }
}

fn finish_down_report(
    mut report: ContainerCommandReport,
    errors: Vec<String>,
    output_json: bool,
) -> Result<String, EffigyRuntimeError> {
    if errors.is_empty() {
        return Ok(render_container_report(report, output_json));
    }
    report.json["ok"] = serde_json::json!(false);
    Err(EffigyRuntimeError::PartialContainerDown {
        report: Box::new(report),
        errors,
        output_json,
    })
}

pub(super) struct StoppedContainerEnvironment {
    pub(super) repo_root: String,
    pub(super) container: String,
    pub(super) project_name: String,
    pub(super) profile: String,
    pub(super) closeout: DownCloseout,
    pub(super) left_running_shared_services: Vec<String>,
    pub(super) runtime_was_running: bool,
}

pub(super) fn render_container_down_global_report(
    stopped: &[StoppedContainerEnvironment],
    output_json: bool,
) -> Result<String, EffigyRuntimeError> {
    let json = serde_json::json!({
        "schema": "effigy.container.down-global.v1",
        "schema_version": 1,
        "ok": true,
        "count": stopped.len(),
        "environments": stopped.iter().map(|entry| {
            let mut value = serde_json::json!({
                "repo_root": entry.repo_root,
                "container": entry.container,
                "project_name": entry.project_name,
                "profile": entry.profile,
                "runtime_was_running": entry.runtime_was_running,
                "removed_gateway_domains": entry.closeout.gateway.as_deref().unwrap_or_default(),
                "left_running_shared_services": entry.left_running_shared_services,
            });
            entry.closeout.annotate_json(&mut value);
            value
        }).collect::<Vec<_>>(),
    });
    let errors = stopped
        .iter()
        .flat_map(|entry| {
            entry
                .closeout
                .errors()
                .map(|error| format!("{} ({}): {error}", entry.repo_root, entry.container))
        })
        .collect::<Vec<_>>();

    if stopped.is_empty() {
        return Ok(render_container_report(
            ContainerCommandReport {
                json,
                success_text: "[ok] no running Effigy-managed container environments found"
                    .to_owned(),
            },
            output_json,
        ));
    }

    let mut lines = vec![format!(
        "[ok] stopped {} running Effigy-managed container environment{}",
        stopped.len(),
        if stopped.len() == 1 { "" } else { "s" }
    )];
    for entry in stopped {
        lines.push(format!(
            "{} ({}) [{}]",
            entry.repo_root, entry.container, entry.profile
        ));
        if let Ok(domains) = &entry.closeout.gateway {
            if !domains.is_empty() {
                lines.push(format!(
                    "[info] removed gateway routes: {}",
                    domains.join(", ")
                ));
            }
        }
        if !entry.left_running_shared_services.is_empty() {
            lines.push(format!(
                "[warn] shared services left running: {}",
                entry.left_running_shared_services.join(", ")
            ));
        }
    }
    finish_down_report(
        ContainerCommandReport {
            json,
            success_text: lines.join("\n"),
        },
        errors,
        output_json,
    )
}

pub(super) fn render_container_report(report: ContainerCommandReport, output_json: bool) -> String {
    if output_json {
        report.json.to_string()
    } else {
        report.success_text
    }
}

pub(super) fn annotate_removed_gateway_routes(
    report: &mut ContainerCommandReport,
    domains: &[String],
) {
    if domains.is_empty() {
        return;
    }
    if let Some(json_object) = report.json.as_object_mut() {
        json_object.insert(
            "gateway_routes".to_owned(),
            serde_json::json!(domains
                .iter()
                .map(|domain| serde_json::json!({
                    "action": "removed",
                    "domain": domain,
                }))
                .collect::<Vec<_>>()),
        );
    }
    for domain in domains {
        report.success_text.push('\n');
        report
            .success_text
            .push_str(&format!("[gateway] removed {domain}"));
    }
}

pub(super) fn annotate_left_running_shared_services(
    report: &mut ContainerCommandReport,
    policy: &EffectiveContainerPolicy,
) {
    if policy.shared_services.is_empty() {
        return;
    }
    let notes = policy
        .shared_services
        .iter()
        .map(|service| {
            format!(
                "{} [{}] left running at {}:{}",
                service.service_name, service.catalog, service.host, service.host_port
            )
        })
        .collect::<Vec<_>>();
    if let Some(json_object) = report.json.as_object_mut() {
        json_object.insert(
            "shared_service_actions".to_owned(),
            serde_json::json!({
                "action": "left-running",
                "services": notes,
            }),
        );
    }
    for note in notes {
        report.success_text.push('\n');
        report.success_text.push_str(&format!("[shared] {note}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_down_global_report_renders_text_and_json() {
        let stopped = vec![StoppedContainerEnvironment {
            repo_root: "/tmp/alpha".to_owned(),
            container: "web".to_owned(),
            project_name: "alpha-dev".to_owned(),
            profile: "effigy".to_owned(),
            closeout: DownCloseout::new(
                Ok(vec!["alpha.test".to_owned()]),
                BargeLeaseReturn::Unmanaged,
            ),
            left_running_shared_services: vec!["db".to_owned()],
            runtime_was_running: true,
        }];

        let text =
            render_container_down_global_report(&stopped, false).expect("render text report");
        assert!(text.contains("[ok] stopped 1 running Effigy-managed container environment"));
        assert!(text.contains("/tmp/alpha (web) [effigy]"));
        assert!(text.contains("[info] removed gateway routes: alpha.test"));
        assert!(text.contains("[warn] shared services left running: db"));

        let json = render_container_down_global_report(&stopped, true).expect("render json report");
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("parse json report");
        assert_eq!(parsed["schema"], "effigy.container.down-global.v1");
        assert_eq!(parsed["count"], 1);
        assert_eq!(parsed["environments"][0]["repo_root"], "/tmp/alpha");
        assert_eq!(parsed["environments"][0]["container"], "web");
        assert_eq!(
            parsed["environments"][0]["removed_gateway_domains"][0],
            "alpha.test"
        );
        assert_eq!(
            parsed["environments"][0]["left_running_shared_services"][0],
            "db"
        );
    }
}
