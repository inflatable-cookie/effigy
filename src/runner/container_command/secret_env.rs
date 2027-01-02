use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use effigy_containers::record_file;
use effigy_containers::EffectiveContainerPolicy;
use effigy_core::shell::shell_quote;
use effigy_env::secret::SecretString;
use effigy_manifest::{
    ManifestSecretKeyConfig, ManifestSecretTarget, ManifestSecretsBackend, TaskManifest,
};

use crate::runner::error::RunnerError;

const SECRETS_REQUIRED_ENV: &str = "EFFIGY_SECRETS_REQUIRED";
use crate::runner::manifest::{load_task_manifest, TASK_MANIFEST_FILE};

#[derive(Debug, Clone)]
pub(in crate::runner) struct ResolvedContainerSecretRuntime {
    pub env: Vec<(String, SecretString)>,
    /// One line per declared container key this run could not deliver: the
    /// key, why it was not delivered, and what to do about it. A bring-up that
    /// delivers nothing this way never writes an empty runtime file silently.
    pub warnings: Vec<String>,
}

impl ResolvedContainerSecretRuntime {
    fn delivered(env: Vec<(String, SecretString)>, warnings: Vec<String>) -> Self {
        Self { env, warnings }
    }

    /// Nothing to deliver. `reason` and `fix` describe one undeliverable key;
    /// every declared container key gets one warning line.
    fn undelivered(keys: &[(&String, &ManifestSecretKeyConfig)], reason: &str, fix: &str) -> Self {
        Self::delivered(
            Vec::new(),
            keys.iter()
                .map(|(name, _)| {
                    format!("container secret `{name}` was not delivered: {reason}; {fix}")
                })
                .collect(),
        )
    }
}

// Written once so every undelivered-key warning names the same remedy the
// user can act on.
const UNLOCK_FIX: &str =
    "run `effigy secrets unlock` at a terminal, or run `effigy dev` interactively";

/// Resolve the secrets a task's environment apply delivers and report any
/// undelivered optional keys. The resolved runtime is
/// returned whole: the activation writes its runtime files once the primary
/// service is verified, so a stack reused from a bring-up that delivered less
/// still receives what this session can resolve (effigy#1036).
pub(in crate::runner) fn resolve_secret_runtime_for_apply(
    repo_root: &Path,
) -> Result<ResolvedContainerSecretRuntime, RunnerError> {
    let runtime = resolve_container_secret_runtime(repo_root, secrets_required())?;
    for warning in &runtime.warnings {
        eprintln!("[warn] {warning}");
    }
    Ok(runtime)
}

pub(super) fn secrets_required() -> bool {
    std::env::var(SECRETS_REQUIRED_ENV)
        .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
}

pub(in crate::runner) fn resolve_container_secret_runtime(
    repo_root: &Path,
    force_unlock: bool,
) -> Result<ResolvedContainerSecretRuntime, RunnerError> {
    let manifest = load_task_manifest(&repo_root.join(TASK_MANIFEST_FILE))?;
    let Some(secrets) = manifest.secrets.as_ref() else {
        return Ok(ResolvedContainerSecretRuntime::delivered(
            Vec::new(),
            Vec::new(),
        ));
    };
    let container_keys = secrets
        .keys
        .iter()
        .filter(|(_, key)| key.targets.contains(&ManifestSecretTarget::Containers))
        .collect::<Vec<_>>();
    if container_keys.is_empty() {
        return Ok(ResolvedContainerSecretRuntime::delivered(
            Vec::new(),
            Vec::new(),
        ));
    }

    let required_names = container_keys
        .iter()
        .filter(|(_, key)| key.required)
        .map(|(name, _)| (*name).clone())
        .collect::<Vec<_>>();
    if !matches!(secrets.backend, Some(ManifestSecretsBackend::EffigyVault)) {
        if required_names.is_empty() {
            return Ok(ResolvedContainerSecretRuntime::undelivered(
                &container_keys,
                "`[secrets].backend` is not `\"effigy-vault\"`",
                "set `backend = \"effigy-vault\"` under `[secrets]` and store values with `effigy secrets set <KEY>`",
            ));
        }
        return Err(RunnerError::task_invocation(
            "required container secrets need `[secrets].backend = \"effigy-vault\"`\nnext: set `backend = \"effigy-vault\"` under `[secrets]` in `effigy.toml`",
        ));
    }

    let vault_path = crate::runner::secret_vault::resolve_shared_effigy_vault_path(
        repo_root,
        secrets,
        "container secret injection",
    )?;
    if !crate::runner::secret_vault::vault_file_exists(&vault_path)? {
        if required_names.is_empty() {
            return Ok(ResolvedContainerSecretRuntime::undelivered(
                &container_keys,
                &format!("the vault is missing at {}", vault_path.display()),
                "run `effigy secrets init` and store values with `effigy secrets set <KEY>`",
            ));
        }
        return Err(RunnerError::task_invocation(format!(
            "required container secrets ({}) are declared, but the vault is missing\nvault: {}\nnext: run `effigy secrets init` and add each key with `effigy secrets set <KEY>`",
            required_names.join(", "),
            vault_path.display()
        )));
    }

    let optional_only = required_names.is_empty() && !force_unlock;
    // Local container bring-ups can use the local-dev key. Otherwise use a
    // held passphrase or, when required, prompt for one.
    let local_dev_active = crate::runner::secret_session::local_dev_secret_access_active();
    let local_key_allowed = !effigy_context::external_task_source_isolation_active()
        && !super::barge_leases::is_ci_environment();
    let local_state = local_key_allowed
        .then(|| crate::runner::secret_vault::read_effigy_vault_for_local_dev_state(&vault_path));
    let payload = if let Some(Ok(crate::runner::secret_vault::LocalDevVaultRead::Unlocked(
        payload,
    ))) = local_state.as_ref()
    {
        Some(payload.clone())
    } else if local_dev_active
        && matches!(
            local_state.as_ref(),
            Some(Ok(crate::runner::secret_vault::LocalDevVaultRead::Legacy))
        )
    {
        let Some(passphrase) = crate::runner::secret_session::read_local_dev_upgrade_passphrase(
            optional_only,
            "Vault passphrase (one-time local-dev setup): ",
            "local-dev container secrets need one passphrase unlock to create the unattended dev key, and secret input requires an interactive TTY\nnext: run `effigy secrets unlock` or `effigy dev` at an interactive terminal, or set `EFFIGY_SECRET_PASSPHRASE` for the invocation",
        )?
        else {
            return Ok(ResolvedContainerSecretRuntime::undelivered(
                &container_keys,
                "local-dev unlock is not configured yet, and this run has no terminal to ask for its passphrase",
                UNLOCK_FIX,
            ));
        };
        let write = crate::runner::secret_vault::begin_vault_write(&vault_path)?;
        let payload = crate::runner::secret_vault::read_effigy_vault_payload(
            &vault_path,
            passphrase.expose(),
        )?;
        crate::runner::secret_vault::write_effigy_vault_payload(
            &write,
            &payload,
            passphrase.expose(),
        )?;
        Some(payload)
    } else if optional_only {
        // Optional keys never block an interactive session on a prompt: what
        // this run already holds is delivered, and anything else is reported
        // instead of waiting on input nobody asked for (effigy#1036).
        match crate::runner::secret_session::held_vault_passphrase(&vault_path)? {
            Some(passphrase) => Some(crate::runner::secret_vault::read_effigy_vault_payload(
                &vault_path,
                passphrase.expose(),
            )?),
            None => None,
        }
    } else {
        match crate::runner::secret_session::read_vault_passphrase(
            &vault_path,
            false,
            "Vault passphrase: ",
            "container secrets require an unlocked vault passphrase and secret input requires an interactive TTY\nnext: run `effigy secrets unlock` at a terminal, run `effigy dev` interactively, or set `EFFIGY_SECRET_PASSPHRASE` for the invocation",
        )? {
            Some(passphrase) => Some(crate::runner::secret_vault::read_effigy_vault_payload(
                &vault_path,
                passphrase.expose(),
            )?),
            None => None,
        }
    };
    let Some(payload) = payload else {
        return Ok(ResolvedContainerSecretRuntime::undelivered(
            &container_keys,
            "the vault is locked and this run has no terminal to ask for its passphrase",
            UNLOCK_FIX,
        ));
    };
    let mut injected = Vec::new();
    let mut warnings = Vec::new();
    let mut missing_required = Vec::new();
    for (name, key) in container_keys {
        match payload.records.get(name.as_str()) {
            Some(record) => injected.push((
                effigy_manifest::secret_env_name(name),
                SecretString::new(record.value.expose().to_owned()),
            )),
            None if key.required => missing_required.push(name.to_owned()),
            None => warnings.push(format!(
                "container secret `{name}` was not delivered: declared in `effigy.toml` but not stored in the vault; run `effigy secrets set {name}`"
            )),
        }
    }
    if !missing_required.is_empty() {
        let next = if let [single] = missing_required.as_slice() {
            format!("run `effigy secrets set {single}`")
        } else {
            format!(
                "run `effigy secrets set <KEY>` for each missing key ({})",
                missing_required.join(", ")
            )
        };
        return Err(RunnerError::task_invocation(format!(
            "required container secret(s) missing from the vault: {}\nnext: {next}",
            missing_required.join(", ")
        )));
    }
    Ok(ResolvedContainerSecretRuntime::delivered(
        injected, warnings,
    ))
}

/// Check the host files that a generated stack stages and mounts. Either file
/// can survive on its own if staging is interrupted or cleanup is incomplete.
pub(in crate::runner) fn check_staged_secret_targets(
    repo_root: &Path,
    name: &str,
    manifest: Option<&TaskManifest>,
) -> Result<(), RunnerError> {
    if Path::new(name)
        .file_name()
        .is_none_or(|file_name| file_name != name)
    {
        return Ok(());
    }
    let legacy = repo_root.join(".effigy/runtime/secrets").join(name);
    let current = effigy_containers::runtime_secret_stage_dir(repo_root, name)?;
    let mut json_keys = BTreeMap::new();
    let mut env_keys = BTreeSet::new();
    for dir in [legacy, current] {
        json_keys.extend(
            read_staged_runtime_file(&dir.join("runtime.json"))
                .and_then(|document| {
                    serde_json::from_str::<BTreeMap<String, String>>(&document).ok()
                })
                .unwrap_or_default(),
        );
        if let Some(env) = read_staged_runtime_file(&dir.join("runtime.env")) {
            if let Some(keys) = staged_runtime_env_keys(&env) {
                env_keys.extend(keys.into_iter().map(str::to_owned));
            }
        }
    }
    if json_keys.is_empty() && env_keys.is_empty() {
        return Ok(());
    }
    let loaded;
    let manifest = match manifest {
        Some(manifest) => manifest,
        None => {
            loaded = load_task_manifest(&repo_root.join(TASK_MANIFEST_FILE))?;
            &loaded
        }
    };
    let Some(secrets) = &manifest.secrets else {
        return Ok(());
    };
    // Runtime files store environment names. If a container declaration still
    // maps to that name, the staged value cannot be attributed to the retargeted key.
    let container_names = secrets
        .keys
        .iter()
        .filter(|(_, key)| key.targets.contains(&ManifestSecretTarget::Containers))
        .map(|(name, _)| effigy_manifest::secret_env_name(name))
        .collect::<BTreeSet<_>>();
    let retargeted = secrets
        .keys
        .iter()
        .filter(|(_, key)| !key.targets.contains(&ManifestSecretTarget::Containers))
        .filter(|(name, _)| {
            let env_name = effigy_manifest::secret_env_name(name);
            !container_names.contains(&env_name)
                && (json_keys.contains_key(&env_name) || env_keys.contains(env_name.as_str()))
        })
        .map(|(name, _)| format!("`{name}`"))
        .collect::<Vec<_>>();
    if retargeted.is_empty() {
        return Ok(());
    }
    Err(RunnerError::StagedContainerSecrets {
        detail: format!(
            "container `{name}` still has staged runtime secrets whose targets exclude `containers`: {}",
            retargeted.join(", "),
        ),
        remediation: format!(
            "Finish sessions using the stack, run `effigy container {name} down` using its original declaration, \
             and confirm the old services are gone. Remove any remaining Effigy `runtime.env` and `runtime.json` \
             from `.effigy/runtime/secrets/{name}/` and persistent delivery locations before retrying."
        ),
    })
}

fn read_staged_runtime_file(path: &Path) -> Option<String> {
    std::fs::symlink_metadata(path)
        .ok()?
        .is_file()
        .then_some(())?;
    std::fs::read_to_string(path).ok()
}

/// Read only the assignment names from the format written by
/// `render_runtime_env_file`. A quoted value can contain newlines and `=`.
fn staged_runtime_env_keys(mut document: &str) -> Option<BTreeSet<&str>> {
    let mut keys = BTreeSet::new();
    while !document.is_empty() {
        let (key, mut value) = document.split_once("='")?;
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return None;
        }
        loop {
            let (_, tail) = value.split_once('\'')?;
            // `shell_quote` emits this sequence for an embedded single quote.
            if let Some(continued) = tail.strip_prefix("\"'\"'") {
                value = continued;
            } else {
                document = tail.strip_prefix('\n')?;
                break;
            }
        }
        keys.insert(key);
    }
    Some(keys)
}

/// Whether this bring-up delivered any values. Empty resolution still clears
/// files from previous applies.
pub(in crate::runner) fn writes_runtime_secret_files(
    runtime: &ResolvedContainerSecretRuntime,
) -> bool {
    !runtime.env.is_empty()
}

/// Reconcile the private bind source while the apply holds the environment gate.
pub(in crate::runner) fn stage_container_secret_runtime(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    runtime: &ResolvedContainerSecretRuntime,
) -> Result<(), RunnerError> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    let dir = effigy_containers::runtime_secret_stage_dir(repo_root, &policy.name)?;
    let legacy = repo_root.join(".effigy/runtime/secrets").join(&policy.name);
    if has_runtime_files(&legacy)? {
        return Err(RunnerError::task_invocation(format!(
            "container `{}` has legacy checkout-staged secrets; run `effigy container {} down` to retire them before starting the new mount",
            policy.name, policy.name
        )));
    }
    if policy.secret_runtime_dir.is_none() && writes_runtime_secret_files(runtime) {
        return Err(RunnerError::task_invocation(format!(
            "container `{}` has secrets but no rendered secret runtime mount",
            policy.name
        )));
    }
    if policy.secret_runtime_dir.is_none() && !has_runtime_files(&dir)? {
        return Ok(());
    }

    effigy_containers::validate_runtime_secret_mount(policy, &dir)?;
    let checkout_dir = dir.parent().expect("runtime secret checkout directory");
    let store = checkout_dir.parent().expect("runtime secret store");
    if store.starts_with(repo_root.canonicalize().map_err(|error| {
        RunnerError::task_invocation(format!("resolve secret runtime checkout: {error}"))
    })?) {
        return Err(RunnerError::task_invocation(
            "Effigy runtime secret storage must be outside the checkout",
        ));
    }
    let home = store.parent().expect("Effigy home");
    let mut existing_directory = false;
    for path in [home, store, checkout_dir, dir.as_path()] {
        existing_directory = match std::fs::DirBuilder::new().mode(0o700).create(path) {
            Ok(()) => false,
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir()) =>
            {
                true
            }
            Err(error) => {
                return Err(RunnerError::task_invocation(format!(
                    "secret runtime path `{}` must be a directory without a symlink: {error}",
                    path.display()
                )))
            }
        };
    }
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
        RunnerError::task_invocation(format!("protect secret runtime directory: {e}"))
    })?;
    // The non-secret project identity lets retirement find this directory even
    // after the environment declaration has been removed.
    record_file::publish_private(&dir.join(".project"), policy.project_name.as_bytes()).map_err(
        |e| RunnerError::task_invocation(format!("publish secret runtime identity: {e}")),
    )?;
    if !writes_runtime_secret_files(runtime) && !has_runtime_files(&dir)? {
        return Ok(());
    }
    for name in ["runtime.env", "runtime.json"] {
        match std::fs::symlink_metadata(dir.join(name)) {
            Ok(meta) if !meta.is_file() => {
                return Err(RunnerError::task_invocation(format!(
                    "secret runtime {name} is not a regular file"
                )))
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => {
                return Err(RunnerError::task_invocation(format!(
                    "inspect secret runtime file: {error}"
                )))
            }
        }
    }
    let env_path = dir.join("runtime.env");
    let json_path = dir.join("runtime.json");
    let env_bytes = render_runtime_env_file(&runtime.env);
    let json_bytes = render_runtime_json_file(&runtime.env);
    // Both files' previous bytes. A file that cannot be read before the stage has
    // no known generation to return to, so the stage stops before writing.
    let previous_env = read_previous(&env_path)?;
    let previous_json = read_previous(&json_path)?;
    let changed = changed_runtime_secret_keys(
        previous_json
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok()),
        runtime,
    );
    // A publish error can come after the rename, when only the directory sync
    // failed, so each file's readback decides. The kernel replaces a file whole:
    // a readable file either holds the new bytes or the previous generation.
    let env_result = record_file::publish_private(&env_path, env_bytes.as_bytes());
    if let Err(error) = &env_result {
        match content(&env_path, env_bytes.as_bytes()) {
            Content::Matches => {}
            // Nothing has changed: the env is the previous generation and the json
            // was not written.
            Content::Differs => {
                return Err(RunnerError::task_invocation(format!(
                    "publish secret runtime env: {error}"
                )))
            }
            // The env may have landed, and the json is not written, so the env goes
            // back to its previous bytes rather than being left as an unknown state.
            Content::Unreadable => {
                let restored = restore_file(&env_path, previous_env.as_deref());
                return Err(RunnerError::task_invocation(format!(
                    "publish secret runtime env: {error}; its state could not be read; {}",
                    restore_outcome("env", restored)
                )));
            }
        }
    }
    let json_result = record_file::publish_private(&json_path, json_bytes.as_bytes());
    if let Err(error) = &json_result {
        match content(&json_path, json_bytes.as_bytes()) {
            Content::Matches => {}
            // The json is still the previous generation, so the env goes back to it.
            Content::Differs => {
                let restored = restore_file(&env_path, previous_env.as_deref());
                return Err(RunnerError::task_invocation(format!(
                    "publish secret runtime json: {error}; {}",
                    restore_outcome("env", restored)
                )));
            }
            // Neither generation can be claimed for the json, and the env may already
            // be new. Both files go back to their previous bytes; each restore is a
            // whole-file replace, so it lands the old bytes or reports that it did not.
            Content::Unreadable => {
                let env_restored = restore_file(&env_path, previous_env.as_deref());
                let json_restored = restore_file(&json_path, previous_json.as_deref());
                return Err(RunnerError::task_invocation(format!(
                    "publish secret runtime json: {error}; its state could not be read; {}; {}",
                    restore_outcome("env", env_restored),
                    restore_outcome("json", json_restored)
                )));
            }
        }
    }
    // Both files now hold the new generation. A reported error only means the
    // rename may not be durable, so it still fails the stage; the pair stays whole.
    if let Err(error) = env_result {
        return Err(RunnerError::task_invocation(format!(
            "publish secret runtime env: {error}"
        )));
    }
    if let Err(error) = json_result {
        return Err(RunnerError::task_invocation(format!(
            "publish secret runtime json: {error}"
        )));
    }
    if let Some(runtime_dir) = policy
        .secret_runtime_dir
        .as_deref()
        .filter(|_| existing_directory)
    {
        for warning in runtime_secret_refresh_warnings(policy, runtime_dir, &changed) {
            eprintln!("[warn] {warning}");
        }
    }
    Ok(())
}

/// What a file holds against the bytes a publish or restore expected.
enum Content {
    Matches,
    /// Readable and different. The kernel replaces a file whole, so this is the
    /// previous generation.
    Differs,
    /// Not readable, so neither generation can be claimed.
    Unreadable,
}

fn content(path: &Path, expected: &[u8]) -> Content {
    match std::fs::read(path) {
        Ok(now) if now == expected => Content::Matches,
        Ok(_) => Content::Differs,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Content::Differs,
        Err(_) => Content::Unreadable,
    }
}

/// A file's bytes before the stage, or `None` when it was absent. A file that
/// cannot be read has no generation to return to, so the stage refuses to start.
fn read_previous(path: &Path) -> Result<Option<Vec<u8>>, RunnerError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(RunnerError::task_invocation(format!(
            "backup secret runtime file: {error}"
        ))),
    }
}

/// Put a file back to its previous bytes, or remove it when there were none. A
/// restore that reported an error still counts when the file already holds the
/// restored state; an unreadable file counts as neither.
fn restore_file(path: &Path, previous: Option<&[u8]>) -> Result<(), String> {
    let result = match previous {
        Some(bytes) => record_file::publish_private(path, bytes),
        None => record_file::remove(path),
    };
    let Err(error) = result else {
        return Ok(());
    };
    let now = match previous {
        Some(bytes) => content(path, bytes),
        None => match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Content::Matches,
            Ok(_) => Content::Differs,
            Err(_) => Content::Unreadable,
        },
    };
    match now {
        Content::Matches => Ok(()),
        Content::Differs => Err(error.to_string()),
        Content::Unreadable => Err(format!(
            "{error}; its state could not be read, so the file may hold the new generation"
        )),
    }
}

/// One restore's outcome, phrased for the stage's error.
fn restore_outcome(label: &str, restored: Result<(), String>) -> String {
    match restored {
        Ok(()) => format!("the previous runtime.{label} was restored"),
        Err(detail) => format!("restore {label}: {detail}"),
    }
}

fn has_runtime_files(dir: &Path) -> Result<bool, RunnerError> {
    for name in ["runtime.env", "runtime.json"] {
        match std::fs::symlink_metadata(dir.join(name)) {
            Ok(_) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(RunnerError::task_invocation(format!(
                    "inspect secret runtime file: {error}"
                )))
            }
        }
    }
    Ok(false)
}

pub(in crate::runner) fn cleanup_container_secret_runtime(
    repo_root: &Path,
    name: &str,
) -> Result<(), RunnerError> {
    let dir = effigy_containers::runtime_secret_stage_dir(repo_root, name)?;
    for path in [dir, repo_root.join(".effigy/runtime/secrets").join(name)] {
        match std::fs::remove_dir_all(path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(RunnerError::task_invocation(format!(
                    "remove secret runtime files: {error}"
                )))
            }
        }
    }
    Ok(())
}

/// The declared keys whose value differs from the runtime file this delivery
/// replaces. A key the service already reads is not reported, and a service
/// that holds no file at all is told about every delivered key.
pub(in crate::runner) fn changed_runtime_secret_keys(
    held: Option<&str>,
    runtime: &ResolvedContainerSecretRuntime,
) -> Vec<String> {
    if runtime.env.is_empty() {
        return Vec::new();
    }
    let held_document: serde_json::Map<String, serde_json::Value> = held
        .and_then(|document| serde_json::from_str(document).ok())
        .unwrap_or_default();
    runtime
        .env
        .iter()
        .filter(|(key, value)| {
            held_document
                .get(key)
                .and_then(serde_json::Value::as_str)
                .is_none_or(|held| held != value.expose())
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// The one line a changed delivery prints, in that apply only.
///
/// The delivery cannot know whether a consumer reads these files per request or
/// once at startup, so it states both facts. It prescribes nothing: runtime
/// files may change while services are running. It names keys, never values
/// (effigy#1036).
pub(in crate::runner) fn runtime_secret_refresh_warnings(
    policy: &EffectiveContainerPolicy,
    runtime_dir: &str,
    changed: &[String],
) -> Vec<String> {
    if changed.is_empty() {
        return Vec::new();
    }
    vec![format!(
        "container secret(s) {} were written to {runtime_dir}/runtime.json after `{service}` started; services that read this file per request see them now; a service that reads it only at startup needs its process restarted to see them",
        changed.join(", "),
        service = policy.primary_service,
    )]
}

pub(in crate::runner) fn container_secret_runtime_env_path(
    policy: &EffectiveContainerPolicy,
) -> Option<String> {
    if !policy.source_secret_runtime_for_deferrals {
        return None;
    }
    policy
        .secret_runtime_dir
        .as_ref()
        .map(|dir| format!("{dir}/runtime.env"))
}

fn render_runtime_env_file(entries: &[(String, SecretString)]) -> String {
    let mut rendered = String::new();
    for (key, value) in entries {
        rendered.push_str(key);
        rendered.push('=');
        rendered.push_str(&shell_quote(value.expose()));
        rendered.push('\n');
    }
    rendered
}

fn render_runtime_json_file(entries: &[(String, SecretString)]) -> String {
    let mut payload = serde_json::Map::new();
    for (key, value) in entries {
        payload.insert(
            key.clone(),
            serde_json::Value::String(value.expose().to_owned()),
        );
    }
    serde_json::to_string_pretty(&payload).expect("serialize container secret runtime json")
}

#[cfg(test)]
mod tests {
    use super::{
        changed_runtime_secret_keys, container_secret_runtime_env_path, render_runtime_env_file,
        render_runtime_json_file, resolve_container_secret_runtime,
        runtime_secret_refresh_warnings, writes_runtime_secret_files,
        ResolvedContainerSecretRuntime,
    };
    use effigy_containers::{EffectiveComposeSource, EffectiveContainerPolicy};
    use effigy_env::secret::SecretString;
    use effigy_secrets::{SecretValue, VaultPlaintextPayload, VaultSecretRecord};
    use std::fs;
    use std::path::Path;

    #[test]
    fn generated_runtime_files_are_private_refreshed_and_removed() {
        let home = tempfile::tempdir().expect("private Effigy home");
        effigy_containers::with_test_effigy_home(home.path(), || {
            use std::os::unix::fs::PermissionsExt;
            let root_dir = temp_repo("staged-runtime");
            let root = root_dir.path();
            let policy = test_runtime_files_policy();
            let runtime = |value: &str| ResolvedContainerSecretRuntime {
                env: vec![("TOKEN".to_owned(), SecretString::new(value.to_owned()))],
                warnings: Vec::new(),
            };
            super::stage_container_secret_runtime(root, &policy, &runtime("first")).expect("stage");
            let dir = effigy_containers::runtime_secret_stage_dir(root, "web").unwrap();
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            for name in ["runtime.env", "runtime.json"] {
                assert_eq!(
                    fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                assert!(fs::read_to_string(dir.join(name))
                    .unwrap()
                    .contains("first"));
            }
            super::stage_container_secret_runtime(root, &policy, &runtime("second"))
                .expect("refresh");
            assert!(fs::read_to_string(dir.join("runtime.json"))
                .unwrap()
                .contains("second"));
            fs::remove_file(dir.join("runtime.json")).expect("remove json");
            fs::create_dir(dir.join("runtime.json")).expect("block json replacement");
            super::stage_container_secret_runtime(root, &policy, &runtime("third"))
                .expect_err("a blocked destination refuses the refresh");
            assert!(fs::read_to_string(dir.join("runtime.env"))
                .unwrap()
                .contains("second"));
            assert!(dir.exists());
            super::cleanup_container_secret_runtime(root, "web").expect("cleanup is idempotent");
            assert!(!dir.exists());
        });
    }

    /// Fails the nth crossing of each named kernel fault point, once per stage.
    #[cfg(feature = "fault-injection")]
    fn failing_at(
        rules: Vec<(&'static str, usize)>,
    ) -> impl FnMut(&'static str) -> std::io::Result<()> {
        let mut seen = std::collections::HashMap::<&'static str, usize>::new();
        move |name| {
            let count = seen.entry(name).or_default();
            *count += 1;
            if rules
                .iter()
                .any(|(point, nth)| *point == name && *nth == *count)
            {
                return Err(std::io::Error::other(format!("injected {name}")));
            }
            Ok(())
        }
    }

    /// The stage publishes `.project`, then `runtime.env`, then `runtime.json`,
    /// so the nth `ReplaceDirFsync` or `ReplaceRename` is a known file. A
    /// failure after the rename leaves the new bytes visible, and the pair must
    /// still be one generation; a failure before the json lands must put the env
    /// file back to the previous generation.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn a_failed_runtime_pair_publish_leaves_one_generation_on_disk() {
        let home = tempfile::tempdir().expect("private Effigy home");
        effigy_containers::with_test_effigy_home(home.path(), || {
            let root_dir = temp_repo("staged-runtime-pair");
            let root = root_dir.path();
            let policy = test_runtime_files_policy();
            let runtime = |value: &str| ResolvedContainerSecretRuntime {
                env: vec![("TOKEN".to_owned(), SecretString::new(value.to_owned()))],
                warnings: Vec::new(),
            };
            let dir = effigy_containers::runtime_secret_stage_dir(root, "web").unwrap();
            let read = |name: &str| fs::read_to_string(dir.join(name)).expect("runtime file");
            super::stage_container_secret_runtime(root, &policy, &runtime("first")).expect("first");

            // Env lands but its directory sync fails: the env is the new generation,
            // json then lands too, so the pair is whole and the stage reports the error.
            let failed = fs_fault_injection(failing_at(vec![("ReplaceDirFsync", 2)]), || {
                super::stage_container_secret_runtime(root, &policy, &runtime("second"))
            });
            let error = failed.expect_err("a reported env publish error fails the stage");
            assert!(
                error.to_string().contains("publish secret runtime env"),
                "{error}"
            );
            assert!(read("runtime.env").contains("second"));
            assert!(read("runtime.json").contains("second"));

            // Json lands but its directory sync fails: both are the new generation.
            let failed = fs_fault_injection(failing_at(vec![("ReplaceDirFsync", 3)]), || {
                super::stage_container_secret_runtime(root, &policy, &runtime("third"))
            });
            let error = failed.expect_err("a reported json publish error fails the stage");
            assert!(
                error.to_string().contains("publish secret runtime json"),
                "{error}"
            );
            assert!(read("runtime.env").contains("third"));
            assert!(read("runtime.json").contains("third"));

            // Json is refused before its rename: the env goes back to the previous
            // generation, so no file mixes the two.
            let failed = fs_fault_injection(failing_at(vec![("ReplaceRename", 3)]), || {
                super::stage_container_secret_runtime(root, &policy, &runtime("fourth"))
            });
            let error = failed.expect_err("a refused json publish fails the stage");
            assert!(
                error.to_string().contains("publish secret runtime json"),
                "{error}"
            );
            assert!(read("runtime.env").contains("third"));
            assert!(read("runtime.json").contains("third"));

            // Env lands and its sync fails, then json is refused: the env still goes back.
            let failed = fs_fault_injection(
                failing_at(vec![("ReplaceDirFsync", 2), ("ReplaceRename", 3)]),
                || super::stage_container_secret_runtime(root, &policy, &runtime("fifth")),
            );
            failed.expect_err("a refused json publish fails the stage");
            assert!(read("runtime.env").contains("third"));
            assert!(read("runtime.json").contains("third"));

            // No previous env: a refused json removes the env it published.
            let fresh_dir_owner = temp_repo("staged-runtime-pair-fresh");
            let fresh = fresh_dir_owner.path();
            let fresh_dir = effigy_containers::runtime_secret_stage_dir(fresh, "web").unwrap();
            let failed = fs_fault_injection(failing_at(vec![("ReplaceRename", 3)]), || {
                super::stage_container_secret_runtime(fresh, &policy, &runtime("first"))
            });
            failed.expect_err("a refused json publish fails the stage");
            assert!(!fresh_dir.join("runtime.env").exists());
        });
    }

    /// A pair whose state cannot be read back is never left mixed. When the json's
    /// readback is unreadable, the env may be new and the json's state is unknown,
    /// so both files go back to their previous bytes. When the env's readback is
    /// unreadable before the json is written, the env goes back. Each hook revokes
    /// read access at the crossing where a file has landed and its sync fails.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn a_runtime_pair_whose_state_cannot_be_read_back_is_restored() {
        let home = tempfile::tempdir().expect("private Effigy home");
        effigy_containers::with_test_effigy_home(home.path(), || {
            use std::os::unix::fs::PermissionsExt;
            let root_dir = temp_repo("staged-runtime-unreadable");
            let root = root_dir.path();
            let policy = test_runtime_files_policy();
            let runtime = |value: &str| ResolvedContainerSecretRuntime {
                env: vec![("TOKEN".to_owned(), SecretString::new(value.to_owned()))],
                warnings: Vec::new(),
            };
            let dir = effigy_containers::runtime_secret_stage_dir(root, "web").unwrap();
            let env = dir.join("runtime.env");
            let json = dir.join("runtime.json");
            let read = |path: &Path| fs::read_to_string(path).expect("runtime file");
            super::stage_container_secret_runtime(root, &policy, &runtime("first")).expect("first");

            // The json lands and its sync fails; its readback is unreadable. The env is
            // new, so the stage restores both files to the first generation.
            let json_to_lock = json.clone();
            let mut syncs = 0usize;
            let hook = move |name: &'static str| -> std::io::Result<()> {
                if name == "ReplaceDirFsync" {
                    syncs += 1;
                    if syncs == 3 {
                        std::fs::set_permissions(
                            &json_to_lock,
                            std::fs::Permissions::from_mode(0o000),
                        )?;
                        return Err(std::io::Error::other("injected json directory sync"));
                    }
                }
                Ok(())
            };
            let failed = effigy_kernel::fault_injection::with_hook(hook, || {
                super::stage_container_secret_runtime(root, &policy, &runtime("second"))
            });
            fs::set_permissions(&json, fs::Permissions::from_mode(0o600)).expect("readable again");
            let error = failed.expect_err("an unverifiable json fails the stage");
            assert!(error.to_string().contains("could not be read"), "{error}");
            assert!(
                error
                    .to_string()
                    .contains("the previous runtime.env was restored"),
                "{error}"
            );
            assert!(
                error
                    .to_string()
                    .contains("the previous runtime.json was restored"),
                "{error}"
            );
            assert!(
                read(&env).contains("first"),
                "the env is the first generation"
            );
            assert!(
                read(&json).contains("first"),
                "the json is the first generation"
            );

            // The env lands and its sync fails; its readback is unreadable. The json was
            // not written, so the env goes back and the pair stays the first generation.
            let env_to_lock = env.clone();
            let mut syncs = 0usize;
            let hook = move |name: &'static str| -> std::io::Result<()> {
                if name == "ReplaceDirFsync" {
                    syncs += 1;
                    if syncs == 2 {
                        std::fs::set_permissions(
                            &env_to_lock,
                            std::fs::Permissions::from_mode(0o000),
                        )?;
                        return Err(std::io::Error::other("injected env directory sync"));
                    }
                }
                Ok(())
            };
            let failed = effigy_kernel::fault_injection::with_hook(hook, || {
                super::stage_container_secret_runtime(root, &policy, &runtime("third"))
            });
            fs::set_permissions(&env, fs::Permissions::from_mode(0o600)).expect("readable again");
            let error = failed.expect_err("an unverifiable env fails the stage");
            assert!(error.to_string().contains("could not be read"), "{error}");
            assert!(
                error
                    .to_string()
                    .contains("the previous runtime.env was restored"),
                "{error}"
            );
            assert!(
                read(&env).contains("first"),
                "the env went back to its previous bytes"
            );
            assert!(read(&json).contains("first"), "the json was never written");
        });
    }

    #[cfg(feature = "fault-injection")]
    fn fs_fault_injection<T>(
        hook: impl FnMut(&'static str) -> std::io::Result<()> + 'static,
        run: impl FnOnce() -> T,
    ) -> T {
        effigy_kernel::fault_injection::with_hook(hook, run)
    }

    #[test]
    fn container_secret_env_resolves_declared_container_target_values() {
        let root_dir = temp_repo("container-secret-env");
        let root = root_dir.path();
        fs::write(
            root.join("effigy.toml"),
            r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.database_url]
required = true
targets = ["containers"]

[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.services.app]
catalog = "php-fpm"
"#,
        )
        .expect("write manifest");
        write_test_vault(
            root,
            "vault-passphrase",
            &[("database_url", "postgres://secret-value")],
        );
        let _env = ScopedEnvVar::set("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase");

        let runtime = resolve_container_secret_runtime(root, false).expect("resolve secrets");

        assert_eq!(runtime.env.len(), 1);
        assert_eq!(runtime.env[0].0, "DATABASE_URL");
        assert_eq!(runtime.env[0].1.expose(), "postgres://secret-value");
        assert!(runtime.warnings.is_empty());
        assert!(writes_runtime_secret_files(&runtime));
    }

    #[test]
    fn container_secret_env_blocks_missing_required_before_startup() {
        let root_dir = temp_repo("container-secret-missing");
        let root = root_dir.path();
        fs::write(
            root.join("effigy.toml"),
            r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.database_url]
required = true
targets = ["containers"]

[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.services.app]
catalog = "php-fpm"
"#,
        )
        .expect("write manifest");
        write_test_vault(root, "vault-passphrase", &[]);
        let _env = ScopedEnvVar::set("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase");

        let error = resolve_container_secret_runtime(root, false).expect_err("missing should fail");

        assert!(error
            .to_string()
            .contains("required container secret(s) missing from the vault"));
    }

    #[test]
    fn container_secret_env_forced_unlock_loads_optional_container_values() {
        for present in [false, true] {
            let root_dir = temp_repo("container-secret-force-required");
            let root = root_dir.path();
            fs::write(
                root.join("effigy.toml"),
                r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.api_token]
required = false
targets = ["containers"]

[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.services.app]
catalog = "php-fpm"
"#,
            )
            .expect("write manifest");
            write_test_vault(
                root,
                "vault-passphrase",
                if present {
                    &[("api_token", "tok_secret")]
                } else {
                    &[]
                },
            );
            let _env = ScopedEnvVar::set("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase");

            let runtime = resolve_container_secret_runtime(root, true).expect("resolve secrets");

            assert_eq!(
                runtime
                    .env
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.expose()))
                    .collect::<Vec<_>>(),
                if present {
                    vec![("API_TOKEN", "tok_secret")]
                } else {
                    vec![]
                }
            );
            assert_eq!(writes_runtime_secret_files(&runtime), present);
            assert_eq!(runtime.warnings.is_empty(), present);
        }
    }

    /// An optional-only project must still receive its values: the vault a dev
    /// session opened with the local-dev key is enough, with no passphrase in
    /// sight.
    #[test]
    fn container_secret_runtime_dev_key_session_delivers_optional_values() {
        let root_dir = temp_repo("container-secret-dev-key");
        let root = root_dir.path();
        write_optional_only_container_manifest(root);
        write_dev_key_vault(
            root,
            &[
                ("openai_api_key", "sk-dev-value"),
                ("recaptcha_secret", "rc-dev-value"),
                ("mailchimp_api_key", "mc-dev-value"),
            ],
        );
        let _ci = ScopedEnvVar::remove("CI");
        let _isolated =
            ScopedEnvVar::remove(effigy_context::EXTERNAL_TASK_SOURCE_ISOLATION_ENV_NAME);
        let _test_passphrase = ScopedEnvVar::remove("EFFIGY_TEST_SECRETS_PASSPHRASE");
        let _internal_passphrase = ScopedEnvVar::remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE");
        crate::runner::secret_session::forget_session_passphrase_for_tests();
        let _local_dev = crate::runner::secret_session::activate_local_dev_secret_access(true);

        let runtime = resolve_container_secret_runtime(root, false)
            .expect("a dev-key session resolves the optional container values");

        assert!(
            runtime.warnings.is_empty(),
            "unexpected warnings: {}",
            runtime.warnings.join(" | ")
        );
        assert_eq!(
            runtime
                .env
                .iter()
                .map(|(key, value)| (key.as_str(), value.expose()))
                .collect::<std::collections::BTreeMap<_, _>>(),
            std::collections::BTreeMap::from([
                ("OPENAI_API_KEY", "sk-dev-value"),
                ("RECAPTCHA_SECRET", "rc-dev-value"),
                ("MAILCHIMP_API_KEY", "mc-dev-value"),
            ])
        );
        assert!(
            writes_runtime_secret_files(&runtime),
            "a delivered runtime must be written"
        );
    }

    #[test]
    fn container_secret_runtime_keeps_a_locked_vault_locked_in_a_dev_session() {
        let root_dir = temp_repo("container-secret-locked-dev");
        let root = root_dir.path();
        write_optional_only_container_manifest(root);
        write_dev_key_vault(
            root,
            &[
                ("openai_api_key", "fixture-dev-value"),
                ("recaptcha_secret", "fixture-rc-value"),
                ("mailchimp_api_key", "fixture-mc-value"),
            ],
        );
        let vault_path = root.join(".effigy/secrets/local.vault");
        let key_path = effigy_secrets::local_dev_unlock_key_path(&vault_path);
        fs::remove_file(&key_path).expect("lock vault by removing key");

        let _ci = ScopedEnvVar::remove("CI");
        let _isolated =
            ScopedEnvVar::remove(effigy_context::EXTERNAL_TASK_SOURCE_ISOLATION_ENV_NAME);
        let _test_passphrase = ScopedEnvVar::remove("EFFIGY_TEST_SECRETS_PASSPHRASE");
        let _internal_passphrase = ScopedEnvVar::remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE");
        let _public_passphrase = ScopedEnvVar::remove("EFFIGY_SECRET_PASSPHRASE");
        crate::runner::secret_session::forget_session_passphrase_for_tests();
        let _local_dev = crate::runner::secret_session::activate_local_dev_secret_access(true);

        let locked = resolve_container_secret_runtime(root, false)
            .expect("optional keys warn instead of failing when locked");
        assert!(locked.env.is_empty());
        assert!(!key_path.exists(), "must not recreate key when locked");
        assert!(
            locked
                .warnings
                .iter()
                .all(|warning| warning.contains("locked")),
            "warnings: {:?}",
            locked.warnings
        );

        let _public_passphrase = ScopedEnvVar::set("EFFIGY_SECRET_PASSPHRASE", "vault-passphrase");
        crate::runner::secret_session::forget_session_passphrase_for_tests();
        let delivered = resolve_container_secret_runtime(root, false)
            .expect("session passphrase delivers optional container secrets");
        assert!(delivered.warnings.is_empty(), "{:?}", delivered.warnings);
        assert_eq!(delivered.env.len(), 3);
        assert!(delivered
            .env
            .iter()
            .any(|(key, value)| key == "OPENAI_API_KEY" && value.expose() == "fixture-dev-value"));
        assert!(
            !key_path.exists(),
            "delivering with a session passphrase must not recreate the key"
        );
        crate::runner::secret_session::forget_session_passphrase_for_tests();
    }

    /// A declared key that cannot be delivered says which key and why, names
    /// the fix, and never reaches the runtime files as an empty value.
    #[test]
    fn container_secret_runtime_warns_for_each_undelivered_optional_key() {
        let home = tempfile::tempdir().expect("private Effigy home");
        effigy_containers::with_test_effigy_home(home.path(), || {
            let root_dir = temp_repo("container-secret-undeliverable");
            let root = root_dir.path();
            write_optional_only_container_manifest(root);
            write_test_vault(root, "vault-passphrase", &[]);
            let _test_passphrase = ScopedEnvVar::remove("EFFIGY_TEST_SECRETS_PASSPHRASE");
            let _internal_passphrase = ScopedEnvVar::remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE");
            crate::runner::secret_session::forget_session_passphrase_for_tests();

            let runtime = resolve_container_secret_runtime(root, false)
                .expect("optional keys must not fail the bring-up");

            assert!(runtime.env.is_empty());
            super::stage_container_secret_runtime(root, &test_runtime_files_policy(), &runtime)
                .expect("stage locked delivery");
            let dir = effigy_containers::runtime_secret_stage_dir(root, "web").unwrap();
            assert!(!dir.join("runtime.env").exists());
            assert!(!dir.join("runtime.json").exists());
            assert!(
                !writes_runtime_secret_files(&runtime),
                "an undelivered runtime must not be written empty"
            );
            assert_eq!(
                runtime.warnings.len(),
                3,
                "{}",
                runtime.warnings.join(" | ")
            );
            for name in ["openai_api_key", "recaptcha_secret", "mailchimp_api_key"] {
                let warning = runtime
                    .warnings
                    .iter()
                    .find(|warning| warning.contains(name))
                    .unwrap_or_else(|| {
                        panic!(
                            "no warning names `{name}`: {}",
                            runtime.warnings.join(" | ")
                        )
                    });
                assert!(warning.contains("was not delivered"), "{warning}");
                assert!(warning.contains("locked"), "{warning}");
                assert!(warning.contains("effigy secrets unlock"), "{warning}");
            }
        });
    }

    #[test]
    fn container_secret_runtime_direct_command_uses_local_key() {
        let root_dir = temp_repo("container-secret-local-dev-scope");
        let root = root_dir.path();
        write_optional_only_container_manifest(root);
        write_dev_key_vault(root, &[("openai_api_key", "sk-dev-value")]);
        let _ci = ScopedEnvVar::remove("CI");
        let _isolated =
            ScopedEnvVar::remove(effigy_context::EXTERNAL_TASK_SOURCE_ISOLATION_ENV_NAME);
        let _test_passphrase = ScopedEnvVar::remove("EFFIGY_TEST_SECRETS_PASSPHRASE");
        let _public_passphrase = ScopedEnvVar::remove("EFFIGY_SECRET_PASSPHRASE");
        let _internal_passphrase = ScopedEnvVar::remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE");
        crate::runner::secret_session::forget_session_passphrase_for_tests();
        let runtime = resolve_container_secret_runtime(root, false)
            .expect("direct command resolves local key");
        assert_eq!(runtime.env.len(), 1);
        assert_eq!(runtime.env[0].1.expose(), "sk-dev-value");
    }

    #[test]
    fn container_secret_runtime_does_not_use_local_key_in_ci_or_isolation() {
        for variable in [
            "CI",
            effigy_context::EXTERNAL_TASK_SOURCE_ISOLATION_ENV_NAME,
        ] {
            let root_dir = temp_repo("container-secret-restricted");
            let root = root_dir.path();
            write_optional_only_container_manifest(root);
            write_dev_key_vault(root, &[("openai_api_key", "sk-dev-value")]);
            let _test_passphrase = ScopedEnvVar::remove("EFFIGY_TEST_SECRETS_PASSPHRASE");
            let _public_passphrase = ScopedEnvVar::remove("EFFIGY_SECRET_PASSPHRASE");
            let _internal_passphrase = ScopedEnvVar::remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE");
            let _ci = ScopedEnvVar::remove("CI");
            let _isolated =
                ScopedEnvVar::remove(effigy_context::EXTERNAL_TASK_SOURCE_ISOLATION_ENV_NAME);
            let _restricted = ScopedEnvVar::set(variable, "1");
            crate::runner::secret_session::forget_session_passphrase_for_tests();
            let runtime = resolve_container_secret_runtime(root, false)
                .expect("optional secrets do not block");
            assert!(
                runtime.env.is_empty(),
                "{variable} must not use the local key"
            );
            assert!(!runtime.warnings.is_empty());
        }
    }

    #[test]
    fn container_secret_runtime_warns_for_a_declared_key_the_vault_does_not_store() {
        let root_dir = temp_repo("container-secret-unstored");
        let root = root_dir.path();
        write_optional_only_container_manifest(root);
        write_test_vault(root, "vault-passphrase", &[("unrelated", "hidden")]);
        let _env = ScopedEnvVar::set("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase");

        let runtime = resolve_container_secret_runtime(root, false)
            .expect("optional keys must not fail the bring-up");

        assert!(runtime.env.is_empty());
        assert!(!writes_runtime_secret_files(&runtime));
        assert_eq!(
            runtime.warnings.len(),
            3,
            "{}",
            runtime.warnings.join(" | ")
        );
        for key in ["openai_api_key", "recaptcha_secret", "mailchimp_api_key"] {
            assert!(runtime.warnings.iter().any(|warning| warning.contains(key)
                && warning.contains("not stored in the vault")
                && warning.contains(&format!("effigy secrets set {key}"))));
        }
    }

    #[test]
    fn container_secret_runtime_env_path_is_opt_in() {
        let mut policy = test_runtime_files_policy();

        assert_eq!(
            container_secret_runtime_env_path(&policy).as_deref(),
            Some("/run/effigy/secrets/runtime.env")
        );
        policy.source_secret_runtime_for_deferrals = false;
        assert_eq!(container_secret_runtime_env_path(&policy), None);
        policy.source_secret_runtime_for_deferrals = true;
        policy.secret_runtime_dir = None;
        assert_eq!(container_secret_runtime_env_path(&policy), None);
    }

    #[test]
    fn container_secret_runtime_env_file_uses_shell_quoted_assignments() {
        let rendered = render_runtime_env_file(&[(
            "API_TOKEN".to_owned(),
            SecretString::new("tok'en value".to_owned()),
        )]);

        assert_eq!(rendered, "API_TOKEN='tok'\"'\"'en value'\n");
    }

    #[test]
    fn container_secret_runtime_json_file_serializes_key_value_map() {
        let rendered = render_runtime_json_file(&[(
            "API_TOKEN".to_owned(),
            SecretString::new("tok'en\\value".to_owned()),
        )]);

        assert!(rendered.contains("\"API_TOKEN\": \"tok'en\\\\value\""));
    }

    /// A delivery reports the keys it changed under the running service, in
    /// that apply only, and no line carries a value (effigy#1036).
    #[test]
    fn a_runtime_file_delivery_reports_only_the_keys_it_changes() {
        let policy = test_runtime_files_policy();
        let runtime = ResolvedContainerSecretRuntime {
            env: vec![
                (
                    "OPENAI_API_KEY".to_owned(),
                    SecretString::new("sk-new-value".to_owned()),
                ),
                (
                    "UNCHANGED_KEY".to_owned(),
                    SecretString::new("kept-value".to_owned()),
                ),
            ],
            warnings: Vec::new(),
        };

        // The service holds the same unchanged value and a stale openai key.
        let held = r#"{"OPENAI_API_KEY":"sk-old-value","UNCHANGED_KEY":"kept-value"}"#;
        let changed = changed_runtime_secret_keys(Some(held), &runtime);
        assert_eq!(changed, vec!["OPENAI_API_KEY".to_owned()]);

        let warnings = runtime_secret_refresh_warnings(&policy, "/run/effigy/secrets", &changed);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let line = &warnings[0];
        assert!(line.contains("OPENAI_API_KEY"), "{line}");
        assert!(!line.contains("sk-new-value"), "{line}");
        assert!(!line.contains("sk-old-value"), "{line}");
        assert!(
            !line.contains("UNCHANGED_KEY"),
            "a value the service already reads is not reported: {line}"
        );
        assert!(
            line.contains("were written to /run/effigy/secrets/runtime.json after `app` started"),
            "{line}"
        );
        assert!(
            line.contains("services that read this file per request see them now"),
            "{line}"
        );
        assert!(
            line.contains(
                "a service that reads it only at startup needs its process restarted to see them"
            ),
            "{line}"
        );
        assert!(
            !line.contains("stays until"),
            "the warning is one apply's report, not a persisted record: {line}"
        );
        // Facts only: the delivery prescribes no remedy, because runtime files
        // are written after services start on every path and a container
        // restart may clear a tmpfs runtime directory (planner ruling
        // 9b1019a7).
        for prescribed in [
            "stop the stack",
            "effigy dev` again",
            "effigy container",
            "restart the container",
        ] {
            assert!(
                !line.contains(prescribed),
                "the warning prescribes nothing ({prescribed}): {line}"
            );
        }

        // An apply that writes what the service already holds says nothing.
        let matching = r#"{"OPENAI_API_KEY":"sk-new-value","UNCHANGED_KEY":"kept-value"}"#;
        assert!(
            changed_runtime_secret_keys(Some(matching), &runtime).is_empty(),
            "an identical re-apply is silent"
        );

        // A service holding no file at all is told about every delivered key.
        assert_eq!(
            changed_runtime_secret_keys(None, &runtime),
            vec!["OPENAI_API_KEY".to_owned(), "UNCHANGED_KEY".to_owned()]
        );

        // An empty delivery has nothing to say.
        let empty = ResolvedContainerSecretRuntime {
            env: Vec::new(),
            warnings: Vec::new(),
        };
        assert!(changed_runtime_secret_keys(None, &empty).is_empty());
        assert!(runtime_secret_refresh_warnings(&policy, "/run/effigy/secrets", &[]).is_empty());
    }

    /// A `dev` session that borrows a stack a direct `container up` started
    /// writes the keys it resolved into the running service's runtime files and
    /// reports the change once; the next apply of the same values is silent and
    /// nothing is carried between applies (effigy#1036, planner ruling
    /// 9b1019a7).
    fn temp_repo(name: &str) -> tempfile::TempDir {
        crate::runner::container_command::test_support::temp_repo("container-secret-env", name)
    }

    struct ScopedEnvVar {
        key: String,
        previous: Option<String>,
        _lock: crate::contract_test_support::ReentrantTestLockGuard,
    }

    impl ScopedEnvVar {
        fn set(key: &str, value: &str) -> Self {
            let lock = crate::contract_test_support::lock_test();
            let previous = std::env::var(key).ok();
            unsafe {
                std::env::set_var(key, value);
            }
            Self {
                key: key.to_owned(),
                previous,
                _lock: lock,
            }
        }

        /// Holds the test lock and guarantees the variable is not set, so a
        /// passphrase another test left behind can never answer this one.
        fn remove(key: &str) -> Self {
            let lock = crate::contract_test_support::lock_test();
            let previous = std::env::var(key).ok();
            unsafe {
                std::env::remove_var(key);
            }
            Self {
                key: key.to_owned(),
                previous,
                _lock: lock,
            }
        }
    }

    fn write_optional_only_container_manifest(root: &Path) {
        fs::write(
            root.join("effigy.toml"),
            r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.openai_api_key]
required = false
targets = ["containers"]

[secrets.keys.recaptcha_secret]
required = false
targets = ["containers"]

[secrets.keys.mailchimp_api_key]
required = false
targets = ["containers"]

[containers]
default = "web"

[containers.web]
primary_service = "app"

[containers.web.services.app]
catalog = "php-fpm"
"#,
        )
        .expect("write manifest");
    }

    /// A vault exactly as a first `effigy dev` upgrade leaves it: the payload
    /// carries the local-dev key, and the key file is owner-only.
    fn write_dev_key_vault(root: &Path, records: &[(&str, &str)]) {
        let mut payload = VaultPlaintextPayload::empty();
        for (name, value) in records {
            payload.records.insert(
                (*name).to_owned(),
                VaultSecretRecord::new(SecretValue::new(*value)),
            );
        }
        let key = effigy_secrets::LocalDevUnlockKey::generate().expect("generate local-dev key");
        let envelope = payload
            .encrypt_with_passphrase_and_local_dev_key("vault-passphrase", &key)
            .expect("encrypt test vault");
        let vault_path = root.join(".effigy/secrets/local.vault");
        effigy_test_support::write_private_fixture(
            &vault_path,
            envelope
                .to_json_pretty()
                .expect("serialize test vault")
                .as_bytes(),
        )
        .expect("write test vault");
        let key_path = effigy_secrets::local_dev_unlock_key_path(&vault_path);
        fs::write(&key_path, key.expose()).expect("write local-dev key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))
                .expect("secure local-dev key");
        }
    }

    impl Drop for ScopedEnvVar {
        fn drop(&mut self) {
            unsafe {
                if let Some(previous) = &self.previous {
                    std::env::set_var(&self.key, previous);
                } else {
                    std::env::remove_var(&self.key);
                }
            }
        }
    }

    fn write_test_vault(root: &Path, passphrase: &str, records: &[(&str, &str)]) {
        let mut payload = VaultPlaintextPayload::empty();
        for (name, value) in records {
            payload.records.insert(
                (*name).to_owned(),
                VaultSecretRecord::new(SecretValue::new(*value)),
            );
        }
        let envelope = payload
            .encrypt_with_passphrase(passphrase)
            .expect("encrypt test vault");
        let vault_path = root.join(".effigy/secrets/local.vault");
        effigy_test_support::write_private_fixture(
            &vault_path,
            envelope
                .to_json_pretty()
                .expect("serialize test vault")
                .as_bytes(),
        )
        .expect("write test vault");
    }

    fn test_runtime_files_policy() -> EffectiveContainerPolicy {
        EffectiveContainerPolicy {
            render: None,
            repo_root: std::path::PathBuf::from("/tmp"),
            name: "web".to_owned(),
            driver: effigy_manifest::ManifestContainerDriver::Colima,
            startup: effigy_manifest::ManifestContainerStartup::Detached,
            profile: "effigy".to_owned(),
            compose_source: EffectiveComposeSource::Generated,
            compose_files: Vec::new(),
            managed_volumes: Vec::new(),
            borrowed_volumes: Vec::new(),
            data_peers: Vec::new(),
            data_from: None,
            shared_services: Vec::new(),
            project_name: "demo".to_owned(),
            primary_service: "app".to_owned(),
            dns_domain: None,
            dns_base_domain: None,
            runtime_host_key: None,
            dns_tls: false,
            dns_port: None,
            dns_routes: Vec::new(),
            service_aliases: Vec::new(),
            declared_ports: Vec::new(),
            ports_declared_explicitly: false,
            declared_mounts: Vec::new(),
            declared_media_mounts: Vec::new(),
            workspace_source: effigy_containers::artifact_source::WorkspaceSource::Checkout,
            pull_production_hook: None,
            health_check: None,
            health_timeout_secs: 60,
            secret_runtime_dir: Some("/run/effigy/secrets".to_owned()),
            source_secret_runtime_for_deferrals: true,
            workspace_user: Some("dev".to_owned()),
            workspace_home: Some("/home/dev".to_owned()),
            on_task_exit: effigy_manifest::ManifestContainerOnTaskExit::Stop,
            shutdown: effigy_manifest::ManifestContainerShutdownMode::Graceful,
            detach_timeout_secs: 10,
            host_processes: Vec::new(),
            fs_events: Default::default(),
        }
    }
}
