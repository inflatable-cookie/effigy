use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use effigy_containers::record_file;
use effigy_containers::ContainerAction;
use effigy_containers::EffectiveContainerPolicy;
use effigy_core::shell::shell_quote;
use effigy_env::secret::SecretString;
use effigy_kernel::root::StateRoot;
use effigy_manifest::{
    ManifestContainerSecretDelivery, ManifestSecretKeyConfig, ManifestSecretTarget,
    ManifestSecretsBackend, ManifestSecretsConfig,
};

use crate::runner::error::RunnerError;

const SECRETS_REQUIRED_ENV: &str = "EFFIGY_SECRETS_REQUIRED";
use crate::runner::exec_command::run_verified_compose_exec_plan;
use crate::runner::manifest::{load_task_manifest, TASK_MANIFEST_FILE};

#[derive(Debug, Clone)]
pub(in crate::runner) struct ResolvedContainerSecretRuntime {
    pub delivery: ManifestContainerSecretDelivery,
    pub env: Vec<(String, SecretString)>,
    /// One line per declared container key this run could not deliver: the
    /// key, why it was not delivered, and what to do about it. A bring-up that
    /// delivers nothing this way never writes an empty runtime file silently.
    pub warnings: Vec<String>,
    /// Runtime names this environment must no longer receive or reuse.
    pub excluded_env: BTreeSet<String>,
}

impl ResolvedContainerSecretRuntime {
    fn delivered(
        delivery: ManifestContainerSecretDelivery,
        env: Vec<(String, SecretString)>,
        warnings: Vec<String>,
    ) -> Self {
        Self {
            delivery,
            env,
            warnings,
            excluded_env: BTreeSet::new(),
        }
    }

    /// Nothing to deliver. `reason` and `fix` describe one undeliverable key;
    /// every declared container key gets one warning line.
    fn undelivered(
        delivery: ManifestContainerSecretDelivery,
        keys: &[(&String, &ManifestSecretKeyConfig)],
        reason: &str,
        fix: &str,
    ) -> Self {
        Self::delivered(
            delivery,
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

/// The environment variables the one apply delivers through `--env-file`.
/// Both `container up` and a task's environment ensure pass exactly these, so
/// the rendered config hash never flips between the two paths (effigy#371).
pub(in crate::runner) fn compose_env(
    runtime: &ResolvedContainerSecretRuntime,
) -> Vec<(String, OsString)> {
    match runtime.delivery {
        ManifestContainerSecretDelivery::ComposeEnv => runtime
            .env
            .iter()
            .map(|(key, value)| (key.clone(), OsString::from(value.expose())))
            .collect(),
        ManifestContainerSecretDelivery::RuntimeFiles => Vec::new(),
    }
}

/// Prepare Compose's delivery marker while the environment gate is held.
/// An absent record predates tracking. Reconcile if this apply can deliver
/// secrets or needs to establish exclusions. Persist after Compose succeeds.
pub(in crate::runner) struct ComposeDelivery {
    root: &'static StateRoot,
    name: String,
    fingerprint: String,
    pub recreate: bool,
    scope_verified: bool,
}

impl ComposeDelivery {
    pub(in crate::runner) fn prepare(
        repo_root: &Path,
        policy: &EffectiveContainerPolicy,
        runtime: &ResolvedContainerSecretRuntime,
    ) -> Result<Option<Self>, RunnerError> {
        if runtime.delivery != ManifestContainerSecretDelivery::ComposeEnv
            && runtime.excluded_env.is_empty()
        {
            return Ok(None);
        }
        use sha2::{Digest, Sha256};
        let mut entries = runtime.env.iter().collect::<Vec<_>>();
        if runtime.delivery != ManifestContainerSecretDelivery::ComposeEnv {
            entries.clear();
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let fingerprint = if entries.is_empty() {
            "none".to_owned()
        } else {
            let mut hash = Sha256::new();
            for (name, value) in entries {
                for bytes in [name.as_bytes(), value.expose().as_bytes()] {
                    hash.update((bytes.len() as u64).to_be_bytes());
                    hash.update(bytes);
                }
            }
            hash.finalize()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        // A pre-scope marker alone does not prove that the running generation
        // was applied with these exclusions. Record the filtered scope only
        // after Compose has reconciled it.
        let scope_prefix = (!runtime.excluded_env.is_empty()).then(|| {
            let names = runtime
                .excluded_env
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(",");
            let scope = effigy_core::git_source::sha256_hex(names.as_bytes());
            format!("scoped-v1 {scope} ")
        });
        let fingerprint = match &scope_prefix {
            Some(prefix) => format!("{prefix}{fingerprint}"),
            None => fingerprint,
        };
        let id = Sha256::digest(format!("{}\0{}", policy.profile, policy.project_name).as_bytes());
        let root = crate::runner::task_engine::checkout_effects_root(repo_root)?;
        let id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
        let name = format!("compose-secrets-{id}");
        let path = root.path().join(&name);
        let previous = match std::fs::read_to_string(&path) {
            Ok(value) => Some(value),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(RunnerError::task_invocation(format!(
                    "cannot read container secret delivery state: {error}"
                )))
            }
        };
        let recreate = previous.as_deref().unwrap_or("none") != fingerprint;
        let scope_verified = scope_prefix.as_ref().is_none_or(|prefix| {
            previous
                .as_deref()
                .and_then(|record| record.strip_prefix(prefix))
                .is_some_and(|value| {
                    value == "none"
                        || (value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
                })
        });
        Ok(Some(Self {
            root,
            name,
            fingerprint,
            recreate,
            scope_verified,
        }))
    }

    pub(in crate::runner) fn record(self) -> Result<(), RunnerError> {
        effigy_containers::record_file::publish_in_state(
            self.root,
            &self.name,
            self.fingerprint.as_bytes(),
        )
        .map_err(|error| {
            RunnerError::task_invocation(format!(
                "cannot record container secret delivery state: {error}"
            ))
        })
    }
}

/// Resolve the secrets a task's environment apply delivers and report any
/// undelivered optional keys. The resolved runtime is
/// returned whole: the activation writes its runtime files once the primary
/// service is verified, so a stack reused from a bring-up that delivered less
/// still receives what this session can resolve (effigy#1036).
pub(in crate::runner) fn resolve_secret_runtime_for_apply(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<ResolvedContainerSecretRuntime, RunnerError> {
    let runtime = resolve_container_secret_runtime(repo_root, policy, secrets_required())?;
    emit_resolution_warnings(&runtime);
    Ok(runtime)
}

pub(in crate::runner) fn resolve_secret_runtime_for_reuse(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Option<ResolvedContainerSecretRuntime>, RunnerError> {
    let manifest = load_task_manifest(&repo_root.join(TASK_MANIFEST_FILE))?;
    let secrets = manifest.secrets.as_ref();
    let needs_scope_check = secrets.is_some_and(|secrets| {
        secrets
            .keys
            .values()
            .any(|key| key.container_environments.is_some())
    });
    let refresh_generated_files = policy.compose_source
        == effigy_containers::EffectiveComposeSource::Generated
        && policy.secret_delivery == ManifestContainerSecretDelivery::RuntimeFiles;
    if !needs_scope_check && !refresh_generated_files {
        return Ok(None);
    }
    let runtime = resolve_secret_runtime(repo_root, policy, secrets, secrets_required())?;
    emit_resolution_warnings(&runtime);
    Ok(Some(runtime))
}

fn emit_resolution_warnings(runtime: &ResolvedContainerSecretRuntime) {
    for warning in &runtime.warnings {
        eprintln!("[warn] {warning}");
    }
}

pub(super) fn secrets_required() -> bool {
    std::env::var(SECRETS_REQUIRED_ENV)
        .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
}

pub(in crate::runner) fn resolve_container_secret_runtime(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    force_unlock: bool,
) -> Result<ResolvedContainerSecretRuntime, RunnerError> {
    let manifest = load_task_manifest(&repo_root.join(TASK_MANIFEST_FILE))?;
    resolve_secret_runtime(repo_root, policy, manifest.secrets.as_ref(), force_unlock)
}

pub(in crate::runner) fn named_secret_environment(
    policy: &EffectiveContainerPolicy,
) -> Option<&str> {
    // Named environments always use the generated policy, including translated
    // compose_file declarations. Direct inline workspace policies have only a
    // synthetic name and cannot match a named allowlist.
    (policy.compose_source == effigy_containers::EffectiveComposeSource::Generated)
        .then_some(policy.name.as_str())
}

fn resolve_secret_runtime(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    secrets: Option<&ManifestSecretsConfig>,
    force_unlock: bool,
) -> Result<ResolvedContainerSecretRuntime, RunnerError> {
    let delivery = policy.secret_delivery;
    let Some(secrets) = secrets else {
        return Ok(ResolvedContainerSecretRuntime::delivered(
            delivery,
            Vec::new(),
            Vec::new(),
        ));
    };
    let environment = named_secret_environment(policy);
    let (container_keys, excluded_keys): (Vec<_>, Vec<_>) = secrets
        .keys
        .iter()
        .filter(|(_, key)| key.targets.contains(&ManifestSecretTarget::Containers))
        .partition(|(_, key)| key.targets_container(environment));
    let mut runtime =
        resolve_container_keys(repo_root, delivery, secrets, container_keys, force_unlock)?;
    runtime.excluded_env = excluded_keys
        .into_iter()
        .map(|(name, _)| effigy_manifest::secret_env_name(name))
        .collect();
    Ok(runtime)
}

fn resolve_container_keys(
    repo_root: &Path,
    delivery: ManifestContainerSecretDelivery,
    secrets: &ManifestSecretsConfig,
    container_keys: Vec<(&String, &ManifestSecretKeyConfig)>,
    force_unlock: bool,
) -> Result<ResolvedContainerSecretRuntime, RunnerError> {
    if container_keys.is_empty() {
        return Ok(ResolvedContainerSecretRuntime::delivered(
            delivery,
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
                delivery,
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
    if !vault_path.exists() {
        if required_names.is_empty() {
            return Ok(ResolvedContainerSecretRuntime::undelivered(
                delivery,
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
    let local_payload = local_key_allowed
        .then(|| crate::runner::secret_vault::read_effigy_vault_payload_for_local_dev(&vault_path));
    let payload = if let Some(Ok(payload)) = local_payload.as_ref() {
        Some(payload.clone())
    } else if local_dev_active && local_key_allowed {
        match local_payload.expect("local key access was checked") {
            Ok(payload) => Some(payload),
            Err(local_dev_error) => {
                let Some(passphrase) =
                    crate::runner::secret_session::read_local_dev_upgrade_passphrase(
                        optional_only,
                        "Vault passphrase (one-time local-dev setup): ",
                        "local-dev container secrets need one passphrase unlock to create the unattended dev key, and secret input requires an interactive TTY\nnext: run `effigy secrets unlock` or `effigy dev` at an interactive terminal",
                    )?
                else {
                    return Ok(ResolvedContainerSecretRuntime::undelivered(
                        delivery,
                        &container_keys,
                        &format!(
                            "the local-dev key could not read the vault ({}), and this run has no terminal to ask for its passphrase",
                            local_dev_error.human_error().what_failed()
                        ),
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
            }
        }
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
            "container secrets require an unlocked vault passphrase and secret input requires an interactive TTY\nnext: run `effigy secrets unlock` at a terminal, or run `effigy dev` interactively",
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
            delivery,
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
        delivery, injected, warnings,
    ))
}

/// Whether this bring-up has anything to write into the runtime files. An
/// empty delivery is never written: a declared key that could not be delivered
/// already produced its own warning in [`resolve_container_secret_runtime`],
/// and writing `runtime.env` empty (or `runtime.json` as `{}`) would leave the
/// service reading "no secrets configured" with nothing said about it.
pub(in crate::runner) fn writes_runtime_secret_files(
    runtime: &ResolvedContainerSecretRuntime,
) -> bool {
    runtime.delivery == ManifestContainerSecretDelivery::RuntimeFiles && !runtime.env.is_empty()
}

/// Stage generated-stack files before Compose starts or recreates services.
pub(in crate::runner) fn stage_container_secret_runtime(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    runtime: &ResolvedContainerSecretRuntime,
) -> Result<(), RunnerError> {
    if policy.compose_source != effigy_containers::EffectiveComposeSource::Generated {
        return Ok(());
    }
    if !runtime.excluded_env.is_empty() {
        verify_generated_runtime_scope(repo_root, policy, runtime)?;
    }
    if runtime.delivery != ManifestContainerSecretDelivery::RuntimeFiles {
        return Ok(());
    }
    stage_generated_runtime_files(repo_root, policy, runtime)
}

/// A live holder prevents Compose recreation. Only reuse a scoped apply if
/// the recorded Compose delivery proves the exclusions and the staged files
/// pass the scope check. Changes to other values can wait for a later apply.
pub(in crate::runner) fn reuse_container_secret_runtime(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    runtime: &ResolvedContainerSecretRuntime,
) -> Result<(), RunnerError> {
    if !runtime.excluded_env.is_empty()
        && ComposeDelivery::prepare(repo_root, policy, runtime)?
            .is_some_and(|delivery| !delivery.scope_verified)
    {
        return Err(RunnerError::task_invocation(format!(
            "container `{}` is in use and its Compose secret delivery needs reconciliation for the current scope\nnext: finish the tasks using it and retry so Compose can recreate its services",
            policy.name
        )));
    }
    stage_container_secret_runtime(repo_root, policy, runtime)
}

fn verify_generated_runtime_scope(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    runtime: &ResolvedContainerSecretRuntime,
) -> Result<(), RunnerError> {
    let dir = repo_root.join(".effigy/runtime/secrets").join(&policy.name);
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        _ => return Err(stale_runtime_files(policy, &dir.display().to_string())),
    }
    let read = |name| match std::fs::symlink_metadata(dir.join(name)) {
        Ok(meta) if meta.is_file() => std::fs::read_to_string(dir.join(name)).map(Some),
        Ok(_) => Err(std::io::Error::other("expected a regular file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let env = read("runtime.env");
    let json = read("runtime.json");
    if let (Ok(env), Ok(json)) = (env, json) {
        if runtime_files_match_scope(env.as_deref(), json.as_deref(), &runtime.excluded_env) {
            return Ok(());
        }
    }
    Err(stale_runtime_files(policy, &dir.display().to_string()))
}

fn stale_runtime_files(policy: &EffectiveContainerPolicy, dir: &str) -> RunnerError {
    RunnerError::task_invocation(format!(
        "container `{}` cannot safely reuse secret runtime files at `{dir}` under the current scope\nnext: finish tasks using this environment, then stop it and clear its old Effigy `runtime.env` and `runtime.json` files before retrying",
        policy.name
    ))
}

/// Verify both files, including a partially written pair. Match each env
/// assignment against the JSON value rendered by Effigy, so a multiline
/// value cannot be mistaken for another assignment. Unknown contents refuse
/// reuse without touching the files or disclosing any values.
fn runtime_files_match_scope(
    env: Option<&str>,
    json: Option<&str>,
    excluded: &BTreeSet<String>,
) -> bool {
    let Some(json) = json else {
        return env.is_none_or(str::is_empty);
    };
    let Ok(mut entries) = serde_json::from_str::<std::collections::BTreeMap<String, String>>(json)
    else {
        return false;
    };
    if entries.keys().any(|key| {
        excluded.contains(key) || key.is_empty() || effigy_manifest::secret_env_name(key) != *key
    }) {
        return false;
    }
    let Some(mut env) = env else {
        return true;
    };
    while !env.is_empty() {
        let Some((key, value_and_rest)) = env.split_once('=') else {
            return false;
        };
        let Some(value) = entries.remove(key) else {
            return false;
        };
        let Some(rest) = value_and_rest.strip_prefix(&format!("{}\n", shell_quote(&value))) else {
            return false;
        };
        env = rest;
    }
    true
}

fn stage_generated_runtime_files(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    runtime: &ResolvedContainerSecretRuntime,
) -> Result<(), RunnerError> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = repo_root.join(".effigy/runtime/secrets").join(&policy.name);
    let existing_directory = dir.is_dir();
    effigy_core::runtime_dir::ensure_effigy_ignored_in_git_root(repo_root).map_err(|e| {
        RunnerError::task_invocation(format!("protect secret runtime from git: {e}"))
    })?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| {
            RunnerError::task_invocation(format!("create secret runtime directory: {e}"))
        })?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| {
        RunnerError::task_invocation(format!("protect secret runtime directory: {e}"))
    })?;
    // The non-secret project identity lets retirement find this directory even
    // after the environment declaration has been removed.
    record_file::publish_private(&dir.join(".project"), policy.project_name.as_bytes()).map_err(
        |e| RunnerError::task_invocation(format!("publish secret runtime identity: {e}")),
    )?;
    if !writes_runtime_secret_files(runtime) {
        return Ok(());
    }
    let previous = std::fs::read_to_string(dir.join("runtime.json")).ok();
    let changed = changed_runtime_secret_keys(previous.as_deref(), runtime);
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
    if existing_directory {
        if let Some(runtime_dir) = policy.secret_runtime_dir.as_deref() {
            for warning in runtime_secret_refresh_warnings(policy, runtime_dir, &changed) {
                eprintln!("[warn] {warning}");
            }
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

pub(in crate::runner) fn cleanup_container_secret_runtime(
    repo_root: &Path,
    name: &str,
) -> Result<(), RunnerError> {
    let dir = repo_root.join(".effigy/runtime/secrets").join(name);
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(RunnerError::task_invocation(format!(
            "remove secret runtime files: {error}"
        ))),
    }
}

/// Write this delivery's runtime files, and say what changed under the running
/// service, in this apply only.
///
/// The file is read back before it is rewritten, so the warning names only the
/// keys whose value actually changed; an apply that writes exactly what the
/// service already holds says nothing. Nothing is persisted between applies:
/// the delivery reports what it changed, and the next apply compares against
/// the file it finds (effigy#1036). Warnings name keys, never values.
pub(in crate::runner) fn materialize_container_secret_runtime(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    runtime: &ResolvedContainerSecretRuntime,
    binding: &effigy_containers::exec::VerifiedComposeContainer,
) -> Result<Vec<String>, RunnerError> {
    if policy.compose_source == effigy_containers::EffectiveComposeSource::Generated {
        return Ok(Vec::new());
    }
    let writes_files = writes_runtime_secret_files(runtime);
    let checks_scope = !runtime.excluded_env.is_empty() && policy.secret_runtime_dir.is_some();
    if !writes_files && !checks_scope {
        return Ok(Vec::new());
    }
    let Some(runtime_dir) = policy.secret_runtime_dir.as_deref() else {
        return Err(RunnerError::task_invocation(format!(
            "container `{}` uses `secrets.delivery = \"runtime-files\"` but no runtime_dir was configured",
            policy.name
        )));
    };
    let runtime_env_path = format!("{runtime_dir}/runtime.env");
    let runtime_json_path = format!("{runtime_dir}/runtime.json");

    // Read before rewriting: this is what the running service reads, and the
    // difference is what this delivery says out loud, once.
    let previous =
        read_primary_service_file(repo_root, policy, &runtime_json_path, binding, checks_scope)?;
    if checks_scope {
        let env = read_primary_service_file(repo_root, policy, &runtime_env_path, binding, true)?;
        if !runtime_files_match_scope(env.as_deref(), previous.as_deref(), &runtime.excluded_env) {
            return Err(stale_runtime_files(policy, runtime_dir));
        }
    }
    if !writes_files {
        return Ok(Vec::new());
    }
    let changed = changed_runtime_secret_keys(previous.as_deref(), runtime);

    run_primary_service_shell_command(
        repo_root,
        policy,
        &format!("mkdir -p {dir}", dir = shell_quote(runtime_dir)),
        "prepare container secret runtime dir",
        binding,
    )?;

    let runtime_env = TempSecretFile::write(
        "runtime.env",
        render_runtime_env_file(&runtime.env).as_bytes(),
    )?;
    let runtime_json = TempSecretFile::write(
        "runtime.json",
        render_runtime_json_file(&runtime.env).as_bytes(),
    )?;

    write_file_into_primary_service(
        repo_root,
        policy,
        &runtime_env.path,
        runtime_env_path.as_str(),
        "write container secret runtime env",
        binding,
    )?;
    write_file_into_primary_service(
        repo_root,
        policy,
        &runtime_json.path,
        runtime_json_path.as_str(),
        "write container secret runtime json",
        binding,
    )?;

    let workspace_user = policy.workspace_user.as_deref().unwrap_or("dev");
    run_primary_service_shell_command(
        repo_root,
        policy,
        &format!(
            "workspace_group=\"$(id -gn {user} 2>/dev/null || echo {user})\"; \
             chown {user}:\"$workspace_group\" {dir} {runtime_env} {runtime_json}; \
             chmod 700 {dir}; \
             chmod 600 {runtime_env} {runtime_json}",
            user = shell_quote(workspace_user),
            dir = shell_quote(runtime_dir),
            runtime_env = shell_quote(runtime_env_path.as_str()),
            runtime_json = shell_quote(runtime_json_path.as_str()),
        ),
        "finalize container secret runtime files",
        binding,
    )?;

    Ok(runtime_secret_refresh_warnings(
        policy,
        runtime_dir,
        &changed,
    ))
}

/// Read an existing file from the verified primary service. A legacy refresh
/// treats an unreadable file as absent. A scope check requires a verified read.
fn read_primary_service_file(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    container_path: &str,
    binding: &effigy_containers::exec::VerifiedComposeContainer,
    strict: bool,
) -> Result<Option<String>, RunnerError> {
    let path = shell_quote(container_path);
    let command = if strict {
        format!("if [ -L {path} ]; then exit 1; elif [ -f {path} ]; then cat {path}; elif [ -e {path} ]; then exit 1; fi")
    } else {
        format!("cat {path} 2>/dev/null || true")
    };
    let plan = effigy_runtime::container_manager::compose_invocation_plan_from_tail_args(
        repo_root,
        policy,
        vec![
            OsString::from("exec"),
            OsString::from("-T"),
            OsString::from(policy.primary_service.as_str()),
            OsString::from("sh"),
            OsString::from("-lc"),
            OsString::from(command.clone()),
        ],
        ContainerAction::Exec,
        "read container secret runtime",
    )
    .map_err(RunnerError::from)?;
    let output = run_verified_compose_exec_plan(policy, &plan, binding, true, None, None)?;
    if !output.status.success() {
        if strict {
            return Err(stale_runtime_files(
                policy,
                policy
                    .secret_runtime_dir
                    .as_deref()
                    .unwrap_or(container_path),
            ));
        }
        return Ok(None);
    }
    if strict {
        let document = String::from_utf8(output.stdout).map_err(|_| {
            stale_runtime_files(
                policy,
                policy
                    .secret_runtime_dir
                    .as_deref()
                    .unwrap_or(container_path),
            )
        })?;
        return Ok((!document.is_empty()).then_some(document));
    }
    let document = String::from_utf8_lossy(&output.stdout);
    Ok((!document.trim().is_empty()).then(|| document.into_owned()))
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
    if policy.secret_delivery != ManifestContainerSecretDelivery::RuntimeFiles
        || !policy.source_secret_runtime_for_deferrals
    {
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

fn run_primary_service_shell_command(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    command: &str,
    label: &str,
    binding: &effigy_containers::exec::VerifiedComposeContainer,
) -> Result<(), RunnerError> {
    let plan = effigy_runtime::container_manager::compose_invocation_plan_from_tail_args(
        repo_root,
        policy,
        vec![
            OsString::from("exec"),
            OsString::from("-T"),
            OsString::from(policy.primary_service.as_str()),
            OsString::from("sh"),
            OsString::from("-lc"),
            OsString::from(command),
        ],
        ContainerAction::Exec,
        label,
    )
    .map_err(RunnerError::from)?;
    let output = run_verified_compose_exec_plan(policy, &plan, binding, true, None, None)?;
    if output.status.success() {
        return Ok(());
    }
    Err(RunnerError::TaskCommandFailure {
        command: command.to_owned(),
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn write_file_into_primary_service(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    host_source: &Path,
    container_dest: &str,
    label: &str,
    binding: &effigy_containers::exec::VerifiedComposeContainer,
) -> Result<(), RunnerError> {
    let plan = effigy_runtime::container_manager::compose_invocation_plan_from_tail_args(
        repo_root,
        policy,
        vec![
            OsString::from("exec"),
            OsString::from("-T"),
            OsString::from(policy.primary_service.as_str()),
            OsString::from("sh"),
            OsString::from("-lc"),
            OsString::from(format!("cat > {}", shell_quote(container_dest))),
        ],
        ContainerAction::Exec,
        label,
    )
    .map_err(RunnerError::from)?;
    let output =
        run_verified_compose_exec_plan(policy, &plan, binding, true, Some(host_source), None)?;
    if output.status.success() {
        return Ok(());
    }
    Err(RunnerError::TaskCommandFailure {
        command: label.to_owned(),
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Host-side staging for one secret runtime file. Created exclusively with an
/// unpredictable name and owner-only mode before any secret byte is written;
/// removed on drop.
struct TempSecretFile {
    // Held so the file lives until the copy completes.
    _file: tempfile::NamedTempFile,
    path: PathBuf,
}

impl TempSecretFile {
    fn write(label: &str, bytes: &[u8]) -> Result<Self, RunnerError> {
        use std::io::Write;
        let failure = |error: std::io::Error| {
            RunnerError::task_invocation(format!(
                "failed to write temporary container secret file: {error}"
            ))
        };
        let mut file = tempfile::Builder::new()
            .prefix(&format!("effigy-container-secret-runtime-{label}-"))
            .tempfile()
            .map_err(failure)?;
        file.write_all(bytes).map_err(failure)?;
        file.flush().map_err(failure)?;
        let path = file.path().to_path_buf();
        Ok(Self { _file: file, path })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        changed_runtime_secret_keys, container_secret_runtime_env_path,
        materialize_container_secret_runtime, render_runtime_env_file, render_runtime_json_file,
        resolve_container_secret_runtime, runtime_secret_refresh_warnings,
        writes_runtime_secret_files, ResolvedContainerSecretRuntime,
    };
    use effigy_containers::{EffectiveComposeSource, EffectiveContainerPolicy};
    use effigy_env::secret::SecretString;
    use effigy_manifest::ManifestContainerSecretDelivery;
    use effigy_secrets::{SecretValue, VaultPlaintextPayload, VaultSecretRecord};
    use std::fs;
    use std::path::{Path, PathBuf};

    #[test]
    fn compose_delivery_tracks_changes_without_recording_values() {
        let root = temp_repo("compose-delivery");
        let mut policy = test_runtime_files_policy();
        policy.secret_delivery = ManifestContainerSecretDelivery::ComposeEnv;
        let runtime = |value: Option<&str>| ResolvedContainerSecretRuntime {
            delivery: ManifestContainerSecretDelivery::ComposeEnv,
            env: value
                .map(|v| vec![("TOKEN".to_owned(), SecretString::new(v.to_owned()))])
                .unwrap_or_default(),
            warnings: Vec::new(),
            excluded_env: Default::default(),
        };
        let empty = super::ComposeDelivery::prepare(&root, &policy, &runtime(None))
            .unwrap()
            .unwrap();
        assert!(!empty.recreate);
        empty.record().unwrap();
        let first =
            super::ComposeDelivery::prepare(&root, &policy, &runtime(Some("sentinel-secret")))
                .unwrap()
                .unwrap();
        assert!(first.recreate);
        let path = first.root.path().join(&first.name);
        first.record().unwrap();
        assert!(!fs::read_to_string(path)
            .unwrap()
            .contains("sentinel-secret"));
        let unchanged =
            super::ComposeDelivery::prepare(&root, &policy, &runtime(Some("sentinel-secret")))
                .unwrap()
                .unwrap();
        assert!(!unchanged.recreate);
        let changed = super::ComposeDelivery::prepare(&root, &policy, &runtime(Some("new-secret")))
            .unwrap()
            .unwrap();
        assert!(changed.recreate);
        changed.record().unwrap();
        assert!(
            super::ComposeDelivery::prepare(&root, &policy, &runtime(None))
                .unwrap()
                .unwrap()
                .recreate
        );
    }

    #[test]
    fn a_holder_cannot_reuse_a_previous_compose_delivery_after_exclusion() {
        let fixture = effigy_test_support::Fixture::workspace("effigy-secret-holder-").unwrap();
        let root = fixture.path();
        let mut policy = test_runtime_files_policy();
        policy.secret_delivery = ManifestContainerSecretDelivery::ComposeEnv;
        let delivered = ResolvedContainerSecretRuntime::delivered(
            policy.secret_delivery,
            vec![("JWT".into(), SecretString::new("synthetic-value".into()))],
            Vec::new(),
        );
        super::ComposeDelivery::prepare(root, &policy, &delivered)
            .unwrap()
            .unwrap()
            .record()
            .unwrap();
        let mut excluded = ResolvedContainerSecretRuntime::delivered(
            policy.secret_delivery,
            Vec::new(),
            Vec::new(),
        );
        excluded.excluded_env.insert("JWT".into());
        let error = super::reuse_container_secret_runtime(root, &policy, &excluded)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("finish the tasks using it and retry"),
            "{error}"
        );

        let delivery = super::ComposeDelivery::prepare(root, &policy, &excluded)
            .unwrap()
            .unwrap();
        assert!(delivery.recreate);
        delivery.record().unwrap();
        super::reuse_container_secret_runtime(root, &policy, &excluded).unwrap();

        excluded.env.push((
            "LEGACY".into(),
            SecretString::new("new-optional-value".into()),
        ));
        super::reuse_container_secret_runtime(root, &policy, &excluded)
            .expect("an eligible optional value does not invalidate the scope proof");
    }

    #[test]
    fn runtime_scope_verifies_both_files_and_handles_multiline_values() {
        let excluded = ["JWT".to_owned()].into_iter().collect();
        let other = [(
            "OTHER".into(),
            SecretString::new("one'\nJWT=still inside the value".into()),
        )];
        let env = render_runtime_env_file(&other);
        let json = render_runtime_json_file(&other);
        assert!(super::runtime_files_match_scope(
            Some(&env),
            Some(&json),
            &excluded
        ));
        let stale_env = format!("{env}JWT='old'\n");
        assert!(!super::runtime_files_match_scope(
            Some(&stale_env),
            Some(&json),
            &excluded
        ));
        assert!(!super::runtime_files_match_scope(
            Some(&stale_env),
            None,
            &excluded
        ));
        assert!(!super::runtime_files_match_scope(
            None,
            Some(r#"{"JWT":"old"}"#),
            &excluded
        ));
        assert!(!super::runtime_files_match_scope(
            Some("export JWT='old'\n"),
            Some(r#"{"export JWT":"old"}"#),
            &excluded
        ));
    }

    #[test]
    fn generated_runtime_files_are_private_refreshed_and_removed() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_repo("staged-runtime");
        let policy = test_runtime_files_policy();
        let runtime = |value: &str| ResolvedContainerSecretRuntime {
            delivery: ManifestContainerSecretDelivery::RuntimeFiles,
            env: vec![("TOKEN".to_owned(), SecretString::new(value.to_owned()))],
            warnings: Vec::new(),
            excluded_env: Default::default(),
        };
        super::stage_container_secret_runtime(&root, &policy, &runtime("first")).expect("stage");
        let dir = root.join(".effigy/runtime/secrets/web");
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
        super::stage_container_secret_runtime(&root, &policy, &runtime("second")).expect("refresh");
        assert!(fs::read_to_string(dir.join("runtime.json"))
            .unwrap()
            .contains("second"));
        fs::remove_file(dir.join("runtime.json")).expect("remove json");
        fs::create_dir(dir.join("runtime.json")).expect("block json replacement");
        super::stage_container_secret_runtime(&root, &policy, &runtime("third"))
            .expect_err("a blocked destination refuses the refresh");
        assert!(fs::read_to_string(dir.join("runtime.env"))
            .unwrap()
            .contains("second"));
        assert!(dir.exists());
        super::cleanup_container_secret_runtime(&root, "web").expect("cleanup is idempotent");
        assert!(!dir.exists());
        fs::remove_dir_all(root).expect("fixture cleanup");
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
        let root = temp_repo("staged-runtime-pair");
        let policy = test_runtime_files_policy();
        let runtime = |value: &str| ResolvedContainerSecretRuntime {
            delivery: ManifestContainerSecretDelivery::RuntimeFiles,
            env: vec![("TOKEN".to_owned(), SecretString::new(value.to_owned()))],
            warnings: Vec::new(),
            excluded_env: Default::default(),
        };
        let dir = root.join(".effigy/runtime/secrets/web");
        let read = |name: &str| fs::read_to_string(dir.join(name)).expect("runtime file");
        super::stage_container_secret_runtime(&root, &policy, &runtime("first")).expect("first");

        // Env lands but its directory sync fails: the env is the new generation,
        // json then lands too, so the pair is whole and the stage reports the error.
        let failed = fs_fault_injection(failing_at(vec![("ReplaceDirFsync", 2)]), || {
            super::stage_container_secret_runtime(&root, &policy, &runtime("second"))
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
            super::stage_container_secret_runtime(&root, &policy, &runtime("third"))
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
            super::stage_container_secret_runtime(&root, &policy, &runtime("fourth"))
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
            || super::stage_container_secret_runtime(&root, &policy, &runtime("fifth")),
        );
        failed.expect_err("a refused json publish fails the stage");
        assert!(read("runtime.env").contains("third"));
        assert!(read("runtime.json").contains("third"));

        // No previous env: a refused json removes the env it published.
        let fresh = temp_repo("staged-runtime-pair-fresh");
        let fresh_dir = fresh.join(".effigy/runtime/secrets/web");
        let failed = fs_fault_injection(failing_at(vec![("ReplaceRename", 3)]), || {
            super::stage_container_secret_runtime(&fresh, &policy, &runtime("first"))
        });
        failed.expect_err("a refused json publish fails the stage");
        assert!(!fresh_dir.join("runtime.env").exists());
        fs::remove_dir_all(root).expect("fixture cleanup");
        fs::remove_dir_all(fresh).expect("fixture cleanup");
    }

    /// A pair whose state cannot be read back is never left mixed. When the json's
    /// readback is unreadable, the env may be new and the json's state is unknown,
    /// so both files go back to their previous bytes. When the env's readback is
    /// unreadable before the json is written, the env goes back. Each hook revokes
    /// read access at the crossing where a file has landed and its sync fails.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn a_runtime_pair_whose_state_cannot_be_read_back_is_restored() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_repo("staged-runtime-unreadable");
        let policy = test_runtime_files_policy();
        let runtime = |value: &str| ResolvedContainerSecretRuntime {
            delivery: ManifestContainerSecretDelivery::RuntimeFiles,
            env: vec![("TOKEN".to_owned(), SecretString::new(value.to_owned()))],
            warnings: Vec::new(),
            excluded_env: Default::default(),
        };
        let dir = root.join(".effigy/runtime/secrets/web");
        let env = dir.join("runtime.env");
        let json = dir.join("runtime.json");
        let read = |path: &Path| fs::read_to_string(path).expect("runtime file");
        super::stage_container_secret_runtime(&root, &policy, &runtime("first")).expect("first");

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
            super::stage_container_secret_runtime(&root, &policy, &runtime("second"))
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
                    std::fs::set_permissions(&env_to_lock, std::fs::Permissions::from_mode(0o000))?;
                    return Err(std::io::Error::other("injected env directory sync"));
                }
            }
            Ok(())
        };
        let failed = effigy_kernel::fault_injection::with_hook(hook, || {
            super::stage_container_secret_runtime(&root, &policy, &runtime("third"))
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
        fs::remove_dir_all(root).expect("fixture cleanup");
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
        let root = temp_repo("container-secret-env");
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
            &root,
            "vault-passphrase",
            &[("database_url", "postgres://secret-value")],
        );
        let _env = ScopedEnvVar::set("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase");

        let runtime = resolve_container_secret_runtime(&root, &test_runtime_files_policy(), false)
            .expect("resolve secrets");

        assert_eq!(
            runtime.delivery,
            ManifestContainerSecretDelivery::RuntimeFiles
        );
        assert_eq!(runtime.env.len(), 1);
        assert_eq!(runtime.env[0].0, "DATABASE_URL");
        assert_eq!(runtime.env[0].1.expose(), "postgres://secret-value");
        assert!(runtime.warnings.is_empty());
        assert!(writes_runtime_secret_files(&runtime));
    }

    #[test]
    fn container_secret_env_blocks_missing_required_before_startup() {
        let root = temp_repo("container-secret-missing");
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
        write_test_vault(&root, "vault-passphrase", &[]);
        let _env = ScopedEnvVar::set("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase");

        let error = resolve_container_secret_runtime(&root, &test_runtime_files_policy(), false)
            .expect_err("missing should fail");

        assert!(error
            .to_string()
            .contains("required container secret(s) missing from the vault"));
    }

    #[test]
    fn container_secret_env_forced_unlock_loads_optional_container_values() {
        for present in [false, true] {
            let root = temp_repo("container-secret-force-required");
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
                &root,
                "vault-passphrase",
                if present {
                    &[("api_token", "tok_secret")]
                } else {
                    &[]
                },
            );
            let _env = ScopedEnvVar::set("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase");

            let runtime =
                resolve_container_secret_runtime(&root, &test_runtime_files_policy(), true)
                    .expect("resolve secrets");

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
        let root = temp_repo("container-secret-dev-key");
        write_optional_only_container_manifest(&root);
        write_dev_key_vault(
            &root,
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

        let runtime = resolve_container_secret_runtime(&root, &test_runtime_files_policy(), false)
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

    /// A declared key that cannot be delivered says which key and why, names
    /// the fix, and never reaches the runtime files as an empty value.
    #[test]
    fn container_secret_runtime_warns_for_each_undelivered_optional_key() {
        let root = temp_repo("container-secret-undeliverable");
        write_optional_only_container_manifest(&root);
        write_test_vault(&root, "vault-passphrase", &[]);
        let _test_passphrase = ScopedEnvVar::remove("EFFIGY_TEST_SECRETS_PASSPHRASE");
        let _internal_passphrase = ScopedEnvVar::remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE");
        crate::runner::secret_session::forget_session_passphrase_for_tests();

        let runtime = resolve_container_secret_runtime(&root, &test_runtime_files_policy(), false)
            .expect("optional keys must not fail the bring-up");

        assert!(runtime.env.is_empty());
        super::stage_container_secret_runtime(&root, &test_runtime_files_policy(), &runtime)
            .expect("stage locked delivery");
        let dir = root.join(".effigy/runtime/secrets/web");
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
    }

    #[test]
    fn container_secret_runtime_direct_command_uses_local_key() {
        let root = temp_repo("container-secret-local-dev-scope");
        write_optional_only_container_manifest(&root);
        write_dev_key_vault(&root, &[("openai_api_key", "sk-dev-value")]);
        let _ci = ScopedEnvVar::remove("CI");
        let _isolated =
            ScopedEnvVar::remove(effigy_context::EXTERNAL_TASK_SOURCE_ISOLATION_ENV_NAME);
        let _test_passphrase = ScopedEnvVar::remove("EFFIGY_TEST_SECRETS_PASSPHRASE");
        let _public_passphrase = ScopedEnvVar::remove("EFFIGY_SECRET_PASSPHRASE");
        let _internal_passphrase = ScopedEnvVar::remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE");
        crate::runner::secret_session::forget_session_passphrase_for_tests();
        let runtime = resolve_container_secret_runtime(&root, &test_runtime_files_policy(), false)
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
            let root = temp_repo("container-secret-restricted");
            write_optional_only_container_manifest(&root);
            write_dev_key_vault(&root, &[("openai_api_key", "sk-dev-value")]);
            let _test_passphrase = ScopedEnvVar::remove("EFFIGY_TEST_SECRETS_PASSPHRASE");
            let _public_passphrase = ScopedEnvVar::remove("EFFIGY_SECRET_PASSPHRASE");
            let _internal_passphrase = ScopedEnvVar::remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE");
            let _ci = ScopedEnvVar::remove("CI");
            let _isolated =
                ScopedEnvVar::remove(effigy_context::EXTERNAL_TASK_SOURCE_ISOLATION_ENV_NAME);
            let _restricted = ScopedEnvVar::set(variable, "1");
            crate::runner::secret_session::forget_session_passphrase_for_tests();
            let runtime =
                resolve_container_secret_runtime(&root, &test_runtime_files_policy(), false)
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
        let root = temp_repo("container-secret-unstored");
        write_optional_only_container_manifest(&root);
        write_test_vault(&root, "vault-passphrase", &[("unrelated", "hidden")]);
        let _env = ScopedEnvVar::set("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase");

        let runtime = resolve_container_secret_runtime(&root, &test_runtime_files_policy(), false)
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
    fn container_secret_runtime_env_path_skips_non_runtime_file_delivery() {
        let mut policy = test_runtime_files_policy();
        policy.secret_delivery = ManifestContainerSecretDelivery::ComposeEnv;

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
            delivery: ManifestContainerSecretDelivery::RuntimeFiles,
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
            excluded_env: Default::default(),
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
            delivery: ManifestContainerSecretDelivery::RuntimeFiles,
            env: Vec::new(),
            warnings: Vec::new(),
            excluded_env: Default::default(),
        };
        assert!(changed_runtime_secret_keys(None, &empty).is_empty());
        assert!(runtime_secret_refresh_warnings(&policy, "/run/effigy/secrets", &[]).is_empty());
    }

    /// A `dev` session that borrows a stack a direct `container up` started
    /// writes the keys it resolved into the running service's runtime files and
    /// reports the change once; the next apply of the same values is silent and
    /// nothing is carried between applies (effigy#1036, planner ruling
    /// 9b1019a7).
    #[test]
    fn a_reused_running_service_receives_the_resolved_keys_and_warns_once() {
        let _test = crate::contract_test_support::lock_test();
        let fixture = RunningServiceFixture::new("reused-runtime-files");
        let policy = fixture.policy();
        let runtime_dir = fixture.runtime_dir();
        assert_eq!(
            policy.secret_delivery,
            ManifestContainerSecretDelivery::RuntimeFiles
        );
        assert_eq!(
            policy.secret_runtime_dir.as_deref(),
            Some(runtime_dir.as_str())
        );

        // The stack a direct `container up` started holds an unrelated key and
        // none of this session's optional ones.
        fs::write(
            format!("{runtime_dir}/runtime.json"),
            r#"{"OTHER_KEY":"other-value"}"#,
        )
        .expect("seed the reused service's runtime file");

        let runtime = ResolvedContainerSecretRuntime {
            delivery: ManifestContainerSecretDelivery::RuntimeFiles,
            env: vec![(
                "MAILCHIMP_API_KEY".to_owned(),
                SecretString::new("mc-session-value".to_owned()),
            )],
            warnings: Vec::new(),
            excluded_env: Default::default(),
        };

        let binding = crate::runner::container_runtime_prep::ensure_primary_service_binding(
            &fixture.repo_root,
            &policy,
            None,
        )
        .expect("the running service binds");
        let mut generated = policy.clone();
        generated.compose_source = EffectiveComposeSource::Generated;
        assert!(materialize_container_secret_runtime(
            &fixture.repo_root,
            &generated,
            &runtime,
            &binding
        )
        .expect("generated stacks skip exec delivery")
        .is_empty());
        assert_eq!(
            fs::read_to_string(format!("{runtime_dir}/runtime.json")).unwrap(),
            r#"{"OTHER_KEY":"other-value"}"#
        );
        let warnings =
            materialize_container_secret_runtime(&fixture.repo_root, &policy, &runtime, &binding)
                .expect("the reused service receives the delivery");

        let delivered = fs::read_to_string(format!("{runtime_dir}/runtime.json"))
            .expect("the service's runtime file");
        assert!(
            delivered.contains("MAILCHIMP_API_KEY"),
            "the reused service received the session's key: {delivered}"
        );
        let env_file =
            fs::read_to_string(format!("{runtime_dir}/runtime.env")).expect("runtime env file");
        assert!(env_file.contains("MAILCHIMP_API_KEY="), "{env_file}");

        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("MAILCHIMP_API_KEY"), "{}", warnings[0]);
        assert!(
            warnings[0]
                .contains("a service that reads it only at startup needs its process restarted"),
            "a startup-only reader is told the fact, not a remedy: {}",
            warnings[0]
        );
        assert!(
            !warnings[0].contains("stop the stack") && !warnings[0].contains("effigy container"),
            "the warning prescribes nothing: {}",
            warnings[0]
        );
        assert!(
            !warnings[0].contains("mc-session-value"),
            "a warning never carries a value: {}",
            warnings[0]
        );

        // A later apply of the same values says nothing: the file it replaces
        // already carries them.
        let again =
            materialize_container_secret_runtime(&fixture.repo_root, &policy, &runtime, &binding)
                .expect("the same delivery again");
        assert!(again.is_empty(), "{again:?}");

        // Nothing about the warning is carried between applies: no state file,
        // no record directory.
        assert!(
            !fixture
                .repo_root
                .join(".effigy/runtime/container-secrets")
                .exists(),
            "the delivery keeps no state across applies"
        );
    }

    #[test]
    fn direct_runtime_file_reuse_checks_the_guest_files_even_with_no_delivery() {
        let _test = crate::contract_test_support::lock_test();
        let fixture = RunningServiceFixture::new("direct-narrowed-runtime-files");
        let policy = fixture.policy();
        let dir = PathBuf::from(fixture.runtime_dir());
        fs::write(dir.join("runtime.env"), "JWT='synthetic-value'\n").unwrap();
        fs::write(dir.join("runtime.json"), r#"{"JWT":"synthetic-value"}"#).unwrap();
        fs::write(dir.join("unrelated"), "keep").unwrap();
        let binding = crate::runner::container_runtime_prep::ensure_primary_service_binding(
            &fixture.repo_root,
            &policy,
            None,
        )
        .unwrap();
        let mut runtime = ResolvedContainerSecretRuntime::delivered(
            policy.secret_delivery,
            Vec::new(),
            Vec::new(),
        );
        runtime.excluded_env.insert("JWT".into());
        let error =
            materialize_container_secret_runtime(&fixture.repo_root, &policy, &runtime, &binding)
                .unwrap_err()
                .to_string();
        assert!(
            error.contains("cannot safely reuse secret runtime files"),
            "{error}"
        );
        assert!(!error.contains("synthetic-value"), "{error}");
        assert_eq!(
            fs::read_to_string(dir.join("runtime.env")).unwrap(),
            "JWT='synthetic-value'\n"
        );
        assert_eq!(fs::read_to_string(dir.join("unrelated")).unwrap(), "keep");
        fs::remove_file(dir.join("runtime.env")).unwrap();
        fs::remove_file(dir.join("runtime.json")).unwrap();
        assert!(materialize_container_secret_runtime(
            &fixture.repo_root,
            &policy,
            &runtime,
            &binding
        )
        .unwrap()
        .is_empty());
        let root = fixture.repo_root.parent().unwrap().to_path_buf();
        drop(fixture);
        fs::remove_dir_all(root).unwrap();
    }

    /// A running container this checkout owns, with a docker that proves the
    /// inventory and an exec that runs against the fixture on disk.
    struct RunningServiceFixture {
        repo_root: PathBuf,
        runtime_dir: String,
        _env: crate::contract_test_support::EnvGuard,
    }

    impl RunningServiceFixture {
        fn new(name: &str) -> Self {
            let root = temp_repo(name);
            let repo_root = root.join("repo");
            fs::create_dir_all(&repo_root).expect("mkdir repo");
            let runtime_dir = root.join("container/secrets");
            fs::create_dir_all(&runtime_dir).expect("mkdir container runtime dir");
            fs::write(
                repo_root.join("effigy.toml"),
                format!(
                    r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.mailchimp_api_key]
required = false
targets = ["containers"]

[containers]
default = "web"

[containers.web]
compose_file = "docker-compose.yml"
primary_service = "app"
project_name = "started-web"
working_dir = "/workspace"

[containers.web.secrets]
delivery = "runtime-files"
runtime_dir = "{runtime}"
"#,
                    runtime = runtime_dir.display()
                ),
            )
            .expect("write manifest");
            fs::write(
                repo_root.join("docker-compose.yml"),
                "services:
  app:
    image: alpine:latest
",
            )
            .expect("write compose");

            let bin = root.join("bin");
            fs::create_dir_all(&bin).expect("mkdir bin");
            let log = root.join("docker.log");
            let docker = bin.join("docker");
            fs::write(
                &docker,
                r#"#!/bin/sh
printf '%s
' "$*" >> "$EFFIGY_TEST_DOCKER_LOG"
for arg in "$@"; do
  if [ "$arg" = "--format" ]; then
    printf '%s	Up 1 minute		%s	%s	app	False
' "$EFFIGY_TEST_CONTAINER" "$EFFIGY_TEST_PROJECT" "$EFFIGY_TEST_WORKDIR"
    exit 0
  fi
done
case "$1" in
  inspect)
    printf '[{"Id":"%s","Name":"/%s","State":{"Status":"running","Running":true,"ExitCode":0},"Config":{"Labels":{"com.docker.compose.project":"%s","com.docker.compose.service":"app","com.docker.compose.oneoff":"False","com.docker.compose.project.working_dir":"%s"}},"Mounts":[],"NetworkSettings":{"Ports":{}}}]
' "$EFFIGY_TEST_ID" "$EFFIGY_TEST_CONTAINER" "$EFFIGY_TEST_PROJECT" "$EFFIGY_TEST_WORKDIR"
    exit 0
    ;;
esac
# The exec part of a compose invocation runs on this host, against the
# fixture's own files: a delivered runtime file really lands on disk.
while [ $# -gt 0 ]; do
  case "$1" in
    -f|-p|-e|--env) shift 2 ;;
    -T|-i|-t) shift ;;
    exec) shift; break ;;
    *) shift ;;
  esac
done
while [ $# -gt 0 ]; do
  case "$1" in
    -T|-i|-t|--) shift ;;
    -w|--workdir|-u|--user) shift 2 ;;
    *) break ;;
  esac
done
shift || exit 1
if [ "$1" = sh ] && [ "$2" = -lc ]; then
  cmd="$3"
  case "$cmd" in
    *chown*)
      # The image's workspace user is `dev`; on this host the fixture runs as
      # the login user, so the one name is mapped the way the container would
      # resolve it.
      cmd=$(printf '%s' "$cmd" | sed "s/dev/$EFFIGY_FAKE_WORKSPACE_USER/g")
      ;;
  esac
  sh -lc "$cmd"
  exit $?
fi
exit 1
"#,
            )
            .expect("write fake docker");
            let colima = bin.join("colima");
            fs::write(
                &colima,
                "#!/bin/sh
case \"$1\" in status) echo 'status: Running';; esac
exit 0
",
            )
            .expect("write fake colima");
            for program in [&docker, &colima] {
                let mut perms = fs::metadata(program).expect("stat fake").permissions();
                use std::os::unix::fs::PermissionsExt;
                perms.set_mode(0o755);
                fs::set_permissions(program, perms).expect("chmod fake");
            }

            let home = root.join("home");
            fs::create_dir_all(&home).expect("mkdir fake home");
            let env = crate::contract_test_support::EnvGuard::set_many(&[
                ("PATH", Some(format!("{}:/bin:/usr/bin", bin.display()))),
                ("HOME", Some(home.display().to_string())),
                ("DOCKER_HOST", Some("tcp://127.0.0.1:1".to_owned())),
                ("EFFIGY_COMPOSE_BACKEND", Some("docker".to_owned())),
                (
                    "EFFIGY_TEST_CONTAINERS_HOME",
                    Some(root.join(".effigy").display().to_string()),
                ),
                ("EFFIGY_TEST_DOCKER_LOG", Some(log.display().to_string())),
                ("EFFIGY_TEST_ID", Some("c".repeat(64))),
                (
                    "EFFIGY_TEST_CONTAINER",
                    Some("started-web-app-1".to_owned()),
                ),
                ("EFFIGY_TEST_PROJECT", Some("started-web".to_owned())),
                ("EFFIGY_TEST_WORKDIR", Some(repo_root.display().to_string())),
                ("EFFIGY_FAKE_WORKSPACE_USER", Some(current_user())),
            ]);
            Self {
                repo_root,
                runtime_dir: runtime_dir.display().to_string(),
                _env: env,
            }
        }

        fn policy(&self) -> EffectiveContainerPolicy {
            let mut policy =
                crate::runner::test_support::load_fixture_policy(&self.repo_root, None)
                    .expect("fixture policy");
            policy.compose_source = EffectiveComposeSource::Direct;
            policy
        }

        fn runtime_dir(&self) -> String {
            self.runtime_dir.clone()
        }
    }

    /// The login user owns this test process, so the fake container's `chown`
    /// to the workspace user is the same owner and needs no privilege.
    fn current_user() -> String {
        std::process::Command::new("id")
            .arg("-un")
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "dev".to_owned())
    }

    fn temp_repo(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "effigy-container-secret-env-{name}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        fs::create_dir_all(&root).expect("mkdir");
        root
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
            secret_delivery: ManifestContainerSecretDelivery::RuntimeFiles,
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
