//! Effigy's adapter over [`barge_containers::parse`].
//!
//! Container `ps`, `stats`, `inspect`, and working-directory parsing live in
//! `barge_containers::parse`. This module re-exports Barge's status/port types,
//! adapts parsed rows and inspected containers into Effigy's
//! [`RunningComposeContainer`] / [`InspectedContainerIdentity`] /
//! [`ContainerExecError`] surface, and adds Effigy's task-manifest fallback
//! for host working-directory inference.

use std::path::Path;

use barge_containers::parse::{
    infer_host_working_dir, parse_container_rows, parse_container_stats, parse_inspected_container,
    parse_inspected_containers, parse_strict_project_rows, ContainerRow, ContainerStats,
    InspectMode, InspectedContainer,
};
pub use barge_containers::parse::{
    parse_full_container_id, status_is_created as compose_status_is_created,
    status_is_running as compose_status_is_running, ContainerHealth, ContainerLifecycle,
    ContainerMount as VolumeRef, ContainerStatus, PortBinding, PublishedPort,
};

use super::implementation::ContainerExecError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningComposeContainer {
    pub container_name: String,
    pub status: ContainerStatus,
    pub ports: Vec<PublishedPort>,
    pub project_name: Option<String>,
    pub working_dir: Option<String>,
    pub service: Option<String>,
    pub oneoff: bool,
}

impl From<ContainerRow> for RunningComposeContainer {
    fn from(row: ContainerRow) -> Self {
        Self {
            container_name: row.container_name,
            status: row.status,
            ports: row.ports,
            project_name: row.project_name,
            working_dir: row.working_dir,
            service: row.service,
            oneoff: row.oneoff,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningComposeContainerProfiled {
    pub profile: String,
    pub row: RunningComposeContainer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningContainerStats {
    pub container_name: String,
    pub cpu_percent: Option<String>,
    pub memory_usage: Option<String>,
    pub memory_percent: Option<String>,
}

impl From<ContainerStats> for RunningContainerStats {
    fn from(row: ContainerStats) -> Self {
        Self {
            container_name: row.container_name,
            cpu_percent: row.cpu_percent,
            memory_usage: row.memory_usage,
            memory_percent: row.memory_percent,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningContainerStatsCapture {
    pub stats: Vec<RunningContainerStats>,
    pub warning: Option<String>,
}

/// One container's identity as its own `inspect` reports it: the full id, its
/// name, its state and the Compose labels that locate its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InspectedContainerIdentity {
    pub id: String,
    pub name: String,
    pub status: String,
    pub running: bool,
    pub project: Option<String>,
    pub service: Option<String>,
    pub oneoff: bool,
    pub volume_refs: Vec<VolumeRef>,
}

impl From<InspectedContainer> for InspectedContainerIdentity {
    fn from(inspected: InspectedContainer) -> Self {
        Self {
            id: inspected.id,
            name: inspected.name,
            status: inspected.status,
            running: inspected.running,
            project: inspected.project,
            service: inspected.service,
            oneoff: inspected.oneoff,
            volume_refs: inspected.mounts,
        }
    }
}

/// Parse exactly one inspect record. An id that is not a full hexadecimal
/// container id, a missing name or a missing `State.Status` is not proof of
/// anything, so it is refused here.
pub(crate) fn parse_inspected_container_identity(
    stdout: &str,
) -> Result<InspectedContainerIdentity, String> {
    parse_inspected_container(stdout, InspectMode::Standard)
        .map(InspectedContainerIdentity::from)
        .map_err(|error| error.to_string())
}

/// Parse exactly one never-started inspect record: the Colima nerdctl shape of
/// a container created but never started.
#[cfg(test)]
pub(crate) fn parse_inspected_never_started_identity(
    stdout: &str,
) -> Result<InspectedContainerIdentity, String> {
    parse_inspected_container(stdout, InspectMode::AllowNerdctlNeverStarted)
        .map(InspectedContainerIdentity::from)
        .map_err(|error| error.to_string())
}

pub(super) fn inspected_identity_from_value(
    raw: &serde_json::Value,
    never_started: bool,
) -> Result<InspectedContainerIdentity, String> {
    let encoded = serde_json::to_string(raw)
        .map_err(|error| format!("failed to encode inspect json: {error}"))?;
    let mode = if never_started {
        InspectMode::AllowNerdctlNeverStarted
    } else {
        InspectMode::Standard
    };
    let identity = parse_inspected_container(&encoded, mode)
        .map(InspectedContainerIdentity::from)
        .map_err(|error| error.to_string())?;
    if never_started && (!identity.status.is_empty() || identity.running) {
        return Err("inspect State is not the exact never-started shape".to_owned());
    }
    Ok(identity)
}

pub fn parse_running_compose_containers(
    stdout: &str,
) -> Result<Vec<RunningComposeContainer>, ContainerExecError> {
    parse_container_rows(stdout)
        .map(|rows| {
            rows.into_iter()
                .map(RunningComposeContainer::from)
                .collect()
        })
        .map_err(|error| ContainerExecError::Failure {
            command: "docker ps".to_owned(),
            code: None,
            stdout: stdout.to_owned(),
            stderr: error.to_string(),
        })
}

/// Parse a complete, project-filtered inventory for an absence decision.
pub(super) fn strict_project_inventory(
    stdout: &str,
    project: &str,
) -> Result<Vec<RunningComposeContainer>, ContainerExecError> {
    parse_strict_project_rows(stdout, project)
        .map(|rows| {
            rows.into_iter()
                .map(RunningComposeContainer::from)
                .collect()
        })
        .map_err(|error| ContainerExecError::Failure {
            command: "runtime ps decision inventory".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: error.to_string(),
        })
}

pub(super) fn parse_running_container_stats(
    stdout: &str,
) -> Result<Vec<RunningContainerStats>, ContainerExecError> {
    parse_container_stats(stdout)
        .map(|rows| rows.into_iter().map(RunningContainerStats::from).collect())
        .map_err(|error| ContainerExecError::Failure {
            command: "docker stats".to_owned(),
            code: None,
            stdout: stdout.to_owned(),
            stderr: error.to_string(),
        })
}

pub(super) fn infer_host_working_dir_from_inspect(stdout: &str) -> Result<Option<String>, String> {
    let records = parse_inspected_containers(stdout, InspectMode::Standard)
        .map_err(|error| error.to_string())?;
    let Some(record) = records.first() else {
        return Ok(None);
    };
    if let Some(best) = infer_host_working_dir(record) {
        return Ok(Some(best));
    }

    Ok(record
        .mounts
        .iter()
        .filter(|mount| mount.mount_type.as_deref() == Some("bind"))
        .filter_map(|mount| mount.source.as_deref())
        .find(|source| effigy_core::repo_markers::has_task_manifest(Path::new(source)))
        .map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn parse_running_compose_containers_adapts_barge_rows() {
        let input = "\
demo-app-1\tUp 2 minutes\t0.0.0.0:18080->80/tcp, :::18080->80/tcp\tdemo-web-dev\t/tmp/demo\tapp\n\
demo-app-run-deadbeef\tExited (0) 1 second ago\t\tdemo-web-dev\t/tmp/demo\tapp\tTrue\n";
        let parsed = parse_running_compose_containers(input).expect("ps parse");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].container_name, "demo-app-1");
        assert_eq!(parsed[0].status.as_str(), "Up 2 minutes");
        assert_eq!(parsed[0].project_name.as_deref(), Some("demo-web-dev"));
        assert_eq!(parsed[0].ports.len(), 2);
        assert!(!parsed[0].oneoff);
        assert!(parsed[1].oneoff);
    }

    #[test]
    fn infer_host_working_dir_from_inspect_maps_container_working_dir_and_manifest_fallback() {
        let inferred = infer_host_working_dir_from_inspect(&format!(
            r#"[{{
              "Id": "{FULL_ID}",
              "Name": "/demo-app-1",
              "State": {{ "Status": "running", "Running": true }},
              "Config": {{ "WorkingDir": "/var/www/cbs/subdir" }},
              "Mounts": [
                {{ "Type": "bind", "Source": "/Users/tom/Dev/test", "Destination": "/var/www" }},
                {{ "Type": "bind", "Source": "/Users/tom/Dev/test/cbs", "Destination": "/var/www/cbs" }}
              ]
            }}]"#
        ))
        .expect("inspect parse");
        assert_eq!(inferred.as_deref(), Some("/Users/tom/Dev/test/cbs/subdir"));

        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("demo");
        std::fs::create_dir_all(&repo).expect("mkdir repo");
        std::fs::write(repo.join("effigy.toml"), "[manifest]\n").expect("write manifest");

        let fallback = infer_host_working_dir_from_inspect(&format!(
            r#"[{{
              "Id": "{FULL_ID}",
              "Name": "/demo-app-1",
              "State": {{ "Status": "running", "Running": true }},
              "Config": {{ "WorkingDir": null }},
              "Mounts": [
                {{ "Type": "bind", "Source": "{}", "Destination": "/workspace-root/demo" }},
                {{ "Type": "bind", "Source": "/Users/tom/.gitconfig", "Destination": "/home/dev/.gitconfig" }}
              ]
            }}]"#,
            repo.display()
        ))
        .expect("inspect parse");
        assert_eq!(fallback.as_deref(), Some(repo.to_string_lossy().as_ref()));
    }

    #[test]
    fn inspect_identity_adapts_standard_and_never_started_records() {
        let identity = parse_inspected_container_identity(&format!(
            r#"[{{"Id":"{FULL_ID}","Name":"/acowtancy-mysql-1","State":{{"Status":"exited","Running":false}},"Config":{{"Labels":{{"com.docker.compose.project":"acowtancy-shared-mysql","com.docker.compose.service":"mysql","com.docker.compose.oneoff":"False"}}}},"Mounts":[{{"Type":"volume","Name":"acowtancy_mysql_data","Destination":"/var/lib/mysql"}}]}}]"#
        ))
        .expect("identity");
        assert_eq!(identity.id, FULL_ID);
        assert_eq!(identity.name, "acowtancy-mysql-1");
        assert_eq!(identity.project.as_deref(), Some("acowtancy-shared-mysql"));
        assert_eq!(identity.volume_refs.len(), 1);
        assert_eq!(
            identity.volume_refs[0].name.as_deref(),
            Some("acowtancy_mysql_data")
        );

        let never_started = format!(
            r#"[{{
              "Id": "{FULL_ID}",
              "Name": "/effigy-artifact-builder-v1-ec-7288dc2b3e84-builder-1",
              "State": {{
                "Status": "", "Running": false, "Paused": false, "Restarting": false,
                "Pid": 0, "ExitCode": 0, "Error": "", "StartedAt": "", "FinishedAt": ""
              }},
              "Config": {{"Labels": {{
                "com.docker.compose.project": "effigy-artifact-builder-v1-ec-7288dc2b3e84",
                "com.docker.compose.service": "builder",
                "com.docker.compose.oneoff": "False"
              }}}}
            }}]"#
        );
        let parsed = parse_inspected_never_started_identity(&never_started).expect("never started");
        assert_eq!(parsed.status, "");
        assert!(!parsed.running);
        assert_eq!(parsed.service.as_deref(), Some("builder"));
        assert!(parse_inspected_container_identity(&never_started).is_err());
    }
}
