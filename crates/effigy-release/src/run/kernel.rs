//! Kernel custody of one release Run (contracts 052 §5.6 and 054 §3).
//!
//! Every invocation of `release run`, `release resume` and `release approve`
//! is one journalled kernel Run for one release owner. The Run holds the owner
//! gate, journals each irreversible publish before it happens and settles
//! whatever an interrupted invocation left behind. The release's own durable
//! facts — the candidate commit, versions, artifact digests and destinations —
//! live in a record file under the Effigy state root, and the kernel engine
//! record carries the checkpoint pointer to it (054 §10 ruling 2).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use effigy_kernel::ctx::{
    CancelToken, CleanupContext, Deadline, EffectClass, EffectContext, Limits, OperationContext,
    Placement,
};
use effigy_kernel::gate::Wait;
use effigy_kernel::id::{
    CheckoutId, CheckoutKind, ExecutionTarget, InvocationSpec, ResolvedInvocation, ResourceId,
    Route, RunId, Scope, Surface, TaskId,
};
use effigy_kernel::observe::{AbsenceProof, Observed, UnknownReason};
use effigy_kernel::outcome::Invocation;
use effigy_kernel::root::StateRoot;
use effigy_kernel::run::{BeginOpts, Effect, Fence, Reconciled, Run, RunStatus, SettlementAdapter};
use effigy_kernel::store::{Store, StoreReader};

use super::receipt::ReleaseReceipt;
use super::record::{ReleaseCheckpoint, ReleaseRecord, RELEASE_CHECKPOINT_SCHEMA};
use super::RELEASE_RECEIPT_FILE;
use crate::ReleaseError;

/// The state-root directory a release's record and candidate live in.
const RELEASE_STATE_DIR: &str = "release";
const FAILED_HISTORY_DIR: &str = "release-failed";

/// A release invocation can outlive many gates and builds; the budget bounds
/// the kernel's own waits, not the release's work.
const RUN_BUDGET: Duration = Duration::from_secs(12 * 60 * 60);
const OWNER_GATE_WAIT: Duration = Duration::from_secs(30);
const CLEANUP_BUDGET: Duration = Duration::from_secs(60);

/// The tag-push effect kind. Its settlement is `Irreversible`.
pub const TAG_PUSH_EFFECT: &str = "release:tag-push";
/// The release-commit push effect kind.
pub const COMMIT_PUSH_EFFECT: &str = "release:commit-push";
/// The `task` target publish effect kind. Its settlement is `Irreversible`.
pub const TASK_PUBLISH_EFFECT: &str = "release:task-publish";

/// An engine adapter that reports nothing it does not know.
///
/// Every release effect is `Irreversible`, and settle records those without
/// asking the adapter, so this adapter has no destructive work to guess at.
/// A release destination is reconciled by the publish stage, which looks the
/// tag up before it ever pushes again (contract 054 §7).
#[derive(Debug)]
pub struct ReportsOnly;

impl SettlementAdapter for ReportsOnly {
    fn observe(&mut self, _: &effigy_kernel::run::Effect, _: &CleanupContext) -> Observed<Fence> {
        Observed::Unknown(UnknownReason::Inconsistent(
            "release effects are irreversible and reconciled by the release run".into(),
        ))
    }

    fn release(&mut self, _: &effigy_kernel::run::Effect, _: &CleanupContext) -> Observed<()> {
        Observed::Unknown(UnknownReason::Inconsistent(
            "release effects are irreversible".into(),
        ))
    }

    fn reconcile(
        &mut self,
        _: &effigy_kernel::run::Effect,
        _: &CleanupContext,
    ) -> Observed<Reconciled> {
        Observed::Unknown(UnknownReason::Inconsistent(
            "release effects are irreversible".into(),
        ))
    }
}

fn limits() -> Limits {
    Limits {
        capture_tail: 65536,
        log_rotate: 8 << 20,
        log_keep: 2,
        line_max: 65536,
        queue_bytes: 1 << 20,
        probe_concurrency: 2,
    }
}

fn operation() -> OperationContext {
    OperationContext::new(
        Deadline::At(std::time::Instant::now() + RUN_BUDGET),
        CancelToken::default(),
        limits(),
        EffectClass::Mutate,
        Placement::Host,
    )
}

/// The machine home used for migration; release state belongs to its checkout.
pub fn release_home() -> Result<PathBuf, ReleaseError> {
    StateRoot::home_from_env().ok_or_else(|| {
        ReleaseError::TaskInvocation(
            "a release Run needs an absolute HOME for runtime migration checks; its state and receipts live in the checkout's `.effigy/state`"
                .into(),
        )
    })
}

/// A fresh run id from supplied entropy.
pub fn new_run_id() -> Result<RunId, ReleaseError> {
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).map_err(|error| {
        ReleaseError::TaskInvocation(format!("failed to read release run entropy: {error}"))
    })?;
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| {
            ReleaseError::TaskInvocation(format!("system clock precedes the epoch: {error}"))
        })?
        .as_millis();
    let millis = u64::try_from(millis).map_err(|_| {
        ReleaseError::TaskInvocation("system clock is out of range for a run id".to_owned())
    })?;
    RunId::new(millis, random).map_err(|error| {
        ReleaseError::TaskInvocation(format!("failed to mint a release run id: {error}"))
    })
}

fn invocation(checkout: CheckoutId, owner: ResourceId) -> ResolvedInvocation {
    ResolvedInvocation::new(InvocationSpec {
        task: TaskId::new(checkout, "release", Surface::Published, "release run", None)
            .expect("fixed release task identity"),
        route: Route::Builtin("release".into()),
        argv: vec![OsString::from("release"), OsString::from("run")],
        cwd: String::new(),
        target: ExecutionTarget::Host,
        env: BTreeMap::new(),
        owner,
        gates: Vec::new(),
        attachments: Vec::new(),
        class: EffectClass::Mutate,
        placement: Placement::Host,
        provenance: BTreeMap::new(),
    })
    .expect("fixed release invocation")
}

fn next_invocation() -> Invocation {
    Invocation::validated(
        vec![
            OsString::from("effigy"),
            OsString::from("release"),
            OsString::from("run"),
        ],
        |args| args == ["effigy", "release", "run"],
    )
    .expect("fixed recovery invocation")
}

/// Release authority is local to the checkout's retained identity.
pub fn release_owner(checkout: CheckoutId) -> ResourceId {
    ResourceId::store(Scope::Checkout(checkout), "release").expect("fixed release owner")
}
fn location(root: &Path) -> effigy_kernel::location::CheckoutLocation {
    // Release authority belongs to the checkout that owns the invocation root,
    // never to a nested catalog's directory (contract 052 §7.1).
    effigy_kernel::location::CheckoutLocation {
        root: effigy_core::worktree_scope::checkout_root(root),
    }
}
fn storage_error(error: impl std::fmt::Display) -> ReleaseError {
    ReleaseError::TaskInvocation(format!("release checkout state: {error}"))
}
fn checkout(root: &Path, mint: bool) -> Result<Option<CheckoutId>, ReleaseError> {
    use effigy_core::worktree_scope::{self, ScopeKind};
    let kind = match worktree_scope::scope_kind(root).map_err(storage_error)? {
        Some(ScopeKind::LinkedWorktree) => CheckoutKind::LinkedWorktree,
        Some(ScopeKind::EphemeralClone) => CheckoutKind::EphemeralClone,
        None => CheckoutKind::Primary,
    };
    let token = if mint {
        Some(worktree_scope::prepare_checkout_token(root).map_err(storage_error)?)
    } else {
        worktree_scope::checkout_token(root).map_err(storage_error)?
    };
    token
        .map(|token| {
            if token.len() != 32 || !token.is_ascii() {
                return Err(storage_error("invalid checkout token"));
            }
            let mut bytes = [0; 16];
            for (index, byte) in bytes.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&token[index * 2..index * 2 + 2], 16)
                    .map_err(storage_error)?;
            }
            Ok(CheckoutId::new(kind, bytes))
        })
        .transpose()
}

/// A release's Effigy-owned state directory: the record and the candidate.
#[derive(Debug, Clone)]
pub struct ReleaseState {
    pub record_path: PathBuf,
    pub candidate_dir: PathBuf,
}

impl ReleaseState {
    /// The owner's release directory: the record, its receipt and the candidate.
    pub fn directory(&self) -> PathBuf {
        self.candidate_dir
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default()
    }

    pub fn for_owner(state_root: &Path, owner: &ResourceId) -> Self {
        let directory = state_root
            .join(RELEASE_STATE_DIR)
            .join(owner.name().to_string());
        Self {
            record_path: directory.join("record.json"),
            candidate_dir: directory.join("candidate"),
        }
    }

    pub(super) fn failed_history(&self, release_id: RunId) -> PathBuf {
        let directory = self.directory();
        directory
            .parent()
            .and_then(Path::parent)
            .expect("owner directory under release state root")
            .join(FAILED_HISTORY_DIR)
            .join(directory.file_name().expect("release owner directory"))
            .join(release_id.to_string())
    }

    pub(super) fn check_transition(
        &self,
        checkpoint: &ReleaseCheckpoint,
    ) -> Result<(), ReleaseError> {
        let Ok(id) = checkpoint.release_id.parse::<RunId>() else {
            return Ok(());
        };
        let marker = self.failed_history(id).join("recovery.json");
        if marker.try_exists().map_err(storage_error)? {
            return Err(storage_error(format!(
                "release recovery after {} stopped before the new checkpoint was published; inspect the archived evidence at {} before continuing",
                checkpoint.release_id,
                marker.display()
            )));
        }
        Ok(())
    }
    /// The run owns this Store resource; the intent precedes publication and
    /// the kernel commits the file and its directory before acknowledging it.
    pub fn write_record(
        &self,
        record: &ReleaseRecord,
        run: &mut Run<'_>,
    ) -> Result<(), ReleaseError> {
        let bytes = serde_json::to_vec_pretty(record).map_err(storage_error)?;
        if bytes.len() as u64 > <ReleaseRecord as effigy_kernel::record::Record>::MAX_BYTES {
            return Err(storage_error("release record exceeds 4 MiB"));
        }
        self.replace_file(run, "record.json", "release:checkpoint-file", &bytes)
    }

    /// Write the receipt rendered from `record`, through the same atomic route
    /// as the record, so `receipt.json` and `release receipt --json` agree at
    /// every checkpoint (054 §5). Unchanged bytes write nothing, so a re-read or
    /// resume that changes nothing adds no effect.
    pub fn write_receipt(
        &self,
        record: &ReleaseRecord,
        run: &mut Run<'_>,
    ) -> Result<(), ReleaseError> {
        let receipt = ReleaseReceipt::from_record(record);
        let bytes = serde_json::to_vec_pretty(&receipt).map_err(storage_error)?;
        let path = self.record_path.with_file_name(RELEASE_RECEIPT_FILE);
        if std::fs::read(&path).ok().as_deref() == Some(bytes.as_slice()) {
            return Ok(());
        }
        self.replace_file(run, RELEASE_RECEIPT_FILE, "release:receipt-file", &bytes)
    }

    fn replace_file(
        &self,
        run: &mut Run<'_>,
        name: &str,
        kind: &str,
        bytes: &[u8],
    ) -> Result<(), ReleaseError> {
        let path = self.record_path.with_file_name(name);
        let ticket = run.intend(effigy_kernel::run::EffectSpec {
            target: run.fence().clone(), kind: kind.into(),
            payload: serde_json::json!({"file":path,"sha256":super::artifacts::sha256_bytes(bytes)}),
            settlement: effigy_kernel::run::Settlement::Retain, required: false,
        }).map_err(storage_error)?;
        let directory = effigy_kernel::fs::DirFd::open(
            path.parent()
                .ok_or_else(|| storage_error("release state parent missing"))?,
        )
        .map_err(storage_error)?;
        let file = effigy_kernel::fs::FileName::new(name).map_err(storage_error)?;
        run.replace_record(&directory, &file, bytes, Default::default())
            .map_err(storage_error)?;
        run.applied(&ticket, serde_json::Value::Null)
            .map_err(storage_error)
    }

    pub fn read_record(&self) -> Result<Option<ReleaseRecord>, ReleaseError> {
        let parent = self
            .record_path
            .parent()
            .ok_or_else(|| storage_error("record parent missing"))?;
        match std::fs::symlink_metadata(parent) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(storage_error(error)),
            Ok(_) => {}
        }
        let directory = effigy_kernel::fs::DirFd::open(parent).map_err(storage_error)?;
        let observe = operation()
            .child(Duration::from_secs(30))
            .observe()
            .map_err(|_| storage_error("record observation context"))?;
        let name = effigy_kernel::fs::FileName::new("record.json").map_err(storage_error)?;
        match effigy_kernel::record::read_record::<ReleaseRecord>(&observe, &directory, &name) {
            Observed::Verified(record, _) => Ok(Some(record)),
            Observed::Absent(_) => Ok(None),
            Observed::Unknown(reason) => Err(storage_error(format!("release record: {reason}"))),
        }
    }
}

impl effigy_kernel::record::Record for ReleaseRecord {
    const MAX_BYTES: u64 = 4 << 20;
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        let record: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if record.schema != super::record::RELEASE_RECORD_SCHEMA {
            return Err("unsupported release record schema".into());
        }
        Ok(record)
    }
}

/// One kernel session: the capability and the state root.
/// Each settlement gets a fresh bounded cleanup context.
pub struct ReleaseSession {
    cx: EffectContext,
    cleanup_budget: Duration,
    root: StateRoot,
    checkout: CheckoutId,
    pub owner: ResourceId,
    pub repo_root: PathBuf,
}

impl std::fmt::Debug for ReleaseSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReleaseSession")
            .field("owner", &self.owner)
            .field("root", &self.root.path())
            .finish()
    }
}

impl ReleaseSession {
    pub fn open(home: &Path, repo_root: &Path) -> Result<Self, ReleaseError> {
        Self::open_with_budget(home, repo_root, CLEANUP_BUDGET)
    }

    pub(super) fn open_with_budget(
        home: &Path,
        repo_root: &Path,
        cleanup_budget: Duration,
    ) -> Result<Self, ReleaseError> {
        if effigy_core::container_detection::process_is_inside_effigy_workspace_container() {
            return Err(ReleaseError::TaskInvocation(
                "release mutation requires host authority".into(),
            ));
        }
        let op = operation();
        let cx = op.effects().map_err(|_| {
            ReleaseError::TaskInvocation("release runs need write capability".into())
        })?;
        let root =
            StateRoot::checkout_effects(&cx, home, &location(repo_root)).map_err(storage_error)?;
        effigy_core::runtime_dir::ensure_effigy_ignored_in_git_root(repo_root)
            .map_err(storage_error)?;
        let checkout =
            checkout(repo_root, true)?.ok_or_else(|| storage_error("checkout identity missing"))?;
        let observe = op
            .observe()
            .map_err(|_| storage_error("import alias observation"))?;
        let owner = match Store::read(&observe, &root) {
            Observed::Verified(reader, _) => local_owner(&reader, checkout)?,
            Observed::Absent(_) => release_owner(checkout),
            Observed::Unknown(reason) => {
                return Err(storage_error(format!("release owner: {reason}")))
            }
        };
        Ok(Self {
            cx,
            cleanup_budget,
            root,
            checkout,
            owner,
            repo_root: repo_root.to_path_buf(),
        })
    }

    pub fn state(&self) -> Result<ReleaseState, ReleaseError> {
        use effigy_kernel::fs::FileName;
        let release = self
            .root
            .state_directory()
            .prepare_child(
                &self.cx,
                &FileName::new(RELEASE_STATE_DIR).map_err(storage_error)?,
            )
            .map_err(storage_error)?;
        let owner = release
            .prepare_child(
                &self.cx,
                &FileName::new(&self.owner.name().to_string()).map_err(storage_error)?,
            )
            .map_err(storage_error)?;
        owner
            .prepare_child(
                &self.cx,
                &FileName::new("candidate").map_err(storage_error)?,
            )
            .map_err(storage_error)?;
        Ok(ReleaseState::for_owner(self.root.path(), &self.owner))
    }

    /// The release's state, addressed through this session's state root.
    pub fn state_for_owner(&self) -> ReleaseState {
        ReleaseState::for_owner(self.root.path(), &self.owner)
    }

    pub(super) fn prepare_failed_history(
        &self,
        id: RunId,
    ) -> Result<effigy_kernel::fs::DirFd, ReleaseError> {
        let history = self.prepare_child(self.root.state_directory(), FAILED_HISTORY_DIR)?;
        let owner = self.prepare_child(&history, &self.owner.name().to_string())?;
        self.prepare_child(&owner, &id.to_string())
    }

    pub(super) fn prepare_child(
        &self,
        directory: &effigy_kernel::fs::DirFd,
        name: &str,
    ) -> Result<effigy_kernel::fs::DirFd, ReleaseError> {
        let name = effigy_kernel::fs::FileName::new(name).map_err(storage_error)?;
        directory
            .prepare_private_child(&self.cx, &name)
            .map_err(storage_error)
    }

    /// The effects one invocation journalled, read under the owner gate. An
    /// abort checks them before it discards anything.
    pub fn journal_effects(&self, id: RunId) -> Result<Vec<Effect>, ReleaseError> {
        self.read_journal_status(id, false)
            .map(|status| settlement_and_effects(status).1)
    }

    pub(super) fn journal_status(&self, id: RunId) -> Result<RunStatus, ReleaseError> {
        self.read_journal_status(id, true)
    }

    fn read_journal_status(
        &self,
        id: RunId,
        verify_owner: bool,
    ) -> Result<RunStatus, ReleaseError> {
        let observe = self
            .cx
            .child(Duration::from_secs(30))
            .operation()
            .observe()
            .map_err(|_| {
                ReleaseError::TaskInvocation("release state observation needs a deadline".into())
            })?;
        let root = match StateRoot::checkout_observe(&observe, &location(&self.repo_root)) {
            Observed::Verified(root, _) => root,
            Observed::Absent(_) | Observed::Unknown(_) => {
                return Err(storage_error("the release journal is unreadable"))
            }
        };
        let reader = match Store::read(&observe, &root) {
            Observed::Verified(reader, _) => reader,
            Observed::Absent(_) | Observed::Unknown(_) => {
                return Err(storage_error("the release journal is unreadable"))
            }
        };
        if verify_owner {
            match effigy_kernel::run::summary(&reader, id) {
                Observed::Verified(summary, _)
                    if summary
                        .invocation
                        .as_ref()
                        .is_some_and(|invocation| invocation.spec().owner == self.owner) => {}
                _ => {
                    return Err(storage_error(
                        "release Run journal does not identify this owner",
                    ))
                }
            }
        }
        match effigy_kernel::run::status(&observe, &root, &reader, id, next_invocation()) {
            Observed::Verified(status, _) => Ok(status),
            Observed::Unknown(reason) => {
                Err(storage_error(format!("release Run status: {reason}")))
            }
            Observed::Absent(_) => Err(storage_error("release Run is missing from the journal")),
        }
    }

    /// The checkpoint pointer the kernel engine record carries.
    pub fn read_checkpoint(&self) -> Result<Option<ReleaseCheckpoint>, ReleaseError> {
        let observe = self
            .cx
            .child(Duration::from_secs(30))
            .operation()
            .observe()
            .map_err(|_| {
                ReleaseError::TaskInvocation("release state observation needs a deadline".into())
            })?;
        let root = match StateRoot::checkout_observe(&observe, &location(&self.repo_root)) {
            Observed::Verified(root, _) => root,
            Observed::Absent(_) => return Ok(None),
            Observed::Unknown(reason) => {
                return Err(ReleaseError::TaskInvocation(format!(
                    "release state: {reason}"
                )))
            }
        };
        let reader = match Store::read(&observe, &root) {
            Observed::Verified(reader, _) => reader,
            Observed::Absent(_) => return Ok(None),
            Observed::Unknown(reason) => {
                return Err(ReleaseError::TaskInvocation(format!(
                    "release state store: {reason}"
                )))
            }
        };
        checkpoint_from_reader(&reader, &self.owner)
    }

    pub fn begin(&self, id: RunId, adapter: &mut ReportsOnly) -> Result<Run<'_>, ReleaseError> {
        let deadline = std::time::Instant::now() + OWNER_GATE_WAIT;
        Run::begin(
            &self.cx,
            &self.root,
            &invocation(self.checkout, self.owner.clone()),
            BeginOpts {
                id,
                wait: Wait::Until(deadline),
                acknowledge: Vec::new(),
                next: next_invocation(),
                custody: None,
            },
            &self.cleanup()?,
            adapter,
        )
        .map_err(|error| begin_error(&self.repo_root, error))
    }

    pub fn cleanup(&self) -> Result<CleanupContext, ReleaseError> {
        operation()
            .cleanup(self.cleanup_budget)
            .map_err(|_| ReleaseError::TaskInvocation("release cleanup budget is unusable".into()))
    }

    /// Settle exactly the named journaled invocation, without starting a release stage.
    pub fn settle_interrupted(&self, id: RunId) -> Result<(), ReleaseError> {
        let outcome = effigy_kernel::run::settle_interrupted(
            &self.cx,
            &self.root,
            &self.owner,
            id,
            next_invocation(),
            &self.cleanup()?,
            &mut ReportsOnly,
        )
        .map_err(|error| storage_error(format!("release settlement failed: {error}")))?;
        if outcome.cleanup() != effigy_kernel::outcome::CleanupOutcome::Complete {
            return Err(storage_error("release settlement left unresolved cleanup"));
        }
        Ok(())
    }

    /// The kernel run id of the last invocation, when the journal knows it.
    pub fn known_run(&self, run: &str) -> Result<Option<RunId>, ReleaseError> {
        run.parse::<RunId>().map(Some).map_err(|error| {
            ReleaseError::TaskInvocation(format!("`{run}` is not a release Run id: {error}"))
        })
    }
}

fn begin_error(repo_root: &Path, error: effigy_kernel::run::RunError) -> ReleaseError {
    use effigy_kernel::run::RunError;
    let message = match &error {
        RunError::Gate(_) => format!(
            "another release Run holds the release gate for {}; retry once it finishes: {error}",
            repo_root.display()
        ),
        RunError::PredecessorUnsettled { run, effects } => format!(
            "release Run {run} left {} unresolved effect(s) and cannot be settled automatically; inspect it with `effigy release receipt {run}` before resuming: {}",
            effects.len(),
            effects
                .iter()
                .map(|effect| format!(
                    "`{}` is {}",
                    effect.spec.kind,
                    effect.state.label()
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => format!("the kernel refused the release Run: {error}"),
    };
    ReleaseError::TaskInvocation(message)
}

fn local_owner(reader: &StoreReader, checkout: CheckoutId) -> Result<ResourceId, ReleaseError> {
    match reader.imported_owner("release") {
        Observed::Verified(owner, _)
            if owner.kind() == effigy_kernel::id::ResourceKind::Store
                && owner.scope() == Scope::Machine
                && owner
                    .key()
                    .first()
                    .and_then(Option::as_deref)
                    .is_some_and(|key| key.starts_with("release ")) =>
        {
            Ok(owner)
        }
        Observed::Absent(_) => Ok(release_owner(checkout)),
        Observed::Unknown(reason) => {
            Err(storage_error(format!("imported release owner: {reason}")))
        }
        Observed::Verified(owner, _) => Err(not_a_release_owner(&owner)),
    }
}

/// The refusal for an imported owner a release Run cannot adopt: it names the
/// key it found and the shape it needs, so no `Debug` of the observed value
/// reaches a person (effigy#402, Q-017).
fn not_a_release_owner(owner: &ResourceId) -> ReleaseError {
    let key = owner
        .key()
        .first()
        .and_then(Option::as_deref)
        .unwrap_or("a record with no key");
    storage_error(format!(
        "imported release owner `{key}` is not a release owner: a release Run adopts only a machine-scoped store record keyed `release <id>`"
    ))
}

fn checkpoint_from_reader(
    reader: &StoreReader,
    owner: &ResourceId,
) -> Result<Option<ReleaseCheckpoint>, ReleaseError> {
    match reader.resource(owner) {
        Observed::Verified(resource, _evidence) => {
            let Some(engine) = resource.engine else {
                return Ok(None);
            };
            let checkpoint: ReleaseCheckpoint =
                serde_json::from_value(engine).map_err(|error| {
                    ReleaseError::TaskInvocation(format!(
                        "the release checkpoint in the kernel store is unreadable: {error}"
                    ))
                })?;
            if checkpoint.schema != RELEASE_CHECKPOINT_SCHEMA {
                return Err(ReleaseError::TaskInvocation(format!(
                    "the release checkpoint schema `{}` is not `{RELEASE_CHECKPOINT_SCHEMA}`; this Effigy cannot continue that Run",
                    checkpoint.schema
                )));
            }
            Ok(Some(checkpoint))
        }
        Observed::Absent(AbsenceProof::NoRow { .. }) => Ok(None),
        Observed::Absent(_) => Ok(None),
        Observed::Unknown(reason) => Err(ReleaseError::TaskInvocation(format!(
            "release state: {reason}"
        ))),
    }
}

/// What the journal says about the invocation that wrote a record. It is an
/// observation for `release status`; it never changes the recorded stage
/// outcome, which is what the receipt renders (contract 054 §12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseSettlement {
    /// The invocation still holds the Run.
    Live,
    /// The invocation was interrupted and `release settle` has not run.
    Interrupted,
    /// The invocation closed, but its cleanup did not settle.
    Incomplete,
    /// The invocation closed and its cleanup settled.
    Settled,
}

/// A record and the settlement its invocation reached in the journal.
#[derive(Debug, Clone)]
pub struct ReleaseObservation {
    pub record: ReleaseRecord,
    pub settlement: ReleaseSettlement,
    /// The effects the invocation journalled. Only a closed invocation has them.
    pub run_effects: Vec<Effect>,
}

/// Read a release's record without opening the state root for effects.
///
/// Every surface that is a pure read — `release status`, `release receipt` —
/// uses this, so it never creates or changes the state root (contract 052 R2).
pub fn read_release_record(
    home: &Path,
    repo_root: &Path,
) -> Result<Option<ReleaseRecord>, ReleaseError> {
    Ok(read_release_observation(home, repo_root)?.map(|observation| observation.record))
}

/// `read_release_observation` for the user's `HOME`, when it is absolute.
pub fn read_release_observation_for_root(
    repo_root: &Path,
) -> Result<Option<ReleaseObservation>, ReleaseError> {
    match StateRoot::home_from_env() {
        Some(home) => read_release_observation(&home, repo_root),
        None => Ok(None),
    }
}

/// Read a release's record and its journal settlement, as a pure read.
pub fn read_release_observation(
    home: &Path,
    repo_root: &Path,
) -> Result<Option<ReleaseObservation>, ReleaseError> {
    let op = OperationContext::new(
        Deadline::At(std::time::Instant::now() + Duration::from_secs(30)),
        CancelToken::default(),
        limits(),
        EffectClass::Observe,
        Placement::Host,
    );
    let observe = op.observe().map_err(|_| {
        ReleaseError::TaskInvocation("release state observation needs a deadline".into())
    })?;
    let root = match StateRoot::checkout_observe_in(&observe, home, &location(repo_root)) {
        Observed::Verified(root, _) => root,
        Observed::Absent(_) => return Ok(None),
        Observed::Unknown(reason) => {
            return Err(ReleaseError::TaskInvocation(format!(
                "release state: {reason}"
            )))
        }
    };
    let reader = match Store::read(&observe, &root) {
        Observed::Verified(reader, _) => reader,
        // The state root exists but its journal does not. A checkout that never
        // ran a release left no release state either, so it has no Run; durable
        // release state whose journal has gone missing is an error, never no
        // Run (contract 054 §12).
        Observed::Absent(_) => match remaining_release_state(root.path())? {
            Some(directory) => {
                return Err(storage_error(format!(
                    "the release journal is missing while release state remains at {}; the journal is the only record of settled effects, so restore it or remove that release state before continuing",
                    directory.display()
                )))
            }
            None => return Ok(None),
        },
        Observed::Unknown(reason) => {
            return Err(ReleaseError::TaskInvocation(format!(
                "release state store: {reason}"
            )))
        }
    };
    let checkout = checkout(repo_root, false)?
        .ok_or_else(|| storage_error("journal exists without its checkout identity"))?;
    let owner = local_owner(&reader, checkout)?;
    match checkpoint_from_reader(&reader, &owner)? {
        Some(checkpoint) => {
            let state = ReleaseState::for_owner(root.path(), &owner);
            if !record_path_is_owned(&state, Path::new(&checkpoint.record)) {
                return Err(ReleaseError::TaskInvocation(format!(
                    "release Run {} points its state outside this release's state directory",
                    checkpoint.release_id
                )));
            }
            let record = state.read_record()?.ok_or_else(|| storage_error(format!(
                "release {} has a checkpoint but its record is missing; preserving the journal for recovery", checkpoint.release_id)))?;
            state.check_transition(&checkpoint)?;
            let (settlement, run_effects) = settlement_of(&observe, &root, &reader, &record)?;
            Ok(Some(ReleaseObservation {
                record,
                settlement,
                run_effects,
            }))
        }
        None => Ok(None),
    }
}

/// Read a preserved failed run by its release id without opening an effect session.
pub(super) fn read_failed_history(
    home: &Path,
    repo_root: &Path,
    id: RunId,
) -> Result<Option<ReleaseRecord>, ReleaseError> {
    let observe = operation()
        .observe()
        .map_err(|_| storage_error("history observation context"))?;
    let root = match StateRoot::checkout_observe_in(&observe, home, &location(repo_root)) {
        Observed::Verified(root, _) => root,
        Observed::Absent(_) => return Ok(None),
        Observed::Unknown(reason) => return Err(storage_error(reason)),
    };
    let reader = match Store::read(&observe, &root) {
        Observed::Verified(reader, _) => reader,
        Observed::Absent(_) => return Ok(None),
        Observed::Unknown(reason) => return Err(storage_error(reason)),
    };
    let checkout = checkout(repo_root, false)?
        .ok_or_else(|| storage_error("journal exists without its checkout identity"))?;
    let owner = local_owner(&reader, checkout)?;
    let directory = ReleaseState::for_owner(root.path(), &owner).failed_history(id);
    if !directory
        .join("recovery.json")
        .try_exists()
        .map_err(storage_error)?
    {
        return Ok(None);
    }
    let archive = ReleaseState {
        record_path: directory.join("record.json"),
        candidate_dir: directory.join("candidate"),
    };
    let record = archive
        .read_record()?
        .ok_or_else(|| storage_error("archived release record missing"))?;
    if record.release_id != id.to_string() || record.status != super::ReleaseRunStatus::Failed {
        return Err(storage_error(
            "archived release record does not match its failed run",
        ));
    }
    Ok(Some(record))
}

/// Durable release state a missing journal would otherwise hide: any release
/// record or receipt left under the state root's release directory.
fn remaining_release_state(state_root: &Path) -> Result<Option<PathBuf>, ReleaseError> {
    let directory = state_root.join(RELEASE_STATE_DIR);
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage_error(error)),
    };
    for entry in entries {
        let path = entry.map_err(storage_error)?.path();
        if path.join("record.json").is_file() || path.join(RELEASE_RECEIPT_FILE).is_file() {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Observe the record's invocation in the journal. A missing or unreadable
/// row is an error, never a guess; a pending or incomplete settlement is a
/// value, not a change to the record.
fn settlement_of(
    observe: &effigy_kernel::ctx::ObserveContext,
    root: &StateRoot,
    reader: &StoreReader,
    record: &ReleaseRecord,
) -> Result<(ReleaseSettlement, Vec<Effect>), ReleaseError> {
    let id = record.run_id.parse::<RunId>().map_err(storage_error)?;
    match effigy_kernel::run::status(observe, root, reader, id, next_invocation()) {
        Observed::Verified(status, _) => Ok(settlement_and_effects(status)),
        Observed::Unknown(reason) => Err(storage_error(format!("release Run status: {reason}"))),
        Observed::Absent(_) => Err(storage_error("release Run is missing from the journal")),
    }
}

/// The settlement a journal status reports, with the effects a closed
/// invocation journalled.
fn settlement_and_effects(status: RunStatus) -> (ReleaseSettlement, Vec<Effect>) {
    let settlement = settlement_from(&status);
    let effects = match status {
        RunStatus::Closed { effects, .. } => effects,
        RunStatus::Live(_) | RunStatus::Interrupted { .. } => Vec::new(),
    };
    (settlement, effects)
}

fn settlement_from(status: &effigy_kernel::run::RunStatus) -> ReleaseSettlement {
    use effigy_kernel::run::RunStatus;
    match status {
        RunStatus::Live(_) => ReleaseSettlement::Live,
        RunStatus::Interrupted { .. } => ReleaseSettlement::Interrupted,
        RunStatus::Closed {
            complete: false, ..
        } => ReleaseSettlement::Incomplete,
        RunStatus::Closed { complete: true, .. } => ReleaseSettlement::Settled,
    }
}

/// A record path is under this release's state directory, never anywhere else.
pub fn record_path_is_owned(state: &ReleaseState, path: &Path) -> bool {
    path == state.record_path
}

#[cfg(test)]
mod tests {
    use effigy_kernel::id::Generation;
    use effigy_kernel::run::{
        Effect, EffectSpec, EffectState, RunError, Settlement as EffectSettlement,
    };

    use super::*;

    #[test]
    fn a_closed_run_reports_settlement_without_changing_its_outcome() {
        use effigy_kernel::outcome::WorkloadOutcome;
        use effigy_kernel::run::RunStatus;
        let closed = |complete| RunStatus::Closed {
            workload: WorkloadOutcome::Succeeded,
            complete,
            effects: Vec::new(),
        };
        assert_eq!(settlement_from(&closed(true)), ReleaseSettlement::Settled);
        assert_eq!(
            settlement_from(&closed(false)),
            ReleaseSettlement::Incomplete
        );
    }

    fn effect(kind: &str, state: EffectState) -> Effect {
        Effect {
            sequence: 1,
            spec: EffectSpec {
                target: Fence {
                    resource: ResourceId::store(Scope::Machine, "release core")
                        .expect("valid release owner"),
                    generation: Generation::new(1),
                },
                kind: kind.to_owned(),
                payload: serde_json::json!({}),
                settlement: EffectSettlement::Retain,
                required: true,
            },
            state,
            receipt: None,
            reason: None,
        }
    }

    /// An imported owner a release Run cannot adopt names its key and the
    /// shape a release owner has. The observed `ResourceId` Debug tree never
    /// reaches the reader (effigy#402, Q-017).
    #[test]
    fn a_foreign_imported_owner_refusal_names_the_key_in_words() {
        let owner = ResourceId::store(Scope::Machine, "gateway-endpoints")
            .expect("a valid non-release owner");
        let rendered = not_a_release_owner(&owner).to_string();
        assert!(
            rendered.contains("imported release owner `gateway-endpoints`"),
            "the key it found is named: {rendered}"
        );
        assert!(
            rendered.contains("keyed `release <id>`"),
            "the shape it needs is named: {rendered}"
        );
        assert!(
            !rendered.contains("ResourceId"),
            "no `Debug` structure reaches a person: {rendered}"
        );
        assert!(
            !rendered.contains("Scope::"),
            "no variant name reaches a person: {rendered}"
        );
    }

    /// A predecessor's unresolved effects are named in words: the reader gets
    /// what is unsettled and what to run, never an `Effect { … }` Debug tree
    /// (effigy#402, Q-017).
    #[test]
    fn an_unsettled_predecessor_names_its_effects_in_words() {
        let error = begin_error(
            Path::new("/repo"),
            RunError::PredecessorUnsettled {
                run: RunId::new(1_700_000_000_000, [7; 10]).expect("valid run id"),
                effects: vec![
                    effect("publish tag", EffectState::Unknown),
                    effect("push branch", EffectState::Residue),
                ],
            },
        )
        .to_string();
        assert!(
            error.contains("`publish tag` is unknown"),
            "the effect and its state are words: {error}"
        );
        assert!(
            error.contains("`push branch` is left as residue"),
            "{error}"
        );
        assert!(error.contains("`effigy release receipt"), "{error}");
        assert!(!error.contains("Effect {"), "{error}");
        assert!(!error.contains("Unknown"), "{error}");
    }
}
