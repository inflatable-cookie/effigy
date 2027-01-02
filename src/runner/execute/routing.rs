use effigy_exec::routing::{route, DeclaredTarget, ExecContext, ExecTarget, RoutingDecision};
use effigy_manifest::{
    ManifestContainerConfig, ManifestContainersConfig, ManifestSystemsConfig, ManifestTask,
    ManifestTaskRunIn,
};

use super::binding::{resolve_execution_binding_resolution, ExecutionBindingKind};
use crate::runner::container_runtime::inside_container_handoff;
use crate::runner::error::RunnerError;

#[derive(Debug)]
pub(in crate::runner) struct RoutedTaskExecution {
    pub(in crate::runner) decision: RoutingDecision,
}

pub(in crate::runner) fn route_standard_task_execution(
    command_name: &str,
    default_run_in: Option<ManifestTaskRunIn>,
    task: &ManifestTask,
    systems: Option<&ManifestSystemsConfig>,
    containers: Option<&ManifestContainersConfig>,
    is_container_running: impl Fn(&str) -> Result<bool, RunnerError>,
) -> Result<RoutedTaskExecution, RunnerError> {
    if inside_container_handoff() {
        return Ok(RoutedTaskExecution {
            decision: RoutingDecision::host("running inside an effigy container handoff"),
        });
    }

    let binding_resolution = resolve_execution_binding_resolution(
        default_run_in,
        systems,
        containers,
        command_name,
        task,
        "standard task routing",
    )?;

    let task_run_in = task.effective_run_in(default_run_in);
    let binding_is_host = binding_resolution.kind() == ExecutionBindingKind::Host;
    let explicit_container = if binding_resolution.kind() == ExecutionBindingKind::NamedContainer {
        binding_resolution
            .requested_container_name()
            .map(str::to_owned)
            .or_else(|| containers.and_then(|config| config.default.clone()))
    } else {
        None
    };

    let (target_container, target_primary_service) =
        resolve_routing_containers(containers, explicit_container.as_deref())?;
    if task_run_in == ManifestTaskRunIn::Container && target_container.is_none() {
        return Err(RunnerError::task_invocation(format!(
            "task `{command_name}` declares `run_in = \"container\"`, but no container target is defined"
        )));
    }
    // A named container is the only container a task can declare: when the
    // task asks for one, `resolve_routing_containers` has already resolved it.
    let declared = if task_run_in == ManifestTaskRunIn::Host || binding_is_host {
        DeclaredTarget::Host
    } else if let Some(container) = explicit_container {
        DeclaredTarget::Container(container)
    } else {
        DeclaredTarget::Default
    };
    let container_running = match target_container.as_deref() {
        Some(name) => is_container_running(name)?,
        None => false,
    };

    let context = match (target_container, target_primary_service) {
        (Some(container), Some(primary_service)) => ExecContext {
            default_container: Some(container),
            primary_service: Some(primary_service),
            container_running,
        },
        _ => ExecContext::none(),
    };

    Ok(RoutedTaskExecution {
        decision: route(&context, &declared),
    })
}

fn resolve_routing_containers(
    containers: Option<&ManifestContainersConfig>,
    explicit_container: Option<&str>,
) -> Result<(Option<String>, Option<String>), RunnerError> {
    let Some(containers) = containers else {
        return Ok((None, None));
    };

    let target_container = explicit_container.map(str::to_owned);
    let target_primary_service = target_container
        .as_deref()
        .map(|name| primary_service_for(containers, name))
        .transpose()?;

    Ok((target_container, target_primary_service))
}

/// Resolve the (container, primary service) pair a named-container selection
/// routes to, mirroring `resolve_routing_containers` for non-executing plan
/// surfaces. Returns `None` when no container target applies.
pub(in crate::runner) fn planned_container_target(
    containers: Option<&ManifestContainersConfig>,
    requested_container: Option<&str>,
) -> Result<Option<(String, String)>, RunnerError> {
    let (container, service) = resolve_routing_containers(containers, requested_container)?;
    Ok(container.zip(service))
}

fn primary_service_for(
    containers: &ManifestContainersConfig,
    container_name: &str,
) -> Result<String, RunnerError> {
    let config = containers.environments.get(container_name).ok_or_else(|| {
        let available = if containers.environments.is_empty() {
            "<none>".to_owned()
        } else {
            containers
                .environments
                .keys()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        RunnerError::task_invocation(format!(
            "container `{container_name}` is not defined in `[containers]` (available: {available})"
        ))
    })?;
    container_primary_service(container_name, config)
}

fn container_primary_service(
    container_name: &str,
    config: &ManifestContainerConfig,
) -> Result<String, RunnerError> {
    config.primary_service.clone().ok_or_else(|| {
        RunnerError::task_invocation(format!(
            "container `{container_name}` must declare `primary_service` for transparent execution"
        ))
    })
}

pub(in crate::runner) fn routed_container_target(
    decision: &RoutingDecision,
) -> Option<(&str, &str)> {
    match &decision.target {
        ExecTarget::Container { container, service } => {
            Some((container.as_str(), service.as_str()))
        }
        _ => None,
    }
}

pub(in crate::runner) fn routed_not_running_container(decision: &RoutingDecision) -> Option<&str> {
    match &decision.target {
        ExecTarget::ContainerNotRunning { container } => Some(container.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract_test_support::EnvGuard;

    fn manifest_task() -> ManifestTask {
        ManifestTask::default()
    }

    fn containers_toml(body: &str) -> ManifestContainersConfig {
        #[derive(serde::Deserialize)]
        struct Wrapper {
            containers: ManifestContainersConfig,
        }

        toml::from_str::<Wrapper>(body)
            .expect("parse containers")
            .containers
    }

    fn systems_toml(body: &str) -> ManifestSystemsConfig {
        #[derive(serde::Deserialize)]
        struct Wrapper {
            systems: ManifestSystemsConfig,
        }

        toml::from_str::<Wrapper>(body)
            .expect("parse systems")
            .systems
    }

    /// What the running-container probe must see.
    enum Probe {
        /// Routing must decide without asking whether a container runs.
        Never,
        /// The probe may be asked about any container.
        Any,
        /// The probe is asked about exactly this container.
        Container(&'static str),
    }

    struct Row {
        /// The test this row replaced.
        label: &'static str,
        containers: Option<&'static str>,
        systems: Option<&'static str>,
        default_run_in: Option<ManifestTaskRunIn>,
        task: ManifestTask,
        probe: Probe,
        /// The routed `(container, primary service)`, or `None` for the host.
        target: Option<(&'static str, &'static str)>,
    }

    const WEB: &str =
        "\n[containers]\ndefault = \"web\"\n\n[containers.web]\nprimary_service = \"app\"\n";
    const WEB_AND_JOBS: &str = "\n[containers]\ndefault = \"web\"\n\n[containers.web]\nprimary_service = \"app\"\n\n[containers.jobs]\nprimary_service = \"worker\"\n";
    const DEV: &str = "\n[systems]\ndefault = \"dev\"\n\n[systems.dev]\n";
    const DEV_WEB_APP: &str = "\n[systems]\ndefault = \"dev\"\n\n[systems.dev]\ndefault_workspace = \"app\"\n\n[systems.dev.workspaces.app]\ncontainer = \"web\"\n";

    fn row(
        label: &'static str,
        containers: Option<&'static str>,
        systems: Option<&'static str>,
        probe: Probe,
        target: Option<(&'static str, &'static str)>,
    ) -> Row {
        Row {
            label,
            containers,
            systems,
            default_run_in: None,
            task: manifest_task(),
            probe,
            target,
        }
    }

    #[test]
    fn routing_decisions_by_declared_targets() {
        let _env = EnvGuard::set_many(&[("EFFIGY_INTERNAL_CONTAINER_HANDOFF", None)]);
        let rows = [
            row(
                "routes_host_when_no_default_system_target_resolves",
                Some(WEB),
                None,
                Probe::Never,
                None,
            ),
            row(
                "unrelated_non_default_system_container_does_not_capture_plain_tasks",
                Some("\n[containers.release]\nprimary_service = \"builder\"\n"),
                Some("\n[systems.release.workspaces.linux]\ncontainer = \"release\"\n"),
                Probe::Never,
                None,
            ),
            row(
                "routes_to_default_system_workspace_container_without_context_marker",
                Some(WEB),
                Some(DEV_WEB_APP),
                Probe::Container("web"),
                Some(("web", "app")),
            ),
            Row {
                task: ManifestTask {
                    run_in: Some(ManifestTaskRunIn::Either),
                    ..Default::default()
                },
                ..row(
                    "explicit_either_runs_on_host_without_checking_default_container",
                    Some(WEB),
                    Some(DEV_WEB_APP),
                    Probe::Never,
                    None,
                )
            },
            row(
                "routes_to_default_container_when_running",
                Some(WEB),
                Some(DEV),
                Probe::Container("web"),
                Some(("web", "app")),
            ),
            Row {
                task: ManifestTask {
                    run_in: Some(ManifestTaskRunIn::Host),
                    ..Default::default()
                },
                ..row(
                    "host_override_beats_default_execution_container",
                    Some(WEB),
                    Some(DEV),
                    Probe::Any,
                    None,
                )
            },
            Row {
                task: ManifestTask {
                    run_in: Some(ManifestTaskRunIn::Container),
                    system: Some("seed".to_owned()),
                    workspace: Some("app".to_owned()),
                    ..Default::default()
                },
                ..row(
                    "bootstrap_container_seed_with_explicit_workspace_routes_to_its_container",
                    Some("\n[containers.web]\nprimary_service = \"app\"\n"),
                    Some("\n[systems.seed]\ndefault_workspace = \"app\"\n\n[systems.seed.workspaces.app]\ncontainer = \"web\"\n"),
                    Probe::Any,
                    Some(("web", "app")),
                )
            },
            Row {
                default_run_in: Some(ManifestTaskRunIn::Host),
                task: ManifestTask {
                    container_lifecycle: Some(true),
                    ..Default::default()
                },
                ..row(
                    "container_lifecycle_beats_manifest_default_host_run_in",
                    Some(WEB),
                    Some(DEV),
                    Probe::Any,
                    Some(("web", "app")),
                )
            },
            Row {
                default_run_in: Some(ManifestTaskRunIn::Either),
                task: ManifestTask {
                    container_lifecycle: Some(true),
                    run_in: Some(ManifestTaskRunIn::Host),
                    ..Default::default()
                },
                ..row(
                    "explicit_host_run_in_still_beats_container_lifecycle",
                    Some(WEB),
                    Some(DEV),
                    Probe::Any,
                    None,
                )
            },
            row(
                "multiple_containers_without_default_system_do_not_capture_plain_tasks",
                Some(WEB_AND_JOBS),
                None,
                Probe::Any,
                None,
            ),
            Row {
                task: ManifestTask {
                    workspace: Some("jobs".to_owned()),
                    ..Default::default()
                },
                ..row(
                    "explicit_workspace_container_uses_target_primary_service",
                    Some(WEB_AND_JOBS),
                    Some("\n[systems]\ndefault = \"dev\"\n\n[systems.dev]\ndefault_workspace = \"jobs\"\n\n[systems.dev.workspaces.jobs]\ncontainer = \"jobs\"\n"),
                    Probe::Container("jobs"),
                    Some(("jobs", "worker")),
                )
            },
            Row {
                default_run_in: Some(ManifestTaskRunIn::Host),
                ..row(
                    "manifest_default_run_in_host_beats_default_execution_container",
                    Some(WEB),
                    Some(DEV),
                    Probe::Any,
                    None,
                )
            },
            Row {
                task: ManifestTask {
                    workspace: Some("app".to_owned()),
                    ..Default::default()
                },
                ..row(
                    "workspace_binding_uses_named_container_for_routing",
                    Some(WEB_AND_JOBS),
                    Some("\n[systems]\ndefault = \"dev\"\n\n[systems.dev]\ndefault_workspace = \"app\"\n\n[systems.dev.workspaces.app]\ncontainer = \"jobs\"\n"),
                    Probe::Container("jobs"),
                    Some(("jobs", "worker")),
                )
            },
            row(
                "implied_default_workspace_uses_default_container_for_routing",
                Some("\n[containers]\ndefault = \"app\"\n\n[containers.app]\nprimary_service = \"workspace\"\n"),
                Some(DEV),
                Probe::Container("app"),
                Some(("app", "workspace")),
            ),
        ];
        for Row {
            label,
            containers,
            systems,
            default_run_in,
            task,
            probe,
            target,
        } in rows
        {
            let containers = containers.map(containers_toml);
            let systems = systems.map(systems_toml);
            let routed = route_standard_task_execution(
                "build",
                default_run_in,
                &task,
                systems.as_ref(),
                containers.as_ref(),
                |name| match probe {
                    Probe::Never => panic!("{label}: the running probe must not be asked"),
                    Probe::Any => Ok(true),
                    Probe::Container(expected) => {
                        assert_eq!(name, expected, "{label}");
                        Ok(true)
                    }
                },
            )
            .unwrap_or_else(|error| panic!("{label}: {error}"));
            assert_eq!(routed_container_target(&routed.decision), target, "{label}");
            if target.is_none() {
                assert!(
                    matches!(routed.decision.target, ExecTarget::Host),
                    "{label}: {:?}",
                    routed.decision.target
                );
            }
        }
    }

    #[test]
    fn declared_task_named_like_an_effigy_command_routes_by_its_declaration() {
        // A declared task called `doctor`, `tasks` or `release` is routed by
        // its own `run_in`, exactly like any other task. The name never sends
        // it to the host.
        let _env = EnvGuard::set_many(&[("EFFIGY_INTERNAL_CONTAINER_HANDOFF", None)]);
        let containers = containers_toml(
            r#"
[containers]
default = "web"

[containers.web]
primary_service = "app"
"#,
        );
        let systems = systems_toml(
            r#"
[systems]
default = "dev"

[systems.dev]
"#,
        );
        for name in ["doctor", "tasks", "release", "init"] {
            let routed = route_standard_task_execution(
                name,
                None,
                &manifest_task(),
                Some(&systems),
                Some(&containers),
                |container| {
                    assert_eq!(container, "web");
                    Ok(true)
                },
            )
            .expect("route");
            assert_eq!(
                routed_container_target(&routed.decision),
                Some(("web", "app")),
                "`{name}` declares nothing, so it runs in the default container"
            );

            let host_declared = ManifestTask {
                run_in: Some(ManifestTaskRunIn::Host),
                ..Default::default()
            };
            let routed = route_standard_task_execution(
                name,
                None,
                &host_declared,
                Some(&systems),
                Some(&containers),
                |_| panic!("a host-declared task does not check the container"),
            )
            .expect("route");
            assert!(
                matches!(routed.decision.target, ExecTarget::Host),
                "`{name}` declares run_in = \"host\", so it runs on the host"
            );
        }
    }

    #[test]
    fn container_override_requires_container_target() {
        let _env = EnvGuard::set_many(&[("EFFIGY_INTERNAL_CONTAINER_HANDOFF", None)]);
        let mut task = manifest_task();
        task.run_in = Some(ManifestTaskRunIn::Container);

        let error = route_standard_task_execution("build", None, &task, None, None, |_| Ok(true))
            .expect_err("container override should require a container target");
        assert!(error
            .to_string()
            .contains("declares `run_in = \"container\"`, but no container target is defined"));
    }

    #[test]
    fn workspace_binding_errors_until_runtime_support_lands() {
        let _env = EnvGuard::set_many(&[("EFFIGY_INTERNAL_CONTAINER_HANDOFF", None)]);
        let systems = systems_toml(
            r#"
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
"#,
        );
        let mut task = manifest_task();
        task.workspace = Some("app".to_owned());

        let error =
            route_standard_task_execution("build", None, &task, Some(&systems), None, |_| {
                panic!("routing should fail before runtime lookup")
            })
            .expect_err("workspace binding should not route through legacy path");
        assert!(error
            .to_string()
            .contains("requires that workspace to declare a backing container"));
    }
}
