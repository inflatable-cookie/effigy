#![cfg(test)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::*;
use crate::exec::process::error_is_timeout;

struct PathGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous_path: Option<OsString>,
    previous_backend: Option<OsString>,
}

impl PathGuard {
    fn with_docker_bin(bin_dir: &Path) -> Self {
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

impl Drop for PathGuard {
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

fn write_fake_docker(root: &Path, body: &str) -> PathBuf {
    let bin_dir = root.join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    let docker = bin_dir.join("docker");
    fs::write(&docker, body).expect("write fake docker");
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).expect("chmod docker");
    bin_dir
}

#[test]
fn compose_up_refuses_expired_deadline_before_first_launch() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    fs::write(
        root.join("compose.yml"),
        "services:\n  app:\n    image: alpine\n",
    )
    .unwrap();
    let calls = root.join("calls.log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
        calls.display()
    );
    let bin_dir = write_fake_docker(root, &script);
    let _guard = PathGuard::with_docker_bin(&bin_dir);
    let mut policy = crate::policy::model::test_policy(root);
    policy.compose_files = vec![root.join("compose.yml")];

    let request = ComposeUpRequest {
        detached: true,
        ..Default::default()
    };
    let error = run_compose_up_with_env_owner(
        root,
        &policy,
        &request,
        "docker compose up",
        &[],
        None,
        &mut |_| {},
        Some(Instant::now() - Duration::from_millis(5)),
        None,
    )
    .expect_err("expired deadline must refuse before first launch");

    assert!(error_is_timeout(&error), "unexpected error: {error}");
    assert!(
        !calls.exists(),
        "expired deadline must not spawn docker: {:?}",
        fs::read_to_string(&calls)
    );
}

#[test]
fn compose_up_refuses_conflict_retry_when_deadline_expires_during_cleanup() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    fs::write(
        root.join("compose.yml"),
        "services:\n  app:\n    image: alpine\n",
    )
    .unwrap();
    let calls = root.join("calls.log");
    let conflict_id = "c0ffee1234567890c0ffee1234567890c0ffee1234567890c0ffee1234567890";
    let project = "effigy-compose-deadline-retry";
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{calls}'
case " $* " in
  *" inspect "*)
    printf '[{{"Id":"{conflict_id}","Config":{{"Labels":{{"com.docker.compose.project":"{project}"}}}}}}]\n'
    ;;
  *" stop "*|*" rm "*)
    sleep 5
    ;;
  *" up "*)
    printf 'msg="name-store error: name \"%s-app-1\" is already used by ID %s"\n' '{project}' '{conflict_id}' >&2
    exit 1
    ;;
esac
"#,
        calls = calls.display(),
        conflict_id = conflict_id,
        project = project,
    );
    let bin_dir = write_fake_docker(root, &script);
    let _guard = PathGuard::with_docker_bin(&bin_dir);
    let mut policy = crate::policy::model::test_policy(root);
    policy.project_name = project.to_owned();
    policy.compose_files = vec![root.join("compose.yml")];

    let started = Instant::now();
    let request = ComposeUpRequest {
        detached: true,
        ..Default::default()
    };
    let error = run_compose_up_with_env_owner(
        root,
        &policy,
        &request,
        "docker compose up",
        &[],
        None,
        &mut |_| {},
        Some(started + Duration::from_millis(1000)),
        None,
    )
    .expect_err("expired deadline during conflict cleanup must refuse removal and retry");

    assert!(error_is_timeout(&error), "unexpected error: {error}");
    assert!(
        started.elapsed() < Duration::from_millis(3000),
        "cleanup child was not bounded by caller deadline: elapsed={:?}",
        started.elapsed()
    );
    let recorded = fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        recorded.contains("inspect"),
        "initial conflict should have triggered cleanup inspect: {recorded}"
    );
    assert!(
        recorded.contains("stop"),
        "inspect should have proceeded to bounded stop before deadline: {recorded}"
    );
    assert!(
        !recorded
            .lines()
            .any(|line| line.split_whitespace().any(|tok| tok == "rm")),
        "expired deadline during stop must refuse subsequent rm: {recorded}"
    );
    let up_count = recorded
        .lines()
        .filter(|line| line.contains("compose") && line.contains(" up "))
        .count();
    assert_eq!(
        up_count, 1,
        "expired deadline must prevent conflict retry compose up: {recorded}"
    );
}

#[test]
fn compose_up_refuses_stop_and_rm_when_deadline_expires_during_inspect() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    fs::write(
        root.join("compose.yml"),
        "services:\n  app:\n    image: alpine\n",
    )
    .unwrap();
    let calls = root.join("calls.log");
    let conflict_id = "c0ffee1234567890c0ffee1234567890c0ffee1234567890c0ffee1234567890";
    let project = "effigy-compose-deadline-inspect";
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{calls}'
case " $* " in
  *" inspect "*)
    sleep 5
    printf '[{{"Id":"{conflict_id}","Config":{{"Labels":{{"com.docker.compose.project":"{project}"}}}}}}]\n'
    ;;
  *" up "*)
    printf 'msg="name-store error: name \"%s-app-1\" is already used by ID %s"\n' '{project}' '{conflict_id}' >&2
    exit 1
    ;;
esac
"#,
        calls = calls.display(),
        conflict_id = conflict_id,
        project = project,
    );
    let bin_dir = write_fake_docker(root, &script);
    let _guard = PathGuard::with_docker_bin(&bin_dir);
    let mut policy = crate::policy::model::test_policy(root);
    policy.project_name = project.to_owned();
    policy.compose_files = vec![root.join("compose.yml")];

    let started = Instant::now();
    let request = ComposeUpRequest {
        detached: true,
        ..Default::default()
    };
    let error = run_compose_up_with_env_owner(
        root,
        &policy,
        &request,
        "docker compose up",
        &[],
        None,
        &mut |_| {},
        Some(started + Duration::from_millis(1000)),
        None,
    )
    .expect_err("expired deadline during conflict inspect must refuse stop, rm, and retry");

    assert!(error_is_timeout(&error), "unexpected error: {error}");
    assert!(
        started.elapsed() < Duration::from_millis(3000),
        "inspect child was not bounded by caller deadline: elapsed={:?}",
        started.elapsed()
    );
    let recorded = fs::read_to_string(&calls).unwrap_or_default();
    assert!(
        recorded.contains("inspect"),
        "initial conflict should have triggered bounded inspect: {recorded}"
    );
    assert!(
        !recorded.lines().any(|line| line
            .split_whitespace()
            .any(|tok| tok == "stop" || tok == "rm")),
        "expired deadline during inspect must refuse stop and rm: {recorded}"
    );
    let up_count = recorded
        .lines()
        .filter(|line| line.contains("compose") && line.contains(" up "))
        .count();
    assert_eq!(
        up_count, 1,
        "expired deadline must prevent conflict retry compose up: {recorded}"
    );
}

#[test]
fn conflict_cleanup_refuses_any_subprocess_when_deadline_already_expired() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let calls = root.join("calls.log");
    let conflict_id = "c0ffee1234567890c0ffee1234567890c0ffee1234567890c0ffee1234567890";
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
        calls.display()
    );
    let bin_dir = write_fake_docker(root, &script);
    let _guard = PathGuard::with_docker_bin(&bin_dir);
    let policy = crate::policy::model::test_policy(root);

    let stderr =
        format!("msg=\"name-store error: name \\\"app-1\\\" is already used by ID {conflict_id}\"");
    let error = take_stale_owned_container(
        root,
        &policy,
        "",
        &stderr,
        Some(Instant::now() - Duration::from_millis(5)),
    )
    .expect_err("already-expired deadline must refuse inspect/stop/rm before spawn");

    assert!(error_is_timeout(&error), "unexpected error: {error}");
    assert!(
        !calls.exists(),
        "already-expired deadline must not spawn inspect/stop/rm: {:?}",
        fs::read_to_string(&calls)
    );
}

#[test]
fn prepare_compose_logs_command_uses_barge_logs_flags() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    fs::write(
        root.join("compose.yml"),
        "services:\n  app:\n    image: alpine\n",
    )
    .unwrap();
    let bin_dir = write_fake_docker(root, "#!/bin/sh\nexit 0\n");
    let _guard = PathGuard::with_docker_bin(&bin_dir);
    let mut policy = crate::policy::model::test_policy(root);
    policy.project_name = "demo-proj".to_owned();
    policy.compose_files = vec![root.join("compose.yml")];

    let mut options = LogsOptions::default();
    options.follow = true;
    options.tail = Some(100);
    options.services = vec!["app".to_owned()];
    let (program, args) = prepare_compose_logs_command(root, &policy, &options)
        .expect("prepare compose logs invocation");

    assert!(
        program.to_string_lossy().ends_with("docker"),
        "program={program:?}"
    );
    let rendered = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(rendered.contains(&"compose".to_owned()), "{rendered:?}");
    assert!(
        rendered.contains(&"--project-name".to_owned()),
        "{rendered:?}"
    );
    assert!(rendered.contains(&"demo-proj".to_owned()), "{rendered:?}");
    assert!(rendered.contains(&"logs".to_owned()), "{rendered:?}");
    assert!(rendered.contains(&"--follow".to_owned()), "{rendered:?}");
    assert!(rendered.contains(&"--tail=100".to_owned()), "{rendered:?}");
    assert!(rendered.contains(&"app".to_owned()), "{rendered:?}");
}
