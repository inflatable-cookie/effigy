//! Sections for features v0.15 removed, refused instead of ignored.
//!
//! A manifest that still carries one is an error that names the section and
//! says to delete it; the replacement, where one exists, rides along so an
//! operator reading the error knows what to do. Nothing is dropped silently:
//! the removed feature's own command refuses with the same replacement.

use toml::Value;

/// One removed section: where it sat in the manifest and what replaces it.
struct RemovedSection {
    path: &'static [&'static str],
    replacement: &'static str,
}

const REMOVED_SECTIONS: &[RemovedSection] = &[
    RemovedSection {
        path: &["scan", "attention_markers"],
        replacement: "search markers with `rg -n 'TODO|FIXME' <path>` instead",
    },
    RemovedSection {
        path: &["scan", "comment_ratio"],
        replacement: "the scanner was removed and has no replacement",
    },
    RemovedSection {
        path: &["scan", "generated_assets"],
        replacement: "keep bulky generated output out of versioned paths with `.gitignore`",
    },
    RemovedSection {
        path: &["scan", "generated_in_src"],
        replacement: "keep generated output outside source trees",
    },
    RemovedSection {
        path: &["scan", "stale_suppressions"],
        replacement: "let each tool report its own unused suppressions",
    },
    RemovedSection {
        path: &["scan", "boundary_violations"],
        replacement: "the graph-backed boundary layers are gone and have no replacement",
    },
    RemovedSection {
        path: &["scan", "dead_code"],
        replacement: "the graph-backed scanner is gone and has no replacement",
    },
    RemovedSection {
        path: &["scan", "validation_gaps"],
        replacement: "use `effigy test --plan` to choose tests for changed files",
    },
    RemovedSection {
        path: &["catalog", "graph"],
        replacement: "the code graph is gone and has no replacement: use `rg` for code navigation and `effigy test --plan` to choose tests",
    },
    RemovedSection {
        path: &["demos"],
        replacement: effigy_core::retirement_text::DEMO_TO_TASK_RECIPE,
    },
    RemovedSection {
        path: &["distribution"],
        replacement: "the distribution commands were removed in v0.15: declare the release in `[release]` (identities, gates, artifacts and targets, contract 054), and keep project-specific release checks as `[tasks]` wired as gates or `verify`",
    },
    RemovedSection {
        path: &["shell"],
        replacement: "managed shell tabs always run `exec ${SHELL:-/bin/zsh} -i` and there is no manifest override",
    },
];

/// Refuse the first removed section `root` still declares. The value is the
/// composed manifest, so a section coming from a bundle or an include is
/// refused the same way.
pub(crate) fn reject(root: &Value) -> Result<(), String> {
    for section in REMOVED_SECTIONS {
        let declared = section
            .path
            .iter()
            .try_fold(root, |value, key| value.get(*key))
            .is_some();
        if declared {
            let name = section.path.join(".");
            return Err(crate::retired_notice::format_error_detail(
                &format!("`[{name}]` was removed and is no longer read"),
                Some(section.replacement),
                Some(&format!("Delete the `[{name}]` section.")),
                &[],
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::TaskManifest;

    fn refusal(text: &str) -> String {
        toml::from_str::<TaskManifest>(&format!("{text}\n\n[tasks.build]\nrun = \"true\"\n"))
            .expect_err("a removed section is refused")
            .to_string()
    }

    #[test]
    fn every_removed_section_is_refused_by_name_with_its_replacement() {
        for (section, table, expected) in [
            (
                "scan.attention_markers",
                "[scan.attention_markers]\nwarn = 1",
                "rg -n 'TODO|FIXME'",
            ),
            (
                "scan.comment_ratio",
                "[scan.comment_ratio]\nwarn = 1",
                "no replacement",
            ),
            (
                "scan.generated_assets",
                "[scan.generated_assets]\nwarn = 1",
                ".gitignore",
            ),
            (
                "scan.generated_in_src",
                "[scan.generated_in_src]\nwarn = 1",
                "outside source trees",
            ),
            (
                "scan.stale_suppressions",
                "[scan.stale_suppressions]\nwarn = 1",
                "unused suppressions",
            ),
            (
                "scan.boundary_violations",
                "[scan.boundary_violations]\nwarn = 1",
                "boundary layers are gone",
            ),
            (
                "scan.dead_code",
                "[scan.dead_code]\nwarn = 1",
                "graph-backed scanner is gone",
            ),
            (
                "scan.validation_gaps",
                "[scan.validation_gaps]\nwarn = 1",
                "effigy test --plan",
            ),
            (
                "catalog.graph",
                "[catalog]\nalias = \"bovine\"\n\n[catalog.graph]\nsegmented = true",
                "`rg` for code navigation",
            ),
            (
                "demos",
                "[demos.checkout]\ntitle = \"Checkout\"\nrun = \"bun run demo\"",
                "`[tasks.\"demo:<name>\"]`",
            ),
            (
                "distribution",
                "[distribution.package]\nname = \"my-tool\"",
                "contract 054",
            ),
            (
                "shell",
                "[shell]\nrun = \"exec zsh -i\"",
                "no manifest override",
            ),
        ] {
            let error = refusal(table);
            assert!(
                error.contains(&format!("`[{section}]` was removed and is no longer read")),
                "{section}: {error}"
            );
            assert!(error.contains(expected), "{section}: {error}");
            assert!(
                error.contains(&format!("Next: Delete the `[{section}]` section.")),
                "{section}: {error}"
            );
        }
    }

    #[test]
    fn the_scanner_tables_that_remain_and_a_plain_manifest_load() {
        toml::from_str::<TaskManifest>(
            "[scan.god_files]\nwarn = 500\n\n[tasks.build]\nrun = \"true\"\n",
        )
        .expect("god_files stays");
        toml::from_str::<TaskManifest>("[tasks.build]\nrun = \"true\"\n").expect("plain manifest");
    }
}
