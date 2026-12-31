use super::*;
use crate::fragment::{CatalogFragment, FragmentSource};
use crate::schema::ServiceSchema;

#[test]
fn sibling_map_builds_correctly() {
    let schema_str = r#"
[service]
name = "mariadb"

[ports]
default = [3306]
"#;
    let schema = ServiceSchema::parse(schema_str, "mariadb").unwrap();

    let mut fragments = IndexMap::new();
    let decl = ServiceDeclaration {
        shm_size: None,
        name: "db".to_string(),
        catalog: "mariadb".to_string(),
        params: HashMap::new(),
        variant: None,
        config: None,
    };
    let fragment = CatalogFragment {
        name: "mariadb".to_string(),
        schema,
        compose_template: String::new(),
        dockerfile: None,
        config_variants: HashMap::new(),
        config_variant_filenames: HashMap::new(),
        param_variants: HashMap::new(),
        source: FragmentSource::Baseline,
    };
    fragments.insert("db".to_string(), (decl, fragment));

    let resolved_params = HashMap::from([("db".to_string(), HashMap::new())]);
    let siblings = ComposeAssembler::build_sibling_map(&fragments, &resolved_params);

    // Accessible by catalog name.
    assert!(siblings.contains_key("mariadb"));
    assert_eq!(siblings["mariadb"].name, "db");
    assert_eq!(siblings["mariadb"].port, Some(3306));

    // Accessible by service name.
    assert!(siblings.contains_key("db"));
    assert_eq!(siblings["db"].catalog, "mariadb");
}

#[test]
fn extract_service_definition_from_valid_yaml() {
    let yaml = "services:\n  app:\n    image: php:8.3\n    ports:\n      - '9000:9000'\n";
    let def = ComposeAssembler::extract_service_definition(yaml, "app", "test").unwrap();
    assert!(def.get("image").is_some());
    assert_eq!(def.get("image").unwrap().as_str().unwrap(), "php:8.3");
}

#[test]
fn extract_service_definition_refuses_unusable_templates() {
    // Each input fails for a distinct reason; the refusal names the cause so
    // a broken fragment template is diagnosable instead of a bare Err.
    for (yaml, expected_reason) in [
        (
            "not: valid: yaml: {{{{",
            "rendered template produced invalid YAML",
        ),
        (
            "app:\n  image: php:8.3\n",
            "rendered template missing top-level 'services' key",
        ),
    ] {
        let error = ComposeAssembler::extract_service_definition(yaml, "app", "test")
            .expect_err("unusable template must be refused");
        let message = error.to_string();
        assert!(
            message.contains(expected_reason),
            "input {yaml:?} refused without naming the cause: {message}"
        );
    }
}

#[test]
fn build_compose_document_with_volumes() {
    let mut services = serde_yaml::Mapping::new();
    let mut app = serde_yaml::Mapping::new();
    app.insert(
        YamlValue::String("image".to_string()),
        YamlValue::String("test:latest".to_string()),
    );
    services.insert(
        YamlValue::String("app".to_string()),
        YamlValue::Mapping(app),
    );

    let volumes = vec![VolumeInfo {
        project_name: "test".to_string(),
        name: "test-data".to_string(),
        named: true,
        persist: true,
        persist_explicit: true,
        service: "db".to_string(),
        mount: Some("/var/lib/mysql".to_string()),
    }];

    let yaml =
        ComposeAssembler::build_compose_document(services, "test", "/tmp/test", &volumes).unwrap();
    assert!(yaml.contains("services:"));
    assert!(yaml.contains("app:"));
    assert!(yaml.contains("volumes:"));
    assert!(yaml.contains("test-data:"));
    assert!(yaml.contains("driver: local"));
    assert!(yaml.contains("com.effigy.managed: 'true'"));
    assert!(yaml.contains("com.effigy.project: test"));
    assert!(yaml.contains("com.effigy.repo-root: /tmp/test"));
    assert!(yaml.contains("com.effigy.service: db"));
    assert!(yaml.contains("com.effigy.volume-name: test-data"));
    assert!(yaml.contains("com.effigy.mount-target: /var/lib/mysql"));
}

#[test]
fn build_compose_document_without_volumes() {
    let mut services = serde_yaml::Mapping::new();
    let mut app = serde_yaml::Mapping::new();
    app.insert(
        YamlValue::String("image".to_string()),
        YamlValue::String("test:latest".to_string()),
    );
    services.insert(
        YamlValue::String("app".to_string()),
        YamlValue::Mapping(app),
    );

    let yaml =
        ComposeAssembler::build_compose_document(services, "test", "/tmp/test", &[]).unwrap();
    // Structural check, not a substring probe: the emitted document must have
    // no top-level `volumes:` mapping while keeping the service.
    let document: serde_yaml::Value = serde_yaml::from_str(&yaml).expect("valid yaml");
    assert!(document.get("volumes").is_none(), "{yaml}");
    assert!(
        document["services"]["app"]["image"] == "test:latest",
        "{yaml}"
    );
}

#[test]
fn fragment_build_context_path_uses_supplied_catalog_root() {
    assert_eq!(
        ComposeAssembler::fragment_build_context_path(
            ".effigy/runtime/compose/.effigy-catalog",
            "app"
        ),
        ".effigy/runtime/compose/.effigy-catalog/app"
    );
    assert_eq!(
        ComposeAssembler::fragment_build_context_path(".effigy-catalog/", "app"),
        ".effigy-catalog/app"
    );
}

#[test]
fn discovered_volume_persist_treats_cache_like_mounts_as_ephemeral() {
    assert!(!discovered_volume_persist("/var/www/dtn/vendor"));
    assert!(!discovered_volume_persist("/var/www/dtn/node_modules"));
    assert!(!discovered_volume_persist("/workspace-root/api/target"));
    assert!(!discovered_volume_persist(
        "/home/dev/.local/share/pnpm/store"
    ));
    assert!(!discovered_volume_persist("/usr/local/cargo/git"));
    assert!(!discovered_volume_persist("/usr/local/cargo/registry"));
    assert!(discovered_volume_persist("/var/lib/mysql"));
}

#[test]
fn escape_compose_dollar_literals_preserves_shell_variables_for_compose() {
    assert_eq!(
        escape_compose_dollar_literals(
            r#"wget -q -O /dev/null http://127.0.0.1:80/ >/dev/null 2>&1; code=$?; [ "$code" -eq 0 ] || [ "$code" -eq 8 ]"#
        ),
        r#"wget -q -O /dev/null http://127.0.0.1:80/ >/dev/null 2>&1; code=$$?; [ "$$code" -eq 0 ] || [ "$$code" -eq 8 ]"#
    );
    assert_eq!(
        escape_compose_dollar_literals(r#"code=$$?; [ "$$code" -eq 0 ]"#),
        r#"code=$$?; [ "$$code" -eq 0 ]"#
    );
    assert_eq!(escape_compose_dollar_literals("no dollars"), "no dollars");
}

#[test]
fn qualified_catalog_names_resolve_siblings_and_normalize_database_params() {
    let resolver = CatalogResolver::new(None);
    let mariadb = resolver.resolve("baseline/mariadb").unwrap();
    let postgres = resolver.resolve("baseline/postgres").unwrap();
    let php_fpm = resolver.resolve("baseline/php-fpm").unwrap();

    let mut fragments = IndexMap::new();
    let db_decl = ServiceDeclaration {
        shm_size: None,
        name: "db".to_string(),
        catalog: "baseline/mariadb".to_string(),
        params: HashMap::from([(
            "databases".to_string(),
            toml::Value::Array(vec![
                toml::Value::String("primary".to_string()),
                toml::Value::String("analytics".to_string()),
            ]),
        )]),
        variant: None,
        config: None,
    };
    let pg_decl = ServiceDeclaration {
        shm_size: None,
        name: "pg".to_string(),
        catalog: "acme/postgres".to_string(),
        params: HashMap::from([(
            "database".to_string(),
            toml::Value::String("custom_pg".to_string()),
        )]),
        variant: None,
        config: None,
    };
    let php_decl = ServiceDeclaration {
        shm_size: None,
        name: "app".to_string(),
        catalog: "baseline/php-fpm".to_string(),
        params: HashMap::new(),
        variant: None,
        config: None,
    };

    let db_params = ComposeAssembler::resolve_service_params(&db_decl, &mariadb);
    assert_eq!(
        db_params.get("database"),
        Some(&toml::Value::String("primary".to_string()))
    );
    let pg_params = ComposeAssembler::resolve_service_params(&pg_decl, &postgres);
    assert_eq!(
        pg_params.get("databases"),
        Some(&toml::Value::Array(vec![toml::Value::String(
            "custom_pg".to_string()
        )]))
    );

    fragments.insert("db".to_string(), (db_decl, mariadb));
    fragments.insert("pg".to_string(), (pg_decl, postgres));
    fragments.insert("app".to_string(), (php_decl, php_fpm));
    let resolved_params = HashMap::from([
        ("db".to_string(), db_params),
        ("pg".to_string(), pg_params),
        ("app".to_string(), HashMap::new()),
    ]);

    let siblings = ComposeAssembler::build_sibling_map(&fragments, &resolved_params);
    assert_eq!(siblings["mariadb"].name, "db");
    assert_eq!(siblings["postgres"].name, "pg");
    assert_eq!(siblings["php-fpm"].name, "app");

    let assembler = ComposeAssembler::new(CatalogResolver::new(None));
    let assembled = assembler
        .assemble(
            &[
                ServiceDeclaration {
                    shm_size: None,
                    name: "php".to_string(),
                    catalog: "baseline/php-fpm".to_string(),
                    params: HashMap::new(),
                    variant: None,
                    config: None,
                },
                ServiceDeclaration {
                    shm_size: None,
                    name: "db".to_string(),
                    catalog: "baseline/mariadb".to_string(),
                    params: HashMap::from([(
                        "databases".to_string(),
                        toml::Value::Array(vec![toml::Value::String("app_db".to_string())]),
                    )]),
                    variant: None,
                    config: None,
                },
                ServiceDeclaration {
                    shm_size: None,
                    name: "web".to_string(),
                    catalog: "baseline/nginx".to_string(),
                    params: HashMap::new(),
                    variant: Some("default".to_string()),
                    config: None,
                },
            ],
            "test",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .unwrap();
    assert!(
        assembled.config_files["web.conf"].contains("php:9000"),
        "qualified php-fpm sibling must resolve in nginx config:\n{}",
        assembled.config_files["web.conf"]
    );
    assert!(
        assembled.compose_yaml.contains("MYSQL_DATABASE: app_db"),
        "qualified mariadb params must normalize primary database:\n{}",
        assembled.compose_yaml
    );
    assert!(
        assembled.compose_yaml.contains("depends_on:") && assembled.compose_yaml.contains("db:"),
        "qualified mariadb sibling must resolve in php-fpm depends_on:\n{}",
        assembled.compose_yaml
    );
}

#[test]
fn directory_backed_non_conf_variant_preserves_stem_and_extension_selectors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let custom_dir = dir.path().join("db");
    let configs_dir = custom_dir.join("configs");
    std::fs::create_dir_all(&configs_dir).expect("create configs dir");
    std::fs::write(
        custom_dir.join("service.toml"),
        "[service]\nname = \"db\"\ndescription = \"Custom DB\"\n",
    )
    .expect("write service.toml");
    std::fs::write(
        custom_dir.join("compose.fragment.yml"),
        "services:\n  {{ service_name }}:\n    image: mariadb:10.11\n",
    )
    .expect("write compose.fragment.yml");
    std::fs::write(configs_dir.join("my.cnf"), "[mysqld]\nport = 3306\n").expect("write my.cnf");
    std::fs::write(configs_dir.join("custom.ini"), "setting = true\n").expect("write custom.ini");

    for selector in ["my", "my.cnf"] {
        let assembler = ComposeAssembler::new(CatalogResolver::new(Some(dir.path().to_path_buf())));
        let assembled = assembler
            .assemble(
                &[ServiceDeclaration {
                    shm_size: None,
                    name: "db".to_string(),
                    catalog: "project/db".to_string(),
                    params: HashMap::new(),
                    variant: Some(selector.to_string()),
                    config: None,
                }],
                "test",
                ".",
                ".effigy-catalog",
                1000,
                1000,
            )
            .unwrap_or_else(|err| panic!("selector `{selector}` must assemble: {err}"));
        assert_eq!(
            assembled.config_files.get("db.conf").map(String::as_str),
            Some("[mysqld]\nport = 3306"),
            "selector `{selector}` rendered wrong config"
        );
    }

    let assembler = ComposeAssembler::new(CatalogResolver::new(Some(dir.path().to_path_buf())));
    let assembled = assembler
        .assemble(
            &[ServiceDeclaration {
                shm_size: None,
                name: "db".to_string(),
                catalog: "project/db".to_string(),
                params: HashMap::new(),
                variant: Some("custom".to_string()),
                config: None,
            }],
            "test",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .expect("legacy stem selector `custom` for `custom.ini` must assemble");
    assert_eq!(
        assembled.config_files.get("db.conf").map(String::as_str),
        Some("setting = true")
    );

    // Adding a second `my.*` file makes the bare stem `my` ambiguous and must
    // fail closed with VariantNotFound rather than guessing.
    std::fs::write(configs_dir.join("my.ini"), "[mysqld]\nport = 3307\n").expect("write my.ini");
    let assembler = ComposeAssembler::new(CatalogResolver::new(Some(dir.path().to_path_buf())));
    let err = assembler
        .assemble(
            &[ServiceDeclaration {
                shm_size: None,
                name: "db".to_string(),
                catalog: "project/db".to_string(),
                params: HashMap::new(),
                variant: Some("my".to_string()),
                config: None,
            }],
            "test",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .expect_err("ambiguous stem selector `my` must fail");
    assert!(matches!(err, CatalogError::VariantNotFound { .. }), "{err}");
}

#[test]
fn dotted_conf_filenames_do_not_alias_default_or_prefix_selectors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let custom_dir = dir.path().join("db");
    let configs_dir = custom_dir.join("configs");
    std::fs::create_dir_all(&configs_dir).expect("create configs dir");
    std::fs::write(
        custom_dir.join("service.toml"),
        "[service]\nname = \"db\"\ndescription = \"Custom DB\"\n",
    )
    .expect("write service.toml");
    std::fs::write(
        custom_dir.join("compose.fragment.yml"),
        "services:\n  {{ service_name }}:\n    image: mariadb:10.11\n",
    )
    .expect("write compose.fragment.yml");
    std::fs::write(configs_dir.join("default.staging.conf"), "staging = true\n")
        .expect("write default.staging.conf");
    std::fs::write(configs_dir.join("production.v1.conf"), "prod_v1 = true\n")
        .expect("write production.v1.conf");

    let assembler = ComposeAssembler::new(CatalogResolver::new(Some(dir.path().to_path_buf())));

    // With no variant selected, `default.staging.conf` must NOT silently render
    // as the default configuration.
    let no_variant = assembler
        .assemble(
            &[ServiceDeclaration {
                shm_size: None,
                name: "db".to_string(),
                catalog: "project/db".to_string(),
                params: HashMap::new(),
                variant: None,
                config: None,
            }],
            "test",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .expect("assemble without variant");
    assert!(
        !no_variant.config_files.contains_key("db.conf"),
        "default.staging.conf must not render as implicit default: {:?}",
        no_variant.config_files
    );

    // Explicit `default.staging` and `production.v1` must still resolve.
    let staging = assembler
        .assemble(
            &[ServiceDeclaration {
                shm_size: None,
                name: "db".to_string(),
                catalog: "project/db".to_string(),
                params: HashMap::new(),
                variant: Some("default.staging".to_string()),
                config: None,
            }],
            "test",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .expect("explicit `default.staging` must resolve");
    assert_eq!(
        staging.config_files.get("db.conf").map(String::as_str),
        Some("staging = true")
    );

    let prod_v1 = assembler
        .assemble(
            &[ServiceDeclaration {
                shm_size: None,
                name: "db".to_string(),
                catalog: "project/db".to_string(),
                params: HashMap::new(),
                variant: Some("production.v1".to_string()),
                config: None,
            }],
            "test",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .expect("explicit `production.v1` must resolve");
    assert_eq!(
        prod_v1.config_files.get("db.conf").map(String::as_str),
        Some("prod_v1 = true")
    );

    // Selecting `production` must fail rather than aliasing `production.v1.conf`.
    let prod_err = assembler
        .assemble(
            &[ServiceDeclaration {
                shm_size: None,
                name: "db".to_string(),
                catalog: "project/db".to_string(),
                params: HashMap::new(),
                variant: Some("production".to_string()),
                config: None,
            }],
            "test",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .expect_err("`production` must not alias `production.v1.conf`");
    assert!(
        matches!(prod_err, CatalogError::VariantNotFound { .. }),
        "{prod_err}"
    );
}
