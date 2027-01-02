use std::path::{Path, PathBuf};

use semver::Version;

use crate::ManifestError;

#[derive(Debug, Default, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "ManifestCompositionSection")]
pub(crate) struct ManifestSectionConfig {
    /// Ordered partial-manifest fragments resolved relative to the including file.
    #[serde(default)]
    pub(crate) include: Vec<ManifestIncludeEntry>,
    /// Files applied over the composed manifest.
    #[serde(default)]
    pub(crate) extend: Vec<String>,
    /// Optional binary floor for this manifest fragment and anything that includes it.
    #[serde(default)]
    pub(crate) minimum_effigy_version: Option<String>,
    /// Newest Effigy version the bundle declares support for.
    #[serde(default)]
    pub(crate) maximum_effigy_version: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub(crate) enum ManifestIncludeEntry {
    Path(String),
    Detailed(ManifestIncludeDirective),
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestIncludeDirective {
    /// Path to a partial manifest fragment, relative to the including file.
    pub(crate) path: String,
}

pub(crate) fn validate_minimum_effigy_version(
    manifest_path: &Path,
    requested: Option<&str>,
) -> Result<(), ManifestError> {
    let active_version = effigy_core::build_info::active_version();
    validate_minimum_effigy_version_for(manifest_path, requested, &active_version)
}

pub(crate) fn validate_minimum_effigy_version_for(
    manifest_path: &Path,
    requested: Option<&str>,
    active_version: &str,
) -> Result<(), ManifestError> {
    let Some(requested) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let requested_version = Version::parse(requested).map_err(|error| ManifestError::Compose {
        path: manifest_path.to_path_buf(),
        detail: format!(
            "`[manifest].minimum_effigy_version` must be a valid semver version: {error}"
        ),
    })?;
    if !active_version_satisfies_minimum_effigy_version(active_version, &requested_version)
        .map_err(|detail| ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail,
        })?
    {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!(
                "manifest requires Effigy >= {requested_version}, but this binary is {}",
                active_version
            ),
        });
    }
    Ok(())
}

pub(crate) fn active_version_satisfies_minimum_effigy_version(
    active_version: &str,
    requested_version: &Version,
) -> Result<bool, String> {
    let normalized = active_version.trim().trim_start_matches('v');
    let current_version = Version::parse(normalized)
        .map_err(|error| format!("current Effigy version is invalid: {error}"))?;
    // Ignore pre-release identifiers and local `+local.<sha>` build metadata per
    // SemVer when comparing against `[manifest].minimum_effigy_version`.
    let core = Version::new(
        current_version.major,
        current_version.minor,
        current_version.patch,
    );
    Ok(core >= *requested_version)
}

pub(crate) fn resolve_include_path(parent: &Path, path: &str) -> PathBuf {
    if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        parent.join(path)
    }
}
