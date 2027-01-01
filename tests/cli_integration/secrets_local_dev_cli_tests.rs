use crate::support;
use effigy_test_support::process::FixtureCommandExt;

use std::fs;
use std::process::{Command, Output, Stdio};

use effigy_secrets::{
    local_dev_unlock_key_path, local_unlock_credential_path, seal_local_unlock_passphrase,
    LocalDevUnlockKey, SecretValue, VaultPlaintextPayload, VaultSecretRecord,
};

fn effigy_with_passphrase(root: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(args)
        .current_dir(root)
        .env("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("run Effigy")
}

#[test]
fn dev_and_get_use_the_local_dev_key_and_other_tasks_still_need_a_passphrase() {
    let root = support::temp_workspace("effigy-secrets-cli", "execution");
    write_fixture(&root, true);

    let dev = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("dev")
        .current_dir(&root)
        .stdin(Stdio::null())
        .output_owned()
        .expect("run dev");
    assert!(
        dev.status.success(),
        "dev failed: {}",
        String::from_utf8_lossy(&dev.stderr)
    );

    // The dev key is the factor this machine holds, and `get` is the one
    // command allowed to print a value through it.
    let direct_get = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "get", "api_token"])
        .current_dir(&root)
        .stdin(Stdio::null())
        .output_owned()
        .expect("run direct get");
    assert!(
        direct_get.status.success(),
        "direct get failed: {}",
        String::from_utf8_lossy(&direct_get.stderr)
    );
    assert!(String::from_utf8_lossy(&direct_get.stdout).contains("tok_local_dev"));

    let other_task = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("serve")
        .current_dir(&root)
        .stdin(Stdio::null())
        .output_owned()
        .expect("run non-dev task");
    assert!(!other_task.status.success());
    assert!(String::from_utf8_lossy(&other_task.stderr)
        .contains("secret input requires an interactive TTY"));
}

#[test]
fn dev_key_alone_lets_doctor_report_what_it_can_read() {
    let root = support::temp_workspace("effigy-secrets-cli", "execution");
    write_fixture(&root, true);

    let doctor = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "doctor", "--json"])
        .current_dir(&root)
        .stdin(Stdio::null())
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .output_owned()
        .expect("run doctor");
    assert!(
        doctor.status.success(),
        "doctor failed: {}\nstdout: {}",
        String::from_utf8_lossy(&doctor.stderr),
        String::from_utf8_lossy(&doctor.stdout)
    );
    let json: serde_json::Value = serde_json::from_slice(&doctor.stdout).expect("doctor json");
    assert_eq!(json["result"]["vault_state"]["status"], "unlocked");
    assert_eq!(json["result"]["vault_state"]["unlock"], "local-dev-key");
    assert_eq!(
        json["result"]["vault_state"]["stored_keys"],
        serde_json::json!(["api_token"])
    );
    assert!(!String::from_utf8_lossy(&doctor.stdout).contains("tok_local_dev"));
}

#[test]
fn secrets_export_escapes_dollar_and_carriage_return_for_import_round_trip() {
    let root = support::temp_workspace("effigy-secrets-cli", "export-round-trip");
    let vault_path = write_fixture(&root, true);
    let value = "literal$HOME\rafter";
    let mut payload = effigy_secrets::storage::read_envelope(&vault_path)
        .expect("read fixture vault")
        .decrypt_with_passphrase("vault-passphrase")
        .expect("decrypt fixture vault");
    payload.records.insert(
        "api_token".to_owned(),
        VaultSecretRecord::new(SecretValue::new(value)),
    );
    let envelope = payload
        .encrypt_with_passphrase("vault-passphrase")
        .expect("encrypt test value");
    fs::write(
        &vault_path,
        envelope.to_json_pretty().expect("serialize vault"),
    )
    .expect("write vault");

    let output_path = ".effigy/runtime/secrets/export.env";
    let export = effigy_with_passphrase(
        &root,
        &[
            "secrets",
            "export",
            "--format",
            "env",
            "--output",
            output_path,
            "--yes",
        ],
    );
    assert!(
        export.status.success(),
        "export failed: {}",
        String::from_utf8_lossy(&export.stderr)
    );
    assert_eq!(
        fs::read_to_string(root.join(output_path)).expect("read export"),
        "API_TOKEN=\"literal\\$HOME\\rafter\"\n"
    );

    let import = effigy_with_passphrase(&root, &["secrets", "import", output_path]);
    assert!(
        import.status.success(),
        "import failed: {}",
        String::from_utf8_lossy(&import.stderr)
    );
    let imported = effigy_secrets::storage::read_envelope(&vault_path)
        .expect("read imported vault")
        .decrypt_with_passphrase("vault-passphrase")
        .expect("decrypt imported vault");
    assert_eq!(imported.records["api_token"].value.expose(), value);
}

#[test]
#[cfg(unix)]
fn secrets_export_refuses_symlinks_to_repo_root_env_and_other_files() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let env_root = support::temp_workspace("effigy-secrets-cli", "export-symlink-env");
    write_fixture(&env_root, true);
    let env_target = env_root.join(".env");
    fs::write(&env_target, "keep=repo-env\n").expect("seed repo .env");
    fs::set_permissions(&env_target, fs::Permissions::from_mode(0o644))
        .expect("seed repo .env mode");
    let env_output = env_root.join(".effigy/runtime/secrets/export.env");
    fs::create_dir_all(env_output.parent().expect("output parent")).expect("create parent");
    symlink(&env_target, &env_output).expect("link export path to repo .env");

    let env_export = effigy_with_passphrase(
        &env_root,
        &[
            "secrets",
            "export",
            "--format",
            "env",
            "--output",
            ".effigy/runtime/secrets/export.env",
            "--yes",
        ],
    );
    let env_diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&env_export.stdout),
        String::from_utf8_lossy(&env_export.stderr)
    );
    assert!(
        !env_export.status.success(),
        "export unexpectedly succeeded"
    );
    assert!(env_diagnostic.contains("refuses to write repo-root `.env`"));
    assert_eq!(
        fs::read_to_string(&env_target).expect("read repo .env"),
        "keep=repo-env\n"
    );
    assert_eq!(
        fs::metadata(&env_target)
            .expect("inspect repo .env")
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    assert!(fs::symlink_metadata(&env_output)
        .expect("inspect output symlink")
        .file_type()
        .is_symlink());

    let other_root = support::temp_workspace("effigy-secrets-cli", "export-symlink-other");
    write_fixture(&other_root, true);
    let other_target = other_root.join("untouched.env");
    fs::write(&other_target, "keep=other\n").expect("seed other target");
    fs::set_permissions(&other_target, fs::Permissions::from_mode(0o644))
        .expect("seed other target mode");
    let other_output = other_root.join(".effigy/runtime/secrets/export.env");
    fs::create_dir_all(other_output.parent().expect("output parent")).expect("create parent");
    symlink(&other_target, &other_output).expect("link export path to other file");

    let other_export = effigy_with_passphrase(
        &other_root,
        &[
            "secrets",
            "export",
            "--format",
            "env",
            "--output",
            ".effigy/runtime/secrets/export.env",
            "--yes",
        ],
    );
    assert!(
        !other_export.status.success(),
        "export unexpectedly succeeded"
    );
    assert_eq!(
        fs::read_to_string(&other_target).expect("read other target"),
        "keep=other\n"
    );
    assert_eq!(
        fs::metadata(&other_target)
            .expect("inspect other target")
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    assert!(fs::symlink_metadata(&other_output)
        .expect("inspect output symlink")
        .file_type()
        .is_symlink());
}

#[test]
fn secrets_export_refuses_lexically_normalized_repo_root_env() {
    let root = support::temp_workspace("effigy-secrets-cli", "export-normalized-env");
    write_fixture(&root, true);

    let output = effigy_with_passphrase(
        &root,
        &[
            "secrets",
            "export",
            "--format",
            "env",
            "--output",
            "sub/../.env",
            "--yes",
        ],
    );
    let diagnostic = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!output.status.success(), "export unexpectedly succeeded");
    assert!(diagnostic.contains("refuses to write repo-root `.env`"));
    assert!(!root.join(".env").exists());
}

#[test]
fn doctor_reports_a_passphrase_unlock_through_the_sealed_credential() {
    let root = support::temp_workspace("effigy-secrets-cli", "execution");
    let vault_path = write_fixture(&root, false);

    // The custody state where the doctor's local-dev-key attempt cannot be
    // the reported factor: the vault predates the local-dev slot, so the key
    // file minted later cannot read it, and the credential that key sealed
    // holds the one passphrase left. This is the state the doctor's warning
    // names: run `effigy secrets unlock` with the passphrase to mint a new
    // key. The companion locked state (no usable factor at all, doctor
    // reports `locked` without an unlock) is covered by
    // `secrets_doctor_reports_locked_vault_without_passphrase` in
    // src/tests/runner_tests/runner_core_tests/secrets_tests.rs.
    let local_dev_key = LocalDevUnlockKey::generate().expect("generate local-dev key");
    let key_path = local_dev_unlock_key_path(&vault_path);
    fs::write(&key_path, local_dev_key.expose()).expect("write local-dev key");
    let credential =
        seal_local_unlock_passphrase(&local_dev_key, "vault-passphrase").expect("seal credential");
    let credential_path = local_unlock_credential_path(&vault_path);
    fs::write(&credential_path, &credential).expect("write sealed credential");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&key_path, &credential_path] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .expect("secure local unlock file");
        }
    }

    // All passphrase environment sources are cleared and stdin is not a terminal, so
    // the sealed credential is the only passphrase source the doctor holds.
    let doctor = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "doctor", "--json"])
        .current_dir(&root)
        .stdin(Stdio::null())
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .output_owned()
        .expect("run doctor");
    assert!(
        doctor.status.success(),
        "doctor failed: {}\nstdout: {}",
        String::from_utf8_lossy(&doctor.stderr),
        String::from_utf8_lossy(&doctor.stdout)
    );
    let json: serde_json::Value = serde_json::from_slice(&doctor.stdout).expect("doctor json");
    assert_eq!(json["result"]["vault_state"]["status"], "unlocked");
    assert_eq!(json["result"]["vault_state"]["unlock"], "passphrase");
    assert_eq!(
        json["result"]["vault_state"]["stored_keys"],
        serde_json::json!(["api_token"])
    );
    // The one warning names the stale local-dev key; the "local-dev unlock is
    // not configured" warning must not appear, because the key file exists.
    let warnings = json["result"]["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
    assert!(warnings[0]
        .as_str()
        .expect("warning text")
        .starts_with("the local-dev key cannot read the vault"));
    // Factor and shape only: neither the stored value nor the passphrase
    // that opened the vault is ever printed.
    let stdout = String::from_utf8_lossy(&doctor.stdout);
    assert!(!stdout.contains("tok_local_dev"));
    assert!(!stdout.contains("vault-passphrase"));

    // The one-line summary names the passphrase factor the way `effigy dev`
    // names its own: `unlocked (passphrase)`, not the local-dev label.
    let text = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "doctor"])
        .current_dir(&root)
        .stdin(Stdio::null())
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .output_owned()
        .expect("run text doctor");
    assert!(
        text.status.success(),
        "text doctor failed: {}\nstdout: {}",
        String::from_utf8_lossy(&text.stderr),
        String::from_utf8_lossy(&text.stdout)
    );
    let rendered = String::from_utf8_lossy(&text.stdout);
    assert!(rendered.contains("vault: unlocked (passphrase)"));
    assert!(!rendered.contains("tok_local_dev"));
    assert!(!rendered.contains("vault-passphrase"));
}

#[test]
fn doctor_fails_closed_when_the_sealed_credential_cannot_be_opened() {
    let root = support::temp_workspace("effigy-secrets-cli", "execution");
    let vault_path = write_fixture(&root, false);

    // Keep the credential structurally valid and private, but seal it with a
    // different synthetic key than the key stored beside the vault.
    let local_dev_key = LocalDevUnlockKey::generate().expect("generate local-dev key");
    let unrelated_key = LocalDevUnlockKey::generate().expect("generate unrelated key");
    let key_path = local_dev_unlock_key_path(&vault_path);
    fs::write(&key_path, local_dev_key.expose()).expect("write local-dev key");
    let credential =
        seal_local_unlock_passphrase(&unrelated_key, "credential-canary").expect("seal credential");
    let credential_path = local_unlock_credential_path(&vault_path);
    fs::write(&credential_path, credential).expect("write sealed credential");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in [&key_path, &credential_path] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
                .expect("secure local unlock file");
        }
    }

    let doctor = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "doctor", "--json"])
        .current_dir(&root)
        .stdin(Stdio::null())
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .output_owned()
        .expect("run doctor");

    assert!(!doctor.status.success(), "doctor unexpectedly succeeded");
    let stderr = String::from_utf8_lossy(&doctor.stderr);
    let stdout = String::from_utf8_lossy(&doctor.stdout);
    let diagnostic = format!("{stdout}{stderr}");
    assert!(
        diagnostic.contains("failed to decrypt vault payload"),
        "diagnostic: {diagnostic}"
    );
    assert!(!diagnostic.contains("credential-canary"));
    assert!(!diagnostic.contains("vault-passphrase"));
    assert!(!diagnostic.contains("tok_local_dev"));
}

#[test]
fn first_dev_unlock_upgrades_a_legacy_vault() {
    let root = support::temp_workspace("effigy-secrets-cli", "execution");
    let vault_path = write_fixture(&root, false);

    let upgrade = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("dev")
        .current_dir(&root)
        .env("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("run first dev");
    assert!(
        upgrade.status.success(),
        "upgrade failed: {}",
        String::from_utf8_lossy(&upgrade.stderr)
    );
    assert!(local_dev_unlock_key_path(&vault_path).exists());

    let unattended = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("dev")
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("run unattended dev");
    assert!(
        unattended.status.success(),
        "unattended dev failed: {}",
        String::from_utf8_lossy(&unattended.stderr)
    );
}

#[test]
fn manual_unlock_allows_commands_and_tasks_then_lock_revokes_access() {
    let root = support::temp_workspace("effigy-secrets-cli", "execution");
    let vault_path = write_fixture(&root, false);
    let unlock = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "unlock", "--json"])
        .current_dir(&root)
        .env("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("unlock vault");
    assert!(
        unlock.status.success(),
        "{}",
        String::from_utf8_lossy(&unlock.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&unlock.stdout).expect("unlock json");
    assert_eq!(json["result"]["action"], "unlock");
    let credential_path = local_unlock_credential_path(&vault_path);
    let credential = fs::read(&credential_path).expect("sealed credential");
    assert!(!credential
        .windows(b"vault-passphrase".len())
        .any(|part| part == b"vault-passphrase"));
    assert!(local_dev_unlock_key_path(&vault_path).exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&credential_path)
                .expect("credential mode")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    for args in [vec!["secrets", "get", "api_token"], vec!["serve"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .args(&args)
            .current_dir(&root)
            .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
            .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
            .stdin(Stdio::null())
            .output_owned()
            .expect("use unlocked vault");
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("tok_local_dev"));
    }

    let set = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "set", "api_token"])
        .current_dir(&root)
        .env("EFFIGY_TEST_SECRETS_VALUE", "tok_updated")
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("set with unlocked vault");
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );

    let changed = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "change-passphrase"])
        .current_dir(&root)
        .env("EFFIGY_TEST_SECRETS_NEW_PASSPHRASE", "new-passphrase")
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("change passphrase with unlocked vault");
    assert!(
        changed.status.success(),
        "{}",
        String::from_utf8_lossy(&changed.stderr)
    );
    let get = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "get", "api_token"])
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("get after passphrase change");
    assert!(
        get.status.success(),
        "{}",
        String::from_utf8_lossy(&get.stderr)
    );
    assert!(String::from_utf8_lossy(&get.stdout).contains("tok_updated"));

    let lock = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "lock"])
        .current_dir(&root)
        .stdin(Stdio::null())
        .output_owned()
        .expect("lock vault");
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    assert!(!credential_path.exists());
    assert!(!local_dev_unlock_key_path(&vault_path).exists());
    for args in [
        vec!["secrets", "get", "api_token"],
        vec!["serve"],
        vec!["dev"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .args(&args)
            .current_dir(&root)
            .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
            .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
            .stdin(Stdio::null())
            .output_owned()
            .expect("use locked vault");
        assert!(!output.status.success(), "{args:?} unexpectedly succeeded");
    }
}

fn write_fixture(root: &std::path::Path, with_local_dev_unlock: bool) -> std::path::PathBuf {
    fs::write(
        root.join("effigy.toml"),
        r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.api_token]
required = true
targets = ["tasks"]

[tasks.dev]
run = "printf %s \"$API_TOKEN\""

[tasks.serve]
run = "printf %s \"$API_TOKEN\""
"#,
    )
    .expect("write manifest");

    let mut payload = VaultPlaintextPayload::empty();
    payload.records.insert(
        "api_token".to_owned(),
        VaultSecretRecord::new(SecretValue::new("tok_local_dev")),
    );
    let local_dev_key = with_local_dev_unlock
        .then(|| LocalDevUnlockKey::generate().expect("generate local-dev key"));
    let envelope = match &local_dev_key {
        Some(key) => payload
            .encrypt_with_passphrase_and_local_dev_key("vault-passphrase", key)
            .expect("encrypt vault"),
        None => payload
            .encrypt_with_passphrase("vault-passphrase")
            .expect("encrypt legacy vault"),
    };
    let vault_path = root.join(".effigy/secrets/local.vault");
    fs::create_dir_all(vault_path.parent().expect("vault parent")).expect("mkdir vault parent");
    fs::write(
        &vault_path,
        envelope.to_json_pretty().expect("serialize vault"),
    )
    .expect("write vault");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&vault_path, fs::Permissions::from_mode(0o600)).expect("secure vault");
    }
    if let Some(key) = local_dev_key {
        let key_path = local_dev_unlock_key_path(&vault_path);
        fs::write(&key_path, key.expose()).expect("write local-dev key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&key_path, fs::Permissions::from_mode(0o600))
                .expect("secure local-dev key");
        }
    }
    vault_path
}

#[test]
fn cli_and_rhai_concurrent_vault_writers_preserve_both_updates() {
    let fixture = tempfile::tempdir().expect("fresh fixture");
    let root = fixture.path().join("repo");
    let home = fixture.path().join("home");
    fs::create_dir_all(&root).expect("repo");
    fs::create_dir(&home).expect("HOME");
    fs::write(
        root.join("effigy.toml"),
        r#"
[secrets]
backend = "effigy-vault"
[secrets.vault]
path = ".effigy/secrets/local.vault"
[secrets.keys.cli_token]
required = false
targets = ["rhai"]
[secrets.keys.rhai_token]
required = false
targets = ["rhai"]
[tasks.write-rhai]
run = [{ rhai = "write-rhai.rhai" }]
"#,
    )
    .expect("manifest");
    fs::write(
        root.join("write-rhai.rhai"),
        r#"secrets::set("rhai_token", "from-rhai");"#,
    )
    .expect("script");
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
        command
            .current_dir(&root)
            .env("HOME", &home)
            .env("EFFIGY_TEST_SECRETS_PASSPHRASE", "vault-passphrase")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        command
    };
    let output = command()
        .args(["secrets", "init"])
        .output_owned()
        .expect("init");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let first = command()
        .args(["secrets", "set", "cli_token"])
        .env("EFFIGY_TEST_SECRETS_VALUE", "from-cli")
        .spawn_owned()
        .expect("CLI writer");
    let second = command()
        .arg("write-rhai")
        .spawn_owned()
        .expect("Rhai writer");
    for child in [first, second] {
        let output = child.wait_with_output().expect("writer exits");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let path = root.join(".effigy/secrets/local.vault");
    let payload = effigy_secrets::storage::read_envelope(&path)
        .expect("selected vault")
        .decrypt_with_passphrase("vault-passphrase")
        .expect("decrypt");
    assert_eq!(payload.records["cli_token"].value.expose(), "from-cli");
    assert_eq!(payload.records["rhai_token"].value.expose(), "from-rhai");
}

#[test]
#[cfg(unix)]
fn locked_vault_stays_locked_across_dev_writes_and_worktrees_until_unlock() {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    let root = support::temp_workspace("effigy-secrets-cli", "stays-locked");
    let vault_path = write_fixture(&root, true);
    let key_path = local_dev_unlock_key_path(&vault_path);
    let credential_path = local_unlock_credential_path(&vault_path);
    let marker = root.join("dev-started.marker");
    fs::write(
        root.join("effigy.toml"),
        format!(
            r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.api_token]
required = true
targets = ["tasks"]

[tasks.dev]
run = "printf %s \"$API_TOKEN\" > '{}'"

[tasks.serve]
run = "printf %s \"$API_TOKEN\""
"#,
            marker.display()
        ),
    )
    .expect("write manifest");

    // Lock the vault and confirm lock states it lasts until unlock.
    let lock = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "lock", "--json"])
        .current_dir(&root)
        .stdin(Stdio::null())
        .output_owned()
        .expect("lock vault");
    assert!(
        lock.status.success(),
        "{}",
        String::from_utf8_lossy(&lock.stderr)
    );
    let lock_stdout = String::from_utf8_lossy(&lock.stdout);
    assert!(
        lock_stdout.contains("effigy secrets unlock"),
        "lock message must say it lasts until unlock: {lock_stdout}"
    );
    assert!(!key_path.exists());
    assert!(!credential_path.exists());

    // Without a terminal or passphrase, `dev` refuses before starting anything.
    let no_tty = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("dev")
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("dev without tty");
    assert!(!no_tty.status.success(), "dev without tty must refuse");
    assert!(!marker.exists(), "dev must refuse before starting the task");
    let no_tty_stderr = String::from_utf8_lossy(&no_tty.stderr);
    assert!(
        no_tty_stderr.contains("effigy secrets unlock")
            && no_tty_stderr.contains("EFFIGY_SECRET_PASSPHRASE"),
        "refusal must name the fix: {no_tty_stderr}"
    );

    // Run `effigy dev` on a pseudo-terminal and type the passphrase.
    let pty = nix::pty::openpty(None, None).expect("openpty");
    let slave_fd = pty.slave.as_raw_fd();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_effigy"));
    cmd.arg("dev")
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .env("NO_COLOR", "1")
        .stdin(Stdio::from(
            pty.slave.try_clone().expect("clone pty slave stdin"),
        ))
        .stdout(Stdio::from(
            pty.slave.try_clone().expect("clone pty slave stdout"),
        ))
        .stderr(Stdio::from(
            pty.slave.try_clone().expect("clone pty slave stderr"),
        ));
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 || libc::ioctl(slave_fd, libc::TIOCSCTTY.into(), 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn pty dev");
    drop(pty.slave);
    let mut master = std::fs::File::from(pty.master);
    unsafe {
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut transcript = String::new();
    let mut sent = false;
    let mut buf = [0u8; 4096];
    let status = loop {
        match master.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => {
                transcript.push_str(&String::from_utf8_lossy(&buf[..n]));
                if !sent && transcript.contains("Vault passphrase") {
                    master
                        .write_all(b"vault-passphrase\n")
                        .expect("type passphrase");
                    master.flush().expect("flush passphrase");
                    sent = true;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(err) if err.raw_os_error() == Some(libc::EIO) => {}
            Err(err) => panic!("pty read error: {err}"),
        }
        if let Some(status) = child.try_wait().expect("poll pty dev") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pty dev: {transcript}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(sent, "pty dev never prompted: {transcript}");
    assert!(status.success(), "pty dev failed: {transcript}");
    assert_eq!(
        fs::read_to_string(&marker).expect("pty dev wrote secret receipt"),
        "tok_local_dev",
        "pty dev must deliver the vault secret to the session"
    );
    assert!(
        !key_path.exists(),
        "dev with typed passphrase must not create local-dev key"
    );
    assert!(
        !credential_path.exists(),
        "dev with typed passphrase must not create unlock credential"
    );

    // `secrets get` still needs the passphrase.
    let get_locked = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "get", "api_token"])
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("get after dev");
    assert!(
        !get_locked.status.success(),
        "secrets get must still require passphrase after dev"
    );

    // `set`, `unset`, `import`, and `change-passphrase` all keep it locked.
    let set = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "set", "api_token"])
        .current_dir(&root)
        .env("EFFIGY_SECRET_PASSPHRASE", "vault-passphrase")
        .env("EFFIGY_TEST_SECRETS_VALUE", "tok_after_set")
        .stdin(Stdio::null())
        .output_owned()
        .expect("set while locked");
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    assert!(!key_path.exists() && !credential_path.exists());

    let unset = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "unset", "api_token"])
        .current_dir(&root)
        .env("EFFIGY_SECRET_PASSPHRASE", "vault-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("unset while locked");
    assert!(
        unset.status.success(),
        "{}",
        String::from_utf8_lossy(&unset.stderr)
    );
    assert!(!key_path.exists() && !credential_path.exists());

    fs::write(root.join("import.env"), "API_TOKEN=tok_after_import\n").expect("write import.env");
    let import = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "import", "import.env"])
        .current_dir(&root)
        .env("EFFIGY_SECRET_PASSPHRASE", "vault-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("import while locked");
    assert!(
        import.status.success(),
        "{}",
        String::from_utf8_lossy(&import.stderr)
    );
    assert!(!key_path.exists() && !credential_path.exists());

    let rotated = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "change-passphrase"])
        .current_dir(&root)
        .env("EFFIGY_SECRET_PASSPHRASE", "vault-passphrase")
        .env("EFFIGY_TEST_SECRETS_NEW_PASSPHRASE", "rotated-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("change-passphrase while locked");
    assert!(
        rotated.status.success(),
        "{}",
        String::from_utf8_lossy(&rotated.stderr)
    );
    assert!(!key_path.exists() && !credential_path.exists());

    let get_after_writes = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "get", "api_token"])
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("get after writes");
    assert!(!get_after_writes.status.success());

    // A linked worktree sharing the primary checkout's vault sees the same locked state.
    let worktree = root.join(".worktrees/linked");
    let worktree_git_dir = root.join(".git/worktrees/linked");
    fs::create_dir_all(&worktree_git_dir).expect("mkdir worktree git dir");
    fs::create_dir_all(&worktree).expect("mkdir worktree");
    fs::write(worktree_git_dir.join("commondir"), "../..\n").expect("commondir");
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", worktree_git_dir.display()),
    )
    .expect("gitdir pointer");
    fs::copy(root.join("effigy.toml"), worktree.join("effigy.toml")).expect("copy manifest");

    let wt_doctor = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "doctor", "--json"])
        .current_dir(&worktree)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("worktree doctor");
    assert!(wt_doctor.status.success());
    let wt_json: serde_json::Value =
        serde_json::from_slice(&wt_doctor.stdout).expect("worktree doctor json");
    assert_eq!(wt_json["result"]["vault_state"]["status"], "locked");
    let wt_warnings = wt_json["result"]["warnings"].as_array().expect("warnings");
    assert!(
        wt_warnings.iter().any(|warning| {
            warning
                .as_str()
                .is_some_and(|text| text.contains("locked until `effigy secrets unlock`"))
        }),
        "worktree doctor warnings: {wt_warnings:?}"
    );

    let wt_dev_no_tty = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("dev")
        .current_dir(&worktree)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("worktree dev without tty");
    assert!(!wt_dev_no_tty.status.success());
    let wt_stderr = String::from_utf8_lossy(&wt_dev_no_tty.stderr);
    assert!(
        wt_stderr.contains("effigy secrets unlock")
            && wt_stderr.contains("EFFIGY_SECRET_PASSPHRASE"),
        "worktree refusal: {wt_stderr}"
    );
    assert!(!key_path.exists() && !credential_path.exists());

    // Explicit `effigy secrets unlock` restores unattended access.
    let unlock = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "unlock"])
        .current_dir(&root)
        .env("EFFIGY_SECRET_PASSPHRASE", "rotated-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("unlock vault");
    assert!(
        unlock.status.success(),
        "{}",
        String::from_utf8_lossy(&unlock.stderr)
    );
    assert!(key_path.exists() && credential_path.exists());

    let unattended_get = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "get", "api_token"])
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("unattended get after unlock");
    assert!(
        unattended_get.status.success(),
        "{}",
        String::from_utf8_lossy(&unattended_get.stderr)
    );
    assert!(String::from_utf8_lossy(&unattended_get.stdout).contains("tok_after_import"));
}

#[test]
#[cfg(unix)]
fn hand_deleted_key_with_leftover_credential_behaves_as_locked() {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    let root = support::temp_workspace("effigy-secrets-cli", "hand-deleted-key");
    let vault_path = write_fixture(&root, true);
    let key_path = local_dev_unlock_key_path(&vault_path);
    let credential_path = local_unlock_credential_path(&vault_path);
    let marker = root.join("dev-started.marker");
    fs::write(
        root.join("effigy.toml"),
        format!(
            r#"
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"

[secrets.keys.api_token]
required = true
targets = ["tasks"]

[tasks.dev]
run = "printf %s \"$API_TOKEN\" > '{}'"
"#,
            marker.display()
        ),
    )
    .expect("write manifest");

    // Unlock first so both the key and sealed credential exist, then delete
    // only the key file by hand as described in guide 075.
    let unlock = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "unlock"])
        .current_dir(&root)
        .env("EFFIGY_SECRET_PASSPHRASE", "vault-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("unlock vault");
    assert!(
        unlock.status.success(),
        "{}",
        String::from_utf8_lossy(&unlock.stderr)
    );
    assert!(key_path.exists() && credential_path.exists());
    fs::remove_file(&key_path).expect("delete only the key file");
    assert!(!key_path.exists() && credential_path.exists());

    // `doctor` reports locked with the unlock warning instead of an I/O error.
    let doctor = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "doctor", "--json"])
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("doctor with hand-deleted key");
    assert!(
        doctor.status.success(),
        "doctor failed: {}{}",
        String::from_utf8_lossy(&doctor.stdout),
        String::from_utf8_lossy(&doctor.stderr)
    );
    let doctor_json: serde_json::Value =
        serde_json::from_slice(&doctor.stdout).expect("doctor json");
    assert_eq!(doctor_json["result"]["vault_state"]["status"], "locked");
    assert!(doctor_json["result"]["vault_state"]["unlock"].is_null());
    let warnings = doctor_json["result"]["warnings"]
        .as_array()
        .expect("warnings");
    assert!(
        warnings.iter().any(|warning| {
            warning
                .as_str()
                .is_some_and(|text| text.contains("locked until `effigy secrets unlock`"))
        }),
        "warnings: {warnings:?}"
    );

    // `secrets get` refuses with TTY guidance instead of an I/O error.
    let get_no_tty = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "get", "api_token"])
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("get with hand-deleted key");
    assert!(!get_no_tty.status.success());
    let get_stderr = String::from_utf8_lossy(&get_no_tty.stderr);
    assert!(
        get_stderr.contains("interactive TTY"),
        "expected TTY guidance, got: {get_stderr}"
    );
    assert!(
        !get_stderr.contains("No such file or directory"),
        "unexpected I/O error: {get_stderr}"
    );

    // `dev` with no terminal refuses before starting the task.
    let dev_no_tty = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("dev")
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("dev without tty");
    assert!(!dev_no_tty.status.success());
    assert!(!marker.exists(), "dev must refuse before starting the task");
    let dev_stderr = String::from_utf8_lossy(&dev_no_tty.stderr);
    assert!(
        dev_stderr.contains("effigy secrets unlock")
            && dev_stderr.contains("EFFIGY_SECRET_PASSPHRASE"),
        "expected unlock/env guidance, got: {dev_stderr}"
    );
    assert!(
        !dev_stderr.contains("No such file or directory"),
        "unexpected I/O error: {dev_stderr}"
    );

    // `dev` on a PTY prompts for the passphrase and does not recreate the key.
    let pty = nix::pty::openpty(None, None).expect("openpty");
    let slave_fd = pty.slave.as_raw_fd();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_effigy"));
    cmd.arg("dev")
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .env("NO_COLOR", "1")
        .stdin(Stdio::from(
            pty.slave.try_clone().expect("clone pty slave stdin"),
        ))
        .stdout(Stdio::from(
            pty.slave.try_clone().expect("clone pty slave stdout"),
        ))
        .stderr(Stdio::from(
            pty.slave.try_clone().expect("clone pty slave stderr"),
        ));
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() < 0 || libc::ioctl(slave_fd, libc::TIOCSCTTY.into(), 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn pty dev");
    drop(pty.slave);
    let mut master = std::fs::File::from(pty.master);
    unsafe {
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut transcript = String::new();
    let mut sent = false;
    let mut buf = [0u8; 4096];
    let status = loop {
        match master.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => {
                transcript.push_str(&String::from_utf8_lossy(&buf[..n]));
                if !sent && transcript.contains("Vault passphrase") {
                    master
                        .write_all(b"vault-passphrase\n")
                        .expect("type passphrase");
                    master.flush().expect("flush passphrase");
                    sent = true;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(err) if err.raw_os_error() == Some(libc::EIO) => {}
            Err(err) => panic!("pty read error: {err}"),
        }
        if let Some(status) = child.try_wait().expect("poll pty dev") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for pty dev: {transcript}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(sent, "pty dev never prompted: {transcript}");
    assert!(status.success(), "pty dev failed: {transcript}");
    assert_eq!(
        fs::read_to_string(&marker).expect("pty dev wrote secret receipt"),
        "tok_local_dev"
    );
    assert!(
        !key_path.exists(),
        "dev with typed passphrase must not recreate the deleted key"
    );

    // `change-passphrase` also succeeds without recreating the key file.
    let rotated = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "change-passphrase"])
        .current_dir(&root)
        .env("EFFIGY_SECRET_PASSPHRASE", "vault-passphrase")
        .env("EFFIGY_TEST_SECRETS_NEW_PASSPHRASE", "rotated-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("change-passphrase with leftover credential");
    assert!(
        rotated.status.success(),
        "{}",
        String::from_utf8_lossy(&rotated.stderr)
    );
    assert!(!key_path.exists());

    // Explicit `unlock` restores unattended access.
    let reunlock = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "unlock"])
        .current_dir(&root)
        .env("EFFIGY_SECRET_PASSPHRASE", "rotated-passphrase")
        .stdin(Stdio::null())
        .output_owned()
        .expect("re-unlock vault");
    assert!(
        reunlock.status.success(),
        "{}",
        String::from_utf8_lossy(&reunlock.stderr)
    );
    assert!(key_path.exists() && credential_path.exists());
    let unattended_get = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["secrets", "get", "api_token"])
        .current_dir(&root)
        .env_remove("EFFIGY_TEST_SECRETS_PASSPHRASE")
        .env_remove("EFFIGY_INTERNAL_SECRET_PASSPHRASE")
        .env_remove("EFFIGY_SECRET_PASSPHRASE")
        .stdin(Stdio::null())
        .output_owned()
        .expect("unattended get after re-unlock");
    assert!(unattended_get.status.success());
    assert!(String::from_utf8_lossy(&unattended_get.stdout).contains("tok_local_dev"));
}
