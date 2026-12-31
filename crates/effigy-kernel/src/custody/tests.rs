use super::platform::{Member, ProcessTable};
use super::*;
use crate::ctx::*;
use crate::id::*;
use crate::root::StateRoot;
use crate::run::*;
use crate::supervise::{Executable, LifecyclePlan};
use std::path::Path;
use std::process::{Child, Command, Stdio};

fn cx() -> EffectContext {
    // The fixture's ambient operation budget, not a bound any proof asserts.
    // It keeps its original twenty seconds on a quiet host and stretches with
    // the measured load, so real spawns and settlements fit it on the host the
    // suite actually runs on.
    OperationContext::new(
        Deadline::At(
            Instant::now() + effigy_test_support::load_scaled_guard(Duration::from_secs(20)),
        ),
        CancelToken::default(),
        Limits {
            capture_tail: 4096,
            log_rotate: 128,
            log_keep: 2,
            line_max: 128,
            queue_bytes: 4096,
            probe_concurrency: 1,
        },
        EffectClass::Mutate,
        crate::ctx::Placement::Host,
    )
    .effects()
    .unwrap()
}
fn id() -> RunId {
    RunId::new(1, [3; 10]).unwrap()
}

#[test]
fn unknown_process_without_receipt_is_not_settled_as_released() {
    let effect = Effect {
        sequence: 1,
        spec: EffectSpec {
            target: Fence {
                resource: inv().spec().owner.clone(),
                generation: Generation::new(1),
            },
            kind: KIND.into(),
            payload: serde_json::Value::Null,
            settlement: Settlement::Release(serde_json::Value::Null),
            required: true,
        },
        state: EffectState::Unknown,
        receipt: None,
        reason: Some("partial fork ownership unavailable".into()),
    };
    let cleanup = cx().operation().cleanup(Duration::from_secs(5)).unwrap();
    let (state, reason) = settle_effect(&effect, None, &cleanup, || false);
    assert!(!state.terminal(), "unknown custody must remain unresolved");
    assert!(reason.is_some(), "unresolved custody needs a reason");
}

fn assert_recoverable_settlement_retains_core(lost_response: bool) {
    let home = tempfile::tempdir().expect("fixture");
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).expect("root");
    let cleanup = cx
        .operation()
        .cleanup(Duration::from_secs(5))
        .expect("cleanup");
    let mut run = Run::begin(
        &cx,
        &root,
        &inv(),
        BeginOpts {
            id: id(),
            wait: crate::gate::Wait::FailFast,
            acknowledge: vec![],
            next: next(),
            custody: None,
        },
        &cleanup,
        &mut Strict,
    )
    .expect("run");
    let ticket = run
        .intend_process(EffectSpec {
            target: run.fence().clone(),
            kind: KIND.into(),
            payload: serde_json::Value::Null,
            settlement: Settlement::Release(serde_json::Value::Null),
            required: true,
        })
        .expect("intent");
    run.applied(&ticket, serde_json::json!({"invalid": true}))
        .expect("receipt");
    let core = Arc::new(Mutex::new(ProcessCore {
        receipt: ProcessReceipt {
            identity: fixture_identity(std::process::id()),
            pgid: 0,
            nonce: "test".into(),
            grace_millis: 0,
        },
        interpolation: None,
        anchor: None,
        logs: [None, None],
        canonical_output: None,
        output: VecDeque::new(),
        streams: [VecDeque::new(), VecDeque::new()],
        queue_max: 0,
        output_truncated: false,
        source_capture: false,
        stdout: None,
        stderr: None,
        stdin: None,
        pipeline: OutputPipeline::new(Vec::new()),
        tail: VecDeque::new(),
        tail_max: 0,
        capture: CaptureState::Complete,
        exit: None,
        reaped: true,
        deadline: None,
        terminal: None,
        pty: false,
        registration: None,
        capture_eof_sent: true,
    }));
    let weak = Arc::downgrade(&core);
    run.retain_process(ticket.sequence(), core);
    if lost_response {
        crate::fault::arm_point(
            crate::fault::Point::SettleEffectAfter,
            crate::fault::Fault::Enospc,
        );
    }
    let result = run.settle_recoverable(&cleanup, &mut Strict);
    let fired = crate::fault::fired();
    crate::fault::arm(None);
    assert_eq!(
        fired, lost_response,
        "the selected response fault must fire"
    );
    if lost_response {
        let (_, owner) = result.expect_err("lost response must retain the owner");
        assert!(
            weak.upgrade().is_some(),
            "the returned Run retains its process core"
        );
        drop(owner);
    } else {
        let outcome = result.expect("unknown receipt yields an incomplete outcome");
        assert_eq!(
            outcome.cleanup(),
            crate::outcome::CleanupOutcome::Incomplete
        );
    }
    assert!(weak.upgrade().is_none());
}

#[test]
fn recoverable_settlement_retains_the_exact_core() {
    // An unknown receipt remains incomplete; a lost response retains the owner.
    for lost_response in [false, true] {
        assert_recoverable_settlement_retains_core(lost_response);
    }
}

#[test]
fn receiptless_process_residue_stays_unsettled_on_retry() {
    let effect = Effect {
        sequence: 1,
        spec: EffectSpec {
            target: Fence {
                resource: inv().spec().owner.clone(),
                generation: Generation::new(1),
            },
            kind: KIND.into(),
            payload: serde_json::Value::Null,
            settlement: Settlement::Release(serde_json::Value::Null),
            required: true,
        },
        state: EffectState::Residue,
        receipt: None,
        reason: Some("unknown process custody has no receipt".into()),
    };
    let cleanup = cx().operation().cleanup(Duration::from_secs(5)).unwrap();
    let (state, reason) = settle_effect(&effect, None, &cleanup, || false);
    assert!(!state.terminal(), "retry must preserve unresolved custody");
    assert!(reason.is_some(), "unresolved custody needs a reason");
}

#[test]
fn workspace_partial_fork_marker_is_durable_and_legacy_unreadable() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut invocation = inv().spec().clone();
    invocation.owner = ResourceId::environment(
        CheckoutId::new(CheckoutKind::EphemeralClone, [5; 16]),
        "partial-marker",
    )
    .unwrap();
    let invocation = ResolvedInvocation::new(invocation).unwrap();
    let mut run = Run::begin(
        &cx,
        &root,
        &invocation,
        BeginOpts {
            id: id(),
            wait: crate::gate::Wait::FailFast,
            acknowledge: vec![],
            next: next(),
            custody: None,
        },
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
    .unwrap();
    let ticket = run
        .intend_process(EffectSpec {
            target: run.fence().clone(),
            kind: KIND.into(),
            payload: serde_json::Value::Null,
            settlement: Settlement::Release(serde_json::Value::Null),
            required: true,
        })
        .unwrap();
    run.mark_workspace_partial_fork(&ticket).unwrap();
    let effect = run.effects().unwrap().pop().unwrap();
    drop(run);
    assert_eq!(effect.state, EffectState::Unknown);
    let marker = effect
        .receipt
        .expect("partial fork requires a durable marker");
    assert!(serde_json::from_value::<ProcessRecord>(marker.clone()).is_err());
    assert!(serde_json::from_value::<StoredProcessRecord>(marker).is_err());
}

#[test]
fn workspace_partial_marker_can_be_replaced_by_a_callback() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut invocation = inv().spec().clone();
    invocation.owner = ResourceId::environment(
        CheckoutId::new(CheckoutKind::EphemeralClone, [5; 16]),
        "marker-callback",
    )
    .unwrap();
    let invocation = ResolvedInvocation::new(invocation).unwrap();
    let mut run = Run::begin(
        &cx,
        &root,
        &invocation,
        BeginOpts {
            id: id(),
            wait: crate::gate::Wait::FailFast,
            acknowledge: vec![],
            next: next(),
            custody: None,
        },
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
    .unwrap();
    let ticket = run
        .intend_process(EffectSpec {
            target: run.fence().clone(),
            kind: KIND.into(),
            payload: serde_json::Value::Null,
            settlement: Settlement::Release(serde_json::Value::Null),
            required: true,
        })
        .unwrap();
    run.mark_workspace_partial_fork(&ticket).unwrap();
    // This opaque value exercises journal replacement only; it is not a
    // process receipt and grants no process or signal capability.
    let replacement = serde_json::json!({ "test_only": "replacement" });
    run.applied(&ticket, replacement.clone()).unwrap();
    let effect = run.effects().unwrap().pop().unwrap();
    drop(run);
    assert_eq!(effect.state, EffectState::Applied);
    assert_eq!(effect.receipt, Some(replacement));
}

#[test]
fn workspace_partial_marker_ambiguous_commit_keeps_owner_gate() {
    struct ClearFault;
    impl Drop for ClearFault {
        fn drop(&mut self) {
            crate::fault::arm(None);
        }
    }
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut invocation = inv().spec().clone();
    invocation.owner = ResourceId::environment(
        CheckoutId::new(CheckoutKind::EphemeralClone, [5; 16]),
        "marker-ambiguous",
    )
    .unwrap();
    let invocation = ResolvedInvocation::new(invocation).unwrap();
    let options = |run_id| BeginOpts {
        id: run_id,
        wait: crate::gate::Wait::FailFast,
        acknowledge: vec![],
        next: next(),
        custody: None,
    };
    let cleanup = cx.operation().cleanup(Duration::from_secs(5)).unwrap();
    let mut run = Run::begin(
        &cx,
        &root,
        &invocation,
        options(id()),
        &cleanup,
        &mut Strict,
    )
    .unwrap();
    let ticket = run
        .intend_process(EffectSpec {
            target: run.fence().clone(),
            kind: KIND.into(),
            payload: serde_json::Value::Null,
            settlement: Settlement::Release(serde_json::Value::Null),
            required: true,
        })
        .unwrap();
    let _clear = ClearFault;
    crate::fault::arm_point(
        crate::fault::Point::AppliedAfter,
        crate::fault::Fault::Enospc,
    );
    let result = run.mark_workspace_partial_fork(&ticket);
    crate::fault::arm(None);
    let effect = run.effects().unwrap().pop().unwrap();
    let other = RunId::new(1, [4; 10]).unwrap();
    let competing = Run::begin(
        &cx,
        &root,
        &invocation,
        options(other),
        &cleanup,
        &mut Strict,
    );
    assert!(result.is_err());
    assert_eq!(effect.state, EffectState::Unknown);
    assert!(effect.receipt.is_some());
    assert!(
        competing.is_err(),
        "the original owner must retain its gate"
    );
}

#[test]
fn workspace_partial_marker_refuses_another_live_target() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let invocation = |name| {
        let mut spec = inv().spec().clone();
        spec.owner =
            ResourceId::environment(CheckoutId::new(CheckoutKind::EphemeralClone, [5; 16]), name)
                .unwrap();
        ResolvedInvocation::new(spec).unwrap()
    };
    let options = |run_id| BeginOpts {
        id: run_id,
        wait: crate::gate::Wait::FailFast,
        acknowledge: vec![],
        next: next(),
        custody: None,
    };
    let cleanup = cx.operation().cleanup(Duration::from_secs(5)).unwrap();
    let mut owner = Run::begin(
        &cx,
        &root,
        &invocation("marker-owner"),
        options(id()),
        &cleanup,
        &mut Strict,
    )
    .unwrap();
    let other = Run::begin(
        &cx,
        &root,
        &invocation("marker-other"),
        options(RunId::new(1, [4; 10]).unwrap()),
        &cleanup,
        &mut Strict,
    )
    .unwrap();
    let ticket = owner
        .intend_process(EffectSpec {
            target: other.fence().clone(),
            kind: KIND.into(),
            payload: serde_json::Value::Null,
            settlement: Settlement::Release(serde_json::Value::Null),
            required: true,
        })
        .unwrap();
    let result = owner.mark_workspace_partial_fork(&ticket);
    let effect = owner.effects().unwrap().pop().unwrap();
    assert!(result.is_err(), "a different live target must be refused");
    assert_eq!(effect.state, EffectState::Intended);
    assert!(effect.receipt.is_none());
}

#[test]
fn discard_receipt_is_not_accepted_by_the_legacy_reader() {
    let record = ProcessRecord {
        process: ProcessReceipt {
            identity: fixture_identity(std::process::id()),
            pgid: std::process::id(),
            nonce: "test".into(),
            grace_millis: 10,
        },
        anchor: None,
    };
    let encoded = serde_json::to_value(StoredProcessRecord::Discard { discard_v1: record })
        .expect("encode discard receipt");
    assert!(serde_json::from_value::<ProcessRecord>(encoded.clone()).is_err());
    assert!(matches!(
        serde_json::from_value::<StoredProcessRecord>(encoded.clone()),
        Ok(StoredProcessRecord::Discard { .. })
    ));
    let combined = serde_json::json!({"interpolation_v1": encoded, "binding": {"pending": true}});
    assert!(
        serde_json::from_value::<ProcessRecord>(combined["interpolation_v1"].clone()).is_err(),
        "the old interpolation decoder cannot flatten away Discard"
    );
    assert!(matches!(
        serde_json::from_value::<StoredProcessRecord>(combined),
        Ok(StoredProcessRecord::InterpolatedDiscard { .. })
    ));
}

#[test]
#[ignore = "requires an explicitly supplied older Effigy executable"]
fn discard_old_sentinel_refuses_before_child_exec() {
    let old_binary =
        std::env::var_os("EFFIGY_OLD_CUSTODY_BINARY").expect("name the older Effigy executable");
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut spec = inv().spec().clone();
    spec.owner = ResourceId::environment(
        CheckoutId::new(CheckoutKind::EphemeralClone, [5; 16]),
        "workspace-proof",
    )
    .unwrap();
    let invocation = ResolvedInvocation::new(spec).unwrap();
    let mut run = Run::begin(
        &cx,
        &root,
        &invocation,
        BeginOpts {
            id: id(),
            wait: crate::gate::Wait::FailFast,
            acknowledge: vec![],
            next: crate::outcome::Invocation::validated(
                vec!["effigy".into(), "container".into(), "down".into()],
                |_| true,
            )
            .unwrap(),
            custody: Some(LifecyclePlan {
                executable: Executable::capture(Path::new(&old_binary)).unwrap(),
                placement: crate::supervise::Placement::Inline,
            }),
        },
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
    .expect("old sentinel accepts the ordinary run");
    let marker = home.path().join("discard-executed");
    let result = Custody::spawn(
        &mut run,
        ProcessSpec {
            argv: vec!["/bin/sh".into(), "-c".into(), "touch \"$MARKER\"".into()],
            cwd: home.path().into(),
            env: BTreeMap::from([(
                "MARKER".into(),
                EnvValue::Plain(marker.as_os_str().to_owned()),
            )]),
            grace: Duration::from_millis(10),
            lifetime: Lifetime::Finite(Duration::from_secs(5)),
            terminal: Terminal::Discard,
            label: "workspace apply".into(),
        },
        &cx,
    );
    let refused = result.is_err();
    drop(result);
    let process_effect_recorded = run
        .effects()
        .unwrap()
        .iter()
        .any(|effect| effect.spec.kind == KIND);
    let cleanup = run.settle(
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    );
    assert!(refused, "an old sentinel accepted a discard receipt");
    assert!(
        !process_effect_recorded,
        "capability refusal must precede process intent"
    );
    assert!(
        !marker.exists(),
        "the child ran without a compatible sentinel"
    );
    assert!(cleanup.is_ok(), "cleanup failed: {cleanup:?}");
}
fn next() -> crate::outcome::Invocation {
    crate::outcome::Invocation::validated(vec!["recover".into()], |a| a == ["recover"]).unwrap()
}
fn inv() -> ResolvedInvocation {
    let task = TaskId::new(
        CheckoutId::new(CheckoutKind::EphemeralClone, [5; 16]),
        "",
        Surface::Published,
        "proof",
        None,
    )
    .unwrap();
    ResolvedInvocation::new(InvocationSpec {
        owner: task.resource(),
        task,
        route: Route::Task,
        argv: vec![],
        cwd: "".into(),
        target: ExecutionTarget::Host,
        env: BTreeMap::new(),
        gates: vec![],
        attachments: vec![],
        class: EffectClass::Mutate,
        placement: crate::ctx::Placement::Host,
        provenance: BTreeMap::new(),
    })
    .unwrap()
}
#[derive(Debug)]
struct Strict;
impl SettlementAdapter for Strict {
    fn observe(&mut self, _: &Effect, _: &CleanupContext) -> Observed<Fence> {
        panic!("unmodelled adapter observation")
    }
    fn release(&mut self, _: &Effect, _: &CleanupContext) -> Observed<()> {
        panic!("unmodelled adapter release")
    }
    fn reconcile(&mut self, _: &Effect, _: &CleanupContext) -> Observed<Reconciled> {
        panic!("unmodelled adapter reconcile")
    }
}
fn home() -> tempfile::TempDir {
    // Three characters at most: the fixture path plus a run id and `.sock`
    // must fit `sun_path`, and an Effigy run scratch root spends most of that
    // budget before the fixture name. A longer prefix fails the harness with
    // "cannot hold a ... fixture and its control socket".
    effigy_test_support::short_tempdir("kf-").unwrap()
}
fn executable_path() -> PathBuf {
    crate::fixture::custody_fixture()
}
fn executable() -> Executable {
    Executable::capture(&executable_path()).unwrap()
}
fn begin<'a>(cx: &EffectContext, root: &'a StateRoot) -> Result<Run<'a>, RunError> {
    Run::begin(
        cx,
        root,
        &inv(),
        BeginOpts {
            id: id(),
            wait: crate::gate::Wait::FailFast,
            acknowledge: vec![],
            next: next(),
            custody: Some(LifecyclePlan {
                executable: executable(),
                placement: crate::supervise::Placement::Inline,
            }),
        },
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
}
struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
/// The fixture's own hang guard, never a bound under test: the wait is driven
/// by the event it observes, and this only stops a fixture that never gets
/// there from hanging the suite. It keeps its original twelve seconds on a
/// quiet host and stretches with the measured load.
fn wait(mut yes: impl FnMut() -> bool) {
    let deadline = Instant::now() + effigy_test_support::load_scaled_guard(Duration::from_secs(12));
    while !yes() {
        assert!(Instant::now() < deadline, "proof deadline");
        std::thread::sleep(Duration::from_millis(5));
    }
}
#[test]
fn membership_row_keeps_both_vanish_stages_unproven() {
    use super::platform::{membership_row, MembershipRow};
    let pid = 42;
    let absent = || Observed::Absent(AbsenceProof::NoSuchProcess { pid });
    assert_eq!(
        membership_row(pid, absent(), || panic!("identity read after absence")).unwrap(),
        MembershipRow::Unproven(pid)
    );
    assert_eq!(
        membership_row(
            pid,
            Observed::Verified(crate::ident::ProcessState::Active, evidence()),
            || Observed::Absent(AbsenceProof::NoSuchProcess { pid })
        )
        .unwrap(),
        MembershipRow::Unproven(pid)
    );
    assert_eq!(
        membership_row(
            pid,
            Observed::Verified(crate::ident::ProcessState::Zombie, evidence()),
            || panic!("identity read after zombie")
        )
        .unwrap(),
        MembershipRow::NotLive(pid)
    );
}
/// Closure classification keeps an unresolved row out of closure, and exclusion is
/// incarnation-exact: the accounted generation is skipped, a recycled pid is a
/// member again, and a vanished row is never absence (effigy#520).
#[test]
fn group_closure_round_refuses_unresolved_rows() {
    use super::platform::{classify_round, MembershipRow as Row, RoundVerdict};
    let identity = crate::ident::process_identity(std::process::id())
        .verified()
        .cloned()
        .unwrap();
    let accounted: Vec<&crate::ident::ProcessIdentity> = vec![&identity];
    let mut member = identity.clone();
    member.pid += 1;
    let member_pid = member.pid;

    assert_eq!(
        classify_round(&[Row::Live(member.clone())], &accounted),
        RoundVerdict::Live,
        "a live member is not closure"
    );
    assert_eq!(
        classify_round(&[Row::Live(identity.clone())], &accounted),
        RoundVerdict::Empty,
        "the accounted incarnation is excluded by its generation"
    );
    assert_eq!(
        classify_round(&[Row::NotLive(member_pid)], &accounted),
        RoundVerdict::Empty,
        "a zombie is positively not live"
    );
    // The fork race: live at the state read, unreadable afterwards.
    assert_eq!(
        classify_round(&[Row::Unproven(member_pid)], &accounted),
        RoundVerdict::Unproven
    );
    assert_eq!(
        classify_round(&[Row::Unproven(identity.pid)], &accounted),
        RoundVerdict::Empty,
        "the accounted incarnation covers its own unresolved row"
    );
    // A recycled pid carries a different generation, so exclusion by number alone
    // would have hidden a member.
    let mut recycled = identity.clone();
    recycled.start = match identity.start {
        crate::ident::ProcessStartIdentity::LinuxTicks(ticks) => {
            crate::ident::ProcessStartIdentity::LinuxTicks(ticks + 1)
        }
        crate::ident::ProcessStartIdentity::MacOs {
            seconds,
            microseconds,
        } => crate::ident::ProcessStartIdentity::MacOs {
            seconds,
            microseconds: microseconds + 1,
        },
    };
    assert_eq!(
        classify_round(&[Row::Live(recycled)], &accounted),
        RoundVerdict::Live,
        "an accounted pid reused by another incarnation is not excluded"
    );
    assert_eq!(
        classify_round(
            &[Row::Live(member), Row::Unproven(member_pid + 1)],
            &accounted
        ),
        RoundVerdict::Live,
        "a live member outranks an unresolved row"
    );
}

/// Group authority comes only from a leader whose live generation matches the
/// receipt: an absent, unreadable or mismatched leader never yields a group
/// signal, and no signal reaches a process that is not in the recorded group
/// (effigy#520). Deterministic: the process table is the injected fake.
#[test]
fn recovery_never_group_signals_without_a_verified_live_leader() {
    #[derive(Debug)]
    struct Table {
        leader: Observed<ProcessIdentity>,
        members: Vec<Member>,
        signals: Vec<SignalDelivered>,
    }
    impl ProcessTable for Table {
        fn leader(&mut self, _: &ProcessReceipt) -> Observed<ProcessIdentity> {
            self.leader.clone()
        }
        fn members(&mut self, _: u32) -> Observed<Vec<Member>> {
            Observed::Verified(self.members.clone(), evidence())
        }
        fn present(&mut self, _: &ProcessIdentity) -> Observed<bool> {
            Observed::Verified(true, evidence())
        }
        fn signal_leader(&mut self, r: &ProcessReceipt, s: i32) -> Observed<SignalDelivered> {
            let sent = SignalDelivered {
                pid: r.pgid,
                group: true,
                signal: s,
            };
            self.signals.push(sent.clone());
            self.members.clear();
            // The signal retired the leader: the next observation sees it gone,
            // so the loop reaches closure instead of signalling again.
            self.leader = Observed::Absent(AbsenceProof::NoSuchProcess {
                pid: r.identity.pid,
            });
            Observed::Verified(sent, evidence())
        }
        fn signal_member(
            &mut self,
            m: &Member,
            _: &ProcessReceipt,
            s: i32,
        ) -> Observed<SignalDelivered> {
            let sent = SignalDelivered {
                pid: m.identity.pid,
                group: false,
                signal: s,
            };
            self.signals.push(sent.clone());
            Observed::Verified(sent, evidence())
        }
    }
    let identity = crate::ident::process_identity(std::process::id())
        .verified()
        .cloned()
        .unwrap();
    // A process outside the group whose pid sits where a recycled number would.
    let unrelated = identity.pid + 1;
    let receipt = ProcessReceipt {
        pgid: identity.pid,
        identity: identity.clone(),
        nonce: "run:effect".into(),
        grace_millis: 0,
    };
    let member = Member {
        identity: {
            let mut other = identity.clone();
            other.pid += 2;
            other
        },
        nonce: Observed::Verified("run:effect".into(), evidence()),
    };
    // Each case runs against the injected table; the table records every signal,
    // so "no foreign signal" is an assertion about the record, not a hope.
    let run = |label: &str, leader: Observed<ProcessIdentity>| {
        // A fresh bounded cleanup per case: one spent budget must never stand in
        // for an observation in the next case. The length is the fixture's own
        // guard, not a bound any case asserts, so it keeps its original floor and
        // stretches with the host's measured load.
        let cleanup = cx()
            .operation()
            .cleanup(effigy_test_support::load_scaled_guard(
                Duration::from_millis(80),
            ))
            .unwrap();
        let mut table = Table {
            leader,
            members: vec![member.clone()],
            signals: Vec::new(),
        };
        let result = platform::recover_with(&mut table, &receipt, &cleanup, &mut || false);
        let group_signals: Vec<_> = table.signals.iter().filter(|s| s.group).collect();
        assert!(
            table.signals.iter().all(|signal| signal.pid != unrelated),
            "{label}: a process outside the group was signalled: {:?}",
            table.signals
        );
        (result, group_signals.len())
    };

    // Leader absent, no anchor: no group signal, and closure is never claimed.
    let (result, group_signals) = run(
        "leader absent",
        Observed::Absent(AbsenceProof::NoSuchProcess { pid: identity.pid }),
    );
    assert_eq!(group_signals, 0, "leader absent: {result:?}");
    assert!(
        !matches!(result, Observed::Verified(..)),
        "leader absent: closure must not be claimed without leader evidence"
    );

    // Leader unreadable: no group signal, fail closed.
    let (result, group_signals) = run(
        "leader unreadable",
        Observed::Unknown(unknown("process table unreadable")),
    );
    assert_eq!(group_signals, 0, "leader unreadable: {result:?}");
    assert!(matches!(result, Observed::Unknown(_)), "{result:?}");

    // Leader replaced by another generation: no group signal.
    let replaced = {
        let mut other = identity.clone();
        other.pid += 3;
        Observed::Verified(other, evidence())
    };
    let (result, group_signals) = run("leader replaced", replaced);
    assert_eq!(group_signals, 0, "leader replaced: {result:?}");
    assert!(
        !matches!(result, Observed::Verified(..)),
        "leader replaced: closure must not be claimed"
    );

    // Leader live with the recorded generation: group authority, one member
    // inventory retires the group and closure is reported.
    let (result, group_signals) = run(
        "leader verified",
        Observed::Verified(identity.clone(), evidence()),
    );
    assert!(group_signals >= 1, "leader verified: {result:?}");
    assert!(
        matches!(result, Observed::Verified(..) | Observed::Absent(_)),
        "leader verified: {result:?}"
    );
}

#[test]
fn recovery_foreign_reused_group_unknown_and_nonce_evidence_oracle() {
    #[derive(Debug)]
    struct Fake {
        leader: Observed<ProcessIdentity>,
        members: Vec<Member>,
        signals: Vec<SignalDelivered>,
        race: bool,
        vanished_on_cont: bool,
        /// A member without the nonce that the re-inventory no longer lists.
        vanished: bool,
    }
    impl ProcessTable for Fake {
        fn leader(&mut self, _: &ProcessReceipt) -> Observed<ProcessIdentity> {
            self.leader.clone()
        }
        fn members(&mut self, _: u32) -> Observed<Vec<Member>> {
            Observed::Verified(self.members.clone(), evidence())
        }
        fn present(&mut self, identity: &ProcessIdentity) -> Observed<bool> {
            if !self.vanished {
                return Observed::Verified(true, evidence());
            }
            self.members.retain(|other| other.identity != *identity);
            Observed::Verified(false, evidence())
        }
        fn signal_leader(&mut self, r: &ProcessReceipt, s: i32) -> Observed<SignalDelivered> {
            if self.vanished_on_cont && s == libc::SIGCONT {
                return Observed::Absent(AbsenceProof::NoSuchProcess {
                    pid: r.identity.pid,
                });
            }
            if self.race {
                return Observed::Unknown(unknown("identity changed before signal"));
            }
            let sent = SignalDelivered {
                pid: r.pgid,
                group: true,
                signal: s,
            };
            self.signals.push(sent.clone());
            self.members.clear();
            Observed::Verified(sent, evidence())
        }
        fn signal_member(
            &mut self,
            m: &Member,
            _: &ProcessReceipt,
            s: i32,
        ) -> Observed<SignalDelivered> {
            let sent = SignalDelivered {
                pid: m.identity.pid,
                group: false,
                signal: s,
            };
            self.signals.push(sent.clone());
            self.members.retain(|other| other.identity != m.identity);
            Observed::Verified(sent, evidence())
        }
    }
    let identity = crate::ident::process_identity(std::process::id())
        .verified()
        .cloned()
        .unwrap();
    let r = ProcessReceipt {
        pgid: identity.pid,
        identity: identity.clone(),
        nonce: "run:effect".into(),
        grace_millis: 0,
    };
    for case in 0..7 {
        // Each case mints its own cleanup budget: a shared one would let an
        // earlier case's descent decide a later case's outcome. The floor is the
        // original second, stretched by the host's measured load.
        let cleanup = cx()
            .operation()
            .cleanup(effigy_test_support::load_scaled_guard(Duration::from_secs(
                1,
            )))
            .unwrap();
        let mut own = identity.clone();
        own.pid += 1;
        let mut foreign = identity.clone();
        foreign.pid += 2;
        let members = match case {
            0 | 3 | 6 => vec![Member {
                identity: foreign,
                nonce: Observed::Unknown(unknown("foreign or cleared environment")),
            }],
            1 => vec![Member {
                identity: own,
                nonce: Observed::Verified(r.nonce.clone(), evidence()),
            }],
            2 => vec![
                Member {
                    identity: own,
                    nonce: Observed::Verified(r.nonce.clone(), evidence()),
                },
                Member {
                    identity: foreign,
                    nonce: Observed::Unknown(unknown("foreign")),
                },
            ],
            _ => vec![],
        };
        let mut fake = Fake {
            leader: if (4..=5).contains(&case) {
                Observed::Verified(identity.clone(), evidence())
            } else {
                Observed::Absent(AbsenceProof::NoSuchProcess { pid: r.pgid })
            },
            members,
            signals: vec![],
            race: case == 4,
            vanished_on_cont: case == 5,
            // Case 6 is the inventory/evidence race: the member without the
            // nonce has left the group, so the re-inventory no longer lists
            // it and recovery closes instead of reporting residue.
            vanished: case == 6,
        };
        let result = platform::recover_with(&mut fake, &r, &cleanup, &mut || false);
        if case == 5 {
            assert!(matches!(result, Observed::Verified(..)));
            assert_eq!(fake.signals.len(), 1);
            assert_eq!(fake.signals[0].signal, libc::SIGKILL);
        } else if case == 6 {
            assert!(
                matches!(result, Observed::Verified(..)),
                "a vanished member is not residue: {result:?}"
            );
            assert!(
                fake.signals.is_empty(),
                "nothing to signal: {:?}",
                fake.signals
            );
        } else if case == 1 {
            assert!(matches!(result, Observed::Verified(..)));
            assert!(fake
                .signals
                .iter()
                .all(|s| !s.group && s.pid == identity.pid + 1));
        } else {
            assert!(matches!(result, Observed::Unknown(_)));
            assert!(fake
                .signals
                .iter()
                .all(|s| !s.group && s.pid == identity.pid + 1));
        }
    }
}
#[test]
fn redaction_never_exposes_prefixes_or_debug_bytes() {
    let mut r = Redactor::new(vec![b"abcdef".to_vec(), b"abcd".to_vec()]);
    assert!(r.push(b"abc", false).is_empty());
    assert!(!format!("{r:?}").contains("abc"));
    let mut clean = r.push(b"def!abcd", false);
    clean.extend(r.push(&[], true));
    assert_eq!(clean, b"[REDACTED]![REDACTED]");
}
#[cfg(feature = "fault-injection")]
#[test]
fn fault_child() {
    let Some(home) = std::env::var_os("EFFIGY_KERNEL_CUSTODY_FAULT_HOME") else {
        return;
    };
    use crate::fault::{Fault, Point};
    let point = match std::env::var("EFFIGY_KERNEL_CUSTODY_FAULT_POINT")
        .unwrap()
        .as_str()
    {
        "anchor-spawn" => Point::AnchorSpawn,
        "anchor-record" => Point::AnchorRecord,
        "anchor-stop" => Point::AnchorStop,
        "anchor-stopped" => Point::AnchorStopped,
        "fork" => Point::SpawnFork,
        "record" => Point::SpawnBeforeRecord,
        "go" => Point::SpawnBeforeGo,
        "after" => Point::SpawnAfterGo,
        "reg-before" => Point::LifecycleBefore,
        "reg-commit" => Point::LifecycleCommit,
        "reg-after" => Point::LifecycleAfter,
        "socket" => Point::SocketBind,
        // Bound but unrecorded: the receipt is the socket's first `applied`.
        "socket-receipt" => Point::AppliedBefore,
        _ => panic!("unmodelled point"),
    };
    let fault = if std::env::var("EFFIGY_KERNEL_CUSTODY_FAULT_KIND").unwrap() == "kill" {
        Fault::Kill
    } else {
        Fault::Enospc
    };
    crate::fault::arm_point(point, fault);
    let cx = cx();
    let root = StateRoot::effects(&cx, Path::new(&home)).unwrap();
    let mut diagnostic = String::new();
    match begin(&cx, &root) {
        Ok(mut run) => {
            if matches!(point, Point::SocketBind | Point::AppliedBefore) {
                diagnostic = format!("socket: {:?}", run.control_socket());
            } else {
                let process = ProcessSpec {
                    argv: vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        "printf started > workload-started; /bin/sleep 30".into(),
                    ],
                    cwd: home.into(),
                    env: BTreeMap::new(),
                    grace: Duration::from_millis(10),
                    lifetime: Lifetime::Finite(Duration::from_secs(30)),
                    terminal: Terminal::None,
                    label: "fault".into(),
                };
                let spawned = Custody::spawn(&mut run, process, &cx);
                if matches!(point, Point::AnchorStop | Point::AnchorStopped) {
                    if let Ok(process) = &spawned {
                        let anchor = lock(&process.core).anchor.clone().expect("owned anchor");
                        assert_eq!(
                            crate::ident::process_identity(anchor.pid).verified(),
                            Some(&anchor)
                        );
                        // The workload is still live. Stop this exact owned anchor
                        // so its normal auto-retirement cannot skip the fault cell.
                        assert!(Command::new("/bin/kill")
                            .arg("-STOP")
                            .arg(anchor.pid.to_string())
                            .status()
                            .unwrap()
                            .success());
                    }
                }
                diagnostic = format!("spawn: {:?}", spawned.map(|_| ()));
            }
            let settlement = run.settle(
                &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
                &mut Strict,
            );
            diagnostic.push_str(&format!("; settlement: {settlement:?}"));
        }
        Err(error) => diagnostic.push_str(&format!("admission: {error}")),
    }
    assert!(
        crate::fault::fired(),
        "{point:?}/{fault:?} was not crossed: {diagnostic}"
    );
}
#[cfg(feature = "fault-injection")]
#[test]
fn fault_matrix_registration_spawn_and_socket_kill_enospc() {
    use std::os::unix::process::ExitStatusExt;
    // The foreign fixture must outlive this whole matrix, not race it: a
    // fixed 60s made its natural exit look like a signal. Teardown kills it.
    let mut foreign = OwnedChild(
        Command::new("/bin/sleep")
            .arg("3600")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    for point in [
        "anchor-spawn",
        "anchor-record",
        "anchor-stop",
        "anchor-stopped",
        "fork",
        "record",
        "go",
        "after",
        "reg-before",
        "reg-commit",
        "reg-after",
        "socket",
        "socket-receipt",
    ] {
        for fault in ["kill", "enospc"] {
            let home = home();
            let terminal = effigy_ui::steps::suspend_terminal();
            let mut child = OwnedChild(
                Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "custody::tests::fault_child", "--nocapture"])
                    .env("EFFIGY_KERNEL_CUSTODY_FAULT_HOME", home.path())
                    .env("EFFIGY_KERNEL_CUSTODY_FAULT_POINT", point)
                    .env("EFFIGY_KERNEL_CUSTODY_FAULT_KIND", fault)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(terminal.inherit_stdio())
                    .spawn()
                    .unwrap(),
            );
            let mut exit = None;
            wait(|| {
                exit = child.0.try_wait().unwrap();
                exit.is_some()
            });
            drop(terminal);
            if fault == "kill" {
                assert_eq!(
                    exit.unwrap().signal(),
                    Some(libc::SIGKILL),
                    "{point}/{fault}: child did not reach its kill boundary"
                );
            } else {
                assert!(exit.unwrap().success());
            }
            let cx = cx();
            let root = StateRoot::effects(&cx, home.path()).unwrap();
            let cleanup = cx.operation().cleanup(Duration::from_secs(5)).unwrap();
            wait(|| {
                match settle_interrupted(
                    &cx,
                    &root,
                    &inv().spec().owner,
                    id(),
                    next(),
                    &cleanup,
                    &mut Strict,
                ) {
                    Ok(out) => {
                        assert_eq!(
                            out.cleanup(),
                            crate::outcome::CleanupOutcome::Complete,
                            "{point}/{fault}: {out:?}"
                        );
                        true
                    }
                    Err(RunError::Gate(crate::gate::GateError::Busy { .. })) => false,
                    Err(e) => panic!("{point}/{fault}: {e}"),
                }
            });
            let store = crate::store::Store::open(&cx, &root).unwrap();
            let (owner, sentinel): (Option<String>, Option<String>) = store
                .conn()
                .query_row(
                    "SELECT owner_identity,sentinel_identity FROM runs WHERE run_id=?1",
                    [id().to_string()],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            assert_eq!(
                owner.is_some(),
                sentinel.is_some(),
                "registration partial at {point}/{fault}"
            );
            if point.starts_with("socket") {
                assert!(
                    !root.path().join(format!("sock/{}.sock", id())).exists(),
                    "{point}/{fault}: the run's socket outlived its close"
                );
                let result = status(
                    &cx.operation().observe().unwrap(),
                    &root,
                    crate::store::Store::read(&cx.operation().observe().unwrap(), &root)
                        .verified()
                        .unwrap(),
                    id(),
                    next(),
                );
                assert!(matches!(
                    result,
                    Observed::Verified(
                        RunStatus::Closed {
                            workload: crate::outcome::WorkloadOutcome::NotStarted,
                            complete: true,
                            ..
                        },
                        _
                    )
                ));
            }
            if [
                "anchor-spawn",
                "anchor-record",
                "fork",
                "record",
                "go",
                "socket",
                "socket-receipt",
                "reg-before",
                "reg-commit",
                "reg-after",
            ]
            .contains(&point)
            {
                assert!(!home.path().join("workload-started").exists());
            }
            assert!(
                foreign.0.try_wait().unwrap().is_none(),
                "foreign fixture was signalled"
            );
        }
    }
}
#[test]
fn journal_writes_are_owned_by_run_not_supervision_or_custody() {
    for source in [
        include_str!("../supervise.rs"),
        include_str!("../custody.rs"),
        include_str!("platform.rs"),
        include_str!("spawn.rs"),
    ] {
        for forbidden in [
            "UPDATE runs",
            "INSERT INTO runs",
            "UPDATE events",
            "INSERT INTO events",
        ] {
            assert!(!source.contains(forbidden));
        }
    }
}

#[test]
#[ignore = "requires verified discard helper capability"]
fn discard_child_output_never_reaches_capture() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let mut child = Custody::spawn(
        &mut run,
        ProcessSpec {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '%s' \"$TOKEN\"; printf '%s' \"$TOKEN\" >&2".into(),
            ],
            cwd: home.path().into(),
            env: BTreeMap::from([(
                "TOKEN".into(),
                EnvValue::Plain("private-discard-test".into()),
            )]),
            grace: Duration::from_millis(10),
            lifetime: Lifetime::Finite(Duration::from_secs(5)),
            terminal: Terminal::Discard,
            label: "workspace apply".into(),
        },
        &cx,
    )
    .unwrap();
    let exit = child.wait(cx.operation());
    let report = child.stop(&cx.operation().cleanup(Duration::from_secs(5)).unwrap());
    run.settle(
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
    .unwrap();
    assert_eq!(exit.verified(), Some(&Exit { code: 0 }));
    assert!(report.group.verified().is_some(), "{report:?}");
    assert!(child.tail().is_empty());
    fn assert_absent(dir: &Path) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                assert_absent(&entry.path());
            } else if kind.is_file() {
                let bytes = std::fs::read(entry.path()).unwrap();
                assert!(!bytes
                    .windows(b"private-discard-test".len())
                    .any(|part| { part == b"private-discard-test" }));
            }
        }
    }
    assert_absent(home.path());
}

#[test]
fn kernel_nonce_is_observed_from_real_spawn_environment() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let mut child = Custody::spawn(
        &mut run,
        ProcessSpec {
            argv: vec![
                std::env::var_os("EFFIGY_KERNEL_CUSTODY_FIXTURE").expect("fixture"),
                "nonce-workload".into(),
            ],
            cwd: home.path().into(),
            env: BTreeMap::new(),
            grace: Duration::from_millis(10),
            lifetime: Lifetime::Finite(Duration::from_secs(5)),
            terminal: Terminal::None,
            label: "nonce".into(),
        },
        &cx,
    )
    .unwrap();
    let receipt = child.identity();
    let seen = platform::read_nonce(receipt.identity.pid);
    let report = child.stop(&cx.operation().cleanup(Duration::from_secs(5)).unwrap());
    run.settle(
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
    .unwrap();
    assert_eq!(
        seen.verified(),
        Some(&receipt.nonce),
        "{seen:?}; {report:?}"
    );
}

#[test]
fn styled_pty_eof_preserves_safe_colour_and_completes_capture() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let mut child = Custody::spawn(
        &mut run,
        ProcessSpec {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '\\033[32mcolour\\033[0m\\n'; printf '%s\\n' \"$TOKEN\"".into(),
            ],
            cwd: home.path().into(),
            env: BTreeMap::from([(
                "TOKEN".into(),
                EnvValue::Secret(SecretValue::new(b"pty-capture-private".to_vec()).unwrap()),
            )]),
            grace: Duration::from_millis(10),
            lifetime: Lifetime::Finite(Duration::from_secs(5)),
            terminal: Terminal::Styled { pty: true },
            label: "styled PTY".into(),
        },
        &cx,
    )
    .unwrap();
    let exit = child.wait(cx.operation());
    let report = child.stop(&cx.operation().cleanup(Duration::from_secs(5)).unwrap());
    run.settle(
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
    .unwrap();
    assert_eq!(exit.verified(), Some(&Exit { code: 0 }));
    assert_eq!(report.capture, CaptureState::Complete, "{report:?}");
    assert_eq!(child.tail(), b"colour\n[REDACTED]\n");
    let styles = child.take_styled_output();
    assert!(!styles.truncated);
    assert!(styles
        .chunks
        .iter()
        .flat_map(|chunk| &chunk.spans)
        .any(|span| span.text.contains("colour") && span.style != Default::default()));
    assert!(styles
        .chunks
        .iter()
        .flat_map(|chunk| &chunk.spans)
        .filter(|span| span.text.contains("REDACTED"))
        .all(|span| span.style == Default::default()));
}

#[test]
fn styled_capture_replacement_exhaustion_does_not_stop_the_workload() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let secret = (0x20u8..=0x7e).collect::<Vec<_>>();
    let mut child = Custody::spawn(
        &mut run,
        ProcessSpec {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf 'safe setup output\\n'; exit 0".into(),
            ],
            cwd: home.path().into(),
            env: BTreeMap::from([(
                "TOKEN".into(),
                EnvValue::Secret(SecretValue::new(secret).unwrap()),
            )]),
            grace: Duration::from_millis(10),
            lifetime: Lifetime::Finite(Duration::from_secs(5)),
            terminal: Terminal::Styled { pty: false },
            label: "capture disabled".into(),
        },
        &cx,
    )
    .unwrap();
    let exit = child.wait(cx.operation());
    let report = child.stop(&cx.operation().cleanup(Duration::from_secs(5)).unwrap());
    run.settle(
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
    .unwrap();
    assert_eq!(exit.verified(), Some(&Exit { code: 0 }));
    assert!(matches!(report.capture, CaptureState::Truncated(_)));
    assert!(child.tail().is_empty() && child.take_output().is_empty());
}

fn host_invocation() -> ResolvedInvocation {
    let mut spec = inv().spec().clone();
    spec.owner = ResourceId::host_process(
        CheckoutId::new(CheckoutKind::EphemeralClone, [5; 16]),
        "web",
        "dev",
        "app",
    )
    .unwrap();
    ResolvedInvocation::new(spec).unwrap()
}
fn host_options(n: u8) -> BeginOpts {
    BeginOpts {
        id: RunId::new(1, [n; 10]).unwrap(),
        wait: crate::gate::Wait::FailFast,
        acknowledge: vec![],
        next: next(),
        custody: Some(LifecyclePlan {
            executable: executable(),
            placement: crate::supervise::Placement::Inline,
        }),
    }
}

/// Recovering an unfinished append needs the owner gate, so a live owner's
/// append is out of reach until that owner has settled.
#[test]
fn merged_log_recovery_waits_for_the_live_owner_to_settle() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let invocation = host_invocation();
    let cleanup = || cx.operation().cleanup(Duration::from_secs(5)).unwrap();
    let begin = |n| {
        Run::begin(
            &cx,
            &root,
            &invocation,
            host_options(n),
            &cleanup(),
            &mut Strict,
        )
    };
    let path = home.path().join("app.log");
    let mut owner = begin(21).unwrap();
    let mut log = MergedLog::prepare(&mut owner, &path).unwrap();
    log.append(b"before\n").unwrap();
    assert!(log.recovered().is_none());
    // Leave the append exactly where a crash would: pending record, no commit.
    let ready = std::fs::read_dir(home.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|entry| entry.to_string_lossy().ends_with(".host-log-ready"))
        .unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&ready).unwrap()).unwrap();
    let mut pending = ready.into_os_string();
    pending.push(".pending");
    effigy_test_support::write_private(
        Path::new(&pending),
        &serde_json::to_vec(&serde_json::json!({
            "version": 1, "identity": record["canonical"], "committed": 7,
        }))
        .unwrap(),
    )
    .unwrap();
    use std::io::Write;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"in flight\n")
        .unwrap();

    assert!(begin(22).is_err());
    assert!(Path::new(&pending).exists());
    assert_eq!(std::fs::read(&path).unwrap(), b"before\nin flight\n");

    drop(log);
    owner
        .finish(crate::outcome::WorkloadOutcome::Succeeded)
        .unwrap();
    owner.settle(&cleanup(), &mut Strict).unwrap();
    let mut successor = begin(23).unwrap();
    let log = MergedLog::prepare(&mut successor, &path).unwrap();
    let recovered = log.recovered().unwrap();
    assert_eq!(recovered.committed, 7);
    let (name, _) = recovered.retained.as_ref().unwrap();
    assert_eq!(
        std::fs::read(home.path().join(name)).unwrap(),
        b"in flight\n"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"before\n");
    assert!(!Path::new(&pending).exists());
    successor
        .finish(crate::outcome::WorkloadOutcome::Succeeded)
        .unwrap();
    successor.settle(&cleanup(), &mut Strict).unwrap();
}

#[test]
fn legacy_cutover_waits_for_the_existing_host_owner_gate() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let invocation = host_invocation();
    let options = host_options;
    // Every phase mints its own cleanup budget, the way a caller minting one
    // per operation does. Sharing one 5s clock across blocked begin, the
    // predecessor's finish and settle, and the replacement's begin and settle
    // made the last phase report an expired budget instead of a closure.
    let cleanup = || cx.operation().cleanup(Duration::from_secs(5)).unwrap();
    let mut prior = Run::begin(
        &cx,
        &root,
        &invocation,
        options(11),
        &cleanup(),
        &mut Strict,
    )
    .unwrap();
    let path = home.path().join("app.log");
    let raw = b"\x1b[31mlegacy-owner-secret\n";
    effigy_test_support::write_private(&path, raw).unwrap();
    assert!(Run::begin(
        &cx,
        &root,
        &invocation,
        options(12),
        &cleanup(),
        &mut Strict
    )
    .is_err());
    assert_eq!(std::fs::read(&path).unwrap(), raw);
    assert!(MergedLog::identity(&path).is_err());
    prior
        .finish(crate::outcome::WorkloadOutcome::Succeeded)
        .unwrap();
    prior.settle(&cleanup(), &mut Strict).unwrap();
    let mut replacement = Run::begin(
        &cx,
        &root,
        &invocation,
        options(13),
        &cleanup(),
        &mut Strict,
    )
    .unwrap();
    // The old writer's bytes are never converted automatically: the operator
    // moves them aside once, and a fresh admitted run opens the path.
    assert!(MergedLog::prepare(&mut replacement, &path).is_err());
    std::fs::rename(&path, home.path().join("app.log.legacy")).unwrap();
    replacement
        .interrupt(&cleanup(), crate::outcome::WorkloadOutcome::NotStarted)
        .unwrap();
    replacement.settle(&cleanup(), &mut Strict).unwrap();
    let mut restarted = Run::begin(
        &cx,
        &root,
        &invocation,
        options(14),
        &cleanup(),
        &mut Strict,
    )
    .unwrap();
    let _log = MergedLog::prepare(&mut restarted, &path).unwrap();
    assert!(std::fs::read(&path).unwrap().is_empty());
    assert!(MergedLog::identity(&path).is_ok());
    assert_eq!(
        std::fs::read(home.path().join("app.log.legacy")).unwrap(),
        raw
    );
    restarted
        .finish(crate::outcome::WorkloadOutcome::Succeeded)
        .unwrap();
    restarted.settle(&cleanup(), &mut Strict).unwrap();
}

/// A stop never inherits the budget its caller minted earlier. A supervisor
/// mints its cleanup budget when its run begins, so a workload that outlives
/// that budget would otherwise be reported as "group closure unverified" with
/// an expired budget standing in for the observation, and it was never killed
/// (effigy#357).
#[test]
fn a_stop_after_a_spent_budget_still_escalates_and_verifies_closure() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let mut child = Custody::spawn(
        &mut run,
        ProcessSpec {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "trap '' TERM; exec /bin/sleep 120".into(),
            ],
            cwd: home.path().into(),
            env: BTreeMap::new(),
            grace: Duration::from_millis(100),
            lifetime: Lifetime::Open(OpenReason::DevServer),
            terminal: Terminal::None,
            label: "spent budget stop".into(),
        },
        &cx,
    )
    .unwrap();
    // The caller's budget is minted before the stop begins and is gone by the
    // time it does, which is the shape a long-lived supervisor has.
    let spent = cx.operation().cleanup(Duration::from_millis(10)).unwrap();
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        spent.operation().check("proof").is_err(),
        "the fixture budget must be spent before the stop"
    );
    let report = child.stop(&spent);
    assert!(
        matches!(report.group, Observed::Verified(..) | Observed::Absent(_)),
        "a spent budget is not an observation of the group: {report:?}"
    );
    assert!(
        report
            .signals
            .iter()
            .any(|sent| sent.signal == libc::SIGKILL),
        "the member that ignored SIGTERM is killed after the grace: {report:?}"
    );
    assert!(report.residue.is_empty(), "{report:?}");
    assert!(
        report.leader.verified().is_some(),
        "the closed group reaps its leader: {report:?}"
    );
    run.settle(
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
    .unwrap();
}

#[test]
fn log_enospc_keeps_redacted_ring_and_success_outcome() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let mut child = Custody::spawn(
        &mut run,
        ProcessSpec {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf '%s' \"$TOKEN\"".into(),
            ],
            cwd: home.path().into(),
            env: BTreeMap::from([(
                "TOKEN".into(),
                EnvValue::Secret(SecretValue::new(b"token-test999".to_vec()).unwrap()),
            )]),
            grace: Duration::from_millis(20),
            lifetime: Lifetime::Finite(Duration::from_secs(5)),
            terminal: Terminal::None,
            label: "capture proof".into(),
        },
        &cx,
    )
    .unwrap();
    crate::fault::arm_point(
        crate::fault::Point::CaptureWrite,
        crate::fault::Fault::Enospc,
    );
    let exit = *child.wait(cx.operation()).verified().unwrap();
    crate::fault::arm(None);
    child.complete(&mut run, exit).unwrap();
    run.finish(crate::outcome::WorkloadOutcome::Succeeded)
        .unwrap();
    let report = child.stop(&cx.operation().cleanup(Duration::from_secs(5)).unwrap());
    assert!(matches!(report.capture, CaptureState::Truncated(_)));
    assert_eq!(child.tail(), b"[REDACTED]");
    let outcome = run
        .settle(
            &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
            &mut Strict,
        )
        .unwrap();
    assert_eq!(
        outcome.workload(),
        &crate::outcome::WorkloadOutcome::Succeeded
    );
    assert_eq!(outcome.cleanup(), crate::outcome::CleanupOutcome::Complete);
}

#[test]
fn replacement_cannot_reconstruct_or_itself_contain_a_secret() {
    for (secrets, input) in [
        (vec![b"R".to_vec()], b"R".to_vec()),
        (vec![b"[REDACTED]".to_vec()], b"[REDACTED]".to_vec()),
        (vec![b"ab[".to_vec(), b"X".to_vec()], b"abX".to_vec()),
    ] {
        let mut redactor = Redactor::new(secrets.clone());
        let mut output = Vec::new();
        for byte in input {
            output.extend(redactor.push(&[byte], false));
        }
        output.extend(redactor.push(&[], true));
        for secret in secrets {
            assert!(!output.windows(secret.len()).any(|w| w == secret));
        }
    }
}

fn fixture_identity(pid: u32) -> ProcessIdentity {
    crate::ident::process_identity(pid)
        .verified()
        .unwrap()
        .clone()
}
// Even a failed assertion retires only the generations this proof launched.
struct AnchorFixture(Vec<ProcessIdentity>);
impl Drop for AnchorFixture {
    fn drop(&mut self) {
        for identity in &self.0 {
            if platform::generation(identity).verified().is_some() {
                platform::numeric(identity.pid, false, libc::SIGKILL);
            }
            let _ = spawn::reap(identity.pid);
        }
    }
}

#[test]
fn anchor_recovery_reaped_nonce_free_descendant_and_lost_anchor() {
    for (terminal, mode) in [
        (Terminal::None, 0),
        (Terminal::Pty, 0),
        (Terminal::None, 1),
        (Terminal::None, 2),
        (Terminal::None, 3), // controlled natural retirement before recovery
    ] {
        eprintln!("anchor recovery terminal={terminal:?} mode={mode} starting");
        let home = home();
        let cx = cx();
        let spec = ProcessSpec {
            // The PID file is published by rename: `echo > file` creates the
            // name before the bytes, and a reader that waits only for the name
            // can see an empty file under load (fixture hygiene: observe the
            // bytes, not the name).
            argv: vec!["/bin/sh".into(), "-c".into(), "trap '' HUP; /usr/bin/env -i /bin/sh -c 'trap \"\" HUP; trap \"printf signal > signalled\" TERM CONT; echo $$ > descendant.tmp; mv descendant.tmp descendant; while :; do if [ -f check ]; then : > checked; fi; /bin/sleep 0.05; done' & while [ ! -f descendant ]; do /bin/sleep 0.05; done".into()],
            cwd: home.path().into(), env: BTreeMap::new(),
            grace: Duration::from_millis(10), lifetime: Lifetime::Finite(Duration::from_secs(60)), terminal, label: "anchor proof".into(),
        };
        let image = crate::supervise::anchor::Image::prepare(&executable()).unwrap();
        let mut child =
            spawn::Blocked::fork(&spec, "anchor-proof", cx.operation(), &image, None, None)
                .unwrap();
        let anchor = fixture_identity(child.anchor.unwrap());
        let r = ProcessReceipt {
            identity: fixture_identity(child.pid),
            pgid: child.pid,
            nonce: "anchor-proof".into(),
            grace_millis: 10,
        };
        let mut fixture = AnchorFixture(vec![r.identity.clone(), anchor.clone()]);
        child.go().unwrap();
        child.executed(cx.operation()).unwrap();
        wait(|| spawn::reap(child.pid).unwrap().is_some());
        let pid: u32 = std::fs::read_to_string(home.path().join("descendant"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let descendant = fixture_identity(pid);
        fixture.0.push(descendant.clone());
        assert_ne!(platform::read_nonce(pid).verified(), Some(&r.nonce));
        if mode == 0 {
            // Recovery needs continuity until its own positive closure round.
            // An independently retiring anchor need not share that round (#520).
            // Pin only our verified generation; recovery excludes the anchor
            // from both TERM and CONT and stops it last after workload closure.
            assert!(anchor::verified(&r, &anchor));
            // SAFETY: full verification above established this positive,
            // range-checked owned generation. This test alone needs STOP;
            // custody's production numeric helper deliberately rejects it.
            assert_eq!(unsafe { libc::kill(anchor.pid as i32, libc::SIGSTOP) }, 0);
            wait(|| {
                matches!(
                    crate::ident::process_state(anchor.pid),
                    Observed::Verified(crate::ident::ProcessState::Stopped, _)
                )
            });
            assert!(anchor::verified(&r, &anchor));
        }
        if mode == 3 {
            // Real ordering control: once the last workload retires, the anchor
            // can retire without the recovering observer having proved closure.
            // This demonstrates the old fixture's premise, not the historical
            // failed cell or the row its discarded closure detail would name.
            assert!(anchor::verified(&r, &anchor));
            assert!(platform::group_pids(r.pgid).unwrap().contains(&anchor.pid));
            let anchor_state = crate::ident::process_state(anchor.pid);
            assert!(matches!(
                anchor_state,
                Observed::Verified(crate::ident::ProcessState::Active, _)
            ));
            assert!(platform::generation(&descendant).verified().is_some());
            platform::numeric(pid, false, libc::SIGKILL);
            wait(|| matches!(platform::generation(&anchor), Observed::Absent(_)));
            // Split the actual membership reads across that owned retirement:
            // an observer that listed the anchor cannot exclude its vanished row.
            let row = platform::membership_row(anchor.pid, anchor_state, || {
                crate::ident::process_identity(anchor.pid)
            })
            .unwrap();
            assert!(matches!(row, platform::MembershipRow::Unproven(pid) if pid == anchor.pid));
            assert_eq!(
                platform::classify_round(&[row], &[]),
                platform::RoundVerdict::Unproven
            );
            let sent = anchor::signal(&r, &anchor, libc::SIGTERM);
            eprintln!("anchor recovery terminal={terminal:?} mode={mode} retired signal={sent:?}");
            assert!(
                matches!(sent, Observed::Unknown(UnknownReason::Inconsistent(ref reason))
                if reason == "unproven group closure; anchor=generation:absent")
            );
        }
        if mode == 1 {
            // SAFETY: exact recorded fixture identity, checked immediately.
            assert!(platform::generation(&anchor).verified().is_some());
            platform::numeric(anchor.pid, false, libc::SIGKILL);
            wait(|| {
                !matches!(
                    crate::ident::process_state(anchor.pid),
                    Observed::Verified(
                        crate::ident::ProcessState::Active | crate::ident::ProcessState::Stopped,
                        _
                    )
                )
            });
        }
        let cleanup = cx.operation().cleanup(Duration::from_secs(2)).unwrap();
        let mut refusal = None;
        let result = if mode == 2 {
            let old =
                serde_json::from_value::<ProcessRecord>(serde_json::to_value(&r).unwrap()).unwrap();
            assert!(old.anchor.is_none());
            platform::recover(&old.process, &cleanup, &mut || false)
        } else {
            anchor::recover(&r, &anchor, &cleanup, &mut || false, &mut refusal)
        };
        let survived = platform::generation(&descendant).verified().is_some()
            && matches!(
                crate::ident::process_state(pid),
                Observed::Verified(
                    crate::ident::ProcessState::Active | crate::ident::ProcessState::Stopped,
                    _
                )
            );
        if matches!(mode, 1 | 2) && survived {
            // Acknowledgement proves the descendant ran after recovery and
            // processed pending traps before we inspect the signal marker.
            std::fs::write(home.path().join("check"), "check").unwrap();
            wait(|| home.path().join("checked").exists());
        }
        let signalled = home.path().join("signalled").exists();
        // Preserve the returned facts before cleanup changes the fixture.
        eprintln!(
            "anchor recovery terminal={terminal:?} mode={mode} result={result:?} refusal={refusal:?} survived={survived} signalled={signalled}"
        );
        // Always retire our recorded descendant before asserting the verdict.
        if survived {
            platform::numeric(pid, false, libc::SIGKILL);
        }
        if mode == 2 {
            wait(|| {
                matches!(
                    anchor::closed(&r, Some(&anchor), None),
                    Observed::Verified(..) | Observed::Absent(_)
                )
            });
            anchor::stop(&r, Some(&anchor), &cleanup);
        }
        wait(|| {
            matches!(
                platform::group_closed(r.pgid, &[]),
                Observed::Verified(..) | Observed::Absent(_)
            )
        });
        if matches!(mode, 1 | 2) {
            assert!(
                matches!(result, Observed::Unknown(UnknownReason::Inconsistent(ref reason))
                    if (mode == 1 && reason.contains(UNPROVEN_GROUP_CLOSURE))
                        || (mode == 2 && reason.starts_with("group contains members without generation evidence:"))),
                "terminal={terminal:?} mode={mode} {result:?} refusal={refusal:?}"
            );
            assert!(survived, "lost anchor must grant no signal authority");
            assert!(!signalled, "refusal must deliver neither TERM nor CONT");
        } else {
            assert!(
                matches!(result, Observed::Verified(..) | Observed::Absent(_)),
                "terminal={terminal:?} mode={mode} {result:?} refusal={refusal:?}"
            );
            assert!(!survived);
            assert!(mode != 3 || (!signalled && refusal.is_none()));
        }
    }
}

/// A workload that records that it reached its first instruction, so a refusal
/// before `go` is observable as an absent file rather than an exit code.
fn anchored_spawn_spec(home: &Path) -> ProcessSpec {
    ProcessSpec {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "printf ran > '{}'; exec /bin/sleep 30",
                home.join("ran").display()
            )
            .into(),
        ],
        cwd: home.into(),
        env: BTreeMap::new(),
        grace: Duration::from_millis(10),
        lifetime: Lifetime::Finite(Duration::from_secs(30)),
        terminal: Terminal::None,
        label: "anchor gate".into(),
    }
}

/// Reads the exact anchor incarnation this spawn recorded in the test-only
/// helper log and stops it. Only the recorded pid is signalled.
fn stop_recorded_anchor(log: &Path) -> crate::ident::ProcessIdentity {
    let text = std::fs::read_to_string(log).expect("helper log");
    let raw = text
        .lines()
        .find_map(|line| line.strip_prefix("anchor "))
        .expect("the spawn recorded its anchor");
    let identity: crate::ident::ProcessIdentity =
        serde_json::from_str(raw).expect("anchor identity");
    // SAFETY: the exact pid this process recorded as its own anchor child.
    assert_eq!(unsafe { libc::kill(identity.pid as i32, libc::SIGKILL) }, 0);
    wait(|| {
        !matches!(
            crate::ident::process_state(identity.pid),
            Observed::Verified(
                crate::ident::ProcessState::Active | crate::ident::ProcessState::Stopped,
                _
            )
        )
    });
    identity
}

#[test]
fn anchor_lost_before_receipt_refuses_without_recording_one() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let log = home.path().join("helpers.jsonl");
    crate::fault::set_helper_log(Some(log.clone()));
    let killed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = Arc::clone(&killed);
    let hook_log = log.clone();
    crate::fault::hook(Some(Box::new(move |point| {
        if point != crate::fault::Point::AnchorSpawn {
            return;
        }
        stop_recorded_anchor(&hook_log);
        observed.store(true, std::sync::atomic::Ordering::SeqCst);
    })));
    let result = Custody::spawn(&mut run, anchored_spawn_spec(home.path()), &cx);
    crate::fault::hook(None);
    crate::fault::set_helper_log(None);
    assert!(killed.load(std::sync::atomic::Ordering::SeqCst));
    let error = result.expect_err("an unproven anchor must refuse the spawn");
    assert!(error.to_string().contains("anchor"), "{error}");
    let effects = run.effects().unwrap();
    let custody: Vec<&Effect> = effects
        .iter()
        .filter(|effect| effect.spec.kind == KIND)
        .collect();
    assert_eq!(custody.len(), 1, "{custody:?}");
    assert_eq!(custody[0].state, EffectState::Intended);
    assert!(
        custody[0].receipt.is_none(),
        "an unproven anchor must not be recorded as a receipt"
    );
    assert!(
        !home.path().join("ran").exists(),
        "a refused spawn must never reach exec"
    );
    let cleanup = run.settle(
        &cx.operation().cleanup(Duration::from_secs(10)).unwrap(),
        &mut Strict,
    );
    assert!(cleanup.is_ok(), "refusal cleanup: {cleanup:?}");
}

#[test]
fn anchor_lost_after_receipt_refuses_before_go() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let log = home.path().join("helpers.jsonl");
    crate::fault::set_helper_log(Some(log.clone()));
    let killed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = Arc::clone(&killed);
    let hook_log = log.clone();
    crate::fault::hook(Some(Box::new(move |point| {
        if point != crate::fault::Point::AnchorRecord {
            return;
        }
        stop_recorded_anchor(&hook_log);
        observed.store(true, std::sync::atomic::Ordering::SeqCst);
    })));
    let result = Custody::spawn(&mut run, anchored_spawn_spec(home.path()), &cx);
    crate::fault::hook(None);
    crate::fault::set_helper_log(None);
    assert!(killed.load(std::sync::atomic::Ordering::SeqCst));
    let error = result.expect_err("an anchor lost after the receipt must refuse before go");
    assert!(error.to_string().contains("anchor"), "{error}");
    assert!(
        !home.path().join("ran").exists(),
        "the barrier must not open for an unproven anchor"
    );
    let cleanup = run.settle(
        &cx.operation().cleanup(Duration::from_secs(10)).unwrap(),
        &mut Strict,
    );
    assert!(cleanup.is_ok(), "refusal cleanup: {cleanup:?}");
}

/// The verifier's cells (effigy#476): only the recorded generation, the
/// recorded group membership and the readable nonce prove an anchor. A changed
/// generation (a reused pid), a changed group, a changed nonce and an exited or
/// reaped anchor all refuse, and a refusal never signals the recorded process.
/// The inaccessible-nonce cell is the capability-secure-exec shape, proved by
/// `custody_settles_two_setup_probes_from_a_capability_bearing_image` and the
/// native packet rather than by a fixture this host can stage.
#[test]
fn anchor_verifier_cells_refuse_unproven_state_and_never_signal() {
    use crate::ident::{ProcessStartIdentity, ProcessState};
    let home = home();
    let cx = cx();
    let spec = ProcessSpec {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "trap '' TERM; /bin/sleep 30".into(),
        ],
        cwd: home.path().into(),
        env: BTreeMap::new(),
        grace: Duration::from_millis(10),
        lifetime: Lifetime::Finite(Duration::from_secs(60)),
        terminal: Terminal::None,
        label: "verifier cells".into(),
    };
    let image = crate::supervise::anchor::Image::prepare(&executable()).unwrap();
    let mut child =
        spawn::Blocked::fork(&spec, "verifier-cells", cx.operation(), &image, None, None).unwrap();
    let anchor = fixture_identity(child.anchor.unwrap());
    let r = ProcessReceipt {
        identity: fixture_identity(child.pid),
        pgid: child.pid,
        nonce: "verifier-cells".into(),
        grace_millis: 10,
    };
    let _fixture = AnchorFixture(vec![r.identity.clone(), anchor.clone()]);
    child.go().unwrap();
    child.executed(cx.operation()).unwrap();

    // Present: the recorded anchor is proven.
    assert!(
        anchor::verified(&r, &anchor),
        "the live recorded anchor is proven"
    );
    // Changed generation: the same pid with another start identity is a reused
    // pid, never the process the receipt recorded.
    let mut reused = anchor.clone();
    reused.start = match &anchor.start {
        ProcessStartIdentity::LinuxTicks(ticks) => ProcessStartIdentity::LinuxTicks(ticks + 1),
        ProcessStartIdentity::MacOs {
            seconds,
            microseconds,
        } => ProcessStartIdentity::MacOs {
            seconds: *seconds,
            microseconds: microseconds + 1,
        },
    };
    assert!(
        !anchor::verified(&r, &reused),
        "a reused pid is not the recorded anchor"
    );
    // Changed group: the anchor's kernel group must be the recorded one.
    let mut wrong_group = r.clone();
    wrong_group.pgid = anchor.pid;
    assert!(
        !anchor::verified(&wrong_group, &anchor),
        "a changed recorded group is not proof"
    );
    // Changed nonce: a different (or unreadable) nonce is not proof, and the
    // refusal must not signal the process it could not prove.
    let mut wrong_nonce = r.clone();
    wrong_nonce.nonce = "another-run:9".into();
    assert!(!anchor::verified(&wrong_nonce, &anchor));
    assert!(matches!(
        anchor::signal(&wrong_nonce, &anchor, libc::SIGKILL),
        Observed::Unknown(_)
    ));
    assert!(
        matches!(
            crate::ident::process_state(anchor.pid),
            Observed::Verified(ProcessState::Active | ProcessState::Stopped, _)
        ),
        "a refused signal left the anchor alone"
    );
    // Exited, then reaped: neither state is proof of anything.
    assert!(matches!(
        platform::numeric(anchor.pid, false, libc::SIGTERM),
        Observed::Verified(..)
    ));
    wait(|| {
        !matches!(
            crate::ident::process_state(anchor.pid),
            Observed::Verified(ProcessState::Active | ProcessState::Stopped, _)
        )
    });
    assert!(
        !anchor::verified(&r, &anchor),
        "an exited anchor is not proof"
    );
    wait(|| matches!(crate::ident::process_state(anchor.pid), Observed::Absent(_)));
    assert!(
        !anchor::verified(&r, &anchor),
        "a reaped anchor is not proof"
    );
}

/// The fixture fix raises the fixture home's mode; it never relaxes the kernel's
/// refusal. `Trust::Operator` still refuses a group- or other-writable directory
/// (the r6 Linux failure) while accepting a group-readable, group-non-writable
/// one, and `Trust::Private` stays stricter still (effigy#520).
#[test]
fn operator_trust_refuses_a_group_writable_directory_and_still_accepts_group_read() {
    let home = home();
    let directory = home.path().join("checked");
    std::fs::create_dir(&directory).unwrap();
    let set = |mode: u32| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(mode)).unwrap()
    };
    set(0o775);
    let refused = crate::fs::DirFd::walk(&directory, crate::fs::Trust::Operator).unwrap_err();
    assert!(refused.is_open_mode(), "{refused:?}");
    // Operator trust refuses the *write* bit alone, so the refusal says
    // writable and names the chmod; it never calls a 0755 directory readable.
    assert_eq!(
        refused.to_string(),
        format!(
            "{} is writable by group or other users; run `chmod 700 {}`",
            directory.display(),
            directory.display()
        )
    );
    set(0o750);
    assert!(
        crate::fs::DirFd::walk(&directory, crate::fs::Trust::Operator).is_ok(),
        "group read without group write stays acceptable to operator trust"
    );
    let private = crate::fs::DirFd::walk(&directory, crate::fs::Trust::Private).unwrap_err();
    assert_eq!(
        private.to_string(),
        format!(
            "{} grants group or other users access; run `chmod 700 {}`",
            directory.display(),
            directory.display()
        ),
        "private trust still refuses any group bit, and says which rule"
    );
    set(0o700);
    assert!(crate::fs::DirFd::walk(&directory, crate::fs::Trust::Private).is_ok());
}

/// File trust rules are unchanged by the fixture fix: operator trust tolerates a
/// group-readable legacy log but refuses a group-writable one, and private trust
/// refuses any group or other bit. A fixture that stands in for kernel state is
/// written 0600, which is why the Linux umask no longer decides these tests
/// (effigy#520).
#[test]
fn fixture_fix_keeps_file_trust_rules_exact() {
    use std::os::unix::fs::PermissionsExt;
    let home = home();
    let path = home.path().join("legacy.log");
    let set =
        |mode: u32| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    effigy_test_support::write_private(&path, b"legacy\n").unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600,
        "a private fixture file is 0600 whatever the umask"
    );
    let name = crate::fs::FileName::new("legacy.log").unwrap();
    let open = |trust: crate::fs::Trust| {
        crate::fs::DirFd::open(home.path())
            .unwrap()
            .open_file(&name, libc::O_RDONLY, None, trust)
    };
    for (mode, operator_ok, private_ok) in [
        (0o600, true, true),
        (0o644, true, false),
        (0o664, false, false),
        (0o640, true, false),
    ] {
        set(mode);
        assert_eq!(
            open(crate::fs::Trust::Operator).is_ok(),
            operator_ok,
            "operator trust on mode {mode:o}"
        );
        assert_eq!(
            open(crate::fs::Trust::Private).is_ok(),
            private_ok,
            "private trust on mode {mode:o}"
        );
    }
    set(0o664);
    let refused = open(crate::fs::Trust::Operator).unwrap_err();
    assert!(refused.is_open_mode(), "{refused:?}");
    set(0o600);
}

/// Q-014 (Tom 2026-10-27): an anchor is group evidence, not an indefinite
/// lease. SIGTERM retires an idle anchor within a bounded grace, so a harness
/// that stops its own tree never needs SIGKILL for custody evidence.
#[test]
fn idle_anchor_exits_on_term_within_a_bounded_grace() {
    let home = home();
    let cx = cx();
    let spec = ProcessSpec {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "while :; do /bin/sleep 0.05; done".into(),
        ],
        cwd: home.path().into(),
        env: BTreeMap::new(),
        grace: Duration::from_millis(10),
        lifetime: Lifetime::Finite(Duration::from_secs(60)),
        terminal: Terminal::None,
        label: "anchor term proof".into(),
    };
    let image = crate::supervise::anchor::Image::prepare(&executable()).unwrap();
    let mut child =
        spawn::Blocked::fork(&spec, "anchor-term", cx.operation(), &image, None, None).unwrap();
    let anchor = fixture_identity(child.anchor.unwrap());
    let leader = fixture_identity(child.pid);
    let _fixture = AnchorFixture(vec![leader.clone(), anchor.clone()]);
    child.go().unwrap();
    child.executed(cx.operation()).unwrap();
    let anchor_live = || {
        matches!(
            crate::ident::process_state(anchor.pid),
            Observed::Verified(
                crate::ident::ProcessState::Active | crate::ident::ProcessState::Stopped,
                _
            )
        )
    };
    assert!(anchor_live(), "the anchor pins the live group");
    platform::numeric(anchor.pid, false, libc::SIGTERM);
    let deadline = Instant::now() + Duration::from_secs(2);
    while anchor_live() {
        assert!(
            Instant::now() < deadline,
            "an idle anchor must exit on TERM within two seconds"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        matches!(
            crate::ident::process_state(leader.pid),
            Observed::Verified(crate::ident::ProcessState::Active, _)
        ),
        "TERM retires the evidence, never the still-live workload"
    );
}

/// An anchor is group evidence and nothing else. While any workload member is
/// live it stays, and once its group has no live member it retires itself within
/// a bounded deadline instead of waiting for an owner that may be gone. The only
/// processes this proof signals are its own recorded fixtures.
#[test]
fn idle_anchor_retires_itself_once_its_group_closes_within_a_bounded_deadline() {
    let home = home();
    let cx = cx();
    let spec = ProcessSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), "/bin/sleep 40 & wait".into()],
        cwd: home.path().into(),
        env: BTreeMap::new(),
        grace: Duration::from_millis(10),
        lifetime: Lifetime::Finite(Duration::from_secs(60)),
        terminal: Terminal::None,
        label: "anchor idle proof".into(),
    };
    let image = crate::supervise::anchor::Image::prepare(&executable()).unwrap();
    let mut child =
        spawn::Blocked::fork(&spec, "anchor-idle", cx.operation(), &image, None, None).unwrap();
    let leader = fixture_identity(child.pid);
    let anchor = fixture_identity(child.anchor.unwrap());
    let mut fixture = AnchorFixture(vec![leader.clone(), anchor.clone()]);
    child.go().unwrap();
    child.executed(cx.operation()).unwrap();
    let live = |identity: &ProcessIdentity| {
        matches!(
            crate::ident::process_state(identity.pid),
            Observed::Verified(
                crate::ident::ProcessState::Active | crate::ident::ProcessState::Stopped,
                _
            )
        )
    };
    // The group the anchor itself pins is the only inventory this proof reads.
    // The workload forks its `sleep` and keeps the anchor; all three are members.
    let members = || platform::live_pids(child.pid).unwrap_or_default();
    wait(|| {
        members()
            .iter()
            .any(|pid| *pid != leader.pid && *pid != anchor.pid)
    });
    // Kill only the recorded leader. Its `sleep` descendant stays in the group,
    // so the anchor must stay too: a missing leader alone is never closure.
    assert!(platform::generation(&leader).verified().is_some());
    platform::numeric(leader.pid, false, libc::SIGKILL);
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        live(&anchor),
        "a live workload member keeps the group's evidence"
    );
    // Now the last member: the anchor retires itself, with no signal to it.
    let remaining: Vec<u32> = members()
        .into_iter()
        .filter(|pid| *pid != anchor.pid)
        .collect();
    let mut descendants = Vec::new();
    for pid in remaining {
        let identity = fixture_identity(pid);
        fixture.0.push(identity.clone());
        descendants.push(identity);
    }
    assert!(
        !descendants.is_empty(),
        "the descendant is the group's remaining member"
    );
    for identity in &descendants {
        if platform::generation(identity).verified().is_some() {
            platform::numeric(identity.pid, false, libc::SIGKILL);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while live(&anchor) {
        assert!(
            Instant::now() < deadline,
            "an anchor whose group closed must retire itself within a bounded deadline"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Member signalling walks `live_pids` in order, so the leader must come
/// first: Darwin inventories newest members first, and terming a waited-on
/// child before its shell leader lets the leader run its next command before
/// its own TERM lands (effigy#1426).
#[test]
fn live_pids_lists_the_group_leader_first() {
    let home = home();
    let cx = cx();
    let spec = ProcessSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), "/bin/sleep 40 & wait".into()],
        cwd: home.path().into(),
        env: BTreeMap::new(),
        grace: Duration::from_millis(10),
        lifetime: Lifetime::Finite(Duration::from_secs(60)),
        terminal: Terminal::None,
        label: "leader first proof".into(),
    };
    let image = crate::supervise::anchor::Image::prepare(&executable()).unwrap();
    let mut child =
        spawn::Blocked::fork(&spec, "leader-first", cx.operation(), &image, None, None).unwrap();
    let leader = fixture_identity(child.pid);
    let anchor = fixture_identity(child.anchor.unwrap());
    let mut fixture = AnchorFixture(vec![leader.clone(), anchor.clone()]);
    child.go().unwrap();
    child.executed(cx.operation()).unwrap();
    let members = || platform::live_pids(child.pid).unwrap_or_default();
    wait(|| {
        members()
            .iter()
            .any(|pid| *pid != leader.pid && *pid != anchor.pid)
    });
    for pid in members() {
        if pid != leader.pid && pid != anchor.pid {
            fixture.0.push(fixture_identity(pid));
        }
    }
    assert_eq!(
        members().first(),
        Some(&leader.pid),
        "the group leader is signalled before any descendant"
    );
}

/// The whole eligible workload group is one session, its anchor included, so a
/// nested task session or a harness census of its own session never has to
/// account for a custody helper of a run it did not start. The routes that owe
/// the caller's terminal keep the caller's session, where a lease can name them.
#[test]
fn an_eligible_custody_group_owns_its_session_and_its_anchor_shares_it() {
    for (terminal, stdin_is_terminal, isolated) in [
        (Terminal::None, false, true),
        (Terminal::None, true, true),
        (Terminal::Pipe, true, true),
        (Terminal::Styled { pty: false }, true, true),
        (Terminal::Styled { pty: true }, true, true),
        (Terminal::Pty, false, true),
        (Terminal::Foreground, true, false),
        (Terminal::Foreground, false, false),
        (Terminal::Inherit { capture: true }, true, false),
        (Terminal::Inherit { capture: true }, false, true),
        (Terminal::Inherit { capture: false }, false, true),
    ] {
        assert_eq!(
            spawn::isolates_session(&terminal, stdin_is_terminal),
            isolated,
            "{terminal:?} with stdin terminal {stdin_is_terminal}"
        );
    }
    let home = home();
    let cx = cx();
    let spec = ProcessSpec {
        argv: vec!["/bin/sleep".into(), "5".into()],
        cwd: home.path().into(),
        env: BTreeMap::new(),
        grace: Duration::from_millis(10),
        lifetime: Lifetime::Finite(Duration::from_secs(30)),
        terminal: Terminal::None,
        label: "anchor session proof".into(),
    };
    let image = crate::supervise::anchor::Image::prepare(&executable()).unwrap();
    let mut child =
        spawn::Blocked::fork(&spec, "anchor-session", cx.operation(), &image, None, None).unwrap();
    let leader = fixture_identity(child.pid);
    let anchor = fixture_identity(child.anchor.unwrap());
    let _fixture = AnchorFixture(vec![leader.clone(), anchor.clone()]);
    child.go().unwrap();
    child.executed(cx.operation()).unwrap();
    // SAFETY: getsid and getpgid only observe this proof's own recorded
    // children, whose generations are held live by the fixture guard.
    let (leader_session, anchor_session, anchor_group) = unsafe {
        (
            libc::getsid(leader.pid as i32),
            libc::getsid(anchor.pid as i32),
            libc::getpgid(anchor.pid as i32),
        )
    };
    assert_eq!(
        leader_session, leader.pid as i32,
        "an eligible workload leader is its own session leader"
    );
    assert_eq!(
        anchor_session, leader.pid as i32,
        "the anchor lives in the workload's session"
    );
    assert_eq!(
        anchor_group, leader.pid as i32,
        "the anchor still joins the recorded group"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn fork_only_anchor_cannot_obtain_the_effect_nonce_or_join_a_pty_session() {
    let nonce = format!("fork-only-proof-{}", std::process::id());
    let previous = std::env::var_os("EFFIGY_CUSTODY_NONCE");
    std::env::set_var("EFFIGY_CUSTODY_NONCE", &nonce);
    // SAFETY: the fork child only calls async-signal-safe pause; no Rust
    // allocator, environment access or lock is used there.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        loop {
            // SAFETY: pause has no arguments and only waits for a signal.
            unsafe {
                libc::pause();
            }
        }
    }
    if let Some(previous) = previous {
        std::env::set_var("EFFIGY_CUSTODY_NONCE", previous);
    } else {
        std::env::remove_var("EFFIGY_CUSTODY_NONCE");
    }
    assert!(pid > 0);
    let _fixture = AnchorFixture(vec![fixture_identity(pid as u32)]);
    let observed = platform::read_nonce(pid as u32);
    eprintln!("fork-only nonce observation: {observed:?}");
    assert_ne!(
        observed.verified(),
        Some(&nonce),
        "KERN_PROCARGS2 must not be confused with the changed libc environment"
    );
    let home = home();
    let spec = ProcessSpec {
        argv: vec!["/bin/sleep".into(), "1".into()],
        cwd: home.path().into(),
        env: BTreeMap::new(),
        grace: Duration::ZERO,
        lifetime: Lifetime::Finite(Duration::from_secs(1)),
        terminal: Terminal::Pty,
        label: "session proof".into(),
    };
    let child =
        spawn::Blocked::fork_with_nonce(&spec, "EFFIGY_PROBE_NONCE", "session", cx().operation())
            .unwrap();
    // SAFETY: setpgid attempts to move only this disposable test process.
    // A helper in the sentinel's separate session cannot join the PTY group.
    assert_eq!(unsafe { libc::setpgid(0, child.pid as i32) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::EPERM));
}

#[test]
#[ignore = "on-demand measurement utility; run only for the anchor timing report"]
fn anchor_spawn_overhead_is_measured() {
    let mut host_load = [0f64; 3];
    // SAFETY: getloadavg writes at most three initialized doubles here.
    assert_eq!(unsafe { libc::getloadavg(host_load.as_mut_ptr(), 3) }, 3);
    let output = std::env::var_os("EFFIGY_KERNEL_ANCHOR_BENCH");
    assert!(
        output.is_none() || !cfg!(debug_assertions),
        "acceptance benchmark requires --release"
    );
    let samples = if output.is_some() { 24 } else { 2 };
    let load: usize = std::env::var("EFFIGY_KERNEL_ANCHOR_LOAD")
        .unwrap_or_else(|_| "0".into())
        .parse()
        .unwrap();
    assert!(load <= 4, "bound this proof's owned CPU load");
    let _load: Vec<_> = (0..load)
        .map(|_| {
            OwnedChild(
                Command::new("/usr/bin/yes")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        })
        .collect();
    let home = home();
    let spec = ProcessSpec {
        argv: vec![
            executable_path().into_os_string(),
            "anchor-no-children".into(),
        ],
        cwd: home.path().into(),
        env: BTreeMap::new(),
        grace: Duration::ZERO,
        lifetime: Lifetime::Finite(Duration::from_secs(1)),
        terminal: Terminal::None,
        label: "overhead".into(),
    };
    let image_path = std::env::var_os("EFFIGY_KERNEL_ANCHOR_IMAGE")
        .map(PathBuf::from)
        .unwrap_or_else(executable_path);
    let executable = Executable::capture(&image_path).unwrap();
    let mut baseline = Vec::new();
    let mut anchored = Vec::new();
    let mut added = Vec::new();
    // Paired samples alternate order; two complete pairs warm both paths.
    for pair in 0..samples + 2 {
        let mut times = [0i64; 2];
        for enabled in if pair % 2 == 0 {
            [false, true]
        } else {
            [true, false]
        } {
            let cx = self::cx();
            let started = Instant::now();
            let image =
                enabled.then(|| crate::supervise::anchor::Image::prepare(&executable).unwrap());
            let mut child = if enabled {
                spawn::Blocked::fork(
                    &spec,
                    "overhead",
                    cx.operation(),
                    image.as_ref().unwrap(),
                    None,
                    None,
                )
            } else {
                spawn::Blocked::fork_with_nonce(
                    &spec,
                    "EFFIGY_PROBE_NONCE",
                    "overhead",
                    cx.operation(),
                )
            }
            .unwrap();
            let r = ProcessReceipt {
                identity: fixture_identity(child.pid),
                pgid: child.pid,
                nonce: "overhead".into(),
                grace_millis: 0,
            };
            let anchor = child.anchor.map(fixture_identity);
            let mut fixture = AnchorFixture(vec![r.identity.clone()]);
            fixture.0.extend(anchor.clone());
            child.go().unwrap();
            child.executed(cx.operation()).unwrap();
            times[usize::from(enabled)] = started.elapsed().as_micros() as i64;
            let mut exit = None;
            wait(|| {
                exit = spawn::reap(child.pid).unwrap();
                exit.is_some()
            });
            assert_eq!(
                exit.unwrap().code,
                0,
                "the workload must have no hidden child"
            );
            assert!(matches!(
                anchor::stop(
                    &r,
                    anchor.as_ref(),
                    &cx.operation().cleanup(Duration::from_secs(2)).unwrap()
                ),
                Observed::Verified(..) | Observed::Absent(_)
            ));
        }
        if pair >= 2 {
            baseline.push(times[0]);
            anchored.push(times[1]);
            added.push(times[1] - times[0]);
        }
    }
    baseline.sort();
    anchored.sort();
    added.sort();
    // The measurement completed: every path produced positive samples, so
    // the percentile report below cannot be an empty or zeroed table.
    assert_eq!(baseline.len(), samples);
    assert_eq!(anchored.len(), samples);
    assert!(baseline.iter().all(|&elapsed| elapsed > 0));
    assert!(anchored.iter().all(|&elapsed| elapsed > 0));
    let percentiles = |v: &[i64]| serde_json::json!({"p50_us":v[(v.len()-1)/2], "p90_us":v[(v.len()*9).div_ceil(10)-1]});
    let result = serde_json::json!({"samples":samples,"load_workers":load,"host_load":host_load,
        "release":!cfg!(debug_assertions),"image":image_path,"image_bytes":std::fs::metadata(&image_path).unwrap().len(),
        "baseline":percentiles(&baseline),"anchored":percentiles(&anchored),"added":percentiles(&added)});
    eprintln!("anchor spawn overhead: {result}");
    if let Some(path) = output {
        std::fs::write(path, result.to_string()).unwrap();
    }
}

/// The no-anchor path (`Blocked::fork_with_nonce`) in its own session with a
/// real controlling terminal. The owner gives the terminal to one foreground
/// child and then to a second while the first still holds it: a `tcsetpgrp`
/// from a background owner must not stop the owner. Every handover names the
/// child's own process group, and the terminal returns to the owner's group.
#[test]
fn nononce_foreground_takes_the_terminal_from_the_background_and_hands_it_back() {
    const OWNER: &str = "EFFIGY_KERNEL_TERMINAL_OWNER";
    if let Some(home) = std::env::var_os(OWNER) {
        nononce_foreground_owner(Path::new(&home));
        return;
    }
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::process::CommandExt;
    let home = home();
    let mut master = -1;
    let mut slave = -1;
    // SAFETY: initialized writable slots; null settings request OS defaults.
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        },
        0
    );
    // SAFETY: openpty transferred two fresh distinct descriptors.
    let mut master = unsafe { std::fs::File::from_raw_fd(master) };
    let slave = unsafe { std::fs::File::from_raw_fd(slave) };
    // SAFETY: live descriptors; observe the master nonblocking, never inherit it.
    unsafe {
        let flags = libc::fcntl(master.as_raw_fd(), libc::F_GETFL);
        assert_eq!(
            libc::fcntl(master.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK),
            0
        );
        assert_eq!(
            libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC),
            0
        );
    }
    // Re-enter this same test binary in its own session rather than fork Rust
    // in a threaded child: the owner needs a controlling terminal of its own.
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "custody::tests::nononce_foreground_takes_the_terminal_from_the_background_and_hands_it_back",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env(OWNER, home.path())
        .stdin(slave)
        .stdout(std::fs::File::create(home.path().join("owner-output")).unwrap());
    // SAFETY: only session and terminal syscalls run after fork, before exec.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut owner = OwnedChild(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut await_marker = |marker: &str| {
        while !home.path().join(marker).exists() {
            assert!(Instant::now() < deadline, "owner never wrote {marker}");
            assert!(!owner_stopped(owner.0.id()), "the owner was stopped");
            assert!(owner.0.try_wait().unwrap().is_none(), "owner exited early");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    await_marker("ready");
    master.write_all(b"queued-input\n").unwrap();
    await_marker("owner-done");
    // macOS waits for its PTY peer during session-leader exit.
    drop(master);
    let status = owner.0.wait().unwrap();
    assert!(
        status.success(),
        "terminal owner failed: {status:?}; {}",
        std::fs::read_to_string(home.path().join("owner-output")).unwrap()
    );
}

/// A stopped owner cannot write any marker: the whole point of the proof.
fn owner_stopped(pid: u32) -> bool {
    matches!(
        crate::ident::process_state(pid),
        Observed::Verified(crate::ident::ProcessState::Stopped, _)
    )
}

fn nononce_foreground_owner(home: &Path) {
    let cx = cx();
    std::fs::write(home.join("ready"), b"yes").unwrap();
    let child = |script: &str, gate: &Path| {
        let spec = ProcessSpec {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                script.into(),
                "sh".into(),
                gate.as_os_str().into(),
            ],
            cwd: home.into(),
            env: BTreeMap::new(),
            grace: Duration::from_millis(50),
            lifetime: Lifetime::Finite(Duration::from_secs(15)),
            terminal: Terminal::Foreground,
            label: "no-anchor terminal proof".into(),
        };
        let mut blocked = spawn::Blocked::fork_with_nonce(
            &spec,
            "EFFIGY_CUSTODY_NONCE",
            "terminal-proof",
            cx.operation(),
        )
        .unwrap();
        let pid = blocked.pid;
        // The lease is taken before go, exactly as custody does: the workload
        // never reads a background terminal.
        let (stdout, stderr, lease) = blocked.take_streams();
        let lease = lease.expect("a foreground child holds this owner's terminal");
        blocked.go().unwrap();
        blocked.executed(cx.operation()).unwrap();
        drop(stderr);
        (pid, lease, stdout)
    };
    let gate = |name: &str| home.join(name);
    // The holder writes to the terminal, then waits (bounded) for its gate.
    let (holder, holder_lease, holder_out) = child(
        "printf 'a-ok' > /dev/tty; i=0; while [ ! -f \"$1\" ] && [ $i -lt 500 ]; do i=$((i+1)); sleep 0.02; done; printf 'a-done' > /dev/tty",
        &gate("release-a"),
    );
    drop(holder_out);
    assert_terminal(holder);
    // The reader is spawned while the holder still owns the terminal, so this
    // take happens from the background.
    let (reader, reader_lease, mut reader_out) = child(
        "i=0; while [ ! -f \"$1\" ] && [ $i -lt 500 ]; do i=$((i+1)); sleep 0.02; done; IFS= read -r line < /dev/tty && printf 'b-read:%s' \"$line\"",
        &gate("release-b"),
    );
    assert_terminal(reader);
    std::fs::write(gate("release-b"), b"go").unwrap();
    let mut output = Vec::new();
    read_to_eof(&mut reader_out, &mut output);
    assert_eq!(exit_of(reader), 0);
    drop(reader_lease);
    // The holder still runs: the terminal is its own group's again.
    assert_terminal(holder);
    std::fs::write(gate("release-a"), b"go").unwrap();
    assert_eq!(exit_of(holder), 0);
    drop(holder_lease);
    // SAFETY: observe this owner's own controlling terminal and group.
    assert_eq!(
        unsafe { libc::tcgetpgrp(0) },
        unsafe { libc::getpgrp() },
        "the owner did not get its terminal back"
    );
    assert_eq!(output, b"b-read:queued-input");
    // All terminal assertions are complete. The parent now closes the PTY
    // to let macOS finish session-leader exit; its HUP must not race libtest's
    // successful return in this isolated helper process.
    // SAFETY: changes only this dedicated helper's teardown signal policy,
    // after its workloads were reaped and terminal restoration was proved.
    unsafe {
        libc::signal(libc::SIGHUP, libc::SIG_IGN);
    }
    std::fs::write(home.join("owner-done"), b"yes").unwrap();
}

fn read_to_eof(pipe: &mut std::os::fd::OwnedFd, into: &mut Vec<u8>) {
    use std::os::fd::AsRawFd;
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        let mut buffer = [0u8; 256];
        // SAFETY: live nonblocking pipe and an initialized buffer.
        let count =
            unsafe { libc::read(pipe.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        if count > 0 {
            into.extend_from_slice(&buffer[..count as usize]);
        } else if count == 0 {
            return;
        } else {
            let error = std::io::Error::last_os_error();
            assert!(
                matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ),
                "terminal proof pipe: {error}"
            );
        }
        assert!(Instant::now() < end, "workload output did not end");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The terminal's foreground group is `pid`'s own group, as the workload set it.
fn assert_terminal(pid: u32) {
    // SAFETY: observe the live child's group and this owner's terminal.
    let (foreground, group) = unsafe { (libc::tcgetpgrp(0), libc::getpgid(pid as i32)) };
    assert_eq!(group, pid as i32, "the workload does not lead its group");
    assert_eq!(foreground, group, "terminal group for workload {pid}");
}

fn exit_of(pid: u32) -> i32 {
    let end = Instant::now() + Duration::from_secs(15);
    loop {
        match spawn::reap(pid) {
            Ok(Some(exit)) => return exit.code,
            Ok(None) => {}
            Err(error) => panic!("reap {pid}: {error}"),
        }
        assert!(Instant::now() < end, "workload {pid} did not exit");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn redaction_covers_multiline_pty_newlines_without_exposing_split_prefixes() {
    let secret = b"pty-private-first\npty-private-last\n".to_vec();
    for input in [
        secret.clone(),
        b"pty-private-first\r\npty-private-last\r\n".to_vec(),
    ] {
        let mut redactor = Redactor::new(vec![secret.clone()]);
        let mut captured = Vec::new();
        for byte in input {
            captured.extend(redactor.push(&[byte], false));
        }
        captured.extend(redactor.push(&[], true));
        assert_eq!(captured, b"[REDACTED]");
    }
}

/// A deterministic stand-in for one secret-bearing custody child: the shipping
/// `OutputPipeline` and real capture logs, fed bytes in a chosen order. No
/// process runs, so every read boundary and stream boundary is exact.
struct FakeCapture {
    root: StateRoot,
    /// Kept alive for the state root above; dropped after it.
    _home: tempfile::TempDir,
    core: Arc<Mutex<ProcessCore>>,
}
impl FakeCapture {
    fn new(home: tempfile::TempDir, cx: &EffectContext, secrets: Vec<Vec<u8>>) -> Self {
        let root = StateRoot::effects(cx, home.path()).unwrap();
        let limits = cx.operation().limits();
        let logs = [Stream::Stdout, Stream::Stderr]
            .map(|stream| Some(capture::Log::open(&root, id(), 1, stream, limits).unwrap()));
        let pid = std::process::id();
        let receipt = ProcessReceipt {
            identity: crate::ident::process_identity(pid)
                .verified()
                .expect("own process identity")
                .clone(),
            pgid: pid,
            nonce: "fake-capture".into(),
            grace_millis: 20,
        };
        let core = ProcessCore {
            receipt,
            interpolation: None,
            anchor: None,
            logs,
            canonical_output: None,
            output: VecDeque::new(),
            streams: [VecDeque::new(), VecDeque::new()],
            queue_max: 4096,
            output_truncated: false,
            source_capture: false,
            stdout: None,
            stderr: None,
            stdin: None,
            pipeline: OutputPipeline::new(secrets),
            tail: VecDeque::new(),
            tail_max: 4096,
            capture: CaptureState::Complete,
            exit: None,
            reaped: false,
            deadline: None,
            terminal: None,
            pty: false,
            registration: None,
            capture_eof_sent: false,
        };
        Self {
            root,
            _home: home,
            core: Arc::new(Mutex::new(core)),
        }
    }
    /// One read of `stream`: exactly the bytes a live read would hand `sink`.
    fn feed(&self, stream: Stream, bytes: &[u8]) {
        let index = usize::from(stream == Stream::Stderr);
        lock(&self.core).sink(index, bytes, false);
    }
    /// The merged stream's EOF, which is the only flush the pipeline takes.
    fn close(&self) {
        let mut core = lock(&self.core);
        core.sink(0, &[], true);
        if let Some(output) = &core.canonical_output {
            let _ = output.finish();
        }
    }
    fn tail(&self) -> Vec<u8> {
        let core = lock(&self.core);
        if let Some(output) = &core.canonical_output {
            return output.tail();
        }
        core.tail.iter().copied().collect()
    }
    fn merged(&self) -> Vec<u8> {
        let core = lock(&self.core);
        if let Some(output) = &core.canonical_output {
            return output.take_output();
        }
        core.output.iter().copied().collect()
    }
    fn streams(&self) -> (Vec<u8>, Vec<u8>) {
        let core = lock(&self.core);
        (
            core.streams[0].iter().copied().collect(),
            core.streams[1].iter().copied().collect(),
        )
    }
    /// The capture state a stop report reads.
    fn capture(&self) -> CaptureState {
        let core = lock(&self.core);
        core.canonical_output
            .as_ref()
            .map_or_else(|| core.capture.clone(), CanonicalOutput::capture_state)
    }
    /// The bounded stderr excerpt a settle or doctor report quotes.
    fn excerpt(&self) -> String {
        diagnostic_tail(&self.core)
    }
    /// The stored per-stream log, read back the way a follower reads it.
    fn log(&self, cx: &EffectContext, stream: Stream) -> Vec<u8> {
        let observe = cx.operation().observe().unwrap();
        match crate::run::read_log(&observe, &self.root, id(), 1, stream, 0, 64 * 1024) {
            Observed::Verified(read, _) => read.bytes,
            other => panic!("{} log must be readable: {other:?}", stream.name()),
        }
    }
    /// Every sink a secret could reach, named for a failure message.
    fn sinks(&self, cx: &EffectContext) -> Vec<(String, Vec<u8>)> {
        let (stdout, stderr) = self.streams();
        let json = serde_json::json!({
            "stdout": String::from_utf8_lossy(&stdout),
            "stderr": String::from_utf8_lossy(&stderr),
            "tail": String::from_utf8_lossy(&self.tail()),
        })
        .to_string();
        vec![
            ("stdout log".into(), self.log(cx, Stream::Stdout)),
            ("stderr log".into(), self.log(cx, Stream::Stderr)),
            ("stdout queue".into(), stdout),
            ("stderr queue".into(), stderr),
            ("merged output".into(), self.merged()),
            ("merged tail".into(), self.tail()),
            ("error excerpt".into(), self.excerpt().into_bytes()),
            ("json".into(), json.into_bytes()),
        ]
    }
}

/// The bytes a reader drops or a renderer moves, so the rendered text is not
/// the byte text and a removal joins the runs either side. TAB is here because
/// a renderer expands it to the next tab stop and can wrap on it, which shifts
/// the bytes after it rather than printing them. The CR of a line ending is
/// excluded: a reader drops it too, but the LF beside it stays a separator.
fn is_reader_removed(byte: u8) -> bool {
    matches!(
        byte,
        b'\t' | 0x00..=0x08 | 0x0b | 0x0c | 0x0e..=0x1a | 0x1c..=0x1f | 0x7f
    )
}

/// The reader's view of a sink: the filter the front end applies, CR included.
fn reader_view(bytes: &[u8]) -> Vec<u8> {
    bytes
        .iter()
        .copied()
        .filter(|byte| *byte != b'\r' && !is_reader_removed(*byte))
        .collect()
}

/// A failing proof names the sink and the pattern's length, never its bytes.
fn assert_absent(what: &str, bytes: &[u8], secret: &[u8]) {
    assert!(
        !bytes.windows(secret.len()).any(|window| window == secret),
        "{what} carries a known secret ({} bytes)",
        secret.len()
    );
    // A control a reader drops is a join it makes: a redaction replacement of
    // that shape rebuilds the very secret it removed.
    assert!(
        !bytes.iter().any(|byte| is_reader_removed(*byte)),
        "{what} still carries a control a reader drops"
    );
    // Well-formed text only: a renderer drops an invalid byte or a C1 control
    // (U+0080..=U+009F), which joins the runs either side of it.
    let text = std::str::from_utf8(bytes);
    assert!(
        text.is_ok(),
        "{what} still carries a byte no renderer prints"
    );
    assert!(
        !text
            .as_deref()
            .unwrap_or_default()
            .chars()
            .any(|character| ('\u{80}'..='\u{9f}').contains(&character)),
        "{what} still carries a C1 control"
    );
    assert!(
        !reader_view(bytes)
            .windows(secret.len())
            .any(|window| window == secret),
        "{what} carries a known secret once a reader drops its controls ({} bytes)",
        secret.len()
    );
    // A carriage return survives only as part of a line ending: a lone one
    // erases what a display covers or joins the runs either side of it.
    assert!(
        !bytes
            .iter()
            .enumerate()
            .any(|(index, byte)| *byte == b'\r' && bytes.get(index + 1) != Some(&b'\n')),
        "{what} still carries a lone carriage return"
    );
}

/// One scripted child: merged arrival order is the order of these steps.
struct FakeWrite {
    name: &'static str,
    steps: Vec<(Stream, &'static [u8])>,
    eof: bool,
    /// Whether the whole known secret is present in the visible stream, so
    /// the sink must show the redaction marker.
    marker: bool,
}

const STD: Stream = Stream::Stdout;
const ERR: Stream = Stream::Stderr;

#[test]
fn redaction_sanitizes_controls_split_into_known_secrets_before_every_sink() {
    // The value a managed task hands its child: one token, no controls.
    const SECRET: &[u8] = b"custody-split-secret-value";
    let shapes = [
        // The counterexample: a front end's own parser reassembles these two
        // runs into one visible value, so a redactor over raw bytes misses it.
        FakeWrite {
            name: "csi",
            steps: vec![(STD, b"custody-split-\x1b[1msecret-value\n")],
            eof: true,
            marker: true,
        },
        FakeWrite {
            name: "osc-bel",
            steps: vec![(STD, b"custody-split-\x1b]0;title\x07secret-value\n")],
            eof: true,
            marker: true,
        },
        FakeWrite {
            name: "osc-st",
            steps: vec![(STD, b"custody-split-\x1b]0;title\x1b\\secret-value\n")],
            eof: true,
            marker: true,
        },
        // A read boundary inside the sequence.
        FakeWrite {
            name: "csi-across-reads",
            steps: vec![(STD, b"custody-split-\x1b[3"), (STD, b"1msecret-value\n")],
            eof: true,
            marker: true,
        },
        FakeWrite {
            name: "osc-across-reads",
            steps: vec![
                (STD, b"custody-\x1b]0;ti"),
                (STD, b"tle\x07split-secret-value\n"),
            ],
            eof: true,
            marker: true,
        },
        // A stream boundary inside the sequence: stdout opens it, stderr ends it.
        FakeWrite {
            name: "osc-across-streams",
            steps: vec![
                (STD, b"custody-split-\x1b]0;ti"),
                (ERR, b"tle\x07secret-value\n"),
            ],
            eof: true,
            marker: true,
        },
        FakeWrite {
            name: "csi-across-streams",
            steps: vec![(STD, b"custody-split-\x1b["), (ERR, b"0msecret-value\n")],
            eof: true,
            marker: true,
        },
        // Interleaved streams with a control between the halves.
        FakeWrite {
            name: "interleaved",
            steps: vec![
                (STD, b"custody-split"),
                (ERR, b"-\x1b[0m"),
                (STD, b"secret-value\n"),
            ],
            eof: true,
            marker: true,
        },
        // Malformed: the control aborts and its bytes are dropped, so the
        // halves still meet inside one redaction frame.
        FakeWrite {
            name: "malformed-csi",
            steps: vec![(STD, b"custody\x1b[\x01-split-secret-value\n")],
            eof: true,
            marker: true,
        },
        // A two-byte escape between the halves: the whole sequence is dropped.
        FakeWrite {
            name: "two-byte-escape",
            steps: vec![(STD, b"custody-split-\x1bs secret-value\n")],
            eof: true,
            // The escape eats one byte, so the two halves are not the value.
            marker: false,
        },
        // No control at all: a secret split across streams stays whole.
        FakeWrite {
            name: "split-streams",
            steps: vec![(STD, b"custody-split-"), (ERR, b"secret-value\n")],
            eof: true,
            marker: true,
        },
    ];
    let cx = cx();
    for shape in shapes {
        let capture = FakeCapture::new(home(), &cx, vec![SECRET.to_vec()]);
        for (stream, bytes) in &shape.steps {
            capture.feed(*stream, bytes);
        }
        if shape.eof {
            capture.close();
        }
        for (what, bytes) in capture.sinks(&cx) {
            assert_absent(&format!("{}: {what}", shape.name), &bytes, SECRET);
        }
        let tail = String::from_utf8_lossy(&capture.tail()).into_owned();
        assert_eq!(
            tail.contains("[REDACTED]"),
            shape.marker,
            "{}: marker expectation: {tail:?}",
            shape.name
        );
    }
}

#[test]
fn redaction_drops_an_unterminated_control_and_its_tail_at_eof() {
    const SECRET: &[u8] = b"custody-split-secret-value";
    let cx = cx();
    for shape in [
        FakeWrite {
            name: "unterminated-osc",
            steps: vec![
                (STD, b"custody-split-\x1b]0;title-sec"),
                (ERR, b"ret-value"),
            ],
            eof: true,
            marker: false,
        },
        FakeWrite {
            name: "unterminated-csi",
            steps: vec![(STD, b"custody-split-\x1b[1;2")],
            eof: true,
            marker: false,
        },
        FakeWrite {
            name: "unterminated-string",
            steps: vec![(STD, b"custody-split-\x1bP1;2secret-value")],
            eof: true,
            marker: false,
        },
        FakeWrite {
            name: "unterminated-at-a-read",
            // No EOF: a later read after the open sequence stays inside it.
            steps: vec![
                (STD, b"custody-split-\x1b]0;title"),
                (STD, b"secret-value\n"),
                (STD, b"later\n"),
            ],
            eof: false,
            marker: false,
        },
    ] {
        let capture = FakeCapture::new(home(), &cx, vec![SECRET.to_vec()]);
        for (stream, bytes) in &shape.steps {
            capture.feed(*stream, bytes);
        }
        if shape.eof {
            capture.close();
        }
        for (what, bytes) in capture.sinks(&cx) {
            assert_absent(&format!("{}: {what}", shape.name), &bytes, SECRET);
        }
        // Fail closed: the open control swallowed the rest, and the redactor
        // is still holding a possible prefix when the stream has not ended.
        let expected = if shape.eof { "custody-split-" } else { "" };
        assert_eq!(
            String::from_utf8_lossy(&capture.tail()),
            expected,
            "{}",
            shape.name
        );
    }
}

#[test]
fn redaction_keeps_terminal_colour_for_a_process_without_secrets() {
    let cx = cx();
    let capture = FakeCapture::new(home(), &cx, vec![]);
    let painted = b"\x1b[31mred\x1b[0m and \x1b]0;title\x07text\n";
    capture.feed(Stream::Stdout, painted);
    capture.close();
    assert_eq!(&capture.tail()[..], &painted[..]);
    assert_eq!(&capture.log(&cx, Stream::Stdout)[..], &painted[..]);
    assert_eq!(&capture.merged()[..], &painted[..]);
}

#[test]
fn redaction_covers_the_visible_form_of_a_secret_that_carries_a_control() {
    // A secret may itself hold a terminal control. Stripping the control is
    // what a reader shows, so that visible form is a pattern too: otherwise
    // sanitizing would hand the redactor a value no pattern matches.
    const SECRET: &[u8] = b"visible-\x1b[1mform";
    let cx = cx();
    for shape in [
        vec![(STD, SECRET)],
        // The same value with the control already removed.
        vec![(STD, &b"visible-form"[..])],
        // Split so the control falls in the middle of a read.
        vec![
            (STD, &b"visi"[..]),
            (STD, &b"ble-\x1b[1mfo"[..]),
            (STD, &b"rm"[..]),
        ],
    ] {
        let capture = FakeCapture::new(home(), &cx, vec![SECRET.to_vec()]);
        for (stream, bytes) in shape {
            capture.feed(stream, bytes);
        }
        capture.close();
        assert_eq!(&capture.tail()[..], b"[REDACTED]");
        for (what, bytes) in capture.sinks(&cx) {
            assert_absent(&what, &bytes, b"visible-form");
        }
    }
}

#[test]
fn redaction_redacts_a_projection_that_joins_a_secret_across_an_interleaved_stream() {
    // Arrival order never carries this value contiguously — the other stream's
    // visible bytes sit between the halves — so the merged redaction correctly
    // leaves it alone. Projecting one stream's bytes into its own log removes
    // the other stream's bytes, which would put the halves back together, so
    // each projection is redacted again over its own byte stream.
    const SECRET: &[u8] = b"custody-split-secret-value";
    let cx = cx();
    for steps in [
        // stdout holds both halves, stderr sits between them.
        vec![
            (STD, &b"custody-split-"[..]),
            (ERR, &b"noise"[..]),
            (STD, &b"secret-value\n"[..]),
        ],
        // Several interleaves, and the halves split further.
        vec![
            (STD, &b"custody-"[..]),
            (ERR, &b"x"[..]),
            (STD, &b"split-"[..]),
            (ERR, &b"\x1b[1my\n"[..]),
            (STD, &b"secret-value"[..]),
        ],
        // The other stream interleaves with its own newline-terminated line.
        vec![
            (STD, &b"prefix custody-split-"[..]),
            (ERR, &b"a whole stderr line\n"[..]),
            (STD, &b"secret-value suffix\n"[..]),
        ],
    ] {
        let capture = FakeCapture::new(home(), &cx, vec![SECRET.to_vec()]);
        for (stream, bytes) in steps {
            capture.feed(stream, bytes);
        }
        capture.close();
        for (what, bytes) in capture.sinks(&cx) {
            assert_absent(&what, &bytes, SECRET);
        }
        // The merged capture keeps arrival order, so it never held the value.
        assert!(!capture
            .tail()
            .windows(SECRET.len())
            .any(|window| window == SECRET));
        // The projected stream the halves landed in shows the marker instead.
        let (stdout, _) = capture.streams();
        assert!(
            String::from_utf8_lossy(&stdout).contains("[REDACTED]"),
            "the projection must be redacted on its own bytes"
        );
    }
}

#[test]
fn redaction_drops_a_lone_carriage_return_and_keeps_a_line_ending() {
    // A lone CR is a horizontal control: a display erases what it covers, and
    // a reader that strips it joins the runs either side, so a value split by
    // one is hidden from a redactor over the retained bytes. It is dropped
    // before redaction, which joins the halves in the frame a display could
    // show. The CR of a line ending stays, so a PTY's rows still return to
    // column 0.
    const SECRET: &[u8] = b"custody-split-secret-value";
    let cx = cx();
    for (name, steps, marker) in [
        // One read: a CR inside the value, then a CRLF line ending.
        (
            "lone-cr-one-read",
            vec![(STD, &b"custody-split-\rsecret-value\r\n"[..])],
            true,
        ),
        // The CR at a read boundary.
        (
            "lone-cr-across-reads",
            vec![
                (STD, &b"custody-split-\r"[..]),
                (STD, &b"secret-value\n"[..]),
            ],
            true,
        ),
        // The CR at a stream boundary.
        (
            "lone-cr-across-streams",
            vec![
                (STD, &b"custody-split-\r"[..]),
                (ERR, &b"secret-value\n"[..]),
            ],
            true,
        ),
        // A CR followed by a control byte in the next read: the byte after the
        // CR is still read as text.
        (
            "lone-cr-then-control",
            vec![
                (STD, &b"custody-split-\r"[..]),
                (STD, &b"\x1b[1msecret-value\n"[..]),
            ],
            true,
        ),
        // A CR that never reaches a line ending is dropped at EOF.
        (
            "lone-cr-at-eof",
            vec![(STD, &b"custody-split-\r"[..])],
            false,
        ),
    ] {
        let capture = FakeCapture::new(home(), &cx, vec![SECRET.to_vec()]);
        for (stream, bytes) in steps {
            capture.feed(stream, bytes);
        }
        capture.close();
        for (what, bytes) in capture.sinks(&cx) {
            assert_absent(&format!("{name}: {what}"), &bytes, SECRET);
        }
        let tail = String::from_utf8_lossy(&capture.tail()).into_owned();
        assert_eq!(
            tail.contains("[REDACTED]"),
            marker,
            "{name}: marker expectation: {tail:?}"
        );
        if name == "lone-cr-at-eof" {
            assert_eq!(tail, "custody-split-", "{name}");
        }
        if name == "lone-cr-one-read" {
            // The line ending itself is untouched, so a PTY row still returns
            // to column 0.
            assert!(tail.ends_with("\r\n"), "{name}: {tail:?}");
        }
    }
    // A CRLF that separates the halves is a line ending, not a hidden split:
    // it stays, and the two lines never become one value.
    let capture = FakeCapture::new(home(), &cx, vec![SECRET.to_vec()]);
    capture.feed(Stream::Stdout, b"custody-split-\r\nsecret-value\r\n");
    capture.close();
    let tail = capture.tail();
    for (what, bytes) in capture.sinks(&cx) {
        assert_absent(&what, &bytes, SECRET);
    }
    assert!(
        tail.windows(2).any(|window| window == b"\r\n"),
        "a line ending keeps its carriage return"
    );
    // The hazard this closes: a reader that strips a lone CR instead of
    // applying it shows the value, so no sink may hold one.
    let pre_fix = b"custody-split-\rsecret-value\r\n";
    let stripped = pre_fix
        .iter()
        .copied()
        .filter(|byte| *byte != b'\r')
        .collect::<Vec<_>>();
    assert!(
        stripped
            .windows(SECRET.len())
            .any(|window| window == SECRET),
        "a CR-stripping reader reassembles the pre-fix shape"
    );
    // A secret that itself carries a CR is matched in the form a display
    // shows, which is the CR-free one.
    let capture = FakeCapture::new(home(), &cx, vec![b"cr-\rinside".to_vec()]);
    capture.feed(Stream::Stdout, b"cr-\rinside\n");
    capture.close();
    assert_eq!(&capture.tail()[..], b"[REDACTED]\n");
    for (what, bytes) in capture.sinks(&cx) {
        assert_absent(&what, &bytes, b"cr-inside");
    }
}

#[test]
fn redaction_replaces_a_reformed_secret_with_a_byte_no_reader_drops() {
    // A secret can contain the display marker, or a marker can join adjacent
    // bytes into another secret. The second streaming pass removes that
    // occurrence, and what it removes it with must survive a reader: a NUL is
    // dropped by the managed TUI, which joins the bytes either side of it and
    // rebuilds the secret this pass took out.
    let cx = cx();
    // A marker-substring secret, a secret that a marker joins, and a secret
    // set whose join only appears after replacement.
    type Case = (&'static str, Vec<Vec<u8>>, &'static [u8]);
    let cases: [Case; 3] = [
        ("marker substring", vec![b"R".to_vec()], b"R"),
        ("marker joins", vec![b"ab[".to_vec(), b"X".to_vec()], b"abX"),
        (
            "marker substring and join",
            vec![b"A".to_vec(), b"RED".to_vec(), b"[ACTED]".to_vec()],
            b"A",
        ),
    ];
    for (name, secrets, input) in cases {
        let capture = FakeCapture::new(home(), &cx, secrets.clone());
        capture.feed(Stream::Stdout, input);
        capture.close();
        let tail = capture.tail();
        for secret in &secrets {
            for (what, bytes) in capture.sinks(&cx) {
                assert_absent(&format!("{name}: {what}"), &bytes, secret);
            }
        }
        // What the pass removed is replaced by a printable byte, so the sink
        // holds nothing a reader drops, and the reader's view is the sink.
        assert!(
            tail.iter().any(|byte| (0x20..=0x7e).contains(byte)),
            "{name}: the replacement stays printable"
        );
        assert_eq!(reader_view(&tail), tail, "{name}");
    }
    // The chosen replacement is one byte value no secret contains, so it can
    // neither hold a secret nor be spanned by one.
    let secrets = vec![b"R".to_vec(), b"A".to_vec()];
    let mut redactor = Redactor::new(secrets.clone());
    let mut captured = redactor.push(b"RA", false);
    captured.extend(redactor.push(&[], true));
    assert!(
        captured
            .iter()
            .all(|byte| !secrets.iter().any(|secret| secret.contains(byte))),
        "no emitted byte can be part of a secret"
    );
}

#[test]
fn redaction_stops_capture_when_no_reader_safe_replacement_exists() {
    // Every replacement byte a reader keeps is a byte some secret contains, so
    // no replacement could be both readable and unjoinable: the capture stops
    // rather than emit one a reader would drop.
    let cx = cx();
    let secrets = (0x20..=0x7e)
        .map(|byte| vec![byte])
        .chain(std::iter::once(vec![b'\t']))
        .collect::<Vec<_>>();
    assert!(super::output::final_replacement(&secrets).is_none());
    let capture = FakeCapture::new(home(), &cx, secrets.clone());
    capture.feed(Stream::Stdout, b"[REDACTED] A R\n");
    capture.close();
    assert_eq!(&capture.tail()[..], b"");
    assert_eq!(&capture.merged()[..], b"");
    assert_eq!(capture.streams(), (Vec::new(), Vec::new()));
    assert!(matches!(
        capture.capture(),
        CaptureState::Truncated(ref reason) if reason.contains("reader-safe")
    ));
    // Every stored sink is empty, so the JSON envelope carries nothing either.
    for (what, bytes) in capture.sinks(&cx) {
        if what == "json" {
            continue;
        }
        assert!(bytes.is_empty(), "{what} must hold nothing when blocked");
    }
}

#[test]
fn redaction_drops_utf8_c1_controls_and_invalid_bytes_before_redaction() {
    // A renderer does not print a C1 control (U+0080..=U+009F) or an invalid
    // byte: it drops it and joins the runs either side, so a value split by one
    // is a split a redactor over the retained bytes never sees. They are
    // dropped before redaction, which joins the halves in the frame a display
    // could show, and what reaches a sink is well-formed text only.
    const SECRET: &[u8] = b"custody-split-secret-value";
    type Steps = Vec<(Stream, &'static [u8])>;
    type Shape = (&'static str, Steps);
    let cx = cx();
    let shapes: Vec<Shape> = vec![
        // U+009B CSI between the halves: the renderer drops it.
        (
            "c1-csi",
            vec![(STD, &b"custody-split-\xc2\x9bsecret-value\n"[..])],
        ),
        // U+009D OSC and U+009C ST, both dropped, so the halves meet.
        (
            "c1-osc",
            vec![(STD, &b"custody-split-\xc2\x9d\xc2\x9csecret-value\n"[..])],
        ),
        // U+0085 NEL and U+0080 padding.
        (
            "c1-nel",
            vec![(STD, &b"custody-split-\xc2\x85\xc2\x80secret-value\n"[..])],
        ),
        // Across reads, and across streams.
        (
            "c1-across-reads",
            vec![
                (STD, &b"custody-split-\xc2"[..]),
                (STD, &b"\x9bsecret-value\n"[..]),
            ],
        ),
        (
            "c1-across-streams",
            vec![
                (STD, &b"custody-split-\xc2\x9b"[..]),
                (ERR, &b"secret-value\n"[..]),
            ],
        ),
        // An invalid byte is dropped by the renderer too.
        (
            "invalid-byte",
            vec![(STD, &b"custody-split-\xffsecret-value\n"[..])],
        ),
        // A bare continuation byte, and an overlong lead.
        (
            "stray-continuation",
            vec![(STD, &b"custody-split-\x9bsecret-value\n"[..])],
        ),
        (
            "overlong-lead",
            vec![(STD, &b"custody-split-\xc0\x9bsecret-value\n"[..])],
        ),
        // A surrogate and a scalar beyond U+10FFFF.
        (
            "surrogate",
            vec![(STD, &b"custody-split-\xed\xa0\x80secret-value\n"[..])],
        ),
        (
            "beyond-unicode",
            vec![(STD, &b"custody-split-\xf4\x90\x80\x80secret-value\n"[..])],
        ),
    ];
    for (name, steps) in shapes {
        let capture = FakeCapture::new(home(), &cx, vec![SECRET.to_vec()]);
        for (stream, bytes) in steps {
            capture.feed(stream, bytes);
        }
        capture.close();
        for (what, bytes) in capture.sinks(&cx) {
            assert_absent(&format!("{name}: {what}"), &bytes, SECRET);
        }
        let tail = String::from_utf8_lossy(&capture.tail()).into_owned();
        assert!(
            tail.contains("[REDACTED]"),
            "{name}: tail keeps the marker: {tail:?}"
        );
    }
    // A well-formed, control-free character survives untouched.
    let capture = FakeCapture::new(home(), &cx, vec![SECRET.to_vec()]);
    capture.feed(Stream::Stdout, "s\u{e9}par\u{e9} \u{1f642}\n".as_bytes());
    capture.close();
    assert_eq!(capture.tail(), "s\u{e9}par\u{e9} \u{1f642}\n".as_bytes());
    for (what, bytes) in capture.sinks(&cx) {
        assert_absent(&what, &bytes, SECRET);
    }
    // A secret that itself carries a C1 control is matched in the form a
    // display shows, which is the C1-free one.
    let capture = FakeCapture::new(home(), &cx, vec![b"c1-\xc2\x9binside".to_vec()]);
    capture.feed(Stream::Stdout, b"c1-\xc2\x9binside\n");
    capture.close();
    assert_eq!(&capture.tail()[..], b"[REDACTED]\n");
    for (what, bytes) in capture.sinks(&cx) {
        assert_absent(&what, &bytes, b"c1-inside");
    }
}

#[test]
fn redaction_drops_a_tab_that_a_renderer_would_shift_the_next_bytes_with() {
    // A renderer expands a TAB to the next tab stop, and a TAB that reaches the
    // right edge wraps the row, so the bytes after it are shifted rather than
    // printed after it — and a soft wrap is a join no separator breaks. A value
    // split by one is dropped here, before redaction, where the halves meet in
    // the frame the redactor sees.
    const SECRET: &[u8] = b"custody-split-secret-value";
    let cx = cx();
    let shapes: Vec<Vec<(Stream, &'static [u8])>> = vec![
        vec![(STD, &b"custody-split-\tsecret-value\n"[..])],
        vec![
            (STD, &b"custody-split-\t"[..]),
            (STD, &b"secret-value\n"[..]),
        ],
        vec![
            (STD, &b"custody-split-\t"[..]),
            (ERR, &b"secret-value\n"[..]),
        ],
        // Padding, then a TAB, then the value: the shape that wraps a row.
        vec![(STD, &b"custody-split-\t\t\tsecret-value\n"[..])],
    ];
    for steps in shapes {
        let capture = FakeCapture::new(home(), &cx, vec![SECRET.to_vec()]);
        for (stream, bytes) in steps {
            capture.feed(stream, bytes);
        }
        capture.close();
        for (what, bytes) in capture.sinks(&cx) {
            assert_absent(&what, &bytes, SECRET);
        }
        assert!(
            String::from_utf8_lossy(&capture.tail()).contains("[REDACTED]"),
            "the tail keeps the marker"
        );
    }
    // Only a secret-bearing process loses its TABs: an ordinary process keeps
    // its layout, exactly as before this pipeline existed.
    let capture = FakeCapture::new(home(), &cx, vec![]);
    capture.feed(Stream::Stdout, b"name\tvalue\n");
    capture.close();
    assert_eq!(&capture.tail()[..], b"name\tvalue\n");
}

#[test]
fn merged_log_is_plain_redacted_and_committed_before_fanout() {
    let cx = cx();
    let capture = FakeCapture::new(home(), &cx, vec![]);
    let path = capture._home.path().join("canonical.log");
    {
        let mut core = lock(&capture.core);
        core.canonical_output = Some(
            CanonicalOutput::with_secrets(
                MergedLog::prepare_test(&path).unwrap(),
                vec![b"supersecret".to_vec()],
                4096,
                4096,
            )
            .unwrap(),
        );
    }
    capture.feed(STD, b"\x1b[32mready\x1b[0m\r\nsuper\x1b[");
    capture.feed(ERR, b"31msecret\x1b]title");
    capture.feed(STD, b"\x07\n");
    capture.close();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes, b"ready\n[REDACTED]\n");
    assert_eq!(capture.merged(), bytes);
    assert_eq!(capture.tail(), bytes);
    assert_eq!(
        MergedLog::identity(&path).unwrap().length,
        bytes.len() as u64
    );
}

#[test]
fn timed_out_drain_resets_terminal_framing_and_preserves_restart_redaction() {
    for partial in [
        b"super\x1b[".as_slice(),
        b"super\x1b]unfinished".as_slice(),
        b"super\r".as_slice(),
        b"super\xc3".as_slice(),
    ] {
        let cx = cx();
        let capture = FakeCapture::new(home(), &cx, vec![]);
        let path = capture._home.path().join("canonical.log");
        let output = CanonicalOutput::with_secrets(
            MergedLog::prepare_test(&path).unwrap(),
            vec![b"supersecret".to_vec()],
            4096,
            4096,
        )
        .unwrap();
        lock(&capture.core).canonical_output = Some(output.clone());
        capture.feed(STD, b"safe\n");
        capture.feed(STD, partial);
        lock(&capture.core).abandon_capture("drain deadline");
        let successor = FakeCapture::new(home(), &cx, vec![]);
        lock(&successor.core).canonical_output = Some(output.clone());
        let next = ProcessSpec {
            argv: vec!["/bin/true".into()],
            cwd: capture._home.path().into(),
            env: BTreeMap::new(),
            grace: Duration::ZERO,
            lifetime: Lifetime::Finite(Duration::from_secs(1)),
            terminal: Terminal::None,
            label: "successor".into(),
        };
        assert!(output.validate(&next).is_ok());
        assert!(!output.is_failed());
        successor.feed(ERR, b"secret\nnext generation\n");
        successor.close();
        assert!(matches!(capture.capture(), CaptureState::Truncated(_)));
        assert!(matches!(output.capture_state(), CaptureState::Truncated(_)));
        assert!(!output.is_failed());
        let read = MergedLog::read_plain(&path, None, 0, 4096).unwrap();
        assert_eq!(read.bytes, b"safe\n[REDACTED]\nnext generation\n");
        assert_eq!(capture.merged(), read.bytes);
        assert!(output.take_styled_output().truncated);
    }
}

#[test]
fn a_truncated_host_generation_can_spawn_a_safe_real_successor() {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let path = home.path().join("canonical.log");
    let output = CanonicalOutput::with_secrets(
        MergedLog::prepare_test(&path).unwrap(),
        vec![b"supersecret".to_vec()],
        4096,
        4096,
    )
    .unwrap();
    let spec = |script: &str| ProcessSpec {
        argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
        cwd: home.path().into(),
        env: BTreeMap::from([(
            "TOKEN".into(),
            EnvValue::Secret(SecretValue::new(b"supersecret".to_vec()).unwrap()),
        )]),
        grace: Duration::from_millis(10),
        lifetime: Lifetime::Open(OpenReason::DevServer),
        terminal: Terminal::None,
        label: "host generation".into(),
    };
    let mut first = Custody::spawn_logged_auxiliary(
        &mut run,
        spec("printf 'safe\\nsuper\\033]unfinished'; exec /bin/sleep 60"),
        &cx,
        output.clone(),
    )
    .unwrap();
    wait(|| {
        lock(&first.core).poll();
        output.tail() == b"safe\n"
    });
    // Deterministic drain-deadline boundary: close the generation's owned
    // descriptors while its parser still holds OSC and its redactor `super`.
    lock(&first.core).abandon_capture("drain deadline");
    // One budget per phase, as a caller mints one per operation: a single 5s
    // clock spent across two stops and the settle reports an expired budget
    // rather than the closure this proof is about.
    let cleanup = || cx.operation().cleanup(Duration::from_secs(5)).unwrap();
    let first_report = first.stop(&cleanup());
    if let Some(exit) = first_report.leader.verified() {
        first.complete(&mut run, *exit).unwrap();
    }
    assert!(matches!(first_report.capture, CaptureState::Truncated(_)));
    assert!(!output.is_failed());
    let mut next = Custody::spawn_logged_auxiliary(
        &mut run,
        spec("printf 'secret\\nnext generation\\n'"),
        &cx,
        output.clone(),
    )
    .unwrap();
    let exit = next.wait(cx.operation()).verified().copied();
    let next_report = next.stop(&cleanup());
    if let Some(exit) = exit {
        next.complete(&mut run, exit).unwrap();
    }
    output.finish().unwrap();
    run.settle(&cleanup(), &mut Strict).unwrap();
    assert_eq!(exit, Some(Exit { code: 0 }));
    assert!(matches!(
        first_report.group,
        Observed::Verified(..) | Observed::Absent(_)
    ));
    assert!(matches!(
        next_report.group,
        Observed::Verified(..) | Observed::Absent(_)
    ));
    assert!(matches!(output.capture_state(), CaptureState::Truncated(_)));
    assert_eq!(
        MergedLog::read_plain(&path, None, 0, 4096).unwrap().bytes,
        b"safe\n[REDACTED]\nnext generation\n"
    );
}

#[cfg(feature = "fault-injection")]
#[test]
fn managed_journal_readers_never_surface_a_failed_inflight_append() {
    use crate::fault::{self, Fault, Point};
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            fault::hook(None);
            fault::arm(None);
        }
    }
    for point in [
        Point::CaptureSync,
        Point::CaptureCommitAfterPublish,
        Point::CapturePendingRemoval,
    ] {
        let cx = cx();
        let capture = FakeCapture::new(home(), &cx, vec![]);
        {
            let mut core = lock(&capture.core);
            let log = core.logs[0].take().unwrap();
            core.canonical_output =
                Some(CanonicalOutput::for_run(log, vec![], cx.operation().limits()).unwrap());
        }
        capture.feed(STD, b"before\n");
        let root = capture.root.clone();
        let observed = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = observed.clone();
        let _reset = Reset;
        fault::hook(Some(Box::new(move |at| {
            if at == point {
                seen.set(true);
                let read = crate::run::read_log(
                    &self::cx().operation().observe().unwrap(),
                    &root,
                    id(),
                    1,
                    Stream::Stdout,
                    0,
                    4096,
                );
                let Observed::Verified(read, _) = read else {
                    panic!("the previous committed range stays readable during {at:?}: {read:?}");
                };
                assert_eq!(read.bytes, b"before\n");
            }
        })));
        fault::arm_point(point, Fault::Enospc);
        capture.feed(STD, b"unacknowledged\n");
        let fired = fault::fired();
        fault::hook(None);
        fault::arm(None);
        assert!(fired && observed.get());
        assert!(matches!(capture.capture(), CaptureState::Truncated(_)));
        assert_eq!(capture.log(&cx, STD), b"before\n");
        assert_eq!(capture.merged(), b"before\n");
    }
}

#[cfg(feature = "fault-injection")]
#[test]
fn managed_journal_reads_committed_bytes_during_append_and_drains_after_commit() {
    use crate::fault::{self, Point};
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            fault::hook(None);
        }
    }
    let cx = cx();
    let capture = FakeCapture::new(home(), &cx, vec![]);
    {
        let mut core = lock(&capture.core);
        let log = core.logs[0].take().unwrap();
        core.canonical_output =
            Some(CanonicalOutput::for_run(log, vec![], cx.operation().limits()).unwrap());
    }
    capture.feed(STD, b"before\n");
    let root = capture.root.clone();
    let seen = std::rc::Rc::new(std::cell::Cell::new(0));
    let observed = seen.clone();
    let _reset = Reset;
    fault::hook(Some(Box::new(move |at| {
        if matches!(at, Point::CaptureSync | Point::CaptureCommitAfterPublish) {
            observed.set(observed.get() + 1);
            let read = crate::run::read_log(
                &self::cx().operation().observe().unwrap(),
                &root,
                id(),
                1,
                STD,
                0,
                4096,
            );
            let Observed::Verified(read, _) = read else {
                panic!("committed output stays readable while the writer owns its guard: {read:?}");
            };
            assert_eq!(read.bytes, b"before\n");
            assert_eq!(read.end, 7);
        }
    })));
    capture.feed(STD, b"after\n");
    fault::hook(None);
    assert_eq!(seen.get(), 2);
    capture.close();
    let read = crate::run::read_log(
        &cx.operation().observe().unwrap(),
        &capture.root,
        id(),
        1,
        STD,
        7,
        4096,
    );
    let Observed::Verified(read, _) = read else {
        panic!("the final drain reads the newly committed remainder: {read:?}");
    };
    assert_eq!(read.from, 7);
    assert_eq!(read.bytes, b"after\n");
    assert_eq!(read.end, 13);
    assert!(!read.truncated);
}

#[test]
fn merged_append_failure_withholds_all_capture_fanout() {
    let cx = cx();
    let capture = FakeCapture::new(home(), &cx, vec![]);
    let path = capture._home.path().join("canonical.log");
    {
        let mut core = lock(&capture.core);
        core.canonical_output = Some(
            CanonicalOutput::with_secrets(
                MergedLog::prepare_test(&path).unwrap(),
                vec![],
                4096,
                4096,
            )
            .unwrap(),
        );
    }
    crate::fault::arm_point(
        crate::fault::Point::CaptureWrite,
        crate::fault::Fault::Enospc,
    );
    capture.feed(STD, b"must not acknowledge\n");
    crate::fault::arm(None);
    // The destination stays failed even if the filesystem would now accept
    // the next chunk; no holes or duplicated retries enter live capture.
    capture.feed(ERR, b"must not resume\n");
    capture.close();
    assert_eq!(std::fs::read(&path).unwrap(), b"");
    assert!(capture.merged().is_empty());
    assert!(capture.tail().is_empty());
    let (stdout, stderr) = capture.streams();
    assert!(stdout.is_empty() && stderr.is_empty());
    assert!(matches!(capture.capture(), CaptureState::Truncated(_)));
    assert_eq!(MergedLog::identity(&path).unwrap().length, 0);
}

#[test]
fn writer_styles_are_redacted_and_masked_ranges_lose_style() {
    use effigy_core::terminal_text::Style;
    let cx = cx();
    let capture = FakeCapture::new(home(), &cx, vec![]);
    let path = capture._home.path().join("canonical.log");
    {
        let mut core = lock(&capture.core);
        core.canonical_output = Some(
            CanonicalOutput::with_secrets(
                MergedLog::prepare_test(&path).unwrap(),
                vec![b"supersecret".to_vec()],
                4096,
                4096,
            )
            .unwrap(),
        );
    }
    for byte in b"\x1b[32mready\x1b[31m super\x1b[1msecret\x1b[0m caf\xc3\xa9\n" {
        capture.feed(STD, &[*byte]);
    }
    capture.close();
    let core = lock(&capture.core);
    let styles = core.canonical_output.as_ref().unwrap().take_styled_output();
    let spans: Vec<_> = styles
        .chunks
        .iter()
        .flat_map(|chunk| &chunk.spans)
        .collect();
    let visible: String = spans.iter().map(|span| span.text.as_str()).collect();
    assert_eq!(visible, "ready [REDACTED] café\n");
    assert_eq!(visible.as_bytes(), std::fs::read(&path).unwrap());
    assert!(spans
        .iter()
        .any(|span| span.text.contains('r') && span.style != Style::default()));
    let masked: String = spans
        .iter()
        .filter(|span| span.style == Style::default())
        .map(|span| span.text.as_str())
        .collect();
    assert!(masked.contains("[REDACTED]"));
}

#[test]
fn every_durable_plain_prefix_is_complete_utf8() {
    let cx = cx();
    let capture = FakeCapture::new(home(), &cx, vec![]);
    let path = capture._home.path().join("canonical.log");
    {
        let mut core = lock(&capture.core);
        core.canonical_output = Some(
            CanonicalOutput::with_secrets(
                MergedLog::prepare_test(&path).unwrap(),
                vec!["x�".as_bytes().to_vec()],
                4096,
                4096,
            )
            .unwrap(),
        );
    }
    for byte in "xé is visible and safe\n".as_bytes() {
        capture.feed(STD, &[*byte]);
        let bytes = std::fs::read(&path).unwrap();
        assert!(std::str::from_utf8(&bytes).is_ok());
        assert!(!String::from_utf8_lossy(&bytes).contains("x�"));
    }
    capture.close();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        "xé is visible and safe\n".as_bytes()
    );
}

#[test]
fn unrelated_live_lines_do_not_wait_for_long_secret_lookahead() {
    let mut redactor = Redactor::new(vec![vec![b'x'; 4096]]);
    assert_eq!(redactor.push(b"server ready\n", false), b"server ready\n");
    assert!(redactor.push(b"xxx", false).is_empty());
    assert_eq!(redactor.push(b"!\n", false), b"xxx!\n");
}

#[test]
fn managed_standard_capture_keeps_merged_order_styles_and_complete_utf8_reads() {
    let cx = cx();
    let capture = FakeCapture::new(home(), &cx, vec![]);
    {
        let mut core = lock(&capture.core);
        core.canonical_output = Some(
            CanonicalOutput::for_run(
                core.logs[0].take().unwrap(),
                vec![b"supersecret".to_vec()],
                cx.operation().limits(),
            )
            .unwrap(),
        );
    }
    capture.feed(STD, b"\x1b[32mready\x1b[0m super");
    capture.feed(ERR, "secret\nété\n".as_bytes());
    capture.close();
    let expected = "ready [REDACTED]\nété\n".as_bytes();
    assert_eq!(capture.log(&cx, STD), expected);
    assert!(capture.log(&cx, ERR).is_empty());
    assert_eq!(capture.merged(), expected);
    assert_eq!(capture.tail(), expected);
    assert_eq!(capture.excerpt().as_bytes(), expected);
    let observe = cx.operation().observe().unwrap();
    let mut offset = 0;
    let mut seen = Vec::new();
    while offset < expected.len() as u64 {
        let Observed::Verified(read, _) =
            crate::run::read_log(&observe, &capture.root, id(), 1, STD, offset, 3)
        else {
            panic!("plain read failed");
        };
        assert!(!read.bytes.is_empty());
        assert!(std::str::from_utf8(&read.bytes).is_ok());
        offset = read.from + read.bytes.len() as u64;
        seen.extend(read.bytes);
    }
    assert_eq!(seen, expected);
}

/// One drain commits at most one bounded window per stream, not one append
/// per read (effigy#558): a full pipe used to pay the append-and-provenance
/// dance up to sixteen times per drain, which made a capture burst slower
/// than its observer's committed-extent bound under shared I/O load. The
/// fault hook counts durable appends (one `CaptureSync` per commit); fake
/// pipes keep read counts, arrival order and the final bytes deterministic.
#[cfg(feature = "fault-injection")]
#[test]
fn a_full_drain_commits_one_window_per_stream() {
    use crate::fault::{self, Point};
    use std::cell::Cell;
    use std::rc::Rc;
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            fault::hook(None);
            fault::arm(None);
        }
    }
    let home = home();
    let path = home.path().join("canonical.log");
    let output =
        CanonicalOutput::with_secrets(MergedLog::prepare_test(&path).unwrap(), vec![], 4096, 4096)
            .unwrap();
    let pid = std::process::id();
    let receipt = ProcessReceipt {
        identity: crate::ident::process_identity(pid)
            .verified()
            .expect("own process identity")
            .clone(),
        pgid: pid,
        nonce: "drain-window".into(),
        grace_millis: 20,
    };
    let (stdout_read, stdout_write) = spawn::pipe().unwrap();
    let (stderr_read, stderr_write) = spawn::pipe().unwrap();
    for fd in [&stdout_read, &stderr_read, &stdout_write, &stderr_write] {
        // SAFETY: live pipe end and a supported descriptor flag. The write
        // end stays nonblocking so the fill observes capacity as WouldBlock
        // instead of waiting forever for a drain that has not started.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            panic!("nonblocking capture pipe");
        }
    }
    // Fill both pipes with a bounded burst: more than one read's worth, so
    // the old per-read commits multiplied, and less than the 64 KiB styled
    // window, so both commits stay in the window the pane matches.
    fn fill(fd: &std::os::fd::OwnedFd, line: &str) -> Vec<u8> {
        let budget = 3 * 8192;
        let mut written = Vec::new();
        while written.len() < budget {
            let mut chunk = line.as_bytes().repeat(64);
            chunk.truncate(8192);
            // SAFETY: live nonblocking pipe write end and an initialized slice.
            let count = unsafe { libc::write(fd.as_raw_fd(), chunk.as_ptr().cast(), chunk.len()) };
            if count < 0 {
                let error = io::Error::last_os_error();
                assert!(
                    matches!(error.kind(), io::ErrorKind::WouldBlock),
                    "pipe fill failed: {error}"
                );
                break;
            }
            written.extend_from_slice(&chunk[..count as usize]);
        }
        assert!(
            written.len() >= 2 * 8192,
            "a full pipe spans at least two reads"
        );
        written
    }
    let stdout_bytes = fill(&stdout_write, "stdout window payload 0123456789\n");
    let stderr_bytes = fill(&stderr_write, "stderr window payload 0123456789\n");
    let mut core = ProcessCore {
        receipt,
        interpolation: None,
        anchor: None,
        logs: [None, None],
        canonical_output: Some(output.clone()),
        output: VecDeque::new(),
        streams: [VecDeque::new(), VecDeque::new()],
        queue_max: 4096,
        output_truncated: false,
        source_capture: false,
        stdout: Some(stdout_read),
        stderr: Some(stderr_read),
        stdin: None,
        pipeline: OutputPipeline::new(vec![]),
        tail: VecDeque::new(),
        tail_max: 4096,
        capture: CaptureState::Complete,
        exit: None,
        reaped: false,
        deadline: None,
        terminal: None,
        pty: false,
        registration: None,
        capture_eof_sent: false,
    };
    let commits = Rc::new(Cell::new(0u32));
    let counted = commits.clone();
    fault::hook(Some(Box::new(move |at| {
        if at == Point::CaptureSync {
            counted.set(counted.get() + 1);
        }
    })));
    let _reset = Reset;
    core.drain();
    fault::hook(None);
    assert_eq!(commits.get(), 2, "one durable commit per stream per drain");
    let read_identity = MergedLog::identity(&path).unwrap();
    let expected = [stdout_bytes, stderr_bytes].concat();
    assert_eq!(read_identity.length as usize, expected.len());
    let mut got = Vec::new();
    let mut offset = 0u64;
    while (offset as usize) < expected.len() {
        let read =
            MergedLog::read_plain(&path, Some(read_identity.identity), offset, 64 * 1024).unwrap();
        assert_eq!(read.from, offset);
        assert!(!read.bytes.is_empty());
        got.extend_from_slice(&read.bytes);
        offset = read.from + read.bytes.len() as u64;
    }
    assert_eq!(got, expected, "drain bytes arrive in pipe order");
    assert!(!output.is_failed());
    assert_eq!(output.capture_state(), CaptureState::Complete);
    drop(core);
}

/// A child that writes just before exiting can land its bytes between one poll
/// turn's drain and that turn's exit check: the drain sees `WouldBlock`, the
/// reap then reports `Verified`, and a caller that stops on the exit takes only
/// what the core already committed. `poll` drains again before reporting that
/// exit, so those bytes are captured, and it still stops at `WouldBlock`
/// instead of waiting for a writer that outlives the child (effigy#1076).
#[cfg(feature = "fault-injection")]
#[test]
fn a_poll_that_observes_the_exit_keeps_the_output_written_just_before_it() {
    use std::cell::Cell;
    use std::rc::Rc;
    let pid = std::process::id();
    let receipt = ProcessReceipt {
        identity: crate::ident::process_identity(pid)
            .verified()
            .expect("own process identity")
            .clone(),
        pgid: pid,
        nonce: "poll-post-exit".into(),
        grace_millis: 20,
    };
    let (stdout_read, stdout_write) = spawn::pipe().unwrap();
    let (stderr_read, stderr_write) = spawn::pipe().unwrap();
    for fd in [&stdout_read, &stderr_read] {
        // SAFETY: live pipe end and a supported descriptor flag.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            panic!("nonblocking capture pipe");
        }
    }
    let mut core = ProcessCore {
        receipt,
        interpolation: None,
        anchor: None,
        logs: [None, None],
        canonical_output: None,
        output: VecDeque::new(),
        streams: [VecDeque::new(), VecDeque::new()],
        queue_max: 4096,
        output_truncated: false,
        source_capture: false,
        stdout: Some(stdout_read),
        stderr: Some(stderr_read),
        stdin: None,
        pipeline: OutputPipeline::new(vec![]),
        tail: VecDeque::new(),
        tail_max: 4096,
        capture: CaptureState::Complete,
        // The exit is already proven, so this turn's drain runs first and the
        // pipe is still empty when it ends.
        exit: Some(Exit { code: 0 }),
        reaped: false,
        deadline: None,
        terminal: None,
        pty: false,
        registration: None,
        capture_eof_sent: false,
    };
    let late = b"written as the child exited\n";
    let written = Rc::new(Cell::new(false));
    let armed = written.clone();
    let fd = stdout_write.as_raw_fd();
    let _reset = PollBeforeExitReset;
    set_poll_before_exit_hook(Some(Box::new(move || {
        if !armed.replace(true) {
            // SAFETY: live blocking pipe write end and an initialized slice.
            let count = unsafe { libc::write(fd, late.as_ptr().cast(), late.len()) };
            assert_eq!(count, late.len() as isize, "write in the exit gap");
        }
    })));
    assert!(
        matches!(core.poll(), Observed::Verified(..)),
        "the exit is observed"
    );
    set_poll_before_exit_hook(None);
    assert!(written.get(), "the bytes were written in the exit gap");
    assert_eq!(
        core.streams[0].iter().copied().collect::<Vec<u8>>(),
        late,
        "output written just before the exit is still captured"
    );
    assert!(core.streams[1].is_empty(), "the other stream saw nothing");
    assert!(
        core.stdout.is_some(),
        "a live writer keeps the pipe open, so the drain stops at WouldBlock"
    );
    drop(stdout_write);
    drop(stderr_write);
}

#[test]
fn source_capture_exit_interleaving() {
    for mode in ["complete", "overflow", "deadline"] {
        source_capture_case(mode);
    }
}
fn source_capture_case(mode: &str) {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let mut child = Custody::spawn(
        &mut run,
        ProcessSpec {
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "read line; printf 'owned pipe output\n'".into(),
            ],
            cwd: home.path().into(),
            env: BTreeMap::new(),
            grace: Duration::from_millis(20),
            lifetime: Lifetime::Finite(Duration::from_secs(5)),
            terminal: Terminal::Pipe,
            label: "capture boundary proof".into(),
        },
        &cx,
    )
    .unwrap();
    let pid = child.identity().identity.pid;
    eprintln!("fixture pid={pid} started");
    {
        let mut core = lock(&child.core);
        core.drain(); // First nonblocking drain, while the producer waits on stdin.
        core.write_stdin(b"go\n", Instant::now() + Duration::from_secs(5))
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(core.poll_exit(), Observed::Verified(..)) {
                break;
            }
            assert!(Instant::now() < deadline, "child exit not observed");
            std::thread::yield_now();
        }
    }
    assert!(
        lock(&child.core).output.is_empty(),
        "pre-exit drain saw no bytes"
    );
    let exit = lock(&child.core).exit.unwrap();
    if mode == "overflow" {
        lock(&child.core).queue_max = 1;
    } else if mode == "deadline" {
        lock(&child.core).deadline = Some(Instant::now());
    }
    let captured = child.finish_source_capture(cx.operation());
    match mode {
        "complete" => {
            captured.unwrap();
            assert_eq!(child.take_output(), b"owned pipe output\n");
        }
        "overflow" => assert!(captured.unwrap_err().contains("truncated")),
        "deadline" => assert!(captured.unwrap_err().contains("deadline")),
        _ => unreachable!(),
    }
    child.complete(&mut run, exit).unwrap();
    run.finish(crate::outcome::WorkloadOutcome::Succeeded)
        .unwrap();
    let report = child.stop(&cx.operation().cleanup(Duration::from_secs(5)).unwrap());
    eprintln!("fixture pid={pid} exit={exit:?} closure={:?}", report.group);
    assert!(report.group.verified().is_some());
    run.settle(
        &cx.operation().cleanup(Duration::from_secs(5)).unwrap(),
        &mut Strict,
    )
    .unwrap();
}

#[test]
fn anchor_refusal_categories_keep_short_circuit_order_and_bounded_rendering() {
    use crate::ident::ProcessState;
    use std::cell::RefCell;
    let cells = [
        ("generation", "absent"),
        ("generation", "replaced"),
        ("generation", "unreadable"),
        ("state", "absent"),
        ("state", "unreadable"),
        ("state", "zombie"),
        ("nonce", "missing"),
        ("nonce", "unparsable"),
        ("nonce", "unreadable"),
        ("nonce", "mismatch"),
        ("birth", "boot-mismatch"),
        ("birth", "birth-order-or-kind"),
        ("current-group", "unreadable"),
        ("current-group", "mismatch"),
    ];
    for (stage, category) in cells {
        let calls = RefCell::new(Vec::new());
        let failure = anchor::verify_with(
            || {
                calls.borrow_mut().push("generation");
                match (stage, category) {
                    ("generation", "absent") => {
                        Observed::Absent(AbsenceProof::NoSuchProcess { pid: 1 })
                    }
                    ("generation", "replaced") => {
                        Observed::Absent(AbsenceProof::StartIdentityDiffers { pid: 1 })
                    }
                    ("generation", _) => Observed::Unknown(unknown("secret raw error")),
                    _ => Observed::Verified((), evidence()),
                }
            },
            || {
                calls.borrow_mut().push("state");
                match (stage, category) {
                    ("state", "absent") => Observed::Absent(AbsenceProof::NoSuchProcess { pid: 1 }),
                    ("state", "unreadable") => Observed::Unknown(unknown("secret raw error")),
                    ("state", _) => Observed::Verified(ProcessState::Zombie, evidence()),
                    _ => Observed::Verified(ProcessState::Stopped, evidence()),
                }
            },
            || {
                calls.borrow_mut().push("nonce");
                if stage == "nonce" {
                    if category == "mismatch" {
                        Ok(false)
                    } else {
                        Err(category)
                    }
                } else {
                    Ok(true)
                }
            },
            || {
                calls.borrow_mut().push("birth");
                if stage == "birth" {
                    Err(category)
                } else {
                    Ok(())
                }
            },
            || {
                calls.borrow_mut().push("current-group");
                if category == "unreadable" {
                    -1
                } else {
                    2
                }
            },
            1,
        )
        .err()
        .unwrap();
        assert_eq!(failure.stage, stage);
        assert_eq!(failure.category, category);
        let order = ["generation", "state", "nonce", "birth", "current-group"];
        let end = order.iter().position(|s| *s == stage).unwrap();
        assert_eq!(*calls.borrow(), order[..=end]);
        for path in ["verified-anchor", "fallback"] {
            for result in ["positive", "live", "unproven", "inventory-error"] {
                let detail = anchor::ClosureDetail {
                    path,
                    result,
                    role: "anchor",
                };
                for selected in [libc::SIGTERM, libc::SIGKILL] {
                    for attempt in [selected, libc::SIGCONT] {
                        let reason = unknown(format!(
                            "{UNPROVEN_GROUP_CLOSURE}; anchor={stage}:{category}"
                        ));
                        let rendered = anchor::recovery_refusal(
                            &reason,
                            anchor::SignalFailure {
                                verification: Some(failure),
                                stage: "anchor-verification",
                            },
                            selected,
                            attempt,
                            detail,
                        );
                        let text = rendered;
                        assert!(text.starts_with("unproven group closure; anchor="));
                        assert!(text.contains(&format!("closure={path}:{result} row=anchor")));
                        assert!(text.len() < 256);
                        assert!(!text.contains("secret"));
                    }
                }
            }
        }
    }
    let detail = anchor::ClosureDetail {
        path: "fallback",
        result: "unproven",
        role: "other",
    };
    for (reason, category) in [
        (UnknownReason::PermissionDenied, "permission-denied"),
        (unknown("private raw inventory error"), "inconsistent"),
        (
            UnknownReason::Unparsable("private raw identity error".into()),
            "unparsable",
        ),
    ] {
        for stage in ["inventory", "member-identity", "member-signal"] {
            let original = reason.clone();
            let text = anchor::recovery_refusal(
                &reason,
                anchor::SignalFailure {
                    verification: None,
                    stage,
                },
                libc::SIGTERM,
                libc::SIGCONT,
                detail,
            );
            assert_eq!(reason, original);
            assert_eq!(
                settle_recovery(Observed::Unknown(reason.clone()), Some(text.clone())),
                (EffectState::Residue, Some(text.clone()))
            );
            assert!(text.contains(&format!("refusal={stage}:{category}")));
            assert!(text.contains("anchor=verified-at-entry"));
            assert!(text.contains("stop=TERM attempt=CONT closure=fallback:unproven row=other"));
            assert!(!text.contains("private"));
            assert!(text.len() < 256);
        }
    }
}

#[test]
fn anchor_closure_details_use_the_existing_inventory_and_generation_accounting() {
    let a = ProcessIdentity {
        pid: 100,
        boot: serde_json::from_value(serde_json::json!("controlled-boot")).unwrap(),
        start: crate::ident::ProcessStartIdentity::LinuxTicks(10),
    };
    let mut leader = a.clone();
    leader.pid += 1;
    let mut other = a.clone();
    other.pid += 2;
    for path in ["verified-anchor", "fallback"] {
        for (rows, expected, role) in [
            (vec![], "positive", "none"),
            (
                vec![platform::MembershipRow::NotLive(a.pid)],
                "positive",
                "none",
            ),
            (
                vec![platform::MembershipRow::Live(a.clone())],
                "live",
                "anchor",
            ),
            (
                vec![platform::MembershipRow::Unproven(leader.pid)],
                "unproven",
                "leader",
            ),
            (
                vec![platform::MembershipRow::Unproven(other.pid)],
                "unproven",
                "other",
            ),
            (
                vec![
                    platform::MembershipRow::Unproven(a.pid),
                    platform::MembershipRow::Live(other.clone()),
                ],
                "live",
                "other",
            ),
        ] {
            let detail = anchor::ClosureDetail {
                path,
                result: "positive",
                role: "none",
            };
            let (observed, detail) =
                platform::closure_inventory(Ok(rows), &[], Some(&a), Some(&leader), detail);
            assert_eq!(detail.result, expected);
            assert_eq!(detail.role, role);
            assert_eq!(
                matches!(observed, Observed::Verified(..)),
                expected == "positive"
            );
        }
        let detail = anchor::ClosureDetail {
            path,
            result: "positive",
            role: "none",
        };
        let (observed, detail) = platform::closure_inventory(
            Err(io::Error::other("private raw error")),
            &[],
            Some(&a),
            None,
            detail,
        );
        assert!(matches!(observed, Observed::Unknown(_)));
        assert_eq!(detail.result, "inventory-error");
        let detail = anchor::ClosureDetail {
            path,
            result: "positive",
            role: "none",
        };
        let (observed, detail) = platform::closure_inventory(
            Ok(vec![
                platform::MembershipRow::Live(a.clone()),
                platform::MembershipRow::Unproven(leader.pid),
            ]),
            &[&a, &leader],
            Some(&a),
            Some(&leader),
            detail,
        );
        assert!(matches!(observed, Observed::Verified(..)));
        assert_eq!(detail.result, "positive");
    }
}

#[test]
fn anchored_recovery_journal_detail_cannot_turn_unknown_into_release() {
    for observation in [
        Observed::Verified(Closure, evidence()),
        Observed::Absent(AbsenceProof::GroupEmpty { pgid: 100 }),
    ] {
        assert_eq!(
            settle_recovery(observation, None),
            (EffectState::Released, None)
        );
    }
    let reason = UnknownReason::PermissionDenied;
    assert_eq!(
        settle_recovery(Observed::Unknown(reason.clone()), None),
        (EffectState::Residue, Some(reason.to_string()))
    );
}

/// Launch a leader in an anchored group, optionally stopping and reaping it
/// so the anchor is the group's only member. The anchor is pinned with SIGSTOP
/// so it cannot retire itself before the stop under test observes it.
fn anchored_group_with_pinned_anchor(
    stop_leader: bool,
) -> (
    spawn::Blocked,
    ProcessReceipt,
    ProcessIdentity,
    AnchorFixture,
) {
    let home = home();
    let cx = cx();
    let spec = ProcessSpec {
        // A direct leader cannot fork an unrecorded sleep during the window
        // between exec acknowledgement and this fixture's leader kill.
        argv: vec!["/bin/sleep".into(), "30".into()],
        cwd: home.path().into(),
        env: BTreeMap::new(),
        grace: Duration::from_millis(10),
        lifetime: Lifetime::Finite(Duration::from_secs(60)),
        terminal: Terminal::None,
        label: "anchor retirement".into(),
    };
    let image = crate::supervise::anchor::Image::prepare(&executable()).unwrap();
    let mut child = spawn::Blocked::fork(
        &spec,
        "anchor-retirement",
        cx.operation(),
        &image,
        None,
        None,
    )
    .unwrap();
    let anchor = fixture_identity(child.anchor.unwrap());
    let r = ProcessReceipt {
        identity: fixture_identity(child.pid),
        pgid: child.pid,
        nonce: "anchor-retirement".into(),
        grace_millis: 10,
    };
    let fixture = AnchorFixture(vec![r.identity.clone(), anchor.clone()]);
    child.go().unwrap();
    child.executed(cx.operation()).unwrap();
    // SAFETY: the pid is an anchor this test launched and still owns.
    unsafe { libc::kill(anchor.pid as i32, libc::SIGSTOP) };
    if stop_leader {
        // SAFETY: the pid is the leader this test launched; SIGKILL is its owner's stop.
        unsafe { libc::kill(child.pid as i32, libc::SIGKILL) };
        while spawn::reap(r.identity.pid).unwrap().is_none() {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    (child, r, anchor, fixture)
}

// Regression control for the release closure refusal (certified-candidate run):
// the anchor exits between the stop's liveness check and its kill. Its kill is
// then refused as "member generation unverified". The retired anchor is not a
// refusal by itself: the group, observed afresh, decides closure.
#[test]
fn milestone_130acca8_anchor_retired_between_liveness_and_kill_still_closes_the_group() {
    let (_child, r, anchor, _fixture) = anchored_group_with_pinned_anchor(true);
    anchor::seam::arm(anchor.pid, anchor::seam::Authority::RetireAnchor);
    let closed = anchor::stop(
        &r,
        Some(&anchor),
        &cx().operation().cleanup(Duration::from_secs(10)).unwrap(),
    );
    anchor::seam::disarm();
    assert!(
        matches!(closed, Observed::Verified(..) | Observed::Absent(_)),
        "a retired anchor leaves a closed group: {closed:?}"
    );
}

// A running anchor closes itself once its workload is gone. It must not race
// a second kill authority check against its disappearing nonce evidence.
#[test]
fn active_anchor_retires_without_a_second_kill_authority_check() {
    let (_child, r, anchor, _fixture) = anchored_group_with_pinned_anchor(false);
    assert!(matches!(
        platform::numeric(anchor.pid, false, libc::SIGCONT),
        Observed::Verified(..)
    ));
    wait(|| {
        matches!(
            crate::ident::process_state(anchor.pid),
            Observed::Verified(crate::ident::ProcessState::Active, _)
        )
    });
    assert!(anchor::verified(&r, &anchor));
    // The live direct child stays unreaped and pins the group. The anchor
    // cannot self-retire before stop chooses its active-anchor strategy.
    assert!(spawn::peek(r.identity.pid).unwrap().is_none());
    anchor::seam::arm(anchor.pid, anchor::seam::Authority::RefuseLive);
    let reached = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let recorded = reached.clone();
    let leader = r.identity.pid;
    crate::fault::hook(Some(Box::new(move |point| {
        if point == crate::fault::Point::AnchorStopped {
            // Only the new no-kill strategy reaches this point: the old kill
            // invokes RefuseLive and returns before it. Now let the pinned
            // workload end, allowing the real anchor to retire itself.
            assert!(matches!(
                platform::numeric(leader, false, libc::SIGKILL),
                Observed::Verified(..)
            ));
            recorded.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    })));
    let closed = anchor::stop(
        &r,
        Some(&anchor),
        &cx().operation().cleanup(Duration::from_secs(10)).unwrap(),
    );
    crate::fault::hook(None);
    assert!(reached.load(std::sync::atomic::Ordering::SeqCst));
    anchor::seam::disarm();
    assert!(
        matches!(closed, Observed::Verified(..) | Observed::Absent(_)),
        "{closed:?}"
    );
    wait(|| spawn::reap(r.identity.pid).unwrap().is_some());
}

// Negative control: a kill refused while the anchor is still live stays
// refused. Only a retired anchor may be passed over.
#[test]
fn milestone_130acca8_live_anchor_refused_kill_still_refuses_closure() {
    let (_child, r, anchor, _fixture) = anchored_group_with_pinned_anchor(true);
    anchor::seam::arm(anchor.pid, anchor::seam::Authority::RefuseLive);
    let closed = anchor::stop(
        &r,
        Some(&anchor),
        &cx().operation().cleanup(Duration::from_secs(10)).unwrap(),
    );
    anchor::seam::disarm();
    match closed {
        Observed::Unknown(UnknownReason::Inconsistent(message)) => {
            assert_eq!(message, "member generation unverified");
        }
        other => panic!("a live anchor's refused kill must refuse closure: {other:?}"),
    }
    // SAFETY: the pid is the anchor this test launched; it is still ours to stop.
    unsafe { libc::kill(anchor.pid as i32, libc::SIGKILL) };
}

#[test]
fn milestone_130acca8_only_a_retirement_cause_passes_over_the_authority_refusal() {
    let authority = UnknownReason::Inconsistent(platform::MEMBER_UNVERIFIED.into());
    let cause = |stage: &'static str, category: &'static str| {
        Some(anchor::VerificationFailure { stage, category })
    };
    for retired in [
        cause("generation", "absent"),
        cause("state", "absent"),
        cause("state", "zombie"),
    ] {
        assert!(anchor::refused_by_retirement(&authority, retired));
    }
    // Each of these is the anchor's own recorded cause for a refusal, not a
    // retirement. A reused pid is never taken as the anchor's exit.
    for other in [
        cause("nonce", "mismatch"),
        cause("current-group", "mismatch"),
        cause("birth", "birth-order-or-kind"),
        cause("generation", "replaced"),
        cause("state", "unreadable"),
        None,
    ] {
        assert!(!anchor::refused_by_retirement(&authority, other));
    }
    let retired = cause("state", "zombie");
    for other in [
        UnknownReason::PermissionDenied,
        UnknownReason::Inconsistent("unrelated refusal".into()),
        UnknownReason::TimedOut {
            phase: "group closure".into(),
        },
    ] {
        assert!(!anchor::refused_by_retirement(&other, retired));
    }
}

#[test]
fn milestone_130acca8_only_exited_anchors_count_as_retired() {
    use crate::ident::ProcessState;
    let unknown = || Observed::Unknown(UnknownReason::Injected);
    assert!(anchor::seam::retired(&Observed::Absent(
        AbsenceProof::NoSuchProcess { pid: 1 }
    )));
    assert!(anchor::seam::retired(&Observed::Verified(
        ProcessState::Zombie,
        Evidence::new("test".into(), None).unwrap()
    )));
    for live in [ProcessState::Active, ProcessState::Stopped] {
        assert!(!anchor::seam::retired(&Observed::Verified(
            live,
            Evidence::new("test".into(), None).unwrap()
        )));
    }
    assert!(!anchor::seam::retired(&unknown()));
}

/// Stop a leader that has already exited, with its anchor pinned so the anchor
/// cannot retire before the stop observes it. The seam decides only the
/// anchor's kill; the signal phase and the group loop run for real.
fn exited_leader_stop(retire_anchor: bool) -> (StopReport, AnchorFixture) {
    let home = home();
    let cx = cx();
    let root = StateRoot::effects(&cx, home.path()).unwrap();
    let mut run = begin(&cx, &root).unwrap();
    let mut child = Custody::spawn(
        &mut run,
        ProcessSpec {
            argv: vec!["/bin/sleep".into(), "1".into()],
            cwd: home.path().into(),
            env: BTreeMap::new(),
            grace: Duration::from_millis(10),
            lifetime: Lifetime::Finite(Duration::from_secs(60)),
            terminal: Terminal::None,
            label: "exited leader".into(),
        },
        &cx,
    )
    .unwrap();
    let anchor = child.anchor().expect("recorded anchor");
    // Owned before the anchor is pinned, so a failed assertion still stops it.
    let fixture = AnchorFixture(vec![anchor.clone()]);
    // SAFETY: the pid is an anchor this test launched and still owns.
    unsafe { libc::kill(anchor.pid as i32, libc::SIGSTOP) };
    let deadline = Instant::now() + Duration::from_secs(10);
    while !matches!(child.poll(), Observed::Verified(..)) {
        assert!(Instant::now() < deadline, "the leader exits");
        std::thread::sleep(Duration::from_millis(5));
    }
    let action = if retire_anchor {
        anchor::seam::Authority::RetireAnchor
    } else {
        anchor::seam::Authority::RefuseLive
    };
    anchor::seam::arm(anchor.pid, action);
    let report = child.stop(&cx.operation().cleanup(Duration::from_secs(30)).unwrap());
    anchor::seam::disarm();
    (report, fixture)
}

// Causal control: the refused kill of a live anchor, through a real stop, yields
// the recorded residue shape: leader verified; group inconsistent; residue
// [no live workload member, no live workload member, other]. It reproduces that
// signature from the same mechanism. It does not prove the historical
// occurrence's raw reason, which was never retained.
#[test]
fn milestone_130acca8_refused_anchor_kill_reproduces_the_recorded_residue_shape() {
    let (report, fixture) = exited_leader_stop(false);
    assert!(
        matches!(report.leader, Observed::Verified(..)),
        "the recorded leader is verified: {report:?}"
    );
    assert!(
        matches!(
            &report.group,
            Observed::Unknown(UnknownReason::Inconsistent(message))
                if message == platform::MEMBER_UNVERIFIED
        ),
        "the group is inconsistent with the authority refusal: {report:?}"
    );
    let shape: Vec<&str> = report
        .residue
        .iter()
        .map(|reason| match reason {
            UnknownReason::Inconsistent(message) => message.as_str(),
            _ => "other-category",
        })
        .collect();
    assert_eq!(
        shape,
        [
            "no live workload member to signal",
            "no live workload member to signal",
            platform::MEMBER_UNVERIFIED,
        ],
        "{report:?}"
    );
    assert!(matches!(report.capture, CaptureState::Complete));
    // Causal pin: the kill was refused, so the stopped anchor is still alive
    // under the same identity after the stop.
    assert!(
        platform::generation(&fixture.0[0]).verified().is_some(),
        "a refused kill must not deaden the anchor"
    );
}

// Regression control: the same stop, with the anchor retiring inside its kill,
// closes the group and clears the residue. The retirement is the refusal's own
// recorded cause.
#[test]
fn milestone_130acca8_retired_anchor_kill_closes_the_recorded_shape() {
    let (report, fixture) = exited_leader_stop(true);
    assert!(
        matches!(report.group, Observed::Verified(..) | Observed::Absent(_)),
        "a retired anchor leaves a closed group: {report:?}"
    );
    assert!(report.residue.is_empty(), "{report:?}");
    assert!(report.leader.verified().is_some(), "{report:?}");
    // Causal pin: the seam's SIGKILL landed, so the anchor is gone.
    assert!(
        platform::generation(&fixture.0[0]).verified().is_none(),
        "a retired anchor must not survive the kill"
    );
}

/// A child this test started; killed and reaped however the test ends.
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Regression control: a member whose own group is not the anchored group is
// refused before the signal, and it survives. The anchor verifies, so the
// anchor's group check alone would have authorised a signal to it. The member
// starts outside the anchored group because a process cannot join a group that
// owns another session (EPERM); only the member's own group read decides here.
#[test]
fn milestone_130acca8_member_that_left_the_group_is_refused_before_signal() {
    let (_child, r, anchor, _fixture) = anchored_group_with_pinned_anchor(true);
    let mut member = ChildGuard(
        Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("member"),
    );
    let identity = fixture_identity(member.0.id());
    assert_ne!(
        unsafe { libc::getpgid(member.0.id() as i32) },
        r.pgid as i32,
        "the member is outside the anchored group"
    );
    let refused = anchor::member_signal(&r, &anchor, &identity, libc::SIGTERM);
    assert!(
        matches!(
            &refused,
            Observed::Unknown(UnknownReason::Inconsistent(message))
                if message == platform::MEMBER_UNVERIFIED
        ),
        "a member outside the group is refused: {refused:?}"
    );
    assert!(
        member.0.try_wait().expect("member status").is_none(),
        "the refused member is not signalled"
    );
}

#[test]
fn reserved_fd_mapping_preserves_sources_above_ordered_destinations() {
    let (reader, _writer) = spawn::pipe().unwrap();
    for optional in 0u32..8 {
        let sources = std::array::from_fn(|slot| {
            (slot < 5 || optional & (1 << (slot - 5)) != 0).then_some(reader.as_raw_fd())
        });
        let mapping = spawn::prepare_fds(sources).unwrap();
        let expected = [0, 1, 2, 3, 4, 5, 10, 11]
            .into_iter()
            .zip(sources)
            .filter_map(|(fd, source)| source.map(|_| fd));
        assert!(mapping.iter().map(|(_, fd)| *fd).eq(expected));
        for (source, _) in mapping {
            assert!(source.as_raw_fd() > 11);
            // SAFETY: observes flags on a live, uniquely owned prepared source.
            assert_eq!(
                unsafe { libc::fcntl(source.as_raw_fd(), libc::F_GETFD) },
                libc::FD_CLOEXEC
            );
        }
    }
}

#[test]
fn process_intent_identity_is_typed_not_derived_debug_text() {
    // The intent digest is a stored identity. It must name the lifetime
    // variant and its exact value itself, so a derived `Debug` rendering is
    // never part of it.
    let mut spec = ProcessSpec {
        argv: vec!["/bin/true".into()],
        cwd: std::path::PathBuf::from("/tmp"),
        env: BTreeMap::new(),
        grace: Duration::from_millis(1500),
        lifetime: Lifetime::Open(OpenReason::DevServer),
        terminal: Terminal::None,
        label: "intent identity".into(),
    };
    let identity = process_intent_identity(&spec);
    assert_eq!(
        identity["lifetime"],
        serde_json::json!({"open": "dev_server"})
    );
    assert_eq!(
        identity["grace"],
        serde_json::json!({"secs": 1, "nanos": 500_000_000})
    );

    // Each lifetime variant is its own identity, and a finite lifetime keeps
    // its exact duration.
    spec.lifetime = Lifetime::Finite(Duration::from_millis(250));
    let finite = process_intent_identity(&spec);
    assert_ne!(finite, identity);
    assert_eq!(
        finite["lifetime"],
        serde_json::json!({"finite": {"secs": 0, "nanos": 250_000_000}})
    );
    let target = Fence {
        resource: inv().spec().owner.clone(),
        generation: Generation::new(1),
    };
    assert_eq!(
        process_intent(&spec, target, false)
            .map(|intent| intent.payload["digest"].clone())
            .expect("intent"),
        serde_json::to_value(crate::id::Digest::of(
            &serde_json::to_vec(&finite).expect("identity encoding")
        ))
        .expect("digest value")
    );
}

#[test]
fn foreground_child_suspends_steps_while_running_and_restores_after_exit() {
    // Terminal suspension is process-wide, including other custody tests.
    const ISOLATED: &str = "EFFIGY_KERNEL_TEST_FOREGROUND_STEPS";
    if std::env::var_os(ISOLATED).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "custody::tests::foreground_child_suspends_steps_while_running_and_restores_after_exit",
            ])
            .env(ISOLATED, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated foreground test failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let home = home();
    let cx = cx();
    let gate = home.path().join("release");
    let spec = ProcessSpec {
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            "i=0; while [ ! -f \"$1\" ] && [ $i -lt 500 ]; do i=$((i+1)); sleep 0.01; done".into(),
            "sh".into(),
            gate.as_os_str().into(),
        ],
        cwd: home.path().to_path_buf(),
        env: BTreeMap::new(),
        grace: Duration::from_millis(50),
        lifetime: Lifetime::Finite(Duration::from_secs(10)),
        terminal: Terminal::Foreground,
        label: "foreground steps suspension".into(),
    };
    assert!(
        !effigy_ui::steps::is_terminal_suspended(),
        "steps start unsuspended before spawning a foreground child"
    );
    let mut blocked = spawn::Blocked::fork_with_nonce(
        &spec,
        "EFFIGY_CUSTODY_NONCE",
        "foreground-steps-proof",
        cx.operation(),
    )
    .expect("fork foreground child");
    assert!(
        effigy_ui::steps::is_terminal_suspended(),
        "Terminal::Foreground must suspend effigy_ui::steps before child.go()"
    );
    let pid = blocked.pid;
    let (_stdout, _stderr, lease) = blocked.take_streams();
    let lease = lease.expect("Terminal::Foreground always acquires a TerminalLease");
    blocked.go().expect("release barrier");
    blocked.executed(cx.operation()).expect("child execed");
    assert!(
        effigy_ui::steps::is_terminal_suspended(),
        "effigy_ui::steps remains suspended while foreground child runs"
    );

    std::fs::write(&gate, b"go").expect("release gate");
    wait(|| spawn::reap(pid).ok().flatten().is_some());
    drop(lease);
    assert!(
        !effigy_ui::steps::is_terminal_suspended(),
        "dropping TerminalLease after child exit restores effigy_ui::steps"
    );
}

#[cfg(test)]
mod mixed_scheme_generation {
    use crate::ident::{self, ProcessIdentity};
    use crate::observe::{AbsenceProof, Observed};

    fn boot_from(value: &str) -> ident::BootIdentity {
        serde_json::from_value(serde_json::Value::String(value.to_owned()))
            .expect("boot identity text")
    }

    fn own_identity() -> ProcessIdentity {
        ident::process_identity(std::process::id())
            .verified()
            .cloned()
            .expect("own process identity")
    }

    /// A generation check under mixed boot evidence must not report the process
    /// replaced, because a replaced verdict is what a reclaim acts on. A
    /// same-scheme different boot still reports the process replaced.
    #[test]
    fn generation_under_mixed_boot_scheme_is_unknown_not_replaced() {
        let own = own_identity();
        let launchd_current = own.boot.as_str().starts_with("launchd-start:");
        let mut mixed = own.clone();
        mixed.boot = boot_from(if launchd_current {
            "aaaaaaaa-0000-0000-0000-000000000000"
        } else {
            "launchd-start:1700000000.000002"
        });
        assert!(
            matches!(
                crate::custody::platform::generation(&mixed),
                Observed::Unknown(_)
            ),
            "mixed boot schemes are unknown, never replaced"
        );
        let mut other_boot = own.clone();
        other_boot.boot = boot_from(if launchd_current {
            "launchd-start:1.000002"
        } else {
            "00000000-0000-0000-0000-000000000000"
        });
        assert!(
            matches!(
                crate::custody::platform::generation(&other_boot),
                Observed::Absent(AbsenceProof::StartIdentityDiffers { .. })
            ),
            "a proven different boot is still replaced"
        );
        assert!(matches!(
            crate::custody::platform::generation(&own),
            Observed::Verified(..)
        ));
    }
}

/// Regression: an anchor self-retiring after its workload ends can transiently
/// fail verification with an unreadable or missing observation while tearing down
/// its address space before becoming zombie or absent. Recovery re-observes within
/// a bounded window and still proves full-group closure before returning.
#[test]
fn anchored_recovery_reobserves_transient_mid_exit_unreadable_anchor() {
    for (stage, category) in [
        ("nonce", "unreadable"),
        ("nonce", "missing"),
        ("current-group", "unreadable"),
        ("state", "unreadable"),
        ("generation", "unreadable"),
    ] {
        let (_child, mut r, anchor, _fixture) = anchored_group_with_pinned_anchor(true);
        r.grace_millis = 3000;
        assert!(matches!(
            platform::numeric(anchor.pid, false, libc::SIGCONT),
            Observed::Verified(..)
        ));
        anchor::seam::arm_verification(
            anchor.pid,
            anchor::VerificationFailure { stage, category },
            3,
        );
        let cleanup = cx().operation().cleanup(Duration::from_secs(5)).unwrap();
        let mut refusal = None;
        let result = anchor::recover(&r, &anchor, &cleanup, &mut || false, &mut refusal);
        anchor::seam::disarm_verification();
        assert!(
            matches!(result, Observed::Verified(..) | Observed::Absent(_)),
            "{stage}:{category} result={result:?} refusal={refusal:?}"
        );
        assert!(refusal.is_none(), "{stage}:{category} refusal={refusal:?}");
    }
}

/// Negative control: a permanently unreadable live anchor is never treated as
/// retired; after the bounded re-observation window, recovery still fails closed
/// with the exact `unproven group closure` refusal and leaves the group intact.
#[test]
fn anchored_recovery_permanently_unreadable_live_anchor_still_refuses_closure() {
    let (_child, mut r, anchor, _fixture) = anchored_group_with_pinned_anchor(true);
    r.grace_millis = 3000;
    anchor::seam::arm_verification(
        anchor.pid,
        anchor::VerificationFailure {
            stage: "nonce",
            category: "unreadable",
        },
        usize::MAX,
    );
    let cleanup = cx().operation().cleanup(Duration::from_secs(5)).unwrap();
    let mut refusal = None;
    let result = anchor::recover(&r, &anchor, &cleanup, &mut || false, &mut refusal);
    anchor::seam::disarm_verification();
    assert!(
        matches!(result, Observed::Unknown(UnknownReason::Inconsistent(ref msg)) if msg == "unproven group closure; anchor=nonce:unreadable"),
        "expected unproven group closure refusal: {result:?}"
    );
    assert_eq!(
        refusal.as_deref(),
        Some("unproven group closure; anchor=nonce:unreadable; refusal=anchor-verification:inconsistent; stop=TERM attempt=TERM closure=fallback:live row=anchor"),
        "expected bounded refusal detail"
    );
    assert!(
        matches!(
            crate::ident::process_state(anchor.pid),
            Observed::Verified(crate::ident::ProcessState::Stopped, _)
        ),
        "live unreadable anchor must not be signalled"
    );
}

/// Negative control: when an anchor transitions from a transient unreadable
/// observation to a real exit while another group member is still live, recovery
/// enters `stop`, refuses closure while the member survives, and never signals it.
#[test]
fn anchored_recovery_transient_unreadable_into_retired_anchor_still_refuses_live_member() {
    let (_child, mut r, anchor, _fixture) = anchored_group_with_pinned_anchor(false);
    r.grace_millis = 3000;
    // `_child` stays live in `r.pgid`. Retire the anchor so verification
    // transitions from transient unreadable directly to absent/zombie while
    // `_child` still pins `r.pgid`.
    assert!(matches!(
        platform::numeric(anchor.pid, false, libc::SIGKILL),
        Observed::Verified(..)
    ));
    wait(|| anchor::seam::retired(&crate::ident::process_state(anchor.pid)));
    anchor::seam::arm_verification(
        anchor.pid,
        anchor::VerificationFailure {
            stage: "nonce",
            category: "unreadable",
        },
        2,
    );
    let cleanup = cx().operation().cleanup(Duration::from_secs(1)).unwrap();
    let mut refusal = None;
    let result = anchor::recover(&r, &anchor, &cleanup, &mut || false, &mut refusal);
    anchor::seam::disarm_verification();
    assert!(
        matches!(result, Observed::Unknown(UnknownReason::Inconsistent(ref msg)) if msg.contains(UNPROVEN_GROUP_CLOSURE)),
        "surviving member must still refuse closure: result={result:?} refusal={refusal:?}"
    );
    assert!(
        matches!(
            crate::ident::process_state(r.identity.pid),
            Observed::Verified(crate::ident::ProcessState::Active, _)
        ),
        "retired anchor must grant no signal authority to surviving leader"
    );
}

/// Real unpinned self-retirement stress test: an orphaned leader exits on
/// SIGTERM and is reaped immediately while `anchor::recover` runs against the
/// unpinned anchor across multiple iterations.
#[test]
fn anchored_recovery_handles_unpinned_anchor_self_retirement() {
    let home = home();
    let cx = cx();
    let image = crate::supervise::anchor::Image::prepare(&executable()).unwrap();
    for round in 0..10 {
        let spec = ProcessSpec {
            argv: vec!["/bin/sleep".into(), "30".into()],
            cwd: home.path().into(),
            env: BTreeMap::new(),
            grace: Duration::from_millis(3000),
            lifetime: Lifetime::Finite(Duration::from_secs(60)),
            terminal: Terminal::None,
            label: format!("unpinned-self-retire-{round}"),
        };
        let mut child = spawn::Blocked::fork(
            &spec,
            &format!("unpinned-{round}"),
            cx.operation(),
            &image,
            None,
            None,
        )
        .unwrap();
        let anchor = fixture_identity(child.anchor.unwrap());
        let r = ProcessReceipt {
            identity: fixture_identity(child.pid),
            pgid: child.pid,
            nonce: format!("unpinned-{round}"),
            grace_millis: 3000,
        };
        let _fixture = AnchorFixture(vec![r.identity.clone(), anchor.clone()]);
        child.go().unwrap();
        child.executed(cx.operation()).unwrap();
        let leader_pid = child.pid;
        let stop_reaper = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reaper_done = stop_reaper.clone();
        let reaper = std::thread::spawn(move || {
            while !reaper_done.load(std::sync::atomic::Ordering::Acquire) {
                if matches!(spawn::reap(leader_pid), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let cleanup = cx.operation().cleanup(Duration::from_secs(10)).unwrap();
        let mut refusal = None;
        let result = anchor::recover(&r, &anchor, &cleanup, &mut || false, &mut refusal);
        stop_reaper.store(true, std::sync::atomic::Ordering::Release);
        reaper.join().unwrap();
        assert!(
            matches!(result, Observed::Verified(..) | Observed::Absent(_)),
            "round={round} result={result:?} refusal={refusal:?}"
        );
    }
}
