//! Runtime secret storage and the build inputs that must stay disjoint from it.

use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde_yaml::Value;
use sha2::{Digest, Sha256};

use crate::policy::model::{ContainerPolicyError, EffectiveContainerPolicy};

fn canonical(path: &Path) -> Result<PathBuf, ContainerPolicyError> {
    crate::workspace::resolve_mount_source(path).ok_or_else(|| {
        ContainerPolicyError::TaskInvocation(format!(
            "cannot resolve runtime secret or build path `{}`",
            path.display()
        ))
    })
}

pub(crate) fn runtime_secret_store() -> Result<PathBuf, ContainerPolicyError> {
    let home = crate::effigy_home().ok_or_else(|| {
        ContainerPolicyError::TaskInvocation("cannot locate Effigy runtime secret storage".into())
    })?;
    Ok(canonical(&home)?.join("container-runtime-secrets"))
}

pub fn runtime_secret_checkout_dir(repo_root: &Path) -> Result<PathBuf, ContainerPolicyError> {
    let checkout = canonical(repo_root)?;
    let store = runtime_secret_store()?;
    let digest = Sha256::digest(checkout.as_os_str().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let dir = store.join(digest);
    for path in [&store, &dir] {
        match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => {
                return Err(ContainerPolicyError::TaskInvocation(format!(
                    "runtime secret storage `{}` must be a directory without a symlink",
                    path.display()
                )))
            }
        }
    }
    Ok(dir)
}

pub fn runtime_secret_stage_dir(
    repo_root: &Path,
    name: &str,
) -> Result<PathBuf, ContainerPolicyError> {
    if Path::new(name).file_name() != Some(name.as_ref()) {
        return Err(ContainerPolicyError::TaskInvocation(
            "invalid name for secret runtime directory".into(),
        ));
    }
    Ok(runtime_secret_checkout_dir(repo_root)?.join(name))
}

/// Check the declared mount before publishing any values. A Compose overlay
/// must not replace it or expose the staging store through another bind.
pub fn validate_runtime_secret_mount(
    policy: &EffectiveContainerPolicy,
    expected: &Path,
) -> Result<(), ContainerPolicyError> {
    let Some(target) = policy
        .secret_runtime_dir
        .as_deref()
        .filter(|_| policy.render.is_some())
    else {
        return Ok(());
    };
    let store = canonical(&runtime_secret_store()?)?;
    let project_dir = policy
        .compose_files
        .first()
        .and_then(|file| file.parent())
        .unwrap_or(&policy.repo_root);
    let refuse = || {
        ContainerPolicyError::TaskInvocation(format!(
        "container `{}` needs one private read-only runtime secret mount on its primary service",
        policy.name
    ))
    };
    let mut verified = false;
    for file in &policy.compose_files {
        let mut document: Value =
            serde_yaml::from_str(&policy.read_compose(file)?).map_err(|_| refuse())?;
        document.apply_merge().map_err(|_| refuse())?;
        if document.get("include").is_some()
            || matches!(document.get("services"), Some(Value::Tagged(_)))
        {
            return Err(refuse());
        }
        let Some(services) = document.get("services").and_then(Value::as_mapping) else {
            continue;
        };
        for (name, service) in services {
            if matches!(service, Value::Tagged(_))
                || service.get("extends").is_some()
                || service.get("volumes_from").is_some()
                || matches!(service.get("volumes"), Some(Value::Tagged(_)))
            {
                return Err(refuse());
            }
            for volume in service
                .get("volumes")
                .and_then(Value::as_sequence)
                .into_iter()
                .flatten()
            {
                let (source, guest, read_only) = if let Some(volume) = volume.as_str() {
                    match crate::parse_mount_parts(volume) {
                        Some((source, guest, mode)) => (Some(source), guest, mode == Some("ro")),
                        None => (None, volume, false),
                    }
                } else {
                    let Some(guest) = volume.get("target").and_then(Value::as_str) else {
                        continue;
                    };
                    let source = (volume.get("type").and_then(Value::as_str) == Some("bind"))
                        .then(|| volume.get("source").and_then(Value::as_str))
                        .flatten();
                    (
                        source,
                        guest,
                        volume.get("read_only").and_then(Value::as_bool) == Some(true),
                    )
                };
                let source = source
                    .filter(|value| crate::looks_like_bind_mount_source(value))
                    .and_then(|value| {
                        crate::workspace::resolve_mount_source(&project_dir.join(value))
                    });
                if name.as_str() == Some(policy.primary_service.as_str())
                    && guest.trim_end_matches('/') == target.trim_end_matches('/')
                {
                    if verified || !read_only || source.as_deref() != Some(expected) {
                        return Err(refuse());
                    }
                    verified = true;
                } else if source
                    .as_deref()
                    .is_some_and(|source| source.starts_with(&store) || store.starts_with(source))
                {
                    return Err(refuse());
                }
            }
        }
    }
    if !verified {
        return Err(refuse());
    }
    Ok(())
}

/// Validate each Compose input independently. An overlay can introduce a
/// build context of its own, and additional contexts are build inputs too.
pub fn validate_secret_build_contexts(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    files: &[PathBuf],
    working_dir: Option<&Path>,
) -> Result<(), ContainerPolicyError> {
    let Some(project_dir) = working_dir.or_else(|| files.first().and_then(|file| file.parent()))
    else {
        return Ok(());
    };
    let base = canonical(&repo_root.join(project_dir))?;
    let store = canonical(&runtime_secret_store()?)?;
    let legacy = repo_root.join(".effigy/runtime/secrets");
    let legacy = match std::fs::read_dir(&legacy) {
        Ok(mut entries) => entries
            .next()
            .transpose()
            .map_err(|error| ContainerPolicyError::Read {
                path: legacy.clone(),
                error,
            })?
            .map(|_| canonical(&legacy))
            .transpose()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(ContainerPolicyError::Read {
                path: legacy,
                error,
            })
        }
    };
    for file in files {
        let text = match std::fs::read_to_string(working_dir.unwrap_or(repo_root).join(file))
            .map_err(|error| ContainerPolicyError::Read {
                path: file.clone(),
                error,
            })
            .or_else(|error| {
                if policy.render.is_some() {
                    policy.read_compose(file)
                } else {
                    Err(error)
                }
            }) {
            Ok(text) => text,
            // A missing input cannot contribute a build. Compose reports
            // missing external inputs itself.
            Err(ContainerPolicyError::Read { error, .. })
                if error.kind() == std::io::ErrorKind::NotFound && policy.render.is_none() =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut document: Value = serde_yaml::from_str(&text).map_err(|_| {
            ContainerPolicyError::TaskInvocation("cannot inspect Compose build contexts".into())
        })?;
        let unproven = || {
            ContainerPolicyError::TaskInvocation(
                "cannot prove Compose build inputs exclude Effigy runtime secrets; use literal build contexts and inlined services".into(),
            )
        };
        document.apply_merge().map_err(|_| unproven())?;
        if document.get("include").is_some() {
            return Err(unproven());
        }
        let Some(services) = document.get("services").and_then(Value::as_mapping) else {
            continue;
        };
        for service in services.values() {
            if service.get("extends").is_some() {
                return Err(unproven());
            }
            let Some(build) = service.get("build").filter(|value| !value.is_null()) else {
                continue;
            };
            let context = if let Some(context) = build.as_str() {
                context
            } else if build.is_mapping() {
                build
                    .get("context")
                    .map_or(Some("."), Value::as_str)
                    .ok_or_else(unproven)?
            } else {
                return Err(unproven());
            };
            let check = |context: &str| {
                if context.contains(['$', '~']) {
                    return Err(unproven());
                }
                if context.starts_with("service:")
                    || context.starts_with("docker-image://")
                    || context.starts_with("https://")
                    || context.starts_with("http://")
                    || context.starts_with("git://")
                {
                    return Ok(());
                }
                if context.contains("://") {
                    return Err(unproven());
                }
                let context = canonical(&base.join(context))?;
                let overlaps =
                    |root: &Path| root.starts_with(&context) || context.starts_with(root);
                if overlaps(&store) || legacy.as_deref().is_some_and(overlaps) {
                    return Err(ContainerPolicyError::TaskInvocation(
                        "Compose build context overlaps Effigy runtime secret storage; narrow the build context or retire the checkout's legacy runtime files with effigy container down".into(),
                    ));
                }
                Ok(())
            };
            check(context)?;
            if let Some(dockerfile) = build.get("dockerfile") {
                let dockerfile = dockerfile.as_str().ok_or_else(unproven)?;
                let path = Path::new(context).join(dockerfile);
                check(path.to_str().ok_or_else(unproven)?)?;
            }
            match build.get("additional_contexts") {
                None | Some(Value::Null) => {}
                Some(Value::Mapping(entries)) => {
                    for context in entries.values() {
                        check(context.as_str().ok_or_else(unproven)?)?;
                    }
                }
                Some(Value::Sequence(entries)) => {
                    for entry in entries {
                        let (_, context) = entry
                            .as_str()
                            .and_then(|entry| entry.split_once('='))
                            .ok_or_else(unproven)?;
                        check(context)?;
                    }
                }
                Some(_) => return Err(unproven()),
            }
        }
    }
    Ok(())
}
