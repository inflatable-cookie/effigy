//! The environment phase of a managed run: intent, `up` under custody, then
//! readiness observed against deadlines from the run (papercut 2abfa556).
//!
//! Nothing waits on a fixed timer. Each wait observes its condition, starts
//! its deadline when its own phase starts, and reports what it saw. Exec
//! workloads start only once the environment is ready, so they carry no
//! readiness loop of their own, and nothing here installs a shell trap.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use effigy_kernel::ctx::{OpenReason, StopCause};
use effigy_kernel::custody::{EnvValue, Lifetime, ProcessSpec, Terminal};
use effigy_kernel::observe::Observed;
use effigy_kernel::probe::ProbeCommand;
use effigy_kernel::run::{EffectSpec, Settlement};

use super::settlement::{self, Binding, EnvironmentEffect};
use crate::runner::task_engine::{self, TaskRun};

/// Poll interval for a custody child and between readiness attempts.
const POLL: Duration = Duration::from_millis(50);
/// How often a still-starting `up` reports progress to the console.
const START_PROGRESS_INTERVAL: Duration = Duration::from_secs(30);
/// Readiness retries back off to at most this.
const BACKOFF_MAX: Duration = Duration::from_secs(5);
/// One route probe's own bound.
const ROUTE_PROBE: Duration = Duration::from_secs(3);
/// Bounded silence window while waiting for a cold-building workload to open
/// its backend listener before failing closed.
const BUILD_STALL_BUDGET: Duration = Duration::from_secs(300);
/// Hard per-route ceiling on waiting for a cold-building workload to open its
/// backend listener, so a stalled route can never wait indefinitely even while
/// unrelated container workloads keep logging.
const COLD_BUILD_MAX_BUDGET: Duration = Duration::from_secs(1800);
/// How often the environment phase re-reads the container counts its own `up`
/// publishes, so every entry that waits for it names them (effigy#458).
const ENVIRONMENT_PROGRESS_READ: Duration = Duration::from_millis(250);

/// One `health_wait` route together with any manifest-proven owning workloads
/// and container target metadata for guest listener observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct RouteCheck {
    pub(in crate::runner) url: String,
    /// Workloads reliably linked to this route by manifest metadata (declared
    /// `PORT`, `[[deploy.model.services]]`, distinct container `service`, or a
    /// single container workload). Empty when ownership is not statically bound.
    pub(in crate::runner) owner_workloads: Vec<String>,
    /// Container service serving this route inside the guest, when known.
    pub(in crate::runner) container_service: Option<String>,
    /// Container port serving this route inside the guest, when known.
    pub(in crate::runner) container_port: Option<u16>,
}

/// The environment one managed run brings up, or borrows.
#[derive(Debug, Clone)]
pub(in crate::runner) struct EnvironmentPlan {
    pub(in crate::runner) name: String,
    pub(in crate::runner) project_name: String,
    pub(in crate::runner) repo: PathBuf,
    pub(in crate::runner) binding: Binding,
    /// The shell command that brings the environment up and returns.
    pub(in crate::runner) up: String,
    pub(in crate::runner) up_env: Vec<(String, String)>,
    /// Already running for its own owner before this run: retained at settle.
    pub(in crate::runner) borrowed: bool,
    /// The service exec workloads attach to.
    pub(in crate::runner) exec_probe: Option<String>,
    /// `health_wait` routes, probed once the workloads have started.
    pub(in crate::runner) routes: Vec<RouteCheck>,
    /// Bounds each readiness phase from the moment it starts.
    pub(in crate::runner) readiness_budget: Duration,
    /// `true` when `health_wait_timeout_secs` was explicitly configured in the
    /// manifest, enforcing a hard deadline from workload start.
    pub(in crate::runner) readiness_budget_explicit: bool,
    /// Lines printed once the environment is ready.
    pub(in crate::runner) ready_lines: Vec<String>,
    /// Skip the post-teardown Colima guest `drop_caches` call when releasing.
    pub(in crate::runner) no_vm_cache_drop: bool,
}

/// Why the environment phase ended without a ready environment.
#[derive(Debug)]
pub(in crate::runner) enum NotReady {
    Stopped(StopCause),
    Failed(String),
}

/// Brings the environment up, records the run's obligation to stop it (or
/// leave a borrowed one running) and observes its readiness. `stop` is
/// polled at every wait boundary.
///
/// `progress` receives the containers the environment's own `up` reports
/// healthy while the phase runs, so the wait names them rather than a generic
/// spinner.
pub(in crate::runner) fn bring_up(
    run: &mut TaskRun,
    plan: &EnvironmentPlan,
    token: &str,
    ansi_front: bool,
    stop: &mut dyn FnMut(&mut TaskRun) -> Result<Option<StopCause>, String>,
    progress: &mut dyn FnMut(Option<(u32, u32)>),
) -> Result<(), NotReady> {
    let effect = EnvironmentEffect {
        repo: plan.repo.clone(),
        environment: plan.name.clone(),
        binding: plan.binding.clone(),
        token: token.to_owned(),
        borrowed: plan.borrowed,
        run: Some(run.id().to_string()),
        no_vm_cache_drop: plan.no_vm_cache_drop,
    };
    println!(
        "[environment] {} `{}`: bringing it up",
        if plan.borrowed {
            "borrowing"
        } else {
            "starting"
        },
        plan.name
    );
    // The bring-up is the reconciler's own journalled effect, and `up` runs
    // as this run's custody child. What this run owes from here on, whether
    // or not `up` finished, is the environment's stop at its settle, or, for
    // a borrowed environment, leaving it running. That obligation is recorded
    // after the activation's attachment, so the reverse-order settle (K4)
    // stops the environment before it releases the attachment, which the
    // kernel releases only once nothing else of the run is open.
    let up = if matches!(plan.binding, Binding::Inline { .. }) {
        // The inline command invokes Compose directly. The named command
        // invokes Effigy and measures Compose within the reconciler.
        effigy_ui::steps::ContainerPhase::measure("compose_up", &plan.project_name, || {
            run_up(run, plan, ansi_front, stop, progress)
        })
    } else {
        run_up(run, plan, ansi_front, stop, progress)
    };
    let receipt = bring_up_receipt(&up);
    // The obligation is recorded after the up, so the reverse-order settle
    // (K4) stops the environment before it releases the attachment, which the
    // kernel releases only once nothing else of the run is open.
    let recorded = (|| -> Result<(), NotReady> {
        let ticket = {
            let mut kernel = run
                .run_mut()
                .map_err(|error| NotReady::Failed(error.to_string()))?;
            let target = kernel.fence().clone();
            kernel
                .intend(EffectSpec {
                    target,
                    kind: settlement::ENVIRONMENT.to_owned(),
                    payload: serde_json::to_value(&effect)
                        .map_err(|error| NotReady::Failed(error.to_string()))?,
                    settlement: if plan.borrowed {
                        Settlement::Retain
                    } else {
                        Settlement::Release(serde_json::Value::Null)
                    },
                    required: false,
                })
                .map_err(|error| NotReady::Failed(format!("environment intent: {error}")))?
        };
        run.run_mut()
            .map_err(|error| NotReady::Failed(error.to_string()))?
            .applied(&ticket, receipt)
            .map_err(|error| NotReady::Failed(format!("environment receipt: {error}")))
    })();
    if let Err(error) = recorded {
        // The journal refuses effects once the run is settling, which is the
        // one window an owning client's death can open between `up` beginning
        // and the obligation being recorded. The settle never walks an
        // unrecorded obligation, so the outcome is decided by
        // [`recording_refused_outcome`]: the owned stop discharges exactly
        // once and the bring-up ends with the refusal named, a borrowed
        // environment's failure propagates untouched, and a stopped up keeps
        // its original cause.
        return Err(recording_refused_outcome(
            plan.borrowed,
            || settlement::discharge_environment(&effect),
            error,
            &up,
        ));
    }
    up?;
    if let Some(service) = &plan.exec_probe {
        exec_ready(run, plan, service, stop)?;
    }
    Ok(())
}

/// The receipt the bring-up journals for its `up` transition: the exit code
/// when the transition completed, its failure reason when it failed, and the
/// stopped mark when the run's own stop ended it.
fn bring_up_receipt(up: &Result<i32, NotReady>) -> serde_json::Value {
    match up {
        Ok(code) => serde_json::json!({ "up": code }),
        Err(NotReady::Failed(reason)) => serde_json::json!({ "up_failed": reason }),
        Err(NotReady::Stopped(_)) => serde_json::json!({ "up_stopped": true }),
    }
}

/// The bring-up's outcome once its obligation could not be recorded: an owned
/// environment's stop is discharged exactly once and the bring-up ends with
/// the journal refusal named, while a stopped up keeps its original cause; a
/// borrowed environment owes no stop, so its recording failure propagates
/// untouched and nothing is discharged.
fn recording_refused_outcome(
    borrowed: bool,
    discharge: impl FnOnce() -> Result<(), String>,
    recording: NotReady,
    up: &Result<i32, NotReady>,
) -> NotReady {
    if borrowed {
        return recording;
    }
    match discharge() {
        Ok(()) => {
            if let Err(NotReady::Stopped(cause)) = up {
                return NotReady::Stopped(cause.clone());
            }
            match recording {
                NotReady::Failed(reason) => NotReady::Failed(reason),
                NotReady::Stopped(_) => {
                    NotReady::Failed("the bring-up ended with its run".to_owned())
                }
            }
        }
        Err(release) => {
            let reason = match &recording {
                NotReady::Failed(reason) => reason.clone(),
                NotReady::Stopped(_) => "the bring-up ended with its run".to_owned(),
            };
            NotReady::Failed(format!("{reason}; {release}"))
        }
    }
}

/// The exit code of an up transition whose stop is proven complete. An
/// observation that cannot prove the transition ended refuses instead, so a
/// live child is never hidden behind a stop report (the run names what it
/// could not verify rather than claiming the transition is over).
fn proven_up_stop_exit(observed: &Observed<effigy_kernel::custody::Exit>) -> Result<i32, String> {
    match observed {
        Observed::Verified(exit, _) => Ok(exit.code),
        Observed::Absent(_) => Err("the stopped `up` process left no readable exit".to_owned()),
        Observed::Unknown(reason) => Err(format!(
            "the stopped `up` process's exit could not be observed: {reason}"
        )),
    }
}

/// Live snapshot of one managed workload in the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct WorkloadActivity {
    pub(in crate::runner) name: String,
    pub(in crate::runner) alive: bool,
    pub(in crate::runner) exit: Option<i32>,
    /// `true` for container exec workloads; `false` for host workloads.
    pub(in crate::runner) exec: bool,
    /// Most recent instant this workload started or produced output.
    pub(in crate::runner) last_activity: Option<Instant>,
}

/// Live snapshot of the managed workloads serving `health_wait` routes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::runner) struct WorkloadLiveness {
    pub(in crate::runner) workloads: Vec<WorkloadActivity>,
}

impl WorkloadLiveness {
    fn total(&self) -> usize {
        self.workloads.len()
    }

    fn alive(&self) -> usize {
        self.workloads
            .iter()
            .filter(|workload| workload.alive)
            .count()
    }

    fn failed_exit(&self) -> Option<(&str, i32)> {
        self.workloads.iter().find_map(|workload| {
            workload
                .exit
                .filter(|code| *code != 0)
                .map(|code| (workload.name.as_str(), code))
        })
    }

    /// Selects the workloads relevant to `route`:
    /// - When `route.owner_workloads` is populated from reliable manifest
    ///   metadata, returns only those matching workloads.
    /// - Otherwise returns container exec workloads when any exist (excluding
    ///   host watchers/frontends that never serve container routes), or all
    ///   workloads if none are exec.
    fn relevant_workloads_for(&self, route: &RouteCheck) -> Vec<&WorkloadActivity> {
        if !route.owner_workloads.is_empty() {
            let owners: Vec<&WorkloadActivity> = self
                .workloads
                .iter()
                .filter(|workload| {
                    route
                        .owner_workloads
                        .iter()
                        .any(|owner| owner == &workload.name)
                })
                .collect();
            if !owners.is_empty() {
                return owners;
            }
        }
        let has_exec = self.workloads.iter().any(|workload| workload.exec);
        self.workloads
            .iter()
            .filter(|workload| !has_exec || workload.exec)
            .collect()
    }

    /// Returns the most recent activity timestamp among live relevant workloads
    /// for `route`.
    fn latest_relevant_activity(&self, route: &RouteCheck, started: Instant) -> Option<Instant> {
        self.relevant_workloads_for(route)
            .into_iter()
            .filter(|workload| workload.alive)
            .map(|workload| workload.last_activity.unwrap_or(started))
            .max()
    }

    /// Returns a diagnostic detail when the workload(s) responsible for `route`
    /// have exited before it answered (per planner ruling):
    /// - When `route.owner_workloads` is populated from manifest metadata
    ///   (`PORT`, `[[deploy.model.services]]`, distinct `service`, or a single
    ///   container workload), fails fast once all listed owning workloads have
    ///   exited (preserving legitimate non-owner one-shot sibling exits).
    /// - When `route.owner_workloads` is empty (no-metadata multi-workload
    ///   manifest), preserves clean `exit 0` siblings while another relevant
    ///   workload remains alive, failing fast once all relevant workloads have
    ///   exited (non-zero exits still fail fast unconditionally via
    ///   `failed_exit`).
    fn exited_owner_detail(&self, route: &RouteCheck) -> Option<String> {
        let relevant = self.relevant_workloads_for(route);
        if !relevant.is_empty() && relevant.iter().all(|workload| !workload.alive) {
            if !route.owner_workloads.is_empty() {
                if relevant.len() == 1 {
                    return Some(format!(
                        "owning workload `{}` exited before it answered",
                        relevant[0].name
                    ));
                }
                return Some("all owning workloads exited before it answered".to_owned());
            }
            return Some("all managed workloads exited before it answered".to_owned());
        }
        if self.total() > 0 && self.alive() == 0 {
            return Some("all managed workloads exited before it answered".to_owned());
        }
        None
    }
}

fn url_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split('/').next()?;
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    let host = host.trim();
    (!host.is_empty()).then_some(host)
}

fn url_path(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.find('/').map_or("/", |slash| &rest[slash..])
}

/// Outcome of one `health_wait` route probe.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ProbeOutcome {
    /// Route answered with a ready HTTP status (not 000, 502, 503, 504).
    Ready,
    /// Backend listener is not open/reachable yet (`""`, `000`, `502`).
    Unreachable(String),
    /// Listener or upstream is reachable/answering but unhealthy or
    /// unobservable (`503`, `504`, probe error).
    Unhealthy(String),
}

/// `health_wait` after the workloads start: the routes they serve can answer
/// only then. The owner loop polls it one probe at a time, so frames, exits
/// and stops keep flowing while it waits.
pub(in crate::runner) struct RouteHealth {
    routes: Vec<RouteCheck>,
    ready_lines: Vec<String>,
    budget: Duration,
    explicit_budget: bool,
    stall_budget: Duration,
    cold_build_max_budget: Duration,
    started: Option<Instant>,
    route_started: Option<Instant>,
    listener_opened: Option<Instant>,
    next_progress: Option<Instant>,
    next_at: Option<Instant>,
    backoff: Duration,
    last: String,
    /// Selects the listener a probe connects to for a route (`true` for
    /// HTTPS): `None` is the shared gateway's ordinary resolution.
    private_listener: PrivateListener,
    probe: RouteProbe,
}

/// The selection a probe asks for each route. Production asks the gateway;
/// tests supply the listener they serve.
type PrivateListener = Box<dyn Fn(bool) -> Result<Option<SocketAddr>, String> + Send>;

/// One route probe implementation. Production uses `curl` plus guest/backend
/// listener classification; tests can supply deterministic probes.
type RouteProbe =
    Box<dyn Fn(&RouteCheck, Option<SocketAddr>) -> Result<ProbeOutcome, String> + Send>;

/// One poll of [`RouteHealth`].
pub(in crate::runner) enum Health {
    Pending,
    Ready,
    Failed(String),
}

impl RouteHealth {
    pub(in crate::runner) fn new(plan: &EnvironmentPlan) -> Self {
        let repo = plan.repo.clone();
        let binding = plan.binding.clone();
        Self {
            routes: plan.routes.clone(),
            ready_lines: plan.ready_lines.clone(),
            budget: plan.readiness_budget,
            explicit_budget: plan.readiness_budget_explicit,
            stall_budget: BUILD_STALL_BUDGET,
            cold_build_max_budget: COLD_BUILD_MAX_BUDGET,
            started: None,
            route_started: None,
            listener_opened: None,
            next_progress: None,
            next_at: None,
            backoff: Duration::from_millis(250),
            last: String::new(),
            private_listener: Box::new(crate::runner::gateway_client::private_route_probe_listener),
            probe: Box::new(move |route, private| {
                default_route_probe_with_context(route, private, Some((&repo, &binding)))
            }),
        }
    }

    /// The request the wait is currently observing, named the way a person
    /// reads it: `GET /api/health`.
    pub(in crate::runner) fn probe_label(&self) -> Option<String> {
        let url = self.routes.first()?.url.as_str();
        let path = url.split_once("://").map_or(url, |(_scheme, rest)| rest);
        let path = path.find('/').map_or("/", |slash| &path[slash..]);
        Some(format!("GET {path}"))
    }

    /// Probes the next unready route when its backoff is due.
    ///
    /// With default `health_wait` (no explicit `health_wait_timeout_secs`),
    /// while live managed workloads are still building and the backend listener
    /// has not opened yet (`000`/`502`), the readiness budget waits until the
    /// listener becomes reachable, bounded by [`BUILD_STALL_BUDGET`] of
    /// workload silence. Workload exits fail fast, and an explicit
    /// `health_wait_timeout_secs` keeps a hard deadline from workload start.
    pub(in crate::runner) fn poll(&mut self, liveness: &WorkloadLiveness) -> Health {
        self.poll_with_clock(Instant::now, liveness)
    }

    #[cfg(test)]
    pub(in crate::runner) fn poll_at(
        &mut self,
        now: Instant,
        liveness: &WorkloadLiveness,
    ) -> Health {
        self.poll_with_clock(|| now, liveness)
    }

    pub(in crate::runner) fn poll_with_clock(
        &mut self,
        mut now_fn: impl FnMut() -> Instant,
        liveness: &WorkloadLiveness,
    ) -> Health {
        let now = now_fn();
        let started = *self.started.get_or_insert(now);
        let route_started = *self.route_started.get_or_insert(now);
        if let Some(route) = self.routes.first().cloned() {
            if let Some((name, code)) = liveness.failed_exit() {
                return Health::Failed(format_workload_exit_failure(
                    &route.url,
                    &format!("workload `{name}` exited with code {code}"),
                    &self.last,
                ));
            }
            if !self.last.is_empty() {
                if let Some(detail) = liveness.exited_owner_detail(&route) {
                    return Health::Failed(format_workload_exit_failure(
                        &route.url, &detail, &self.last,
                    ));
                }
            }
            // Enforce deadlines before probing or deferring on backoff. Allow a
            // single initial probe when `budget == Duration::ZERO` at
            // `now == started` so the failure names what it observed.
            if !self.last.is_empty() || now > started {
                if let Some(reason) =
                    self.check_deadline(&route, started, route_started, now, liveness)
                {
                    return Health::Failed(reason);
                }
            }
        }
        if self.next_at.is_some_and(|next_at| now < next_at) {
            return Health::Pending;
        }
        let mut probed_any = false;
        while let Some(route) = self.routes.first().cloned() {
            let probe_started = if probed_any { now_fn() } else { now };
            let route_started = *self.route_started.get_or_insert(probe_started);
            if probed_any {
                if let Some(reason) =
                    self.check_deadline(&route, started, route_started, probe_started, liveness)
                {
                    return Health::Failed(reason);
                }
            }
            let private = match (self.private_listener)(route.url.starts_with("https://")) {
                Ok(private) => private,
                Err(reason) => {
                    return Health::Failed(format!(
                        "route {} cannot be probed: {reason}",
                        route.url
                    ));
                }
            };
            let observed = match (self.probe)(&route, private) {
                Ok(outcome) => outcome,
                Err(reason) => return Health::Failed(reason),
            };
            probed_any = true;
            let completed = now_fn();
            match observed {
                ProbeOutcome::Ready => {
                    // Enforce deadlines against probe completion time before
                    // accepting Ready, so a probe started just before the
                    // deadline cannot succeed after it has elapsed.
                    if !self.last.is_empty() || completed > started {
                        if let Some(reason) =
                            self.check_deadline(&route, started, route_started, completed, liveness)
                        {
                            return Health::Failed(reason);
                        }
                    }
                    println!(
                        "[environment] ready: route {} after {}s",
                        route.url,
                        completed.saturating_duration_since(started).as_secs()
                    );
                    self.routes.remove(0);
                    self.route_started = None;
                    self.listener_opened = None;
                    self.next_progress = None;
                    self.backoff = Duration::from_millis(250);
                    self.last.clear();
                }
                ProbeOutcome::Unreachable(observed) => {
                    if observed != self.last {
                        println!("[environment] waiting: route {}: {observed}", route.url);
                        self.last = observed;
                    }
                    if let Some(detail) = liveness.exited_owner_detail(&route) {
                        return Health::Failed(format_workload_exit_failure(
                            &route.url, &detail, &self.last,
                        ));
                    }
                    if let Some(reason) = self.check_unreachable_deadline(
                        &route,
                        started,
                        route_started,
                        completed,
                        liveness,
                    ) {
                        return Health::Failed(reason);
                    }
                    self.next_at = Some(completed + self.backoff);
                    self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
                    return Health::Pending;
                }
                ProbeOutcome::Unhealthy(observed) => {
                    if observed != self.last {
                        println!("[environment] waiting: route {}: {observed}", route.url);
                        self.last = observed;
                    }
                    if let Some(detail) = liveness.exited_owner_detail(&route) {
                        return Health::Failed(format_workload_exit_failure(
                            &route.url, &detail, &self.last,
                        ));
                    }
                    if let Some(reason) =
                        self.check_unhealthy_deadline(&route.url, started, completed, liveness)
                    {
                        return Health::Failed(reason);
                    }
                    self.next_at = Some(completed + self.backoff);
                    self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
                    return Health::Pending;
                }
            }
        }
        for line in self.ready_lines.drain(..) {
            println!("[environment] {line}");
        }
        Health::Ready
    }

    fn check_deadline(
        &self,
        route: &RouteCheck,
        started: Instant,
        route_started: Instant,
        now: Instant,
        liveness: &WorkloadLiveness,
    ) -> Option<String> {
        if self.explicit_budget || liveness.total() == 0 {
            if now.saturating_duration_since(started) >= self.budget {
                return Some(self.format_start_budget_failure(&route.url));
            }
            return None;
        }
        if let Some(opened) = self.listener_opened {
            if now.saturating_duration_since(opened) >= self.budget {
                return Some(self.format_post_listener_budget_failure(&route.url));
            }
            return None;
        }
        self.check_cold_build_bounds(route, started, route_started, now, liveness)
    }

    fn check_unreachable_deadline(
        &mut self,
        route: &RouteCheck,
        started: Instant,
        route_started: Instant,
        now: Instant,
        liveness: &WorkloadLiveness,
    ) -> Option<String> {
        if self.explicit_budget || liveness.total() == 0 {
            if now.saturating_duration_since(started) >= self.budget {
                return Some(self.format_start_budget_failure(&route.url));
            }
            return None;
        }
        if let Some(opened) = self.listener_opened {
            if now.saturating_duration_since(opened) >= self.budget {
                return Some(self.format_post_listener_budget_failure(&route.url));
            }
            return None;
        }
        if let Some(reason) =
            self.check_cold_build_bounds(route, started, route_started, now, liveness)
        {
            return Some(reason);
        }
        let next_progress = *self
            .next_progress
            .get_or_insert(started + START_PROGRESS_INTERVAL);
        if now >= next_progress {
            println!(
                "[environment] waiting: route {} is still starting after {}s while \
                 managed workloads are building; last observed: {}",
                route.url,
                now.saturating_duration_since(started).as_secs(),
                self.last
            );
            self.next_progress = Some(now + START_PROGRESS_INTERVAL);
        }
        None
    }

    fn check_unhealthy_deadline(
        &mut self,
        url: &str,
        started: Instant,
        now: Instant,
        liveness: &WorkloadLiveness,
    ) -> Option<String> {
        if self.explicit_budget || liveness.total() == 0 {
            if now.saturating_duration_since(started) >= self.budget {
                return Some(self.format_start_budget_failure(url));
            }
            return None;
        }
        let opened = *self.listener_opened.get_or_insert(now);
        if now.saturating_duration_since(opened) >= self.budget {
            return Some(self.format_post_listener_budget_failure(url));
        }
        None
    }

    fn check_cold_build_bounds(
        &self,
        route: &RouteCheck,
        started: Instant,
        route_started: Instant,
        now: Instant,
        liveness: &WorkloadLiveness,
    ) -> Option<String> {
        let suffix = if self.last.is_empty() {
            String::new()
        } else {
            format!("; last observed: {}", self.last)
        };
        if now.saturating_duration_since(route_started) >= self.cold_build_max_budget {
            return Some(format!(
                "route {} was not ready within {}s while waiting for its listener to open{suffix}",
                route.url,
                self.cold_build_max_budget.as_secs(),
            ));
        }
        let last_activity = liveness
            .latest_relevant_activity(route, started)
            .unwrap_or(started);
        if now.saturating_duration_since(last_activity) >= self.stall_budget {
            return Some(format!(
                "route {} was not ready after {}s: managed workloads produced no output \
                 for {}s while waiting for the listener to open{suffix}",
                route.url,
                now.saturating_duration_since(started).as_secs(),
                self.stall_budget.as_secs(),
            ));
        }
        None
    }

    fn format_start_budget_failure(&self, url: &str) -> String {
        if self.last.is_empty() {
            format!(
                "route {url} was not ready within {}s of the workloads starting",
                self.budget.as_secs()
            )
        } else {
            format!(
                "route {url} was not ready within {}s of the workloads starting; \
                 last observed: {}",
                self.budget.as_secs(),
                self.last
            )
        }
    }

    fn format_post_listener_budget_failure(&self, url: &str) -> String {
        if self.last.is_empty() {
            format!(
                "route {url} was not ready within {}s after its listener became reachable",
                self.budget.as_secs()
            )
        } else {
            format!(
                "route {url} was not ready within {}s after its listener became reachable; \
                 last observed: {}",
                self.budget.as_secs(),
                self.last
            )
        }
    }
}

fn format_workload_exit_failure(url: &str, detail: &str, last: &str) -> String {
    if last.is_empty() {
        format!("route {url} did not become ready: {detail}")
    } else {
        format!("route {url} did not become ready: {detail}; last observed: {last}")
    }
}

#[cfg(test)]
fn default_route_probe(
    route: &RouteCheck,
    private: Option<SocketAddr>,
) -> Result<ProbeOutcome, String> {
    default_route_probe_with_context(route, private, None)
}

fn default_route_probe_with_context(
    route: &RouteCheck,
    private: Option<SocketAddr>,
    container: Option<(&Path, &Binding)>,
) -> Result<ProbeOutcome, String> {
    match find_program("curl") {
        Some(curl) => Ok(probe_route_with_context(&curl, route, private, container)),
        None => Err("`health_wait` needs `curl` on PATH to probe routes".to_owned()),
    }
}

/// `up` as a custody child of the run: its output is the run's output, and
/// the run's settle stops it if the supervisor dies inside it.
fn run_up(
    run: &mut TaskRun,
    plan: &EnvironmentPlan,
    ansi_front: bool,
    stop: &mut dyn FnMut(&mut TaskRun) -> Result<Option<StopCause>, String>,
    progress: &mut dyn FnMut(Option<(u32, u32)>),
) -> Result<i32, NotReady> {
    let mut env = task_engine::spawn_environment(&plan.repo)
        .map_err(|error| NotReady::Failed(error.to_string()))?;
    for (key, value) in &plan.up_env {
        env.insert(OsString::from(key), EnvValue::Plain(OsString::from(value)));
    }
    // `up` writes into the run's own output log, which is a pane: a nested
    // Effigy there (the environment's own bring-up) draws bounded lines rather
    // than spinner frames, and its host processes inherit the same fact
    // (effigy#729).
    env.insert(
        OsString::from(effigy_ui::steps::MANAGED_PANE_ENV),
        EnvValue::Plain(OsString::from("1")),
    );
    env.insert(
        crate::runner::managed_color::CAPABILITY.into(),
        EnvValue::Plain(if ansi_front { "1" } else { "0" }.into()),
    );
    // The bring-up's activation attaches this run as the environment's
    // holder (contract 053 §4); a named environment's ensure is then held.
    if matches!(plan.binding, Binding::Named { .. }) {
        env.insert(
            OsString::from(crate::runner::environment::HOLDER_ENV),
            EnvValue::Plain(OsString::from(run.id().to_string())),
        );
    }
    // `up` is Effigy's own child, so it receives this session's vault access
    // through the one-shot descriptor handoff rather than its environment:
    // the passphrase is never in argv, never in a shell string, and never in
    // the environment a workload inherits (effigy#338).
    let grant = crate::runner::secret_session::take_child_grant();
    if let Some(grant) = &grant {
        let (key, value) = grant.env_entry();
        env.insert(OsString::from(key), EnvValue::Plain(OsString::from(value)));
    }
    let spec = ProcessSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), plan.up.clone().into()],
        cwd: plan.repo.clone(),
        env,
        grace: Duration::from_secs(5),
        // `up` is its own two-phase wait: the bring-up's readiness answers it,
        // or `up` itself fails with the bounds it declares. A run-level
        // deadline here would cap a slow first build at a number nothing in the
        // manifest controls (effigy#370).
        lifetime: Lifetime::Open(OpenReason::DevServer),
        terminal: Terminal::Inherit {
            capture: false,
            lease: true,
        },
        label: "environment up".to_owned(),
    };
    let lease_policy = match &plan.binding {
        Binding::Named { selector } if !plan.borrowed => {
            effigy_containers::load_container_policy(&plan.repo, selector.as_deref()).ok()
        }
        _ => None,
    };
    let started = Instant::now();
    let mut process = run
        .spawn_with_handoff(spec, false, grant.map(|grant| grant.into_reader()))
        .map_err(|error| NotReady::Failed(format!("environment up did not start: {error}")))?;
    let mut next_progress = started + START_PROGRESS_INTERVAL;
    let mut next_progress_read = started;
    loop {
        run.verify_admission()
            .map_err(|error| NotReady::Failed(error.to_string()))?;
        let pending = match stop(run) {
            Ok(Some(cause)) => Some(NotReady::Stopped(cause)),
            Ok(None) => None,
            Err(reason) => Some(NotReady::Failed(reason)),
        };
        if let Some(pending) = pending {
            // The bring-up ends with its run. Stop the `up` transition now and
            // record its exit, so no gate-holding child of this run outlives
            // the poll that noticed the stop: the run's own settle, or the
            // obligation discharge a stop during bring-up needs, must meet no
            // live hold.
            let report = process.stop(&task_engine::cleanup_context(Duration::from_secs(30)));
            // A stop that cannot prove the transition ended cannot hide a
            // live child behind this poll: the bring-up names the unproven
            // stop instead of reporting the stop cause as if the child were
            // gone. The obligation recording that follows still runs, so the
            // settle (or the discharge) owes the environment its stop either
            // way.
            let exit = proven_up_stop_exit(&report.leader).map_err(NotReady::Failed)?;
            run.complete(&process, effigy_kernel::custody::Exit { code: exit })
                .map_err(|error| NotReady::Failed(error.to_string()))?;
            return Err(pending);
        }
        if Instant::now() >= next_progress_read {
            next_progress_read = Instant::now() + ENVIRONMENT_PROGRESS_READ;
            progress(environment_counts(plan, run.id()));
            // Taken while `up` still holds it, so the lease stays held from
            // the bring-up to this run's settle.
            hold_run_lease(lease_policy.as_ref());
        }
        if Instant::now() >= next_progress {
            next_progress = Instant::now() + START_PROGRESS_INTERVAL;
            println!(
                "[environment] `{}` is still coming up after {}s; its `up` step is still running, so nothing has timed out",
                plan.name,
                started.elapsed().as_secs()
            );
        }
        if let Observed::Verified(exit, _) = process.poll() {
            run.complete(&process, exit)
                .map_err(|error| NotReady::Failed(error.to_string()))?;
            if exit.code != 0 {
                return Err(NotReady::Failed(format!(
                    "environment `{}` did not come up: `up` exited {} after {}s",
                    plan.name,
                    exit.code,
                    started.elapsed().as_secs()
                )));
            }
            hold_run_lease(lease_policy.as_ref());
            println!(
                "[environment] `{}` is up after {}s",
                plan.name,
                started.elapsed().as_secs()
            );
            return Ok(exit.code);
        }
        std::thread::sleep(POLL);
    }
}

/// Hold the Barge lease of the stack this run brings up, once there is one.
fn hold_run_lease(policy: Option<&effigy_containers::EffectiveContainerPolicy>) {
    if let Some(policy) = policy {
        crate::runner::container_command::barge_lifecycle::hold_for_session(policy);
    }
}

/// The containers the environment's own `up` reported healthy so far, from
/// the record it publishes while it waits for readiness.
fn environment_counts(
    plan: &EnvironmentPlan,
    parent: effigy_kernel::id::RunId,
) -> Option<(u32, u32)> {
    // The container readiness publisher writes the phase's own record, not an
    // entry's, and a host process may legitimately be named `environment`
    // (effigy#458).
    crate::runner::managed_wait::WaitLedger::environment(&plan.repo, &plan.name)
        .for_parent(parent)
        .read_progress()
}

/// The owned binding of the service exec workloads attach to, observed with
/// backoff until its own deadline. Each attempt's result is reported.
fn exec_ready(
    run: &mut TaskRun,
    plan: &EnvironmentPlan,
    service: &str,
    stop: &mut dyn FnMut(&mut TaskRun) -> Result<Option<StopCause>, String>,
) -> Result<(), NotReady> {
    let policy = match settlement::policy(&plan.repo, &plan.binding) {
        Ok(policy) => policy,
        Err(reason) => return Err(NotReady::Failed(reason)),
    };
    let deadline = Instant::now() + plan.readiness_budget;
    observe_until(
        run,
        &format!("exec into `{service}`"),
        deadline,
        stop,
        &mut |attempt_deadline| match crate::runner::container_runtime_prep::verify_service_binding(
            &plan.repo,
            &policy,
            service,
            Some(attempt_deadline),
        ) {
            Ok(_) => Ok(()),
            Err(error) => Err(first_line(&error.to_string())),
        },
    )
}

/// One `health_wait` route probe: any status other than a gateway or
/// connection failure (000, 502, 503, 504), run under a probe guard. A
/// `private` listener is connected to instead of the name's own resolution.
#[cfg(test)]
fn probe_route(curl: &Path, url: &str, private: Option<SocketAddr>) -> ProbeOutcome {
    let route = RouteCheck {
        url: url.to_owned(),
        owner_workloads: Vec::new(),
        container_service: None,
        container_port: None,
    };
    probe_route_with_context(curl, &route, private, None)
}

fn probe_route_with_context(
    curl: &Path,
    route: &RouteCheck,
    private: Option<SocketAddr>,
    container: Option<(&Path, &Binding)>,
) -> ProbeOutcome {
    let url = route.url.as_str();
    let observe = task_engine::observe_context(ROUTE_PROBE + Duration::from_secs(1));
    let mut argv: Vec<OsString> = vec![
        curl.into(),
        "-k".into(),
        "-s".into(),
        "-o".into(),
        "/dev/null".into(),
        "-w".into(),
        "%{http_code}".into(),
        "--max-time".into(),
        ROUTE_PROBE.as_secs().to_string().into(),
    ];
    if let Some(listener) = private {
        argv.push("--connect-to".into());
        argv.push(connect_to(url, listener).into());
    }
    argv.push(url.into());
    let output = observe.probe_process(ProbeCommand {
        argv,
        cwd: PathBuf::from("/"),
        // curl needs only these; the kernel refuses its reserved keys.
        env: ["PATH", "HOME"]
            .into_iter()
            .filter_map(|key| {
                std::env::var_os(key).map(|value| (OsString::from(key), EnvValue::Plain(value)))
            })
            .collect::<BTreeMap<_, _>>(),
        deadline: ROUTE_PROBE + Duration::from_millis(500),
        max_output: 64,
    });
    match output {
        Observed::Verified(output, _) => {
            let code = String::from_utf8_lossy(&output.output).trim().to_owned();
            match code.as_str() {
                "" | "000" => ProbeOutcome::Unreachable(format!(
                    "answered {}",
                    if code.is_empty() { "nothing" } else { &code }
                )),
                "502" => {
                    let target = url_host(url)
                        .and_then(crate::runner::gateway_client::route_upstream_target);
                    let guest_probe = |check: &RouteCheck| match (
                        container,
                        check.container_service.as_deref(),
                        check.container_port,
                    ) {
                        (Some((repo, binding)), Some(service), Some(port)) => {
                            probe_guest_port_in_container(repo, binding, service, port)
                        }
                        _ => GuestPortState::Unavailable,
                    };
                    let host_holder = |port: u16| {
                        let listeners = effigy_containers::policy::ports::port_listeners(port);
                        (!listeners.is_empty()).then(|| {
                            listeners.iter().all(
                                effigy_containers::policy::ports::PortHolder::is_runtime_managed,
                            )
                        })
                    };
                    classify_502_backend(route, target, &guest_probe, &host_holder)
                }
                "503" | "504" => ProbeOutcome::Unhealthy(format!("answered {code}")),
                _ => ProbeOutcome::Ready,
            }
        }
        Observed::Absent(_) => ProbeOutcome::Unhealthy("probe produced no observation".to_owned()),
        Observed::Unknown(reason) => ProbeOutcome::Unhealthy(format!("unobservable: {reason}")),
    }
}

/// Authoritative guest listener state read from `/proc/net/tcp{,6}` inside the
/// target container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuestPortState {
    Listening,
    NotListening,
    Unavailable,
}

/// Direct TCP/HTTP exchange result against a gateway route's upstream target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendSocketExchange {
    ConnectionRefused,
    AnsweredOrHeld,
    ClosedWithoutReply,
}

/// Classifies an HTTP `502` response using independent backend/guest listener
/// evidence:
/// 1. Direct URL (no gateway target): the endpoint itself answered `502` -> `Unhealthy`.
/// 2. Gateway target refuses TCP -> `Unreachable`.
/// 3. Gateway target answers HTTP bytes or holds TCP open -> `Unhealthy`.
/// 4. Gateway target accepts TCP then closes with EOF/reset:
///    - Authoritative guest `/proc/net/tcp{,6}` check distinguishes an open
///      guest server resetting GET (`Listening` -> `Unhealthy`) from an unopened
///      guest (`NotListening` -> `Unreachable`) behind a runtime port-forwarder.
///    - When guest procfs is unavailable, only an affirmatively identified
///      non-runtime host process (`Some(false)`) proves the listener is open;
///      unavailable inventory (`None`) or a runtime forwarder (`Some(true)`) is
///      never turned into evidence that the listener opened.
fn classify_502_backend(
    route: &RouteCheck,
    target: Option<SocketAddr>,
    guest_probe: &dyn Fn(&RouteCheck) -> GuestPortState,
    host_holder: &dyn Fn(u16) -> Option<bool>,
) -> ProbeOutcome {
    let Some(target) = target else {
        return ProbeOutcome::Unhealthy("answered 502".to_owned());
    };
    let host = url_host(&route.url).unwrap_or("localhost");
    let path = url_path(&route.url);
    match probe_backend_socket(target, host, path) {
        BackendSocketExchange::ConnectionRefused => {
            ProbeOutcome::Unreachable("answered 502".to_owned())
        }
        BackendSocketExchange::AnsweredOrHeld => ProbeOutcome::Unhealthy("answered 502".to_owned()),
        BackendSocketExchange::ClosedWithoutReply => {
            match guest_probe(route) {
                GuestPortState::Listening => {
                    return ProbeOutcome::Unhealthy("answered 502".to_owned());
                }
                GuestPortState::NotListening => {
                    return ProbeOutcome::Unreachable("answered 502".to_owned());
                }
                GuestPortState::Unavailable => {}
            }
            if target.ip().is_loopback() && host_holder(target.port()) == Some(false) {
                ProbeOutcome::Unhealthy("answered 502".to_owned())
            } else {
                ProbeOutcome::Unreachable("answered 502".to_owned())
            }
        }
    }
}

/// Probes `target` directly with `GET <path>` and `Host: <host>`.
fn probe_backend_socket(target: SocketAddr, host: &str, path: &str) -> BackendSocketExchange {
    use std::io::{ErrorKind, Read, Write};
    let timeout = Duration::from_millis(500);
    let mut stream = match std::net::TcpStream::connect_timeout(&target, timeout) {
        Ok(stream) => stream,
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => {
            return BackendSocketExchange::ConnectionRefused;
        }
        Err(_) => return BackendSocketExchange::AnsweredOrHeld,
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return BackendSocketExchange::ClosedWithoutReply;
    }
    let mut buf = [0u8; 16];
    match stream.read(&mut buf) {
        Ok(0) => BackendSocketExchange::ClosedWithoutReply,
        Ok(_) => BackendSocketExchange::AnsweredOrHeld,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
            ) =>
        {
            BackendSocketExchange::ClosedWithoutReply
        }
        Err(_) => BackendSocketExchange::AnsweredOrHeld,
    }
}

/// Queries `/proc/net/tcp` and `/proc/net/tcp6` inside `service` to determine
/// whether `port` is currently in `TCP_LISTEN` (`0A`) state inside the guest.
///
/// Filtering happens inside the container via POSIX `sh` so the captured output
/// is bounded to a single token (`LISTEN` or `CLOSED`) even when the container
/// has thousands of connections.
fn probe_guest_port_in_container(
    repo: &Path,
    binding: &Binding,
    service: &str,
    port: u16,
) -> GuestPortState {
    let Ok(policy) = settlement::policy(repo, binding) else {
        return GuestPortState::Unavailable;
    };
    let script = guest_proc_net_tcp_filter_script(port, "/proc/net/tcp", "/proc/net/tcp6");
    let Ok(plan) = effigy_runtime::container_manager::compose_invocation_plan(
        repo,
        &policy,
        ["exec", "-T", service, "sh", "-c", script.as_str()],
        effigy_containers::ContainerAction::Exec,
        "managed run guest tcp probe",
    ) else {
        return GuestPortState::Unavailable;
    };
    let resolved_program =
        effigy_containers::compose::resolve_host_cli_program(&plan.program.to_string_lossy());
    let mut argv = Vec::with_capacity(plan.args.len() + 1);
    argv.push(resolved_program);
    argv.extend(plan.args);
    let observe = task_engine::observe_context(Duration::from_secs(3));
    let output = observe.probe_process(ProbeCommand {
        argv,
        cwd: repo.to_path_buf(),
        env: ["PATH", "HOME", "DOCKER_HOST", "COLIMA_HOME"]
            .into_iter()
            .filter_map(|key| {
                std::env::var_os(key).map(|value| (OsString::from(key), EnvValue::Plain(value)))
            })
            .collect::<BTreeMap<_, _>>(),
        deadline: Duration::from_secs(2),
        max_output: 64 * 1024,
    });
    match output {
        Observed::Verified(output, _) if output.exit.code == 0 => {
            let text = String::from_utf8_lossy(&output.output);
            parse_guest_port_probe_output(&text, output.truncated, port)
        }
        _ => GuestPortState::Unavailable,
    }
}

/// Builds a POSIX `sh` snippet that scans `tcp_path` and `tcp6_path` for `port`
/// in state `0A` (`TCP_LISTEN`) and prints `LISTEN` or `CLOSED`.
fn guest_proc_net_tcp_filter_script(port: u16, tcp_path: &str, tcp6_path: &str) -> String {
    let hex_upper = format!("{port:04X}");
    let hex_lower = format!("{port:04x}");
    format!(
        "h=0; f=0; \
         for file in {tcp} {tcp6}; do \
           [ -r \"$file\" ] || continue; \
           h=1; \
           while read -r sl local rem st rest; do \
             case \"$st:$local\" in \
               0A:*:{hex_upper}|0a:*:{hex_upper}|0A:*:{hex_lower}|0a:*:{hex_lower}) f=1; break ;; \
             esac; \
           done < \"$file\"; \
           [ \"$f\" = 1 ] && break; \
         done; \
         if [ \"$f\" = 1 ]; then echo LISTEN; elif [ \"$h\" = 1 ]; then echo CLOSED; fi",
        tcp = effigy_core::shell::shell_quote(tcp_path),
        tcp6 = effigy_core::shell::shell_quote(tcp6_path),
    )
}

/// Interprets the output of [`probe_guest_port_in_container`]. A truncated
/// capture that did not already prove `Listening` is always `Unavailable` and
/// is never interpreted as `NotListening`.
fn parse_guest_port_probe_output(text: &str, truncated: bool, port: u16) -> GuestPortState {
    let trimmed = text.trim();
    if trimmed == "LISTEN" || proc_net_tcp_port_is_listening(text, port) {
        return GuestPortState::Listening;
    }
    if truncated {
        return GuestPortState::Unavailable;
    }
    if trimmed == "CLOSED" || text.contains("local_address") {
        GuestPortState::NotListening
    } else {
        GuestPortState::Unavailable
    }
}

/// Parses Linux `/proc/net/tcp` and `/proc/net/tcp6` content for a socket on
/// `port` in state `0A` (`TCP_LISTEN`).
fn proc_net_tcp_port_is_listening(contents: &str, port: u16) -> bool {
    for line in contents.lines() {
        let mut fields = line.split_whitespace();
        let Some(_slot) = fields.next() else {
            continue;
        };
        let Some(local_addr) = fields.next() else {
            continue;
        };
        let Some(_rem_addr) = fields.next() else {
            continue;
        };
        let Some(state) = fields.next() else {
            continue;
        };
        if !state.eq_ignore_ascii_case("0A") {
            continue;
        }
        let Some((_, hex_port)) = local_addr.rsplit_once(':') else {
            continue;
        };
        if u16::from_str_radix(hex_port, 16) == Ok(port) {
            return true;
        }
    }
    false
}

/// The `--connect-to` pair for a private listener. curl keeps the URL's host
/// and port for the `Host` header and TLS SNI, and only the socket moves to
/// the listener, so the route keeps its identity.
fn connect_to(url: &str, listener: SocketAddr) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let authority = rest.split('/').next().unwrap_or(rest);
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => (host, port.parse().unwrap_or(default_port)),
        None => (authority, default_port),
    };
    // curl reads an IPv6 literal only inside brackets; `::1:port` is error 49.
    let address = match listener.ip() {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    format!("{host}:{port}:{address}:{}", listener.port())
}

/// Retries `attempt` until it succeeds, `deadline` passes or the run stops,
/// reporting each new observation once.
fn observe_until(
    run: &mut TaskRun,
    what: &str,
    deadline: Instant,
    stop: &mut dyn FnMut(&mut TaskRun) -> Result<Option<StopCause>, String>,
    attempt: &mut dyn FnMut(Instant) -> Result<(), String>,
) -> Result<(), NotReady> {
    let started = Instant::now();
    let mut backoff = Duration::from_millis(250);
    let mut last = String::new();
    loop {
        if let Some(cause) = stop(run).map_err(NotReady::Failed)? {
            return Err(NotReady::Stopped(cause));
        }
        let attempt_deadline = deadline.min(Instant::now() + Duration::from_secs(15));
        match attempt(attempt_deadline) {
            Ok(()) => {
                println!(
                    "[environment] ready: {what} after {}s",
                    started.elapsed().as_secs()
                );
                return Ok(());
            }
            Err(observed) => {
                if observed != last {
                    println!("[environment] waiting: {what}: {observed}");
                    last = observed;
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(NotReady::Failed(format!(
                "{what} was not ready within {}s of the environment coming up; last observed: {last}",
                deadline.saturating_duration_since(started).as_secs()
            )));
        }
        let wake = Instant::now() + backoff;
        while Instant::now() < wake.min(deadline) {
            if let Some(cause) = stop(run).map_err(NotReady::Failed)? {
                return Err(NotReady::Stopped(cause));
            }
            std::thread::sleep(POLL);
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().trim().to_owned()
}

fn find_program(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use effigy_core::managed_waits::WaitOn;

    /// The wait names the request being observed, not the whole URL: the
    /// readiness line a person reads (effigy#458).
    #[test]
    fn the_readiness_probe_names_its_request() {
        let route = health(
            "http://app.test/api/health".to_owned(),
            Duration::from_secs(1),
        );
        assert_eq!(route.probe_label().as_deref(), Some("GET /api/health"));
        let route = health("http://app.test".to_owned(), Duration::from_secs(1));
        assert_eq!(route.probe_label().as_deref(), Some("GET /"));
        assert_eq!(
            RouteHealth::new(&plan(std::env::temp_dir())).probe_label(),
            None
        );
    }

    /// The environment phase reads the containers its own `up` reported
    /// healthy from the record that `up` publishes.
    /// The owner reads the counts from the record the readiness publisher
    /// writes (`publish_phase`), and a host process an operator named
    /// `environment` cannot shadow the phase (effigy#458).
    #[test]
    fn the_environment_phase_reads_the_published_container_counts() {
        let repo = tempfile::tempdir().expect("repo");
        let plan = plan(repo.path().to_path_buf());
        let publisher =
            crate::runner::managed_wait::WaitPublisher::fixture(repo.path(), Some(&plan.name));
        assert_eq!(
            environment_counts(&plan, publisher.run_id()),
            None,
            "nothing is published yet"
        );

        // The readiness publisher's own write path.
        publisher.publish_phase(&effigy_core::managed_waits::EntryState {
            entry: "environment".to_owned(),
            phase: effigy_core::managed_waits::EntryPhase::Waiting,
            waiting_on: Some(WaitOn::Environment {
                healthy: Some(3),
                total: Some(4),
            }),
            not_started_because: None,
            detail: None,
            elapsed_ms: 12_000,
        });
        assert_eq!(environment_counts(&plan, publisher.run_id()), Some((3, 4)));

        // A host process that happens to be named `environment` is an entry,
        // not the phase, and never changes the counts.
        publisher.publish_hosts(&[effigy_core::managed_waits::EntryState {
            entry: "environment".to_owned(),
            phase: effigy_core::managed_waits::EntryPhase::Starting,
            waiting_on: Some(WaitOn::Probe {
                probe: "GET / -> 200".to_owned(),
            }),
            not_started_because: None,
            detail: None,
            elapsed_ms: 0,
        }]);
        assert_eq!(environment_counts(&plan, publisher.run_id()), Some((3, 4)));

        // The phase reporting ready ends the counts.
        publisher.settle_phase();
        assert_eq!(environment_counts(&plan, publisher.run_id()), None);
    }

    fn plan(repo: std::path::PathBuf) -> EnvironmentPlan {
        EnvironmentPlan {
            name: "app".to_owned(),
            project_name: "app".to_owned(),
            repo,
            binding: Binding::Inline {
                task: "dev".to_owned(),
            },
            up: "true".to_owned(),
            up_env: Vec::new(),
            borrowed: false,
            exec_probe: None,
            routes: Vec::new(),
            readiness_budget: Duration::from_secs(60),
            readiness_budget_explicit: false,
            ready_lines: Vec::new(),
            no_vm_cache_drop: false,
        }
    }

    #[test]
    fn first_line_keeps_only_the_headline() {
        assert_eq!(first_line("not ready\nmore"), "not ready");
        assert_eq!(first_line(""), "");
    }

    fn route_check(url: String, owner_workloads: Vec<String>) -> RouteCheck {
        RouteCheck {
            url,
            owner_workloads,
            container_service: None,
            container_port: None,
        }
    }

    fn health(url: String, budget: Duration) -> RouteHealth {
        RouteHealth {
            routes: vec![route_check(url, Vec::new())],
            ready_lines: vec!["ready: http://app.test".to_owned()],
            budget,
            explicit_budget: false,
            stall_budget: BUILD_STALL_BUDGET,
            cold_build_max_budget: COLD_BUILD_MAX_BUDGET,
            started: None,
            route_started: None,
            listener_opened: None,
            next_progress: None,
            next_at: None,
            backoff: Duration::from_millis(10),
            last: String::new(),
            private_listener: Box::new(|_| Ok(None)),
            probe: Box::new(default_route_probe),
        }
    }

    fn scripted_health(
        url: String,
        budget: Duration,
        explicit_budget: bool,
        stall_budget: Duration,
        probe: impl Fn(&RouteCheck, Option<SocketAddr>) -> Result<ProbeOutcome, String> + Send + 'static,
    ) -> RouteHealth {
        RouteHealth {
            explicit_budget,
            stall_budget,
            probe: Box::new(probe),
            ..health(url, budget)
        }
    }

    /// A route whose probes select their listener through `listener`, the
    /// same seam production fills with the selected private gateway.
    fn private_health(
        url: String,
        listener: impl Fn(bool) -> Result<Option<SocketAddr>, String> + Send + 'static,
    ) -> RouteHealth {
        RouteHealth {
            private_listener: Box::new(listener),
            ..health(url, Duration::from_secs(30))
        }
    }

    /// Serves one probe on `listener`: records the request it reads and
    /// answers 200.
    fn recording_route(listener: std::net::TcpListener) -> std::sync::mpsc::Receiver<String> {
        use std::io::{Read, Write};
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = [0u8; 2048];
            let read = stream.read(&mut request).unwrap_or(0);
            let _ = seen_tx.send(String::from_utf8_lossy(&request[..read]).into_owned());
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });
        seen_rx
    }

    /// Records the first bytes of one connection, then closes it: a plain
    /// peer that cannot finish a TLS handshake.
    fn hello_listener(listener: std::net::TcpListener) -> std::sync::mpsc::Receiver<Vec<u8>> {
        use std::io::Read;
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut hello = [0u8; 2048];
            let read = stream.read(&mut hello).unwrap_or(0);
            let _ = seen_tx.send(hello[..read].to_vec());
        });
        seen_rx
    }

    /// A route answers 503 until `serving` is set, then 200.
    fn route(serving: std::sync::Arc<std::sync::atomic::AtomicBool>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind route");
        let address = listener.local_addr().expect("route address");
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = [0u8; 1024];
                let _ = stream.read(&mut request);
                let ready = serving.load(std::sync::atomic::Ordering::Acquire);
                let status = if ready {
                    "200 OK"
                } else {
                    "503 Service Unavailable"
                };
                let _ = stream.write_all(
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .as_bytes(),
                );
                if ready {
                    return;
                }
            }
        });
        format!("http://{address}/")
    }

    /// A route the workloads serve answers only once they run: health stays
    /// pending without blocking, then turns ready (the deadlock that kept
    /// consumers on `health_wait = false`).
    ///
    /// The proof never reads elapsed time. Every reading of the poll's clock is
    /// five seconds after the last, so a backoff never holds back the next
    /// probe and a poll that waited for the route on its own would spend its
    /// budget and fail, not hang. What is left is the probe itself, a real curl
    /// against a real listener, which a busy machine can only make slower.
    #[test]
    fn route_health_waits_for_a_route_its_workloads_serve() {
        let serving = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut health = health(route(serving.clone()), Duration::from_secs(600));
        let liveness = WorkloadLiveness::default();
        let origin = Instant::now();
        let mut seconds = 0;
        let mut clock = || {
            seconds += 5;
            origin + Duration::from_secs(seconds)
        };
        // A probe that could not observe the route (a slow curl start-up)
        // leaves health pending too, so poll until one saw the 503.
        let mut polls = 0;
        while !health.last.contains("503") {
            polls += 1;
            assert!(polls <= 20, "the route never answered 503: {}", health.last);
            match health.poll_with_clock(&mut clock, &liveness) {
                Health::Pending => {}
                Health::Ready => panic!("ready while the workloads are not serving"),
                Health::Failed(reason) => panic!("{reason}"),
            }
        }
        serving.store(true, std::sync::atomic::Ordering::Release);
        let mut polls = 0;
        loop {
            match health.poll_with_clock(&mut clock, &liveness) {
                Health::Ready => break,
                Health::Pending => {
                    polls += 1;
                    assert!(polls <= 50, "never ready: {}", health.last);
                }
                Health::Failed(reason) => panic!("{reason}"),
            }
        }
        assert!(health.ready_lines.is_empty(), "ready lines print once");
    }

    /// A private listener answers the probe: curl connects to it while the
    /// request keeps the route's own `Host`. The name never resolves, so
    /// ordinary resolution would never reach this listener.
    #[test]
    fn the_private_gateway_probe_connects_to_the_listener_and_keeps_the_route() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind private listener");
        let address = listener.local_addr().expect("private address");
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = [0u8; 2048];
            let read = stream.read(&mut request).unwrap_or(0);
            let _ = seen_tx.send(String::from_utf8_lossy(&request[..read]).into_owned());
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });
        let curl = find_program("curl").expect("curl on PATH");
        let result = probe_route(&curl, "http://private-route.invalid", Some(address));
        assert_eq!(result, ProbeOutcome::Ready);
        let request = seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the private listener saw the probe");
        assert!(
            request
                .lines()
                .any(|line| line.eq_ignore_ascii_case("host: private-route.invalid")),
            "{request}"
        );
    }

    /// The HTTPS listener receives the route's SNI in the ClientHello. A plain
    /// peer cannot finish the handshake, so the probe reports no answer; the
    /// proof is the hello that reached the private port.
    #[test]
    fn the_private_https_probe_connects_to_the_https_listener_with_the_route_sni() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind private listener");
        let address = listener.local_addr().expect("private address");
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut hello = [0u8; 2048];
            let read = stream.read(&mut hello).unwrap_or(0);
            let _ = seen_tx.send(hello[..read].to_vec());
        });
        let curl = find_program("curl").expect("curl on PATH");
        let result = probe_route(&curl, "https://private-route.invalid", Some(address));
        assert!(
            matches!(result, ProbeOutcome::Unreachable(_)),
            "a plain peer cannot answer: {result:?}"
        );
        let hello = seen_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the private HTTPS listener saw the probe");
        assert!(
            hello
                .windows(b"private-route.invalid".len())
                .any(|window| window == b"private-route.invalid"),
            "the ClientHello names the route for SNI"
        );
    }

    /// Without a private selection the probe connects by the name's own
    /// resolution, so the shared gateway's readiness keeps its meaning.
    #[test]
    fn connect_to_names_the_route_port_and_the_private_listener() {
        let listener: SocketAddr = "127.0.0.1:41234".parse().expect("listener");
        assert_eq!(
            connect_to("http://app.test", listener),
            "app.test:80:127.0.0.1:41234"
        );
        assert_eq!(
            connect_to("https://app.test/api", listener),
            "app.test:443:127.0.0.1:41234"
        );
        assert_eq!(
            connect_to("https://app.test:8443", listener),
            "app.test:8443:127.0.0.1:41234"
        );
    }

    /// curl reads an IPv6 connect-to address only inside brackets; the
    /// unbracketed form is curl error 49 and the probe never reaches the
    /// listener.
    #[test]
    fn connect_to_brackets_an_ipv6_private_listener() {
        let listener: SocketAddr = "[::1]:12345".parse().expect("listener");
        assert_eq!(
            connect_to("http://app.test", listener),
            "app.test:80:[::1]:12345"
        );
    }

    /// The managed wait selects the private listener and probes through it:
    /// the route name never resolves, so the answer can only come from the
    /// selected listener, and the request keeps the route's `Host`.
    #[test]
    fn the_managed_probe_selects_the_private_listener_and_keeps_the_route() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind private listener");
        let address = listener.local_addr().expect("private address");
        let seen = recording_route(listener);
        let mut health = private_health("http://private-route.invalid".to_owned(), move |https| {
            Ok((!https).then_some(address))
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        let liveness = WorkloadLiveness::default();
        loop {
            match health.poll(&liveness) {
                Health::Ready => break,
                Health::Pending => assert!(Instant::now() < deadline, "never ready"),
                Health::Failed(reason) => panic!("{reason}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let request = seen
            .recv_timeout(Duration::from_secs(5))
            .expect("the selected listener saw the probe");
        assert!(
            request
                .lines()
                .any(|line| line.eq_ignore_ascii_case("host: private-route.invalid")),
            "{request}"
        );
    }

    /// The HTTPS path through the managed wait: the selected HTTPS listener
    /// receives the route's SNI. A plain peer cannot answer the handshake, so
    /// the wait stays pending with `000` rather than claiming the route.
    #[test]
    fn the_managed_probe_selects_the_private_https_listener_for_its_sni() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind private listener");
        let address = listener.local_addr().expect("private address");
        let hello = hello_listener(listener);
        let mut health = private_health("https://private-route.invalid".to_owned(), move |https| {
            Ok(https.then_some(address))
        });
        assert!(matches!(
            health.poll(&WorkloadLiveness::default()),
            Health::Pending
        ));
        assert!(health.last.contains("000"), "{}", health.last);
        let bytes = hello
            .recv_timeout(Duration::from_secs(5))
            .expect("the selected HTTPS listener saw the probe");
        assert!(
            bytes
                .windows(b"private-route.invalid".len())
                .any(|window| window == b"private-route.invalid"),
            "the ClientHello names the route for SNI"
        );
    }

    /// A selected private gateway with no usable endpoint fails the wait
    /// with the reason. The route answers 200 through ordinary resolution,
    /// so a fallback would be visible: the wait fails and never connects.
    #[test]
    fn an_unavailable_private_endpoint_fails_without_ordinary_resolution() {
        let ordinary = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ordinary route");
        let port = ordinary.local_addr().expect("ordinary address").port();
        let (connected_tx, connected_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if ordinary.accept().is_ok() {
                let _ = connected_tx.send(());
            }
        });
        let mut health = private_health(format!("http://127.0.0.1:{port}"), |_| {
            Err("the private gateway selected by `EFFIGY_GATEWAY_PRIVATE_STATE_ROOT` has no verified state".to_owned())
        });
        let Health::Failed(reason) = health.poll(&WorkloadLiveness::default()) else {
            panic!("an unavailable private endpoint fails the wait");
        };
        assert!(
            reason.contains("cannot be probed") && reason.contains("no verified state"),
            "{reason}"
        );
        assert!(
            connected_rx.try_recv().is_err(),
            "the wait never fell back to ordinary resolution"
        );
    }

    #[test]
    fn the_private_selection_is_read_from_the_selected_root_only() {
        use crate::runner::gateway_client::{
            paths::PRIVATE_STATE_ROOT_ENV, private_route_probe_listener_at,
        };
        assert_eq!(private_route_probe_listener_at(None, false), Ok(None));
        assert_eq!(private_route_probe_listener_at(None, true), Ok(None));
        let root = tempfile::tempdir().expect("private root");
        for https in [false, true] {
            let error = private_route_probe_listener_at(Some(root.path()), https)
                .expect_err("a selected root with no running host is refused");
            assert!(error.contains(PRIVATE_STATE_ROOT_ENV), "{error}");
        }
    }

    #[test]
    fn managed_readiness_reaches_a_verified_selected_private_gateway() {
        use crate::runner::gateway_client::{
            desired::DesiredRoute,
            paths::{private_paths, PRIVATE_STATE_ROOT_ENV},
            register_routes_sync,
            tests::{gateway_state, RunningHost},
        };
        let root = gateway_state("mr");
        let paths = private_paths(root.path());
        let mut host = RunningHost::spawn(root.path());
        host.wait_until_ready();
        let _selected = effigy_test_support::env::ScopedEnv::set_many(&[(
            PRIVATE_STATE_ROOT_ENV,
            root.path().as_os_str().to_owned(),
        )]);
        let upstream = std::net::TcpListener::bind("127.0.0.1:0").expect("bind HTTP upstream");
        let target = upstream.local_addr().unwrap().to_string();
        let desired =
            DesiredRoute::http("private-route.test", &target, "managed-readiness", "task");
        register_routes_sync(&paths, root.path(), &[desired]).expect("publish private HTTP route");
        let seen = recording_route(upstream);
        let mut plan = plan(root.path().to_owned());
        plan.routes = vec![route_check(
            "http://private-route.test".to_owned(),
            Vec::new(),
        )];
        let mut route = RouteHealth::new(&plan);
        let liveness = WorkloadLiveness::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match route.poll(&liveness) {
                Health::Ready => break,
                Health::Pending => {
                    assert!(Instant::now() < deadline, "never ready: {}", route.last)
                }
                Health::Failed(reason) => panic!("{reason}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let request = seen
            .recv_timeout(Duration::from_secs(5))
            .expect("the selected host proxied the probe");
        assert!(
            request
                .lines()
                .any(|line| line.eq_ignore_ascii_case("host: private-route.test")),
            "{request}"
        );

        host.finish();
        let Health::Failed(reason) = RouteHealth::new(&plan).poll(&liveness) else {
            panic!("a stopped selected gateway fails the wait");
        };
        assert!(reason.contains("cannot be probed"), "{reason}");
    }

    #[test]
    fn route_health_fails_at_its_budget_with_what_it_saw() {
        let serving = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut health = health(route(serving), Duration::ZERO);
        let Health::Failed(reason) = health.poll(&WorkloadLiveness::default()) else {
            panic!("a spent budget fails");
        };
        assert!(reason.contains("503"), "{reason}");
    }

    fn live_workload(name: &str, exec: bool, last_activity: Instant) -> WorkloadActivity {
        WorkloadActivity {
            name: name.to_owned(),
            alive: true,
            exit: None,
            exec,
            last_activity: Some(last_activity),
        }
    }

    fn exited_workload(
        name: &str,
        exec: bool,
        code: i32,
        last_activity: Instant,
    ) -> WorkloadActivity {
        WorkloadActivity {
            name: name.to_owned(),
            alive: false,
            exit: Some(code),
            exec,
            last_activity: Some(last_activity),
        }
    }

    #[test]
    fn cold_build_past_default_budget_succeeds_once_listener_opens() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let ready = Arc::new(AtomicBool::new(false));
        let probe_ready = ready.clone();
        let mut health = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            move |_, _| {
                if probe_ready.load(Ordering::Acquire) {
                    Ok(ProbeOutcome::Ready)
                } else {
                    Ok(ProbeOutcome::Unreachable("answered 502".to_owned()))
                }
            },
        );
        let start = Instant::now();
        for secs in [0_u64, 30, 65, 180, 300, 400] {
            let now = start + Duration::from_secs(secs);
            let liveness = WorkloadLiveness {
                workloads: vec![
                    live_workload("api", true, now),
                    // Even if `web` finished starting and is quiet, `api` owns `api.acme.test`.
                    live_workload("web", true, start),
                ],
            };
            assert!(
                matches!(health.poll_at(now, &liveness), Health::Pending),
                "cold build at {secs}s should stay pending while owning workload is active"
            );
        }
        ready.store(true, Ordering::Release);
        let finish = start + Duration::from_secs(409);
        let liveness = WorkloadLiveness {
            workloads: vec![
                live_workload("api", true, finish),
                live_workload("web", true, start),
            ],
        };
        assert!(matches!(health.poll_at(finish, &liveness), Health::Ready));
    }

    #[test]
    fn workload_crash_during_health_wait_fails_fast() {
        let mut health = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            |_, _| Ok(ProbeOutcome::Unreachable("answered 502".to_owned())),
        );
        let start = Instant::now();
        let alive = WorkloadLiveness {
            workloads: vec![live_workload("api", true, start)],
        };
        assert!(matches!(health.poll_at(start, &alive), Health::Pending));

        // Fail fast even before the next probe backoff is due.
        let crashed = WorkloadLiveness {
            workloads: vec![exited_workload("api", true, 101, start)],
        };
        let Health::Failed(reason) = health.poll_at(start + Duration::from_millis(20), &crashed)
        else {
            panic!("workload crash must fail fast");
        };
        assert!(reason.contains("`api` exited with code 101"), "{reason}");
        assert!(reason.contains("answered 502"), "{reason}");
    }

    #[test]
    fn all_workloads_exiting_cleanly_before_route_answers_fails_fast() {
        let mut health = scripted_health(
            "https://app.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            |_, _| Ok(ProbeOutcome::Unreachable("answered 502".to_owned())),
        );
        let start = Instant::now();
        // In a no-metadata multi-workload manifest (empty `owner_workloads`),
        // a legitimate one-shot sibling exiting 0 while the compiling owner
        // remains alive is preserved; once all relevant workloads exit before
        // the route answers, health_wait fails fast immediately.
        let one_still_alive = WorkloadLiveness {
            workloads: vec![
                exited_workload("migrate", true, 0, start),
                live_workload("api", true, start + Duration::from_secs(90)),
            ],
        };
        assert!(matches!(
            health.poll_at(start, &one_still_alive),
            Health::Pending
        ));
        assert!(matches!(
            health.poll_at(start + Duration::from_secs(90), &one_still_alive),
            Health::Pending
        ));

        let all_exited = WorkloadLiveness {
            workloads: vec![
                exited_workload("migrate", true, 0, start),
                exited_workload("api", true, 0, start + Duration::from_secs(90)),
            ],
        };
        let Health::Failed(reason) = health.poll_at(start + Duration::from_secs(91), &all_exited)
        else {
            panic!("all relevant workloads exiting before route answers must fail fast");
        };
        assert!(
            reason.contains("all managed workloads exited before it answered"),
            "{reason}"
        );
        assert!(reason.contains("answered 502"), "{reason}");
    }

    #[test]
    fn unhealthy_route_after_listener_opens_fails_at_budget() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let opened = Arc::new(AtomicBool::new(false));
        let probe_opened = opened.clone();
        let mut health = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            move |_, _| {
                if probe_opened.load(Ordering::Acquire) {
                    Ok(ProbeOutcome::Unhealthy("answered 503".to_owned()))
                } else {
                    Ok(ProbeOutcome::Unreachable("answered 502".to_owned()))
                }
            },
        );
        let start = Instant::now();
        for secs in [0_u64, 100, 190] {
            let now = start + Duration::from_secs(secs);
            let liveness = WorkloadLiveness {
                workloads: vec![live_workload("api", true, now)],
            };
            assert!(matches!(health.poll_at(now, &liveness), Health::Pending));
        }
        // Listener opens at t=200s and answers 503; the 60s readiness clock starts now.
        opened.store(true, Ordering::Release);
        let t_open = start + Duration::from_secs(200);
        let liveness = WorkloadLiveness {
            workloads: vec![live_workload("api", true, t_open)],
        };
        assert!(matches!(health.poll_at(t_open, &liveness), Health::Pending));

        let t_before_deadline = start + Duration::from_secs(259);
        assert!(matches!(
            health.poll_at(t_before_deadline, &liveness),
            Health::Pending
        ));

        let t_deadline = start + Duration::from_secs(260);
        let Health::Failed(reason) = health.poll_at(t_deadline, &liveness) else {
            panic!("unhealthy route after listener opens must fail at budget");
        };
        assert!(
            reason.contains("within 60s after its listener became reachable"),
            "{reason}"
        );
        assert!(reason.contains("answered 503"), "{reason}");
    }

    #[test]
    fn explicit_health_wait_timeout_enforces_hard_deadline_even_while_building() {
        let mut health = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            true,
            Duration::from_secs(300),
            |_, _| Ok(ProbeOutcome::Unreachable("answered 502".to_owned())),
        );
        let start = Instant::now();
        let active = |secs: u64| WorkloadLiveness {
            workloads: vec![live_workload(
                "api",
                true,
                start + Duration::from_secs(secs),
            )],
        };
        assert!(matches!(health.poll_at(start, &active(0)), Health::Pending));
        assert!(matches!(
            health.poll_at(start + Duration::from_secs(59), &active(59)),
            Health::Pending
        ));
        let Health::Failed(reason) = health.poll_at(start + Duration::from_secs(60), &active(60))
        else {
            panic!("explicit timeout must fail at configured deadline");
        };
        assert!(
            reason.contains("within 60s of the workloads starting"),
            "{reason}"
        );
        assert!(reason.contains("answered 502"), "{reason}");
    }

    #[test]
    fn stalled_workload_with_no_output_fails_closed_at_stall_window() {
        let mut health = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            |_, _| Ok(ProbeOutcome::Unreachable("answered 502".to_owned())),
        );
        let start = Instant::now();
        let silent = WorkloadLiveness {
            workloads: vec![live_workload("api", true, start)],
        };
        assert!(matches!(health.poll_at(start, &silent), Health::Pending));
        assert!(matches!(
            health.poll_at(start + Duration::from_secs(299), &silent),
            Health::Pending
        ));
        let Health::Failed(reason) = health.poll_at(start + Duration::from_secs(300), &silent)
        else {
            panic!("stalled workload must fail closed");
        };
        assert!(
            reason.contains(
                "managed workloads produced no output for 300s while waiting for the listener to open"
            ),
            "{reason}"
        );
        assert!(reason.contains("answered 502"), "{reason}");
    }

    #[test]
    fn flapping_listener_keeps_readiness_clock_after_opening() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let unhealthy = Arc::new(AtomicBool::new(true));
        let probe_unhealthy = unhealthy.clone();
        let mut health = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            move |_, _| {
                if probe_unhealthy.load(Ordering::Acquire) {
                    Ok(ProbeOutcome::Unhealthy("answered 503".to_owned()))
                } else {
                    Ok(ProbeOutcome::Unreachable("answered 502".to_owned()))
                }
            },
        );
        let start = Instant::now();
        let active = |secs: u64| WorkloadLiveness {
            workloads: vec![live_workload(
                "api",
                true,
                start + Duration::from_secs(secs),
            )],
        };
        // Listener opens at t=0 with 503, then flaps back to 502 at t=10s.
        assert!(matches!(health.poll_at(start, &active(0)), Health::Pending));
        unhealthy.store(false, Ordering::Release);
        assert!(matches!(
            health.poll_at(start + Duration::from_secs(10), &active(10)),
            Health::Pending
        ));
        let Health::Failed(reason) = health.poll_at(start + Duration::from_secs(60), &active(60))
        else {
            panic!("flapping listener must still expire at budget from first open");
        };
        assert!(
            reason.contains("within 60s after its listener became reachable"),
            "{reason}"
        );
        assert!(reason.contains("answered 502"), "{reason}");
    }

    /// A backend listener registered on a real gateway that closes synthetic
    /// `HEAD /` / `Host: localhost` requests while answering HTTP 502 to the
    /// route's actual `GET /` must be classified as reachable/unhealthy so the
    /// 60s post-listener budget starts and fails closed even while workloads
    /// keep logging. Conversely, a closed port is `ConfirmedClosed` and an
    /// accept-then-EOF port forwarder is `Inconclusive`.
    #[test]
    fn gateway_registered_502_backend_closing_synthetic_head_fails_at_budget() {
        use crate::runner::gateway_client::{
            desired::DesiredRoute,
            paths::{private_paths, PRIVATE_STATE_ROOT_ENV},
            register_routes_sync,
            tests::{gateway_state, RunningHost},
        };
        use std::io::{Read, Write};

        // 1. Distinguish ConnectionRefused vs ClosedWithoutReply directly, and verify
        //    classify_502_backend for an application listener closing GET with EOF.
        let eof_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind eof listener");
        let eof_addr = eof_listener.local_addr().expect("eof addr");
        std::thread::spawn(move || {
            for stream in eof_listener.incoming().take(8) {
                let Ok(stream) = stream else { return };
                drop(stream);
            }
        });
        assert_eq!(
            probe_backend_socket(eof_addr, "private-502.test", "/"),
            BackendSocketExchange::ClosedWithoutReply
        );
        let closed_addr = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").expect("bind temp");
            l.local_addr().expect("temp addr")
        };
        assert_eq!(
            probe_backend_socket(closed_addr, "private-502.test", "/"),
            BackendSocketExchange::ConnectionRefused
        );

        // 2. Real private gateway + listening backend that closes synthetic HEAD /
        //    or Host: localhost with EOF, while answering HTTP 502 to GET / with
        //    Host: private-502.test.
        let root = gateway_state("mr502");
        let paths = private_paths(root.path());
        let mut host = RunningHost::spawn(root.path());
        host.wait_until_ready();
        let _selected = effigy_test_support::env::ScopedEnv::set_many(&[(
            PRIVATE_STATE_ROOT_ENV,
            root.path().as_os_str().to_owned(),
        )]);

        let upstream = std::net::TcpListener::bind("127.0.0.1:0").expect("bind 502 upstream");
        let target = upstream.local_addr().expect("upstream addr");
        std::thread::spawn(move || {
            for stream in upstream.incoming().take(8) {
                let Ok(mut stream) = stream else { return };
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap_or(0);
                let text = String::from_utf8_lossy(&req[..n]);
                let is_route_get = text.starts_with("GET ")
                    && text
                        .lines()
                        .any(|line| line.eq_ignore_ascii_case("host: private-502.test"));
                if !is_route_get {
                    // Reject/close synthetic HEAD / Host: localhost requests with EOF.
                    drop(stream);
                    continue;
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        let desired = DesiredRoute::http(
            "private-502.test",
            &target.to_string(),
            "managed-readiness-502",
            "task",
        );
        register_routes_sync(&paths, root.path(), &[desired]).expect("publish 502 route");

        let mut env_plan = plan(root.path().to_owned());
        env_plan.routes = vec![route_check(
            "http://private-502.test/".to_owned(),
            Vec::new(),
        )];
        let mut route = RouteHealth::new(&env_plan);
        let start = Instant::now();
        let active = |secs: u64| WorkloadLiveness {
            workloads: vec![live_workload(
                "api",
                true,
                start + Duration::from_secs(secs),
            )],
        };
        assert!(matches!(route.poll_at(start, &active(0)), Health::Pending));
        assert!(
            route.listener_opened.is_some(),
            "registered gateway 502 backend answering GET must start the 60s readiness clock"
        );
        let Health::Failed(reason) = route.poll_at(start + Duration::from_secs(60), &active(60))
        else {
            panic!("registered gateway 502 backend must fail at 60s budget even while logging");
        };
        assert!(
            reason.contains("within 60s after its listener became reachable"),
            "{reason}"
        );
        assert!(reason.contains("answered 502"), "{reason}");

        // 3. Real private gateway + listening backend that closes EVERY GET connection
        //    with EOF without replying: gateway returns 502 and direct GET gets EOF,
        //    yet because the port holder is not a runtime port-forwarder the 60s
        //    post-listener clock still starts and fails closed even while logging.
        let eof_desired = DesiredRoute::http(
            "private-eof.test",
            &eof_addr.to_string(),
            "managed-readiness-eof",
            "task",
        );
        register_routes_sync(&paths, root.path(), &[eof_desired]).expect("publish eof route");
        let mut eof_plan = plan(root.path().to_owned());
        eof_plan.routes = vec![route_check(
            "http://private-eof.test/".to_owned(),
            Vec::new(),
        )];
        let mut eof_route = RouteHealth::new(&eof_plan);
        assert!(matches!(
            eof_route.poll_at(start, &active(0)),
            Health::Pending
        ));
        assert!(
            eof_route.listener_opened.is_some(),
            "registered gateway backend closing GET with EOF must start the 60s readiness clock"
        );
        let Health::Failed(reason) =
            eof_route.poll_at(start + Duration::from_secs(60), &active(60))
        else {
            panic!("registered gateway backend closing GET must fail at 60s budget");
        };
        assert!(
            reason.contains("within 60s after its listener became reachable"),
            "{reason}"
        );
        assert!(reason.contains("answered 502"), "{reason}");
        host.finish();
    }

    /// When a route has manifest-proven owning workloads, the owning workload
    /// exiting with code 0 before opening its listener fails fast immediately
    /// even while sibling workloads (`front`, `jobs`) stay alive and logging,
    /// whereas a legitimate one-shot non-owner sibling (`migrate`) exiting 0 is
    /// preserved.
    #[test]
    fn owning_workload_exiting_zero_fails_fast_while_oneshot_sibling_is_preserved() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let start = Instant::now();

        // 1. Serving workload `api` exits 0 while `front` and `jobs` remain alive and logging:
        //    must fail fast immediately.
        let mut owned_fail = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            |_, _| Ok(ProbeOutcome::Unreachable("answered 502".to_owned())),
        );
        owned_fail.routes[0].owner_workloads = vec!["api".to_owned()];
        let initial = WorkloadLiveness {
            workloads: vec![
                live_workload("front", true, start),
                live_workload("api", true, start),
                live_workload("jobs", true, start),
            ],
        };
        assert!(matches!(
            owned_fail.poll_at(start, &initial),
            Health::Pending
        ));
        let api_exited_zero = WorkloadLiveness {
            workloads: vec![
                live_workload("front", true, start + Duration::from_secs(2)),
                exited_workload("api", true, 0, start),
                live_workload("jobs", true, start + Duration::from_secs(2)),
            ],
        };
        let Health::Failed(reason) =
            owned_fail.poll_at(start + Duration::from_secs(2), &api_exited_zero)
        else {
            panic!("owning workload exiting 0 before listener opens must fail fast");
        };
        assert!(
            reason.contains("owning workload `api` exited before it answered"),
            "{reason}"
        );
        assert!(reason.contains("answered 502"), "{reason}");

        // 2. Legitimate one-shot sibling `migrate` exits 0 while owning workload `api` is still
        //    compiling: must keep waiting and succeed once `api` opens.
        let ready = Arc::new(AtomicBool::new(false));
        let probe_ready = ready.clone();
        let mut oneshot_ok = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            move |_, _| {
                if probe_ready.load(Ordering::Acquire) {
                    Ok(ProbeOutcome::Ready)
                } else {
                    Ok(ProbeOutcome::Unreachable("answered 502".to_owned()))
                }
            },
        );
        oneshot_ok.routes[0].owner_workloads = vec!["api".to_owned()];
        let migrate_done = WorkloadLiveness {
            workloads: vec![
                exited_workload("migrate", true, 0, start),
                live_workload("api", true, start + Duration::from_secs(120)),
                live_workload("front", true, start),
            ],
        };
        assert!(matches!(
            oneshot_ok.poll_at(start + Duration::from_secs(120), &migrate_done),
            Health::Pending
        ));
        ready.store(true, Ordering::Release);
        let ready_at = start + Duration::from_secs(126);
        let migrate_done_ready = WorkloadLiveness {
            workloads: vec![
                exited_workload("migrate", true, 0, start),
                live_workload("api", true, ready_at),
                live_workload("front", true, start),
            ],
        };
        assert!(matches!(
            oneshot_ok.poll_at(ready_at, &migrate_done_ready),
            Health::Ready
        ));
    }

    /// An unmatched root domain (e.g. `https://acme.test/` with `front`, `admin`,
    /// `api`, and `jobs` workloads) must allow `front`'s cold build to finish even
    /// while quiet siblings (`jobs`, `admin`) produce no output past 300s, and a
    /// coincidental one-shot workload exiting 0 must not fail it. At the same time,
    /// a host watcher cannot mask silent container workloads, and a broken route
    /// whose listener never opens is still bounded by `cold_build_max_budget`.
    #[test]
    fn unmatched_root_domain_cold_build_succeeds_with_quiet_siblings_and_caps_stalled_route() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        let start = Instant::now();

        // Case 1: Root domain `https://acme.test/` with actively compiling `front`
        // and quiet siblings (`jobs`, `admin`, `api`) past 300s -> must succeed at 409s.
        let ready = Arc::new(AtomicBool::new(false));
        let probe_ready = ready.clone();
        let mut root_health = scripted_health(
            "https://acme.test/".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            move |_, _| {
                if probe_ready.load(Ordering::Acquire) {
                    Ok(ProbeOutcome::Ready)
                } else {
                    Ok(ProbeOutcome::Unreachable("answered 502".to_owned()))
                }
            },
        );
        for secs in [0_u64, 65, 180, 310, 400] {
            let now = start + Duration::from_secs(secs);
            let liveness = WorkloadLiveness {
                workloads: vec![
                    live_workload("front", true, now),
                    live_workload("admin", true, start),
                    live_workload("api", true, start),
                    live_workload("jobs", true, start),
                ],
            };
            assert!(
                matches!(root_health.poll_at(now, &liveness), Health::Pending),
                "unmatched root route at {secs}s must stay pending while `front` is compiling"
            );
        }
        ready.store(true, Ordering::Release);
        let finish = start + Duration::from_secs(409);
        let liveness = WorkloadLiveness {
            workloads: vec![
                live_workload("front", true, finish),
                live_workload("admin", true, start),
                live_workload("api", true, start),
                live_workload("jobs", true, start),
            ],
        };
        assert!(matches!(
            root_health.poll_at(finish, &liveness),
            Health::Ready
        ));

        // Case 2: Host watcher logging cannot mask silent container exec workloads.
        let mut host_noisy = scripted_health(
            "https://acme.test/".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            |_, _| Ok(ProbeOutcome::Unreachable("answered 502".to_owned())),
        );
        let liveness_host_noisy = |secs: u64| WorkloadLiveness {
            workloads: vec![
                live_workload("api", true, start),
                live_workload("watcher", false, start + Duration::from_secs(secs)),
            ],
        };
        assert!(matches!(
            host_noisy.poll_at(start, &liveness_host_noisy(0)),
            Health::Pending
        ));
        let Health::Failed(reason) =
            host_noisy.poll_at(start + Duration::from_secs(300), &liveness_host_noisy(300))
        else {
            panic!("host watcher must not mask stalled container workload");
        };
        assert!(
            reason.contains("managed workloads produced no output for 300s"),
            "{reason}"
        );

        // Case 3: Even when an unrelated container sibling keeps logging forever,
        // a route whose listener never opens is bounded by `cold_build_max_budget`.
        let mut capped = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            |_, _| Ok(ProbeOutcome::Unreachable("answered 502".to_owned())),
        );
        let noisy_sibling = |secs: u64| WorkloadLiveness {
            workloads: vec![
                live_workload("api", true, start),
                live_workload("web", true, start + Duration::from_secs(secs)),
            ],
        };
        assert!(matches!(
            capped.poll_at(start, &noisy_sibling(0)),
            Health::Pending
        ));
        let Health::Failed(reason) =
            capped.poll_at(start + COLD_BUILD_MAX_BUDGET, &noisy_sibling(1800))
        else {
            panic!("stalled route with noisy sibling must fail closed at cold_build_max_budget");
        };
        assert!(
            reason.contains("within 1800s while waiting for its listener to open"),
            "{reason}"
        );
    }

    /// Parses Linux `/proc/net/tcp` and `/proc/net/tcp6` to distinguish a
    /// listening guest socket (`0A`) from non-listening states (`01`, `06`).
    #[test]
    fn proc_net_tcp_port_is_listening_distinguishes_listen_from_other_states() {
        let procfs = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0BB8 00000000:0000 01 00000000:00000000 00:00000000 00000000     0        0 100 1 0 100 0 0 10 0
   1: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 101 1 0 100 0 0 10 0
   2: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 102 1 0 100 0 0 10 0
";
        // 0x0BB8 = 3000 is ESTABLISHED (01), not LISTEN (0A).
        assert!(!proc_net_tcp_port_is_listening(procfs, 3000));
        // 0x1435 = 5173 is LISTEN (0A) on IPv4.
        assert!(proc_net_tcp_port_is_listening(procfs, 5173));
        // 0x1F90 = 8080 is LISTEN (0A) on IPv6.
        assert!(proc_net_tcp_port_is_listening(procfs, 8080));
        // Unbound port.
        assert!(!proc_net_tcp_port_is_listening(procfs, 9000));
    }

    /// A truncated procfs capture must never be treated as `NotListening`, and
    /// the in-container POSIX filter finds an IPv6 listener even when `/proc/net/tcp`
    /// alone exceeds the 64 KiB capture limit.
    #[test]
    fn guest_port_probe_handles_truncation_and_listeners_beyond_64kib() {
        let header = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";
        let mut big_tcp = String::from(header);
        for i in 0..800 {
            big_tcp.push_str(&format!(
                "  {i}: 0100007F:9000 0100007F:9001 01 00000000:00000000 00:00000000 00000000 0 0 {i} 1 0 100 0 0 10 0\n"
            ));
        }
        assert!(
            big_tcp.len() > 64 * 1024,
            "fixture must exceed 64 KiB capture limit"
        );

        // 1. If a raw capture was truncated before seeing the listener, report Unavailable
        //    rather than falsely claiming NotListening.
        assert_eq!(
            parse_guest_port_probe_output(&big_tcp[..64 * 1024], true, 8080),
            GuestPortState::Unavailable
        );
        assert_eq!(
            parse_guest_port_probe_output(&big_tcp, false, 8080),
            GuestPortState::NotListening
        );

        // 2. The in-container POSIX filter scans both files completely and emits a single
        //    bounded token, finding an IPv6 listener on port 8080 (`1F90`) beyond 64 KiB.
        let dir = tempfile::tempdir().expect("procfs fixture");
        let tcp_path = dir.path().join("tcp");
        let tcp6_path = dir.path().join("tcp6");
        std::fs::write(&tcp_path, &big_tcp).expect("write tcp");
        let tcp6 = format!(
            "{header}   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 999 1 0 100 0 0 10 0\n"
        );
        std::fs::write(&tcp6_path, &tcp6).expect("write tcp6");

        let script = guest_proc_net_tcp_filter_script(
            8080,
            tcp_path.to_str().expect("tcp path"),
            tcp6_path.to_str().expect("tcp6 path"),
        );
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .expect("run guest filter script");
        assert!(out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            parse_guest_port_probe_output(&stdout, false, 8080),
            GuestPortState::Listening
        );

        let closed_script = guest_proc_net_tcp_filter_script(
            9999,
            tcp_path.to_str().expect("tcp path"),
            tcp6_path.to_str().expect("tcp6 path"),
        );
        let closed_out = std::process::Command::new("/bin/sh")
            .args(["-c", &closed_script])
            .output()
            .expect("run guest filter script for closed port");
        assert!(closed_out.status.success());
        let closed_stdout = String::from_utf8_lossy(&closed_out.stdout);
        assert_eq!(
            parse_guest_port_probe_output(&closed_stdout, false, 9999),
            GuestPortState::NotListening
        );
    }

    /// Behind a container runtime forwarder that accepts TCP and closes with
    /// EOF, authoritative guest listener observation distinguishes:
    /// 1. An unopened guest (`NotListening`) -> `Unreachable`, allowing cold builds past 60s.
    /// 2. An open-and-resetting guest (`Listening`) -> `Unhealthy`, starting the 60s clock.
    /// 3. Unavailable host inventory (no listener inventory) + unavailable guest probe ->
    ///    never turns unavailable inventory into `ConfirmedOpen`, allowing cold builds past 60s.
    #[test]
    fn runtime_forwarder_eof_distinguishes_open_and_unopened_guest_and_unavailable_inventory() {
        let forwarder = std::net::TcpListener::bind("127.0.0.1:0").expect("bind forwarder");
        let forwarder_addr = forwarder.local_addr().expect("forwarder addr");
        std::thread::spawn(move || {
            for stream in forwarder.incoming().take(12) {
                let Ok(stream) = stream else { return };
                drop(stream);
            }
        });
        let check = RouteCheck {
            url: "https://api.acme.test/health".to_owned(),
            owner_workloads: vec!["api".to_owned()],
            container_service: Some("workspace".to_owned()),
            container_port: Some(3000),
        };
        let start = Instant::now();
        let active = |secs: u64| WorkloadLiveness {
            workloads: vec![live_workload(
                "api",
                true,
                start + Duration::from_secs(secs),
            )],
        };

        // 1. Unopened guest behind a runtime forwarder: stays Unreachable past 60s.
        let mut unopened = scripted_health(
            check.url.clone(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            move |route, _| {
                Ok(classify_502_backend(
                    route,
                    Some(forwarder_addr),
                    &|_| GuestPortState::NotListening,
                    &|_| Some(true),
                ))
            },
        );
        unopened.routes[0] = check.clone();
        assert!(matches!(
            unopened.poll_at(start, &active(0)),
            Health::Pending
        ));
        assert!(
            unopened.listener_opened.is_none(),
            "unopened guest behind runtime forwarder must not start the 60s clock"
        );
        assert!(matches!(
            unopened.poll_at(start + Duration::from_secs(120), &active(120)),
            Health::Pending
        ));

        // 2. Open-and-resetting guest behind the same runtime forwarder: starts 60s clock
        //    and fails closed at 60s even while the workload keeps logging.
        let mut open_resetting = scripted_health(
            check.url.clone(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            move |route, _| {
                Ok(classify_502_backend(
                    route,
                    Some(forwarder_addr),
                    &|_| GuestPortState::Listening,
                    &|_| Some(true),
                ))
            },
        );
        open_resetting.routes[0] = check.clone();
        assert!(matches!(
            open_resetting.poll_at(start, &active(0)),
            Health::Pending
        ));
        assert!(
            open_resetting.listener_opened.is_some(),
            "open guest resetting GET behind runtime forwarder must start the 60s clock"
        );
        let Health::Failed(reason) =
            open_resetting.poll_at(start + Duration::from_secs(60), &active(60))
        else {
            panic!("open-and-resetting guest must fail at 60s budget even while logging");
        };
        assert!(
            reason.contains("within 60s after its listener became reachable"),
            "{reason}"
        );

        // 3. Unavailable host inventory (e.g. `lsof` missing -> `None`) + unavailable guest
        //    probe + EOF: must NOT treat unavailable inventory as an open listener.
        let mut unavailable_inventory = scripted_health(
            check.url.clone(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            move |route, _| {
                Ok(classify_502_backend(
                    route,
                    Some(forwarder_addr),
                    &|_| GuestPortState::Unavailable,
                    &|_| None,
                ))
            },
        );
        unavailable_inventory.routes[0] = check;
        assert!(matches!(
            unavailable_inventory.poll_at(start, &active(0)),
            Health::Pending
        ));
        assert!(
            unavailable_inventory.listener_opened.is_none(),
            "unavailable port inventory must not be treated as proof that the listener opened"
        );
        assert!(matches!(
            unavailable_inventory.poll_at(start + Duration::from_secs(120), &active(120)),
            Health::Pending
        ));
    }

    /// A route that becomes ready only after the explicit or post-listener
    /// deadline has already elapsed — including a synchronous probe that starts
    /// before the deadline and completes after it — must fail closed rather
    /// than accepting late readiness.
    #[test]
    fn late_ready_after_deadline_fails_closed() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        };

        // 1. Explicit 60s hard deadline: 502 at 59s, flips to Ready at 61s, polled at 64s.
        let ready = Arc::new(AtomicBool::new(false));
        let probe_ready = ready.clone();
        let mut explicit = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            true,
            Duration::from_secs(300),
            move |_, _| {
                if probe_ready.load(Ordering::Acquire) {
                    Ok(ProbeOutcome::Ready)
                } else {
                    Ok(ProbeOutcome::Unreachable("answered 502".to_owned()))
                }
            },
        );
        let start = Instant::now();
        let active = |secs: u64| WorkloadLiveness {
            workloads: vec![live_workload(
                "api",
                true,
                start + Duration::from_secs(secs),
            )],
        };
        assert!(matches!(
            explicit.poll_at(start, &active(0)),
            Health::Pending
        ));
        assert!(matches!(
            explicit.poll_at(start + Duration::from_secs(59), &active(59)),
            Health::Pending
        ));
        ready.store(true, Ordering::Release);
        let Health::Failed(reason) = explicit.poll_at(start + Duration::from_secs(64), &active(64))
        else {
            panic!("late Ready after explicit 60s deadline must fail closed");
        };
        assert!(
            reason.contains("within 60s of the workloads starting"),
            "{reason}"
        );

        // 2. Delayed synchronous probe: starts at 59s (before 60s explicit deadline),
        //    advances clock to 61s while running, and returns Ready -> must fail closed.
        let clock = Arc::new(Mutex::new(start));
        let probe_clock = clock.clone();
        let mut delayed_explicit = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            true,
            Duration::from_secs(300),
            move |_, _| {
                let mut now = probe_clock.lock().expect("clock");
                if now.saturating_duration_since(start) >= Duration::from_secs(59) {
                    *now = start + Duration::from_secs(61);
                    Ok(ProbeOutcome::Ready)
                } else {
                    Ok(ProbeOutcome::Unreachable("answered 502".to_owned()))
                }
            },
        );
        assert!(matches!(
            delayed_explicit.poll_with_clock(|| *clock.lock().expect("clock"), &active(0)),
            Health::Pending
        ));
        *clock.lock().expect("clock") = start + Duration::from_secs(59);
        let Health::Failed(reason) =
            delayed_explicit.poll_with_clock(|| *clock.lock().expect("clock"), &active(59))
        else {
            panic!("probe completing after explicit deadline must not accept Ready");
        };
        assert!(
            reason.contains("within 60s of the workloads starting"),
            "{reason}"
        );

        // 3. Post-listener 60s budget: opens at 200s, probe starts at 259s, completes at 261s
        //    with Ready -> must fail closed against completion time.
        let clock2 = Arc::new(Mutex::new(start + Duration::from_secs(200)));
        let probe_clock2 = clock2.clone();
        let mut delayed_post_open = scripted_health(
            "https://api.acme.test/health".to_owned(),
            Duration::from_secs(60),
            false,
            Duration::from_secs(300),
            move |_, _| {
                let mut now = probe_clock2.lock().expect("clock2");
                if now.saturating_duration_since(start) >= Duration::from_secs(259) {
                    *now = start + Duration::from_secs(261);
                    Ok(ProbeOutcome::Ready)
                } else {
                    Ok(ProbeOutcome::Unhealthy("answered 503".to_owned()))
                }
            },
        );
        assert!(matches!(
            delayed_post_open.poll_with_clock(|| *clock2.lock().expect("clock2"), &active(200)),
            Health::Pending
        ));
        *clock2.lock().expect("clock2") = start + Duration::from_secs(259);
        let Health::Failed(reason) =
            delayed_post_open.poll_with_clock(|| *clock2.lock().expect("clock2"), &active(259))
        else {
            panic!("probe completing after post-listener deadline must not accept Ready");
        };
        assert!(
            reason.contains("within 60s after its listener became reachable"),
            "{reason}"
        );
    }

    /// The bring-up's journalled receipt names what its `up` transition did:
    /// the exit, the failure, or the stop (effigy#547).
    #[test]
    fn the_up_receipt_records_the_transition_outcome() {
        assert_eq!(bring_up_receipt(&Ok(7)), serde_json::json!({ "up": 7 }));
        assert_eq!(
            bring_up_receipt(&Err(NotReady::Failed("compose refused".to_owned()))),
            serde_json::json!({ "up_failed": "compose refused" })
        );
        assert_eq!(
            bring_up_receipt(&Err(NotReady::Stopped(StopCause::OwnerLost))),
            serde_json::json!({ "up_stopped": true })
        );
    }

    /// An owned recording refusal discharges the stop exactly once and ends
    /// the bring-up with the journal refusal named (effigy#547).
    #[test]
    fn owned_recording_refusal_discharges_once_and_fails_the_bring_up() {
        let mut discharges = 0;
        let outcome = recording_refused_outcome(
            false,
            || {
                discharges += 1;
                Ok(())
            },
            NotReady::Failed("environment intent: run must settle before more effects".to_owned()),
            &Ok(0),
        );
        assert_eq!(discharges, 1, "the stop is discharged exactly once");
        let NotReady::Failed(reason) = outcome else {
            panic!("expected the journal refusal to fail the bring-up");
        };
        assert!(
            reason.contains("run must settle before more effects"),
            "{reason}"
        );
    }

    /// An owned recording refusal with a stopped up keeps the original stop
    /// cause instead of a generic failure (effigy#547).
    #[test]
    fn owned_recording_refusal_keeps_the_stopped_up_cause() {
        let mut discharges = 0;
        let outcome = recording_refused_outcome(
            false,
            || {
                discharges += 1;
                Ok(())
            },
            NotReady::Failed("environment intent: refused".to_owned()),
            &Err(NotReady::Stopped(StopCause::OwnerLost)),
        );
        assert_eq!(discharges, 1);
        assert!(
            matches!(outcome, NotReady::Stopped(StopCause::OwnerLost)),
            "expected the stopped up's original OwnerLost cause"
        );
    }

    /// A borrowed environment owes no stop: a recording refusal propagates
    /// untouched and nothing is discharged (effigy#547).
    #[test]
    fn borrowed_recording_refusal_propagates_without_discharging() {
        let mut discharges = 0;
        let outcome = recording_refused_outcome(
            true,
            || {
                discharges += 1;
                Ok(())
            },
            NotReady::Failed("environment receipt: refused".to_owned()),
            &Ok(0),
        );
        assert_eq!(discharges, 0, "a borrowed environment is never stopped");
        let NotReady::Failed(reason) = outcome else {
            panic!("expected the recording failure to propagate untouched");
        };
        assert_eq!(reason, "environment receipt: refused");
    }

    /// A discharge that cannot prove the stop surfaces the journal refusal
    /// and the release failure together (effigy#547).
    #[test]
    fn owned_failed_discharge_names_the_refusal_and_the_release() {
        let outcome = recording_refused_outcome(
            false,
            || Err("`stack` was not brought down: refused".to_owned()),
            NotReady::Failed("environment intent: run must settle".to_owned()),
            &Ok(0),
        );
        let NotReady::Failed(reason) = outcome else {
            panic!("expected a failed discharge to fail the bring-up");
        };
        assert!(reason.contains("run must settle"), "{reason}");
        assert!(reason.contains("was not brought down"), "{reason}");
    }

    /// An up-stop observation that cannot prove the transition ended refuses
    /// instead of reporting the stop cause: a live child is never hidden
    /// behind a stop report (effigy#547).
    #[test]
    fn an_unproven_up_stop_refuses_instead_of_reporting_the_stop() {
        let evidence = effigy_kernel::observe::Evidence::new("fixture".to_owned(), None)
            .expect("fixed evidence");
        let proven = proven_up_stop_exit(&Observed::Verified(
            effigy_kernel::custody::Exit { code: 143 },
            evidence.clone(),
        ));
        let exit = proven.expect("proven exit");
        assert_eq!(exit, 143);
        let unobserved = proven_up_stop_exit(&Observed::Unknown(
            effigy_kernel::observe::UnknownReason::Injected,
        ));
        let reason = unobserved.expect_err("an unknown observation refuses");
        assert!(reason.contains("could not be observed"), "{reason}");
        let absent = proven_up_stop_exit(&Observed::Absent(
            effigy_kernel::observe::AbsenceProof::NoGateInode,
        ));
        let reason = absent.expect_err("an absent exit refuses");
        assert!(reason.contains("no readable exit"), "{reason}");
    }
}
