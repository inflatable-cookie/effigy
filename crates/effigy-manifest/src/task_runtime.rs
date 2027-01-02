use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;

#[derive(Debug, Clone, PartialEq, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestTask {
    /// Discovery only: public tasks appear in human inventory and completion; internal tasks still run by name.
    #[serde(default)]
    pub visibility: Option<ManifestTaskVisibility>,
    /// Optional task group shown in inventory and help.
    #[serde(default)]
    pub group: Option<String>,
    /// One line of human context for a public selector, shown by `effigy tasks` and `effigy <task> --help` (200 characters, one line).
    #[serde(default)]
    pub description: Option<String>,
    /// Shell command string, ordered run sequence with optional step ids, or single step table.
    #[serde(default)]
    pub run: Option<ManifestManagedRun>,
    /// Optional task execution routing: host, container, or either (default).
    #[serde(default)]
    pub run_in: Option<ManifestTaskRunIn>,
    /// Platform constraint for Oxide placement.
    #[serde(default, deserialize_with = "crate::deserialize_platform")]
    pub platform: Option<String>,
    /// Execution admission class; `heavy` requires the admission hook.
    #[serde(default)]
    pub admission: Option<ManifestTaskAdmission>,
    /// Declare opaque script descendants that open journals or launch retained Effigy work before workload start. The whole declared tree is admitted durably before go.
    #[serde(default)]
    pub durable: bool,
    /// Optional system name for workspace and container resolution.
    #[serde(default)]
    pub system: Option<String>,
    /// Optional workspace name; a repo-owned task alias for an attached named workspace shell.
    #[serde(default)]
    pub workspace: Option<String>,
    /// Keep this task in its managed shell session.
    #[serde(default)]
    pub stay_in_shell: Option<bool>,
    /// Optional shared lock name when multiple tasks should serialize together.
    #[serde(default)]
    pub lock: Option<String>,
    /// Task-local environment variables with `{project}`/`{repo}` path substitution.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Optional dotenv fallback override for this task.
    #[serde(default)]
    pub env_file: Option<ManifestEnvFileDirective>,
    /// Managed dev task mode, such as `tui`. Run without a terminal UI with `effigy dev --headless` or `EFFIGY_MANAGED_HEADLESS=1`; inspect the supervisor from another shell with `effigy dev status|logs|stop`.
    #[serde(default)]
    pub mode: Option<String>,
    /// Fail the task when a step exits non-zero.
    #[serde(default)]
    pub fail_on_non_zero: Option<bool>,
    /// First bounded dev-front-door contract: let one managed task own container lifecycle.
    #[serde(default)]
    pub container_lifecycle: Option<bool>,
    /// Set `"required"` to inject this manifest's required tasks secrets into the task.
    #[serde(default)]
    pub secrets: Option<ManifestTaskSecretsMode>,
    /// Optional: auto-start the shipped gateway when the task-owned container session declares DNS.
    #[serde(default)]
    pub gateway: Option<bool>,
    /// Optional: wait only on container-owned routes started by the lifecycle entry before showing ready.
    #[serde(default)]
    pub health_wait: Option<bool>,
    /// Optional: readiness deadline in seconds (default 60).
    #[serde(default)]
    pub health_wait_timeout_secs: Option<u64>,
    /// Optional: project one manifest-owned ready message through the managed runtime.
    #[serde(default)]
    pub ready_message: Option<String>,
    /// Concurrent launch plan with explicit start and tab ordering.
    #[serde(default)]
    pub concurrent: Vec<ManifestManagedConcurrentEntry>,
    /// Optional profile-specific concurrent overrides.
    #[serde(default)]
    pub profiles: BTreeMap<String, ManifestManagedProfile>,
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
    /// Process name shown in the managed session.
    #[serde(default)]
    pub name: Option<String>,
    /// Human label for this entry.
    #[serde(default)]
    pub label: Option<String>,
    /// Entry role, such as `lifecycle` or `shell`.
    #[serde(default)]
    pub role: Option<String>,
    /// Catalog service this entry runs.
    #[serde(default)]
    pub service: Option<String>,
    /// Task selector this entry runs.
    #[serde(default)]
    pub task: Option<String>,
    /// Shell command this entry runs.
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
    /// Steps that run before this entry starts.
    #[serde(default)]
    pub setup: Vec<ManifestManagedRunStep>,
    /// Explicit start order.
    #[serde(default)]
    pub start: Option<usize>,
    /// Presentation tab order.
    #[serde(default)]
    pub tab: Option<usize>,
    /// What this entry must wait for before it starts. `environment` names
    /// the managed run's environment phase, which always completes (or is
    /// observed ready) before any workload starts; declaring it is optional
    /// and states the dependency the session already has. Ordering between
    /// host processes is `depends_on` on the container's declaration.
    #[serde(default)]
    pub after: Vec<String>,
    /// Stop the whole managed stack when this specific process exits.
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
    Parallel(Box<ManifestParallelStep>),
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
            ManifestManagedRunDef::Parallel(group) => {
                Ok(Self::Sequence(vec![ManifestManagedRunStep::Parallel(
                    group,
                )]))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestManagedRunStep {
    Command(String),
    Step(Box<ManifestManagedRunStepTable>),
    Parallel(Box<ManifestParallelStep>),
}

/// An opt-in group of independent steps that run concurrently. The group is one
/// step of its `run` sequence: steps before it finish first, and steps after it
/// start only when every member has passed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestParallelStep {
    /// The member steps. Each is a command string or a `run`, `task` or `rhai`
    /// step; a nested `parallel` group is refused.
    pub parallel: Vec<ManifestManagedRunStep>,
    /// The most members in flight at once, at least 1. Required.
    /// `EFFIGY_TASK_CONCURRENCY` can lower it for one invocation.
    #[schemars(required, range(min = 1))]
    pub concurrency: Option<usize>,
    /// `true` stops the other members as soon as one fails. The default runs
    /// every member and reports all failures together.
    #[serde(default)]
    pub fail_fast: bool,
    /// Environment for every member and for the steps after the group.
    #[serde(default)]
    pub env: Option<ManifestRunStepEnv>,
    /// Dotenv directive for every member and for the steps after the group.
    #[serde(default)]
    pub env_file: Option<ManifestEnvFileDirective>,
    /// Stable identifier for the group in reports.
    #[serde(default)]
    pub id: Option<String>,
    /// A time limit for the whole group.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

impl ManifestParallelStep {
    /// The declared worker bound of a well-formed group. The error says what
    /// is wrong in words that follow "parallel step ".
    pub fn validate(&self) -> Result<NonZeroUsize, String> {
        let bound = self
            .concurrency
            .and_then(NonZeroUsize::new)
            .ok_or_else(|| "needs `concurrency = <N>` with N of at least 1".to_owned())?;
        if self.parallel.is_empty() {
            return Err("needs at least one member in `parallel`".to_owned());
        }
        let mut ids = BTreeSet::new();
        for (index, member) in self.parallel.iter().enumerate() {
            let position = index + 1;
            match member {
                ManifestManagedRunStep::Command(_) => {}
                ManifestManagedRunStep::Parallel(_) => {
                    return Err(format!(
                        "member {position} is a nested `parallel` group; move it into its own task and reference it with `task = ...`"
                    ));
                }
                ManifestManagedRunStep::Step(table) => {
                    if table.run.is_none() && table.task.is_none() && table.rhai.is_none() {
                        return Err(format!(
                            "member {position} defines no `run`, `task` or `rhai`; put shared `env` or `env_file` on the group"
                        ));
                    }
                    if let Some(id) = &table.id {
                        if id.trim().is_empty() || !ids.insert(id.as_str()) {
                            return Err(format!(
                                "member {position} has an empty or duplicate id `{id}`"
                            ));
                        }
                    }
                }
            }
        }
        Ok(bound)
    }
}

/// One command or step table a run sequence declares, wherever it sits.
#[derive(Debug, Clone, Copy)]
pub enum ManifestRunStepLeaf<'a> {
    Command(&'a str),
    Step(&'a ManifestManagedRunStepTable),
}

impl ManifestManagedRunStep {
    /// This step itself, or every member of its `parallel` group in
    /// declaration order. Use it to inspect what a sequence declares; use the
    /// variants to decide how it runs.
    pub fn leaves(&self) -> Vec<ManifestRunStepLeaf<'_>> {
        match self {
            Self::Command(command) => vec![ManifestRunStepLeaf::Command(command)],
            Self::Step(table) => vec![ManifestRunStepLeaf::Step(table)],
            Self::Parallel(group) => group.parallel.iter().flat_map(Self::leaves).collect(),
        }
    }

    /// The `env` and `env_file` this step declares for itself and, through the
    /// sequence's environment chain, for later steps.
    pub fn env_directives(
        &self,
    ) -> (
        Option<&ManifestRunStepEnv>,
        Option<&ManifestEnvFileDirective>,
    ) {
        match self {
            Self::Command(_) => (None, None),
            Self::Step(table) => (table.env.as_ref(), table.env_file.as_ref()),
            Self::Parallel(group) => (group.env.as_ref(), group.env_file.as_ref()),
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Command(_) => None,
            Self::Step(table) => table.id.as_deref(),
            Self::Parallel(group) => group.id.as_deref(),
        }
    }

    pub fn timeout_ms(&self) -> Option<u64> {
        match self {
            Self::Command(_) => None,
            Self::Step(table) => table.timeout_ms,
            Self::Parallel(group) => group.timeout_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestManagedRunStepTable {
    /// Shell command for this step.
    #[serde(default)]
    pub run: Option<String>,
    /// Task selector this step invokes.
    #[serde(default)]
    pub task: Option<String>,
    /// Rhai script path this step runs.
    #[serde(default)]
    pub rhai: Option<String>,
    /// Environment directive for this step and later steps.
    #[serde(default)]
    pub env: Option<ManifestRunStepEnv>,
    /// Dotenv directive for this step and later steps.
    #[serde(default)]
    pub env_file: Option<ManifestEnvFileDirective>,
    /// Stable step id for reports and references.
    #[serde(default)]
    pub id: Option<String>,
    /// Per-step timeout in milliseconds.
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
    /// Profile-specific concurrent overrides.
    #[serde(default)]
    pub concurrent: Vec<ManifestManagedConcurrentEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestInlineTaskDefinition {
    /// Shell command for the inline task.
    #[serde(default)]
    pub run: Option<String>,
    /// Task selector the inline task invokes.
    #[serde(default)]
    pub task: Option<String>,
    /// Rhai script path the inline task runs.
    #[serde(default)]
    pub rhai: Option<String>,
    /// Optional task execution routing: host, container, or either (default).
    #[serde(default)]
    pub run_in: Option<ManifestTaskRunIn>,
    /// Optional one-line task description.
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
    use super::{
        ManifestManagedRun, ManifestManagedRunStep, ManifestParallelStep, ManifestRunStepLeaf,
        ManifestTask,
    };

    fn parallel_group(run: &str) -> ManifestParallelStep {
        let task: ManifestTask = toml::from_str(run).expect("parse task");
        let Some(ManifestManagedRun::Sequence(steps)) = task.run else {
            panic!("expected a sequence");
        };
        steps
            .into_iter()
            .find_map(|step| match step {
                ManifestManagedRunStep::Parallel(group) => Some(*group),
                _ => None,
            })
            .expect("a parallel step")
    }

    #[test]
    fn a_parallel_step_sits_between_sequential_steps_and_defaults_to_run_to_completion() {
        let task: ManifestTask = toml::from_str(
            r#"
run = [
  "echo setup",
  { parallel = [
      "echo a",
      { task = "proof:b", id = "b" },
    ], concurrency = 4 },
  { task = "verify" },
]
"#,
        )
        .expect("parse task");
        let Some(ManifestManagedRun::Sequence(steps)) = task.run else {
            panic!("expected a sequence");
        };
        let [ManifestManagedRunStep::Command(_), ManifestManagedRunStep::Parallel(group), ManifestManagedRunStep::Step(_)] =
            steps.as_slice()
        else {
            panic!("unexpected steps: {steps:?}");
        };
        assert!(!group.fail_fast);
        assert_eq!(group.validate().map(|bound| bound.get()), Ok(4));
        let leaves = steps
            .iter()
            .flat_map(ManifestManagedRunStep::leaves)
            .map(|leaf| match leaf {
                ManifestRunStepLeaf::Command(command) => command.to_owned(),
                ManifestRunStepLeaf::Step(table) => table.task.clone().unwrap_or_default(),
            })
            .collect::<Vec<_>>();
        assert_eq!(leaves, ["echo setup", "echo a", "proof:b", "verify"]);
    }

    #[test]
    fn a_single_parallel_table_is_a_one_step_sequence() {
        let group =
            parallel_group("run = { parallel = ['true'], concurrency = 1, fail_fast = true }");
        assert!(group.fail_fast);
        assert_eq!(group.parallel.len(), 1);
    }

    #[test]
    fn a_malformed_parallel_group_names_what_is_wrong() {
        for (run, expected) in [
            ("run = [{ parallel = ['true'] }]", "needs `concurrency = <N>`"),
            (
                "run = [{ parallel = ['true'], concurrency = 0 }]",
                "needs `concurrency = <N>`",
            ),
            (
                "run = [{ parallel = [], concurrency = 2 }]",
                "at least one member",
            ),
            (
                "run = [{ parallel = [{ parallel = ['true'], concurrency = 1 }], concurrency = 2 }]",
                "member 1 is a nested `parallel` group",
            ),
            (
                "run = [{ parallel = ['true', { env = { A = '1' } }], concurrency = 2 }]",
                "member 2 defines no `run`, `task` or `rhai`",
            ),
            (
                "run = [{ parallel = [{ id = 'a', run = 'true' }, { id = 'a', run = 'true' }], concurrency = 2 }]",
                "duplicate id `a`",
            ),
        ] {
            let error = parallel_group(run).validate().expect_err(run);
            assert!(error.contains(expected), "{run}: {error}");
        }
    }

    #[test]
    fn concurrency_without_a_parallel_group_is_not_a_run_step() {
        for run in [
            "run = [{ run = 'true', concurrency = 2 }]",
            "run = [{ task = 'a', fail_fast = true }]",
            "run = [{ parallel = ['true'], run = 'true', concurrency = 2 }]",
            "concurrency = 2\nrun = 'true'",
        ] {
            assert!(toml::from_str::<ManifestTask>(run).is_err(), "{run}");
        }
    }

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
