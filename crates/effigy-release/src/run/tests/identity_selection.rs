//! Release trains: per-identity changelog and sync files, and `--identity`
//! selection through the real release Run (contract 054 §4.2, §5).

use super::*;
use crate::plan_release_pipeline_scoped;

fn names(selection: &[&str]) -> Vec<String> {
    selection.iter().map(|name| (*name).to_owned()).collect()
}

fn changelog(version: &str, unreleased: &str) -> String {
    format!(
        "# Changelog\n\n## [Unreleased]\n\n{unreleased}## [{version}] - 2026-10-01\n\n### Fixed\n- A previous release.\n"
    )
}

const TRAINS_MANIFEST: &str = r#"[release]
changelog = "CHANGELOG.md"

[release.identities.rust]
version-file = "rust/VERSION"
changelog = "rust/CHANGELOG.md"
tag-format = "rust-v{version}"

[release.identities.ts]
version-file = "ts/package.json"
changelog = "ts/CHANGELOG.md"
sync-files = ["ts/package-lock.json"]
tag-format = "ts-v{version}"

[release.identities.config]
version-file = "config/VERSION"
tag-format = "config-v{version}"

[release.targets.tags]
kind = "tag"
"#;

/// Three trains: `rust` notes in a fragment, `ts` with a lockfile of its own,
/// and `config` on the release-level changelog.
fn trains(label: &str, manifest: &str) -> Fixture {
    let fixture = fixture(label);
    let root = &fixture.root;
    write(root, "effigy.toml", manifest);
    write(root, ".gitignore", "dist/\n.effigy/\n");
    write(root, "rust/VERSION", "1.0.0\n");
    write(root, "rust/CHANGELOG.md", &changelog("1.0.0", ""));
    write(root, "rust/changelog.d/.gitkeep", "");
    write(
        root,
        "rust/changelog.d/1-parser.added.md",
        "A faster parser.\n",
    );
    write(
        root,
        "ts/package.json",
        "{\n  \"name\": \"ts\",\n  \"version\": \"2.0.0\"\n}\n",
    );
    write(
        root,
        "ts/package-lock.json",
        "{\n  \"name\": \"ts\",\n  \"version\": \"2.0.0\",\n  \"lockfileVersion\": 3,\n  \"packages\": {\n    \"\": {\n      \"name\": \"ts\",\n      \"version\": \"2.0.0\"\n    }\n  }\n}\n",
    );
    write(
        root,
        "ts/CHANGELOG.md",
        &changelog("2.0.0", "### Fixed\n- A crash.\n\n"),
    );
    write(root, "config/VERSION", "0.3.0\n");
    write(
        root,
        "CHANGELOG.md",
        &changelog("0.3.0", "### Added\n- A key.\n\n"),
    );
    commit_and_push(&fixture);
    fixture
}

fn read(fixture: &Fixture, relative: &str) -> String {
    std::fs::read_to_string(fixture.root.join(relative)).expect("read fixture file")
}

/// Every file a train owns, to show a release of another train left it alone.
fn owned(fixture: &Fixture, paths: &[&str]) -> Vec<String> {
    paths.iter().map(|path| read(fixture, path)).collect()
}

const RUST_FILES: [&str; 3] = [
    "rust/VERSION",
    "rust/CHANGELOG.md",
    "rust/changelog.d/1-parser.added.md",
];
const TS_FILES: [&str; 3] = ["ts/package.json", "ts/package-lock.json", "ts/CHANGELOG.md"];
const CONFIG_FILES: [&str; 2] = ["config/VERSION", "CHANGELOG.md"];

fn selected(
    fixture: &Fixture,
    effects: &mut TestEffects,
    selection: &[&str],
    to: Option<ReleaseStage>,
) -> Result<ReleaseRunOutcome, ReleaseError> {
    let mut invocation = request(fixture, ReleaseAction::Run, to);
    invocation.identities = names(selection);
    effects.bind_invocation(&invocation.action, to);
    run_release(&invocation, effects)
}

#[test]
fn a_selected_train_releases_alone_and_leaves_the_others_untouched() {
    let fixture = trains("identity-one-train", TRAINS_MANIFEST);
    let rust = owned(&fixture, &RUST_FILES);
    let config = owned(&fixture, &CONFIG_FILES);
    let mut effects = TestEffects::new(&fixture.root);

    let outcome = selected(&fixture, &mut effects, &["ts"], None).expect("release ts");

    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);
    assert_eq!(outcome.record.selected_identities, names(&["ts"]));
    assert_eq!(effects.pushes, ["ts-v2.0.1"]);
    let recorded = outcome
        .record
        .identities
        .iter()
        .map(|identity| identity.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(recorded, ["ts"]);
    assert!(read(&fixture, "ts/package.json").contains("2.0.1"));
    assert_eq!(
        read(&fixture, "ts/package-lock.json")
            .matches("2.0.1")
            .count(),
        2
    );
    assert!(read(&fixture, "ts/CHANGELOG.md").contains("## [2.0.1]"));
    assert_eq!(owned(&fixture, &RUST_FILES), rust);
    assert_eq!(owned(&fixture, &CONFIG_FILES), config);

    // The next train cuts from its own changelog and fragments.
    let ts = owned(&fixture, &TS_FILES);
    let outcome = selected(&fixture, &mut effects, &["rust"], None).expect("release rust");

    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);
    assert_eq!(effects.pushes, ["ts-v2.0.1", "rust-v1.1.0"]);
    assert_eq!(read(&fixture, "rust/VERSION").trim(), "1.1.0");
    assert!(read(&fixture, "rust/CHANGELOG.md").contains("A faster parser."));
    assert!(!fixture
        .root
        .join("rust/changelog.d/1-parser.added.md")
        .exists());
    assert_eq!(owned(&fixture, &TS_FILES), ts);
    assert_eq!(owned(&fixture, &CONFIG_FILES), config);
}

#[test]
fn every_train_releases_from_its_own_changelog_without_a_selection() {
    let fixture = trains("identity-all-trains", TRAINS_MANIFEST);
    let mut effects = TestEffects::new(&fixture.root);

    let outcome = selected(&fixture, &mut effects, &[], None).expect("release all");

    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);
    assert!(outcome.record.selected_identities.is_empty());
    assert_eq!(
        effects.pushes,
        ["rust-v1.1.0", "ts-v2.0.1", "config-v0.3.1"]
    );
    assert!(read(&fixture, "rust/CHANGELOG.md").contains("## [1.1.0]"));
    assert!(read(&fixture, "ts/CHANGELOG.md").contains("## [2.0.1]"));
    assert!(read(&fixture, "CHANGELOG.md").contains("## [0.3.1]"));
    assert!(!read(&fixture, "CHANGELOG.md").contains("A faster parser."));
}

#[test]
fn an_unfinished_run_keeps_its_selection() {
    let fixture = trains("identity-resume", TRAINS_MANIFEST);
    let mut effects = TestEffects::new(&fixture.root);
    let stopped = selected(
        &fixture,
        &mut effects,
        &["config"],
        Some(ReleaseStage::Validate),
    )
    .expect("validate config");
    assert_eq!(stopped.record.selected_identities, names(&["config"]));

    let refused = selected(&fixture, &mut effects, &["ts"], None).expect_err("another train");
    assert!(
        refused
            .to_string()
            .contains("releases config, not `--identity ts`"),
        "{refused}"
    );
    let candidate = active_release_candidate(&fixture.home, &fixture.root)
        .expect("active candidate")
        .expect("unfinished Run");
    assert_eq!(candidate.identities, names(&["config"]));

    // Neither the resume nor anything after it carries the flag.
    let resumed = resume(&fixture, &mut effects);

    assert_eq!(resumed.record.status, ReleaseRunStatus::Complete);
    assert_eq!(resumed.record.selected_identities, names(&["config"]));
    assert_eq!(effects.pushes, ["config-v0.3.1"]);
}

#[test]
fn approval_continues_the_selection_and_skips_another_identitys_target() {
    let manifest = format!(
        "{TRAINS_MANIFEST}\n[release.targets.rust]\nkind = \"task\"\ntask = \"publish:rust\"\n\n[release.targets.ts]\nkind = \"task\"\ntask = \"publish:ts\"\n"
    );
    let fixture = trains("identity-approve", &manifest);
    let mut effects = TestEffects::new(&fixture.root);
    effects
        .task_outputs
        .insert("publish:ts".to_owned(), r#"{"committed":true}"#.to_owned());
    let waiting = selected(&fixture, &mut effects, &["ts"], None).expect("release ts");
    assert_eq!(waiting.record.status, ReleaseRunStatus::AwaitingApproval);

    let approved = run(
        &fixture,
        &mut effects,
        ReleaseAction::Approve {
            run: waiting.record.release_id.clone(),
        },
        None,
    );

    assert_eq!(approved.record.status, ReleaseRunStatus::Complete);
    assert_eq!(effects.tasks, ["publish:ts"]);
    assert_eq!(effects.pushes, ["ts-v2.0.1"]);
    let identities = effects.inputs[0]["identities"]
        .as_array()
        .expect("task input identities");
    assert_eq!(identities.len(), 1);
    assert_eq!(identities[0]["name"], "ts");
}

#[test]
fn an_empty_train_blocks_only_a_release_that_includes_it() {
    let fixture = trains("identity-empty-train", TRAINS_MANIFEST);
    write(&fixture.root, "ts/CHANGELOG.md", &changelog("2.0.0", ""));

    let all = plan_release_pipeline_scoped(&fixture.root, None, &[]).expect("plan all");
    let blocker = all
        .blockers
        .iter()
        .find(|blocker| blocker.contains("no entries"))
        .expect("empty train blocker");
    assert!(blocker.ends_with("ts/CHANGELOG.md"), "{blocker}");
    assert_eq!(all.changelogs.len(), 3);

    let rust =
        plan_release_pipeline_scoped(&fixture.root, None, &names(&["rust"])).expect("plan rust");
    assert!(rust.ready, "{:?}", rust.blockers);
    assert_eq!(rust.changelog_path, fixture.root.join("rust/CHANGELOG.md"));
    assert_eq!(
        rust.files,
        [
            fixture.root.join("rust/VERSION"),
            fixture.root.join("rust/CHANGELOG.md"),
            fixture.root.join("rust/changelog.d/1-parser.added.md"),
        ]
    );
}

#[test]
fn a_version_override_applies_to_the_selected_train() {
    let fixture = trains("identity-override", TRAINS_MANIFEST);
    let version = semver::Version::parse("3.0.0").expect("version");

    let plan = plan_release_pipeline_scoped(&fixture.root, Some(&version), &names(&["ts"]))
        .expect("plan ts");

    assert_eq!(plan.identities[0].tag.as_deref(), Some("ts-v3.0.0"));
}

fn refusal(fixture: &Fixture, selection: &[&str]) -> String {
    plan_release_pipeline_scoped(&fixture.root, None, &names(selection))
        .expect_err("selection is refused")
        .to_string()
}

#[test]
fn a_selection_that_names_or_splits_wrongly_is_refused() {
    let fixture = trains("identity-unknown", TRAINS_MANIFEST);
    let unknown = refusal(&fixture, &["ts", "swift"]);
    assert!(
        unknown.contains("names `swift`, which is not a release identity")
            && unknown.contains("rust, ts, config"),
        "{unknown}"
    );

    // Two identities on the release-level changelog release together.
    let shared = trains(
        "identity-shared-notes",
        &TRAINS_MANIFEST.replace("changelog = \"ts/CHANGELOG.md\"\n", ""),
    );
    let split = refusal(&shared, &["config"]);
    assert!(split.contains("share the changelog"), "{split}");
    plan_release_pipeline_scoped(&shared.root, None, &names(&["config", "ts"]))
        .expect("both sharers");

    let follows = fixture_two_identity("identity-follows");
    let split = refusal(&follows, &["react"]);
    assert!(split.contains("splits a `follows` group"), "{split}");

    let lockfile = trains(
        "identity-shared-lockfile",
        &TRAINS_MANIFEST.replace(
            "tag-format = \"config-v{version}\"",
            "tag-format = \"config-v{version}\"\nsync-files = [\"ts/package-lock.json\"]",
        ),
    );
    let split = refusal(&lockfile, &["ts"]);
    assert!(split.contains("both write the sync file"), "{split}");
}

fn fixture_two_identity(label: &str) -> Fixture {
    let fixture = fixture(label);
    two_identity_project(&fixture);
    fixture
}

#[test]
fn the_shorthand_accepts_only_its_own_identity_name() {
    let fixture = fixture("identity-shorthand");
    write(&fixture.root, "VERSION", "0.2.4\n");
    write(&fixture.root, "CHANGELOG.md", CHANGELOG);
    commit_and_push(&fixture);

    let unknown = refusal(&fixture, &["app"]);
    assert!(
        unknown.contains("shorthand, whose identity is project"),
        "{unknown}"
    );
    let plan = plan_release_pipeline_scoped(&fixture.root, None, &names(&["project"]))
        .expect("the repository's own name");
    assert_eq!(plan.identities.len(), 1);
}

#[test]
fn changelogs_that_would_share_fragments_or_split_a_follow_group_are_refused() {
    let shared = trains(
        "identity-shared-fragments",
        &TRAINS_MANIFEST.replace(
            "changelog = \"ts/CHANGELOG.md\"",
            "changelog = \"TS_CHANGELOG.md\"",
        ),
    );
    write(&shared.root, "TS_CHANGELOG.md", &changelog("2.0.0", ""));
    let error = refusal(&shared, &[]);
    assert!(error.contains("share one `changelog.d/`"), "{error}");

    let follows = trains(
        "identity-follow-notes",
        &TRAINS_MANIFEST.replace(
            "tag-format = \"ts-v{version}\"",
            "tag-format = \"ts-v{version}\"\nfollows = \"rust\"",
        ),
    );
    let error = refusal(&follows, &[]);
    assert!(error.contains("reads a different changelog"), "{error}");
}

#[test]
fn a_sync_file_never_writes_another_identitys_version_file() {
    for (label, manifest) in [
        (
            "identity-sync-own",
            TRAINS_MANIFEST.replace("ts/package-lock.json", "ts/package.json"),
        ),
        // `ts` has its own list, so only the other trains inherit this one.
        (
            "identity-sync-inherited",
            TRAINS_MANIFEST.replace(
                "changelog = \"CHANGELOG.md\"",
                "changelog = \"CHANGELOG.md\"\nsync_files = [\"ts/package.json\"]",
            ),
        ),
    ] {
        let fixture = trains(label, &manifest);
        let error = refusal(&fixture, &[]);
        assert!(error.contains("must not repeat"), "{label}: {error}");
    }
}
