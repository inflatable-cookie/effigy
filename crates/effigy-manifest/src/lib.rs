//! Effigy manifest loading, composition, and bundle source resolution.
//!
//! This crate turns `effigy.toml` (and included fragments) into [`LoadedCatalog`]
//! values the runner uses for task routing, container wiring, and deploy/state
//! surfaces. User-facing manifest patterns live in `docs/guides/022-manifest-cookbook.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

mod bundles;
mod catalog_section;
mod composition;
pub mod config_sections;
pub mod diagnostics;
mod ingress;
mod lifecycle_date;
pub use lifecycle_date::ManifestLifecycleDate;
pub mod execution_binding;
mod loaded_catalog;
mod manifest_section;
mod platform;
mod qa_groups;
mod retired_bootstrap;
mod retired_host_order;
mod retired_keys;
mod retired_notice;
mod retired_sections;
pub mod schema;
pub mod sources;
mod task_defs;
pub mod task_runtime;
mod test_config;
mod unknown_fields;
pub mod user_config;

pub use diagnostics::{diagnose_manifest_value, ManifestDiagnostic};
pub use effigy_core::repo_markers::TASK_MANIFEST_FILE;
pub use platform::ManifestTaskPlatform;
/// Longest task `description` Effigy accepts, in characters. A description is
/// one line of human context, not documentation: the guide and the task's own
/// `--help` carry the detail.
pub const TASK_DESCRIPTION_MAX_CHARS: usize = 200;

pub use bundles::{
    bundle_update_notes, catalog_source_roots, hold_selected_sources, inspect_bundle_source,
    prepare_bundle_sources, prepare_missing_bundle_sources, resolve_catalog_source,
    sync_bundle_source, BundleGitProvenance, BundleInputResolution, BundleInputSource,
    BundleInputSpec, BundleInputType, BundleSourceInspectReport, BundleSourceType, BundleSpec,
    BundleSyncReport, CatalogSourceRoots, CompatibilityMismatchKind, SourceCompatibilityFallback,
    SourceHold, SourcePreparation, SourceProgress, SourceProgressEvent, SourceSettlement,
};
pub use catalog_section::{
    env_schema_declaring_catalog, nearest_catalog, nearest_declaring_catalog,
};
pub use composition::{
    load_task_manifest_with_inspection, LoadedTaskManifest, ManifestCompositionEdge,
    ManifestCompositionOverride, ManifestCompositionValueSource,
};
pub use config_sections::{
    secret_env_name, ManifestBootstrapConfig, ManifestBundleBase, ManifestBundleConfig,
    ManifestCatalogSourceConfig, ManifestContainerConfig, ManifestContainerDataConfig,
    ManifestContainerDnsConfig, ManifestContainerDnsDomainDefaults,
    ManifestContainerDnsRouteConfig, ManifestContainerDriver, ManifestContainerExecAliasConfig,
    ManifestContainerExecAliasTableConfig, ManifestContainerFsEventsConfig,
    ManifestContainerFsEventsMode, ManifestContainerFsEventsTable, ManifestContainerHostConfig,
    ManifestContainerHostMount, ManifestContainerHostMountTable, ManifestContainerHostProcess,
    ManifestContainerHostProcessRestart, ManifestContainerOnTaskExit,
    ManifestContainerSecretDelivery, ManifestContainerSecretsConfig,
    ManifestContainerServiceConfig, ManifestContainerShutdownMode, ManifestContainerStartup,
    ManifestContainersConfig, ManifestContractsConfig, ManifestDataConfig,
    ManifestDataTargetConfig, ManifestDocsPolicyConfig, ManifestEnvSchemaConfig,
    ManifestIsolationAdoption, ManifestIsolationConfig, ManifestJsPackageManager,
    ManifestPackageManagerConfig, ManifestPinnedSourceConfig, ManifestReleaseConfig,
    ManifestScanConfig, ManifestSecretKeyConfig, ManifestSecretTarget, ManifestSecretsBackend,
    ManifestSecretsConfig, ManifestSecretsExternalConfig, ManifestSecretsVaultConfig,
    ManifestSourceUpdate, ManifestSystemConfig, ManifestSystemMount, ManifestSystemMountSpec,
    ManifestSystemMountTable, ManifestSystemsConfig, ManifestTaskDefaultsConfig,
    ManifestWorkspaceConfig, DEFAULT_CONTAINER_SECRET_RUNTIME_DIR,
};
pub use execution_binding::{
    resolve_task_execution_binding, resolve_task_execution_binding_from_parts,
    resolve_task_execution_binding_from_systems, ExecutionBindingResolveError,
    ResolvedTaskExecutionBinding, ResolvedWorkspaceBinding,
};
pub use loaded_catalog::{
    DeferredCommand, LoadedCatalog, TaskResolveError, TaskResolverFn, TaskSelection,
};
pub use qa_groups::{
    path_pattern_matches, validate_qa_name_grammar, ManifestQaCoverageGap, ManifestQaGroup,
    ManifestQaGroupMember, ManifestQaGroupTable, ManifestQaLifecycle, ManifestQaMemberKind,
    ManifestQaMemberSurface, ManifestQaScopePolicy, ManifestQaSection, QaGroupDefinitionContext,
    QaScopeToken,
};
pub use retired_notice::{
    set_delivery as set_retired_notice_delivery, take_pending as take_retired_notices,
    RetiredNoticeDelivery,
};
pub use sources::{
    inspect_pinned_sources, prepare_missing_pinned_sources, prepare_pinned_sources,
    resolve_pinned_sources, PinnedSourceReport, PinnedSourceSpec, PinnedSourceState,
};
use task_defs::deserialize_tasks;
pub use task_runtime::{
    ManifestEnvEntry, ManifestEnvFileDirective, ManifestInlineTaskDefinition,
    ManifestManagedConcurrentEntry, ManifestManagedProfile, ManifestManagedRun,
    ManifestManagedRunStep, ManifestManagedRunStepTable, ManifestParallelStep, ManifestRunStepEnv,
    ManifestRunStepLeaf, ManifestTask, ManifestTaskAdmission, ManifestTaskLikeDefinition,
    ManifestTaskOrReferenceDefinition, ManifestTaskRunIn, ManifestTaskSecretsMode,
    ManifestTaskVisibility,
};
use test_config::ManifestTestConfig;
pub use test_config::{
    ManifestCargoEnvMatchMode, ManifestTestSuite, ManifestTestSuiteTeardownPolicy,
};
pub use unknown_fields::UnknownManifestField;
pub use user_config::{
    load_user_config, load_user_config_from, save_user_config, save_user_config_to,
    user_config_path, with_test_user_config_home, LibraryMount, UserBundleConfig, UserConfig,
    UserContainerBackendPreference, UserContainersConfig, UserProgramConfig, USER_CONFIG_FILE,
};

#[derive(Debug)]
pub enum ManifestError {
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    Parse {
        path: PathBuf,
        error: toml::de::Error,
    },
    Compose {
        path: PathBuf,
        detail: String,
    },
    Render {
        path: PathBuf,
        detail: String,
    },
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read { path, error } => {
                write!(f, "failed to read {}: {error}", path.display())
            }
            Self::Parse { path, error } => {
                write!(f, "failed to parse {}: {error}", path.display())
            }
            Self::Compose { path, detail } => {
                write!(f, "manifest compose failed in {}: {detail}", path.display())
            }
            Self::Render { path, detail } => {
                write!(f, "failed to render {}: {detail}", path.display())
            }
        }
    }
}

impl std::error::Error for ManifestError {}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct TaskManifest {
    /// This catalog's alias, members and external sources.
    #[serde(default)]
    pub catalog: Option<ManifestCatalog>,
    /// The bundle that supplies manifest defaults.
    #[serde(default)]
    pub bundle: Option<ManifestBundleConfig>,
    /// Where selectors this catalog does not define are sent.
    #[serde(default)]
    pub defer: Option<ManifestDefer>,
    /// Reusable env entries for run-array directives (`{ env = "<name>" }` or `{ env = "<catalog-path>/<name>" }`). Missing named entries fall back to process env, then `<catalog-root>/.env`.
    #[serde(default)]
    pub env: BTreeMap<String, ManifestEnvEntry>,
    /// Named database targets for data commands.
    #[serde(default)]
    pub data: Option<ManifestDataConfig>,
    /// Raw `[deploy...]` tables retained for compatibility; `[deploy.model]` is read only for dev route ownership.
    ///
    /// The built-in `effigy deploy` commands were removed (Q-003), but existing
    /// manifests and bundles still declare `[deploy.model]` and `[deploy.*]`
    /// tables. Only `[deploy.model]` is read at runtime, to resolve managed dev
    /// route ownership.
    #[serde(default)]
    #[schemars(with = "Option<BTreeMap<String, serde_json::Value>>")]
    pub deploy: Option<toml::Value>,
    /// Suites and settings for the built-in `effigy test`.
    #[serde(default)]
    pub test: Option<ManifestTestConfig>,
    /// Preferred package managers.
    #[serde(default)]
    pub package_manager: Option<ManifestPackageManagerConfig>,
    /// Built-in repository scanners.
    #[serde(default)]
    pub scan: Option<ManifestScanConfig>,
    /// Env schema resolution for task environments.
    #[serde(default)]
    pub env_schema: Option<ManifestEnvSchemaConfig>,
    /// Declared secrets and the backend that holds them.
    #[serde(default)]
    pub secrets: Option<ManifestSecretsConfig>,
    /// Documentation indexes and cross-repository sharing.
    #[serde(default)]
    pub docs_policy: Option<ManifestDocsPolicyConfig>,
    /// Optional defaults applied to tasks defined in this manifest only.
    #[serde(default)]
    pub task_defaults: Option<ManifestTaskDefaultsConfig>,
    /// What `effigy bootstrap` prepares and starts.
    #[serde(default)]
    pub bootstrap: Option<ManifestBootstrapConfig>,
    /// Fields ignored for forward compatibility during manifest loading.
    #[serde(skip)]
    pub unknown_task_fields: Vec<UnknownManifestField>,
    /// Pinned extra sources acquired beside this checkout (contract 020).
    /// Declared as `[sources.<name>]`; replaces the removed
    /// `[bootstrap].children`.
    #[serde(default, deserialize_with = "deserialize_sources")]
    pub sources: BTreeMap<String, ManifestPinnedSourceConfig>,
    /// Paths kept separate for each isolated workspace.
    #[serde(default)]
    pub isolation: Option<ManifestIsolationConfig>,
    /// Container environments.
    #[serde(default)]
    pub containers: Option<ManifestContainersConfig>,
    /// Systems and the workspaces tasks run in.
    #[serde(default)]
    pub systems: Option<ManifestSystemsConfig>,
    /// Release identities, gates, artifacts and targets.
    #[serde(default)]
    pub release: Option<ManifestReleaseConfig>,
    /// The project's own JSON contract paths.
    #[serde(default)]
    pub contracts: Option<ManifestContractsConfig>,
    /// Compact task command mappings: tasks by selector name.
    #[serde(default, deserialize_with = "deserialize_tasks")]
    #[schemars(with = "BTreeMap<String, task_defs::TaskDefinitionSchema>")]
    pub tasks: BTreeMap<String, ManifestTask>,
    /// Maintained bounded QA groups keyed under `[qa.groups.<name>]`
    /// (contract 051). Selected only through the explicit `tasks qa-group`
    /// surfaces; never task aliases and never implicit discovery.
    #[serde(default)]
    pub qa: Option<ManifestQaSection>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestCatalog {
    /// Catalog alias used as the selector prefix for this catalog.
    pub alias: Option<String>,
    /// Child catalogs included as workspace members.
    #[serde(default)]
    pub members: BTreeMap<String, String>,
    /// External catalog sources acquired beside this checkout.
    #[serde(default)]
    pub sources: BTreeMap<String, ManifestCatalogSourceConfig>,
}

fn deserialize_sources<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, ManifestPinnedSourceConfig>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = <toml::Value as serde::Deserialize>::deserialize(deserializer)?;
    let sources =
        <BTreeMap<String, ManifestPinnedSourceConfig> as serde::Deserialize>::deserialize(value)
            .map_err(serde::de::Error::custom)?;
    for (name, source) in &sources {
        if name.trim().is_empty() || name.contains('/') || name.contains(':') {
            return Err(serde::de::Error::custom(format!(
                "pinned source `{name}` needs a plain handle: no whitespace, '/' or ':'"
            )));
        }
        let inline = source
            .rev
            .as_deref()
            .is_some_and(|rev| !rev.trim().is_empty());
        let from_file = source
            .rev_file
            .as_deref()
            .is_some_and(|file| !file.trim().is_empty());
        match (inline, from_file) {
            (true, true) => {
                return Err(serde::de::Error::custom(format!(
                    "pinned source `{name}` declares both `rev` and `rev_file`; keep exactly one so the pin is never ambiguous"
                )))
            }
            (false, false) => {
                return Err(serde::de::Error::custom(format!(
                    "pinned source `{name}` needs `rev` or `rev_file`; a source is never advanced silently (see CHANGELOG.md)"
                )))
            }
            _ => {}
        }
    }
    Ok(sources)
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestDefer {
    /// Fallback command for unresolved task requests.
    pub run: String,
    /// Optional task execution routing: host, container, or either (default).
    #[serde(default)]
    pub run_in: Option<ManifestTaskRunIn>,
    /// Optional built-in command families that should bypass Effigy's built-in implementation.
    #[serde(default)]
    pub builtins: Vec<String>,
}

pub fn load_task_manifest(manifest_path: &Path) -> Result<TaskManifest, ManifestError> {
    Ok(load_task_manifest_with_inspection(manifest_path)?.manifest)
}

impl TaskManifest {
    /// Resolve a task's declared platform against its manifest default.
    pub fn task_platform(&self, task: &ManifestTask) -> ManifestTaskPlatform {
        parse_platform_requirement(task.platform.as_deref().or_else(|| {
            self.task_defaults
                .as_ref()
                .and_then(|defaults| defaults.platform.as_deref())
        }))
    }

    pub fn task_run_in(&self, task: &ManifestTask) -> ManifestTaskRunIn {
        task.effective_run_in(
            self.task_defaults
                .as_ref()
                .and_then(|defaults| defaults.run_in),
        )
    }

    pub fn validate(&self, manifest_path: &Path) -> Result<(), ManifestError> {
        if self.tasks.contains_key("test") {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: "`tasks.test` was removed in v0.11 because `effigy test` is always the built-in orchestrator; move the command to a named `[test.suites]` entry"
                    .to_owned(),
            });
        }
        if let Some(catalog) = self.catalog.as_ref() {
            for (member, directory) in &catalog.members {
                if member.trim().is_empty() || directory.trim().is_empty() {
                    return Err(ManifestError::Compose {
                        path: manifest_path.to_path_buf(),
                        detail: "catalog member handles and directories must be non-empty strings"
                            .to_owned(),
                    });
                }
            }
            for name in catalog.sources.keys() {
                if name.trim().is_empty()
                    || name != name.trim()
                    || name.contains('/')
                    || name.contains(':')
                    || matches!(name.as_str(), "project" | "bundle" | "baseline")
                {
                    return Err(ManifestError::Compose {
                        path: manifest_path.to_path_buf(),
                        detail: format!(
                            "`[catalog.sources.{name}]` needs a plain handle: no '/' or ':', and not `project`, `bundle` or `baseline`, which name the built-in catalog sources"
                        ),
                    });
                }
            }
        }
        for (task_name, task) in &self.tasks {
            if task
                .group
                .as_ref()
                .is_some_and(|group| group.trim().is_empty())
            {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!("task `{task_name}` group must be a non-empty string"),
                });
            }
            validate_task_description(manifest_path, task_name, task.description.as_deref())?;
        }
        if let Some(docs_policy) = self.docs_policy.as_ref() {
            docs_policy.validate(manifest_path)?;
        }
        if let Some(containers) = self.containers.as_ref() {
            for (container_name, container) in &containers.environments {
                if container.share_runtime_identity && container.checkout_scoped_identity {
                    return Err(ManifestError::Compose {
                        path: manifest_path.to_path_buf(),
                        detail: format!(
                            "[containers.{container_name}].checkout_scoped_identity cannot combine with `share_runtime_identity = true`; one environment cannot both isolate its Compose identity per checkout and share one identity across checkouts"
                        ),
                    });
                }
                if let Some(dir) = container
                    .secrets
                    .as_ref()
                    .and_then(|secrets| secrets.runtime_dir.as_deref())
                {
                    let dir = dir.trim();
                    if !dir.starts_with('/')
                        || dir
                            .chars()
                            .any(|ch| ch.is_control() || matches!(ch, ':' | '$'))
                        || !std::path::Path::new(dir)
                            .components()
                            .any(|part| matches!(part, std::path::Component::Normal(_)))
                        || std::path::Path::new(dir)
                            .components()
                            .any(|part| part == std::path::Component::ParentDir)
                    {
                        return Err(ManifestError::Compose {
                            path: manifest_path.to_path_buf(),
                            detail: format!(
                                "[containers.{container_name}.secrets].runtime_dir must be an absolute container directory without `..`, a colon or interpolation"
                            ),
                        });
                    }
                }
                if let Some(dns) = container.dns.as_ref() {
                    validate_dns_routes(manifest_path, container_name, dns)?;
                }
                validate_host_processes(
                    manifest_path,
                    container_name,
                    &container.host_processes,
                    container.dns.as_ref(),
                )?;
            }
            validate_container_data_from(manifest_path, containers)?;
        }
        Ok(())
    }
}

/// Validate an optional task `description`: one non-empty line of at most
/// [`TASK_DESCRIPTION_MAX_CHARS`] characters.
fn validate_task_description(
    manifest_path: &Path,
    task_name: &str,
    description: Option<&str>,
) -> Result<(), ManifestError> {
    let Some(description) = description else {
        return Ok(());
    };
    let reject = |detail: String| {
        Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail,
        })
    };
    if description.trim().is_empty() {
        return reject(format!(
            "task `{task_name}` description must be a non-empty string; remove the key or write one line of context"
        ));
    }
    if description.contains('\n') || description.contains('\r') {
        return reject(format!(
            "task `{task_name}` description must be a single line; move the detail into the task's run command or a guide"
        ));
    }
    let length = description.chars().count();
    if length > TASK_DESCRIPTION_MAX_CHARS {
        return reject(format!(
            "task `{task_name}` description is {length} characters; keep it to {TASK_DESCRIPTION_MAX_CHARS} or fewer so `effigy tasks` stays readable"
        ));
    }
    Ok(())
}

/// Validate every `[containers.<env>].data_from` reference at manifest load.
///
/// A borrowing environment mounts another environment's service data volumes,
/// so a broken reference would silently split or merge the wrong data. Every
/// failure mode therefore refuses here with a message naming both
/// environments.
fn validate_container_data_from(
    manifest_path: &Path,
    containers: &ManifestContainersConfig,
) -> Result<(), ManifestError> {
    let compose_error = |detail: String| ManifestError::Compose {
        path: manifest_path.to_path_buf(),
        detail,
    };
    for (name, config) in &containers.environments {
        let Some(target) = config.data_from.as_deref().map(str::trim) else {
            continue;
        };
        if target.is_empty() {
            return Err(compose_error(format!(
                "[containers.{name}].data_from must name another container environment; found an empty value"
            )));
        }
        if config.share_runtime_identity {
            return Err(compose_error(format!(
                "[containers.{name}].data_from = \"{target}\" cannot combine with `share_runtime_identity = true`; a borrowing environment keeps its own Compose project identity"
            )));
        }
        if target == name.as_str() {
            return Err(compose_error(format!(
                "[containers.{name}].data_from cannot name the environment itself"
            )));
        }
        let Some(owner) = containers.environments.get(target) else {
            let available = containers
                .environments
                .keys()
                .map(|entry| format!("`{entry}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(compose_error(format!(
                "[containers.{name}].data_from = \"{target}\" names an unknown container environment (available: {available})"
            )));
        };
        if let Some(next) = owner
            .data_from
            .as_deref()
            .map(str::trim)
            .filter(|next| !next.is_empty())
        {
            return Err(compose_error(format!(
                "[containers.{name}].data_from = \"{target}\" would chain through \"{next}\"; data_from must name an environment that owns its volumes directly"
            )));
        }
        let effective_driver = |config: &ManifestContainerConfig| {
            config.driver.unwrap_or(ManifestContainerDriver::Colima)
        };
        if effective_driver(config) != effective_driver(owner) {
            return Err(compose_error(format!(
                "[containers.{name}].data_from = \"{target}\" requires both environments to use the same driver"
            )));
        }
        for (service_name, service) in &config.services {
            let Some(owner_service) = owner.services.get(service_name) else {
                continue;
            };
            if service.catalog == owner_service.catalog {
                continue;
            }
            if service.shared.unwrap_or(false) || owner_service.shared.unwrap_or(false) {
                continue;
            }
            return Err(compose_error(format!(
                "[containers.{name}].data_from = \"{target}\" cannot reconcile service `{service_name}`: it is `{}` in `{name}` but `{}` in `{target}`; give the service distinct names or match the catalog",
                service.catalog, owner_service.catalog
            )));
        }
    }
    Ok(())
}

fn validate_dns_routes(
    manifest_path: &Path,
    container_name: &str,
    dns: &crate::config_sections::ManifestContainerDnsConfig,
) -> Result<(), ManifestError> {
    if let Some(base_domain) = dns.base_domain.as_deref() {
        validate_dns_domain_name(
            manifest_path,
            base_domain,
            &format!("containers.{container_name}.dns.base_domain"),
        )?;
        if base_domain.trim().trim_end_matches('.').split('.').count() < 2 {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "containers.{container_name}.dns.base_domain must contain at least two labels"
                ),
            });
        }
    }
    if let Some(defaults) = dns.domain_defaults.as_ref() {
        if defaults.service.is_some() && defaults.target_host.is_some() {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "containers.{container_name}.dns.domain_defaults declares both `service` and `target_host`; pick one"
                ),
            });
        }
        if let Some(target) = defaults.target_host.as_deref() {
            validate_target_host_format(
                manifest_path,
                target,
                &format!("containers.{container_name}.dns.domain_defaults.target_host"),
            )?;
        }
    }
    for route in dns.resolved_routes() {
        validate_dns_domain_name(
            manifest_path,
            route.domain.as_str(),
            &format!(
                "containers.{container_name}.dns.routes[{}].domain",
                route.domain
            ),
        )?;
        if route.service.is_some() && route.target_host.is_some() {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "containers.{container_name}.dns.routes entry for `{}` declares both `service` and `target_host`; pick one",
                    route.domain
                ),
            });
        }
        if let Some(target) = route.target_host.as_deref() {
            validate_target_host_format(
                manifest_path,
                target,
                &format!(
                    "containers.{container_name}.dns.routes[{}].target_host",
                    route.domain
                ),
            )?;
        }
    }
    Ok(())
}

fn validate_dns_domain_name(
    manifest_path: &Path,
    raw: &str,
    field: &str,
) -> Result<(), ManifestError> {
    let trimmed = raw.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!("{field} is empty"),
        });
    }
    if trimmed.len() > 253 {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!("{field} = `{raw}` exceeds 253 characters"),
        });
    }
    for label in trimmed.split('.') {
        if label.is_empty() {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!("{field} = `{raw}` contains an empty label"),
            });
        }
        if label.len() > 63 {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "{field} = `{raw}` contains label `{label}` longer than 63 characters"
                ),
            });
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "{field} = `{raw}` contains label `{label}` that starts or ends with `-`"
                ),
            });
        }
        if !label
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "{field} = `{raw}` contains label `{label}` with characters outside ASCII letters, digits, or `-`"
                ),
            });
        }
    }
    Ok(())
}

fn validate_host_processes(
    manifest_path: &Path,
    container_name: &str,
    entries: &[crate::config_sections::ManifestContainerHostProcess],
    dns: Option<&crate::config_sections::ManifestContainerDnsConfig>,
) -> Result<(), ManifestError> {
    use std::collections::{HashMap, HashSet};

    let mut seen = HashSet::<String>::new();
    let mut listener_domains = HashSet::<String>::new();
    let mut dependency_env_names = HashSet::<String>::new();
    let mut entries_by_name = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let scope = format!("containers.{container_name}.host_processes[{index}]");
        let trimmed_name = entry.name.trim();
        if trimmed_name.is_empty() {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!("{scope}.name is empty"),
            });
        }
        if trimmed_name != entry.name {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!("{scope}.name cannot contain leading or trailing whitespace"),
            });
        }
        if !trimmed_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "{scope}.name = `{trimmed_name}` must contain only ASCII letters, digits, `-`, or `_`"
                ),
            });
        }
        if !seen.insert(trimmed_name.to_owned()) {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "containers.{container_name}.host_processes contains duplicate name `{trimmed_name}`"
                ),
            });
        }
        let dependency_env_name = secret_env_name(trimmed_name);
        if !dependency_env_names.insert(dependency_env_name) {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "{scope}.name collides with another host process after dependency environment normalization"
                ),
            });
        }
        entries_by_name.insert(trimmed_name.to_owned(), entry);
        if entry.run.trim().is_empty() {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!("{scope}.run is empty"),
            });
        }
        if let Some(cwd) = entry.cwd.as_deref() {
            let path = std::path::Path::new(cwd);
            if path.is_absolute()
                || path
                    .components()
                    .any(|component| component == std::path::Component::ParentDir)
            {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!("{scope}.cwd must be a relative path inside the checkout"),
                });
            }
        }
        for key in entry.env.keys() {
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                || key.starts_with("EFFIGY_MANAGED_HOST_")
            {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "{scope}.env contains invalid or reserved environment key `{key}`"
                    ),
                });
            }
        }
        if let Some(listener) = entry.listener.as_ref() {
            let bind = listener.bind.parse::<std::net::SocketAddr>().map_err(|_| {
                ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!("{scope}.listener.bind must be a loopback socket address"),
                }
            })?;
            if !bind.ip().is_loopback() || (bind.port() > 0 && bind.port() < 1024) {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "{scope}.listener.bind must use an unprivileged loopback address"
                    ),
                });
            }
            let readiness = &listener.readiness;
            if !readiness.path.starts_with('/')
                || readiness.path.chars().any(|character| {
                    character.is_ascii_control() || character.is_ascii_whitespace()
                })
                || readiness.path.contains('#')
                || !(100..=599).contains(&readiness.status)
                || readiness.timeout_secs == 0
                || readiness.timeout_secs > 3_600
            {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "{scope}.listener.readiness requires an absolute HTTP path, status 100–599, and timeout_secs from 1 through 3600"
                    ),
                });
            }
            if listener.route.domain.trim() != listener.route.domain
                || listener.route.domain.ends_with('.')
            {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "{scope}.listener.route.domain must be canonical without surrounding whitespace or a trailing dot"
                    ),
                });
            }
            validate_dns_domain_name(
                manifest_path,
                &listener.route.domain,
                &format!("{scope}.listener.route.domain"),
            )?;
            if !listener_domains.insert(listener.route.domain.to_ascii_lowercase()) {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "containers.{container_name}.host_processes contains duplicate managed listener route `{}`",
                        listener.route.domain
                    ),
                });
            }
        }
        if let Some(signal) = entry.shutdown_signal.as_deref() {
            let upper = signal.trim().to_ascii_uppercase();
            const ALLOWED: &[&str] = &["SIGTERM", "SIGINT", "SIGHUP", "SIGKILL"];
            if !ALLOWED.contains(&upper.as_str()) {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "{scope}.shutdown_signal = `{signal}` must be one of: SIGTERM, SIGINT, SIGHUP, SIGKILL"
                    ),
                });
            }
        }
    }

    if let Some(dns) = dns {
        let static_domains = dns
            .resolved_routes()
            .into_iter()
            .map(|route| route.domain.to_ascii_lowercase())
            .collect::<HashSet<_>>();
        if let Some(domain) = listener_domains
            .iter()
            .find(|domain| static_domains.contains(*domain))
        {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "containers.{container_name}.host_processes listener route `{domain}` conflicts with a static containers.{container_name}.dns route"
                ),
            });
        }
    }

    for (index, entry) in entries.iter().enumerate() {
        let scope = format!("containers.{container_name}.host_processes[{index}]");
        let mut dependencies = HashSet::new();
        for raw_dependency in &entry.depends_on {
            let dependency = raw_dependency.trim();
            if dependency.is_empty()
                || dependency != raw_dependency
                || dependency == entry.name.trim()
                || !dependencies.insert(dependency.to_owned())
            {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!("{scope}.depends_on must contain unique other process names"),
                });
            }
            let Some(target) = entries_by_name.get(dependency) else {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "{scope}.depends_on references unknown host process `{dependency}`"
                    ),
                });
            };
            if target.listener.is_none() {
                return Err(ManifestError::Compose {
                    path: manifest_path.to_path_buf(),
                    detail: format!(
                        "{scope}.depends_on references `{dependency}`, which has no managed listener"
                    ),
                });
            }
        }
    }

    let mut complete = HashSet::new();
    let mut visiting = HashSet::new();
    fn visit(
        name: &str,
        entries: &HashMap<String, &crate::config_sections::ManifestContainerHostProcess>,
        visiting: &mut HashSet<String>,
        complete: &mut HashSet<String>,
    ) -> bool {
        if complete.contains(name) {
            return true;
        }
        if !visiting.insert(name.to_owned()) {
            return false;
        }
        let Some(entry) = entries.get(name) else {
            return false;
        };
        for dependency in &entry.depends_on {
            if !visit(dependency, entries, visiting, complete) {
                return false;
            }
        }
        visiting.remove(name);
        complete.insert(name.to_owned());
        true
    }
    for name in entries_by_name.keys() {
        if !visit(name, &entries_by_name, &mut visiting, &mut complete) {
            return Err(ManifestError::Compose {
                path: manifest_path.to_path_buf(),
                detail: format!(
                    "containers.{container_name}.host_processes contains a managed listener dependency cycle"
                ),
            });
        }
    }
    Ok(())
}

fn validate_target_host_format(
    manifest_path: &Path,
    raw: &str,
    field: &str,
) -> Result<(), ManifestError> {
    let trimmed = raw.trim();
    let Some((host, port)) = trimmed.rsplit_once(':') else {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!(
                "{field} = `{raw}` must be in `host:port` form (e.g. `127.0.0.1:8080`)"
            ),
        });
    };
    if host.trim().is_empty() {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!("{field} = `{raw}` is missing a host before the `:`"),
        });
    }
    if port.parse::<u16>().is_err() {
        return Err(ManifestError::Compose {
            path: manifest_path.to_path_buf(),
            detail: format!("{field} = `{raw}` has port `{port}` that does not parse as u16"),
        });
    }
    Ok(())
}

impl ManifestDefer {
    pub fn explicitly_deferred_builtins(&self) -> BTreeSet<String> {
        self.builtins
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect::<BTreeSet<String>>()
    }
}

#[cfg(test)]
mod validation_tests {
    use super::*;

    /// One manifest and what validating it must say. An empty `expect` means
    /// the manifest is accepted; otherwise every fragment must appear in the
    /// refusal. The label names the row in every failure.
    struct Case {
        label: &'static str,
        manifest: String,
        expect: Vec<String>,
    }

    fn rejects(label: &'static str, manifest: impl Into<String>, expect: &[&str]) -> Case {
        Case {
            label,
            manifest: manifest.into(),
            expect: expect
                .iter()
                .map(|fragment| (*fragment).to_owned())
                .collect(),
        }
    }

    fn accepts(label: &'static str, manifest: impl Into<String>) -> Case {
        rejects(label, manifest, &[])
    }

    fn check(cases: Vec<Case>) {
        for case in cases {
            let manifest: TaskManifest = toml::from_str(&case.manifest)
                .unwrap_or_else(|error| panic!("{}: parse manifest: {error}", case.label));
            let result = manifest.validate(Path::new("/tmp/effigy.toml"));
            if case.expect.is_empty() {
                result.unwrap_or_else(|error| {
                    panic!("{}: expected a valid manifest, got: {error}", case.label)
                });
                continue;
            }
            let detail = match result {
                Ok(_) => panic!("{}: expected a validation error", case.label),
                Err(error) => error.to_string(),
            };
            for fragment in &case.expect {
                assert!(
                    detail.contains(fragment.as_str()),
                    "{}: expected `{fragment}`, got: {detail}",
                    case.label
                );
            }
        }
    }

    const WEB: &str = "[containers.web]\nprimary_service = \"app\"\n\n";

    fn dns(body: &str) -> String {
        format!("{WEB}[containers.web.dns]\n{body}\n")
    }

    fn host_process(body: &str) -> String {
        format!("{WEB}[[containers.web.host_processes]]\n{body}\n")
    }

    fn listener(body: &str) -> String {
        host_process(&format!(
            "name = \"frontend\"\nrun = \"exec ./start-frontend\"\n\n[containers.web.host_processes.listener]\n{body}"
        ))
    }

    #[test]
    fn dns_declarations_are_validated() {
        check(vec![
            rejects(
                "defaults declare service and target_host",
                dns(
                    "domains = [\"a.test\"]\ndomain_defaults = { service = \"tunnel\", target_host = \"127.0.0.1:8080\" }",
                ),
                &["declares both `service` and `target_host`"],
            ),
            rejects(
                "route declares service and target_host",
                dns(
                    "routes = [{ domain = \"a.test\", service = \"tunnel\", target_host = \"127.0.0.1:8080\" }]",
                ),
                &["declares both `service` and `target_host`"],
            ),
            rejects(
                "target_host without a port",
                dns("routes = [{ domain = \"a.test\", target_host = \"127.0.0.1\" }]"),
                &["must be in `host:port` form"],
            ),
            rejects(
                "target_host port above u16",
                dns("routes = [{ domain = \"a.test\", target_host = \"127.0.0.1:99999\" }]"),
                &["does not parse as u16"],
            ),
            rejects(
                "single-label base_domain",
                dns("base_domain = \"localhost\""),
                &["base_domain must contain at least two labels"],
            ),
            rejects(
                "route domain with path characters",
                dns("routes = [{ domain = \"../escape\", target_host = \"127.0.0.1:8080\" }]"),
                &["contains an empty label"],
            ),
            rejects(
                "sugar domain with a leading dash label",
                dns(
                    "domains = [\"-bad.example.test\"]\ndomain_defaults = { tls = true, target_host = \"127.0.0.1:8080\" }",
                ),
                &["starts or ends with `-`"],
            ),
            accepts(
                "valid target_host",
                dns(
                    "base_domain = \"acme.test\"\ndomains = [\"a.test\"]\ndomain_defaults = { tls = true, target_host = \"127.0.0.1:8080\" }",
                ),
            ),
        ]);
    }

    #[test]
    fn host_process_declarations_are_validated() {
        let cycle = host_process(
            "name = \"one\"\nrun = \"exec ./one\"\ndepends_on = [\"two\"]\n\n[containers.web.host_processes.listener]\nbind = \"127.0.0.1:0\"\nreadiness = { path = \"/health\" }\nroute = { domain = \"one.example.test\" }\n\n[[containers.web.host_processes]]\nname = \"two\"\nrun = \"exec ./two\"\ndepends_on = [\"one\"]\n\n[containers.web.host_processes.listener]\nbind = \"127.0.0.1:0\"\nreadiness = { path = \"/health\" }\nroute = { domain = \"two.example.test\" }",
        );
        check(vec![
            rejects(
                "empty name",
                host_process("name = \"\"\nrun = \"echo ok\""),
                &["name is empty"],
            ),
            rejects(
                "name with bad characters",
                host_process("name = \"tunnel/bad\"\nrun = \"echo ok\""),
                &["must contain only ASCII letters"],
            ),
            rejects(
                "duplicate name",
                format!(
                    "{}{}",
                    host_process("name = \"tunnel\"\nrun = \"echo ok\""),
                    "[[containers.web.host_processes]]\nname = \"tunnel\"\nrun = \"echo ok\"\n"
                ),
                &["duplicate name"],
            ),
            rejects(
                "empty run",
                host_process("name = \"tunnel\"\nrun = \"   \""),
                &["run is empty"],
            ),
            rejects(
                "unknown shutdown signal",
                host_process("name = \"tunnel\"\nrun = \"echo ok\"\nshutdown_signal = \"SIGUSR2\""),
                &["must be one of"],
            ),
            rejects(
                "listener bound off loopback",
                listener(
                    "bind = \"0.0.0.0:4173\"\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health\"\n\n[containers.web.host_processes.listener.route]\ndomain = \"frontend.example.test\"",
                ),
                &["unprivileged loopback address"],
            ),
            rejects(
                "listener readiness path is not an HTTP path",
                listener(
                    "bind = \"127.0.0.1:4173\"\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health status=200\"\n\n[containers.web.host_processes.listener.route]\ndomain = \"frontend.example.test\"",
                ),
                &["absolute HTTP path"],
            ),
            rejects(
                "listener readiness timeout above the bound",
                listener(
                    "bind = \"127.0.0.1:4173\"\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health\"\ntimeout_secs = 3601\n\n[containers.web.host_processes.listener.route]\ndomain = \"frontend.example.test\"",
                ),
                &["timeout_secs from 1 through 3600"],
            ),
            rejects("listener dependency cycle", cycle, &["dependency cycle"]),
            accepts(
                "full host process",
                host_process(
                    "name = \"tunnel\"\nrun = \"autossh -L 0.0.0.0:8080:127.0.0.1:80 bastion\"\nrestart = \"always\"\nrestart_delay_ms = 2500\nshutdown_signal = \"SIGTERM\"\nshutdown_grace_secs = 10",
                ),
            ),
            accepts(
                "dynamic listener bind, readiness and dependent process",
                format!(
                    "{}{}",
                    listener(
                        "bind = \"127.0.0.1:0\"\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 204\ntimeout_secs = 30\n\n[containers.web.host_processes.listener.route]\ndomain = \"frontend.example.test\"\ntls = true"
                    ),
                    "\n[[containers.web.host_processes]]\nname = \"consumer\"\nrun = \"exec ./consume\"\ndepends_on = [\"frontend\"]\n"
                ),
            ),
        ]);
    }

    #[test]
    fn host_process_secrets_accepts_only_required() {
        let process = |secrets: &str| {
            toml::from_str::<crate::ManifestContainerHostProcess>(&format!(
                "name = \"api\"\nrun = \"serve\"\n{secrets}"
            ))
        };
        assert_eq!(process("").unwrap().secrets, None);
        assert_eq!(
            process("secrets = \"required\"").unwrap().secrets,
            Some(crate::ManifestTaskSecretsMode::Required)
        );
        for other in ["\"optional\"", "\"\"", "true", "[\"database_url\"]"] {
            assert!(process(&format!("secrets = {other}")).is_err(), "{other}");
        }
    }

    fn valid_pair() -> String {
        r#"
[containers]
default = "dev"

[containers.dev]
primary_service = "app"

[containers.dev.services.db]
catalog = "postgres"

[containers.hybrid]
primary_service = "app"
data_from = "dev"

[containers.hybrid.services.db]
catalog = "postgres"
"#
        .to_owned()
    }

    #[test]
    fn container_data_from_declarations_are_validated() {
        check(vec![
            accepts("valid data_from pair", valid_pair()),
            rejects(
                "unknown data_from target lists the available names",
                valid_pair().replace("data_from = \"dev\"", "data_from = \"missing\""),
                &["unknown container environment", "`dev`"],
            ),
            rejects(
                "data_from names the environment itself",
                valid_pair().replace("data_from = \"dev\"", "data_from = \"hybrid\""),
                &["cannot name the environment itself"],
            ),
            rejects(
                "chained data_from",
                format!(
                    "{}\n[containers.chain]\nprimary_service = \"app\"\ndata_from = \"hybrid\"\n\n[containers.chain.services.db]\ncatalog = \"postgres\"\n",
                    valid_pair()
                ),
                &["would chain through"],
            ),
            // Both environments resolve to the same effective driver, so the
            // explicit declaration stays valid. Only `ManifestContainerDriver`
            // variants that can diverge can produce a mismatch refusal.
            accepts(
                "explicit matching driver",
                valid_pair().replace(
                    "[containers.hybrid]\nprimary_service",
                    "[containers.hybrid]\ndriver = \"colima\"\nprimary_service",
                ),
            ),
            rejects(
                "blank data_from",
                valid_pair().replace("data_from = \"dev\"", "data_from = \" \""),
                &["must name another container environment"],
            ),
            rejects(
                "data_from with share_runtime_identity",
                valid_pair().replace(
                    "[containers.hybrid]\nprimary_service = \"app\"",
                    "[containers.hybrid]\nprimary_service = \"app\"\nshare_runtime_identity = true",
                ),
                &["share_runtime_identity"],
            ),
            rejects(
                "checkout_scoped_identity with share_runtime_identity",
                valid_pair().replace(
                    "[containers.dev]\nprimary_service = \"app\"",
                    "[containers.dev]\nprimary_service = \"app\"\nshare_runtime_identity = true\ncheckout_scoped_identity = true",
                ),
                &["checkout_scoped_identity", "share_runtime_identity"],
            ),
            rejects(
                "same-name services with different catalogs",
                valid_pair().replace(
                    "[containers.hybrid.services.db]\ncatalog = \"postgres\"",
                    "[containers.hybrid.services.db]\ncatalog = \"mariadb\"",
                ),
                &["cannot reconcile service `db`"],
            ),
        ]);
    }

    fn described(description: &str) -> String {
        format!("[tasks.demo]\ndescription = \"{description}\"\nrun = \"printf demo\"\n")
    }

    #[test]
    fn task_descriptions_are_validated() {
        let too_long = "x".repeat(TASK_DESCRIPTION_MAX_CHARS + 1);
        let length_and_limit = format!(
            "{} characters; keep it to {} or fewer",
            TASK_DESCRIPTION_MAX_CHARS + 1,
            TASK_DESCRIPTION_MAX_CHARS
        );
        check(vec![
            rejects(
                "empty description names the fix",
                described("   "),
                &[
                    "task `demo` description",
                    "remove the key or write one line of context",
                ],
            ),
            rejects(
                "multi-line description names the rule",
                described("first line\\nsecond line"),
                &["must be a single line"],
            ),
            rejects(
                "description over the limit names the length and limit",
                described(&too_long),
                &[&length_and_limit],
            ),
            accepts(
                "description at the limit, in multi-byte characters",
                described(&"é".repeat(TASK_DESCRIPTION_MAX_CHARS)),
            ),
        ]);
    }

    #[test]
    fn a_description_at_the_limit_is_kept_verbatim() {
        let at_limit = "é".repeat(TASK_DESCRIPTION_MAX_CHARS);
        let manifest: TaskManifest = toml::from_str(&described(&at_limit)).expect("parse manifest");
        assert_eq!(
            manifest.tasks["demo"].description.as_deref(),
            Some(at_limit.as_str())
        );
    }
}

/// Deserialize and canonicalize a platform requirement using Barge's grammar.
pub(crate) fn deserialize_platform<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    use serde::Deserialize;
    let value = Option::<String>::deserialize(deserializer)?;
    value
        .map(|value| {
            ManifestTaskPlatform::parse(&value)
                .map(|platform| platform.to_string())
                .map_err(serde::de::Error::custom)
        })
        .transpose()
}

/// Parse a manifest platform value, using Barge's local requirement when omitted.
pub fn parse_platform_requirement(value: Option<&str>) -> ManifestTaskPlatform {
    value
        .map(|value| {
            ManifestTaskPlatform::parse(value)
                .expect("platform was validated during deserialization")
        })
        .unwrap_or_default()
}
