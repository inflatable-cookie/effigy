use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::Arc;

use barge::run::{
    LogRef, Platform, RemoteLiveState, RemoteStateProbe, RunOwner, RunPreview, RunStage,
};
use barge_machine::{FetchedOutput, OutputSelector};

use crate::runner::task_engine::EnvOverride;

use super::env::*;
use super::prepare::*;
use super::*;

fn command<'a>(command: &'a str, cwd: &'a Path) -> PlainCommand<'a> {
    PlainCommand {
        remote_command: None,
        command,
        cwd,
        env: Vec::new(),
        capture: true,
        timeout_ms: None,
    }
}

fn linux() -> Option<Option<String>> {
    Some(Some("linux-x86_64".to_owned()))
}

fn git_fixture(dir: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args([
            "-c",
            "protocol.file.allow=always",
            "-c",
            "user.name=effigy-test",
            "-c",
            "user.email=effigy-test@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} in {}", dir.display());
}

/// A plain checkout with an origin, so the Git source is named.
fn plain_checkout(root: &Path) -> PathBuf {
    let app = root.join("app");
    std::fs::create_dir_all(&app).expect("app");
    git_fixture(&app, &["init", "-q"]);
    std::fs::write(app.join("README"), "app\n").expect("app file");
    git_fixture(&app, &["add", "."]);
    git_fixture(&app, &["commit", "-q", "-m", "app"]);
    git_fixture(
        &app,
        &["remote", "add", "origin", "https://example.invalid/app.git"],
    );
    app
}

/// A checkout that tracks `vendor/lib` as a clean, checked-out submodule.
fn checkout_with_submodule(root: &Path) -> PathBuf {
    let lib = root.join("lib");
    std::fs::create_dir_all(&lib).expect("lib");
    git_fixture(&lib, &["init", "-q"]);
    std::fs::write(lib.join("README"), "lib\n").expect("lib file");
    git_fixture(&lib, &["add", "."]);
    git_fixture(&lib, &["commit", "-q", "-m", "lib"]);

    let app = plain_checkout(root);
    git_fixture(
        &app,
        &[
            "submodule",
            "add",
            "-q",
            lib.to_str().expect("utf-8 path"),
            "vendor/lib",
        ],
    );
    git_fixture(&app, &["commit", "-q", "-m", "add submodule"]);
    app
}

/// Placement settled with the suite's own label and an unremarkable checkout.
fn resolve(
    barge: &Barge,
    command: &PlainCommand<'_>,
    request: RunRequest,
    resolution: Resolution,
    remote_error: Option<&str>,
) -> Result<Option<PlainExit>, RunnerError> {
    PlacementContext {
        barge,
        label: "test:integration",
        command,
        request,
        wait: Duration::ZERO,
        resolution,
        note: None,
        remote_error,
        platform: "linux-x86_64".to_owned(),
    }
    .resolve()
}

#[test]
fn remote_task_scope_unifies_rust_oxide_and_other_languages() {
    assert_eq!(remote_platform(linux()), Some("linux-x86_64".to_owned()));
    assert_eq!(remote_platform(Some(None)), None);
    assert_eq!(remote_platform(None), None);
    assert_eq!(remote_platform(Some(Some("local".to_owned()))), None);
    assert_eq!(remote_platform(Some(Some("local+gpu".to_owned()))), None);

    // Rust / Oxide commands, wrapper scripts, and compound chains all use the
    // same placement request path as JS/TS and shell commands.
    let root = Path::new("/repo");
    let owner = || RunOwner::Checkout(root.to_path_buf());
    for text in [
        "bun run test",
        "oxide test",
        "cd web && oxide check",
        "sh scripts/oxide-selector.sh clippy -p effigy-changelog",
        "oxide check && bun test",
    ] {
        let spec = command(text, root);
        let request = placement_request("linux-x86_64", &spec, owner()).expect("request");
        assert_eq!(request.version, RunVersion::V2);
        assert_eq!(
            request.command,
            vec!["sh", "-c", text],
            "unified v2 dispatch keeps command `{text}`"
        );
    }
}

#[test]
fn remote_task_request_sends_the_placement_form_and_never_the_host_path() {
    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    let cwd = root.join("apps/farmyard");
    std::fs::create_dir_all(&cwd).expect("nested catalog");

    let host_command = format!("cd {} && bun test", cwd.display());
    let remote = concat!(
        "EFFIGY_TASK_ROOT=\"$PWD\"\nexport EFFIGY_TASK_ROOT\n",
        "cd \"${EFFIGY_TASK_ROOT}\" && bun test"
    );
    let mut spec = command(&host_command, &cwd);
    spec.remote_command = Some(remote);

    let mut request = placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(root.to_path_buf()),
    )
    .expect("request");
    assert_eq!(request.command, vec!["sh", "-c", remote]);
    let source = GitSource {
        repo: "git@example.com:org/repo.git".to_owned(),
        base: "a".repeat(40),
        tree: "b".repeat(40),
        dirty: false,
    };
    request_source(&mut request, &source, root, &spec).expect("request source");

    let script = request.command.last().expect("remote script");
    assert!(script.ends_with(remote), "{script}");
    assert!(!script.contains(&root.display().to_string()), "{script}");
    // The local form keeps the host path for the local run and its labels.
    assert_eq!(spec.command, host_command);
}

#[test]
fn remote_task_prepare_detects_nested_js_and_rust_targets_from_the_local_command() {
    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    git_fixture(root, &["init", "-q"]);
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).expect("nested target");
    std::fs::write(sub.join("bun.lock"), "").expect("bun.lock");
    std::fs::write(sub.join("Cargo.toml"), "[package]\nname = \"sub\"\n").expect("manifest");
    std::fs::write(sub.join("Cargo.lock"), "").expect("Cargo.lock");

    // Only `sub` holds the lockfile and manifest, and the task starts at the
    // checkout root, so both targets must come from the command's own paths.
    let local = format!(
        "cd {dir} && bun test && cargo test --manifest-path {dir}/Cargo.toml",
        dir = sub.display()
    );
    let remote = concat!(
        "EFFIGY_TASK_ROOT=\"$PWD\"\nexport EFFIGY_TASK_ROOT\n",
        "cd \"${EFFIGY_TASK_ROOT}\"/sub && bun test && ",
        "cargo test --manifest-path \"${EFFIGY_TASK_ROOT}\"/sub/Cargo.toml"
    );
    let mut spec = command(&local, root);
    spec.remote_command = Some(remote);
    let mut request = placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(root.to_path_buf()),
    )
    .expect("request");
    let source = GitSource {
        repo: "git@example.com:org/repo.git".to_owned(),
        base: "a".repeat(40),
        tree: "b".repeat(40),
        dirty: false,
    };
    request_source(&mut request, &source, root, &spec).expect("request source");

    let prepare = request.prepare.as_ref().expect("prepare present");
    let script = prepare.last().expect("prepare script");
    assert!(script.contains("bun install --frozen-lockfile"), "{script}");
    assert!(
        script.contains("cargo fetch --locked --manifest-path"),
        "{script}"
    );
    assert!(script.contains("sub/Cargo.toml"), "{script}");
    assert!(!script.contains(&root.display().to_string()), "{script}");
}

#[test]
fn remote_task_prepare_keeps_commands_chained_after_an_env_wrapper() {
    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).expect("nested target");
    std::fs::write(sub.join("bun.lock"), "").expect("bun.lock");

    // The leading `env … sh -c` is one segment of a longer chain, so the
    // `cd` segment after it is still detected directly on the command text.
    let command = format!(
        "env FOO=1 sh -c 'printf ok' && cd {} && bun test",
        sub.display()
    );
    let prepare = prepare_command(root, root, &command)
        .expect("prepare")
        .expect("nested lockfile is prepared");
    let script = prepare.last().expect("prepare script");
    assert!(script.contains("bun install --frozen-lockfile"), "{script}");
}

#[test]
fn remote_task_prepare_detects_targets_from_unwrapped_single_command_task_with_env() {
    use crate::runner::execute::api::build_execution_preflight;
    use crate::runner::execute::{build_task_command, resolve_task_selection, SelectionResolution};
    use effigy_cli::TaskInvocation;

    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    std::fs::create_dir_all(root.join("sub")).expect("nested target");
    std::fs::write(root.join("sub/bun.lock"), "").expect("bun.lock");
    // A task-level env now travels as structured `PlainCommand.env`, leaving
    // the local command body unwrapped so `prepare` reads `cd {repo}/sub` directly.
    std::fs::write(
        root.join("effigy.toml"),
        "[tasks.check]\nplatform = \"any\"\nrun_in = \"host\"\nrun = \"cd {repo}/sub && bun test\"\nenv = { ROOT = \"{repo}/data\" }\n",
    )
    .expect("manifest");
    let invocation = TaskInvocation {
        options: None,
        name: "check".to_owned(),
        args: Vec::new(),
    };
    let preflight =
        build_execution_preflight(&invocation, root.to_path_buf()).expect("read-only preflight");
    let SelectionResolution::Selected { selection, .. } =
        resolve_task_selection(&invocation, &preflight).expect("select task")
    else {
        panic!("expected selected fixture task");
    };
    let built = build_task_command(&preflight, &selection, &None).expect("task command");
    assert!(!built.command.starts_with("env "), "{}", built.command);
    assert!(built.command.contains("cd "), "{}", built.command);
    assert!(matches!(
        built.env.get("ROOT"),
        Some(EnvOverride::Template { local, raw })
            if local == &format!("{}/data", root.display()) && raw == "{repo}/data"
    ));
    let remote = built.remote_command.as_deref().expect("remote form");

    let mut spec = command(&built.command, root);
    spec.remote_command = Some(remote);
    spec.env = built.env.into_iter().collect();
    let mut request = placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(root.to_path_buf()),
    )
    .expect("request");
    let source = GitSource {
        repo: "git@example.com:org/repo.git".to_owned(),
        base: "a".repeat(40),
        tree: "b".repeat(40),
        dirty: false,
    };
    request_source(&mut request, &source, root, &spec).expect("request source");

    let prepare = request
        .prepare
        .as_ref()
        .expect("nested lockfile is prepared");
    let script = prepare.last().expect("prepare script");
    assert!(script.contains("bun install --frozen-lockfile"), "{script}");
    assert!(script.contains("ROOT="), "{script}");
    assert!(!script.contains(&root.display().to_string()), "{script}");
    let sent = request.command.last().expect("remote script");
    assert!(!sent.contains(&root.display().to_string()), "{sent}");
    assert!(sent.contains("ROOT="), "{sent}");
}

#[test]
fn single_command_task_with_nested_cargo_and_template_env_preserves_local_remote_and_secret_precedence(
) {
    use crate::runner::execute::api::build_execution_preflight;
    use crate::runner::execute::{build_task_command, resolve_task_selection, SelectionResolution};
    use effigy_cli::TaskInvocation;
    use effigy_env::schema_support::{resolve_catalog_env_schema, SchemaSupportConfig};

    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    git_fixture(root, &["init", "-q"]);
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).expect("nested cargo dir");
    std::fs::write(sub.join("Cargo.toml"), "[package]\nname = \"sub\"\n").expect("Cargo.toml");
    std::fs::write(sub.join("Cargo.lock"), "").expect("Cargo.lock");
    std::fs::write(
        root.join(".env.schema"),
        concat!(
            "SCHEMA_PLAIN=from_schema\n",
            "OVERRIDE_PLAIN=from_schema\n",
            "# @sensitive\n",
            "OVERRIDE_SECRET=schema-secret\n",
            "# @sensitive\n",
            "KEEP_SECRET=kept-secret\n",
        ),
    )
    .expect("env schema");
    std::fs::write(
        root.join("effigy.toml"),
        r#"[tasks.check]
platform = "any"
run_in = "host"
run = "cd sub && cargo test"
env = { DATA_DIR = "{repo}/data", OVERRIDE_PLAIN = "from_task", OVERRIDE_SECRET = "{repo}/task-secret-override" }
"#,
    )
    .expect("manifest");

    let schema_opt = resolve_catalog_env_schema(root, SchemaSupportConfig::default(), None)
        .expect("resolve schema");
    let secret_pairs: Vec<(String, String)> = schema_opt
        .as_ref()
        .expect("schema resolved")
        .secret_env()
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.expose().to_owned()))
        .collect();

    let invocation = TaskInvocation {
        options: None,
        name: "check".to_owned(),
        args: Vec::new(),
    };
    let preflight =
        build_execution_preflight(&invocation, root.to_path_buf()).expect("read-only preflight");
    let SelectionResolution::Selected { selection, .. } =
        resolve_task_selection(&invocation, &preflight).expect("select task")
    else {
        panic!("expected selected fixture task");
    };
    let built = build_task_command(&preflight, &selection, &schema_opt).expect("task command");
    assert_eq!(built.command, "cd sub && cargo test");
    assert!(built.remote_command.is_none());

    // Local env expansion uses host path, task plain overrides schema plain,
    // and explicit plain env overrides a secret of the same name.
    let host = root.display().to_string();
    let mut env_map = std::collections::BTreeMap::new();
    for (key, value) in secret_pairs {
        env_map.insert(key, EnvOverride::Secret(value));
    }
    env_map.extend(built.env.clone());

    assert!(matches!(
        env_map.get("DATA_DIR"),
        Some(EnvOverride::Template { local, raw })
            if local == &format!("{host}/data") && raw == "{repo}/data"
    ));
    assert!(matches!(
        env_map.get("SCHEMA_PLAIN"),
        Some(EnvOverride::Plain(val)) if val == "from_schema"
    ));
    assert!(matches!(
        env_map.get("OVERRIDE_PLAIN"),
        Some(EnvOverride::Plain(val)) if val == "from_task"
    ));
    assert!(matches!(
        env_map.get("OVERRIDE_SECRET"),
        Some(EnvOverride::Template { local, raw })
            if local == &format!("{host}/task-secret-override")
                && raw == "{repo}/task-secret-override"
    ));
    assert!(matches!(
        env_map.get("KEEP_SECRET"),
        Some(EnvOverride::Secret(val)) if val == "kept-secret"
    ));

    // Drop the non-overridden secret to test remote placement & lockfile prepare.
    env_map.remove("KEEP_SECRET");
    let mut spec = command(&built.command, root);
    spec.env = env_map.into_iter().collect();

    // `env_places` mode expands `{repo}` remotely with no host path.
    let remote_places = remote_env_for_request(root, &spec, true).expect("remote places");
    assert_eq!(
        remote_places.env.get("DATA_DIR").map(String::as_str),
        Some("${BARGE_WORK_DIR}/data")
    );
    assert_eq!(
        remote_places.env.get("OVERRIDE_SECRET").map(String::as_str),
        Some("${BARGE_WORK_DIR}/task-secret-override")
    );
    assert!(
        remote_places.env.values().all(|v| !v.contains(&host)),
        "{:?}",
        remote_places.env
    );

    // Fallback mode detects `sub/Cargo.toml` directly without `detection_text()`
    // and emits deferred shell preamble without leaking any host path.
    let mut request = placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(root.to_path_buf()),
    )
    .expect("request");
    let source = GitSource {
        repo: "git@example.com:org/repo.git".to_owned(),
        base: "a".repeat(40),
        tree: "b".repeat(40),
        dirty: false,
    };
    request_source(&mut request, &source, root, &spec).expect("request source");

    let prepare = request.prepare.as_ref().expect("cargo prepare");
    let prepare_script = prepare.last().expect("prepare script");
    assert!(
        prepare_script.contains("cargo fetch --locked --manifest-path"),
        "{prepare_script}"
    );
    assert!(
        prepare_script.contains("sub/Cargo.toml"),
        "{prepare_script}"
    );
    assert!(!prepare_script.contains(&host), "{prepare_script}");
    let remote_script = request.command.last().expect("remote script");
    assert!(remote_script.contains("DATA_DIR="), "{remote_script}");
    assert!(
        remote_script.contains("cd sub && cargo test"),
        "{remote_script}"
    );
    assert!(!remote_script.contains(&host), "{remote_script}");

    // A non-overridden secret still triggers the remote secret refusal.
    spec.env.push((
        "KEEP_SECRET".to_owned(),
        EnvOverride::Secret("kept-secret".to_owned()),
    ));
    let err = remote_env_for_request(root, &spec, true).expect_err("unoverridden secret refused");
    assert!(err.to_string().contains("KEEP_SECRET"), "{err}");
}

#[test]
fn remote_task_env_places_keep_defaults_separate_from_explicit_env() {
    let root = Path::new("/repo");
    let mut spec = command("bun test", root);
    spec.env = vec![
        (
            "CARGO_TARGET_DIR".to_owned(),
            EnvOverride::Plain("/custom/target".to_owned()),
        ),
        ("npm_config_cache".to_owned(), EnvOverride::Remove),
        ("COREPACK_HOME".to_owned(), EnvOverride::Remove),
        (
            "OXIDE_PLATFORM".to_owned(),
            EnvOverride::Plain("linux-x86_64".to_owned()),
        ),
        (
            "PATH".to_owned(),
            EnvOverride::Plain("/custom/bin:/usr/bin".to_owned()),
        ),
    ];

    let with_places = remote_env_for_request(root, &spec, true).expect("env plan");
    assert_eq!(
        with_places
            .env_place_defaults
            .get("BUN_INSTALL_CACHE_DIR")
            .map(String::as_str),
        Some("${BARGE_SHARED_CACHE_DIR}/bun")
    );
    assert_eq!(
        with_places
            .env_place_defaults
            .get("pnpm_config_store_dir")
            .map(String::as_str),
        Some("${BARGE_SHARED_CACHE_DIR}/pnpm")
    );
    assert_eq!(
        with_places
            .env_place_defaults
            .get("CARGO_HOME")
            .map(String::as_str),
        Some("${BARGE_SHARED_CACHE_DIR}/cargo")
    );
    assert_eq!(
        with_places.env.get("CARGO_TARGET_DIR").map(String::as_str),
        Some("/custom/target"),
        "explicit task/suite env remains in RunRequest.env"
    );
    assert_eq!(
        with_places
            .env_place_defaults
            .get("CARGO_TARGET_DIR")
            .map(String::as_str),
        Some("${BARGE_CACHE_DIR}/target"),
        "Barge applies defaults with entry-or-insert after the daemon wakes"
    );
    assert!(
        !with_places
            .env_place_defaults
            .contains_key("npm_config_cache")
            && !with_places.env_place_defaults.contains_key("COREPACK_HOME"),
        "explicit EnvOverride::Remove must suppress matching defaults"
    );
    assert!(!with_places.env.contains_key("OXIDE_PLATFORM"));
    assert!(
        !with_places.env.contains_key("PATH"),
        "PATH is reserved by barged and handled in the remote command script"
    );
    assert_eq!(
        with_places.explicit_path,
        ExplicitPath::Set("/custom/bin:/usr/bin".to_owned())
    );

    let without_places = remote_env_for_request(root, &spec, false).expect("fallback env plan");
    assert_eq!(
        without_places.env_place_defaults,
        with_places.env_place_defaults
    );
    assert_eq!(
        without_places
            .env
            .get("CARGO_TARGET_DIR")
            .map(String::as_str),
        Some("/custom/target")
    );
}

#[test]
fn remote_task_v2_requests_place_defaults_for_cold_wake_and_preserves_explicit_env() {
    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    let mut spec = command("vitest run", root);
    spec.env = vec![
        ("CI".to_owned(), EnvOverride::Plain("1".to_owned())),
        (
            "CARGO_HOME".to_owned(),
            EnvOverride::Plain("/custom/cargo".to_owned()),
        ),
    ];
    let mut request = placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(root.to_path_buf()),
    )
    .expect("request");
    let source = GitSource {
        repo: "git@example.com:org/repo.git".to_owned(),
        base: "a".repeat(40),
        tree: "b".repeat(40),
        dirty: false,
    };
    request_source(&mut request, &source, root, &spec).expect("request source");

    assert_eq!(request.env.get("CI").map(String::as_str), Some("1"));
    assert_eq!(request.version, RunVersion::V2);
    assert_eq!(
        request.env_place_defaults,
        CACHE_ENV_DEFAULTS
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect()
    );
    assert_eq!(
        request.env.get("CARGO_HOME").map(String::as_str),
        Some("/custom/cargo"),
        "explicit task environment must take precedence over the Barge defaults"
    );

    let merged =
        request
            .env_place_defaults
            .iter()
            .fold(request.env.clone(), |mut env, (key, value)| {
                env.entry(key.clone()).or_insert_with(|| value.clone());
                env
            });
    assert_eq!(
        merged.get("CARGO_HOME").map(String::as_str),
        Some("/custom/cargo")
    );
}

#[test]
fn remote_task_prepare_receives_explicit_path_and_deferred_project_env() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    git_fixture(root, &["init", "-q"]);
    std::fs::write(root.join("pnpm-lock.yaml"), "").expect("pnpm lock");
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"app\"\n").expect("Cargo.toml");
    std::fs::write(root.join("Cargo.lock"), "").expect("Cargo.lock");

    // Place fake `pnpm` and `cargo` ONLY in a custom bin directory absent
    // from the baseline `/usr/bin:/bin` PATH.
    let custom_bin = tempfile::tempdir().expect("custom bin");
    let log_file = dir.path().join("prepare.log");
    let fake_pnpm = custom_bin.path().join("pnpm");
    std::fs::write(
        &fake_pnpm,
        format!(
            "#!/bin/sh\nprintf 'pnpm:%s\\n' \"$*\" >> '{}'\n",
            log_file.display()
        ),
    )
    .expect("write pnpm");
    std::fs::set_permissions(&fake_pnpm, std::fs::Permissions::from_mode(0o755))
        .expect("chmod pnpm");

    let fake_cargo = custom_bin.path().join("cargo");
    std::fs::write(
        &fake_cargo,
        format!(
            "#!/bin/sh\nprintf 'cargo:%s|CARGO_HOME=%s\\n' \"$*\" \"${{CARGO_HOME-unset}}\" >> '{}'\n",
            log_file.display()
        ),
    )
    .expect("write cargo");
    std::fs::set_permissions(&fake_cargo, std::fs::Permissions::from_mode(0o755))
        .expect("chmod cargo");

    // Simulate a target WITHOUT `env_places`: `PATH` and `CARGO_HOME={project}/.effigy/cargo`
    // must both reach `prepare` as well as `command`.
    let mut spec = command("cargo test && pnpm test", root);
    spec.env = vec![
        (
            "PATH".to_owned(),
            EnvOverride::Plain(format!("{}:/usr/bin:/bin", custom_bin.path().display())),
        ),
        (
            "CARGO_HOME".to_owned(),
            EnvOverride::Plain("{project}/.effigy/${BARGE_SHARED_CACHE_DIR}/cargo-home".to_owned()),
        ),
    ];
    let mut request = placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(root.to_path_buf()),
    )
    .expect("request");
    let source = GitSource {
        repo: "git@example.com:org/repo.git".to_owned(),
        base: "a".repeat(40),
        tree: "b".repeat(40),
        dirty: false,
    };
    request_source(&mut request, &source, root, &spec).expect("request source");

    assert!(!request.env.contains_key("PATH"));
    assert!(!request.env.contains_key("CARGO_HOME"));
    let prepare = request.prepare.as_ref().expect("prepare present");
    let prep_out = std::process::Command::new(&prepare[0])
        .args(&prepare[1..])
        .current_dir(root)
        .env("BARGE_WORK_DIR", root)
        .env("BARGE_CACHE_DIR", "/remote/cache")
        .env("BARGE_SHARED_CACHE_DIR", "/remote/shared-cache")
        .env("PATH", "/usr/bin:/bin")
        .env_remove("CARGO_HOME")
        .output()
        .expect("run prepare");
    assert!(
        prep_out.status.success(),
        "prepare stderr={}",
        String::from_utf8_lossy(&prep_out.stderr)
    );

    let expected = format!(
        "cargo:fetch --locked|CARGO_HOME={}/.effigy/${{BARGE_SHARED_CACHE_DIR}}/cargo-home\npnpm:install --frozen-lockfile\n",
        root.display()
    );
    assert_eq!(std::fs::read_to_string(&log_file).expect("log"), expected);
}

#[test]
fn remote_task_expands_places_for_explicit_env_in_command_and_prepare_after_wake() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    git_fixture(root, &["init", "-q"]);
    std::fs::write(root.join("pnpm-lock.yaml"), "").expect("pnpm lock");
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"app\"\n").expect("Cargo.toml");
    std::fs::write(root.join("Cargo.lock"), "").expect("Cargo.lock");

    let cache = tempfile::tempdir().expect("remote cache");
    let bin_dir = cache.path().join("bin");
    std::fs::create_dir_all(&bin_dir).expect("cache bin");
    let shared_cache = tempfile::tempdir().expect("shared cache");
    let log_file = root.join("run.log");
    for tool in ["cargo", "pnpm"] {
        let path = bin_dir.join(tool);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf '{tool}:%s|CARGO_HOME=%s|ENV_PLACES=%s\\n' \"$*\" \"${{CARGO_HOME-unset}}\" \"${{EFFIGY_INTERNAL_ENV_PLACES-unset}}\" >> '{}'\n",
                log_file.display()
            ),
        )
        .expect("write fake tool");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake tool");
    }

    let mut spec = command("cargo test && pnpm test", root);
    spec.env = vec![
        (
            "PATH".to_owned(),
            EnvOverride::Plain("${BARGE_CACHE_DIR}/bin:/usr/bin:/bin".to_owned()),
        ),
        (
            "CARGO_HOME".to_owned(),
            EnvOverride::Plain("{project}/.effigy/${BARGE_SHARED_CACHE_DIR}/cargo".to_owned()),
        ),
    ];
    let mut request = placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(root.to_path_buf()),
    )
    .expect("request");
    let source = GitSource {
        repo: "git@example.com:org/repo.git".to_owned(),
        base: "a".repeat(40),
        tree: "b".repeat(40),
        dirty: false,
    };
    request_source(&mut request, &source, root, &spec).expect("request source");
    assert_eq!(
        request
            .env_place_defaults
            .get("EFFIGY_INTERNAL_ENV_PLACES")
            .map(String::as_str),
        Some("1")
    );

    let mut remote_env = request.env.clone();
    for (key, value) in &request.env_place_defaults {
        remote_env
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }

    let prepare = request.prepare.as_ref().expect("prepare present");
    let prep_out = std::process::Command::new(&prepare[0])
        .args(&prepare[1..])
        .current_dir(root)
        .envs(&remote_env)
        .env("BARGE_WORK_DIR", root)
        .env("BARGE_CACHE_DIR", cache.path())
        .env("BARGE_SHARED_CACHE_DIR", shared_cache.path())
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("run prepare");
    assert!(
        prep_out.status.success(),
        "prepare stderr={}",
        String::from_utf8_lossy(&prep_out.stderr)
    );

    let command_out = std::process::Command::new(&request.command[0])
        .args(&request.command[1..])
        .current_dir(root)
        .envs(&remote_env)
        .env("BARGE_WORK_DIR", root)
        .env("BARGE_CACHE_DIR", cache.path())
        .env("BARGE_SHARED_CACHE_DIR", shared_cache.path())
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("run command");
    assert!(
        command_out.status.success(),
        "command stderr={}",
        String::from_utf8_lossy(&command_out.stderr)
    );

    let expected_cargo_home = format!(
        "{}/.effigy/{}/cargo",
        root.display(),
        shared_cache.path().display()
    );
    assert_eq!(
        std::fs::read_to_string(&log_file).expect("tool log"),
        format!(
            "cargo:fetch --locked|CARGO_HOME={expected_cargo_home}|ENV_PLACES=unset\
             \npnpm:install --frozen-lockfile|CARGO_HOME={expected_cargo_home}|ENV_PLACES=unset\
             \ncargo:test|CARGO_HOME={expected_cargo_home}|ENV_PLACES=unset\
             \npnpm:test|CARGO_HOME={expected_cargo_home}|ENV_PLACES=unset\n"
        )
    );
}

#[test]
fn remote_task_env_renders_project_placeholders_for_remote_checkout() {
    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    let nested = root.join("packages/web");
    let mut spec = command("vitest run", &nested);
    spec.env = vec![
        (
            "DATA_DIR".to_owned(),
            EnvOverride::Plain("{project}/fixtures".to_owned()),
        ),
        (
            "REPO_DIR".to_owned(),
            EnvOverride::Plain("{repo}/shared".to_owned()),
        ),
        (
            "CUSTOM_CACHE".to_owned(),
            EnvOverride::Plain("${BARGE_CACHE_DIR}/vitest".to_owned()),
        ),
    ];

    let with_places = remote_env_for_request(root, &spec, true).expect("env with env_places");
    assert_eq!(
        with_places.env.get("DATA_DIR").map(String::as_str),
        Some("${BARGE_WORK_DIR}/packages/web/fixtures")
    );
    assert_eq!(
        with_places.env.get("REPO_DIR").map(String::as_str),
        Some("${BARGE_WORK_DIR}/packages/web/shared")
    );
    assert_eq!(
        with_places.env.get("CUSTOM_CACHE").map(String::as_str),
        Some("${BARGE_CACHE_DIR}/vitest")
    );

    let without_places =
        remote_env_for_request(root, &spec, false).expect("env without env_places");
    assert!(!without_places.env.contains_key("DATA_DIR"));
    assert!(!without_places.env.contains_key("REPO_DIR"));
    let script = remote_command_script(
        spec.command,
        Some("packages/web"),
        &without_places.explicit_path,
        &without_places.deferred_shell_env,
    );
    assert!(script.contains("DATA_DIR=\"$PWD\"'/fixtures'"), "{script}");
    assert!(script.contains("REPO_DIR=\"$PWD\"'/shared'"), "{script}");
}

#[test]
fn remote_task_path_prepends_node_modules_after_prepare_and_respects_explicit_override() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    let remote_work = tempfile::tempdir().expect("simulated remote work dir");
    let remote_checkout = remote_work.path().join("checkout");
    let remote_pkg = remote_checkout.join("packages/web");
    std::fs::create_dir_all(&remote_pkg).expect("remote pkg");
    let shared_bin = tempfile::tempdir().expect("custom bin");
    let log_file = remote_work.path().join("invocations.log");

    // Local bare executable created by `prepare` at workspace root and package cwd.
    let install_bins = || {
        for bin_dir in [
            remote_checkout.join("node_modules/.bin"),
            remote_pkg.join("node_modules/.bin"),
        ] {
            std::fs::create_dir_all(&bin_dir).expect("bin dir");
        }
        let root_tool = remote_checkout.join("node_modules/.bin/workspace-tool");
        std::fs::write(
            &root_tool,
            format!(
                "#!/bin/sh\nprintf 'root:%s\\n' \"$*\" >> '{}'\n",
                log_file.display()
            ),
        )
        .expect("write root tool");
        std::fs::set_permissions(&root_tool, std::fs::Permissions::from_mode(0o755))
            .expect("chmod root tool");

        let pkg_vitest = remote_pkg.join("node_modules/.bin/vitest");
        std::fs::write(
            &pkg_vitest,
            format!(
                "#!/bin/sh\nprintf 'pkg:%s\\n' \"$*\" >> '{}'\n",
                log_file.display()
            ),
        )
        .expect("write vitest");
        std::fs::set_permissions(&pkg_vitest, std::fs::Permissions::from_mode(0o755))
            .expect("chmod vitest");

        let custom_vitest = shared_bin.path().join("vitest");
        std::fs::write(
            &custom_vitest,
            format!(
                "#!/bin/sh\nprintf 'custom:%s\\n' \"$*\" >> '{}'\n",
                log_file.display()
            ),
        )
        .expect("write custom vitest");
        std::fs::set_permissions(&custom_vitest, std::fs::Permissions::from_mode(0o755))
            .expect("chmod custom vitest");
    };
    install_bins();

    let source = GitSource {
        repo: "git@example.com:org/repo.git".to_owned(),
        base: "a".repeat(40),
        tree: "b".repeat(40),
        dirty: false,
    };
    let nested = root.join("packages/web");
    std::fs::create_dir_all(&nested).expect("local nested dir");

    // Case 1: Default PATH finds bare local `vitest` (cwd) and hoisted `workspace-tool` (root).
    let default_spec = command("vitest run && workspace-tool --ok", &nested);
    let mut default_req = placement_request(
        "linux-x86_64",
        &default_spec,
        RunOwner::Checkout(root.to_path_buf()),
    )
    .expect("req");
    require(
        &mut default_req,
        &Requirements {
            cwd: relative_cwd(root, &nested).expect("rel"),
            submodules: None,
        },
    )
    .expect("require");
    request_source(&mut default_req, &source, root, &default_spec).expect("source");
    assert!(!default_req.env.contains_key("PATH"));

    let out = std::process::Command::new(&default_req.command[0])
        .args(&default_req.command[1..])
        .current_dir(&remote_pkg)
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("run default script");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&log_file).expect("log"),
        "pkg:run\nroot:--ok\n"
    );

    // Case 2: Explicit PATH override does NOT prepend node_modules/.bin.
    std::fs::write(&log_file, "").expect("truncate");
    let mut override_spec = command("vitest run", &nested);
    override_spec.env = vec![(
        "PATH".to_owned(),
        EnvOverride::Plain(format!("{}:/usr/bin:/bin", shared_bin.path().display())),
    )];
    let mut override_req = placement_request(
        "linux-x86_64",
        &override_spec,
        RunOwner::Checkout(root.to_path_buf()),
    )
    .expect("req");
    require(
        &mut override_req,
        &Requirements {
            cwd: relative_cwd(root, &nested).expect("rel"),
            submodules: None,
        },
    )
    .expect("require");
    request_source(&mut override_req, &source, root, &override_spec).expect("source");
    assert!(
        !override_req.env.contains_key("PATH"),
        "PATH stays out of RunRequest.env"
    );
    let out = std::process::Command::new(&override_req.command[0])
        .args(&override_req.command[1..])
        .current_dir(&remote_pkg)
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("run override script");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&log_file).expect("log"),
        "custom:run\n",
        "explicit PATH override wins over node_modules/.bin"
    );
}

#[test]
fn remote_task_prepare_detects_js_and_rust_lockfiles() {
    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    // Remote prepare reads the uploaded file set from Git, so the checkout is a repo.
    git_fixture(root, &["init", "-q"]);
    assert_eq!(
        prepare_command(root, root, "printf ok").expect("no lockfiles"),
        None
    );

    // Bun lockfile at root.
    std::fs::write(root.join("bun.lock"), "").expect("bun.lock");
    let bun_prep = prepare_command(root, root, "bun test")
        .expect("bun prep")
        .expect("some");
    assert!(bun_prep[2].contains("bun install --frozen-lockfile"));
    assert!(!bun_prep[2].contains("cargo fetch"));
    std::fs::remove_file(root.join("bun.lock")).expect("rm");

    // bun.lockb at root.
    std::fs::write(root.join("bun.lockb"), "").expect("bun.lockb");
    let bunb_prep = prepare_command(root, root, "bun test")
        .expect("bunb prep")
        .expect("some");
    assert!(bunb_prep[2].contains("bun install --frozen-lockfile"));
    std::fs::remove_file(root.join("bun.lockb")).expect("rm");

    // pnpm lockfile at root: uses env pnpm_config_store_dir instead of forcing --store-dir.
    std::fs::write(root.join("pnpm-lock.yaml"), "").expect("pnpm");
    let pnpm_prep = prepare_command(root, root, "pnpm test")
        .expect("pnpm prep")
        .expect("some");
    assert!(pnpm_prep[2].contains("pnpm install --frozen-lockfile"));
    assert!(
        !pnpm_prep[2].contains("--store-dir"),
        "pnpm prepare must rely on pnpm_config_store_dir env precedence: {}",
        pnpm_prep[2]
    );
    std::fs::remove_file(root.join("pnpm-lock.yaml")).expect("rm");

    // npm lockfile at root.
    std::fs::write(root.join("package-lock.json"), "{}").expect("npm");
    let npm_prep = prepare_command(root, root, "npm test")
        .expect("npm prep")
        .expect("some");
    assert!(npm_prep[2].contains("npm ci --prefer-offline"));
    std::fs::remove_file(root.join("package-lock.json")).expect("rm");

    // Rust lockfile at root + nested Cargo.toml via --manifest-path.
    std::fs::write(root.join("Cargo.toml"), "[workspace]\n").expect("Cargo.toml");
    std::fs::write(root.join("Cargo.lock"), "").expect("Cargo.lock");
    let rust_root = prepare_command(root, root, "oxide nextest run")
        .expect("rust root")
        .expect("some");
    assert!(rust_root[2].contains("cargo fetch --locked"));
    assert!(rust_root[2].contains("CARGO_NET_GIT_FETCH_WITH_CLI"));

    let nested_crate = root.join("crates/app");
    std::fs::create_dir_all(&nested_crate).expect("nested");
    std::fs::write(
        nested_crate.join("Cargo.toml"),
        "[package]\nname = \"app\"\n",
    )
    .expect("nested manifest");
    let rust_manifest = prepare_command(
        root,
        root,
        "cargo test --manifest-path crates/app/Cargo.toml",
    )
    .expect("manifest-path")
    .expect("some");
    assert!(
        rust_manifest[2].contains("--manifest-path \"$BARGE_WORK_DIR\"/'crates/app/Cargo.toml'"),
        "{}",
        rust_manifest[2]
    );

    // Compound repo: both Cargo.lock and bun.lock at root.
    std::fs::write(root.join("bun.lock"), "").expect("bun.lock");
    let compound = prepare_command(root, root, "oxide check && bun test")
        .expect("compound")
        .expect("some");
    assert!(compound[2].contains("cargo fetch --locked"));
    assert!(compound[2].contains("bun install --frozen-lockfile"));

    // Subdirectory scoped: web/ has package.json + bun.lock, no Cargo.toml -> JS only.
    let web = root.join("web");
    std::fs::create_dir_all(&web).expect("web");
    std::fs::write(web.join("package.json"), "{}").expect("web pkg");
    std::fs::write(web.join("bun.lock"), "").expect("web lock");
    let web_only = prepare_command(root, &web, "bun test")
        .expect("web")
        .expect("some");
    assert!(web_only[2].contains("bun install --frozen-lockfile"));
    assert!(web_only[2].contains("\"$BARGE_WORK_DIR\"/'web'"));
    assert!(!web_only[2].contains("cargo fetch"));
}

#[test]
fn remote_task_prepare_passes_locked_for_a_tracked_cargo_lock() {
    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    git_fixture(root, &["init", "-q"]);
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"app\"\n").expect("manifest");
    std::fs::write(root.join("Cargo.lock"), "").expect("lock");
    git_fixture(root, &["add", "."]);
    git_fixture(root, &["commit", "-q", "-m", "app"]);

    let prep = prepare_command(root, root, "cargo test")
        .expect("tracked lock prep")
        .expect("some");
    assert!(prep[2].contains("cargo fetch --locked"), "{}", prep[2]);
}

#[test]
fn remote_task_prepare_omits_locked_for_a_gitignored_cargo_lock() {
    // A library crate's lockfile is ignored, so the upload never carries it and
    // `--locked` would make the remote fetch fail on the missing file.
    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    git_fixture(root, &["init", "-q"]);
    std::fs::write(root.join(".gitignore"), "Cargo.lock\n").expect("gitignore");
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"lib\"\n").expect("manifest");
    std::fs::write(root.join("Cargo.lock"), "").expect("lock");

    let prep = prepare_command(root, root, "cargo test")
        .expect("ignored lock prep")
        .expect("some");
    assert!(prep[2].contains("cargo fetch"), "{}", prep[2]);
    assert!(!prep[2].contains("--locked"), "{}", prep[2]);
}

#[test]
fn remote_task_prepare_has_no_cargo_fetch_without_a_cargo_lock() {
    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    git_fixture(root, &["init", "-q"]);
    std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"app\"\n").expect("manifest");

    assert_eq!(
        prepare_command(root, root, "cargo test").expect("no lock prep"),
        None,
        "no Cargo.lock means no fetch step and no --locked"
    );
}

#[test]
fn remote_task_pnpm_prepare_honors_default_and_explicit_store_dir() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("checkout");
    let root_dir = dir.path().canonicalize().expect("canonicalize checkout");
    let root = root_dir.as_path();
    std::fs::write(root.join("pnpm-lock.yaml"), "").expect("pnpm lock");

    let bin_dir = tempfile::tempdir().expect("bin");
    let recorded = root.join("pnpm-args-store.txt");
    let fake_pnpm = bin_dir.path().join("pnpm");
    std::fs::write(
        &fake_pnpm,
        format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"$*\" \"${{pnpm_config_store_dir-unset}}\" > '{}'\n",
            recorded.display()
        ),
    )
    .expect("write fake pnpm");
    std::fs::set_permissions(&fake_pnpm, std::fs::Permissions::from_mode(0o755))
        .expect("chmod pnpm");

    let prep = prepare_command(root, root, "pnpm test")
        .expect("prep")
        .expect("some");

    // Simulated Barge env_places expansion for default vs explicit pnpm_config_store_dir.
    let default_spec = command("pnpm test", root);
    let default_plan = remote_env_for_request(root, &default_spec, true).expect("default env");
    let expanded_default_store = default_plan
        .env_place_defaults
        .get("pnpm_config_store_dir")
        .expect("default store")
        .replace("${BARGE_SHARED_CACHE_DIR}", "/remote/shared-cache");

    let out_default = std::process::Command::new(&prep[0])
        .args(&prep[1..])
        .env("BARGE_WORK_DIR", root)
        .env("BARGE_SHARED_CACHE_DIR", "/remote/shared-cache")
        .env("pnpm_config_store_dir", &expanded_default_store)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", bin_dir.path().display()),
        )
        .output()
        .expect("run default pnpm prep");
    assert!(out_default.status.success());
    assert_eq!(
        std::fs::read_to_string(&recorded).expect("recorded default"),
        "install --frozen-lockfile|/remote/shared-cache/pnpm\n"
    );

    let mut override_spec = command("pnpm test", root);
    override_spec.env = vec![(
        "pnpm_config_store_dir".to_owned(),
        EnvOverride::Plain("/custom/explicit/pnpm-store".to_owned()),
    )];
    let override_plan = remote_env_for_request(root, &override_spec, true).expect("override env");
    let out_override = std::process::Command::new(&prep[0])
        .args(&prep[1..])
        .env("BARGE_WORK_DIR", root)
        .env("BARGE_SHARED_CACHE_DIR", "/remote/shared-cache")
        .env(
            "pnpm_config_store_dir",
            override_plan
                .env
                .get("pnpm_config_store_dir")
                .expect("override"),
        )
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", bin_dir.path().display()),
        )
        .output()
        .expect("run override pnpm prep");
    assert!(out_override.status.success());
    assert_eq!(
        std::fs::read_to_string(&recorded).expect("recorded override"),
        "install --frozen-lockfile|/custom/explicit/pnpm-store\n"
    );
}

#[test]
fn remote_task_request_is_v2_with_cwd_and_explicit_env_only() {
    let root = Path::new("/repo");
    let app = root.join("web/app");
    let mut spec = command("bun run test", &app);
    spec.env = vec![
        ("CI".to_owned(), EnvOverride::Plain("1".to_owned())),
        ("GONE".to_owned(), EnvOverride::Remove),
    ];
    let owner = RunOwner::Checkout(root.to_path_buf());
    let mut request = placement_request("linux-x86_64+display", &spec, owner).expect("request");
    assert_eq!(request.version, RunVersion::V2);
    assert_eq!(
        request.command,
        vec!["sh", "-c", "bun run test"],
        "the rendered command runs through sh"
    );
    assert!(request.needs.display);
    assert_eq!(request.fallback, Fallback::LocalAllowed);
    assert_eq!(
        request.submodules, None,
        "no submodule policy until a checkout needs one"
    );

    let source = GitSource {
        repo: "git@example.com:org/repo.git".to_owned(),
        base: "a".repeat(40),
        tree: "b".repeat(40),
        dirty: false,
    };
    request.source = RunSource {
        repo: source.repo.clone(),
        base: source.base.clone(),
        tree: source.tree.clone(),
        bundle: None,
        archive: None,
        patch: None,
    };
    require(
        &mut request,
        &Requirements {
            cwd: relative_cwd(root, &app).expect("cwd"),
            submodules: None,
        },
    )
    .expect("requirements");
    request.env = remote_env_for_request(root, &spec, false).expect("env").env;
    assert_eq!(request.cwd.as_deref(), Some("web/app"));
    assert_eq!(request.env.get("CI").map(String::as_str), Some("1"));
    assert!(!request.env.contains_key("GONE"));
    assert!(request.source.patch.is_none());
}

#[test]
fn remote_task_cwd_stays_inside_the_checkout() {
    let root = Path::new("/repo");
    assert_eq!(relative_cwd(root, root).expect("root"), None);
    assert_eq!(
        relative_cwd(root, &root.join("a/b")).expect("nested"),
        Some("a/b".to_owned())
    );
    assert!(relative_cwd(root, Path::new("/elsewhere")).is_err());
}

#[test]
fn remote_task_a_container_match_is_not_a_host_match() {
    let command = "bun run test";
    assert!(host_refusal(&Placement::Host, command, None).is_none());

    let container = host_refusal(
        &Placement::Container {
            lease_id: "lease-1".to_owned(),
        },
        command,
        None,
    )
    .expect("a container-only match is refused");
    assert!(
        container.to_string().contains("container placement"),
        "{container}"
    );

    let refused = host_refusal(
        &Placement::Refused {
            why: "no target matches".to_owned(),
        },
        command,
        Some("the checkout cannot be sent"),
    )
    .expect("a refused placement is refused");
    let text = refused.to_string();
    assert!(text.contains("could not stage source"), "{text}");
    assert!(text.contains("the checkout cannot be sent"), "{text}");
    assert!(!text.contains("no target matches"), "{text}");

    let unnoted = host_refusal(
        &Placement::Refused {
            why: "no target matches".to_owned(),
        },
        command,
        None,
    )
    .expect("an unnoted refused placement is refused");
    assert!(unnoted.to_string().contains("no target matches"));
}

#[cfg(unix)]
#[test]
fn remote_task_staging_refusal_is_the_cause_when_this_host_cannot_run_the_target() {
    let dir = tempfile::tempdir().expect("fixtures");
    let app = plain_checkout(dir.path());
    // A tracked link that escapes the checkout cannot be staged for a remote target.
    std::os::unix::fs::symlink("../../outside", app.join("escape")).expect("link");
    git_fixture(&app, &["add", "escape"]);
    git_fixture(&app, &["commit", "-q", "-m", "escape"]);
    let reason = preflight(&app, &app).expect_err("an escaping link cannot be staged");
    let refused = host_refusal(
        &Placement::Refused {
            why: "denied: no matching platform".to_owned(),
        },
        "daemon:check",
        Some(&reason),
    )
    .expect("this host cannot run the target");
    let text = refused.to_string();
    assert!(
        text.contains("`daemon:check` cannot run on this host or a Barge target: could not stage source for the remote Barge target: "),
        "{text}"
    );
    assert!(text.contains("points outside the checkout"), "{text}");
    assert!(!text.contains("denied"), "{text}");
}

#[test]
fn remote_task_preflight_names_a_plain_checkout_and_its_cwd() {
    let dir = tempfile::tempdir().expect("fixtures");
    let app = plain_checkout(dir.path());
    std::fs::create_dir_all(app.join("web/app")).expect("nested");
    assert_eq!(
        preflight(&app, &app).expect("ships"),
        Requirements {
            cwd: None,
            submodules: None
        }
    );
    assert_eq!(
        preflight(&app, &app.join("web/app")).expect("ships"),
        Requirements {
            cwd: Some("web/app".to_owned()),
            submodules: None
        }
    );
}

#[test]
fn remote_task_preflight_ships_untracked_source_and_skips_an_untracked_link() {
    let dir = tempfile::tempdir().expect("fixtures");
    let app = plain_checkout(dir.path());
    std::fs::create_dir_all(app.join("src")).expect("src");
    // A file written just before the task ships with it, as it would locally.
    std::fs::write(app.join("src/new_mod.rs"), "pub fn fresh() {}\n").expect("new module");
    // An unrelated untracked link is skipped, never followed and never fatal.
    #[cfg(unix)]
    std::os::unix::fs::symlink(app.join("README"), app.join("link.txt")).expect("link");
    assert_eq!(
        preflight(&app, &app).expect("ships"),
        Requirements {
            cwd: None,
            submodules: None
        }
    );
}

#[cfg(unix)]
#[test]
fn remote_task_preflight_ships_a_tracked_in_repo_symlink_as_a_link() {
    let dir = tempfile::tempdir().expect("fixtures");
    let app = plain_checkout(dir.path());
    std::fs::create_dir_all(app.join(".agents/skills/impeccable")).expect("target");
    std::fs::write(app.join(".agents/skills/impeccable/SKILL.md"), "skill\n").expect("file");
    std::fs::create_dir_all(app.join(".claude/skills")).expect("link dir");
    std::os::unix::fs::symlink(
        "../../.agents/skills/impeccable",
        app.join(".claude/skills/impeccable"),
    )
    .expect("link");
    git_fixture(&app, &["add", "."]);
    git_fixture(&app, &["commit", "-q", "-m", "skills"]);
    assert_eq!(
        preflight(&app, &app).expect("an in-repo link ships"),
        Requirements {
            cwd: None,
            submodules: None
        }
    );
}

#[test]
fn remote_task_preflight_refuses_a_checkout_without_origin() {
    let dir = tempfile::tempdir().expect("fixtures");
    let app = dir.path().join("app");
    std::fs::create_dir_all(&app).expect("app");
    git_fixture(&app, &["init", "-q"]);
    std::fs::write(app.join("README"), "app\n").expect("file");
    git_fixture(&app, &["add", "."]);
    git_fixture(&app, &["commit", "-q", "-m", "app"]);
    let refused = preflight(&app, &app).expect_err("no origin");
    assert!(refused.contains("no `origin`"), "{refused}");
}

#[test]
fn remote_task_preflight_ships_a_clean_submodule_with_checkout_mode() {
    let dir = tempfile::tempdir().expect("fixtures");
    let app = checkout_with_submodule(dir.path());
    let requirements = preflight(&app, &app).expect("a clean submodule ships");
    assert_eq!(requirements.submodules, Some(SubmoduleMode::Checkout));
}

#[test]
fn remote_task_preflight_refuses_a_dirty_submodule() {
    let dir = tempfile::tempdir().expect("fixtures");
    let app = checkout_with_submodule(dir.path());
    std::fs::write(app.join("vendor/lib/README"), "changed\n").expect("edit submodule");
    let refused = preflight(&app, &app).expect_err("a dirty submodule is unshippable");
    assert!(refused.contains("uncommitted changes"), "{refused}");
}

#[test]
fn remote_task_preflight_refuses_an_uninitialized_submodule() {
    let dir = tempfile::tempdir().expect("fixtures");
    let app = checkout_with_submodule(dir.path());
    git_fixture(
        &app,
        &["submodule", "deinit", "-q", "-f", "--", "vendor/lib"],
    );
    let refused = preflight(&app, &app).expect_err("an uninitialized submodule is unshippable");
    assert!(refused.contains("not checked out"), "{refused}");
}

/// A Barge account whose remote targets all run linux-x86_64, in the order named.
fn barge_with_targets(root: &Path, machines: &[&str]) -> Barge {
    let state = root.join("state");
    std::fs::create_dir_all(&state).expect("state");
    let remotes: Vec<serde_json::Value> = machines
        .iter()
        .map(
            |machine| serde_json::json!({"machine": machine, "platform": "linux-x86_64", "max": 1}),
        )
        .collect();
    std::fs::write(
        state.join("run-targets.json"),
        serde_json::json!({ "remote": remotes }).to_string(),
    )
    .expect("targets");
    Barge::open_with(
        state,
        barge::os::platform(),
        Arc::new(barge::SystemClock::new()),
    )
    .expect("account")
}

/// Reports each machine's run capabilities, as its daemon would.
struct TargetCapabilities(BTreeMap<String, Vec<String>>);

impl TargetCapabilities {
    fn new(machines: &[(&str, &[&str])]) -> Self {
        Self(
            machines
                .iter()
                .map(|(machine, capabilities)| {
                    (
                        (*machine).to_owned(),
                        capabilities.iter().map(|cap| (*cap).to_owned()).collect(),
                    )
                })
                .collect(),
        )
    }
}

impl RemoteStateProbe for TargetCapabilities {
    fn probe(&self, machine: &str) -> RemoteLiveState {
        RemoteLiveState::Awake {
            load: None,
            labels: Vec::new(),
            run_capabilities: self.0.get(machine).cloned().unwrap_or_default(),
            run_images: Vec::new(),
            native_refusal: None,
        }
    }
}

/// The machine Barge would choose for `request`, or `None` when no remote wins.
fn chosen_machine(
    barge: &Barge,
    request: &RunRequest,
    probe: &TargetCapabilities,
) -> Option<String> {
    match barge
        .run_preview_with_probe(request, probe)
        .expect("preview")
    {
        RunPreview::Remote { machine, .. } => Some(machine),
        _ => None,
    }
}

#[test]
fn remote_task_placement_chooses_only_a_target_that_can_take_the_checkout() {
    let dir = tempfile::tempdir().expect("account");
    // `old` is listed first, so it wins any tie that the requirements do not break.
    let barge = barge_with_targets(dir.path(), &["old", "new"]);
    let probe = TargetCapabilities::new(&[("old", &[]), ("new", &["cwd", "submodules"])]);
    let spec = command("bun run test", Path::new("/repo"));
    let owner = || RunOwner::Checkout(PathBuf::from("/repo"));
    let cwd_needs = Requirements {
        cwd: Some("web/app".to_owned()),
        submodules: None,
    };
    let submodule_needs = Requirements {
        cwd: None,
        submodules: Some(SubmoduleMode::Checkout),
    };

    let mut plain = placement_request("linux-x86_64", &spec, owner()).expect("request");
    require(
        &mut plain,
        &Requirements {
            cwd: None,
            submodules: None,
        },
    )
    .expect("no needs");
    assert_eq!(
        chosen_machine(&barge, &plain, &probe).as_deref(),
        Some("old"),
        "without a need, the first target wins: the choice the requirements must change"
    );

    let mut in_subdirectory = placement_request("linux-x86_64", &spec, owner()).expect("request");
    require(&mut in_subdirectory, &cwd_needs).expect("cwd need");
    assert_eq!(
        chosen_machine(&barge, &in_subdirectory, &probe).as_deref(),
        Some("new"),
        "a working directory skips the target that cannot take it"
    );

    let mut with_submodules = placement_request("linux-x86_64", &spec, owner()).expect("request");
    require(&mut with_submodules, &submodule_needs).expect("submodule need");
    assert_eq!(
        chosen_machine(&barge, &with_submodules, &probe).as_deref(),
        Some("new"),
        "a submodule checkout skips the target that cannot take it"
    );
}

#[test]
fn remote_task_placement_refuses_when_no_target_can_take_the_checkout() {
    let dir = tempfile::tempdir().expect("account");
    let barge = barge_with_targets(dir.path(), &["old"]);
    let probe = TargetCapabilities::new(&[("old", &[])]);
    let spec = command("bun run test", Path::new("/repo"));
    let mut request = placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(PathBuf::from("/repo")),
    )
    .expect("request");
    require(
        &mut request,
        &Requirements {
            cwd: Some("web/app".to_owned()),
            submodules: Some(SubmoduleMode::Checkout),
        },
    )
    .expect("needs");
    assert_eq!(
        chosen_machine(&barge, &request, &probe),
        None,
        "a target that lacks the needs is never chosen"
    );
}

/// A transport whose run lives until it is cancelled, as Barge's own does.
struct Fake {
    runs: AtomicUsize,
    saw_cancel: AtomicBool,
}

impl Fake {
    fn new() -> Self {
        Self {
            runs: AtomicUsize::new(0),
            saw_cancel: AtomicBool::new(false),
        }
    }
}

fn run_result(outcome: RunOutcome) -> RunResult {
    RunResult {
        machine: "bazzite".into(),
        platform: Platform {
            os: "linux".into(),
            arch: "x86_64".into(),
        },
        repo: "https://example.invalid/effigy.git".into(),
        base: "a".repeat(40),
        patch_digest: None,
        tree: "b".repeat(40),
        toolchain: None,
        command: Vec::new(),
        cwd: None,
        started_ms: 1,
        finished_ms: 2,
        waking_ms: None,
        outcome,
        failed_stage: None,
        log: LogRef {
            digest: "sha256:log".into(),
            location: "/v1/runs/logs/run-1".into(),
        },
        area: None,
        outputs: Vec::new(),
        source_mode: None,
        image: None,
        mode: None,
        labels: Vec::new(),
    }
}

impl RemoteTransport for Fake {
    type Lease = ();

    fn lease_id(&self, _lease: &()) -> String {
        "fake".to_owned()
    }

    fn run(
        &self,
        _lease: &(),
        _request: &RunRequest,
        cancel: &AtomicBool,
        _events: &mut dyn FnMut(RunEvent),
    ) -> Result<RunResult, String> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let started = std::time::Instant::now();
        while !cancel.load(Ordering::SeqCst) {
            if started.elapsed() > Duration::from_secs(10) {
                return Err("the run was never cancelled".to_owned());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.saw_cancel.store(true, Ordering::SeqCst);
        Ok(run_result(RunOutcome::Cancelled))
    }

    fn fetch(
        &self,
        _log: &LogRef,
        _output: OutputSelector<'_>,
        _dest: &Path,
    ) -> Result<FetchedOutput, String> {
        Err("unused by these tests".to_owned())
    }

    fn return_lease(&self, _lease: &()) -> Result<(), String> {
        Ok(())
    }
}

fn fake_request() -> RunRequest {
    let spec = command("bun run test", Path::new("/repo"));
    placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(PathBuf::from("/repo")),
    )
    .expect("request")
}

fn cancelled(code: i32) -> StopState {
    (
        code,
        WorkloadOutcome::Cancelled {
            cause: StopCause::Requested,
            signal: None,
        },
    )
}

#[test]
fn remote_task_exit_status_propagates_from_the_machine() {
    let machine = "bazzite";
    let exited = exit_of(&RunOutcome::Exited { code: 0 }, machine).expect("exit");
    assert_eq!(
        (exited.0, exited.1, exited.2),
        (0, WorkloadOutcome::Succeeded, false)
    );

    let failed = exit_of(&RunOutcome::Exited { code: 3 }, machine).expect("failure");
    assert_eq!(
        (failed.0, failed.1),
        (3, WorkloadOutcome::Failed { code: 3 })
    );

    let signalled = exit_of(&RunOutcome::Signalled { signal: 9 }, machine).expect("signal");
    assert_eq!(signalled.0, 137);

    let timed_out = exit_of(&RunOutcome::BudgetExpired, machine).expect("budget");
    assert_eq!(timed_out.0, TIMED_OUT_CODE);
    assert!(matches!(timed_out.1, WorkloadOutcome::TimedOut { .. }));

    let stopped = exit_of(&RunOutcome::Cancelled, machine).expect("cancelled");
    assert!(stopped.2, "a stop the run recorded is a stopped workload");

    assert!(exit_of(
        &RunOutcome::Infrastructure {
            stage: RunStage::Syncing,
            reason: "no route".to_owned(),
        },
        machine,
    )
    .is_err());
}

fn ran_launch(outcome: RunOutcome, stop: Option<StopState>) -> Launch {
    Launch::Ran(Box::new(Ran {
        result: Ok(run_result(outcome)),
        collected: Collected::new(true),
        stop,
    }))
}

#[test]
fn portable_any_falls_back_to_local_when_the_remote_never_started_the_command() {
    // `bazzite` is unreachable at waking: the command provably never ran
    // there, and `platform = "any"` is portable to this host, so the caller
    // runs it locally instead of failing the task.
    let warning = local_fallback_warning(
        "any",
        &ran_launch(
            RunOutcome::Infrastructure {
                stage: RunStage::Waking,
                reason: "tailscale offline".to_owned(),
            },
            None,
        ),
    )
    .expect("a waking failure on a portable platform falls back");
    assert!(warning.contains("`bazzite`"), "{warning}");
    assert!(warning.contains("waking"), "{warning}");
    assert!(
        warning.contains("falling back to local execution"),
        "{warning}"
    );
    assert!(warning.contains("tailscale offline"), "{warning}");

    for stage in [
        RunStage::Connecting,
        RunStage::Syncing,
        RunStage::Fetching,
        RunStage::Preparing,
        RunStage::Toolchain,
    ] {
        assert!(
            local_fallback_warning(
                "any",
                &ran_launch(
                    RunOutcome::Infrastructure {
                        stage,
                        reason: "unreachable".to_owned(),
                    },
                    None,
                ),
            )
            .is_some(),
            "{stage:?} is before the command starts"
        );
    }
}

#[test]
fn non_portable_and_started_remote_failures_never_fall_back_to_local() {
    let waking = || {
        ran_launch(
            RunOutcome::Infrastructure {
                stage: RunStage::Waking,
                reason: "tailscale offline".to_owned(),
            },
            None,
        )
    };
    // A platform this host does not natively satisfy stays fail-closed,
    // as do portable platforms carrying needs this host may not meet.
    for platform in ["linux-x86_64", "any+gpu", "any-aarch64", "any+remote"] {
        assert_eq!(
            local_fallback_warning(platform, &waking()),
            None,
            "{platform} must not fall back"
        );
    }
    // A failure at or after the running stage, an unknown stage, a stop,
    // and a started command's own outcome all stay fail-closed.
    for outcome in [
        RunOutcome::Infrastructure {
            stage: RunStage::Running,
            reason: "machine died mid-run".to_owned(),
        },
        RunOutcome::Infrastructure {
            stage: RunStage::Unknown,
            reason: "newer daemon stage".to_owned(),
        },
        RunOutcome::Exited { code: 3 },
        RunOutcome::BudgetExpired,
        RunOutcome::Cancelled,
    ] {
        assert_eq!(
            local_fallback_warning("any", &ran_launch(outcome, None)),
            None,
            "a started remote outcome must not fall back"
        );
    }
    assert_eq!(
        local_fallback_warning(
            "any",
            &ran_launch(
                RunOutcome::Infrastructure {
                    stage: RunStage::Waking,
                    reason: "tailscale offline".to_owned(),
                },
                Some(cancelled(1)),
            ),
        ),
        None,
        "a stop observed during the run must not fall back"
    );
    // A transport error has no confirmed outcome: the run may have started.
    let unconfirmed = Launch::Ran(Box::new(Ran {
        result: Err("connection reset".to_owned()),
        collected: Collected::new(true),
        stop: None,
    }));
    assert_eq!(local_fallback_warning("any", &unconfirmed), None);
}

#[test]
fn remote_task_stop_before_launch_sends_nothing_to_the_machine() {
    let fake = Fake::new();
    let held = LeaseGuard::hold(&fake, ());
    let launch = launch(&held, &mut || Some(cancelled(1)), &fake_request(), true);
    let exit = finish(launch, "bun run test").expect("stopped exit");
    assert!(exit.stopped);
    assert_eq!(exit.workload, cancelled(1).1);
    assert_eq!(fake.runs.load(Ordering::SeqCst), 0, "no run was sent");
}

#[test]
fn remote_task_stop_during_the_run_cancels_the_machine_and_settles_as_stopped() {
    let fake = Fake::new();
    let held = LeaseGuard::hold(&fake, ());
    // Quiet before launch, then a stop observed while the run is in flight.
    let probes = Cell::new(0);
    let mut probe = || {
        probes.set(probes.get() + 1);
        (probes.get() >= 2).then(|| cancelled(1))
    };
    let launch = launch(&held, &mut probe, &fake_request(), true);
    let exit = finish(launch, "bun run test").expect("cancelled exit");
    assert!(
        fake.saw_cancel.load(Ordering::SeqCst),
        "Barge observed the cancellation"
    );
    assert!(exit.stopped);
    assert_eq!(exit.workload, cancelled(1).1);
    assert_eq!(exit.code, 1);
    assert_eq!(fake.runs.load(Ordering::SeqCst), 1);
}

#[test]
fn remote_error_refuses_only_when_barge_selects_remote_and_returns_lease() {
    let dir = tempfile::tempdir().expect("account");
    let barge = barge_with_targets(dir.path(), &["bazzite"]);
    let spec = command("printf unused", dir.path());
    let request = placement_request(
        "linux-x86_64",
        &spec,
        RunOwner::Checkout(dir.path().to_path_buf()),
    )
    .expect("request");
    let probe = TargetCapabilities::new(&[("bazzite", &[])]);
    let resolution = barge
        .run_resolve_with_probe(&request, Some(Duration::ZERO), &mut |_| {}, &probe)
        .expect("resolve remote");
    assert!(
        matches!(resolution, Resolution::Remote { .. }),
        "expected remote selection, got {resolution:?}"
    );

    let err = resolve(
        &barge,
        &spec,
        request,
        resolution,
        Some("remote suite step task reference `check` is not supported for remote execution"),
    )
    .expect_err("remote selection must refuse unsupported remote step");
    assert!(
        err.to_string()
            .contains("is not supported for remote execution"),
        "{err}"
    );
    assert!(
        barge.machine_status().expect("status").leases.is_empty(),
        "refused remote selection must return the acquired machine lease"
    );

    // When placement falls back to the local host (for instance the remote
    // target is held and `"any"` falls back to the host), remote_error must
    // NOT prevent local execution.
    barge
        .machine_hold("bazzite", Some("busy".to_owned()))
        .expect("hold remote target");
    let local_request =
        placement_request("any", &spec, RunOwner::Checkout(dir.path().to_path_buf()))
            .expect("local fallback request");
    let local_resolution = barge
        .run_resolve_with_probe(&local_request, Some(Duration::ZERO), &mut |_| {}, &probe)
        .expect("resolve local fallback");
    assert!(
        !matches!(local_resolution, Resolution::Remote { .. }),
        "expected local fallback resolution, got {local_resolution:?}"
    );
    let fallback_outcome = resolve(
        &barge,
        &spec,
        local_request,
        local_resolution,
        Some("remote suite step task reference `check` is not supported for remote execution"),
    )
    .expect("local fallback must not refuse remote_error");
    assert!(
        fallback_outcome.is_none(),
        "local fallback returns None so the host suite runs locally"
    );
}

#[test]
fn remote_task_scope_template_outranks_an_inherited_alias_the_command_carries() {
    use crate::runner::task_engine::SpawnScope;
    use std::collections::BTreeMap;

    let root = Path::new("/repo");
    // The step declared `DATA_DIR = "{repo}/data"` and the host expanded it locally.
    let _scope = SpawnScope::enter(
        &BTreeMap::from([("DATA_DIR".to_owned(), "/repo/data".to_owned())]),
        None,
        &[("DATA_DIR".to_owned(), "{repo}/data".to_owned())],
        false,
        None,
    );
    // The nested task's command also carries a host alias resolved from the
    // caller's environment for the same key, and an unrelated inherited key.
    let mut spec = command("printf built", root);
    spec.env = vec![
        (
            "DATA_DIR".to_owned(),
            EnvOverride::Plain("/resolved/alias".to_owned()),
        ),
        (
            "OTHER".to_owned(),
            EnvOverride::Plain("/resolved/other".to_owned()),
        ),
    ];

    let with_places = remote_env_for_request(root, &spec, true).expect("env plan");
    assert_eq!(
        with_places.env.get("DATA_DIR").map(String::as_str),
        Some("${BARGE_WORK_DIR}/data"),
        "the step's placeholder must reach the machine, not the inherited alias"
    );
    assert_eq!(
        with_places.env.get("OTHER").map(String::as_str),
        Some("/resolved/other"),
        "a key without a scope template keeps the command's value"
    );

    let fallback = remote_env_for_request(root, &spec, false).expect("fallback env plan");
    assert!(
        fallback
            .deferred_shell_env
            .contains(&("DATA_DIR".to_owned(), "{repo}/data".to_owned())),
        "{:?}",
        fallback.deferred_shell_env
    );
    assert!(!fallback.env.contains_key("DATA_DIR"), "{:?}", fallback.env);
}

#[test]
fn remote_task_refuses_a_secret_override_of_a_scope_template() {
    use crate::runner::task_engine::SpawnScope;
    use std::collections::BTreeMap;

    let root = Path::new("/repo");
    // The step declared `DATA_DIR` and `PATH` as `{repo}` templates.
    let _scope = SpawnScope::enter(
        &BTreeMap::from([
            ("DATA_DIR".to_owned(), "/repo/data".to_owned()),
            ("PATH".to_owned(), "/repo/bin:/usr/bin".to_owned()),
        ]),
        None,
        &[
            ("DATA_DIR".to_owned(), "{repo}/data".to_owned()),
            ("PATH".to_owned(), "{repo}/bin:/usr/bin".to_owned()),
        ],
        false,
        None,
    );
    // A nested task's own secret for the same key must be refused, not replaced
    // by the template, in both placement modes.
    for key in ["DATA_DIR", "PATH"] {
        let mut spec = command("printf built", root);
        spec.env = vec![(key.to_owned(), EnvOverride::Secret("s3cret".to_owned()))];
        for supports_env_places in [true, false] {
            let err = remote_env_for_request(root, &spec, supports_env_places)
                .err()
                .unwrap_or_else(|| panic!("a secret `{key}` must be refused"));
            assert!(err.to_string().contains(key), "{err}");
        }
    }
}
