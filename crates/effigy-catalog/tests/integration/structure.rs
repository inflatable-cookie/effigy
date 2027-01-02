use effigy_catalog::assembly::ComposeAssembler;
use effigy_catalog::fragment::{CatalogResolver, FragmentSource};

use super::{bundled_resolver, svc, validate_compose_structure, validate_service};

// --- Batch 5: Override precedence and inspection ---

#[test]
fn project_local_override_takes_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let local_catalog = dir.path().join("catalog");

    // Create a project-local redis override with a custom compose fragment.
    let redis_dir = local_catalog.join("redis");
    std::fs::create_dir_all(&redis_dir).unwrap();
    std::fs::write(
        redis_dir.join("service.toml"),
        r#"
[service]
name = "redis"
description = "Custom Redis override"

[params.version]
type = "string"
default = "7"
"#,
    )
    .unwrap();
    std::fs::write(
        redis_dir.join("compose.fragment.yml"),
        r#"services:
  {{ service_name }}:
    image: custom-redis:{{ version }}
"#,
    )
    .unwrap();

    let resolver = CatalogResolver::new(Some(local_catalog));

    // Redis should resolve from project-local.
    let fragment = resolver.resolve("redis").unwrap();
    assert!(matches!(fragment.source, FragmentSource::Project(_)));
    assert!(fragment.compose_template.contains("custom-redis"));

    // MariaDB should still resolve from bundled.
    let mariadb = resolver.resolve("mariadb").unwrap();
    assert_eq!(mariadb.source, FragmentSource::Baseline);
}

#[test]
fn list_shows_overrides_at_correct_layer() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("local");

    // Create a project-local custom service. A directory only counts as a
    // fragment once it holds a `service.toml`, so write a minimal manifest.
    let custom_dir = local.join("my-custom-service");
    std::fs::create_dir_all(&custom_dir).unwrap();
    std::fs::write(
        custom_dir.join("service.toml"),
        "[service]\nname = \"my-custom-service\"\ndescription = \"Custom service\"\n",
    )
    .unwrap();

    let resolver = CatalogResolver::new(Some(local.clone()));
    let list = resolver.list();

    // Should include both bundled fragments and the custom one.
    let names: Vec<&str> = list.iter().map(|f| f.name.as_str()).collect();
    assert!(names.contains(&"php-fpm"));
    assert!(names.contains(&"my-custom-service"));

    // Custom service should show as project-local.
    let custom = list.iter().find(|f| f.name == "my-custom-service").unwrap();
    assert!(matches!(custom.source, FragmentSource::Project(_)));
}

#[test]
fn extract_bundled_fragment_to_disk() {
    let dir = tempfile::tempdir().unwrap();
    let resolver = bundled_resolver();

    let extracted_path = resolver.extract("php-fpm", dir.path()).unwrap();

    assert!(extracted_path.join("service.toml").exists());
    assert!(extracted_path.join("compose.fragment.yml").exists());
    assert!(extracted_path.join("Dockerfile").exists());

    // Verify the extracted service.toml is valid.
    let content = std::fs::read_to_string(extracted_path.join("service.toml")).unwrap();
    assert!(content.contains("php-fpm"));
}

#[test]
fn extract_fragment_with_configs() {
    let dir = tempfile::tempdir().unwrap();
    let resolver = bundled_resolver();

    let extracted_path = resolver.extract("nginx", dir.path()).unwrap();

    assert!(extracted_path.join("service.toml").exists());
    assert!(extracted_path.join("compose.fragment.yml").exists());
    assert!(extracted_path.join("configs/default.conf").exists());
    assert!(extracted_path.join("configs/laravel.conf").exists());
}

#[test]
fn extract_nonexistent_fragment_fails() {
    let dir = tempfile::tempdir().unwrap();
    let resolver = bundled_resolver();

    let result = resolver.extract("nonexistent", dir.path());
    assert!(result.is_err());
}

// --- Batch 6: End-to-end compose output and eject ---

#[test]
fn php_with_both_mariadb_and_redis_produces_valid_depends_on() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![
        svc("app", "php-fpm", "", None, None),
        svc("db", "mariadb", "", None, None),
        svc("cache", "redis", "", None, None),
    ];

    let result = assembler
        .assemble(&services, "test", ".", ".effigy-catalog", 1000, 1000)
        .unwrap();
    let doc = validate_compose_structure(&result.compose_yaml);
    let app = validate_service(&doc, "app");

    // Should have a single depends_on with both db and cache.
    let depends = app.get("depends_on").unwrap();
    assert!(depends.get("db").is_some(), "app should depend on db");
    assert!(depends.get("cache").is_some(), "app should depend on cache");
}

#[test]
fn rust_postgres_stack_assembles_correctly() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![
        svc(
            "db",
            "postgres",
            r#"
version = "16"
databases = ["myapp", "myapp_test"]
"#,
            None,
            None,
        ),
        svc("cache", "redis", "", None, None),
    ];

    let result = assembler
        .assemble(&services, "rust-svc", ".", ".effigy-catalog", 1000, 1000)
        .unwrap();
    let doc = validate_compose_structure(&result.compose_yaml);

    let db = validate_service(&doc, "db");
    let db_image = db.get("image").unwrap().as_str().unwrap();
    assert!(db_image.contains("postgres:16"));

    let db_env = db.get("environment").unwrap();
    assert_eq!(
        db_env.get("POSTGRES_DB").unwrap().as_str().unwrap(),
        "myapp"
    );
    let db_volumes = db.get("volumes").unwrap().as_sequence().unwrap();
    let db_volume_strings: Vec<&str> = db_volumes
        .iter()
        .filter_map(|value| value.as_str())
        .collect();
    assert!(
        db_volume_strings
            .contains(&"./.effigy/runtime/compose/db.conf:/docker-entrypoint-initdb.d/10-extra-databases.sql:ro"),
        "postgres should mount an init script for extra databases: {db_volume_strings:?}"
    );
    assert!(
        result.config_files.contains_key("db.conf"),
        "should have postgres init config"
    );
    assert!(
        result.config_files["db.conf"].contains("myapp_test"),
        "postgres init config should create the extra database"
    );

    assert!(
        result
            .compose_yaml
            .contains("rust-svc-db-data:/var/lib/postgresql/data"),
        "missing named Postgres data volume:\n{}",
        result.compose_yaml
    );
    assert_eq!(result.volumes.len(), 2);
    assert!(result
        .volumes
        .iter()
        .any(|volume| volume.name == "rust-svc-db-data" && volume.persist));
}

#[test]
fn duplicate_service_names_rejected() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![
        svc("db", "mariadb", "", None, None),
        svc("db", "postgres", "", None, None),
    ];

    let result = assembler.assemble(&services, "test", ".", ".effigy-catalog", 1000, 1000);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        effigy_catalog::CatalogError::DuplicateServiceName { .. }
    ));
}

#[test]
fn empty_services_rejected() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let result = assembler.assemble(&[], "test", ".", ".effigy-catalog", 1000, 1000);
    assert!(result.is_err());
    assert!(matches!(
        result.unwrap_err(),
        effigy_catalog::CatalogError::EmptyServiceList
    ));
}

#[test]
fn single_redis_service_assembles_with_persistent_data_volume() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![svc("cache", "redis", "", None, None)];

    let result = assembler
        .assemble(&services, "minimal", ".", ".effigy-catalog", 1000, 1000)
        .unwrap();
    let doc = validate_compose_structure(&result.compose_yaml);

    validate_service(&doc, "cache");
    assert_eq!(result.volumes.len(), 1);
    assert_eq!(result.volumes[0].name, "minimal-cache-data");
    assert!(result.volumes[0].persist);
    assert!(doc.get("volumes").is_some());
}
