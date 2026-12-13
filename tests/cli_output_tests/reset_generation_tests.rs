//! Public reset/teardown must never send Compose an unpublished generation.
use effigy_test_support::process::FixtureCommandExt;
use effigy_test_support::Fixture as FixtureRoot;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Fixture {
    owner: FixtureRoot,
    repo: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let owner =
            effigy_test_support::Fixture::workspace("effigy-parent-fixtures-reset-").unwrap();
        let root = owner.path().canonicalize().unwrap();
        let repo = root.join("checkout");
        for directory in [repo.join(".git"), root.join("home"), root.join("bin")] {
            fs::create_dir_all(directory).unwrap();
        }
        fs::write(
            repo.join(".git/config"),
            "[core]\nrepositoryformatversion=0\n",
        )
        .unwrap();
        let docker = root.join("bin/docker");
        fs::write(&docker, BACKEND).unwrap();
        fs::set_permissions(docker, fs::Permissions::from_mode(0o700)).unwrap();
        let colima = root.join("bin/colima");
        fs::write(&colima, "#!/bin/sh\n[ \"$1\" = list ]\n").unwrap();
        fs::set_permissions(colima, fs::Permissions::from_mode(0o700)).unwrap();
        Self { owner, repo }
    }
    fn root(&self) -> PathBuf {
        self.owner.path().canonicalize().unwrap()
    }
    fn run(&self, args: &[&str]) -> Value {
        let output = self.invoke(args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }
    fn invoke(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_effigy"))
            .args(args)
            .arg("--json")
            .current_dir(&self.repo)
            .env("HOME", self.root().join("home"))
            .env(
                "EFFIGY_TEST_CONTAINERS_HOME",
                self.root().join("home/.effigy"),
            )
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.root().join("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env("EFFIGY_COMPOSE_BACKEND", "docker")
            .env("RESET_PROOF_LOG", self.root().join("backend.jsonl"))
            .env("RESET_PROOF_ROOT", self.root())
            .output_owned()
            .unwrap()
    }
    fn calls(&self) -> Vec<Value> {
        fs::read_to_string(self.root().join("backend.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

#[test]
fn reset_publishes_fresh_and_changed_compose_and_keeps_sibling_files() {
    let f = Fixture::new();
    fs::write(f.repo.join("effigy.toml"), "[containers]\ndefault='one'\n[containers.one]\ncompose_file='one.yml'\nprimary_service='app'\n[containers.two]\ncompose_file='two.yml'\nprimary_service='app'\n").unwrap();
    fs::write(
        f.repo.join("one.yml"),
        "services:\n  app:\n    image: example:original\n",
    )
    .unwrap();
    fs::write(
        f.repo.join("two.yml"),
        "services:\n  app:\n    image: example:sibling\n",
    )
    .unwrap();
    crate::compose_migration::migrate_declared(&f.repo);
    f.run(&["container", "two", "down"]);
    let sibling = PathBuf::from(f.calls()[0]["files"][0].as_str().unwrap());
    let sibling_bytes = fs::read(&sibling).unwrap();
    let prospective = f.run(&["container", "render", "one"]);
    assert!(!Path::new(prospective["result"]["path"].as_str().unwrap()).exists());
    let kept = f.run(&["container", "one", "reset", "--keep-data"]);
    assert_eq!(kept["result"]["schema"], "effigy.container.reset.v1");
    let first = f.calls().last().unwrap().clone();
    assert!(!first["args"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a == "-v" || a == "--volumes"));
    fs::write(
        f.repo
            .join("infra/dev/catalog/one-app/compose.fragment.yml"),
        "services:\n  {{ service_name }}:\n    image: example:changed\n",
    )
    .unwrap();
    let changed = f.run(&["container", "render", "one"]);
    assert!(!Path::new(changed["result"]["path"].as_str().unwrap()).exists());
    f.run(&["container", "one", "reset", "--wipe-data", "--yes"]);
    let last = f.calls().last().unwrap().clone();
    assert_ne!(last["files"], first["files"]);
    assert!(last["content"][0]
        .as_str()
        .unwrap()
        .contains("example:changed"));
    assert!(last["args"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a == "-v" || a == "--volumes"));
    assert_eq!(fs::read(sibling).unwrap(), sibling_bytes);
    assert!(Path::new(first["files"][0].as_str().unwrap()).is_file());
}

#[test]
fn reset_does_not_mint_or_stop_an_uninitialized_scoped_checkout() {
    let f = Fixture::new();
    fs::write(
        f.repo.join(".git/config"),
        "[effigy]\nruntimeScope=ephemeral\n",
    )
    .unwrap();
    fs::write(f.repo.join("effigy.toml"), "[containers]\ndefault='web'\n[containers.web]\ncompose_file='compose.yml'\nprimary_service='app'\n").unwrap();
    fs::write(
        f.repo.join("compose.yml"),
        "services:\n  app:\n    image: example\n",
    )
    .unwrap();
    crate::compose_migration::migrate_declared(&f.repo);
    f.run(&["container", "reset", "--wipe-data", "--yes"]);
    assert!(
        f.calls().is_empty(),
        "no Compose, image or volume action is authorized"
    );
    assert!(!f.repo.join(".git/effigy-runtime-scope").exists());
    assert!(!f.root().join("home/.effigy/state").exists());
}

const DATA_VOLUME: &str = "myapp-dev-postgres-data";

fn volume_checkout() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.repo.join("effigy.toml"),
        "[containers]\ndefault='dev'\n[containers.dev]\nproject_name='myapp-dev'\nprimary_service='postgres'\nworking_dir='/workspace'\n[containers.dev.services.postgres]\ncatalog='postgres'\n",
    )
    .unwrap();
    f
}

fn write_volume(f: &Fixture, labels: Value) {
    fs::write(
        f.root().join("volume.json"),
        serde_json::to_vec(&serde_json::json!([{"Name": DATA_VOLUME, "Labels": labels}])).unwrap(),
    )
    .unwrap();
    fs::write(f.root().join("database"), b"owner database bytes").unwrap();
}

#[test]
fn checkout_volume_conflict_refuses_up_and_wipe_for_live_and_missing_owners() {
    for live in [true, false] {
        let f = volume_checkout();
        let owner = f.root().join("previous/myapp");
        if live {
            fs::create_dir_all(&owner).unwrap();
        }
        write_volume(
            &f,
            serde_json::json!({
                "com.effigy.repo-root": owner,
                "com.effigy.managed": "true",
                "com.effigy.project": "myapp-dev",
                "com.effigy.volume-name": DATA_VOLUME,
                "com.docker.compose.project": "myapp-dev",
            }),
        );
        for args in [
            &["container", "up", "--detach"][..],
            &["container", "reset", "--keep-data"][..],
            &["container", "reset", "--wipe-data", "--yes"][..],
        ] {
            let output = f.invoke(args);
            assert!(!output.status.success(), "{args:?}: {output:?}");
            let diagnostic = format!(
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            for expected in [
                DATA_VOLUME,
                owner.to_str().unwrap(),
                f.repo.to_str().unwrap(),
            ] {
                assert!(diagnostic.contains(expected), "{diagnostic}");
            }
            assert!(
                diagnostic.contains("separate runtime identity"),
                "{diagnostic}"
            );
        }
        let calls = f.calls();
        assert!(
            calls.iter().any(|entry| entry["args"][1] == "inspect"),
            "{calls:?}"
        );
        assert!(
            calls.iter().all(|entry| {
                entry["args"][0] == "volume"
                    && matches!(entry["args"][1].as_str(), Some("ls" | "inspect"))
            }),
            "{calls:?}"
        );
        assert_eq!(
            fs::read(f.root().join("database")).unwrap(),
            b"owner database bytes"
        );
    }
}

#[test]
fn checkout_volume_inspection_failure_and_unverified_ownership_refuse_wipe() {
    for (labels, fail_inspect, expected) in [
        (serde_json::json!({}), false, "cannot verify ownership"),
        (serde_json::json!({}), true, "fake volume inspection denied"),
    ] {
        let f = volume_checkout();
        write_volume(&f, labels);
        if fail_inspect {
            fs::write(f.root().join("inspect-fails"), "").unwrap();
        }
        let output = f.invoke(&["container", "reset", "--wipe-data", "--yes"]);
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected)
                || String::from_utf8_lossy(&output.stdout).contains(expected),
            "{output:?}"
        );
        assert!(f.root().join("database").is_file());
        assert!(!f.calls().iter().any(|entry| entry["args"][0] == "compose"));
    }
}

#[test]
fn checkout_volume_shared_identity_allows_mounting_but_refuses_foreign_wipe() {
    let f = volume_checkout();
    let manifest = f.repo.join("effigy.toml");
    let contents = fs::read_to_string(&manifest).unwrap();
    fs::write(
        &manifest,
        contents.replace(
            "[containers.dev]\n",
            "[containers.dev]\nshare_runtime_identity=true\n",
        ),
    )
    .unwrap();
    write_volume(
        &f,
        serde_json::json!({
            "com.effigy.repo-root": f.root().join("another/myapp"),
            "com.docker.compose.project": "myapp-dev",
        }),
    );
    fs::write(f.root().join("probe-up"), "").unwrap();
    let output = f.invoke(&["container", "up", "--detach"]);
    assert!(
        f.calls().iter().any(|entry| entry["args"][0] == "compose"
            && entry["args"]
                .as_array()
                .unwrap()
                .iter()
                .any(|arg| arg == "up")),
        "{output:?}"
    );
    let output = f.invoke(&["container", "reset", "--wipe-data", "--yes"]);
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(
        fs::read(f.root().join("database")).unwrap(),
        b"owner database bytes"
    );
}

#[test]
fn checkout_volume_wipe_accepts_absent_same_checkout_and_legacy_volumes() {
    for labels in [
        None,
        Some(serde_json::json!({"com.effigy.repo-root": "current checkout"})),
        Some(serde_json::json!({"com.docker.compose.project": "myapp-dev"})),
    ] {
        let f = volume_checkout();
        if let Some(mut labels) = labels {
            if labels.get("com.effigy.repo-root").is_some() {
                labels["com.effigy.repo-root"] = serde_json::json!(f.repo);
            }
            write_volume(&f, labels);
        }
        f.run(&["container", "reset", "--wipe-data", "--yes"]);
        assert!(f.calls().iter().any(|entry| {
            entry["args"][0] == "compose"
                && entry["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|a| a == "--volumes")
        }));
        assert!(!f.root().join("database").exists());
    }
}

const BACKEND: &str = r#"#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
if len(args) >= 2 and args[0] in ['--context', '--host']: args = args[2:]
if args[0] in ['ps', 'info', 'version', 'context']: sys.exit(0)
if args[0] not in ['compose', 'image', 'volume']: sys.exit('unexpected backend call: '+repr(args))
entry = {'args':args}
if args[0] == 'compose':
 files = [Path(args[i+1]) for i, arg in enumerate(args[:-1]) if arg in ('-f', '--file')]
 assert files and all(p.is_file() for p in files), 'unpublished Compose generation: '+repr(files)
 roots = [p for p in files[0].parents if len(p.name)==64 and p.parent.name=='objects']
 assert len(roots)==1, 'not one published generation: '+repr(roots)
 assert 'EFFIGY_RENDER_ROOT' not in os.environ, 'an Effigy interpolation value reached Compose'
 content = [p.read_text() for p in files]
 assert not any('EFFIGY_RENDER_ROOT' in s for s in content), 'a rendered input keeps Compose interpolation'
 rel = [s for s in content for s in s.split() if s.startswith('./')]
 for source in rel:
  assert (files[0].parent / source.split(':')[0]).exists(), 'a relative input resolves outside the generation: '+source
 assert not any('EFFIGY_UNASSIGNED_PORT' in s for s in content), 'unprepared Compose inputs'
 entry.update(files=[str(p) for p in files], content=content)
with open(os.environ['RESET_PROOF_LOG'], 'a') as log: log.write(json.dumps(entry)+'\n')
root = Path(os.environ['RESET_PROOF_ROOT'])
volume = root / 'volume.json'
if args[:3] == ['volume', 'ls', '--quiet'] and volume.is_file():
 print(json.loads(volume.read_text())[0]['Name'])
if args[:2] == ['volume', 'inspect']:
 if (root / 'inspect-fails').is_file(): sys.exit('fake volume inspection denied')
 print(volume.read_text())
if 'up' in args and (root / 'probe-up').is_file():
 sys.exit('fake provider received Compose up')
if ('down' in args and '--volumes' in args) or args[:2] == ['volume', 'rm']:
 volume.unlink(missing_ok=True)
 (root / 'database').unlink(missing_ok=True)
"#;
