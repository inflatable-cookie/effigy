//! Select the artifact source from declared policy and host provenance.

use super::artifact_receipt::{read_trimmed_identity_file, workspace_effigy_active_version_file};
use crate::runner::workspace_client::context::HOST_REPREPARE_COMMAND;
use crate::runner::RunnerError;
use std::path::{Path, PathBuf};

pub(super) const EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV: &str =
    "EFFIGY_WORKSPACE_EFFIGY_ARTIFACT_SOURCE";
pub(super) const EFFIGY_WORKSPACE_GUEST_BINARY_ENV: &str = "EFFIGY_WORKSPACE_GUEST_BINARY";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runner) enum LinuxWorkspaceTarget {
    X86_64Gnu,
    Aarch64Gnu,
    X86_64Musl,
    Aarch64Musl,
}

/// The declared source policy (§8.9). Auto follows proven host provenance;
/// Local requires a co-located or overridden local guest binary; Download
/// uses the published GitHub Release artifact and refuses local host builds.
/// Acquisition happens before publication and never at task entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LinuxWorkspaceArtifactSource {
    Auto,
    Local,
    Download,
}

impl LinuxWorkspaceTarget {
    pub(in crate::runner) fn release_triple(self) -> &'static str {
        match self {
            Self::X86_64Gnu => "x86_64-unknown-linux-gnu",
            Self::Aarch64Gnu => "aarch64-unknown-linux-gnu",
            Self::X86_64Musl => "x86_64-unknown-linux-musl",
            Self::Aarch64Musl => "aarch64-unknown-linux-musl",
        }
    }

    /// The artifact family an image needs: its platform **and** its C library
    /// (§8.9). An artifact built against the other C library does not run, so a
    /// guest whose libc this host cannot prove has no selectable artifact.
    pub(in crate::runner) fn from_image(machine: &str, libc: &str) -> Result<Self, RunnerError> {
        let machine = match machine.trim() {
            "x86_64" | "amd64" => "x86_64",
            "aarch64" | "arm64" => "aarch64",
            other => {
                return Err(RunnerError::task_invocation(format!(
                    "workspace container image platform `{other}` has no pinned Linux guest \
                     artifact; run `{HOST_REPREPARE_COMMAND}` with a supported image"
                )))
            }
        };
        let libc = match libc.trim().to_ascii_lowercase().as_str() {
            "gnu" | "glibc" => "gnu",
            "musl" => "musl",
            other => {
                return Err(RunnerError::task_invocation(format!(
                    "the workspace container image reports no provable C library (`{other}`), so \
                     no guest artifact can be proven to run in it; an artifact matches the \
                     image's libc, never a guess. Run `{HOST_REPREPARE_COMMAND}` with an image \
                     that ships a glibc or musl loader"
                )))
            }
        };
        Ok(match (machine, libc) {
            ("x86_64", "gnu") => Self::X86_64Gnu,
            ("aarch64", "gnu") => Self::Aarch64Gnu,
            ("x86_64", "musl") => Self::X86_64Musl,
            _ => Self::Aarch64Musl,
        })
    }

    pub(super) fn cache_relative_dir(self) -> PathBuf {
        PathBuf::from(".effigy/workspace-bin/linux").join(self.release_triple())
    }
}

/// The selected read-only lookup source: an explicit override, a co-located
/// local guest binary beside the host executable, or a published release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ArtifactPlan {
    LocalOverride(PathBuf),
    CoLocated(PathBuf),
    Download,
}

/// The host facts that decide the [`ArtifactPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HostProvenance {
    /// Installed by `install:local`, built in a `target/{debug,release}` tree,
    /// or stamped as a `+local.` build.
    Local,
    /// A published release or a plain install.
    Release,
}

/// Select the read-only guest binary source from host provenance, source
/// policy, and any explicit `EFFIGY_WORKSPACE_GUEST_BINARY` override.
/// A local host build never substitutes a published release.
pub(super) fn artifact_plan(
    host_binary: &Path,
    source: LinuxWorkspaceArtifactSource,
    guest_override: Option<&Path>,
    target: LinuxWorkspaceTarget,
) -> Result<ArtifactPlan, RunnerError> {
    if let Some(override_path) = guest_override {
        if source == LinuxWorkspaceArtifactSource::Download {
            return Err(RunnerError::task_invocation(format!(
                "{EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV}=download cannot be combined with \
                 {EFFIGY_WORKSPACE_GUEST_BINARY_ENV}"
            )));
        }
        return Ok(ArtifactPlan::LocalOverride(override_path.to_path_buf()));
    }

    match (source, host_provenance(host_binary)) {
        (LinuxWorkspaceArtifactSource::Local, _)
        | (LinuxWorkspaceArtifactSource::Auto, HostProvenance::Local) => {
            let path = co_located_guest_artifact_path(host_binary, target).ok_or_else(|| {
                RunnerError::task_invocation(format!(
                    "cannot resolve co-located Linux guest binary path beside `{}` for `{}`; \
                     run `effigy install:local` (or `EFFIGY_INSTALL_LINUX_TARGETS={} effigy \
                     install:local:linux`)",
                    host_binary.display(),
                    target.release_triple(),
                    target.release_triple(),
                ))
            })?;
            Ok(ArtifactPlan::CoLocated(path))
        }
        (
            LinuxWorkspaceArtifactSource::Auto | LinuxWorkspaceArtifactSource::Download,
            HostProvenance::Release,
        ) => Ok(ArtifactPlan::Download),
        (LinuxWorkspaceArtifactSource::Download, HostProvenance::Local) => {
            Err(RunnerError::task_invocation(format!(
                "{EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV}=download would substitute the published \
                 release for this local Effigy build, which has no release artifact; use `auto` \
                 or `local`, and run `effigy install:local` (or `EFFIGY_INSTALL_LINUX_TARGETS={} \
                 effigy install:local:linux`)",
                target.release_triple(),
            )))
        }
    }
}

pub(super) fn co_located_guest_artifact_path(
    host_binary: &Path,
    target: LinuxWorkspaceTarget,
) -> Option<PathBuf> {
    Some(
        host_binary
            .parent()?
            .join("guest")
            .join(target.release_triple())
            .join("effigy"),
    )
}

/// The provenance of the running host, from its executable's location and its
/// install stamp. Nearby checkouts are never inspected.
fn host_provenance(host_binary: &Path) -> HostProvenance {
    if is_local_install_path(host_binary) || is_build_tree_path(host_binary) {
        return HostProvenance::Local;
    }
    let stamped = read_trimmed_identity_file(&workspace_effigy_active_version_file(host_binary));
    if stamped.is_some_and(|version| version.contains("+local.")) {
        return HostProvenance::Local;
    }
    HostProvenance::Release
}

/// `<checkout>/.local-install/bin/effigy`, the path `install:local` activates.
fn is_local_install_path(host_binary: &Path) -> bool {
    let Some(bin) = host_binary.parent() else {
        return false;
    };
    let Some(install) = bin.parent() else {
        return false;
    };
    path_named(bin, "bin") && path_named(install, ".local-install")
}

/// `<checkout>/target/{debug,release}/effigy`, a checkout's own build output.
fn is_build_tree_path(host_binary: &Path) -> bool {
    let Some(profile) = host_binary.parent() else {
        return false;
    };
    let Some(target) = profile.parent() else {
        return false;
    };
    let profile_is_build = path_named(profile, "debug") || path_named(profile, "release");
    profile_is_build && path_named(target, "target")
}

fn path_named(path: &Path, name: &str) -> bool {
    path.file_name().is_some_and(|file| file == name)
}

pub(super) fn configured_linux_workspace_artifact_source(
) -> Result<LinuxWorkspaceArtifactSource, RunnerError> {
    let Some(raw) = std::env::var_os(EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV) else {
        return Ok(LinuxWorkspaceArtifactSource::Auto);
    };
    let normalized = raw.to_string_lossy().trim().to_ascii_lowercase();
    match normalized.as_str() {
        "" | "auto" => Ok(LinuxWorkspaceArtifactSource::Auto),
        "local" => Ok(LinuxWorkspaceArtifactSource::Local),
        "download" | "github" | "release" => Ok(LinuxWorkspaceArtifactSource::Download),
        _ => Err(RunnerError::task_invocation(format!(
            "{EFFIGY_WORKSPACE_ARTIFACT_SOURCE_ENV} must be one of `auto`, `local`, or `download`; got `{normalized}`"
        ))),
    }
}

pub(super) fn configured_workspace_guest_binary() -> Option<PathBuf> {
    let raw = std::env::var_os(EFFIGY_WORKSPACE_GUEST_BINARY_ENV)?;
    let trimmed = raw.to_string_lossy().trim().to_owned();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}
