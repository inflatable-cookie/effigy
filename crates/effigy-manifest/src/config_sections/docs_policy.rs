use std::collections::BTreeMap;
use std::path::Path;

use crate::ManifestError;

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestDocsPolicyConfig {
    /// Repository-owned docs indexes an agent reads first.
    #[serde(default)]
    pub indexes: BTreeMap<String, ManifestDocsPolicyIndexConfig>,
    /// Next-action policy tables.
    #[serde(default)]
    pub next_actions: BTreeMap<String, ManifestDocsPolicyNextActionConfig>,
    /// Retired in v0.16 (delivery D1): the repository-defined documentation
    /// graph. Accepted only so an older manifest still loads; nothing reads it
    /// and validation names it once so the owner can delete the table.
    #[serde(default, deserialize_with = "retired_table_present")]
    #[schemars(with = "serde_json::Value", extend("deprecated" = true))]
    pub graph: bool,
    /// Removed in v0.16: the cross-repository docs profile. Accepted only so
    /// an older manifest still loads; nothing reads it and validation names it
    /// once so the owner can delete the table.
    #[serde(default, deserialize_with = "retired_table_present")]
    #[schemars(with = "serde_json::Value", extend("deprecated" = true))]
    pub sources: bool,
}

impl ManifestDocsPolicyConfig {
    pub fn validate(&self, manifest_path: &Path) -> Result<(), ManifestError> {
        if self.graph {
            crate::retired_notice::warn(format!(
                "{}: `[docs_policy.graph]` was retired in v0.16 and no command reads it; delete the table. See CHANGELOG.md `[Unreleased]`",
                manifest_path.display()
            ));
        }
        if self.sources {
            crate::retired_notice::warn(format!(
                "{}: `[docs_policy.sources]` was removed in v0.16 and nothing reads it; delete the table. See CHANGELOG.md `[Unreleased]`",
                manifest_path.display()
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestDocsPolicyIndexConfig {
    /// Repository-owned docs index an agent reads first.
    pub file: String,
    /// Directory the index routes over.
    pub dir: String,
    /// Optional heading in the index file that lists the routed entries.
    #[serde(default)]
    pub section: Option<String>,
    /// Optional repository-relative paths excluded from the index.
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestDocsPolicyNextActionConfig {
    /// Docs index validated by this next-action policy.
    pub index: String,
    /// Heading under which next actions are listed.
    pub heading: String,
    /// File listing allowed next-action targets.
    pub allowlist_file: String,
}

/// Record that a retired table is present, whatever its shape: the value is
/// never read, only named once by [`ManifestDocsPolicyConfig::validate`].
fn retired_table_present<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let _ = <toml::Value as serde::Deserialize>::deserialize(deserializer)?;
    Ok(true)
}

#[cfg(test)]
mod retired_graph_tests {
    use super::*;

    const RETIRED: &str = r#"
[catalog]
alias = "older-manifest"

[docs_policy.graph]
roots = ["README.md"]

[docs_policy.graph.kinds.guide]
include = ["docs/guides/*.md"]
default-currentness = "current"
"#;

    #[test]
    fn a_retired_graph_table_loads_and_names_itself_once() {
        let manifest: crate::TaskManifest =
            toml::from_str(RETIRED).expect("an older manifest with the retired table still loads");
        let docs_policy = manifest.docs_policy.expect("docs policy");
        assert!(docs_policy.graph);
        let path = Path::new("/fixtures/retired-graph-once/effigy.toml");
        docs_policy
            .validate(path)
            .expect("a retired table is a warning, never a load failure");
        docs_policy
            .validate(path)
            .expect("validating twice is still not a failure");

        let notices: Vec<String> = crate::retired_notice::take_pending()
            .into_iter()
            .filter(|notice| notice.contains("retired-graph-once"))
            .collect();
        assert_eq!(notices.len(), 1, "one notice per process: {notices:?}");
        assert!(
            notices[0].contains("[docs_policy.graph]") && notices[0].contains("delete the table"),
            "the notice names the table and the action: {}",
            notices[0]
        );
    }

    #[test]
    fn a_retired_sources_table_loads_and_names_itself_once() {
        let manifest: crate::TaskManifest =
            toml::from_str("[docs_policy.sources]\nshare = true\nfront_doors = [\"README.md\"]\n")
                .expect("an older manifest with the v0.16 sources table still loads");
        let docs_policy = manifest.docs_policy.expect("docs policy");
        assert!(docs_policy.sources);
        let path = Path::new("/fixtures/retired-sources-once/effigy.toml");
        docs_policy
            .validate(path)
            .expect("a warning, never a failure");
        docs_policy
            .validate(path)
            .expect("validating twice is fine");

        let notices: Vec<String> = crate::retired_notice::take_pending()
            .into_iter()
            .filter(|notice| notice.contains("retired-sources-once"))
            .collect();
        assert_eq!(notices.len(), 1, "one notice per process: {notices:?}");
        assert!(
            notices[0].contains("[docs_policy.sources]")
                && notices[0].contains("v0.16")
                && notices[0].contains("delete the table"),
            "{}",
            notices[0]
        );
    }

    #[test]
    fn a_manifest_without_the_retired_table_is_silent() {
        let manifest: crate::TaskManifest =
            toml::from_str("[catalog]\nalias = \"current-manifest\"\n")
                .expect("manifest without the retired table loads");
        let docs_policy = manifest.docs_policy.unwrap_or_default();
        assert!(!docs_policy.graph);
        docs_policy
            .validate(Path::new("/fixtures/retired-graph-absent/effigy.toml"))
            .expect("valid");
        assert!(
            !crate::retired_notice::take_pending()
                .iter()
                .any(|notice| notice.contains("retired-graph-absent")),
            "no notice without the retired table"
        );
    }
}
