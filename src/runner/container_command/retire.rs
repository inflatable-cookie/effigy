//! Retire this checkout's runtime resources, by label.
//!
//! Ownership is the runtime's own labels: the Compose project plus Effigy's
//! checkout and scope labels. Retirement asks the backend what carries them,
//! deletes all of it, releases the checkout's gateway routes by checkout path,
//! and reports exactly what went, what was kept on purpose and what could not
//! be deleted.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::runner::gateway_client::{
    deregister_routes_sync,
    desired::load_desired_routes,
    paths::{active_home, active_paths},
};
use effigy_catalog::volumes::{parse_listed_resource_names, DockerCommand};
use effigy_containers::{
    retire_report, worktree_retire_report, FailedResource, GatewayRelease, KeptResource,
    OwnedResource, ResourceKind, RetireOutcome, WorktreeRetireOutcome,
};

use super::barge_lifecycle;
use super::data::maybe_confirm_destructive_container_action;
use super::profile_inventory::{list_containers, list_networks, list_volumes};
use super::support::{
    remove_named_batch, run_runtime_volume_capture, stop_and_remove_containers_with_volumes,
    AnonymousVolumes,
};
use super::{render_container_report, RunnerError};
use crate::runner::command_context::resolve_active_command_context;

mod dead;

const NAMED_CONTAINER_RETIRE_ERROR: &str = "`effigy container <NAME> retire` is unsupported; use `effigy container retire` for the checkout or `effigy container retire --dead` for a checkout that is gone";

const UNLABELLED_KEPT: &str =
    "not labelled as this checkout's; `effigy container down` then `up` relabels it";
const DATA_KEPT: &str = "named data volume (`com.effigy.persist=true`), kept by `--keep-data`";
const REQUESTED_KEPT: &str = "kept by `--keep-data`";
const EXCLUDED_KEPT: &str = "host-shared or external volume; not this checkout's to remove";
const BORROWED_KEPT: &str = "borrowed by another environment through `data_from`";
const SHARED_PROJECT_KEPT: &str = "its project is shared with another checkout";
const OTHER_SCOPE_KEPT: &str = "labelled for a different runtime scope than `--scope` names";
const UNSCOPED_KEPT: &str = "carries no runtime scope token, which `--worktree` requires";
pub(super) const UNPROVEN_COMPACT_KEPT: &str =
    "compact volume carries no Effigy ownership label; ownership is unproven";

/// Rendered project and volume ownership resolved from a checkout's manifest,
/// without contacting any container runtime.
#[derive(Debug, Default, Clone)]
pub(super) struct CheckoutRenderInfo {
    pub projects: Vec<String>,
    /// Exact runtime volume names produced by this checkout's own Compose
    /// render for each project (never host-shared or external). A volume one
    /// environment borrows is listed under the environment that owns it.
    pub rendered_owned_volumes: BTreeMap<String, BTreeSet<String>>,
    /// Host-shared and external volume names this checkout must never claim.
    pub excluded_volumes: BTreeSet<String>,
    /// Volume names an environment of this checkout mounts through `data_from`.
    pub borrowed_volumes: BTreeSet<String>,
}

impl CheckoutRenderInfo {
    /// Why retirement must leave this volume alone, if it must. With
    /// `retire_borrowed` a borrowed volume goes too, but only when its own
    /// project is one this checkout renders and that render owns the volume.
    fn keep_reason(
        &self,
        name: &str,
        project: Option<&str>,
        retire_borrowed: bool,
    ) -> Option<&'static str> {
        if self.excluded_volumes.contains(name) {
            return Some(EXCLUDED_KEPT);
        }
        let owned_here = || {
            project
                .and_then(|project| self.rendered_owned_volumes.get(project))
                .is_some_and(|names| names.contains(name))
        };
        (self.borrowed_volumes.contains(name) && !(retire_borrowed && owned_here()))
            .then_some(BORROWED_KEPT)
    }
}

pub(super) fn run_container_retire(
    repo_override: Option<PathBuf>,
    name: Option<&str>,
    scope: Option<&str>,
    keep_data: bool,
    yes: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    if name.is_some() {
        return Err(RunnerError::task_invocation(
            NAMED_CONTAINER_RETIRE_ERROR.to_owned(),
        ));
    }
    let checkout = retire_checkout(repo_override)?;
    let checkout_label = checkout.display().to_string();
    let inventory = Inventory::read(&checkout)?;
    let render_info = checkout_render_info(&checkout);
    let owned = inventory.owned_by(&checkout_label, scope, &render_info, false);
    let mut kept = inventory.unlabelled_kept(&owned.projects);
    if owned.resources.is_empty() && kept.is_empty() {
        if scope.is_none() {
            cleanup_retired_secrets(&checkout, None)?;
        }
        let outcome = RetireOutcome {
            kept: owned.kept,
            ..RetireOutcome::default()
        };
        return Ok(render_container_report(
            retire_report(Some(&checkout_label), &outcome),
            output_json,
        ));
    }
    if !owned.resources.is_empty() {
        maybe_confirm_destructive_container_action(
            "effigy container retire",
            "Remove every container, volume and network labelled for this checkout, then release its gateway routes.",
            output_json,
            yes,
        )?;
    }
    crate::runner::fs_relay::stop_checkout_stack_relays(&checkout, &owned.projects, None);
    let anonymous = if keep_data {
        AnonymousVolumes::Keep
    } else {
        AnonymousVolumes::Remove
    };
    let mut outcome = retire_owned(&checkout, &owned.resources, keep_data, anonymous)?;
    return_retired_leases(&inventory, &outcome);
    if outcome.failed.is_empty() {
        let projects = if let Some(scope) = scope {
            inventory
                .labelled
                .iter()
                .filter(|entry| {
                    same_path(&entry.checkout, &checkout_label)
                        && entry.scope.as_deref().map(str::trim) == Some(scope.trim())
                })
                .filter_map(|entry| entry.project.clone())
                .collect()
        } else {
            owned.projects.clone()
        };
        cleanup_retired_secrets(&checkout, scope.map(|_| &projects))?;
    }
    kept.extend(owned.kept);
    outcome.kept.splice(0..0, kept);
    outcome.gateway = release_gateway(&checkout_label)?;
    finish(outcome, Some(&checkout_label), output_json)
}

/// Retire a runtime-scoped worktree or marked ephemeral clone, for callers
/// removing a worktree. Never acts on primary checkouts, unmarked clones,
/// checkouts without an Effigy manifest, or checkouts sharing the primary's
/// runtime identity. Finishes no-ops without contacting any container runtime.
pub(super) fn run_container_retire_worktree(
    repo_override: Option<PathBuf>,
    name: Option<&str>,
    keep_data: bool,
    yes: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    if name.is_some() {
        return Err(RunnerError::task_invocation(
            NAMED_CONTAINER_RETIRE_ERROR.to_owned(),
        ));
    }

    let raw_dir = match repo_override {
        Some(path) => path,
        None => match crate::runner::command_context::active_invocation_cwd() {
            Ok(dir) => dir,
            Err(error) => {
                return finish_worktree(
                    None,
                    RetireOutcome::default(),
                    WorktreeRetireOutcome::Incomplete,
                    &error.to_string(),
                    output_json,
                );
            }
        },
    };
    let canonical_dir = match std::fs::canonicalize(&raw_dir) {
        Ok(path) => path,
        Err(error) => {
            let label = raw_dir.display().to_string();
            return finish_worktree(
                Some(&label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                &format!("cannot resolve checkout path `{label}`: {error}"),
                output_json,
            );
        }
    };
    let checkout = effigy_core::worktree_scope::checkout_root(&canonical_dir);
    let checkout = std::fs::canonicalize(&checkout).unwrap_or(checkout);
    let checkout_label = checkout.display().to_string();

    // 1. Resolve runtime scope: unreadable scope fails non-zero; unscoped
    //    checkouts (primary or unmarked clone) exit 0 with `not_applicable`
    //    without touching any runtime.
    match effigy_core::worktree_scope::resolve(&checkout) {
        Err(error) => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                &format!("cannot read runtime scope: {error}"),
                output_json,
            );
        }
        Ok(None) => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::NotApplicable,
                "checkout is not a runtime-scoped worktree or marked ephemeral clone",
                output_json,
            );
        }
        Ok(Some(_)) => {}
    }

    // 2. Check manifest presence and `share_runtime_identity = true`.
    let manifest_path = effigy_core::repo_markers::task_manifest_path(&checkout);
    match manifest_path.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                "Effigy manifest path is not a regular file",
                output_json,
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::NotApplicable,
                "checkout has no Effigy manifest",
                output_json,
            );
        }
        Err(error) => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                &format!("cannot inspect Effigy manifest: {error}"),
                output_json,
            );
        }
    }
    let manifest = match effigy_manifest::load_task_manifest(&manifest_path) {
        Ok(manifest) => manifest,
        Err(error) => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                &format!("cannot read Effigy manifest: {error}"),
                output_json,
            );
        }
    };
    let shares_primary_identity = manifest.containers.as_ref().is_some_and(|containers| {
        containers
            .environments
            .values()
            .any(|env| env.share_runtime_identity)
    });
    if shares_primary_identity {
        return finish_worktree(
            Some(&checkout_label),
            RetireOutcome::default(),
            WorktreeRetireOutcome::NotApplicable,
            "checkout shares the primary runtime identity (`share_runtime_identity = true`)",
            output_json,
        );
    }

    // 3. Read this worktree's own scope token. A worktree with no token of its
    //    own returns `nothing_to_retire` without contacting a runtime.
    match effigy_core::worktree_scope::load_scoped(&checkout) {
        Err(error) => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                &format!("cannot read runtime scope token: {error}"),
                output_json,
            );
        }
        Ok(None) => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::NothingToRetire,
                "worktree has no runtime scope token; nothing to retire",
                output_json,
            );
        }
        Ok(Some(_)) => {}
    }

    // 4. Retire resources labelled for this worktree's exact path (both its
    //    current token and any older token from a previous worktree at the same
    //    path), plus rendered compact/project volumes of its own projects.
    let inventory = match Inventory::read(&checkout) {
        Ok(inventory) => inventory,
        Err(error) => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                &error.to_string(),
                output_json,
            );
        }
    };
    let render_info = checkout_render_info(&checkout);
    let owned = inventory.owned_by(&checkout_label, None, &render_info, true);
    let mut kept = inventory.unlabelled_kept(&owned.projects);

    if owned.resources.is_empty() && kept.is_empty() {
        if let Err(error) = cleanup_retired_secrets(&checkout, None) {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                &error.to_string(),
                output_json,
            );
        }
        let gateway = match release_gateway(&checkout_label) {
            Ok(gateway) => gateway,
            Err(error) => {
                return finish_worktree(
                    Some(&checkout_label),
                    RetireOutcome::default(),
                    WorktreeRetireOutcome::Incomplete,
                    &error.to_string(),
                    output_json,
                );
            }
        };
        let outcome = RetireOutcome {
            gateway,
            kept: owned.kept,
            ..RetireOutcome::default()
        };
        return if outcome.gateway.routes.is_empty() {
            finish_worktree(
                Some(&checkout_label),
                outcome,
                WorktreeRetireOutcome::NothingToRetire,
                "no owned runtime resources or gateway routes found for this worktree",
                output_json,
            )
        } else {
            finish_worktree(
                Some(&checkout_label),
                outcome,
                WorktreeRetireOutcome::Retired,
                "released worktree gateway routes",
                output_json,
            )
        };
    }

    if !owned.resources.is_empty() {
        if let Err(error) = maybe_confirm_destructive_container_action(
            "effigy container retire --worktree",
            "Remove every container, volume and network labelled for this worktree, then release its gateway routes.",
            output_json,
            yes,
        ) {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                &error.to_string(),
                output_json,
            );
        }
    }

    crate::runner::fs_relay::stop_checkout_stack_relays(&checkout, &owned.projects, None);
    let anonymous = if keep_data {
        AnonymousVolumes::Keep
    } else {
        AnonymousVolumes::Remove
    };
    let mut outcome = match retire_owned(&checkout, &owned.resources, keep_data, anonymous) {
        Ok(outcome) => outcome,
        Err(error) => {
            return finish_worktree(
                Some(&checkout_label),
                RetireOutcome::default(),
                WorktreeRetireOutcome::Incomplete,
                &error.to_string(),
                output_json,
            );
        }
    };
    return_retired_leases(&inventory, &outcome);
    if outcome.failed.is_empty() {
        if let Err(error) = cleanup_retired_secrets(&checkout, Some(&owned.projects)) {
            return finish_worktree(
                Some(&checkout_label),
                outcome,
                WorktreeRetireOutcome::Incomplete,
                &error.to_string(),
                output_json,
            );
        }
    }
    kept.extend(owned.kept);
    outcome.kept.splice(0..0, kept);
    match release_gateway(&checkout_label) {
        Ok(gateway) => outcome.gateway = gateway,
        Err(error) => {
            return finish_worktree(
                Some(&checkout_label),
                outcome,
                WorktreeRetireOutcome::Incomplete,
                &error.to_string(),
                output_json,
            );
        }
    }

    if !outcome.ok() {
        let reason = outcome
            .failed
            .iter()
            .map(|failure| failure.error.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        finish_worktree(
            Some(&checkout_label),
            outcome,
            WorktreeRetireOutcome::Incomplete,
            &reason,
            output_json,
        )
    } else if outcome.removed.is_empty() && outcome.gateway.routes.is_empty() {
        finish_worktree(
            Some(&checkout_label),
            outcome,
            WorktreeRetireOutcome::NothingToRetire,
            "no owned runtime resources were removed",
            output_json,
        )
    } else {
        finish_worktree(
            Some(&checkout_label),
            outcome,
            WorktreeRetireOutcome::Retired,
            "retired worktree runtime resources",
            output_json,
        )
    }
}

fn finish_worktree(
    checkout: Option<&str>,
    outcome: RetireOutcome,
    worktree_outcome: WorktreeRetireOutcome,
    reason: &str,
    output_json: bool,
) -> Result<String, RunnerError> {
    let report = worktree_retire_report(checkout, &outcome, worktree_outcome, reason);
    if worktree_outcome.is_ok() {
        Ok(render_container_report(report, output_json))
    } else if output_json {
        let human = outcome.failed.iter().fold(
            effigy_ui::HumanError::new("worktree container retirement did not complete")
                .evidence(reason),
            |human, failure| human.evidence(&failure.error),
        );
        Err(RunnerError::structured_json(
            report.json,
            false,
            human,
            None,
        ))
    } else {
        Err(RunnerError::task_invocation(render_container_report(
            report, false,
        )))
    }
}

fn cleanup_retired_secrets(
    checkout: &Path,
    projects: Option<&BTreeSet<String>>,
) -> Result<(), RunnerError> {
    let current = effigy_containers::runtime_secret_checkout_dir(checkout)?;
    for root in [current, checkout.join(".effigy/runtime/secrets")] {
        cleanup_retired_secret_root(&root, projects)?;
    }
    Ok(())
}

fn cleanup_retired_secret_root(
    root: &Path,
    projects: Option<&BTreeSet<String>>,
) -> Result<(), RunnerError> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(RunnerError::task_invocation(format!(
                "read secret runtime directories: {error}"
            )))
        }
    };
    for entry in entries {
        let entry = entry.map_err(|error| {
            RunnerError::task_invocation(format!("read secret runtime entry: {error}"))
        })?;
        if !entry
            .file_type()
            .map_err(|error| {
                RunnerError::task_invocation(format!("inspect secret runtime entry: {error}"))
            })?
            .is_dir()
        {
            continue;
        }
        let project = match std::fs::read_to_string(entry.path().join(".project")) {
            Ok(project) => project,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(RunnerError::task_invocation(format!(
                    "read secret runtime identity: {error}"
                )))
            }
        };
        if projects.is_none_or(|projects| projects.contains(&project)) {
            std::fs::remove_dir_all(entry.path()).map_err(|error| {
                RunnerError::task_invocation(format!("remove secret runtime files: {error}"))
            })?;
        }
    }
    Ok(())
}

/// Return the Barge lease of every project this retirement removed from a
/// profile, once no container of it remains there.
fn return_retired_leases(inventory: &Inventory, outcome: &RetireOutcome) {
    for (profile, project) in inventory.emptied_stacks(&outcome.removed) {
        barge_lifecycle::return_torn_down_stack(&profile, &project);
    }
}

/// Retire every labelled stack whose checkout path is gone.
pub(super) fn run_container_retire_dead(
    repo_override: Option<PathBuf>,
    keep_data: bool,
    yes: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    dead::run(repo_override, keep_data, yes, output_json)
}

pub(super) fn retire_checkout(repo_override: Option<PathBuf>) -> Result<PathBuf, RunnerError> {
    match resolve_active_command_context(repo_override.clone()) {
        Ok(context) => Ok(context.resolved.resolved_root),
        Err(error) => match repo_override {
            Some(path) if path.is_dir() => Ok(path),
            _ => Err(error),
        },
    }
}

/// One labelled runtime object with the checkout and scope its labels name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Labelled {
    pub checkout: String,
    pub scope: Option<String>,
    pub project: Option<String>,
    pub resource: OwnedResource,
}

impl Labelled {
    fn scope_token(&self) -> Option<&str> {
        self.scope
            .as_deref()
            .map(str::trim)
            .filter(|scope| !scope.is_empty())
    }
}

#[derive(Debug)]
struct VolumeLabels {
    compose_project: Option<String>,
    explicitly_disposable: bool,
}

/// Everything the queried backends carry, read once.
#[derive(Debug, Default)]
pub(super) struct Inventory {
    pub labelled: Vec<Labelled>,
    /// Containers of a labelled project that carry no Effigy checkout label of
    /// their own. Reported, never adopted.
    pub unlabelled: Vec<(String, OwnedResource)>,
    /// Volumes that carry only their Compose project label, with the project
    /// they name. `nerdctl compose` leaves a named volume with nothing else, so
    /// the project plus the `<project>-<volume>` name is its ownership proof.
    pub by_project: Vec<(String, OwnedResource)>,
    volume_labels: BTreeMap<OwnedResource, VolumeLabels>,
}

/// The resources this checkout owns, every project name they name, and the
/// volumes of this checkout that this form of retirement leaves in place.
#[derive(Debug, Default)]
pub(super) struct Owned {
    pub resources: Vec<OwnedResource>,
    pub projects: BTreeSet<String>,
    pub kept: Vec<KeptResource>,
}

impl Inventory {
    /// Read every queried backend once: containers and volumes by their
    /// labels, networks by the project label of the objects that name them.
    pub(super) fn read(cwd: &Path) -> Result<Self, RunnerError> {
        let cwd = observation_cwd(cwd);
        let profiles = query_profiles()?;
        let mut labelled = Vec::new();
        let mut unlabelled = Vec::new();
        let mut by_project = Vec::new();
        let mut legacy_projects = BTreeSet::new();
        let mut volume_labels = BTreeMap::new();
        let mut owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for profile in &profiles {
            for row in list_containers(&cwd, profile)? {
                let legacy = row.retired_inline_checkout();
                if let (Some(_), Some(project)) = (&legacy, &row.project) {
                    legacy_projects.insert((profile.clone(), project.clone()));
                }
                match row
                    .owner_path()
                    .or_else(|| legacy.map(|path| path.display().to_string()))
                {
                    Some(checkout) => {
                        if let Some(project) = &row.project {
                            owners
                                .entry(project.clone())
                                .or_default()
                                .insert(trim_path(&checkout));
                        }
                        labelled.push(Labelled {
                            checkout,
                            scope: row.scope.clone(),
                            project: row.project.clone(),
                            resource: row.resource(ResourceKind::Container, profile),
                        });
                    }
                    None => {
                        if let Some(project) = row.project.clone() {
                            unlabelled
                                .push((project, row.resource(ResourceKind::Container, profile)));
                        }
                    }
                }
            }
            for row in list_volumes(&cwd, profile)? {
                let resource = row.resource(profile);
                volume_labels.insert(
                    resource.clone(),
                    VolumeLabels {
                        compose_project: row.compose_project.clone(),
                        explicitly_disposable: row.explicitly_disposable,
                    },
                );
                match row.owner_path() {
                    Some(checkout) => {
                        if let Some(project) = &row.project {
                            owners
                                .entry(project.clone())
                                .or_default()
                                .insert(trim_path(&checkout));
                        }
                        labelled.push(Labelled {
                            checkout,
                            scope: row.scope.clone(),
                            project: row.project.clone(),
                            resource,
                        });
                    }
                    None => {
                        if let Some(project) = row.project.clone() {
                            if !legacy_projects.contains(&(profile.clone(), project.clone())) {
                                by_project.push((project, resource));
                            }
                        }
                    }
                }
            }
        }
        let projects = owners.keys().cloned().collect::<Vec<_>>();
        for profile in &profiles {
            for name in list_networks(&cwd, profile, &projects)? {
                let Some(project) = network_project(&name, &projects) else {
                    continue;
                };
                let Some(checkout) = owners
                    .get(&project)
                    .filter(|paths| paths.len() == 1)
                    .and_then(|paths| paths.iter().next().cloned())
                else {
                    continue;
                };
                labelled.push(Labelled {
                    checkout,
                    scope: None,
                    project: Some(project),
                    resource: OwnedResource {
                        kind: ResourceKind::Network,
                        name,
                        profile: profile.clone(),
                        persist: false,
                    },
                });
            }
        }
        Ok(Self {
            labelled,
            unlabelled,
            by_project,
            volume_labels,
        })
    }

    /// Projects whose labelled resources belong to two or more distinct
    /// checkouts. Neither checkout may claim shared-project volumes.
    pub(super) fn shared_projects(&self) -> BTreeSet<String> {
        let mut owners: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for entry in &self.labelled {
            let Some(project) = entry.project.as_deref() else {
                continue;
            };
            let checkouts = owners.entry(project).or_default();
            if !checkouts
                .iter()
                .any(|existing| same_path(existing, &entry.checkout))
            {
                checkouts.push(&entry.checkout);
            }
        }
        owners
            .into_iter()
            .filter_map(|(project, checkouts)| (checkouts.len() > 1).then(|| project.to_owned()))
            .collect()
    }

    /// The resources of one checkout path, optionally of one scope.
    ///
    /// `render_info` carries the checkout's own Compose project names, its
    /// rendered checkout-owned volume names (including compact `efv-` caches),
    /// and its excluded (host-shared, external) and borrowed volume names.
    /// A volume labelled for this checkout that is not claimed is in `kept`.
    /// When `require_scope_token` is true (used by `--worktree`), only
    /// containers and volumes require a non-empty `com.effigy.scope` token
    /// (current or older generation at this path). Volumes with only Compose
    /// labels must name a project scoped to one of those tokens. That form
    /// removes the whole checkout's stacks, so it also claims a volume one
    /// environment borrows from another environment of this checkout.
    pub(super) fn owned_by(
        &self,
        checkout: &str,
        scope: Option<&str>,
        render_info: &CheckoutRenderInfo,
        require_scope_token: bool,
    ) -> Owned {
        let wanted = checkout;
        let shared = self.shared_projects();
        let mut owned = Owned::default();
        let mut scopes = BTreeSet::new();
        for entry in &self.labelled {
            if !same_path(&entry.checkout, wanted) {
                continue;
            }
            if require_scope_token {
                scopes.extend(entry.scope_token().map(str::to_owned));
            }
            let is_volume = entry.resource.kind == ResourceKind::Volume;
            let project = entry.project.as_deref();
            let volume_reason = if !is_volume {
                None
            } else if project.is_some_and(|project| shared.contains(project)) {
                Some(SHARED_PROJECT_KEPT)
            } else {
                render_info.keep_reason(&entry.resource.name, project, require_scope_token)
            };
            // A network carries no scope label; it is owned through the
            // project its labelled containers and volumes name.
            let scope_reason = if entry.resource.kind == ResourceKind::Network {
                None
            } else if let Some(scope) = scope {
                (entry.scope.as_deref().map(str::trim) != Some(scope.trim()))
                    .then_some(OTHER_SCOPE_KEPT)
            } else {
                (require_scope_token && entry.scope_token().is_none()).then_some(UNSCOPED_KEPT)
            };
            if let Some(reason) = volume_reason.or(scope_reason) {
                if is_volume {
                    owned.kept.push(KeptResource {
                        resource: entry.resource.clone(),
                        reason,
                    });
                }
                continue;
            }
            if let Some(project) = &entry.project {
                owned.projects.insert(project.clone());
            }
            owned.resources.push(entry.resource.clone());
        }
        owned.projects.extend(
            render_info
                .projects
                .iter()
                .filter(|project| !shared.contains(project.as_str()))
                .cloned(),
        );
        self.claim_named_volumes(
            &mut owned,
            render_info,
            &shared,
            require_scope_token.then_some(&scopes),
        );
        owned.resources = effigy_containers::unique_resources(owned.resources);
        owned
    }

    /// Volumes whose only label is their Compose project, claimed either by
    /// the `<project>-<volume>` / `<project>_<volume>` name Compose gave them
    /// or by an exact match against this checkout's own rendered volume names
    /// (which covers compact `efv-<hash>` caches). Host-shared, external and
    /// shared-project volumes are never claimed; a borrowed one is claimed
    /// only with `scopes` (`--worktree`), and is otherwise reported as kept.
    fn claim_named_volumes(
        &self,
        owned: &mut Owned,
        render_info: &CheckoutRenderInfo,
        shared_projects: &BTreeSet<String>,
        scopes: Option<&BTreeSet<String>>,
    ) {
        let projects = owned.projects.iter().cloned().collect::<Vec<_>>();
        for (project, resource) in &self.by_project {
            if shared_projects.contains(project)
                || !owned.projects.contains(project)
                || scopes.is_some_and(|scopes| {
                    !self.volume_labels.get(resource).is_some_and(|labels| {
                        labels.compose_project.as_deref() == Some(project)
                            && project_has_scope(project, scopes)
                    })
                })
            {
                continue;
            }
            let by_name = effigy_containers::named_volume_belongs_to(&resource.name, project)
                && owns_longest_project(&resource.name, &projects) == Some(project.as_str());
            let by_render = render_info
                .rendered_owned_volumes
                .get(project)
                .is_some_and(|names| names.contains(&resource.name));
            if !by_name && !by_render {
                continue;
            }
            match render_info.keep_reason(&resource.name, Some(project), scopes.is_some()) {
                Some(reason) => owned.kept.push(KeptResource {
                    resource: resource.clone(),
                    reason,
                }),
                None => owned.resources.push(resource.clone()),
            }
        }
    }

    /// Unlabelled containers of the given projects, which retirement reports
    /// and keeps so the caller knows to relabel them.
    pub(super) fn unlabelled_kept(&self, projects: &BTreeSet<String>) -> Vec<KeptResource> {
        self.unlabelled
            .iter()
            .filter(|(project, _)| projects.contains(project))
            .map(|(_, resource)| KeptResource {
                resource: resource.clone(),
                reason: UNLABELLED_KEPT,
            })
            .collect()
    }

    /// The `(profile, project)` stacks that lost something to `removed` and
    /// have no container left, labelled or not.
    pub(super) fn emptied_stacks(&self, removed: &[OwnedResource]) -> BTreeSet<(String, String)> {
        let labelled = self
            .labelled
            .iter()
            .filter_map(|entry| Some((entry.project.as_ref()?, &entry.resource)));
        let others = self
            .unlabelled
            .iter()
            .chain(&self.by_project)
            .map(|entry| (&entry.0, &entry.1));
        let mut touched = BTreeSet::new();
        let mut standing = BTreeSet::new();
        for (project, resource) in labelled.chain(others) {
            let stack = (resource.profile.clone(), project.clone());
            if removed.contains(resource) {
                touched.insert(stack);
            } else if resource.kind == ResourceKind::Container {
                standing.insert(stack);
            }
        }
        touched.retain(|stack| !standing.contains(stack));
        touched
    }

    /// Every checkout path the labels name, with one resource group each.
    pub(super) fn groups(&self) -> Vec<Group> {
        let mut groups: BTreeMap<String, Group> = BTreeMap::new();
        for entry in &self.labelled {
            let group = groups
                .entry(trim_path(&entry.checkout))
                .or_insert_with(|| Group {
                    checkout: entry.checkout.clone(),
                    ..Group::default()
                });
            group.resources.push(entry.resource.clone());
            if let Some(project) = &entry.project {
                group.projects.insert(project.clone());
                group
                    .resource_projects
                    .insert(entry.resource.clone(), project.clone());
            }
            if let Some(scope) = entry.scope_token() {
                group.scopes.insert(scope.to_owned());
                group
                    .resource_scopes
                    .insert(entry.resource.clone(), scope.to_owned());
            }
        }
        // A project-labelled volume joins the one group that names its project
        // only by `<project>-<volume>` / `<project>_<volume>`. An unlabelled
        // compact (`efv-`) volume of a missing checkout has unproven ownership:
        // it is reported as kept, never claimed or removed.
        for (project, resource) in &self.by_project {
            let naming = groups
                .values()
                .filter(|group| group.projects.contains(project))
                .map(|group| trim_path(&group.checkout))
                .collect::<Vec<_>>();
            let [owner] = naming.as_slice() else {
                continue;
            };
            let Some(group) = groups.get_mut(owner) else {
                continue;
            };
            if effigy_containers::named_volume_belongs_to(&resource.name, project) {
                group
                    .resource_projects
                    .insert(resource.clone(), project.clone());
                group.resources.push(resource.clone());
            } else if resource.name.starts_with("efv-") {
                group.unproven_compact_volumes.push(resource.clone());
            }
        }
        for group in groups.values_mut() {
            group.resources = effigy_containers::unique_resources(group.resources.clone());
            group.unproven_compact_volumes =
                effigy_containers::unique_resources(group.unproven_compact_volumes.clone());
        }
        groups.into_values().collect()
    }
}

/// A scoped project ends in the tag and token prefix emitted by the renderer.
fn project_has_scope(project: &str, scopes: &BTreeSet<String>) -> bool {
    let Some((base, prefix)) = project.rsplit_once('-') else {
        return false;
    };
    let Some((_, tag)) = base.rsplit_once('-') else {
        return false;
    };
    effigy_core::worktree_scope::PROJECT_TAGS.contains(&tag)
        && prefix.len() == 12
        && prefix.bytes().all(|byte| byte.is_ascii_hexdigit())
        && scopes.iter().any(|token| {
            token
                .get(..12)
                .is_some_and(|token_prefix| token_prefix.eq_ignore_ascii_case(prefix))
        })
}

/// One checkout path's labelled resources.
#[derive(Debug, Default, Clone)]
pub(super) struct Group {
    pub checkout: String,
    pub projects: BTreeSet<String>,
    pub resources: Vec<OwnedResource>,
    /// Non-empty `com.effigy.scope` tokens seen on this group's labelled
    /// resources. Empty for a primary checkout or unmarked clone.
    pub scopes: BTreeSet<String>,
    /// The `com.effigy.scope` token carried by each labelled resource, if any.
    pub resource_scopes: BTreeMap<OwnedResource, String>,
    /// The project name associated with each resource, if known.
    pub resource_projects: BTreeMap<OwnedResource, String>,
    /// Unlabelled compact (`efv-`) volumes carrying this group's exclusive
    /// Compose project label; reported as kept and unproven in `--dead`.
    pub unproven_compact_volumes: Vec<OwnedResource>,
}

/// Profiles to query: every profile the runtime reports a container for, plus
/// the configured endpoint. A stopped profile publishes nothing and cannot be
/// read without starting its VM, so it is named in a warning and left out
/// instead of failing the retirement (effigy#376). Any other endpoint listing
/// failure is an error: a failing endpoint is never treated as empty.
pub(super) fn query_profiles() -> Result<Vec<String>, RunnerError> {
    let inventory = effigy_containers::exec::discover_compose_containers_all_states();
    if let Some(summary) = inventory.incomplete_failure_summary() {
        return Err(RunnerError::task_invocation(format!(
            "runtime inventory is incomplete: {summary}"
        )));
    }
    let stopped = inventory.stopped_profiles();
    for profile in &stopped {
        eprintln!(
            "[warn] Colima profile `{profile}` is stopped; anything it holds cannot be seen or retired until it starts"
        );
    }
    let discovered_profiles = inventory.profiles.iter().map(|profile| match profile {
        effigy_containers::exec::RuntimeInventoryProfile::Docker => {
            effigy_containers::backend::DOCKER_RUNTIME_ENDPOINT
        }
        effigy_containers::exec::RuntimeInventoryProfile::Colima(name) => name.as_str(),
    });
    Ok(queried_profiles(
        &effigy_containers::backend::global_endpoint(None),
        inventory
            .rows
            .iter()
            .map(|row| row.profile.as_str())
            .chain(discovered_profiles),
        &stopped,
    ))
}

/// [`query_profiles`]' decision, apart from the runtime it reads.
fn queried_profiles<'a>(
    configured: &str,
    reported: impl IntoIterator<Item = &'a str>,
    stopped: &[&str],
) -> Vec<String> {
    let mut profiles = BTreeSet::from([configured.to_owned()]);
    profiles.extend(reported.into_iter().map(str::to_owned));
    for profile in stopped {
        profiles.remove(*profile);
    }
    profiles.into_iter().collect()
}

fn trim_path(path: &str) -> String {
    path.trim_end_matches('/').to_owned()
}

/// Whether two labelled checkout paths name one directory. The label carries
/// the canonical path Effigy rendered, so a textual match is enough; a path
/// that only differs by a symlinked prefix (`/var` and `/private/var` on
/// macOS) still names this checkout and is compared canonically. A path that
/// no longer exists (a dead checkout) only ever compares textually.
pub(super) fn same_path(label: &str, checkout: &str) -> bool {
    if trim_path(label) == trim_path(checkout) {
        return true;
    }
    let canonical = |value: &str| std::fs::canonicalize(value).ok();
    matches!(
        (canonical(label), canonical(checkout)),
        (Some(left), Some(right)) if left == right
    )
}

/// The project a Compose network belongs to, from its `<project>_<network>`
/// name. Only a project this inventory already knows can match.
fn network_project(name: &str, projects: &[String]) -> Option<String> {
    projects
        .iter()
        .filter(|project| {
            name.strip_prefix(project.as_str())
                .and_then(|rest| rest.strip_prefix('_'))
                .is_some_and(|network| !network.is_empty())
        })
        .max_by_key(|project| project.len())
        .cloned()
}

/// The checkout's own Compose project names and rendered volume ownership,
/// resolved from its manifest without contacting a container runtime. A
/// manifest that cannot be resolved is a warning: the labels still identify
/// everything except a Compose network or a project-labelled/compact volume of
/// a stack whose containers are already gone.
pub(super) fn checkout_render_info(checkout: &Path) -> CheckoutRenderInfo {
    match effigy_containers::load_all_container_policies(checkout) {
        Ok(policies) => {
            let mut info = CheckoutRenderInfo::default();
            for policy in policies {
                let project = policy.project_name.clone();
                info.projects.push(project.clone());
                match effigy_containers::exec::rendered_volume_ownership(&policy) {
                    Ok(ownership) => {
                        info.rendered_owned_volumes
                            .entry(project)
                            .or_default()
                            .extend(ownership.owned);
                        info.excluded_volumes.extend(ownership.excluded);
                        info.borrowed_volumes.extend(ownership.borrowed);
                    }
                    Err(error) => {
                        eprintln!(
                            "[warn] cannot resolve rendered volumes for `{}` ({error}); unlabelled compact volumes of this project will not be claimed",
                            policy.name
                        );
                        info.excluded_volumes
                            .extend(policy.host_shared_volumes().map(str::to_owned));
                        info.borrowed_volumes
                            .extend(policy.borrowed_volumes.iter().map(|v| v.name.clone()));
                    }
                }
            }
            info
        }
        Err(error) => {
            eprintln!(
                "[warn] cannot resolve this checkout's container projects ({error}); a project-labelled volume or network of a stack with no containers left cannot be retired"
            );
            CheckoutRenderInfo::default()
        }
    }
}

/// The project a named volume is built for, from its `<project>-<volume>` name.
/// Only a project the caller already knows can match.
fn owns_longest_project<'a>(name: &str, projects: &'a [String]) -> Option<&'a str> {
    projects
        .iter()
        .filter(|project| effigy_containers::named_volume_belongs_to(name, project))
        .max_by_key(|project| project.len())
        .map(String::as_str)
}

/// Delete every listed resource. `--keep-data` keeps the volumes and names
/// them. Deletion runs in dependency order, containers then networks then
/// volumes, with one batched command per profile and kind. The backend is
/// listed afterwards, once per profile and kind, so only what is really gone
/// counts as removed. The outcome keeps the order of `owned`.
pub(super) fn retire_owned(
    checkout: &Path,
    owned: &[OwnedResource],
    keep_data: bool,
    anonymous: AnonymousVolumes,
) -> Result<RetireOutcome, RunnerError> {
    retire_resources(
        checkout,
        owned,
        keep_data,
        RetireAnonymous::Uniform(anonymous),
    )
}

enum RetireAnonymous<'a> {
    Uniform(AnonymousVolumes),
    ScopedOnly(&'a BTreeMap<OwnedResource, String>),
}

impl RetireAnonymous<'_> {
    fn for_container(&self, resource: &OwnedResource) -> AnonymousVolumes {
        match self {
            Self::Uniform(anonymous) => *anonymous,
            Self::ScopedOnly(scopes) if scopes.contains_key(resource) => AnonymousVolumes::Remove,
            Self::ScopedOnly(_) => AnonymousVolumes::Keep,
        }
    }
}

fn retire_resources(
    checkout: &Path,
    owned: &[OwnedResource],
    keep_data: bool,
    anonymous: RetireAnonymous<'_>,
) -> Result<RetireOutcome, RunnerError> {
    let cwd = observation_cwd(checkout);
    let keeps = |resource: &OwnedResource| keep_data && resource.kind == ResourceKind::Volume;
    let attempted = owned
        .iter()
        .filter(|resource| !keeps(resource))
        .cloned()
        .collect::<Vec<_>>();
    let errors = delete_in_phases(&cwd, &attempted, &anonymous);
    let remaining = still_there(&cwd, &attempted)?;
    let keeps_anonymous = attempted.iter().any(|resource| {
        resource.kind == ResourceKind::Container
            && anonymous.for_container(resource) == AnonymousVolumes::Keep
    });
    let kept_for_unscoped = keeps_anonymous && matches!(anonymous, RetireAnonymous::ScopedOnly(_));
    let mut outcome = RetireOutcome {
        anonymous_volumes_kept: keeps_anonymous && (keep_data || kept_for_unscoped),
        anonymous_volumes_kept_for_unscoped_containers: kept_for_unscoped,
        ..RetireOutcome::default()
    };
    for resource in owned {
        if keeps(resource) {
            outcome.kept.push(KeptResource {
                resource: resource.clone(),
                reason: if resource.persist {
                    DATA_KEPT
                } else {
                    REQUESTED_KEPT
                },
            });
        } else if remaining.contains(resource) {
            outcome.failed.push(FailedResource {
                resource: resource.clone(),
                error: errors
                    .get(resource)
                    .cloned()
                    .unwrap_or_else(|| "the backend still lists it".to_owned()),
            });
        } else {
            outcome.removed.push(resource.clone());
        }
    }
    Ok(outcome)
}

/// Delete `resources` in dependency order: containers, networks, then volumes.
/// Each phase batches by profile and, for containers, by anonymous-volume
/// policy. Returns the reason for each resource the backend could not remove.
fn delete_in_phases(
    cwd: &Path,
    resources: &[OwnedResource],
    anonymous: &RetireAnonymous<'_>,
) -> BTreeMap<OwnedResource, String> {
    let mut errors = BTreeMap::new();
    for kind in [
        ResourceKind::Container,
        ResourceKind::Network,
        ResourceKind::Volume,
    ] {
        let mut batches: BTreeMap<(&str, AnonymousVolumes), Vec<&OwnedResource>> = BTreeMap::new();
        for resource in resources.iter().filter(|resource| resource.kind == kind) {
            let policy = if kind == ResourceKind::Container {
                anonymous.for_container(resource)
            } else {
                AnonymousVolumes::Keep
            };
            batches
                .entry((resource.profile.as_str(), policy))
                .or_default()
                .push(resource);
        }
        for ((profile, policy), batch) in batches {
            errors.extend(delete_batch(cwd, profile, kind, &batch, policy));
        }
    }
    errors
}

/// Delete one profile's resources of one kind in a single batch.
fn delete_batch(
    cwd: &Path,
    profile: &str,
    kind: ResourceKind,
    batch: &[&OwnedResource],
    anonymous: AnonymousVolumes,
) -> Vec<(OwnedResource, String)> {
    let names = batch
        .iter()
        .map(|resource| resource.name.clone())
        .collect::<Vec<_>>();
    let failures = match kind {
        // The stop-then-remove order is the container-removal rule (effigy#376).
        ResourceKind::Container => {
            stop_and_remove_containers_with_volumes(cwd, profile, &names, anonymous)
        }
        ResourceKind::Network => remove_named_batch(cwd, profile, &["network", "rm"], &names),
        ResourceKind::Volume => remove_named_batch(cwd, profile, &["volume", "rm"], &names),
    };
    failures
        .into_iter()
        .filter_map(|(name, error)| {
            let resource = batch.iter().find(|resource| resource.name == name)?;
            Some((
                (*resource).clone(),
                delete_error(resource, &error.to_string()),
            ))
        })
        .collect()
}

/// The reason one resource could not be deleted, named so a person can act on it.
fn delete_error(resource: &OwnedResource, error: &str) -> String {
    let reason = runtime_reason(error).unwrap_or_else(|| {
        format!(
            "could not remove {} {}",
            resource.kind.label(),
            resource.name
        )
    });
    if reason.contains(&resource.name) {
        reason
    } else {
        format!("{}: {reason}", resource.name)
    }
}

/// Re-read the backend once per `(profile, kind)` and report which attempted
/// resources are still listed.
fn still_there(
    cwd: &Path,
    resources: &[OwnedResource],
) -> Result<BTreeSet<OwnedResource>, RunnerError> {
    let mut listed: BTreeMap<(&str, ResourceKind), BTreeSet<String>> = BTreeMap::new();
    for resource in resources {
        let key = (resource.profile.as_str(), resource.kind);
        if listed.contains_key(&key) {
            continue;
        }
        let output = run_runtime_volume_capture(cwd, &resource.profile, &listing_command(key.1))?;
        let names = parse_listed_resource_names(&String::from_utf8_lossy(&output.stdout))
            .unwrap_or_default();
        listed.insert(key, names.into_iter().collect());
    }
    Ok(resources
        .iter()
        .filter(|resource| {
            listed
                .get(&(resource.profile.as_str(), resource.kind))
                .is_some_and(|names| names.contains(&resource.name))
        })
        .cloned()
        .collect())
}

/// The one listing that names every object of one kind on a profile.
fn listing_command(kind: ResourceKind) -> DockerCommand {
    let args: &[&str] = match kind {
        ResourceKind::Container => &["ps", "-a", "--format", "{{.Names}}"],
        ResourceKind::Volume => &["volume", "ls", "--format", "{{.Name}}"],
        ResourceKind::Network => &["network", "ls", "--format", "{{.Name}}"],
    };
    DockerCommand {
        program: "docker".to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        description: format!("confirm removal of owned {}", kind.label()),
    }
}

/// Release the checkout's gateway state by checkout path alone: its routes.
/// The route table is the only record of loopback ownership, so removing the
/// routes frees the checkout's alias address too. Ports belong to the OS or
/// Compose, so retirement releases none, and
/// certificates are a cache keyed by domain: they stay for the next `up` and
/// the gateway daemon prunes the ones no route names.
pub(super) fn release_gateway(checkout: &str) -> Result<GatewayRelease, RunnerError> {
    let home = active_home(None)?;
    let domains = load_desired_routes(&home)?
        .into_iter()
        .filter(|route| route.project == checkout)
        .map(|route| route.domain)
        .collect::<Vec<_>>();
    if domains.is_empty() {
        return Ok(GatewayRelease::default());
    }
    let removed = deregister_routes_sync(&active_paths(None)?, &home, checkout, &domains)?;
    Ok(GatewayRelease {
        routes: removed.into_iter().map(|route| route.domain).collect(),
    })
}

/// The runtime's own sentence from a failed deletion. A wrapped CLI prints the
/// cause first and then its own `fatal` summary and exit line, so those are
/// dropped and the last remaining cause is the reason a person can act on.
fn runtime_reason(stderr: &str) -> Option<String> {
    let lines = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    let causes = lines
        .iter()
        .copied()
        .filter(|line| !line.to_ascii_lowercase().contains("level=fatal"))
        .collect::<Vec<_>>();
    let reason = causes.last().or_else(|| lines.last()).copied()?;
    let reason = match (reason.find("msg=\""), reason.rfind('"')) {
        (Some(start), Some(end)) if end > start + 5 => &reason[start + 5..end],
        _ => reason,
    };
    Some(reason.chars().take(400).collect())
}

pub(super) fn finish(
    outcome: RetireOutcome,
    checkout: Option<&str>,
    output_json: bool,
) -> Result<String, RunnerError> {
    let ok = outcome.ok();
    let human = outcome.failed.iter().fold(
        effigy_ui::HumanError::new("container retirement did not complete"),
        |human, failure| human.evidence(&failure.error),
    );
    let report = retire_report(checkout, &outcome);
    if ok {
        Ok(render_container_report(report, output_json))
    } else if output_json {
        Err(RunnerError::structured_json(
            report.json,
            false,
            human,
            None,
        ))
    } else {
        Err(RunnerError::task_invocation(render_container_report(
            report, false,
        )))
    }
}

fn observation_cwd(checkout: &Path) -> PathBuf {
    if checkout.is_dir() {
        checkout.to_path_buf()
    } else {
        std::env::temp_dir()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::gateway_client::desired::{upsert_desired_routes, DesiredRoute};

    #[test]
    fn retirement_removes_only_selected_project_secret_directories_even_after_manifest_removal() {
        let checkout = tempfile::tempdir().expect("checkout");
        let root = checkout.path().join(".effigy/runtime/secrets");
        for (name, project) in [("removed", "project-a"), ("other", "project-b")] {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(".project"), project).unwrap();
            std::fs::write(dir.join("runtime.env"), "secret").unwrap();
        }
        std::fs::write(root.join("local.env"), "unrelated").unwrap();
        cleanup_retired_secrets(
            checkout.path(),
            Some(&BTreeSet::from(["project-a".to_owned()])),
        )
        .unwrap();
        assert!(!root.join("removed").exists());
        assert!(root.join("other/runtime.env").exists());
        cleanup_retired_secrets(checkout.path(), None).unwrap();
        assert!(!root.join("other").exists());
        assert!(root.join("local.env").exists());
    }

    /// A lease is returned only for a stack that lost its last container.
    #[test]
    fn a_stack_is_emptied_only_when_no_container_of_it_remains() {
        let gone = labelled("/work/a", "one", "emptied", "emptied-app-1");
        let removed_sibling = labelled("/work/a", "one", "shared", "shared-app-1");
        let standing = labelled("/work/a", "two", "shared", "shared-app-2");
        // A project with an unlabelled container still has one standing.
        let legacy = labelled("/work/a", "one", "legacy", "legacy-db-1");
        let kept_unlabelled = OwnedResource {
            name: "legacy-app-1".to_owned(),
            ..legacy.resource.clone()
        };
        let removed = [
            gone.resource.clone(),
            removed_sibling.resource.clone(),
            legacy.resource.clone(),
        ];
        let inventory = Inventory {
            labelled: vec![gone, removed_sibling, standing, legacy],
            unlabelled: vec![("legacy".to_owned(), kept_unlabelled)],
            ..Inventory::default()
        };

        assert_eq!(
            inventory.emptied_stacks(&removed),
            BTreeSet::from([("effigy".to_owned(), "emptied".to_owned())])
        );
    }

    fn labelled(checkout: &str, scope: &str, project: &str, name: &str) -> Labelled {
        Labelled {
            checkout: checkout.to_owned(),
            scope: Some(scope.to_owned()),
            project: Some(project.to_owned()),
            resource: OwnedResource {
                kind: ResourceKind::Container,
                name: name.to_owned(),
                profile: "effigy".to_owned(),
                persist: false,
            },
        }
    }

    #[test]
    fn owned_by_selects_one_checkout_path_and_scope() {
        let inventory = Inventory {
            labelled: vec![
                labelled("/w/one", "aaaa", "app-one", "web"),
                labelled("/w/one", "bbbb", "app-one-b", "jobs"),
                labelled("/w/two", "aaaa", "app-two", "web"),
            ],
            unlabelled: Vec::new(),
            ..Inventory::default()
        };
        let empty = CheckoutRenderInfo::default();
        let owned = inventory.owned_by("/w/one", None, &empty, false);
        assert_eq!(owned.resources.len(), 2);
        assert_eq!(
            owned.projects,
            BTreeSet::from(["app-one".to_owned(), "app-one-b".to_owned()])
        );
        let scoped = inventory.owned_by("/w/one/", Some("bbbb"), &empty, false);
        assert_eq!(scoped.resources.len(), 1);
        assert_eq!(scoped.resources[0].name, "jobs");
        assert!(inventory
            .owned_by("/w/three", None, &empty, false)
            .resources
            .is_empty());
    }

    fn project_volume(project: &str, name: &str) -> (String, OwnedResource) {
        (
            project.to_owned(),
            OwnedResource {
                kind: ResourceKind::Volume,
                name: name.to_owned(),
                profile: "effigy".to_owned(),
                persist: false,
            },
        )
    }

    #[test]
    fn host_shared_external_borrowed_and_shared_project_volumes_are_never_claimed() {
        let inventory = Inventory {
            labelled: vec![
                labelled("/w/one", "aaaa", "app-one", "web-1"),
                labelled("/w/one", "aaaa", "shared-proj", "shared-web-1"),
                labelled("/w/two", "bbbb", "shared-proj", "shared-web-2"),
            ],
            unlabelled: Vec::new(),
            by_project: vec![
                project_volume("app-one", "efv-host-shared"),
                project_volume("app-one", "external-vol"),
                project_volume("app-one", "borrowed-db"),
                project_volume("app-one", "efv-owned-cache"),
                project_volume("shared-proj", "shared-proj-cache"),
                project_volume("shared-proj", "efv-shared-proj-cache"),
            ],
            ..Inventory::default()
        };
        let render_info = CheckoutRenderInfo {
            projects: vec!["app-one".to_owned(), "shared-proj".to_owned()],
            rendered_owned_volumes: BTreeMap::from([
                (
                    "app-one".to_owned(),
                    BTreeSet::from(["efv-owned-cache".to_owned()]),
                ),
                (
                    "shared-proj".to_owned(),
                    BTreeSet::from(["efv-shared-proj-cache".to_owned()]),
                ),
            ]),
            excluded_volumes: BTreeSet::from([
                "efv-host-shared".to_owned(),
                "external-vol".to_owned(),
            ]),
            borrowed_volumes: BTreeSet::from(["borrowed-db".to_owned()]),
        };
        let owned = inventory.owned_by("/w/one", None, &render_info, false);
        let volumes = owned
            .resources
            .iter()
            .filter(|resource| resource.kind == ResourceKind::Volume)
            .map(|resource| resource.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(volumes, vec!["efv-owned-cache"]);
    }

    /// `--worktree` takes a borrowed volume only when its own labels name this
    /// checkout and a project whose render owns it; everything else stays and
    /// is named.
    #[test]
    fn worktree_claims_a_borrowed_volume_only_from_its_owner_in_the_same_checkout() {
        const STACK: &str = "app-stack-wt-aaaaaaaaaaaa";
        let token = "a".repeat(32);
        let volume = |checkout: &str, scope: &str, project: &str, name: &str| {
            let mut entry = labelled(checkout, scope, project, name);
            entry.resource.kind = ResourceKind::Volume;
            entry
        };
        let inventory = Inventory {
            labelled: vec![
                volume("/w/wt", &token, STACK, "stack-db"),
                volume("/w/wt", &token, STACK, "host-shared"),
                volume("/w/wt", &token, STACK, "external"),
                volume("/w/wt", "", STACK, "no-token"),
                // Borrowed, but no environment here renders it as its own.
                volume("/w/wt", &token, STACK, "ownerless"),
                // The label names another project than the render that owns it.
                volume("/w/wt", &token, "app-other", "mislabelled"),
                volume("/w/wt", &token, "app-shared", "shared-db"),
                volume("/w/primary", &token, "app-shared", "primary-shared-db"),
                volume("/w/primary", "", "app-primary", "primary-db"),
                // An older worktree's stack at the same path.
                volume("/w/wt", "old", "app-stack-wt-old", "old-db"),
            ],
            ..Inventory::default()
        };
        let names = |names: &[&str]| {
            names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<BTreeSet<_>>()
        };
        let render_info = CheckoutRenderInfo {
            projects: vec![STACK.to_owned(), "app-shared".to_owned()],
            rendered_owned_volumes: BTreeMap::from([
                (
                    STACK.to_owned(),
                    names(&[
                        "stack-db",
                        "host-shared",
                        "external",
                        "no-token",
                        "mislabelled",
                        "primary-db",
                    ]),
                ),
                ("app-shared".to_owned(), names(&["shared-db"])),
            ]),
            excluded_volumes: names(&["host-shared", "external"]),
            borrowed_volumes: inventory
                .labelled
                .iter()
                .map(|entry| entry.resource.name.clone())
                .filter(|name| name != "old-db")
                .collect(),
        };

        let owned = inventory.owned_by("/w/wt", None, &render_info, true);
        let claimed = owned
            .resources
            .iter()
            .map(|resource| resource.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(claimed, vec!["old-db", "stack-db"]);
        let kept = owned
            .kept
            .iter()
            .map(|kept| (kept.resource.name.as_str(), kept.reason))
            .collect::<Vec<_>>();
        assert_eq!(
            kept,
            vec![
                ("host-shared", EXCLUDED_KEPT),
                ("external", EXCLUDED_KEPT),
                ("no-token", UNSCOPED_KEPT),
                ("ownerless", BORROWED_KEPT),
                ("mislabelled", BORROWED_KEPT),
                ("shared-db", SHARED_PROJECT_KEPT),
            ]
        );

        // Plain retirement never takes a borrowed volume, whoever owns it.
        let plain = inventory.owned_by("/w/wt", None, &render_info, false);
        assert_eq!(plain.resources.len(), 1, "{plain:?}");
        assert_eq!(plain.resources[0].name, "old-db");
    }

    /// `nerdctl compose` can leave the owner's volume with only its project
    /// label; the same rule decides it.
    #[test]
    fn a_borrowed_compose_only_volume_goes_with_worktree_and_is_kept_by_plain_retire() {
        let project = "app-stack-wt-aaaaaaaaaaaa";
        let name = "app-stack-wt-aaaaaaaaaaaa-db-data";
        let entry = project_volume(project, name);
        let inventory = Inventory {
            labelled: vec![labelled("/w/wt", &"a".repeat(32), project, "db-1")],
            volume_labels: BTreeMap::from([(
                entry.1.clone(),
                VolumeLabels {
                    compose_project: Some(project.to_owned()),
                    explicitly_disposable: false,
                },
            )]),
            by_project: vec![entry],
            ..Inventory::default()
        };
        let render_info = CheckoutRenderInfo {
            projects: vec![project.to_owned()],
            rendered_owned_volumes: BTreeMap::from([(
                project.to_owned(),
                BTreeSet::from([name.to_owned()]),
            )]),
            borrowed_volumes: BTreeSet::from([name.to_owned()]),
            ..CheckoutRenderInfo::default()
        };
        let worktree = inventory.owned_by("/w/wt", None, &render_info, true);
        assert!(worktree.kept.is_empty(), "{worktree:?}");
        assert!(worktree.resources.iter().any(|found| found.name == name));
        let plain = inventory.owned_by("/w/wt", None, &render_info, false);
        assert!(!plain.resources.iter().any(|found| found.name == name));
        assert_eq!(plain.kept.len(), 1);
        assert_eq!(plain.kept[0].reason, BORROWED_KEPT);
    }

    #[test]
    fn a_declared_project_claims_its_volumes_when_no_container_is_left() {
        let inventory = Inventory {
            labelled: Vec::new(),
            unlabelled: Vec::new(),
            by_project: vec![project_volume("c2raed464", "c2raed464-cache-data")],
            ..Inventory::default()
        };
        assert!(inventory
            .owned_by("/w/one", None, &CheckoutRenderInfo::default(), false)
            .resources
            .is_empty());
        let render_info = CheckoutRenderInfo {
            projects: vec!["c2raed464".to_owned()],
            ..CheckoutRenderInfo::default()
        };
        let owned = inventory.owned_by("/w/one", None, &render_info, false);
        assert_eq!(owned.resources.len(), 1);
        assert_eq!(owned.resources[0].name, "c2raed464-cache-data");
    }

    #[test]
    fn a_project_two_checkouts_share_claims_no_project_labelled_volume() {
        let inventory = Inventory {
            labelled: vec![
                labelled("/w/one", "aaaa", "shared", "web-1"),
                labelled("/w/two", "bbbb", "shared", "web-2"),
            ],
            unlabelled: Vec::new(),
            by_project: vec![project_volume("shared", "shared-cache-data")],
            ..Inventory::default()
        };
        for group in inventory.groups() {
            assert!(
                !group
                    .resources
                    .iter()
                    .any(|resource| resource.name == "shared-cache-data"),
                "{group:?}"
            );
        }
    }

    #[test]
    fn a_dead_group_claims_labelled_compact_and_reports_unlabelled_compact_as_unproven() {
        let mut labelled_compact = labelled(
            "/w/gone",
            "aaaa",
            "app-dev-wt-aaaaaaaaaaaa",
            "efv-labelled-cache",
        );
        labelled_compact.resource.kind = ResourceKind::Volume;
        let inventory = Inventory {
            labelled: vec![
                labelled("/w/gone", "aaaa", "app-dev-wt-aaaaaaaaaaaa", "web-1"),
                labelled_compact,
            ],
            unlabelled: Vec::new(),
            by_project: vec![
                project_volume(
                    "app-dev-wt-aaaaaaaaaaaa",
                    "app-dev-wt-aaaaaaaaaaaa-cache-data",
                ),
                project_volume("app-dev-wt-aaaaaaaaaaaa", "efv-9999"),
            ],
            ..Inventory::default()
        };
        let groups = inventory.groups();
        assert_eq!(groups.len(), 1);
        let names = groups[0]
            .resources
            .iter()
            .filter(|resource| resource.kind == ResourceKind::Volume)
            .map(|resource| resource.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            vec!["app-dev-wt-aaaaaaaaaaaa-cache-data", "efv-labelled-cache"]
        );
        let unproven = groups[0]
            .unproven_compact_volumes
            .iter()
            .map(|resource| resource.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(unproven, vec!["efv-9999"]);
    }

    #[test]
    fn worktree_require_scope_token_selects_current_and_older_tokens_at_same_path() {
        let mut unscoped_primary = labelled("/w/wt", "unused", "app-primary", "primary-db");
        unscoped_primary.scope = None;
        let inventory = Inventory {
            labelled: vec![
                labelled("/w/wt", "oldtoken", "app-wt-old", "old-web-1"),
                labelled("/w/wt", "newtoken", "app-wt-new", "new-web-1"),
                labelled("/w/primary", "other", "app-primary", "primary-web-1"),
                unscoped_primary,
            ],
            unlabelled: Vec::new(),
            ..Inventory::default()
        };
        let owned = inventory.owned_by("/w/wt", None, &CheckoutRenderInfo::default(), true);
        let names = owned
            .resources
            .iter()
            .map(|resource| resource.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["new-web-1", "old-web-1"]);
    }

    #[test]
    fn groups_collect_one_entry_per_checkout_path() {
        let inventory = Inventory {
            labelled: vec![
                labelled("/w/one", "aaaa", "app-one", "web"),
                labelled("/w/one/", "aaaa", "app-one", "db"),
                labelled("/w/two", "bbbb", "app-two", "web"),
            ],
            unlabelled: Vec::new(),
            ..Inventory::default()
        };
        let groups = inventory.groups();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].resources.len(), 2);
        assert_eq!(groups[1].resources.len(), 1);
    }

    #[test]
    fn network_project_matches_the_longest_known_prefix() {
        let projects = vec!["app".to_owned(), "app-dev".to_owned()];
        assert_eq!(
            network_project("app-dev_wt_default", &projects),
            Some("app-dev".to_owned())
        );
        assert_eq!(
            network_project("app_default", &projects),
            Some("app".to_owned())
        );
        assert_eq!(network_project("other_default", &projects), None);
        assert_eq!(network_project("app_", &projects), None);
    }

    #[test]
    fn a_symlinked_prefix_still_names_the_same_checkout() {
        let temp = tempfile::tempdir().expect("temporary fixture root");
        let real = temp.path().join("checkout");
        std::fs::create_dir(&real).expect("checkout");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        assert!(same_path(
            &real.display().to_string(),
            &real.display().to_string()
        ));
        assert!(same_path(
            &link.display().to_string(),
            &real.display().to_string()
        ));
        assert!(!same_path(
            &link.display().to_string(),
            &temp.path().join("other").display().to_string()
        ));
        // A dead checkout only compares textually.
        let gone = temp.path().join("gone");
        assert!(same_path(
            &gone.display().to_string(),
            &gone.display().to_string()
        ));
        assert!(!same_path(
            &link.display().to_string(),
            &gone.display().to_string()
        ));
    }

    #[test]
    fn retirement_releases_the_checkouts_routes_only() {
        let temp = tempfile::tempdir().expect("temporary fixture root");
        let gateway_home = temp.path().join("gateway");
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&gateway_home)
            .expect("gateway home");
        let _gateway = crate::runner::gateway_client::paths::set_test_gateway_home(&gateway_home);
        let effigy_home = temp.path().join("effigy");
        std::fs::create_dir_all(&effigy_home).expect("isolated effigy home");
        let checkout = temp.path().join("worker");
        std::fs::create_dir(&checkout).expect("checkout");
        let checkout_label = checkout.display().to_string();
        let other_checkout = temp.path().join("other");
        std::fs::create_dir(&other_checkout).expect("other checkout");

        effigy_containers::with_test_effigy_home(&effigy_home, || {
            let path = &gateway_home;
            for (domain, project) in [
                ("dormant.test", checkout_label.clone()),
                ("other.test", other_checkout.display().to_string()),
            ] {
                upsert_desired_routes(
                    path,
                    &[DesiredRoute {
                        target: Some("127.0.0.1:19900".to_owned()),
                        ..DesiredRoute::new(domain, &project, "container")
                    }],
                )
                .expect("register route");
            }

            let release =
                release_gateway(&checkout_label).expect("release the checkout's gateway state");
            assert_eq!(release.routes, vec!["dormant.test".to_owned()]);
            let domains = load_desired_routes(path)
                .expect("desired routes")
                .into_iter()
                .map(|route| route.domain)
                .collect::<Vec<_>>();
            assert_eq!(domains, vec!["other.test".to_owned()]);
        });
    }

    #[test]
    fn a_stopped_profile_is_never_queried_even_when_it_is_the_endpoint() {
        assert_eq!(
            queried_profiles(
                "effigy-release",
                ["effigy", "effigy-release"],
                &["effigy-release"]
            ),
            vec!["effigy".to_owned()]
        );
    }
}
