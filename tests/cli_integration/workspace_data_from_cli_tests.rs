#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use effigy_test_support::{process::FixtureCommandExt, Fixture};

#[test]
fn workspace_data_from_managed_lifecycle_checks_source_and_keeps_borrowed_data() {
    let fixture = VolumeFixture::new();
    let run = |args: &[&str]| fixture.run(args);
    let volume_file = fixture.state.join("volume");
    let calls_file = fixture.state.join("calls");
    for args in [
        &["--plan", "dev"][..],
        &["--plan", "dev:hybrid:release"][..],
        &["--json", "container", "hybrid", "hosts"][..],
    ] {
        fixture.success(&run(args));
    }
    assert!(fixture.calls().is_empty(), "planning and hosts are offline");
    let name = "workspace-project-db-data";
    let foreign = fixture.root.join("foreign");
    let checkout = &fixture.root;
    let local = serde_json::json!({
        "Name": name,
        "Driver": "local",
        "Mountpoint": format!("/var/lib/docker/volumes/{name}/_data"),
        "Options": null,
        "Labels": {
            "com.effigy.repo-root": checkout,
            "com.docker.compose.project": "workspace-project",
        }
    });
    let mut bound = local.clone();
    bound["Options"] = serde_json::json!({"type":"none","o":"bind","device":"/tmp"});
    let mut wrong_checkout = local.clone();
    wrong_checkout["Labels"]["com.effigy.repo-root"] = serde_json::json!(foreign);
    let mut wrong_project = local.clone();
    wrong_project["Labels"]["com.docker.compose.project"] = serde_json::json!("foreign-project");
    let mut project_only = local.clone();
    project_only["Labels"]
        .as_object_mut()
        .unwrap()
        .remove("com.effigy.repo-root");
    let mut missing_options = local.clone();
    missing_options.as_object_mut().unwrap().remove("Options");
    fs::write(
        fixture.state.join("running-workspace-project"),
        "owner is live",
    )
    .unwrap();
    for (metadata, reason) in [
        (wrong_checkout, "belongs to checkout"),
        (wrong_project, "cannot verify ownership"),
        (project_only, "cannot verify ownership"),
        (bound, "cannot prove backend source"),
        (missing_options, "cannot prove backend source"),
    ] {
        fs::write(&volume_file, serde_json::json!([metadata]).to_string()).unwrap();
        fs::write(&calls_file, "").unwrap();
        let output = run(&["dev", "--headless"]);
        let text = transcript(&output);
        assert!(
            !output.status.success() && text.contains(reason),
            "{text}\n{}",
            fixture.calls()
        );
        let calls = fixture.calls();
        assert!(calls.contains(&format!("volume inspect {name}")), "{calls}");
        assert!(
            !calls.lines().any(|line| line
                .split_whitespace()
                .any(|arg| matches!(arg, "up" | "down" | "create" | "rm"))),
            "{calls}"
        );
        assert!(fixture.state.join("running-workspace-project").is_file());
    }

    fs::remove_file(fixture.state.join("running-workspace-project")).unwrap();
    let data = serde_json::json!([local]).to_string();
    fs::write(&volume_file, &data).unwrap();
    fs::write(&calls_file, "").unwrap();
    fixture.success(&run(&["dev", "--headless"]));
    assert!(fixture.root.join("api-ready").is_file() || fixture.root.join("jobs-ready").is_file());
    let calls = fixture.calls();
    let downs = calls
        .lines()
        .filter(|line| line.split_whitespace().any(|arg| arg == "down"))
        .collect::<Vec<_>>();
    assert_eq!(downs.len(), 1, "{calls}");
    assert!(downs[0].contains("hybrid-project"), "{calls}");
    assert!(
        !downs[0]
            .split_whitespace()
            .any(|arg| arg == "-v" || arg == "--volumes"),
        "{calls}"
    );
    assert!(
        !calls
            .lines()
            .any(|line| line.contains("volume create") && line.ends_with(name))
            && !calls.contains("volume rm"),
        "{calls}"
    );
    assert!(!fixture.state.join("running-hybrid-project").exists());
    assert_eq!(fs::read_to_string(&volume_file).unwrap(), data);

    fixture.success(&run(&["container", "hybrid", "up", "--detach"]));
    fs::write(&calls_file, "").unwrap();
    fixture.success(&run(&["dev", "--headless"]));
    let calls = fixture.calls();
    assert!(
        !calls
            .lines()
            .any(|line| line.split_whitespace().any(|arg| arg == "down")),
        "the run borrowed an already persistent stack: {calls}"
    );
    assert!(fixture.state.join("running-hybrid-project").is_file());
    fixture.success(&run(&["container", "hybrid", "down"]));
    assert_eq!(fs::read_to_string(&volume_file).unwrap(), data);
}

struct VolumeFixture {
    _temp: Fixture,
    home: Fixture,
    root: PathBuf,
    state: PathBuf,
    bin: PathBuf,
}

impl VolumeFixture {
    fn new() -> Self {
        let temp = Fixture::workspace("effigy-workspace-data-from-").unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = Fixture::short_home("e1331-").unwrap();
        let state = root.join("state");
        let bin = root.join("bin");
        for directory in [&state, &bin] {
            fs::create_dir(directory).unwrap();
        }

        let catalog = root.join("infra/dev/catalog/fixture-db");
        fs::create_dir_all(&catalog).unwrap();
        fs::write(
            catalog.join("service.toml"),
            "[service]\nname = 'fixture-db'\n[capabilities]\nexec_target = true\n[volumes.data]\nmount = '/data'\nnamed = true\npersist = true\n",
        ).unwrap();
        fs::write(
            catalog.join("compose.fragment.yml"),
            "services:\n  {{ service_name }}:\n    image: example.invalid/fixture-db:synthetic\n    volumes:\n      - {{ project_name }}-{{ service_name }}-data:/data\n",
        ).unwrap();
        fs::write(root.join("effigy.toml"), MANIFEST).unwrap();
        let docker = bin.join("docker");
        fs::write(&docker, FAKE_DOCKER).unwrap();
        fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
        let wrapper = bin.join("effigy");
        fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nPATH='{}':/usr/bin:/bin\nexport PATH\nexec '{}' \"$@\"\n",
                bin.display(),
                env!("CARGO_BIN_EXE_effigy")
            ),
        )
        .unwrap();
        fs::set_permissions(wrapper, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            _temp: temp,
            home,
            root,
            state,
            bin,
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_effigy"))
            .env_clear()
            .current_dir(&self.root)
            .args(args)
            .env("HOME", self.home.path())
            .env("TMPDIR", self.home.path())
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("EFFIGY_EXECUTABLE", self.bin.join("effigy"))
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
            .stdin(Stdio::null())
            .output_owned()
            .unwrap()
    }

    fn success(&self, output: &Output) {
        assert!(
            output.status.success(),
            "{}\nDocker calls:\n{}",
            transcript(output),
            self.calls()
        );
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.state.join("calls")).unwrap_or_default()
    }
}

fn transcript(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

const MANIFEST: &str = r#"
[containers]
default = 'stack'

[containers.stack]
primary_service = 'db'
project_name = 'workspace-project'
working_dir = '/workspace'
[containers.stack.services.db]
catalog = 'fixture-db'

[containers.hybrid]
primary_service = 'db'
project_name = 'hybrid-project'
working_dir = '/workspace'
data_from = 'stack'
[containers.hybrid.services.db]
catalog = 'fixture-db'
[containers.hybrid.lifecycle]
on_task_exit = 'stop'
detach_timeout_secs = 1

[systems]
default = 'dev'
[systems.dev]
container = 'stack'
default_workspace = 'app'
working_dir = '/workspace'
[systems.dev.workspaces.app]
[systems.dev.workspaces.hybrid]
container = 'hybrid'

[tasks.dev]
mode = 'tui'
workspace = 'hybrid'
container_lifecycle = true
health_wait = false
concurrent = [
  { name = 'api', run = 'printf api > api-ready', run_in = 'host', after = ['environment'], shutdown_on_exit = true },
  { name = 'jobs', run = 'printf jobs > jobs-ready', run_in = 'host', after = ['environment'], shutdown_on_exit = true },
]

[tasks."dev:hybrid:release"]
workspace = 'hybrid'
run = 'true'
"#;

const FAKE_DOCKER: &str = r#"#!/bin/sh
set -eu
printf '%s\n' "$*" >> "$FAKE_STATE/calls"
case " $* " in
  *' volume ls --quiet '*)
    [ ! -f "$FAKE_STATE/volume" ] || echo workspace-project-db-data
    if [ -d "$FAKE_STATE/created-volumes" ]; then
      for vol_file in "$FAKE_STATE/created-volumes"/*; do
        [ -f "$vol_file" ] || continue
        printf '%s\n' "${vol_file##*/}"
      done
    fi
    exit 0 ;;
  *' volume ls '*)
    for arg in "$@"; do
      case "$arg" in
        label=*=*)
          filter=${arg#label=}
          key=${filter%%=*}
          value=${filter#*=}
          if [ -f "$FAKE_STATE/volume" ] && grep -Fq "\"$key\":\"$value\"" "$FAKE_STATE/volume"; then
            echo workspace-project-db-data
          fi
          if [ -d "$FAKE_STATE/created-volumes" ]; then
            for vol_file in "$FAKE_STATE/created-volumes"/*; do
              [ -f "$vol_file" ] || continue
              if grep -Fq "\"$key\":\"$value\"" "$vol_file"; then
                printf '%s\n' "${vol_file##*/}"
              fi
            done
          fi
          ;;
      esac
    done
    exit 0 ;;
  *' volume inspect '*)
    printf '['
    sep=''
    for arg in "$@"; do
      case "$arg" in
        workspace-project-db-data)
          if [ -f "$FAKE_STATE/volume" ]; then
            body=$(sed 's/^\[//; s/\]$//' "$FAKE_STATE/volume")
            printf '%s%s' "$sep" "$body"
            sep=','
          fi
          ;;
        *)
          if [ -f "$FAKE_STATE/created-volumes/$arg" ]; then
            printf '%s' "$sep"
            cat "$FAKE_STATE/created-volumes/$arg"
            sep=','
          fi
          ;;
      esac
    done
    printf ']\n'
    exit 0 ;;
  *' volume create '*)
    mkdir -p "$FAKE_STATE/created-volumes"
    labels_json=''
    label_sep=''
    expect_label=0
    vol_name=''
    for arg in "$@"; do
      if [ "$expect_label" -eq 1 ]; then
        lkey="${arg%%=*}"
        lval="${arg#*=}"
        labels_json="${labels_json}${label_sep}\"${lkey}\":\"${lval}\""
        label_sep=','
        expect_label=0
        continue
      fi
      case "$arg" in
        --label) expect_label=1 ;;
        *) vol_name="$arg" ;;
      esac
    done
    case "$vol_name" in
      workspace-project-db-data|'') exit 70 ;;
    esac
    printf '{"Name":"%s","Driver":"local","Options":null,"Labels":{%s},"Mountpoint":"/var/lib/docker/volumes/%s/_data"}' "$vol_name" "$labels_json" "$vol_name" > "$FAKE_STATE/created-volumes/$vol_name"
    exit 0 ;;
  *' volume rm '*) exit 70 ;;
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
  *-project-workspace-1|*-project-db-1) project=${last%-*-1} ;;
esac
if [ "$subcmd" = inspect ] && [ -z "$project" ] && [ -f "$FAKE_STATE/project-$last" ]; then
  read -r project < "$FAKE_STATE/project-$last"
fi
case "$project" in
  workspace-project) service=db; id=$(printf '%064d' 0 | tr 0 a) ;;
  hybrid-project) service=db; id=$(printf '%064d' 0 | tr 0 b) ;;
  *) service=''; id='' ;;
esac
case "$subcmd" in
  up)
    [ -n "$project" ]
    : > "$FAKE_STATE/running-$project"
    printf '%s\n' "$project" > "$FAKE_STATE/project-$id"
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
      *'which sh') printf '/bin/sh\n' ;;
      *'which '*) exit 1 ;;
    esac ;;
  *) case "$*" in *version*) printf 'Docker Compose version v2.30.0\n' ;; esac ;;
esac
exit 0
"#;
