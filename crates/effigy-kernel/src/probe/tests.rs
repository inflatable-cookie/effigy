use super::*;
use crate::ctx::*;
use crate::observe::Observed;
use std::time::{Duration, Instant};

fn cx(budget: Duration) -> ObserveContext {
    OperationContext::new(
        Deadline::At(Instant::now() + budget),
        CancelToken::default(),
        Limits {
            capture_tail: 4096,
            line_max: 4096,
            log_rotate: 0,
            log_keep: 0,
            queue_bytes: 4096,
            probe_concurrency: 2,
        },
        EffectClass::Observe,
        Placement::Host,
    )
    .observe()
    .unwrap()
}
#[test]
fn probe_unknown_injection_and_fault_points_make_no_transport_or_process_call() {
    let home = tempfile::tempdir().unwrap();
    let directory = crate::fs::DirFd::open(home.path()).unwrap();
    let socket = || ObservationTarget::UnixSocketAt {
        directory: directory.clone(),
        name: crate::fs::FileName::new("absent.sock").unwrap(),
    };
    crate::fault::set_unknown(true);
    let cx = cx(Duration::from_secs(1));
    assert!(matches!(
        cx.connect(socket()),
        Observed::Unknown(UnknownReason::Injected)
    ));
    assert!(matches!(
        cx.probe_process(ProbeCommand {
            argv: vec![],
            cwd: "/".into(),
            env: Default::default(),
            deadline: Duration::from_secs(1),
            max_output: 4096
        }),
        Observed::Unknown(UnknownReason::Injected)
    ));
    crate::fault::set_unknown(false);
    for point in [
        crate::fault::Point::ProbeObservation,
        crate::fault::Point::ProbeConnect,
    ] {
        for fault in [crate::fault::Fault::Eperm, crate::fault::Fault::Enospc] {
            crate::fault::arm_point(point, fault);
            assert!(matches!(cx.connect(socket()), Observed::Unknown(_)));
            assert!(crate::fault::trace().contains(&point));
        }
    }
    crate::fault::arm(None);
}

#[test]
fn probe_runtime_fault_boundaries_preserve_no_execution_before_ack() {
    let executable = crate::supervise::Executable::capture(&std::path::PathBuf::from(
        std::env::var_os("EFFIGY_KERNEL_CUSTODY_FIXTURE").unwrap(),
    ))
    .unwrap();
    let runtime = ProbeRuntime::install(executable).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let command = || ProbeCommand {
        argv: vec!["/usr/bin/true".into()],
        cwd: dir.path().into(),
        env: Default::default(),
        // This matrix proves barrier/fault ordering, including cold guard
        // startup. Tight deadline behavior has separate transport and native
        // custody proofs; leave this scenario enough startup headroom.
        deadline: Duration::from_secs(10),
        max_output: 4096,
    };
    let cx = cx(Duration::from_secs(30)).with_probes(runtime);
    crate::fault::arm(None);
    let observed = cx.probe_process(command());
    assert!(matches!(observed, Observed::Verified(..)), "{observed:?}");
    let trace = crate::fault::trace();
    for point in [
        crate::fault::Point::ProbeObservation,
        crate::fault::Point::ProbeFork,
        crate::fault::Point::ProbeRegister,
        crate::fault::Point::ProbeBeforeGo,
        crate::fault::Point::ProbeAfterGo,
        crate::fault::Point::ProbeCloseBefore,
    ] {
        assert!(trace.contains(&point), "missing boundary {point:?}");
        for fault in [crate::fault::Fault::Enospc, crate::fault::Fault::Eperm] {
            crate::fault::arm_point(point, fault);
            assert!(matches!(cx.probe_process(command()), Observed::Unknown(_)));
            assert!(crate::fault::trace().contains(&point));
        }
    }
    crate::fault::arm(None);
    // Native identity scans can consume more than signal grace after a probe
    // already exited. Reaping and EOF verification get a separate finite budget.
    crate::fault::hook(Some(Box::new(|point| {
        if point == crate::fault::Point::ProbeCloseBefore {
            std::thread::sleep(Duration::from_millis(250));
        }
    })));
    let observed = cx.probe_process(command());
    crate::fault::hook(None);
    assert!(matches!(observed, Observed::Verified(..)), "{observed:?}");
}

/// The workload's window starts at release, not at the caller's first
/// statement. A fork the scheduler delays past that window (effigy#955's
/// loaded `spawn barrier` timeout) must not skip the registration and release
/// boundaries, and must not extend the window it was given.
#[test]
fn probe_setup_delay_never_spends_or_extends_the_workload_window() {
    let executable = crate::supervise::Executable::capture(&std::path::PathBuf::from(
        std::env::var_os("EFFIGY_KERNEL_CUSTODY_FIXTURE").unwrap(),
    ))
    .unwrap();
    let runtime = ProbeRuntime::install(executable).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let cx = cx(Duration::from_secs(30)).with_probes(runtime);
    crate::fault::hook(Some(Box::new(|point| {
        if point == crate::fault::Point::ProbeFork {
            std::thread::sleep(Duration::from_millis(2000));
        }
    })));
    let started = Instant::now();
    let observed = cx.probe_process(ProbeCommand {
        argv: vec!["/bin/sh".into(), "-c".into(), "sleep 30".into()],
        cwd: dir.path().into(),
        env: Default::default(),
        deadline: Duration::from_millis(1500),
        max_output: 64,
    });
    crate::fault::hook(None);
    let trace = crate::fault::trace();
    for point in [
        crate::fault::Point::ProbeFork,
        crate::fault::Point::ProbeRegister,
        crate::fault::Point::ProbeBeforeGo,
        crate::fault::Point::ProbeAfterGo,
        crate::fault::Point::ProbeCloseBefore,
    ] {
        assert!(
            trace.contains(&point),
            "setup delay skipped {point:?}: {trace:?}"
        );
    }
    assert!(matches!(observed, Observed::Unknown(_)), "{observed:?}");
    // Setup (2 s) does not come out of the workload's 1.5 s window, and the
    // window is not restarted: bound the whole call by setup + deadline +
    // grace + the closure budget.
    assert!(
        started.elapsed() < Duration::from_millis(2000 + 1500 + 100 + 5000),
        "the workload window was extended: {:?}",
        started.elapsed()
    );
}
