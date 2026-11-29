use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestTask {
    #[serde(default)]
    pub visibility: Option<ManifestTaskVisibility>,
    #[serde(default)]
    pub group: Option<String>,
    /// One line of human context for a public selector, shown by
    /// `effigy tasks` and `effigy <task> --help`.
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub run: Option<ManifestManagedRun>,
    #[serde(default)]
    pub run_in: Option<ManifestTaskRunIn>,
    #[serde(default)]
    pub admission: Option<ManifestTaskAdmission>,
    /// Declare opaque script/adapter descendants which need retained Effigy
    /// authority. The whole declared tree is admitted durably before go.
    #[serde(default)]
    pub durable: bool,
    #[serde(default)]
    pub system: Option<String>,
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub stay_in_shell: Option<bool>,
    #[serde(default)]
    pub lock: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_file: Option<ManifestEnvFileDirective>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub fail_on_non_zero: Option<bool>,
    #[serde(default)]
    pub container_lifecycle: Option<bool>,
    #[serde(default)]
    pub secrets: Option<ManifestTaskSecretsMode>,
    #[serde(default)]
    pub gateway: Option<bool>,
    #[serde(default)]
    pub health_wait: Option<bool>,
    #[serde(default)]
    pub health_wait_timeout_secs: Option<u64>,
    #[serde(default)]
    pub ready_message: Option<String>,
    #[serde(default)]
    pub concurrent: Vec<ManifestManagedConcurrentEntry>,
    /// Alphabetical regardless of TOML declaration order (`preserve_order` is
    /// enabled for `[release.gates]`).
    #[serde(default)]
    pub profiles: BTreeMap<String, ManifestManagedProfile>,
    #[serde(default)]
    pub cache: Option<ManifestTaskCache>,
    /// `false` keeps this task out of the configured per-run scratch
    /// directory (user config `[scratch]`). Unset or `true` uses it.
    #[serde(default)]
    pub scratch: Option<bool>,
}

/// Discovery policy only: internal tasks remain directly runnable.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestTaskVisibility {
    Public,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestTaskRunIn {
    Host,
    Container,
    Either,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestTaskAdmission {
    Heavy,
}

impl ManifestTaskAdmission {
    /// Canonical kebab-case rendering used by inventory and run payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Heavy => "heavy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestTaskSecretsMode {
    Required,
}

impl ManifestTask {
    /// Whether this task may run in the configured per-run scratch directory.
    pub fn uses_scratch(&self) -> bool {
        self.scratch.unwrap_or(true)
    }

    pub fn run_in(&self) -> ManifestTaskRunIn {
        self.run_in.unwrap_or(ManifestTaskRunIn::Either)
    }

    pub fn effective_run_in(&self, default_run_in: Option<ManifestTaskRunIn>) -> ManifestTaskRunIn {
        self.run_in
            .or_else(|| {
                if self.container_lifecycle.unwrap_or(false) {
                    Some(ManifestTaskRunIn::Container)
                } else {
                    None
                }
            })
            .or(default_run_in)
            .unwrap_or(ManifestTaskRunIn::Either)
    }
}

impl ManifestTaskRunIn {
    pub fn as_str(self) -> &'static str {
        match self {
            ManifestTaskRunIn::Host => "host",
            ManifestTaskRunIn::Container => "container",
            ManifestTaskRunIn::Either => "either",
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestTaskLikeDefinition {
    Run(String),
    RunSequence(Vec<ManifestManagedRunStep>),
    Full(Box<ManifestTask>),
    Compact(Box<ManifestInlineTaskDefinition>),
    RunStep(Box<ManifestManagedRunStepTable>),
}

impl ManifestTaskLikeDefinition {
    pub fn into_manifest_task(self) -> ManifestTask {
        match self {
            ManifestTaskLikeDefinition::Run(command) => ManifestTask {
                run: Some(ManifestManagedRun::Command(command)),
                ..ManifestTask::default()
            },
            ManifestTaskLikeDefinition::RunSequence(sequence) => ManifestTask {
                run: Some(ManifestManagedRun::Sequence(sequence)),
                ..ManifestTask::default()
            },
            ManifestTaskLikeDefinition::RunStep(step) => ManifestTask {
                run: Some(ManifestManagedRun::Sequence(vec![
                    ManifestManagedRunStep::Step(step),
                ])),
                ..ManifestTask::default()
            },
            ManifestTaskLikeDefinition::Compact(task) => task.into_manifest_task(),
            ManifestTaskLikeDefinition::Full(task) => *task,
        }
    }

    pub fn as_manifest_task(&self) -> ManifestTask {
        self.clone().into_manifest_task()
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(untagged)]
pub enum ManifestTaskOrReferenceDefinition {
    Reference(String),
    TaskLike(ManifestTaskLikeDefinition),
}

impl ManifestTaskOrReferenceDefinition {
    pub fn reference(&self) -> Option<&str> {
        match self {
            Self::Reference(reference) => Some(reference.as_str()),
            Self::TaskLike(_) => None,
        }
    }

    pub fn report_name(&self) -> String {
        match self {
            Self::Reference(reference) => reference.clone(),
            Self::TaskLike(_) => "<inline>".to_owned(),
        }
    }

    pub fn into_manifest_task(self) -> Option<ManifestTask> {
        match self {
            Self::Reference(_) => None,
            Self::TaskLike(definition) => Some(definition.into_manifest_task()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestManagedConcurrentEntry {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub run: Option<String>,
    /// Per-entry execution context override. When the parent task
    /// binds to a container/workspace, individual concurrent entries
    /// can opt out of that wrap with `run_in = "host"` — useful for
    /// host-only sidecars (e.g. an `autossh` tunnel that depends on
    /// the developer's local ssh_config). Defaults to `Either`,
    /// meaning the entry inherits the parent task's execution context.
    #[serde(default)]
    pub run_in: Option<ManifestTaskRunIn>,
    #[serde(default)]
    pub setup: Vec<ManifestManagedRunStep>,
    #[serde(default)]
    pub start: Option<usize>,
    #[serde(default)]
    pub tab: Option<usize>,
    /// What this entry must wait for before it starts. `environment` names
    /// the managed run's environment phase, which always completes (or is
    /// observed ready) before any workload starts; declaring it is optional
    /// and states the dependency the session already has. Ordering between
    /// host processes is `depends_on` on the container's declaration.
    #[serde(default)]
    pub after: Vec<String>,
    /// Retired ordering timer: a
    /// managed session starts workloads after observed readiness, never on a
    /// fixed delay. It still delays the entry for the v0.15 line and warns
    /// towards `after`/`depends_on`.
    #[serde(default)]
    pub start_after_ms: Option<u64>,
    #[serde(default)]
    pub shutdown_on_exit: Option<bool>,
}

/// The one ordering dependency `after` accepts today: the environment phase.
pub const MANAGED_ENTRY_AFTER_ENVIRONMENT: &str = "environment";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestManagedRun {
    Command(String),
    Sequence(Vec<ManifestManagedRunStep>),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
enum ManifestManagedRunDef {
    Command(String),
    Sequence(Vec<ManifestManagedRunStep>),
    Step(Box<ManifestManagedRunStepTable>),
}

crate::schema::schema_from_shape!(ManifestManagedRun, ManifestManagedRunDef);

impl<'de> serde::Deserialize<'de> for ManifestManagedRun {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match ManifestManagedRunDef::deserialize(deserializer)? {
            ManifestManagedRunDef::Command(command) => Ok(Self::Command(command)),
            ManifestManagedRunDef::Sequence(steps) => Ok(Self::Sequence(steps)),
            ManifestManagedRunDef::Step(step) => {
                Ok(Self::Sequence(vec![ManifestManagedRunStep::Step(step)]))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestManagedRunStep {
    Command(String),
    Step(Box<ManifestManagedRunStepTable>),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestManagedRunStepTable {
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub rhai: Option<String>,
    #[serde(default)]
    pub env: Option<ManifestRunStepEnv>,
    #[serde(default)]
    pub env_file: Option<ManifestEnvFileDirective>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestRunStepEnv {
    Inline(BTreeMap<String, String>),
    Profile(String),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestEnvFileDirective {
    Single(String),
    Many(Vec<String>),
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestEnvEntry {
    Value(String),
    Profile(Vec<BTreeMap<String, String>>),
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestManagedProfile {
    #[serde(default)]
    pub concurrent: Vec<ManifestManagedConcurrentEntry>,
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestTaskCache {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestInlineTaskDefinition {
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub rhai: Option<String>,
    #[serde(default)]
    pub run_in: Option<ManifestTaskRunIn>,
    #[serde(default)]
    pub description: Option<String>,
}

impl ManifestInlineTaskDefinition {
    pub fn into_manifest_task(self) -> ManifestTask {
        ManifestTask {
            run: Some(ManifestManagedRun::Sequence(vec![
                ManifestManagedRunStep::Step(Box::new(ManifestManagedRunStepTable {
                    run: self.run,
                    task: self.task,
                    rhai: self.rhai,
                    env: None,
                    env_file: None,
                    id: None,
                    timeout_ms: None,
                })),
            ])),
            run_in: self.run_in,
            description: self.description,
            ..ManifestTask::default()
        }
    }
}

impl ManifestManagedProfile {
    pub fn concurrent_entries(&self) -> Option<&[ManifestManagedConcurrentEntry]> {
        if self.concurrent.is_empty() {
            None
        } else {
            Some(self.concurrent.as_slice())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ManifestManagedRun, ManifestManagedRunStep, ManifestTask};

    #[test]
    fn run_accepts_single_task_object_without_array_wrapper() {
        let task: ManifestTask = toml::from_str(
            r#"
run = { task = "docs check headings README.md --require-heading '# Hello'" }
"#,
        )
        .expect("parse task");

        let Some(ManifestManagedRun::Sequence(steps)) = task.run else {
            panic!("expected single task object to deserialize as one-step sequence");
        };
        assert!(matches!(
            steps.as_slice(),
            [ManifestManagedRunStep::Step(step)]
                if step.task.as_deref() == Some("docs check headings README.md --require-heading '# Hello'")
        ));
    }

    #[test]
    fn opaque_scripts_can_declare_durable_descendants() {
        let ordinary: ManifestTask = toml::from_str("run = 'true'").unwrap();
        assert!(!ordinary.durable);
        let durable: ManifestTask = toml::from_str("durable = true\nrun = 'true'").unwrap();
        assert!(durable.durable);
        assert!(toml::from_str::<ManifestTask>("durable = 'yes'\nrun = 'true'").is_err());
    }

    #[test]
    fn a_task_uses_the_configured_scratch_unless_it_opts_out() {
        let default: ManifestTask = toml::from_str(r#"run = "cargo test""#).expect("parse task");
        assert!(default.uses_scratch());

        let opted_out: ManifestTask =
            toml::from_str("run = \"cargo test\"\nscratch = false").expect("parse task");
        assert!(!opted_out.uses_scratch());

        let opted_in: ManifestTask =
            toml::from_str("run = \"cargo test\"\nscratch = true").expect("parse task");
        assert!(opted_in.uses_scratch());
    }
}
