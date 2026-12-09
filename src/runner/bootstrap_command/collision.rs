use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use effigy_bootstrap::BootstrapError;
use effigy_manifest::TaskManifest;

use crate::runner::container_command::{
    gateway_registration::declared_route_claims, profile_inventory::list_volumes,
};
use crate::runner::gateway_client::{desired::load_desired_routes, paths::active_home};

fn canonical(path: &Path) -> std::path::PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

pub(super) fn owner_is_foreign(root: &Path, owner: Option<&str>, has_record: bool) -> bool {
    match owner {
        Some(path) => {
            let path = canonical(Path::new(path));
            path != root && !(has_record && path.starts_with(root.join(".effigy/state/objects")))
        }
        None => !has_record,
    }
}

pub(super) fn route_collides(root: &Path, domain: &str, route_domain: &str, owner: &str) -> bool {
    domain == route_domain && canonical(Path::new(owner)) != root
}

pub(super) fn volume_collides(name: &str, project: &str, declared: bool, has_record: bool) -> bool {
    !has_record && (name.starts_with(&format!("{project}_")) || declared)
}

/// Inventory only: no runtime start, route registration, or checkout identity allocation.
pub(super) fn collisions(
    checkout: &Path,
    manifest: &TaskManifest,
) -> Result<Vec<String>, BootstrapError> {
    let Some(containers) = &manifest.containers else {
        return Ok(Vec::new());
    };
    let routes = active_home(None)
        .and_then(|home| load_desired_routes(&home))
        .map_err(|error| {
            BootstrapError::task_invocation(format!("cannot inspect gateway routes: {error}"))
        })?;
    let root = canonical(checkout);
    let mut found = Vec::new();
    for (name, config) in &containers.environments {
        if config.share_runtime_identity {
            continue;
        }
        let policy = effigy_containers::load_container_policy_for_inspection(checkout, Some(name))
            .map_err(|error| {
                BootstrapError::task_invocation(format!(
                    "cannot inspect container `{name}`: {error}"
                ))
            })?;
        for claim in declared_route_claims(&policy)
            .into_iter()
            .filter(|claim| claim.shared_project.is_none())
        {
            for route in routes
                .iter()
                .filter(|route| route_collides(&root, &claim.domain, &route.domain, &route.project))
            {
                found.push(format!(
                    "gateway route `{}` belongs to {}",
                    route.domain, route.project
                ));
            }
        }
        let has_record = effigy_core::worktree_scope::load_checkout_token(checkout)
            .map_err(|error| BootstrapError::task_invocation(error.to_string()))?
            .is_some()
            && crate::runner::environment::record(&policy).is_some();
        let running = effigy_containers::exec::colima_is_running_with_deadline(
            &policy,
            checkout,
            Some(Instant::now() + Duration::from_secs(5)),
        )
        .unwrap_or(false);
        if !running {
            continue;
        }
        if let Ok(rows) = effigy_containers::exec::list_compose_containers_for_policy_including_stopped_with_timeout(checkout, &policy, Duration::from_secs(5)) {
            for row in rows {
                let output = effigy_containers::exec::inspect_containers_for_policy(
                    checkout, &policy, std::slice::from_ref(&row.container_name),
                    Some(Instant::now() + Duration::from_secs(5)),
                );
                let label = output.ok().and_then(|output| {
                    let value: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
                    value.as_array()?.first()?.pointer("/Config/Labels/com.effigy.checkout")?.as_str().map(str::to_owned)
                });
                let owner = label.as_deref().filter(|value| !value.is_empty())
                    .or(row.working_dir.as_deref().filter(|value| !value.is_empty()));
                if owner_is_foreign(&root, owner, has_record) {
                    found.push(format!("container `{}` in project `{}` belongs to {}", row.container_name, policy.project_name, owner.unwrap_or("an unknown checkout")));
                }
            }
        }

        if !has_record {
            if let Ok(volumes) = list_volumes(checkout, &policy.profile) {
                for volume in volumes {
                    if volume_collides(
                        &volume.name,
                        &policy.project_name,
                        policy
                            .managed_volumes
                            .iter()
                            .any(|declared| declared.name == volume.name),
                        has_record,
                    ) {
                        found.push(format!(
                            "volume `{}` in project `{}`",
                            volume.name, policy.project_name
                        ));
                    }
                }
            }
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

pub(super) fn decide<F>(
    checkout: &Path,
    explicit: bool,
    interactive: bool,
    probe: impl FnOnce() -> Result<Vec<String>, BootstrapError>,
    mut prompt: F,
) -> Result<(), BootstrapError>
where
    F: FnMut(&[String]) -> Result<bool, BootstrapError>,
{
    let scoped = effigy_core::worktree_scope::resolve(checkout)
        .map_err(|error| BootstrapError::task_invocation(error.to_string()))?
        .is_some();
    if scoped {
        return Ok(());
    }
    if explicit {
        return mark(checkout);
    }
    let found = probe()?;
    if found.is_empty() {
        return Ok(());
    }
    if interactive && prompt(&found)? {
        return mark(checkout);
    }
    Err(BootstrapError::task_invocation(format!("bootstrap found existing resources:\n  {}\nUse `effigy bootstrap --ephemeral` to isolate this checkout; no setup, seed, or start was run.", found.join("\n  "))))
}

fn mark(checkout: &Path) -> Result<(), BootstrapError> {
    effigy_core::worktree_scope::mark_ephemeral_clone(checkout).map_err(|error| {
        BootstrapError::task_invocation(format!("cannot enable ephemeral scope: {error}"))
    })
}

pub(super) fn prompt(found: &[String]) -> Result<bool, BootstrapError> {
    eprintln!(
        "bootstrap found existing resources:\n  {}",
        found.join("\n  ")
    );
    loop {
        eprint!("Use ephemeral mode for this checkout (`effigy.runtimeScope = ephemeral`) so it gets isolated containers, volumes, and routes? [Y/n] ");
        io::stderr()
            .flush()
            .map_err(|error| BootstrapError::task_invocation(error.to_string()))?;
        let mut answer = String::new();
        if io::stdin()
            .read_line(&mut answer)
            .map_err(|error| BootstrapError::task_invocation(error.to_string()))?
            == 0
        {
            return Ok(false);
        }
        match answer.trim().to_ascii_lowercase().as_str() {
            "" | "y" | "yes" => {
                eprintln!("ephemeral scope enabled");
                return Ok(true);
            }
            "n" | "no" => return Ok(false),
            _ => eprintln!("Please answer y or n."),
        }
    }
}
