use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use crate::fake_containers::Backend;
use crate::fake_volumes::FakeVolumes;

#[test]
fn global_volume_prune_removes_from_the_backend_that_listed_each_orphan() {
    let fixture = runtime_fixture();
    let expected = BTreeSet::from([
        ("colima-cache", "containerd", "effigy"),
        ("docker-cache", "docker", "docker"),
    ]);
    let list = run_volume(&fixture, &["list", "--global", "--orphans"]);
    assert_eq!(list["complete"], true, "{list}");
    assert_eq!(list["volume_count"], 2, "{list}");
    assert_eq!(reported_endpoints(&list), expected, "{list}");
    assert_volume_calls(&fixture, false);

    fixture.set("calls", "");
    let prune = run_volume(&fixture, &["prune", "--global", "--orphans", "--yes"]);
    assert_eq!(prune["removed_count"], 2, "{prune}");
    assert_eq!(reported_endpoints(&prune), expected, "{prune}");
    assert_volume_calls(&fixture, true);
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
        fixture.set("docker-failure", probe);
        fixture.set("docker-ps", "debug\tUp 1 second\t\t\t\t\t\n");
        fixture.set(
            "colima-ps",
            "web\tUp 1 second\t\tlive-project\t\tapp\tfalse\n",
        );
        fixture.set(
            "colima-mounts",
            r#"[{"Mounts":[{"Type":"volume","Name":"efv-mounted","Destination":"/cache"}]}]"#,
        );

        seed_protected_volumes(&fixture, "colima", "colima-cache");
        let report = run_cleanup(
            &fixture,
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
            &fixture,
            &["colima nerdctl --profile effigy -- volume rm colima-cache"],
        );
    }
}

#[test]
fn stopped_container_mount_is_protected_without_blocking_other_volumes() {
    let fixture = runtime_fixture();
    fixture.set("docker-ps", "stopped\tExited (0) 1 hour ago\t\t\t\t\t\n");
    fixture.set(
        "docker-mounts",
        r#"[{"Mounts":[{"Type":"volume","Name":"docker-cache","Destination":"/cache"}]}]"#,
    );
    let report = run_volume(&fixture, &["prune", "--global", "--orphans", "--yes"]);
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
        &fixture,
        &["colima nerdctl --profile effigy -- volume rm colima-cache"],
    );
}

#[test]
fn in_use_removal_refusal_does_not_block_later_volumes() {
    let fixture = runtime_fixture();
    fixture.set("docker-in-use", "docker-cache");
    fixture.volume("docker", "docker-extra", orphan(&fixture.root));
    let report = run_cleanup(
        &fixture,
        "volume",
        &["prune", "--global", "--orphans", "--yes"],
        1,
    );
    assert_eq!(report["removed_count"], 2, "{report}");
    assert_eq!(report["failures"][0]["stage"], "volume-in-use", "{report}");
    assert_removals(
        &fixture,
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
    let root = &fixture.root;
    // Use a fresh, absent mount name without creating anything at a host
    // mount root. The fake runtime only supplies the checkout label.
    let checkout = Path::new("/Volumes")
        .join(root.file_name().unwrap())
        .join("worktrees/checkout");
    forget_volumes(&fixture, "colima");
    forget_volumes(&fixture, "docker");
    fixture.volume(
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
        let report = run_cleanup(&fixture, command, args, 0);
        assert_eq!(report["removed_count"], 0, "{report}");
        assert_eq!(report["complete"], true, "{report}");
        assert!(
            report["warnings"]
                .to_string()
                .contains("checkout mount under `/Volumes` could not be confirmed"),
            "{report}"
        );
    }
    assert_removals(&fixture, &[]);
}

#[test]
fn global_volume_prune_preserves_effects_when_either_endpoint_refuses_removal() {
    for (failed, profile, survivor) in [
        ("colima", "effigy", "docker"),
        ("docker", "docker", "colima"),
    ] {
        let fixture = runtime_fixture();
        let failed_volume = format!("{failed}-cache");
        let survivor_volume = format!("{survivor}-cache");
        let skipped_volume = format!("{failed}-extra");
        fixture.set(&format!("{failed}-failure"), "volume rm");
        fixture.volume(failed, &skipped_volume, orphan(&fixture.root));
        let report = run_cleanup(
            &fixture,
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
            &fixture,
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
    fixture.set("colima-failure", "volume ls");
    fixture.set("docker-failure", "ps");
    let global = run_cleanup(
        &fixture,
        "volume",
        &["prune", "--global", "--orphans", "--yes"],
        1,
    );
    assert!(global.is_null(), "{global}");
    let selected = run_cleanup(&fixture, "cache", &["list", "--global"], 1);
    assert!(selected.is_null(), "{selected}");
    assert_removals(&fixture, &[]);
}

#[test]
fn global_cache_list_succeeds_on_its_target_and_partial_prune_keeps_live_checkouts() {
    let fixture = runtime_fixture();
    fixture.set("docker-failure", "ps");
    fixture.set(
        "colima-ps",
        "web\tUp 1 second\t\tlive-project\t\tapp\tfalse\n",
    );
    fixture.set(
        "colima-mounts",
        r#"[{"Mounts":[{"Type":"volume","Name":"efv-mounted","Destination":"/cache"}]}]"#,
    );

    seed_protected_volumes(&fixture, "colima", "efv-disposable");
    let list = run_cleanup(&fixture, "cache", &["list", "--global"], 0);
    assert_eq!(list["complete"], false, "{list}");
    assert_eq!(list["failures"][0]["profile"], "docker", "{list}");
    assert_eq!(list["cache_count"], 10, "{list}");

    let prune = run_cleanup(&fixture, "cache", &["prune", "--global", "--yes"], 1);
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
        &fixture,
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
        let root = fixture.root.canonicalize().unwrap();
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
        fixture.set("docker-failure", probe);
        for provider in ["docker", "colima"] {
            let name = format!("{provider}-stale");
            forget_volumes(&fixture, provider);
            fixture.volume(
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
        let prune = run_cleanup(&fixture, "volume", &["prune", "--dormant", "--yes"], 1);
        assert_eq!(prune["complete"], false, "{prune}");
        assert_eq!(prune["removed_count"], 1, "{prune}");
        assert_eq!(prune["failures"][0]["stage"], stage, "{prune}");
        let mut expected = vec!["colima nerdctl --profile effigy -- volume rm colima-stale"];
        if stage == "volume-remove" {
            expected.push("docker volume rm docker-stale");
        }
        assert_removals(&fixture, &expected);
    }
}

fn seed_protected_volumes(fixture: &FakeVolumes, provider: &str, disposable: &str) {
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
    forget_volumes(fixture, provider);
    let root = &fixture.root;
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
        fixture.volume(provider, name, labels);
    }
}

/// Labels of a volume whose checkout is gone.
fn orphan(root: &Path) -> Value {
    json!({
        "com.effigy.managed": "true",
        "com.effigy.persist": "false",
        "com.effigy.repo-root": root.join("removed-checkout"),
    })
}

/// One running and one stopped Colima profile beside Docker, and one orphan
/// in each running provider.
fn runtime_fixture() -> FakeVolumes {
    let fixture = FakeVolumes::new("effigy-volume-routing-");
    let profile = |name: &str, status: &str| {
        json!({
            "name": name, "status": status, "runtime": "containerd",
            "cpus": 2, "memory": 2147483648_u64, "disk": 10737418240_u64,
        })
    };
    fixture.set(
        "colima-profiles",
        &format!(
            "{}\n{}\n",
            profile("effigy", "Running"),
            profile("sleeping", "Stopped")
        ),
    );
    for provider in ["docker", "colima"] {
        fixture.volume(
            provider,
            &format!("{provider}-cache"),
            orphan(&fixture.root),
        );
    }
    fixture
}

/// Empty a provider before a test gives it its own volumes.
fn forget_volumes(fixture: &FakeVolumes, provider: &str) {
    fs::remove_file(
        fixture
            .root
            .join(format!("volumes/{provider}/{provider}-cache")),
    )
    .unwrap();
}

fn assert_removals(fixture: &FakeVolumes, expected: &[&str]) {
    assert_eq!(fixture.removals(), expected);
}

fn run_volume(fixture: &FakeVolumes, args: &[&str]) -> Value {
    run_cleanup(fixture, "volume", args, 0)
}

fn run_cleanup(fixture: &FakeVolumes, subject: &str, args: &[&str], status: i32) -> Value {
    let backend = match subject {
        "cache" => Backend::DetectedColima,
        _ => Backend::Docker,
    };
    let args = [&[subject], args].concat();
    fixture.run(backend, &fixture.root, &args, status)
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

fn assert_volume_calls(fixture: &FakeVolumes, prune: bool) {
    let log = fixture.calls();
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
