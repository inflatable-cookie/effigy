use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::{
    drifted_artifacts, project_manifest_schema, render_reference, schema_of, write_artifacts,
    ALIASES_KEY, REFERENCE_ARTIFACT_PATH, SCHEMA_ARTIFACT_PATH,
};
use crate::config_sections::*;
use crate::manifest_section::{ManifestIncludeDirective, ManifestSectionConfig};
use crate::qa_groups::{ManifestQaCoverageGapTable, ManifestQaMemberTable};
use crate::retired_sections::{
    RETIRED_CATALOG_KEY, RETIRED_DOCS_POLICY_KEY, RETIRED_SCAN_SECTIONS,
};
use crate::test_config::{ManifestTestRunnerOverrideTable, ManifestTestSuiteTable};
use crate::*;

fn paths(artifacts: &[super::ManifestArtifact]) -> Vec<&str> {
    artifacts.iter().map(|artifact| artifact.path).collect()
}

/// The retired task `cache` surface stays out of the published schema: no
/// `ManifestTaskCache` definition and no `cache` property on `ManifestTask`.
#[test]
fn the_manifest_schema_does_not_advertise_a_task_cache_field() {
    let schema = project_manifest_schema();
    let defs = schema["$defs"]
        .as_object()
        .expect("the schema has definitions");
    assert!(
        defs.get("ManifestTaskCache").is_none(),
        "the schema must not publish a retired `ManifestTaskCache` definition"
    );
    let properties = schema["$defs"]["ManifestTask"]["properties"]
        .as_object()
        .expect("ManifestTask has properties");
    assert!(
        !properties.contains_key("cache"),
        "the schema must not advertise `cache` as a supported task field"
    );
}

fn reference_section<'a>(reference: &'a str, heading: &str) -> &'a str {
    let (_, rest) = reference
        .split_once(heading)
        .unwrap_or_else(|| panic!("reference must contain section {heading}"));
    rest.split("\n## ").next().unwrap_or(rest)
}

fn reference_variant<'a>(section: &'a str, tag: &str) -> &'a str {
    let marker = format!("### `type = \"{tag}\"`");
    let (_, rest) = section
        .split_once(&marker)
        .unwrap_or_else(|| panic!("section must contain {marker}"));
    rest.split("\n### ").next().unwrap_or(rest)
}

#[test]
fn the_generated_reference_describes_bundle_variants_and_their_required_fields() {
    let reference = render_reference(&project_manifest_schema());
    for (heading, description) in [
        ("## BundleBase", "bundle.base"),
        ("## CatalogSourceConfig", "catalog.sources.<name>"),
    ] {
        let section = reference_section(&reference, heading);
        assert!(
            section.contains(&format!("At `{description}`.")),
            "{heading} names its path: {section}"
        );

        let path = reference_variant(section, "path");
        assert!(
            path.contains("| `dir` (required) | string | Repository-relative directory containing `bundle.toml` and its `effigy.toml` defaults template. |"),
            "{heading} path variant: {path}"
        );
        assert!(path.contains("Repo-local bundle directory; requires `dir`."));
        assert!(!path.contains("| `url`"), "path variant has no url: {path}");

        let git = reference_variant(section, "git");
        assert!(
            git.contains("| `url` (required) | string | Git URL of the bundle repository. |"),
            "{heading} git variant: {git}"
        );
        assert!(git.contains("| `ref` | string |"));
        assert!(git.contains("| `rev` | string |"));
        assert!(!git.contains("| `dir`"), "git variant has no dir: {git}");

        let oci = reference_variant(section, "oci");
        assert!(
            oci.contains("| `url` (required) | string | OCI artifact reference of the bundle. |"),
            "{heading} oci variant: {oci}"
        );
        assert!(!oci.contains("| `ref`"), "oci variant has no ref: {oci}");
        assert!(!oci.contains("| `rev`"), "oci variant has no rev: {oci}");
        assert!(!oci.contains("| `dir`"), "oci variant has no dir: {oci}");
    }

    let catalog = reference_section(&reference, "## CatalogSourceConfig");
    for tag in ["path", "git", "oci"] {
        let variant = reference_variant(catalog, tag);
        assert!(
            variant.contains("| `update` | `\"auto\"` or `\"manual\"` | How Prepare paths treat a pin that is behind its declaration or upstream: auto (default) or manual. |"),
            "catalog source {tag} variant keeps update description: {variant}"
        );
    }
}

#[test]
fn the_generated_reference_has_no_empty_setting_descriptions() {
    let reference = render_reference(&project_manifest_schema());
    for line in reference.lines().filter(|line| line.starts_with("| `")) {
        let cells: Vec<&str> = line.trim_matches('|').split(" | ").map(str::trim).collect();
        assert_eq!(cells.len(), 3, "unexpected reference row: {line}");
        assert!(
            !cells[2].is_empty(),
            "reference row must describe the setting: {line}"
        );
    }
}

#[test]
fn committed_artifacts_match_the_serde_model() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let drifted =
        drifted_artifacts(&workspace, &project_manifest_schema()).expect("read artifacts");
    assert!(
        drifted.is_empty(),
        "run `effigy manifest:schema:write`; drifted: {:?}",
        paths(&drifted)
    );
}

/// The break probe: the production model plus one field nobody registered.
#[derive(JsonSchema)]
#[allow(dead_code)]
struct ProbedManifest {
    #[schemars(flatten)]
    model: TaskManifest,
    unregistered_probe: Option<ProbedSection>,
}

#[derive(JsonSchema)]
#[allow(dead_code)]
struct ProbedSection {
    undocumented_probe_key: Option<bool>,
}

#[test]
fn an_unregistered_serde_field_fails_the_drift_check_until_regenerated() {
    let workspace = tempfile::tempdir().expect("artifact fixture");
    let current = project_manifest_schema();
    write_artifacts(workspace.path(), &current).expect("write current artifacts");
    assert!(drifted_artifacts(workspace.path(), &current)
        .expect("check current")
        .is_empty());

    let probed = schema_of::<ProbedManifest>();
    let drifted = drifted_artifacts(workspace.path(), &probed).expect("check probed");
    assert_eq!(
        paths(&drifted),
        [SCHEMA_ARTIFACT_PATH, REFERENCE_ARTIFACT_PATH],
        "an added field must fail both artifacts"
    );
    for artifact in &drifted {
        assert!(
            artifact.contents.contains("undocumented_probe_key"),
            "{} does not describe the added field",
            artifact.path
        );
    }

    write_artifacts(workspace.path(), &probed).expect("regenerate");
    assert!(drifted_artifacts(workspace.path(), &probed)
        .expect("check regenerated")
        .is_empty());
    // Removing the field again is drift too.
    assert_eq!(
        drifted_artifacts(workspace.path(), &current)
            .expect("check removal")
            .len(),
        2
    );
}

/// The keys serde itself says a closed table accepts, read from its refusal of
/// an unknown one. `prefix` supplies whatever must precede that key.
fn parser_keys<T: DeserializeOwned>(prefix: &str) -> BTreeSet<String> {
    let text = format!("{prefix}__effigy_probe = 1");
    let Err(error) = toml::from_str::<T>(&text) else {
        panic!("an unknown key must be refused");
    };
    let message = error.message().to_owned();
    let (_, expected) = message
        .split_once("expected")
        .unwrap_or_else(|| panic!("unexpected serde error shape: {message}"));
    expected
        .split('`')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

fn schema_keys(table: &Value) -> BTreeSet<String> {
    table["properties"]
        .as_object()
        .expect("a table schema has properties")
        .keys()
        .cloned()
        .collect()
}

fn keys(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

/// Every closed table in the schema names exactly the keys the parser accepts.
/// This catches what a derive can miss, such as a serde alias or a skipped
/// field, and a new closed table fails until it is listed here.
#[test]
fn closed_tables_accept_exactly_the_keys_the_parser_accepts() {
    macro_rules! tables {
        ($($name:literal => $model:ty),+ $(,)?) => {
            BTreeMap::from([$(($name, parser_keys::<$model>(""))),+])
        };
    }
    let mut parsed: BTreeMap<&str, BTreeSet<String>> = tables! {
        "ManifestBootstrapConfig" => ManifestBootstrapConfig,
        "ManifestCatalog" => ManifestCatalog,
        "ManifestCompositionSection" => ManifestSectionConfig,
        "ManifestContainerConfig" => ManifestContainerConfig,
        "ManifestContainerDataConfig" => ManifestContainerDataConfig,
        "ManifestContainerDnsConfig" => ManifestContainerDnsConfig,
        "ManifestContainerDnsDomainDefaults" => ManifestContainerDnsDomainDefaults,
        "ManifestContainerDnsRouteConfig" => ManifestContainerDnsRouteConfig,
        "ManifestContainerExecAliasTableConfig" => ManifestContainerExecAliasTableConfig,
        "ManifestContainerFsEventsTable" => ManifestContainerFsEventsTable,
        "ManifestContainerHealthConfig" => ManifestContainerHealthConfig,
        "ManifestContainerHostConfig" => ManifestContainerHostConfig,
        "ManifestContainerHostMountTable" => ManifestContainerHostMountTable,
        "ManifestContainerHostProcess" => ManifestContainerHostProcess,
        "ManifestContainerLifecycleConfig" => ManifestContainerLifecycleConfig,
        "ManifestContainerSecretsConfig" => ManifestContainerSecretsConfig,
        "ManifestContractsConfig" => ManifestContractsConfig,
        "ManifestDataConfig" => ManifestDataConfig,
        "ManifestDataTargetConfig" => ManifestDataTargetConfig,
        "ManifestDefer" => ManifestDefer,
        "ManifestDocsPolicyConfig" => ManifestDocsPolicyConfig,
        "ManifestDocsPolicyIndexConfig" => ManifestDocsPolicyIndexConfig,
        "ManifestDocsPolicyNextActionConfig" => ManifestDocsPolicyNextActionConfig,
        "ManifestDuplicateBlocksConfig" => ManifestDuplicateBlocksConfig,
        "ManifestEnvSchemaConfig" => ManifestEnvSchemaConfig,
        "ManifestGodFilesConfig" => ManifestGodFilesConfig,
        "ManifestIncludeDirective" => ManifestIncludeDirective,
        "ManifestInlineTaskDefinition" => ManifestInlineTaskDefinition,
        "ManifestIsolationAdoption" => ManifestIsolationAdoption,
        "ManifestIsolationConfig" => ManifestIsolationConfig,
        "ManifestManagedConcurrentEntry" => ManifestManagedConcurrentEntry,
        "ManifestManagedHostListener" => ManifestManagedHostListener,
        "ManifestManagedHostListenerReadiness" => ManifestManagedHostListenerReadiness,
        "ManifestManagedHostListenerRoute" => ManifestManagedHostListenerRoute,
        "ManifestManagedProfile" => ManifestManagedProfile,
        "ManifestManagedRunStepTable" => ManifestManagedRunStepTable,
        "ManifestPackageManagerConfig" => ManifestPackageManagerConfig,
        "ManifestParallelStep" => ManifestParallelStep,
        "ManifestPinnedSourceConfig" => ManifestPinnedSourceConfig,
        "ManifestQaCoverageGapTable" => ManifestQaCoverageGapTable,
        "ManifestQaGroupTable" => ManifestQaGroupTable,
        "ManifestQaMemberTable" => ManifestQaMemberTable,
        "ManifestQaSection" => ManifestQaSection,
        "ManifestReleaseArtifactConfig" => ManifestReleaseArtifactConfig,
        "ManifestReleaseConfig" => ManifestReleaseConfig,
        "ManifestReleaseGateDetails" => ManifestReleaseGateDetails,
        "ManifestReleaseIdentityConfig" => ManifestReleaseIdentityConfig,
        "ManifestReleaseTargetConfig" => ManifestReleaseTargetConfig,
        "ManifestScanConfig" => ManifestScanConfig,
        "ManifestSecretKeyConfig" => ManifestSecretKeyConfig,
        "ManifestSecretsConfig" => ManifestSecretsConfig,
        "ManifestSecretsExternalConfig" => ManifestSecretsExternalConfig,
        "ManifestSecretsVaultConfig" => ManifestSecretsVaultConfig,
        "ManifestSystemConfig" => ManifestSystemConfig,
        "ManifestSystemMountTable" => ManifestSystemMountTable,
        "ManifestTask" => ManifestTask,
        "ManifestTaskDefaultsConfig" => ManifestTaskDefaultsConfig,
        "ManifestTestConfig" => ManifestTestConfig,
        "ManifestTestRunnerOverrideTable" => ManifestTestRunnerOverrideTable,
        "ManifestTestSuiteTable" => ManifestTestSuiteTable,
        "ManifestWorkspaceConfig" => ManifestWorkspaceConfig,
    };
    parsed.insert("<root>", parser_keys::<TaskManifest>(""));

    // Refused on sight with replacement advice, so the schema omits them.
    let refused = BTreeMap::from([
        ("ManifestQaGroupTable", keys(&["hard_timeout_ms"])),
        (
            "ManifestReleaseConfig",
            keys(&["sync-catalog-pack-support-policy"]),
        ),
        (
            "ManifestSecretsVaultConfig",
            keys(&["identity", "unlock", "external"]),
        ),
    ]);
    // Removed before parsing, or owned by composition, so serde never lists them.
    let mut root_extras = keys(crate::RETIRED_MANIFEST_TOP_LEVEL_KEYS);
    root_extras.insert("manifest".to_owned());
    let added = BTreeMap::from([
        ("<root>", root_extras),
        ("ManifestCatalog", keys(&[RETIRED_CATALOG_KEY])),
        ("ManifestDocsPolicyConfig", keys(&[RETIRED_DOCS_POLICY_KEY])),
        (
            "ManifestScanConfig",
            RETIRED_SCAN_SECTIONS
                .iter()
                .map(|(key, _)| (*key).to_owned())
                .collect(),
        ),
    ]);

    let schema = project_manifest_schema();
    assert!(
        !schema.to_string().contains(ALIASES_KEY),
        "every alias annotation expands into a property"
    );
    for (name, parser) in &parsed {
        let table = if *name == "<root>" {
            &schema
        } else {
            &schema["$defs"][*name]
        };
        let mut expected = parser.clone();
        for key in refused.get(name).into_iter().flatten() {
            assert!(expected.remove(key), "{name}: `{key}` is no longer parsed");
        }
        expected.extend(added.get(name).into_iter().flatten().cloned());
        assert_eq!(schema_keys(table), expected, "{name}");
    }

    // The two tagged source tables are checked per `type`.
    for (kind, parser) in [
        (
            "path",
            parser_keys::<ManifestBundleBase>("type = \"path\"\n"),
        ),
        ("git", parser_keys::<ManifestBundleBase>("type = \"git\"\n")),
        ("oci", parser_keys::<ManifestBundleBase>("type = \"oci\"\n")),
    ] {
        for (name, extra) in [
            ("ManifestBundleBase", &[][..]),
            ("ManifestCatalogSourceConfig", &["update"][..]),
        ] {
            let variant = schema["$defs"][name]["oneOf"]
                .as_array()
                .expect("a tagged union")
                .iter()
                .find(|variant| variant["properties"]["type"]["const"] == kind)
                .unwrap_or_else(|| panic!("{name} has no `{kind}` variant"));
            let mut expected = parser.clone();
            // serde names the keys beside the tag it has already consumed.
            expected.insert("type".to_owned());
            expected.extend(keys(extra));
            assert_eq!(schema_keys(variant), expected, "{name} {kind}");
        }
    }

    // Compact task tables are copies of a listed table plus the metadata keys.
    let derived_tables = [
        "ManifestBundleBase",
        "ManifestCatalogSourceConfig",
        "ManifestInlineTaskDefinitionShorthand",
        "ManifestManagedRunStepTableShorthand",
    ];
    for (name, definition) in schema["$defs"].as_object().expect("definitions") {
        if definition["additionalProperties"] == Value::Bool(false) {
            assert!(
                parsed.contains_key(name.as_str()) || derived_tables.contains(&name.as_str()),
                "add `{name}` to the parser parity table"
            );
        }
    }
}
