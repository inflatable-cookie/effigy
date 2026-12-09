//! Acquire a verified guest artifact before activation via read-only lookup or release download.

use super::artifact_plan::{
    artifact_plan, configured_linux_workspace_artifact_source, configured_workspace_guest_binary,
    ArtifactPlan, LinuxWorkspaceArtifactSource, LinuxWorkspaceTarget,
    EFFIGY_WORKSPACE_GUEST_BINARY_ENV,
};
use super::artifact_receipt::{
    linux_workspace_effigy_artifact_is_current, verify_guest_artifact,
    workspace_effigy_release_install_identity,
};
use super::artifact_release::ensure_downloaded_linux_workspace_effigy_artifact;
use super::guest_io::ComposeWorkspaceGuest;
use super::sources::operator_workspace_for_policy;
use crate::runner::workspace_client::context::{
    GuestWorkspace, WorkspaceContainerIdentity, HOST_REPREPARE_COMMAND,
};
use crate::runner::RunnerError;
use effigy_containers::EffectiveContainerPolicy;
use std::path::{Path, PathBuf};

/// The host's guest artifact for one target, ready for publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct HostWorkspaceArtifact {
    pub(in crate::runner) target: LinuxWorkspaceTarget,
    pub(in crate::runner) artifact: PathBuf,
    /// The install identity the bytes are current for (used for release downloads).
    pub(in crate::runner) install_identity: String,
    co_located: bool,
}

/// Acquire the declared workspace artifact before opening activation (§8.9).
/// Hybrid mode neither probes nor acquires.
pub(in crate::runner) fn prepare_workspace_artifact(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Option<HostWorkspaceArtifact>, RunnerError> {
    prepare_workspace_artifact_with(repo_root, policy, &ArtifactHost::current()?, || {
        let mut guest = ComposeWorkspaceGuest::unbounded(repo_root, policy)?;
        guest.probe_container_identity()
    })
}

/// The host facts an artifact lookup reads: the running executable, the
/// source policy, and any explicit guest binary override.
#[derive(Debug, Clone)]
pub(super) struct ArtifactHost {
    pub(super) binary: PathBuf,
    pub(super) source: LinuxWorkspaceArtifactSource,
    pub(super) guest_override: Option<PathBuf>,
}

impl ArtifactHost {
    pub(super) fn current() -> Result<Self, RunnerError> {
        Ok(Self {
            binary: std::env::current_exe().map_err(RunnerError::Cwd)?,
            source: configured_linux_workspace_artifact_source()?,
            guest_override: configured_workspace_guest_binary(),
        })
    }
}

/// Resolve the declared workspace, probe its image family, then look up or
/// download the matching guest artifact on the host.
pub(super) fn prepare_workspace_artifact_with(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    host: &ArtifactHost,
    probe: impl FnOnce() -> Result<WorkspaceContainerIdentity, RunnerError>,
) -> Result<Option<HostWorkspaceArtifact>, RunnerError> {
    if std::env::var_os("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF").is_some() {
        return Ok(None);
    }
    if operator_workspace_for_policy(repo_root, policy)?.is_none() {
        return Ok(None);
    }
    let image = probe()?;
    let target = LinuxWorkspaceTarget::from_image(&image.platform, &image.libc)?;
    acquire_linux_workspace_effigy_artifact_with(host, target).map(Some)
}

/// Consume only the prepared image family and verified artifact.
/// Publication never builds or downloads a replacement.
pub(super) fn check_acquired_artifact(
    artifact: &HostWorkspaceArtifact,
    target: LinuxWorkspaceTarget,
) -> Result<(), RunnerError> {
    if target != artifact.target {
        return Err(RunnerError::task_invocation(format!(
            "workspace image changed after its guest artifact was prepared (`{}` now, `{}` prepared); run `{HOST_REPREPARE_COMMAND}` on the host",
            target.release_triple(),
            artifact.target.release_triple(),
        )));
    }
    if artifact.co_located {
        return verify_guest_artifact(&artifact.artifact, target).map(|_| ());
    }
    if !linux_workspace_effigy_artifact_is_current(
        &artifact.artifact,
        target,
        &artifact.install_identity,
    ) {
        return Err(RunnerError::task_invocation(format!(
            "linux workspace artifact `{}` changed after it was prepared; run `{HOST_REPREPARE_COMMAND}` on the host",
            artifact.artifact.display(),
        )));
    }
    Ok(())
}

/// Look up a verified local guest binary or fetch from the authenticated release cache.
pub(super) fn acquire_linux_workspace_effigy_artifact_with(
    host: &ArtifactHost,
    target: LinuxWorkspaceTarget,
) -> Result<HostWorkspaceArtifact, RunnerError> {
    match artifact_plan(
        &host.binary,
        host.source,
        host.guest_override.as_deref(),
        target,
    )? {
        ArtifactPlan::LocalOverride(artifact) => {
            verify_guest_artifact(&artifact, target).map_err(|error| {
                RunnerError::task_invocation(format!(
                    "{EFFIGY_WORKSPACE_GUEST_BINARY_ENV} `{}` is not a valid Linux guest artifact \
                     for `{}`: {error}",
                    artifact.display(),
                    target.release_triple(),
                ))
            })?;
            Ok(HostWorkspaceArtifact {
                target,
                artifact,
                install_identity: String::new(),
                co_located: true,
            })
        }
        ArtifactPlan::CoLocated(artifact) => {
            verify_guest_artifact(&artifact, target).map_err(|error| {
                RunnerError::task_invocation(format!(
                    "co-located Linux guest artifact `{}` is not ready for `{}`: {error}; \
                     run `effigy install:local` (or `EFFIGY_INSTALL_LINUX_TARGETS={} effigy \
                     install:local:linux`)",
                    artifact.display(),
                    target.release_triple(),
                    target.release_triple(),
                ))
            })?;
            Ok(HostWorkspaceArtifact {
                target,
                artifact,
                install_identity: String::new(),
                co_located: true,
            })
        }
        ArtifactPlan::Download => Ok(HostWorkspaceArtifact {
            target,
            artifact: ensure_downloaded_linux_workspace_effigy_artifact(target)?,
            install_identity: workspace_effigy_release_install_identity(),
            co_located: false,
        }),
    }
}
