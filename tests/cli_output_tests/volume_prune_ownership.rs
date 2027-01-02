#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::fake_containers::Backend;
use crate::fake_volumes::FakeVolumes;

const MANIFEST: &str = r#"
[containers]
default = "web"

[containers.web]
driver = "colima"
project_name = "fixture-web-dev"
primary_service = "app"

[containers.web.services.app]
catalog = "node"
version = "22"
"#;

#[test]
fn repo_volume_prune_removes_only_proven_checkout_volumes() {
    let fixture = VolumeFixture::new();
    let foreign = fixture.root().join("other-checkout");
    fs::create_dir(&foreign).expect("other checkout");
    fs::write(foreign.join("effigy.toml"), MANIFEST).expect("same project in other checkout");
    let missing = fixture.root().join("deleted-checkout");
    let alias = fixture.root().join("checkout-alias");
    symlink(&fixture.repo, &alias).expect("canonical path alias");

    for (name, repo_label) in [
        ("foreign-live", &foreign),
        ("foreign-missing", &missing),
        ("owned-cache", &fixture.repo),
        ("owned-through-alias", &alias),
    ] {
        fixture.volume(name, json!({"com.effigy.repo-root": repo_label}));
    }
    fixture.volume(
        "unlabelled",
        json!({
            "com.effigy.managed": "false",
            "com.docker.compose.project": "fixture-web-dev",
            "com.docker.compose.volume": "old-app",
        }),
    );
    fixture.volume(
        "relative-label",
        json!({"com.effigy.repo-root": "checkout"}),
    );
    fixture.volume(
        "owned-checkout-label",
        json!({"com.effigy.checkout": fixture.repo}),
    );
    fixture.volume(
        "conflicting-labels",
        json!({"com.effigy.repo-root": fixture.repo, "com.effigy.checkout": foreign}),
    );
    fixture.volume(
        "owned-persistent",
        json!({"com.effigy.repo-root": fixture.repo, "com.effigy.persist": "true"}),
    );
    fixture.volume(
        "replaced-cache",
        json!({"com.effigy.repo-root": fixture.repo}),
    );
    // The record that only the final inspection sees.
    let replaced = json!({"Name": "replaced-cache", "Labels": labels(json!({"com.effigy.repo-root": foreign}))});
    fixture.fake.set("replaced-cache", &replaced.to_string());
    fixture.fake.set(
        "on-verify",
        r#"if [ "$1" = replaced-cache ]; then volumes="$root"; fi"#,
    );

    let inventory = fixture.run(&["list", "--dormant"]);
    let rows = inventory["volumes"]
        .as_array()
        .expect("dormant inventory rows");
    for name in ["foreign-live", "foreign-missing", "unlabelled"] {
        assert!(
            rows.iter().any(|row| row["name"] == name),
            "{name}: {inventory}"
        );
    }
    assert!(fixture.removals().is_empty());

    let report = fixture.run(&["prune", "--dormant", "--yes"]);
    assert_eq!(report["removed_count"], 3, "{report}");
    assert_eq!(report["persistent_skipped_count"], 1, "{report}");
    assert!(
        report["unverified_skipped_count"].as_u64().unwrap() > 0,
        "{report}"
    );
    assert!(!report.to_string().contains("foreign-live"), "{report}");
    assert_eq!(
        fixture.removals(),
        [
            "docker volume rm owned-cache",
            "docker volume rm owned-checkout-label",
            "docker volume rm owned-through-alias",
        ]
    );
}

#[test]
fn repo_prune_skips_volume_mounted_after_inventory() {
    let fixture = VolumeFixture::new();
    fixture.volume("late-cache", json!({"com.effigy.repo-root": fixture.repo}));
    fixture.mount_late_cache("late-ps");
    fixture
        .fake
        .set("on-recheck", r#"cp "$root/late-ps" "$root/docker-ps""#);
    let report = fixture.run(&["prune", "--dormant", "--yes"]);
    assert_eq!(report["removed_count"], 0, "{report}");
    assert_eq!(report["skipped_count"], 1, "{report}");
    assert!(fixture.removals().is_empty());
}

#[test]
fn unverified_in_use_volume_is_counted_without_identity() {
    let fixture = VolumeFixture::new();
    fixture.volume("late-cache", json!({"com.effigy.repo-root": "relative"}));
    fixture.mount_late_cache("docker-ps");
    let report = fixture.run(&["prune", "--dormant", "--yes"]);
    assert_eq!(report["unverified_skipped_count"], 1, "{report}");
    assert_eq!(report["skipped_count"], 0, "{report}");
    assert!(!report.to_string().contains("late-cache"), "{report}");
}

#[test]
fn disappeared_candidate_is_reported() {
    let fixture = VolumeFixture::new();
    fixture.volume("late-cache", json!({"com.effigy.repo-root": fixture.repo}));
    fixture
        .fake
        .set("on-recheck", r#"rm -f "$root/volumes/docker/late-cache""#);
    let report = fixture.run(&["prune", "--dormant", "--yes"]);
    assert_eq!(report["disappeared_skipped_count"], 1, "{report}");
    assert!(fixture.removals().is_empty());
}

#[test]
fn incomplete_recheck_and_verification_fail_closed() {
    for hook in ["on-recheck", "on-verify"] {
        let fixture = VolumeFixture::new();
        fixture.volume("late-cache", json!({"com.effigy.repo-root": fixture.repo}));
        fixture.fake.set(hook, "exit 1");
        fixture.run_to(&["prune", "--dormant", "--yes"], 1);
        assert!(fixture.removals().is_empty(), "{hook}");
    }
}

#[test]
fn repo_prune_respects_runtime_refusal_after_recheck() {
    let fixture = VolumeFixture::new();
    fixture.volume("late-cache", json!({"com.effigy.repo-root": fixture.repo}));
    fixture.fake.set("docker-failure", "volume rm");
    fixture.run_to(&["prune", "--dormant", "--yes"], 1);
    assert_eq!(fixture.removals(), ["docker volume rm late-cache"]);
}

#[test]
fn global_volume_prune_can_remove_an_orphan_from_a_missing_checkout() {
    let fixture = VolumeFixture::new();
    fixture.volume(
        "foreign-orphan",
        json!({
            "com.effigy.repo-root": fixture.root().join("deleted-checkout"),
            "com.effigy.persist": "false",
        }),
    );

    let report = fixture.run(&["prune", "--global", "--orphans", "--yes"]);
    assert_eq!(report["removed_count"], 1, "{report}");
    assert_eq!(fixture.removals(), ["docker volume rm foreign-orphan"]);
}

struct VolumeFixture {
    fake: FakeVolumes,
    repo: PathBuf,
}

impl VolumeFixture {
    fn new() -> Self {
        let fake = FakeVolumes::new("effigy-volume-prune-");
        let repo = fake.root.join("checkout");
        fs::create_dir(&repo).expect("checkout");
        fs::write(repo.join("effigy.toml"), MANIFEST).expect("checkout manifest");
        Self { fake, repo }
    }

    fn root(&self) -> &Path {
        &self.fake.root
    }

    fn volume(&self, name: &str, extra_labels: Value) {
        self.fake.volume("docker", name, labels(extra_labels));
    }

    /// Write container rows that mount `late-cache` to `ps_file`.
    fn mount_late_cache(&self, ps_file: &str) {
        let checkout = self.repo.display();
        self.fake.set(
            ps_file,
            &format!("late-container\tUp 1 minute\t\tfixture-web-dev\t{checkout}\tapp\n"),
        );
        self.fake.set(
            "docker-mounts",
            r#"[{"Mounts":[{"Type":"volume","Name":"late-cache","Destination":"/data"}]}]"#,
        );
    }

    fn run(&self, args: &[&str]) -> Value {
        self.run_to(args, 0)
    }

    fn run_to(&self, args: &[&str], status: i32) -> Value {
        let args = [&["volume"], args].concat();
        self.fake.run(Backend::Docker, &self.repo, &args, status)
    }

    fn removals(&self) -> Vec<String> {
        self.fake.removals()
    }
}

fn labels(extra: Value) -> Value {
    let mut labels = json!({
        "com.effigy.managed": "true",
        "com.effigy.project": "fixture-web-dev",
        "com.effigy.service": "old-app",
    });
    labels
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    labels
}
