//! Git source closure and Barge transport helpers for general remote task offload.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::AtomicBool;

use barge::run::{LogRef, MachineLease, RunRequest, RunResult, RunStage};
use barge::Barge;
use barge_machine::{FetchedOutput, OutputSelector, RunEvent};
use effigy_core::git_exec::{git_capture, git_spawn_piped};

use crate::runner::error::RunnerError;

use super::workspace_artifact_source;

/// The Git identity a remote task reproduces.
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

/// The checkout's Git identity for a general remote task, whose closure is the
/// tracked working tree plus the checkout's untracked, non-ignored files
/// (effigy#1244): a source file written just before the task reaches the machine
/// as it reaches local execution.
pub(in crate::runner) fn git_source_for_remote_task(
    checkout: &Path,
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
    let source = workspace_artifact_source::working_tree_source(checkout)?;
    let tree = closure_tree_of(checkout, &source)?;
    Ok(Some(GitSource {
        repo,
        base,
        dirty: tree != head_tree,
        tree,
    }))
}

/// The tree of exactly `source`: each closure file at its working-tree bytes,
/// and each closure submodule at its recorded commit. Nothing else enters it:
/// ignored files, staged deletions, and excluded paths are all absent. A
/// private index in scratch leaves the checkout's own index untouched.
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
        RunnerError::task_invocation(format!("cannot run git for the remote task: {error}"))
    })
}

fn index_env(index: Option<&Path>) -> Vec<(&'static str, &Path)> {
    index
        .map(|index| vec![("GIT_INDEX_FILE", index)])
        .unwrap_or_default()
}

fn git_with_input(
    checkout: &Path,
    index: Option<&Path>,
    args: &[&str],
    input: &[u8],
) -> Result<Output, RunnerError> {
    let mut child = git_spawn_piped(Some(checkout), &index_env(index), args).map_err(|error| {
        RunnerError::task_invocation(format!("cannot run git for the remote task: {error}"))
    })?;
    let mut stdin = child.stdin.take().ok_or_else(|| {
        RunnerError::task_invocation("git did not open its input for the remote task")
    })?;
    let input = input.to_vec();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let output = child.wait_with_output().map_err(|error| {
        RunnerError::task_invocation(format!("cannot wait for git in the remote task: {error}"))
    })?;
    writer
        .join()
        .map_err(|_| RunnerError::task_invocation("the git input writer panicked"))?
        .map_err(|error| {
            RunnerError::task_invocation(format!("cannot write git's input: {error}"))
        })?;
    Ok(output)
}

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

/// The Barge calls a remote task makes. A real account implements it through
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
    #[allow(dead_code)]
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

/// A held lease, returned on every path out of a remote task. The guard keeps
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
