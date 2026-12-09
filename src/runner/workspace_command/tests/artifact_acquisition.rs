//! Production artifact acquisition: read-only co-located local lookup,
//! `EFFIGY_WORKSPACE_GUEST_BINARY` override, and authenticated GitHub Release
//! download for published binaries.
//!
//! Hosts and release bodies use private fixtures; one cold-cache case exercises
//! the real HTTP client against a local server populated by release-assets.sh.
//! No test builds a real artifact or reaches GitHub.

use super::{linux_artifact_fixture, write_linux_artifact};
use crate::contract_test_support::EnvGuard;
use crate::runner::workspace_client::context::{
    sha256_text, WorkspaceContainerIdentity, HOST_REPREPARE_COMMAND,
};
use crate::runner::workspace_command::artifact_acquisition::{
    acquire_linux_workspace_effigy_artifact_with, check_acquired_artifact,
    prepare_workspace_artifact_with, ArtifactHost,
};
use crate::runner::workspace_command::artifact_plan::{
    artifact_plan, co_located_guest_artifact_path, ArtifactPlan, LinuxWorkspaceArtifactSource,
    LinuxWorkspaceTarget,
};
use crate::runner::workspace_command::artifact_receipt::{
    read_trimmed_identity_file, verify_guest_artifact, workspace_artifact_receipt_path,
    workspace_effigy_active_version_file, workspace_effigy_install_identity_file,
    workspace_effigy_release_install_identity,
};
use crate::runner::workspace_command::artifact_release::{
    ensure_downloaded_linux_workspace_effigy_artifact, linux_workspace_effigy_cache_path,
    linux_workspace_effigy_release_url, RELEASE_FETCHES, RELEASE_FETCH_DELAY, RELEASE_FIXTURES,
    RELEASE_FIXTURE_BASE_URL,
};
use effigy_containers::EffectiveContainerPolicy;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const X86: LinuxWorkspaceTarget = LinuxWorkspaceTarget::X86_64Gnu;
const X86_ARTIFACT: &str = "effigy-x86_64-unknown-linux-gnu";

struct ReleaseBaseGuard;

impl ReleaseBaseGuard {
    fn set(url: String) -> Self {
        RELEASE_FIXTURE_BASE_URL.with(|base| *base.borrow_mut() = Some(url));
        Self
    }
}

impl Drop for ReleaseBaseGuard {
    fn drop(&mut self) {
        RELEASE_FIXTURE_BASE_URL.with(|base| *base.borrow_mut() = None);
    }
}

fn private_http_release_fixture(
    assets: BTreeMap<String, Vec<u8>>,
) -> (String, JoinHandle<Vec<String>>) {
    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind private HTTP fixture");
    listener
        .set_nonblocking(true)
        .expect("nonblocking fixture listener");
    let address = listener.local_addr().expect("fixture address");
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut requested = Vec::new();
        while requested.len() < 2 && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_nonblocking(false)
                        .expect("blocking HTTP request");
                    let remaining = deadline
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(1));
                    stream
                        .set_read_timeout(Some(remaining))
                        .expect("bounded request");
                    stream
                        .set_write_timeout(Some(remaining))
                        .expect("bounded response");
                    let mut request = Vec::new();
                    let mut chunk = [0_u8; 1024];
                    loop {
                        let count = stream.read(&mut chunk).expect("read fixture HTTP request");
                        request.extend_from_slice(&chunk[..count]);
                        if count == 0 || request.windows(4).any(|window| window == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let asset = String::from_utf8_lossy(&request)
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .and_then(|path| path.rsplit('/').next())
                        .unwrap_or_default()
                        .to_owned();
                    requested.push(asset.clone());
                    if let Some(body) = assets.get(&asset) {
                        write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .expect("write fixture response headers");
                        stream.write_all(body).expect("write fixture response body");
                    } else {
                        stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .expect("write fixture 404");
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("accept fixture HTTP request: {error}"),
            }
        }
        requested
    });
    (format!("http://{address}"), server)
}

fn generated_linux_release_assets() -> BTreeMap<String, Vec<u8>> {
    let _environment = crate::contract_test_support::lock_test();
    let fixture = effigy_test_support::Fixture::thread_lifetime("release-producer-http-")
        .expect("fresh release producer fixture");
    let artifacts = fixture.join("artifacts");
    std::fs::create_dir_all(&artifacts).expect("create artifact directory");
    let binaries: [(&str, &[u8]); 4] = [
        ("effigy-aarch64-apple-darwin", b"arm macOS fixture"),
        ("effigy-aarch64-unknown-linux-gnu", b"arm Linux fixture"),
        ("effigy-x86_64-apple-darwin", b"x86 macOS fixture"),
        (X86_ARTIFACT, b"x86 Linux release fixture"),
    ];
    for (name, contents) in binaries {
        std::fs::write(artifacts.join(name), contents).expect("write raw release fixture");
    }
    let producer = Command::new("bash")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release-assets.sh"))
        .arg("generate")
        .arg(&artifacts)
        .output()
        .expect("run maintained release checksum producer");
    assert!(
        producer.status.success(),
        "release asset generation failed: {}",
        String::from_utf8_lossy(&producer.stderr)
    );
    let mut assets = BTreeMap::new();
    assets.insert(
        X86_ARTIFACT.to_owned(),
        std::fs::read(artifacts.join(X86_ARTIFACT)).expect("read generated Linux binary"),
    );
    assets.insert(
        format!("{X86_ARTIFACT}.sha256"),
        std::fs::read(artifacts.join(format!("{X86_ARTIFACT}.sha256")))
            .expect("read generated Linux sidecar"),
    );
    assets
}

/// Writes an executable host at `path` that fails loudly if ever spawned.
fn host_at(path: &Path, body: &str) -> PathBuf {
    std::fs::create_dir_all(path.parent().expect("host parent")).expect("mkdir host dir");
    std::fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).expect("write host");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod host");
    }
    path.to_path_buf()
}

fn write_verified_guest(guest: &Path, target: LinuxWorkspaceTarget, bytes: &str) {
    std::fs::create_dir_all(guest.parent().expect("guest parent")).expect("mkdir guest dir");
    std::fs::write(guest, bytes).expect("write guest");
    std::fs::write(
        workspace_effigy_active_version_file(guest),
        format!("{}\n", effigy_core::build_info::active_version()),
    )
    .expect("write version");
    std::fs::write(
        workspace_artifact_receipt_path(guest),
        format!(
            "release_triple={}\nsha256={}\n",
            target.release_triple(),
            sha256_text(bytes.as_bytes()).trim_start_matches("sha256:")
        ),
    )
    .expect("write receipt");
}

fn release_world(label: &str) -> (PathBuf, PathBuf, ArtifactHost) {
    let base = effigy_test_support::Fixture::thread_lifetime(&format!("artifact-acq-{label}-"))
        .expect("fresh artifact acquisition fixture");
    let app = base.join("app");
    std::fs::create_dir_all(&app).expect("mkdir app");
    let binary = host_at(&app.join("bin").join("effigy"), "exit 91");
    let host = ArtifactHost {
        binary,
        source: LinuxWorkspaceArtifactSource::Auto,
        guest_override: None,
    };
    (base, app, host)
}

fn home_guard(base: &Path) -> EnvGuard {
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("mkdir home");
    EnvGuard::set_many(&[("HOME", Some(home.display().to_string()))])
}

fn write_release_cache(cache: &Path, bytes: &str) {
    std::fs::create_dir_all(cache.parent().expect("cache parent")).expect("mkdir cache");
    std::fs::write(cache, bytes).expect("write cache bytes");
    let digest = sha256_text(bytes.as_bytes());
    std::fs::write(
        workspace_artifact_receipt_path(cache),
        format!(
            "release_triple={}\nsha256={}\nbuild_kind=release-download\n",
            X86.release_triple(),
            digest.trim_start_matches("sha256:")
        ),
    )
    .expect("write release receipt");
    std::fs::write(
        workspace_effigy_install_identity_file(cache),
        format!("{}\n", workspace_effigy_release_install_identity()),
    )
    .expect("write release identity");
    std::fs::write(
        workspace_effigy_active_version_file(cache),
        effigy_core::build_info::active_version(),
    )
    .expect("write release version");
}

#[test]
fn co_located_guest_resolves_read_only_with_zero_spawns_for_local_builds() {
    for rel in [".local-install/bin/effigy", "target/debug/effigy"] {
        let root = linux_artifact_fixture("co-located-local");
        let binary = host_at(&root.join(rel), "touch spawned.marker\nexit 91");
        let guest = co_located_guest_artifact_path(&binary, X86).expect("co-located path");
        write_verified_guest(&guest, X86, "verified guest bytes");

        let host = ArtifactHost {
            binary: binary.clone(),
            source: LinuxWorkspaceArtifactSource::Auto,
            guest_override: None,
        };
        let acquired = acquire_linux_workspace_effigy_artifact_with(&host, X86)
            .expect("co-located guest verifies without spawning");
        assert_eq!(acquired.artifact, guest);
        assert_eq!(acquired.target, X86);
        assert!(!root.join("spawned.marker").exists());
        check_acquired_artifact(&acquired, X86).expect("reverify guest");
        assert!(!workspace_effigy_install_identity_file(&guest).exists());
    }
}

#[test]
fn missing_or_stale_co_located_guest_fails_fast_with_install_local_guidance() {
    let root = linux_artifact_fixture("co-located-missing");
    let binary = host_at(&root.join(".local-install/bin/effigy"), "exit 91");
    let guest = co_located_guest_artifact_path(&binary, X86).expect("co-located path");
    let host = ArtifactHost {
        binary,
        source: LinuxWorkspaceArtifactSource::Auto,
        guest_override: None,
    };

    // Missing co-located guest fails fast with install:local guidance.
    let err = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect_err("missing co-located guest must fail fast")
        .to_string();
    assert!(err.contains("effigy install:local"), "{err}");
    assert!(
        err.contains(
            "EFFIGY_INSTALL_LINUX_TARGETS=x86_64-unknown-linux-gnu effigy install:local:linux"
        ),
        "{err}"
    );

    // Stale version fails fast with install:local guidance.
    write_verified_guest(&guest, X86, "guest bytes");
    std::fs::write(
        workspace_effigy_active_version_file(&guest),
        "v0.0.0-stale\n",
    )
    .unwrap();
    let err = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect_err("stale version must fail fast")
        .to_string();
    assert!(err.contains("effigy install:local"), "{err}");
    assert!(err.contains("v0.0.0-stale"), "{err}");

    // Wrong target receipt fails fast.
    write_verified_guest(&guest, LinuxWorkspaceTarget::Aarch64Gnu, "guest bytes");
    let err = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect_err("wrong target must fail fast")
        .to_string();
    assert!(err.contains("effigy install:local"), "{err}");

    // Tampered bytes fail fast.
    write_verified_guest(&guest, X86, "guest bytes");
    std::fs::write(&guest, "tampered bytes").unwrap();
    let err = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect_err("tampered bytes must fail fast")
        .to_string();
    assert!(err.contains("effigy install:local"), "{err}");
}

#[test]
fn explicit_guest_binary_override_verifies_and_rejects_invalid_artifacts() {
    let root = linux_artifact_fixture("guest-override");
    let binary = host_at(&root.join("bin/effigy"), "exit 91");
    let custom_guest = root.join("custom/effigy-linux");
    write_verified_guest(&custom_guest, X86, "override guest bytes");

    let host = ArtifactHost {
        binary: binary.clone(),
        source: LinuxWorkspaceArtifactSource::Auto,
        guest_override: Some(custom_guest.clone()),
    };
    let acquired = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect("verified override succeeds");
    assert_eq!(acquired.artifact, custom_guest);
    check_acquired_artifact(&acquired, X86).expect("reverify override");

    // Wrong digest fails.
    std::fs::write(&custom_guest, "tampered").unwrap();
    let err = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect_err("tampered override must fail")
        .to_string();
    assert!(err.contains("EFFIGY_WORKSPACE_GUEST_BINARY"), "{err}");

    // Wrong version fails.
    write_verified_guest(&custom_guest, X86, "override guest bytes");
    std::fs::write(
        workspace_effigy_active_version_file(&custom_guest),
        "v0.0.0-wrong\n",
    )
    .unwrap();
    let err = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect_err("wrong-version override must fail")
        .to_string();
    assert!(err.contains("EFFIGY_WORKSPACE_GUEST_BINARY"), "{err}");

    // Download source cannot be combined with explicit override.
    let download_host = ArtifactHost {
        binary,
        source: LinuxWorkspaceArtifactSource::Download,
        guest_override: Some(custom_guest),
    };
    let err = acquire_linux_workspace_effigy_artifact_with(&download_host, X86)
        .expect_err("download + override must fail")
        .to_string();
    assert!(err.contains("EFFIGY_WORKSPACE_GUEST_BINARY"), "{err}");
}

#[test]
fn explicit_source_policies_follow_host_provenance() {
    let root = linux_artifact_fixture("policy-dev");
    let dev = host_at(&root.join(".local-install/bin/effigy"), "exit 91");
    let expected_guest = co_located_guest_artifact_path(&dev, X86).expect("co-located path");
    assert_eq!(
        artifact_plan(&dev, LinuxWorkspaceArtifactSource::Auto, None, X86).expect("auto"),
        ArtifactPlan::CoLocated(expected_guest.clone())
    );
    assert_eq!(
        artifact_plan(&dev, LinuxWorkspaceArtifactSource::Local, None, X86).expect("local"),
        ArtifactPlan::CoLocated(expected_guest)
    );
    let refused = artifact_plan(&dev, LinuxWorkspaceArtifactSource::Download, None, X86)
        .expect_err("a local build never substitutes the published release");
    assert!(refused.to_string().contains("download"), "{refused}");

    let (base, _app, release) = release_world("policy-release");
    assert_eq!(
        artifact_plan(
            &release.binary,
            LinuxWorkspaceArtifactSource::Auto,
            None,
            X86
        )
        .expect("auto release"),
        ArtifactPlan::Download
    );
    assert_eq!(
        artifact_plan(
            &release.binary,
            LinuxWorkspaceArtifactSource::Download,
            None,
            X86
        )
        .expect("download release"),
        ArtifactPlan::Download
    );
    assert_eq!(
        artifact_plan(
            &release.binary,
            LinuxWorkspaceArtifactSource::Local,
            None,
            X86
        )
        .expect("local forces co-located"),
        ArtifactPlan::CoLocated(
            co_located_guest_artifact_path(&release.binary, X86).expect("co-located")
        )
    );

    // A `+local.` stamped host binary selects CoLocated under Auto and refuses Download.
    let stamped = host_at(&base.join("loose/bin/effigy"), "exit 91");
    std::fs::write(
        workspace_effigy_active_version_file(&stamped),
        "v0.15.0+local.abc1234\n",
    )
    .expect("write stamp");
    assert_eq!(
        artifact_plan(&stamped, LinuxWorkspaceArtifactSource::Auto, None, X86).expect("stamped"),
        ArtifactPlan::CoLocated(co_located_guest_artifact_path(&stamped, X86).expect("co-located"))
    );
    artifact_plan(&stamped, LinuxWorkspaceArtifactSource::Download, None, X86)
        .expect_err("a stamped local build refuses download");
}

#[test]
fn a_release_host_on_a_cold_cache_downloads_the_exact_target() {
    let (base, _app, host) = release_world("cold");
    let _home = home_guard(&base);
    let bytes = "published-release-bytes";
    let url = linux_workspace_effigy_release_url(X86);
    let digest = sha256_text(bytes.as_bytes());
    RELEASE_FIXTURES.with(|fixtures| {
        let mut fixtures = fixtures.borrow_mut();
        fixtures.insert(url.clone(), bytes.as_bytes().to_vec());
        fixtures.insert(
            format!("{url}.sha256"),
            format!("{}  {X86_ARTIFACT}\n", digest.trim_start_matches("sha256:")).into_bytes(),
        );
    });

    let bound = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect("a release host downloads its matching asset");

    let cache = linux_workspace_effigy_cache_path(X86).expect("cache path");
    assert_eq!(bound.artifact, cache);
    assert_eq!(
        bound.install_identity,
        workspace_effigy_release_install_identity()
    );
    assert_eq!(
        std::fs::read_to_string(&cache).expect("cached bytes"),
        bytes
    );
    verify_guest_artifact(&cache, X86).expect("cache is authenticated by its receipt");
}

#[test]
fn cold_release_acquisition_consumes_the_publisher_sidecar_over_private_http() {
    let (base, _app, host) = release_world("publisher-consumer-http");
    let _home = home_guard(&base);
    let (base_url, server) = private_http_release_fixture(generated_linux_release_assets());
    let _release_base = ReleaseBaseGuard::set(base_url);
    RELEASE_FETCHES.with(|fetches| fetches.set(0));

    let first = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect("cold-cache release host downloads its published binary");
    assert_eq!(
        first.install_identity,
        workspace_effigy_release_install_identity()
    );
    assert_eq!(
        read_trimmed_identity_file(&workspace_effigy_active_version_file(&first.artifact))
            .as_deref(),
        Some(effigy_core::build_info::active_version().as_str()),
        "the acquired release artifact carries the host version"
    );
    assert_eq!(
        std::fs::read(&first.artifact).expect("cached release bytes"),
        b"x86 Linux release fixture"
    );
    verify_guest_artifact(&first.artifact, X86).expect("downloaded bytes have a valid receipt");

    let reused = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect("the authenticated release cache is reused");
    assert_eq!(reused, first, "cache reuse preserves release identity");
    assert_eq!(RELEASE_FETCHES.with(std::cell::Cell::get), 1);
    assert_eq!(
        server.join().expect("private HTTP fixture server exits"),
        vec![X86_ARTIFACT.to_owned(), format!("{X86_ARTIFACT}.sha256")]
    );
}

#[test]
fn release_acquisition_refuses_corrupt_or_missing_sidecars_over_private_http() {
    for (case, expected_refusal) in [
        (
            "bad-digest",
            "refusing to install bytes the release does not name",
        ),
        (
            "wrong-name",
            "does not name `effigy-x86_64-unknown-linux-gnu` with a lowercase SHA-256 digest",
        ),
        ("bad-format", "does not use the release sidecar format"),
        ("missing", "the release publishes no checksum"),
        ("empty", "is not one newline-terminated asset line"),
    ] {
        let mut assets = generated_linux_release_assets();
        let sidecar_name = format!("{X86_ARTIFACT}.sha256");
        match case {
            "bad-digest" => {
                assets.insert(
                    sidecar_name.clone(),
                    format!("{}  {X86_ARTIFACT}\n", "0".repeat(64)).into_bytes(),
                );
            }
            "wrong-name" => {
                let digest = sha256_text(b"x86 Linux release fixture");
                assets.insert(
                    sidecar_name.clone(),
                    format!("{}  wrong-name\n", digest.trim_start_matches("sha256:")).into_bytes(),
                );
            }
            "bad-format" => {
                let digest = sha256_text(b"x86 Linux release fixture");
                assets.insert(
                    sidecar_name.clone(),
                    format!("{} {X86_ARTIFACT}\n", digest.trim_start_matches("sha256:"))
                        .into_bytes(),
                );
            }
            "missing" => {
                assets.remove(&sidecar_name);
            }
            "empty" => {
                assets.insert(sidecar_name, Vec::new());
            }
            _ => unreachable!(),
        }
        let (base, _app, host) = release_world(&format!("http-{case}"));
        let _home = home_guard(&base);
        let (base_url, server) = private_http_release_fixture(assets);
        let _release_base = ReleaseBaseGuard::set(base_url);

        let error = acquire_linux_workspace_effigy_artifact_with(&host, X86)
            .expect_err("an unauthenticated release body is refused");
        let error = error.to_string();
        assert!(error.contains(expected_refusal), "{case}: {error}");
        assert!(
            !linux_workspace_effigy_cache_path(X86)
                .expect("cache path")
                .exists(),
            "a refused download publishes no cache"
        );
        assert_eq!(
            server.join().expect("private HTTP fixture server exits"),
            vec![X86_ARTIFACT.to_owned(), format!("{X86_ARTIFACT}.sha256")],
            "each refusal fetches only the artifact and its checksum"
        );
    }
}

#[test]
fn a_valid_release_cache_is_reused_without_fetching() {
    let (base, _app, host) = release_world("cache-hit");
    let _home = home_guard(&base);
    let cache = linux_workspace_effigy_cache_path(X86).expect("cache path");
    write_release_cache(&cache, "cached-release-bytes");
    RELEASE_FIXTURES.with(|fixtures| fixtures.borrow_mut().clear());

    let bound = acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect("a verified cache is reused; a fetch would fail with no fixture");

    assert_eq!(bound.artifact, cache);
    assert_eq!(
        std::fs::read_to_string(&cache).expect("cached bytes"),
        "cached-release-bytes"
    );
}

#[test]
fn a_release_cache_with_a_bad_checksum_publishes_nothing() {
    let (base, _app, host) = release_world("bad-checksum");
    let _home = home_guard(&base);
    let url = linux_workspace_effigy_release_url(X86);
    RELEASE_FIXTURES.with(|fixtures| {
        let mut fixtures = fixtures.borrow_mut();
        fixtures.insert(url.clone(), b"tampered-bytes".to_vec());
        fixtures.insert(
            format!("{url}.sha256"),
            format!("{}\n", "0".repeat(64)).into_bytes(),
        );
    });

    acquire_linux_workspace_effigy_artifact_with(&host, X86)
        .expect_err("bytes the release does not name are refused");
    let cache = linux_workspace_effigy_cache_path(X86).expect("cache path");
    assert!(
        !cache.exists(),
        "a refused download never reaches the cache"
    );
    assert!(!workspace_artifact_receipt_path(&cache).exists());
}

const CONTAINER_MODE_MANIFEST: &str = r#"
[containers.web]
primary_service = "app"
working_dir = "/workspace"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
"#;

const HYBRID_MANIFEST: &str = r#"
[containers.web]
primary_service = "app"
"#;

fn repo_with_manifest(label: &str, manifest: &str) -> PathBuf {
    let repo = linux_artifact_fixture(label);
    std::fs::write(repo.join("effigy.toml"), manifest).expect("write manifest");
    repo
}

fn web_policy(repo: &Path) -> EffectiveContainerPolicy {
    let mut policy = crate::runner::test_support::effective_container_policy(
        "web",
        "demo-web",
        "app",
        repo.join("compose.yml"),
    );
    policy.repo_root = repo.to_path_buf();
    policy.workspace_user = Some("dev".to_owned());
    policy.workspace_home = Some("/home/dev".to_owned());
    policy
}

fn probed_image(platform: &str, libc: &str) -> WorkspaceContainerIdentity {
    WorkspaceContainerIdentity {
        container_id: "a".repeat(64),
        vm_boot_id: "boot-fixture".to_owned(),
        platform: platform.to_owned(),
        libc: libc.to_owned(),
    }
}

#[test]
fn prepare_for_a_hybrid_environment_never_probes() {
    let repo = repo_with_manifest("prepare-hybrid", HYBRID_MANIFEST);
    let host = ArtifactHost {
        binary: host_at(&repo.join(".local-install/bin/effigy"), "exit 91"),
        source: LinuxWorkspaceArtifactSource::Auto,
        guest_override: None,
    };
    let probed = std::cell::Cell::new(false);

    let prepared = prepare_workspace_artifact_with(&repo, &web_policy(&repo), &host, || {
        probed.set(true);
        Ok(probed_image("x86_64", "gnu"))
    })
    .expect("a hybrid environment prepares nothing");

    assert_eq!(prepared, None);
    assert!(
        !probed.get(),
        "no guest identity is probed without a declared workspace"
    );
}

#[test]
fn prepare_looks_up_the_co_located_family_the_probed_image_declares() {
    let repo = repo_with_manifest("prepare-family", CONTAINER_MODE_MANIFEST);
    let binary = host_at(&repo.join(".local-install/bin/effigy"), "exit 91");
    let x86_guest = co_located_guest_artifact_path(&binary, X86).unwrap();
    let musl_guest =
        co_located_guest_artifact_path(&binary, LinuxWorkspaceTarget::Aarch64Musl).unwrap();
    write_verified_guest(&x86_guest, X86, "x86 guest");
    write_verified_guest(&musl_guest, LinuxWorkspaceTarget::Aarch64Musl, "musl guest");

    let host = ArtifactHost {
        binary,
        source: LinuxWorkspaceArtifactSource::Auto,
        guest_override: None,
    };
    let policy = web_policy(&repo);

    let x86 = prepare_workspace_artifact_with(&repo, &policy, &host, || {
        Ok(probed_image("x86_64", "gnu"))
    })
    .expect("prepare for a glibc x86_64 image")
    .expect("a container-mode workspace acquires its artifact");
    assert_eq!(x86.target, X86);
    assert_eq!(x86.artifact, x86_guest);
    verify_guest_artifact(&x86.artifact, X86).expect("acquired bytes are authenticated");

    let musl = prepare_workspace_artifact_with(&repo, &policy, &host, || {
        Ok(probed_image("aarch64", "musl"))
    })
    .expect("prepare for a musl aarch64 image")
    .expect("a container-mode workspace acquires its artifact");
    assert_eq!(musl.target, LinuxWorkspaceTarget::Aarch64Musl);
    assert_eq!(musl.artifact, musl_guest);
}

#[test]
fn prepare_refuses_an_image_without_a_provable_libc() {
    let repo = repo_with_manifest("prepare-libc", CONTAINER_MODE_MANIFEST);
    let host = ArtifactHost {
        binary: host_at(&repo.join(".local-install/bin/effigy"), "exit 91"),
        source: LinuxWorkspaceArtifactSource::Auto,
        guest_override: None,
    };

    let error = prepare_workspace_artifact_with(&repo, &web_policy(&repo), &host, || {
        Ok(probed_image("x86_64", ""))
    })
    .expect_err("an unprovable libc has no artifact to match");

    assert_eq!(
        error.to_string(),
        format!(
            "the workspace container image reports no provable C library (``), so no guest artifact can be proven to run in it; an artifact matches the image's libc, never a guess. Run `{HOST_REPREPARE_COMMAND}` with an image that ships a glibc or musl loader"
        )
    );
}

#[test]
fn prepare_on_a_release_host_downloads_the_probed_family() {
    let (base, repo, host) = release_world("prepare-release");
    std::fs::write(repo.join("effigy.toml"), CONTAINER_MODE_MANIFEST).expect("manifest");
    let _home = home_guard(&base);
    let bytes = "released-musl-bytes";
    let url = linux_workspace_effigy_release_url(LinuxWorkspaceTarget::Aarch64Musl);
    let digest = sha256_text(bytes.as_bytes());
    RELEASE_FIXTURES.with(|fixtures| {
        let mut fixtures = fixtures.borrow_mut();
        fixtures.insert(url.clone(), bytes.as_bytes().to_vec());
        fixtures.insert(
            format!("{url}.sha256"),
            format!(
                "{}  effigy-aarch64-unknown-linux-musl\n",
                digest.trim_start_matches("sha256:")
            )
            .into_bytes(),
        );
    });

    let prepared = prepare_workspace_artifact_with(&repo, &web_policy(&repo), &host, || {
        Ok(probed_image("aarch64", "musl"))
    })
    .expect("a release host prepares its probed family")
    .expect("a container-mode workspace acquires its artifact");

    assert_eq!(prepared.target, LinuxWorkspaceTarget::Aarch64Musl);
    assert_eq!(
        prepared.install_identity,
        workspace_effigy_release_install_identity()
    );
}

#[test]
fn publication_consumes_only_the_family_and_verified_bytes_it_acquired() {
    let repo = repo_with_manifest("publish-check", CONTAINER_MODE_MANIFEST);
    let binary = host_at(&repo.join(".local-install/bin/effigy"), "exit 91");
    let guest = co_located_guest_artifact_path(&binary, X86).unwrap();
    write_verified_guest(&guest, X86, "verified guest");
    let host = ArtifactHost {
        binary,
        source: LinuxWorkspaceArtifactSource::Auto,
        guest_override: None,
    };
    let prepared = prepare_workspace_artifact_with(&repo, &web_policy(&repo), &host, || {
        Ok(probed_image("x86_64", "gnu"))
    })
    .expect("prepare")
    .expect("acquired");

    check_acquired_artifact(&prepared, X86).expect("the acquired family publishes");
    check_acquired_artifact(&prepared, LinuxWorkspaceTarget::Aarch64Musl)
        .expect_err("an image that changed family after preparation is refused");

    std::fs::write(&guest, "tampered after prepare").expect("tamper guest");
    check_acquired_artifact(&prepared, X86)
        .expect_err("tampered co-located bytes are refused before publication");
}

#[test]
fn concurrent_release_downloads_share_one_fetch() {
    let (base, _app, _host) = release_world("download-once");
    let _home = home_guard(&base);
    let url = linux_workspace_effigy_release_url(X86);
    let bytes = "shared-release-bytes";
    let digest = sha256_text(bytes.as_bytes());
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let handles = (0..2)
        .map(|_| {
            let (url, barrier) = (url.clone(), barrier.clone());
            let checksum = format!("{}  {X86_ARTIFACT}\n", digest.trim_start_matches("sha256:"));
            std::thread::spawn(move || {
                RELEASE_FIXTURES.with(|fixtures| {
                    let mut fixtures = fixtures.borrow_mut();
                    fixtures.insert(url.clone(), bytes.as_bytes().to_vec());
                    fixtures.insert(format!("{url}.sha256"), checksum.into_bytes());
                });
                RELEASE_FETCH_DELAY.with(|delay| delay.set(std::time::Duration::from_millis(300)));
                barrier.wait();
                let path = ensure_downloaded_linux_workspace_effigy_artifact(X86);
                (path, RELEASE_FETCHES.with(std::cell::Cell::get))
            })
        })
        .collect::<Vec<_>>();
    let results = handles
        .into_iter()
        .map(|handle| handle.join().expect("download thread"))
        .collect::<Vec<_>>();

    let cache = linux_workspace_effigy_cache_path(X86).expect("cache path");
    for (path, _) in &results {
        assert_eq!(path.as_ref().expect("both callers are satisfied"), &cache);
    }
    let fetches: usize = results.iter().map(|(_, fetches)| fetches).sum();
    assert_eq!(
        fetches, 1,
        "one caller fetches; the other reuses the verified cache"
    );
    verify_guest_artifact(&cache, X86).expect("the single published cache verifies");
    assert_eq!(
        std::fs::read(&cache).expect("verified cache bytes"),
        bytes.as_bytes()
    );
}

#[test]
fn unverified_co_located_guest_is_rejected_without_writing_identity() {
    let root = linux_artifact_fixture("co-located-unverified");
    let binary = host_at(&root.join("bin/effigy"), "exit 91");
    let guest = root.join("bin/guest/x86_64-unknown-linux-gnu/effigy");
    write_linux_artifact(&guest, "guest bytes", None);
    let host = ArtifactHost {
        binary,
        source: LinuxWorkspaceArtifactSource::Local,
        guest_override: None,
    };
    assert!(acquire_linux_workspace_effigy_artifact_with(&host, X86).is_err());
    assert!(!workspace_effigy_install_identity_file(&guest).exists());
}
