use std::io::{self, BufRead, Write};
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

#[derive(Debug, Clone)]
pub(super) struct RouteEvidence {
    pub domain: String,
    pub owner: String,
}

#[derive(Debug, Clone)]
pub(super) struct ContainerEvidence {
    pub name: String,
    pub owner: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct VolumeEvidence {
    pub name: String,
    pub project: Option<String>,
}

/// What this checkout already proves about the inspected project.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ProbeScope {
    /// The profile's kernel environment record exists for this checkout.
    pub has_record: bool,
    /// This checkout already minted its primary checkout identity.
    pub has_checkout_token: bool,
}

/// The runtime reads are deferred until the profile is known to be running.
/// A read that fails is an error, never an empty result: treating a Docker
/// or Colima failure as "nothing there" would let a real collision through.
pub(super) trait CollisionProbe {
    fn routes(&mut self) -> Result<Vec<RouteEvidence>, BootstrapError>;
    fn running(&mut self) -> Result<bool, BootstrapError>;
    fn containers(&mut self) -> Result<Vec<ContainerEvidence>, BootstrapError>;
    fn volumes(&mut self) -> Result<Vec<VolumeEvidence>, BootstrapError>;
}

pub(super) fn probe_environment(
    root: &Path,
    project: &str,
    domains: &[String],
    declared_volumes: &[String],
    scope: ProbeScope,
    probe: &mut impl CollisionProbe,
) -> Result<Vec<String>, BootstrapError> {
    let mut found = Vec::new();
    let mut foreign = false;
    for route in probe.routes()? {
        if domains.contains(&route.domain) && canonical(Path::new(&route.owner)) != root {
            foreign = true;
            found.push(format!(
                "gateway route `{}` belongs to {}",
                route.domain, route.owner
            ));
        }
    }
    if !probe.running()? {
        return Ok(found);
    }
    let mut owns_containers = false;
    for row in probe.containers()? {
        if owner_is_foreign(root, row.owner.as_deref(), scope.has_record) {
            foreign = true;
            found.push(format!(
                "container `{}` in project `{project}` belongs to {}",
                row.name,
                row.owner.as_deref().unwrap_or("an unknown checkout")
            ));
        } else if row
            .owner
            .as_deref()
            .is_some_and(|owner| canonical(Path::new(owner)) == root)
        {
            owns_containers = true;
        }
    }
    // A bootstrap that failed after creating this checkout's own resources left
    // no environment record. Its own containers or its primary checkout identity
    // still prove the project belongs to this checkout, so the volumes are not a
    // foreign collision and bootstrap resumes in primary scope.
    let owns_project =
        scope.has_record || (!foreign && (owns_containers || scope.has_checkout_token));
    if !owns_project {
        for volume in probe.volumes()? {
            let belongs = declared_volumes.contains(&volume.name)
                || match volume.project.as_deref().filter(|label| !label.is_empty()) {
                    Some(label) => label == project,
                    None => volume.name.starts_with(&format!("{project}_")),
                };
            if belongs {
                found.push(format!("volume `{}` in project `{project}`", volume.name));
            }
        }
    }
    Ok(found)
}

struct LiveProbe<'a> {
    checkout: &'a Path,
    policy: &'a effigy_containers::EffectiveContainerPolicy,
    routes: &'a [crate::runner::gateway_client::desired::DesiredRoute],
}

fn probe_error(context: &str, error: impl std::fmt::Display) -> BootstrapError {
    BootstrapError::task_invocation(format!("cannot {context} for collision probe: {error}"))
}

impl CollisionProbe for LiveProbe<'_> {
    fn routes(&mut self) -> Result<Vec<RouteEvidence>, BootstrapError> {
        Ok(self
            .routes
            .iter()
            .map(|route| RouteEvidence {
                domain: route.domain.clone(),
                owner: route.project.clone(),
            })
            .collect())
    }

    fn running(&mut self) -> Result<bool, BootstrapError> {
        use effigy_containers::exec::RuntimeObservation;
        match effigy_containers::exec::observe_runtime_backend(self.policy, self.checkout)
            .map_err(|error| probe_error("check whether the container runtime is running", error))?
        {
            RuntimeObservation::Running => Ok(true),
            RuntimeObservation::Stopped => Ok(false),
            RuntimeObservation::Unavailable { detail } => Err(probe_error(
                "check whether the container runtime is running",
                detail,
            )),
        }
    }

    fn containers(&mut self) -> Result<Vec<ContainerEvidence>, BootstrapError> {
        let rows = effigy_containers::exec::list_compose_containers_for_policy_including_stopped_with_timeout(self.checkout, self.policy, Duration::from_secs(5))
            .map_err(|error| probe_error("list containers", error))?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        // One batched inspect for every container, not one call per row.
        let names: Vec<String> = rows.iter().map(|row| row.container_name.clone()).collect();
        let output = effigy_containers::exec::inspect_containers_for_policy(
            self.checkout,
            self.policy,
            &names,
            Some(Instant::now() + Duration::from_secs(5)),
        )
        .map_err(|error| probe_error("inspect containers", error))?;
        let value: serde_json::Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| probe_error("inspect containers", error))?;
        let mut labels: std::collections::BTreeMap<String, String> =
            std::collections::BTreeMap::new();
        for item in value.as_array().into_iter().flatten() {
            let Some(name) = item.get("Name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            if let Some(label) = item
                .pointer("/Config/Labels/com.effigy.checkout")
                .and_then(serde_json::Value::as_str)
            {
                labels.insert(name.trim_start_matches('/').to_owned(), label.to_owned());
            }
        }
        Ok(rows
            .into_iter()
            .map(|row| {
                let owner = labels
                    .get(&row.container_name)
                    .filter(|value| !value.is_empty())
                    .cloned()
                    .or_else(|| row.working_dir.filter(|value| !value.is_empty()));
                ContainerEvidence {
                    name: row.container_name,
                    owner,
                }
            })
            .collect())
    }

    fn volumes(&mut self) -> Result<Vec<VolumeEvidence>, BootstrapError> {
        // The policy's actual runtime endpoint, not its Colima profile name:
        // a Docker-backed policy must list Docker volumes even when no
        // environment override is set.
        let endpoint = effigy_containers::backend::runtime_endpoint(self.checkout, self.policy)
            .map_err(|error| probe_error("resolve the runtime endpoint", error))?;
        Ok(list_volumes(self.checkout, &endpoint)
            .map_err(|error| probe_error("list volumes", error))?
            .into_iter()
            .map(|row| VolumeEvidence {
                name: row.name,
                project: row.project,
            })
            .collect())
    }
}

/// Inventory only: no runtime start, route registration, or checkout identity allocation.
pub(super) fn collisions(
    checkout: &Path,
    manifest: &TaskManifest,
) -> Result<Vec<String>, BootstrapError> {
    let Some(containers) = &manifest.containers else {
        return Ok(Vec::new());
    };
    if containers.environments.is_empty() {
        return Ok(Vec::new());
    }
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
        let domains = declared_route_claims(&policy)
            .into_iter()
            .filter(|claim| claim.shared_project.is_none())
            .map(|claim| claim.domain)
            .collect::<Vec<_>>();
        let declared_volumes = policy
            .managed_volumes
            .iter()
            .map(|volume| volume.name.clone())
            .collect::<Vec<_>>();
        let has_checkout_token = effigy_core::worktree_scope::load_checkout_token(checkout)
            .map_err(|error| BootstrapError::task_invocation(error.to_string()))?
            .is_some();
        let has_record =
            has_checkout_token && crate::runner::environment::record(&policy).is_some();
        found.extend(probe_environment(
            &root,
            &policy.project_name,
            &domains,
            &declared_volumes,
            ProbeScope {
                has_record,
                has_checkout_token,
            },
            &mut LiveProbe {
                checkout,
                policy: &policy,
                routes: &routes,
            },
        )?);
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
    // Terminal hand-over: the prompt owns stdin and stderr for its whole
    // exchange, so no spinner draws over the question (effigy#1113).
    effigy_ui::steps::prompt_terminal_stderr(|stdin, stderr| prompt_answer(found, stdin, stderr))
}

/// Ask on `output` and read answers from `input` until one is decided. Enter,
/// `y` or `yes` accepts; `n` or `no` declines; end of input declines.
fn prompt_answer(
    found: &[String],
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<bool, BootstrapError> {
    let io_error = |error: io::Error| BootstrapError::task_invocation(error.to_string());
    writeln!(
        output,
        "bootstrap found existing resources:\n  {}",
        found.join("\n  ")
    )
    .map_err(io_error)?;
    loop {
        write!(output, "Use ephemeral mode for this checkout (`effigy.runtimeScope = ephemeral`) so it gets isolated containers, volumes, and routes? [Y/n] ")
            .map_err(io_error)?;
        output.flush().map_err(io_error)?;
        let mut answer = String::new();
        if input.read_line(&mut answer).map_err(io_error)? == 0 {
            return Ok(false);
        }
        match answer.trim().to_ascii_lowercase().as_str() {
            "" | "y" | "yes" => {
                writeln!(output, "ephemeral scope enabled").map_err(io_error)?;
                return Ok(true);
            }
            "n" | "no" => return Ok(false),
            _ => writeln!(output, "Please answer y or n.").map_err(io_error)?,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::Path;

    use effigy_bootstrap::BootstrapError;

    use super::{probe_environment, prompt_answer, CollisionProbe, LiveProbe, ProbeScope};

    struct FailingProbe {
        fail_running: bool,
    }

    impl CollisionProbe for FailingProbe {
        fn routes(&mut self) -> Result<Vec<super::RouteEvidence>, BootstrapError> {
            Ok(Vec::new())
        }
        fn running(&mut self) -> Result<bool, BootstrapError> {
            if self.fail_running {
                return Err(BootstrapError::task_invocation("runtime probe exploded"));
            }
            Ok(true)
        }
        fn containers(&mut self) -> Result<Vec<super::ContainerEvidence>, BootstrapError> {
            Err(BootstrapError::task_invocation("docker inspect exploded"))
        }
        fn volumes(&mut self) -> Result<Vec<super::VolumeEvidence>, BootstrapError> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn probe_errors_propagate_instead_of_reading_as_empty() {
        let root = Path::new("/tmp/checkout");
        let mut failing_running = FailingProbe { fail_running: true };
        let error = probe_environment(
            root,
            "app",
            &[],
            &[],
            ProbeScope::default(),
            &mut failing_running,
        )
        .expect_err("running probe failure surfaces");
        assert!(
            error.to_string().contains("runtime probe exploded"),
            "{error}"
        );

        let mut failing_containers = FailingProbe {
            fail_running: false,
        };
        let error = probe_environment(
            root,
            "app",
            &[],
            &[],
            ProbeScope::default(),
            &mut failing_containers,
        )
        .expect_err("container probe failure surfaces");
        assert!(
            error.to_string().contains("docker inspect exploded"),
            "{error}"
        );
    }

    /// Run the prompt over `answers` and return its decision and everything it
    /// wrote, so the tests pin the question as well as the answer.
    fn ask(answers: &str) -> (bool, String) {
        let found = vec!["route 127.0.0.1:8080".to_string()];
        let mut input = Cursor::new(answers.as_bytes().to_vec());
        let mut output = Vec::new();
        let decision = prompt_answer(&found, &mut input, &mut output).expect("prompt answers");
        (
            decision,
            String::from_utf8(output).expect("utf-8 prompt output"),
        )
    }

    /// The real `LiveProbe` against a stub `docker`: a permission failure is
    /// a probe error, while the daemon-not-running answer is a stopped
    /// runtime that skips the container and volume reads.
    #[cfg(unix)]
    #[test]
    fn live_probe_distinguishes_a_stopped_engine_from_a_failing_one() {
        use crate::runner::test_support::DockerBackendFixture;

        let fixture = DockerBackendFixture::new();
        let policy = fixture.policy("demo", "workspace");

        fixture.state_engine_permission_denied();
        let error = probe_environment(
            fixture.root(),
            "demo",
            &[],
            &[],
            ProbeScope::default(),
            &mut LiveProbe {
                checkout: fixture.root(),
                policy: &policy,
                routes: &[],
            },
        )
        .expect_err("a permission failure surfaces instead of reading as stopped");
        assert!(error.to_string().contains("permission denied"), "{error}");

        let stopped = DockerBackendFixture::new();
        let stopped_policy = stopped.policy("demo", "workspace");
        stopped.state_engine_stopped();
        let found = probe_environment(
            stopped.root(),
            "demo",
            &[],
            &[],
            ProbeScope::default(),
            &mut LiveProbe {
                checkout: stopped.root(),
                policy: &stopped_policy,
                routes: &[],
            },
        )
        .expect("a stopped engine is a clean skip");
        assert!(found.is_empty(), "{found:?}");
    }

    /// A Docker-backed policy (selected by user preference, with no
    /// environment override) lists volumes through the Docker endpoint, not
    /// through its Colima profile name.
    #[cfg(unix)]
    #[test]
    fn live_probe_volumes_use_the_policy_runtime_endpoint() {
        use crate::runner::test_support::DockerBackendFixture;

        let fixture = DockerBackendFixture::new();
        let _no_override =
            crate::contract_test_support::EnvGuard::set_many(&[("EFFIGY_COMPOSE_BACKEND", None)]);
        let config_dir = fixture.root().join("home").join(".effigy");
        std::fs::create_dir_all(&config_dir).expect("user config dir");
        std::fs::write(
            config_dir.join("config.toml"),
            "[containers]\nbackend = \"docker\"\n",
        )
        .expect("user backend preference");
        let policy = fixture.policy("demo", "workspace");

        let mut probe = LiveProbe {
            checkout: fixture.root(),
            policy: &policy,
            routes: &[],
        };
        let volumes = probe.volumes().expect("docker volume listing");
        assert!(volumes.is_empty(), "{volumes:?}");
        assert!(
            fixture
                .calls()
                .iter()
                .any(|call| call.starts_with("volume ls")),
            "volumes were listed through docker: {:?}",
            fixture.calls()
        );
    }

    #[test]
    fn prompt_answer_lists_found_resources_then_asks() {
        let (_, output) = ask("n\n");
        assert!(output.starts_with(
            "bootstrap found existing resources:\n  route 127.0.0.1:8080\nUse ephemeral mode"
        ));
        assert!(output.ends_with("[Y/n] "));
    }

    #[test]
    fn prompt_answer_accepts_enter_yes_and_declines_no() {
        assert!(ask("\n").0);
        assert!(ask("Y\n").0);
        assert!(ask("yes\n").0);
        assert!(!ask("n\n").0);
        assert!(!ask("NO\n").0);
    }

    #[test]
    fn prompt_answer_reprompts_on_unknown_input() {
        let (decision, output) = ask("maybe\ny\n");
        assert!(decision);
        assert!(output.contains("Please answer y or n."));
        assert!(output.ends_with("ephemeral scope enabled\n"));
    }

    #[test]
    fn prompt_answer_declines_when_input_ends() {
        let (decision, output) = ask("");
        assert!(!decision);
        assert!(!output.contains("ephemeral scope enabled"));
    }
}
