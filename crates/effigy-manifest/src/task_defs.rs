use std::collections::BTreeMap;

use super::{ManifestTask, ManifestTaskLikeDefinition};

/// Keys every table form of a `[tasks.<name>]` definition may carry beside the
/// shorthand itself. [`deserialize_tasks`] lifts them out before it decides
/// which form it is reading.
const TASK_METADATA_KEYS: [&str; 5] = ["visibility", "group", "description", "durable", "platform"];

/// Schema-only view of one `[tasks.<name>]` value as [`deserialize_tasks`]
/// reads it: any [`ManifestTaskLikeDefinition`] form, with the metadata keys
/// allowed on every table form.
pub(crate) struct TaskDefinitionSchema;

impl schemars::JsonSchema for TaskDefinitionSchema {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ManifestTaskDefinition".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let mut schema = ManifestTaskLikeDefinition::json_schema(generator);
        // Metadata schemas are the full task table's own, so their types and
        // descriptions have one source.
        let task = ManifestTask::json_schema(generator);
        let metadata = TASK_METADATA_KEYS.map(|key| {
            let property = task
                .as_value()
                .pointer(&format!("/properties/{key}"))
                .unwrap_or_else(|| panic!("task metadata key `{key}` is a ManifestTask field"));
            (key, property.clone())
        });
        crate::schema::add_properties_to_closed_variants(&mut schema, generator, &metadata);
        schema
    }
}

pub fn deserialize_tasks<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, ManifestTask>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let definitions =
        <BTreeMap<String, toml::Value> as serde::Deserialize>::deserialize(deserializer)?;
    definitions
        .into_iter()
        .map(|(name, mut value)| {
            // Discovery metadata belongs to every task shorthand, including a
            // run-step table with timeout/retry fields.
            let [visibility, group, description, durable, platform] = TASK_METADATA_KEYS
                .map(|key| value.as_table_mut().and_then(|table| table.remove(key)));
            let definition: ManifestTaskLikeDefinition =
                value.try_into().map_err(serde::de::Error::custom)?;
            let mut task = definition.into_manifest_task();
            task.platform = platform
                .map(toml::Value::try_into)
                .transpose()
                .map_err(serde::de::Error::custom)?;
            task.platform = task
                .platform
                .take()
                .map(|value| {
                    crate::ManifestTaskPlatform::parse(&value)
                        .map(|platform| platform.to_string())
                        .map_err(serde::de::Error::custom)
                })
                .transpose()?;
            task.durable = durable
                .map(toml::Value::try_into)
                .transpose()
                .map_err(|error| {
                    serde::de::Error::custom(format!(
                        "task `{name}` durable must be a boolean: {error}"
                    ))
                })?
                .unwrap_or(false);
            task.visibility = visibility
                .map(toml::Value::try_into)
                .transpose()
                .map_err(serde::de::Error::custom)?;
            task.group = group
                .map(toml::Value::try_into)
                .transpose()
                .map_err(serde::de::Error::custom)?;
            task.description =
                description
                    .map(toml::Value::try_into)
                    .transpose()
                    .map_err(|error| {
                        serde::de::Error::custom(format!(
                            "task `{name}` description must be a string: {error}"
                        ))
                    })?;
            Ok((name, task))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::deserialize_tasks;
    use crate::{
        ManifestManagedRun, ManifestManagedRunStep, ManifestTaskRunIn, ManifestTaskSecretsMode,
    };

    #[derive(Debug, serde::Deserialize)]
    struct TasksEnvelope {
        #[serde(deserialize_with = "deserialize_tasks")]
        tasks: std::collections::BTreeMap<String, crate::ManifestTask>,
    }

    #[test]
    fn task_visibility_metadata_survives_full_and_compact_forms() {
        let parsed: TasksEnvelope = toml::from_str(
            r#"
[tasks]
full = { durable = true, run = "echo full", visibility = "internal", group = "Checks" }
compact = { durable = true, task = "full", visibility = "public", group = "Development" }
step = { durable = true, run = "echo step", timeout_ms = 500, visibility = "internal", group = "Checks" }
"#,
        )
        .expect("visibility keys");
        assert!(parsed.tasks.values().all(|task| task.durable));
        assert_eq!(
            parsed.tasks["full"].visibility,
            Some(crate::ManifestTaskVisibility::Internal)
        );
        assert_eq!(
            parsed.tasks["compact"].visibility,
            Some(crate::ManifestTaskVisibility::Public)
        );
        assert_eq!(
            parsed.tasks["compact"].group.as_deref(),
            Some("Development")
        );
        assert!(toml::from_str::<TasksEnvelope>(
            "[tasks.x]\nrun = 'echo x'\nvisibility = 'private'"
        )
        .is_err());
    }

    #[test]
    fn shorthand_task_definition_accepts_single_task_object_without_array_wrapper() {
        let parsed: TasksEnvelope = toml::from_str(
            r#"
[tasks]
sync = { task = "defer migrate/media https://www.example.test" }
"#,
        )
        .expect("parse shorthand task definition");

        let task = parsed.tasks.get("sync").expect("missing sync task");
        let Some(ManifestManagedRun::Sequence(steps)) = &task.run else {
            panic!("expected shorthand single task object to deserialize as one-step sequence");
        };
        assert!(matches!(
            steps.as_slice(),
            [ManifestManagedRunStep::Step(step)]
                if step.task.as_deref() == Some("defer migrate/media https://www.example.test")
        ));
    }

    #[test]
    fn shorthand_task_definition_accepts_task_level_run_in() {
        for definition in [
            r#"capture = { rhai = "scripts/capture.rhai", run_in = "host" }"#,
            r#"capture = { run = { rhai = "scripts/capture.rhai" }, run_in = "host" }"#,
            r#"capture = { run = [{ rhai = "scripts/capture.rhai" }], run_in = "host" }"#,
        ] {
            let parsed: TasksEnvelope =
                toml::from_str(&format!("[tasks]\n{definition}")).expect("parse Rhai task shape");
            let task = &parsed.tasks["capture"];
            assert_eq!(task.run_in, Some(ManifestTaskRunIn::Host), "{definition}");
            assert!(
                matches!(
                    &task.run,
                    Some(ManifestManagedRun::Sequence(steps))
                        if matches!(steps.as_slice(), [ManifestManagedRunStep::Step(step)]
                            if step.rhai.as_deref() == Some("scripts/capture.rhai"))
                ),
                "{definition}"
            );
        }
    }

    #[test]
    fn task_table_run_accepts_single_task_object_without_array_wrapper() {
        let parsed: TasksEnvelope = toml::from_str(
            r#"
[tasks.release]
run = { task = "defer release" }
"#,
        )
        .expect("parse task table definition");

        let task = parsed.tasks.get("release").expect("missing release task");
        let Some(ManifestManagedRun::Sequence(steps)) = &task.run else {
            panic!("expected task-table single task object to deserialize as one-step sequence");
        };
        assert!(matches!(
            steps.as_slice(),
            [ManifestManagedRunStep::Step(step)] if step.task.as_deref() == Some("defer release")
        ));
    }

    #[test]
    fn task_table_accepts_secrets_required_mode() {
        let parsed: TasksEnvelope = toml::from_str(
            r#"
[tasks.dev]
mode = "tui"
container_lifecycle = true
secrets = "required"
concurrent = [
  { role = "lifecycle" },
]
"#,
        )
        .expect("parse task table definition");

        let task = parsed.tasks.get("dev").expect("missing dev task");
        assert_eq!(task.secrets, Some(ManifestTaskSecretsMode::Required));
    }

    #[test]
    fn task_table_accepts_the_declared_heavy_admission_class() {
        let parsed: TasksEnvelope = toml::from_str(
            r#"
[tasks.qa]
admission = "heavy"
run = "cargo test"
"#,
        )
        .expect("parse heavy task");

        let task = parsed.tasks.get("qa").expect("qa task");
        assert_eq!(task.admission, Some(crate::ManifestTaskAdmission::Heavy));
    }

    #[test]
    fn task_table_rejects_unknown_admission_classes() {
        let error = toml::from_str::<crate::ManifestTask>("admission = \"urgent\"")
            .expect_err("unknown admission class must fail closed");

        assert!(error.to_string().contains("urgent"));
    }

    #[test]
    fn task_description_survives_every_task_definition_shape() {
        let parsed: TasksEnvelope = toml::from_str(
            r#"
[tasks]
full = { run = "echo full", description = "Full table" }
compact-task = { task = "full", description = "Compact task reference" }
compact-rhai = { rhai = "scripts/capture.rhai", description = "Compact Rhai step" }
step = { durable = true, run = "echo step", timeout_ms = 500, description = "Run-step table" }
sequence = { run = ["echo one", "echo two"], description = "Step list" }
shorthand = "echo shorthand"
"#,
        )
        .expect("task descriptions");

        for (name, description) in [
            ("full", "Full table"),
            ("compact-task", "Compact task reference"),
            ("compact-rhai", "Compact Rhai step"),
            ("step", "Run-step table"),
            ("sequence", "Step list"),
        ] {
            assert_eq!(
                parsed.tasks[name].description.as_deref(),
                Some(description),
                "{name} kept its description"
            );
        }
        assert_eq!(parsed.tasks["shorthand"].description, None);
    }

    #[test]
    fn a_non_string_task_description_is_refused() {
        let error =
            toml::from_str::<TasksEnvelope>("[tasks.demo]\nrun = 'echo demo'\ndescription = 5")
                .expect_err("a non-string description must be refused");

        assert!(
            error
                .to_string()
                .contains("task `demo` description must be a string"),
            "{error}"
        );
    }

    #[test]
    fn repository_task_config_parses_heavy_task_tables() {
        let parsed: TasksEnvelope = toml::from_str(include_str!("../../../config/tasks.toml"))
            .expect("parse repository tasks config");

        for name in ["qa:ci:fast", "qa:ci:local"] {
            assert_eq!(
                parsed.tasks.get(name).and_then(|task| task.admission),
                Some(crate::ManifestTaskAdmission::Heavy),
                "{name} should be declared heavy"
            );
        }
    }
}
