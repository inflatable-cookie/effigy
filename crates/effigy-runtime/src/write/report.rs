use effigy_containers::{ContainerCommandReport, EffectiveContainerPolicy};

use super::BargeLeaseReturn;
use crate::EffigyRuntimeError;

/// Fields applied to a down report after closeout or a lease fence refusal.
#[derive(serde::Serialize)]
#[serde(untagged)]
pub enum DownReportFields<'a> {
    Lease {
        barge_lease: &'a BargeLeaseReturn,
    },
    GatewayError {
        gateway_withdrawal_error: &'a str,
    },
    Failed {
        ok: bool,
    },
    FenceRefusal {
        ok: bool,
        backend_stop: &'static str,
        volume_disposition: &'static str,
        gateway_routes_removed: bool,
        barge_lease: &'a BargeLeaseReturn,
        lease_fence: &'a serde_json::Value,
    },
}

impl DownReportFields<'_> {
    pub fn apply(&self, report: &mut ContainerCommandReport) {
        let fields = serde_json::to_value(self).expect("down report fields serialize");
        report
            .json
            .as_object_mut()
            .expect("down report is an object")
            .extend(
                fields
                    .as_object()
                    .expect("down report fields are an object")
                    .clone(),
            );
    }
}

/// Post-teardown container inventory verification outcome.
#[derive(Debug, Default)]
pub(super) enum TeardownInventory {
    /// Post-teardown inventory was not needed (`prepared == false` or `nothing_to_stop`)
    /// or confirmed zero surviving non-oneoff containers.
    #[default]
    VerifiedEmpty,
    /// `compose down` exited cleanly, but non-oneoff project containers still exist.
    Surviving(Vec<String>),
    /// Post-teardown inventory could not be read, so clean removal is unverified.
    Unverified(String),
}

/// Live gateway daemon withdrawal outcome for `down` closeout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayLiveWithdrawalStatus {
    Withdrawn,
    NonePresent,
    DaemonUnreachable,
    OwnerConflict,
}

/// Result of withdrawing gateway routes for a container environment.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GatewayWithdrawalReport {
    pub domains: Vec<String>,
    pub live_status: GatewayLiveWithdrawalStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl GatewayWithdrawalReport {
    pub fn none_present(domains: Vec<String>) -> Self {
        Self {
            domains,
            live_status: GatewayLiveWithdrawalStatus::NonePresent,
            conflicts: Vec::new(),
            error: None,
        }
    }

    pub fn failure_message(&self) -> Option<String> {
        if let Some(error) = &self.error {
            return Some(error.clone());
        }
        if self.live_status == GatewayLiveWithdrawalStatus::OwnerConflict {
            let detail = if self.conflicts.is_empty() {
                "live route ownership conflict".to_owned()
            } else {
                self.conflicts.join("; ")
            };
            return Some(format!("live gateway route ownership conflict: {detail}"));
        }
        None
    }

    pub fn live_json(&self) -> serde_json::Value {
        let mut obj = serde_json::json!({
            "status": self.live_status,
        });
        if !self.domains.is_empty() {
            obj["domains"] = serde_json::json!(self.domains);
        }
        if !self.conflicts.is_empty() {
            obj["conflicts"] = serde_json::json!(self.conflicts);
        }
        if let Some(error) = &self.error {
            obj["error"] = serde_json::json!(error);
        }
        obj
    }
}

impl From<Vec<String>> for GatewayWithdrawalReport {
    fn from(domains: Vec<String>) -> Self {
        let live_status = if domains.is_empty() {
            GatewayLiveWithdrawalStatus::NonePresent
        } else {
            GatewayLiveWithdrawalStatus::Withdrawn
        };
        Self {
            domains,
            live_status,
            conflicts: Vec::new(),
            error: None,
        }
    }
}

pub(super) struct DownCloseout {
    gateway: Result<GatewayWithdrawalReport, String>,
    barge_lease: BargeLeaseReturn,
    inventory: TeardownInventory,
}

impl DownCloseout {
    pub(super) fn new(
        gateway: Result<GatewayWithdrawalReport, EffigyRuntimeError>,
        barge_lease: BargeLeaseReturn,
    ) -> Self {
        Self {
            gateway: gateway.map_err(|error| error.to_string()),
            barge_lease,
            inventory: TeardownInventory::VerifiedEmpty,
        }
    }

    pub(super) fn with_inventory(mut self, inventory: TeardownInventory) -> Self {
        self.inventory = inventory;
        self
    }

    fn gateway_error(&self) -> Option<String> {
        match &self.gateway {
            Ok(report) => report.failure_message(),
            Err(error) => Some(error.clone()),
        }
    }

    fn removed_domains(&self) -> &[String] {
        match &self.gateway {
            Ok(report) => &report.domains,
            Err(_) => &[],
        }
    }

    fn errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        match &self.inventory {
            TeardownInventory::VerifiedEmpty => {}
            TeardownInventory::Surviving(containers) => {
                errors.push(format!(
                    "post-teardown inventory found surviving containers: {}",
                    containers.join(", ")
                ));
            }
            TeardownInventory::Unverified(error) => {
                errors.push(format!(
                    "post-teardown container inventory could not be verified: {error}"
                ));
            }
        }
        if let Some(error) = self.gateway_error() {
            errors.push(format!("gateway route withdrawal failed: {error}"));
        }
        if let Some(error) = self.barge_lease.error() {
            errors.push(format!("Barge reservation return failed: {error}"));
        }
        errors
    }

    fn annotate_json(&self, json: &mut serde_json::Value) {
        let gateway_error = self.gateway_error();
        json["gateway_routes_removed"] = serde_json::json!(gateway_error.is_none());
        if let Ok(report) = &self.gateway {
            json["gateway_live_withdrawal"] = report.live_json();
        }
        if let Some(error) = gateway_error {
            json["gateway_withdrawal_error"] = serde_json::json!(error);
        }
        match &self.inventory {
            TeardownInventory::VerifiedEmpty => {}
            TeardownInventory::Surviving(containers) => {
                json["surviving_containers"] = serde_json::json!(containers);
            }
            TeardownInventory::Unverified(error) => {
                json["inventory_error"] = serde_json::json!(error);
            }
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
        if self.gateway_error().is_none() {
            annotate_removed_gateway_routes(&mut report, self.removed_domains());
        }
        let errors = self.errors();
        finish_down_report(report, errors, output_json)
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
                "removed_gateway_domains": entry.closeout.removed_domains(),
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
                .into_iter()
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
        let domains = entry.closeout.removed_domains();
        if !domains.is_empty() && entry.closeout.gateway_error().is_none() {
            lines.push(format!(
                "[info] removed gateway routes: {}",
                domains.join(", ")
            ));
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
                Ok(GatewayWithdrawalReport::from(vec!["alpha.test".to_owned()])),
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
