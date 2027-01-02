use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::cargo_lock_record::{head_blob, CargoLockBaseline, CargoLockBaselineStore};
use crate::cargo_plan::render_repo_state;
use crate::cargo_unlink::validate_owned_lockfile_drift;
use crate::state::write_atomic;
use crate::{
    inventory_cargo_consumer_roots, inventory_cargo_consumers, inventory_cargo_library,
    plan_cargo_link, CargoDependencyPlan, CargoLibraryInventory, CargoLinkOperationReport,
    CargoLinkOutcome, CargoLinkRollback, CargoPackageInventory, CommittedSourceKind,
    DependencyVerification, DepsError, GitCargoPlanObserver, PlannedChange, PlannedChangeAction,
    ProcessRequest, ReadOnlyProcess, RepoLinkState, RepoLinkStateStore, VerificationEvidence,
    VerificationStatus,
};

pub fn execute_cargo_link(
    repo_root: impl AsRef<Path>,
    library_path: impl AsRef<Path>,
    dry_run: bool,
    process: &impl ReadOnlyProcess,
) -> Result<CargoLinkOperationReport, DepsError> {
    let library = inventory_cargo_library(library_path, process)?;
    let workspaces = inventory_cargo_consumers(&repo_root, &library, process)?;
    let observer = GitCargoPlanObserver::new(process);
    let plan = plan_cargo_link(repo_root, &library, &workspaces, dry_run, &observer)?;
    apply_cargo_link_plan(plan, process)
}

pub fn apply_cargo_link_plan(
    mut plan: CargoDependencyPlan,
    process: &impl ReadOnlyProcess,
) -> Result<CargoLinkOperationReport, DepsError> {
    if plan.operation.dry_run {
        return Ok(CargoLinkOperationReport {
            plan,
            outcome: CargoLinkOutcome::DryRun,
            applied_files: Vec::new(),
            verification: not_run_verification(),
            rollback: CargoLinkRollback::not_required(),
            errors: Vec::new(),
        });
    }
    if plan.desired.is_none() {
        return Err(DepsError::invalid(
            &plan.operation.key.consumer_repo,
            "Cargo link apply requires desired link state",
        ));
    }

    validate_all_preconditions(&plan.operation.changes)?;
    if !plan.lockfile_guard_packages.is_empty() && !plan.affected_lockfiles.is_empty() {
        validate_owned_lockfile_drift(&plan, process)?;
    }
    let lockfiles = capture_lockfile_baselines(&plan)?;
    let ledger_path = RepoLinkStateStore::for_checkout(&plan.operation.key.consumer_repo)
        .path()
        .to_path_buf();
    let mut ledger_changes = Vec::new();
    let mut other_changes = Vec::new();
    for change in plan.operation.changes.iter().cloned() {
        if change.target == ledger_path {
            ledger_changes.push(change);
        } else {
            other_changes.push(change);
        }
    }
    if ledger_changes.len() > 1 {
        return Err(DepsError::invalid(
            &ledger_path,
            "Cargo link plan contains duplicate desired-state changes",
        ));
    }

    // The ledger record is the first write so an interrupted link is always
    // reversible with `unlink`. The lockfile baseline follows it, then the
    // patch and ignore-file changes.
    let mut transaction = Vec::new();
    if let Some(ledger_change) = ledger_changes.into_iter().next() {
        transaction.push(ledger_change);
    }
    if let Some(baseline_record) = lockfile_baseline_change(&plan, process)? {
        transaction.push(baseline_record);
    }
    transaction.extend(other_changes);

    let mut applied = Vec::new();
    for change in &transaction {
        if let Err(error) = apply_exact_change(change) {
            let rollback = rollback_link_changes(&plan, &applied, &lockfiles);
            return Ok(CargoLinkOperationReport {
                plan,
                outcome: CargoLinkOutcome::ApplyFailed,
                applied_files: applied
                    .iter()
                    .map(|change: &PlannedChange| change.target.clone())
                    .collect(),
                verification: not_run_verification(),
                rollback,
                errors: vec![error.to_string()],
            });
        }
        applied.push(change.clone());
    }

    if let Err(error) = refresh_linked_lock_entries(&plan, process) {
        let rollback = rollback_link_changes(&plan, &applied, &lockfiles);
        return Ok(CargoLinkOperationReport {
            plan,
            outcome: CargoLinkOutcome::VerificationFailed,
            applied_files: applied.iter().map(|change| change.target.clone()).collect(),
            verification: not_run_verification(),
            rollback,
            errors: vec![format!(
                "failed to refresh the locked linked packages before verification: {error}"
            )],
        });
    }

    let verification = verify_cargo_link(&plan, process);
    if verification.status != VerificationStatus::Passed {
        let errors = verification
            .evidence
            .iter()
            .filter_map(|evidence| evidence.message.clone())
            .collect();
        let rollback = rollback_link_changes(&plan, &applied, &lockfiles);
        return Ok(CargoLinkOperationReport {
            plan,
            outcome: CargoLinkOutcome::VerificationFailed,
            applied_files: applied.iter().map(|change| change.target.clone()).collect(),
            verification,
            rollback,
            errors,
        });
    }

    if let Err(error) = complete_pending_ledger(&mut plan, &mut applied) {
        let rollback = rollback_link_changes(&plan, &applied, &lockfiles);
        return Ok(CargoLinkOperationReport {
            plan,
            outcome: CargoLinkOutcome::ApplyFailed,
            applied_files: applied
                .iter()
                .map(|change: &PlannedChange| change.target.clone())
                .collect(),
            verification,
            rollback,
            errors: vec![error.to_string()],
        });
    }

    Ok(CargoLinkOperationReport {
        plan,
        outcome: CargoLinkOutcome::Applied,
        applied_files: applied.iter().map(|change| change.target.clone()).collect(),
        verification,
        rollback: CargoLinkRollback::not_required(),
        errors: Vec::new(),
    })
}

/// Mark the pending ledger record verified once the patch and resolution
/// checks have passed. The record was written before the patch so a killed
/// link is reversible; clearing the marker keeps a successful link's ledger
/// identical to records made by older versions.
fn complete_pending_ledger(
    plan: &mut CargoDependencyPlan,
    applied: &mut Vec<PlannedChange>,
) -> Result<(), DepsError> {
    let Some(key) = plan.desired.as_ref().map(|desired| desired.key.clone()) else {
        return Ok(());
    };
    let store = RepoLinkStateStore::for_checkout(&key.consumer_repo);
    let before = read_optional_string(store.path())?;
    let Some(before_raw) = before.as_deref() else {
        return Ok(());
    };
    let mut state: RepoLinkState = serde_json::from_str(before_raw)
        .map_err(|error| DepsError::json("parse", store.path(), error))?;
    let Some(link) = state.links.iter_mut().find(|link| link.key == key) else {
        return Ok(());
    };
    if !link.cargo_pending_verification {
        return Ok(());
    }
    link.cargo_pending_verification = false;
    state.normalize();
    let after = render_repo_state(&state, store.path())?;
    if before.as_deref() == Some(after.as_str()) {
        return Ok(());
    }
    let change = PlannedChange {
        target: store.path().to_path_buf(),
        action: PlannedChangeAction::Update,
        description: "mark the desired Cargo dependency link verified".to_owned(),
        before,
        after: Some(after.clone()),
    };
    apply_exact_change(&change)?;
    if let Some(existing) = applied
        .iter_mut()
        .rev()
        .find(|change| change.target == store.path())
    {
        existing.after = Some(after.clone());
    } else {
        applied.push(change);
    }
    if let Some(planned) = plan
        .operation
        .changes
        .iter_mut()
        .find(|change| change.target == store.path())
    {
        planned.after = Some(after);
    }
    Ok(())
}

/// Record the committed blob of every tracked lockfile this link resolves.
///
/// Cargo writes local path resolution into those lockfiles while the link is
/// active, and a plain Cargo invocation can rewrite them again afterwards. The
/// record is what lets a later unlink put the exact committed bytes back
/// instead of trusting a fresh resolution.
fn lockfile_baseline_change(
    plan: &CargoDependencyPlan,
    process: &impl ReadOnlyProcess,
) -> Result<Option<PlannedChange>, DepsError> {
    if plan.affected_lockfiles.is_empty() {
        return Ok(None);
    }
    let repo_root = &plan.operation.key.consumer_repo;
    let store = CargoLockBaselineStore::for_checkout(repo_root);
    let mut record = store.read()?;
    record
        .entries
        .retain(|entry| !plan.affected_lockfiles.contains(&entry.lockfile));
    for lockfile in &plan.affected_lockfiles {
        if let Some(blob) = head_blob(repo_root, lockfile, process)? {
            record.entries.push(CargoLockBaseline {
                lockfile: lockfile.clone(),
                blob,
            });
        }
    }
    let before = read_optional_string(store.path())?;
    let after = Some(store.render(&record)?);
    if before == after {
        return Ok(None);
    }
    let action = match &before {
        Some(_) => PlannedChangeAction::Update,
        None => PlannedChangeAction::Create,
    };
    Ok(Some(PlannedChange {
        target: store.path().to_path_buf(),
        action,
        description: "record the clean pre-link Cargo lockfile baselines".to_owned(),
        before,
        after,
    }))
}

/// A lockfile as it stood before Effigy touched the workspace.
struct LockfileBaseline {
    path: PathBuf,
    contents: Option<String>,
}

/// Every lockfile the link can move: one per persisted consumer workspace root,
/// plus the tracked lockfiles the plan already guards.
fn linked_lockfiles(plan: &CargoDependencyPlan) -> Vec<PathBuf> {
    let mut paths = plan
        .desired
        .as_ref()
        .map(|desired| {
            desired
                .consumer_roots
                .iter()
                .map(|root| root.canonical_path.join("Cargo.lock"))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    paths.extend(plan.affected_lockfiles.iter().cloned());
    paths.sort();
    paths.dedup();
    paths
}

fn capture_lockfile_baselines(
    plan: &CargoDependencyPlan,
) -> Result<Vec<LockfileBaseline>, DepsError> {
    linked_lockfiles(plan)
        .into_iter()
        .map(|path| {
            let contents = read_optional_string(&path)?;
            Ok(LockfileBaseline { path, contents })
        })
        .collect()
}

/// Unlock the packages the plan found in a version transition, so Cargo can
/// apply their patch entries.
///
/// A `[patch]` entry carrying a different version from the one `Cargo.lock`
/// pins is not applied: Cargo keeps the locked package and records the entry
/// under `[[patch.unused]]`, so metadata verification never sees the local
/// path. Only unlocking the package lets the resolver reconsider it. The plan
/// names exactly the transitioned packages, so the update touches nothing the
/// link does not own and a same-version link refreshes nothing at all.
fn refresh_linked_lock_entries(
    plan: &CargoDependencyPlan,
    process: &impl ReadOnlyProcess,
) -> Result<(), DepsError> {
    let mut by_root: BTreeMap<&Path, BTreeSet<&str>> = BTreeMap::new();
    for transition in &plan.version_transitions {
        by_root
            .entry(transition.consumer_root.as_path())
            .or_default()
            .insert(transition.package.as_str());
    }
    for (consumer_root, packages) in by_root {
        let mut args = vec![
            "update".to_owned(),
            "--manifest-path".to_owned(),
            consumer_root.join("Cargo.toml").display().to_string(),
        ];
        for package in packages {
            args.push("--package".to_owned());
            args.push(package.to_owned());
        }
        process.run(&ProcessRequest {
            program: "cargo".to_owned(),
            args,
            cwd: plan.operation.key.consumer_repo.clone(),
        })?;
    }
    Ok(())
}

/// Linked packages Cargo parked under `[[patch.unused]]` instead of applying.
///
/// Cargo reports an unapplied patch as a build warning and a lockfile entry,
/// not an error, so without this the closure silently keeps resolving from Git
/// and the only symptom is a path that failed to appear.
fn unused_patch_packages(
    plan: &CargoDependencyPlan,
    consumer_root: &Path,
) -> Result<BTreeSet<String>, DepsError> {
    let linked = plan
        .expected_resolutions
        .iter()
        .filter(|expected| expected.consumer_root == consumer_root)
        .map(|expected| expected.package.as_str())
        .collect::<BTreeSet<_>>();
    let path = consumer_root.join("Cargo.lock");
    let Some(raw) = read_optional_string(&path)? else {
        return Ok(BTreeSet::new());
    };
    let value: toml::Value = toml::from_str(&raw).map_err(|error| {
        DepsError::invalid(&path, format!("failed to parse Cargo.lock: {error}"))
    })?;
    Ok(value
        .get("patch")
        .and_then(|patch| patch.get("unused"))
        .and_then(toml::Value::as_array)
        .map(|unused| {
            unused
                .iter()
                .filter_map(|package| package.get("name").and_then(toml::Value::as_str))
                .filter(|name| linked.contains(name))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default())
}

fn verify_cargo_link(
    plan: &CargoDependencyPlan,
    process: &impl ReadOnlyProcess,
) -> DependencyVerification {
    let library = planned_library(plan);
    let consumer_roots = plan
        .desired
        .as_ref()
        .expect("validated desired Cargo link")
        .consumer_roots
        .iter()
        .map(|root| root.canonical_path.clone())
        .collect::<Vec<_>>();
    let workspaces = match inventory_cargo_consumer_roots(
        &plan.operation.key.consumer_repo,
        &consumer_roots,
        &library,
        false,
        process,
    ) {
        Ok(workspaces) => workspaces,
        Err(error) => {
            return DependencyVerification {
                status: VerificationStatus::Failed,
                evidence: plan
                    .expected_resolutions
                    .iter()
                    .map(|expected| VerificationEvidence {
                        package: expected.package.clone(),
                        consumer_root: Some(expected.consumer_root.clone()),
                        committed_sources: vec![expected.committed_source.clone()],
                        expected_source: expected.local_path.display().to_string(),
                        observed_source: None,
                        methods: vec!["cargo-metadata".to_owned()],
                        message: Some(format!("Cargo metadata verification failed: {error}")),
                    })
                    .collect(),
            };
        }
    };

    let mut unused_patches: BTreeMap<&Path, BTreeSet<String>> = BTreeMap::new();
    for expected in &plan.expected_resolutions {
        unused_patches
            .entry(expected.consumer_root.as_path())
            .or_insert_with(|| {
                unused_patch_packages(plan, &expected.consumer_root).unwrap_or_default()
            });
    }

    let mut evidence = Vec::new();
    for expected in &plan.expected_resolutions {
        let Some(workspace) = workspaces
            .iter()
            .find(|workspace| workspace.root == expected.consumer_root)
        else {
            evidence.push(VerificationEvidence {
                package: expected.package.clone(),
                consumer_root: Some(expected.consumer_root.clone()),
                committed_sources: vec![expected.committed_source.clone()],
                expected_source: expected.local_path.display().to_string(),
                observed_source: None,
                methods: vec!["cargo-metadata".to_owned()],
                message: Some("Cargo metadata omitted the expected consumer workspace".to_owned()),
            });
            continue;
        };

        let candidates = workspace
            .resolved_packages
            .iter()
            .filter(|candidate| candidate.name == expected.package)
            .collect::<Vec<_>>();
        let local = candidates.iter().copied().find(|candidate| {
            candidate
                .manifest_path
                .parent()
                .is_some_and(|path| canonical_or_original(path) == expected.local_path)
        });
        let observed = observed_sources(&candidates);
        let Some(local) = local else {
            let unused = unused_patches
                .get(expected.consumer_root.as_path())
                .is_some_and(|unused| unused.contains(&expected.package));
            evidence.push(VerificationEvidence {
                package: expected.package.clone(),
                consumer_root: Some(expected.consumer_root.clone()),
                committed_sources: vec![expected.committed_source.clone()],
                expected_source: expected.local_path.display().to_string(),
                observed_source: observed,
                methods: if unused {
                    vec!["cargo-metadata".to_owned(), "cargo-lock-patch".to_owned()]
                } else {
                    vec!["cargo-metadata".to_owned()]
                },
                message: Some(if unused {
                    format!(
                        "Cargo left the `{}` patch unapplied as `[[patch.unused]]` and kept the committed source",
                        expected.package
                    )
                } else {
                    "Cargo metadata did not resolve the planned canonical local path".to_owned()
                }),
            });
            continue;
        };
        if candidates.len() != 1 {
            evidence.push(VerificationEvidence {
                package: expected.package.clone(),
                consumer_root: Some(expected.consumer_root.clone()),
                committed_sources: vec![expected.committed_source.clone()],
                expected_source: expected.local_path.display().to_string(),
                observed_source: observed,
                methods: vec!["cargo-metadata".to_owned()],
                message: Some(
                    "Cargo metadata resolved more than one copy of the linked crate".to_owned(),
                ),
            });
            continue;
        }

        let tree = process.run(&ProcessRequest {
            program: "cargo".to_owned(),
            args: vec![
                "tree".to_owned(),
                "--manifest-path".to_owned(),
                expected
                    .consumer_root
                    .join("Cargo.toml")
                    .display()
                    .to_string(),
                "-p".to_owned(),
                local.id.clone(),
                "--prefix".to_owned(),
                "none".to_owned(),
                "--format".to_owned(),
                "{p}".to_owned(),
            ],
            cwd: plan.operation.key.consumer_repo.clone(),
        });
        match tree {
            Ok(output)
                if output
                    .stdout
                    .contains(&expected.local_path.display().to_string()) =>
            {
                evidence.push(VerificationEvidence {
                    package: expected.package.clone(),
                    consumer_root: Some(expected.consumer_root.clone()),
                    committed_sources: vec![expected.committed_source.clone()],
                    expected_source: expected.local_path.display().to_string(),
                    observed_source: Some(expected.local_path.display().to_string()),
                    methods: vec!["cargo-metadata".to_owned(), "cargo-tree".to_owned()],
                    message: None,
                });
            }
            Ok(output) => evidence.push(VerificationEvidence {
                package: expected.package.clone(),
                consumer_root: Some(expected.consumer_root.clone()),
                committed_sources: vec![expected.committed_source.clone()],
                expected_source: expected.local_path.display().to_string(),
                observed_source: observed,
                methods: vec!["cargo-metadata".to_owned(), "cargo-tree".to_owned()],
                message: Some(format!(
                    "Cargo tree did not show the planned local path: {}",
                    output.stdout.trim()
                )),
            }),
            Err(error) => evidence.push(VerificationEvidence {
                package: expected.package.clone(),
                consumer_root: Some(expected.consumer_root.clone()),
                committed_sources: vec![expected.committed_source.clone()],
                expected_source: expected.local_path.display().to_string(),
                observed_source: observed,
                methods: vec!["cargo-metadata".to_owned(), "cargo-tree".to_owned()],
                message: Some(format!("Cargo tree verification failed: {error}")),
            }),
        }
    }
    let passed = !evidence.is_empty() && evidence.iter().all(|item| item.message.is_none());
    DependencyVerification {
        status: if passed {
            VerificationStatus::Passed
        } else {
            VerificationStatus::Failed
        },
        evidence,
    }
}

fn planned_library(plan: &CargoDependencyPlan) -> CargoLibraryInventory {
    let desired = plan.desired.as_ref().expect("validated desired Cargo link");
    CargoLibraryInventory {
        root: desired.key.library_path.clone(),
        packages: desired
            .packages
            .iter()
            .map(|package| CargoPackageInventory {
                id: format!("planned:{}", package.name),
                name: package.name.clone(),
                version: None,
                manifest_path: package.local_path.join("Cargo.toml"),
                source: None,
            })
            .collect(),
    }
}

fn observed_sources(candidates: &[&CargoPackageInventory]) -> Option<String> {
    let values = candidates
        .iter()
        .map(|candidate| match &candidate.source {
            Some(source) if source.kind != CommittedSourceKind::Path => source.identity.clone(),
            _ => candidate
                .manifest_path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .display()
                .to_string(),
        })
        .collect::<Vec<_>>();
    (!values.is_empty()).then(|| values.join(", "))
}

pub(crate) fn validate_all_preconditions(changes: &[PlannedChange]) -> Result<(), DepsError> {
    for change in changes {
        let current = read_optional_string(&change.target)?;
        if current != change.before {
            return Err(stale_change(change));
        }
    }
    Ok(())
}

pub(crate) fn apply_exact_change(change: &PlannedChange) -> Result<(), DepsError> {
    let current = read_optional_string(&change.target)?;
    if current != change.before {
        return Err(stale_change(change));
    }
    write_optional(&change.target, change.after.as_deref())
}

/// Restore the whole link transaction: every lockfile Cargo moved, then the
/// files Effigy wrote. A failed verification has to leave the exact baseline
/// behind, and the resolver rewrites lockfiles that no `PlannedChange` covers.
fn rollback_link_changes(
    plan: &CargoDependencyPlan,
    applied: &[PlannedChange],
    lockfiles: &[LockfileBaseline],
) -> CargoLinkRollback {
    let mut report = CargoLinkRollback::not_required();
    for baseline in lockfiles {
        let current = match read_optional_string(&baseline.path) {
            Ok(current) => current,
            Err(error) => {
                report.failures.push(error.to_string());
                continue;
            }
        };
        if current == baseline.contents {
            continue;
        }
        report.attempted = true;
        match write_optional(&baseline.path, baseline.contents.as_deref()) {
            Ok(()) => report.restored.push(baseline.path.clone()),
            Err(error) => report.failures.push(error.to_string()),
        }
    }
    let physical = rollback_physical_changes(plan, applied);
    report.attempted |= physical.attempted;
    report.restored.extend(physical.restored);
    report.failures.extend(physical.failures);
    report
}

pub(crate) fn rollback_physical_changes(
    plan: &CargoDependencyPlan,
    applied: &[PlannedChange],
) -> CargoLinkRollback {
    if applied.is_empty() {
        return CargoLinkRollback::not_required();
    }
    let mut report = CargoLinkRollback {
        attempted: true,
        restored: Vec::new(),
        failures: Vec::new(),
    };
    for change in applied.iter().rev() {
        let result = (|| {
            let current = read_optional_string(&change.target)?;
            if current != change.after {
                return Err(DepsError::invalid(
                    &change.target,
                    "rollback refused because the file changed after Effigy applied it",
                ));
            }
            write_optional(&change.target, change.before.as_deref())
        })();
        match result {
            Ok(()) => report.restored.push(change.target.clone()),
            Err(error) => report.failures.push(error.to_string()),
        }
    }
    remove_rolled_back_cargo_dir(plan, &mut report);
    report
}

fn remove_rolled_back_cargo_dir(plan: &CargoDependencyPlan, report: &mut CargoLinkRollback) {
    let Some(ownership) = plan
        .desired
        .as_ref()
        .and_then(|desired| desired.cargo_ownership)
    else {
        return;
    };
    if !ownership.cargo_dir_created_by_effigy {
        return;
    }
    let cargo_dir = plan.operation.key.consumer_repo.join(".cargo");
    match fs::remove_dir(&cargo_dir) {
        Ok(()) => report.restored.push(cargo_dir),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {}
        Err(error) => report
            .failures
            .push(DepsError::io("remove rolled-back directory", cargo_dir, error).to_string()),
    }
}

fn write_optional(path: &Path, contents: Option<&str>) -> Result<(), DepsError> {
    match contents {
        Some(contents) => write_atomic(path, contents.as_bytes(), false),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(DepsError::io("remove", path, error)),
        },
    }
}

pub(crate) fn read_optional_string(path: &Path) -> Result<Option<String>, DepsError> {
    match fs::read_to_string(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(DepsError::io("read", path, error)),
    }
}

fn stale_change(change: &PlannedChange) -> DepsError {
    DepsError::invalid(
        &change.target,
        "planned before-state is stale; no dependency files were changed",
    )
}

fn canonical_or_original(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub(crate) fn not_run_verification() -> DependencyVerification {
    DependencyVerification {
        status: VerificationStatus::NotRun,
        evidence: Vec::new(),
    }
}

#[cfg(test)]
mod tests;
