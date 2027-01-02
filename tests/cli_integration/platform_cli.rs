use crate::cli::{command, EFFIGY};
use effigy_test_support::process::FixtureCommandExt;
use std::path::Path;
use std::process::Command;

fn placed_command(cwd: &Path, state: &tempfile::TempDir, args: &[&str]) -> Command {
    let mut invocation = command(cwd, args);
    invocation.env("BARGE_STATE_DIR", state.path());
    invocation
}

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
    for args in [
        &["defaulted"][..],
        &["override"],
        &["--platform=any", "override"],
        &["--platform", "local", "override"],
        &["local"],
        &["--platform", "arm64", "defaulted"],
        &["--platform", "aarch64", "defaulted"],
        &["--platform", "x86_64", "defaulted"],
        &["--platform", "amd64", "defaulted"],
    ] {
        // Without Barge remote targets, local execution always clears inherited OXIDE_PLATFORM.
        let output = placed_command(dir.path(), &barge_state, args)
            .env("OXIDE_PLATFORM", "ambient")
            .output_owned()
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
    let host_output = placed_command(dir.path(), &barge_state, &["--platform", "host", "local"])
        .env("OXIDE_PLATFORM", "ambient")
        .output_owned()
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
    let local = placed_command(local_dir.path(), &barge_state, &["probe"])
        .env("OXIDE_PLATFORM", "ambient")
        .output_owned()
        .expect("run local task");
    assert!(
        local.status.success(),
        "{}",
        String::from_utf8_lossy(&local.stderr)
    );
    assert!(String::from_utf8_lossy(&local.stdout).contains("PLATFORM=unset"));
    let output = placed_command(dir.path(), &barge_state, &["--platform", "bogus", "local"])
        .output_owned()
        .expect("run effigy with unknown architecture");
    assert!(!output.status.success());

    // With Barge run-targets configured, non-local tasks (including Oxide commands)
    // enter Barge placement rather than running locally with OXIDE_PLATFORM.
    let other_platform = other_platform();
    let wired_barge = wired_barge_state(other_platform);
    std::fs::write(
        dir.path().join("effigy.toml"),
        format!(
            "[tasks.oxide_task]\nplatform = \"{other_platform}\"\nrun = \"oxide test\"\n[tasks.local_task]\nplatform = \"local\"\nrun = \"printf 'PLATFORM=%s\\\\n' ${{OXIDE_PLATFORM-unset}}\"\n"
        ),
    )
    .expect("manifest");
    let placed_err = placed_command(dir.path(), &wired_barge, &["oxide_task"])
        .output_owned()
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

    let local_under_barge = placed_command(dir.path(), &wired_barge, &["local_task"])
        .env("OXIDE_PLATFORM", "ambient")
        .output_owned()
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
        let out = placed_command(dir.path(), &barge_state, &args)
            .env("OXIDE_PLATFORM", "ambient")
            .env("SHELL", "sh")
            .output_owned()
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
        let out = placed_command(dir.path(), &barge_state, &args)
            .output_owned()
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
        let out = placed_command(dir.path(), &barge_state, &args)
            .env("OXIDE_PLATFORM", "ambient")
            .output_owned()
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
    let other_platform = other_platform();
    let wired_barge = wired_barge_state(other_platform);
    let suite_placed = placed_command(
        dir.path(),
        &wired_barge,
        &["--platform", other_platform, "test"],
    )
    .output_owned()
    .expect("run suite under barge");
    assert!(!suite_placed.status.success());
    assert!(
        String::from_utf8_lossy(&suite_placed.stderr)
            .contains("cannot run on this host or a Barge target"),
        "{}",
        String::from_utf8_lossy(&suite_placed.stderr)
    );

    let out = placed_command(dir.path(), &barge_state, &["--platform", "linux", "config"])
        .output_owned()
        .expect("run");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("--platform"));
}

/// A platform this host does not natively satisfy, so a task declaring it
/// can only run through Barge placement (and fails it on an unshippable
/// checkout) unless an explicit `--platform` override keeps it local.
fn other_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "linux-x86_64"
    } else {
        "darwin-aarch64"
    }
}

fn wired_barge_state(other: &str) -> tempfile::TempDir {
    let wired_barge = tempfile::tempdir().expect("wired barge");
    std::fs::write(
        wired_barge.path().join("run-targets.json"),
        serde_json::json!({
            "remote": [{"machine": "remote-box", "platform": other, "max": 1}]
        })
        .to_string(),
    )
    .expect("targets");
    wired_barge
}

#[test]
fn platform_override_reaches_a_nested_run_array_task() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let other = other_platform();
    std::fs::write(
        dir.path().join("effigy.toml"),
        format!(
            "[tasks.outer]\nrun = [{{ task = \"inner\" }}]\n[tasks.inner]\nplatform = \"{other}\"\nrun = \"printf INNER_OK > inner-out.txt\"\n"
        ),
    )
    .expect("manifest");
    let wired_barge = wired_barge_state(other);

    // Without the override the subtask's own non-local platform sends it to
    // Barge placement, which this unshippable checkout cannot satisfy.
    let placed = placed_command(dir.path(), &wired_barge, &["outer"])
        .output_owned()
        .expect("run outer without override");
    assert!(
        !placed.status.success(),
        "outer without --platform: {}",
        String::from_utf8_lossy(&placed.stdout)
    );

    // `--platform local` on the outer invocation outranks the subtask's
    // manifest platform: the subtask runs on this host.
    let overridden = placed_command(dir.path(), &wired_barge, &["--platform", "local", "outer"])
        .env("OXIDE_PLATFORM", "ambient")
        .output_owned()
        .expect("run outer with --platform local");
    assert!(
        overridden.status.success(),
        "{}",
        String::from_utf8_lossy(&overridden.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("inner-out.txt")).expect("inner ran locally"),
        "INNER_OK"
    );
}

#[test]
fn platform_override_reaches_release_gate_tasks() {
    let dir = tempfile::tempdir().expect("fixture directory");
    let other = other_platform();
    std::fs::write(
        dir.path().join("effigy.toml"),
        format!(
            "[tasks.gatecheck]\nplatform = \"{other}\"\nrun = \"printf GATE_OK > gate-out.txt\"\n[release.gates.check]\ntask = \"gatecheck\"\n"
        ),
    )
    .expect("manifest");
    let wired_barge = wired_barge_state(other);
    // The gate task runs as a nested `effigy gatecheck` shell command, so
    // put the test binary itself on PATH under that name; an installed
    // Effigy further down PATH must not answer instead.
    let bin_dir = tempfile::tempdir().expect("effigy bin directory");
    #[cfg(unix)]
    std::os::unix::fs::symlink(EFFIGY, bin_dir.path().join("effigy"))
        .expect("link test effigy onto PATH");
    let path = format!(
        "{}:{}",
        bin_dir.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    // The gate shell is a login shell: its profile may reset PATH, so the
    // fake HOME's `.profile` puts the test binary first again.
    let home = tempfile::tempdir().expect("gate shell home");
    std::fs::write(
        home.path().join(".profile"),
        format!("export PATH='{}:$PATH'\n", bin_dir.path().display()),
    )
    .expect("gate shell profile");
    let run_gates = |args: &[&str]| {
        placed_command(dir.path(), &wired_barge, args)
            .env("HOME", home.path())
            .env("PATH", &path)
            .env("SHELL", "sh")
            .output_owned()
            .expect("run release gates")
    };

    let placed = run_gates(&["release", "gates"]);
    assert!(
        !placed.status.success(),
        "gates without --platform: {}",
        String::from_utf8_lossy(&placed.stdout)
    );

    let overridden = run_gates(&["--platform", "local", "release", "gates"]);
    assert!(
        overridden.status.success(),
        "{}",
        String::from_utf8_lossy(&overridden.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("gate-out.txt")).expect("gate task ran locally"),
        "GATE_OK"
    );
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
    let plan = placed_command(outside.path(), &barge_state, &[])
        .arg("--repo")
        .arg(repo.path())
        .args(["test", "--plan", "--json"])
        .output_owned()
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

    let output = placed_command(outside.path(), &barge_state, &[])
        .env("OXIDE_PLATFORM", "ambient")
        .arg("--repo")
        .arg(repo.path())
        .arg("test")
        .output_owned()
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
