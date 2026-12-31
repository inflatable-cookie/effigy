use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Output;

use effigy_catalog::volumes::{
    parse_volume_usage_bytes_map, volume_usage_batch_command, DockerCommand, RuntimeVolumeMetadata,
};
use effigy_containers::{
    backend::DOCKER_RUNTIME_ENDPOINT,
    exec::{RunningComposeContainerInventory, RuntimeInventoryProfile},
    ContainerCacheGlobalEntry, VolumeDiscoveryFailure,
};
use effigy_core::repo;

use super::planning::{
    collect_global_cache_entries_from_names, effigy_owned_project, is_effigy_cache_volume,
};
use super::volume_io::{
    inspect_runtime_volume_metadata_batch_strict, list_runtime_volume_names, VOLUME_BATCH_SIZE,
};
use super::volumes::{
    container_discovery_failures, discovery_failure, endpoint_failed, explicitly_disposable,
    inspect_runtime_volume_mounts, no_readable_endpoint, MissingCheckout,
};
use crate::read::discover_running_environments;
use crate::EffigyRuntimeError;

pub(super) struct GlobalCacheInventory {
    pub entries: Vec<ContainerCacheGlobalEntry>,
    pub metadata: BTreeMap<String, RuntimeVolumeMetadata>,
    pub failures: Vec<VolumeDiscoveryFailure>,
}

pub(super) fn collect_global_cache_inventory<F>(
    cwd: &Path,
    profile: &str,
    running: RunningComposeContainerInventory,
    run_runtime_volume_capture: &F,
) -> Result<GlobalCacheInventory, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    let mut failures = container_discovery_failures(&running);
    let endpoint = if profile == DOCKER_RUNTIME_ENDPOINT {
        RuntimeInventoryProfile::Docker
    } else {
        RuntimeInventoryProfile::Colima(profile.to_owned())
    };
    if endpoint_failed(&failures, profile) {
        return Err(no_readable_endpoint(&failures));
    }
    if !running.profiles.contains(&endpoint) {
        failures.push(discovery_failure(
            profile,
            "container-list",
            "target endpoint was not observed",
        ));
        return Err(no_readable_endpoint(&failures));
    }
    let mut running_projects = BTreeSet::new();
    let mut mounted_volumes = BTreeSet::new();
    for row in running
        .rows
        .into_iter()
        .filter(|row| row.profile == profile)
    {
        if row.row.status.is_running() {
            running_projects.extend(row.row.project_name.clone());
        }
        match inspect_runtime_volume_mounts(
            cwd,
            profile,
            &row.row.container_name,
            run_runtime_volume_capture,
        ) {
            Ok(mounts) => mounted_volumes.extend(mounts.into_iter().map(|mount| mount.name)),
            Err(error) => failures.push(discovery_failure(
                profile,
                "container-inspect",
                format!("{}: {error}", row.row.container_name),
            )),
        }
    }
    if endpoint_failed(&failures, profile) {
        return Err(no_readable_endpoint(&failures));
    }
    let names = list_runtime_volume_names(cwd, profile, run_runtime_volume_capture)
        .map_err(|error| {
            failures.push(discovery_failure(profile, "volume-list", error));
            no_readable_endpoint(&failures)
        })?
        .into_iter()
        .filter(|name| is_effigy_cache_volume(name))
        .collect::<Vec<_>>();
    let mut metadata = BTreeMap::new();
    for chunk in names.chunks(VOLUME_BATCH_SIZE) {
        let inspected = inspect_runtime_volume_metadata_batch_strict(
            cwd,
            profile,
            chunk,
            run_runtime_volume_capture,
        )
        .map_err(|error| {
            failures.push(discovery_failure(profile, "volume-inspect", error));
            no_readable_endpoint(&failures)
        })?;
        metadata.extend(
            inspected
                .into_iter()
                .map(|entry| (entry.name.clone(), entry)),
        );
    }
    let missing_mount_points = metadata
        .values()
        .filter(|entry| entry.size_bytes.is_none())
        .filter_map(|entry| entry.mount_point.clone())
        .collect::<Vec<_>>();
    let usage_by_mount_point = if missing_mount_points.is_empty() {
        BTreeMap::new()
    } else {
        run_runtime_volume_capture(
            cwd,
            profile,
            &volume_usage_batch_command(&missing_mount_points),
        )
        .ok()
        .map(|output| {
            parse_volume_usage_bytes_map(String::from_utf8_lossy(&output.stdout).as_ref())
        })
        .unwrap_or_default()
    };
    let mut entries = collect_global_cache_entries_from_names(
        names,
        &running_projects,
        &metadata,
        &usage_by_mount_point,
    );
    for entry in &mut entries {
        entry.in_use |= mounted_volumes.contains(&entry.name)
            || [
                effigy_containers::PROJECT_LABEL,
                effigy_containers::COMPOSE_PROJECT_LABEL,
            ]
            .iter()
            .any(|label| {
                metadata[&entry.name]
                    .labels
                    .get(*label)
                    .is_some_and(|project| running_projects.contains(project))
            });
    }
    failures.sort();
    failures.dedup();
    Ok(GlobalCacheInventory {
        entries,
        metadata,
        failures,
    })
}

pub(super) fn verify_cache_prune_checkout(
    name: &str,
    metadata: &RuntimeVolumeMetadata,
) -> Result<(), String> {
    effigy_owned_project(name, metadata)?;
    if !explicitly_disposable(metadata) {
        return Err(format!(
            "volume `{name}` has no explicit `com.effigy.persist=false` label"
        ));
    }
    MissingCheckout::prove(metadata)?;
    Ok(())
}

pub(super) fn project_is_running(
    repo_root: &Path,
    project_name: &str,
) -> Result<bool, EffigyRuntimeError> {
    let target_root = match repo::canonicalize_or_original(repo_root) {
        repo::ResolvedPath::Canonical(path) => path,
        // Pruning reads `false` as "the stack is stopped" and then deletes its
        // volumes, so a root that could not be resolved must not answer `false`.
        repo::ResolvedPath::Unresolved { path, error } => {
            return Err(EffigyRuntimeError::task_invocation(format!(
                "failed to resolve {} while checking whether `{project_name}` is running: {error}; check that the checkout path exists and is readable, then retry",
                path.display()
            )));
        }
    };
    Ok(discover_running_environments()?
        .into_iter()
        .any(|environment| {
            repo::canonicalize_or_original(Path::new(&environment.repo_root)).path() == target_root
                && environment.policy.project_name == project_name
        }))
}

#[cfg(test)]
mod tests {
    use super::project_is_running;

    /// Cache prune deletes volumes when this answers `false`, so a root that
    /// could not be resolved must refuse rather than read as a stopped stack.
    #[test]
    fn an_unresolvable_root_refuses_instead_of_reporting_not_running() {
        let parent = tempfile::tempdir().expect("temp dir");
        let missing = parent.path().join("missing-checkout");

        let error = project_is_running(&missing, "web").expect_err("unresolved root must refuse");

        let rendered = error.to_string();
        assert!(rendered.contains("missing-checkout"), "{rendered}");
        assert!(rendered.contains("retry"), "{rendered}");
    }
}
