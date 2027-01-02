use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use effigy_containers::{
    exec::{runtime_backend_is_running, selected_backend_label},
    load_container_exec_working_dir, load_container_policy, validate_container_policy,
    EffectiveContainerPolicy,
};
use effigy_exec::CwdMapper;

use crate::runner::container_command::support::validate_running_container_runtime_match;
use crate::runner::error::RunnerError;
use crate::runner::workspace_command::ensure_workspace_effigy_available_for_policy;

pub(super) fn resolve_container_shell_session(
    repo_root: &Path,
    name: Option<&str>,
    service: Option<&str>,
) -> Result<(EffectiveContainerPolicy, String, Option<PathBuf>), RunnerError> {
    let policy = load_container_policy(repo_root, name)?;
    validate_container_policy(repo_root, &policy)?;
    let service = service
        .unwrap_or(policy.primary_service.as_str())
        .to_owned();
    if !runtime_backend_is_running(&policy, repo_root)? {
        return Err(RunnerError::task_invocation(format!(
            "{} runtime is not available for container `{}`",
            selected_backend_label(&policy, repo_root),
            policy.name
        )));
    }
    validate_running_container_runtime_match(repo_root, &policy)?;
    let working_dir =
        resolve_container_exec_working_dir_for_service(repo_root, name, &policy, &service)?;
    Ok((policy, service, working_dir))
}

pub(super) fn maybe_refresh_workspace_effigy_for_shell(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    service: &str,
) -> Result<(), RunnerError> {
    if !service_requires_workspace_effigy_refresh(policy, service) {
        return Ok(());
    }
    ensure_workspace_effigy_available_for_policy(repo_root, policy, None)
}

pub(super) fn service_requires_workspace_effigy_refresh(
    policy: &EffectiveContainerPolicy,
    service: &str,
) -> bool {
    policy.workspace_user.is_some() && service == policy.primary_service
}

pub(super) fn resolve_container_exec_working_dir_for_operation(
    repo_root: &Path,
    name: Option<&str>,
    policy: &EffectiveContainerPolicy,
    service: &str,
    explicit_cwd: Option<&Path>,
) -> Result<Option<PathBuf>, RunnerError> {
    if let Some(cwd) = explicit_cwd {
        return resolve_explicit_container_exec_working_dir(repo_root, name, cwd);
    }

    resolve_container_exec_working_dir_for_service(repo_root, name, policy, service)
}

pub(super) fn append_container_exec_env(
    args: &mut Vec<OsString>,
    env: &BTreeMap<String, OsString>,
) {
    for (key, value) in env {
        args.push(OsString::from("-e"));
        let mut assignment = OsString::from(key);
        assignment.push("=");
        assignment.push(value);
        args.push(assignment);
    }
}

fn resolve_container_exec_working_dir_for_service(
    repo_root: &Path,
    name: Option<&str>,
    policy: &EffectiveContainerPolicy,
    service: &str,
) -> Result<Option<PathBuf>, RunnerError> {
    if service != policy.primary_service {
        return Ok(None);
    }

    load_container_exec_working_dir(repo_root, name)
        .map(Some)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))
}

fn resolve_explicit_container_exec_working_dir(
    repo_root: &Path,
    name: Option<&str>,
    cwd: &Path,
) -> Result<Option<PathBuf>, RunnerError> {
    let container_working_dir = load_container_exec_working_dir(repo_root, name)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    if let Ok(relative) = cwd.strip_prefix(repo_root) {
        return Ok(Some(join_container_working_dir(
            &container_working_dir,
            relative,
        )));
    }
    let mapper = CwdMapper::new(repo_root.to_path_buf(), container_working_dir);
    match mapper.host_to_container(cwd) {
        Ok(mapped) => Ok(Some(mapped)),
        Err(_) => Ok(Some(cwd.to_path_buf())),
    }
}

fn join_container_working_dir(container_working_dir: &Path, relative: &Path) -> PathBuf {
    if relative.as_os_str().is_empty() {
        container_working_dir.to_path_buf()
    } else {
        container_working_dir.join(relative)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        append_container_exec_env, resolve_container_exec_working_dir_for_operation,
        service_requires_workspace_effigy_refresh,
    };
    use crate::runner::container_command::test_support::temp_repo;
    use effigy_containers::{
        EffectiveComposeSource, EffectiveContainerPolicy, SharedServiceBinding,
    };
    use effigy_manifest::{
        ManifestContainerDriver, ManifestContainerOnTaskExit, ManifestContainerShutdownMode,
        ManifestContainerStartup,
    };
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};

    #[test]
    fn non_primary_service_exec_does_not_force_primary_working_dir() {
        for (service, catalog, directory, ports) in [
            ("db", "mariadb", "/var/www/contact-patch", "13306:3306"),
            (
                "postgres",
                "postgres",
                "/workspace-root/acowtancy",
                "15432:5432",
            ),
        ] {
            let root_dir = temp_repo("container-shell-prep", "non-primary-service-exec-no-cwd");
            let root = root_dir.path();
            fs::write(
                root.join("effigy.toml"),
                format!(
                    r#"
[containers.web]
primary_service = "app"
working_dir = "{directory}"

[containers.web.host]
ports = ["{ports}"]

[containers.web.services.app]
catalog = "php-fpm"

[containers.web.services.{service}]
catalog = "{catalog}"
"#
                ),
            )
            .expect("write manifest");

            let policy = crate::runner::test_support::load_fixture_policy(root, Some("web"))
                .expect("load policy");
            let working_dir = super::resolve_container_exec_working_dir_for_service(
                root,
                Some("web"),
                &policy,
                service,
            )
            .expect("resolve working dir");
            assert_eq!(working_dir, None);
        }
    }

    #[test]
    fn primary_service_exec_keeps_primary_working_dir() {
        let root_dir = temp_repo("container-shell-prep", "primary-service-exec-cwd");
        let root = root_dir.path();
        fs::write(
            root.join("effigy.toml"),
            r#"
[containers.web]
primary_service = "app"
working_dir = "/var/www/contact-patch"

[containers.web.services.app]
catalog = "php-fpm"
"#,
        )
        .expect("write manifest");

        let policy = crate::runner::test_support::load_fixture_policy(root, Some("web"))
            .expect("load policy");
        let working_dir = super::resolve_container_exec_working_dir_for_service(
            root,
            Some("web"),
            &policy,
            "app",
        )
        .expect("resolve working dir");
        assert_eq!(working_dir, Some(PathBuf::from("/var/www/contact-patch")));
    }

    #[test]
    fn explicit_exec_working_dir_overrides_service_default() {
        let root_dir = temp_repo("container-shell-prep", "explicit-exec-working-dir");
        let root = root_dir.path();
        fs::write(
            root.join("docker-compose.yml"),
            "services:\n  app:\n    image: example\n",
        )
        .expect("write compose");
        fs::write(
            root.join("effigy.toml"),
            r#"
[containers.web]
compose_file = "docker-compose.yml"
primary_service = "app"
working_dir = "/var/www/contact-patch"
"#,
        )
        .expect("write manifest");
        let policy = crate::runner::test_support::load_fixture_policy(root, Some("web"))
            .expect("load policy");
        fs::create_dir_all(root.join("db/migrations")).expect("create host cwd");

        for (label, input, expected) in [
            (
                "existing repo subpath",
                root.join("db/migrations"),
                "/var/www/contact-patch/db/migrations",
            ),
            (
                "future repo subpath",
                root.join("db/future-migrations"),
                "/var/www/contact-patch/db/future-migrations",
            ),
            (
                "container-native path",
                PathBuf::from("/workspace/custom"),
                "/workspace/custom",
            ),
        ] {
            let working_dir = resolve_container_exec_working_dir_for_operation(
                root,
                Some("web"),
                &policy,
                "app",
                Some(&input),
            )
            .expect(label);
            assert_eq!(working_dir.as_deref(), Some(Path::new(expected)), "{label}");
        }
    }

    #[test]
    fn explicit_exec_env_is_appended_to_exec_args() {
        let mut args = vec![OsString::from("exec"), OsString::from("-T")];
        let env = BTreeMap::from([
            ("A".to_owned(), OsString::from("1")),
            ("B".to_owned(), OsString::from("two")),
        ]);

        append_container_exec_env(&mut args, &env);

        assert_eq!(
            args,
            vec![
                OsString::from("exec"),
                OsString::from("-T"),
                OsString::from("-e"),
                OsString::from("A=1"),
                OsString::from("-e"),
                OsString::from("B=two"),
            ]
        );
    }

    #[test]
    fn non_primary_service_shell_skips_workspace_effigy_refresh() {
        let mut policy = test_policy(Vec::new());
        policy.primary_service = "workspace".to_owned();
        policy.workspace_user = Some("dev".to_owned());

        assert!(!service_requires_workspace_effigy_refresh(&policy, "app"));
        assert!(service_requires_workspace_effigy_refresh(
            &policy,
            "workspace"
        ));
    }

    fn test_policy(shared_services: Vec<SharedServiceBinding>) -> EffectiveContainerPolicy {
        EffectiveContainerPolicy {
            render: None,
            repo_root: std::path::PathBuf::from("/tmp"),
            name: "web".to_owned(),
            driver: ManifestContainerDriver::Colima,
            startup: ManifestContainerStartup::Detached,
            profile: "effigy".to_owned(),
            compose_source: EffectiveComposeSource::Direct,
            compose_files: vec![PathBuf::from("docker-compose.yml")],
            managed_volumes: vec![],
            borrowed_volumes: Vec::new(),
            data_peers: Vec::new(),
            data_from: None,
            shared_services,
            project_name: "demo-web-dev".to_owned(),
            primary_service: "app".to_owned(),
            dns_domain: None,
            dns_base_domain: None,
            runtime_host_key: None,
            dns_tls: false,
            dns_port: None,
            dns_routes: vec![],
            service_aliases: vec![],
            declared_ports: vec!["8080:80".to_owned()],
            ports_declared_explicitly: true,
            declared_mounts: vec![],
            declared_media_mounts: vec![],
            workspace_source: effigy_containers::artifact_source::WorkspaceSource::Checkout,
            pull_production_hook: None,
            health_check: None,
            health_timeout_secs: 60,
            secret_runtime_dir: None,
            source_secret_runtime_for_deferrals: false,
            workspace_user: None,
            workspace_home: None,
            on_task_exit: ManifestContainerOnTaskExit::Stop,
            shutdown: ManifestContainerShutdownMode::Graceful,
            detach_timeout_secs: 10,
            host_processes: Vec::new(),
            fs_events: Default::default(),
        }
    }
}
