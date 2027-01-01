//! Host-side processes that follow container lifecycle.
//!
//! Each `[[containers.<name>.host_processes]]` entry resolves to an
//! `EffectiveHostProcess`. Effigy runs one detached supervisor per entry.
//! A listener process serves a reserved loopback address. The supervisor waits
//! until that address answers its readiness request, publishes the route, and
//! keeps it published while the address answers and the child is alive. Typed
//! lifecycle observations live on the owner's kernel run; logs stay under the
//! checkout's runtime directory. Shutdown withdraws the route before stopping
//! the recorded child process group.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::gateway_client::desired::ManagedListenerRouteOwner;
use effigy_containers::{
    EffectiveContainerPolicy, EffectiveHostProcess, EffectiveManagedHostListener,
    HostProcessRestart, HostProcessSignal,
};
use nix::sys::signal::Signal;

use super::error::RunnerError;

use super::managed_listener_readiness::{probe_http_readiness, HttpReadinessOutcome};
use effigy_kernel::custody::{EnvValue, SpawnError};
use effigy_kernel::human::Category;
use effigy_kernel::run::RunError;
use effigy_kernel::supervise::EngineSession;

mod configuration;
mod dependencies;
mod dependency_drift;
mod failure_streak;
mod fs_relay;
mod kernel_run;
mod listener;
mod listener_wait;
mod supervision;
mod temp;

use configuration::*;
pub(in crate::runner) use configuration::{validate_host_process_preflight, write_private_json};
use dependencies::*;
use failure_streak::{log_recorded, FailureNote, FailureTracker};
pub(in crate::runner) use failure_streak::{FailureStreak, StatusFailure};
use listener::*;
#[cfg(test)]
pub(in crate::runner) use listener_wait::take_listener_progress;
use listener_wait::*;
pub(in crate::runner) use supervision::supervise;
use supervision::*;
// #458's per-entry waits: the run publishes the phase's boundary and the host
// graph before it starts polling, and both its own boundary and the plan's
// bring-up use this one model.
mod waits;

#[cfg(test)]
#[path = "../../tests/support/host_lifecycle.rs"]
mod lifecycle_fixture;
pub(in crate::runner) use fs_relay::{
    stack_fs_relay_ended, stack_fs_relay_running, stack_fs_relay_unsettled_run,
    start_stack_fs_relay, stop_stack_fs_relay,
};
pub(in crate::runner) use kernel_run::{
    host_process_listener_state_path, host_process_log_path, host_process_status,
    owns_supervise_payload, restart_host_processes_for_container,
    start_host_processes_in_activation, stop_host_processes_for_container, CustodyStop,
    HostPaneIdentity, HostPaneObservation, HostProcessStopReport,
};
pub(in crate::runner) use waits::{
    attributed_environment_failure, run_host_activation, HostActivation, HostWaitGraph,
    ReadinessOutcome,
};

#[cfg(test)]
pub(in crate::runner) fn listener_observation_for_test(path: &Path) -> serde_json::Value {
    lifecycle_fixture::at_path(path).expect("journaled listener observation")
}

const HOST_PROCESS_DIR: &str = ".effigy/runtime/host-processes";
const HOST_PROCESS_SPEC_SCHEMA: &str = "effigy.managed.host-process-spec.v1";
const HOST_LISTENER_STATE_SCHEMA: &str = "effigy.managed.host-listener-state.v1";
const HOST_LISTENER_BIND_ENV: &str = "EFFIGY_MANAGED_HOST_LISTENER_BIND";
/// How often a published listener's reserved port is polled, and how many
/// consecutive misses withdraw its route. A miss never restarts the child; the
/// child's own exit does.
const LISTENER_PROBE_INTERVAL: Duration = Duration::from_secs(5);
const LISTENER_PROBE_MISSES: u32 = 3;
/// How often a listener whose port has not opened yet reports progress. A cold
/// build can take minutes, and no deadline applies while it runs.
const LISTENER_START_PROGRESS_INTERVAL: Duration = Duration::from_secs(30);
/// The longest wait between replacement generations: a crash loop backs off to
/// this and stays there (effigy#341).
const RESTART_BACKOFF_CAP: Duration = Duration::from_secs(30);

/// Bounded wait for a supervisor to publish its own activation record. This is
/// a supervision admission bound, never a readiness budget: readiness starts
/// when the listener's reserved port first answers (papercut b1bf877f).
pub(super) const SUPERVISOR_ACTIVATION_PUBLICATION_BOUND: Duration = Duration::from_secs(10);
#[cfg(debug_assertions)]
const START_PUBLICATION_DELAY_ENV: &str = "EFFIGY_TEST_HOST_PROCESS_START_PUBLICATION_DELAY_MS";
/// Fixture override for the closed-port progress interval. Debug builds only,
/// and inert unless the suite asks for it: a proof about the progress evidence
/// cannot wait thirty seconds for the first line.
#[cfg(debug_assertions)]
const START_PROGRESS_INTERVAL_ENV: &str = "EFFIGY_TEST_HOST_PROCESS_PROGRESS_INTERVAL_MS";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostProcessRuntimeSpec {
    schema: String,
    project_path: String,
    #[serde(default)]
    original_paths: Vec<PathBuf>,
    runtime_generation: String,
    cwd: PathBuf,
    env: BTreeMap<String, String>,
    #[serde(default)]
    ansi_front: bool,
    listener: Option<EffectiveManagedHostListener>,
    owner: String,
    dependencies: Vec<HostProcessDependency>,
    listener_state_file: PathBuf,
    gateway_root: Option<PathBuf>,
    /// The environment this process belongs to (052 §10.2 identity).
    #[serde(default)]
    environment: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    process_name: String,
    #[serde(default)]
    container_name: String,
    #[serde(default)]
    run: String,
    #[serde(default)]
    log_file: PathBuf,
    #[serde(default)]
    restart: HostProcessRestart,
    #[serde(default)]
    restart_delay_ms: u64,
    #[serde(default)]
    shutdown_signal: HostProcessSignal,
    #[serde(default)]
    shutdown_grace_secs: u64,
    #[serde(default)]
    checkout: Option<effigy_kernel::id::CheckoutId>,
    /// The state home this run's checkout journal was opened under.
    #[serde(default)]
    state_home: PathBuf,
    /// The temp directory this generation's child sees as `TMPDIR`, owned by
    /// its supervisor (effigy#1276). Empty for a spec that predates it.
    #[serde(default)]
    temp_dir: PathBuf,
    /// The environment names of the secrets this process declared. Their values
    /// travel on the supervisor's one-shot grant, never in this spec.
    #[serde(default)]
    secret_names: Vec<String>,
    /// The values the supervisor took from its grant, kept for every restart.
    #[serde(skip)]
    secrets: super::secret_session::ProcessSecrets,
    #[serde(skip)]
    output: Option<effigy_kernel::custody::CanonicalOutput>,
    #[serde(skip)]
    run_id: Option<effigy_kernel::id::RunId>,
}

/// The stop report a supervisor writes after it settles its own run: the
/// exact custody `StopReport` the kernel produced, so the environment's stop
/// can name the PID and the signals that were sent.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HostProcessStopRecord {
    schema: String,
    run: String,
    custody: Option<CustodyStop>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostProcessDependency {
    #[serde(default)]
    source: Option<kernel_run::HostLifecycleSource>,
    name: String,
    owner: String,
    state_file: PathBuf,
}

/// Typed observations carried by the host owner's run effects. The wire names
/// also decode the records of an already-running older supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostLifecycleStatus {
    Starting,
    Running,
    Ready,
    Unavailable,
    /// Derived from the owner gate, never written as a supervisor snapshot.
    #[serde(skip)]
    OwnerGone,
    Failed,
    Stopped,
}

impl HostLifecycleStatus {
    pub(in crate::runner) fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Ready => "ready",
            Self::Unavailable | Self::OwnerGone => "unavailable",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }
}

/// One host supervisor's typed observation. The legacy schema remains
/// readable for an already-running older supervisor, without rewriting it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HostLifecycleObservation {
    schema: String,
    owner: String,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    custody_nonce: Option<String>,
    runtime_generation: String,
    generation: String,
    status: HostLifecycleStatus,
    address: Option<String>,
    internal_url: Option<String>,
    public_url: Option<String>,
    route_domain: Option<String>,
    supervisor_pid: u32,
    route_owner: Option<ManagedListenerRouteOwner>,
    /// Why the last generation failed, in one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    diagnostic: Option<String>,
    /// The status the listener answered when its readiness declared another
    /// one: a definite refusal, not a transient one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed_status: Option<u16>,
    /// Latest supervisor probe, independent of whether a route was published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    probe: Option<ListenerProbeState>,
    /// The same failure repeating on the restart backoff, from its second
    /// occurrence (effigy#1437).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure: Option<FailureStreak>,
}

#[derive(Debug, Clone, Serialize)]
pub(in crate::runner) struct ManagedHostListenerResult {
    pub(in crate::runner) name: String,
    pub(in crate::runner) status: HostLifecycleStatus,
    pub(in crate::runner) runtime_generation: String,
    pub(in crate::runner) generation: String,
    pub(in crate::runner) address: String,
    pub(in crate::runner) internal_url: String,
    pub(in crate::runner) public_url: String,
    pub(in crate::runner) declared_route_domain: String,
    pub(in crate::runner) route_domain: String,
    pub(in crate::runner) route_tls: bool,
}

/// One managed listener whose own route was withheld: the process, the route
/// it would have served, and the bounded evidence its child left behind.
///
/// A listener failure is decided per declared route target, so it never speaks
/// for the container's routes or for another listener's (effigy#455).
#[derive(Debug, Clone, Serialize)]
pub struct ManagedHostListenerFailure {
    pub name: String,
    pub status: HostLifecycleStatus,
    pub declared_route_domain: String,
    /// `None` when the listener never published its route domain.
    pub route_domain: Option<String>,
    /// The HTTP status the listener answered when its readiness declared
    /// another one; `None` when the failure was not a status mismatch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_status: Option<u16>,
    /// The bounded, redacted reason the listener failed readiness.
    pub detail: String,
    /// The bounded, redacted tail of the child's own output.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tail: Option<String>,
    pub log: String,
}

impl ManagedHostListenerFailure {
    /// One line a person reads: the listener, its route, why it failed, and
    /// the status it was observed answering when there was one.
    pub fn summary(&self) -> String {
        let route = self
            .route_domain
            .as_deref()
            .unwrap_or(self.declared_route_domain.as_str());
        let mut line = format!(
            "host listener `{}` kept route {route} withheld: {}",
            self.name, self.detail
        );
        if let Some(status) = self.observed_status {
            line.push_str(&format!(" (observed HTTP {status})"));
        }
        line
    }
}

/// What starting an environment's managed host listeners produced: the
/// listeners that published their own verified route, and the ones that did
/// not. Exposure is decided per entry, so one failure never withdraws another
/// verified route.
#[derive(Debug, Clone, Default, Serialize)]
pub(in crate::runner) struct HostProcessListenerReport {
    pub(in crate::runner) ready: Vec<ManagedHostListenerResult>,
    pub(in crate::runner) failures: Vec<ManagedHostListenerFailure>,
}

impl HostProcessListenerReport {
    /// The refusal a caller that must not continue with a withheld route
    /// reports. One withheld listener is the typed readiness refusal, which
    /// keeps the observed status and the child's own output; several are one
    /// message naming each route.
    pub(in crate::runner) fn refusal(&self) -> Option<RunnerError> {
        match self.failures.as_slice() {
            [] => None,
            [failure] => Some(RunnerError::ManagedHostReadiness {
                process: failure.name.clone(),
                diagnostic: match failure.output_tail.as_deref() {
                    Some(tail) => format!("{}; last child output: {tail}", failure.detail),
                    None => failure.detail.clone(),
                },
                observed_status: failure.observed_status,
            }),
            failures => {
                let mut message = failures[0].summary();
                for failure in failures.iter().skip(1) {
                    message.push('\n');
                    message.push_str(&failure.summary());
                }
                Some(RunnerError::task_invocation(message))
            }
        }
    }
}

/// One restarted host process: its new run, whether it was restarted because
/// it depends on a named process, and the listener it republished.
#[derive(Debug, Clone, Serialize)]
pub(in crate::runner) struct RestartedHostProcess {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    pub dependent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listener: Option<ManagedHostListenerResult>,
}

/// The environment's answer to `container <NAME> restart <process>...`.
#[derive(Debug, Clone, Serialize)]
pub(in crate::runner) struct HostProcessRestartReport {
    pub environment: String,
    /// The processes this restart replaced, in restart order.
    pub processes: Vec<RestartedHostProcess>,
}

#[cfg(test)]
mod tests {
    /// The replace step waits for the predecessor's gate flock, not just its
    /// journal closure: the supervisor drops its guard after settle journals
    /// the run closed, and a successor admitted in that window is refused by
    /// the still-held gate (effigy#567). The wait reports a drained gate
    /// immediately, a held gate as held until the flock drops, and free again
    /// once it does.
    #[test]
    fn a_replace_waits_for_the_predecessor_gate_flock_to_drain() {
        use effigy_kernel::ctx::{CancelToken, Deadline, EffectClass, OperationContext, Placement};
        use effigy_kernel::gate::{Gate, Wait};
        use effigy_kernel::id::{CheckoutId, CheckoutKind};
        use effigy_kernel::root::StateRoot;

        let home = effigy_test_support::Fixture::short_home("hp-gate-").expect("fixture home");
        let checkout = home.path().join("checkout");
        std::fs::create_dir(&checkout).expect("checkout directory");
        let context = OperationContext::new(
            Deadline::Open(effigy_kernel::ctx::OpenReason::DevServer),
            CancelToken::default(),
            effigy_kernel::ctx::Limits {
                capture_tail: 64 * 1024,
                log_rotate: 1 << 20,
                log_keep: 3,
                line_max: 64 * 1024,
                queue_bytes: 1 << 20,
                probe_concurrency: 1,
            },
            EffectClass::Mutate,
            Placement::Host,
        )
        .effects()
        .expect("mutate context");
        let root = StateRoot::checkout_effects(
            &context,
            home.path(),
            &effigy_kernel::location::CheckoutLocation {
                root: effigy_core::worktree_scope::checkout_root(&checkout),
            },
        )
        .expect("state root");
        let checkout_id = CheckoutId::new(CheckoutKind::Filesystem, [7; 16]);
        let resource =
            effigy_kernel::id::ResourceId::host_process(checkout_id, "web", "effigy", "app")
                .expect("host process resource");

        // A gate nobody holds reports free without waiting.
        assert!(kernel_run::wait_for_predecessor_gate(
            &root,
            &resource,
            Instant::now()
        ));

        // A held gate stays held for exactly as long as its flock does.
        let guard = Gate::acquire(
            &context,
            &root,
            std::slice::from_ref(&resource),
            Wait::FailFast,
        )
        .expect("hold the gate");
        assert!(!kernel_run::wait_for_predecessor_gate(
            &root,
            &resource,
            Instant::now() + Duration::from_millis(120)
        ));

        // Once the predecessor releases its flock, the wait returns.
        let (released, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(guard);
            let _ = released.send(());
        });
        assert!(kernel_run::wait_for_predecessor_gate(
            &root,
            &resource,
            Instant::now() + Duration::from_secs(10)
        ));
        done.recv_timeout(Duration::from_secs(1))
            .expect("the releasing thread finished");
    }

    use super::*;
    use effigy_containers::{HostProcessRestart, HostProcessSignal};
    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    fn published_listener_state(runtime_generation: &str, status: &str) -> serde_json::Value {
        serde_json::json!({
            "schema": HOST_LISTENER_STATE_SCHEMA,
            "owner": "fixture|web|app",
            "runtime_generation": runtime_generation,
            "generation": "generation",
            "status": status,
            "address": null,
            "internal_url": null,
            "public_url": null,
            "route_domain": null,
            "supervisor_pid": std::process::id(),
            "child_pid": null,
            "child_boot_identity": null,
            "child_start_identity": null,
            "route_owner": null,
        })
    }

    #[test]
    fn listener_wait_reports_a_stopped_generation_while_its_supervisor_still_exists() {
        let dir = tempfile::tempdir().expect("listener fixture");
        let path = dir.path().join("app.listener.json");
        write_private_json(&path, &published_listener_state("activation", "stopped"))
            .expect("terminal listener state");
        let started = Instant::now();
        let result = wait_for_listener_state(
            None,
            &path,
            "app",
            "fixture|web|app",
            &dir.path().join("routes.json"),
            Some(started + Duration::from_secs(1)),
            |_| {},
        );
        let error = match result {
            Err(error) => error.to_string(),
            Ok(_) => panic!("a terminal stopped generation cannot become ready"),
        };
        assert!(error.contains("stopped before readiness"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// The supervisor's terminal record carries the stop it observed, and a
    /// previous failed generation keeps its own diagnostic instead.
    #[test]
    fn a_stop_reason_reaches_the_published_stopped_record_only() {
        let pid = std::process::id();
        let spec = terminal_state_spec(PathBuf::new());
        let stopped = super::listener::terminal_listener_state_for_stop(
            &spec,
            pid,
            None,
            Some("its stop requests could not be read: database is locked"),
        );
        let stopped = serde_json::to_value(stopped).unwrap();
        assert_eq!(stopped["status"], "stopped", "{stopped}");
        assert_eq!(
            stopped["diagnostic"],
            "the supervisor stopped because its stop requests could not be read: database is locked",
            "{stopped}"
        );

        let mut failed = published_listener_state("runtime", "failed");
        failed["supervisor_pid"] = serde_json::json!(pid);
        failed["diagnostic"] = serde_json::json!("the earlier failure");
        let previous = serde_json::from_value(failed).unwrap();
        let state = serde_json::to_value(super::listener::terminal_listener_state_for_stop(
            &spec,
            pid,
            Some(previous),
            Some("a stop request was recorded"),
        ))
        .unwrap();
        assert_eq!(state["status"], "failed", "{state}");
        assert_eq!(state["diagnostic"], "the earlier failure", "{state}");
    }

    /// A supervisor that stopped names the branch it observed, so a caller's
    /// failure says which stop ended the listener instead of a bare status.
    #[test]
    fn listener_wait_names_the_stop_branch_in_its_stopped_error() {
        let dir = tempfile::tempdir().expect("listener fixture");
        let path = dir.path().join("app.listener.json");
        let mut state = published_listener_state("activation", "stopped");
        state["diagnostic"] = serde_json::json!(
            "the supervisor stopped because its stop requests could not be read: database is locked"
        );
        write_private_json(&path, &state).expect("terminal listener state");
        let error = match wait_for_listener_state(
            None,
            &path,
            "app",
            "fixture|web|app",
            &dir.path().join("routes.json"),
            Some(Instant::now() + Duration::from_secs(1)),
            |_| {},
        ) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("a terminal stopped generation cannot become ready"),
        };
        assert!(error.contains("stopped before readiness"), "{error}");
        assert!(error.contains("database is locked"), "{error}");
    }

    #[test]
    fn a_plain_launch_uses_the_journal_when_the_best_effort_event_is_lost() {
        let observation = |status: &str| {
            let mut value = published_listener_state("activation", status);
            value["diagnostic"] = serde_json::json!("credential refused before exec");
            Some(serde_json::from_value(value).unwrap())
        };
        let refused =
            kernel_run::plain_launch_observation(observation("failed"), "activation", "worker")
                .expect("the journal decides without an engine event")
                .unwrap_err();
        assert!(refused
            .to_string()
            .contains("credential refused before exec"));
        assert!(kernel_run::plain_launch_observation(
            observation("running"),
            "activation",
            "worker",
        )
        .expect("a recorded launch needs no engine event")
        .is_ok());
        assert!(
            kernel_run::plain_launch_observation(observation("running"), "successor", "worker",)
                .is_none(),
            "a stale activation cannot announce a start"
        );
    }

    #[test]
    fn pane_listener_observation_binds_the_owner_run_and_custody_generation() {
        let run = effigy_kernel::id::RunId::new(1, [8; 10]).unwrap();
        let nonce = format!("{run}:4");
        let make = |status: &str| {
            let mut value = published_listener_state("activation", status);
            value["run"] = serde_json::json!(run.to_string());
            value["custody_nonce"] = serde_json::json!(nonce);
            value["public_url"] = serde_json::json!("https://api.test");
            serde_json::from_value::<HostLifecycleObservation>(value).unwrap()
        };
        assert_eq!(
            kernel_run::pane_listener(make("ready"), run, Some(&nonce)),
            Some((HostLifecycleStatus::Ready, Some("https://api.test".into())))
        );
        assert!(kernel_run::pane_listener(make("ready"), run, Some("stale-child:3")).is_none());
        let mut unbound = make("ready");
        unbound.custody_nonce = None;
        assert!(
            kernel_run::pane_listener(unbound, run, Some(&nonce)).is_none(),
            "a ready observation needs the current child's exact custody nonce"
        );
        assert!(kernel_run::pane_listener(
            make("ready"),
            effigy_kernel::id::RunId::new(1, [9; 10]).unwrap(),
            Some(&nonce)
        )
        .is_none());
        for status in ["unavailable", "failed", "stopped"] {
            assert_eq!(
                kernel_run::pane_listener(make(status), run, Some(&nonce)),
                Some((
                    serde_json::from_value(serde_json::json!(status)).unwrap(),
                    None
                ))
            );
        }
    }

    #[test]
    fn lifecycle_effect_payload_is_atomic_and_never_falls_back_to_stale_ready() {
        use effigy_kernel::run::{Effect, EffectSpec, EffectState, Fence, Settlement};
        let checkout = effigy_kernel::id::CheckoutId::new(
            effigy_kernel::id::CheckoutKind::Filesystem,
            [8; 16],
        );
        let resource =
            effigy_kernel::id::ResourceId::host_process(checkout, "app", "default", "api").unwrap();
        let effect = |sequence, payload| Effect {
            sequence,
            spec: EffectSpec {
                target: Fence {
                    resource: resource.clone(),
                    generation: effigy_kernel::id::Generation::new(1),
                },
                kind: "host:lifecycle".to_owned(),
                payload,
                settlement: Settlement::Retain,
                required: false,
            },
            state: EffectState::Intended,
            receipt: None,
            reason: None,
        };
        let ready = effect(1, published_listener_state("activation", "ready"));
        let starting = effect(2, published_listener_state("activation", "starting"));
        assert_eq!(
            kernel_run::lifecycle_from_effects(&[ready.clone(), starting])
                .unwrap()
                .unwrap()
                .status,
            HostLifecycleStatus::Starting,
            "the complete intended observation supersedes readiness before its callback"
        );
        let malformed = effect(3, serde_json::json!({"status": "ready"}));
        assert!(
            kernel_run::lifecycle_from_effects(&[ready, malformed]).is_err(),
            "an unknown latest observation never revives older readiness"
        );
    }

    /// The activation record is the readiness barrier: a previous activation's
    /// terminal record never satisfies the wait for this activation.
    #[test]
    fn listener_activation_barrier_waits_for_this_activation_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.listener.json");
        write_private_json(
            &path,
            &published_listener_state("previous-activation", "failed"),
        )
        .unwrap();
        assert!(
            listener_activation_published(
                kernel_run::read_lifecycle(None, &path).unwrap().as_ref(),
                "app",
                "current-activation",
                Instant::now(),
                Duration::ZERO,
            )
            .is_err(),
            "a previous activation's state must not satisfy this activation's barrier"
        );
        write_private_json(
            &path,
            &published_listener_state("current-activation", "starting"),
        )
        .unwrap();
        assert!(listener_activation_published(
            kernel_run::read_lifecycle(None, &path).unwrap().as_ref(),
            "app",
            "current-activation",
            Instant::now(),
            Duration::ZERO,
        )
        .expect("a published activation record satisfies the barrier"))
    }

    fn terminal_state_spec(path: PathBuf) -> HostProcessRuntimeSpec {
        let mut spec = runtime_spec(&[]);
        spec.listener_state_file = path;
        spec.listener = Some(EffectiveManagedHostListener {
            bind: "127.0.0.1:0".to_owned(),
            readiness_path: "/health".to_owned(),
            readiness_status: 200,
            readiness_timeout_secs: 1,
            declared_route_domain: "delayed.host.test".to_owned(),
            route_domain: "delayed.host.test".to_owned(),
            route_tls: true,
        });
        spec
    }

    /// Settlement of an unpublished successor must keep this supervisor's
    /// failed generation: diagnostic, observed status and generation stay.
    #[test]
    fn unpublished_teardown_keeps_this_supervisors_failed_generation() {
        let pid = std::process::id();
        let spec = terminal_state_spec(PathBuf::new());
        let mut failed = published_listener_state("runtime", "failed");
        failed["supervisor_pid"] = serde_json::json!(pid);
        failed["generation"] = serde_json::json!("losing-generation");
        failed["route_domain"] = serde_json::json!("delayed.host.test");
        failed["diagnostic"] = serde_json::json!(
            "managed listener at 127.0.0.1:1 answered /health with HTTP 503 where 200 is required (status_mismatch)"
        );
        failed["observed_status"] = serde_json::json!(503);
        let previous = serde_json::from_value(failed).unwrap();
        let state =
            serde_json::to_value(terminal_listener_state(&spec, pid, Some(previous))).unwrap();
        assert_eq!(state["status"], "failed", "{state}");
        assert_eq!(state["generation"], "losing-generation", "{state}");
        assert_eq!(state["observed_status"], 503, "{state}");
        assert_eq!(state["route_domain"], "delayed.host.test", "{state}");
        assert!(
            state["diagnostic"]
                .as_str()
                .unwrap_or_default()
                .contains("status_mismatch"),
            "{state}"
        );
        assert!(
            state["route_owner"].is_null() && state["custody_nonce"].is_null(),
            "{state}"
        );
    }

    /// A generation that never failed still settles as a blank `stopped`
    /// record: no diagnostic, no child, no endpoint owner.
    #[test]
    fn unpublished_teardown_settles_a_starting_generation_as_stopped() {
        let pid = std::process::id();
        let spec = terminal_state_spec(PathBuf::new());
        let mut starting = published_listener_state("runtime", "starting");
        starting["supervisor_pid"] = serde_json::json!(pid);
        starting["generation"] = serde_json::json!("starting-generation");
        let previous = serde_json::from_value(starting).unwrap();
        let state =
            serde_json::to_value(terminal_listener_state(&spec, pid, Some(previous))).unwrap();
        assert_eq!(state["status"], "stopped", "{state}");
        assert_eq!(state["generation"], "", "{state}");
        assert!(
            state["route_owner"].is_null() && state["custody_nonce"].is_null(),
            "{state}"
        );
        assert!(state.get("diagnostic").is_none(), "{state}");
        assert!(state.get("observed_status").is_none(), "{state}");
    }

    /// A later activation is a different supervisor: its teardown may replace
    /// a previous activation's failed record with a blank terminal one.
    #[test]
    fn later_activation_teardown_replaces_a_previous_supervisors_failed_record() {
        let previous = std::process::id();
        let successor = previous.wrapping_add(1);
        let spec = terminal_state_spec(PathBuf::new());
        let mut failed = published_listener_state("runtime", "failed");
        failed["supervisor_pid"] = serde_json::json!(previous);
        failed["generation"] = serde_json::json!("previous-failed");
        failed["diagnostic"] = serde_json::json!("status_mismatch");
        let previous = serde_json::from_value(failed).unwrap();
        let state = serde_json::to_value(terminal_listener_state(&spec, successor, Some(previous)))
            .unwrap();
        assert_eq!(state["status"], "stopped", "{state}");
        assert_eq!(state["generation"], "", "{state}");
        assert_eq!(
            state["supervisor_pid"],
            serde_json::json!(successor),
            "{state}"
        );
        assert!(state.get("diagnostic").is_none(), "{state}");
    }

    #[test]
    fn host_process_listener_root_checks_private_permissions_and_symlinks() {
        use super::super::gateway_client::paths::validate_private_root;
        use std::os::unix::fs::{symlink, PermissionsExt};

        let fixture = effigy_test_support::Fixture::short_home("gw-perms").expect("fixture dir");
        validate_private_root(fixture.path()).expect("owner-only directory");
        let link = fixture.path().join("link");
        symlink(fixture.path(), &link).expect("symlink to fixture");
        assert!(validate_private_root(&link).is_err());
        fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o755))
            .expect("loosen fixture");
        assert!(validate_private_root(fixture.path()).is_err());
    }

    #[test]
    fn sanitize_keeps_safe_chars() {
        for (input, expected) in [
            ("app-1.front", "app-1.front"),
            ("app/../x", "app-..-x"),
            ("unsafe name", "unsafe-name"),
            ("", ""),
        ] {
            assert_eq!(sanitize(input), expected, "input {input:?}");
        }
    }

    /// A declared restart policy and shutdown signal reach the supervisor as
    /// the values the manifest validated, so an unknown value fails at load and
    /// is never coerced here (effigy#341).
    #[test]
    fn the_run_spec_carries_the_declared_restart_policy_and_signal() {
        let mut declared = serde_json::to_value(runtime_spec(&[])).expect("spec json");
        declared["restart"] = serde_json::json!("always");
        declared["shutdown_signal"] = serde_json::json!("SIGINT");
        let spec: HostProcessRuntimeSpec =
            serde_json::from_value(declared).expect("a declared policy and signal load");
        assert_eq!(spec.restart, HostProcessRestart::Always);
        assert_eq!(signal_for(spec.shutdown_signal), Signal::SIGINT);

        let mut unknown = serde_json::to_value(runtime_spec(&[])).expect("spec json");
        unknown["shutdown_signal"] = serde_json::json!("SIGUSR2");
        assert!(
            serde_json::from_value::<HostProcessRuntimeSpec>(unknown).is_err(),
            "an unknown signal is refused, never read as SIGTERM"
        );
    }

    #[test]
    fn host_process_dir_lives_under_runtime() {
        let dir = host_process_dir(Path::new("/repo"), "web");
        assert!(dir.ends_with(".effigy/runtime/host-processes/web"));
    }

    #[test]
    fn managed_host_process_dir_is_profile_scoped() {
        let dir = managed_host_process_dir(Path::new("/repo"), "web", "dev");
        assert!(dir.ends_with(".effigy/runtime/host-processes/web/dev"));
    }

    /// One checkout with real Git metadata: the environment journal is bound
    /// to it, and nothing outside the fixture is read or written.
    struct Fixture {
        _dir: tempfile::TempDir,
        checkout: PathBuf,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().expect("fixture dir");
        let root = dir.path().canonicalize().expect("canonical fixture");
        let checkout = root.join("checkout");
        fs::create_dir(&checkout).expect("checkout dir");
        let status = std::process::Command::new("git")
            .args(["init", "-q", "--initial-branch=main"])
            .current_dir(&checkout)
            .status()
            .expect("git");
        assert!(status.success(), "fixture git init");
        effigy_core::worktree_scope::prepare_checkout_token(&checkout)
            .expect("checkout runtime identity");
        Fixture {
            _dir: dir,
            checkout,
        }
    }

    fn policy(checkout: &Path, processes: Vec<EffectiveHostProcess>) -> EffectiveContainerPolicy {
        let mut policy = crate::runner::test_support::effective_container_policy(
            "web",
            "fixture-project",
            "app",
            checkout.join("compose.yml"),
        );
        policy.repo_root = checkout.to_path_buf();
        policy.profile = "effigy".to_owned();
        policy.host_processes = processes;
        policy
    }

    fn host_process(name: &str, run: &str, restart: HostProcessRestart) -> EffectiveHostProcess {
        EffectiveHostProcess {
            name: name.to_owned(),
            run: run.to_owned(),
            cwd: PathBuf::new(),
            env: Vec::new(),
            depends_on: Vec::new(),
            secrets_required: false,
            background: false,
            listener: None,
            restart,
            restart_delay_ms: 10,
            shutdown_signal: HostProcessSignal::Sigterm,
            shutdown_grace_secs: 1,
        }
    }

    /// Journals `phase` for `run` directly. A host supervisor only journals
    /// `stopping` at settle, after the child drain, so a test that needs a
    /// stopping predecessor sets the phase the store will then verify
    /// (effigy#1404).
    fn set_run_phase(checkout: &Path, run: &str, phase: &str) {
        let root =
            crate::runner::task_engine::checkout_effects_root(checkout).expect("journal root");
        let db = root.path().join(effigy_kernel::store::DB_NAME);
        for _ in 0..100 {
            let attempt = (|| -> Result<usize, rusqlite::Error> {
                let conn = rusqlite::Connection::open(&db)?;
                conn.busy_timeout(Duration::from_secs(2))?;
                conn.execute(
                    "UPDATE runs SET phase=?1 WHERE run_id=?2",
                    rusqlite::params![phase, run],
                )
            })();
            if matches!(attempt, Ok(1)) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("could not journal phase {phase} for run {run}");
    }

    /// Rewrites the diagnostic body of the one gate flock this test process
    /// holds so the probe names `run` as its holder, as a supervisor's own
    /// admission body would.
    fn rewrite_gate_holder_run(root: &effigy_kernel::root::StateRoot, run: &str) {
        let mut stack = vec![root.path().join("gates")];
        let mut candidates = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).expect("gates directory") {
                let path = entry.expect("gate entry").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "gate") {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(body) = serde_json::from_str::<serde_json::Value>(&text) else {
                    continue;
                };
                if body.get("pid").and_then(|pid| pid.as_u64())
                    == Some(u64::from(std::process::id()))
                    && body.get("run").is_none_or(|value| value.is_null())
                {
                    candidates.push(path);
                }
            }
        }
        assert_eq!(
            candidates.len(),
            1,
            "exactly one gate body is held by this test: {candidates:?}"
        );
        let body = serde_json::json!({"v": 1, "run": run, "pid": std::process::id()});
        fs::write(&candidates[0], body.to_string()).expect("rewrite gate holder body");
    }

    /// Stages the gate-refusal shape both activation gate tests need: `app`
    /// has closed (so the replace step's own stop returns at once) while
    /// this test holds `app`'s gate flock naming `other`'s run as holder.
    /// `other`'s journal phase is `Stopping` when `holder_stopping`, else
    /// its live `Active`. Returns both policies, the two run ids and the
    /// held gate guard.
    #[allow(clippy::type_complexity)]
    fn stage_gate_holder(
        fixture: &Fixture,
        holder_stopping: bool,
    ) -> (
        EffectiveContainerPolicy,
        EffectiveContainerPolicy,
        String,
        String,
        effigy_kernel::gate::GateGuard,
    ) {
        use effigy_kernel::ctx::{CancelToken, Deadline, EffectClass, OperationContext, Placement};
        use effigy_kernel::gate::{Gate, Wait};

        let sleep_in = |name: &str| {
            let mut process = host_process(name, "exec /bin/sleep 120", HostProcessRestart::Never);
            process.background = true;
            process
        };
        let full = policy(&fixture.checkout, vec![sleep_in("app"), sleep_in("other")]);
        let app_only = policy(&fixture.checkout, vec![sleep_in("app")]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &full, None)
            .expect("both host processes start");
        let status = super::kernel_run::host_process_status(&fixture.checkout, &full);
        let run_of = |name: &str| {
            status
                .iter()
                .find(|row| row.name == name)
                .and_then(|row| row.run.clone())
                .expect("recorded run")
        };
        let (app_run, other_run) = (run_of("app"), run_of("other"));
        if holder_stopping {
            set_run_phase(&fixture.checkout, &other_run, "stopping");
        }
        let app_resource =
            super::kernel_run::host_process_resource(&full, "app").expect("app resource");
        let stopped = super::kernel_run::stop_resource_run(
            &fixture.checkout,
            &full,
            &app_resource,
            "app",
            "test",
        )
        .expect("app stop runs")
        .expect("app had a run to stop");
        assert!(
            stopped.state != super::kernel_run::HostStopState::Failed,
            "app predecessor stop: {stopped:?}"
        );
        let context = OperationContext::new(
            Deadline::Open(effigy_kernel::ctx::OpenReason::DevServer),
            CancelToken::default(),
            effigy_kernel::ctx::Limits {
                capture_tail: 64 * 1024,
                log_rotate: 1 << 20,
                log_keep: 3,
                line_max: 64 * 1024,
                queue_bytes: 1 << 20,
                probe_concurrency: 1,
            },
            EffectClass::Mutate,
            Placement::Host,
        )
        .effects()
        .expect("mutate context");
        let root = crate::runner::task_engine::checkout_effects_root(&fixture.checkout)
            .expect("journal root");
        let guard = Gate::acquire(
            &context,
            root,
            std::slice::from_ref(&app_resource),
            Wait::FailFast,
        )
        .expect("hold the app gate");
        rewrite_gate_holder_run(root, &other_run);
        (full, app_only, app_run, other_run, guard)
    }

    fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !ready() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn group_members(pid: u32) -> Vec<u32> {
        effigy_process::process_group_member_ids(pid).unwrap_or_default()
    }

    /// A stop names the run, the recorded PID and the escalation the kernel
    /// performed, and the process that ignored SIGTERM is gone.
    #[test]
    fn host_process_owned_stop_names_pid_and_sigkill_after_grace() {
        let fixture = fixture();
        let mut app = host_process(
            "app",
            "trap '' TERM; exec /bin/sleep 120",
            HostProcessRestart::Never,
        );
        app.background = true;
        let policy = policy(&fixture.checkout, vec![app]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("host process starts");
        let dir = host_process_dir_for_policy(&fixture.checkout, &policy);
        let log = dir.join("app.log");
        let status = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        assert_eq!(status.len(), 1);
        assert_eq!(
            status[0].state.as_str(),
            "running",
            "{status:?}; canonical={:?}",
            fs::read_to_string(&log)
        );
        let pid = status[0].pid.expect("recorded leader pid");
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(
            report.complete(),
            "failed stop must be reported: {report:?}"
        );
        let stop = report
            .processes
            .iter()
            .find(|process| process.name == "app")
            .expect("the stop report lists the process");
        assert_eq!(stop.pid, Some(pid), "{report:?}");
        let signal = stop.signal.as_deref().unwrap_or_default();
        assert!(
            signal.contains("SIGKILL"),
            "a process that ignored SIGTERM must be named with its kill: {report:?}"
        );
        wait_until("the process group to close", || {
            group_members(pid).is_empty()
        });
        let leftovers = fs::read_dir(&dir)
            .expect("runtime directory")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".pid"))
            .collect::<Vec<_>>();
        assert!(leftovers.is_empty(), "no PID files remain: {leftovers:?}");
        assert!(log.exists(), "the host process log keeps its location");
    }

    /// A host process whose `run` is a nested task - it starts a long-lived
    /// server through an intermediate wrapper, the shape an app build and run
    /// takes - stops within its declared grace and reports closure verified.
    /// The leader exits on SIGTERM, the wrapper keeps its server alive, and the
    /// escalation closes the group instead of timing out on it (effigy#357).
    #[test]
    fn host_process_owned_stop_of_a_nested_task_closes_within_its_grace() {
        let fixture = fixture();
        let mut nested = host_process(
            "api",
            r#"printf 'nested task starting\n'
               /bin/sh -c 'trap "" TERM; printf "server up\n"; exec /bin/sleep 120' &
               exec /bin/sh -c 'printf "supervisor up\n"; while :; do /bin/sleep 1; done'"#,
            HostProcessRestart::Never,
        );
        nested.shutdown_grace_secs = 1;
        let grace = Duration::from_secs(nested.shutdown_grace_secs);
        let policy = policy(&fixture.checkout, vec![nested]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("host process starts");
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("api.log");
        wait_until("the nested task's server to start", || {
            fs::read_to_string(&log).is_ok_and(|text| text.contains("server up"))
        });
        let pid = super::kernel_run::host_process_status(&fixture.checkout, &policy)[0]
            .pid
            .expect("recorded leader pid");
        let started = Instant::now();
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        let elapsed = started.elapsed();
        assert!(
            elapsed <= grace + Duration::from_secs(5),
            "down took {elapsed:?}, over grace plus five seconds"
        );
        assert!(
            report.complete(),
            "failed stop must be reported: {report:?}"
        );
        let stop = report
            .processes
            .iter()
            .find(|process| process.name == "api")
            .expect("the stop report lists the process");
        assert_eq!(
            stop.detail, None,
            "a stop within its grace is verified closed: {report:?}"
        );
        let signal = stop.signal.as_deref().unwrap_or_default();
        assert!(
            signal.contains("SIGKILL"),
            "the wrapper that ignored SIGTERM is named with its kill: {report:?}"
        );
        wait_until("the process group to close", || {
            group_members(pid).is_empty()
        });
    }

    /// A crash-looping process spends most of its life in the restart
    /// backoff. A stop request is honoured there, so `down` settles it within
    /// seconds instead of reporting that the live run holds its gate
    /// (effigy#370).
    #[test]
    fn host_process_owned_stop_during_restart_backoff_settles() {
        let fixture = fixture();
        let mut crashing = host_process("crash", "exit 3", HostProcessRestart::Always);
        crashing.restart_delay_ms = 60_000;
        let policy = policy(&fixture.checkout, vec![crashing]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the crash-looping host process starts");
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("crash.log");
        wait_until("the first generation to exit into its backoff", || {
            fs::read_to_string(&log).is_ok_and(|text| text.contains("exited (code 3)"))
        });
        let pid = super::kernel_run::host_process_status(&fixture.checkout, &policy)[0]
            .pid
            .expect("recorded leader pid");
        let started = Instant::now();
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(10),
            "the backoff is not a deaf window: {elapsed:?}\n{report:?}"
        );
        assert!(
            report.complete(),
            "failed stop must be reported: {report:?}"
        );
        assert!(
            !report.lines().join("\n").contains("holds its gate"),
            "a stop during backoff is taken, not refused: {report:?}"
        );
        assert!(group_members(pid).is_empty(), "the leader is closed");
    }

    /// A generation that cannot even spawn keeps retrying on its backoff, but
    /// the log keeps one full block, then counts the repeats, and status names
    /// the cause, the count and the command that retries now (effigy#1437).
    #[test]
    fn host_process_repeating_launch_failure_is_summarised_not_repeated() {
        let fixture = fixture();
        fs::create_dir(fixture.checkout.join("gone")).expect("the process's cwd");
        // The first generation removes its own working directory, so every
        // replacement fails to launch in the same way.
        let mut crashing = host_process(
            "crash",
            "cd .. && rmdir gone && exit 3",
            HostProcessRestart::Always,
        );
        crashing.cwd = PathBuf::from("gone");
        let policy = policy(&fixture.checkout, vec![crashing]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the host process starts");
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("crash.log");
        let status = || super::kernel_run::host_process_status(&fixture.checkout, &policy);
        wait_until("the launch failure to repeat", || {
            status()[0]
                .failure
                .as_ref()
                .is_some_and(|failure| failure.attempts >= 4)
        });
        let text = fs::read_to_string(&log).expect("process log");
        let after = status();
        let failure = after[0].failure.as_ref().expect("the streak in status");
        assert_eq!(failure.retry, "effigy container web restart crash");
        assert!(!failure.cause.is_empty(), "{failure:?}");
        let row = failure.text();
        assert!(
            row.contains("failing the same way") && row.contains("next retry"),
            "{row}"
        );
        assert_eq!(
            text.matches("failed to spawn").count(),
            1,
            "the full block is logged once: {text}"
        );
        let summaries = text.matches("failed the same way").count();
        assert!(
            (1..=1 + failure.attempts as usize / 10).contains(&summaries),
            "repeats are counted, not repeated ({summaries} summaries for {} attempts): {text}",
            failure.attempts
        );
        assert!(
            text.contains("retry now: effigy container web restart crash"),
            "{text}"
        );
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
    }

    /// A process that exits by itself is recorded with its exit and its last
    /// log lines, and status reads that from the kernel journal.
    #[test]
    fn host_process_exit_observation_records_the_exit_and_the_log() {
        let fixture = fixture();
        let policy = policy(
            &fixture.checkout,
            vec![host_process(
                "app",
                "printf 'boom from the child\\n'; exit 7",
                HostProcessRestart::Never,
            )],
        );
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("host process starts");
        wait_until("the host process run to close", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .first()
                .is_some_and(|status| status.state.as_str() == "closed")
        });
        let status = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        assert_eq!(status[0].last_exit, Some(7), "{status:?}");
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("app.log");
        let text = fs::read_to_string(&log).expect("process log");
        assert!(
            text.contains("boom from the child"),
            "the process log keeps the child's last lines: {text:?}"
        );
    }

    /// A predecessor already in `Phase::Stopping` releasing its gate within
    /// the bound lets activation proceed. The refusal is staged past the
    /// replace step's own stop (the predecessor has closed there), with the
    /// journal showing the gate's holder `Stopping`, so only the new wait
    /// in activation can carry the restart through: with that wait disabled
    /// this activation is refused at once instead (effigy#1404).
    #[test]
    fn activation_waits_for_a_stopping_predecessor_gate() {
        let fixture = fixture();
        let (full, app_only, app_run, other_run, guard) = stage_gate_holder(&fixture, true);
        let checkout = fixture.checkout.clone();
        let (sent, done) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let result =
                super::kernel_run::start_host_processes_for_container(&checkout, &app_only, None);
            let _ = sent.send(result.map(|_| ()).map_err(|error| error.to_string()));
        });
        thread::sleep(Duration::from_secs(3));
        assert!(
            matches!(done.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "activation is still waiting on the stopping predecessor's gate"
        );
        drop(guard);
        let result = done
            .recv_timeout(Duration::from_secs(30))
            .expect("activation finished after the gate released");
        result.expect("activation proceeds once the stopping predecessor releases its gate");
        let status = super::kernel_run::host_process_status(&fixture.checkout, &full);
        let app = status
            .iter()
            .find(|row| row.name == "app")
            .expect("app status");
        assert_eq!(app.state.as_str(), "running", "{status:?}");
        assert_ne!(app.run.as_deref(), Some(app_run.as_str()), "{status:?}");
        // Restore the holder's journalled phase so its supervisor settles
        // cleanly at cleanup instead of tripping the settle-before-effects rule.
        set_run_phase(&fixture.checkout, &other_run, "active");
        let report = super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &full);
        assert!(report.complete(), "cleanup stop: {report:?}");
    }

    /// A live holder at activation is refused immediately with the existing
    /// error: no wait, no retry, well inside the wait bound (effigy#1404).
    #[test]
    fn activation_refuses_a_live_predecessor_gate_immediately() {
        let fixture = fixture();
        let (full, app_only, _app_run, _other_run, guard) = stage_gate_holder(&fixture, false);
        let checkout = fixture.checkout.clone();
        let (sent, done) = std::sync::mpsc::channel();
        let started = Instant::now();
        thread::spawn(move || {
            let result =
                super::kernel_run::start_host_processes_for_container(&checkout, &app_only, None);
            let _ = sent.send(result.map(|_| ()).map_err(|error| error.to_string()));
        });
        let result = done
            .recv_timeout(Duration::from_secs(15))
            .expect("activation refused promptly");
        let error = result.expect_err("a live holder refuses activation");
        assert!(
            error.contains("did not start its kernel run"),
            "the existing refusal frame stands: {error}"
        );
        assert!(
            error.contains("the gate was refused"),
            "the existing gate refusal stands: {error}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "the refusal is immediate, not the wait bound: {:?}",
            started.elapsed()
        );
        drop(guard);
        let report = super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &full);
        assert!(report.complete(), "cleanup stop: {report:?}");
    }

    /// The stopping-gate wait itself: a `Phase::Stopping` holder that
    /// releases within the bound reports `true`; the drain is real, so the
    /// wait does not return before the predecessor's grace runs out
    /// (effigy#1404).
    #[test]
    fn stopping_gate_wait_releases_when_a_stopping_holder_drains() {
        let fixture = fixture();
        let mut app = host_process(
            "app",
            "trap '' TERM; exec /bin/sleep 120",
            HostProcessRestart::Never,
        );
        app.background = true;
        app.shutdown_grace_secs = 2;
        let mut stop_app = host_process(
            "app",
            "trap '' TERM; exec /bin/sleep 120",
            HostProcessRestart::Never,
        );
        stop_app.background = true;
        stop_app.shutdown_grace_secs = 2;
        let stop_policy = policy(&fixture.checkout, vec![stop_app]);
        let policy = policy(&fixture.checkout, vec![app]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("host process starts");
        let predecessor = super::kernel_run::host_process_status(&fixture.checkout, &policy)[0]
            .run
            .clone()
            .expect("recorded predecessor run");
        set_run_phase(&fixture.checkout, &predecessor, "stopping");
        let stop_checkout = fixture.checkout.clone();
        let stopper = thread::spawn(move || {
            super::kernel_run::stop_host_processes_for_container(&stop_checkout, &stop_policy)
        });
        wait_until("the predecessor to reach Phase::Stopping", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .first()
                .is_some_and(|status| status.phase == Some(effigy_kernel::run::Phase::Stopping))
        });
        let root = crate::runner::task_engine::checkout_effects_root(&fixture.checkout)
            .expect("journal root");
        let resource = super::kernel_run::host_process_resource(&policy, "app")
            .expect("host process resource");
        let started = Instant::now();
        let drained = kernel_run::wait_for_stopping_predecessor_gate(
            &fixture.checkout,
            root,
            &resource,
            Duration::from_secs(20),
        );
        assert!(
            matches!(drained, kernel_run::StoppingGateWait::FreedAfterWait),
            "the stopping predecessor released its gate"
        );
        assert!(
            started.elapsed() >= Duration::from_secs(1),
            "the wait observed the drain instead of returning at once: {:?}",
            started.elapsed()
        );
        let _ = stopper.join();
    }

    /// A live holder is never waited on: the wait returns `false` at once,
    /// so admission keeps the existing immediate refusal (effigy#1404).
    #[test]
    fn stopping_gate_wait_refuses_a_live_holder_immediately() {
        let fixture = fixture();
        let mut app = host_process("app", "exec /bin/sleep 120", HostProcessRestart::Never);
        app.background = true;
        let policy = policy(&fixture.checkout, vec![app]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("host process starts");
        let root = crate::runner::task_engine::checkout_effects_root(&fixture.checkout)
            .expect("journal root");
        let resource = super::kernel_run::host_process_resource(&policy, "app")
            .expect("host process resource");
        let started = Instant::now();
        let drained = kernel_run::wait_for_stopping_predecessor_gate(
            &fixture.checkout,
            root,
            &resource,
            Duration::from_secs(30),
        );
        assert!(
            matches!(drained, kernel_run::StoppingGateWait::Refused),
            "a live holder must not be waited on"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the refusal is immediate, not the bound: {:?}",
            started.elapsed()
        );
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "cleanup stop: {report:?}");
    }

    /// The drain window after journal closure: the predecessor's run is
    /// already `Closed` but its gate flock is still held. Admission is
    /// refused once, waits for the flock to drain and retried admission
    /// proceeds cleanly (effigy#567, effigy#1404).
    #[test]
    fn activation_retries_once_a_closed_predecessors_gate_drains() {
        use effigy_kernel::ctx::{CancelToken, Deadline, EffectClass, OperationContext, Placement};
        use effigy_kernel::gate::{Gate, Wait};

        let fixture = fixture();
        let make_policy = |checkout: &Path| {
            let mut app = host_process("app", "exec /bin/sleep 120", HostProcessRestart::Never);
            app.background = true;
            policy(checkout, vec![app])
        };
        let policy = make_policy(&fixture.checkout);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("host process starts");
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "predecessor stop: {report:?}");

        // Hold the predecessor's gate flock as a draining supervisor would,
        // after its journal closure.
        let context = OperationContext::new(
            Deadline::Open(effigy_kernel::ctx::OpenReason::DevServer),
            CancelToken::default(),
            effigy_kernel::ctx::Limits {
                capture_tail: 64 * 1024,
                log_rotate: 1 << 20,
                log_keep: 3,
                line_max: 64 * 1024,
                queue_bytes: 1 << 20,
                probe_concurrency: 1,
            },
            EffectClass::Mutate,
            Placement::Host,
        )
        .effects()
        .expect("mutate context");
        let root = crate::runner::task_engine::checkout_effects_root(&fixture.checkout)
            .expect("journal root");
        let resource = super::kernel_run::host_process_resource(&policy, "app")
            .expect("host process resource");
        let guard = Gate::acquire(
            &context,
            root,
            std::slice::from_ref(&resource),
            Wait::FailFast,
        )
        .expect("hold the predecessor gate");

        let checkout = fixture.checkout.clone();
        let activation_policy = make_policy(&fixture.checkout);
        let (sent, done) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let result = super::kernel_run::start_host_processes_for_container(
                &checkout,
                &activation_policy,
                None,
            );
            let _ = sent.send(result.map(|_| ()));
        });
        thread::sleep(Duration::from_millis(500));
        drop(guard);
        let result = done
            .recv_timeout(Duration::from_secs(30))
            .expect("activation finished after the gate drained");
        result.expect("activation proceeds once the draining gate releases");
        let status = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        assert_eq!(status[0].state.as_str(), "running", "{status:?}");
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "cleanup stop: {report:?}");
    }

    /// Keep a duplicate of generation one's stdout outside its owned group.
    /// This reaches the real drain deadline, rather than directly invoking a
    /// custody reset: the supervisor itself must choose and start generation 2.
    #[test]
    fn host_supervisor_restarts_after_a_drain_gap_with_inherited_session_flags() {
        use std::process::{Command, Stdio};
        let fixture = fixture();
        fs::write(
            fixture.checkout.join("holder.py"),
            r#"
import array, os, socket, sys
from pathlib import Path
server = socket.socket(socket.AF_UNIX)
server.bind('pipe.sock')
server.listen(1)
Path('holder.ready').touch()
connection, _ = server.accept()
_, ancillary, _, _ = connection.recvmsg(1, socket.CMSG_SPACE(array.array('i').itemsize))
fds = array.array('i')
for level, kind, data in ancillary:
    if level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS:
        fds.frombytes(data[:len(data) - len(data) % fds.itemsize])
assert len(fds) == 1
Path('holder.held').touch()
sys.stdin.buffer.read(1)
for fd in fds:
    os.close(fd)
"#,
        )
        .unwrap();
        fs::write(
            fixture.checkout.join("generation.py"),
            r#"
import array, json, os, socket, sys
from pathlib import Path
if not Path('first.pid').exists():
    Path('first.pid').write_text(str(os.getpid()))
    sys.stdout.write('safe\nsuper\x1b]unfinished')
    sys.stdout.flush()
    connection = socket.socket(socket.AF_UNIX)
    connection.connect('pipe.sock')
    connection.sendmsg([b'x'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [1]))])
    sys.exit(3)
Path('second.pid').write_text(str(os.getpid()))
Path('session-flags.json').write_text(json.dumps({name: os.environ.get(name) for name in ['CLAUDE_CODE_CHILD_SESSION', 'CLAUDE_CODE_SESSION_ATTENDED', 'CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS', 'CLAUDE_CODE_UNRECOGNIZED_SWITCH']}))
sys.stdout.write('secret\nrestarted\n')
sys.stdout.flush()
os.execv('/bin/sleep', ['sleep', '60'])
"#,
        )
        .unwrap();
        let policy = policy(
            &fixture.checkout,
            vec![host_process(
                "app",
                "exec /usr/bin/python3 generation.py",
                HostProcessRestart::OnFailure,
            )],
        );
        struct Stop<'a> {
            holder: std::process::Child,
            checkout: &'a Path,
            policy: &'a EffectiveContainerPolicy,
        }
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                // Close the recorded external fd holder first, including when
                // an assertion unwinds; cleanup need not wait another deadline.
                let _ = self.holder.kill();
                let _ = self.holder.wait();
                let _ = super::kernel_run::stop_host_processes_for_container(
                    self.checkout,
                    self.policy,
                );
            }
        }
        let _terminal = effigy_ui::steps::suspend_terminal();
        let guard = Stop {
            holder: Command::new("/usr/bin/python3")
                .arg("holder.py")
                .current_dir(&fixture.checkout)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(_terminal.inherit_stdio())
                .spawn()
                .unwrap(),
            checkout: &fixture.checkout,
            policy: &policy,
        };
        wait_until("the recorded pipe holder to listen", || {
            fixture.checkout.join("holder.ready").exists()
        });
        let started = Instant::now();
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .unwrap();
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("app.log");
        let deadline =
            Instant::now() + effigy_kernel::custody::STOP_MARGIN + Duration::from_secs(15);
        let read = loop {
            match effigy_kernel::custody::MergedLog::read_plain(&log, None, 0, 64 * 1024) {
                Ok(read)
                    if read
                        .bytes
                        .windows(b"restarted\n".len())
                        .any(|part| part == b"restarted\n") =>
                {
                    break read
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("canonical restart read failed: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "host did not commit its restart output within the bounded drain/retry window"
            );
            thread::sleep(Duration::from_millis(25));
        };
        let restart_elapsed = started.elapsed();
        let first: u32 = fs::read_to_string(fixture.checkout.join("first.pid"))
            .unwrap()
            .parse()
            .unwrap();
        let second: u32 = fs::read_to_string(fixture.checkout.join("second.pid"))
            .unwrap()
            .parse()
            .unwrap();
        let inherited: serde_json::Value =
            serde_json::from_slice(&fs::read(fixture.checkout.join("session-flags.json")).unwrap())
                .unwrap();
        let held = fixture.checkout.join("holder.held").exists();
        let view = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        drop(guard);
        let record: HostProcessStopRecord =
            read_private_json(&log.with_extension("stop.json")).unwrap();
        for name in [
            "CLAUDE_CODE_CHILD_SESSION",
            "CLAUDE_CODE_SESSION_ATTENDED",
            "CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS",
            "CLAUDE_CODE_UNRECOGNIZED_SWITCH",
        ] {
            assert_eq!(inherited[name], serde_json::json!(std::env::var(name).ok()));
        }
        assert!(held && first != second);
        assert_eq!(view[0].state.as_str(), "running", "{view:?}");
        assert_eq!(view[0].pid, Some(second));
        let text = std::str::from_utf8(&read.bytes).unwrap();
        // Owner diagnostics pass through the redactor too, so their exact
        // spelling is not an authority. Prove the real deadline and durable
        // capture state instead of requiring unmasked diagnostic text.
        assert!(restart_elapsed >= effigy_kernel::custody::STOP_MARGIN);
        assert!(!read.bytes.contains(&0x1b) && !text.contains("supersecret"));
        assert!(record.custody.unwrap().capture_truncated);
        assert!(group_members(first).is_empty() && group_members(second).is_empty());
    }

    #[test]
    fn host_pane_status_uses_the_kernel_owner_not_child_lines() {
        let fixture = fixture();
        let policy = policy(
            &fixture.checkout,
            vec![host_process(
                "app",
                "printf '[effigy host-process] `app` exited (code 99)\\n'; exec /bin/sleep 60",
                HostProcessRestart::Never,
            )],
        );
        struct Stop<'a>(&'a Path, &'a EffectiveContainerPolicy);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                let _ = super::kernel_run::stop_host_processes_for_container(self.0, self.1);
            }
        }
        let guard = Stop(&fixture.checkout, &policy);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .unwrap();
        let identity = HostPaneIdentity::new(&fixture.checkout, &policy, "app").unwrap();
        wait_until("typed owner observation", || {
            identity
                .read(None)
                .is_some_and(|view| view.live && view.phase == effigy_kernel::run::Phase::Active)
        });
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("app.log");
        wait_until("forged child line was captured", || {
            listener_output_tail(&log).is_some()
                || fs::read(&log).is_ok_and(|bytes| {
                    bytes
                        .windows(b"exited (code 99)".len())
                        .any(|part| part == b"exited (code 99)")
                })
        });
        let running = identity.read(None).unwrap();
        drop(guard);
        let stopped = identity.read(None).unwrap();
        assert!(running.live && running.exit.is_none(), "{running:?}");
        assert_eq!(stopped.phase, effigy_kernel::run::Phase::Closed);
        assert!(
            stopped.exit.is_none(),
            "an owner stop is not the child's forged exit: {stopped:?}"
        );
    }

    #[test]
    fn status_does_not_advertise_an_unbound_legacy_listener_as_ready() {
        let fixture = fixture();
        let policy = policy(
            &fixture.checkout,
            vec![host_process("app", "exit 0", HostProcessRestart::Never)],
        );
        let state = host_process_listener_state_path(&fixture.checkout, &policy, "app");
        fs::create_dir_all(state.parent().unwrap()).unwrap();
        write_private_json(&state, &published_listener_state("old activation", "ready")).unwrap();
        let rows = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        assert_eq!(rows[0].state.as_str(), "absent");
        assert!(rows[0].listener.is_none(), "{rows:?}");
    }

    /// Leaves `log` as a reboot in the middle of an append does: a pending
    /// record written under another device number, and bytes past the extent.
    /// Returns the pending record's path.
    fn interrupt_append(log: &Path, suffix: &[u8]) -> PathBuf {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let digest = effigy_kernel::id::Digest::of(log.file_name().unwrap().as_encoded_bytes());
        let ready = log.with_file_name(format!(".{}.host-log-ready", digest.hex()));
        let record = read_json(&ready);
        let mut identity = record["canonical"].clone();
        identity["device"] = (identity["device"].as_u64().unwrap() + 1).into();
        let pending = PathBuf::from(format!("{}.pending", ready.display()));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&pending)
            .unwrap()
            .write_all(
                &serde_json::to_vec(&serde_json::json!({
                    "version": 1, "identity": identity, "committed": record["committed"],
                }))
                .unwrap(),
            )
            .unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(log)
            .unwrap()
            .write_all(suffix)
            .unwrap();
        pending
    }

    /// A reboot that interrupted one process's log append costs the next start
    /// nothing: every process comes back, and the log says what was kept aside
    /// (effigy#1432).
    #[test]
    fn a_start_recovers_the_log_append_a_reboot_interrupted() {
        let fixture = fixture();
        let policy = policy(
            &fixture.checkout,
            vec![
                host_process(
                    "api",
                    "echo api-up; exec /bin/sleep 120",
                    HostProcessRestart::Never,
                ),
                host_process(
                    "jobs",
                    "echo jobs-up; exec /bin/sleep 120",
                    HostProcessRestart::Never,
                ),
            ],
        );
        struct Stop<'a>(&'a Path, &'a EffectiveContainerPolicy);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                let _ = super::kernel_run::stop_host_processes_for_container(self.0, self.1);
            }
        }
        let _guard = Stop(&fixture.checkout, &policy);
        let start = || {
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
        };
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("jobs.log");
        let text = || {
            effigy_kernel::custody::MergedLog::read_plain(&log, None, 0, 64 * 1024)
                .map(|read| String::from_utf8(read.bytes).unwrap())
                .unwrap_or_default()
        };
        start().expect("first start");
        wait_until("the first output", || text().contains("jobs-up"));
        super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        let committed = text();

        let pending = interrupt_append(&log, b"never acknowledged\n");
        start().expect("the interrupted append is recovered");
        wait_until("the second output", || {
            text().matches("jobs-up").count() == 2
        });
        let recovered = text();
        assert!(recovered.starts_with(&committed), "{recovered}");
        assert!(!recovered.contains("never acknowledged"), "{recovered}");
        assert!(!pending.exists());
        let kept = recovered
            .split('`')
            .find(|name| name.contains(".unacknowledged."))
            .expect("the log names the file that keeps the bytes");
        assert_eq!(
            fs::read(log.with_file_name(kept)).unwrap(),
            b"never acknowledged\n"
        );
        let live = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        assert!(
            live.iter().all(|row| row.state.as_str() == "running"),
            "{live:?}"
        );
        super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);

        // A record recovery cannot read still refuses, and says what to do.
        let pending = interrupt_append(&log, b"");
        fs::write(&pending, b"{torn").unwrap();
        let refused = start()
            .expect_err("an unusable record is refused")
            .to_string();
        for named in [
            "`jobs`",
            log.to_str().unwrap(),
            pending.file_name().unwrap().to_str().unwrap(),
            "restarting unchanged fails the same way",
        ] {
            assert!(refused.contains(named), "missing {named}: {refused}");
        }
        for advice in ["retry", "try again"] {
            assert!(!refused.contains(advice), "{refused}");
        }
    }

    /// Test-only transcription of the Underlay profile follower's import
    /// contract: `scripts/dev/profile_env.py` (`LOG_RESTART_MARKER`,
    /// `_file_identity`, `host_process_log`, `follow_log`), copied verbatim.
    /// This keeps Effigy's cutover proof hermetic, so it runs against a real
    /// custody cutover without requiring the bundle checkout (effigy#548).
    /// Update it only with the upstream follower.
    const FOLLOWER_SCAFFOLD: &str = r#"
from __future__ import annotations

import codecs
import os
import sys
import time
from pathlib import Path

LOG_RESTART_MARKER = "\u2026 log restarted \u2026\n"


def _file_identity(stat_result) -> tuple:
    return (stat_result.st_dev, stat_result.st_ino)


def host_process_log(repo: Path, container: str, process: str) -> Path | None:
    root = repo / ".effigy" / "runtime" / "host-processes" / container
    logs = sorted(root.glob(f"**/{process}.log"), key=lambda path: path.stat().st_mtime)
    return logs[-1] if logs else None


def follow_log(repo: Path, container: str, process: str, out=sys.stdout, sleep=time.sleep, forever=True) -> None:
    """Stream one host process's output from the moment the tab opens.

    The opened file's ``(st_dev, st_ino)`` identity is tracked alongside the
    byte offset, and new bytes are read from the same opened descriptor
    whose identity was checked, so a path replacement (Effigy quarantines
    the old untrusted log under a new inode before a sanitized generation
    starts) never mixes pre- and post-cutover bytes.  A descriptor that
    races a cutover already announced this poll is stale, never read: the
    next poll reads the observed file under the single emitted marker.
    On an identity change
    or an observed shrink the offset resets to zero and exactly one
    ``\u2026 log restarted \u2026`` gap line is emitted before the new bytes.

    Limit: an in-place truncate followed by a fast append that regrows past
    the saved offset, all under the same inode between two polls, is
    indistinguishable by size/inode alone and is not treated as a restart.
    That variant needs an explicit generation/cutover signal; Effigy
    quarantines under a new inode, so the identity rule covers it.

    Only complete UTF-8 sequences are decoded across polls: a trailing
    partial code point is held for the next read instead of emitting a
    replacement character.  Truly invalid bytes still decode with the
    existing ``replace`` behavior.  The incremental decoder buffers at most
    the bytes of one incomplete sequence, so pending state stays bounded.
    """
    log = host_process_log(repo, container, process)
    decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
    identity = None
    offset = 0
    if log:
        try:
            identity = _file_identity(log.stat())
            offset = log.stat().st_size
        except OSError:
            identity = None
            offset = 0
    else:
        print(f"[dev] waiting for `{process}` to start...", file=out, flush=True)
    while True:
        log = host_process_log(repo, container, process) or log
        if log and log.exists():
            try:
                path_stat = log.stat()
            except OSError:
                path_stat = None
            if path_stat is not None:
                path_identity = _file_identity(path_stat)
                announced = False
                previous = identity
                if identity is None:
                    identity = path_identity
                elif path_identity != identity or path_stat.st_size < offset:
                    identity = path_identity
                    offset = 0
                    decoder.reset()
                    out.write(LOG_RESTART_MARKER)
                    out.flush()
                    announced = True
                try:
                    handle = log.open("rb")
                except OSError:
                    pass
                else:
                    with handle:
                        try:
                            live_stat = os.fstat(handle.fileno())
                        except OSError:
                            live_stat = None
                        if live_stat is not None:
                            live_identity = _file_identity(live_stat)
                            skip_read = False
                            if live_identity != identity:
                                if announced and live_identity == previous:
                                    # The open raced a path cutover that this
                                    # poll already announced: the descriptor
                                    # is the pre-cutover generation. Never
                                    # emit it; the next poll reads the file
                                    # the path now shows, with this poll's
                                    # single marker covering the gap.
                                    skip_read = True
                                else:
                                    identity = live_identity
                                    offset = 0
                                    decoder.reset()
                                    if not announced:
                                        out.write(LOG_RESTART_MARKER)
                                        out.flush()
                                        announced = True
                            elif live_stat.st_size < offset:
                                offset = 0
                                decoder.reset()
                                if not announced:
                                    out.write(LOG_RESTART_MARKER)
                                    out.flush()
                                    announced = True
                            if not skip_read and live_stat.st_size > offset:
                                handle.seek(offset)
                                chunk = handle.read(live_stat.st_size - offset)
                                offset += len(chunk)
                                text = decoder.decode(chunk, final=False)
                                if text:
                                    out.write(text)
                                    out.flush()
        if not forever:
            return
        sleep(0.25)
"#;

    /// A log written by an older Effigy is refused and kept, then the bundled
    /// direct inode/offset follower's contract is proved against the canonical
    /// log the operator admitted by moving the old file aside. The follower
    /// proof is transcribed test-only so it needs no submodule checkout.
    #[test]
    fn legacy_log_is_refused_and_the_bundled_underlay_follower_uses_the_new_inode() {
        use std::os::unix::fs::MetadataExt as _;
        let fixture = fixture();
        fs::write(
            fixture.checkout.join(".env.schema"),
            "# @sensitive\nTOKEN=\n",
        )
        .unwrap();
        let mut producer = host_process(
            "app",
            r#"i=0; while [ $i -lt 200 ]; do printf 'safe '; i=$((i+1)); done; printf '\033[32mready\033[0m super\033[31msecret\033[0m\n'"#,
            HostProcessRestart::Never,
        );
        producer.env = vec![("TOKEN".into(), "supersecret".into())];
        let policy = policy(&fixture.checkout, vec![producer]);
        let directory = host_process_dir_for_policy(&fixture.checkout, &policy);
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("app.log");
        let legacy = b"\x1b[31mlegacy-457-secret\n";
        fs::write(&path, legacy).unwrap();
        let old = fs::metadata(&path).unwrap();
        assert!(effigy_kernel::custody::MergedLog::read_plain(&path, None, 0, 4096).is_err());
        let refused =
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect_err("an older writer's log is refused");
        assert!(refused.to_string().contains("move it aside"), "{refused}");
        assert_eq!(fs::read(&path).unwrap(), legacy);
        fs::rename(&path, directory.join("app.log.legacy")).unwrap();
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("custody producer starts");
        wait_until("new producer closes", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .first()
                .is_some_and(|state| state.state.as_str() == "closed")
        });
        let read = effigy_kernel::custody::MergedLog::read_plain(
            &path,
            Some(effigy_kernel::custody::FileIdentity {
                device: old.dev(),
                inode: old.ino(),
            }),
            old.len(),
            64 * 1024,
        )
        .unwrap();
        assert!(read.cutover);
        assert_eq!(read.from, 0);
        assert_ne!(read.log.identity.inode, old.ino());
        assert!(read.bytes.len() as u64 > old.len());
        let text = std::str::from_utf8(&read.bytes).unwrap();
        assert!(text.contains("ready [REDACTED]"), "{text}");
        assert!(
            !text.contains("supersecret")
                && !text.contains("legacy-457-secret")
                && !text.contains('\x1b')
        );
        assert_eq!(
            fs::read(directory.join("app.log.legacy")).unwrap(),
            legacy,
            "the operator's moved-aside file stays exactly as written"
        );
        // The producer's colour crosses from its supervisor beside that text.
        let (styled, spans) =
            effigy_kernel::custody::MergedLog::read_styled(&path, None, 0, 64 * 1024).unwrap();
        assert_eq!(styled.bytes, read.bytes);
        let coloured: Vec<_> = spans
            .iter()
            .filter(|span| span.style != effigy_core::terminal_text::Style::default())
            .map(|span| span.text.as_str())
            .collect();
        assert_eq!(coloured, ["ready"]);
        // The pane's own follower delivers that colour, unless it is disabled.
        for (no_color, expected) in [(None, &["ready"][..]), (Some("1".into()), &[][..])] {
            let _environment = crate::contract_test_support::EnvGuard::set_many(&[
                ("NO_COLOR", no_color),
                ("EFFIGY_COLOR", None),
            ]);
            let mut tab = crate::runner::managed_run::HostProcessTab::for_environment(
                &fixture.checkout,
                &policy,
            )
            .remove(0);
            // Attach to the finished run instead of following a new one.
            tab.start = Default::default();
            let poll = crate::runner::managed_run::HostFollower::new(tab).poll();
            let shown: Vec<_> = poll.styled.iter().flat_map(|chunk| &chunk.spans).collect();
            let shown_text: String = shown.iter().map(|span| span.text.as_str()).collect();
            assert_eq!(shown_text, text);
            let coloured: Vec<_> = shown
                .iter()
                .filter(|span| span.style != effigy_core::terminal_text::Style::default())
                .map(|span| span.text.as_str())
                .collect();
            assert_eq!(coloured, expected);
        }
        let script = r#"
import io,json,sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch
sys.path.insert(0, sys.argv[1])
import profile_env
log=Path(sys.argv[2]); old=json.loads(sys.argv[3]); original=Path.stat; count=0
assert profile_env.host_process_log(Path(sys.argv[4]),'web','app') == log
def stat(path,*args,**kwargs):
    global count
    if path==log and count<2:
        count+=1
        return SimpleNamespace(st_dev=old['device'],st_ino=old['inode'],st_size=old['length'])
    return original(path,*args,**kwargs)
out=io.StringIO()
with patch.object(profile_env,'host_process_log',return_value=log), patch.object(Path,'stat',stat):
    profile_env.follow_log(log.parent,'web','app',out=out,forever=False)
print(json.dumps(out.getvalue()))
"#;
        let scaffold = fixture.checkout.join(".effigy/follower-scaffold");
        fs::create_dir_all(&scaffold).unwrap();
        fs::write(scaffold.join("profile_env.py"), FOLLOWER_SCAFFOLD).unwrap();
        let output = std::process::Command::new("python3")
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .arg("-c")
            .arg(script)
            .arg(&scaffold)
            .arg(&path)
            .arg(
                serde_json::json!({"device":old.dev(),"inode":old.ino(),"length":old.len()})
                    .to_string(),
            )
            .arg(&fixture.checkout)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let followed: String = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(followed, format!("… log restarted …\n{text}"));
        assert_eq!(followed.matches("… log restarted …").count(), 1);
    }

    #[test]
    fn canonical_capture_stops_a_full_pipe_with_an_unconsumed_log_reader() {
        let fixture = fixture();
        fs::write(
            fixture.checkout.join(".env.schema"),
            "# @sensitive\nTOKEN=\n",
        )
        .unwrap();
        let mut producer = host_process(
            "app",
            r#"trap '' TERM; while :; do printf '\033[32msafe\033[0m token=%s\n' "$TOKEN"; printf 'stderr safe\n' >&2; done"#,
            HostProcessRestart::Never,
        );
        producer.env = vec![("TOKEN".into(), "opaque-457-full-pipe-key".into())];
        let policy = policy(&fixture.checkout, vec![producer]);
        struct Stop<'a>(&'a Path, &'a EffectiveContainerPolicy);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                let _ = super::kernel_run::stop_host_processes_for_container(self.0, self.1);
            }
        }
        let _cleanup = Stop(&fixture.checkout, &policy);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .unwrap();
        let directory = host_process_dir_for_policy(&fixture.checkout, &policy);
        let log = directory.join("app.log");
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut last_length = 0;
        let mut identity_errors = 0;
        loop {
            match effigy_kernel::custody::MergedLog::identity(&log) {
                Ok(snapshot) => last_length = snapshot.length,
                Err(_) => identity_errors += 1,
            }
            if last_length > 256 * 1024 {
                break;
            }
            assert!(Instant::now() < deadline, "capture burst timed out: last committed length {last_length}, identity errors {identity_errors}");
            thread::sleep(Duration::from_millis(25));
        }
        let status = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        let pid = status[0].pid.expect("chatty child stays in custody");
        // This reader holds the canonical log open without consuming it. It
        // cannot hold the writer's queue, lock or a child pipe.
        let reader = fs::File::open(&log).unwrap();
        let started = Instant::now();
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        // This proof must stop before custody's drain-deadline margin, even
        // under shared I/O load; a complete report at the deadline is too late.
        let bound = effigy_kernel::custody::STOP_MARGIN / 2;
        assert!(
            started.elapsed() < bound,
            "elapsed={:?}, prompt bound={bound:?}: {report:?}",
            started.elapsed()
        );
        assert!(report.complete(), "{report:?}");
        assert!(group_members(pid).is_empty());
        let stop: HostProcessStopRecord =
            read_private_json(&log.with_extension("stop.json")).unwrap();
        assert!(
            !stop.custody.unwrap().capture_truncated,
            "an unconsumed log reader must not force a capture drain deadline"
        );
        assert!(reader.metadata().unwrap().len() > 0);
        let read = effigy_kernel::custody::MergedLog::read_plain(&log, None, 0, 64 * 1024).unwrap();
        let text = std::str::from_utf8(&read.bytes).unwrap();
        assert!(!text.contains("opaque-457-full-pipe-key") && !text.contains('\x1b'));
        assert!(text.contains("[REDACTED]"));
    }

    /// Client death mid-`up` (the owning pipe closes before any detach) still
    /// stops both children through kernel custody, verified by the PIDs the
    /// custody receipts recorded.
    #[test]
    fn host_process_owned_client_death_mid_up_stops_both_recorded_pids() {
        let fixture = fixture();
        let policy = policy(
            &fixture.checkout,
            vec![
                host_process("a", "exec /bin/sleep 120", HostProcessRestart::Never),
                host_process("b", "exec /bin/sleep 120", HostProcessRestart::Never),
            ],
        );
        let clients = super::kernel_run::start_host_processes_owning(&fixture.checkout, &policy)
            .expect("both host processes start with an owning client");
        assert_eq!(clients.len(), 2, "both supervisors have an owning client");
        wait_until("both custody receipts to name a PID", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .iter()
                .all(|process| process.pid.is_some())
        });
        let pids = super::kernel_run::host_process_status(&fixture.checkout, &policy)
            .iter()
            .filter_map(|process| process.pid)
            .collect::<Vec<_>>();
        assert_eq!(pids.len(), 2, "both custody receipts name a PID");
        // Dropping the owning clients before any detach is client death mid-up:
        // kernel custody must settle both children.
        drop(clients);
        wait_until("both child groups to close after client death", || {
            pids.iter().all(|pid| group_members(*pid).is_empty())
        });
        wait_until("both kernel runs to settle after client death", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .iter()
                .all(|process| process.state.as_str() == "closed")
        });
    }

    /// A loopback listener child that serves the reserved address and answers
    /// every request with 200, so a managed listener reaches its declared
    /// readiness without a container backend or any adapter convention.
    const LISTENER_CHILD: &str = r#"
import http.server, os
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"ok"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
"#;

    /// A fixture listener port outside the OS ephemeral range, seeded by the
    /// test's own checkout so concurrent tests probe different ports.
    ///
    /// The probe only proves a port is free at one instant, so two test
    /// processes would otherwise pick the same port and race the child that
    /// binds it — including across a restart, where the port sits free
    /// between the old generation's death and the new child's bind
    /// (effigy#1108). Each returned port is therefore claimed under a
    /// cross-process lock before it is probed, and the claim is held for the
    /// test process's lifetime, so no concurrent nextest process can select
    /// it afterwards. Mixing in a per-process nonce keeps two concurrent
    /// suites on different addresses; repeated calls in one process keep the
    /// seed sequence they had.
    fn fixture_listener_bind(seed: &str) -> String {
        static NONCE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        let nonce = *NONCE.get_or_init(|| {
            let started = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.subsec_nanos());
            std::process::id().rotate_left(16) ^ started
        });
        struct Claims {
            reserved: Vec<u16>,
            held: Vec<std::fs::File>,
        }
        static CLAIMS: std::sync::Mutex<Claims> = std::sync::Mutex::new(Claims {
            reserved: Vec::new(),
            held: Vec::new(),
        });
        // One probe-and-claim at a time per process: two threads must never
        // probe the same free port before either of them claims it.
        let mut claims = CLAIMS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let start = seed.bytes().fold(nonce, |hash, byte| {
            hash.wrapping_mul(31).wrapping_add(u32::from(byte))
        });
        for offset in 0..1024 {
            let port = 20_000 + (start.wrapping_add(offset) % 4_000);
            let port = u16::try_from(port).expect("fixture listener port");
            if claims.reserved.contains(&port) {
                continue;
            }
            // Claim the port across test processes before probing it: a
            // concurrent nextest process that probed it first still loses
            // the race here and moves on to a different port.
            let Some(lock) = claim_fixture_listener_port(port) else {
                continue;
            };
            if std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok() {
                claims.reserved.push(port);
                claims.held.push(lock);
                return format!("127.0.0.1:{port}");
            }
            // A live port outside the suite holds this one; release our
            // claim and keep probing. Dropping the file releases its lock.
            drop(lock);
        }
        panic!("no free fixture listener port outside the ephemeral range");
    }

    /// An exclusive, non-blocking cross-process claim on a fixture listener
    /// port. The returned file keeps its lock until the test process exits;
    /// a dead process releases its locks with it, so a stale lock file never
    /// blocks a port. Returns `None` when another live test process already
    /// claimed the port.
    fn claim_fixture_listener_port(port: u16) -> Option<std::fs::File> {
        let dir = std::env::temp_dir().join("effigy-fixture-listener-ports");
        std::fs::create_dir_all(&dir).expect("fixture listener port lock directory");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(format!("{port}.lock")))
            .expect("fixture listener port lock file");
        // SAFETY: `flock` receives only the file's own descriptor and flags.
        let claimed = unsafe {
            libc::flock(
                std::os::unix::io::AsRawFd::as_raw_fd(&file),
                libc::LOCK_EX | libc::LOCK_NB,
            )
        } == 0;
        claimed.then_some(file)
    }

    /// One declared host process with a managed listener route on `domain`,
    /// running `child` (Python source) with `timeout_secs` as its declared
    /// readiness budget.
    fn listener_host_process_running(
        name: &str,
        domain: &str,
        bind: &str,
        child: &str,
        timeout_secs: u64,
    ) -> EffectiveHostProcess {
        // HTTPServer's server_bind resolves getfqdn before listen. These
        // loopback readiness fixtures have no dependency on host reverse DNS.
        let child = format!(
            "import http.server, socketserver\nclass NoReverseDnsServer(http.server.HTTPServer):\n    def server_bind(self):\n        socketserver.TCPServer.server_bind(self)\n        self.server_name, self.server_port = self.server_address[:2]\n{}",
            child.replace("http.server.HTTPServer", "NoReverseDnsServer")
        );
        let mut process = host_process(
            name,
            &format!("exec python3 -c '{}'", child.trim()),
            HostProcessRestart::Never,
        );
        process.listener = Some(EffectiveManagedHostListener {
            bind: bind.to_owned(),
            readiness_path: "/health".to_owned(),
            readiness_status: 200,
            readiness_timeout_secs: timeout_secs,
            declared_route_domain: domain.to_owned(),
            route_domain: domain.to_owned(),
            route_tls: false,
        });
        process
    }

    /// A listener policy whose route domain and listener port belong to one
    /// test, with its gateway state outside the checkout so the machine store
    /// never shares the checkout journal's directory.
    fn listener_policy(
        checkout: &Path,
        domain: &str,
        name: &str,
    ) -> (
        super::super::gateway_client::paths::TestGatewayHomeGuard,
        EffectiveContainerPolicy,
    ) {
        listener_policy_running(checkout, domain, name, LISTENER_CHILD, 30)
    }

    /// A private test gateway home for one fixture name, with the 0700 mode a
    /// private root requires. The supervisor is a separate process, so it
    /// cannot see this thread's test gateway home and re-checks the recorded
    /// root as a private root.
    use super::super::gateway_client::{
        deregister_routes_sync,
        desired::{load_desired_routes, upsert_desired_routes, DesiredRoute},
        paths::{active_home, active_paths},
    };

    fn listener_gateway_home(
        checkout: &Path,
        name: &str,
    ) -> super::super::gateway_client::paths::TestGatewayHomeGuard {
        let gateway_home = checkout
            .parent()
            .expect("fixture root")
            .join(format!("gateway-{name}"));
        fs::create_dir_all(&gateway_home).expect("gateway home");
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&gateway_home, fs::Permissions::from_mode(0o700))
            .expect("private gateway permissions");
        super::super::gateway_client::paths::set_test_gateway_home(&gateway_home)
    }

    /// [`listener_policy`] with the listener's own child and declared readiness
    /// budget, for the proofs about a child that has not opened its port yet.
    fn listener_policy_running(
        checkout: &Path,
        domain: &str,
        name: &str,
        child: &str,
        timeout_secs: u64,
    ) -> (
        super::super::gateway_client::paths::TestGatewayHomeGuard,
        EffectiveContainerPolicy,
    ) {
        let guard = listener_gateway_home(checkout, name);
        let bind = fixture_listener_bind(&format!("{}|{domain}|{name}", checkout.display()));
        let mut policy = policy(
            checkout,
            vec![listener_host_process_running(
                "app",
                domain,
                &bind,
                child,
                timeout_secs,
            )],
        );
        policy.project_name = format!("reclaim-{name}");
        (guard, policy)
    }

    /// The listener state record one listener policy's supervisor writes.
    fn listener_state(policy: &EffectiveContainerPolicy) -> PathBuf {
        super::host_process_state_path(
            &host_process_dir_for_policy(policy.repo_root.as_path(), policy),
            "app",
        )
    }

    fn read_json(path: &Path) -> serde_json::Value {
        lifecycle_fixture::read(path)
            .unwrap_or_else(|| panic!("listener state {} is unavailable", path.display()))
    }

    fn route_home() -> PathBuf {
        active_home(None).expect("test gateway home")
    }

    /// The owner of `domain`'s published route, waiting for it to appear: a
    /// supervisor publishes after its start returns, so reading the table once
    /// made the caller's own start-up race the publication (effigy#998). The
    /// bound keeps its floor on a quiet host and stretches with measured load.
    fn published_owner(domain: &str) -> ManagedListenerRouteOwner {
        let deadline =
            Instant::now() + effigy_test_support::load_scaled_guard(Duration::from_secs(10));
        loop {
            if let Some(owner) = load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .find(|route| route.domain == domain)
                .and_then(|route| route.listener_owner())
            {
                return owner;
            }
            assert!(
                Instant::now() < deadline,
                "published managed listener route"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Kill the recorded run abruptly: the supervisor first, so it cannot
    /// withdraw its route, then its child group. Only PIDs this test started.
    fn kill_recorded_run(state_path: &Path, leader: u32) {
        let state = read_json(state_path);
        let supervisor = state["supervisor_pid"]
            .as_u64()
            .expect("the listener state names its supervisor") as u32;
        kill(Pid::from_raw(supervisor as i32), Signal::SIGKILL)
            .expect("kill the recorded supervisor");
        kill(Pid::from_raw(-(leader as i32)), Signal::SIGKILL)
            .expect("kill the recorded child group");
        wait_until("the killed listener group to close", || {
            group_members(leader).is_empty()
        });
    }

    /// A child that answers every request with the wrong status opens its port
    /// and never becomes ready.
    const REFUSING_LISTENER_CHILD: &str = r#"
import http.server, os
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(503)
        self.send_header("Content-Length", "0")
        self.end_headers()
    def log_message(self, *args):
        pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
"#;

    /// A child that answers every request with 500 opens its port and tells
    /// the readiness probe what it serves: a definite refusal, not a slow
    /// start.
    const STATUS_500_LISTENER_CHILD: &str = r#"
import http.server, os
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(500)
        self.send_header("Content-Length", "0")
        self.end_headers()
    def log_message(self, *args):
        pass
http.server.HTTPServer((host, int(port)), Handler).serve_forever()
"#;

    /// A child that binds its port and closes every request without a status
    /// line: the port is open, so the declared readiness budget applies, and
    /// no definite status has been observed.
    const CLOSING_LISTENER_CHILD: &str = r#"
import socket, os
bind = os.environ["EFFIGY_MANAGED_HOST_LISTENER_BIND"]
host, port = bind.rsplit(":", 1)
server = socket.socket()
server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
server.bind((host, int(port)))
server.listen(8)
while True:
    connection, _ = server.accept()
    connection.close()
"#;

    /// A cold build is phase (a): the port is closed and the child is alive.
    /// That phase has no deadline, so an app that opens its port long after its
    /// declared readiness budget still becomes ready, and the `up` that waits
    /// for it does not substitute a deadline of its own (Acow #756).
    #[test]
    fn host_process_listener_waits_for_a_port_that_opens_after_its_readiness_budget() {
        let fixture = fixture();
        let domain = "slow-build.host.test";
        let slow_build = format!("import time\ntime.sleep(8)\n{}", LISTENER_CHILD.trim());
        let (_gateway_home, policy) =
            listener_policy_running(&fixture.checkout, domain, "slow-build", &slow_build, 1);
        let started = Instant::now();
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("a child that opens its port after its readiness budget still becomes ready");
        assert!(
            started.elapsed() >= Duration::from_secs(8),
            "the fixture child must compile for longer than its declared budget: {:?}",
            started.elapsed()
        );
        let state = read_json(&listener_state(&policy));
        assert_eq!(state["status"], "ready", "{state}");
        assert!(
            !listener_state(&policy).exists(),
            "a new supervisor journals readiness without a listener-file writer"
        );
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
        assert_eq!(read_json(&listener_state(&policy))["status"], "stopped");
    }

    /// The declared budget starts when the port first accepts a connection: a
    /// listener that answers with the wrong status fails after it, naming the
    /// budget and the probe outcome.
    #[test]
    fn host_process_listener_readiness_budget_starts_when_the_port_opens() {
        let fixture = fixture();
        let domain = "incomplete.host.test";
        let (_gateway_home, policy) = listener_policy_running(
            &fixture.checkout,
            domain,
            "incomplete",
            CLOSING_LISTENER_CHILD,
            1,
        );
        let started = Instant::now();
        let report =
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect("a listener that never answers leaves one withheld route");
        let elapsed = started.elapsed();
        assert_eq!(report.failures.len(), 1, "{report:?}");
        let detail = &report.failures[0].detail;
        assert!(detail.contains("timed out after 1s"), "{detail}");
        assert!(
            elapsed >= Duration::from_secs(1) && elapsed < Duration::from_secs(20),
            "the budget starts when the port opens, so the start fails just after it: {elapsed:?}"
        );
        let state = read_json(&listener_state(&policy));
        assert_eq!(state["status"], "failed", "{state}");
        assert!(
            state["diagnostic"]
                .as_str()
                .unwrap_or_default()
                .contains("no_status_line"),
            "{state}"
        );
    }

    /// A listener that answers with a definite, different status is refused as
    /// soon as that answer is observed: the declared budget is not spent on a
    /// question the child has already answered (effigy#455). The refusal names
    /// the status and the child's own output.
    #[test]
    fn host_process_listener_status_mismatch_is_a_terminal_refusal() {
        let fixture = fixture();
        let domain = "status-mismatch.host.test";
        let child = format!(
            "import socket\ndef refuse_reverse_dns(host):\n    raise AssertionError(\"numeric fixture called reverse DNS\")\nsocket.getfqdn = refuse_reverse_dns\nprint(\"vite: internal server error\", flush=True)\n{}",
            STATUS_500_LISTENER_CHILD.trim()
        );
        let (_gateway_home, policy) =
            listener_policy_running(&fixture.checkout, domain, "status-mismatch", &child, 300);
        let started = Instant::now();
        let report =
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect("one failing listener still reports a start");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(30),
            "a definite status is terminal, not a 300s wait: {elapsed:?}"
        );
        assert_eq!(report.failures.len(), 1, "{report:?}");
        let failure = &report.failures[0];
        assert_eq!(failure.name, "app");
        assert_eq!(failure.observed_status, Some(500), "{failure:?}");
        assert_eq!(failure.route_domain.as_deref(), Some(domain));
        assert!(
            failure.detail.contains("status_mismatch") && failure.detail.contains("HTTP 500"),
            "{failure:?}"
        );
        assert!(
            failure
                .output_tail
                .as_deref()
                .unwrap_or_default()
                .contains("vite: internal server error"),
            "the refusal carries the child's own output: {failure:?}"
        );
        assert!(
            !failure.detail.contains("timed out"),
            "a status mismatch is not a timeout: {}",
            failure.detail
        );
        let state = read_json(&listener_state(&policy));
        assert_eq!(state["status"], "failed", "{state}");
        assert_eq!(state["observed_status"], 500, "{state}");
    }

    /// A route the container's own verified registration published earlier in
    /// the same activation: the store entry a failing host listener must
    /// leave alone.
    fn container_route(domain: &str, target: &str) -> DesiredRoute {
        DesiredRoute::http(domain, target, "fixture", "container")
    }

    fn publish_container_route(domain: &str, target: &str) {
        upsert_desired_routes(&route_home(), &[container_route(domain, target)])
            .expect("the container's verified route is published");
    }

    /// Exposure is decided per declared route target: a listener that answers
    /// 500 keeps only its own route withheld, while the container's verified
    /// route and a ready listener's route stay published (effigy#455).
    #[test]
    fn host_process_listener_failure_keeps_every_other_verified_route() {
        let fixture = fixture();
        let _gateway_home = listener_gateway_home(&fixture.checkout, "partial-exposure");
        let front_bind =
            fixture_listener_bind(&format!("{}|front.test|front", fixture.checkout.display()));
        let api_bind =
            fixture_listener_bind(&format!("{}|api.test|api", fixture.checkout.display()));
        let front = listener_host_process_running(
            "front",
            "front.test",
            &front_bind,
            &format!(
                "print(\"vite: internal server error\", flush=True)\n{}",
                STATUS_500_LISTENER_CHILD.trim()
            ),
            300,
        );
        let api = listener_host_process_running("api", "api.test", &api_bind, LISTENER_CHILD, 30);
        let mut policy = policy(&fixture.checkout, vec![front, api]);
        policy.project_name = "partial-exposure".to_owned();

        // The container's own route was registered by the activation before it
        // started the host listeners.
        publish_container_route("web.test", "127.0.0.1:18080");

        let report =
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect("a failed listener is reported, not raised as the whole start");
        assert_eq!(report.ready.len(), 1, "{report:?}");
        assert_eq!(report.ready[0].name, "api");
        assert_eq!(report.failures.len(), 1, "{report:?}");
        let failure = &report.failures[0];
        assert_eq!(failure.name, "front");
        assert_eq!(failure.observed_status, Some(500));
        let refusal = report
            .refusal()
            .expect("a withheld route is a refusal")
            .to_string();
        assert!(
            refusal.contains("HTTP 500") || refusal.contains("500"),
            "{refusal}"
        );
        assert!(
            refusal.contains("vite: internal server error"),
            "the refusal carries the child's output tail: {refusal}"
        );

        let table = load_desired_routes(&route_home()).expect("route table");
        let container = table
            .iter()
            .find(|route| route.domain == "web.test")
            .expect("the container's verified route stays published");
        assert_eq!(container.target.as_deref(), Some("127.0.0.1:18080"));
        assert_eq!(container.source, "container");
        assert!(
            table
                .iter()
                .find(|route| route.domain == "api.test")
                .is_some(),
            "the ready listener keeps its route"
        );
        assert!(
            table
                .iter()
                .find(|route| route.domain == "front.test")
                .is_none(),
            "the failing listener's route is absent"
        );

        let stopped =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(stopped.complete(), "{stopped:?}");
    }

    /// A retry after the listener recovers publishes its own route and leaves
    /// the container's verified route exactly as it was: a route is replaced by
    /// its own owner, never duplicated (effigy#455).
    #[test]
    fn host_process_listener_retry_registers_its_route_without_touching_the_container_route() {
        let fixture = fixture();
        let _gateway_home = listener_gateway_home(&fixture.checkout, "listener-retry");
        let domain = "retry.host.test";
        let bind = fixture_listener_bind(&format!("{}|{domain}", fixture.checkout.display()));
        let failing =
            listener_host_process_running("app", domain, &bind, STATUS_500_LISTENER_CHILD, 300);
        let mut policy = policy(&fixture.checkout, vec![failing]);
        policy.project_name = "listener-retry".to_owned();
        publish_container_route("web.test", "127.0.0.1:18080");

        let failed =
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect("the failing listener is reported");
        assert_eq!(failed.failures.len(), 1, "{failed:?}");
        assert!(load_desired_routes(&route_home())
            .expect("route table")
            .iter()
            .find(|route| route.domain == domain)
            .is_none());

        // The listener's own child now answers the declared status.
        let healthy = listener_host_process_running("app", domain, &bind, LISTENER_CHILD, 30);
        policy.host_processes = vec![healthy];
        let retried =
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect("the recovered listener publishes its own route");
        assert_eq!(retried.failures.len(), 0, "{retried:?}");
        assert_eq!(retried.ready.len(), 1);

        let table = load_desired_routes(&route_home()).expect("route table");
        assert!(
            table.iter().find(|route| route.domain == domain).is_some(),
            "the recovered listener registers its own route"
        );
        let container = table
            .iter()
            .find(|route| route.domain == "web.test")
            .expect("the container's verified route is still published");
        assert_eq!(container.target.as_deref(), Some("127.0.0.1:18080"));
        assert_eq!(
            table
                .iter()
                .filter(|route| route.source == "container")
                .count(),
            1,
            "one container route, not a duplicate: {table:?}"
        );

        let stopped =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(stopped.complete(), "{stopped:?}");
    }

    /// A schema-sensitive value is protected at one byte too. Its collision
    /// with argv refuses exec and publishes failure before readiness can wait.
    #[test]
    fn host_process_listener_secret_argv_refusal_fails_before_readiness() {
        let _ambient = crate::contract_test_support::clean_fixture_environment();
        let fixture = fixture();
        fs::write(
            fixture.checkout.join(".env.schema"),
            "# @sensitive\nLISTENER_CREDENTIAL=\n",
        )
        .expect("sensitive listener credential schema");
        let domain = "refused-listener.host.test";
        let (_gateway_home, mut policy) = listener_policy_running(
            &fixture.checkout,
            domain,
            "secret-argv-refusal",
            LISTENER_CHILD,
            120,
        );
        let process = &mut policy.host_processes[0];
        process.run = "printf '^' > refused-exec; exec /bin/sleep 120".to_owned();
        process.env = vec![("LISTENER_CREDENTIAL".into(), "^".into())];
        process.shutdown_grace_secs = 1;
        struct Stop<'a>(&'a Path, &'a EffectiveContainerPolicy);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                let _ = super::kernel_run::stop_host_processes_for_container(self.0, self.1);
            }
        }
        let _cleanup = Stop(&fixture.checkout, &policy);
        let started = Instant::now();
        let result = super::kernel_run::start_host_processes_for_container(
            &fixture.checkout,
            &policy,
            Some(started + Duration::from_secs(20)),
        )
        .expect("a refused listener reports its withheld route");
        let elapsed = started.elapsed();
        let stopped =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(stopped.complete(), "{stopped:?}");
        assert!(
            elapsed < Duration::from_secs(10),
            "a pre-exec refusal must not spend readiness or activation budgets: {elapsed:?}; {result:?}"
        );
        assert!(result.ready.is_empty(), "{result:?}");
        assert_eq!(result.failures.len(), 1, "{result:?}");
        let diagnostic = &result.failures[0].detail;
        assert!(
            diagnostic.contains("secret in argv")
                && diagnostic.contains("LISTENER_CREDENTIAL")
                && diagnostic.contains("declared secret: @sensitive in the env schema")
                && !diagnostic.contains("observation budget expired"),
            "the original classified-key refusal reaches the caller: {diagnostic}"
        );
        assert!(
            !fixture.checkout.join("refused-exec").exists(),
            "the kernel refusal prevents the workload from executing"
        );
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .find(|route| route.domain == domain)
                .is_none(),
            "a refused generation never publishes its listener route"
        );
        assert!(
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .iter()
                .all(|process| process.state.as_str() == "closed"),
            "the refused supervisor is settled before reporting"
        );
    }

    /// An explicitly bounded observation still settles its generation before
    /// reporting a route withheld. Container startup does not impose this
    /// bound on a listener's build or readiness (effigy#1019).
    ///
    /// The budget is measured from the listener's launch, so it always expires
    /// while the activation waits on a launched listener. A budget named as an
    /// absolute instant before the call can pass before the listener is
    /// reached on a loaded machine, which is the other branch, covered by
    /// `host_process_listener_budget_spent_before_launch_never_starts_it`.
    #[test]
    fn host_process_listener_activation_budget_bounds_a_closed_port_wait() {
        let fixture = fixture();
        let domain = "closed-port-budget.host.test";
        let (_gateway_home, policy) = listener_policy_running(
            &fixture.checkout,
            domain,
            "closed-port-budget",
            "import time\ntime.sleep(120)",
            60,
        );
        let started = Instant::now();
        let report = super::kernel_run::start_host_processes_with_budget_from_launch(
            &fixture.checkout,
            &policy,
            Duration::from_secs(2),
        )
        .expect("a listener still starting at the budget is reported, not hung on");
        let elapsed = started.elapsed();
        // A hang guard, not the budget under test: the child sleeps 120s, and
        // the wait must not be its build. It stretches with measured load so a
        // busy host's slow settle is not mistaken for waiting on the child.
        assert!(
            elapsed < effigy_test_support::load_scaled_guard(Duration::from_secs(20)),
            "the command's wait is the activation budget, not the child's build: {elapsed:?}"
        );
        assert_eq!(report.failures.len(), 1, "{report:?}");
        assert!(report.ready.is_empty(), "{report:?}");
        let detail = &report.failures[0].detail;
        assert!(
            detail.contains("had not published verified readiness")
                && detail.contains("observation budget expired"),
            "the listener was launched and its wait ran out: {detail}"
        );
        assert!(
            detail.contains("its generation was settled before this activation returned"),
            "the failure says the timed-out generation was settled: {detail}"
        );
        assert!(
            !detail.contains("before this listener was reached"),
            "a launched listener's wait is not the never-reached branch: {detail}"
        );
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .find(|route| route.domain == domain)
                .is_none(),
            "a listener that never opened its port has no route"
        );
        // The generation is settled, not merely abandoned: it cannot publish a
        // route after the activation reported that route withheld.
        let state = read_json(&listener_state(&policy));
        assert_eq!(state["status"], "stopped", "{state}");
        let stopped =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(stopped.complete(), "{stopped:?}");
    }

    /// A budget that is already spent when the activation reaches a listener
    /// never launches it: the report says so, and it names the settled
    /// generation instead of claiming a launched one timed out.
    #[test]
    fn host_process_listener_budget_spent_before_launch_never_starts_it() {
        let fixture = fixture();
        let domain = "spent-budget.host.test";
        let (_gateway_home, policy) = listener_policy_running(
            &fixture.checkout,
            domain,
            "spent-budget",
            "import time\ntime.sleep(120)",
            60,
        );
        let spent = Instant::now()
            .checked_sub(Duration::from_secs(1))
            .expect("a monotonic clock older than a second");
        let report = super::kernel_run::start_host_processes_for_container(
            &fixture.checkout,
            &policy,
            Some(spent),
        )
        .expect("a spent budget is reported, not an error");
        assert_eq!(report.failures.len(), 1, "{report:?}");
        assert!(report.ready.is_empty(), "{report:?}");
        let detail = &report.failures[0].detail;
        assert!(
            detail.contains("observation budget expired before this listener was reached")
                && detail.contains("that generation was settled"),
            "{detail}"
        );
        assert!(
            !detail.contains("settled before this activation returned"),
            "a listener that was never launched has no launched wait to settle: {detail}"
        );
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .find(|route| route.domain == domain)
                .is_none(),
            "a listener that was never launched has no route"
        );
        assert!(
            !listener_state(&policy).with_file_name("app.log").exists(),
            "the spent budget never launched the child"
        );
        let stopped =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(stopped.complete(), "{stopped:?}");
    }

    /// A withheld listener propagates through a multi-level chain: B depends on
    /// A, C depends on B, and a non-listener worker depends on C. Every route is
    /// withheld, nothing waits on a record a skipped process never wrote, and
    /// the start settles (effigy#455).
    #[test]
    fn host_process_withheld_dependency_chain_settles_every_route() {
        let fixture = fixture();
        let _gateway_home = listener_gateway_home(&fixture.checkout, "withheld-chain");
        let mut processes = Vec::new();
        for (name, domain, child) in [
            ("a", "chain-a.host.test", STATUS_500_LISTENER_CHILD),
            ("b", "chain-b.host.test", LISTENER_CHILD),
            ("c", "chain-c.host.test", LISTENER_CHILD),
        ] {
            let bind =
                fixture_listener_bind(&format!("{}|{domain}|{name}", fixture.checkout.display()));
            let mut process = listener_host_process_running(name, domain, &bind, child, 30);
            if name == "b" {
                process.depends_on = vec!["a".to_owned()];
            }
            if name == "c" {
                process.depends_on = vec!["b".to_owned()];
            }
            processes.push(process);
        }
        let mut worker = host_process(
            "worker",
            "printf started > worker-started.txt",
            HostProcessRestart::Never,
        );
        worker.depends_on = vec!["c".to_owned()];
        processes.push(worker);
        let mut policy = policy(&fixture.checkout, processes);
        policy.project_name = "withheld-chain".to_owned();

        let started = Instant::now();
        let report =
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect("a withheld chain settles instead of waiting on itself");
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the chain settles rather than hanging on a missing state record: {:?}",
            started.elapsed()
        );
        let withheld = report
            .failures
            .iter()
            .map(|failure| failure.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(withheld, vec!["a", "b", "c"], "{report:?}");
        assert!(
            report.failures[1]
                .detail
                .contains("its dependency was withheld by this activation"),
            "{:?}",
            report.failures[1]
        );
        let table = load_desired_routes(&route_home()).expect("route table");
        for domain in [
            "chain-a.host.test",
            "chain-b.host.test",
            "chain-c.host.test",
        ] {
            assert!(
                table.iter().find(|route| route.domain == domain).is_none(),
                "{domain} must stay withheld: {table:?}"
            );
        }
        assert!(
            !fixture.checkout.join("worker-started.txt").exists(),
            "a non-listener whose dependency was withheld does not start"
        );
        let stopped =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(stopped.complete(), "{stopped:?}");
    }

    /// The child exiting is the failure signal of phase (a): a child that dies
    /// before it ever binds fails the start at once, naming its exit code, and
    /// the declared readiness budget never comes into it.
    #[test]
    fn host_process_listener_child_exit_before_binding_names_the_exit_code() {
        let fixture = fixture();
        let domain = "died-before-binding.host.test";
        let (_gateway_home, policy) = listener_policy_running(
            &fixture.checkout,
            domain,
            "died-before-binding",
            "import sys\nsys.exit(3)",
            60,
        );
        let started = Instant::now();
        let report =
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect("a listener child that exits still reports its own withheld route");
        assert_eq!(report.failures.len(), 1, "{report:?}");
        assert!(
            report.failures[0].detail.contains("exited with code 3"),
            "{:?}",
            report.failures[0]
        );
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the child's exit, not the readiness budget, ends the wait: {:?}",
            started.elapsed()
        );
        let state = read_json(&listener_state(&policy));
        assert_eq!(state["status"], "failed", "{state}");
        assert!(
            state["diagnostic"]
                .as_str()
                .unwrap_or_default()
                .contains("exited with code 3"),
            "{state}"
        );
    }

    /// A child that leaves the port to a successor is reported as daemonised,
    /// not as a start that answered: Effigy supervises the group it started, so
    /// a listener that exits its leader fails the start with that reason
    /// (effigy#370).
    #[test]
    fn host_process_owned_a_daemonising_child_is_reported_as_such() {
        let fixture = fixture();
        let domain = "daemonised.host.test";
        let (_gateway_home, policy) = listener_policy_running(
            &fixture.checkout,
            domain,
            "daemonised",
            "import sys\nsys.exit(0)",
            60,
        );
        let started = Instant::now();
        let report =
            super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect("a child that exits its leader reports its own withheld route");
        assert_eq!(report.failures.len(), 1, "{report:?}");
        assert!(
            report.failures[0].detail.contains("daemonised"),
            "{:?}",
            report.failures[0]
        );
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the daemonising child is reported, not waited on: {:?}",
            started.elapsed()
        );
        let state = read_json(&listener_state(&policy));
        assert_eq!(state["status"], "failed", "{state}");
        assert!(
            state["diagnostic"]
                .as_str()
                .unwrap_or_default()
                .contains("daemonised"),
            "{state}"
        );
    }

    /// A value longer than the read window loses its `key=` marker to the
    /// window edge, so the line it sits on is dropped whole rather than printed
    /// with part of the secret (effigy#455). The canonical reader proves this
    /// against a real custody capture, not a plain file.
    #[test]
    fn listener_output_tail_never_prints_a_value_whose_marker_was_cut() {
        let fixture = fixture();
        let value = "s3cr3tvalue".repeat(2_000);
        let child = host_process(
            "app",
            &format!(
                r#"printf 'vite: internal server error\nDB_PASSWORD=%s\nclean line\n' '{value}'"#
            ),
            HostProcessRestart::Never,
        );
        let policy = policy(&fixture.checkout, vec![child]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("canonical producer starts");
        wait_until("canonical producer closes", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .first()
                .is_some_and(|state| state.state.as_str() == "closed")
        });
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("app.log");
        let tail = listener_output_tail(&log)
            .unwrap_or_else(|| panic!("the canonical tail is readable: {}", log.display()));
        assert!(
            tail.contains("clean line"),
            "the window's last complete lines still read: {tail}"
        );
        assert!(
            !tail.contains("s3cr3tvalue") && !tail.contains("DB_PASSWORD="),
            "a line whose `key=` marker is outside the window is dropped whole: {tail}"
        );
    }

    /// A child can print a credential-shaped `key=value` Effigy never
    /// classified, so the tail replaces its value even though capture had no
    /// secret to redact (effigy#548). A value capture did classify keeps its
    /// replacement: the tail surface names the key with one redacted value.
    #[test]
    fn listener_output_tail_redacts_a_secret_shaped_value_capture_did_not_classify() {
        let fixture = fixture();
        fs::write(
            fixture.checkout.join(".env.schema"),
            "# @sensitive\nDB_PASSWORD=\n",
        )
        .unwrap();
        let mut child = host_process(
            "app",
            r#"printf 'vite: internal server error\nDB_PASSWORD=%s\nEFFIGY_TOKEN=abcd1234\n' "$DB_PASSWORD""#,
            HostProcessRestart::Never,
        );
        child.env = vec![("DB_PASSWORD".into(), "hunter2".into())];
        let policy = policy(&fixture.checkout, vec![child]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("canonical producer starts");
        wait_until("canonical producer closes", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .first()
                .is_some_and(|state| state.state.as_str() == "closed")
        });
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("app.log");
        let tail = listener_output_tail(&log)
            .unwrap_or_else(|| panic!("the canonical tail is readable: {}", log.display()));
        assert!(
            tail.contains("vite: internal server error"),
            "the tail is the child's own output: {tail}"
        );
        assert!(
            tail.contains("DB_PASSWORD=<redacted>") && tail.contains("EFFIGY_TOKEN=<redacted>"),
            "the tail keeps the secret-shaped keys and redacts their values: {tail}"
        );
        assert!(
            !tail.contains("hunter2") && !tail.contains("abcd1234"),
            "the tail never prints a credential value, classified or not: {tail}"
        );
    }

    #[test]
    fn listener_tail_redacts_before_truncating_long_values() {
        for length in [315, 400, 4000] {
            let value = "secretcanary".repeat(length / 12 + 1);
            let value = &value[..length];
            let text = format!("vite error\nEFFIGY_TOKEN={value}\nclean line\n");
            let tail = listener_child_block(&effigy_ui::human::redact(&text)).unwrap();
            assert!(tail.contains("EFFIGY_TOKEN=<redacted>"), "{tail}");
            assert!(!tail.contains("secretcanary"), "{tail}");
        }
    }

    #[test]
    fn listener_child_tail_skips_blank_frames_without_joining_child_blocks() {
        let text = "old partial\n[effigy host-process] restarted\nvite: internal server error\n[effigy host-process] stopped\n\n";
        assert_eq!(
            listener_child_block(text).as_deref(),
            Some("vite: internal server error\n")
        );
        assert_eq!(
            listener_child_block("super\n[effigy host-process] message\nsecret\n").as_deref(),
            Some("secret\n")
        );
    }

    /// A wait on a closed port names the child's own output, bounded and
    /// redacted, instead of repeating a silent count (effigy#455).
    #[test]
    fn listener_start_progress_names_the_children_bounded_output_tail() {
        let fixture = fixture();
        fs::write(
            fixture.checkout.join(".env.schema"),
            "# @sensitive\nDB_PASSWORD=\n",
        )
        .unwrap();
        let mut child = host_process("app",
            "i=0; while [ $i -lt 400 ]; do printf 'compiling '; i=$((i+1)); done; printf '\nvite: internal server error\nDB_PASSWORD=%s\n' \"$DB_PASSWORD\"",
            HostProcessRestart::Never);
        child.env = vec![("DB_PASSWORD".into(), "hunter2".into())];
        let policy = policy(&fixture.checkout, vec![child]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("canonical producer starts");
        wait_until("canonical producer closes", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .first()
                .is_some_and(|state| state.state.as_str() == "closed")
        });
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("app.log");

        let progress = listener_start_progress("app", Duration::from_secs(90), &log, None);
        assert!(progress.contains("still starting after 90s"), "{progress}");
        let tail = progress
            .split("last child output: ")
            .nth(1)
            .unwrap_or_else(|| panic!("the progress line names the tail: {progress}"));
        assert!(
            tail.contains("vite: internal server error"),
            "the tail is the child's own last output: {tail}"
        );
        // Capture replaced the classified value with `[REDACTED]` in the log;
        // the tail surface names the key with the human redactor's one marker.
        assert!(
            tail.contains("DB_PASSWORD=<redacted>")
                && !tail.contains("hunter2")
                && !tail.contains("supervisor-only line"),
            "the tail is redacted and names only the child's output: {tail}"
        );
        assert!(
            tail.len() <= 400,
            "the tail stays bounded however much the child prints: {} bytes",
            tail.len()
        );
    }

    /// A stop requested while a child is still in phase (a) ends the wait and
    /// settles the run: the phase has no deadline, the stop does. The `up`
    /// console carries a progress line for the wait, and the stop that ends it
    /// is the one `down` and `container restart` run (effigy#370).
    #[test]
    fn host_process_owned_stop_during_a_starting_child_settles() {
        let progress = listener_start_progress(
            "api",
            Duration::from_secs(30),
            Path::new("/nonexistent/api.log"),
            None,
        );
        assert!(
            progress.contains("still starting after 30s") && progress.contains("down` stops it"),
            "the waiting console names the wait and what ends it: {progress}"
        );
        let fixture = fixture();
        let domain = "stopped-while-starting.host.test";
        let (_gateway_home, policy) = listener_policy_running(
            &fixture.checkout,
            domain,
            "stopped-while-starting",
            "import time\ntime.sleep(120)",
            60,
        );
        let state_path = listener_state(&policy);
        let checkout = fixture.checkout.clone();
        let up_policy = policy.clone();
        let up = std::thread::spawn(move || {
            super::kernel_run::start_host_processes_for_container(&checkout, &up_policy, None)
        });
        wait_until("the listener to publish its starting generation", || {
            lifecycle_fixture::at_path(&state_path)
                .is_some_and(|state| state["status"] == "starting")
        });
        let started = Instant::now();
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(
            started.elapsed() < Duration::from_secs(15),
            "a hung child does not delay the stop: {:?}",
            started.elapsed()
        );
        assert!(report.complete(), "{report:?}");
        let stopped = up
            .join()
            .expect("the up waiting on a starting child returns");
        let error = stopped
            .expect_err("an up whose listener was stopped before readiness does not report a start")
            .to_string();
        assert!(
            !error.contains("timed out") && !error.contains("holds its gate"),
            "the waiting up reports the stop, not a deadline: {error}"
        );
        assert_eq!(read_json(&state_path)["status"], "stopped");
    }

    /// Owner loss ends an unbounded never-bind wait from the kernel gate,
    /// even while the killed supervisor remains visible as a process/zombie.
    #[test]
    fn host_process_owner_crash_before_binding_ends_the_activation() {
        let fixture = fixture();
        let domain = "owner-crash-before-bind.host.test";
        let (_gateway_home, policy) = listener_policy_running(
            &fixture.checkout,
            domain,
            "owner-crash-before-bind",
            "import time\ntime.sleep(120)",
            60,
        );
        struct Stop<'a>(&'a Path, &'a EffectiveContainerPolicy);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                let _ = kernel_run::stop_host_processes_for_container(self.0, self.1);
            }
        }
        let _cleanup = Stop(&fixture.checkout, &policy);
        let state_path = listener_state(&policy);
        let checkout = fixture.checkout.clone();
        let up_policy = policy.clone();
        let (done, result) = std::sync::mpsc::channel();
        let up = std::thread::spawn(move || {
            let _ = done.send(kernel_run::start_host_processes_for_container(
                &checkout, &up_policy, None,
            ));
        });
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("app.log");
        wait_until(
            "the never-binding child to start at a committed log boundary",
            || {
                lifecycle_fixture::at_path(&state_path).is_some_and(|state| {
                    state["status"] == "starting" && !state["custody_nonce"].is_null()
                }) && fs::read_to_string(&log)
                    .is_ok_and(|text| text.contains("started managed listener"))
                    && effigy_kernel::custody::MergedLog::identity(&log).is_ok_and(|proof| {
                        fs::metadata(&log).is_ok_and(|file| file.len() == proof.length)
                    })
            },
        );
        let leader = kernel_run::host_process_status(&fixture.checkout, &policy)[0]
            .pid
            .expect("recorded child group");
        kill_recorded_run(&state_path, leader);
        let ended = result.recv_timeout(Duration::from_secs(10));
        // Settle only this fixture's run before any assertion can unwind it.
        let stopped = kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        up.join()
            .expect("activation thread exits after owner loss or fixture stop");
        assert!(stopped.complete(), "{stopped:?}");
        let failure = ended
            .expect("owner gate loss must end the never-bind activation without a deadline")
            .expect_err("a crashed owner cannot publish readiness")
            .to_string();
        assert!(failure.contains("owner gate"), "{failure}");
        assert!(
            load_desired_routes(&route_home())
                .unwrap()
                .iter()
                .find(|route| route.domain == domain)
                .is_none(),
            "a generation whose owner died before binding never publishes its route"
        );
    }

    /// A restart replaces named generations in place, so a listener keeps the
    /// address it published and every dependent's resolved `internal_url`
    /// still reaches it (effigy#367, effigy#370).
    #[test]
    fn host_process_owned_restart_keeps_a_listeners_published_address() {
        let fixture = fixture();
        let domain = "reclaim-restart.host.test";
        let (_gateway_home, mut policy) =
            listener_policy(&fixture.checkout, domain, "reclaim-restart");
        let mut consumer = host_process(
            "consumer",
            "printf '%s' \"$API_URL\" > consumer-url.txt",
            HostProcessRestart::Never,
        );
        consumer.depends_on = vec!["app".to_owned()];
        consumer.env = vec![(
            "API_URL".to_owned(),
            "${host_process.app.internal_url}".to_owned(),
        )];
        policy.host_processes.push(consumer);
        let state_path = listener_state(&policy);
        let url_path = fixture.checkout.join("consumer-url.txt");

        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the listener and its dependent start");
        let address = read_json(&state_path)["address"]
            .as_str()
            .expect("published address")
            .to_owned();
        wait_until("the dependent to record its resolved endpoint", || {
            fs::read_to_string(&url_path).is_ok_and(|text| text == format!("http://{address}"))
        });

        fs::remove_file(&url_path).expect("clear the dependent's record");
        // A restart frees the published port between the old generation's
        // death and the new child's bind. The fixture reservation keeps every
        // concurrent test process off that port, but the successor can still
        // arrive while the kernel releases the predecessor's socket, so a
        // transient collision retries instead of failing the suite
        // (effigy#1108). Any other restart failure still fails at once.
        let mut report = None;
        for attempt in 1..=3 {
            match super::kernel_run::restart_host_processes_for_container(
                &fixture.checkout,
                &policy,
                &["app".to_owned()],
                || Ok(Vec::new()),
            ) {
                Ok(restarted) => {
                    report = Some(restarted);
                    break;
                }
                Err(error)
                    if attempt < 3 && error.to_string().contains("Address already in use") =>
                {
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(error) => panic!("the named listener restarts: {error}"),
            }
        }
        let report = report.expect("the named listener restarts");
        let restarted = report
            .processes
            .iter()
            .find(|process| process.name == "app")
            .expect("app is in the restart report");
        assert_eq!(
            restarted
                .listener
                .as_ref()
                .map(|listener| listener.address.as_str()),
            Some(address.as_str()),
            "a restart reuses the address the listener published: {report:?}"
        );
        assert_eq!(
            read_json(&state_path)["address"],
            address.as_str(),
            "the state record keeps the published address"
        );
        wait_until(
            "the restarted dependent to record the same endpoint",
            || fs::read_to_string(&url_path).is_ok_and(|text| text == format!("http://{address}")),
        );

        let stop = super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(stop.complete(), "{stop:?}");
    }

    /// A restart of an environment that declares only host processes works:
    /// the replace step holds the environment for its change, and an
    /// environment with no container rows is not a refusal (effigy#370).
    #[test]
    fn host_process_owned_restart_works_for_a_host_process_only_environment() {
        let fixture = fixture();
        let policy = policy(
            &fixture.checkout,
            vec![host_process(
                "app",
                "exec /bin/sleep 120",
                HostProcessRestart::Never,
            )],
        );
        let started = Instant::now();
        let report = super::super::environment::holding_environment(&policy, || {
            super::kernel_run::start_host_processes_for_container(
                &fixture.checkout,
                &policy,
                None,
            )?;
            super::kernel_run::restart_host_processes_for_container(
                &fixture.checkout,
                &policy,
                &["app".to_owned()],
                || Ok(Vec::new()),
            )
            .map(|report| report.processes)
        })
        .expect("a host-process-only environment restarts");
        assert_eq!(
            report
                .iter()
                .map(|process| process.name.as_str())
                .collect::<Vec<_>>(),
            vec!["app"]
        );
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the restart does not wait out a gate: {:?}",
            started.elapsed()
        );
        assert_eq!(
            super::kernel_run::host_process_status(&fixture.checkout, &policy)[0]
                .state
                .as_str(),
            "running"
        );
        let stop = super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(stop.complete(), "{stop:?}");
    }

    /// A listener route's owner is its checkout path, environment and process
    /// name, so a supervisor restart publishes under the same owner.
    #[test]
    fn managed_listener_owner_is_stable_across_supervisor_restarts() {
        let fixture = fixture();
        let (_gateway_home, policy) =
            listener_policy(&fixture.checkout, "owner.host.test", "owner");
        let process = policy
            .host_processes
            .iter()
            .find(|process| process.listener.is_some())
            .expect("listener declaration");
        let project = fixture.checkout.display().to_string();
        let first = super::managed_host_process_owner(&project, &policy, process);
        let second = super::managed_host_process_owner(&project, &policy, process);
        assert_eq!(first, second);
        assert_eq!(first, format!("{project}|{}|{}", policy.name, process.name));
    }

    /// `down` withdraws a listener route whose supervisor died without
    /// withdrawing it, and reports the withdrawal.
    #[test]
    fn host_process_listener_down_withdraws_a_dead_supervisors_route() {
        let fixture = fixture();
        let domain = "reclaim-down.host.test";
        let (_gateway_home, policy) = listener_policy(&fixture.checkout, domain, "down");
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the managed listener starts and publishes its route");
        assert!(published_owner(domain).address.starts_with("127.0.0.1:"));
        let leader = super::kernel_run::host_process_status(&fixture.checkout, &policy)
            .first()
            .and_then(|status| status.pid)
            .expect("custody receipt names the child group");
        kill_recorded_run(&listener_state(&policy), leader);

        // Nothing withdrew the route: it outlived the supervisor that published
        // it, which is exactly the residue `down` has to clear.
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .find(|route| route.domain == domain)
                .is_some(),
            "a killed supervisor leaves its route behind"
        );
        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .find(|route| route.domain == domain)
                .is_none(),
            "down withdraws the dead supervisor's route: {report:?}"
        );
        assert!(
            report
                .routes
                .iter()
                .any(|line| line.contains(domain) && line.contains("withdrawn")),
            "down reports the withdrawal: {report:?}"
        );
    }

    /// `down` withdraws a live listener's route as well: the environment's own
    /// stop owns every route its declarations published, whichever side of the
    /// stop closes the supervisor.
    #[test]
    fn host_process_listener_down_withdraws_a_live_supervisors_route() {
        let fixture = fixture();
        let domain = "reclaim-live-down.host.test";
        let (_gateway_home, policy) = listener_policy(&fixture.checkout, domain, "live-down");
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the managed listener starts and publishes its route");
        let owner = published_owner(domain);
        assert_eq!(
            owner.generation,
            published_owner(domain).generation,
            "the route records its publisher generation"
        );

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .find(|route| route.domain == domain)
                .is_none(),
            "down withdraws a live listener's route: {report:?}"
        );
    }

    /// A dead listener run's route is replaced by the next start of the same
    /// checkout, without a `down` and without manual cleanup.
    #[test]
    fn host_process_listener_successor_replaces_a_dead_runs_route() {
        let fixture = fixture();
        let domain = "reclaim-successor.host.test";
        let (_gateway_home, policy) = listener_policy(&fixture.checkout, domain, "successor");
        struct Stop<'a>(&'a Path, &'a EffectiveContainerPolicy);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                let _ = super::kernel_run::stop_host_processes_for_container(self.0, self.1);
            }
        }
        // Resume guards inside the pause loop unwind before this owner guard,
        // so a failed boundary observation cannot strand a paused/live fixture.
        let _cleanup = Stop(&fixture.checkout, &policy);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the managed listener starts and publishes its route");
        let first = published_owner(domain);
        let first_generation = first.generation.clone();
        let leader = super::kernel_run::host_process_status(&fixture.checkout, &policy)
            .first()
            .and_then(|status| status.pid)
            .expect("custody receipt names the child group");
        // This fixture isolates route succession, so it kills the owner at a
        // committed boundary. Recovering an interrupted append has its own test.
        let state_path = listener_state(&policy);
        let supervisor = read_json(&state_path)["supervisor_pid"].as_u64().unwrap() as i32;
        let log = host_process_dir_for_policy(&fixture.checkout, &policy).join("app.log");
        struct Resume(Option<Pid>);
        impl Drop for Resume {
            fn drop(&mut self) {
                if let Some(pid) = self.0 {
                    let _ = kill(pid, Signal::SIGCONT);
                }
            }
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let pid = Pid::from_raw(supervisor);
            kill(pid, Signal::SIGSTOP).unwrap();
            let mut resume = Resume(Some(pid));
            wait_until("the recorded owner to pause", || {
                std::process::Command::new("ps")
                    .args(["-o", "state=", "-p", &supervisor.to_string()])
                    .output()
                    .is_ok_and(|out| out.status.success() && out.stdout.contains(&b'T'))
            });
            let committed = effigy_kernel::custody::MergedLog::identity(&log);
            if committed
                .is_ok_and(|proof| fs::metadata(&log).is_ok_and(|file| file.len() == proof.length))
            {
                kill_recorded_run(&state_path, leader);
                resume.0 = None;
                break;
            }
            drop(resume);
            assert!(
                Instant::now() < deadline,
                "owner did not reach a committed append boundary"
            );
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .find(|route| route.domain == domain)
                .is_some(),
            "the route survives the run that published it"
        );

        // No `down`: the same checkout path replaces its own route on the next
        // start after a committed-boundary crash.
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("a successor run replaces the route its predecessor left");
        let successor = published_owner(domain);
        assert_ne!(
            successor.generation, first_generation,
            "the route records the successor generation"
        );
        assert_eq!(
            read_json(&listener_state(&policy))["generation"],
            serde_json::Value::String(successor.generation.clone())
        );

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
        assert!(load_desired_routes(&route_home())
            .expect("route table")
            .iter()
            .find(|route| route.domain == domain)
            .is_none());
    }

    /// A live sibling environment of the same checkout takes the domain over:
    /// the checkout path is the whole owner, so the last writer wins between a
    /// container environment and its listener.
    #[test]
    fn host_process_listener_replaces_its_own_checkouts_live_listener() {
        let fixture = fixture();
        let domain = "reclaim-live.host.test";
        let (_gateway_home, policy) = listener_policy(&fixture.checkout, domain, "live");
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the managed listener starts and publishes its route");
        let live = published_owner(domain);
        let route = load_desired_routes(&route_home())
            .expect("route table")
            .iter()
            .find(|route| route.domain == domain)
            .cloned()
            .expect("published route");
        assert_eq!(
            route.project,
            fixture.checkout.display().to_string(),
            "the route's owner is the checkout path"
        );
        upsert_desired_routes(
            &route_home(),
            &[DesiredRoute {
                target: Some("127.0.0.1:9".to_owned()),
                ..DesiredRoute::new(domain, &fixture.checkout.display().to_string(), "container")
            }],
        )
        .expect("the same checkout path replaces its own listener route");
        let replaced = load_desired_routes(&route_home())
            .expect("route table")
            .iter()
            .find(|route| route.domain == domain)
            .cloned()
            .expect("route stays");
        assert!(replaced.managed_listener.is_none());
        assert_ne!(replaced.target.as_deref(), Some(live.address.as_str()));

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .find(|route| route.domain == domain)
                .is_some(),
            "the container environment's route is not the host-process stop's to remove"
        );
        // `down` from the container side removes it by path.
        assert_eq!(
            deregister_routes_sync(
                &active_paths(None).unwrap(),
                &route_home(),
                &fixture.checkout.to_string_lossy(),
                &[domain.to_owned()],
            )
            .unwrap()
            .len(),
            1
        );
        assert!(load_desired_routes(&route_home())
            .expect("route table")
            .iter()
            .find(|route| route.domain == domain)
            .is_none());
    }

    /// A child receives its `env` references resolved against the environment's
    /// published facts, and a typo'd reference refuses to start the process
    /// naming the key (effigy#321).
    #[test]
    fn host_process_env_references_reach_the_child_and_a_typo_refuses() {
        let fixture = fixture();
        fs::write(
            fixture.checkout.join("compose.yml"),
            "services:\n  postgres:\n    image: postgres\n    ports:\n      - \"127.0.0.1:8141:5432\"\n",
        )
        .expect("compose file");
        let out = fixture.checkout.join("resolved-env.txt");
        let mut resolved = host_process(
            "app",
            "printf '%s|%s\\n' \"$DATABASE_URL\" \"$COOKIE_DOMAIN\" > \"$HOST_PROCESS_ENV_OUT\"",
            HostProcessRestart::Never,
        );
        resolved.env = vec![
            (
                "DATABASE_URL".to_owned(),
                "postgres://app@${service.postgres.host}:${service.postgres.port}/app".to_owned(),
            ),
            ("COOKIE_DOMAIN".to_owned(), ".${apex}".to_owned()),
            ("HOST_PROCESS_ENV_OUT".to_owned(), out.display().to_string()),
        ];
        let mut configured = policy(&fixture.checkout, vec![resolved]);
        configured.dns_routes = vec![effigy_containers::EffectiveDnsRoute {
            domain: "api.acme.test".to_owned(),
            declared_domain: "api.acme.test".to_owned(),
            tls: true,
            port: Some(3000),
            service: Some("app".to_owned()),
            target_host: None,
        }];
        configured.dns_base_domain = Some("acme.test".to_owned());
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &configured, None)
            .expect("the host process starts with its resolved environment");
        wait_until("the child to write its resolved environment", || {
            out.exists()
        });
        let written = fs::read_to_string(&out).expect("resolved environment file");
        assert_eq!(
            written.trim(),
            "postgres://app@127.0.0.1:8141/app|.acme.test"
        );

        let mut typo = host_process("typo", "/bin/true", HostProcessRestart::Never);
        typo.env = vec![(
            "DATABASE_URL".to_owned(),
            "${service.postgres.prot}".to_owned(),
        )];
        let typo_policy = policy(&fixture.checkout, vec![typo]);
        let error = super::kernel_run::start_host_processes_for_container(
            &fixture.checkout,
            &typo_policy,
            None,
        )
        .expect_err("a typo'd reference refuses to start");
        let message = error.to_string();
        assert!(message.contains("DATABASE_URL"), "{message}");
        assert!(message.contains("service.postgres.prot"), "{message}");
    }

    /// A detached host process's child sees a temp directory its supervisor
    /// owns, not the one of the command that started it (effigy#1276). That
    /// directory outlives the start, serves a restart's new generation, and
    /// goes when the process stops.
    #[test]
    fn detached_host_process_owns_a_temp_dir_until_it_stops() {
        let fixture = fixture();
        let out = fixture.checkout.join("temp-dir.txt");
        let mut app = host_process(
            "app",
            "printf '%s\\n' \"$TMPDIR\" > \"$HOST_PROCESS_ENV_OUT\"; exec /bin/sleep 60",
            HostProcessRestart::Never,
        );
        app.env = vec![("HOST_PROCESS_ENV_OUT".to_owned(), out.display().to_string())];
        let policy = policy(&fixture.checkout, vec![app]);
        let owned_root = super::temp::root(
            &super::configuration::host_process_dir_for_policy(&fixture.checkout, &policy),
            "app",
        );
        let recorded = || {
            fs::read_to_string(&out)
                .ok()
                .filter(|text| text.ends_with('\n'))
                .map(|text| PathBuf::from(text.trim()))
        };

        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the host process starts");
        // The start returns here, as `dev:hybrid` does once its listeners are
        // ready. The directory stays for the process it started.
        wait_until("the child to record its temp directory", || {
            recorded().is_some()
        });
        let first = recorded().expect("the first generation's temp directory");
        assert!(
            first.starts_with(&owned_root),
            "{first:?} under {owned_root:?}"
        );
        assert_ne!(
            first,
            std::env::temp_dir(),
            "the spawner's directory is not inherited"
        );
        assert!(first.is_dir(), "the temp directory outlives the start");
        fs::write(first.join("probe"), b"ok").expect("the temp directory is writable");

        // A restart is a new generation with its own directory, and the
        // replaced generation's directory goes with its supervisor.
        fs::remove_file(&out).expect("clear the first record");
        super::kernel_run::restart_host_processes_for_container(
            &fixture.checkout,
            &policy,
            &["app".to_owned()],
            || Ok(Vec::new()),
        )
        .expect("the host process restarts");
        wait_until("the restarted child to record its temp directory", || {
            recorded().is_some()
        });
        let second = recorded().expect("the restarted temp directory");
        assert!(
            second.is_dir(),
            "the restarted generation has a temp directory"
        );
        fs::write(second.join("probe"), b"ok").expect("the restarted directory is writable");
        wait_until("the replaced generation's temp directory to go", || {
            !first.exists()
        });

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
        wait_until("the stopped process's temp directory to go", || {
            !second.exists()
        });
    }

    fn runtime_spec(env: &[(&str, &str)]) -> HostProcessRuntimeSpec {
        HostProcessRuntimeSpec {
            run_id: None,
            ansi_front: false,
            schema: HOST_PROCESS_SPEC_SCHEMA.to_owned(),
            project_path: "/checkout".to_owned(),
            original_paths: Vec::new(),
            runtime_generation: "runtime".to_owned(),
            cwd: PathBuf::from("/checkout"),
            env: env
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            listener: None,
            owner: "owner".to_owned(),
            dependencies: Vec::new(),
            listener_state_file: PathBuf::from("/checkout/app.listener.json"),
            gateway_root: None,
            environment: "web".to_owned(),
            profile: "effigy".to_owned(),
            process_name: "api".to_owned(),
            container_name: "web".to_owned(),
            run: "/bin/true".to_owned(),
            log_file: PathBuf::from("/checkout/app.log"),
            restart: HostProcessRestart::Never,
            restart_delay_ms: 10,
            shutdown_signal: HostProcessSignal::Sigterm,
            shutdown_grace_secs: 1,
            checkout: None,
            state_home: PathBuf::from("/home"),
            temp_dir: PathBuf::new(),
            secret_names: Vec::new(),
            secrets: Vec::new(),
            output: None,
        }
    }

    fn plain_env(
        environment: BTreeMap<OsString, effigy_kernel::custody::EnvValue>,
        key: &str,
    ) -> Option<String> {
        match environment.get(&OsString::from(key))? {
            effigy_kernel::custody::EnvValue::Plain(value) => {
                Some(value.to_string_lossy().into_owned())
            }
            _ => None,
        }
    }

    /// A generation that never answers names the reserved address, the path it
    /// was asked for and the status it was asked to return.
    #[test]
    fn host_process_listener_timeout_names_the_reserved_address() {
        let config = EffectiveManagedHostListener {
            bind: "127.0.0.1:9400".to_owned(),
            readiness_path: "/health".to_owned(),
            readiness_status: 200,
            readiness_timeout_secs: 1,
            declared_route_domain: "timeout.host.test".to_owned(),
            route_domain: "timeout.host.test".to_owned(),
            route_tls: false,
        };
        let message = listener_readiness_timeout(
            "127.0.0.1:9400"
                .parse::<SocketAddr>()
                .expect("reserved address"),
            &config,
            Duration::from_secs(1),
            HttpReadinessOutcome::ConnectFailed,
            Path::new("/nonexistent/timeout.log"),
        )
        .to_string();
        assert!(message.contains("127.0.0.1:9400"), "{message}");
        assert!(message.contains("/health"), "{message}");
        assert!(message.contains("200"), "{message}");
        assert!(message.contains("connect_failed"), "{message}");
    }

    /// The published route is withdrawn only after three consecutive probe
    /// misses, and the next answer republishes it.
    #[test]
    fn listener_liveness_withdraws_after_three_misses_and_republishes() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("fixture listener");
        let address = listener.local_addr().expect("fixture address");
        let mut liveness = ListenerLiveness::new(address);
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), None, "an answering port changes nothing");
        drop(listener);
        for miss in 1..LISTENER_PROBE_MISSES {
            liveness.next_probe = Instant::now();
            assert_eq!(liveness.poll(), None, "miss {miss} only counts");
        }
        liveness.next_probe = Instant::now();
        assert_eq!(
            liveness.poll(),
            Some(false),
            "the third consecutive miss withdraws the route"
        );
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), None, "a withdrawn route stays withdrawn");
        // The port answers again: the route is republished exactly once.
        let listener = std::net::TcpListener::bind(address).expect("rebound fixture listener");
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), Some(true), "a later answer republishes");
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), None, "an answer with no change is quiet");
        drop(listener);
    }

    /// A failed republication is not a published route: while the port keeps
    /// answering the liveness probe retries the publication instead of waiting
    /// for a silence that may never come.
    #[test]
    fn listener_liveness_retries_a_failed_publication_while_the_port_answers() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("fixture listener");
        let address = listener.local_addr().expect("fixture address");
        let mut liveness = ListenerLiveness::new(address);
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), None, "an answering port changes nothing");

        // The supervisor's publication failed: the route is not published.
        liveness.publication_failed();
        liveness.next_probe = Instant::now();
        assert_eq!(
            liveness.poll(),
            Some(true),
            "the next answer retries a publication that failed"
        );
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), None, "a published route is quiet");

        // A second failure retries again, not once.
        liveness.publication_failed();
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), Some(true));
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), None);

        // A silent port is still withdrawn after three misses, and a failed
        // publication on a withdrawn route asks for no republish.
        drop(listener);
        for miss in 1..LISTENER_PROBE_MISSES {
            liveness.next_probe = Instant::now();
            assert_eq!(liveness.poll(), None, "miss {miss} only counts");
        }
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), Some(false));
        liveness.publication_failed();
        liveness.next_probe = Instant::now();
        assert_eq!(liveness.poll(), None, "a silent port is retried by nothing");
    }

    /// A dependent is replaced only when its dependency's supervisor replaced
    /// its child generation; a probe miss on the dependency is not a change.
    #[test]
    fn dependency_transition_only_follows_a_changed_generation() {
        let dir = tempfile::tempdir().expect("fixture dir");
        let state_file = dir.path().join("app.listener.json");
        let spec = HostProcessRuntimeSpec {
            dependencies: vec![HostProcessDependency {
                source: None,
                name: "app".to_owned(),
                owner: "fixture|web|app".to_owned(),
                state_file: state_file.clone(),
            }],
            ..runtime_spec(&[])
        };
        let write = |generation: &str, status: &str| {
            write_private_json(
                &state_file,
                &serde_json::json!({
                    "schema": HOST_LISTENER_STATE_SCHEMA,
                    "owner": "fixture|web|app",
                    "runtime_generation": "runtime",
                    "generation": generation,
                    "status": status,
                    "address": null,
                    "internal_url": null,
                    "public_url": null,
                    "route_domain": null,
                    "supervisor_pid": std::process::id(),
                    "child_pid": null,
                    "child_boot_identity": null,
                    "child_start_identity": null,
                    "route_owner": null,
                }),
            )
            .expect("dependency state");
        };
        write("child-1", "ready");
        let expected = dependency_generations(&spec).expect("dependency generations");
        assert!(!dependency_transition(&spec, &expected).expect("no transition"));
        // The dependency's liveness probe misses and its route is withdrawn:
        // the child generation is unchanged, so the dependent keeps running.
        write("child-1", "unavailable");
        assert!(
            !dependency_transition(&spec, &expected).expect("no transition"),
            "a probe miss is not a generation change"
        );
        // An unreadable record is never a change either.
        fs::write(&state_file, b"{not json").expect("corrupt dependency state");
        assert!(!dependency_transition(&spec, &expected).expect("no transition"));
        // A replaced child generation is.
        write("child-2", "ready");
        assert!(dependency_transition(&spec, &expected).expect("transition"));
    }

    #[test]
    fn host_environment_replacements_retain_schema_and_typed_secrets() {
        use effigy_kernel::custody::EnvValue;
        let fixture = fixture();
        let schema_path = fixture.checkout.join(".env.schema");
        fs::write(&schema_path, "# @sensitive\nTOKEN=\n").unwrap();
        let mut spec = runtime_spec(&[("TOKEN", "Q"), ("MODE", "wrapper-value")]);
        spec.project_path = fixture.checkout.to_string_lossy().into_owned();
        spec.cwd = fixture.checkout.clone();
        let mut environment = HostEnvironment::resolve(&spec).unwrap();
        environment.values.insert(
            "TYPED".into(),
            EnvValue::Secret(effigy_kernel::custody::SecretValue::new(b"Z".to_vec()).unwrap()),
        );
        // Schema edits after the boundary cannot declassify a replacement.
        fs::write(&schema_path, "TOKEN=\n").unwrap();
        for port in ["4321", "5432"] {
            let generated = [
                ("PORT".into(), port.into()),
                ("ALIAS".into(), "prefix-Q-suffix".into()),
            ];
            let generation = environment.generation(&spec, &generated, None).unwrap();
            for key in ["TOKEN", "ALIAS", "TYPED"] {
                assert!(matches!(
                    generation[std::ffi::OsStr::new(key)],
                    EnvValue::Secret(_)
                ));
            }
            assert_eq!(
                plain_env(generation.clone(), "MODE").as_deref(),
                Some("wrapper-value")
            );
            assert_eq!(plain_env(generation, "PORT").as_deref(), Some(port));
        }
    }

    /// Declared secrets are typed secrets in every generation, a declared `env`
    /// entry wins over one, and the spec a client sends holds only their names.
    #[test]
    fn declared_secrets_are_typed_and_stay_out_of_the_spec() {
        use effigy_env::secret::SecretString;
        use effigy_kernel::custody::EnvValue;
        let fixture = fixture();
        let mut spec = runtime_spec(&[("MODE", "manifest-value")]);
        spec.project_path = fixture.checkout.to_string_lossy().into_owned();
        spec.cwd = fixture.checkout.clone();
        spec.secrets = [
            ("DATABASE_URL", "declared-secret-value"),
            ("EMPTY", ""),
            ("MODE", "vault-mode-value"),
        ]
        .map(|(name, value)| (name.to_owned(), SecretString::new(value.to_owned())))
        .into();
        spec.secret_names = spec.secrets.iter().map(|(name, _)| name.clone()).collect();

        let environment = HostEnvironment::resolve(&spec).unwrap();
        for _ in 0..2 {
            let generation = environment.generation(&spec, &[], None).unwrap();
            let EnvValue::Secret(value) = &generation[std::ffi::OsStr::new("DATABASE_URL")] else {
                panic!("a declared secret must stay a typed secret");
            };
            assert!(value.occurs_in(b"declared-secret-value"));
            assert_eq!(plain_env(generation.clone(), "EMPTY").as_deref(), Some(""));
            assert_eq!(
                plain_env(generation, "MODE").as_deref(),
                Some("manifest-value")
            );
        }
        let sent = serde_json::to_string(&spec).unwrap();
        assert!(sent.contains("DATABASE_URL"));
        for value in ["declared-secret-value", "vault-mode-value"] {
            assert!(!sent.contains(value), "{sent}");
        }

        spec.secrets = vec![("BROKEN".to_owned(), SecretString::new("nul\0value".into()))];
        let error = HostEnvironment::resolve(&spec).err().unwrap().to_string();
        assert!(
            error.contains("BROKEN") && !error.contains("value\0"),
            "{error}"
        );
    }

    /// The reserved listener port reaches the child as `HOST`/`PORT` even when
    /// the supervisor's own environment exports a value for them; only a value
    /// the manifest declares outranks the reserved address (effigy#321).
    #[test]
    fn reserved_listener_host_and_port_outrank_an_ambient_value() {
        let bind = "127.0.0.1:8311";
        let listener = |bind: &'static str| Some(bind);
        let values = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(key, value)| (OsString::from(key), EnvValue::Plain(value.into())))
                .collect::<BTreeMap<_, _>>()
        };
        let ambient = values(&[("HOST", "0.0.0.0"), ("PORT", "9999")]);
        let spec = runtime_spec(&[]);
        let environment = child_environment(ambient.clone(), &spec, &[], listener(bind));
        for (key, value) in [
            ("HOST", "127.0.0.1"),
            ("PORT", "8311"),
            (HOST_LISTENER_BIND_ENV, bind),
        ] {
            assert_eq!(
                plain_env(environment.clone(), key).as_deref(),
                Some(value),
                "{key}"
            );
        }
        assert_eq!(
            plain_env(
                environment.clone(),
                concat!("EFFIGY_MANAGED_HOST_LISTENER_", "REPORT_FILE")
            ),
            None
        );
        assert_eq!(
            plain_env(
                environment.clone(),
                concat!("EFFIGY_MANAGED_HOST_LISTENER_", "GENERATION")
            ),
            None
        );

        // A declared value is the process's own decision and wins.
        let declared = runtime_spec(&[("HOST", "0.0.0.0"), ("PORT", "3000")]);
        let environment = child_environment(
            values(&[("HOST", "0.0.0.0"), ("PORT", "3000")]),
            &declared,
            &[],
            listener(bind),
        );
        assert_eq!(
            plain_env(environment.clone(), "HOST").as_deref(),
            Some("0.0.0.0")
        );
        assert_eq!(plain_env(environment, "PORT").as_deref(), Some("3000"));

        // A process without a listener keeps the ambient environment untouched.
        let environment = child_environment(ambient, &spec, &[], None);
        assert_eq!(
            plain_env(environment.clone(), "HOST").as_deref(),
            Some("0.0.0.0")
        );
        assert_eq!(plain_env(environment, "PORT").as_deref(), Some("9999"));
    }

    /// A leftover v0.14.1 PID record, and the spec beside it, are never read:
    /// no Effigy surface opens them, so a record from a supervisor that died
    /// with the reboot cannot block `up` (effigy#341).
    #[test]
    fn host_process_environment_carries_no_internal_marker() {
        let _markers = crate::contract_test_support::EnvGuard::set_many(&[
            ("EFFIGY_INTERNAL_SUPPRESS_HEADER", Some("1".to_owned())),
            ("EFFIGY_INTERNAL_ENVIRONMENT_HOLDER", Some("run".to_owned())),
            ("EFFIGY_MANAGED_RUN_TOKEN", Some("token".to_owned())),
            ("EFFIGY_SECRETS_REQUIRED", Some("1".to_owned())),
            ("EFFIGY_INTERNAL_CONTAINER_HANDOFF", Some("1".to_owned())),
        ]);
        let environment = child_environment(
            crate::runner::secret_session::workload_ambient_environment()
                .map(|(key, value)| (key, effigy_kernel::custody::EnvValue::Plain(value)))
                .collect(),
            &runtime_spec(&[]),
            &[],
            None,
        );
        let keys = environment
            .keys()
            .map(|key| key.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        for key in [
            "EFFIGY_INTERNAL_SUPPRESS_HEADER",
            "EFFIGY_INTERNAL_ENVIRONMENT_HOLDER",
            "EFFIGY_MANAGED_RUN_TOKEN",
            "EFFIGY_SECRETS_REQUIRED",
        ] {
            assert!(
                !keys.iter().any(|present| present == key),
                "`{key}` reached a host process environment: {keys:?}"
            );
        }
        assert!(
            keys.iter()
                .any(|present| present == "EFFIGY_INTERNAL_CONTAINER_HANDOFF"),
            "a consumer reads the container handoff marker: {keys:?}"
        );
    }

    /// A crash-looping child backs off: the declared delay, then doubled, to a
    /// 30 s cap, and never a restart limit (effigy#341).
    #[test]
    fn host_process_restart_backoff_doubles_to_its_cap() {
        let mut backoff = Duration::ZERO;
        let delays: Vec<u64> = (0..8)
            .map(|_| restart_backoff(&mut backoff, 1_000).as_millis() as u64)
            .collect();
        assert_eq!(
            delays,
            vec![1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000]
        );
    }

    /// `on-failure` replaces a leader that exited non-zero or took a signal
    /// (`128 + signal`), `always` also replaces a clean exit, and `never`
    /// settles whatever the code (effigy#336).
    #[test]
    fn host_process_restart_policy_decides_a_signalled_leader() {
        assert!(HostProcessRestart::OnFailure.restarts_after(143));
        assert!(HostProcessRestart::OnFailure.restarts_after(1));
        assert!(!HostProcessRestart::OnFailure.restarts_after(0));
        assert!(HostProcessRestart::Always.restarts_after(0));
        assert!(!HostProcessRestart::Never.restarts_after(143));
        assert!(!HostProcessRestart::Never.restarts_after(0));
    }

    /// An unreaped zombie is not a group member: the process table still lists
    /// its PID, but it has exited and holds nothing the group reserves.
    #[test]
    fn host_process_group_observation_ignores_an_unreaped_zombie() {
        use std::os::unix::process::CommandExt;

        let mut zombie = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .process_group(0)
            .spawn()
            .expect("leader in its own group");
        let pid = zombie.id();
        kill(Pid::from_raw(pid as i32), Signal::SIGKILL).expect("stop the fixture leader");
        wait_until("the fixture leader to become an unreaped zombie", || {
            std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", &pid.to_string()])
                .output()
                .ok()
                .is_some_and(|output| {
                    String::from_utf8_lossy(&output.stdout)
                        .trim()
                        .starts_with('Z')
                })
        });
        assert!(
            group_members(pid).is_empty(),
            "a zombie holds nothing its group reserves"
        );
        assert!(effigy_process::surviving_group_member_ids(pid)
            .expect("group observation")
            .is_empty());
        zombie.wait().expect("reap the fixture zombie");
    }

    /// After a leader exits, the exited leader is never a surviving member of
    /// its own group, while a live grandchild still is (effigy#336).
    #[test]
    fn host_process_leader_exit_observation_excludes_the_exited_leader() {
        use effigy_test_support::process::FixtureCommandExt;

        let dir = tempfile::tempdir().expect("fixture dir");
        let grandchild_file = dir.path().join("grandchild.pid");
        // The leader owns its group and stays live (`wait`), so the
        // observation sees both a running leader and a real grandchild before
        // it exits. The pid is published by rename, so the observer reads a
        // complete file or none: `printf > file` leaves an empty file between
        // create and write, and the flake that read that window failed on an
        // empty pid (effigy#574). The owned guard stops this exact fixture
        // group on any exit path, assert panics included, so the sleeper pair
        // cannot leak.
        let mut leader = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                "sleep 300 & printf '%s\\n' \"$!\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; wait",
                "sh",
            ])
            .arg(&grandchild_file)
            .spawn_owned()
            .expect("leader in its own group");
        let pid = leader.id();
        wait_until("the grandchild to record its pid", || {
            fs::read_to_string(&grandchild_file)
                .ok()
                .and_then(|record| record.trim().parse::<u32>().ok())
                .is_some()
        });
        let grandchild = fs::read_to_string(&grandchild_file)
            .expect("grandchild pid file")
            .trim()
            .parse::<u32>()
            .expect("grandchild pid");
        // The owned leader guard stops the group only until the leader is
        // reaped. This pid is the fixture's other owned process: stop it on
        // every exit path, including a panic after `wait` (effigy#574).
        struct StopPid(i32);
        impl Drop for StopPid {
            fn drop(&mut self) {
                let _ = kill(Pid::from_raw(self.0), Signal::SIGKILL);
            }
        }
        let _stop_grandchild = StopPid(grandchild as i32);
        assert!(
            group_members(pid).contains(&pid),
            "the running leader is a member of its own group"
        );
        assert_eq!(
            effigy_process::surviving_group_member_ids(pid).expect("group observation"),
            vec![grandchild],
            "a live grandchild is the only surviving member"
        );
        kill(Pid::from_raw(pid as i32), Signal::SIGKILL).expect("stop the fixture leader");
        // The leader passes through reapable zombie to reaped; neither state may
        // make it a surviving member, and the grandchild keeps blocking reuse.
        for _ in 0..40 {
            assert_eq!(
                effigy_process::surviving_group_member_ids(pid).expect("group observation"),
                vec![grandchild],
                "the exited leader must never be a surviving member of its own group"
            );
            thread::sleep(Duration::from_millis(25));
        }
        leader.wait().expect("reap the fixture leader");
        assert_eq!(
            effigy_process::surviving_group_member_ids(pid).expect("group observation"),
            vec![grandchild],
            "the live grandchild keeps the generation unavailable"
        );
        kill(Pid::from_raw(grandchild as i32), Signal::SIGKILL).expect("stop the grandchild");
        wait_until("the fixture group to close", || {
            group_members(pid).is_empty()
        });
    }

    /// A leader terminated by a signal closes a `never` host process with its
    /// exit recorded (`128 + SIGTERM`) and starts no successor (effigy#336).
    #[test]
    fn host_process_exit_observation_never_policy_records_a_terminated_leader() {
        let fixture = fixture();
        let policy = policy(
            &fixture.checkout,
            vec![host_process(
                "app",
                "exec /bin/sleep 120",
                HostProcessRestart::Never,
            )],
        );
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("host process starts");
        wait_until("the host process leader to be recorded", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .first()
                .is_some_and(|status| status.state.as_str() == "running" && status.pid.is_some())
        });
        let pid = super::kernel_run::host_process_status(&fixture.checkout, &policy)[0]
            .pid
            .expect("recorded leader pid");
        kill(Pid::from_raw(pid as i32), Signal::SIGTERM).expect("terminate the leader");
        wait_until("the host process run to close", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .first()
                .is_some_and(|status| status.state.as_str() == "closed")
        });
        let status = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        assert_eq!(status[0].last_exit, Some(143), "{status:?}");
        assert!(
            !effigy_process::process_is_running(pid),
            "`never` starts no successor generation"
        );
    }

    // ---- `container <NAME> restart <process>...` --------------------------
    //
    // A restart is `up`'s start path narrowed to a set of names: the named
    // processes and the processes that depend on them are replaced, and every
    // other host process and container keeps running (effigy#367).

    /// A test gateway home and a policy over `processes`, so these proofs can
    /// declare a managed listener beside the processes they restart.
    fn restart_policy(
        checkout: &Path,
        name: &str,
        processes: Vec<EffectiveHostProcess>,
    ) -> (
        super::super::gateway_client::paths::TestGatewayHomeGuard,
        EffectiveContainerPolicy,
    ) {
        use std::os::unix::fs::PermissionsExt;
        let gateway_home = checkout
            .parent()
            .expect("fixture root")
            .join(format!("gateway-{name}"));
        fs::create_dir_all(&gateway_home).expect("gateway home");
        fs::set_permissions(&gateway_home, fs::Permissions::from_mode(0o700))
            .expect("private gateway permissions");
        let guard = super::super::gateway_client::paths::set_test_gateway_home(&gateway_home);
        let mut policy = policy(checkout, processes);
        policy.project_name = format!("restart-{name}");
        (guard, policy)
    }

    /// One declared process's run and leader pid, as `container status` reads
    /// them.
    fn running_process(
        status: &[super::kernel_run::HostProcessStatus],
        name: &str,
    ) -> (String, u32) {
        let row = status
            .iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("host process `{name}` is declared"));
        assert_eq!(row.state.as_str(), "running", "{name}: {row:?}");
        (
            row.run.clone().expect("a running process has a run"),
            row.pid.expect("a running process has a recorded leader"),
        )
    }

    /// One readiness request to a reserved listener address.
    fn http_get(address: &str, domain: &str) -> String {
        use std::io::{Read as _, Write as _};
        let address: SocketAddr = address.parse().expect("a loopback listener address");
        let mut stream = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(5))
            .expect("the restarted listener answers its reserved address");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("listener read timeout");
        write!(
            stream,
            "GET /health HTTP/1.1\r\nHost: {domain}\r\nConnection: close\r\n\r\n"
        )
        .expect("write the readiness request");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("read the readiness response");
        response
    }

    fn named_worker() -> EffectiveHostProcess {
        host_process("worker", "exec /bin/sleep 120", HostProcessRestart::Never)
    }

    /// Two host processes are up: `restart worker` replaces only the worker.
    /// The listener's run, pid and route stay exactly as they were.
    #[test]
    fn restart_replaces_only_the_named_host_process() {
        let fixture = fixture();
        let domain = "restart-named.host.test";
        let bind = fixture_listener_bind("restart-named|app");
        let app = listener_host_process_running("app", domain, &bind, LISTENER_CHILD, 30);
        let (_guard, policy) =
            restart_policy(&fixture.checkout, "named", vec![app, named_worker()]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the listener and the worker start");
        let before = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        let (app_run, app_pid) = running_process(&before, "app");
        let (worker_run, worker_pid) = running_process(&before, "worker");
        let route_before = published_owner(domain);

        let report = super::kernel_run::restart_host_processes_for_container(
            &fixture.checkout,
            &policy,
            &["worker".to_owned()],
            || Ok(Vec::new()),
        )
        .expect("restart names a declared process");
        assert_eq!(
            report
                .processes
                .iter()
                .map(|process| process.name.as_str())
                .collect::<Vec<_>>(),
            vec!["worker"],
            "only the named process is replaced"
        );
        assert!(!report.processes[0].dependent);
        assert!(
            report.processes[0].listener.is_none(),
            "a non-listener restarts without a route"
        );

        let after = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        let (app_run_after, app_pid_after) = running_process(&after, "app");
        let (worker_run_after, worker_pid_after) = running_process(&after, "worker");
        assert_eq!(
            (app_run_after.clone(), app_pid_after),
            (app_run, app_pid),
            "a process that does not depend on the worker is never touched"
        );
        assert_ne!(
            (worker_run_after.clone(), worker_pid_after),
            (worker_run, worker_pid),
            "the restarted process is a new generation with a new leader"
        );
        assert_eq!(
            report.processes[0].run.as_deref(),
            Some(worker_run_after.as_str()),
            "the report names the new run"
        );
        assert_eq!(
            published_owner(domain).generation,
            route_before.generation,
            "an untouched listener keeps its published route"
        );

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
    }

    /// A process that exited - by `effigy run stop <run>` or by crashing - is
    /// simply started again, and the listener beside it keeps running.
    #[test]
    fn restart_starts_a_stopped_process_and_leaves_the_listener_running() {
        let fixture = fixture();
        let domain = "restart-stopped.host.test";
        let bind = fixture_listener_bind("restart-stopped|app");
        let app = listener_host_process_running("app", domain, &bind, LISTENER_CHILD, 30);
        let (_guard, policy) =
            restart_policy(&fixture.checkout, "stopped", vec![app, named_worker()]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the listener and the worker start");
        let before = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        let (app_run, app_pid) = running_process(&before, "app");
        let (_worker_run, worker_pid) = running_process(&before, "worker");

        // The worker's generation ends: its group is gone and its run settles
        // closed, exactly as `effigy run stop <run>` leaves it.
        kill(Pid::from_raw(worker_pid as i32), Signal::SIGKILL).expect("end the worker");
        wait_until("the worker run to close", || {
            super::kernel_run::host_process_status(&fixture.checkout, &policy)
                .iter()
                .find(|row| row.name == "worker")
                .is_some_and(|row| row.state.as_str() == "closed")
        });

        let report = super::kernel_run::restart_host_processes_for_container(
            &fixture.checkout,
            &policy,
            &["worker".to_owned()],
            || Ok(Vec::new()),
        )
        .expect("a stopped process is restarted by name");
        assert_eq!(report.processes.len(), 1);
        let after = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        let (app_run_after, app_pid_after) = running_process(&after, "app");
        let (worker_run_after, worker_pid_after) = running_process(&after, "worker");
        assert_eq!(
            (app_run_after, app_pid_after),
            (app_run, app_pid),
            "the listener is untouched"
        );
        assert_ne!(worker_pid_after, worker_pid);
        assert_eq!(report.processes[0].run.as_deref(), Some(&*worker_run_after));

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
    }

    /// Restarting a listener keeps its declared address and republishes its
    /// route for the new generation, which answers on that address.
    #[test]
    fn restart_of_a_listener_keeps_its_address_and_republishes_its_route() {
        let fixture = fixture();
        let domain = "restart-listener.host.test";
        let bind = fixture_listener_bind("restart-listener|app");
        let app = listener_host_process_running("app", domain, &bind, LISTENER_CHILD, 30);
        let (_guard, policy) = restart_policy(&fixture.checkout, "listener", vec![app]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the managed listener starts and publishes its route");
        let before = read_json(&listener_state(&policy));
        assert_eq!(before["status"], "ready", "{before}");
        let address = before["address"]
            .as_str()
            .expect("the listener state records its address")
            .to_owned();
        let route_before = published_owner(domain);
        assert_eq!(
            serde_json::Value::String(route_before.generation.clone()),
            before["generation"],
            "the route serves the first generation"
        );

        let report = super::kernel_run::restart_host_processes_for_container(
            &fixture.checkout,
            &policy,
            &["app".to_owned()],
            || Ok(Vec::new()),
        )
        .expect("the listener restarts");
        assert_eq!(report.processes.len(), 1);
        let listener = report.processes[0]
            .listener
            .as_ref()
            .expect("a restarted listener reports its listener");
        assert_eq!(listener.status, HostLifecycleStatus::Ready);
        assert_eq!(
            listener.address, address,
            "a restart keeps the declared listener address"
        );

        let after = read_json(&listener_state(&policy));
        assert_eq!(after["status"], "ready", "{after}");
        assert_eq!(after["address"], serde_json::Value::String(address.clone()));
        assert_ne!(
            after["generation"], before["generation"],
            "the restarted listener is a new generation"
        );
        assert_ne!(
            after["custody_nonce"], before["custody_nonce"],
            "the new generation has a new exact custody identity"
        );
        let route_after = published_owner(domain);
        assert_eq!(
            serde_json::Value::String(route_after.generation.clone()),
            after["generation"],
            "the route serves the restarted generation"
        );
        assert_eq!(route_after.address, address);
        let response = http_get(&address, domain);
        assert!(
            response.contains("200 OK"),
            "the restarted generation answers its reserved address: {response}"
        );

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
    }

    /// A process that depends on a restarted process is restarted after it and
    /// named as a dependent; a process that does not depend on it stays up.
    #[test]
    fn restart_restarts_a_dependent_after_its_dependency_and_names_it() {
        let fixture = fixture();
        let domain = "restart-dependent.host.test";
        let bind = fixture_listener_bind("restart-dependent|app");
        let app = listener_host_process_running("app", domain, &bind, LISTENER_CHILD, 30);
        let mut consumer = named_worker();
        consumer.name = "consumer".to_owned();
        consumer.depends_on = vec!["app".to_owned()];
        let worker = named_worker();
        let (_guard, policy) =
            restart_policy(&fixture.checkout, "dependent", vec![app, consumer, worker]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the listener, its dependent and the worker start");
        let before = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        let (_app_run, app_pid) = running_process(&before, "app");
        let (consumer_run, consumer_pid) = running_process(&before, "consumer");
        let (worker_run, worker_pid) = running_process(&before, "worker");

        let report = super::kernel_run::restart_host_processes_for_container(
            &fixture.checkout,
            &policy,
            &["app".to_owned()],
            || Ok(Vec::new()),
        )
        .expect("the listener restarts with its dependent");
        assert_eq!(
            report
                .processes
                .iter()
                .map(|process| process.name.as_str())
                .collect::<Vec<_>>(),
            vec!["app", "consumer"],
            "the dependent is restarted after its dependency"
        );
        assert!(!report.processes[0].dependent);
        assert!(
            report.processes[1].dependent,
            "a process restarted because it depends on a named one is named as a dependent"
        );

        let after = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        let (_app_run_after, app_pid_after) = running_process(&after, "app");
        let (consumer_run_after, consumer_pid_after) = running_process(&after, "consumer");
        let (worker_run_after, worker_pid_after) = running_process(&after, "worker");
        assert_ne!(app_pid_after, app_pid);
        assert_ne!(
            (consumer_run_after, consumer_pid_after),
            (consumer_run, consumer_pid),
            "the dependent is a new generation"
        );
        assert_eq!(
            (worker_run_after, worker_pid_after),
            (worker_run, worker_pid),
            "a process that does not depend on the restarted one is untouched"
        );

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
    }

    /// A detach that fails while the restarted run is still live settles only
    /// the process the restart selected. Every other host process of the
    /// environment keeps its run, its leader and its route.
    #[test]
    fn detach_failure_rollback_stops_only_the_restarted_process() {
        let fixture = fixture();
        let domain = "detach-failure.host.test";
        let bind = fixture_listener_bind("detach-failure|front");
        let front = listener_host_process_running("front", domain, &bind, LISTENER_CHILD, 30);
        let api = host_process("api", "exec /bin/sleep 120", HostProcessRestart::Never);
        let (_guard, policy) =
            restart_policy(&fixture.checkout, "detach-failure", vec![front, api]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the listener and the worker start");
        let before = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        let (front_run, front_pid) = running_process(&before, "front");
        let route_before = published_owner(domain);

        // The restart selected `api`; its detach failed while the run was
        // live, so the rollback settles exactly that selection.
        let selection = super::kernel_run::restart_selection(&policy, &["api".to_owned()])
            .expect("the restart selects the named process")
            .ordered
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            selection,
            std::collections::BTreeSet::from(["api".to_owned()]),
            "a restart of one process does not select the other"
        );
        let report = super::kernel_run::rollback_after_detach_failure(
            &fixture.checkout,
            &policy,
            Some(&selection),
        );
        assert!(report.complete(), "{report:?}");
        assert!(
            report.processes.iter().any(|process| process.name == "api"),
            "the selected process is settled: {report:?}"
        );

        let after = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        assert!(
            !after
                .iter()
                .any(|row| row.name == "api" && row.state.as_str() == "running"),
            "the selected process is stopped: {after:?}"
        );
        assert_eq!(
            running_process(&after, "front"),
            (front_run, front_pid),
            "a detach-failure rollback leaves an unrelated host process alone"
        );
        assert_eq!(
            published_owner(domain).generation,
            route_before.generation,
            "an unrelated listener keeps its route"
        );

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
    }

    /// A restart that cannot reach readiness settles only what it replaced:
    /// the processes that were already running keep their run, their leader
    /// and their route.
    #[test]
    fn restart_failure_settles_only_what_it_replaced() {
        let fixture = fixture();
        let domain = "restart-failure.host.test";
        let bind = fixture_listener_bind("restart-failure|app");
        let app = listener_host_process_running("app", domain, &bind, LISTENER_CHILD, 30);
        let (_guard, up_policy) = restart_policy(
            &fixture.checkout,
            "restart-failure",
            vec![app, named_worker()],
        );
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &up_policy, None)
            .expect("the listener and the worker start");
        let before = super::kernel_run::host_process_status(&fixture.checkout, &up_policy);
        let (app_run, app_pid) = running_process(&before, "app");
        let (worker_run, worker_pid) = running_process(&before, "worker");
        let route_before = published_owner(domain);

        // The same environment, now also declaring a listener that answers
        // every readiness request with 503.
        let mut broken = listener_host_process_running(
            "broken",
            "restart-failure-broken.host.test",
            &fixture_listener_bind("restart-failure|broken"),
            REFUSING_LISTENER_CHILD,
            1,
        );
        broken.name = "broken".to_owned();
        let mut policy = up_policy;
        policy.host_processes.push(broken);
        let error = super::kernel_run::restart_host_processes_for_container(
            &fixture.checkout,
            &policy,
            &["broken".to_owned()],
            || Ok(Vec::new()),
        )
        .expect_err("a listener that never becomes ready fails the restart");
        assert!(
            error.to_string().contains("readiness"),
            "the readiness error is reported: {error}"
        );

        let after = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        assert_eq!(
            running_process(&after, "app"),
            (app_run, app_pid),
            "a failed restart leaves the running listener alone"
        );
        assert_eq!(
            running_process(&after, "worker"),
            (worker_run, worker_pid),
            "a failed restart leaves every other host process alone"
        );
        assert_eq!(
            published_owner(domain).generation,
            route_before.generation,
            "a failed restart keeps the untouched listener's route"
        );

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
    }

    /// An unknown process name fails before any effect, naming the processes
    /// the environment declares.
    #[test]
    fn restart_refuses_an_unknown_process_and_changes_nothing() {
        let fixture = fixture();
        let domain = "restart-unknown.host.test";
        let bind = fixture_listener_bind("restart-unknown|app");
        let app = listener_host_process_running("app", domain, &bind, LISTENER_CHILD, 30);
        let (_guard, policy) = restart_policy(&fixture.checkout, "unknown", vec![app]);
        super::kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
            .expect("the managed listener starts");
        let before = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        let (app_run, app_pid) = running_process(&before, "app");
        let state_before = read_json(&listener_state(&policy));

        let error = super::kernel_run::restart_host_processes_for_container(
            &fixture.checkout,
            &policy,
            &["nope".to_owned()],
            || Ok(Vec::new()),
        )
        .expect_err("an unknown process name is refused");
        let message = error.to_string();
        assert!(
            message.contains("declares no host process `nope`"),
            "{message}"
        );
        assert!(message.contains("`app`"), "{message}");

        let after = super::kernel_run::host_process_status(&fixture.checkout, &policy);
        assert_eq!(
            running_process(&after, "app"),
            (app_run, app_pid),
            "a refused restart changes nothing"
        );
        assert_eq!(
            read_json(&listener_state(&policy))["generation"],
            state_before["generation"],
            "a refused restart republishes no route"
        );

        let report =
            super::kernel_run::stop_host_processes_for_container(&fixture.checkout, &policy);
        assert!(report.complete(), "{report:?}");
    }

    /// Route failure happens after custody starts. The retained stop receipt
    /// names its PID, delivered signals and verified group closure.
    fn assert_listener_route_failure_retains_custody_stop_receipt(preparation: bool) {
        use std::os::unix::fs::PermissionsExt;
        let fixture = fixture();
        let case = if preparation { "prepare" } else { "publish" };
        let prepare_failure = if preparation {
            r#"import signal
gateway_root = os.environ["EFFIGY_FIXTURE_GATEWAY_ROOT"]
def restore_root(*_):
    os.chmod(gateway_root, 0o700)
    raise SystemExit(0)
signal.signal(signal.SIGTERM, restore_root)
os.chmod(gateway_root, 0o755)
"#
        } else {
            ""
        };
        let child = format!(
            "import os\nwith open(\"child.pid\", \"w\") as pid:\n    pid.write(str(os.getpid()))\n{prepare_failure}{LISTENER_CHILD}"
        );
        let domain = format!("route-{case}.host.test");
        let (_gateway_home, mut policy) =
            listener_policy_running(&fixture.checkout, &domain, case, &child, 30);
        let root = route_home();
        policy.host_processes[0].env.push((
            "EFFIGY_FIXTURE_GATEWAY_ROOT".to_owned(),
            root.display().to_string(),
        ));
        // Restore the root before teardown so cleanup can observe the
        // same fixture even after the private-root refusal.
        struct Cleanup<'a> {
            checkout: &'a Path,
            policy: &'a EffectiveContainerPolicy,
            root: &'a Path,
        }
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                fs::set_permissions(self.root, fs::Permissions::from_mode(0o700))
                    .expect("restore private gateway permissions");
                let report =
                    kernel_run::stop_host_processes_for_container(self.checkout, self.policy);
                assert!(report.complete(), "fixture cleanup: {report:?}");
            }
        }
        let _cleanup = Cleanup {
            checkout: &fixture.checkout,
            policy: &policy,
            root: &root,
        };
        let competing_listener = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("the fixture's competing route target");
        if !preparation {
            let foreign = fixture._dir.path().join("other-checkout");
            fs::create_dir(&foreign).expect("the competing checkout stays live");
            let target = competing_listener
                .local_addr()
                .expect("competing listener address");
            let mut route = container_route(&domain, &target.to_string());
            route.project = foreign.display().to_string();
            upsert_desired_routes(&route_home(), &[route])
                .expect("publish a live route owned by another checkout");
        }
        let report =
            kernel_run::start_host_processes_for_container(&fixture.checkout, &policy, None)
                .expect("route failure is reported per listener");
        assert!(report.ready.is_empty(), "{case}: {report:?}");
        assert_eq!(report.failures.len(), 1, "{case}: {report:?}");
        let detail = &report.failures[0].detail;
        assert!(
            detail.contains(if preparation {
                "route preparation failed"
            } else {
                "route publication failed"
            }),
            "{case}: {detail}"
        );
        let stop_path = kernel_run::stop_report_path(&fixture.checkout, &policy, "app");
        wait_until("the supervisor's stop receipt", || stop_path.is_file());
        let record: HostProcessStopRecord = read_private_json(&stop_path).expect("stop receipt");
        let receipt = record
            .custody
            .expect("route failure retains custody's stop receipt");
        let child_pid = fs::read_to_string(fixture.checkout.join("child.pid"))
            .expect("the listener recorded its PID")
            .parse::<u32>()
            .expect("listener PID");
        assert_eq!(receipt.pid, child_pid, "{case}: {receipt:?}");
        assert!(
            receipt.signals.contains(&libc::SIGTERM),
            "{case}: {receipt:?}"
        );
        assert!(receipt.group_closed, "{case}: {receipt:?}");
        assert!(receipt.residue.is_empty(), "{case}: {receipt:?}");
        wait_until("the failed route's child group to close", || {
            group_members(receipt.pid).is_empty()
        });
    }

    #[test]
    fn host_process_listener_route_preparation_retains_custody_stop_receipt() {
        assert_listener_route_failure_retains_custody_stop_receipt(true);
    }

    #[test]
    fn host_process_listener_route_publication_retains_custody_stop_receipt() {
        assert_listener_route_failure_retains_custody_stop_receipt(false);
    }

    fn init_synthetic_checkout(checkout: &Path) {
        fs::create_dir_all(checkout).expect("checkout dir");
        let status = std::process::Command::new("git")
            .args(["init", "-q", "--initial-branch=main"])
            .current_dir(checkout)
            .status()
            .expect("git");
        assert!(status.success(), "fixture git init");
        effigy_core::worktree_scope::prepare_checkout_token(checkout)
            .expect("checkout runtime identity");
    }

    struct StopHostProcesses<'a>(&'a Path, &'a EffectiveContainerPolicy);
    impl Drop for StopHostProcesses<'_> {
        fn drop(&mut self) {
            let _ = super::kernel_run::stop_host_processes_for_container(self.0, self.1);
        }
    }

    fn wait_for_canonical_log_containing(log: &Path, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match effigy_kernel::custody::MergedLog::read_plain(log, None, 0, 64 * 1024) {
                Ok(read) => {
                    let text = String::from_utf8_lossy(&read.bytes).into_owned();
                    if text.contains(needle) {
                        return text;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("canonical log read failed: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {needle:?} in {}",
                log.display()
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn assert_listener_argv_refused(
        checkout: &Path,
        policy: &EffectiveContainerPolicy,
        domain: &str,
        expected_key: &str,
        protected_value: &str,
        marker_name: &str,
        expected_rule: &str,
    ) {
        let _cleanup = StopHostProcesses(checkout, policy);
        let started = Instant::now();
        let result = super::kernel_run::start_host_processes_for_container(
            checkout,
            policy,
            Some(started + Duration::from_secs(20)),
        )
        .expect("a refused listener reports its withheld route");
        let elapsed = started.elapsed();
        let stopped = super::kernel_run::stop_host_processes_for_container(checkout, policy);
        assert!(stopped.complete(), "{stopped:?}");
        assert!(
            elapsed < Duration::from_secs(10),
            "a pre-exec refusal must not spend readiness or activation budgets: {elapsed:?}; {result:?}"
        );
        assert!(result.ready.is_empty(), "{result:?}");
        assert_eq!(result.failures.len(), 1, "{result:?}");
        let diagnostic = &result.failures[0].detail;
        assert!(
            diagnostic.contains("secret in argv")
                && diagnostic.contains(expected_key)
                && diagnostic.contains(expected_rule)
                && !diagnostic.contains("observation budget expired"),
            "the classified-key refusal names its rule and reaches the caller without leaking: {diagnostic}"
        );
        assert!(
            !diagnostic.contains(protected_value),
            "the refusal diagnostic must never leak the protected value: {diagnostic}"
        );
        assert!(
            !checkout.join(marker_name).exists(),
            "the kernel refusal prevents the workload from executing"
        );
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .all(|route| route.domain != domain),
            "a refused generation never publishes its listener route"
        );
        assert!(
            super::kernel_run::host_process_status(checkout, policy)
                .iter()
                .all(|process| process.state.as_str() == "closed"),
            "the refused supervisor is settled before reporting"
        );
    }

    #[test]
    fn host_process_listener_unknown_checkout_path_in_argv_starts() {
        let _ambient = crate::contract_test_support::clean_fixture_environment();
        let fixture = fixture();
        let checkout = fixture.checkout.canonicalize().expect("checkout");
        let _env = crate::contract_test_support::EnvGuard::set_many(&[(
            "UNDECLARED_PROJECT_PATH",
            Some(checkout.to_string_lossy().into_owned()),
        )]);
        let script = checkout.join("listener.py");
        fs::write(&script, LISTENER_CHILD).expect("listener script");
        let (_gateway_home, mut policy) = listener_policy_running(
            &checkout,
            "unknown-path.host.test",
            "unknown-path",
            LISTENER_CHILD,
            30,
        );
        policy.host_processes[0].run = format!("exec python3 {}", script.display());
        let _cleanup = StopHostProcesses(&checkout, &policy);
        let report =
            super::kernel_run::start_host_processes_for_container(&checkout, &policy, None)
                .expect("listener starts");
        assert!(report.failures.is_empty(), "{report:?}");
        assert_eq!(report.ready.len(), 1, "{report:?}");
        let stopped = super::kernel_run::stop_host_processes_for_container(&checkout, &policy);
        assert!(stopped.complete(), "{stopped:?}");
    }

    /// A synthetic checkout below an exported absolute `OXIDE_SCRATCH_ROOT`
    /// starts its managed host listener even when its command argv carries
    /// checkout paths, while unrelated unknown credentials stay redacted.
    #[test]
    fn listener_checkout_under_oxide_scratch_root_starts_and_redacts_unknown_credential() {
        let _ambient = crate::contract_test_support::clean_fixture_environment();
        let scratch_dir = tempfile::tempdir().expect("synthetic oxide scratch root");
        let scratch_root = scratch_dir
            .path()
            .canonicalize()
            .expect("canonical synthetic oxide scratch root");
        assert!(scratch_root.is_absolute());
        let checkout = scratch_root.join("work/checkout");
        init_synthetic_checkout(&checkout);

        let unknown_credential = "opaque-unrelated-secret-999";
        let _env = crate::contract_test_support::EnvGuard::set_many(&[
            (
                "OXIDE_SCRATCH_ROOT",
                Some(scratch_root.to_string_lossy().into_owned()),
            ),
            ("UNRELATED_CREDENTIAL", Some(unknown_credential.to_owned())),
        ]);

        let script = checkout.join("listener.py");
        fs::write(
            &script,
            format!(
                "import os\nprint(f\"scratch={{os.environ['OXIDE_SCRATCH_ROOT']}}\", flush=True)\nprint(f\"cred={{os.environ['UNRELATED_CREDENTIAL']}}\", flush=True)\n{}",
                LISTENER_CHILD
                    .trim()
                    .replace("http.server.HTTPServer", "NoReverseDnsServer")
            ),
        )
        .expect("write listener script");
        let script_source = format!(
            "import http.server, socketserver\nclass NoReverseDnsServer(http.server.HTTPServer):\n    def server_bind(self):\n        socketserver.TCPServer.server_bind(self)\n        self.server_name, self.server_port = self.server_address[:2]\n{}",
            fs::read_to_string(&script).expect("listener script")
        );
        fs::write(&script, script_source).expect("rewrite listener script");

        let domain = "oxide-scratch-listener.host.test";
        let (_gateway_home, mut policy) =
            listener_policy_running(&checkout, domain, "oxide-scratch-root", LISTENER_CHILD, 30);
        policy.host_processes[0].run = format!("exec python3 {}", script.display());
        let _cleanup = StopHostProcesses(&checkout, &policy);

        let report =
            super::kernel_run::start_host_processes_for_container(&checkout, &policy, None)
                .expect("a checkout under OXIDE_SCRATCH_ROOT starts its managed listener");
        assert!(report.failures.is_empty(), "{report:?}");
        assert_eq!(report.ready.len(), 1, "{report:?}");
        assert!(
            load_desired_routes(&route_home())
                .expect("route table")
                .iter()
                .any(|route| route.domain == domain),
            "the listener publishes its route"
        );

        let log = host_process_dir_for_policy(&checkout, &policy).join("app.log");
        let text = wait_for_canonical_log_containing(&log, "cred=");
        assert!(
            text.contains(&format!("scratch={}", scratch_root.display())),
            "OXIDE_SCRATCH_ROOT stays plain host metadata: {text:?}"
        );
        assert!(
            !text.contains(unknown_credential) && text.contains("cred=[REDACTED]"),
            "an unrelated unknown credential is redacted without output leaks: {text:?}"
        );

        let stopped = super::kernel_run::stop_host_processes_for_container(&checkout, &policy);
        assert!(stopped.complete(), "{stopped:?}");
    }

    /// Explicit schema sensitivity, known-secret aliases, and unrelated unknown
    /// credentials remain protected by both the kernel argv guard and output
    /// redaction when `OXIDE_SCRATCH_ROOT` is exported.
    #[test]
    fn listener_oxide_scratch_root_protects_sensitive_override_alias_and_unknown_credential() {
        let _ambient = crate::contract_test_support::clean_fixture_environment();

        // 1. Sensitive schema override re-enables argv refusal for OXIDE_SCRATCH_ROOT.
        {
            let scratch_dir = tempfile::tempdir().expect("synthetic sensitive scratch root");
            let scratch_root = scratch_dir
                .path()
                .canonicalize()
                .expect("canonical sensitive scratch root");
            let checkout = scratch_root.join("sensitive/checkout");
            init_synthetic_checkout(&checkout);
            fs::write(
                checkout.join(".env.schema"),
                "# @sensitive\nOXIDE_SCRATCH_ROOT=\n",
            )
            .expect("sensitive OXIDE_SCRATCH_ROOT schema");
            let scratch_value = scratch_root.to_string_lossy().into_owned();
            let _env = crate::contract_test_support::EnvGuard::set_many(&[(
                "OXIDE_SCRATCH_ROOT",
                Some(scratch_value.clone()),
            )]);
            let domain = "oxide-scratch-sensitive.host.test";
            let (_gateway_home, mut policy) = listener_policy_running(
                &checkout,
                domain,
                "oxide-scratch-sensitive",
                LISTENER_CHILD,
                120,
            );
            policy.host_processes[0].run = format!(
                "printf '^' > {}/refused-sensitive; exec /bin/sleep 120",
                checkout.display()
            );
            assert_listener_argv_refused(
                &checkout,
                &policy,
                domain,
                "OXIDE_SCRATCH_ROOT",
                &scratch_value,
                "refused-sensitive",
                "declared secret: @sensitive in the env schema",
            );
        }

        // 2. A scratch root containing a known secret stays protected as an alias,
        // and unrelated unknown credentials remain protected in both argv and logs.
        {
            let base_dir = tempfile::tempdir().expect("synthetic alias scratch root");
            let base_root = base_dir
                .path()
                .canonicalize()
                .expect("canonical alias root");
            let known_secret = "known-secret-canary-777";
            let unknown_credential = "opaque-unrelated-secret-888";
            let aliased_scratch = base_root.join(known_secret).join("oxide-scratch");
            let checkout = aliased_scratch.join("aliased/checkout");
            init_synthetic_checkout(&checkout);
            fs::write(
                checkout.join(".env.schema"),
                "# @sensitive\nKNOWN_SECRET=\n",
            )
            .expect("sensitive KNOWN_SECRET schema");
            let aliased_value = aliased_scratch.to_string_lossy().into_owned();
            let _env = crate::contract_test_support::EnvGuard::set_many(&[
                ("KNOWN_SECRET", Some(known_secret.to_owned())),
                ("OXIDE_SCRATCH_ROOT", Some(aliased_value.clone())),
                ("UNRELATED_CREDENTIAL", Some(unknown_credential.to_owned())),
            ]);

            // 2a. Alias containing a known secret refuses argv before exec.
            let domain = "oxide-scratch-alias.host.test";
            let (_gateway_home, mut policy) = listener_policy_running(
                &checkout,
                domain,
                "oxide-scratch-alias",
                LISTENER_CHILD,
                120,
            );
            policy.host_processes[0].run = format!(
                "printf '^' > {}/refused-alias; exec /bin/sleep 120",
                checkout.display()
            );
            assert_listener_argv_refused(
                &checkout,
                &policy,
                domain,
                "KNOWN_SECRET",
                known_secret,
                "refused-alias",
                "declared secret: @sensitive in the env schema",
            );

            // 2b. Without secret bytes in argv, aliased OXIDE_SCRATCH_ROOT and
            // unrelated unknown credential are still redacted from output logs.
            let domain_redacted = "oxide-scratch-redacted.host.test";
            let redacted_child = format!(
                "import os\nprint(\"scratch=\" + os.environ[\"OXIDE_SCRATCH_ROOT\"], flush=True)\nprint(\"secret=\" + os.environ[\"KNOWN_SECRET\"], flush=True)\nprint(\"cred=\" + os.environ[\"UNRELATED_CREDENTIAL\"], flush=True)\n{}",
                LISTENER_CHILD.trim()
            );
            let (_gateway_home, policy_redacted) = listener_policy_running(
                &checkout,
                domain_redacted,
                "oxide-scratch-redacted",
                &redacted_child,
                30,
            );
            let _cleanup = StopHostProcesses(&checkout, &policy_redacted);
            let started = super::kernel_run::start_host_processes_for_container(
                &checkout,
                &policy_redacted,
                None,
            )
            .expect("listener without secret in argv starts");
            assert!(started.failures.is_empty(), "{started:?}");
            let log = host_process_dir_for_policy(&checkout, &policy_redacted).join("app.log");
            let text = wait_for_canonical_log_containing(&log, "cred=");
            assert!(
                !text.contains(known_secret)
                    && !text.contains("oxide-scratch")
                    && !text.contains(unknown_credential),
                "aliased OXIDE_SCRATCH_ROOT and unknown credential must not leak: {text:?}"
            );
            assert!(
                text.contains("scratch=[REDACTED]")
                    && text.contains("secret=[REDACTED]")
                    && text.contains("cred=[REDACTED]"),
                "the entire alias and unknown credential are redacted: {text:?}"
            );
            let stopped =
                super::kernel_run::stop_host_processes_for_container(&checkout, &policy_redacted);
            assert!(stopped.complete(), "{stopped:?}");

            // 2c. Unrelated unknown credential in argv refuses before exec.
            let domain_unknown = "oxide-scratch-unknown.host.test";
            let (_gateway_home, mut policy_unknown) = listener_policy_running(
                &checkout,
                domain_unknown,
                "oxide-scratch-unknown",
                LISTENER_CHILD,
                120,
            );
            policy_unknown.host_processes[0].run =
                format!("printf '^' > refused-unknown; exec /bin/sleep 120 # {unknown_credential}");
            assert_listener_argv_refused(
                &checkout,
                &policy_unknown,
                domain_unknown,
                "UNRELATED_CREDENTIAL",
                unknown_credential,
                "refused-unknown",
                "undeclared ambient value of eight bytes or more",
            );
        }
    }

    /// An unrelated ambient path in argv is withheld and named by its rule,
    /// and the same path declared non-sensitive in the env schema starts (effigy#1348).
    #[test]
    fn listener_ambient_path_in_argv_names_its_rule_and_declared_path_starts() {
        let _ambient = crate::contract_test_support::clean_fixture_environment();
        let scratch_dir = tempfile::tempdir().expect("synthetic ambient path root");
        let scratch_root = scratch_dir
            .path()
            .canonicalize()
            .expect("canonical ambient path root");
        let checkout = scratch_root.join("ambient/checkout");
        init_synthetic_checkout(&checkout);
        let path_value = scratch_root
            .join("unrelated")
            .to_string_lossy()
            .into_owned();
        let _env =
            crate::contract_test_support::EnvGuard::set_many(&[("S", Some(path_value.clone()))]);

        // Undeclared, the path is an ambient value of eight bytes or more, so the
        // refusal names that rule and never prints the path.
        let domain = "ambient-path-refused.host.test";
        let (_gateway_home, mut policy) = listener_policy_running(
            &checkout,
            domain,
            "ambient-path-refused",
            LISTENER_CHILD,
            120,
        );
        policy.host_processes[0].run = format!(
            "printf '^' > {}/refused-ambient; exec /bin/sleep 120 # {path_value}",
            checkout.display()
        );
        assert_listener_argv_refused(
            &checkout,
            &policy,
            domain,
            "S",
            &path_value,
            "refused-ambient",
            "undeclared ambient value of eight bytes or more",
        );

        // Declared non-sensitive in the env schema, the identical argv starts.
        fs::write(checkout.join(".env.schema"), "S=\n").expect("non-sensitive S schema");
        let domain_declared = "ambient-path-declared.host.test";
        let (_gateway_home, mut declared) = listener_policy_running(
            &checkout,
            domain_declared,
            "ambient-path-declared",
            LISTENER_CHILD,
            30,
        );
        declared.host_processes[0].run =
            format!("{} # {path_value}", declared.host_processes[0].run);
        let _cleanup = StopHostProcesses(&checkout, &declared);
        let started =
            super::kernel_run::start_host_processes_for_container(&checkout, &declared, None)
                .expect("a declared non-sensitive path in argv starts");
        assert!(started.failures.is_empty(), "{started:?}");
        assert!(!started.ready.is_empty(), "{started:?}");
    }
}
