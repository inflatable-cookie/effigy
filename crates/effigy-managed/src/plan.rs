use std::path::Path;

use effigy_manifest::{
    resolve_task_execution_binding, LoadedCatalog, ManifestTask, ResolvedTaskExecutionBinding,
    TaskResolverFn,
};
use effigy_tasks::TaskSelector;

use crate::profiles::ResolvedConcurrentProfile;
use crate::{
    ManagedError, ManagedProcessRole, ManagedProcessSpec, ManagedTaskPlan, ManagedTaskReadiness,
    DEFAULT_MANAGED_HEALTH_WAIT_TIMEOUT_SECS,
};

#[path = "plan/entries.rs"]
mod entries;
#[path = "plan/ordering.rs"]
mod ordering;

pub struct ManagedConcurrentPlanInput<'a> {
    pub selector: &'a TaskSelector,
    pub catalog: &'a LoadedCatalog,
    pub task: &'a ManifestTask,
    pub profile: ResolvedConcurrentProfile<'a>,
    pub passthrough: &'a [String],
    pub catalogs: &'a [LoadedCatalog],
    pub task_scope_cwd: &'a Path,
    /// Declared backing-service aliases a host execution environment resolves
    /// to this checkout's effective aliases (effigy#431, contract 005).
    pub host_env_aliases: &'a [crate::run_spec::HostAlias],
    /// Whether this session's processes are placed on the host unless an entry
    /// says otherwise. A container-bound session resolves the alias only in the
    /// entries it places on the host (effigy#431 review).
    pub host_placed: bool,
    pub resolver: TaskResolverFn<'a>,
}

/// What a profile declared: its own `concurrent` entries, or nothing at all.
/// A plain session over a bound environment owns that environment; a profile
/// with entries of its own says so with `container_lifecycle` or a lifecycle
/// entry (effigy#322).
#[derive(Debug, Clone, Copy)]
enum SessionShape {
    Declared,
    EnvironmentOnly { environment_bound: bool },
}

#[derive(Debug)]
struct ConcurrentResolvedProcess {
    spec: ManagedProcessSpec,
    start_rank: usize,
    tab_rank: usize,
    index: usize,
}

pub fn resolve_managed_concurrent_task_plan(
    input: ManagedConcurrentPlanInput<'_>,
) -> Result<ManagedTaskPlan, ManagedError> {
    let ManagedConcurrentPlanInput {
        selector,
        catalog,
        task,
        profile,
        passthrough,
        catalogs,
        task_scope_cwd,
        host_env_aliases,
        host_placed,
        resolver,
    } = input;
    let environment_bound = task_is_environment_bound(catalog, selector, task)?;
    if profile.entries.is_empty() {
        // A managed task bound to a container environment is a session over
        // that environment: its host processes and services are the tab set,
        // and the task's own `run` is the one workload when it declares one.
        // Nothing needs a `concurrent` entry per process any more.
        let mut resolved = Vec::new();
        if let Some(own) = entries::resolve_own_task_run_process(
            selector,
            task,
            catalog,
            catalogs,
            task_scope_cwd,
            passthrough,
            host_env_aliases,
            host_placed,
            resolver,
        )? {
            resolved.push(own);
        } else if !environment_bound {
            return Err(ManagedError::TaskManagedProfileEmpty {
                task: selector.task_name.clone(),
                profile: profile.profile_name.clone(),
            });
        }
        return build_managed_task_plan(
            selector,
            catalog,
            task,
            &profile.profile_name,
            passthrough,
            &mut resolved,
            SessionShape::EnvironmentOnly { environment_bound },
        );
    }

    let mut resolved = entries::resolve_concurrent_process_entries(
        selector,
        task,
        profile.entries,
        catalog,
        catalogs,
        task_scope_cwd,
        host_env_aliases,
        host_placed,
        resolver,
    )?;
    build_managed_task_plan(
        selector,
        catalog,
        task,
        &profile.profile_name,
        passthrough,
        &mut resolved,
        SessionShape::Declared,
    )
}

fn build_managed_task_plan(
    selector: &TaskSelector,
    catalog: &LoadedCatalog,
    task: &ManifestTask,
    profile_name: &str,
    passthrough: &[String],
    resolved: &mut [ConcurrentResolvedProcess],
    shape: SessionShape,
) -> Result<ManagedTaskPlan, ManagedError> {
    let lifecycle_entry = resolved
        .iter()
        .any(|entry| entry.spec.role == ManagedProcessRole::Lifecycle);
    // A plain session over a bound environment (no `concurrent` entries of its
    // own) owns that environment; so does an explicit lifecycle entry and
    // `container_lifecycle = true`. `container_lifecycle = false` opts out.
    let owns_environment = task.container_lifecycle != Some(false)
        && (lifecycle_entry
            || task.container_lifecycle == Some(true)
            || matches!(
                shape,
                SessionShape::EnvironmentOnly {
                    environment_bound: true
                }
            ));
    validate_lifecycle_role_usage(selector, catalog, task, resolved, owns_environment)?;
    ordering::sort_resolved_processes(resolved);
    let tab_order = ordering::build_tab_order(resolved);
    let processes = resolved.iter().map(|entry| entry.spec.clone()).collect();

    Ok(ManagedTaskPlan {
        mode: "tui".to_owned(),
        profile: profile_name.to_owned(),
        processes,
        owns_environment,
        tab_order,
        fail_on_non_zero: task.fail_on_non_zero.unwrap_or(true),
        passthrough: passthrough.iter().skip(1).cloned().collect(),
        gateway_auto_start: task.gateway.unwrap_or(false),
        readiness: ManagedTaskReadiness {
            health_wait: task.health_wait.unwrap_or(false),
            timeout_secs: task
                .health_wait_timeout_secs
                .unwrap_or(DEFAULT_MANAGED_HEALTH_WAIT_TIMEOUT_SECS),
            timeout_explicit: task.health_wait_timeout_secs.is_some(),
            ready_message: task.ready_message.clone(),
        },
        // The runner fills this in once it resolves the container
        // policy for lifecycle-backed plans.
    })
}

fn validate_lifecycle_role_usage(
    selector: &TaskSelector,
    catalog: &LoadedCatalog,
    task: &ManifestTask,
    resolved: &[ConcurrentResolvedProcess],
    owns_environment: bool,
) -> Result<(), ManagedError> {
    let has_container_backed_binding =
        task_has_container_backed_execution_binding(catalog, selector, task)?;
    let lifecycle_count = resolved
        .iter()
        .filter(|entry| entry.spec.role == ManagedProcessRole::Lifecycle)
        .count();
    if lifecycle_count > 1 {
        return Err(invalid_managed_process_definition(
            selector,
            "lifecycle",
            "only one `role = \"lifecycle\"` entry is supported",
        ));
    }
    // A managed task bound to a container environment owns that environment:
    // its host processes and its workloads are its tabs, with or without a
    // `role = "lifecycle"` entry (effigy#322). `container_lifecycle = false`
    // is the explicit opt-out, and `gateway`/`health_wait` need only the
    // binding.
    if task.container_lifecycle == Some(false) && lifecycle_count > 0 {
        return Err(invalid_managed_process_definition(
            selector,
            "lifecycle",
            "`role = \"lifecycle\"` requires `container_lifecycle = true` on `[tasks.<name>]`",
        ));
    }
    for (flag, enabled) in [
        ("gateway", task.gateway.unwrap_or(false)),
        ("health_wait", task.health_wait.unwrap_or(false)),
    ] {
        if !enabled {
            continue;
        }
        if !has_container_backed_binding {
            return Err(invalid_managed_process_definition(
                selector,
                "managed",
                &format!(
                    "`{flag} = true` requires a container-backed execution binding on the task (`workspace`)"
                ),
            ));
        }
        if !owns_environment {
            return Err(invalid_managed_process_definition(
                selector,
                "managed",
                &format!(
                    "`{flag} = true` requires a session that owns its environment: bind the task with no `concurrent` entries of its own, or set `container_lifecycle = true`"
                ),
            ));
        }
    }
    if let Some(ready_message) = task.ready_message.as_deref() {
        if ready_message.trim().is_empty() {
            return Err(invalid_managed_process_definition(
                selector,
                "managed",
                "`ready_message` must be a non-empty string",
            ));
        }
        if !task.health_wait.unwrap_or(false) {
            return Err(invalid_managed_process_definition(
                selector,
                "managed",
                "`ready_message` requires `health_wait = true`",
            ));
        }
    }
    if task.health_wait_timeout_secs == Some(0) {
        return Err(invalid_managed_process_definition(
            selector,
            "managed",
            "`health_wait_timeout_secs` must be greater than zero",
        ));
    }
    if task.health_wait_timeout_secs.is_some() && !task.health_wait.unwrap_or(false) {
        return Err(invalid_managed_process_definition(
            selector,
            "managed",
            "`health_wait_timeout_secs` requires `health_wait = true`",
        ));
    }
    Ok(())
}

fn task_has_container_backed_execution_binding(
    catalog: &LoadedCatalog,
    selector: &TaskSelector,
    task: &ManifestTask,
) -> Result<bool, ManagedError> {
    let binding = resolve_task_execution_binding(&catalog.manifest, &selector.task_name, task)
        .map_err(|error| ManagedError::task_invocation(error.to_string()))?;
    Ok(matches!(
        binding,
        Some(ResolvedTaskExecutionBinding::Workspace(_))
    ))
}

/// Whether this task is bound to a container environment, and so may be a
/// managed session over that environment alone.
pub(crate) fn task_is_environment_bound(
    catalog: &LoadedCatalog,
    selector: &TaskSelector,
    task: &ManifestTask,
) -> Result<bool, ManagedError> {
    task_has_container_backed_execution_binding(catalog, selector, task)
}

/// The same answer for a named task, for a caller that has no selector.
pub fn task_has_environment_binding(
    catalog: &LoadedCatalog,
    task_name: &str,
    task: &ManifestTask,
) -> Result<bool, ManagedError> {
    task_has_container_backed_execution_binding(
        catalog,
        &TaskSelector {
            prefix: None,
            task_name: task_name.to_owned(),
        },
        task,
    )
}

enum RunOrTaskRef<'a> {
    Run(&'a str),
    Task(&'a str),
}

fn select_run_or_task<'a, FBoth, FNone>(
    run: Option<&'a str>,
    task: Option<&'a str>,
    both_error: FBoth,
    none_error: FNone,
) -> Result<RunOrTaskRef<'a>, ManagedError>
where
    FBoth: FnOnce() -> ManagedError,
    FNone: FnOnce() -> ManagedError,
{
    match (run, task) {
        (Some(run), None) => Ok(RunOrTaskRef::Run(run)),
        (None, Some(task)) => Ok(RunOrTaskRef::Task(task)),
        (Some(_), Some(_)) => Err(both_error()),
        (None, None) => Err(none_error()),
    }
}

pub fn invalid_managed_process_definition(
    selector: &TaskSelector,
    process: &str,
    detail: &str,
) -> ManagedError {
    ManagedError::TaskManagedProcessInvalidDefinition {
        task: selector.task_name.clone(),
        process: process.to_owned(),
        detail: detail.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::resolve_managed_task_plan;
    use effigy_manifest::TaskManifest;
    use effigy_tasks::{TaskRuntimeArgs, TaskSelector};

    /// Resolve a reference inside the fixture's own catalog.
    fn same_catalog_reference<'c>(
        selector: &TaskSelector,
        catalogs: &'c [LoadedCatalog],
        _cwd: &Path,
    ) -> Result<effigy_manifest::TaskSelection<'c>, effigy_manifest::TaskResolveError> {
        let catalog = catalogs.first().ok_or_else(|| {
            effigy_manifest::TaskResolveError::not_found("the fixture has one catalog")
        })?;
        let task = catalog
            .manifest
            .tasks
            .get(&selector.task_name)
            .ok_or_else(|| {
                effigy_manifest::TaskResolveError::not_found(format!(
                    "the fixture declares no task `{}`",
                    selector.task_name
                ))
            })?;
        Ok(effigy_manifest::TaskSelection {
            catalog,
            task,
            mode: effigy_core::task_selection::CatalogSelectionMode::ExplicitPrefix,
            evidence: Vec::new(),
            surface: effigy_core::task_selection::TaskSurface::Published,
        })
    }

    /// No test here resolves a task reference; a reference would be a bug in
    /// the fixture.
    fn no_references<'c>(
        selector: &TaskSelector,
        _catalogs: &'c [LoadedCatalog],
        _cwd: &Path,
    ) -> Result<effigy_manifest::TaskSelection<'c>, effigy_manifest::TaskResolveError> {
        Err(effigy_manifest::TaskResolveError::not_found(format!(
            "test fixture declares no reference to `{}`",
            selector.task_name
        )))
    }

    fn plan_for(
        manifest: &str,
        task: &str,
        passthrough: &[&str],
    ) -> (
        tempfile::TempDir,
        Result<Option<ManagedTaskPlan>, ManagedError>,
    ) {
        plan_for_placement(manifest, task, passthrough, &[], true)
    }

    fn plan_for_placement(
        manifest: &str,
        task: &str,
        passthrough: &[&str],
        host_env_aliases: &[crate::run_spec::HostAlias],
        host_placed: bool,
    ) -> (
        tempfile::TempDir,
        Result<Option<ManagedTaskPlan>, ManagedError>,
    ) {
        let root = tempfile::tempdir().expect("fixture dir");
        let manifest: TaskManifest = toml::from_str(manifest).expect("fixture manifest parses");
        let catalog = LoadedCatalog::for_test("repo", root.path(), manifest, 0);
        let selected = catalog
            .manifest
            .tasks
            .get(task)
            .unwrap_or_else(|| panic!("fixture declares task `{task}`"));
        let selector = TaskSelector {
            prefix: None,
            task_name: task.to_owned(),
        };
        let runtime_args = TaskRuntimeArgs {
            passthrough: passthrough.iter().map(|arg| (*arg).to_owned()).collect(),
            ..Default::default()
        };
        let resolver: effigy_manifest::TaskResolverFn<'_> = &no_references;
        let result = resolve_managed_task_plan(
            &selector,
            &catalog,
            selected,
            &runtime_args,
            std::slice::from_ref(&catalog),
            &catalog.catalog_root,
            host_env_aliases,
            host_placed,
            resolver,
        );
        (root, result)
    }

    const BOUND_DEV: &str = r#"
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
working_dir = "."

[containers]
default = "web"

[containers.web]
driver = "colima"

[containers.web.services.app]
catalog = "app"

[tasks.dev]
mode = "tui"
workspace = "app"
run = "bun run dev"
# BOUND_DEV_TASK_FIELDS
"#;

    /// A session plan rendered with a scoped alias, resolved through a task
    /// reference because that is how an entry carries an environment.
    fn plan_with_alias(manifest: &str, host_placed: bool) -> ManagedTaskPlan {
        let root = tempfile::tempdir().expect("fixture dir");
        let manifest: TaskManifest = toml::from_str(manifest).expect("fixture manifest parses");
        let catalog = LoadedCatalog::for_test("repo", root.path(), manifest, 0);
        let selected = catalog
            .manifest
            .tasks
            .get("dev")
            .expect("the fixture declares `dev`");
        let selector = TaskSelector {
            prefix: None,
            task_name: "dev".to_owned(),
        };
        let runtime_args = TaskRuntimeArgs::default();
        let alias = crate::run_spec::HostAlias::scoped(
            "postgres.acme.test",
            "postgres.acme-wabcdef12.test",
        )
        .expect("a scoped alias");
        let resolver: effigy_manifest::TaskResolverFn<'_> = &same_catalog_reference;
        resolve_managed_task_plan(
            &selector,
            &catalog,
            selected,
            &runtime_args,
            std::slice::from_ref(&catalog),
            &catalog.catalog_root,
            &[alias],
            host_placed,
            resolver,
        )
        .expect("managed session")
        .expect("plan")
    }

    /// A raw command can start one child with an environment assignment and
    /// still read its inherited value in a later statement. Its text cannot
    /// claim that the whole workload receives that assignment (effigy#930).
    #[test]
    fn a_shell_prefix_cannot_hide_an_inherited_workload_value() {
        let manifest = BOUND_DEV.replace(
            "run = \"bun run dev\"\n",
            r#"concurrent = [{ name = "raw", run = "env DATABASE_URL=first sh -c true && printf '%s' $DATABASE_URL" }]
"#,
        );
        let plan = plan_with_alias(&manifest, true);
        assert!(plan.processes[0].delivered_env.is_empty());
        assert!(plan.processes[0].run.starts_with("env DATABASE_URL=first"));
    }

    /// Delivery is carried from the declaration, independently of shell
    /// quoting and command-body mentions. Setup has its own environment.
    #[test]
    fn a_referenced_workload_carries_its_declared_environment() {
        let manifest = BOUND_DEV.replace(
            "run = \"bun run dev\"\n",
            r#"concurrent = [{ name = "api", task = "child", setup = [{ run = "true", env = { SETUP_ONLY = "value" } }] }]
"#,
        );
        let manifest = format!(
            r#"{manifest}
[tasks.child]
run = "printf '%s' $COMMAND_ONLY"
env = {{ DATABASE_URL = "postgres://app@postgres.acme.test:5432/app", QUOTED = "one 'two' three" }}
"#,
        );
        let plan = plan_with_alias(&manifest, true);
        let process = &plan.processes[0];
        assert_eq!(
            process.delivered_env,
            std::collections::BTreeMap::from([
                (
                    "DATABASE_URL".to_owned(),
                    "postgres://app@postgres.acme-wabcdef12.test:5432/app".to_owned()
                ),
                ("QUOTED".to_owned(), "one 'two' three".to_owned()),
            ]),
        );
        assert!(process
            .setup
            .as_ref()
            .expect("setup")
            .contains("SETUP_ONLY"));
    }

    /// A step's accumulated environment reaches later statements; a key
    /// introduced later cannot mask what the first statement inherits.
    #[test]
    fn a_sequence_carries_only_environment_delivered_from_its_first_statement() {
        let manifest = BOUND_DEV.replace(
            "run = \"bun run dev\"\n",
            r#"run = [
  { run = "printf '%s' $LATE", env = { FIRST = "one" } },
  { run = "printf '%s' $FIRST", env = { LATE = "two" } },
]
"#,
        );
        let plan = plan_with_alias(&manifest, true);
        assert_eq!(
            plan.processes[0].delivered_env,
            std::collections::BTreeMap::from([("FIRST".to_owned(), "one".to_owned())]),
        );
    }

    /// effigy#431: a container-bound session leaves its container entries on
    /// the declared name — that is what the target's own network answers — and
    /// resolves this checkout's effective alias only in the entries it places
    /// on the host.
    #[test]
    fn a_container_bound_session_resolves_only_its_host_entries() {
        let manifest = BOUND_DEV.replace(
            "run = \"bun run dev\"\n",
            "concurrent = [\n  { name = \"host-entry\", task = \"with-alias\", run_in = \"host\", start = 1 },\n  { name = \"box-entry\", task = \"with-alias\", start = 2 },\n]\n",
        );
        let manifest = format!(
            "{manifest}\n[tasks.with-alias]\nrun = \"printf %s $DATABASE_URL\"\nenv = {{ DATABASE_URL = \"postgres://app@postgres.acme.test:5432/app\" }}\n"
        );
        let plan = plan_with_alias(&manifest, false);
        let host = plan
            .processes
            .iter()
            .find(|process| process.name == "host-entry")
            .expect("the host entry");
        assert!(
            host.run.contains("postgres.acme-wabcdef12.test"),
            "a host entry receives this checkout's alias: {}",
            host.run
        );
        let container = plan
            .processes
            .iter()
            .find(|process| process.name == "box-entry")
            .expect("the container entry");
        assert!(
            container.run.contains("postgres.acme.test")
                && !container.run.contains("postgres.acme-wabcdef12.test"),
            "a container entry keeps the declared name: {}",
            container.run
        );
    }

    /// A host-bound session resolves the alias in every entry it renders.
    #[test]
    fn a_host_bound_session_resolves_every_entry() {
        let manifest = format!(
            "{BOUND_DEV}concurrent = [\n  {{ name = \"one\", task = \"with-alias\", start = 1 }},\n  {{ name = \"two\", task = \"with-alias\", start = 2 }},\n]\n\n[tasks.with-alias]\nrun = \"printf %s $DATABASE_URL\"\nenv = {{ DATABASE_URL = \"postgres://app@postgres.acme.test:5432/app\" }}\n"
        );
        let plan = plan_with_alias(&manifest, true);
        for name in ["one", "two"] {
            let process = plan
                .processes
                .iter()
                .find(|process| process.name == name)
                .unwrap_or_else(|| panic!("the {name} entry"));
            assert!(
                process.run.contains("postgres.acme-wabcdef12.test"),
                "a host session resolves {name}: {}",
                process.run
            );
        }
    }

    /// effigy#322: a bound environment is a session with or without its own
    /// run, a lifecycle role, or gateway/health_wait flags.
    #[test]
    fn bound_environment_session_shapes() {
        let (_root_own, plan) = plan_for(BOUND_DEV, "dev", &[]);
        let plan = plan
            .expect("a bound task is a managed session")
            .expect("plan");
        assert_eq!(plan.profile, crate::DEFAULT_MANAGED_PROFILE);
        assert_eq!(
            plan.processes.len(),
            1,
            "own-run: the task's own run is the workload"
        );
        assert_eq!(plan.processes[0].name, "dev");
        assert_eq!(plan.processes[0].role, ManagedProcessRole::Standard);
        assert_eq!(plan.processes[0].run, "bun run dev");
        assert_eq!(plan.tab_order, vec!["dev".to_owned()]);

        let env_only = BOUND_DEV.replace("run = \"bun run dev\"\n", "");
        let (_root_env, plan) = plan_for(&env_only, "dev", &[]);
        let plan = plan.expect("managed session").expect("plan");
        assert!(
            plan.processes.is_empty(),
            "environment-only: no workload of its own"
        );

        let lifecycle = BOUND_DEV.replace("# BOUND_DEV_TASK_FIELDS", "container_lifecycle = true");
        let (_root_lifecycle, plan) = plan_for(&lifecycle, "dev", &[]);
        assert_eq!(
            plan.expect("managed session")
                .expect("plan")
                .processes
                .len(),
            1,
            "container_lifecycle: the environment is the binding's, not a role's"
        );

        let gateway = BOUND_DEV.replace(
            "# BOUND_DEV_TASK_FIELDS",
            "gateway = true\nhealth_wait = true",
        );
        let (_root_gateway, plan) = plan_for(&gateway, "dev", &[]);
        let plan = plan.expect("managed session").expect("plan");
        assert!(
            plan.owns_environment,
            "gateway/health_wait: a plain bound task owns its environment"
        );
    }

    /// The profile's passthrough arguments reach the task's own run, minus the
    /// profile slot the managed invocation already consumed.
    #[test]
    fn a_bound_task_passes_profile_arguments_to_its_own_run() {
        let manifest = BOUND_DEV.replace("bun run dev", "bun run dev {args}");
        let (_root, plan) = plan_for(&manifest, "dev", &["default", "--", "--port", "3000"]);
        let plan = plan.expect("managed session").expect("plan");
        assert!(
            plan.processes[0].run.contains("'--port' '3000'"),
            "the arguments after the profile reach the run: {}",
            plan.processes[0].run
        );
    }

    /// The shape still needs one: an unbound task with no `concurrent` entries
    /// has nothing a session could show.
    #[test]
    fn an_unbound_task_without_concurrent_entries_is_refused() {
        let manifest = r#"
[tasks.dev]
mode = "tui"
run = "bun run dev"
"#;
        let (_root, plan) = plan_for(manifest, "dev", &[]);
        let error = plan
            .expect_err("an unbound task needs concurrent entries")
            .to_string();
        assert!(error.contains("requires `concurrent"), "got: {error}");
    }

    /// A session with its own entries owns nothing unless it says so, so a
    /// readiness gate would have no environment to observe.
    #[test]
    fn health_wait_needs_a_session_that_owns_its_environment() {
        let manifest = BOUND_DEV
            .replace("# BOUND_DEV_TASK_FIELDS", "health_wait = true")
            .replace(
                "run = \"bun run dev\"",
                "concurrent = [{ name = \"api\", run = \"bun run api\" }]",
            );
        let (_root, plan) = plan_for(&manifest, "dev", &[]);
        let error = plan.expect_err("no environment to wait for").to_string();
        assert!(error.contains("owns its environment"), "got: {error}");
        assert!(error.contains("container_lifecycle = true"), "got: {error}");
    }

    #[test]
    fn after_names_the_environment_dependency() {
        let manifest = r#"
[tasks.dev]
mode = "tui"
concurrent = [
  { name = "api", run = "bun run api", after = ["environment"] },
  { name = "jobs", run = "bun run jobs", start_after_ms = 1500 }
]
"#;
        let (_root, plan) = plan_for(manifest, "dev", &[]);
        let plan = plan.expect("managed session").expect("plan");
        let api = plan
            .processes
            .iter()
            .find(|process| process.name == "api")
            .expect("api");
        assert_eq!(api.after, vec!["environment".to_owned()]);
        let jobs = plan
            .processes
            .iter()
            .find(|process| process.name == "jobs")
            .expect("jobs");
        assert_eq!(
            jobs.start_after_ms, 1500,
            "the retired timer still delays its entry for the v0.15 line"
        );
    }

    #[test]
    fn after_refuses_an_unknown_dependency() {
        let manifest = r#"
[tasks.dev]
mode = "tui"
concurrent = [{ name = "api", run = "bun run api", after = ["database"] }]
"#;
        let (_root, plan) = plan_for(manifest, "dev", &[]);
        let error = plan.expect_err("unknown dependency").to_string();
        assert!(error.contains("database"), "got: {error}");
        assert!(error.contains("environment"), "got: {error}");
    }

    #[test]
    fn start_and_tab_ranks_order_processes_independently() {
        let ranked = r#"
[tasks.dev]
mode = "tui"
concurrent = [
  { name = "late-start", run = "printf late", start = 3, tab = 1 },
  { name = "early-start", run = "printf early", start = 1, tab = 3 },
  { name = "mid", run = "printf mid", start = 2, tab = 2 }
]
"#;
        let (_root_ranked, plan) = plan_for(ranked, "dev", &[]);
        let plan = plan.expect("managed session").expect("plan");
        let names: Vec<&str> = plan
            .processes
            .iter()
            .map(|process| process.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["early-start", "mid", "late-start"],
            "start_rank orders process start independently of declaration order"
        );
        assert_eq!(
            plan.tab_order,
            vec![
                "late-start".to_owned(),
                "mid".to_owned(),
                "early-start".to_owned()
            ],
            "tab_rank orders tabs independently of start_rank"
        );

        let omitted_tab = r#"
[tasks.dev]
mode = "tui"
concurrent = [
  { name = "second", run = "printf second", start = 2 },
  { name = "first", run = "printf first", start = 1 }
]
"#;
        let (_root_omitted, plan) = plan_for(omitted_tab, "dev", &[]);
        let plan = plan.expect("managed session").expect("plan");
        let names: Vec<&str> = plan
            .processes
            .iter()
            .map(|process| process.name.as_str())
            .collect();
        assert_eq!(
            names,
            ["first", "second"],
            "omitted tab keeps start_rank process order"
        );
        assert_eq!(
            plan.tab_order,
            vec!["first".to_owned(), "second".to_owned()],
            "omitted tab_rank follows start_rank"
        );
    }

    #[test]
    fn lifecycle_role_and_readiness_gates_refuse_invalid_shapes() {
        let two_lifecycle = BOUND_DEV
            .replace("# BOUND_DEV_TASK_FIELDS", "container_lifecycle = true")
            .replace(
                "run = \"bun run dev\"\n",
                "concurrent = [\n  { name = \"one\", role = \"lifecycle\" },\n  { name = \"two\", role = \"lifecycle\" },\n]\n",
            );
        let (_root_two, plan) = plan_for(&two_lifecycle, "dev", &[]);
        let error = plan.expect_err("only one lifecycle role").to_string();
        assert!(
            error.contains("only one `role = \"lifecycle\"` entry is supported"),
            "two lifecycle: {error}"
        );

        let lifecycle_without_flag = BOUND_DEV.replace(
            "run = \"bun run dev\"\n",
            "concurrent = [{ role = \"lifecycle\" }]\n",
        );
        let (_root_flag, plan) = plan_for(&lifecycle_without_flag, "dev", &[]);
        let error = plan
            .expect_err("lifecycle requires container_lifecycle")
            .to_string();
        assert!(
            error.contains("`role = \"lifecycle\"` requires `container_lifecycle = true`"),
            "lifecycle without flag: {error}"
        );

        let empty_ready = BOUND_DEV.replace(
            "# BOUND_DEV_TASK_FIELDS",
            "health_wait = true\nready_message = \"   \"",
        );
        let (_root_empty, plan) = plan_for(&empty_ready, "dev", &[]);
        let error = plan.expect_err("empty ready_message").to_string();
        assert!(
            error.contains("`ready_message` must be a non-empty string"),
            "empty ready_message: {error}"
        );

        let ready_without_wait =
            BOUND_DEV.replace("# BOUND_DEV_TASK_FIELDS", "ready_message = \"up\"");
        let (_root_ready, plan) = plan_for(&ready_without_wait, "dev", &[]);
        let error = plan
            .expect_err("ready_message requires health_wait")
            .to_string();
        assert!(
            error.contains("`ready_message` requires `health_wait = true`"),
            "ready without wait: {error}"
        );

        let zero_timeout = BOUND_DEV.replace(
            "# BOUND_DEV_TASK_FIELDS",
            "health_wait = true\nhealth_wait_timeout_secs = 0",
        );
        let (_root_zero, plan) = plan_for(&zero_timeout, "dev", &[]);
        let error = plan
            .expect_err("timeout must be greater than zero")
            .to_string();
        assert!(
            error.contains("`health_wait_timeout_secs` must be greater than zero"),
            "zero timeout: {error}"
        );

        let timeout_without_wait =
            BOUND_DEV.replace("# BOUND_DEV_TASK_FIELDS", "health_wait_timeout_secs = 30");
        let (_root_timeout, plan) = plan_for(&timeout_without_wait, "dev", &[]);
        let error = plan.expect_err("timeout requires health_wait").to_string();
        assert!(
            error.contains("`health_wait_timeout_secs` requires `health_wait = true`"),
            "timeout without wait: {error}"
        );
    }

    #[test]
    fn health_wait_timeout_records_whether_it_was_explicitly_configured() {
        let defaulted = BOUND_DEV.replace("# BOUND_DEV_TASK_FIELDS", "health_wait = true");
        let (_root_default, plan) = plan_for(&defaulted, "dev", &[]);
        let plan = plan
            .expect("defaulted health_wait plan")
            .expect("managed plan");
        assert!(plan.readiness.health_wait);
        assert_eq!(
            plan.readiness.timeout_secs,
            crate::DEFAULT_MANAGED_HEALTH_WAIT_TIMEOUT_SECS
        );
        assert!(!plan.readiness.timeout_explicit);

        let explicit = BOUND_DEV.replace(
            "# BOUND_DEV_TASK_FIELDS",
            "health_wait = true\nhealth_wait_timeout_secs = 180",
        );
        let (_root_explicit, plan) = plan_for(&explicit, "dev", &[]);
        let plan = plan
            .expect("explicit health_wait plan")
            .expect("managed plan");
        assert!(plan.readiness.health_wait);
        assert_eq!(plan.readiness.timeout_secs, 180);
        assert!(plan.readiness.timeout_explicit);
    }
}
