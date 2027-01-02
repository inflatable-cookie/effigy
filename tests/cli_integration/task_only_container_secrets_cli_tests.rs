#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use effigy_secrets::{SecretValue, VaultPlaintextPayload, VaultSecretRecord};
use effigy_test_support::{process::FixtureCommandExt, Fixture};

const PASSPHRASE: &str = "synthetic-passphrase";
const JWT: &str = "synthetic-jwt-value";
const LIVE_KEY: &str = "synthetic-live-key-value";

#[test]
fn mixed_stack_starts_and_ensures_without_a_missing_or_locked_vault() {
    for locked in [false, true] {
        for args in [
            &["container", "stack", "up", "--detach"][..],
            &["probe"][..],
        ] {
            let fixture = StackFixture::new();
            fixture.manifest("['tasks']", "");
            if locked {
                fixture.vault(&[("jwt", JWT)]);
            }

            let message = fixture.success(&fixture.run(args, false));
            assert!(!message.contains("vault"), "{message}");
            if args == ["probe"] {
                assert!(message.contains("task reached"), "{message}");
            }
            fixture.assert_secret_free_start();
        }
    }
}

#[test]
fn managed_apps_refuse_without_the_vault_and_deliver_only_at_exec() {
    let fixture = StackFixture::new();
    fixture.manifest("['tasks']", "");
    let args = ["apps", "--headless"];

    let missing = fixture.refusal(&fixture.run(&args, false));
    assert!(
        missing.contains("the vault is missing") && missing.contains("effigy secrets init"),
        "{missing}"
    );
    assert!(!missing.contains("effigy secrets unlock"), "{missing}");
    assert!(!missing.contains("interactive TTY"), "{missing}");
    assert!(!fixture.root.join(".effigy/secrets/local.vault").exists());
    // Even with a caller-supplied passphrase, a missing vault without a
    // generate hook must not be auto-created.
    let missing_with_passphrase = fixture.refusal(&fixture.run(&args, true));
    assert!(
        missing_with_passphrase.contains("the vault is missing")
            && missing_with_passphrase.contains("effigy secrets init"),
        "{missing_with_passphrase}"
    );
    assert!(
        !missing_with_passphrase.contains("effigy secrets unlock"),
        "{missing_with_passphrase}"
    );
    assert!(!fixture.root.join(".effigy/secrets/local.vault").exists());

    fixture.vault(&[("jwt", JWT)]);
    let locked = fixture.refusal(&fixture.run(&args, false));
    assert!(
        locked.contains("is locked")
            && locked.contains("interactive TTY")
            && locked.contains("effigy secrets unlock"),
        "{locked}"
    );
    assert!(!locked.contains("effigy secrets init"), "{locked}");
    assert_eq!(
        fixture.compose_ups(),
        0,
        "vault refusal preceded Compose up"
    );
    assert!(!fixture.calls().contains("managed app saw"));

    fixture.success(&fixture.run(&["secrets", "unlock"], true));
    let message = fixture.success(&fixture.run(&args, false));
    fixture.assert_secret_free_start();
    let receipt = fs::read_to_string(fixture.state.join("managed-exec")).unwrap();
    assert_eq!(receipt, "JWT reached native exec via -e JWT\n");
    assert!(message.contains("managed app saw [REDACTED]"), "{message}");
    let logs = fixture.success(&fixture.run(&["apps", "logs", "api"], false));
    assert!(logs.contains("managed app saw [REDACTED]"), "{logs}");
    assert!(!fixture.state.join("running-workspace-project").exists());
}

#[test]
fn managed_container_pane_logs_stream_live_and_survive_stop() {
    let fixture = StackFixture::new();
    fixture.manifest("['tasks']", "");
    let manifest = fs::read_to_string(fixture.root.join("effigy.toml"))
        .unwrap()
        .replace("secrets = 'required'", "")
        .replace(
            "printf \"managed app saw %s\\n\" \"$JWT\"",
            "printf pane-log-fixture",
        )
        .replace("shutdown_on_exit = true", "shutdown_on_exit = false");
    fs::write(fixture.root.join("effigy.toml"), manifest).unwrap();
    let mut command = fixture.command(&["apps", "--headless"], false);
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = command.spawn_owned().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    loop {
        let logs = fixture.run(&["apps", "logs", "api"], false);
        let text = String::from_utf8_lossy(&logs.stdout);
        if text.contains("pane stdout") && text.contains("pane stderr") {
            break;
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "managed run exited: {text}\n{}",
            fixture.calls()
        );
        assert!(
            std::time::Instant::now() < deadline,
            "missing live output: {text}\n{}",
            fixture.calls()
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let followed = fixture.root.join("followed.log");
    let mut follow_command = fixture.command(&["apps", "logs", "api", "--follow"], false);
    follow_command
        .stdout(fs::File::create(&followed).unwrap())
        .stderr(Stdio::null());
    let mut follower = follow_command.spawn_owned().unwrap();
    loop {
        let text = fs::read_to_string(&followed).unwrap_or_default();
        if text.contains("pane stdout") && text.contains("pane stderr") {
            break;
        }
        assert!(
            follower.try_wait().unwrap().is_none(),
            "follower exited: {text}"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "follower missed output: {text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    fixture.success(&fixture.run(&["apps", "stop"], false));
    child.wait().unwrap();
    assert!(follower.wait().unwrap().success());
    let logs = fixture.success(&fixture.run(&["apps", "logs", "api"], false));
    assert!(
        logs.contains("pane stdout") && logs.contains("pane stderr"),
        "{logs}"
    );
}

#[test]
fn required_container_key_still_gates_up_and_ensure_and_delivers_runtime_files() {
    let fixture = StackFixture::new();
    fixture.manifest("['containers']", "runtime-files");
    let up = ["container", "stack", "up", "--detach"];
    for args in [&up[..], &["probe"][..]] {
        let missing = fixture.refusal(&fixture.run(args, false));
        assert!(missing.contains("the vault is missing"), "{missing}");
    }
    fixture.vault(&[]);
    for args in [&up[..], &["probe"][..]] {
        let locked = fixture.refusal(&fixture.run(args, false));
        assert!(
            locked.contains("secret input requires an interactive TTY"),
            "{locked}"
        );
    }
    let no_key = fixture.refusal(&fixture.run(&up, true));
    assert!(
        no_key.contains("required container secret(s) missing from the vault: jwt"),
        "{no_key}"
    );
    assert_eq!(
        fixture.compose_ups(),
        0,
        "required failures preceded Compose up"
    );

    fixture.vault(&[("jwt", JWT)]);
    fixture.success(&fixture.run(&up, true));
    assert!(fixture.delivery() == "JWT=unset\n", "JWT reached Compose");
    let json_path = fixture.runtime_dir().join("runtime.json");
    let staged_json = fs::read(&json_path).unwrap();
    let document: serde_json::Value = serde_json::from_slice(&staged_json).unwrap();
    assert!(
        document == serde_json::json!({"JWT": JWT}),
        "runtime file did not receive the required JWT"
    );

    assert!(fixture.compose().contains("/run/effigy/secrets"));
    fixture.manifest("['tasks']", "runtime-files");
    fixture.assert_retarget_refused(&up, false, ": `jwt`");
    fixture.assert_retarget_refused(&["probe"], false, ": `jwt`");

    fixture.success(&fixture.run(&["container", "stack", "down"], false));
    assert!(!fixture.state.join("running-workspace-project").exists());
    assert!(!fixture.runtime_dir().join("runtime.env").exists());
    assert!(!fixture.runtime_dir().join("runtime.json").exists());

    fixture.success(&fixture.run(&up, false));
    fixture.assert_secret_free_start();
}

#[test]
fn mixed_retarget_refuses_even_with_another_deliverable_container_key() {
    let fixture = StackFixture::new();
    let up = ["container", "stack", "up", "--detach"];
    let other = "\n[secrets.keys.live-key]\ntargets = ['containers']\nrequired = true\n";
    fixture.manifest("['containers']", "runtime-files");
    fixture.append_manifest(other);
    fixture.vault(&[("jwt", JWT), ("live-key", LIVE_KEY)]);
    fixture.success(&fixture.run(&up, true));
    let staged: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture.runtime_dir().join("runtime.json")).unwrap())
            .unwrap();
    assert!(staged == serde_json::json!({"JWT": JWT, "LIVE_KEY": LIVE_KEY}));

    fixture.manifest("['tasks']", "runtime-files");
    fixture.append_manifest(other);
    fixture.assert_retarget_refused(&up, true, ": `jwt`");
    fixture.assert_retarget_refused(&["probe"], true, ": `jwt`");
}

#[test]
fn unchanged_optional_container_key_clears_staged_files_while_locked() {
    let fixture = StackFixture::new();
    let up = ["container", "stack", "up", "--detach"];
    fixture.manifest_with_requirement("['containers']", "runtime-files", false);
    fixture.vault(&[("jwt", JWT)]);
    fixture.success(&fixture.run(&up, true));
    let before = fixture.staged_files();
    assert!(before[1..].iter().all(Option::is_some));
    for args in [&up[..], &["probe"][..]] {
        let message = fixture.success(&fixture.run(args, false));
        assert!(message.contains("container secret `jwt` was not delivered"));
        assert!(message.contains("the vault is locked"));
        assert!(fs::read(fixture.runtime_dir().join("runtime.env"))
            .unwrap()
            .is_empty());
        assert_eq!(
            fs::read_to_string(fixture.runtime_dir().join("runtime.json")).unwrap(),
            "{}"
        );
    }
}

#[test]
fn retarget_refuses_when_only_the_staged_env_file_remains() {
    let fixture = StackFixture::new();
    let up = ["container", "stack", "up", "--detach"];
    fixture.manifest("['containers']", "runtime-files");
    let multiline = format!("{JWT}'\nUNSTAGED='synthetic fragment");
    fixture.vault(&[("jwt", &multiline)]);
    fixture.success(&fixture.run(&up, true));
    fs::remove_file(fixture.runtime_dir().join("runtime.json")).unwrap();

    fixture.manifest("['tasks']", "runtime-files");
    fixture.append_manifest("\n[secrets.keys.unstaged]\ntargets = ['tasks']\n");
    fixture.assert_retarget_refused(&up, false, ": `jwt`\n");
}

#[test]
fn explicit_compose_env_is_refused_on_manifest_load() {
    let fixture = StackFixture::new();
    fixture.manifest("['containers']", "compose-env");

    let message = fixture.refusal(&fixture.run(&["container", "stack", "up", "--detach"], false));
    assert!(message.contains("`compose-env` was removed"), "{message}");
    assert!(message.contains("runtime-files"), "{message}");
    assert_eq!(fixture.compose_ups(), 0);
}

#[test]
fn explicit_up_rejects_the_retired_field_before_delivery() {
    let fixture = StackFixture::new();
    fixture.manifest("['tasks', 'containers']", "");
    let path = fixture.root.join("effigy.toml");
    let manifest = fs::read_to_string(&path).unwrap().replace(
        "required = true",
        "required = true\ncontainer_environments = ['stack']",
    );
    fs::write(path, manifest).unwrap();
    let message = fixture.refusal(&fixture.run(&["container", "stack", "up", "--detach"], false));
    assert!(message.contains("container_environments"), "{message}");
    assert!(
        message.contains("remove `containers` from `targets`"),
        "{message}"
    );
    assert_eq!(fixture.compose_ups(), 0);
}

#[test]
fn non_eager_and_optional_tasks_distinguish_missing_locked_and_io_errors() {
    let fixture = StackFixture::new();
    fs::write(
        fixture.root.join("effigy.toml"),
        r#"
[secrets]
backend = 'effigy-vault'
[secrets.vault]
path = '.effigy/secrets/local.vault'
[secrets.keys.jwt]
targets = ['tasks']
required = true
[secrets.keys.opt_token]
targets = ['tasks']
required = false

[tasks.check]
run = 'printf "task saw %s\n" "$JWT"'

[tasks.optional]
run = 'printf "opt=%s\n" "$OPT_TOKEN"'

[tasks.apps]
mode = 'tui'
secrets = 'required'
concurrent = [
  { name = 'api', run = 'printf "managed app saw %s\n" "$JWT"', start = 1, shutdown_on_exit = true },
]
"#,
    )
    .unwrap();

    // Missing vault with required key (non-eager) must guide to init, not unlock.
    for unlocked in [false, true] {
        let missing = fixture.refusal(&fixture.run(&["check"], unlocked));
        assert!(
            missing.contains("the vault is missing") && missing.contains("effigy secrets init"),
            "{missing}"
        );
        assert!(!missing.contains("effigy secrets unlock"), "{missing}");
        assert!(!missing.contains("interactive TTY"), "{missing}");
        assert!(!fixture.root.join(".effigy/secrets/local.vault").exists());
    }

    // Missing vault with optional-only referenced keys succeeds without creating a vault.
    for unlocked in [false, true] {
        let ok = fixture.success(&fixture.run(&["--json", "optional"], unlocked));
        assert!(ok.contains("opt=\\n"), "{ok}");
        assert!(!fixture.root.join(".effigy/secrets/local.vault").exists());
    }

    // Permission error on the vault directory must not be reported as a missing vault.
    let secrets_dir = fixture.root.join(".effigy/secrets");
    fs::create_dir_all(&secrets_dir).unwrap();
    struct DirModeGuard(PathBuf);
    impl Drop for DirModeGuard {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }
    fs::set_permissions(&secrets_dir, fs::Permissions::from_mode(0o000)).unwrap();
    let _guard = DirModeGuard(secrets_dir.clone());
    for args in [
        &["check"][..],
        &["optional"][..],
        &["apps", "--headless"][..],
    ] {
        let denied = fixture.refusal(&fixture.run(args, false));
        assert!(
            denied.contains("could not inspect the vault"),
            "{args:?}: {denied}"
        );
        assert!(!denied.contains("the vault is missing"), "{denied}");
        assert!(!denied.contains("effigy secrets init"), "{denied}");
    }
    drop(_guard);

    // Existing locked vault: required refuses with unlock guidance; optional succeeds.
    fixture.vault(&[("jwt", JWT)]);
    let locked = fixture.refusal(&fixture.run(&["check"], false));
    assert!(
        locked.contains("effigy secrets unlock") && locked.contains("interactive TTY"),
        "{locked}"
    );
    assert!(!locked.contains("effigy secrets init"), "{locked}");

    let opt_locked = fixture.success(&fixture.run(&["--json", "optional"], false));
    assert!(opt_locked.contains("opt=\\n"), "{opt_locked}");

    // Unlocked vault delivers the task secret and redacts it from output.
    fixture.success(&fixture.run(&["secrets", "unlock"], true));
    let delivered = fixture.success(&fixture.run(&["--json", "check"], false));
    assert!(delivered.contains("task saw [REDACTED]"), "{delivered}");
}

#[test]
fn linked_worktree_surfaces_primary_vault_io_errors_instead_of_missing() {
    let temp = Fixture::workspace("effigy-worktree-vault-io-").unwrap();
    let temp_root = temp.path().canonicalize().unwrap();
    let primary = temp_root.join("primary");
    let worktree = temp_root.join("wt/feature");
    let home = Fixture::short_home("e1334.").unwrap();
    let worktree_git_dir = primary.join(".git/worktrees/feature");
    fs::create_dir_all(&worktree_git_dir).unwrap();
    fs::create_dir_all(&worktree).unwrap();
    fs::write(worktree_git_dir.join("commondir"), "../..\n").unwrap();
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", worktree_git_dir.display()),
    )
    .unwrap();
    // Block the primary vault directory with a regular file so inspecting the
    // primary fallback candidate fails with `NotADirectory`, not `NotFound`.
    fs::create_dir_all(primary.join(".effigy")).unwrap();
    fs::write(primary.join(".effigy/secrets"), b"not-a-directory").unwrap();

    fs::write(
        worktree.join("effigy.toml"),
        r#"
[secrets]
backend = 'effigy-vault'
[secrets.vault]
path = '.effigy/secrets/local.vault'
generate = { task = 'gen' }
[secrets.keys.jwt]
targets = ['tasks']
required = true
[secrets.keys.opt_token]
targets = ['tasks']
required = false

[tasks.gen]
run = 'printf "should not run\n"'

[tasks.check]
run = 'printf "task saw %s\n" "$JWT"'

[tasks.optional]
run = 'printf "opt=%s\n" "$OPT_TOKEN"'

[tasks.eager]
secrets = 'required'
run = 'printf "eager saw %s\n" "$JWT"'

[tasks.apps]
mode = 'tui'
secrets = 'required'
concurrent = [
  { name = 'api', run = 'printf "managed app saw %s\n" "$JWT"', start = 1, shutdown_on_exit = true },
]
"#,
    )
    .unwrap();

    for args in [
        &["check"][..],
        &["optional"][..],
        &["eager"][..],
        &["apps", "--headless"][..],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .env_clear()
            .current_dir(&worktree)
            .args(args)
            .env("HOME", home.path())
            .env("TMPDIR", home.path())
            .env("PATH", "/usr/bin:/bin")
            .env("NO_COLOR", "1")
            .env("EFFIGY_SECRET_PASSPHRASE", PASSPHRASE)
            .stdin(Stdio::null())
            .output_owned()
            .expect("run effigy in linked worktree");
        let combined = transcript(&output);
        assert!(!output.status.success(), "{args:?}: {combined}");
        assert!(
            combined.contains("could not inspect the vault"),
            "{args:?}: {combined}"
        );
        assert!(
            !combined.contains("the vault is missing")
                && !combined.contains("no local vault")
                && !combined.contains("effigy secrets init"),
            "{args:?}: {combined}"
        );
    }
    assert!(!worktree.join(".effigy/secrets/local.vault").exists());
}

struct StackFixture {
    _temp: Fixture,
    root: PathBuf,
    home: Fixture,
    state: PathBuf,
    bin: PathBuf,
}

impl StackFixture {
    fn new() -> Self {
        let temp = Fixture::workspace("effigy-task-only-secrets-").unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let root = temp_root.join("repo");
        let home = Fixture::short_home("e1330.").unwrap();
        let state = temp_root.join("state");
        let bin = temp_root.join("bin");
        for dir in [&root, &state, &bin] {
            fs::create_dir(dir).unwrap();
        }
        let docker = bin.join("docker");
        fs::write(&docker, FAKE_DOCKER).unwrap();
        fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
        for (name, command) in [
            (
                "fixture-workspace",
                "    command: [sh, -c, 'sleep infinity']\n",
            ),
            ("fixture-db", ""),
        ] {
            let catalog = root.join("infra/dev/catalog").join(name);
            fs::create_dir_all(&catalog).unwrap();
            fs::write(
                catalog.join("service.toml"),
                format!("[service]\nname = '{name}'\n[capabilities]\nexec_target = true\n"),
            )
            .unwrap();
            fs::write(
                catalog.join("compose.fragment.yml"),
                format!("services:\n  {{{{ service_name }}}}:\n    image: example.invalid/{name}:synthetic\n{command}"),
            )
            .unwrap();
        }
        Self {
            _temp: temp,
            root,
            home,
            state,
            bin,
        }
    }

    fn manifest(&self, targets: &str, delivery: &str) {
        self.manifest_with_requirement(targets, delivery, true);
    }

    fn manifest_with_requirement(&self, targets: &str, delivery: &str, required: bool) {
        let delivery = if delivery.is_empty() {
            String::new()
        } else {
            format!("[containers.stack.secrets]\ndelivery = '{delivery}'")
        };
        fs::write(
            self.root.join("effigy.toml"),
            format!(
                r#"
[secrets]
backend = 'effigy-vault'
[secrets.vault]
path = '.effigy/secrets/local.vault'
[secrets.keys.jwt]
targets = {targets}
required = {required}

[containers]
default = 'stack'
[containers.stack]
primary_service = 'workspace'
project_name = 'workspace-project'
working_dir = '/workspace'
[containers.stack.services.workspace]
catalog = 'fixture-workspace'
[containers.stack.services.db]
catalog = 'fixture-db'
{delivery}

[systems]
default = 'fixture'
[systems.fixture]
default_workspace = 'stack'
[systems.fixture.workspaces.stack]
container = 'stack'
working_dir = '/workspace'

[tasks.probe]
run = 'printf "task reached\n"'
workspace = 'stack'

[tasks.apps]
mode = 'tui'
workspace = 'stack'
container_lifecycle = true
secrets = 'required'
concurrent = [
  {{ role = 'lifecycle', start = 1 }},
  {{ name = 'api', run = 'printf "managed app saw %s\n" "$JWT"', start = 2, shutdown_on_exit = true }},
]
"#
            ),
        )
        .unwrap();
    }

    fn append_manifest(&self, declaration: &str) {
        use std::io::Write;

        fs::OpenOptions::new()
            .append(true)
            .open(self.root.join("effigy.toml"))
            .unwrap()
            .write_all(declaration.as_bytes())
            .unwrap();
    }

    fn vault(&self, values: &[(&str, &str)]) {
        let mut payload = VaultPlaintextPayload::empty();
        for (name, value) in values {
            payload.records.insert(
                (*name).into(),
                VaultSecretRecord::new(SecretValue::new(*value)),
            );
        }
        let envelope = payload.encrypt_with_passphrase(PASSPHRASE).unwrap();
        let vault = self.root.join(".effigy/secrets/local.vault");
        fs::create_dir_all(vault.parent().unwrap()).unwrap();
        effigy_test_support::write_private_fixture(
            &vault,
            envelope.to_json_pretty().unwrap().as_bytes(),
        )
        .unwrap();
    }

    fn command(&self, args: &[&str], unlocked: bool) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
        command
            .env_clear()
            .current_dir(&self.root)
            .args(args)
            .env("HOME", self.home.path())
            .env("TMPDIR", self.home.path())
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("EFFIGY_COMPOSE_BACKEND", "docker")
            .env("DOCKER_HOST", "tcp://127.0.0.1:1")
            .env(
                "EFFIGY_TEST_CONTAINERS_HOME",
                self.home.path().join(".effigy"),
            )
            .env("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", "1")
            .env("BARGE_STATE_DIR", self.home.path().join("barge"))
            .env("CI", "1")
            .env("EFFIGY_DISABLE_HOST_CONTAINER_LEASE", "1")
            .env("NO_COLOR", "1")
            .env("FAKE_REPO", &self.root)
            .env("FAKE_STATE", &self.state)
            .stdin(Stdio::null());
        if unlocked {
            command.env("EFFIGY_SECRET_PASSPHRASE", PASSPHRASE);
        }
        command
    }

    fn run(&self, args: &[&str], unlocked: bool) -> Output {
        self.command(args, unlocked)
            .output_owned()
            .expect("run Effigy against private fake Docker")
    }

    fn success(&self, output: &Output) -> String {
        let message = self.checked_transcript(output);
        assert!(
            output.status.success(),
            "{message}\nDocker calls:\n{}",
            self.calls()
        );
        message
    }

    fn refusal(&self, output: &Output) -> String {
        let message = self.checked_transcript(output);
        assert!(!output.status.success(), "{message}");
        message
    }

    fn checked_transcript(&self, output: &Output) -> String {
        let message = transcript(output);
        let calls = self.calls();
        for value in [JWT, LIVE_KEY, PASSPHRASE] {
            assert!(!message.contains(value), "a secret reached the transcript");
            assert!(!calls.contains(value), "a secret reached the provider argv");
        }
        message
    }

    fn assert_secret_free_start(&self) {
        assert!(self.compose_ups() > 0);
        assert!(self.delivery() == "JWT=unset\n", "JWT reached Compose");
        let compose = self.compose();
        assert!(
            !compose.contains("JWT") && !compose.contains(JWT),
            "JWT appeared in the rendered Compose file"
        );
        assert!(compose.contains("sleep infinity"), "{compose}");
        assert!(
            compose.contains("example.invalid/fixture-db:synthetic"),
            "{compose}"
        );
        assert!(!self.runtime_dir().join("runtime.env").exists());
        assert!(!self.runtime_dir().join("runtime.json").exists());
    }

    fn runtime_dir(&self) -> PathBuf {
        effigy_containers::with_test_effigy_home(&self.home.path().join(".effigy"), || {
            effigy_containers::runtime_secret_stage_dir(&self.root, "stack").unwrap()
        })
    }

    fn staged_files(&self) -> [Option<(u64, Vec<u8>)>; 3] {
        [".project", "runtime.env", "runtime.json"].map(|name| {
            let path = self.runtime_dir().join(name);
            match fs::metadata(&path) {
                Ok(metadata) => Some((metadata.ino(), fs::read(path).unwrap())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => panic!("could not inspect {name}: {error}"),
            }
        })
    }

    fn assert_retarget_refused(&self, args: &[&str], unlocked: bool, key_message: &str) {
        let previous_files = self.staged_files();
        let previous_ups = self.compose_ups();
        let message = self.refusal(&self.run(args, unlocked));
        assert!(
            message.contains("still has staged runtime secrets"),
            "{message}"
        );
        assert!(message.contains(key_message), "{message}");
        assert!(message.contains("effigy container stack down"), "{message}");
        assert!(
            message.contains("persistent delivery locations"),
            "{message}"
        );
        assert!(
            self.staged_files() == previous_files,
            "staged files changed"
        );
        assert_eq!(
            self.compose_ups(),
            previous_ups,
            "Compose up ran on refusal"
        );
        assert!(self.state.join("running-workspace-project").exists());
    }

    fn compose(&self) -> String {
        fs::read_to_string(self.state.join("compose")).unwrap()
    }

    fn delivery(&self) -> String {
        fs::read_to_string(self.state.join("delivery-workspace-project")).unwrap()
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.state.join("calls")).unwrap_or_default()
    }

    fn compose_ups(&self) -> usize {
        self.calls()
            .lines()
            .filter(|line| line.split_whitespace().any(|arg| arg == "up"))
            .count()
    }
}

fn transcript(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

// All runtime effects end at this script. A file stands in for each running
// project and the actual launch environment is captured only in fixture state.
const FAKE_DOCKER: &str = r#"#!/bin/sh
set -eu
umask 077
printf '%s\n' "$*" >> "$FAKE_STATE/calls"
project='' subcmd='' previous='' last='' jwt_by_name=''
for arg in "$@"; do
  case "$previous" in
    -p|--project-name) project=$arg ;;
    -e) [ "$arg" != JWT ] || jwt_by_name=1 ;;
  esac
  case "$arg" in
    label=com.docker.compose.project=*) project=${arg#label=com.docker.compose.project=} ;;
    up|down|ps|inspect|exec) [ -n "$subcmd" ] || subcmd=$arg ;;
  esac
  if [ -f "$FAKE_STATE/project-$arg" ]; then
    read -r project < "$FAKE_STATE/project-$arg"
  fi
  previous=$arg
  last=$arg
done
case "$last" in
  *-project-workspace-1) project=${last%-*-1} ;;
esac
case "$project" in
  workspace-project) service=workspace; id=$(printf '%064d' 0 | tr 0 a) ;;
  *) service=''; id='' ;;
esac
case "$subcmd" in
  up)
    [ -n "$project" ]
    : > "$FAKE_STATE/running-$project"
    printf '%s\n' "$project" > "$FAKE_STATE/project-$id"
    printf 'JWT=%s\n' "${JWT-unset}" > "$FAKE_STATE/delivery-$project"
    previous=''
    for arg in "$@"; do
      case "$previous" in
        -f|--file) cat "$arg"; printf '\n' ;;
      esac
      previous=$arg
    done > "$FAKE_STATE/compose"
    ;;
  down) rm -f "$FAKE_STATE/running-$project" ;;
  ps)
    if [ -n "$project" ] && [ -f "$FAKE_STATE/running-$project" ]; then
      case "$*" in
        *'{{.ID}}'*'{{.Status}}'*) printf '%s\tUp 1 second\tFalse\t%s\t\t\n' "$id" "$FAKE_REPO" ;;
        *'{{.ID}}'*) printf '%s\t%s\t%s\t\t\n' "$id" "$project" "$FAKE_REPO" ;;
        *) printf '%s-%s-1\tUp 1 second\t\t%s\t%s\t%s\tFalse\n' "$project" "$service" "$project" "$FAKE_REPO" "$service" ;;
      esac
    fi ;;
  inspect)
    [ -n "$project" ] || exit 1
    printf '[{"Id":"%s","Created":"2026-01-01T00:00:00Z","Name":"/%s-%s-1","State":{"Status":"running","Running":true,"ExitCode":0},"Config":{"Labels":{"com.docker.compose.project":"%s","com.docker.compose.service":"%s","com.docker.compose.oneoff":"False","com.docker.compose.project.working_dir":"%s","com.effigy.checkout":"%s"}},"Mounts":[],"NetworkSettings":{"Ports":{}}}]\n' "$id" "$project" "$service" "$project" "$service" "$FAKE_REPO" "$FAKE_REPO"
    ;;
  exec)
    case "$*" in
      *'pane-log-fixture'*)
        printf 'pane stdout\n'
        printf 'pane stderr\n' >&2
        while :; do sleep 1; done
        ;;
      *'managed app saw'*)
        [ -n "$jwt_by_name" ] && [ "$project" = workspace-project ] || exit 1
        [ "${JWT-unset}" = 'synthetic-''jwt-value' ] || exit 1
        [ -z "${EFFIGY_SECRET_PASSPHRASE+x}" ] || exit 1
        printf '%s\n' 'JWT reached native exec via -e JWT' > "$FAKE_STATE/managed-exec"
        printf 'managed app saw %s\n' "$JWT"
        ;;
      *'effigy-custody boot') printf 'fixture-boot\n' ;;
      *'effigy-custody snap') printf 'boot fixture-boot\nns pid:[401]\n' ;;
      *'--env-file /dev/fd/4'*)
        nonce=$(sed -n 's/^EFFIGY_CUSTODY_NONCE=//p' <&4)
        [ -n "$nonce" ]
        printf '\036EFFIGY-CUSTODY v1 %s 42 42 100 fixture-boot 401\n' "$nonce" >&2
        [ "$last" = 'printf "task reached\n"' ]
        printf 'task reached\n'
        ;;
      *'which sh') printf '/bin/sh\n' ;;
      *'which '*) exit 1 ;;
    esac ;;
  *) case "$*" in *version*) printf 'Docker Compose version v2.30.0\n' ;; esac ;;
esac
exit 0
"#;
