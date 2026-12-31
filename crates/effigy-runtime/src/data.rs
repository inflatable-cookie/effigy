use effigy_ui::steps::ProgressFrame;
mod cache;
mod planning;
mod progress;
mod report;
mod transfer;
mod volume_io;
mod volumes;

use std::path::Path;
use std::process::Output;

use effigy_catalog::volumes::{
    remove_volume_command, DockerCommand, ManagedVolume, VolumeIdentity,
};
use effigy_containers::{
    annotate_workspace_extra_mount_decisions, cache_list_global_report, cache_list_report,
    cache_prune_report, data_list_report, data_transfer_report,
    exec::{runtime_backend_is_running, selected_backend_label, RunningComposeContainerInventory},
    load_container_policy, load_container_policy_for_creation, validate_compose_backend_runtime,
    validate_container_policy, volume_list_report, volume_prune_report, ContainerCachePruneEntry,
    ContainerCacheVolumeEntry, ContainerCommandReport, ContainerDataTransferAction,
    ContainerDataVolumeEntry, ContainerVolumePruneEntry, EffectiveContainerPolicy,
    VolumeDiscoveryFailure,
};

use crate::EffigyRuntimeError;
use cache::{collect_global_cache_inventory, project_is_running, verify_cache_prune_checkout};
use planning::{cache_kind_label, cache_scope_label, ensure_cache_prune_target_is_stopped};
use progress::{CacheVolumeProgress, PROBE_VOLUME_INSPECT, PROBE_VOLUME_REMOVE};
pub use report::RegisteredGatewayRoute;
use report::{
    annotate_registered_gateway_routes, annotate_shared_service_notes, annotate_warning_lines,
    render_container_report,
};
use transfer::{resolve_managed_volume, validate_transfer_path};
pub use volume_io::volume_identities;
use volume_io::{hydrate_managed_volumes, run_volume_transfer};
pub use volumes::{checkout_state, CheckoutState};
use volumes::{
    collect_global_volume_entries, collect_repo_volume_entries, discovery_failure, endpoint_failed,
    verify_repo_prune_volume,
};

pub fn run_container_data_list<F>(
    repo_root: &Path,
    name: Option<&str>,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    let policy = load_container_policy(repo_root, name)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    validate_container_policy(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    // Data list reads volume state and never applies Compose, so the
    // apply-time backend preflight has no effect to admit here.

    let colima_running = runtime_backend_is_running(&policy, repo_root)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    let volumes = hydrate_managed_volumes(
        repo_root,
        &policy,
        colima_running,
        &run_runtime_volume_capture,
    )?
    .into_iter()
    .map(|volume| ContainerDataVolumeEntry {
        name: volume.name,
        service: volume.service,
        persist: volume.persist,
        size_bytes: volume.size_bytes,
        mount_point: volume.mount_point,
    })
    .collect::<Vec<_>>();

    Ok(render_container_report(
        data_list_report(&policy, colima_running, &volumes),
        output_json,
    ))
}

pub fn run_container_cache_list<F>(
    repo_root: &Path,
    name: Option<&str>,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    CacheVolumeProgress::run(PROBE_VOLUME_INSPECT, |progress| {
        list_cache_for_repo(
            repo_root,
            name,
            output_json,
            &run_runtime_volume_capture,
            progress,
        )
    })
}

fn list_cache_for_repo<F>(
    repo_root: &Path,
    name: Option<&str>,
    output_json: bool,
    run_runtime_volume_capture: &F,
    progress: &CacheVolumeProgress,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    progress.update(|_| {
        ProgressFrame::new(format!(
            "inspecting cache volumes for `{}`",
            repo_root.display()
        ))
        .label("Inspecting cache volumes")
    });
    let policy = load_container_policy(repo_root, name)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    validate_container_policy(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    // Cache list reads volume state and never applies Compose, so the
    // apply-time backend preflight has no effect to admit here.

    let colima_running = runtime_backend_is_running(&policy, repo_root)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    let caches = hydrate_managed_volumes(
        repo_root,
        &policy,
        colima_running,
        run_runtime_volume_capture,
    )?
    .into_iter()
    .filter_map(cache_volume_entry)
    .collect::<Vec<_>>();
    progress.update(|_| {
        ProgressFrame::new(format!(
            "inspecting cache volumes for `{}`",
            repo_root.display()
        ))
        .count(Some((caches.len() as u64, caches.len() as u64)))
        .event(Some(format!("listed {} cache volumes", caches.len())))
        .label("Inspecting cache volumes")
    });

    Ok(render_container_report(
        cache_list_report(&policy, colima_running, &caches),
        output_json,
    ))
}

pub fn run_container_cache_list_under_path<F>(
    scope_root: &Path,
    name: Option<&str>,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError> + Copy,
{
    CacheVolumeProgress::run(PROBE_VOLUME_INSPECT, |progress| {
        let repos = crate::read::discover_effigy_repos_under(scope_root);
        let total = repos.len() as u64;
        progress.update(|_| {
            ProgressFrame::new("inspecting cache volumes")
                .count(Some((0, total)))
                .event(Some(format!("found {total} repos")))
        });
        let mut rendered = Vec::new();
        for (index, repo_root) in repos.into_iter().enumerate() {
            progress.update(|_| {
                ProgressFrame::new(format!(
                    "inspecting cache volumes for `{}`",
                    repo_root.display()
                ))
                .count(Some((index as u64 + 1, total)))
                .label("Inspecting cache volumes")
            });
            match list_cache_for_repo(
                &repo_root,
                name,
                output_json,
                &run_runtime_volume_capture,
                progress,
            ) {
                Ok(output) => rendered.push(output),
                Err(error) => {
                    rendered.push(format!("[warn] skipped `{}`: {error}", repo_root.display()))
                }
            }
        }
        if rendered.is_empty() {
            return Ok(format!(
                "[info] no Effigy repos found under {}",
                scope_root.display()
            ));
        }
        Ok(rendered.join("\n"))
    })
}

fn reject_global_kind_filter(kind: Option<&str>) -> Result<(), EffigyRuntimeError> {
    if kind.is_some() {
        return Err(EffigyRuntimeError::task_invocation(
            "global cache --kind is no longer supported; cache kinds are not classified".to_owned(),
        ));
    }
    Ok(())
}

pub fn run_container_cache_list_all<FL, F>(
    cwd: &Path,
    profile: Option<&str>,
    project_filter: Option<&str>,
    kind_filter: Option<&str>,
    output_json: bool,
    discover_running: FL,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    FL: Fn() -> RunningComposeContainerInventory,
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    reject_global_kind_filter(kind_filter)?;
    CacheVolumeProgress::run(PROBE_VOLUME_INSPECT, |progress| {
        progress.update(|_| ProgressFrame::new("inspecting cache volumes"));
        let resolved_profile = effigy_containers::backend::global_endpoint(profile);
        let inventory = collect_global_cache_inventory(
            cwd,
            &resolved_profile,
            discover_running(),
            &run_runtime_volume_capture,
        )?;
        let caches = inventory
            .entries
            .into_iter()
            .filter(|cache| {
                project_filter.is_none_or(|project| cache.project_name.as_deref() == Some(project))
                    && kind_filter.is_none_or(|kind| cache.kind == kind)
            })
            .collect::<Vec<_>>();
        progress.update(|_| {
            ProgressFrame::new("inspecting cache volumes")
                .count(Some((caches.len() as u64, caches.len() as u64)))
                .event(Some(format!("listed {} cache volumes", caches.len())))
        });
        let scope_label =
            cache_scope_label("profile-wide cache inventory", project_filter, kind_filter);

        let mut report = cache_list_global_report(&resolved_profile, &scope_label, &caches);
        annotate_inventory_failures(
            &mut report,
            &inventory.failures,
            "Incomplete runtime discovery",
        );
        Ok(render_container_report(report, output_json))
    })
}

pub fn run_container_cache_prune<F>(
    repo_root: &Path,
    name: Option<&str>,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    CacheVolumeProgress::run(PROBE_VOLUME_INSPECT, |progress| {
        progress.update(|_| ProgressFrame::new("inspecting cache volumes"));
        let policy = load_container_policy(repo_root, name)
            .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
        validate_container_policy(repo_root, &policy)
            .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
        // Cache prune removes named volumes through the runtime's volume
        // commands after proving the stack stopped; it never applies Compose,
        // so the apply-time backend preflight has no effect to admit here.

        ensure_cache_prune_target_is_stopped(
            &policy.name,
            project_is_running(repo_root, &policy.project_name)?,
        )?;

        let volumes =
            hydrate_managed_volumes(repo_root, &policy, false, &run_runtime_volume_capture)?;
        let endpoint = volume_io::policy_endpoint(repo_root, &policy)?;
        let caches = volumes
            .iter()
            .filter(|volume| volume.cache_kind().is_some())
            .map(|volume| volume.name.clone())
            .collect::<Vec<_>>();
        let identities = volume_identities(
            repo_root,
            &endpoint,
            &policy.project_name,
            &caches,
            &run_runtime_volume_capture,
        )?;
        let cache_total = caches.len() as u64;
        progress.update(|_| {
            ProgressFrame::new("removing cache volumes")
                .count(Some((0, cache_total)))
                .event(Some(format!("listed {cache_total} cache volumes")))
                .waiting_for(PROBE_VOLUME_REMOVE)
        });
        let mut entries = Vec::new();
        let mut warnings = Vec::new();
        let mut done = 0u64;
        for volume in volumes {
            let Some(kind) = volume.cache_kind() else {
                continue;
            };
            done += 1;
            match identities.get(&volume.name) {
                Some(VolumeIdentity::Owned) => {}
                Some(VolumeIdentity::Lookalike(reason)) => {
                    warnings.push(format!(
                        "left {reason}; it was not created for this environment"
                    ));
                    progress.update(|_| {
                        ProgressFrame::new(format!("skipping cache volume `{}`", volume.name))
                            .count(Some((done, cache_total)))
                            .event(Some(format!("left {reason}")))
                    });
                    continue;
                }
                Some(VolumeIdentity::Absent) | None => {
                    progress.update(|_| {
                        ProgressFrame::new(format!("skipping cache volume `{}`", volume.name))
                            .count(Some((done, cache_total)))
                            .event(Some("volume absent".to_owned()))
                    });
                    continue;
                }
            }
            progress.update(|_| {
                ProgressFrame::new(format!("removing cache volume `{}`", volume.name))
                    .count(Some((done, cache_total)))
            });
            run_runtime_volume_capture(repo_root, &endpoint, &remove_volume_command(&volume.name))?;
            progress.update(|_| {
                ProgressFrame::new(format!("removing cache volume `{}`", volume.name))
                    .count(Some((done, cache_total)))
                    .event(Some(format!("removed `{}`", volume.name)))
            });
            entries.push(ContainerCachePruneEntry {
                name: volume.name,
                kind: cache_kind_label(kind).to_owned(),
                size_bytes: volume.size_bytes,
                project_name: Some(policy.project_name.clone()),
                removed: true,
                in_use: false,
            });
        }

        let mut report = cache_prune_report(&format!("container `{}`", policy.name), &entries);
        annotate_warning_lines(&mut report, &warnings);
        Ok(render_container_report(report, output_json))
    })
}

pub fn run_container_cache_prune_all<FL, F>(
    cwd: &Path,
    profile: Option<&str>,
    project_filter: Option<&str>,
    kind_filter: Option<&str>,
    output_json: bool,
    discover_running: FL,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    FL: Fn() -> RunningComposeContainerInventory,
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    reject_global_kind_filter(kind_filter)?;
    CacheVolumeProgress::run(PROBE_VOLUME_INSPECT, |progress| {
        progress.update(|_| ProgressFrame::new("inspecting cache volumes"));
        let resolved_profile = effigy_containers::backend::global_endpoint(profile);
        let inventory = collect_global_cache_inventory(
            cwd,
            &resolved_profile,
            discover_running(),
            &run_runtime_volume_capture,
        )?;
        let caches = inventory
            .entries
            .into_iter()
            .filter(|cache| {
                project_filter.is_none_or(|project| cache.project_name.as_deref() == Some(project))
                    && kind_filter.is_none_or(|kind| cache.kind == kind)
            })
            .collect::<Vec<_>>();
        let total = caches.len() as u64;
        progress.update(|_| {
            ProgressFrame::new("removing cache volumes")
                .count(Some((0, total)))
                .event(Some(format!("listed {total} cache volumes")))
                .waiting_for(PROBE_VOLUME_REMOVE)
        });
        let mut entries = Vec::new();
        let mut warnings = Vec::new();
        let mut failures = inventory.failures;
        for (index, cache) in caches.into_iter().enumerate() {
            let done = index as u64 + 1;
            let name = cache.name.clone();
            let removal = if cache.in_use {
                Err(format!("volume `{name}` is in use"))
            } else {
                verify_cache_prune_checkout(&name, &inventory.metadata[&name])
            };
            let removed = if let Err(reason) = &removal {
                progress.update(|_| {
                    ProgressFrame::new(format!("skipping cache volume `{name}`"))
                        .count(Some((done, total)))
                        .event(Some(reason.clone()))
                });
                if !cache.in_use {
                    warnings.push(format!("left {reason}"));
                }
                false
            } else {
                remove_cleanup_volume(
                    cwd,
                    &resolved_profile,
                    &name,
                    &run_runtime_volume_capture,
                    &mut failures,
                    progress,
                    (done, total),
                )
            };
            entries.push(ContainerCachePruneEntry {
                name: cache.name,
                kind: cache.kind,
                size_bytes: cache.size_bytes,
                project_name: cache.project_name,
                removed,
                in_use: cache.in_use,
            });
        }
        let scope_label =
            cache_scope_label("profile-wide cache inventory", project_filter, kind_filter);

        let mut report = cache_prune_report(&scope_label, &entries);
        report.json["profile"] = resolved_profile.into();
        annotate_warning_lines(&mut report, &warnings);
        render_cleanup_report(report, &failures, output_json)
    })
}

fn annotate_inventory_failures(
    report: &mut ContainerCommandReport,
    failures: &[VolumeDiscoveryFailure],
    partial_message: &str,
) {
    report.json["complete"] = failures.is_empty().into();
    report.json["failures"] = serde_json::json!(failures);
    if !failures.is_empty() {
        let details = failures
            .iter()
            .map(|failure| format!("- {failure}"))
            .collect::<Vec<_>>();
        report.success_text = format!(
            "[partial] {partial_message}\n{}\n{}",
            details.join("\n"),
            report.success_text
        );
    }
}

fn render_cleanup_report(
    mut report: ContainerCommandReport,
    failures: &[VolumeDiscoveryFailure],
    output_json: bool,
) -> Result<String, EffigyRuntimeError> {
    let failures = failures
        .iter()
        .filter(|failure| failure.stage != "repo-ownership")
        .cloned()
        .collect::<Vec<_>>();
    annotate_inventory_failures(&mut report, &failures, "Volume cleanup incomplete");
    if failures.is_empty() {
        Ok(render_container_report(report, output_json))
    } else {
        report.json["ok"] = false.into();
        Err(EffigyRuntimeError::PartialVolumeCleanup {
            report: Box::new(report),
            output_json,
        })
    }
}

fn volume_removal_in_use(error: &EffigyRuntimeError) -> bool {
    // Recognize explicit volume conflicts, not generic transport failures.
    let EffigyRuntimeError::TaskInvocation(message) = error else {
        return false;
    };
    let message = message.to_ascii_lowercase();
    message.contains("volume is in use") || message.contains("volume is being used")
}

fn remove_cleanup_volume<F>(
    cwd: &Path,
    profile: &str,
    name: &str,
    capture: &F,
    failures: &mut Vec<VolumeDiscoveryFailure>,
    progress: &CacheVolumeProgress,
    count: (u64, u64),
) -> bool
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    if endpoint_failed(failures, profile) {
        progress.update(|_| {
            ProgressFrame::new(format!("skipping volume `{name}`"))
                .count(Some(count))
                .event(Some(format!("earlier removal failed on `{profile}`")))
        });
        return false;
    }
    progress.update(|_| ProgressFrame::new(format!("removing volume `{name}`")).count(Some(count)));
    let (removed, event) = match capture(cwd, profile, &remove_volume_command(name)) {
        Ok(_) => (true, format!("removed `{name}`")),
        Err(error) => {
            failures.push(discovery_failure(
                profile,
                if volume_removal_in_use(&error) {
                    "volume-in-use"
                } else {
                    "volume-remove"
                },
                format!("`{name}`: {error}"),
            ));
            (false, format!("removal failed for `{name}`"))
        }
    };
    progress.update(|_| {
        ProgressFrame::new(event.clone())
            .count(Some(count))
            .event(Some(event))
    });
    removed
}

pub fn run_container_volume_list<F>(
    cwd: &Path,
    orphans_only: bool,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    CacheVolumeProgress::run(PROBE_VOLUME_INSPECT, |progress| {
        progress.update(|_| ProgressFrame::new("inspecting managed volumes"));
        let inventory =
            collect_global_volume_entries(cwd, orphans_only, &run_runtime_volume_capture);
        let volumes = &inventory.entries;
        progress.update(|_| {
            ProgressFrame::new("inspecting managed volumes")
                .count(Some((volumes.len() as u64, volumes.len() as u64)))
                .event(Some(format!("listed {} volumes", volumes.len())))
        });
        Ok(render_container_report(
            volume_list_report(
                "global runtime volume inventory",
                orphans_only.then_some("orphans"),
                volumes,
                &inventory.failures,
            ),
            output_json,
        ))
    })
}

pub fn run_container_volume_list_for_repo<F>(
    repo_root: &Path,
    orphans_only: bool,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    CacheVolumeProgress::run(PROBE_VOLUME_INSPECT, |progress| {
        progress.update(|_| {
            ProgressFrame::new(format!("inspecting volumes for `{}`", repo_root.display()))
                .label("Inspecting volumes")
        });
        let inventory =
            collect_repo_volume_entries(repo_root, orphans_only, &run_runtime_volume_capture)?;
        let volumes = &inventory.entries;
        progress.update(|_| {
            ProgressFrame::new(format!("inspecting volumes for `{}`", repo_root.display()))
                .count(Some((volumes.len() as u64, volumes.len() as u64)))
                .event(Some(format!("listed {} volumes", volumes.len())))
                .label("Inspecting volumes")
        });
        Ok(render_container_report(
            volume_list_report(
                &format!("repo volume inventory for {}", repo_root.display()),
                orphans_only.then_some("dormant"),
                volumes,
                &inventory.failures,
            ),
            output_json,
        ))
    })
}

pub fn run_container_volume_prune_global<F>(
    cwd: &Path,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    CacheVolumeProgress::run(PROBE_VOLUME_INSPECT, |progress| {
        progress.update(|_| ProgressFrame::new("inspecting managed volumes"));
        let inventory = collect_global_volume_entries(cwd, true, &run_runtime_volume_capture);
        inventory.require_readable_endpoint()?;
        let volumes = inventory
            .entries
            .iter()
            .filter(|volume| inventory.endpoint_is_complete(&volume.profile))
            .filter_map(|volume| {
                inventory
                    .global_prune_candidates
                    .get(&(volume.profile.clone(), volume.name.clone()))
                    .map(|checkout| (volume.clone(), checkout))
            })
            .collect::<Vec<_>>();
        let total = volumes.len() as u64;
        progress.update(|_| {
            ProgressFrame::new("removing volumes")
                .count(Some((0, total)))
                .event(Some(format!("listed {total} volumes")))
                .waiting_for(PROBE_VOLUME_REMOVE)
        });
        let mut entries = Vec::new();
        let mut failures = inventory.failures;
        let mut warnings = failures
            .iter()
            .filter(|failure| failure.stage == "repo-ownership")
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        for (index, (volume, checkout)) in volumes.into_iter().enumerate() {
            let done = index as u64 + 1;
            let name = volume.name.clone();
            if volume.in_use {
                progress.update(|_| {
                    ProgressFrame::new(format!("skipping volume `{name}`"))
                        .count(Some((done, total)))
                        .event(Some(format!("`{name}` in use")))
                });
                entries.push(ContainerVolumePruneEntry {
                    name: volume.name,
                    backend: volume.backend,
                    profile: volume.profile,
                    project_name: volume.project_name,
                    size_bytes: volume.size_bytes,
                    removed: false,
                    in_use: true,
                    orphan_reason: volume.orphan_reason,
                });
                continue;
            }
            let removed = match checkout.recheck(&name) {
                Ok(()) => remove_cleanup_volume(
                    cwd,
                    &volume.profile,
                    &name,
                    &run_runtime_volume_capture,
                    &mut failures,
                    progress,
                    (done, total),
                ),
                Err(reason) => {
                    warnings.push(format!("left {reason}"));
                    false
                }
            };
            entries.push(ContainerVolumePruneEntry {
                name: volume.name,
                backend: volume.backend,
                profile: volume.profile,
                project_name: volume.project_name,
                size_bytes: volume.size_bytes,
                removed,
                in_use: false,
                orphan_reason: volume.orphan_reason,
            });
        }
        let mut report =
            volume_prune_report("global runtime volume inventory", "orphans", &entries);
        annotate_warning_lines(&mut report, &warnings);
        render_cleanup_report(report, &failures, output_json)
    })
}

pub fn run_container_volume_prune_for_repo<F>(
    repo_root: &Path,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    CacheVolumeProgress::run(PROBE_VOLUME_INSPECT, |progress| {
        progress.update(|_| {
            ProgressFrame::new(format!("inspecting volumes for `{}`", repo_root.display()))
                .label("Inspecting volumes")
        });
        let mut inventory =
            collect_repo_volume_entries(repo_root, false, &run_runtime_volume_capture)?;
        inventory.require_readable_endpoint()?;
        let mut candidates = std::mem::take(&mut inventory.entries);
        // Check ownership of in-use rows for the anonymous skip count even
        // when unresolved ownership kept them out of the orphan classification.
        candidates
            .retain(|volume| volume.orphaned || volume.persist == Some(true) || volume.in_use);
        let mut persistent_skipped = 0u64;
        let mut unverified_skipped = 0u64;
        let mut disappeared_skipped = 0u64;
        let mut verified = Vec::new();
        for volume in candidates {
            if !inventory.endpoint_is_complete(&volume.profile) {
                continue;
            }
            match verify_repo_prune_volume(repo_root, &volume, &run_runtime_volume_capture, true) {
                Ok(false) => unverified_skipped += 1,
                Ok(true) if volume.persist == Some(true) => persistent_skipped += 1,
                Ok(true) if volume.orphaned => verified.push(volume),
                Ok(true) => {}
                Err(error) => inventory.failures.push(discovery_failure(
                    &volume.profile,
                    "volume-inspect",
                    error,
                )),
            }
        }

        // Refresh activity and labels before any removal. A failed recheck
        // invalidates even candidates already verified on that endpoint.
        let mut ready = Vec::new();
        if !verified.is_empty() {
            let refreshed =
                collect_repo_volume_entries(repo_root, false, &run_runtime_volume_capture)?;
            inventory.failures.extend(refreshed.failures);
            for profile in &inventory.profiles {
                if !refreshed.profiles.contains(profile) {
                    inventory.failures.push(discovery_failure(
                        profile,
                        "volume-list",
                        "endpoint unavailable during recheck",
                    ));
                }
            }
            for mut volume in verified {
                if !inventory.endpoint_is_complete(&volume.profile) {
                    continue;
                }
                let Some(current) = refreshed
                    .entries
                    .iter()
                    .find(|entry| entry.profile == volume.profile && entry.name == volume.name)
                else {
                    disappeared_skipped += 1;
                    continue;
                };
                match verify_repo_prune_volume(
                    repo_root,
                    current,
                    &run_runtime_volume_capture,
                    false,
                ) {
                    Ok(false) => unverified_skipped += 1,
                    Ok(true) if current.in_use || current.orphaned => {
                        volume.in_use |= current.in_use;
                        ready.push(volume);
                    }
                    Ok(true) => {}
                    Err(error) => inventory.failures.push(discovery_failure(
                        &volume.profile,
                        "volume-inspect",
                        error,
                    )),
                }
            }
        }
        inventory.failures.sort();
        inventory.failures.dedup();
        inventory.require_readable_endpoint()?;
        ready.retain(|volume| inventory.endpoint_is_complete(&volume.profile));

        let total = ready.len() as u64;
        progress.update(|_| {
            ProgressFrame::new("removing volumes")
                .count(Some((0, total)))
                .event(Some(format!("listed {total} volumes")))
                .waiting_for(PROBE_VOLUME_REMOVE)
        });
        let mut entries = Vec::new();
        for (index, volume) in ready.into_iter().enumerate() {
            let done = index as u64 + 1;
            let name = volume.name.clone();
            if volume.in_use {
                progress.update(|_| {
                    ProgressFrame::new(format!("skipping volume `{name}`"))
                        .count(Some((done, total)))
                        .event(Some(format!("`{name}` in use")))
                });
                entries.push(ContainerVolumePruneEntry {
                    name: volume.name,
                    backend: volume.backend,
                    profile: volume.profile,
                    project_name: volume.project_name,
                    size_bytes: volume.size_bytes,
                    removed: false,
                    in_use: true,
                    orphan_reason: volume.orphan_reason,
                });
                continue;
            }
            let removed = remove_cleanup_volume(
                repo_root,
                &volume.profile,
                &name,
                &run_runtime_volume_capture,
                &mut inventory.failures,
                progress,
                (done, total),
            );
            entries.push(ContainerVolumePruneEntry {
                name: volume.name,
                backend: volume.backend,
                profile: volume.profile,
                project_name: volume.project_name,
                size_bytes: volume.size_bytes,
                removed,
                in_use: false,
                orphan_reason: volume.orphan_reason,
            });
        }
        let mut report = volume_prune_report(
            &format!("repo volume inventory for {}", repo_root.display()),
            "dormant",
            &entries,
        );
        report.json["persistent_skipped_count"] = persistent_skipped.into();
        report.json["unverified_skipped_count"] = unverified_skipped.into();
        report.json["disappeared_skipped_count"] = disappeared_skipped.into();
        if persistent_skipped + unverified_skipped + disappeared_skipped > 0 {
            report.success_text.push_str(&format!(
                "\n[info] additionally skipped {persistent_skipped} persistent, {unverified_skipped} unverified and {disappeared_skipped} disappeared volume(s)"
            ));
        }
        render_cleanup_report(report, &inventory.failures, output_json)
    })
}

pub fn run_container_data_export<F>(
    repo_root: &Path,
    name: Option<&str>,
    volume_name: &str,
    archive_path: &Path,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    run_container_data_transfer(
        repo_root,
        name,
        volume_name,
        archive_path,
        output_json,
        ContainerDataTransferAction::Export,
        run_runtime_volume_capture,
    )
}

pub fn run_container_data_import<F>(
    repo_root: &Path,
    name: Option<&str>,
    volume_name: &str,
    archive_path: &Path,
    output_json: bool,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    run_container_data_transfer(
        repo_root,
        name,
        volume_name,
        archive_path,
        output_json,
        ContainerDataTransferAction::Import,
        run_runtime_volume_capture,
    )
}

fn run_container_data_transfer<F>(
    repo_root: &Path,
    name: Option<&str>,
    volume_name: &str,
    archive_path: &Path,
    output_json: bool,
    action: ContainerDataTransferAction,
    run_runtime_volume_capture: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&Path, &str, &DockerCommand) -> Result<Output, EffigyRuntimeError>,
{
    let policy = load_container_policy(repo_root, name)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    validate_container_policy(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    // Export and import run one throwaway volume container through the
    // runtime's own run command; Compose is never applied, so the apply-time
    // backend preflight has no effect to admit here.
    validate_transfer_path(archive_path, action)?;
    if !runtime_backend_is_running(&policy, repo_root)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?
    {
        return Err(EffigyRuntimeError::task_invocation(format!(
            "{} runtime is not available for container `{}`",
            selected_backend_label(&policy, repo_root),
            policy.name
        )));
    }

    let volume = resolve_managed_volume(&policy, volume_name)?;
    run_volume_transfer(
        repo_root,
        &policy,
        &volume,
        archive_path,
        action,
        &run_runtime_volume_capture,
    )?;
    let report = data_transfer_report(
        &policy,
        action,
        &ContainerDataVolumeEntry {
            name: volume.name,
            service: volume.service,
            persist: volume.persist,
            size_bytes: volume.size_bytes,
            mount_point: volume.mount_point,
        },
        archive_path,
    );
    Ok(render_container_report(report, output_json))
}

pub fn run_container_data_pull_production<FShared, FReady, FGateway, FHook>(
    repo_root: &Path,
    name: Option<&str>,
    output_json: bool,
    ensure_shared_services_running: FShared,
    wait_for_container_ready: FReady,
    register_gateway_routes: FGateway,
    execute_pull_production_hook: FHook,
) -> Result<String, EffigyRuntimeError>
where
    FShared: Fn(&EffectiveContainerPolicy) -> Result<Vec<String>, EffigyRuntimeError>,
    FReady: Fn(&EffectiveContainerPolicy) -> Result<Option<&'static str>, EffigyRuntimeError>,
    FGateway: Fn(
        &Path,
        &EffectiveContainerPolicy,
    ) -> Result<Vec<RegisteredGatewayRoute>, EffigyRuntimeError>,
    FHook: Fn(&Path, &EffectiveContainerPolicy, &str) -> Result<(), EffigyRuntimeError>,
{
    let mut policy = effigy_containers::prepare_container_policy(repo_root, name)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    validate_container_policy(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    // Pull-production starts the stack, so the apply-time backend preflight
    // (temp-root sharing, nerdctl mounts budget) admits before that apply.
    validate_compose_backend_runtime(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    let hook = policy.pull_production_hook.clone().ok_or_else(|| {
        EffigyRuntimeError::task_invocation(format!(
            "container `{}` does not declare `[containers.{}.data].pull_production`",
            policy.name, policy.name
        ))
    })?;

    let (colima_started, _colima_bringup_guard) =
        effigy_containers::exec::ensure_runtime_backend_running_for_bringup(&policy, repo_root)
            .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    let shared_service_notes = ensure_shared_services_running(&policy)?;
    let (creation_policy, workspace_mount_decisions) =
        load_container_policy_for_creation(repo_root, Some(policy.name.as_str()))
            .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    policy = creation_policy;
    validate_container_policy(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    validate_compose_backend_runtime(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    let up_request = effigy_containers::exec::ComposeUpRequest {
        detached: true,
        build: true,
        remove_orphans: true,
        force_recreate: false,
        no_deps: false,
        services: Vec::new(),
        compose_files_override: None,
    };
    effigy_containers::exec::run_compose_up_with_env_owner(
        repo_root,
        &policy,
        &up_request,
        "docker compose up",
        &[],
        None,
        &mut |_| {},
        None,
        None,
    )
    .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    // The stack is started, so the runtime can be told to keep it up without
    // racing Compose's create/start (effigy#383).
    effigy_containers::policy::restart::apply_after_start(
        repo_root,
        &policy,
        &policy.project_name,
        &policy.compose_files,
        None,
    );
    let health = wait_for_container_ready(&policy)?;
    let gateway_routes = register_gateway_routes(repo_root, &policy)?;
    execute_pull_production_hook(repo_root, &policy, &hook)?;

    let mut report = effigy_containers::data_pull_production_report(
        &policy,
        &effigy_containers::ContainerDataHookResult { hook },
        colima_started,
        health,
    );
    annotate_shared_service_notes(&mut report, &shared_service_notes);
    annotate_registered_gateway_routes(&mut report, &gateway_routes);
    annotate_workspace_extra_mount_decisions(&mut report, &workspace_mount_decisions);
    annotate_warning_lines(
        &mut report,
        &effigy_containers::exec::colima_profile_warnings(&policy, repo_root),
    );
    Ok(render_container_report(report, output_json))
}

fn cache_volume_entry(volume: ManagedVolume) -> Option<ContainerCacheVolumeEntry> {
    let kind = volume.cache_kind()?;
    Some(ContainerCacheVolumeEntry {
        name: volume.name,
        service: volume.service,
        kind: cache_kind_label(kind).to_owned(),
        size_bytes: volume.size_bytes,
        mount_point: volume.mount_point,
        mount_target: volume.mount_target,
    })
}

#[cfg(test)]
mod workspace_mount_report_tests {
    use super::annotate_workspace_extra_mount_decisions;
    use effigy_containers::{
        ContainerCommandReport, WorkspaceExtraMountDecision, WorkspaceExtraMountDecisionKind,
    };

    #[test]
    fn data_pull_workspace_mount_decisions_are_bounded_and_explicit() {
        let long_path = format!("/workspace/{}", "x".repeat(500));
        let mut report = ContainerCommandReport {
            json: serde_json::json!({"schema": "effigy.container.data-pull-production.v1"}),
            success_text: "pulled production data".to_owned(),
        };

        annotate_workspace_extra_mount_decisions(
            &mut report,
            &[WorkspaceExtraMountDecision {
                source: long_path,
                target: "/workspace/extra".to_owned(),
                decision: WorkspaceExtraMountDecisionKind::IncludedInComposeSpec,
            }],
        );

        assert_eq!(
            report.json["workspace_extra_mounts"]["compose_up_dispatch"],
            "succeeded"
        );
        assert_eq!(
            report.json["workspace_extra_mounts"]["runtime_mount_verification"],
            "not_performed"
        );
        assert_eq!(
            report.json["workspace_extra_mounts"]["decisions"][0]["decision"],
            "included_in_compose_spec"
        );
        assert_eq!(
            report.json["workspace_extra_mounts"]["decisions"][0]["source"]
                .as_str()
                .expect("source is string")
                .chars()
                .count(),
            385
        );
        assert!(report
            .success_text
            .contains("actual runtime mount state was not verified"));
        assert!(!report.success_text.contains("applied"));
    }
}

/// Producer regressions for `container cache prune --global` (contract 005):
/// cache-like names and legacy content classification stay diagnostic, and
/// only volumes whose own Effigy labels prove ownership reach `volume rm`.
/// Every test drives the destructive producer through a fake runtime that
/// records each command; no real Docker, Colima or volume is touched.
#[cfg(test)]
mod global_cache_prune_tests {
    use effigy_containers::exec::{
        RunningComposeContainer, RunningComposeContainerInventory, RunningComposeContainerProfiled,
        RuntimeInventoryFailure, RuntimeInventoryProfile,
    };
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::os::unix::process::ExitStatusExt;
    use std::path::Path;
    use std::process::Output;
    use std::rc::Rc;

    use super::{run_container_cache_list_all, run_container_cache_prune_all};
    use crate::EffigyRuntimeError;
    use effigy_catalog::volumes::DockerCommand;

    const RUNNING_PROJECT: &str = "webshop-dev";
    const STOPPED_PROJECT: &str = "shop-old";
    const OWNED_STOPPED: &str = "efv-shop0lda11";
    const OWNED_RUNNING: &str = "efv-webshopde9";
    const FOREIGN_TARGET: &str = "acme-website-target";
    const FOREIGN_NODE_MODULES: &str = "shared-node_modules";
    const FOREIGN_PNPM: &str = "pnpm-store";
    const LEGACY_EFV: &str = "efv-legacy0a";
    const UNRELATED_DATA: &str = "webshop-dev-db-data";

    fn output(stdout: &str) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    fn label_object(pairs: &[(&str, &str)]) -> String {
        let rendered = pairs
            .iter()
            .map(|(key, value)| format!("\"{key}\":\"{value}\""))
            .collect::<Vec<_>>()
            .join(",");
        format!("{{{rendered}}}")
    }

    fn inspect_entry(name: &str, labels: &str) -> String {
        format!(
            "{{\"Name\":\"{name}\",\"Mountpoint\":\"/var/lib/docker/volumes/{name}/_data\",\"UsageData\":{{\"Size\":4096}},\"Labels\":{labels}}}"
        )
    }

    /// One inspect payload fragment per candidate name; the fake inspect
    /// serves exactly the requested names, so removing or duplicating a
    /// fragment models partial or ambiguous runtime evidence.
    type InspectFragments = BTreeMap<&'static str, String>;

    fn effigy_labels(project: &str, volume_name: &str, missing_root: &str) -> String {
        label_object(&[
            ("com.effigy.repo-root", missing_root),
            ("com.effigy.persist", "false"),
            ("com.effigy.managed", "true"),
            ("com.effigy.project", project),
            ("com.effigy.volume-name", volume_name),
        ])
    }

    fn unlabelled() -> String {
        label_object(&[])
    }

    fn compose_label(project: &str) -> String {
        label_object(&[("com.docker.compose.project", project)])
    }

    fn standard_listing() -> Vec<String> {
        vec![
            FOREIGN_TARGET.to_owned(),
            FOREIGN_NODE_MODULES.to_owned(),
            FOREIGN_PNPM.to_owned(),
            LEGACY_EFV.to_owned(),
            OWNED_STOPPED.to_owned(),
            OWNED_RUNNING.to_owned(),
            // Not cache-like and not opaque: never a candidate.
            UNRELATED_DATA.to_owned(),
        ]
    }

    fn standard_inspect_fragments(missing_root: &str) -> InspectFragments {
        InspectFragments::from([
            (FOREIGN_TARGET, inspect_entry(FOREIGN_TARGET, &unlabelled())),
            (
                FOREIGN_NODE_MODULES,
                inspect_entry(FOREIGN_NODE_MODULES, &unlabelled()),
            ),
            (FOREIGN_PNPM, inspect_entry(FOREIGN_PNPM, &unlabelled())),
            (
                LEGACY_EFV,
                inspect_entry(LEGACY_EFV, &compose_label("legacy-app")),
            ),
            (
                OWNED_STOPPED,
                inspect_entry(
                    OWNED_STOPPED,
                    &effigy_labels(STOPPED_PROJECT, OWNED_STOPPED, missing_root),
                ),
            ),
            (
                OWNED_RUNNING,
                inspect_entry(
                    OWNED_RUNNING,
                    &effigy_labels(RUNNING_PROJECT, OWNED_RUNNING, missing_root),
                ),
            ),
        ])
    }

    struct FakeRuntime {
        _fixture: tempfile::TempDir,
        listing: Vec<String>,
        inspect_fragments: InspectFragments,
        /// Overrides the inspect response entirely; `Err` models a spawn
        /// failure the way the real adapter produces one.
        inspect_result: Option<Result<String, EffigyRuntimeError>>,
        removals: Rc<RefCell<Vec<String>>>,
        inspect_requests: Rc<RefCell<Vec<Vec<String>>>>,
        commands: Rc<RefCell<Vec<String>>>,
        fail_removal_of: Option<&'static str>,
    }

    impl FakeRuntime {
        fn standard() -> Self {
            let fixture = tempfile::tempdir().expect("cache fixture");
            let missing = fixture.path().join("removed-checkout");
            let inspect_fragments = standard_inspect_fragments(missing.to_str().unwrap());
            Self {
                _fixture: fixture,
                listing: standard_listing(),
                inspect_fragments,
                inspect_result: None,
                removals: Rc::new(RefCell::new(Vec::new())),
                inspect_requests: Rc::new(RefCell::new(Vec::new())),
                commands: Rc::new(RefCell::new(Vec::new())),
                fail_removal_of: None,
            }
        }

        fn capture(&self, command: &DockerCommand) -> Result<Output, EffigyRuntimeError> {
            self.commands.borrow_mut().push(command.args.join(" "));
            let sub = |index: usize| command.args.get(index).map(String::as_str);
            if sub(0) == Some("inspect") {
                return Ok(output(r#"[{"Mounts": []}]"#));
            }
            if sub(0) == Some("volume") && sub(1) == Some("ls") {
                return Ok(output(&self.listing.join("\n")));
            }
            if command.program == "__effigy_volume_usage_batch" {
                return Ok(output(""));
            }
            if sub(0) == Some("volume") && sub(1) == Some("inspect") {
                let names = command.args[2..].to_vec();
                self.inspect_requests.borrow_mut().push(names.clone());
                if let Some(result) = &self.inspect_result {
                    return match result {
                        Ok(stdout) => Ok(output(stdout)),
                        Err(error) => Err(EffigyRuntimeError::task_invocation(error.to_string())),
                    };
                }
                let fragments = names
                    .iter()
                    .filter_map(|name| self.inspect_fragments.get(name.as_str()).cloned())
                    .collect::<Vec<_>>()
                    .join(",");
                return Ok(output(&format!("[{fragments}]")));
            }
            if sub(0) == Some("volume") && sub(1) == Some("rm") {
                let name = command.args[2].clone();
                if self.fail_removal_of == Some(name.as_str()) {
                    return Err(EffigyRuntimeError::task_invocation(format!(
                        "Remove volume '{name}' failed (1)"
                    )));
                }
                self.removals.borrow_mut().push(name);
                return Ok(output(""));
            }
            Err(EffigyRuntimeError::task_invocation(format!(
                "unexpected fake runtime command: {}",
                command.args.join(" ")
            )))
        }
    }

    fn running_projects(project: &str) -> RunningComposeContainerInventory {
        RunningComposeContainerInventory {
            profiles: vec![RuntimeInventoryProfile::Colima("test-profile".to_owned())],
            rows: vec![RunningComposeContainerProfiled {
                profile: "test-profile".to_owned(),
                row: RunningComposeContainer {
                    container_name: "running-container".to_owned(),
                    status: "Up 1 second".into(),
                    ports: Vec::new(),
                    project_name: Some(project.to_owned()),
                    working_dir: None,
                    service: None,
                    oneoff: false,
                },
            }],
            ..Default::default()
        }
    }

    fn prune_report(rendered: &str) -> serde_json::Value {
        serde_json::from_str(rendered).expect("prune report is JSON")
    }

    fn cache_entries(report: &serde_json::Value) -> Vec<(String, bool, bool)> {
        report["caches"]
            .as_array()
            .expect("caches array")
            .iter()
            .map(|cache| {
                (
                    cache["name"].as_str().expect("name").to_owned(),
                    cache["removed"].as_bool().expect("removed"),
                    cache["in_use"].as_bool().expect("in_use"),
                )
            })
            .collect()
    }

    fn warning_lines(report: &serde_json::Value) -> Vec<String> {
        report["warnings"]
            .as_array()
            .map(|warnings| {
                warnings
                    .iter()
                    .map(|warning| warning.as_str().expect("warning text").to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// An unmounted volume named like a target, node_modules or pnpm cache is
    /// never deletion authority: only the exactly-labelled owned cache with no
    /// running project reaches `volume rm`.
    #[test]
    fn global_cache_prune_lookalike_and_unlabelled_caches_are_never_removed() {
        let runtime = FakeRuntime::standard();
        let removals = Rc::clone(&runtime.removals);
        let rendered = run_container_cache_prune_all(
            Path::new("."),
            Some("test-profile"),
            None,
            None,
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect("prune succeeds");

        // Exactly the owned stopped cache is removed; the unproven volume
        // stays intact.
        assert_eq!(removals.borrow().as_slice(), [OWNED_STOPPED]);

        let report = prune_report(&rendered);
        assert_eq!(report["removed_count"], 1);
        let entries = cache_entries(&report);
        assert!(entries.contains(&(OWNED_STOPPED.to_owned(), true, false)));
        assert!(entries.contains(&(OWNED_RUNNING.to_owned(), false, true)));
        assert!(entries.contains(&(LEGACY_EFV.to_owned(), false, false)));
        // Every listed volume that is not removed is reported.
        let warnings = warning_lines(&report);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        assert!(
            warnings[0].contains(LEGACY_EFV) && warnings[0].contains("left"),
            "{warnings:?}"
        );

        // Only Effigy's own `efv-` volumes are candidates, so a foreign name
        // and an unrelated data volume are never inspected and never removed.
        let inspected = runtime.inspect_requests.borrow();
        assert_eq!(inspected.len(), 1, "one batched inspect");
        for absent in [
            FOREIGN_TARGET,
            FOREIGN_NODE_MODULES,
            FOREIGN_PNPM,
            UNRELATED_DATA,
        ] {
            assert!(
                !inspected[0].iter().any(|name| name == absent),
                "{absent} must not be a cache candidate"
            );
        }
        assert_eq!(inspected[0].len(), 3);
    }

    /// A partial inspection (a listed volume missing from the inspect rows)
    /// is an error, never absence: nothing is removed.
    #[test]
    fn global_cache_prune_partial_inspection_is_an_error_and_removes_nothing() {
        let mut runtime = FakeRuntime::standard();
        runtime.inspect_fragments.remove(OWNED_STOPPED);
        let removals = Rc::clone(&runtime.removals);
        let error = run_container_cache_prune_all(
            Path::new("."),
            Some("test-profile"),
            None,
            None,
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect_err("partial inspection must fail");
        assert!(error.to_string().contains(OWNED_STOPPED), "{error}");
        assert!(removals.borrow().is_empty());
    }

    /// A failed inspect spawn is an error, never an absence that would admit
    /// removal.
    #[test]
    fn global_cache_prune_inspect_spawn_failure_is_an_error_and_removes_nothing() {
        let mut runtime = FakeRuntime::standard();
        runtime.inspect_result = Some(Err(EffigyRuntimeError::task_invocation(
            "volume inspect failed (1)",
        )));
        let removals = Rc::clone(&runtime.removals);
        let error = run_container_cache_prune_all(
            Path::new("."),
            Some("test-profile"),
            None,
            None,
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect_err("failed inspect must fail the prune");
        assert!(
            error.to_string().contains("volume inspect failed"),
            "{error}"
        );
        assert!(removals.borrow().is_empty());
    }

    /// Ambiguous runtime evidence (duplicate inspect rows for one volume)
    /// refuses rather than trusting the first row.
    #[test]
    fn global_cache_prune_duplicate_inspection_rows_are_an_error() {
        let mut runtime = FakeRuntime::standard();
        let entry = inspect_entry(
            OWNED_STOPPED,
            &effigy_labels(STOPPED_PROJECT, OWNED_STOPPED, "/unused"),
        );
        runtime
            .inspect_fragments
            .insert(OWNED_STOPPED, format!("{entry},{entry}"));
        let removals = Rc::clone(&runtime.removals);
        let error = run_container_cache_prune_all(
            Path::new("."),
            Some("test-profile"),
            None,
            None,
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect_err("duplicate inspect rows must fail");
        assert!(
            error.to_string().contains("duplicate entries")
                && error.to_string().contains(OWNED_STOPPED),
            "{error}"
        );
        assert!(removals.borrow().is_empty());
    }

    /// Malformed inspect output is an error, never missing metadata.
    #[test]
    fn global_cache_prune_malformed_inspection_json_is_an_error() {
        let mut runtime = FakeRuntime::standard();
        runtime.inspect_result = Some(Ok("not json".to_owned()));
        let removals = Rc::clone(&runtime.removals);
        let error = run_container_cache_prune_all(
            Path::new("."),
            Some("test-profile"),
            None,
            None,
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect_err("malformed inspect must fail");
        assert!(error.to_string().contains("JSON"), "{error}");
        assert!(removals.borrow().is_empty());
    }

    /// A running-project discovery failure is an error before any command:
    /// unknown activity grants nothing (contract 052 R3).
    #[test]
    fn global_cache_prune_running_project_discovery_failure_removes_nothing() {
        let runtime = FakeRuntime::standard();
        let commands = Rc::clone(&runtime.commands);
        let error = run_container_cache_prune_all(
            Path::new("."),
            Some("test-profile"),
            None,
            None,
            true,
            || RunningComposeContainerInventory {
                failures: vec![RuntimeInventoryFailure {
                    backend: "colima".to_owned(),
                    profile: "test-profile".to_owned(),
                    error: "discovery failed".to_owned(),
                    stopped_profile: false,
                }],
                ..running_projects(RUNNING_PROJECT)
            },
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect_err("discovery failure must stop the prune");
        assert!(error.to_string().contains("discovery failed"), "{error}");
        assert!(commands.borrow().is_empty());
    }

    /// A failed removal leaves a partial report and is never counted as removed.
    #[test]
    fn global_cache_prune_reports_removal_failure_without_counting_it_as_removed() {
        let mut runtime = FakeRuntime::standard();
        runtime.fail_removal_of = Some(OWNED_STOPPED);
        let removals = Rc::clone(&runtime.removals);
        let error = run_container_cache_prune_all(
            Path::new("."),
            Some("test-profile"),
            None,
            None,
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect_err("failed removal must propagate");
        let EffigyRuntimeError::PartialVolumeCleanup { report, .. } = error else {
            panic!("expected a partial cleanup report");
        };
        assert_eq!(report.json["removed_count"], 0);
        assert_eq!(report.json["complete"], false);
        assert_eq!(report.json["failures"][0]["stage"], "volume-remove");
        assert!(report.json["failures"][0]["error"]
            .as_str()
            .unwrap()
            .contains(OWNED_STOPPED));
        assert!(removals.borrow().is_empty());
    }

    /// Project and kind filters still select what is considered; a filter that
    /// excludes the only removable cache removes nothing.
    #[test]
    fn global_cache_prune_project_and_kind_filters_still_apply() {
        let runtime = FakeRuntime::standard();
        let removals = Rc::clone(&runtime.removals);
        let rendered = run_container_cache_prune_all(
            Path::new("."),
            Some("test-profile"),
            Some("other-project"),
            None,
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect("prune succeeds");
        assert!(removals.borrow().is_empty());
        assert_eq!(prune_report(&rendered)["removed_count"], 0);
        assert_eq!(
            prune_report(&rendered)["caches"].as_array().map(Vec::len),
            Some(0)
        );

        let runtime = FakeRuntime::standard();
        let removals = Rc::clone(&runtime.removals);
        let error = run_container_cache_prune_all(
            Path::new("."),
            Some("test-profile"),
            None,
            Some("node-modules"),
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect_err("kind filter must be refused");
        assert!(error.to_string().contains("--kind is no longer supported"));
        assert!(removals.borrow().is_empty());
        let runtime = FakeRuntime::standard();
        let error = run_container_cache_list_all(
            Path::new("."),
            Some("test-profile"),
            None,
            Some("rust-target"),
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect_err("list kind filter must be refused");
        assert!(error.to_string().contains("--kind is no longer supported"));
    }

    /// The read-only global listing names an opaque `efv-*` volume it cannot
    /// classify instead of reading its contents, and carries no removal
    /// authority behind that report.
    #[test]
    fn global_cache_list_names_unclassified_volumes_without_reading_contents() {
        let runtime = FakeRuntime::standard();
        let rendered = run_container_cache_list_all(
            Path::new("."),
            Some("test-profile"),
            None,
            None,
            true,
            || running_projects(RUNNING_PROJECT),
            |_cwd: &Path, _endpoint: &str, command: &DockerCommand| runtime.capture(command),
        )
        .expect("list succeeds");
        let report = prune_report(&rendered);
        let efv = report["caches"]
            .as_array()
            .expect("caches array")
            .iter()
            .find(|cache| cache["name"] == LEGACY_EFV)
            .expect("legacy efv volume stays listed");
        assert_eq!(efv["kind"], "unknown");
        assert_eq!(efv["project_name"], "legacy-app");
        assert_eq!(efv["in_use"], false);
        assert!(runtime.removals.borrow().is_empty());
        // The owned running cache is marked in use from its own label.
        let owned_running = report["caches"]
            .as_array()
            .expect("caches array")
            .iter()
            .find(|cache| cache["name"] == OWNED_RUNNING)
            .expect("owned running cache listed");
        assert_eq!(owned_running["in_use"], true);
        assert_eq!(owned_running["project_name"], RUNNING_PROJECT);
    }

    #[test]
    fn uncertain_persistent_volume_is_not_removed_by_global_cache_prune() {
        let fixture = tempfile::tempdir().expect("fixture");
        let missing = fixture.path().join("removed-checkout");
        let uncertain = "efv-uncertain01";
        let labels = label_object(&[
            ("com.effigy.managed", "true"),
            ("com.effigy.project", STOPPED_PROJECT),
            ("com.effigy.volume-name", uncertain),
            ("com.effigy.service", "app"),
            ("com.effigy.mount-target", "/var/app/custom-state"),
            ("com.effigy.persist", "true"),
            ("com.effigy.repo-root", missing.to_str().unwrap()),
            ("com.effigy.checkout", missing.to_str().unwrap()),
            ("com.docker.compose.project", STOPPED_PROJECT),
            ("com.docker.compose.volume", uncertain),
        ]);
        let runtime = FakeRuntime {
            _fixture: fixture,
            listing: vec![uncertain.to_owned()],
            inspect_fragments: InspectFragments::from([(
                uncertain,
                inspect_entry(uncertain, &labels),
            )]),
            inspect_result: None,
            removals: Rc::new(RefCell::new(Vec::new())),
            inspect_requests: Rc::new(RefCell::new(Vec::new())),
            commands: Rc::new(RefCell::new(Vec::new())),
            fail_removal_of: None,
        };

        let rendered = run_container_cache_prune_all(
            Path::new("/tmp"),
            Some("test-profile"),
            None,
            None,
            true,
            || RunningComposeContainerInventory {
                profiles: vec![RuntimeInventoryProfile::Colima("test-profile".to_owned())],
                ..Default::default()
            },
            |_, _, command| runtime.capture(command),
        )
        .expect("global cache prune skips persistent volume");

        let report = prune_report(&rendered);
        assert!(runtime.removals.borrow().is_empty(), "{report}");
        assert_eq!(
            cache_entries(&report),
            vec![(uncertain.to_owned(), false, false)]
        );
        assert!(
            warning_lines(&report)
                .iter()
                .any(|line| line.contains("com.effigy.persist=false")),
            "warnings: {:?}",
            warning_lines(&report)
        );
    }

    #[test]
    fn labelled_cache_of_live_stopped_checkout_survives_global_cache_prune() {
        let live_checkout = tempfile::tempdir().expect("live checkout");
        let root = live_checkout.path().canonicalize().expect("canonical root");
        std::fs::write(
            root.join("effigy.toml"),
            "[containers]\ndefault = \"web\"\n[containers.web]\nprimary_service = \"app\"\n",
        )
        .expect("write manifest");
        let cache = "efv-livecache01";
        let root_str = root.to_str().expect("utf-8 root");
        let labels = label_object(&[
            ("com.effigy.managed", "true"),
            ("com.effigy.project", STOPPED_PROJECT),
            ("com.effigy.volume-name", cache),
            ("com.effigy.service", "app"),
            ("com.effigy.mount-target", "/var/www/html/node_modules"),
            ("com.effigy.persist", "false"),
            ("com.effigy.repo-root", root_str),
            ("com.effigy.checkout", root_str),
            ("com.docker.compose.project", STOPPED_PROJECT),
            ("com.docker.compose.volume", cache),
        ]);
        let runtime = FakeRuntime {
            _fixture: live_checkout,
            listing: vec![cache.to_owned()],
            inspect_fragments: InspectFragments::from([(cache, inspect_entry(cache, &labels))]),
            inspect_result: None,
            removals: Rc::new(RefCell::new(Vec::new())),
            inspect_requests: Rc::new(RefCell::new(Vec::new())),
            commands: Rc::new(RefCell::new(Vec::new())),
            fail_removal_of: None,
        };

        let rendered = run_container_cache_prune_all(
            Path::new("/tmp"),
            Some("test-profile"),
            None,
            None,
            true,
            || RunningComposeContainerInventory {
                profiles: vec![RuntimeInventoryProfile::Colima("test-profile".to_owned())],
                ..Default::default()
            },
            |_, _, command| runtime.capture(command),
        )
        .expect("global cache prune protects live stopped checkout");

        let report = prune_report(&rendered);
        assert!(runtime.removals.borrow().is_empty(), "{report}");
        assert_eq!(
            cache_entries(&report),
            vec![(cache.to_owned(), false, false)]
        );
        assert!(
            warning_lines(&report)
                .iter()
                .any(|line| line.contains("belongs to existing checkout")),
            "warnings: {:?}",
            warning_lines(&report)
        );
    }
}
