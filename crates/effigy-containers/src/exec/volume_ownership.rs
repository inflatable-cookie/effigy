//! Check the selected runtime's volume labels at the point of reuse or removal.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;
use std::process::Output;
use std::time::{Duration, Instant};

use effigy_catalog::volumes::{inspect_volumes_command, remove_volume_command, ManagedVolume};
use effigy_kernel::ctx::{CancelToken, EffectClass};
use effigy_kernel::gate::{Gate, GateGuard, Wait};
use effigy_kernel::id::ResourceId;
use effigy_kernel::root::StateRoot;
use serde::{Deserialize, Serialize};
use serde_yaml::Value;

use crate::compose::{compose_target_for_repo, ComposeTarget};
use crate::policy::data_from::{
    borrowed_volume_ensure_commands, checkout_volume_create_command, peer_project_name,
    workspace_data_volume_create_command,
};
use crate::runtime::scope::{
    verify_volume_checkout_labels, CHECKOUT_LABEL, COMPOSE_PROJECT_LABEL, MANAGED_LABEL,
    MOUNT_TARGET_LABEL, PERSIST_LABEL, PROJECT_LABEL, REPO_ROOT_LABEL, SCOPE_LABEL, SERVICE_LABEL,
    VOLUME_NAME_LABEL,
};
use crate::workspace::WorkspaceDataVolume;
use crate::EffectiveContainerPolicy;

use super::{run_backend_invocation_until, ContainerExecError};

const VOLUME_CHECK_BUDGET: Duration = Duration::from_secs(20);
const CREATE_NONCE_LABEL: &str = "com.effigy.create-nonce";

fn next_create_nonce() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{pid:x}-{nanos:x}-{seq:x}")
}

fn attach_create_nonce(command: &mut effigy_catalog::volumes::DockerCommand, nonce: &str) {
    if let Some(name) = command.args.pop() {
        command.args.extend([
            "--label".to_owned(),
            format!("{CREATE_NONCE_LABEL}={nonce}"),
            name,
        ]);
    }
}

/// Note any volumes already created by this invocation before a refusal.
/// `--require-fresh-volumes` never deletes volumes.
fn already_created_note(confirmed_created: &[String]) -> String {
    if confirmed_created.is_empty() {
        String::new()
    } else {
        format!(
            "; already created before refusal (kept; --require-fresh-volumes never deletes volumes): {}",
            confirmed_created.join(", ")
        )
    }
}

/// Who owns a persistent named volume declared by an environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpVolumeOwnership {
    Checkout,
    Borrowed,
    External,
    HostShared,
}

impl UpVolumeOwnership {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Checkout => "checkout",
            Self::Borrowed => "borrowed",
            Self::External => "external",
            Self::HostShared => "host_shared",
        }
    }
}

/// Whether `container up` created a persistent named volume or found it already present.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpVolumeDisposition {
    Created,
    Reused,
    Unknown,
}

/// One persistent named volume entry reported by `effigy container up --detach --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpVolumeEntry {
    pub name: String,
    pub service: String,
    pub ownership: UpVolumeOwnership,
    pub disposition: UpVolumeDisposition,
}

/// Whether `container up` permits reusing existing persistent named volumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VolumeReusePolicy {
    #[default]
    AllowExisting,
    RequireFresh,
}

/// Gate guard and per-volume disposition captured while admitting one Compose effect.
pub(super) struct VolumeAdmission {
    pub(super) _gate: Option<GateGuard>,
    pub(super) volumes: Vec<UpVolumeEntry>,
}

/// Return the declared persistent named volumes without contacting any runtime,
/// assigning `disposition` to each entry (used when `up` keeps a held running stack).
pub fn declared_persistent_volumes(
    policy: &EffectiveContainerPolicy,
    disposition: UpVolumeDisposition,
) -> Result<Vec<UpVolumeEntry>, ContainerExecError> {
    let volumes = compose_volumes(policy, false)?;
    Ok(volumes
        .persistent
        .into_values()
        .map(|entry| UpVolumeEntry {
            name: entry.name,
            service: entry.service,
            ownership: entry.ownership,
            disposition,
        })
        .collect())
}

/// Check before an activation takes down a peer or starts a shared service.
pub fn verify_compose_volume_reuse(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), ContainerExecError> {
    verify_compose_volume_reuse_with_policy(repo_root, policy, VolumeReusePolicy::AllowExisting)
}

/// Like [`verify_compose_volume_reuse`], applying `reuse_policy` so a
/// `--require-fresh-volumes` refusal happens before peer handover and names
/// every offending persistent volume.
pub fn verify_compose_volume_reuse_with_policy(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    reuse_policy: VolumeReusePolicy,
) -> Result<(), ContainerExecError> {
    check_compose_volumes(repo_root, policy, false, false, reuse_policy, None).map(|_| ())
}

/// Hold the same host-side gates through the Compose effect. Two Effigy
/// activations can otherwise both see a fresh name before Compose creates it.
pub(super) fn admit_compose_volume_effect(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    remove: bool,
    deadline: Option<Instant>,
) -> Result<VolumeAdmission, ContainerExecError> {
    check_compose_volumes(
        repo_root,
        policy,
        remove,
        true,
        VolumeReusePolicy::AllowExisting,
        deadline,
    )
}

/// Hold the volume gates through a Compose `up`, optionally refusing unless
/// every declared persistent volume is checkout-owned and absent under the gate.
pub(super) fn admit_compose_volume_up(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    reuse_policy: VolumeReusePolicy,
    deadline: Option<Instant>,
) -> Result<VolumeAdmission, ContainerExecError> {
    check_compose_volumes(repo_root, policy, false, true, reuse_policy, deadline)
}

/// Volume names produced by one container policy's Compose render, split
/// between checkout-owned volumes and volumes checkout retirement must never
/// claim (host-shared, external, or borrowed).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RenderedVolumeOwnership {
    pub owned: BTreeSet<String>,
    pub excluded: BTreeSet<String>,
}

/// Resolve the exact runtime volume names this policy's own Compose render
/// produces, without contacting any container runtime.
pub fn rendered_volume_ownership(
    policy: &EffectiveContainerPolicy,
) -> Result<RenderedVolumeOwnership, ContainerExecError> {
    let mut definitions = serde_yaml::Mapping::new();
    for path in &policy.compose_files {
        let content = policy.read_compose(path).map_err(refusal)?;
        let document: Value = serde_yaml::from_str(&content).map_err(refusal)?;
        let Some(volumes) = document.get("volumes").filter(|value| !value.is_null()) else {
            continue;
        };
        let volumes = volumes
            .as_mapping()
            .ok_or_else(|| refusal("expected a Compose volumes mapping"))?;
        for (key, volume) in volumes {
            crate::workspace::merge_volume_definition(
                definitions.entry(key.clone()).or_insert(Value::Null),
                volume,
            );
        }
    }
    let borrowed_workspace_data = workspace_data_volumes(policy)
        .filter(|(_, proof)| proof.borrowed)
        .map(|(name, _)| name.as_str())
        .collect::<BTreeSet<_>>();
    let mut result = RenderedVolumeOwnership::default();
    if let Some(render) = &policy.render {
        result
            .excluded
            .extend(render.shared_named_volumes.iter().cloned());
    }
    result
        .excluded
        .extend(policy.borrowed_volumes.iter().map(|v| v.name.clone()));
    result.excluded.extend(
        borrowed_workspace_data
            .iter()
            .map(|name| (*name).to_owned()),
    );

    for (key, definition) in definitions {
        let key = key
            .as_str()
            .ok_or_else(|| refusal("expected a Compose volume key"))?;
        let external = definition
            .get("external")
            .is_some_and(|flag| matches!(flag, Value::Bool(true) | Value::Mapping(_)));
        let explicit_name = definition
            .get("name")
            .or_else(|| definition.get("external").and_then(|ext| ext.get("name")));
        let name = match explicit_name {
            Some(name) => name
                .as_str()
                .ok_or_else(|| refusal(format!("volume `{key}` has an unresolved Compose name")))?
                .to_owned(),
            None if external => key.to_owned(),
            None => format!("{}_{key}", policy.project_name),
        };
        if !valid_volume_name(&name) {
            return Err(refusal(format!(
                "volume `{key}` has an unresolved Compose name `{name}`"
            )));
        }
        let borrowed = policy
            .borrowed_volumes
            .iter()
            .any(|volume| volume.name == name)
            || borrowed_workspace_data.contains(name.as_str());
        if external || policy.is_host_shared_volume(&name) || borrowed {
            result.excluded.insert(name);
        } else {
            result.owned.insert(name);
        }
    }
    Ok(result)
}

/// The volumes Compose declares for this environment, split by who owns them.
#[derive(Default)]
struct ComposeVolumes {
    /// This checkout's own and borrowed volumes: verified before reuse and
    /// before a reset.
    checked: BTreeMap<String, bool>,
    /// Built-in host-shared volumes. They are mounted, never owned, verified or
    /// removed by a single checkout.
    shared: BTreeSet<String>,
    /// Checkout-owned named volumes Compose would create if absent. Pre-created
    /// before Compose applies so nerdctl Compose (which drops per-volume
    /// `labels:`) and Docker Compose both mount a labelled volume.
    creatable: BTreeMap<String, CreatableCheckoutVolume>,
    /// Persistent named volumes declared by this render, keyed by runtime name.
    persistent: BTreeMap<String, PersistentVolume>,
}

struct PersistentVolume {
    name: String,
    service: String,
    ownership: UpVolumeOwnership,
}

struct CreatableCheckoutVolume {
    compose_key: String,
    volume: ManagedVolume,
}

fn check_compose_volumes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    remove: bool,
    lock: bool,
    reuse_policy: VolumeReusePolicy,
    deadline: Option<Instant>,
) -> Result<VolumeAdmission, ContainerExecError> {
    let require_fresh = reuse_policy == VolumeReusePolicy::RequireFresh;
    let volumes = compose_volumes(policy, remove)?;
    let workspace_data_names = workspace_data_volumes(policy)
        .map(|(name, _)| name.as_str())
        .collect::<BTreeSet<_>>();
    if require_fresh {
        let disallowed = volumes
            .persistent
            .values()
            .filter(|entry| entry.ownership != UpVolumeOwnership::Checkout)
            .map(|entry| format!("{} ({})", entry.name, entry.ownership.as_str()))
            .collect::<Vec<_>>();
        if !disallowed.is_empty() {
            return Err(refusal(format!(
                "refusing to start with --require-fresh-volumes: environment `{}` declares non-checkout persistent volume(s): {}",
                policy.name,
                disallowed.join(", ")
            )));
        }
        let unprovable = volumes
            .persistent
            .keys()
            .filter(|name| {
                !volumes.creatable.contains_key(*name)
                    && !workspace_data_names.contains(name.as_str())
            })
            .cloned()
            .collect::<Vec<_>>();
        if !unprovable.is_empty() {
            return Err(refusal(format!(
                "refusing to start with --require-fresh-volumes: cannot prove exclusive creation of persistent volume(s) with non-ordinary Compose definitions: {}",
                unprovable.join(", ")
            )));
        }
    }
    if volumes.checked.is_empty() && volumes.shared.is_empty() {
        return Ok(VolumeAdmission {
            _gate: None,
            volumes: Vec::new(),
        });
    }
    if remove {
        crate::backend::runtime_endpoint(repo_root, policy).map_err(refusal)?;
    }
    let persistent_names = volumes.persistent.keys().cloned().collect::<Vec<_>>();
    let runtime = VolumeRuntime::new(repo_root, policy, deadline)?;
    // A shared volume's create races another activation's, so it holds the
    // same gate as this checkout's own volumes.
    let gate = lock
        .then(|| runtime.lock(volumes.checked.keys().chain(volumes.shared.iter())))
        .transpose()?;
    let mut dispositions: BTreeMap<String, UpVolumeDisposition> = BTreeMap::new();
    let mut listed_names: Option<BTreeSet<String>> = None;
    if !volumes.checked.is_empty() {
        let listed = runtime.listed_names().map_err(|error| {
            if require_fresh && !persistent_names.is_empty() {
                refusal(format!(
                    "refusing to start with --require-fresh-volumes: cannot read state of persistent volume(s) ({}): {error}",
                    persistent_names.join(", ")
                ))
            } else {
                error
            }
        })?;
        if require_fresh {
            for name in &listed {
                if let Some((catalog_name, _)) =
                    workspace_data_volumes(policy).find(|(catalog_name, proof)| {
                        volumes.persistent.contains_key(*catalog_name)
                            && proof.legacy_compact_name.as_deref() == Some(name.as_str())
                    })
                {
                    return Err(refusal(format!(
                        "refusing to start with --require-fresh-volumes: legacy workspace volume `{name}` may contain the data for `{catalog_name}`; cannot switch volume identities automatically"
                    )));
                }
            }
            let existing = volumes
                .persistent
                .keys()
                .filter(|name| listed.contains(*name))
                .cloned()
                .collect::<Vec<_>>();
            if !existing.is_empty() {
                return Err(refusal(format!(
                    "refusing to start with --require-fresh-volumes: persistent volume(s) already exist: {}",
                    existing.join(", ")
                )));
            }
        }
        let present = if require_fresh {
            // Every persistent volume was verified absent from `listed` above;
            // only non-persistent caches can still appear there, and a failed
            // cache inspection must never cause `--require-fresh-volumes` to
            // refuse.
            BTreeMap::new()
        } else {
            runtime.inspect_listed(policy, &volumes.checked, &listed, remove)?
        };
        for name in present.keys() {
            dispositions.insert(name.clone(), UpVolumeDisposition::Reused);
        }
        listed_names = Some(listed);
        if lock && !remove {
            let persistent_set = volumes
                .persistent
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>();
            if require_fresh {
                let mut confirmed_created: Vec<String> = Vec::new();
                // Create and nonce-verify each persistent volume one at a time
                // before touching any non-persistent cache volume.
                // `--require-fresh-volumes` never deletes volumes; if a later
                // volume fails or races, report any already-created names.
                for (name, proof) in
                    workspace_data_volumes(policy).filter(|(name, _)| !present.contains_key(*name))
                {
                    if proof.borrowed {
                        let note = already_created_note(&confirmed_created);
                        return Err(refusal(format!(
                            "borrowed volume `{name}` is absent before Compose up{note}"
                        )));
                    }
                    let nonce = next_create_nonce();
                    let mut command =
                        workspace_data_volume_create_command(policy, proof).map_err(|error| {
                            let note = already_created_note(&confirmed_created);
                            refusal(format!("{error}{note}"))
                        })?;
                    attach_create_nonce(&mut command, &nonce);
                    if let Err(error) = runtime.capture(&command.args, &command.description) {
                        let note = already_created_note(&confirmed_created);
                        return Err(refusal(format!("{error}{note}")));
                    }
                    let single = BTreeSet::from([name.clone()]);
                    let inspected = match runtime.inspect_raw_names(&single) {
                        Ok(inspected) => inspected,
                        Err(error) => {
                            let note = already_created_note(&confirmed_created);
                            return Err(refusal(format!(
                                "refusing to start with --require-fresh-volumes: cannot verify exclusive creation of persistent volume `{name}`: {error}{note}"
                            )));
                        }
                    };
                    let Some(vol) = inspected.get(name) else {
                        let note = already_created_note(&confirmed_created);
                        return Err(refusal(format!(
                            "refusing to start with --require-fresh-volumes: persistent volume `{name}` is absent after creation{note}"
                        )));
                    };
                    if vol.label(CREATE_NONCE_LABEL) != Some(nonce.as_str()) {
                        let note = already_created_note(&confirmed_created);
                        return Err(refusal(format!(
                            "refusing to start with --require-fresh-volumes: volume `{name}` was already created by another client before this command could create it{note}"
                        )));
                    }
                    let owner_env = policy.name.as_str();
                    if let Err(error) =
                        verify_workspace_data_volume(policy, vol, proof, runtime.engine, owner_env)
                    {
                        confirmed_created.push(name.clone());
                        let note = already_created_note(&confirmed_created);
                        return Err(refusal(format!("{error}{note}")));
                    }
                    confirmed_created.push(name.clone());
                    dispositions.insert(name.clone(), UpVolumeDisposition::Created);
                }
                for creatable in volumes.creatable.values().filter(|entry| {
                    !present.contains_key(&entry.volume.name)
                        && persistent_set.contains(entry.volume.name.as_str())
                }) {
                    let name = &creatable.volume.name;
                    let nonce = next_create_nonce();
                    let mut command = checkout_volume_create_command(
                        policy,
                        &creatable.compose_key,
                        &creatable.volume,
                    )
                    .map_err(|error| {
                        let note = already_created_note(&confirmed_created);
                        refusal(format!("{error}{note}"))
                    })?;
                    attach_create_nonce(&mut command, &nonce);
                    if let Err(error) = runtime.capture(&command.args, &command.description) {
                        let note = already_created_note(&confirmed_created);
                        return Err(refusal(format!("{error}{note}")));
                    }
                    let single = BTreeSet::from([name.clone()]);
                    let inspected = match runtime.inspect_raw_names(&single) {
                        Ok(inspected) => inspected,
                        Err(error) => {
                            let note = already_created_note(&confirmed_created);
                            return Err(refusal(format!(
                                "refusing to start with --require-fresh-volumes: cannot verify exclusive creation of persistent volume `{name}`: {error}{note}"
                            )));
                        }
                    };
                    let proved = inspected
                        .get(name)
                        .is_some_and(|vol| vol.label(CREATE_NONCE_LABEL) == Some(nonce.as_str()));
                    if !proved {
                        let note = already_created_note(&confirmed_created);
                        return Err(refusal(format!(
                            "refusing to start with --require-fresh-volumes: volume `{name}` was already created by another client before this command could create it{note}"
                        )));
                    }
                    confirmed_created.push(name.clone());
                    dispositions.insert(name.clone(), UpVolumeDisposition::Created);
                }
                // Create absent non-persistent cache volumes only after every
                // persistent volume is verified fresh; cache races or inspect
                // failures never cause a `--require-fresh-volumes` refusal.
                let listed = listed_names.as_ref().expect("populated above");
                for creatable in volumes.creatable.values().filter(|entry| {
                    !listed.contains(&entry.volume.name)
                        && !persistent_set.contains(entry.volume.name.as_str())
                }) {
                    let command = checkout_volume_create_command(
                        policy,
                        &creatable.compose_key,
                        &creatable.volume,
                    )
                    .map_err(refusal)?;
                    runtime.capture(&command.args, &command.description)?;
                }
            } else {
                let mut created_workspace_data: BTreeMap<String, String> = BTreeMap::new();
                let mut created_persistent_checkout: BTreeMap<String, String> = BTreeMap::new();
                for (name, proof) in
                    workspace_data_volumes(policy).filter(|(name, _)| !present.contains_key(*name))
                {
                    if proof.borrowed {
                        return Err(refusal(format!(
                            "borrowed volume `{name}` is absent before Compose up"
                        )));
                    }
                    let nonce = next_create_nonce();
                    let mut command =
                        workspace_data_volume_create_command(policy, proof).map_err(refusal)?;
                    attach_create_nonce(&mut command, &nonce);
                    runtime.capture(&command.args, &command.description)?;
                    created_workspace_data.insert(name.clone(), nonce);
                }
                for creatable in volumes
                    .creatable
                    .values()
                    .filter(|entry| !present.contains_key(&entry.volume.name))
                {
                    let is_persistent = persistent_set.contains(creatable.volume.name.as_str());
                    let mut command = checkout_volume_create_command(
                        policy,
                        &creatable.compose_key,
                        &creatable.volume,
                    )
                    .map_err(refusal)?;
                    if is_persistent {
                        let nonce = next_create_nonce();
                        attach_create_nonce(&mut command, &nonce);
                        runtime.capture(&command.args, &command.description)?;
                        created_persistent_checkout.insert(creatable.volume.name.clone(), nonce);
                    } else {
                        runtime.capture(&command.args, &command.description)?;
                    }
                }
                if !created_workspace_data.is_empty() {
                    let present = runtime.inspect(policy, &volumes.checked, false)?;
                    require_workspace_data_volumes(policy, &present)?;
                    for (name, nonce) in &created_workspace_data {
                        let proved = present.get(name).is_some_and(|vol| {
                            vol.label(CREATE_NONCE_LABEL) == Some(nonce.as_str())
                        });
                        dispositions.insert(
                            name.clone(),
                            if proved {
                                UpVolumeDisposition::Created
                            } else {
                                UpVolumeDisposition::Unknown
                            },
                        );
                    }
                }
                if !created_persistent_checkout.is_empty() {
                    let names = created_persistent_checkout
                        .keys()
                        .cloned()
                        .collect::<BTreeSet<_>>();
                    match runtime.inspect_raw_names(&names) {
                        Ok(inspected) => {
                            for (name, nonce) in &created_persistent_checkout {
                                let proved = inspected.get(name).is_some_and(|vol| {
                                    vol.label(CREATE_NONCE_LABEL) == Some(nonce.as_str())
                                });
                                dispositions.insert(
                                    name.clone(),
                                    if proved {
                                        UpVolumeDisposition::Created
                                    } else {
                                        UpVolumeDisposition::Unknown
                                    },
                                );
                            }
                        }
                        Err(_) => {
                            for name in created_persistent_checkout.keys() {
                                dispositions.insert(name.clone(), UpVolumeDisposition::Unknown);
                            }
                        }
                    }
                }
            }
        }
    }
    if lock && !remove && !volumes.shared.is_empty() {
        let listed = match listed_names {
            Some(listed) => listed,
            None => runtime.listed_names().map_err(|error| {
                if require_fresh && !persistent_names.is_empty() {
                    refusal(format!(
                        "refusing to start with --require-fresh-volumes: cannot read state of persistent volume(s) ({}): {error}",
                        persistent_names.join(", ")
                    ))
                } else {
                    error
                }
            })?,
        };
        let shared_dispositions = runtime.ensure_host_shared_volumes(&volumes.shared, &listed)?;
        dispositions.extend(shared_dispositions);
    }
    let entries = volumes
        .persistent
        .into_values()
        .map(|entry| UpVolumeEntry {
            disposition: dispositions
                .get(&entry.name)
                .copied()
                .unwrap_or(UpVolumeDisposition::Unknown),
            name: entry.name,
            service: entry.service,
            ownership: entry.ownership,
        })
        .collect();
    Ok(VolumeAdmission {
        _gate: gate,
        volumes: entries,
    })
}

fn workspace_data_volumes(
    policy: &EffectiveContainerPolicy,
) -> impl Iterator<Item = (&String, &WorkspaceDataVolume)> {
    policy
        .render
        .iter()
        .flat_map(|render| &render.workspace_data_volumes)
        .filter(|(_, proof)| proof.mounted)
}

fn require_workspace_data_volumes(
    policy: &EffectiveContainerPolicy,
    present: &BTreeMap<String, VolumeInspection>,
) -> Result<(), ContainerExecError> {
    for (name, _) in workspace_data_volumes(policy) {
        if !present.contains_key(name) {
            return Err(refusal(format!("workspace data volume `{name}` is absent")));
        }
    }
    Ok(())
}

/// Check local volumes before a data-preserving reset dismantles the project.
/// Include individual cleanup names if the workspace render renamed them.
/// A built-in host-shared volume is never one of them: it belongs to the
/// machine, so a reset neither verifies nor removes it.
pub fn verify_reset_volumes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    cleanup_names: &[String],
) -> Result<(), ContainerExecError> {
    let mut targets = compose_volumes(policy, true)?.checked;
    targets.extend(
        cleanup_names
            .iter()
            .filter(|name| !policy.is_host_shared_volume(name))
            .map(|name| (name.clone(), false)),
    );
    if targets.is_empty() {
        return Ok(());
    }
    crate::backend::runtime_endpoint(repo_root, policy).map_err(refusal)?;
    VolumeRuntime::new(repo_root, policy, None)?.inspect(policy, &targets, true)?;
    Ok(())
}

/// Remove only Effigy-managed volumes for the keep-data reset. Recheck under
/// the gate because the preceding Compose teardown may have taken time.
pub fn remove_managed_reset_volumes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    names: &[String],
) -> Result<(), ContainerExecError> {
    if names.is_empty() {
        return Ok(());
    }
    crate::backend::runtime_endpoint(repo_root, policy).map_err(refusal)?;
    let targets = names
        .iter()
        .filter(|name| !policy.is_host_shared_volume(name))
        .map(|name| (name.clone(), false))
        .collect::<BTreeMap<_, _>>();
    if targets.is_empty() {
        return Ok(());
    }
    let runtime = VolumeRuntime::new(repo_root, policy, None)?;
    let _gate = runtime.lock(targets.keys())?;
    for volume in runtime.inspect(policy, &targets, true)?.values() {
        if volume.managed_by(&policy.project_name) {
            let command = remove_volume_command(&volume.name);
            runtime.capture(&command.args, &command.description)?;
        } else {
            eprintln!(
                "[warn] reset kept volume `{}` without Effigy management labels for `{}`",
                volume.name, policy.name
            );
        }
    }
    Ok(())
}

/// Create only borrowed volumes that are genuinely absent and re-inspect
/// afterward. An idempotent create can return a volume created by another
/// runtime client in the meantime.
pub fn ensure_borrowed_data_volumes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), ContainerExecError> {
    ensure_borrowed_data_volumes_with_dispositions(repo_root, policy).map(|_| ())
}

/// Like [`ensure_borrowed_data_volumes`], returning per-volume dispositions
/// proved under the volume gate via a per-invocation create nonce label.
pub fn ensure_borrowed_data_volumes_with_dispositions(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<BTreeMap<String, UpVolumeDisposition>, ContainerExecError> {
    let mut dispositions = BTreeMap::new();
    if policy.borrowed_volumes.is_empty() {
        return Ok(dispositions);
    }
    let targets = policy
        .borrowed_volumes
        .iter()
        .map(|volume| (volume.name.clone(), true))
        .collect::<BTreeMap<_, _>>();
    let runtime = VolumeRuntime::new(repo_root, policy, None)?;
    let _gate = runtime.lock(targets.keys())?;
    let present = runtime.inspect(policy, &targets, false)?;
    for name in present.keys() {
        dispositions.insert(name.clone(), UpVolumeDisposition::Reused);
    }
    if present.len() != targets.len() {
        let mut created_nonces: BTreeMap<String, String> = BTreeMap::new();
        let commands = borrowed_volume_ensure_commands(policy).map_err(refusal)?;
        for mut command in commands {
            let Some(name) = command.args.last().cloned() else {
                continue;
            };
            if !present.contains_key(&name) {
                let nonce = next_create_nonce();
                attach_create_nonce(&mut command, &nonce);
                runtime.capture(&command.args, &command.description)?;
                created_nonces.insert(name, nonce);
            }
        }
        let present = runtime.inspect(policy, &targets, false)?;
        if let Some(missing) = targets.keys().find(|name| !present.contains_key(*name)) {
            return Err(refusal(format!(
                "borrowed volume `{missing}` is absent after creation"
            )));
        }
        for (name, nonce) in &created_nonces {
            let proved = present
                .get(name)
                .is_some_and(|vol| vol.label(CREATE_NONCE_LABEL) == Some(nonce.as_str()));
            dispositions.insert(
                name.clone(),
                if proved {
                    UpVolumeDisposition::Created
                } else {
                    UpVolumeDisposition::Unknown
                },
            );
        }
    }
    Ok(dispositions)
}

/// The rendered definitions are the names Compose actually uses. Workspace
/// rewriting can change a catalog volume's name or add named workspace mounts.
fn compose_volumes(
    policy: &EffectiveContainerPolicy,
    remove: bool,
) -> Result<ComposeVolumes, ContainerExecError> {
    let mut definitions = serde_yaml::Mapping::new();
    let mut mounts_by_key: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for path in &policy.compose_files {
        let content = policy.read_compose(path).map_err(refusal)?;
        let document: Value = serde_yaml::from_str(&content).map_err(refusal)?;
        collect_compose_service_volume_mounts(&document, &mut mounts_by_key);
        let Some(volumes) = document.get("volumes").filter(|value| !value.is_null()) else {
            continue;
        };
        let volumes = volumes
            .as_mapping()
            .ok_or_else(|| refusal("expected a Compose volumes mapping"))?;
        for (key, volume) in volumes {
            crate::workspace::merge_volume_definition(
                definitions.entry(key.clone()).or_insert(Value::Null),
                volume,
            );
        }
    }
    let workspace_data_names = workspace_data_volumes(policy)
        .map(|(name, _)| name.as_str())
        .collect::<BTreeSet<_>>();
    let mut volumes = ComposeVolumes::default();
    for (key, definition) in definitions {
        let key = key
            .as_str()
            .ok_or_else(|| refusal("expected a Compose volume key"))?;
        let external = definition
            .get("external")
            .is_some_and(|flag| matches!(flag, Value::Bool(true) | Value::Mapping(_)));
        if external && remove {
            continue;
        }
        let explicit_name = definition
            .get("name")
            .or_else(|| definition.get("external").and_then(|ext| ext.get("name")));
        let name = match explicit_name {
            Some(name) => name
                .as_str()
                .ok_or_else(|| refusal(format!("volume `{key}` has an unresolved Compose name")))?
                .to_owned(),
            None if external => key.to_owned(),
            None => format!("{}_{key}", policy.project_name),
        };
        if !valid_volume_name(&name) {
            return Err(refusal(format!(
                "volume `{key}` has an unresolved Compose name `{name}`"
            )));
        }
        let borrowed_workspace =
            workspace_data_volumes(policy).any(|(n, proof)| n == &name && proof.borrowed);
        let borrowed = policy
            .borrowed_volumes
            .iter()
            .any(|volume| volume.name == name)
            || borrowed_workspace;
        let ownership = if policy.is_host_shared_volume(&name) {
            UpVolumeOwnership::HostShared
        } else if borrowed {
            UpVolumeOwnership::Borrowed
        } else if external {
            UpVolumeOwnership::External
        } else {
            UpVolumeOwnership::Checkout
        };
        let empty_mounts = BTreeSet::new();
        let mounts = mounts_by_key.get(key).unwrap_or(&empty_mounts);
        let def_labels = if !remove {
            Some(yaml_volume_labels(&definition))
        } else {
            None
        };
        let matched_managed: Vec<&ManagedVolume> = if !remove {
            matched_managed_volumes(policy, key, &name)
        } else {
            Vec::new()
        };
        if let Some(def_labels) = def_labels.as_ref() {
            let skip_unmounted_shared_alias = ownership == UpVolumeOwnership::HostShared
                && mounts.is_empty()
                && !def_labels.contains_key(PERSIST_LABEL)
                && !matched_managed.iter().any(|volume| volume.persist);
            if !skip_unmounted_shared_alias
                && resolve_checkout_volume_persist(def_labels, &matched_managed, mounts)
            {
                let service = resolve_volume_service(policy, def_labels, &matched_managed, mounts);
                volumes.persistent.insert(
                    name.clone(),
                    PersistentVolume {
                        name: name.clone(),
                        service,
                        ownership,
                    },
                );
            }
        }
        // A host-shared volume belongs to the machine: this checkout mounts it,
        // so a second environment must not be asked to prove it owns a volume
        // the first one created, and a reset must never remove it.
        if ownership == UpVolumeOwnership::HostShared {
            if !remove {
                volumes.shared.insert(name);
            }
            continue;
        }
        volumes.checked.insert(name.clone(), borrowed);
        if !remove
            && !external
            && !borrowed
            && !workspace_data_names.contains(name.as_str())
            && is_ordinary_local_volume_definition(&definition)
        {
            let creatable = build_creatable_checkout_volume(
                policy,
                key,
                &name,
                def_labels.as_ref().expect("populated when !remove"),
                &matched_managed,
                mounts,
            );
            volumes.creatable.insert(name, creatable);
        }
    }
    for (name, proof) in workspace_data_volumes(policy) {
        if !(remove && proof.borrowed) && volumes.checked.get(name) != Some(&proof.borrowed) {
            return Err(refusal(format!(
                "missing generated workspace data volume `{name}`"
            )));
        }
    }
    Ok(volumes)
}

fn collect_compose_service_volume_mounts(
    document: &Value,
    mounts_by_key: &mut BTreeMap<String, BTreeSet<(String, String)>>,
) {
    let Some(services) = document.get("services").and_then(Value::as_mapping) else {
        return;
    };
    for (service_key, service) in services {
        let Some(service_name) = service_key.as_str() else {
            continue;
        };
        let Some(entries) = service.get("volumes").and_then(Value::as_sequence) else {
            continue;
        };
        for entry in entries {
            if let Some((source, target)) = named_volume_mount_entry(entry) {
                mounts_by_key
                    .entry(source)
                    .or_default()
                    .insert((service_name.to_owned(), target));
            }
        }
    }
}

fn named_volume_mount_entry(entry: &Value) -> Option<(String, String)> {
    match entry {
        Value::String(raw) => {
            let raw = raw.trim();
            if !raw.contains(':') {
                return None;
            }
            let (source, target, _options) = crate::parse_mount_parts(raw)?;
            if source.is_empty()
                || target.trim().is_empty()
                || crate::looks_like_bind_mount_source(source)
            {
                return None;
            }
            Some((source.to_owned(), target.trim().to_owned()))
        }
        Value::Mapping(mapping) => {
            let type_hint = mapping
                .get(Value::String("type".to_owned()))
                .and_then(Value::as_str);
            if matches!(type_hint, Some("bind" | "tmpfs" | "npipe" | "cluster")) {
                return None;
            }
            let source = mapping
                .get(Value::String("source".to_owned()))
                .and_then(Value::as_str)
                .map(str::trim)?;
            let target = mapping
                .get(Value::String("target".to_owned()))
                .or_else(|| mapping.get(Value::String("destination".to_owned())))
                .and_then(Value::as_str)
                .map(str::trim)?;
            if source.is_empty() || target.is_empty() || crate::looks_like_bind_mount_source(source)
            {
                return None;
            }
            Some((source.to_owned(), target.to_owned()))
        }
        _ => None,
    }
}

fn is_ordinary_local_volume_definition(definition: &Value) -> bool {
    let Some(mapping) = definition.as_mapping() else {
        return definition.is_null();
    };
    let non_local_driver = mapping
        .get(Value::String("driver".to_owned()))
        .and_then(Value::as_str)
        .is_some_and(|driver| !driver.is_empty() && driver != "local");
    let has_driver_opts = mapping
        .get(Value::String("driver_opts".to_owned()))
        .and_then(Value::as_mapping)
        .is_some_and(|opts| !opts.is_empty());
    !non_local_driver && !has_driver_opts
}

fn yaml_volume_labels(definition: &Value) -> BTreeMap<String, String> {
    let mut labels = BTreeMap::new();
    let Some(raw) = definition.get("labels") else {
        return labels;
    };
    match raw {
        Value::Mapping(mapping) => {
            for (k, v) in mapping {
                let Some(key) = k.as_str() else {
                    continue;
                };
                let value = match v {
                    Value::String(text) => text.clone(),
                    Value::Bool(flag) => flag.to_string(),
                    Value::Number(num) => num.to_string(),
                    _ => continue,
                };
                labels.insert(key.to_owned(), value);
            }
        }
        Value::Sequence(items) => {
            for item in items {
                if let Some((key, value)) = item.as_str().and_then(|s| s.split_once('=')) {
                    labels.insert(key.to_owned(), value.to_owned());
                }
            }
        }
        _ => {}
    }
    labels
}

fn matched_managed_volumes<'a>(
    policy: &'a EffectiveContainerPolicy,
    compose_key: &str,
    runtime_name: &str,
) -> Vec<&'a ManagedVolume> {
    let matches = |volume: &&ManagedVolume| {
        volume.name == runtime_name
            || volume.name == compose_key
            || crate::workspace::compact_named_volume_name(&volume.name) == runtime_name
    };
    policy
        .managed_volumes
        .iter()
        .chain(policy.borrowed_volumes.iter())
        .chain(workspace_data_volumes(policy).map(|(_, proof)| &proof.volume))
        .filter(matches)
        .collect()
}

fn resolve_volume_service(
    policy: &EffectiveContainerPolicy,
    def_labels: &BTreeMap<String, String>,
    matched_managed: &[&ManagedVolume],
    mounts: &BTreeSet<(String, String)>,
) -> String {
    def_labels
        .get(SERVICE_LABEL)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            matched_managed
                .first()
                .map(|volume| volume.service.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            mounts
                .iter()
                .find(|(svc, _)| svc == &policy.primary_service)
                .map(|(svc, _)| svc.clone())
        })
        .or_else(|| mounts.iter().next().map(|(svc, _)| svc.clone()))
        .unwrap_or_else(|| policy.primary_service.clone())
}

fn build_creatable_checkout_volume(
    policy: &EffectiveContainerPolicy,
    compose_key: &str,
    runtime_name: &str,
    def_labels: &BTreeMap<String, String>,
    matched_managed: &[&ManagedVolume],
    mounts: &BTreeSet<(String, String)>,
) -> CreatableCheckoutVolume {
    let service = resolve_volume_service(policy, def_labels, matched_managed, mounts);

    let mount_target = def_labels
        .get(MOUNT_TARGET_LABEL)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            matched_managed
                .iter()
                .find_map(|volume| volume.mount_target.as_deref())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| {
            mounts
                .iter()
                .find(|(svc, _)| svc == &service)
                .map(|(_, target)| target.clone())
        })
        .or_else(|| mounts.iter().next().map(|(_, target)| target.clone()));

    let persist = resolve_checkout_volume_persist(def_labels, matched_managed, mounts);

    CreatableCheckoutVolume {
        compose_key: compose_key.to_owned(),
        volume: ManagedVolume {
            name: runtime_name.to_owned(),
            service,
            persist,
            size_bytes: None,
            mount_point: None,
            mount_target,
        },
    }
}

/// Set `com.effigy.persist=false` only when an explicit declaration or every
/// effective mount target proves a disposable cache. Anything uncertain (or an
/// inferred `persist = false` contradicted by any mount target) is
/// `persist=true`.
fn resolve_checkout_volume_persist(
    def_labels: &BTreeMap<String, String>,
    matched_managed: &[&ManagedVolume],
    mounts: &BTreeSet<(String, String)>,
) -> bool {
    if let Some(declared) = def_labels.get(PERSIST_LABEL) {
        if declared.eq_ignore_ascii_case("true") {
            return true;
        }
        if declared.eq_ignore_ascii_case("false") {
            return false;
        }
        return true;
    }
    if matched_managed.iter().any(|volume| volume.persist) {
        return true;
    }
    if mounts.is_empty() {
        return true;
    }
    !mounts
        .iter()
        .all(|(_, target)| is_proven_disposable_cache_target(target))
}

fn is_proven_disposable_cache_target(target: &str) -> bool {
    let normalized = target.trim().trim_end_matches('/');
    normalized.ends_with("/vendor")
        || normalized.ends_with("/node_modules")
        || normalized.ends_with("/target")
        || normalized == "/home/dev/.local/share/pnpm/store"
        || normalized.ends_with("/pnpm/store")
        || normalized == "/usr/local/cargo/git"
        || normalized.ends_with("/cargo/git")
        || normalized == "/usr/local/cargo/registry"
        || normalized.ends_with("/cargo/registry")
}

struct VolumeRuntime<'a> {
    repo_root: &'a Path,
    program: OsString,
    prefix: Vec<OsString>,
    engine: &'static str,
    context: String,
    env: Vec<(String, OsString)>,
    deadline: Instant,
}

impl<'a> VolumeRuntime<'a> {
    fn new(
        repo_root: &'a Path,
        policy: &EffectiveContainerPolicy,
        deadline: Option<Instant>,
    ) -> Result<Self, ContainerExecError> {
        let runtime = Self::selected(repo_root, policy, deadline)?;
        if let Some((owner, profile)) = policy.data_from.as_ref().zip(
            policy
                .render
                .as_ref()
                .and_then(|render| render.workspace_data_owner_profile.as_ref()),
        ) {
            crate::backend::runtime_endpoint(repo_root, policy).map_err(refusal)?;
            let mut owner_policy = policy.clone();
            owner_policy.name.clone_from(owner);
            owner_policy.profile.clone_from(profile);
            crate::backend::runtime_endpoint(repo_root, &owner_policy).map_err(refusal)?;
            let owning_runtime = Self::selected(repo_root, &owner_policy, deadline)?;
            if (runtime.engine, &runtime.context)
                != (owning_runtime.engine, &owning_runtime.context)
            {
                return Err(refusal(format!(
                    "container `{}` and its data_from owner `{owner}` resolve to different runtime volume stores",
                    policy.name
                )));
            }
        }
        Ok(runtime)
    }

    fn selected(
        repo_root: &'a Path,
        policy: &EffectiveContainerPolicy,
        deadline: Option<Instant>,
    ) -> Result<Self, ContainerExecError> {
        // Use the same Docker target (including a recorded context) or
        // Colima profile as the Compose effect.
        let target = compose_target_for_repo(repo_root, policy).map_err(refusal)?;
        let mut env = vec![("SSH_ASKPASS_REQUIRE".to_owned(), "never".into())];
        let (program, prefix, engine, context) = match target {
            ComposeTarget::Docker(docker) => {
                let flags = docker.target().map(|target| target.cli_args());
                let context = flags.map(|[_, value]| value.to_owned()).unwrap_or_else(|| {
                    crate::environment::select_backend(repo_root, policy).context
                });
                let prefix = flags.into_iter().flatten().map(OsString::from).collect();
                (
                    docker.program().to_owned(),
                    prefix,
                    "docker-compose",
                    context,
                )
            }
            ComposeTarget::Nerdctl(_) => {
                let colima = crate::colima::colima_handle().map_err(refusal)?;
                env.push((
                    "COLIMA_HOME".to_owned(),
                    colima.home().as_os_str().to_owned(),
                ));
                let mut prefix = Vec::new();
                // Barge removes these variables from Colima Compose's wrapper
                // too, so they cannot redirect the inspection to another store.
                for (key, _) in std::env::vars_os() {
                    if [b"CONTAINERD_".as_slice(), b"NERDCTL_"]
                        .iter()
                        .any(|prefix| key.as_encoded_bytes().starts_with(prefix))
                    {
                        prefix.extend(["-u".into(), key]);
                    }
                }
                prefix.push(colima.program().to_owned());
                prefix.extend(["nerdctl", "--profile", &policy.profile, "--"].map(OsString::from));
                (
                    "/usr/bin/env".into(),
                    prefix,
                    "colima-nerdctl",
                    policy.profile.clone(),
                )
            }
            _ => {
                return Err(refusal(
                    "the selected Compose backend cannot inspect volumes",
                ))
            }
        };
        let budget = Instant::now() + VOLUME_CHECK_BUDGET;
        Ok(Self {
            repo_root,
            program,
            prefix,
            engine,
            context,
            env,
            deadline: deadline.map_or(budget, |limit| limit.min(budget)),
        })
    }

    fn lock<'b>(
        &self,
        names: impl Iterator<Item = &'b String>,
    ) -> Result<GateGuard, ContainerExecError> {
        let context = if self.context.is_empty() {
            "default"
        } else {
            &self.context
        };
        let ids = names
            .map(|name| ResourceId::data(self.engine, context, name))
            .collect::<Result<Vec<_>, _>>()
            .map_err(refusal)?;
        let cx = crate::environment::operation(
            EffectClass::Mutate,
            CancelToken::default(),
            VOLUME_CHECK_BUDGET,
        )
        .effects()
        .map_err(refusal)?;
        let home = crate::environment::state_home().map_err(refusal)?;
        let root = StateRoot::runtime_machine_effects(&cx, &home).map_err(refusal)?;
        Gate::acquire(&cx, &root, &ids, Wait::Until(self.deadline)).map_err(refusal)
    }

    fn capture(&self, args: &[impl AsRef<str>], label: &str) -> Result<Output, ContainerExecError> {
        let mut argv = self.prefix.clone();
        argv.extend(args.iter().map(|arg| OsString::from(arg.as_ref())));
        run_backend_invocation_until(
            self.repo_root,
            &self.program,
            &argv,
            label,
            &self.env,
            self.deadline,
        )
    }

    /// Every volume name the runtime store reports. A duplicate name is a
    /// broken listing, not evidence about any one volume, so it refuses.
    fn listed_names(&self) -> Result<BTreeSet<String>, ContainerExecError> {
        let output = self.capture(&["volume", "ls", "--quiet"], "list runtime volume names")?;
        let listing = std::str::from_utf8(&output.stdout).map_err(refusal)?;
        let mut names = BTreeSet::new();
        for name in listing.lines().filter(|line| !line.is_empty()) {
            if !valid_volume_name(name) {
                return Err(refusal("runtime volume listing contained an invalid name"));
            }
            if !names.insert(name.to_owned()) {
                return Err(refusal(format!(
                    "duplicate volume `{name}` in runtime listing"
                )));
            }
        }
        Ok(names)
    }

    /// Create the declared host-shared volumes Compose cannot create itself.
    /// They are external to every checkout, so Compose neither creates nor
    /// deletes them and their maps only need to exist before `up`.
    fn ensure_host_shared_volumes(
        &self,
        names: &BTreeSet<String>,
        listed: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, UpVolumeDisposition>, ContainerExecError> {
        let mut dispositions = BTreeMap::new();
        for name in names {
            if listed.contains(name) {
                dispositions.insert(name.clone(), UpVolumeDisposition::Reused);
            } else {
                // Host-shared volumes carry no Effigy labels, so an idempotent
                // `volume create` cannot prove this invocation created it.
                self.capture(
                    &["volume", "create", name.as_str()],
                    &format!("create shared volume `{name}`"),
                )?;
                dispositions.insert(name.clone(), UpVolumeDisposition::Unknown);
            }
        }
        Ok(dispositions)
    }

    fn inspect_raw_names(
        &self,
        names: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, VolumeInspection>, ContainerExecError> {
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let command = inspect_volumes_command(&names.iter().cloned().collect::<Vec<_>>());
        let label = format!(
            "inspect runtime volumes {}",
            names.iter().cloned().collect::<Vec<_>>().join(", ")
        );
        let output = self.capture(&command.args, &label)?;
        let metadata: Vec<VolumeInspection> = serde_json::from_slice(&output.stdout)
            .map_err(|error| refusal(format!("{label}: {error}")))?;
        let mut remaining = names.clone();
        let mut inspected = BTreeMap::new();
        for volume in metadata {
            if !remaining.remove(&volume.name) {
                return Err(refusal(format!(
                    "unexpected or duplicate volume `{}` in inspection",
                    volume.name
                )));
            }
            inspected.insert(volume.name.clone(), volume);
        }
        if let Some(name) = remaining.first() {
            return Err(refusal(format!(
                "runtime inspection omitted listed volume `{name}`"
            )));
        }
        Ok(inspected)
    }

    fn inspect(
        &self,
        policy: &EffectiveContainerPolicy,
        targets: &BTreeMap<String, bool>,
        remove: bool,
    ) -> Result<BTreeMap<String, VolumeInspection>, ContainerExecError> {
        // A successful exact-name comparison against the unfiltered listing
        // proves absence. Filtered project listings hide same-name lookalikes.
        let listed = self.listed_names()?;
        self.inspect_listed(policy, targets, &listed, remove)
    }

    fn inspect_listed(
        &self,
        policy: &EffectiveContainerPolicy,
        targets: &BTreeMap<String, bool>,
        listed: &BTreeSet<String>,
        remove: bool,
    ) -> Result<BTreeMap<String, VolumeInspection>, ContainerExecError> {
        for name in listed {
            if let Some((catalog_name, _)) =
                workspace_data_volumes(policy).find(|(catalog_name, proof)| {
                    targets.contains_key(*catalog_name)
                        && proof.legacy_compact_name.as_deref() == Some(name.as_str())
                })
            {
                return Err(refusal(format!(
                    "legacy workspace volume `{name}` may contain the data for `{catalog_name}`; cannot switch volume identities automatically"
                )));
            }
        }
        let names = listed
            .iter()
            .filter(|name| targets.contains_key(*name))
            .cloned()
            .collect::<BTreeSet<_>>();
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let command = inspect_volumes_command(&names.iter().cloned().collect::<Vec<_>>());
        let label = format!(
            "inspect runtime volumes {}",
            names.iter().cloned().collect::<Vec<_>>().join(", ")
        );
        let output = self.capture(&command.args, &label)?;
        let metadata: Vec<VolumeInspection> = serde_json::from_slice(&output.stdout)
            .map_err(|error| refusal(format!("{label}: {error}")))?;
        let mut remaining = names;
        let mut inspected = BTreeMap::new();
        for volume in metadata {
            if !remaining.remove(&volume.name) {
                return Err(refusal(format!(
                    "unexpected or duplicate volume `{}` in inspection",
                    volume.name
                )));
            }
            let borrowed = targets[&volume.name];
            let project = if borrowed {
                peer_project_name(policy)
            } else {
                &policy.project_name
            };
            // A borrowed volume belongs to the `data_from` owner, so recovery
            // guidance names the environment that can recreate it.
            let owner_environment = if borrowed {
                policy.data_from.as_deref().unwrap_or(policy.name.as_str())
            } else {
                policy.name.as_str()
            };
            if let Some(proof) = policy
                .render
                .as_ref()
                .and_then(|render| render.workspace_data_volumes.get(&volume.name))
                .filter(|proof| proof.mounted)
            {
                verify_workspace_data_volume(
                    policy,
                    &volume,
                    proof,
                    self.engine,
                    owner_environment,
                )?;
            } else {
                verify_owner(policy, &volume, project, remove, owner_environment)?;
            }
            inspected.insert(volume.name.clone(), volume);
        }
        if let Some(name) = remaining.first() {
            return Err(refusal(format!(
                "runtime inspection omitted listed volume `{name}`"
            )));
        }
        Ok(inspected)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct VolumeInspection {
    name: String,
    labels: Option<BTreeMap<String, String>>,
    mountpoint: Option<String>,
    driver: Option<String>,
    #[serde(default, deserialize_with = "deserialize_volume_options")]
    options: VolumeOptions,
}

#[derive(Default, PartialEq, Eq)]
enum VolumeOptions {
    #[default]
    Missing,
    Empty,
    Configured,
}

fn deserialize_volume_options<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<VolumeOptions, D::Error> {
    let value = serde_json::Value::deserialize(input)?;
    Ok(
        if value.is_null() || value.as_object().is_some_and(|options| options.is_empty()) {
            VolumeOptions::Empty
        } else {
            VolumeOptions::Configured
        },
    )
}

impl VolumeInspection {
    fn label(&self, key: &str) -> Option<&str> {
        self.labels.as_ref()?.get(key).map(String::as_str)
    }

    fn managed_by(&self, project: &str) -> bool {
        self.label(MANAGED_LABEL) == Some("true")
            && self.label(PROJECT_LABEL) == Some(project)
            && self.label(VOLUME_NAME_LABEL) == Some(self.name.as_str())
    }
}

fn verify_workspace_data_volume(
    policy: &EffectiveContainerPolicy,
    volume: &VolumeInspection,
    proof: &WorkspaceDataVolume,
    engine: &str,
    owner_environment: &str,
) -> Result<(), ContainerExecError> {
    let checkout = &policy.repo_root;
    let project = proof.owner_project.as_str();
    let Some(labels) = &volume.labels else {
        return Err(unverified_owner(
            volume,
            checkout,
            project,
            owner_environment,
        ));
    };
    let checkout_matches =
        verify_volume_checkout_labels(&volume.name, checkout, labels, false).map_err(refusal)?;
    let scope = crate::policy::hosts::scope_token(checkout, false).map_err(refusal)?;
    let compose_project = volume.label(COMPOSE_PROJECT_LABEL);
    let effigy_project = volume.label(PROJECT_LABEL);
    if !checkout_matches
        || volume.label(SCOPE_LABEL) != scope.as_deref()
        || compose_project.is_some_and(|label| label != project)
        || effigy_project.is_some_and(|label| label != project)
        || !(compose_project == Some(project) || volume.managed_by(project))
    {
        return Err(unverified_owner(
            volume,
            checkout,
            project,
            owner_environment,
        ));
    }
    // Docker reports driver options. Native nerdctl volumes have no configurable
    // driver or options and inspect reports their path inside its volume store.
    let mountpoint = volume.mountpoint.as_deref().map(Path::new);
    let store_path = Path::new(&volume.name).join("_data");
    let ordinary_mount = mountpoint.is_some_and(|path| {
        path.is_absolute()
            && path.ends_with(&store_path)
            && !path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
    });
    let ordinary_volume = match engine {
        "docker-compose" => {
            volume.driver.as_deref() == Some("local")
                && volume.options == VolumeOptions::Empty
                && mountpoint
                    .is_some_and(|path| path.ends_with(Path::new("volumes").join(store_path)))
        }
        "colima-nerdctl" => {
            volume.driver.is_none()
                && volume.options == VolumeOptions::Missing
                && mountpoint
                    .and_then(|path| path.ancestors().nth(3))
                    .is_some_and(|path| path.ends_with("volumes"))
        }
        _ => false,
    };
    if !ordinary_mount || !ordinary_volume {
        return Err(refusal(format!(
            "cannot prove backend source of workspace data volume `{}`: expected an ordinary local volume without driver options",
            volume.name
        )));
    }
    Ok(())
}

fn verify_owner(
    policy: &EffectiveContainerPolicy,
    volume: &VolumeInspection,
    project: &str,
    remove: bool,
    owner_environment: &str,
) -> Result<(), ContainerExecError> {
    let checkout = &policy.repo_root;
    let known_project =
        volume.label(COMPOSE_PROJECT_LABEL) == Some(project) || volume.managed_by(project);
    let share = !remove
        && known_project
        && policy
            .render
            .as_ref()
            .is_some_and(|render| render.share_runtime_identity);
    let checkout_label = volume
        .labels
        .as_ref()
        .map(|labels| verify_volume_checkout_labels(&volume.name, checkout, labels, share))
        .transpose()
        .map_err(refusal)?
        .unwrap_or(false);
    // Older Compose-created volumes can carry only the exact project label.
    // Accept that legacy evidence for a name in this environment's declaration.
    if checkout_label || known_project {
        return Ok(());
    }
    Err(unverified_owner(
        volume,
        checkout,
        project,
        owner_environment,
    ))
}

/// A volume that names a checkout through either label proves which checkout
/// owns it. Without one, only a legacy project match can attribute it: a
/// volume predating that label set was created by an older Effigy release or
/// by plain Compose, so its checkout ownership cannot be read from labels.
const CHECKOUT_OWNERSHIP_LABELS: [&str; 2] = [REPO_ROOT_LABEL, CHECKOUT_LABEL];

fn unverified_owner(
    volume: &VolumeInspection,
    checkout: &Path,
    expected_project: &str,
    owner_environment: &str,
) -> ContainerExecError {
    let checkout_labelled = volume.labels.as_ref().is_some_and(|labels| {
        CHECKOUT_OWNERSHIP_LABELS
            .iter()
            .any(|key| labels.contains_key(*key))
    });
    let compose_project = volume.label(COMPOSE_PROJECT_LABEL);
    let own_project = compose_project == Some(expected_project)
        || volume.label(PROJECT_LABEL) == Some(expected_project);
    let project_note = match compose_project {
        Some(project) if project == expected_project => format!(
            "; its `{COMPOSE_PROJECT_LABEL}` label matches `{expected_project}`"
        ),
        Some(project) => format!(
            "; its `{COMPOSE_PROJECT_LABEL}` label names `{project}`, not this environment's `{expected_project}`"
        ),
        None => format!("; it has no `{}` label", COMPOSE_PROJECT_LABEL),
    };
    // Effigy never relabels, adopts or deletes a volume it cannot prove it
    // owns, so recovery is an explicit runtime operation the operator runs.
    let name = &volume.name;
    let detail = if checkout_labelled {
        format!(
            "Its Effigy checkout labels do not name this checkout's project `{expected_project}` and worktree scope{project_note}, so another environment or checkout owns it. Work from the owning checkout, or give this environment a distinct `project_name` or `checkout_scoped_identity`; Effigy never reuses another checkout's data."
        )
    } else if own_project {
        format!(
            "It carries no Effigy checkout labels{project_note}, so this is an older Effigy release's own volume from before checkout labels: Effigy never relabels, adopts or deletes such a volume. With the stack stopped, copy its data out with the runtime's own tooling, remove the volume on the selected runtime (`docker volume rm {name}`, or `nerdctl volume rm {name}` on a Colima profile), then run `effigy container {owner_environment} up` to recreate it with checkout labels before restoring the copy. To discard the data instead, remove the volume the same way and run `effigy container {owner_environment} up`."
        )
    } else {
        format!(
            "It carries no Effigy checkout labels{project_note}, so Effigy cannot tell whether this environment or another Compose project created it, and it never relabels, adopts or deletes such a volume. Confirm what the volume holds on the selected runtime first; if it is this environment's pre-upgrade data volume, stop the stack, copy the data out, remove the volume there, then run `effigy container {owner_environment} up` and `effigy container {owner_environment} data import {name} <archive>` to restore it."
        )
    };
    refusal(format!(
        "cannot verify ownership of volume `{}` for checkout `{}`. {detail}",
        volume.name,
        checkout.display()
    ))
}

fn valid_volume_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

fn refusal(error: impl std::fmt::Display) -> ContainerExecError {
    ContainerExecError::Failure {
        command: "verify checkout volume ownership".to_owned(),
        code: None,
        stdout: String::new(),
        stderr: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::exec::compose_ops::tests::{write_fake_docker, PathGuard};
    use crate::workspace::compact_named_volume_name;

    /// A host-shared volume name as a manifest `shared_volume` declares it.
    const SHARED_COMPOSER_HOME_VOLUME_SOURCE: &str = "effigy-shared-composer-home";

    fn workspace_policy(
        root: &Path,
        borrowed: bool,
    ) -> (EffectiveContainerPolicy, WorkspaceDataVolume) {
        let mut policy = crate::policy::model::test_policy(root);
        policy.data_from = Some("dev".to_owned());
        let proof = WorkspaceDataVolume {
            volume: effigy_catalog::volumes::ManagedVolume {
                name: "owner-db-data".into(),
                service: "db".into(),
                persist: true,
                size_bytes: None,
                mount_point: None,
                mount_target: Some("/data".into()),
            },
            owner_project: "owner".into(),
            borrowed,
            mounted: true,
            legacy_compact_name: None,
        };
        (policy, proof)
    }

    fn refusal_text(result: Result<(), ContainerExecError>) -> String {
        match result {
            Err(ContainerExecError::Failure { stderr, .. }) => stderr,
            Err(other) => panic!("expected a volume refusal: {other}"),
            Ok(()) => panic!("expected a volume refusal"),
        }
    }

    #[test]
    fn legacy_compose_only_workspace_volume_refusal_names_migration() {
        let root = tempfile::tempdir().unwrap();
        let (policy, proof) = workspace_policy(root.path(), true);
        // Underlay `bundle#16`: Colima Compose created the volume, so it carries
        // only the Compose project label and no Effigy ownership labels.
        let volume: VolumeInspection = serde_json::from_value(serde_json::json!({
            "Name": "owner-db-data",
            "Mountpoint": "/var/lib/nerdctl/abcd/volumes/default/owner-db-data/_data",
            "Labels": {"com.docker.compose.project": "owner"}
        }))
        .unwrap();
        let text = refusal_text(verify_workspace_data_volume(
            &policy,
            &volume,
            &proof,
            "colima-nerdctl",
            "dev",
        ));
        assert!(text.contains("cannot verify ownership of volume `owner-db-data`"));
        assert!(text.contains("no Effigy checkout labels"), "{text}");
        assert!(
            text.contains("label matches `owner`"),
            "the diagnostic names the matching project: {text}"
        );
        assert!(text.contains("nerdctl volume rm owner-db-data"), "{text}");
        assert!(text.contains("docker volume rm owner-db-data"), "{text}");
        // Recovery names the `data_from` owner, which recreates the volume.
        assert!(text.contains("effigy container dev up"), "{text}");
        assert!(!text.contains("effigy container hybrid up"), "{text}");
    }

    #[test]
    fn unattributable_unlabelled_volume_refusal_asks_for_confirmation() {
        let root = tempfile::tempdir().unwrap();
        let (policy, proof) = workspace_policy(root.path(), false);
        let volume: VolumeInspection = serde_json::from_value(serde_json::json!({
            "Name": "owner-db-data",
            "Mountpoint": "/var/lib/nerdctl/abcd/volumes/default/owner-db-data/_data"
        }))
        .unwrap();
        let text = refusal_text(verify_workspace_data_volume(
            &policy,
            &volume,
            &proof,
            "colima-nerdctl",
            "hybrid",
        ));
        assert!(text.contains("no Effigy checkout labels"), "{text}");
        assert!(
            text.contains("no `com.docker.compose.project` label"),
            "{text}"
        );
        assert!(
            text.contains(
                "cannot tell whether this environment or another Compose project created it"
            ),
            "{text}"
        );
        assert!(text.contains("effigy container hybrid up"), "{text}");
    }

    #[test]
    fn legacy_managed_volume_without_checkout_label_refusal_names_migration() {
        let root = tempfile::tempdir().unwrap();
        let (policy, proof) = workspace_policy(root.path(), true);
        // A managed volume from a release that wrote project labels before it
        // wrote a checkout label still proves which environment it belongs to.
        let volume: VolumeInspection = serde_json::from_value(serde_json::json!({
            "Name": "owner-db-data",
            "Mountpoint": "/var/lib/nerdctl/abcd/volumes/default/owner-db-data/_data",
            "Labels": {
                "com.effigy.managed": "true",
                "com.effigy.project": "owner",
                "com.effigy.volume-name": "owner-db-data"
            }
        }))
        .unwrap();
        let text = refusal_text(verify_workspace_data_volume(
            &policy,
            &volume,
            &proof,
            "colima-nerdctl",
            "dev",
        ));
        assert!(text.contains("no Effigy checkout labels"), "{text}");
        assert!(
            text.contains("no `com.docker.compose.project` label"),
            "{text}"
        );
        assert!(
            text.contains("docker volume rm owner-db-data"),
            "an own-project legacy volume gets the migration recipe: {text}"
        );
        assert!(text.contains("effigy container dev up"), "{text}");
    }

    #[test]
    fn foreign_project_refusal_differs_from_a_legacy_volume() {
        let root = tempfile::tempdir().unwrap();
        let (policy, proof) = workspace_policy(root.path(), true);
        let volume: VolumeInspection = serde_json::from_value(serde_json::json!({
            "Name": "owner-db-data",
            "Mountpoint": "/var/lib/nerdctl/abcd/volumes/default/owner-db-data/_data",
            "Labels": {
                "com.effigy.repo-root": root.path(),
                "com.docker.compose.project": "foreign-project"
            }
        }))
        .unwrap();
        let text = refusal_text(verify_workspace_data_volume(
            &policy,
            &volume,
            &proof,
            "colima-nerdctl",
            "dev",
        ));
        assert!(text.contains("cannot verify ownership of volume `owner-db-data`"));
        assert!(
            text.contains("another environment or checkout owns it"),
            "{text}"
        );
        assert!(
            text.contains("label names `foreign-project`, not this environment's `owner`"),
            "{text}"
        );
        assert!(
            !text.contains("volume rm"),
            "a foreign owner is not deleted: {text}"
        );
    }

    #[test]
    fn foreign_checkout_refusal_still_names_the_owning_checkout() {
        let root = tempfile::tempdir().unwrap();
        let (policy, proof) = workspace_policy(root.path(), true);
        let volume: VolumeInspection = serde_json::from_value(serde_json::json!({
            "Name": "owner-db-data",
            "Mountpoint": "/var/lib/nerdctl/abcd/volumes/default/owner-db-data/_data",
            "Labels": {
                "com.effigy.repo-root": "/checkouts/elsewhere",
                "com.docker.compose.project": "owner"
            }
        }))
        .unwrap();
        let text = refusal_text(verify_workspace_data_volume(
            &policy,
            &volume,
            &proof,
            "colima-nerdctl",
            "dev",
        ));
        assert!(
            text.contains("belongs to checkout `/checkouts/elsewhere`"),
            "{text}"
        );
        assert!(text.contains("separate runtime identity"), "{text}");
    }

    #[test]
    fn workspace_data_volume_nerdctl_source_requires_native_store_path() {
        let root = tempfile::tempdir().unwrap();
        let policy = crate::policy::model::test_policy(root.path());
        let proof = WorkspaceDataVolume {
            volume: effigy_catalog::volumes::ManagedVolume {
                name: "owner-db-data".into(),
                service: "db".into(),
                persist: true,
                size_bytes: None,
                mount_point: None,
                mount_target: Some("/data".into()),
            },
            owner_project: "owner".into(),
            borrowed: true,
            mounted: true,
            legacy_compact_name: None,
        };
        let mut json = serde_json::json!({
            "Name": "owner-db-data",
            "Mountpoint": "/var/lib/nerdctl/abcd/volumes/default/owner-db-data/_data",
            "Labels": {
                "com.effigy.repo-root": root.path(),
                "com.docker.compose.project": "owner",
            }
        });
        let inspect = |json: &serde_json::Value| {
            let volume = serde_json::from_value(json.clone()).unwrap();
            verify_workspace_data_volume(&policy, &volume, &proof, "colima-nerdctl", "hybrid")
        };
        inspect(&json).unwrap();
        json["Options"] = serde_json::json!({});
        assert!(inspect(&json).is_err(), "ambiguous inspection schema");
        json.as_object_mut().unwrap().remove("Options");
        json["Mountpoint"] = serde_json::json!("/somewhere/owner-db-data/_data");
        assert!(inspect(&json).is_err(), "unexpected volume store");
    }

    /// A rendered stack shaped like a PHP workspace: a named volume beside this
    /// checkout's own data volume. `render_marks_shared` is what makes the
    /// mount a host-shared one; the Compose bytes only say how it declares it.
    fn workspace_stack(
        root: &Path,
        shared: &str,
        external: bool,
        render_marks_shared: bool,
    ) -> EffectiveContainerPolicy {
        let compose = root.join("compose.yml");
        let external = if external { "\n    external: true" } else { "" };
        std::fs::write(
            &compose,
            format!(
                "services:\n  app:\n    image: alpine\n    volumes:\n      - '{shared}:/home/dev/.config/composer'\n      - 'app-data:/data'\nvolumes:\n  '{shared}':\n    name: {shared}{external}\n  app-data:\n    name: app-data\n"
            ),
        )
        .expect("write compose fixture");
        let mut policy = crate::policy::model::test_policy(root);
        policy.compose_files = vec![compose];
        policy.render = Some(crate::policy::render::test_render(
            render_marks_shared
                .then(|| shared.to_owned())
                .into_iter()
                .collect(),
        ));
        policy
    }

    /// The names a real render publishes: the compact Composer home plus a
    /// generic host-shared volume, so nothing here depends on one fixed name.
    fn host_shared_volume_names() -> [String; 2] {
        [
            compact_named_volume_name(SHARED_COMPOSER_HOME_VOLUME_SOURCE),
            "fixture-shared-cache".to_owned(),
        ]
    }

    fn fake_runtime(root: &Path, calls: &Path, case_body: &str) -> PathBuf {
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \" $* \" in\n{case_body}esac\n",
            calls.display()
        );
        write_fake_docker(root, &script)
    }

    /// A host-shared volume is the machine's: a checkout never verifies it for
    /// reuse and a reset never targets it, whichever name the render reports
    /// and however the Compose input declares it.
    #[test]
    fn host_shared_volumes_are_never_checkout_volumes() {
        for shared in host_shared_volume_names() {
            for external in [true, false] {
                let root = tempfile::tempdir().unwrap();
                let policy = workspace_stack(root.path(), &shared, external, true);
                let reuse = compose_volumes(&policy, false).expect("reuse targets");
                assert!(
                    reuse.shared.contains(&shared),
                    "reuse mounts the shared volume {shared} (external={external})"
                );
                assert!(
                    !reuse.checked.contains_key(&shared),
                    "reuse never verifies the shared volume {shared} (external={external})"
                );
                assert_eq!(
                    reuse.checked.keys().map(String::as_str).collect::<Vec<_>>(),
                    ["app-data"],
                    "the checkout's own volume stays verified (external={external})"
                );

                let reset = compose_volumes(&policy, true).expect("reset targets");
                assert!(
                    reset.shared.is_empty(),
                    "a reset mounts nothing from the host-shared set (external={external})"
                );
                assert!(
                    !reset.checked.contains_key(&shared),
                    "a reset never targets the shared volume {shared} (external={external})"
                );
                assert_eq!(
                    reset.checked.keys().map(String::as_str).collect::<Vec<_>>(),
                    ["app-data"],
                    "a reset still checks the checkout's own volume (external={external})"
                );
            }
        }
    }

    /// The classification comes from the render, not from a volume name: a
    /// volume an ordinary Compose input declares is still this checkout's own
    /// when the policy does not mark it host-shared.
    #[test]
    fn an_unmarked_volume_stays_checkout_owned_whatever_its_name() {
        for shared in host_shared_volume_names() {
            let root = tempfile::tempdir().unwrap();
            let policy = workspace_stack(root.path(), &shared, false, false);

            let reuse = compose_volumes(&policy, false).expect("reuse targets");
            assert!(
                reuse.shared.is_empty(),
                "{shared} is nobody's shared volume"
            );
            assert!(
                reuse.checked.contains_key(&shared),
                "an unmarked volume {shared} stays checkout-verified"
            );
            let reset = compose_volumes(&policy, true).expect("reset targets");
            assert!(
                reset.checked.contains_key(&shared),
                "a reset still checks the unmarked volume {shared}"
            );
        }
    }

    /// The reported failure: a second PHP project reusing the Composer home a
    /// first project created must not be asked to prove it owns that volume.
    #[test]
    fn reuse_admits_a_shared_composer_home_another_project_created() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let shared = compact_named_volume_name(SHARED_COMPOSER_HOME_VOLUME_SOURCE);
        let policy = workspace_stack(&root, &shared, true, true);
        let calls = root.join("calls");
        let inspect = root.join("inspect.json");
        std::fs::write(
            &inspect,
            serde_json::to_vec(&serde_json::json!([{
                "Name": "app-data",
                "Labels": {"com.docker.compose.project": policy.project_name}
            }]))
            .unwrap(),
        )
        .unwrap();
        let script = format!(
            "  *' volume ls --quiet '*) printf '%s\n%s\n' '{shared}' app-data ;;\n  *' volume inspect '*) /bin/cat '{}' ;;\n",
            inspect.display()
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);

        verify_compose_volume_reuse(&root, &policy)
            .expect("a host-shared volume is not checkout-owned data");

        let calls = std::fs::read_to_string(&calls).expect("read calls");
        assert!(
            !calls.contains(&shared),
            "the shared volume is never inspected as this checkout's: {calls}"
        );
        assert!(calls.contains("volume inspect app-data"), "{calls}");
    }

    /// A reset verifies the volumes it may remove, so it must skip a host-shared
    /// volume even when a caller names it among cleanup volumes.
    #[test]
    fn reset_never_targets_a_host_shared_volume() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let shared = compact_named_volume_name(SHARED_COMPOSER_HOME_VOLUME_SOURCE);
        let policy = workspace_stack(&root, &shared, false, true);
        let calls = root.join("calls");
        let inspect = root.join("inspect.json");
        std::fs::write(
            &inspect,
            serde_json::to_vec(&serde_json::json!([{
                "Name": "app-data",
                "Labels": {"com.docker.compose.project": policy.project_name}
            }]))
            .unwrap(),
        )
        .unwrap();
        let script = format!(
            "  *' volume ls --quiet '*) printf '%s\n%s\n' '{shared}' app-data ;;\n  *' volume inspect '*) /bin/cat '{}' ;;\n",
            inspect.display()
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);

        let cleanup = vec![shared.clone(), "stale-cache".to_owned()];
        verify_reset_volumes(&root, &policy, &cleanup).expect("reset admits its own volumes");

        let calls = std::fs::read_to_string(&calls).expect("read calls");
        assert!(
            !calls.contains(&shared),
            "a reset never inspects the shared host volume: {calls}"
        );
        assert!(calls.contains("volume inspect app-data"), "{calls}");
    }

    /// Excluding host-shared volumes is not a relaxation: an ordinary or
    /// `data_from` volume in the same stack keeps its ownership proof.
    #[test]
    fn a_checkout_volume_beside_a_host_shared_volume_stays_strict() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let shared = compact_named_volume_name(SHARED_COMPOSER_HOME_VOLUME_SOURCE);
        let policy = workspace_stack(&root, &shared, true, true);
        let calls = root.join("calls");
        let inspect = root.join("inspect.json");
        std::fs::write(
            &inspect,
            serde_json::to_vec(&serde_json::json!([{
                "Name": "app-data",
                "Labels": {"com.docker.compose.project": "cbs-decodelabs"}
            }]))
            .unwrap(),
        )
        .unwrap();
        let script = format!(
            "  *' volume ls --quiet '*) printf '%s\n%s\n' '{shared}' app-data ;;\n  *' volume inspect '*) /bin/cat '{}' ;;\n",
            inspect.display()
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);

        let text = refusal_text(verify_compose_volume_reuse(&root, &policy));
        assert!(
            text.contains("cannot verify ownership of volume `app-data`"),
            "{text}"
        );
        assert!(
            text.contains("label names `cbs-decodelabs`"),
            "the refusal still names the foreign project: {text}"
        );
    }

    /// The composer home reaches a rendered stack under two names: the source
    /// it was injected with, which the rewrite keeps as an external definition,
    /// and the compact name Compose mounts. A legacy raw-name volume another
    /// project created must be admitted, not inspected as this checkout's.
    #[test]
    fn reuse_admits_a_legacy_raw_name_composer_home() {
        crate::tests::with_temp_effigy_home("shared-composer-raw-name", |_home| {
            let root = crate::tests::temp_repo("shared-composer-raw-name");
            std::fs::write(
                root.join("effigy.toml"),
                r#"
[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.services.app]
catalog = "php-fpm"
version = "8.3"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
working_dir = "/var/www/html"
mounts = [
  { shared_volume = "effigy-shared-composer-home", target = "/home/dev/.config/composer" },
]
"#,
            )
            .expect("write manifest");
            // A raw-name volume an earlier project created, with that project's
            // Compose label and no Effigy checkout labels.
            let calls = root.join("calls");
            let inspect = root.join("inspect.json");
            std::fs::write(
                &inspect,
                serde_json::to_vec(&serde_json::json!([{
                    "Name": SHARED_COMPOSER_HOME_VOLUME_SOURCE,
                    "Labels": {"com.docker.compose.project": "cbs-decodelabs"}
                }]))
                .unwrap(),
            )
            .unwrap();
            let script = format!(
                "  *' volume ls --quiet '*) printf '%s\\n' '{}' ;;\n  *' volume inspect '*) /bin/cat '{}' ;;\n",
                SHARED_COMPOSER_HOME_VOLUME_SOURCE,
                inspect.display()
            );
            let bin = fake_runtime(&root, &calls, &script);
            let _guard = PathGuard::with_docker_bin(&bin);

            let policy = crate::tests::fixture_policy(&root, Some("web")).expect("policy");
            let source = SHARED_COMPOSER_HOME_VOLUME_SOURCE.to_owned();
            let compact = compact_named_volume_name(&source);

            // The render keeps the source definition beside the compact one and
            // reports both as the machine's.
            let document: serde_yaml::Value =
                serde_yaml::from_str(&policy.read_compose(&policy.compose_files[0]).expect("read"))
                    .expect("parse rendered compose");
            for name in [&source, &compact] {
                assert_eq!(
                    document["volumes"][name.as_str()]["external"].as_bool(),
                    Some(true),
                    "rendered `{name}` is external: {document:?}"
                );
            }
            let render = policy.render.as_ref().expect("rendered policy");
            for name in [&source, &compact] {
                assert!(
                    render.shared_named_volumes.contains(name),
                    "the render reports `{name}` as host state: {:?}",
                    render.shared_named_volumes
                );
            }

            verify_compose_volume_reuse(&root, &policy)
                .expect("a legacy raw-name shared volume is not checkout data");

            let calls = std::fs::read_to_string(&calls).expect("read calls");
            assert!(
                !calls.contains("volume inspect"),
                "neither shared name is inspected as checkout data: {calls}"
            );
            let _ = std::fs::remove_dir_all(root);
        });
    }

    /// Compose does not create an `external` volume, so the activation path
    /// creates a host-shared volume itself before `up`. It lands unlabelled,
    /// which is what keeps any single project's `down --volumes` off it.
    #[test]
    fn up_admission_creates_a_host_shared_volume() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let shared = "fixture-shared-cache".to_owned();
        let policy = workspace_stack(&root, &shared, true, true);
        let calls = root.join("calls");
        let exists = root.join("shared-exists");
        let script = format!(
            "  *' volume ls --quiet '*) [ ! -f '{exists}' ] || printf '%s\\n' '{shared}' ;;\n  *' volume create {shared}'*) : > '{exists}' ;;\n",
            exists = exists.display()
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_effect(&root, &policy, false, None)
                .expect("admission creates the shared volume")
        });

        let calls = std::fs::read_to_string(&calls).expect("read calls");
        assert!(
            calls.contains(&format!("volume create {shared}")),
            "the shared volume is created before up without checkout labels: {calls}"
        );
        let shared_create = calls
            .lines()
            .find(|line| line.ends_with(&shared))
            .expect("shared volume create line");
        assert!(
            !shared_create.contains("--label"),
            "host-shared volume must carry no checkout labels: {shared_create}"
        );
    }

    #[test]
    fn up_creates_absent_compact_cache_and_service_data_volume_with_both_label_sets_before_up() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compact_cache = compact_named_volume_name("demo-app-node-modules");
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            format!(
                r#"services:
  app:
    image: alpine
    volumes:
      - '{compact_cache}:/var/www/html/node_modules'
  worker:
    image: alpine
    volumes:
      - '{compact_cache}:/var/www/html/node_modules'
  db:
    image: postgres:16
    volumes:
      - 'db-data:/var/lib/postgresql/data'
volumes:
  '{compact_cache}':
    name: {compact_cache}
  unmounted-extra:
    name: unmounted-extra
  db-data: {{}}
"#
            ),
        )
        .expect("write compose");

        let calls = root.join("calls");
        let applied = root.join("applied");
        let store = root.join("volume-store");
        std::fs::create_dir(&store).unwrap();
        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "app".to_owned();
        policy.compose_files = vec![compose];
        let db_runtime_name = format!("{}_db-data", policy.project_name);
        // Model nerdctl 2.3.1's up behavior: `volume create` records whatever
        // labels were passed; `up --detach` creates every absent non-external
        // project volume with Compose-only labels (no Effigy labels).
        let script = format!(
            r#"  *' volume ls --quiet '*) for p in '{store}'/*; do [ ! -f "$p" ] || printf '%s\n' "${{p##*/}}"; done ;;
  *' volume create '*)
    for name do :; done
    printf '%s\n' "$*" > '{store}'/"$name"
    ;;
  *' up --detach '*)
    for vol in '{compact_cache}' 'unmounted-extra' '{db_runtime_name}'; do
      if [ ! -f '{store}'/"$vol" ]; then
        printf 'compose-only com.docker.compose.project={project} com.docker.compose.volume=%s %s\n' "$vol" "$vol" > '{store}'/"$vol"
      fi
    done
    : > '{applied}'
    ;;
"#,
            store = store.display(),
            applied = applied.display(),
            project = policy.project_name,
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        crate::policy_support::with_test_effigy_home(home.path(), || {
            crate::exec::compose_ops::run_compose_up_with_env_owner(
                &root,
                &policy,
                &crate::exec::ComposeUpRequest {
                    detached: true,
                    ..Default::default()
                },
                "docker compose up",
                &[],
                None,
                &mut |_| {},
                None,
                None,
            )
            .expect("compose up succeeds")
        });

        assert!(applied.is_file(), "compose up ran");
        let calls = std::fs::read_to_string(&calls).expect("read calls");
        let lines = calls.lines().collect::<Vec<_>>();
        let up_idx = lines
            .iter()
            .position(|line| line.contains("up --detach"))
            .expect("up line");

        let cache_creates = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.contains("volume create") && line.ends_with(&compact_cache))
            .collect::<Vec<_>>();
        assert_eq!(
            cache_creates.len(),
            1,
            "compact cache created once across primary + secondary service: {calls}"
        );
        let (cache_idx, cache_line) = cache_creates[0];
        assert!(
            cache_idx < up_idx,
            "compact cache created before up: {calls}"
        );
        for expected in [
            format!("{MANAGED_LABEL}=true"),
            format!("{PROJECT_LABEL}={}", policy.project_name),
            format!("{VOLUME_NAME_LABEL}={compact_cache}"),
            format!("{SERVICE_LABEL}=app"),
            format!("{MOUNT_TARGET_LABEL}=/var/www/html/node_modules"),
            format!("{PERSIST_LABEL}=false"),
            format!("{REPO_ROOT_LABEL}={}", root.display()),
            format!("{CHECKOUT_LABEL}={}", root.display()),
            format!("{COMPOSE_PROJECT_LABEL}={}", policy.project_name),
            format!("com.docker.compose.volume={compact_cache}"),
        ] {
            assert!(
                cache_line.contains(&expected),
                "compact cache missing `{expected}` in: {cache_line}"
            );
        }

        let db_creates = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| line.contains("volume create") && line.ends_with(&db_runtime_name))
            .collect::<Vec<_>>();
        assert_eq!(db_creates.len(), 1, "db volume created once: {calls}");
        let (db_idx, db_line) = db_creates[0];
        assert!(db_idx < up_idx, "db volume created before up: {calls}");
        for expected in [
            format!("{MANAGED_LABEL}=true"),
            format!("{PROJECT_LABEL}={}", policy.project_name),
            format!("{VOLUME_NAME_LABEL}={db_runtime_name}"),
            format!("{SERVICE_LABEL}=db"),
            format!("{MOUNT_TARGET_LABEL}=/var/lib/postgresql/data"),
            format!("{PERSIST_LABEL}=true"),
            format!("{REPO_ROOT_LABEL}={}", root.display()),
            format!("{CHECKOUT_LABEL}={}", root.display()),
            format!("{COMPOSE_PROJECT_LABEL}={}", policy.project_name),
            "com.docker.compose.volume=db-data".to_owned(),
        ] {
            assert!(
                db_line.contains(&expected),
                "service data volume missing `{expected}` in: {db_line}"
            );
        }

        // Every volume in the runtime store after `up` — including any
        // unmounted top-level project volume nerdctl would create — must carry
        // Effigy ownership labels rather than Compose-only fallback labels.
        for entry in std::fs::read_dir(&store).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            let record = std::fs::read_to_string(entry.path()).unwrap();
            assert!(
                !record.starts_with("compose-only"),
                "nerdctl created unlabelled volume `{name}`: {record}"
            );
            assert!(
                record.contains(&format!("{MANAGED_LABEL}=true"))
                    && record.contains(&format!("{VOLUME_NAME_LABEL}={name}"))
                    && record.contains(&format!("{COMPOSE_PROJECT_LABEL}={}", policy.project_name)),
                "volume `{name}` missing required labels: {record}"
            );
        }
        let unmounted = std::fs::read_to_string(store.join("unmounted-extra")).unwrap();
        assert!(
            unmounted.contains(&format!("{PERSIST_LABEL}=true")),
            "unmounted top-level volume must default to persistent: {unmounted}"
        );
    }

    #[test]
    fn generated_catalog_mixed_use_volume_and_compacted_cache_are_labelled_safely() {
        crate::tests::with_temp_effigy_home("catalog-mixed-use", |_home| {
            let root = crate::tests::temp_repo("catalog-mixed-use");
            // Local catalog fragments: `app` auto-discovers two cache-like
            // mounts (`shared-cache:/workspace/target` and
            // `pure-cache:/workspace/node_modules`); `sidecar` mounts
            // `shared-cache:/var/app/state` in the same generated catalog.
            let app_frag = root.join("infra/dev/catalog/fixture-app");
            let sidecar_frag = root.join("infra/dev/catalog/fixture-sidecar");
            std::fs::create_dir_all(&app_frag).expect("mkdir app frag");
            std::fs::create_dir_all(&sidecar_frag).expect("mkdir sidecar frag");
            std::fs::write(
                app_frag.join("service.toml"),
                "[service]\nname = \"fixture-app\"\ncategory = \"runtime\"\n",
            )
            .expect("write app schema");
            std::fs::write(
                app_frag.join("compose.fragment.yml"),
                r#"services:
  {{ service_name }}:
    image: alpine
    volumes:
      - {{ project_name }}-shared-cache:/workspace/target
      - {{ project_name }}-pure-cache:/workspace/node_modules
"#,
            )
            .expect("write app template");
            std::fs::write(
                sidecar_frag.join("service.toml"),
                "[service]\nname = \"fixture-sidecar\"\ncategory = \"runtime\"\n",
            )
            .expect("write sidecar schema");
            std::fs::write(
                sidecar_frag.join("compose.fragment.yml"),
                r#"services:
  {{ service_name }}:
    image: alpine
    volumes:
      - {{ project_name }}-shared-cache:/var/app/state
"#,
            )
            .expect("write sidecar template");
            std::fs::write(
                root.join("effigy.toml"),
                r#"
[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.services.app]
catalog = "fixture-app"

[containers.web.services.sidecar]
catalog = "fixture-sidecar"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
working_dir = "/workspace"
"#,
            )
            .expect("write manifest");

            let mut policy = crate::tests::fixture_policy(&root, Some("web")).expect("policy");
            let shared_raw = format!("{}-shared-cache", policy.project_name);
            let pure_raw = format!("{}-pure-cache", policy.project_name);
            let shared_compact = compact_named_volume_name(&shared_raw);
            let pure_compact = compact_named_volume_name(&pure_raw);

            // Compaction must drop obsolete pre-compaction definitions so
            // nerdctl never creates unused unlabelled duplicates.
            let rendered_yaml = policy
                .read_compose(&policy.compose_files[0])
                .expect("read rendered compose");
            let rendered_doc: Value = serde_yaml::from_str(&rendered_yaml).expect("parse rendered");
            for compact in [&shared_compact, &pure_compact] {
                assert!(
                    rendered_doc["volumes"].get(compact).is_some(),
                    "compacted volume `{compact}` is declared"
                );
            }
            for raw in [&shared_raw, &pure_raw] {
                assert!(
                    rendered_doc["volumes"].get(raw).is_none(),
                    "obsolete pre-compaction definition `{raw}` must be dropped from rendered compose"
                );
            }

            // First check: `shared-cache` (mixed-use in catalog) is persistent,
            // while `pure-cache` (cache-only in catalog) is disposable.
            let calls = root.join("calls");
            let script = "  *' volume ls --quiet '*) ;;\n  *' volume create '*) ;;\n";
            let bin = fake_runtime(&root, &calls, script);
            let _guard = PathGuard::with_docker_bin(&bin);

            admit_compose_volume_effect(&root, &policy, false, None)
                .expect("admission succeeds for generated catalog");

            let calls_text = std::fs::read_to_string(&calls).expect("read calls");
            let shared_create = calls_text
                .lines()
                .find(|line| line.contains("volume create") && line.ends_with(&shared_compact))
                .unwrap_or_else(|| {
                    panic!("expected create for `{shared_compact}` in: {calls_text}")
                });
            assert!(
                shared_create.contains(&format!("{PERSIST_LABEL}=true")),
                "mixed-use generated-catalog volume must be persistent: {shared_create}"
            );
            let pure_create = calls_text
                .lines()
                .find(|line| line.contains("volume create") && line.ends_with(&pure_compact))
                .unwrap_or_else(|| panic!("expected create for `{pure_compact}` in: {calls_text}"));
            assert!(
                pure_create.contains(&format!("{PERSIST_LABEL}=false")),
                "cache-only generated-catalog volume stays disposable: {pure_create}"
            );

            // Second check: an overlay mounting the auto-discovered `pure-cache`
            // at `/var/app/state` also upgrades it to `persist=true`, proving
            // inferred catalog metadata never overrides a non-cache mount.
            let overlay = root.join("mixed-use-overlay.yml");
            std::fs::write(
                &overlay,
                format!(
                    r#"services:
  extra:
    image: alpine
    volumes:
      - '{pure_compact}:/var/app/state'
"#
                ),
            )
            .expect("write overlay");
            policy.compose_files.push(overlay);
            std::fs::write(&calls, "").expect("reset calls");

            admit_compose_volume_effect(&root, &policy, false, None)
                .expect("admission succeeds with mixed-use overlay");

            let overlay_calls = std::fs::read_to_string(&calls).expect("read calls");
            let upgraded_create = overlay_calls
                .lines()
                .find(|line| line.contains("volume create") && line.ends_with(&pure_compact))
                .unwrap_or_else(|| {
                    panic!("expected create for `{pure_compact}` in: {overlay_calls}")
                });
            assert!(
                upgraded_create.contains(&format!("{PERSIST_LABEL}=true")),
                "inferred cache mounted at non-cache target in overlay must be persistent: {upgraded_create}"
            );
            let _ = std::fs::remove_dir_all(root);
        });
    }

    #[test]
    fn explicit_persistent_schema_declaration_supersedes_earlier_cache_discovery_in_both_service_orders(
    ) {
        for consumer_name in ["app", "zzreader"] {
            let label = format!("explicit-persist-order-{consumer_name}");
            crate::tests::with_temp_effigy_home(&label, |_home| {
                let root = crate::tests::temp_repo(&label);
                let consumer_frag = root.join("infra/dev/catalog/fixture-consumer");
                let store_frag = root.join("infra/dev/catalog/fixture-zstore");
                std::fs::create_dir_all(&consumer_frag).expect("mkdir consumer frag");
                std::fs::create_dir_all(&store_frag).expect("mkdir store frag");
                std::fs::write(
                    consumer_frag.join("service.toml"),
                    "[service]\nname = \"fixture-consumer\"\ncategory = \"runtime\"\n",
                )
                .expect("write consumer schema");
                std::fs::write(
                    consumer_frag.join("compose.fragment.yml"),
                    r#"services:
  {{ service_name }}:
    image: alpine
    volumes:
      - {{ project_name }}-zstore-data:/workspace/target
"#,
                )
                .expect("write consumer template");
                std::fs::write(
                    store_frag.join("service.toml"),
                    r#"[service]
name = "fixture-zstore"
category = "database"

[volumes.data]
mount = "/srv/store/target"
named = true
persist = true
"#,
                )
                .expect("write store schema");
                std::fs::write(
                    store_frag.join("compose.fragment.yml"),
                    r#"services:
  {{ service_name }}:
    image: alpine
    volumes:
      - {{ project_name }}-zstore-data:/srv/store/target
"#,
                )
                .expect("write store template");
                std::fs::write(
                    root.join("effigy.toml"),
                    format!(
                        r#"
[containers]
default = "web"

[containers.web]
primary_service = "{consumer_name}"

[containers.web.services.{consumer_name}]
catalog = "fixture-consumer"

[containers.web.services.zstore]
catalog = "fixture-zstore"

[systems.dev]
default_workspace = "{consumer_name}"

[systems.dev.workspaces.{consumer_name}]
container = "web"
working_dir = "/workspace"
"#
                    ),
                )
                .expect("write manifest");

                let policy = crate::tests::fixture_policy(&root, Some("web")).expect("policy");
                let raw_name = format!("{}-zstore-data", policy.project_name);
                let compact_name = compact_named_volume_name(&raw_name);
                let managed = policy
                    .managed_volumes
                    .iter()
                    .find(|volume| volume.name == raw_name)
                    .unwrap_or_else(|| {
                        panic!(
                            "expected managed volume `{raw_name}` for consumer `{consumer_name}`"
                        )
                    });
                assert!(
                    managed.persist,
                    "explicit persist=true must survive in managed inventory for consumer `{consumer_name}`"
                );

                let calls = root.join("calls");
                let script = "  *' volume ls --quiet '*) ;;\n  *' volume create '*) ;;\n";
                let bin = fake_runtime(&root, &calls, script);
                let _guard = PathGuard::with_docker_bin(&bin);

                admit_compose_volume_effect(&root, &policy, false, None)
                    .expect("admission succeeds");

                let calls_text = std::fs::read_to_string(&calls).expect("read calls");
                let create_line = calls_text
                    .lines()
                    .find(|line| line.contains("volume create") && line.ends_with(&compact_name))
                    .unwrap_or_else(|| {
                        panic!(
                            "expected volume create for `{compact_name}` (consumer `{consumer_name}`) in: {calls_text}"
                        )
                    });
                assert!(
                    create_line.contains(&format!("{PERSIST_LABEL}=true")),
                    "explicit persist=true must win regardless of service order (`{consumer_name}`): {create_line}"
                );
                assert!(
                    !create_line.contains(&format!("{PERSIST_LABEL}=false")),
                    "explicit persist=true must never become false (`{consumer_name}`): {create_line}"
                );
                let _ = std::fs::remove_dir_all(root);
            });
        }
    }

    #[test]
    fn up_leaves_existing_unlabelled_volumes_untouched_and_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compact_cache = compact_named_volume_name("legacy-app-vendor");
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            format!(
                r#"services:
  app:
    image: alpine
    volumes:
      - '{compact_cache}:/var/www/html/vendor'
      - 'app-data:/data'
volumes:
  '{compact_cache}':
    name: {compact_cache}
  app-data:
    name: app-data
"#
            ),
        )
        .expect("write compose");

        let mut policy = crate::policy::model::test_policy(&root);
        policy.compose_files = vec![compose];
        let calls = root.join("calls");
        let inspect = root.join("inspect.json");
        let applied = root.join("applied");
        // Existing volumes from an older nerdctl Compose release carry only
        // Compose's project and volume labels — no Effigy labels.
        std::fs::write(
            &inspect,
            serde_json::to_vec(&serde_json::json!([
                {
                    "Name": compact_cache,
                    "Labels": {
                        "com.docker.compose.project": policy.project_name,
                        "com.docker.compose.volume": compact_cache
                    }
                },
                {
                    "Name": "app-data",
                    "Labels": {
                        "com.docker.compose.project": policy.project_name,
                        "com.docker.compose.volume": "app-data"
                    }
                }
            ]))
            .unwrap(),
        )
        .unwrap();
        let script = format!(
            "  *' volume ls --quiet '*) printf '%s\\n%s\\n' '{compact_cache}' app-data ;;\n  *' volume inspect '*) /bin/cat '{}' ;;\n  *' up --detach '*) : > '{}' ;;\n",
            inspect.display(),
            applied.display()
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        crate::policy_support::with_test_effigy_home(home.path(), || {
            crate::exec::compose_ops::run_compose_up_with_env_owner(
                &root,
                &policy,
                &crate::exec::ComposeUpRequest {
                    detached: true,
                    ..Default::default()
                },
                "docker compose up",
                &[],
                None,
                &mut |_| {},
                None,
                None,
            )
            .expect("existing unlabelled volumes still start")
        });

        assert!(applied.is_file(), "compose up succeeded");
        let calls = std::fs::read_to_string(&calls).expect("read calls");
        assert!(
            !calls.contains("volume create"),
            "existing volumes are never recreated or relabelled: {calls}"
        );
        assert!(
            !calls.contains("volume rm"),
            "existing volumes are never removed: {calls}"
        );
    }

    #[test]
    fn host_shared_external_and_borrowed_volumes_get_no_checkout_labels() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let shared = "fixture-shared-cache".to_owned();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            format!(
                r#"services:
  app:
    image: alpine
    volumes:
      - '{shared}:/home/dev/.config/composer'
      - 'external-vol:/ext'
      - 'owner-db-data:/var/lib/postgresql/data'
      - 'own-data:/data'
volumes:
  '{shared}':
    name: {shared}
    external: true
  external-vol:
    name: external-vol
    external: true
  owner-db-data:
    name: owner-db-data
    external: true
  own-data:
    name: own-data
"#
            ),
        )
        .expect("write compose");

        let mut policy = crate::policy::model::test_policy(&root);
        policy.compose_files = vec![compose];
        policy.data_from = Some("dev".to_owned());
        policy.borrowed_volumes = vec![effigy_catalog::volumes::ManagedVolume {
            name: "owner-db-data".to_owned(),
            service: "db".to_owned(),
            persist: true,
            size_bytes: None,
            mount_point: None,
            mount_target: Some("/var/lib/postgresql/data".to_owned()),
        }];
        policy.render = Some(crate::policy::render::test_render(
            [shared.clone()].into_iter().collect(),
        ));

        let calls = root.join("calls");
        let script = "  *' volume ls --quiet '*) ;;\n  *' volume create '*) ;;\n";
        let bin = fake_runtime(&root, &calls, script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_effect(&root, &policy, false, None).expect("admission succeeds")
        });

        let calls = std::fs::read_to_string(&calls).expect("read calls");
        let own_create = calls
            .lines()
            .find(|line| line.contains("volume create") && line.ends_with("own-data"))
            .expect("checkout-owned volume is created");
        assert!(
            own_create.contains(&format!("{MANAGED_LABEL}=true")),
            "{own_create}"
        );

        let shared_create = calls
            .lines()
            .find(|line| line.contains("volume create") && line.ends_with(&shared))
            .expect("host-shared volume is created");
        assert!(
            !shared_create.contains("--label"),
            "host-shared volume gets no checkout labels: {shared_create}"
        );

        assert!(
            !calls.contains("external-vol"),
            "external volume is never created with checkout labels: {calls}"
        );
        assert!(
            !calls.contains("owner-db-data"),
            "borrowed volume is never created with this checkout's labels: {calls}"
        );
    }

    #[test]
    fn uncertain_volume_is_labelled_persistent() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  app:
    image: alpine
    volumes:
      - 'custom-state:/var/app/custom-state'
      - 'mixed-vol:/workspace/target'
  worker:
    image: alpine
    volumes:
      - 'mixed-vol:/var/worker/state'
volumes:
  custom-state:
    name: custom-state
  mixed-vol:
    name: mixed-vol
"#,
        )
        .expect("write compose");

        let mut policy = crate::policy::model::test_policy(&root);
        policy.compose_files = vec![compose];
        let calls = root.join("calls");
        let script = "  *' volume ls --quiet '*) ;;\n  *' volume create '*) ;;\n";
        let bin = fake_runtime(&root, &calls, script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_effect(&root, &policy, false, None)
                .expect("admission creates uncertain volumes as persistent")
        });

        let calls = std::fs::read_to_string(&calls).expect("read calls");
        for name in ["custom-state", "mixed-vol"] {
            let line = calls
                .lines()
                .find(|line| line.contains("volume create") && line.ends_with(name))
                .unwrap_or_else(|| panic!("expected volume create for `{name}` in: {calls}"));
            assert!(
                line.contains(&format!("{PERSIST_LABEL}=true")),
                "uncertain volume `{name}` must be persistent: {line}"
            );
            assert!(
                !line.contains(&format!("{PERSIST_LABEL}=false")),
                "uncertain volume `{name}` must never be disposable: {line}"
            );
        }
    }

    #[test]
    fn failed_volume_listing_or_create_stops_before_up() {
        for (label, script) in [
            (
                "ls-failure",
                "  *' volume ls --quiet '*) echo 'daemon unavailable' >&2; exit 1 ;;\n  *' up --detach '*) : > '{applied}' ;;\n",
            ),
            (
                "create-failure",
                "  *' volume ls --quiet '*) ;;\n  *' volume create '*) echo 'disk full' >&2; exit 1 ;;\n  *' up --detach '*) : > '{applied}' ;;\n",
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let compose = root.join("compose.yml");
            std::fs::write(
                &compose,
                "services:\n  app:\n    image: alpine\n    volumes: ['app-data:/data']\nvolumes:\n  app-data:\n    name: app-data\n",
            )
            .expect("write compose");
            let mut policy = crate::policy::model::test_policy(&root);
            policy.compose_files = vec![compose];
            let calls = root.join("calls");
            let applied = root.join("applied");
            let script = script.replace("{applied}", &applied.display().to_string());
            let bin = fake_runtime(&root, &calls, &script);
            let _guard = PathGuard::with_docker_bin(&bin);
            let home = tempfile::tempdir().unwrap();

            let result = crate::policy_support::with_test_effigy_home(home.path(), || {
                crate::exec::compose_ops::run_compose_up_with_env_owner(
                    &root,
                    &policy,
                    &crate::exec::ComposeUpRequest {
                        detached: true,
                        ..Default::default()
                    },
                    "docker compose up",
                    &[],
                    None,
                    &mut |_| {},
                    None,
                    None,
                )
            });

            assert!(result.is_err(), "{label} must fail before up");
            assert!(
                !applied.exists(),
                "{label} must never reach compose up"
            );
            let calls = std::fs::read_to_string(&calls).expect("read calls");
            assert!(
                !calls.contains("up --detach"),
                "{label} must stop before compose up: {calls}"
            );
            if label == "ls-failure" {
                assert!(
                    !calls.contains("volume create"),
                    "failed listing must never be read as absence: {calls}"
                );
            }
        }
    }

    #[test]
    fn rendered_volume_ownership_separates_owned_compact_from_shared_external_and_borrowed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        let compact_cache = compact_named_volume_name("demo-app-node-modules");
        let shared_compact = compact_named_volume_name("effigy-shared-composer-home");
        std::fs::write(
            &compose,
            format!(
                "services:\n  app:\n    image: alpine\nvolumes:\n  cache:\n    name: {compact_cache}\n  db:\n    name: demo-app-db-data\n  shared_cache:\n    name: {shared_compact}\n    external: true\n  ext:\n    name: corp-external-vol\n    external: true\n  borrowed:\n    name: owner-db-data\n    external: true\n"
            ),
        )
        .expect("write compose");
        let mut policy = crate::policy::model::test_policy(&root);
        policy.compose_files = vec![compose];
        policy.borrowed_volumes.push(ManagedVolume {
            name: "owner-db-data".to_owned(),
            service: "db".to_owned(),
            persist: true,
            size_bytes: None,
            mount_point: None,
            mount_target: Some("/var/lib/postgresql/data".to_owned()),
        });
        let ownership = rendered_volume_ownership(&policy).expect("rendered volume ownership");
        assert!(ownership.owned.contains(&compact_cache), "{ownership:?}");
        assert!(
            ownership.owned.contains("demo-app-db-data"),
            "{ownership:?}"
        );
        assert!(!ownership.owned.contains(&shared_compact), "{ownership:?}");
        assert!(
            !ownership.owned.contains("corp-external-vol"),
            "{ownership:?}"
        );
        assert!(!ownership.owned.contains("owner-db-data"), "{ownership:?}");
        assert!(
            ownership.excluded.contains(&shared_compact),
            "{ownership:?}"
        );
        assert!(
            ownership.excluded.contains("corp-external-vol"),
            "{ownership:?}"
        );
        assert!(
            ownership.excluded.contains("owner-db-data"),
            "{ownership:?}"
        );
    }

    #[test]
    fn up_volume_disposition_reports_created_reused_mixed_and_excludes_cache() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  app:
    image: alpine
    volumes:
      - 'app-node-modules:/workspace/node_modules'
  db:
    image: postgres:16
    volumes:
      - 'db-data:/var/lib/postgresql/data'
  redis:
    image: redis:7
    volumes:
      - 'redis-data:/data'
volumes:
  app-node-modules:
    name: app-node-modules
    labels:
      com.effigy.persist: "false"
  db-data: {}
  redis-data: {}
"#,
        )
        .expect("write compose");

        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "app".to_owned();
        policy.compose_files = vec![compose];
        let db_name = format!("{}_db-data", policy.project_name);
        let redis_name = format!("{}_redis-data", policy.project_name);

        let store = root.join("store");
        std::fs::create_dir(&store).unwrap();
        let inspect = root.join("inspect.json");
        let calls = root.join("calls");
        let script = format!(
            r#"  *' volume ls --quiet '*) for p in '{store}'/*; do [ ! -f "$p" ] || printf '%s\n' "${{p##*/}}"; done ;;
  *' volume create '*)
    name=''
    for arg do name="$arg"; done
    if [ ! -f '{store}'/"$name" ]; then
      : > '{store}'/"$name".tmp
      expect_label=0
      for arg do
        if [ "$expect_label" -eq 1 ]; then
          printf '%s\n' "$arg" >> '{store}'/"$name".tmp
          expect_label=0
        elif [ "$arg" = "--label" ]; then
          expect_label=1
        fi
      done
      mv '{store}'/"$name".tmp '{store}'/"$name"
    fi
    ;;
  *' volume inspect '*)
    printf '['
    sep=''
    ready=0
    for arg do
      if [ "$ready" -eq 0 ]; then
        [ "$arg" = inspect ] && ready=1
        continue
      fi
      case "$arg" in
        --format) ;;
        *)
          labels=''
          lsep=''
          if [ -f '{store}'/"$arg" ]; then
            while IFS= read -r line; do
              [ -z "$line" ] && continue
              k="${{line%%=*}}"
              v="${{line#*=}}"
              labels="${{labels}}${{lsep}}\"${{k}}\":\"${{v}}\""
              lsep=','
            done < '{store}'/"$arg"
          fi
          printf '%s{{"Name":"%s","Labels":{{%s}}}}' "$sep" "$arg" "$labels"
          sep=','
          ;;
      esac
    done
    printf ']\n'
    ;;
"#,
            store = store.display(),
        );
        let _ = inspect;
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        // First up: both persistent volumes created; cache volume excluded.
        let first = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::AllowExisting, None)
                .expect("first admission")
        });
        assert_eq!(
            first.volumes,
            vec![
                UpVolumeEntry {
                    name: db_name.clone(),
                    service: "db".to_owned(),
                    ownership: UpVolumeOwnership::Checkout,
                    disposition: UpVolumeDisposition::Created,
                },
                UpVolumeEntry {
                    name: redis_name.clone(),
                    service: "redis".to_owned(),
                    ownership: UpVolumeOwnership::Checkout,
                    disposition: UpVolumeDisposition::Created,
                },
            ]
        );
        drop(first);

        // Repeat up: both persistent volumes reused.
        let second = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::AllowExisting, None)
                .expect("second admission")
        });
        assert_eq!(
            second.volumes,
            vec![
                UpVolumeEntry {
                    name: db_name.clone(),
                    service: "db".to_owned(),
                    ownership: UpVolumeOwnership::Checkout,
                    disposition: UpVolumeDisposition::Reused,
                },
                UpVolumeEntry {
                    name: redis_name.clone(),
                    service: "redis".to_owned(),
                    ownership: UpVolumeOwnership::Checkout,
                    disposition: UpVolumeDisposition::Reused,
                },
            ]
        );
        drop(second);

        // Remove only redis-data: mixed created and reused.
        std::fs::remove_file(store.join(&redis_name)).unwrap();
        let mixed = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::AllowExisting, None)
                .expect("mixed admission")
        });
        assert_eq!(
            mixed.volumes,
            vec![
                UpVolumeEntry {
                    name: db_name,
                    service: "db".to_owned(),
                    ownership: UpVolumeOwnership::Checkout,
                    disposition: UpVolumeDisposition::Reused,
                },
                UpVolumeEntry {
                    name: redis_name,
                    service: "redis".to_owned(),
                    ownership: UpVolumeOwnership::Checkout,
                    disposition: UpVolumeDisposition::Created,
                },
            ]
        );
    }

    #[test]
    fn up_volume_disposition_reports_unknown_for_non_creatable_absent_volume() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  db:
    image: postgres:16
    volumes:
      - 'custom-data:/var/lib/postgresql/data'
volumes:
  custom-data:
    driver: custom
"#,
        )
        .expect("write compose");

        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "db".to_owned();
        policy.compose_files = vec![compose];
        let custom_name = format!("{}_custom-data", policy.project_name);

        let calls = root.join("calls");
        let script = "  *' volume ls --quiet '*) ;;\n";
        let bin = fake_runtime(&root, &calls, script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        let admission = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::AllowExisting, None)
                .expect("admission succeeds")
        });
        assert_eq!(
            admission.volumes,
            vec![UpVolumeEntry {
                name: custom_name,
                service: "db".to_owned(),
                ownership: UpVolumeOwnership::Checkout,
                disposition: UpVolumeDisposition::Unknown,
            }]
        );
        let calls = std::fs::read_to_string(&calls).expect("read calls");
        assert!(!calls.contains("volume create"), "{calls}");
    }

    #[test]
    fn up_volume_disposition_never_reports_created_on_failed_inspection() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  db:
    image: postgres:16
    volumes:
      - 'db-data:/var/lib/postgresql/data'
volumes:
  db-data: {}
"#,
        )
        .expect("write compose");

        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "db".to_owned();
        policy.compose_files = vec![compose];
        let db_name = format!("{}_db-data", policy.project_name);

        let calls = root.join("calls");
        let script = format!(
            "  *' volume ls --quiet '*) printf '%s\\n' '{db_name}' ;;\n  *' volume inspect '*) echo 'inspect failed' >&2; exit 1 ;;\n"
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        let err = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::AllowExisting, None)
        })
        .err()
        .expect("failed inspection must refuse");
        assert!(err.to_string().contains("inspect failed"), "{err}");
        let calls = std::fs::read_to_string(&calls).expect("read calls");
        assert!(!calls.contains("volume create"), "{calls}");
    }

    #[test]
    fn require_fresh_volumes_allows_absent_with_existing_cache_and_refuses_disallowed_cases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = tempfile::tempdir().unwrap();

        // 1. Absent persistent volume + existing non-persistent cache volume succeeds.
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  app:
    image: alpine
    volumes:
      - 'cache-vol:/workspace/node_modules'
  db:
    image: postgres:16
    volumes:
      - 'db-data:/var/lib/postgresql/data'
volumes:
  cache-vol:
    name: cache-vol
  db-data: {}
"#,
        )
        .unwrap();
        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "app".to_owned();
        policy.compose_files = vec![compose.clone()];
        let db_name = format!("{}_db-data", policy.project_name);

        let store = root.join("store");
        std::fs::create_dir(&store).unwrap();
        std::fs::write(
            store.join("cache-vol"),
            format!("com.docker.compose.project={}\n", policy.project_name),
        )
        .unwrap();
        let calls = root.join("calls");
        let script = format!(
            r#"  *' volume ls --quiet '*) [ ! -f '{root}/fail-ls' ] || {{ echo 'daemon down' >&2; exit 1; }}; for p in '{store}'/*; do [ ! -f "$p" ] || printf '%s\n' "${{p##*/}}"; done ;;
  *' volume create '*)
    name=''
    for arg do name="$arg"; done
    if [ ! -f '{store}'/"$name" ]; then
      : > '{store}'/"$name".tmp
      expect_label=0
      for arg do
        if [ "$expect_label" -eq 1 ]; then
          printf '%s\n' "$arg" >> '{store}'/"$name".tmp
          expect_label=0
        elif [ "$arg" = "--label" ]; then
          expect_label=1
        fi
      done
      mv '{store}'/"$name".tmp '{store}'/"$name"
    fi
    ;;
  *' volume inspect '*)
    printf '['
    sep=''
    ready=0
    for arg do
      if [ "$ready" -eq 0 ]; then
        [ "$arg" = inspect ] && ready=1
        continue
      fi
      case "$arg" in
        --format) ;;
        *)
          labels=''
          lsep=''
          if [ -f '{store}'/"$arg" ]; then
            while IFS= read -r line; do
              [ -z "$line" ] && continue
              k="${{line%%=*}}"
              v="${{line#*=}}"
              labels="${{labels}}${{lsep}}\"${{k}}\":\"${{v}}\""
              lsep=','
            done < '{store}'/"$arg"
          fi
          printf '%s{{"Name":"%s","Labels":{{%s}}}}' "$sep" "$arg" "$labels"
          sep=','
          ;;
      esac
    done
    printf ']\n'
    ;;
"#,
            root = root.display(),
            store = store.display(),
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);

        let fresh = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::RequireFresh, None)
                .expect("absent persistent volume with existing cache succeeds")
        });
        assert_eq!(
            fresh.volumes,
            vec![UpVolumeEntry {
                name: db_name.clone(),
                service: "db".to_owned(),
                ownership: UpVolumeOwnership::Checkout,
                disposition: UpVolumeDisposition::Created,
            }]
        );
        drop(fresh);

        // 2. Existing persistent volume refuses by name without creating anything.
        std::fs::write(&calls, "").unwrap();
        let existing_err = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::RequireFresh, None)
        })
        .err()
        .expect("existing persistent volume refuses");
        assert!(
            existing_err.to_string().contains(&db_name),
            "{existing_err}"
        );
        let recorded = std::fs::read_to_string(&calls).unwrap();
        assert!(!recorded.contains("volume create"), "{recorded}");

        // 3. Unreadable listing refuses naming the persistent volume without creating anything.
        std::fs::remove_file(store.join(&db_name)).unwrap();
        std::fs::write(root.join("fail-ls"), "").unwrap();
        std::fs::write(&calls, "").unwrap();
        let ls_err = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::RequireFresh, None)
        })
        .err()
        .expect("unreadable listing refuses");
        let ls_msg = ls_err.to_string();
        assert!(ls_msg.contains(&db_name), "{ls_msg}");
        let recorded = std::fs::read_to_string(&calls).unwrap();
        assert!(!recorded.contains("volume create"), "{recorded}");
        std::fs::remove_file(root.join("fail-ls")).unwrap();

        // 4. Borrowed, external, and host_shared persistent volumes each refuse by name.
        for (label, vol_yaml, expected_owner, extra_setup) in [
            (
                "borrowed",
                "owner-db:\n    name: owner-db\n    external: true",
                "borrowed",
                "borrowed",
            ),
            (
                "external",
                "ext-db:\n    name: ext-db\n    external: true",
                "external",
                "none",
            ),
            (
                "host_shared",
                "shared-db:\n    name: shared-db\n    external: true",
                "host_shared",
                "shared",
            ),
        ] {
            let vol_name = match label {
                "borrowed" => "owner-db",
                "external" => "ext-db",
                _ => "shared-db",
            };
            std::fs::write(
                &compose,
                format!(
                    "services:\n  db:\n    image: postgres:16\n    volumes:\n      - '{vol_name}:/var/lib/postgresql/data'\nvolumes:\n  {vol_yaml}\n"
                ),
            )
            .unwrap();
            let mut p = crate::policy::model::test_policy(&root);
            p.primary_service = "db".to_owned();
            p.compose_files = vec![compose.clone()];
            if extra_setup == "borrowed" {
                p.borrowed_volumes = vec![ManagedVolume {
                    name: vol_name.to_owned(),
                    service: "db".to_owned(),
                    persist: true,
                    size_bytes: None,
                    mount_point: None,
                    mount_target: Some("/var/lib/postgresql/data".to_owned()),
                }];
            } else if extra_setup == "shared" {
                p.render = Some(crate::policy::render::test_render(
                    [vol_name.to_owned()].into_iter().collect(),
                ));
            }
            std::fs::write(&calls, "").unwrap();
            let err = crate::policy_support::with_test_effigy_home(home.path(), || {
                admit_compose_volume_up(&root, &p, VolumeReusePolicy::RequireFresh, None)
            })
            .err()
            .unwrap_or_else(|| panic!("{label} persistent volume must refuse"));
            let msg = err.to_string();
            assert!(
                msg.contains(vol_name) && msg.contains(expected_owner),
                "{label}: {msg}"
            );
            let recorded = std::fs::read_to_string(&calls).unwrap();
            assert!(!recorded.contains("volume create"), "{label}: {recorded}");
        }
    }

    #[test]
    fn declared_persistent_volumes_returns_reused_without_runtime_calls() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  app:
    image: alpine
    volumes:
      - 'cache-vol:/workspace/node_modules'
  db:
    image: postgres:16
    volumes:
      - 'db-data:/var/lib/postgresql/data'
volumes:
  cache-vol:
    name: cache-vol
  db-data: {}
"#,
        )
        .unwrap();
        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "app".to_owned();
        policy.compose_files = vec![compose];
        let entries = declared_persistent_volumes(&policy, UpVolumeDisposition::Reused)
            .expect("declared persistent volumes");
        assert_eq!(
            entries,
            vec![UpVolumeEntry {
                name: format!("{}_db-data", policy.project_name),
                service: "db".to_owned(),
                ownership: UpVolumeOwnership::Checkout,
                disposition: UpVolumeDisposition::Reused,
            }]
        );
    }

    #[test]
    fn race_between_listing_and_create_reports_unknown_and_refuses_fresh_mode() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  db:
    image: postgres:16
    volumes:
      - 'db-data:/var/lib/postgresql/data'
volumes:
  db-data: {}
"#,
        )
        .unwrap();
        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "db".to_owned();
        policy.compose_files = vec![compose];
        let db_name = format!("{}_db-data", policy.project_name);

        let store = root.join("store");
        std::fs::create_dir(&store).unwrap();
        let calls = root.join("calls");
        // Simulate an outside client creating `db-data` right after `volume ls --quiet`
        // returns empty and before `volume create` executes. Because `volume create` is
        // idempotent, the pre-existing volume keeps the racing client's labels (no nonce).
        let script = format!(
            r#"  *' volume ls --quiet '*)
    for p in '{store}'/*; do [ ! -f "$p" ] || printf '%s\n' "${{p##*/}}"; done
    printf 'com.docker.compose.project={project}\n' > '{store}/{db_name}'
    ;;
  *' volume create '*)
    name=''
    for arg do name="$arg"; done
    if [ ! -f '{store}'/"$name" ]; then
      : > '{store}'/"$name".tmp
      expect_label=0
      for arg do
        if [ "$expect_label" -eq 1 ]; then
          printf '%s\n' "$arg" >> '{store}'/"$name".tmp
          expect_label=0
        elif [ "$arg" = "--label" ]; then
          expect_label=1
        fi
      done
      mv '{store}'/"$name".tmp '{store}'/"$name"
    fi
    ;;
  *' volume inspect '*)
    printf '['
    sep=''
    ready=0
    for arg do
      if [ "$ready" -eq 0 ]; then
        [ "$arg" = inspect ] && ready=1
        continue
      fi
      case "$arg" in
        --format) ;;
        *)
          labels=''
          lsep=''
          if [ -f '{store}'/"$arg" ]; then
            while IFS= read -r line; do
              [ -z "$line" ] && continue
              k="${{line%%=*}}"
              v="${{line#*=}}"
              labels="${{labels}}${{lsep}}\"${{k}}\":\"${{v}}\""
              lsep=','
            done < '{store}'/"$arg"
          fi
          printf '%s{{"Name":"%s","Labels":{{%s}}}}' "$sep" "$arg" "$labels"
          sep=','
          ;;
      esac
    done
    printf ']\n'
    ;;
"#,
            store = store.display(),
            project = policy.project_name,
            db_name = db_name,
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        // In AllowExisting mode, the raced volume must be reported as `unknown`, never `created`.
        let raced = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::AllowExisting, None)
                .expect("allow existing succeeds with unknown disposition")
        });
        assert_eq!(
            raced.volumes,
            vec![UpVolumeEntry {
                name: db_name.clone(),
                service: "db".to_owned(),
                ownership: UpVolumeOwnership::Checkout,
                disposition: UpVolumeDisposition::Unknown,
            }]
        );
        drop(raced);

        // In RequireFresh mode, the same race must fail closed naming the volume.
        std::fs::remove_file(store.join(&db_name)).unwrap();
        let err = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::RequireFresh, None)
        })
        .err()
        .expect("fresh mode must refuse when another client created the volume");
        let msg = err.to_string();
        assert!(msg.contains(&db_name), "{msg}");
    }

    #[test]
    fn ensure_borrowed_data_volumes_reports_created_reused_and_unknown_on_race() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let mut policy = crate::policy::model::test_policy(&root);
        policy.data_from = Some("owner".to_owned());
        policy.data_peers = vec![crate::policy::model::EffectiveDataPeer {
            environment: "owner".to_owned(),
            project_name: "owner-proj".to_owned(),
            services: vec!["db".to_owned()],
        }];
        policy.borrowed_volumes = vec![ManagedVolume {
            name: "owner-db-data".to_owned(),
            service: "db".to_owned(),
            persist: true,
            size_bytes: None,
            mount_point: None,
            mount_target: Some("/var/lib/postgresql/data".to_owned()),
        }];

        let store = root.join("store");
        std::fs::create_dir(&store).unwrap();
        let calls = root.join("calls");
        let race_flag = root.join("race");
        let script = format!(
            r#"  *' volume ls --quiet '*)
    for p in '{store}'/*; do [ ! -f "$p" ] || printf '%s\n' "${{p##*/}}"; done
    if [ -f '{race}' ]; then
      printf 'com.docker.compose.project=owner-proj\n' > '{store}/owner-db-data'
    fi
    ;;
  *' volume create '*)
    name=''
    for arg do name="$arg"; done
    if [ ! -f '{store}'/"$name" ]; then
      : > '{store}'/"$name".tmp
      expect_label=0
      for arg do
        if [ "$expect_label" -eq 1 ]; then
          printf '%s\n' "$arg" >> '{store}'/"$name".tmp
          expect_label=0
        elif [ "$arg" = "--label" ]; then
          expect_label=1
        fi
      done
      mv '{store}'/"$name".tmp '{store}'/"$name"
    fi
    ;;
  *' volume inspect '*)
    printf '['
    sep=''
    ready=0
    for arg do
      if [ "$ready" -eq 0 ]; then
        [ "$arg" = inspect ] && ready=1
        continue
      fi
      case "$arg" in
        --format) ;;
        *)
          labels=''
          lsep=''
          if [ -f '{store}'/"$arg" ]; then
            while IFS= read -r line; do
              [ -z "$line" ] && continue
              k="${{line%%=*}}"
              v="${{line#*=}}"
              labels="${{labels}}${{lsep}}\"${{k}}\":\"${{v}}\""
              lsep=','
            done < '{store}'/"$arg"
          fi
          printf '%s{{"Name":"%s","Labels":{{%s}}}}' "$sep" "$arg" "$labels"
          sep=','
          ;;
      esac
    done
    printf ']\n'
    ;;
"#,
            store = store.display(),
            race = race_flag.display(),
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        let created = crate::policy_support::with_test_effigy_home(home.path(), || {
            ensure_borrowed_data_volumes_with_dispositions(&root, &policy)
                .expect("create absent borrowed volume")
        });
        assert_eq!(
            created.get("owner-db-data"),
            Some(&UpVolumeDisposition::Created)
        );

        let reused = crate::policy_support::with_test_effigy_home(home.path(), || {
            ensure_borrowed_data_volumes_with_dispositions(&root, &policy)
                .expect("reuse existing borrowed volume")
        });
        assert_eq!(
            reused.get("owner-db-data"),
            Some(&UpVolumeDisposition::Reused)
        );

        std::fs::remove_file(store.join("owner-db-data")).unwrap();
        std::fs::write(&race_flag, "").unwrap();
        let raced = crate::policy_support::with_test_effigy_home(home.path(), || {
            ensure_borrowed_data_volumes_with_dispositions(&root, &policy)
                .expect("race on borrowed volume reports unknown")
        });
        assert_eq!(
            raced.get("owner-db-data"),
            Some(&UpVolumeDisposition::Unknown)
        );
    }

    #[test]
    fn require_fresh_volumes_ignores_raced_or_unreadable_non_persistent_cache() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  app:
    image: alpine
    volumes:
      - 'cache-vol:/workspace/node_modules'
  db:
    image: postgres:16
    volumes:
      - 'db-data:/var/lib/postgresql/data'
volumes:
  cache-vol:
    name: cache-vol
  db-data: {}
"#,
        )
        .unwrap();
        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "app".to_owned();
        policy.compose_files = vec![compose];
        let db_name = format!("{}_db-data", policy.project_name);

        let store = root.join("store");
        std::fs::create_dir(&store).unwrap();
        let calls = root.join("calls");
        // Simulate an outside client creating `cache-vol` between listing and
        // create, AND make inspecting `cache-vol` fail. Only `db-data` is
        // persistent, so `--require-fresh-volumes` must still succeed and report
        // only `db-data` as `created`.
        let script = format!(
            r#"  *' volume ls --quiet '*)
    for p in '{store}'/*; do [ ! -f "$p" ] || printf '%s\n' "${{p##*/}}"; done
    printf 'com.docker.compose.project={project}\n' > '{store}/cache-vol'
    ;;
  *' volume create '*)
    name=''
    for arg do name="$arg"; done
    if [ ! -f '{store}'/"$name" ]; then
      : > '{store}'/"$name".tmp
      expect_label=0
      for arg do
        if [ "$expect_label" -eq 1 ]; then
          printf '%s\n' "$arg" >> '{store}'/"$name".tmp
          expect_label=0
        elif [ "$arg" = "--label" ]; then
          expect_label=1
        fi
      done
      mv '{store}'/"$name".tmp '{store}'/"$name"
    fi
    ;;
  *' volume inspect '*)
    case "$*" in
      *cache-vol*) echo 'cache inspect unavailable' >&2; exit 1 ;;
    esac
    printf '['
    sep=''
    ready=0
    for arg do
      if [ "$ready" -eq 0 ]; then
        [ "$arg" = inspect ] && ready=1
        continue
      fi
      case "$arg" in
        --format) ;;
        *)
          labels=''
          lsep=''
          if [ -f '{store}'/"$arg" ]; then
            while IFS= read -r line; do
              [ -z "$line" ] && continue
              k="${{line%%=*}}"
              v="${{line#*=}}"
              labels="${{labels}}${{lsep}}\"${{k}}\":\"${{v}}\""
              lsep=','
            done < '{store}'/"$arg"
          fi
          printf '%s{{"Name":"%s","Labels":{{%s}}}}' "$sep" "$arg" "$labels"
          sep=','
          ;;
      esac
    done
    printf ']\n'
    ;;
"#,
            store = store.display(),
            project = policy.project_name,
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        let admission = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::RequireFresh, None)
                .expect("raced/unreadable non-persistent cache must not refuse fresh mode")
        });
        assert_eq!(
            admission.volumes,
            vec![UpVolumeEntry {
                name: db_name,
                service: "db".to_owned(),
                ownership: UpVolumeOwnership::Checkout,
                disposition: UpVolumeDisposition::Created,
            }]
        );
    }

    #[test]
    fn require_fresh_volumes_ignores_listed_cache_whose_inspection_fails() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  app:
    image: alpine
    volumes:
      - 'cache-vol:/workspace/node_modules'
  db:
    image: postgres:16
    volumes:
      - 'db-data:/var/lib/postgresql/data'
volumes:
  cache-vol:
    name: cache-vol
  db-data: {}
"#,
        )
        .unwrap();
        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "app".to_owned();
        policy.compose_files = vec![compose];
        let db_name = format!("{}_db-data", policy.project_name);

        let store = root.join("store");
        std::fs::create_dir(&store).unwrap();
        std::fs::write(
            store.join("cache-vol"),
            format!("com.docker.compose.project={}\n", policy.project_name),
        )
        .unwrap();
        let calls = root.join("calls");
        let script = format!(
            r#"  *' volume ls --quiet '*)
    for p in '{store}'/*; do [ ! -f "$p" ] || printf '%s\n' "${{p##*/}}"; done
    ;;
  *' volume create '*)
    name=''
    for arg do name="$arg"; done
    if [ ! -f '{store}'/"$name" ]; then
      : > '{store}'/"$name".tmp
      expect_label=0
      for arg do
        if [ "$expect_label" -eq 1 ]; then
          printf '%s\n' "$arg" >> '{store}'/"$name".tmp
          expect_label=0
        elif [ "$arg" = "--label" ]; then
          expect_label=1
        fi
      done
      mv '{store}'/"$name".tmp '{store}'/"$name"
    fi
    ;;
  *' volume inspect '*)
    case "$*" in
      *cache-vol*) echo 'cache inspect unavailable' >&2; exit 1 ;;
    esac
    printf '['
    sep=''
    ready=0
    for arg do
      if [ "$ready" -eq 0 ]; then
        [ "$arg" = inspect ] && ready=1
        continue
      fi
      case "$arg" in
        --format) ;;
        *)
          labels=''
          lsep=''
          if [ -f '{store}'/"$arg" ]; then
            while IFS= read -r line; do
              [ -z "$line" ] && continue
              k="${{line%%=*}}"
              v="${{line#*=}}"
              labels="${{labels}}${{lsep}}\"${{k}}\":\"${{v}}\""
              lsep=','
            done < '{store}'/"$arg"
          fi
          printf '%s{{"Name":"%s","Labels":{{%s}}}}' "$sep" "$arg" "$labels"
          sep=','
          ;;
      esac
    done
    printf ']\n'
    ;;
"#,
            store = store.display(),
        );
        let bin = fake_runtime(&root, &calls, &script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        let admission = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::RequireFresh, None)
                .expect("listed cache with failing inspection must not refuse fresh mode")
        });
        assert_eq!(
            admission.volumes,
            vec![UpVolumeEntry {
                name: db_name,
                service: "db".to_owned(),
                ownership: UpVolumeOwnership::Checkout,
                disposition: UpVolumeDisposition::Created,
            }]
        );
    }

    #[test]
    fn require_fresh_volumes_never_deletes_on_later_race_or_inspect_failure() {
        for mode in ["race", "inspect-failure"] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let compose = root.join("compose.yml");
            std::fs::write(
                &compose,
                r#"services:
  db:
    image: postgres:16
    volumes:
      - 'db-data:/var/lib/postgresql/data'
  redis:
    image: redis:7
    volumes:
      - 'redis-data:/data'
volumes:
  db-data: {}
  redis-data: {}
"#,
            )
            .unwrap();
            let mut policy = crate::policy::model::test_policy(&root);
            policy.primary_service = "db".to_owned();
            policy.compose_files = vec![compose];
            let db_name = format!("{}_db-data", policy.project_name);
            let redis_name = format!("{}_redis-data", policy.project_name);

            let store = root.join("store");
            std::fs::create_dir(&store).unwrap();
            let calls = root.join("calls");
            let fail_inspect = if mode == "inspect-failure" {
                format!(
                    "    case \"$*\" in *{redis_name}*) echo 'inspect failed' >&2; exit 1 ;; esac\n"
                )
            } else {
                String::new()
            };
            let race_redis = if mode == "race" {
                format!(
                    "    printf 'com.docker.compose.project={project}\\ncom.other=kept\\n' > '{store}/{redis_name}'\n",
                    project = policy.project_name,
                    store = store.display(),
                )
            } else {
                String::new()
            };
            let script = format!(
                r#"  *' volume ls --quiet '*)
    for p in '{store}'/*; do [ ! -f "$p" ] || printf '%s\n' "${{p##*/}}"; done
{race_redis}    ;;
  *' volume create '*)
    name=''
    for arg do name="$arg"; done
    if [ ! -f '{store}'/"$name" ]; then
      : > '{store}'/"$name".tmp
      expect_label=0
      for arg do
        if [ "$expect_label" -eq 1 ]; then
          printf '%s\n' "$arg" >> '{store}'/"$name".tmp
          expect_label=0
        elif [ "$arg" = "--label" ]; then
          expect_label=1
        fi
      done
      mv '{store}'/"$name".tmp '{store}'/"$name"
    fi
    ;;
  *' volume rm '*)
    name=''
    for arg do name="$arg"; done
    rm -f '{store}'/"$name"
    ;;
  *' volume inspect '*)
{fail_inspect}    printf '['
    sep=''
    ready=0
    for arg do
      if [ "$ready" -eq 0 ]; then
        [ "$arg" = inspect ] && ready=1
        continue
      fi
      case "$arg" in
        --format) ;;
        *)
          labels=''
          lsep=''
          if [ -f '{store}'/"$arg" ]; then
            while IFS= read -r line; do
              [ -z "$line" ] && continue
              k="${{line%%=*}}"
              v="${{line#*=}}"
              labels="${{labels}}${{lsep}}\"${{k}}\":\"${{v}}\""
              lsep=','
            done < '{store}'/"$arg"
          fi
          printf '%s{{"Name":"%s","Labels":{{%s}}}}' "$sep" "$arg" "$labels"
          sep=','
          ;;
      esac
    done
    printf ']\n'
    ;;
"#,
                store = store.display(),
                fail_inspect = fail_inspect,
                race_redis = race_redis,
            );
            let bin = fake_runtime(&root, &calls, &script);
            let _guard = PathGuard::with_docker_bin(&bin);
            let home = tempfile::tempdir().unwrap();

            let err = crate::policy_support::with_test_effigy_home(home.path(), || {
                admit_compose_volume_up(&root, &policy, VolumeReusePolicy::RequireFresh, None)
            })
            .err()
            .unwrap_or_else(|| panic!("{mode}: must refuse"));
            let msg = err.to_string();
            assert!(
                msg.contains(&redis_name) && msg.contains(&db_name),
                "{mode}: refusal must name both failing and already-created volumes: {msg}"
            );
            let recorded = std::fs::read_to_string(&calls).unwrap_or_default();
            assert!(
                !recorded.contains("volume rm"),
                "{mode}: --require-fresh-volumes must never delete volumes: {recorded}"
            );
            assert!(
                store.join(&db_name).exists(),
                "{mode}: already-created db-data must be kept (never deleted)"
            );
            assert!(
                store.join(&redis_name).exists(),
                "{mode}: unverified or raced redis-data must never be deleted"
            );
            if mode == "race" {
                let contents = std::fs::read_to_string(store.join(&redis_name)).unwrap();
                assert!(
                    contents.contains("com.other=kept"),
                    "raced volume data/labels preserved: {contents}"
                );
            }
        }
    }

    #[test]
    fn require_fresh_volumes_refuses_custom_driver_persistent_volume() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            r#"services:
  db:
    image: postgres:16
    volumes:
      - 'custom-data:/var/lib/postgresql/data'
volumes:
  custom-data:
    driver: custom
"#,
        )
        .unwrap();
        let mut policy = crate::policy::model::test_policy(&root);
        policy.primary_service = "db".to_owned();
        policy.compose_files = vec![compose];
        let custom_name = format!("{}_custom-data", policy.project_name);

        let calls = root.join("calls");
        let script = "  *' volume ls --quiet '*) ;;\n";
        let bin = fake_runtime(&root, &calls, script);
        let _guard = PathGuard::with_docker_bin(&bin);
        let home = tempfile::tempdir().unwrap();

        let err = crate::policy_support::with_test_effigy_home(home.path(), || {
            admit_compose_volume_up(&root, &policy, VolumeReusePolicy::RequireFresh, None)
        })
        .err()
        .expect("custom-driver persistent volume must refuse in fresh mode");
        let msg = err.to_string();
        assert!(
            msg.contains(&custom_name) && msg.contains("non-ordinary"),
            "{msg}"
        );
        let recorded = std::fs::read_to_string(&calls).unwrap_or_default();
        assert!(!recorded.contains("volume create"), "{recorded}");
    }
}
