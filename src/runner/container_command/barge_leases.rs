//! Barge container-lease coordination, ended/orphan sweeps, and `effigy container prune`.
//!
//! Coordinates per-profile worker and interactive container leases against the
//! host Barge account, tears down ended or orphaned `barge.lease` stacks via
//! `teardown_project_on_profile` before returning leases, and falls back
//! gracefully to unmanaged execution when Barge is absent or a profile is not
//! declared in `container-profiles.json`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use barge::container::{
    ContainerClass, ContainerEndReason, ContainerEnding, ContainerLease, ContainerLeaseOutcome,
    ContainerLeaseRequest, ContainerLeaseStatus, ContainerOwner,
};
use barge::{Barge, ErrorKind};
use effigy_containers::RetireOutcome;
use effigy_ui::HumanError;
use serde::Serialize;
use serde_json::json;

use super::lifecycle::teardown_project_on_profile;
use super::profile_inventory::{list_containers, ContainerRow};
use super::RunnerError;

const CONTAINER_PRUNE_SCHEMA: &str = "effigy.container.prune.v1";
const DEFAULT_LEASE_WAIT_SECS: u64 = 300;
pub(super) const DEFAULT_LEASE_WAIT_SLICE: Duration = Duration::from_secs(2);
const LEASE_WAIT_ENV: &str = "EFFIGY_CONTAINER_LEASE_WAIT_SECS";
const SWEEP_LOCKS_DIR: &str = ".effigy-sweep-locks";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SweepMode {
    /// Reclaim ended leases only; avoid `running_profiles()` when none are ended
    /// and never scan `list_containers` for orphans.
    EndedOnly,
    /// Reclaim ended leases and scan `list_containers` for orphaned `barge.lease` stacks.
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SweepLockMode {
    TryLock,
    Blocking,
}

/// Held advisory file lock serializing sweeps on one `(barge.state_dir(), profile)`.
struct ProfileSweepLock {
    _file: std::fs::File,
}

fn profile_sweep_lock_path(state_dir: &Path, profile: &str) -> PathBuf {
    state_dir
        .join(SWEEP_LOCKS_DIR)
        .join(sanitize_profile_lock_filename(profile))
}

fn sanitize_profile_lock_filename(profile: &str) -> String {
    let is_plain_safe = !profile.is_empty()
        && profile != "."
        && profile != ".."
        && !profile.starts_with('.')
        && profile
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if is_plain_safe {
        return format!("{profile}.lock");
    }
    let sanitized: String = profile
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let stem = if sanitized.is_empty() {
        "profile".to_owned()
    } else {
        sanitized
    };
    format!("{stem}-{:016x}.lock", fnv1a_64(profile.as_bytes()))
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn acquire_profile_sweep_lock(
    state_dir: &Path,
    profile: &str,
    mode: SweepLockMode,
) -> Result<Option<ProfileSweepLock>, RunnerError> {
    let lock_path = profile_sweep_lock_path(state_dir, profile);
    let Some(lock_dir) = lock_path.parent() else {
        return Err(RunnerError::task_invocation(format!(
            "invalid sweep lock path `{}`",
            lock_path.display()
        )));
    };
    std::fs::create_dir_all(lock_dir).map_err(|error| {
        RunnerError::task_invocation(format!(
            "cannot create sweep lock directory `{}`: {error}",
            lock_dir.display()
        ))
    })?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|error| {
            RunnerError::task_invocation(format!(
                "cannot open sweep lock `{}`: {error}",
                lock_path.display()
            ))
        })?;
    match mode {
        SweepLockMode::TryLock => match file.try_lock() {
            Ok(()) => Ok(Some(ProfileSweepLock { _file: file })),
            Err(std::fs::TryLockError::WouldBlock) => Ok(None),
            Err(std::fs::TryLockError::Error(error)) => Err(RunnerError::task_invocation(format!(
                "cannot try-lock sweep lock `{}`: {error}",
                lock_path.display()
            ))),
        },
        SweepLockMode::Blocking => {
            file.lock().map_err(|error| {
                RunnerError::task_invocation(format!(
                    "cannot lock sweep lock `{}`: {error}",
                    lock_path.display()
                ))
            })?;
            Ok(Some(ProfileSweepLock { _file: file }))
        }
    }
}

/// Seam for Colima profile discovery, container inventory, and project teardown.
pub(in crate::runner) trait LeaseRuntime {
    fn running_profiles(&self) -> Result<Vec<String>, RunnerError>;
    fn profile_info(
        &self,
        _profile: &str,
    ) -> Result<Option<effigy_containers::exec::ColimaProfileInfo>, RunnerError> {
        Ok(None)
    }
    fn list_containers(&self, profile: &str) -> Result<Vec<ContainerRow>, RunnerError>;
    fn teardown_project(
        &self,
        profile: &str,
        project: &str,
        remove_volumes: bool,
    ) -> Result<RetireOutcome, RunnerError>;
}

/// Real host Colima/Docker runtime implementation.
#[derive(Debug, Default, Clone, Copy)]
pub(in crate::runner) struct RealLeaseRuntime;

impl LeaseRuntime for RealLeaseRuntime {
    fn running_profiles(&self) -> Result<Vec<String>, RunnerError> {
        let cwd = std::env::temp_dir();
        effigy_containers::exec::running_colima_profiles(&cwd).map_err(RunnerError::from)
    }

    fn profile_info(
        &self,
        profile: &str,
    ) -> Result<Option<effigy_containers::exec::ColimaProfileInfo>, RunnerError> {
        let cwd = std::env::temp_dir();
        effigy_containers::exec::colima_profile_info(&cwd, profile).map_err(RunnerError::from)
    }

    fn list_containers(&self, profile: &str) -> Result<Vec<ContainerRow>, RunnerError> {
        let cwd = std::env::temp_dir();
        list_containers(&cwd, profile)
    }

    fn teardown_project(
        &self,
        profile: &str,
        project: &str,
        remove_volumes: bool,
    ) -> Result<RetireOutcome, RunnerError> {
        teardown_project_on_profile(profile, project, remove_volumes)
    }
}

/// Result of attempting to acquire a Barge container lease.
#[derive(Debug)]
pub(in crate::runner) enum LeaseAcquireOutcome {
    Leased(ContainerLease),
    NotManaged,
}

/// Inputs used to classify a container session as interactive or worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runner) struct ContainerClassContext<'a> {
    pub profile: &'a str,
    pub is_worktree: bool,
    pub is_ephemeral: bool,
    pub is_ci: bool,
    pub is_detached_worker: bool,
    pub is_release_builder: bool,
}

/// Resolve whether a container session uses an interactive or worker Barge lease.
pub(in crate::runner) fn resolve_container_class(ctx: ContainerClassContext<'_>) -> ContainerClass {
    if ctx.is_worktree
        || ctx.is_ephemeral
        || ctx.is_ci
        || ctx.is_detached_worker
        || ctx.is_release_builder
        || ctx.profile == "effigy-release"
    {
        ContainerClass::Worker
    } else {
        ContainerClass::Interactive
    }
}

/// Whether the current environment indicates a CI runner.
pub(in crate::runner) fn is_ci_environment() -> bool {
    is_ci_env_value(std::env::var("CI").ok().as_deref())
}

fn is_ci_env_value(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        let trimmed = raw.trim();
        !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("false")
    })
}

/// One ended Barge lease torn down and returned during a sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(in crate::runner) struct SweptLease {
    pub id: String,
    pub profile: String,
    pub project: String,
    pub reason: String,
    pub remove_volumes: bool,
    pub removed_count: usize,
}

/// One orphaned `barge.lease`-labelled stack torn down during a sweep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(in crate::runner) struct SweptOrphan {
    pub lease_id: String,
    pub profile: String,
    pub project: String,
    pub containers: Vec<String>,
    pub remove_volumes: bool,
    pub removed_count: usize,
}

/// One orphaned `barge.lease`-labelled stack skipped because a lease holds `(profile, project)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(in crate::runner) struct SkippedOrphan {
    pub lease_id: String,
    pub held_by_lease_id: String,
    pub profile: String,
    pub project: String,
    pub containers: Vec<String>,
    pub reason: String,
}

/// One lease or orphan whose teardown failed or whose profile was stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(in crate::runner) struct SweepFailure {
    pub lease_id: String,
    pub profile: String,
    pub project: String,
    pub kind: String,
    pub error: String,
}

/// Aggregate report returned by ended-lease and orphan sweeps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(in crate::runner) struct SweepReport {
    pub barge_managed: bool,
    pub profiles_swept: Vec<String>,
    pub stopped_profiles: Vec<String>,
    pub returned_leases: Vec<SweptLease>,
    pub orphans_torn_down: Vec<SweptOrphan>,
    pub skipped_orphans: Vec<SkippedOrphan>,
    pub retained_failures: Vec<SweepFailure>,
}

impl SweepReport {
    pub(in crate::runner) fn ok(&self) -> bool {
        self.retained_failures.is_empty()
    }
}

/// Open the host Barge account, returning `Ok(None)` when Barge is unconfigured
/// or unavailable on this machine (`NotFound` or `Unsupported`). Unreadable or
/// corrupt state (`UnknownState`, `Io`) surfaces as an error so an orphan sweep
/// never runs against an empty fallback lease list.
pub(in crate::runner) fn open_host_barge() -> Result<Option<Barge>, RunnerError> {
    classify_open_barge_result(Barge::open())
}

pub(super) fn classify_open_barge_result(
    result: std::result::Result<Barge, barge::Error>,
) -> Result<Option<Barge>, RunnerError> {
    match result {
        Ok(barge) => Ok(Some(barge)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::Unsupported) => {
            Ok(None)
        }
        Err(error) => Err(barge_error(error)),
    }
}

/// Resolve the Barge owner for `checkout`: `ContainerOwner::Worktree(id)` if it
/// matches an active Barge worktree lease root, otherwise `ContainerOwner::Checkout`.
pub(in crate::runner) fn resolve_container_owner(
    barge: &Barge,
    checkout: &Path,
    invocation_cwd: &Path,
) -> Result<ContainerOwner, RunnerError> {
    let canonical = canonical_or_absolute(checkout, invocation_cwd)?;
    let pools = barge.worktree_status(None).map_err(barge_error)?;
    for pool in pools {
        for root in pool.roots {
            let Some(lease_id) = root.lease_id.as_deref() else {
                continue;
            };
            if root_matches_checkout(barge, lease_id, &root.path, &canonical) {
                return Ok(ContainerOwner::Worktree(lease_id.to_owned()));
            }
        }
    }
    Ok(ContainerOwner::Checkout(canonical))
}

fn canonical_or_absolute(path: &Path, invocation_cwd: &Path) -> Result<PathBuf, RunnerError> {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return Ok(canonical);
    }
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(invocation_cwd.join(path))
}

fn root_matches_checkout(
    barge: &Barge,
    lease_id: &str,
    root_path: &Path,
    canonical_checkout: &Path,
) -> bool {
    let mut candidates = vec![root_path.to_path_buf(), root_path.join("checkout")];
    if let Ok(lease) = barge.worktree_lease_by_id(lease_id) {
        candidates.push(PathBuf::from(lease.path));
    }
    candidates.into_iter().any(|candidate| {
        std::fs::canonicalize(&candidate)
            .map(|resolved| resolved == canonical_checkout)
            .unwrap_or_else(|_| candidate == canonical_checkout)
    })
}

/// Sweep ended leases and orphaned `barge.lease` containers on one profile.
pub(in crate::runner) fn sweep_profile_leases_with(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
    profile: &str,
) -> Result<SweepReport, RunnerError> {
    let report = sweep_profile_with_mode(
        barge,
        runtime,
        profile,
        SweepMode::Full,
        SweepLockMode::Blocking,
    )?
    .unwrap_or_else(|| SweepReport {
        barge_managed: barge.is_some(),
        ..SweepReport::default()
    });
    Ok(report)
}

/// Sweep ended leases on one profile without calling Colima unless at least
/// one lease on `profile` has already ended. Uses a non-blocking per-profile
/// sweep lock and skips the slice cleanly if another sweeper holds it.
#[allow(dead_code)]
pub(in crate::runner) fn sweep_ended_profile_leases_with(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
    profile: &str,
) -> Result<SweepReport, RunnerError> {
    let report = sweep_profile_with_mode(
        barge,
        runtime,
        profile,
        SweepMode::EndedOnly,
        SweepLockMode::TryLock,
    )?
    .unwrap_or_else(|| SweepReport {
        barge_managed: barge.is_some(),
        ..SweepReport::default()
    });
    Ok(report)
}

fn has_ended_lease_on_profile(statuses: &[ContainerLeaseStatus], profile: &str) -> bool {
    statuses
        .iter()
        .any(|lease| lease.profile == profile && is_actionable_ended_lease(lease))
}

fn is_actionable_ended_lease(lease: &ContainerLeaseStatus) -> bool {
    let Some(ending) = lease.ended else {
        return false;
    };
    if ending.reason == ContainerEndReason::OwnerEnded {
        if let ContainerOwner::Checkout(path) = &lease.owner {
            return is_checkout_confirmed_gone(path.to_str());
        }
    }
    true
}

fn sweep_profile_with_mode(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
    profile: &str,
    mode: SweepMode,
    lock_mode: SweepLockMode,
) -> Result<Option<SweepReport>, RunnerError> {
    let Some(barge) = barge else {
        return Ok(Some(SweepReport::default()));
    };

    if mode == SweepMode::EndedOnly {
        let initial_statuses = barge.container_status().map_err(barge_error)?;
        if !has_ended_lease_on_profile(&initial_statuses, profile) {
            return Ok(Some(SweepReport {
                barge_managed: true,
                ..SweepReport::default()
            }));
        }
    }

    let Some(_lock) = acquire_profile_sweep_lock(barge.state_dir(), profile, lock_mode)? else {
        return Ok(None);
    };

    // Always re-read Barge status after acquiring the sweep lock so a waiter
    // entering right after another sweeper finished sees already-returned
    // leases and skips redundant teardowns.
    let statuses = barge.container_status().map_err(barge_error)?;
    if mode == SweepMode::EndedOnly && !has_ended_lease_on_profile(&statuses, profile) {
        return Ok(Some(SweepReport {
            barge_managed: true,
            ..SweepReport::default()
        }));
    }

    let running: BTreeSet<String> = runtime.running_profiles()?.into_iter().collect();
    let mut report = SweepReport {
        barge_managed: true,
        ..SweepReport::default()
    };

    if !running.contains(profile) {
        report.stopped_profiles.push(profile.to_owned());
        record_stopped_profile_leases(&statuses, profile, &mut report);
        return Ok(Some(report));
    }

    let mut known_ids: HashSet<String> = statuses.iter().map(|lease| lease.id.clone()).collect();
    report.profiles_swept.push(profile.to_owned());
    sweep_running_profile(
        barge,
        runtime,
        profile,
        mode,
        &statuses,
        &mut known_ids,
        &mut report,
    )?;
    Ok(Some(report))
}

/// Sweep ended leases and orphaned `barge.lease` containers across all running
/// Colima profiles.
pub(in crate::runner) fn sweep_all_running_profiles_with(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
) -> Result<SweepReport, RunnerError> {
    let Some(barge) = barge else {
        return Ok(SweepReport::default());
    };
    // Fail closed on corrupt Barge state before invoking any runtime discovery.
    let _initial_statuses = barge.container_status().map_err(barge_error)?;
    let running: BTreeSet<String> = runtime.running_profiles()?.into_iter().collect();
    let mut report = SweepReport {
        barge_managed: true,
        ..SweepReport::default()
    };
    let mut known_ids: HashSet<String> = HashSet::new();

    for profile in &running {
        let _lock =
            acquire_profile_sweep_lock(barge.state_dir(), profile, SweepLockMode::Blocking)?;
        let statuses = barge.container_status().map_err(barge_error)?;
        known_ids.extend(statuses.iter().map(|lease| lease.id.clone()));
        report.profiles_swept.push(profile.clone());
        sweep_running_profile(
            barge,
            runtime,
            profile,
            SweepMode::Full,
            &statuses,
            &mut known_ids,
            &mut report,
        )?;
    }

    let final_statuses = barge.container_status().map_err(barge_error)?;
    let mut stopped = BTreeSet::new();
    for lease in &final_statuses {
        if is_actionable_ended_lease(lease) && !running.contains(&lease.profile) {
            stopped.insert(lease.profile.clone());
            record_stopped_lease(lease, &mut report);
        }
    }
    report.stopped_profiles = stopped.into_iter().collect();

    Ok(report)
}

fn record_stopped_profile_leases(
    statuses: &[ContainerLeaseStatus],
    profile: &str,
    report: &mut SweepReport,
) {
    for lease in statuses {
        if lease.profile == profile && is_actionable_ended_lease(lease) {
            record_stopped_lease(lease, report);
        }
    }
}

fn record_stopped_lease(lease: &ContainerLeaseStatus, report: &mut SweepReport) {
    report.retained_failures.push(SweepFailure {
        lease_id: lease.id.clone(),
        profile: lease.profile.clone(),
        project: lease.project.clone(),
        kind: "ended_lease".to_owned(),
        error: format!(
            "Colima profile `{}` is stopped; lease retained for retry",
            lease.profile
        ),
    });
}

fn sweep_running_profile(
    barge: &Barge,
    runtime: &dyn LeaseRuntime,
    profile: &str,
    mode: SweepMode,
    statuses: &[ContainerLeaseStatus],
    known_ids: &mut HashSet<String>,
    report: &mut SweepReport,
) -> Result<(), RunnerError> {
    for lease in statuses {
        if lease.profile != profile {
            continue;
        }
        if !is_actionable_ended_lease(lease) {
            continue;
        }
        let Some(ending) = lease.ended else {
            continue;
        };
        match runtime.teardown_project(&lease.profile, &lease.project, ending.remove_volumes) {
            Ok(outcome) if outcome.ok() => {
                if let Err(error) = barge.container_return(&lease.id) {
                    report.retained_failures.push(SweepFailure {
                        lease_id: lease.id.clone(),
                        profile: lease.profile.clone(),
                        project: lease.project.clone(),
                        kind: "ended_lease".to_owned(),
                        error: format!(
                            "stack was torn down, but returning lease to Barge failed: {error}"
                        ),
                    });
                } else {
                    report.returned_leases.push(SweptLease {
                        id: lease.id.clone(),
                        profile: lease.profile.clone(),
                        project: lease.project.clone(),
                        reason: end_reason_label(ending).to_owned(),
                        remove_volumes: ending.remove_volumes,
                        removed_count: outcome.removed.len(),
                    });
                }
            }
            Ok(outcome) => {
                report.retained_failures.push(SweepFailure {
                    lease_id: lease.id.clone(),
                    profile: lease.profile.clone(),
                    project: lease.project.clone(),
                    kind: "ended_lease".to_owned(),
                    error: summarize_retire_failures(&outcome),
                });
            }
            Err(error) => {
                report.retained_failures.push(SweepFailure {
                    lease_id: lease.id.clone(),
                    profile: lease.profile.clone(),
                    project: lease.project.clone(),
                    kind: "ended_lease".to_owned(),
                    error: error.to_string(),
                });
            }
        }
    }

    if mode == SweepMode::EndedOnly {
        return Ok(());
    }

    let containers = match runtime.list_containers(profile) {
        Ok(rows) => rows,
        Err(error) => {
            report.retained_failures.push(SweepFailure {
                lease_id: String::new(),
                profile: profile.to_owned(),
                project: String::new(),
                kind: "profile_inventory".to_owned(),
                error: error.to_string(),
            });
            return Ok(());
        }
    };

    let mut candidate_orphans: Vec<(String, ContainerRow)> = Vec::new();
    for row in containers {
        let Some(lease_id) = row.barge_lease.clone() else {
            continue;
        };
        if lease_id.trim().is_empty() || known_ids.contains(&lease_id) {
            continue;
        }
        candidate_orphans.push((lease_id, row));
    }

    if candidate_orphans.is_empty() {
        return Ok(());
    }

    // Re-read Barge status once before tearing down candidates so a lease
    // minted concurrently between step 1 and step 3 is never treated as orphan,
    // and collect every (profile, project) held by a live or retained lease.
    let mut held_projects: BTreeMap<String, String> = BTreeMap::new();
    for fresh in barge.container_status().map_err(barge_error)? {
        known_ids.insert(fresh.id.clone());
        if fresh.profile == profile {
            held_projects.insert(fresh.project, fresh.id);
        }
    }
    candidate_orphans.retain(|(lease_id, _)| !known_ids.contains(lease_id));

    let mut by_project: BTreeMap<String, Vec<(String, ContainerRow)>> = BTreeMap::new();
    for (lease_id, row) in candidate_orphans {
        let Some(project) = row.project.clone().or_else(|| row.effigy_project.clone()) else {
            report.retained_failures.push(SweepFailure {
                lease_id,
                profile: profile.to_owned(),
                project: row.name,
                kind: "orphan_container".to_owned(),
                error: "container carries `barge.lease` but has no Compose or Effigy project label"
                    .to_owned(),
            });
            continue;
        };
        by_project.entry(project).or_default().push((lease_id, row));
    }

    for (project, entries) in by_project {
        let lease_id = entries
            .first()
            .map(|(id, _)| id.clone())
            .unwrap_or_default();
        let container_names: Vec<String> =
            entries.iter().map(|(_, row)| row.name.clone()).collect();
        if let Some(holding_lease_id) = held_projects.get(&project) {
            report.skipped_orphans.push(SkippedOrphan {
                lease_id,
                held_by_lease_id: holding_lease_id.clone(),
                profile: profile.to_owned(),
                project: project.clone(),
                containers: container_names,
                reason: format!(
                    "project `{project}` on profile `{profile}` is currently held by Barge lease `{holding_lease_id}`; skipped orphan teardown"
                ),
            });
            continue;
        }
        let remove_volumes = group_checkout_confirmed_gone(&entries);
        match runtime.teardown_project(profile, &project, remove_volumes) {
            Ok(outcome) if outcome.ok() => {
                report.orphans_torn_down.push(SweptOrphan {
                    lease_id,
                    profile: profile.to_owned(),
                    project,
                    containers: container_names,
                    remove_volumes,
                    removed_count: outcome.removed.len(),
                });
            }
            Ok(outcome) => {
                report.retained_failures.push(SweepFailure {
                    lease_id,
                    profile: profile.to_owned(),
                    project,
                    kind: "orphan_container".to_owned(),
                    error: summarize_retire_failures(&outcome),
                });
            }
            Err(error) => {
                report.retained_failures.push(SweepFailure {
                    lease_id,
                    profile: profile.to_owned(),
                    project,
                    kind: "orphan_container".to_owned(),
                    error: error.to_string(),
                });
            }
        }
    }

    Ok(())
}

fn group_checkout_confirmed_gone(entries: &[(String, ContainerRow)]) -> bool {
    let mut saw_owner_path = false;
    for (_, row) in entries {
        let Some(owner) = row.owner_path() else {
            return false;
        };
        saw_owner_path = true;
        if !is_checkout_confirmed_gone(Some(&owner)) {
            return false;
        }
    }
    saw_owner_path
}

fn is_checkout_confirmed_gone(owner_path: Option<&str>) -> bool {
    let Some(raw) = owner_path.map(str::trim).filter(|value| !value.is_empty()) else {
        return false;
    };
    let path = Path::new(raw);
    if !path.is_absolute()
        || !path
            .components()
            .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
    {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    // Never treat an unmounted volume root (e.g. `/Volumes/Stash` or `/mnt/drive`)
    // as a deleted checkout merely because `/Volumes` or `/mnt` exists.
    if parent == Path::new("/")
        || parent == Path::new("/Volumes")
        || parent == Path::new("/mnt")
        || parent == Path::new("/media")
    {
        return false;
    }
    // Only confirm absence when the owning parent directory is present; if a
    // removable drive is unplugged, the parent path itself is absent.
    let parent_present = std::fs::metadata(parent).is_ok_and(|meta| meta.is_dir());
    if !parent_present {
        return false;
    }
    // A direct child of an empty `/Volumes/<name>` directory may be on a
    // mount point left behind after an abnormal unmount. Do not infer deletion
    // from that ambiguous stub.
    if parent.parent() == Some(Path::new("/Volumes")) {
        let Ok(mut entries) = std::fs::read_dir(parent) else {
            return false;
        };
        if !matches!(entries.next(), Some(Ok(_))) {
            return false;
        }
    }
    matches!(
        std::fs::symlink_metadata(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

fn end_reason_label(ending: ContainerEnding) -> &'static str {
    match ending.reason {
        ContainerEndReason::OwnerEnded => "owner_ended",
        ContainerEndReason::HoldReleased => "hold_released",
    }
}

fn summarize_retire_failures(outcome: &RetireOutcome) -> String {
    if outcome.failed.is_empty() {
        return "container teardown did not complete cleanly".to_owned();
    }
    outcome
        .failed
        .iter()
        .map(|failure| failure.error.as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

/// Resolve the wait budget for [`acquire_container_lease_with`]: `EFFIGY_CONTAINER_LEASE_WAIT_SECS`
/// when set, else `request_wait`, else 300 seconds.
pub(in crate::runner) fn lease_wait_budget_for(
    request_wait: Option<Duration>,
) -> Result<Duration, RunnerError> {
    if let Ok(raw) = std::env::var(LEASE_WAIT_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let secs = trimmed.parse::<u64>().map_err(|_| {
                RunnerError::task_invocation(format!(
                    "invalid `{LEASE_WAIT_ENV}` value `{trimmed}`; expected a non-negative integer number of seconds"
                ))
            })?;
            return Ok(Duration::from_secs(secs));
        }
    }
    Ok(request_wait.unwrap_or(Duration::from_secs(DEFAULT_LEASE_WAIT_SECS)))
}

/// Acquire a Barge container lease, sweeping ended and orphaned leases before
/// and between short wait slices when the profile is at capacity.
pub(in crate::runner) fn acquire_container_lease_with(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
    request: &ContainerLeaseRequest,
    wait_budget: Duration,
    slice: Duration,
) -> Result<LeaseAcquireOutcome, RunnerError> {
    let Some(barge) = barge else {
        return Ok(LeaseAcquireOutcome::NotManaged);
    };
    if !barge.state_dir().join("container-profiles.json").exists() {
        return Ok(LeaseAcquireOutcome::NotManaged);
    }

    if let Some(renewed) = renew_released_lease(barge, request)? {
        return Ok(renewed);
    }

    let mut announced_wait = false;
    let mut attempted_full_sweep = false;
    let mut last_sweep_notes = Vec::new();
    record_try_sweep_notes(
        sweep_profile_with_mode(
            Some(barge),
            runtime,
            &request.profile,
            SweepMode::EndedOnly,
            SweepLockMode::TryLock,
        ),
        &mut last_sweep_notes,
    );

    let started = Instant::now();
    loop {
        let remaining = wait_budget.saturating_sub(started.elapsed());
        let mut attempt = request.clone();
        attempt.wait = (!remaining.is_zero()).then(|| slice.min(remaining));

        match barge.container_lease(&attempt).map_err(barge_error)? {
            ContainerLeaseOutcome::Leased(lease) => {
                return Ok(LeaseAcquireOutcome::Leased(lease));
            }
            ContainerLeaseOutcome::NotManaged => {
                return Ok(LeaseAcquireOutcome::NotManaged);
            }
            ContainerLeaseOutcome::Full {
                profile,
                max,
                active,
            } => {
                let budget_exhausted = started.elapsed() >= wait_budget;
                if !budget_exhausted && !announced_wait {
                    announced_wait = true;
                    eprintln!(
                        "{}",
                        format_lease_wait_notice(Some(barge), &profile, active, max, wait_budget)
                    );
                }
                let mode = if attempted_full_sweep {
                    SweepMode::EndedOnly
                } else {
                    attempted_full_sweep = true;
                    SweepMode::Full
                };
                let sweep_result = sweep_profile_with_mode(
                    Some(barge),
                    runtime,
                    &request.profile,
                    mode,
                    SweepLockMode::TryLock,
                );
                let reclaimed = sweep_result_reclaimed(&sweep_result);
                record_try_sweep_notes(sweep_result, &mut last_sweep_notes);

                if !budget_exhausted {
                    continue;
                }
                if reclaimed {
                    let mut retry = request.clone();
                    retry.wait = None;
                    match barge.container_lease(&retry).map_err(barge_error)? {
                        ContainerLeaseOutcome::Leased(lease) => {
                            return Ok(LeaseAcquireOutcome::Leased(lease));
                        }
                        ContainerLeaseOutcome::NotManaged => {
                            return Ok(LeaseAcquireOutcome::NotManaged);
                        }
                        ContainerLeaseOutcome::Full {
                            profile,
                            max,
                            active,
                        } => {
                            return Err(lease_pool_full_error(
                                Some(barge),
                                &profile,
                                active,
                                max,
                                wait_budget,
                                &last_sweep_notes,
                            ));
                        }
                    }
                }
                return Err(lease_pool_full_error(
                    Some(barge),
                    &profile,
                    active,
                    max,
                    wait_budget,
                    &last_sweep_notes,
                ));
            }
        }
    }
}

/// Return and retake `(profile, project)` when its own owner comes back after
/// the hold ended, so the sweep does not tear the stack down first. Barge never
/// revives an ended lease, so the new one has a new ID: the next Compose apply
/// renders a changed label and recreates the services. An exec or a reused
/// release builder applies nothing and keeps its containers. `None` when there
/// is no such lease, or the slot was taken in between.
fn renew_released_lease(
    barge: &Barge,
    request: &ContainerLeaseRequest,
) -> Result<Option<LeaseAcquireOutcome>, RunnerError> {
    let released = find_lease(barge, &request.profile, &request.project)?.filter(|lease| {
        lease.owner == request.owner
            && lease
                .ended
                .is_some_and(|ending| ending.reason == ContainerEndReason::HoldReleased)
    });
    let Some(released) = released else {
        return Ok(None);
    };
    return_lease_by_id_with(Some(barge), &released.id)?;
    let mut attempt = request.clone();
    attempt.wait = None;
    Ok(
        match barge.container_lease(&attempt).map_err(barge_error)? {
            ContainerLeaseOutcome::Leased(lease) => Some(LeaseAcquireOutcome::Leased(lease)),
            ContainerLeaseOutcome::NotManaged => Some(LeaseAcquireOutcome::NotManaged),
            ContainerLeaseOutcome::Full { .. } => None,
        },
    )
}

/// The lease recorded for `(profile, project)`, ended or not.
pub(in crate::runner) fn find_lease(
    barge: &Barge,
    profile: &str,
    project: &str,
) -> Result<Option<ContainerLeaseStatus>, RunnerError> {
    Ok(barge
        .container_status()
        .map_err(barge_error)?
        .into_iter()
        .find(|lease| lease.profile == profile && lease.project == project))
}

/// Hold the lease `owner`'s stack already has. It never reserves a slot for a
/// stack that has none, and leaves another owner's lease alone.
pub(in crate::runner) fn hold_existing_lease_with(
    barge: &Barge,
    profile: &str,
    project: &str,
    owner: &ContainerOwner,
) -> Result<Option<ContainerLease>, RunnerError> {
    let Some(found) = find_lease(barge, profile, project)? else {
        return Ok(None);
    };
    if &found.owner != owner
        || found
            .ended
            .is_some_and(|ending| ending.reason == ContainerEndReason::OwnerEnded)
    {
        return Ok(None);
    }
    let request = ContainerLeaseRequest {
        profile: profile.to_owned(),
        project: project.to_owned(),
        owner: owner.clone(),
        class: found.class,
        hold: true,
        wait: None,
    };
    let outcome = match renew_released_lease(barge, &request)? {
        Some(renewed) => renewed,
        None if found.ended.is_none() => {
            match barge.container_lease(&request).map_err(barge_error)? {
                ContainerLeaseOutcome::Leased(lease) => LeaseAcquireOutcome::Leased(lease),
                _ => LeaseAcquireOutcome::NotManaged,
            }
        }
        None => LeaseAcquireOutcome::NotManaged,
    };
    Ok(match outcome {
        LeaseAcquireOutcome::Leased(lease) => Some(lease),
        LeaseAcquireOutcome::NotManaged => None,
    })
}

fn sweep_result_reclaimed(result: &Result<Option<SweepReport>, RunnerError>) -> bool {
    matches!(result, Ok(Some(report)) if !report.returned_leases.is_empty())
}

fn record_try_sweep_notes(
    result: Result<Option<SweepReport>, RunnerError>,
    last_notes: &mut Vec<String>,
) {
    match result {
        // Contended lock skipped this slice; keep notes from the last sweep that ran.
        Ok(None) => {}
        Ok(Some(report)) => collect_sweep_notes(Ok(report), last_notes),
        Err(error) => collect_sweep_notes(Err(error), last_notes),
    }
}

fn collect_sweep_notes(result: Result<SweepReport, RunnerError>, last_notes: &mut Vec<String>) {
    last_notes.clear();
    match result {
        Ok(report) => {
            for failure in report.retained_failures {
                let target = if failure.project.is_empty() {
                    failure.profile
                } else {
                    format!("{}/{}", failure.profile, failure.project)
                };
                last_notes.push(format!("{target}: {}", failure.error));
            }
        }
        Err(error) => last_notes.push(error.to_string()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkerSlotHolder {
    project: String,
    owner: String,
    ended_reason: Option<&'static str>,
}

fn resolve_worker_slot_holders(barge: &Barge, profile: &str) -> Vec<WorkerSlotHolder> {
    // Best-effort diagnostics: unreadable Barge state must never mask a Full error.
    let Ok(statuses) = barge.container_status() else {
        return Vec::new();
    };
    let mut worker_leases: Vec<ContainerLeaseStatus> = statuses
        .into_iter()
        .filter(|lease| lease.profile == profile && lease.class == ContainerClass::Worker)
        .collect();
    worker_leases.sort_by(|left, right| {
        left.project
            .cmp(&right.project)
            .then_with(|| left.id.cmp(&right.id))
    });
    worker_leases
        .into_iter()
        .map(|lease| WorkerSlotHolder {
            owner: describe_container_owner(barge, &lease.owner),
            ended_reason: lease.ended.map(end_reason_label),
            project: lease.project,
        })
        .collect()
}

fn describe_container_owner(barge: &Barge, owner: &ContainerOwner) -> String {
    match owner {
        ContainerOwner::Worktree(worktree_id) => match barge.worktree_lease_by_id(worktree_id) {
            Ok(lease) => lease.path,
            Err(_) => format!("worktree:{worktree_id}"),
        },
        ContainerOwner::Checkout(path) => path.display().to_string(),
    }
}

fn format_holder_label(holder: &WorkerSlotHolder) -> String {
    match holder.ended_reason {
        Some(reason) => format!("{} ({}, ended: {reason})", holder.project, holder.owner),
        None => format!("{} ({})", holder.project, holder.owner),
    }
}

fn format_lease_wait_notice(
    barge: Option<&Barge>,
    profile: &str,
    active: u32,
    max: u32,
    wait_budget: Duration,
) -> String {
    let holders = barge
        .map(|account| resolve_worker_slot_holders(account, profile))
        .unwrap_or_default();
    if holders.is_empty() {
        return format!(
            "[info] waiting up to {}s for a container slot on profile `{profile}` ({active}/{max} in use)",
            wait_budget.as_secs()
        );
    }
    let summary: Vec<String> = holders.iter().map(format_holder_label).collect();
    format!(
        "[info] waiting up to {}s for a container slot on profile `{profile}` ({active}/{max} in use: {})",
        wait_budget.as_secs(),
        summary.join(", "),
    )
}

fn lease_pool_full_error(
    barge: Option<&Barge>,
    profile: &str,
    active: u32,
    max: u32,
    wait_budget: Duration,
    sweep_notes: &[String],
) -> RunnerError {
    let mut message = format!(
        "container lease pool for profile `{profile}` is full ({active}/{max} active worker slots) after waiting {}s",
        wait_budget.as_secs(),
    );
    let holders = barge
        .map(|account| resolve_worker_slot_holders(account, profile))
        .unwrap_or_default();
    if !holders.is_empty() {
        message.push_str("\nactive holders:");
        for holder in &holders {
            message.push_str(&format!("\n  - {}", format_holder_label(holder)));
        }
    }
    if !sweep_notes.is_empty() {
        message.push_str(&format!(
            "\nsweep failures during wait: {}",
            sweep_notes.join("; ")
        ));
    }
    message.push_str(&format!(
        "\nnext: wait for an active worker stack to finish, or run `effigy container prune --profile {profile}` to reclaim ended stacks"
    ));
    RunnerError::task_invocation(message)
}

/// Immediately return a known Barge container lease ID (idempotent no-op when
/// already returned or when Barge is unmanaged).
pub(in crate::runner) fn return_lease_by_id_with(
    barge: Option<&Barge>,
    lease_id: &str,
) -> Result<(), RunnerError> {
    let Some(barge) = barge else {
        return Ok(());
    };
    match barge.container_return(lease_id) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(barge_error(error)),
    }
}

/// Look up `(profile, project)` in Barge and return its lease if present
/// (idempotent no-op when already returned or when Barge is unmanaged).
pub(in crate::runner) fn return_lease_for_project_with(
    barge: Option<&Barge>,
    profile: &str,
    project: &str,
) -> Result<bool, RunnerError> {
    let Some(barge) = barge else {
        return Ok(false);
    };
    let statuses = barge.container_status().map_err(barge_error)?;
    let Some(found) = statuses
        .into_iter()
        .find(|lease| lease.profile == profile && lease.project == project)
    else {
        return Ok(false);
    };
    barge.container_return(&found.id).map_err(barge_error)?;
    Ok(true)
}

/// Execute `effigy container prune [--profile <PROFILE>] [--json]`.
pub(super) fn run_container_prune_command(
    profile: Option<&str>,
    output_json: bool,
) -> Result<String, RunnerError> {
    let barge = open_host_barge()?;
    run_container_prune_command_with(barge.as_ref(), &RealLeaseRuntime, profile, output_json)
}

/// Injectable variant of [`run_container_prune_command`].
pub(in crate::runner) fn run_container_prune_command_with(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
    profile: Option<&str>,
    output_json: bool,
) -> Result<String, RunnerError> {
    if barge.is_some() {
        if let Some(target) = profile {
            if let Some(info) = runtime.profile_info(target)? {
                if let Some(runtime_name) = info.runtime.as_deref() {
                    if !info.supports_nerdctl() {
                        return Err(RunnerError::task_invocation(format!(
                            "Colima profile `{target}` uses the `{runtime_name}` runtime; `effigy container prune --profile {target}` requires a containerd profile"
                        )));
                    }
                }
            }
        }
    }

    let report = match profile {
        Some(target) => sweep_profile_leases_with(barge, runtime, target)?,
        None => sweep_all_running_profiles_with(barge, runtime)?,
    };

    let ok = report.ok();
    let payload = json!({
        "schema": CONTAINER_PRUNE_SCHEMA,
        "schema_version": 1,
        "ok": ok,
        "profile": profile,
        "barge_managed": report.barge_managed,
        "profiles_swept": report.profiles_swept,
        "stopped_profiles": report.stopped_profiles,
        "returned_leases": report.returned_leases,
        "orphans_torn_down": report.orphans_torn_down,
        "skipped_orphans": report.skipped_orphans,
        "retained_failures": report.retained_failures,
    });

    if ok {
        return Ok(if output_json {
            payload.to_string()
        } else {
            render_prune_human(&report, profile)
        });
    }

    let human = report.retained_failures.iter().fold(
        HumanError::new("container lease prune did not complete cleanly"),
        |human, failure| human.evidence(&failure.error),
    );
    if output_json {
        Err(RunnerError::structured_json(payload, false, human, None))
    } else {
        Err(RunnerError::task_invocation(render_prune_human(
            &report, profile,
        )))
    }
}

fn render_prune_human(report: &SweepReport, profile: Option<&str>) -> String {
    let scope = match profile {
        Some(name) => format!("profile `{name}`"),
        None if report.profiles_swept.is_empty() => {
            "all running Colima profiles (none running)".to_owned()
        }
        None => format!("running profiles ({})", report.profiles_swept.join(", ")),
    };
    let mut lines = Vec::new();
    if report.ok() {
        lines.push(format!(
            "[ok] pruned {scope}: returned {} ended lease(s), tore down {} orphan stack(s)",
            report.returned_leases.len(),
            report.orphans_torn_down.len(),
        ));
    } else {
        lines.push(format!(
            "[error] prune on {scope}: returned {} ended lease(s), tore down {} orphan stack(s), retained {} failure(s)",
            report.returned_leases.len(),
            report.orphans_torn_down.len(),
            report.retained_failures.len(),
        ));
    }
    for lease in &report.returned_leases {
        lines.push(format!(
            "  returned lease {} ({} / {}, {}, remove_volumes={})",
            lease.id, lease.profile, lease.project, lease.reason, lease.remove_volumes
        ));
    }
    for orphan in &report.orphans_torn_down {
        lines.push(format!(
            "  tore down orphan {} ({} / {}, containers={}, remove_volumes={})",
            orphan.lease_id,
            orphan.profile,
            orphan.project,
            orphan.containers.join(","),
            orphan.remove_volumes
        ));
    }
    for skipped in &report.skipped_orphans {
        lines.push(format!(
            "  skipped orphan {} ({} / {}, containers={}): {}",
            skipped.lease_id,
            skipped.profile,
            skipped.project,
            skipped.containers.join(","),
            skipped.reason
        ));
    }
    for failure in &report.retained_failures {
        let target = if failure.project.is_empty() {
            failure.profile.clone()
        } else {
            format!("{} / {}", failure.profile, failure.project)
        };
        let lease_label = if failure.lease_id.is_empty() {
            String::new()
        } else {
            format!(" [lease {}]", failure.lease_id)
        };
        lines.push(format!(
            "  retained ({}) {}{}: {}",
            failure.kind, target, lease_label, failure.error
        ));
    }
    if !report.stopped_profiles.is_empty() && report.retained_failures.is_empty() {
        lines.push(format!(
            "  stopped profile(s) skipped: {}",
            report.stopped_profiles.join(", ")
        ));
    }
    lines.join("\n")
}

fn barge_error(error: barge::Error) -> RunnerError {
    RunnerError::task_invocation(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use barge::{FakeOs, ManualClock};
    use effigy_containers::{FailedResource, OwnedResource, ResourceKind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct BargeFixture {
        _temp: tempfile::TempDir,
        state_dir: PathBuf,
        barge: Barge,
    }

    impl BargeFixture {
        fn new() -> Self {
            let temp = tempfile::tempdir().expect("tempdir");
            let state_dir = temp.path().join("barge-state");
            let os = Arc::new(FakeOs::new());
            let clock = Arc::new(ManualClock::new(1_700_000_000_000));
            let barge =
                Barge::open_with(&state_dir, os, clock).expect("open injected barge instance");
            Self {
                _temp: temp,
                state_dir,
                barge,
            }
        }

        fn declare_profiles(&self, profiles: &[(&str, u32)]) {
            let entries: Vec<_> = profiles
                .iter()
                .map(|(name, max)| json!({ "name": name, "max": max }))
                .collect();
            std::fs::write(
                self.state_dir.join("container-profiles.json"),
                json!({ "profiles": entries }).to_string(),
            )
            .expect("write container-profiles.json");
        }
    }

    #[derive(Clone)]
    struct TeardownCall {
        profile: String,
        project: String,
        remove_volumes: bool,
    }

    struct FakeLeaseRuntime {
        running: Mutex<Vec<String>>,
        profile_info: Mutex<BTreeMap<String, effigy_containers::exec::ColimaProfileInfo>>,
        containers: Mutex<BTreeMap<String, Vec<ContainerRow>>>,
        running_profiles_calls: AtomicUsize,
        list_containers_calls: Mutex<Vec<String>>,
        drop_on_list_containers: Mutex<Option<ContainerLease>>,
        drop_on_running_profiles_call: Mutex<Option<(usize, ContainerLease)>>,
        teardown_calls: Mutex<Vec<TeardownCall>>,
        teardown_results: Mutex<BTreeMap<(String, String), Result<RetireOutcome, String>>>,
    }

    impl FakeLeaseRuntime {
        fn new(running: &[&str]) -> Self {
            Self {
                running: Mutex::new(running.iter().map(|s| (*s).to_owned()).collect()),
                profile_info: Mutex::new(BTreeMap::new()),
                containers: Mutex::new(BTreeMap::new()),
                running_profiles_calls: AtomicUsize::new(0),
                list_containers_calls: Mutex::new(Vec::new()),
                drop_on_list_containers: Mutex::new(None),
                drop_on_running_profiles_call: Mutex::new(None),
                teardown_calls: Mutex::new(Vec::new()),
                teardown_results: Mutex::new(BTreeMap::new()),
            }
        }

        fn drop_lease_on_list_containers(&self, lease: ContainerLease) {
            *self
                .drop_on_list_containers
                .lock()
                .expect("drop_on_list_containers lock") = Some(lease);
        }

        fn drop_lease_on_running_profiles_call(&self, call: usize, lease: ContainerLease) {
            *self
                .drop_on_running_profiles_call
                .lock()
                .expect("drop_on_running_profiles_call lock") = Some((call, lease));
        }

        fn set_containers(&self, profile: &str, rows: Vec<ContainerRow>) {
            self.containers
                .lock()
                .expect("containers lock")
                .insert(profile.to_owned(), rows);
        }

        fn set_profile_info(&self, profile: &str, status: &str, runtime: &str) {
            self.profile_info.lock().expect("profile info lock").insert(
                profile.to_owned(),
                effigy_containers::exec::ColimaProfileInfo {
                    status: status.to_owned(),
                    runtime: (!runtime.is_empty()).then(|| runtime.to_owned()),
                },
            );
        }

        fn set_teardown_result(
            &self,
            profile: &str,
            project: &str,
            result: Result<RetireOutcome, String>,
        ) {
            self.teardown_results
                .lock()
                .expect("teardown results lock")
                .insert((profile.to_owned(), project.to_owned()), result);
        }

        fn running_profiles_count(&self) -> usize {
            self.running_profiles_calls.load(Ordering::SeqCst)
        }

        fn list_containers_count(&self) -> usize {
            self.list_containers_calls
                .lock()
                .expect("list containers calls lock")
                .len()
        }

        fn teardown_calls(&self) -> Vec<TeardownCall> {
            self.teardown_calls
                .lock()
                .expect("teardown calls lock")
                .clone()
        }
    }

    impl LeaseRuntime for FakeLeaseRuntime {
        fn running_profiles(&self) -> Result<Vec<String>, RunnerError> {
            let call = self.running_profiles_calls.fetch_add(1, Ordering::SeqCst) + 1;
            let dropped = {
                let mut drop_on_call = self
                    .drop_on_running_profiles_call
                    .lock()
                    .expect("drop_on_running_profiles_call lock");
                if matches!(drop_on_call.as_ref(), Some((target, _)) if *target == call) {
                    drop_on_call.take().map(|(_, lease)| lease)
                } else {
                    None
                }
            };
            drop(dropped);
            Ok(self.running.lock().expect("running lock").clone())
        }

        fn profile_info(
            &self,
            profile: &str,
        ) -> Result<Option<effigy_containers::exec::ColimaProfileInfo>, RunnerError> {
            Ok(self
                .profile_info
                .lock()
                .expect("profile info lock")
                .get(profile)
                .cloned())
        }

        fn list_containers(&self, profile: &str) -> Result<Vec<ContainerRow>, RunnerError> {
            self.list_containers_calls
                .lock()
                .expect("list containers calls lock")
                .push(profile.to_owned());
            let dropped = self
                .drop_on_list_containers
                .lock()
                .expect("drop_on_list_containers lock")
                .take();
            drop(dropped);
            Ok(self
                .containers
                .lock()
                .expect("containers lock")
                .get(profile)
                .map(|rows| {
                    rows.iter()
                        .map(|row| ContainerRow {
                            name: row.name.clone(),
                            project: row.project.clone(),
                            effigy_project: row.effigy_project.clone(),
                            checkout: row.checkout.clone(),
                            repo_root: row.repo_root.clone(),
                            scope: row.scope.clone(),
                            managed: row.managed,
                            barge_lease: row.barge_lease.clone(),
                        })
                        .collect()
                })
                .unwrap_or_default())
        }

        fn teardown_project(
            &self,
            profile: &str,
            project: &str,
            remove_volumes: bool,
        ) -> Result<RetireOutcome, RunnerError> {
            self.teardown_calls
                .lock()
                .expect("teardown calls lock")
                .push(TeardownCall {
                    profile: profile.to_owned(),
                    project: project.to_owned(),
                    remove_volumes,
                });
            let configured = self
                .teardown_results
                .lock()
                .expect("teardown results lock")
                .get(&(profile.to_owned(), project.to_owned()))
                .cloned();
            match configured {
                Some(Ok(outcome)) => Ok(outcome),
                Some(Err(message)) => Err(RunnerError::task_invocation(message)),
                None => Ok(RetireOutcome::default()),
            }
        }
    }

    fn worker_request(
        profile: &str,
        project: &str,
        checkout: &Path,
        hold: bool,
    ) -> ContainerLeaseRequest {
        let canonical = std::fs::canonicalize(checkout).unwrap_or_else(|_| checkout.to_path_buf());
        ContainerLeaseRequest {
            profile: profile.to_owned(),
            project: project.to_owned(),
            owner: ContainerOwner::Checkout(canonical),
            class: ContainerClass::Worker,
            hold,
            wait: None,
        }
    }

    fn ok_outcome(profile: &str, name: &str) -> RetireOutcome {
        RetireOutcome {
            removed: vec![OwnedResource {
                kind: ResourceKind::Container,
                name: name.to_owned(),
                profile: profile.to_owned(),
                persist: false,
            }],
            ..RetireOutcome::default()
        }
    }

    #[test]
    fn not_managed_passes_through_when_profiles_missing_or_profile_undeclared() {
        let fixture = BargeFixture::new();
        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        let checkout = fixture._temp.path().join("repo");
        std::fs::create_dir_all(&checkout).expect("mkdir checkout");
        let req = worker_request("effigy", "demo-web", &checkout, false);

        // Missing container-profiles.json -> NotManaged.
        let outcome = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &req,
            Duration::from_secs(1),
            Duration::from_millis(25),
        )
        .expect("missing container-profiles.json passes through");
        assert!(matches!(outcome, LeaseAcquireOutcome::NotManaged));

        // Undeclared profile -> NotManaged.
        fixture.declare_profiles(&[("effigy-release", 1)]);
        let outcome = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &req,
            Duration::from_secs(1),
            Duration::from_millis(25),
        )
        .expect("undeclared profile passes through");
        assert!(matches!(outcome, LeaseAcquireOutcome::NotManaged));

        // Absent host Barge account -> NotManaged.
        let outcome = acquire_container_lease_with(
            None,
            &runtime,
            &req,
            Duration::from_secs(1),
            Duration::from_millis(25),
        )
        .expect("absent barge passes through");
        assert!(matches!(outcome, LeaseAcquireOutcome::NotManaged));
    }

    #[test]
    fn sweep_handles_owner_ended_and_hold_released_with_exact_volume_policy() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 4)]);

        let gone_checkout = fixture._temp.path().join("deleted-wt");
        std::fs::create_dir_all(&gone_checkout).expect("mkdir gone");
        let live_checkout = fixture._temp.path().join("live-wt");
        std::fs::create_dir_all(&live_checkout).expect("mkdir live");

        // 1. OwnerEnded -> remove_volumes: true
        let owner_ended_req = worker_request("effigy", "proj-gone", &gone_checkout, false);
        let owner_lease = match fixture
            .barge
            .container_lease(&owner_ended_req)
            .expect("lease owner_ended")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected lease for proj-gone"),
        };
        let owner_lease_id = owner_lease.id().to_owned();
        drop(owner_lease);
        std::fs::remove_dir_all(&gone_checkout).expect("remove gone checkout");

        // 2. HoldReleased -> remove_volumes: false
        let hold_req = worker_request("effigy", "proj-held", &live_checkout, true);
        let held_lease = match fixture
            .barge
            .container_lease(&hold_req)
            .expect("lease held")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected lease for proj-held"),
        };
        let held_lease_id = held_lease.id().to_owned();
        drop(held_lease);

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_teardown_result(
            "effigy",
            "proj-gone",
            Ok(ok_outcome("effigy", "proj-gone-app-1")),
        );
        runtime.set_teardown_result(
            "effigy",
            "proj-held",
            Ok(ok_outcome("effigy", "proj-held-app-1")),
        );

        let report =
            sweep_profile_leases_with(Some(&fixture.barge), &runtime, "effigy").expect("sweep ok");
        assert!(report.ok());
        assert_eq!(report.returned_leases.len(), 2);

        let calls = runtime.teardown_calls();
        assert_eq!(calls.len(), 2);
        let gone_call = calls
            .iter()
            .find(|call| call.project == "proj-gone")
            .expect("proj-gone teardown");
        assert_eq!(gone_call.profile, "effigy");
        assert!(gone_call.remove_volumes);
        let held_call = calls
            .iter()
            .find(|call| call.project == "proj-held")
            .expect("proj-held teardown");
        assert_eq!(held_call.profile, "effigy");
        assert!(!held_call.remove_volumes);

        assert!(fixture.barge.container_status().expect("status").is_empty());
        assert!(report
            .returned_leases
            .iter()
            .any(|entry| entry.id == owner_lease_id && entry.reason == "owner_ended"));
        assert!(report
            .returned_leases
            .iter()
            .any(|entry| entry.id == held_lease_id && entry.reason == "hold_released"));
    }

    #[test]
    fn unconfirmed_owner_ended_checkout_is_retained_during_sweep_and_acquire_wait() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 1)]);

        let missing_parent = fixture._temp.path().join("unmounted-volume");
        let owner_checkout = missing_parent.join("worktrees").join("owner-wt");
        std::fs::create_dir_all(&owner_checkout).expect("create owner checkout");

        let owner = match fixture
            .barge
            .container_lease(&worker_request(
                "effigy",
                "proj-unmounted",
                &owner_checkout,
                false,
            ))
            .expect("owner lease")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected owner lease"),
        };
        let owner_id = owner.id().to_owned();
        drop(owner);

        std::fs::remove_dir_all(&missing_parent).expect("simulate unmounted volume");

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        let report =
            sweep_profile_leases_with(Some(&fixture.barge), &runtime, "effigy").expect("sweep");
        let calls = runtime.teardown_calls();
        assert!(calls.is_empty());
        assert!(report.returned_leases.is_empty());
        let remaining = fixture.barge.container_status().expect("status");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, owner_id);

        // A full pool wait should use one full runtime discovery only. The
        // subsequent ended-only slices ignore this unconfirmed owner lease.
        let wait_checkout = fixture._temp.path().join("waiter-wt");
        std::fs::create_dir_all(&wait_checkout).expect("create waiter checkout");
        let request = worker_request("effigy", "proj-waiter", &wait_checkout, false);
        let wait_runtime = FakeLeaseRuntime::new(&["effigy"]);
        let result = acquire_container_lease_with(
            Some(&fixture.barge),
            &wait_runtime,
            &request,
            Duration::from_millis(30),
            Duration::from_millis(5),
        );
        assert!(result.is_err(), "unreturned lease keeps the pool full");
        assert_eq!(wait_runtime.running_profiles_count(), 1);
        assert!(wait_runtime.teardown_calls().is_empty());
        let remaining = fixture.barge.container_status().expect("status");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, owner_id);
    }

    #[test]
    fn sweep_retains_lease_when_teardown_fails() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 4)]);
        let checkout = fixture._temp.path().join("wt-fail");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        let req = worker_request("effigy", "proj-fail", &checkout, true);
        let lease = match fixture.barge.container_lease(&req).expect("lease") {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected lease"),
        };
        let lease_id = lease.id().to_owned();
        drop(lease);

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        let partial_failure = RetireOutcome {
            failed: vec![FailedResource {
                resource: OwnedResource {
                    kind: ResourceKind::Container,
                    name: "proj-fail-app-1".to_owned(),
                    profile: "effigy".to_owned(),
                    persist: false,
                },
                error: "nerdctl rm timed out".to_owned(),
            }],
            ..RetireOutcome::default()
        };
        runtime.set_teardown_result("effigy", "proj-fail", Ok(partial_failure));

        let report =
            sweep_profile_leases_with(Some(&fixture.barge), &runtime, "effigy").expect("sweep");
        assert!(!report.ok());
        assert!(report.returned_leases.is_empty());
        assert_eq!(report.retained_failures.len(), 1);
        assert_eq!(report.retained_failures[0].lease_id, lease_id);

        // Lease must still exist in Barge for retry.
        let remaining = fixture.barge.container_status().expect("status");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, lease_id);

        // Retry after fixing teardown succeeds and returns the lease.
        runtime.set_teardown_result(
            "effigy",
            "proj-fail",
            Ok(ok_outcome("effigy", "proj-fail-app-1")),
        );
        let retry_report =
            sweep_profile_leases_with(Some(&fixture.barge), &runtime, "effigy").expect("retry");
        assert!(retry_report.ok());
        assert_eq!(retry_report.returned_leases.len(), 1);
        assert!(fixture.barge.container_status().expect("status").is_empty());
    }

    #[test]
    fn sweep_tears_down_orphan_barge_lease_containers() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 4)]);

        let gone_checkout = fixture._temp.path().join("orphan-gone");
        let live_checkout = fixture._temp.path().join("orphan-live");
        std::fs::create_dir_all(&live_checkout).expect("mkdir live");

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_containers(
            "effigy",
            vec![
                ContainerRow {
                    name: "orphan-gone-app-1".to_owned(),
                    project: Some("orphan-gone-proj".to_owned()),
                    effigy_project: Some("orphan-gone-proj".to_owned()),
                    checkout: Some(gone_checkout.display().to_string()),
                    repo_root: None,
                    scope: None,
                    managed: true,
                    barge_lease: Some("dead-lease-1".to_owned()),
                },
                ContainerRow {
                    name: "orphan-live-app-1".to_owned(),
                    project: Some("orphan-live-proj".to_owned()),
                    effigy_project: Some("orphan-live-proj".to_owned()),
                    checkout: Some(live_checkout.display().to_string()),
                    repo_root: None,
                    scope: None,
                    managed: true,
                    barge_lease: Some("dead-lease-2".to_owned()),
                },
            ],
        );

        let report =
            sweep_all_running_profiles_with(Some(&fixture.barge), &runtime).expect("global sweep");
        assert!(report.ok());
        assert_eq!(report.orphans_torn_down.len(), 2);

        let calls = runtime.teardown_calls();
        let gone_call = calls
            .iter()
            .find(|c| c.project == "orphan-gone-proj")
            .expect("gone orphan teardown");
        assert!(gone_call.remove_volumes);
        let live_call = calls
            .iter()
            .find(|c| c.project == "orphan-live-proj")
            .expect("live orphan teardown");
        assert!(!live_call.remove_volumes);
    }

    #[test]
    fn full_wait_loop_sweeps_newly_ended_lease_and_times_out_cleanly() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 1)]);
        let checkout = fixture._temp.path().join("wt-wait");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        let first_req = worker_request("effigy", "proj-first", &checkout, true);
        let first_lease = match fixture
            .barge
            .container_lease(&first_req)
            .expect("first lease")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected first lease"),
        };

        let second_req = worker_request("effigy", "proj-second", &checkout, false);
        let runtime = FakeLeaseRuntime::new(&["effigy"]);

        // 1. Timeout when first_lease stays held.
        let timeout_err = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &second_req,
            Duration::from_millis(60),
            Duration::from_millis(20),
        )
        .expect_err("full pool times out cleanly");
        let msg = timeout_err.to_string();
        assert!(msg.contains("effigy"), "missing profile: {msg}");
        assert!(msg.contains("1/1"), "missing slots: {msg}");
        assert!(
            msg.contains("effigy container prune"),
            "missing prune hint: {msg}"
        );

        // 2. While waiting, first_lease drops its hold; sweep reclaims it and second_req succeeds.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(45));
                drop(first_lease);
            });
            let acquired = acquire_container_lease_with(
                Some(&fixture.barge),
                &runtime,
                &second_req,
                Duration::from_secs(2),
                Duration::from_millis(30),
            )
            .expect("wait loop reclaims newly ended lease");
            assert!(matches!(
                acquired,
                LeaseAcquireOutcome::Leased(ref lease) if lease.project() == "proj-second"
            ));
        });
    }

    #[test]
    fn return_lease_for_project_returns_matching_lease_idempotently() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 2)]);
        let checkout = fixture._temp.path().join("wt-return");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        let req = worker_request("effigy", "proj-return", &checkout, false);
        let _lease = match fixture.barge.container_lease(&req).expect("lease") {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected lease"),
        };

        assert!(
            return_lease_for_project_with(Some(&fixture.barge), "effigy", "proj-return")
                .expect("first return")
        );
        assert!(
            !return_lease_for_project_with(Some(&fixture.barge), "effigy", "proj-return")
                .expect("second return is idempotent no-op")
        );
        assert!(
            !return_lease_for_project_with(None, "effigy", "proj-return")
                .expect("unmanaged is no-op")
        );
    }

    #[test]
    fn class_resolution_distinguishes_interactive_and_worker() {
        assert_eq!(
            resolve_container_class(ContainerClassContext {
                profile: "effigy",
                is_worktree: false,
                is_ephemeral: false,
                is_ci: false,
                is_detached_worker: false,
                is_release_builder: false,
            }),
            ContainerClass::Interactive
        );
        for ctx in [
            ContainerClassContext {
                profile: "effigy",
                is_worktree: true,
                is_ephemeral: false,
                is_ci: false,
                is_detached_worker: false,
                is_release_builder: false,
            },
            ContainerClassContext {
                profile: "effigy",
                is_worktree: false,
                is_ephemeral: true,
                is_ci: false,
                is_detached_worker: false,
                is_release_builder: false,
            },
            ContainerClassContext {
                profile: "effigy",
                is_worktree: false,
                is_ephemeral: false,
                is_ci: true,
                is_detached_worker: false,
                is_release_builder: false,
            },
            ContainerClassContext {
                profile: "effigy",
                is_worktree: false,
                is_ephemeral: false,
                is_ci: false,
                is_detached_worker: true,
                is_release_builder: false,
            },
            ContainerClassContext {
                profile: "effigy-release",
                is_worktree: false,
                is_ephemeral: false,
                is_ci: false,
                is_detached_worker: false,
                is_release_builder: false,
            },
        ] {
            assert_eq!(resolve_container_class(ctx), ContainerClass::Worker);
        }
    }

    #[test]
    fn prune_command_renders_stable_json_schema() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 4)]);
        let runtime = FakeLeaseRuntime::new(&["effigy"]);

        let rendered =
            run_container_prune_command_with(Some(&fixture.barge), &runtime, Some("effigy"), true)
                .expect("prune json");
        let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("valid json");
        assert_eq!(parsed["schema"], "effigy.container.prune.v1");
        assert_eq!(parsed["schema_version"], 1);
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["profile"], "effigy");
        assert_eq!(parsed["profiles_swept"], json!(["effigy"]));
    }

    #[test]
    fn relative_checkout_fallback_uses_invocation_cwd() {
        let invocation_cwd = tempfile::tempdir().expect("tempdir");
        let relative = Path::new(invocation_cwd.path().file_name().expect("tempdir basename"))
            .join("missing-checkout");

        assert_eq!(
            canonical_or_absolute(&relative, invocation_cwd.path()).expect("resolve relative"),
            invocation_cwd.path().join(relative)
        );
    }

    #[test]
    fn explicit_docker_profile_prune_errors_while_global_prune_skips_it() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("default", 4), ("effigy", 4)]);
        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_profile_info("default", "Running", "docker");

        let error = run_container_prune_command_with(
            Some(&fixture.barge),
            &runtime,
            Some("default"),
            false,
        )
        .expect_err("an explicit Docker profile cannot be pruned through nerdctl");
        assert!(error.to_string().contains("uses the `docker` runtime"));
        assert!(error.to_string().contains("requires a containerd profile"));
        assert_eq!(runtime.running_profiles_count(), 0);

        let output = run_container_prune_command_with(Some(&fixture.barge), &runtime, None, true)
            .expect("global prune skips non-containerd profiles");
        let parsed: serde_json::Value = serde_json::from_str(&output).expect("valid json");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["profiles_swept"], json!(["effigy"]));
        assert_eq!(runtime.list_containers_count(), 1);
    }

    #[test]
    fn resolve_container_owner_matches_worktree_lease_and_falls_back_to_checkout() {
        let temp = tempfile::tempdir().expect("tempdir");
        let state_dir = temp.path().join("barge-state");
        let mount = temp.path().join("builds-vol");
        std::fs::create_dir_all(&mount).expect("mkdir mount");
        let os = Arc::new(FakeOs::with_volume(
            &mount,
            "11111111-1111-1111-1111-111111111111",
            100 * 1024 * 1024 * 1024,
        ));
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let barge = Barge::open_with(&state_dir, os, clock).expect("open barge");

        barge
            .register_volume(
                barge::VolumeRegistration::new("Builds", mount.clone())
                    .uuid(Some("11111111-1111-1111-1111-111111111111"))
                    .reserve_bytes(0)
                    .floor_bytes(0),
            )
            .expect("register volume");
        barge
            .set_layout(
                barge::Class::Worktrees,
                barge::Placement {
                    volume: "Builds".to_owned(),
                    path: "worktrees".to_owned(),
                    absent: barge::Absent::Fail,
                },
            )
            .expect("set layout");

        let origin = temp.path().join("origin");
        std::fs::create_dir_all(&origin).expect("mkdir origin");
        let run_git = |args: &[&str]| -> String {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&origin)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()
                .expect("run git");
            assert!(output.status.success(), "git failed");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        run_git(&["init", "--quiet", "-b", "main"]);
        std::fs::write(origin.join("README.md"), "ok\n").expect("write readme");
        run_git(&["add", "-A"]);
        run_git(&["commit", "--quiet", "-m", "base"]);
        let base = run_git(&["rev-parse", "HEAD"]);

        let canonical_origin = std::fs::canonicalize(&origin).expect("canonical origin");
        let repo_id = canonical_origin.to_string_lossy().to_ascii_lowercase();
        std::fs::write(
            state_dir.join("worktree-pools.json"),
            json!({
                "schema": barge::worktree::POOLS_SCHEMA,
                "pools": [{
                    "repo": repo_id,
                    "origin": canonical_origin.to_string_lossy(),
                    "warm": 1,
                    "max": 2
                }]
            })
            .to_string(),
        )
        .expect("write pools");

        let wt_lease = barge
            .worktree_lease(
                barge::worktree::LeaseRequest {
                    repo: canonical_origin.to_string_lossy().into_owned(),
                    base,
                    base_name: Some("main".to_owned()),
                    branch: "task/owner-test".to_owned(),
                    request: "req-owner-1".to_owned(),
                    label: None,
                },
                Duration::ZERO,
            )
            .expect("lease worktree");

        let wt_owner = resolve_container_owner(&barge, Path::new(&wt_lease.path), temp.path())
            .expect("resolve wt owner");
        assert_eq!(
            wt_owner,
            ContainerOwner::Worktree(wt_lease.lease_id.clone())
        );

        let plain_checkout = temp.path().join("plain-checkout");
        std::fs::create_dir_all(&plain_checkout).expect("mkdir plain");
        let plain_owner = resolve_container_owner(&barge, &plain_checkout, temp.path())
            .expect("resolve plain owner");
        assert_eq!(
            plain_owner,
            ContainerOwner::Checkout(std::fs::canonicalize(&plain_checkout).expect("canonical"))
        );
    }

    #[test]
    fn sweep_skips_orphan_when_live_lease_holds_same_profile_and_project() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 4)]);
        let checkout = fixture._temp.path().join("shared-checkout");
        std::fs::create_dir_all(&checkout).expect("mkdir checkout");

        let live_req = worker_request("effigy", "proj-shared", &checkout, true);
        let live_lease = match fixture
            .barge
            .container_lease(&live_req)
            .expect("lease live")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected live lease"),
        };
        let live_id = live_lease.id().to_owned();

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_containers(
            "effigy",
            vec![
                ContainerRow {
                    name: "proj-shared-stale-1".to_owned(),
                    project: Some("proj-shared".to_owned()),
                    effigy_project: Some("proj-shared".to_owned()),
                    checkout: Some(checkout.display().to_string()),
                    repo_root: None,
                    scope: None,
                    managed: true,
                    barge_lease: Some("stale-returned-lease".to_owned()),
                },
                ContainerRow {
                    name: "proj-shared-live-1".to_owned(),
                    project: Some("proj-shared".to_owned()),
                    effigy_project: Some("proj-shared".to_owned()),
                    checkout: Some(checkout.display().to_string()),
                    repo_root: None,
                    scope: None,
                    managed: true,
                    barge_lease: Some(live_id.clone()),
                },
            ],
        );

        let report =
            sweep_profile_leases_with(Some(&fixture.barge), &runtime, "effigy").expect("sweep");
        assert!(report.ok());
        assert!(runtime.teardown_calls().is_empty());
        assert!(report.orphans_torn_down.is_empty());
        assert_eq!(report.skipped_orphans.len(), 1);
        assert_eq!(report.skipped_orphans[0].lease_id, "stale-returned-lease");
        assert_eq!(report.skipped_orphans[0].held_by_lease_id, live_id);
        assert_eq!(report.skipped_orphans[0].project, "proj-shared");

        let human = render_prune_human(&report, Some("effigy"));
        assert!(human.contains("skipped orphan"), "{human}");
        assert!(human.contains("proj-shared"), "{human}");

        drop(live_lease);
    }

    #[test]
    fn sweep_is_a_no_op_without_barge_and_does_not_tear_down_orphans() {
        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_containers(
            "effigy",
            vec![ContainerRow {
                name: "some-app-1".to_owned(),
                project: Some("some-proj".to_owned()),
                effigy_project: Some("some-proj".to_owned()),
                checkout: Some("/tmp/nonexistent-owner".to_owned()),
                repo_root: None,
                scope: None,
                managed: true,
                barge_lease: Some("foreign-lease-id".to_owned()),
            }],
        );

        let profile_report =
            sweep_profile_leases_with(None, &runtime, "effigy").expect("profile sweep");
        assert!(!profile_report.barge_managed);
        assert!(profile_report.ok());
        assert!(profile_report.orphans_torn_down.is_empty());
        assert!(runtime.teardown_calls().is_empty());

        let global_report = sweep_all_running_profiles_with(None, &runtime).expect("global sweep");
        assert!(!global_report.barge_managed);
        assert!(global_report.ok());
        assert!(global_report.orphans_torn_down.is_empty());
        assert!(runtime.teardown_calls().is_empty());
    }

    #[test]
    fn open_host_barge_and_sweep_surface_unknown_state_and_io_errors() {
        assert!(
            classify_open_barge_result(Err(barge::Error::not_found("missing")))
                .expect("not_found is unmanaged")
                .is_none()
        );
        assert!(
            classify_open_barge_result(Err(barge::Error::unsupported("unsupported")))
                .expect("unsupported is unmanaged")
                .is_none()
        );
        assert!(
            classify_open_barge_result(Err(barge::Error::unknown_state("corrupt state"))).is_err()
        );
        assert!(
            classify_open_barge_result(Err(barge::Error::io_message("permission denied"))).is_err()
        );

        let fixture = BargeFixture::new();
        let leases_dir = fixture.state_dir.join("container-leases");
        std::fs::create_dir_all(&leases_dir).expect("mkdir leases");
        std::fs::write(leases_dir.join("corrupt.json"), "{not valid json").expect("write corrupt");

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_containers(
            "effigy",
            vec![ContainerRow {
                name: "orphan-app-1".to_owned(),
                project: Some("orphan-proj".to_owned()),
                effigy_project: Some("orphan-proj".to_owned()),
                checkout: Some("/tmp/some-checkout".to_owned()),
                repo_root: None,
                scope: None,
                managed: true,
                barge_lease: Some("any-lease".to_owned()),
            }],
        );

        let err = sweep_profile_leases_with(Some(&fixture.barge), &runtime, "effigy")
            .expect_err("corrupt barge state must error");
        assert!(!err.to_string().is_empty());
        assert!(
            runtime.teardown_calls().is_empty(),
            "unreadable barge state must never trigger orphan teardown"
        );
    }

    #[test]
    fn missing_parent_or_unmounted_volume_keeps_volumes_on_orphan_teardown() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 4)]);

        let missing_parent_checkout = fixture
            ._temp
            .path()
            .join("missing-parent")
            .join("wt-1")
            .join("checkout");
        let unmounted_vol_checkout = Path::new("/Volumes/UnmountedDrive/worktrees/wt-1/checkout");
        let mount_root = Path::new("/Volumes/UnmountedDrive");

        assert!(!is_checkout_confirmed_gone(Some(
            &missing_parent_checkout.display().to_string()
        )));
        assert!(!is_checkout_confirmed_gone(Some(
            &unmounted_vol_checkout.display().to_string()
        )));
        assert!(!is_checkout_confirmed_gone(Some(
            &mount_root.display().to_string()
        )));

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_containers(
            "effigy",
            vec![ContainerRow {
                name: "unmounted-app-1".to_owned(),
                project: Some("unmounted-proj".to_owned()),
                effigy_project: Some("unmounted-proj".to_owned()),
                checkout: Some(missing_parent_checkout.display().to_string()),
                repo_root: None,
                scope: None,
                managed: true,
                barge_lease: Some("dead-lease-missing-parent".to_owned()),
            }],
        );

        let report =
            sweep_profile_leases_with(Some(&fixture.barge), &runtime, "effigy").expect("sweep");
        assert!(report.ok());
        assert_eq!(report.orphans_torn_down.len(), 1);
        let calls = runtime.teardown_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].project, "unmounted-proj");
        assert!(!calls[0].remove_volumes, "missing parent must keep volumes");
    }

    #[test]
    fn acquire_timeout_refusal_surfaces_sweep_failures() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 1)]);
        let checkout = fixture._temp.path().join("wt-sweep-fail");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        // Occupy slot 1 with an ended lease whose teardown fails.
        let ended_req = worker_request("effigy", "proj-stuck", &checkout, true);
        let ended_lease = match fixture.barge.container_lease(&ended_req).expect("lease") {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected lease"),
        };
        drop(ended_lease);

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_teardown_result(
            "effigy",
            "proj-stuck",
            Err("colima nerdctl rm timed out".to_owned()),
        );

        let second_req = worker_request("effigy", "proj-next", &checkout, false);
        let err = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &second_req,
            Duration::from_millis(40),
            Duration::from_millis(20),
        )
        .expect_err("full pool times out");
        let msg = err.to_string();
        assert!(msg.contains("effigy/proj-stuck"), "{msg}");
        assert!(msg.contains("colima nerdctl rm timed out"), "{msg}");
        assert!(msg.contains("effigy container prune"), "{msg}");
    }

    #[test]
    fn fast_path_free_slot_makes_zero_colima_calls_when_no_ended_leases() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 4)]);
        let checkout = fixture._temp.path().join("wt-fast");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        // Occupy one slot with a live active lease (not ended).
        let active_req = worker_request("effigy", "proj-active", &checkout, true);
        let _active_lease = match fixture.barge.container_lease(&active_req).expect("lease") {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected active lease"),
        };

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        let next_req = worker_request("effigy", "proj-fast", &checkout, true);
        let outcome = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &next_req,
            Duration::from_secs(1),
            Duration::from_millis(25),
        )
        .expect("acquire free slot");
        assert!(matches!(
            outcome,
            LeaseAcquireOutcome::Leased(ref lease) if lease.project() == "proj-fast"
        ));
        assert_eq!(runtime.running_profiles_count(), 0);
        assert_eq!(runtime.list_containers_count(), 0);
        assert!(runtime.teardown_calls().is_empty());
    }

    #[test]
    fn repeated_full_wait_slices_run_at_most_one_orphan_scan_when_no_leases_ended() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 1)]);
        let checkout = fixture._temp.path().join("wt-full-slices");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        let held_req = worker_request("effigy", "proj-held", &checkout, true);
        let _held_lease = match fixture.barge.container_lease(&held_req).expect("lease") {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected held lease"),
        };

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        let second_req = worker_request("effigy", "proj-waiter", &checkout, false);
        let err = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &second_req,
            Duration::from_millis(95),
            Duration::from_millis(20),
        )
        .expect_err("full pool times out across multiple slices");
        assert!(err.to_string().contains("1/1"), "{err}");
        assert_eq!(runtime.running_profiles_count(), 1);
        assert_eq!(runtime.list_containers_count(), 1);
        assert!(runtime.teardown_calls().is_empty());

        // Direct ended-only sweep also makes zero Colima calls with no ended leases.
        let ended_only = sweep_ended_profile_leases_with(Some(&fixture.barge), &runtime, "effigy")
            .expect("ended-only sweep");
        assert!(ended_only.barge_managed);
        assert_eq!(runtime.running_profiles_count(), 1);
        assert_eq!(runtime.list_containers_count(), 1);
    }

    #[test]
    fn newly_ended_lease_mid_wait_is_detected_torn_down_and_reclaimed_without_rescan() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 1)]);
        let checkout = fixture._temp.path().join("wt-mid-wait");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        let first_req = worker_request("effigy", "proj-first", &checkout, true);
        let first_lease = match fixture.barge.container_lease(&first_req).expect("lease") {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected first lease"),
        };

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_teardown_result(
            "effigy",
            "proj-first",
            Ok(ok_outcome("effigy", "proj-first-app-1")),
        );
        // Release the held lease only after the first Full slice's orphan scan runs,
        // so the second (EndedOnly) slice observes the newly ended lease deterministically.
        runtime.drop_lease_on_list_containers(first_lease);
        let second_req = worker_request("effigy", "proj-second", &checkout, false);

        let acquired = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &second_req,
            Duration::from_secs(2),
            Duration::from_millis(25),
        )
        .expect("wait loop reclaims newly ended lease");
        assert!(matches!(
            acquired,
            LeaseAcquireOutcome::Leased(ref lease) if lease.project() == "proj-second"
        ));

        // First Full slice ran 1 orphan scan; subsequent ended-only slice tore down
        // the newly ended lease without running another list_containers scan.
        assert_eq!(runtime.list_containers_count(), 1);
        assert_eq!(runtime.running_profiles_count(), 2);
        let teardowns = runtime.teardown_calls();
        assert_eq!(teardowns.len(), 1);
        assert_eq!(teardowns[0].profile, "effigy");
        assert_eq!(teardowns[0].project, "proj-first");
        assert!(!teardowns[0].remove_volumes);
    }

    #[test]
    fn contended_sweep_lock_causes_acquire_to_skip_sweeps_without_blocking_or_calling_colima() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 2)]);
        let checkout = fixture._temp.path().join("wt-contended");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        // Create an ended lease on `effigy` so EndedOnly wants to sweep.
        let ended_req = worker_request("effigy", "proj-ended", &checkout, true);
        let ended_lease = match fixture.barge.container_lease(&ended_req).expect("lease") {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected ended lease"),
        };
        drop(ended_lease);

        // Hold the profile sweep lock externally.
        let held_lock =
            acquire_profile_sweep_lock(&fixture.state_dir, "effigy", SweepLockMode::Blocking)
                .expect("acquire external sweep lock")
                .expect("lock held");

        // 1. With a free slot available, acquire skips the contended pre-loop sweep
        // and still acquires its slot with 0 Colima calls.
        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        let free_req = worker_request("effigy", "proj-free", &checkout, true);
        let acquired = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &free_req,
            Duration::from_millis(40),
            Duration::from_millis(15),
        )
        .expect("contended sweep lock does not block or error");
        assert!(matches!(
            acquired,
            LeaseAcquireOutcome::Leased(ref lease) if lease.project() == "proj-free"
        ));
        assert_eq!(runtime.running_profiles_count(), 0);
        assert_eq!(runtime.list_containers_count(), 0);
        assert!(runtime.teardown_calls().is_empty());

        // 2. Now the pool is full (2/2: proj-ended + proj-free); wait loop also skips
        // both Full and EndedOnly sweeps while the lock is held, with 0 Colima calls.
        let full_req = worker_request("effigy", "proj-blocked", &checkout, false);
        let err = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &full_req,
            Duration::from_millis(45),
            Duration::from_millis(15),
        )
        .expect_err("full pool times out cleanly while sweep lock is held");
        assert!(err.to_string().contains("2/2"), "{err}");
        assert_eq!(runtime.running_profiles_count(), 0);
        assert_eq!(runtime.list_containers_count(), 0);
        assert!(runtime.teardown_calls().is_empty());

        // Verify Barge itself ignores `.effigy-sweep-locks` cleanly.
        assert_eq!(
            fixture.barge.container_status().expect("status").len(),
            2,
            "Barge container_status must ignore .effigy-sweep-locks"
        );
        drop(held_lock);
    }

    #[test]
    fn prune_waits_for_held_sweep_lock_and_rereads_status_before_full_sweep() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 4)]);
        let checkout = fixture._temp.path().join("wt-prune-lock");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        // Lease 1: will be returned by the active lock holder before releasing the lock.
        let already_handled_req = worker_request("effigy", "proj-already-handled", &checkout, true);
        let already_handled_lease = match fixture
            .barge
            .container_lease(&already_handled_req)
            .expect("lease 1")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected lease 1"),
        };
        let already_handled_id = already_handled_lease.id().to_owned();
        drop(already_handled_lease);

        // Lease 2: remains ended when prune acquires the lock.
        let still_ended_req = worker_request("effigy", "proj-still-ended", &checkout, true);
        let still_ended_lease = match fixture
            .barge
            .container_lease(&still_ended_req)
            .expect("lease 2")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected lease 2"),
        };
        drop(still_ended_lease);

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_teardown_result(
            "effigy",
            "proj-still-ended",
            Ok(ok_outcome("effigy", "proj-still-ended-app-1")),
        );
        runtime.set_containers(
            "effigy",
            vec![ContainerRow {
                name: "orphan-app-1".to_owned(),
                project: Some("orphan-proj".to_owned()),
                effigy_project: Some("orphan-proj".to_owned()),
                checkout: Some(checkout.display().to_string()),
                repo_root: None,
                scope: None,
                managed: true,
                barge_lease: Some("orphan-lease-id".to_owned()),
            }],
        );
        runtime.set_teardown_result(
            "effigy",
            "orphan-proj",
            Ok(ok_outcome("effigy", "orphan-app-1")),
        );

        let held_lock =
            acquire_profile_sweep_lock(&fixture.state_dir, "effigy", SweepLockMode::Blocking)
                .expect("acquire external sweep lock")
                .expect("lock held");

        let rendered = std::thread::scope(|scope| {
            let handle = scope.spawn(|| {
                run_container_prune_command_with(
                    Some(&fixture.barge),
                    &runtime,
                    Some("effigy"),
                    true,
                )
            });
            std::thread::sleep(Duration::from_millis(50));
            // Prune must wait on the held lock and not touch Colima yet.
            assert_eq!(runtime.running_profiles_count(), 0);
            assert_eq!(runtime.list_containers_count(), 0);
            assert!(runtime.teardown_calls().is_empty());

            // Simulate the first sweeper finishing lease 1 before releasing the lock.
            fixture
                .barge
                .container_return(&already_handled_id)
                .expect("return lease 1");
            drop(held_lock);

            handle
                .join()
                .expect("prune thread")
                .expect("prune json output")
        });

        let parsed: serde_json::Value = serde_json::from_str(&rendered).expect("valid json");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["returned_leases"].as_array().map(Vec::len), Some(1));
        assert_eq!(parsed["returned_leases"][0]["project"], "proj-still-ended");
        assert_eq!(
            parsed["orphans_torn_down"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(parsed["orphans_torn_down"][0]["project"], "orphan-proj");

        let teardowns = runtime.teardown_calls();
        assert_eq!(teardowns.len(), 2);
        assert!(
            !teardowns
                .iter()
                .any(|c| c.project == "proj-already-handled"),
            "prune must re-read container_status after acquiring lock and skip returned leases"
        );
        assert_eq!(runtime.running_profiles_count(), 1);
        assert_eq!(runtime.list_containers_count(), 1);
    }

    #[test]
    fn full_error_and_wait_notice_name_worktree_and_checkout_holders_and_handle_status_errors() {
        let temp = tempfile::tempdir().expect("tempdir");
        let state_dir = temp.path().join("barge-state");
        let mount = temp.path().join("builds-vol");
        std::fs::create_dir_all(&mount).expect("mkdir mount");
        let os = Arc::new(FakeOs::with_volume(
            &mount,
            "11111111-1111-1111-1111-111111111111",
            100 * 1024 * 1024 * 1024,
        ));
        let clock = Arc::new(ManualClock::new(1_700_000_000_000));
        let barge = Barge::open_with(&state_dir, os, clock).expect("open barge");

        barge
            .register_volume(
                barge::VolumeRegistration::new("Builds", mount.clone())
                    .uuid(Some("11111111-1111-1111-1111-111111111111"))
                    .reserve_bytes(0)
                    .floor_bytes(0),
            )
            .expect("register volume");
        barge
            .set_layout(
                barge::Class::Worktrees,
                barge::Placement {
                    volume: "Builds".to_owned(),
                    path: "worktrees".to_owned(),
                    absent: barge::Absent::Fail,
                },
            )
            .expect("set layout");

        let origin = temp.path().join("origin");
        std::fs::create_dir_all(&origin).expect("mkdir origin");
        let run_git = |args: &[&str]| -> String {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&origin)
                .args(args)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
                .output()
                .expect("run git");
            assert!(output.status.success(), "git failed");
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        run_git(&["init", "--quiet", "-b", "main"]);
        std::fs::write(origin.join("README.md"), "ok\n").expect("write readme");
        run_git(&["add", "-A"]);
        run_git(&["commit", "--quiet", "-m", "base"]);
        let base = run_git(&["rev-parse", "HEAD"]);
        let canonical_origin = std::fs::canonicalize(&origin).expect("canonical origin");
        let repo_id = canonical_origin.to_string_lossy().to_ascii_lowercase();
        std::fs::write(
            state_dir.join("worktree-pools.json"),
            json!({
                "schema": barge::worktree::POOLS_SCHEMA,
                "pools": [{
                    "repo": repo_id,
                    "origin": canonical_origin.to_string_lossy(),
                    "warm": 1,
                    "max": 2
                }]
            })
            .to_string(),
        )
        .expect("write pools");
        std::fs::write(
            state_dir.join("container-profiles.json"),
            json!({ "profiles": [{ "name": "effigy", "max": 3 }] }).to_string(),
        )
        .expect("write container-profiles.json");

        let wt_lease = barge
            .worktree_lease(
                barge::worktree::LeaseRequest {
                    repo: canonical_origin.to_string_lossy().into_owned(),
                    base,
                    base_name: Some("main".to_owned()),
                    branch: "task/holder-names".to_owned(),
                    request: "req-holder-1".to_owned(),
                    label: None,
                },
                Duration::ZERO,
            )
            .expect("lease worktree");

        let plain_checkout = temp.path().join("plain-checkout");
        let retained_checkout = temp.path().join("retained-checkout");
        let interactive_checkout = temp.path().join("interactive-checkout");
        let waiter_checkout = temp.path().join("waiter-checkout");
        for dir in [
            &plain_checkout,
            &retained_checkout,
            &interactive_checkout,
            &waiter_checkout,
        ] {
            std::fs::create_dir_all(dir).expect("mkdir checkout");
        }
        let canonical_plain = std::fs::canonicalize(&plain_checkout).expect("canonical plain");
        let canonical_retained =
            std::fs::canonicalize(&retained_checkout).expect("canonical retained");

        // 1. Worktree-owned worker lease.
        let wt_req = ContainerLeaseRequest {
            profile: "effigy".to_owned(),
            project: "proj-wt".to_owned(),
            owner: ContainerOwner::Worktree(wt_lease.lease_id.clone()),
            class: ContainerClass::Worker,
            hold: true,
            wait: None,
        };
        let _wt_container_lease = match barge.container_lease(&wt_req).expect("wt container lease")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected wt container lease"),
        };

        // 2. Checkout-owned worker lease.
        let checkout_req = worker_request("effigy", "proj-checkout", &canonical_plain, true);
        let _checkout_lease = match barge
            .container_lease(&checkout_req)
            .expect("checkout lease")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected checkout lease"),
        };

        // 3. Retained ended worker lease (teardown fails so it remains in the pool).
        let retained_req = worker_request("effigy", "proj-retained", &canonical_retained, true);
        let retained_lease = match barge
            .container_lease(&retained_req)
            .expect("retained lease")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected retained lease"),
        };
        drop(retained_lease);

        // 4. Interactive lease (must not appear in worker holder diagnostics).
        let interactive_req = ContainerLeaseRequest {
            profile: "effigy".to_owned(),
            project: "proj-interactive".to_owned(),
            owner: ContainerOwner::Checkout(
                std::fs::canonicalize(&interactive_checkout).expect("canonical interactive"),
            ),
            class: ContainerClass::Interactive,
            hold: false,
            wait: None,
        };
        let _interactive_lease = match barge
            .container_lease(&interactive_req)
            .expect("interactive lease")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected interactive lease"),
        };

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_teardown_result(
            "effigy",
            "proj-retained",
            Err("simulated teardown failure".to_owned()),
        );

        let wait_notice =
            format_lease_wait_notice(Some(&barge), "effigy", 3, 3, Duration::from_secs(300));
        assert!(
            wait_notice.contains("proj-checkout")
                && wait_notice.contains(&canonical_plain.display().to_string()),
            "{wait_notice}"
        );
        assert!(
            wait_notice.contains("proj-retained")
                && wait_notice.contains(&canonical_retained.display().to_string())
                && wait_notice.contains("ended: hold_released"),
            "{wait_notice}"
        );
        assert!(
            wait_notice.contains("proj-wt") && wait_notice.contains(&wt_lease.path),
            "{wait_notice}"
        );
        assert!(
            !wait_notice.contains("proj-interactive"),
            "interactive lease must not be listed as worker slot holder: {wait_notice}"
        );

        let waiter_req = worker_request("effigy", "proj-waiter", &waiter_checkout, false);
        let err = acquire_container_lease_with(
            Some(&barge),
            &runtime,
            &waiter_req,
            Duration::from_millis(30),
            Duration::from_millis(15),
        )
        .expect_err("full pool refuses with holder diagnostics");
        let msg = err.to_string();
        assert!(msg.contains("active holders:"), "{msg}");
        let idx_checkout = msg.find("proj-checkout").expect("proj-checkout in error");
        let idx_retained = msg.find("proj-retained").expect("proj-retained in error");
        let idx_wt = msg.find("proj-wt").expect("proj-wt in error");
        assert!(
            idx_checkout < idx_retained && idx_retained < idx_wt,
            "holders must be sorted deterministically by project: {msg}"
        );
        assert!(
            msg.contains(&canonical_plain.display().to_string()),
            "{msg}"
        );
        assert!(
            msg.contains(&canonical_retained.display().to_string()),
            "{msg}"
        );
        assert!(msg.contains("ended: hold_released"), "{msg}");
        assert!(msg.contains(&wt_lease.path), "{msg}");
        assert!(!msg.contains("proj-interactive"), "{msg}");

        // Fallback when worktree lease ID cannot be resolved.
        assert_eq!(
            describe_container_owner(
                &barge,
                &ContainerOwner::Worktree("missing-wt-id".to_owned())
            ),
            "worktree:missing-wt-id"
        );

        // Corrupt container-leases state must never mask the Full error.
        std::fs::write(
            state_dir.join("container-leases").join("corrupt.json"),
            "{not valid json",
        )
        .expect("write corrupt lease");
        let fallback_err =
            lease_pool_full_error(Some(&barge), "effigy", 3, 3, Duration::from_secs(10), &[]);
        let fallback_msg = fallback_err.to_string();
        assert!(
            fallback_msg.contains("container lease pool for profile `effigy` is full (3/3"),
            "{fallback_msg}"
        );
        assert!(
            !fallback_msg.contains("active holders:"),
            "status failure should omit holders rather than masking Full: {fallback_msg}"
        );
    }

    #[test]
    fn short_budget_full_runs_first_full_sweep_before_timing_out() {
        for budget in [Duration::ZERO, Duration::from_millis(20)] {
            let fixture = BargeFixture::new();
            fixture.declare_profiles(&[("effigy", 1)]);
            let checkout = fixture._temp.path().join("wt-short-budget");
            std::fs::create_dir_all(&checkout).expect("mkdir");

            let held_req = worker_request("effigy", "proj-held", &checkout, true);
            let _held_lease = match fixture.barge.container_lease(&held_req).expect("lease") {
                ContainerLeaseOutcome::Leased(lease) => lease,
                _ => panic!("expected held lease"),
            };

            let runtime = FakeLeaseRuntime::new(&["effigy"]);
            runtime.set_containers(
                "effigy",
                vec![ContainerRow {
                    name: "orphan-app-1".to_owned(),
                    project: Some("orphan-short-proj".to_owned()),
                    effigy_project: Some("orphan-short-proj".to_owned()),
                    checkout: Some(checkout.display().to_string()),
                    repo_root: None,
                    scope: None,
                    managed: true,
                    barge_lease: Some("stale-orphan-id".to_owned()),
                }],
            );
            runtime.set_teardown_result(
                "effigy",
                "orphan-short-proj",
                Ok(ok_outcome("effigy", "orphan-app-1")),
            );

            let second_req = worker_request("effigy", "proj-second", &checkout, false);
            let err = acquire_container_lease_with(
                Some(&fixture.barge),
                &runtime,
                &second_req,
                budget,
                Duration::from_millis(100),
            )
            .expect_err("short budget still times out when held slot stays occupied");
            assert!(err.to_string().contains("proj-held"), "{err}");
            assert_eq!(runtime.running_profiles_count(), 1);
            assert_eq!(runtime.list_containers_count(), 1);
            let teardowns = runtime.teardown_calls();
            assert_eq!(teardowns.len(), 1);
            assert_eq!(teardowns[0].project, "orphan-short-proj");
        }
    }

    #[test]
    fn short_budget_full_reclaims_lease_that_ends_during_first_wait_slice() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 1)]);
        let checkout = fixture._temp.path().join("wt-short-reclaim");
        std::fs::create_dir_all(&checkout).expect("mkdir");

        let first_req = worker_request("effigy", "proj-first", &checkout, true);
        let first_lease = match fixture.barge.container_lease(&first_req).expect("lease") {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected first lease"),
        };

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_teardown_result(
            "effigy",
            "proj-first",
            Ok(ok_outcome("effigy", "proj-first-app-1")),
        );
        let second_req = worker_request("effigy", "proj-second", &checkout, false);

        // Keep the sole wait slice open long enough for the release thread to
        // run under load. Its drop leaves the budget-exhausted Full sweep to
        // reclaim the lease and retry acquisition.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                drop(first_lease);
            });
            let acquired = acquire_container_lease_with(
                Some(&fixture.barge),
                &runtime,
                &second_req,
                Duration::from_millis(800),
                Duration::from_millis(1200),
            )
            .expect(
                "budget-exhausted Full sweep reclaims lease that ended during its only wait slice",
            );
            assert!(matches!(
                acquired,
                LeaseAcquireOutcome::Leased(ref lease) if lease.project() == "proj-second"
            ));
        });

        assert_eq!(runtime.list_containers_count(), 1);
        let teardowns = runtime.teardown_calls();
        assert_eq!(teardowns.len(), 1);
        assert_eq!(teardowns[0].project, "proj-first");
        assert!(!teardowns[0].remove_volumes);
    }

    #[test]
    fn ended_only_sweep_reclaims_lease_ending_during_final_later_wait_slice() {
        let fixture = BargeFixture::new();
        fixture.declare_profiles(&[("effigy", 2)]);
        let checkout = fixture._temp.path().join("wt-final-slice");
        std::fs::create_dir_all(&checkout).expect("mkdir");
        let marker_checkout = fixture._temp.path().join("wt-final-slice-marker");
        std::fs::create_dir_all(&marker_checkout).expect("mkdir marker");

        let first_req = worker_request("effigy", "proj-first", &checkout, true);
        let first_lease = match fixture.barge.container_lease(&first_req).expect("lease") {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected first lease"),
        };
        let marker_req = worker_request("effigy", "proj-marker", &marker_checkout, true);
        let marker_lease = match fixture
            .barge
            .container_lease(&marker_req)
            .expect("marker lease")
        {
            ContainerLeaseOutcome::Leased(lease) => lease,
            _ => panic!("expected marker lease"),
        };

        let runtime = FakeLeaseRuntime::new(&["effigy"]);
        runtime.set_teardown_result(
            "effigy",
            "proj-marker",
            Err("keep marker lease occupied through the final wait slice".to_owned()),
        );
        runtime.drop_lease_on_list_containers(marker_lease);
        // Call 1 is the Slice 1 Full sweep. Call 2 belongs to Slice 2's
        // EndedOnly sweep; its lease snapshot was already taken, so dropping
        // first_lease here cannot reclaim it until the final wait slice.
        runtime.drop_lease_on_running_profiles_call(2, first_lease);
        runtime.set_teardown_result(
            "effigy",
            "proj-first",
            Ok(ok_outcome("effigy", "proj-first-app-1")),
        );
        let second_req = worker_request("effigy", "proj-second", &checkout, false);

        let acquired = acquire_container_lease_with(
            Some(&fixture.barge),
            &runtime,
            &second_req,
            Duration::from_millis(1200),
            Duration::from_millis(400),
        )
        .expect("final later wait slice reclaims newly ended lease before timing out");
        assert!(matches!(
            acquired,
            LeaseAcquireOutcome::Leased(ref lease) if lease.project() == "proj-second"
        ));

        assert_eq!(runtime.list_containers_count(), 1);
        assert_eq!(runtime.running_profiles_count(), 3);
        let teardowns = runtime.teardown_calls();
        assert_eq!(teardowns.len(), 3);
        assert_eq!(
            teardowns
                .iter()
                .filter(|teardown| teardown.project == "proj-marker")
                .count(),
            2
        );
        let first_teardown = teardowns
            .iter()
            .find(|teardown| teardown.project == "proj-first")
            .expect("final EndedOnly sweep tears down newly ended first lease");
        assert!(!first_teardown.remove_volumes);
    }
}
