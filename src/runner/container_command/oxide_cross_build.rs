//! Linux workspace artifact builds through Oxide cross-compilation.
//!
//! After native placement, a gnu Linux artifact is built by Oxide before the
//! Colima container fallback. The remote tier runs on a Barge machine that
//! advertises the cross label and is enabled by default, which needs Oxide
//! 0.9.1 or newer there; `EFFIGY_OXIDE_REMOTE_CROSS=0` opts out. The local tier
//! runs with the zig toolchain. Both publish through the same verification the
//! native builder uses.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use effigy_containers::{EffectiveContainerPolicy, ARTIFACT_BINARY_CAP_BYTES};
use serde::Deserialize;
use time::format_description::well_known::Rfc3339;

use crate::runner::error::RunnerError;
use crate::runner::workspace_command::provisioning;

use super::barge_lifecycle;
use super::workspace_artifact_source;

/// The glibc floor every Oxide cross-built gnu artifact targets.
pub(in crate::runner) const GLIBC_FLOOR: &str = "2.35";
const PROGRAM_ENV: &str = "EFFIGY_OXIDE_BIN";
const REMOTE_CROSS_ENV: &str = "EFFIGY_OXIDE_REMOTE_CROSS";
const TARGETS_SCHEMA: &str = "oxide.targets/1";

/// What the Oxide tiers did for one build.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::runner) enum Outcome {
    /// An Oxide tier built and published the artifact.
    Published,
    /// No Oxide tier applied; the container builder runs instead.
    NotPlaced,
}

/// The Barge cross label for a gnu Linux triple. Other triples, musl included,
/// have no Oxide cross route.
pub(in crate::runner) fn cross_label(triple: &str) -> Option<String> {
    let arch = triple.strip_suffix("-unknown-linux-gnu")?;
    matches!(arch, "aarch64" | "x86_64").then(|| format!("cross-{arch}-gnu"))
}

/// Whether Oxide may build `triple` for this invocation. The escapes and the
/// container test fixtures keep their own route, and nothing here spawns a
/// process: the tiers probe `oxide` themselves.
pub(in crate::runner) fn eligible(triple: &str) -> bool {
    cross_label(triple).is_some() && !excluded(|name| std::env::var(name).ok())
}

pub(super) fn excluded(lookup: impl Fn(&str) -> Option<String>) -> bool {
    lookup("EFFIGY_OXIDE_ESCAPE").as_deref() == Some("cargo")
        || lookup("EFFIGY_WORKSPACE_ARTIFACT_BUILDER").as_deref() == Some("container")
        || lookup("EFFIGY_TEST_CONTAINERS_HOME").is_some()
        || lookup("EFFIGY_TEST_COLIMA_ARGS_FILE").is_some()
}

/// The remote tier is on by default now that Barge machines run an Oxide that
/// carries remote cross-builds (0.9.1 or newer); only the exact value `0`
/// opts out. A missing machine, offline Barge or older remote Oxide still
/// falls through to the local tier rather than failing the build.
pub(super) fn remote_enabled(value: Option<&str>) -> bool {
    value != Some("0")
}

fn program() -> OsString {
    std::env::var_os(PROGRAM_ENV)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("oxide"))
}

#[derive(Deserialize)]
struct TargetsReport {
    schema: String,
    zigbuild: Zigbuild,
}

#[derive(Deserialize)]
struct Zigbuild {
    available: bool,
    targets: Vec<String>,
}

/// Whether `oxide targets --json` reports `triple` ready for a zig cross-build.
/// A report of another schema, or no JSON at all, is an error.
pub(super) fn targets_ready(stdout: &str, triple: &str) -> Result<bool, String> {
    let report: TargetsReport =
        serde_json::from_str(stdout).map_err(|error| format!("invalid JSON: {error}"))?;
    if report.schema != TARGETS_SCHEMA {
        return Err(format!("unexpected schema `{}`", report.schema));
    }
    Ok(report.zigbuild.available
        && report
            .zigbuild
            .targets
            .iter()
            .any(|target| target == triple))
}

/// The targets report, or `None` when `oxide` is absent or refuses it.
fn probe_targets(program: &OsStr, repo_root: &Path) -> Option<String> {
    let output = Command::new(program)
        .args(["targets", "--json"])
        .current_dir(repo_root)
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn oxide_build(
    program: &OsStr,
    repo_root: &Path,
    triple: &str,
    platform: Option<&str>,
) -> Result<(), RunnerError> {
    // Oxide's own environment (OXIDE_POOL and the rest) is inherited unchanged;
    // `--target-dir` is refused by Oxide, so the output stays Oxide's.
    let mut command = Command::new(program);
    command.args([
        "build",
        "--release",
        "--bin",
        "effigy",
        "--target",
        triple,
        "--glibc",
        GLIBC_FLOOR,
    ]);
    if let Some(platform) = platform {
        command.args(["--platform", platform]);
    }
    let status = command.current_dir(repo_root).status().map_err(|error| {
        RunnerError::task_invocation(format!("cannot start oxide build: {error}"))
    })?;
    if status.success() {
        Ok(())
    } else {
        Err(RunnerError::task_invocation(format!(
            "oxide build exited with {status}"
        )))
    }
}

/// Read one regular file no larger than `cap`, bounded so a file that grows
/// during the read is refused rather than held whole.
fn read_capped(path: &Path, cap: u64) -> Result<Vec<u8>, RunnerError> {
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        RunnerError::task_invocation(format!(
            "cannot inspect Oxide artifact `{}`: {error}",
            path.display()
        ))
    })?;
    if !metadata.file_type().is_file() || metadata.len() > cap {
        return Err(RunnerError::task_invocation(format!(
            "Oxide artifact `{}` is not a regular file within its {cap}-byte cap",
            path.display()
        )));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(cap + 1).read_to_end(&mut bytes))
        .map_err(|error| {
            RunnerError::task_invocation(format!(
                "cannot read Oxide artifact `{}`: {error}",
                path.display()
            ))
        })?;
    if bytes.len() as u64 > cap {
        return Err(RunnerError::task_invocation(format!(
            "Oxide artifact `{}` exceeds its cap",
            path.display()
        )));
    }
    Ok(bytes)
}

/// One Oxide build plus the verification `build_native` applies: the source
/// closure and host identity are captured before the build and must be
/// unchanged after it, and only then is the binary published with its
/// receipt and version sidecar.
fn build_and_publish(
    program: &OsStr,
    repo_root: &Path,
    triple: &str,
    platform: Option<&str>,
    check_interruption: &dyn Fn() -> Result<(), RunnerError>,
) -> Result<(), RunnerError> {
    let host_binary = std::env::current_exe().map_err(RunnerError::Cwd)?;
    let identity = provisioning::local_artifact_identity(&host_binary, repo_root)?;
    let source_digest = workspace_artifact_source::workspace_source_digest(repo_root)?;
    oxide_build(program, repo_root, triple, platform)?;
    check_interruption()?;
    if workspace_artifact_source::workspace_source_digest(repo_root)? != source_digest {
        return Err(RunnerError::task_invocation(
            "workspace artifact source changed during the build; no artifact published",
        ));
    }
    if provisioning::local_artifact_identity(&host_binary, repo_root)? != identity {
        return Err(RunnerError::task_invocation(
            "workspace artifact host identity changed during the build; no artifact published",
        ));
    }
    let binary_path = repo_root
        .join("target")
        .join(triple)
        .join("release")
        .join("effigy");
    let binary = read_capped(&binary_path, ARTIFACT_BINARY_CAP_BYTES)?;
    let completed_at = time::OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .map_err(|error| {
            RunnerError::task_invocation(format!("cannot stamp the receipt: {error}"))
        })?;
    let active_version = effigy_core::build_info::active_version();
    let receipt = format!(
        "binary={}\nrelease_triple={triple}\nsha256={}\nbuild_kind=workspace-artifact\ncompleted_at={completed_at}\nsource_closure_sha256={source_digest}\n",
        binary_path.display(),
        effigy_core::git_source::sha256_hex(&binary),
    );
    let sidecar = format!("{active_version}\n").into_bytes();
    check_interruption()?;
    workspace_artifact_source::publish_produced_artifact(
        repo_root,
        triple,
        &active_version,
        &identity,
        binary,
        receipt.into_bytes(),
        sidecar,
    )?;
    Ok(())
}

/// Run the Oxide tiers in ladder order for a gnu Linux `triple`.
///
/// Remote (enabled by default, `EFFIGY_OXIDE_REMOTE_CROSS=0` opts out) is tried
/// first. A failed remote build falls through to local unless the run was
/// interrupted. The local tier returns its own error, since the container would
/// only fail the same compile. Without a working `oxide`, or without a ready
/// local target, the outcome is `NotPlaced` and the caller runs the container.
/// `remote_available` is consulted only when the remote tier is enabled.
pub(super) fn build_tiers(
    program: &OsStr,
    repo_root: &Path,
    triple: &str,
    remote_enabled: bool,
    remote_available: impl FnOnce() -> bool,
    check_interruption: &dyn Fn() -> Result<(), RunnerError>,
) -> Result<Outcome, RunnerError> {
    let Some(label) = cross_label(triple) else {
        return Ok(Outcome::NotPlaced);
    };
    let Some(report) = probe_targets(program, repo_root) else {
        return Ok(Outcome::NotPlaced);
    };
    let local_ready = targets_ready(&report, triple).unwrap_or(false);
    if remote_enabled && remote_available() {
        eprintln!(
            "[info] Linux workspace artifact placement: remote Oxide cross-build (`linux+label={label}`)"
        );
        let platform = format!("linux+label={label}");
        match build_and_publish(
            program,
            repo_root,
            triple,
            Some(&platform),
            check_interruption,
        ) {
            Ok(()) => return Ok(Outcome::Published),
            Err(error) => {
                check_interruption()?;
                if local_ready {
                    eprintln!(
                        "[warn] remote Oxide cross-build failed; trying local Oxide cross-build: {error}"
                    );
                } else {
                    eprintln!(
                        "[warn] remote Oxide cross-build failed and no local Oxide cross-build is ready; using the container: {error}"
                    );
                }
            }
        }
    }
    if !local_ready {
        return Ok(Outcome::NotPlaced);
    }
    eprintln!(
        "[info] Linux workspace artifact placement: local Oxide cross-build (`{triple}`, glibc {GLIBC_FLOOR})"
    );
    build_and_publish(program, repo_root, triple, None, check_interruption)?;
    Ok(Outcome::Published)
}

/// The Oxide tiers for this checkout's build of `triple`, with the real `oxide`
/// program and the environment's remote-cross setting (enabled unless
/// `EFFIGY_OXIDE_REMOTE_CROSS=0`).
pub(in crate::runner) fn build(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    triple: &str,
    check_interruption: &dyn Fn() -> Result<(), RunnerError>,
) -> Result<Outcome, RunnerError> {
    let remote_enabled = remote_enabled(std::env::var(REMOTE_CROSS_ENV).ok().as_deref());
    build_tiers(
        &program(),
        repo_root,
        triple,
        remote_enabled,
        || remote_cross_target_known(policy, triple),
        check_interruption,
    )
}

fn remote_cross_target_known(policy: &EffectiveContainerPolicy, triple: &str) -> bool {
    let Some(label) = cross_label(triple) else {
        return false;
    };
    match barge_lifecycle::has_remote_cross_target(policy, &label) {
        Ok(machine) => machine.is_some(),
        Err(error) => {
            eprintln!("[warn] remote Oxide cross-build skipped: {error}");
            false
        }
    }
}
