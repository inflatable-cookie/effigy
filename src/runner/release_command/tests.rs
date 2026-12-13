use effigy_release::{
    build_diff_preview, detect_pyproject_version_path, json_value_at_path, plan_release_pipeline,
    render_changelog_preview_line as changelog_preview_line, render_prepared_changelog_contents,
    render_updated_version_contents, replace_json_string_at_path_preserving_layout, suggested_bump,
    toml_value_at_path, BumpKind, GateStage, IdentityKind, ResolvedVersionSource, TargetKind,
    VersionFileKind,
};
use effigy_ui::steps::ProgressFrame;

#[test]
fn toml_and_json_path_helpers_follow_dot_segments() {
    let toml: toml::Value = toml::from_str("[package]\nversion = \"0.2.4\"\n").expect("toml");
    let json: serde_json::Value =
        serde_json::from_str("{\"package\":{\"version\":\"0.2.4\"}}").expect("json");

    assert_eq!(
        toml_value_at_path(&toml, "package.version").and_then(toml::Value::as_str),
        Some("0.2.4")
    );
    assert_eq!(
        json_value_at_path(&json, "package.version").and_then(serde_json::Value::as_str),
        Some("0.2.4")
    );
}

#[test]
fn detect_pyproject_path_prefers_project_version_when_present() {
    let parsed: toml::Value = toml::from_str("[project]\nversion = \"0.2.4\"\n").expect("toml");
    assert_eq!(
        detect_pyproject_version_path(&parsed),
        Some("project.version")
    );
}

#[test]
fn render_updated_version_contents_supports_json_and_plain_text() {
    let root = std::env::temp_dir().join(format!(
        "effigy-release-version-render-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("mkdir");

    let package_json = root.join("package.json");
    std::fs::write(&package_json, "{\n  \"version\": \"0.2.4\"\n}\n").expect("write json");
    let version_file = root.join("VERSION");
    std::fs::write(&version_file, "0.2.4\n").expect("write version");

    let updated_json = render_updated_version_contents(
        &ResolvedVersionSource {
            path: package_json,
            kind: VersionFileKind::PackageJson,
            field_path: Some("version".to_owned()),
        },
        &semver::Version::new(0, 2, 5),
    )
    .expect("render json");
    let updated_text = render_updated_version_contents(
        &ResolvedVersionSource {
            path: version_file,
            kind: VersionFileKind::PlainText,
            field_path: None,
        },
        &semver::Version::new(0, 2, 5),
    )
    .expect("render version");

    assert!(updated_json.contains("\"version\": \"0.2.5\""));
    assert_eq!(updated_text, "0.2.5\n");
}

#[test]
fn render_updated_version_contents_preserves_toml_comments_and_order() {
    let root = std::env::temp_dir().join(format!(
        "effigy-release-version-render-toml-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("mkdir");

    let cargo_toml = root.join("Cargo.toml");
    std::fs::write(
        &cargo_toml,
        "# leading comment\n[package] # keep package heading comment\nname = \"fixture\"\nversion = \"0.2.4\" # inline version note\nedition = \"2021\"\n\n[dependencies]\nserde = \"1\"\n",
    )
    .expect("write cargo");

    let updated = render_updated_version_contents(
        &ResolvedVersionSource {
            path: cargo_toml,
            kind: VersionFileKind::CargoToml,
            field_path: Some("package.version".to_owned()),
        },
        &semver::Version::new(0, 2, 5),
    )
    .expect("render cargo");

    assert!(updated.contains("# leading comment"));
    assert!(updated.contains("[package] # keep package heading comment"));
    assert!(updated.contains("version = \"0.2.5\" # inline version note"));
    assert!(updated.contains("\n\n[dependencies]\nserde = \"1\"\n"));
}

#[test]
fn render_updated_version_contents_preserves_pyproject_comments() {
    let root = std::env::temp_dir().join(format!(
        "effigy-release-version-render-pyproject-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("mkdir");

    let pyproject = root.join("pyproject.toml");
    std::fs::write(
        &pyproject,
        "# pyproject comment\n[project]\nname = \"fixture\"\nversion = \"0.2.4\" # keep comment\n\n[tool.poetry]\nversion = \"9.9.9\"\n",
    )
    .expect("write pyproject");

    let updated = render_updated_version_contents(
        &ResolvedVersionSource {
            path: pyproject,
            kind: VersionFileKind::PyProjectToml,
            field_path: None,
        },
        &semver::Version::new(0, 2, 5),
    )
    .expect("render pyproject");

    assert!(updated.contains("# pyproject comment"));
    assert!(updated.contains("version = \"0.2.5\" # keep comment"));
    assert!(updated.contains("[tool.poetry]\nversion = \"9.9.9\""));
}

#[test]
fn replace_json_string_at_path_preserves_layout_for_nested_version_keys() {
    let updated = replace_json_string_at_path_preserving_layout(
        "{\n  \"package\": {\n    \"name\": \"fixture\",\n    \"version\"  :  \"0.2.4\"\n  },\n  \"unchanged\": [1, {\"flag\": true}]\n}\n",
        "package.version",
        "0.2.5",
    )
    .expect("replace nested json value");

    assert!(updated.contains("\"version\"  :  \"0.2.5\""));
    assert!(updated.contains("\"unchanged\": [1, {\"flag\": true}]"));
}

#[test]
fn render_prepared_changelog_moves_unreleased_entries_into_new_release() {
    let parsed = effigy_changelog::parse(
        "# Changelog\n\n## [Unreleased]\n\n### Fixed\n- Fix release output\n\n## [0.2.4] - 2026-03-10\n\n### Fixed\n- Prior fix\n",
    )
    .expect("parse changelog");
    let rendered =
        render_prepared_changelog_contents(&parsed, &semver::Version::new(0, 2, 5), "2026-03-11")
            .expect("render changelog");

    assert!(rendered.contains("## [Unreleased]"));
    assert!(rendered.contains("## [0.2.5] - 2026-03-11"));
    assert_eq!(
        changelog_preview_line(&rendered, &semver::Version::new(0, 2, 5), "2026-03-11"),
        "## [0.2.5] - 2026-03-11"
    );
}

#[test]
fn suggested_bump_respects_pre_1_0_breaking_policy() {
    let changelog = effigy_changelog::parse(
        "# Changelog\n\n## [Unreleased]\n\n### Breaking\n- Break\n\n## [0.2.4] - 2026-03-10\n\n### Fixed\n- Prior fix\n",
    )
    .expect("parse changelog");

    assert_eq!(
        suggested_bump(&changelog, &semver::Version::new(0, 2, 4), true),
        BumpKind::Minor
    );
    assert_eq!(
        suggested_bump(&changelog, &semver::Version::new(0, 2, 4), false),
        BumpKind::Major
    );
}

#[test]
fn build_diff_preview_limits_to_concise_changed_lines() {
    let before = "alpha\nbeta\ncharlie\ndelta\necho\nfoxtrot\ngolf\n";
    let after =
        "alpha\nbeta changed\ncharlie\ndelta changed\necho\nfoxtrot changed\ngolf changed\n";

    let preview = build_diff_preview(before, after);

    assert_eq!(
        preview,
        vec![
            "- beta".to_owned(),
            "+ beta changed".to_owned(),
            "- delta".to_owned(),
            "+ delta changed".to_owned(),
            "- foxtrot".to_owned(),
            "+ foxtrot changed".to_owned(),
            "... 1 more changed line(s)".to_owned(),
        ]
    );
}

#[test]
fn current_repo_release_config_matches_the_contract_054_shape() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let pipeline = plan_release_pipeline(root).expect("plan this repository's release");

    assert_eq!(pipeline.identities.len(), 1, "one semver identity");
    let identity = &pipeline.identities[0];
    assert_eq!(identity.name, "effigy");
    assert_eq!(identity.kind, IdentityKind::Semver);
    assert_eq!(identity.tag_format.as_deref(), Some("v{version}"));

    let release_manifest =
        std::fs::read_to_string(root.join("config/release.toml")).expect("read release manifest");
    assert!(release_manifest.contains("sync_files = [\"Cargo.lock\"]"));
    assert!(release_manifest.contains("version_path = \"workspace.package.version\""));
    assert!(!release_manifest.contains("[distribution]"));

    let names = pipeline
        .gates
        .iter()
        .map(|gate| gate.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        vec![
            "preflight",
            "secret-audit",
            "ci",
            "format",
            "test",
            "qa",
            "build",
            "smoke",
            "metadata"
        ]
    );
    let preflight = pipeline
        .gates
        .iter()
        .find(|gate| gate.name == "preflight")
        .expect("preflight gate");
    assert_eq!(preflight.stage, GateStage::Pre);
    assert_eq!(
        preflight.command,
        "sh scripts/release/checks.sh preflight --skip-smoke"
    );
    assert_eq!(preflight.task, None);
    let audit = pipeline
        .gates
        .iter()
        .find(|gate| gate.name == "secret-audit")
        .expect("secret audit gate");
    assert_eq!(audit.stage, GateStage::Certify);
    assert_eq!(audit.command, "sh scripts/release/secret-audit.sh");
    let metadata = pipeline
        .gates
        .iter()
        .find(|gate| gate.name == "metadata")
        .expect("metadata gate");
    assert_eq!(metadata.stage, GateStage::Certify);
    assert_eq!(metadata.task.as_deref(), Some("release:metadata"));
    for gate in &pipeline.gates {
        if gate.name != "preflight" && gate.name != "metadata" {
            assert_eq!(gate.stage, GateStage::Certify, "{}", gate.name);
        }
    }

    assert_eq!(pipeline.artifacts.len(), 1, "one certified artifact");
    assert_eq!(pipeline.artifacts[0].name, "binary");
    assert_eq!(pipeline.artifacts[0].task, "release:artifact");
    assert_eq!(pipeline.artifacts[0].path, "target/release/effigy");

    let targets = pipeline
        .targets
        .iter()
        .map(|target| (target.name.as_str(), target.kind))
        .collect::<Vec<_>>();
    assert_eq!(
        targets,
        vec![("tag", TargetKind::Tag), ("binaries", TargetKind::Task),]
    );
    let binaries = &pipeline.targets[1];
    assert_eq!(binaries.task.as_deref(), Some("release:publish:binaries"));
    assert_eq!(binaries.check.as_deref(), Some("release:check:binaries"));
    assert_eq!(binaries.verify.as_deref(), Some("release:verify:binaries"));

    // A non-`tag` target makes `publish` an approval checkpoint by default
    // (contract 054 §10 ruling 3).
    assert_eq!(pipeline.approvals, vec!["publish".to_owned()]);
    assert!(pipeline.approval_defaulted);

    let manifest_source =
        std::fs::read_to_string(root.join("effigy.toml")).expect("read effigy manifest");
    assert!(manifest_source.contains("config/release.toml"));
    assert!(!root.join("scripts/check-release-gates.sh").exists());
    assert!(!root
        .join("scripts/check-release-install-from-tag.sh")
        .exists());
    assert!(!root.join("scripts/check-release-smoke.sh").exists());
    assert!(!root.join("scripts/prepare-release.sh").exists());
    assert!(root.join("scripts/release/checks.sh").is_file());
}

#[cfg(unix)]
#[test]
fn release_ci_gate_requires_a_successful_manual_run_for_the_exact_head() {
    use std::os::unix::fs::PermissionsExt;

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let candidate_sha = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .expect("read candidate SHA");
    assert!(candidate_sha.status.success());
    let candidate_sha = String::from_utf8(candidate_sha.stdout)
        .expect("UTF-8 SHA")
        .trim()
        .to_owned();

    let fake_bin =
        std::env::temp_dir().join(format!("effigy-release-ci-gate-{}", std::process::id()));
    std::fs::create_dir_all(&fake_bin).expect("create fake bin");
    let fake_gh = fake_bin.join("gh");
    // The gate reads `gh run list --json ... --jq '<one line per run>'`, so the
    // fake answers with one run row: id, head SHA, status, conclusion, url. The
    // head SHA is the answer under test: a run for another commit is a sibling
    // dispatch, not this candidate's.
    std::fs::write(
        &fake_gh,
        "#!/bin/sh\nprintf '%s\\n' \"4242 $EFFIGY_TEST_CI_SHA completed success https://example.invalid/actions/runs/4242\"\n",
    )
    .expect("write fake gh");
    let mut permissions = std::fs::metadata(&fake_gh)
        .expect("fake gh metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&fake_gh, permissions).expect("make fake gh executable");

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run = |reported_sha: &str, bound_commit: Option<&str>| {
        let mut command = std::process::Command::new("sh");
        command
            .arg("scripts/check-release-ci.sh")
            .current_dir(root)
            .env("PATH", &path)
            .env("EFFIGY_TEST_CI_SHA", reported_sha)
            .env_remove("EFFIGY_RELEASE_COMMIT");
        if let Some(bound_commit) = bound_commit {
            command.env("EFFIGY_RELEASE_COMMIT", bound_commit);
        }
        command.output().expect("run CI gate")
    };

    let success = run(&candidate_sha, None);
    assert!(success.status.success());
    assert!(String::from_utf8_lossy(&success.stdout).contains(&candidate_sha));

    // The runner binds the gate to the release candidate: the same commit the
    // gate would read from HEAD passes, and a candidate the work tree is not
    // on refuses instead of proving another commit's CI.
    let bound = run(&candidate_sha, Some(&candidate_sha));
    assert!(bound.status.success());
    let elsewhere = "0123456789abcdef0123456789abcdef01234567";
    let moved = run(&candidate_sha, Some(elsewhere));
    assert!(!moved.status.success());
    let moved_stderr = String::from_utf8_lossy(&moved.stderr);
    assert!(
        moved_stderr.contains(&format!("not release candidate {elsewhere}")),
        "{moved_stderr}"
    );

    let failure = run("different-commit", None);
    assert!(!failure.status.success());
    let stderr = String::from_utf8_lossy(&failure.stderr);
    assert!(
        stderr.contains("hosted CI run #4242 is for commit different-commit"),
        "{stderr}"
    );
    assert!(stderr.contains(&candidate_sha), "{stderr}");

    std::fs::remove_dir_all(fake_bin).expect("remove fake bin");
}

#[cfg(unix)]
#[test]
fn release_ci_gate_waits_for_in_progress_runs_with_empty_conclusions() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir = std::env::temp_dir().join(format!("effigy-ci-wait-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create fake bin");
    let gh = dir.join("gh");
    std::fs::write(&gh, r##"#!/bin/sh
if [ "$2" = watch ]; then
  echo watched >> "$EFFIGY_TEST_WATCH_LOG"
  exit 0
fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = --jq ]; then
    shift
    printf '[{"databaseId":42,"headSha":"%s","status":"in_progress","conclusion":"","url":"https://example.invalid/42"}]' "$EFFIGY_TEST_CI_SHA" | jq -r "$1"
    exit $?
  fi
  shift
done
exit 1
"##).expect("write fake gh");
    let mut permissions = std::fs::metadata(&gh).expect("metadata").permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&gh, permissions).expect("chmod");
    let sha = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .expect("git");
    let sha = String::from_utf8(sha.stdout).expect("sha");
    let log = dir.join("watch.log");
    let run = |no_wait: bool| {
        let mut command = std::process::Command::new("sh");
        command
            .arg("scripts/check-release-ci.sh")
            .current_dir(root)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    dir.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("EFFIGY_TEST_CI_SHA", sha.trim())
            .env("EFFIGY_TEST_WATCH_LOG", &log)
            .env_remove("EFFIGY_RELEASE_COMMIT")
            .env("EFFIGY_RELEASE_NO_WAIT", if no_wait { "1" } else { "0" });
        command.output().expect("run gate")
    };
    let waiting = run(false);
    assert!(
        waiting.status.success(),
        "{}",
        String::from_utf8_lossy(&waiting.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(&log)
            .expect("watch log")
            .lines()
            .count(),
        2
    );
    let immediate = run(true);
    assert!(!immediate.status.success());
    assert!(String::from_utf8_lossy(&immediate.stderr).contains("in_progress, not completed"));
    assert_eq!(
        std::fs::read_to_string(&log)
            .expect("watch log")
            .lines()
            .count(),
        2
    );
    std::fs::remove_dir_all(dir).expect("remove fake bin");
}

#[test]
fn release_gate_steps_name_the_gate_and_its_outcome() {
    use super::ops::{gate_progress, release_gate_summary};
    use effigy_release::{GateResult, ResolvedGate};
    use std::time::Duration;

    let gate = ResolvedGate {
        name: "cargo test".to_owned(),
        command: "effigy test".to_owned(),
        task: Some("test".to_owned()),
        description: None,
        stage: effigy_release::GateStage::Certify,
    };
    assert_eq!(
        gate_progress(2, 5, &gate).detailed_frame_at(Duration::from_secs(3)),
        "running gate cargo test (2/5); waiting for `effigy test` to exit; 3s elapsed"
    );

    let failed = GateResult {
        name: "cargo test".to_owned(),
        description: None,
        command: "effigy test".to_owned(),
        passed: false,
        exit_code: Some(101),
        stdout: String::new(),
        stderr: "a test failed".to_owned(),
        launch_error: None,
        duration_ms: 12_000,
        log_path: Some(std::path::PathBuf::from(
            ".effigy/release/gates/cargo-test.log",
        )),
    };
    let summary = release_gate_summary(2, 5, &failed);
    assert!(
        summary.contains("gate `cargo test` failed after 12s"),
        "{summary}"
    );
    assert!(summary.contains("(2/5)"), "{summary}");
    assert!(summary.contains("its output is in"), "{summary}");
}

#[test]
fn a_release_run_step_names_the_stage_the_gate_and_the_next_stage() {
    use super::ops::{ReleaseRunSteps, NEXT_GATE_OR_STAGE};
    use effigy_release::{GateObserver, GateResult, ResolvedGate};
    use effigy_ui::steps::ProgressSource;
    use std::time::Duration;

    // A test process draws nothing, so the frames are read from the source on a
    // fake clock.
    let progress = ProgressSource::new(
        ProgressFrame::new("running the release through publish").waiting_for(NEXT_GATE_OR_STAGE),
    );
    let root = effigy_ui::steps::live_step(progress.clone());
    let mut observer = ReleaseRunSteps {
        root: root.clone(),
        progress: progress.clone(),
        gate: None,
        platform: None,
    };

    observer.stage("certify");
    assert_eq!(
        progress.detailed_frame_at(Duration::from_secs(3)),
        "running stage certify; waiting for the next gate or stage; 3s elapsed"
    );

    let gate = ResolvedGate {
        name: "cargo test".to_owned(),
        command: "effigy test".to_owned(),
        task: Some("test".to_owned()),
        description: None,
        stage: effigy_release::GateStage::Certify,
    };
    observer.gate_started(2, 5, &gate);
    assert_eq!(
        progress.detailed_frame_at(Duration::from_secs(4)),
        "running gate cargo test (2/5); waiting for `effigy test` to exit; 4s elapsed"
    );

    let result = GateResult {
        name: "cargo test".to_owned(),
        description: None,
        command: "effigy test".to_owned(),
        passed: true,
        exit_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
        launch_error: None,
        duration_ms: 12_000,
        log_path: None,
    };
    observer.gate_finished(2, 5, &result);
    assert_eq!(
        progress.detailed_frame_at(Duration::from_secs(40)),
        "checking the next gate or stage (2/5); waiting for the next gate or stage; last: gate `cargo test` passed after 12s (2/5); 40s elapsed"
    );
}

#[test]
fn a_paused_release_run_names_what_it_waits_on() {
    use super::ops::release_run_summary_text;

    assert_eq!(
        release_run_summary_text("publish", "awaiting approval", Some("publish")),
        "release reached stage `publish` (awaiting approval); waiting on `publish`"
    );
    assert_eq!(
        release_run_summary_text("certify", "complete", None),
        "release reached stage `certify` (complete)"
    );
}

/// A standalone gate run executes commands without resolving a version, so a
/// multi-identity release runs every configured gate instead of refusing
/// (effigy#1294).
#[test]
fn standalone_release_gates_run_every_gate_on_a_multi_identity_release() {
    use super::ops::run_standalone_release_gates;

    let root = std::env::temp_dir().join(format!(
        "effigy-release-multi-identity-gates-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(
        root.join("effigy.toml"),
        "[release.identities.contracts]\nkind = \"source\"\n\n[release.gates.alpha]\ncommand = \"printf alpha-ok > alpha.txt\"\n\n[release.gates.beta]\ncommand = \"printf beta-ok > beta.txt\"\n",
    )
    .expect("write manifest");

    let resolved = effigy_core::resolver::ResolvedTarget {
        resolved_root: root.clone(),
        resolution_mode: effigy_core::resolver::ResolutionMode::Explicit,
        evidence: Vec::new(),
        warnings: Vec::new(),
    };
    let run = run_standalone_release_gates(&resolved, None).expect("gates run");

    assert!(run.passed, "blockers: {:?}", run.blockers);
    assert!(run.blockers.is_empty());
    assert_eq!(run.configured_gate_count, 2);
    assert_eq!(run.executed_gate_count, 2);
    assert!(!run.stopped_early);
    assert!(root.join("alpha.txt").is_file(), "first gate ran");
    assert!(root.join("beta.txt").is_file(), "second gate ran");

    std::fs::remove_dir_all(&root).expect("remove fixture");
}

/// A failed gate on a multi-identity release fails the run and names the gate
/// in the blockers, so the CLI refusal path exits non-zero (effigy#1294).
#[test]
fn standalone_release_gates_report_a_failed_gate_on_a_multi_identity_release() {
    use super::ops::run_standalone_release_gates;

    let root = std::env::temp_dir().join(format!(
        "effigy-release-multi-identity-gate-failure-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(
        root.join("effigy.toml"),
        "[release.identities.contracts]\nkind = \"source\"\n\n[release.gates.smoke]\ncommand = \"printf gate-fail >&2; exit 7\"\n",
    )
    .expect("write manifest");

    let resolved = effigy_core::resolver::ResolvedTarget {
        resolved_root: root.clone(),
        resolution_mode: effigy_core::resolver::ResolutionMode::Explicit,
        evidence: Vec::new(),
        warnings: Vec::new(),
    };
    let run = run_standalone_release_gates(&resolved, None).expect("gate run reports");

    assert!(!run.passed);
    assert!(
        run.blockers
            .iter()
            .any(|blocker| blocker == "gate `smoke` failed"),
        "blockers: {:?}",
        run.blockers
    );

    std::fs::remove_dir_all(&root).expect("remove fixture");
}

/// A broken gate declaration is still refused (and the CLI maps the refusal to
/// a non-zero exit in both text and `--json` modes).
#[test]
fn standalone_release_gates_refuse_a_broken_gate_declaration() {
    use super::ops::run_standalone_release_gates;

    let root =
        std::env::temp_dir().join(format!("effigy-release-broken-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(
        root.join("effigy.toml"),
        "[release.gates.bad]\ncommand = \"printf no\"\ntask = \"qa\"\n",
    )
    .expect("write manifest");

    let resolved = effigy_core::resolver::ResolvedTarget {
        resolved_root: root.clone(),
        resolution_mode: effigy_core::resolver::ResolutionMode::Explicit,
        evidence: Vec::new(),
        warnings: Vec::new(),
    };
    let error = run_standalone_release_gates(&resolved, None)
        .expect_err("broken gate declaration is refused");
    let message = error.to_string();
    assert!(
        message.contains("release.gates.bad sets both `command` and `task`"),
        "{message}"
    );
    assert_eq!(error.process_exit_code(), 1);

    std::fs::remove_dir_all(&root).expect("remove fixture");
}

#[cfg(unix)]
#[test]
fn failed_tagged_release_check_requires_terminal_workflow_and_clear_destinations() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = tempfile::tempdir().expect("recovery check fixture");
    let fake_gh = fixture.path().join("gh");
    let fake_git = fixture.path().join("git");
    let input = fixture.path().join("input.json");
    let output = fixture.path().join("output.json");
    std::fs::write(
        &input,
        r#"{"identities":[{"tag":"v0.2.5","identity":"0.2.5"}]}"#,
    )
    .unwrap();
    std::fs::write(
        &fake_git,
        "#!/bin/sh\nprintf '%s\\n' git@github.com:inflatable-cookie/effigy.git\n",
    )
    .unwrap();
    std::fs::write(&fake_gh, r#"#!/bin/sh
case "$*" in
  *"/release-binaries.yml/runs?"*)
    status=completed
    conclusion=failure
    attempt=1
    case "$FIXTURE_RESULT" in
      in-progress) status=in_progress; conclusion= ;;
      rerun) attempt=2 ;;
    esac
    run=$(jq -cn --arg status "$status" --arg conclusion "$conclusion" --argjson attempt "$attempt"       '{id: 42, display_title: "release: v0.2.5", event: "workflow_dispatch",
        run_attempt: $attempt, status: $status, conclusion: $conclusion}')
    if [ "$FIXTURE_RESULT" = duplicate ]; then
      printf '[{"workflow_runs":[%s]},{"workflow_runs":[%s]}]\n' "$run" "$run"
    else
      printf '[{"workflow_runs":[%s]}]\n' "$run"
    fi
    ;;
  *"/attempts/1/jobs?"*)
    conclusion=skipped
    if [ "$FIXTURE_RESULT" = publish-job-ran ]; then conclusion=failure; fi
    printf '[{"jobs":[{"name":"Create GitHub Release","status":"completed","conclusion":"%s"},{"name":"Update Homebrew tap","status":"completed","conclusion":"skipped"}]}]\n' "$conclusion"
    ;;
  *"/releases?"*)
    case "$FIXTURE_RESULT" in
      release-exists) printf '%s\n' '[[{"tag_name":"v0.2.5","draft":true}]]' ;;
      forge-unreadable) exit 1 ;;
      *) printf '%s\n' '[[]]' ;;
    esac
    ;;
  *"Formula/effigy.rb")
    version=0.2.4
    if [ "$FIXTURE_RESULT" = tap-published ]; then version=0.2.5; fi
    printf '  version "%s"\n' "$version"
    ;;
  *".permissions.push")
    if [ "$FIXTURE_RESULT" = drafts-hidden ]; then printf 'false\n'; else printf 'true\n'; fi
    ;;
  *) exit 1 ;;
esac
"#).unwrap();
    for tool in [&fake_gh, &fake_git] {
        std::fs::set_permissions(tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut paths = vec![fixture.path().to_path_buf()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let path = std::env::join_paths(paths).unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/release/checks.sh");
    for scenario in [
        "safe",
        "in-progress",
        "rerun",
        "duplicate",
        "publish-job-ran",
        "release-exists",
        "forge-unreadable",
        "tap-published",
        "drafts-hidden",
    ] {
        let result = std::process::Command::new("sh")
            .arg(&script)
            .arg("check-binaries")
            .current_dir(fixture.path())
            .env("PATH", &path)
            .env("FIXTURE_RESULT", scenario)
            .env("EFFIGY_RELEASE_INPUT", &input)
            .env("EFFIGY_RELEASE_OUTPUT", &output)
            .env("EFFIGY_RELEASE_CHECK_MODE", "failed-tagged")
            .output()
            .expect("run synthetic binary check");
        if scenario == "safe" {
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            let proof: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap();
            assert_eq!(proof["committed"], false);
            assert_eq!(proof["reconciled"], true);
            assert!(proof["note"].as_str().unwrap().contains("/runs/42"));
            std::fs::remove_file(&output).unwrap();
        } else {
            assert!(!result.status.success(), "{scenario}");
            assert!(!output.exists(), "{scenario} emitted a definite result");
        }
    }
}

/// Non-TTY text mode emits plain per-gate start and finish lines on stderr:
/// index/total, gate name, pass/fail status and elapsed duration. The start
/// line names the command; the finish line is the same summary the TTY step
/// draws (effigy#1343).
#[test]
fn release_gate_plain_progress_lines_name_the_gate_index_outcome_and_duration() {
    use super::ops::{gate_start_line, release_gate_summary};
    use effigy_release::GateResult;

    let gate = effigy_release::ResolvedGate {
        name: "cargo test".to_owned(),
        command: "effigy test".to_owned(),
        task: Some("test".to_owned()),
        description: None,
        stage: effigy_release::GateStage::Certify,
    };
    let start = gate_start_line(2, 5, &gate);
    assert!(start.contains("2/5"), "{start}");
    assert!(start.contains("`cargo test`"), "{start}");
    assert!(start.contains("starting"), "{start}");
    assert!(start.contains("effigy test"), "{start}");

    let result = GateResult {
        name: "cargo test".to_owned(),
        description: None,
        command: "effigy test".to_owned(),
        passed: true,
        exit_code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
        launch_error: None,
        duration_ms: 12_000,
        log_path: None,
    };
    let summary = release_gate_summary(2, 5, &result);
    assert!(summary.contains("`cargo test`"), "{summary}");
    assert!(summary.contains("passed"), "{summary}");
    assert!(summary.contains("(2/5)"), "{summary}");
    assert!(summary.contains("12s"), "{summary}");
}
