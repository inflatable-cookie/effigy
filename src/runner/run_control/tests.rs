//! Run-control proofs on real custody runs (Q-006, papercut 910c578a).
//!
//! A follower that loses its stream before, at or after settle reattaches by
//! exact run id and byte offset: every byte arrives once and in order, the
//! run is never resubmitted, and the follower ends with the run's real
//! result. Fault points are the engine hooks `FollowRead`, `FollowSettled`
//! and `FollowDone`, armed only under the `fault-injection` feature.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use effigy_core::task_selection::TaskSurface;
use effigy_kernel::custody::Stream;

use super::*;
use crate::runner::task_engine::effect_context;
use crate::runner::task_engine::{
    run_plain, PlainCommand, RunKey, TaskRun, TaskRunRequest, TaskTarget,
};
use effigy_kernel::ctx::OpenReason;

#[cfg(feature = "fault-injection")]
const LINES: usize = 40;
/// Prints numbered stdout and stderr lines over about a second, then fails
/// with its own code, so a follower sees a live run and then its result.
#[cfg(feature = "fault-injection")]
const CHATTY: &str = "i=0; while [ $i -lt 40 ]; do echo out-$i; echo err-$i >&2; i=$((i+1)); \
                      sleep 0.025; done; exit 3";

#[cfg(feature = "fault-injection")]
fn expected(prefix: &str) -> Vec<u8> {
    (0..LINES)
        .map(|n| format!("{prefix}-{n}\n"))
        .collect::<String>()
        .into_bytes()
}

fn target(root: &Path, task: &str) -> TaskTarget {
    TaskTarget {
        root: root.to_path_buf(),
        catalog: String::new(),
        task: task.to_owned(),
        surface: TaskSurface::Published,
        profile: None,
        shared_lock: None,
        argument_scope: None,
        label: task.to_owned(),
    }
}

/// A unique key per test: the library tests share one state home.
fn key(root: &Path, name: &str) -> RunKey {
    let unique = root
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("root")
        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
    let token =
        effigy_core::worktree_scope::prepare_checkout_token(root).expect("private fixture token");
    let mut bytes = [0; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&token[index * 2..index * 2 + 2], 16).expect("token byte");
    }
    RunKey::parse(&format!("{name}-{unique}"))
        .expect("key")
        .scoped(effigy_kernel::id::CheckoutId::new(
            effigy_kernel::id::CheckoutKind::Primary,
            bytes,
        ))
        .expect("checkout key")
}

/// Starts `command` as a keyed custody run on another thread; joins to its
/// exit code.
fn start(root: &Path, task: &str, key: &RunKey, command: &str) -> std::thread::JoinHandle<i32> {
    let root = root.to_path_buf();
    let task = task.to_owned();
    let key = key.clone();
    let command = command.to_owned();
    std::thread::spawn(move || {
        let target = target(&root, &task);
        let mut run = TaskRun::begin(TaskRunRequest {
            target: &target,
            lock_wait_ms: 0,
            custody: true,
            scratch: false,
            managed_run_token: None,
            args: &[],
            key: Some(&key),
            admission: None,
            cwd: None,
        })
        .expect("keyed run admitted");
        let exit = run_plain(
            &mut run,
            PlainCommand {
                remote_command: None,
                command: &command,
                cwd: &root,
                env: Vec::new(),
                capture: true,
                timeout_ms: None,
            },
        )
        .expect("command ran");
        if matches!(task.as_str(), "admission hook" | "env-schema exec") {
            assert_eq!(
                effigy_env::ExecRunner::run(
                    &crate::runner::task_engine::RunExec::new(&mut run),
                    "printf helper-output",
                    Duration::from_secs(5),
                    &root,
                )
                .expect("auxiliary exec after workload"),
                "helper-output"
            );
        }
        let warnings = run.close(exit.workload);
        assert!(warnings.is_empty(), "{warnings:?}");
        exit.code
    })
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn found(root: &Path, id: RunId) -> Option<RunRecord> {
    match lookup_checkout(root, id) {
        Lookup::Found(record) => Some(*record),
        _ => None,
    }
}

#[test]
fn unreadable_history_does_not_hide_verified_foreground_custody() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "live");
    let request = || TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    };
    let durable = TaskRun::begin(request()).expect("initialize durable layout");
    assert!(durable
        .close(effigy_kernel::outcome::WorkloadOutcome::Succeeded)
        .is_empty());
    let memory = TaskRun::begin_foreground(request()).expect("foreground admitted");
    let id = memory.id();
    // No journal handle remains open: this damages only this fixture's
    // completed history while independently held foreground gates stay valid.
    std::fs::write(
        directory.path().join(".effigy/state/kernel.db"),
        b"unreadable history",
    )
    .expect("fixture history damaged");
    let listing = list_runs(Some(directory.path()), 20).expect("partial view");
    assert_eq!(listing.runs.len(), 1);
    assert_eq!(listing.runs[0].id, id);
    assert_eq!(listing.runs[0].view.evidence_source, "live-foreground");
    assert_eq!(listing.runs[0].view.state, "running");
    assert!(listing
        .omitted
        .iter()
        .any(|reason| reason.contains("journal unavailable")));
    let observed = listing.runs[0].clone();
    let state = directory.path().join(".effigy/state");
    std::fs::rename(state.join("gates"), state.join("retired-gates"))
        .expect("replace fixture gates");
    std::fs::create_dir(state.join("gates")).expect("new fixture gates");
    assert!(
        !observed.foreground_released(),
        "a replacement path is not release of the observed inode"
    );
    assert!(matches!(
        memory
            .close(effigy_kernel::outcome::WorkloadOutcome::Succeeded)
            .as_slice(),
        []
    ));
    assert!(
        observed.foreground_released(),
        "the retained gate inode is now free"
    );
    let listing = list_runs(Some(directory.path()), 20).expect("partial history");
    assert!(
        listing.runs.is_empty(),
        "free diagnostic bodies cannot resurrect a run"
    );
    assert!(!listing.omitted.is_empty());
}

/// Collects a follower's output, asserting each chunk starts exactly where
/// the previous one ended: a gap or a duplicate fails here.
#[derive(Default)]
struct Collected {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    expired: Vec<(Stream, u64, u64)>,
    logs_gone: bool,
}

impl Collected {
    fn sink(&mut self) -> impl FnMut(Event<'_>) -> std::io::Result<()> + '_ {
        move |event| {
            match event {
                Event::Bytes {
                    stream,
                    offset,
                    bytes,
                } => {
                    let (sink, base) = match stream {
                        Stream::Stdout => (&mut self.stdout, 0),
                        Stream::Stderr => (&mut self.stderr, 0),
                    };
                    let expired: u64 = self
                        .expired
                        .iter()
                        .filter(|(s, ..)| *s == stream)
                        .map(|(_, from, to)| to - from)
                        .sum();
                    assert_eq!(
                        offset,
                        base + expired + sink.len() as u64,
                        "chunk starts exactly where delivery stopped"
                    );
                    sink.extend_from_slice(bytes);
                }
                Event::Expired { stream, from, to } => self.expired.push((stream, from, to)),
                Event::Truncated { .. } => panic!("no log write failed"),
                Event::LogsGone => self.logs_gone = true,
            }
            Ok(())
        }
    }
}

#[cfg(feature = "fault-injection")]
fn lose_at(point: &'static str, nth: usize) -> impl FnMut(&'static str) -> std::io::Result<()> {
    let mut seen = 0;
    move |name| {
        if name == point {
            seen += 1;
            if seen == nth {
                return Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe));
            }
        }
        Ok(())
    }
}

/// Follows with the stream lost at the `nth` crossing of `point`, then
/// reattaches from the delivered offsets. Returns the joined output and the
/// reattached ending.
#[cfg(feature = "fault-injection")]
fn follow_losing_once(
    root: &Path,
    id: RunId,
    point: &'static str,
    nth: usize,
) -> (Collected, Ending) {
    let mut collected = Collected::default();
    let mut offsets = Offsets::default();
    let lost = effigy_kernel::fault_injection::with_hook(lose_at(point, nth), || {
        follow(root, id, &mut offsets, true, &mut collected.sink())
    });
    assert!(
        matches!(lost, Err(FollowError::Lost(_))),
        "the injected loss ends the first follower: {lost:?}"
    );
    assert_eq!(
        offsets,
        Offsets {
            stdout: collected.stdout.len() as u64,
            stderr: collected.stderr.len() as u64,
        },
        "offsets hold exactly what was delivered"
    );
    let ending = follow(root, id, &mut offsets, true, &mut collected.sink()).expect("reattached");
    (collected, ending)
}

#[cfg(feature = "fault-injection")]
fn assert_single_settled_run(root: &Path, id: RunId, ending: &Ending, collected: &Collected) {
    let Ending::Settled(record) = ending else {
        panic!("a follower ends at settle");
    };
    assert_eq!(record.id, id, "bound to the exact run");
    assert_eq!(record.view.state, "failed");
    assert_eq!(
        record.exit_code(),
        3,
        "the run's real result, never unknown"
    );
    assert_eq!(
        collected.stdout,
        expected("out"),
        "stdout: no gap, no duplicate"
    );
    assert_eq!(
        collected.stderr,
        expected("err"),
        "stderr: no gap, no duplicate"
    );
    let runs = list_runs(Some(root), 50).expect("runs");
    assert_eq!(runs.runs.len(), 1, "the run was never resubmitted");
}

#[cfg(feature = "fault-injection")]
#[test]
fn a_follower_lost_mid_run_reattaches_by_exact_offset() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "lost-mid-run");
    let run = start(root.path(), "admission hook", &key, CHATTY);
    wait_for("the run", || found(root.path(), key.id()).is_some());
    let (collected, ending) = follow_losing_once(root.path(), key.id(), "FollowRead", 3);
    assert_eq!(run.join().expect("run thread"), 3);
    assert_single_settled_run(root.path(), key.id(), &ending, &collected);
}

#[cfg(feature = "fault-injection")]
#[test]
fn a_stream_dropped_at_settle_reattaches_to_the_rest_and_the_outcome() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "lost-at-settle");
    let run = start(root.path(), "chatty", &key, CHATTY);
    wait_for("the run", || found(root.path(), key.id()).is_some());
    let (collected, ending) = follow_losing_once(root.path(), key.id(), "FollowSettled", 1);
    assert_eq!(run.join().expect("run thread"), 3);
    assert_single_settled_run(root.path(), key.id(), &ending, &collected);
}

#[cfg(feature = "fault-injection")]
#[test]
fn a_stream_lost_after_settle_reattaches_to_the_outcome_alone() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "lost-after-settle");
    let run = start(root.path(), "chatty", &key, CHATTY);
    wait_for("the run", || found(root.path(), key.id()).is_some());
    let mut collected = Collected::default();
    let mut offsets = Offsets::default();
    let lost = effigy_kernel::fault_injection::with_hook(lose_at("FollowDone", 1), || {
        follow(
            root.path(),
            key.id(),
            &mut offsets,
            true,
            &mut collected.sink(),
        )
    });
    assert!(matches!(lost, Err(FollowError::Lost(_))));
    let delivered = collected.stdout.len() + collected.stderr.len();
    let ending = follow(
        root.path(),
        key.id(),
        &mut offsets,
        true,
        &mut collected.sink(),
    )
    .expect("reattached");
    assert_eq!(
        collected.stdout.len() + collected.stderr.len(),
        delivered,
        "everything had arrived; the reattach adds no byte"
    );
    assert_eq!(run.join().expect("run thread"), 3);
    assert_single_settled_run(root.path(), key.id(), &ending, &collected);
}

#[test]
fn a_terminal_run_without_logs_still_reports_its_settled_outcome() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "logs-gone");
    assert_eq!(
        start(root.path(), "quick", &key, "echo hi; exit 5")
            .join()
            .expect("run thread"),
        5
    );
    // Retention removes a settled run's logs before its row.
    let logs: PathBuf = root
        .path()
        .join(".effigy/state/runs")
        .join(key.id().to_string());
    std::fs::remove_dir_all(&logs).expect("remove the run's logs");
    let mut collected = Collected::default();
    let ending = follow(
        root.path(),
        key.id(),
        &mut Offsets::default(),
        true,
        &mut collected.sink(),
    )
    .expect("journal still answers");
    let Ending::Settled(record) = ending else {
        panic!("terminal run");
    };
    assert!(collected.logs_gone, "the missing log is reported");
    assert_eq!(
        record.exit_code(),
        5,
        "the real result comes from the journal"
    );
}

#[test]
fn expired_log_bytes_are_reported_never_skipped_silently() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "expired");
    // Six 1 MiB segments; the log keeps the newest four.
    let six_mib = "head -c 6291456 /dev/zero | tr '\\0' x";
    assert_eq!(
        start(root.path(), "env-schema exec", &key, six_mib)
            .join()
            .expect("run thread"),
        0
    );
    let mut collected = Collected::default();
    let mut offsets = Offsets::default();
    follow(
        root.path(),
        key.id(),
        &mut offsets,
        true,
        &mut collected.sink(),
    )
    .expect("followed");
    assert_eq!(
        collected.expired,
        vec![(Stream::Stdout, 0, 2 << 20)],
        "the two oldest segments are reported as expired"
    );
    assert_eq!(collected.stdout.len(), 4 << 20);
    assert_eq!(offsets.stdout, 6 << 20, "the next offset is the log's end");
}

#[test]
fn keyed_contender_observes_the_run_published_after_its_lookup() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "published-race");
    let (looked_up, observed) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let contender_root = root.path().to_path_buf();
    let contender_key = key.clone();
    let contender = std::thread::spawn(move || {
        crate::runner::task_engine::after_key_lookup_for_test(move || {
            looked_up.send(()).expect("report absent lookup");
            released.recv().expect("release contender");
        });
        TaskRun::begin(TaskRunRequest {
            target: &target(&contender_root, "build"),
            lock_wait_ms: 0,
            custody: false,
            scratch: false,
            managed_run_token: None,
            args: &[],
            key: Some(&contender_key),
            admission: None,
            cwd: None,
        })
    });
    observed.recv().expect("contender looked up absent key");
    let winner = TaskRun::begin(TaskRunRequest {
        target: &target(root.path(), "build"),
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: Some(&key),
        admission: None,
        cwd: None,
    })
    .expect("winner publishes while holding its gate");
    assert_eq!(winner.id(), key.id());
    release.send(()).expect("release contender");
    let loser = contender.join().expect("contender thread");
    assert!(
        matches!(loser, Err(RunnerError::RunKeyExists { ref run }) if *run == key.id().to_string()),
        "contender must name the published run: {loser:?}"
    );
    assert_eq!(
        list_runs(Some(root.path()), 50).expect("runs").runs.len(),
        1
    );
    winner.close(effigy_kernel::outcome::WorkloadOutcome::Succeeded);
}

#[test]
fn different_task_contender_refuses_the_key_published_after_its_lookup() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "foreign-race");
    let (looked_up, observed) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    let contender_root = root.path().to_path_buf();
    let contender_key = key.clone();
    let contender = std::thread::spawn(move || {
        crate::runner::task_engine::after_key_lookup_for_test(move || {
            looked_up.send(()).expect("report absent lookup");
            released.recv().expect("release contender");
        });
        TaskRun::begin(TaskRunRequest {
            target: &target(&contender_root, "deploy"),
            lock_wait_ms: 0,
            custody: false,
            scratch: false,
            managed_run_token: None,
            args: &[],
            key: Some(&contender_key),
            admission: None,
            cwd: None,
        })
    });
    observed.recv().expect("contender looked up absent key");
    let winner = TaskRun::begin(TaskRunRequest {
        target: &target(root.path(), "build"),
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: Some(&key),
        admission: None,
        cwd: None,
    })
    .expect("winner publishes while holding its gate");
    release.send(()).expect("release contender");
    let error = contender
        .join()
        .expect("contender thread")
        .expect_err("different task must refuse");
    assert!(
        error.to_string().contains("already names run"),
        "foreign key must refuse, got {error:?}"
    );
    assert_eq!(
        list_runs(Some(root.path()), 50).expect("runs").runs.len(),
        1
    );
    winner.close(effigy_kernel::outcome::WorkloadOutcome::Succeeded);
}

#[test]
fn keyed_contention_before_publication_refuses_without_attaching() {
    use effigy_kernel::gate::{Gate, Wait};
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "unpublished");
    let target = target(root.path(), "build");
    let checkout = crate::runner::task_engine::checkout::mint(root.path()).expect("checkout");
    let state = crate::runner::task_engine::checkout_effects_root(root.path()).expect("state");
    let cx = crate::runner::task_engine::effect_context(effigy_kernel::ctx::OpenReason::Shell);
    let owner = target.owner(checkout).expect("owner");
    let gate = Gate::acquire(&cx, state, &[owner], Wait::FailFast).expect("hold task gate");
    let result = TaskRun::begin(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: Some(&key),
        admission: None,
        cwd: None,
    });
    assert!(
        matches!(result, Err(ref error) if !matches!(error, RunnerError::RunKeyExists { .. })),
        "unpublished gate is not an attachment: {result:?}"
    );
    assert!(list_runs(Some(root.path()), 50)
        .expect("runs")
        .runs
        .is_empty());
    drop(gate);
}

#[test]
fn unreadable_key_journal_refuses_without_attaching() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "unreadable");
    let state = crate::runner::task_engine::checkout_effects_root(root.path()).expect("state");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(state.path().join(effigy_kernel::store::DB_NAME))
        .expect("owned journal");
    file.write_all(b"not a sqlite journal")
        .expect("write corrupt journal");
    drop(file);
    let result = TaskRun::begin(TaskRunRequest {
        target: &target(root.path(), "build"),
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: Some(&key),
        admission: None,
        cwd: None,
    });
    let error = result.expect_err("unreadable journal refuses");
    assert!(error.to_string().contains("cannot be checked"), "{error}");
}

#[test]
fn a_run_key_names_one_run_under_racing_invocations_and_repeats() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "race");
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let racers = (0..2)
        .map(|_| {
            let (root, key, barrier) = (root.path().to_path_buf(), key.clone(), barrier.clone());
            std::thread::spawn(move || {
                let target = target(&root, "build");
                barrier.wait();
                TaskRun::begin(TaskRunRequest {
                    target: &target,
                    lock_wait_ms: 0,
                    custody: false,
                    scratch: false,
                    managed_run_token: None,
                    args: &[],
                    key: Some(&key),
                    admission: None,
                    cwd: None,
                })
            })
        })
        .collect::<Vec<_>>();
    let results = racers
        .into_iter()
        .map(|racer| racer.join().expect("racer"))
        .collect::<Vec<_>>();
    let started = results.iter().filter(|result| result.is_ok()).count();
    assert_eq!(started, 1, "exactly one racer starts the run");
    for result in results {
        match result {
            Ok(run) => {
                assert_eq!(run.id(), key.id(), "the key names the run");
                run.close(effigy_kernel::outcome::WorkloadOutcome::Succeeded);
            }
            Err(RunnerError::RunKeyExists { run }) => assert_eq!(run, key.id().to_string()),
            Err(other) => panic!("the other racer attaches, got {other}"),
        }
    }
    let repeat = TaskRun::begin(TaskRunRequest {
        target: &target(root.path(), "build"),
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: Some(&key),
        admission: None,
        cwd: None,
    });
    assert!(
        matches!(repeat, Err(RunnerError::RunKeyExists { .. })),
        "a repeat after settle reports the run, never a second one"
    );
    let other = TaskRun::begin(TaskRunRequest {
        target: &target(root.path(), "deploy"),
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: Some(&key),
        admission: None,
        cwd: None,
    })
    .expect_err("a key never binds a second task");
    assert!(other.to_string().contains("already names run"), "{other}");
    assert_eq!(
        list_runs(Some(root.path()), 50).expect("runs").runs.len(),
        1
    );
}

#[test]
fn run_keys_are_bounded_and_derive_one_stable_id() {
    let checkout =
        effigy_kernel::id::CheckoutId::new(effigy_kernel::id::CheckoutKind::Primary, [1; 16]);
    let other =
        effigy_kernel::id::CheckoutId::new(effigy_kernel::id::CheckoutKind::Primary, [2; 16]);
    assert_eq!(
        RunKey::parse("ci-1234").expect("key").id(),
        RunKey::parse("ci-1234").expect("key").id()
    );
    assert_ne!(
        RunKey::parse("ci-1234").expect("key").id(),
        RunKey::parse("ci-1235").expect("key").id()
    );
    for bad in ["", "has space", "slash/key", &"k".repeat(RunKey::MAX + 1)] {
        assert!(RunKey::parse(bad).is_err(), "{bad:?} is refused");
    }
    let key = RunKey::parse("same").expect("key");
    assert_eq!(key.scoped(checkout).unwrap(), key.scoped(checkout).unwrap());
    assert_ne!(
        key.scoped(checkout).unwrap().id(),
        key.scoped(other).unwrap().id()
    );
    assert_ne!(
        key.id(),
        key.scoped(checkout).unwrap().id(),
        "legacy ids have a separate domain"
    );
}

#[test]
fn run_stop_settles_a_running_task_and_its_children() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "stop");
    let run = start(
        root.path(),
        "hold",
        &key,
        "sleep 300 & echo $! > child.pid; wait",
    );
    let child = root.path().join("child.pid");
    wait_for("the child", || {
        std::fs::read_to_string(&child).is_ok_and(|pid| pid.ends_with('\n'))
    });
    let child: u32 = std::fs::read_to_string(&child)
        .expect("pid")
        .trim()
        .parse()
        .expect("pid");
    let record = found(root.path(), key.id()).expect("live run");
    assert_eq!(record.view.state, "running");
    assert_eq!(
        request_stop(&record).expect("request"),
        StopStarted::Requested
    );
    assert_eq!(
        run.join().expect("run thread"),
        1,
        "a requested stop records `cancelled`, exit 1"
    );
    let settled = found(root.path(), key.id()).expect("settled run");
    assert_eq!(settled.view.state, "cancelled");
    assert_eq!(settled.view.cleanup, Some("complete"));
    wait_for_pid_cleared(child, "the task's background child to stop with its group");
    assert_eq!(
        request_stop(&settled).expect("idempotent"),
        StopStarted::AlreadyClosed
    );
}

// Honest unknown (KTE-02/03): a follow cannot hang on an observation that
// stays unverifiable, and cannot report bytes it could not read as drained.
// Each fixture damages exactly one observation — a journal event payload for
// the workload read, or stdout's segment files for one stream's read — while
// the journal lookup keeps answering on every poll, so each deadline is
// proven independently of a successful lookup.

use std::os::unix::fs::PermissionsExt;

/// A workload that stays open until the fixture releases it, with no output.
#[cfg(feature = "fault-injection")]
const HOLD_UNTIL: &str = "while [ ! -f release.txt ]; do sleep 0.05; done";
/// Produces stdout lines for about a second, then settles cleanly.
#[cfg(feature = "fault-injection")]
const DRIPS: &str =
    "i=0; while [ $i -lt 20 ]; do echo out-$i; i=$((i+1)); sleep 0.05; done; exit 0";

#[cfg(feature = "fault-injection")]
fn drip_lines() -> Vec<u8> {
    (0..20)
        .map(|n| format!("out-{n}\n"))
        .collect::<String>()
        .into_bytes()
}

/// A run's retained log directory.
fn log_dir(root: &Path, id: RunId) -> PathBuf {
    root.join(".effigy/state/runs").join(id.to_string())
}

/// Restores a proof's retry budget even when libtest reuses its thread.
struct UnknownBudgetGuard(Option<Duration>);

impl Drop for UnknownBudgetGuard {
    fn drop(&mut self) {
        TEST_UNKNOWN_BUDGET.with(|slot| slot.set(self.0));
    }
}

fn arm_unknown_budget(budget: Duration) -> UnknownBudgetGuard {
    UnknownBudgetGuard(TEST_UNKNOWN_BUDGET.with(|slot| slot.replace(Some(budget))))
}

#[test]
fn retry_budget_is_local_to_its_thread_and_restored_after_the_proof() {
    let original = unknown_budget();
    {
        let _budget = arm_unknown_budget(Duration::from_millis(600));
        assert_eq!(unknown_budget(), Duration::from_millis(600));
        assert_eq!(
            std::thread::spawn(unknown_budget).join().unwrap(),
            UNKNOWN_BUDGET
        );
    }
    assert_eq!(unknown_budget(), original);
}

#[cfg(feature = "fault-injection")]
fn wait_for_workload(root: &Path, id: RunId) {
    // Steady state: every launch apply has been applied and verified, and
    // the custodian reads the run's effects again only at settle. Fixtures
    // damage evidence only inside this window.
    wait_for("the running workload", || {
        found(root, id).is_some_and(|record| record.view.state == "running")
    });
}

#[cfg(feature = "fault-injection")]
/// Refuses the first `count` crossings of `point`, then lets them through:
/// `usize::MAX` never recovers. Scoped by `with_hook`, so only the caller's
/// own reads fault; the fixture run's custody reads stay clean.
#[cfg(feature = "fault-injection")]
fn refuse_first(
    point: &'static str,
    count: usize,
) -> impl FnMut(&'static str) -> std::io::Result<()> {
    let mut seen = 0usize;
    move |name| {
        if name == point {
            seen += 1;
            if seen > count {
                return Ok(());
            }
            return Err(std::io::Error::other("injected"));
        }
        Ok(())
    }
}

/// Makes every stdout segment unreadable, so reading that one stream fails
/// until the same files are restored; stderr stays readable throughout.
fn hide_stdout_segments(dir: &Path) -> Vec<PathBuf> {
    let mut hidden = Vec::new();
    for entry in std::fs::read_dir(dir).expect("log directory") {
        let path = entry.expect("entry").path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(".stdout.") && name.ends_with(".log"))
        {
            let mut permissions = std::fs::metadata(&path).expect("metadata").permissions();
            permissions.set_mode(0o000);
            std::fs::set_permissions(&path, permissions).expect("hide segment");
            hidden.push(path);
        }
    }
    assert!(
        !hidden.is_empty(),
        "the fixture run captured stdout segments"
    );
    hidden
}

fn restore_segments(hidden: &[PathBuf]) {
    for path in hidden {
        let mut permissions = std::fs::metadata(path).expect("metadata").permissions();
        permissions.set_mode(0o600);
        std::fs::set_permissions(path, permissions).expect("restore segment");
    }
}

/// A workload observation that never verifies again ends the follow with the
/// reason it saw, inside the budget, although the journal lookup itself
/// answers on every poll. Nothing is reported drained, and the run survives.
#[test]
#[cfg(feature = "fault-injection")]
fn a_run_whose_workload_stays_unverifiable_ends_unknown_within_the_budget() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "workload-unknown");
    let run = start(root.path(), "hold-quiet", &key, HOLD_UNTIL);
    // Steady state: the launch is complete, so the fault affects only this
    // follower's own reads.
    wait_for_workload(root.path(), key.id());
    let _budget = arm_unknown_budget(Duration::from_millis(600));
    let mut collected = Collected::default();
    let mut offsets = Offsets::default();
    let started = Instant::now();
    let outcome =
        effigy_kernel::fault_injection::with_hook(refuse_first("RunEffects", usize::MAX), || {
            follow(
                root.path(),
                key.id(),
                &mut offsets,
                true,
                &mut collected.sink(),
            )
        });
    let elapsed = started.elapsed();
    std::fs::write(root.path().join("release.txt"), b"").expect("release the run");
    assert_eq!(run.join().expect("run thread"), 0);
    let Err(FollowError::Unknown(reason)) = outcome else {
        panic!("an unverifiable workload ends unknown: {outcome:?}");
    };
    assert!(reason.contains("could not tell"), "{reason}");
    assert!(
        elapsed >= Duration::from_millis(600),
        "the deadline bounds the retries: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the budget ends the follow, not a hang: {elapsed:?}"
    );
    assert_eq!(
        offsets,
        Offsets::default(),
        "nothing was reported as delivered"
    );
    let record = found(root.path(), key.id()).expect("the run is untouched");
    assert!(
        record.closed(),
        "the released run still settles: {record:?}"
    );
    assert_eq!(record.exit_code(), 0);
}

/// A workload observation that fails a few times and then verifies recovers:
/// the follow completes with every byte once, in order, and the run's real
/// result.
#[test]
#[cfg(feature = "fault-injection")]
fn a_briefly_unverifiable_workload_read_recovers_without_loss_or_duplicate() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "workload-transient");
    let run = start(root.path(), "drips", &key, DRIPS);
    wait_for_workload(root.path(), key.id());
    let _budget = arm_unknown_budget(Duration::from_secs(5));
    let mut collected = Collected::default();
    let mut offsets = Offsets::default();
    let ending = effigy_kernel::fault_injection::with_hook(refuse_first("RunEffects", 3), || {
        follow(
            root.path(),
            key.id(),
            &mut offsets,
            true,
            &mut collected.sink(),
        )
    })
    .expect("the transient failure recovers within the budget");
    assert_eq!(run.join().expect("run thread"), 0);
    let Ending::Settled(record) = ending else {
        panic!("the run settles while followed");
    };
    assert_eq!(record.exit_code(), 0, "the run's real result");
    assert_eq!(
        collected.stdout,
        drip_lines(),
        "every byte arrived once, in order"
    );
    assert_eq!(offsets.stdout, drip_lines().len() as u64);
}

/// A terminal run whose workload evidence stays unverifiable is not reported
/// settled either: the journal lookup keeps answering, the workload
/// observation does not, and the follow ends unknown within the budget.
#[cfg(feature = "fault-injection")]
#[test]
fn a_terminal_run_with_unverifiable_workload_evidence_is_not_reported_settled() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "terminal-workload-unknown");
    assert_eq!(
        start(root.path(), "quick", &key, "echo hi; exit 5")
            .join()
            .expect("run thread"),
        5
    );
    let _budget = arm_unknown_budget(Duration::from_millis(600));
    let mut collected = Collected::default();
    let mut offsets = Offsets::default();
    let outcome =
        effigy_kernel::fault_injection::with_hook(refuse_first("RunEffects", usize::MAX), || {
            follow(
                root.path(),
                key.id(),
                &mut offsets,
                true,
                &mut collected.sink(),
            )
        });
    assert!(
        matches!(&outcome, Err(FollowError::Unknown(_))),
        "a terminal run with unverifiable workload evidence cannot be settled success: {outcome:?}"
    );
    assert_eq!(offsets, Offsets::default(), "nothing was reported drained");
    let mut collected = Collected::default();
    let ending = follow(
        root.path(),
        key.id(),
        &mut Offsets::default(),
        true,
        &mut collected.sink(),
    )
    .expect("readable without the fault");
    let Ending::Settled(record) = ending else {
        panic!("terminal run");
    };
    assert_eq!(record.exit_code(), 5);
    assert_eq!(collected.stdout, b"hi\n" as &[u8]);
}

/// A terminal run whose one stream cannot be read is not reported settled or
/// drained; once the stream is readable again the same run reports its real
/// result and output.
#[test]
fn a_terminal_run_with_an_unreadable_log_is_not_reported_settled_or_drained() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "unreadable-log");
    assert_eq!(
        start(root.path(), "quick", &key, "echo hi; exit 5")
            .join()
            .expect("run thread"),
        5
    );
    let hidden = hide_stdout_segments(&log_dir(root.path(), key.id()));
    let _budget = arm_unknown_budget(Duration::from_millis(600));
    let mut collected = Collected::default();
    let mut offsets = Offsets::default();
    let outcome = follow(
        root.path(),
        key.id(),
        &mut offsets,
        true,
        &mut collected.sink(),
    );
    restore_segments(&hidden);
    assert!(
        matches!(&outcome, Err(FollowError::Unknown(reason)) if reason.contains("could not tell")),
        "an unread log cannot become settled success: {outcome:?}"
    );
    assert!(!collected.logs_gone, "a hidden log is not an absent log");
    assert!(
        collected.stdout.is_empty(),
        "no byte was reported delivered"
    );
    assert_eq!(offsets.stdout, 0, "nothing was reported drained");
    let mut collected = Collected::default();
    let ending = follow(
        root.path(),
        key.id(),
        &mut Offsets::default(),
        true,
        &mut collected.sink(),
    )
    .expect("readable again");
    let Ending::Settled(record) = ending else {
        panic!("terminal run");
    };
    assert_eq!(record.exit_code(), 5, "the real result is still there");
    assert_eq!(collected.stdout, b"hi\n" as &[u8]);
}

/// A stream that briefly cannot be read delays the snapshot and then
/// completes it: one exact read of both streams, no gap and no duplicate,
/// ending settled with the run's own result.
#[test]
fn a_briefly_unreadable_stream_recovers_to_one_exact_read() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "readable-again");
    assert_eq!(
        start(root.path(), "quick", &key, "echo hi; echo err >&2; exit 5")
            .join()
            .expect("run thread"),
        5
    );
    let hidden = hide_stdout_segments(&log_dir(root.path(), key.id()));
    let repair = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        restore_segments(&hidden);
    });
    let _budget = arm_unknown_budget(Duration::from_secs(5));
    let mut collected = Collected::default();
    let mut offsets = Offsets::default();
    let ending = follow(
        root.path(),
        key.id(),
        &mut offsets,
        false,
        &mut collected.sink(),
    )
    .expect("the transient failure recovers within the budget");
    repair.join().expect("repair thread");
    let Ending::Settled(record) = ending else {
        panic!("terminal run");
    };
    assert_eq!(record.exit_code(), 5);
    assert_eq!(collected.stdout, b"hi\n" as &[u8]);
    assert_eq!(collected.stderr, b"err\n" as &[u8]);
    assert_eq!(offsets.stdout, 3);
    assert_eq!(offsets.stderr, 4);
}

/// An open run's snapshot cannot pass while its workload evidence cannot be
/// verified: the single pass ends unknown within the budget instead of
/// returning an incomplete read as success.
#[test]
#[cfg(feature = "fault-injection")]
fn an_open_runs_snapshot_cannot_pass_with_unverifiable_workload_evidence() {
    let root = tempfile::tempdir().expect("root");
    let key = key(root.path(), "open-unread");
    let run = start(root.path(), "hold-quiet", &key, HOLD_UNTIL);
    wait_for_workload(root.path(), key.id());
    // Steady state only: launch applies read the run's effects back, so
    // damaging earlier would break the fixture run itself.
    let _budget = arm_unknown_budget(Duration::from_millis(600));
    let mut collected = Collected::default();
    let mut offsets = Offsets::default();
    let outcome =
        effigy_kernel::fault_injection::with_hook(refuse_first("RunEffects", usize::MAX), || {
            follow(
                root.path(),
                key.id(),
                &mut offsets,
                false,
                &mut collected.sink(),
            )
        });
    std::fs::write(root.path().join("release.txt"), b"").expect("release the run");
    assert_eq!(run.join().expect("run thread"), 0);
    assert!(
        matches!(outcome, Err(FollowError::Unknown(_))),
        "a snapshot that could not read its stream is not a success: {outcome:?}"
    );
    assert_eq!(offsets, Offsets::default());
}

/// Every observation owns its deadline: another stage's success never
/// retires it, its own success does, and expiry uses the full shipped
/// budget of fake-clock time (the proofs above shrink only their own
/// process's budget).
#[test]
fn each_observation_owns_its_deadline_and_no_other_resets_it() {
    let now = Instant::now();
    let spent = now - UNKNOWN_BUDGET - Duration::from_secs(1);
    let mut deadlines = RetryDeadlines::default();
    deadlines.0[Observation::Workload.slot()] = Some(spent);
    deadlines.0[Observation::Log(Stream::Stdout).slot()] = Some(spent);
    deadlines.observed(Observation::Journal);
    deadlines.observed(Observation::Log(Stream::Stderr));
    assert_eq!(
        deadlines.0[Observation::Workload.slot()],
        Some(spent),
        "another stage's success does not retire a failing stage's deadline"
    );
    assert_eq!(
        deadlines.0[Observation::Log(Stream::Stdout).slot()],
        Some(spent),
        "the other stream's success does not retire this stream's deadline"
    );
    let outcome = deadlines.retrying(Observation::Workload, "the reason".to_owned());
    assert!(
        matches!(outcome, Err(FollowError::Unknown(reason)) if reason == "the reason"),
        "past the budget the follow ends with that observation's reason"
    );
    deadlines.0[Observation::Workload.slot()] =
        Some(now - (UNKNOWN_BUDGET - Duration::from_secs(1)));
    deadlines
        .retrying(Observation::Workload, "again".to_owned())
        .expect("within the budget it keeps retrying");
    deadlines.observed(Observation::Workload);
    assert_eq!(
        deadlines.0[Observation::Workload.slot()],
        None,
        "its own success retires the deadline"
    );
    assert_eq!(
        deadlines.0[Observation::Log(Stream::Stdout).slot()],
        Some(spent),
        "and still nothing else's"
    );
}

/// The typed unknown reaches callers through the existing envelope, with the
/// original reason, under the run schema — no invented error schema.
#[test]
fn an_unknown_follow_maps_to_the_existing_unknown_envelope() {
    let error = follow_error(
        "run-9",
        FollowError::Unknown("the store was busy".to_owned()),
    );
    let RunnerError::RunControl {
        detail,
        details_json,
        ..
    } = error
    else {
        panic!("the typed envelope: {error:?}");
    };
    assert!(detail.contains("outcome unknown"), "{detail}");
    assert!(detail.contains("the store was busy"), "{detail}");
    let envelope: serde_json::Value = serde_json::from_str(&details_json).expect("envelope");
    assert_eq!(envelope["schema"], "effigy.run.v1");
    assert_eq!(envelope["state"], "unknown");
    assert_eq!(envelope["reason"], "the store was busy");
}

/// A foreground run whose recorded owner is verifiably gone is the state a
/// killed foreground command leaves behind: its sentinel still holds the gate
/// while it settles the run (effigy#986). `run status` must name that
/// settlement, `run stop` must signal nothing and report the record the
/// sentinel wrote, and the next invocation must not be told that a dead pid is
/// "already running".
#[test]
fn a_foreground_run_whose_owner_is_gone_offers_its_supported_settlement() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "owner-gone");
    let request = || TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    };
    let memory = TaskRun::begin_foreground(request()).expect("foreground admitted");
    let id = memory.id();
    // Rewrite exactly the holder diagnostics the kernel wrote, so the recorded
    // owner is a process that provably does not exist. The gate itself is still
    // the run's own: this is a sentinel that outlived its owner, not a free
    // lock, and nothing may be signalled from the bytes.
    rewrite_holder_as_gone(directory.path(), id);

    let record = found(directory.path(), id).expect("the held run is readable");
    assert_eq!(record.view.state, "interrupted");
    assert_eq!(record.view.pid, None);
    let text = status(directory.path(), &id.to_string(), false).expect("status");
    assert!(
        text.contains(&format!("next     effigy run stop {id}")),
        "{text}"
    );
    assert!(text.contains("state    interrupted"), "{text}");
    let json = status(directory.path(), &id.to_string(), true).expect("json status");
    let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed["run"]["state"], "interrupted");
    assert_eq!(parsed["run"]["pid"], serde_json::Value::Null);

    // Seed the sentinel's parked row while custody is still open.
    write_settled_record(directory.path(), id, "unknown", "incomplete");

    let root = directory.path().to_path_buf();
    let selector = id.to_string();
    let stopping = std::thread::spawn(move || {
        stop(
            &root,
            &selector,
            Duration::from_secs(20),
            PipePolicy::RefuseEscaped,
            false,
        )
    });
    // The real owner in this fixture can still prove closure. Its interrupted
    // settlement upgrades the parked row before releasing the gate.
    std::thread::sleep(Duration::from_millis(200));
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
    let text = stopping.join().expect("stop thread").expect("stop settles");
    assert!(
        text.contains("settled by its sentinel: interrupted (cleanup complete)"),
        "{text}"
    );
}

/// A new invocation against that same held gate names the gone owner and its
/// supported settlement instead of reporting a dead pid as running.
#[test]
fn a_held_foreground_run_with_a_gone_owner_is_not_reported_as_running() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "owner-gone-admission");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    rewrite_holder_as_gone(directory.path(), id);
    let error = TaskRun::begin(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: true,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect_err("a held gate refuses the second invocation");
    let crate::runner::error::RunnerError::TaskLockConflict(details) = &error else {
        panic!("expected a lock conflict, got {error:?}");
    };
    let remediation = &details.remediation;
    assert!(
        remediation.contains("foreground run whose owner is gone"),
        "{remediation}"
    );
    assert!(!remediation.contains("is already running"), "{remediation}");
    assert!(
        remediation.contains(&format!("settle it with `effigy run stop {id}`")),
        "{remediation}"
    );
    assert!(
        remediation.contains(&format!("`effigy run status {id}`")),
        "{remediation}"
    );
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// Replace the one held gate body this fixture's run wrote with the same body
/// naming `pid`. The writer's own shape is preserved.
fn rewrite_holder_pid(checkout: &Path, run: RunId, pid: u32) {
    let path = held_gate_path(checkout, run);
    let body = std::fs::read_to_string(&path).expect("gate body");
    let mut value: serde_json::Value = serde_json::from_str(&body).expect("gate body json");
    assert_eq!(value["run"], run.to_string());
    value["pid"] = serde_json::json!(pid);
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).expect("rewritten gate body");
}

/// Replace the one held gate body this fixture's run wrote with the same body
/// naming a process that cannot exist. The writer's own shape is preserved.
fn rewrite_holder_as_gone(checkout: &Path, run: RunId) {
    // Beyond every platform's pid range: the identity observation is a proven
    // absence, never a numeric guess.
    rewrite_holder_pid(checkout, run, i32::MAX as u32 - 1);
}

/// The exact `.gate` inode whose body records `run`, found inside this
/// fixture's own state directory.
fn held_gate_path(checkout: &Path, run: RunId) -> PathBuf {
    let gates = checkout.join(".effigy/state/gates");
    let mut found = Vec::new();
    for scope in std::fs::read_dir(&gates).expect("gate scopes") {
        let scope = scope.expect("gate scope entry").path();
        if !scope.is_dir() {
            continue;
        }
        for gate in std::fs::read_dir(&scope).expect("gate entries") {
            let gate = gate.expect("gate entry").path();
            if gate.extension().and_then(|ext| ext.to_str()) != Some("gate") {
                continue;
            }
            let body = std::fs::read_to_string(&gate).unwrap_or_default();
            if serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .is_some_and(|value| value["run"] == run.to_string())
            {
                found.push(gate);
            }
        }
    }
    assert_eq!(found.len(), 1, "exactly one gate names this run: {found:?}");
    found.remove(0)
}

/// What a settling foreground sentinel records for a run it settled.
fn write_settled_record(checkout: &Path, run: RunId, outcome: &str, cleanup: &str) {
    let cx = effect_context(OpenReason::Shell);
    let root = checkout_effects_root(checkout).expect("checkout journal");
    let checkout_id = checkout_identity(checkout, run);
    effigy_kernel::run::record_terminal(
        &cx,
        root,
        &effigy_kernel::run::TerminalRecord {
            run_id: run.to_string(),
            checkout: checkout_id,
            boot: effigy_kernel::ident::boot_identity()
                .verified()
                .cloned()
                .expect("boot identity")
                .as_str()
                .to_owned(),
            task: "owner-gone".into(),
            outcome: outcome.to_owned(),
            exit_code: None,
            signal: None,
            cleanup: cleanup.to_owned(),
            closed_at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis() as i64),
        },
    )
    .expect("the settling record is written");
}

/// The checkout the run's own gate body names: the identity its owner used.
fn checkout_identity(checkout: &Path, run: RunId) -> String {
    let body = std::fs::read_to_string(held_gate_path(checkout, run)).expect("gate body");
    let value: serde_json::Value = serde_json::from_str(&body).expect("gate body json");
    serde_json::from_value::<effigy_kernel::id::CheckoutId>(
        value["foreground"]["owner"]["scope"]["Checkout"].clone(),
    )
    .expect("the gate body names the owning checkout")
    .text()
}

fn write_parked_snapshot(checkout: &Path, run: &str, task: &str, pgids: Vec<u32>) {
    write_parked_snapshot_with(
        checkout,
        run,
        task,
        pgids,
        std::process::id(),
        effigy_kernel::ident::process_identity(std::process::id())
            .verified()
            .cloned(),
        Some(false),
    );
}

fn write_parked_snapshot_with(
    checkout: &Path,
    run: &str,
    task: &str,
    pgids: Vec<u32>,
    sentinel_pid: u32,
    sentinel_identity: Option<effigy_kernel::ident::ProcessIdentity>,
    pipe_held: Option<bool>,
) {
    let root = checkout_effects_root(checkout).expect("checkout journal");
    effigy_kernel::supervise::park::write_snapshot(
        root,
        &effigy_kernel::supervise::park::ParkedHolder {
            schema: effigy_kernel::supervise::park::PARKED_SCHEMA.into(),
            run: run.to_owned(),
            task: task.to_owned(),
            sentinel_pid,
            owner_pid: 1,
            checkout: checkout.display().to_string(),
            pgids,
            state: "parked".into(),
            sentinel_identity,
            pipe_held,
        },
    )
    .expect("parked snapshot");
}

/// `run stop` on a parked run refuses while a named member lives (even with
/// `--abandon-pipe-holders`), then succeeds once the fixture process is gone
/// and a stand-in drops the snapshot.
#[test]
fn run_stop_refuses_named_live_members_then_releases_once_gone() {
    use std::os::unix::process::CommandExt;
    let directory = tempfile::tempdir().expect("checkout");
    let mut command = std::process::Command::new("/bin/sleep");
    command.arg("30");
    // SAFETY: setsid is async-signal-safe and runs only in this child.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().expect("setsid sleep");
    let pid = child.id();
    let run = "releasefixture0000000001";
    write_parked_snapshot(directory.path(), run, "validate:release", vec![pid]);
    for policy in [PipePolicy::RefuseEscaped, PipePolicy::AbandonEscaped] {
        let error = stop(
            directory.path(),
            run,
            Duration::from_millis(200),
            policy,
            false,
        )
        .expect_err("live member");
        let crate::runner::error::RunnerError::TaskInvocation(detail) = error else {
            panic!("expected a refusal, got {error:?}");
        };
        assert!(detail.contains(&pid.to_string()), "{detail}");
        assert!(detail.contains("signals nothing"), "{detail}");
    }
    assert!(
        child.try_wait().expect("poll live group child").is_none(),
        "run stop must never signal a live parked group member"
    );
    let _ = child.kill();
    let _ = child.wait();
    let root = directory.path().to_path_buf();
    let dropping = std::thread::spawn(move || {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            let state = checkout_effects_root(&root).expect("root");
            if effigy_kernel::supervise::park::release_requested(state, run)
                != effigy_kernel::supervise::park::ReleaseRequest::None
            {
                let _ = effigy_kernel::supervise::park::remove_snapshot(state, run);
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("release file never appeared");
    });
    let text = stop(
        directory.path(),
        run,
        Duration::from_secs(5),
        PipePolicy::RefuseEscaped,
        false,
    )
    .expect("released");
    dropping.join().expect("stand-in sentinel");
    assert!(text.contains("released"), "{text}");
    assert!(text.contains("validate:release"), "{text}");
}

/// `run stop` names the parked holder and the exact stop command when the
/// sentinel has not dropped custody.
#[test]
fn run_stop_names_a_parked_holder_when_custody_stays() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "parked-stop");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    rewrite_holder_as_gone(directory.path(), id);
    write_parked_snapshot(directory.path(), &id.to_string(), "parked-stop", Vec::new());
    let error = stop(
        directory.path(),
        &id.to_string(),
        Duration::from_millis(50),
        PipePolicy::RefuseEscaped,
        false,
    )
    .expect_err("still held");
    let crate::runner::error::RunnerError::RunControl { detail, .. } = error else {
        panic!("expected run-control pending, got {error:?}");
    };
    assert!(detail.contains("sentinel pid"), "{detail}");
    assert!(
        detail.contains(&format!("effigy run stop {id}")),
        "{detail}"
    );
    assert!(detail.contains("parked-stop"), "{detail}");
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// `run stop` names the parked holder when the owner's process identity is
/// unverifiable (pid 0 is outside the process range), not only when it is gone.
#[test]
fn run_stop_names_a_parked_holder_when_the_owner_is_unverified() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "parked-unknown");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    // pid 0 is Observed::Unknown, so view.state is `unknown`; `run stop` still
    // handles the parked snapshot directly without signalling any owner.
    rewrite_holder_pid(directory.path(), id, 0);
    write_parked_snapshot(
        directory.path(),
        &id.to_string(),
        "parked-unknown",
        Vec::new(),
    );
    let error = stop(
        directory.path(),
        &id.to_string(),
        Duration::from_millis(50),
        PipePolicy::RefuseEscaped,
        false,
    )
    .expect_err("still held");
    let crate::runner::error::RunnerError::RunControl { detail, .. } = error else {
        panic!("expected run-control pending, got {error:?}");
    };
    assert!(detail.contains("no signal was sent"), "{detail}");
    assert!(detail.contains("sentinel pid"), "{detail}");
    assert!(
        detail.contains(&format!("effigy run stop {id}")),
        "{detail}"
    );
    assert!(detail.contains("parked-unknown"), "{detail}");
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// `run status` names the parked holder and `run stop` as next.
#[test]
fn run_status_names_a_parked_holder() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "parked-status");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    rewrite_holder_as_gone(directory.path(), id);
    write_parked_snapshot(
        directory.path(),
        &id.to_string(),
        "parked-status",
        Vec::new(),
    );
    let text = status(directory.path(), &id.to_string(), false).expect("status");
    assert!(text.contains("holder   run"), "{text}");
    assert!(text.contains("sentinel pid"), "{text}");
    assert!(
        text.contains(&format!("next     effigy run stop {id}")),
        "{text}"
    );
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// A lock wait against a parked sentinel names the holder and `run stop`.
#[test]
fn a_parked_foreground_holder_names_the_stop_command() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "parked-lock");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    rewrite_holder_as_gone(directory.path(), id);
    write_parked_snapshot(directory.path(), &id.to_string(), "parked-lock", Vec::new());
    let error = TaskRun::begin(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: true,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect_err("held gate");
    let crate::runner::error::RunnerError::TaskLockConflict(details) = &error else {
        panic!("expected a lock conflict, got {error:?}");
    };
    let remediation = &details.remediation;
    assert!(remediation.contains("sentinel pid"), "{remediation}");
    assert!(
        remediation.contains(&format!("effigy run stop {id}")),
        "{remediation}"
    );
    assert!(
        details
            .details_json
            .as_deref()
            .is_some_and(|json| json.contains("release_command")
                && json.contains(&format!("effigy run stop {id}"))),
        "{details:?}"
    );
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

fn clear_via_stop(checkout: &Path, run: &str, json: bool) -> Result<String, RunnerError> {
    run_runs(RunsArgs {
        repo_override: Some(checkout.to_path_buf()),
        output_json: json,
        action: RunsAction::Stop {
            run: run.to_owned(),
            wait_ms: None,
            abandon_pipe_holders: false,
        },
    })
}

/// `effigy run stop <RUN_ID>` refuses while any recorded process PID is
/// alive (without signalling it), surfaces the hint on `run status`, and then
/// sets `runs.residue_ack` via the kernel store once dead so subsequent runs admit.
#[test]
fn run_stop_refuses_live_pid_then_clears_residue_and_reports_json_and_text() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "ack-control");
    let request = || TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: true,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    };
    let run = TaskRun::begin(request()).expect("initial run admitted");
    let id = run.id();
    let warnings = run.close(effigy_kernel::outcome::WorkloadOutcome::Succeeded);
    assert!(warnings.is_empty(), "{warnings:?}");

    let mut live_child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn sleep");
    let live_pid = live_child.id();
    let live_identity = effigy_kernel::ident::process_identity(live_pid)
        .verified()
        .cloned()
        .expect("live child identity");
    let live_json = serde_json::to_string(&live_identity).expect("serialize live identity");

    let state_root = checkout_effects_root(directory.path()).expect("effects root");
    {
        let conn =
            rusqlite::Connection::open(state_root.path().join(effigy_kernel::store::DB_NAME))
                .expect("open db");
        conn.execute(
            "UPDATE runs SET phase='closed', cleanup_outcome='incomplete', residue_ack=NULL, \
             owner_identity=NULL, supervisor_identity=NULL, sentinel_identity=?2 WHERE run_id=?1",
            rusqlite::params![id.to_string(), live_json],
        )
        .expect("stage closed incomplete run");
    }

    let status_text = run_runs(RunsArgs {
        repo_override: Some(directory.path().to_path_buf()),
        output_json: false,
        action: RunsAction::Status {
            run: id.to_string(),
        },
    })
    .expect("run status");
    assert!(
        status_text.contains(&format!("effigy run stop {id}")),
        "{status_text}"
    );

    let refused =
        clear_via_stop(directory.path(), &id.to_string(), false).expect_err("live pid must refuse");
    let detail = refused.to_string();
    assert!(detail.contains(&live_pid.to_string()), "{detail}");
    assert!(detail.contains("signals nothing"), "{detail}");
    assert!(
        live_child.try_wait().expect("poll live child").is_none(),
        "run stop must not signal a live recorded residue process"
    );

    let _ = live_child.kill();
    let _ = live_child.wait();

    let json_text = clear_via_stop(directory.path(), &id.to_string(), true)
        .expect("stop residue json succeeds");
    let payload: serde_json::Value = serde_json::from_str(&json_text).expect("valid json");
    assert_eq!(payload["schema"], "effigy.run.v1");
    assert_eq!(payload["schema_version"], 1);
    assert_eq!(payload["stop"], "cleared-residue");
    assert_eq!(payload["run"]["run_id"], id.to_string());
    assert!(payload["acknowledged_at_epoch_ms"].as_i64().is_some());

    // A second `run stop` sees the run as already closed (no unacknowledged residue left).
    let again =
        clear_via_stop(directory.path(), &id.to_string(), true).expect("already-closed succeeds");
    let again_payload: serde_json::Value = serde_json::from_str(&again).expect("valid json");
    assert_eq!(again_payload["stop"], "already-closed");

    let successor = TaskRun::begin(request()).expect("acknowledged run unblocks successor");
    let warnings = successor.close(effigy_kernel::outcome::WorkloadOutcome::Succeeded);
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn run_acknowledge_reports_skipped_pending_interpolation_and_distinguishes_terminal_records() {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let _lock = crate::contract_test_support::lock_test();
    let home = tempfile::tempdir().expect("effigy home");
    let effigy_home = home.path().join(".effigy");
    let env_dir = effigy_home.join("compose-env");
    std::fs::create_dir_all(&env_dir).unwrap();
    std::fs::set_permissions(&env_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let unbound_file = env_dir.join("compose-pending.env");
    {
        let _f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&unbound_file)
            .unwrap();
    }
    let _env = crate::contract_test_support::EnvGuard::set_many(&[(
        "EFFIGY_TEST_CONTAINERS_HOME",
        Some(effigy_home.display().to_string()),
    )]);

    let mut dead_child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn sleep");
    let dead_id = effigy_kernel::ident::process_identity(dead_child.id())
        .verified()
        .cloned()
        .expect("dead child identity");
    let _ = dead_child.kill();
    let _ = dead_child.wait();

    let directory = tempfile::tempdir().expect("checkout");
    let stage_pending_run = |task_name: &str| {
        let tgt = target(directory.path(), task_name);
        let run = TaskRun::begin(TaskRunRequest {
            target: &tgt,
            lock_wait_ms: 0,
            custody: true,
            scratch: false,
            managed_run_token: None,
            args: &[],
            key: None,
            admission: None,
            cwd: None,
        })
        .expect("run admitted");
        let id = run.id();
        let warnings = run.close(effigy_kernel::outcome::WorkloadOutcome::Succeeded);
        assert!(warnings.is_empty(), "{warnings:?}");

        let state_root = checkout_effects_root(directory.path()).expect("effects root");
        let conn =
            rusqlite::Connection::open(state_root.path().join(effigy_kernel::store::DB_NAME))
                .expect("open db");
        let resource = effigy_kernel::id::ResourceId::environment(
            effigy_kernel::id::CheckoutId::new(effigy_kernel::id::CheckoutKind::Primary, [1; 16]),
            "pending",
        )
        .unwrap();
        let spec = effigy_kernel::run::EffectSpec {
            target: effigy_kernel::run::Fence {
                resource,
                generation: effigy_kernel::id::Generation::new(1),
            },
            kind: "kernel:process".to_owned(),
            payload: serde_json::Value::Null,
            settlement: effigy_kernel::run::Settlement::Release(serde_json::Value::Null),
            required: true,
        };
        let receipt = serde_json::json!({
            "interpolation_v1": {
                "identity": dead_id,
                "pgid": 0,
                "nonce": "pending-nonce",
                "grace_millis": 100,
            },
            "binding": { "pending": true },
        });
        conn.execute(
            "UPDATE runs SET phase='closed', cleanup_outcome='incomplete', residue_ack=NULL, \
             owner_identity=NULL, supervisor_identity=NULL WHERE run_id=?1",
            [id.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events(run_id, seq, effect_id, kind, target, settlement, state, receipt, error, wall_time) \
             VALUES (?1, 1, '1', 'kernel:process', ?2, ?3, 'residue', ?4, 'retained interpolation requires its live descriptor owner', 1)",
            rusqlite::params![
                id.to_string(),
                serde_json::to_string(&spec).unwrap(),
                serde_json::to_string(&spec.settlement).unwrap(),
                receipt.to_string()
            ],
        )
        .unwrap();
        id
    };

    let human_id = stage_pending_run("ack-pending-human");
    let human_text =
        clear_via_stop(directory.path(), &human_id.to_string(), false).expect("human clear");
    assert!(human_text.contains("residue cleared"), "{human_text}");
    assert!(human_text.contains("effigy doctor"), "{human_text}");
    assert!(unbound_file.exists());

    let json_id = stage_pending_run("ack-pending-json");
    let json_text =
        clear_via_stop(directory.path(), &json_id.to_string(), true).expect("json clear");
    let payload: serde_json::Value = serde_json::from_str(&json_text).expect("valid json");
    assert_eq!(payload["stop"], "cleared-residue");
    assert!(payload["legacy_interpolation_notice"]
        .as_str()
        .is_some_and(|reason| reason.contains("effigy doctor")));
    assert!(unbound_file.exists());

    // Foreground terminal marker without a parked snapshot refuses `run stop`.
    let fg_target = target(directory.path(), "ack-fg-vs-terminal");
    let fg = TaskRun::begin_foreground(TaskRunRequest {
        target: &fg_target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let fg_id = fg.id();

    let checkout_id = std::fs::read_dir(directory.path().join(".effigy/state/gates"))
        .expect("gate scopes")
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .flat_map(|scope| {
            std::fs::read_dir(scope.path())
                .into_iter()
                .flatten()
                .flatten()
        })
        .find_map(|gate| {
            let body = std::fs::read_to_string(gate.path()).ok()?;
            let value: serde_json::Value = serde_json::from_str(&body).ok()?;
            (value["run"] == fg_id.to_string())
                .then(|| {
                    serde_json::from_value::<effigy_kernel::id::CheckoutId>(
                        value["foreground"]["owner"]["scope"]["Checkout"].clone(),
                    )
                    .ok()
                })
                .flatten()
        })
        .expect("checkout id on foreground gate")
        .text();
    let warnings = fg.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
    effigy_kernel::run::record_terminal(
        &effect_context(OpenReason::Shell),
        checkout_effects_root(directory.path()).expect("checkout journal"),
        &effigy_kernel::run::TerminalRecord {
            run_id: fg_id.to_string(),
            checkout: checkout_id,
            boot: effigy_kernel::ident::boot_identity()
                .verified()
                .cloned()
                .expect("boot identity")
                .as_str()
                .to_owned(),
            task: "ack-fg-vs-terminal".into(),
            outcome: "interrupted".into(),
            exit_code: None,
            signal: None,
            cleanup: "complete".into(),
            closed_at_ms: 1,
        },
    )
    .expect("record terminal");
    let terminal_err = clear_via_stop(directory.path(), &fg_id.to_string(), false).unwrap_err();
    assert!(
        terminal_err
            .to_string()
            .contains("foreground terminal record"),
        "{terminal_err}"
    );
}

/// A signalled foreground stop whose custody gate is still held past the wait
/// window must say the signal was delivered and point at `run status` — never
/// that the run is unaffected or that no signal was sent (effigy#1259). Both
/// the parked-snapshot and the snapshot-free shapes keep the existing unknown
/// JSON payload fields.
#[test]
fn signalled_foreground_pending_custody_names_the_signal_and_the_status_recheck() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "signalled-pending");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    let record = found(directory.path(), id).expect("the held run is readable");
    assert_eq!(record.view.state, "running");

    let wait = Duration::from_millis(50);
    let error = signalled_pending_custody(
        &record,
        wait,
        "the verified foreground owner was signalled but custody has not released its gate",
    );
    let RunnerError::RunControl {
        code,
        detail,
        details_json,
    } = error
    else {
        panic!("expected run-control unknown, got {error:?}");
    };
    assert_eq!(code, 1);
    assert!(
        detail.contains("stop signal was delivered to the verified foreground owner"),
        "{detail}"
    );
    assert!(
        detail.contains("custody has not released its gate within 50 ms"),
        "{detail}"
    );
    assert!(
        detail.contains(&format!("effigy run status {id}")),
        "{detail}"
    );
    assert!(!detail.contains("unaffected"), "{detail}");
    assert!(!detail.contains("No signal was sent"), "{detail}");
    let envelope: serde_json::Value = serde_json::from_str(&details_json).expect("envelope");
    assert_eq!(envelope["schema"], "effigy.run.v1");
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["selector"], id.to_string());
    assert_eq!(envelope["state"], "unknown");
    assert!(
        envelope["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("signalled")),
        "{envelope}"
    );
    assert!(envelope.get("holder").is_none(), "{envelope}");
    // No parked snapshot either: the retained live custody is surfaced
    // instead of the bare unknown (effigy#1361).
    assert!(detail.contains("Retained custody"), "{detail}");
    assert!(detail.contains("no parked snapshot was found"), "{detail}");
    assert!(detail.contains("owner live"), "{detail}");
    assert_eq!(
        envelope["retained_custody"]["parked_snapshot"], "absent",
        "{envelope}"
    );
    assert_eq!(envelope["retained_custody"]["owner"], "live", "{envelope}");
    assert_eq!(
        envelope["retained_custody"]["holder_pid"].as_u64(),
        Some(u64::from(std::process::id())),
        "{envelope}"
    );
    assert!(
        envelope["retained_custody"]["gate"]
            .as_str()
            .is_some_and(|gate| !gate.is_empty()),
        "{envelope}"
    );
    assert_eq!(
        envelope["retained_custody"]["task"], "signalled-pending",
        "{envelope}"
    );
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// The parked-snapshot shape of the signalled-pending-custody error still
/// names the holder and the release command alongside the delivered signal
/// (effigy#1259).
#[test]
fn signalled_foreground_pending_custody_names_a_parked_holder() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "signalled-parked");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    write_parked_snapshot(
        directory.path(),
        &id.to_string(),
        "signalled-parked",
        Vec::new(),
    );
    let record = found(directory.path(), id).expect("the held run is readable");

    let error = signalled_pending_custody(
        &record,
        Duration::from_millis(50),
        "the verified foreground owner was signalled but custody has not released its gate",
    );
    let RunnerError::RunControl {
        code,
        detail,
        details_json,
    } = error
    else {
        panic!("expected run-control unknown, got {error:?}");
    };
    assert_eq!(code, 1);
    assert!(
        detail.contains("stop signal was delivered to the verified foreground owner"),
        "{detail}"
    );
    assert!(
        detail.contains(&format!("effigy run status {id}")),
        "{detail}"
    );
    assert!(detail.contains("sentinel pid"), "{detail}");
    assert!(
        detail.contains(&format!("effigy run stop {id}")),
        "{detail}"
    );
    assert!(!detail.contains("unaffected"), "{detail}");
    assert!(!detail.contains("No signal was sent"), "{detail}");
    let envelope: serde_json::Value = serde_json::from_str(&details_json).expect("envelope");
    assert_eq!(envelope["schema"], "effigy.run.v1");
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["selector"], id.to_string());
    assert_eq!(envelope["state"], "unknown");
    assert!(
        envelope["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("signalled")),
        "{envelope}"
    );
    assert!(
        envelope["holder"]["sentinel_pid"].as_u64().is_some(),
        "{envelope}"
    );
    assert!(
        envelope["release_command"]
            .as_str()
            .is_some_and(|command| command == format!("effigy run stop {id}")),
        "{envelope}"
    );
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// The un-signalled paths keep their existing wording: `unknown` still says
/// the run itself is unaffected, and `parked_or_unknown` with a snapshot
/// still says no signal was sent (effigy#1259).
#[test]
fn unsignalled_unknown_paths_keep_their_existing_wording() {
    let unaffected = unknown("run-9", "the store was busy");
    let RunnerError::RunControl { detail, .. } = unaffected else {
        panic!("expected run-control unknown");
    };
    assert!(detail.contains("The run itself is unaffected"), "{detail}");

    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "unsignalled-parked");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    write_parked_snapshot(
        directory.path(),
        &id.to_string(),
        "unsignalled-parked",
        Vec::new(),
    );
    let record = found(directory.path(), id).expect("the held run is readable");
    let error = parked_or_unknown(&record, "foreground owner is no longer verified");
    let RunnerError::RunControl { detail, .. } = error else {
        panic!("expected run-control unknown");
    };
    assert!(detail.contains("No signal was sent"), "{detail}");
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// An interrupted foreground run whose gate is still held, with no parked
/// snapshot found, surfaces the retained custody in `run stop` instead of
/// the bare unknown: what holds the gate, that `run release` applies only
/// once the sentinel parks and publishes a snapshot, and a qualified
/// possible cause with its conditional recovery (effigy#1361). No signal
/// is sent and no sentinel pid is fabricated from the gone owner's
/// recorded holder pid. The real owner-death fixture below proves the
/// same surface against a process that actually died.
#[test]
fn interrupted_foreground_stop_without_a_parked_snapshot_surfaces_retained_custody() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "retained-custody");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    // The recorded owner is gone while this fixture's sentinel still holds
    // the gate; no parked snapshot has been written.
    rewrite_holder_as_gone(directory.path(), id);

    let record = found(directory.path(), id).expect("the held run is readable");
    assert_eq!(record.view.state, "interrupted");
    assert!(matches!(
        record.parked_snapshot_observed(),
        ParkedSnapshot::Absent
    ));
    let custody = record.retained_custody().expect("retained custody");
    assert_eq!(custody.owner, "gone");
    assert_eq!(custody.holder_pid, i32::MAX as u32 - 1);

    let error = stop(
        directory.path(),
        &id.to_string(),
        Duration::from_millis(50),
        PipePolicy::RefuseEscaped,
        false,
    )
    .expect_err("custody has not released; stop cannot settle the run");
    let RunnerError::RunControl {
        code,
        detail,
        details_json,
    } = error
    else {
        panic!("expected run-control unknown, got {error:?}");
    };
    assert_eq!(code, 1);
    assert!(detail.contains("outcome unknown"), "{detail}");
    assert!(detail.contains("no signal was sent"), "{detail}");
    assert!(detail.contains("Retained custody"), "{detail}");
    assert!(detail.contains("foreground gate"), "{detail}");
    assert!(detail.contains("owner gone"), "{detail}");
    assert!(
        detail.contains(&format!("recorded holder pid {}", i32::MAX - 1)),
        "{detail}"
    );
    assert!(detail.contains("no parked snapshot was found"), "{detail}");
    assert!(
        detail.contains(&format!("effigy run stop {id}")),
        "{detail}"
    );
    assert!(
        detail.contains("applies only once the sentinel has parked"),
        "{detail}"
    );
    // The cause is qualified, never asserted: a held gate and a gone owner
    // do not prove which processes, if any, still delay the sentinel.
    assert!(
        detail.contains("may still be holding custody while it settles"),
        "{detail}"
    );
    assert!(detail.contains("for example"), "{detail}");
    assert!(detail.contains("watch-pipe peer"), "{detail}");
    assert!(
        !detail.contains("is still waiting on surviving child processes"),
        "{detail}"
    );
    assert!(
        detail.contains(&format!("effigy run status {id}")),
        "{detail}"
    );
    assert!(
        detail.contains("stopping them through their own owner may let the sentinel settle"),
        "{detail}"
    );
    assert!(
        !detail.contains("stop the surviving child process group"),
        "{detail}"
    );
    assert!(!detail.contains("The run itself is unaffected"), "{detail}");
    assert!(!detail.contains("sentinel pid"), "{detail}");
    assert!(!detail.contains("Release with"), "{detail}");

    let envelope: serde_json::Value = serde_json::from_str(&details_json).expect("envelope");
    assert_eq!(envelope["schema"], "effigy.run.v1");
    assert_eq!(envelope["schema_version"], 1);
    assert_eq!(envelope["selector"], id.to_string());
    assert_eq!(envelope["state"], "unknown");
    assert!(
        envelope["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("owner is gone")),
        "{envelope}"
    );
    assert_eq!(envelope["retained_custody"]["owner"], "gone", "{envelope}");
    assert_eq!(
        envelope["retained_custody"]["parked_snapshot"], "absent",
        "{envelope}"
    );
    assert_eq!(
        envelope["retained_custody"]["holder_pid"].as_u64(),
        Some(u64::from(i32::MAX as u32 - 1)),
        "{envelope}"
    );
    assert_eq!(
        envelope["retained_custody"]["task"], "retained-custody",
        "{envelope}"
    );
    assert!(
        envelope["retained_custody"]["gate"]
            .as_str()
            .is_some_and(|gate| !gate.is_empty()),
        "{envelope}"
    );
    assert!(envelope.get("holder").is_none(), "{envelope}");
    assert!(envelope.get("release_command").is_none(), "{envelope}");
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// Overwrite the snapshot `write_parked_snapshot` published with bytes that
/// cannot decode, so the read fails instead of proving absence.
fn corrupt_parked_snapshot(checkout: &Path, run: &str) {
    fn find_named(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
        if depth == 0 {
            return None;
        }
        for entry in std::fs::read_dir(dir).ok()? {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find_named(&path, name, depth - 1) {
                    return Some(found);
                }
            } else if path.file_name().and_then(|name| name.to_str()) == Some(name) {
                return Some(path);
            }
        }
        None
    }
    let snapshot =
        find_named(checkout, &format!("{run}.json"), 6).expect("the published snapshot file");
    std::fs::write(&snapshot, b"not a parked snapshot").expect("corrupt snapshot");
}

/// An unreadable parked snapshot is qualified evidence, not absence: the
/// sentinel may already be parked while publication or reading fails, so
/// the diagnostic must not claim release cannot apply (effigy#1361).
#[test]
fn unreadable_parked_snapshot_is_not_reported_as_absent() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "retained-unreadable");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    rewrite_holder_as_gone(directory.path(), id);
    write_parked_snapshot(
        directory.path(),
        &id.to_string(),
        "retained-unreadable",
        Vec::new(),
    );
    corrupt_parked_snapshot(directory.path(), &id.to_string());

    let record = found(directory.path(), id).expect("the held run is readable");
    assert_eq!(record.view.state, "interrupted");
    assert!(matches!(
        record.parked_snapshot_observed(),
        ParkedSnapshot::Unreadable(_)
    ));

    let error = parked_or_unknown(
        &record,
        "the run's owner is gone and its sentinel has not released custody; no signal was sent",
    );
    let RunnerError::RunControl {
        detail,
        details_json,
        ..
    } = error
    else {
        panic!("expected run-control unknown, got {error:?}");
    };
    assert!(
        detail.contains("parked snapshot could not be read"),
        "{detail}"
    );
    assert!(
        detail.contains("may apply if the sentinel has parked"),
        "{detail}"
    );
    assert!(
        detail.contains("may still be holding custody while it settles"),
        "{detail}"
    );
    assert!(!detail.contains("no parked snapshot was found"), "{detail}");
    assert!(!detail.contains("applies only once"), "{detail}");

    let envelope: serde_json::Value = serde_json::from_str(&details_json).expect("envelope");
    assert_eq!(envelope["state"], "unknown");
    assert_eq!(
        envelope["retained_custody"]["parked_snapshot"], "unreadable",
        "{envelope}"
    );
    assert_eq!(envelope["retained_custody"]["owner"], "gone", "{envelope}");
    assert!(envelope.get("holder").is_none(), "{envelope}");
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// Fixture directory passed to the owner child: it publishes its run id
/// and the surviving workload's pid there before blocking in the workload.
const RETAINED_FIXTURE_ENV: &str = "EFFIGY_RETAINED_CUSTODY_FIXTURE";

/// The real owner for `real_owner_death_with_surviving_child...`: admits a
/// foreground run whose workload traps TERM and loops, then blocks in it
/// until the parent SIGKILLs this process. The sentinel (a separate
/// process this owner spawned) keeps the gate; the workload leader keeps
/// its process group unproved until the sentinel's grace escalation.
#[test]
#[ignore = "child entry for the retained-custody owner-death fixture"]
fn retained_custody_owner_child() {
    let root = PathBuf::from(
        std::env::var_os(RETAINED_FIXTURE_ENV).expect("parent provides the fixture checkout"),
    );
    let target = target(&root, "retained-real-owner");
    let mut run = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    std::fs::write(root.join("retained-run-id"), run.id().to_string()).expect("publish the run id");
    let _ = run_plain(
        &mut run,
        PlainCommand {
            remote_command: None,
            command: "trap \"\" TERM; printf '%s' \"$$\" > retained-workload-pid; \
                      while :; do sleep 1; done",
            cwd: &root,
            env: Vec::new(),
            capture: true,
            timeout_ms: None,
        },
    );
}

/// Cleanup for the owner-death fixture: the owner child by its recorded
/// `Child` handle, and the surviving workload by the exact pid its leader
/// published (its process group, which custody made it lead).
struct RetainedFixtureGuard {
    owner: Option<std::process::Child>,
    root: PathBuf,
}

impl RetainedFixtureGuard {
    fn kill_workload(&self) {
        if let Ok(raw) = std::fs::read_to_string(self.root.join("retained-workload-pid")) {
            if let Ok(pid) = raw.trim().parse::<i32>() {
                if pid > 1 {
                    // SAFETY: pid is the fixture workload leader's own pid,
                    // recorded by that leader before the assertions ran.
                    unsafe {
                        libc::killpg(pid, libc::SIGKILL);
                    }
                }
            }
        }
    }
}

impl Drop for RetainedFixtureGuard {
    fn drop(&mut self) {
        if let Some(mut owner) = self.owner.take() {
            if owner.try_wait().ok().flatten().is_none() {
                let _ = owner.kill();
                let _ = owner.wait();
            }
        }
        self.kill_workload();
    }
}

/// Whether the recorded pid still names a process that can run. A finished
/// process waiting to be cleared (a zombie) is not running.
fn pid_running(pid: u32) -> bool {
    matches!(
        effigy_kernel::ident::process_state(pid),
        Observed::Verified(
            effigy_kernel::ident::ProcessState::Active
                | effigy_kernel::ident::ProcessState::Stopped,
            _
        )
    )
}

/// Wait, with a limit, until the pid is gone or is a finished process waiting
/// to be cleared. A process that can still run fails the wait.
fn wait_for_pid_cleared(pid: u32, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match effigy_kernel::ident::process_state(pid) {
            Observed::Absent(_)
            | Observed::Verified(effigy_kernel::ident::ProcessState::Zombie, _) => return,
            state => assert!(
                Instant::now() < deadline,
                "timed out waiting for {what} (pid {pid}); last observation: {state:?}"
            ),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Starts the ignored owner-child entry in `root` and returns its guard
/// plus the run id and workload pid it published.
fn spawn_retained_owner(root: &Path) -> (RetainedFixtureGuard, RunId, u32) {
    let mut guard = RetainedFixtureGuard {
        owner: Some(
            std::process::Command::new(std::env::current_exe().expect("locate the test binary"))
                .args([
                    "--ignored",
                    "--exact",
                    "runner::run_control::tests::retained_custody_owner_child",
                    "--nocapture",
                ])
                .env(RETAINED_FIXTURE_ENV, root)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("start the real foreground owner"),
        ),
        root: root.to_path_buf(),
    };
    wait_for("the owner's run id and workload pid", || {
        root.join("retained-run-id").exists() && root.join("retained-workload-pid").exists()
    });
    assert!(
        guard
            .owner
            .as_mut()
            .expect("owner child")
            .try_wait()
            .expect("observe the owner")
            .is_none(),
        "the owner exited before the fixture used it"
    );
    let id: RunId = std::fs::read_to_string(root.join("retained-run-id"))
        .expect("run id")
        .trim()
        .parse()
        .expect("run id parses");
    let workload_pid: u32 = std::fs::read_to_string(root.join("retained-workload-pid"))
        .expect("workload pid")
        .trim()
        .parse()
        .expect("workload pid parses");
    (guard, id, workload_pid)
}

/// A real foreground owner is SIGKILLed while its TERM-ignoring workload
/// survives: the sentinel still holds the gate, no parked snapshot has
/// been published yet, and `run stop` surfaces the qualified retained
/// custody. Killing the recorded workload pid afterwards (the conditional
/// recovery the diagnostic names) lets the sentinel settle and release.
#[test]
fn real_owner_death_with_surviving_child_surfaces_retained_custody() {
    use std::os::unix::process::ExitStatusExt;

    let directory = tempfile::tempdir().expect("checkout");
    let root = directory.path().to_path_buf();
    let (mut guard, id, workload_pid) = spawn_retained_owner(&root);
    let owner_pid = guard.owner.as_ref().expect("owner child").id();
    assert!(pid_running(workload_pid), "the workload leader is running");

    let mut owner = guard.owner.take().expect("owner child");
    owner.kill().expect("SIGKILL the exact owner");
    let status = owner.wait().expect("reap the owner");
    assert_eq!(status.signal(), Some(libc::SIGKILL));

    // The sentinel outlives the owner: gate held, owner gone, and no
    // parked snapshot while it is still settling the workload group
    // (its grace escalation cannot publish a park snapshot before then).
    let deadline = Instant::now() + Duration::from_secs(20);
    let record = loop {
        assert!(
            Instant::now() < deadline,
            "the sentinel did not retain custody after owner death"
        );
        if let Some(record) = found(&root, id) {
            if record.foreground()
                && record.view.state == "interrupted"
                && matches!(record.parked_snapshot_observed(), ParkedSnapshot::Absent)
            {
                break record;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let custody = record.retained_custody().expect("retained custody");
    assert_eq!(custody.owner, "gone");
    assert_eq!(custody.holder_pid, owner_pid);
    assert!(
        pid_running(workload_pid),
        "the TERM-ignoring workload survived the owner"
    );

    let error = stop(
        &root,
        &id.to_string(),
        Duration::from_millis(1),
        PipePolicy::RefuseEscaped,
        false,
    )
    .expect_err("custody has not released; stop cannot settle the run");
    let RunnerError::RunControl {
        detail,
        details_json,
        ..
    } = error
    else {
        panic!("expected run-control unknown, got {error:?}");
    };
    assert!(detail.contains("no signal was sent"), "{detail}");
    assert!(detail.contains("Retained custody"), "{detail}");
    assert!(detail.contains(&custody.gate), "{detail}");
    assert!(
        detail.contains(&format!("recorded holder pid {owner_pid}")),
        "{detail}"
    );
    assert!(detail.contains("owner gone"), "{detail}");
    assert!(detail.contains("no parked snapshot was found"), "{detail}");
    assert!(
        detail.contains("applies only once the sentinel has parked"),
        "{detail}"
    );
    assert!(
        detail.contains("may still be holding custody while it settles"),
        "{detail}"
    );
    assert!(
        detail.contains("stopping them through their own owner may let the sentinel settle"),
        "{detail}"
    );
    assert!(
        !detail.contains("stop the surviving child process group"),
        "{detail}"
    );
    assert!(!detail.contains("sentinel pid"), "{detail}");
    let envelope: serde_json::Value = serde_json::from_str(&details_json).expect("envelope");
    assert_eq!(envelope["retained_custody"]["owner"], "gone", "{envelope}");
    assert_eq!(
        envelope["retained_custody"]["parked_snapshot"], "absent",
        "{envelope}"
    );
    assert_eq!(
        envelope["retained_custody"]["holder_pid"].as_u64(),
        Some(u64::from(owner_pid)),
        "{envelope}"
    );

    // The conditional recovery the diagnostic names: stop the surviving
    // workload through its recorded pid, and the sentinel settles and
    // releases the gate instead of holding it forever.
    guard.kill_workload();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(
            Instant::now() < deadline,
            "the sentinel did not release custody after the workload stopped"
        );
        match found(&root, id) {
            Some(record) if record.foreground() => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => break,
        }
    }
    wait_for_pid_cleared(workload_pid, "the recorded workload pid to clear");
}

/// A record retained across signalling and waiting must not lend its
/// lookup-time owner state to the diagnostic: when the owner is gone by
/// the time the error is built, both unknown paths report the refreshed
/// gone owner, never the stale live one (effigy#1361).
#[test]
fn stale_record_owner_state_is_refreshed_in_the_diagnostic() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "retained-stale");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    let record = found(directory.path(), id).expect("the held run is readable");
    assert_eq!(
        record.retained_custody().expect("retained custody").owner,
        "live"
    );
    // The owner exits after this record was taken; the record itself is
    // the stale observation `stop_foreground` retains across its wait.
    rewrite_holder_as_gone(directory.path(), id);
    assert_eq!(
        record.retained_custody().expect("retained custody").owner,
        "live",
        "the retained record still carries the lookup-time observation"
    );

    for error in [
        parked_or_unknown(
            &record,
            "foreground owner is no longer verified; no signal was sent",
        ),
        signalled_pending_custody(
            &record,
            Duration::from_millis(50),
            "the verified foreground owner was signalled but custody has not released its gate",
        ),
    ] {
        let RunnerError::RunControl {
            detail,
            details_json,
            ..
        } = error
        else {
            panic!("expected run-control unknown, got {error:?}");
        };
        assert!(detail.contains("owner gone"), "{detail}");
        assert!(!detail.contains("owner live"), "{detail}");
        assert!(
            detail.contains("may still be holding custody while it settles"),
            "{detail}"
        );
        let envelope: serde_json::Value = serde_json::from_str(&details_json).expect("envelope");
        assert_eq!(envelope["retained_custody"]["owner"], "gone", "{envelope}");
    }
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// When the diagnostic's refresh cannot answer, the stale owner verdict
/// is dropped to an explicit unverified instead of being presented as
/// current (effigy#1361).
#[test]
fn unrefreshable_record_is_reported_with_owner_unverified() {
    let directory = tempfile::tempdir().expect("checkout");
    let target = target(directory.path(), "retained-unrefreshable");
    let memory = TaskRun::begin_foreground(TaskRunRequest {
        target: &target,
        lock_wait_ms: 0,
        custody: false,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("foreground admitted");
    let id = memory.id();
    let record = found(directory.path(), id).expect("the held run is readable");
    assert_eq!(
        record.retained_custody().expect("retained custody").owner,
        "live"
    );
    // Retire the gates directory so a refresh lookup can no longer find
    // the foreground holder; the retained record is all that remains.
    let state = directory.path().join(".effigy/state");
    std::fs::rename(state.join("gates"), state.join("retired-gates"))
        .expect("replace fixture gates");

    let error = parked_or_unknown(
        &record,
        "foreground owner is no longer verified; no signal was sent",
    );
    let RunnerError::RunControl {
        detail,
        details_json,
        ..
    } = error
    else {
        panic!("expected run-control unknown, got {error:?}");
    };
    assert!(detail.contains("owner unverified"), "{detail}");
    assert!(!detail.contains("owner live"), "{detail}");
    assert!(!detail.contains("owner gone"), "{detail}");
    let envelope: serde_json::Value = serde_json::from_str(&details_json).expect("envelope");
    assert_eq!(
        envelope["retained_custody"]["owner"], "unverified",
        "{envelope}"
    );

    std::fs::rename(state.join("retired-gates"), state.join("gates")).expect("restore gates");
    let warnings = memory.close(effigy_kernel::outcome::WorkloadOutcome::Interrupted);
    assert!(warnings.is_empty(), "{warnings:?}");
}

/// The owner exits because `run stop` signalled it, while the sentinel
/// retains custody settling the surviving workload: the timed-out
/// diagnostic reports the refreshed gone owner and its recovery guidance,
/// not the lookup-time live owner (effigy#1361).
#[test]
fn owner_exiting_during_stop_reports_gone_owner_while_custody_is_held() {
    use std::os::unix::process::ExitStatusExt;

    let directory = tempfile::tempdir().expect("checkout");
    let root = directory.path().to_path_buf();
    let (mut guard, id, workload_pid) = spawn_retained_owner(&root);
    let owner_pid = guard.owner.as_ref().expect("owner child").id();
    assert!(pid_running(workload_pid), "the workload leader is running");

    let stop_root = root.clone();
    let selector = id.to_string();
    let stopping = std::thread::spawn(move || {
        stop(
            &stop_root,
            &selector,
            Duration::from_millis(1500),
            PipePolicy::RefuseEscaped,
            false,
        )
    });
    let error = stopping
        .join()
        .expect("stop thread")
        .expect_err("custody has not released within the stop wait");

    // The verified owner's exit is stop's own TERM, delivered during the wait.
    let mut owner = guard.owner.take().expect("owner child");
    let status = owner.wait().expect("reap the owner");
    assert_eq!(status.signal(), Some(libc::SIGTERM));

    let RunnerError::RunControl {
        detail,
        details_json,
        ..
    } = error
    else {
        panic!("expected run-control unknown, got {error:?}");
    };
    assert!(
        detail.contains("stop signal was delivered to the verified foreground owner"),
        "{detail}"
    );
    assert!(detail.contains("owner gone"), "{detail}");
    assert!(!detail.contains("owner live"), "{detail}");
    assert!(
        detail.contains("may still be holding custody while it settles"),
        "{detail}"
    );
    assert!(
        detail.contains("stopping them through their own owner may let the sentinel settle"),
        "{detail}"
    );
    let envelope: serde_json::Value = serde_json::from_str(&details_json).expect("envelope");
    assert_eq!(envelope["retained_custody"]["owner"], "gone", "{envelope}");
    assert_eq!(
        envelope["retained_custody"]["holder_pid"].as_u64(),
        Some(u64::from(owner_pid)),
        "{envelope}"
    );
    assert_eq!(
        envelope["retained_custody"]["parked_snapshot"], "absent",
        "{envelope}"
    );

    guard.kill_workload();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(
            Instant::now() < deadline,
            "the sentinel did not release custody after the workload stopped"
        );
        match found(&root, id) {
            Some(record) if record.foreground() => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => break,
        }
    }
    wait_for_pid_cleared(workload_pid, "the recorded workload pid to clear");
}

/// A parked run whose recorded process groups are empty but whose watch pipe
/// is still held by an escaped process must be refused by plain `run stop`,
/// and released only with `--abandon-pipe-holders` without signalling the
/// escaped process.
#[test]
fn run_stop_escaped_pipe_holder_requires_abandon_flag_and_never_signals() {
    let directory = tempfile::tempdir().expect("checkout");
    let run = "escapedpipe0000000000001";
    let mut escaped = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn escaped holder");
    write_parked_snapshot_with(
        directory.path(),
        run,
        "validate:escaped",
        Vec::new(),
        std::process::id(),
        effigy_kernel::ident::process_identity(std::process::id())
            .verified()
            .cloned(),
        Some(true),
    );

    let refused = stop(
        directory.path(),
        run,
        Duration::from_millis(200),
        PipePolicy::RefuseEscaped,
        false,
    )
    .expect_err("plain run stop must refuse an escaped pipe holder");
    let detail = refused.to_string();
    assert!(detail.contains("--abandon-pipe-holders"), "{detail}");
    assert!(detail.contains("signals nothing"), "{detail}");
    assert!(
        escaped.try_wait().expect("poll escaped").is_none(),
        "plain run stop must never signal the escaped process"
    );

    // A timed-out `--abandon-pipe-holders` request reports `abandoned_pipe_holders: true`
    // and keeps the `release_command` JSON key pointing at `effigy run stop <run>`.
    let pending = stop(
        directory.path(),
        run,
        Duration::from_millis(50),
        PipePolicy::AbandonEscaped,
        true,
    )
    .expect_err("sentinel has not dropped yet");
    let RunnerError::RunControl { details_json, .. } = pending else {
        panic!("expected pending RunControl error, got {pending:?}");
    };
    let pending_payload: serde_json::Value =
        serde_json::from_str(&details_json).expect("valid pending json");
    assert_eq!(pending_payload["stop"], "pending");
    assert_eq!(pending_payload["abandoned_pipe_holders"], true);
    assert_eq!(
        pending_payload["release_command"],
        format!("effigy run stop {run}")
    );

    // Clear the release request from the timed-out call before testing the
    // completing release so the stand-in sentinel waits for the second call.
    let state = checkout_effects_root(directory.path()).expect("root");
    effigy_kernel::supervise::park::remove_snapshot(state, run).expect("reset snapshot");
    write_parked_snapshot_with(
        directory.path(),
        run,
        "validate:escaped",
        Vec::new(),
        std::process::id(),
        effigy_kernel::ident::process_identity(std::process::id())
            .verified()
            .cloned(),
        Some(true),
    );

    let root = directory.path().to_path_buf();
    let dropping = std::thread::spawn(move || {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            let state = checkout_effects_root(&root).expect("root");
            if effigy_kernel::supervise::park::release_requested(state, run)
                == effigy_kernel::supervise::park::ReleaseRequest::AbandonPipeHolders
            {
                let _ = effigy_kernel::supervise::park::remove_snapshot(state, run);
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("abandon release file never appeared");
    });

    let json = stop(
        directory.path(),
        run,
        Duration::from_secs(5),
        PipePolicy::AbandonEscaped,
        true,
    )
    .expect("abandon-pipe-holders releases parked sentinel");
    dropping.join().expect("stand-in sentinel");
    let payload: serde_json::Value = serde_json::from_str(&json).expect("valid json");
    assert_eq!(payload["stop"], "released-parked");
    assert_eq!(payload["abandoned_pipe_holders"], true);
    assert!(
        escaped
            .try_wait()
            .expect("poll escaped after abandon")
            .is_none(),
        "--abandon-pipe-holders must never signal the escaped process"
    );
    let _ = escaped.kill();
    let _ = escaped.wait();
}

/// A parked run whose sentinel process has already exited (and whose recorded
/// groups are empty) is cleared immediately by plain `run stop`.
#[test]
fn run_stop_clears_dead_parked_sentinel_snapshot_without_waiting() {
    let directory = tempfile::tempdir().expect("checkout");
    let run = "deadsentinel000000000001";
    let mut dead = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn dead sentinel stand-in");
    let dead_pid = dead.id();
    let dead_identity = effigy_kernel::ident::process_identity(dead_pid)
        .verified()
        .cloned()
        .expect("dead sentinel identity");
    let _ = dead.kill();
    let _ = dead.wait();

    write_parked_snapshot_with(
        directory.path(),
        run,
        "validate:dead-sentinel",
        Vec::new(),
        dead_pid,
        Some(dead_identity),
        Some(true),
    );

    let json = stop(
        directory.path(),
        run,
        Duration::from_millis(200),
        PipePolicy::RefuseEscaped,
        true,
    )
    .expect("plain run stop clears dead sentinel");
    let payload: serde_json::Value = serde_json::from_str(&json).expect("valid json");
    assert_eq!(payload["stop"], "cleared-dead-sentinel");
    assert!(
        parked_holder(directory.path(), run).is_none(),
        "stale parked snapshot must be removed"
    );
}

/// A recycled PID (a live process now occupying the old PID with a different
/// start identity) is proven dead for both parked sentinels and closed
/// incomplete residue, and is never signalled.
#[test]
fn run_stop_handles_recycled_pid_in_parked_sentinel_and_residue_without_signalling() {
    let directory = tempfile::tempdir().expect("checkout");
    let mut live_reuser = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .expect("spawn live reuser");
    let reuser_pid = live_reuser.id();
    let actual = effigy_kernel::ident::process_identity(reuser_pid)
        .verified()
        .cloned()
        .expect("reuser identity");
    let mut recycled_identity = actual.clone();
    recycled_identity.start = match actual.start {
        effigy_kernel::ident::ProcessStartIdentity::MacOs {
            seconds,
            microseconds,
        } => effigy_kernel::ident::ProcessStartIdentity::MacOs {
            seconds: seconds.saturating_sub(1),
            microseconds,
        },
        effigy_kernel::ident::ProcessStartIdentity::LinuxTicks(ticks) => {
            effigy_kernel::ident::ProcessStartIdentity::LinuxTicks(ticks.saturating_sub(1))
        }
    };
    assert_ne!(recycled_identity, actual);

    // 1. Parked sentinel whose PID was recycled to `live_reuser`.
    let parked_run = "recycledparked0000000001";
    write_parked_snapshot_with(
        directory.path(),
        parked_run,
        "validate:recycled-parked",
        Vec::new(),
        reuser_pid,
        Some(recycled_identity.clone()),
        Some(true),
    );
    let parked_json = stop(
        directory.path(),
        parked_run,
        Duration::from_millis(200),
        PipePolicy::RefuseEscaped,
        true,
    )
    .expect("recycled sentinel PID is proven dead");
    let parked_payload: serde_json::Value = serde_json::from_str(&parked_json).expect("json");
    assert_eq!(parked_payload["stop"], "cleared-dead-sentinel");
    assert!(
        live_reuser.try_wait().expect("poll reuser").is_none(),
        "recycled PID must never be signalled"
    );

    // 2. Closed + incomplete residue whose recorded sentinel PID was recycled.
    let tgt = target(directory.path(), "recycled-residue");
    let run = TaskRun::begin(TaskRunRequest {
        target: &tgt,
        lock_wait_ms: 0,
        custody: true,
        scratch: false,
        managed_run_token: None,
        args: &[],
        key: None,
        admission: None,
        cwd: None,
    })
    .expect("run admitted");
    let id = run.id();
    let warnings = run.close(effigy_kernel::outcome::WorkloadOutcome::Succeeded);
    assert!(warnings.is_empty(), "{warnings:?}");
    let state_root = checkout_effects_root(directory.path()).expect("effects root");
    {
        let conn =
            rusqlite::Connection::open(state_root.path().join(effigy_kernel::store::DB_NAME))
                .expect("open db");
        conn.execute(
            "UPDATE runs SET phase='closed', cleanup_outcome='incomplete', residue_ack=NULL, \
             owner_identity=NULL, supervisor_identity=NULL, sentinel_identity=?2 WHERE run_id=?1",
            rusqlite::params![
                id.to_string(),
                serde_json::to_string(&recycled_identity).unwrap()
            ],
        )
        .expect("stage recycled residue");
    }
    let residue_json =
        clear_via_stop(directory.path(), &id.to_string(), true).expect("recycled residue clears");
    let residue_payload: serde_json::Value = serde_json::from_str(&residue_json).expect("json");
    assert_eq!(residue_payload["stop"], "cleared-residue");
    assert!(
        live_reuser
            .try_wait()
            .expect("poll reuser after residue")
            .is_none(),
        "recycled PID must never be signalled when clearing residue"
    );
    let _ = live_reuser.kill();
    let _ = live_reuser.wait();
}

/// A parked snapshot written by an older Effigy version (no `sentinel_identity`
/// or `pipe_held` fields) cannot prove its watch pipe is closed while its
/// sentinel PID is still live, so plain `run stop` refuses and
/// `--abandon-pipe-holders` writes the legacy `<run>.release` file the older
/// sentinel polls.
#[test]
fn run_stop_clears_parked_run_from_older_version_only_with_abandon_flag_when_live() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().expect("checkout");
    let run = "olderversion000000000001";
    let state_root = checkout_effects_root(directory.path()).expect("effects root");
    let parked_dir = state_root.path().join("parked");
    std::fs::create_dir_all(&parked_dir).expect("parked dir");
    std::fs::set_permissions(&parked_dir, std::fs::Permissions::from_mode(0o700))
        .expect("private parked dir");
    // Exact pre-change JSON schema with no `sentinel_identity` or `pipe_held`.
    let legacy_json = serde_json::json!({
        "schema": effigy_kernel::supervise::park::PARKED_SCHEMA,
        "run": run,
        "task": "validate:legacy",
        "sentinel_pid": std::process::id(),
        "owner_pid": 1,
        "checkout": directory.path().display().to_string(),
        "pgids": [],
        "state": "parked",
    });
    let snapshot_file = parked_dir.join(format!("{run}.json"));
    std::fs::write(&snapshot_file, serde_json::to_vec(&legacy_json).unwrap())
        .expect("write legacy snapshot");
    std::fs::set_permissions(&snapshot_file, std::fs::Permissions::from_mode(0o600))
        .expect("private legacy snapshot");

    let refused = stop(
        directory.path(),
        run,
        Duration::from_millis(200),
        PipePolicy::RefuseEscaped,
        false,
    )
    .expect_err("plain run stop must not silently abandon an older parked sentinel");
    let detail = refused.to_string();
    assert!(detail.contains("older Effigy version"), "{detail}");
    assert!(detail.contains("--abandon-pipe-holders"), "{detail}");

    // Older sentinel polls only for the existence of `<run>.release`.
    let release_path = parked_dir.join(format!("{run}.release"));
    let snapshot_path = parked_dir.join(format!("{run}.json"));
    let dropping = std::thread::spawn(move || {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if release_path.exists() {
                let _ = std::fs::remove_file(&snapshot_path);
                let _ = std::fs::remove_file(&release_path);
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("legacy release file never appeared");
    });

    let json = stop(
        directory.path(),
        run,
        Duration::from_secs(5),
        PipePolicy::AbandonEscaped,
        true,
    )
    .expect("older parked run clears with --abandon-pipe-holders");
    dropping.join().expect("stand-in older sentinel");
    let payload: serde_json::Value = serde_json::from_str(&json).expect("valid json");
    assert_eq!(payload["stop"], "released-parked");
    assert_eq!(payload["abandoned_pipe_holders"], true);
}
