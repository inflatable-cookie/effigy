mod planning;
mod report;

use std::{cell::Cell, path::Path};

use effigy_catalog::volumes::classify_for_reset;
use effigy_containers::{
    down_noop_report, down_report,
    exec::{
        runtime_backend_is_running, shutdown_container_with_progress, ComposeStepEventExt as _,
    },
    load_container_policy, reset_report, validate_compose_backend_runtime,
    validate_container_policy, EffectiveComposeSource, EffectiveContainerPolicy,
};
use effigy_containers::{ContainerAction, ContainerCleanupResult, ContainerRuntimeState};
use effigy_ui::steps::{ContainerPhase, ProgressFrame, ProgressSource};

use crate::container_manager::lifecycle_operation_report;
use crate::read::{discover_running_environments, filter_running_environments_for_scope};
use crate::EffigyRuntimeError;
pub use planning::select_generated_service_image_refs;
use planning::{
    can_prepare_shutdown, prepare_shutdown, remove_generated_service_images, run_shutdown_compose,
    run_shutdown_compose_with_progress,
};

/// The caller's environment transition around one shutdown: it receives the
/// backend effect and must run it at most once, under the environment's gate
/// (contract 053 §3). The runner journals it; tests may call it directly.
///
/// The effect reports into the transition's progress: the transition owns the
/// stop's single step, and the runtime's stopping/removing lines arrive as
/// that step's sub-step text (effigy#974).
pub type ShutdownEffect<'a> = &'a dyn Fn(&ProgressSource) -> Result<(), EffigyRuntimeError>;
/// Custody outcome of returning the reservation observed before the backend stop.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BargeLeaseReturn {
    Returned {
        lease_id: String,
    },
    None,
    Unmanaged,
    Error {
        lease_id: Option<String>,
        error: String,
    },
}

impl BargeLeaseReturn {
    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Error { error, .. } => Some(error),
            _ => None,
        }
    }
}

use report::{
    annotate_left_running_shared_services, annotate_removed_gateway_routes,
    render_container_down_global_report, render_container_report, DownCloseout,
    StoppedContainerEnvironment, TeardownInventory,
};
pub use report::{DownReportFields, GatewayLiveWithdrawalStatus, GatewayWithdrawalReport};

pub fn run_container_down<F, G, T>(
    repo_root: &Path,
    name: Option<&str>,
    no_vm_cache_drop: bool,
    output_json: bool,
    deregister_gateway_routes: F,
    transition: T,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&EffectiveContainerPolicy) -> Result<G, EffigyRuntimeError>,
    G: Into<GatewayWithdrawalReport>,
    T: Fn(
        &Path,
        &EffectiveContainerPolicy,
        ShutdownEffect<'_>,
    ) -> Result<BargeLeaseReturn, EffigyRuntimeError>,
{
    let policy = load_container_policy(repo_root, name)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    validate_container_policy(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    validate_compose_backend_runtime(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    // A never-prepared environment with no project resources has nothing to
    // stop, and its unassigned ports must not reach Compose (effigy#286).
    // An empty Compose project is not proof that host integrations are down.
    // A declared host process still needs the ordinary whole-environment stop.
    if policy.host_processes.is_empty() {
        if let Some(reason) = effigy_containers::environment::nothing_to_stop(repo_root, &policy) {
            let gateway = Cell::new(Ok(GatewayWithdrawalReport::none_present(Vec::new())));
            let barge_lease = transition(repo_root, &policy, &|_| {
                gateway.set(deregister_gateway_routes(&policy).map(Into::into));
                Ok(())
            })?;
            let mut report = down_noop_report(&policy, &reason);
            report.json["backend_stop"] = serde_json::json!("nothing_to_stop");
            return DownCloseout::new(gateway.into_inner(), barge_lease)
                .finish(report, output_json);
        }
    }
    let runtime_running =
        ContainerPhase::measure("teardown_runtime_probe", &policy.project_name, || {
            runtime_backend_is_running(&policy, repo_root)
        })
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    let prepared = runtime_running && prepare_shutdown(repo_root, &policy)?;
    // The stop is one line: the environment transition owns the step, and the
    // runtime's own stopping and removing lines arrive as that step's sub-step
    // text while it works, so a slow stop still names the service holding it
    // up (effigy#313, effigy#974). A runtime that narrates nothing this parser
    // recognises leaves the transition's own `stopping the backend` sub-step,
    // which still names the teardown it awaits with its elapsed wait.
    let gateway = Cell::new(Ok(GatewayWithdrawalReport::none_present(Vec::new())));
    let inventory = Cell::new(TeardownInventory::VerifiedEmpty);
    let barge_lease = transition(repo_root, &policy, &|progress| {
        if prepared {
            let started = std::time::Instant::now();
            let project = policy.project_name.clone();
            run_shutdown_compose_with_progress(repo_root, &policy, &mut |event| {
                progress.update(|_| ProgressFrame::new(event.label(&project)));
            })?;
            // A teardown the runtime reports as done is only done when its
            // containers are verified gone. Record survivors or inventory
            // read errors explicitly so `down` never claims `completed` with
            // exit 0 when containers remain or could not be listed.
            let raw_inventory = ContainerPhase::measure("teardown_inventory", &project, || {
                effigy_containers::exec::list_compose_containers_for_policy_including_stopped(
                    repo_root, &policy,
                )
            });
            let observed = match raw_inventory {
                Ok(rows) => {
                    let survivors: Vec<String> = rows
                        .into_iter()
                        .filter(|row| !row.oneoff)
                        .map(|row| row.container_name)
                        .collect();
                    if survivors.is_empty() {
                        TeardownInventory::VerifiedEmpty
                    } else {
                        TeardownInventory::Surviving(survivors)
                    }
                }
                Err(error) => TeardownInventory::Unverified(error.to_string()),
            };
            if let Some(note) =
                teardown_inventory_note(&policy.project_name, &observed, started.elapsed())
            {
                eprintln!("{note}");
            }
            inventory.set(observed);
            if !no_vm_cache_drop {
                effigy_containers::exec::release_colima_virtiofs_references_after_teardown(
                    repo_root, &policy,
                );
            }
        }
        gateway.set(deregister_gateway_routes(&policy).map(Into::into));
        Ok(())
    })?;
    let inventory = inventory.into_inner();
    let _manager_report = lifecycle_operation_report(
        repo_root,
        &policy,
        ContainerAction::Shutdown,
        if runtime_running {
            ContainerRuntimeState::Stopped
        } else {
            ContainerRuntimeState::Unknown
        },
        Some(if runtime_running {
            ContainerCleanupResult::Completed
        } else {
            ContainerCleanupResult::NotRequested
        }),
    )?;
    let mut report = down_report(&policy, runtime_running);
    report.json["backend_stop"] = serde_json::json!(if prepared {
        match &inventory {
            TeardownInventory::VerifiedEmpty => "completed",
            TeardownInventory::Surviving(_) => "incomplete",
            TeardownInventory::Unverified(_) => "inventory_unverified",
        }
    } else if runtime_running {
        "not_dispatched"
    } else {
        "already_down"
    });
    annotate_left_running_shared_services(&mut report, &policy);
    DownCloseout::new(gateway.into_inner(), barge_lease)
        .with_inventory(inventory)
        .finish(report, output_json)
}

pub fn run_container_down_all<F, G>(
    output_json: bool,
    deregister_gateway_routes: F,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&EffectiveContainerPolicy) -> Result<G, EffigyRuntimeError>,
    G: Into<GatewayWithdrawalReport>,
{
    run_container_down_all_with_hook(
        false,
        output_json,
        deregister_gateway_routes,
        |_repo_root, _policy, effect| {
            effect(&ProgressSource::waiting_for("the backend to stop"))?;
            Ok(BargeLeaseReturn::Unmanaged)
        },
    )
}

pub fn run_container_down_all_with_hook<F, G, T>(
    no_vm_cache_drop: bool,
    output_json: bool,
    deregister_gateway_routes: F,
    transition: T,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&EffectiveContainerPolicy) -> Result<G, EffigyRuntimeError>,
    G: Into<GatewayWithdrawalReport>,
    T: Fn(
        &Path,
        &EffectiveContainerPolicy,
        ShutdownEffect<'_>,
    ) -> Result<BargeLeaseReturn, EffigyRuntimeError>,
{
    let environments = discover_running_environments()?;
    run_container_down_environments(
        environments,
        no_vm_cache_drop,
        output_json,
        deregister_gateway_routes,
        transition,
    )
}

pub fn run_container_down_under_path_with_hook<F, G, T>(
    scope_root: &Path,
    name: Option<&str>,
    no_vm_cache_drop: bool,
    output_json: bool,
    deregister_gateway_routes: F,
    transition: T,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&EffectiveContainerPolicy) -> Result<G, EffigyRuntimeError>,
    G: Into<GatewayWithdrawalReport>,
    T: Fn(
        &Path,
        &EffectiveContainerPolicy,
        ShutdownEffect<'_>,
    ) -> Result<BargeLeaseReturn, EffigyRuntimeError>,
{
    let environments =
        filter_running_environments_for_scope(discover_running_environments()?, scope_root, name);
    run_container_down_environments(
        environments,
        no_vm_cache_drop,
        output_json,
        deregister_gateway_routes,
        transition,
    )
}

/// Stops every discovered environment in turn, each through the caller's
/// transition, which owns the environment's gate, holder check and any
/// host-side teardown before the backend effect.
fn run_container_down_environments<F, G, T>(
    environments: Vec<crate::read::DiscoveredRunningEnvironment>,
    no_vm_cache_drop: bool,
    output_json: bool,
    deregister_gateway_routes: F,
    transition: T,
) -> Result<String, EffigyRuntimeError>
where
    F: Fn(&EffectiveContainerPolicy) -> Result<G, EffigyRuntimeError>,
    G: Into<GatewayWithdrawalReport>,
    T: Fn(
        &Path,
        &EffectiveContainerPolicy,
        ShutdownEffect<'_>,
    ) -> Result<BargeLeaseReturn, EffigyRuntimeError>,
{
    let mut stopped = Vec::new();

    for environment in environments {
        let repo_root = Path::new(&environment.repo_root);
        let policy = environment.policy;
        let runtime_running = runtime_backend_is_running(&policy, repo_root)
            .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
        let prepared = runtime_running && prepare_shutdown(repo_root, &policy)?;
        let gateway = Cell::new(Ok(GatewayWithdrawalReport::none_present(Vec::new())));
        let barge_lease = transition(repo_root, &policy, &|_| {
            if prepared {
                run_shutdown_compose(repo_root, &policy)?;
                if !no_vm_cache_drop {
                    effigy_containers::exec::release_colima_virtiofs_references_after_teardown(
                        repo_root, &policy,
                    );
                }
            }
            gateway.set(deregister_gateway_routes(&policy).map(Into::into));
            Ok(())
        })?;
        let _manager_report = lifecycle_operation_report(
            repo_root,
            &policy,
            ContainerAction::Shutdown,
            if runtime_running {
                ContainerRuntimeState::Stopped
            } else {
                ContainerRuntimeState::Unknown
            },
            Some(if runtime_running {
                ContainerCleanupResult::Completed
            } else {
                ContainerCleanupResult::NotRequested
            }),
        )?;
        stopped.push(StoppedContainerEnvironment {
            repo_root: environment.repo_root,
            container: policy.name.clone(),
            project_name: policy.project_name.clone(),
            profile: policy.profile.clone(),
            closeout: DownCloseout::new(gateway.into_inner(), barge_lease),
            left_running_shared_services: policy
                .shared_services
                .iter()
                .map(|service| service.service_name.clone())
                .collect(),
            runtime_was_running: runtime_running,
        });
    }

    render_container_down_global_report(&stopped, output_json)
}

/// `transition` is the environment's reset transition: it stops the
/// environment through the backend effect and drops only this
/// environment's render references (never a sibling's, D3-07).
#[allow(clippy::too_many_arguments)]
pub fn run_container_reset<FDeregister, G, FRemoveVolumes, T>(
    repo_root: &Path,
    name: Option<&str>,
    _keep_data: bool,
    wipe_data: bool,
    no_vm_cache_drop: bool,
    output_json: bool,
    deregister_gateway_routes: FDeregister,
    remove_reset_volumes: FRemoveVolumes,
    transition: T,
) -> Result<String, EffigyRuntimeError>
where
    FDeregister: Fn(&EffectiveContainerPolicy) -> Result<G, EffigyRuntimeError>,
    G: Into<GatewayWithdrawalReport>,
    FRemoveVolumes: Fn(
        &Path,
        &EffectiveContainerPolicy,
        &effigy_catalog::volumes::VolumeClassification,
    ) -> Result<(), EffigyRuntimeError>,
    T: Fn(&Path, &EffectiveContainerPolicy, ShutdownEffect<'_>) -> Result<(), EffigyRuntimeError>,
{
    let policy = load_container_policy(repo_root, name)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    if _keep_data && wipe_data {
        return Err(EffigyRuntimeError::task_invocation(
            "`reset` does not accept both `--keep-data` and `--wipe-data`",
        ));
    }
    validate_container_policy(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    validate_compose_backend_runtime(repo_root, &policy)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    let runtime_running = runtime_backend_is_running(&policy, repo_root)
        .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
    let can_reset = can_prepare_shutdown(repo_root, &policy)?;
    let policy = if can_reset {
        effigy_containers::policy::render::prepare_resolved(&policy)
            .map_err(|e| EffigyRuntimeError::task_invocation(e.to_string()))?
    } else {
        policy
    };
    let preserve_persistent_data = !wipe_data;
    let volume_actions = if policy.compose_source == EffectiveComposeSource::Generated {
        Some(classify_for_reset(
            &policy.managed_volumes,
            preserve_persistent_data,
        ))
    } else {
        None
    };
    // Image references come from the render before the reset drops it.
    let image_policy = policy.clone();
    let removed_gateway_domains = Cell::new(Vec::new());
    if can_reset {
        transition(repo_root, &policy, &|_| {
            if runtime_running {
                if preserve_persistent_data {
                    effigy_containers::exec::verify_reset_volumes(
                        repo_root,
                        &policy,
                        volume_actions
                            .as_ref()
                            .map_or(&[], |actions| actions.remove.as_slice()),
                    )
                    .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
                }
                shutdown_container_with_progress(
                    repo_root,
                    &policy,
                    !preserve_persistent_data,
                    &mut |_| {},
                )
                .map_err(|error| EffigyRuntimeError::task_invocation(error.to_string()))?;
                let volume_cleanup = match volume_actions.as_ref() {
                    Some(classification) if preserve_persistent_data => {
                        remove_reset_volumes(repo_root, &policy, classification)
                    }
                    _ => Ok(()),
                };
                if !no_vm_cache_drop {
                    effigy_containers::exec::release_colima_virtiofs_references_after_teardown(
                        repo_root, &policy,
                    );
                }
                volume_cleanup?;
            }
            removed_gateway_domains.set(deregister_gateway_routes(&policy)?.into().domains);
            Ok(())
        })?;
        remove_generated_service_images(repo_root, &image_policy)?;
    }
    let mut report = reset_report(
        &policy,
        runtime_running,
        preserve_persistent_data,
        wipe_data,
        volume_actions.as_ref(),
    );
    annotate_left_running_shared_services(&mut report, &policy);
    annotate_removed_gateway_routes(&mut report, &removed_gateway_domains.into_inner());
    Ok(render_container_report(report, output_json))
}

/// The runtime's own stopping/removing lines arrive as the transition's
/// sub-step text (see `run_container_down`): they open no step of their own,
/// so a stop is one line that moves while the backend works (effigy#974).
///
/// Pure over recognised lines, so the mapping is testable without a terminal
/// or a runtime: each recognised line replaces the transition's sub-step,
/// and an unrecognised line leaves the transition's own sub-step alone.
#[cfg(test)]
fn shutdown_sub_step(project: &str, line: &str) -> Option<String> {
    use effigy_containers::exec::ComposeStepEventExt as _;
    effigy_containers::exec::parse_compose_step_event(line).map(|event| event.label(project))
}

/// What the post-teardown inventory says about the stop, as a warning on the
/// operation: names every surviving service, the teardown's elapsed time
/// and the commands that inspect it. `None` when the inventory is empty, so
/// a clean `compose down` stays a success with no second line. An inventory
/// that cannot be read warns too: it confirms nothing, so it never reads as
/// empty (second review on effigy#974). Neither case fails the stop: the
/// backend exit is the authority, and the transition already published
/// stopped (a handover fake lists its peer unconditionally, and a real
/// inventory can lag the removal).
///
/// Pure over the post-teardown inventory, so the wording is testable
/// without a terminal or a runtime.
fn teardown_inventory_note(
    project: &str,
    inventory: &TeardownInventory,
    elapsed: std::time::Duration,
) -> Option<String> {
    let remaining = match inventory {
        TeardownInventory::VerifiedEmpty => return None,
        TeardownInventory::Unverified(_) => {
            return Some(format!(
                "[warn] the stop teardown ran but its containers could not be listed ({}); confirm the stack is down with `effigy container status`.",
                effigy_ui::human::human_duration(elapsed),
            ));
        }
        TeardownInventory::Surviving(remaining) => remaining,
    };
    if remaining.is_empty() {
        return None;
    }
    let mut services = remaining
        .iter()
        .map(|container| effigy_containers::exec::service_from_container_name(project, container))
        .collect::<Vec<_>>();
    services.sort();
    services.dedup();
    let held = services.join(", ");
    let (is_are, it_them) = if services.len() == 1 {
        ("is", "it")
    } else {
        ("are", "them")
    };
    Some(format!(
        "[warn] {held} {is_are} still present after the teardown ({}); inspect {it_them} with `effigy container status` and `effigy container logs --service {}`. The environment stays in a state its own `effigy container up` or `effigy container down` recovers from.",
        effigy_ui::human::human_duration(elapsed),
        services.first().expect("a survivor names its service"),
    ))
}

#[cfg(test)]
mod tests {
    use super::{shutdown_sub_step, teardown_inventory_note, TeardownInventory};
    use effigy_ui::steps::{ProgressFrame, ProgressSource};

    /// The runtime's stopping/removing lines move the transition's sub-step;
    /// they open no step of their own, so a stop stays one line (effigy#974).
    #[test]
    fn recognised_teardown_lines_become_the_transition_sub_step() {
        let progress = ProgressSource::new(ProgressFrame::new("stopping the backend"));
        let project = "demo-web-dev";
        for (line, expected) in [
            (" Container demo-web-dev-web-1  Stopping", "stopping web"),
            (" Container demo-web-dev-web-1  Stopped", "stopping web"),
            (" Container demo-web-dev-web-1  Removing", "removing web"),
        ] {
            let label = shutdown_sub_step(project, line).expect("a recognised line");
            assert_eq!(label, expected, "{line}");
            progress.update(|_| ProgressFrame::new(label));
        }
        assert_eq!(
            progress.frame_at(std::time::Duration::from_secs(8)),
            "removing web · 8s"
        );
    }

    /// A line the parser does not recognise changes nothing: the
    /// transition's own `stopping the backend` sub-step still names the
    /// teardown it awaits, so an operator never watches a silent stop.
    #[test]
    fn an_unrecognised_teardown_line_leaves_the_transition_sub_step() {
        assert_eq!(
            shutdown_sub_step("demo-web-dev", "some unparsed runtime line"),
            None
        );
        let progress = ProgressSource::new(ProgressFrame::new("stopping the backend"));
        assert_eq!(
            progress.frame_at(std::time::Duration::from_secs(8)),
            "stopping the backend · 8s"
        );
        let (_, lines) = effigy_ui::steps::capture_lines(|| {
            let _source = progress;
        });
        assert!(lines.is_empty(), "no step of its own: {lines:?}");
    }

    /// An empty post-teardown inventory is a success with no second line.
    #[test]
    fn an_empty_post_teardown_inventory_is_no_note() {
        assert!(teardown_inventory_note(
            "demo-web-dev",
            &TeardownInventory::VerifiedEmpty,
            std::time::Duration::from_secs(3)
        )
        .is_none());
    }

    /// An inventory that cannot be read warns too: it confirms nothing, so
    /// the stop never reports cleanly on an unchecked claim.
    #[test]
    fn an_unreadable_post_teardown_inventory_warns() {
        let note = teardown_inventory_note(
            "demo-web-dev",
            &TeardownInventory::Unverified("list failed".to_owned()),
            std::time::Duration::from_secs(4),
        )
        .expect("an unreadable inventory warns");
        assert!(
            note.contains(
                "[warn] the stop teardown ran but its containers could not be listed (4s)"
            ),
            "{note}"
        );
        assert!(note.contains("`effigy container status`"), "{note}");
    }

    /// Survivors warn on the operation and name every surviving service.
    #[test]
    fn surviving_containers_warn_with_their_services() {
        let note = teardown_inventory_note(
            "demo-web-dev",
            &TeardownInventory::Surviving(vec![
                "demo-web-dev-web-1".to_owned(),
                "demo-web-dev-db-1".to_owned(),
            ]),
            std::time::Duration::from_secs(11),
        )
        .expect("survivors warn");
        assert!(
            note.contains("[warn] db, web are still present after the teardown"),
            "{note}"
        );
        assert!(note.contains("11s"), "{note}");
        assert!(note.contains("`effigy container status`"), "{note}");
        assert!(
            note.contains("`effigy container logs --service db`"),
            "{note}"
        );

        let single = teardown_inventory_note(
            "demo-web-dev",
            &TeardownInventory::Surviving(vec!["demo-web-dev-web-1".to_owned()]),
            std::time::Duration::from_secs(11),
        )
        .expect("a single survivor warns");
        assert!(
            single.contains("[warn] web is still present after the teardown"),
            "{single}"
        );
    }

    #[cfg(unix)]
    mod vm_cache_drop_tests {
        use std::ffi::OsString;
        use std::os::unix::fs::PermissionsExt;
        use std::path::PathBuf;
        use std::sync::{Mutex, OnceLock};

        use super::super::{
            run_container_down, run_container_reset, BargeLeaseReturn, EffigyRuntimeError,
        };
        use effigy_ui::steps::ProgressSource;

        fn env_lock() -> std::sync::MutexGuard<'static, ()> {
            static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
            LOCK.get_or_init(|| Mutex::new(())).lock().expect("lock")
        }

        struct FakeColimaRepo {
            _lock: std::sync::MutexGuard<'static, ()>,
            previous: Vec<(&'static str, Option<OsString>)>,
            _temp: tempfile::TempDir,
            root: PathBuf,
            calls: PathBuf,
        }

        impl FakeColimaRepo {
            fn install() -> Self {
                let lock = env_lock();
                let temp = tempfile::tempdir().expect("tempdir");
                let root = temp.path().join("repo");
                std::fs::create_dir_all(&root).expect("mkdir repo");
                std::fs::write(
                    root.join("effigy.toml"),
                    "\
[containers]
default = \"web\"

[containers.web]
driver = \"colima\"
profile = \"effigy\"
primary_service = \"cache\"

[containers.web.services.cache]
catalog = \"redis\"
",
                )
                .expect("write manifest");

                let home = temp.path().join("home");
                std::fs::create_dir_all(home.join(".colima")).expect("mkdir colima home");
                let state = temp.path().join("state");
                std::fs::create_dir_all(&state).expect("mkdir state");
                let calls = temp.path().join("colima-calls.log");
                let down_ran = temp.path().join("down-ran");
                let post_down_mode = temp.path().join("post-down-mode");
                let bin_dir = temp.path().join("bin");
                std::fs::create_dir_all(&bin_dir).expect("mkdir bin");
                let colima = bin_dir.join("colima");
                let script = format!(
                    "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{calls}'\ncase \"$1\" in\n  list) printf '%s\\n' '{{\"name\":\"effigy\",\"status\":\"Running\",\"runtime\":\"containerd\"}}' ;;\n  status) printf '%s\\n' 'colima is running (fake)' ;;\n  nerdctl)\n    case \"$*\" in\n      *' down'*)\n        touch '{down_ran}'\n        exit 0\n        ;;\n      *'ps --all'*)\n        if [ -f '{down_ran}' ]; then\n          mode=$(cat '{post_down_mode}' 2>/dev/null || echo clean)\n          case \"$mode\" in\n            survivor)\n              printf 'repo-dev-cache-1\\tUp 1s\\t\\trepo-dev\\t\\tcache\\tFalse\\n'\n              ;;\n            error)\n              printf 'nerdctl ps failed\\n' >&2\n              exit 1\n              ;;\n            *) ;;\n          esac\n        else\n          printf '%s\\n' 'fake-container-id'\n        fi\n        ;;\n    esac\n    ;;\n  *) exit 0 ;;\nesac\n",
                    calls = calls.display(),
                    down_ran = down_ran.display(),
                    post_down_mode = post_down_mode.display(),
                );
                std::fs::write(&colima, script).expect("write fake colima");
                std::fs::set_permissions(&colima, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod fake colima");

                let path = format!(
                    "{}:{}",
                    bin_dir.display(),
                    std::env::var("PATH").unwrap_or_default()
                );
                let vars: [(&'static str, Option<OsString>); 7] = [
                    ("PATH", Some(OsString::from(path))),
                    ("EFFIGY_COMPOSE_BACKEND", Some(OsString::from("colima"))),
                    (
                        "EFFIGY_TEST_SKIP_COLIMA_HOST_PATH_CHECK",
                        Some(OsString::from("1")),
                    ),
                    ("HOME", Some(home.as_os_str().to_owned())),
                    (
                        "COLIMA_HOME",
                        Some(home.join(".colima").as_os_str().to_owned()),
                    ),
                    ("LIMA_HOME", Some(home.join("_lima").as_os_str().to_owned())),
                    ("EFFIGY_STATE_ROOT", Some(state.as_os_str().to_owned())),
                ];
                let previous = vars
                    .iter()
                    .map(|(key, _)| (*key, std::env::var_os(key)))
                    .collect();
                for (key, value) in &vars {
                    match value {
                        Some(value) => unsafe {
                            std::env::set_var(key, value);
                        },
                        None => unsafe {
                            std::env::remove_var(key);
                        },
                    }
                }
                Self {
                    _lock: lock,
                    previous,
                    _temp: temp,
                    root,
                    calls,
                }
            }

            fn calls(&self) -> Vec<String> {
                std::fs::read_to_string(&self.calls)
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_owned)
                    .collect()
            }

            fn drop_cache_calls(&self) -> Vec<String> {
                self.calls()
                    .into_iter()
                    .filter(|line| line.contains("drop_caches"))
                    .collect()
            }
        }

        impl Drop for FakeColimaRepo {
            fn drop(&mut self) {
                for (key, value) in self.previous.drain(..) {
                    match value {
                        Some(value) => unsafe {
                            std::env::set_var(key, value);
                        },
                        None => unsafe {
                            std::env::remove_var(key);
                        },
                    }
                }
            }
        }

        #[test]
        fn container_down_runs_vm_cache_drop_by_default_and_skips_when_opted_out() {
            for (no_vm_cache_drop, expected_drops) in [(false, 1), (true, 0)] {
                let env = FakeColimaRepo::install();
                // Pre-prepare the environment so `down` is not treated as a never-prepared no-op.
                let policy = effigy_containers::load_container_policy(&env.root, Some("web"))
                    .expect("load policy");
                effigy_containers::policy::render::prepare(&policy).expect("prepare");

                let deregistered = std::cell::Cell::new(false);
                run_container_down(
                    &env.root,
                    Some("web"),
                    no_vm_cache_drop,
                    false,
                    |_| {
                        deregistered.set(true);
                        Ok(Vec::new())
                    },
                    |_, _, effect| {
                        effect(&ProgressSource::waiting_for("the test backend to stop"))?;
                        Ok(BargeLeaseReturn::Unmanaged)
                    },
                )
                .expect("down succeeds");

                let calls = env.calls();
                assert!(
                    calls.iter().any(|call| call.contains("down")),
                    "no_vm_cache_drop={no_vm_cache_drop}: expected compose down call in {calls:?}"
                );
                assert!(
                    deregistered.get(),
                    "no_vm_cache_drop={no_vm_cache_drop}: gateway route deregistration must still run"
                );
                assert_eq!(
                    env.drop_cache_calls().len(),
                    expected_drops,
                    "no_vm_cache_drop={no_vm_cache_drop}: unexpected drop_caches calls in {calls:?}"
                );
            }
        }

        #[test]
        fn container_down_fails_honestly_on_surviving_containers_and_inventory_error() {
            for (mode, expected_backend_stop, expected_field) in [
                ("survivor", "incomplete", "surviving_containers"),
                ("error", "inventory_unverified", "inventory_error"),
            ] {
                let env = FakeColimaRepo::install();
                std::fs::write(env._temp.path().join("post-down-mode"), mode)
                    .expect("write post-down mode");
                let policy = effigy_containers::load_container_policy(&env.root, Some("web"))
                    .expect("load policy");
                effigy_containers::policy::render::prepare(&policy).expect("prepare");

                let error = run_container_down(
                    &env.root,
                    Some("web"),
                    true,
                    true,
                    |_| Ok(Vec::<String>::new()),
                    |_, _, effect| {
                        effect(&ProgressSource::waiting_for("the test backend to stop"))?;
                        Ok(BargeLeaseReturn::Unmanaged)
                    },
                )
                .expect_err("down must fail when post-teardown inventory is not cleanly empty");

                let EffigyRuntimeError::PartialContainerDown { report, errors, .. } = error else {
                    panic!("expected PartialContainerDown for mode={mode}, got {error}");
                };
                assert_eq!(report.json["ok"], false, "mode={mode}");
                assert_eq!(
                    report.json["backend_stop"], expected_backend_stop,
                    "mode={mode}: {}",
                    report.json
                );
                assert!(
                    !report.json[expected_field].is_null(),
                    "mode={mode}: expected `{expected_field}` in {}",
                    report.json
                );
                assert!(!errors.is_empty(), "mode={mode}: expected closeout error");
            }
        }

        #[test]
        fn container_reset_runs_vm_cache_drop_by_default_and_skips_when_opted_out() {
            for (no_vm_cache_drop, expected_drops) in [(false, 1), (true, 0)] {
                let env = FakeColimaRepo::install();
                let deregistered = std::cell::Cell::new(false);
                let volumes_removed = std::cell::Cell::new(false);

                run_container_reset(
                    &env.root,
                    Some("web"),
                    false,
                    false,
                    no_vm_cache_drop,
                    false,
                    |_| {
                        deregistered.set(true);
                        Ok(Vec::new())
                    },
                    |_, _, _| {
                        volumes_removed.set(true);
                        Ok(())
                    },
                    |_, _, effect| effect(&ProgressSource::waiting_for("the test backend to stop")),
                )
                .expect("reset succeeds");

                let calls = env.calls();
                assert!(
                    calls.iter().any(|call| call.contains("down")),
                    "no_vm_cache_drop={no_vm_cache_drop}: expected compose down call in {calls:?}"
                );
                assert!(
                    volumes_removed.get(),
                    "no_vm_cache_drop={no_vm_cache_drop}: volume cleanup must still run"
                );
                assert!(
                    deregistered.get(),
                    "no_vm_cache_drop={no_vm_cache_drop}: gateway route deregistration must still run"
                );
                assert_eq!(
                    env.drop_cache_calls().len(),
                    expected_drops,
                    "no_vm_cache_drop={no_vm_cache_drop}: unexpected drop_caches calls in {calls:?}"
                );
            }
        }
    }
}
