//! Forward-compatible fields on task and suite tables.

use toml::Value;

const DEFAULT_FIELDS: &[&str] = &["run_in", "platform"];
const TASK_FIELDS: &[&str] = &[
    "visibility",
    "group",
    "description",
    "run",
    "run_in",
    "platform",
    "admission",
    "durable",
    "system",
    "workspace",
    "stay_in_shell",
    "lock",
    "env",
    "env_file",
    "mode",
    "fail_on_non_zero",
    "container_lifecycle",
    "secrets",
    "gateway",
    "health_wait",
    "health_wait_timeout_secs",
    "ready_message",
    "concurrent",
    "profiles",
    "scratch",
];
// Task tables also support inline task and run-step shorthand.
const TASK_SHORTHAND_FIELDS: &[&str] = &["task", "rhai", "id", "timeout_ms"];
const SUITE_FIELDS: &[&str] = &[
    "run",
    "default",
    "platform",
    "env",
    "env_file",
    "setup",
    "teardown",
    "teardown_policy",
];

/// A field ignored while loading a forward-compatible manifest table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownManifestField {
    /// Table containing the field.
    pub section: String,
    /// Unrecognized key.
    pub field: String,
}

fn strip_table(
    value: &mut Value,
    section: String,
    known: &[&str],
    extra: &[&str],
    out: &mut Vec<UnknownManifestField>,
) {
    if let Some(table) = value.as_table_mut() {
        table.retain(|field, _| {
            if known.contains(&field) || extra.contains(&field) {
                true
            } else {
                out.push(UnknownManifestField {
                    section: section.clone(),
                    field: field.to_owned(),
                });
                false
            }
        });
    }
}

pub(crate) fn strip(value: &mut Value) -> Vec<UnknownManifestField> {
    let mut out = Vec::new();
    if let Some(defaults) = value.get_mut("task_defaults") {
        strip_table(
            defaults,
            "task_defaults".into(),
            DEFAULT_FIELDS,
            &[],
            &mut out,
        );
    }
    if let Some(tasks) = value.get_mut("tasks").and_then(Value::as_table_mut) {
        for (name, task) in tasks {
            strip_table(
                task,
                format!("tasks.{name}"),
                TASK_FIELDS,
                TASK_SHORTHAND_FIELDS,
                &mut out,
            );
        }
    }
    if let Some(suites) = value
        .get_mut("test")
        .and_then(|test| test.get_mut("suites"))
        .and_then(Value::as_table_mut)
    {
        for (name, suite) in suites {
            strip_table(
                suite,
                format!("test.suites.{name}"),
                SUITE_FIELDS,
                &[],
                &mut out,
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config_sections::ManifestTaskDefaultsConfig, test_config::ManifestTestSuiteTable,
        ManifestTask,
    };
    use std::collections::BTreeSet;

    fn check_schema<T: schemars::JsonSchema>(fields: &[&str]) {
        let schema = schemars::schema_for!(T);
        let properties = schema.as_value()["properties"]
            .as_object()
            .expect("object properties");
        let actual: BTreeSet<_> = properties.keys().map(String::as_str).collect();
        let expected: BTreeSet<_> = fields.iter().copied().collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn known_fields_match_schemas() {
        check_schema::<ManifestTaskDefaultsConfig>(DEFAULT_FIELDS);
        check_schema::<ManifestTask>(TASK_FIELDS);
        check_schema::<ManifestTestSuiteTable>(SUITE_FIELDS);
    }

    #[test]
    fn unknown_fields_are_recorded_and_other_sections_remain_strict() {
        let input = "[task_defaults]\nfuture = true\n[tasks.build]\nrun = 'true'\nplatfrom = 'x'\n[test.suites.unit]\nrun = 'true'\nfuture = 1\n";
        let manifest: crate::TaskManifest = toml::from_str(input).expect("load compatible fields");
        assert_eq!(manifest.unknown_task_fields.len(), 3);
        assert!(manifest
            .unknown_task_fields
            .iter()
            .any(|f| f.section == "tasks.build" && f.field == "platfrom"));
        assert!(toml::from_str::<crate::TaskManifest>("[bootstrap]\nunknown = true\n").is_err());
        assert!(toml::from_str::<crate::TaskManifest>(
            "[tasks.build]\nrun = [{ draft = 'old' }]\nfuture = true\n"
        )
        .is_err());
    }
    #[test]
    fn retired_task_fields_are_refused_by_name() {
        for (field, value) in [
            ("depends_on", "['other']"),
            ("retry", "2"),
            ("retry_delay_ms", "100"),
            ("fail_fast", "true"),
            ("draft", "'old'"),
            ("cache", "{ enabled = true }"),
        ] {
            let input = format!("[tasks.build]\nrun = 'true'\n{field} = {value}\n");
            let error = toml::from_str::<crate::TaskManifest>(&input)
                .expect_err("retired task field must be refused");
            assert!(error.to_string().contains(field), "{field}: {error}");
        }
    }
}
