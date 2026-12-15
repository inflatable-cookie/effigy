#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use effigy_test_support::process::FixtureCommandExt;
use serde_json::{json, Value};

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
    fs::write(
        fixture.root().join("replaced.json"),
        volume_record("replaced-cache", json!({"com.effigy.repo-root": foreign})).to_string(),
    )
    .expect("replacement volume seen by the final inspection");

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
    assert_eq!(
        fixture.removals(),
        [
            "volume rm owned-cache",
            "volume rm owned-checkout-label",
            "volume rm owned-through-alias",
        ]
    );
}

#[test]
fn global_volume_prune_can_remove_an_orphan_from_a_missing_checkout() {
    let fixture = VolumeFixture::new();
    fixture.volume(
        "foreign-orphan",
        json!({"com.effigy.repo-root": fixture.root().join("deleted-checkout")}),
    );

    let report = fixture.run(&["prune", "--global", "--orphans", "--yes"]);
    assert_eq!(report["removed_count"], 1, "{report}");
    assert_eq!(fixture.removals(), ["volume rm foreign-orphan"]);
}

struct VolumeFixture {
    fixture: effigy_test_support::Fixture,
    repo: PathBuf,
}

impl VolumeFixture {
    fn new() -> Self {
        let fixture = effigy_test_support::Fixture::new("effigy-volume-prune-")
            .expect("private volume fixture");
        let root = fixture.path();
        for dir in ["bin", "home", "colima", "checkout", "volumes"] {
            fs::create_dir(root.join(dir)).expect("create fixture directory");
        }
        let repo = root.join("checkout");
        fs::write(repo.join("effigy.toml"), MANIFEST).expect("checkout manifest");
        for (program, script) in [("docker", FAKE_DOCKER), ("colima", FAKE_COLIMA)] {
            let path = root.join("bin").join(program);
            fs::write(&path, script).expect("write fake provider");
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .expect("make fake provider executable");
        }
        fs::write(root.join("removals"), "").expect("create removal log");
        Self { fixture, repo }
    }

    fn root(&self) -> &Path {
        self.fixture.path()
    }

    fn volume(&self, name: &str, labels: Value) {
        fs::write(
            self.root().join("volumes").join(name),
            volume_record(name, labels).to_string(),
        )
        .expect("write fake volume metadata");
    }

    fn run(&self, args: &[&str]) -> Value {
        let root = self.root();
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .args(["--json", "container", "volume"])
            .args(args)
            .current_dir(&self.repo)
            .env_clear()
            .env("HOME", root.join("home"))
            .env("TMPDIR", root)
            .env("EFFIGY_TEST_CONTAINERS_HOME", root.join("home/.effigy"))
            .env("COLIMA_HOME", root.join("colima"))
            .env("DOCKER_CONFIG", root.join("home/.docker"))
            .env("DOCKER_HOST", "tcp://127.0.0.1:9")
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

    fn removals(&self) -> Vec<String> {
        fs::read_to_string(self.root().join("removals"))
            .expect("read exact removal calls")
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn volume_record(name: &str, extra_labels: Value) -> Value {
    let mut labels = json!({
        "com.effigy.managed": "true",
        "com.effigy.project": "fixture-web-dev",
        "com.effigy.service": "old-app",
    });
    labels
        .as_object_mut()
        .unwrap()
        .extend(extra_labels.as_object().unwrap().clone());
    json!({"Name": name, "Labels": labels})
}

const FAKE_COLIMA: &str = r#"#!/bin/sh
[ "$*" = 'list --json' ]
"#;

const FAKE_DOCKER: &str = r#"#!/bin/sh
set -eu
case "$*" in
    'ps --format '*) exit 0 ;;
    'volume ls --format '*)
        for path in "$VOLUME_FIXTURE/volumes/"*; do printf '%s\n' "${path##*/}"; done ;;
    'volume inspect replaced-cache')
        printf '['
        cat "$VOLUME_FIXTURE/replaced.json"
        printf ']\n' ;;
    'volume inspect '*)
        shift 2
        sep='['
        for name do
            printf '%s' "$sep"
            cat "$VOLUME_FIXTURE/volumes/$name"
            sep=','
        done
        printf ']\n' ;;
    'volume rm '*) printf '%s\n' "$*" >> "$VOLUME_FIXTURE/removals" ;;
    *) printf 'unexpected docker call: %s\n' "$*" >&2; exit 1 ;;
esac
"#;
