//! The inputs and commit boundary shared by the guest publication adapters.

use super::context::{
    binary_path, context_path, read_published_generation, snapshot_path, ContextReadError,
    GuestWorkspace, WorkspaceContainerIdentity, HOST_REPREPARE_COMMAND,
};
use crate::runner::RunnerError;
use std::path::Path;

pub(crate) struct GuestPublicationState {
    pub(crate) container: WorkspaceContainerIdentity,
    pub(crate) binary_digest: Option<String>,
    pub(crate) snapshot_digests: Vec<Option<String>>,
    pub(crate) current: Option<u64>,
    pub(crate) current_body: Option<Vec<u8>>,
    pub(crate) next_generation: Option<u64>,
}

pub(crate) struct GuestPublication<'a> {
    pub(crate) container: &'a WorkspaceContainerIdentity,
    pub(crate) previous_generation: Option<u64>,
    pub(crate) objects: Vec<PublicationObject<'a>>,
    /// Stage all selectors before switching them. The context pointer goes last.
    pub(crate) selectors: Vec<PublicationSelector<'a>>,
}

pub(crate) struct PublicationObject<'a> {
    pub(crate) path: String,
    pub(crate) digest: String,
    pub(crate) mode: u32,
    pub(crate) source: Option<PublicationSource<'a>>,
}

pub(crate) enum PublicationSource<'a> {
    Artifact(&'a Path),
    Bytes(&'a [u8]),
}

pub(crate) struct PublicationSelector<'a> {
    pub(crate) path: &'static str,
    pub(crate) value: &'a str,
    pub(crate) symlink: bool,
}

pub(crate) fn identity_changed() -> RunnerError {
    RunnerError::task_invocation(format!(
        "workspace identity changed during publication; run `{HOST_REPREPARE_COMMAND}` on the host"
    ))
}

fn current_generation(
    guest: &mut (impl GuestWorkspace + ?Sized),
) -> Result<Option<u64>, RunnerError> {
    read_published_generation(guest).map_err(|error| match error {
        ContextReadError::Guest(error) => error,
        ContextReadError::Refused(refusal) => RunnerError::task_invocation(refusal.to_string()),
    })
}

/// An in-process adapter can implement the transaction using filesystem primitives.
pub(crate) fn inspect(
    guest: &mut (impl GuestWorkspace + ?Sized),
    binary_digest: &str,
    snapshots: &[(String, Vec<u8>)],
) -> Result<GuestPublicationState, RunnerError> {
    let container = guest.probe_container_identity()?;
    let binary_digest = guest.file_sha256(&binary_path(binary_digest))?;
    let snapshot_digests = snapshots
        .iter()
        .map(|(digest, _)| guest.file_sha256(&snapshot_path(digest)))
        .collect::<Result<_, _>>()?;
    let current = current_generation(guest)?;
    let current_body = match current {
        Some(generation) => guest.read_file(&context_path(generation))?,
        None => None,
    };
    let mut next_generation = current.unwrap_or(0).checked_add(1);
    while let Some(generation) = next_generation {
        if guest.read_file(&context_path(generation))?.is_none() {
            break;
        }
        next_generation = generation.checked_add(1);
    }
    Ok(GuestPublicationState {
        container,
        binary_digest,
        snapshot_digests,
        current,
        current_body,
        next_generation,
    })
}

pub(crate) fn commit(
    guest: &mut (impl GuestWorkspace + ?Sized),
    publication: &GuestPublication<'_>,
) -> Result<(), RunnerError> {
    for object in &publication.objects {
        let installed = guest.file_sha256(&object.path)?;
        if installed.is_none() {
            let parent = Path::new(&object.path)
                .parent()
                .and_then(Path::to_str)
                .expect("publication object has a directory");
            guest.ensure_dir(parent, 0o755)?;
            let result = match &object.source {
                Some(PublicationSource::Artifact(artifact)) => {
                    const STAGING: &str = "/run/effigy/publish-staged-binary";
                    guest.stage_host_file(artifact, STAGING)?;
                    verify_object(guest, STAGING, &object.digest)?;
                    guest.install_no_replace(STAGING, &object.path)
                }
                Some(PublicationSource::Bytes(bytes)) => {
                    guest.write_no_replace(&object.path, bytes, object.mode)
                }
                None => Err(object_refusal(&object.path)),
            };
            guest.ensure_dir(parent, 0o555)?;
            result?;
        }
        verify_object(guest, &object.path, &object.digest)?;
    }
    let observed = guest.probe_container_identity()?;
    if !publication.container.container_matches(&observed)
        || !publication.container.boot_matches(&observed)
    {
        return Err(identity_changed());
    }
    if current_generation(guest)? != publication.previous_generation {
        return Err(RunnerError::task_invocation(
            "workspace context changed during publication",
        ));
    }
    for selector in &publication.selectors {
        if selector.symlink {
            guest.replace_link(selector.path, selector.value)?;
        } else {
            guest.replace_pointer(selector.path, selector.value)?;
        }
    }
    Ok(())
}

fn verify_object(
    guest: &mut (impl GuestWorkspace + ?Sized),
    path: &str,
    digest: &str,
) -> Result<(), RunnerError> {
    let hex = guest.file_sha256(path)?;
    if digest
        .strip_prefix("sha256:")
        .zip(hex.as_deref())
        .is_some_and(|(expected, observed)| expected.eq_ignore_ascii_case(observed))
    {
        Ok(())
    } else {
        Err(object_refusal(path))
    }
}

fn object_refusal(path: &str) -> RunnerError {
    RunnerError::task_invocation(format!(
        "immutable workspace object `{path}` does not match its pinned digest"
    ))
}
