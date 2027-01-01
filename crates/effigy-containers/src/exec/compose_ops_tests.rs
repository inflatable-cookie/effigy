#![cfg(test)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use super::*;
use crate::exec::process::error_is_timeout;

pub(crate) struct PathGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous_path: Option<OsString>,
    previous_backend: Option<OsString>,
}

impl PathGuard {
    pub(crate) fn with_docker_bin(bin_dir: &Path) -> Self {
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

pub(crate) fn write_fake_docker(root: &Path, body: &str) -> PathBuf {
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

/// Fake-colima teardown environment: every `colima` invocation is recorded
/// and succeeds, so tests count how often a teardown reaches the guest
/// VirtioFS cache drop.
struct ColimaTeardownEnv {
    _lock: std::sync::MutexGuard<'static, ()>,
    previous: Vec<(&'static str, Option<OsString>)>,
    _temp: tempfile::TempDir,
    root: PathBuf,
    calls: PathBuf,
}

impl ColimaTeardownEnv {
    fn install() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().join("repo");
        fs::create_dir_all(&root).expect("mkdir repo");
        fs::write(
            root.join("compose.yml"),
            "services:\n  app:\n    image: alpine\n",
        )
        .expect("write compose file");
        let home = temp.path().join("home");
        fs::create_dir_all(home.join(".colima")).expect("mkdir colima home");
        let calls = temp.path().join("colima-calls.log");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            calls.display()
        );
        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).expect("mkdir bin");
        let colima = bin_dir.join("colima");
        fs::write(&colima, script).expect("write fake colima");
        fs::set_permissions(&colima, fs::Permissions::from_mode(0o755)).expect("chmod fake colima");
        let lock = crate::test_env_lock();
        let path = format!(
            "{}:{}",
            bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let vars: [(&'static str, Option<OsString>); 5] = [
            ("PATH", Some(OsString::from(path))),
            ("EFFIGY_COMPOSE_BACKEND", Some(OsString::from("colima"))),
            ("HOME", Some(home.as_os_str().to_owned())),
            (
                "COLIMA_HOME",
                Some(home.join(".colima").as_os_str().to_owned()),
            ),
            ("LIMA_HOME", Some(home.join("_lima").as_os_str().to_owned())),
        ];
        let previous = vars
            .iter()
            .map(|(key, _)| (*key, std::env::var_os(key)))
            .collect();
        for (key, value) in &vars {
            match value {
                Some(value) => unsafe {
                    std::env::set_var(key, value);
                },
                None => unsafe {
                    std::env::remove_var(key);
                },
            }
        }
        Self {
            _lock: lock,
            previous,
            _temp: temp,
            root,
            calls,
        }
    }

    fn policy(&self) -> crate::EffectiveContainerPolicy {
        let mut policy = crate::policy::model::test_policy(&self.root);
        policy.compose_files = vec![self.root.join("compose.yml")];
        policy
    }

    fn colima_calls(&self) -> Vec<String> {
        fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Guest VirtioFS cache-drop invocations: `colima ssh ... drop_caches`.
    fn release_invocations(calls: &[String]) -> Vec<&String> {
        calls
            .iter()
            .filter(|call| call.contains("drop_caches"))
            .collect()
    }
}

impl Drop for ColimaTeardownEnv {
    fn drop(&mut self) {
        for (key, value) in self.previous.drain(..) {
            match value {
                Some(value) => unsafe {
                    std::env::set_var(key, value);
                },
                None => unsafe {
                    std::env::remove_var(key);
                },
            }
        }
    }
}

/// The teardown itself performs no VirtioFS release: the runtime's
/// `container down` and `reset` paths run post-teardown inventory and volume
/// commands after `shutdown_container_with_progress` returns, then release
/// exactly once at the very end. A release here would run before those
/// commands reopen worktree files and fire a second time (effigy#1241).
#[test]
fn shutdown_teardown_performs_no_virtiofs_release() {
    let env = ColimaTeardownEnv::install();
    let policy = env.policy();

    shutdown_container_with_progress(&env.root, &policy, false, &mut |_| {})
        .expect("teardown through fake colima");

    let calls = env.colima_calls();
    assert!(
        calls.iter().any(|call| call.contains("down")),
        "the teardown must reach `compose down` through fake colima: {calls:?}"
    );
    assert!(
        ColimaTeardownEnv::release_invocations(&calls).is_empty(),
        "`shutdown_container_with_progress` must not release VirtioFS references; \
         its caller releases once at the end of the teardown: {calls:?}"
    );
}

/// The direct `shutdown_container` wrapper owns no post-teardown steps, so it
/// releases the profile's VirtioFS references once, at the end of its own
/// teardown (effigy#1241).
#[test]
fn shutdown_container_wrapper_releases_virtiofs_references_exactly_once() {
    let env = ColimaTeardownEnv::install();
    let policy = env.policy();

    super::super::implementation::shutdown_container(&env.root, &policy)
        .expect("teardown through fake colima");

    let calls = env.colima_calls();
    assert!(
        calls.iter().any(|call| call.contains("down")),
        "the teardown must reach `compose down` through fake colima: {calls:?}"
    );
    assert_eq!(
        ColimaTeardownEnv::release_invocations(&calls).len(),
        1,
        "`shutdown_container` must release VirtioFS references exactly once, \
         after its teardown: {calls:?}"
    );
}

/// The end-of-teardown release itself runs the guest cache drop exactly once,
/// so each runtime teardown path that calls it after its post-teardown steps
/// pays one `colima ssh` round-trip (effigy#1241).
#[test]
fn virtiofs_release_after_teardown_runs_the_guest_cache_drop_once() {
    let env = ColimaTeardownEnv::install();
    let policy = env.policy();

    super::super::colima_runtime::release_colima_virtiofs_references_after_teardown(
        &env.root, &policy,
    );

    let calls = env.colima_calls();
    assert_eq!(
        ColimaTeardownEnv::release_invocations(&calls).len(),
        1,
        "one release must run one guest cache drop: {calls:?}"
    );
}

fn compose_yaml_with_services(names: &[&str]) -> String {
    let mut body = String::from("services:\n");
    for name in names {
        body.push_str(&format!("  {name}:\n    image: alpine\n"));
    }
    body
}

#[test]
fn shutdown_timeout_for_policy_uses_60s_floor_and_scales_one_and_two_services() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();

    let empty_policy = crate::policy::model::test_policy(root);
    assert_eq!(
        shutdown_timeout_for_policy(&empty_policy),
        Duration::from_secs(60)
    );

    for (services, expected_secs) in [(&[][..], 60), (&["web"][..], 85), (&["web", "db"][..], 110)]
    {
        let compose = root.join(format!("compose-{}.yml", services.len()));
        fs::write(&compose, compose_yaml_with_services(services)).expect("write compose");
        let mut policy = crate::policy::model::test_policy(root);
        policy.compose_files = vec![compose];
        assert_eq!(
            shutdown_timeout_for_policy(&policy),
            Duration::from_secs(expected_secs),
            "unexpected timeout for service count {}",
            services.len(),
        );
    }
}

#[test]
fn shutdown_timeout_for_policy_scales_with_service_count_and_deduplicates_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();

    let five_compose = root.join("five.yml");
    fs::write(
        &five_compose,
        compose_yaml_with_services(&["web", "api", "worker", "db", "redis"]),
    )
    .expect("write five");
    let mut five_policy = crate::policy::model::test_policy(root);
    five_policy.compose_files = vec![five_compose.clone()];
    assert_eq!(
        shutdown_timeout_for_policy(&five_policy),
        Duration::from_secs(185)
    );
    assert_eq!(
        shutdown_timeout_for_policy_with_grace(&five_policy, Some(20)),
        Duration::from_secs(235)
    );

    let seven_compose = root.join("seven.yml");
    fs::write(
        &seven_compose,
        compose_yaml_with_services(&["web", "api", "worker", "cron", "db", "redis", "mailpit"]),
    )
    .expect("write seven");
    let mut seven_policy = crate::policy::model::test_policy(root);
    seven_policy.compose_files = vec![seven_compose];
    assert_eq!(
        shutdown_timeout_for_policy(&seven_policy),
        Duration::from_secs(235)
    );

    let override_compose = root.join("override.yml");
    fs::write(
        &override_compose,
        compose_yaml_with_services(&["web", "db", "proxy", "search"]),
    )
    .expect("write override");
    let mut multi_policy = crate::policy::model::test_policy(root);
    multi_policy.compose_files = vec![five_compose, override_compose];
    assert_eq!(
        shutdown_timeout_for_policy(&multi_policy),
        Duration::from_secs(235)
    );
}

#[test]
fn shutdown_timeout_for_policy_caps_large_stacks_at_300s() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let names = (0..20)
        .map(|index| format!("svc-{index}"))
        .collect::<Vec<_>>();
    let refs = names.iter().map(String::as_str).collect::<Vec<_>>();
    let compose = root.join("large.yml");
    fs::write(&compose, compose_yaml_with_services(&refs)).expect("write large");
    let mut policy = crate::policy::model::test_policy(root);
    policy.compose_files = vec![compose];

    assert_eq!(
        shutdown_timeout_for_policy(&policy),
        Duration::from_secs(300)
    );
}

#[test]
fn shutdown_timeout_for_policy_falls_back_gracefully_for_missing_or_invalid_compose_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();

    let mut missing_policy = crate::policy::model::test_policy(root);
    missing_policy.compose_files = vec![root.join("missing.compose.yml")];
    assert_eq!(
        shutdown_timeout_for_policy(&missing_policy),
        Duration::from_secs(85)
    );
    assert_eq!(
        shutdown_timeout_for_policy_with_grace(&missing_policy, Some(60)),
        Duration::from_secs(135)
    );

    let invalid = root.join("invalid.compose.yml");
    fs::write(&invalid, "services: [\n").expect("write invalid yaml");
    let mut invalid_policy = crate::policy::model::test_policy(root);
    invalid_policy.compose_files = vec![invalid];
    assert_eq!(
        shutdown_timeout_for_policy(&invalid_policy),
        Duration::from_secs(85)
    );
}

#[test]
fn compose_down_deadline_error_states_timeout_and_background_settlement_guidance() {
    let temp = tempfile::tempdir().expect("tempdir");
    let mut policy = crate::policy::model::test_policy(temp.path());
    policy.name = "staging".to_owned();

    let error = map_compose_down_error(
        "docker compose down",
        &policy,
        Duration::from_secs(135),
        barge_containers::Error::Deadline("compose down"),
    );

    assert!(error_is_timeout(&error), "unexpected error: {error}");
    let rendered = error.to_string();
    assert!(rendered.contains("135s"), "{rendered}");
    assert!(
        rendered.contains("finish stopping in the background"),
        "{rendered}"
    );
    assert!(
        rendered.contains(
            "re-running `effigy container staging down` settles state and removes any remaining gateway routes"
        ),
        "{rendered}"
    );
    assert!(
        !rendered.contains("`effigy container down`"),
        "named environment recovery must preserve `staging`: {rendered}"
    );

    policy.name.clear();
    let unnamed_error = map_compose_down_error(
        "docker compose down",
        &policy,
        Duration::from_secs(60),
        barge_containers::Error::Deadline("compose down"),
    );
    assert!(
        unnamed_error
            .to_string()
            .contains("re-running `effigy container down`"),
        "{unnamed_error}"
    );
}

#[test]
fn compose_down_timeout_through_barge_preserves_selected_environment_name() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    fs::write(
        root.join("compose.yml"),
        "services:\n  app:\n    image: alpine\n",
    )
    .expect("write compose");
    let bin_dir = write_fake_docker(root, "#!/bin/sh\nsleep 5\n");
    let _guard = PathGuard::with_docker_bin(&bin_dir);
    let mut policy = crate::policy::model::test_policy(root);
    policy.name = "staging".to_owned();
    policy.compose_files = vec![root.join("compose.yml")];

    let error = run_parsed_compose_via_barge(
        root,
        &policy,
        ParsedComposeSubcommand::Down {
            remove_volumes: false,
            remove_orphans: true,
            grace_secs: None,
        },
        "docker compose down",
        &[],
        None,
        &mut |_| {},
        Some(Instant::now() + Duration::from_millis(150)),
        None,
    )
    .expect_err("timed-out compose down must surface deadline error");

    assert!(error_is_timeout(&error), "unexpected error: {error}");
    let rendered = error.to_string();
    assert!(
        rendered.contains("re-running `effigy container staging down` settles state and removes any remaining gateway routes"),
        "{rendered}"
    );
}

#[test]
fn compose_down_timeout_through_barge_for_inline_workspace_avoids_named_container_command() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().join("demo");
    fs::create_dir_all(root.join(".git")).expect("mkdir demo repo");
    let bin_dir = write_fake_docker(temp.path(), "#!/bin/sh\nsleep 5\n");
    let _guard = PathGuard::with_docker_bin(&bin_dir);
    let inline = effigy_manifest::ManifestInlineWorkspaceContainerConfig {
        image: Some("alpine:3.20".to_owned()),
        mount: Some("./:/workspace".to_owned()),
        extra: Default::default(),
    };
    let policy = crate::load_inline_workspace_container_policy(&root, "dev__app", &inline, None)
        .expect("inline workspace policy");
    assert!(policy.is_inline_workspace());

    let deadline_rendered = map_compose_down_error(
        "docker compose down",
        &policy,
        Duration::from_secs(60),
        barge_containers::Error::Deadline("compose down"),
    )
    .to_string();
    assert!(deadline_rendered.contains("60s"), "{deadline_rendered}");
    assert!(
        deadline_rendered.contains("inline workspace `dev__app`"),
        "{deadline_rendered}"
    );
    assert!(
        deadline_rendered.contains(&policy.project_name),
        "{deadline_rendered}"
    );
    assert!(
        !deadline_rendered.contains("effigy container "),
        "inline workspace recovery must not recommend a named container command: {deadline_rendered}"
    );

    let error = run_parsed_compose_via_barge(
        &root,
        &policy,
        ParsedComposeSubcommand::Down {
            remove_volumes: false,
            remove_orphans: true,
            grace_secs: None,
        },
        "docker compose down",
        &[],
        None,
        &mut |_| {},
        Some(Instant::now() + Duration::from_millis(150)),
        None,
    )
    .expect_err("timed-out inline workspace compose down must surface deadline error");

    assert!(error_is_timeout(&error), "unexpected error: {error}");
    let rendered = error.to_string();
    assert!(
        rendered.contains("inline workspace `dev__app`"),
        "{rendered}"
    );
    assert!(rendered.contains(&policy.project_name), "{rendered}");
    assert!(
        !rendered.contains("effigy container "),
        "inline workspace recovery must not recommend `effigy container <name> down`: {rendered}"
    );
}

#[test]
fn compose_up_accepts_fresh_and_current_checkout_volumes() {
    for existing in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        fs::write(
            &compose,
            "services:\n  app:\n    image: alpine\n    volumes: ['data:/data']\nvolumes:\n  data:\n    name: fixture-data\n",
        )
        .unwrap();
        let calls = root.join("calls");
        let inspect = root.join("inspect.json");
        if existing {
            fs::write(
                &inspect,
                serde_json::to_vec(&serde_json::json!([{
                    "Name": "fixture-data",
                    "Labels": {"com.effigy.repo-root": root}
                }]))
                .unwrap(),
            )
            .unwrap();
        }
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{calls}'
case " $* " in
  *' volume ls --quiet '*) [ ! -f '{inspect}' ] || printf '%s\n' fixture-data ;;
  *' volume inspect fixture-data '*) /bin/cat '{inspect}' ;;
  *' up --detach '*) printf '%s' created > '{created}' ;;
esac
"#,
            calls = calls.display(),
            inspect = inspect.display(),
            created = root.join("applied").display(),
        );
        let bin = write_fake_docker(&root, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        let previous_home = std::env::var_os("EFFIGY_TEST_CONTAINERS_HOME");
        // The fixture PATH guard serializes access to environment variables.
        unsafe { std::env::set_var("EFFIGY_TEST_CONTAINERS_HOME", home.join(".effigy")) };
        let mut policy = crate::policy::model::test_policy(&root);
        policy.compose_files = vec![compose];
        let result = run_compose_up_with_env_owner(
            &root,
            &policy,
            &ComposeUpRequest {
                detached: true,
                ..Default::default()
            },
            "docker compose up",
            &[],
            None,
            &mut |_| {},
            None,
            None,
        );
        unsafe {
            match previous_home {
                Some(value) => std::env::set_var("EFFIGY_TEST_CONTAINERS_HOME", value),
                None => std::env::remove_var("EFFIGY_TEST_CONTAINERS_HOME"),
            }
        }
        result.unwrap();
        let calls = fs::read_to_string(calls).unwrap();
        assert!(calls.contains("volume ls --quiet"), "{calls}");
        let create_pos = calls.find("volume create");
        let inspect_pos = calls.find("volume inspect fixture-data");
        if existing {
            assert!(create_pos.is_none(), "{calls}");
            assert!(inspect_pos.is_some(), "{calls}");
        } else {
            let create_pos = create_pos.expect("absent volume is created before compose up");
            let inspect_pos =
                inspect_pos.expect("created persistent volume is inspected to verify its nonce");
            assert!(create_pos < inspect_pos, "{calls}");
        }
        assert!(root.join("applied").is_file(), "{calls}");
    }
}

#[test]
fn compose_up_override_files_replace_compose_file_arguments_while_keeping_project_dir() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let original = root.join("compose.yml");
    let override_file = root.join("recovery.yml");
    fs::write(&original, "services:\n  app:\n    image: alpine\n").unwrap();
    fs::write(&override_file, "services:\n  app:\n    image: alpine\n").unwrap();
    let calls = root.join("calls.log");
    let env_log = root.join("env.log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nprintf '%s\\n' \"$EFFIGY_RECOVERY_SECRET\" >> '{}'\n",
        calls.display(),
        env_log.display()
    );
    let bin_dir = write_fake_docker(root, &script);
    let _guard = PathGuard::with_docker_bin(&bin_dir);
    let mut policy = crate::policy::model::test_policy(root);
    policy.compose_files = vec![original.clone()];

    run_compose_up_with_env_owner(
        root,
        &policy,
        &ComposeUpRequest {
            detached: true,
            force_recreate: false,
            no_deps: true,
            services: vec!["app".to_owned()],
            compose_files_override: Some(vec![override_file.clone()]),
            ..Default::default()
        },
        "docker compose recreate ephemeral port",
        &[(
            "EFFIGY_RECOVERY_SECRET".to_owned(),
            OsString::from("kept-value"),
        )],
        None,
        &mut |_| {},
        None,
        None,
    )
    .expect("override compose up succeeds");

    let recorded = fs::read_to_string(&calls).unwrap();
    let seen_env = fs::read_to_string(&env_log).unwrap();
    assert!(
        recorded.contains(&override_file.display().to_string()),
        "{recorded}"
    );
    assert!(
        !recorded.contains(&original.display().to_string()),
        "{recorded}"
    );
    assert!(
        recorded.contains(&format!("--project-directory {}", root.display())),
        "{recorded}"
    );
    assert!(recorded.contains("--no-deps app"), "{recorded}");
    assert!(!recorded.contains("--force-recreate"), "{recorded}");
    assert_eq!(seen_env.trim(), "kept-value", "{seen_env}");
}

#[test]
fn ordinary_compose_up_uses_persisted_ephemeral_port_recovery_and_down_clears_it() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path();
    let original = root.join("compose.yml");
    fs::write(
        &original,
        "services:\n  mailpit:\n    image: axllent/mailpit\n    ports:\n      - \"127.0.0.1::8025\"\n",
    )
    .unwrap();
    let calls = root.join("calls.log");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
        calls.display()
    );
    let bin_dir = write_fake_docker(root, &script);
    let _guard = PathGuard::with_docker_bin(&bin_dir);
    let mut policy = crate::policy::model::test_policy(root);
    policy.compose_files = vec![original.clone()];

    // Simulate a completed bring-up recovery for mailpit:8025 -> 58917.
    let allocations = BTreeMap::from([(("mailpit".to_owned(), 8025), 58917)]);
    let mut tx = crate::policy::ports::PortRecoveryTransaction::begin(root, &policy);
    let recovered = tx.stage(&allocations).expect("stage recovery");
    tx.record_applied(&allocations);
    tx.commit();

    // A later ordinary apply (e.g. Task, Rhai, Deferral, DataSeed, or
    // `container up`) passes `compose_files_override: None` and must still
    // use the recovered Compose file with the pinned host port.
    run_compose_up_with_env_owner(
        root,
        &policy,
        &ComposeUpRequest {
            detached: true,
            compose_files_override: None,
            ..Default::default()
        },
        "docker compose up",
        &[],
        None,
        &mut |_| {},
        None,
        None,
    )
    .expect("ordinary compose up succeeds");

    let recorded = fs::read_to_string(&calls).unwrap();
    assert!(
        recorded.contains(&recovered[0].display().to_string()),
        "{recorded}"
    );
    assert!(
        !recorded.contains(&original.display().to_string()),
        "{recorded}"
    );
    let recovered_yaml = fs::read_to_string(&recovered[0]).unwrap();
    assert!(
        recovered_yaml.contains("127.0.0.1:58917:8025"),
        "{recovered_yaml}"
    );

    // `compose down` clears the persisted recovery so the next bring-up starts fresh.
    shutdown_container_with_progress(root, &policy, false, &mut |_| {})
        .expect("compose down succeeds");
    let spec_after_down =
        crate::compose::compose_spec_for_repo(root, &policy).expect("compose spec after down");
    assert_eq!(spec_after_down.files, vec![original]);
    assert!(!recovered[0].exists());
}
