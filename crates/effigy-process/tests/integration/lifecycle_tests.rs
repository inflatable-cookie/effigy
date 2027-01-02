use effigy_process::{ProcessEventKind, ProcessManagerError, ProcessSupervisor};
use std::time::{Duration, Instant};

use super::support::{
    load_guard, process_exists, process_spec, temp_workspace, wait_for_event, wait_until,
};
use std::fs;

#[test]
fn supervisor_graceful_shutdown_terminates_long_running_process() {
    let root = temp_workspace("supervisor-graceful-shutdown");
    let supervisor = ProcessSupervisor::spawn(
        root.clone(),
        vec![process_spec("sleeper", "sleep 30", &root)],
    )
    .expect("spawn");

    supervisor.terminate_all_graceful(Duration::from_millis(500));

    // The exit event is the fact under test; the wait ends on that event and
    // the fixture guard only stops a child that never reports one.
    let exit = wait_for_event(&supervisor, Duration::from_secs(2), |event| {
        event.kind == ProcessEventKind::Exit && event.process == "sleeper"
    })
    .expect("expected sleeper to exit during graceful shutdown");
    // The stop-record contract the tui session parser consumes
    // (`ProcessExitState::from_record`): a stop-sent signal is reported as
    // `signal=<n>` so the session records a stop, never a plain exit code.
    assert_eq!(
        exit.payload, "signal=15",
        "a graceful stop must report its terminating signal"
    );
}

#[test]
fn supervisor_can_terminate_individual_process() {
    let root = temp_workspace("supervisor-stop-process");
    let supervisor = ProcessSupervisor::spawn(
        root.clone(),
        vec![process_spec("sleeper", "sleep 30", &root)],
    )
    .expect("spawn");

    supervisor
        .terminate_process("sleeper")
        .expect("terminate process");

    // The refusal contract the tui session surface consumes: an unknown
    // process is refused, never silently ignored.
    let missing = supervisor.terminate_process("absent-process");
    assert!(
        matches!(missing, Err(ProcessManagerError::ProcessNotFound { .. })),
        "terminating an unknown process must refuse with ProcessNotFound, got {missing:?}"
    );

    assert!(
        wait_for_event(&supervisor, Duration::from_secs(2), |event| {
            event.kind == ProcessEventKind::Exit && event.process == "sleeper"
        })
        .is_some(),
        "expected sleeper exit event after terminate_process"
    );
}

#[test]
fn supervisor_can_restart_individual_process() {
    let root = temp_workspace("supervisor-restart-process");
    let supervisor = ProcessSupervisor::spawn(
        root.clone(),
        vec![process_spec("service", "echo booted; sleep 30", &root)],
    )
    .expect("spawn");

    // Both startup outputs are the events under test: wait for each rather
    // than spending a fixed slice budget that a loaded host exhausts.
    let booted = |event: &effigy_process::ProcessEvent| {
        event.kind == ProcessEventKind::Stdout
            && event.process == "service"
            && event.payload.contains("booted")
    };
    let mut booted_count =
        usize::from(wait_for_event(&supervisor, Duration::from_secs(2), booted).is_some());

    supervisor
        .restart_process("service")
        .expect("restart process");

    let missing = supervisor.restart_process("absent-process");
    assert!(
        matches!(missing, Err(ProcessManagerError::ProcessNotFound { .. })),
        "restarting an unknown process must refuse with ProcessNotFound, got {missing:?}"
    );

    booted_count +=
        usize::from(wait_for_event(&supervisor, Duration::from_millis(3_600), booted).is_some());
    // The restarted replacement keeps running; stop it before asserting so
    // the fixture owns its process on every exit path.
    supervisor.terminate_all();
    assert!(
        booted_count >= 2,
        "expected service to emit startup output after restart"
    );
}

#[cfg(unix)]
#[test]
fn supervisor_graceful_shutdown_terminates_descendants_with_separate_process_groups() {
    let root = temp_workspace("supervisor-shutdown-descendant-groups");
    let pid_file = root.join("descendant.pid");
    let run = format!(
        "python3 -c 'import os, pathlib, subprocess, time; child = subprocess.Popen([\"sleep\", \"30\"], preexec_fn=os.setpgrp); pathlib.Path(r\"{}\").write_text(str(child.pid)); time.sleep(30)'",
        pid_file.display()
    );
    let supervisor =
        ProcessSupervisor::spawn(root.clone(), vec![process_spec("parent", &run, &root)])
            .expect("spawn");

    let descendant_pid = wait_for_descendant_pid(&pid_file);
    assert!(
        process_exists(descendant_pid),
        "expected descendant process to be running before shutdown"
    );

    supervisor.terminate_all_graceful(Duration::from_millis(800));

    assert!(
        wait_for_event(&supervisor, Duration::from_secs(2), |event| {
            event.kind == ProcessEventKind::Exit && event.process == "parent"
        })
        .is_some(),
        "expected parent exit event during shutdown"
    );

    assert!(
        wait_until(Duration::from_secs(2), || !process_exists(descendant_pid)),
        "expected graceful shutdown to terminate descendant pid {descendant_pid}"
    );
}

#[cfg(unix)]
fn wait_for_descendant_pid(pid_file: &std::path::Path) -> i32 {
    let until = Instant::now() + load_guard(Duration::from_secs(2));
    loop {
        if let Ok(rendered) = fs::read_to_string(pid_file) {
            if let Ok(pid) = rendered.trim().parse::<i32>() {
                return pid;
            }
        }
        assert!(
            Instant::now() < until,
            "expected descendant pid file at {}",
            pid_file.display()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `spawn_progressively` is the `effigy open` shell startup path: managed_run
/// and the tui session drive its event vocabulary, its cancellation and its
/// exit diagnostics. This pins the sequence: lifecycle events for a spec, a
/// finished startup, and the `exit=0` diagnostic it leaves behind.
#[test]
fn supervisor_progressive_startup_reports_lifecycle_and_finishes() {
    let root = temp_workspace("supervisor-progressive-startup");
    let supervisor = ProcessSupervisor::spawn_progressively(
        root.clone(),
        vec![process_spec("boots", "printf boots-ready", &root)],
    );

    let mut starting_seen = false;
    let mut started_seen = false;
    let mut exit_seen = false;
    let lifecycle_complete = wait_until(Duration::from_secs(5), || {
        if let Some(event) = supervisor.next_event_timeout(Duration::from_millis(100)) {
            if event.process == "boots" {
                match event.kind {
                    ProcessEventKind::Starting => starting_seen = true,
                    ProcessEventKind::Started => started_seen = true,
                    ProcessEventKind::Exit => exit_seen = true,
                    _ => {}
                }
            }
        }
        starting_seen && started_seen && exit_seen
    });
    assert!(
        lifecycle_complete,
        "expected the spec to report Starting, Started and Exit in order"
    );

    supervisor.cancel_startup();
    assert!(
        supervisor.startup_finished(),
        "cancel_startup must join the worker before returning"
    );
    assert!(
        supervisor.take_startup_error().is_none(),
        "a finished start is not a startup error"
    );

    let diagnostics = supervisor.exit_diagnostics();
    let boots = diagnostics
        .iter()
        .find(|(process, _)| process == "boots")
        .map(|(_, diagnostic)| diagnostic.as_str());
    assert_eq!(boots, Some("exit=0"));
}
