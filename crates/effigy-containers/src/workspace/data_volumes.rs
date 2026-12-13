use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use effigy_catalog::volumes::ManagedVolume;
use serde_yaml::Value;

use super::compose_rewrite::{compose_mount_source, compose_mount_target};
use super::normalize_guest_target;
use crate::policy::render::Draft;
use crate::ContainerPolicyError;

/// A catalog volume shared with a workspace-bound environment. Only policy
/// resolution from the generated inventory and the declared peer creates this.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceDataVolume {
    pub(crate) volume: ManagedVolume,
    pub(crate) owner_project: String,
    pub(crate) borrowed: bool,
    pub(crate) mounted: bool,
    pub(crate) legacy_compact_name: Option<String>,
}

/// Check the generated catalog declaration and every input that could change
/// it. Run again after the workspace rewrite, which can replace mounts too.
pub(crate) fn prove_workspace_data_volumes(
    container: &str,
    compose_files: &[PathBuf],
    volumes: &BTreeMap<String, WorkspaceDataVolume>,
    draft: &mut Draft,
) -> Result<BTreeSet<String>, ContainerPolicyError> {
    let mut mounted = BTreeSet::new();
    if volumes.is_empty() {
        return Ok(mounted);
    }
    let refusal = |detail: &str| {
        ContainerPolicyError::TaskInvocation(format!(
            "container `{container}` cannot prove generated data_from volume source: {detail}"
        ))
    };
    let documents = compose_files
        .iter()
        .map(|path| {
            let content = draft.read(path)?;
            serde_yaml::from_str::<Value>(&content).map_err(|error| refusal(&error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    for (name, proof) in volumes {
        let target = proof.volume.mount_target.as_deref().ok_or_else(|| {
            refusal(&format!(
                "catalog volume `{name}` has no declared mount target"
            ))
        })?;
        let normalized_target = normalize_guest_target(container, target)?;
        let service_name = proof.volume.service.as_str();
        for (index, document) in documents.iter().enumerate() {
            let changed = || {
                refusal(&format!(
                "Compose input {} changes or shadows catalog volume `{name}` at `{service_name}:{target}`",
                index + 1
            ))
            };
            if !document.is_mapping()
                || document.get("include").is_some()
                || document.get("<<").is_some()
            {
                return Err(changed());
            }
            let definitions = document.get("volumes").map(Value::as_mapping);
            if let Some(definitions) = definitions {
                let definitions = definitions.ok_or_else(changed)?;
                for (key, definition) in definitions {
                    let key = key.as_str().ok_or_else(changed)?;
                    if key == name {
                        if index != 0 || !catalog_definition(definition, name, proof.borrowed) {
                            return Err(changed());
                        }
                    } else if key.contains('$')
                        || matches!(definition, Value::Tagged(_))
                        || definition.get("<<").is_some()
                        || definition.get("external").is_some_and(Value::is_mapping)
                        || definition.get("name").is_some_and(|alias| {
                            alias
                                .as_str()
                                .is_none_or(|alias| alias == name || alias.contains('$'))
                        })
                    {
                        return Err(changed());
                    }
                }
            }
            if index == 0 && document.get("volumes").and_then(|v| v.get(name)).is_none() {
                return Err(changed());
            }
            let Some(services) = document.get("services") else {
                continue;
            };
            if services.get("<<").is_some() {
                return Err(changed());
            }
            for (service, definition) in services.as_mapping().ok_or_else(changed)? {
                if !definition.is_mapping()
                    || definition.get("extends").is_some()
                    || definition.get("volumes_from").is_some()
                    || definition.get("<<").is_some()
                {
                    return Err(changed());
                }
                let owns_mount = service.as_str() == Some(service_name);
                if owns_mount
                    && ["tmpfs", "configs", "secrets"]
                        .iter()
                        .any(|key| definition.get(*key).is_some())
                {
                    // Compose can mount these independently of the volume list.
                    return Err(changed());
                }
                let Some(mounts) = definition.get("volumes") else {
                    continue;
                };
                for mount in mounts.as_sequence().ok_or_else(changed)? {
                    let destination = compose_mount_target(mount).ok_or_else(changed)?;
                    let source = compose_mount_source(mount);
                    if matches!(mount, Value::Tagged(_))
                        || mount.get("<<").is_some()
                        || destination.contains('$')
                        || source.as_deref().is_some_and(|source| source.contains('$'))
                    {
                        return Err(changed());
                    }
                    let destination = normalize_guest_target(container, &destination)?;
                    let shadows =
                        owns_mount && Path::new(&destination).starts_with(&normalized_target);
                    if source.as_deref() != Some(name) && !shadows {
                        continue;
                    }
                    if index != 0
                        || !owns_mount
                        || destination != normalized_target
                        || !matches!(mount.as_str().and_then(crate::parse_mount_parts),
                            Some((source, dest, None | Some("rw" | "ro"))) if source == name && dest == target)
                    {
                        return Err(changed());
                    }
                    if !mounted.insert(name.clone()) {
                        return Err(changed());
                    }
                }
            }
        }
    }
    // Some schemas declare a volume their fragment does not mount. Keep its
    // definition reserved, without granting it mount authority.
    Ok(mounted)
}

fn catalog_definition(definition: &Value, name: &str, borrowed: bool) -> bool {
    let Some(fields) = definition.as_mapping() else {
        return false;
    };
    if borrowed {
        return fields.len() == 1 && fields.get("external").and_then(Value::as_bool) == Some(true);
    }
    fields.len() == 3
        && fields.get("driver").and_then(Value::as_str) == Some("local")
        && fields.get("name").and_then(Value::as_str) == Some(name)
        && fields.get("labels").is_some_and(Value::is_mapping)
}
