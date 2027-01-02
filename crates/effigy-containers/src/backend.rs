//! The exact backend of one environment (contract 052 §10.3).
//!
//! One precedence, used by every Compose, volume and data action: an explicit
//! `EFFIGY_COMPOSE_BACKEND`, the environment's `resources` record, the user
//! preference, then the driver default. An unreadable record is `Unknown`:
//! ordinary activation may fall through, but volume and data actions refuse
//! until the backend is named.
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use effigy_kernel::store::BackendMetadata;

pub use barge_containers::backend::{
    BackendId, DockerTarget, EngineAbsence, EngineCapabilities, EngineKind,
};
pub use barge_containers::{Docker, Nerdctl};

use crate::environment::{select_backend, BackendReason};
use crate::{ContainerPolicyError, EffectiveContainerPolicy};

/// The runtime endpoint volume commands use for the Docker engine. Every
/// other endpoint names a Colima profile.
pub const DOCKER_RUNTIME_ENDPOINT: &str = "docker";

/// The runtime endpoint for this environment's volume and data actions.
pub fn runtime_endpoint(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<String, ContainerPolicyError> {
    let exact = select_backend(repo_root, policy);
    Ok(
        if *exact.require(&policy.name)? == BackendId::docker_compose() {
            DOCKER_RUNTIME_ENDPOINT.to_owned()
        } else {
            policy.profile.clone()
        },
    )
}

/// The endpoint for profile-wide inventory with no environment: an explicit
/// profile, else an explicit Docker backend, else the user's Colima profile.
pub fn global_endpoint(profile: Option<&str>) -> String {
    if let Some(profile) = profile {
        return profile.to_owned();
    }
    if crate::compose::environment_backend_override() == Some(BackendId::docker_compose()) {
        return DOCKER_RUNTIME_ENDPOINT.to_owned();
    }
    crate::user_global_colima_profile().unwrap_or_else(|| crate::DEFAULT_COLIMA_PROFILE.to_owned())
}

/// The backend a runtime endpoint names. The Docker endpoint is exact. A
/// Colima profile name is what profile-only records (runtime scopes) carry, so
/// an explicit `EFFIGY_COMPOSE_BACKEND` still selects their engine; for an
/// environment that override is already part of its exact backend.
pub fn endpoint_backend(endpoint: &str) -> BackendId {
    if endpoint == DOCKER_RUNTIME_ENDPOINT {
        BackendId::docker_compose()
    } else {
        crate::compose::environment_backend_override().unwrap_or_else(BackendId::colima_nerdctl)
    }
}

/// The metadata Prepare records, or `None` when the record already holds it
/// or the backend is unknown (nothing is recorded from a guess).
pub(crate) fn metadata_to_record(policy: &EffectiveContainerPolicy) -> Option<BackendMetadata> {
    let selected = select_backend(&policy.repo_root, policy);
    if selected.unknown.is_some()
        || matches!(selected.reason, BackendReason::Recorded(_))
        || selected.context.trim().is_empty()
    {
        return None;
    }
    Some(selected.metadata())
}

pub fn backend_override_from_env_value(value: &str) -> Option<BackendId> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => None,
        "docker" | "docker-compose" => Some(BackendId::docker_compose()),
        "colima" | "colima-nerdctl" | "nerdctl" | "containerd" => Some(BackendId::colima_nerdctl()),
        _ => None,
    }
}

pub fn resolve_host_cli_program(program: &str) -> OsString {
    resolve_host_cli_program_path(program)
        .map(|path| path.into_os_string())
        .unwrap_or_else(|| OsString::from(program))
}

pub(crate) fn backend_override_from_env() -> Option<BackendId> {
    std::env::var("EFFIGY_COMPOSE_BACKEND")
        .ok()
        .and_then(|value| backend_override_from_env_value(&value))
}

pub(crate) fn command_exists(program: &str) -> bool {
    resolve_host_cli_program_path(program).is_some()
}

fn resolve_host_cli_program_path(program: &str) -> Option<PathBuf> {
    if program.contains(std::path::MAIN_SEPARATOR) {
        let path = PathBuf::from(program);
        return path.is_file().then_some(path);
    }

    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path));
    }
    #[cfg(target_os = "macos")]
    {
        candidates.extend([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/Applications/Docker.app/Contents/Resources/bin"),
            PathBuf::from("/Applications/OrbStack.app/Contents/MacOS/bin"),
        ]);
    }

    candidates
        .into_iter()
        .map(|entry| entry.join(program))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
#[path = "backend/tests.rs"]
mod tests;
