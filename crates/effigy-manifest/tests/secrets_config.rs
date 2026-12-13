use effigy_manifest::{
    ManifestSecretTarget, ManifestSecretsBackend, ManifestSecretsConfig, TaskManifest,
};

#[test]
fn secrets_config_accepts_effigy_vault_backend_and_keys() {
    let secrets = toml::from_str::<ManifestSecretsConfig>(
        r#"
backend = "effigy-vault"

[vault]
path = ".effigy/secrets/local.vault"

[keys.database_url]
required = true
targets = ["tasks", "containers"]
description = "Application database connection URL"

[keys.render_api_key]
targets = ["deploy", "rhai"]
"#,
    )
    .expect("parse secrets config");

    assert_eq!(secrets.backend, Some(ManifestSecretsBackend::EffigyVault));
    let vault = secrets.vault.as_ref().expect("vault config");
    assert_eq!(vault.path.as_deref(), Some(".effigy/secrets/local.vault"));

    let database = secrets.keys.get("database_url").expect("database key");
    assert!(database.required);
    assert_eq!(
        database.targets,
        vec![
            ManifestSecretTarget::Tasks,
            ManifestSecretTarget::Containers
        ]
    );
    assert_eq!(
        database.description.as_deref(),
        Some("Application database connection URL")
    );

    let render = secrets.keys.get("render_api_key").expect("render key");
    assert!(!render.required);
    assert_eq!(
        render.targets,
        vec![ManifestSecretTarget::Deploy, ManifestSecretTarget::Rhai]
    );
}

#[test]
fn secrets_config_accepts_external_backend_placeholder() {
    let secrets = toml::from_str::<ManifestSecretsConfig>(
        r#"
backend = "external"

[external]
adapter = "varlock"

[keys.token]
required = true
targets = ["deploy"]
"#,
    )
    .expect("parse external secrets config");

    assert_eq!(secrets.backend, Some(ManifestSecretsBackend::External));
    assert_eq!(
        secrets
            .external
            .as_ref()
            .and_then(|config| config.adapter.as_deref()),
        Some("varlock")
    );
}

#[test]
fn secrets_config_uses_safe_declaration_defaults() {
    let secrets = toml::from_str::<ManifestSecretsConfig>(
        r#"
[keys.optional_token]
"#,
    )
    .expect("parse minimal secrets config");

    assert_eq!(secrets.backend, None);
    assert!(secrets.vault.is_none());
    let key = secrets.keys.get("optional_token").expect("optional token");
    assert!(!key.required);
    assert!(key.targets.is_empty());
    assert!(key.container_environments.is_none());
    assert!(key.description.is_none());
}

#[test]
fn container_scope_validates_against_composed_environment_names() {
    let root = tempfile::tempdir().expect("temporary manifest root");
    let manifest = root.path().join("effigy.toml");
    std::fs::write(
        root.path().join("containers.toml"),
        "[containers.stack]\nproject_name = 'project'\nprimary_service = 'workspace'\n[containers.test-db]\n",
    )
    .unwrap();
    for (targets, scope, issue) in [
        ("['containers']", "[]", "at least one"),
        ("['containers']", "[' ']", "invalid environment name"),
        ("['containers']", "['../stack']", "invalid environment name"),
        ("['containers']", "['stack*']", "invalid environment name"),
        ("['containers']", "['stack', 'stack']", "more than once"),
        (
            "['containers']",
            "['project']",
            "unknown environment `project`",
        ),
        (
            "['containers']",
            "['workspace']",
            "unknown environment `workspace`",
        ),
        (
            "['tasks']",
            "['stack']",
            "requires `containers` in `targets`",
        ),
        ("[]", "['stack']", "requires `containers` in `targets`"),
        ("['containers']", "[123]", "invalid type"),
        ("['containers']", "'stack'", "invalid type"),
    ] {
        std::fs::write(
            &manifest,
            format!("[manifest]\ninclude = ['containers.toml']\n[secrets.keys.jwt]\ntargets = {targets}\ncontainer_environments = {scope}\n"),
        )
        .unwrap();
        let error = effigy_manifest::load_task_manifest(&manifest)
            .unwrap_err()
            .to_string();
        assert!(error.contains("container_environments"), "{error}");
        assert!(error.contains(issue), "{scope}: {error}");
    }
    std::fs::write(
        &manifest,
        "[manifest]\ninclude = ['containers.toml']\n[secrets.keys.jwt]\ntargets = ['containers', 'tasks']\ncontainer_environments = ['stack', 'test-db']\n",
    )
    .unwrap();
    let loaded = effigy_manifest::load_task_manifest(&manifest).expect("composed valid names");
    let jwt = &loaded.secrets.unwrap().keys["jwt"];
    assert!(jwt.targets_container(Some("stack")));
    assert!(jwt.targets_container(Some("test-db")));
    assert!(!jwt.targets_container(Some("workspace")));
    assert!(!jwt.targets_container(None));
}

#[test]
fn container_scope_survives_templated_bundle_and_consumer_required_override() {
    let root = tempfile::tempdir().expect("temporary manifest root");
    let manifest = root.path().join("effigy.toml");
    let bundle = root.path().join("bundle");
    std::fs::create_dir(&bundle).unwrap();
    std::fs::write(
        bundle.join("bundle.toml"),
        "[bundle]\nname = 'container-scope-test'\ndefaults = 'export.toml'\n[[inputs]]\nname = 'container_name'\ntype = 'string'\ndefault = 'stack'\n",
    )
    .unwrap();
    std::fs::write(
        bundle.join("export.toml"),
        "[containers.{{ inputs.container_name }}]\n[secrets.keys.jwt]\nrequired = false\ntargets = ['containers', 'tasks', 'rhai']\ncontainer_environments = ['{{ inputs.container_name }}']\n",
    )
    .unwrap();
    let source = "[bundle]\nbase = { type = 'path', dir = 'bundle' }\ncontainer_name = 'custom-stack'\n[containers.hybrid]\n[secrets.keys.jwt]\nrequired = true\n";
    std::fs::write(&manifest, source).unwrap();
    let loaded = effigy_manifest::load_task_manifest(&manifest).expect("composed bundle");
    let jwt = &loaded.secrets.unwrap().keys["jwt"];
    assert!(jwt.required);
    assert!(jwt.targets_container(Some("custom-stack")));
    assert!(!jwt.targets_container(Some("hybrid")));
    assert!(jwt.targets.contains(&ManifestSecretTarget::Tasks));

    std::fs::write(
        &manifest,
        format!(
            "[manifest]\nextend = ['secrets.keys.jwt.container_environments']\n{source}container_environments = ['hybrid']\n"
        ),
    )
    .unwrap();
    let error = effigy_manifest::load_task_manifest(&manifest)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("cannot append to `secrets.keys.jwt.container_environments`"),
        "{error}"
    );
}

#[test]
fn secrets_config_rejects_unknown_backend() {
    let error = toml::from_str::<ManifestSecretsConfig>(
        r#"
backend = "key-only"
"#,
    )
    .expect_err("unknown backend should fail");

    assert!(
        error.to_string().contains("unknown variant `key-only`"),
        "{error}"
    );
}

#[test]
fn secrets_config_rejects_unknown_target() {
    let error = toml::from_str::<ManifestSecretsConfig>(
        r#"
[keys.api_key]
targets = ["deploy", "browser"]
"#,
    )
    .expect_err("unknown target should fail");

    assert!(
        error.to_string().contains("unknown variant `browser`"),
        "{error}"
    );
}

#[test]
fn task_manifest_accepts_root_secrets_section() {
    let manifest = toml::from_str::<TaskManifest>(
        r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.database_url]
required = true
targets = ["tasks"]

[tasks.dev]
run = "echo dev"
"#,
    )
    .expect("parse manifest");

    let secrets = manifest.secrets.expect("manifest secrets");
    assert_eq!(secrets.backend, Some(ManifestSecretsBackend::EffigyVault));
    assert_eq!(
        secrets
            .vault
            .as_ref()
            .and_then(|vault| vault.path.as_deref()),
        Some(".effigy/secrets/local.vault")
    );
    assert!(
        secrets
            .keys
            .get("database_url")
            .expect("database key")
            .required
    );
}

#[test]
fn retirement_vault_policy_keys_reject_every_value() {
    let root = tempfile::tempdir().expect("temporary manifest root");
    let manifest = root.path().join("effigy.toml");
    for key in ["identity", "unlock", "external"] {
        for value in ["\"passphrase\"", "false", "{}"] {
            let source = format!("[secrets.vault]\npath = \"local.vault\"\n{key} = {value}\n");
            std::fs::write(&manifest, source).expect("write manifest");
            let error = effigy_manifest::load_task_manifest(&manifest)
                .expect_err("retired key must fail")
                .to_string();
            assert!(error.contains(&manifest.display().to_string()), "{error}");
            assert!(error.contains("retired"), "{error}");
            assert!(error.contains("line 3"), "{error}");
            assert!(
                error.contains("delete this line; it only restated the passphrase default"),
                "{error}"
            );
        }
    }
}

#[test]
fn retirement_vault_policy_keys_name_the_declaring_file_and_line() {
    let root = tempfile::tempdir().expect("temporary manifest root");
    let manifest = root.path().join("effigy.toml");
    let fragment = root.path().join("secrets.toml");
    for key in ["identity", "unlock", "external"] {
        let source = format!("# vault settings\n[secrets.vault]\n{key} = \"passphrase\"\n");
        std::fs::write(&manifest, &source).expect("write root");
        let error = effigy_manifest::load_task_manifest(&manifest)
            .expect_err("retired root")
            .to_string();
        assert!(error.contains(&manifest.display().to_string()), "{error}");
        assert!(error.contains("line 3"), "{error}");
        assert!(
            error.contains("delete this line; it only restated the passphrase default"),
            "{error}"
        );

        std::fs::write(&fragment, source).expect("write fragment");
        std::fs::write(&manifest, "[manifest]\ninclude = [\"secrets.toml\"]\n")
            .expect("write root include");
        let error = effigy_manifest::load_task_manifest(&manifest)
            .expect_err("retired include")
            .to_string();
        assert!(error.contains(&fragment.display().to_string()), "{error}");
        assert!(error.contains("line 3"), "{error}");
        assert!(error.contains("retired"), "{error}");
    }
}

#[test]
fn retirement_vault_policy_keys_reject_dotted_and_inline_declarations() {
    let root = tempfile::tempdir().expect("temporary manifest root");
    let manifest = root.path().join("effigy.toml");
    for source in [
        "secrets.vault.identity = \"ssh-agent\"\n",
        "[secrets]\nvault = { unlock = \"passphrase\" }\n",
        "[secrets.\"vault\"]\n\"external\" = false\n",
    ] {
        std::fs::write(&manifest, source).expect("write manifest");
        let error = effigy_manifest::load_task_manifest(&manifest)
            .expect_err("retired spelling")
            .to_string();
        assert!(error.contains("retired"), "{error}");
        assert!(error.contains("line "), "{error}");
    }
}

#[test]
fn retirement_vault_policy_keys_name_bundle_exports() {
    let root = tempfile::tempdir().expect("temporary bundle root");
    let manifest = root.path().join("effigy.toml");
    let bundle = root.path().join("bundle");
    std::fs::create_dir(&bundle).expect("create bundle directory");
    std::fs::write(
        &manifest,
        "[bundle]\nbase = { type = \"path\", dir = \"bundle\" }\n",
    )
    .expect("write root");
    std::fs::write(
        bundle.join("bundle.toml"),
        "[bundle]\nname = \"vault-retirement\"\ndefaults = \"export.toml\"\n",
    )
    .expect("write descriptor");
    let export = bundle.join("export.toml");
    for key in ["identity", "unlock", "external"] {
        std::fs::write(
            &export,
            format!("[secrets.vault]\n{key} = \"passphrase\"\n"),
        )
        .expect("write export");
        let error = effigy_manifest::load_task_manifest(&manifest)
            .expect_err("retired bundle key")
            .to_string();
        assert!(
            error.contains(&format!("{}:2", export.display())),
            "{error}"
        );
        assert!(error.contains(&format!("[secrets.vault] {key}")), "{error}");
        assert!(error.contains("effigy bundle sync"), "{error}");
        assert!(error.contains("delete the line from its export"), "{error}");
        assert!(!error.contains("TOML parse error"), "{error}");
    }
}

#[test]
fn retirement_vault_policy_keys_name_a_cached_git_bundle_export() {
    let root = tempfile::tempdir().expect("temporary bundle root");
    let manifest = root.path().join("effigy.toml");
    let url = "https://example.invalid/underlay.git";
    std::fs::write(
        &manifest,
        format!("[bundle]\nbase = {{ type = \"git\", url = \"{url}\" }}\n"),
    )
    .expect("write root");
    let cache = root
        .path()
        .join(".effigy/cache/bundles/git")
        .join(effigy_core::git_source::sha256_hex(
            effigy_core::git_source::canonical_git_cache_identity(url).as_bytes(),
        ))
        .join("main");
    std::fs::create_dir_all(&cache).expect("create cached bundle");
    std::fs::write(
        cache.join("bundle.toml"),
        "[bundle]\nname = \"underlay\"\ndefaults = \"export.toml\"\n",
    )
    .expect("write descriptor");
    let export = cache.join("export.toml");
    std::fs::write(&export, "[secrets.vault]\nidentity = \"passphrase\"\n").expect("write export");

    let error = effigy_manifest::load_task_manifest(&manifest)
        .expect_err("retired cached bundle key")
        .to_string();
    assert!(
        error.contains(&format!("{}:2", export.display())),
        "{error}"
    );
    assert!(error.contains("[secrets.vault] identity"), "{error}");
    assert!(error.contains("effigy bundle sync"), "{error}");
    assert!(
        error.contains(&cache.display().to_string()),
        "the cached bundle root is named: {error}"
    );
    assert!(!error.contains("TOML parse error"), "{error}");
}
