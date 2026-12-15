use super::{
    bootstrap_runtime_session_context, checkout_awaiting, parse_bootstrap_entry, phase_progress,
    run_bootstrap_with_cwd, running_setup_label, starting_label, task_awaiting, BootstrapEntry,
    BootstrapProgressReporter,
};
use crate::runner::runtime_session_context::{LeaseRefreshPolicy, PublicWorkspaceCleanupOverride};
use effigy_bootstrap::{BootstrapPhase, BootstrapProgressEvent};
use effigy_cli::BootstrapArgs;
use effigy_test_support::Fixture;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bootstrap_args(
    repo_url: Option<&str>,
    path: Option<&Path>,
    branch: Option<&str>,
    no_start: bool,
    plan: bool,
    output_json: bool,
) -> BootstrapArgs {
    BootstrapArgs {
        repo_url: repo_url.map(str::to_owned),
        path: path.map(Path::to_path_buf),
        branch: branch.map(str::to_owned),
        no_start,
        seed: false,
        no_seed: false,
        ephemeral: false,
        plan,
        output_json,
    }
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("git command");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_project(root: &Path, manifest: &str) {
    std::fs::create_dir_all(root).expect("mkdir project");
    std::fs::write(root.join("effigy.toml"), manifest).expect("write manifest");
    git(root, &["init", "--quiet"]);
    git(root, &["config", "user.email", "fixture@example.test"]);
    git(root, &["config", "user.name", "Effigy Fixture"]);
    git(root, &["add", "."]);
    git(root, &["commit", "--quiet", "-m", "fixture"]);
}

fn owned_root(name: &str) -> (Fixture, PathBuf) {
    let fixture = Fixture::workspace(name).expect("owned fixture root");
    let path = fixture.path().to_path_buf();
    (fixture, path)
}

#[test]
fn bootstrap_setup_and_start_are_dispatched_as_ordinary_selectors() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-selectors-");
    let project = root.join("app");
    write_project(
        &project,
        r#"
[bootstrap]
setup = ["record-one", "record-two"]
start = "record-start"

[tasks."record-one"]
run = "printf 'one\n' >> order.txt"

[tasks."record-two"]
run = "printf 'two\n' >> order.txt"

[tasks."record-start"]
run = "printf 'start\n' >> order.txt"
"#,
    );

    let output = run_bootstrap_with_cwd(
        bootstrap_args(None, Some(&project), None, false, false, false),
        root.clone(),
    )
    .expect("bootstrap existing checkout");
    assert!(output.contains("[ok] bootstrap completed"), "{output}");
    assert!(output.contains("root repo: existing"), "{output}");
    let order = std::fs::read_to_string(project.join("order.txt")).expect("order file");
    assert_eq!(order, "one\ntwo\n");
    assert!(
        output.contains("non-interactive existing checkout"),
        "{output}"
    );
}

#[test]
fn no_start_skips_the_start_selector() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-no-start-");
    let project = root.join("app");
    write_project(
        &project,
        r#"
[bootstrap]
setup = ["record-setup"]
start = "record-start"

[tasks."record-setup"]
run = "printf 'setup\n' >> order.txt"

[tasks."record-start"]
run = "printf 'start\n' >> order.txt"
"#,
    );

    run_bootstrap_with_cwd(
        bootstrap_args(None, Some(&project), None, true, false, false),
        root.clone(),
    )
    .expect("bootstrap --no-start");
    let order = std::fs::read_to_string(project.join("order.txt")).expect("order file");
    assert_eq!(order, "setup\n");
}

#[test]
fn a_plan_renders_without_running_anything() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-plan-");
    let project = root.join("app");
    write_project(
        &project,
        r#"
[bootstrap]
setup = ["record-setup"]
start = "record-start"

[tasks."record-setup"]
run = "printf 'setup\n' >> order.txt"

[tasks."record-start"]
run = "printf 'start\n' >> order.txt"
"#,
    );

    let output = run_bootstrap_with_cwd(
        bootstrap_args(None, Some(&project), None, false, true, false),
        root.clone(),
    )
    .expect("bootstrap --plan");
    assert!(
        output.contains("[planned] bootstrap request resolved"),
        "{output}"
    );
    assert!(output.contains("setup: record-setup"), "{output}");
    assert!(
        output.contains("start: skipped (non-interactive existing checkout)"),
        "{output}"
    );
    assert!(!project.join("order.txt").exists());
}

#[test]
fn a_plan_renders_json_with_the_stable_schema() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-plan-json-");
    let project = root.join("app");
    write_project(&project, "[bootstrap]\nstart = \"dev\"\n");

    let output = run_bootstrap_with_cwd(
        bootstrap_args(None, Some(&project), None, false, true, true),
        root.clone(),
    )
    .expect("bootstrap --plan --json");
    let json: serde_json::Value = serde_json::from_str(&output).expect("plan json");
    assert_eq!(json["schema"], "effigy.bootstrap.v1");
    assert_eq!(json["phase"], "plan");
    assert_eq!(json["plan"]["start"], "dev");
}

#[test]
fn a_failing_setup_selector_fails_bootstrap() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-failing-setup-");
    let project = root.join("app");
    write_project(
        &project,
        r#"
[bootstrap]
setup = ["fails"]

[tasks.fails]
run = "exit 7"
"#,
    );

    let error = run_bootstrap_with_cwd(
        bootstrap_args(None, Some(&project), None, false, false, false),
        root.clone(),
    )
    .expect_err("failing setup");
    let message = error.to_string();
    assert!(
        message.contains("bootstrap setup task `fails` failed"),
        "{message}"
    );
    // The wrapper names the child's exit code and the next action instead of
    // only reporting that something failed.
    assert!(message.contains("exit code 7"), "{message}");
    assert!(
        message.contains("run `effigy fails` on its own"),
        "{message}"
    );
}

#[test]
fn bootstrap_start_context_forces_workspace_cleanup_and_skips_lease_refresh() {
    let setup = bootstrap_runtime_session_context(BootstrapPhase::Setup);
    assert_eq!(setup.lease_refresh_policy, LeaseRefreshPolicy::SkipRefresh);
    assert_eq!(
        setup.public_workspace_cleanup,
        PublicWorkspaceCleanupOverride::Default
    );

    let start = bootstrap_runtime_session_context(BootstrapPhase::Start);
    assert_eq!(start.lease_refresh_policy, LeaseRefreshPolicy::SkipRefresh);
    assert_eq!(
        start.public_workspace_cleanup,
        PublicWorkspaceCleanupOverride::ForceStopOnExit
    );
}

#[test]
fn bootstrap_steps_name_the_setup_and_start_selectors() {
    assert_eq!(
        running_setup_label("record-one"),
        "running setup record-one"
    );
    assert_eq!(starting_label("dev"), "starting dev");
}

#[test]
fn a_phase_frame_names_its_action_and_what_it_waits_on_as_time_passes() {
    let seconds = std::time::Duration::from_secs;
    // The producer names the selector it waits for; UI tests own elapsed formatting.
    let setup = phase_progress(
        &running_setup_label("record-one"),
        task_awaiting("record-one"),
    );
    assert_eq!(setup.frame_at(seconds(4)), "running setup record-one · 4s");
    assert!(setup
        .detailed_frame_at(seconds(4))
        .contains("`record-one` to finish"));
    // A checkout phase waits on the destination, not a selector.
    let checkout = phase_progress(
        "pulling https://example.test/app.git into app",
        checkout_awaiting(Path::new("app")),
    );
    assert_eq!(checkout.frame_at(seconds(12)), "Updating checkout · 12s");
}

fn setup_started(selector: &str) -> BootstrapProgressEvent {
    BootstrapProgressEvent::SetupTaskStarted {
        destination: PathBuf::from("app"),
        selector: selector.to_owned(),
    }
}

fn setup_finished(selector: &str) -> BootstrapProgressEvent {
    BootstrapProgressEvent::SetupTaskFinished {
        destination: PathBuf::from("app"),
        selector: selector.to_owned(),
    }
}

#[test]
fn a_setup_step_that_never_finishes_ends_with_a_cross_naming_its_selector() {
    // The engine returns its error instead of reporting the selector finished.
    let (_, lines) = effigy_ui::steps::capture_lines(|| {
        let mut reporter = BootstrapProgressReporter::new(false);
        reporter.handle(setup_started("record-one"));
        drop(reporter);
    });
    assert_eq!(lines, vec!["✗ running setup record-one failed".to_owned()]);
}

#[test]
fn a_start_step_that_never_finishes_ends_with_a_cross_naming_its_selector() {
    let (_, lines) = effigy_ui::steps::capture_lines(|| {
        let mut reporter = BootstrapProgressReporter::new(false);
        reporter.handle(BootstrapProgressEvent::StartTaskStarted {
            destination: PathBuf::from("app"),
            selector: "dev".to_owned(),
        });
        drop(reporter);
    });
    assert_eq!(lines, vec!["✗ starting dev failed".to_owned()]);
}

#[test]
fn a_seed_step_that_never_finishes_ends_with_a_cross_naming_its_selector() {
    let (_, lines) = effigy_ui::steps::capture_lines(|| {
        let mut reporter = BootstrapProgressReporter::new(false);
        reporter.handle(BootstrapProgressEvent::SeedTaskStarted {
            destination: PathBuf::from("app"),
            selector: "seed:db".to_owned(),
        });
        drop(reporter);
    });
    assert_eq!(lines, vec!["✗ running seed seed:db failed".to_owned()]);
}

#[test]
fn a_finished_setup_step_ends_with_one_tick_and_json_draws_nothing() {
    let (_, lines) = effigy_ui::steps::capture_lines(|| {
        let mut reporter = BootstrapProgressReporter::new(false);
        reporter.handle(setup_started("record-one"));
        reporter.handle(setup_finished("record-one"));
        drop(reporter);
    });
    assert_eq!(
        lines,
        vec!["✓ setup complete (record-one)".to_owned()],
        "a finished step ends once, and the drop has nothing left to fail"
    );

    let (_, json_lines) = effigy_ui::steps::capture_lines(|| {
        let mut reporter = BootstrapProgressReporter::new(true);
        reporter.handle(setup_started("record-one"));
        reporter.handle(setup_finished("record-one"));
        drop(reporter);
    });
    assert!(json_lines.is_empty(), "{json_lines:?}");
}

/// A checkout with one manifest task that takes arguments, for entries that are
/// parsed but never run.
fn parse_project(root: &Path) -> PathBuf {
    let project = root.join("app");
    write_project(
        &project,
        "[tasks.\"record-args\"]\nrun = \"printf '%s\\n' {args} >> order.txt\"\n",
    );
    project
}

#[test]
fn a_setup_entry_naming_a_manifest_task_parses_to_a_task_for_the_bootstrap_surface() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-entry-task-");
    let project = parse_project(&root);
    match parse_bootstrap_entry(&project, "record-args").expect("parse entry") {
        BootstrapEntry::Task(task) => {
            assert_eq!(task.name, "record-args");
            assert!(task.args.is_empty(), "{:?}", task.args);
        }
        other => panic!("expected a manifest task, got {other:?}"),
    }
}

#[test]
fn a_setup_entry_keeps_quoted_arguments_together_when_it_is_split() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-entry-args-");
    let project = parse_project(&root);
    match parse_bootstrap_entry(&project, "record-args 'two words' three").expect("parse entry") {
        BootstrapEntry::Task(task) => {
            assert_eq!(task.name, "record-args");
            assert_eq!(task.args, vec!["two words".to_owned(), "three".to_owned()]);
        }
        other => panic!("expected a manifest task, got {other:?}"),
    }
}

#[test]
fn a_multi_token_setup_entry_naming_a_builtin_parses_to_that_command() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-entry-builtin-");
    let project = parse_project(&root);
    match parse_bootstrap_entry(&project, "secrets init").expect("parse entry") {
        BootstrapEntry::Builtin { command, words } => {
            assert!(matches!(command, effigy_cli::Command::Secrets(_)));
            assert_eq!(words, vec!["secrets".to_owned(), "init".to_owned()]);
        }
        other => panic!("expected a built-in command, got {other:?}"),
    }
}

#[test]
fn a_setup_entry_with_an_unterminated_quote_is_refused_before_dispatch() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-entry-quote-");
    let project = parse_project(&root);
    let error =
        parse_bootstrap_entry(&project, "record-args \"two words").expect_err("unterminated quote");
    assert!(error.to_string().contains("unterminated quote"), "{error}");
}

#[test]
fn a_setup_entry_naming_a_builtin_runs_it_against_the_repo_root() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-builtin-setup-");
    let project = root.join("app");
    write_project(
        &project,
        r#"
[bootstrap]
setup = ["tasks", "record-one"]

[tasks."record-one"]
run = "printf 'one\n' >> order.txt"
"#,
    );

    // The invocation cwd is the fixture root, which has no manifest: the
    // built-in must resolve the checkout it was given, not where bootstrap ran.
    let output = run_bootstrap_with_cwd(
        bootstrap_args(None, Some(&project), None, false, false, false),
        root.clone(),
    )
    .expect("bootstrap runs a built-in setup entry");
    assert!(output.contains("[ok] bootstrap completed"), "{output}");
    let order = std::fs::read_to_string(project.join("order.txt")).expect("order file");
    assert_eq!(order, "one\n");
}

#[test]
fn an_unknown_setup_entry_fails_with_its_phase_selector_and_next_step() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-unknown-setup-");
    let project = root.join("app");
    write_project(&project, "[bootstrap]\nsetup = [\"no-such-task\"]\n");

    let error = run_bootstrap_with_cwd(
        bootstrap_args(None, Some(&project), None, false, false, false),
        root.clone(),
    )
    .expect_err("unknown setup entry");
    let message = error.to_string();
    assert!(
        message.contains("bootstrap setup task `no-such-task` failed"),
        "{message}"
    );
    assert!(message.contains("is not defined"), "{message}");
    assert!(
        message.contains("run `effigy no-such-task` on its own to see it fail"),
        "{message}"
    );
}

#[test]
fn bootstrap_phase_selection_matrix() {
    use super::phase_selection;
    assert_eq!(
        phase_selection(true, true, false, false, false),
        (true, true, None)
    );
    assert_eq!(
        phase_selection(true, false, false, false, false),
        (false, true, None)
    );
    assert_eq!(
        phase_selection(false, false, false, false, false),
        (false, false, Some("non-interactive existing checkout"))
    );
    assert_eq!(
        phase_selection(false, false, true, false, false),
        (true, false, Some("non-interactive existing checkout"))
    );
    assert_eq!(
        phase_selection(true, true, false, true, true),
        (false, false, Some("--no-start"))
    );
}

#[test]
fn ephemeral_scope_is_set_before_setup_and_plan_is_read_only() {
    let _environment = crate::contract_test_support::clean_fixture_environment();
    let (_fixture, root) = owned_root("bootstrap-ephemeral-");
    let project = root.join("app");
    write_project(
        &project,
        r#"
[bootstrap]
setup = ["check-scope"]
[tasks.check-scope]
run = "git config --local --get effigy.runtimeScope > scope.txt"
"#,
    );
    let mut args = bootstrap_args(None, Some(&project), None, true, true, false);
    args.ephemeral = true;
    let plan = run_bootstrap_with_cwd(args.clone(), root.clone()).expect("plan");
    assert!(plan.contains("runtime scope: ephemeral"));
    assert!(effigy_core::worktree_scope::resolve(&project)
        .unwrap()
        .is_none());
    args.plan = false;
    run_bootstrap_with_cwd(args, root).expect("bootstrap");
    assert_eq!(
        std::fs::read_to_string(project.join("scope.txt"))
            .unwrap()
            .trim(),
        "ephemeral"
    );
}

#[test]
fn collision_decisions_isolate_or_refuse_before_dispatch() {
    let (_fixture, root) = owned_root("bootstrap-collision-");
    let project = root.join("app");
    write_project(&project, "");
    for detail in [
        "gateway route `app.test` belongs to /other",
        "container `db` belongs to /other",
        "volume `app_db` in project `app`",
    ] {
        let error = super::collision::decide(
            &project,
            false,
            false,
            || Ok(vec![detail.to_owned()]),
            |_| panic!("non-interactive prompt"),
        );
        let message = error.unwrap_err().to_string();
        assert!(
            message.contains(detail) && message.contains("--ephemeral"),
            "{message}"
        );
        let error = super::collision::decide(
            &project,
            false,
            true,
            || Ok(vec![detail.to_owned()]),
            |_| Ok(false),
        );
        assert!(error.is_err());
        assert!(effigy_core::worktree_scope::resolve(&project)
            .unwrap()
            .is_none());
    }
    super::collision::decide(
        &project,
        false,
        true,
        || Ok(vec!["collision".into()]),
        |_| Ok(true),
    )
    .unwrap();
    assert!(effigy_core::worktree_scope::is_runtime_scoped(&project).unwrap());
    super::collision::decide(
        &project,
        true,
        true,
        || panic!("already scoped"),
        |_| panic!("already scoped"),
    )
    .unwrap();
}

#[test]
fn linked_worktree_is_already_isolated() {
    let (_fixture, root) = owned_root("bootstrap-worktree-");
    let project = root.join("app");
    write_project(&project, "");
    let linked = root.join("linked");
    git(
        &project,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    super::collision::decide(
        &linked,
        true,
        true,
        || panic!("already scoped"),
        |_| panic!("already scoped"),
    )
    .unwrap();
    assert_eq!(
        effigy_core::worktree_scope::scope_kind(&linked).unwrap(),
        Some(effigy_core::worktree_scope::ScopeKind::LinkedWorktree)
    );
}

#[test]
fn collision_owner_checks_respect_prior_records_and_checkout_labels() {
    let (_fixture, root) = owned_root("bootstrap-owner-");
    let root = root.canonicalize().unwrap();
    assert!(!super::collision::owner_is_foreign(
        &root,
        Some(root.to_str().unwrap()),
        true
    ));
    assert!(!super::collision::owner_is_foreign(&root, None, true));
    assert!(super::collision::owner_is_foreign(&root, None, false));
    assert!(super::collision::owner_is_foreign(
        &root,
        Some("/another-checkout"),
        true
    ));
}

#[derive(Default)]
struct FakeCollisionProbe {
    routes: Vec<super::collision::RouteEvidence>,
    running: bool,
    containers: Vec<super::collision::ContainerEvidence>,
    volumes: Vec<super::collision::VolumeEvidence>,
    container_reads: usize,
    volume_reads: usize,
}

impl super::collision::CollisionProbe for FakeCollisionProbe {
    fn routes(
        &mut self,
    ) -> Result<Vec<super::collision::RouteEvidence>, effigy_bootstrap::BootstrapError> {
        Ok(self.routes.clone())
    }
    fn running(&mut self) -> Result<bool, effigy_bootstrap::BootstrapError> {
        Ok(self.running)
    }
    fn containers(
        &mut self,
    ) -> Result<Vec<super::collision::ContainerEvidence>, effigy_bootstrap::BootstrapError> {
        self.container_reads += 1;
        Ok(self.containers.clone())
    }
    fn volumes(
        &mut self,
    ) -> Result<Vec<super::collision::VolumeEvidence>, effigy_bootstrap::BootstrapError> {
        self.volume_reads += 1;
        Ok(self.volumes.clone())
    }
}

fn probe_fixture(root: &Path, has_record: bool, probe: &mut FakeCollisionProbe) -> Vec<String> {
    probe_fixture_with_scope(
        root,
        super::collision::ProbeScope {
            has_record,
            ..Default::default()
        },
        probe,
    )
}

fn probe_fixture_with_scope(
    root: &Path,
    scope: super::collision::ProbeScope,
    probe: &mut FakeCollisionProbe,
) -> Vec<String> {
    super::collision::probe_environment(
        root,
        "app",
        &["app.test".into()],
        &["custom".into()],
        scope,
        probe,
    )
    .expect("probe reads succeed")
}

#[test]
fn collision_probe_skips_stopped_runtime_but_still_checks_gateway() {
    let (_fixture, root) = owned_root("bootstrap-probe-stopped-");
    let root = root.canonicalize().unwrap();
    let mut probe = FakeCollisionProbe {
        routes: vec![super::collision::RouteEvidence {
            domain: "app.test".into(),
            owner: "/other".into(),
        }],
        ..Default::default()
    };
    let found = probe_fixture(&root, false, &mut probe);
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("gateway route `app.test`"));
    assert_eq!((probe.container_reads, probe.volume_reads), (0, 0));
}

#[test]
fn collision_probe_covers_foreign_and_owning_resources() {
    use super::collision::{ContainerEvidence, RouteEvidence, VolumeEvidence};
    let (_fixture, root) = owned_root("bootstrap-probe-owners-");
    let root = root.canonicalize().unwrap();
    let own = root.to_string_lossy().into_owned();
    let mut probe = FakeCollisionProbe {
        routes: vec![RouteEvidence {
            domain: "app.test".into(),
            owner: own.clone(),
        }],
        running: true,
        containers: vec![ContainerEvidence {
            name: "app-db".into(),
            owner: Some(own),
        }],
        volumes: vec![VolumeEvidence {
            name: "app_db".into(),
            project: Some("app".into()),
        }],
        ..Default::default()
    };
    assert!(probe_fixture(&root, true, &mut probe).is_empty());
    assert_eq!((probe.container_reads, probe.volume_reads), (1, 0));
    // Same checkout after an interrupted bootstrap: its own containers prove the
    // project belongs here, so its volumes are not foreign collisions.
    assert!(probe_fixture(&root, false, &mut probe).is_empty());
    assert_eq!((probe.container_reads, probe.volume_reads), (2, 0));
    probe.containers[0].owner = Some("/other".into());
    probe.volumes[0].project = Some("app_admin".into());
    let found = probe_fixture(&root, false, &mut probe);
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("container `app-db`") && found[0].contains("/other"));
    probe.volumes[0].project = None;
    assert_eq!(probe_fixture(&root, false, &mut probe).len(), 2);
}

#[test]
fn detected_collision_flows_through_prompt_and_already_ephemeral_is_a_noop() {
    let (_fixture, root) = owned_root("bootstrap-probe-decision-");
    let project = root.join("app");
    write_project(&project, "");
    let canonical = project.canonicalize().unwrap();
    let mut probe = FakeCollisionProbe {
        routes: vec![super::collision::RouteEvidence {
            domain: "app.test".into(),
            owner: "/other".into(),
        }],
        ..Default::default()
    };
    super::collision::decide(
        &project,
        false,
        true,
        || Ok(probe_fixture(&canonical, false, &mut probe)),
        |found| {
            assert!(found[0].contains("app.test"));
            Ok(true)
        },
    )
    .unwrap();
    assert!(effigy_core::worktree_scope::is_runtime_scoped(&project).unwrap());
    super::collision::decide(
        &project,
        false,
        true,
        || panic!("already ephemeral must not probe"),
        |_| panic!("already ephemeral must not prompt"),
    )
    .unwrap();
}

#[test]
fn probed_collision_is_refused_without_confirmation() {
    use super::collision::{ContainerEvidence, VolumeEvidence};
    let (_fixture, root) = owned_root("bootstrap-probe-refusal-");
    let project = root.join("app");
    write_project(&project, "");
    let canonical = project.canonicalize().unwrap();
    for interactive in [true, false] {
        let mut probe = FakeCollisionProbe {
            running: true,
            containers: vec![ContainerEvidence {
                name: "db".into(),
                owner: Some("/other".into()),
            }],
            volumes: vec![VolumeEvidence {
                name: "app_db".into(),
                project: Some("app".into()),
            }],
            ..Default::default()
        };
        let error = super::collision::decide(
            &project,
            false,
            interactive,
            || Ok(probe_fixture(&canonical, false, &mut probe)),
            |_| Ok(false),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("container `db`")
                && error.contains("volume `app_db`")
                && error.contains("--ephemeral"),
            "{error}"
        );
        assert!(effigy_core::worktree_scope::resolve(&project)
            .unwrap()
            .is_none());
    }
}

#[test]
fn interrupted_bootstrap_rerun_with_own_containers_ignores_project_volumes() {
    use super::collision::{ContainerEvidence, VolumeEvidence};
    let (_fixture, root) = owned_root("bootstrap-rerun-own-containers-");
    let root = root.canonicalize().unwrap();
    let own = root.to_string_lossy().into_owned();
    let mut probe = FakeCollisionProbe {
        running: true,
        containers: vec![ContainerEvidence {
            name: "app-db".into(),
            owner: Some(own),
        }],
        volumes: vec![VolumeEvidence {
            name: "app_db".into(),
            project: Some("app".into()),
        }],
        ..Default::default()
    };
    let found = probe_fixture(&root, false, &mut probe);
    assert!(found.is_empty(), "{found:?}");
    assert_eq!(probe.volume_reads, 0);
}

#[test]
fn interrupted_bootstrap_rerun_with_checkout_token_ignores_project_volumes() {
    use super::collision::{ProbeScope, VolumeEvidence};
    let (_fixture, root) = owned_root("bootstrap-rerun-token-");
    let root = root.canonicalize().unwrap();
    let scope = ProbeScope {
        has_record: false,
        has_checkout_token: true,
    };
    let mut probe = FakeCollisionProbe {
        running: true,
        volumes: vec![VolumeEvidence {
            name: "app_db".into(),
            project: Some("app".into()),
        }],
        ..Default::default()
    };
    let found = probe_fixture_with_scope(&root, scope, &mut probe);
    assert!(found.is_empty(), "{found:?}");
    probe.running = false;
    let found = probe_fixture_with_scope(&root, scope, &mut probe);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn second_checkout_with_existing_volumes_still_collides_and_offers_ephemeral() {
    use super::collision::VolumeEvidence;
    let (_fixture, root) = owned_root("bootstrap-second-checkout-");
    let project = root.join("app");
    write_project(&project, "");
    let canonical = project.canonicalize().unwrap();
    let volumes = vec![VolumeEvidence {
        name: "app_db".into(),
        project: Some("app".into()),
    }];
    let mut probe = FakeCollisionProbe {
        running: true,
        volumes: volumes.clone(),
        ..Default::default()
    };
    let error = super::collision::decide(
        &project,
        false,
        false,
        || Ok(probe_fixture(&canonical, false, &mut probe)),
        |_| panic!("non-interactive prompt"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("volume `app_db`") && error.contains("--ephemeral"),
        "{error}"
    );
    let mut probe = FakeCollisionProbe {
        running: true,
        volumes,
        ..Default::default()
    };
    super::collision::decide(
        &project,
        false,
        true,
        || Ok(probe_fixture(&canonical, false, &mut probe)),
        |found| {
            assert!(found[0].contains("volume `app_db`"));
            Ok(true)
        },
    )
    .expect("ephemeral mode is offered");
    assert!(effigy_core::worktree_scope::is_runtime_scoped(&project).unwrap());
}

#[test]
fn checkout_token_does_not_mask_foreign_containers_or_routes() {
    use super::collision::{ContainerEvidence, ProbeScope, RouteEvidence, VolumeEvidence};
    let (_fixture, root) = owned_root("bootstrap-token-foreign-");
    let root = root.canonicalize().unwrap();
    let scope = ProbeScope {
        has_record: false,
        has_checkout_token: true,
    };
    let mut probe = FakeCollisionProbe {
        running: true,
        containers: vec![ContainerEvidence {
            name: "app-db".into(),
            owner: Some("/another-checkout".into()),
        }],
        volumes: vec![VolumeEvidence {
            name: "app_db".into(),
            project: Some("app".into()),
        }],
        ..Default::default()
    };
    let found = probe_fixture_with_scope(&root, scope, &mut probe);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().any(|item| item.contains("container `app-db`")));
    assert!(found.iter().any(|item| item.contains("volume `app_db`")));
    probe.containers.clear();
    probe.volumes.clear();
    probe.routes = vec![RouteEvidence {
        domain: "app.test".into(),
        owner: "/another-checkout".into(),
    }];
    let found = probe_fixture_with_scope(&root, scope, &mut probe);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("gateway route `app.test`"));
}

#[test]
fn owning_checkout_bootstrap_decision_does_not_prompt() {
    use super::collision::{ContainerEvidence, RouteEvidence, VolumeEvidence};
    let (_fixture, root) = owned_root("bootstrap-owner-rerun-");
    let project = root.join("app");
    write_project(&project, "");
    let canonical = project.canonicalize().unwrap();
    let owner = canonical.to_string_lossy().into_owned();
    let mut probe = FakeCollisionProbe {
        running: true,
        routes: vec![RouteEvidence {
            domain: "app.test".into(),
            owner: owner.clone(),
        }],
        containers: vec![ContainerEvidence {
            name: "app-db".into(),
            owner: Some(owner),
        }],
        volumes: vec![VolumeEvidence {
            name: "app_db".into(),
            project: Some("app".into()),
        }],
        ..Default::default()
    };
    super::collision::decide(
        &project,
        false,
        true,
        || Ok(probe_fixture(&canonical, true, &mut probe)),
        |_| panic!("owning checkout must not prompt"),
    )
    .expect("owning checkout proceeds");
    assert_eq!(probe.volume_reads, 0);
    assert!(effigy_core::worktree_scope::resolve(&project)
        .unwrap()
        .is_none());
}
