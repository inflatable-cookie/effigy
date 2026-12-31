use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use effigy_test_support::process::FixtureCommandExt;
use serde_json::{json, Value};

#[test]
fn global_volume_prune_removes_from_the_backend_that_listed_each_orphan() {
    let fixture = runtime_fixture();
    let root = fixture.path();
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

#[test]
fn volume_prune_skips_each_failed_endpoint_and_removes_only_proven_orphans() {
    for (probe, stage) in [
        ("ps", "container-list"),
        ("inspect", "container-inspect"),
        ("volume ls", "volume-list"),
        ("volume inspect", "volume-inspect"),
    ] {
        let fixture = runtime_fixture();
        let root = fixture.path();
        fs::write(root.join("docker-failure"), probe).unwrap();
        fs::write(root.join("docker-ps"), "debug\tUp 1 second\t\t\t\t\t\n").unwrap();
        fs::write(
            root.join("colima-ps"),
            "web\tUp 1 second\t\tlive-project\t\tapp\tfalse\n",
        )
        .unwrap();
        fs::write(
            root.join("colima-mounts"),
            r#"[{"Mounts":[{"Type":"volume","Name":"efv-mounted","Destination":"/cache"}]}]"#,
        )
        .unwrap();

        seed_protected_volumes(root, "colima", "colima-cache");
        let report = run_cleanup(
            root,
            "volume",
            &["prune", "--global", "--orphans", "--yes"],
            1,
        );
        assert_eq!(report["complete"], false, "{report}");
        assert!(
            report["failures"]
                .as_array()
                .unwrap()
                .iter()
                .any(|failure| { failure["profile"] == "docker" && failure["stage"] == stage }),
            "{report}"
        );
        assert_eq!(report["removed_count"], 1, "{report}");
        assert_removals(
            root,
            &["colima nerdctl --profile effigy -- volume rm colima-cache"],
        );
    }
}

#[test]
fn stopped_container_mount_is_protected_without_blocking_other_volumes() {
    let fixture = runtime_fixture();
    let root = fixture.path();
    fs::write(
        root.join("docker-ps"),
        "stopped\tExited (0) 1 hour ago\t\t\t\t\t\n",
    )
    .unwrap();
    fs::write(
        root.join("docker-mounts"),
        r#"[{"Mounts":[{"Type":"volume","Name":"docker-cache","Destination":"/cache"}]}]"#,
    )
    .unwrap();
    let report = run_volume(root, &["prune", "--global", "--orphans", "--yes"]);
    assert_eq!(report["removed_count"], 1, "{report}");
    assert!(
        report["volumes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "docker-cache" && v["in_use"] == true && v["removed"] == false),
        "{report}"
    );
    assert_removals(
        root,
        &["colima nerdctl --profile effigy -- volume rm colima-cache"],
    );
}

#[test]
fn in_use_removal_refusal_does_not_block_later_volumes() {
    let fixture = runtime_fixture();
    let root = fixture.path();
    fs::write(root.join("docker-volumes"), "docker-cache\ndocker-extra\n").unwrap();
    fs::write(root.join("docker-in-use"), "docker-cache").unwrap();
    for name in ["docker-cache", "docker-extra"] {
        write_volume(
            root,
            "docker",
            name,
            json!({
                "com.effigy.managed": "true",
                "com.effigy.persist": "false",
                "com.effigy.repo-root": root.join("removed-checkout"),
            }),
        );
    }
    let report = run_cleanup(
        root,
        "volume",
        &["prune", "--global", "--orphans", "--yes"],
        1,
    );
    assert_eq!(report["removed_count"], 2, "{report}");
    assert_eq!(report["failures"][0]["stage"], "volume-in-use", "{report}");
    assert_removals(
        root,
        &[
            "colima nerdctl --profile effigy -- volume rm colima-cache",
            "docker volume rm docker-cache",
            "docker volume rm docker-extra",
        ],
    );
}

#[test]
fn global_prunes_keep_volumes_when_the_checkout_mount_is_unavailable() {
    let fixture = runtime_fixture();
    let root = fixture.path();
    // Use a fresh, absent mount name without creating anything at a host
    // mount root. The fake runtime only supplies the checkout label.
    let checkout = Path::new("/Volumes")
        .join(root.file_name().unwrap())
        .join("worktrees/checkout");
    fs::write(root.join("colima-volumes"), "efv-offline\n").unwrap();
    fs::write(root.join("docker-volumes"), "").unwrap();
    write_volume(
        root,
        "colima",
        "efv-offline",
        json!({
            "com.effigy.managed": "true",
            "com.effigy.project": "offline-dev",
            "com.effigy.volume-name": "efv-offline",
            "com.effigy.persist": "false",
            "com.effigy.repo-root": checkout,
        }),
    );
    for (command, args) in [
        ("volume", &["prune", "--global", "--orphans", "--yes"][..]),
        ("cache", &["prune", "--global", "--yes"][..]),
    ] {
        let report = run_cleanup(root, command, args, 0);
        assert_eq!(report["removed_count"], 0, "{report}");
        assert_eq!(report["complete"], true, "{report}");
        assert!(
            report["warnings"]
                .to_string()
                .contains("checkout mount under `/Volumes` could not be confirmed"),
            "{report}"
        );
    }
    assert_removals(root, &[]);
}

#[test]
fn global_volume_prune_preserves_effects_when_either_endpoint_refuses_removal() {
    for (failed, profile, survivor) in [
        ("colima", "effigy", "docker"),
        ("docker", "docker", "colima"),
    ] {
        let fixture = runtime_fixture();
        let root = fixture.path();
        let failed_volume = format!("{failed}-cache");
        let survivor_volume = format!("{survivor}-cache");
        let skipped_volume = format!("{failed}-extra");
        fs::write(root.join(format!("{failed}-failure")), "volume rm").unwrap();
        fs::write(
            root.join(format!("{failed}-volumes")),
            format!("{failed_volume}\n{skipped_volume}\n"),
        )
        .unwrap();
        for name in [&failed_volume, &skipped_volume] {
            write_volume(
                root,
                failed,
                name,
                json!({
                    "com.effigy.managed": "true",
                    "com.effigy.persist": "false",
                    "com.effigy.repo-root": root.join("removed-checkout"),
                }),
            );
        }
        let report = run_cleanup(
            root,
            "volume",
            &["prune", "--global", "--orphans", "--yes"],
            1,
        );
        assert_eq!(report["complete"], false, "{report}");
        assert_eq!(report["removed_count"], 1, "{report}");
        assert_eq!(report["skipped_count"], 2, "{report}");
        let failure = &report["failures"][0];
        assert_eq!(failure["profile"], profile, "{report}");
        assert_eq!(failure["stage"], "volume-remove", "{report}");
        assert!(
            failure["error"].as_str().unwrap().contains(&failed_volume),
            "{report}"
        );
        let rows = report["volumes"].as_array().unwrap();
        assert!(
            rows.iter()
                .any(|row| row["name"] == survivor_volume && row["removed"] == true),
            "{report}"
        );
        assert!(
            rows.iter()
                .any(|row| row["name"] == failed_volume && row["removed"] == false),
            "{report}"
        );
        assert_removals(
            root,
            &[
                "colima nerdctl --profile effigy -- volume rm colima-cache",
                "docker volume rm docker-cache",
            ],
        );
    }
}

#[test]
fn volume_and_cache_prune_fail_when_their_targets_cannot_be_read() {
    let fixture = runtime_fixture();
    let root = fixture.path();
    fs::write(root.join("colima-failure"), "volume ls").unwrap();
    fs::write(root.join("docker-failure"), "ps").unwrap();
    let global = run_cleanup(
        root,
        "volume",
        &["prune", "--global", "--orphans", "--yes"],
        1,
    );
    assert!(global.is_null(), "{global}");
    let selected = run_cleanup(root, "cache", &["list", "--global"], 1);
    assert!(selected.is_null(), "{selected}");
    assert_removals(root, &[]);
}

#[test]
fn global_cache_list_succeeds_on_its_target_and_partial_prune_keeps_live_checkouts() {
    let fixture = runtime_fixture();
    let root = fixture.path();
    fs::write(root.join("docker-failure"), "ps").unwrap();
    fs::write(
        root.join("colima-ps"),
        "web\tUp 1 second\t\tlive-project\t\tapp\tfalse\n",
    )
    .unwrap();
    fs::write(
        root.join("colima-mounts"),
        r#"[{"Mounts":[{"Type":"volume","Name":"efv-mounted","Destination":"/cache"}]}]"#,
    )
    .unwrap();

    seed_protected_volumes(root, "colima", "efv-disposable");
    let list = run_cleanup(root, "cache", &["list", "--global"], 0);
    assert_eq!(list["complete"], false, "{list}");
    assert_eq!(list["failures"][0]["profile"], "docker", "{list}");
    assert_eq!(list["cache_count"], 10, "{list}");

    let prune = run_cleanup(root, "cache", &["prune", "--global", "--yes"], 1);
    assert_eq!(prune["complete"], false, "{prune}");
    assert_eq!(prune["removed_count"], 1, "{prune}");
    let warnings = prune["warnings"].to_string();
    for reason in [
        "existing checkout",
        "no `com.effigy.repo-root",
        "must be absolute",
        "could not be resolved",
        "persist=false",
    ] {
        assert!(warnings.contains(reason), "{warnings}");
    }
    assert_removals(
        root,
        &["colima nerdctl --profile effigy -- volume rm efv-disposable"],
    );
}

#[test]
fn dormant_volume_prune_continues_on_the_checkout_verified_endpoint() {
    for (probe, stage) in [
        ("volume inspect", "volume-inspect"),
        ("volume rm", "volume-remove"),
    ] {
        let fixture = runtime_fixture();
        let root = fixture.path().canonicalize().unwrap();
        fs::write(
            root.join("effigy.toml"),
            r#"
[containers]
default = "web"

[containers.web]
project_name = "fixture-dev"
primary_service = "workspace"

[containers.web.services.workspace]
catalog = "workspace-rust-bun"
working_subdir = "."
"#,
        )
        .unwrap();
        fs::write(root.join("docker-failure"), probe).unwrap();
        for provider in ["docker", "colima"] {
            let name = format!("{provider}-stale");
            fs::write(
                root.join(format!("{provider}-volumes")),
                format!("{name}\n"),
            )
            .unwrap();
            write_volume(
                &root,
                provider,
                &name,
                json!({
                    "com.effigy.managed": "true",
                    "com.effigy.repo-root": root,
                    "com.effigy.project": "fixture-dev",
                    "com.effigy.service": "workspace",
                    "com.effigy.mount-target": "/old-cache",
                    "com.effigy.persist": "false",
                }),
            );
        }
        let prune = run_cleanup(&root, "volume", &["prune", "--dormant", "--yes"], 1);
        assert_eq!(prune["complete"], false, "{prune}");
        assert_eq!(prune["removed_count"], 1, "{prune}");
        assert_eq!(prune["failures"][0]["stage"], stage, "{prune}");
        let mut expected = vec!["colima nerdctl --profile effigy -- volume rm colima-stale"];
        if stage == "volume-remove" {
            expected.push("docker volume rm docker-stale");
        }
        assert_removals(&root, &expected);
    }
}

fn seed_protected_volumes(root: &Path, provider: &str, disposable: &str) {
    let names = [
        disposable,
        "efv-running",
        "efv-mounted",
        "efv-stopped-checkout",
        "efv-persistent",
        "efv-db-data",
        "efv-relative",
        "efv-unresolved",
        "efv-no-root",
        "efv-checkout-label",
    ];
    fs::write(
        root.join(format!("{provider}-volumes")),
        names.join("\n") + "\n",
    )
    .unwrap();
    let gone = root.join("removed-checkout");
    let live = root.join("live-checkout");
    fs::create_dir(&live).unwrap();
    fs::write(live.join("effigy.toml"), "[tasks]\n").unwrap();
    let file = live.join("not-a-directory");
    fs::write(&file, "").unwrap();
    for name in names {
        let mut labels = json!({
            "com.effigy.managed": "true",
            "com.effigy.project": if name == "efv-running" { "live-project" } else { "gone-project" },
            "com.effigy.volume-name": name,
            "com.effigy.repo-root": gone,
            "com.effigy.persist": if name == "efv-persistent" { "true" } else { "false" },
        });
        match name {
            "efv-stopped-checkout" => labels["com.effigy.repo-root"] = json!(live),
            "efv-checkout-label" => labels["com.effigy.checkout"] = json!(live),
            "efv-relative" => labels["com.effigy.repo-root"] = json!("relative"),
            "efv-unresolved" => labels["com.effigy.repo-root"] = json!(file.join("checkout")),
            "efv-db-data" => {
                labels.as_object_mut().unwrap().remove("com.effigy.persist");
            }
            "efv-no-root" => {
                labels
                    .as_object_mut()
                    .unwrap()
                    .remove("com.effigy.repo-root");
            }
            _ => {}
        }
        write_volume(root, provider, name, labels);
    }
}

fn write_volume(root: &Path, provider: &str, name: &str, labels: Value) {
    let inspect = json!({"Name": name, "Labels": labels, "UsageData": {"Size": 1024}});
    fs::write(
        root.join(format!("{provider}-{name}.json")),
        inspect.to_string(),
    )
    .unwrap();
}

fn runtime_fixture() -> effigy_test_support::Fixture {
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

    fixture
}

fn assert_removals(root: &Path, expected: &[&str]) {
    let log = fs::read_to_string(root.join("calls")).unwrap();
    let removals = log
        .lines()
        .filter(|line| line.contains(" volume rm "))
        .collect::<Vec<_>>();
    assert_eq!(removals, expected);
}

fn run_volume(root: &Path, args: &[&str]) -> Value {
    run_cleanup(root, "volume", args, 0)
}

fn run_cleanup(root: &Path, subject: &str, args: &[&str], status: i32) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
    if subject == "cache" {
        command.env_remove("EFFIGY_COMPOSE_BACKEND");
    } else {
        command.env("EFFIGY_COMPOSE_BACKEND", "docker");
    }
    let output = command
        .args(["--json", "container", subject])
        .args(args)
        .current_dir(root)
        .env("HOME", root.join("home"))
        .env("EFFIGY_TEST_CONTAINERS_HOME", root.join("home/.effigy"))
        .env("COLIMA_HOME", root.join("colima"))
        .env("DOCKER_CONFIG", root.join("home/.docker"))
        // Make the Docker endpoint participate without a real socket or daemon.
        .env("DOCKER_HOST", "tcp://127.0.0.1:9")
        .env_remove("DOCKER_CONTEXT")
        .env("VOLUME_FIXTURE", root)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .output_owned()
        .expect("run effigy against fake providers");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(status),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let envelope: Value = serde_json::from_str(&stdout).expect("command JSON");
    if status == 0 {
        envelope["result"].clone()
    } else {
        assert_eq!(envelope["ok"], false, "{envelope}");
        envelope["error"]["details"].clone()
    }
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
failure="$VOLUME_FIXTURE/$provider-failure"
if [ -f "$failure" ]; then
    case "$*" in
        "$(cat "$failure") "*) printf 'injected %s failure\n' "$provider" >&2; exit 1 ;;
    esac
fi
case "$*" in
    'ps --all --format '*|'ps --format '*)
        if [ -f "$VOLUME_FIXTURE/$provider-ps" ]; then cat "$VOLUME_FIXTURE/$provider-ps"; fi ;;
    'inspect '*)
        if [ -f "$VOLUME_FIXTURE/$provider-mounts" ]; then
            cat "$VOLUME_FIXTURE/$provider-mounts"
        else
            printf '%s\n' '[{"Mounts":[]}]'
        fi ;;
    'volume ls --format {{.Name}}')
        if [ -f "$VOLUME_FIXTURE/$provider-volumes" ]; then
            cat "$VOLUME_FIXTURE/$provider-volumes"
        else
            printf '%s\n' "$name"
        fi ;;
    'volume inspect '*)
        if [ ! -f "$VOLUME_FIXTURE/$provider-volumes" ] && [ "$*" = "volume inspect $name" ]; then
            cat "$VOLUME_FIXTURE/$provider-inspect.json"
        else
            shift 2
            printf '['
            separator=''
            for requested in "$@"; do
                printf '%s' "$separator"
                cat "$VOLUME_FIXTURE/$provider-$requested.json"
                separator=','
            done
            printf ']'
        fi ;;
    'volume rm '*)
        if [ -f "$VOLUME_FIXTURE/$provider-in-use" ] && [ "$3" = "$(cat "$VOLUME_FIXTURE/$provider-in-use")" ]; then
            printf 'Error response from daemon: remove %s: volume is in use\n' "$3" >&2; exit 1
        fi
        exit 0 ;;
    *) printf 'unexpected %s call: %s\n' "$provider" "$*" >&2; exit 1 ;;
esac
"#;
