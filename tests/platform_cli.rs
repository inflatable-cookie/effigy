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
        .args(["--platform", "arm64", "local"])
        .output()
        .expect("run effigy");
    assert!(!output.status.success());
}
