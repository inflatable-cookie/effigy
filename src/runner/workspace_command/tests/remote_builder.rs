//! Remote Linux workspace artifact builds, driven through a scripted transport.
//! No machine, Barge account or Colima VM is touched: the transport answers
//! each call from the test, and the host side is the real verification and
//! publish path.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use barge::run::{
    Fallback, LogRef, OutputRecord, OutputSpec, OutputStatus, Platform, RunOutcome, RunOwner,
    RunRequest, RunResult, RunStage,
};
use barge_machine::{FetchedOutput, OutputSelector, RunEvent};
use effigy_core::git_source::sha256_hex;

use crate::runner::container_command::barge_remote_build::{
    declared_outputs, execute, git_quoted_path, git_source, git_source_for_remote_task,
    outputs_cap, run_request, write_patch, Gate, GitSource, LeaseGuard, RemoteTransport, Settled,
    Site,
};
use crate::runner::error::RunnerError;

const TRIPLE: &str = "x86_64-unknown-linux-gnu";
const MACHINE: &str = "bazzite";
const LEASE: &str = "lease-1";
const BASE: &str = "2222222222222222222222222222222222222222";
const TREE: &str = "3333333333333333333333333333333333333333";
const VERSION: &str = "0.0.0-remote-test";
const IDENTITY: &str = "host-identity-test";
const SOURCE_DIGEST: &str = "closure-digest-test";

fn published_dir(checkout: &Path) -> PathBuf {
    checkout.join(".effigy/linux-release/artifacts")
}

fn published_binary(checkout: &Path) -> PathBuf {
    published_dir(checkout).join(format!("effigy-{TRIPLE}"))
}

fn binary() -> Vec<u8> {
    b"\x7fELF remote binary".to_vec()
}

/// The three role contents a successful remote build produces, in the order
/// `declared_outputs` names them: binary, receipt, sidecar.
fn produced() -> [Vec<u8>; 3] {
    let binary = binary();
    let receipt = format!(
        "release_triple={TRIPLE}\nsha256={}\nbuild_kind=workspace-artifact\n",
        sha256_hex(&binary)
    )
    .into_bytes();
    [binary, receipt, format!("{VERSION}\n").into_bytes()]
}

fn collected(spec: &OutputSpec, contents: &[u8]) -> OutputRecord {
    OutputRecord {
        path: spec.path.clone(),
        status: OutputStatus::Collected,
        bytes: Some(contents.len() as u64),
        sha256: Some(format!("sha256:{}", sha256_hex(contents))),
    }
}

fn run_result(outcome: RunOutcome, outputs: Vec<OutputRecord>) -> RunResult {
    RunResult {
        machine: MACHINE.into(),
        platform: Platform {
            os: "linux".into(),
            arch: "x86_64".into(),
        },
        repo: "https://example.invalid/effigy.git".into(),
        base: BASE.into(),
        patch_digest: None,
        tree: TREE.into(),
        toolchain: None,
        command: Vec::new(),
        cwd: None,
        started_ms: 1,
        finished_ms: 2,
        waking_ms: None,
        outcome,
        failed_stage: None,
        log: LogRef {
            digest: "sha256:log".into(),
            location: "/v1/runs/logs/run-1".into(),
        },
        area: None,
        outputs,
        source_mode: None,
        image: None,
        mode: None,
        labels: Vec::new(),
    }
}

fn source() -> GitSource {
    GitSource {
        repo: "https://example.invalid/effigy.git".into(),
        base: BASE.into(),
        tree: TREE.into(),
        dirty: true,
    }
}

fn request() -> RunRequest {
    run_request(
        &source(),
        RunOwner::Checkout(PathBuf::from("/unused/checkout")),
        "effigy",
        TRIPLE,
        &["sh".to_owned(), "-c".to_owned(), "build".to_owned()],
        Fallback::LocalAllowed,
    )
}

/// A transport whose answers the test scripts. `served` is what a fetch writes
/// for each declared output, in declaration order. `refuse_fetch` makes the
/// transport refuse a transfer the way Barge does when bytes do not match the
/// run record. `on_fetch` runs before each fetch, so a test can change the world
/// mid-transfer.
#[derive(Default)]
struct FakeRemote {
    outcome: RefCell<Option<Result<RunResult, String>>>,
    served: Vec<Vec<u8>>,
    refuse_fetch: Cell<bool>,
    on_fetch: Option<Box<dyn Fn()>>,
    return_failures: Cell<u32>,
    requests: RefCell<Vec<RunRequest>>,
    returned: RefCell<Vec<String>>,
    fetches: Cell<usize>,
}

impl RemoteTransport for FakeRemote {
    type Lease = String;

    fn lease_id(&self, lease: &String) -> String {
        lease.clone()
    }

    fn run(
        &self,
        lease: &String,
        request: &RunRequest,
        _cancel: &AtomicBool,
        events: &mut dyn FnMut(RunEvent),
    ) -> Result<RunResult, String> {
        assert_eq!(lease, LEASE, "the run uses the lease it was given");
        self.requests.borrow_mut().push(request.clone());
        events(RunEvent::Stage(RunStage::Running));
        self.outcome
            .borrow_mut()
            .take()
            .expect("the test scripts one outcome")
    }

    fn fetch(
        &self,
        _log: &LogRef,
        output: OutputSelector<'_>,
        dest: &Path,
    ) -> Result<FetchedOutput, String> {
        let OutputSelector::Path(path) = output else {
            panic!("remote builds fetch declared outputs by path");
        };
        if let Some(on_fetch) = &self.on_fetch {
            on_fetch();
        }
        self.fetches.set(self.fetches.get() + 1);
        if self.refuse_fetch.get() {
            return Err("remote output does not match its recorded digest".to_owned());
        }
        let index = declared_outputs(TRIPLE)
            .iter()
            .position(|spec| spec.path == path)
            .expect("a declared output");
        let bytes = self.served[index].clone();
        std::fs::write(dest, &bytes).map_err(|error| error.to_string())?;
        Ok(FetchedOutput {
            index,
            bytes: bytes.len() as u64,
            sha256: format!("sha256:{}", sha256_hex(&bytes)),
        })
    }

    fn return_lease(&self, lease: &String) -> Result<(), String> {
        if self.return_failures.get() > 0 {
            self.return_failures.set(self.return_failures.get() - 1);
            return Err("the machine refused the return".to_owned());
        }
        self.returned.borrow_mut().push(lease.clone());
        Ok(())
    }
}

/// The interruption flag and source-changed marker a build reads, shared with
/// the transport so a test can flip either one while the transfer runs.
struct Harness {
    cancel: std::sync::Arc<AtomicBool>,
    changed: std::rc::Rc<Cell<bool>>,
}

impl Harness {
    fn new() -> Self {
        Self {
            cancel: std::sync::Arc::new(AtomicBool::new(false)),
            changed: std::rc::Rc::new(Cell::new(false)),
        }
    }
}

fn drive_with(
    fake: &FakeRemote,
    checkout: &Path,
    staging: &Path,
    request: &RunRequest,
    harness: &Harness,
) -> Result<Settled, RunnerError> {
    let changed = harness.changed.clone();
    let unchanged = move || -> Result<(), RunnerError> {
        if changed.get() {
            Err(RunnerError::task_invocation(
                "workspace artifact source or host identity changed during the remote build; no artifact published",
            ))
        } else {
            Ok(())
        }
    };
    let gate = Gate {
        cancel: harness.cancel.as_ref(),
        unchanged: &unchanged,
    };
    let site = Site {
        checkout,
        triple: TRIPLE,
        active_version: VERSION,
        install_identity: IDENTITY,
        source_digest: SOURCE_DIGEST,
    };
    execute(
        fake,
        LeaseGuard::hold(fake, LEASE.to_owned()),
        MACHINE,
        request,
        &gate,
        &site,
        staging,
    )
}

fn drive(
    fake: &FakeRemote,
    checkout: &Path,
    staging: &Path,
    request: &RunRequest,
) -> Result<Settled, RunnerError> {
    drive_with(fake, checkout, staging, request, &Harness::new())
}

/// A fake whose run succeeded and whose three roles are all collected.
fn successful_fake() -> FakeRemote {
    let contents = produced();
    let outputs = declared_outputs(TRIPLE)
        .iter()
        .zip(&contents)
        .map(|(spec, contents)| collected(spec, contents))
        .collect();
    FakeRemote {
        outcome: RefCell::new(Some(Ok(run_result(
            RunOutcome::Exited { code: 0 },
            outputs,
        )))),
        served: contents.to_vec(),
        ..Default::default()
    }
}

#[test]
fn workspace_command_remote_build_publishes_verified_outputs_and_returns_the_lease() {
    let contents = produced();
    let specs = declared_outputs(TRIPLE);
    let fake = successful_fake();
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();

    let settled = drive(&fake, checkout.path(), staging.path(), &request()).unwrap();

    assert_eq!(settled, Settled::Published);
    let sent = fake.requests.borrow();
    assert_eq!(sent[0].outputs, specs, "the run declares the three roles");
    assert_eq!(sent[0].outputs_max_bytes, Some(outputs_cap()));
    assert_eq!(
        fake.fetches.get(),
        3,
        "each declared output is fetched once"
    );
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
    assert_eq!(
        std::fs::read(published_binary(checkout.path())).unwrap(),
        contents[0]
    );
    let receipt = std::fs::read_to_string(
        published_dir(checkout.path()).join(format!("effigy-{TRIPLE}.receipt")),
    )
    .unwrap();
    assert!(receipt.contains(&format!("source_closure_sha256={SOURCE_DIGEST}")));
    assert!(receipt.contains(&format!("remote_machine={MACHINE}")));
    assert_eq!(
        std::fs::read_to_string(
            published_dir(checkout.path()).join(format!("effigy-{TRIPLE}.active-version"))
        )
        .unwrap()
        .trim(),
        VERSION
    );
}

#[test]
fn workspace_command_remote_build_refused_transfer_fails_closed_and_keeps_the_prior_artifact() {
    // Barge refuses the transfer because the bytes do not match the record.
    let fake = successful_fake();
    fake.refuse_fetch.set(true);
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(published_dir(checkout.path())).unwrap();
    std::fs::write(published_binary(checkout.path()), b"the prior valid build").unwrap();

    let error = drive(&fake, checkout.path(), staging.path(), &request()).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("does not match its recorded digest"),
        "{error}"
    );
    assert!(error.to_string().contains(MACHINE), "{error}");
    assert_eq!(
        std::fs::read(published_binary(checkout.path())).unwrap(),
        b"the prior valid build",
        "a mismatched output never replaces the prior artifact"
    );
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
}

#[test]
fn workspace_command_remote_build_missing_declared_output_fails_closed_before_any_fetch() {
    let contents = produced();
    let specs = declared_outputs(TRIPLE);
    let mut outputs: Vec<OutputRecord> = specs
        .iter()
        .zip(&contents)
        .map(|(spec, contents)| collected(spec, contents))
        .collect();
    outputs[2] = OutputRecord {
        path: specs[2].path.clone(),
        status: OutputStatus::Missing,
        bytes: None,
        sha256: None,
    };
    let fake = FakeRemote {
        outcome: RefCell::new(Some(Ok(run_result(
            RunOutcome::Exited { code: 0 },
            outputs,
        )))),
        served: contents.to_vec(),
        ..Default::default()
    };
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();

    let error = drive(&fake, checkout.path(), staging.path(), &request()).unwrap_err();

    assert!(error.to_string().contains("was not collected"), "{error}");
    assert_eq!(
        fake.fetches.get(),
        0,
        "nothing is fetched once a record is missing"
    );
    assert!(!published_binary(checkout.path()).exists());
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
}

#[test]
fn workspace_command_remote_build_interrupted_during_transfer_publishes_nothing() {
    let harness = Harness::new();
    let mut fake = successful_fake();
    // An interrupt arrives while the outputs are still being transferred.
    let flag = harness.cancel.clone();
    fake.on_fetch = Some(Box::new(move || {
        flag.store(true, std::sync::atomic::Ordering::SeqCst)
    }));
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(published_dir(checkout.path())).unwrap();
    std::fs::write(published_binary(checkout.path()), b"the prior valid build").unwrap();

    let error =
        drive_with(&fake, checkout.path(), staging.path(), &request(), &harness).unwrap_err();

    assert!(
        error.to_string().contains("interrupted before publication"),
        "{error}"
    );
    assert_eq!(
        std::fs::read(published_binary(checkout.path())).unwrap(),
        b"the prior valid build",
        "an interrupt during transfer never publishes"
    );
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
}

#[test]
fn workspace_command_remote_build_source_change_during_transfer_publishes_nothing() {
    let harness = Harness::new();
    let mut fake = successful_fake();
    // A tracked file is edited while the outputs are still being transferred.
    let changed = harness.changed.clone();
    fake.on_fetch = Some(Box::new(move || changed.set(true)));
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(published_dir(checkout.path())).unwrap();
    std::fs::write(published_binary(checkout.path()), b"the prior valid build").unwrap();

    let error =
        drive_with(&fake, checkout.path(), staging.path(), &request(), &harness).unwrap_err();

    assert!(
        error
            .to_string()
            .contains("changed during the remote build"),
        "{error}"
    );
    assert_eq!(
        std::fs::read(published_binary(checkout.path())).unwrap(),
        b"the prior valid build",
        "a source change during transfer never publishes"
    );
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
}

#[test]
fn workspace_command_remote_infrastructure_failure_before_start_falls_back_and_returns_the_lease() {
    let fake = FakeRemote {
        outcome: RefCell::new(Some(Ok(run_result(
            RunOutcome::Infrastructure {
                stage: RunStage::Waking,
                reason: "wake timed out".into(),
            },
            Vec::new(),
        )))),
        ..Default::default()
    };
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();

    let settled = drive(&fake, checkout.path(), staging.path(), &request()).unwrap();

    let Settled::FallBackLocal { reason } = settled else {
        panic!("a confirmed pre-start infrastructure failure falls back");
    };
    assert!(
        reason.contains(MACHINE) && reason.contains("waking"),
        "{reason}"
    );
    assert_eq!(fake.fetches.get(), 0);
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
    assert!(!published_binary(checkout.path()).exists());
}

#[test]
fn workspace_command_remote_build_failure_after_start_fails_closed_without_fallback() {
    let fake = FakeRemote {
        outcome: RefCell::new(Some(Ok(run_result(
            RunOutcome::Infrastructure {
                stage: RunStage::Running,
                reason: "daemon lost the run".into(),
            },
            Vec::new(),
        )))),
        ..Default::default()
    };
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();

    let error = drive(&fake, checkout.path(), staging.path(), &request()).unwrap_err();

    assert!(
        error.to_string().contains("log: /v1/runs/logs/run-1"),
        "{error}"
    );
    assert!(error.to_string().contains("not retried"), "{error}");
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
}

#[test]
fn workspace_command_remote_build_nonzero_exit_fails_closed_and_names_the_machine_and_log() {
    let fake = FakeRemote {
        outcome: RefCell::new(Some(Ok(run_result(
            RunOutcome::Exited { code: 101 },
            Vec::new(),
        )))),
        ..Default::default()
    };
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();

    let error = drive(&fake, checkout.path(), staging.path(), &request()).unwrap_err();

    let text = error.to_string();
    assert!(text.contains("exited with status 101"), "{text}");
    assert!(
        text.contains(MACHINE) && text.contains("/v1/runs/logs/run-1"),
        "{text}"
    );
    assert_eq!(fake.fetches.get(), 0);
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
    assert!(!published_binary(checkout.path()).exists());
}

#[test]
fn workspace_command_remote_build_unknown_post_start_error_fails_closed_without_retry() {
    let fake = FakeRemote {
        outcome: RefCell::new(Some(Err(
            "connection reset after the run started".to_owned()
        ))),
        ..Default::default()
    };
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();

    let error = drive(&fake, checkout.path(), staging.path(), &request()).unwrap_err();

    let text = error.to_string();
    assert!(text.contains("no confirmed outcome"), "{text}");
    assert!(text.contains(MACHINE), "{text}");
    assert!(text.contains("not retried"), "{text}");
    assert_eq!(
        fake.requests.borrow().len(),
        1,
        "an unknown outcome is never repeated"
    );
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
}

#[test]
fn workspace_command_remote_lease_return_retry_recovers_on_the_success_path() {
    let fake = successful_fake();
    fake.return_failures.set(1);
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();

    let settled = drive(&fake, checkout.path(), staging.path(), &request()).unwrap();

    assert_eq!(settled, Settled::Published);
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
}

#[test]
fn workspace_command_remote_lease_return_failure_on_success_stops_before_publish() {
    let fake = successful_fake();
    // The release makes two attempts and the guard's drop makes a third: every
    // attempt must fail for the slot to stay held.
    fake.return_failures.set(3);
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();

    let error = drive(&fake, checkout.path(), staging.path(), &request()).unwrap_err();

    let text = error.to_string();
    assert!(text.contains("could not be returned"), "{text}");
    assert!(text.contains("barge run status"), "{text}");
    assert_eq!(
        fake.fetches.get(),
        0,
        "no output is fetched while the slot is still held"
    );
    assert!(!published_binary(checkout.path()).exists());
    assert!(
        fake.returned.borrow().is_empty(),
        "the failed return is not recorded as returned"
    );
}

#[test]
fn workspace_command_remote_lease_return_failure_on_fallback_does_not_fall_back() {
    let fake = FakeRemote {
        outcome: RefCell::new(Some(Ok(run_result(
            RunOutcome::Infrastructure {
                stage: RunStage::Waking,
                reason: "wake timed out".into(),
            },
            Vec::new(),
        )))),
        // Two release attempts and the guard's drop attempt: all must fail.
        return_failures: Cell::new(3),
        ..Default::default()
    };
    let checkout = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();

    let error = drive(&fake, checkout.path(), staging.path(), &request()).unwrap_err();

    assert!(
        error.to_string().contains("could not be returned"),
        "a held slot never proceeds to a local fallback: {error}"
    );
    assert!(fake.returned.borrow().is_empty());
}

#[test]
fn workspace_command_remote_lease_is_returned_when_the_build_is_dropped_early() {
    let fake = FakeRemote::default();
    {
        let _held = LeaseGuard::hold(&fake, LEASE.to_owned());
    }
    assert_eq!(*fake.returned.borrow(), vec![LEASE.to_owned()]);
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "effigy test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "effigy test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_repo_with_origin() -> tempfile::TempDir {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet"]);
    git(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/effigy.git",
        ],
    );
    std::fs::write(repo.path().join("kept.txt"), "one\n").unwrap();
    git(repo.path(), &["add", "kept.txt"]);
    git(repo.path(), &["commit", "--quiet", "-m", "base"]);
    repo
}

#[test]
fn workspace_command_remote_source_reproduces_a_clean_checkout_as_its_head() {
    let repo = git_repo_with_origin();

    let clean = git_source(repo.path())
        .unwrap()
        .expect("a checkout with origin and HEAD");

    assert!(!clean.dirty, "a clean checkout's tree is its HEAD's tree");
    assert_eq!(clean.repo, "https://example.invalid/effigy.git");
}

#[test]
fn workspace_command_remote_source_carries_dirty_tracked_files_and_keeps_untracked_secrets_home() {
    let repo = git_repo_with_origin();
    let clean = git_source(repo.path()).unwrap().expect("a checkout");

    // A dirty tracked file, a newly staged file, and an untracked, non-ignored
    // secret that must never leave the host.
    std::fs::write(repo.path().join("kept.txt"), "two\n").unwrap();
    std::fs::write(repo.path().join("staged.txt"), "staged\n").unwrap();
    git(repo.path(), &["add", "staged.txt"]);
    std::fs::write(repo.path().join("secret.env"), "TOKEN=do-not-send\n").unwrap();

    let dirty = git_source(repo.path()).unwrap().expect("still a checkout");
    assert!(dirty.dirty);
    assert_eq!(dirty.base, clean.base);
    assert_ne!(dirty.tree, clean.tree);

    // The tree the machine receives holds the tracked content, never the secret.
    let listing = Command::new("git")
        .current_dir(repo.path())
        .args(["ls-tree", "-r", "--name-only", &dirty.tree])
        .output()
        .unwrap();
    let names = String::from_utf8_lossy(&listing.stdout);
    assert!(names.contains("staged.txt"), "{names}");
    assert!(!names.contains("secret.env"), "{names}");
    let kept = Command::new("git")
        .current_dir(repo.path())
        .args(["show", &format!("{}:kept.txt", dirty.tree)])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&kept.stdout), "two\n");

    let patch = repo.path().join("source.patch");
    write_patch(repo.path(), &dirty, &patch).unwrap();
    let text = std::fs::read_to_string(&patch).unwrap();
    assert!(
        text.contains("+two") && text.contains("staged.txt"),
        "{text}"
    );
    assert!(
        !text.contains("secret.env") && !text.contains("do-not-send"),
        "the patch carries no untracked content: {text}"
    );

    // The checkout's own index is untouched by building the tree.
    let status = Command::new("git")
        .current_dir(repo.path())
        .args(["diff", "--cached", "--name-only"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&status.stdout).trim(),
        "staged.txt",
        "only the user's own staging remains"
    );
}

#[test]
fn workspace_command_remote_source_without_origin_is_not_remotely_placeable() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet"]);
    std::fs::write(repo.path().join("kept.txt"), "one\n").unwrap();
    git(repo.path(), &["add", "kept.txt"]);
    git(repo.path(), &["commit", "--quiet", "-m", "base"]);

    assert!(git_source(repo.path()).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn workspace_command_remote_source_ships_a_tracked_in_repo_symlink_as_a_git_link() {
    let repo = git_repo_with_origin();
    std::fs::create_dir_all(repo.path().join(".agents/skills/impeccable")).unwrap();
    std::fs::write(
        repo.path().join(".agents/skills/impeccable/SKILL.md"),
        "skill\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo.path().join(".claude/skills")).unwrap();
    std::os::unix::fs::symlink(
        "../../.agents/skills/impeccable",
        repo.path().join(".claude/skills/impeccable"),
    )
    .unwrap();
    git(repo.path(), &["add", "."]);
    git(repo.path(), &["commit", "--quiet", "-m", "skills"]);

    let clean = git_source_for_remote_task(repo.path())
        .unwrap()
        .expect("a checkout with origin and HEAD");
    assert!(
        !clean.dirty,
        "a clean checkout with a tracked in-repo link is its HEAD's tree"
    );

    // The machine's tree holds the link as Git stores one: a 120000 blob whose
    // content is the target text, not the bytes the target names.
    let entry = Command::new("git")
        .current_dir(repo.path())
        .args(["ls-tree", &clean.tree, "--", ".claude/skills/impeccable"])
        .output()
        .unwrap();
    let listing = String::from_utf8_lossy(&entry.stdout);
    assert!(listing.starts_with("120000 blob "), "{listing}");
    let target = Command::new("git")
        .current_dir(repo.path())
        .args(["show", &format!("{}:.claude/skills/impeccable", clean.tree)])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&target.stdout),
        "../../.agents/skills/impeccable"
    );

    // The release artifact contract still refuses the same link.
    assert!(git_source(repo.path()).is_err());
}

#[cfg(unix)]
#[test]
fn workspace_command_remote_source_refuses_an_out_of_repo_symlink_and_names_it() {
    let repo = git_repo_with_origin();
    std::os::unix::fs::symlink("../../../etc/passwd", repo.path().join("escape")).unwrap();
    git(repo.path(), &["add", "escape"]);
    git(repo.path(), &["commit", "--quiet", "-m", "escape"]);

    let error = git_source_for_remote_task(repo.path())
        .err()
        .expect("an out-of-repo link is refused")
        .to_string();
    assert!(error.contains("points outside the checkout"), "{error}");
}

/// The paths a tree holds, sorted, as `git ls-tree` names them.
fn tree_paths(dir: &Path, tree: &str) -> Vec<String> {
    let listing = Command::new("git")
        .current_dir(dir)
        .args(["ls-tree", "-r", "--name-only", tree])
        .output()
        .unwrap();
    assert!(listing.status.success());
    let mut names: Vec<String> = String::from_utf8_lossy(&listing.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    names.sort();
    names
}

#[test]
fn workspace_command_remote_source_drops_a_staged_deletion_from_the_remote_tree() {
    let repo = git_repo_with_origin();
    std::fs::write(repo.path().join("gone.txt"), "to be deleted\n").unwrap();
    git(repo.path(), &["add", "gone.txt"]);
    git(repo.path(), &["commit", "--quiet", "-m", "add gone"]);
    // The deletion is staged, so the file is absent from the closure's
    // inventory and from the working tree.
    git(repo.path(), &["rm", "--quiet", "gone.txt"]);

    let source = git_source(repo.path()).unwrap().expect("a checkout");

    assert_eq!(
        tree_paths(repo.path(), &source.tree),
        vec!["kept.txt".to_owned()],
        "the remote tree holds exactly the closure, so the staged deletion is absent"
    );
    assert!(source.dirty, "the deletion makes the tree differ from HEAD");
    let patch = repo.path().join("source.patch");
    write_patch(repo.path(), &source, &patch).unwrap();
    let text = std::fs::read_to_string(&patch).unwrap();
    assert!(
        text.contains("deleted file mode") && text.contains("gone.txt"),
        "the patch removes the file on the machine: {text}"
    );
}

#[test]
fn workspace_command_remote_source_leaves_excluded_tracked_paths_out_of_the_remote_tree() {
    let repo = tempfile::tempdir().unwrap();
    git(repo.path(), &["init", "--quiet"]);
    git(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/effigy.git",
        ],
    );
    std::fs::write(repo.path().join("kept.txt"), "one\n").unwrap();
    // Tracked, but excluded from the authorized closure by the staging rules.
    std::fs::write(repo.path().join(".env"), "SECRET=1\n").unwrap();
    std::fs::create_dir_all(repo.path().join(".effigy")).unwrap();
    std::fs::write(repo.path().join(".effigy/state.json"), "{}\n").unwrap();
    git(
        repo.path(),
        &["add", "kept.txt", ".env", ".effigy/state.json"],
    );
    git(repo.path(), &["commit", "--quiet", "-m", "base"]);

    let source = git_source(repo.path()).unwrap().expect("a checkout");

    assert_eq!(
        tree_paths(repo.path(), &source.tree),
        vec!["kept.txt".to_owned()],
        "excluded tracked paths never reach the remote work tree"
    );
    assert!(
        source.dirty,
        "removing the excluded paths differs from the HEAD tree, so a patch deletes them remotely"
    );
    let patch = repo.path().join("source.patch");
    write_patch(repo.path(), &source, &patch).unwrap();
    let text = std::fs::read_to_string(&patch).unwrap();
    // The patch removes both paths on the machine. A deletion hunk repeats the
    // committed content, which the base history already carries; the work tree is
    // what the closure controls, and it does not contain these paths.
    assert!(
        text.contains(".env") && text.contains(".effigy/state.json"),
        "{text}"
    );
    assert_eq!(text.matches("deleted file mode").count(), 2, "{text}");
}

#[test]
fn workspace_command_remote_task_source_ships_untracked_files_and_keeps_untracked_secrets_home() {
    let repo = git_repo_with_origin();
    // A tracked edit that declares a new module, the new module beside it, and an
    // executable script: local execution compiles all of them, so a general remote
    // task ships all of them.
    std::fs::write(repo.path().join("kept.txt"), "two\n").unwrap();
    std::fs::create_dir_all(repo.path().join("src")).unwrap();
    std::fs::write(repo.path().join("src/new_mod.rs"), "pub fn fresh() {}\n").unwrap();
    std::fs::create_dir_all(repo.path().join("scripts")).unwrap();
    std::fs::write(repo.path().join("scripts/run.sh"), "#!/bin/sh\necho hi\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            repo.path().join("scripts/run.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    // Never sent: ignored, Effigy's own state, local secret files and a link.
    std::fs::write(repo.path().join(".gitignore"), "target/\n").unwrap();
    std::fs::create_dir_all(repo.path().join("target")).unwrap();
    std::fs::write(repo.path().join("target/ignored.rs"), "ignored\n").unwrap();
    std::fs::create_dir_all(repo.path().join(".effigy")).unwrap();
    std::fs::write(repo.path().join(".effigy/state.json"), "{}\n").unwrap();
    std::fs::write(repo.path().join(".env"), "TOKEN=root\n").unwrap();
    std::fs::write(repo.path().join(".env.local"), "TOKEN=local\n").unwrap();
    std::fs::create_dir_all(repo.path().join("sub")).unwrap();
    std::fs::write(repo.path().join("sub/secret.env"), "TOKEN=nested\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(repo.path().join("kept.txt"), repo.path().join("link.txt")).unwrap();

    let source = git_source_for_remote_task(repo.path())
        .unwrap()
        .expect("still a checkout");

    assert!(source.dirty, "an untracked source file differs from HEAD");
    assert_eq!(
        tree_paths(repo.path(), &source.tree),
        vec![
            ".gitignore".to_owned(),
            "kept.txt".to_owned(),
            "scripts/run.sh".to_owned(),
            "src/new_mod.rs".to_owned(),
        ],
        "the tree is the whole working-tree closure and nothing else"
    );
    #[cfg(unix)]
    {
        let listing = Command::new("git")
            .current_dir(repo.path())
            .args(["ls-tree", "-r", &source.tree])
            .output()
            .unwrap();
        let entries = String::from_utf8_lossy(&listing.stdout).into_owned();
        let script = entries
            .lines()
            .find(|line| line.ends_with("\tscripts/run.sh"))
            .unwrap_or_else(|| panic!("`scripts/run.sh` is in the tree: {entries}"));
        assert!(
            script.starts_with("100755 "),
            "the untracked executable keeps its mode: {script}"
        );
    }

    let patch = repo.path().join("source.patch");
    write_patch(repo.path(), &source, &patch).unwrap();
    let text = std::fs::read_to_string(&patch).unwrap();
    assert!(
        text.contains("+two") && text.contains("src/new_mod.rs") && text.contains("scripts/run.sh"),
        "the patch carries the dirty edit and both untracked source files: {text}"
    );
    for secret in [
        "secret.env",
        "do-not-send",
        ".env.local",
        ".effigy/state.json",
        "target/ignored.rs",
        "link.txt",
    ] {
        assert!(
            !text.contains(secret),
            "the patch carries no `{secret}`: {text}"
        );
    }

    // The release artifact contract is untouched: its tree stays tracked-only,
    // so neither the untracked source nor the untracked `.gitignore` appears.
    let tracked = git_source(repo.path()).unwrap().expect("still a checkout");
    assert_eq!(
        tree_paths(repo.path(), &tracked.tree),
        vec!["kept.txt".to_owned()]
    );
}

#[cfg(unix)]
#[test]
fn workspace_command_remote_task_source_never_reads_an_ignored_file_behind_a_backslash_name() {
    let repo = git_repo_with_origin();
    // `private/` is ignored, and it holds the secret. The untracked entry Git
    // lists is a different file whose name carries a literal backslash: naming
    // the listed path exactly is what keeps the ignored bytes home.
    std::fs::write(repo.path().join(".gitignore"), "private/\n").unwrap();
    git(repo.path(), &["add", ".gitignore"]);
    git(repo.path(), &["commit", "--quiet", "-m", "ignore private"]);
    std::fs::create_dir_all(repo.path().join("private")).unwrap();
    std::fs::write(repo.path().join("private/data.txt"), "TOKEN=never-sent\n").unwrap();
    std::fs::write(repo.path().join("private\\data.txt"), "benign\n").unwrap();

    let source = git_source_for_remote_task(repo.path())
        .unwrap()
        .expect("still a checkout");

    // `git ls-tree` quotes an unusual name, so the names are read NUL-separated.
    let listing = Command::new("git")
        .current_dir(repo.path())
        .args(["ls-tree", "-r", "--name-only", "-z", &source.tree])
        .output()
        .unwrap();
    let entries = listing.stdout;
    let tree_names: Vec<String> = entries
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    assert_eq!(
        tree_names,
        vec![
            ".gitignore".to_owned(),
            "kept.txt".to_owned(),
            "private\\data.txt".to_owned(),
        ],
        "the tree carries the listed name and never the ignored path"
    );
    let shown = Command::new("git")
        .current_dir(repo.path())
        .args(["show", &format!("{}:private\\data.txt", source.tree)])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&shown.stdout),
        "benign\n",
        "the entry carries the listed file's own bytes"
    );

    let patch = repo.path().join("source.patch");
    write_patch(repo.path(), &source, &patch).unwrap();
    let text = std::fs::read_to_string(&patch).unwrap();
    assert!(
        text.contains("+benign"),
        "the patch carries the untracked file's own content: {text}"
    );
    assert!(
        !text.contains("never-sent") && !text.contains("private/data.txt"),
        "the patch carries nothing from the ignored directory: {text}"
    );
}

#[test]
fn workspace_command_remote_source_quotes_paths_for_gits_stdin_paths_input() {
    // `hash-object --stdin-paths` is line-oriented and dequotes a line that
    // starts with a quote, so every path is sent in Git's own quoted form.
    assert_eq!(git_quoted_path("src/new_mod.rs"), "\"src/new_mod.rs\"");
    assert_eq!(
        git_quoted_path("\"private/data.txt\""),
        "\"\\\"private/data.txt\\\"\"",
        "a name that is itself quoted cannot be read as quoted input"
    );
    assert_eq!(git_quoted_path("a\\b"), "\"a\\\\b\"");
    assert_eq!(
        git_quoted_path("caf\u{e9}.txt"),
        "\"caf\\303\\251.txt\"",
        "non-ASCII bytes are escaped, never re-encoded"
    );
    assert_eq!(git_quoted_path("tab\there"), "\"tab\\there\"");
    assert_eq!(git_quoted_path("bell\u{7}"), "\"bell\\a\"");
    assert_eq!(git_quoted_path("ctl\u{1}7"), "\"ctl\\0017\"");
}

#[cfg(unix)]
#[test]
fn workspace_command_remote_task_source_never_reads_an_ignored_file_behind_a_quoted_name() {
    let repo = git_repo_with_origin();
    // `private/` is ignored and holds the secret. The untracked entry Git lists
    // is a different file whose whole name is literally `"private/data.txt"`: a
    // directory named `"private` and a file named `data.txt"`. Sent raw to
    // `hash-object --stdin-paths`, Git would dequote it to the ignored path.
    std::fs::write(repo.path().join(".gitignore"), "private/\n").unwrap();
    git(repo.path(), &["add", ".gitignore"]);
    git(repo.path(), &["commit", "--quiet", "-m", "ignore private"]);
    std::fs::create_dir_all(repo.path().join("private")).unwrap();
    std::fs::write(repo.path().join("private/data.txt"), "TOKEN=never-sent\n").unwrap();
    std::fs::create_dir_all(repo.path().join("\"private")).unwrap();
    std::fs::write(repo.path().join("\"private/data.txt\""), "benign\n").unwrap();

    let source = git_source_for_remote_task(repo.path())
        .unwrap()
        .expect("still a checkout");

    // `git ls-tree` quotes an unusual name, so the tree is read NUL-separated and
    // the entry's own object is fetched by id rather than by a path expression.
    let listing = Command::new("git")
        .current_dir(repo.path())
        .args(["ls-tree", "-r", "-z", &source.tree])
        .output()
        .unwrap();
    let raw = listing.stdout;
    let mut names = Vec::new();
    let mut objects = Vec::new();
    for entry in raw
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let text = String::from_utf8_lossy(entry).into_owned();
        let (meta, name) = text.split_once('\t').expect("a tree entry has a path");
        names.push(name.to_owned());
        objects.push(
            meta.split_whitespace()
                .nth(2)
                .expect("a tree entry has an object")
                .to_owned(),
        );
    }
    assert_eq!(
        names,
        vec![
            // A quote sorts before `.` in the tree's byte order.
            "\"private/data.txt\"".to_owned(),
            ".gitignore".to_owned(),
            "kept.txt".to_owned(),
        ],
        "the tree carries the listed name and never the ignored path"
    );
    let quoted = names
        .iter()
        .position(|name| name == "\"private/data.txt\"")
        .expect("the quoted name is a tree entry");
    let shown = Command::new("git")
        .current_dir(repo.path())
        .args(["cat-file", "blob", &objects[quoted]])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&shown.stdout),
        "benign\n",
        "the entry carries the listed file's own bytes"
    );

    let patch = repo.path().join("source.patch");
    write_patch(repo.path(), &source, &patch).unwrap();
    let text = std::fs::read_to_string(&patch).unwrap();
    assert!(
        text.contains("+benign"),
        "the patch carries the untracked file's own content: {text}"
    );
    assert!(
        !text.contains("never-sent"),
        "the patch carries nothing from the ignored directory: {text}"
    );
}
