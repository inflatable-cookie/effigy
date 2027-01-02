use std::process::ExitStatus;
use std::time::{Duration, Instant};

use effigy_kernel::{
    ident::{process_identity, ProcessIdentity},
    observe::Observed,
};
use effigy_test_support::process::OwnedChild;

pub(super) fn wait_for<T>(timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return Some(value);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

/// Poll the leader without touching any surviving process or closing its
/// handles. The caller can check descendants before the owner guard drops.
pub(super) fn wait_exit(child: &mut OwnedChild, timeout: Duration) -> Option<ExitStatus> {
    wait_for(timeout, || child.try_wait().expect("poll fixture child"))
}

pub(super) fn pid_gone(pid: i32) -> bool {
    assert!(pid > 0, "expected a process PID, got {pid}");
    target_gone(pid)
}

pub(super) fn group_gone(pgid: i32) -> bool {
    assert!(pgid > 0, "expected a process group ID, got {pgid}");
    target_gone(-pgid)
}

fn target_gone(target: i32) -> bool {
    // SAFETY: signal zero observes the recorded PID or group.
    let result = unsafe { libc::kill(target, 0) };
    result != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

pub(super) fn wait_gone(pid: i32, timeout: Duration) -> bool {
    wait_for(timeout, || pid_gone(pid).then_some(())).is_some()
}

/// Tracks only process incarnations observed from this fixture's run. Cleanup
/// signals an exact PID only while its boot and start identity still match.
#[derive(Default)]
pub(super) struct OwnedPids(Vec<ProcessIdentity>);

impl OwnedPids {
    pub(super) fn track(&mut self, pid: u32) {
        let identity = process_identity(pid)
            .verified()
            .cloned()
            .unwrap_or_else(|| panic!("fixture-owned pid {pid} is not verified"));
        assert_eq!(identity.pid, pid);
        if !self.0.contains(&identity) {
            self.0.push(identity);
        }
    }

    pub(super) fn signal(&self, pid: u32) {
        self.signal_with(pid, libc::SIGKILL);
    }

    pub(super) fn signal_with(&self, pid: u32, signal: i32) {
        let identity = self
            .0
            .iter()
            .find(|identity| identity.pid == pid)
            .unwrap_or_else(|| panic!("pid {pid} was not tracked"));
        if process_identity(pid).verified() == Some(identity) {
            // SAFETY: this is an exact, freshly revalidated fixture-owned pid.
            let result = unsafe { libc::kill(pid as i32, signal) };
            assert!(
                result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH),
                "could not stop fixture-owned pid {pid}: {}",
                std::io::Error::last_os_error()
            );
        }
    }

    pub(super) fn assert_gone(&self, pid: u32, timeout: Duration) {
        let identity = self
            .0
            .iter()
            .find(|identity| identity.pid == pid)
            .expect("tracked PID");
        let gone = wait_for(timeout, || match process_identity(pid) {
            Observed::Absent(_) => Some(()),
            Observed::Verified(current, _) if current != *identity => Some(()),
            _ => None,
        });
        assert!(gone.is_some(), "fixture-owned pid {pid} did not exit");
    }
}

impl Drop for OwnedPids {
    fn drop(&mut self) {
        for identity in self.0.iter().rev() {
            if process_identity(identity.pid).verified() != Some(identity) {
                continue;
            }
            // SAFETY: cleanup revalidates the exact process incarnation and
            // never signals a PID merely because it appears in a process list.
            let result = unsafe { libc::kill(identity.pid as i32, libc::SIGKILL) };
            if result != 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                eprintln!(
                    "could not stop fixture-owned pid {} during cleanup: {}",
                    identity.pid,
                    std::io::Error::last_os_error()
                );
                continue;
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while process_identity(identity.pid).verified() == Some(identity)
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            if process_identity(identity.pid).verified() == Some(identity) {
                eprintln!("fixture-owned pid {} survived cleanup", identity.pid);
            }
        }
    }
}
