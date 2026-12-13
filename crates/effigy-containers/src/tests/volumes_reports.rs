use super::*;

#[test]
fn load_workspace_ownership_targets_collects_named_volume_targets() {
    let _lock = crate::test_env_lock();
    let parent = effigy_test_support::Fixture::process_lifetime(&format!(
        "effigy-workspace-ownership-targets-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ))
    .expect("fixture directory");
    let root = parent.join("workspace-app-reference");
    let platform = parent.join("platform");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir repo");
    fs::create_dir_all(&platform).expect("mkdir workspace app");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "stack"

[systems.dev]
container = "stack"
user = "dev"
home = "/home/dev"
working_dir = "/workspace-root/workspace-app-reference"
mounts = ["../platform"]

[containers.stack]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "workspace"
"#,
    )
    .expect("write manifest");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        r#"
services:
  workspace:
    image: "node:22"
    volumes:
      - ../../../:/workspace-root
      - stack-cache:/cache
      - stack-node-modules:/workspace-root/workspace-app-reference/acme-client/node_modules
      - /tmp/host-path:/workspace-root/host-cache
volumes:
  stack-cache:
  stack-node-modules:
"#,
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let targets = load_workspace_ownership_targets(&policy).expect("targets");

    assert!(targets.iter().any(|value| value == "/home/dev"));
    assert!(targets.iter().any(|value| value == "/cache"));
    assert!(targets
        .iter()
        .any(|value| value == "/workspace-root/workspace-app-reference/acme-client/node_modules"));
    assert!(!targets
        .iter()
        .any(|value| value == "/workspace-root/host-cache"));
    assert!(!targets
        .iter()
        .any(|value| value == "/workspace-root/workspace-app-reference"));
}

#[test]
fn load_all_container_policies_returns_every_declared_environment() {
    let root = temp_repo("all-policies");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"

[containers.worker]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "jobs"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policies = crate::tests::fixture_all_policies(&root).expect("policies");
    assert_eq!(policies.len(), 2);
    assert_eq!(policies[0].name, "web");
    assert_eq!(policies[1].name, "worker");
}

#[test]
fn status_global_report_renders_environment_inventory() {
    let report = status_global_report(&[ContainerStatusAllEntry {
        repo_root: "/tmp/demo".to_owned(),
        container: "web".to_owned(),
        project_name: "demo-web-dev".to_owned(),
        profile: "effigy".to_owned(),
        primary_service: "app".to_owned(),
        dns_domain: Some("demo.test".to_owned()),
        dns_tls: true,
        declared_ports: vec!["18080:80".to_owned()],
        services: vec![ContainerStatusService {
            name: "app".to_owned(),
            container_name: "demo-app-1".to_owned(),
            status: "Up 2 minutes".to_owned(),
            ports: vec!["0.0.0.0:18080->80/tcp".to_owned()],
            health: None,
        }],
    }]);

    assert!(report.success_text.contains("running Effigy-managed"));
    assert!(report.success_text.contains("demo.test (tls)"));
    assert_eq!(report.json["environment_count"], 1);
    assert_eq!(report.json["environments"][0]["container"], "web");
}

/// `container status` names why a service is unhealthy, not only that it is
/// (effigy#313). Before this, `- web: Up 3 minutes (unhealthy)` was the whole
/// answer and the health check's own message never reached the operator.
#[test]
fn status_report_shows_an_unhealthy_services_last_check_output() {
    let root = temp_repo("status-unhealthy-health");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let health = ContainerServiceHealth {
        status: "unhealthy".to_owned(),
        failing_streak: 12,
        last_output: Some("GET / HTTP/1.1 404".to_owned()),
    };
    assert_eq!(
        health.text(),
        "unhealthy after 12 failed checks; its last check said: `GET / HTTP/1.1 404`"
    );
    let services = vec![
        ContainerStatusService {
            name: "web".to_owned(),
            container_name: "demo-web-1".to_owned(),
            status: "Up 3 minutes (unhealthy)".to_owned(),
            ports: vec!["0.0.0.0:8080->80/tcp".to_owned()],
            health: Some(health),
        },
        ContainerStatusService {
            name: "db".to_owned(),
            container_name: "demo-db-1".to_owned(),
            status: "Up 3 minutes (healthy)".to_owned(),
            ports: Vec::new(),
            health: None,
        },
    ];

    let report = status_report(
        &policy,
        "containerd",
        true,
        None,
        None,
        services.as_slice(),
        None,
    );

    assert!(
        report
            .success_text
            .contains("- web: Up 3 minutes (unhealthy)"),
        "{}",
        report.success_text
    );
    assert!(
        report.success_text.contains(
            "  health: unhealthy after 12 failed checks; its last check said: `GET / HTTP/1.1 404`"
        ),
        "{}",
        report.success_text
    );
    // A healthy service carries no health line, and the field stays out of
    // its JSON row.
    assert_eq!(
        report.json["services"][1]["health"],
        serde_json::Value::Null
    );
    assert_eq!(report.json["services"][0]["health"]["failing_streak"], 12);
    assert_eq!(
        report.json["services"][0]["health"]["last_output"],
        "GET / HTTP/1.1 404"
    );
}

#[test]
fn stats_global_report_renders_resource_inventory_and_warning() {
    let report = stats_global_report(
        &[ContainerStatsAllEntry {
            repo_root: "/tmp/demo".to_owned(),
            container: "web".to_owned(),
            project_name: "demo-web-dev".to_owned(),
            profile: "effigy".to_owned(),
            primary_service: "app".to_owned(),
            services: vec![
                ContainerStatsService {
                    name: "app".to_owned(),
                    container_name: "demo-app-1".to_owned(),
                    status: "Up 2 minutes".to_owned(),
                    cpu_percent: Some("1.25%".to_owned()),
                    memory_usage: Some("12.4MiB / 8GiB".to_owned()),
                    memory_percent: Some("0.15%".to_owned()),
                },
                ContainerStatsService {
                    name: "web".to_owned(),
                    container_name: "demo-web-1".to_owned(),
                    status: "Up 2 minutes".to_owned(),
                    cpu_percent: None,
                    memory_usage: None,
                    memory_percent: None,
                },
            ],
        }],
        Some("runtime stats were unavailable for: demo-web-1"),
    );

    assert_eq!(report.json["schema"], "effigy.container.stats-global.v1");
    assert_eq!(report.json["environment_count"], 1);
    assert_eq!(
        report.json["stats_warning"],
        "runtime stats were unavailable for: demo-web-1"
    );
    assert!(report
        .success_text
        .contains("[warn] runtime stats were unavailable"));
    assert!(report.success_text.contains("cpu=1.25%"));
    assert!(report.success_text.contains("memory=12.4MiB / 8GiB"));
    assert!(report.success_text.contains("cpu=unavailable"));
}

#[test]
fn status_report_renders_shared_services_and_media_mounts() {
    let root = temp_repo("status-shared-services");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let mut policy = crate::tests::fixture_policy(&root, None).expect("policy");
    policy.shared_services = vec![SharedServiceBinding {
        service_name: "db".to_owned(),
        catalog: "mariadb".to_owned(),
        domain_label: "mysql".to_owned(),
        project_name: "effigy-shared-mariadb-deadbeef".to_owned(),
        compose_file: PathBuf::from("/tmp/shared/.effigy-compose.generated.yml"),
        host: "host.docker.internal".to_owned(),
        host_port: 8106,
        container_port: 3306,
        host_env_vars: vec!["DB_HOST".to_owned(), "MYSQL_HOST".to_owned()],
        port_env_vars: vec!["DB_PORT".to_owned(), "MYSQL_PORT".to_owned()],
        render_digest: "shared-render".to_owned(),
    }];

    policy.declared_media_mounts = vec!["storage/uploads:/var/www/html/storage/uploads".to_owned()];

    let report = status_report(&policy, "containerd", true, None, Some(true), &[], None);

    assert!(report.success_text.contains("shared_services: 1"));
    assert!(report
        .success_text
        .contains("db [mariadb] -> host.docker.internal:8106"));
    assert_eq!(
        report.json["shared_services"][0]["project_name"],
        "effigy-shared-mariadb-deadbeef"
    );
    assert_eq!(
        report.json["media_mounts"][0],
        "storage/uploads:/var/www/html/storage/uploads"
    );
    assert!(report
        .success_text
        .contains("media_mounts: storage/uploads:/var/www/html/storage/uploads"));
}

#[test]
fn generated_compose_policy_includes_managed_volumes() {
    let _lock = crate::test_env_lock();
    let root = temp_repo("managed-volumes");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
primary_service = "workspace"

[containers.web.services.workspace]
catalog = "workspace-rust-bun"
working_subdir = "managed-volumes"
"#,
    )
    .expect("write manifest");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");

    // The workspace catalog declares exactly two managed volumes; their
    // names embed a hash of the fixture path, so the set is pinned on the
    // stable contract (service, persistence, mount target, kind suffix)
    // rather than the per-run hash.
    assert_eq!(policy.managed_volumes.len(), 2);
    let mut volumes: Vec<(String, bool, Option<String>, String)> = policy
        .managed_volumes
        .iter()
        .map(|volume| {
            let kind = volume
                .name
                .rsplit('-')
                .take(2)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join("-");
            (
                volume.service.clone(),
                volume.persist,
                volume.mount_target.clone(),
                kind,
            )
        })
        .collect();
    volumes.sort();
    assert_eq!(
        volumes,
        vec![
            (
                "workspace".to_owned(),
                true,
                Some("/usr/local/cargo/git".to_owned()),
                "cargo-git".to_owned(),
            ),
            (
                "workspace".to_owned(),
                true,
                Some("/usr/local/cargo/registry".to_owned()),
                "cargo-registry".to_owned(),
            ),
        ]
    );
}

#[test]
fn generated_compose_policy_defers_media_source_dirs_until_prepare() {
    let _lock = crate::test_env_lock();
    let root = temp_repo("managed-media");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.data]
media = ["storage/uploads:/var/www/html/storage/uploads"]

[containers.web.services.app]
catalog = "php-fpm"
version = "8.3"

[containers.web.services.web]
catalog = "nginx"
variant = "default"

[containers.web.services.db]
catalog = "mariadb"
"#,
    )
    .expect("write manifest");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");

    assert_eq!(
        policy.declared_media_mounts,
        vec!["storage/uploads:/var/www/html/storage/uploads".to_owned()]
    );
    assert!(!root.join("storage").exists());
    crate::validate_container_policy(&root, &policy).expect("validate without creating media");
    assert!(!root.join("storage").exists());
    crate::policy::mounts::prepare_container_mount_sources(&policy).expect("prepare media");
    assert!(root.join("storage/uploads").is_dir());

    let compose = policy
        .read_compose(&policy.compose_files[0])
        .expect("read compose");
    let expected = format!(
        "{}:/var/www/html/storage/uploads",
        root.join("storage/uploads").display()
    );
    assert_eq!(compose.matches(&expected).count(), 2, "compose: {compose}");
}

#[test]
fn generated_compose_policy_includes_declared_host_mounts_on_repo_root_services() {
    let _lock = crate::test_env_lock();
    let root = temp_repo("generated-host-mounts");
    let sibling = tempfile::tempdir().expect("sibling tempdir");
    fs::create_dir_all(sibling.path().join("public")).expect("mkdir sibling");
    fs::write(
        root.join("effigy.toml"),
        format!(
            r#"
[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.host]
mounts = [
  {{ host = "{}",
     container = "/var/www/mortcalc",
     external = true }},
]

[containers.web.services.app]
catalog = "php-fpm"
version = "8.3"

[containers.web.services.web]
catalog = "nginx"
variant = "default"

[containers.web.services.db]
catalog = "mariadb"
"#,
            sibling.path().display()
        ),
    )
    .expect("write manifest");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");

    let expected = format!(
        "{}:/var/www/mortcalc",
        sibling.path().canonicalize().unwrap().display()
    );
    assert_eq!(policy.declared_mounts, vec![expected.clone()]);

    let compose = policy
        .read_compose(&policy.compose_files[0])
        .expect("read compose");
    assert_eq!(compose.matches(&expected).count(), 2, "compose: {compose}");
}

#[test]
fn pull_production_hook_flows_from_policy_into_its_report() {
    // The hook parses into the policy exactly.
    let _lock = crate::test_env_lock();
    let root = temp_repo("pull-production-policy");
    fs::create_dir_all(root.join("scripts")).expect("mkdir scripts");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.data]
pull_production = "scripts/pull-production.sh"

[containers.web.services.app]
catalog = "php-fpm"
version = "8.3"
"#,
    )
    .expect("write manifest");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");

    assert_eq!(
        policy.pull_production_hook.as_deref(),
        Some("scripts/pull-production.sh")
    );

    // The report renders the hook contract from a policy.
    let root = temp_repo("pull-production-report");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let report = crate::data_pull_production_report(
        &policy,
        &crate::ContainerDataHookResult {
            hook: "rhai:scripts/pull-prod.rhai".to_owned(),
        },
        true,
        Some("ready"),
    );

    assert_eq!(
        report.json["schema"],
        "effigy.container.data-pull-production.v1"
    );
    assert_eq!(report.json["hook"], "rhai:scripts/pull-prod.rhai");
    assert_eq!(report.json["colima_started"], true);
    assert!(report
        .success_text
        .contains("ran production data hook for container `web`"));
}

#[test]
fn reset_report_renders_keep_data_volume_actions() {
    let root = temp_repo("reset-report");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let report = crate::reset_report(
        &policy,
        true,
        true,
        false,
        Some(&VolumeClassification {
            keep: vec!["demo-web-dev-db-data".to_owned()],
            remove: vec!["demo-web-dev-cache-data".to_owned()],
        }),
    );

    assert!(report
        .success_text
        .contains("preserved persistent data volumes"));
    assert!(report
        .success_text
        .contains("kept_volumes: demo-web-dev-db-data"));
    assert!(report
        .success_text
        .contains("removed_volumes: demo-web-dev-cache-data"));
    assert_eq!(report.json["keep_data"], true);
    assert_eq!(report.json["wipe_data"], false);
    assert_eq!(report.json["volumes"]["kept"][0], "demo-web-dev-db-data");
    assert_eq!(
        report.json["volumes"]["removed"][0],
        "demo-web-dev-cache-data"
    );
}

#[test]
fn data_list_report_renders_volume_inventory_and_unavailable_metadata() {
    let root = temp_repo("data-list-report");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let report = data_list_report(
        &policy,
        false,
        &[
            ContainerDataVolumeEntry {
                name: "demo-web-dev-db-data".to_owned(),
                service: "db".to_owned(),
                persist: true,
                size_bytes: Some(2048),
                mount_point: Some("/var/lib/docker/volumes/demo-web-dev-db-data/_data".to_owned()),
            },
            ContainerDataVolumeEntry {
                name: "demo-web-dev-app-node-modules".to_owned(),
                service: "app".to_owned(),
                persist: false,
                size_bytes: None,
                mount_point: None,
            },
        ],
    );

    assert_eq!(report.json["schema"], "effigy.container.data-list.v1");
    assert_eq!(report.json["volume_count"], 2);
    assert_eq!(report.json["volumes"][0]["classification"], "persistent");
    assert_eq!(report.json["volumes"][1]["classification"], "ephemeral");
    assert!(report
        .success_text
        .contains("runtime_metadata: unavailable"));
    assert!(report.success_text.contains("size=2.0 KiB"));
    assert!(report.success_text.contains("size=unavailable"));
}

#[test]
fn cache_list_global_report_groups_by_project_in_text() {
    let report = crate::cache_list_global_report(
        "effigy",
        "profile-wide cache inventory",
        &[
            crate::ContainerCacheGlobalEntry {
                name: "workspace-app-reference-dev-workspace-acme-api-target".to_owned(),
                kind: "rust-target".to_owned(),
                size_bytes: Some(2048),
                mount_point: Some("/var/lib/mock/acme-api-target".to_owned()),
                project_name: Some("workspace-app-reference-dev".to_owned()),
                in_use: true,
            },
            crate::ContainerCacheGlobalEntry {
                name: "contact-patch-dev-workspace-cargo-git".to_owned(),
                kind: "cargo-git".to_owned(),
                size_bytes: Some(4096),
                mount_point: Some("/var/lib/mock/cargo-git".to_owned()),
                project_name: Some("contact-patch-dev".to_owned()),
                in_use: false,
            },
        ],
    );

    assert_eq!(
        report.json["schema"],
        "effigy.container.cache-list-global.v1"
    );
    assert_eq!(report.json["scope"], "profile-wide cache inventory");
    assert_eq!(report.json["projects"].as_array().map(Vec::len), Some(2));
    assert_eq!(report.json["reclaimable_size_bytes"], 4096);
    assert_eq!(report.json["in_use_size_bytes"], 2048);
    assert_eq!(report.json["unknown_size_count"], 0);
    assert_eq!(report.json["size_complete"], true);
    assert!(report.success_text.contains("reclaimable=4.0 KiB"));
    assert!(report.success_text.contains("in_use_size=2.0 KiB"));
    assert!(report.success_text.contains("contact-patch-dev:\n- "));
    assert!(report
        .success_text
        .contains("\n\nworkspace-app-reference-dev:\n- "));
    assert!(!report.success_text.contains("project="));
}

#[test]
fn cache_list_global_report_keeps_incomplete_size_totals_honest() {
    let report = crate::cache_list_global_report(
        "effigy",
        "profile-wide cache inventory",
        &[
            crate::ContainerCacheGlobalEntry {
                name: "dead-wt-target".to_owned(),
                kind: "rust-target".to_owned(),
                size_bytes: Some(28 * 1024 * 1024 * 1024),
                mount_point: Some("/var/lib/mock/dead-target".to_owned()),
                project_name: Some("acowtancy-dev-wt-dead".to_owned()),
                in_use: false,
            },
            crate::ContainerCacheGlobalEntry {
                name: "efv-legacy".to_owned(),
                kind: "rust-target".to_owned(),
                size_bytes: None,
                mount_point: None,
                project_name: Some("acowtancy-dev".to_owned()),
                in_use: true,
            },
        ],
    );

    assert_eq!(
        report.json["reclaimable_size_bytes"],
        28u64 * 1024 * 1024 * 1024
    );
    assert_eq!(report.json["in_use_size_bytes"], 0);
    assert_eq!(report.json["unknown_size_count"], 1);
    assert_eq!(report.json["size_complete"], false);
    assert!(report.success_text.contains("reclaimable=28.0 GiB"));
    assert!(report.success_text.contains("1 size unavailable"));
}

#[test]
fn volume_list_report_renders_filter_contracts() {
    let report = crate::volume_list_report(
        "global runtime volume inventory",
        Some("orphans"),
        &[
            crate::ContainerVolumeGlobalEntry {
                name: "dtn-dev-web-vendor".to_owned(),
                backend: "docker".to_owned(),
                profile: "docker".to_owned(),
                project_name: Some("dtn-dev".to_owned()),
                repo_root: Some("/tmp/missing-dtn".to_owned()),
                service: Some("app".to_owned()),
                mount_target: Some("/var/www/dtn/vendor".to_owned()),
                persist: Some(false),
                size_bytes: Some(4096),
                in_use: false,
                orphaned: true,
                orphan_reason: Some("repo-missing".to_owned()),
            },
            crate::ContainerVolumeGlobalEntry {
                name: "acowtancy-dev-db-data".to_owned(),
                backend: "containerd".to_owned(),
                profile: "effigy".to_owned(),
                project_name: Some("acowtancy-dev".to_owned()),
                repo_root: Some("/tmp/acowtancy".to_owned()),
                service: Some("db".to_owned()),
                mount_target: Some("/var/lib/mysql".to_owned()),
                persist: Some(true),
                size_bytes: None,
                in_use: true,
                orphaned: false,
                orphan_reason: None,
            },
        ],
        &[],
    );

    assert_eq!(report.json["schema"], "effigy.container.volume-list.v1");
    assert_eq!(report.json["filter"], "orphans");
    assert_eq!(report.json["volume_count"], 2);
    assert_eq!(report.json["orphan_count"], 1);
    assert_eq!(report.json["in_use_count"], 1);
    assert_eq!(report.json["inactive_count"], 1);
    assert!(report.success_text.contains("/tmp/missing-dtn:"));
    assert!(report.success_text.contains("orphaned:repo-missing"));
    assert!(report.success_text.contains("docker ephemeral"));
    assert!(report.success_text.contains("containerd persistent"));
    assert!(report.success_text.contains("in-use"));
    assert!(report.success_text.contains("inactive"));

    // The dormant filter keeps its own counts and never emits orphan counts.
    let report = crate::volume_list_report(
        "repo volume inventory for /tmp/workspace-app-reference",
        Some("dormant"),
        &[crate::ContainerVolumeGlobalEntry {
            name: "efv-f1958972bdd653b9".to_owned(),
            backend: "containerd".to_owned(),
            profile: "effigy".to_owned(),
            project_name: Some("workspace-app-reference-dev".to_owned()),
            repo_root: Some("/tmp/workspace-app-reference".to_owned()),
            service: None,
            mount_target: None,
            persist: None,
            size_bytes: Some(5_700_000_000),
            in_use: false,
            orphaned: true,
            orphan_reason: Some("no-longer-declared".to_owned()),
        }],
        &[],
    );

    assert_eq!(report.json["schema"], "effigy.container.volume-list.v1");
    assert_eq!(report.json["filter"], "dormant");
    assert_eq!(report.json["volume_count"], 1);
    assert_eq!(report.json["dormant_count"], 1);
    assert_eq!(report.json.get("orphan_count"), None);
    assert!(report.success_text.contains("dormant=1"));
    assert!(report.success_text.contains("orphaned:no-longer-declared"));
}

#[test]
fn volume_prune_report_renders_contract() {
    let report = crate::volume_prune_report(
        "repo volume inventory for /tmp/workspace-app-reference",
        "dormant",
        &[
            crate::ContainerVolumePruneEntry {
                name: "legacy-postgres".to_owned(),
                backend: "containerd".to_owned(),
                profile: "effigy".to_owned(),
                project_name: Some("workspace-app-reference-dev".to_owned()),
                size_bytes: Some(1024),
                removed: true,
                in_use: false,
                orphan_reason: Some("no-longer-declared".to_owned()),
            },
            crate::ContainerVolumePruneEntry {
                name: "legacy-live".to_owned(),
                backend: "docker".to_owned(),
                profile: "docker".to_owned(),
                project_name: Some("dtn-dev".to_owned()),
                size_bytes: None,
                removed: false,
                in_use: true,
                orphan_reason: None,
            },
        ],
    );

    assert_eq!(report.json["schema"], "effigy.container.volume-prune.v1");
    assert_eq!(report.json["filter"], "dormant");
    assert_eq!(report.json["removed_count"], 1);
    assert_eq!(report.json["removed_size_bytes"], 1024);
    assert_eq!(report.json["skipped_count"], 1);
    assert_eq!(report.json["skipped_size_bytes"], 0);
    assert!(report.success_text.contains("removed 1 volume"));
    assert!(report.success_text.contains("(1.0 KiB)"));
    assert!(report.success_text.contains("legacy-postgres"));
    assert!(report.success_text.contains("removed"));
    assert!(report.success_text.contains("skipped: in-use"));
}

#[test]
fn cache_prune_report_renders_size_totals() {
    let report = crate::cache_prune_report(
        "profile-wide cache inventory",
        &[
            crate::ContainerCachePruneEntry {
                name: "workspace-cargo-registry".to_owned(),
                kind: "cargo-registry".to_owned(),
                size_bytes: Some(2048),
                project_name: Some("workspace-app-reference-dev".to_owned()),
                removed: true,
                in_use: false,
            },
            crate::ContainerCachePruneEntry {
                name: "workspace-target".to_owned(),
                kind: "rust-target".to_owned(),
                size_bytes: Some(4096),
                project_name: Some("dtn-dev".to_owned()),
                removed: false,
                in_use: true,
            },
        ],
    );

    assert_eq!(report.json["schema"], "effigy.container.cache-prune.v1");
    assert_eq!(report.json["removed_count"], 1);
    assert_eq!(report.json["removed_size_bytes"], 2048);
    assert_eq!(report.json["skipped_count"], 1);
    assert_eq!(report.json["skipped_size_bytes"], 4096);
    assert!(report.success_text.contains("removed 1 cache volume"));
    assert!(report.success_text.contains("(2.0 KiB)"));
    assert!(report.success_text.contains("workspace-cargo-registry"));
    assert!(report.success_text.contains("skipped: in-use"));
}

#[test]
fn data_transfer_report_renders_export_contract() {
    let root = temp_repo("data-transfer-report");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let report = data_transfer_report(
        &policy,
        ContainerDataTransferAction::Export,
        &ContainerDataVolumeEntry {
            name: "demo-web-dev-db-data".to_owned(),
            service: "db".to_owned(),
            persist: true,
            size_bytes: None,
            mount_point: None,
        },
        Path::new("/tmp/demo-backup.tar.gz"),
    );

    assert_eq!(report.json["schema"], "effigy.container.data-export.v1");
    assert_eq!(report.json["action"], "export");
    assert_eq!(report.json["volume"]["name"], "demo-web-dev-db-data");
    assert_eq!(report.json["output_path"], "/tmp/demo-backup.tar.gz");
    assert!(report.success_text.contains("exported managed volume"));
}

#[test]
fn status_report_prefers_runtime_services_over_compose_ps_text() {
    let root = temp_repo("status-services");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let services = vec![ContainerStatusService {
        name: "app".to_owned(),
        container_name: "demo-app-1".to_owned(),
        status: "Up 2 minutes".to_owned(),
        ports: vec!["0.0.0.0:8080->80/tcp".to_owned()],
        health: None,
    }];

    let report = status_report(
        &policy,
        "containerd",
        true,
        None,
        Some(true),
        services.as_slice(),
        Some("NAME STATUS\napp running\n"),
    );

    assert!(report.success_text.contains("services:"));
    assert!(report
        .success_text
        .contains("- app: Up 2 minutes [0.0.0.0:8080->80/tcp]"));
    assert!(!report.success_text.contains("compose status:"));
    assert_eq!(report.json["services"][0]["name"], "app");
}

#[test]
fn status_report_renders_exited_owned_services() {
    let root = temp_repo("status-exited");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let services = vec![ContainerStatusService {
        name: "postgres".to_owned(),
        container_name: "demo-postgres-1".to_owned(),
        status: "Exited (255) 2 minutes ago".to_owned(),
        ports: Vec::new(),
        health: None,
    }];

    let report = status_report(
        &policy,
        "containerd",
        true,
        None,
        None,
        services.as_slice(),
        None,
    );

    assert!(report
        .success_text
        .lines()
        .any(|line| line == "- postgres: Exited (255) 2 minutes ago"));
    assert_eq!(
        report.json["services"][0]["status"],
        "Exited (255) 2 minutes ago"
    );
    assert_eq!(report.json["runtime_running"], true);
}

#[test]
fn status_report_includes_primary_service_exec_ready_state() {
    let root = temp_repo("status-exec-ready");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let report = status_report(&policy, "containerd", true, None, Some(false), &[], None);

    assert_eq!(report.json["primary_service_exec_ready"], false);
    assert!(report
        .success_text
        .contains("primary_service_exec_ready: no"));
}

#[test]
fn status_report_emits_an_empty_services_array_when_the_runtime_is_stopped() {
    let root = temp_repo("status-stopped-empty-services");
    fs::write(
        root.join("effigy.toml"),
        r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
    )
    .expect("write manifest");
    fs::create_dir_all(root.join("infra/dev")).expect("mkdir compose dir");
    fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .expect("compose");

    let policy = crate::tests::fixture_policy(&root, None).expect("policy");
    let report = status_report(&policy, "containerd", false, None, None, &[], None);

    assert_eq!(report.json["runtime_running"], false);
    assert_eq!(report.json["services"], serde_json::json!([]));
    assert!(report.success_text.contains("services:"));
    assert!(report.success_text.contains("(none)"));
}
