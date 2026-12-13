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
use crate::policy::data_from::{
    borrowed_volume_ensure_commands, peer_project_name, workspace_data_volume_create_command,
};
use crate::runtime::scope::{
    verify_volume_checkout_labels, COMPOSE_PROJECT_LABEL, MANAGED_LABEL, PROJECT_LABEL,
    SCOPE_LABEL, VOLUME_NAME_LABEL,
};
use crate::workspace::WorkspaceDataVolume;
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
    let present = runtime.inspect(policy, &targets, remove)?;
    if lock && !remove {
        let mut created = false;
        for (name, proof) in
            workspace_data_volumes(policy).filter(|(name, _)| !present.contains_key(*name))
        {
            if proof.borrowed {
                return Err(refusal(format!(
                    "borrowed volume `{name}` is absent before Compose up"
                )));
            }
            let command = workspace_data_volume_create_command(policy, proof).map_err(refusal)?;
            runtime.capture(&command.args, &command.description)?;
            created = true;
        }
        if created {
            let present = runtime.inspect(policy, &targets, false)?;
            require_workspace_data_volumes(policy, &present)?;
        }
    }
    Ok(gate)
}

fn workspace_data_volumes(
    policy: &EffectiveContainerPolicy,
) -> impl Iterator<Item = (&String, &WorkspaceDataVolume)> {
    policy
        .render
        .iter()
        .flat_map(|render| &render.workspace_data_volumes)
        .filter(|(_, proof)| proof.mounted)
}

fn require_workspace_data_volumes(
    policy: &EffectiveContainerPolicy,
    present: &BTreeMap<String, VolumeInspection>,
) -> Result<(), ContainerExecError> {
    for (name, _) in workspace_data_volumes(policy) {
        if !present.contains_key(name) {
            return Err(refusal(format!("workspace data volume `{name}` is absent")));
        }
    }
    Ok(())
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
    for (name, proof) in workspace_data_volumes(policy) {
        if !(remove && proof.borrowed) && targets.get(name) != Some(&proof.borrowed) {
            return Err(refusal(format!(
                "missing generated workspace data volume `{name}`"
            )));
        }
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
        let runtime = Self::selected(repo_root, policy, deadline)?;
        if let Some((owner, profile)) = policy.data_from.as_ref().zip(
            policy
                .render
                .as_ref()
                .and_then(|render| render.workspace_data_owner_profile.as_ref()),
        ) {
            crate::backend::runtime_endpoint(repo_root, policy).map_err(refusal)?;
            let mut owner_policy = policy.clone();
            owner_policy.name.clone_from(owner);
            owner_policy.profile.clone_from(profile);
            crate::backend::runtime_endpoint(repo_root, &owner_policy).map_err(refusal)?;
            let owning_runtime = Self::selected(repo_root, &owner_policy, deadline)?;
            if (runtime.engine, &runtime.context)
                != (owning_runtime.engine, &owning_runtime.context)
            {
                return Err(refusal(format!(
                    "container `{}` and its data_from owner `{owner}` resolve to different runtime volume stores",
                    policy.name
                )));
            }
        }
        Ok(runtime)
    }

    fn selected(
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
            if targets.contains_key(name) && !names.insert(name.to_owned()) {
                return Err(refusal(format!(
                    "duplicate volume `{name}` in runtime listing"
                )));
            }
            if let Some((catalog_name, _)) =
                workspace_data_volumes(policy).find(|(catalog_name, proof)| {
                    targets.contains_key(*catalog_name)
                        && proof.legacy_compact_name.as_deref() == Some(name)
                })
            {
                return Err(refusal(format!(
                    "legacy workspace volume `{name}` may contain the data for `{catalog_name}`; cannot switch volume identities automatically"
                )));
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
            if let Some(proof) = policy
                .render
                .as_ref()
                .and_then(|render| render.workspace_data_volumes.get(&volume.name))
                .filter(|proof| proof.mounted)
            {
                verify_workspace_data_volume(policy, &volume, proof, self.engine)?;
            } else {
                verify_owner(policy, &volume, project, remove)?;
            }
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
    mountpoint: Option<String>,
    driver: Option<String>,
    #[serde(default, deserialize_with = "deserialize_volume_options")]
    options: VolumeOptions,
}

#[derive(Default, PartialEq, Eq)]
enum VolumeOptions {
    #[default]
    Missing,
    Empty,
    Configured,
}

fn deserialize_volume_options<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<VolumeOptions, D::Error> {
    let value = serde_json::Value::deserialize(input)?;
    Ok(
        if value.is_null() || value.as_object().is_some_and(|options| options.is_empty()) {
            VolumeOptions::Empty
        } else {
            VolumeOptions::Configured
        },
    )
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

fn verify_workspace_data_volume(
    policy: &EffectiveContainerPolicy,
    volume: &VolumeInspection,
    proof: &WorkspaceDataVolume,
    engine: &str,
) -> Result<(), ContainerExecError> {
    let checkout = &policy.repo_root;
    let Some(labels) = &volume.labels else {
        return Err(unverified_owner(volume, checkout));
    };
    let checkout_matches =
        verify_volume_checkout_labels(&volume.name, checkout, labels, false).map_err(refusal)?;
    let scope = crate::policy::hosts::scope_token(checkout, false).map_err(refusal)?;
    let project = proof.owner_project.as_str();
    let compose_project = volume.label(COMPOSE_PROJECT_LABEL);
    let effigy_project = volume.label(PROJECT_LABEL);
    if !checkout_matches
        || volume.label(SCOPE_LABEL) != scope.as_deref()
        || compose_project.is_some_and(|label| label != project)
        || effigy_project.is_some_and(|label| label != project)
        || !(compose_project == Some(project) || volume.managed_by(project))
    {
        return Err(unverified_owner(volume, checkout));
    }
    // Docker reports driver options. Native nerdctl volumes have no configurable
    // driver or options and inspect reports their path inside its volume store.
    let mountpoint = volume.mountpoint.as_deref().map(Path::new);
    let store_path = Path::new(&volume.name).join("_data");
    let ordinary_mount = mountpoint.is_some_and(|path| {
        path.is_absolute()
            && path.ends_with(&store_path)
            && !path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
    });
    let ordinary_volume = match engine {
        "docker-compose" => {
            volume.driver.as_deref() == Some("local")
                && volume.options == VolumeOptions::Empty
                && mountpoint
                    .is_some_and(|path| path.ends_with(Path::new("volumes").join(store_path)))
        }
        "colima-nerdctl" => {
            volume.driver.is_none()
                && volume.options == VolumeOptions::Missing
                && mountpoint
                    .and_then(|path| path.ancestors().nth(3))
                    .is_some_and(|path| path.ends_with("volumes"))
        }
        _ => false,
    };
    if !ordinary_mount || !ordinary_volume {
        return Err(refusal(format!(
            "cannot prove backend source of workspace data volume `{}`: expected an ordinary local volume without driver options",
            volume.name
        )));
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_data_volume_nerdctl_source_requires_native_store_path() {
        let root = tempfile::tempdir().unwrap();
        let policy = crate::policy::model::test_policy(root.path());
        let proof = WorkspaceDataVolume {
            volume: effigy_catalog::volumes::ManagedVolume {
                name: "owner-db-data".into(),
                service: "db".into(),
                persist: true,
                size_bytes: None,
                mount_point: None,
                mount_target: Some("/data".into()),
            },
            owner_project: "owner".into(),
            borrowed: true,
            mounted: true,
            legacy_compact_name: None,
        };
        let mut json = serde_json::json!({
            "Name": "owner-db-data",
            "Mountpoint": "/var/lib/nerdctl/abcd/volumes/default/owner-db-data/_data",
            "Labels": {
                "com.effigy.repo-root": root.path(),
                "com.docker.compose.project": "owner",
            }
        });
        let inspect = |json: &serde_json::Value| {
            let volume = serde_json::from_value(json.clone()).unwrap();
            verify_workspace_data_volume(&policy, &volume, &proof, "colima-nerdctl")
        };
        inspect(&json).unwrap();
        json["Options"] = serde_json::json!({});
        assert!(inspect(&json).is_err(), "ambiguous inspection schema");
        json.as_object_mut().unwrap().remove("Options");
        json["Mountpoint"] = serde_json::json!("/somewhere/owner-db-data/_data");
        assert!(inspect(&json).is_err(), "unexpected volume store");
    }
}
