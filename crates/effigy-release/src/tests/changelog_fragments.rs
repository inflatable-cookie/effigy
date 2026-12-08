//! Read-only release surfaces over a changelog adopted as `changelog.d`
//! fragments: status and plan propose the right version, mutate nothing, and
//! refuse an escape.

use super::*;
use std::path::Path;

const FRAGMENT_BASE: &str = "# Changelog\n\n## [Unreleased]\n\n## [0.2.4] - 2026-10-01\n\n### Fixed\n- A previous release.\n";

/// A single-identity project at 0.2.4 with an empty `[Unreleased]` and the
/// given fragments.
fn fragment_repo(name: &str, fragments: &[(&str, &str)]) -> PathBuf {
    let root = temp_repo(name);
    fs::write(
        root.join("effigy.toml"),
        "[release]\nversion-file = \"VERSION\"\nchangelog = \"CHANGELOG.md\"\n",
    )
    .expect("manifest");
    fs::write(root.join("VERSION"), "0.2.4\n").expect("version");
    fs::write(root.join("CHANGELOG.md"), FRAGMENT_BASE).expect("changelog");
    fs::create_dir_all(root.join("changelog.d")).expect("fragment directory");
    fs::write(root.join("changelog.d/.gitkeep"), "").expect(".gitkeep");
    for (file, body) in fragments {
        fs::write(root.join("changelog.d").join(file), body).expect("fragment");
    }
    root
}

fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    for relative in [
        "CHANGELOG.md",
        "VERSION",
        "effigy.toml",
        "changelog.d/.gitkeep",
        "changelog.d/804-fixed-one.fixed.md",
        "changelog.d/805-added-two.added.md",
    ] {
        if let Ok(bytes) = fs::read(root.join(relative)) {
            files.insert(relative.to_owned(), bytes);
        }
    }
    files
}

#[test]
fn fragment_only_with_an_empty_unreleased_proposes_the_version_its_types_imply() {
    // Pre-1.0: a Fixed fragment is a PATCH, so 0.2.4 proposes 0.2.5.
    let root = fragment_repo(
        "fragment-proposal",
        &[("804-fixed-one.fixed.md", "Fix one.\n")],
    );
    let context = load_release_context(&root).expect("release context");
    assert!(
        !context.unreleased_empty,
        "fragments are unreleased changes"
    );
    assert_eq!(
        context.next_version.map(|v| v.to_string()),
        Some("0.2.5".to_owned())
    );
    assert!(
        context.changelog_diagnostics.is_empty(),
        "{:?}",
        context.changelog_diagnostics
    );

    let plan = crate::plan_release_pipeline(&root).expect("release plan");
    assert!(plan.changelog_valid, "{:?}", plan.changelog_diagnostics);
    assert!(plan.blockers.is_empty(), "{:?}", plan.blockers);
    assert_eq!(plan.changelog_fragments.len(), 1);
    assert!(
        plan.files
            .iter()
            .any(|file| file.ends_with("changelog.d/804-fixed-one.fixed.md")),
        "the plan lists the fragment a prepare would consume: {:?}",
        plan.files
    );
}

#[test]
fn a_removed_fragment_proposes_a_minor_bump_pre_1_0() {
    let root = fragment_repo(
        "fragment-removed",
        &[("804-removed-one.removed.md", "**Breaking:** Removed.\n")],
    );
    let context = load_release_context(&root).expect("release context");
    assert_eq!(
        context.next_version.map(|v| v.to_string()),
        Some("0.3.0".to_owned())
    );
}

#[test]
fn status_and_plan_never_change_the_changelog_or_any_fragment() {
    let root = fragment_repo(
        "fragment-readonly",
        &[
            ("804-fixed-one.fixed.md", "Fix one.\n"),
            ("805-added-two.added.md", "Add two.\n"),
        ],
    );
    let before = snapshot(&root);

    load_release_context(&root).expect("release context");
    crate::plan_release_pipeline(&root).expect("release plan");

    assert_eq!(snapshot(&root), before);
}

#[test]
fn a_symlinked_fragment_directory_blocks_the_plan_without_being_followed() {
    let root = temp_repo("fragment-escape");
    fs::write(
        root.join("effigy.toml"),
        "[release]\nversion-file = \"VERSION\"\nchangelog = \"CHANGELOG.md\"\n",
    )
    .expect("manifest");
    fs::write(root.join("VERSION"), "0.2.4\n").expect("version");
    fs::write(root.join("CHANGELOG.md"), FRAGMENT_BASE).expect("changelog");
    let outside = root.join("outside-fragments");
    fs::create_dir_all(&outside).expect("outside");
    fs::write(outside.join("804-escape.fixed.md"), "Escaped.\n").expect("outside fragment");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root.join("changelog.d")).expect("symlink");

    let plan = crate::plan_release_pipeline(&root).expect("release plan");

    #[cfg(unix)]
    {
        assert!(
            plan.changelog_fragments.is_empty(),
            "nothing outside is folded"
        );
        assert!(!plan.changelog_valid);
        assert!(
            plan.changelog_diagnostics
                .iter()
                .any(|d| d.contains("changelog.d")),
            "{:?}",
            plan.changelog_diagnostics
        );
        assert!(
            outside.join("804-escape.fixed.md").is_file(),
            "outside file untouched"
        );
    }
}

fn override_version(text: &str) -> semver::Version {
    semver::Version::parse(text).expect("override version")
}

fn identity<'a>(
    plan: &'a crate::ReleasePipelinePlan,
    name: &str,
) -> &'a crate::ReleaseIdentityPlan {
    plan.identities
        .iter()
        .find(|identity| identity.name == name)
        .unwrap_or_else(|| panic!("identity {name} in plan"))
}

fn write_two_identity_manifest(root: &Path, follower: bool) {
    let follows = if follower { "follows = \"core\"\n" } else { "" };
    fs::write(
        root.join("effigy.toml"),
        format!(
            "[release]\nchangelog = \"CHANGELOG.md\"\n\n[release.identities.core]\nversion-file = \"core/package.json\"\ntag-format = \"core-v{{version}}\"\n\n[release.identities.react]\nversion-file = \"react/package.json\"\ntag-format = \"react-v{{version}}\"\n{follows}"
        ),
    )
    .expect("manifest");
    for package in ["core", "react"] {
        fs::create_dir_all(root.join(package)).expect("package directory");
        fs::write(
            root.join(package).join("package.json"),
            format!("{{\n  \"name\": \"{package}\",\n  \"version\": \"0.2.4\"\n}}\n"),
        )
        .expect("package.json");
    }
}

#[test]
fn a_version_override_replaces_the_proposed_version_and_its_tag() {
    let root = fragment_repo(
        "override-proposal",
        &[("804-fixed-one.fixed.md", "Fix one.\n")],
    );

    let plan = crate::plan_release_pipeline_with_version(&root, Some(&override_version("0.3.0")))
        .expect("release plan with override");

    let app = &plan.identities[0];
    assert_eq!(
        app.next_version.as_ref().map(ToString::to_string),
        Some("0.3.0".to_owned())
    );
    assert_eq!(app.tag.as_deref(), Some("v0.3.0"));
    assert_eq!(
        app.bump.as_deref(),
        Some("minor"),
        "0.2.4 -> 0.3.0 cuts a minor, not the patch the fragments suggest"
    );
    assert!(
        app.files.iter().any(|file| file.ends_with("VERSION")),
        "the version file is planned: {:?}",
        app.files
    );
}

#[test]
fn a_version_override_refuses_a_version_not_above_the_current_one() {
    let root = fragment_repo(
        "override-not-above",
        &[("804-fixed-one.fixed.md", "Fix one.\n")],
    );

    for version in ["0.2.3", "0.2.4"] {
        let error =
            crate::plan_release_pipeline_with_version(&root, Some(&override_version(version)))
                .expect_err("a version at or below current must be refused");
        assert!(
            error
                .to_string()
                .contains("must be greater than current version 0.2.4"),
            "{version}: {error}"
        );
    }
}

#[test]
fn a_version_override_refuses_a_version_the_changelog_already_released() {
    let root = fragment_repo(
        "override-released",
        &[("804-fixed-one.fixed.md", "Fix one.\n")],
    );
    fs::write(
        root.join("CHANGELOG.md"),
        "# Changelog\n\n## [Unreleased]\n\n## [0.3.0] - 2026-10-02\n\n### Fixed\n- Shipped already.\n\n## [0.2.4] - 2026-10-01\n\n### Fixed\n- A previous release.\n",
    )
    .expect("changelog");

    let error = crate::plan_release_pipeline_with_version(&root, Some(&override_version("0.3.0")))
        .expect_err("an already-released version must be refused");

    assert!(
        error
            .to_string()
            .contains("the changelog already contains release version 0.3.0"),
        "{error}"
    );
}

#[test]
fn a_version_override_refuses_more_than_one_leading_semver_identity() {
    let root = fragment_repo(
        "override-two-leaders",
        &[("804-fixed-one.fixed.md", "Fix one.\n")],
    );
    write_two_identity_manifest(&root, false);

    let error = crate::plan_release_pipeline_with_version(&root, Some(&override_version("0.3.0")))
        .expect_err("two independent semver identities must be refused");

    assert!(
        error
            .to_string()
            .contains("this release declares 2 (core, react)"),
        "{error}"
    );
}

#[test]
fn a_follower_takes_the_overridden_version_under_its_own_tag_format() {
    let root = fragment_repo(
        "override-follower",
        &[("804-fixed-one.fixed.md", "Fix one.\n")],
    );
    write_two_identity_manifest(&root, true);

    let plan = crate::plan_release_pipeline_with_version(&root, Some(&override_version("0.3.0")))
        .expect("release plan with override");

    for name in ["core", "react"] {
        assert_eq!(
            identity(&plan, name)
                .next_version
                .as_ref()
                .map(ToString::to_string),
            Some("0.3.0".to_owned()),
            "{name} is released at the leader's overridden version"
        );
    }
    assert_eq!(identity(&plan, "core").tag.as_deref(), Some("core-v0.3.0"));
    assert_eq!(
        identity(&plan, "react").tag.as_deref(),
        Some("react-v0.3.0")
    );
    assert!(
        identity(&plan, "react")
            .files
            .iter()
            .any(|file| file.ends_with("react/package.json")),
        "the follower's version file is planned: {:?}",
        identity(&plan, "react").files
    );
}

#[test]
fn a_version_override_reports_the_bump_it_cuts_from_the_current_version() {
    // Fragments suggest a patch; each override reports the bump it actually cuts.
    let root = fragment_repo("override-bump", &[("804-fixed-one.fixed.md", "Fix one.\n")]);
    for (version, bump) in [("0.2.5", "patch"), ("0.3.0", "minor")] {
        let plan =
            crate::plan_release_pipeline_with_version(&root, Some(&override_version(version)))
                .expect("release plan with override");
        assert_eq!(plan.identities[0].bump.as_deref(), Some(bump), "{version}");
    }
    let plan = crate::plan_release_pipeline(&root).expect("release plan");
    assert_eq!(
        plan.identities[0].bump.as_deref(),
        Some("patch"),
        "fragments suggest patch"
    );
}
