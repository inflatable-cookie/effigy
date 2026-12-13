//! End managed exec groups using Effigy's current label ownership and
//! [`barge_containers::compose::Compose::stop_exec_group`].
//!
//! Teardown must not require exec readiness, published ports, or an inspect
//! snapshot of a container that may already have disappeared.

use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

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

const DEFAULT_EXEC_GROUP_STOP_BUDGET: Duration = Duration::from_secs(30);
const RECHECK_RUNNING_BUDGET: Duration = Duration::from_secs(10);

fn running_primary_container_id(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    ownership: &OwnershipContext,
    deadline: Instant,
) -> Result<Option<String>, ContainerExecError> {
    let budget = deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .unwrap_or(Duration::from_secs(1));
    let output = run_runtime_command_capture_for_policy_with_absolute_deadline(
        repo_root,
        policy,
        &owned_service_listing_args(policy, &policy.primary_service),
        "list managed exec container",
        deadline,
        budget,
    )?;
    if output.stdout.iter().all(u8::is_ascii_whitespace) {
        // No running primary means its exec processes have already ended.
        return Ok(None);
    }
    ownership
        .verify_listed_service(&policy.primary_service, &output.stdout)
        .map(Some)
}

pub fn end_owned_container_process_group(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    pgid: u32,
) -> Result<(), ContainerExecError> {
    end_owned_container_process_group_within(
        repo_root,
        policy,
        pgid,
        DEFAULT_EXEC_GROUP_STOP_BUDGET,
    )
}

pub fn end_owned_container_process_group_within(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    pgid: u32,
    budget: Duration,
) -> Result<(), ContainerExecError> {
    if pgid <= 1 {
        return Err(ContainerExecError::Failure {
            command: "end managed exec group".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: format!("invalid managed exec process group {pgid}"),
        });
    }
    let deadline = Instant::now() + budget;
    let ownership = OwnershipContext::resolve(repo_root, policy)?;
    let Some(id) = running_primary_container_id(repo_root, policy, &ownership, deadline)? else {
        return Ok(());
    };
    let compose = crate::compose::compose_for_repo(repo_root, policy).map_err(|reason| {
        ContainerExecError::Failure {
            command: "end managed exec group".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: reason,
        }
    })?;
    for attempt in 0..2 {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| ContainerExecError::Failure {
                command: "end managed exec group".to_owned(),
                code: None,
                stdout: String::new(),
                stderr: "managed exec group stop exceeded its deadline".to_owned(),
            })?;
        match compose.stop_exec_group(&id, pgid, remaining) {
            Ok(()) => return Ok(()),
            Err(error) => {
                // `barge-containers::Compose::stop_exec_group` checks
                // `project_ids` (`ps --all`), which still includes a stopped
                // retained container. Re-check whether the primary container is
                // actually still running before treating a failed exec stop as
                // live residue; intentionally give this liveness check its own
                // bounded `RECHECK_RUNNING_BUDGET` so a `stop_exec_group`
                // timeout can still prove a dead container ended.
                let recheck_deadline = Instant::now() + RECHECK_RUNNING_BUDGET;
                match running_primary_container_id(repo_root, policy, &ownership, recheck_deadline)
                {
                    Ok(None) => return Ok(()),
                    Ok(Some(current_id)) if current_id != id => return Ok(()),
                    Ok(Some(_))
                        if attempt == 0
                            && matches!(error, barge_containers::Error::Failed { .. })
                            && deadline
                                .checked_duration_since(Instant::now())
                                .is_some_and(|left| left >= Duration::from_secs(1)) =>
                    {
                        // A heavy compile inside a container can take slightly
                        // longer than `STOP_GROUP`'s post-KILL poll window to
                        // finish exiting `/proc`. Retry once within the budget.
                        continue;
                    }
                    Ok(Some(_)) | Err(_) => {
                        return Err(super::compose_ops::map_barge_error(
                            "end managed exec group",
                            error,
                        ));
                    }
                }
            }
        }
    }
    unreachable!("loop returns on final attempt")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::*;

    struct FakeDockerGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        previous_path: Option<OsString>,
        previous_backend: Option<OsString>,
    }

    impl FakeDockerGuard {
        fn install(bin_dir: &Path) -> Self {
            let lock = crate::test_env_lock();
            let previous_path = std::env::var_os("PATH");
            let previous_backend = std::env::var_os("EFFIGY_COMPOSE_BACKEND");
            let joined = match &previous_path {
                Some(existing) => format!("{}:{}", bin_dir.display(), existing.to_string_lossy()),
                None => bin_dir.display().to_string(),
            };
            unsafe {
                std::env::set_var("PATH", joined);
                std::env::set_var("EFFIGY_COMPOSE_BACKEND", "docker");
            }
            Self {
                _lock: lock,
                previous_path,
                previous_backend,
            }
        }
    }

    impl Drop for FakeDockerGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous_path {
                    Some(value) => std::env::set_var("PATH", value),
                    None => std::env::remove_var("PATH"),
                }
                match &self.previous_backend {
                    Some(value) => std::env::set_var("EFFIGY_COMPOSE_BACKEND", value),
                    None => std::env::remove_var("EFFIGY_COMPOSE_BACKEND"),
                }
            }
        }
    }

    fn setup_fake_docker_fixture(
        mode: &str,
    ) -> (tempfile::TempDir, EffectiveContainerPolicy, PathBuf) {
        let fixture = tempfile::tempdir().expect("tempdir");
        let root = fs::canonicalize(fixture.path()).expect("canonical tempdir");
        let compose_file = root.join("docker-compose.yml");
        fs::write(
            &compose_file,
            "services:\n  app:\n    image: alpine:latest\n",
        )
        .expect("write compose");
        let mut policy = crate::policy::model::test_policy(&root);
        policy.compose_source = crate::EffectiveComposeSource::Direct;
        policy.compose_files = vec![compose_file];
        let state_dir = root.join("state");
        fs::create_dir_all(&state_dir).expect("mkdir state");
        let bin_dir = root.join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        let container_id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let script = format!(
            r#"#!/bin/sh
set -eu
state="{state}"
id="{id}"
project="{project}"
checkout="{checkout}"
mode="{mode}"
cmd="$1"
shift
if [ "$cmd" = "container" ]; then
  cmd="$1"
  shift
fi
case "$cmd" in
  ps)
    all=0
    for arg in "$@"; do
      if [ "$arg" = "--all" ]; then
        all=1
      fi
    done
    if [ "$all" -eq 1 ]; then
      printf '%s\n' "$id"
      exit 0
    fi
    if [ -f "$state/stopped" ]; then
      exit 0
    fi
    printf '%s\tUp 10 seconds\tFalse\t%s\t%s\t\n' "$id" "$checkout" "$checkout"
    ;;
  inspect)
    if [ -f "$state/stopped" ]; then
      printf '[{{"Id":"%s","Name":"/app-1","State":{{"Running":false,"Status":"exited"}},"Config":{{"Labels":{{"com.docker.compose.project":"%s","com.docker.compose.project.working_dir":"%s","com.effigy.checkout":"%s"}}}}}}]\n' "$id" "$project" "$checkout" "$checkout"
    else
      printf '[{{"Id":"%s","Name":"/app-1","State":{{"Running":true,"Status":"running"}},"Config":{{"Labels":{{"com.docker.compose.project":"%s","com.docker.compose.project.working_dir":"%s","com.effigy.checkout":"%s"}}}}}}]\n' "$id" "$project" "$checkout" "$checkout"
    fi
    ;;
  exec)
    count=0
    if [ -f "$state/exec-calls" ]; then
      count=$(cat "$state/exec-calls")
    fi
    count=$((count + 1))
    printf '%s' "$count" > "$state/exec-calls"
    case "$mode" in
      stop_mid_exec)
        : > "$state/stopped"
        exit 1
        ;;
      succeed_on_second)
        if [ "$count" -eq 1 ]; then
          exit 1
        fi
        exit 0
        ;;
      always_fail)
        exit 1
        ;;
    esac
    ;;
  *)
    printf 'unexpected docker command: %s\n' "$cmd" >&2
    exit 1
    ;;
esac
"#,
            state = state_dir.display(),
            id = container_id,
            project = policy.project_name,
            checkout = root.display(),
            mode = mode,
        );
        let docker = bin_dir.join("docker");
        fs::write(&docker, script).expect("write fake docker");
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).expect("chmod docker");
        (fixture, policy, state_dir)
    }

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

    #[test]
    fn exec_group_stop_settles_cleanly_when_container_stops_during_teardown() {
        let (fixture, policy, state_dir) = setup_fake_docker_fixture("stop_mid_exec");
        let _guard = FakeDockerGuard::install(&fixture.path().join("bin"));
        end_owned_container_process_group_within(
            &policy.repo_root,
            &policy,
            4321,
            Duration::from_secs(10),
        )
        .expect("stopped backing container must settle exec group cleanly");
        assert_eq!(
            fs::read_to_string(state_dir.join("exec-calls")).expect("exec calls"),
            "1"
        );
    }

    #[test]
    fn exec_group_stop_retries_once_when_heavy_compile_drains_on_second_attempt() {
        let (fixture, policy, state_dir) = setup_fake_docker_fixture("succeed_on_second");
        let _guard = FakeDockerGuard::install(&fixture.path().join("bin"));
        end_owned_container_process_group_within(
            &policy.repo_root,
            &policy,
            4321,
            Duration::from_secs(10),
        )
        .expect("second attempt should observe draining group ended");
        assert_eq!(
            fs::read_to_string(state_dir.join("exec-calls")).expect("exec calls"),
            "2"
        );
    }

    #[test]
    fn exec_group_stop_preserves_error_when_live_group_survives_on_running_container() {
        let (fixture, policy, state_dir) = setup_fake_docker_fixture("always_fail");
        let _guard = FakeDockerGuard::install(&fixture.path().join("bin"));
        let error = end_owned_container_process_group_within(
            &policy.repo_root,
            &policy,
            4321,
            Duration::from_secs(10),
        )
        .expect_err("surviving live group on a running container must fail closed");
        assert!(
            error.to_string().contains("end managed exec group"),
            "{error}"
        );
        assert_eq!(
            fs::read_to_string(state_dir.join("exec-calls")).expect("exec calls"),
            "2"
        );
    }
}
