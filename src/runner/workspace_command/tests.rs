use effigy_ui::steps::ProgressFrame;
mod artifact_acquisition;
mod provisioning_guest;

use super::*;
use crate::contract_test_support::EnvGuard;
use crate::runner::interactive_session::{
    classify_interactive_session_ownership, InteractiveSessionIntent,
};
use crate::runner::runtime_session_context::{
    with_runtime_session_context, PublicWorkspaceCleanupOverride, RuntimeSessionContext,
};
use crate::runner::test_support::effective_container_policy;
use crate::runner::workspace_command::artifact_acquisition::{
    acquire_linux_workspace_effigy_artifact_with, ArtifactHost,
};
use crate::runner::workspace_command::artifact_plan::{
    configured_linux_workspace_artifact_source, LinuxWorkspaceArtifactSource, LinuxWorkspaceTarget,
    EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
};
use crate::runner::workspace_command::artifact_receipt::{
    linux_workspace_effigy_artifact_is_current, read_trimmed_workspace_effigy_active_version,
    workspace_artifact_receipt_path, workspace_effigy_active_version_file,
    workspace_effigy_install_identity_file, workspace_effigy_release_install_identity,
};
use crate::runner::workspace_command::artifact_release::{
    linux_workspace_effigy_cache_path, linux_workspace_effigy_release_url,
    linux_workspace_release_cache_is_current,
};
use crate::runner::workspace_command::guest_io::render_workspace_effigy_staging_path;
use crate::runner::workspace_command::permission_prep::{
    plan_workspace_permission_prep, WorkspacePermissionMode,
};
use crate::runner::workspace_command::session::classify_workspace_session_ownership;
use std::sync::atomic::{AtomicU64, Ordering};

fn temp_repo(manifest: &str) -> std::path::PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "effigy-workspace-system-tests-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    std::fs::create_dir_all(root.join("infra/dev")).expect("mkdir repo");
    std::fs::write(root.join("effigy.toml"), manifest).expect("write manifest");
    std::fs::write(
        root.join("infra/dev/docker-compose.yml"),
        "services:\n  workspace:\n    image: example\n",
    )
    .expect("write compose");
    // A manifest that still declares the retired `compose_file` gets the same
    // migration a consumer runs once; a manifest without `[containers]` is
    // left alone.
    crate::runner::test_support::migrate_declared_compose_files(&root);
    root
}

#[test]
fn permission_plan_keeps_root_bun_tree_and_shallows_child_package_trees() {
    let plan = plan_workspace_permission_prep(&[
        "/home/dev".to_owned(),
        "/workspace-root/acowtancy/node_modules".to_owned(),
        "/workspace-root/acowtancy/dairy/node_modules".to_owned(),
        "/workspace-root/acowtancy/cream/node_modules".to_owned(),
        "/workspace-root/underlay/node_modules".to_owned(),
        "/cache".to_owned(),
    ]);

    assert_eq!(plan.skipped_nested, 0);
    assert_eq!(plan.shallow_dependency_trees, 2);
    assert!(plan.targets.iter().any(|target| {
        target.path == "/workspace-root/acowtancy/node_modules"
            && target.mode == WorkspacePermissionMode::Recursive
    }));
    assert!(plan.targets.iter().any(|target| {
        target.path == "/workspace-root/acowtancy/dairy/node_modules"
            && target.mode == WorkspacePermissionMode::Shallow
    }));
    assert!(plan.targets.iter().any(|target| {
        target.path == "/workspace-root/acowtancy/cream/node_modules"
            && target.mode == WorkspacePermissionMode::Shallow
    }));
    assert!(plan.targets.iter().any(|target| {
        target.path == "/workspace-root/underlay/node_modules"
            && target.mode == WorkspacePermissionMode::Recursive
    }));
}

#[test]
fn permission_plan_skips_targets_nested_under_a_recursive_parent() {
    let plan = plan_workspace_permission_prep(&[
        "/workspace-root/vendor".to_owned(),
        "/workspace-root/vendor/bin".to_owned(),
        "/cache".to_owned(),
    ]);

    assert_eq!(plan.skipped_nested, 1);
    assert!(!plan
        .targets
        .iter()
        .any(|target| target.path == "/workspace-root/vendor/bin"));
    assert!(plan.targets.iter().any(|target| {
        target.path == "/workspace-root/vendor" && target.mode == WorkspacePermissionMode::Recursive
    }));
}

fn test_policy() -> effigy_containers::EffectiveContainerPolicy {
    effective_container_policy("stack", "demo-stack", "workspace", "docker-compose.yml")
}

#[test]
fn resolve_public_workspace_container_uses_implied_default_workspace() {
    let root = temp_repo(
        r#"
[catalog]
alias = "probe"

[containers]
default = "app"

[containers.app]
compose_file = "infra/dev/docker-compose.yml"
primary_service = "workspace"

[systems.dev]
"#,
    );

    let container = resolve_public_workspace_container(&root, None, None, "workspace")
        .expect("resolve workspace container");

    assert_eq!(container.as_deref(), Some("app"));
}

#[test]
fn resolve_public_workspace_container_rejects_inline_workspace_binding() {
    let root = temp_repo(
        r#"
[catalog]
alias = "probe"

[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = { image = "node:22", mount = "./:/workspace" }
"#,
    );

    let error = resolve_public_workspace_container(&root, None, None, "workspace")
        .expect_err("inline workspace container should be rejected");

    assert_eq!(
        error.to_string(),
        "`effigy workspace` does not support inline workspace containers yet"
    );
}

use std::path::Path;

/// Fresh repo-shaped fixture, exclusively owned by this test invocation.
fn linux_artifact_fixture(label: &str) -> std::path::PathBuf {
    effigy_test_support::Fixture::thread_lifetime(&format!("effigy-artifact-{label}-"))
        .expect("fresh private artifact fixture")
}

fn write_linux_artifact(artifact: &Path, bytes: &str, identity: Option<&str>) {
    std::fs::create_dir_all(artifact.parent().expect("artifacts dir")).expect("mkdir artifacts");
    std::fs::write(artifact, bytes).expect("write artifact");
    write_linux_artifact_receipt(artifact, LinuxWorkspaceTarget::X86_64Gnu.release_triple());
    std::fs::write(
        workspace_effigy_active_version_file(artifact),
        "v0.0.0-stale\n",
    )
    .expect("write version");
    if let Some(identity) = identity {
        std::fs::write(
            workspace_effigy_install_identity_file(artifact),
            format!("{identity}\n"),
        )
        .expect("write identity");
    }
}

fn task_invocation_detail(error: crate::runner::error::RunnerError) -> String {
    match error {
        crate::runner::error::RunnerError::TaskInvocation(detail) => detail,
        other => panic!("expected task invocation refusal, got {other:?}"),
    }
}

fn write_current_linux_artifact(artifact: &Path, bytes: &str, identity: &str) {
    write_linux_artifact(artifact, bytes, Some(identity));
    std::fs::write(
        workspace_effigy_active_version_file(artifact),
        effigy_core::build_info::active_version(),
    )
    .unwrap();
}

fn write_linux_artifact_receipt(artifact: &Path, triple: &str) {
    std::fs::write(
        workspace_artifact_receipt_path(artifact),
        format!("release_triple={triple}\ncompleted_at=2026-10-15T00:00:00Z\n"),
    )
    .expect("write receipt");
}

#[test]
fn linux_release_cache_is_current_only_when_identity_names_this_release() {
    let root = linux_artifact_fixture("release-cache");
    let cache = root.join("effigy-x86_64-unknown-linux-gnu");
    std::fs::write(&cache, "downloaded-bytes").expect("write cache");
    let release = workspace_effigy_release_install_identity();

    assert!(!linux_workspace_release_cache_is_current(&cache, &release));
    std::fs::write(
        workspace_effigy_install_identity_file(&cache),
        "release:v0.0.0\n",
    )
    .expect("write other identity");
    assert!(!linux_workspace_release_cache_is_current(&cache, &release));
    std::fs::write(
        workspace_effigy_install_identity_file(&cache),
        format!("{release}\n"),
    )
    .expect("write release identity");
    assert!(!linux_workspace_release_cache_is_current(&cache, &release));
    std::fs::write(
        workspace_effigy_active_version_file(&cache),
        effigy_core::build_info::active_version(),
    )
    .unwrap();
    assert!(linux_workspace_release_cache_is_current(&cache, &release));
}

#[test]
fn linux_workspace_release_url_matches_published_artifact_shape() {
    assert_eq!(
        linux_workspace_effigy_release_url(LinuxWorkspaceTarget::X86_64Gnu),
        format!(
            "https://github.com/inflatable-cookie/effigy/releases/download/v{}/effigy-x86_64-unknown-linux-gnu",
            env!("CARGO_PKG_VERSION")
        )
    );
    assert_eq!(
        linux_workspace_effigy_release_url(LinuxWorkspaceTarget::Aarch64Gnu),
        format!(
            "https://github.com/inflatable-cookie/effigy/releases/download/v{}/effigy-aarch64-unknown-linux-gnu",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn workspace_artifact_source_defaults_to_auto() {
    let _env = EnvGuard::set_many(&[(EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV, None)]);
    assert_eq!(
        configured_linux_workspace_artifact_source().expect("artifact source"),
        LinuxWorkspaceArtifactSource::Auto
    );
}

#[test]
fn workspace_artifact_source_accepts_download_aliases() {
    for value in ["download", "github", "release"] {
        let _env =
            EnvGuard::set_many(&[(EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV, Some(value.to_owned()))]);
        assert_eq!(
            configured_linux_workspace_artifact_source().expect("artifact source"),
            LinuxWorkspaceArtifactSource::Download
        );
    }
    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("weird".to_owned()),
    )]);
    let error = configured_linux_workspace_artifact_source().expect_err("unknown artifact source");
    assert_eq!(
        error.to_string(),
        format!(
            "{EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV} must be one of `auto`, `local`, or `download`; got `weird`"
        ));
}

#[test]
fn workspace_artifact_source_download_uses_cached_release_artifact() {
    let temp_home = std::env::temp_dir().join(format!(
        "effigy-workspace-artifact-source-home-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_home).expect("mkdir temp home");
    let _home = EnvGuard::set_many(&[("HOME", Some(temp_home.display().to_string()))]);

    let root = std::env::temp_dir().join(format!(
        "effigy-workspace-artifact-source-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    let cache_path =
        linux_workspace_effigy_cache_path(LinuxWorkspaceTarget::X86_64Gnu).expect("cache path");
    std::fs::create_dir_all(cache_path.parent().expect("cache parent"))
        .expect("mkdir cache parent");
    std::fs::write(&cache_path, "downloaded-artifact").expect("write cache artifact");
    let digest = crate::runner::workspace_client::context::sha256_text(b"downloaded-artifact");
    std::fs::write(
        workspace_artifact_receipt_path(&cache_path),
        format!(
            "release_triple=x86_64-unknown-linux-gnu\nsha256={}\n",
            digest.trim_start_matches("sha256:")
        ),
    )
    .expect("write the cached producer receipt; this fixture must never fetch a release");
    std::fs::write(
        workspace_effigy_install_identity_file(&cache_path),
        format!("{}\n", workspace_effigy_release_install_identity()),
    )
    .expect("write cache identity");
    std::fs::write(
        workspace_effigy_active_version_file(&cache_path),
        effigy_core::build_info::active_version(),
    )
    .unwrap();

    let _env = EnvGuard::set_many(&[(
        EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV,
        Some("download".to_owned()),
    )]);
    let host = ArtifactHost {
        binary: root.join("bin").join("effigy"),
        source: LinuxWorkspaceArtifactSource::Download,
        guest_override: None,
    };
    let bound =
        acquire_linux_workspace_effigy_artifact_with(&host, LinuxWorkspaceTarget::X86_64Gnu)
            .expect("resolve artifact");
    let artifact = bound.artifact;

    assert_eq!(artifact, cache_path);
    let active_version = workspace_effigy_active_version_file(&artifact);
    assert!(active_version.is_file());
    let contents = std::fs::read_to_string(active_version).expect("read active version");
    assert!(!contents.trim().is_empty());
    let install_identity = workspace_effigy_install_identity_file(&artifact);
    assert!(install_identity.is_file());
    let identity_contents =
        std::fs::read_to_string(install_identity).expect("read install identity");
    assert_eq!(
        identity_contents.trim(),
        workspace_effigy_release_install_identity()
    );
}

#[test]
fn workspace_linux_cache_path_is_versioned() {
    let temp_home = std::env::temp_dir().join(format!(
        "effigy-workspace-cache-home-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp_home).expect("mkdir temp home");
    let _home = EnvGuard::set_many(&[("HOME", Some(temp_home.display().to_string()))]);

    let cache_path =
        linux_workspace_effigy_cache_path(LinuxWorkspaceTarget::X86_64Gnu).expect("cache path");

    assert_eq!(
        cache_path,
        temp_home
            .join(".effigy/workspace-bin/linux/x86_64-unknown-linux-gnu")
            .join(format!("v{}", env!("CARGO_PKG_VERSION")))
            .join("effigy-x86_64-unknown-linux-gnu")
    );
}

#[test]
fn linux_workspace_target_maps_the_image_platform_and_libc() {
    let select = |machine: &str, libc: &str| {
        LinuxWorkspaceTarget::from_image(machine, libc).expect("selectable image")
    };
    assert_eq!(select("x86_64", "gnu"), LinuxWorkspaceTarget::X86_64Gnu);
    assert_eq!(select("amd64", "glibc"), LinuxWorkspaceTarget::X86_64Gnu);
    assert_eq!(select("aarch64", "gnu"), LinuxWorkspaceTarget::Aarch64Gnu);
    assert_eq!(select("arm64", "musl"), LinuxWorkspaceTarget::Aarch64Musl);
    assert_eq!(select("x86_64", "musl"), LinuxWorkspaceTarget::X86_64Musl);
    assert_eq!(
        LinuxWorkspaceTarget::X86_64Musl.release_triple(),
        "x86_64-unknown-linux-musl"
    );
    assert_ne!(
        LinuxWorkspaceTarget::X86_64Musl.cache_relative_dir(),
        LinuxWorkspaceTarget::X86_64Gnu.cache_relative_dir(),
        "a musl image never selects the glibc artifact"
    );

    // An image whose libc cannot be proven has no selectable artifact: an
    // artifact matches the image's C library, never a guess (§8.9).
    let error = LinuxWorkspaceTarget::from_image("x86_64", "")
        .expect_err("an unproven libc refuses")
        .to_string();
    assert!(error.contains("no provable C library"), "{error}");
    assert!(error.contains("effigy container up"));

    let error = LinuxWorkspaceTarget::from_image("ppc64le", "gnu")
        .expect_err("an unsupported platform refuses")
        .to_string();
    assert!(
        error.contains("has no pinned Linux guest artifact"),
        "{error}"
    );
}

#[test]
fn workspace_session_cleanup_matrix_stays_stable_for_direct_seeded_and_bootstrap_handoff_cases() {
    let standard_cases = [
        (
            "public-started",
            classify_interactive_session_ownership(
                InteractiveSessionIntent::PublicWorkspace,
                false,
                true,
            ),
            true,
        ),
        (
            "public-ready-adopted",
            classify_interactive_session_ownership(
                InteractiveSessionIntent::PublicWorkspace,
                true,
                true,
            ),
            false,
        ),
        (
            "public-routes-completed-here",
            classify_interactive_session_ownership(
                InteractiveSessionIntent::PublicWorkspace,
                true,
                false,
            ),
            true,
        ),
        (
            "seeded-started",
            classify_interactive_session_ownership(
                InteractiveSessionIntent::SeededTask,
                false,
                true,
            ),
            true,
        ),
        (
            "seeded-adopted",
            classify_interactive_session_ownership(
                InteractiveSessionIntent::SeededTask,
                true,
                false,
            ),
            false,
        ),
    ];

    for (label, ownership, expected_cleanup) in standard_cases {
        assert_eq!(
            should_shutdown_started_system(ownership, true),
            expected_cleanup,
            "unexpected cleanup policy for {label}"
        );
    }

    with_runtime_session_context(
        RuntimeSessionContext {
            public_workspace_cleanup: PublicWorkspaceCleanupOverride::ForceStopOnExit,
            ..RuntimeSessionContext::default()
        },
        || {
            let ownership = classify_workspace_session_ownership(
                InteractiveSessionIntent::PublicWorkspace,
                true,
                true,
                None,
            );
            assert!(
                should_shutdown_started_system(ownership, true),
                "bootstrap handoff should force stop-on-exit even for a ready adopted runtime"
            );
        },
    );
}

#[test]
fn explicit_workspace_cleanup_override_forces_stop_on_exit_without_thread_local_context() {
    for (label, intent) in [
        (
            "public workspace",
            InteractiveSessionIntent::PublicWorkspace,
        ),
        ("seeded task", InteractiveSessionIntent::SeededTask),
    ] {
        let ownership = classify_workspace_session_ownership(
            intent,
            true,
            true,
            Some(PublicWorkspaceCleanupOverride::ForceStopOnExit),
        );

        assert!(
            should_shutdown_started_system(ownership, true),
            "explicit bootstrap handoff override should stop {label} on exit"
        );
    }
}

#[test]
fn workspace_shell_exit_prompt_can_preserve_a_runtime_even_when_ownership_would_stop_it() {
    let cases = [
        ("preserve", false, Some(false), false),
        ("stop", true, Some(true), true),
        ("ownership fallback", true, None, false),
    ];
    for (label, owned, answer, expected) in cases {
        let ownership = classify_workspace_session_ownership(
            InteractiveSessionIntent::PublicWorkspace,
            owned,
            true,
            None,
        );
        assert_eq!(
            super::resolve_workspace_shell_exit_cleanup(ownership, true, answer),
            expected,
            "shell exit cleanup with {label} decision"
        );
    }
}

#[test]
fn effective_workspace_repo_override_falls_back_to_repo_root() {
    let repo_root = Path::new("/tmp/demo-repo");
    assert_eq!(
        effective_workspace_repo_override(repo_root, None),
        Some(repo_root.to_path_buf())
    );
    assert_eq!(
        effective_workspace_repo_override(repo_root, Some(PathBuf::from("/tmp/explicit"))),
        Some(PathBuf::from("/tmp/explicit"))
    );
}

#[test]
fn workspace_handoff_preparation_provisions_before_transition() {
    let repo_root = Path::new("/tmp/demo-repo");
    let policy = test_policy();
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));

    prepare_workspace_handoff_using(
        WorkspaceHandoffRequest {
            repo_root,
            policy: &policy,
            container_name: Some("web"),
            repo_override: Some(PathBuf::from("/tmp/demo-repo")),
            initial_command: Some("effigy dev"),
        },
        {
            let events = std::sync::Arc::clone(&events);
            move |repo_root, policy, container_name, repo_override| {
                events.lock().expect("events lock").push(format!(
                    "ensure-provisioning:{}:{}:{container_name:?}:{repo_override:?}",
                    repo_root.display(),
                    policy.name
                ));
                Ok(())
            }
        },
        {
            let events = std::sync::Arc::clone(&events);
            move |policy, initial_command| {
                events.lock().expect("events lock").push(format!(
                    "render-transition:{}:{initial_command:?}",
                    policy.name
                ));
                Ok(())
            }
        },
    )
    .expect("prepare workspace handoff");

    assert_eq!(
        *events.lock().expect("events lock"),
        vec![
            "ensure-provisioning:/tmp/demo-repo:stack:Some(\"web\"):Some(\"/tmp/demo-repo\")"
                .to_owned(),
            "render-transition:stack:Some(\"effigy dev\")".to_owned(),
        ]
    );
}

#[test]
fn workspace_handoff_preparation_preserves_explicit_repo_override() {
    let repo_root = std::path::Path::new("/tmp/demo-repo");
    let policy = test_policy();
    let captured = std::sync::Arc::new(std::sync::Mutex::new(None));
    let captured_clone = std::sync::Arc::clone(&captured);

    prepare_workspace_handoff_using(
        WorkspaceHandoffRequest {
            repo_root,
            policy: &policy,
            container_name: Some("web"),
            repo_override: Some(std::path::PathBuf::from("/tmp/cloned-target")),
            initial_command: Some("effigy dev"),
        },
        move |repo_root, policy, container_name, repo_override| {
            *captured_clone.lock().expect("capture lock") = Some((
                repo_root.to_path_buf(),
                policy.name.clone(),
                container_name.map(str::to_owned),
                repo_override,
            ));
            Ok(())
        },
        |_policy, _initial_command| Ok(()),
    )
    .expect("prepare workspace handoff");

    assert_eq!(
        *captured.lock().expect("capture lock"),
        Some((
            std::path::PathBuf::from("/tmp/demo-repo"),
            "stack".to_owned(),
            Some("web".to_owned()),
            Some(std::path::PathBuf::from("/tmp/cloned-target")),
        ))
    );
}

#[test]
fn workspace_effigy_staging_path_is_unique() {
    let first = render_workspace_effigy_staging_path();
    let second = render_workspace_effigy_staging_path();
    assert_ne!(first, second);
    assert!(first.starts_with("/tmp/effigy-host-"));
    assert!(second.starts_with("/tmp/effigy-host-"));
}

#[test]
fn workspace_effigy_active_version_reader_trims_and_ignores_missing_files() {
    let root = std::env::temp_dir().join(format!(
        "effigy-workspace-active-version-reader-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("mkdir root");
    let missing = root.join("missing.active-version");
    assert_eq!(
        read_trimmed_workspace_effigy_active_version(&missing).expect("missing version"),
        None
    );

    let present = root.join("effigy.active-version");
    std::fs::write(&present, "0.7.1\n").expect("write active version");
    assert_eq!(
        read_trimmed_workspace_effigy_active_version(&present).expect("present version"),
        Some("0.7.1".to_owned())
    );
}

/// Prepare consumes an already produced artifact: a same-version artifact with
/// the producer receipt for this target is current, and another version's
/// bytes are not (contract 052 §8.2, §8.9).
#[test]
fn a_produced_local_artifact_is_current_only_for_this_host_version() {
    let root = std::env::temp_dir().join(format!(
        "effigy-workspace-produced-artifact-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("mkdir artifact root");
    let artifact = root.join("effigy-x86_64-unknown-linux-gnu");
    std::fs::write(&artifact, "produced bytes").expect("write artifact");
    std::fs::write(
        workspace_effigy_active_version_file(&artifact),
        format!("{}\n", effigy_core::build_info::active_version()),
    )
    .expect("write version");
    std::fs::write(
        workspace_artifact_receipt_path(&artifact),
        "release_triple=x86_64-unknown-linux-gnu\nsha256=00\n",
    )
    .expect("write receipt");

    std::fs::write(
        workspace_effigy_install_identity_file(&artifact),
        "local:this-host\n",
    )
    .expect("write identity");
    assert!(linux_workspace_effigy_artifact_is_current(
        &artifact,
        LinuxWorkspaceTarget::X86_64Gnu,
        "local:this-host"
    ));

    std::fs::write(workspace_effigy_active_version_file(&artifact), "9.9.9\n")
        .expect("write stale version");
    assert!(
        !linux_workspace_effigy_artifact_is_current(
            &artifact,
            LinuxWorkspaceTarget::X86_64Gnu,
            "local:this-host"
        ),
        "another version's bytes are not this host's artifact"
    );
    let _ = std::fs::remove_dir_all(root);
}

// A failed stop returns the transition's error unchanged: it already names
// the layer that failed and why, so the workspace layer adds no failure
// line of its own (effigy#974). The environment crate pins that the
// backend's message survives the transition.

#[test]
fn local_artifact_receipts_remain_current_for_each_target() {
    let root = linux_artifact_fixture("parallel-target-receipts");
    let targets = [
        LinuxWorkspaceTarget::X86_64Gnu,
        LinuxWorkspaceTarget::Aarch64Gnu,
        LinuxWorkspaceTarget::X86_64Musl,
        LinuxWorkspaceTarget::Aarch64Musl,
    ];
    let mut artifacts = Vec::new();
    for target in targets {
        let artifact = root.join(target.cache_relative_dir()).join("effigy");
        write_current_linux_artifact(&artifact, target.release_triple(), "fixture-host");
        write_linux_artifact_receipt(&artifact, target.release_triple());
        artifacts.push((artifact, target));
    }
    for (artifact, target) in &artifacts {
        assert!(linux_workspace_effigy_artifact_is_current(
            artifact,
            *target,
            "fixture-host"
        ));
    }
    let (artifact, target) = &artifacts[0];
    std::fs::remove_file(workspace_artifact_receipt_path(artifact)).unwrap();
    assert!(
        !linux_workspace_effigy_artifact_is_current(artifact, *target, "fixture-host"),
        "an aggregate receipt cannot substitute for a missing target receipt"
    );
    for (artifact, target) in &artifacts[1..] {
        assert!(linux_workspace_effigy_artifact_is_current(
            artifact,
            *target,
            "fixture-host"
        ));
    }
}

mod live_progress_tests {
    use super::*;
    use effigy_ui::steps;
    use std::time::Duration;

    #[test]
    fn workspace_progress_contract_cases() {
        container_identity_evidence_stays_in_detailed_workspace_frames();
        download_frames_name_artifact_checksum_and_cache_waits();
    }

    fn container_identity_evidence_stays_in_detailed_workspace_frames() {
        let progress = WorkspaceOpProgress::start(false, PROBE_CONTAINER_IDENTITY, false);
        progress.update(|_| {
            ProgressFrame::new("probing workspace container identity")
                .detail_event("container `full-runtime-id`")
        });
        assert_eq!(
            progress.frame_at(Duration::from_secs(3)),
            "probing workspace container identity · 3s"
        );
        assert!(progress
            .source
            .as_ref()
            .unwrap()
            .detailed_frame_at(Duration::from_secs(3))
                == "probing workspace container identity; waiting for container identity probe; last: container `full-runtime-id`; 3s elapsed"
        );
        progress.finish_clear();
    }

    fn download_frames_name_artifact_checksum_and_cache_waits() {
        let ((), lines) = steps::capture_lines(|| {
            let url = "https://example.test/effigy-x86_64";
            let progress = WorkspaceOpProgress::start(false, format!("GET `{url}`"), false);
            progress.update(|_| ProgressFrame::new("downloading linux effigy `x86_64`"));
            assert_eq!(
                progress.frame_at(Duration::from_secs(3)),
                "downloading linux effigy `x86_64` · 3s"
            );
            progress.update(|_| {
                ProgressFrame::new("fetching linux effigy release checksum")
                    .waiting_for(format!("GET `{url}.sha256`"))
            });
            assert_eq!(
                progress.frame_at(Duration::from_secs(7)),
                "fetching linux effigy release checksum · 7s"
            );
            assert_eq!(
                progress
                    .source
                    .as_ref()
                    .unwrap()
                    .detailed_frame_at(Duration::from_secs(7)),
                format!(
                    "fetching linux effigy release checksum; waiting for GET `{url}.sha256`; 7s elapsed"
                )
            );
            progress.update(|_| {
                ProgressFrame::new("caching verified linux effigy artifact")
                    .waiting_for("write and rename `/cache/effigy.tmp`")
            });
            assert_eq!(progress
                .source
                .as_ref()
                .unwrap()
                .detailed_frame_at(Duration::from_secs(7)),
                "caching verified linux effigy artifact; waiting for write and rename `/cache/effigy.tmp`; 7s elapsed"
            );
            assert_eq!(
                progress
                    .source
                    .as_ref()
                    .unwrap()
                    .detailed_frame_at(Duration::from_secs(9)),
                "caching verified linux effigy artifact; waiting for write and rename `/cache/effigy.tmp`; 9s elapsed"
            );
            assert_eq!(
                progress.frame_at(Duration::from_secs(9)),
                "caching verified linux effigy artifact · 9s"
            );
            progress.finish_clear();
        });
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn shutdown_finishes_with_the_workspace_outcome() {
        let ((), lines) = steps::capture_lines(|| {
            WorkspaceOpProgress::start(false, PROBE_CONTAINER_DOWN, false)
                .succeed("workspace system app stopped");
        });
        assert_eq!(lines, vec!["✓ workspace system app stopped".to_owned()]);
    }

    #[test]
    fn a_blocked_identity_probe_names_the_exact_wait() {
        let ((), lines) = steps::capture_lines(|| {
            let progress = WorkspaceOpProgress::start(false, PROBE_CONTAINER_IDENTITY, false);
            progress.update(|_| ProgressFrame::new("probing workspace container identity"));
            assert_eq!(
                progress.frame_at(Duration::from_secs(8)),
                "probing workspace container identity · 8s"
            );
            progress.fail(
                "workspace identity changed during publication; run `effigy container up` on the host",
            );
        });
        assert_eq!(
            lines,
            vec![
                "✗ workspace identity changed during publication; run `effigy container up` on the host"
                    .to_owned()
            ]
        );
    }
}
