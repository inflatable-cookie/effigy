use std::ffi::OsString;
use std::path::Path;

use effigy_containers::exec::{shutdown_container_with_progress, ProgressEvent};
use effigy_containers::{
    BackendId, ContainerAction, EffectiveComposeSource, EffectiveContainerPolicy,
};
use serde_yaml::{Mapping, Value};

use crate::container_manager::runtime_invocation_plan;
use crate::signals::run_runtime_plan_capture;
use crate::EffigyRuntimeError;

/// An uninitialized scoped checkout has nothing it may stop or reset.
pub(super) fn can_prepare_shutdown(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<bool, EffigyRuntimeError> {
    let uninitialized_runtime_scope = policy.render.is_some()
        && effigy_core::worktree_scope::is_runtime_scoped(repo_root)
            .map_err(|e| EffigyRuntimeError::task_invocation(e.to_string()))?
        && effigy_core::worktree_scope::load(repo_root)
            .map_err(|e| EffigyRuntimeError::task_invocation(e.to_string()))?
            .is_none();
    Ok(!uninitialized_runtime_scope)
}

/// Publishes the render a shutdown runs against. Called before the
/// environment's transition begins: publication takes its own gated run.
pub(super) fn prepare_shutdown(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<bool, EffigyRuntimeError> {
    if !can_prepare_shutdown(repo_root, policy)? {
        return Ok(false);
    }
    if policy.render.is_some() {
        effigy_containers::policy::render::prepare(policy)
            .map_err(|e| EffigyRuntimeError::task_invocation(e.to_string()))?;
    }
    Ok(true)
}

/// The backend effect of a shutdown: stop and dismantle the Compose project
/// through Barge [`Compose`].
pub(super) fn run_shutdown_compose(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), EffigyRuntimeError> {
    run_shutdown_compose_with_progress(repo_root, policy, &mut |_| {})
}

/// [`run_shutdown_compose`], forwarding typed Barge [`ProgressEvent`] updates
/// so `container down` can name the service it is working on as it happens
/// (effigy#313).
pub(super) fn run_shutdown_compose_with_progress(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    progress: &mut dyn FnMut(ProgressEvent),
) -> Result<(), EffigyRuntimeError> {
    shutdown_container_with_progress(repo_root, policy, false, progress)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))
}

pub(super) fn remove_generated_service_images(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), EffigyRuntimeError> {
    if policy.compose_source != EffectiveComposeSource::Generated {
        return Ok(());
    }

    let Some(compose_file) = policy.compose_files.first() else {
        return Ok(());
    };
    if !compose_file.exists() {
        return Ok(());
    }

    let image_refs = load_generated_service_image_refs(compose_file, &policy.project_name)?;
    for image_ref in image_refs {
        remove_runtime_image_allow_missing(repo_root, policy, &image_ref)?;
    }
    Ok(())
}

fn load_generated_service_image_refs(
    compose_file: &Path,
    project_name: &str,
) -> Result<Vec<String>, EffigyRuntimeError> {
    let content = std::fs::read_to_string(compose_file).map_err(|error| {
        EffigyRuntimeError::task_invocation(format!(
            "failed to read generated compose file {} while resolving built images: {error}",
            compose_file.display()
        ))
    })?;
    let parsed: Value = serde_yaml::from_str(&content).map_err(|error| {
        EffigyRuntimeError::task_invocation(format!(
            "failed to parse generated compose file {} while resolving built images: {error}",
            compose_file.display()
        ))
    })?;
    Ok(select_generated_service_image_refs(&parsed, project_name))
}

pub fn select_generated_service_image_refs(parsed: &Value, project_name: &str) -> Vec<String> {
    let Some(services) = parsed.get("services").and_then(Value::as_mapping) else {
        return Vec::new();
    };

    services
        .iter()
        .filter_map(|(service_name, service_def)| {
            let service_name = service_name.as_str()?;
            let service_def: &Mapping = service_def.as_mapping()?;
            service_def.get("build")?;
            if let Some(image) = service_def
                .get("image")
                .and_then(Value::as_str)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
            {
                return Some(image.to_owned());
            }
            Some(format!("{project_name}-{service_name}:latest"))
        })
        .collect()
}

fn remove_runtime_image_allow_missing(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    image_ref: &str,
) -> Result<(), EffigyRuntimeError> {
    let docker_args = vec![
        OsString::from("image"),
        OsString::from("rm"),
        OsString::from("-f"),
        OsString::from(image_ref),
    ];
    let mut plan = runtime_invocation_plan(
        repo_root,
        policy,
        "docker",
        &docker_args,
        ContainerAction::Shutdown,
        &format!("remove generated image `{image_ref}`"),
    )?;

    // Image deletion runs after reset's cache drop. It has no local inputs,
    // so don't let Colima reopen the worktree as the guest working directory.
    if plan.backend_id == BackendId::colima_nerdctl() {
        plan.repo_root = Path::new("/").to_owned();
    }
    let output = run_runtime_plan_capture(&plan)?;
    if output.status.success() || image_remove_failure_is_missing(&output) {
        return Ok(());
    }
    Err(EffigyRuntimeError::task_invocation(format!(
        "failed to remove generated image `{image_ref}` ({})\nstdout:\n{}\nstderr:\n{}",
        effigy_ui::human::exit_code(output.status.code()),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )))
}

fn image_remove_failure_is_missing(output: &std::process::Output) -> bool {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = format!("{stdout}\n{stderr}").to_ascii_lowercase();
    combined.contains("no such image")
        || combined.contains("not found")
        || combined.contains("no such object")
}

#[cfg(test)]
mod tests {
    use super::select_generated_service_image_refs;

    #[test]
    fn generated_service_image_refs_use_declared_image_when_present() {
        let parsed: serde_yaml::Value = serde_yaml::from_str(
            r#"
services:
  app:
    build: .
    image: ghcr.io/example/app:dev
  db:
    image: postgres:16
"#,
        )
        .expect("parse compose");

        let refs = select_generated_service_image_refs(&parsed, "demo");

        assert_eq!(refs, vec!["ghcr.io/example/app:dev"]);
    }

    #[test]
    fn generated_service_image_refs_fallback_to_project_service_tag() {
        let parsed: serde_yaml::Value = serde_yaml::from_str(
            r#"
services:
  app:
    build:
      context: .
  worker:
    build: ./worker
"#,
        )
        .expect("parse compose");

        let refs = select_generated_service_image_refs(&parsed, "demo");

        assert_eq!(refs, vec!["demo-app:latest", "demo-worker:latest"]);
    }
}

#[cfg(test)]
mod shutdown_release_tests {
    use super::run_shutdown_compose_with_progress;
    use effigy_containers::{EffectiveComposeSource, EffectiveContainerPolicy};
    use effigy_manifest::{
        ManifestContainerDriver, ManifestContainerOnTaskExit, ManifestContainerShutdownMode,
        ManifestContainerStartup,
    };
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(())).lock().expect("lock")
    }

    /// Fake-colima teardown environment: every `colima` invocation is
    /// recorded and succeeds, so the test counts how often the runtime's
    /// shutdown step reaches the guest VirtioFS cache drop.
    struct FakeColimaShutdownEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        previous: Vec<(&'static str, Option<OsString>)>,
        _temp: tempfile::TempDir,
        root: PathBuf,
        calls: PathBuf,
    }

    impl FakeColimaShutdownEnv {
        fn install() -> Self {
            let temp = tempfile::tempdir().expect("tempdir");
            let root = temp.path().join("repo");
            std::fs::create_dir_all(&root).expect("mkdir repo");
            std::fs::write(
                root.join("compose.yml"),
                "services:\n  app:\n    image: alpine\n",
            )
            .expect("write compose file");
            let home = temp.path().join("home");
            std::fs::create_dir_all(home.join(".colima")).expect("mkdir colima home");
            let calls = temp.path().join("colima-calls.log");
            let script = format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
                calls.display()
            );
            let bin_dir = temp.path().join("bin");
            std::fs::create_dir_all(&bin_dir).expect("mkdir bin");
            let colima = bin_dir.join("colima");
            std::fs::write(&colima, script).expect("write fake colima");
            std::fs::set_permissions(&colima, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake colima");
            let lock = env_lock();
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

        fn policy(&self) -> EffectiveContainerPolicy {
            EffectiveContainerPolicy {
                render: None,
                repo_root: self.root.clone(),
                name: "web".to_owned(),
                driver: ManifestContainerDriver::Colima,
                startup: ManifestContainerStartup::Detached,
                profile: "effigy".to_owned(),
                compose_source: EffectiveComposeSource::Direct,
                compose_files: vec![self.root.join("compose.yml")],
                managed_volumes: vec![],
                borrowed_volumes: vec![],
                data_peers: Vec::new(),
                data_from: None,
                shared_services: vec![],
                project_name: "demo".to_owned(),
                primary_service: "app".to_owned(),
                dns_domain: None,
                dns_base_domain: None,
                runtime_host_key: None,
                dns_tls: false,
                dns_port: None,
                dns_routes: vec![],
                service_aliases: vec![],
                declared_ports: vec![],
                ports_declared_explicitly: false,
                declared_mounts: vec![],
                declared_media_mounts: vec![],
                workspace_source: effigy_containers::artifact_source::WorkspaceSource::Checkout,
                pull_production_hook: None,
                health_check: None,
                health_timeout_secs: 60,
                secret_delivery: effigy_manifest::ManifestContainerSecretDelivery::ComposeEnv,
                secret_runtime_dir: None,
                source_secret_runtime_for_deferrals: false,
                workspace_user: None,
                workspace_home: None,
                on_task_exit: ManifestContainerOnTaskExit::Stop,
                shutdown: ManifestContainerShutdownMode::Graceful,
                detach_timeout_secs: 10,
                host_processes: vec![],
                fs_events: Default::default(),
            }
        }
    }

    impl Drop for FakeColimaShutdownEnv {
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

    /// The runtime's shutdown step performs no VirtioFS release: each
    /// `container down`/`down --all`/`reset` path in `write.rs` releases
    /// exactly once at the very end, after its post-teardown inventory and
    /// volume commands. A release here would run before those commands
    /// reopen worktree files and fire a second time (effigy#1241).
    #[test]
    fn runtime_shutdown_step_performs_no_virtiofs_release() {
        let env = FakeColimaShutdownEnv::install();
        let policy = env.policy();

        run_shutdown_compose_with_progress(&env.root, &policy, &mut |_| {})
            .expect("shutdown through fake colima");

        let calls = std::fs::read_to_string(&env.calls)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert!(
            calls.iter().any(|call| call.contains("down")),
            "the shutdown must reach `compose down` through fake colima: {calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("drop_caches")),
            "the runtime shutdown step must not release VirtioFS references; \
             each teardown path releases once at its end: {calls:?}"
        );
    }

    #[test]
    fn runtime_shutdown_step_forwards_progress_events() {
        use effigy_containers::exec::ComposeStepEventExt as _;

        let env = FakeColimaShutdownEnv::install();
        let colima = env.calls.parent().expect("temp root").join("bin/colima");
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nprintf ' Container demo-web-1  Stopping\\n Container demo-web-1  Removing\\n' >&2\nexit 0\n",
            env.calls.display()
        );
        std::fs::write(&colima, script).expect("rewrite fake colima");
        let policy = env.policy();
        let mut labels = Vec::new();

        run_shutdown_compose_with_progress(&env.root, &policy, &mut |event| {
            labels.push(event.label(&policy.project_name));
        })
        .expect("shutdown with progress");

        assert_eq!(labels, vec!["stopping web", "removing web"]);
    }
}
