use std::collections::BTreeMap;
use std::path::Path;

use crate::BuiltinError;
use effigy_managed::run_spec::{
    render_remote_run_step_sequence_with_env_overrides,
    render_run_step_sequence_with_env_overrides, resolve_remote_task_run_spec_with_env_overrides,
    resolve_run_step_env, resolve_task_run_spec_with_env_overrides, wrap_command_with_env,
    RunSpecContext,
};
use effigy_manifest::config_sections::ManifestJsPackageManager;
use effigy_manifest::task_runtime::ManifestRunStepEnv;
use effigy_manifest::LoadedCatalog;
use effigy_manifest::{
    ManifestCargoEnvMatchMode, ManifestEnvEntry, ManifestEnvFileDirective, ManifestManagedRun,
    ManifestManagedRunStep, ManifestRunStepLeaf, ManifestTestSuiteTeardownPolicy,
};
use effigy_tasks::normalize_builtin_test_suite;

use super::cargo_env::resolve_manifest_cargo_env;

pub(super) struct BuiltinConfiguredSuite {
    pub(super) suite: String,
    pub(super) command: String,
    pub(super) remote_command: Option<String>,
    pub(super) remote_render_error: Option<String>,
    pub(super) platform: String,
    pub(super) env: BTreeMap<String, String>,
    pub(super) suite_env: Option<String>,
    pub(super) suite_env_files: Vec<String>,
    pub(super) setup_command: Option<String>,
    pub(super) remote_setup_command: Option<String>,
    pub(super) setup_steps: usize,
    pub(super) teardown_command: Option<String>,
    pub(super) remote_teardown_command: Option<String>,
    pub(super) teardown_steps: usize,
    pub(super) teardown_policy: ManifestTestSuiteTeardownPolicy,
    pub(super) is_default: bool,
    /// True when the managed run carries a nested effigy re-entry
    /// (`task:`/`draft:` reference). Re-entries own their routing; the
    /// owning catalog's container target must not wrap them again.
    pub(super) nested_invocation: bool,
}

pub(super) struct BuiltinTestTargetConfig {
    pub(super) configured_suites: Vec<BuiltinConfiguredSuite>,
    pub(super) default_platform: String,
    pub(super) package_manager: Option<ManifestJsPackageManager>,
    pub(super) runner_overrides: BTreeMap<String, String>,
    pub(super) cargo_env: BTreeMap<String, String>,
    pub(super) remote_cargo_env: BTreeMap<String, String>,
    pub(super) cargo_env_match: ManifestCargoEnvMatchMode,
}

pub(super) fn resolve_target_test_config(
    catalogs: &[LoadedCatalog],
    target_root: &Path,
    host_ports: Option<&dyn crate::BuiltinRuntimePorts>,
) -> Result<BuiltinTestTargetConfig, BuiltinError> {
    let catalog = catalog_for_root(catalogs, target_root);
    let default_platform = resolved_platform(
        catalog
            .and_then(|entry| entry.manifest.task_defaults.as_ref())
            .and_then(|defaults| defaults.platform.as_deref()),
    );
    let configured_suites = if let Some(entry) = catalog {
        resolve_configured_suites(entry, target_root, catalogs, host_ports, &default_platform)?
    } else {
        Vec::new()
    };
    let package_manager =
        catalog.and_then(|entry| entry.manifest.package_manager.as_ref().and_then(|pm| pm.js));
    let runner_overrides = catalog
        .and_then(|entry| entry.manifest.test.as_ref())
        .map(|test| {
            test.runners
                .iter()
                .filter_map(|(raw_runner, override_config)| {
                    override_config
                        .command()
                        .map(|command| (normalize_suite_key(raw_runner), command.to_owned()))
                })
                .collect::<BTreeMap<String, String>>()
        })
        .unwrap_or_default();
    let resolved_cargo_env = catalog.map(resolve_manifest_cargo_env);
    let (cargo_env, remote_cargo_env) = match resolved_cargo_env {
        Some(resolved) => (resolved.host, resolved.explicit),
        None => (BTreeMap::new(), BTreeMap::new()),
    };
    let cargo_env_match = catalog
        .and_then(|entry| {
            entry
                .manifest
                .test
                .as_ref()
                .map(|test| test.cargo_env_match)
        })
        .unwrap_or_default();
    Ok(BuiltinTestTargetConfig {
        configured_suites,
        default_platform,
        package_manager,
        runner_overrides,
        cargo_env,
        remote_cargo_env,
        cargo_env_match,
    })
}

fn catalog_for_root<'a>(
    catalogs: &'a [LoadedCatalog],
    target_root: &Path,
) -> Option<&'a LoadedCatalog> {
    catalogs
        .iter()
        .find(|catalog| catalog.catalog_root == target_root)
}

fn normalize_suite_key(raw: &str) -> String {
    normalize_builtin_test_suite(raw).unwrap_or(raw).to_owned()
}

fn resolve_configured_suites(
    catalog: &LoadedCatalog,
    target_root: &Path,
    catalogs: &[LoadedCatalog],
    host_ports: Option<&dyn crate::BuiltinRuntimePorts>,
    default_platform: &str,
) -> Result<Vec<BuiltinConfiguredSuite>, BuiltinError> {
    let Some(test) = catalog.manifest.test.as_ref() else {
        return Ok(Vec::new());
    };
    // A host suite in a runtime-scoped checkout receives this checkout's own
    // effective backing-service alias where its environment carries the
    // declared one, and an unpublished one refuses here, before any suite
    // starts (effigy#431, contract 005). A container-routed suite keeps the
    // declared name: its target's own network answers it.
    let host_env_aliases = match host_ports {
        Some(ports) => ports.host_suite_env_aliases(target_root)?,
        None => Vec::new(),
    };

    test.suites
        .iter()
        .map(|(raw_suite, suite)| {
            let suite_name = normalize_suite_key(raw_suite);
            let suite_ref = format!("test.suites.{suite_name}");
            let platform = resolved_platform(Some(
                suite
                    .platform()
                    .map(String::as_str)
                    .unwrap_or(default_platform),
            ));
            let mut resolved_env = resolve_run_step_env(
                &suite_ref,
                suite.env(),
                suite.env_file(),
                &catalog.manifest.env,
                target_root,
                catalogs,
                None,
                &host_env_aliases,
            )?;
            // The suite platform owns OXIDE_PLATFORM. Keep suite env and
            // env_file values for every other key, but don't let them undo
            // the placement selected around the suite lifecycle at execution.
            resolved_env.remove("OXIDE_PLATFORM");
            let (command, remote_command, command_remote_err) = render_suite_run(
                &suite_ref,
                suite,
                &resolved_env,
                &catalog.manifest.env,
                target_root,
                catalogs,
                &host_env_aliases,
            )?;
            let (setup_command, remote_setup_command, setup_remote_err) =
                render_suite_lifecycle_sequence(
                    &format!("{suite_ref}.setup"),
                    suite.setup(),
                    &resolved_env,
                    suite.env_file(),
                    &catalog.manifest.env,
                    target_root,
                    catalogs,
                    &host_env_aliases,
                )?;
            let (teardown_command, remote_teardown_command, teardown_remote_err) =
                render_suite_lifecycle_sequence(
                    &format!("{suite_ref}.teardown"),
                    suite.teardown(),
                    &resolved_env,
                    suite.env_file(),
                    &catalog.manifest.env,
                    target_root,
                    catalogs,
                    &host_env_aliases,
                )?;
            let remote_render_error = command_remote_err
                .or(setup_remote_err)
                .or(teardown_remote_err);
            Ok(BuiltinConfiguredSuite {
                suite: suite_name,
                command,
                remote_command,
                remote_render_error,
                platform,
                env: resolved_env,
                suite_env: render_suite_env_descriptor(suite.env()),
                suite_env_files: render_suite_env_files(suite.env_file()),
                setup_command,
                remote_setup_command,
                setup_steps: suite.setup().len(),
                teardown_command,
                remote_teardown_command,
                teardown_steps: suite.teardown().len(),
                teardown_policy: suite.teardown_policy(),
                is_default: suite.is_default(),
                nested_invocation: managed_run_has_nested_invocation(suite.managed_run()),
            })
        })
        .collect::<Result<Vec<BuiltinConfiguredSuite>, BuiltinError>>()
}

pub(super) fn resolved_platform(platform: Option<&str>) -> String {
    effigy_manifest::parse_platform_requirement(platform).to_string()
}

#[allow(clippy::type_complexity)]
fn render_suite_run(
    suite_ref: &str,
    suite: &effigy_manifest::ManifestTestSuite,
    suite_env: &BTreeMap<String, String>,
    env_profiles: &BTreeMap<String, effigy_manifest::ManifestEnvEntry>,
    target_root: &Path,
    catalogs: &[LoadedCatalog],
    host_env_aliases: &[effigy_managed::run_spec::HostAlias],
) -> Result<(String, Option<String>, Option<String>), BuiltinError> {
    if let Some(command) = suite.command() {
        return Ok((command.to_owned(), None, None));
    }
    let run = suite
        .managed_run()
        .expect("configured suite has a managed run");
    let empty_env = BTreeMap::new();
    let env_overrides = BTreeMap::from([("OXIDE_PLATFORM".to_owned(), None)]);
    let bundle_root = catalogs
        .iter()
        .find(|catalog| catalog.catalog_root == target_root)
        .and_then(|catalog| catalog.bundle_root.as_deref());
    let host_rendered = resolve_task_run_spec_with_env_overrides(
        run,
        RunSpecContext {
            task_name: suite_ref,
            task_env: &empty_env,
            task_env_file: None,
            env_profiles,
            args_rendered: "",
            args_raw: &[],
            repo_root: target_root,
            bundle_root,
            catalogs,
            task_scope_cwd: target_root,
            invocation_cwd: target_root,
            runtime_env_schema_override: None,
            host_env_aliases,
            depth: 0,
            resolver: &effigy_routing::resolve_task_selection,
        },
        &env_overrides,
    )?
    .command;
    let (remote_rendered, remote_err) = match resolve_remote_task_run_spec_with_env_overrides(
        run,
        RunSpecContext {
            task_name: suite_ref,
            task_env: suite_env,
            task_env_file: None,
            env_profiles,
            args_rendered: "",
            args_raw: &[],
            repo_root: target_root,
            bundle_root,
            catalogs,
            task_scope_cwd: target_root,
            invocation_cwd: target_root,
            runtime_env_schema_override: None,
            host_env_aliases,
            depth: 0,
            resolver: &effigy_routing::resolve_task_selection,
        },
        &env_overrides,
    ) {
        Ok(rendered) => (Some(rendered.command), None),
        Err(error) => (None, Some(error.to_string())),
    };
    Ok((host_rendered, remote_rendered, remote_err))
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn render_suite_lifecycle_sequence(
    owner_label: &str,
    steps: &[ManifestManagedRunStep],
    task_env: &BTreeMap<String, String>,
    task_env_file: Option<&ManifestEnvFileDirective>,
    env_profiles: &BTreeMap<String, ManifestEnvEntry>,
    target_root: &Path,
    catalogs: &[LoadedCatalog],
    host_env_aliases: &[effigy_managed::run_spec::HostAlias],
) -> Result<(Option<String>, Option<String>, Option<String>), BuiltinError> {
    if steps.is_empty() {
        return Ok((None, None, None));
    }

    let env_overrides = BTreeMap::from([("OXIDE_PLATFORM".to_owned(), None)]);
    let bundle_root = catalogs
        .iter()
        .find(|catalog| catalog.catalog_root == target_root)
        .and_then(|catalog| catalog.bundle_root.as_deref());
    let sequence_ctx = effigy_managed::run_spec::RunStepSequenceContext {
        owner_label,
        task_env,
        task_env_file,
        env_profiles,
        repo_root: target_root,
        bundle_root,
        catalogs,
        task_scope_cwd: target_root,
        runtime_env_schema_override: None,
        host_env_aliases,
        resolver: &effigy_routing::resolve_task_selection,
    };
    let rendered = render_run_step_sequence_with_env_overrides(steps, sequence_ctx, &env_overrides)
        .map_err(BuiltinError::from)?;
    let host_wrapped = wrap_command_with_env(rendered, task_env, target_root);
    let (remote_rendered, remote_err) = match render_remote_run_step_sequence_with_env_overrides(
        steps,
        sequence_ctx,
        &env_overrides,
    ) {
        Ok(remote) => (Some(remote), None),
        Err(error) => (None, Some(error.to_string())),
    };
    Ok((Some(host_wrapped), remote_rendered, remote_err))
}

fn managed_run_has_nested_invocation(run: Option<&ManifestManagedRun>) -> bool {
    let Some(run) = run else {
        return false;
    };
    match run {
        ManifestManagedRun::Command(_) => false,
        ManifestManagedRun::Sequence(steps) => steps
            .iter()
            .flat_map(ManifestManagedRunStep::leaves)
            .any(|leaf| match leaf {
                ManifestRunStepLeaf::Command(command) => command
                    .strip_prefix("task:")
                    .map(str::trim)
                    .is_some_and(|value| !value.is_empty()),
                ManifestRunStepLeaf::Step(table) => table.task.is_some(),
            }),
    }
}

fn render_suite_env_descriptor(env: Option<&ManifestRunStepEnv>) -> Option<String> {
    match env {
        Some(ManifestRunStepEnv::Profile(profile)) => Some(format!("profile:{profile}")),
        Some(ManifestRunStepEnv::Inline(entries)) => Some(format!(
            "inline:{}",
            entries.keys().cloned().collect::<Vec<String>>().join(",")
        )),
        None => None,
    }
}

fn render_suite_env_files(env_file: Option<&ManifestEnvFileDirective>) -> Vec<String> {
    match env_file {
        Some(ManifestEnvFileDirective::Single(value)) => vec![value.clone()],
        Some(ManifestEnvFileDirective::Many(values)) => values.clone(),
        None => Vec::new(),
    }
}
