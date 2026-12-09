//! Remote placement of the Linux workspace artifact build on a Barge machine.
//!
//! When `run-targets.json` declares a remote machine for the requested Linux
//! target, the same builder script runs in a private work tree on that machine.
//! A release artifact build receives exactly the authorized source closure of the
//! checkout: tracked files at their working-tree bytes, the set the closure digest
//! covers. Untracked files, ignored files and excluded paths never enter that
//! tree or its patch, so they never leave the host. A general remote task uses
//! `git_source_for_remote_task` instead, whose closure also carries the checkout's
//! untracked, non-ignored source files (effigy#1244). The three artifact roles
//! come back as declared outputs. Each is checked against the size and digest the
//! machine recorded, and the checkout and host identity are rechecked after the
//! transfer and before the atomic publish. Partial or unverified bytes never
//! reach the artifact path.
//!
//! Fallback follows Barge's rule. A confirmed infrastructure failure before the
//! command starts falls back to local placement. Any outcome after start is an
//! unknown or failed execution: the build fails closed, names the machine, stage
//! and log, and is never repeated. The machine lease is returned before any
//! outcome is acted on; a return that still fails stops the build with a
//! recovery diagnosis instead of reporting success.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use barge::run::{
    Capabilities, Fallback, LogRef, MachineLease, OutputRecord, OutputSpec, OutputStatus,
    PlatformConstraint, RunOutcome, RunOwner, RunRequest, RunResult, RunSource, RunStage,
    RunTargetsView,
};
use barge::Barge;
use barge_machine::{FetchedOutput, OutputSelector, RunEvent};
use effigy_containers::{
    ARTIFACT_BINARY_CAP_BYTES, ARTIFACT_RECEIPT_CAP_BYTES, ARTIFACT_SIDECAR_CAP_BYTES,
};
use effigy_core::git_exec::{git_capture, git_spawn_piped};

use crate::runner::error::RunnerError;

use super::workspace_artifact_source;

/// The build tree a remote run uses, relative to its work tree. The builder
/// script reads it from `EFFIGY_ARTIFACT_BUILD_TREE`, so the remote build keeps
/// its intermediates inside the work tree the declared outputs are read from.
const REMOTE_BUILD_TREE: &str = ".effigy-remote-build";
/// The source the builder script compiles: the remote work tree itself.
const REMOTE_SOURCE: &str = ".";
const RUN_BUDGET: Duration = Duration::from_secs(3600);
/// The receipt's declared digest names the binary; these three roles come back.
const ROLES: [&str; 3] = ["effigy", "effigy.receipt", "effigy.active-version"];

/// The Git identity a remote build reproduces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct GitSource {
    /// `origin`'s URL, which the machine's mirror is keyed by.
    pub(in crate::runner) repo: String,
    /// HEAD's commit, the base the machine starts from.
    pub(in crate::runner) base: String,
    /// The tree of the source closure this run ships.
    pub(in crate::runner) tree: String,
    /// Whether `tree` differs from the base's tree, so a patch carries the rest.
    pub(in crate::runner) dirty: bool,
}

/// A remote lease reserved for this build, with the request it will run.
#[derive(Debug)]
pub(in crate::runner) struct RemotePlacement {
    pub(in crate::runner) barge: Barge,
    pub(in crate::runner) lease: MachineLease,
    pub(in crate::runner) machine: String,
    pub(in crate::runner) request: RunRequest,
    pub(in crate::runner) source: GitSource,
}

/// Whether the run targets declare at least one remote machine. Only then does a
/// build consider remote placement at all. A declared machine Barge cannot read
/// still counts: it is a remote the operator asked for, and Barge reports it.
pub(in crate::runner) fn remote_targets_declared(targets: &RunTargetsView) -> bool {
    !targets.remote_targets().is_empty() || !targets.skipped_remote_targets().is_empty()
}

/// The checkout's Git identity, or `None` when it has no `origin` or no HEAD to
/// name it by. Without one, a build has nothing a machine can reproduce.
///
/// This is the release artifact contract: the tree is the tracked working tree
/// alone, so an untracked file never leaves the host.
pub(in crate::runner) fn git_source(checkout: &Path) -> Result<Option<GitSource>, RunnerError> {
    git_source_of(checkout, workspace_artifact_source::authorized_source)
}

/// The checkout's Git identity for a general remote task, whose closure is the
/// tracked working tree plus the checkout's untracked, non-ignored files
/// (effigy#1244): a source file written just before the task reaches the machine
/// as it reaches local execution.
pub(in crate::runner) fn git_source_for_remote_task(
    checkout: &Path,
) -> Result<Option<GitSource>, RunnerError> {
    git_source_of(checkout, workspace_artifact_source::working_tree_source)
}

/// The Git identity a machine reproduces from `source_of`'s closure.
fn git_source_of(
    checkout: &Path,
    source_of: fn(&Path) -> Result<workspace_artifact_source::AuthorizedSource, RunnerError>,
) -> Result<Option<GitSource>, RunnerError> {
    let Some(repo) = git_text(checkout, None, &["remote", "get-url", "origin"])? else {
        return Ok(None);
    };
    let Some(base) = git_text(
        checkout,
        None,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )?
    else {
        return Ok(None);
    };
    let Some(head_tree) = git_text(
        checkout,
        None,
        &["rev-parse", "--verify", "--quiet", "HEAD^{tree}"],
    )?
    else {
        return Ok(None);
    };
    if repo.is_empty() {
        return Ok(None);
    }
    let tree = closure_tree_of(checkout, &source_of(checkout)?)?;
    Ok(Some(GitSource {
        repo,
        base,
        dirty: tree != head_tree,
        tree,
    }))
}

/// The tree of exactly the authorized source closure: the release artifact
/// contract's tracked working tree.
fn closure_tree(checkout: &Path) -> Result<String, RunnerError> {
    closure_tree_of(
        checkout,
        &workspace_artifact_source::authorized_source(checkout)?,
    )
}

/// The tree of exactly `source`: each closure file at its working-tree bytes,
/// read raw as the closure digest reads them, and each closure submodule at its
/// recorded commit. Nothing else enters it: ignored files, staged deletions, and
/// excluded tracked paths are all absent. A private index in scratch leaves the
/// checkout's own index untouched.
fn closure_tree_of(
    checkout: &Path,
    source: &workspace_artifact_source::AuthorizedSource,
) -> Result<String, RunnerError> {
    let scratch = tempfile::Builder::new()
        .prefix("effigy-remote-index-")
        .tempdir_in(scratch_root())
        .map_err(|error| {
            RunnerError::task_invocation(format!("cannot create the source index: {error}"))
        })?;
    let index = scratch.path().join("index");
    // Start empty: the tree is exactly the authorized closure. Starting from HEAD
    // would keep every HEAD path the closure omits, such as a staged deletion or
    // an excluded tracked file.
    checked(
        git_output(checkout, Some(&index), &["read-tree", "--empty"])?,
        "start a private index for the source closure",
    )?;
    let mut entries = String::new();
    if !source.files.is_empty() {
        let mut paths = String::new();
        for (path, _) in &source.files {
            if path.contains('\n') {
                return Err(RunnerError::task_invocation(format!(
                    "source path `{path}` contains a newline and cannot enter the remote tree"
                )));
            }
            // Quoted, so Git reads back exactly the path this closure validated
            // and never another file the same line could spell.
            paths.push_str(&git_quoted_path(path));
            paths.push('\n');
        }
        let hashed = checked(
            git_with_input(
                checkout,
                Some(&index),
                &["hash-object", "-w", "--no-filters", "--stdin-paths"],
                paths.as_bytes(),
            )?,
            "hash the source closure",
        )?;
        let objects: Vec<String> = String::from_utf8_lossy(&hashed.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        if objects.len() != source.files.len() {
            return Err(RunnerError::task_invocation(
                "git returned a different number of objects than the source closure has files",
            ));
        }
        for ((path, executable), object) in source.files.iter().zip(&objects) {
            let mode = if *executable { "100755" } else { "100644" };
            entries.push_str(&format!("{mode} {object}\t{path}\0"));
        }
    }
    // A link is stored as Git stores one: a `120000` blob holding its target text.
    // The target is hashed as bytes, never read from what it names.
    for (path, target) in &source.symlinks {
        if path.contains('\n') {
            return Err(RunnerError::task_invocation(format!(
                "source path `{path}` contains a newline and cannot enter the remote tree"
            )));
        }
        let hashed = checked(
            git_with_input(
                checkout,
                Some(&index),
                &["hash-object", "-w", "--no-filters", "--stdin"],
                target.as_bytes(),
            )?,
            "hash a source symlink",
        )?;
        let object = String::from_utf8_lossy(&hashed.stdout).trim().to_owned();
        entries.push_str(&format!("120000 {object}\t{path}\0"));
    }
    for (path, commit) in &source.submodules {
        entries.push_str(&format!("160000 {commit}\t{path}\0"));
    }
    checked(
        git_with_input(
            checkout,
            Some(&index),
            &["update-index", "-z", "--index-info"],
            entries.as_bytes(),
        )?,
        "record the source closure",
    )?;
    let output = checked(
        git_output(checkout, Some(&index), &["write-tree"])?,
        "write the source closure's tree",
    )?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Git's own C-quoted spelling of one path: the encoding
/// `hash-object --stdin-paths` reads back.
///
/// That input is line-oriented and dequotes a line starting with `"`, so a raw
/// path is ambiguous. With `private/` ignored, a file literally named
/// `"private/data.txt"` would be read as the quoted `private/data.txt` and the
/// ignored file's bytes hashed under the untracked name (effigy#1244). Quoting
/// every path removes the ambiguity, and every quote, backslash, control or
/// non-ASCII byte is escaped, so Git unquotes exactly the bytes Git listed.
pub(in crate::runner) fn git_quoted_path(path: &str) -> String {
    use std::fmt::Write as _;

    let mut quoted = String::with_capacity(path.len() + 2);
    quoted.push('"');
    for byte in path.bytes() {
        match byte {
            b'"' => quoted.push_str("\\\""),
            b'\\' => quoted.push_str("\\\\"),
            b'\x07' => quoted.push_str("\\a"),
            b'\x08' => quoted.push_str("\\b"),
            b'\t' => quoted.push_str("\\t"),
            b'\n' => quoted.push_str("\\n"),
            b'\x0b' => quoted.push_str("\\v"),
            b'\x0c' => quoted.push_str("\\f"),
            b'\r' => quoted.push_str("\\r"),
            b' '..=b'~' => quoted.push(char::from(byte)),
            byte => {
                let _ = write!(quoted, "\\{byte:03o}");
            }
        }
    }
    quoted.push('"');
    quoted
}

/// Write the binary patch that turns `source.base` into `source.tree`. Git
/// writes the file itself, so the bytes are exactly the diff's output.
pub(in crate::runner) fn write_patch(
    checkout: &Path,
    source: &GitSource,
    dest: &Path,
) -> Result<(), RunnerError> {
    let output_arg = format!("--output={}", dest.display());
    checked(
        git_output(
            checkout,
            None,
            &[
                "diff",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                &output_arg,
                &source.base,
                &source.tree,
            ],
        )?,
        "write the source patch",
    )?;
    Ok(())
}

fn git_output(checkout: &Path, index: Option<&Path>, args: &[&str]) -> Result<Output, RunnerError> {
    git_capture(Some(checkout), &index_env(index), args).map_err(|error| {
        RunnerError::task_invocation(format!("cannot run git for the remote build: {error}"))
    })
}

/// The index override that every git call of one source closure shares.
fn index_env(index: Option<&Path>) -> Vec<(&'static str, &Path)> {
    index
        .map(|index| vec![("GIT_INDEX_FILE", index)])
        .unwrap_or_default()
}

/// Like `git_output`, with `input` on stdin. The input is written from a thread,
/// so a command that writes a large answer while reading cannot deadlock.
fn git_with_input(
    checkout: &Path,
    index: Option<&Path>,
    args: &[&str],
    input: &[u8],
) -> Result<Output, RunnerError> {
    let mut child = git_spawn_piped(Some(checkout), &index_env(index), args).map_err(|error| {
        RunnerError::task_invocation(format!("cannot run git for the remote build: {error}"))
    })?;
    let mut stdin = child.stdin.take().ok_or_else(|| {
        RunnerError::task_invocation("git did not open its input for the remote build")
    })?;
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output().map_err(|error| {
        RunnerError::task_invocation(format!("cannot wait for git in the remote build: {error}"))
    })?;
    writer
        .join()
        .map_err(|_| RunnerError::task_invocation("the git input writer panicked"))?
        .map_err(|error| {
            RunnerError::task_invocation(format!("cannot write git's input: {error}"))
        })?;
    Ok(output)
}

/// Trimmed stdout of a git command that succeeds, or `None` when it fails.
fn git_text(
    checkout: &Path,
    index: Option<&Path>,
    args: &[&str],
) -> Result<Option<String>, RunnerError> {
    let output = git_output(checkout, index, args)?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(
        String::from_utf8_lossy(&output.stdout).trim().to_owned(),
    ))
}

fn checked(output: Output, what: &str) -> Result<Output, RunnerError> {
    if output.status.success() {
        return Ok(output);
    }
    Err(RunnerError::task_invocation(format!(
        "cannot {what}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

fn scratch_root() -> PathBuf {
    crate::runner::scratch::current_dir().unwrap_or_else(std::env::temp_dir)
}

/// The environment the builder script reads its source and build tree from.
pub(in crate::runner) fn remote_env() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "EFFIGY_ARTIFACT_SOURCE".to_owned(),
            REMOTE_SOURCE.to_owned(),
        ),
        (
            "EFFIGY_ARTIFACT_BUILD_TREE".to_owned(),
            REMOTE_BUILD_TREE.to_owned(),
        ),
    ])
}

/// The three artifact roles, each with its cap, as paths in the work tree.
pub(in crate::runner) fn declared_outputs(triple: &str) -> Vec<OutputSpec> {
    let release = format!("{REMOTE_BUILD_TREE}/target/{triple}/release");
    [
        ARTIFACT_BINARY_CAP_BYTES,
        ARTIFACT_RECEIPT_CAP_BYTES,
        ARTIFACT_SIDECAR_CAP_BYTES,
    ]
    .into_iter()
    .zip(ROLES)
    .map(|(max_bytes, role)| OutputSpec {
        path: format!("{release}/{role}"),
        max_bytes,
    })
    .collect()
}

/// The cap on all collected bytes together: the sum of the three role caps.
pub(in crate::runner) fn outputs_cap() -> u64 {
    ARTIFACT_BINARY_CAP_BYTES + ARTIFACT_RECEIPT_CAP_BYTES + ARTIFACT_SIDECAR_CAP_BYTES
}

/// The request a remote build sends for `source`. The patch is added at run
/// time, once a remote placement is chosen and a dirty tree has been written.
pub(in crate::runner) fn run_request(
    source: &GitSource,
    owner: RunOwner,
    project: &str,
    triple: &str,
    command: &[String],
    fallback: Fallback,
) -> RunRequest {
    RunRequest {
        platform: PlatformConstraint::Exact {
            os: "linux".into(),
            arch: triple.split('-').next().unwrap_or_default().into(),
        },
        needs: Capabilities::default(),
        image: None,
        source: RunSource {
            repo: source.repo.clone(),
            base: source.base.clone(),
            tree: source.tree.clone(),
            bundle: None,
            archive: None,
            patch: None,
        },
        version: Default::default(),
        prepare: None,
        command: command.to_vec(),
        cwd: None,
        command_offline: false,
        env: remote_env(),
        env_place_defaults: Default::default(),
        budget: RUN_BUDGET,
        fallback,
        container_project: Some(project.to_owned()),
        owner,
        outputs: declared_outputs(triple),
        outputs_max_bytes: Some(outputs_cap()),
        secrets: Vec::new(),
        submodules: None,
    }
}

/// How a remote build settled. Only a confirmed failure before the command
/// started falls back; the lease is already returned by then.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::runner) enum Settled {
    Published,
    FallBackLocal { reason: String },
}

/// What the host publishes with: the checkout and the identities the artifact
/// must carry.
pub(in crate::runner) struct Site<'a> {
    pub(in crate::runner) checkout: &'a Path,
    pub(in crate::runner) triple: &'a str,
    pub(in crate::runner) active_version: &'a str,
    pub(in crate::runner) install_identity: &'a str,
    pub(in crate::runner) source_digest: &'a str,
}

/// What must still hold when the artifact is published: the interruption flag
/// is clear, and `unchanged` confirms the source and host identity still match.
pub(in crate::runner) struct Gate<'a> {
    pub(in crate::runner) cancel: &'a AtomicBool,
    pub(in crate::runner) unchanged: &'a dyn Fn() -> Result<(), RunnerError>,
}

/// The Barge calls a remote build makes. A real account implements it through
/// `barge-machine`; a test implements it with scripted results.
pub(in crate::runner) trait RemoteTransport {
    type Lease;

    /// The Barge ID of a lease, for diagnosis.
    fn lease_id(&self, lease: &Self::Lease) -> String;

    /// Run `request` on `lease`, forwarding progress. `Err` is an unknown
    /// outcome: the run may have started.
    fn run(
        &self,
        lease: &Self::Lease,
        request: &RunRequest,
        cancel: &AtomicBool,
        events: &mut dyn FnMut(RunEvent),
    ) -> Result<RunResult, String>;

    /// Fetch one collected output to `dest`, verified against its record.
    fn fetch(
        &self,
        log: &LogRef,
        output: OutputSelector<'_>,
        dest: &Path,
    ) -> Result<FetchedOutput, String>;

    /// Return the lease's slot. Barge's return is idempotent, so a repeat is safe.
    fn return_lease(&self, lease: &Self::Lease) -> Result<(), String>;
}

/// The real transport: the account's lease, run and fetch through `barge-machine`.
pub(in crate::runner) struct BargeTransport<'a> {
    pub(in crate::runner) barge: &'a Barge,
}

impl RemoteTransport for BargeTransport<'_> {
    type Lease = MachineLease;

    fn lease_id(&self, lease: &MachineLease) -> String {
        lease.id().to_owned()
    }

    fn run(
        &self,
        lease: &MachineLease,
        request: &RunRequest,
        cancel: &AtomicBool,
        events: &mut dyn FnMut(RunEvent),
    ) -> Result<RunResult, String> {
        barge_machine::run_remote_with_cancel(lease, request, events, cancel)
            .map_err(|error| error.to_string())
    }

    fn fetch(
        &self,
        log: &LogRef,
        output: OutputSelector<'_>,
        dest: &Path,
    ) -> Result<FetchedOutput, String> {
        barge_machine::fetch_output(log, output, dest).map_err(|error| error.to_string())
    }

    fn return_lease(&self, lease: &MachineLease) -> Result<(), String> {
        self.barge
            .machine_return(lease.id())
            .map_err(|error| error.to_string())
    }
}

/// A held lease, returned on every path out of a remote build. The guard keeps
/// ownership until a return succeeds, so a failed return is never forgotten:
/// `release` reports it, and dropping the guard retries once more and warns.
pub(in crate::runner) struct LeaseGuard<'a, T: RemoteTransport> {
    transport: &'a T,
    lease: Option<T::Lease>,
}

impl<'a, T: RemoteTransport> LeaseGuard<'a, T> {
    pub(in crate::runner) fn hold(transport: &'a T, lease: T::Lease) -> Self {
        Self {
            transport,
            lease: Some(lease),
        }
    }

    fn lease_id(&self) -> String {
        self.lease
            .as_ref()
            .map(|lease| self.transport.lease_id(lease))
            .unwrap_or_default()
    }

    pub(in crate::runner) fn run(
        &self,
        request: &RunRequest,
        cancel: &AtomicBool,
        events: &mut dyn FnMut(RunEvent),
    ) -> Result<RunResult, String> {
        let lease = self
            .lease
            .as_ref()
            .expect("a guard holds its lease until it is released");
        self.transport.run(lease, request, cancel, events)
    }

    /// Return the lease, retrying once. Ownership is given up only on success.
    pub(in crate::runner) fn release(&mut self) -> Result<(), String> {
        let Some(lease) = self.lease.as_ref() else {
            return Ok(());
        };
        let outcome = match self.transport.return_lease(lease) {
            Ok(()) => Ok(()),
            Err(first) => self
                .transport
                .return_lease(lease)
                .map_err(|second| format!("{second} (the first attempt failed with: {first})")),
        };
        if outcome.is_ok() {
            self.lease = None;
        }
        outcome
    }
}

impl<T: RemoteTransport> Drop for LeaseGuard<'_, T> {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            if let Err(error) = self.transport.return_lease(&lease) {
                eprintln!(
                    "[warn] Barge machine lease `{}` was not returned: {error}",
                    self.transport.lease_id(&lease)
                );
            }
        }
    }
}

/// Build the artifact on the placement's machine and publish it on success.
pub(in crate::runner) fn build(
    placement: RemotePlacement,
    checkout: &Path,
    triple: &str,
    cancel: &AtomicBool,
) -> Result<Settled, RunnerError> {
    let RemotePlacement {
        barge,
        lease,
        machine,
        mut request,
        source,
    } = placement;
    let transport = BargeTransport { barge: &barge };
    // Every early return below drops the guard, which returns the lease.
    let held = LeaseGuard::hold(&transport, lease);
    let staging = tempfile::Builder::new()
        .prefix("effigy-remote-artifact-")
        .tempdir_in(scratch_root())
        .map_err(|error| {
            RunnerError::task_invocation(format!("cannot create remote build scratch: {error}"))
        })?;
    if source.dirty {
        let patch = staging.path().join("source.patch");
        write_patch(checkout, &source, &patch)?;
        request.source.patch = Some(patch);
    }
    let host_binary = std::env::current_exe().map_err(RunnerError::Cwd)?;
    let identity = crate::runner::workspace_command::provisioning::local_artifact_identity(
        &host_binary,
        checkout,
    )?;
    let source_digest = workspace_artifact_source::workspace_source_digest(checkout)?;
    let active_version = effigy_core::build_info::active_version();
    let unchanged = || -> Result<(), RunnerError> {
        let host = std::env::current_exe().map_err(RunnerError::Cwd)?;
        let identity_now = crate::runner::workspace_command::provisioning::local_artifact_identity(
            &host, checkout,
        )?;
        if closure_tree(checkout)? != source.tree
            || workspace_artifact_source::workspace_source_digest(checkout)? != source_digest
            || identity_now != identity
        {
            return Err(RunnerError::task_invocation(
                "workspace artifact source or host identity changed during the remote build; no artifact published",
            ));
        }
        Ok(())
    };
    let gate = Gate {
        cancel,
        unchanged: &unchanged,
    };
    let site = Site {
        checkout,
        triple,
        active_version: &active_version,
        install_identity: &identity,
        source_digest: &source_digest,
    };
    eprintln!("[info] Linux workspace artifact placement: remote `{machine}`");
    execute(
        &transport,
        held,
        &machine,
        &request,
        &gate,
        &site,
        staging.path(),
    )
}

/// Run `request` on the held lease and publish its verified outputs. The lease
/// is returned before any outcome is read; a return that still fails stops the
/// build before it can publish or fall back.
pub(in crate::runner) fn execute<T: RemoteTransport>(
    transport: &T,
    mut held: LeaseGuard<'_, T>,
    machine: &str,
    request: &RunRequest,
    gate: &Gate<'_>,
    site: &Site<'_>,
    staging: &Path,
) -> Result<Settled, RunnerError> {
    let lease_id = held.lease_id();
    let last_stage = Cell::new(None::<RunStage>);
    let mut events = |event: RunEvent| match event {
        RunEvent::Stage(next) => last_stage.set(Some(next)),
        RunEvent::Output { data, .. } => {
            let _ = std::io::stderr().write_all(&data);
        }
        _ => {}
    };
    let run = held.run(request, gate.cancel, &mut events);
    if let Err(error) = held.release() {
        return Err(return_failed(machine, &lease_id, &error));
    }
    let result = match run {
        Ok(result) => result,
        Err(error) => {
            let stage = last_stage.get().map_or("unknown", stage_label);
            return Err(fail(
                machine,
                stage,
                None,
                &format!("no confirmed outcome after the run started: {error}"),
            ));
        }
    };
    match &result.outcome {
        RunOutcome::Exited { code: 0 } => {}
        // Only a failure before the command started is an infrastructure fact
        // that another placement may retry. Anything later is not.
        // An unrecognized stage is not a confirmed pre-start failure, so it fails closed.
        RunOutcome::Infrastructure { stage: at, reason }
            if !matches!(at, RunStage::Running | RunStage::Unknown) =>
        {
            return Ok(Settled::FallBackLocal {
                reason: format!(
                    "`{machine}` did not start the build ({}): {reason}",
                    stage_label(*at)
                ),
            });
        }
        other => {
            let stage = match other {
                RunOutcome::Infrastructure { stage: at, .. } => stage_label(*at),
                _ => last_stage.get().map_or("running", stage_label),
            };
            return Err(fail(machine, stage, Some(&result.log), &describe(other)));
        }
    }
    if let Some(waking) = result.waking_ms {
        eprintln!("[info] `{machine}` woke after {waking} ms");
    }
    if gate.cancel.load(Ordering::SeqCst) {
        return Err(interrupted(machine));
    }
    (gate.unchanged)()?;
    let specs = &request.outputs;
    if result.outputs.len() != specs.len() {
        return Err(fail(
            machine,
            "output collection",
            Some(&result.log),
            &format!(
                "the run reported {} output records for {} declared outputs",
                result.outputs.len(),
                specs.len()
            ),
        ));
    }
    // Every record is checked before any output is fetched, so one refused
    // record never leaves a partial set of fetched files behind.
    let mut planned = Vec::with_capacity(specs.len());
    for (spec, record) in specs.iter().zip(&result.outputs) {
        let within_cap = record.bytes.is_some_and(|bytes| bytes <= spec.max_bytes);
        if !(within_cap
            && record.sha256.is_some()
            && record.path == spec.path
            && record.status == OutputStatus::Collected)
        {
            return Err(refused_record(machine, &result, spec, record));
        }
        planned.push(spec.path.as_str());
    }
    let mut collected = Vec::with_capacity(planned.len());
    for path in planned {
        let name = path.rsplit('/').next().unwrap_or(path);
        let dest = staging.join(name);
        // Barge checks the transferred bytes against this output's recorded size
        // and digest, and places the file only once they match.
        transport
            .fetch(&result.log, OutputSelector::Path(path), &dest)
            .map_err(|error| {
                fail(
                    machine,
                    "output fetch",
                    Some(&result.log),
                    &format!("`{name}`: {error}"),
                )
            })?;
        let contents = std::fs::read(&dest).map_err(|error| {
            fail(
                machine,
                "output fetch",
                Some(&result.log),
                &format!("cannot read `{name}`: {error}"),
            )
        })?;
        collected.push(contents);
    }
    // The transfer can run for a long time. The source, host identity and
    // interruption must hold at the moment of publication, not only before.
    if gate.cancel.load(Ordering::SeqCst) {
        return Err(interrupted(machine));
    }
    (gate.unchanged)()?;
    let [binary, receipt, sidecar]: [Vec<u8>; 3] = collected.try_into().map_err(|_| {
        fail(
            machine,
            "output collection",
            Some(&result.log),
            "the declared roles changed",
        )
    })?;
    let mut receipt = String::from_utf8(receipt).map_err(|error| {
        RunnerError::task_invocation(format!("the remote producer receipt is not UTF-8: {error}"))
    })?;
    if !receipt.ends_with('\n') {
        receipt.push('\n');
    }
    receipt.push_str(&format!(
        "source_closure_sha256={}\nremote_machine={machine}\n",
        site.source_digest
    ));
    workspace_artifact_source::publish_produced_artifact(
        site.checkout,
        site.triple,
        site.active_version,
        site.install_identity,
        binary,
        receipt.into_bytes(),
        sidecar,
    )?;
    eprintln!("[info] Linux workspace artifact built on `{machine}` and published");
    Ok(Settled::Published)
}

fn output_status_label(status: OutputStatus) -> &'static str {
    match status {
        OutputStatus::Collected => "collected",
        OutputStatus::Missing => "missing",
        OutputStatus::TooLarge => "too_large",
        OutputStatus::NotRegular => "not_regular",
        OutputStatus::OutsideTree => "outside_tree",
        OutputStatus::Unreadable => "unreadable",
        OutputStatus::Unknown => "unknown",
    }
}

pub(in crate::runner) fn stage_label(stage: RunStage) -> &'static str {
    match stage {
        RunStage::Connecting => "connecting",
        RunStage::Waking => "waking",
        RunStage::Syncing => "syncing",
        RunStage::Fetching => "fetching",
        RunStage::Preparing => "preparing",
        RunStage::Toolchain => "toolchain",
        RunStage::Running => "running",
        RunStage::Unknown => "unknown",
    }
}

fn describe(outcome: &RunOutcome) -> String {
    match outcome {
        RunOutcome::Exited { code } => format!("the build exited with status {code}"),
        RunOutcome::Signalled { signal } => format!("the build was killed by signal {signal}"),
        RunOutcome::Infrastructure { reason, .. } => {
            format!("the run failed while it ran: {reason}")
        }
        RunOutcome::Cancelled => "the build was cancelled".to_owned(),
        RunOutcome::BudgetExpired => "the build exceeded its budget".to_owned(),
        RunOutcome::Unknown => "the build ended with an unknown outcome".to_owned(),
    }
}

fn refused_record(
    machine: &str,
    result: &RunResult,
    spec: &OutputSpec,
    record: &OutputRecord,
) -> RunnerError {
    fail(
        machine,
        "output collection",
        Some(&result.log),
        &format!(
            "declared output `{}` was not collected within its {}-byte cap (status {})",
            spec.path,
            spec.max_bytes,
            output_status_label(record.status)
        ),
    )
}

/// The operator diagnosis of a remote build that did not publish. Every such
/// failure fails closed, so the message names where it stopped.
fn fail(machine: &str, stage: &str, log: Option<&LogRef>, detail: &str) -> RunnerError {
    let location = log.map_or("unavailable", |log| log.location.as_str());
    RunnerError::task_invocation(format!(
        "remote Linux workspace artifact build on `{machine}` failed at stage `{stage}`: {detail}; log: {location}; no artifact was published and the build was not retried"
    ))
}

/// A lease that would not return. Nothing is published and no local fallback
/// runs, because the slot is still reserved on the machine.
fn return_failed(machine: &str, lease_id: &str, error: &str) -> RunnerError {
    RunnerError::task_invocation(format!(
        "the Barge machine lease `{lease_id}` on `{machine}` could not be returned after the run ({error}); no artifact was published and no local fallback ran. The slot stays reserved until Barge returns it or its owner ends; `barge run status` lists it. Retry the build to run it again"
    ))
}

fn interrupted(machine: &str) -> RunnerError {
    RunnerError::task_invocation(format!(
        "workspace artifact build interrupted before publication on `{machine}`; no artifact was published; original admission retained"
    ))
}
