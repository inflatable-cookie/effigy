use effigy_catalog::assembly::ComposeAssembler;

use super::{bundled_resolver, svc, validate_compose_structure, validate_service};

// --- workspace-rust-bun fragment ──────────────────────────────────────

#[test]
fn resolve_workspace_rust_bun_fragment() {
    let resolver = bundled_resolver();
    let fragment = resolver.resolve("workspace-rust-bun").unwrap();

    assert_eq!(fragment.name, "workspace-rust-bun");
    assert_eq!(fragment.schema.service.name, "workspace-rust-bun");
    assert!(fragment.dockerfile.is_some(), "should ship a Dockerfile");
    assert!(!fragment.compose_template.is_empty());
    assert!(fragment.schema.capabilities.exec_target);
    assert_eq!(
        fragment.schema.capabilities.shell.as_deref(),
        Some("/bin/bash")
    );

    // Generic cargo caches should be declared as persistent named volumes.
    let cargo_registry = fragment
        .schema
        .volumes
        .get("cargo-registry")
        .expect("cargo-registry volume declared");
    assert_eq!(cargo_registry.mount, "/usr/local/cargo/registry");
    assert!(cargo_registry.persist);
    let cargo_git = fragment
        .schema
        .volumes
        .get("cargo-git")
        .expect("cargo-git volume declared");
    assert_eq!(cargo_git.mount, "/usr/local/cargo/git");
    assert!(cargo_git.persist);

    // Dockerfile should carry the rust+bun install shape.
    let dockerfile = fragment.dockerfile.as_deref().unwrap();
    assert!(
        dockerfile.contains("FROM rust:${RUST_VERSION}-trixie"),
        "Dockerfile should build on the pinned Rust base image over Debian Trixie for Git >= 2.47"
    );
    assert!(
        !dockerfile.contains("-bookworm"),
        "Dockerfile must not stay on Bookworm, whose Git 2.39 exits 128 on offline filtered-clone object inspection"
    );
    assert!(
        !dockerfile.contains("https://bun.sh/install"),
        "Dockerfile should not pipe the unpinned bun installer script into bash"
    );
    assert!(
        dockerfile.contains("bun-v${BUN_VERSION}")
            && dockerfile.contains("SHASUMS256.txt")
            && dockerfile.contains("sha256sum --check"),
        "Dockerfile should install a pinned bun release with SHA256 verification"
    );
    assert!(
        dockerfile.contains("useradd --uid \"${WORKSPACE_UID}\""),
        "Dockerfile should create a non-root `dev` user aligned with host UID/GID"
    );
    assert!(
        dockerfile.contains("rustup component add clippy"),
        "Dockerfile should install Clippy so consumer validate tasks need no extra rustup step"
    );
    assert!(
        dockerfile.contains("ARG BROWSER_RUNTIME=none"),
        "Dockerfile should default BROWSER_RUNTIME to none"
    );
    assert!(
        dockerfile.contains("unsupported BROWSER_RUNTIME=")
            && dockerfile.contains("expected none or chromium"),
        "Dockerfile should fail unknown BROWSER_RUNTIME values with a named error"
    );
    assert!(
        dockerfile.contains("libnss3")
            && dockerfile.contains("libasound2t64")
            && dockerfile.contains("libatk-bridge2.0-0t64")
            && dockerfile.contains("libatk1.0-0t64")
            && dockerfile.contains("libatspi2.0-0t64")
            && dockerfile.contains("libcups2t64")
            && dockerfile.contains("libglib2.0-0t64")
            && dockerfile.contains("fonts-liberation"),
        "chromium branch should install Trixie Chromium shared libraries and a basic font set"
    );
    let lowered = dockerfile.to_ascii_lowercase();
    assert!(
        !lowered.contains("playwright")
            && !lowered.contains("npx")
            && !dockerfile.contains("nodejs")
            && !dockerfile.contains("chromium-browser"),
        "Dockerfile should not bake Playwright, Node, npx, or a browser package"
    );
}

#[test]
fn workspace_rust_bun_assembles_with_defaults() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![svc("workspace", "workspace-rust-bun", "", None, None)];

    let result = assembler
        .assemble(&services, "example-dev", ".", ".effigy-catalog", 1000, 1000)
        .unwrap();

    let doc = validate_compose_structure(&result.compose_yaml);
    let workspace = validate_service(&doc, "workspace");

    // Build block with pinned arg values for UID/GID.
    let build = workspace.get("build").expect("build block");
    let args = build.get("args").expect("build args");
    assert_eq!(args.get("WORKSPACE_UID").unwrap().as_str().unwrap(), "1000");
    assert_eq!(args.get("WORKSPACE_GID").unwrap().as_str().unwrap(), "1000");
    assert_eq!(args.get("RUST_VERSION").unwrap().as_str().unwrap(), "1.91");
    assert_eq!(
        args.get("BUN_VERSION").unwrap().as_str().unwrap(),
        "1.3.14",
        "bun should default to a pinned version"
    );
    assert_eq!(
        args.get("BROWSER_RUNTIME").unwrap().as_str().unwrap(),
        "none",
        "browser_runtime should default off so ordinary workspaces stay toolchain-only"
    );

    // sleep infinity command (long-running shell target, not a real service).
    let command = workspace.get("command").expect("command");
    let command_debug = format!("{command:?}");
    assert!(
        command_debug.contains("sleep") && command_debug.contains("infinity"),
        "command should be sleep infinity, got: {command_debug}"
    );

    // Default working_dir is workspace_mount itself.
    assert_eq!(
        workspace.get("working_dir").unwrap().as_str().unwrap(),
        "/workspace-root"
    );

    // Healthcheck proves toolchain availability.
    let health = workspace.get("healthcheck").expect("healthcheck");
    let test = format!("{:?}", health.get("test").unwrap());
    assert!(
        test.contains("cargo") && test.contains("bun"),
        "healthcheck should verify cargo and bun are present, got: {test}"
    );

    // No ports published by default.
    assert!(
        workspace.get("ports").is_none(),
        "no host ports should be published when host_ports param is empty"
    );

    // Cargo caches declared as named volumes.
    let vol_names: Vec<&str> = result.volumes.iter().map(|v| v.name.as_str()).collect();
    assert!(vol_names.contains(&"example-dev-workspace-cargo-registry"));
    assert!(vol_names.contains(&"example-dev-workspace-cargo-git"));

    // Dockerfile carried alongside assembly output.
    assert!(result.dockerfiles.contains_key("workspace"));
}

#[test]
fn workspace_rust_bun_publishes_host_ports_when_requested() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![svc(
        "workspace",
        "workspace-rust-bun",
        r#"
host_ports = ["41001:41001", "41002:41002", "41003:41003"]
working_subdir = "workspace-app-reference"
"#,
        None,
        None,
    )];

    let result = assembler
        .assemble(
            &services,
            "workspace-dev",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .unwrap();

    let doc = validate_compose_structure(&result.compose_yaml);
    let workspace = validate_service(&doc, "workspace");

    let ports = workspace
        .get("ports")
        .expect("host_ports should materialise in compose")
        .as_sequence()
        .expect("ports should be a sequence");
    let port_strings: Vec<&str> = ports.iter().filter_map(|p| p.as_str()).collect();
    assert_eq!(
        port_strings,
        vec!["41001:41001", "41002:41002", "41003:41003"]
    );

    // working_subdir shapes the compose working_dir.
    assert_eq!(
        workspace.get("working_dir").unwrap().as_str().unwrap(),
        "/workspace-root/workspace-app-reference"
    );
}

#[test]
fn workspace_rust_bun_passes_chromium_browser_runtime_build_arg() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![svc(
        "workspace",
        "workspace-rust-bun",
        r#"browser_runtime = "chromium""#,
        None,
        None,
    )];

    let result = assembler
        .assemble(&services, "example-dev", ".", ".effigy-catalog", 1000, 1000)
        .unwrap();

    let doc = validate_compose_structure(&result.compose_yaml);
    let workspace = validate_service(&doc, "workspace");
    let args = workspace
        .get("build")
        .expect("build block")
        .get("args")
        .expect("build args");
    assert_eq!(
        args.get("BROWSER_RUNTIME").unwrap().as_str().unwrap(),
        "chromium"
    );

    let dockerfile = result
        .dockerfiles
        .get("workspace")
        .expect("workspace Dockerfile");
    assert!(
        dockerfile.contains("case \"${BROWSER_RUNTIME}\" in"),
        "opt-in should still use the bounded Dockerfile branch, not a per-project override"
    );
}

#[test]
fn workspace_rust_bun_forwards_unknown_browser_runtime_to_build() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![svc(
        "workspace",
        "workspace-rust-bun",
        r#"browser_runtime = "chrome""#,
        None,
        None,
    )];

    let result = assembler
        .assemble(&services, "example-dev", ".", ".effigy-catalog", 1000, 1000)
        .unwrap();

    let doc = validate_compose_structure(&result.compose_yaml);
    let workspace = validate_service(&doc, "workspace");
    let args = workspace
        .get("build")
        .expect("build block")
        .get("args")
        .expect("build args");
    assert_eq!(
        args.get("BROWSER_RUNTIME").unwrap().as_str().unwrap(),
        "chrome",
        "typos must reach the image build so the Dockerfile named error fires"
    );
}

#[test]
fn workspace_rust_bun_emits_named_volumes_for_subproject_dirs() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![svc(
        "workspace",
        "workspace-rust-bun",
        r#"
working_subdir = "workspace-app-reference"
isolated_dirs = ["acme-api/target", "acme-client/node_modules", "acme-ui/node_modules"]
"#,
        None,
        None,
    )];

    let result = assembler
        .assemble(
            &services,
            "workspace-app-reference-dev",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .unwrap();

    let doc = validate_compose_structure(&result.compose_yaml);
    let workspace = validate_service(&doc, "workspace");

    let volumes = workspace
        .get("volumes")
        .expect("workspace volumes")
        .as_sequence()
        .expect("volumes sequence");
    let volume_strings: Vec<&str> = volumes.iter().filter_map(|v| v.as_str()).collect();

    assert!(
        volume_strings.contains(
            &"workspace-app-reference-dev-workspace-workspace-root-workspace-app-reference-acme-api-target:/workspace-root/workspace-app-reference/acme-api/target"
        ),
        "expected isolated target volume mount; got {volume_strings:?}"
    );
    assert!(
        volume_strings.contains(
            &"workspace-app-reference-dev-workspace-workspace-root-workspace-app-reference-acme-client-node-modules:/workspace-root/workspace-app-reference/acme-client/node_modules"
        ),
        "expected isolated node_modules volume mount; got {volume_strings:?}"
    );
    assert!(
        volume_strings.contains(
            &"workspace-app-reference-dev-workspace-workspace-root-workspace-app-reference-acme-ui-node-modules:/workspace-root/workspace-app-reference/acme-ui/node_modules"
        ),
        "expected isolated node_modules volume mount; got {volume_strings:?}"
    );

    // Top-level named volumes should include the isolated-dir ones, so
    // compose actually creates persistent volumes rather than anonymous ones.
    let vol_names: Vec<&str> = result.volumes.iter().map(|v| v.name.as_str()).collect();
    assert!(vol_names.contains(&"workspace-app-reference-dev-workspace-cargo-registry"));
    assert!(vol_names.contains(&"workspace-app-reference-dev-workspace-cargo-git"));
    assert!(vol_names.contains(
        &"workspace-app-reference-dev-workspace-workspace-root-workspace-app-reference-acme-api-target"
    ));
    assert!(vol_names.contains(&"workspace-app-reference-dev-workspace-workspace-root-workspace-app-reference-acme-client-node-modules"));
    assert!(vol_names.contains(
        &"workspace-app-reference-dev-workspace-workspace-root-workspace-app-reference-acme-ui-node-modules"
    ));
}

#[test]
fn workspace_app_style_stack_assembles_with_bundled_fragments_only() {
    // This is the proof against workspace-app-reference: the exact service shape
    // that repo's `infra/dev/docker-compose.yml` + `workspace.Dockerfile`
    // carry today can be expressed with only bundled catalog fragments.
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    let services = vec![
        svc(
            "workspace",
            "workspace-rust-bun",
            r#"
working_subdir = "workspace-app-reference"
host_ports = ["41001:41001", "41002:41002", "41003:41003"]
"#,
            None,
            None,
        ),
        svc(
            "postgres",
            "postgres",
            r#"
database = "acme"
password = "postgres"
"#,
            None,
            None,
        ),
        svc("dbgate", "dbgate", r#"database = "acme""#, None, None),
        svc("mailpit", "mailpit", "", None, None),
        svc("silo", "silo", "", None, None),
    ];

    let result = assembler
        .assemble(
            &services,
            "workspace-app-reference-dev",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .unwrap();
    let doc = validate_compose_structure(&result.compose_yaml);

    for name in &["workspace", "postgres", "dbgate", "mailpit", "silo"] {
        validate_service(&doc, name);
    }

    // workspace must publish the repo-owned dev server ports.
    let workspace = validate_service(&doc, "workspace");
    let workspace_ports: Vec<&str> = workspace
        .get("ports")
        .unwrap()
        .as_sequence()
        .unwrap()
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert!(workspace_ports.contains(&"41001:41001"));
    assert!(workspace_ports.contains(&"41002:41002"));
    assert!(workspace_ports.contains(&"41003:41003"));

    // postgres comes up with the workspace app DB name and pinned password.
    let postgres = validate_service(&doc, "postgres");
    let pg_env = postgres.get("environment").unwrap();
    assert_eq!(pg_env.get("POSTGRES_DB").unwrap().as_str().unwrap(), "acme");
    assert_eq!(
        pg_env.get("POSTGRES_PASSWORD").unwrap().as_str().unwrap(),
        "postgres"
    );
    // dbgate inherits the bundled postgres database + password through the
    // fragment's services-map lookup.
    let dbgate = validate_service(&doc, "dbgate");
    let dbgate_env = dbgate
        .get("environment")
        .expect("dbgate service declares environment block");
    assert_eq!(
        dbgate_env.get("SERVER_pg").unwrap().as_str().unwrap(),
        "postgres"
    );
    assert_eq!(
        dbgate_env.get("DATABASE_pg").unwrap().as_str().unwrap(),
        "acme"
    );
    assert_eq!(
        dbgate_env.get("PASSWORD_pg").unwrap().as_str().unwrap(),
        "postgres"
    );

    // Named volumes expected: cargo-registry, cargo-git, Postgres data, silo
    // data, and dbgate settings. Mailpit has no persistent volume.
    let vol_names: std::collections::BTreeSet<&str> =
        result.volumes.iter().map(|v| v.name.as_str()).collect();
    for expected in &[
        "workspace-app-reference-dev-workspace-cargo-registry",
        "workspace-app-reference-dev-workspace-cargo-git",
        "workspace-app-reference-dev-postgres-data",
        "workspace-app-reference-dev-silo-data",
        "workspace-app-reference-dev-dbgate-data",
    ] {
        assert!(
            vol_names.contains(expected),
            "missing expected volume `{expected}`; got {vol_names:?}"
        );
    }

    // Dockerfile for the workspace service must be carried through to the
    // assembly output so the runtime can write it next to the compose file.
    assert!(result.dockerfiles.contains_key("workspace"));
    let dockerfile = &result.dockerfiles["workspace"];
    assert!(dockerfile.contains("FROM rust:"));
    assert!(
        !dockerfile.contains("bun.sh/install"),
        "Dockerfile should not pipe the unpinned bun installer script into bash"
    );
    assert!(
        dockerfile.contains("bun-v${BUN_VERSION}") && dockerfile.contains("SHASUMS256.txt"),
        "Dockerfile should install a pinned bun release with SHA256 verification"
    );
}

// --- End-to-end: full pipeline write to disk and validate ─────────────

/// Assemble a realistic PHP stack and verify its complete in-memory inputs.
#[test]
fn end_to_end_php_stack_assembles_every_service_asset() {
    let resolver = bundled_resolver();
    let assembler = ComposeAssembler::new(resolver);

    // Simulate a real PHP client project with the full service stack.
    let services = vec![
        svc(
            "app",
            "php-fpm",
            r#"
version = "8.3"
extensions = ["pdo_mysql", "gd", "redis", "memcached", "intl", "exif", "zip", "bcmath"]
document_root = "."
node_version = "20"
isolated_dirs = ["vendor", "node_modules"]
"#,
            None,
            None,
        ),
        svc(
            "web",
            "nginx",
            r#"
document_root = "."
rewrite_all_to = "/vendor/genesis.php"
asset_fallback = ""
error_page_404 = "/vendor/genesis.php"
"#,
            None,
            None,
        ),
        svc(
            "db",
            "mariadb",
            r#"
version = "10.11"
database = "client_app"
databases = ["clientdb", "clientdb_test"]
password = "localdev"
"#,
            None,
            None,
        ),
        svc("cache", "redis", "", None, None),
        svc("sessions", "memcached", r#"memory = 128"#, None, None),
    ];

    // 1. Assemble.
    let assembly = assembler
        .assemble(
            &services,
            "client-project",
            ".",
            ".effigy-catalog",
            1000,
            1000,
        )
        .unwrap();

    let compose_content = &assembly.compose_yaml;
    let doc = validate_compose_structure(compose_content);

    // 2. Validate each service exists and has expected properties.
    let app = validate_service(&doc, "app");
    assert!(app.get("build").is_some(), "app missing 'build'");
    assert!(app.get("volumes").is_some(), "app missing 'volumes'");
    assert!(
        app.get("working_dir").is_some(),
        "app missing 'working_dir'"
    );
    assert!(
        app.get("environment").is_some(),
        "app missing 'environment'"
    );
    let app_volumes = app.get("volumes").unwrap().as_sequence().unwrap();
    let app_volume_strings: Vec<&str> = app_volumes
        .iter()
        .filter_map(|value| value.as_str())
        .collect();
    assert!(
        app_volume_strings.contains(&".:/var/www/html"),
        "php app should mount the repo at the workspace working dir"
    );

    // PHP extensions should be in the build args.
    let build_args = app.get("build").unwrap().get("args").unwrap();
    let ext_val = build_args.get("EXTENSIONS").unwrap().as_str().unwrap();
    assert!(
        ext_val.contains("pdo_mysql gd redis"),
        "extensions should keep the requested order: {ext_val}"
    );
    for ext in &[
        "pdo_mysql",
        "gd",
        "redis",
        "memcached",
        "intl",
        "exif",
        "zip",
        "bcmath",
    ] {
        assert!(
            ext_val.contains(ext),
            "extensions should include {ext}: {ext_val}"
        );
    }

    // Node.js build arg should be present.
    let node_val = build_args.get("NODE_VERSION").unwrap().as_str().unwrap();
    assert_eq!(node_val, "20");

    // PHP should depend on mariadb (via depends_on).
    assert!(
        app.get("depends_on").is_some(),
        "app should have depends_on for mariadb"
    );
    let depends = app.get("depends_on").unwrap();
    assert!(
        depends.get("db").is_some(),
        "app should depend on 'db' service"
    );

    let web = validate_service(&doc, "web");
    assert!(web.get("image").is_some(), "web missing 'image'");
    assert!(web.get("ports").is_some(), "web missing 'ports'");
    let web_volumes = web.get("volumes").unwrap().as_sequence().unwrap();
    let web_volume_strings: Vec<&str> = web_volumes
        .iter()
        .filter_map(|value| value.as_str())
        .collect();
    assert!(
        web_volume_strings.contains(&".:/var/www/html:ro"),
        "nginx should mount the repo read-only at the workspace working dir"
    );
    assert!(
        web_volume_strings
            .contains(&"client-project-app-var-www-html-vendor:/var/www/html/vendor:ro"),
        "nginx should mirror the php app vendor volume read-only: {web_volume_strings:?}"
    );
    assert!(
        web_volume_strings.contains(
            &"client-project-app-var-www-html-node-modules:/var/www/html/node_modules:ro"
        ),
        "nginx should mirror the php app node_modules volume read-only: {web_volume_strings:?}"
    );

    let db = validate_service(&doc, "db");
    assert!(db.get("image").is_some(), "db missing 'image'");
    let db_image = db.get("image").unwrap().as_str().unwrap();
    assert!(db_image.contains("mariadb"), "db image should be mariadb");
    assert!(
        db_image.contains("10.11"),
        "db image should use version 10.11"
    );
    let db_env = db.get("environment").unwrap();
    assert_eq!(
        db_env.get("MYSQL_DATABASE").unwrap().as_str().unwrap(),
        "client_app"
    );
    assert_eq!(
        db_env.get("MYSQL_ROOT_PASSWORD").unwrap().as_str().unwrap(),
        "localdev"
    );
    let db_volumes = db.get("volumes").unwrap().as_sequence().unwrap();
    let db_volume_strings: Vec<&str> = db_volumes
        .iter()
        .filter_map(|value| value.as_str())
        .collect();
    assert!(
        db_volume_strings
            .contains(&"./.effigy/runtime/compose/db.conf:/docker-entrypoint-initdb.d/10-extra-databases.sql:ro"),
        "mariadb should mount an init script for extra databases: {db_volume_strings:?}"
    );
    assert!(
        db.get("healthcheck").is_some(),
        "MariaDB should have a healthcheck"
    );

    let cache = validate_service(&doc, "cache");
    let cache_image = cache.get("image").unwrap().as_str().unwrap();
    assert!(cache_image.contains("redis"));

    let sessions = validate_service(&doc, "sessions");
    let sessions_cmd = sessions.get("command").unwrap();
    // Memcached command should include the memory flag.
    let cmd_str = format!("{sessions_cmd:?}");
    assert!(cmd_str.contains("128"), "memcached should use 128MB memory");

    // The PHP service keeps its Composer paths and secret runtime tmpfs.
    assert!(
        compose_content.contains("COMPOSER_HOME: /home/dev/.config/composer"),
        "missing composer home environment:\n{compose_content}"
    );
    assert!(
        compose_content.contains("COMPOSER_CACHE_DIR: /home/dev/.cache/composer"),
        "missing composer cache environment:\n{compose_content}"
    );
    assert!(
        compose_content.contains("tmpfs:") && compose_content.contains("- /run/effigy/secrets"),
        "missing php secret tmpfs mount:\n{compose_content}"
    );

    // 3. Validate persistent database and cache storage uses named volumes so
    // each image owns filesystem permissions inside the runtime.
    assert!(
        compose_content.contains("client-project-db-data:/var/lib/mysql"),
        "should have a named mariadb data volume:\n{compose_content}"
    );
    assert!(
        compose_content.contains("client-project-cache-data:/data"),
        "should have a named Redis data volume:\n{compose_content}"
    );
    let volumes = doc
        .get("volumes")
        .and_then(|value| value.as_mapping())
        .expect("volumes");
    assert!(
        volumes
            .keys()
            .any(|k| { k.as_str().map(|s| s.contains("db-data")).unwrap_or(false) }),
        "mariadb should emit a named data volume"
    );

    // 4. Verify all 5 services are present.
    for name in &["app", "web", "db", "cache", "sessions"] {
        validate_service(&doc, name);
    }

    // 5. Verify Dockerfile was written.
    assert!(
        assembly.dockerfiles.contains_key("app"),
        "should have Dockerfile for php-fpm"
    );
    let dockerfile_content = &assembly.dockerfiles["app"];
    assert!(
        dockerfile_content.contains("PHP_VERSION"),
        "Dockerfile should reference PHP_VERSION"
    );
    assert!(
        dockerfile_content.contains("install-php-extensions"),
        "Dockerfile should use install-php-extensions"
    );
    assert!(
        dockerfile_content.contains("COPY --from=mlocati/php-extension-installer:latest"),
        "Dockerfile should copy install-php-extensions from the published installer image"
    );
    assert!(
        !dockerfile_content.contains(
            "https://github.com/mlocati/docker-php-extension-installer/releases/latest/download/install-php-extensions"
        ),
        "Dockerfile should not depend on the live GitHub release download URL at build time"
    );
    assert!(
        dockerfile_content.contains("composer"),
        "Dockerfile should install Composer"
    );
    assert!(
        dockerfile_content.contains("NODE_VERSION"),
        "Dockerfile should support Node.js"
    );
    assert!(
        dockerfile_content.contains("user = dev"),
        "Dockerfile should run php-fpm workers as dev"
    );
    assert!(
        dockerfile_content.contains("id -gn dev"),
        "Dockerfile should derive the php-fpm group from the dev user's primary group"
    );
    assert!(
        dockerfile_content.contains("opcache.enable = 1"),
        "Dockerfile should explicitly enable opcache for php-fpm:\n{dockerfile_content}"
    );
    assert!(
        dockerfile_content.contains("realpath_cache_size = 4096K"),
        "Dockerfile should explicitly tune PHP realpath cache for php-fpm:\n{dockerfile_content}"
    );
    assert!(
        dockerfile_content.contains("short_open_tag = Off"),
        "Dockerfile should explicitly disable short_open_tag for php-fpm:\n{dockerfile_content}"
    );
    assert!(
        dockerfile_content.contains("opcache.revalidate_freq = 1"),
        "Dockerfile should explicitly tune opcache revalidation for dev:\n{dockerfile_content}"
    );

    // 6. Verify nginx and mariadb config files were written.
    assert!(
        assembly.config_files.contains_key("web.conf"),
        "should have nginx config"
    );
    let config_content = &assembly.config_files["web.conf"];
    assert!(
        config_content.contains("fastcgi_pass"),
        "nginx config should have fastcgi_pass"
    );
    assert!(
        config_content.contains("rewrite .* /vendor/genesis.php last;"),
        "nginx config should rewrite through vendor/genesis.php"
    );
    assert!(
        config_content.contains("gzip on"),
        "nginx config should enable gzip"
    );
    assert!(
        assembly.config_files.contains_key("db.conf"),
        "should have mariadb init config"
    );
    assert!(
        assembly.config_files["db.conf"].contains("clientdb"),
        "mariadb init config should create the configured database"
    );
    assert!(
        assembly.config_files["db.conf"].contains("clientdb_test"),
        "mariadb init config should create the extra database"
    );

    // 7. Validate volume metadata.
    assert_eq!(assembly.volumes.len(), 5);
    assert!(assembly
        .volumes
        .iter()
        .any(|volume| volume.name == "client-project-db-data" && volume.persist));
    assert!(assembly
        .volumes
        .iter()
        .any(|volume| volume.name == "client-project-cache-data" && volume.persist));
    assert!(assembly
        .volumes
        .iter()
        .any(|volume| volume.name == "client-project-app-pnpm-store" && !volume.persist));
    assert!(assembly
        .volumes
        .iter()
        .any(|volume| volume.name == "client-project-app-var-www-html-vendor" && !volume.persist));
    assert!(assembly.volumes.iter().any(|volume| volume.name
        == "client-project-app-var-www-html-node-modules"
        && !volume.persist));
}
