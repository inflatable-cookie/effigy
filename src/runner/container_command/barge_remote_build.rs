//! Remote placement of the Linux workspace artifact build on a Barge machine.
//!
//! When `run-targets.json` declares a remote machine for the requested Linux
//! target, the same builder script runs in a private work tree on that machine.
//! The checkout supplies the Git identity: its base commit, the tree its working
//! tree stages to and, for a dirty tree, a binary patch that reproduces that
//! tree. The three artifact roles come back as declared outputs. Each is checked
//! against the size and digest the machine recorded, and only then does the host
//! publish them through the same atomic publish the native and container builds
//! use. Partial or unverified bytes never reach the artifact path.
//!
//! Fallback follows Barge's rule. A confirmed infrastructure outcome before the
//! command starts falls back to local placement. Any outcome after start is an
//! unknown or failed execution: the build fails closed, names the machine, stage
//! and log, and is never repeated.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use barge::run::{
    Capabilities, Fallback, LogRef, MachineLease, OutputRecord, OutputSpec, OutputStatus,
    PlatformConstraint, RunOutcome, RunOwner, RunRequest, RunResult, RunSource, RunStage,
};
use barge::Barge;
use barge_machine::{FetchedOutput, OutputSelector, RunEvent};
use effigy_containers::{
    ARTIFACT_BINARY_CAP_BYTES, ARTIFACT_RECEIPT_CAP_BYTES, ARTIFACT_SIDECAR_CAP_BYTES,
};
use effigy_core::git_source::sha256_hex;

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
    /// The tree the working tree stages to, untracked non-ignored files included.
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

/// Whether `run-targets.json` declares at least one remote machine. Only then
/// does a build consider remote placement at all.
pub(in crate::runner) fn remote_targets_declared(targets: &Path) -> Result<bool, RunnerError> {
    let text = std::fs::read_to_string(targets).map_err(|error| {
        RunnerError::task_invocation(format!("cannot read Barge run targets: {error}"))
    })?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|error| {
        RunnerError::task_invocation(format!("cannot parse Barge run targets: {error}"))
    })?;
    Ok(value
        .get("remote")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|remote| !remote.is_empty()))
}

/// The checkout's Git identity, or `None` when it has no `origin` or no HEAD to
/// name it by. Without one, a build has nothing a machine can reproduce.
pub(in crate::runner) fn git_source(checkout: &Path) -> Result<Option<GitSource>, RunnerError> {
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
    let tree = working_tree(checkout)?;
    Ok(Some(GitSource {
        repo,
        base,
        dirty: tree != head_tree,
        tree,
    }))
}

/// The tree the working tree stages to. A private index in scratch leaves the
/// checkout's own index untouched; ignored files stay out, as in any Git build.
fn working_tree(checkout: &Path) -> Result<String, RunnerError> {
    let scratch = tempfile::Builder::new()
        .prefix("effigy-remote-index-")
        .tempdir_in(scratch_root())
        .map_err(|error| {
            RunnerError::task_invocation(format!("cannot create the source index: {error}"))
        })?;
    let index = scratch.path().join("index");
    let run = |args: &[&str]| git_output(checkout, Some(&index), args);
    checked(
        run(&["read-tree", "HEAD"])?,
        "read HEAD into a private index",
    )?;
    checked(run(&["add", "--all"])?, "stage the working tree")?;
    let output = checked(run(&["write-tree"])?, "write the working tree's tree")?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Write the binary patch that turns `source.base` into `source.tree`.
pub(in crate::runner) fn write_patch(
    checkout: &Path,
    source: &GitSource,
    dest: &Path,
) -> Result<(), RunnerError> {
    let output = checked(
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
                &source.base,
                &source.tree,
            ],
        )?,
        "write the source patch",
    )?;
    std::fs::write(dest, &output.stdout).map_err(|error| {
        RunnerError::task_invocation(format!("cannot write the source patch: {error}"))
    })
}

fn git_output(checkout: &Path, index: Option<&Path>, args: &[&str]) -> Result<Output, RunnerError> {
    let mut command = Command::new("git");
    command
        .current_dir(checkout)
        .args(args)
        .stdin(Stdio::null());
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    command.output().map_err(|error| {
        RunnerError::task_invocation(format!("cannot run git for the remote build: {error}"))
    })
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
        source: RunSource {
            repo: source.repo.clone(),
            base: source.base.clone(),
            tree: source.tree.clone(),
            bundle: None,
            patch: None,
        },
        command: command.to_vec(),
        env: remote_env(),
        budget: RUN_BUDGET,
        fallback,
        container_project: Some(project.to_owned()),
        owner,
        outputs: declared_outputs(triple),
        outputs_max_bytes: Some(outputs_cap()),
    }
}

/// How a remote build settled. Only a confirmed infrastructure failure before
/// the command started falls back; the lease is already returned by then.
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

/// The Barge calls a remote build makes. A real account implements it through
/// `barge-machine`; a test implements it with scripted results.
pub(in crate::runner) trait RemoteTransport {
    type Lease;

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

    /// Free the lease's slot. Idempotent on the Barge side.
    fn return_lease(&self, lease: Self::Lease) -> Result<(), String>;
}

/// The real transport: the account's lease, run and fetch through `barge-machine`.
struct BargeTransport<'a> {
    barge: &'a Barge,
}

impl RemoteTransport for BargeTransport<'_> {
    type Lease = MachineLease;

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

    fn return_lease(&self, lease: MachineLease) -> Result<(), String> {
        self.barge
            .machine_return(lease.id())
            .map_err(|error| error.to_string())
    }
}

/// A held lease that is returned on every path out of a remote build. An
/// explicit `release` reports the return; dropping the guard returns it too.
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

    fn run(
        &self,
        request: &RunRequest,
        cancel: &AtomicBool,
        events: &mut dyn FnMut(RunEvent),
    ) -> Result<RunResult, String> {
        let lease = self
            .lease
            .as_ref()
            .expect("a guard holds its lease until released");
        self.transport.run(lease, request, cancel, events)
    }

    /// Return the lease now and report whether that succeeded.
    fn release(mut self) -> Result<(), String> {
        match self.lease.take() {
            Some(lease) => self.transport.return_lease(lease),
            None => Ok(()),
        }
    }
}

impl<T: RemoteTransport> Drop for LeaseGuard<'_, T> {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            if let Err(error) = self.transport.return_lease(lease) {
                eprintln!("[warn] Barge machine lease was not returned: {error}");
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
        if working_tree(checkout)? != source.tree
            || workspace_artifact_source::workspace_source_digest(checkout)? != source_digest
        {
            return Err(RunnerError::task_invocation(
                "workspace artifact source changed during the remote build; no artifact published",
            ));
        }
        Ok(())
    };
    let site = Site {
        checkout,
        triple: &triple,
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
        cancel,
        &unchanged,
        &site,
        staging.path(),
    )
}

/// Run `request` on the held lease and publish its verified outputs. The lease
/// is returned before any output is read, so the slot never outlives the run.
pub(in crate::runner) fn execute<T: RemoteTransport>(
    transport: &T,
    held: LeaseGuard<'_, T>,
    machine: &str,
    request: &RunRequest,
    cancel: &AtomicBool,
    unchanged: &dyn Fn() -> Result<(), RunnerError>,
    site: &Site<'_>,
    staging: &Path,
) -> Result<Settled, RunnerError> {
    let last_stage = Cell::new(None::<RunStage>);
    let mut events = |event: RunEvent| match event {
        RunEvent::Stage(next) => last_stage.set(Some(next)),
        RunEvent::Output { data, .. } => {
            let _ = std::io::stderr().write_all(&data);
        }
        _ => {}
    };
    let run = held.run(request, cancel, &mut events);
    if let Err(error) = held.release() {
        eprintln!("[warn] Barge machine lease of `{machine}` was not returned: {error}");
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
        RunOutcome::Infrastructure { stage: at, reason } if *at != RunStage::Running => {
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
    unchanged()?;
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
    for (index, (spec, record)) in specs.iter().zip(&result.outputs).enumerate() {
        let (Some(bytes), Some(digest), true) = (
            record.bytes,
            record.sha256.as_deref(),
            record.path == spec.path && record.status == OutputStatus::Collected,
        ) else {
            return Err(refused_record(machine, &result, spec, record));
        };
        if bytes > spec.max_bytes {
            return Err(refused_record(machine, &result, spec, record));
        }
        planned.push((index, spec.path.as_str(), bytes, bare_digest(digest)));
    }
    let mut collected = Vec::with_capacity(planned.len());
    for (index, path, bytes, expected) in planned {
        let name = path.rsplit('/').next().unwrap_or(path);
        let dest = staging.join(name);
        let fetched = transport
            .fetch(&result.log, OutputSelector::Index(index), &dest)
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
        if fetched.bytes != bytes
            || contents.len() as u64 != bytes
            || bare_digest(&fetched.sha256) != expected
            || sha256_hex(&contents) != expected
        {
            return Err(fail(
                machine,
                "output verification",
                Some(&result.log),
                &format!(
                    "`{name}` did not match its recorded size and digest; nothing was published"
                ),
            ));
        }
        collected.push(contents);
    }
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

fn bare_digest(digest: &str) -> &str {
    digest.strip_prefix("sha256:").unwrap_or(digest)
}

fn output_status_label(status: OutputStatus) -> &'static str {
    match status {
        OutputStatus::Collected => "collected",
        OutputStatus::Missing => "missing",
        OutputStatus::TooLarge => "too_large",
        OutputStatus::NotRegular => "not_regular",
        OutputStatus::OutsideTree => "outside_tree",
        OutputStatus::Unreadable => "unreadable",
    }
}

fn stage_label(stage: RunStage) -> &'static str {
    match stage {
        RunStage::Connecting => "connecting",
        RunStage::Waking => "waking",
        RunStage::Syncing => "syncing",
        RunStage::Toolchain => "toolchain",
        RunStage::Running => "running",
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
