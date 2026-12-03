//! Effigy adapter for Barge container lease coordination and prune output.
use super::lifecycle::teardown_project_on_profile;
use super::profile_inventory::{list_containers, ContainerRow};
use super::RunnerError;
use barge::container::{
    ContainerClass, ContainerLease, ContainerLeaseRequest, ContainerLeaseStatus, ContainerOwner,
};
use barge::Barge;
use barge_containers::leases::{
    self, LeaseError, ObservedContainer, TeardownFailure, TeardownOutcome,
};
use effigy_ui::HumanError;
use serde_json::json;
use std::path::Path;
use std::time::Duration;

const CONTAINER_PRUNE_SCHEMA: &str = "effigy.container.prune.v1";
const LEASE_WAIT_ENV: &str = "EFFIGY_CONTAINER_LEASE_WAIT_SECS";
pub(super) const DEFAULT_LEASE_WAIT_SLICE: Duration = leases::DEFAULT_LEASE_WAIT_SLICE;
pub(in crate::runner) use leases::{LeaseAcquireOutcome, SweepReport};

pub(in crate::runner) trait LeaseRuntime: leases::LeaseRuntime {
    fn profile_info(
        &self,
        _profile: &str,
    ) -> Result<Option<effigy_containers::exec::ColimaProfileInfo>, RunnerError> {
        Ok(None)
    }
}
#[derive(Debug, Default, Clone, Copy)]
pub(in crate::runner) struct RealLeaseRuntime;
impl LeaseRuntime for RealLeaseRuntime {
    fn profile_info(
        &self,
        profile: &str,
    ) -> Result<Option<effigy_containers::exec::ColimaProfileInfo>, RunnerError> {
        effigy_containers::exec::colima_profile_info(&std::env::temp_dir(), profile)
            .map_err(RunnerError::from)
    }
}
fn observed(row: ContainerRow) -> ObservedContainer {
    let owner = row.owner_path();
    let mut result = ObservedContainer::new(row.name);
    if let Some(project) = row.project.or(row.effigy_project) {
        result = result.with_project(project);
    }
    if let Some(lease) = row.barge_lease {
        result = result.with_barge_lease(lease);
    }
    if let Some(owner) = owner {
        result = result.with_owner_path(owner);
    }
    result
}
fn teardown(outcome: effigy_containers::RetireOutcome) -> TeardownOutcome {
    TeardownOutcome::with_failures(
        outcome.removed.len(),
        outcome
            .failed
            .into_iter()
            .map(|failure| TeardownFailure::new(failure.resource.name, failure.error))
            .collect(),
    )
}
impl leases::LeaseRuntime for RealLeaseRuntime {
    fn running_profiles(&self) -> Result<Vec<String>, LeaseError> {
        effigy_containers::exec::running_colima_profiles(&std::env::temp_dir())
            .map_err(|e| LeaseError::runtime(e.to_string()))
    }
    fn list_containers(&self, profile: &str) -> Result<Vec<ObservedContainer>, LeaseError> {
        list_containers(&std::env::temp_dir(), profile)
            .map(|rows| rows.into_iter().map(observed).collect())
            .map_err(|e| LeaseError::runtime(e.to_string()))
    }
    fn teardown_project(
        &self,
        profile: &str,
        project: &str,
        remove_volumes: bool,
    ) -> Result<TeardownOutcome, LeaseError> {
        teardown_project_on_profile(profile, project, remove_volumes)
            .map(teardown)
            .map_err(|e| LeaseError::runtime(e.to_string()))
    }
}
fn error(error: LeaseError) -> RunnerError {
    match error {
        LeaseError::Full(full) => RunnerError::task_invocation(format!("{full}\nnext: wait for an active worker stack to finish, or run `effigy container prune --profile {}` to reclaim ended stacks", full.profile)),
        other => RunnerError::task_invocation(other.to_string()),
    }
}
fn sweep_options(barge: Option<&Barge>) -> leases::SweepOptions {
    match barge {
        Some(account) => leases::SweepOptions::new()
            .with_lock_dir(account.state_dir().join(".effigy-sweep-locks")),
        None => leases::SweepOptions::new(),
    }
}
pub(in crate::runner) struct ContainerClassContext<'a> {
    pub profile: &'a str,
    pub is_worktree: bool,
    pub is_ephemeral: bool,
    pub is_ci: bool,
    pub is_detached_worker: bool,
    pub is_release_builder: bool,
}
pub(in crate::runner) fn resolve_container_class(ctx: ContainerClassContext<'_>) -> ContainerClass {
    leases::resolve_container_class(
        leases::ContainerClassContext::new()
            .worktree(ctx.is_worktree)
            .ephemeral(ctx.is_ephemeral)
            .ci(ctx.is_ci)
            .detached_worker(ctx.is_detached_worker)
            .release_builder(ctx.is_release_builder || ctx.profile == "effigy-release"),
    )
}
pub(in crate::runner) fn is_ci_environment() -> bool {
    leases::is_ci_env_value(std::env::var("CI").ok().as_deref())
}
pub(in crate::runner) fn open_host_barge() -> Result<Option<Barge>, RunnerError> {
    leases::open_host_barge().map_err(error)
}
pub(super) fn classify_open_barge_result(
    result: Result<Barge, barge::Error>,
) -> Result<Option<Barge>, RunnerError> {
    leases::classify_open_barge_result(result).map_err(error)
}
pub(in crate::runner) fn resolve_container_owner(
    barge: &Barge,
    checkout: &Path,
    cwd: &Path,
) -> Result<ContainerOwner, RunnerError> {
    leases::resolve_container_owner(barge, checkout, cwd).map_err(error)
}
pub(in crate::runner) fn sweep_profile_leases_with(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
    profile: &str,
) -> Result<SweepReport, RunnerError> {
    leases::sweep_profile_leases(barge, runtime, profile, &sweep_options(barge)).map_err(error)
}
pub(in crate::runner) fn sweep_ended_profile_leases_with(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
    profile: &str,
) -> Result<SweepReport, RunnerError> {
    leases::sweep_ended_profile_leases(barge, runtime, profile, &sweep_options(barge))
        .map_err(error)
}
pub(in crate::runner) fn sweep_all_running_profiles_with(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
) -> Result<SweepReport, RunnerError> {
    leases::sweep_all_running_profiles(barge, runtime, &sweep_options(barge)).map_err(error)
}
pub(in crate::runner) fn lease_wait_budget_for(
    request_wait: Option<Duration>,
) -> Result<Duration, RunnerError> {
    if let Ok(raw) = std::env::var(LEASE_WAIT_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let secs = trimmed.parse::<u64>().map_err(|_| RunnerError::task_invocation(format!("invalid `{LEASE_WAIT_ENV}` value `{trimmed}`; expected a non-negative integer number of seconds")))?;
            return Ok(Duration::from_secs(secs));
        }
    }
    Ok(request_wait.unwrap_or(leases::DEFAULT_LEASE_WAIT))
}
pub(in crate::runner) fn acquire_container_lease_with(
    barge: Option<&Barge>,
    runtime: &dyn LeaseRuntime,
    request: &ContainerLeaseRequest,
    budget: Duration,
    slice: Duration,
) -> Result<LeaseAcquireOutcome, RunnerError> {
    let mut options = leases::LeaseAcquireOptions::new(budget, slice);
    if let Some(account) = barge {
        options = options.with_lock_dir(account.state_dir().join(".effigy-sweep-locks"));
    }
    leases::acquire_container_lease_with_notice(barge, runtime, request, &options, &mut |notice| {
        eprintln!("[info] {notice}")
    })
    .map_err(error)
}
pub(in crate::runner) fn find_lease(
    barge: &Barge,
    profile: &str,
    project: &str,
) -> Result<Option<ContainerLeaseStatus>, RunnerError> {
    leases::find_lease(barge, profile, project).map_err(error)
}
pub(in crate::runner) fn hold_existing_lease_with(
    barge: &Barge,
    profile: &str,
    project: &str,
    owner: &ContainerOwner,
) -> Result<Option<ContainerLease>, RunnerError> {
    leases::hold_existing_lease(barge, profile, project, owner).map_err(error)
}
pub(in crate::runner) fn return_lease_by_id_with(
    barge: Option<&Barge>,
    id: &str,
) -> Result<(), RunnerError> {
    leases::return_lease_by_id(barge, id).map_err(error)
}
pub(in crate::runner) fn return_lease_for_project_with(
    barge: Option<&Barge>,
    profile: &str,
    project: &str,
) -> Result<bool, RunnerError> {
    leases::return_lease_for_project(barge, profile, project).map_err(error)
}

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
            lease.id,
            lease.profile,
            lease.project,
            leases::end_reason_label(lease.reason),
            lease.remove_volumes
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
            serde_json::to_value(failure.kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default(),
            target,
            lease_label,
            failure.error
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

#[cfg(test)]
#[allow(dead_code)]
mod tests {
    use super::*;
    use barge::container::{ContainerEndReason, ContainerLeaseOutcome};
    use barge::{FakeOs, ManualClock};
    use effigy_containers::{OwnedResource, ResourceKind, RetireOutcome};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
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
    }
    impl leases::LeaseRuntime for FakeLeaseRuntime {
        fn running_profiles(&self) -> Result<Vec<String>, LeaseError> {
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

        fn list_containers(&self, profile: &str) -> Result<Vec<ObservedContainer>, LeaseError> {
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
                        .map(|row| {
                            observed(ContainerRow {
                                name: row.name.clone(),
                                project: row.project.clone(),
                                effigy_project: row.effigy_project.clone(),
                                checkout: row.checkout.clone(),
                                repo_root: row.repo_root.clone(),
                                scope: row.scope.clone(),
                                managed: row.managed,
                                barge_lease: row.barge_lease.clone(),
                            })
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
        ) -> Result<TeardownOutcome, LeaseError> {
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
                Some(Ok(outcome)) => Ok(teardown(outcome)),
                Some(Err(message)) => Err(LeaseError::runtime(message)),
                None => Ok(TeardownOutcome::default()),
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
    fn barge_sweep_handles_owner_ended_and_hold_released_with_exact_volume_policy() {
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
            .any(|entry| entry.id == owner_lease_id
                && entry.reason == ContainerEndReason::OwnerEnded));
        assert!(report
            .returned_leases
            .iter()
            .any(|entry| entry.id == held_lease_id
                && entry.reason == ContainerEndReason::HoldReleased));
    }

    #[test]
    fn barge_sweep_skips_orphan_when_live_lease_holds_same_profile_and_project() {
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
    fn barge_newly_ended_lease_mid_wait_is_detected_torn_down_and_reclaimed_without_rescan() {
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
    fn barge_prune_command_renders_stable_json_schema() {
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
    fn barge_explicit_docker_profile_prune_errors_while_global_prune_skips_it() {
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
    fn barge_contended_sweep_lock_causes_acquire_to_skip_sweeps_without_blocking_or_calling_colima()
    {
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
        let dir = fixture.state_dir.join(".effigy-sweep-locks");
        std::fs::create_dir_all(&dir).expect("create old lock directory");
        let held_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("effigy.lock"))
            .expect("open old sweep lock");
        held_lock.lock().expect("hold old sweep lock");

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
        let message = err.to_string();
        assert!(message.contains("2/2"), "{message}");
        assert!(message.contains("active holders:"), "{message}");
        assert!(message.contains("proj-free"), "{message}");
        assert!(
            message.contains("effigy container prune --profile effigy"),
            "{message}"
        );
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
    fn barge_prune_waits_for_held_sweep_lock_and_rereads_status_before_full_sweep() {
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

        let dir = fixture.state_dir.join(".effigy-sweep-locks");
        std::fs::create_dir_all(&dir).expect("create old lock directory");
        let held_lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("effigy.lock"))
            .expect("open old sweep lock");
        held_lock.lock().expect("hold old sweep lock");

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
}
