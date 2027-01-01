//! The one owner of the secrets a task run delivers: which declared keys a
//! direct-shell run injects, the vault read and upgrade, and the redaction of
//! delivered values. The standard, sequence, managed and reserved-shell routes
//! all ask this module. A task's vault declarations and relative vault file
//! belong to its selected catalog; an external skill source keeps the consumer
//! root.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use effigy_cli::{SecretsArgs, SecretsSubcommand};
use effigy_containers::EffectiveContainerPolicy;
use effigy_env::secret::SecretString;
use effigy_manifest::{
    secret_env_name, ManifestManagedRun, ManifestManagedRunStep, ManifestRunStepLeaf,
    ManifestSecretTarget, ManifestSecretsBackend, ManifestTaskSecretsMode, TaskSelection,
};
use effigy_secrets::{SecretValue, VaultPlaintextPayload};

use crate::runner::error::RunnerError;
use crate::runner::execute::preflight::ExecutionPreflight;
use crate::runner::manifest::{load_task_manifest, TASK_MANIFEST_FILE};
use crate::runner::secret_vault::{
    begin_vault_write, read_effigy_vault_for_local_dev_state,
    read_effigy_vault_payload_for_local_dev, read_effigy_vault_payload_with_local_dev_key,
    resolve_shared_effigy_vault_path, vault_file_exists, write_effigy_vault_payload,
    LocalDevVaultRead,
};
use crate::runner::secrets_command::{
    decrypt_vault_with_progress, run_configured_vault_generate_task,
};

pub(in crate::runner) fn resolve_standard_task_secrets(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
) -> Result<Vec<(String, SecretString)>, RunnerError> {
    if !task_uses_direct_shell(selection.task.run.as_ref()) {
        return Ok(Vec::new());
    }
    resolve_task_secret_env(
        preflight.task_execution_root(&selection.catalog.catalog_root),
        &preflight.secret_targets,
        selection.task,
        matches!(
            selection.task.secrets,
            Some(ManifestTaskSecretsMode::Required)
        ),
        preflight.selector.task_name == "dev",
    )
}

/// A command runs its own shell unless it names another task instead.
fn direct_shell(command: &str) -> bool {
    command
        .strip_prefix("task:")
        .map(str::trim)
        .is_none_or(str::is_empty)
}

fn task_uses_direct_shell(run: Option<&ManifestManagedRun>) -> bool {
    match run {
        Some(ManifestManagedRun::Command(command)) => direct_shell(command),
        Some(ManifestManagedRun::Sequence(steps)) => steps
            .iter()
            .flat_map(ManifestManagedRunStep::leaves)
            .any(leaf_uses_direct_shell),
        None => false,
    }
}

fn leaf_uses_direct_shell(leaf: ManifestRunStepLeaf<'_>) -> bool {
    match leaf {
        ManifestRunStepLeaf::Command(command) => direct_shell(command),
        ManifestRunStepLeaf::Step(table) => table.run.is_some(),
    }
}

fn referenced_task_secret_env_names(task: &effigy_manifest::ManifestTask) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if let Some(run) = task.run.as_ref() {
        collect_task_secret_env_names_from_run(run, &mut names);
    }
    names
}

fn collect_task_secret_env_names_from_run(run: &ManifestManagedRun, names: &mut BTreeSet<String>) {
    match run {
        ManifestManagedRun::Command(command) => {
            collect_task_secret_env_names_from_shell(command, names);
        }
        ManifestManagedRun::Sequence(steps) => {
            for step in steps {
                // A group's own environment sits beside its members'.
                if let ManifestManagedRunStep::Parallel(group) = step {
                    collect_task_secret_env_names_from_step_env(group.env.as_ref(), names);
                }
                for leaf in step.leaves() {
                    match leaf {
                        ManifestRunStepLeaf::Command(command) => {
                            collect_task_secret_env_names_from_shell(command, names);
                        }
                        ManifestRunStepLeaf::Step(table) => {
                            if let Some(run) = table.run.as_deref() {
                                collect_task_secret_env_names_from_shell(run, names);
                            }
                            collect_task_secret_env_names_from_step_env(table.env.as_ref(), names);
                        }
                    }
                }
            }
        }
    }
}

fn collect_task_secret_env_names_from_step_env(
    env: Option<&effigy_manifest::ManifestRunStepEnv>,
    names: &mut BTreeSet<String>,
) {
    if let Some(effigy_manifest::ManifestRunStepEnv::Inline(env)) = env {
        names.extend(env.keys().cloned());
    }
}

/// The `$NAME` and `${NAME}` references a shell command names. Braced names
/// keep what sits between the braces (`${1}` included); an unbraced one must
/// start like a shell variable.
fn collect_task_secret_env_names_from_shell(command: &str, names: &mut BTreeSet<String>) {
    let mut rest = command;
    while let Some(dollar) = rest.find('$') {
        rest = &rest[dollar + 1..];
        let braced = rest.starts_with('{');
        let body = rest.strip_prefix('{').unwrap_or(rest);
        let end = body
            .find(|character: char| !(character == '_' || character.is_ascii_alphanumeric()))
            .unwrap_or(body.len());
        let name = &body[..end];
        let named = if braced {
            !name.is_empty() && body[end..].starts_with('}')
        } else {
            name.starts_with(|character: char| character == '_' || character.is_ascii_alphabetic())
        };
        if named {
            names.insert(name.to_owned());
        }
        rest = &body[end..];
    }
}

pub(in crate::runner) fn resolve_task_secret_env(
    repo_root: &Path,
    extra_targets: &[String],
    task: &effigy_manifest::ManifestTask,
    eager_load: bool,
    local_dev: bool,
) -> Result<Vec<(String, SecretString)>, RunnerError> {
    if effigy_context::external_task_source_isolation_active() {
        // v1 external skill tasks run against the consumer root but never
        // inherit its declared secrets, so an isolated task command naming a
        // consumer secret resolves to nothing instead of the vault value.
        return Ok(Vec::new());
    }
    let manifest = load_task_manifest(&repo_root.join(TASK_MANIFEST_FILE))?;
    let Some(secrets) = manifest.secrets.as_ref() else {
        return Ok(Vec::new());
    };
    let targets = task_secret_targets(extra_targets)?;
    let requested_env_names = referenced_task_secret_env_names(task);
    if requested_env_names.is_empty() && !eager_load {
        return Ok(Vec::new());
    }
    let task_keys = secrets
        .keys
        .iter()
        .filter(|(name, key)| {
            key.targets.iter().any(|target| targets.contains(target))
                && (eager_load || requested_env_names.contains(&secret_env_name(name)))
        })
        .collect::<Vec<_>>();
    if task_keys.is_empty() {
        return Ok(Vec::new());
    }

    let required_names = task_keys
        .iter()
        .filter(|(_, key)| key.required)
        .map(|(name, _)| (*name).clone())
        .collect::<Vec<_>>();
    if !matches!(secrets.backend, Some(ManifestSecretsBackend::EffigyVault)) {
        if required_names.is_empty() {
            return Ok(Vec::new());
        }
        return Err(RunnerError::task_invocation(
            "required task secrets need `[secrets].backend = \"effigy-vault\"`\nnext: set `backend = \"effigy-vault\"` under `[secrets]` in `effigy.toml`",
        ));
    }

    let vault_path = resolve_shared_effigy_vault_path(repo_root, secrets, "task secret injection")?;
    if !vault_file_exists(&vault_path)? {
        if required_names.is_empty() {
            return Ok(Vec::new());
        }
        if eager_load && has_configured_vault_generate_hook(secrets) {
            crate::runner::run_command(effigy_cli::Command::Secrets(SecretsArgs {
                subcommand: SecretsSubcommand::Init { if_missing: false },
                repo_override: Some(repo_root.to_path_buf()),
                output_json: false,
            }))?;
        }
        if !vault_file_exists(&vault_path)? {
            return Err(missing_task_vault_error(&required_names, &vault_path));
        }
    }

    let mut used_local_dev_key = false;
    let mut payload = if local_dev {
        // Only a legacy vault that never had a local-dev payload upgrades on
        // `effigy dev`. A locked vault (local-dev payload present, key file
        // absent) stays locked and asks for a session passphrase without
        // writing a key file.
        match read_effigy_vault_for_local_dev_state(&vault_path)? {
            LocalDevVaultRead::Unlocked(payload) => {
                used_local_dev_key = true;
                payload
            }
            LocalDevVaultRead::Legacy => {
                let Some(passphrase) =
                    read_local_dev_upgrade_passphrase(required_names.is_empty())?
                else {
                    return Ok(Vec::new());
                };
                let write = begin_vault_write(&vault_path)?;
                let payload = decrypt_vault_with_progress(&vault_path, passphrase.expose())?;
                write_effigy_vault_payload(&write, &payload, passphrase.expose())?;
                used_local_dev_key = true;
                payload
            }
            LocalDevVaultRead::Locked => {
                let Some(passphrase) =
                    read_task_secret_passphrase(&vault_path, required_names.is_empty())?
                else {
                    return Ok(Vec::new());
                };
                decrypt_vault_with_progress(&vault_path, passphrase.expose())?
            }
        }
    } else {
        let Some(passphrase) = read_task_secret_passphrase(&vault_path, required_names.is_empty())?
        else {
            return Ok(Vec::new());
        };
        decrypt_vault_with_progress(&vault_path, passphrase.expose())?
    };

    let mut missing_required =
        task_required_secret_names_missing_from_payload(&payload, &task_keys);
    if !missing_required.is_empty()
        && eager_load
        && run_configured_vault_generate_task(repo_root, Some(secrets))?
    {
        payload = if used_local_dev_key {
            read_effigy_vault_payload_for_local_dev(&vault_path)?
        } else {
            let Some(passphrase) = read_task_secret_passphrase(&vault_path, false)? else {
                unreachable!("required task secret generation needs an unlock passphrase")
            };
            decrypt_vault_with_progress(&vault_path, passphrase.expose())?
        };
        missing_required = task_required_secret_names_missing_from_payload(&payload, &task_keys);
    }

    let injected = task_keys
        .iter()
        .filter_map(|(name, _)| {
            payload.records.get(name.as_str()).map(|record| {
                (
                    secret_env_name(name),
                    SecretString::new(record.value.expose().to_owned()),
                )
            })
        })
        .collect::<Vec<_>>();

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
            "required task secret(s) missing from the vault: {}\nnext: {next}",
            missing_required.join(", ")
        )));
    }

    Ok(injected)
}

/// The values a host process that declares `secrets = "required"` receives: the
/// same keys, from the same vault, as a task that does (contract 032).
///
/// A resolved `dev` session opens the vault with its local-dev key when that
/// key reads it. Otherwise the held, sealed or typed passphrase answers, and
/// this path never mints a key: only the existing `dev` and `unlock` routes do.
pub(in crate::runner) fn resolve_host_process_secrets(
    repo_root: &Path,
) -> Result<Vec<(String, SecretString)>, RunnerError> {
    let local_dev = crate::runner::secret_session::local_dev_secret_access_active()
        && managed_session_vault_path(repo_root)?
            .is_none_or(|vault_path| local_dev_key_opens(&vault_path));
    resolve_task_secret_env(
        repo_root,
        &[],
        &effigy_manifest::ManifestTask::default(),
        true,
        local_dev,
    )
}

/// Whether the vault opens with the local-dev key this machine already holds.
fn local_dev_key_opens(vault_path: &Path) -> bool {
    matches!(
        read_effigy_vault_payload_with_local_dev_key(vault_path),
        Ok(Some(_))
    )
}

/// The declared task secrets this environment's host processes ask for,
/// resolved with the access this invocation holds. Empty, without a vault read
/// or a prompt, when none of them declares `secrets = "required"`.
pub(in crate::runner) fn resolve_declared_host_process_secrets(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Vec<(String, SecretString)>, RunnerError> {
    if !policy
        .host_processes
        .iter()
        .any(|process| process.secrets_required)
    {
        return Ok(Vec::new());
    }
    resolve_host_process_secrets(repo_root)
}

/// Whether a `dev` session's local-dev key is all the access these host
/// processes need: one declares secrets, the key opens the vault, and none is
/// an `effigy` command, which takes the session's passphrase instead.
pub(in crate::runner) fn local_dev_key_is_enough(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<bool, RunnerError> {
    let processes = &policy.host_processes;
    if !crate::runner::secret_session::local_dev_secret_access_active()
        || !processes.iter().any(|process| process.secrets_required)
        || processes.iter().any(|process| {
            crate::runner::secret_session::direct_effigy_arguments(&process.run).is_some()
        })
    {
        return Ok(false);
    }
    Ok(managed_session_vault_path(repo_root)?
        .is_some_and(|vault_path| local_dev_key_opens(&vault_path)))
}

fn task_required_secret_names_missing_from_payload(
    payload: &VaultPlaintextPayload,
    task_keys: &[(&String, &effigy_manifest::ManifestSecretKeyConfig)],
) -> Vec<String> {
    task_keys
        .iter()
        .filter(|(name, key)| key.required && !payload.records.contains_key(name.as_str()))
        .map(|(name, _)| (*name).clone())
        .collect()
}

fn task_secret_targets(extra_targets: &[String]) -> Result<Vec<ManifestSecretTarget>, RunnerError> {
    let mut targets = vec![ManifestSecretTarget::Tasks];
    for target in extra_targets {
        let target = match target.as_str() {
            "tasks" => ManifestSecretTarget::Tasks,
            "containers" => ManifestSecretTarget::Containers,
            "rhai" => ManifestSecretTarget::Rhai,
            "deploy" => ManifestSecretTarget::Deploy,
            "artifacts" => ManifestSecretTarget::Artifacts,
            other => {
                return Err(RunnerError::task_invocation(format!(
                    "unknown execution secret target `{other}`"
                )));
            }
        };
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    Ok(targets)
}

/// The built-in vault this checkout declares and has on disk, which a managed
/// session resolves before any front end renders (032, Q-007).
pub(in crate::runner) fn managed_session_vault_path(
    repo_root: &Path,
) -> Result<Option<PathBuf>, RunnerError> {
    let manifest = load_task_manifest(&repo_root.join(TASK_MANIFEST_FILE))?;
    let Some(secrets) = manifest.secrets.as_ref() else {
        return Ok(None);
    };
    if !matches!(secrets.backend, Some(ManifestSecretsBackend::EffigyVault)) {
        return Ok(None);
    }
    let vault_path =
        resolve_shared_effigy_vault_path(repo_root, secrets, "managed session secret access")?;
    Ok(vault_file_exists(&vault_path)?.then_some(vault_path))
}

fn has_configured_vault_generate_hook(secrets: &effigy_manifest::ManifestSecretsConfig) -> bool {
    secrets
        .vault
        .as_ref()
        .and_then(|vault| vault.generate.as_ref())
        .is_some_and(|generate| {
            generate.run.is_some() || generate.task.is_some() || generate.rhai.is_some()
        })
}

fn missing_task_vault_error(required_names: &[String], vault_path: &Path) -> RunnerError {
    RunnerError::task_invocation(format!(
        "required task secrets ({}) are declared, but the vault is missing\nvault: {}\nnext: run `effigy secrets init` and add each key with `effigy secrets set <KEY>`",
        required_names.join(", "),
        vault_path.display()
    ))
}

/// Whether this task's preflight can run the manifest's declared
/// `[secrets.vault].generate` hook. The hook is not in the task's `run`, so
/// `classify_tree` cannot see it; resolving that join before admission keeps
/// its effects inside the tree class (contract 052 §3.1).
pub(in crate::runner) fn startup_can_run_vault_generate_hook(
    preflight: &ExecutionPreflight,
    selection: &TaskSelection<'_>,
) -> Result<bool, RunnerError> {
    if effigy_context::external_task_source_isolation_active()
        || !matches!(
            selection.task.secrets,
            Some(ManifestTaskSecretsMode::Required)
        )
        || !task_uses_direct_shell(selection.task.run.as_ref())
    {
        return Ok(false);
    }
    let manifest = load_task_manifest(
        &preflight
            .task_execution_root(&selection.catalog.catalog_root)
            .join(TASK_MANIFEST_FILE),
    )?;
    let Some(secrets) = manifest.secrets.as_ref() else {
        return Ok(false);
    };
    if !matches!(secrets.backend, Some(ManifestSecretsBackend::EffigyVault))
        || !has_configured_vault_generate_hook(secrets)
    {
        return Ok(false);
    }
    let targets = task_secret_targets(&preflight.secret_targets)?;
    Ok(secrets
        .keys
        .values()
        .any(|key| key.targets.iter().any(|target| targets.contains(target))))
}

fn read_task_secret_passphrase(
    vault_path: &Path,
    optional_only: bool,
) -> Result<Option<SecretValue>, RunnerError> {
    crate::runner::secret_session::read_vault_passphrase(
        vault_path,
        optional_only,
        "Vault passphrase: ",
        "task secrets require an unlocked vault passphrase and secret input requires an interactive TTY\nnext: run `effigy secrets unlock` at a terminal, or set `EFFIGY_SECRET_PASSPHRASE` for the invocation",
    )
}

fn read_local_dev_upgrade_passphrase(
    optional_only: bool,
) -> Result<Option<SecretValue>, RunnerError> {
    crate::runner::secret_session::read_local_dev_upgrade_passphrase(
        optional_only,
        "Vault passphrase (one-time local-dev setup): ",
        "local-dev secrets need one passphrase unlock to create the unattended dev key, and secret input requires an interactive TTY\nnext: run `effigy secrets unlock` or `effigy dev` at an interactive terminal, or set `EFFIGY_SECRET_PASSPHRASE` for the invocation",
    )
}

pub(in crate::runner) fn redact_task_secret_values(
    input: &str,
    secret_env: Option<&[(&str, &SecretString)]>,
) -> String {
    let mut redacted = input.to_owned();
    for (_, secret) in secret_env.unwrap_or_default() {
        if !secret.expose().is_empty() {
            redacted = redacted.replace(secret.expose(), "[REDACTED]");
        }
    }
    redacted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(command: &str) -> Vec<String> {
        let mut names = BTreeSet::new();
        collect_task_secret_env_names_from_shell(command, &mut names);
        names.into_iter().collect()
    }

    /// The shell scanner reads both spellings, keeps the braced form's
    /// contents as written, and names nothing for a bare or unterminated
    /// reference.
    #[test]
    fn a_shell_command_names_every_secret_variable_it_references() {
        assert_eq!(names("printf %s \"$TOKEN\""), ["TOKEN"]);
        assert_eq!(names("printf %s \"${TOKEN}\""), ["TOKEN"]);
        assert_eq!(names("$A-$B ${C} $1 ${1} $${D}"), ["1", "A", "B", "C", "D"]);
        assert!(names("${TOKEN $ ${} $").is_empty());
        // A reference after an unterminated brace is still read.
        assert_eq!(names("${A$B"), ["B"]);
    }

    #[test]
    fn non_eager_and_dev_tasks_report_missing_vault_before_unlock_guidance() {
        let fixture = effigy_test_support::Fixture::workspace("task-secrets-missing-")
            .expect("fixture workspace");
        let root = fixture.path();
        std::fs::write(
            root.join("effigy.toml"),
            r#"
[secrets]
backend = "effigy-vault"
[secrets.vault]
path = ".effigy/secrets/local.vault"
[secrets.keys.api_token]
required = true
targets = ["tasks"]
[secrets.keys.opt_token]
required = false
targets = ["tasks"]
"#,
        )
        .expect("write manifest");
        let required_task = effigy_manifest::ManifestTask {
            run: Some(ManifestManagedRun::Command(
                "printf %s \"$API_TOKEN\"".to_owned(),
            )),
            ..Default::default()
        };
        let optional_task = effigy_manifest::ManifestTask {
            run: Some(ManifestManagedRun::Command(
                "printf %s \"$OPT_TOKEN\"".to_owned(),
            )),
            ..Default::default()
        };

        for local_dev in [false, true] {
            let error = resolve_task_secret_env(root, &[], &required_task, false, local_dev)
                .expect_err("missing vault with required key must refuse");
            let message = error.to_string();
            assert!(message.contains("the vault is missing"), "{message}");
            assert!(message.contains("effigy secrets init"), "{message}");
            assert!(!message.contains("effigy secrets unlock"), "{message}");

            let optional = resolve_task_secret_env(root, &[], &optional_task, false, local_dev)
                .expect("missing vault with optional-only key must succeed");
            assert!(optional.is_empty());
        }
        assert!(!root.join(".effigy/secrets/local.vault").exists());
    }

    #[test]
    fn non_not_found_vault_io_errors_are_not_treated_as_missing() {
        let fixture = effigy_test_support::Fixture::workspace("task-secrets-io-error-")
            .expect("fixture workspace");
        let root = fixture.path();
        std::fs::write(
            root.join("effigy.toml"),
            r#"
[secrets]
backend = "effigy-vault"
[secrets.vault]
path = ".effigy/secrets/local.vault"
[secrets.keys.opt_token]
required = false
targets = ["tasks"]
"#,
        )
        .expect("write manifest");
        // Place a regular file at `.effigy/secrets` so inspecting
        // `.effigy/secrets/local.vault` fails with `NotADirectory`, not `NotFound`.
        std::fs::create_dir_all(root.join(".effigy")).expect("mkdir .effigy");
        std::fs::write(root.join(".effigy/secrets"), b"not-a-directory").expect("write blocker");

        let optional_task = effigy_manifest::ManifestTask {
            run: Some(ManifestManagedRun::Command(
                "printf %s \"$OPT_TOKEN\"".to_owned(),
            )),
            ..Default::default()
        };
        let task_err = resolve_task_secret_env(root, &[], &optional_task, false, false)
            .expect_err("NotADirectory must not be treated as missing");
        assert!(
            task_err.to_string().contains("could not inspect the vault"),
            "{task_err}"
        );

        let managed_err = managed_session_vault_path(root)
            .expect_err("managed_session_vault_path must surface IO errors");
        assert!(
            managed_err
                .to_string()
                .contains("could not inspect the vault"),
            "{managed_err}"
        );
    }
}
