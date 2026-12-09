//! A bounded set of independent commands under one owner (contract 052 K6).
//!
//! One thread waits for every member, so signals, stop requests and output
//! have a single consumer. Each member is its own child run of the group's run
//! with its own process group and sentinel, and its output is held apart until
//! the owner asks for it.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use effigy_env::secret::SecretString;
use effigy_kernel::custody::Terminal;
use effigy_kernel::id::RunId;
use effigy_kernel::outcome::WorkloadOutcome;

use super::kernel::{self, CustodyWait};
use super::process::{EnvOverride, PlainCommand, PlainExit, Running, Started, Waiting, POLL};
use super::run::TaskRun;
use super::spawn_env::SpawnScope;
use super::tail::CAPTURE_TAIL;
use crate::runner::error::RunnerError;

/// One member's command and the environment its step delivers.
pub(in crate::runner) struct PoolMember {
    /// The member's run label.
    pub(in crate::runner) label: String,
    /// The shell command, or the display form of `argv`.
    pub(in crate::runner) command: String,
    /// `Some` for Effigy's own child process, which also receives this
    /// session's vault access.
    pub(in crate::runner) effigy_argv: Option<Vec<OsString>>,
    pub(in crate::runner) cwd: PathBuf,
    /// The step environment, as a sequential step would deliver it.
    pub(in crate::runner) env: BTreeMap<String, String>,
    pub(in crate::runner) secrets: Vec<(String, SecretString)>,
    /// Overrides applied after the step environment.
    pub(in crate::runner) overrides: Vec<(String, EnvOverride)>,
    pub(in crate::runner) timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runner) enum OnFailure {
    /// Every member runs, whatever the others did.
    RunAll,
    /// The first failure stops the running members and starts no more.
    StopOthers,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runner) enum MemberState {
    Passed,
    Failed,
    /// Stopped before reporting a result of its own.
    Cancelled,
    NotStarted,
}

impl MemberState {
    pub(in crate::runner) fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::NotStarted => "not_started",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runner) enum Stream {
    Stdout,
    Stderr,
}

/// One member's output in arrival order, bounded to the newest bytes.
#[derive(Debug, Default)]
pub(in crate::runner) struct MemberOutput {
    chunks: VecDeque<(Stream, Vec<u8>)>,
    held: usize,
    /// Bytes dropped from the start to stay inside the bound.
    pub(in crate::runner) omitted: usize,
}

impl MemberOutput {
    pub(in crate::runner) fn push(&mut self, stream: Stream, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.held += bytes.len();
        match self.chunks.back_mut() {
            Some((last, held)) if *last == stream => held.extend_from_slice(&bytes),
            _ => self.chunks.push_back((stream, bytes)),
        }
        while self.held > CAPTURE_TAIL {
            let excess = self.held - CAPTURE_TAIL;
            let Some((_, oldest)) = self.chunks.front_mut() else {
                break;
            };
            let dropped = excess.min(oldest.len());
            oldest.drain(..dropped);
            if oldest.is_empty() {
                self.chunks.pop_front();
            }
            self.held -= dropped;
            self.omitted += dropped;
        }
    }

    /// Both streams, in the order their bytes arrived.
    pub(in crate::runner) fn merged(&self) -> Vec<u8> {
        self.chunks
            .iter()
            .flat_map(|(_, bytes)| bytes.iter().copied())
            .collect()
    }

    pub(in crate::runner) fn stream(&self, wanted: Stream) -> Vec<u8> {
        self.chunks
            .iter()
            .filter(|(stream, _)| *stream == wanted)
            .flat_map(|(_, bytes)| bytes.iter().copied())
            .collect()
    }
}

#[derive(Debug)]
pub(in crate::runner) struct MemberResult {
    pub(in crate::runner) state: MemberState,
    pub(in crate::runner) run: Option<RunId>,
    /// The member's exit code; `None` when it never started.
    pub(in crate::runner) code: Option<i32>,
    pub(in crate::runner) workload: WorkloadOutcome,
    pub(in crate::runner) output: MemberOutput,
    pub(in crate::runner) elapsed: Duration,
    pub(in crate::runner) warnings: Vec<String>,
}

impl MemberResult {
    fn not_started() -> Self {
        Self {
            state: MemberState::NotStarted,
            run: None,
            code: None,
            workload: WorkloadOutcome::NotStarted,
            output: MemberOutput::default(),
            elapsed: Duration::ZERO,
            warnings: Vec::new(),
        }
    }
}

#[derive(Debug)]
pub(in crate::runner) struct PoolResult {
    /// One result per member, in declaration order.
    pub(in crate::runner) members: Vec<MemberResult>,
    /// The member that failed first in time.
    pub(in crate::runner) first_failure: Option<usize>,
}

struct Active {
    index: usize,
    run: TaskRun,
    process: Box<Running>,
    output: MemberOutput,
    started: Instant,
}

/// Runs `members` with at most `workers` in flight, starting them in
/// declaration order. `finished` hears about each started member as it ends.
///
/// An error means the owner could not continue; dropping the active members
/// settles their runs, which stops their process groups.
pub(in crate::runner) fn run_pool(
    group: &TaskRun,
    workers: NonZeroUsize,
    on_failure: OnFailure,
    members: Vec<PoolMember>,
    mut finished: impl FnMut(usize, &MemberResult),
) -> Result<PoolResult, RunnerError> {
    let _waiting = CustodyWait::enter();
    let mut results = members
        .iter()
        .map(|_| None)
        .collect::<Vec<Option<MemberResult>>>();
    let mut queue = members.into_iter().enumerate();
    let mut active = Vec::<Active>::new();
    let mut first_failure = None;
    // A signal, a stop request or the group's deadline ends admission of new
    // members; a failure does too under `StopOthers`.
    let mut halted = false;
    loop {
        while !halted && active.len() < workers.get() {
            let Some((index, member)) = queue.next() else {
                break;
            };
            if super::pending_stop(&member.label).is_some() {
                halted = true;
                break;
            }
            match start(group, index, member)? {
                Launch::Running(member) => active.push(*member),
                Launch::Ended(result) => {
                    if result.state == MemberState::Failed {
                        first_failure.get_or_insert(index);
                        halted |= on_failure == OnFailure::StopOthers;
                    }
                    finished(index, &result);
                    results[index] = Some(result);
                }
            }
        }
        if active.is_empty() {
            if halted || queue.len() == 0 {
                break;
            }
            continue;
        }

        let routed = kernel::poll_router();
        let parent_stop = super::run::stop_requested();
        let mut moved = false;
        let mut slot = 0;
        while slot < active.len() {
            let member = &mut active[slot];
            // A signal consumed while another member started still reaches
            // this one.
            if let Some(signal) = kernel::interrupted_by() {
                if routed.is_empty() {
                    member.process.interrupt(signal);
                }
            }
            let waiting = member.process.poll(&mut member.run, &routed, parent_stop)?;
            let output = &mut member.output;
            moved |= member.process.drain(&mut |out, err| {
                output.push(Stream::Stdout, out);
                output.push(Stream::Stderr, err);
            });
            let Waiting::Done(exit) = waiting else {
                slot += 1;
                continue;
            };
            moved = true;
            let member = active.remove(slot);
            let index = member.index;
            let result = conclude(member, exit)?;
            if result.state == MemberState::Failed {
                first_failure.get_or_insert(index);
                halted |= on_failure == OnFailure::StopOthers;
            }
            finished(index, &result);
            results[index] = Some(result);
        }
        if first_failure.is_some() && on_failure == OnFailure::StopOthers {
            for member in &mut active {
                member.process.abandon();
            }
        }
        if !moved {
            std::thread::sleep(POLL);
        }
    }
    Ok(PoolResult {
        members: results
            .into_iter()
            .map(|result| result.unwrap_or_else(MemberResult::not_started))
            .collect(),
        first_failure,
    })
}

enum Launch {
    Running(Box<Active>),
    /// The member ended without a process to wait for.
    Ended(MemberResult),
}

fn start(group: &TaskRun, index: usize, member: PoolMember) -> Result<Launch, RunnerError> {
    let mut run = group.step(index, &member.label)?;
    let id = run.id();
    let secrets = member
        .secrets
        .iter()
        .map(|(key, value)| (key.as_str(), value))
        .collect::<Vec<_>>();
    let started = Instant::now();
    let process = {
        let _scope = SpawnScope::enter(&member.env, Some(&secrets), &[], true, member.timeout_ms);
        let effigy_child = member.effigy_argv.is_some();
        Running::start(
            &mut run,
            PlainCommand {
                remote_command: None,
                remote_env: &[],
                command: &member.command,
                cwd: &member.cwd,
                env: member.overrides,
                capture: true,
                // The scope already carries the absolute local/parent minimum.
                timeout_ms: None,
            },
            member.effigy_argv,
            effigy_child,
            // Concurrent members cannot share the operator's stdin.
            Terminal::None,
        )
    };
    Ok(match process {
        Ok(Started::Running(process)) => Launch::Running(Box::new(Active {
            index,
            run,
            process,
            output: MemberOutput::default(),
            started,
        })),
        Ok(Started::Stopped(exit)) => {
            let warnings = run.close(exit.workload.clone());
            Launch::Ended(MemberResult {
                state: MemberState::Cancelled,
                run: Some(id),
                code: Some(exit.code),
                workload: exit.workload,
                output: MemberOutput::default(),
                elapsed: started.elapsed(),
                warnings,
            })
        }
        Err(error @ RunnerError::AdmissionRefused { .. }) => return Err(error),
        // A member that cannot start is a failed member, not a failed group:
        // its siblings still report.
        Err(error) => {
            let mut output = MemberOutput::default();
            let human = error.human_error();
            let mut lines = vec![human.what_failed().to_owned()];
            lines.extend(human.evidence_lines().iter().cloned());
            output.push(
                Stream::Stderr,
                format!("{}\n", lines.join("\n")).into_bytes(),
            );
            let code = error.process_exit_code();
            let workload = super::workload_for_exit(code);
            let warnings = run.close(workload.clone());
            Launch::Ended(MemberResult {
                state: MemberState::Failed,
                run: Some(id),
                code: Some(code),
                workload,
                output,
                elapsed: started.elapsed(),
                warnings,
            })
        }
    })
}

/// Records a finished member and settles its run, which proves its process
/// group closed before the owner moves on.
fn conclude(
    member: Active,
    exit: Option<effigy_kernel::custody::Exit>,
) -> Result<MemberResult, RunnerError> {
    let Active {
        mut run,
        process,
        mut output,
        started,
        ..
    } = member;
    let id = run.id();
    let PlainExit {
        workload,
        code,
        stopped,
        ..
    } = process.finish(&mut run, exit, &mut |out, err| {
        output.push(Stream::Stdout, out);
        output.push(Stream::Stderr, err);
    })?;
    let state = if workload == WorkloadOutcome::Succeeded {
        MemberState::Passed
    } else if matches!(workload, WorkloadOutcome::TimedOut { .. }) {
        MemberState::Failed
    } else if stopped {
        MemberState::Cancelled
    } else {
        MemberState::Failed
    };
    let elapsed = started.elapsed();
    let warnings = run.close(workload.clone());
    Ok(MemberResult {
        state,
        run: Some(id),
        code: Some(code),
        workload,
        output,
        elapsed,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_output_keeps_arrival_order_and_each_stream_apart() {
        let mut output = MemberOutput::default();
        output.push(Stream::Stdout, b"one ".to_vec());
        output.push(Stream::Stderr, b"two ".to_vec());
        output.push(Stream::Stdout, b"three".to_vec());
        assert_eq!(output.merged(), b"one two three");
        assert_eq!(output.stream(Stream::Stdout), b"one three");
        assert_eq!(output.stream(Stream::Stderr), b"two ");
        assert_eq!(output.omitted, 0);
    }

    #[test]
    fn member_output_drops_the_oldest_bytes_past_its_bound_and_counts_them() {
        let mut output = MemberOutput::default();
        output.push(Stream::Stderr, b"first".to_vec());
        output.push(Stream::Stdout, vec![b'x'; CAPTURE_TAIL]);
        assert_eq!(output.omitted, 5);
        assert_eq!(output.stream(Stream::Stderr), b"");
        assert_eq!(output.merged().len(), CAPTURE_TAIL);
    }
}
