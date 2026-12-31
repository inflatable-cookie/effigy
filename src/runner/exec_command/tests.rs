use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use effigy_manifest::ManifestContainerConfig;

use crate::runner::container_runtime::CONTAINER_HANDOFF_ENV_ASSIGNMENT;
use crate::runner::container_runtime_prep::ContainerTaskActivation;
use crate::runner::error::RunnerError;
use crate::runner::exec_command::surface::{
    build_alias_table, build_raw_exec_args, resolve_default_exec_surface, resolve_exec_working_dir,
    resolve_named_exec_surface, RawExecOptions,
};
use crate::runner::exec_command::transport::{
    build_routed_task_exec_args, copy_file_into_service_invocation, parse_compose_exec_args,
    resolve_host_program, routed_task_exec,
};
use crate::runner::exec_command::{
    activate_exec_surface_with, routed_task_exec_requires_workspace_effigy,
    strategy_requires_workspace_effigy_install, verified_target_exec_args,
};
use crate::runner::runtime_session_context::{
    with_runtime_session_context, LeaseRefreshPolicy, RuntimeSessionContext,
};
use crate::runner::test_support::effective_container_policy;

fn temp_repo(name: &str) -> PathBuf {
    let base = if cfg!(target_os = "macos") {
        let user = std::env::var_os("USER")
            .or_else(|| std::env::var_os("LOGNAME"))
            .map(|value| value.to_string_lossy().into_owned());
        let users_home = user
            .as_deref()
            .map(|name| PathBuf::from(format!("/Users/{name}")));
        let env_home = std::env::var_os("HOME").map(PathBuf::from);
        let candidate = users_home
            .filter(|path| path.starts_with("/Users") && path.is_dir())
            .or_else(|| env_home.filter(|path| path.starts_with("/Users") && path.is_dir()))
            .unwrap_or_else(|| PathBuf::from("/Users"));
        candidate.join(".effigy-test-tmp")
    } else {
        std::env::current_dir()
            .expect("cwd")
            .join("target")
            .join("test-tmp")
    };
    fs::create_dir_all(&base).expect("mkdir test base");
    let root = base.join(format!(
        "effigy-exec-command-{name}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    fs::create_dir_all(&root).expect("mkdir");
    root
}

fn write_container_manifest(root: &std::path::Path, working_dir: &str) {
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: busybox\n",
    )
    .expect("write compose");
    fs::write(
        root.join("effigy.toml"),
        format!(
            r#"[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
working_dir = "{working_dir}"

[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
"#
        ),
    )
    .expect("write manifest");
    crate::runner::test_support::migrate_declared_compose_files(root);
}

fn test_policy() -> effigy_containers::EffectiveContainerPolicy {
    effective_container_policy("web", "demo-web", "app", "docker-compose.yml")
}

#[test]
fn routed_task_runtime_env_maps_aliases_only_for_raw_payloads() {
    let env = std::collections::BTreeMap::from([
        ("ROOT".to_owned(), "{repo}/data".to_owned()),
        ("ALIAS".to_owned(), "{project}".to_owned()),
        ("LITERAL".to_owned(), "/literal/host/path".to_owned()),
    ]);
    let raw = effigy_exec::ExecStrategy::RawExec {
        working_dir: "/workspace/leaf with 'quote".to_owned(),
        command: vec!["printf".to_owned(), "/literal/host/path".to_owned()],
    };
    let args = build_routed_task_exec_args(
        &raw,
        Some(&env),
        None,
        None,
        "secondary",
        "/workspace/leaf with 'quote",
    );
    assert!(args.contains(&OsString::from("ROOT=/workspace/leaf with 'quote/data")));
    assert!(args.contains(&OsString::from("ALIAS=/workspace/leaf with 'quote")));
    assert!(args.contains(&OsString::from("LITERAL=/literal/host/path")));
    assert_eq!(args.last(), Some(&OsString::from("/literal/host/path")));

    let handoff = effigy_exec::ExecStrategy::Handoff {
        args: vec!["check".to_owned()],
    };
    let args =
        build_routed_task_exec_args(&handoff, Some(&env), None, None, "app", "/workspace/leaf");
    assert!(args.contains(&OsString::from("ROOT={repo}/data")));
    assert!(args.contains(&OsString::from("ALIAS={project}")));
    assert!(args.contains(&OsString::from("/usr/local/bin/effigy")));
}

#[test]
fn resolve_exec_working_dir_prefers_exec_config() {
    let config = ManifestContainerConfig {
        checkout_scoped_identity: false,
        workspace_source: None,
        share_runtime_identity: false,
        driver: None,
        startup: None,
        profile: None,
        compose_file: Some("infra/dev/docker-compose.yml".to_owned()),
        project_name: None,
        data_from: None,
        primary_service: Some("app".to_owned()),
        services: Default::default(),
        working_dir: Some("/var/www/html".to_owned()),
        aliases: Default::default(),
        dns: None,
        lifecycle: None,
        health: None,
        secrets: None,
        host: None,
        data: None,
        host_processes: Vec::new(),
    };
    let root = temp_repo("working-dir");
    write_container_manifest(&root, "/var/www/html");
    let working_dir = resolve_exec_working_dir(&root, "web", &config).expect("working dir");
    assert_eq!(working_dir, PathBuf::from("/var/www/html"));
}

#[test]
fn build_alias_table_resolves_config_and_string_aliases() {
    let aliases = build_alias_table(&ManifestContainerConfig {
        checkout_scoped_identity: false,
        workspace_source: None,
        share_runtime_identity: false,
        driver: None,
        startup: None,
        profile: None,
        compose_file: Some("infra/dev/docker-compose.yml".to_owned()),
        project_name: None,
        data_from: None,
        primary_service: Some("app".to_owned()),
        services: Default::default(),
        working_dir: None,
        aliases: [
            (
                "artisan".to_owned(),
                effigy_manifest::ManifestContainerExecAliasConfig::Config(
                    effigy_manifest::ManifestContainerExecAliasTableConfig {
                        service: "app".to_owned(),
                        command: Some("php artisan".to_owned()),
                    },
                ),
            ),
            (
                "psql".to_owned(),
                effigy_manifest::ManifestContainerExecAliasConfig::Service("postgres".to_owned()),
            ),
        ]
        .into_iter()
        .collect(),
        dns: None,
        lifecycle: None,
        health: None,
        secrets: None,
        host: None,
        data: None,
        host_processes: Vec::new(),
    })
    .expect("alias table");
    let resolved = aliases
        .resolve_command("artisan", &["migrate".to_owned()])
        .expect("alias");
    assert_eq!(resolved.service, "app");
    assert_eq!(
        resolved.command,
        vec!["php".to_owned(), "artisan".to_owned(), "migrate".to_owned()]
    );
    let resolved = aliases.resolve_command("psql", &[]).expect("string alias");
    assert_eq!(resolved.service, "postgres");
    assert_eq!(resolved.command, ["psql"]);
}

#[test]
fn build_raw_exec_args_uses_mapped_cwd() {
    let root = temp_repo("raw-args");
    fs::create_dir_all(root.join("app")).expect("mkdir app");
    write_container_manifest(&root, "/var/www/html");
    let config = ManifestContainerConfig {
        checkout_scoped_identity: false,
        workspace_source: None,
        share_runtime_identity: false,
        driver: None,
        startup: None,
        profile: None,
        compose_file: Some("infra/dev/docker-compose.yml".to_owned()),
        project_name: None,
        data_from: None,
        primary_service: Some("app".to_owned()),
        services: Default::default(),
        working_dir: Some("/var/www/html".to_owned()),
        aliases: Default::default(),
        dns: None,
        lifecycle: None,
        health: None,
        secrets: None,
        host: None,
        data: None,
        host_processes: Vec::new(),
    };

    let args = build_raw_exec_args(
        &root,
        &root.join("app"),
        "web",
        &config,
        "app",
        &["php".to_owned(), "artisan".to_owned()],
        RawExecOptions {
            workspace_identity: Some(("dev", Some("/home/dev"))),
            allocate_tty: false,
        },
    )
    .expect("args");
    assert_eq!(
        args,
        vec![
            OsString::from("exec"),
            OsString::from("-T"),
            OsString::from("-u"),
            OsString::from("dev"),
            OsString::from("-e"),
            OsString::from("HOME=/home/dev"),
            OsString::from("-w"),
            OsString::from("/var/www/html/app"),
            OsString::from("app"),
            OsString::from("php"),
            OsString::from("artisan"),
        ]
    );
}

#[test]
fn build_raw_exec_args_keeps_tty_and_service_user_for_non_primary_services() {
    let root = temp_repo("raw-args-interactive");
    write_container_manifest(&root, "/var/www/html");
    let config = ManifestContainerConfig {
        checkout_scoped_identity: false,
        workspace_source: None,
        share_runtime_identity: false,
        driver: None,
        startup: None,
        profile: None,
        compose_file: Some("infra/dev/docker-compose.yml".to_owned()),
        project_name: None,
        data_from: None,
        primary_service: Some("app".to_owned()),
        services: Default::default(),
        working_dir: Some("/var/www/html".to_owned()),
        aliases: Default::default(),
        dns: None,
        lifecycle: None,
        health: None,
        secrets: None,
        host: None,
        data: None,
        host_processes: Vec::new(),
    };

    let args = build_raw_exec_args(
        &root,
        &root,
        "web",
        &config,
        "postgres",
        &["psql".to_owned()],
        RawExecOptions {
            workspace_identity: None,
            allocate_tty: true,
        },
    )
    .expect("args");
    assert_eq!(
        args,
        vec![
            OsString::from("exec"),
            OsString::from("-w"),
            OsString::from("/var/www/html"),
            OsString::from("postgres"),
            OsString::from("psql"),
        ]
    );
}

#[test]
fn parse_compose_exec_args_reads_workdir_env_and_command() {
    let parsed = parse_compose_exec_args(&[
        OsString::from("exec"),
        OsString::from("-T"),
        OsString::from("-u"),
        OsString::from("dev"),
        OsString::from("-e"),
        OsString::from("A=1"),
        OsString::from("-w"),
        OsString::from("/tmp/work"),
        OsString::from("postgres"),
        OsString::from("pwd"),
    ])
    .expect("parse");
    assert_eq!(parsed.service, "postgres");
    assert_eq!(parsed.working_dir, Some(OsString::from("/tmp/work")));
    assert_eq!(parsed.user, Some(OsString::from("dev")));
    assert!(!parsed.tty);
    assert_eq!(parsed.env, vec![OsString::from("A=1")]);
    assert_eq!(parsed.command, vec![OsString::from("pwd")]);
}

#[test]
fn parse_compose_exec_args_defaults_to_tty_when_not_disabled() {
    let parsed = parse_compose_exec_args(&[
        OsString::from("exec"),
        OsString::from("-w"),
        OsString::from("/workspace"),
        OsString::from("workspace"),
        OsString::from("sh"),
        OsString::from("-lc"),
        OsString::from("pwd"),
    ])
    .expect("parse");

    assert!(parsed.tty);
    assert_eq!(parsed.service, "workspace");
    assert_eq!(parsed.working_dir, Some(OsString::from("/workspace")));
    assert_eq!(parsed.user, None);
    assert!(parsed.env.is_empty());
    assert_eq!(parsed.command, ["sh", "-lc", "pwd"].map(OsString::from));
}

#[test]
fn verified_target_exec_args_replace_service_alias_with_verified_id() {
    let target = "a".repeat(64);
    let plan = effigy_containers::ContainerComposeInvocationPlan {
        backend_id: effigy_containers::BackendId::docker_compose(),
        repo_root: PathBuf::from("/repo"),
        profile: "effigy".to_owned(),
        action: effigy_containers::ContainerAction::Exec,
        program: OsString::from("docker"),
        args: [
            "compose",
            "-f",
            "compose.yml",
            "-p",
            "demo-web",
            "exec",
            "-T",
            "-u",
            "1000",
            "-e",
            "HOME=/home/dev",
            "app",
            "sh",
            "-c",
            "mkdir -m 700 /tmp/effigy-catalog-fixture",
        ]
        .map(OsString::from)
        .to_vec(),
        label: "workspace catalog preparation".to_owned(),
    };
    let args = verified_target_exec_args(&plan, &target, false).expect("runtime exec args");
    assert_eq!(
        args,
        [
            "exec",
            "-u",
            "1000",
            "-e",
            "HOME=/home/dev",
            target.as_str(),
            "sh",
            "-c",
            "mkdir -m 700 /tmp/effigy-catalog-fixture",
        ]
        .map(OsString::from)
        .to_vec()
    );
}

#[test]
fn resolve_host_program_uses_host_cli_resolver_for_bare_names() {
    let _env_lock = crate::contract_test_support::lock_test();
    let temp_dir = temp_repo("host-cli-resolver");
    let bin_dir = temp_dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    let fake_colima = bin_dir.join("colima");
    fs::write(&fake_colima, "#!/bin/sh\nexit 0\n").expect("write fake colima");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = fs::metadata(&fake_colima).expect("stat").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake_colima, permissions).expect("chmod");
    }

    let _env = crate::contract_test_support::EnvGuard::set_many(&[(
        "PATH",
        Some(bin_dir.display().to_string()),
    )]);
    let resolved = resolve_host_program("colima");

    assert_eq!(resolved, fake_colima.into_os_string());
}

#[test]
fn copy_file_into_service_invocation_prefers_policy_backend_over_installed_docker() {
    let _env_lock = crate::contract_test_support::lock_test();
    let temp_dir = temp_repo("copy-runtime-backend");
    let bin_dir = temp_dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("mkdir bin");
    let fake_docker = bin_dir.join("docker");
    fs::write(&fake_docker, "#!/bin/sh\nexit 0\n").expect("write fake docker");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mut permissions = fs::metadata(&fake_docker).expect("stat").permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake_docker, permissions).expect("chmod");
    }

    let _env = crate::contract_test_support::EnvGuard::set_many(&[
        ("PATH", Some(bin_dir.display().to_string())),
        ("EFFIGY_COMPOSE_BACKEND", None),
    ]);

    let (program, resolved_args, stdin_file) = copy_file_into_service_invocation(
        &temp_dir,
        &test_policy(),
        "exact-target",
        Path::new("/unshared/host/artifact"),
        "/tmp/effigy-stage",
    )
    .expect("invocation");
    assert_eq!(program, OsString::from("colima"));
    assert_eq!(stdin_file, Some(PathBuf::from("/unshared/host/artifact")));
    assert_eq!(
        resolved_args,
        [
            "nerdctl",
            "--profile",
            "effigy",
            "--",
            "exec",
            "-i",
            "--user",
            "0",
            "exact-target",
            "sh",
            "-c",
            "umask 077; set -C; cat > \"$1\"",
            "effigy-stage",
            "/tmp/effigy-stage"
        ]
        .map(OsString::from)
    );
    let _docker = crate::contract_test_support::EnvGuard::set_many(&[(
        "EFFIGY_COMPOSE_BACKEND",
        Some("docker".into()),
    )]);
    let (program, args, stdin_file) = copy_file_into_service_invocation(
        &temp_dir,
        &test_policy(),
        "exact-target",
        Path::new("/host/artifact"),
        "/tmp/stage",
    )
    .unwrap();
    assert_eq!(program, "docker");
    assert!(stdin_file.is_none());
    assert_eq!(
        args,
        ["cp", "/host/artifact", "exact-target:/tmp/stage"].map(OsString::from)
    );
}

#[test]
fn build_routed_task_exec_args_raw_exec_emits_single_workdir_flag() {
    let strategy = effigy_exec::ExecStrategy::RawExec {
        working_dir: "/tmp/work".to_owned(),
        command: vec!["sh".to_owned(), "-lc".to_owned(), "pwd".to_owned()],
    };
    assert!(!strategy_requires_workspace_effigy_install(&strategy));
    let args = build_routed_task_exec_args(
        &strategy,
        None,
        None,
        None,
        "postgres",
        "/ignored/by/raw-exec",
    );
    assert_eq!(
        args,
        vec![
            OsString::from("exec"),
            OsString::from("-T"),
            OsString::from("-e"),
            OsString::from("EFFIGY_COLOR=always"),
            OsString::from("-e"),
            OsString::from("CLICOLOR_FORCE=1"),
            OsString::from("-e"),
            OsString::from("FORCE_COLOR=3"),
            OsString::from("-w"),
            OsString::from("/tmp/work"),
            OsString::from("postgres"),
            OsString::from("sh"),
            OsString::from("-lc"),
            OsString::from("pwd"),
        ]
    );
}

#[test]
fn build_routed_task_exec_args_handoff_uses_installed_effigy_path() {
    let strategy = effigy_exec::ExecStrategy::Handoff {
        args: vec!["tasks".to_owned(), "--json".to_owned()],
    };
    assert!(strategy_requires_workspace_effigy_install(&strategy));
    let args = build_routed_task_exec_args(
        &strategy,
        None,
        None,
        None,
        "workspace",
        "/workspace-root/repo",
    );
    assert_eq!(
        args,
        vec![
            OsString::from("exec"),
            OsString::from("-T"),
            OsString::from("-e"),
            OsString::from("EFFIGY_COLOR=always"),
            OsString::from("-e"),
            OsString::from("CLICOLOR_FORCE=1"),
            OsString::from("-e"),
            OsString::from("FORCE_COLOR=3"),
            OsString::from("-e"),
            OsString::from(CONTAINER_HANDOFF_ENV_ASSIGNMENT),
            OsString::from("-w"),
            OsString::from("/workspace-root/repo"),
            OsString::from("workspace"),
            OsString::from("/usr/local/bin/effigy"),
            OsString::from("tasks"),
            OsString::from("--json"),
        ]
    );
}

#[test]
fn build_routed_task_exec_args_forwards_task_env_to_handoff() {
    let mut task_env = std::collections::BTreeMap::new();
    task_env.insert("APP_CONFIG".to_owned(), "config/app.json".to_owned());
    let args = build_routed_task_exec_args(
        &effigy_exec::ExecStrategy::Handoff {
            args: vec!["app:build".to_owned()],
        },
        Some(&task_env),
        None,
        None,
        "workspace",
        "/workspace-root/repo",
    );
    assert!(args
        .windows(2)
        .any(|window| window[0] == "-e" && window[1] == "APP_CONFIG=config/app.json"));
}

#[test]
fn build_routed_task_exec_args_uses_workspace_identity_for_host_dispatched_tasks() {
    let args = build_routed_task_exec_args(
        &effigy_exec::ExecStrategy::RawExec {
            working_dir: "/workspace-root/repo".to_owned(),
            command: vec!["bun".to_owned(), "install".to_owned()],
        },
        None,
        None,
        Some(("dev", Some("/home/dev"))),
        "workspace",
        "/workspace-root/repo",
    );

    assert!(args.windows(2).any(|window| window == ["-u", "dev"]));
    assert!(args
        .windows(2)
        .any(|window| window == ["-e", "HOME=/home/dev"]));
}

#[test]
fn routed_task_exec_requires_workspace_effigy_only_for_workspace_primary_service() {
    let mut policy = test_policy();
    assert!(!routed_task_exec_requires_workspace_effigy(&policy, "app"));

    policy.workspace_user = Some("dev".to_owned());
    assert!(routed_task_exec_requires_workspace_effigy(&policy, "app"));
    assert!(!routed_task_exec_requires_workspace_effigy(&policy, "db"));
}

#[test]
fn build_alias_table_renders_service_param_templates() {
    let aliases = build_alias_table(&ManifestContainerConfig {
        checkout_scoped_identity: false,
        workspace_source: None,
        share_runtime_identity: false,
        driver: None,
        startup: None,
        profile: None,
        compose_file: Some("infra/dev/docker-compose.yml".to_owned()),
        project_name: None,
        data_from: None,
        primary_service: Some("app".to_owned()),
        services: [(
            "db".to_owned(),
            effigy_manifest::ManifestContainerServiceConfig {
                catalog: "mariadb".to_owned(),
                variant: None,
                config: None,
                shared: None,
                shm_size: None,
                params: [
                    (
                        "database".to_owned(),
                        toml::Value::String("contactpatch".to_owned()),
                    ),
                    (
                        "password".to_owned(),
                        toml::Value::String("localdev".to_owned()),
                    ),
                ]
                .into_iter()
                .collect(),
            },
        )]
        .into_iter()
        .collect(),
        working_dir: None,
        aliases: [(
            "mysql".to_owned(),
            effigy_manifest::ManifestContainerExecAliasConfig::Config(
                effigy_manifest::ManifestContainerExecAliasTableConfig {
                    service: "db".to_owned(),
                    command: Some(
                        "mysql -uroot{% if services.db.params.password %} -p{{ services.db.params.password }}{% endif %} {{ services.db.params.database }}".to_owned(),
                    ),
                },
            ),
        )]
        .into_iter()
        .collect(),
        dns: None,
        lifecycle: None,
        health: None,
        secrets: None,
        host: None,
        data: None,
        host_processes: Vec::new(),
    })
    .expect("alias table");

    let resolved = aliases.resolve_command("mysql", &[]).expect("alias");
    assert_eq!(resolved.service, "db");
    assert_eq!(
        resolved.command,
        vec![
            "mysql".to_owned(),
            "-uroot".to_owned(),
            "-plocaldev".to_owned(),
            "contactpatch".to_owned()
        ]
    );
}

#[test]
fn resolve_default_exec_surface_reports_missing_registry_and_target_with_typed_errors() {
    let root = temp_repo("missing-container-registry");
    fs::write(root.join("effigy.toml"), "").expect("write manifest");

    let error = resolve_default_exec_surface(&root).expect_err("missing registry should fail");
    assert!(matches!(
        error,
        RunnerError::ContainerSurfaceRegistryMissing
    ));

    let root = temp_repo("missing-default-target");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: busybox\n",
    )
    .expect("write compose");
    fs::write(
        root.join("effigy.toml"),
        r#"[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
working_dir = "/var/www/html"
"#,
    )
    .expect("write manifest");

    let error =
        resolve_default_exec_surface(&root).expect_err("missing default target should fail");
    assert!(matches!(
        error,
        RunnerError::ContainerSurfaceDefaultTargetMissing
    ));
}

#[test]
fn resolve_default_exec_surface_ignores_unbound_extra_containers() {
    let _env = crate::contract_test_support::EnvGuard::set_many(&[(
        "EFFIGY_COMPOSE_BACKEND",
        Some("docker".to_owned()),
    )]);
    let root = temp_repo("extra-default-containers");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: busybox\n",
    )
    .expect("write compose");
    fs::write(
        root.join("effigy.toml"),
        r#"[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
working_dir = "/var/www/html"

[containers.admin]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
working_dir = "/var/www/admin"

[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
"#,
    )
    .expect("write manifest");
    crate::runner::test_support::migrate_declared_compose_files(&root);

    let surface = resolve_default_exec_surface(&root).expect("surface");
    assert_eq!(surface.container_name, "web");
    assert_eq!(surface.policy.name, "web");
    assert_eq!(surface.policy.primary_service, "app");
    assert_eq!(surface.policy.repo_root, root);
}

#[test]
fn resolve_named_exec_surface_reports_missing_named_container_with_typed_error() {
    let root = temp_repo("missing-named-container");
    write_container_manifest(&root, "/var/www/html");

    let error = resolve_named_exec_surface(&root, "cache").expect_err("missing named container");
    match error {
        RunnerError::ContainerSurfaceNotDefined { container } => {
            assert_eq!(container, "cache");
        }
        other => panic!("unexpected error variant: {other}"),
    }
}

#[test]
fn resolve_named_exec_surface_reports_policy_translation_with_typed_error() {
    let root = temp_repo("policy-translation");
    fs::write(
        root.join("effigy.toml"),
        r#"[containers.web]
compose_file = "infra/dev/missing.yml"
primary_service = "app"
working_dir = "/var/www/html"
"#,
    )
    .expect("write manifest");

    let error =
        resolve_named_exec_surface(&root, "web").expect_err("missing compose policy should fail");
    match error {
        RunnerError::ContainerSurfacePolicy {
            phase,
            container,
            detail,
        } => {
            assert_eq!(phase, "policy load");
            assert_eq!(container, "web");
            assert!(detail.contains("infra/dev/missing.yml"), "got: {detail}");
        }
        other => panic!("unexpected error variant: {other}"),
    }
}

#[test]
fn activate_exec_surface_uses_repo_root_as_repo_override() {
    let _env = crate::contract_test_support::EnvGuard::set_many(&[(
        "EFFIGY_COMPOSE_BACKEND",
        Some("docker".to_owned()),
    )]);
    let repo_root = PathBuf::from("/tmp/repo");
    let root = temp_repo("activate-surface");
    write_container_manifest(&root, "/workspace");
    let surface = resolve_default_exec_surface(&root).expect("surface");
    let captured = Arc::new(Mutex::new(None));
    let captured_clone = Arc::clone(&captured);

    let activation =
        activate_exec_surface_with(&repo_root, &surface, move |repo_root, surface, plan| {
            *captured_clone.lock().expect("capture lock") = Some((
                repo_root.to_path_buf(),
                surface.container_name.clone(),
                surface.policy.name.clone(),
                plan.request.repo_override.clone(),
                plan.request.container_name.clone(),
                plan.request.policy_name.clone(),
                plan.route,
                plan.lease.policy,
            ));
            Ok(ContainerTaskActivation {
                policy: surface.policy.clone(),
                system_was_running: false,
                started_held: true,
                hold: None,
            })
        })
        .expect("activation");

    assert_eq!(
        *captured.lock().expect("capture lock"),
        Some((
            PathBuf::from("/tmp/repo"),
            "web".to_owned(),
            "web".to_owned(),
            Some(PathBuf::from("/tmp/repo")),
            Some("web".to_owned()),
            "web".to_owned(),
            effigy_runtime_plan::RuntimeActivationRoute::Exec,
            effigy_runtime_plan::RuntimeLeasePolicy::RefreshOnActivation,
        ))
    );
    assert!(activation.started_held);
}

#[test]
fn activate_exec_surface_preserves_skip_lease_policy_for_handoff_sessions() {
    let _env = crate::contract_test_support::EnvGuard::set_many(&[(
        "EFFIGY_COMPOSE_BACKEND",
        Some("docker".to_owned()),
    )]);
    let repo_root = PathBuf::from("/tmp/repo");
    let root = temp_repo("activate-surface-skip-lease");
    write_container_manifest(&root, "/workspace");
    let surface = resolve_default_exec_surface(&root).expect("surface");
    let captured = Arc::new(Mutex::new(None));
    let captured_clone = Arc::clone(&captured);

    with_runtime_session_context(
        RuntimeSessionContext {
            lease_refresh_policy: LeaseRefreshPolicy::SkipRefresh,
            ..RuntimeSessionContext::default()
        },
        || {
            activate_exec_surface_with(&repo_root, &surface, move |_, surface, plan| {
                *captured_clone.lock().expect("capture lock") = Some((
                    plan.request.repo_override.clone(),
                    plan.request.container_name.clone(),
                    plan.route,
                    plan.lease.policy,
                ));
                Ok(ContainerTaskActivation {
                    policy: surface.policy.clone(),
                    system_was_running: true,
                    started_held: false,
                    hold: None,
                })
            })
            .expect("activation");
        },
    );

    assert_eq!(
        *captured.lock().expect("capture lock"),
        Some((
            Some(PathBuf::from("/tmp/repo")),
            Some("web".to_owned()),
            effigy_runtime_plan::RuntimeActivationRoute::Exec,
            effigy_runtime_plan::RuntimeLeasePolicy::Skip,
        ))
    );
}

/// Before and after the remote custody cutover (effigy#236): the v0.14.1
/// Compose exec arguments and the remote workload carry the same command,
/// working directory, user and environment, for both consumer shapes. Only
/// the transport changed: values are no longer `-e KEY=value` argv.
#[test]
fn remote_workload_matches_the_v0_14_compose_exec_for_consumer_steps() {
    use crate::runner::task_engine::EnvOverride;
    use effigy_env::secret::SecretString;
    let secret = SecretString::new("hunter2".to_owned());
    let secrets = [("DB_PASSWORD", &secret)];
    let task_env = std::collections::BTreeMap::from([(
        "SCHEMA_DIR".to_owned(),
        "{repo}/infra/dev/bootstrap".to_owned(),
    )]);
    // cbs `seed` run step; Acowtancy's `exec bun install` reaches the same
    // raw strategy through `effigy exec`.
    for command in [
        "mysql --skip-ssl -h db -uroot --password=secret < infra/dev/bootstrap/cbs.schema.sql",
        "bun install --frozen-lockfile",
    ] {
        let strategy = effigy_exec::ExecStrategy::RawExec {
            working_dir: "/var/www/cbs".to_owned(),
            command: vec!["sh".to_owned(), "-lc".to_owned(), command.to_owned()],
        };
        let identity = Some(("dev", Some("/home/dev")));
        let before = build_routed_task_exec_args(
            &strategy,
            Some(&task_env),
            Some(&secrets),
            identity,
            "app",
            "/var/www/cbs",
        );
        let after = routed_task_exec(
            &strategy,
            Some(&task_env),
            Some(&secrets),
            identity,
            "/var/www/cbs",
            false,
        );
        let before = before
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        // Command and working directory.
        assert_eq!(&before[before.len() - 3..], after.argv.as_slice());
        let workdir = before.iter().position(|arg| arg == "-w").unwrap();
        assert_eq!(before[workdir + 1], after.workdir);
        // Workspace user.
        let user = before.iter().position(|arg| arg == "-u").unwrap();
        assert_eq!(Some(before[user + 1].clone()), after.user);
        // The same variables with the same values.
        let mut before_env = before
            .windows(2)
            .filter(|pair| pair[0] == "-e")
            .map(|pair| pair[1].clone())
            .collect::<Vec<_>>();
        let mut after_env = after
            .env
            .iter()
            .map(|(key, value)| match value {
                EnvOverride::Plain(value)
                | EnvOverride::Template { local: value, .. }
                | EnvOverride::Secret(value) => format!("{key}={value}"),
                EnvOverride::Remove => format!("{key}=<removed>"),
            })
            .collect::<Vec<_>>();
        before_env.sort();
        after_env.sort();
        assert_eq!(before_env, after_env);
        assert!(after_env.contains(&"SCHEMA_DIR=/var/www/cbs/infra/dev/bootstrap".to_owned()));
        // The secret is private now, never argv.
        assert!(after
            .env
            .iter()
            .any(|(key, value)| key == "DB_PASSWORD" && matches!(value, EnvOverride::Secret(_))));
        assert!(!after.argv.iter().any(|arg| arg.contains("hunter2")));
    }
}

#[test]
fn colima_file_copy_streams_an_unshared_host_file_and_refuses_existing_guest_paths() {
    use crate::runner::exec_command::{
        copy_file_into_service, copy_file_into_service_bounded, BoundedCommandBudget,
    };
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    let _lock = crate::contract_test_support::lock_test();
    let root = temp_repo("colima-file-stream");
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    let tool = bin.join("colima");
    fs::write(
        &tool,
        r#"#!/bin/sh
set -e
[ "$1" = nerdctl ] && [ "$2" = --profile ] && [ "$3" = effigy ] && [ "$4" = -- ]
shift 4
[ "$1" = exec ] && [ "$2" = -i ] && [ "$3" = --user ] && [ "$4" = 0 ] && [ "$5" = exact-target ]
shift 5
exec "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    let _env = crate::contract_test_support::EnvGuard::set_many(&[
        ("PATH", Some(format!("{}:/usr/bin:/bin", bin.display()))),
        ("EFFIGY_COMPOSE_BACKEND", Some("colima".into())),
    ]);
    let source = root.join("unshared artifact");
    let destination = root.join("guest staging ; literal");
    let bytes = vec![42; 1024 * 1024];
    fs::write(&source, &bytes).unwrap();
    let now = Instant::now();
    let mut budget = BoundedCommandBudget::new(now, now + Duration::from_secs(10), 4096, 4096);
    copy_file_into_service_bounded(
        &root,
        &test_policy(),
        "app",
        "exact-target",
        &source,
        destination.to_str().unwrap(),
        &mut budget,
    )
    .unwrap();
    assert_eq!(fs::read(&destination).unwrap(), bytes);
    assert_eq!(
        fs::metadata(&destination).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::write(&source, b"replacement must refuse").unwrap();
    assert!(copy_file_into_service(
        &root,
        &test_policy(),
        "exact-target",
        &source,
        destination.to_str().unwrap()
    )
    .is_err());
    assert_eq!(fs::read(&destination).unwrap(), bytes);
}

/// Effigy exec's runtime check asks the resolved backend, never Colima
/// (effigy#1087). On the Native Linux qualification host the backend is Docker
/// and there is no `colima` binary, so the old unconditional `colima status`
/// probe failed the task with an `ENOENT` launch error before anything ran.
#[cfg(unix)]
#[test]
fn exec_runtime_check_never_invokes_colima_on_a_docker_backend() {
    use crate::runner::test_support::DockerBackendFixture;

    let fixture = DockerBackendFixture::new();
    let policy = fixture.policy("demo", "workspace");

    super::ensure_container_running(fixture.root(), &policy, "demo-workspace-1")
        .expect("a Docker backend is probed through `docker ps`");

    let calls = fixture.calls();
    assert!(
        calls
            .iter()
            .any(|call| call == "ps" || call.starts_with("ps ")),
        "the runtime probe is `docker ps`: {calls:#?}"
    );

    // A stopped engine is still the surface's own "not running" answer, not a
    // launcher failure, so the check reports the container rather than a spawn.
    fixture.state_engine_stopped();
    let error = super::ensure_container_running(fixture.root(), &policy, "demo-workspace-1")
        .expect_err("a stopped engine refuses the surface");
    assert!(matches!(
        error,
        RunnerError::ContainerSurfaceNotRunning { .. }
    ));
}
