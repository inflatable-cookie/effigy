use std::process::Command;

#[test]
fn platform_precedence_and_environment() {
    let dir = tempfile::tempdir().expect("fixture directory");
    std::fs::write(
        dir.path().join("effigy.toml"),
        r#"
[task_defaults]
platform = "linux"
[tasks.defaulted]
run = "printf 'PLATFORM=%s\\n' ${OXIDE_PLATFORM-unset}"
[tasks.override]
platform = "any-arm64"
run = "printf 'PLATFORM=%s\\n' ${OXIDE_PLATFORM-unset}"
[tasks.local]
platform = "local"
run = "printf 'PLATFORM=%s\\n' ${OXIDE_PLATFORM-unset}"
"#,
    )
    .expect("manifest");
    for (args, expected) in [
        (vec!["defaulted"], "linux-any".to_owned()),
        (vec!["override"], "any-aarch64".to_owned()),
        (vec!["--platform=any", "override"], "any".to_owned()),
        (vec!["--platform", "local", "override"], "unset".to_owned()),
        (vec!["local"], "unset".to_owned()),
        (
            vec!["--platform", "arm64", "defaulted"],
            "any-aarch64".to_owned(),
        ),
        (
            vec!["--platform", "aarch64", "defaulted"],
            "any-aarch64".to_owned(),
        ),
        (
            vec!["--platform", "x86_64", "defaulted"],
            "any-x86_64".to_owned(),
        ),
        (
            vec!["--platform", "amd64", "defaulted"],
            "any-x86_64".to_owned(),
        ),
        (
            vec!["--platform", "host", "local"],
            "host"
                .parse::<barge::run::PlatformConstraint>()
                .unwrap()
                .to_string(),
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(dir.path())
            .env("OXIDE_PLATFORM", "ambient")
            .args(&args)
            .output()
            .expect("run effigy");
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(&format!("PLATFORM={expected}")),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    let local_dir = tempfile::tempdir().expect("local fixture");
    std::fs::write(
        local_dir.path().join("effigy.toml"),
        "[tasks.probe]\nrun = \"printf 'PLATFORM=%s\\\\n' ${OXIDE_PLATFORM-unset}\"\n",
    )
    .expect("manifest");
    let local = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(local_dir.path())
        .env("OXIDE_PLATFORM", "ambient")
        .arg("probe")
        .output()
        .expect("run local task");
    assert!(
        local.status.success(),
        "{}",
        String::from_utf8_lossy(&local.stderr)
    );
    assert!(String::from_utf8_lossy(&local.stdout).contains("PLATFORM=unset"));
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(dir.path())
        .args(["--platform", "bogus", "local"])
        .output()
        .expect("run effigy with unknown architecture");
    assert!(!output.status.success());
}

#[test]
fn platform_builtin_test_and_deferral() {
    let dir = tempfile::tempdir().expect("fixture directory");
    std::fs::write(
        dir.path().join("effigy.toml"),
        r#"
[test]
max_parallel = 2
[test.suites]
one = "printf 'SUITE_ONE=%s\\n' ${OXIDE_PLATFORM-unset}"
two = "printf 'SUITE_TWO=%s\\n' ${OXIDE_PLATFORM-unset}"
[defer]
run = "printf 'DEFER_PLATFORM=%s\\n' ${OXIDE_PLATFORM-unset}"
run_in = "host"
"#,
    )
    .expect("manifest");
    for (args, values) in [
        (
            vec!["--platform", "darwin", "test"],
            vec!["SUITE_ONE=darwin-any", "SUITE_TWO=darwin-any"],
        ),
        (vec!["test"], vec!["SUITE_ONE=unset", "SUITE_TWO=unset"]),
        (
            vec!["--platform=linux", "unknown"],
            vec!["DEFER_PLATFORM=linux-any"],
        ),
        (vec!["unknown"], vec!["DEFER_PLATFORM=unset"]),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(dir.path())
            .env("OXIDE_PLATFORM", "ambient")
            .env("SHELL", "sh")
            .args(&args)
            .output()
            .expect("run");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        for value in values {
            assert!(
                String::from_utf8_lossy(&out.stdout).contains(value),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
    }
    let manifest_path = dir.path().join("effigy.toml");
    let mut manifest = std::fs::read_to_string(&manifest_path).expect("manifest");
    manifest.push_str("\n[task_defaults]\nplatform = 'linux'\n");
    std::fs::write(&manifest_path, manifest).expect("default platform");
    for (args, expected) in [
        (vec!["test"], "linux-any"),
        (vec!["--platform=local", "test"], "unset"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(dir.path())
            .env("OXIDE_PLATFORM", "ambient")
            .args(&args)
            .output()
            .expect("run");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains(&format!("SUITE_ONE={expected}")));
        assert!(String::from_utf8_lossy(&out.stdout).contains(&format!("SUITE_TWO={expected}")));
    }
    let out = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(dir.path())
        .args(["--platform", "linux", "config"])
        .output()
        .expect("run");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--platform"));
}

#[test]
fn platform_builtin_test_uses_repo_default_from_outside_checkout() {
    let repo = tempfile::tempdir().expect("repository");
    let outside = tempfile::tempdir().expect("outside directory");
    std::fs::write(
        repo.path().join("effigy.toml"),
        "[task_defaults]\nplatform = 'linux'\n[test.suites]\nprobe = \"printf 'REPO_TEST=%s\\\\n' ${OXIDE_PLATFORM-unset}\"\n",
    )
    .expect("manifest");
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(outside.path())
        .env("OXIDE_PLATFORM", "ambient")
        .arg("--repo")
        .arg(repo.path())
        .arg("test")
        .output()
        .expect("run");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("REPO_TEST=linux-any"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}
