//! Changelog fragments through the real release Run (contract 054 §3, §5).
//!
//! These use the same fake-forge fixture as the rest of this module: a whole
//! project with its own bare remote and HOME, and `TestEffects` in place of
//! GitHub, tags and publication. Nothing reaches a real remote.

use super::*;

const FRAGMENT_CHANGELOG: &str = "# Changelog\n\n## [Unreleased]\n\n## [0.2.4] - 2026-10-01\n\n### Fixed\n- A previous release.\n";

/// The single-identity project at 0.2.4, with its changelog moved to
/// fragments: an empty `[Unreleased]`, `.gitkeep`, and three fragments.
fn fragment_project(fixture: &Fixture) {
    single_identity_project(fixture);
    write(&fixture.root, "CHANGELOG.md", FRAGMENT_CHANGELOG);
    write(&fixture.root, "changelog.d/.gitkeep", "");
    write(
        &fixture.root,
        "changelog.d/804-fixed-one.fixed.md",
        "Fix one.\n",
    );
    write(
        &fixture.root,
        "changelog.d/805-added-two.added.md",
        "Add two.\n",
    );
    write(
        &fixture.root,
        "changelog.d/806-security-three.security.md",
        "Harden three.\n",
    );
    commit_all(&fixture.root, "fragments");
}

fn fragment_fixture(label: &str) -> Fixture {
    let fixture = fixture(label);
    fragment_project(&fixture);
    fixture
}

/// Every byte the fragment project owns, keyed by repository-relative path.
fn fragment_bytes(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    for relative in [
        "CHANGELOG.md",
        "Cargo.toml",
        "changelog.d/.gitkeep",
        "changelog.d/804-fixed-one.fixed.md",
        "changelog.d/805-added-two.added.md",
        "changelog.d/806-security-three.security.md",
    ] {
        if let Ok(bytes) = std::fs::read(root.join(relative)) {
            files.insert(relative.to_owned(), bytes);
        }
    }
    files
}

#[test]
fn a_fragment_prepare_folds_exactly_the_planned_set_and_leaves_unreleased_empty() {
    let fixture = fragment_fixture("frag-fold");
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    assert!(
        outcome.succeeded(),
        "run failed: {:?}",
        outcome.record.errors
    );
    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);
    let changelog =
        std::fs::read_to_string(fixture.root.join("CHANGELOG.md")).expect("CHANGELOG.md");
    assert!(
        changelog.starts_with("# Changelog\n"),
        "published preamble kept: {changelog}"
    );
    assert!(
        changelog.contains("## [Unreleased]\n\n## [0.2.5] - "),
        "Unreleased is empty and the new version follows it: {changelog}"
    );
    assert!(
        changelog.contains(
            "### Added\n- Add two.\n\n### Fixed\n- Fix one.\n\n### Security\n- Harden three.\n\n## [0.2.4] - 2026-10-01"
        ),
        "fragments fold in profile category order with the published release kept below: {changelog}"
    );
    for consumed in [
        "changelog.d/804-fixed-one.fixed.md",
        "changelog.d/805-added-two.added.md",
        "changelog.d/806-security-three.security.md",
    ] {
        assert!(
            !fixture.root.join(consumed).exists(),
            "{consumed} must be consumed"
        );
    }
    assert!(
        fixture.root.join("changelog.d/.gitkeep").is_file(),
        "the adoption marker survives"
    );
    assert_eq!(git(&fixture.root, &["status", "--porcelain"]), "");
    let folded = git(
        &fixture.root,
        &["show", "--name-status", "--format=", "HEAD"],
    );
    assert!(
        folded.contains("D\tchangelog.d/804-fixed-one.fixed.md"),
        "the commit records each removal: {folded}"
    );
}

#[test]
fn a_failed_prepare_commit_restores_the_changelog_and_every_fragment_byte_for_byte() {
    let fixture = fragment_fixture("frag-commit");
    let before = fragment_bytes(&fixture.root);
    let mut effects = TestEffects::new(&fixture.root);
    effects.fail_commit = true;

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("could not commit")),
        "{:?}",
        outcome.record.errors
    );
    assert_eq!(fragment_bytes(&fixture.root), before);
    assert_eq!(git(&fixture.root, &["status", "--porcelain"]), "");
    assert!(remote_tags(&fixture).is_empty());
}

#[test]
fn a_fragment_that_cannot_be_removed_rolls_back_the_whole_fold() {
    let fixture = fragment_fixture("frag-remove");
    let before = fragment_bytes(&fixture.root);
    // A read-only folder refuses the fragment removal after the version file
    // and the changelog were already written, so the rollback has to restore
    // them. A privileged account can still delete, so the proof is then skipped
    // rather than faked.
    let folder = fixture.root.join("changelog.d");
    // The enforcement probe lives in a sibling directory so `changelog.d/`
    // stays valid (stray non-`.md` files are fragment blockers). Tracked,
    // so the tree is clean when the Run starts.
    let probe_dir = fixture.root.join("chmod-probe.d");
    std::fs::create_dir_all(&probe_dir).expect("probe dir");
    let probe = probe_dir.join("probe.txt");
    std::fs::write(&probe, "probe\n").expect("probe");
    commit_all(&fixture.root, "probe");
    set_mode(&probe_dir, 0o555);
    let enforced = std::fs::remove_file(&probe).is_err();
    set_mode(&probe_dir, 0o755);
    if !enforced {
        return;
    }
    set_mode(&folder, 0o555);

    let mut effects = TestEffects::new(&fixture.root);
    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    set_mode(&folder, 0o755);
    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("rolled back")),
        "{:?}",
        outcome.record.errors
    );
    assert_eq!(outcome.record.candidate_commit, None);
    assert_eq!(fragment_bytes(&fixture.root), before);
    assert_eq!(git(&fixture.root, &["status", "--porcelain"]), "");
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("mode");
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

#[test]
fn a_pre_gate_failure_touches_neither_the_changelog_nor_any_fragment() {
    let fixture = fragment_fixture("frag-gate");
    write(&fixture.root, "gates/pre.sh", "#!/bin/sh\nexit 1\n");
    commit_all(&fixture.root, "failing pre gate");
    let before = fragment_bytes(&fixture.root);
    let mut effects = TestEffects::new(&fixture.root);

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert_eq!(outcome.record.candidate_commit, None);
    assert_eq!(fragment_bytes(&fixture.root), before);
    assert_eq!(git(&fixture.root, &["status", "--porcelain"]), "");
}

#[test]
fn a_malformed_fragment_stops_the_run_before_any_mutation() {
    let fixture = fragment_fixture("frag-malformed");
    write(
        &fixture.root,
        "changelog.d/807-bad.deprecated.md",
        "Not a canonical type.\n",
    );
    commit_all(&fixture.root, "malformed fragment");
    let before = fragment_bytes(&fixture.root);
    let mut effects = TestEffects::new(&fixture.root);

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    assert_ne!(outcome.record.status, ReleaseRunStatus::Complete);
    assert_eq!(outcome.record.candidate_commit, None);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("807-bad.deprecated.md")),
        "the error names the malformed file: {:?}",
        outcome.record.errors
    );
    assert_eq!(fragment_bytes(&fixture.root), before);
}

#[test]
fn a_fragment_that_changes_after_the_plan_is_refused_before_a_partial_fold() {
    // Planning-boundary proof: the planned set is read, the bytes change, and
    // prepare's mutation planning refuses before any file is written. This is
    // not an end-to-end prepare; the Run tests above are.
    let fixture = fragment_fixture("frag-drift");
    let plan = crate::plan_release_pipeline(&fixture.root).expect("release plan");
    assert_eq!(plan.changelog_fragments.len(), 3);
    write(
        &fixture.root,
        "changelog.d/805-added-two.added.md",
        "Edited after the plan.\n",
    );
    let before = fragment_bytes(&fixture.root);

    let error = plan_prepare_mutations(&plan).expect_err("drift must refuse");

    assert!(
        error
            .to_string()
            .contains("changed since the release was planned"),
        "{error}"
    );
    assert_eq!(fragment_bytes(&fixture.root), before);
}

#[test]
fn a_new_fragment_after_the_plan_is_refused_too() {
    let fixture = fragment_fixture("frag-new");
    let plan = crate::plan_release_pipeline(&fixture.root).expect("release plan");
    write(&fixture.root, "changelog.d/807-late.fixed.md", "Late.\n");

    let error = plan_prepare_mutations(&plan).expect_err("a new fragment must refuse");

    assert!(
        error
            .to_string()
            .contains("changed since the release was planned"),
        "{error}"
    );
}

/// A Run that cuts `version` instead of the changelog-derived one.
fn run_with_version(
    fixture: &Fixture,
    effects: &mut TestEffects,
    version: &str,
) -> ReleaseRunOutcome {
    let mut request = request(fixture, ReleaseAction::Run, None);
    request.version_override = Some(semver::Version::parse(version).expect("override version"));
    effects.bind_invocation(&ReleaseAction::Run, None);
    run_release(&request, effects).expect("release invocation")
}

/// The message a refused `--version` Run gives: an error from the Run itself,
/// or the blockers the Run recorded before it mutated anything.
fn refused_run(fixture: &Fixture, version: &str) -> String {
    let mut effects = TestEffects::new(&fixture.root);
    let mut request = request(fixture, ReleaseAction::Run, None);
    request.version_override = Some(semver::Version::parse(version).expect("override version"));
    effects.bind_invocation(&ReleaseAction::Run, None);
    match run_release(&request, &mut effects) {
        Err(error) => error.to_string(),
        Ok(outcome) => {
            assert_ne!(outcome.record.status, ReleaseRunStatus::Complete);
            assert_eq!(
                outcome.record.candidate_commit, None,
                "nothing was prepared"
            );
            assert!(effects.pushes.is_empty(), "nothing was pushed");
            outcome.record.errors.join("; ")
        }
    }
}

#[test]
fn a_run_version_override_cuts_the_named_version_and_folds_fragments_under_it() {
    let fixture = fragment_fixture("frag-version");
    // The fixture's certify gate proves 0.2.5; this Run cuts 0.3.0.
    write(
        &fixture.root,
        "gates/certify.sh",
        "#!/bin/sh\nset -e\ngrep -q 'version = \"0.3.0\"' Cargo.toml\necho certified\n",
    );
    commit_all(&fixture.root, "certify 0.3.0");
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.3.0.tgz".to_owned());

    let outcome = run_with_version(&fixture, &mut effects, "0.3.0");

    assert!(
        outcome.succeeded(),
        "run failed: {:?}",
        outcome.record.errors
    );
    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);
    let cargo = std::fs::read_to_string(fixture.root.join("Cargo.toml")).expect("Cargo.toml");
    assert!(cargo.contains("version = \"0.3.0\""), "{cargo}");
    let changelog =
        std::fs::read_to_string(fixture.root.join("CHANGELOG.md")).expect("CHANGELOG.md");
    assert!(
        changelog.contains("## [Unreleased]\n\n## [0.3.0] - "),
        "{changelog}"
    );
    assert!(
        changelog.contains(
            "### Added\n- Add two.\n\n### Fixed\n- Fix one.\n\n### Security\n- Harden three.\n\n## [0.2.4] - 2026-10-01"
        ),
        "fragments fold under the named version: {changelog}"
    );
    for consumed in [
        "changelog.d/804-fixed-one.fixed.md",
        "changelog.d/805-added-two.added.md",
        "changelog.d/806-security-three.security.md",
    ] {
        assert!(
            !fixture.root.join(consumed).exists(),
            "{consumed} must be consumed"
        );
    }
    let tags = remote_tags(&fixture);
    assert!(tags.contains_key("v0.3.0"), "{tags:?}");
    assert!(!tags.contains_key("v0.2.5"), "{tags:?}");
}

#[test]
fn a_run_version_override_refuses_a_tag_that_already_exists_locally() {
    let fixture = fragment_fixture("frag-version-tag");
    git(&fixture.root, &["tag", "v0.3.0"]);

    let message = refused_run(&fixture, "0.3.0");

    assert!(
        message.contains("release tag already exists locally: v0.3.0"),
        "{message}"
    );
    assert!(remote_tags(&fixture).is_empty());
}

#[test]
fn a_run_version_override_refuses_a_version_not_above_the_current_one() {
    let fixture = fragment_fixture("frag-version-not-above");
    let before = fragment_bytes(&fixture.root);

    let message = refused_run(&fixture, "0.2.4");

    assert!(
        message.contains("must be greater than current version 0.2.4"),
        "{message}"
    );
    assert_eq!(fragment_bytes(&fixture.root), before);
}

#[test]
fn a_run_version_override_refuses_a_version_the_changelog_already_released() {
    let fixture = fragment_fixture("frag-version-released");
    write(
        &fixture.root,
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n## [0.3.0] - 2026-10-02\n\n### Fixed\n- Shipped already.\n\n## [0.2.4] - 2026-10-01\n\n### Fixed\n- A previous release.\n",
    );
    commit_all(&fixture.root, "released 0.3.0");

    let message = refused_run(&fixture, "0.3.0");

    assert!(
        message.contains("the changelog already contains release version 0.3.0"),
        "{message}"
    );
}

#[test]
fn a_run_version_override_refuses_more_than_one_leading_semver_identity() {
    let fixture = fixture("version-two-leaders");
    two_identity_project(&fixture);
    write(
        &fixture.root,
        "effigy.toml",
        r#"[release]
changelog = "CHANGELOG.md"

[release.identities.core]
version-file = "packages/core/package.json"
tag-format = "core-v{version}"

[release.identities.react]
version-file = "packages/react/package.json"
tag-format = "react-v{version}"

[release.targets.tags]
kind = "tag"
"#,
    );
    commit_all(&fixture.root, "two independent identities");

    let message = refused_run(&fixture, "2.0.0");

    assert!(
        message.contains("this release declares 2 (core, react)"),
        "{message}"
    );
}

#[test]
fn a_run_version_override_moves_a_follower_to_the_leaders_version() {
    let fixture = fixture("version-follower");
    two_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);

    let outcome = run_with_version(&fixture, &mut effects, "2.0.0");

    assert!(
        outcome.succeeded(),
        "run failed: {:?}",
        outcome.record.errors
    );
    let tags = remote_tags(&fixture);
    assert!(tags.contains_key("core-v2.0.0"), "{tags:?}");
    assert!(tags.contains_key("react-v2.0.0"), "{tags:?}");
    assert!(!tags.contains_key("core-v1.1.0"), "{tags:?}");
    let react = std::fs::read_to_string(fixture.root.join("packages/react/package.json"))
        .expect("react package.json");
    assert!(react.contains("\"version\": \"2.0.0\""), "{react}");
}

#[test]
fn a_run_version_override_is_refused_while_a_run_is_unfinished() {
    let fixture = fixture("version-unfinished");
    two_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    // The second tag push never happens, so the first Run stops unfinished.
    effects.failed_push_on = Some(2);
    let first = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_ne!(first.record.status, ReleaseRunStatus::Complete);

    let error = run_release(
        &{
            let mut request = request(&fixture, ReleaseAction::Run, None);
            request.version_override = Some(semver::Version::parse("2.0.0").expect("version"));
            request
        },
        &mut effects,
    )
    .expect_err("an unfinished Run keeps its candidate, so the override is refused");

    assert!(
        error
            .to_string()
            .contains("applies only when a release Run starts"),
        "{error}"
    );
}

#[test]
fn a_version_override_is_recorded_and_a_resume_from_before_prepare_cuts_the_same_version() {
    let fixture = fragment_fixture("frag-version-resume");
    write(
        &fixture.root,
        "gates/certify.sh",
        "#!/bin/sh\nset -e\ngrep -q 'version = \"0.3.0\"' Cargo.toml\necho certified\n",
    );
    commit_all(&fixture.root, "certify 0.3.0");
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.3.0.tgz".to_owned());
    let version = semver::Version::parse("0.3.0").expect("version");

    // Stop at validate, before prepare writes anything.
    let mut stopping = request(&fixture, ReleaseAction::Run, Some(ReleaseStage::Validate));
    stopping.version_override = Some(version.clone());
    effects.bind_invocation(&ReleaseAction::Run, Some(ReleaseStage::Validate));
    let stopped = run_release(&stopping, &mut effects).expect("release invocation");
    assert_ne!(
        stopped.record.status,
        ReleaseRunStatus::Complete,
        "{:?}",
        stopped.record.errors
    );
    assert_eq!(stopped.record.version_override.as_deref(), Some("0.3.0"));
    assert_eq!(
        stopped.record.identities[0].identity.as_deref(),
        Some("0.3.0")
    );
    assert_eq!(stopped.record.identities[0].tag.as_deref(), Some("v0.3.0"));
    assert_eq!(
        active_release_candidate(&fixture.home, &fixture.root)
            .expect("active candidate")
            .and_then(|candidate| candidate.version_override),
        Some(version)
    );

    // The resume carries no flag, yet cuts the version the Run recorded.
    let resumed = resume(&fixture, &mut effects);

    assert!(
        resumed.succeeded(),
        "resume failed: {:?}",
        resumed.record.errors
    );
    assert_eq!(resumed.record.status, ReleaseRunStatus::Complete);
    let cargo = std::fs::read_to_string(fixture.root.join("Cargo.toml")).expect("Cargo.toml");
    assert!(cargo.contains("version = \"0.3.0\""), "{cargo}");
    let changelog =
        std::fs::read_to_string(fixture.root.join("CHANGELOG.md")).expect("CHANGELOG.md");
    assert!(
        changelog.contains("## [Unreleased]\n\n## [0.3.0] - "),
        "{changelog}"
    );
    let tags = remote_tags(&fixture);
    assert!(tags.contains_key("v0.3.0"), "{tags:?}");
    assert!(!tags.contains_key("v0.2.5"), "{tags:?}");
}

#[test]
fn a_resume_refuses_before_any_write_when_planning_no_longer_resolves_the_frozen_tag() {
    let fixture = fragment_fixture("frag-version-frozen");
    write(
        &fixture.root,
        "gates/certify.sh",
        "#!/bin/sh\nset -e\ngrep -q 'version = \"0.3.0\"' Cargo.toml\necho certified\n",
    );
    commit_all(&fixture.root, "certify 0.3.0");
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.3.0.tgz".to_owned());
    let version = semver::Version::parse("0.3.0").expect("version");

    // Validate freezes 0.3.0 under v0.3.0, then the Run stops before prepare.
    let mut stopping = request(&fixture, ReleaseAction::Run, Some(ReleaseStage::Validate));
    stopping.version_override = Some(version);
    effects.bind_invocation(&ReleaseAction::Run, Some(ReleaseStage::Validate));
    let stopped = run_release(&stopping, &mut effects).expect("release invocation");
    assert_eq!(
        stopped.record.identities[0].tag.as_deref(),
        Some("v0.3.0"),
        "{:?}",
        stopped.record.errors
    );

    // Re-planning now resolves the same version under a different tag. The
    // change is committed, so the tree stays clean and only the plan moves.
    let manifest = std::fs::read_to_string(fixture.root.join("effigy.toml")).expect("effigy.toml");
    assert!(
        manifest.contains("tag-format = \"v{version}\""),
        "{manifest}"
    );
    write(
        &fixture.root,
        "effigy.toml",
        &manifest.replace(
            "tag-format = \"v{version}\"",
            "tag-format = \"rel-{version}\"",
        ),
    );
    commit_all(&fixture.root, "retag the release");
    let before = fragment_bytes(&fixture.root);

    let message = match run_release(
        &request(
            &fixture,
            ReleaseAction::Resume {
                run: stopped.record.release_id.clone(),
            },
            None,
        ),
        &mut effects,
    ) {
        Err(error) => error.to_string(),
        Ok(outcome) => {
            assert_ne!(outcome.record.status, ReleaseRunStatus::Complete);
            assert_eq!(
                outcome.record.candidate_commit, None,
                "nothing was prepared"
            );
            outcome.record.errors.join("; ")
        }
    };

    assert!(
        message.contains("froze identity") && message.contains("at 0.3.0 (tag v0.3.0)"),
        "{message}"
    );
    assert!(
        message.contains("planning now resolves 0.3.0 (tag rel-0.3.0)"),
        "{message}"
    );
    assert_eq!(
        fragment_bytes(&fixture.root),
        before,
        "no version file, changelog or fragment changed"
    );
    let cargo = std::fs::read_to_string(fixture.root.join("Cargo.toml")).expect("Cargo.toml");
    assert!(cargo.contains("version = \"0.2.4\""), "{cargo}");
    assert!(remote_tags(&fixture).is_empty(), "nothing was published");
}
