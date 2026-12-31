use super::*;
use std::os::unix::fs::PermissionsExt;

fn fixture() -> (effigy_test_support::Fixture, PathBuf, PathBuf) {
    let (fixture, checkout, home) = fixture_before_migration();
    // Fixtures predate the v0.16 `compose_file` retirement: migrate once here,
    // so a test's own byte snapshot is stable across its policy loads.
    crate::tests::migrate_declared_compose_files(&checkout);
    (fixture, checkout, home)
}

/// The same fixture with the Compose body the test needs, migrated after the
/// body is written.
fn fixture_with_compose(compose: &str) -> (effigy_test_support::Fixture, PathBuf, PathBuf) {
    let (fixture, checkout, home) = fixture_before_migration();
    std::fs::write(checkout.join("compose.yml"), compose).unwrap();
    crate::tests::migrate_declared_compose_files(&checkout);
    (fixture, checkout, home)
}

fn fixture_before_migration() -> (effigy_test_support::Fixture, PathBuf, PathBuf) {
    let fixture = effigy_test_support::Fixture::new("effigy-render-").unwrap();
    let checkout = fixture.path().join("checkout");
    let home = fixture.path().join("home/.effigy");
    std::fs::create_dir_all(&checkout).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        checkout.join("effigy.toml"),
        r#"
[containers]
default="one"
[containers.one]
compose_file="compose.yml"
primary_service="app"
[containers.two]
compose_file="compose.yml"
primary_service="app"
"#,
    )
    .unwrap();
    std::fs::write(
        checkout.join("compose.yml"),
        "services:\n  app:\n    image: example:one\n",
    )
    .unwrap();
    (fixture, checkout, home)
}
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if path.is_dir() {
            files.insert(path.clone(), vec![]);
            files.extend(snapshot(&path));
        } else {
            files.insert(path.clone(), std::fs::read(path).unwrap());
        }
    }
    files
}
#[test]
fn resolution_is_a_pure_complete_closure_and_prepare_seals_it() {
    let (fixture, checkout, home) = fixture();
    crate::with_test_effigy_home(&home, || {
        let before = snapshot(fixture.path());
        let observed = crate::tests::fixture_policy(&checkout, None).unwrap();
        assert!(!observed.compose_files[0].exists());
        let display = observed.compose_file_display();
        assert_eq!(
            display,
            ".effigy/runtime/compose/one.generated.compose.yml, .effigy/runtime/dns/one.compose.override.yml"
        );
        assert!(observed
            .read_compose(&observed.compose_files[0])
            .unwrap()
            .contains("example:one"));
        assert_eq!(snapshot(fixture.path()), before);
        let prepared = prepare_resolved(&observed).unwrap();
        verify(&prepared).unwrap();
        assert_eq!(prepared.compose_file_display(), display);
        // An unchanged generation hands Compose the same arguments every time,
        // so a re-up of a running stack recreates nothing (effigy#362).
        let up = crate::compose::compose_up_args(&prepared);
        assert_eq!(up, crate::compose::compose_up_args(&observed));
        assert!(
            !up.iter().any(|argument| argument
                .to_str()
                .is_some_and(|value| value.contains("EFFIGY_RENDER_ROOT"))),
            "no Compose argument carries an Effigy interpolation value"
        );
        // Published objects are ordinary owner-writable files (effigy#344).
        assert_eq!(
            std::fs::metadata(&prepared.compose_files[0])
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(!checkout.join(".effigy/runtime/compose").exists());
        assert_eq!(
            prepared.render.as_ref().unwrap().closure.digest(),
            observed.render.as_ref().unwrap().closure.digest()
        );
    });
}

#[test]
fn exec_prepares_missing_or_changed_environment_render() {
    let (_fixture, checkout, home) = fixture();
    crate::with_test_effigy_home(&home, || {
        let observed = crate::tests::fixture_policy(&checkout, Some("one")).unwrap();
        assert!(!observed.compose_files[0].exists());
        let first = prepare_for_exec(&observed).unwrap();
        verify(&first).unwrap();

        let manifest = checkout.join("effigy.toml");
        let source = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, source + "\n# changed render input\n").unwrap();
        let next = prepare_for_exec(&first).unwrap();
        assert_ne!(first.compose_files, next.compose_files);
        verify(&next).unwrap();
    });
}

#[test]
fn prepare_for_exec_observed_reports_whether_render_was_reused() {
    let (_fixture, checkout, home) = fixture();
    crate::with_test_effigy_home(&home, || {
        let observed = crate::tests::fixture_policy(&checkout, Some("one")).unwrap();
        let (first, reused) = prepare_for_exec_observed(&observed).unwrap();
        assert!(
            !reused,
            "cold render preparation must publish desired render"
        );
        verify(&first).unwrap();

        let (second, reused) = prepare_for_exec_observed(&observed).unwrap();
        assert!(
            reused,
            "unchanged render must be reused without republishing"
        );
        assert_eq!(
            first.render.as_ref().unwrap().closure.digest(),
            second.render.as_ref().unwrap().closure.digest()
        );

        let manifest = checkout.join("effigy.toml");
        let source = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(&manifest, source + "\n# changed render input\n").unwrap();
        let (next, reused) = prepare_for_exec_observed(&second).unwrap();
        assert!(!reused, "changed render must not report reuse");
        assert_ne!(second.compose_files, next.compose_files);
        verify(&next).unwrap();
    });
}
#[test]
fn repeated_prepare_reuses_an_unchanged_object_generation() {
    let (_fixture, checkout, home) = fixture();
    crate::with_test_effigy_home(&home, || {
        let first = crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap();
        let digest = first.render.as_ref().unwrap().closure.digest().to_owned();
        let path = first.render.as_ref().unwrap().path.clone();
        // `container up` and `container down` both publish the selected
        // environment's render. Unchanged inputs must reuse the one
        // content-addressed generation instead of adding another directory
        // for the guest to cache (effigy#1429).
        for _ in 0..2 {
            let next = crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap();
            let render = next.render.as_ref().unwrap();
            assert_eq!(render.closure.digest(), digest);
            assert_eq!(render.path, path);
        }
        let generations: Vec<_> = std::fs::read_dir(checkout.join(".effigy/state/objects"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            generations.len(),
            1,
            "unchanged renders reuse one generation: {generations:?}"
        );
    });
}
#[test]
fn isolated_checkouts_publish_distinct_object_generations() {
    let (_first_fixture, first_checkout, first_home) = fixture();
    let (_second_fixture, second_checkout, second_home) = fixture();
    let first = crate::with_test_effigy_home(&first_home, || {
        crate::tests::fixture_prepared_policy(&first_checkout, Some("one")).unwrap()
    });
    let second = crate::with_test_effigy_home(&second_home, || {
        crate::tests::fixture_prepared_policy(&second_checkout, Some("one")).unwrap()
    });
    let first_render = first.render.as_ref().unwrap();
    let second_render = second.render.as_ref().unwrap();
    assert_ne!(
        first_render.closure.digest(),
        second_render.closure.digest(),
        "the closure records the checkout root, so isolated checkouts get distinct generations"
    );
    assert_ne!(first_render.path, second_render.path);
    assert!(first_render
        .path
        .starts_with(first_checkout.join(".effigy/state/objects")));
    assert!(second_render
        .path
        .starts_with(second_checkout.join(".effigy/state/objects")));
}
#[test]
fn a_render_generation_matches_across_state_home_paths() {
    let (fixture, checkout, home) = fixture();
    let other_home = fixture.path().join("other-home/.effigy");
    std::fs::create_dir_all(&other_home).unwrap();
    let first = crate::with_test_effigy_home(&home, || {
        crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap()
    });
    let second = crate::with_test_effigy_home(&other_home, || {
        crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap()
    });
    let first_render = first.render.as_ref().unwrap();
    let second_render = second.render.as_ref().unwrap();
    // The render digest never depends on where the state home lives. Q-010
    // moved the published generation into the checkout's own journal, so both
    // renders name the same immutable path instead of one per state home.
    assert_eq!(
        first_render.closure.digest(),
        second_render.closure.digest()
    );
    assert_eq!(first_render.path, second_render.path);
    assert!(
        first_render
            .path
            .starts_with(checkout.join(".effigy/state")),
        "the generation is published in the checkout journal: {}",
        first_render.path.display()
    );
    for bytes in first_render.closure.files().values() {
        let text = String::from_utf8_lossy(bytes);
        assert!(
            !text.contains(&home.display().to_string()),
            "the immutable closure never embeds the state-home path: {text}"
        );
        assert!(
            !text.contains(&other_home.display().to_string()),
            "the immutable closure never embeds the state-home path: {text}"
        );
    }
}

#[test]
fn reset_preserves_sibling_environment_and_immutable_files() {
    let (_fixture, checkout, home) = fixture();
    crate::with_test_effigy_home(&home, || {
        let one = crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap();
        let two = crate::tests::fixture_prepared_policy(&checkout, Some("two")).unwrap();
        let bytes = std::fs::read(&two.compose_files[0]).unwrap();
        reset(&one).unwrap();
        assert!(verify(&one).is_err());
        verify(&two).unwrap();
        assert_eq!(std::fs::read(&two.compose_files[0]).unwrap(), bytes);
        assert!(
            one.compose_files[0].exists(),
            "retention owns physical reclamation"
        );
    });
}
#[test]
fn concurrent_engine_publication_preserves_admitted_readers() {
    let (_fixture, checkout, home) = fixture();
    crate::with_test_effigy_home(&home, || {
        let policy = crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap();
        let expected = std::fs::read(&policy.compose_files[0]).unwrap();
        let writer_root = checkout.clone();
        let writer_home = home.clone();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let writer_barrier = barrier.clone();
        let writer = std::thread::spawn(move || {
            crate::with_test_effigy_home(&writer_home, || {
                writer_barrier.wait();
                for index in 0..12 {
                    let value = format!("services:\n  app:\n    image: example:{index}\n");
                    effigy_catalog::atomic_write::write_atomic(
                        &writer_root.join("compose.yml"),
                        value.as_bytes(),
                    )
                    .unwrap();
                    crate::tests::fixture_prepared_policy(&writer_root, Some("one")).unwrap();
                }
            })
        });
        barrier.wait();
        for _ in 0..200 {
            assert_eq!(std::fs::read(&policy.compose_files[0]).unwrap(), expected);
            let observed = crate::tests::fixture_policy(&checkout, Some("one")).unwrap();
            assert!(observed
                .read_compose(&observed.compose_files[0])
                .unwrap()
                .contains("example:"));
        }
        writer.join().unwrap();
    });
}

#[test]
fn declaration_bytes_are_part_of_the_generation() {
    let (_fixture, checkout, home) = fixture();
    crate::with_test_effigy_home(&home, || {
        let policy = crate::tests::fixture_policy(&checkout, Some("one")).unwrap();
        let manifest = checkout.join("effigy.toml");
        let source =
            std::fs::read_to_string(&manifest).unwrap() + "\n# changed declaration input\n";
        std::fs::write(manifest, source).unwrap();
        let next = crate::tests::fixture_policy(&checkout, Some("one")).unwrap();
        assert_ne!(
            policy.render.unwrap().closure.digest(),
            next.render.unwrap().closure.digest()
        );
    });
}

#[test]
fn internal_path_consumers_resolve_generated_asset_mounts() {
    let (_fixture, checkout, home) = fixture();
    std::fs::write(checkout.join("effigy.toml"), "[containers]\ndefault='web'\n[containers.web]\nprimary_service='web'\n[containers.web.services.app]\ncatalog='php-fpm'\n[containers.web.services.web]\ncatalog='nginx'\nvariant='default'\n").unwrap();
    crate::with_test_effigy_home(&home, || {
        let policy = crate::tests::fixture_policy(&checkout, None).unwrap();
        let render = policy.render.as_ref().unwrap();
        assert!(
            render.closure.files().values().all(|bytes| {
                let text = String::from_utf8_lossy(bytes);
                !text.contains("EFFIGY_RENDER_ROOT") && !text.contains("EFFIGY_RENDER_")
            }),
            "a rendered generation carries no Effigy interpolation value"
        );
        let rendered: serde_yaml::Value =
            serde_yaml::from_str(&policy.read_compose(&policy.compose_files[0]).unwrap()).unwrap();
        let mut inline = Vec::new();
        for service in rendered["services"]
            .as_mapping()
            .expect("services")
            .values()
        {
            let Some(build) = service.get("build").and_then(serde_yaml::Value::as_mapping) else {
                continue;
            };
            assert!(
                !build.contains_key("dockerfile"),
                "Compose resolves a build dockerfile against the context, so the render names its content instead: {build:?}"
            );
            inline.push(
                build["dockerfile_inline"]
                    .as_str()
                    .expect("inline Dockerfile"),
            );
        }
        inline.sort();
        assert!(!inline.is_empty(), "GENERATED_DOCKERFILES_MISSING");
        for dockerfile in &inline {
            assert!(
                dockerfile.contains("FROM "),
                "the generation renders the Dockerfile content itself: {dockerfile}"
            );
        }
        assert!(
            !render
                .closure
                .files()
                .keys()
                .any(|name| name.contains(".effigy-catalog")),
            "the Dockerfile is inlined, so no path copy is published: {:?}",
            render.closure.files().keys().collect::<Vec<_>>()
        );
        let plan = crate::load_workspace_ownership_plan(&policy).unwrap();
        let config = plan
            .targets
            .iter()
            .find(|target| target.path == "/etc/nginx/conf.d/default.conf")
            .expect("actual Compose mount target");
        assert!(
            Path::new(config.source.as_ref().unwrap()).starts_with(&render.path),
            "source: {:?}, generation: {:?}",
            config.source,
            render.path
        );
        assert!(config.read_only);
        let asset = Path::new(config.source.as_ref().unwrap())
            .strip_prefix(&render.path)
            .unwrap();
        assert!(render
            .closure
            .files()
            .contains_key(&asset.to_string_lossy().to_string()));
        assert!(
            !render.path.exists(),
            "reading mount targets does not publish"
        );
    });
}

#[test]
fn prepare_establishes_owned_cache_paths_before_publication() {
    let (fixture, checkout, _) = fixture();
    let real = fixture.path().join("real/home");
    std::fs::create_dir_all(&real).unwrap();
    let alias = fixture.path().join("alias");
    std::os::unix::fs::symlink(real.parent().unwrap(), &alias).unwrap();
    let home = alias.join("home/.effigy");
    std::fs::write(checkout.join("effigy.toml"), "[containers]\ndefault='web'\n[containers.web]\nprimary_service='app'\nworking_dir='/workspace'\n[containers.web.services.app]\ncatalog='php-fpm'\n[systems.dev]\ndefault_workspace='app'\n[systems.dev.workspaces.app]\ncontainer='web'\nmounts=[{shared_cache='composer-cache',target='/home/dev/.cache/composer'}]\n").unwrap();
    crate::with_test_effigy_home(&home, || {
        crate::tests::fixture_policy(&checkout, None).unwrap();
        assert!(!home.join("shared/composer-cache").exists());
        let prepared = crate::tests::fixture_prepared_policy(&checkout, None).unwrap();
        assert!(home.join("shared/composer-cache").exists());
        crate::policy::mounts::prepare_container_mount_sources(&prepared).unwrap();
        crate::policy::render::verify(&prepared).unwrap();
        let fresh = crate::tests::fixture_policy(&checkout, None).unwrap();
        assert_eq!(
            fresh.render.as_ref().unwrap().closure.digest(),
            prepared.render.as_ref().unwrap().closure.digest()
        );
    });
}

/// A rendered health check has to run as written on the backend it names
/// (effigy#324). `nerdctl compose` does not support the `CMD` exec form and
/// joins the argv into one unquoted shell command, so a nerdctl render writes
/// the quoted shell form itself. Docker keeps the exec form it honours.
#[test]
fn a_nerdctl_render_quotes_exec_form_health_checks_and_docker_keeps_them() {
    let (_fixture, checkout, home) = fixture_with_compose(
        "services:\n  app:\n    image: example:one\n    healthcheck:\n      test: [\"CMD\", \"node\", \"-e\", \"process.exit(0)\"]\n  shell:\n    image: example:two\n    healthcheck:\n      test: [\"CMD-SHELL\", \"pg_isready -U postgres\"]\n  off:\n    image: example:three\n    healthcheck:\n      test: [\"NONE\"]\n",
    );
    crate::with_test_effigy_home(&home, || {
        let nerdctl = crate::compose::with_test_compose_backend(
            crate::compose::ComposeBackend::ColimaNerdctl,
            || crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap(),
        );
        let rendered = healthcheck_tests(&nerdctl.read_compose(&nerdctl.compose_files[0]).unwrap());
        assert_eq!(
            rendered["app"],
            ["CMD-SHELL", "'node' '-e' 'process.exit(0)'"],
            "a nerdctl render quotes every exec-form argument"
        );
        assert_eq!(
            rendered["shell"],
            ["CMD-SHELL", "pg_isready -U postgres"],
            "a health check already in shell form is left as written"
        );
        assert_eq!(
            rendered["off"],
            ["NONE"],
            "a disabled health check is left as written"
        );

        let docker = crate::compose::with_test_compose_backend(
            crate::compose::ComposeBackend::Docker,
            || crate::tests::fixture_policy(&checkout, Some("one")).unwrap(),
        );
        let docker_rendered =
            healthcheck_tests(&docker.read_compose(&docker.compose_files[0]).unwrap());
        assert_eq!(
            docker_rendered["app"],
            ["CMD", "node", "-e", "process.exit(0)"],
            "Docker honours the exec form, so its render keeps it"
        );
    });
}

/// A catalog MariaDB renders under an init process on both backends, so the
/// children its periodic health check leaves are reaped instead of becoming
/// zombies under mariadbd (effigy#1130). The health check itself stays exact.
#[test]
fn a_mariadb_render_runs_under_an_init_process_on_both_backends() {
    let (_fixture, checkout, home) = fixture_before_migration();
    std::fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n\n[containers.web]\nprimary_service = \"db\"\n\n[containers.web.services.db]\ncatalog = \"mariadb\"\nversion = \"10.11\"\n",
    )
    .unwrap();
    crate::with_test_effigy_home(&home, || {
        for backend in [
            crate::compose::ComposeBackend::ColimaNerdctl,
            crate::compose::ComposeBackend::Docker,
        ] {
            let policy = crate::compose::with_test_compose_backend(backend, || {
                crate::tests::fixture_prepared_policy(&checkout, Some("web")).unwrap()
            });
            let document: serde_yaml::Value =
                serde_yaml::from_str(&policy.read_compose(&policy.compose_files[0]).unwrap())
                    .unwrap();
            let db = &document["services"]["db"];
            assert_eq!(
                db["init"],
                serde_yaml::Value::Bool(true),
                "{backend:?} renders MariaDB under an init process"
            );
            assert_eq!(
                healthcheck_tests(&policy.read_compose(&policy.compose_files[0]).unwrap())["db"][0],
                if backend == crate::compose::ComposeBackend::ColimaNerdctl {
                    "CMD-SHELL"
                } else {
                    "CMD"
                },
                "{backend:?} keeps the MariaDB health check in its backend's form"
            );
        }
    });
}

/// The render hands Compose a file that names no restart policy at all, so the
/// runtime's restart manager cannot settle a container between Compose's create
/// and start (effigy#383); a policy the stack declares is what Compose reads.
#[test]
fn a_render_names_no_restart_policy_of_its_own() {
    let (_fixture, checkout, home) = fixture_with_compose(
        "services:\n  app:\n    image: example:one\n  db:\n    image: example:two\n    restart: \"no\"\n",
    );
    crate::with_test_effigy_home(&home, || {
        let policy = crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap();
        let merged = merged_compose(&policy);
        assert!(
            merged["services"]["app"].get("restart").is_none(),
            "up applies the policy with the runtime's own update, after it started the stack"
        );
        assert_eq!(
            merged["services"]["db"]["restart"],
            serde_yaml::Value::String("no".into()),
            "a declared policy is the stack's own and stays byte for byte"
        );
        for file in &policy.compose_files {
            assert!(
                !policy
                    .read_compose(file)
                    .unwrap()
                    .contains("unless-stopped"),
                "{} must name no restart policy of Effigy's",
                file.display()
            );
        }
    });
}

/// The Compose model Compose itself reads: every `-f` file merged in order,
/// mappings merged key by key and every other value replaced by the later
/// file.
fn merged_compose(policy: &EffectiveContainerPolicy) -> serde_yaml::Value {
    let mut merged = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
    for file in &policy.compose_files {
        let document: serde_yaml::Value =
            serde_yaml::from_str(&policy.read_compose(file).unwrap()).unwrap();
        merge(&mut merged, document);
    }
    merged
}

fn merge(into: &mut serde_yaml::Value, from: serde_yaml::Value) {
    match (into, from) {
        (serde_yaml::Value::Mapping(into), serde_yaml::Value::Mapping(from)) => {
            for (key, value) in from {
                match into.get_mut(&key) {
                    Some(existing) => merge(existing, value),
                    None => {
                        into.insert(key, value);
                    }
                }
            }
        }
        (into, from) => *into = from,
    }
}

/// Every relative path a Compose input names resolves where the file was
/// read, not where the generation publishes it (effigy#371).
#[test]
fn a_render_resolves_every_relative_input_path_against_the_checkout() {
    // A project catalog fragment, the shape the migration writes: the Compose
    // input a render reads is a fragment under the project catalog.
    let (fixture, checkout, home) = fixture_before_migration();
    std::fs::create_dir_all(checkout.join("app")).unwrap();
    std::fs::write(checkout.join("app/Dockerfile"), "FROM scratch\n").unwrap();
    std::fs::write(checkout.join("app.env"), "A=1\n").unwrap();
    std::fs::write(checkout.join("bind.txt"), "bind\n").unwrap();
    std::fs::write(checkout.join("secret.txt"), "secret\n").unwrap();
    let fragment = checkout.join("infra/dev/catalog/one-app");
    std::fs::create_dir_all(&fragment).unwrap();
    std::fs::write(
        fragment.join("service.toml"),
        "[service]\nname = \"one-app\"\ndescription = \"fixture fragment\"\n",
    )
    .unwrap();
    std::fs::write(
        fragment.join("compose.fragment.yml"),
        r#"services:
  {{ service_name }}:
    build:
      context: {{ repo_root }}
      dockerfile: Dockerfile
"#,
    )
    .unwrap();
    std::fs::write(
        checkout.join("effigy.toml"),
        r#"
[containers]
default="one"
[containers.one]
primary_service="app"
[containers.one.services.app]
catalog="one-app"
"#,
    )
    .unwrap();
    // A user override is a later `-f` file: its own relative paths resolve
    // against the project directory too, and it inherits the base's build
    // context rather than naming one.
    std::fs::create_dir_all(checkout.join(".effigy/runtime/compose")).unwrap();
    std::fs::write(
        checkout.join(".effigy/runtime/compose/compose.override.yml"),
        r#"services:
  app:
    build:
      additional_contexts:
        - shared=./app
    env_file:
      - path: ./app.env
        required: false
    volumes:
      - type: bind
        source: ./bind.txt
        target: /bind.txt
secrets:
  token:
    file: ./secret.txt
configs:
  settings:
    file: ./app.env
"#,
    )
    .unwrap();
    crate::with_test_effigy_home(&home, || {
        let policy = crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap();
        let document: serde_yaml::Value =
            serde_yaml::from_str(&policy.read_compose(&policy.compose_files[0]).unwrap()).unwrap();
        let service = &document["services"]["app"];
        // The migration rewrites the Compose-relative build context to the
        // checkout it was read in, never to the generation that holds the
        // rendered Compose file.
        let context = service["build"]["context"]
            .as_str()
            .or_else(|| service["build"].as_str())
            .expect("the rendered fragment names the directory its input was read from");
        assert!(
            Path::new(context).is_absolute() && !context.contains(".effigy/state"),
            "the build context names the pre-render project directory, not the generation: {context}"
        );
        assert_eq!(
            Path::new(context),
            checkout,
            "the context is the checkout the Compose input was read from"
        );
        let override_document: serde_yaml::Value =
            serde_yaml::from_str(&policy.read_compose(&policy.compose_files[1]).unwrap()).unwrap();
        assert_eq!(
            override_document["services"]["app"]["build"]["additional_contexts"][0],
            serde_yaml::Value::String(format!(
                "shared={}",
                checkout.join(".effigy/runtime/compose/app").display()
            )),
            "an additional context resolves against the file that names it"
        );
        assert!(
            override_document["services"]["app"]["build"]
                .get("context")
                .is_none(),
            "an overlay never names a build context of its own"
        );
        assert_eq!(
            override_document["services"]["app"]["env_file"][0]["path"],
            serde_yaml::Value::String(
                checkout
                    .join(".effigy/runtime/compose/app.env")
                    .display()
                    .to_string()
            ),
            "a long-syntax env_file entry resolves against the file that names it"
        );
        assert_eq!(
            override_document["services"]["app"]["volumes"][0]["source"],
            serde_yaml::Value::String(
                checkout
                    .join(".effigy/runtime/compose/bind.txt")
                    .display()
                    .to_string()
            ),
            "a long-syntax bind volume resolves against the file that names it"
        );
        assert_eq!(
            override_document["secrets"]["token"]["file"],
            serde_yaml::Value::String(
                checkout
                    .join(".effigy/runtime/compose/secret.txt")
                    .display()
                    .to_string()
            ),
            "a top-level secret file resolves against the file that names it"
        );
        assert_eq!(
            override_document["configs"]["settings"]["file"],
            serde_yaml::Value::String(
                checkout
                    .join(".effigy/runtime/compose/app.env")
                    .display()
                    .to_string()
            ),
            "a top-level config file resolves against the file that names it"
        );
        let _ = fixture;
    });
}

/// Mapping-form `additional_contexts: { src: ../frontend }` resolves against
/// the declaring file, the same as sequence-form `src=../frontend`.
#[test]
fn mapping_and_sequence_additional_contexts_resolve_against_the_checkout() {
    let (fixture, checkout, home) = fixture();
    std::fs::create_dir_all(checkout.join("app")).unwrap();
    std::fs::write(checkout.join("app/Dockerfile"), "FROM scratch\n").unwrap();
    let frontend = checkout.join(".effigy/runtime/frontend");
    std::fs::create_dir_all(&frontend).unwrap();
    std::fs::write(
        checkout.join("compose.yml"),
        r#"services:
  app:
    build:
      context: .
      dockerfile: Dockerfile
"#,
    )
    .unwrap();
    std::fs::create_dir_all(checkout.join(".effigy/runtime/compose")).unwrap();
    std::fs::write(
        checkout.join(".effigy/runtime/compose/compose.override.yml"),
        r#"services:
  mapping:
    build:
      additional_contexts:
        src: ../frontend
        image: docker-image://example/base:latest
        abs: /already/absolute
        from: service:app
  sequence:
    build:
      additional_contexts:
        - src=../frontend
        - image=docker-image://example/base:latest
        - abs=/already/absolute
"#,
    )
    .unwrap();
    crate::with_test_effigy_home(&home, || {
        let policy = crate::tests::fixture_prepared_policy(&checkout, Some("one")).unwrap();
        let override_document: serde_yaml::Value =
            serde_yaml::from_str(&policy.read_compose(&policy.compose_files[1]).unwrap()).unwrap();
        let expected = frontend.canonicalize().unwrap();
        let expected = expected.display().to_string();
        assert!(
            !expected.contains(".effigy/state"),
            "the declaring checkout owns the path, not the generation: {expected}"
        );
        assert_eq!(
            override_document["services"]["mapping"]["build"]["additional_contexts"]["src"],
            serde_yaml::Value::String(expected.clone()),
            "mapping-form additional_contexts resolve against the file that names them"
        );
        assert_eq!(
            override_document["services"]["sequence"]["build"]["additional_contexts"][0],
            serde_yaml::Value::String(format!("src={expected}")),
            "sequence-form additional_contexts resolve against the file that names them"
        );
        assert_eq!(
            override_document["services"]["mapping"]["build"]["additional_contexts"]["image"],
            serde_yaml::Value::String("docker-image://example/base:latest".to_owned()),
            "a remote mapping-form context stays as written"
        );
        assert_eq!(
            override_document["services"]["sequence"]["build"]["additional_contexts"][1],
            serde_yaml::Value::String("image=docker-image://example/base:latest".to_owned()),
            "a remote sequence-form context stays as written"
        );
        assert_eq!(
            override_document["services"]["mapping"]["build"]["additional_contexts"]["abs"],
            serde_yaml::Value::String("/already/absolute".to_owned()),
            "an already-absolute mapping-form context stays as written"
        );
        assert_eq!(
            override_document["services"]["sequence"]["build"]["additional_contexts"][2],
            serde_yaml::Value::String("abs=/already/absolute".to_owned()),
            "an already-absolute sequence-form context stays as written"
        );
        assert_eq!(
            override_document["services"]["mapping"]["build"]["additional_contexts"]["from"],
            serde_yaml::Value::String("service:app".to_owned()),
            "a mapping-form service: named context stays as written"
        );
        let _ = fixture;
    });
}

/// The `healthcheck.test` of each service in a rendered Compose document, as
/// the words Compose sees.
fn healthcheck_tests(document: &str) -> BTreeMap<String, Vec<String>> {
    let document: serde_yaml::Value = serde_yaml::from_str(document).unwrap();
    document["services"]
        .as_mapping()
        .unwrap()
        .iter()
        .filter_map(|(name, service)| {
            let test = service.get("healthcheck")?.get("test")?;
            Some((
                name.as_str().unwrap().to_owned(),
                match test {
                    serde_yaml::Value::Sequence(words) => words
                        .iter()
                        .map(|word| word.as_str().unwrap().to_owned())
                        .collect(),
                    serde_yaml::Value::String(command) => vec!["CMD-SHELL".into(), command.clone()],
                    other => panic!("unexpected healthcheck test: {other:?}"),
                },
            ))
        })
        .collect()
}

/// A catalog service with a `build:` section builds from the Dockerfile the
/// generation holds. Compose resolves `build.dockerfile` against the build
/// context, not the project directory, so the render names the content instead
/// of a path that would point outside the generation (effigy#364).
#[test]
fn a_catalog_build_service_renders_its_dockerfile_content() {
    let (_fixture, checkout, home) = fixture();
    std::fs::write(
        checkout.join("effigy.toml"),
        r#"
[containers]
default = "stack"
[containers.stack]
primary_service = "workspace"
working_dir = "/workspace-root/app"
[containers.stack.services.workspace]
catalog = "workspace-rust-bun"
"#,
    )
    .unwrap();
    crate::with_test_effigy_home(&home, || {
        let policy = crate::tests::fixture_policy(&checkout, None).unwrap();
        let render = policy.render.as_ref().unwrap();
        let rendered: serde_yaml::Value =
            serde_yaml::from_str(&policy.read_compose(&policy.compose_files[0]).unwrap()).unwrap();
        let build = rendered["services"]["workspace"]["build"]
            .as_mapping()
            .expect("the workspace service builds an image");
        assert!(
            !build.contains_key("dockerfile"),
            "a dockerfile path would resolve against the build context, not the generation: {build:?}"
        );
        let inline = build["dockerfile_inline"]
            .as_str()
            .expect("the Dockerfile content is rendered");
        assert!(
            inline.contains(
                "ARG RUST_VERSION=1.91\n# Debian Trixie ships Git 2.47.3, which succeeds on offline missing-object\n"
            ),
            "the rendered content starts with the escaped catalog Dockerfile head: {:?}",
            inline.lines().take(5).collect::<Vec<_>>()
        );
        assert!(
            inline.contains("\nFROM rust:$${RUST_VERSION}-trixie\n"),
            "the rendered content uses the escaped Trixie base image: {:?}",
            inline.lines().take(5).collect::<Vec<_>>()
        );
        assert!(
            inline.trim_end().ends_with("CMD [\"sleep\", \"infinity\"]"),
            "the rendered content keeps the catalog Dockerfile tail"
        );
        assert_eq!(
            inline.lines().count(),
            233,
            "the catalog Dockerfile is inlined whole, not truncated or extended"
        );
        assert!(
            inline.contains("ARG BUN_VERSION"),
            "the rendered content is the catalog Dockerfile: {inline}"
        );
        assert_eq!(
            build["args"][serde_yaml::Value::String("RUST_VERSION".into())].as_str(),
            Some("1.91"),
            "the build arguments are still rendered beside the content"
        );
        assert!(
            !render
                .closure
                .files()
                .keys()
                .any(|name| name.contains(".effigy-catalog")),
            "no Dockerfile path is published: {:?}",
            render.closure.files().keys().collect::<Vec<_>>()
        );
        // The build context stays the checkout, which is where the
        // Dockerfile's own COPY inputs live.
        let context = Path::new(build["context"].as_str().expect("build context"));
        assert_eq!(
            context.canonicalize().unwrap(),
            checkout.canonicalize().unwrap(),
            "the build context is the checkout"
        );
    });
}

/// Compose interpolates every string in the Compose file, `dockerfile_inline`
/// included: the catalog Dockerfile's `WORKDIR ${WORKSPACE_MOUNT}` and its
/// shell `$line` were blanked before BuildKit saw them, and the build failed
/// with `WORKDIR requires exactly one argument` on the Acowtancy stack. Every
/// `$` is doubled, which Compose reads back as one literal dollar (effigy#366).
#[test]
fn a_catalog_dockerfile_keeps_every_dollar_through_compose_interpolation() {
    let (_fixture, checkout, home) = fixture();
    let content = "FROM busybox\nARG APP_DIR=/app\nWORKDIR ${APP_DIR}\nRUN echo \"$line\" >> /tmp/log\nRUN echo \"${bridge_sock}\"\n";
    let catalog = checkout.join("infra/dev/catalog/dollar");
    std::fs::create_dir_all(&catalog).unwrap();
    std::fs::write(
        catalog.join("service.toml"),
        "[service]\nname = \"dollar\"\ndescription = \"a Dockerfile that uses its own dollars\"\n",
    )
    .unwrap();
    std::fs::write(
        catalog.join("compose.fragment.yml"),
        "services:\n  '{{ service_name }}':\n    build:\n      context: '{{ repo_root }}'\n      dockerfile: '{{ catalog_path }}/Dockerfile'\n",
    )
    .unwrap();
    std::fs::write(catalog.join("Dockerfile"), content).unwrap();
    std::fs::write(
        checkout.join("effigy.toml"),
        "[containers]\ndefault = \"stack\"\n[containers.stack]\nprimary_service = \"app\"\n[containers.stack.services.app]\ncatalog = \"dollar\"\n",
    )
    .unwrap();
    crate::with_test_effigy_home(&home, || {
        let policy = crate::tests::fixture_policy(&checkout, None).unwrap();
        let rendered: serde_yaml::Value =
            serde_yaml::from_str(&policy.read_compose(&policy.compose_files[0]).unwrap()).unwrap();
        let inline = rendered["services"]["app"]["build"]["dockerfile_inline"]
            .as_str()
            .expect("the Dockerfile content is rendered inline");
        assert_eq!(
            inline.matches('$').count(),
            2 * content.matches('$').count(),
            "every dollar is escaped: {inline}"
        );
        assert!(
            inline.contains("ARG APP_DIR=/app"),
            "the content is otherwise unchanged: {inline}"
        );
        assert_eq!(
            inline.replace("$$", "$"),
            content,
            "Compose reads the escaped content as the catalog's own bytes: {inline}"
        );
    });
}

#[test]
fn workspace_host_alias_render_is_pure_frozen_idempotent_and_refuses_conflicts() {
    let (fixture, checkout, home) = fixture();
    crate::with_test_effigy_home(&home, || {
        let policy = crate::tests::fixture_policy(&checkout, None).expect("policy");
        let before = snapshot(fixture.path());
        for address in ["host-gateway", "192.0.2.12", "2001:db8::12"] {
            let next = policy
                .with_workspace_host_alias(address)
                .expect("explicit observed plan");
            let render = next.render.as_ref().expect("render");
            assert_ne!(
                render.closure.digest(),
                policy.render.as_ref().expect("original").closure.digest()
            );
            assert!(next
                .compose_files
                .iter()
                .all(|file| file.starts_with(&render.path)));
            let metadata: serde_json::Value =
                serde_json::from_slice(&render.closure.files()["inputs/environment.json"])
                    .expect("frozen Compose inventory");
            let names: Vec<String> = serde_json::from_value(metadata["compose_files"].clone())
                .expect("ordered input list");
            assert_eq!(
                next.compose_files,
                names
                    .iter()
                    .map(|name| render.path.join(name))
                    .collect::<Vec<_>>(),
                "the alias append and the sealed publisher must agree on every argv input"
            );
            let override_path = next.compose_files.last().expect("override");
            let document: serde_yaml::Value =
                serde_yaml::from_str(&next.read_compose(override_path).expect("in-memory closure"))
                    .expect("yaml");
            assert_eq!(
                document["services"]["app"]["extra_hosts"]["effigy-host"].as_str(),
                Some(address)
            );
            assert_eq!(
                next.with_workspace_host_alias(address)
                    .expect("retry")
                    .render
                    .expect("render")
                    .closure
                    .digest(),
                render.closure.digest()
            );
            assert!(next.with_workspace_host_alias("192.0.2.99").is_err());
            assert_eq!(
                snapshot(fixture.path()),
                before,
                "render creates no network, files or host authority"
            );
        }
        for address in ["", "guessed-host", "0.0.0.0", "::", "224.0.0.1"] {
            assert!(policy.with_workspace_host_alias(address).is_err());
        }
    });
}

#[test]
fn frozen_backend_keeps_the_recorded_context_when_the_current_context_changes() {
    let _lock = crate::test_env_lock();
    let (_fixture, checkout, home) = fixture();
    let _context = effigy_test_support::env::ScopedEnv::set("DOCKER_CONTEXT", "remote-A");
    crate::with_test_effigy_home(&home, || {
        crate::compose::with_test_compose_backend(crate::compose::ComposeBackend::Docker, || {
            crate::tests::fixture_prepared_policy(&checkout, None).unwrap();
        });
        std::env::set_var("DOCKER_CONTEXT", "default");
        let policy = crate::tests::fixture_policy(&checkout, None).unwrap();
        let bytes = &policy.render.as_ref().unwrap().closure.files()["inputs/environment.json"];
        let metadata: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        assert_eq!(metadata["backend_context"], "remote-A");
        assert_eq!(metadata["backend_id"], "docker-compose");
    });
}

#[test]
fn field_relocation_golden_keeps_literals_and_first_file_base() {
    let source = r#"services:
  app:
    build: {context: /source/app, dockerfile: Dockerfile,
      dockerfile_inline: COPY /source/config.yaml /config.yaml, args: {LITERAL: /source/config.yaml},
      additional_contexts: {files: /source/config.yaml, remote: 'service:app'}}
    env_file: [{path: /source/config.yaml, required: false}]
    volumes: ['/source/config.yaml:/source/config.yaml:ro',
      {type: bind, source: /source/config.yaml, target: /source/config.yaml}, 'named:/source/config.yaml']
    environment: {FILE: /source/config.yaml, SUBSTRING: prefix/source/config.yaml.backup}
    command: cat /source/config.yaml
    entrypoint: [/source/config.yaml]
    labels: {literal: /source/config.yaml}
    healthcheck: {test: [CMD-SHELL, cat /source/config.yaml]}
configs: {app: {file: /source/config.yaml}}
secrets: {app: {file: /source/config.yaml}}
include: [/source/extra.yml]
"#;
    for first in [Path::new("checkout"), Path::new("checkout/overrides")] {
        let names = BTreeMap::from([
            ("/source/config.yaml", "checkout/generated/config.yaml"),
            ("/source/extra.yml", "checkout/overrides/extra.yml"),
        ]);
        let mut value: serde_yaml::Value = serde_yaml::from_str(source).unwrap();
        crate::workspace::map_compose_paths(&mut value, &mut |path, _| {
            names
                .get(path)
                .map(|name| relative_name(first, Path::new(name)))
        });
        let expected = r#"services:
  app:
    build: {context: /source/app, dockerfile: Dockerfile,
      dockerfile_inline: COPY /source/config.yaml /config.yaml, args: {LITERAL: /source/config.yaml},
      additional_contexts: {files: ./generated/config.yaml, remote: 'service:app'}}
    env_file: [{path: ./generated/config.yaml, required: false}]
    volumes: ['./generated/config.yaml:/source/config.yaml:ro',
      {type: bind, source: ./generated/config.yaml, target: /source/config.yaml}, 'named:/source/config.yaml']
    environment: {FILE: /source/config.yaml, SUBSTRING: prefix/source/config.yaml.backup}
    command: cat /source/config.yaml
    entrypoint: [/source/config.yaml]
    labels: {literal: /source/config.yaml}
    healthcheck: {test: [CMD-SHELL, cat /source/config.yaml]}
configs: {app: {file: ./generated/config.yaml}}
secrets: {app: {file: ./generated/config.yaml}}
include: [./overrides/extra.yml]
"#
        .to_owned();
        let expected = if first.ends_with("overrides") {
            expected
                .replace("./generated/", "../generated/")
                .replace("./overrides/", "./")
        } else {
            expected
        };
        assert_eq!(
            value,
            serde_yaml::from_str::<serde_yaml::Value>(&expected).unwrap(),
            "{first:?}"
        );
    }
}

#[test]
fn shared_render_relocates_path_components_only() {
    let pending = PendingSharedRender {
        project_name: "shared".into(),
        directory: PathBuf::from("/owned/shared"),
        compose_yaml: "services:\n  db:\n    volumes:\n      - /owned/shared/config.sql:/init.sql:ro\n      - /owned/shared-other/config.sql:/other.sql:ro\n    environment:\n      LITERAL: /owned/shared/config.sql\n    command: cat /owned/shared/config.sql\n".into(),
        config_files: Default::default(),
    };
    let original: serde_yaml::Value = serde_yaml::from_str(&pending.compose_yaml).unwrap();
    let old_digest =
        effigy_core::git_source::sha256_hex(serde_yaml::to_string(&original).unwrap().as_bytes());
    let (render, digest, _) =
        finish_shared_render(pending, crate::compose::ComposeBackend::Docker).unwrap();
    let document: serde_yaml::Value =
        serde_yaml::from_slice(&render.files[Path::new("shared.generated.compose.yml")]).unwrap();
    assert_ne!(
        digest, old_digest,
        "corrected bytes must not reuse the old immutable directory"
    );
    let service = &document["services"]["db"];
    assert_eq!(
        service["volumes"][0],
        format!("/owned/shared/{digest}/config.sql:/init.sql:ro")
    );
    assert_eq!(
        service["volumes"][1],
        "/owned/shared-other/config.sql:/other.sql:ro"
    );
    assert_eq!(
        service["environment"]["LITERAL"],
        "/owned/shared/config.sql"
    );
    assert_eq!(service["command"], "cat /owned/shared/config.sql");
}

#[test]
fn generated_yaml_config_is_literal_even_when_it_has_compose_keys() {
    let (_fixture, checkout, home) = fixture();
    crate::with_test_effigy_home(&home, || {
        let config = "services: {app: {build: ./literal, env_file: ./literal}}\n";
        let assembly = effigy_catalog::assembly::AssemblyResult {
            compose_yaml: "services: {app: {volumes: ['./settings.yaml:/settings.yaml:ro']}}\n"
                .into(),
            dockerfiles: Default::default(),
            config_files: std::collections::HashMap::from([(
                "settings.yaml".into(),
                config.into(),
            )]),
            volumes: vec![],
        };
        let mut draft = Draft::default();
        let compose = draft
            .assembly(&checkout, &checkout, "app", &assembly)
            .unwrap();
        let mut policy = crate::policy::model::test_policy(&checkout);
        policy.compose_files = vec![compose];
        draft.finish(&mut policy, "", true).unwrap();
        let render = policy.render.unwrap();
        assert_eq!(
            render.closure.files()["checkout/settings.yaml"],
            config.as_bytes()
        );
        let document: serde_yaml::Value =
            serde_yaml::from_slice(&render.closure.files()["checkout/app.generated.compose.yml"])
                .unwrap();
        assert_eq!(
            document["services"]["app"]["volumes"][0],
            "./settings.yaml:/settings.yaml:ro"
        );
    });
}

/// Restore the process umask when a restricted-publication window ends, even
/// on unwind, so a stuck umask never leaks into another test.
struct RestrictedUmask(nix::libc::mode_t);

impl RestrictedUmask {
    fn set() -> Self {
        // SAFETY: `umask` is always defined on Unix, takes no pointers and
        // returns the previous mask; setting it here is the subject of the
        // test, and the guard restores it.
        Self(unsafe { nix::libc::umask(0o077) })
    }
}

impl Drop for RestrictedUmask {
    fn drop(&mut self) {
        // SAFETY: as above; restoring the mask this guard replaced.
        unsafe {
            nix::libc::umask(self.0);
        }
    }
}

/// Every shared catalog that binds a file into its container publishes a
/// regular, readable file at exactly the path its fragment names, whatever the
/// host umask was when it was written.
///
/// v0.14.1 wrote the render at a different directory from the bind source it
/// rendered, so the runtime created a directory at the missing path and MariaDB
/// exited 1 with `Can't read from a directory 'stdin'`. A `0077` umask leaves
/// `std::fs::write` at `0600` and `create_dir_all` at `0700`, which MariaDB's
/// own non-root user cannot read through either.
#[test]
fn shared_render_binds_regular_readable_files_for_every_shared_catalog() {
    let _lock = crate::test_env_lock();
    crate::tests::with_temp_effigy_home("shared-render-bind-files", |home| {
        let checkout = crate::tests::temp_repo("shared-render-bind-files-checkout");
        std::fs::write(
            checkout.join("effigy.toml"),
            r#"
[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.services.app]
catalog = "php-fpm"
version = "8.3"

[containers.web.services.db]
catalog = "mariadb"
shared = true
version = "10.11"
databases = ["app", "legacy"]

[containers.web.services.pg]
catalog = "postgres"
shared = true

[containers.web.services.cache]
catalog = "redis"
shared = true

[containers.web.services.memo]
catalog = "memcached"
shared = true
"#,
        )
        .expect("write manifest");

        let policy = crate::tests::fixture_policy(&checkout, None).expect("shared policy");
        let renders = &policy.render.as_ref().expect("rendered").shared;
        assert_eq!(renders.len(), 4, "one render per shared service");

        // Publish into a fresh home under the most restrictive ordinary host
        // umask, which is what a container user's readable file must survive.
        {
            let _restricted = RestrictedUmask::set();
            for render in renders {
                publish_shared_render(render).expect("publish shared render");
            }
        }

        for shared in &policy.shared_services {
            assert_eq!(shared.render_digest.len(), 64);
            let render = renders
                .iter()
                .find(|render| {
                    render.directory.file_name().and_then(|name| name.to_str())
                        == Some(shared.render_digest.as_str())
                })
                .expect("the published render names the binding's digest");
            assert!(
                render.directory.starts_with(home.join("shared-services")),
                "a shared render lives at the machine-wide home: {}",
                render.directory.display()
            );
            assert_eq!(
                shared.compose_file,
                render
                    .directory
                    .join(format!("{}.generated.compose.yml", shared.project_name)),
                "the binding names the published compose file"
            );

            let compose = std::fs::read_to_string(&shared.compose_file)
                .expect("the published compose file is readable");
            let document: serde_yaml::Value =
                serde_yaml::from_str(&compose).expect("shared compose is YAML");

            // Every named volume keeps the identity an existing consumer's
            // data was created under (Q-012 volume continuity).
            match document["volumes"].as_mapping() {
                Some(volumes) => {
                    for (name, volume) in volumes {
                        assert_eq!(volume["name"], *name, "the volume keeps its full name");
                        assert!(
                            name.as_str().is_some_and(
                                |name| name.starts_with(&format!("{}-", shared.project_name))
                            ),
                            "the volume belongs to the shared project: {name:?}"
                        );
                    }
                }
                None => assert_eq!(
                    shared.catalog, "memcached",
                    "only a catalog with no data volume declares none: {}",
                    shared.catalog
                ),
            }

            let mut bind_sources = Vec::new();
            for (service_name, service) in document["services"]
                .as_mapping()
                .expect("the shared render declares its service")
            {
                let Some(volumes) = service["volumes"].as_sequence() else {
                    continue;
                };
                for mount in volumes.iter().filter_map(serde_yaml::Value::as_str) {
                    let source = mount.split(':').next().expect("a mount has a source");
                    let path = Path::new(source);
                    if !path.is_absolute() {
                        continue;
                    }
                    bind_sources.push((
                        service_name.as_str().unwrap_or("?").to_owned(),
                        source.to_owned(),
                    ));

                    // A missing path makes the runtime create a directory at the
                    // bind source, which is the v0.14.1 failure: the source is
                    // a regular file the render itself wrote.
                    assert!(
                        path.is_file(),
                        "shared service {service_name:?} binds a regular file, not a directory or a missing path: {mount}"
                    );
                    let mode = std::fs::metadata(path)
                        .expect("bind source metadata")
                        .permissions()
                        .mode();
                    assert_eq!(
                        mode & 0o777,
                        0o644,
                        "a non-root container user reads {} whatever the host umask: {mode:o}",
                        path.display()
                    );
                    let mut ancestor = path.parent();
                    while let Some(directory) = ancestor {
                        let mode = std::fs::metadata(directory)
                            .expect("bind source ancestor")
                            .permissions()
                            .mode();
                        assert_eq!(
                            mode & 0o777,
                            0o755,
                            "a container user traverses {}: {mode:o}",
                            directory.display()
                        );
                        if directory == render.directory {
                            break;
                        }
                        ancestor = directory.parent();
                    }
                    let relative = path
                        .strip_prefix(&render.directory)
                        .expect("the bind source is inside the published render");
                    assert_eq!(
                        std::fs::read(path).expect("the bind source reads"),
                        render.files[relative],
                        "the bind source holds the rendered bytes: {mount}"
                    );
                }
            }

            match shared.catalog.as_str() {
                "mariadb" => {
                    assert!(
                        shared.project_name.starts_with("effigy-shared-mariadb-"),
                        "the project keeps its v0.14.1 identity: {}",
                        shared.project_name
                    );
                    assert!(
                        document["services"]["db"]["volumes"]
                            .as_sequence()
                            .expect("the shared service mounts its data volume")
                            .contains(&serde_yaml::Value::String(format!(
                                "{}-db-data:/var/lib/mysql",
                                shared.project_name
                            ))),
                        "the data volume keeps its v0.14.1 name: {compose}"
                    );
                    let init = bind_sources
                        .iter()
                        .find(|(_, source)| source.ends_with("/.effigy/runtime/compose/db.conf"))
                        .map(|(_, source)| std::fs::read_to_string(source).expect("init SQL"))
                        .expect("the fragment binds its init SQL");
                    assert!(
                        init.contains("CREATE DATABASE IF NOT EXISTS `app`"),
                        "{init}"
                    );
                    assert!(
                        init.contains("CREATE DATABASE IF NOT EXISTS `legacy`"),
                        "{init}"
                    );
                }
                "postgres" => {
                    assert!(shared.project_name.starts_with("effigy-shared-postgres-"));
                    assert!(
                        document["services"]["pg"]["volumes"]
                            .as_sequence()
                            .expect("the shared service mounts its data volume")
                            .contains(&serde_yaml::Value::String(format!(
                                "{}-pg-data:/var/lib/postgresql/data",
                                shared.project_name
                            ))),
                        "the data volume keeps its v0.14.1 name: {compose}"
                    );
                    let init = bind_sources
                        .iter()
                        .find(|(_, source)| source.ends_with("/.effigy/runtime/compose/pg.conf"))
                        .map(|(_, source)| std::fs::read_to_string(source).expect("init SQL"))
                        .expect("the fragment binds its init SQL");
                    assert!(init.contains("CREATE DATABASE \"app\""), "{init}");
                }
                catalog => assert!(
                    bind_sources.is_empty(),
                    "`{catalog}` binds no host path, so no render writes one"
                ),
            }
        }
    });
}
