//! Proofs for the checkpointed release Run (contract 054 §3, §5, §7).
//!
//! Every fixture is a whole project root inside its own `mktemp -d`-style
//! temporary directory, with its own bare remote and its own `HOME`. Nothing
//! here touches a real project, GitHub, a registry or the operator's state.
//!
//! A stop at a checkpoint is produced with `--to <stage>`: it leaves exactly
//! the durable state a crash at that boundary leaves — the record and its
//! kernel checkpoint pointer, with the remaining stages unrun — and the next
//! invocation settles the previous kernel Run before continuing. A crash
//! *between* an irreversible effect and its journal record is proven
//! separately, by an ambiguous tag push that really happened and was not
//! recorded.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use super::kernel::read_release_observation;
use super::*;

// ---------------------------------------------------------------------------
// fixtures
// ---------------------------------------------------------------------------

// Read only the report already returned by live stop. Never reinventory or
// print observation payloads. Nextest retains this before TempDir cleanup.
pub(super) fn trace_settlement(
    label: &str,
    operation: &str,
    report: &effigy_kernel::custody::StopReport,
    action: &str,
    checkpoint: &str,
    outcome: &str,
) {
    eprintln!(
        "{}",
        settlement_trace_line(label, operation, report, action, checkpoint, outcome)
    );
    for reason in &report.residue {
        eprintln!("release settlement residue: {}", settlement_reason(reason));
    }
}

fn known_category(value: &str, known: &[&'static str]) -> &'static str {
    known
        .iter()
        .copied()
        .find(|item| *item == value)
        .unwrap_or("other")
}

fn settlement_trace_line(
    label: &str,
    operation: &str,
    report: &effigy_kernel::custody::StopReport,
    action: &str,
    checkpoint: &str,
    outcome: &str,
) -> String {
    use effigy_kernel::{custody::CaptureState, observe::Observed};
    let label = known_category(label, &["release git"]);
    let operation = known_category(
        operation,
        &["commit", "add", "push", "reset", "restore", "other"],
    );
    let action = known_category(action, &["run", "resume", "other", "unspecified"]);
    let checkpoint = known_category(
        checkpoint,
        &[
            "full",
            "validate",
            "pre-gates",
            "prepare",
            "certify",
            "publish",
            "verify",
            "closeout",
            "unspecified",
        ],
    );
    let outcome = known_category(outcome, &["refused", "settled"]);
    let group = match &report.group {
        Observed::Verified(..) => "verified",
        Observed::Absent(_) => "absent",
        Observed::Unknown(reason) => settlement_reason(reason),
    };
    let capture = match report.capture {
        CaptureState::Complete => "complete",
        CaptureState::Truncated(_) => "truncated",
    };
    let leader = match &report.leader {
        Observed::Verified(..) => "verified",
        Observed::Absent(_) => "absent",
        Observed::Unknown(reason) => settlement_reason(reason),
    };
    format!(
        "release settlement: action={action}; checkpoint={checkpoint}; label={label}; operation={operation}; leader={leader}; group={group}; capture={capture}; residue={}; outcome={outcome}",
        report.residue.len()
    )
}

fn settlement_reason(reason: &effigy_kernel::observe::UnknownReason) -> &'static str {
    super::effects::reason_category(reason)
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    remote: PathBuf,
    _directory: tempfile::TempDir,
}

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn write(root: &Path, relative: &str, contents: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create fixture directory");
    }
    std::fs::write(&path, contents).expect("write fixture file");
}

fn commit_all(root: &Path, message: &str) {
    git(root, &["add", "."]);
    git(root, &["commit", "-m", message]);
}

fn init_repo(root: &Path) {
    git(root, &["init", "-b", "main"]);
    let config_path = root.join(".git/config");
    let mut config = std::fs::read_to_string(&config_path).expect("read .git/config");
    config.push_str(
        "[user]\n\temail = release-tests@example.com\n\tname = Release Tests\n[commit]\n\tgpgsign = false\n",
    );
    std::fs::write(&config_path, config).expect("write .git/config");
}

/// A whole project root, its bare remote and its private HOME.
fn fixture(label: &str) -> Fixture {
    let directory = tempfile::Builder::new()
        .prefix(&format!("effigy-release-run-{label}-"))
        .tempdir()
        .expect("fixture directory");
    let root = directory.path().join("project");
    let home = directory.path().join("home");
    let remote = directory.path().join("remote.git");
    std::fs::create_dir_all(&root).expect("project");
    std::fs::create_dir_all(&home).expect("home");
    init_repo(&root);
    let status = Command::new("git")
        .args(["init", "--bare"])
        .arg(&remote)
        .status()
        .expect("bare remote");
    assert!(status.success(), "bare remote init");
    git(
        &root,
        &["remote", "add", "origin", &remote.display().to_string()],
    );
    Fixture {
        root,
        home,
        remote,
        _directory: directory,
    }
}

fn commit_and_push(fixture: &Fixture) {
    commit_all(&fixture.root, "fixture");
    git(&fixture.root, &["push", "-u", "origin", "main"]);
}

const CHANGELOG: &str = "# Changelog\n\n## [Unreleased]\n\n### Added\n- A release Run.\n\n## [0.2.4] - 2026-10-01\n\n### Fixed\n- A previous release.\n";

const PACKAGE_CHANGELOG: &str = "# Changelog\n\n## [Unreleased]\n\n### Added\n- A release Run.\n\n## [1.0.0] - 2026-10-01\n\n### Fixed\n- A previous release.\n";

fn single_identity_project(fixture: &Fixture) {
    write(
        &fixture.root,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.2.4\"\nedition = \"2021\"\n",
    );
    write(&fixture.root, "CHANGELOG.md", CHANGELOG);
    write(&fixture.root, "effigy.toml", SINGLE_IDENTITY_MANIFEST);
    write(&fixture.root, ".gitignore", "dist/\n");
    write(&fixture.root, "gates/pre.sh", "#!/bin/sh\necho pre\n");
    write(
        &fixture.root,
        "gates/certify.sh",
        "#!/bin/sh\nset -e\ngrep -q 'version = \"0.2.5\"' Cargo.toml\necho certified\n",
    );
    commit_and_push(fixture);
}

const SINGLE_IDENTITY_MANIFEST: &str = r#"[release]
changelog = "CHANGELOG.md"

[release.identities.app]
version-file = "Cargo.toml"
version-path = "package.version"
tag-format = "v{version}"

[release.gates]
pre = { command = "sh gates/pre.sh", stage = "pre" }
certify-version = "sh gates/certify.sh"

[release.artifacts]
app = { task = "release:pack", path = "dist/app-*.tgz" }

[release.targets.tags]
kind = "tag"
"#;

fn two_identity_project(fixture: &Fixture) {
    write(
        &fixture.root,
        "packages/core/package.json",
        "{\n  \"name\": \"core\",\n  \"version\": \"1.0.0\"\n}\n",
    );
    write(
        &fixture.root,
        "packages/react/package.json",
        "{\n  \"name\": \"react\",\n  \"version\": \"1.0.0\"\n}\n",
    );
    write(&fixture.root, "CHANGELOG.md", PACKAGE_CHANGELOG);
    write(
        &fixture.root,
        "effigy.toml",
        r#"[release]
changelog = "CHANGELOG.md"

[release.identities.core]
version-file = "packages/core/package.json"
tag-format = "core-v{version}"

[release.identities.react]
version-file = "packages/react/package.json"
tag-format = "react-v{version}"
follows = "core"

[release.targets.tags]
kind = "tag"
"#,
    );
    write(&fixture.root, ".gitignore", "dist/\n");
    commit_and_push(fixture);
}

// ---------------------------------------------------------------------------
// the kernel helper the Run re-execs
// ---------------------------------------------------------------------------

/// The kernel helper binary the release Run re-execs for process custody.
///
/// Custody re-execs the binary the startup path names as its sentinel and
/// supervisor (`__kernel-sentinel`, `__kernel-supervise`; contract 052 §5.7),
/// so the tests
/// supply `kernel-custody-fixture` instead of the libtest binary. The selector
/// `test:release:runtime-storage` builds it and exports
/// `EFFIGY_KERNEL_CUSTODY_FIXTURE`; an ordinary `effigy test` run prepares it
/// through `effigy-kernel`'s `tests/fixture_binary.rs`, so it is either beside
/// the Cargo profile directory or, when Oxide uplifts final binaries to the
/// workspace (Oxide #106), in `target/<profile>/`.
fn custody_fixture_path() -> &'static Path {
    static FIXTURE_PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    FIXTURE_PATH
        .get_or_init(|| {
            let executable = std::env::current_exe().expect("test executable");
            let candidates = std::env::var_os("EFFIGY_KERNEL_CUSTODY_FIXTURE")
                .map(PathBuf::from)
                .into_iter()
                .chain(custody_fixture_candidates(
                    &executable,
                    std::env::var_os("CARGO_TARGET_DIR")
                        .map(PathBuf::from)
                        .into_iter()
                        .chain([Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target")]),
                    effigy_core::effigy_invocation::CARGO_PROFILE,
                ))
                .collect::<Vec<_>>();
            candidates
                .iter()
                .find(|candidate| candidate.is_file())
                .cloned()
                .unwrap_or_else(|| {
                    panic!(
                        "`kernel-custody-fixture` is missing, and the release Run re-execs it for process \
                         custody. `effigy test` prepares it; `effigy test:release:runtime-storage` builds it \
                         and names it. Looked for: {}",
                        candidates
                            .iter()
                            .map(|candidate| candidate.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                })
        })
        .as_path()
}

fn custody_fixture() -> effigy_kernel::supervise::Executable {
    let candidate = custody_fixture_path();
    effigy_kernel::supervise::Executable::capture(candidate)
        .unwrap_or_else(|error| panic!("capture `{}`: {error}", candidate.display()))
}

/// Isolate Cargo for a release test after caching `kernel-custody-fixture`,
/// which Oxide locates via `CARGO_TARGET_DIR`.
fn isolate_cargo_env(cargo_home_root: &Path) -> effigy_test_support::env::ScopedEnv {
    let _ = custody_fixture_path();
    effigy_test_support::env::ScopedEnv::set_optional(
        &effigy_test_support::cargo::isolated_env_entries(
            &effigy_test_support::cargo::fixture_cargo_home(cargo_home_root),
        ),
    )
}

fn custody_fixture_candidates(
    executable: &Path,
    target_dirs: impl IntoIterator<Item = PathBuf>,
    profile: &str,
) -> Vec<PathBuf> {
    let profile_dir = effigy_core::effigy_invocation::cargo_profile_dir(executable);
    target_dirs
        .into_iter()
        .map(|target| target.join(profile).join("kernel-custody-fixture"))
        .chain(profile_dir.map(|dir| dir.join("kernel-custody-fixture")))
        .collect()
}

#[test]
fn custody_fixture_candidates_cover_cargo_build_unit_layout() {
    let fixture = tempfile::tempdir().expect("fixture");
    let profile = effigy_core::effigy_invocation::CARGO_PROFILE;
    let executable = fixture
        .path()
        .join(profile)
        .join("build/effigy-release/0123456789abcdef/out/release-test");
    std::fs::create_dir_all(executable.parent().expect("unit directory"))
        .expect("create unit directory");
    std::fs::write(&executable, "test harness").expect("write harness");

    let target = fixture.path().join("workspace-target");
    let binary = target.join(profile).join("kernel-custody-fixture");
    std::fs::create_dir_all(binary.parent().expect("profile directory"))
        .expect("create profile directory");
    std::fs::write(&binary, "fixture").expect("write fixture");

    assert_eq!(
        custody_fixture_candidates(&executable, [target], profile)
            .into_iter()
            .find(|candidate| candidate.is_file()),
        Some(binary)
    );
}

// ---------------------------------------------------------------------------
// the effects a test drives
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct TestEffects {
    inner: GitEffects,
    pushes: Vec<String>,
    commit_pushes: Vec<String>,
    push_attempts: usize,
    /// Push this attempt for real, then report `Unknown`: a crash between the
    /// effect and its record.
    ambiguous_push_on: Option<usize>,
    /// Report `Unknown` on this attempt without pushing at all.
    failed_push_on: Option<usize>,
    /// Fail this task name, so a certify or verify task fails closed.
    fail_task: Option<String>,
    /// Fail to start this task name, so the release cannot learn its outcome.
    fail_task_start: Option<String>,
    /// Fail the prepare commit, so the rollback runs.
    fail_commit: bool,
    /// Fail the closeout commit push before it reaches the remote.
    fail_commit_push: bool,
    /// Print this on stdout for a `task` identity.
    task_stdout: String,
    tasks: Vec<String>,
    /// The `effigy.release.output.v1` document each task writes, by task name.
    task_outputs: BTreeMap<String, String>,
    /// Every input document a task was given, in invocation order.
    inputs: Vec<serde_json::Value>,
    /// Every output document a task wrote, in invocation order.
    outputs: Vec<String>,
    /// What an artifact task builds, relative to the release root.
    artifact_path: Option<String>,
    artifact_contents: Vec<u8>,
}

impl TestEffects {
    fn new(root: &Path) -> Self {
        let mut inner = GitEffects::with_executable(root, custody_fixture());
        // Refusal tracing is the TestEffects default so a checkpoint-resume
        // Git StopReport keeps its categories after TempDir cleanup. Named
        // full-run proofs still opt into every-stop traces.
        inner.trace_refusals = true;
        Self {
            inner,
            pushes: Vec::new(),
            commit_pushes: Vec::new(),
            push_attempts: 0,
            ambiguous_push_on: None,
            failed_push_on: None,
            fail_task: None,
            fail_task_start: None,
            fail_commit: false,
            fail_commit_push: false,
            task_stdout: "identity-from-task\n".to_owned(),
            tasks: Vec::new(),
            task_outputs: BTreeMap::new(),
            inputs: Vec::new(),
            outputs: Vec::new(),
            artifact_path: None,
            artifact_contents: b"certified artifact".to_vec(),
        }
    }

    fn bind_invocation(&mut self, action: &ReleaseAction, to: Option<ReleaseStage>) {
        self.inner.diagnostic_action = match action {
            ReleaseAction::Run | ReleaseAction::AfterFailed { .. } => "run",
            ReleaseAction::Resume { .. } => "resume",
            ReleaseAction::Approve { .. } | ReleaseAction::Decide { .. } => "other",
        };
        if let Some(stage) = to {
            self.inner.diagnostic_checkpoint = stage.label();
        } else if matches!(action, ReleaseAction::Run) {
            self.inner.diagnostic_checkpoint = "full";
        }
    }
}

impl ReleaseEffects for TestEffects {
    fn current_branch(&mut self, run: &mut Run<'_>) -> Result<String, ReleaseError> {
        self.inner.current_branch(run)
    }

    fn head_commit(&mut self, run: &mut Run<'_>) -> Result<String, ReleaseError> {
        self.inner.head_commit(run)
    }

    fn working_tree_clean(&mut self, run: &mut Run<'_>) -> Result<bool, ReleaseError> {
        self.inner.working_tree_clean(run)
    }

    fn is_ancestor(
        &mut self,
        run: &mut Run<'_>,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, ReleaseError> {
        self.inner.is_ancestor(run, ancestor, descendant)
    }

    fn matching_annotated_tag(
        &mut self,
        run: &mut Run<'_>,
        tag: &str,
        candidate: &str,
    ) -> Result<String, ReleaseError> {
        self.inner.matching_annotated_tag(run, tag, candidate)
    }

    fn local_tag_commit(
        &mut self,
        run: &mut Run<'_>,
        tag: &str,
    ) -> Result<Option<String>, ReleaseError> {
        self.inner.local_tag_commit(run, tag)
    }

    fn remote_tag_commit(
        &mut self,
        run: &mut Run<'_>,
        tag: &str,
    ) -> Result<Option<String>, ReleaseError> {
        self.inner.remote_tag_commit(run, tag)
    }

    fn create_annotated_tag(
        &mut self,
        run: &mut Run<'_>,
        tag: &str,
        commit: &str,
        message: &str,
    ) -> Result<(), ReleaseError> {
        self.inner.create_annotated_tag(run, tag, commit, message)
    }

    fn push_tag(&mut self, run: &mut Run<'_>, tag: &str) -> Result<(), ReleaseError> {
        self.push_attempts += 1;
        if self.failed_push_on == Some(self.push_attempts) {
            return Err(ReleaseError::TaskInvocation(format!(
                "simulated unknown push of `{tag}`"
            )));
        }
        self.inner.push_tag(run, tag)?;
        self.pushes.push(tag.to_owned());
        if self.ambiguous_push_on == Some(self.push_attempts) {
            return Err(ReleaseError::TaskInvocation(format!(
                "simulated interrupted push of `{tag}`"
            )));
        }
        Ok(())
    }

    fn push_commit(
        &mut self,
        run: &mut Run<'_>,
        commit: &str,
        branch: &str,
    ) -> Result<(), ReleaseError> {
        if self.fail_commit_push {
            return Err(ReleaseError::TaskInvocation(
                "simulated closeout push failure".to_owned(),
            ));
        }
        self.inner.push_commit(run, commit, branch)?;
        self.commit_pushes.push(commit.to_owned());
        Ok(())
    }

    fn commit_paths(
        &mut self,
        run: &mut Run<'_>,
        paths: &[PathBuf],
        message: &str,
    ) -> Result<String, ReleaseError> {
        if self.fail_commit {
            return Err(ReleaseError::TaskInvocation(
                "simulated prepare commit failure".to_owned(),
            ));
        }
        self.inner.commit_paths(run, paths, message)
    }

    fn discard_staged(&mut self, run: &mut Run<'_>, paths: &[PathBuf]) -> Result<(), ReleaseError> {
        self.inner.discard_staged(run, paths)
    }

    fn run_task(
        &mut self,
        _run: &mut Run<'_>,
        request: &TaskRequest,
    ) -> Result<TaskResponse, ReleaseError> {
        self.tasks.push(request.task.clone());
        let input = std::fs::read_to_string(&request.input_path).expect("release task input");
        self.inputs.push(
            serde_json::from_str(&input).unwrap_or_else(|error| panic!("input json: {error}")),
        );
        if self.fail_task_start.as_deref() == Some(request.task.as_str()) {
            return Err(ReleaseError::TaskInvocation(format!(
                "simulated start failure for `{}`",
                request.task
            )));
        }
        if self.fail_task.as_deref() == Some(request.task.as_str()) {
            return Ok(TaskResponse {
                stdout: String::new(),
                stderr: "simulated task failure".to_owned(),
                success: false,
            });
        }
        if let Some(relative) = &self.artifact_path {
            let path = request.cwd.join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("artifact directory");
            }
            std::fs::write(&path, &self.artifact_contents).expect("artifact contents");
        }
        if let Some(output) = self.task_outputs.get(&request.task) {
            std::fs::write(&request.output_path, output).expect("release task output");
            self.outputs.push(output.clone());
        }
        Ok(TaskResponse {
            stdout: self.task_stdout.trim_end().to_owned(),
            stderr: String::new(),
            success: true,
        })
    }

    fn operator(&mut self, _run: &mut Run<'_>) -> Option<String> {
        Some("release tests".to_owned())
    }
}

fn request(
    fixture: &Fixture,
    action: ReleaseAction,
    to: Option<ReleaseStage>,
) -> ReleaseRunRequest {
    ReleaseRunRequest {
        repo_root: fixture.root.clone(),
        home: fixture.home.clone(),
        action,
        to,
        version_override: None,
        identities: Vec::new(),
    }
}

fn run(
    fixture: &Fixture,
    effects: &mut TestEffects,
    action: ReleaseAction,
    to: Option<ReleaseStage>,
) -> ReleaseRunOutcome {
    effects.bind_invocation(&action, to);
    run_release(&request(fixture, action, to), effects).expect("release invocation")
}

fn current_record(fixture: &Fixture) -> ReleaseRecord {
    read_release_record(&fixture.home, &fixture.root)
        .expect("read release state")
        .expect("a release record")
}

fn resume(fixture: &Fixture, effects: &mut TestEffects) -> ReleaseRunOutcome {
    let id = current_record(fixture).release_id;
    run(fixture, effects, ReleaseAction::Resume { run: id }, None)
}

fn remote_tags(fixture: &Fixture) -> BTreeMap<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(&fixture.remote)
        .args([
            "for-each-ref",
            "--format=%(refname:short) %(*objectname)",
            "refs/tags",
        ])
        .output()
        .expect("list remote tags");
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.to_owned(), fields.next()?.to_owned()))
        })
        .collect()
}

fn artifact_digests(outcome: &ReleaseRunOutcome) -> Vec<(String, String)> {
    let mut digests = Vec::new();
    for artifact in &outcome.record.artifacts {
        for file in &artifact.files {
            digests.push((artifact.name.clone(), file.sha256.clone()));
        }
    }
    digests
}

/// Compile one of the shipped release protocol schema documents.
fn shipped_schema(schema: &str) -> effigy_json_schema::CompiledSchema {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/knowledge/contracts/payload-schemas")
        .join(format!("{schema}.json"));
    let document: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display())),
    )
    .expect("parse shipped schema");
    effigy_json_schema::CompiledSchema::compile(&document).expect("compile shipped schema")
}

// ---------------------------------------------------------------------------
// proofs
// ---------------------------------------------------------------------------

#[test]
fn a_full_run_prepares_certifies_publishes_and_writes_a_receipt() {
    let fixture = fixture("full");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.inner.trace_settlement = true;
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    assert!(fixture.root.join(".effigy/state/kernel.db").is_file());
    assert!(!fixture.home.join(".effigy/state/kernel.db").exists());
    assert!(!fixture.home.join(".effigy/state/machine.db").exists());

    assert!(
        outcome.succeeded(),
        "run failed: {:?}",
        outcome.record.errors
    );
    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);
    assert_eq!(outcome.record.stage, "closeout");
    assert_eq!(
        outcome
            .record
            .checkpoints
            .iter()
            .map(|checkpoint| checkpoint.stage.as_str())
            .collect::<Vec<_>>(),
        [
            "validate",
            "pre-gates",
            "prepare",
            "certify",
            "publish",
            "verify",
            "closeout"
        ]
    );

    // Prepare wrote the version and the changelog and committed them.
    let cargo = std::fs::read_to_string(fixture.root.join("Cargo.toml")).expect("Cargo.toml");
    assert!(cargo.contains("version = \"0.2.5\""), "{cargo}");
    let changelog =
        std::fs::read_to_string(fixture.root.join("CHANGELOG.md")).expect("CHANGELOG.md");
    assert!(changelog.contains("## [0.2.5]"), "{changelog}");
    assert!(changelog.contains("## [Unreleased]"), "{changelog}");
    let candidate = outcome
        .record
        .candidate_commit
        .clone()
        .expect("candidate commit");
    assert_eq!(git(&fixture.root, &["rev-parse", "HEAD"]), candidate);
    assert_eq!(git(&fixture.root, &["status", "--porcelain"]), "");

    // Certify ran both gate stages and the artifact task, and recorded digests.
    assert_eq!(
        outcome
            .record
            .gates
            .iter()
            .map(|gate| (gate.stage.as_str(), gate.name.as_str(), gate.passed))
            .collect::<Vec<_>>(),
        [
            ("pre-gates", "pre", true),
            ("certify", "certify-version", true)
        ]
    );
    assert_eq!(outcome.record.artifacts.len(), 1);
    assert_eq!(outcome.record.artifacts[0].files.len(), 1);
    assert!(Path::new(&outcome.record.artifacts[0].files[0].path).exists());
    assert_eq!(
        outcome.record.artifacts[0].files[0].sha256,
        sha256_bytes(b"certified artifact")
    );

    // Publish pushed the annotated tag at the candidate commit.
    let tags = remote_tags(&fixture);
    assert_eq!(tags.get("v0.2.5"), Some(&candidate));
    assert_eq!(effects.pushes, vec!["v0.2.5".to_owned()]);
    assert_eq!(
        outcome.record.target("tags").expect("tag target").state,
        RecordTargetState::Published
    );

    // Closeout pushed the release commit and wrote the receipt.
    assert_eq!(effects.commit_pushes, vec![candidate.clone()]);
    let remote_head = git(&fixture.remote, &["rev-parse", "main"]);
    assert_eq!(remote_head, candidate);
    let receipt = std::fs::read_to_string(&outcome.receipt_path).expect("receipt");
    let receipt: serde_json::Value = serde_json::from_str(&receipt).expect("receipt json");
    assert_eq!(receipt["schema"], RELEASE_RECEIPT_SCHEMA);
    assert_eq!(receipt["published"], true);
    assert_eq!(receipt["candidate"]["commit"], candidate.as_str());
    assert_eq!(
        receipt["candidate"]["artifacts"][0]["files"][0]["sha256"],
        sha256_bytes(b"certified artifact").as_str()
    );
}

/// Asserts the on-disk receipt equals what `release receipt --json` prints.
/// The printed side goes through `release_receipt_for_run`, the function the
/// CLI calls, and reads the record from disk. Returns the parsed file.
fn assert_receipt_file_matches_command(
    fixture: &Fixture,
    receipt_path: &Path,
) -> serde_json::Value {
    let file = std::fs::read_to_string(receipt_path).expect("receipt file");
    let file: serde_json::Value = serde_json::from_str(&file).expect("receipt json");
    let receipt = release_receipt_for_run(&fixture.home, &fixture.root, None).expect("receipt");
    let command: serde_json::Value =
        serde_json::from_str(&render_release_receipt_json(&receipt)).expect("command json");
    assert_eq!(
        file, command,
        "receipt.json must match `release receipt --json`"
    );
    file
}

#[test]
fn the_receipt_file_matches_the_receipt_command_after_closeout() {
    let fixture = fixture("receipt-complete");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert!(
        outcome.succeeded(),
        "run failed: {:?}",
        outcome.record.errors
    );

    let file = assert_receipt_file_matches_command(&fixture, &outcome.receipt_path);
    assert_eq!(
        file["release"]["status"],
        ReleaseRunStatus::Complete.label()
    );
    assert_eq!(file["checkpoints"].as_array().map(Vec::len), Some(7));
    assert_eq!(file["checkpoints"][6]["stage"], "closeout");
}

#[test]
fn a_paused_run_keeps_a_non_complete_receipt_until_it_completes() {
    let fixture = fixture("receipt-paused");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());

    let paused = run(
        &fixture,
        &mut effects,
        ReleaseAction::Run,
        Some(ReleaseStage::PreGates),
    );
    assert!(paused.succeeded(), "run failed: {:?}", paused.record.errors);
    let file = assert_receipt_file_matches_command(&fixture, &paused.receipt_path);
    assert_eq!(file["release"]["status"], ReleaseRunStatus::Paused.label());
    assert_eq!(file["checkpoints"].as_array().map(Vec::len), Some(2));

    let completed = resume(&fixture, &mut effects);
    assert!(
        completed.succeeded(),
        "resume failed: {:?}",
        completed.record.errors
    );
    let file = assert_receipt_file_matches_command(&fixture, &completed.receipt_path);
    assert_eq!(
        file["release"]["status"],
        ReleaseRunStatus::Complete.label()
    );

    // A completed Run's re-read is idempotent: nothing rewrites the receipt.
    let before = std::fs::read(&completed.receipt_path).expect("receipt");
    let again = resume(&fixture, &mut effects);
    assert!(
        again.succeeded(),
        "re-read failed: {:?}",
        again.record.errors
    );
    assert_eq!(std::fs::read(&again.receipt_path).expect("receipt"), before);
}

#[test]
fn a_failed_closeout_never_writes_a_complete_receipt() {
    let fixture = fixture("receipt-failed-closeout");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects.fail_commit_push = true;

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert!(!outcome.succeeded());
    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);

    let file = assert_receipt_file_matches_command(&fixture, &outcome.receipt_path);
    assert_eq!(file["release"]["status"], ReleaseRunStatus::Failed.label());
    assert!(file["checkpoints"]
        .as_array()
        .expect("checkpoints")
        .iter()
        .all(|checkpoint| checkpoint["stage"] != "closeout"));
}

#[test]
fn a_missing_release_record_is_unknown_and_status_recreates_no_directory() {
    let fixture = fixture("missing-record");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    let outcome = run(
        &fixture,
        &mut effects,
        ReleaseAction::Run,
        Some(ReleaseStage::PreGates),
    );
    let directory = outcome.receipt_path.parent().unwrap();
    assert!(directory.starts_with(
        fixture
            .root
            .canonicalize()
            .unwrap()
            .join(".effigy/state/release")
    ));
    std::fs::remove_dir_all(directory).unwrap();
    assert!(read_release_record(&fixture.home, &fixture.root)
        .unwrap_err()
        .to_string()
        .contains("record is missing"));
    assert!(!directory.exists());
    assert!(!fixture.home.join(".effigy").exists());
}

struct BaselineExpectations {
    identities: Vec<record::RecordIdentity>,
    digests: Vec<(String, String)>,
}

fn baseline_release_expectations() -> &'static BaselineExpectations {
    static BASELINE: OnceLock<BaselineExpectations> = OnceLock::new();
    BASELINE.get_or_init(|| {
        let fixture = fixture("baseline");
        single_identity_project(&fixture);
        let mut effects = TestEffects::new(&fixture.root);
        effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
        let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);
        assert!(outcome.succeeded(), "{:?}", outcome.record.errors);
        BaselineExpectations {
            identities: outcome.record.identities.clone(),
            digests: artifact_digests(&outcome),
        }
    })
}

fn assert_checkpoint_resumes_with_the_same_candidate(stop: ReleaseStage) {
    let baseline = baseline_release_expectations();
    let fixture = fixture(&format!("checkpoint-{}", stop.label()));
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());

    let stopped = run(&fixture, &mut effects, ReleaseAction::Run, Some(stop));
    assert_eq!(
        stopped.record.status,
        ReleaseRunStatus::Paused,
        "stop at {}: {:?}",
        stop.label(),
        stopped.record.errors
    );
    assert_eq!(stopped.record.stage, stop.label());
    let prepared_at_stop = stopped.record.candidate_commit.clone();
    let versions_at_stop = stopped.record.identities.clone();
    let digests_at_stop = artifact_digests(&stopped);

    let outcome = resume(&fixture, &mut effects);
    assert!(
        outcome.succeeded(),
        "resume after {}: {:?}",
        stop.label(),
        outcome.record.errors
    );
    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);

    // The same candidate, versions and artifacts: a resume never
    // re-derives a version or rebuilds an artifact.
    if prepared_at_stop.is_some() {
        assert_eq!(
            outcome.record.candidate_commit,
            prepared_at_stop,
            "candidate changed after resuming from {}",
            stop.label()
        );
    }
    assert_eq!(
        outcome.record.identities,
        versions_at_stop,
        "versions changed after resuming from {}",
        stop.label()
    );
    if !digests_at_stop.is_empty() {
        assert_eq!(
            artifact_digests(&outcome),
            digests_at_stop,
            "artifact digests changed after resuming from {}",
            stop.label()
        );
    }
    // And the release is equal to the uninterrupted one.
    assert_eq!(
        outcome.record.identities,
        baseline.identities,
        "versions differ from the uninterrupted run after {}",
        stop.label()
    );
    assert_eq!(
        artifact_digests(&outcome),
        baseline.digests,
        "artifact digests differ from the uninterrupted run after {}",
        stop.label()
    );
    let tags = remote_tags(&fixture);
    let tag = outcome.record.identities[0].tag.clone().expect("tag");
    assert_eq!(tags.get(&tag), outcome.record.candidate_commit.as_ref());
}

#[test]
fn checkpoint_validate_resumes_with_the_same_candidate() {
    assert_checkpoint_resumes_with_the_same_candidate(ReleaseStage::Validate);
}

#[test]
fn checkpoint_pre_gates_resumes_with_the_same_candidate() {
    assert_checkpoint_resumes_with_the_same_candidate(ReleaseStage::PreGates);
}

#[test]
fn checkpoint_prepare_resumes_with_the_same_candidate() {
    assert_checkpoint_resumes_with_the_same_candidate(ReleaseStage::Prepare);
}

#[test]
fn checkpoint_certify_resumes_with_the_same_candidate() {
    assert_checkpoint_resumes_with_the_same_candidate(ReleaseStage::Certify);
}

#[test]
fn checkpoint_publish_resumes_with_the_same_candidate() {
    assert_checkpoint_resumes_with_the_same_candidate(ReleaseStage::Publish);
}

#[test]
fn checkpoint_verify_resumes_with_the_same_candidate() {
    assert_checkpoint_resumes_with_the_same_candidate(ReleaseStage::Verify);
}

#[test]
fn resume_with_a_version_override_continues_after_prepare() {
    let fixture = fixture("version-override-resume");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    let version = semver::Version::parse("0.2.5").expect("override version");
    let started = ReleaseRunRequest {
        repo_root: fixture.root.clone(),
        home: fixture.home.clone(),
        action: ReleaseAction::Run,
        to: Some(ReleaseStage::Prepare),
        version_override: Some(version),
        identities: Vec::new(),
    };
    effects.bind_invocation(&started.action, started.to);
    let stopped = run_release(&started, &mut effects).expect("release invocation");
    assert_eq!(stopped.record.status, ReleaseRunStatus::Paused);
    assert_eq!(stopped.record.stage, ReleaseStage::Prepare.label());
    assert!(
        stopped.record.candidate_commit.is_some(),
        "prepare must commit before the resume"
    );

    // Prepare already bumped the version files, so re-planning with the
    // recorded `--version` would refuse it as no longer greater than current.
    // The resume plans without the override and runs through closeout.
    let outcome = resume(&fixture, &mut effects);
    assert!(
        outcome.succeeded(),
        "resume after prepare with --version failed: {:?}",
        outcome.record.errors
    );
    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);
    assert_eq!(outcome.record.stage, ReleaseStage::Closeout.label());
    assert_eq!(
        outcome.record.candidate_commit, stopped.record.candidate_commit,
        "the resume must keep the prepared candidate"
    );
    let tags = remote_tags(&fixture);
    let tag = outcome.record.identities[0].tag.clone().expect("tag");
    assert_eq!(tags.get(&tag), outcome.record.candidate_commit.as_ref());
}

#[test]
fn a_changed_candidate_artifact_refuses_the_publish() {
    let fixture = fixture("digest");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());

    let certified = run(
        &fixture,
        &mut effects,
        ReleaseAction::Run,
        Some(ReleaseStage::Certify),
    );
    assert_eq!(certified.record.status, ReleaseRunStatus::Paused);
    let file = certified.record.artifacts[0].files[0].path.clone();
    std::fs::write(&file, b"a rebuild nobody certified").expect("rebuild the artifact");

    let outcome = resume(&fixture, &mut effects);

    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("artifact digests no longer match")),
        "{:?}",
        outcome.record.errors
    );
    assert!(remote_tags(&fixture).is_empty(), "nothing may be published");
    assert_eq!(
        outcome.record.target("tags").expect("tag").state,
        RecordTargetState::Pending
    );
}

#[test]
fn an_unknown_tag_push_is_reconciled_and_never_replayed() {
    let fixture = fixture("ambiguous");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects.ambiguous_push_on = Some(1);

    let first = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(first.record.status, ReleaseRunStatus::Failed);
    assert!(
        first
            .record
            .errors
            .iter()
            .any(|error| error.contains("unknown")),
        "{:?}",
        first.record.errors
    );
    assert_eq!(
        first.record.target("tags").expect("tag").state,
        RecordTargetState::Unknown
    );
    let candidate = first.record.candidate_commit.clone().expect("candidate");
    assert_eq!(effects.pushes, vec!["v0.2.5".to_owned()]);
    assert_eq!(remote_tags(&fixture).get("v0.2.5"), Some(&candidate));

    let resumed = run(
        &fixture,
        &mut effects,
        ReleaseAction::Resume {
            run: first.record.release_id.clone(),
        },
        None,
    );

    assert!(
        resumed.succeeded(),
        "resume failed: {:?}",
        resumed.record.errors
    );
    // Reconcile looked the tag up and recorded it; it pushed nothing again.
    assert_eq!(effects.pushes, vec!["v0.2.5".to_owned()]);
    assert_eq!(effects.push_attempts, 1);
    assert_eq!(resumed.record.candidate_commit, Some(candidate.clone()));
    let destinations = &resumed.record.target("tags").expect("tag").destinations;
    assert_eq!(destinations.len(), 1);
    assert_eq!(destinations[0].destination, "v0.2.5");
    assert_eq!(destinations[0].commit, candidate);
}

#[test]
fn a_partial_tag_fan_out_resumes_with_the_remaining_identity() {
    let fixture = fixture("fanout");
    two_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = None;
    // The second tag push never happens: core publishes, react is unknown.
    effects.failed_push_on = Some(2);

    let first = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(first.record.status, ReleaseRunStatus::Failed);
    let candidate = first
        .record
        .candidate_commit
        .clone()
        .unwrap_or_else(|| panic!("no candidate commit: {:?}", first.record.errors));
    assert_eq!(effects.pushes, vec!["core-v1.1.0".to_owned()]);
    let destinations = &first.record.target("tags").expect("tags").destinations;
    assert_eq!(destinations.len(), 1, "only core is recorded");

    let resumed = run(
        &fixture,
        &mut effects,
        ReleaseAction::Resume {
            run: first.record.release_id.clone(),
        },
        None,
    );

    assert!(
        resumed.succeeded(),
        "resume failed: {:?}",
        resumed.record.errors
    );
    // Core was not pushed again; only react was.
    assert_eq!(
        effects.pushes,
        vec!["core-v1.1.0".to_owned(), "react-v1.1.0".to_owned()]
    );
    let tags = remote_tags(&fixture);
    assert_eq!(tags.get("core-v1.1.0"), Some(&candidate));
    assert_eq!(tags.get("react-v1.1.0"), Some(&candidate));
    let destinations = &resumed.record.target("tags").expect("tags").destinations;
    assert_eq!(destinations.len(), 2);
    assert_eq!(
        resumed.record.status,
        ReleaseRunStatus::Complete,
        "the release commit is pushed at closeout"
    );
    assert_eq!(effects.commit_pushes.len(), 1);
}

#[test]
fn a_failed_prepare_rolls_the_tree_back() {
    let fixture = fixture("rollback");
    single_identity_project(&fixture);
    // A read-only changelog fails the write after the version file was already
    // written, so the rollback has something to restore.
    let changelog = fixture.root.join("CHANGELOG.md");
    let mut permissions = std::fs::metadata(&changelog)
        .expect("metadata")
        .permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o444);
    }
    std::fs::set_permissions(&changelog, permissions).expect("make read-only");
    // A privileged test account can write a read-only file; there is then no
    // failing write to prove, so the proof is skipped rather than faked.
    let enforced = std::fs::write(&changelog, CHANGELOG).is_err();

    let mut effects = TestEffects::new(&fixture.root);
    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    let mut permissions = std::fs::metadata(&changelog)
        .expect("metadata")
        .permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o644);
    }
    std::fs::set_permissions(&changelog, permissions).expect("restore permissions");

    if enforced {
        assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
        assert!(
            outcome
                .record
                .errors
                .iter()
                .any(|error| error.contains("rolled back")),
            "{:?}",
            outcome.record.errors
        );
        assert_eq!(outcome.record.candidate_commit, None);
        let cargo = std::fs::read_to_string(fixture.root.join("Cargo.toml")).expect("Cargo.toml");
        assert!(
            cargo.contains("version = \"0.2.4\""),
            "the version file must be back at its pre-prepare version: {cargo}"
        );
        assert_eq!(
            git(&fixture.root, &["status", "--porcelain"]),
            "",
            "the working tree must be clean after a rolled-back prepare"
        );
        assert!(remote_tags(&fixture).is_empty());
    }
}

#[test]
fn a_failed_prepare_commit_rolls_the_tree_back() {
    let fixture = fixture("rollback-commit");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.fail_commit = true;

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("could not commit")),
        "{:?}",
        outcome.record.errors
    );
    let cargo = std::fs::read_to_string(fixture.root.join("Cargo.toml")).expect("Cargo.toml");
    assert!(cargo.contains("version = \"0.2.4\""), "{cargo}");
    assert_eq!(git(&fixture.root, &["status", "--porcelain"]), "");
    assert!(remote_tags(&fixture).is_empty());
}

#[test]
fn a_failed_prepare_lockfile_sync_after_fragment_fold_restores_tree_and_index() {
    let fixture = fixture("rollback-lockfile-sync");
    let _cargo_home_dir = tempfile::tempdir().expect("cargo home dir");
    let _cargo_env = isolate_cargo_env(_cargo_home_dir.path());
    let package_json_before = "{\n  \"name\": \"fixture-app\",\n  \"version\": \"0.3.1\"\n}\n";
    let package_lock_before = "{\n  \"name\": \"fixture-app\",\n  \"version\": \"0.3.1\",\n  \"lockfileVersion\": 3,\n  \"packages\": {\n    \"\": {\n      \"name\": \"fixture-app\",\n      \"version\": \"0.3.1\"\n    }\n  }\n}\n";
    let engine_toml_before =
        "[package]\nname = \"fixture-engine\"\nversion = \"0.3.1\"\nedition = \"2021\"\n";
    // Duplicate source-less package entry makes sync_cargo_lock fail closed
    // after earlier version/changelog/fragment/package-lock mutations ran.
    let engine_lock_before = "version = 4\n\n[[package]]\nname = \"fixture-engine\"\nversion = \"0.3.1\"\n\n[[package]]\nname = \"fixture-engine\"\nversion = \"0.3.1\"\n";
    let changelog_before =
        "# Changelog\n\n## [Unreleased]\n\n## [0.3.1] - 2026-10-01\n\n### Fixed\n- Initial\n";
    let fragment_before = "- Support nested workspace sync.\n";

    write(&fixture.root, "package.json", package_json_before);
    write(&fixture.root, "package-lock.json", package_lock_before);
    write(&fixture.root, "engine/src/lib.rs", "pub fn engine() {}\n");
    write(&fixture.root, "engine/Cargo.toml", engine_toml_before);
    write(&fixture.root, "engine/Cargo.lock", engine_lock_before);
    write(&fixture.root, "CHANGELOG.md", changelog_before);
    write(
        &fixture.root,
        "changelog.d/1194-nested-sync.added.md",
        fragment_before,
    );
    write(
        &fixture.root,
        "effigy.toml",
        r#"[release]
changelog = "CHANGELOG.md"
sync-files = ["package-lock.json", "engine/Cargo.lock"]

[release.identities.app]
version-file = "package.json"
tag-format = "app-v{version}"

[release.identities.engine]
version-file = "engine/Cargo.toml"
tag-format = "engine-v{version}"
follows = "app"

[release.targets.tags]
kind = "tag"
"#,
    );
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert_eq!(outcome.record.candidate_commit, None);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("rolled back")),
        "{:?}",
        outcome.record.errors
    );
    assert_eq!(git(&fixture.root, &["diff", "--cached", "--name-only"]), "");
    assert_eq!(
        git(
            &fixture.root,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        ),
        ""
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("package.json")).expect("package.json"),
        package_json_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("package-lock.json")).expect("package-lock.json"),
        package_lock_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("engine/Cargo.toml")).expect("engine Cargo.toml"),
        engine_toml_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("engine/Cargo.lock")).expect("engine Cargo.lock"),
        engine_lock_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("CHANGELOG.md")).expect("CHANGELOG.md"),
        changelog_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("changelog.d/1194-nested-sync.added.md"))
            .expect("fragment restored"),
        fragment_before
    );
    assert!(!fixture.root.join("changelog.d/.gitkeep").exists());
    assert!(remote_tags(&fixture).is_empty());
}

#[test]
fn a_failed_prepare_commit_after_git_add_clears_staged_index_and_new_gitkeep() {
    let fixture = fixture("rollback-real-git-add");
    let _cargo_home_dir = tempfile::tempdir().expect("cargo home dir");
    let _cargo_env = isolate_cargo_env(_cargo_home_dir.path());
    let package_json_before = "{\n  \"name\": \"fixture-app\",\n  \"version\": \"0.3.1\"\n}\n";
    let package_lock_before = "{\n  \"name\": \"fixture-app\",\n  \"version\": \"0.3.1\",\n  \"lockfileVersion\": 3,\n  \"packages\": {\n    \"\": {\n      \"name\": \"fixture-app\",\n      \"version\": \"0.3.1\"\n    }\n  }\n}\n";
    let engine_toml_before =
        "[package]\nname = \"fixture-engine\"\nversion = \"0.3.1\"\nedition = \"2021\"\n";
    let engine_lock_before = "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"fixture-engine\"\nversion = \"0.3.1\"\n";
    let changelog_before =
        "# Changelog\n\n## [Unreleased]\n\n## [0.3.1] - 2026-10-01\n\n### Fixed\n- Initial\n";
    let fragment_before = "- Support nested workspace sync.\n";

    write(&fixture.root, "package.json", package_json_before);
    write(&fixture.root, "package-lock.json", package_lock_before);
    write(&fixture.root, "engine/src/lib.rs", "pub fn engine() {}\n");
    write(&fixture.root, "engine/Cargo.toml", engine_toml_before);
    write(&fixture.root, "engine/Cargo.lock", engine_lock_before);
    write(&fixture.root, "CHANGELOG.md", changelog_before);
    write(
        &fixture.root,
        "changelog.d/1194-nested-sync.added.md",
        fragment_before,
    );
    write(
        &fixture.root,
        "effigy.toml",
        r#"[release]
changelog = "CHANGELOG.md"
sync-files = ["package-lock.json", "engine/Cargo.lock"]

[release.identities.app]
version-file = "package.json"
tag-format = "app-v{version}"

[release.identities.engine]
version-file = "engine/Cargo.toml"
tag-format = "engine-v{version}"
follows = "app"

[release.targets.tags]
kind = "tag"
"#,
    );
    commit_and_push(&fixture);

    // Install a rejecting pre-commit hook after the initial commit so
    // `GitEffects::commit_paths` stages every prepared file (including the
    // newly created `changelog.d/.gitkeep`) and then `git commit` fails.
    let hook_path = fixture.root.join(".git/hooks/pre-commit");
    std::fs::write(&hook_path, "#!/bin/sh\necho 'hook rejected' >&2\nexit 1\n")
        .expect("write pre-commit hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&hook_path)
            .expect("hook meta")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&hook_path, perms).expect("chmod hook");
    }

    let mut effects = TestEffects::new(&fixture.root);
    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert_eq!(outcome.record.candidate_commit, None);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("could not commit")),
        "{:?}",
        outcome.record.errors
    );
    assert_eq!(
        git(&fixture.root, &["diff", "--cached", "--name-only"]),
        "",
        "staged files must be cleared from git index on failed prepare commit"
    );
    assert_eq!(
        git(
            &fixture.root,
            &["status", "--porcelain=v1", "--untracked-files=all"]
        ),
        "",
        "working tree must be clean after failed prepare commit"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("package.json")).expect("package.json"),
        package_json_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("package-lock.json")).expect("package-lock.json"),
        package_lock_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("engine/Cargo.toml")).expect("engine Cargo.toml"),
        engine_toml_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("engine/Cargo.lock")).expect("engine Cargo.lock"),
        engine_lock_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("CHANGELOG.md")).expect("CHANGELOG.md"),
        changelog_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("changelog.d/1194-nested-sync.added.md"))
            .expect("fragment restored"),
        fragment_before
    );
    assert!(!fixture.root.join("changelog.d/.gitkeep").exists());
    assert!(remote_tags(&fixture).is_empty());
}

#[test]
fn nested_cargo_and_package_lock_committed_run_aborts_cleanly_after_certify_failure() {
    let fixture = fixture("nested-abort-after-certify");
    let _cargo_home_dir = tempfile::tempdir().expect("cargo home dir");
    let _cargo_env = isolate_cargo_env(_cargo_home_dir.path());
    write(
        &fixture.root,
        "package.json",
        "{\n  \"name\": \"fixture-app\",\n  \"version\": \"0.3.1\"\n}\n",
    );
    write(
        &fixture.root,
        "package-lock.json",
        "{\n  \"name\": \"fixture-app\",\n  \"version\": \"0.3.1\",\n  \"lockfileVersion\": 3,\n  \"packages\": {\n    \"\": {\n      \"name\": \"fixture-app\",\n      \"version\": \"0.3.1\"\n    }\n  }\n}\n",
    );
    write(&fixture.root, "engine/src/lib.rs", "pub fn engine() {}\n");
    write(
        &fixture.root,
        "engine/Cargo.toml",
        "[package]\nname = \"fixture-engine\"\nversion = \"0.3.1\"\nedition = \"2021\"\n",
    );
    write(
        &fixture.root,
        "engine/Cargo.lock",
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"fixture-engine\"\nversion = \"0.3.1\"\n",
    );
    write(
        &fixture.root,
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n## [0.3.1] - 2026-10-01\n\n### Fixed\n- Initial\n",
    );
    write(
        &fixture.root,
        "changelog.d/1194-nested-sync.added.md",
        "- Support nested workspace sync.\n",
    );
    write(
        &fixture.root,
        "effigy.toml",
        r#"[release]
changelog = "CHANGELOG.md"
sync-files = ["package-lock.json", "engine/Cargo.lock"]

[release.identities.app]
version-file = "package.json"
tag-format = "app-v{version}"

[release.identities.engine]
version-file = "engine/Cargo.toml"
tag-format = "engine-v{version}"
follows = "app"

[release.gates]
fail = "exit 1"

[release.targets.tags]
kind = "tag"
"#,
    );
    commit_and_push(&fixture);
    let source_commit = git(&fixture.root, &["rev-parse", "HEAD"]);

    let mut effects = TestEffects::new(&fixture.root);
    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    let candidate = outcome
        .record
        .candidate_commit
        .clone()
        .expect("prepare commit created");
    assert_ne!(candidate, source_commit);
    assert!(
        std::fs::read_to_string(fixture.root.join("engine/Cargo.lock"))
            .expect("engine Cargo.lock")
            .contains("version = \"0.3.2\"")
    );
    assert!(
        std::fs::read_to_string(fixture.root.join("package-lock.json"))
            .expect("package-lock.json")
            .contains("\"version\": \"0.3.2\"")
    );

    let abort = abort_release(&fixture.home, &fixture.root, None, true)
        .expect("abort unpublished committed run");
    assert!(abort.prepared_commit.on_head);
    assert!(!abort.prepared_commit.pushed);
    assert_eq!(
        abort.reset_hint.as_deref(),
        Some(format!("git reset --keep {source_commit}").as_str())
    );
    assert_eq!(git(&fixture.root, &["rev-parse", "HEAD"]), candidate);
}

#[test]
fn a_pre_gate_preserves_checkout_local_dependencies_submodules_branch_and_passing_outputs() {
    let fixture = fixture("pre-gate-context");
    single_identity_project(&fixture);

    // Initialize a real git submodule outside `fixture.root`.
    let submodule_src = fixture.home.join("plugin-src");
    std::fs::create_dir_all(&submodule_src).expect("submodule src dir");
    init_repo(&submodule_src);
    write(
        &submodule_src,
        "check.sh",
        "#!/bin/sh\necho 'submodule check ok'\n",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            submodule_src.join("check.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("chmod submodule check.sh");
    }
    commit_all(&submodule_src, "submodule init");

    write(
        &fixture.root,
        ".gitignore",
        "node_modules/\n.env.local\ndist/\n",
    );
    write(
        &fixture.root,
        "gates/pre_context.sh",
        "#!/bin/sh\nset -eu\n\
         branch=$(git symbolic-ref --short HEAD)\n\
         test \"$branch\" = \"main\"\n\
         grep -q 'LOCAL_TOKEN=ok' .env.local\n\
         ./node_modules/.bin/eslint --version >/dev/null\n\
         sh ./vendor/plugin/check.sh >/dev/null\n\
         mkdir -p dist\n\
         printf '%s\\n' \"$branch\" > dist/pre-generated.txt\n",
    );
    write(
        &fixture.root,
        "effigy.toml",
        r#"[release]
changelog = "CHANGELOG.md"

[release.identities.app]
version-file = "Cargo.toml"
version-path = "package.version"
tag-format = "v{version}"

[release.gates]
pre-context = { command = "sh gates/pre_context.sh", stage = "pre" }

[release.targets.tags]
kind = "tag"
"#,
    );
    commit_all(&fixture.root, "pre-gate script");
    git(
        &fixture.root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &submodule_src.display().to_string(),
            "vendor/plugin",
        ],
    );
    commit_all(&fixture.root, "add plugin submodule");
    git(&fixture.root, &["push"]);

    // Ignored local inputs created in the live checkout before release.
    write(
        &fixture.root,
        "node_modules/.bin/eslint",
        "#!/bin/sh\necho 'eslint 9.0.0'\n",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            fixture.root.join("node_modules/.bin/eslint"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("chmod local eslint");
    }
    write(&fixture.root, ".env.local", "LOCAL_TOKEN=ok\n");

    let mut effects = TestEffects::new(&fixture.root);
    let prepared = run(
        &fixture,
        &mut effects,
        ReleaseAction::Run,
        Some(ReleaseStage::Prepare),
    );
    assert!(
        prepared.succeeded(),
        "pre-gate with local deps, submodules, and branch failed: {:?}",
        prepared.record.errors
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("dist/pre-generated.txt"))
            .expect("passing pre-gate output preserved")
            .trim(),
        "main"
    );
    assert!(fixture.root.join("node_modules/.bin/eslint").is_file());
    assert!(fixture.root.join("vendor/plugin/check.sh").is_file());
    assert!(fixture.root.join(".env.local").is_file());
}

#[test]
fn a_failed_pre_gate_preserves_concurrent_user_edits_new_files_local_deps_and_submodules() {
    let fixture = fixture("pre-gate-concurrent");
    let cargo_before = "[package]\nname = \"fixture\"\nversion = \"0.2.4\"\nedition = \"2021\"\n";
    let changelog_before =
        "# Changelog\n\n## [Unreleased]\n\n## [0.2.4] - 2026-10-01\n\n### Fixed\n- Prior.\n";
    let fragment_before = "- Add pre-gate rollback proof.\n";

    // Submodule outside `fixture.root` initialized in the live checkout.
    let submodule_src = fixture.home.join("plugin-src");
    std::fs::create_dir_all(&submodule_src).expect("submodule src dir");
    init_repo(&submodule_src);
    write(&submodule_src, "check.sh", "#!/bin/sh\necho 'ok'\n");
    commit_all(&submodule_src, "submodule init");

    write(&fixture.root, "Cargo.toml", cargo_before);
    write(&fixture.root, "CHANGELOG.md", changelog_before);
    write(
        &fixture.root,
        "changelog.d/1194-pregate.added.md",
        fragment_before,
    );
    write(&fixture.root, "README.md", "# Fixture\n");
    write(
        &fixture.root,
        ".gitignore",
        "node_modules/\n.env.local\ndist/\n",
    );
    let gate_started = fixture.home.join("gate-started");
    let user_edited = fixture.home.join("user-edited");
    write(
        &fixture.root,
        "gates/pre_concurrent.sh",
        &format!(
            "#!/bin/sh\nset -eu\n\
             test \"$(git symbolic-ref --short HEAD)\" = \"main\"\n\
             ./node_modules/.bin/eslint >/dev/null\n\
             sh ./vendor/plugin/check.sh >/dev/null\n\
             touch '{started}'\n\
             i=0\n\
             while [ ! -f '{edited}' ]; do\n\
               i=$((i + 1))\n\
               if [ \"$i\" -gt 1500 ]; then echo 'timed out waiting for user edit' >&2; exit 2; fi\n\
               sleep 0.02\n\
             done\n\
             echo 'pre-gate failing while user work is in checkout' >&2\n\
             exit 1\n",
            started = gate_started.display(),
            edited = user_edited.display(),
        ),
    );
    write(
        &fixture.root,
        "effigy.toml",
        r#"[release]
changelog = "CHANGELOG.md"

[release.identities.app]
version-file = "Cargo.toml"
version-path = "package.version"
tag-format = "v{version}"

[release.gates]
pre-concurrent = { command = "sh gates/pre_concurrent.sh", stage = "pre" }

[release.targets.tags]
kind = "tag"
"#,
    );
    commit_all(&fixture.root, "initial release fixture");
    git(
        &fixture.root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &submodule_src.display().to_string(),
            "vendor/plugin",
        ],
    );
    commit_all(&fixture.root, "add submodule");
    git(&fixture.root, &["push", "-u", "origin", "main"]);

    write(
        &fixture.root,
        "node_modules/.bin/eslint",
        "#!/bin/sh\necho ok\n",
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            fixture.root.join("node_modules/.bin/eslint"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("chmod eslint");
    }
    write(&fixture.root, ".env.local", "SECRET=1\n");

    let mut effects = TestEffects::new(&fixture.root);
    let release_done = std::sync::atomic::AtomicBool::new(false);
    let gate_started_ref = &gate_started;
    let user_edited_ref = &user_edited;
    let fixture_root = &fixture.root;
    let outcome = std::thread::scope(|scope| {
        let release_done = &release_done;
        let editor = scope.spawn(move || {
            for _ in 0..1500 {
                if gate_started_ref.exists()
                    || release_done.load(std::sync::atomic::Ordering::Acquire)
                {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if !gate_started_ref.exists() {
                return;
            }
            // Concurrent user edits made while the pre-gate runs in the checkout.
            std::fs::write(
                fixture_root.join("README.md"),
                "# Fixture\nuser concurrent edit\n",
            )
            .expect("concurrent edit to README.md");
            std::fs::write(
                fixture_root.join("user-notes.txt"),
                "keep my concurrent untracked file\n",
            )
            .expect("concurrent untracked user-notes.txt");
            std::fs::write(user_edited_ref, "done\n").expect("signal user edits finished");
        });
        let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);
        release_done.store(true, std::sync::atomic::Ordering::Release);
        editor.join().expect("concurrent editor thread");
        outcome
    });
    assert!(
        gate_started.exists(),
        "pre-gate never signaled start; errors: {:?}",
        outcome.record.errors
    );
    assert!(
        user_edited.exists(),
        "concurrent editor did not finish before pre-gate exited"
    );

    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert_eq!(outcome.record.candidate_commit, None);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("pre-gates gates failed")),
        "{:?}",
        outcome.record.errors
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("README.md")).expect("README.md"),
        "# Fixture\nuser concurrent edit\n",
        "concurrent user edit in live checkout must survive failed pre-gate"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("user-notes.txt")).expect("user-notes.txt"),
        "keep my concurrent untracked file\n",
        "concurrent new file in live checkout must survive failed pre-gate"
    );
    assert!(fixture.root.join("node_modules/.bin/eslint").is_file());
    assert!(fixture.root.join(".env.local").is_file());
    assert!(fixture.root.join("vendor/plugin/check.sh").is_file());
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("Cargo.toml")).expect("Cargo.toml"),
        cargo_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("CHANGELOG.md")).expect("CHANGELOG.md"),
        changelog_before
    );
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("changelog.d/1194-pregate.added.md"))
            .expect("fragment untouched"),
        fragment_before
    );
    assert!(
        fixture
            .root
            .join(".effigy/reports/release/gates/pre-concurrent.log")
            .is_file(),
        "ignored gate failure log must stay available for inspection"
    );
    assert!(remote_tags(&fixture).is_empty());
}

#[test]
fn a_passing_output_producing_pre_gate_followed_by_a_failed_pre_gate_retains_outputs_for_resume() {
    let fixture = fixture("pre-gate-resume-outputs");
    single_identity_project(&fixture);
    write(&fixture.root, ".gitignore", "dist/\n");
    let gen_count = fixture.home.join("gen-count.txt");
    let allow_pass = fixture.home.join("allow-pass");
    write(
        &fixture.root,
        "gates/pre_generate.sh",
        &format!(
            "#!/bin/sh\nset -eu\n\
             mkdir -p dist\n\
             echo 'generated-by-pre-gate-1' > dist/generated-evidence.txt\n\
             echo ran >> '{}'\n",
            gen_count.display(),
        ),
    );
    write(
        &fixture.root,
        "gates/pre_consume.sh",
        &format!(
            "#!/bin/sh\nset -eu\n\
             test -f dist/generated-evidence.txt\n\
             grep -qx 'generated-by-pre-gate-1' dist/generated-evidence.txt\n\
             if [ ! -f '{allow}' ]; then\n\
               echo 'pre_consume failing cleanly before allow marker' >&2\n\
               exit 1\n\
             fi\n",
            allow = allow_pass.display(),
        ),
    );
    write(
        &fixture.root,
        "effigy.toml",
        r#"[release]
changelog = "CHANGELOG.md"

[release.identities.app]
version-file = "Cargo.toml"
version-path = "package.version"
tag-format = "v{version}"

[release.gates]
pre-generate = { command = "sh gates/pre_generate.sh", stage = "pre" }
pre-consume = { command = "sh gates/pre_consume.sh", stage = "pre" }

[release.targets.tags]
kind = "tag"
"#,
    );
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    let failed = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(failed.record.status, ReleaseRunStatus::Failed);
    assert_eq!(failed.record.candidate_commit, None);
    assert!(
        failed
            .record
            .gates
            .iter()
            .any(|gate| gate.stage == "pre-gates" && gate.name == "pre-generate" && gate.passed),
        "expected passing pre-generate recorded: {:?}",
        failed.record.gates
    );
    assert!(
        failed
            .record
            .gates
            .iter()
            .any(|gate| gate.stage == "pre-gates" && gate.name == "pre-consume" && !gate.passed),
        "expected failing pre-consume recorded: {:?}",
        failed.record.gates
    );
    assert!(
        fixture.root.join("dist/generated-evidence.txt").is_file(),
        "passing pre-gate output must remain consistent with recorded pass state"
    );

    std::fs::write(&allow_pass, "ok\n").expect("write allow-pass marker");
    let resumed = run(
        &fixture,
        &mut effects,
        ReleaseAction::Resume {
            run: failed.record.run_id.clone(),
        },
        Some(ReleaseStage::Prepare),
    );
    assert!(
        resumed.succeeded(),
        "resume after passing pre-generate failed: {:?}",
        resumed.record.errors
    );
    assert_eq!(
        std::fs::read_to_string(&gen_count)
            .expect("gen-count.txt")
            .lines()
            .count(),
        1,
        "already-passed pre-generate must be skipped on resume rather than re-run"
    );
    assert_eq!(
        resumed
            .record
            .gates
            .iter()
            .filter(|gate| gate.stage == "pre-gates" && gate.name == "pre-generate" && gate.passed)
            .count(),
        1
    );
    assert!(
        resumed.record.candidate_commit.is_some(),
        "prepare must bind candidate commit after resumed pre-consume reads retained output"
    );
}

#[test]
fn prepare_rollback_and_discard_staged_report_uncleaned_prepared_residuals() {
    // 1. Direct GitEffects::discard_staged proof with a nested git repo inside a prepared path.
    let direct_fixture = fixture("discard-staged-residual");
    single_identity_project(&direct_fixture);
    write(
        &direct_fixture.root,
        "effigy.toml",
        "[release]\nchangelog = \"CHANGELOG.md\"\n\n[release.identities.app]\nversion-file = \"Cargo.toml\"\nversion-path = \"package.version\"\n\n[release.targets.tags]\nkind = \"tag\"\n",
    );
    commit_and_push(&direct_fixture);

    let nested_dir = direct_fixture.root.join("nested-repo");
    std::fs::create_dir_all(&nested_dir).expect("create nested-repo dir");
    git(&nested_dir, &["init", "-q"]);
    write(&nested_dir, "stray.txt", "nested residual\n");

    let mut effects = GitEffects::with_executable(&direct_fixture.root, custody_fixture());
    let session =
        ReleaseSession::open(&direct_fixture.home, &direct_fixture.root).expect("open session");
    let mut adapter = ReportsOnly;
    let mut kernel_run = session
        .begin(new_run_id().expect("run id"), &mut adapter)
        .expect("begin run");
    let discard_error = effects
        .discard_staged(&mut kernel_run, std::slice::from_ref(&nested_dir))
        .expect_err("nested git repo in prepared paths must report dirty residual");
    let _ = kernel_run.finish(effigy_kernel::outcome::WorkloadOutcome::Succeeded);
    let _ = std::fs::remove_dir_all(&nested_dir);
    assert!(
        discard_error
            .to_string()
            .contains("prepared paths remain dirty after rollback"),
        "unexpected discard_staged error: {discard_error}"
    );

    // 2. End-to-end Runner::prepare failure where pre-commit replaces a prepared file
    // with a nested git repo and rejects the commit: rollback must report the residual
    // instead of claiming the working tree returned to its pre-prepare state.
    let prepare_fixture = fixture("prepare-residual");
    let _cargo_home_dir = tempfile::tempdir().expect("cargo home dir");
    let _cargo_env = isolate_cargo_env(_cargo_home_dir.path());
    write(&prepare_fixture.root, "src/lib.rs", "pub fn fixture() {}\n");
    write(
        &prepare_fixture.root,
        "Cargo.toml",
        "[package]\nname = \"fixture\"\nversion = \"0.2.4\"\nedition = \"2021\"\n",
    );
    write(
        &prepare_fixture.root,
        "Cargo.lock",
        "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.2.4\"\n",
    );
    write(
        &prepare_fixture.root,
        "CHANGELOG.md",
        "# Changelog\n\n## [Unreleased]\n\n## [0.2.4] - 2026-10-01\n\n### Fixed\n- Initial\n",
    );
    write(
        &prepare_fixture.root,
        "changelog.d/1194-prepare-residual.added.md",
        "- Test prepare residual.\n",
    );
    write(
        &prepare_fixture.root,
        "effigy.toml",
        "[release]\nchangelog = \"CHANGELOG.md\"\nsync-files = [\"Cargo.lock\"]\n\n[release.identities.app]\nversion-file = \"Cargo.toml\"\nversion-path = \"package.version\"\ntag-format = \"v{version}\"\n\n[release.targets.tags]\nkind = \"tag\"\n",
    );
    commit_and_push(&prepare_fixture);

    let hook_path = prepare_fixture.root.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook_path.parent().expect("hooks dir")).expect("create hooks dir");
    std::fs::write(
        &hook_path,
        "#!/bin/sh\nset -eu\nrm -f Cargo.lock\nmkdir -p Cargo.lock\ngit init -q Cargo.lock\necho 'nested' > Cargo.lock/stray.txt\nexit 1\n",
    )
    .expect("write pre-commit hook");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook_path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod hook");
    }

    let mut prepare_effects = TestEffects::new(&prepare_fixture.root);
    let outcome = run(
        &prepare_fixture,
        &mut prepare_effects,
        ReleaseAction::Run,
        None,
    );
    let _ = std::fs::remove_dir_all(prepare_fixture.root.join("Cargo.lock"));

    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert!(
        outcome.record.errors.iter().any(|error| {
            (error.contains("could not be unstaged") || error.contains("could not be restored"))
                && !error.contains("working tree is back at its pre-prepare state")
        }),
        "expected uncleaned residual error on prepare failure, got: {:?}",
        outcome.record.errors
    );
}

#[test]
fn validate_refuses_a_dirty_tree() {
    let dirty = fixture("dirty");
    single_identity_project(&dirty);
    write(&dirty.root, "untracked.txt", "pending work\n");
    let mut effects = TestEffects::new(&dirty.root);
    let outcome = run(&dirty, &mut effects, ReleaseAction::Run, None);
    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert!(
        outcome.record.errors.iter().any(
            |error| error.contains("clean working tree") || error.contains("unexpected change")
        ),
        "{:?}",
        outcome.record.errors
    );
}

#[test]
fn ordinary_validate_retries_after_a_fix_commit_rebind_the_source_and_release_id() {
    for (label, resume) in [
        ("validate-retry-run", false),
        ("validate-retry-resume", true),
    ] {
        let fixture = fixture(label);
        single_identity_project(&fixture);
        append_manifest(
            &fixture,
            r#"
[release.identities.build]
kind = "task"
task = "release:identity"
"#,
        );
        commit_all(&fixture.root, "configure the identity task");
        let mut effects = TestEffects::new(&fixture.root);
        effects.task_stdout.clear();
        let failed = run(
            &fixture,
            &mut effects,
            ReleaseAction::Run,
            Some(ReleaseStage::Validate),
        );
        assert_eq!(failed.record.status, ReleaseRunStatus::Failed);
        assert!(failed.record.stage.is_empty());
        assert!(failed
            .record
            .errors
            .iter()
            .any(|error| error.contains("printed no identity")));
        assert_eq!(
            failed.record.source_commit.as_deref(),
            Some(git(&fixture.root, &["rev-parse", "HEAD"]).as_str())
        );

        write(&fixture.root, "identity.txt", "fixed identity\n");
        commit_all(&fixture.root, "fix the identity task");
        let fixed_head = git(&fixture.root, &["rev-parse", "HEAD"]);
        effects.task_stdout = "fixed identity".into();
        let action = if resume {
            ReleaseAction::Resume {
                run: failed.record.release_id.clone(),
            }
        } else {
            ReleaseAction::Run
        };
        let validated = run(&fixture, &mut effects, action, Some(ReleaseStage::Validate));
        assert_eq!(
            validated.record.status,
            ReleaseRunStatus::Paused,
            "{:?}",
            validated.record.errors
        );
        assert_eq!(validated.record.stage(), Some(ReleaseStage::Validate));
        assert_eq!(
            validated.record.source_commit.as_deref(),
            Some(fixed_head.as_str())
        );
        assert_eq!(
            validated
                .record
                .identity("build")
                .unwrap()
                .identity
                .as_deref(),
            Some("fixed identity")
        );
        assert_eq!(validated.record.release_id, validated.record.run_id);
        assert_ne!(validated.record.release_id, failed.record.release_id);
        assert!(validated.record.errors.is_empty());
    }
}

#[test]
fn an_approval_checkpoint_stops_the_run_until_it_is_approved() {
    let fixture = fixture("approval");
    two_identity_project(&fixture);
    // An explicit list, not the §10 ruling 3 default (tag-only releases are
    // approved by default not at all), so the checkpoint is where this test
    // says it is.
    let manifest = std::fs::read_to_string(fixture.root.join("effigy.toml")).expect("manifest");
    std::fs::write(
        fixture.root.join("effigy.toml"),
        manifest.replace(
            "changelog = \"CHANGELOG.md\"",
            "changelog = \"CHANGELOG.md\"\napprove = [\"publish\"]",
        ),
    )
    .expect("write manifest");
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(paused.record.status, ReleaseRunStatus::AwaitingApproval);
    assert_eq!(paused.record.waiting_on.as_deref(), Some("publish"));
    assert!(effects.pushes.is_empty());

    let mut not_approved = TestEffects::new(&fixture.root);
    not_approved.fail_task = None;
    let refused = run(
        &fixture,
        &mut not_approved,
        ReleaseAction::Resume {
            run: paused.record.release_id.clone(),
        },
        None,
    );
    assert_eq!(refused.record.status, ReleaseRunStatus::AwaitingApproval);

    let approved = run(
        &fixture,
        &mut effects,
        ReleaseAction::Approve {
            run: paused.record.release_id.clone(),
        },
        None,
    );
    assert!(
        approved.succeeded(),
        "approve failed: {:?}",
        approved.record.errors
    );
    assert_eq!(approved.record.approvals.len(), 1);
    assert_eq!(approved.record.approvals[0].stage, "publish");
    assert_eq!(approved.record.approvals[0].approved_by, "release tests");
    assert_eq!(effects.pushes.len(), 2);
}

#[test]
fn a_certify_gate_failure_fails_closed_before_publish() {
    let fixture = fixture("gate");
    single_identity_project(&fixture);
    write(&fixture.root, "gates/certify.sh", "#!/bin/sh\nexit 3\n");
    commit_and_push(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("certify gates failed")),
        "{:?}",
        outcome.record.errors
    );
    assert!(remote_tags(&fixture).is_empty());
}

#[test]
fn successful_certify_retry_clears_the_failed_stage_from_the_receipt() {
    let fixture = fixture("certify-retry-receipt");
    single_identity_project(&fixture);
    write(&fixture.root, "gates/certify.sh", "#!/bin/sh\nexit 3\n");
    commit_and_push(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    let failed = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(failed.record.status, ReleaseRunStatus::Failed);
    assert!(!failed.receipt().errors.is_empty());

    write(&fixture.root, "gates/certify.sh", "#!/bin/sh\nexit 0\n");
    let recovered = resume(&fixture, &mut effects);
    assert!(recovered.succeeded(), "{:?}", recovered.record.errors);
    assert!(
        recovered.receipt().errors.is_empty(),
        "{:?}",
        recovered.receipt().errors
    );
}

#[test]
fn a_failed_verify_leaves_the_release_published_but_unverified() {
    let fixture = fixture("verify");
    single_identity_project(&fixture);
    let manifest = std::fs::read_to_string(fixture.root.join("effigy.toml")).expect("manifest");
    std::fs::write(
        fixture.root.join("effigy.toml"),
        manifest.replace(
            "[release.targets.tags]\nkind = \"tag\"",
            "[release.targets.tags]\nkind = \"tag\"\nverify = \"release:health\"",
        ),
    )
    .expect("manifest");
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects.fail_task = Some("release:health".to_owned());

    let outcome = run(&fixture, &mut effects, ReleaseAction::Run, None);

    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);
    assert_eq!(outcome.record.verifications.len(), 1);
    assert!(!outcome.record.verifications[0].passed);
    let receipt = outcome.receipt();
    assert!(receipt.published);
    assert!(receipt.unverified);
    assert_eq!(receipt.errors.len(), 1);
}

#[test]
fn a_consumer_shorthand_table_prepares_unchanged() {
    // Contract 054 §4.1: the eleven projects using `[release]` keep working
    // through the single-identity shorthand. Their own gates and artifacts are
    // project work, so this proof drives each real table to `prepare`.
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/release_platform");
    for consumer in ["longhorn", "poodle", "underlay"] {
        let fixture = fixture(&format!("consumer-{consumer}"));
        let _cargo_home_dir = tempfile::tempdir().expect("cargo home dir");
        let _cargo_env = isolate_cargo_env(_cargo_home_dir.path());
        copy_tree(&fixtures.join(consumer), &fixture.root);
        // The consumer fixtures trim their workspaces to what resolution
        // reads. A prepare syncs the lockfile, so give the copied workspace the
        // member crate the real project has and keep its `[release]` table
        // untouched.
        if consumer != "poodle" {
            std::fs::write(
                fixture.root.join("Cargo.toml"),
                std::fs::read_to_string(fixture.root.join("Cargo.toml"))
                    .expect("Cargo.toml")
                    .replace("members = []", "members = [\"crates/member\"]"),
            )
            .expect("Cargo.toml members");
            write(
                &fixture.root,
                "crates/member/Cargo.toml",
                "[package]\nname = \"member\"\nversion.workspace = true\nedition.workspace = true\n",
            );
            write(&fixture.root, "crates/member/src/lib.rs", "");
            // The real lockfile lists the workspace members; the trimmed
            // fixture kept only its header.
            let version = if consumer == "underlay" {
                "0.6.1"
            } else {
                "0.3.2"
            };
            std::fs::write(
                fixture.root.join("Cargo.lock"),
                format!(
                    "# This file is automatically @generated by Cargo.\n# It is not intended for manual editing.\nversion = 4\n\n[[package]]\nname = \"member\"\nversion = \"{version}\"\n"
                ),
            )
            .expect("Cargo.lock");
        }
        commit_and_push(&fixture);
        let mut effects = TestEffects::new(&fixture.root);
        let outcome = run(
            &fixture,
            &mut effects,
            ReleaseAction::Run,
            Some(ReleaseStage::Prepare),
        );
        assert!(
            outcome.succeeded(),
            "{consumer} prepare failed: {:?}",
            outcome.record.errors
        );
        assert_eq!(outcome.record.stage, "prepare", "{consumer}");
        assert_eq!(outcome.record.identities.len(), 1, "{consumer}");
        assert_eq!(outcome.record.identities[0].kind, "semver", "{consumer}");
        assert!(outcome.record.candidate_commit.is_some(), "{consumer}");
        assert_eq!(
            git(&fixture.root, &["status", "--porcelain"]),
            "",
            "{consumer}"
        );
    }
}

fn copy_tree(source: &Path, target: &Path) {
    for entry in std::fs::read_dir(source).expect("read fixture") {
        let entry = entry.expect("fixture entry");
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            std::fs::create_dir_all(&destination).expect("fixture directory");
            copy_tree(&path, &destination);
        } else {
            std::fs::create_dir_all(destination.parent().expect("parent")).expect("parent");
            std::fs::copy(&path, &destination).expect("copy fixture file");
        }
    }
}

#[test]
fn checkout_release_resumes_while_another_checkout_writer_is_stalled() {
    use effigy_kernel::ctx::*;
    use effigy_kernel::id::{ResourceId, Scope};
    use effigy_kernel::location::CheckoutLocation;
    use effigy_kernel::{root::StateRoot, store::Store};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    };
    use std::time::{Duration, Instant};
    let first = fixture("writer-stall");
    let mut second = fixture("independent-resume");
    second.home = first.home.clone();
    single_identity_project(&first);
    single_identity_project(&second);
    let mut first_effects = TestEffects::new(&first.root);
    let mut second_effects = TestEffects::new(&second.root);
    run(
        &first,
        &mut first_effects,
        ReleaseAction::Run,
        Some(ReleaseStage::Validate),
    );
    let paused = run(
        &second,
        &mut second_effects,
        ReleaseAction::Run,
        Some(ReleaseStage::Validate),
    );
    let op = OperationContext::new(
        Deadline::At(Instant::now() + Duration::from_secs(60)),
        CancelToken::default(),
        Limits {
            capture_tail: 4096,
            log_rotate: 4096,
            log_keep: 1,
            line_max: 4096,
            queue_bytes: 4096,
            probe_concurrency: 1,
        },
        EffectClass::Mutate,
        Placement::Host,
    );
    let cx = op.effects().unwrap();
    let location = CheckoutLocation {
        root: first.root.clone(),
    };
    let root = StateRoot::checkout_effects(&cx, &first.home, &location).unwrap();
    let owner = ReleaseSession::open(&first.home, &first.root)
        .unwrap()
        .owner;
    let Scope::Checkout(checkout) = owner.scope() else {
        panic!("local release owner");
    };
    let stalled = ResourceId::store(Scope::Checkout(checkout), "stalled-writer-proof").unwrap();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let active = Arc::new(AtomicBool::new(false));
    let writer_active = active.clone();
    let writer = std::thread::spawn(move || {
        let mut store = Store::open(&cx, &root).unwrap();
        store
            .txn(&cx, |txn| {
                txn.resource(&stalled, "private fixture")?;
                txn.next_generation(&stalled)?;
                writer_active.store(true, Ordering::SeqCst);
                ready_tx.send(()).unwrap();
                release_rx.recv_timeout(Duration::from_secs(60)).unwrap();
                writer_active.store(false, Ordering::SeqCst);
                Ok::<_, effigy_kernel::store::StoreError>(())
            })
            .unwrap();
    });
    struct ReleaseWriter(
        Option<mpsc::Sender<()>>,
        Option<std::thread::JoinHandle<()>>,
    );
    impl Drop for ReleaseWriter {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
            if let Some(writer) = self.1.take() {
                writer.join().unwrap();
            }
        }
    }
    let _release = ReleaseWriter(Some(release_tx), Some(writer));
    ready_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    let resumed = run(
        &second,
        &mut second_effects,
        ReleaseAction::Resume {
            run: paused.record.release_id.clone(),
        },
        Some(ReleaseStage::PreGates),
    );
    assert_eq!(resumed.record.release_id, paused.record.release_id);
    assert_eq!(resumed.record.stage, "pre-gates");
    assert!(
        active.load(Ordering::SeqCst),
        "the other checkout's write transaction remains held"
    );
    assert!(
        !first.home.join(".effigy").exists(),
        "neither release initializes machine runtime state"
    );
}

// ---------------------------------------------------------------------------
// task targets, check/verify, decisions and gates (contract 054 §3, §6, §7)
// ---------------------------------------------------------------------------

/// Append `[release]` configuration to the fixture's manifest.
fn append_manifest(fixture: &Fixture, table: &str) {
    let manifest = std::fs::read_to_string(fixture.root.join("effigy.toml")).expect("manifest");
    std::fs::write(
        fixture.root.join("effigy.toml"),
        format!("{}\n{table}\n", manifest.trim_end()),
    )
    .expect("write manifest");
}

const NPM_TARGET: &str = r#"[release.targets.npm]
kind = "task"
task = "release:publish:npm"
verify = "release:verify:npm"
"#;

const NPM_PUBLISH_ONLY: &str = r#"[release.targets.npm]
kind = "task"
task = "release:publish:npm"
"#;

const NPM_TARGET_WITH_CHECK: &str = r#"[release.targets.npm]
kind = "task"
task = "release:publish:npm"
check = "release:check:npm"
verify = "release:verify:npm"
"#;

fn npm_output(committed: &str, destinations: &[&str]) -> String {
    serde_json::json!({
        "schema": RELEASE_TASK_OUTPUT_SCHEMA,
        "committed": match committed {
            "true" => serde_json::json!(true),
            "false" => serde_json::json!(false),
            _ => serde_json::json!("unknown"),
        },
        "destinations": destinations,
        "note": "fake npm registry",
    })
    .to_string()
}

/// Drive a Run past the §10 ruling 3 approval checkpoint that a non-`tag`
/// target turns on.
fn approve_publish(
    fixture: &Fixture,
    effects: &mut TestEffects,
    paused: &ReleaseRunOutcome,
) -> ReleaseRunOutcome {
    assert_eq!(
        paused.record.status,
        ReleaseRunStatus::AwaitingApproval,
        "a non-`tag` target defaults the publish approval on: {:?}",
        paused.record.errors
    );
    assert_eq!(paused.record.waiting_on.as_deref(), Some("publish"));
    run(
        fixture,
        effects,
        ReleaseAction::Approve {
            run: paused.record.release_id.clone(),
        },
        None,
    )
}

#[test]
fn a_task_target_publishes_the_certified_candidate() {
    let fixture = fixture("task-target");
    single_identity_project(&fixture);
    append_manifest(&fixture, NPM_TARGET);
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects.task_outputs.insert(
        "release:publish:npm".to_owned(),
        npm_output("true", &["fixture@0.2.5"]),
    );

    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert!(
        !effects
            .tasks
            .iter()
            .any(|task| task == "release:publish:npm"),
        "nothing publishes before the approval: {:?}",
        effects.tasks
    );
    assert!(remote_tags(&fixture).is_empty());

    let approved = approve_publish(&fixture, &mut effects, &paused);
    assert!(
        approved.succeeded(),
        "approve failed: {:?}",
        approved.record.errors
    );
    assert_eq!(approved.record.status, ReleaseRunStatus::Complete);
    let candidate = approved
        .record
        .candidate_commit
        .clone()
        .expect("candidate commit");

    // The task received the certified candidate and the target name (054 §6).
    let publish_input = effects
        .inputs
        .iter()
        .find(|input| input["target"] == "npm" && input["stage"] == "publish")
        .unwrap_or_else(|| panic!("no npm publish input: {:?}", effects.inputs));
    assert_eq!(publish_input["schema"], RELEASE_TASK_INPUT_SCHEMA);
    assert_eq!(publish_input["candidate_commit"], candidate.as_str());
    assert_eq!(publish_input["subject"]["kind"], "target");
    assert_eq!(publish_input["subject"]["name"], "npm");
    let artifact = &approved.record.artifacts[0];
    assert_eq!(
        publish_input["artifacts"][0]["files"][0]["sha256"],
        artifact.files[0].sha256.as_str()
    );
    assert_eq!(
        publish_input["identities"][0]["identity"],
        approved.record.identities[0]
            .identity
            .as_deref()
            .expect("identity")
    );

    // The declared result is recorded on the target and in the receipt.
    let npm = approved.record.target("npm").expect("npm target");
    assert_eq!(npm.state, RecordTargetState::Published);
    assert_eq!(npm.destinations.len(), 1);
    assert_eq!(npm.destinations[0].destination, "fixture@0.2.5");
    assert_eq!(npm.destinations[0].commit, candidate);
    assert_eq!(npm.destinations[0].identity, None);
    assert_eq!(npm.note.as_deref(), Some("fake npm registry"));

    let receipt = approved.receipt();
    assert!(receipt.published);
    assert!(!receipt.unverified);
    assert_eq!(receipt.verification.len(), 1);
    assert_eq!(receipt.verification[0].target, "npm");
    assert!(receipt.verification[0].passed);
    assert_eq!(
        effects
            .inputs
            .iter()
            .filter(|input| input["target"] == "npm" && input["stage"] == "verify")
            .count(),
        1,
        "the target's verify task ran against the published candidate"
    );
    // The tag target published first, so later targets can rely on the tag
    // existing (§10 ruling 1).
    assert_eq!(remote_tags(&fixture).get("v0.2.5"), Some(&candidate));

    // Every document the task protocol exchanged satisfies the shipped
    // `effigy.release.input.v1` and `effigy.release.output.v1` schemas.
    let input_schema = shipped_schema(RELEASE_TASK_INPUT_SCHEMA);
    for input in &effects.inputs {
        let errors = input_schema.validate(input);
        assert!(errors.is_empty(), "{errors:?} in {input}");
    }
    let output_schema = shipped_schema(RELEASE_TASK_OUTPUT_SCHEMA);
    for output in &effects.outputs {
        let document: serde_json::Value = serde_json::from_str(output).expect("output document");
        let errors = output_schema.validate(&document);
        assert!(errors.is_empty(), "{errors:?} in {document}");
    }
    assert!(!effects.outputs.is_empty());
}

#[test]
fn a_task_target_that_reports_it_did_not_publish_fails_closed() {
    let fixture = fixture("task-not-published");
    single_identity_project(&fixture);
    append_manifest(&fixture, NPM_TARGET);
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects
        .task_outputs
        .insert("release:publish:npm".to_owned(), npm_output("false", &[]));

    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    let outcome = approve_publish(&fixture, &mut effects, &paused);

    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert!(
        outcome
            .record
            .errors
            .iter()
            .any(|error| error.contains("did not publish")),
        "{:?}",
        outcome.record.errors
    );
    assert_eq!(
        outcome.record.target("npm").expect("npm").state,
        RecordTargetState::Failed
    );
    assert!(
        outcome
            .record
            .target("npm")
            .expect("npm")
            .destinations
            .is_empty(),
        "a refused publish records no destination"
    );
    // The release stops after the failure: no verify and no closeout.
    assert!(outcome.record.verifications.is_empty());
    assert_eq!(outcome.record.status, ReleaseRunStatus::Failed);
    assert!(!outcome.receipt().published);
}

#[test]
fn an_unknown_task_publish_without_a_check_stops_for_an_operator_decision() {
    let fixture = fixture("task-decision");
    single_identity_project(&fixture);
    append_manifest(&fixture, NPM_TARGET);
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects
        .task_outputs
        .insert("release:publish:npm".to_owned(), npm_output("unknown", &[]));

    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    let waiting = approve_publish(&fixture, &mut effects, &paused);
    // No `check` task to reconcile it, so the Run stops for the operator in
    // this same invocation instead of failing first (054 §7).
    assert_eq!(waiting.record.status, ReleaseRunStatus::AwaitingDecision);
    assert_eq!(waiting.record.waiting_on.as_deref(), Some("npm"));
    assert!(waiting.succeeded(), "a waiting Run is not a failing one");
    assert_eq!(
        waiting.record.target("npm").expect("npm").state,
        RecordTargetState::Unknown
    );
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        1
    );

    // A resume re-enters publish, finds the unknown outcome and waits for the
    // operator again instead of retrying blind (§7).
    let resumed = resume(&fixture, &mut effects);
    assert_eq!(resumed.record.status, ReleaseRunStatus::AwaitingDecision);
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        1,
        "the unknown publish was never retried"
    );

    // The operator records "published": the Run continues without publishing
    // again and the receipt says who decided and when.
    let decided = run(
        &fixture,
        &mut effects,
        ReleaseAction::Decide {
            run: resumed.record.release_id.clone(),
            decision: TargetDecision::Published,
        },
        None,
    );
    assert!(
        decided.succeeded(),
        "decide failed: {:?}",
        decided.record.errors
    );
    assert_eq!(decided.record.status, ReleaseRunStatus::Complete);
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        1
    );
    assert_eq!(
        decided.record.target("npm").expect("npm").state,
        RecordTargetState::Published
    );
    assert_eq!(decided.record.decisions.len(), 1);
    let decision = &decided.record.decisions[0];
    assert_eq!(decision.target, "npm");
    assert_eq!(decision.decision, "published");
    assert_eq!(decision.decided_by, "release tests");
    assert!(!decision.decided_at.is_empty());
    let receipt = decided.receipt();
    assert!(receipt.published);
    assert_eq!(receipt.decisions.len(), 1);
    assert!(render_release_receipt_text(&receipt).contains("decisions:"));
}

#[test]
fn an_unknown_task_publish_with_a_check_reconciles_before_any_retry() {
    // The check reports the candidate is already there: publish again would be
    // a blind retry, so it publishes nothing.
    let already = fixture("task-check-published");
    single_identity_project(&already);
    append_manifest(&already, NPM_TARGET_WITH_CHECK);
    commit_and_push(&already);

    let mut effects = TestEffects::new(&already.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects
        .task_outputs
        .insert("release:publish:npm".to_owned(), npm_output("unknown", &[]));
    effects.task_outputs.insert(
        "release:check:npm".to_owned(),
        npm_output("true", &["fixture@0.2.5"]),
    );

    let paused = run(&already, &mut effects, ReleaseAction::Run, None);
    let unknown = approve_publish(&already, &mut effects, &paused);
    assert_eq!(
        unknown.record.target("npm").expect("npm").state,
        RecordTargetState::Unknown
    );

    let reconciled = resume(&already, &mut effects);
    assert!(
        reconciled.succeeded(),
        "resume failed: {:?}",
        reconciled.record.errors
    );
    assert_eq!(reconciled.record.status, ReleaseRunStatus::Complete);
    assert_eq!(
        reconciled.record.target("npm").expect("npm").state,
        RecordTargetState::Published
    );
    assert_eq!(
        reconciled.record.target("npm").expect("npm").destinations[0].destination,
        "fixture@0.2.5"
    );
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        1,
        "the check reconciled the outcome; nothing was published twice"
    );
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:check:npm")
            .count(),
        1
    );

    // The check reports the candidate is not there: publishing now is not
    // blind, and the retry is recorded.
    let missing = fixture("task-check-missing");
    single_identity_project(&missing);
    append_manifest(&missing, NPM_TARGET_WITH_CHECK);
    commit_and_push(&missing);

    let mut effects = TestEffects::new(&missing.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects
        .task_outputs
        .insert("release:publish:npm".to_owned(), npm_output("unknown", &[]));
    effects
        .task_outputs
        .insert("release:check:npm".to_owned(), npm_output("false", &[]));

    let paused = run(&missing, &mut effects, ReleaseAction::Run, None);
    let unknown = approve_publish(&missing, &mut effects, &paused);
    assert_eq!(unknown.record.status, ReleaseRunStatus::Failed);

    // A second publish declares success this time.
    effects.task_outputs.insert(
        "release:publish:npm".to_owned(),
        npm_output("true", &["fixture@0.2.5"]),
    );
    let retried = resume(&missing, &mut effects);
    assert!(
        retried.succeeded(),
        "resume failed: {:?}",
        retried.record.errors
    );
    assert_eq!(retried.record.status, ReleaseRunStatus::Complete);
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:check:npm")
            .count(),
        1
    );
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        2,
        "the check said it was not published, so the retry published it"
    );
    assert_eq!(
        retried.record.target("npm").expect("npm").state,
        RecordTargetState::Published
    );
}

#[test]
fn a_task_publish_whose_outcome_is_lost_leaves_unknown_and_resumes_through_check() {
    let fixture = fixture("task-crash");
    single_identity_project(&fixture);
    append_manifest(&fixture, NPM_TARGET_WITH_CHECK);
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    // The publish is journalled, then the invocation loses the task: no result
    // is ever recorded, as a crash mid-publish would leave it.
    effects.fail_task_start = Some("release:publish:npm".to_owned());
    effects.task_outputs.insert(
        "release:check:npm".to_owned(),
        npm_output("true", &["fixture@0.2.5"]),
    );

    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    let crashed = approve_publish(&fixture, &mut effects, &paused);
    assert_eq!(crashed.record.status, ReleaseRunStatus::Failed);
    // The target is written `Unknown` before the task starts, so a crash never
    // leaves a target that a resume would publish again blind.
    assert_eq!(
        crashed.record.target("npm").expect("npm").state,
        RecordTargetState::Unknown
    );
    assert!(crashed
        .record
        .target("npm")
        .expect("npm")
        .destinations
        .is_empty());

    // The resume reconciles through the check task, which reports the
    // candidate is already there, so the publish never runs a second time.
    effects.fail_task_start = None;
    let resumed = resume(&fixture, &mut effects);
    assert!(
        resumed.succeeded(),
        "resume failed: {:?}",
        resumed.record.errors
    );
    assert_eq!(
        resumed.record.target("npm").expect("npm").state,
        RecordTargetState::Published
    );
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        1,
        "the lost publish was reconciled, not retried blind"
    );
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:check:npm")
            .count(),
        1
    );
    assert_eq!(
        resumed.record.target("npm").expect("npm").destinations[0].destination,
        "fixture@0.2.5"
    );
}

#[test]
fn an_unknown_target_stops_the_publish_fan_out_before_later_targets() {
    let fixture = fixture("task-fanout-stop");
    single_identity_project(&fixture);
    // Alphabetical target order, so `npm` publishes before `zeta`.
    let mut manifest = String::from(NPM_PUBLISH_ONLY);
    manifest
        .push_str("\n[release.targets.zeta]\nkind = \"task\"\ntask = \"release:publish:zeta\"\n");
    append_manifest(&fixture, &manifest);
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects
        .task_outputs
        .insert("release:publish:npm".to_owned(), npm_output("unknown", &[]));
    effects.task_outputs.insert(
        "release:publish:zeta".to_owned(),
        npm_output("true", &["zeta@0.2.5"]),
    );

    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    let waiting = approve_publish(&fixture, &mut effects, &paused);
    assert_eq!(waiting.record.status, ReleaseRunStatus::AwaitingDecision);
    assert_eq!(waiting.record.waiting_on.as_deref(), Some("npm"));
    assert!(
        !effects
            .tasks
            .iter()
            .any(|task| task == "release:publish:zeta"),
        "a later target must not publish while the outcome is unresolved: {:?}",
        effects.tasks
    );
    assert_eq!(
        waiting.record.target("zeta").expect("zeta").state,
        RecordTargetState::Pending
    );

    // Once the operator records the outcome, the fan-out continues with the
    // target it had not reached.
    let decided = run(
        &fixture,
        &mut effects,
        ReleaseAction::Decide {
            run: waiting.record.release_id.clone(),
            decision: TargetDecision::Published,
        },
        None,
    );
    assert!(
        decided.succeeded(),
        "decide failed: {:?}",
        decided.record.errors
    );
    assert_eq!(decided.record.status, ReleaseRunStatus::Complete);
    assert_eq!(
        decided.record.target("npm").expect("npm").state,
        RecordTargetState::Published
    );
    assert_eq!(
        decided.record.target("zeta").expect("zeta").destinations[0].destination,
        "zeta@0.2.5"
    );
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        1
    );
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:zeta")
            .count(),
        1
    );
}

#[test]
fn an_unstartable_task_publish_without_a_check_waits_for_the_operator() {
    let fixture = fixture("task-start-failure");
    single_identity_project(&fixture);
    append_manifest(&fixture, NPM_PUBLISH_ONLY);
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    // The publish cannot be started at all: nothing can be said about the
    // destination, which is an unknown outcome like any other.
    effects.fail_task_start = Some("release:publish:npm".to_owned());

    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    let waiting = approve_publish(&fixture, &mut effects, &paused);
    assert_eq!(waiting.record.status, ReleaseRunStatus::AwaitingDecision);
    assert_eq!(waiting.record.waiting_on.as_deref(), Some("npm"));
    assert_eq!(
        waiting.record.target("npm").expect("npm").state,
        RecordTargetState::Unknown
    );

    // The operator can decide right away; "not published" publishes it.
    effects.fail_task_start = None;
    effects.task_outputs.insert(
        "release:publish:npm".to_owned(),
        npm_output("true", &["fixture@0.2.5"]),
    );
    let decided = run(
        &fixture,
        &mut effects,
        ReleaseAction::Decide {
            run: waiting.record.release_id.clone(),
            decision: TargetDecision::NotPublished,
        },
        None,
    );
    assert!(
        decided.succeeded(),
        "decide failed: {:?}",
        decided.record.errors
    );
    assert_eq!(decided.record.status, ReleaseRunStatus::Complete);
    assert_eq!(
        decided.record.target("npm").expect("npm").state,
        RecordTargetState::Published
    );
    assert_eq!(decided.record.decisions[0].decision, "not-published");
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        2,
        "the unstartable attempt and the publish the operator asked for"
    );
}

#[test]
fn a_partial_task_target_fan_out_resumes_with_the_remaining_target() {
    let fixture = fixture("task-fanout");
    single_identity_project(&fixture);
    append_manifest(
        &fixture,
        &format!(
            "{NPM_TARGET}\n[release.targets.gh]\nkind = \"task\"\ntask = \"release:publish:gh\"\ncheck = \"release:check:gh\"\n"
        ),
    );
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects.task_outputs.insert(
        "release:publish:npm".to_owned(),
        npm_output("true", &["fixture@0.2.5"]),
    );
    // The second target's publish outcome is unknown: npm stays recorded.
    effects
        .task_outputs
        .insert("release:publish:gh".to_owned(), npm_output("unknown", &[]));
    effects.task_outputs.insert(
        "release:check:gh".to_owned(),
        npm_output("true", &["https://example.test/releases/v0.2.5"]),
    );

    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    let partial = approve_publish(&fixture, &mut effects, &paused);
    assert_eq!(partial.record.status, ReleaseRunStatus::Failed);
    assert_eq!(
        partial.record.target("npm").expect("npm").state,
        RecordTargetState::Published
    );
    assert_eq!(
        partial.record.target("gh").expect("gh").state,
        RecordTargetState::Unknown
    );

    let resumed = resume(&fixture, &mut effects);
    assert!(
        resumed.succeeded(),
        "resume failed: {:?}",
        resumed.record.errors
    );
    assert_eq!(
        resumed.record.target("npm").expect("npm").state,
        RecordTargetState::Published
    );
    assert_eq!(
        resumed.record.target("gh").expect("gh").state,
        RecordTargetState::Published
    );
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        1,
        "a target that succeeded is not published again"
    );
    assert_eq!(
        resumed.record.target("gh").expect("gh").destinations[0].destination,
        "https://example.test/releases/v0.2.5"
    );
    assert!(resumed.receipt().published);
}

#[test]
fn a_failed_task_target_verify_is_published_but_unverified() {
    let fixture = fixture("task-unverified");
    single_identity_project(&fixture);
    append_manifest(&fixture, NPM_TARGET);
    commit_and_push(&fixture);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    effects.task_outputs.insert(
        "release:publish:npm".to_owned(),
        npm_output("true", &["fixture@0.2.5"]),
    );
    effects.fail_task = Some("release:verify:npm".to_owned());

    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    let outcome = approve_publish(&fixture, &mut effects, &paused);

    assert_eq!(outcome.record.status, ReleaseRunStatus::Complete);
    let receipt = outcome.receipt();
    assert!(receipt.published, "the release stays published");
    assert!(receipt.unverified, "the failure is recorded, not undone");
    assert!(receipt
        .errors
        .iter()
        .any(|error| error.contains("published but unverified")));
    assert_eq!(
        outcome.record.target("npm").expect("npm").state,
        RecordTargetState::Published
    );
    // Never unpublished: the destination is still recorded.
    assert_eq!(
        outcome
            .record
            .target("npm")
            .expect("npm")
            .destinations
            .len(),
        1
    );
}

const GATE_MANIFEST: &str = r#"[release]
changelog = "CHANGELOG.md"

[release.identities.app]
version-file = "Cargo.toml"
version-path = "package.version"
tag-format = "v{version}"

[release.gates]
pre = { command = "sh gates/source-commit.sh", stage = "pre" }
candidate = "sh gates/candidate-commit.sh"

[release.artifacts]
app = { task = "release:pack", path = "dist/app-*.tgz" }

[release.targets.tags]
kind = "tag"
"#;

/// A gate is an ordinary repo command or task, so the only thing that binds it
/// to this release is the commit the runner tells it about. The gate proves
/// that exact candidate (contract 054 §3).
#[test]
fn a_gate_proves_the_exact_candidate_commit_the_runner_binds() {
    let fixture = fixture("gate-candidate");
    single_identity_project(&fixture);
    write(&fixture.root, "effigy.toml", GATE_MANIFEST);
    write(
        &fixture.root,
        "gates/source-commit.sh",
        "#!/bin/sh\nprintf '%s\\n' \"$EFFIGY_RELEASE_COMMIT\" > source-commit.txt\n",
    );
    write(
        &fixture.root,
        "gates/candidate-commit.sh",
        "#!/bin/sh\nset -e\nprintf '%s\\n' \"$EFFIGY_RELEASE_COMMIT\" > gate-commit.txt\ngit rev-parse HEAD > tree-commit.txt\n",
    );
    commit_all(&fixture.root, "gate fixtures");
    git(&fixture.root, &["push"]);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    let certified = run(
        &fixture,
        &mut effects,
        ReleaseAction::Run,
        Some(ReleaseStage::Certify),
    );
    assert!(
        certified.succeeded(),
        "certify failed: {:?}",
        certified.record.errors
    );

    let read = |name: &str| {
        std::fs::read_to_string(fixture.root.join(name))
            .expect("gate wrote its answer")
            .trim()
            .to_owned()
    };
    let source = certified
        .record
        .source_commit
        .clone()
        .expect("source commit");
    let candidate = certified
        .record
        .candidate_commit
        .clone()
        .expect("candidate commit");
    assert_eq!(
        read("source-commit.txt"),
        source,
        "a `pre` gate proves the source commit"
    );
    assert_eq!(
        read("gate-commit.txt"),
        candidate,
        "a `certify` gate proves the prepared candidate"
    );
    assert_eq!(
        read("tree-commit.txt"),
        candidate,
        "the gate runs on the candidate commit"
    );
    assert_ne!(
        source, candidate,
        "prepare commits the version, so the candidate is not the source"
    );
}

/// A gate with no evidence for the candidate fails the Run where it runs: no
/// artifact is captured, nothing publishes, and a resume re-runs that gate once
/// the evidence exists — it does not re-run the gates that already passed.
#[test]
fn a_failed_gate_captures_nothing_and_a_resume_re_runs_it() {
    let fixture = fixture("gate-retry");
    single_identity_project(&fixture);
    write(&fixture.root, "effigy.toml", GATE_MANIFEST);
    write(&fixture.root, "gates/source-commit.sh", "#!/bin/sh\ntrue\n");
    // The evidence appears after the gate's first check, the way a pending
    // hosted run completes between invocations.
    write(
        &fixture.root,
        "gates/candidate-commit.sh",
        "#!/bin/sh\nset -e\ngit rev-parse HEAD > gated-commit.txt\nattempts=0\n[ -f evidence-attempts ] && attempts=$(cat evidence-attempts)\nattempts=$((attempts + 1))\nprintf '%s' \"$attempts\" > evidence-attempts\ntest \"$attempts\" -ge 2\n",
    );
    commit_all(&fixture.root, "gate fixtures");
    git(&fixture.root, &["push"]);

    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    let failed = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(failed.record.status, ReleaseRunStatus::Failed);
    assert!(
        failed
            .record
            .errors
            .iter()
            .any(|error| error.contains("gate `candidate` failed")),
        "{:?}",
        failed.record.errors
    );
    assert!(
        failed
            .record
            .gates
            .iter()
            .any(|gate| gate.name == "candidate" && !gate.passed),
        "{:?}",
        failed.record.gates
    );
    assert!(
        failed.record.artifacts.is_empty(),
        "a failed gate captures no artifacts"
    );
    assert!(
        !effects.tasks.iter().any(|task| task == "release:pack"),
        "the artifact task must not run behind a failed gate: {:?}",
        effects.tasks
    );
    assert!(
        remote_tags(&fixture).is_empty(),
        "nothing publishes behind a failed gate"
    );
    let candidate = failed
        .record
        .candidate_commit
        .clone()
        .expect("candidate commit");
    assert_eq!(
        std::fs::read_to_string(fixture.root.join("gated-commit.txt"))
            .expect("gate wrote the commit it checked")
            .trim(),
        candidate,
        "the failed gate checked the candidate commit"
    );
    assert_eq!(failed.record.stage, "prepare");

    // The evidence now exists, so the resume re-runs the failed gate and
    // continues: the gate that already passed is not run again.
    let source_gate_before = failed
        .record
        .gates
        .iter()
        .filter(|gate| gate.name == "pre" && gate.passed)
        .count();
    assert_eq!(source_gate_before, 1);
    let resumed = resume(&fixture, &mut effects);
    assert!(
        resumed.succeeded(),
        "resume failed: {:?}",
        resumed.record.errors
    );
    assert_eq!(resumed.record.status, ReleaseRunStatus::Complete);
    assert_eq!(
        resumed
            .record
            .gates
            .iter()
            .filter(|gate| gate.name == "pre")
            .count(),
        1,
        "a gate that already passed is not run again"
    );
    assert!(resumed
        .record
        .gates
        .iter()
        .any(|gate| gate.name == "candidate" && gate.passed));
    assert_eq!(artifact_digests(&resumed).len(), 1);
    assert_eq!(remote_tags(&fixture).get("v0.2.5"), Some(&candidate));
}

#[test]
fn long_gate_gets_fresh_settlement_budget() {
    use effigy_kernel::{
        ctx::*,
        observe::Observed,
        root::StateRoot,
        run::{self, EffectState, Phase},
        store::Store,
    };
    let fixture = fixture("long-gate-budget");
    single_identity_project(&fixture);
    write(
        &fixture.root,
        "gates/pre.sh",
        "#!/bin/sh\nsleep 1\necho pre\n",
    );
    commit_all(&fixture.root, "slow gate");
    git(&fixture.root, &["push"]);
    let mut effects = TestEffects::new(&fixture.root);
    let outcome = run_release_with_budget(
        &request(&fixture, ReleaseAction::Run, Some(ReleaseStage::PreGates)),
        &mut effects,
        &mut SilentGateObserver,
        std::time::Duration::from_millis(500),
    )
    .expect("long gate settles");
    assert!(outcome.succeeded());
    let op = OperationContext::new(
        Deadline::At(std::time::Instant::now() + std::time::Duration::from_secs(30)),
        CancelToken::default(),
        Limits {
            capture_tail: 65536,
            log_rotate: 8 << 20,
            log_keep: 2,
            line_max: 65536,
            queue_bytes: 1 << 20,
            probe_concurrency: 2,
        },
        EffectClass::Observe,
        Placement::Host,
    );
    let observe = op.observe().unwrap();
    let location = effigy_kernel::location::CheckoutLocation {
        root: fixture.root.clone(),
    };
    let Observed::Verified(root, _) =
        StateRoot::checkout_observe_in(&observe, &fixture.home, &location)
    else {
        panic!("state root")
    };
    let Observed::Verified(reader, _) = Store::read(&observe, &root) else {
        panic!("store")
    };
    let id = outcome.record.run_id.parse().unwrap();
    let Observed::Verified(summary, _) = run::summary(&reader, id) else {
        panic!("summary")
    };
    assert_eq!(summary.phase, Phase::Closed);
    assert_eq!(summary.cleanup_complete, Some(true));
    let Observed::Verified(effects, _) = run::effects(&reader, id) else {
        panic!("effects")
    };
    assert!(effects
        .iter()
        .all(|effect| effect.state != EffectState::Applied));
}

#[test]
fn interrupted_release_settles_without_advancing_stages() {
    let fixture = fixture("settle-only");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    let paused = run(
        &fixture,
        &mut effects,
        ReleaseAction::Run,
        Some(ReleaseStage::PreGates),
    );
    let session = ReleaseSession::open(&fixture.home, &fixture.root).unwrap();
    let state = session.state().unwrap();
    let id = new_run_id().unwrap();
    let mut run = session.begin(id, &mut ReportsOnly).unwrap();
    let mut record = paused.record.clone();
    record.run_id = id.to_string();
    state.write_record(&record, &mut run).unwrap();
    state.write_receipt(&record, &mut run).unwrap();
    run.set_engine_record(&serde_json::to_value(record.checkpoint(&state.record_path)).unwrap())
        .unwrap();
    drop(run);

    // Pending settlement is a journal observation. The recorded stage outcome
    // and both receipt surfaces stay as the Run recorded them.
    let before = read_release_observation(&fixture.home, &fixture.root)
        .unwrap()
        .expect("observation");
    assert_eq!(before.settlement, ReleaseSettlement::Interrupted);
    assert_eq!(before.record.status, ReleaseRunStatus::Paused);
    assert!(!before
        .record
        .errors
        .iter()
        .any(|e| e.contains("settlement")));
    assert_receipt_file_matches_command(&fixture, &paused.receipt_path);

    let settled = settle_release(&fixture.home, &fixture.root, &record.release_id).unwrap();
    assert_eq!(settled.run_id, id.to_string());
    assert_eq!(settled.stage, record.stage);
    assert_eq!(settled.status, ReleaseRunStatus::Paused);
    assert!(!settled.errors.iter().any(|e| e.contains("settlement")));
    let after = read_release_observation(&fixture.home, &fixture.root)
        .unwrap()
        .expect("observation");
    assert_eq!(after.settlement, ReleaseSettlement::Settled);
    assert_eq!(
        ReleaseReceipt::from_record(&settled),
        ReleaseReceipt::from_record(&after.record)
    );
    assert_receipt_file_matches_command(&fixture, &paused.receipt_path);
    assert!(!ReleaseReceipt::from_record(&settled).published);
    assert!(effects.pushes.is_empty());
}

#[test]
fn a_complete_run_with_pending_settlement_keeps_its_complete_receipt() {
    let fixture = fixture("settle-after-closeout");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    let complete = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert!(
        complete.succeeded(),
        "run failed: {:?}",
        complete.record.errors
    );
    let pushes = effects.commit_pushes.clone();

    // Interruption after the final durable checkpoint: the Run never settles.
    let session = ReleaseSession::open(&fixture.home, &fixture.root).unwrap();
    let state = session.state().unwrap();
    let id = new_run_id().unwrap();
    let mut run = session.begin(id, &mut ReportsOnly).unwrap();
    let mut record = complete.record.clone();
    record.run_id = id.to_string();
    state.write_record(&record, &mut run).unwrap();
    state.write_receipt(&record, &mut run).unwrap();
    run.set_engine_record(&serde_json::to_value(record.checkpoint(&state.record_path)).unwrap())
        .unwrap();
    drop(run);

    let pending = read_release_observation(&fixture.home, &fixture.root)
        .unwrap()
        .expect("observation");
    assert_eq!(pending.settlement, ReleaseSettlement::Interrupted);
    assert_eq!(pending.record.status, ReleaseRunStatus::Complete);
    let file = assert_receipt_file_matches_command(&fixture, &complete.receipt_path);
    assert_eq!(
        file["release"]["status"],
        ReleaseRunStatus::Complete.label()
    );

    // Settling adds no stage, publication or push.
    let settled = settle_release(&fixture.home, &fixture.root, &record.release_id).unwrap();
    assert_eq!(settled.status, ReleaseRunStatus::Complete);
    let after = read_release_observation(&fixture.home, &fixture.root)
        .unwrap()
        .expect("observation");
    assert_eq!(after.settlement, ReleaseSettlement::Settled);
    assert_receipt_file_matches_command(&fixture, &complete.receipt_path);
    assert_eq!(effects.commit_pushes, pushes);
}

#[test]
fn release_stage_child_receives_explicit_platform() {
    let fixture = fixture("stage-platform");
    single_identity_project(&fixture);
    let session = ReleaseSession::open(&fixture.home, &fixture.root).unwrap();
    let mut run = session
        .begin(new_run_id().unwrap(), &mut ReportsOnly)
        .unwrap();
    let effects =
        GitEffects::with_executable(&fixture.root, custody_fixture()).with_platform(Some("local"));
    let output = effects
        .execute_with_cleanup_budget(
            &mut run,
            vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf %s \"$EFFIGY_PLATFORM\"".into(),
            ],
            &fixture.root,
            &BTreeMap::new(),
            "platform fixture child",
            std::time::Duration::from_secs(5),
        )
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"local");
    run.finish(WorkloadOutcome::Succeeded).unwrap();
    run.settle(&session.cleanup().unwrap(), &mut ReportsOnly)
        .unwrap();
}

#[test]
fn process_cleanup_budget_starts_after_child_exit() {
    let fixture = fixture("process-cleanup-budget");
    single_identity_project(&fixture);
    let session = ReleaseSession::open(&fixture.home, &fixture.root).unwrap();
    let mut run = session
        .begin(new_run_id().unwrap(), &mut ReportsOnly)
        .unwrap();
    let effects = GitEffects::with_executable(&fixture.root, custody_fixture());
    let output = effects
        .execute_with_cleanup_budget(
            &mut run,
            vec!["/bin/sh".into(), "-c".into(), "sleep 1".into()],
            &fixture.root,
            &BTreeMap::new(),
            "slow fixture child",
            std::time::Duration::from_millis(500),
        )
        .unwrap();
    assert!(output.status.success());
    run.finish(WorkloadOutcome::Succeeded).unwrap();
    assert_eq!(
        run.settle(&session.cleanup().unwrap(), &mut ReportsOnly)
            .unwrap()
            .cleanup(),
        effigy_kernel::outcome::CleanupOutcome::Complete
    );
}

/// A `release decide` on a target that already records an outcome names that
/// outcome in words. The `Debug` variant name it used to print never reaches
/// the operator (effigy#402, Q-017).
#[test]
fn deciding_a_target_that_already_has_an_outcome_reads_it_in_words() {
    let rendered = super::not_an_unknown_publish("npm", RecordTargetState::Published).to_string();
    assert!(
        rendered.contains("release target `npm` records outcome `published`"),
        "{rendered}"
    );
    assert!(rendered.contains("rather than `unknown`"), "{rendered}");
    assert!(
        !rendered.contains("Published"),
        "no variant name reaches a person: {rendered}"
    );
    for state in [
        RecordTargetState::Pending,
        RecordTargetState::Unknown,
        RecordTargetState::Published,
        RecordTargetState::Failed,
    ] {
        let label = state.label();
        assert!(
            label.chars().all(|c| c.is_ascii_lowercase()),
            "a target state label reads as prose: {label}"
        );
    }
}

#[test]
fn a_stale_receipt_file_is_rewritten_when_the_run_is_reopened() {
    let fixture = fixture("receipt-repair");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".to_owned());
    let complete = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert!(
        complete.succeeded(),
        "run failed: {:?}",
        complete.record.errors
    );
    assert_receipt_file_matches_command(&fixture, &complete.receipt_path);

    // A crash between the record and receipt writes: the record moved on and
    // the receipt did not.
    let mut record = current_record(&fixture);
    record
        .errors
        .push("written after the last receipt".to_owned());
    std::fs::write(
        complete.receipt_path.with_file_name("record.json"),
        serde_json::to_vec_pretty(&record).unwrap(),
    )
    .unwrap();
    let stale = std::fs::read_to_string(&complete.receipt_path).unwrap();
    assert!(!stale.contains("written after the last receipt"));

    // Reopening the completed Run rewrites the file from the record, once.
    let resumed = resume(&fixture, &mut effects);
    assert!(
        resumed.succeeded(),
        "resume failed: {:?}",
        resumed.record.errors
    );
    assert_receipt_file_matches_command(&fixture, &resumed.receipt_path);
    let repaired = std::fs::read(&resumed.receipt_path).unwrap();
    let again = resume(&fixture, &mut effects);
    assert_eq!(std::fs::read(&again.receipt_path).unwrap(), repaired);
}

#[test]
fn an_unreadable_record_is_an_error_never_no_run() {
    let fixture = fixture("unreadable-record");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    let paused = run(
        &fixture,
        &mut effects,
        ReleaseAction::Run,
        Some(ReleaseStage::PreGates),
    );
    std::fs::write(
        paused.receipt_path.with_file_name("record.json"),
        b"{not json",
    )
    .unwrap();
    assert!(read_release_observation(&fixture.home, &fixture.root).is_err());
    assert!(release_receipt_for_run(&fixture.home, &fixture.root, None).is_err());
}

#[test]
fn a_missing_journal_beside_release_state_is_an_error_never_no_run() {
    let fixture = fixture("missing-journal");
    single_identity_project(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    let paused = run(
        &fixture,
        &mut effects,
        ReleaseAction::Run,
        Some(ReleaseStage::PreGates),
    );
    assert!(paused.succeeded(), "run failed: {:?}", paused.record.errors);

    // The checkout journal goes missing while the release record and receipt
    // remain. The loss is reported, never read as no Run.
    let state = fixture.root.join(".effigy/state");
    for name in ["kernel.db", "kernel.db-wal", "kernel.db-shm"] {
        let path = state.join(name);
        if path.exists() {
            std::fs::remove_file(&path).expect("remove journal file");
        }
    }
    assert!(paused.receipt_path.is_file());

    let error = read_release_observation(&fixture.home, &fixture.root)
        .expect_err("a lost journal beside release state is an error");
    let message = error.to_string();
    assert!(message.contains("journal is missing"), "{message}");
    assert!(
        message.contains("release state remains"),
        "the error names the durable state it protects: {message}"
    );
    assert!(release_receipt_for_run(&fixture.home, &fixture.root, None).is_err());
}

#[test]
fn a_checkout_with_no_release_state_still_has_no_run() {
    let fixture = fixture("missing-journal-fresh");
    single_identity_project(&fixture);
    // A state root with neither a journal nor release state belongs to a
    // checkout that never ran a release: no Run, not an error.
    ReleaseSession::open(&fixture.home, &fixture.root).expect("state root");
    assert!(fixture.root.join(".effigy/state").is_dir());
    assert!(!fixture.root.join(".effigy/state/kernel.db").exists());
    assert!(read_release_observation(&fixture.home, &fixture.root)
        .expect("a fresh checkout reads as no Run")
        .is_none());
}

#[cfg(test)]
mod settlement_tests {
    use super::super::effects::settlement_refusal;
    use effigy_kernel::{
        custody::{CaptureState, Closure, StopReport},
        observe::{AbsenceProof, Evidence, Observed, UnknownReason},
    };

    #[test]
    fn diagnostic_reasons_preserve_categories_without_payloads() {
        use super::settlement_reason;
        for payload in [
            "secret-adversarial-value",
            "unproven group closure; anchor=nonce:missing; secret-adversarial-value",
            "unproven group closure; anchor=secret-adversarial-value",
            "no live workload member to signal\nsecret-adversarial-value",
        ] {
            assert_eq!(
                settlement_reason(&UnknownReason::Inconsistent(payload.into())),
                "inconsistent:other"
            );
            assert_eq!(
                settlement_reason(&UnknownReason::Untrusted(payload.into())),
                "untrusted"
            );
        }
        assert_eq!(
            settlement_reason(&UnknownReason::Inconsistent(
                "no live workload member to signal".into()
            )),
            "inconsistent:no-live-workload-member"
        );
        assert_eq!(
            settlement_reason(&UnknownReason::Inconsistent(
                "unproven group closure; anchor=nonce:missing".into()
            )),
            "nonce:missing"
        );
        assert_eq!(
            settlement_reason(&UnknownReason::TimedOut {
                phase: "group closure of process group secret-adversarial-value".into()
            }),
            "timed-out:group-closure"
        );
        assert_eq!(
            settlement_reason(&UnknownReason::PermissionDenied),
            "permission-denied"
        );
    }

    #[test]
    fn settlement_trace_binds_phase_without_payloads() {
        use super::settlement_trace_line;
        let secret = "secret-adversarial-value";
        let report = StopReport {
            leader: Observed::Unknown(UnknownReason::Untrusted(secret.into())),
            group: Observed::Unknown(UnknownReason::Untrusted(secret.into())),
            capture: CaptureState::Complete,
            signals: vec![],
            residue: vec![UnknownReason::Untrusted(secret.into())],
        };
        let line = settlement_trace_line(secret, secret, &report, secret, secret, secret);
        assert_eq!(
            line,
            "release settlement: action=other; checkpoint=other; label=other; operation=other; leader=untrusted; group=untrusted; capture=complete; residue=1; outcome=other"
        );
        assert!(!line.contains(secret));
        let bound =
            settlement_trace_line("release git", "commit", &report, "run", "verify", "refused");
        assert_eq!(
            bound,
            "release settlement: action=run; checkpoint=verify; label=release git; operation=commit; leader=untrusted; group=untrusted; capture=complete; residue=1; outcome=refused"
        );
        assert!(!bound.contains(secret));
        let restore = settlement_trace_line(
            "release git",
            "restore",
            &report,
            "resume",
            "prepare",
            "refused",
        );
        assert!(restore.contains("operation=restore"));
        assert!(restore.contains("action=resume"));
        assert!(restore.contains("checkpoint=prepare"));
    }

    #[test]
    fn refusal_operation_attribution_is_fixed_and_bounded() {
        use super::super::effects::refusal_operation;
        use std::ffi::OsString;
        let argv = |operation: &str| ["git", "-C", "secret-path", operation].map(OsString::from);
        assert_eq!(
            refusal_operation("release git", &argv("symbolic-ref")),
            "symbolic-ref"
        );
        assert_eq!(
            refusal_operation("release git", &argv("rev-parse")),
            "rev-parse"
        );
        assert_eq!(
            refusal_operation("release task", &argv("symbolic-ref")),
            "other"
        );
        assert_eq!(
            refusal_operation("release git", &argv("secret-operation")),
            "other"
        );
    }

    #[test]
    fn settlement_refusal_matrix_and_redaction() {
        for group in 0..3 {
            for residue in 0..2 {
                for truncated in [false, true] {
                    let secret = "secret-adversarial-value";
                    let report = StopReport {
                        leader: Observed::Unknown(UnknownReason::Injected),
                        group: match group {
                            0 => Observed::Verified(
                                Closure,
                                Evidence::new("test".into(), None).unwrap(),
                            ),
                            1 => Observed::Absent(AbsenceProof::GroupEmpty { pgid: 1 }),
                            _ => Observed::Unknown(UnknownReason::Untrusted(secret.into())),
                        },
                        capture: if truncated {
                            CaptureState::Truncated(secret.into())
                        } else {
                            CaptureState::Complete
                        },
                        signals: vec![],
                        residue: if residue == 1 {
                            vec![UnknownReason::Untrusted(secret.into())]
                        } else {
                            vec![]
                        },
                    };
                    let result = settlement_refusal(&report, "symbolic-ref");
                    assert_eq!(result.is_none(), group != 2 && residue == 0 && !truncated);
                    if let Some(error) = result {
                        let text = error.to_string();
                        assert!(text.contains("release process closure or capture is unresolved"));
                        assert!(text.contains(if group == 2 {
                            "group: unknown"
                        } else {
                            "group: settled"
                        }));
                        assert!(text.contains(&format!("residue count: {residue}")));
                        assert!(text.contains(if truncated {
                            "capture: truncated"
                        } else {
                            "capture: complete"
                        }));
                        assert!(text.contains("stage=validate; operation=symbolic-ref"));
                        assert!(text.contains("leader=injected"));
                        assert!(!text.contains(secret));
                    }
                }
            }
        }
    }

    #[test]
    fn milestone_130acca8_unresolved_group_refuses_and_keeps_its_residue() {
        // The anchor-retirement refusal is one of these categories; each one
        // must still refuse, and residue is never dropped with the group.
        let refused = UnknownReason::Inconsistent("member generation unverified".into());
        let verified = || Observed::Verified(Closure, Evidence::new("test".into(), None).unwrap());
        let report = |group, residue: Vec<UnknownReason>| StopReport {
            leader: Observed::Unknown(UnknownReason::Injected),
            group,
            capture: CaptureState::Complete,
            signals: vec![],
            residue,
        };
        let unresolved = report(Observed::Unknown(refused.clone()), vec![refused.clone()]);
        let error = settlement_refusal(&unresolved, "rev-parse")
            .expect("an unresolved group refuses")
            .to_string();
        assert!(error.contains("group: unknown"), "{error}");
        assert!(error.contains("residue=[inconsistent:other]"), "{error}");
        assert!(!error.contains("member generation unverified"), "{error}");
        assert!(
            settlement_refusal(&report(verified(), vec![refused]), "rev-parse").is_some(),
            "a verified group never clears residue it did not account for"
        );
        assert!(
            settlement_refusal(&report(verified(), vec![]), "rev-parse").is_none(),
            "a verified group with no residue settles"
        );
    }
}

mod abort;
mod changelog_fragments;
mod fix_forward;
mod identity_selection;
