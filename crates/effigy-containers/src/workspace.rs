use std::ffi::OsStr;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};

use effigy_manifest::{
    LibraryMount, ManifestContainerConfig, ManifestSystemMount, ManifestSystemMountSpec,
    ManifestSystemMountTable, ManifestWorkspaceConfig,
};

use crate::{ContainerPolicyError, EffectiveContainerPolicy};

mod compose_rewrite;
pub(crate) use compose_rewrite::{compact_named_volume_name, merge_volume_definition};
mod data_volumes;
pub(crate) use data_volumes::{prove_workspace_data_volumes, WorkspaceDataVolume};
mod host_integration;
mod isolation;
mod library_mounts;
mod ownership;
#[cfg(test)]
use compose_rewrite::inject_workspace_service_environment;
use compose_rewrite::rewrite_workspace_mounts_for_direct_compose;
pub(crate) use compose_rewrite::{map_compose_paths, normalize_runtime_rewrite_paths};
#[cfg(test)]
pub(crate) use host_integration::SHARED_COMPOSER_HOME_VOLUME_SOURCE;
pub(crate) use host_integration::{
    build_host_composer_home_mount, build_host_git_config_mount, build_host_root_ca_mounts,
    build_host_ssh_agent_mount, build_host_ssh_config_mount, build_host_ssh_dir_mount,
    build_host_ssh_known_hosts_mount, build_shared_composer_cache_mount,
    build_shared_composer_home_mount, build_workspace_runtime_environment,
    load_workspace_catalog_capabilities,
};
#[cfg(test)]
pub(crate) use host_integration::{
    with_test_host_composer_home, with_test_host_home, with_test_host_mkcert_root_ca,
    with_test_host_ssh_agent_socket, WorkspaceCatalogCapabilities,
};
use host_integration::{PHP_FPM_COMPOSER_CACHE_TARGET, PHP_FPM_COMPOSER_HOME_TARGET};
use isolation::build_isolation_mounts;
use library_mounts::build_library_mounts;

/// Resolve the operator workspace belonging to a selected container.
///
/// A named container may belong to any declared system/workspace. Aliases must
/// resolve to identical effective configurations: a container name cannot carry
/// the selection needed to distinguish conflicting mounts or identities.
/// Catalog users alone never declare an operator workspace.
///
/// Returns a policy error for conflicting declarations or unresolved bindings.
pub fn resolve_operator_workspace_for_container(
    manifest: &effigy_manifest::TaskManifest,
    requested_container: Option<&str>,
) -> Result<Option<ManifestWorkspaceConfig>, ContainerPolicyError> {
    use effigy_manifest::{
        ManifestTask, ManifestWorkspaceContainerRef, ResolvedTaskExecutionBinding,
        ResolvedWorkspaceContainer,
    };
    let resolve = |task: &ManifestTask| {
        effigy_manifest::resolve_task_execution_binding_from_parts(
            None,
            manifest.systems.as_ref(),
            manifest.containers.as_ref(),
            "container",
            task,
        )
        .map_err(|error| ContainerPolicyError::TaskInvocation(error.to_string()))
    };
    let requested = match requested_container {
        Some(name) => name.to_owned(),
        None => match resolve(&ManifestTask::default())? {
            Some(ResolvedTaskExecutionBinding::Workspace(binding)) => match binding.container {
                Some(ResolvedWorkspaceContainer::Named(name)) => name,
                _ => return Ok(None),
            },
            _ => return Ok(None),
        },
    };
    let Some(systems) = manifest.systems.as_ref() else {
        return Ok(None);
    };
    let mut selected: Option<(String, ManifestWorkspaceConfig)> = None;
    for (system_name, system) in &systems.systems {
        let mut workspaces = system.workspaces.keys().cloned().collect::<Vec<_>>();
        if workspaces.is_empty() {
            if system.container.is_none()
                && manifest
                    .containers
                    .as_ref()
                    .and_then(|c| c.default.as_ref())
                    .is_none()
            {
                continue;
            }
            workspaces.push("default".to_owned());
        }
        for workspace in workspaces {
            let task = ManifestTask {
                system: Some(system_name.clone()),
                workspace: Some(workspace.clone()),
                ..Default::default()
            };
            let Some(ResolvedTaskExecutionBinding::Workspace(binding)) = resolve(&task)? else {
                continue;
            };
            if !matches!(binding.container.as_ref(), Some(ResolvedWorkspaceContainer::Named(name)) if name == &requested)
            {
                continue;
            }
            let label = format!("{system_name}/{workspace}");
            let mut config = binding.workspace_config;
            // Omitted and explicit references to the same resolved container
            // have identical meaning; compare the remaining effective fields.
            config.container = Some(ManifestWorkspaceContainerRef::Named(requested.clone()));
            if let Some((previous, existing)) = &selected {
                if existing != &config {
                    return Err(ContainerPolicyError::TaskInvocation(format!(
                        "container `{requested}` has conflicting operator workspaces `{previous}` and `{label}`; \
                         give them distinct container names or identical workspace configurations, then run \
                         `effigy container up` on the host to re-prepare the workspace"
                    )));
                }
            } else {
                selected = Some((label, config));
            }
        }
    }
    Ok(selected.map(|(_, config)| config))
}

#[derive(Clone, Copy)]
pub(crate) struct WorkspaceComposeRewrite<'a> {
    pub(crate) repo_root: &'a Path,
    pub(crate) container_name: &'a str,
    pub(crate) config: &'a ManifestContainerConfig,
    pub(crate) workspace: &'a ManifestWorkspaceConfig,
    pub(crate) working_dir: &'a Path,
    pub(crate) primary_service: &'a str,
    pub(crate) library_mounts: &'a [LibraryMount],
    pub(crate) managed_volumes: &'a [effigy_catalog::volumes::ManagedVolume],
    pub(crate) data_volumes: &'a std::collections::BTreeMap<String, WorkspaceDataVolume>,
}

/// What rewriting the workspace mounts into Compose inputs learned.
pub(crate) struct MaterializedWorkspaceMounts {
    /// The extra mounts the render included or skipped.
    pub(crate) decisions: Vec<WorkspaceExtraMountDecision>,
    /// The names Compose ends up using for the host-shared named volumes.
    pub(crate) host_shared_volumes: std::collections::BTreeSet<String>,
    /// The Effigy-managed cache directories the render binds.
    pub(crate) shared_cache_dirs: std::collections::BTreeSet<PathBuf>,
}

/// The honored mount decisions, the host-shared volume names Compose ends up
/// using, and the shared cache directories the render binds.
pub(crate) fn materialize_runtime_workspace_mount_rewrite(
    request: WorkspaceComposeRewrite<'_>,
    compose_files: &mut [PathBuf],
    record_optional_extra_mount_decisions: bool,
    draft: &mut crate::policy::render::Draft,
) -> Result<MaterializedWorkspaceMounts, ContainerPolicyError> {
    if compose_files.is_empty() {
        return Ok(MaterializedWorkspaceMounts {
            decisions: Vec::new(),
            host_shared_volumes: std::collections::BTreeSet::new(),
            shared_cache_dirs: std::collections::BTreeSet::new(),
        });
    }
    // Every file Compose is handed is rewritten and validated, not only the
    // first: a later overlay replaces entries at the same guest target.
    let rewrite = rewrite_workspace_mounts_for_direct_compose(
        request,
        compose_files,
        record_optional_extra_mount_decisions,
        draft,
    )?;
    let rewritten = rewrite.paths;
    if rewritten.len() != compose_files.len() {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "workspace mount rewrite produced {} file(s) for {} Compose input(s); \
             every input must be rewritten so an overlay cannot bypass mount isolation",
            rewritten.len(),
            compose_files.len(),
        )));
    }
    compose_files.clone_from_slice(&rewritten);
    Ok(MaterializedWorkspaceMounts {
        decisions: rewrite.decisions,
        host_shared_volumes: rewrite.host_shared_volumes,
        shared_cache_dirs: rewrite.shared_cache_dirs,
    })
}

pub use ownership::{
    load_workspace_ownership_plan, rust_cache_kind, WorkspaceMountKind, WorkspaceOwnershipPlan,
    WorkspaceOwnershipTarget, WorkspaceRepairAuthority, WorkspaceRustCacheKind,
};

pub fn load_workspace_ownership_targets(
    policy: &EffectiveContainerPolicy,
) -> Result<Vec<String>, ContainerPolicyError> {
    Ok(load_workspace_ownership_plan(policy)?.owned_disposable_paths())
}

#[derive(Debug, Clone)]
pub(crate) struct RenderedWorkspaceMount {
    target: String,
    rendered: String,
    source: Option<PathBuf>,
    named_volume: Option<String>,
    named_volume_owner: NamedVolumeOwner,
    /// The Effigy-managed cache directory under `<effigy_home>/shared/` this
    /// mount binds. Prepare creates it before Compose runs.
    shared_cache_dir: Option<PathBuf>,
}

/// Who owns a named volume a workspace mount introduces.
///
/// A rendered mount carries this classification into the policy's render
/// metadata, so volume ownership never has to re-derive it from a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NamedVolumeOwner {
    /// This checkout created it: ownership is verified before reuse, and a
    /// reset may repair or remove it.
    Checkout,
    /// The host machine shares one copy with every checkout. Effigy mounts it
    /// and never verifies, adopts, relabels or removes it as checkout data.
    HostShared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceExtraMountDecisionKind {
    IncludedInComposeSpec,
    SkippedSourceAbsent,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WorkspaceExtraMountDecision {
    pub source: String,
    pub target: String,
    pub decision: WorkspaceExtraMountDecisionKind,
}

struct ParsedWorkspaceExtraMount {
    mount: Option<RenderedWorkspaceMount>,
    decision: Option<WorkspaceExtraMountDecision>,
}

fn build_workspace_runtime_mounts(
    request: WorkspaceComposeRewrite<'_>,
    record_optional_extra_mount_decisions: bool,
) -> Result<
    (
        Vec<RenderedWorkspaceMount>,
        Vec<WorkspaceExtraMountDecision>,
    ),
    ContainerPolicyError,
> {
    let WorkspaceComposeRewrite {
        repo_root,
        container_name,
        config,
        workspace,
        working_dir,
        primary_service,
        library_mounts,
        ..
    } = request;
    let workspace_root = working_dir.parent().ok_or_else(|| {
        ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` workspace exec working dir `{}` must have a parent directory",
            working_dir.display()
        ))
    })?;
    let canonical_repo_root =
        repo_root
            .canonicalize()
            .map_err(|error| ContainerPolicyError::Read {
                path: repo_root.to_path_buf(),
                error,
            })?;
    let mut mounts = vec![RenderedWorkspaceMount {
        target: working_dir.display().to_string(),
        rendered: format!(
            "{}:{}",
            canonical_repo_root.display(),
            working_dir.display()
        ),
        source: Some(canonical_repo_root.clone()),
        named_volume: None,
        named_volume_owner: NamedVolumeOwner::Checkout,
        shared_cache_dir: None,
    }];
    mounts.extend(build_worktree_git_mounts(&canonical_repo_root));
    let catalog_capabilities =
        load_workspace_catalog_capabilities(repo_root, config, primary_service)?;
    let mut extra_mount_decisions = Vec::new();
    // Guest targets the workspace's own `mounts` declare. A declared mount takes
    // precedence over a legacy php-fpm default at the same target, so the
    // declarative shared mounts can replace those defaults without a duplicate
    // guest mount.
    let mut declared_targets = std::collections::BTreeSet::new();
    for mount in &workspace.mounts {
        let parsed = parse_workspace_extra_mount(repo_root, container_name, workspace_root, mount)?;
        if let Some(mount) = parsed.mount {
            if let Ok(target) = normalize_guest_target(container_name, &mount.target) {
                declared_targets.insert(target);
            }
            mounts.push(mount);
        }
        if record_optional_extra_mount_decisions {
            if let Some(decision) = parsed.decision {
                extra_mount_decisions.push(decision);
            }
        }
    }
    mounts.extend(build_library_mounts(container_name, library_mounts)?);
    mounts.extend(build_isolation_mounts(
        repo_root,
        container_name,
        workspace,
        &mounts,
    )?);
    // Legacy php-fpm Composer defaults. Each yields to a declared mount at its
    // guest target; retiring them is a later phase, once bundles declare theirs.
    if !declared_targets.contains(PHP_FPM_COMPOSER_HOME_TARGET) {
        if let Some(mount) = build_host_composer_home_mount(config, primary_service)? {
            mounts.push(mount);
        } else if let Some(mount) = build_shared_composer_home_mount(config, primary_service)? {
            mounts.push(mount);
        }
    }
    if !declared_targets.contains(PHP_FPM_COMPOSER_CACHE_TARGET) {
        if let Some(mount) = build_shared_composer_cache_mount(config, primary_service)? {
            mounts.push(mount);
        }
    }
    if let Some(mount) = build_host_git_config_mount(config, primary_service, catalog_capabilities)
    {
        mounts.push(mount);
    }
    if let Some(mount) = build_host_ssh_dir_mount(config, primary_service, catalog_capabilities) {
        mounts.push(mount);
    } else {
        if let Some(mount) =
            build_host_ssh_known_hosts_mount(config, primary_service, catalog_capabilities)
        {
            mounts.push(mount);
        }
        if let Some(mount) =
            build_host_ssh_config_mount(config, primary_service, catalog_capabilities)
        {
            mounts.push(mount);
        }
    }
    if let Some(mount) = build_host_ssh_agent_mount(config, primary_service, catalog_capabilities) {
        mounts.push(mount);
    }
    mounts.extend(build_host_root_ca_mounts(
        config,
        primary_service,
        catalog_capabilities,
    ));
    // Masks go last so they win over every earlier mount that overlaps them,
    // including a workspace `mounts` entry nested under a masked path.
    mounts.extend(build_guest_mask_mounts(
        container_name,
        &canonical_repo_root,
        working_dir,
    ));
    enforce_guest_mount_isolation(container_name, &canonical_repo_root, working_dir, &mounts)?;
    Ok((mounts, extra_mount_decisions))
}

/// Checkout paths a container-mode guest never sees: the checkout runtime
/// store, and the private vault with its previous generation and key wraps
/// (contract 052 §7.3 families 1 and 10-11, §8.2).
///
/// The checkout itself is bind-mounted so ordinary source edits and task
/// outputs stay workspace files. These two families are host records, so each
/// is covered by its own empty read-only mount.
const GUEST_MASKED_CHECKOUT_PATHS: [&str; 2] = [".effigy/state", ".effigy/secrets"];

/// The guest's own store inside the container (§8.2, §8.3). It never comes
/// from a host mount: Prepare publishes into it and a host mount would let a
/// checkout shadow the context, the pinned executable or a capability.
const GUEST_PRIVATE_ROOT: &str = "/run/effigy";

/// The one guest path under [`GUEST_PRIVATE_ROOT`] that a `runtime-files`
/// secrets mount may target (§8.2). Other descendants (`/run/effigy/bin`,
/// `/run/effigy/context`, `/run/effigy/context.json`, etc.) stay reserved for
/// Effigy's guest runtime.
pub(super) const GUEST_RUNTIME_SECRETS_TARGET: &str = "/run/effigy/secrets";

/// Empty read-only masks over the host-only checkout families (§8.2).
///
/// The named volumes are declared in the generated Compose file with fixed
/// names, so a service that is recreated over a retained volume still finds it
/// empty and always mounts it read-only. Nothing writes to them, so they stay
/// empty across reconciles.
fn build_guest_mask_mounts(
    container_name: &str,
    canonical_repo_root: &Path,
    working_dir: &Path,
) -> Vec<RenderedWorkspaceMount> {
    GUEST_MASKED_CHECKOUT_PATHS
        .iter()
        .map(|relative| {
            let target = working_dir.join(relative).display().to_string();
            let volume_name = guest_mask_volume_name(container_name, canonical_repo_root, relative);
            RenderedWorkspaceMount {
                target: target.clone(),
                rendered: format!("{volume_name}:{target}:ro"),
                source: None,
                named_volume: Some(volume_name),
                named_volume_owner: NamedVolumeOwner::Checkout,
                shared_cache_dir: None,
            }
        })
        .collect()
}

fn guest_mask_volume_name(
    container_name: &str,
    canonical_repo_root: &Path,
    relative: &str,
) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    container_name.hash(&mut hasher);
    canonical_repo_root.hash(&mut hasher);
    relative.hash(&mut hasher);
    format!("efi-mask-{:016x}", hasher.finish())
}

/// Whether a guest mount target is one of the host state masks. The rewrite
/// keeps these last, so no retained Compose entry can be applied over them.
pub(crate) fn is_guest_mask_target(target: &str, working_dir: &Path) -> bool {
    GUEST_MASKED_CHECKOUT_PATHS
        .iter()
        .any(|relative| target == working_dir.join(relative).display().to_string())
}

/// The host paths a workspace container must never be given, whatever the
/// mount's guest target is (§7.3 families 1, 3 and 10-12).
fn guest_protected_host_paths(canonical_repo_root: &Path) -> Vec<PathBuf> {
    let mut protected = GUEST_MASKED_CHECKOUT_PATHS
        .iter()
        .map(|relative| canonical_repo_root.join(relative))
        .collect::<Vec<_>>();
    if let Some(home) = crate::effigy_home() {
        // The machine store, the gateway's certificates and sockets, and the
        // machine preferences. Shared caches (`~/.effigy/shared`) are derived
        // data a workspace legitimately mounts, so the whole home is not
        // refused here; mounting it elsewhere is refused by the ancestor rule.
        protected.push(home.join("state"));
        protected.push(home.join("gateway"));
        protected.push(home.join("config.toml"));
    }
    protected
}

fn path_is_within(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

/// One effective mount, as Compose will apply it.
struct EffectiveMount {
    target: String,
    /// A host path, when this mount binds one.
    source: Option<PathBuf>,
    read_only: bool,
}

struct ExpectedRuntimeSecretMount {
    source: PathBuf,
    target: String,
}

/// Resolve existing ancestors even when the final staging directory does not exist.
fn resolve_mount_source(path: &Path) -> Option<PathBuf> {
    if let Ok(resolved) = path.canonicalize() {
        return Some(resolved);
    }
    let name = path.file_name()?;
    let joined = resolve_mount_source(path.parent()?)?.join(name);
    // Reject dangling symlinks (or unreadable entries) at missing leaves so
    // they cannot slip past the lexical fallback.
    match std::fs::symlink_metadata(&joined) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(joined),
        _ => None,
    }
}

/// The values Compose interpolates a service mount with, plus the host paths a
/// bind-backed named volume names.
///
/// Compose expands `${NAME}` in a mount entry before it parses it and resolves
/// a named volume's `driver_opts.device` at mount time. Both can turn an entry
/// that looks harmless into a bind of a host state root, so the isolation check
/// reads exactly those two inputs here.
pub(crate) struct ComposeMountContext {
    env: Result<std::collections::BTreeMap<String, String>, String>,
    named_binds: std::collections::BTreeMap<String, NamedVolumeSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NamedVolumeSource {
    Managed,
    Host(PathBuf),
    /// A named volume whose driver the host cannot resolve to a host path. It
    /// stays refused rather than assumed harmless.
    Unprovable(String),
}

impl ComposeMountContext {
    /// Read the interpolation inputs for one rendered Compose document: the
    /// project `.env` beside the compose file, then the process environment
    /// (Compose's own order), and the document's `volumes:` driver options.
    pub(crate) fn read(
        compose_dir: &Path,
        document_volumes: Option<&serde_yaml::Value>,
        managed_volumes: &[effigy_catalog::volumes::ManagedVolume],
    ) -> Self {
        let env = read_compose_env_file(compose_dir).map(|mut env| {
            for (name, value) in std::env::vars_os() {
                if let (Some(name), Some(value)) = (name.to_str(), value.to_str()) {
                    env.insert(name.to_owned(), value.to_owned());
                }
            }
            env
        });
        let mut context = Self {
            named_binds: std::collections::BTreeMap::new(),
            env,
        };
        context.named_binds = read_named_volume_bind_sources(
            document_volumes,
            &context,
            compose_dir,
            managed_volumes,
        );
        context
    }

    pub(crate) fn include_workspace_volumes(&mut self, mounts: &[RenderedWorkspaceMount]) {
        for name in mounts
            .iter()
            .filter_map(|mount| mount.named_volume.as_ref())
        {
            // A source declaration of the same name still needs verification:
            // injection does not replace its driver or external configuration.
            self.named_binds
                .entry(name.clone())
                .or_insert(NamedVolumeSource::Managed);
        }
    }

    // The caller has checked the generated declaration and all Compose inputs.
    // The selected backend still has to prove the source before any mount.
    fn include_borrowed_data_volumes(
        &mut self,
        data_volumes: &std::collections::BTreeMap<String, WorkspaceDataVolume>,
    ) {
        for (name, volume) in data_volumes {
            if volume.borrowed && volume.mounted {
                self.named_binds
                    .insert(name.clone(), NamedVolumeSource::Managed);
            }
        }
    }

    fn expand(&self, value: &str) -> Result<String, String> {
        if !value.contains('$') {
            return Ok(value.to_owned());
        }
        expand_compose_interpolation(value, self.env.as_ref().map_err(Clone::clone)?)
    }
}

/// Accept the literal subset whose meaning is identical to Compose's dotenv
/// reader. An unsupported line poisons interpolation rather than silently
/// omitting a variable or guessing how Compose will expand it.
fn read_compose_env_file(
    compose_dir: &Path,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let mut env = std::collections::BTreeMap::new();
    for name in ["COMPOSE_ENV_FILES", "COMPOSE_DISABLE_ENV_FILE"] {
        if std::env::var_os(name).is_some() {
            return Err(format!(
                "{name} changes Compose environment loading; mount interpolation is unprovable"
            ));
        }
    }
    let raw = match std::fs::read_to_string(compose_dir.join(".env")) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(env),
        Err(error) => return Err(format!("cannot read Compose .env: {error}")),
    };
    for (index, line) in raw.lines().enumerate() {
        let line = line.trim_matches([' ', '\t', '\r']);
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let unsupported = || {
            format!("Compose .env line {} is not a provable literal assignment; use simple NAME=value literals for mount interpolation", index + 1)
        };
        if line
            .chars()
            .any(|c| (c.is_control() && c != '\t') || (c.is_whitespace() && c != ' ' && c != '\t'))
        {
            return Err(unsupported());
        }
        let (name, raw_value) = line.split_once('=').ok_or_else(unsupported)?;
        let name = name.trim_matches([' ', '\t']);
        if name.is_empty()
            || !name.bytes().enumerate().all(|(index, byte)| {
                byte.is_ascii_alphabetic() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
            })
            || env.contains_key(name)
            || matches!(name, "COMPOSE_ENV_FILES" | "COMPOSE_DISABLE_ENV_FILE")
        {
            return Err(unsupported());
        }
        let raw_value = raw_value.trim_matches([' ', '\t']);
        let value = if let Some(quote) = raw_value.chars().next().filter(|c| "\"'".contains(*c)) {
            let quoted = &raw_value[1..];
            let close = quoted.find(quote).ok_or_else(unsupported)?;
            let value = &quoted[..close];
            let suffix = quoted[close + 1..].trim_matches([' ', '\t']);
            if !suffix.is_empty() && !suffix.starts_with('#') {
                return Err(unsupported());
            }
            if value.contains('\\') || (quote == '"' && value.contains('$')) {
                return Err(unsupported());
            }
            value
        } else {
            let comment = raw_value.char_indices().find_map(|(index, c)| {
                (c == '#' && (index == 0 || raw_value[..index].ends_with([' ', '\t'])))
                    .then_some(index)
            });
            let value =
                raw_value[..comment.unwrap_or(raw_value.len())].trim_end_matches([' ', '\t']);
            if value.contains(['$', '\\', '\'', '"']) {
                return Err(unsupported());
            }
            value
        };
        env.insert(name.to_owned(), value.to_owned());
    }
    Ok(env)
}

/// Resolve Compose interpolation: `$NAME`, `${NAME}`, `${NAME:-default}`,
/// `${NAME-default}`, `${NAME:?message}` and `${NAME:+alternate}`.
///
/// An unset name without a default, or a form this reader does not implement,
/// is an error so the caller refuses an entry it cannot prove safe.
fn expand_compose_interpolation(
    value: &str,
    env: &std::collections::BTreeMap<String, String>,
) -> Result<String, String> {
    let mut expanded = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(dollar) = rest.find('$') {
        expanded.push_str(&rest[..dollar]);
        let after = &rest[dollar + 1..];
        if let Some(stripped) = after.strip_prefix('$') {
            expanded.push('$');
            rest = stripped;
            continue;
        }
        if let Some(inner) = after.strip_prefix('{') {
            let Some(close) = inner.find('}') else {
                return Err(format!("unterminated interpolation in `{value}`"));
            };
            expanded.push_str(&expand_compose_braced(&inner[..close], env, value)?);
            rest = &inner[close + 1..];
            continue;
        }
        let name_len = after
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if name_len == 0 {
            expanded.push('$');
            rest = after;
            continue;
        }
        let name = &after[..name_len];
        let resolved = env
            .get(name)
            .ok_or_else(|| format!("`${{{name}}}` is unset in `{value}`"))?;
        expanded.push_str(resolved);
        rest = &after[name_len..];
    }
    expanded.push_str(rest);
    Ok(expanded)
}

fn expand_compose_braced(
    inner: &str,
    env: &std::collections::BTreeMap<String, String>,
    value: &str,
) -> Result<String, String> {
    if inner.contains(['$', '{']) {
        return Err(format!(
            "nested Compose interpolation is unprovable in `{value}`"
        ));
    }
    // Compose's forms, longest marker first so `:-` is not read as `-`.
    for marker in [":-", ":?", ":+", "-", "?", "+"] {
        let Some((name, argument)) = inner.split_once(marker) else {
            continue;
        };
        let name = name.trim();
        let set = env.get(name).filter(|value| !value.is_empty());
        return match marker {
            ":-" => Ok(set.cloned().unwrap_or_else(|| argument.to_owned())),
            "-" => Ok(env
                .get(name)
                .cloned()
                .unwrap_or_else(|| argument.to_owned())),
            ":?" => set
                .cloned()
                .ok_or_else(|| format!("`{name}` is unset in `{value}`: {argument}")),
            "?" => env
                .get(name)
                .cloned()
                .ok_or_else(|| format!("`{name}` is unset in `{value}`: {argument}")),
            ":+" => Ok(if set.is_some() {
                argument.to_owned()
            } else {
                String::new()
            }),
            _ => Ok(if env.contains_key(name) {
                argument.to_owned()
            } else {
                String::new()
            }),
        };
    }
    let name = inner.trim();
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(format!(
            "unsupported interpolation `${{{inner}}}` in `{value}`"
        ));
    }
    env.get(name)
        .cloned()
        .ok_or_else(|| format!("`${{{name}}}` is unset in `{value}`"))
}

/// Split one Compose short-form mount into its source and target. A single
/// component is an anonymous-volume target: Compose mounts an empty volume
/// there, so it carries no host path.
fn split_short_mount_source_and_target(raw: &str) -> Option<(&str, &str)> {
    let mut parts = raw.splitn(3, ':');
    let first = parts.next()?;
    match parts.next() {
        Some(target) if !target.trim().is_empty() => Some((first, target)),
        Some(_) => None,
        None => Some(("", first)),
    }
}

/// The host paths a document's bind-backed named volumes name.
fn read_named_volume_bind_sources(
    document_volumes: Option<&serde_yaml::Value>,
    context: &ComposeMountContext,
    compose_dir: &Path,
    managed_volumes: &[effigy_catalog::volumes::ManagedVolume],
) -> std::collections::BTreeMap<String, NamedVolumeSource> {
    let mut sources = std::collections::BTreeMap::new();
    let Some(entries) = document_volumes.and_then(serde_yaml::Value::as_mapping) else {
        return sources;
    };
    for (name, entry) in entries {
        let Some(name) = name.as_str() else {
            continue;
        };
        if entry.is_null() {
            sources.insert(name.to_owned(), NamedVolumeSource::Managed);
            continue;
        }
        let owned = managed_volumes.iter().any(|volume| volume.name == name);
        let source = resolve_named_volume_source(entry, context, compose_dir, name, owned);
        sources.insert(
            name.to_owned(),
            source.unwrap_or_else(NamedVolumeSource::Unprovable),
        );
    }
    sources
}

fn resolve_named_volume_source(
    entry: &serde_yaml::Value,
    context: &ComposeMountContext,
    compose_dir: &Path,
    name: &str,
    catalog_owned: bool,
) -> Result<NamedVolumeSource, String> {
    let entry = entry.as_mapping().ok_or("unsupported volume definition")?;
    if entry
        .get("external")
        .is_some_and(|value| value.as_bool() != Some(false))
        || entry
            .get("name")
            .is_some_and(|alias| !catalog_owned || alias.as_str() != Some(name))
    {
        return Err(
            "external or explicitly named volumes require backend source inspection".to_owned(),
        );
    }
    let field = |field: &str| {
        entry
            .get(serde_yaml::Value::String(field.to_owned()))
            .and_then(serde_yaml::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let driver = field("driver").unwrap_or("local");
    if context.expand(driver)? != "local" {
        return Err("volume driver has no provable host source".to_owned());
    }
    let driver_opts = match entry.get(serde_yaml::Value::String("driver_opts".to_owned())) {
        None => return Ok(NamedVolumeSource::Managed),
        Some(value) => value
            .as_mapping()
            .ok_or("unsupported volume driver options")?,
    };
    if driver_opts.is_empty() {
        return Ok(NamedVolumeSource::Managed);
    }
    let option = |name: &str| {
        driver_opts
            .get(serde_yaml::Value::String(name.to_owned()))
            .and_then(serde_yaml::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    // Compose expands every scalar value before the driver interprets it.
    // Classifying raw driver/options text could hide a bind just as a raw
    // service source can hide the named volume that supplies it.
    let expand_option = |name| option(name).map(|value| context.expand(value)).transpose();
    let flags = expand_option("o")?;
    let volume_type = expand_option("type")?;
    let device = expand_option("device")?;
    let bind = flags
        .as_deref()
        .is_some_and(|value| value.split(',').any(|part| part == "bind"))
        || matches!(volume_type.as_deref(), Some("bind" | "none"));
    let device = device
        .as_deref()
        .ok_or("volume driver has no provable host device")?;
    if !bind {
        return Err("volume driver options have no provable host source".to_owned());
    }
    let resolved = if Path::new(device).is_absolute() {
        NamedVolumeSource::Host(PathBuf::from(device))
    } else if device.starts_with('.') {
        NamedVolumeSource::Host(compose_dir.join(device))
    } else {
        NamedVolumeSource::Unprovable("bind device has no provable absolute host path".to_owned())
    };
    Ok(resolved)
}

/// Refuse a mount that would hand the guest a host state root, expose a
/// protected checkout family outside the masked checkout mount, or shadow the
/// guest's own store (§8.1, §8.2, §8.10 R1).
///
/// `checkout_target` is the guest path the checkout is mounted at: the masks
/// cover the protected families inside that one mount, so only that mount may
/// carry them.
fn check_guest_mount(
    container_name: &str,
    protected: &[PathBuf],
    checkout_target: &str,
    mask_targets: &[String],
    mount: &EffectiveMount,
    expected_secret: Option<&ExpectedRuntimeSecretMount>,
) -> Result<(), ContainerPolicyError> {
    let target = Path::new(&mount.target);
    let allowed_secret = expected_secret.is_some_and(|expected| {
        mount.read_only
            && mount.target == GUEST_RUNTIME_SECRETS_TARGET
            && mount.target == expected.target
            && mount
                .source
                .as_deref()
                .and_then(resolve_mount_source)
                .as_ref()
                == Some(&expected.source)
    });
    if (path_is_within(target, Path::new(GUEST_PRIVATE_ROOT))
        || path_is_within(Path::new(GUEST_PRIVATE_ROOT), target))
        && !allowed_secret
    {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount target `{target}` overlaps the guest's own \
             store; a host mount cannot provide or shadow `{GUEST_PRIVATE_ROOT}`",
            target = mount.target,
        )));
    }
    // The state masks own their guest paths. Only the mask itself (an empty
    // named volume, no host path) may occupy one, so no bind and no retained
    // Compose entry can mount a host path over a masked family.
    if mount.source.is_some() && mask_targets.iter().any(|mask| mask == &mount.target) {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount `{source}` targets the masked checkout path \
             `{target}`; the host state mask owns that path and only an empty read-only mask \
             may occupy it",
            source = mount
                .source
                .as_ref()
                .map(|source| source.display().to_string())
                .unwrap_or_default(),
            target = mount.target,
        )));
    }
    let Some(source) = mount.source.as_ref() else {
        return Ok(());
    };
    let resolved_source = source
        .canonicalize()
        .unwrap_or_else(|_| source.to_path_buf());
    for root in protected {
        let root = root.canonicalize().unwrap_or_else(|_| root.clone());
        if path_is_within(&resolved_source, &root) {
            return Err(ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` mount source `{source}` is a host state root; \
                 the checkout store, the local vault and the machine state are host-only and \
                 never mount into a workspace container",
                source = source.display(),
            )));
        }
        // An ancestor of a protected family (`<checkout>/.effigy`, the home
        // directory above `~/.effigy`) carries it too. The one mount allowed to
        // carry the checkout's families is the checkout mount itself, where the
        // masks apply.
        if path_is_within(&root, &resolved_source) && mount.target != checkout_target {
            return Err(ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` mount source `{source}` contains a host state \
                 root and mounts it at `{target}`, outside the masked checkout mount \
                 `{checkout_target}`; host state never reaches another guest path",
                source = source.display(),
                target = mount.target,
            )));
        }
    }
    Ok(())
}

fn check_guest_mounts(
    container_name: &str,
    canonical_repo_root: &Path,
    working_dir: &Path,
    mounts: impl IntoIterator<Item = EffectiveMount>,
    expected_secret: Option<&ExpectedRuntimeSecretMount>,
) -> Result<(), ContainerPolicyError> {
    let protected = guest_protected_host_paths(canonical_repo_root);
    let checkout_target =
        normalize_guest_target(container_name, &working_dir.display().to_string())?;
    let mask_targets = guest_mask_targets(Path::new(&checkout_target));
    let mut targets = std::collections::BTreeSet::new();
    for mut mount in mounts {
        mount.target = normalize_guest_target(container_name, &mount.target)?;
        check_guest_mount(
            container_name,
            &protected,
            &checkout_target,
            &mask_targets,
            &mount,
            expected_secret,
        )?;
        // Two entries for one guest path is ambiguous: which source wins is a
        // backend detail, so an unprovable set is refused instead.
        if !targets.insert(mount.target.clone()) {
            return Err(ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` mounts two sources at guest path `{target}`; \
                 the effective mount set must name each path once",
                target = mount.target,
            )));
        }
    }
    Ok(())
}

/// Compare Linux guest destinations without depending on host filesystem
/// canonicalization. Parent traversal is refused; redundant separators and
/// current-directory components have one spelling for every isolation check.
fn normalize_guest_target(
    container_name: &str,
    target: &str,
) -> Result<String, ContainerPolicyError> {
    if !target.starts_with('/') || target.split('/').any(|part| part == "..") {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount target `{target}` must be an absolute guest path \
             without `..` traversal; write the destination directly before preparing the workspace"
        )));
    }
    let parts = target
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".");
    Ok(format!("/{}", parts.collect::<Vec<_>>().join("/")))
}

/// The guest paths the host state masks own, in the checkout's terms.
fn guest_mask_targets(working_dir: &Path) -> Vec<String> {
    GUEST_MASKED_CHECKOUT_PATHS
        .iter()
        .map(|relative| working_dir.join(relative).display().to_string())
        .collect()
}

/// Validate the mounts the workspace rewrite injects, before they are written.
fn enforce_guest_mount_isolation(
    container_name: &str,
    canonical_repo_root: &Path,
    working_dir: &Path,
    mounts: &[RenderedWorkspaceMount],
) -> Result<(), ContainerPolicyError> {
    check_guest_mounts(
        container_name,
        canonical_repo_root,
        working_dir,
        mounts.iter().map(|mount| EffectiveMount {
            target: mount.target.clone(),
            source: mount.source.clone(),
            read_only: false,
        }),
        None,
    )
}

/// Validate the complete effective service mount list, including entries the
/// source Compose file already declared, in both the short `source:target`
/// form and the long mapping form (§8.1, §8.2).
/// Validate the complete effective service mount list against the resolved
/// sources Compose will use: interpolation expanded, bind-backed named volumes
/// resolved through the document's `volumes:` driver options, short and long
/// forms alike (§8.1, §8.2).
/// Validate one file's effective mount list with its own document's named
/// volumes. Production rewrites read every Compose input, so the merged view
/// ([`enforce_effective_guest_volume_isolation_against`]) is what they use; this
/// entry point is the single-file proof seam.
#[cfg(test)]
pub(crate) fn enforce_effective_guest_volume_isolation(
    container_name: &str,
    canonical_repo_root: &Path,
    working_dir: &Path,
    compose_dir: &Path,
    document_volumes: Option<&serde_yaml::Value>,
    volumes: &[serde_yaml::Value],
) -> Result<(), ContainerPolicyError> {
    let context = ComposeMountContext::read(compose_dir, document_volumes, &[]);
    enforce_effective_guest_volume_isolation_against(
        container_name,
        canonical_repo_root,
        working_dir,
        compose_dir,
        &context,
        volumes,
        None,
    )
}

/// Validate one effective mount list against a mount context already read from
/// the complete Compose project, so every file's entries are resolved the way
/// Compose will resolve them.
fn enforce_effective_guest_volume_isolation_against(
    container_name: &str,
    canonical_repo_root: &Path,
    working_dir: &Path,
    compose_dir: &Path,
    context: &ComposeMountContext,
    volumes: &[serde_yaml::Value],
    expected_secret: Option<&ExpectedRuntimeSecretMount>,
) -> Result<(), ContainerPolicyError> {
    let mut mounts = Vec::with_capacity(volumes.len());
    for entry in volumes {
        mounts.push(effective_volume_mount(
            container_name,
            entry,
            compose_dir,
            context,
        )?);
    }
    check_guest_mounts(
        container_name,
        canonical_repo_root,
        working_dir,
        mounts,
        expected_secret,
    )
}

/// Read one Compose `volumes` entry as an effective mount, resolving the source
/// Compose will actually use.
///
/// A named volume, a tmpfs and a docker-managed volume carry no host path. A
/// bind-backed named volume does, through its `driver_opts`, so it is resolved
/// here; an entry whose source cannot be resolved is refused rather than
/// assumed harmless.
fn effective_volume_mount(
    container_name: &str,
    entry: &serde_yaml::Value,
    compose_dir: &Path,
    context: &ComposeMountContext,
) -> Result<EffectiveMount, ContainerPolicyError> {
    let unprovable = |detail: String| {
        ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` cannot prove the source of Compose mount `{detail}`; \
             write an absolute host path or remove the interpolation"
        ))
    };
    let named = |name: &str| match context.named_binds.get(name) {
        Some(NamedVolumeSource::Managed) => Ok(None),
        Some(NamedVolumeSource::Host(path)) => Ok(Some(path.clone())),
        Some(NamedVolumeSource::Unprovable(reason)) => {
            Err(unprovable(format!("{name}` ({reason})")))
        }
        None => Err(unprovable(format!(
            "{name}` has no inspectable volume definition"
        ))),
    };
    if let Some(raw) = entry.as_str() {
        // Compose interpolates the whole scalar before parsing it.
        let expanded = context.expand(raw).map_err(unprovable)?;
        let (source, target) = split_short_mount_source_and_target(&expanded)
            .ok_or_else(|| unprovable(format!("`{raw}` names no target")))?;
        let target = target.trim();
        if !target.starts_with('/') {
            return Err(unprovable(format!("`{raw}` names a relative target")));
        }
        let source = source.trim();
        if source.starts_with('~') {
            return Err(unprovable(
                "tilde expansion requires an absolute host path".to_owned(),
            ));
        }
        let host_source = if source.is_empty() {
            None
        } else if Path::new(source).is_absolute() {
            Some(PathBuf::from(source))
        } else if source.starts_with('.') || source.contains('/') {
            Some(compose_dir.join(source))
        } else {
            named(source)?
        };
        return Ok(EffectiveMount {
            target: target.to_owned(),
            source: host_source,
            read_only: expanded.splitn(3, ':').nth(2).is_some_and(|options| {
                let options: Vec<_> = options.split(',').map(str::trim).collect();
                options.contains(&"ro") && !options.contains(&"rw")
            }),
        });
    }
    let mapping = entry.as_mapping().ok_or_else(|| {
        unprovable("a Compose mount that is neither a string nor a mapping".to_owned())
    })?;
    let field = |name: &str| {
        mapping
            .get(serde_yaml::Value::String(name.to_owned()))
            .and_then(serde_yaml::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let kind = context
        .expand(field("type").unwrap_or("volume"))
        .map_err(unprovable)?;
    let described = format!(
        "a long-form {kind} mount from `{}`",
        field("source").unwrap_or("no source")
    );
    let target = field("target")
        .ok_or_else(|| unprovable(described.clone()))?
        .to_owned();
    let target = context.expand(&target).map_err(unprovable)?;
    let source = field("source")
        .map(|source| context.expand(source))
        .transpose()
        .map_err(unprovable)?;
    if source
        .as_deref()
        .is_some_and(|source| source.starts_with('~'))
    {
        return Err(unprovable(
            "tilde expansion requires an absolute host path".to_owned(),
        ));
    }
    let host_source = match kind.as_str() {
        "tmpfs" => None,
        "volume" => match source.as_deref() {
            Some(source) if Path::new(source).is_absolute() => Some(PathBuf::from(source)),
            Some(source) if source.starts_with('.') || source.contains('/') => {
                Some(compose_dir.join(source))
            }
            Some(source) => named(source)?,
            None => None,
        },
        "bind" => {
            let source = source.ok_or_else(|| unprovable(described.clone()))?;
            Some(if Path::new(&source).is_absolute() {
                PathBuf::from(source)
            } else {
                compose_dir.join(source)
            })
        }
        _ => {
            return Err(unprovable(format!(
                "{described} has an unsupported mount type"
            )))
        }
    };
    Ok(EffectiveMount {
        target,
        source: host_source,
        read_only: mapping
            .get(serde_yaml::Value::String("read_only".to_owned()))
            .and_then(serde_yaml::Value::as_bool)
            == Some(true),
    })
}

/// Expose the shared git directory behind a linked worktree checkout.
///
/// A linked worktree's `.git` is a file holding an absolute host path into the
/// primary checkout's `.git`. Bind-mounting only the repo root carries that
/// pointer into the container while its target does not exist there, so every
/// in-container `git` call fails with "not a git repository". Mounting the
/// shared git directory at *its own absolute path* keeps the recorded pointer
/// valid without rewriting repository state.
///
/// Returns nothing for an ordinary checkout, a bare repo, or a non-git tree.
fn build_worktree_git_mounts(canonical_repo_root: &Path) -> Vec<RenderedWorkspaceMount> {
    let Some(layout) = effigy_core::git_worktree::detect_linked_worktree(canonical_repo_root)
    else {
        return Vec::new();
    };
    let mut mounts = Vec::new();
    let mut push = |path: &Path| {
        // Already inside the repo-root mount: nothing extra to expose.
        if path.starts_with(canonical_repo_root) {
            return;
        }
        let rendered_path = path.display().to_string();
        if mounts
            .iter()
            .any(|mount: &RenderedWorkspaceMount| mount.target == rendered_path)
        {
            return;
        }
        mounts.push(RenderedWorkspaceMount {
            target: rendered_path.clone(),
            rendered: format!("{rendered_path}:{rendered_path}"),
            source: None,
            named_volume: None,
            named_volume_owner: NamedVolumeOwner::Checkout,
            shared_cache_dir: None,
        });
    };
    push(&layout.common_git_dir);
    // Normally nested under the common dir; mount separately when it is not.
    if !layout.worktree_git_dir.starts_with(&layout.common_git_dir) {
        push(&layout.worktree_git_dir);
    }
    mounts
}

/// Resolve one `[containers.<name>.workspace].mounts` entry.
///
/// Returns `Ok(None)` when a non-catalog sibling source is simply absent on
/// this machine — the same tolerance user-global library mounts already have.
/// A `../book`-style sibling checkout that a teammate has and you do not must
/// not take down `container status` or `doctor` for the whole repo. Catalog
/// members stay a hard error: those are declared repository members, and a
/// missing one is broken state, not machine variance.
fn parse_workspace_extra_mount(
    repo_root: &Path,
    container_name: &str,
    workspace_root: &Path,
    mount: &ManifestSystemMount,
) -> Result<ParsedWorkspaceExtraMount, ContainerPolicyError> {
    match mount {
        ManifestSystemMount::Spec(spec) => {
            parse_legacy_workspace_extra_mount(repo_root, container_name, workspace_root, spec)
        }
        ManifestSystemMount::Table(table) => {
            parse_structured_workspace_extra_mount(repo_root, container_name, workspace_root, table)
        }
    }
}

fn parse_legacy_workspace_extra_mount(
    repo_root: &Path,
    container_name: &str,
    workspace_root: &Path,
    spec: &ManifestSystemMountSpec,
) -> Result<ParsedWorkspaceExtraMount, ContainerPolicyError> {
    let raw = spec.raw();
    let source_raw = spec.source().unwrap_or_default();
    let target_raw = spec.target();
    let options = spec.options_spec();
    if source_raw.is_empty() {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` workspace extra mount `{raw}` is invalid: source path is empty"
        )));
    }
    let source_path = Path::new(source_raw);
    let resolved_source = if source_path.is_absolute() {
        source_path.to_path_buf()
    } else {
        repo_root.join(source_path)
    };
    let Some(canonical_source) = canonicalize_optional_workspace_source(
        container_name,
        source_raw,
        &resolved_source,
        Path::canonicalize,
    )?
    else {
        return Ok(ParsedWorkspaceExtraMount {
            mount: None,
            decision: Some(WorkspaceExtraMountDecision {
                source: resolved_source.display().to_string(),
                target: target_raw.map(str::to_owned).unwrap_or_else(|| {
                    default_workspace_mount_target(workspace_root, &resolved_source)
                }),
                decision: WorkspaceExtraMountDecisionKind::SkippedSourceAbsent,
            }),
        });
    };
    let target = if let Some(target) = target_raw {
        target.to_owned()
    } else {
        let basename = canonical_source
            .file_name()
            .and_then(OsStr::to_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ContainerPolicyError::TaskInvocation(format!(
                    "container `{container_name}` workspace extra mount `{raw}` must declare an explicit target because the source has no basename"
                ))
            })?;
        workspace_root.join(basename).display().to_string()
    };
    let mut rendered = format!("{}:{target}", canonical_source.display());
    if let Some(options) = options {
        rendered.push(':');
        rendered.push_str(options);
    }
    Ok(ParsedWorkspaceExtraMount {
        mount: Some(RenderedWorkspaceMount {
            target: target.clone(),
            rendered,
            source: Some(canonical_source.clone()),
            named_volume: None,
            named_volume_owner: NamedVolumeOwner::Checkout,
            shared_cache_dir: None,
        }),
        decision: Some(WorkspaceExtraMountDecision {
            source: canonical_source.display().to_string(),
            target,
            decision: WorkspaceExtraMountDecisionKind::IncludedInComposeSpec,
        }),
    })
}

fn parse_structured_workspace_extra_mount(
    repo_root: &Path,
    container_name: &str,
    workspace_root: &Path,
    mount: &ManifestSystemMountTable,
) -> Result<ParsedWorkspaceExtraMount, ContainerPolicyError> {
    if let Some(volume) = mount.shared_volume.as_deref() {
        return build_shared_volume_mount(container_name, volume, mount);
    }
    if let Some(cache) = mount.shared_cache.as_deref() {
        return build_shared_cache_mount(container_name, cache, mount);
    }
    let source_raw = mount.source.as_deref().ok_or_else(|| {
        ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` workspace mount member was not resolved"
        ))
    })?;
    let source_path = Path::new(source_raw);
    let resolved_source = if source_path.is_absolute() {
        source_path.to_path_buf()
    } else {
        repo_root.join(source_path)
    };
    let catalog_member = mount.catalog || mount.member.is_some();
    let canonical_source = if catalog_member {
        Some(resolved_source.canonicalize().map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` workspace extra mount source `{source_raw}` is invalid: {error}"
            ))
        })?)
    } else {
        canonicalize_optional_workspace_source(
            container_name,
            source_raw,
            &resolved_source,
            Path::canonicalize,
        )?
    };
    let Some(canonical_source) = canonical_source else {
        return Ok(ParsedWorkspaceExtraMount {
            mount: None,
            decision: Some(WorkspaceExtraMountDecision {
                source: resolved_source.display().to_string(),
                target: mount.target.clone().unwrap_or_else(|| {
                    default_workspace_mount_target(workspace_root, &resolved_source)
                }),
                decision: WorkspaceExtraMountDecisionKind::SkippedSourceAbsent,
            }),
        });
    };
    let target = match mount.target.as_deref() {
        Some(target) => target.to_owned(),
        None => {
            let basename = canonical_source
                .file_name()
                .and_then(OsStr::to_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    ContainerPolicyError::TaskInvocation(format!(
                        "container `{container_name}` workspace extra mount source `{source_raw}` must declare an explicit target because the source has no basename"
                    ))
                })?;
            workspace_root.join(basename).display().to_string()
        }
    };
    let mut rendered = format!("{}:{target}", canonical_source.display());
    if !mount.options.is_empty() {
        rendered.push(':');
        rendered.push_str(&mount.options.join(","));
    }
    Ok(ParsedWorkspaceExtraMount {
        mount: Some(RenderedWorkspaceMount {
            target: target.clone(),
            rendered,
            source: Some(canonical_source.clone()),
            named_volume: None,
            named_volume_owner: NamedVolumeOwner::Checkout,
            shared_cache_dir: None,
        }),
        decision: (!catalog_member).then(|| WorkspaceExtraMountDecision {
            source: canonical_source.display().to_string(),
            target,
            decision: WorkspaceExtraMountDecisionKind::IncludedInComposeSpec,
        }),
    })
}

/// A `shared_volume` mount: one host-shared named volume every checkout on the
/// machine mounts. Ownership never verifies, adopts or removes it as checkout
/// data; the render records it through the host-shared classification.
fn build_shared_volume_mount(
    container_name: &str,
    volume: &str,
    mount: &ManifestSystemMountTable,
) -> Result<ParsedWorkspaceExtraMount, ContainerPolicyError> {
    check_shared_mount_name(container_name, "shared_volume", volume)?;
    let target = shared_mount_target(container_name, "shared_volume", volume, mount)?;
    Ok(ParsedWorkspaceExtraMount {
        mount: Some(RenderedWorkspaceMount {
            rendered: render_with_options(format!("{volume}:{target}"), &mount.options),
            target,
            source: None,
            named_volume: Some(volume.to_owned()),
            named_volume_owner: NamedVolumeOwner::HostShared,
            shared_cache_dir: None,
        }),
        // A named volume is not a host path, so it is not a source/target
        // pair the diagnostic reports.
        decision: None,
    })
}

/// A `shared_cache` mount: a directory under `<effigy_home>/shared/`, created
/// by Prepare and bound into the guest like any other host path.
fn build_shared_cache_mount(
    container_name: &str,
    cache: &str,
    mount: &ManifestSystemMountTable,
) -> Result<ParsedWorkspaceExtraMount, ContainerPolicyError> {
    check_shared_mount_name(container_name, "shared_cache", cache)?;
    let target = shared_mount_target(container_name, "shared_cache", cache, mount)?;
    let Some(effigy_home) = crate::policy_support::effigy_home_dir() else {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` shared cache `{cache}` needs an Effigy home directory, \
             and this machine has none"
        )));
    };
    let source = effigy_home.join("shared").join(cache);
    Ok(ParsedWorkspaceExtraMount {
        mount: Some(RenderedWorkspaceMount {
            rendered: render_with_options(format!("{}:{target}", source.display()), &mount.options),
            target: target.clone(),
            source: Some(source.clone()),
            named_volume: None,
            named_volume_owner: NamedVolumeOwner::Checkout,
            shared_cache_dir: Some(source.clone()),
        }),
        decision: Some(WorkspaceExtraMountDecision {
            source: source.display().to_string(),
            target,
            decision: WorkspaceExtraMountDecisionKind::IncludedInComposeSpec,
        }),
    })
}

/// Refuse a shared-mount name the manifest would not have accepted. The manifest
/// enforces this at load; the check keeps a directly built table from rendering
/// a host path (`/etc`), a volume-spec split (`a:b`), or a directory outside
/// `<effigy_home>/shared/` (`../x`).
fn check_shared_mount_name(
    container_name: &str,
    selector: &str,
    name: &str,
) -> Result<(), ContainerPolicyError> {
    let mut chars = name.chars();
    let plain = matches!(chars.next(), Some(first) if first.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        && !name.contains("..");
    if plain {
        Ok(())
    } else {
        Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` `{selector}` name `{name}` must start with a letter or \
             digit and contain only letters, digits, `_`, `.` or `-`"
        )))
    }
}

/// The guest target a shared mount must declare, normalized like every other
/// mount target.
fn shared_mount_target(
    container_name: &str,
    selector: &str,
    name: &str,
    mount: &ManifestSystemMountTable,
) -> Result<String, ContainerPolicyError> {
    let target = mount.target.as_deref().ok_or_else(|| {
        ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` `{selector}` mount `{name}` must declare `target`"
        ))
    })?;
    normalize_guest_target(container_name, target)
}

fn render_with_options(mut rendered: String, options: &[String]) -> String {
    if !options.is_empty() {
        rendered.push(':');
        rendered.push_str(&options.join(","));
    }
    rendered
}

fn default_workspace_mount_target(workspace_root: &Path, source: &Path) -> String {
    let basename = source.file_name().unwrap_or_default();
    workspace_root.join(basename).display().to_string()
}

fn canonicalize_optional_workspace_source(
    container_name: &str,
    source_raw: &str,
    resolved_source: &Path,
    canonicalize: impl FnOnce(&Path) -> io::Result<PathBuf>,
) -> Result<Option<PathBuf>, ContainerPolicyError> {
    match std::fs::metadata(resolved_source) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` workspace extra mount source `{source_raw}` is invalid: {error}"
            )))
        }
    }
    canonicalize(resolved_source)
        .map(Some)
        .map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` workspace extra mount source `{source_raw}` is invalid: {error}"
            ))
        })
}

#[cfg(test)]
mod optional_source_tests {
    use super::canonicalize_optional_workspace_source;
    use std::fs;
    use std::path::Path;

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let path = effigy_test_support::Fixture::process_lifetime(&format!(
            "effigy-workspace-optional-source-{label}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ))
        .expect("fixture directory");
        fs::create_dir_all(&path).expect("mkdir temp dir");
        path
    }

    #[test]
    fn inaccessible_source_parent_is_an_error_not_an_absent_mount() {
        let root = temp_dir("unreadable-parent");
        let blocker = root.join("blocker");
        fs::write(&blocker, "file").expect("write blocker");
        let source = blocker.join("source");

        let error = canonicalize_optional_workspace_source(
            "web",
            "blocker/source",
            &source,
            Path::canonicalize,
        )
        .expect_err("ENOTDIR must fail closed");

        assert!(error
            .to_string()
            .contains("source `blocker/source` is invalid"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn source_removed_after_presence_check_is_an_error_not_a_skip() {
        let root = temp_dir("raced-removal");
        let source = root.join("source");
        fs::create_dir(&source).expect("create source");

        let error = canonicalize_optional_workspace_source("web", "source", &source, |path| {
            fs::remove_dir(path)?;
            path.canonicalize()
        })
        .expect_err("a source removed after metadata must fail closed");

        assert!(error.to_string().contains("source `source` is invalid"));
        let _ = fs::remove_dir_all(root);
    }
}

#[cfg(test)]
#[path = "workspace_tests.rs"]
mod tests;
