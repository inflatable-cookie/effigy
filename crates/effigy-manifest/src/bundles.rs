use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use toml::Value;

use crate::ingress::{record_value_sources, ManifestInput};
use crate::manifest_section::ManifestSectionConfig;
use crate::ManifestError;
use crate::TASK_MANIFEST_FILE;

mod compatibility;
mod source;

pub use compatibility::CompatibilityMismatchKind;
pub use source::{
    bundle_update_notes, catalog_source_roots, hold_selected_sources, inspect_bundle_source,
    prepare_bundle_sources, prepare_missing_bundle_sources, resolve_catalog_source,
    sync_bundle_source, BundleSourceInspectReport, BundleSyncReport, CatalogSourceRoots,
    SourceCompatibilityFallback, SourceHold, SourcePreparation, SourceProgress,
    SourceProgressEvent, SourceSettlement,
};
use source::{resolve_bundle_selection, resolve_materialized_bundle_source, ResolvedBundleSource};

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BundleSpec {
    pub name: String,
    pub description: String,
    pub inputs: Vec<BundleInputSpec>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BundleInputSpec {
    pub name: String,
    pub value_type: BundleInputType,
    pub required: bool,
    pub description: String,
    pub default: Option<Value>,
    pub example: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BundleInputType {
    String,
    Integer,
    Bool,
    List,
}

/// Which layer supplied one resolved bundle input value, lowest precedence
/// first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BundleInputSource {
    /// The `default` the bundle declares for the input in `bundle.toml`.
    Default,
    /// `[bundle.<name>].inputs` in the machine-local `~/.effigy/config.toml`.
    UserConfig,
    /// The project's own `[bundle]` key, including an `effigy.local.toml`
    /// overlay value.
    Manifest,
}

/// One declared bundle input with the value the render used and where that
/// value came from.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BundleInputResolution {
    pub name: String,
    pub value: Value,
    pub source: BundleInputSource,
}

/// Git selection and commit used for the bundle actually loaded. A null ref
/// denotes the default floating ref; a null revision means it was unavailable.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct BundleGitProvenance {
    pub requested_ref: Option<String>,
    pub selected_ref: Option<String>,
    pub revision: Option<String>,
}

/// What resolving a project's `[bundle]` produced beyond the rendered
/// defaults: the active bundle's local root, its declared name and one entry
/// per resolved input.
#[derive(Debug, Default)]
pub(crate) struct BundleDefaults {
    pub root: Option<PathBuf>,
    pub name: Option<String>,
    pub inputs: Vec<BundleInputResolution>,
    pub git_provenance: Option<BundleGitProvenance>,
}

/// What `resolve_local_bundle_defaults` read back for one bundle directory.
struct LocalBundleDefaults {
    defaults: Value,
    source_path: PathBuf,
    name: String,
    inputs: Vec<BundleInputResolution>,
}

// The remote-source variants are introduced here so later git/OCI batches can
// widen the same source seam without another model break.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BundleSourceType {
    Path,
    Git,
    Oci,
}

pub(crate) fn apply_bundle_defaults(
    manifest_path: &Path,
    input: &mut ManifestInput,
    materialized: Option<&Path>,
) -> Result<BundleDefaults, ManifestError> {
    apply_bundle_defaults_for_version(manifest_path, input, materialized, None)
}

pub(crate) fn apply_bundle_defaults_for_version(
    manifest_path: &Path,
    input: &mut ManifestInput,
    materialized: Option<&Path>,
    active_version: Option<&str>,
) -> Result<BundleDefaults, ManifestError> {
    let Some(bundle): Option<crate::config_sections::ManifestBundleConfig> = input
        .value
        .as_table()
        .and_then(|table| table.get("bundle"))
        .cloned()
        .map(|value| {
            value.try_into().map_err(|error| ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!("invalid `[bundle]` section: {error}"),
            })
        })
        .transpose()?
    else {
        return Ok(BundleDefaults::default());
    };

    let selection = resolve_bundle_selection(manifest_path, &bundle)?;
    let normalized_inputs = bundle.inputs.clone();
    let resolved_source = match materialized {
        Some(root) => ResolvedBundleSource {
            source_type: selection.kind(),
            local_path: root.into(),
            source_path: selection.label(),
            version_hint: None,
            stale: false,
            fallback: None,
            git_provenance: None,
        },
        None => resolve_materialized_bundle_source(manifest_path, &selection)?,
    };
    let effective_version = active_version
        .map(str::to_owned)
        .unwrap_or_else(effigy_core::build_info::active_version);
    let resolved_defaults = resolve_local_bundle_defaults(
        manifest_path,
        &resolved_source.local_path,
        &normalized_inputs,
        &resolved_source,
        &effective_version,
    )?;
    let LocalBundleDefaults {
        mut defaults,
        source_path,
        name: bundle_name,
        inputs: resolved_inputs,
    } = resolved_defaults;
    let bundle_extend_paths =
        take_bundle_extend_paths(manifest_path, &mut defaults, &effective_version)?;
    let current = &mut input.value;
    let defaults = ManifestInput::new(defaults, Some(&source_path));
    let existing_extend_paths =
        combined_bundle_extend_paths(&input.extend_paths, &bundle_extend_paths);
    let existing_bundle_values = existing_extend_paths
        .iter()
        .map(|path| {
            let trimmed = path.trim().to_owned();
            (
                trimmed.clone(),
                lookup_value_at_path(current, &trimmed).is_some(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    merge_missing_values(current, &defaults.value);
    apply_bundle_extend_paths(
        manifest_path,
        current,
        &defaults.value,
        &existing_extend_paths,
        &existing_bundle_values,
    )?;
    record_value_sources("", current, &source_path, &mut input.source_map);
    input.retired_config.merge(defaults.retired_config);
    Ok(BundleDefaults {
        root: Some(resolved_source.local_path),
        name: Some(bundle_name),
        inputs: resolved_inputs,
        git_provenance: resolved_source.git_provenance,
    })
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LocalBundleDescriptor {
    bundle: LocalBundleMetadata,
    #[serde(default)]
    inputs: Vec<LocalBundleInputDescriptor>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LocalBundleMetadata {
    name: String,
    #[serde(default, rename = "description")]
    _description: String,
    #[serde(default = "default_local_bundle_defaults_file")]
    defaults: String,
    #[serde(default)]
    minimum_effigy_version: Option<String>,
    #[serde(default)]
    maximum_effigy_version: Option<String>,
}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LocalBundleInputDescriptor {
    name: String,
    #[serde(rename = "type")]
    value_type: BundleInputType,
    #[serde(default)]
    required: bool,
    #[serde(default, rename = "description")]
    _description: String,
    #[serde(default)]
    default: Option<Value>,
    #[serde(default)]
    example: Option<Value>,
}

fn default_local_bundle_defaults_file() -> String {
    TASK_MANIFEST_FILE.to_owned()
}

pub(super) fn parse_bundle_descriptor_source(
    path: &Path,
    source: &str,
) -> Result<LocalBundleDescriptor, ManifestError> {
    toml::from_str::<LocalBundleDescriptor>(source).map_err(|error| ManifestError::Parse {
        path: path.to_path_buf(),
        error,
    })
}

fn resolve_local_bundle_defaults(
    manifest_path: &Path,
    bundle_dir: &Path,
    inputs: &BTreeMap<String, Value>,
    source: &ResolvedBundleSource,
    active_version: &str,
) -> Result<LocalBundleDefaults, ManifestError> {
    if !bundle_dir.is_dir() {
        let source_type = match source.source_type {
            BundleSourceType::Path => "path",
            BundleSourceType::Git => "git",
            BundleSourceType::Oci => "oci",
        };
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!(
                "`[bundle].base` source type = \"{source_type}\" must resolve to a directory, got {}",
                bundle_dir.display()
            ),
        });
    }

    if let Err(err) =
        compatibility::check_bundle_dir_compatibility(bundle_dir, manifest_path, active_version)
    {
        return Err(match err {
            compatibility::CompatibilityCheckError::Invalid(manifest_error) => manifest_error,
            compatibility::CompatibilityCheckError::Incompatible(mismatch) => {
                ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "bundle requires Effigy {}, but this binary is {}; {}",
                        mismatch.required,
                        mismatch.running,
                        mismatch.guidance_for_load()
                    ),
                }
            }
        });
    }

    let descriptor_path = bundle_dir.join("bundle.toml");
    let descriptor_source =
        std::fs::read_to_string(&descriptor_path).map_err(|error| ManifestError::Read {
            path: descriptor_path.clone(),
            error,
        })?;
    let descriptor = parse_bundle_descriptor_source(&descriptor_path, &descriptor_source)?;
    validate_local_bundle_descriptor(manifest_path, &descriptor)?;
    let resolved = resolve_local_bundle_inputs(manifest_path, &descriptor, inputs, source)?;

    let defaults_path =
        bundle_defaults_path(bundle_dir, manifest_path, &descriptor.bundle.defaults)?;
    let defaults_template =
        std::fs::read_to_string(&defaults_path).map_err(|error| ManifestError::Read {
            path: defaults_path.clone(),
            error,
        })?;
    let rendered = render_bundle_template_with_inputs(
        manifest_path,
        &descriptor.bundle.name,
        bundle_dir,
        &defaults_template,
        &resolved.values,
    )?;
    let defaults = toml::from_str::<Value>(&rendered).map_err(|error| ManifestError::Parse {
        path: defaults_path.clone(),
        error,
    })?;
    crate::config_sections::reject_retired_container_secret_scope(&defaults_path, &defaults)?;
    reject_retired_bundle_vault_keys(
        manifest_path,
        &defaults_path,
        &descriptor.bundle.name,
        &rendered,
        &defaults,
    )?;
    Ok(LocalBundleDefaults {
        defaults,
        source_path: defaults_path,
        name: descriptor.bundle.name.trim().to_owned(),
        inputs: resolved.inputs,
    })
}

/// A retired `[secrets.vault]` key in a bundle's exported defaults.
///
/// A bundle export is not the operator's manifest: a pinned or cached bundle
/// carries the key until it is refreshed, so the remedy is `effigy bundle
/// sync`, not the consumer-manifest "delete this line". Say so, and name the
/// export file and line instead of leaving a bare TOML parse error behind.
fn reject_retired_bundle_vault_keys(
    manifest_path: &Path,
    defaults_path: &Path,
    bundle_name: &str,
    source: &str,
    defaults: &Value,
) -> Result<(), ManifestError> {
    let Some(key) = crate::config_sections::retired_vault_policy_key(defaults) else {
        return Ok(());
    };
    let location = match crate::config_sections::retired_vault_policy_line(source) {
        Some(line) => format!("{}:{line}", defaults_path.display()),
        None => defaults_path.display().to_string(),
    };
    Err(ManifestError::Compose {
        path: manifest_path.to_path_buf(),
        detail: crate::retired_notice::format_error_detail(
            &format!(
                "The pinned copy of `{bundle_name}` still uses a removed `[secrets.vault]` key"
            ),
            Some(&format!(
                "It declares `[secrets.vault] {key}`, which was removed in v0.15 and only \
                 restated the passphrase default."
            )),
            Some(
                "Run `effigy bundle sync` to refresh to a bundle that no longer declares the \
                 key. If you own this bundle, delete the line from its export instead.",
            ),
            &[
                ("manifest", &manifest_path.display().to_string()),
                ("bundle", bundle_name),
                ("export", &location),
            ],
        ),
    })
}

fn bundle_defaults_path(
    bundle_dir: &Path,
    manifest_path: &Path,
    defaults: &str,
) -> Result<PathBuf, ManifestError> {
    let relative = Path::new(defaults);
    let invalid = relative.as_os_str().is_empty()
        || relative.components().any(|part| {
            !matches!(
                part,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        });
    let path = bundle_dir.join(relative);
    let escapes = match (bundle_dir.canonicalize(), path.canonicalize()) {
        (Ok(root), Ok(target)) => !target.starts_with(root),
        _ => false,
    };
    if invalid || escapes {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!("`bundle.defaults` must stay within the bundle directory: {defaults}"),
        });
    }
    Ok(path)
}

fn validate_local_bundle_descriptor(
    manifest_path: &Path,
    descriptor: &LocalBundleDescriptor,
) -> Result<(), ManifestError> {
    let name = descriptor.bundle.name.trim();
    if name.is_empty() {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: "local bundle `bundle.name` must not be empty".to_owned(),
        });
    }
    if descriptor.bundle.defaults.trim().is_empty() {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!("local bundle `{name}` `bundle.defaults` must not be empty"),
        });
    }
    if Path::new(&descriptor.bundle.defaults)
        .components()
        .any(|part| {
            !matches!(
                part,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
    {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: "`bundle.defaults` must stay within the bundle directory".to_owned(),
        });
    }
    compatibility::BundleCompatibility::parse_bounds(
        manifest_path,
        descriptor.bundle.minimum_effigy_version.as_deref(),
        descriptor.bundle.maximum_effigy_version.as_deref(),
        "bundle",
    )?;

    let mut seen = std::collections::BTreeSet::new();
    for input in &descriptor.inputs {
        let input_name = input.name.trim();
        if input_name.is_empty() {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!("local bundle `{name}` has an empty input name"),
            });
        }
        if matches!(input_name, "base" | "name" | "base_path") {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "local bundle `{name}` input `{input_name}` collides with a reserved `[bundle]` selector key"
                ),
            });
        }
        if seen.iter().any(|other: &String| {
            input_name
                .strip_prefix(other.as_str())
                .is_some_and(|suffix| suffix.starts_with('.'))
                || other
                    .strip_prefix(input_name)
                    .is_some_and(|suffix| suffix.starts_with('.'))
        }) {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "local bundle `{name}` input `{input_name}` collides with another input path"
                ),
            });
        }
        if !seen.insert(input_name.to_owned()) {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "local bundle `{name}` declares input `{input_name}` more than once"
                ),
            });
        }
        if let Some(default) = &input.default {
            validate_bundle_input_type(manifest_path, name, input_name, input.value_type, default)?;
        }
        if let Some(example) = &input.example {
            validate_bundle_input_type(manifest_path, name, input_name, input.value_type, example)?;
        }
    }
    Ok(())
}

/// What one project's `[bundle]` resolved to: the render inputs plus one
/// provenance entry per declared input that has a value.
struct ResolvedBundleInputs {
    values: BTreeMap<String, Value>,
    inputs: Vec<BundleInputResolution>,
}

/// Resolve one bundle's inputs from three layers, lowest precedence first:
/// the bundle's declared `default`, the machine-local
/// `[bundle.<name>].inputs` block in `~/.effigy/config.toml`, and the project's
/// own `[bundle]` keys (`effigy.local.toml` is already composed into those).
///
/// A project value always wins. A user-global value that names an input the
/// bundle does not declare, or that has the wrong declared type, is reported
/// as an actionable warning naming the file, the bundle and the input, and is
/// then ignored: the file is shared by every project on the machine, so a
/// stale or mistyped block must not stop unrelated checkouts from loading the
/// way a malformed project manifest does.
fn resolve_local_bundle_inputs(
    manifest_path: &Path,
    descriptor: &LocalBundleDescriptor,
    provided: &BTreeMap<String, Value>,
    source: &ResolvedBundleSource,
) -> Result<ResolvedBundleInputs, ManifestError> {
    let bundle_name = descriptor.bundle.name.trim();
    let declared = descriptor
        .inputs
        .iter()
        .map(|input| (input.name.trim(), input))
        .collect::<BTreeMap<_, _>>();
    for key in bundle_input_paths(provided) {
        if !declared.contains_key(key.as_str()) {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!("local bundle `{bundle_name}` does not declare input `{key}`"),
            });
        }
    }

    let user_inputs = user_bundle_inputs(manifest_path, descriptor, source);
    let mut resolved = BTreeMap::new();
    let mut inputs = Vec::new();
    for input in &descriptor.inputs {
        let key = input.name.trim();
        let (value, source) = if let Some(value) = bundle_input_value(provided, key) {
            (Some(value.clone()), BundleInputSource::Manifest)
        } else if let Some(value) = bundle_input_value(&user_inputs, key) {
            (Some(value.clone()), BundleInputSource::UserConfig)
        } else {
            (input.default.clone(), BundleInputSource::Default)
        };
        match value {
            Some(value) => {
                validate_bundle_input_type(
                    manifest_path,
                    bundle_name,
                    key,
                    input.value_type,
                    &value,
                )?;
                insert_bundle_input_value(&mut resolved, key, value.clone());
                inputs.push(BundleInputResolution {
                    name: key.to_owned(),
                    value,
                    source,
                });
            }
            None if input.required => {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!("local bundle `{bundle_name}` requires input `{key}`"),
                });
            }
            None => {
                if input.value_type == BundleInputType::String {
                    let value = Value::String(String::new());
                    insert_bundle_input_value(&mut resolved, key, value.clone());
                    inputs.push(BundleInputResolution {
                        name: key.to_owned(),
                        value,
                        source,
                    });
                }
            }
        }
    }
    normalize_database_bundle_inputs(manifest_path, bundle_name, &mut resolved)?;
    Ok(ResolvedBundleInputs {
        values: resolved,
        inputs,
    })
}

/// The machine-local input values for the active bundle, validated against the
/// bundle's own `[[inputs]]`.
///
/// The block is matched on the bundle's declared name, the same identity
/// `library_mounts` uses, so it applies to path, git and OCI bases alike. A
/// block naming a bundle this project does not use is never read. Every
/// rejected entry produces one warning and leaves that input to the layer
/// below it.
///
/// `stale` says the read selected the pinned snapshot while the declaration
/// already moved on. That snapshot is not the effective bundle: the Prepare
/// path replaces it and validates the result against the refreshed inputs, so
/// a warning here would judge the operator's file against the pin Tom is about
/// to lose (papercut 1f529edc). Withholding it keeps the one accurate warning,
/// which `validate_source_snapshot` emits from the refreshed descriptor.
fn user_bundle_inputs(
    manifest_path: &Path,
    descriptor: &LocalBundleDescriptor,
    source: &ResolvedBundleSource,
) -> BTreeMap<String, Value> {
    let bundle_name = descriptor.bundle.name.trim();
    let manifest_display = manifest_path.display().to_string();
    let config_path = crate::user_config::user_config_path()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "~/.effigy/config.toml".to_owned());
    let config = match crate::user_config::load_user_config() {
        Ok(config) => config,
        Err(error) => {
            crate::retired_notice::warn(crate::retired_notice::format_warning(
                &format!("Ignoring machine-local bundle inputs from {config_path}"),
                Some(
                    "Could not read your global Effigy config, so project and bundle defaults \
                     will be used instead.",
                ),
                Some(&format!("Fix the syntax error in {config_path}.")),
                &[
                    ("manifest", &manifest_display),
                    ("bundle", bundle_name),
                    ("config", &config_path),
                    ("cause", &error.to_string()),
                ],
            ));
            return BTreeMap::new();
        }
    };
    let Some(entries) = config.bundle_inputs_for(bundle_name) else {
        return BTreeMap::new();
    };

    let declared = descriptor
        .inputs
        .iter()
        .map(|input| (input.name.trim(), input))
        .collect::<BTreeMap<_, _>>();

    let mut accepted = BTreeMap::new();
    for (key, value) in bundle_input_entries(entries) {
        let Some(input) = declared.get(key.as_str()) else {
            if !source.stale {
                let declared_names = declared.keys().copied().collect::<Vec<_>>().join(", ");
                let declared_names = if declared_names.is_empty() {
                    "none"
                } else {
                    &declared_names
                };
                let pinned = !matches!(source.source_type, BundleSourceType::Path);
                let explanation = if pinned {
                    format!("The pinned copy of `{bundle_name}` does not declare `{key}`.")
                } else {
                    format!("Bundle `{bundle_name}` does not declare `{key}`.")
                };
                let bundle = match source.source_type {
                    BundleSourceType::Git | BundleSourceType::Oci => match &source.version_hint {
                        Some(version) => {
                            format!("{bundle_name} ({})", format_bundle_version(version))
                        }
                        None => bundle_name.to_owned(),
                    },
                    BundleSourceType::Path => bundle_name.to_owned(),
                };
                let setting = format!("[bundle.{bundle_name}].inputs.{key}");
                let next =
                    match source.source_type {
                        BundleSourceType::Git | BundleSourceType::Oci => format!(
                        "Run `effigy bundle sync` in {} if the bundle recently added `{key}`, or \
                         remove `{setting}` from {config_path}.",
                        manifest_path.parent().unwrap_or_else(|| Path::new(".")).display()
                    ),
                        BundleSourceType::Path => {
                            format!("Remove or fix `{setting}` in {config_path}.")
                        }
                    };
                crate::retired_notice::warn(crate::retired_notice::format_warning(
                    &format!("Ignoring `{key}` from your global config for `{bundle_name}`"),
                    Some(&explanation),
                    Some(&next),
                    &[
                        ("manifest", &manifest_display),
                        ("bundle", &bundle),
                        ("config", &config_path),
                        ("declared", declared_names),
                    ],
                ));
            }
            continue;
        };
        if !bundle_input_type_matches(input.value_type, &value) {
            if !source.stale {
                let expected = bundle_input_type_name(input.value_type);
                crate::retired_notice::warn(crate::retired_notice::format_warning(
                    &format!("Ignoring `{key}` from your global config for `{bundle_name}`"),
                    Some(&format!(
                        "Expected {expected}, but `{config_path}` sets `{key}` to `{}`. Using the \
                         project or bundle default instead.",
                        render_bundle_input_value(&value),
                    )),
                    Some(&format!(
                        "Update `[bundle.{bundle_name}].inputs.{key}` in {config_path} to {expected}."
                    )),
                    &[
                        ("manifest", &manifest_display),
                        ("bundle", bundle_name),
                        ("config", &config_path),
                    ],
                ));
            }
            continue;
        }
        insert_bundle_input_value(&mut accepted, &key, value);
    }
    accepted
}

/// Keep content identifiers readable in diagnostics while leaving tags and
/// other source version labels untouched.
fn format_bundle_version(version: &str) -> String {
    if let Some(digest) = version.strip_prefix("sha256:") {
        if digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return format!("sha256:{}…", &digest[..8]);
        }
    }
    if version.len() == 40 && version.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return format!("{}…", &version[..8]);
    }
    version.to_owned()
}

/// Flatten a bundle's input table to leaf dotted paths, so a hand-written
/// nested table and a dotted key mean the same input.
fn bundle_input_entries(entries: &BTreeMap<String, Value>) -> Vec<(String, Value)> {
    let mut leaves = Vec::new();
    for (key, value) in entries {
        collect_bundle_input_entries(key, value, &mut leaves);
    }
    leaves
}

fn collect_bundle_input_entries(prefix: &str, value: &Value, out: &mut Vec<(String, Value)>) {
    match value {
        Value::Table(table) => {
            for (key, child) in table {
                let child_prefix = if prefix.is_empty() {
                    key.to_owned()
                } else {
                    format!("{prefix}.{key}")
                };
                collect_bundle_input_entries(&child_prefix, child, out);
            }
        }
        _ => out.push((prefix.to_owned(), value.clone())),
    }
}

/// One input value as a note reads it: strings bare, everything else in TOML
/// form.
fn render_bundle_input_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn normalize_database_bundle_inputs(
    manifest_path: &Path,
    bundle_name: &str,
    inputs: &mut BTreeMap<String, Value>,
) -> Result<(), ManifestError> {
    if inputs.contains_key("database") {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!(
                "bundle `{bundle_name}` input `database` has been removed; use `databases = [\"app\"]` instead"
            ),
        });
    }

    let Some(databases) =
        normalize_database_value(manifest_path, bundle_name, "databases", inputs)?
    else {
        return Ok(());
    };

    inputs.insert("databases".to_owned(), Value::Array(databases.clone()));
    let Some(primary) = databases.first().and_then(|value| value.as_str()) else {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!(
                "bundle `{bundle_name}` normalized `databases` but found no primary database entry"
            ),
        });
    };
    inputs.insert("database".to_owned(), Value::String(primary.to_owned()));
    Ok(())
}

fn normalize_database_value(
    manifest_path: &Path,
    bundle_name: &str,
    field_name: &str,
    inputs: &BTreeMap<String, Value>,
) -> Result<Option<Vec<Value>>, ManifestError> {
    match inputs.get("databases") {
        Some(Value::Array(values)) => {
            if values.is_empty() {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!("bundle `{bundle_name}` input `{field_name}` must contain at least one database name"),
                });
            }
            let mut normalized = Vec::with_capacity(values.len());
            for value in values {
                let Some(name) = value
                    .as_str()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                else {
                    return Err(ManifestError::Compose {
                        path: manifest_path.to_path_buf(),
                        detail: format!("bundle `{bundle_name}` input `{field_name}` must be a list of non-empty strings"),
                    });
                };
                normalized.push(Value::String(name.to_owned()));
            }
            Ok(Some(normalized))
        }
        Some(_) => Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!(
                "bundle `{bundle_name}` input `{field_name}` must be a list of non-empty strings"
            ),
        }),
        None => Ok(None),
    }
}

pub(super) fn render_bundle_template_with_inputs(
    manifest_path: &Path,
    bundle_name: &str,
    bundle_root: &Path,
    template: &str,
    inputs: &BTreeMap<String, Value>,
) -> Result<String, ManifestError> {
    let mut env = minijinja::Environment::new();
    env.add_function("bundle_host_label", render_bundle_host_label);
    env.add_function("bundle_host_path", render_bundle_host_path);
    env.add_function("bundle_workspace_subdir", render_bundle_workspace_subdir);
    env.add_function(
        "bundle_default_project_name",
        render_bundle_default_project_name,
    );
    env.add_function("bundle_validated_port", render_bundle_validated_port);
    env.add_function("route_domain", render_route_domain);
    env.add_template("bundle", template)
        .map_err(|error| ManifestError::Render {
            path: manifest_path.to_path_buf(),
            detail: format!("bundle `{bundle_name}` template parse error: {error}"),
        })?;
    let template = env
        .get_template("bundle")
        .map_err(|error| ManifestError::Render {
            path: manifest_path.to_path_buf(),
            detail: format!("bundle `{bundle_name}` template load error: {error}"),
        })?;
    let bundle_root = bundle_root.display().to_string();
    let manifest_root = manifest_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .display()
        .to_string();
    let context = LocalBundleTemplateContext {
        inputs,
        bundle: LocalBundleTemplateBundle {
            name: bundle_name,
            root: &bundle_root,
            manifest_root: &manifest_root,
        },
    };
    template
        .render(minijinja::value::Serde(context))
        .map_err(|error| ManifestError::Render {
            path: manifest_path.to_path_buf(),
            detail: format!("bundle `{bundle_name}` template render error: {error}"),
        })
}

#[derive(serde::Serialize)]
struct LocalBundleTemplateContext<'a> {
    inputs: &'a BTreeMap<String, Value>,
    bundle: LocalBundleTemplateBundle<'a>,
}

#[derive(serde::Serialize)]
pub(super) struct LocalBundleTemplateBundle<'a> {
    pub(super) name: &'a str,
    pub(super) root: &'a str,
    pub(super) manifest_root: &'a str,
}

fn derive_bundle_workspace_subdir_from_roots(
    manifest_root: &Path,
    shared_root: &Path,
) -> Result<String, String> {
    let manifest_root = manifest_root
        .canonicalize()
        .unwrap_or_else(|_| manifest_root.to_path_buf());
    let shared_root = shared_root
        .canonicalize()
        .unwrap_or_else(|_| shared_root.to_path_buf());
    let relative = manifest_root.strip_prefix(&shared_root).map_err(|_| {
        format!(
            "bundle workspace subdir derivation requires repo root {} to be under shared_root {}",
            manifest_root.display(),
            shared_root.display()
        )
    })?;
    if relative.as_os_str().is_empty() {
        return Err(
            "bundle workspace subdir derivation requires `workspace_subdir` when the repo root equals `shared_root`"
                .to_owned(),
        );
    }
    Ok(relative.display().to_string())
}

fn derive_host_label(host: &str) -> Result<String, String> {
    let trimmed = host.trim().trim_end_matches('.');
    let Some(first_label) = trimmed.split('.').next() else {
        return Err("bundle host label derivation requires a non-empty `host`".to_owned());
    };
    if first_label.is_empty() {
        return Err(format!(
            "bundle host label derivation requires a non-empty first label in `host = {host}`"
        ));
    }
    Ok(first_label.to_owned())
}

pub(super) fn resolve_bundle_host_path(manifest_path: &Path, path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        path
    } else {
        manifest_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path)
    }
}

fn render_route_domain(host: String, label: Option<String>, fallback: Option<String>) -> String {
    route_domain_with_fallback(&host, label.as_deref(), fallback.as_deref())
}

fn render_bundle_host_label(host: String) -> Result<String, minijinja::Error> {
    derive_host_label(&host)
        .map_err(|detail| minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, detail))
}

fn render_bundle_host_path(manifest_root: String, path: String) -> String {
    let resolved = resolve_bundle_host_path(
        Path::new(&manifest_root).join(TASK_MANIFEST_FILE).as_path(),
        &path,
    );
    resolved
        .canonicalize()
        .unwrap_or(resolved)
        .display()
        .to_string()
}

fn render_bundle_workspace_subdir(
    manifest_root: String,
    shared_root: String,
) -> Result<String, minijinja::Error> {
    let shared_root = resolve_bundle_host_path(
        Path::new(&manifest_root).join(TASK_MANIFEST_FILE).as_path(),
        &shared_root,
    );
    derive_bundle_workspace_subdir_from_roots(Path::new(&manifest_root), &shared_root)
        .map_err(|detail| minijinja::Error::new(minijinja::ErrorKind::InvalidOperation, detail))
}

fn render_bundle_default_project_name(prefix: String, workspace_subdir: String) -> String {
    default_project_name_from_workspace_subdir(&prefix, &workspace_subdir)
}

fn render_bundle_validated_port(value: i64, input_name: String) -> Result<i64, minijinja::Error> {
    if value <= 0 || value > u16::MAX as i64 {
        Err(minijinja::Error::new(
            minijinja::ErrorKind::InvalidOperation,
            format!(
                "invalid bundle input `{input_name} = {value}`; expected a port in the range 1-65535"
            ),
        ))
    } else {
        Ok(value)
    }
}

fn route_domain_with_fallback(host: &str, label: Option<&str>, fallback: Option<&str>) -> String {
    let label = label
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| fallback.map(str::trim).filter(|value| !value.is_empty()))
        .unwrap_or_default();
    if label.is_empty() {
        host.to_owned()
    } else {
        format!("{label}.{host}")
    }
}

pub(super) fn default_project_name_from_workspace_subdir(
    prefix: &str,
    workspace_subdir: &str,
) -> String {
    let slug = workspace_subdir
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    if slug.is_empty() {
        format!("{prefix}-dev")
    } else {
        format!("{prefix}-{slug}-dev")
    }
}

pub(super) fn bundle_input_value<'a>(
    inputs: &'a BTreeMap<String, Value>,
    key: &str,
) -> Option<&'a Value> {
    let mut segments = key.split('.');
    let first = segments.next()?;
    let mut current = inputs.get(first)?;
    for segment in segments {
        current = current.as_table()?.get(segment)?;
    }
    Some(current)
}

pub(super) fn bundle_input_paths(inputs: &BTreeMap<String, Value>) -> Vec<String> {
    let mut paths = Vec::new();
    for (key, value) in inputs {
        collect_bundle_input_paths(key, value, &mut paths);
    }
    paths
}

fn collect_bundle_input_paths(prefix: &str, value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Table(table) => {
            for (key, child) in table {
                let child_prefix = if prefix.is_empty() {
                    key.to_owned()
                } else {
                    format!("{prefix}.{key}")
                };
                collect_bundle_input_paths(&child_prefix, child, out);
            }
        }
        _ => out.push(prefix.to_owned()),
    }
}

pub(super) fn insert_bundle_input_value(
    inputs: &mut BTreeMap<String, Value>,
    key: &str,
    value: Value,
) {
    fn insert_nested_segments(
        table: &mut toml::map::Map<String, Value>,
        segments: &[&str],
        value: Value,
    ) {
        if let Some((head, tail)) = segments.split_first() {
            if tail.is_empty() {
                table.insert((*head).to_owned(), value);
                return;
            }
            let entry = table
                .entry((*head).to_owned())
                .or_insert_with(|| Value::Table(toml::map::Map::new()));
            let nested = entry
                .as_table_mut()
                .expect("bundle input path prefixes must be tables");
            insert_nested_segments(nested, tail, value);
        }
    }

    let segments = key.split('.').collect::<Vec<_>>();
    if let Some((head, tail)) = segments.split_first() {
        if tail.is_empty() {
            inputs.insert((*head).to_owned(), value);
            return;
        }
        let entry = inputs
            .entry((*head).to_owned())
            .or_insert_with(|| Value::Table(toml::map::Map::new()));
        let nested = entry
            .as_table_mut()
            .expect("bundle input path prefixes must be tables");
        insert_nested_segments(nested, tail, value);
    }
}

pub(super) fn validate_bundle_input_type(
    manifest_path: &Path,
    bundle_name: &str,
    key: &str,
    expected: BundleInputType,
    value: &Value,
) -> Result<(), ManifestError> {
    if bundle_input_type_matches(expected, value) {
        return Ok(());
    }
    Err(ManifestError::Compose {
        path: manifest_path.to_path_buf(),
        detail: format!(
            "bundle `{bundle_name}` input `{key}` must be {}, got {}",
            bundle_input_type_name(expected),
            toml_type_name(value)
        ),
    })
}

fn bundle_input_type_matches(expected: BundleInputType, value: &Value) -> bool {
    match expected {
        BundleInputType::String => value.is_str(),
        BundleInputType::Integer => value.is_integer(),
        BundleInputType::Bool => value.is_bool(),
        BundleInputType::List => value.is_array(),
    }
}

fn bundle_input_type_name(value_type: BundleInputType) -> &'static str {
    match value_type {
        BundleInputType::String => "a string",
        BundleInputType::Integer => "an integer",
        BundleInputType::Bool => "a bool",
        BundleInputType::List => "a list",
    }
}

fn toml_type_name(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "string",
        Value::Integer(_) => "integer",
        Value::Float(_) => "float",
        Value::Boolean(_) => "bool",
        Value::Datetime(_) => "datetime",
        Value::Array(_) => "list",
        Value::Table(_) => "table",
    }
}

/// Keys that pick how a step-shaped table executes.
///
/// One of these in a manifest table means the table is a task step: an inline
/// task definition (`[secrets.vault].generate`), a deploy hook
/// (`[deploy.model.services.build]`), a bootstrap entry, or the single-object
/// shorthand for `run`. Cargo-style tool tables use none of these keys.
// Keep the retired `draft` spelling in the group so an override replaces it,
// while an explicitly declared `draft` still reaches the retirement error.
const STEP_EXECUTOR_KEYS: [&str; 4] = ["run", "task", "draft", "rhai"];

fn names_step_executor(table: &toml::map::Map<String, Value>) -> bool {
    STEP_EXECUTOR_KEYS
        .iter()
        .any(|key| table.contains_key(*key))
}

/// Fill values the manifest left unset from the bundle defaults.
///
/// Ordinary tables merge key by key. A step-shaped table is different: naming
/// an executor in the manifest replaces the default's whole executor group, so
/// a consumer switching `generate = { rhai = ... }` to `generate = { task = ... }`
/// no longer inherits `rhai` and fails the exactly-one-executor rule. Metadata
/// the manifest leaves unset (for example `run_in`, `env`, `timeout_ms`) still
/// defaults from the bundle, and the manifest's own keys are never rewritten.
pub(super) fn merge_missing_values(current: &mut Value, defaults: &Value) {
    merge_missing_table(current, defaults, 0, true);
}

fn merge_missing_table(current: &mut Value, defaults: &Value, depth: usize, step_candidate: bool) {
    if let (Some(current_table), Some(defaults_table)) =
        (current.as_table_mut(), defaults.as_table())
    {
        let replace_executor_group = step_candidate && names_step_executor(current_table);
        for (key, default_value) in defaults_table {
            // Only a default executor the manifest does not mention is dropped.
            // The same key still merges, which is how a task's `run` table
            // reaches this rule and how a plain command keeps winning.
            if replace_executor_group
                && STEP_EXECUTOR_KEYS.contains(&key.as_str())
                && !current_table.contains_key(key)
            {
                continue;
            }
            match current_table.get_mut(key) {
                Some(current_value) => {
                    // Task names and environment variable names are arbitrary, not executors.
                    let child_is_step = key != "env" && !(depth == 0 && key == "tasks");
                    merge_missing_table(current_value, default_value, depth + 1, child_is_step);
                }
                None => {
                    current_table.insert(key.clone(), default_value.clone());
                }
            }
        }
    }
}

fn take_bundle_extend_paths(
    manifest_path: &Path,
    defaults: &mut Value,
    active_version: &str,
) -> Result<Vec<String>, ManifestError> {
    let Some(defaults_table) = defaults.as_table_mut() else {
        return Ok(Vec::new());
    };
    let Some(section) = defaults_table.remove("manifest") else {
        return Ok(Vec::new());
    };
    let config: ManifestSectionConfig =
        section.try_into().map_err(|error| ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!("invalid bundle `[manifest]` section: {error}"),
        })?;
    let compat = compatibility::BundleCompatibility::parse_bounds(
        manifest_path,
        config.minimum_effigy_version.as_deref(),
        config.maximum_effigy_version.as_deref(),
        "manifest",
    )?;
    if let Err(err) = compat.check_active_version(manifest_path, active_version) {
        return Err(match err {
            compatibility::CompatibilityCheckError::Invalid(manifest_error) => manifest_error,
            compatibility::CompatibilityCheckError::Incompatible(mismatch) => {
                ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "bundle requires Effigy {}, but this binary is {}; {}",
                        mismatch.required,
                        mismatch.running,
                        mismatch.guidance_for_load()
                    ),
                }
            }
        });
    }
    Ok(config.extend)
}

pub(super) fn apply_bundle_extend_paths(
    manifest_path: &Path,
    current: &mut Value,
    defaults: &Value,
    extend_paths: &[String],
    existing_values: &BTreeMap<String, bool>,
) -> Result<(), ManifestError> {
    for path in extend_paths {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: "invalid `[bundle]` section: `extend[]` must not contain empty paths"
                    .to_owned(),
            });
        }
        if !existing_values.get(trimmed).copied().unwrap_or(false) {
            continue;
        }
        apply_bundle_extend_path(manifest_path, current, defaults, trimmed)?;
    }
    Ok(())
}

fn combined_bundle_extend_paths(base: &[String], incoming: &[String]) -> Vec<String> {
    let mut combined = base.to_vec();
    for path in incoming {
        if !combined.iter().any(|seen| seen.trim() == path.trim()) {
            combined.push(path.clone());
        }
    }
    combined
}

fn apply_bundle_extend_path(
    manifest_path: &Path,
    current: &mut Value,
    defaults: &Value,
    path: &str,
) -> Result<(), ManifestError> {
    let Some(default_value) = lookup_value_at_path(defaults, path) else {
        return Ok(());
    };
    let Some(current_value) = lookup_value_at_path_mut(current, path) else {
        return Ok(());
    };
    if let (Some(default_array), Some(current_array)) =
        (default_value.as_array(), current_value.as_array_mut())
    {
        let mut combined = default_array.clone();
        combined.extend(current_array.iter().cloned());
        *current_array = combined;
        return Ok(());
    }
    if let (Some(default_table), Some(current_table)) =
        (default_value.as_table(), current_value.as_table())
    {
        let mut combined = Value::Table(current_table.clone());
        let step_candidate = step_candidate_at_path(path);
        let depth = path.split('.').count();
        merge_missing_table(
            &mut combined,
            &Value::Table(default_table.clone()),
            depth,
            step_candidate,
        );
        *current_value = combined;
        return Ok(());
    }
    Err(ManifestError::Compose {
        path: manifest_path.to_path_buf(),
        detail: format!(
            "invalid `[bundle]` section: extend path `{path}` requires arrays or tables in both bundle defaults and the manifest"
        ),
    })
}

/// Preserve `merge_missing_table`'s context while applying an extension at a
/// nested path: the root `tasks` map and `env` maps are not step tables, while
/// task and command entries below them are.
fn step_candidate_at_path(path: &str) -> bool {
    let mut step_candidate = true;
    for (depth, key) in path.split('.').enumerate() {
        step_candidate = key != "env" && !(depth == 0 && key == "tasks");
    }
    step_candidate
}

pub(super) fn lookup_value_at_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = value;
    for segment in path.split('.') {
        current = current.as_table()?.get(segment)?;
    }
    Some(current)
}

pub(super) fn lookup_value_at_path_mut<'a>(
    value: &'a mut Value,
    path: &str,
) -> Option<&'a mut Value> {
    let mut current = value;
    for segment in path.split('.') {
        current = current.as_table_mut()?.get_mut(segment)?;
    }
    Some(current)
}

#[cfg(test)]
mod correctness_tests {
    use super::*;

    #[test]
    fn descriptor_rejects_input_prefixes_and_escaping_defaults() {
        for names in [["foo", "foo.bar"], ["foo.bar", "foo"]] {
            let source = format!("[bundle]\nname = 'test'\n[[inputs]]\nname = '{}'\ntype = 'string'\n[[inputs]]\nname = '{}'\ntype = 'string'\n", names[0], names[1]);
            let descriptor =
                parse_bundle_descriptor_source(Path::new("bundle.toml"), &source).unwrap();
            assert!(
                validate_local_bundle_descriptor(Path::new("bundle.toml"), &descriptor).is_err()
            );
        }
        for path in ["../outside.toml", "/outside.toml", "nested/../../outside"] {
            let source = format!("[bundle]\nname = 'test'\ndefaults = '{path}'\n");
            let descriptor =
                parse_bundle_descriptor_source(Path::new("bundle.toml"), &source).unwrap();
            assert!(
                validate_local_bundle_descriptor(Path::new("bundle.toml"), &descriptor).is_err()
            );
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join("bundle.toml"), source).unwrap();
            assert!(compatibility::inspect_bundle_dir_compatibility(
                root.path(),
                Path::new("effigy.toml")
            )
            .is_err());
        }
    }

    #[test]
    fn extend_paths_dedupe_and_apply_on_their_trimmed_form() {
        let combined = combined_bundle_extend_paths(
            &[" tasks.x ".to_owned()],
            &["tasks.x".to_owned(), " tasks.y ".to_owned()],
        );
        assert_eq!(
            combined,
            vec![" tasks.x ".to_owned(), " tasks.y ".to_owned()]
        );

        // `apply_bundle_extend_paths` trims each path before the
        // existing-values lookup, so a padded extend entry still applies.
        let current: Value = toml::from_str("[tasks.x]\nvalues = ['mine']\n").unwrap();
        let defaults: Value = toml::from_str("[tasks.x]\nvalues = ['base']\n").unwrap();
        let existing = BTreeMap::from([("tasks.x.values".to_owned(), true)]);
        let mut merged = current.clone();
        apply_bundle_extend_paths(
            Path::new("effigy.toml"),
            &mut merged,
            &defaults,
            &[" tasks.x.values ".to_owned()],
            &existing,
        )
        .unwrap();
        assert_eq!(
            lookup_value_at_path(&merged, "tasks.x.values"),
            Some(&toml::Value::Array(vec![
                toml::Value::String("base".to_owned()),
                toml::Value::String("mine".to_owned()),
            ]))
        );
    }

    #[test]
    fn extending_a_step_table_preserves_executor_replacement() {
        let mut current: Value =
            toml::from_str("[tasks.generate]\ntask = 'custom-generator'\n").unwrap();
        let defaults: Value =
            toml::from_str("[tasks.generate]\nrhai = 'default-generator'\ntimeout_ms = 30\n")
                .unwrap();

        apply_bundle_extend_path(
            Path::new("effigy.toml"),
            &mut current,
            &defaults,
            "tasks.generate",
        )
        .unwrap();

        assert_eq!(
            lookup_value_at_path(&current, "tasks.generate.task"),
            Some(&Value::String("custom-generator".to_owned()))
        );
        assert_eq!(lookup_value_at_path(&current, "tasks.generate.rhai"), None);
        assert_eq!(
            lookup_value_at_path(&current, "tasks.generate.timeout_ms"),
            Some(&Value::Integer(30))
        );

        let mut deploy: Value =
            toml::from_str("[deploy.model.services.build]\ntask = 'custom-build'\n").unwrap();
        let deploy_defaults: Value =
            toml::from_str("[deploy.model.services.build]\nrhai = 'default-build'\n").unwrap();
        apply_bundle_extend_path(
            Path::new("effigy.toml"),
            &mut deploy,
            &deploy_defaults,
            "deploy.model.services.build",
        )
        .unwrap();
        assert_eq!(
            lookup_value_at_path(&deploy, "deploy.model.services.build.rhai"),
            None
        );

        // Starting at `tasks` must preserve the full root depth so a child
        // task also named `tasks` remains a step candidate.
        let mut nested_tasks: Value =
            toml::from_str("[tasks.tasks]\ntask = 'custom-generator'\n").unwrap();
        let nested_task_defaults: Value =
            toml::from_str("[tasks.tasks]\nrhai = 'default-generator'\n").unwrap();
        apply_bundle_extend_path(
            Path::new("effigy.toml"),
            &mut nested_tasks,
            &nested_task_defaults,
            "tasks",
        )
        .unwrap();
        assert_eq!(
            lookup_value_at_path(&nested_tasks, "tasks.tasks.task"),
            Some(&Value::String("custom-generator".to_owned()))
        );
        assert_eq!(
            lookup_value_at_path(&nested_tasks, "tasks.tasks.rhai"),
            None
        );
    }

    #[test]
    fn missing_materialized_non_path_bundle_reports_its_source_type() {
        let root = tempfile::tempdir().unwrap();
        for (source_type, label) in [
            (BundleSourceType::Git, "git"),
            (BundleSourceType::Oci, "oci"),
        ] {
            let source = ResolvedBundleSource {
                source_type,
                source_path: PathBuf::from("bundle-source"),
                local_path: root.path().join(label),
                version_hint: None,
                stale: false,
                fallback: None,
                git_provenance: None,
            };
            let error = match resolve_local_bundle_defaults(
                Path::new("effigy.toml"),
                &source.local_path,
                &BTreeMap::new(),
                &source,
                "0.0.0",
            ) {
                Err(error) => error,
                Ok(_) => panic!("expected missing bundle directory error"),
            };
            let ManifestError::Compose { detail, .. } = error else {
                panic!("expected compose error");
            };
            assert!(
                detail.contains(&format!("source type = \"{label}\"")),
                "{detail}"
            );
            assert!(!detail.contains("type = \"path\""), "{detail}");
        }
    }

    #[test]
    fn declared_inputs_are_keyed_by_their_trimmed_names() {
        // A padded declared name resolves under its trimmed key, the same
        // key the manifest and the user config provide values under.
        let descriptor: LocalBundleDescriptor = toml::from_str(
            "[bundle]\nname = 'test'\n[[inputs]]\nname = ' padded '\ntype = 'string'\ndefault = 'fallback'\n",
        )
        .unwrap();
        let provided = BTreeMap::from([("padded".to_owned(), Value::String("mine".to_owned()))]);
        let source = ResolvedBundleSource {
            source_type: BundleSourceType::Path,
            source_path: PathBuf::from("."),
            local_path: PathBuf::from("."),
            version_hint: None,
            stale: false,
            fallback: None,
            git_provenance: None,
        };
        let resolved =
            resolve_local_bundle_inputs(Path::new("effigy.toml"), &descriptor, &provided, &source)
                .unwrap();
        assert_eq!(
            resolved.values.get("padded"),
            Some(&Value::String("mine".to_owned()))
        );
        assert_eq!(resolved.inputs.len(), 1);
        assert_eq!(resolved.inputs[0].name, "padded");
    }

    #[test]
    fn database_inputs_are_written_back_trimmed() {
        let mut inputs = BTreeMap::from([(
            "databases".to_owned(),
            Value::Array(vec![
                Value::String(" app ".into()),
                Value::String(" logs ".into()),
            ]),
        )]);
        normalize_database_bundle_inputs(Path::new("effigy.toml"), "test", &mut inputs).unwrap();
        assert_eq!(
            inputs["databases"],
            Value::Array(vec![
                Value::String("app".into()),
                Value::String("logs".into())
            ])
        );
        assert_eq!(inputs["database"], Value::String("app".into()));
    }
}
