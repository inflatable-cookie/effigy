//! Retired task-manifest keys.
//!
//! A v0.14.1 project keeps loading after an update (contract 052 §11):
//! [`crate::retired_sections`] ignores sections that configured a feature
//! v0.15 removed when ignoring them changes nothing else, and records one
//! deprecation notice per manifest ([`crate::retired_config`]).
//!
//! Everything else that v0.15 accepted for one release is refused here with
//! the replacement an operator can act on: retired `[bootstrap]` spellings
//! ([`crate::retired_bootstrap`]), the `[manifest].include` flags, the public
//! kebab-case aliases, `[drafts]`/`draft` step references (contract 043).
//! Ignoring any of them would silently change what a manifest means.
use serde::Deserialize;
use toml::Value;

use crate::TaskManifest;

impl<'de> Deserialize<'de> for TaskManifest {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let input = crate::ingress::ManifestInput::new(Value::deserialize(deserializer)?, None);
        input.into_manifest().map_err(serde::de::Error::custom)
    }
}

impl crate::ingress::ManifestInput {
    pub(crate) fn into_manifest(mut self) -> Result<TaskManifest, toml::de::Error> {
        self.retired_config
            .merge(crate::retired_sections::strip(&mut self.value));
        reject_retired_keys(&self.value).map_err(serde::de::Error::custom)?;
        crate::retired_host_order::reject(&self.value, &self.source_map)
            .map_err(serde::de::Error::custom)?;
        let unknown_fields = crate::unknown_fields::strip(&mut self.value);
        let mut manifest = TaskManifest::deserialize(self.value)?;
        manifest.unknown_task_fields = unknown_fields;
        manifest.retired_config = self.retired_config;
        Ok(manifest)
    }
}

fn reject_legacy_key(section: &str, legacy: &str, canonical: &str) -> Result<(), String> {
    Err(crate::retired_notice::format_error_detail(
        &format!("`[{section}].{legacy}` is no longer supported"),
        None,
        Some(&format!("Write `{canonical}` instead.")),
        &[],
    ))
}

fn reject_retired_keys(value: &Value) -> Result<(), String> {
    crate::retired_bootstrap::reject(value)?;
    let Some(root) = value.as_table() else {
        return Ok(());
    };
    if let Some(containers) = root.get("containers").and_then(Value::as_table) {
        for (name, container) in containers {
            if container.get("compose_file").is_some() {
                return Err(crate::retired_notice::format_error_detail(
                    &format!("`[containers.{name}].compose_file` is no longer supported"),
                    Some(
                        "Effigy no longer converts a Compose file into catalog services. v0.21.0 is the last version that can: `effigy container migrate` there writes the project catalog fragments and replaces the key.",
                    ),
                    Some(&format!(
                        "Run `effigy container migrate {name}` with v0.21.0, or declare the services under `[containers.{name}.services]` with project catalog fragments."
                    )),
                    &[],
                ));
            }
            if container.get("workspace_source").is_some() {
                return Err(format!(
                    "`[containers.{name}].workspace_source` was removed. Delete `workspace_source`. Effigy always uses the checkout."
                ));
            }
            if container
                .get("data")
                .and_then(|data| data.get("pull_production"))
                .is_some()
            {
                return Err(format!(
                    "`[containers.{name}.data].pull_production` was removed. Use an ordinary task."
                ));
            }
        }
    }
    if let Some(systems) = root.get("systems").and_then(Value::as_table) {
        for (name, system) in systems {
            reject_inline_container(system, &format!("systems.{name}"))?;
            if let Some(workspaces) = system.get("workspaces").and_then(Value::as_table) {
                for (workspace, config) in workspaces {
                    reject_inline_container(
                        config,
                        &format!("systems.{name}.workspaces.{workspace}"),
                    )?;
                }
            }
        }
    }
    if let Some(contracts) = root.get("contracts").and_then(Value::as_table) {
        for (legacy, canonical) in [
            ("schema-index", "schema_index"),
            ("selection-contract", "selection_contract"),
        ] {
            if contracts.contains_key(legacy) {
                return reject_legacy_key("contracts", legacy, canonical);
            }
        }
    }
    if let Some(package_manager) = root.get("package_manager").and_then(Value::as_table) {
        for legacy in ["js_ts", "typescript"] {
            if package_manager.contains_key(legacy) {
                return reject_legacy_key("package_manager", legacy, "js");
            }
        }
    }
    if let Some(scan) = root.get("scan").and_then(Value::as_table) {
        for section in ["god_files", "duplicate_blocks"] {
            if scan
                .get(section)
                .and_then(Value::as_table)
                .is_some_and(|table| table.contains_key("threshold"))
            {
                return reject_legacy_key(&format!("scan.{section}"), "threshold", "warn");
            }
        }
    }
    if let Some(docs_policy) = root.get("docs_policy").and_then(Value::as_table) {
        if docs_policy.contains_key("next-actions") {
            return reject_legacy_key("docs_policy", "next-actions", "next_actions");
        }
        if let Some(next_actions) = docs_policy.get("next_actions").and_then(Value::as_table) {
            for entry in next_actions.values() {
                if entry
                    .as_table()
                    .is_some_and(|table| table.contains_key("allowlist-file"))
                {
                    return reject_legacy_key(
                        "docs_policy.next_actions.<name>",
                        "allowlist-file",
                        "allowlist_file",
                    );
                }
            }
        }
    }
    if let Some(sources) = root.get("sources").and_then(Value::as_table) {
        for source in sources.values() {
            if source
                .as_table()
                .is_some_and(|table| table.contains_key("rev-file"))
            {
                return reject_legacy_key("sources.<name>", "rev-file", "rev_file");
            }
        }
    }
    if root.contains_key("drafts") {
        return Err(crate::retired_notice::format_error_detail(
            "`[drafts]` was removed in v0.15",
            None,
            Some(
                "Move each definition to `[tasks.<name>]` with `visibility = \"internal\"`, remove `created`/`expires`/`purpose`, and use ordinary `task` step references (see CHANGELOG.md).",
            ),
            &[],
        ));
    }
    if root.contains_key("state") {
        return Err(crate::retired_notice::format_error_detail(
            "`[state.*]` layered state stacks are no longer supported",
            Some("The workflow moved to repository tasks."),
            Some(
                "Seed and dump with `container data seed|dump`, stage plain artifacts with `effigy state artifact`, and keep app-specific migrations and overlays as `[tasks]` (see docs/knowledge/deployment-data-workflows.md).",
            ),
            &[],
        ));
    }
    if let Some(tasks) = root.get("tasks").and_then(Value::as_table) {
        for (name, task) in tasks {
            if let Some(table) = task.as_table() {
                if table.contains_key("cache") {
                    return Err(format!("`tasks.{name}.cache` is not supported: Effigy has no task result cache. Delete `cache` from the task"));
                }
                for key in ["depends_on", "retry", "retry_delay_ms", "fail_fast"] {
                    if table.contains_key(key) {
                        return Err(format!("`tasks.{name}.{key}` was removed in v0.15: sequences run in declaration order and stop on the first failed step. Delete `{key}`; use separate tasks or the tool's own retry policy when needed"));
                    }
                }
            }
            reject_draft_in_task(task)?;
        }
    }
    Ok(())
}

fn reject_inline_container(config: &Value, section: &str) -> Result<(), String> {
    if config.get("container").is_some_and(Value::is_table) {
        return Err(format!(
            "Inline workspace container in `[{section}]` was removed. Define a named container in `[containers]` and refer to it with `container = \"name\"`."
        ));
    }
    Ok(())
}

/// A `draft = "<task>"` step reference resolved through the removed draft
/// namespace. Only `task` remains.
fn reject_draft_in_step(step: &Value) -> Result<(), String> {
    if step
        .as_table()
        .is_some_and(|table| table.contains_key("draft"))
    {
        return Err(crate::retired_notice::format_error_detail(
            "`draft` step reference was removed in v0.15",
            None,
            Some(
                "Use `task = \"<name>\"` and declare the task under `[tasks]` with `visibility = \"internal\"` when it is not public (see CHANGELOG.md).",
            ),
            &[],
        ));
    }
    Ok(())
}

fn reject_draft_in_task(value: &Value) -> Result<(), String> {
    match value {
        Value::Array(steps) => {
            for step in steps {
                reject_draft_in_step(step)?;
            }
        }
        Value::Table(body) => {
            reject_draft_in_step(value)?;
            if let Some(run) = body.get("run") {
                match run {
                    Value::Array(steps) => {
                        for step in steps {
                            reject_draft_in_step(step)?;
                        }
                    }
                    Value::Table(_) => reject_draft_in_step(run)?,
                    _ => {}
                }
            }
            if let Some(concurrent) = body.get("concurrent").and_then(Value::as_array) {
                for entry in concurrent {
                    if let Some(setup) = entry.get("setup").and_then(Value::as_array) {
                        for step in setup {
                            reject_draft_in_step(step)?;
                        }
                    }
                }
            }
            if let Some(profiles) = body.get("profiles").and_then(Value::as_table) {
                for profile in profiles.values() {
                    reject_draft_in_task(profile)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::TaskManifest;

    #[test]
    fn compose_file_is_refused_with_the_last_version_that_converts_it() {
        for manifest in [
            "[containers.web]\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\n",
            "[containers]\nweb = { compose_file = \"compose.yml\" }\n",
        ] {
            let error = toml::from_str::<TaskManifest>(manifest)
                .expect_err("retired compose_file")
                .to_string();
            assert!(
                error.contains("`[containers.web].compose_file` is no longer supported"),
                "{manifest}: {error}"
            );
            assert!(error.contains("v0.21.0 is the last version"), "{error}");
            assert!(error.contains("effigy container migrate web"), "{error}");
        }
    }

    #[test]
    fn drafts_table_is_refused_with_the_task_namespace_replacement() {
        let error = toml::from_str::<TaskManifest>(
            "[tasks]\nproof = 'echo proof'\n[drafts.proof]\nrun = 'echo draft'",
        )
        .expect_err("retired table");
        let error = error.to_string();
        assert!(error.contains("`[drafts]` was removed in v0.15"), "{error}");
        assert!(error.contains("[tasks.<name>]"), "{error}");
        assert!(error.contains("visibility = \"internal\""), "{error}");
        assert!(error.contains("CHANGELOG.md"), "{error}");
        assert!(error.contains("Next:"), "{error}");
    }

    /// The retired layered state table names the owning note, the surviving
    /// data commands and the task replacement in one error.
    #[test]
    fn state_table_is_refused_with_the_deployment_data_note() {
        let error = toml::from_str::<TaskManifest>(
            "[tasks]\nseed = 'echo seed'\n\n[state.uat]\nschema = 'effigy.state-stack.v1'",
        )
        .expect_err("retired state table");
        let error = error.to_string();
        assert!(
            error.contains("`[state.*]` layered state stacks are no longer supported"),
            "{error}"
        );
        assert!(error.contains("Next:"), "{error}");
        assert!(error.contains("container data seed|dump"), "{error}");
        assert!(error.contains("effigy state artifact"), "{error}");
        assert!(
            error.contains("docs/knowledge/deployment-data-workflows.md"),
            "{error}"
        );
    }

    #[test]
    fn task_cache_is_refused_with_the_no_cache_replacement() {
        for manifest in [
            "[tasks.build]\nrun = 'echo build'\n[tasks.build.cache]\nenabled = true\n",
            "[tasks.build]\nrun = 'echo build'\ncache = { enabled = true }\n",
        ] {
            let error = toml::from_str::<TaskManifest>(manifest)
                .expect_err("retired task cache field")
                .to_string();
            assert!(error.contains("`tasks.build.cache`"), "{manifest}: {error}");
            assert!(
                error.contains("no task result cache"),
                "{manifest}: {error}"
            );
        }
    }

    /// Without these checks the unknown-field pass drops the key with a
    /// warning and the task runs differently.
    #[test]
    fn removed_task_sequencing_keys_are_refused() {
        for (key, value) in [
            ("depends_on", "['setup']"),
            ("retry", "2"),
            ("retry_delay_ms", "500"),
            ("fail_fast", "false"),
        ] {
            let manifest = format!("[tasks.build]\nrun = 'echo build'\n{key} = {value}\n");
            let error = toml::from_str::<TaskManifest>(&manifest)
                .expect_err("removed task key")
                .to_string();
            assert!(
                error.contains(&format!("`tasks.build.{key}` was removed in v0.15")),
                "{key}: {error}"
            );
        }
    }

    #[test]
    fn draft_step_reference_is_refused_with_the_task_key() {
        let error = toml::from_str::<TaskManifest>(
            "[tasks]\nentry = [{ draft = 'helper' }]\nhelper = 'echo helper'",
        )
        .expect_err("retired step reference");
        let error = error.to_string();
        assert!(
            error.contains("`draft` step reference was removed"),
            "{error}"
        );
        assert!(error.contains("task ="), "{error}");
        assert!(error.contains("CHANGELOG.md"), "{error}");
        assert!(error.contains("Next:"), "{error}");
    }

    #[test]
    fn a_manifest_with_ignored_sections_and_drafts_still_refuses_drafts() {
        let error = toml::from_str::<TaskManifest>(
            "[scan.attention_markers]\nwarn = 1\n\n[drafts.proof]\nrun = 'echo draft'",
        )
        .expect_err("drafts stay a manifest error");
        assert!(error.to_string().contains("`[drafts]`"), "{error}");
    }

    #[test]
    fn retired_package_manager_and_scan_aliases_refuse_with_canonical_keys() {
        for (manifest, legacy, canonical) in [
            ("[package_manager]\njs_ts = \"bun\"\n", "js_ts", "js"),
            (
                "[package_manager]\ntypescript = \"pnpm\"\n",
                "typescript",
                "js",
            ),
            ("[scan.god_files]\nthreshold = 500\n", "threshold", "warn"),
            (
                "[scan.duplicate_blocks]\nthreshold = 20\n",
                "threshold",
                "warn",
            ),
        ] {
            let error = toml::from_str::<TaskManifest>(manifest)
                .expect_err("retired alias must be refused")
                .to_string();
            assert!(error.contains(legacy), "{manifest}: {error}");
            assert!(
                error.contains(&format!("Write `{canonical}` instead.")),
                "{manifest}: {error}"
            );
        }
    }

    #[test]
    fn retired_docs_policy_kebab_keys_refuse_with_canonical_snake_case_keys() {
        for (manifest, legacy, canonical) in [
            (
                "[docs_policy.next-actions.topic]\nindex = \"docs/README.md\"\nheading = \"Next\"\nallowlist_file = \"docs/allow.txt\"\n",
                "next-actions",
                "next_actions",
            ),
            (
                "[docs_policy.next_actions.topic]\nindex = \"docs/README.md\"\nheading = \"Next\"\nallowlist-file = \"docs/allow.txt\"\n",
                "allowlist-file",
                "allowlist_file",
            ),
        ] {
            let error = toml::from_str::<TaskManifest>(manifest)
                .expect_err("retired docs_policy kebab key must be refused")
                .to_string();
            assert!(error.contains(legacy), "{manifest}: {error}");
            assert!(
                error.contains(&format!("Write `{canonical}` instead.")),
                "{manifest}: {error}"
            );
        }
    }

    #[test]
    fn canonical_snake_case_package_manager_scan_and_docs_policy_keys_parse() {
        let manifest: TaskManifest = toml::from_str(
            r#"
[package_manager]
js = "bun"

[scan.god_files]
warn = 500

[scan.duplicate_blocks]
warn = 20

[docs_policy.next_actions.topic]
index = "docs/README.md"
heading = "Next"
allowlist_file = "docs/allow.txt"
"#,
        )
        .expect("canonical snake_case keys parse");

        assert!(manifest.package_manager.is_some());
        let scan = manifest.scan.expect("scan");
        assert_eq!(scan.god_files.and_then(|c| c.warn), Some(500));
        assert_eq!(scan.duplicate_blocks.and_then(|c| c.warn), Some(20));
        let docs = manifest.docs_policy.expect("docs_policy");
        assert_eq!(docs.next_actions["topic"].allowlist_file, "docs/allow.txt");
    }
}
