//! Sections for features v0.15 removed, ignored instead of refused.
//!
//! A v0.14.1 project must keep loading after an update (contract 052 §11,
//! `docs/knowledge/vision.md`). When a section configures a feature v0.15
//! removed and ignoring it changes nothing else, Effigy drops the section and
//! records it in the manifest's one deprecation notice
//! ([`crate::retired_config`]) instead of failing the parse (effigy#274).
//!
//! `[drafts]` is the exception and stays a manifest error: dropping it would
//! silently drop task definitions. The removed feature's own command still
//! refuses with its replacement, which these statements repeat so an operator
//! reading the notice knows what to do.

use toml::Value;

use crate::retired_config::RetiredConfigDeclaration;

/// Scanner tables whose scanners v0.15 removed with the code graph. The five
/// Q-009 cuts come first, then the graph-backed three (including boundary
/// layers). `god_files` and `duplicate_blocks` remain.
pub(crate) const RETIRED_SCAN_SECTIONS: &[(&str, &str)] = &[
    (
        "attention_markers",
        "`[scan.attention_markers]` is ignored; search markers with `rg -n 'TODO|FIXME' <path>` instead",
    ),
    (
        "comment_ratio",
        "`[scan.comment_ratio]` is ignored; the scanner was removed and has no replacement",
    ),
    (
        "generated_assets",
        "`[scan.generated_assets]` is ignored; keep bulky generated output out of versioned paths with `.gitignore`",
    ),
    (
        "generated_in_src",
        "`[scan.generated_in_src]` is ignored; keep generated output outside source trees",
    ),
    (
        "stale_suppressions",
        "`[scan.stale_suppressions]` is ignored; let each tool report its own unused suppressions",
    ),
    (
        "boundary_violations",
        "`[scan.boundary_violations]` is ignored; the graph-backed boundary layers are gone and have no replacement",
    ),
    (
        "dead_code",
        "`[scan.dead_code]` is ignored; the graph-backed scanner is gone and has no replacement",
    ),
    (
        "validation_gaps",
        "`[scan.validation_gaps]` is ignored; use `effigy test --plan` to choose tests for changed files",
    ),
];

/// The code-graph table v0.15 removed from `[catalog]`.
pub(crate) const RETIRED_CATALOG_KEY: &str = "graph";

/// The cross-repository sharing table under `[docs_policy]` that v0.16
/// removed. Only the removed `docs context` retrieval read it.
pub(crate) const RETIRED_DOCS_POLICY_KEY: &str = "sources";

/// Drop the retired sections `root` still declares and record one statement
/// per section. The value is the composed manifest, so a section coming from a
/// bundle or an include is ignored the same way.
pub(crate) fn strip(root: &mut Value) -> RetiredConfigDeclaration {
    let mut declaration = RetiredConfigDeclaration::default();
    let Some(root) = root.as_table_mut() else {
        return declaration;
    };

    if let Some(Value::Table(catalog)) = root.get_mut("catalog") {
        if catalog.remove(RETIRED_CATALOG_KEY).is_some() {
            declaration.record(
                "`[catalog.graph]` is ignored; the code graph is gone and has no replacement: use `rg` for code navigation and `effigy test --plan` to choose tests",
            );
        }
    }

    match root.remove("scan") {
        Some(Value::Table(mut scan)) => {
            for (key, statement) in RETIRED_SCAN_SECTIONS {
                if scan.remove(*key).is_some() {
                    declaration.record(*statement);
                }
            }
            if !scan.is_empty() {
                root.insert("scan".to_owned(), Value::Table(scan));
            }
        }
        Some(other) => {
            // Not a table: leave the type error to the deserializer.
            root.insert("scan".to_owned(), other);
        }
        None => {}
    }

    if let Some(Value::Table(docs_policy)) = root.get_mut("docs_policy") {
        if docs_policy.remove(RETIRED_DOCS_POLICY_KEY).is_some() {
            declaration.record(
                "`[docs_policy.sources]` is ignored; the cross-repository docs profile was removed in v0.16 and nothing reads it: delete the table",
            );
        }
    }

    if root.remove("demos").is_some() {
        declaration.record(format!(
            "`[demos]` is ignored; {}",
            effigy_core::retirement_text::DEMO_TO_TASK_RECIPE
        ));
    }

    if root.remove("distribution").is_some() {
        declaration.record(
            "`[distribution]` is ignored; the distribution commands were removed in v0.15: declare the release in `[release]` (identities, gates, artifacts and targets, contract 054), and keep project-specific release checks as `[tasks]` wired as gates or `verify`",
        );
    }

    if root.remove("shell").is_some() {
        declaration.record(
            "`[shell]` is ignored; managed shell tabs always run `exec ${SHELL:-/bin/zsh} -i` and there is no manifest override",
        );
    }

    declaration
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::TaskManifest;

    fn parse(text: &str) -> TaskManifest {
        toml::from_str(text).expect("a retired v0.15 section keeps loading")
    }

    fn notice(manifest: &TaskManifest) -> String {
        manifest
            .retired_config
            .notice(Path::new("effigy.toml"))
            .expect("one deprecation notice")
    }

    #[test]
    fn every_retired_scanner_table_loads_and_is_named_once() {
        for (key, expected) in [
            ("attention_markers", "rg -n 'TODO|FIXME'"),
            ("comment_ratio", "no replacement"),
            ("generated_assets", ".gitignore"),
            ("generated_in_src", "generated output outside source trees"),
            ("stale_suppressions", "unused suppressions"),
            ("boundary_violations", "boundary layers are gone"),
            ("dead_code", "graph-backed scanner is gone"),
            ("validation_gaps", "effigy test --plan"),
        ] {
            let manifest = parse(&format!(
                "[scan.{key}]\nwarn = 1\n\n[tasks.build]\nrun = \"true\"\n"
            ));
            assert!(manifest.tasks.contains_key("build"), "{key}");
            assert!(manifest.scan.is_none(), "{key}: the table is dropped");
            let notice = notice(&manifest);
            assert!(
                notice.contains(&format!("`[scan.{key}]` is ignored")),
                "{key}: {notice}"
            );
            assert!(notice.contains(expected), "{key}: {notice}");
            assert_eq!(notice.matches(" is ignored").count(), 1, "{key}: {notice}");
        }
    }

    #[test]
    fn retired_non_scan_sections_keep_loading_with_their_specific_migration_notices() {
        let cases = [
            (
                "catalog graph",
                "[catalog]\nalias = \"bovine\"\n\n[catalog.graph]\nsegmented = true",
                &["`[catalog.graph]` is ignored", "`rg` for code navigation"][..],
                Some("bovine"),
            ),
            (
                "demos",
                "[demos.checkout]\ntitle = \"Checkout\"\nsummary = \"Pay for a cart\"\nrun = \"bun run demo\"",
                &[
                    "`[demos]` is ignored",
                    "`[tasks.\"demo:<name>\"]`",
                    "`[demos.checkout]`",
                    "`[tasks.\"demo:checkout\"]`",
                    "group = \"Demos\"",
                ][..],
                None,
            ),
            (
                "distribution",
                "[distribution.package]\nname = \"my-tool\"\n\n[distribution.preflight]\ndocs-task = \"qa:docs\"",
                &["`[distribution]` is ignored", "`[release]`", "contract 054"][..],
                None,
            ),
            (
                "docs_policy sources",
                "[docs_policy.indexes.topic]\nfile = \"docs/README.md\"\ndir = \"docs\"\n\n[docs_policy.sources]\nshare = true\nfront_doors = [\"README.md\"]",
                &["`[docs_policy.sources]` is ignored", "v0.16", "delete the table"][..],
                None,
            ),
            (
                "shell",
                "[shell]\nrun = \"exec zsh -i\"",
                &["`[shell]` is ignored", "${SHELL:-/bin/zsh}", "no manifest override"][..],
                None,
            ),
        ];

        for (name, retired, expected, catalog_alias) in cases {
            let manifest = parse(&format!("{retired}\n\n[tasks.build]\nrun = \"true\"\n"));
            assert!(manifest.tasks.contains_key("build"), "{name}: task lost");
            if let Some(alias) = catalog_alias {
                assert_eq!(
                    manifest
                        .catalog
                        .as_ref()
                        .and_then(|catalog| catalog.alias.as_deref()),
                    Some(alias),
                    "{name}: surviving catalog value"
                );
            }
            let notice = notice(&manifest);
            for fragment in expected {
                assert!(
                    notice.contains(fragment),
                    "{name}: missing {fragment}: {notice}"
                );
            }
            assert_eq!(notice.matches(" is ignored").count(), 1, "{name}: {notice}");
            if name == "demos" {
                assert!(!notice.contains("external tool"), "{notice}");
            }
        }
    }

    #[test]
    fn a_plain_manifest_records_nothing() {
        let manifest = parse("[tasks.build]\nrun = \"true\"\n");
        assert!(manifest.retired_config.is_empty());
        assert!(manifest
            .retired_config
            .notice(Path::new("effigy.toml"))
            .is_none());
    }
}
