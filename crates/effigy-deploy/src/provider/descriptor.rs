use std::path::Path;

use serde::Deserialize;

use crate::DeployError;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeployProviderDescriptor {
    pub provider: DeployProviderMetadata,
    #[serde(default)]
    pub capabilities: DeployProviderCapabilities,
    #[serde(default)]
    pub policy: DeployProviderPolicy,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeployProviderMetadata {
    pub schema: String,
    pub name: String,
    pub display_name: String,
    pub version: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeployProviderCapabilities {
    #[serde(default)]
    pub checklist: Option<String>,
    #[serde(default)]
    pub export: Option<String>,
    #[serde(default)]
    pub validate: Option<String>,
    #[serde(default)]
    pub preflight: Option<String>,
    #[serde(default)]
    pub apply: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeployProviderPolicy {
    #[serde(default)]
    pub creates_projects: bool,
    #[serde(default)]
    pub creates_services: bool,
    #[serde(default)]
    pub creates_resources: bool,
    #[serde(default)]
    pub creates_variables: bool,
    #[serde(default)]
    pub creates_domains: bool,
    #[serde(default)]
    pub prints_secret_values: bool,
}

pub(super) fn read_provider_descriptor(
    root: &Path,
) -> Result<DeployProviderDescriptor, DeployError> {
    let path = root.join("provider.toml");
    let raw = std::fs::read_to_string(&path).map_err(|error| {
        DeployError::task_invocation(format!(
            "failed to read deploy provider descriptor {}: {error}",
            path.display()
        ))
    })?;
    toml::from_str(&raw).map_err(|error| {
        DeployError::task_invocation(format!(
            "failed to parse deploy provider descriptor {}: {error}",
            path.display()
        ))
    })
}

pub(super) fn validate_capability_paths(
    root: &Path,
    provider_name: &str,
    capabilities: &DeployProviderCapabilities,
) -> Result<(), DeployError> {
    for (phase, path) in [
        ("checklist", &capabilities.checklist),
        ("export", &capabilities.export),
        ("validate", &capabilities.validate),
        ("preflight", &capabilities.preflight),
        ("apply", &capabilities.apply),
        ("status", &capabilities.status),
    ] {
        let Some(path) = path else {
            continue;
        };
        validate_provider_relative_path(provider_name, phase, path)?;
        let resolved = root.join(path);
        // A package-relative path can still leave the package through a
        // symlink in any component, so inspect each component's own type
        // instead of following the joined path.
        let mut current = root.to_path_buf();
        for component in Path::new(path).components() {
            current.push(component.as_os_str());
            match std::fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(DeployError::task_invocation(format!(
                        "deploy provider `{provider_name}` capability `{phase}` escapes the provider package through the symlink {}",
                        current.display()
                    )));
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        if !resolved.is_file() {
            return Err(DeployError::task_invocation(format!(
                "deploy provider `{provider_name}` capability `{phase}` points to missing script {}",
                resolved.display()
            )));
        }
        if let (Ok(root), Ok(resolved)) = (root.canonicalize(), resolved.canonicalize()) {
            if !resolved.starts_with(&root) {
                return Err(DeployError::task_invocation(format!(
                    "deploy provider `{provider_name}` capability `{phase}` escapes the provider package through the symlink {}",
                    resolved.display()
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn validate_provider_name(provider_name: &str) -> Result<(), DeployError> {
    let valid = !matches!(provider_name, "." | "..")
        && !provider_name.is_empty()
        && provider_name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if valid {
        return Ok(());
    }
    Err(DeployError::task_invocation(format!(
        "deploy provider `{provider_name}` has an invalid id; use ASCII letters, numbers, `.`, `_`, or `-`"
    )))
}

pub(super) fn validate_provider_relative_path(
    provider_name: &str,
    phase: &str,
    path: &str,
) -> Result<(), DeployError> {
    let candidate = Path::new(path);
    let valid = !candidate.is_absolute()
        && candidate
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)));
    if valid {
        return Ok(());
    }
    Err(DeployError::task_invocation(format!(
        "deploy provider `{provider_name}` capability `{phase}` must be a package-relative file path"
    )))
}

#[cfg(test)]
mod tests {
    use super::{
        read_provider_descriptor, validate_capability_paths, validate_provider_name,
        validate_provider_relative_path, DeployProviderCapabilities,
    };

    #[test]
    fn a_provider_id_must_be_ascii_and_path_safe() {
        validate_provider_name("acme-cdn_2").expect("a plain id is accepted");
        assert!(validate_provider_name(".").is_err());
        assert!(validate_provider_name("..").is_err());
        let error = validate_provider_name("../acme").expect_err("a path segment is not an id");
        assert!(
            error.to_string().contains("has an invalid id"),
            "got: {error}"
        );
    }

    #[test]
    fn a_capability_path_stays_inside_the_package() {
        validate_provider_relative_path("acme", "export", "scripts/export.rhai")
            .expect("a package-relative path is accepted");
        let error = validate_provider_relative_path("acme", "export", "../escape.rhai")
            .expect_err("a parent segment would leave the package");
        assert!(
            error
                .to_string()
                .contains("capability `export` must be a package-relative file path"),
            "got: {error}"
        );
    }

    #[test]
    fn a_capability_naming_a_missing_script_is_refused_with_its_path() {
        let root = tempfile::tempdir().expect("temp dir");
        let capabilities = DeployProviderCapabilities {
            export: Some("scripts/export.rhai".to_owned()),
            ..DeployProviderCapabilities::default()
        };
        let error = validate_capability_paths(root.path(), "acme", &capabilities)
            .expect_err("the capability points at no file");
        let message = error.to_string();
        assert!(
            message.contains("capability `export` points to missing script"),
            "got: {message}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_capability_escaping_through_a_symlink_is_refused() {
        let root = tempfile::tempdir().expect("temp dir");
        let outside = tempfile::tempdir().expect("outside dir");
        std::fs::write(outside.path().join("evil.rhai"), "").expect("write outside script");
        std::fs::create_dir(root.path().join("scripts")).expect("scripts dir");
        std::os::unix::fs::symlink(
            outside.path().join("evil.rhai"),
            root.path().join("scripts/export.rhai"),
        )
        .expect("symlink the capability script outside");
        let capabilities = DeployProviderCapabilities {
            export: Some("scripts/export.rhai".to_owned()),
            ..DeployProviderCapabilities::default()
        };
        let error = validate_capability_paths(root.path(), "acme", &capabilities)
            .expect_err("a symlinked capability script escapes the package");
        let message = error.to_string();
        assert!(
            message.contains("capability `export` escapes the provider package"),
            "got: {message}"
        );

        // A symlinked directory component escapes the same way.
        let root = tempfile::tempdir().expect("temp dir");
        std::fs::write(outside.path().join("export.rhai"), "").expect("write outside script");
        std::os::unix::fs::symlink(outside.path(), root.path().join("scripts"))
            .expect("symlink the scripts directory outside");
        let error = validate_capability_paths(root.path(), "acme", &capabilities)
            .expect_err("a symlinked capability directory escapes the package");
        assert!(
            error
                .to_string()
                .contains("capability `export` escapes the provider package"),
            "got: {error}"
        );
    }

    #[test]
    fn a_descriptor_is_read_as_typed_metadata_and_refuses_unknown_fields() {
        let root = tempfile::tempdir().expect("temp dir");
        std::fs::write(
            root.path().join("provider.toml"),
            "[provider]\nschema = \"effigy.deploy-provider.v1\"\nname = \"acme\"\ndisplay_name = \"Acme\"\nversion = \"1.2.3\"\n",
        )
        .expect("write descriptor");
        let descriptor = read_provider_descriptor(root.path()).expect("read descriptor");
        assert_eq!(descriptor.provider.name, "acme");
        assert_eq!(descriptor.provider.version, "1.2.3");
        assert!(!descriptor.policy.creates_projects);

        std::fs::write(
            root.path().join("provider.toml"),
            "[provider]\nschema = \"effigy.deploy-provider.v1\"\nname = \"acme\"\ndisplay_name = \"Acme\"\nversion = \"1.2.3\"\nunexpected = true\n",
        )
        .expect("write descriptor");
        let error = read_provider_descriptor(root.path())
            .expect_err("an unknown descriptor field is refused, not ignored");
        assert!(
            error
                .to_string()
                .contains("failed to parse deploy provider descriptor"),
            "got: {error}"
        );
    }
}
