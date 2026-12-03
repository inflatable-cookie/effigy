//! End managed exec groups using Effigy's current label ownership and
//! [`barge_containers::compose::Compose::stop_exec_group`].
//!
//! Teardown must not require exec readiness, published ports, or an inspect
//! snapshot of a container that may already have disappeared.

use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

pub use barge_containers::compose::{ManagedStop, StopOutcome};

use super::colima_runtime::run_runtime_command_capture_for_policy_with_absolute_deadline;
use super::implementation::{owned_service_listing_args, ContainerExecError, OwnershipContext};
use crate::EffectiveContainerPolicy;

/// Teardown authority comes from current labels for every project container,
/// including stopped services. An empty listing is an already-gone stack.
pub fn verify_owned_stack_for_shutdown(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), ContainerExecError> {
    let ownership = OwnershipContext::resolve(repo_root, policy)?;
    let args = [
        "ps".to_owned(),
        "--all".to_owned(),
        "--no-trunc".to_owned(),
        "--filter".to_owned(),
        format!("label=com.docker.compose.project={}", policy.project_name),
        "--format".to_owned(),
        "{{.ID}}\t{{.Label \"com.docker.compose.project\"}}\t{{.Label \"com.docker.compose.project.working_dir\"}}\t{{.Label \"com.effigy.checkout\"}}\t{{.Label \"com.effigy.scope\"}}".to_owned(),
    ]
    .into_iter()
    .map(OsString::from)
    .collect::<Vec<_>>();
    let output = run_runtime_command_capture_for_policy_with_absolute_deadline(
        repo_root,
        policy,
        &args,
        "list managed shutdown containers",
        Instant::now() + Duration::from_secs(15),
        Duration::from_secs(15),
    )?;
    ownership.verify_shutdown_listing(policy, &output.stdout)
}

pub fn end_owned_container_process_group(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    pgid: u32,
) -> Result<(), ContainerExecError> {
    if pgid <= 1 {
        return Err(ContainerExecError::Failure {
            command: "end managed exec group".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: format!("invalid managed exec process group {pgid}"),
        });
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let ownership = OwnershipContext::resolve(repo_root, policy)?;
    let output = run_runtime_command_capture_for_policy_with_absolute_deadline(
        repo_root,
        policy,
        &owned_service_listing_args(policy, &policy.primary_service),
        "list managed exec container",
        deadline,
        Duration::from_secs(15),
    )?;
    if output.stdout.iter().all(u8::is_ascii_whitespace) {
        // No running primary means its exec processes have already ended.
        return Ok(());
    }
    let id = ownership.verify_listed_service(&policy.primary_service, &output.stdout)?;
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or_else(|| ContainerExecError::Failure {
            command: "end managed exec group".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: "managed exec group stop exceeded its deadline".to_owned(),
        })?;
    let compose = crate::compose::compose_for_repo(repo_root, policy).map_err(|reason| {
        ContainerExecError::Failure {
            command: "end managed exec group".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: reason,
        }
    })?;
    compose
        .stop_exec_group(&id, pgid, remaining)
        .map_err(map_barge_stop_error)
}

fn map_barge_stop_error(error: barge_containers::Error) -> ContainerExecError {
    match error {
        barge_containers::Error::Io { operation, source } => ContainerExecError::Launch {
            command: operation.to_owned(),
            error: source,
        },
        barge_containers::Error::InvalidSpec(reason)
        | barge_containers::Error::InvalidOutput(reason) => ContainerExecError::Failure {
            command: "end managed exec group".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: reason.to_owned(),
        },
        barge_containers::Error::Deadline(operation) => ContainerExecError::Failure {
            command: operation.to_owned(),
            code: None,
            stdout: String::new(),
            stderr: format!("{operation} exceeded its deadline"),
        },
        barge_containers::Error::Failed { operation, status } => ContainerExecError::Failure {
            command: operation.to_owned(),
            code: status.code(),
            stdout: String::new(),
            stderr: String::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_group_pgid_is_refused_before_runtime_commands() {
        let fixture = tempfile::tempdir().expect("tempdir");
        let policy = crate::policy::model::test_policy(fixture.path());
        for invalid_pgid in [0_u32, 1_u32] {
            let error = end_owned_container_process_group(fixture.path(), &policy, invalid_pgid)
                .expect_err("pgid <= 1 must refuse");
            assert!(
                error.to_string().contains(&format!(
                    "invalid managed exec process group {invalid_pgid}"
                )),
                "{error}"
            );
        }
    }
}
