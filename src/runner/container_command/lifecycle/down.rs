use super::status::annotate_host_process_status;
use crate::runner::container_command::barge_lifecycle;
use crate::runner::container_command::gateway_registration::deregister_gateway_routes_for_container;
use crate::runner::container_command::profile_inventory::{
    list_containers, list_networks, list_volumes,
};
use crate::runner::container_command::retire::{finish, release_gateway, retire_owned, same_path};
use crate::runner::container_command::support::{
    resolve_repo_root_or_invocation_cwd_scope, AnonymousVolumes, ContainerRepoScope,
};
use crate::runner::container_command::{closeout, deregister_runtime_gateway_routes, RunnerError};
use crate::runner::environment;
use effigy_containers::exec::shutdown_container_with_options;
use effigy_containers::{
    load_container_policy, named_volume_belongs_to, retire_report, EffectiveContainerPolicy,
    OwnedResource, ResourceKind, RetireOutcome,
};
use effigy_runtime::write::{
    run_container_down, run_container_down_all_with_hook, run_container_down_under_path_with_hook,
    DownReportFields,
};
use std::collections::BTreeSet;
use std::path::Path;

/// `container down --project <PROJECT> --profile <PROFILE>`: tear one project's
/// stack down on one profile, from any directory.
pub(in crate::runner::container_command) fn run_container_down_project_command(
    profile: &str,
    project: &str,
    remove_volumes: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    let observed = barge_lifecycle::observe_stack_lease(profile, project);
    let (outcome, routes) = teardown_project_resources(profile, project, remove_volumes)?;
    if !outcome.ok() && routes.is_ok() {
        return finish(outcome, None, output_json);
    }
    let mut report = retire_report(None, &outcome);
    let mut errors = outcome
        .failed
        .iter()
        .map(|failure| failure.error.clone())
        .collect::<Vec<_>>();
    match routes {
        Ok(()) => {
            let lease = barge_lifecycle::return_observed_lease(profile, project, observed);
            if let Some(error) = lease.error() {
                errors.push(format!("Barge reservation return failed: {error}"));
            }
            DownReportFields::Lease {
                barge_lease: &lease,
            }
            .apply(&mut report);
        }
        Err(error) => {
            DownReportFields::GatewayError {
                gateway_withdrawal_error: &error.to_string(),
            }
            .apply(&mut report);
            errors.push(format!("gateway route withdrawal failed: {error}"));
        }
    }
    if errors.is_empty() {
        return Ok(super::super::render_container_report(report, output_json));
    }
    DownReportFields::Failed { ok: false }.apply(&mut report);
    Err(effigy_runtime::EffigyRuntimeError::PartialContainerDown {
        report: Box::new(report),
        errors,
        output_json,
    }
    .into())
}

/// Remove the Effigy-owned stack of `project` on `profile`, without a checkout
/// or a manifest. It reads only that profile and never starts a stopped one.
///
/// Selects, in removal order, the project's Effigy-labelled containers (their
/// Compose project or `com.effigy.project` names `project`), its Compose
/// networks, and, only when `remove_volumes` is set, its volumes, including
/// persistent ones. Unlabelled and other projects' resources are never
/// touched. Gateway routes are withdrawn for each checkout a removed container
/// named, once no container on this profile still belongs to that checkout.
///
/// `Err` means the profile could not be read or a listing failed, so a caller
/// (Barge's lease sweep) keeps its lease and retries. A returned outcome that is
/// not `ok()` names the resources that remain.
pub(in crate::runner) fn teardown_project_on_profile(
    profile: &str,
    project: &str,
    remove_volumes: bool,
) -> Result<RetireOutcome, RunnerError> {
    let (outcome, routes) = teardown_project_resources(profile, project, remove_volumes)?;
    routes?;
    Ok(outcome)
}

fn teardown_project_resources(
    profile: &str,
    project: &str,
    remove_volumes: bool,
) -> Result<(RetireOutcome, Result<(), RunnerError>), RunnerError> {
    let cwd = std::env::temp_dir();
    require_running_profile(&cwd, profile)?;

    let mut checkouts = BTreeSet::new();
    let mut selected = Vec::new();
    let mut legacy_inline = false;
    for row in list_containers(&cwd, profile)? {
        let belongs = row.project.as_deref() == Some(project)
            || row.effigy_project.as_deref() == Some(project);
        if !belongs {
            continue;
        }
        if let Some(path) = row.owner_path() {
            checkouts.insert(path);
        } else if !row.carries_effigy_ownership() {
            let Some(path) = row.retired_inline_checkout() else {
                continue;
            };
            legacy_inline = true;
            checkouts.insert(path.display().to_string());
        }
        selected.push(row.resource(ResourceKind::Container, profile));
    }
    for name in list_networks(&cwd, profile, &[project.to_owned()])? {
        selected.push(OwnedResource {
            kind: ResourceKind::Network,
            name,
            profile: profile.to_owned(),
            persist: false,
        });
    }
    if remove_volumes {
        for row in list_volumes(&cwd, profile)? {
            if row.project.as_deref() != Some(project) {
                continue;
            }
            let owned = row.owner_path().is_some()
                || row.managed
                || (!legacy_inline && named_volume_belongs_to(&row.name, project));
            if owned {
                selected.push(row.resource(profile));
            }
        }
    }

    let projects = BTreeSet::from([project.to_owned()]);
    for checkout in &checkouts {
        crate::runner::fs_relay::stop_checkout_stack_relays(
            Path::new(checkout),
            &projects,
            Some(profile),
        );
    }

    let mut outcome = if selected.is_empty() {
        RetireOutcome::default()
    } else {
        retire_owned(&cwd, &selected, false, AnonymousVolumes::Keep)?
    };

    let routes = (|| {
        if checkouts.is_empty() {
            return Ok(());
        }
        let remaining = list_containers(&cwd, profile)?;
        for checkout in &checkouts {
            let still_in_use = remaining.iter().any(|row| {
                row.owner_path()
                    .or_else(|| {
                        row.retired_inline_checkout()
                            .map(|path| path.display().to_string())
                    })
                    .is_some_and(|path| same_path(&path, checkout))
            });
            if !still_in_use {
                outcome
                    .gateway
                    .routes
                    .extend(release_gateway(checkout)?.routes);
            }
        }
        Ok(())
    })();
    Ok((outcome, routes))
}

/// A profile that is not running publishes nothing and cannot be read without
/// starting it, which a project teardown never does.
fn require_running_profile(cwd: &Path, profile: &str) -> Result<(), RunnerError> {
    let info =
        effigy_containers::exec::colima_profile_info(cwd, profile).map_err(RunnerError::from)?;
    validate_running_profile(profile, info.as_ref())
}

fn validate_running_profile(
    profile: &str,
    info: Option<&effigy_containers::exec::ColimaProfileInfo>,
) -> Result<(), RunnerError> {
    if let Some(info) = info {
        if let Some(runtime) = info.runtime.as_deref() {
            if !info.supports_nerdctl() {
                return Err(RunnerError::task_invocation(format!(
                    "Colima profile `{profile}` uses the `{runtime}` runtime; this operation requires a containerd profile"
                )));
            }
        }
        if info.is_running() {
            return Ok(());
        }
    }

    Err(RunnerError::task_invocation(format!(
        "Colima profile `{profile}` is not running, so its containers cannot be read without starting it; start the profile and retry"
    )))
}

pub(in crate::runner) fn run_container_down_command(
    repo_override: Option<std::path::PathBuf>,
    name: Option<&str>,
    global: bool,
    no_vm_cache_drop: bool,
    expect_lease: Option<barge_lifecycle::ExpectedLease>,
    output_json: bool,
) -> Result<String, RunnerError> {
    if global {
        if repo_override.is_some() {
            return Err(RunnerError::task_invocation(
                "`effigy container down --global` does not accept `--repo`; it discovers running environments across repos",
            ));
        }
        return run_container_down_all_with_hook(
            no_vm_cache_drop,
            output_json,
            deregister_runtime_gateway_routes,
            environment::shutdown_hook(environment::Stop::DOWN, output_json),
        )
        .map_err(Into::into);
    }

    match resolve_repo_root_or_invocation_cwd_scope(repo_override)? {
        ContainerRepoScope::RepoRoot(repo_root) => run_container_down_adapter(
            &repo_root,
            name,
            no_vm_cache_drop,
            expect_lease,
            output_json,
        ),
        ContainerRepoScope::InvocationCwd(cwd) => {
            let rendered = run_container_down_under_path_with_hook(
                &cwd,
                name,
                no_vm_cache_drop,
                output_json,
                deregister_runtime_gateway_routes,
                environment::shutdown_hook(
                    environment::Stop::Down {
                        expected_lease: expect_lease.as_ref(),
                    },
                    output_json,
                ),
            )?;
            Ok(annotate_host_process_status(
                &cwd,
                name,
                output_json,
                rendered,
            ))
        }
    }
}

/// An attached bring-up that failed stops its scope as one stop transition,
/// after the reconcile run has closed.
pub(super) fn lifecycle_cleanup_failed_container_up(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    no_vm_cache_drop: bool,
) -> Result<(), RunnerError> {
    environment::stop(repo_root, policy, environment::Stop::DOWN, |_| {
        environment::stop_container_integrations(repo_root, policy);
        closeout::cleanup_failed_container_up(
            repo_root,
            policy,
            |repo_root, policy| {
                shutdown_container_with_options(repo_root, policy, no_vm_cache_drop)
                    .map_err(RunnerError::from)
            },
            |policy| deregister_gateway_routes_for_container(policy).map(|_| ()),
        )
    })
    .map_err(RunnerError::from)
    .and_then(environment::require_lease_return)
}

/// `container down`: one stop transition. It refuses while any run other
/// than a settling caller's own holds the environment (R4).
pub(super) fn run_container_down_adapter(
    repo_root: &Path,
    name: Option<&str>,
    no_vm_cache_drop: bool,
    expect_lease: Option<barge_lifecycle::ExpectedLease>,
    output_json: bool,
) -> Result<String, RunnerError> {
    load_container_policy(repo_root, name)?;
    let rendered = run_container_down(
        repo_root,
        name,
        no_vm_cache_drop,
        output_json,
        deregister_runtime_gateway_routes,
        environment::shutdown_hook(
            environment::Stop::Down {
                expected_lease: expect_lease.as_ref(),
            },
            output_json,
        ),
    )
    .map_err(RunnerError::from)?;
    Ok(annotate_host_process_status(
        repo_root,
        name,
        output_json,
        rendered,
    ))
}

/// A managed run's settle releasing the environment it started: the
/// ordinary `container down`, exempting only `run`'s own hold, which the
/// kernel grants once that run is settling (contract 053 §4, R4).
pub(in crate::runner) fn release_managed_environment(
    repo_root: &Path,
    name: Option<&str>,
    run: effigy_kernel::id::RunId,
    no_vm_cache_drop: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    load_container_policy(repo_root, name)?;
    run_container_down(
        repo_root,
        name,
        no_vm_cache_drop,
        output_json,
        deregister_runtime_gateway_routes,
        environment::shutdown_hook(environment::Stop::Settling(run), output_json),
    )
    .map_err(RunnerError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn down_names_non_containerd_runtime_for_explicit_profile() {
        let info = effigy_containers::exec::ColimaProfileInfo {
            status: "Running".to_owned(),
            runtime: Some("docker".to_owned()),
        };

        let error = validate_running_profile("default", Some(&info))
            .expect_err("Docker profiles cannot be read through nerdctl");

        assert!(error
            .to_string()
            .contains("profile `default` uses the `docker` runtime"));
        assert!(error.to_string().contains("requires a containerd profile"));
    }
}
