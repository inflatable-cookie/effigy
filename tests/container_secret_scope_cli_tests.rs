#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use effigy_secrets::{SecretValue, VaultPlaintextPayload, VaultSecretRecord};
use effigy_test_support::{process::FixtureCommandExt, Fixture};

const PASSPHRASE: &str = "synthetic-passphrase";
const JWT: &str = "synthetic-jwt-value";
const LEGACY: &str = "synthetic-legacy-value";

#[test]
fn backing_environments_skip_the_vault_on_direct_up_and_task_ensure() {
    for vault in ["missing", "locked", "no-path"] {
        let fixture = ScopeFixture::new();
        fixture.manifest("['stack']", "", "compose-env", vault != "no-path");
        if vault == "locked" {
            fixture.vault(&[("jwt", JWT)]);
        }

        for (name, task) in [("hybrid", "hybrid_probe"), ("test-db", "test_db_probe")] {
            // A fresh task ensure and a second ensure of the running environment.
            for _ in 0..2 {
                let output = fixture.run(&[task], false);
                let message = fixture.success(&output);
                assert!(message.contains("task reached"), "{message}");
                assert!(!message.contains("vault"), "{message}");
                assert!(fixture.delivery(name).contains("JWT=unset"));
            }
            let output = fixture.run(&["container", name, "up", "--detach"], false);
            let transcript = fixture.success(&output);
            assert!(!transcript.contains("vault"), "{transcript}");
            assert!(!transcript.contains("optional_jwt"), "{transcript}");
            assert!(fixture.delivery(name).contains("JWT=unset"));
        }
        assert!(
            fixture.calls().contains("volume create"),
            "data_from volume was exercised"
        );
    }
}

#[test]
fn stack_fails_closed_and_task_scope_stays_independent() {
    let fixture = ScopeFixture::new();
    fixture.manifest("['stack']", "", "runtime-files", true);
    let args = ["container", "stack", "up", "--detach"];
    let missing = fixture.run(&args, false);
    assert!(!missing.status.success());
    let message = transcript(&missing);
    assert!(message.contains("the vault is missing"), "{message}");
    fixture.vault(&[]);
    let locked = fixture.run(&args, false);
    assert!(!locked.status.success());
    let message = transcript(&locked);
    assert!(
        message.contains("secret input requires an interactive TTY"),
        "{message}"
    );
    let missing_key = fixture.run(&args, true);
    assert!(!missing_key.status.success());
    let message = transcript(&missing_key);
    assert!(
        message.contains("required container secret(s) missing from the vault: jwt"),
        "{message}"
    );
    assert!(
        fixture.delivery("stack").is_empty(),
        "required failures preceded Compose up"
    );

    fixture.vault(&[("jwt", JWT)]);
    let output = fixture.run(&args, true);
    let message = fixture.success(&output);
    assert!(message.contains("container secret `optional_jwt` was not delivered"));
    assert!(fixture.delivery("stack").contains("JWT=unset"));
    let path = fixture
        .root
        .join(".effigy/runtime/secrets/stack/runtime.json");
    let document: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(document, serde_json::json!({"JWT": JWT}));

    // The host task's own reference still requires its secret and receives it
    // even though the default container environment is the excluded hybrid.
    let output = fixture.run(&["task_probe"], false);
    assert!(!output.status.success());
    assert!(transcript(&output).contains("task secrets require an unlocked vault"));
    let output = fixture.run(&["task_probe"], true);
    assert!(fixture.success(&output).contains("task saw its key"));
}

#[test]
fn compose_env_reconciles_after_narrowing_and_keeps_legacy_keys() {
    let fixture = ScopeFixture::new();
    let legacy = "[secrets.keys.legacy]\ntargets = ['containers']\n";
    fixture.manifest("['stack', 'test-db']", legacy, "compose-env", true);
    fixture.vault(&[("jwt", JWT), ("legacy", LEGACY)]);
    let args = ["container", "test-db", "up", "--detach"];
    fixture.success(&fixture.run(&args, true));
    assert!(fixture
        .delivery("test-db")
        .contains(&format!("JWT={JWT} LEGACY={LEGACY}")));

    fixture.manifest("['stack']", legacy, "compose-env", true);
    fixture.success(&fixture.run(&args, true));
    let delivery = fixture.delivery("test-db");
    assert!(
        delivery.contains(&format!("JWT=unset LEGACY={LEGACY}")),
        "{delivery}"
    );
    assert!(delivery.contains("--force-recreate"), "{delivery}");
    fixture.success(&fixture.run(&args, true));
    assert!(!fixture.delivery("test-db").contains("--force-recreate"));
}

#[test]
fn staged_runtime_files_refuse_unsafe_reuse_after_narrowing() {
    let fixture = ScopeFixture::new();
    fixture.manifest("['stack', 'test-db']", "", "runtime-files", true);
    fixture.vault(&[("jwt", JWT)]);
    let args = ["container", "test-db", "up", "--detach"];
    fixture.success(&fixture.run(&args, true));
    let dir = fixture.root.join(".effigy/runtime/secrets/test-db");
    let staged_json = fs::read(dir.join("runtime.json")).unwrap();
    let staged_env = fs::read(dir.join("runtime.env")).unwrap();
    fs::write(dir.join("unrelated"), "keep").unwrap();
    fs::remove_file(fixture.root.join(".effigy/secrets/local.vault")).unwrap();

    // Switching delivery also has to account for the old files.
    fixture.manifest("['stack']", "", "compose-env", false);
    let calls_before = fixture.compose_ups();
    let output = fixture.run(&args, false);
    assert!(!output.status.success());
    let message = transcript(&output);
    assert!(
        message.contains("cannot safely reuse secret runtime files"),
        "{message}"
    );
    assert!(
        message.contains("runtime.env") && message.contains("runtime.json"),
        "{message}"
    );
    assert!(
        !message.contains("vault") && !message.contains(JWT),
        "{message}"
    );
    assert_eq!(fixture.compose_ups(), calls_before);
    assert_eq!(fs::read(dir.join("runtime.json")).unwrap(), staged_json);
    assert_eq!(fs::read(dir.join("runtime.env")).unwrap(), staged_env);
    assert_eq!(fs::read_to_string(dir.join("unrelated")).unwrap(), "keep");
}

struct ScopeFixture {
    _temp: Fixture,
    root: PathBuf,
    home: PathBuf,
    state: PathBuf,
    bin: PathBuf,
}

impl ScopeFixture {
    fn new() -> Self {
        let temp = Fixture::workspace("effigy-container-secret-scope-").unwrap();
        let temp_root = temp.path().canonicalize().unwrap();
        let root = temp_root.join("repo");
        let home = temp_root.join("home");
        let state = temp_root.join("state");
        let bin = temp_root.join("bin");
        for dir in [&root, &home, &state, &bin] {
            fs::create_dir(dir).unwrap();
        }
        let docker = bin.join("docker");
        fs::write(&docker, FAKE_DOCKER).unwrap();
        fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
        // A backing-service catalog with a managed volume and no gateway aliases.
        for (name, volume, mounts) in [
            (
                "fixture-db",
                "[volumes.data]\nmount = '/data'\nnamed = true\npersist = true\n",
                "    volumes:\n      - {{ project_name }}-{{ service_name }}-data:/data\n",
            ),
            ("fixture-workspace", "", ""),
        ] {
            let catalog = root.join("infra/dev/catalog").join(name);
            fs::create_dir_all(&catalog).unwrap();
            fs::write(
                catalog.join("service.toml"),
                format!("[service]\nname = '{name}'\n[capabilities]\nexec_target = true\n{volume}"),
            )
            .unwrap();
            fs::write(catalog.join("compose.fragment.yml"), format!("services:\n  {{{{ service_name }}}}:\n    image: example.invalid/{name}:synthetic\n{mounts}")).unwrap();
        }
        Self {
            _temp: temp,
            root,
            home,
            state,
            bin,
        }
    }

    fn manifest(&self, scope: &str, extra_secrets: &str, delivery: &str, vault_path: bool) {
        let vault_path = if vault_path {
            "path = '.effigy/secrets/local.vault'"
        } else {
            ""
        };
        let secret_policy = format!("delivery = '{delivery}'\nruntime_dir = '/run/effigy/secrets'");
        fs::write(
            self.root.join("effigy.toml"),
            format!(
                r#"
[secrets]
backend = 'effigy-vault'
[secrets.vault]
{vault_path}
[secrets.keys.jwt]
targets = ['tasks', 'containers', 'rhai']
required = true
container_environments = {scope}
[secrets.keys.optional_jwt]
targets = ['containers']
container_environments = {scope}
{extra_secrets}

[containers]
default = 'hybrid'
[containers.stack]
primary_service = 'workspace'
project_name = 'workspace-project'
working_dir = '/workspace'
[containers.stack.services.workspace]
catalog = 'fixture-workspace'
[containers.stack.services.db]
catalog = 'fixture-db'
[containers.stack.secrets]
{secret_policy}

[containers.hybrid]
primary_service = 'helper'
project_name = 'hybrid-project'
working_dir = '/workspace'
data_from = 'stack'
[containers.hybrid.services.db]
catalog = 'fixture-db'
[containers.hybrid.services.helper]
catalog = 'fixture-workspace'

[containers.test-db]
primary_service = 'db'
project_name = 'test-db-project'
working_dir = '/workspace'
[containers.test-db.services.db]
catalog = 'fixture-db'
[containers.test-db.secrets]
{secret_policy}

[systems]
default = 'fixture'
[systems.fixture]
default_workspace = 'hybrid'
[systems.fixture.workspaces.hybrid]
container = 'hybrid'
working_dir = '/workspace'
[systems.fixture.workspaces.test-db]
container = 'test-db'
working_dir = '/workspace'

[tasks.hybrid_probe]
run = 'printf "task reached\n"'
workspace = 'hybrid'

[tasks.test_db_probe]
run = 'printf "task reached\n"'
workspace = 'test-db'

[tasks.task_probe]
run = 'test "$JWT" = "synthetic-""jwt-value" && printf "task saw its key\n"'
run_in = 'host'
"#
            ),
        )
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

    fn run(&self, args: &[&str], unlocked: bool) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
        command
            .env_clear()
            .current_dir(&self.root)
            .args(args)
            .env("HOME", &self.home)
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("EFFIGY_COMPOSE_BACKEND", "docker")
            .env("DOCKER_HOST", "tcp://127.0.0.1:1")
            .env("EFFIGY_TEST_CONTAINERS_HOME", self.home.join(".effigy"))
            .env("EFFIGY_TEST_SKIP_WORKSPACE_EFFIGY_HANDOFF", "1")
            .env("BARGE_STATE_DIR", self.home.join("barge"))
            .env("CI", "1")
            .env("EFFIGY_DISABLE_HOST_CONTAINER_LEASE", "1")
            .env("NO_COLOR", "1")
            .env("FAKE_REPO", &self.root)
            .env("FAKE_STATE", &self.state)
            .env("EFFIGY_SECRETS_REQUIRED", "1")
            .stdin(Stdio::null());
        if unlocked {
            command.env("EFFIGY_SECRET_PASSPHRASE", PASSPHRASE);
        }
        command
            .output_owned()
            .expect("run Effigy against private fake Docker")
    }

    fn success(&self, output: &Output) -> String {
        let message = transcript(output);
        assert!(
            output.status.success(),
            "{message}\nDocker calls:\n{}",
            self.calls()
        );
        assert!(
            !message.contains(PASSPHRASE) && !message.contains(JWT) && !message.contains(LEGACY),
            "{message}"
        );
        message
    }

    fn delivery(&self, name: &str) -> String {
        let project = if name == "stack" {
            "workspace-project".into()
        } else {
            format!("{name}-project")
        };
        fs::read_to_string(self.state.join(format!("delivery-{project}"))).unwrap_or_default()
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
printf '%s\n' "$*" >> "$FAKE_STATE/calls"
case " $* " in
  *' volume ls '*) [ ! -f "$FAKE_STATE/volume" ] || echo workspace-project-db-data; exit 0 ;;
  *' volume inspect '*) cat "$FAKE_STATE/volume"; exit 0 ;;
  *' volume create '*)
    printf '[{"Name":"workspace-project-db-data","Labels":{"com.effigy.repo-root":"%s","com.effigy.project":"workspace-project","com.docker.compose.project":"workspace-project"}}]\n' "$FAKE_REPO" > "$FAKE_STATE/volume"
    exit 0 ;;
esac
project='' subcmd='' previous='' last=''
for arg in "$@"; do
  case "$previous" in -p|--project-name) project=$arg ;; esac
  case "$arg" in
    label=com.docker.compose.project=*) project=${arg#label=com.docker.compose.project=} ;;
    up|down|ps|inspect|exec) [ -n "$subcmd" ] || subcmd=$arg ;;
  esac
  previous=$arg
  last=$arg
done
case "$last" in
  *-project-workspace-1|*-project-db-1|*-project-helper-1) project=${last%-*-1} ;;
esac
if [ "$subcmd" = inspect ] && [ -z "$project" ] && [ -f "$FAKE_STATE/project-$last" ]; then
  read -r project < "$FAKE_STATE/project-$last"
fi
case "$project" in
  workspace-project) service=workspace; id=$(printf '%064d' 0 | tr 0 a) ;;
  hybrid-project) service=helper; id=$(printf '%064d' 0 | tr 0 b) ;;
  test-db-project) service=db; id=$(printf '%064d' 0 | tr 0 c) ;;
  *) service=''; id='' ;;
esac
case "$subcmd" in
  up)
    [ -n "$project" ]
    : > "$FAKE_STATE/running-$project"
    printf '%s\n' "$project" > "$FAKE_STATE/project-$id"
    printf 'JWT=%s LEGACY=%s\n%s\n' "${JWT-unset}" "${LEGACY-unset}" "$*" > "$FAKE_STATE/delivery-$project"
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
