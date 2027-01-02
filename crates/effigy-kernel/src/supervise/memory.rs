//! Pipe-only foreground sentinel. Receipts and inherited gates live in memory.
use super::frame;
use super::*;
use crate::closure::ClosurePin;
use crate::gate::GateGuard;
use crate::ident::{self, ProcessIdentity};
use crate::run::{Effect, EffectState};
use std::os::fd::{FromRawFd, OwnedFd};

use std::process::{ChildStderr, ChildStdout};
use std::sync::{Arc, Condvar, Mutex};

const GATE_MAX: usize = 64;
const STDERR_TAIL_MAX: usize = 4 * 1024;

#[derive(Debug)]
pub(crate) struct MemoryGuard {
    child: Child,
    descriptors: Option<std::os::unix::net::UnixDatagram>,
    has_interpolation: bool,
    unconfirmed_files: std::collections::BTreeSet<String>,
    confirmed_files: std::collections::BTreeSet<String>,
    pending_files: std::collections::BTreeMap<String, u64>,
    pending_finish: Option<u64>,
    pending_terminal_commit: Option<u64>,
    finish_sent: bool,
    terminal_expected: bool,
    protocol: bool,
    input: Option<ChildStdin>,
    output: Option<ChildStdout>,
    stderr: StderrCapture,
    pub(crate) identity: Option<ProcessIdentity>,
    cx: EffectContext,
    close_deadline: Option<Instant>,
    closure: Option<ClosurePin>,
    /// Monotonic per-guard request number: a stale acknowledgement carries the
    /// previous number and never answers the frame just written. A number is
    /// reserved before its frame is written and is never reused, even when the
    /// write or its acknowledgement fails.
    requests: Requests,
    /// How long one frame waits for its own acknowledgement, within the
    /// caller's remaining context budget.
    ack_budget: Duration,
    /// The owner is leaving this guard to settle residue after its own EOF
    /// instead of closing it. Drop then releases the pins and returns
    /// immediately: no wait may consume the remaining run deadline before the
    /// result and terminal evidence are written (effigy#992).
    abandoned: bool,
}

/// Owns a helper whose startup did not complete. Deliberately exposes no
/// process-registration operation; only bounded cleanup is available.
#[derive(Debug)]
pub(crate) struct PartialMemoryGuard(MemoryGuard);

impl PartialMemoryGuard {
    pub(crate) fn close(&mut self, cx: &CleanupContext) -> Result<(), RunError> {
        self.0.close(cx)
    }

    #[cfg(all(test, feature = "fault-injection"))]
    pub(crate) fn identity(&self) -> Option<ProcessIdentity> {
        self.0.identity.clone()
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    pub(super) protocol: u32,
    pub(super) memory: bool,
    pub(super) owner: ProcessIdentity,
    pub(super) gates: usize,
    pub(super) gate_fds: Vec<RawFd>,
    pub(super) run: RunId,
    pub(super) fence: Fence,
    pub(super) watch: RawFd,
    #[serde(default)]
    pub(super) descriptors: Option<RawFd>,
    /// The checkout this guard settles into when its owner is verifiably gone:
    /// the journal it records the run's honest outcome in (effigy#986).
    pub(super) home: PathBuf,
    /// Whether this guard serves a foreground run. Only a foreground guard
    /// settles a run whose owner died: a durable run's outcome belongs to its
    /// journal and its own sentinel, so its checkout-lease backup keeps holding
    /// the lease until closure, exactly as before.
    #[serde(default)]
    pub(super) foreground: bool,
    /// The owner's original absolute ceiling on the system-wide monotonic
    /// clock, in nanoseconds. Every guard settlement path caps its cleanup at
    /// `min(60s, remaining)` and compares this value directly; the guard never
    /// restarts the remaining duration after its own startup (effigy#992).
    /// The helper's environment is cleared, so this has to travel in the frame.
    #[serde(default)]
    pub(super) deadline_nanos: Option<u64>,
}
#[derive(Serialize, Deserialize)]
enum Message {
    /// A receipt frame names the request it answers, so its acknowledgement
    /// cannot be confused with a late acknowledgement of an earlier frame.
    Register {
        effect: Effect,
        request: u64,
    },
    Interpolation {
        binding: crate::interpolation::Binding,
        request: u64,
    },
    /// Hold-only SCM_RIGHTS custody. This is never process or cleanup authority.
    Prelaunch {
        sequence: i64,
        original: String,
        location: crate::interpolation::Location,
        request: u64,
    },
    ReleasePrelaunch {
        sequence: i64,
        request: u64,
    },
    /// Explicitly close a guard session after the owner has settled its work.
    Finish {
        request: u64,
    },
    /// The owner committed its foreground terminal row after `Finish`.
    TerminalRecordCommitted {
        request: u64,
    },
    /// The owner confirms settled custody can close without a terminal row.
    Close {
        request: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemoryPurpose {
    Foreground,
    CheckoutLease,
}
/// Everything one memory-guard start needs, so a start is one call with one
/// owner for each input. `root` is the state root the guard reopens when it
/// must settle a run whose owner died; only its checkout is used.
pub(crate) struct MemoryStart<'a> {
    pub executable: &'a Executable,
    pub ancestors: &'a [OwnedFd],
    pub cx: &'a EffectContext,
    pub root: &'a StateRoot,
    pub run: RunId,
    pub fence: Fence,
    pub purpose: MemoryPurpose,
    /// The owner's original absolute ceiling, in system-monotonic nanoseconds.
    pub deadline_nanos: Option<u64>,
}
impl Config {
    /// The remaining time to the owner's original ceiling, on the
    /// system-wide monotonic clock. No startup delay is added back.
    pub(super) fn deadline_left(&self) -> Option<Duration> {
        self.deadline_nanos.map(|at| {
            Duration::from_nanos(
                at.saturating_sub(effigy_core::run_deadline::system_monotonic_nanos()),
            )
        })
    }
    pub(super) fn deadline_passed(&self) -> bool {
        self.deadline_left().is_some_and(|left| left.is_zero())
    }
    /// The guard's own settlement budget: the declared allowance, never past
    /// the owner's remaining ceiling, and never a fresh 60 s beyond it.
    pub(super) fn settlement_budget(&self) -> Duration {
        let allowance = Duration::from_secs(60);
        self.deadline_left()
            .map_or(allowance, |left| left.min(allowance))
    }
}
impl MemoryGuard {
    pub(crate) fn start(gate: &mut GateGuard, start: MemoryStart<'_>) -> Result<Self, RunError> {
        Self::start_recoverable(gate, start).map_err(|(error, _guard)| error)
    }

    /// Preserve an already-started helper on startup failure. A returned
    /// partial guard is not qualified to register any process.
    pub(crate) fn start_recoverable(
        gate: &mut GateGuard,
        start: MemoryStart<'_>,
    ) -> Result<Self, (RunError, Option<Box<PartialMemoryGuard>>)> {
        let MemoryStart {
            executable,
            ancestors,
            cx,
            root,
            run,
            fence,
            purpose,
            deadline_nanos,
        } = start;
        let (mut child, closure, config, descriptors) = (|| -> Result<_, RunError> {
            // Memory custody never pins or copies an image into runtime state, and
            // never refuses over one: a rebuilt or missing binary beside a
            // foreground run is not a reason to stop it (K1).
            cx.operation()
                .check(if purpose == MemoryPurpose::Foreground {
                    "foreground guard startup"
                } else {
                    "checkout lease backup startup"
                })?;
            let owner = ident::process_identity(std::process::id())
                .verified()
                .cloned()
                .ok_or_else(|| RunError::unavailable("foreground owner identity unavailable"))?;
            let mut copies = gate.share_custody()?;
            for ancestor in ancestors {
                copies.push(crate::gate::duplicate_custody(ancestor)?);
            }
            if copies.len() > GATE_MAX {
                return Err(RunError::broken("too many foreground gates"));
            }
            let (watch, closure) = ClosurePin::new()?;
            let (descriptors, receiver) = std::os::unix::net::UnixDatagram::pair()?;
            let receiver = crate::gate::duplicate_custody(&receiver)?;
            descriptors.set_write_timeout(Some(ACK_BUDGET))?;
            let config = Config {
                protocol: HELPER_PROTOCOL,
                memory: true,
                owner,
                gates: copies.len(),
                gate_fds: copies.iter().map(AsRawFd::as_raw_fd).collect(),
                run,
                fence,
                watch: watch.as_raw_fd(),
                descriptors: Some(receiver.as_raw_fd()),
                // The checkout this guard must reopen to record a run whose
                // owner dies while the guard still holds its gates.
                home: root.owning_directory().path().to_path_buf(),
                foreground: purpose == MemoryPurpose::Foreground,
                deadline_nanos,
            };
            let mut command = helper(executable, SENTINEL)?;
            command.stdout(Stdio::piped()).stderr(Stdio::piped());
            let raw: Vec<_> = copies.iter().map(AsRawFd::as_raw_fd).collect();
            // SAFETY: only async-signal-safe fcntl runs after fork. Each fd is
            // already allocated and held by `copies` through spawn, so it cannot
            // collide with a later stdio/error pipe. Only this helper child
            // clears CLOEXEC; the owner's copies stay private to the owner.
            unsafe {
                command.pre_exec(move || {
                    for source in &raw {
                        if libc::fcntl(*source, libc::F_SETFD, 0) < 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    // This live descriptor is already allocated >=128 in the
                    // parent. Clearing CLOEXEC cannot overwrite std's error pipe.
                    if libc::fcntl(watch.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::fcntl(receiver.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let child = command.spawn()?;
            Ok((child, closure, config, descriptors))
        })()
        .map_err(|error| (error, None))?;
        #[cfg(all(test, feature = "fault-injection"))]
        crate::fault::note_backup(child.id());
        let stderr = child.stderr.take();
        let stderr = match stderr_capture(stderr) {
            Ok(capture) => capture,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err((error.into(), None));
            }
        };
        let input = child.stdin.take();
        let output = child.stdout.take();
        let identity = ident::process_identity(child.id()).verified().cloned();
        // Install EOF ownership immediately. Recoverable startup returns this
        // exact child and its pipes on any subsequent error.
        let mut guard = Self {
            child,
            descriptors: Some(descriptors),
            has_interpolation: false,
            unconfirmed_files: Default::default(),
            confirmed_files: Default::default(),
            pending_files: Default::default(),
            pending_finish: None,
            pending_terminal_commit: None,
            finish_sent: false,
            terminal_expected: false,
            protocol: false,
            input,
            output,
            stderr,
            identity: identity.clone(),
            cx: cx.clone(),
            close_deadline: None,
            closure: Some(closure),
            requests: Requests::default(),
            ack_budget: ACK_BUDGET,
            abandoned: false,
        };
        let started = (|| -> Result<(), RunError> {
            if purpose == MemoryPurpose::CheckoutLease {
                crate::fault_point!(WorkspaceBackupAfterSpawn)?;
            }
            let input = guard
                .input
                .as_ref()
                .ok_or_else(|| io::Error::other("foreground guard input missing"))?;
            let output = guard
                .output
                .as_ref()
                .ok_or_else(|| io::Error::other("foreground guard output missing"))?;
            nonblocking(input.as_raw_fd())?;
            nonblocking(output.as_raw_fd())?;
            let startup_frame = {
                let input = guard.input.as_mut().expect("input checked");
                memory_frame(
                    input,
                    &config,
                    guard.cx.child(Duration::from_secs(30)).operation(),
                )
            };
            startup_frame
                .map_err(|error| guard.with_stderr(guard_frame_error(error, "startup frame")))?;
            if purpose == MemoryPurpose::CheckoutLease {
                crate::fault_point!(WorkspaceBackupAfterConfig)?;
            }
            guard.ready()?;
            guard.protocol = true;
            if purpose == MemoryPurpose::CheckoutLease {
                crate::fault_point!(WorkspaceBackupAfterAck)?;
            }
            if identity.is_none() {
                return Err(RunError::unavailable(
                    "foreground guard identity unavailable",
                ));
            }
            Ok(())
        })();
        match started {
            Ok(()) => Ok(guard),
            Err(error) => Err((error, Some(Box::new(PartialMemoryGuard(guard))))),
        }
    }

    /// A guard around a helper this test spawned itself, for driving the
    /// owner-side frame and acknowledgement path without a real custodian. It
    /// grants no custody: the recorded identity is only that process's own.
    #[cfg(test)]
    pub(super) fn testing(mut child: Child, cx: EffectContext, ack_budget: Duration) -> Self {
        let input = child.stdin.take().expect("piped guard stdin");
        let output = child.stdout.take().expect("piped guard stdout");
        let stderr = stderr_capture(child.stderr.take()).expect("stderr drainer");
        // The owner always writes and reads these pipes nonblocking, so its
        // deadline check is reached between polls. Keep the fixture identical.
        nonblocking(input.as_raw_fd()).expect("nonblocking guard stdin");
        nonblocking(output.as_raw_fd()).expect("nonblocking guard stdout");
        let identity = ident::process_identity(child.id()).verified().cloned();
        Self {
            child,
            descriptors: None,
            has_interpolation: false,
            unconfirmed_files: Default::default(),
            confirmed_files: Default::default(),
            pending_files: Default::default(),
            pending_finish: None,
            pending_terminal_commit: None,
            finish_sent: false,
            terminal_expected: false,
            protocol: false,
            input: Some(input),
            output: Some(output),
            stderr,
            identity,
            cx,
            close_deadline: None,
            closure: None,
            requests: Requests::default(),
            ack_budget,
            abandoned: false,
        }
    }

    #[cfg(test)]
    pub(super) fn testing_ready(&mut self) -> Result<(), RunError> {
        self.ready()
    }

    #[cfg(all(test, feature = "fault-injection"))]
    pub(super) fn testing_child(&mut self) -> &mut Child {
        &mut self.child
    }
    pub(crate) fn closure_pin(&self) -> Result<ClosurePin, RunError> {
        self.closure
            .as_ref()
            .cloned()
            .ok_or_else(|| RunError::unavailable("foreground custody pipe is closed"))
    }
    pub(crate) fn register(&mut self, effect: &Effect) -> Result<(), RunError> {
        // The retained backup is the one this process started: re-prove its
        // exact incarnation before a frame is written to it. A guard that has
        // exited or been replaced gets no receipt, and stays retained.
        self.verify_retained()?;
        // Reserve the number BEFORE the write. A frame that may have reached
        // the guard burns its number even when the acknowledgement is lost or
        // late, so the next frame can never reuse it and a late answer can
        // never satisfy a later receipt.
        let request = self.requests.reserve()?;
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| io::Error::other("foreground guard closed"))?;
        memory_frame(
            input,
            &Message::Register {
                effect: effect.clone(),
                request,
            },
            self.cx.child(Duration::from_secs(30)).operation(),
        )?;
        self.ack(request)
    }
    pub(crate) fn owns_interpolation(
        &self,
        file: &crate::interpolation::RetainedInterpolation,
    ) -> bool {
        file.binding().is_ok_and(|binding| {
            self.confirmed_files.contains(binding.invocation())
                && !self.unconfirmed_files.contains(binding.invocation())
        })
    }
    pub(crate) fn has_unconfirmed_files(&self) -> bool {
        !self.unconfirmed_files.is_empty()
    }
    pub(crate) fn has_interpolation(&self) -> bool {
        self.has_interpolation
    }
    pub(crate) fn retain_prelaunch(
        &mut self,
        sequence: i64,
        file: &crate::interpolation::RetainedInterpolation,
    ) -> Result<(), RunError> {
        self.verify_retained()?;
        let request = self.requests.reserve()?;
        self.has_interpolation = true;
        let socket = self
            .descriptors
            .as_ref()
            .ok_or_else(|| RunError::refused("helper has no descriptor custody channel"))?;
        crate::interpolation::channel::send(socket, request, &file.prelaunch_descriptors()?)?;
        let (original, location) = file.prelaunch_name();
        memory_frame(
            self.input
                .as_mut()
                .ok_or_else(|| RunError::unavailable("custody input closed"))?,
            &Message::Prelaunch {
                sequence,
                original: original.into(),
                location: location.clone(),
                request,
            },
            self.cx.child(ACK_BUDGET).operation(),
        )?;
        self.ack(request)
    }
    pub(crate) fn release_prelaunch(&mut self, sequence: i64) -> Result<(), RunError> {
        self.verify_retained()?;
        let request = self.requests.reserve()?;
        memory_frame(
            self.input
                .as_mut()
                .ok_or_else(|| RunError::unavailable("custody input closed"))?,
            &Message::ReleasePrelaunch { sequence, request },
            self.cx.child(ACK_BUDGET).operation(),
        )?;
        self.ack(request)
    }
    pub(crate) fn retain_interpolation(
        &mut self,
        file: &crate::interpolation::RetainedInterpolation,
    ) -> Result<(), RunError> {
        self.verify_retained()?;
        let invocation = file.binding()?.invocation().to_owned();
        self.unconfirmed_files.insert(invocation.clone());
        let request = match self.pending_files.get(&invocation) {
            Some(request) => *request,
            None => {
                let request = self.requests.reserve()?;
                self.pending_files.insert(invocation.clone(), request);
                request
            }
        };
        let socket = self
            .descriptors
            .as_ref()
            .ok_or_else(|| RunError::refused("helper has no descriptor custody channel"))?;
        self.has_interpolation = true;
        crate::interpolation::channel::send(socket, request, &file.descriptors()?)?;
        memory_frame(
            self.input
                .as_mut()
                .ok_or_else(|| RunError::unavailable("custody input closed"))?,
            &Message::Interpolation {
                binding: file.binding()?.clone(),
                request,
            },
            self.cx.child(ACK_BUDGET).operation(),
        )?;
        self.ack(request)?;
        self.pending_files.remove(&invocation);
        self.unconfirmed_files.remove(&invocation);
        self.confirmed_files.insert(invocation);
        crate::fault_point!(InterpolationRegistered)?;
        Ok(())
    }
    /// Read-only proof that the retained guard is still the exact process this
    /// owner started and that its pipe is still ours.
    pub(crate) fn verify_retained(&mut self) -> Result<(), RunError> {
        if self.child.try_wait()?.is_some() {
            return Err(self.with_stderr(RunError::unavailable(
                "foreground guard exited before workload go",
            )));
        }
        let identity = self
            .identity
            .as_ref()
            .ok_or_else(|| RunError::unavailable("foreground guard identity unavailable"))?;
        if ident::process_identity(identity.pid).verified() != Some(identity)
            || !matches!(
                ident::process_state(identity.pid),
                Observed::Verified(
                    ident::ProcessState::Active | ident::ProcessState::Stopped,
                    _
                )
            )
            || self.input.is_none()
        {
            return Err(RunError::unavailable(
                "foreground guard identity unavailable",
            ));
        }
        Ok(())
    }
    /// The one-byte startup readiness answer: the guard has adopted its config
    /// and gates. It is not a receipt registration.
    fn ready(&mut self) -> Result<(), RunError> {
        let mut byte = [0];
        let cx = self.cx.child(self.ack_budget);
        let read_result = {
            let output = self
                .output
                .as_mut()
                .ok_or_else(|| io::Error::other("foreground guard output missing"))?;
            frame::read_exact(output, &mut byte, cx.operation())
        };
        if read_result.is_err() {
            return Err(self.with_stderr(RunError::unavailable(
                "foreground guard closed acknowledgement pipe",
            )));
        }
        if byte != [1] {
            return Err(
                self.with_stderr(RunError::broken("invalid foreground guard acknowledgement"))
            );
        }
        Ok(())
    }
    fn ack(&mut self, request: u64) -> Result<(), RunError> {
        // A mismatch is a refusal, never a retry: the guard may already hold
        // the frame this answer did not name, so the owner keeps it as
        // unsettled custody rather than replaying a receipt.
        let cx = self.cx.child(self.ack_budget);
        let output = self
            .output
            .as_mut()
            .ok_or_else(|| io::Error::other("foreground guard output missing"))?;
        read_acknowledgement(output, request, cx.operation())
    }
    /// Leave this guard to the owner-death settlement it already owns. The
    /// pins are released, so the guard sees EOF, keeps its gates and settles
    /// residue; the owner does not wait (effigy#992).
    pub(crate) fn abandon(&mut self) {
        self.abandoned = true;
    }
    fn with_stderr(&mut self, error: RunError) -> RunError {
        self.stderr.wait_for_eof(Duration::from_millis(50));
        let tail = self.stderr.tail.lock().unwrap_or_else(|e| e.into_inner());
        let text = String::from_utf8_lossy(&tail)
            .chars()
            .filter(|ch| !ch.is_control() || *ch == '\n' || *ch == '\t')
            .collect::<String>();
        let text = text.trim();
        if text.is_empty() {
            error
        } else {
            match error {
                RunError::Unavailable(detail) => {
                    RunError::unavailable(format!("{detail}; foreground guard stderr: {text}"))
                }
                RunError::Broken(detail) => {
                    RunError::broken(format!("{detail}; foreground guard stderr: {text}"))
                }
                RunError::Refused(detail) => {
                    RunError::refused(format!("{detail}; foreground guard stderr: {text}"))
                }
                RunError::Reported { category, message } => RunError::reported(
                    category,
                    format!("{message}; foreground guard stderr: {text}"),
                ),
                // These structured variants are not produced by guard pipe
                // reads or closure observations.
                other => other,
            }
        }
    }
    /// Mark a successfully constructed foreground run as requiring a durable
    /// terminal-record acknowledgement before the sentinel releases its gates.
    pub(crate) fn expect_terminal_record(&mut self) {
        self.terminal_expected = true;
    }

    /// Send the owner-settled marker and wait for retained cleanup. The helper
    /// keeps its gates after this acknowledgement until the terminal row is
    /// committed or a non-run guard explicitly closes.
    pub(crate) fn finish(&mut self, cx: &CleanupContext) -> Result<(), RunError> {
        if !self.protocol || self.finish_sent {
            return Ok(());
        }
        if self.has_unconfirmed_files() {
            return Err(RunError::unavailable(
                "interpolation handoff remains unconfirmed",
            ));
        }
        if self.has_interpolation {
            self.verify_retained()?;
        }
        let request = match self.pending_finish {
            Some(request) => request,
            None => {
                let request = self.requests.reserve()?;
                self.pending_finish = Some(request);
                request
            }
        };
        let finish = {
            let input = self
                .input
                .as_mut()
                .ok_or_else(|| RunError::unavailable("custody input closed"))?;
            memory_frame(input, &Message::Finish { request }, cx.operation())
        };
        finish.map_err(|error| self.with_stderr(guard_frame_error(error, "finish frame")))?;
        let acknowledgement = {
            let output = self
                .output
                .as_mut()
                .ok_or_else(|| RunError::unavailable("custody output closed"))?;
            read_acknowledgement(output, request, cx.operation())
        };
        acknowledgement.map_err(|error| self.with_stderr(error))?;
        let mut answer = [0];
        let answer_result = {
            let output = self.output.as_mut().expect("output checked");
            frame::read_exact(output, &mut answer, cx.operation())
        };
        answer_result.map_err(|_| {
            self.with_stderr(RunError::unavailable(
                "foreground sentinel cleanup answer unavailable",
            ))
        })?;
        crate::fault_point!(InterpolationFinishReply)?;
        self.pending_finish = None;
        if answer != [1] {
            return Err(RunError::unavailable(
                "foreground sentinel cleanup remains Unknown",
            ));
        }
        self.finish_sent = true;
        Ok(())
    }

    /// Tell the sentinel that an active foreground terminal record has been
    /// written, then close the owner's pins and wait for gate release.
    pub(crate) fn commit_terminal_record(&mut self, cx: &CleanupContext) -> Result<(), RunError> {
        if !self.terminal_expected {
            return Err(RunError::broken(
                "foreground terminal commit was not expected",
            ));
        }
        self.finish(cx)?;
        if self.protocol {
            let request = match self.pending_terminal_commit {
                Some(request) => request,
                None => {
                    let request = self.requests.reserve()?;
                    self.pending_terminal_commit = Some(request);
                    request
                }
            };
            let commit = {
                let input = self
                    .input
                    .as_mut()
                    .ok_or_else(|| RunError::unavailable("custody input closed"))?;
                memory_frame(
                    input,
                    &Message::TerminalRecordCommitted { request },
                    cx.operation(),
                )
            };
            commit.map_err(|error| {
                self.with_stderr(guard_frame_error(error, "terminal commit frame"))
            })?;
            let acknowledgement = {
                let output = self
                    .output
                    .as_mut()
                    .ok_or_else(|| RunError::unavailable("custody output closed"))?;
                read_acknowledgement(output, request, cx.operation())
            };
            acknowledgement.map_err(|error| self.with_stderr(error))?;
            self.pending_terminal_commit = None;
        }
        self.close_and_wait(cx)
    }

    /// Close a guard that has no active foreground terminal-record obligation.
    pub(crate) fn close(&mut self, cx: &CleanupContext) -> Result<(), RunError> {
        if self.terminal_expected {
            return Err(RunError::broken(
                "foreground guard must commit its terminal record before close",
            ));
        }
        self.close_after_finish(cx)
    }

    /// Close fully settled foreground custody when no terminal record will be
    /// written. The caller must have positively settled every effect and child.
    pub(crate) fn close_without_terminal_record(
        &mut self,
        cx: &CleanupContext,
    ) -> Result<(), RunError> {
        if !self.terminal_expected {
            return Err(RunError::broken(
                "foreground guard has no terminal-record obligation",
            ));
        }
        self.close_after_finish(cx)
    }

    fn close_after_finish(&mut self, cx: &CleanupContext) -> Result<(), RunError> {
        self.finish(cx)?;
        if self.protocol {
            let request = self.requests.reserve()?;
            let close = {
                let input = self
                    .input
                    .as_mut()
                    .ok_or_else(|| RunError::unavailable("custody input closed"))?;
                memory_frame(input, &Message::Close { request }, cx.operation())
            };
            close.map_err(|error| self.with_stderr(guard_frame_error(error, "close frame")))?;
            let acknowledgement = {
                let output = self
                    .output
                    .as_mut()
                    .ok_or_else(|| RunError::unavailable("custody output closed"))?;
                read_acknowledgement(output, request, cx.operation())
            };
            acknowledgement.map_err(|error| self.with_stderr(error))?;
        }
        self.close_and_wait(cx)
    }

    fn close_and_wait(&mut self, cx: &CleanupContext) -> Result<(), RunError> {
        self.closure.take();
        self.input.take();
        self.close_deadline = Some(Instant::now() + cx.operation().remaining().unwrap_or_default());
        loop {
            if let Some(exit) = self.child.try_wait()? {
                return if exit.success() {
                    Ok(())
                } else {
                    Err(self.with_stderr(RunError::broken("foreground guard left residue")))
                };
            }
            cx.operation().check("foreground guard closure")?;
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
impl Drop for MemoryGuard {
    fn drop(&mut self) {
        if self.abandoned {
            // Hand the guard's custody to its own owner-death settlement and
            // return at once: this process must not spend the remaining
            // deadline waiting for a custodian it deliberately left alive.
            self.closure.take();
            self.input.take();
            return;
        }
        self.closure.take();
        self.input.take();
        // EOF starts bounded guard cleanup. Do not kill a custodian or unlock
        // its gates just because the caller's cleanup budget has expired. The
        // invocation's absolute run deadline caps this fallback too, so no
        // shutdown tail extends past the ceiling (effigy#992).
        let fallback = Duration::from_secs(60);
        let deadline = self.close_deadline.unwrap_or_else(|| {
            let budget =
                effigy_core::run_deadline::remaining().map_or(fallback, |left| left.min(fallback));
            Instant::now() + budget
        });
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[derive(Debug)]
struct StderrCapture {
    tail: Arc<Mutex<Vec<u8>>>,
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl StderrCapture {
    fn wait_for_eof(&self, timeout: Duration) {
        let (lock, changed) = &*self.done;
        let done = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !*done {
            let _ = changed
                .wait_timeout_while(done, timeout, |done| !*done)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Drain stderr for the full helper lifetime. Keeping only the last few KiB
/// both bounds memory and prevents a chatty guard from blocking on a full pipe.
fn stderr_capture(stderr: Option<ChildStderr>) -> io::Result<StderrCapture> {
    let tail = Arc::new(Mutex::new(Vec::with_capacity(STDERR_TAIL_MAX)));
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let Some(mut stderr) = stderr else {
        return Ok(StderrCapture { tail, done });
    };
    let shared = Arc::clone(&tail);
    let reader_done = Arc::clone(&done);
    std::thread::Builder::new()
        .name("effigy-guard-stderr".into())
        .spawn(move || {
            let mut chunk = [0; 1024];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        let mut bytes = shared.lock().unwrap_or_else(|e| e.into_inner());
                        bytes.extend_from_slice(&chunk[..count]);
                        if bytes.len() > STDERR_TAIL_MAX {
                            let excess = bytes.len() - STDERR_TAIL_MAX;
                            bytes.drain(..excess);
                        }
                    }
                }
            }
            let (lock, changed) = &*reader_done;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            changed.notify_all();
        })?;
    Ok(StderrCapture { tail, done })
}

/// How long one receipt frame waits for its own acknowledgement.
const ACK_BUDGET: Duration = Duration::from_secs(30);

/// The per-guard receipt request numbers. A number is reserved before its frame
/// is written, so a frame that may have reached the guard — or whose answer was
/// lost — can never share its number with a later frame.
#[derive(Debug, Default)]
pub(super) struct Requests {
    last: u64,
}
impl Requests {
    pub(super) fn reserve(&mut self) -> Result<u64, RunError> {
        self.last = self
            .last
            .checked_add(1)
            .ok_or_else(|| RunError::refused("foreground custody request numbers exhausted"))?;
        Ok(self.last)
    }
}

/// Read the one answer a frame may accept: eight big-endian bytes naming that
/// exact request. Any other value is a stale or foreign answer and is refused;
/// it must never stand in for the acknowledgement of the frame just written.
fn read_acknowledgement(
    reader: &mut impl Read,
    request: u64,
    cx: &crate::ctx::OperationContext,
) -> Result<(), RunError> {
    let mut bytes = [0u8; 8];
    frame::read_exact(reader, &mut bytes, cx)
        .map_err(|_| RunError::unavailable("foreground guard closed acknowledgement pipe"))?;
    if u64::from_be_bytes(bytes) != request {
        return Err(RunError::broken(
            "foreground guard acknowledged another request",
        ));
    }
    Ok(())
}

/// Read one registration frame whose first byte the open wait consumed. Each
/// frame gets its own bounded budget; the open wait itself has none.
fn read_frame_after_first(reader: &mut impl Read, first: u8) -> Result<Vec<u8>, RunError> {
    let cx = context(CancelToken::default(), Duration::from_secs(30));
    frame::read_after_first(reader, first, &cx).map_err(|error| match error {
        frame::FrameError::TooLarge(_) => RunError::broken("foreground guard frame too large"),
        other => RunError::from(io::Error::other(other.to_string())),
    })
}

fn memory_frame(
    writer: &mut impl Write,
    value: &impl Serialize,
    cx: &OperationContext,
) -> Result<(), RunError> {
    let frame = frame::encode(value).map_err(|error| match error {
        frame::FrameError::Encode(error) => RunError::from(error),
        other => RunError::broken(format!("foreground guard {other}")),
    })?;
    frame::write(writer, &frame, cx).map_err(|error| match error {
        frame::FrameError::Encode(error) => RunError::from(error),
        other => RunError::from(io::Error::other(other.to_string())),
    })
}

fn guard_frame_error(error: RunError, operation: &str) -> RunError {
    match error {
        RunError::Store(_) => RunError::unavailable(format!("foreground guard {operation} failed")),
        other => other,
    }
}

/// The startup frame a foreground guard accepts, built from the same fields
/// production writes. Tests drive [`serve`] in-process with it instead of
/// spawning a helper; a field this drops fails the frame as a shape error.
#[cfg(all(test, feature = "fault-injection"))]
pub(crate) fn test_frame(
    owner: &ProcessIdentity,
    run: RunId,
    fence: Fence,
    home: &Path,
    gate_fds: &[RawFd],
    watch: RawFd,
) -> serde_json::Value {
    serde_json::json!({
        "protocol": HELPER_PROTOCOL,
        "memory": true,
        "owner": owner,
        "gates": gate_fds.len(),
        "gate_fds": gate_fds,
        "run": run,
        "fence": fence,
        "watch": watch,
        "home": home,
        "foreground": true,
    })
}

pub(crate) fn serve(config: serde_json::Value, input: &mut impl Read) -> Result<(), RunError> {
    // The version before the shape: an update that changed this frame still
    // reads as a version mismatch, not as a broken store value (F8).
    let declared = config
        .get("protocol")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            RunError::refused("this helper frame declares no protocol, so rerun the command")
        })?;
    super::check_protocol(u32::try_from(declared).unwrap_or(u32::MAX))?;
    let config: Config = serde_json::from_value(config)?;
    if !config.memory
        || config.gates == 0
        || config.gates > GATE_MAX
        || ident::process_identity(config.owner.pid).verified() != Some(&config.owner)
    {
        return Err(RunError::broken("invalid foreground guard owner or gates"));
    }
    let mut inherited = config.gate_fds.clone();
    inherited.push(config.watch);
    if let Some(descriptors) = config.descriptors {
        inherited.push(descriptors);
    }
    inherited.sort_unstable();
    if config.gate_fds.len() != config.gates
        || inherited.iter().any(|fd| *fd < 128)
        || inherited.windows(2).any(|pair| pair[0] == pair[1])
    {
        return Err(RunError::broken(
            "invalid or aliased foreground custody descriptors",
        ));
    }
    let descriptors = match config.descriptors {
        Some(fd) if fd >= 128 && fd != config.watch => {
            let stat = crate::fs::fstat(fd)?;
            if stat.st_mode & libc::S_IFMT != libc::S_IFSOCK
                || stat.st_uid != crate::fs::operator_uid()
            {
                return Err(RunError::refused("untrusted descriptor custody socket"));
            }
            // SAFETY: startup created this distinct inherited socket descriptor;
            // it is outside stdio/gate slots and has no other Rust owner here.
            let socket = unsafe { std::os::unix::net::UnixDatagram::from_raw_fd(fd) };
            nix::fcntl::fcntl(
                &socket,
                nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
            )
            .map_err(io::Error::from)?;
            socket.set_read_timeout(Some(ACK_BUDGET))?;
            Some(socket)
        }
        None => None,
        _ => return Err(RunError::refused("invalid descriptor custody socket")),
    };
    let mut watch = inherited_pipe(config.watch, libc::O_RDONLY)?;
    let mut gates: Vec<OwnedFd> = Vec::new();
    for &raw in &config.gate_fds {
        // fstat validates each inherited fd before it is adopted. These fds
        // are private regular gate files, never sockets or workload pipes.
        let stat = crate::fs::fstat(raw)?;
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG
            || stat.st_uid != crate::fs::operator_uid()
            || stat.st_mode & 0o077 != 0
        {
            return Err(RunError::broken("untrusted inherited foreground gate"));
        }
        // SAFETY: startup lists distinct preallocated inherited fds. Their
        // ranges/aliases and fstat were checked before adoption; no other
        // Rust owner exists for them in this helper.
        gates.push(unsafe { OwnedFd::from_raw_fd(raw) });
        // SAFETY: this helper owns raw; ensure its future forks cannot leak it.
        if unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    let mut output = std::io::stdout().lock();
    output.write_all(&[1])?;
    output.flush()?;
    let mut effects: Vec<Effect> = Vec::new();
    let mut files: Vec<crate::interpolation::RetainedInterpolation> = Vec::new();
    let mut prelaunch_files: std::collections::BTreeMap<
        i64,
        crate::interpolation::RetainedInterpolation,
    > = Default::default();
    let mut last_request = 0u64;
    let mut finishing = false;
    let mut terminal_resolved = false;
    let mut retained_completed = false;
    let mut last_file: Option<(u64, String)> = None;
    // Registration frames are length-prefixed. Reading the first byte is the
    // only intentionally open wait: owner EOF triggers cleanup, never unlock.
    let mut protocol_error = None;
    loop {
        let mut first = [0];
        match input.read(&mut first) {
            Ok(0) => break,
            Ok(_) => {
                let result = (|| -> Result<(), RunError> {
                    let bytes = read_frame_after_first(input, first[0])?;
                    let request = match serde_json::from_slice(&bytes)? {
                        Message::Finish { request } => {
                            if terminal_resolved || request < last_request || request == 0 {
                                return Err(RunError::refused("stale retained cleanup request"));
                            }
                            finishing = true;
                            let complete = prelaunch_files.is_empty()
                                && (retained_completed
                                    || files.is_empty()
                                    || finish_interpolations(&effects, &mut files, &config)?);
                            retained_completed |= complete;
                            last_request = request;
                            output.write_all(&request.to_be_bytes())?;
                            output.write_all(&[u8::from(complete)])?;
                            output.flush()?;
                            return Ok(());
                        }
                        Message::TerminalRecordCommitted { request } => {
                            if !finishing
                                || !config.foreground
                                || request < last_request
                                || request == 0
                                || (terminal_resolved && request != last_request)
                            {
                                return Err(RunError::refused(
                                    "invalid foreground terminal commit",
                                ));
                            }
                            terminal_resolved = true;
                            last_request = request;
                            output.write_all(&request.to_be_bytes())?;
                            output.flush()?;
                            return Ok(());
                        }
                        Message::Close { request } => {
                            if !finishing || request < last_request || request == 0 {
                                return Err(RunError::refused("invalid clean guard close"));
                            }
                            terminal_resolved = true;
                            last_request = request;
                            output.write_all(&request.to_be_bytes())?;
                            output.flush()?;
                            return Ok(());
                        }
                        Message::Prelaunch {
                            sequence,
                            original,
                            location,
                            request,
                        } => {
                            if finishing || request <= last_request || sequence <= 0 {
                                return Err(RunError::refused("invalid prelaunch custody request"));
                            }
                            let socket = descriptors
                                .as_ref()
                                .ok_or_else(|| RunError::refused("no descriptor custody socket"))?;
                            let file =
                                crate::interpolation::RetainedInterpolation::receive_prelaunch(
                                    original,
                                    location,
                                    crate::interpolation::channel::receive(socket, request)?,
                                )?;
                            if let Some(retained) = prelaunch_files.get(&sequence) {
                                if !retained.same_object(&file) {
                                    return Err(RunError::refused(
                                        "prelaunch retry changed its owner",
                                    ));
                                }
                            } else {
                                if prelaunch_files.len() >= 64 {
                                    return Err(RunError::refused("too many prelaunch owners"));
                                }
                                prelaunch_files.insert(sequence, file);
                            }
                            request
                        }
                        Message::ReleasePrelaunch { sequence, request } => {
                            if finishing || request <= last_request {
                                return Err(RunError::refused("invalid prelaunch release request"));
                            }
                            if let Some(file) = prelaunch_files.get(&sequence) {
                                if !file.prelaunch_unlinked()? {
                                    return Err(RunError::refused(
                                        "prelaunch file is not positively unlinked",
                                    ));
                                }
                                prelaunch_files.remove(&sequence);
                            }
                            request
                        }
                        Message::Register { effect, request } => {
                            if finishing {
                                return Err(RunError::refused("custody is already closing"));
                            }
                            validate_register(
                                &effect,
                                request,
                                last_request,
                                effects.last().map_or(0, |last| last.sequence),
                                &config,
                            )?;
                            effects.push(effect);
                            request
                        }
                        Message::Interpolation { binding, request } => {
                            if finishing {
                                return Err(RunError::refused("custody is already closing"));
                            }
                            if request < last_request
                                || (request == last_request
                                    && last_file.as_ref()
                                        != Some(&(request, binding.invocation().to_owned())))
                            {
                                return Err(RunError::refused("stale interpolation request"));
                            }
                            let invocation = binding.invocation().to_owned();
                            let socket = descriptors
                                .as_ref()
                                .ok_or_else(|| RunError::refused("no descriptor custody socket"))?;
                            let received = crate::interpolation::channel::receive(socket, request)?;
                            let file = crate::interpolation::RetainedInterpolation::receive(
                                binding, received,
                            )?;
                            if !effects.iter().any(|effect| {
                                file.matches_effect(effect, config.run, &config.fence)
                            }) {
                                return Err(RunError::refused(
                                    "interpolation binding names no retained process effect",
                                ));
                            }
                            if request == last_request
                                && !files.iter().any(|retained| retained.same_binding(&file))
                            {
                                return Err(RunError::refused(
                                    "interpolation retry changed its owner",
                                ));
                            }
                            // The actual process receipt and synced binding above are
                            // required before replacing any hold-only descriptions.
                            prelaunch_files.retain(|_, retained| !retained.same_object(&file));
                            if !files.iter().any(|retained| retained.same_binding(&file)) {
                                if files.len() >= 64 {
                                    return Err(RunError::refused(
                                        "too many retained interpolation owners",
                                    ));
                                }
                                files.push(file);
                            }
                            last_file = Some((request, invocation));
                            request
                        }
                    };
                    last_request = request;
                    output.write_all(&request.to_be_bytes())?;
                    output.flush()?;
                    Ok(())
                })();
                if let Err(error) = result {
                    protocol_error = Some(error);
                    break;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) =>
            {
                std::thread::sleep(Duration::from_millis(2))
            }
            Err(error) => {
                protocol_error = Some(error.into());
                break;
            }
        }
    }
    drop(output);
    let mut interpolation_incomplete = false;
    if !files.is_empty() || !prelaunch_files.is_empty() {
        // Retain exact descriptions across caller loss and every Unknown. Each
        // retry re-enters identity-qualified kernel settlement; no idle lock,
        // EOF or remembered PGID grants closure or signal authority. The
        // owner's original ceiling bounds the retry: past it the guard stops,
        // records incomplete and never presents the retained files as closed.
        while !prelaunch_files.is_empty() || !finish_interpolations(&effects, &mut files, &config)?
        {
            if config.deadline_passed() {
                interpolation_incomplete = true;
                break;
            }
            let sleep = config
                .deadline_left()
                .map_or(Duration::from_millis(100), |left| {
                    left.min(Duration::from_millis(100))
                });
            if sleep.is_zero() {
                interpolation_incomplete = true;
                break;
            }
            std::thread::sleep(sleep);
        }
        retained_completed = !interpolation_incomplete;
    }
    let budget = config.settlement_budget();
    let cleanup = context(CancelToken::default(), budget)
        .cleanup(budget)
        .map_err(|_| RunError::broken("foreground cleanup overflow"))?;
    let mut residue = interpolation_incomplete;
    for effect in effects.iter().rev().filter(|_| !retained_completed) {
        // Exact identity and ready-anchor evidence only. Existing custody
        // settlement never treats a remembered PGID as signalling authority.
        let (state, _) = crate::custody::settle_effect(effect, None, &cleanup, || false);
        residue |= state != EffectState::Released;
    }
    // Each delegated guard retains a pipe writer until its own cleanup completes.
    // An absent/stopped owner is never permission to release an ancestor early.
    // Like the owner EOF above, this is a liveness wait, not a fresh effect or
    // numeric replay. Unknown closure keeps these checkout gates held.
    //
    // An owner can die while this wait is in progress (a killed terminal, a
    // timeout that ends the foreground command). Nobody is left to settle or
    // report the run then, so the wait also observes the owner this guard
    // recorded: a verifiably gone owner ends the wait, and the guard takes the
    // settlement over instead of holding the lock forever (effigy#986).
    let closure = wait_for_closure(&mut watch, &config, finishing, terminal_resolved);
    // The run's own coordinates, read while the gate descriptions are still
    // open: the journal row names the task and checkout the dead owner wrote.
    let coordinates = gates.iter().find_map(|gate| {
        let file = std::fs::File::from(crate::gate::duplicate_custody(gate).ok()?);
        crate::gate::foreground_diag(&file)
    });
    // Independent of settle_effect's budget: a spent deadline used to mark
    // residue without looking at the group. An empty group after owner
    // SIGKILL is proved closed even when that settle returned residue
    // (effigy#1034, memory.rs wait_for_closure owner-lost early return).
    let pgids = super::park::effect_pgids(&effects);
    let inventory = super::park::inventory_groups(&pgids).ok();
    let groups_empty = inventory
        .as_ref()
        .is_some_and(super::park::GroupInventory::proved_empty);
    let pin_closed = closure.closed || pin_is_closed(&mut watch);
    // EOF can beat the kernel's process-state update for SIGKILL. If the owner
    // has not resolved its terminal obligation, recheck after settling
    // descendants, when an owner that died during the wait can no longer
    // suppress its row.
    let owner_lost = owner_lost_after_settlement(&config, closure, terminal_resolved);
    let unproved = !(groups_empty && pin_closed) && (residue || !pin_closed);
    if unproved {
        // Record only what is true: custody closed (`interrupted`) or it did
        // not (`unknown`, with residue). Publish the unknown row before
        // parking; the park loop drops the gates before its final settled row.
        // Never success, never a process identity, no signal or reclaim
        // authority.
        record_owner_loss(&config, coordinates.as_ref(), false, "unknown");
        // Retain exclusion with this verified holder. The park loop re-proves
        // emptiness and polls `effigy run release` (effigy#1034). A provably
        // empty group settles as interrupted; a release request with an empty
        // group records `released`. KILL is not the supported path.
        park_unproved(&config, &mut watch, coordinates.as_ref(), &pgids, gates);
        return Ok(());
    }
    drop(gates); // positive delegated closure; no numeric replay
    if owner_lost {
        // With proved custody, publish the terminal row only after releasing
        // the gate, so readers cannot observe conflicting live-gate evidence.
        record_owner_loss(&config, coordinates.as_ref(), true, "interrupted");
    }
    if let Some(error) = protocol_error {
        return Err(error);
    }
    Ok(())
}

/// How the guard's closure wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ClosureWait {
    /// Every writing endpoint of the cleanup pin closed.
    pub(super) closed: bool,
    /// The owner this guard recorded is verifiably gone.
    pub(super) owner_lost: bool,
}

/// Wait for the cleanup pin, and — until a foreground terminal obligation is
/// resolved — stop waiting when the recorded owner is verifiably gone. A pin
/// nobody releases is exactly the case in which the owner is the only process
/// that could have reported the run (effigy#986). A checkout-lease backup
/// keeps waiting: a durable run's outcome and custody belong to its own journal
/// and sentinel.
fn wait_for_closure(
    watch: &mut std::fs::File,
    config: &Config,
    finishing: bool,
    terminal_resolved: bool,
) -> ClosureWait {
    debug_assert!(!terminal_resolved || finishing);
    let mut bytes = [0u8; 4096];
    // The pin is polled every 5 ms; the owner's identity costs one process
    // observation, so it is re-read every twentieth poll (100 ms). A
    // foreground guard without a terminal commit settles within 100 ms of
    // owner death and asks the kernel ten times a second while it waits.
    let mut ticks = 0u64;
    loop {
        match watch.read(&mut bytes) {
            Ok(0) => {
                let owner_lost =
                    config.foreground && !terminal_resolved && wait_for_owner_loss(config);
                return ClosureWait {
                    closed: true,
                    owner_lost,
                };
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => {}
        }
        if config.foreground
            && !terminal_resolved
            && ticks.is_multiple_of(20)
            && owner_is_gone(config)
        {
            return ClosureWait {
                closed: false,
                owner_lost: true,
            };
        }
        // The owner's original absolute ceiling is this guard's own bound too:
        // past it the guard stops settling and retains exclusion instead of
        // minting a fresh window.
        if config.deadline_passed() {
            return ClosureWait {
                closed: false,
                owner_lost: config.foreground && !terminal_resolved && owner_is_gone(config),
            };
        }
        ticks = ticks.wrapping_add(1);
        let sleep = config
            .deadline_left()
            .map_or(Duration::from_millis(5), |left| {
                left.min(Duration::from_millis(5))
            });
        std::thread::sleep(sleep);
    }
}

/// A pipe closed before terminal commit means the owner could not finish
/// recording normally, even if the sentinel already acknowledged `Finish`.
/// Keep observing until its exact identity is gone, rather than treating an
/// early active or unknown snapshot as the final owner state.
fn wait_for_owner_loss(config: &Config) -> bool {
    loop {
        if owner_is_gone(config) {
            return true;
        }
        if config.deadline_passed() {
            return false;
        }
        let sleep = config
            .deadline_left()
            .map_or(Duration::from_millis(5), |left| {
                left.min(Duration::from_millis(5))
            });
        std::thread::sleep(sleep);
    }
}

/// Preserve the earlier owner-loss proof and recheck it after descendant
/// settlement, which may have outlasted the owner's final process transition.
fn owner_lost_after_settlement(
    config: &Config,
    closure: ClosureWait,
    terminal_resolved: bool,
) -> bool {
    closure.owner_lost || (config.foreground && !terminal_resolved && owner_is_gone(config))
}

/// Whether the owner this guard recorded is verifiably gone: no process holds
/// that pid, another process has taken it, or the process is a zombie that has
/// exited and can never run again. An observation this process cannot verify is
/// never proof, so it never releases custody.
pub(super) fn owner_is_gone(config: &Config) -> bool {
    match ident::process_identity(config.owner.pid) {
        Observed::Absent(_) => true,
        Observed::Verified(identity, _) => {
            // Incomparable boot evidence proves nothing about the owner, so it
            // never releases custody. Only a proven different boot does.
            let boot = identity.boot.compare(&config.owner.boot);
            if boot == crate::ident::BootComparison::Incomparable {
                return false;
            }
            if identity.start.text() != config.owner.start.text()
                || boot == crate::ident::BootComparison::Different
            {
                return true;
            }
            // The recorded process still exists but has exited: its parent has
            // not reaped it yet. It will never settle or report the run again,
            // so a guard that waits for it would hold the gate forever.
            matches!(
                ident::process_state(config.owner.pid),
                Observed::Verified(ident::ProcessState::Zombie, _)
            )
        }
        Observed::Unknown(_) => false,
    }
}

/// Non-blocking EOF on the cleanup pin. A still-open pin is not group
/// evidence; the park loop re-checks it every tick.
fn pin_is_closed(watch: &mut std::fs::File) -> bool {
    let mut bytes = [0u8; 64];
    match watch.read(&mut bytes) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            false
        }
        Err(_) => false,
    }
}

/// Hold the gates until the group is empty or `effigy run release` asks, then
/// drop them and record the honest outcome. Never signals.
fn park_unproved(
    config: &Config,
    watch: &mut std::fs::File,
    coordinates: Option<&crate::gate::ForegroundDiag>,
    pgids: &[u32],
    gates: Vec<OwnedFd>,
) {
    let op = context(CancelToken::default(), Duration::from_secs(5));
    let cx = op.effects().ok();
    let root = cx
        .as_ref()
        .and_then(|cx| helper_root(cx, &config.home, false, None).ok());
    let checkout = coordinates
        .and_then(|diag| match diag.owner.scope() {
            crate::id::Scope::Checkout(id) => Some(id.text()),
            _ => None,
        })
        .unwrap_or_default();
    let task = coordinates
        .map(|diag| diag.task.task().to_owned())
        .unwrap_or_default();
    // Nothing in the snapshot changes while this sentinel parks, so it is
    // published once. A failed publication stays unpublished and is retried on
    // the next tick, which bounds the retry rate to the park loop (effigy#1054).
    let mut published = false;
    loop {
        let pin_closed = pin_is_closed(watch);
        let inventory =
            super::park::inventory_groups(pgids).unwrap_or(super::park::GroupInventory {
                live_pids: Vec::new(),
                unproven: true,
            });
        if !published {
            if let Some(root) = root.as_ref() {
                let holder = super::park::ParkedHolder {
                    schema: super::park::PARKED_SCHEMA.into(),
                    run: config.run.to_string(),
                    task: task.clone(),
                    sentinel_pid: std::process::id(),
                    owner_pid: config.owner.pid,
                    checkout: checkout.clone(),
                    pgids: pgids.to_vec(),
                    state: "parked".into(),
                };
                published = super::park::write_snapshot(root, &holder).is_ok();
            }
        }
        let release = root
            .as_ref()
            .is_some_and(|root| super::park::release_requested(root, &config.run.to_string()));
        if inventory.proved_empty() && (pin_closed || release) {
            drop(gates);
            record_owner_loss(
                config,
                coordinates,
                true,
                if release { "released" } else { "interrupted" },
            );
            if let Some(root) = root.as_ref() {
                let _ = super::park::remove_snapshot(root, &config.run.to_string());
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// One honest journal row for a run whose owner died before it settled: what
/// the guard can still prove, never a reported result. A write that cannot be
/// made leaves the run unrecorded rather than changing the settlement.
fn record_owner_loss(
    config: &Config,
    coordinates: Option<&crate::gate::ForegroundDiag>,
    closed: bool,
    outcome: &str,
) {
    let Some(coordinates) = coordinates else {
        return;
    };
    let crate::id::Scope::Checkout(checkout) = coordinates.owner.scope() else {
        return;
    };
    let op = context(
        CancelToken::default(),
        config.settlement_budget().min(Duration::from_secs(30)),
    );
    let Ok(cx) = op.effects() else {
        return;
    };
    let Ok(root) = helper_root(&cx, &config.home, false, None) else {
        return;
    };
    let record = crate::run::TerminalRecord {
        run_id: config.run.to_string(),
        checkout: checkout.text(),
        boot: config.owner.boot.as_str().to_owned(),
        task: coordinates.task.task().to_owned(),
        outcome: outcome.to_owned(),
        exit_code: None,
        signal: None,
        cleanup: if closed { "complete" } else { "incomplete" }.to_owned(),
        closed_at_ms: crate::store::wall_ms(),
    };
    let _ = crate::run::record_terminal(&cx, &root, &record);
}

fn finish_interpolations(
    effects: &[Effect],
    files: &mut Vec<crate::interpolation::RetainedInterpolation>,
    config: &Config,
) -> Result<bool, RunError> {
    let cleanup = context(CancelToken::default(), Duration::from_secs(5))
        .cleanup(Duration::from_secs(5))
        .map_err(|_| RunError::broken("retained cleanup overflow"))?;
    let mut closed = Vec::new();
    for effect in effects {
        closed.push(
            crate::custody::settle_effect(effect, None, &cleanup, || false).0
                == EffectState::Released,
        );
    }
    let mut pending = Vec::new();
    for mut file in files.drain(..) {
        let authorized = effects.iter().zip(&closed).any(|(effect, closed)| {
            *closed && file.matches_effect(effect, config.run, &config.fence)
        });
        if !authorized || file.cleanup_after_verified_closure().is_err() {
            pending.push(file);
        }
    }
    *files = pending;
    Ok(files.is_empty() && closed.iter().all(|closed| *closed))
}

/// One registration frame's whole validation. Pure, so the request binding and
/// the retained-receipt rules are provable without a live helper. The request
/// must strictly advance: a late acknowledgement cannot answer a later frame.
pub(super) fn validate_register(
    effect: &Effect,
    request: u64,
    last_request: u64,
    last_sequence: i64,
    config: &Config,
) -> Result<(), RunError> {
    if effect.spec.kind != crate::custody::KIND
        || effect.state != EffectState::Applied
        || effect.sequence <= last_sequence
        || effect.spec.target != config.fence
    {
        return Err(RunError::broken("invalid foreground custody receipt"));
    }
    if request <= last_request {
        return Err(RunError::broken(
            "foreground custody request did not advance",
        ));
    }
    crate::custody::verify_foreground_receipt(effect, config.run)
}

fn inherited_pipe(fd: RawFd, access: i32) -> io::Result<std::fs::File> {
    // Reject malformed descriptors before adopting ownership. In particular,
    // an invalid frame cannot close one of this helper's regular image files.
    let stat = crate::fs::fstat(fd)?;
    if stat.st_mode & libc::S_IFMT != libc::S_IFIFO || stat.st_uid != crate::fs::operator_uid() {
        return Err(io::Error::other("untrusted foreground custody pipe"));
    }
    // SAFETY: read-only fcntl on the descriptor just validated by fstat;
    // it accepts no pointer and a closed descriptor returns EBADF.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if flags & libc::O_ACCMODE != access {
        return Err(io::Error::other(
            "foreground custody pipe has the wrong access mode",
        ));
    }
    // SAFETY: the private startup frame names a distinct inherited pipe fd
    // allocated >=128 by the parent. It cannot alias gate/stdio slots and
    // no other owner has been constructed for it in this helper.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let file = std::fs::File::from(owned);
    // SAFETY: file retains this live descriptor across fcntl; only its own
    // descriptor flag changes, so future execs cannot inherit the pin.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if access == libc::O_RDONLY {
        nonblocking(fd)?;
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ctx::{CancelToken, Deadline, EffectClass, Limits, OperationContext};

    fn test_context() -> EffectContext {
        OperationContext::new(
            Deadline::At(Instant::now() + Duration::from_secs(30)),
            CancelToken::default(),
            Limits {
                capture_tail: 4096,
                log_rotate: 4096,
                log_keep: 2,
                line_max: 512,
                queue_bytes: 4096,
                probe_concurrency: 1,
            },
            EffectClass::Mutate,
            crate::ctx::Placement::Host,
        )
        .effects()
        .unwrap()
    }

    #[test]
    fn startup_error_includes_bounded_stderr() {
        let child = Command::new("sh")
            .args([
                "-c",
                "printf '%05000d' 0 >&2; printf 'guard startup diagnostic' >&2; exit 7",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut guard = MemoryGuard::testing(child, test_context(), Duration::from_secs(1));
        let error = guard
            .testing_ready()
            .expect_err("guard exits before readiness");
        let detail = error.to_string();
        assert!(detail.contains("foreground guard closed acknowledgement pipe"));
        assert!(detail.contains("guard startup diagnostic"), "{detail:?}");
        assert!(detail.len() < 5 * 1024, "stderr remains bounded");
        assert_eq!(
            detail.matches("the run could not proceed:").count(),
            1,
            "{detail:?}"
        );
        assert!(
            !detail.contains("Effigy is broken: Effigy is broken"),
            "{detail:?}"
        );
    }

    #[test]
    fn invalid_readiness_frame_includes_stderr() {
        let child = Command::new("sh")
            .args(["-c", "printf 'bad readiness frame' >&2; printf '\\000'"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut guard = MemoryGuard::testing(child, test_context(), Duration::from_secs(1));
        let error = guard.testing_ready().expect_err("invalid readiness byte");
        let detail = error.to_string();
        assert!(detail.contains("invalid foreground guard acknowledgement"));
        assert!(detail.contains("bad readiness frame"), "{detail:?}");
        assert_eq!(detail.matches("Effigy is broken:").count(), 1, "{detail:?}");
    }

    #[test]
    fn startup_frame_write_error_includes_stderr() {
        let child = Command::new("sh")
            .args(["-c", "printf 'guard startup write diagnostic' >&2; exit 7"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut guard = MemoryGuard::testing(child, test_context(), Duration::from_secs(1));
        guard.child.wait().expect("wait for the failed guard");
        let context = test_context();
        let write_result = {
            let input = guard.input.as_mut().expect("piped guard stdin");
            memory_frame(input, &"startup config", context.operation())
        };
        let error = write_result.expect_err("writing to exited guard fails");
        let error = guard.with_stderr(guard_frame_error(error, "startup frame"));
        let detail = error.to_string();
        assert!(detail.contains("foreground guard startup frame failed"));
        assert!(
            detail.contains("guard startup write diagnostic"),
            "{detail:?}"
        );
        assert_eq!(
            detail.matches("the run could not proceed:").count(),
            1,
            "{detail:?}"
        );
    }

    #[test]
    fn healthy_guard_reaches_ready_and_closes_cleanly() {
        let child = Command::new("sh")
            .args([
                "-c",
                "head -c 131072 /dev/zero >&2; printf '\\001'; cat >/dev/null",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut guard = MemoryGuard::testing(child, test_context(), Duration::from_secs(1));
        guard.testing_ready().expect("readiness byte");
        let context = test_context();
        let cleanup = context.operation().cleanup(Duration::from_secs(5)).unwrap();
        guard.close(&cleanup).expect("clean retirement");
        // Child exit and the stderr reader's EOF notification are independent.
        guard
            .stderr
            .wait_for_eof(cleanup.operation().remaining().unwrap_or_default());
        let (done, _) = &*guard.stderr.done;
        assert!(
            *done.lock().unwrap_or_else(|e| e.into_inner()),
            "stderr drainer did not reach EOF within the cleanup deadline"
        );
    }

    #[test]
    fn close_error_includes_guard_stderr() {
        let child = Command::new("sh")
            .args([
                "-c",
                "printf '\\001'; cat >/dev/null; printf 'guard close diagnostic' >&2; exit 9",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut guard = MemoryGuard::testing(child, test_context(), Duration::from_secs(1));
        guard.testing_ready().expect("readiness byte");
        let context = test_context();
        let cleanup = context.operation().cleanup(Duration::from_secs(5)).unwrap();
        let error = guard
            .close(&cleanup)
            .expect_err("guard exits unsuccessfully");
        let detail = error.to_string();
        assert!(detail.contains("foreground guard left residue"));
        assert!(detail.contains("guard close diagnostic"), "{detail:?}");
        assert_eq!(detail.matches("Effigy is broken:").count(), 1, "{detail:?}");
    }

    /// An owner this process cannot verify is never proof of death: a guard
    /// that released custody on an unverified observation could abandon a live
    /// run's lock (effigy#986).
    #[test]
    fn an_unverifiable_owner_is_never_treated_as_gone() {
        let config = Config {
            protocol: HELPER_PROTOCOL,
            memory: true,
            owner: ProcessIdentity {
                boot: crate::ident::boot_identity()
                    .verified()
                    .cloned()
                    .expect("this host's boot identity"),
                // Outside the process range: the observation is `Unknown`.
                pid: 0,
                start: ident::ProcessStartIdentity::MacOs {
                    seconds: 1,
                    microseconds: 0,
                },
            },
            gates: 1,
            gate_fds: vec![],
            run: RunId::new(1, [1; 10]).unwrap(),
            fence: Fence {
                resource: crate::id::ResourceId::store(crate::id::Scope::Machine, "gate")
                    .expect("fixed name"),
                generation: crate::id::Generation::new(0),
            },
            watch: 3,
            descriptors: None,
            home: PathBuf::from("/nonexistent"),
            foreground: true,
            deadline_nanos: None,
        };
        assert!(!owner_is_gone(&config));
    }

    fn eof_before_finish_waits_for_owner_death() {
        use std::os::unix::net::UnixStream;

        let mut owner = Command::new("sleep").arg("30").spawn().unwrap();
        let identity = ident::process_identity(owner.id())
            .verified()
            .cloned()
            .expect("sleep owner identity");
        let config = Config {
            protocol: HELPER_PROTOCOL,
            memory: true,
            owner: identity,
            gates: 1,
            gate_fds: vec![],
            run: RunId::new(1, [2; 10]).unwrap(),
            fence: Fence {
                resource: crate::id::ResourceId::store(crate::id::Scope::Machine, "gate")
                    .expect("fixed name"),
                generation: crate::id::Generation::new(0),
            },
            watch: -1,
            descriptors: None,
            home: PathBuf::from("/nonexistent"),
            foreground: true,
            deadline_nanos: None,
        };
        assert!(!owner_is_gone(&config), "owner is live before EOF");

        let (watch, pin) = UnixStream::pair().expect("closure pipe");
        drop(pin);
        let watch_fd: OwnedFd = watch.into();
        let mut watch = std::fs::File::from(watch_fd);
        let owner_pid = owner.id();
        let killer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            // SAFETY: this is the exact owner child recorded above.
            assert_eq!(unsafe { libc::kill(owner_pid as i32, libc::SIGKILL) }, 0);
        });

        let closure = wait_for_closure(&mut watch, &config, false, false);
        killer.join().expect("owner killer thread");
        owner.wait().expect("reap killed owner");
        assert!(closure.closed, "the cleanup pin reached EOF: {closure:?}");
        assert!(
            closure.owner_lost,
            "EOF's initial live observation must not erase later owner death: {closure:?}"
        );
        assert!(owner_lost_after_settlement(&config, closure, false));
    }

    #[test]
    fn eof_before_finish_waits_for_the_later_verified_owner_death() {
        eof_before_finish_waits_for_owner_death();
    }

    #[test]
    fn a_guard_settlement_budget_never_passes_the_owners_ceiling() {
        let base = Config {
            protocol: HELPER_PROTOCOL,
            memory: true,
            owner: ProcessIdentity {
                boot: crate::ident::boot_identity()
                    .verified()
                    .cloned()
                    .expect("this host's boot identity"),
                pid: 0,
                start: ident::ProcessStartIdentity::MacOs {
                    seconds: 1,
                    microseconds: 0,
                },
            },
            gates: 1,
            gate_fds: vec![],
            run: RunId::new(1, [1; 10]).unwrap(),
            fence: Fence {
                resource: crate::id::ResourceId::store(crate::id::Scope::Machine, "gate")
                    .expect("fixed name"),
                generation: crate::id::Generation::new(0),
            },
            watch: 3,
            descriptors: None,
            home: PathBuf::from("/nonexistent"),
            foreground: true,
            deadline_nanos: None,
        };
        let now = effigy_core::run_deadline::system_monotonic_nanos();
        let bounded = Config {
            deadline_nanos: Some(now + 50_000_000_000),
            ..base
        };
        let budget = bounded.settlement_budget();
        assert!(
            budget <= Duration::from_secs(50) && budget > Duration::from_secs(48),
            "the owner's remaining ceiling binds before the 60 s allowance: {budget:?}"
        );
        // Startup/scheduling time is not added back: the absolute nanos are the
        // ceiling, so the same guard budget shrinks as time passes.
        std::thread::sleep(Duration::from_millis(10));
        let later = bounded.settlement_budget();
        assert!(
            later < budget && later > Duration::from_secs(47),
            "a guard never restarts the owner's remaining duration: {later:?}"
        );
        let spent = Config {
            deadline_nanos: Some(now.saturating_sub(1_000_000_000)),
            ..bounded
        };
        assert_eq!(
            spent.settlement_budget(),
            Duration::ZERO,
            "a spent ceiling mints no fresh window"
        );
        assert!(spent.deadline_passed());
        let off = Config {
            deadline_nanos: None,
            ..spent
        };
        assert_eq!(off.settlement_budget(), Duration::from_secs(60));
        assert!(!off.deadline_passed());
    }

    #[test]
    fn malformed_closure_descriptor_never_adopts_a_closed_or_regular_handle() {
        assert!(inherited_pipe(1_000_000, libc::O_RDONLY).is_err());
        let fixture = tempfile::tempdir().expect("private fixture");
        let file = std::fs::File::create(fixture.path().join("image")).expect("regular handle");
        let duplicate = crate::gate::duplicate_custody(&file).expect("private duplicate");
        assert!(inherited_pipe(duplicate.as_raw_fd(), libc::O_WRONLY).is_err());
        crate::fs::fstat(duplicate.as_raw_fd()).expect("refusal did not consume the handle");
    }
}
