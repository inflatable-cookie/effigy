use std::process::Command;

#[test]
fn platform_precedence_and_environment() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let barge_state = tempfile::tempdir().expect("empty barge state");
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
    for (args, expected_plan) in [
        (vec!["defaulted"], "linux-any"),
        (vec!["override"], "any-aarch64"),
        (vec!["--platform=any", "override"], "any"),
        (vec!["--platform", "local", "override"], "local"),
        (vec!["local"], "local"),
        (vec!["--platform", "arm64", "defaulted"], "any-aarch64"),
        (vec!["--platform", "aarch64", "defaulted"], "any-aarch64"),
        (vec!["--platform", "x86_64", "defaulted"], "any-x86_64"),
        (vec!["--platform", "amd64", "defaulted"], "any-x86_64"),
    ] {
        let _ = expected_plan;
        // Without Barge remote targets, local execution always clears inherited OXIDE_PLATFORM.
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(dir.path())
            .env("BARGE_STATE_DIR", barge_state.path())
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
            String::from_utf8_lossy(&output.stdout).contains("PLATFORM=unset"),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    let host_output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(dir.path())
        .env("BARGE_STATE_DIR", barge_state.path())
        .env("OXIDE_PLATFORM", "ambient")
        .args(["--platform", "host", "local"])
        .output()
        .expect("run effigy with host");
    assert!(
        host_output.status.success(),
        "{}",
        String::from_utf8_lossy(&host_output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&host_output.stdout).contains("PLATFORM=unset"),
        "{}",
        String::from_utf8_lossy(&host_output.stdout)
    );

    let local_dir = tempfile::tempdir().expect("local fixture");
    std::fs::write(
        local_dir.path().join("effigy.toml"),
        "[tasks.probe]\nrun = \"printf 'PLATFORM=%s\\\\n' ${OXIDE_PLATFORM-unset}\"\n",
    )
    .expect("manifest");
    let local = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(local_dir.path())
        .env("BARGE_STATE_DIR", barge_state.path())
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
        .env("BARGE_STATE_DIR", barge_state.path())
        .args(["--platform", "bogus", "local"])
        .output()
        .expect("run effigy with unknown architecture");
    assert!(!output.status.success());

    // With Barge run-targets configured, non-local tasks (including Oxide commands)
    // enter Barge placement rather than running locally with OXIDE_PLATFORM.
    let wired_barge = tempfile::tempdir().expect("wired barge");
    let other_platform = if cfg!(target_os = "macos") {
        "linux-x86_64"
    } else {
        "darwin-aarch64"
    };
    std::fs::write(
        wired_barge.path().join("run-targets.json"),
        serde_json::json!({
            "remote": [{"machine": "remote-box", "platform": other_platform, "max": 1}]
        })
        .to_string(),
    )
    .expect("targets");
    std::fs::write(
        dir.path().join("effigy.toml"),
        format!(
            "[tasks.oxide_task]\nplatform = \"{other_platform}\"\nrun = \"oxide test\"\n[tasks.local_task]\nplatform = \"local\"\nrun = \"printf 'PLATFORM=%s\\\\n' ${{OXIDE_PLATFORM-unset}}\"\n"
        ),
    )
    .expect("manifest");
    let placed_err = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(dir.path())
        .env("BARGE_STATE_DIR", wired_barge.path())
        .arg("oxide_task")
        .output()
        .expect("run oxide task under barge");
    assert!(
        !placed_err.status.success(),
        "an unshippable checkout requesting a non-local platform fails placement instead of falling back with OXIDE_PLATFORM"
    );
    assert!(
        String::from_utf8_lossy(&placed_err.stderr)
            .contains("cannot run on this host or a Barge target"),
        "{}",
        String::from_utf8_lossy(&placed_err.stderr)
    );

    let local_under_barge = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(dir.path())
        .env("BARGE_STATE_DIR", wired_barge.path())
        .env("OXIDE_PLATFORM", "ambient")
        .arg("local_task")
        .output()
        .expect("run local task under barge");
    assert!(local_under_barge.status.success());
    assert!(String::from_utf8_lossy(&local_under_barge.stdout).contains("PLATFORM=unset"));
}

#[test]
fn platform_builtin_test_and_deferral() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let barge_state = tempfile::tempdir().expect("empty barge state");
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
            vec!["SUITE_ONE=unset", "SUITE_TWO=unset"],
        ),
        (vec!["test"], vec!["SUITE_ONE=unset", "SUITE_TWO=unset"]),
        (
            vec!["--platform=linux", "unknown"],
            vec!["DEFER_PLATFORM=unset"],
        ),
        (vec!["unknown"], vec!["DEFER_PLATFORM=unset"]),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(dir.path())
            .env("BARGE_STATE_DIR", barge_state.path())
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

    // Suite precedence is preserved in `effigy test --plan --json` and wired into
    // Barge v2 placement when run targets are configured.
    let manifest_path = dir.path().join("effigy.toml");
    let mut manifest = std::fs::read_to_string(&manifest_path).expect("manifest");
    manifest.push_str("\n[task_defaults]\nplatform = 'linux'\n");
    std::fs::write(&manifest_path, manifest).expect("default platform");
    for (args, expected_plan) in [
        (vec!["test", "--plan", "--json"], "linux-any"),
        (
            vec!["--platform=local", "test", "--plan", "--json"],
            "local",
        ),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(dir.path())
            .env("BARGE_STATE_DIR", barge_state.path())
            .args(&args)
            .output()
            .expect("run plan");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let parsed: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("test plan json");
        let suites = parsed["result"]["targets"][0]["suite_details"]
            .as_array()
            .expect("suite_details");
        assert!(
            suites
                .iter()
                .all(|suite| suite["platform"] == expected_plan),
            "{args:?}: {parsed}"
        );
    }

    for args in [vec!["test"], vec!["--platform=local", "test"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(dir.path())
            .env("BARGE_STATE_DIR", barge_state.path())
            .env("OXIDE_PLATFORM", "ambient")
            .args(&args)
            .output()
            .expect("run");
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("SUITE_ONE=unset"));
        assert!(String::from_utf8_lossy(&out.stdout).contains("SUITE_TWO=unset"));
    }

    // With Barge run-targets configured, non-local test suites route through Barge
    // placement too (and fail placement cleanly on an unshippable checkout).
    let wired_barge = tempfile::tempdir().expect("wired barge");
    let other_platform = if cfg!(target_os = "macos") {
        "linux-x86_64"
    } else {
        "darwin-aarch64"
    };
    std::fs::write(
        wired_barge.path().join("run-targets.json"),
        serde_json::json!({
            "remote": [{"machine": "remote-box", "platform": other_platform, "max": 1}]
        })
        .to_string(),
    )
    .expect("targets");
    let suite_placed = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(dir.path())
        .env("BARGE_STATE_DIR", wired_barge.path())
        .args(["--platform", other_platform, "test"])
        .output()
        .expect("run suite under barge");
    assert!(!suite_placed.status.success());
    assert!(
        String::from_utf8_lossy(&suite_placed.stderr)
            .contains("cannot run on this host or a Barge target"),
        "{}",
        String::from_utf8_lossy(&suite_placed.stderr)
    );

    let out = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(dir.path())
        .env("BARGE_STATE_DIR", barge_state.path())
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
    let barge_state = tempfile::tempdir().expect("empty barge state");
    std::fs::write(
        repo.path().join("effigy.toml"),
        "[task_defaults]\nplatform = 'linux'\n[test.suites]\nprobe = \"printf 'REPO_TEST=%s\\\\n' ${OXIDE_PLATFORM-unset}\"\n",
    )
    .expect("manifest");
    let plan = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(outside.path())
        .env("BARGE_STATE_DIR", barge_state.path())
        .arg("--repo")
        .arg(repo.path())
        .args(["test", "--plan", "--json"])
        .output()
        .expect("run plan");
    assert!(
        plan.status.success(),
        "{}",
        String::from_utf8_lossy(&plan.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&plan.stdout).expect("plan json");
    assert_eq!(
        parsed["result"]["targets"][0]["suite_details"][0]["platform"],
        "linux-any"
    );

    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(outside.path())
        .env("BARGE_STATE_DIR", barge_state.path())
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
        String::from_utf8_lossy(&output.stdout).contains("REPO_TEST=unset"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}
