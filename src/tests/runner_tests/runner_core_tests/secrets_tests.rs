use crate::runner::run_command;
use crate::runner::tests::prelude::{
    parse_json_output_with_schema_version, temp_workspace, write_root_manifest, EnvGuard,
};
use crate::runner::RunnerError;
use effigy_cli::{Command, SecretsArgs, SecretsExportFormat, SecretsSubcommand};
use effigy_secrets::{
    local_dev_unlock_key_path, LocalDevUnlockKey, VaultEnvelope, VaultPlaintextPayload,
};
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

// ---- Shared setup -----------------------------------------------------------
//
// None of these helpers touches the passphrase environment: every test holds
// its own `secret_test_env*` guard, so a command that stops asking for a
// passphrase still fails the test that says it needs one.

/// Runs one `effigy secrets` subcommand against `root`.
fn secrets(
    root: &Path,
    subcommand: SecretsSubcommand,
    output_json: bool,
) -> Result<String, RunnerError> {
    run_command(Command::Secrets(SecretsArgs {
        subcommand,
        repo_override: Some(root.to_path_buf()),
        output_json,
    }))
}

fn secrets_ok(root: &Path, subcommand: SecretsSubcommand, output_json: bool) -> String {
    let label = format!("{subcommand:?}");
    secrets(root, subcommand, output_json)
        .unwrap_or_else(|error| panic!("secrets {label} should succeed: {error}"))
}

fn secrets_err(root: &Path, subcommand: SecretsSubcommand, output_json: bool) -> String {
    let label = format!("{subcommand:?}");
    match secrets(root, subcommand, output_json) {
        Ok(out) => panic!("secrets {label} should fail, printed: {out}"),
        Err(error) => error.to_string(),
    }
}

fn init(if_missing: bool) -> SecretsSubcommand {
    SecretsSubcommand::Init { if_missing }
}

fn name_of(name: &str) -> String {
    name.to_owned()
}

fn set_database_url() -> SecretsSubcommand {
    SecretsSubcommand::Set {
        name: name_of("database_url"),
    }
}

fn get_database_url() -> SecretsSubcommand {
    SecretsSubcommand::Get {
        name: name_of("database_url"),
    }
}

/// Creates the vault, then stores the value the caller's environment supplies
/// for `database_url`.
fn init_and_set(root: &Path) {
    secrets_ok(root, init(false), false);
    secrets_ok(root, set_database_url(), false);
}

/// The one export destination every export test uses.
const EXPORT_DESTINATION: &str = ".effigy/runtime/secrets/local.env";

fn export_local_env(root: &Path, output_json: bool) -> Result<String, RunnerError> {
    secrets(
        root,
        SecretsSubcommand::Export {
            format: SecretsExportFormat::Env,
            output: PathBuf::from(EXPORT_DESTINATION),
            yes: true,
        },
        output_json,
    )
}

fn vault_path(root: &Path) -> PathBuf {
    root.join(".effigy/secrets/local.vault")
}

fn read_test_vault(path: &Path) -> VaultEnvelope {
    effigy_secrets::storage::read_envelope(path).expect("read vault")
}

/// The value stored under `name`, read straight from the vault file with
/// `passphrase` and not through any command.
fn stored_value(root: &Path, passphrase: &str, name: &str) -> Option<String> {
    read_test_vault(&vault_path(root))
        .decrypt_with_passphrase(passphrase)
        .expect("decrypt")
        .records
        .get(name)
        .map(|record| record.value.expose().to_owned())
}

/// The one vault manifest: `vault_extra` adds lines to `[secrets.vault]` and
/// `rest` declares the keys (and anything else the test needs).
fn vault_manifest(vault_extra: &str, rest: &str) -> String {
    format!(
        "[secrets]\nbackend = \"effigy-vault\"\n\n[secrets.vault]\npath = \".effigy/secrets/local.vault\"\n{vault_extra}\n{rest}"
    )
}

const REQUIRED_DATABASE_URL: &str = r#"
[secrets.keys.database_url]
required = true
targets = ["tasks", "containers"]
description = "Postgres connection string"
"#;

fn declared_secrets_manifest() -> String {
    vault_manifest("", REQUIRED_DATABASE_URL)
}

/// A root that declares the standard vault and key.
fn declared_root(name: &str) -> PathBuf {
    let root = temp_workspace(name);
    write_root_manifest(&root, &declared_secrets_manifest());
    root
}

/// Writes a vault file that does not parse.
fn write_corrupt_vault(root: &Path, contents: &str) {
    let vault_path = vault_path(root);
    fs::create_dir_all(vault_path.parent().expect("vault parent")).expect("mkdir vault dir");
    fs::write(&vault_path, contents).expect("write corrupt vault");
}

fn secret_test_env(passphrase: &str, value: Option<&str>) -> EnvGuard {
    secret_test_env_with_new_passphrase(passphrase, value, None)
}

fn secret_test_env_with_new_passphrase(
    passphrase: &str,
    value: Option<&str>,
    new_passphrase: Option<&str>,
) -> EnvGuard {
    EnvGuard::set_many(&[
        (
            "EFFIGY_TEST_SECRETS_PASSPHRASE",
            Some(passphrase.to_owned()),
        ),
        ("EFFIGY_TEST_SECRETS_VALUE", value.map(str::to_owned)),
        (
            "EFFIGY_TEST_SECRETS_NEW_PASSPHRASE",
            new_passphrase.map(str::to_owned),
        ),
    ])
}

fn secret_test_env_clear() -> EnvGuard {
    // The guard holds the test lock, so no other test can cache a passphrase
    // between this clear and the caller's reads.
    let guard = EnvGuard::set_many(&[
        ("EFFIGY_TEST_SECRETS_PASSPHRASE", None),
        ("EFFIGY_INTERNAL_SECRET_PASSPHRASE", None),
        ("EFFIGY_SECRET_PASSPHRASE", None),
        ("EFFIGY_TEST_SECRETS_VALUE", None),
        ("EFFIGY_TEST_SECRETS_NEW_PASSPHRASE", None),
    ]);
    crate::runner::secret_session::forget_session_passphrase_for_tests();
    guard
}

/// Seeds `path` at mode 0644 so an export into it starts from a destination
/// that is readable beyond its owner.
#[cfg(unix)]
fn seed_export_destination(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().expect("destination parent")).expect("mkdir");
    fs::write(path, contents).expect("seed destination contents");
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).expect("seed destination mode");
}

#[cfg(unix)]
fn destination_mode(path: &Path) -> u32 {
    fs::metadata(path)
        .expect("destination exists")
        .permissions()
        .mode()
        & 0o777
}

// ---- Declarations, init and doctor -------------------------------------------

#[test]
fn secrets_doctor_json_treats_missing_section_as_ok() {
    let root = temp_workspace("secrets-doctor-missing");
    write_root_manifest(&root, "[tasks.dev]\nrun = \"printf ok\"\n");

    let out = secrets_ok(&root, SecretsSubcommand::Doctor, true);

    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["ok"].as_bool(), Some(true));
    assert_eq!(parsed["declared"].as_bool(), Some(false));
    assert_eq!(parsed["keys"].as_array().expect("keys array").len(), 0);
    assert_eq!(
        parsed["blockers"].as_array().expect("blockers array").len(),
        0
    );
}

#[test]
fn secrets_list_json_reports_declarations_without_values() {
    let root = declared_root("secrets-list-json");

    let out = secrets_ok(&root, SecretsSubcommand::List, true);

    assert!(
        !out.contains("postgres://secret-value"),
        "secrets list must not expose secret values"
    );
    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["ok"].as_bool(), Some(true));
    assert_eq!(parsed["declared"].as_bool(), Some(true));
    assert_eq!(parsed["backend"].as_str(), Some("effigy-vault"));
    assert_eq!(
        parsed["vault"]["path"].as_str(),
        Some(".effigy/secrets/local.vault")
    );
    assert!(parsed["vault"].get("identity").is_none());
    assert!(parsed["vault"].get("unlock").is_none());
    let keys = parsed["keys"].as_array().expect("keys array");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0]["name"].as_str(), Some("database_url"));
    assert_eq!(keys[0]["required"].as_bool(), Some(true));
    assert_eq!(
        keys[0]["targets"].as_array().expect("targets array")[0].as_str(),
        Some("tasks")
    );
}

#[test]
fn secrets_list_text_reports_names_not_values() {
    let root = declared_root("secrets-list-text");

    let out = secrets_ok(&root, SecretsSubcommand::List, false);

    assert!(out.contains("[secrets] declarations"));
    assert!(out.contains("- database_url: required; targets=tasks,containers"));
    assert!(!out.contains("postgres://secret-value"));
}

#[test]
fn secrets_doctor_blocks_missing_vault_config() {
    let root = temp_workspace("secrets-doctor-missing-vault");
    write_root_manifest(
        &root,
        r#"
[secrets]
backend = "effigy-vault"
"#,
    );

    let error = secrets_err(&root, SecretsSubcommand::Doctor, false);

    assert!(error.contains("`[secrets]` selects `effigy-vault` but `[secrets.vault]` is missing"));
}

#[test]
fn secrets_init_creates_empty_encrypted_vault() {
    let root = declared_root("secrets-init");
    let _env = secret_test_env("vault-passphrase", None);

    let out = secrets_ok(&root, init(false), true);

    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("init"));
    assert_eq!(parsed["changed"].as_bool(), Some(true));
    let vault_path = vault_path(&root);
    assert!(vault_path.exists());
    let envelope = read_test_vault(&vault_path);
    let decrypted = envelope
        .decrypt_with_passphrase("vault-passphrase")
        .expect("decrypt");
    assert!(decrypted.records.is_empty());
    let local_dev_key = LocalDevUnlockKey::from_bytes(
        fs::read(local_dev_unlock_key_path(&vault_path)).expect("read local-dev key"),
    )
    .expect("parse local-dev key");
    assert!(envelope
        .decrypt_with_local_dev_key(&local_dev_key)
        .expect("decrypt for local dev")
        .records
        .is_empty());
    #[cfg(unix)]
    assert_eq!(
        destination_mode(&local_dev_unlock_key_path(&vault_path)),
        0o600
    );
}

#[test]
fn secrets_init_non_tty_refusal_names_public_passphrase_environment_variable() {
    let root = declared_root("secrets-init-non-tty-refusal");
    let _env = EnvGuard::set_many(&[
        ("EFFIGY_MANAGED_PANE", None),
        ("EFFIGY_TEST_SECRETS_PASSPHRASE", None),
        ("EFFIGY_INTERNAL_SECRET_PASSPHRASE", None),
        ("EFFIGY_SECRET_PASSPHRASE", None),
    ]);
    crate::runner::secret_session::forget_session_passphrase_for_tests();
    assert!(
        !std::io::IsTerminal::is_terminal(&std::io::stdin()),
        "this test exercises the non-TTY refusal"
    );

    let message = secrets_err(&root, init(false), false);

    assert!(message.contains("EFFIGY_SECRET_PASSPHRASE"), "{message}");
    assert!(
        !message.contains("EFFIGY_TEST_SECRETS_PASSPHRASE"),
        "{message}"
    );
    assert!(
        !vault_path(&root).exists(),
        "refusal must not create a vault"
    );
    crate::runner::secret_session::forget_session_passphrase_for_tests();
}

#[test]
fn secrets_init_runs_configured_generate_task_when_present() {
    let root = temp_workspace("secrets-init-generate");
    fs::create_dir_all(root.join("scripts")).expect("mkdir scripts");
    fs::write(
        root.join("scripts/generate-dev-secrets.rhai"),
        r#"secrets::set("database_url", "postgres://secret-value");"#,
    )
    .expect("write generator script");
    write_root_manifest(
        &root,
        &vault_manifest(
            r#"generate = { rhai = "scripts/generate-dev-secrets.rhai", run_in = "host" }"#,
            "[secrets.keys.database_url]\nrequired = false\ntargets = [\"rhai\"]\n",
        ),
    );
    let _env = secret_test_env("vault-passphrase", None);

    let out = secrets_ok(&root, init(false), true);

    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("init"));
    assert_eq!(
        parsed["summary"].as_str(),
        Some("generated local vault via configured task")
    );
    assert_eq!(
        stored_value(&root, "vault-passphrase", "database_url").as_deref(),
        Some("postgres://secret-value")
    );
    let vault_path = vault_path(&root);
    let local_dev_key = LocalDevUnlockKey::from_bytes(
        fs::read(local_dev_unlock_key_path(&vault_path)).expect("read local-dev key"),
    )
    .expect("parse local-dev key");
    let local_dev = read_test_vault(&vault_path)
        .decrypt_with_local_dev_key(&local_dev_key)
        .expect("decrypt generated local-dev payload");
    assert_eq!(
        local_dev
            .records
            .get("database_url")
            .expect("local-dev record")
            .value
            .expose(),
        "postgres://secret-value"
    );
}

/// Without `--if-missing`, a missing vault is created as before.
#[test]
fn secrets_init_if_missing_creates_a_missing_vault() {
    let root = declared_root("secrets-init-if-missing-missing");
    let _env = secret_test_env("vault-passphrase", None);

    let out = secrets_ok(&root, init(true), true);

    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("init"));
    assert_eq!(parsed["changed"].as_bool(), Some(true));
    assert!(read_test_vault(&vault_path(&root))
        .decrypt_with_passphrase("vault-passphrase")
        .expect("decrypt")
        .records
        .is_empty());
}

/// A bootstrap rerun reports a valid existing vault as a no-op: it does not
/// modify, re-key or unlock it, and says so in text and `--json`.
#[test]
fn secrets_init_if_missing_is_a_no_op_for_an_existing_valid_vault() {
    let root = declared_root("secrets-init-if-missing-noop");
    let vault_path = vault_path(&root);
    {
        let _env = secret_test_env("vault-passphrase", None);
        secrets_ok(&root, init(false), false);
    }
    // No passphrase is available here on a non-TTY test: any attempt to open
    // the vault would fail, so a success proves the no-op never unlocks it.
    let _env = secret_test_env_clear();
    let before = fs::read(&vault_path).expect("read the vault before the rerun");

    let text = secrets_ok(&root, init(true), false);
    assert!(text.contains("status: vault already initialized"), "{text}");

    let json = secrets_ok(&root, init(true), true);
    let parsed = parse_json_output_with_schema_version(&json, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("init"));
    assert_eq!(parsed["changed"].as_bool(), Some(false));
    assert_eq!(
        parsed["summary"].as_str(),
        Some("vault already initialized")
    );

    let after = fs::read(&vault_path).expect("read the vault after the rerun");
    assert_eq!(before, after, "if-missing must not rewrite the vault");
    assert!(read_test_vault(&vault_path)
        .decrypt_with_passphrase("vault-passphrase")
        .is_ok());
}

/// Bare `secrets init` keeps its fail-closed refusal.
#[test]
fn secrets_init_still_refuses_an_existing_vault_without_if_missing() {
    let root = declared_root("secrets-init-existing-refusal");
    let vault_path = vault_path(&root);
    {
        let _env = secret_test_env("vault-passphrase", None);
        secrets_ok(&root, init(false), false);
    }
    let _env = secret_test_env_clear();
    let before = fs::read(&vault_path).expect("read the vault before the rerun");

    let error = secrets_err(&root, init(false), false);

    assert!(error.contains("secrets vault already exists at"), "{error}");
    assert_eq!(
        fs::read(&vault_path).expect("read the vault after the refusal"),
        before
    );
}

/// A broken vault is never mistaken for a cleanly initialized one.
#[test]
fn secrets_init_if_missing_refuses_a_corrupt_existing_vault() {
    let root = declared_root("secrets-init-if-missing-corrupt");
    write_corrupt_vault(&root, "{ not a vault");
    let _env = secret_test_env_clear();

    let error = secrets_err(&root, init(true), false);

    assert!(error.contains("is not valid"), "{error}");
    assert_eq!(
        fs::read_to_string(vault_path(&root)).expect("read the corrupt vault"),
        "{ not a vault"
    );
}

/// The process state a `[secrets.vault].generate` hook runs in: the reentrancy
/// flag is set and no passphrase is available.
fn generation_hook_env() -> EnvGuard {
    let guard = EnvGuard::set_many(&[
        (
            "EFFIGY_INTERNAL_TASK_SECRET_GENERATION_ACTIVE",
            Some("1".to_owned()),
        ),
        ("EFFIGY_TEST_SECRETS_PASSPHRASE", None),
        ("EFFIGY_INTERNAL_SECRET_PASSPHRASE", None),
        ("EFFIGY_SECRET_PASSPHRASE", None),
    ]);
    crate::runner::secret_session::forget_session_passphrase_for_tests();
    guard
}

/// A generate hook that reruns `secrets init --if-missing` gets the same
/// no-op contract as any other caller, not the bare-init shortcut.
#[test]
fn secrets_init_if_missing_in_a_generation_hook_is_a_no_op_for_a_valid_vault() {
    let root = declared_root("secrets-init-if-missing-hook-noop");
    {
        let _env = secret_test_env("vault-passphrase", None);
        secrets_ok(&root, init(false), false);
    }
    let _env = generation_hook_env();
    let before = fs::read(vault_path(&root)).expect("read the vault before the rerun");

    let json = secrets_ok(&root, init(true), true);

    let parsed = parse_json_output_with_schema_version(&json, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("init"));
    assert_eq!(parsed["changed"].as_bool(), Some(false));
    assert_eq!(
        parsed["summary"].as_str(),
        Some("vault already initialized")
    );
    assert_eq!(
        fs::read(vault_path(&root)).expect("read the vault after the rerun"),
        before
    );
}

/// The hook path keeps the fail-closed rule too: a broken vault is never
/// reported as initialized just because the reentrancy flag is set.
#[test]
fn secrets_init_if_missing_in_a_generation_hook_still_refuses_a_corrupt_vault() {
    let root = declared_root("secrets-init-if-missing-hook-corrupt");
    write_corrupt_vault(&root, "{ not a vault");
    let _env = generation_hook_env();

    let error = secrets_err(&root, init(true), false);

    assert!(error.contains("is not valid"), "{error}");
    assert_eq!(
        fs::read_to_string(vault_path(&root)).expect("read the corrupt vault"),
        "{ not a vault"
    );
}

// ---- Import, set, get and unset ----------------------------------------------

#[test]
fn secrets_import_creates_vault_from_dot_env_and_normalizes_keys() {
    let root = temp_workspace("secrets-import-create");
    write_root_manifest(
        &root,
        &vault_manifest(
            "",
            r#"
[secrets.keys.openai_api_key]
required = false
targets = ["containers"]

[secrets.keys.mailchimp_api_key]
required = false
targets = ["containers"]
"#,
        ),
    );
    fs::write(
        root.join(".env"),
        "OPENAI_API_KEY='openai-secret'\nMAILCHIMP_API_KEY=\"mailchimp-secret\"\nENV_MODE='development'\n",
    )
    .expect("write env");
    let _env = secret_test_env("vault-passphrase", None);

    let out = secrets_ok(
        &root,
        SecretsSubcommand::Import {
            input: PathBuf::from(".env"),
        },
        true,
    );

    assert!(!out.contains("openai-secret"));
    assert!(!out.contains("mailchimp-secret"));
    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("import"));
    assert_eq!(parsed["format"].as_str(), Some("env"));
    assert_eq!(parsed["created_vault"].as_bool(), Some(true));
    assert_eq!(parsed["changed"].as_bool(), Some(true));
    assert_eq!(parsed["imported"].as_array().expect("imported").len(), 2);
    assert_eq!(parsed["skipped_undeclared"][0].as_str(), Some("ENV_MODE"));
    assert_eq!(
        stored_value(&root, "vault-passphrase", "openai_api_key").as_deref(),
        Some("openai-secret")
    );
    assert_eq!(
        stored_value(&root, "vault-passphrase", "mailchimp_api_key").as_deref(),
        Some("mailchimp-secret")
    );
}

#[test]
fn secrets_import_does_not_create_vault_when_no_declared_keys_match() {
    let root = declared_root("secrets-import-no-match");
    fs::write(root.join(".env"), "ENV_MODE='development'\n").expect("write env");
    let _env = secret_test_env("vault-passphrase", None);

    let out = secrets_ok(
        &root,
        SecretsSubcommand::Import {
            input: PathBuf::from(".env"),
        },
        true,
    );

    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("import"));
    assert_eq!(parsed["changed"].as_bool(), Some(false));
    assert_eq!(parsed["created_vault"].as_bool(), Some(false));
    assert_eq!(parsed["imported"].as_array().expect("imported").len(), 0);
    assert!(!vault_path(&root).exists());
}

#[test]
fn secrets_set_stores_declared_secret_without_printing_value() {
    let root = declared_root("secrets-set");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    secrets_ok(&root, init(false), false);

    let out = secrets_ok(&root, set_database_url(), true);

    assert!(!out.contains("postgres://secret-value"));
    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("set"));
    assert_eq!(parsed["name"].as_str(), Some("database_url"));
    assert_eq!(
        stored_value(&root, "vault-passphrase", "database_url").as_deref(),
        Some("postgres://secret-value")
    );
}

#[test]
fn secrets_get_prints_one_declared_secret_value() {
    let root = declared_root("secrets-get");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    init_and_set(&root);

    let out = secrets_ok(&root, get_database_url(), false);

    assert_eq!(out, "postgres://secret-value");
}

#[test]
fn secrets_get_json_returns_one_declared_secret_value() {
    let root = declared_root("secrets-get-json");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    init_and_set(&root);

    let out = secrets_ok(&root, get_database_url(), true);

    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("get"));
    assert_eq!(parsed["name"].as_str(), Some("database_url"));
    assert_eq!(parsed["value"].as_str(), Some("postgres://secret-value"));
}

#[test]
fn secrets_get_rejects_missing_stored_value() {
    let root = declared_root("secrets-get-missing-value");
    let _env = secret_test_env("vault-passphrase", None);
    secrets_ok(&root, init(false), false);

    let error = secrets_err(&root, get_database_url(), false);

    assert!(error.contains("secret `database_url` is not stored"));
}

#[test]
fn secrets_unset_removes_declared_secret() {
    let root = declared_root("secrets-unset");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    init_and_set(&root);

    let out = secrets_ok(
        &root,
        SecretsSubcommand::Unset {
            name: name_of("database_url"),
        },
        true,
    );

    assert!(!out.contains("postgres://secret-value"));
    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("unset"));
    assert_eq!(
        stored_value(&root, "vault-passphrase", "database_url"),
        None
    );
}

#[test]
fn secrets_set_rejects_undeclared_secret() {
    let root = declared_root("secrets-set-undeclared");
    let _env = secret_test_env("vault-passphrase", Some("secret-value"));

    let error = secrets_err(
        &root,
        SecretsSubcommand::Set {
            name: name_of("missing"),
        },
        false,
    );

    assert!(error.contains("secret `missing` is not declared under `[secrets.keys]`"));
}

// ---- Locked vaults and doctor -------------------------------------------------

#[test]
fn secrets_doctor_reports_locked_vault_without_passphrase() {
    let root = declared_root("secrets-doctor-locked");
    {
        let _env = secret_test_env("vault-passphrase", None);
        secrets_ok(&root, init(false), false);
    }
    // A vault no factor can open: no passphrase in this invocation, and no
    // local-dev key for a dev session to read it through.
    fs::remove_file(local_dev_unlock_key_path(&vault_path(&root))).expect("remove local-dev key");
    let _env = secret_test_env_clear();

    let out = secrets_ok(&root, SecretsSubcommand::Doctor, true);

    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert!(parsed["vault"].get("identity").is_none());
    assert!(parsed["vault"].get("unlock").is_none());
    assert_eq!(parsed["vault_state"]["status"].as_str(), Some("locked"));
    assert!(parsed["vault_state"]["unlock"].is_null());
    assert_eq!(parsed["ok"].as_bool(), Some(true));
    let warnings = parsed["warnings"].as_array().expect("warnings");
    assert!(
        warnings.iter().any(|warning| {
            warning
                .as_str()
                .is_some_and(|text| text.contains("locked until `effigy secrets unlock`"))
        }),
        "expected locked warning naming unlock, got {warnings:?}"
    );
}

#[test]
fn locked_vault_with_dev_session_generate_hook_stays_locked() {
    let root = temp_workspace("secrets-locked-dev-generate");
    write_root_manifest(
        &root,
        &format!(
            "{}\n[tasks.dev]\nrun = \"printf %s \\\"$DATABASE_URL\\\"\"\nsecrets = \"required\"\n",
            vault_manifest(
                r#"generate = { rhai = "generate.rhai", run_in = "host" }"#,
                "[secrets.keys.database_url]\nrequired = true\ntargets = [\"tasks\", \"rhai\"]\n",
            )
        ),
    );
    fs::write(
        root.join("generate.rhai"),
        r#"secrets::set("database_url", "postgres://generated-in-dev");"#,
    )
    .expect("write generate script");

    let vault_path = vault_path(&root);
    let key_path = local_dev_unlock_key_path(&vault_path);
    let credential_path = local_unlock_credential_path(&vault_path);
    {
        let _env = secret_test_env("vault-passphrase", None);
        secrets_ok(&root, init(false), false);
        secrets_ok(&root, SecretsSubcommand::Lock, false);
    }
    assert!(!key_path.exists());
    assert!(!credential_path.exists());

    // Recreate a locked empty vault (missing database_url) so `dev` triggers
    // the generate hook while locked.
    let key = LocalDevUnlockKey::generate().expect("generate key");
    let envelope = VaultPlaintextPayload::empty()
        .encrypt_with_passphrase_and_local_dev_key("vault-passphrase", &key)
        .expect("encrypt locked empty vault");
    effigy_test_support::write_private_fixture(
        &vault_path,
        envelope
            .to_json_pretty()
            .expect("serialize locked empty vault")
            .as_bytes(),
    )
    .expect("write locked empty vault");

    let _env = EnvGuard::set_many(&[
        ("EFFIGY_TEST_SECRETS_PASSPHRASE", None),
        (
            session_secret_passphrase_env(),
            Some("vault-passphrase".to_owned()),
        ),
        ("EFFIGY_INTERNAL_SECRET_PASSPHRASE", None),
    ]);
    crate::runner::secret_session::forget_session_passphrase_for_tests();
    let out = crate::runner::tests::prelude::run_task(&root, "dev", &["--json"])
        .expect("dev with passphrase should run hook");
    let parsed = parse_json_output_with_schema_version(&out, "effigy.task.run.v1", 1);
    assert_eq!(parsed["stdout"].as_str(), Some("[REDACTED]"));
    assert!(!out.contains("postgres://generated-in-dev"));
    assert!(!key_path.exists(), "generate hook must not recreate key");
    assert!(
        !credential_path.exists(),
        "dev session must not write unlock credential"
    );
    let updated =
        effigy_secrets::storage::read_envelope(&vault_path).expect("read vault after hook");
    assert!(
        updated.has_local_dev_payload(),
        "vault must keep local-dev payload so it stays locked"
    );
    assert!(updated.decrypt_with_local_dev_key(&key).is_err());

    let _cleared = secret_test_env_clear();
    let get_err = secrets_err(&root, get_database_url(), false);
    assert!(get_err.contains("interactive TTY"), "{get_err}");
}

#[test]
fn secrets_doctor_reports_the_local_dev_key_and_the_keys_it_can_read() {
    let root = declared_root("secrets-doctor-local-dev-key");
    {
        let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
        init_and_set(&root);
    }
    let _env = secret_test_env_clear();

    let out = secrets_ok(&root, SecretsSubcommand::Doctor, true);

    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["vault_state"]["status"].as_str(), Some("unlocked"));
    assert_eq!(
        parsed["vault_state"]["unlock"].as_str(),
        Some("local-dev-key")
    );
    assert_eq!(
        parsed["vault_state"]["stored_keys"],
        serde_json::json!(["database_url"])
    );
    // Names only: doctor never prints a stored value.
    assert!(!out.contains("postgres://secret-value"));
}

#[cfg(unix)]
#[test]
fn secrets_doctor_blocks_unsafe_local_dev_key_permissions() {
    let root = declared_root("secrets-doctor-local-dev-key-permissions");
    let _env = secret_test_env("vault-passphrase", None);
    secrets_ok(&root, init(false), false);
    let key_path = local_dev_unlock_key_path(&vault_path(&root));
    fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644))
        .expect("loosen local-dev key permissions");

    let error = secrets_err(&root, SecretsSubcommand::Doctor, false);

    assert!(error.contains("local-dev unlock key permissions are unsafe"));
}

#[test]
fn secrets_doctor_blocks_missing_required_when_unlocked() {
    let root = declared_root("secrets-doctor-missing-required");
    let _env = secret_test_env("vault-passphrase", None);
    secrets_ok(&root, init(false), false);

    let rendered = secrets_err(&root, SecretsSubcommand::Doctor, true);

    assert!(rendered.contains("required secret `database_url` is missing from the vault"));
    assert!(!rendered.contains("vault-passphrase"));
}

#[test]
fn secrets_doctor_blocks_corrupt_vault() {
    let root = declared_root("secrets-doctor-corrupt");
    write_corrupt_vault(&root, "not-json");
    let _env = secret_test_env("vault-passphrase", None);

    let error = secrets_err(&root, SecretsSubcommand::Doctor, false);

    assert!(error.contains("failed to parse secrets vault"));
}

#[test]
fn secrets_doctor_blocks_undeclared_stored_values() {
    let root = declared_root("secrets-doctor-undeclared");
    let _env = secret_test_env("vault-passphrase", None);
    let mut payload = VaultPlaintextPayload::empty();
    payload.records.insert(
        "orphan".to_owned(),
        effigy_secrets::VaultSecretRecord::new(effigy_secrets::SecretValue::new("hidden")),
    );
    let envelope = payload
        .encrypt_with_passphrase("vault-passphrase")
        .expect("encrypt");
    effigy_test_support::write_private_fixture(
        &vault_path(&root),
        envelope.to_json_pretty().expect("json").as_bytes(),
    )
    .expect("write vault");

    let rendered = secrets_err(&root, SecretsSubcommand::Doctor, true);

    assert!(rendered.contains("stored secret `orphan` is not declared under `[secrets.keys]`"));
    assert!(!rendered.contains("hidden"));
}

// ---- Export --------------------------------------------------------------------

#[test]
fn secrets_export_writes_env_file_without_printing_values() {
    let root = declared_root("secrets-export-env");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    init_and_set(&root);

    let out = export_local_env(&root, true).expect("export should succeed");

    assert!(!out.contains("postgres://secret-value"));
    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("export"));
    assert_eq!(parsed["format"].as_str(), Some("env"));
    assert_eq!(parsed["keys_exported"][0].as_str(), Some("DATABASE_URL"));
    let exported = fs::read_to_string(root.join(EXPORT_DESTINATION)).expect("read export");
    assert_eq!(exported, "DATABASE_URL=postgres://secret-value\n");
}

#[test]
fn secrets_export_requires_yes_and_refuses_repo_root_env() {
    let root = declared_root("secrets-export-guardrails");

    let missing_yes = secrets_err(
        &root,
        SecretsSubcommand::Export {
            format: SecretsExportFormat::Env,
            output: PathBuf::from(EXPORT_DESTINATION),
            yes: false,
        },
        false,
    );
    assert!(missing_yes.contains("requires `--yes`"));

    let root_env = secrets_err(
        &root,
        SecretsSubcommand::Export {
            format: SecretsExportFormat::Env,
            output: PathBuf::from(".env"),
            yes: true,
        },
        false,
    );
    assert!(root_env.contains("refuses to write repo-root `.env`"));
}

#[test]
fn secrets_export_blocks_missing_required_before_writing() {
    let root = declared_root("secrets-export-missing-required");
    let _env = secret_test_env("vault-passphrase", None);
    secrets_ok(&root, init(false), false);

    let error = export_local_env(&root, false).expect_err("missing required should fail");

    assert!(error
        .to_string()
        .contains("required secret(s) missing from the vault"));
    assert!(!root.join(EXPORT_DESTINATION).exists());
}

#[test]
#[cfg(unix)]
fn secrets_export_fresh_file_mode_is_owner_only() {
    let root = declared_root("secrets-export-fresh-mode");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    init_and_set(&root);

    export_local_env(&root, false).expect("export should succeed");

    let output = root.join(EXPORT_DESTINATION);
    assert_eq!(destination_mode(&output), 0o600);
    assert_eq!(
        fs::read_to_string(&output).expect("read export"),
        "DATABASE_URL=postgres://secret-value\n"
    );
}

#[test]
#[cfg(unix)]
fn secrets_export_existing_destination_replaces_contents_and_secures_mode() {
    let root = declared_root("secrets-export-existing-mode");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    init_and_set(&root);
    let output = root.join(EXPORT_DESTINATION);
    seed_export_destination(&output, "stale=contents\n");

    export_local_env(&root, false).expect("export should succeed");

    assert_eq!(destination_mode(&output), 0o600);
    assert_eq!(
        fs::read_to_string(&output).expect("read export"),
        "DATABASE_URL=postgres://secret-value\n"
    );
}

/// Discriminator: the write crossing fails after securing, so the observed
/// 0600 mode proves permissions landed before the first secret byte. The
/// pre-repair writer had no securing step before `write_all`, so the same
/// injected failure left the destination at its pre-existing 0644 mode.
#[test]
#[cfg(all(unix, feature = "fault-injection"))]
fn secrets_export_existing_destination_secures_mode_before_first_write() {
    let root = declared_root("secrets-export-write-fault-mode");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    init_and_set(&root);
    let output = root.join(EXPORT_DESTINATION);
    seed_export_destination(&output, "stale=contents\n");

    let error = effigy_kernel::fault_injection::with_hook(
        |point| {
            if point == "SecretsExportWrite" {
                Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
            } else {
                Ok(())
            }
        },
        || export_local_env(&root, false),
    )
    .expect_err("injected write failure should fail the export");

    let rendered = error.to_string();
    assert!(rendered.contains("failed to write secrets export"));
    assert!(!rendered.contains("postgres://secret-value"));
    assert_eq!(
        destination_mode(&output),
        0o600,
        "mode must be secured before the first secret write"
    );
    assert_eq!(
        fs::read(&output).expect("read destination"),
        b"",
        "no secret byte may precede the failed write"
    );
}

/// Discriminator: securing fails at the seam before any write, so the
/// destination keeps its pre-existing 0644 mode and never receives a secret
/// byte. The pre-repair writer had no securing crossing: it stored plaintext
/// first and only then tightened permissions by path.
#[test]
#[cfg(all(unix, feature = "fault-injection"))]
fn secrets_export_securing_failure_refuses_before_secret_bytes() {
    let root = declared_root("secrets-export-secure-fault");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    init_and_set(&root);
    let output = root.join(EXPORT_DESTINATION);
    seed_export_destination(&output, "stale=contents\n");

    let error = effigy_kernel::fault_injection::with_hook(
        |point| {
            if point == "SecretsExportSecure" {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                Ok(())
            }
        },
        || export_local_env(&root, false),
    )
    .expect_err("injected securing failure should fail the export");

    let rendered = error.to_string();
    assert!(rendered.contains("failed to secure secrets export permissions"));
    assert!(!rendered.contains("postgres://secret-value"));
    assert_eq!(destination_mode(&output), 0o644, "mode must stay unsecured");
    assert_eq!(
        fs::read(&output).expect("read destination"),
        b"",
        "no secret byte may be written when securing fails"
    );
}

/// Discriminator for opened-object handling: at the write crossing a new file
/// is renamed over the destination path, so the bytes land on an inode the
/// destination path no longer names. The pre-repair writer chmod'ed by path
/// afterwards, which secured the substitute file and left the secret-bearing
/// original at 0644 for its alias.
#[test]
#[cfg(all(unix, feature = "fault-injection"))]
fn secrets_export_permissions_apply_to_opened_object_not_substituted_path() {
    let root = declared_root("secrets-export-path-replacement");
    let _env = secret_test_env("vault-passphrase", Some("postgres://secret-value"));
    init_and_set(&root);
    let output = root.join(EXPORT_DESTINATION);
    let alias = root.join(".effigy/runtime/secrets/local.env.alias");
    let replacement = root.join(".effigy/runtime/secrets/replacement.env");
    seed_export_destination(&output, "stale=contents\n");
    fs::hard_link(&output, &alias).expect("alias the destination inode");
    seed_export_destination(&replacement, "innocent=contents\n");

    effigy_kernel::fault_injection::with_hook(
        {
            let output = output.clone();
            let replacement = replacement.clone();
            move |point| {
                if point == "SecretsExportWrite" {
                    fs::rename(&replacement, &output)?;
                }
                Ok(())
            }
        },
        || export_local_env(&root, false),
    )
    .expect("export should succeed");

    assert_eq!(
        destination_mode(&alias),
        0o600,
        "the opened inode must be secured through its descriptor"
    );
    assert_eq!(
        fs::read_to_string(&alias).expect("read alias"),
        "DATABASE_URL=postgres://secret-value\n"
    );
    assert_eq!(
        fs::read_to_string(&output).expect("read substituted path"),
        "innocent=contents\n"
    );
    assert_eq!(
        destination_mode(&output),
        0o644,
        "the permission change must not follow the replaced path"
    );
}

#[test]
fn secrets_change_passphrase_reencrypts_existing_vault() {
    let root = declared_root("secrets-change-passphrase");
    let _env = secret_test_env_with_new_passphrase(
        "old-vault-passphrase",
        Some("postgres://secret-value"),
        Some("new-vault-passphrase"),
    );
    init_and_set(&root);

    let out = secrets_ok(&root, SecretsSubcommand::ChangePassphrase, true);

    assert!(!out.contains("postgres://secret-value"));
    let parsed = parse_json_output_with_schema_version(&out, "effigy.secrets.v1", 1);
    assert_eq!(parsed["action"].as_str(), Some("change-passphrase"));
    assert_eq!(parsed["changed"].as_bool(), Some(true));
    assert_eq!(parsed["records_preserved"].as_u64(), Some(1));

    assert!(read_test_vault(&vault_path(&root))
        .decrypt_with_passphrase("old-vault-passphrase")
        .is_err());
    assert_eq!(
        stored_value(&root, "new-vault-passphrase", "database_url").as_deref(),
        Some("postgres://secret-value")
    );
}

// ---- A managed session's vault access (032, Q-007) --------------------------
//
// A managed session resolves the access it shares with everything it starts
// once, before any front end renders: from what the invocation holds, the
// sealed command credential `effigy secrets unlock` leaves, or one prompt on
// the real terminal. These proofs exercise that resolution directly; the CLI
// proof in `tests/cli_output_tests` drives a real session on a pseudo
// terminal.

use crate::runner::execute::resolve_managed_session_secret_access;
use crate::runner::secret_session::{session_passphrase, session_secret_passphrase_env};
use effigy_secrets::{local_unlock_credential_path, SecretValue, VaultSecretRecord};

fn write_session_vault(
    root: &Path,
    passphrase: &str,
    with_local_dev_key: bool,
    records: &[(&str, &str)],
) {
    let mut payload = VaultPlaintextPayload::empty();
    for (name, value) in records {
        payload.records.insert(
            (*name).to_owned(),
            VaultSecretRecord::new(SecretValue::new(*value)),
        );
    }
    let vault_path = vault_path(root);
    fs::create_dir_all(vault_path.parent().expect("vault parent")).expect("mkdir vault parent");
    let envelope = if with_local_dev_key {
        let local_dev_key = LocalDevUnlockKey::generate().expect("generate local-dev key");
        let key_path = local_dev_unlock_key_path(&vault_path);
        fs::write(&key_path, local_dev_key.expose()).expect("write local-dev key");
        #[cfg(unix)]
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))
            .expect("secure local-dev key");
        payload
            .encrypt_with_passphrase_and_local_dev_key(passphrase, &local_dev_key)
            .expect("encrypt vault with local-dev key")
    } else {
        payload
            .encrypt_with_passphrase(passphrase)
            .expect("encrypt vault")
    };
    effigy_test_support::write_private_fixture(
        &vault_path,
        envelope
            .to_json_pretty()
            .expect("serialize vault")
            .as_bytes(),
    )
    .expect("write vault");
}

/// A root whose manifest declares a session (`dev`), a task that needs the
/// secret, and the vault.
fn session_root(name: &str) -> PathBuf {
    let root = temp_workspace(name);
    write_root_manifest(
        &root,
        &format!(
            "[tasks.dev]\nrun = \"printf dev\"\n\n[tasks.probe]\nrun = \"printf probe\"\nsecrets = \"required\"\n\n{}",
            vault_manifest(
                "",
                "[secrets.keys.database_url]\nrequired = true\ntargets = [\"tasks\"]\n"
            )
        ),
    );
    root
}

/// The environment of a caller that supplies the passphrase on the public name.
fn supplied_passphrase_env() -> EnvGuard {
    let guard = EnvGuard::set_many(&[
        (
            session_secret_passphrase_env(),
            Some("vault-passphrase".to_owned()),
        ),
        ("EFFIGY_TEST_SECRETS_PASSPHRASE", None),
        ("EFFIGY_INTERNAL_SECRET_PASSPHRASE", None),
    ]);
    crate::runner::secret_session::forget_session_passphrase_for_tests();
    guard
}

/// The bytes a session's one-shot descriptor grant hands its children.
fn take_grant_frame() -> Vec<u8> {
    use std::io::Read;
    let grant =
        crate::runner::secret_session::take_child_grant().expect("a session with access grants it");
    let mut frame = Vec::new();
    std::fs::File::from(grant.into_reader())
        .read_to_end(&mut frame)
        .expect("read the grant frame");
    frame
}

/// With no terminal and no source the session refuses before it starts
/// anything, and the refusal names what is locked and what to run next.
#[test]
fn managed_session_refuses_a_locked_vault_without_a_terminal() {
    let root = session_root("session-secrets-refusal");
    write_session_vault(&root, "vault-passphrase", false, &[]);
    let _env = secret_test_env_clear();

    let error = resolve_managed_session_secret_access(&root, "dev", "default")
        .expect_err("a locked vault with no terminal must refuse");
    let message = error.to_string();
    assert!(message.contains("managed task `dev`"), "{message}");
    assert!(message.contains("is locked"), "{message}");
    assert!(
        message.contains("secret input requires an interactive TTY"),
        "{message}"
    );
    assert!(message.contains("effigy secrets unlock"), "{message}");
    assert!(
        message.contains(session_secret_passphrase_env()),
        "{message}"
    );
    // Nothing was written and nothing was started: a refusal is not an
    // implicit `secrets unlock`.
    assert!(!local_unlock_credential_path(&vault_path(&root)).exists());
    assert!(session_passphrase().is_none());
}

/// A caller-supplied passphrase answers without a terminal, and every child
/// the session starts receives it on the internal route, not the public name.
#[test]
fn managed_session_shares_a_caller_supplied_passphrase_with_children() {
    let root = session_root("session-secrets-caller");
    write_session_vault(
        &root,
        "vault-passphrase",
        false,
        &[("database_url", "postgres://secret-value")],
    );
    let _env = supplied_passphrase_env();

    resolve_managed_session_secret_access(&root, "dev", "default")
        .expect("the caller supplied the passphrase");
    assert_eq!(
        session_passphrase().map(|value| value.expose().to_owned()),
        Some("vault-passphrase".to_owned())
    );
    // Resolving again is a cache read: a session asks at most once.
    resolve_managed_session_secret_access(&root, "dev", "default")
        .expect("a resolved session resolves from what it holds");

    // The session's own children receive that access through the one-shot
    // descriptor grant, not an environment variable (effigy#338).
    let frame = take_grant_frame();
    assert!(
        frame.ends_with(b"vault-passphrase"),
        "the grant carries the session's passphrase"
    );
    assert!(
        !frame
            .windows(session_secret_passphrase_env().len())
            .any(|window| window == session_secret_passphrase_env().as_bytes()),
        "the public source name never reaches a child"
    );
    assert!(!local_unlock_credential_path(&vault_path(&root)).exists());

    crate::runner::secret_session::forget_session_passphrase_for_tests();
}

/// The sealed command credential answers without a terminal, exactly as it
/// does for a task today, and the session then shares what it read.
#[test]
fn managed_session_uses_a_sealed_credential_without_a_terminal() {
    let root = session_root("session-secrets-sealed");
    write_session_vault(&root, "vault-passphrase", false, &[]);
    {
        let _env = secret_test_env("vault-passphrase", None);
        secrets_ok(&root, SecretsSubcommand::Unlock, false);
    }
    let _env = secret_test_env_clear();
    assert!(local_unlock_credential_path(&vault_path(&root)).exists());

    resolve_managed_session_secret_access(&root, "dev", "default")
        .expect("the sealed credential answers");
    assert_eq!(
        session_passphrase().map(|value| value.expose().to_owned()),
        Some("vault-passphrase".to_owned())
    );

    crate::runner::secret_session::forget_session_passphrase_for_tests();
}

/// The local-dev key is a `dev` session's own factor, not the session's
/// children's: a session that is not `dev` still asks once.
#[test]
fn managed_session_with_only_the_local_dev_key_still_asks_once() {
    let root = session_root("session-secrets-local-dev");
    write_session_vault(
        &root,
        "vault-passphrase",
        true,
        &[("database_url", "postgres://secret-value")],
    );
    let _env = secret_test_env_clear();

    let error = resolve_managed_session_secret_access(&root, "serve", "default")
        .expect_err("the local-dev key does not answer a non-dev session");
    let message = error.to_string();
    assert!(message.contains("managed task `serve`"), "{message}");
    assert!(message.contains("effigy secrets unlock"), "{message}");
    assert!(!local_unlock_credential_path(&vault_path(&root)).exists());
}

/// A session that declares no built-in vault has nothing locked to resolve.
#[test]
fn managed_session_without_a_declared_vault_asks_nothing() {
    let root = temp_workspace("session-secrets-undeclared");
    write_root_manifest(&root, "[tasks.dev]\nrun = \"printf dev\"\n");
    let _env = secret_test_env_clear();

    resolve_managed_session_secret_access(&root, "dev", "default")
        .expect("nothing is declared, so nothing is asked");
    assert!(session_passphrase().is_none());
}

/// The local-dev marker still reaches a session's children beside the
/// passphrase, on the same grant: the marker is what a `dev` session's own
/// work uses.
#[test]
fn managed_session_child_grant_carries_the_local_dev_marker() {
    let root = session_root("session-secrets-marker");
    write_session_vault(&root, "vault-passphrase", false, &[]);
    let _env = supplied_passphrase_env();
    let local_dev = crate::runner::secret_session::activate_local_dev_secret_access(true);

    resolve_managed_session_secret_access(&root, "dev", "default")
        .expect("the caller supplied the passphrase");
    let frame = take_grant_frame();
    assert_eq!(
        frame[9] & 1,
        1,
        "the grant marks the local-dev access a dev session's own work uses"
    );

    drop(local_dev);
    crate::runner::secret_session::forget_session_passphrase_for_tests();
}
