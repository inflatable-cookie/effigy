use super::{
    activate_container_runtime_plan_for_task_using, candidate_host_mount_paths,
    ensure_exec_container_running_with, ensure_runtime_gateway_readiness_stage_using,
    ensure_runtime_running_stage, prepare_host_bind_mount_dirs, run_runtime_compose_up_stage,
    run_runtime_prep_steps, run_task_apply, runtime_activation_plan_from_request,
    runtime_activation_report_for_result, validate_policy_runtime, ActivationRequest,
};
use crate::runner::container_command::secret_env::ResolvedContainerSecretRuntime;
use crate::runner::error::RunnerError;
use crate::runner::runtime_session_context::{LeaseRefreshPolicy, RuntimeSessionContext};
use effigy_containers::{EffectiveComposeSource, EffectiveContainerPolicy, EffectiveDnsRoute};
use effigy_runtime_plan::{RuntimeActivationRoute, RuntimeCleanupResult, RuntimeLeasePolicy};
use std::ffi::OsString;
use std::fs;
use std::ops::Deref;
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub(super) fn test_policy(compose_file: PathBuf) -> EffectiveContainerPolicy {
    EffectiveContainerPolicy {
        render: None,
        repo_root: std::path::PathBuf::from("/tmp"),
        name: "web".to_owned(),
        driver: effigy_manifest::ManifestContainerDriver::Colima,
        startup: effigy_manifest::ManifestContainerStartup::Detached,
        profile: "effigy".to_owned(),
        compose_source: EffectiveComposeSource::Direct,
        compose_files: vec![compose_file],
        managed_volumes: vec![],
        borrowed_volumes: Vec::new(),
        data_peers: Vec::new(),
        data_from: None,
        shared_services: vec![],
        project_name: "demo-web".to_owned(),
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
        secret_runtime_dir: None,
        source_secret_runtime_for_deferrals: false,
        workspace_user: None,
        workspace_home: None,
        on_task_exit: effigy_manifest::ManifestContainerOnTaskExit::Stop,
        shutdown: effigy_manifest::ManifestContainerShutdownMode::Graceful,
        detach_timeout_secs: 10,
        host_processes: Vec::new(),
        fs_events: Default::default(),
    }
}

/// RAII fixture directory: dropping it (including on panic) removes the
/// temporary directory, so tests never leave stray directories under `TMPDIR`.
pub(super) struct TempTestDir(tempfile::TempDir);

impl TempTestDir {
    pub(super) fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Deref for TempTestDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        self.0.path()
    }
}

impl AsRef<Path> for TempTestDir {
    fn as_ref(&self) -> &Path {
        self.0.path()
    }
}

pub(super) fn temp_test_dir(label: &str) -> TempTestDir {
    let dir = tempfile::Builder::new()
        .prefix(&format!("effigy-runtime-prep-{label}-"))
        .tempdir()
        .expect("create temp test dir");
    TempTestDir(dir)
}

#[test]
fn prepare_host_bind_mount_dirs_creates_repo_owned_directory_mounts_only() {
    let repo_root = temp_test_dir("bind-mounts");
    let runtime_dir = repo_root.join(".effigy/runtime/data/db/mysql");
    let config_file = repo_root.join(".effigy/runtime/compose/web.conf");
    let outside_dir = std::env::temp_dir().join(format!(
        "effigy-runtime-prep-outside-{}",
        std::process::id()
    ));
    let compose_file = repo_root.join("docker-compose.yml");

    fs::create_dir_all(config_file.parent().expect("config parent")).expect("config dir");
    fs::write(
        &compose_file,
        format!(
            r#"
services:
  app:
    volumes:
      - "{}:/var/lib/mysql"
      - "{}:/etc/nginx/conf.d/web.conf"
      - "{}:/outside"
      - "named-volume:/var/lib/postgresql/data"
"#,
            runtime_dir.display(),
            config_file.display(),
            outside_dir.display()
        ),
    )
    .expect("write compose file");

    let policy = test_policy(compose_file);
    prepare_host_bind_mount_dirs(&repo_root, &policy).expect("prepare bind mounts");

    assert!(
        runtime_dir.is_dir(),
        "expected directory-style bind mount to be created"
    );
    assert!(
        !config_file.exists(),
        "expected file-style bind mount target to stay untouched"
    );
    assert!(
        !outside_dir.exists(),
        "expected outside-repo mount target to stay untouched"
    );

    let _ = fs::remove_dir_all(&outside_dir);
}

#[test]
fn prepare_host_bind_mount_dirs_leaves_an_existing_file_mount_source_alone() {
    let repo_root = temp_test_dir("bind-mount-existing-file");
    let ca_root = repo_root.join("fake-mkcert-caroot");
    let certificate = ca_root.join("rootCA.pem");
    let compose_file = repo_root.join("docker-compose.yml");

    fs::create_dir_all(&ca_root).expect("create certificate directory");
    fs::write(&certificate, "fixture certificate").expect("write certificate");
    fs::write(
        &compose_file,
        format!(
            "\nservices:\n  app:\n    volumes:\n      - \"{}:/usr/local/share/ca-certificates/rootCA.pem\"\n",
            certificate.display()
        ),
    )
    .expect("write compose file");
    let policy = test_policy(compose_file);

    prepare_host_bind_mount_dirs(&repo_root, &policy)
        .expect("an existing file mount source does not need directory creation");

    assert!(
        certificate.is_file(),
        "the file mount source remains a file"
    );
    assert_eq!(
        fs::read_to_string(&certificate).expect("read certificate"),
        "fixture certificate",
        "preparation leaves the existing file contents alone"
    );
}
#[test]
fn prepare_host_bind_mount_dirs_creates_named_volume_targets_under_repo_binds() {
    let fixture_root = temp_test_dir("named-volume-targets");
    let repo_root = fixture_root.join("repo");
    fs::create_dir_all(&repo_root).expect("repo fixture");
    let api_target = repo_root.join("acme-api/target");
    let outside_target = fixture_root.join("outside/target");
    let compose_file = repo_root.join("docker-compose.yml");

    fs::write(
        &compose_file,
        format!(
            r#"
services:
  workspace:
    volumes:
      - "{}:/workspace-root/demo"
      - "named-api-target:/workspace-root/demo/acme-api/target"
      - "{}:/outside"
      - "named-outside-target:/outside/target"
"#,
            repo_root.display(),
            fixture_root.join("outside").display(),
        ),
    )
    .expect("write compose file");

    let policy = test_policy(compose_file);
    prepare_host_bind_mount_dirs(&repo_root, &policy).expect("prepare bind mounts");

    assert!(api_target.is_dir(), "named-volume target is created");
    let created_directories = [repo_root.join("acme-api"), api_target.clone()]
        .into_iter()
        .filter(|path| path.is_dir())
        .collect::<Vec<_>>();
    assert_eq!(
        created_directories,
        [repo_root.join("acme-api"), api_target.clone()],
        "only the named-volume target's parent chain is created under the repo bind"
    );
    assert!(
        !outside_target.exists(),
        "an unrelated bind target stays untouched"
    );
}

#[test]
fn candidate_host_mount_paths_maps_named_volume_targets_through_repo_bind() {
    let repo_root = temp_test_dir("candidate-targets");
    let bind_roots = vec![(
        repo_root.path().to_path_buf(),
        "/workspace-root/demo".to_owned(),
    )];

    let candidates = candidate_host_mount_paths(
        &repo_root,
        "named-api-target:/workspace-root/demo/acme-api/target",
        &bind_roots,
    );

    assert_eq!(candidates, vec![repo_root.join("acme-api/target")]);
}

#[cfg(unix)]
#[test]
fn prepare_host_bind_mount_dirs_relaxes_repo_runtime_data_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let repo_root = temp_test_dir("bind-mount-perms");
    let runtime_dir = repo_root.join(".effigy/runtime/data/db/mysql");
    let child_dir = runtime_dir.join("contactpatch");
    let child_file = child_dir.join("ibdata1");
    let compose_file = repo_root.join("docker-compose.yml");

    fs::create_dir_all(&child_dir).expect("create child dir");
    fs::write(&child_file, "fixture").expect("write child file");
    fs::set_permissions(&runtime_dir, fs::Permissions::from_mode(0o700)).expect("chmod runtime");
    fs::set_permissions(&child_dir, fs::Permissions::from_mode(0o700)).expect("chmod child dir");
    fs::set_permissions(&child_file, fs::Permissions::from_mode(0o600)).expect("chmod child file");
    fs::write(
        &compose_file,
        format!(
            r#"
services:
  db:
    volumes:
      - "{}:/var/lib/mysql"
"#,
            runtime_dir.display(),
        ),
    )
    .expect("write compose file");

    let policy = test_policy(compose_file);
    prepare_host_bind_mount_dirs(&repo_root, &policy).expect("prepare bind mounts");

    assert_eq!(
        fs::metadata(&runtime_dir)
            .expect("runtime metadata")
            .permissions()
            .mode()
            & 0o777,
        0o777
    );
    assert_eq!(
        fs::metadata(&child_dir)
            .expect("child dir metadata")
            .permissions()
            .mode()
            & 0o777,
        0o777
    );
    assert_eq!(
        fs::metadata(&child_file)
            .expect("child file metadata")
            .permissions()
            .mode()
            & 0o777,
        0o666
    );
}

#[test]
fn prepare_host_bind_mount_dirs_refuses_a_compose_input_it_cannot_read() {
    let repo_root = temp_test_dir("bind-mount-unreadable");
    let missing = repo_root.join("docker-compose.yml");
    let policy = test_policy(missing.clone());

    let error = prepare_host_bind_mount_dirs(&repo_root, &policy)
        .expect_err("an unreadable Compose input is a failure, not a skip");
    let message = error.to_string();
    assert!(
        message.contains(&missing.display().to_string()) && message.contains("re-run"),
        "the error names the input and what to do: {message}"
    );
}

#[test]
fn prepare_host_bind_mount_dirs_refuses_a_compose_input_it_cannot_parse() {
    let repo_root = temp_test_dir("bind-mount-unparsable");
    let compose_file = repo_root.join("docker-compose.yml");
    fs::write(&compose_file, "services: [unclosed\n").expect("write compose file");
    let policy = test_policy(compose_file.clone());

    let error = prepare_host_bind_mount_dirs(&repo_root, &policy)
        .expect_err("an unparsable Compose input is a failure, not a skip");
    let message = error.to_string();
    assert!(
        message.contains(&compose_file.display().to_string()) && message.contains("not valid YAML"),
        "the error names the input and its defect: {message}"
    );
}

#[test]
fn prepare_host_bind_mount_dirs_reports_a_directory_it_cannot_create() {
    let repo_root = temp_test_dir("bind-mount-blocked");
    let blocking_file = repo_root.join(".effigy/runtime/data/db");
    let runtime_dir = blocking_file.join("mysql");
    let compose_file = repo_root.join("docker-compose.yml");
    // The bind source is missing, but a regular file in its parent chain means
    // `create_dir_all` cannot create it. Swallowing that failure would start
    // the service against a missing host path.
    fs::create_dir_all(blocking_file.parent().expect("runtime parent")).expect("runtime parent");
    fs::write(&blocking_file, "not a directory").expect("blocking file");
    fs::write(
        &compose_file,
        format!(
            "\nservices:\n  db:\n    volumes:\n      - \"{}:/var/lib/mysql\"\n",
            runtime_dir.display()
        ),
    )
    .expect("write compose file");
    let policy = test_policy(compose_file);

    let error = prepare_host_bind_mount_dirs(&repo_root, &policy)
        .expect_err("a bind directory that cannot be created is an error");
    assert!(
        error
            .to_string()
            .contains(&runtime_dir.display().to_string()),
        "the error names the path: {error}"
    );
}

#[cfg(unix)]
#[test]
fn prepare_host_bind_mount_dirs_never_widens_through_a_runtime_data_symlink() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let repo_root = temp_test_dir("bind-mount-symlink");
    let runtime_dir = repo_root.join(".effigy/runtime/data/db/mysql");
    let outside = temp_test_dir("bind-mount-outside");
    let outside_file = outside.join("secret.cnf");
    let compose_file = repo_root.join("docker-compose.yml");

    fs::create_dir_all(&runtime_dir).expect("create runtime dir");
    fs::write(&outside_file, "password = fixture").expect("write outside file");
    fs::set_permissions(&outside_file, fs::Permissions::from_mode(0o600)).expect("chmod outside");
    symlink(&outside_file, runtime_dir.join("linked.cnf")).expect("symlink into the data dir");
    fs::write(
        &compose_file,
        format!(
            "\nservices:\n  db:\n    volumes:\n      - \"{}:/var/lib/mysql\"\n",
            runtime_dir.display()
        ),
    )
    .expect("write compose file");
    let policy = test_policy(compose_file);

    prepare_host_bind_mount_dirs(&repo_root, &policy).expect("prepare bind mounts");

    assert_eq!(
        fs::metadata(&outside_file)
            .expect("outside metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600,
        "a link inside the runtime data tree must not widen its target"
    );
}

#[test]
fn runtime_prep_runs_sibling_service_recovery_before_exec_and_alias_reconciliation() {
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    run_runtime_prep_steps(
        {
            let events = Arc::clone(&events);
            move || {
                events.lock().expect("events lock").push("prepare-mounts");
                Ok(())
            }
        },
        {
            let events = Arc::clone(&events);
            move || {
                events.lock().expect("events lock").push("compose-up");
                Ok(())
            }
        },
        {
            let events = Arc::clone(&events);
            move || {
                events.lock().expect("events lock").push("exec-ready");
                Ok(())
            }
        },
        {
            let events = Arc::clone(&events);
            move |_| {
                events
                    .lock()
                    .expect("events lock")
                    .push("reconcile-aliases");
                Ok(())
            }
        },
    )
    .expect("runtime prep steps should succeed");

    assert_eq!(
        *events.lock().expect("events lock"),
        vec![
            "prepare-mounts",
            "compose-up",
            "exec-ready",
            "reconcile-aliases"
        ]
    );
}

#[test]
fn runtime_compose_up_stage_runs_the_one_apply() {
    let repo_root = Path::new("/tmp/demo-repo");
    let policy = test_policy(PathBuf::from("docker-compose.yml"));
    let calls = Arc::new(Mutex::new(Vec::<(PathBuf, Vec<OsString>, String)>::new()));

    run_runtime_compose_up_stage(repo_root, &policy, {
        let calls = Arc::clone(&calls);
        move |repo_root, _policy, args, label| {
            calls.lock().expect("calls lock").push((
                repo_root.to_path_buf(),
                args.to_vec(),
                label.to_owned(),
            ));
            Ok(())
        }
    })
    .expect("the apply succeeds");

    let calls = calls.lock().expect("calls lock");
    let (root, args, label) = &calls[0];
    assert_eq!(root, repo_root);
    assert_eq!(*label, "docker compose up");
    assert!(args.windows(2).any(|window| window == ["up", "-d"]));
    assert!(args.contains(&OsString::from("--remove-orphans")));
    assert!(!args.contains(&OsString::from("--force-recreate")));
    assert!(!args.contains(&OsString::from("--no-recreate")));
}

#[test]
fn runtime_compose_up_stage_propagates_a_compose_failure() {
    let repo_root = Path::new("/tmp/demo-repo");
    let policy = test_policy(PathBuf::from("docker-compose.yml"));
    let calls = Arc::new(Mutex::new(0usize));

    let error = run_runtime_compose_up_stage(repo_root, &policy, {
        let calls = Arc::clone(&calls);
        move |_, _, _, _| {
            *calls.lock().expect("calls lock") += 1;
            Err(RunnerError::task_invocation("service `db` exited 1"))
        }
    })
    .expect_err("a compose failure is an error");
    assert_eq!(*calls.lock().expect("calls lock"), 1);
    assert!(
        error.to_string().contains("service `db` exited 1"),
        "{error}"
    );
}

#[test]
fn task_apply_stages_and_clears_runtime_secrets_before_compose_on_both_sources() {
    let repo = tempfile::tempdir().expect("checkout");
    let home = tempfile::tempdir().expect("private Effigy home");
    let root = repo.path();
    fs::write(
        root.join("effigy.toml"),
        "[secrets]\nbackend = 'effigy-vault'\n[secrets.keys.token]\ntargets = ['containers']\n",
    )
    .unwrap();
    effigy_containers::with_test_effigy_home(home.path(), || {
        for (name, source) in [
            ("web", EffectiveComposeSource::Generated),
            ("inline", EffectiveComposeSource::Direct),
        ] {
            let dir = effigy_containers::runtime_secret_stage_dir(root, name).unwrap();
            let policy = if source == EffectiveComposeSource::Direct {
                effigy_containers::load_inline_workspace_container_policy(
                    root,
                    name,
                    &effigy_manifest::ManifestInlineWorkspaceContainerConfig {
                        image: Some("alpine:3.20".to_owned()),
                        ..Default::default()
                    },
                    Some("/workspace"),
                )
                .expect("inline Compose render")
            } else {
                let mut policy = test_policy(root.join("compose.yml"));
                policy.repo_root = root.to_path_buf();
                policy.name = name.to_owned();
                policy.compose_source = source;
                policy.secret_runtime_dir =
                    Some(effigy_manifest::DEFAULT_CONTAINER_SECRET_RUNTIME_DIR.into());
                policy
            };
            let apply = |populated, fail| {
                let env = if populated {
                    vec![("TOKEN".to_owned(), OsString::from("startup-value"))]
                } else {
                    Vec::new()
                };
                run_task_apply(
                    root,
                    &policy,
                    false,
                    |_| Ok(Vec::new()),
                    |_| Ok(resolved_runtime(env)),
                    |_, policy, _, _| {
                        if source == EffectiveComposeSource::Direct {
                            let compose = policy.read_compose(&policy.compose_files[0]).unwrap();
                            assert!(compose
                                .contains(&format!("{}:/run/effigy/secrets:ro", dir.display())));
                        }
                        let env = fs::read_to_string(dir.join("runtime.env")).unwrap();
                        let json: serde_json::Value =
                            serde_json::from_slice(&fs::read(dir.join("runtime.json")).unwrap())
                                .unwrap();
                        if populated {
                            assert!(env.contains("startup-value"));
                            assert_eq!(json["TOKEN"], "startup-value");
                        } else {
                            assert!(env.is_empty());
                            assert_eq!(json, serde_json::json!({}));
                        }
                        if fail {
                            Err(RunnerError::task_invocation("compose failed"))
                        } else {
                            Ok(())
                        }
                    },
                )
            };
            apply(true, false).expect("startup sees the populated files");
            apply(true, true).expect_err("failed apply still leaves a consistent pair");
            apply(false, false).expect("startup sees the cleared files");
            apply(true, false).expect("repopulate before removing the declaration");
            let mut policy = policy;
            policy.secret_runtime_dir = None;
            crate::runner::container_command::secret_env::stage_container_secret_runtime(
                root,
                &policy,
                &resolved_runtime(Vec::new()),
            )
            .expect("removing the last declaration clears the old bind source");
            assert!(fs::read(dir.join("runtime.env")).unwrap().is_empty());
            assert_eq!(fs::read_to_string(dir.join("runtime.json")).unwrap(), "{}");
        }
    });
}

#[test]
fn task_apply_starts_shared_services_and_delivers_secrets_before_the_one_apply() {
    let home = tempfile::tempdir().expect("private Effigy home");
    effigy_containers::with_test_effigy_home(home.path(), || {
        let repo_root = temp_test_dir("task-apply-secrets");
        let mut policy = test_policy(PathBuf::from("docker-compose.yml"));
        policy.secret_runtime_dir =
            Some(effigy_manifest::DEFAULT_CONTAINER_SECRET_RUNTIME_DIR.into());
        let order = Arc::new(Mutex::new(Vec::<String>::new()));

        let shared_order = Arc::clone(&order);
        let secrets_order = Arc::clone(&order);
        run_task_apply(
            &repo_root,
            &policy,
            true,
            move |_| {
                shared_order
                    .lock()
                    .expect("order lock")
                    .push("shared".to_owned());
                Ok(vec!["db [mariadb] -> host.docker.internal:49153".to_owned()])
            },
            move |_| {
                secrets_order
                    .lock()
                    .expect("order lock")
                    .push("secrets".to_owned());
                Ok(resolved_runtime(vec![(
                    "DB_PASSWORD".to_owned(),
                    OsString::from("from-the-vault"),
                )]))
            },
            {
                let apply_order = Arc::clone(&order);
                move |_, policy, args, label| {
                    apply_order
                        .lock()
                        .expect("order lock")
                        .push("apply".to_owned());
                    assert_eq!(label, "docker compose up");
                    assert_eq!(args, effigy_containers::compose::compose_up_args(policy));
                    Ok(())
                }
            },
        )
        .expect("the task apply succeeds");

        assert_eq!(
            *order.lock().expect("order lock"),
            vec![
                "secrets".to_owned(),
                "shared".to_owned(),
                "apply".to_owned()
            ],
            "resolve secrets before starting any services"
        );
    });
}

#[test]
fn runtime_gateway_readiness_stage_checks_gateway_before_registration() {
    let repo_root = Path::new("/tmp/demo-repo");
    let mut policy = test_policy(PathBuf::from("docker-compose.yml"));
    let events = Arc::new(Mutex::new(Vec::<String>::new()));

    ensure_runtime_gateway_readiness_stage_using(
        repo_root,
        &policy,
        || panic!("no gateway surface needs no control connection"),
        |_, _| panic!("no gateway surface needs no registration"),
    )
    .expect("no gateway surface is a no-op");

    policy.dns_routes = vec![EffectiveDnsRoute {
        domain: "demo.test".to_owned(),
        declared_domain: "demo.test".to_owned(),
        tls: false,
        port: None,
        service: None,
        target_host: None,
    }];

    ensure_runtime_gateway_readiness_stage_using(
        repo_root,
        &policy,
        {
            let events = Arc::clone(&events);
            move || {
                events
                    .lock()
                    .expect("events lock")
                    .push("gateway".to_owned());
                Ok(())
            }
        },
        {
            let events = Arc::clone(&events);
            move |repo_root, policy| {
                events.lock().expect("events lock").push(format!(
                    "register:{}:{}",
                    repo_root.display(),
                    policy.name
                ));
                Ok(())
            }
        },
    )
    .expect("gateway readiness");

    assert_eq!(
        *events.lock().expect("events lock"),
        vec![
            "gateway".to_owned(),
            format!("register:{}:web", repo_root.display()),
        ]
    );
}
#[test]
fn runtime_prep_surfaces_alias_reconciliation_failure_after_exec_recovery() {
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let error = run_runtime_prep_steps(
        {
            let events = Arc::clone(&events);
            move || {
                events.lock().expect("events lock").push("prepare-mounts");
                Ok(())
            }
        },
        {
            let events = Arc::clone(&events);
            move || {
                events.lock().expect("events lock").push("compose-up");
                Ok(())
            }
        },
        {
            let events = Arc::clone(&events);
            move || {
                events.lock().expect("events lock").push("exec-ready");
                Ok(())
            }
        },
        {
            let events = Arc::clone(&events);
            move |_| {
                events
                    .lock()
                    .expect("events lock")
                    .push("reconcile-aliases");
                Err(RunnerError::task_invocation("alias reconciliation failed"))
            }
        },
    )
    .expect_err("alias reconciliation failure should surface");

    assert!(
        matches!(error, RunnerError::TaskInvocation { .. }),
        "expected task invocation error, got {error}"
    );
    assert_eq!(
        *events.lock().expect("events lock"),
        vec![
            "prepare-mounts",
            "compose-up",
            "exec-ready",
            "reconcile-aliases"
        ]
    );
}

#[test]
fn validate_policy_runtime_uses_typed_policy_error_family() {
    let repo_root = temp_test_dir("runtime-policy-error");
    let policy = test_policy(repo_root.join("missing-compose.yml"));

    let error =
        validate_policy_runtime(&repo_root, &policy).expect_err("policy validation should fail");

    match error {
        RunnerError::ContainerRuntimePolicy { phase, detail } => {
            assert_eq!(phase, "policy validation");
            assert!(
                detail.contains("missing-compose.yml"),
                "detail should preserve original policy error: {detail}"
            );
        }
        other => panic!("expected typed runtime policy error, got {other}"),
    }
}
#[test]
fn ensure_runtime_running_stage_uses_plan_identity_when_runtime_is_stopped() {
    let calls = Arc::new(Mutex::new(Vec::<(Option<String>, Option<PathBuf>)>::new()));

    ensure_runtime_running_stage(
        true,
        Some("web".to_owned()),
        Some(PathBuf::from("/tmp/repo")),
        {
            let calls = Arc::clone(&calls);
            move |name, repo_override| {
                calls
                    .lock()
                    .expect("calls lock")
                    .push((name, repo_override));
                Ok(String::new())
            }
        },
    )
    .expect("already-running runtime needs no up call");

    assert!(calls.lock().expect("calls lock").is_empty());

    ensure_runtime_running_stage(
        false,
        Some("web".to_owned()),
        Some(PathBuf::from("/tmp/repo")),
        {
            let calls = Arc::clone(&calls);
            move |name, repo_override| {
                calls
                    .lock()
                    .expect("calls lock")
                    .push((name, repo_override));
                Ok(String::new())
            }
        },
    )
    .expect("ensure running");

    let calls = calls.lock().expect("calls lock");
    assert_eq!(
        *calls,
        [(Some("web".to_owned()), Some(PathBuf::from("/tmp/repo")))]
    );
}

#[test]
fn task_activation_side_effects_skip_gateway_for_plain_task_route() {
    let fixture = effigy_test_support::Fixture::new("q010-activation-").unwrap();
    let repo_root = fixture.path();
    let mut policy = test_policy(PathBuf::from("docker-compose.yml"));
    policy.repo_root = repo_root.to_owned();
    let events = Arc::new(Mutex::new(Vec::<String>::new()));

    let plan = runtime_activation_plan_from_request(
        repo_root,
        &policy,
        ActivationRequest {
            container_name: Some("web"),
            repo_override: Some(repo_root.to_path_buf()),
            route: RuntimeActivationRoute::Task,
            session_context: RuntimeSessionContext::default(),
            reconcile_shared_services: true,
        },
    );
    let activation = activate_container_runtime_plan_for_task_using(
        &plan,
        &policy,
        true,
        {
            let events = Arc::clone(&events);
            move |repo_root, policy, route, container_name, repo_override, _start| {
                events.lock().expect("events lock").push(format!(
                    "prepare:{route:?}:{container_name:?}:{repo_override:?}:{}:{}",
                    repo_root.display(),
                    policy.name
                ));
                Ok(false)
            }
        },
        {
            let events = Arc::clone(&events);
            move |repo_root, policy, container_name, _repo_override| {
                events.lock().expect("events lock").push(format!(
                    "permissions:{container_name:?}:{}:{}",
                    repo_root.display(),
                    policy.name
                ));
                Ok(())
            }
        },
        {
            let events = Arc::clone(&events);
            move |repo_root, policy| {
                events.lock().expect("events lock").push(format!(
                    "gateway:{}:{}",
                    repo_root.display(),
                    policy.name
                ));
                Ok(())
            }
        },
    )
    .expect("activate container runtime");

    assert_eq!(
        *events.lock().expect("events lock"),
        vec![
            format!(
                "prepare:Task:Some(\"web\"):Some(\"{}\"):{}:{}",
                repo_root.display(),
                repo_root.display(),
                policy.name
            ),
            format!(
                "permissions:Some(\"web\"):{}:{}",
                repo_root.display(),
                policy.name
            ),
        ]
    );
    assert_eq!(
        (activation.system_was_running, activation.started_held),
        (false, true)
    );
    let report = runtime_activation_report_for_result(plan, activation);
    assert_eq!(report.repo_root, repo_root);
    assert_eq!(report.policy_name, policy.name);
    assert_eq!(report.container_name.as_deref(), Some("web"));
    assert_eq!(report.lease_policy, RuntimeLeasePolicy::RefreshOnActivation);
    assert_eq!(report.cleanup_result, RuntimeCleanupResult::NotRequired);
}

#[test]
fn exec_preparation_stopped_runtime_gate_returns_explicit_start_guidance() {
    let policy = test_policy(PathBuf::from("compose.yml"));
    let mut checked_running_state = false;
    let error = ensure_exec_container_running_with(&policy, Some("web"), || {
        checked_running_state = true;
        Ok(false)
    })
    .expect_err("plain exec must leave a stopped primary service down");

    assert!(checked_running_state);
    assert!(error.to_string().contains("effigy container web up"));
}

#[test]
fn task_activation_in_a_managed_workspace_keeps_its_stack_without_gateway_readiness() {
    let fixture = effigy_test_support::Fixture::new("q010-activation-").unwrap();
    let repo_root = fixture.path();
    let mut policy = test_policy(PathBuf::from("docker-compose.yml"));
    policy.repo_root = repo_root.to_owned();
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let plan = runtime_activation_plan_from_request(
        repo_root,
        &policy,
        ActivationRequest {
            container_name: Some("web"),
            repo_override: Some(repo_root.to_path_buf()),
            route: RuntimeActivationRoute::Task,
            session_context: RuntimeSessionContext {
                lease_refresh_policy: LeaseRefreshPolicy::SkipRefresh,
                ..RuntimeSessionContext::default()
            },
            reconcile_shared_services: true,
        },
    );
    let activation = activate_container_runtime_plan_for_task_using(
        &plan,
        &policy,
        true,
        {
            let events = Arc::clone(&events);
            move |_, _, _, _, _, _| {
                events.lock().expect("events lock").push("prepare");
                Ok(true)
            }
        },
        {
            let events = Arc::clone(&events);
            move |_, _, _, _| {
                events.lock().expect("events lock").push("permissions");
                Ok(())
            }
        },
        {
            let events = Arc::clone(&events);
            move |_, _| {
                events.lock().expect("events lock").push("gateway");
                Ok(())
            }
        },
    )
    .expect("activate container runtime");

    assert_eq!(
        *events.lock().expect("events lock"),
        vec!["prepare", "permissions"]
    );
    assert_eq!(
        (activation.system_was_running, activation.started_held),
        (true, false)
    );
    assert_eq!(plan.lease.policy, RuntimeLeasePolicy::Skip);
}
#[test]
fn task_activation_surfaces_workspace_permission_failure() {
    let fixture = effigy_test_support::Fixture::new("q010-activation-").unwrap();
    let repo_root = fixture.path();
    let mut policy = test_policy(PathBuf::from("docker-compose.yml"));
    policy.repo_root = repo_root.to_owned();
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let plan = runtime_activation_plan_from_request(
        repo_root,
        &policy,
        ActivationRequest {
            container_name: Some("web"),
            repo_override: Some(repo_root.to_path_buf()),
            route: RuntimeActivationRoute::Task,
            session_context: RuntimeSessionContext::default(),
            reconcile_shared_services: true,
        },
    );
    let error = activate_container_runtime_plan_for_task_using(
        &plan,
        &policy,
        true,
        {
            let events = Arc::clone(&events);
            move |_, _, _, _, _, _| {
                events.lock().expect("events lock").push("prepare");
                Ok(false)
            }
        },
        {
            let events = Arc::clone(&events);
            move |_, _, _, _| {
                events.lock().expect("events lock").push("permissions");
                Err(RunnerError::task_invocation(
                    "workspace permission prep failed",
                ))
            }
        },
        {
            let events = Arc::clone(&events);
            move |_, _| {
                events.lock().expect("events lock").push("gateway");
                Ok(())
            }
        },
    )
    .expect_err("workspace permission failure should surface");

    assert_eq!(error.to_string(), "workspace permission prep failed");
    assert_eq!(
        *events.lock().expect("events lock"),
        vec!["prepare", "permissions"]
    );
}

#[test]
fn task_activation_surfaces_dependency_volume_failure() {
    // A nonrepairable dependency volume (Composer vendor / JS node_modules)
    // that the resolved workspace user cannot write must block task readiness
    // at the permission stage; the task child never runs.
    let fixture = effigy_test_support::Fixture::new("q010-activation-").unwrap();
    let repo_root = fixture.path();
    let mut policy = test_policy(PathBuf::from("docker-compose.yml"));
    policy.repo_root = repo_root.to_owned();
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));

    let plan = runtime_activation_plan_from_request(
        repo_root,
        &policy,
        ActivationRequest {
            container_name: Some("web"),
            repo_override: Some(repo_root.to_path_buf()),
            route: RuntimeActivationRoute::Task,
            session_context: RuntimeSessionContext::default(),
            reconcile_shared_services: true,
        },
    );
    let error = activate_container_runtime_plan_for_task_using(
        &plan,
        &policy,
        true,
        {
            let events = Arc::clone(&events);
            move |_, _, _, _, _, _| {
                events.lock().expect("events lock").push("prepare");
                Ok(false)
            }
        },
        {
            let events = Arc::clone(&events);
            move |_, _, _, _| {
                events.lock().expect("events lock").push("permissions");
                Err(RunnerError::task_invocation(
                    "resolved user `dev` (uid=501 gid=20) cannot read/write `/var/www/cbs/vendor`",
                ))
            }
        },
        {
            let events = Arc::clone(&events);
            move |_, _| {
                events.lock().expect("events lock").push("gateway");
                Ok(())
            }
        },
    )
    .expect_err("dependency volume failure should surface");

    match error {
        RunnerError::TaskInvocation(detail) => assert_eq!(
            detail,
            "resolved user `dev` (uid=501 gid=20) cannot read/write `/var/www/cbs/vendor`"
        ),
        other => panic!("expected dependency volume refusal, got {other:?}"),
    }
    assert_eq!(
        *events.lock().expect("events lock"),
        vec!["prepare", "permissions"],
        "nothing runs after a dependency volume permission failure"
    );
}

#[test]
fn activation_returns_the_published_snapshot_for_its_exec_caller() {
    let _env = crate::contract_test_support::lock_test();
    let owner = tempfile::tempdir().unwrap();
    struct Cleanup<'a>(&'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            unlock(self.0);
        }
    }
    let _cleanup = Cleanup(owner.path());
    let repo = owner.path().join("repo");
    let home = owner.path().join("home/.effigy");
    fs::create_dir_all(&repo).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(repo.join("effigy.toml"), "[containers]\ndefault='web'\n[containers.web]\ncompose_file='compose.yml'\nprimary_service='app'\n").unwrap();
    fs::write(
        repo.join("compose.yml"),
        "services:\n  app:\n    image: original\n",
    )
    .unwrap();
    effigy_containers::with_test_effigy_home(&home, || {
        let observed = crate::runner::test_support::load_fixture_policy(&repo, None).unwrap();
        let prepared = effigy_containers::policy::render::prepare_resolved(&observed).unwrap();
        let plan = runtime_activation_plan_from_request(
            &repo,
            &prepared,
            ActivationRequest {
                container_name: Some("web"),
                repo_override: None,
                route: RuntimeActivationRoute::Task,
                session_context: RuntimeSessionContext::default(),
                reconcile_shared_services: true,
            },
        );
        let activation = activate_container_runtime_plan_for_task_using(
            &plan,
            &prepared,
            true,
            |_, policy, _, _, _, _| {
                effigy_containers::policy::render::verify(policy).unwrap();
                // Editing the resolved source after activation must not replace
                // the caller's snapshot. The migration wrote the fragment the
                // declaration now resolves through.
                fs::write(
                    repo.join("infra/dev/catalog/web-app/compose.fragment.yml"),
                    "services:\n  {{ service_name }}:\n    image: changed\n",
                )
                .unwrap();
                Ok(true)
            },
            |_, _, _, _| Ok(()),
            |_, _| Ok(()),
        )
        .unwrap();
        let caller = activation.policy;
        effigy_containers::policy::render::verify(&caller).unwrap();
        assert_eq!(caller.compose_files, prepared.compose_files);
        assert!(caller.compose_files.iter().all(|path| path.exists()));
        assert!(caller
            .read_compose(&caller.compose_files[0])
            .unwrap()
            .contains("original"));
        assert_ne!(
            caller.render.as_ref().unwrap().closure.digest(),
            crate::runner::test_support::load_fixture_policy(&repo, None)
                .unwrap()
                .render
                .unwrap()
                .closure
                .digest()
        );
    });
    // Only this fixture owns these sealed object directories.
    fn unlock(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
            if let Ok(children) = fs::read_dir(path) {
                for child in children.flatten() {
                    unlock(&child.path());
                }
            }
        }
    }
}

// ------------------------------------------------- observed image platform

/// One resolved delivery, as the real apply resolves it.
fn resolved_runtime(env: Vec<(String, OsString)>) -> ResolvedContainerSecretRuntime {
    ResolvedContainerSecretRuntime {
        env: env
            .into_iter()
            .map(|(key, value)| {
                (
                    key,
                    effigy_env::secret::SecretString::new(value.to_string_lossy().into_owned()),
                )
            })
            .collect(),
        warnings: Vec::new(),
    }
}

/// Exec preparation ensures the resolved backend, never Colima (effigy#1087).
///
/// This fixture declares no `effigy.toml`, so preparation stops at the exec
/// working-dir read — the stage immediately after the runtime ensure. What the
/// proof owns is the call before it: a Docker backend is ensured with
/// `docker ps`, and no `colima` is spawned on the way.
#[cfg(unix)]
#[test]
fn exec_prep_ensures_the_docker_backend_without_invoking_colima() {
    use crate::runner::container_runtime_prep::{prepare_container_exec_runtime, StartPolicy};
    use crate::runner::test_support::DockerBackendFixture;
    use effigy_containers::environment::Retention;

    let fixture = DockerBackendFixture::new();
    let policy = fixture.policy("demo", "workspace");
    let error = prepare_container_exec_runtime(
        fixture.root(),
        &policy,
        None,
        StartPolicy {
            retention: Retention::Held,
            holders: &[],
            reconcile_shared_services: false,
        },
        false,
    )
    .expect_err("the fixture declares no exec target");

    let calls = fixture.calls();
    assert!(
        calls.iter().any(|call| call == "ps"),
        "the ensure probes the selected backend: {calls:#?}"
    );
    let message = error.to_string();
    assert!(
        !message.contains("colima"),
        "no step names the backend this host does not have: {message}"
    );
}

#[test]
fn reused_stack_mount_preparation_does_not_touch_named_volume_host_paths() {
    let fixture = effigy_test_support::Fixture::workspace("protected-mount-").expect("fixture");
    let root = fixture.path();
    let compose = root.join("compose.yml");
    let overlay = root.join("overlay.yml");
    fs::write(&compose, format!("services:\n  app:\n    volumes:\n      - '{}:/workspace'\n  other:\n    volumes:\n      - '{}:/other'\n", root.display(), root.join("node_modules/child").display())).expect("compose");
    fs::write(&overlay, "services:\n  app:\n    volumes:\n      - type: volume\n        source: deps\n        target: /workspace/node_modules\n").expect("overlay");
    let mut policy = test_policy(compose);
    policy.compose_files.push(overlay);
    super::host_mounts::prepare_host_bind_mount_dirs_with_protected_volumes(root, &policy, true)
        .expect("protected prepare");
    assert!(
        !root.join("node_modules").exists(),
        "host directory beneath a named submount must remain absent"
    );
}

#[cfg(unix)]
#[test]
fn non_bringup_routes_reuse_render_and_skip_held_reconcile_on_running_stack() {
    use effigy_containers::environment::{
        activate_with, reconcile, BackendKind, BackendReason, BackendSelection, Retention, Session,
        Up,
    };
    use effigy_containers::policy::render;
    use effigy_kernel::run::{AttachMode, GuestPublicationReceipt};
    use std::os::unix::fs::PermissionsExt;

    let _lock = crate::contract_test_support::lock_test();
    let _ambient = crate::contract_test_support::clean_fixture_environment();
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical fixture");
    let repo = root.join("repo");
    let bin = root.join("bin");
    let home = root.join("home/.effigy");
    fs::create_dir_all(&repo).expect("mkdir repo");
    fs::create_dir_all(&bin).expect("mkdir bin");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::write(
        repo.join("compose.yml"),
        "services:\n  app:\n    image: busybox\n",
    )
    .expect("write compose");
    fs::write(
        repo.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nproject_name = \"demo-web\"\nworking_dir = \"/workspace\"\n",
    )
    .expect("write manifest");
    crate::runner::test_support::migrate_declared_compose_files(&repo);

    let docker_log = root.join("docker-calls");
    let docker = bin.join("docker");
    let container_id = "a".repeat(64);
    let stub = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
subcmd=""
for arg in "$@"; do
  case "$arg" in
    up|down|ps|inspect) subcmd="$arg"; break ;;
  esac
done
case "$subcmd" in
  ps)
    case " $* " in
      *' --format '*)
        printf 'demo-web-app-1\tUp 10 seconds\t\tdemo-web\t{repo}\tapp\tFalse\n'
        ;;
    esac
    ;;
  inspect)
    printf '[{{"Id":"{id}","Name":"/demo-web-app-1","State":{{"Status":"running","Running":true,"ExitCode":0}},"Config":{{"Labels":{{"com.docker.compose.project":"demo-web","com.docker.compose.service":"app","com.docker.compose.oneoff":"False","com.docker.compose.project.working_dir":"{repo}","com.effigy.checkout":"{repo}"}}}},"Mounts":[{{"Type":"bind","Source":"{repo}","Destination":"/workspace","RW":true}}],"NetworkSettings":{{"Ports":{{}}}}}}]\n'
    ;;
esac
exit 0
"#,
        log = docker_log.display(),
        repo = repo.display(),
        id = container_id,
    );
    fs::write(&docker, stub).expect("write docker stub");
    let mut perms = fs::metadata(&docker).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&docker, perms).expect("chmod docker stub");

    let _env = crate::contract_test_support::EnvGuard::set_many(&[
        ("PATH", Some(bin.display().to_string())),
        ("HOME", Some(root.join("home").display().to_string())),
        (
            "EFFIGY_TEST_CONTAINERS_HOME",
            Some(home.display().to_string()),
        ),
        ("EFFIGY_COMPOSE_BACKEND", Some("docker".to_owned())),
    ]);

    let observed = effigy_containers::load_container_policy(&repo, Some("web")).expect("policy");
    let prepared = render::prepare_resolved(&observed).expect("prepare");
    let ctx = crate::runner::environment::context(&repo).expect("env context");
    let env = crate::runner::environment::env_ref(&prepared).expect("env ref");
    let backend = BackendSelection {
        kind: BackendKind::DockerEngine,
        engine: effigy_containers::BackendId::docker_compose(),
        context: "fixture".into(),
        reason: BackendReason::ManifestDriver("docker".into()),
    };
    let up = Up {
        render: prepared.render.as_ref().map(|r| &r.closure),
        project: &prepared.project_name,
        backend: &backend,
        retention: Retention::Held,
    };
    let managed = Session::begin(&ctx, &env, "dev:container").expect("managed session");
    reconcile(&ctx, &env, up, || Ok(())).expect("reconcile");
    activate_with(
        &ctx,
        &env,
        &[(
            managed.id(),
            AttachMode::Exclusive {
                stop_on_release: true,
            },
        )],
        |run| {
            run.publish_guest_with(|fence| {
                Ok(GuestPublicationReceipt {
                    environment: fence.clone(),
                    container_id: container_id.clone(),
                    vm_boot_id: "boot-1".to_owned(),
                    artifact_digest: format!("sha256:{}", "b".repeat(64)),
                    context_generation: 1,
                })
            })
        },
    )
    .expect("activate");

    let baseline_gen = crate::runner::environment::record(&prepared)
        .expect("record")
        .generation;
    assert!(super::environment_is_held_active(&prepared));
    fs::write(&docker_log, "").expect("reset docker log");

    for route in [
        RuntimeActivationRoute::Task,
        RuntimeActivationRoute::Exec,
        RuntimeActivationRoute::Rhai,
        RuntimeActivationRoute::Deferral,
        RuntimeActivationRoute::DataSeed,
    ] {
        assert!(!route.brings_up_environment());
        let (reused_policy, render_reused) =
            render::prepare_for_exec_observed(&observed).expect("reuse render");
        assert!(render_reused, "{route:?} should reuse unchanged render");
        let caller = Session::begin(&ctx, &env, "probe").expect("caller session");
        let was_running = super::ensure_container_runtime_prepared(
            &repo,
            &reused_policy,
            route,
            Some("web"),
            Some(repo.clone()),
            super::StartPolicy {
                retention: Retention::Held,
                holders: &[caller.id()],
                reconcile_shared_services: true,
            },
            render_reused,
        )
        .expect("prepare non-bringup route");
        assert!(was_running, "{route:?} must see running stack");
        caller.close();
        assert_eq!(
            crate::runner::environment::record(&prepared)
                .expect("record")
                .generation,
            baseline_gen,
            "{route:?} must not bump environment generation while dev:container holds it"
        );
    }

    let calls = fs::read_to_string(&docker_log).unwrap_or_default();
    assert!(
        !calls.lines().any(|line| line.contains(" up ")),
        "reused held non-bringup routes must not run compose up: {calls}"
    );
    managed.close();
}

#[cfg(unix)]
struct HeldSecretRefreshFixture {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    docker_log: PathBuf,
    observed: EffectiveContainerPolicy,
    prepared: EffectiveContainerPolicy,
    managed: effigy_containers::environment::Session<'static>,
    baseline_gen: effigy_kernel::id::Generation,
    _env: crate::contract_test_support::EnvGuard,
    _ambient: crate::contract_test_support::EnvGuard,
    _lock: crate::contract_test_support::ReentrantTestLockGuard,
}

#[cfg(unix)]
impl HeldSecretRefreshFixture {
    fn manifest(secret_targets: &str) -> String {
        format!(
            r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.database_url]
required = true
targets = {secret_targets}

[containers]
default = "web"

[containers.web]
primary_service = "app"
project_name = "demo-web"
working_dir = "/workspace"

[containers.web.secrets]
delivery = "runtime-files"
runtime_dir = "/run/effigy/secrets"

[containers.web.services.app]
catalog = "php-fpm"
"#
        )
    }

    fn write_vault(&self, records: &[(&str, &str)]) {
        Self::write_vault_at(&self.repo, "vault-passphrase", records);
    }

    fn write_vault_at(root: &Path, passphrase: &str, records: &[(&str, &str)]) {
        use effigy_secrets::{SecretValue, VaultPlaintextPayload, VaultSecretRecord};

        let mut payload = VaultPlaintextPayload::empty();
        for (name, value) in records {
            payload.records.insert(
                (*name).to_owned(),
                VaultSecretRecord::new(SecretValue::new(*value)),
            );
        }
        let envelope = payload
            .encrypt_with_passphrase(passphrase)
            .expect("encrypt vault");
        effigy_test_support::write_private_fixture(
            &root.join(".effigy/secrets/local.vault"),
            envelope
                .to_json_pretty()
                .expect("serialize vault")
                .as_bytes(),
        )
        .expect("write vault");
    }

    fn new() -> Self {
        use effigy_containers::environment::{
            activate_with, reconcile, BackendKind, BackendReason, BackendSelection, Retention,
            Session, Up,
        };
        use effigy_containers::policy::render;
        use effigy_kernel::run::{AttachMode, GuestPublicationReceipt};
        use std::os::unix::fs::PermissionsExt;

        let lock = crate::contract_test_support::lock_test();
        let ambient = crate::contract_test_support::clean_fixture_environment();
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical fixture");
        let repo = root.join("repo");
        let bin = root.join("bin");
        let home = root.join("home/.effigy");
        fs::create_dir_all(&repo).expect("mkdir repo");
        fs::create_dir_all(&bin).expect("mkdir bin");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::write(repo.join("effigy.toml"), Self::manifest("[\"containers\"]"))
            .expect("write manifest");
        Self::write_vault_at(
            &repo,
            "vault-passphrase",
            &[("database_url", "postgres://initial")],
        );

        let docker_log = root.join("docker-calls");
        let docker = bin.join("docker");
        let container_id = "a".repeat(64);
        let stub = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
subcmd=""
for arg in "$@"; do
  case "$arg" in
    up|down|ps|inspect|exec) subcmd="$arg"; break ;;
  esac
done
case "$subcmd" in
  ps)
    case " $* " in
      *' --format '*)
        printf 'demo-web-app-1\tUp 10 seconds\t\tdemo-web\t{repo}\tapp\tFalse\n'
        ;;
    esac
    ;;
  inspect)
    printf '[{{"Id":"{id}","Name":"/demo-web-app-1","State":{{"Status":"running","Running":true,"ExitCode":0}},"Config":{{"Labels":{{"com.docker.compose.project":"demo-web","com.docker.compose.service":"app","com.docker.compose.oneoff":"False","com.docker.compose.project.working_dir":"{repo}","com.effigy.checkout":"{repo}"}}}},"Mounts":[{{"Type":"bind","Source":"{repo}","Destination":"/workspace","RW":true}}],"NetworkSettings":{{"Ports":{{}}}}}}]\n'
    ;;
  exec)
    for arg in "$@"; do
      case "$arg" in
        *effigy-workspace-identity*)
          printf '501\n20\n'
          exit 0
          ;;
        *effigy-named-volume-mounts*)
          printf '1 0 0:1 / /workspace/.effigy/state rw - ext4 /dev/a rw\n2 0 0:2 / /workspace/.effigy/secrets rw - ext4 /dev/b rw\n3 0 0:3 / /workspace/node_modules rw - ext4 /dev/c rw\n4 0 0:4 / /app/.effigy/state rw - ext4 /dev/d rw\n5 0 0:5 / /app/.effigy/secrets rw - ext4 /dev/e rw\n6 0 0:6 / /app/node_modules rw - ext4 /dev/f rw\n7 0 0:7 / /home/dev/.local/share/pnpm/store rw - ext4 /dev/g rw\n'
          exit 0
          ;;
        *effigy-perm-inspect-batch*|*effigy-perm-find-batch*|*effigy-perm-access-batch*)
          marker=""
          for item in "$@"; do
            case "$item" in
              effigy-perm-inspect-batch|effigy-perm-find-batch|effigy-perm-access-batch) marker="$item"; continue ;;
            esac
            case "$marker:$item" in
              effigy-perm-inspect-batch:/*) printf 'dir 501 20 755\n' ;;
              effigy-perm-find-batch:/*) printf 'clean\n' ;;
              effigy-perm-access-batch:/*) printf 'ready\n' ;;
            esac
          done
          exit 0
          ;;
      esac
    done
    ;;
esac
exit 0
"#,
            log = docker_log.display(),
            repo = repo.display(),
            id = container_id,
        );
        fs::write(&docker, stub).expect("write docker stub");
        let mut perms = fs::metadata(&docker).expect("metadata").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&docker, perms).expect("chmod docker stub");

        let env_guard = crate::contract_test_support::EnvGuard::set_many(&[
            ("PATH", Some(format!("{}:/bin:/usr/bin", bin.display()))),
            ("HOME", Some(root.join("home").display().to_string())),
            (
                "EFFIGY_TEST_CONTAINERS_HOME",
                Some(home.display().to_string()),
            ),
            ("EFFIGY_COMPOSE_BACKEND", Some("docker".to_owned())),
            (
                "EFFIGY_TEST_SECRETS_PASSPHRASE",
                Some("vault-passphrase".to_owned()),
            ),
        ]);

        let observed =
            effigy_containers::load_container_policy(&repo, Some("web")).expect("policy");
        let prepared = render::prepare_resolved(&observed).expect("prepare");
        assert_eq!(
            prepared.compose_source,
            effigy_containers::EffectiveComposeSource::Generated
        );
        let initial_secrets =
            crate::runner::container_command::secret_env::resolve_secret_runtime_for_apply(&repo)
                .expect("initial secrets");
        crate::runner::container_command::secret_env::stage_container_secret_runtime(
            &repo,
            &prepared,
            &initial_secrets,
        )
        .expect("stage initial secrets");

        let ctx = crate::runner::environment::context(&repo).expect("env context");
        let env_ref = crate::runner::environment::env_ref(&prepared).expect("env ref");
        let backend = BackendSelection {
            kind: BackendKind::DockerEngine,
            engine: effigy_containers::BackendId::docker_compose(),
            context: "fixture".into(),
            reason: BackendReason::ManifestDriver("docker".into()),
        };
        let up = Up {
            render: prepared.render.as_ref().map(|r| &r.closure),
            project: &prepared.project_name,
            backend: &backend,
            retention: Retention::Held,
        };
        let managed = Session::begin(&ctx, &env_ref, "dev:container").expect("managed session");
        reconcile(&ctx, &env_ref, up, || Ok(())).expect("reconcile");
        activate_with(
            &ctx,
            &env_ref,
            &[(
                managed.id(),
                AttachMode::Exclusive {
                    stop_on_release: true,
                },
            )],
            |run| {
                run.publish_guest_with(|fence| {
                    Ok(GuestPublicationReceipt {
                        environment: fence.clone(),
                        container_id: container_id.clone(),
                        vm_boot_id: "boot-1".to_owned(),
                        artifact_digest: format!("sha256:{}", "b".repeat(64)),
                        context_generation: 1,
                    })
                })
            },
        )
        .expect("activate");

        let baseline_gen = crate::runner::environment::record(&prepared)
            .expect("record")
            .generation;

        Self {
            _dir: dir,
            repo,
            docker_log,
            observed,
            prepared,
            managed,
            baseline_gen,
            _env: env_guard,
            _ambient: ambient,
            _lock: lock,
        }
    }

    fn secret_env_path(&self) -> PathBuf {
        effigy_containers::runtime_secret_stage_dir(&self.repo, "web")
            .unwrap()
            .join("runtime.env")
    }

    fn secret_json_path(&self) -> PathBuf {
        effigy_containers::runtime_secret_stage_dir(&self.repo, "web")
            .unwrap()
            .join("runtime.json")
    }
}

#[cfg(unix)]
#[test]
fn reused_held_activation_refreshes_runtime_secret_files_and_rejects_missing_required_secret() {
    let fixture = HeldSecretRefreshFixture::new();
    let secret_env_file = fixture.secret_env_path();
    let secret_json_file = fixture.secret_json_path();
    assert!(fs::read_to_string(&secret_env_file)
        .expect("initial runtime.env")
        .contains("postgres://initial"));

    // Rotating a secret while dev:container is held must stage the new value on
    // subsequent routed activation without advancing environment generation.
    fixture.write_vault(&[("database_url", "postgres://rotated")]);
    fs::write(&fixture.docker_log, "").expect("reset docker log");

    let activation = super::activate_container_runtime_for_task(
        &fixture.repo,
        &fixture.observed,
        ActivationRequest {
            container_name: Some("web"),
            repo_override: Some(fixture.repo.clone()),
            route: RuntimeActivationRoute::Task,
            session_context: RuntimeSessionContext::default(),
            reconcile_shared_services: true,
        },
    )
    .expect("held task activation refreshes secrets");
    drop(activation);

    assert_eq!(
        crate::runner::environment::record(&fixture.prepared)
            .expect("record")
            .generation,
        fixture.baseline_gen,
        "secret refresh on held reuse must not advance environment generation"
    );
    assert!(fs::read_to_string(&secret_env_file)
        .expect("rotated runtime.env")
        .contains("postgres://rotated"));
    assert!(fs::read_to_string(&secret_json_file)
        .expect("rotated runtime.json")
        .contains("postgres://rotated"));
    let calls = fs::read_to_string(&fixture.docker_log).unwrap_or_default();
    assert!(
        !calls.lines().any(|line| line.contains(" up ")),
        "held reuse must not run compose up: {calls}"
    );

    // Removing a required secret from the vault must still fail closed on held reuse.
    fixture.write_vault(&[]);
    let error = super::activate_container_runtime_for_task(
        &fixture.repo,
        &fixture.observed,
        ActivationRequest {
            container_name: Some("web"),
            repo_override: Some(fixture.repo.clone()),
            route: RuntimeActivationRoute::Task,
            session_context: RuntimeSessionContext::default(),
            reconcile_shared_services: true,
        },
    )
    .expect_err("missing required secret must refuse on held reuse");
    assert!(
        error.to_string().contains("DATABASE_URL") || error.to_string().contains("database_url"),
        "{error}"
    );
    assert_eq!(
        crate::runner::environment::record(&fixture.prepared)
            .expect("record")
            .generation,
        fixture.baseline_gen,
        "refused secret check must not advance environment generation"
    );

    fixture.managed.close();
}

#[cfg(unix)]
#[test]
fn concurrent_held_activations_serialize_secret_refresh_under_environment_gate_without_generation_bump(
) {
    use effigy_kernel::gate::{Gate, Wait};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Barrier;

    let fixture = HeldSecretRefreshFixture::new();
    let secret_env_file = fixture.secret_env_path();
    let secret_json_file = fixture.secret_json_path();

    // Part 1: holding Gate(Env) blocks ReuseHeldActive before resolution or writes,
    // so rotating the vault while gated resolves the post-gate value and writes
    // both runtime files atomically without advancing environment generation.
    let gate_ctx = crate::runner::environment::context(&fixture.repo).expect("gate context");
    let env_ref = crate::runner::environment::env_ref(&fixture.prepared).expect("env ref");
    let gate = Gate::acquire(
        &gate_ctx.cx,
        gate_ctx.root,
        std::slice::from_ref(&env_ref.resource),
        Wait::FailFast,
    )
    .expect("acquire Gate(Env)");
    fixture.write_vault(&[("database_url", "postgres://while-gated")]);

    let done = Arc::new(AtomicBool::new(false));
    let worker = {
        let repo = fixture.repo.clone();
        let observed = fixture.observed.clone();
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let activation = super::activate_container_runtime_for_task(
                &repo,
                &observed,
                ActivationRequest {
                    container_name: Some("web"),
                    repo_override: Some(repo.clone()),
                    route: RuntimeActivationRoute::Task,
                    session_context: RuntimeSessionContext::default(),
                    reconcile_shared_services: true,
                },
            );
            done.store(true, Ordering::SeqCst);
            activation
        })
    };

    std::thread::sleep(std::time::Duration::from_millis(120));
    assert!(
        !done.load(Ordering::SeqCst),
        "held secret refresh must block on Gate(Env) while another holder holds it"
    );
    assert!(
        fs::read_to_string(&secret_env_file)
            .expect("initial env while gated")
            .contains("postgres://initial"),
        "runtime.env must remain unchanged while Gate(Env) is held"
    );
    assert!(
        fs::read_to_string(&secret_json_file)
            .expect("initial json while gated")
            .contains("postgres://initial"),
        "runtime.json must remain unchanged while Gate(Env) is held"
    );

    fixture.write_vault(&[("database_url", "postgres://after-gate")]);
    drop(gate);
    worker
        .join()
        .expect("worker join")
        .expect("post-gate activation succeeds");
    assert!(fs::read_to_string(&secret_env_file)
        .expect("post-gate runtime.env")
        .contains("postgres://after-gate"));
    assert!(fs::read_to_string(&secret_json_file)
        .expect("post-gate runtime.json")
        .contains("postgres://after-gate"));
    assert_eq!(
        crate::runner::environment::record(&fixture.prepared)
            .expect("record")
            .generation,
        fixture.baseline_gen
    );

    // Part 2: concurrent routed activations while the vault rotates stay paired
    // across runtime.env and runtime.json and never bump generation.
    for (alpha, beta) in [
        ("postgres://race-alpha-1", "postgres://race-beta-1"),
        ("postgres://race-alpha-2", "postgres://race-beta-2"),
    ] {
        fixture.write_vault(&[("database_url", alpha)]);
        let barrier = Arc::new(Barrier::new(3));
        let spawn_caller = |route: RuntimeActivationRoute| {
            let repo = fixture.repo.clone();
            let observed = fixture.observed.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                super::activate_container_runtime_for_task(
                    &repo,
                    &observed,
                    ActivationRequest {
                        container_name: Some("web"),
                        repo_override: Some(repo.clone()),
                        route,
                        session_context: RuntimeSessionContext::default(),
                        reconcile_shared_services: true,
                    },
                )
            })
        };
        let t1 = spawn_caller(RuntimeActivationRoute::Task);
        let t2 = spawn_caller(RuntimeActivationRoute::Rhai);
        barrier.wait();
        fixture.write_vault(&[("database_url", beta)]);
        t1.join().expect("t1 join").expect("t1 activation");
        t2.join().expect("t2 join").expect("t2 activation");

        let env_body = fs::read_to_string(&secret_env_file).expect("runtime.env");
        let json_body = fs::read_to_string(&secret_json_file).expect("runtime.json");
        let env_alpha = env_body.contains(alpha);
        let json_alpha = json_body.contains(alpha);
        let env_beta = env_body.contains(beta);
        let json_beta = json_body.contains(beta);
        assert!(
            (env_alpha && json_alpha && !env_beta && !json_beta)
                || (env_beta && json_beta && !env_alpha && !json_alpha),
            "runtime.env and runtime.json must match one secret generation:\nenv={env_body}\njson={json_body}"
        );
        assert_eq!(
            crate::runner::environment::record(&fixture.prepared)
                .expect("record")
                .generation,
            fixture.baseline_gen
        );
    }

    // Part 3: staged-target retargeting check also runs under Gate(Env) so a
    // concurrent retarget fails before writing runtime secret files.
    let gate = Gate::acquire(
        &gate_ctx.cx,
        gate_ctx.root,
        std::slice::from_ref(&env_ref.resource),
        Wait::FailFast,
    )
    .expect("acquire Gate(Env) for retarget check");
    let retarget_worker = {
        let repo = fixture.repo.clone();
        let prepared = fixture.prepared.clone();
        let caller =
            effigy_containers::environment::Session::begin(&gate_ctx, &env_ref, "retarget-probe")
                .expect("caller session");
        std::thread::spawn(move || {
            let result = super::prepare_container_exec_runtime_with(
                &repo,
                &prepared,
                Some("web"),
                super::StartPolicy {
                    retention: effigy_containers::environment::Retention::Held,
                    holders: &[caller.id()],
                    reconcile_shared_services: true,
                },
                super::ExecPrepDisposition::ReuseHeldActive,
            );
            caller.close();
            result
        })
    };
    std::thread::sleep(std::time::Duration::from_millis(80));
    fs::write(
        fixture.repo.join("effigy.toml"),
        HeldSecretRefreshFixture::manifest("[\"tasks\"]"),
    )
    .expect("retarget database_url away from containers while gated");
    drop(gate);
    let retarget_error = retarget_worker
        .join()
        .expect("retarget worker join")
        .expect_err("retargeted staged secret must fail under Gate(Env)");
    assert!(
        retarget_error.to_string().contains("database_url"),
        "{retarget_error}"
    );
    assert_eq!(
        crate::runner::environment::record(&fixture.prepared)
            .expect("record")
            .generation,
        fixture.baseline_gen
    );

    fixture.managed.close();
}
