use std::collections::{BTreeMap, BTreeSet};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use effigy_catalog::volumes::{
    parse_volume_usage_bytes_map, volume_usage_batch_command, DockerCommand, RuntimeVolumeMetadata,
};
use effigy_containers::{
    exec::{
        discover_compose_containers_all_states, RunningComposeContainerInventory,
        RuntimeInventoryProfile,
    },
    load_all_container_policies, ContainerVolumeGlobalEntry, VolumeDiscoveryFailure,
    CHECKOUT_LABEL,
};

use super::volume_io::{
    inspect_runtime_volume_metadata_batch_strict, list_runtime_volume_names, VOLUME_BATCH_SIZE,
};
use crate::read::{resolve_running_environments, DiscoveredRunningEnvironment};
use crate::EffigyRuntimeError;

use effigy_containers::backend::DOCKER_RUNTIME_ENDPOINT as DOCKER_RUNTIME_PROFILE;
const LABEL_MANAGED: &str = "com.effigy.managed";
const LABEL_PROJECT: &str = "com.effigy.project";
const LABEL_REPO_ROOT: &str = "com.effigy.repo-root";
const LABEL_SERVICE: &str = "com.effigy.service";
const LABEL_MOUNT_TARGET: &str = "com.effigy.mount-target";
const LABEL_PERSIST: &str = "com.effigy.persist";
const LABEL_VOLUME_NAME: &str = "com.effigy.volume-name";
const LABEL_COMPOSE_PROJECT: &str = "com.docker.compose.project";
const LABEL_COMPOSE_VOLUME: &str = "com.docker.compose.volume";

#[derive(Debug, Clone, PartialEq, Eq)]
struct VolumeOwnershipHint {
    repo_root: String,
    service: String,
    mount_target: Option<String>,
    persist: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LegacyVolumeInference {
    service: Option<String>,
    mount_target: Option<String>,
    persist: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProjectVolumeState {
    repo_root: String,
    running_services: BTreeSet<String>,
    mounted_names: BTreeSet<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct RuntimeInspectRecord {
    #[serde(
        rename = "Mounts",
        deserialize_with = "serde::Deserialize::deserialize"
    )]
    mounts: Option<Vec<RuntimeInspectMount>>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct RuntimeInspectMount {
    #[serde(rename = "Type")]
    mount_type: String,
    #[serde(rename = "Name")]
    name: Option<String>,
    #[serde(rename = "Destination")]
    destination: Option<String>,
}

#[derive(Default)]
pub(super) struct VolumeInventory {
    pub(super) entries: Vec<ContainerVolumeGlobalEntry>,
    pub(super) failures: Vec<VolumeDiscoveryFailure>,
    pub(super) profiles: BTreeSet<String>,
    pub(super) global_prune_candidates: BTreeMap<(String, String), MissingCheckout>,
    running_projects: BTreeSet<String>,
}

impl VolumeInventory {
    pub(super) fn endpoint_is_complete(&self, profile: &str) -> bool {
        self.profiles.contains(profile) && !endpoint_failed(&self.failures, profile)
    }

    pub(super) fn require_readable_endpoint(&self) -> Result<(), EffigyRuntimeError> {
        if self
            .profiles
            .iter()
            .any(|profile| self.endpoint_is_complete(profile))
        {
            Ok(())
        } else {
            Err(no_readable_endpoint(&self.failures))
        }
    }
}

pub(super) fn endpoint_failed(failures: &[VolumeDiscoveryFailure], profile: &str) -> bool {
    failures.iter().any(|failure| {
        failure.profile == profile
            && failure.backend == backend_label(profile)
            && !matches!(
                failure.stage,
                "profile-list" | "repo-ownership" | "volume-in-use"
            )
    })
}

pub(super) fn no_readable_endpoint(failures: &[VolumeDiscoveryFailure]) -> EffigyRuntimeError {
    let details = failures.iter().map(ToString::to_string).collect::<Vec<_>>();
    EffigyRuntimeError::task_invocation(
        std::iter::once("volume inventory could not read any target endpoint")
            .chain(details.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

pub(super) fn container_discovery_failures(
    running: &RunningComposeContainerInventory,
) -> Vec<VolumeDiscoveryFailure> {
    let mut failures = running
        .failures
        .iter()
        .filter(|failure| !failure.stopped_profile)
        .map(|failure| {
            if failure.backend == "docker" {
                discovery_failure(DOCKER_RUNTIME_PROFILE, "container-list", &failure.error)
            } else {
                VolumeDiscoveryFailure {
                    backend: "containerd",
                    profile: failure.profile.clone(),
                    stage: if failure.profile == "profile-list"
                        && !running
                            .profiles
                            .contains(&RuntimeInventoryProfile::Colima(failure.profile.clone()))
                    {
                        "profile-list"
                    } else {
                        "container-list"
                    },
                    error: failure.error.clone(),
                }
            }
        })
        .collect::<Vec<_>>();
    if running.profiles.contains(&RuntimeInventoryProfile::Colima(
        DOCKER_RUNTIME_PROFILE.to_owned(),
    )) {
        failures.push(VolumeDiscoveryFailure {
            backend: "containerd",
            profile: DOCKER_RUNTIME_PROFILE.to_owned(),
            stage: "profile-list",
            error: "profile name conflicts with the Docker endpoint".to_owned(),
        });
        // Container rows use the string endpoint key. A collision cannot
        // provide unambiguous activity evidence for Docker either.
        failures.push(discovery_failure(
            DOCKER_RUNTIME_PROFILE,
            "container-list",
            "container inventory shares a profile name with Colima",
        ));
    }
    failures
}

pub(super) fn collect_global_volume_entries<F>(
    cwd: &Path,
    orphans_only: bool,
    run_runtime_volume_capture: &F,
) -> VolumeInventory
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    collect_volume_inventory(
        cwd,
        orphans_only,
        discover_compose_containers_all_states(),
        run_runtime_volume_capture,
    )
}

fn collect_volume_inventory<F>(
    cwd: &Path,
    orphans_only: bool,
    running: RunningComposeContainerInventory,
    capture: &F,
) -> VolumeInventory
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    let mut inventory = VolumeInventory {
        failures: container_discovery_failures(&running),
        ..VolumeInventory::default()
    };

    let mut ownership_cache = BTreeMap::new();
    let mut mounts_by_container = BTreeMap::new();
    let mut mounted_volumes = BTreeSet::new();
    let mut running_projects = BTreeMap::<_, BTreeSet<_>>::new();
    let ambiguous_docker_profile = running.profiles.iter().any(
        |profile| matches!(profile, RuntimeInventoryProfile::Colima(name) if name == DOCKER_RUNTIME_PROFILE)
    );
    for row in &running.rows {
        let profile = &row.profile;
        if ambiguous_docker_profile && profile == DOCKER_RUNTIME_PROFILE {
            continue;
        }
        if let Some(project) = row
            .row
            .project_name
            .as_ref()
            .filter(|_| row.row.status.is_running())
        {
            running_projects
                .entry(profile.clone())
                .or_default()
                .insert(project.clone());
        }
        let name = &row.row.container_name;
        match inspect_runtime_volume_mounts(cwd, profile, name, capture) {
            Ok(mounts) => {
                mounted_volumes.extend(
                    mounts
                        .iter()
                        .map(|mount| (profile.clone(), mount.name.clone())),
                );
                mounts_by_container.insert((profile.clone(), name.clone()), mounts);
            }
            Err(error) => inventory.failures.push(discovery_failure(
                profile,
                "container-inspect",
                format!("{name}: {error}"),
            )),
        }
    }
    let (ownership_hints, project_states) = running_volume_ownership(
        resolve_running_environments(running.rows.into_iter().filter(|row| {
            row.row.status.is_running()
                && !(ambiguous_docker_profile && row.profile == DOCKER_RUNTIME_PROFILE)
        })),
        &mounts_by_container,
    );

    for endpoint in running.profiles {
        let profile = match &endpoint {
            RuntimeInventoryProfile::Docker => DOCKER_RUNTIME_PROFILE,
            RuntimeInventoryProfile::Colima(profile) if profile == DOCKER_RUNTIME_PROFILE => {
                continue
            }
            RuntimeInventoryProfile::Colima(profile) => profile,
        };
        let names = match list_runtime_volume_names(cwd, profile, capture) {
            Ok(names) => names,
            Err(error) => {
                inventory
                    .failures
                    .push(discovery_failure(profile, "volume-list", error));
                continue;
            }
        };
        inventory.profiles.insert(profile.to_owned());
        let first_entry = inventory.entries.len();
        let mut missing_sizes = Vec::new();
        for chunk in names.chunks(VOLUME_BATCH_SIZE) {
            let metadata =
                match inspect_runtime_volume_metadata_batch_strict(cwd, profile, chunk, capture) {
                    Ok(metadata) => metadata,
                    Err(error) => {
                        inventory.failures.push(discovery_failure(
                            profile,
                            "volume-inspect",
                            format!("batch starting at `{}`: {error}", chunk[0]),
                        ));
                        continue;
                    }
                };

            for metadata in metadata
                .into_iter()
                .filter(volume_has_effigy_ownership_signal)
            {
                if let Some(value) = metadata.labels.get(LABEL_PERSIST) {
                    if !value.eq_ignore_ascii_case("true") && !value.eq_ignore_ascii_case("false") {
                        inventory.failures.push(discovery_failure(
                            profile,
                            "volume-inspect",
                            format!("`{}` has an invalid {LABEL_PERSIST} label", metadata.name),
                        ));
                        continue;
                    }
                }
                let project_name = volume_project_name(&metadata.labels);
                let project_state = project_name.as_ref().and_then(|project_name| {
                    project_states.get(&(profile.to_owned(), project_name.clone()))
                });
                let ownership_hint = project_name.as_ref().and_then(|project_name| {
                    ownership_hints.get(&(
                        profile.to_owned(),
                        project_name.clone(),
                        metadata.name.clone(),
                    ))
                });
                let Some(mut entry) =
                    volume_entry(&metadata, profile, project_state, ownership_hint)
                else {
                    continue;
                };
                if entry.in_use {
                    inventory
                        .running_projects
                        .extend(entry.project_name.clone());
                }
                entry.in_use |= mounted_volumes.contains(&(profile.to_owned(), entry.name.clone()))
                    || running_projects.get(profile).is_some_and(|projects| {
                        [LABEL_PROJECT, LABEL_COMPOSE_PROJECT].iter().any(|label| {
                            metadata
                                .labels
                                .get(*label)
                                .is_some_and(|project| projects.contains(project))
                        })
                    });
                if entry.persist != Some(true)
                    && !should_skip_legacy_noise_volume(
                        &entry.name,
                        entry.service.as_deref(),
                        entry.persist,
                    )
                {
                    if let Some(repo_root) = entry.repo_root.as_deref() {
                        let logical_name = metadata
                            .labels
                            .get(LABEL_VOLUME_NAME)
                            .unwrap_or(&entry.name);
                        match orphan_reason(
                            repo_root,
                            &entry.name,
                            logical_name,
                            &mut ownership_cache,
                        ) {
                            Ok(reason) => {
                                entry.orphaned = reason.is_some();
                                entry.orphan_reason = reason;
                            }
                            Err(error) => inventory.failures.push(discovery_failure(
                                profile,
                                "repo-ownership",
                                error,
                            )),
                        }
                    }
                }
                if entry.orphan_reason.as_deref() == Some("repo-missing") {
                    match MissingCheckout::prove(&metadata) {
                        Ok(checkout)
                            if volume_is_explicitly_managed(&metadata)
                                && explicitly_disposable(&metadata) =>
                        {
                            inventory
                                .global_prune_candidates
                                .insert((profile.to_owned(), entry.name.clone()), checkout);
                        }
                        Ok(_) => {}
                        Err(error) => {
                            if orphans_only {
                                inventory.failures.push(discovery_failure(
                                    profile,
                                    "repo-ownership",
                                    error,
                                ));
                            }
                            entry.orphaned = false;
                            entry.orphan_reason = None;
                        }
                    }
                }
                if orphans_only && !entry.orphaned {
                    continue;
                }
                if entry.size_bytes.is_none() {
                    if let Some(mount_point) = metadata.mount_point {
                        missing_sizes.push((inventory.entries.len() - first_entry, mount_point));
                    }
                }
                inventory.entries.push(entry);
            }
        }
        measure_volume_sizes(
            cwd,
            profile,
            &mut inventory.entries[first_entry..],
            missing_sizes,
            capture,
        );
    }

    inventory.entries.sort_by(|left, right| {
        left.repo_root
            .cmp(&right.repo_root)
            .then_with(|| left.project_name.cmp(&right.project_name))
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.profile.cmp(&right.profile))
    });
    inventory.failures.sort();
    inventory.failures.dedup();
    inventory
}

fn backend_label(profile: &str) -> &'static str {
    if profile == DOCKER_RUNTIME_PROFILE {
        "docker"
    } else {
        "containerd"
    }
}

pub(super) fn discovery_failure(
    profile: &str,
    stage: &'static str,
    error: impl ToString,
) -> VolumeDiscoveryFailure {
    VolumeDiscoveryFailure {
        backend: backend_label(profile),
        profile: profile.to_owned(),
        stage,
        error: error.to_string(),
    }
}

fn volume_entry(
    metadata: &RuntimeVolumeMetadata,
    profile: &str,
    project_state: Option<&ProjectVolumeState>,
    ownership_hint: Option<&VolumeOwnershipHint>,
) -> Option<ContainerVolumeGlobalEntry> {
    let project_name = volume_project_name(&metadata.labels);
    let legacy = project_name
        .as_deref()
        .map(|project_name| infer_legacy_volume_details(project_name, &metadata.name));
    let label = |name| metadata.labels.get(name).cloned();
    let repo_root = label(LABEL_REPO_ROOT)
        .or_else(|| ownership_hint.map(|hint| hint.repo_root.clone()))
        .or_else(|| project_state.map(|state| state.repo_root.clone()));
    let service = label(LABEL_SERVICE)
        .or_else(|| ownership_hint.map(|hint| hint.service.clone()))
        .or_else(|| legacy.as_ref().and_then(|hint| hint.service.clone()));
    let mount_target = label(LABEL_MOUNT_TARGET)
        .or_else(|| ownership_hint.and_then(|hint| hint.mount_target.clone()))
        .or_else(|| legacy.as_ref().and_then(|hint| hint.mount_target.clone()));
    let hinted_persistence = ownership_hint.and_then(|hint| hint.persist);
    let persist = if hinted_persistence == Some(true) {
        Some(true)
    } else {
        metadata
            .labels
            .get(LABEL_PERSIST)
            .map(|value| value.eq_ignore_ascii_case("true"))
            .or(hinted_persistence)
            .or_else(|| legacy.as_ref().and_then(|hint| hint.persist))
    };
    if !volume_is_explicitly_managed(metadata)
        && should_skip_legacy_noise_volume(&metadata.name, service.as_deref(), persist)
    {
        return None;
    }
    let in_use = volume_is_in_use(project_state, ownership_hint, &metadata.name);
    Some(ContainerVolumeGlobalEntry {
        name: metadata.name.clone(),
        backend: backend_label(profile).to_owned(),
        profile: profile.to_owned(),
        project_name,
        repo_root,
        service,
        mount_target,
        persist,
        size_bytes: metadata.size_bytes,
        in_use,
        orphaned: false,
        orphan_reason: None,
    })
}

fn measure_volume_sizes<F>(
    cwd: &Path,
    profile: &str,
    entries: &mut [ContainerVolumeGlobalEntry],
    missing_sizes: Vec<(usize, String)>,
    capture: &F,
) where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    let mount_points = missing_sizes
        .iter()
        .map(|(_, mount)| mount.clone())
        .collect::<BTreeSet<_>>();
    let mount_points = mount_points.into_iter().collect::<Vec<_>>();
    let mut usage = BTreeMap::new();
    for chunk in mount_points.chunks(VOLUME_BATCH_SIZE) {
        // Size is optional. Its absence has no bearing on ownership or use.
        if let Ok(output) = capture(cwd, profile, &volume_usage_batch_command(chunk)) {
            usage.extend(parse_volume_usage_bytes_map(&String::from_utf8_lossy(
                &output.stdout,
            )));
        }
    }
    for (index, mount) in missing_sizes {
        entries[index].size_bytes = usage.get(&mount).copied();
    }
}

pub(super) fn collect_repo_volume_entries<F>(
    repo_root: &Path,
    orphans_only: bool,
    run_runtime_volume_capture: &F,
) -> Result<VolumeInventory, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    let mut declared = DeclaredRepoVolumes::load(repo_root)?;
    let mut inventory = collect_global_volume_entries(repo_root, false, run_runtime_volume_capture);
    declared.running_projects = std::mem::take(&mut inventory.running_projects);
    inventory.entries = inventory
        .entries
        .into_iter()
        .filter(|entry| declared.matches_entry(entry))
        .map(|entry| declared.reconcile_entry(entry))
        .collect();
    if orphans_only {
        inventory.entries.retain(|entry| entry.orphaned);
    }
    inventory.entries.sort_by(|left, right| {
        left.project_name
            .cmp(&right.project_name)
            .then_with(|| left.name.cmp(&right.name))
            .then_with(|| left.profile.cmp(&right.profile))
    });
    Ok(inventory)
}

fn volume_has_effigy_ownership_signal(
    metadata: &effigy_catalog::volumes::RuntimeVolumeMetadata,
) -> bool {
    volume_is_explicitly_managed(metadata)
        || metadata.labels.contains_key(LABEL_COMPOSE_PROJECT)
            && metadata.labels.contains_key(LABEL_COMPOSE_VOLUME)
}

fn volume_is_explicitly_managed(metadata: &RuntimeVolumeMetadata) -> bool {
    metadata.labels.get(LABEL_MANAGED).map(String::as_str) == Some("true")
}

fn volume_project_name(labels: &BTreeMap<String, String>) -> Option<String> {
    labels
        .get(LABEL_PROJECT)
        .cloned()
        .or_else(|| labels.get(LABEL_COMPOSE_PROJECT).cloned())
}

type OwnershipHints = BTreeMap<(String, String, String), VolumeOwnershipHint>;
type ProjectStates = BTreeMap<(String, String), ProjectVolumeState>;
type ContainerMounts = BTreeMap<(String, String), Vec<RuntimeVolumeMount>>;

fn running_volume_ownership(
    environments: Vec<DiscoveredRunningEnvironment>,
    mounts_by_container: &ContainerMounts,
) -> (OwnershipHints, ProjectStates) {
    let mut hints = BTreeMap::new();
    let mut states = BTreeMap::new();
    for environment in environments {
        let profile = environment.runtime_profile;
        let project = environment.policy.project_name;
        let mut running_services = BTreeSet::new();
        let mut mounted_names = BTreeSet::new();
        for volume in environment.policy.managed_volumes {
            hints.insert(
                (profile.clone(), project.clone(), volume.name),
                VolumeOwnershipHint {
                    repo_root: environment.repo_root.clone(),
                    service: volume.service,
                    mount_target: volume.mount_target,
                    persist: Some(volume.persist),
                },
            );
        }
        for service in environment.services {
            running_services.insert(service.container_name.clone());
            let service_name = service
                .service
                .unwrap_or_else(|| service.container_name.clone());
            running_services.insert(service_name.clone());
            if let Some(mounts) =
                mounts_by_container.get(&(profile.clone(), service.container_name))
            {
                for mount in mounts {
                    mounted_names.insert(mount.name.clone());
                    hints
                        .entry((profile.clone(), project.clone(), mount.name.clone()))
                        .or_insert_with(|| VolumeOwnershipHint {
                            repo_root: environment.repo_root.clone(),
                            service: service_name.clone(),
                            mount_target: Some(mount.destination.clone()),
                            persist: infer_legacy_persistence(
                                &mount.name,
                                Some(&mount.destination),
                            ),
                        });
                }
            }
        }
        states.insert(
            (profile, project),
            ProjectVolumeState {
                repo_root: environment.repo_root,
                running_services,
                mounted_names,
            },
        );
    }
    (hints, states)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RuntimeVolumeMount {
    pub(super) name: String,
    destination: String,
}

fn volume_is_in_use(
    project_state: Option<&ProjectVolumeState>,
    ownership_hint: Option<&VolumeOwnershipHint>,
    volume_name: &str,
) -> bool {
    let Some(state) = project_state else {
        return false;
    };
    state.mounted_names.contains(volume_name)
        || ownership_hint.is_some_and(|hint| state.running_services.contains(&hint.service))
}

pub(super) fn inspect_runtime_volume_mounts<F>(
    cwd: &Path,
    profile: &str,
    container_name: &str,
    run_runtime_volume_capture: &F,
) -> Result<Vec<RuntimeVolumeMount>, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    let output =
        run_runtime_volume_capture(cwd, profile, &inspect_container_command(container_name))?;
    parse_runtime_volume_mounts(&output.stdout).map_err(EffigyRuntimeError::task_invocation)
}

fn inspect_container_command(container_name: &str) -> DockerCommand {
    DockerCommand {
        program: "docker".to_owned(),
        args: vec!["inspect".to_owned(), container_name.to_owned()],
        description: format!("Inspect container '{container_name}'"),
    }
}

fn parse_runtime_volume_mounts(stdout: &[u8]) -> Result<Vec<RuntimeVolumeMount>, String> {
    let records: Vec<RuntimeInspectRecord> = serde_json::from_slice(stdout).map_err(|error| {
        format!("container inspect did not return a usable mount inventory: {error}")
    })?;
    let [record] = records.as_slice() else {
        return Err("container inspect must return exactly one record".to_owned());
    };
    record
        .mounts
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|mount| mount.mount_type == "volume")
        .map(|mount| {
            let name = mount.name.as_deref().filter(|name| !name.is_empty());
            let destination = mount
                .destination
                .as_deref()
                .filter(|destination| !destination.is_empty());
            let (Some(name), Some(destination)) = (name, destination) else {
                return Err(
                    "container inspect omitted a named volume or its destination".to_owned(),
                );
            };
            Ok(RuntimeVolumeMount {
                name: name.to_owned(),
                destination: destination.to_owned(),
            })
        })
        .collect()
}

fn infer_legacy_volume_details(project_name: &str, volume_name: &str) -> LegacyVolumeInference {
    let suffix = legacy_volume_suffix(project_name, volume_name);
    let service = legacy_service_name(project_name, volume_name);
    let mount_target = infer_legacy_mount_target(suffix.as_deref());
    let persist = infer_legacy_persistence(volume_name, mount_target.as_deref());
    LegacyVolumeInference {
        service,
        mount_target,
        persist,
    }
}

fn legacy_service_name(project_name: &str, volume_name: &str) -> Option<String> {
    let suffix = legacy_volume_suffix(project_name, volume_name)?;
    if let Some(rest) = suffix.strip_prefix("stack-iso-") {
        return Some(rest.split('-').next().unwrap_or("stack").to_owned());
    }
    suffix
        .split(['-', '_'])
        .next()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn legacy_volume_suffix(project_name: &str, volume_name: &str) -> Option<String> {
    let mut rest = volume_name.strip_prefix(project_name)?;
    rest = rest
        .strip_prefix('-')
        .or_else(|| rest.strip_prefix('_'))
        .unwrap_or(rest);
    if let Some(duplicated) = rest.strip_prefix(project_name) {
        rest = duplicated
            .strip_prefix('-')
            .or_else(|| duplicated.strip_prefix('_'))
            .unwrap_or(duplicated);
    }
    (!rest.is_empty()).then(|| rest.to_owned())
}

fn infer_legacy_mount_target(suffix: Option<&str>) -> Option<String> {
    let suffix = suffix?;
    if suffix.contains("cargo-registry") {
        return Some("/usr/local/cargo/registry".to_owned());
    }
    if suffix.contains("cargo-git") {
        return Some("/usr/local/cargo/git".to_owned());
    }
    if suffix.contains("pnpm-store") {
        return Some("/home/dev/.local/share/pnpm/store".to_owned());
    }
    let (_, raw_target) = suffix.split_once('-')?;
    let normalized = raw_target.replace("node-modules", "node_modules");
    if normalized.ends_with("vendor")
        || normalized.ends_with("node_modules")
        || normalized.ends_with("target")
    {
        return Some(format!("/{}", normalized.replace('-', "/")));
    }
    None
}

fn infer_legacy_persistence(volume_name: &str, mount_target: Option<&str>) -> Option<bool> {
    if volume_name.contains("-data") {
        return Some(true);
    }
    if volume_name.contains("cargo-registry")
        || volume_name.contains("cargo-git")
        || volume_name.contains("pnpm-store")
        || mount_target.is_some_and(|target| {
            target.ends_with("/vendor")
                || target.ends_with("/node_modules")
                || target.ends_with("/target")
        })
    {
        return Some(false);
    }
    None
}

fn should_skip_legacy_noise_volume(
    volume_name: &str,
    service: Option<&str>,
    persist: Option<bool>,
) -> bool {
    volume_name.starts_with("efi-iso-") && service.is_none() && persist.is_none()
}

pub(super) fn verify_repo_prune_volume<F>(
    repo_root: &Path,
    volume: &ContainerVolumeGlobalEntry,
    capture: &F,
    allow_persistent: bool,
) -> Result<bool, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    use super::volume_io::inspect_runtime_volume_metadata_batch_strict;
    use effigy_containers::verify_volume_checkout_labels;

    // Inventory can infer ownership from a project name. Only the volume's
    // own checkout labels on the endpoint being pruned can authorize removal.
    let metadata = inspect_runtime_volume_metadata_batch_strict(
        repo_root,
        &volume.profile,
        std::slice::from_ref(&volume.name),
        capture,
    )?;
    let [metadata] = metadata.as_slice() else {
        return Err(EffigyRuntimeError::task_invocation(format!(
            "volume inspect returned unexpected entries for `{}`",
            volume.name
        )));
    };
    if !volume_has_effigy_ownership_signal(metadata)
        || !allow_persistent
            && metadata
                .labels
                .get(LABEL_PERSIST)
                .is_some_and(|value| value.eq_ignore_ascii_case("true"))
    {
        return Ok(false);
    }

    Ok(
        verify_volume_checkout_labels(&volume.name, repo_root, &metadata.labels, false)
            .unwrap_or(false),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeclaredRepoVolumes {
    repo_root: String,
    by_project: BTreeMap<String, DeclaredProjectVolumes>,
    running_projects: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeclaredProjectVolumes {
    runtime_names: BTreeSet<String>,
    mount_keys: BTreeSet<DeclaredMountKey>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DeclaredMountKey {
    service: String,
    mount_target: Option<String>,
    persist: bool,
}

impl DeclaredRepoVolumes {
    fn load(repo_root: &Path) -> Result<Self, EffigyRuntimeError> {
        let policies = load_all_container_policies(repo_root).map_err(|error| {
            EffigyRuntimeError::task_invocation(format!(
                "failed to load container policies for `{}`: {error}",
                repo_root.display()
            ))
        })?;
        let mut by_project = BTreeMap::<String, DeclaredProjectVolumes>::new();
        for policy in policies {
            let declared = by_project
                .entry(policy.project_name.clone())
                .or_insert_with(|| DeclaredProjectVolumes {
                    runtime_names: BTreeSet::new(),
                    mount_keys: BTreeSet::new(),
                });
            for volume in policy.managed_volumes {
                declared
                    .runtime_names
                    .insert(effigy_containers::compact_named_volume_name(&volume.name));
                declared.runtime_names.insert(volume.name);
                declared.mount_keys.insert(DeclaredMountKey {
                    service: volume.service,
                    mount_target: volume.mount_target,
                    persist: volume.persist,
                });
            }
        }
        Ok(Self {
            repo_root: repo_root.display().to_string(),
            by_project,
            running_projects: BTreeSet::new(),
        })
    }

    fn matches_entry(&self, entry: &ContainerVolumeGlobalEntry) -> bool {
        entry.repo_root.as_deref() == Some(self.repo_root.as_str())
            || entry
                .project_name
                .as_deref()
                .is_some_and(|project| self.by_project.contains_key(project))
    }

    fn reconcile_entry(&self, mut entry: ContainerVolumeGlobalEntry) -> ContainerVolumeGlobalEntry {
        let Some(project_name) = entry.project_name.as_deref() else {
            return entry;
        };
        let Some(declared) = self.by_project.get(project_name) else {
            return entry;
        };

        if entry.repo_root.is_none() {
            entry.repo_root = Some(self.repo_root.clone());
        }
        if entry.persist == Some(true)
            || should_skip_legacy_noise_volume(&entry.name, entry.service.as_deref(), entry.persist)
        {
            entry.orphaned = false;
            entry.orphan_reason = None;
            return entry;
        }
        if entry.in_use {
            return entry;
        }
        let declared_match = declared.runtime_names.contains(&entry.name)
            || entry
                .mount_target
                .as_ref()
                .zip(entry.service.as_deref())
                .map(|(mount_target, service)| DeclaredMountKey {
                    service: service.to_owned(),
                    mount_target: Some(mount_target.clone()),
                    persist: entry.persist.unwrap_or(false),
                })
                .is_some_and(|key| declared.mount_keys.contains(&key));
        if declared_match {
            entry.orphaned = false;
            entry.orphan_reason = None;
            return entry;
        }

        let is_legacy_generated_volume = entry.name.starts_with("efv-")
            && entry.service.is_none()
            && entry.mount_target.is_none()
            && entry.persist.is_none();
        let can_mark_stale = entry.service.is_some()
            || entry.mount_target.is_some()
            || self.running_projects.contains(project_name)
            || is_legacy_generated_volume;
        if can_mark_stale {
            entry.orphaned = true;
            entry.orphan_reason = Some("no-longer-declared".to_owned());
        }
        entry
    }
}

pub(super) fn explicitly_disposable(metadata: &RuntimeVolumeMetadata) -> bool {
    metadata
        .labels
        .get(LABEL_PERSIST)
        .is_some_and(|value| value.eq_ignore_ascii_case("false"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MissingCheckout {
    repo_root: PathBuf,
    checkout: Option<PathBuf>,
}

impl MissingCheckout {
    pub(super) fn prove(metadata: &RuntimeVolumeMetadata) -> Result<Self, String> {
        let repo_root = metadata.labels.get(LABEL_REPO_ROOT).ok_or_else(|| {
            format!(
                "volume `{}` has no `{LABEL_REPO_ROOT}` label",
                metadata.name
            )
        })?;
        let paths = Self {
            repo_root: PathBuf::from(repo_root),
            checkout: metadata.labels.get(CHECKOUT_LABEL).map(PathBuf::from),
        };
        paths.recheck(&metadata.name)?;
        Ok(paths)
    }

    pub(super) fn recheck(&self, name: &str) -> Result<(), String> {
        for path in std::iter::once(&self.repo_root).chain(self.checkout.as_ref()) {
            match checkout_state(path) {
                CheckoutState::Missing => {}
                CheckoutState::Present => {
                    return Err(format!(
                        "volume `{name}` belongs to existing checkout `{}`",
                        path.display()
                    ))
                }
                CheckoutState::Unknown(reason) => {
                    return Err(format!(
                        "volume `{name}` checkout `{}` could not be resolved: {reason}",
                        path.display()
                    ))
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckoutState {
    Missing,
    Present,
    Unknown(String),
}

pub fn checkout_state(path: &Path) -> CheckoutState {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return CheckoutState::Unknown(
            "checkout path must be absolute and contain no parent traversal".to_owned(),
        );
    }
    // Check each ancestor when a lookup returns NotFound. A dangling symlink
    // is present, and a missing descendant through it is not proof of absence.
    let path: PathBuf = path.components().collect();
    for ancestor in path.ancestors() {
        match ancestor.symlink_metadata() {
            Ok(_) if ancestor == path => return CheckoutState::Present,
            Ok(_) => {
                return match ancestor.metadata() {
                    Ok(metadata) if metadata.is_dir() => {
                        missing_checkout_state(&path, ancestor, &metadata)
                    }
                    Ok(_) => CheckoutState::Unknown(format!(
                        "checkout ancestor `{}` is not a directory",
                        ancestor.display()
                    )),
                    Err(error) => CheckoutState::Unknown(error.to_string()),
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return CheckoutState::Unknown(error.to_string()),
        }
    }
    CheckoutState::Unknown("could not resolve a checkout ancestor".to_owned())
}

fn missing_checkout_state(
    path: &Path,
    ancestor: &Path,
    metadata: &std::fs::Metadata,
) -> CheckoutState {
    let resolved = match ancestor.canonicalize() {
        Ok(resolved) => resolved,
        Err(error) => return CheckoutState::Unknown(error.to_string()),
    };
    // Follow surviving aliases too. A mount directory can disappear when its
    // drive detaches, or remain as an ordinary directory on the parent disk.
    let resolved_path = resolved.join(path.strip_prefix(ancestor).expect("checkout ancestor"));
    for mount_parent in ["/Volumes", "/mnt", "/media", "/run/media"].map(Path::new) {
        if (path.starts_with(mount_parent) || resolved_path.starts_with(mount_parent))
            && !checkout_mount_is_available(mount_parent, metadata)
        {
            return CheckoutState::Unknown(format!(
                "checkout mount under `{}` could not be confirmed",
                mount_parent.display()
            ));
        }
    }
    CheckoutState::Missing
}

#[cfg(unix)]
fn checkout_mount_is_available(mount_parent: &Path, ancestor: &std::fs::Metadata) -> bool {
    mount_parent
        .metadata()
        .is_ok_and(|parent| parent.dev() != ancestor.dev())
}

#[cfg(not(unix))]
fn checkout_mount_is_available(_: &Path, _: &std::fs::Metadata) -> bool {
    false
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RepoOwnershipState {
    RepoMissing,
    Declared(BTreeSet<String>),
    Unresolved(String),
}

fn orphan_reason(
    repo_root: &str,
    runtime_name: &str,
    logical_name: &str,
    ownership_cache: &mut BTreeMap<String, RepoOwnershipState>,
) -> Result<Option<String>, String> {
    let state = ownership_cache
        .entry(repo_root.to_owned())
        .or_insert_with(|| load_repo_ownership(repo_root));
    Ok(match state {
        RepoOwnershipState::RepoMissing => Some("repo-missing".to_owned()),
        RepoOwnershipState::Declared(volumes) => (!volumes.contains(runtime_name)
            && !volumes.contains(logical_name))
        .then(|| "no-longer-declared".to_owned()),
        RepoOwnershipState::Unresolved(error) => return Err(error.clone()),
    })
}

fn load_repo_ownership(repo_root: &str) -> RepoOwnershipState {
    let root = Path::new(repo_root);
    let unresolved = |error: &dyn std::fmt::Display| {
        RepoOwnershipState::Unresolved(format!(
            "could not determine volume ownership for `{repo_root}`: {error}"
        ))
    };
    match checkout_state(root) {
        CheckoutState::Missing => return RepoOwnershipState::RepoMissing,
        CheckoutState::Present => {}
        CheckoutState::Unknown(reason) => return unresolved(&reason),
    }
    match effigy_core::repo_markers::task_manifest_path(root).metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return unresolved(&"the manifest path is not a file"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return unresolved(&"checkout has no Effigy manifest")
        }
        Err(error) => return unresolved(&error),
    }
    match load_all_container_policies(root) {
        Ok(policies) => RepoOwnershipState::Declared(
            policies
                .into_iter()
                .flat_map(|policy| policy.managed_volumes)
                .flat_map(|volume| {
                    [
                        effigy_containers::compact_named_volume_name(&volume.name),
                        volume.name,
                    ]
                })
                .collect(),
        ),
        Err(error) => unresolved(&error),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        collect_volume_inventory, infer_legacy_volume_details, parse_runtime_volume_mounts,
        should_skip_legacy_noise_volume, volume_has_effigy_ownership_signal, volume_is_in_use,
        volume_project_name, DeclaredMountKey, DeclaredProjectVolumes, DeclaredRepoVolumes,
        ProjectVolumeState, VolumeOwnershipHint, VOLUME_BATCH_SIZE,
    };
    use crate::EffigyRuntimeError;
    use effigy_catalog::volumes::{DockerCommand, RuntimeVolumeMetadata};
    use effigy_containers::{
        exec::{
            RunningComposeContainerInventory, RuntimeInventoryFailure, RuntimeInventoryProfile,
        },
        volume_list_report, ContainerVolumeGlobalEntry,
    };
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet};
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::process::{ExitStatus, Output};

    fn output(stdout: impl Into<Vec<u8>>) -> Output {
        Output {
            status: ExitStatus::from_raw(0),
            stdout: stdout.into(),
            stderr: Vec::new(),
        }
    }

    #[test]
    fn volume_inventory_does_not_report_a_declared_compact_mount_as_orphaned() {
        let fixture = tempfile::tempdir().expect("inventory fixture");
        std::fs::write(
            fixture.path().join("effigy.toml"),
            r#"
[containers]
default = "web"

[containers.web]
primary_service = "workspace"

[containers.web.services.workspace]
catalog = "workspace-rust-bun"
working_subdir = "."
"#,
        )
        .unwrap();
        let policy = effigy_containers::load_all_container_policies(fixture.path())
            .unwrap()
            .remove(0);
        let declared = &policy.managed_volumes[0].name;
        let compact = effigy_containers::compact_named_volume_name(declared);
        let stale = "efv-old-mount";
        let inspect = json!([&compact, stale].map(|name| json!({
            "Name": name,
            "Labels": {
                "com.effigy.managed": "true",
                "com.effigy.project": policy.project_name,
                "com.effigy.repo-root": fixture.path(),
                "com.effigy.persist": "false",
            },
        })));
        let running = RunningComposeContainerInventory {
            profiles: vec![RuntimeInventoryProfile::Docker],
            rows: vec![effigy_containers::exec::RunningComposeContainerProfiled {
                profile: "docker".to_owned(),
                row: effigy_containers::exec::RunningComposeContainer {
                    container_name: "mounting-container".to_owned(),
                    status: "Up 1 second".into(),
                    ports: Vec::new(),
                    project_name: None,
                    working_dir: None,
                    service: None,
                    oneoff: false,
                },
            }],
            ..Default::default()
        };
        let capture = |_: &Path, _: &str, command: &DockerCommand| match command.args[0].as_str() {
            "inspect" => Ok(output(
                json!([{"Mounts": [{"Type": "volume", "Name": compact, "Destination": "/cache"}]}])
                    .to_string(),
            )),
            "volume" if command.args[1] == "ls" => Ok(output(format!("{compact}\n{stale}\n"))),
            "volume" if command.args[1] == "inspect" => Ok(output(inspect.to_string())),
            _ => panic!("unexpected fake command: {}", command.args.join(" ")),
        };
        let inventory = collect_volume_inventory(fixture.path(), true, running, &capture);
        assert!(inventory.failures.is_empty(), "{:?}", inventory.failures);
        assert_eq!(inventory.entries.len(), 1);
        assert_eq!(inventory.entries[0].name, stale);
        assert!(inventory.global_prune_candidates.is_empty());
    }

    #[test]
    fn volume_inventory_batches_large_profiles_and_protects_persistent_data() {
        let fixture = tempfile::tempdir().expect("inventory fixture");
        let missing_checkout = fixture.path().join("removed-checkout");
        let managed = json!({
            "com.effigy.managed": "true",
            "com.effigy.project": "myapp-dev",
            "com.effigy.repo-root": missing_checkout,
            "com.effigy.persist": "true",
        });
        let mut ephemeral = managed.clone();
        ephemeral["com.effigy.persist"] = json!("false");
        let legacy = json!({
            "com.docker.compose.project": "myapp-dev",
            "com.docker.compose.volume": "myapp-dev-legacy-data",
        });
        let names = [
            "myapp-dev-db-data",
            "myapp-dev-app-cache",
            "myapp-dev-legacy-data",
            "myapp-dev-foreign",
            "efi-iso-managed",
        ];
        let labels = BTreeMap::from([
            (names[0], managed),
            (names[1], ephemeral),
            (names[2], legacy),
            (
                names[3],
                json!({"com.effigy.managed": "false", "com.effigy.project": "myapp-dev"}),
            ),
            (names[4], json!({"com.effigy.managed": "true"})),
        ]);
        let listed = names
            .into_iter()
            .map(str::to_owned)
            .chain((0..3105).map(|index| format!("unlabelled-{index:04}")))
            .collect::<Vec<_>>()
            .join("\n");
        let batches = std::cell::Cell::new(0);
        let capture = |_: &Path, profile: &str, command: &DockerCommand| {
            assert!(command.args.len() >= 2);
            match (profile, command.args[1].as_str()) {
                ("docker", "ls") => Ok(output("")),
                ("effigy", "ls") => Ok(output(listed.clone())),
                ("effigy", "inspect") => {
                    let chunk = &command.args[2..];
                    assert!(chunk.len() <= VOLUME_BATCH_SIZE);
                    batches.set(batches.get() + 1);
                    let records = chunk
                        .iter()
                        .map(|name| {
                            json!({
                                "Name": name,
                                "Labels": labels.get(name.as_str()),
                            })
                        })
                        .collect::<Vec<_>>();
                    Ok(output(json!(records).to_string()))
                }
                _ => panic!(
                    "unexpected test provider command for {profile}: {}",
                    command.args.join(" ")
                ),
            }
        };
        let running = || RunningComposeContainerInventory {
            profiles: vec![
                RuntimeInventoryProfile::Docker,
                RuntimeInventoryProfile::Colima("effigy".to_owned()),
            ],
            ..Default::default()
        };

        let inventory = collect_volume_inventory(fixture.path(), false, running(), &capture);
        assert!(inventory.failures.is_empty(), "{:?}", inventory.failures);
        assert_eq!(
            batches.get(),
            (3105 + names.len()).div_ceil(VOLUME_BATCH_SIZE)
        );
        assert_eq!(inventory.entries.len(), 4);
        for name in [names[0], names[2]] {
            let entry = inventory
                .entries
                .iter()
                .find(|entry| entry.name == name)
                .expect("persistent volume");
            assert_eq!(entry.persist, Some(true));
            assert!(!entry.orphaned);
            assert_eq!(entry.profile, "effigy");
            assert_eq!(entry.backend, "containerd");
        }
        let orphan_inventory = collect_volume_inventory(fixture.path(), true, running(), &capture);
        assert!(orphan_inventory.failures.is_empty());
        let orphans = orphan_inventory.entries;
        assert_eq!(orphans.len(), 1);
        assert_eq!(orphans[0].name, names[1]);
        assert_eq!(orphans[0].orphan_reason.as_deref(), Some("repo-missing"));
    }

    #[test]
    fn volume_inventory_reports_partial_profiles_and_refuses_prune_evidence() {
        let fixture = tempfile::tempdir().expect("inventory fixture");
        let listed = (0..(2 * VOLUME_BATCH_SIZE + 1))
            .map(|index| format!("vol-{index:04}"))
            .collect::<Vec<_>>()
            .join("\n");
        let running = RunningComposeContainerInventory {
            profiles: vec![
                RuntimeInventoryProfile::Docker,
                RuntimeInventoryProfile::Colima("effigy".to_owned()),
            ],
            failures: vec![RuntimeInventoryFailure {
                backend: "colima".to_owned(),
                profile: "effigy".to_owned(),
                error: "container listing unavailable".to_owned(),
                stopped_profile: false,
            }],
            ..Default::default()
        };
        let last_name = format!("vol-{:04}", 2 * VOLUME_BATCH_SIZE);
        let capture = |_: &Path, profile: &str, command: &DockerCommand| match (
            profile,
            command.args[1].as_str(),
        ) {
            ("docker", "ls") => Err(EffigyRuntimeError::task_invocation("volume listing failed")),
            ("effigy", "ls") => Ok(output(listed.clone())),
            ("effigy", "inspect") if command.args[2] == "vol-0000" => {
                Err(EffigyRuntimeError::task_invocation("provider disconnected"))
            }
            ("effigy", "inspect") if command.args[2] == last_name => {
                let records = json!([{"Name": last_name, "Labels": {
                    "com.effigy.managed": "true",
                    "com.effigy.repo-root": fixture.path().join("missing"),
                    "com.effigy.persist": "false",
                }}]);
                Ok(output(records.to_string()))
            }
            ("effigy", "inspect") => Ok(output("[]")),
            _ => panic!(
                "unexpected test provider command for {profile}: {}",
                command.args.join(" ")
            ),
        };
        let inventory = collect_volume_inventory(fixture.path(), true, running, &capture);
        assert_eq!(inventory.entries.len(), 1, "{:?}", inventory.failures);
        assert_eq!(inventory.entries[0].name, last_name);
        let report = volume_list_report(
            "test inventory",
            Some("orphans"),
            &inventory.entries,
            &inventory.failures,
        );
        assert_eq!(report.json["schema"], "effigy.container.volume-list.v1");
        assert_eq!(report.json["complete"], false);
        let failures = report.json["failures"]
            .as_array()
            .expect("profile failures");
        assert_eq!(failures.len(), 4);
        assert!(failures
            .iter()
            .any(|failure| failure["profile"] == "docker" && failure["stage"] == "volume-list"));
        assert!(failures
            .iter()
            .any(|failure| failure["profile"] == "effigy" && failure["stage"] == "container-list"));
        assert_eq!(
            failures
                .iter()
                .filter(|failure| failure["profile"] == "effigy"
                    && failure["stage"] == "volume-inspect")
                .count(),
            2
        );
        assert!(report
            .success_text
            .contains("[partial] 1 Effigy-managed volume"));
        let error = inventory
            .require_readable_endpoint()
            .expect_err("both endpoints failed");
        assert!(error
            .to_string()
            .contains("could not read any target endpoint"));
    }

    #[test]
    fn volume_inventory_distinguishes_empty_profiles_from_failed_discovery() {
        let fixture = tempfile::tempdir().expect("inventory fixture");
        let capture = |_: &Path, _: &str, command: &DockerCommand| {
            assert_eq!(command.args, ["volume", "ls", "--format", "{{.Name}}"]);
            Ok(output(""))
        };
        let running = RunningComposeContainerInventory {
            profiles: vec![RuntimeInventoryProfile::Docker],
            ..Default::default()
        };
        let empty = collect_volume_inventory(fixture.path(), true, running.clone(), &capture);
        let report = volume_list_report(
            "test inventory",
            Some("orphans"),
            &empty.entries,
            &empty.failures,
        );
        assert_eq!(report.json["complete"], true);
        assert_eq!(report.json["failures"], json!([]));
        assert!(report
            .success_text
            .contains("no orphaned Effigy-managed volumes"));

        let mut running = running;
        running.failures.push(RuntimeInventoryFailure {
            backend: "colima".to_owned(),
            profile: "profile-list".to_owned(),
            error: "Colima profile discovery failed".to_owned(),
            stopped_profile: false,
        });
        let failed = collect_volume_inventory(fixture.path(), true, running, &capture);
        let report = volume_list_report(
            "test inventory",
            Some("orphans"),
            &failed.entries,
            &failed.failures,
        );
        assert_eq!(report.json["complete"], false);
        assert_eq!(report.json["failures"][0]["stage"], "profile-list");
        assert!(report
            .success_text
            .contains("[partial] 0 Effigy-managed volumes"));
        assert!(!report.success_text.contains("no orphaned"));
    }

    #[test]
    fn declared_volume_is_in_use_when_its_service_is_running() {
        let state = ProjectVolumeState {
            repo_root: "/tmp/contact-patch".to_owned(),
            mounted_names: BTreeSet::new(),
            running_services: BTreeSet::from(["postgres".to_owned()]),
        };
        let hint = VolumeOwnershipHint {
            repo_root: "/tmp/contact-patch".to_owned(),
            service: "postgres".to_owned(),
            mount_target: Some("/var/lib/postgresql/data".to_owned()),
            persist: Some(true),
        };

        assert!(volume_is_in_use(
            Some(&state),
            Some(&hint),
            "contact-patch-dev-postgres-data"
        ));
        assert!(!volume_is_in_use(
            Some(&state),
            Some(&VolumeOwnershipHint {
                service: "workspace".to_owned(),
                ..hint.clone()
            }),
            "contact-patch-dev-workspace-data"
        ));
    }

    #[test]
    fn mounted_volume_stays_in_use_without_a_service_hint() {
        let state = ProjectVolumeState {
            repo_root: "/tmp/contact-patch".to_owned(),
            mounted_names: BTreeSet::from(["contact-patch-dev-postgres-data".to_owned()]),
            running_services: BTreeSet::new(),
        };

        assert!(volume_is_in_use(
            Some(&state),
            None,
            "contact-patch-dev-postgres-data"
        ));
        // With no discovered project state at all, nothing counts as in use.
        assert!(!volume_is_in_use(
            None,
            None,
            "contact-patch-dev-postgres-data"
        ));
    }

    #[test]
    fn legacy_compose_labeled_volume_counts_as_owned_signal() {
        let metadata = RuntimeVolumeMetadata {
            name: "legacy-volume".to_owned(),
            mount_point: None,
            size_bytes: None,
            labels: BTreeMap::from([
                (
                    "com.docker.compose.project".to_owned(),
                    "legacy-project".to_owned(),
                ),
                (
                    "com.docker.compose.volume".to_owned(),
                    "legacy-project-app-vendor".to_owned(),
                ),
            ]),
        };

        assert!(volume_has_effigy_ownership_signal(&metadata));
    }

    #[test]
    fn project_name_prefers_effigy_label_before_legacy_compose_label() {
        let labels = BTreeMap::from([
            ("com.effigy.project".to_owned(), "fresh-project".to_owned()),
            (
                "com.docker.compose.project".to_owned(),
                "legacy-project".to_owned(),
            ),
        ]);

        assert_eq!(
            volume_project_name(&labels).as_deref(),
            Some("fresh-project")
        );
    }

    #[test]
    fn legacy_inference_recovers_common_php_app_volume_details() {
        let inferred = infer_legacy_volume_details("cbs-dev", "cbs-dev-app-var-www-cbs-vendor");

        assert_eq!(inferred.service.as_deref(), Some("app"));
        assert_eq!(
            inferred.mount_target.as_deref(),
            Some("/var/www/cbs/vendor")
        );
        assert_eq!(inferred.persist, Some(false));
    }

    #[test]
    fn legacy_inference_marks_data_volumes_persistent() {
        let inferred = infer_legacy_volume_details("cbs-dev", "cbs-dev-db-data");

        assert_eq!(inferred.service.as_deref(), Some("db"));
        assert_eq!(inferred.mount_target, None);
        assert_eq!(inferred.persist, Some(true));
    }

    #[test]
    fn efi_iso_noise_volume_is_skipped() {
        assert!(should_skip_legacy_noise_volume(
            "efi-iso-929cd8baf57d3eb2",
            None,
            None
        ));
        assert!(!should_skip_legacy_noise_volume(
            "cbs-dev-db-data",
            Some("db"),
            Some(true)
        ));
    }

    #[test]
    fn parse_runtime_volume_mounts_reads_named_volume_destinations() {
        let mounts = parse_runtime_volume_mounts(
            br#"[{
              "Mounts": [
                { "Type": "bind", "Source": "/tmp/repo", "Destination": "/workspace-root/repo" },
                { "Type": "volume", "Name": "efv-123", "Destination": "/var/www/cbs/vendor" },
                { "Type": "volume", "Name": "cbs-dev-db-data", "Destination": "/var/lib/mysql" }
              ]
            }]"#,
        )
        .expect("mount inventory");

        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].name, "efv-123");
        assert_eq!(mounts[0].destination, "/var/www/cbs/vendor");
        assert_eq!(mounts[1].name, "cbs-dev-db-data");
        assert_eq!(mounts[1].destination, "/var/lib/mysql");
    }

    /// Reconciliation inputs shared by the stale-marking tests.
    fn declared_repo(running_projects: BTreeSet<String>) -> DeclaredRepoVolumes {
        DeclaredRepoVolumes {
            repo_root: "/tmp/workspace-app-reference".to_owned(),
            by_project: BTreeMap::from([(
                "workspace-app-reference-dev".to_owned(),
                DeclaredProjectVolumes {
                    runtime_names: BTreeSet::from([
                        "workspace-app-reference-dev-postgres-data".to_owned()
                    ]),
                    mount_keys: BTreeSet::new(),
                },
            )]),
            running_projects,
        }
    }

    fn legacy_generated_entry() -> ContainerVolumeGlobalEntry {
        ContainerVolumeGlobalEntry {
            name: "efv-f1958972bdd653b9".to_owned(),
            backend: "containerd".to_owned(),
            profile: "effigy".to_owned(),
            project_name: Some("workspace-app-reference-dev".to_owned()),
            repo_root: None,
            service: None,
            mount_target: None,
            persist: None,
            size_bytes: Some(5_700_000_000),
            in_use: false,
            orphaned: false,
            orphan_reason: None,
        }
    }

    #[test]
    fn repo_scope_marks_legacy_generated_volumes_stale_and_backfills_repo_root() {
        let running = declared_repo(BTreeSet::from(["workspace-app-reference-dev".to_owned()]));
        let reconciled = running.reconcile_entry(legacy_generated_entry());
        assert_eq!(
            reconciled.repo_root.as_deref(),
            Some("/tmp/workspace-app-reference")
        );
        assert!(reconciled.orphaned);
        assert_eq!(
            reconciled.orphan_reason.as_deref(),
            Some("no-longer-declared")
        );

        // The generated-volume arm marks stale even with nothing running.
        let stopped = declared_repo(BTreeSet::new());
        let reconciled = stopped.reconcile_entry(legacy_generated_entry());
        assert!(reconciled.orphaned);
        assert_eq!(
            reconciled.orphan_reason.as_deref(),
            Some("no-longer-declared")
        );
    }

    #[test]
    fn repo_scope_keeps_entries_matching_declared_service_mount_keys() {
        let declared = DeclaredRepoVolumes {
            repo_root: "/tmp/workspace-app-reference".to_owned(),
            by_project: BTreeMap::from([(
                "workspace-app-reference-dev".to_owned(),
                DeclaredProjectVolumes {
                    runtime_names: BTreeSet::new(),
                    mount_keys: BTreeSet::from([DeclaredMountKey {
                        service: "postgres".to_owned(),
                        mount_target: Some("/var/lib/postgresql/data".to_owned()),
                        persist: true,
                    }]),
                },
            )]),
            running_projects: BTreeSet::new(),
        };
        let reconciled = declared.reconcile_entry(ContainerVolumeGlobalEntry {
            name: "workspace-app-reference-dev-db-data".to_owned(),
            backend: "containerd".to_owned(),
            profile: "effigy".to_owned(),
            project_name: Some("workspace-app-reference-dev".to_owned()),
            repo_root: None,
            service: Some("postgres".to_owned()),
            mount_target: Some("/var/lib/postgresql/data".to_owned()),
            persist: Some(true),
            size_bytes: Some(65_000_000),
            in_use: false,
            orphaned: true,
            orphan_reason: Some("no-longer-declared".to_owned()),
        });

        assert!(!reconciled.orphaned);
        assert_eq!(reconciled.orphan_reason, None);
        assert_eq!(
            reconciled.repo_root.as_deref(),
            Some("/tmp/workspace-app-reference")
        );
    }

    #[test]
    fn repo_scope_marks_undeclared_volumes_of_running_projects_stale() {
        let declared = DeclaredRepoVolumes {
            repo_root: "/tmp/workspace-app-reference".to_owned(),
            by_project: BTreeMap::from([(
                "workspace-app-reference-dev".to_owned(),
                DeclaredProjectVolumes {
                    runtime_names: BTreeSet::new(),
                    mount_keys: BTreeSet::new(),
                },
            )]),
            running_projects: BTreeSet::from(["workspace-app-reference-dev".to_owned()]),
        };
        let reconciled = declared.reconcile_entry(ContainerVolumeGlobalEntry {
            name: "foreign-leftover-data".to_owned(),
            backend: "containerd".to_owned(),
            profile: "effigy".to_owned(),
            project_name: Some("workspace-app-reference-dev".to_owned()),
            repo_root: None,
            service: None,
            mount_target: None,
            persist: None,
            size_bytes: Some(1_000),
            in_use: false,
            orphaned: false,
            orphan_reason: None,
        });

        assert!(reconciled.orphaned);
        assert_eq!(
            reconciled.orphan_reason.as_deref(),
            Some("no-longer-declared")
        );
    }

    #[test]
    fn repo_scope_keeps_current_runtime_name_declared() {
        let declared = DeclaredRepoVolumes {
            repo_root: "/tmp/workspace-app-reference".to_owned(),
            by_project: BTreeMap::from([(
                "workspace-app-reference-dev".to_owned(),
                DeclaredProjectVolumes {
                    runtime_names: BTreeSet::from([
                        "workspace-app-reference-dev-postgres-data".to_owned()
                    ]),
                    mount_keys: BTreeSet::from([DeclaredMountKey {
                        service: "postgres".to_owned(),
                        mount_target: Some("/var/lib/postgresql/data".to_owned()),
                        persist: true,
                    }]),
                },
            )]),
            running_projects: BTreeSet::new(),
        };
        let reconciled = declared.reconcile_entry(ContainerVolumeGlobalEntry {
            name: "workspace-app-reference-dev-postgres-data".to_owned(),
            backend: "containerd".to_owned(),
            profile: "effigy".to_owned(),
            project_name: Some("workspace-app-reference-dev".to_owned()),
            repo_root: None,
            service: Some("postgres".to_owned()),
            mount_target: None,
            persist: Some(true),
            size_bytes: Some(65_000_000),
            in_use: false,
            orphaned: true,
            orphan_reason: Some("no-longer-declared".to_owned()),
        });

        assert!(!reconciled.orphaned);
        assert_eq!(reconciled.orphan_reason, None);
    }

    #[test]
    fn labelled_cache_of_live_stopped_checkout_and_uncertain_persistent_volume_survive_global_orphan_prune(
    ) {
        let live_checkout = tempfile::tempdir().expect("live checkout");
        let root = live_checkout.path().canonicalize().expect("canonical root");
        std::fs::write(
            root.join("effigy.toml"),
            r#"
[containers]
default = "web"

[containers.web]
primary_service = "workspace"

[containers.web.services.workspace]
catalog = "workspace-rust-bun"
working_subdir = "."
"#,
        )
        .expect("write manifest");
        let missing_checkout = root.join("deleted-checkout");
        let live_cache = "efv-livecache01";
        let uncertain_persistent = "efv-uncertain01";
        let inspect = json!([
            {
                "Name": live_cache,
                "Labels": {
                    "com.effigy.managed": "true",
                    "com.effigy.project": "live-web",
                    "com.effigy.volume-name": live_cache,
                    "com.effigy.service": "workspace",
                    "com.effigy.mount-target": "/workspace/node_modules",
                    "com.effigy.persist": "false",
                    "com.effigy.repo-root": root,
                    "com.effigy.checkout": root,
                    "com.docker.compose.project": "live-web",
                    "com.docker.compose.volume": live_cache,
                }
            },
            {
                "Name": uncertain_persistent,
                "Labels": {
                    "com.effigy.managed": "true",
                    "com.effigy.project": "gone-web",
                    "com.effigy.volume-name": uncertain_persistent,
                    "com.effigy.service": "workspace",
                    "com.effigy.mount-target": "/var/app/custom-state",
                    "com.effigy.persist": "true",
                    "com.effigy.repo-root": missing_checkout,
                    "com.effigy.checkout": missing_checkout,
                    "com.docker.compose.project": "gone-web",
                    "com.docker.compose.volume": uncertain_persistent,
                }
            }
        ]);
        // Stopped checkout: running inventory has the endpoint but zero running containers.
        let running = RunningComposeContainerInventory {
            profiles: vec![RuntimeInventoryProfile::Colima("effigy".to_owned())],
            rows: Vec::new(),
            ..Default::default()
        };
        let capture = |_: &Path, _: &str, command: &DockerCommand| match (
            command.args[0].as_str(),
            command.args.get(1).map(String::as_str),
        ) {
            ("volume", Some("ls")) => Ok(output(format!("{live_cache}\n{uncertain_persistent}\n"))),
            ("volume", Some("inspect")) => Ok(output(inspect.to_string())),
            _ => panic!("unexpected fake command: {}", command.args.join(" ")),
        };

        let inventory = collect_volume_inventory(&root, true, running, &capture);
        assert!(inventory.failures.is_empty(), "{:?}", inventory.failures);
        assert!(
            inventory.global_prune_candidates.is_empty(),
            "neither live-checkout cache nor persistent volume may enter global orphan prune: {:?}",
            inventory.global_prune_candidates.keys().collect::<Vec<_>>()
        );
        assert!(
            !inventory
                .entries
                .iter()
                .any(|entry| entry.name == uncertain_persistent),
            "uncertain persistent volume is not reported as orphaned: {:?}",
            inventory.entries
        );
    }
}
