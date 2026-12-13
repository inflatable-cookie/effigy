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
pub(super) trait CollisionProbe {
    fn routes(&mut self) -> Vec<RouteEvidence>;
    fn running(&mut self) -> bool;
    fn containers(&mut self) -> Vec<ContainerEvidence>;
    fn volumes(&mut self) -> Vec<VolumeEvidence>;
}

pub(super) fn probe_environment(
    root: &Path,
    project: &str,
    domains: &[String],
    declared_volumes: &[String],
    scope: ProbeScope,
    probe: &mut impl CollisionProbe,
) -> Vec<String> {
    let mut found = Vec::new();
    let mut foreign = false;
    for route in probe.routes() {
        if domains.contains(&route.domain) && canonical(Path::new(&route.owner)) != root {
            foreign = true;
            found.push(format!(
                "gateway route `{}` belongs to {}",
                route.domain, route.owner
            ));
        }
    }
    if !probe.running() {
        return found;
    }
    let mut owns_containers = false;
    for row in probe.containers() {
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
        for volume in probe.volumes() {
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
    found
}

struct LiveProbe<'a> {
    checkout: &'a Path,
    policy: &'a effigy_containers::EffectiveContainerPolicy,
    routes: &'a [crate::runner::gateway_client::desired::DesiredRoute],
}

impl CollisionProbe for LiveProbe<'_> {
    fn routes(&mut self) -> Vec<RouteEvidence> {
        self.routes
            .iter()
            .map(|route| RouteEvidence {
                domain: route.domain.clone(),
                owner: route.project.clone(),
            })
            .collect()
    }

    fn running(&mut self) -> bool {
        effigy_containers::exec::colima_is_running_with_deadline(
            self.policy,
            self.checkout,
            Some(Instant::now() + Duration::from_secs(5)),
        )
        .unwrap_or(false)
    }

    fn containers(&mut self) -> Vec<ContainerEvidence> {
        let rows = effigy_containers::exec::list_compose_containers_for_policy_including_stopped_with_timeout(self.checkout, self.policy, Duration::from_secs(5)).unwrap_or_default();
        rows.into_iter()
            .map(|row| {
                let output = effigy_containers::exec::inspect_containers_for_policy(
                    self.checkout,
                    self.policy,
                    std::slice::from_ref(&row.container_name),
                    Some(Instant::now() + Duration::from_secs(5)),
                );
                let label = output.ok().and_then(|output| {
                    let value: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
                    value
                        .as_array()?
                        .first()?
                        .pointer("/Config/Labels/com.effigy.checkout")?
                        .as_str()
                        .map(str::to_owned)
                });
                let owner = label
                    .filter(|value| !value.is_empty())
                    .or(row.working_dir.filter(|value| !value.is_empty()));
                ContainerEvidence {
                    name: row.container_name,
                    owner,
                }
            })
            .collect()
    }

    fn volumes(&mut self) -> Vec<VolumeEvidence> {
        list_volumes(self.checkout, &self.policy.profile)
            .unwrap_or_default()
            .into_iter()
            .map(|row| VolumeEvidence {
                name: row.name,
                project: row.project,
            })
            .collect()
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
        ));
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

    use super::prompt_answer;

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
