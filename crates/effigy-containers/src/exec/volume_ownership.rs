//! Check the selected runtime's volume labels at the point of reuse or removal.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;
use std::process::Output;
use std::time::{Duration, Instant};

use effigy_catalog::volumes::{inspect_volumes_command, remove_volume_command};
use effigy_kernel::ctx::{CancelToken, EffectClass};
use effigy_kernel::gate::{Gate, GateGuard, Wait};
use effigy_kernel::id::ResourceId;
use effigy_kernel::root::StateRoot;
use serde::Deserialize;
use serde_yaml::Value;

use crate::compose::{compose_target_for_repo, ComposeTarget};
use crate::policy::data_from::{borrowed_volume_ensure_commands, peer_project_name};
use crate::runtime::scope::{
    verify_volume_checkout_labels, COMPOSE_PROJECT_LABEL, MANAGED_LABEL, PROJECT_LABEL,
    VOLUME_NAME_LABEL,
};
use crate::EffectiveContainerPolicy;

use super::{run_backend_invocation_until, ContainerExecError};

const VOLUME_CHECK_BUDGET: Duration = Duration::from_secs(20);

/// Check before an activation takes down a peer or starts a shared service.
pub fn verify_compose_volume_reuse(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), ContainerExecError> {
    check_compose_volumes(repo_root, policy, false, false, None).map(|_| ())
}

/// Hold the same host-side gates through the Compose effect. Two Effigy
/// activations can otherwise both see a fresh name before Compose creates it.
pub(super) fn admit_compose_volume_effect(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    remove: bool,
    deadline: Option<Instant>,
) -> Result<Option<GateGuard>, ContainerExecError> {
    check_compose_volumes(repo_root, policy, remove, true, deadline)
}

fn check_compose_volumes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    remove: bool,
    lock: bool,
    deadline: Option<Instant>,
) -> Result<Option<GateGuard>, ContainerExecError> {
    let targets = compose_volume_targets(policy, remove)?;
    if targets.is_empty() {
        return Ok(None);
    }
    if remove {
        crate::backend::runtime_endpoint(repo_root, policy).map_err(refusal)?;
    }
    let runtime = VolumeRuntime::new(repo_root, policy, deadline)?;
    let gate = lock.then(|| runtime.lock(targets.keys())).transpose()?;
    runtime.inspect(policy, &targets, remove)?;
    Ok(gate)
}

/// Check local volumes before a data-preserving reset dismantles the project.
/// Include individual cleanup names if the workspace render renamed them.
pub fn verify_reset_volumes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    cleanup_names: &[String],
) -> Result<(), ContainerExecError> {
    let mut targets = compose_volume_targets(policy, true)?;
    targets.extend(cleanup_names.iter().map(|name| (name.clone(), false)));
    if targets.is_empty() {
        return Ok(());
    }
    crate::backend::runtime_endpoint(repo_root, policy).map_err(refusal)?;
    VolumeRuntime::new(repo_root, policy, None)?.inspect(policy, &targets, true)?;
    Ok(())
}

/// Remove only Effigy-managed volumes for the keep-data reset. Recheck under
/// the gate because the preceding Compose teardown may have taken time.
pub fn remove_managed_reset_volumes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    names: &[String],
) -> Result<(), ContainerExecError> {
    if names.is_empty() {
        return Ok(());
    }
    crate::backend::runtime_endpoint(repo_root, policy).map_err(refusal)?;
    let targets = names
        .iter()
        .map(|name| (name.clone(), false))
        .collect::<BTreeMap<_, _>>();
    let runtime = VolumeRuntime::new(repo_root, policy, None)?;
    let _gate = runtime.lock(targets.keys())?;
    for volume in runtime.inspect(policy, &targets, true)?.values() {
        if volume.managed_by(&policy.project_name) {
            let command = remove_volume_command(&volume.name);
            runtime.capture(&command.args, &command.description)?;
        } else {
            eprintln!(
                "[warn] reset kept volume `{}` without Effigy management labels for `{}`",
                volume.name, policy.name
            );
        }
    }
    Ok(())
}

/// Create only borrowed volumes that are genuinely absent and re-inspect
/// afterward. An idempotent create can return a volume created by another
/// runtime client in the meantime.
pub fn ensure_borrowed_data_volumes(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), ContainerExecError> {
    if policy.borrowed_volumes.is_empty() {
        return Ok(());
    }
    let targets = policy
        .borrowed_volumes
        .iter()
        .map(|volume| (volume.name.clone(), true))
        .collect::<BTreeMap<_, _>>();
    let runtime = VolumeRuntime::new(repo_root, policy, None)?;
    let _gate = runtime.lock(targets.keys())?;
    let present = runtime.inspect(policy, &targets, false)?;
    if present.len() != targets.len() {
        let commands = borrowed_volume_ensure_commands(policy).map_err(refusal)?;
        for command in commands {
            if command
                .args
                .last()
                .is_some_and(|name| !present.contains_key(name))
            {
                runtime.capture(&command.args, &command.description)?;
            }
        }
        let present = runtime.inspect(policy, &targets, false)?;
        if let Some(missing) = targets.keys().find(|name| !present.contains_key(*name)) {
            return Err(refusal(format!(
                "borrowed volume `{missing}` is absent after creation"
            )));
        }
    }
    Ok(())
}

/// The rendered definitions are the names Compose actually uses. Workspace
/// rewriting can change a catalog volume's name or add named workspace mounts.
fn compose_volume_targets(
    policy: &EffectiveContainerPolicy,
    remove: bool,
) -> Result<BTreeMap<String, bool>, ContainerExecError> {
    let mut definitions = serde_yaml::Mapping::new();
    for path in &policy.compose_files {
        let content = policy.read_compose(path).map_err(refusal)?;
        let document: Value = serde_yaml::from_str(&content).map_err(refusal)?;
        let Some(volumes) = document.get("volumes").filter(|value| !value.is_null()) else {
            continue;
        };
        let volumes = volumes
            .as_mapping()
            .ok_or_else(|| refusal("expected a Compose volumes mapping"))?;
        for (key, volume) in volumes {
            crate::workspace::merge_volume_definition(
                definitions.entry(key.clone()).or_insert(Value::Null),
                volume,
            );
        }
    }
    let mut targets = BTreeMap::new();
    for (key, definition) in definitions {
        let key = key
            .as_str()
            .ok_or_else(|| refusal("expected a Compose volume key"))?;
        let external = definition.get("external").and_then(Value::as_bool) == Some(true);
        if external && remove {
            continue;
        }
        let name = match definition.get("name") {
            Some(name) => name
                .as_str()
                .ok_or_else(|| refusal(format!("volume `{key}` has an unresolved Compose name")))?
                .to_owned(),
            None if external => key.to_owned(),
            None => format!("{}_{key}", policy.project_name),
        };
        if !valid_volume_name(&name) {
            return Err(refusal(format!(
                "volume `{key}` has an unresolved Compose name `{name}`"
            )));
        }
        let borrowed = policy
            .borrowed_volumes
            .iter()
            .any(|volume| volume.name == name);
        targets.insert(name, borrowed);
    }
    Ok(targets)
}

struct VolumeRuntime<'a> {
    repo_root: &'a Path,
    program: OsString,
    prefix: Vec<OsString>,
    engine: &'static str,
    context: String,
    env: Vec<(String, OsString)>,
    deadline: Instant,
}

impl<'a> VolumeRuntime<'a> {
    fn new(
        repo_root: &'a Path,
        policy: &EffectiveContainerPolicy,
        deadline: Option<Instant>,
    ) -> Result<Self, ContainerExecError> {
        // Use the same Docker target (including a recorded context) or
        // Colima profile as the Compose effect.
        let target = compose_target_for_repo(repo_root, policy).map_err(refusal)?;
        let mut env = vec![("SSH_ASKPASS_REQUIRE".to_owned(), "never".into())];
        let (program, prefix, engine, context) = match target {
            ComposeTarget::Docker(docker) => {
                let flags = docker.target().map(|target| target.cli_args());
                let context = flags.map(|[_, value]| value.to_owned()).unwrap_or_else(|| {
                    crate::environment::select_backend(repo_root, policy).context
                });
                let prefix = flags.into_iter().flatten().map(OsString::from).collect();
                (
                    docker.program().to_owned(),
                    prefix,
                    "docker-compose",
                    context,
                )
            }
            ComposeTarget::Nerdctl(_) => {
                let colima = crate::colima::colima_handle().map_err(refusal)?;
                env.push((
                    "COLIMA_HOME".to_owned(),
                    colima.home().as_os_str().to_owned(),
                ));
                let mut prefix = Vec::new();
                // Barge removes these variables from Colima Compose's wrapper
                // too, so they cannot redirect the inspection to another store.
                for (key, _) in std::env::vars_os() {
                    if [b"CONTAINERD_".as_slice(), b"NERDCTL_"]
                        .iter()
                        .any(|prefix| key.as_encoded_bytes().starts_with(prefix))
                    {
                        prefix.extend(["-u".into(), key]);
                    }
                }
                prefix.push(colima.program().to_owned());
                prefix.extend(["nerdctl", "--profile", &policy.profile, "--"].map(OsString::from));
                (
                    "/usr/bin/env".into(),
                    prefix,
                    "colima-nerdctl",
                    policy.profile.clone(),
                )
            }
            _ => {
                return Err(refusal(
                    "the selected Compose backend cannot inspect volumes",
                ))
            }
        };
        let budget = Instant::now() + VOLUME_CHECK_BUDGET;
        Ok(Self {
            repo_root,
            program,
            prefix,
            engine,
            context,
            env,
            deadline: deadline.map_or(budget, |limit| limit.min(budget)),
        })
    }

    fn lock<'b>(
        &self,
        names: impl Iterator<Item = &'b String>,
    ) -> Result<GateGuard, ContainerExecError> {
        let context = if self.context.is_empty() {
            "default"
        } else {
            &self.context
        };
        let ids = names
            .map(|name| ResourceId::data(self.engine, context, name))
            .collect::<Result<Vec<_>, _>>()
            .map_err(refusal)?;
        let cx = crate::environment::operation(
            EffectClass::Mutate,
            CancelToken::default(),
            VOLUME_CHECK_BUDGET,
        )
        .effects()
        .map_err(refusal)?;
        let home = crate::environment::state_home().map_err(refusal)?;
        let root = StateRoot::runtime_machine_effects(&cx, &home).map_err(refusal)?;
        Gate::acquire(&cx, &root, &ids, Wait::Until(self.deadline)).map_err(refusal)
    }

    fn capture(&self, args: &[impl AsRef<str>], label: &str) -> Result<Output, ContainerExecError> {
        let mut argv = self.prefix.clone();
        argv.extend(args.iter().map(|arg| OsString::from(arg.as_ref())));
        run_backend_invocation_until(
            self.repo_root,
            &self.program,
            &argv,
            label,
            &self.env,
            self.deadline,
        )
    }

    fn inspect(
        &self,
        policy: &EffectiveContainerPolicy,
        targets: &BTreeMap<String, bool>,
        remove: bool,
    ) -> Result<BTreeMap<String, VolumeInspection>, ContainerExecError> {
        // A successful exact-name comparison against the unfiltered listing
        // proves absence. Filtered project listings hide same-name lookalikes.
        let output = self.capture(&["volume", "ls", "--quiet"], "list runtime volume names")?;
        let listing = std::str::from_utf8(&output.stdout).map_err(refusal)?;
        let mut names = BTreeSet::new();
        for name in listing.lines().filter(|line| !line.is_empty()) {
            if !valid_volume_name(name) {
                return Err(refusal("runtime volume listing contained an invalid name"));
            }
            if targets.contains_key(name) {
                names.insert(name.to_owned());
            }
        }
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let command = inspect_volumes_command(&names.iter().cloned().collect::<Vec<_>>());
        let label = format!(
            "inspect runtime volumes {}",
            names.iter().cloned().collect::<Vec<_>>().join(", ")
        );
        let output = self.capture(&command.args, &label)?;
        let metadata: Vec<VolumeInspection> = serde_json::from_slice(&output.stdout)
            .map_err(|error| refusal(format!("{label}: {error}")))?;
        let mut remaining = names;
        let mut inspected = BTreeMap::new();
        for volume in metadata {
            if !remaining.remove(&volume.name) {
                return Err(refusal(format!(
                    "unexpected or duplicate volume `{}` in inspection",
                    volume.name
                )));
            }
            let project = if targets[&volume.name] {
                peer_project_name(policy)
            } else {
                &policy.project_name
            };
            verify_owner(policy, &volume, project, remove)?;
            inspected.insert(volume.name.clone(), volume);
        }
        if let Some(name) = remaining.first() {
            return Err(refusal(format!(
                "runtime inspection omitted listed volume `{name}`"
            )));
        }
        Ok(inspected)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct VolumeInspection {
    name: String,
    labels: Option<BTreeMap<String, String>>,
}

impl VolumeInspection {
    fn label(&self, key: &str) -> Option<&str> {
        self.labels.as_ref()?.get(key).map(String::as_str)
    }

    fn managed_by(&self, project: &str) -> bool {
        self.label(MANAGED_LABEL) == Some("true")
            && self.label(PROJECT_LABEL) == Some(project)
            && self.label(VOLUME_NAME_LABEL) == Some(self.name.as_str())
    }
}

fn verify_owner(
    policy: &EffectiveContainerPolicy,
    volume: &VolumeInspection,
    project: &str,
    remove: bool,
) -> Result<(), ContainerExecError> {
    let checkout = &policy.repo_root;
    let known_project =
        volume.label(COMPOSE_PROJECT_LABEL) == Some(project) || volume.managed_by(project);
    let share = !remove
        && known_project
        && policy
            .render
            .as_ref()
            .is_some_and(|render| render.share_runtime_identity);
    let checkout_label = volume
        .labels
        .as_ref()
        .map(|labels| verify_volume_checkout_labels(&volume.name, checkout, labels, share))
        .transpose()
        .map_err(refusal)?
        .unwrap_or(false);
    // Older Compose-created volumes can carry only the exact project label.
    // Accept that legacy evidence for a name in this environment's declaration.
    if checkout_label || known_project {
        return Ok(());
    }
    Err(unverified_owner(volume, checkout))
}

fn unverified_owner(volume: &VolumeInspection, checkout: &Path) -> ContainerExecError {
    refusal(format!(
        "cannot verify ownership of volume `{}` for checkout `{}`. Inspect the volume's labels on the selected runtime or use a separate runtime identity.",
        volume.name, checkout.display()
    ))
}

fn valid_volume_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

fn refusal(error: impl std::fmt::Display) -> ContainerExecError {
    ContainerExecError::Failure {
        command: "verify checkout volume ownership".to_owned(),
        code: None,
        stdout: String::new(),
        stderr: error.to_string(),
    }
}
