use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use effigy_test_support::process::{FixtureCommandExt, OwnedChild};
use nix::fcntl::{fcntl, FcntlArg, FdFlag, OFlag};
use nix::pty::{openpty, Winsize};

use crate::process::wait_for;

pub(crate) enum TerminalMode {
    /// Only stdout and stderr are terminals.
    Output,
    /// All three streams are terminals, with no controlling terminal.
    Stdio,
    /// New session with a controlling terminal for /dev/tty and Ctrl-C.
    Controlling,
}

pub(crate) struct Terminal {
    child: OwnedChild,
    master: File,
    transcript: Vec<u8>,
}

impl Terminal {
    pub(crate) fn spawn(command: Command, mode: TerminalMode) -> Self {
        Self::spawn_with(command, mode, || ())
    }

    /// Keep any fixture-specific inherited descriptors open across the spawn,
    /// after the PTY and stdio descriptors have been allocated.
    pub(crate) fn spawn_with<T>(
        mut command: Command,
        mode: TerminalMode,
        before_spawn: impl FnOnce() -> T,
    ) -> Self {
        let window = Winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&window), None).expect("open private PTY");
        let master = File::from(pty.master);
        let slave = File::from(pty.slave);
        fcntl(&master, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).expect("PTY master CLOEXEC");
        fcntl(&slave, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).expect("PTY slave CLOEXEC");
        fcntl(&master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).expect("PTY master nonblocking");

        let stdin = if matches!(mode, TerminalMode::Output) {
            Stdio::null()
        } else {
            Stdio::from(slave.try_clone().expect("clone PTY stdin"))
        };
        command
            .stdin(stdin)
            .stdout(slave.try_clone().expect("clone PTY stdout"))
            .stderr(slave);
        let controlling = matches!(mode, TerminalMode::Controlling);
        if controlling {
            // SAFETY: async-signal-safe setup in the forked child. Its stdin
            // already refers to the slave when the pre-exec hook runs.
            unsafe {
                command.pre_exec(|| {
                    if libc::setsid() < 0
                        || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as _, 0) < 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let inherited = before_spawn();
        let child = if controlling {
            command.spawn_owned_preserving_group()
        } else {
            command.spawn_owned()
        }
        .expect("spawn fixture on PTY");
        drop(command);
        drop(inherited);
        Self {
            child,
            master,
            transcript: Vec::new(),
        }
    }

    pub(crate) fn output(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.transcript)
    }

    pub(crate) fn send(&mut self, input: &[u8]) {
        self.master.write_all(input).expect("type on PTY");
    }

    pub(crate) fn wait_for_output(&mut self, timeout: Duration, ready: impl Fn(&str) -> bool) {
        let reached = wait_for(timeout, || {
            self.read_available();
            if ready(&self.output()) {
                return Some(true);
            }
            if self.child.try_wait().expect("poll PTY child").is_some() {
                self.read_available();
                return Some(ready(&self.output()));
            }
            None
        });
        assert!(
            reached == Some(true),
            "terminal milestone not reached ({reached:?}):\n{}",
            self.output()
        );
    }

    pub(crate) fn try_wait(&mut self) -> Option<ExitStatus> {
        self.read_available();
        self.child.try_wait().expect("poll PTY child")
    }

    pub(crate) fn request_stop(&mut self) {
        // Some managed sessions settle on their own during observation.
        if self.try_wait().is_none() {
            // SAFETY: the PID belongs to this test's unreaped direct child.
            let result = unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
            assert!(
                result == 0 || self.try_wait().is_some(),
                "stop PTY child: {}",
                self.output()
            );
        }
    }

    pub(crate) fn observe_for(&mut self, duration: Duration) {
        wait_for::<()>(duration, || {
            self.read_available();
            None
        });
    }

    /// Observe exit and check the launch group before the guard can clean up.
    /// Detached workloads need their own assertions on their recorded PIDs.
    pub(crate) fn finish(&mut self, timeout: Duration) -> ExitStatus {
        let started = Instant::now();
        let status = wait_for(timeout, || self.try_wait())
            .unwrap_or_else(|| panic!("PTY child did not exit:\n{}", self.output()));
        assert!(
            self.child.group_closed(),
            "PTY child {} exited with processes still in its group:\n{}",
            self.child.id(),
            self.output()
        );
        assert!(
            wait_for(timeout.saturating_sub(started.elapsed()), || self
                .read_available()
                .then_some(()))
            .is_some(),
            "PTY still open after the child exited:\n{}",
            self.output()
        );
        status
    }

    /// Returns true once the slave side has closed.
    fn read_available(&mut self) -> bool {
        let mut buffer = [0; 4096];
        // Bound each drain so a chatty child cannot postpone the deadline.
        for _ in 0..16 {
            match self.master.read(&mut buffer) {
                Ok(0) => return true,
                Ok(size) => self.transcript.extend_from_slice(&buffer[..size]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return false,
                // Linux returns EIO after the last slave descriptor closes.
                Err(error) if error.raw_os_error() == Some(libc::EIO) => return true,
                Err(error) => panic!("read PTY: {error}"),
            }
        }
        false
    }
}
