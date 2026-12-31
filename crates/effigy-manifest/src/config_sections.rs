mod bootstrap;
mod bundle;
mod common;
mod container;
mod contracts;
mod docs_policy;
mod release;
mod secrets;

pub use bootstrap::{ManifestBootstrapConfig, ManifestPinnedSourceConfig};
pub use bundle::{
    ManifestBundleBase, ManifestBundleConfig, ManifestCatalogSourceConfig, ManifestSourceUpdate,
};
pub use common::{
    ManifestDuplicateBlocksConfig, ManifestEnvSchemaConfig, ManifestGodFilesConfig,
    ManifestIsolationAdoption, ManifestIsolationConfig, ManifestJsPackageManager,
    ManifestPackageManagerConfig, ManifestScanConfig, ManifestScanOutputFormat,
    ManifestTaskDefaultsConfig,
};
pub use container::{
    ManifestContainerConfig, ManifestContainerDataConfig, ManifestContainerDnsConfig,
    ManifestContainerDnsDomainDefaults, ManifestContainerDnsRouteConfig, ManifestContainerDriver,
    ManifestContainerExecAliasConfig, ManifestContainerExecAliasTableConfig,
    ManifestContainerFsEventsConfig, ManifestContainerFsEventsMode, ManifestContainerFsEventsTable,
    ManifestContainerHealthConfig, ManifestContainerHostConfig, ManifestContainerHostMount,
    ManifestContainerHostMountTable, ManifestContainerHostProcess,
    ManifestContainerHostProcessRestart, ManifestContainerLifecycleConfig,
    ManifestContainerOnTaskExit, ManifestContainerSecretDelivery, ManifestContainerSecretsConfig,
    ManifestContainerServiceConfig, ManifestContainerShutdownMode, ManifestContainerStartup,
    ManifestContainersConfig, ManifestDataConfig, ManifestDataTargetConfig,
    ManifestInlineWorkspaceContainerConfig, ManifestManagedHostListener,
    ManifestManagedHostListenerReadiness, ManifestManagedHostListenerRoute, ManifestSystemConfig,
    ManifestSystemMount, ManifestSystemMountSpec, ManifestSystemMountTable, ManifestSystemsConfig,
    ManifestWorkspaceConfig, ManifestWorkspaceContainerRef,
};
pub use contracts::ManifestContractsConfig;
pub use docs_policy::{
    ManifestDocsPolicyConfig, ManifestDocsPolicyIndexConfig, ManifestDocsPolicyNextActionConfig,
};
pub use release::{
    ManifestReleaseArtifactConfig, ManifestReleaseConfig, ManifestReleaseGateConfig,
    ManifestReleaseGateDetails, ManifestReleaseGateStage, ManifestReleaseIdentityConfig,
    ManifestReleaseIdentityKind, ManifestReleaseTargetConfig, ManifestReleaseTargetKind,
};
pub(crate) use secrets::{
    reject_retired_container_secret_scope, reject_retired_vault_keys, retired_vault_policy_key,
    retired_vault_policy_line,
};
pub use secrets::{
    secret_env_name, ManifestSecretKeyConfig, ManifestSecretTarget, ManifestSecretsBackend,
    ManifestSecretsConfig, ManifestSecretsExternalConfig, ManifestSecretsVaultConfig,
};

#[cfg(test)]
mod tests {
    use super::{
        ManifestContainerDnsConfig, ManifestContainerFsEventsConfig, ManifestContainerFsEventsMode,
        ManifestContainerHostConfig, ManifestContainerHostMount, ManifestContainerServiceConfig,
        ManifestContainersConfig, ManifestInlineWorkspaceContainerConfig, ManifestIsolationConfig,
        ManifestJsPackageManager, ManifestSystemMount, ManifestSystemsConfig,
        ManifestWorkspaceContainerRef,
    };

    #[derive(Debug, serde::Deserialize)]
    struct ContainerWrapper {
        containers: ManifestContainersConfig,
    }

    #[derive(Debug, serde::Deserialize)]
    struct SystemWrapper {
        systems: ManifestSystemsConfig,
    }

    #[derive(Debug, serde::Deserialize)]
    struct IsolationWrapper {
        isolation: ManifestIsolationConfig,
    }

    #[test]
    fn js_package_manager_mappings_are_stable() {
        assert_eq!(ManifestJsPackageManager::Bun.binary_name(), Some("bun"));
        assert_eq!(ManifestJsPackageManager::Pnpm.binary_name(), Some("pnpm"));
        assert_eq!(ManifestJsPackageManager::Npm.binary_name(), Some("npm"));
        assert_eq!(ManifestJsPackageManager::Direct.binary_name(), None);

        assert_eq!(
            ManifestJsPackageManager::Bun.vitest_command(),
            ("bun x vitest run", "bun")
        );
        assert_eq!(
            ManifestJsPackageManager::Pnpm.vitest_command(),
            ("pnpm exec vitest run", "pnpm")
        );
        assert_eq!(
            ManifestJsPackageManager::Npm.vitest_command(),
            ("npx vitest run", "npm")
        );
        assert_eq!(
            ManifestJsPackageManager::Direct.vitest_command(),
            ("vitest run", "direct")
        );

        assert_eq!(
            ManifestJsPackageManager::Bun.install_command(),
            Some("bun install")
        );
        assert_eq!(
            ManifestJsPackageManager::Pnpm.install_command(),
            Some("pnpm install")
        );
        assert_eq!(
            ManifestJsPackageManager::Npm.install_command(),
            Some("npm install")
        );
        assert_eq!(ManifestJsPackageManager::Direct.install_command(), None);
    }

    #[test]
    fn containers_config_accepts_catalog_backed_services() {
        let parsed: ContainerWrapper = toml::from_str(
            r#"
[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.services.app]
catalog = "php-fpm"
version = "8.3"
extensions = ["pdo_mysql", "redis"]

[containers.web.services.web]
catalog = "nginx"
variant = "laravel"

[containers.web.services.db]
catalog = "mariadb"
version = "10.11"
"#,
        )
        .expect("parse containers");

        let web = parsed
            .containers
            .environments
            .get("web")
            .expect("web container");
        assert!(web.compose_file.is_none());
        assert_eq!(web.primary_service.as_deref(), Some("app"));

        let app = web.services.get("app").expect("app service");
        assert_eq!(app.catalog, "php-fpm");
        assert_eq!(
            app.params.get("version"),
            Some(&toml::Value::String("8.3".to_string()))
        );
        assert_eq!(
            app.params.get("extensions"),
            Some(&toml::Value::Array(vec![
                toml::Value::String("pdo_mysql".to_string()),
                toml::Value::String("redis".to_string()),
            ]))
        );

        let web_service = web.services.get("web").expect("web service");
        assert_eq!(web_service.catalog, "nginx");
        assert_eq!(web_service.variant.as_deref(), Some("laravel"));
    }

    #[test]
    fn containers_config_accepts_secret_runtime_file_delivery() {
        let parsed: ContainerWrapper = toml::from_str(
            r#"
[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.secrets]
delivery = "runtime-files"
runtime_dir = "/run/effigy/secrets"
source_for_deferrals = true

[containers.web.services.app]
catalog = "php-fpm"
"#,
        )
        .expect("parse containers");

        let web = parsed
            .containers
            .environments
            .get("web")
            .expect("web container");
        let secrets = web.secrets.as_ref().expect("secret config");
        assert_eq!(
            secrets.delivery,
            Some(super::ManifestContainerSecretDelivery::RuntimeFiles)
        );
        assert_eq!(secrets.runtime_dir.as_deref(), Some("/run/effigy/secrets"));
        assert_eq!(secrets.source_for_deferrals, Some(true));
    }

    #[test]
    fn containers_config_rejects_legacy_context_field() {
        let result: Result<ContainerWrapper, _> = toml::from_str(
            r#"
[containers.web]
context = "dev"
primary_service = "app"
"#,
        );

        assert!(result.is_err(), "expected legacy context field rejection");
    }

    #[test]
    fn container_service_config_preserves_flattened_params() {
        let parsed: ManifestContainerServiceConfig = toml::from_str(
            r#"
catalog = "redis"
shared = true
memory = 128
enabled = true
"#,
        )
        .expect("parse service");

        assert_eq!(parsed.catalog, "redis");
        assert_eq!(parsed.variant, None);
        assert_eq!(parsed.shared, Some(true));
        assert_eq!(
            parsed.params.get("memory"),
            Some(&toml::Value::Integer(128))
        );
        assert_eq!(
            parsed.params.get("enabled"),
            Some(&toml::Value::Boolean(true))
        );
    }

    #[test]
    fn container_service_config_reads_shm_size_and_rejects_malformed_values() {
        for valid in ["64", "64b", "256m", "256MB", "1g", "2Gb", "512k", "10kb"] {
            let parsed: ManifestContainerServiceConfig =
                toml::from_str(&format!("catalog = \"postgres\"\nshm_size = \"{valid}\"\n"))
                    .unwrap_or_else(|error| panic!("`{valid}` should parse: {error}"));
            assert_eq!(parsed.shm_size.as_deref(), Some(valid));
            assert!(!parsed.params.contains_key("shm_size"));
        }

        let absent: ManifestContainerServiceConfig =
            toml::from_str("catalog = \"postgres\"").expect("parse service");
        assert_eq!(absent.shm_size, None);

        for invalid in ["", " ", "m", "256 m", "-1m", "1.5g", "256mib", "lots"] {
            let result: Result<ManifestContainerServiceConfig, _> = toml::from_str(&format!(
                "catalog = \"postgres\"\nshm_size = \"{invalid}\"\n"
            ));
            let error = result.expect_err(&format!("`{invalid}` should be rejected"));
            assert!(error.to_string().contains("shm_size"), "{error}");
        }

        let not_a_string: Result<ManifestContainerServiceConfig, _> =
            toml::from_str("catalog = \"postgres\"\nshm_size = 256\n");
        assert!(not_a_string.is_err(), "an integer is not a Compose size");
    }

    #[test]
    fn container_config_accepts_direct_compose_file() {
        let parsed: ContainerWrapper = toml::from_str(
            r#"
[containers]
default = "dev"

[containers.dev]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
"#,
        )
        .expect("parse containers");

        let dev = parsed
            .containers
            .environments
            .get("dev")
            .expect("dev container");
        assert_eq!(
            dev.compose_file.as_deref(),
            Some("infra/dev/docker-compose.yml")
        );
    }

    #[test]
    fn container_config_accepts_exec_working_dir_and_aliases() {
        let parsed: ContainerWrapper = toml::from_str(
            r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"
working_dir = "/var/www/html"

[containers.web.aliases]
mysql = "db"
artisan = { service = "app", command = "php artisan" }
"#,
        )
        .expect("parse containers");

        let web = parsed
            .containers
            .environments
            .get("web")
            .expect("web container");
        assert_eq!(web.working_dir.as_deref(), Some("/var/www/html"));
        let mysql = web.aliases.get("mysql").expect("mysql alias");
        assert_eq!(mysql.service(), "db");
        assert_eq!(mysql.command("mysql"), "mysql");
        let artisan = web.aliases.get("artisan").expect("artisan alias");
        assert_eq!(artisan.service(), "app");
        assert_eq!(artisan.command("artisan"), "php artisan");
    }

    #[test]
    fn systems_config_accepts_system_level_workspace_config_and_overrides() {
        let parsed: SystemWrapper = toml::from_str(
            r#"
[systems.dev]
container = "stack"
user = "dev"
home = "/home/dev"

[systems.dev.workspaces.app]
working_dir = "/workspace-root/app"
mounts = ["../platform", "../poodle:/workspace-root/poodle"]
"#,
        )
        .expect("parse systems");

        let system = parsed.systems.systems.get("dev").expect("dev system");
        assert_eq!(
            system
                .container
                .as_ref()
                .and_then(|container| match container {
                    ManifestWorkspaceContainerRef::Named(name) => Some(name.as_str()),
                    ManifestWorkspaceContainerRef::Inline(_) => None,
                }),
            Some("stack")
        );
        assert_eq!(system.user.as_deref(), Some("dev"));
        assert_eq!(system.home.as_deref(), Some("/home/dev"));
        let workspace = system.workspaces.get("app").expect("app workspace");
        assert_eq!(
            workspace.working_dir.as_deref(),
            Some("/workspace-root/app")
        );
        assert_eq!(
            workspace.mounts,
            vec![
                "../platform".to_owned(),
                "../poodle:/workspace-root/poodle".to_owned()
            ]
        );
    }

    #[test]
    fn systems_config_accepts_member_and_source_mount_tables() {
        let parsed: SystemWrapper = toml::from_str(
            r#"
[systems.dev]
mounts = [
  { member = "underlay", target = "/workspace/underlay", options = ["ro", "cached"] },
  { source = "../shared", catalog = true },
]
"#,
        )
        .expect("parse structured mounts");

        let mounts = &parsed.systems.systems["dev"].mounts;
        assert_eq!(mounts[0].member(), Some("underlay"));
        assert_eq!(mounts[0].source(), None);
        assert!(mounts[0].is_catalog());
        assert_eq!(mounts[1].source(), Some("../shared"));
        assert!(mounts[1].is_catalog());
    }

    #[test]
    fn systems_config_rejects_ambiguous_and_invalid_mount_tables() {
        for invalid in [
            r#"mounts = [{ member = "underlay", source = "../underlay" }]"#,
            r#"mounts = [{ target = "/workspace/shared" }]"#,
            r#"mounts = [{ member = "underlay", catalog = false }]"#,
            r#"mounts = [{ source = " " }]"#,
            r#"mounts = [{ source = "../shared", options = [""] }]"#,
        ] {
            let manifest = format!("[systems.dev]\n{invalid}\n");
            assert!(
                toml::from_str::<SystemWrapper>(&manifest).is_err(),
                "invalid mount unexpectedly parsed: {invalid}"
            );
        }
    }

    #[test]
    fn structured_mount_validation_preserves_precise_error_detail() {
        let error = toml::from_str::<SystemWrapper>(
            r#"
[systems.dev]
mounts = [{ member = "underlay", source = "../underlay" }]
"#,
        )
        .expect_err("ambiguous mount must fail")
        .to_string();

        assert!(
            error.contains("exactly one of `member`, `source`, `shared_volume` or `shared_cache`"),
            "unexpected parse error: {error}"
        );
    }

    #[test]
    fn systems_config_accepts_shared_volume_and_shared_cache_mounts() {
        let parsed: SystemWrapper = toml::from_str(
            r#"
[systems.dev.workspaces.app]
mounts = [
  { shared_volume = "effigy-shared-composer-home", target = "/home/dev/.config/composer" },
  { shared_cache = "composer-cache", target = "/home/dev/.cache/composer", options = ["ro"] },
  { shared_volume = "effigy.shared_1-x", target = "/home/dev/data", catalog = false },
]
"#,
        )
        .expect("parse shared mounts");

        let mounts = &parsed.systems.systems["dev"].workspaces["app"].mounts;
        let [volume, cache, third] = mounts.as_slice() else {
            panic!("three mounts expected, got {}", mounts.len());
        };
        let ManifestSystemMount::Table(volume) = volume else {
            panic!("structured shared volume expected");
        };
        assert_eq!(
            volume.shared_volume.as_deref(),
            Some("effigy-shared-composer-home")
        );
        assert_eq!(volume.shared_cache, None);
        assert_eq!(volume.source, None);
        assert!(
            !mounts[0].is_catalog(),
            "a shared volume is not a catalog member"
        );

        let ManifestSystemMount::Table(cache) = cache else {
            panic!("structured shared cache expected");
        };
        assert_eq!(cache.shared_cache.as_deref(), Some("composer-cache"));
        assert_eq!(cache.shared_volume, None);
        assert_eq!(cache.target.as_deref(), Some("/home/dev/.cache/composer"));
        assert_eq!(cache.options, vec!["ro".to_owned()]);
        assert!(
            !mounts[1].is_catalog(),
            "a shared cache is not a catalog member"
        );

        assert!(!third.is_catalog(), "`catalog = false` is not a member");
    }

    #[test]
    fn systems_config_rejects_invalid_shared_mounts() {
        for invalid in [
            // Exactly one source selector.
            r#"{ shared_volume = "vol", source = "../x", target = "/x" }"#,
            r#"{ shared_cache = "cache", member = "web", target = "/x" }"#,
            r#"{ shared_volume = "vol", shared_cache = "cache", target = "/x" }"#,
            // Volume names: Docker volume grammar, no traversal or paths.
            r#"{ shared_volume = "a/b", target = "/x" }"#,
            r#"{ shared_volume = "a:b", target = "/x" }"#,
            r#"{ shared_volume = "~home", target = "/x" }"#,
            r#"{ shared_volume = "a..b", target = "/x" }"#,
            r#"{ shared_volume = "-leading", target = "/x" }"#,
            r#"{ shared_volume = " ", target = "/x" }"#,
            r#"{ shared_volume = "has space", target = "/x" }"#,
            // Cache names: one path segment under <effigy_home>/shared/.
            r#"{ shared_cache = "../escape", target = "/x" }"#,
            r#"{ shared_cache = "a/b", target = "/x" }"#,
            r#"{ shared_cache = "a\\b", target = "/x" }"#,
            r#"{ shared_cache = ".", target = "/x" }"#,
            r#"{ shared_cache = "..", target = "/x" }"#,
            r#"{ shared_cache = "", target = "/x" }"#,
            // Target is required, absolute, and free of traversal.
            r#"{ shared_volume = "vol" }"#,
            r#"{ shared_cache = "cache" }"#,
            r#"{ shared_cache = "cache", target = "relative/path" }"#,
            r#"{ shared_volume = "vol", target = "/a/../b" }"#,
            r#"{ shared_volume = "vol", target = "/a:b" }"#,
            // Shared mounts are never catalog members.
            r#"{ shared_volume = "vol", target = "/x", catalog = true }"#,
            r#"{ shared_cache = "cache", target = "/x", catalog = true }"#,
        ] {
            let manifest = format!("[systems.dev]\nmounts = [{invalid}]\n");
            assert!(
                toml::from_str::<SystemWrapper>(&manifest).is_err(),
                "invalid shared mount unexpectedly parsed: {invalid}"
            );
        }
    }

    #[test]
    fn member_mount_resolution_uses_catalog_member_map() {
        let mut parsed: SystemWrapper = toml::from_str(
            r#"
[systems.dev.workspaces.app]
mounts = [{ member = "underlay", target = "/workspace/underlay" }]
"#,
        )
        .expect("parse member mount");
        let workspace = parsed
            .systems
            .systems
            .get_mut("dev")
            .expect("system")
            .workspaces
            .get_mut("app")
            .expect("workspace");
        workspace
            .resolve_member_mounts(&std::collections::BTreeMap::from([(
                "underlay".to_owned(),
                "../underlay".to_owned(),
            )]))
            .expect("resolve member");

        assert_eq!(workspace.mounts[0].member(), None);
        assert_eq!(workspace.mounts[0].source(), Some("../underlay"));
        assert!(workspace.mounts[0].is_catalog());
    }

    #[test]
    fn systems_config_accepts_working_dir() {
        let parsed: SystemWrapper = toml::from_str(
            r#"
[systems.dev]
container = "stack"
working_dir = "/workspace-root"

[systems.dev.workspaces.app]
working_dir = "/workspace-root/app"
"#,
        )
        .expect("parse systems");

        let system = parsed.systems.systems.get("dev").expect("dev system");
        assert_eq!(system.working_dir.as_deref(), Some("/workspace-root"));

        let workspace = system.workspaces.get("app").expect("app workspace");
        assert_eq!(
            workspace.working_dir.as_deref(),
            Some("/workspace-root/app")
        );
    }

    #[test]
    fn systems_config_accepts_isolation_adoption() {
        let parsed: SystemWrapper = toml::from_str(
            r#"
[systems.dev]
container = "stack"
isolation = [{ repo = "../poodle" }, { repo = "../platform" }]
"#,
        )
        .expect("parse systems");

        let system = parsed.systems.systems.get("dev").expect("dev system");
        assert_eq!(
            system
                .isolation
                .iter()
                .map(|entry| entry.repo.as_str())
                .collect::<Vec<_>>(),
            vec!["../poodle", "../platform"]
        );
    }

    #[test]
    fn isolation_config_accepts_path_list() {
        let parsed: IsolationWrapper = toml::from_str(
            r#"
[isolation]
paths = ["node_modules", ".svelte-kit", "dist"]
"#,
        )
        .expect("parse isolation");

        assert_eq!(
            parsed.isolation.paths,
            vec![
                "node_modules".to_owned(),
                ".svelte-kit".to_owned(),
                "dist".to_owned()
            ]
        );
    }

    #[test]
    fn container_config_accepts_dns_domain_and_tls() {
        let parsed: ContainerWrapper = toml::from_str(
            r#"
[containers]
default = "web"

[containers.web]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "app"

[containers.web.dns]
base_domain = "acme.test"
routes = [
  { domain = "clientname.test", tls = true, port = 4173, service = "app" }
]
"#,
        )
        .expect("parse containers");

        let dns = parsed
            .containers
            .environments
            .get("web")
            .expect("web container")
            .dns
            .as_ref()
            .expect("dns config");
        assert_eq!(dns.base_domain.as_deref(), Some("acme.test"));
        assert_eq!(dns.routes.len(), 1);
        assert_eq!(dns.routes[0].domain, "clientname.test");
        assert_eq!(dns.routes[0].tls, Some(true));
        assert_eq!(dns.routes[0].port, Some(4173));
        assert_eq!(dns.routes[0].service.as_deref(), Some("app"));
    }

    #[test]
    fn container_dns_config_defaults_tls_to_none() {
        let parsed: ManifestContainerDnsConfig = toml::from_str(
            r#"
routes = [
  { domain = "clientname.test" }
]
"#,
        )
        .expect("parse dns");

        assert_eq!(parsed.routes.len(), 1);
        assert_eq!(parsed.routes[0].domain, "clientname.test");
        assert_eq!(parsed.routes[0].tls, None);
        assert_eq!(parsed.routes[0].port, None);
        assert_eq!(parsed.routes[0].service, None);
    }

    #[test]
    fn container_dns_domains_sugar_expands_with_defaults() {
        let parsed: ManifestContainerDnsConfig = toml::from_str(
            r#"
domains = [
  "dev.example",
  "admin.example",
  "dr.example",
]
domain_defaults = { tls = true, service = "tunnel" }
"#,
        )
        .expect("parse dns sugar");

        let resolved = parsed.resolved_routes();
        assert_eq!(resolved.len(), 3);
        let domains: Vec<&str> = resolved.iter().map(|r| r.domain.as_str()).collect();
        assert_eq!(domains, ["dev.example", "admin.example", "dr.example"]);
        for route in &resolved {
            assert_eq!(route.tls, Some(true));
            assert_eq!(route.service.as_deref(), Some("tunnel"));
            assert_eq!(route.port, None);
        }

        // The same sugar also omits unset default fields and ignores blank
        // entries. Keep these input variants beside the expansion contract.
        for (name, source, expected_domain) in [
            ("without defaults", "domains = [\"a.example\"]", "a.example"),
            (
                "blank entries",
                "domains = [\"\", \"  \", \"real.example\"]",
                "real.example",
            ),
        ] {
            let parsed: ManifestContainerDnsConfig =
                toml::from_str(source).unwrap_or_else(|error| panic!("{name}: {error}"));
            let resolved = parsed.resolved_routes();
            assert_eq!(resolved.len(), 1, "{name}: {resolved:?}");
            assert_eq!(resolved[0].domain, expected_domain, "{name}");
            assert_eq!(resolved[0].tls, None, "{name}");
            assert_eq!(resolved[0].port, None, "{name}");
            assert_eq!(resolved[0].service, None, "{name}");
        }
    }

    #[test]
    fn container_dns_literal_route_overrides_sugar_for_same_domain() {
        let parsed: ManifestContainerDnsConfig = toml::from_str(
            r#"
routes = [
  { domain = "dev.example", port = 9000, service = "custom" },
]
domains = ["dev.example", "admin.example"]
domain_defaults = { tls = true, service = "tunnel" }
"#,
        )
        .expect("parse dns sugar with literal");

        let resolved = parsed.resolved_routes();
        assert_eq!(resolved.len(), 2);
        // Literal entries come first.
        assert_eq!(resolved[0].domain, "dev.example");
        assert_eq!(resolved[0].port, Some(9000));
        assert_eq!(resolved[0].service.as_deref(), Some("custom"));
        // Literal route's tls is None — not overridden by sugar default.
        assert_eq!(resolved[0].tls, None);
        // Sugar entry for the uncovered domain still expands.
        assert_eq!(resolved[1].domain, "admin.example");
        assert_eq!(resolved[1].tls, Some(true));
        assert_eq!(resolved[1].service.as_deref(), Some("tunnel"));
    }

    #[test]
    fn container_dns_target_host_propagates_from_defaults_to_sugar_routes() {
        let parsed: ManifestContainerDnsConfig = toml::from_str(
            r#"
domains = ["dev.example", "admin.example"]
domain_defaults = { tls = true, target_host = "127.0.0.1:8080" }
"#,
        )
        .expect("parse dns sugar with target_host");

        let resolved = parsed.resolved_routes();
        assert_eq!(resolved.len(), 2);
        for route in &resolved {
            assert_eq!(route.tls, Some(true));
            assert_eq!(route.target_host.as_deref(), Some("127.0.0.1:8080"));
            assert_eq!(route.service, None);
        }
    }

    #[test]
    fn container_dns_target_host_on_literal_route_round_trips() {
        let parsed: ManifestContainerDnsConfig = toml::from_str(
            r#"
routes = [
  { domain = "dev.example", tls = true, target_host = "127.0.0.1:8080" },
]
"#,
        )
        .expect("parse literal route with target_host");

        assert_eq!(parsed.routes.len(), 1);
        assert_eq!(
            parsed.routes[0].target_host.as_deref(),
            Some("127.0.0.1:8080")
        );
        assert_eq!(parsed.routes[0].service, None);
    }

    #[test]
    fn container_dns_config_accepts_additional_routes() {
        let parsed: ManifestContainerDnsConfig = toml::from_str(
            r#"
routes = [
  { domain = "clientname.test" },
  { domain = "admin.clientname.test", port = 8081, service = "admin" },
  { domain = "mailpit.clientname.test", port = 8025, tls = true, service = "mailpit" }
]
"#,
        )
        .expect("parse dns with routes");

        assert_eq!(parsed.routes.len(), 3);
        assert_eq!(parsed.routes[0].domain, "clientname.test");
        assert_eq!(parsed.routes[0].port, None);
        assert_eq!(parsed.routes[0].service, None);
        assert_eq!(parsed.routes[0].tls, None);
        assert_eq!(parsed.routes[1].domain, "admin.clientname.test");
        assert_eq!(parsed.routes[1].port, Some(8081));
        assert_eq!(parsed.routes[1].service.as_deref(), Some("admin"));
        assert_eq!(parsed.routes[1].tls, None);
        assert_eq!(parsed.routes[2].domain, "mailpit.clientname.test");
        assert_eq!(parsed.routes[2].port, Some(8025));
        assert_eq!(parsed.routes[2].service.as_deref(), Some("mailpit"));
        assert_eq!(parsed.routes[2].tls, Some(true));
    }

    #[test]
    fn systems_config_accepts_named_workspaces() {
        let parsed: SystemWrapper = toml::from_str(
            r#"
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"
container = "app"
user = "dev"
home = "/home/dev"

[systems.dev.workspaces.app]
working_dir = "/workspace"
"#,
        )
        .expect("parse systems");

        assert_eq!(parsed.systems.default.as_deref(), Some("dev"));
        let dev = parsed.systems.systems.get("dev").expect("dev system");
        assert_eq!(dev.default_workspace.as_deref(), Some("app"));
        let app = dev.workspaces.get("app").expect("app workspace");
        assert_eq!(app.working_dir.as_deref(), Some("/workspace"));
        assert_eq!(app.user, None);
        match dev.container.as_ref().expect("workspace default container") {
            ManifestWorkspaceContainerRef::Named(name) => assert_eq!(name, "app"),
            ManifestWorkspaceContainerRef::Inline(_) => {
                panic!("expected named workspace container reference")
            }
        }
    }

    #[test]
    fn systems_config_accepts_inline_workspace_container_shortcut() {
        let parsed: SystemWrapper = toml::from_str(
            r#"
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = { image = "node:22", mount = "./:/workspace", shell = "bash" }
"#,
        )
        .expect("parse systems");

        let app = parsed
            .systems
            .systems
            .get("dev")
            .expect("dev system")
            .workspaces
            .get("app")
            .expect("app workspace");
        match app.container.as_ref().expect("workspace container") {
            ManifestWorkspaceContainerRef::Inline(ManifestInlineWorkspaceContainerConfig {
                image,
                mount,
                extra,
            }) => {
                assert_eq!(image.as_deref(), Some("node:22"));
                assert_eq!(mount.as_deref(), Some("./:/workspace"));
                assert_eq!(
                    extra.get("shell"),
                    Some(&toml::Value::String("bash".to_owned()))
                );
            }
            ManifestWorkspaceContainerRef::Named(_) => {
                panic!("expected inline workspace container shortcut")
            }
        }
    }

    #[test]
    fn container_host_mounts_accept_legacy_structured_and_mixed_forms() {
        let legacy: ManifestContainerHostConfig =
            toml::from_str(r#"mounts = ["./:/workspace", "./assets:/srv/assets:ro"]"#)
                .expect("parse legacy string mounts");
        assert_eq!(legacy.mounts.len(), 2);
        assert!(
            matches!(&legacy.mounts[0], ManifestContainerHostMount::Spec(value) if value == "./:/workspace")
        );
        assert!(
            matches!(&legacy.mounts[1], ManifestContainerHostMount::Spec(value) if value == "./assets:/srv/assets:ro")
        );

        let parsed: ManifestContainerHostConfig = toml::from_str(
            r#"
mounts = [
  { host = "${PERSONAL_SSH_CONFIG}",
    container = "/home/dev/.ssh/config",
    external = true,
    options = ["ro"] },
]
"#,
        )
        .expect("parse structured mount");

        assert_eq!(parsed.mounts.len(), 1);
        match &parsed.mounts[0] {
            ManifestContainerHostMount::Table(table) => {
                assert_eq!(table.host, "${PERSONAL_SSH_CONFIG}");
                assert_eq!(table.container, "/home/dev/.ssh/config");
                assert!(table.external);
                assert_eq!(table.options, vec!["ro".to_owned()]);
            }
            ManifestContainerHostMount::Spec(_) => panic!("expected table form"),
        }

        let mixed: ManifestContainerHostConfig = toml::from_str(
            r#"mounts = ["./:/workspace", { host = "~/.config/effigy", container = "/etc/effigy", external = true }]"#,
        )
        .expect("parse mixed mounts");
        assert_eq!(mixed.mounts.len(), 2);
        assert!(matches!(
            mixed.mounts[0],
            ManifestContainerHostMount::Spec(_)
        ));
        assert!(matches!(
            mixed.mounts[1],
            ManifestContainerHostMount::Table(_)
        ));
        match &mixed.mounts[1] {
            ManifestContainerHostMount::Table(table) => {
                assert_eq!(table.host, "~/.config/effigy");
                assert_eq!(table.container, "/etc/effigy");
                assert!(table.external);
                assert!(table.options.is_empty());
            }
            ManifestContainerHostMount::Spec(_) => unreachable!("matched table above"),
        }
    }

    #[test]
    fn container_host_mount_table_defaults_external_to_false() {
        let parsed: ManifestContainerHostConfig = toml::from_str(
            r#"
mounts = [
  { host = "./assets", container = "/srv/assets" },
]
"#,
        )
        .expect("parse defaults");

        match &parsed.mounts[0] {
            ManifestContainerHostMount::Table(table) => {
                assert!(!table.external);
                assert!(table.options.is_empty());
            }
            ManifestContainerHostMount::Spec(_) => panic!("expected table form"),
        }
    }

    #[test]
    fn container_host_mount_table_rejects_unknown_fields() {
        let result: Result<ManifestContainerHostConfig, _> = toml::from_str(
            r#"
mounts = [
  { host = "./", container = "/workspace", bogus = "value" },
]
"#,
        );
        assert!(result.is_err(), "expected unknown-field rejection");
    }

    #[test]
    fn container_host_fs_events_accepts_each_shorthand_mode() {
        for (raw, expected) in [
            ("auto", ManifestContainerFsEventsMode::Auto),
            ("on", ManifestContainerFsEventsMode::On),
            ("off", ManifestContainerFsEventsMode::Off),
        ] {
            let parsed: ManifestContainerHostConfig =
                toml::from_str(&format!("fs_events = \"{raw}\"")).expect("parse shorthand");
            match parsed.fs_events.expect("fs_events declared") {
                ManifestContainerFsEventsConfig::Mode(mode) => assert_eq!(mode, expected, "{raw}"),
                ManifestContainerFsEventsConfig::Table(_) => panic!("expected shorthand for {raw}"),
            }
        }

        let unknown: Result<ManifestContainerHostConfig, _> =
            toml::from_str("fs_events = \"always\"");
        assert!(unknown.is_err(), "unknown shorthand mode is rejected");
    }

    #[test]
    fn container_host_fs_events_table_reads_every_field() {
        let parsed: ManifestContainerHostConfig = toml::from_str(
            r#"
[fs_events]
mode = "on"
paths = ["src", "assets"]
ignore = ["dist", ".cache"]
debounce_ms = 250
services = ["app"]
"#,
        )
        .expect("parse table form");

        match parsed.fs_events.expect("fs_events declared") {
            ManifestContainerFsEventsConfig::Table(table) => {
                assert_eq!(table.mode, ManifestContainerFsEventsMode::On);
                assert_eq!(table.paths, vec!["src".to_owned(), "assets".to_owned()]);
                assert_eq!(table.ignore, vec!["dist".to_owned(), ".cache".to_owned()]);
                assert_eq!(table.debounce_ms, Some(250));
                assert_eq!(table.services, vec!["app".to_owned()]);
            }
            ManifestContainerFsEventsConfig::Mode(_) => panic!("expected table form"),
        }
    }

    #[test]
    fn container_host_fs_events_table_defaults_when_fields_are_omitted() {
        let parsed: ManifestContainerHostConfig =
            toml::from_str("[fs_events]\n").expect("parse empty table");

        match parsed.fs_events.expect("fs_events declared") {
            ManifestContainerFsEventsConfig::Table(table) => {
                assert_eq!(table.mode, ManifestContainerFsEventsMode::Auto);
                assert!(table.paths.is_empty());
                assert!(table.ignore.is_empty());
                assert_eq!(table.debounce_ms, None);
                assert!(table.services.is_empty());
            }
            ManifestContainerFsEventsConfig::Mode(_) => panic!("expected table form"),
        }

        let omitted: ManifestContainerHostConfig =
            toml::from_str(r#"mounts = ["./:/workspace"]"#).expect("parse without fs_events");
        assert!(omitted.fs_events.is_none());
    }

    #[test]
    fn container_host_fs_events_table_rejects_unknown_fields() {
        let result: Result<ManifestContainerHostConfig, _> = toml::from_str(
            r#"
[fs_events]
mode = "auto"
bogus = true
"#,
        );
        assert!(result.is_err(), "expected unknown-field rejection");
    }
}
