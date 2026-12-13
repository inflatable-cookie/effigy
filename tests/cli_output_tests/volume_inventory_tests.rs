use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use effigy_test_support::process::FixtureCommandExt;
use serde_json::{json, Value};

#[test]
fn global_volume_prune_removes_from_the_backend_that_listed_each_orphan() {
    let fixture = effigy_test_support::Fixture::new("effigy-volume-routing-")
        .expect("private volume fixture");
    let root = fixture.path();
    for dir in ["bin", "home", "colima"] {
        fs::create_dir(root.join(dir)).expect("create fixture directory");
    }
    for (backend, name) in [("docker", "docker-cache"), ("colima", "colima-cache")] {
        let executable = root.join("bin").join(backend);
        fs::write(&executable, FAKE_RUNTIME).expect("write fake provider");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))
            .expect("make fake provider executable");
        let inspect = json!([{
            "Name": name,
            "Labels": {
                "com.effigy.managed": "true",
                "com.effigy.persist": "false",
                "com.effigy.repo-root": root.join("removed-checkout"),
            },
        }]);
        fs::write(
            root.join(format!("{backend}-inspect.json")),
            inspect.to_string(),
        )
        .expect("seed provider's unique orphan");
    }

    let expected = BTreeSet::from([
        ("colima-cache", "containerd", "effigy"),
        ("docker-cache", "docker", "docker"),
    ]);
    let list = run_volume(root, &["list", "--global", "--orphans"]);
    assert_eq!(list["complete"], true, "{list}");
    assert_eq!(list["volume_count"], 2, "{list}");
    assert_eq!(reported_endpoints(&list), expected, "{list}");
    assert_volume_calls(root, false);

    fs::write(root.join("calls"), "").expect("reset provider call log");
    let prune = run_volume(root, &["prune", "--global", "--orphans", "--yes"]);
    assert_eq!(prune["removed_count"], 2, "{prune}");
    assert_eq!(reported_endpoints(&prune), expected, "{prune}");
    assert_volume_calls(root, true);
}

fn run_volume(root: &Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .args(["--json", "container", "volume"])
        .args(args)
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env("EFFIGY_TEST_CONTAINERS_HOME", root.join("home/.effigy"))
        .env("COLIMA_HOME", root.join("colima"))
        .env("DOCKER_CONFIG", root.join("home/.docker"))
        // Make the Docker endpoint participate without a real socket or daemon.
        .env("DOCKER_HOST", "tcp://127.0.0.1:9")
        .env_remove("DOCKER_CONTEXT")
        .env("EFFIGY_COMPOSE_BACKEND", "docker")
        .env("VOLUME_FIXTURE", root)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .output_owned()
        .expect("run effigy against fake providers");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope: Value = serde_json::from_str(&stdout).expect("command JSON");
    envelope["result"].clone()
}

fn reported_endpoints(report: &Value) -> BTreeSet<(&str, &str, &str)> {
    report["volumes"]
        .as_array()
        .expect("volume rows")
        .iter()
        .map(|row| {
            (
                row["name"].as_str().expect("volume name"),
                row["backend"].as_str().expect("volume backend"),
                row["profile"].as_str().expect("volume profile"),
            )
        })
        .collect()
}

fn assert_volume_calls(root: &Path, prune: bool) {
    let log = fs::read_to_string(root.join("calls")).expect("read provider calls");
    let mut calls = log
        .lines()
        .filter(|line| line.contains(" volume "))
        .collect::<Vec<_>>();
    calls.sort_unstable();
    let mut expected = vec![
        "colima nerdctl --profile effigy -- volume inspect colima-cache",
        "colima nerdctl --profile effigy -- volume ls --format {{.Name}}",
        "docker volume inspect docker-cache",
        "docker volume ls --format {{.Name}}",
    ];
    if prune {
        expected.extend([
            "colima nerdctl --profile effigy -- volume rm colima-cache",
            "docker volume rm docker-cache",
        ]);
        expected.sort_unstable();
    }
    assert_eq!(calls, expected);
}

// The fake tools never forward a command. Each provider knows just its own
// volume and records any removal so a misrouted call fails the test.
const FAKE_RUNTIME: &str = r#"#!/bin/sh
set -eu
provider="${0##*/}"
printf '%s %s\n' "$provider" "$*" >> "$VOLUME_FIXTURE/calls"
if [ "$provider" = colima ]; then
    if [ "$*" = 'list --json' ]; then
        printf '%s\n' '{"name":"effigy","status":"Running","runtime":"containerd","cpus":2,"memory":2147483648,"disk":10737418240}' \
                      '{"name":"sleeping","status":"Stopped","runtime":"containerd","cpus":2,"memory":2147483648,"disk":10737418240}'
        exit 0
    fi
    [ "$#" -ge 4 ] && [ "$1 $2 $3 $4" = 'nerdctl --profile effigy --' ] || exit 1
    shift 4
fi
name="$provider-cache"
case "$*" in
    'ps --format '*) exit 0 ;;
    'volume ls --format {{.Name}}') printf '%s\n' "$name" ;;
    "volume inspect $name") cat "$VOLUME_FIXTURE/$provider-inspect.json" ;;
    "volume rm $name") exit 0 ;;
    *) printf 'unexpected %s call: %s\n' "$provider" "$*" >&2; exit 1 ;;
esac
"#;
