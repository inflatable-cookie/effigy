use indexmap::IndexMap;

/// One `[release]` table (contract 054 §4).
///
/// The top-level single-identity keys are the shorthand for a one-`semver`
/// identity release. `identities`, `artifacts`, `targets` and `approve` express
/// the wider pipeline; `effigy release status` and `effigy release --plan`
/// resolve them today (contract 054 §5).
#[derive(Debug, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestReleaseConfig {
    /// File carrying the single identity's version; the shorthand sets `kind = "semver"`.
    #[serde(default, alias = "version-file")]
    #[schemars(extend("x-effigy-aliases" = ["version-file"]))]
    pub version_file: Option<String>,
    /// Dotted path to the version inside `version_file` when it is not at the root.
    #[serde(default, alias = "version-path")]
    #[schemars(extend("x-effigy-aliases" = ["version-path"]))]
    pub version_path: Option<String>,
    /// Changelog path for the shorthand identity; defaults to `CHANGELOG.md`.
    #[serde(default)]
    pub changelog: Option<String>,
    /// Treat the shorthand identity as pre-1.0 for version bump rules.
    #[serde(default, alias = "pre-1-0")]
    #[schemars(extend("x-effigy-aliases" = ["pre-1-0"]))]
    pub pre_1_0: Option<bool>,
    /// Use the current version for the initial tag instead of bumping it.
    #[serde(default, alias = "initial-tag-current-version")]
    #[schemars(extend("x-effigy-aliases" = ["initial-tag-current-version"]))]
    pub initial_tag_current_version: Option<bool>,
    /// Files that carry the identity's version and are updated together with the version file.
    #[serde(default, alias = "sync-files")]
    #[schemars(extend("x-effigy-aliases" = ["sync-files"]))]
    pub sync_files: Vec<String>,
    #[serde(
        default,
        rename = "sync-catalog-pack-support-policy",
        deserialize_with = "reject_catalog_pack_support_policy"
    )]
    #[schemars(skip)]
    _retired_catalog_pack_support_policy: Option<toml::Value>,
    /// Release gates keyed by name: a shell command string or a table with command/task and stage.
    #[serde(default)]
    pub gates: IndexMap<String, ManifestReleaseGateConfig>,
    /// Tag template with `{version}` placeholder; defaults to `v{version}`.
    #[serde(default, alias = "tag-format")]
    #[schemars(extend("x-effigy-aliases" = ["tag-format"]))]
    pub tag_format: Option<String>,
    /// Named identities (contract 054 §4.2, §4.3). Absent or empty means the
    /// shorthand's single identity.
    #[serde(default)]
    pub identities: IndexMap<String, ManifestReleaseIdentityConfig>,
    /// Build artifacts recorded by certify and carried by every target.
    #[serde(default)]
    pub artifacts: IndexMap<String, ManifestReleaseArtifactConfig>,
    /// Publish destinations, in declared order (contract 054 §4.2).
    #[serde(default)]
    pub targets: IndexMap<String, ManifestReleaseTargetConfig>,
    /// Stage boundaries that stop the Run for approval. `null` (the key is
    /// absent) means the §10 ruling 3 default: `publish` when any target is not
    /// a `tag` target, nothing otherwise. An explicit empty list means never.
    #[serde(default)]
    pub approve: Option<Vec<String>>,
}

fn reject_catalog_pack_support_policy<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<toml::Value>, D::Error> {
    let _: serde::de::IgnoredAny = serde::Deserialize::deserialize(deserializer)?;
    Err(serde::de::Error::custom("`release.sync-catalog-pack-support-policy` was removed in v0.15 with the catalog-pack runtime; remove the key and delete the policy file"))
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestReleaseGateConfig {
    Command(String),
    Detailed(ManifestReleaseGateDetails),
}

/// A gate runs either a shell `command` or an Effigy `task`, in one `stage`.
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestReleaseGateDetails {
    /// Shell command that runs the gate.
    #[serde(default)]
    pub command: Option<String>,
    /// Effigy task selector that runs the gate.
    #[serde(default)]
    pub task: Option<String>,
    /// Optional human description of the gate.
    #[serde(default)]
    pub description: Option<String>,
    /// Stage that runs the gate: `pre` or `certify` (default `certify`).
    #[serde(default)]
    pub stage: Option<ManifestReleaseGateStage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestReleaseGateStage {
    Pre,
    Certify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestReleaseIdentityKind {
    /// A version file, bumped from the changelog.
    Semver,
    /// The digest of the identity's artifact.
    Digest,
    /// The source commit SHA.
    Source,
    /// A project task prints the identity.
    Task,
}

#[derive(Debug, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestReleaseIdentityConfig {
    /// Identity kind: `semver` (default), `digest`, `source`, or `task`.
    #[serde(default)]
    pub kind: Option<ManifestReleaseIdentityKind>,
    /// For `kind = "semver"`: file carrying this identity's version.
    #[serde(default, alias = "version-file")]
    #[schemars(extend("x-effigy-aliases" = ["version-file"]))]
    pub version_file: Option<String>,
    /// For `kind = "semver"`: dotted path to the version inside `version_file`.
    #[serde(default, alias = "version-path")]
    #[schemars(extend("x-effigy-aliases" = ["version-path"]))]
    pub version_path: Option<String>,
    /// For `kind = "semver"`: tag template with `{version}` placeholder.
    #[serde(default, alias = "tag-format")]
    #[schemars(extend("x-effigy-aliases" = ["tag-format"]))]
    pub tag_format: Option<String>,
    /// Bump together with this identity instead of independently.
    #[serde(default)]
    pub follows: Option<String>,
    /// For `kind = "task"`: the task that prints this identity.
    #[serde(default)]
    pub task: Option<String>,
    /// For `kind = "semver"`: this identity's own changelog. Its fragments live
    /// in `changelog.d/` beside it. Absent means `release.changelog`.
    #[serde(default)]
    pub changelog: Option<String>,
    /// For `kind = "semver"`: the files that carry this identity's version.
    /// Absent or empty means `release.sync_files`.
    #[serde(default, alias = "sync-files")]
    #[schemars(extend("x-effigy-aliases" = ["sync-files"]))]
    pub sync_files: Vec<String>,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestReleaseArtifactConfig {
    /// Task selector that builds this release artifact.
    pub task: String,
    /// Path to the built artifact, relative to the repository root.
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestReleaseTargetKind {
    Tag,
    Task,
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestReleaseTargetConfig {
    /// Target kind: `tag` pushes one annotated tag per identity, `task` runs a project publish task.
    pub kind: ManifestReleaseTargetKind,
    /// For `kind = "task"`: the task that publishes the candidate.
    #[serde(default)]
    pub task: Option<String>,
    /// For `kind = "task"`: the idempotency probe that reports whether this
    /// candidate is already at the destination (contract 054 §7).
    #[serde(default)]
    pub check: Option<String>,
    /// The task that verifies what was published.
    #[serde(default)]
    pub verify: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_gates_preserve_declaration_order() {
        let parsed: ManifestReleaseConfig = toml::from_str(
            r#"
[gates]
zoo = "printf zoo"
alpha = "printf alpha"
"#,
        )
        .expect("parse release gates");
        assert_eq!(
            parsed.gates.keys().cloned().collect::<Vec<_>>(),
            vec!["zoo".to_owned(), "alpha".to_owned()]
        );
    }

    #[test]
    fn release_gate_details_accept_a_task_and_a_stage() {
        let parsed: ManifestReleaseConfig = toml::from_str(
            r#"
[gates.qa]
task = "qa"
stage = "pre"

[gates.pack]
command = "node pack.js"
stage = "certify"
"#,
        )
        .expect("parse gate task and stage");
        match parsed.gates.get("qa") {
            Some(ManifestReleaseGateConfig::Detailed(details)) => {
                assert_eq!(details.task.as_deref(), Some("qa"));
                assert_eq!(details.command, None);
                assert_eq!(details.stage, Some(ManifestReleaseGateStage::Pre));
            }
            other => panic!("expected detailed qa gate, got {other:?}"),
        }
        match parsed.gates.get("pack") {
            Some(ManifestReleaseGateConfig::Detailed(details)) => {
                assert_eq!(details.stage, Some(ManifestReleaseGateStage::Certify));
            }
            other => panic!("expected detailed pack gate, got {other:?}"),
        }
    }

    #[test]
    fn release_identities_artifacts_targets_and_approve_parse() {
        let parsed: ManifestReleaseConfig = toml::from_str(
            r#"
changelog = "CHANGELOG.md"
approve = ["publish"]

[identities.core]
version-file = "packages/core/package.json"
tag-format = "core-v{version}"

[identities.react]
version-file = "packages/react/package.json"
tag-format = "react-v{version}"
follows = "core"

[identities.site]
kind = "digest"

[artifacts.site]
task = "build"
path = "dist/"

[targets.tags]
kind = "tag"

[targets.npm]
kind = "task"
task = "release:publish:npm"
check = "release:check:npm"
verify = "release:verify:npm"
"#,
        )
        .expect("parse release pipeline");

        assert_eq!(
            parsed.identities.keys().cloned().collect::<Vec<_>>(),
            vec!["core".to_owned(), "react".to_owned(), "site".to_owned()]
        );
        let react = parsed.identities.get("react").expect("react identity");
        assert_eq!(react.kind, None);
        assert_eq!(react.follows.as_deref(), Some("core"));
        assert_eq!(
            parsed.identities.get("site").and_then(|site| site.kind),
            Some(ManifestReleaseIdentityKind::Digest)
        );
        assert_eq!(
            parsed.artifacts.get("site").map(|a| a.path.as_str()),
            Some("dist/")
        );
        assert_eq!(
            parsed.targets.get("tags").map(|t| t.kind),
            Some(ManifestReleaseTargetKind::Tag)
        );
        let npm = parsed.targets.get("npm").expect("npm target");
        assert_eq!(npm.kind, ManifestReleaseTargetKind::Task);
        assert_eq!(npm.task.as_deref(), Some("release:publish:npm"));
        assert_eq!(npm.check.as_deref(), Some("release:check:npm"));
        assert_eq!(npm.verify.as_deref(), Some("release:verify:npm"));
        assert_eq!(parsed.approve, Some(vec!["publish".to_owned()]));
    }

    #[test]
    fn release_identity_changelog_and_sync_files_parse_and_default_to_absent() {
        let parsed: ManifestReleaseConfig = toml::from_str(
            r#"
[identities.rust]
version_file = "rust/Cargo.toml"
changelog = "rust/CHANGELOG.md"
sync_files = ["rust/Cargo.lock"]

[identities.ts]
version_file = "ts/package.json"
sync-files = ["ts/package-lock.json"]

[identities.config]
version_file = "config/VERSION"
"#,
        )
        .expect("parse per-identity changelog and sync files");
        let identity = |name: &str| parsed.identities.get(name).expect("identity");
        assert_eq!(
            identity("rust").changelog.as_deref(),
            Some("rust/CHANGELOG.md")
        );
        assert_eq!(identity("rust").sync_files, ["rust/Cargo.lock"]);
        assert_eq!(identity("ts").sync_files, ["ts/package-lock.json"]);
        assert_eq!(identity("config").changelog, None);
        assert!(identity("config").sync_files.is_empty());
    }

    #[test]
    fn release_approve_distinguishes_absent_from_empty() {
        let absent: ManifestReleaseConfig =
            toml::from_str("changelog = \"CHANGELOG.md\"\n").expect("parse without approve");
        assert_eq!(absent.approve, None);
        let empty: ManifestReleaseConfig =
            toml::from_str("approve = []\n").expect("parse with an empty approve");
        assert_eq!(empty.approve, Some(Vec::new()));
    }

    #[test]
    fn release_unknown_identity_key_is_refused() {
        let error = toml::from_str::<ManifestReleaseConfig>(
            r#"
[identities.core]
version-file = "package.json"
bump = "minor"
"#,
        )
        .expect_err("unknown identity key must be refused");
        assert!(error.to_string().contains("bump"), "{error}");
    }

    #[test]
    fn release_unknown_identity_kind_is_refused() {
        let error = toml::from_str::<ManifestReleaseConfig>(
            r#"
[identities.core]
kind = "calendar"
"#,
        )
        .expect_err("unknown kind must be refused");
        assert!(error.to_string().contains("calendar"), "{error}");
    }

    #[test]
    fn release_accepts_primary_snake_case_and_deprecated_kebab_case_aliases() {
        let snake: ManifestReleaseConfig = toml::from_str(
            r#"
version_file = "Cargo.toml"
version_path = "workspace.package.version"
pre_1_0 = true
initial_tag_current_version = true
sync_files = ["Cargo.lock"]
tag_format = "v{version}"

[identities.core]
version_file = "packages/core/package.json"
version_path = "version"
tag_format = "core-v{version}"
"#,
        )
        .expect("parse snake_case release keys");

        let kebab: ManifestReleaseConfig = toml::from_str(
            r#"
version-file = "Cargo.toml"
version-path = "workspace.package.version"
pre-1-0 = true
initial-tag-current-version = true
sync-files = ["Cargo.lock"]
tag-format = "v{version}"

[identities.core]
version-file = "packages/core/package.json"
version-path = "version"
tag-format = "core-v{version}"
"#,
        )
        .expect("parse deprecated kebab-case release aliases");

        for parsed in [&snake, &kebab] {
            assert_eq!(parsed.version_file.as_deref(), Some("Cargo.toml"));
            assert_eq!(
                parsed.version_path.as_deref(),
                Some("workspace.package.version")
            );
            assert_eq!(parsed.pre_1_0, Some(true));
            assert_eq!(parsed.initial_tag_current_version, Some(true));
            assert_eq!(parsed.sync_files, vec!["Cargo.lock"]);
            assert_eq!(parsed.tag_format.as_deref(), Some("v{version}"));
            let core = parsed.identities.get("core").expect("core identity");
            assert_eq!(
                core.version_file.as_deref(),
                Some("packages/core/package.json")
            );
            assert_eq!(core.version_path.as_deref(), Some("version"));
            assert_eq!(core.tag_format.as_deref(), Some("core-v{version}"));
        }
    }
}
