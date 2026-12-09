//! The Linux artifact builder's staged source closure (effigy#715).
//!
//! A development checkout outside every mount the release Colima profile shares
//! has no source the VM can compile: a bind of its host path silently becomes an
//! empty VM directory. This module stages the exact source closure the build
//! needs into the checkout's own child of the profile's writable mount and
//! records what it staged, so the builder compiles the caller's current bytes
//! and the caller gets the artifact back.
//!
//! The closure is the checkout's tracked working tree: every path `git ls-files`
//! reports, read from the working tree so uncommitted edits are part of it. It
//! is never a recursive copy: Effigy's private state, local secret files,
//! ignored and untracked files, and submodule contents are excluded by rule and
//! recorded as excluded. A symlink, a missing tracked file or a path that cannot
//! be read refuses with the concrete cause instead of staging something else.
//!
//! [`working_tree_source`] is the companion closure a general remote task ships:
//! the same tracked closure extended with the checkout's untracked, non-ignored
//! files, so a newly written source file reaches the machine as it reaches local
//! execution (effigy#1244). A tracked relative symlink that stays inside the
//! checkout ships as a Git link (effigy#1261). The release Linux artifact closure
//! stays tracked-only and refuses every link.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use effigy_containers::artifact_source::{
    ensure_owned_stage_directory, StageBinding, StageManifest, StagePlan, StageState, StagedFile,
    ARTIFACT_BINARY_CAP_BYTES, ARTIFACT_EXPORT_DIR, ARTIFACT_RECEIPT_CAP_BYTES,
    ARTIFACT_SIDECAR_CAP_BYTES, STAGED_SOURCE_CAP_BYTES, STAGE_EXCLUDED_PREFIXES,
    STAGE_INVENTORY_FILE, STAGE_SCHEMA,
};

use crate::runner::error::RunnerError;

/// The staged closure this build compiles.
#[derive(Debug, Clone)]
pub(in crate::runner) struct StagedSource {
    pub manifest: StageManifest,
    /// Whether this staging wrote or removed anything. An unchanged closure
    /// keeps the builder's warm cargo target and needs no rewrite.
    pub changed: bool,
    /// Digest of the inventory file inside the bound tree, and the number of
    /// source files it lists. The container proves both before compiling.
    pub inventory_digest: String,
    /// Exact bytes this checkout's closure carries: the whole of this staging's
    /// host write, and the figure the write-boundary record reports.
    pub bytes: u64,
}

fn refusal(reason: impl std::fmt::Display) -> RunnerError {
    RunnerError::task_invocation(reason.to_string())
}

/// Stage this checkout's source closure into its owned directory under the
/// release profile's writable mount.
///
/// A record naming another checkout, scope or project is refused before any
/// write: staging never clobbers another owner's source. Ordinary incremental
/// builds keep the same directory, so the builder's cargo target stays warm and
/// the caller's project identity does not move.
pub(in crate::runner) fn stage(
    repo_root: &Path,
    policy: &effigy_containers::EffectiveContainerPolicy,
    plan: &StagePlan,
) -> Result<StagedSource, RunnerError> {
    let scope = effigy_core::worktree_scope::load(repo_root)
        .map_err(|error| refusal(format!("cannot resolve this checkout's run scope: {error}")))?;
    let binding = StageBinding::resolve(
        repo_root,
        &policy.project_name,
        &policy.profile,
        scope.as_deref(),
    )?;
    let caller = binding.caller.clone();
    // Ownership is proved before anything is created, written or removed: this
    // checkout's own record, or a child with nothing in it to adopt. A real
    // directory at the derived path proves nothing on its own.
    let previous = prove_owned_child(repo_root, plan, &binding)?;
    let closure = workspace_closure(&caller, ClosureMode::TrackedOnly)?;
    // This staging's host writes are exactly the closure's bytes, and the
    // closure is known before the first file is written (effigy#743). Refusing
    // here keeps the shared mount's write surface finite without inventing a
    // quota: a source tree larger than the declared cap is never written.
    let closure_bytes = closure.bytes;
    if closure_bytes > STAGED_SOURCE_CAP_BYTES {
        return Err(refusal(format!(
            "this checkout's source closure is {closure_bytes} bytes, above the declared {STAGED_SOURCE_CAP_BYTES}-byte staged-source cap; nothing was staged"
        )));
    }
    // Only now, with ownership proved, is the owned leaf created: it is this
    // producer's child, not an existing directory this checkout never recorded.
    ensure_owned_stage_directory(plan, &plan.stage_root, &binding)?;
    let mut changed = false;
    // Record the binding before the first byte lands, so an interrupted run
    // leaves this checkout's own record instead of an unrecorded tree that a
    // later run would have to guess about.
    let staged_manifest = StageManifest {
        schema: STAGE_SCHEMA.to_owned(),
        caller: caller.clone(),
        scope: binding.scope.clone(),
        project: binding.project.clone(),
        profile: binding.profile.clone(),
        source: plan.source.clone(),
        closure: closure.digest.clone(),
        source_staged: true,
        // Written before the first file so an interrupted run leaves this
        // checkout's own record. It claims no closure until every file and the
        // inventory are on disk, so a crash here is recoverable rather than a
        // record that describes bytes nobody wrote.
        state: StageState::Pending,
        render_digest: previous
            .as_ref()
            .and_then(|record| record.render_digest.clone()),
        head: closure.head.clone(),
        files: closure.files.clone(),
        submodules: closure.submodules.clone(),
        excluded: STAGE_EXCLUDED_PREFIXES
            .iter()
            .map(|prefix| (*prefix).to_owned())
            .collect(),
    };
    write_manifest(plan, &staged_manifest)?;
    let bound = ensure_owned_stage_directory(plan, &plan.source, &binding)?;
    // The staged tree is the caller's closure and nothing else. The build's own
    // `.effigy` tree — a previous export, or the cargo target an older producer
    // wrote into the bound source — is never source, so it is cleared before this
    // build. Every `.effigy` entry a later census sees is then attributable to
    // this build alone (effigy#743).
    changed |= clear_superseded_build_output(&plan.source)?;
    // Write the closure, then remove what it no longer names. The staged tree is
    // this checkout's own build source, so a deleted or renamed file must not
    // survive as stale input.
    for (relative, file) in &closure.files {
        let target = plan.source.join(relative);
        // The staged bytes decide, never a record: after an interrupted run the
        // record can describe a closure the tree does not carry, and trusting it
        // would leave that file stale forever.
        if staged_file_matches(&target, file) {
            continue;
        }
        let source = caller.join(relative);
        let bytes = std::fs::read(&source).map_err(|error| {
            refusal(format!(
                "cannot read tracked source `{}` for staging: {error}",
                source.display()
            ))
        })?;
        if sha256_hex(&bytes) != file.sha256 {
            return Err(refusal(format!(
                "tracked source `{}` changed while it was staged; nothing was bound",
                source.display()
            )));
        }
        if let Some(parent) = target.parent() {
            ensure_owned_directory_chain(&bound, parent)?;
        }
        replace_unowned_entry(&target)?;
        write_file_atomically(&target, &bytes, file.executable)?;
        changed = true;
    }
    changed |= remove_unaccounted(&plan.source, &closure.files)?;

    let mut manifest = staged_manifest;
    // A record written ahead of the files keeps this checkout's ownership; a
    // later run completes whatever an interruption left unfinished.
    if previous.as_ref() != Some(&manifest) {
        changed = true;
    }
    // `caller` is carried by the record written above; the closure's own copies
    // are consumed here.
    let _ = &caller;
    // The inventory names every staged file and its digest inside the bound
    // tree, so the container can prove the whole closure itself rather than two
    // sentinels. It is written last: a crash leaves a closure without a usable
    // inventory rather than an inventory that describes absent bytes.
    let inventory = inventory_bytes(&manifest);
    replace_unowned_entry(&plan.inventory())?;
    if std::fs::read(plan.inventory()).ok().as_deref() != Some(inventory.as_slice()) {
        write_file_atomically(&plan.inventory(), &inventory, false)?;
        changed = true;
    }
    // Prove the whole staged closure from disk, not just the sentinels: every
    // recorded digest, no unaccounted file, and the recorded digest count.
    verify_staged(plan, &manifest)?;
    // Only now does the record claim the closure.
    manifest.state = StageState::Complete;
    write_manifest(plan, &manifest)?;
    Ok(StagedSource {
        manifest,
        changed,
        inventory_digest: sha256_hex(&inventory),
        bytes: closure_bytes,
    })
}

/// Remove superseded build output from the staged source.
///
/// Only the staged source root is touched, and only its `.effigy` entry: a link
/// there is removed as a link, never followed. The closure never carries that
/// path (it is excluded by rule), so nothing the caller tracks is at risk.
fn clear_superseded_build_output(source: &Path) -> Result<bool, RunnerError> {
    let output = source.join(".effigy");
    match std::fs::symlink_metadata(&output) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            std::fs::remove_file(&output).map_err(|error| {
                refusal(format!(
                    "cannot clear the superseded staged build output `{}`: {error}",
                    output.display()
                ))
            })?;
            Ok(true)
        }
        Ok(_) => {
            std::fs::remove_dir_all(&output).map_err(|error| {
                refusal(format!(
                    "cannot clear the superseded staged build output `{}`: {error}",
                    output.display()
                ))
            })?;
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(refusal(format!(
            "cannot inspect the staged build output `{}`: {error}",
            output.display()
        ))),
    }
}

/// The inventory the container reads: one `sha256  path` line per staged file,
/// in path order, exactly as `sha256sum` prints them.
fn inventory_bytes(manifest: &StageManifest) -> Vec<u8> {
    let mut body = String::new();
    for (relative, file) in &manifest.files {
        body.push_str(&file.sha256);
        body.push_str("  ");
        body.push_str(relative);
        body.push('\n');
    }
    body.into_bytes()
}

/// The staged tree must carry exactly the bytes the record names. Every file is
/// hashed and the tree is walked for unaccounted source, so a stale, missing or
/// aliased input is refused here rather than compiled.
fn verify_staged(plan: &StagePlan, manifest: &StageManifest) -> Result<(), RunnerError> {
    for (relative, expected) in &manifest.files {
        let path = plan.source.join(relative);
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
            refusal(format!(
                "staged source `{}` is missing or unreadable: {error}",
                path.display()
            ))
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(refusal(format!(
                "staged source `{}` is not a regular file; the closure is unproven",
                path.display()
            )));
        }
        let bytes = std::fs::read(&path).map_err(|error| {
            refusal(format!(
                "staged source `{}` is unreadable: {error}",
                path.display()
            ))
        })?;
        if sha256_hex(&bytes) != expected.sha256 {
            return Err(refusal(format!(
                "staged source `{}` does not carry the digest this build recorded; nothing was bound",
                path.display()
            )));
        }
        if is_executable(&metadata) != expected.executable {
            return Err(refusal(format!(
                "staged source `{}` does not carry the executable mode this build recorded (recorded executable: {}); nothing was bound",
                path.display(),
                expected.executable
            )));
        }
    }
    let accounted = manifest.files.len();
    let found = count_source_files(&plan.source, "")?;
    if found != accounted {
        return Err(refusal(format!(
            "the staged source `{}` carries {found} files, not the {accounted} this build recorded; nothing was bound",
            plan.source.display()
        )));
    }
    Ok(())
}

/// Every staged source file, excluding the build's own `.effigy` output and the
/// inventory itself. Links are counted as entries and never followed.
fn count_source_files(directory: &Path, prefix: &str) -> Result<usize, RunnerError> {
    let mut count = 0;
    for entry in std::fs::read_dir(directory).map_err(|error| {
        refusal(format!(
            "cannot read the staged source `{}`: {error}",
            directory.display()
        ))
    })? {
        let entry = entry.map_err(|error| {
            refusal(format!(
                "cannot read the staged source `{}`: {error}",
                directory.display()
            ))
        })?;
        // Directory entries are single components; Unix backslashes are name data.
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if relative == ".effigy" || relative == STAGE_INVENTORY_FILE {
            continue;
        }
        let file_type = entry.file_type().map_err(|error| {
            refusal(format!(
                "cannot inspect staged entry `{}`: {error}",
                entry.path().display()
            ))
        })?;
        if file_type.is_dir() {
            count += count_source_files(&entry.path(), &relative)?;
        } else {
            count += 1;
        }
    }
    Ok(count)
}

/// Create one staged directory of this environment's own. A link in its place
/// is removed as a link — never followed, so nothing outside the owned tree is
/// touched — and the result must be a real directory.
fn ensure_owned_directory(directory: &Path) -> Result<(), RunnerError> {
    if let Ok(metadata) = std::fs::symlink_metadata(directory) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            std::fs::remove_file(directory).map_err(|error| {
                refusal(format!(
                    "cannot replace the unowned staged directory `{}`: {error}",
                    directory.display()
                ))
            })?;
        }
    }
    std::fs::create_dir_all(directory).map_err(|error| {
        refusal(format!(
            "cannot create the staged directory `{}`: {error}",
            directory.display()
        ))
    })?;
    let metadata = std::fs::symlink_metadata(directory).map_err(|error| {
        refusal(format!(
            "cannot inspect the staged directory `{}`: {error}",
            directory.display()
        ))
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(refusal(format!(
            "the staged directory `{}` is not a directory of its own",
            directory.display()
        )));
    }
    Ok(())
}

/// Whether the staged path already carries exactly the closure's entry: the
/// same bytes and the same executable bit. A mode-only change in the caller is a
/// changed input, so bytes alone are not enough.
fn staged_file_matches(path: &Path, file: &StagedFile) -> bool {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return false;
    }
    if is_executable(&metadata) != file.executable {
        return false;
    }
    std::fs::read(path)
        .map(|bytes| sha256_hex(&bytes) == file.sha256)
        .unwrap_or(false)
}

/// Whether this staged entry carries an executable bit for its owner classes.
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

/// Publish the binding record atomically beside the staged trees.
fn write_manifest(plan: &StagePlan, record: &StageManifest) -> Result<(), RunnerError> {
    let body = serde_json::to_vec_pretty(record)
        .map_err(|error| refusal(format!("cannot render the stage record: {error}")))?;
    write_file_atomically(&plan.manifest, &body, false)
}

/// Read this checkout's own binding record for the staged child, or prove that
/// the child holds nothing to adopt. Anything else refuses before any mutation.
fn prove_owned_child(
    repo_root: &Path,
    plan: &StagePlan,
    binding: &StageBinding,
) -> Result<Option<StageManifest>, RunnerError> {
    let entries = match std::fs::read_dir(&plan.stage_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(refusal(format!(
                "cannot read the staged child `{}`: {error}",
                plan.stage_root.display()
            )))
        }
    };
    let empty = entries
        .into_iter()
        .next()
        .transpose()
        .map_err(|error| {
            refusal(format!(
                "cannot read the staged child `{}`: {error}",
                plan.stage_root.display()
            ))
        })?
        .is_none();
    if empty {
        return Ok(None);
    }
    match std::fs::symlink_metadata(&plan.manifest) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(refusal(format!(
                "staged source record `{}` is not a regular file; the staged child `{}` is not written, cleaned or adopted",
                plan.manifest.display(),
                plan.stage_root.display()
            )))
        }
        Ok(_) => {
            let record = StageManifest::read(plan).map_err(|error| {
                refusal(format!(
                    "{error}; the staged child `{}` already holds entries this checkout did not record, so it is not written, cleaned or adopted",
                    plan.stage_root.display()
                ))
            })?;
            record
                .verify_binding(plan, binding)
                .map_err(|reason| refusal(format!("{reason}; it is not written, cleaned or adopted")))?;
            let _ = repo_root;
            Ok(Some(record))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(refusal(format!(
            "the staged child `{}` already holds entries but carries no binding record for checkout `{}`; it is not written, cleaned or adopted",
            plan.stage_root.display(),
            binding.caller.display()
        ))),
        Err(error) => Err(refusal(format!(
            "cannot read staged source record `{}`: {error}",
            plan.manifest.display()
        ))),
    }
}

/// Create the staged directories between the bound root and `target`, one
/// component at a time. An existing link is removed as a link, so creating a
/// directory can never reach through an alias into another tree.
fn ensure_owned_directory_chain(root: &Path, target: &Path) -> Result<(), RunnerError> {
    let relative = target.strip_prefix(root).map_err(|_| {
        refusal(format!(
            "staged directory `{}` is outside the bound source `{}`",
            target.display(),
            root.display()
        ))
    })?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(refusal(format!(
                "staged directory `{}` is not a plain path below `{}`",
                target.display(),
                root.display()
            )));
        };
        current.push(name);
        ensure_owned_directory(&current)?;
    }
    Ok(())
}

/// Remove an entry that must not be there as a link or a directory before this
/// invocation writes its file in its place. A link is unlinked, never followed.
fn replace_unowned_entry(path: &Path) -> Result<(), RunnerError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            std::fs::remove_file(path).map_err(|error| {
                refusal(format!(
                    "cannot remove the unowned staged link `{}`: {error}",
                    path.display()
                ))
            })?;
        }
        Ok(metadata) if metadata.is_dir() => {
            return Err(refusal(format!(
                "staged path `{}` is a directory where this build writes a file",
                path.display()
            )));
        }
        _ => {}
    }
    Ok(())
}

/// Remove staged source the closure no longer names. The tree is this
/// checkout's own build source, so a deleted or renamed file must not survive
/// as stale input; a link is removed as a link and never traversed.
fn remove_unaccounted(
    source: &Path,
    files: &BTreeMap<String, StagedFile>,
) -> Result<bool, RunnerError> {
    remove_unaccounted_tree(source, "", files)
}

fn remove_unaccounted_tree(
    directory: &Path,
    prefix: &str,
    files: &BTreeMap<String, StagedFile>,
) -> Result<bool, RunnerError> {
    let mut removed = false;
    for entry in std::fs::read_dir(directory).map_err(|error| {
        refusal(format!(
            "cannot read staged source `{}`: {error}",
            directory.display()
        ))
    })? {
        let entry = entry.map_err(|error| {
            refusal(format!(
                "cannot read staged source `{}`: {error}",
                directory.display()
            ))
        })?;
        // Directory entries are single components; Unix backslashes are name data.
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        // The staged tree's own records are Effigy's, not the caller's source:
        // they stay, and they are never handed back as source. The build's
        // `.effigy` output is cleared before every staging instead.
        if prefix.is_empty() && (name == ".effigy" || name == STAGE_INVENTORY_FILE) {
            continue;
        }
        let file_type = entry.file_type().map_err(|error| {
            refusal(format!(
                "cannot inspect staged entry `{}`: {error}",
                entry.path().display()
            ))
        })?;
        // `file_type` is the entry's own kind: a symlink here is never a
        // directory, so recursion cannot follow an alias out of the tree.
        if file_type.is_dir() && !file_type.is_symlink() {
            if remove_unaccounted_tree(&entry.path(), &relative, files)? {
                removed = true;
            }
            let empty = std::fs::read_dir(entry.path())
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false);
            if empty {
                std::fs::remove_dir(entry.path()).map_err(|error| {
                    refusal(format!(
                        "cannot remove empty staged directory `{}`: {error}",
                        entry.path().display()
                    ))
                })?;
            }
            continue;
        }
        if files.contains_key(&relative) {
            continue;
        }
        std::fs::remove_file(entry.path()).map_err(|error| {
            refusal(format!(
                "cannot remove stale staged source `{}`: {error}",
                entry.path().display()
            ))
        })?;
        removed = true;
    }
    Ok(removed)
}

/// The caller's tracked working-tree closure: its file digests, its submodule
/// pins and a digest over both, in path order.
struct WorkspaceClosure {
    files: BTreeMap<String, StagedFile>,
    submodules: BTreeMap<String, String>,
    /// Tracked in-repo symlinks, each with the raw target text it carries.
    symlinks: BTreeMap<String, String>,
    head: Option<String>,
    digest: String,
    /// Exact bytes the closure carries, read from this checkout while it is
    /// listed. Staging refuses above its declared cap before writing any of it.
    bytes: u64,
}

/// Which paths a closure carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClosureMode {
    /// The tracked working tree alone: the release Linux artifact contract, and
    /// the set the closure digest covers (effigy#715).
    TrackedOnly,
    /// The tracked working tree plus this checkout's untracked, non-ignored
    /// files: what a general remote task ships (effigy#1244).
    WorkingTree,
}

/// Expose the closure digest without making its inventory representation public
/// to the artifact transfer boundary.
pub(in crate::runner) fn workspace_source_digest(caller: &Path) -> Result<String, RunnerError> {
    Ok(workspace_closure(caller, ClosureMode::TrackedOnly)?.digest)
}

/// The entries of a source closure: regular files with their executable bit,
/// and submodules with the commit they record. Which paths appear depends on the
/// closure that produced them; excluded paths never do.
#[derive(Debug)]
pub(in crate::runner) struct AuthorizedSource {
    pub(in crate::runner) files: Vec<(String, bool)>,
    pub(in crate::runner) submodules: Vec<(String, String)>,
    /// Tracked in-repo symlinks as `(path, raw target)`. Only the working-tree
    /// closure carries any; the link is recorded as a Git link, never followed.
    pub(in crate::runner) symlinks: Vec<(String, String)>,
}

/// The authorized source closure: the checkout's tracked working tree alone.
/// Untracked and excluded paths never appear, so a release Linux artifact build
/// compiles exactly the source its contract names.
pub(in crate::runner) fn authorized_source(caller: &Path) -> Result<AuthorizedSource, RunnerError> {
    Ok(authorized_from(workspace_closure(
        caller,
        ClosureMode::TrackedOnly,
    )?))
}

/// The working-tree source closure a general remote task ships: the tracked
/// working tree plus the checkout's untracked, non-ignored files, so a file that
/// was just written reaches the remote machine as it reaches local execution
/// (effigy#1244). A tracked relative symlink that stays inside the checkout
/// appears as a link (effigy#1261). Effigy's private state, local secret files,
/// ignored paths, untracked links and other non-regular entries never appear.
pub(in crate::runner) fn working_tree_source(
    caller: &Path,
) -> Result<AuthorizedSource, RunnerError> {
    Ok(authorized_from(workspace_closure(
        caller,
        ClosureMode::WorkingTree,
    )?))
}

fn authorized_from(closure: WorkspaceClosure) -> AuthorizedSource {
    AuthorizedSource {
        files: closure
            .files
            .iter()
            .map(|(path, file)| (path.clone(), file.executable))
            .collect(),
        submodules: closure.submodules.into_iter().collect(),
        symlinks: closure.symlinks.into_iter().collect(),
    }
}

fn workspace_closure(caller: &Path, closure: ClosureMode) -> Result<WorkspaceClosure, RunnerError> {
    let output = effigy_core::git_exec::run_git_output(
        Some(caller),
        &["ls-files", "-s", "-z"],
        |error| {
            refusal(format!(
                "cannot list the tracked source of `{}`: {error}",
                caller.display()
            ))
        },
        |detail| {
            refusal(format!(
                "cannot list the tracked source of `{}`: {detail}",
                caller.display()
            ))
        },
    )?;
    let raw = String::from_utf8(output.stdout).map_err(|error| {
        refusal(format!(
            "the tracked source list of `{}` is not UTF-8: {error}",
            caller.display()
        ))
    })?;
    let mut files = BTreeMap::new();
    let mut submodules = BTreeMap::new();
    let mut symlinks = BTreeMap::new();
    let mut bytes_total = 0u64;
    // Every tracked link, known before any is validated, so a target can be checked
    // against links that come later in Git's path order (effigy#1261).
    let tracked_links: BTreeSet<String> = raw
        .split('\0')
        .filter_map(|record| {
            let (meta, relative) = record.split_once('\t')?;
            (meta.split(' ').next() == Some("120000")).then(|| relative.to_owned())
        })
        .collect();
    for record in raw.split('\0').filter(|record| !record.is_empty()) {
        let (meta, relative) = record.split_once('\t').ok_or_else(|| {
            refusal(format!(
                "tracked source record `{record}` of `{}` has no path",
                caller.display()
            ))
        })?;
        let mut fields = meta.split(' ');
        let mode = fields.next().unwrap_or_default();
        let object = fields.next().unwrap_or_default();
        // Git already uses `/` between components; a Unix backslash is literal path data.
        let relative = relative.to_owned();
        if excluded_path(&relative) {
            continue;
        }
        let path = caller.join(&relative);
        // A submodule has no working-tree bytes here: its contents are never
        // copied, and the commit the caller records is kept as evidence.
        if mode == "160000" {
            submodules.insert(relative, object.to_owned());
            continue;
        }
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
            refusal(format!(
                "tracked source `{}` is missing or unreadable: {error}",
                path.display()
            ))
        })?;
        if mode == "120000" {
            // A Git link's content is its target text. It ships as a link only in
            // the working-tree closure, and only when the target stays in-repo.
            if closure == ClosureMode::TrackedOnly {
                return Err(refusal(format!(
                    "tracked source `{}` is a symlink; it is not staged, because a link could carry an unaccounted path into the builder",
                    path.display()
                )));
            }
            if !metadata.is_symlink() {
                return Err(refusal(format!(
                    "tracked symlink `{}` is no longer a symlink in the working tree; it is not staged",
                    path.display()
                )));
            }
            let target = in_repo_link_target(&relative, &path, &tracked_links)?;
            bytes_total += target.len() as u64;
            working_tree_cap(bytes_total)?;
            symlinks.insert(relative, target);
            continue;
        }
        if metadata.is_symlink() {
            return Err(refusal(format!(
                "tracked source `{}` is a symlink in the working tree but Git records a regular file; it is not staged",
                path.display()
            )));
        }
        if !metadata.is_file() {
            return Err(refusal(format!(
                "tracked source `{}` is not a regular file; it is not staged",
                path.display()
            )));
        }
        // A general remote task's cap bounds its whole working-tree closure, so
        // tracked bytes decide it here, whether or not any untracked file is
        // added (effigy#1244). The release artifact closure keeps its own check
        // in `stage`, after the closure is known.
        if closure == ClosureMode::WorkingTree {
            working_tree_cap(bytes_total + metadata.len())?;
        }
        let bytes = std::fs::read(&path).map_err(|error| {
            refusal(format!(
                "tracked source `{}` is unreadable: {error}",
                path.display()
            ))
        })?;
        let executable = mode == "100755";
        bytes_total += bytes.len() as u64;
        files.insert(
            relative,
            StagedFile {
                sha256: sha256_hex(&bytes),
                executable,
            },
        );
    }
    if closure == ClosureMode::WorkingTree {
        add_untracked_files(caller, &mut files, &mut bytes_total)?;
    }
    let head = effigy_core::git_exec::run_git_output(
        Some(caller),
        &["rev-parse", "HEAD"],
        |error| {
            refusal(format!(
                "cannot read the current commit of `{}`: {error}",
                caller.display()
            ))
        },
        |detail| {
            refusal(format!(
                "cannot read the current commit of `{}`: {detail}",
                caller.display()
            ))
        },
    )
    .ok()
    .and_then(|output| String::from_utf8(output.stdout).ok())
    .map(|raw| raw.trim().to_owned())
    .filter(|head| !head.is_empty());
    let digest = closure_digest(&files, &submodules, &symlinks);
    Ok(WorkspaceClosure {
        files,
        submodules,
        symlinks,
        head,
        digest,
        bytes: bytes_total,
    })
}

/// Whether a closure path is excluded by rule: Effigy's private state, local
/// secret files and Git's own directory, as `STAGE_EXCLUDED_PREFIXES` declares
/// them for the tracked closure.
fn excluded_path(relative: &str) -> bool {
    STAGE_EXCLUDED_PREFIXES
        .iter()
        .any(|prefix| relative == prefix.trim_end_matches('/') || relative.starts_with(prefix))
}

/// Whether an untracked path may never enter a remote tree.
///
/// The tracked closure applies `STAGE_EXCLUDED_PREFIXES` to the path as a whole.
/// An untracked file is placed by the working tree rather than by Git, so the
/// same safety and secret rules are applied per component: a `.effigy` or `.git`
/// directory anywhere on the path belongs to Effigy or Git, and a local secret
/// file is recognised by its own name wherever it sits.
fn untracked_path_excluded(relative: &str) -> bool {
    if excluded_path(relative)
        || relative
            .split('/')
            .any(|component| component == ".effigy" || component == ".git")
    {
        return true;
    }
    let name = relative
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    name == ".env" || name.starts_with(".env.") || name.ends_with(".env")
}

/// The declared staged-source cap bounds a general remote task's whole
/// working-tree closure: the tracked bytes and every untracked file it adds.
fn working_tree_cap(bytes: u64) -> Result<(), RunnerError> {
    if bytes > STAGED_SOURCE_CAP_BYTES {
        return Err(refusal(format!(
            "this checkout's working-tree source closure is {bytes} bytes, above the declared {STAGED_SOURCE_CAP_BYTES}-byte staged-source cap; nothing is sent"
        )));
    }
    Ok(())
}

/// The target text of a tracked symlink a general remote task ships as a Git link
/// (effigy#1261).
///
/// The link is read, never followed: its target text is the whole of what the
/// remote tree carries, and the host never reads what it names. So only the
/// spelling is checked. The target must be UTF-8, relative, free of NUL and
/// newline, and must lexically resolve from the link's own directory to a path
/// that stays inside the checkout and is not a private, Git or secret path. A
/// link that fails any rule is refused with its cause.
fn in_repo_link_target(
    relative: &str,
    path: &Path,
    tracked_links: &BTreeSet<String>,
) -> Result<String, RunnerError> {
    let refuse = |why: &str| {
        refusal(format!(
            "tracked symlink `{}` {why}; it is not staged",
            path.display()
        ))
    };
    let link =
        std::fs::read_link(path).map_err(|error| refuse(&format!("is unreadable: {error}")))?;
    let target = link
        .into_os_string()
        .into_string()
        .map_err(|_| refuse("has a target that is not UTF-8"))?;
    if target.is_empty() {
        return Err(refuse("has an empty target"));
    }
    if target.contains(['\0', '\n']) {
        return Err(refuse("has a target with a NUL or newline"));
    }
    if Path::new(&target).is_absolute() {
        return Err(refuse("points at an absolute path"));
    }
    // Resolve from the link's own directory. `..` may never climb above the root.
    // Once the walk has passed a tracked link, the remote kernel climbs through that
    // link's target rather than the lexical path, so no later `..` is trusted.
    let mut resolved: Vec<&str> = relative.split('/').collect();
    resolved.pop();
    let mut through_link = false;
    for component in target.split('/') {
        match component {
            "" | "." => {}
            ".." if through_link => {
                return Err(refuse("climbs back up through another tracked symlink"));
            }
            ".." => {
                if resolved.pop().is_none() {
                    return Err(refuse("points outside the checkout"));
                }
            }
            name => {
                resolved.push(name);
                if tracked_links.contains(&resolved.join("/")) {
                    through_link = true;
                }
            }
        }
    }
    if untracked_path_excluded(&resolved.join("/")) {
        return Err(refuse(
            "points into a path Effigy keeps home (private state, Git or a local secret file)",
        ));
    }
    Ok(target)
}

/// Extend the closure with this checkout's untracked, non-ignored files, so a
/// newly written source file reaches a general remote task the way it reaches
/// local execution (effigy#1244).
///
/// A symlink or other non-regular entry is skipped rather than followed: it
/// could carry an unaccounted path into the machine, and an unrelated one must
/// not stop the task. The declared staged-source cap still bounds the whole
/// closure, and is checked before any untracked file is read or hashed.
fn add_untracked_files(
    caller: &Path,
    files: &mut BTreeMap<String, StagedFile>,
    bytes_total: &mut u64,
) -> Result<(), RunnerError> {
    let output = effigy_core::git_exec::run_git_output(
        Some(caller),
        &["ls-files", "--others", "--exclude-standard", "-z"],
        |error| {
            refusal(format!(
                "cannot list the untracked source of `{}`: {error}",
                caller.display()
            ))
        },
        |detail| {
            refusal(format!(
                "cannot list the untracked source of `{}`: {detail}",
                caller.display()
            ))
        },
    )?;
    for record in output.stdout.split(|byte| *byte == 0) {
        // A path that is not UTF-8 cannot be carried by the closure's inventory
        // or a Git tree; it is skipped rather than failing the whole task.
        let Ok(relative) = std::str::from_utf8(record) else {
            continue;
        };
        // The listed path is opened exactly as Git named it. On Unix a file name
        // may contain a literal backslash, and rewriting it (or any other part
        // of it) would open a different path than Git listed: with `private/`
        // ignored, the literal untracked `private\data.txt` would read the
        // ignored `private/data.txt` and send its contents to the machine. A key
        // the tracked closure already names stays that closure's own entry.
        if relative.is_empty() || untracked_path_excluded(relative) || files.contains_key(relative)
        {
            continue;
        }
        let path = caller.join(relative);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            // A path the working tree no longer carries is not source.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(refusal(format!(
                    "untracked source `{}` is unreadable: {error}",
                    path.display()
                )))
            }
        };
        // `symlink_metadata` describes the entry itself, so a link is never
        // followed into whatever it names.
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        // Refuse from the file's own size, before it is read or hashed.
        working_tree_cap(*bytes_total + metadata.len())?;
        let bytes = std::fs::read(&path).map_err(|error| {
            refusal(format!(
                "untracked source `{}` is unreadable: {error}",
                path.display()
            ))
        })?;
        *bytes_total += bytes.len() as u64;
        files.insert(
            relative.to_owned(),
            StagedFile {
                sha256: sha256_hex(&bytes),
                executable: is_executable(&metadata),
            },
        );
    }
    Ok(())
}

/// The ordered `path sha256` inventory (and the submodule pins) as one digest.
fn closure_digest(
    files: &BTreeMap<String, StagedFile>,
    submodules: &BTreeMap<String, String>,
    symlinks: &BTreeMap<String, String>,
) -> String {
    let mut inventory = String::new();
    for (relative, file) in files {
        inventory.push_str(relative);
        inventory.push('\0');
        inventory.push_str(&file.sha256);
        inventory.push('\n');
    }
    for (relative, commit) in submodules {
        inventory.push_str("submodule\0");
        inventory.push_str(relative);
        inventory.push('\0');
        inventory.push_str(commit);
        inventory.push('\n');
    }
    // A closure without links adds nothing here, so its digest is unchanged.
    for (relative, target) in symlinks {
        inventory.push_str("symlink\0");
        inventory.push_str(relative);
        inventory.push('\0');
        inventory.push_str(target);
        inventory.push('\n');
    }
    sha256_hex(inventory.as_bytes())
}

fn sha256_hex(bytes: &[u8]) -> String {
    effigy_core::git_source::sha256_hex(bytes)
}

/// Publish one staged file without ever exposing a partial one: write beside it,
/// set its mode, then rename over the target.
fn write_file_atomically(target: &Path, bytes: &[u8], executable: bool) -> Result<(), RunnerError> {
    use std::io::Write;
    let parent = target.parent().ok_or_else(|| {
        refusal(format!(
            "staged source `{}` has no parent directory",
            target.display()
        ))
    })?;
    let temporary = parent.join(format!(
        ".{}.staging-{}",
        target
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "source".to_owned()),
        std::process::id()
    ));
    let mut file = std::fs::File::create(&temporary).map_err(|error| {
        refusal(format!(
            "cannot write staged source `{}`: {error}",
            temporary.display()
        ))
    })?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            refusal(format!(
                "cannot write staged source `{}`: {error}",
                temporary.display()
            ))
        })?;
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(mode)).map_err(
            |error| {
                refusal(format!(
                    "cannot set the mode of staged source `{}`: {error}",
                    temporary.display()
                ))
            },
        )?;
    }
    std::fs::rename(&temporary, target).map_err(|error| {
        refusal(format!(
            "cannot publish staged source `{}`: {error}",
            target.display()
        ))
    })?;
    Ok(())
}

/// Refuse to publish when the source stopped matching what the builder compiled.
///
/// The builder reads a closure this producer snapshotted. A caller edit, a
/// concurrent writer or a changed staged tree during a long build would make the
/// produced artifact describe source that is no longer the recorded one, so both
/// sides are re-proved before any byte is copied back: the caller's current
/// tracked closure must still hash to the recorded digest, and the staged tree
/// must still carry every recorded digest.
pub(in crate::runner) fn verify_source_unchanged(
    plan: &StagePlan,
    staged: &StagedSource,
) -> Result<(), RunnerError> {
    // Only a complete record describes written bytes; a pending one is
    // ownership evidence and must never authorize a publication.
    staged
        .manifest
        .clone()
        .require_complete()
        .map_err(refusal)?;
    let current = workspace_closure(&staged.manifest.caller, ClosureMode::TrackedOnly)?;
    if current.digest != staged.manifest.closure {
        return Err(refusal(format!(
            "the checkout `{}` changed while the builder compiled the recorded source (closure `{}` now, `{}` compiled); the produced artifact is not published, run again",
            staged.manifest.caller.display(),
            &current.digest[..12],
            &staged.manifest.closure[..12],
        )));
    }
    verify_staged(plan, &staged.manifest).map_err(|error| {
        refusal(format!(
            "the staged source changed while the builder compiled it ({error}); the produced artifact is not published, run again"
        ))
    })?;
    Ok(())
}

/// The three artifact roles a successful transfer produced, verified against
/// their own producer receipt before any byte reaches the caller's checkout.
#[derive(Debug, Clone)]
pub(in crate::runner) struct ProducedArtifact {
    /// Host bytes published, including the locally bound freshness sidecar.
    pub bytes: u64,
}

/// Publish one verified transferred artifact set into the caller's checkout, in
/// the order the existing freshness checks read it: bytes, then the version
/// sidecar, then the receipt that blesses them. Each file lands atomically, and
/// nothing is written when the receipt's digest or target does not match.
///
/// Destination custody: a symlink at the artifacts directory or at a role path
/// is an alias collision and refuses; a failed transfer never reaches here, so
/// the caller's prior valid artifact is preserved.
pub(in crate::runner) fn publish_produced_artifact(
    checkout: &Path,
    triple: &str,
    active_version: &str,
    install_identity: &str,
    binary: Vec<u8>,
    receipt_bytes: Vec<u8>,
    sidecar_bytes: Vec<u8>,
) -> Result<ProducedArtifact, RunnerError> {
    let checkout_artifacts = checkout.join(".effigy/linux-release/artifacts");
    refuse_alias(&checkout_artifacts, "artifact directory", true)?;
    let name = format!("effigy-{triple}");
    let receipt = String::from_utf8(receipt_bytes.clone()).map_err(|error| {
        refusal(format!(
            "the transferred producer receipt is not UTF-8: {error}"
        ))
    })?;
    let field = |key: &str| {
        receipt
            .lines()
            .find_map(|line| line.trim().strip_prefix(&format!("{key}=")))
            .map(str::trim)
    };
    if field("release_triple") != Some(triple) {
        return Err(refusal(format!(
            "the transferred producer receipt names target `{}`, not `{triple}`",
            field("release_triple").unwrap_or("none")
        )));
    }
    if binary.len() as u64 > ARTIFACT_BINARY_CAP_BYTES {
        return Err(refusal(format!(
            "the transferred binary is {} bytes, above its declared {ARTIFACT_BINARY_CAP_BYTES}-byte cap",
            binary.len()
        )));
    }
    if receipt_bytes.len() as u64 > ARTIFACT_RECEIPT_CAP_BYTES {
        return Err(refusal(format!(
            "the transferred receipt is {} bytes, above its declared {ARTIFACT_RECEIPT_CAP_BYTES}-byte cap",
            receipt_bytes.len()
        )));
    }
    let identity_bytes = format!("{install_identity}\n").into_bytes();
    if install_identity.trim().is_empty() || install_identity.contains(['\r', '\n']) {
        return Err(refusal(
            "the artifact host identity is unavailable".to_owned(),
        ));
    }
    // No extra host-write allowance: the producer version and the locally
    // authenticated freshness binding share the existing metadata cap.
    if sidecar_bytes.len() as u64 + identity_bytes.len() as u64 > ARTIFACT_SIDECAR_CAP_BYTES {
        return Err(refusal(format!(
            "the artifact version and host binding exceed the declared {ARTIFACT_SIDECAR_CAP_BYTES}-byte sidecar cap"
        )));
    }
    let digest = sha256_hex(&binary);
    if field("sha256") != Some(digest.as_str()) {
        return Err(refusal(
            "the transferred artifact does not carry the digest its producer receipt names"
                .to_owned(),
        ));
    }
    let sidecar = String::from_utf8(sidecar_bytes.clone()).map_err(|error| {
        refusal(format!(
            "the transferred active version is not UTF-8: {error}"
        ))
    })?;
    if sidecar.trim() != active_version {
        return Err(refusal(format!(
            "the transferred artifact names version `{}`, not this host's `{active_version}`",
            sidecar.trim()
        )));
    }
    if binary.is_empty() {
        return Err(refusal("the transferred binary is empty".to_owned()));
    }
    std::fs::create_dir_all(&checkout_artifacts).map_err(|error| {
        refusal(format!(
            "cannot create the artifact directory `{}`: {error}",
            checkout_artifacts.display()
        ))
    })?;
    refuse_alias(&checkout_artifacts, "artifact directory", true)?;
    let files = [
        (name.clone(), binary, true),
        (format!("{name}.active-version"), sidecar_bytes, false),
        (format!("{name}.install-identity"), identity_bytes, false),
        (format!("{name}.receipt"), receipt_bytes, false),
    ];
    for (file_name, _, _) in &files {
        refuse_alias(&checkout_artifacts.join(file_name), "artifact file", false)?;
    }
    let mut copied = 0u64;
    for (file_name, contents, executable) in files {
        copied += contents.len() as u64;
        write_file_atomically(&checkout_artifacts.join(file_name), &contents, executable)?;
    }
    Ok(ProducedArtifact { bytes: copied })
}

fn refuse_alias(path: &Path, label: &str, directory: bool) -> Result<(), RunnerError> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(refusal(format!(
                "cannot inspect the {label} `{}`: {error}",
                path.display()
            )))
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(refusal(format!(
            "the {label} `{}` is a symlink; alias collision refused and original artifact retained",
            path.display()
        )));
    }
    if directory && !metadata.is_dir() {
        return Err(refusal(format!(
            "the {label} `{}` is not a directory; unowned collision refused",
            path.display()
        )));
    }
    if !directory && !metadata.is_file() {
        return Err(refusal(format!(
            "the {label} `{}` is not a regular file; unowned collision refused",
            path.display()
        )));
    }
    Ok(())
}

/// Remove a leftover staged export directory from a prior writable builder, and
/// only that. The current compiler cannot write it: `/workspace` is read-only.
pub(in crate::runner) fn release_leftover_staged_export(
    plan: &StagePlan,
) -> Result<bool, RunnerError> {
    let export = plan.source.join(ARTIFACT_EXPORT_DIR);
    // `artifacts`, its `linux-release` parent and the private `.effigy` root the
    // container wrote, innermost first. Nothing above them is touched, and the
    // staged closure never carries any of them.
    let (Some(service), Some(private)) = (export.parent(), export.parent().and_then(Path::parent))
    else {
        return Ok(false);
    };
    for path in [&export, service, private] {
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(error) => {
                return Err(refusal(format!(
                    "cannot inspect the staged export `{}`: {error}",
                    path.display()
                )))
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(refusal(format!(
                "the staged export `{}` is not a directory of its own; it is not removed",
                path.display()
            )));
        }
    }
    for path in [&export, service, private] {
        std::fs::remove_dir_all(path).map_err(|error| {
            refusal(format!(
                "cannot release the staged export `{}`: {error}",
                path.display()
            ))
        })?;
    }
    Ok(true)
}

#[cfg(test)]
mod publication_tests {
    use super::*;

    fn publish(root: &Path, sidecar: Vec<u8>) -> Result<ProducedArtifact, RunnerError> {
        let binary = b"fixture artifact bytes".to_vec();
        let receipt = format!(
            "release_triple=x86_64-unknown-linux-gnu\nsha256={}\n",
            sha256_hex(&binary)
        )
        .into_bytes();
        publish_produced_artifact(
            root,
            "x86_64-unknown-linux-gnu",
            "0.14.1",
            "local:v0.14.1:123:456",
            binary,
            receipt,
            sidecar,
        )
    }

    #[test]
    fn produced_artifact_metadata_shares_one_cap_before_replacing_any_bytes() {
        let fixture = effigy_test_support::Fixture::new("artifact-metadata-cap").unwrap();
        let root = fixture.path();
        let artifacts = root.join(".effigy/linux-release/artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        let binary = artifacts.join("effigy-x86_64-unknown-linux-gnu");
        std::fs::write(&binary, b"prior artifact").unwrap();
        let mut at_cap = vec![b' '; ARTIFACT_SIDECAR_CAP_BYTES as usize];
        at_cap[..6].copy_from_slice(b"0.14.1");
        assert!(publish(root, at_cap)
            .unwrap_err()
            .to_string()
            .contains("sidecar cap"));
        assert_eq!(std::fs::read(&binary).unwrap(), b"prior artifact");
        let result = publish(root, b"0.14.1\n".to_vec()).unwrap();
        let names = [
            "effigy-x86_64-unknown-linux-gnu",
            "effigy-x86_64-unknown-linux-gnu.active-version",
            "effigy-x86_64-unknown-linux-gnu.install-identity",
            "effigy-x86_64-unknown-linux-gnu.receipt",
        ];
        assert_eq!(
            result.bytes,
            names
                .iter()
                .map(|name| std::fs::metadata(artifacts.join(name)).unwrap().len())
                .sum::<u64>()
        );
    }

    #[cfg(unix)]
    #[test]
    fn produced_artifact_identity_alias_refuses_before_replacing_prior_artifact() {
        let fixture = effigy_test_support::Fixture::new("artifact-identity-alias").unwrap();
        let root = fixture.path();
        let artifacts = root.join(".effigy/linux-release/artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        let binary = artifacts.join("effigy-x86_64-unknown-linux-gnu");
        std::fs::write(&binary, b"prior artifact").unwrap();
        let sentinel = root.join("sentinel");
        std::fs::write(&sentinel, b"untouched").unwrap();
        std::os::unix::fs::symlink(
            &sentinel,
            artifacts.join("effigy-x86_64-unknown-linux-gnu.install-identity"),
        )
        .unwrap();
        assert!(publish(root, b"0.14.1\n".to_vec()).is_err());
        assert_eq!(std::fs::read(&binary).unwrap(), b"prior artifact");
        assert_eq!(std::fs::read(&sentinel).unwrap(), b"untouched");
    }
}

#[cfg(test)]
mod working_tree_tests {
    use std::path::Path;
    use std::process::Command;

    use super::*;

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

    /// A checkout with an origin, a tracked source tree and one ignored directory.
    fn checkout() -> tempfile::TempDir {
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
        std::fs::create_dir_all(repo.path().join("src")).unwrap();
        std::fs::write(repo.path().join("src/lib.rs"), "mod old;\n").unwrap();
        std::fs::write(repo.path().join("kept.txt"), "one\n").unwrap();
        std::fs::write(repo.path().join(".gitignore"), "target/\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        repo
    }

    fn staging_policy(
        repo_root: &Path,
    ) -> effigy_containers::policy::model::EffectiveContainerPolicy {
        use effigy_containers::policy::model::{
            EffectiveComposeSource, EffectiveContainerPolicy, EffectiveFsEventsConfig,
        };
        use effigy_manifest::{
            ManifestContainerDriver, ManifestContainerOnTaskExit, ManifestContainerSecretDelivery,
            ManifestContainerShutdownMode, ManifestContainerStartup,
        };

        EffectiveContainerPolicy {
            render: None,
            repo_root: repo_root.to_path_buf(),
            name: "tracked-backslash".to_owned(),
            driver: ManifestContainerDriver::Colima,
            startup: ManifestContainerStartup::Detached,
            profile: "test-profile".to_owned(),
            compose_source: EffectiveComposeSource::Direct,
            compose_files: Vec::new(),
            managed_volumes: Vec::new(),
            borrowed_volumes: Vec::new(),
            data_peers: Vec::new(),
            data_from: None,
            shared_services: Vec::new(),
            project_name: "tracked-backslash-test".to_owned(),
            primary_service: "app".to_owned(),
            dns_domain: None,
            dns_base_domain: None,
            runtime_host_key: None,
            dns_tls: false,
            dns_port: None,
            dns_routes: Vec::new(),
            service_aliases: Vec::new(),
            declared_ports: Vec::new(),
            ports_declared_explicitly: false,
            declared_mounts: Vec::new(),
            declared_media_mounts: Vec::new(),
            workspace_source: effigy_containers::artifact_source::WorkspaceSource::Checkout,
            pull_production_hook: None,
            health_check: None,
            health_timeout_secs: 60,
            secret_delivery: ManifestContainerSecretDelivery::ComposeEnv,
            secret_runtime_dir: None,
            source_secret_runtime_for_deferrals: false,
            workspace_user: None,
            workspace_home: None,
            on_task_exit: ManifestContainerOnTaskExit::Stop,
            shutdown: ManifestContainerShutdownMode::Graceful,
            detach_timeout_secs: 10,
            host_processes: Vec::new(),
            fs_events: EffectiveFsEventsConfig::default(),
        }
    }

    fn stage_plan(mount_root: &Path, project: &str) -> StagePlan {
        let stage_root = mount_root.join("effigy-builder-source").join(project);
        StagePlan {
            mount_root: mount_root.to_path_buf(),
            source: stage_root.join("source"),
            manifest: stage_root.join("stage.json"),
            stage_root,
        }
    }

    fn names(source: &AuthorizedSource) -> Vec<String> {
        source.files.iter().map(|(path, _)| path.clone()).collect()
    }

    fn executable(source: &AuthorizedSource, path: &str) -> bool {
        source
            .files
            .iter()
            .find(|(name, _)| name == path)
            .map(|(_, executable)| *executable)
            .unwrap_or_else(|| panic!("`{path}` is not in the closure"))
    }

    #[test]
    fn working_tree_source_carries_untracked_files_and_keeps_secrets_ignored_paths_and_links_home()
    {
        let repo = checkout();
        // A tracked file that now declares a module, and the untracked module it
        // declares: local execution compiles both, so the remote closure must too.
        std::fs::write(repo.path().join("src/lib.rs"), "mod old;\nmod new_mod;\n").unwrap();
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
        // Everything below must never leave the host: an ignored path, Effigy's
        // own state, local secret files at any depth, and a link.
        std::fs::create_dir_all(repo.path().join("target")).unwrap();
        std::fs::write(repo.path().join("target/ignored.rs"), "ignored\n").unwrap();
        std::fs::create_dir_all(repo.path().join(".effigy")).unwrap();
        std::fs::write(repo.path().join(".effigy/state.json"), "{}\n").unwrap();
        std::fs::write(repo.path().join(".env"), "TOKEN=root\n").unwrap();
        std::fs::write(repo.path().join(".env.local"), "TOKEN=local\n").unwrap();
        std::fs::create_dir_all(repo.path().join("sub")).unwrap();
        std::fs::write(repo.path().join("sub/secret.env"), "TOKEN=nested\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(repo.path().join("kept.txt"), repo.path().join("link.txt"))
            .unwrap();

        let source = working_tree_source(repo.path()).unwrap();

        assert_eq!(
            names(&source),
            vec![
                ".gitignore".to_owned(),
                "kept.txt".to_owned(),
                "scripts/run.sh".to_owned(),
                "src/lib.rs".to_owned(),
                "src/new_mod.rs".to_owned(),
            ],
            "the working-tree closure is the tracked tree plus untracked source, and nothing else"
        );
        #[cfg(unix)]
        assert!(
            executable(&source, "scripts/run.sh"),
            "an untracked executable keeps its executable bit"
        );
        assert!(!executable(&source, "src/new_mod.rs"));
        assert!(
            source.submodules.is_empty(),
            "no submodule is recorded in this checkout"
        );

        // The tracked-only closure is unchanged: it never carries untracked files.
        let tracked = authorized_source(repo.path()).unwrap();
        assert_eq!(
            names(&tracked),
            vec![
                ".gitignore".to_owned(),
                "kept.txt".to_owned(),
                "src/lib.rs".to_owned(),
            ]
        );
    }

    /// Commit everything the test wrote, so each link is tracked.
    #[cfg(unix)]
    fn commit_all(repo: &Path) {
        git(repo, &["add", "."]);
        git(repo, &["commit", "--quiet", "-m", "fixture"]);
    }

    /// Track one symlink at `relative` that points at `target`.
    #[cfg(unix)]
    fn tracked_link(repo: &Path, relative: &str, target: &str) {
        let link = repo.join(relative);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, &link).unwrap();
        commit_all(repo);
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_ships_a_tracked_in_repo_symlink_as_a_link_and_release_still_refuses_it()
    {
        let repo = checkout();
        std::fs::create_dir_all(repo.path().join(".agents/skills/impeccable")).unwrap();
        std::fs::write(
            repo.path().join(".agents/skills/impeccable/SKILL.md"),
            "skill\n",
        )
        .unwrap();
        tracked_link(
            repo.path(),
            ".claude/skills/impeccable",
            "../../.agents/skills/impeccable",
        );

        let source = working_tree_source(repo.path()).unwrap();

        assert_eq!(
            source.symlinks,
            vec![(
                ".claude/skills/impeccable".to_owned(),
                "../../.agents/skills/impeccable".to_owned()
            )],
            "the link carries its raw target text"
        );
        assert!(
            !names(&source).contains(&".claude/skills/impeccable".to_owned()),
            "a link is never staged as a file"
        );
        assert!(names(&source).contains(&".agents/skills/impeccable/SKILL.md".to_owned()));

        let release = authorized_source(repo.path()).unwrap_err().to_string();
        assert!(release.contains("is a symlink"), "{release}");
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_refuses_a_tracked_link_that_escapes_or_reaches_a_secret_path() {
        let cases = [
            ("link", "/etc/passwd", "points at an absolute path"),
            ("link", "../outside", "points outside the checkout"),
            (
                "sub/link",
                "../../../etc/passwd",
                "points outside the checkout",
            ),
            (
                "sub/link",
                "../.env",
                "private state, Git or a local secret file",
            ),
            (
                "sub/link",
                "../.effigy/state.json",
                "private state, Git or a local secret file",
            ),
            (
                "sub/link",
                "../.git/config",
                "private state, Git or a local secret file",
            ),
            (
                "sub/link",
                "../sub/secret.env",
                "private state, Git or a local secret file",
            ),
        ];
        for (link, target, cause) in cases {
            let repo = checkout();
            tracked_link(repo.path(), link, target);
            let error = working_tree_source(repo.path()).unwrap_err().to_string();
            assert!(
                error.contains("symlink") && error.contains(cause),
                "`{link}` -> `{target}`: {error}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_refuses_a_link_that_climbs_back_up_through_another_tracked_link() {
        // `d` is a tracked, in-repo link to the root, so `d/../outside` names a path
        // outside the checkout to the remote kernel, though it looks in-repo lexically.
        let repo = checkout();
        tracked_link(repo.path(), "d", ".");
        tracked_link(repo.path(), "escape", "d/../outside");
        let error = working_tree_source(repo.path()).unwrap_err().to_string();
        assert!(
            error.contains("symlink")
                && error.contains("climbs back up through another tracked symlink"),
            "{error}"
        );

        // A forward walk through a tracked link is still in-repo and ships.
        let repo = checkout();
        std::fs::create_dir_all(repo.path().join("sub")).unwrap();
        std::fs::write(repo.path().join("sub/inner.txt"), "in\n").unwrap();
        tracked_link(repo.path(), "d", "sub");
        tracked_link(repo.path(), "reach", "d/inner.txt");
        let source = working_tree_source(repo.path()).unwrap();
        assert!(source.symlinks.iter().any(|(path, _)| path == "reach"));
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_refuses_a_link_that_git_and_the_working_tree_disagree_on() {
        // Git records a link, but the working tree now holds a regular file.
        let repo = checkout();
        tracked_link(repo.path(), "ln", "src/lib.rs");
        std::fs::remove_file(repo.path().join("ln")).unwrap();
        std::fs::write(repo.path().join("ln"), "plain\n").unwrap();
        let error = working_tree_source(repo.path()).unwrap_err().to_string();
        assert!(error.contains("no longer a symlink"), "{error}");

        // Git records a regular file, but the working tree now holds a link.
        let repo = checkout();
        std::fs::remove_file(repo.path().join("kept.txt")).unwrap();
        std::os::unix::fs::symlink("src/lib.rs", repo.path().join("kept.txt")).unwrap();
        let error = working_tree_source(repo.path()).unwrap_err().to_string();
        assert!(error.contains("Git records a regular file"), "{error}");
    }

    #[test]
    fn working_tree_source_refuses_an_untracked_file_above_the_staged_source_cap() {
        let repo = checkout();
        let huge = repo.path().join("huge.bin");
        // Sparse, and never read: the cap is checked from the file's own size
        // before any untracked file is read or hashed.
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(STAGED_SOURCE_CAP_BYTES + 1).unwrap();
        drop(file);

        let error = working_tree_source(repo.path()).unwrap_err();

        assert!(error.to_string().contains("staged-source cap"), "{error}");
    }

    #[test]
    fn working_tree_source_refuses_a_tracked_closure_above_the_staged_source_cap() {
        let repo = checkout();
        // The tracked file is the only source: the cap must still decide it, with
        // no untracked file in the checkout at all. Sparse and never read, so the
        // refusal comes from the size before any byte is hashed.
        let huge = repo.path().join("kept.txt");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(STAGED_SOURCE_CAP_BYTES + 1).unwrap();
        drop(file);

        let error = working_tree_source(repo.path()).unwrap_err();

        assert!(error.to_string().contains("staged-source cap"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_opens_the_path_git_listed_not_a_backslash_rewrite() {
        let repo = checkout();
        git(repo.path(), &["rm", "--quiet", "kept.txt"]);
        // `private/` is ignored; the untracked entry is a different file whose
        // name contains a literal backslash. Rewriting the listed path to
        // `private/data.txt` would read the ignored file and send it.
        std::fs::write(repo.path().join(".gitignore"), "private/\n").unwrap();
        git(repo.path(), &["add", ".gitignore"]);
        git(repo.path(), &["commit", "--quiet", "-m", "ignore private"]);
        std::fs::create_dir_all(repo.path().join("private")).unwrap();
        std::fs::write(repo.path().join("private/data.txt"), "TOKEN=never-sent\n").unwrap();
        std::fs::write(repo.path().join("private\\data.txt"), "benign\n").unwrap();

        let source = working_tree_source(repo.path()).unwrap();

        assert_eq!(
            names(&source),
            vec![
                ".gitignore".to_owned(),
                "private\\data.txt".to_owned(),
                "src/lib.rs".to_owned(),
            ],
            "the ignored file is never a closure entry, and the literal name Git listed is"
        );
        assert!(
            !executable(&source, "private\\data.txt"),
            "the untracked file keeps its own mode"
        );
    }

    #[cfg(unix)]
    #[test]
    fn tracked_source_stages_literal_backslash_path_without_reading_ignored_slash_path() {
        let repo = checkout();
        std::fs::write(repo.path().join(".gitignore"), "private/\n").unwrap();
        git(repo.path(), &["add", ".gitignore"]);
        git(repo.path(), &["commit", "--quiet", "-m", "ignore private"]);
        std::fs::create_dir_all(repo.path().join("private")).unwrap();
        std::fs::write(
            repo.path().join("private/data.txt"),
            b"ignored secret bytes\n",
        )
        .unwrap();
        let tracked_bytes = b"tracked source bytes\n";
        std::fs::write(repo.path().join("private\\data.txt"), tracked_bytes).unwrap();
        git(repo.path(), &["add", "--all"]);
        git(
            repo.path(),
            &["commit", "--quiet", "-m", "track literal backslash path"],
        );

        let mount_root = tempfile::tempdir().unwrap();
        let mount_root_path = mount_root.path().canonicalize().unwrap();
        let policy = staging_policy(repo.path());
        let plan = stage_plan(&mount_root_path, &policy.project_name);

        stage(repo.path(), &policy, &plan).unwrap();

        assert_eq!(
            std::fs::read(plan.source.join("private\\data.txt")).unwrap(),
            tracked_bytes,
            "the staged file carries the exact bytes of the tracked Git path"
        );
        assert!(
            !plan.source.join("private/data.txt").exists(),
            "the ignored file at the slash path is not staged"
        );
    }

    #[test]
    fn untracked_path_exclusion_covers_secret_names_at_any_depth() {
        for excluded in [
            ".env",
            ".env.local",
            "sub/.env.production",
            "secret.env",
            "sub/secret.env",
            ".effigy/state.json",
            "sub/.effigy/state.json",
            ".git/config",
        ] {
            assert!(
                untracked_path_excluded(excluded),
                "`{excluded}` is excluded"
            );
        }
        for included in [
            "src/new_mod.rs",
            "environment.rs",
            "scripts/run.sh",
            "src/env.rs",
        ] {
            assert!(!untracked_path_excluded(included), "`{included}` is source");
        }
    }
}
