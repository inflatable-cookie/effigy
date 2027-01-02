//! Process-group placement for runner subprocesses, and the test-only lock
//! other runner tests share.
//!
//! The signal-forwarding owned-children scope that lived here served the
//! managed lifecycle cleanup's `container down`; the run supervisor's kernel
//! settle replaced it (contract 052 §10.2), so the scope is gone with it.

#[cfg(all(test, unix))]
use std::sync::Mutex;

/// Put the child in a new Unix process group so timeout or cancellation can
/// target that tree without signalling the caller group. Non-Unix is a no-op.
pub(super) fn configure_owned_process_group(command: &mut std::process::Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

/// Serializes tests that send signals to this test process.
#[cfg(all(test, unix))]
pub(super) fn hold_group_cleanup_test_lock() -> std::sync::MutexGuard<'static, ()> {
    GROUP_CLEANUP_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(all(test, unix))]
pub(super) fn hold_signal_proof_test_locks_after_serial(
    after_serial: impl FnOnce(),
) -> (
    std::sync::MutexGuard<'static, ()>,
    crate::contract_test_support::ReentrantTestLockGuard,
) {
    let signal_proof_lock = hold_group_cleanup_test_lock();
    after_serial();
    let environment_lock = crate::contract_test_support::lock_test();
    (signal_proof_lock, environment_lock)
}

#[cfg(all(test, unix))]
static GROUP_CLEANUP_TEST_LOCK: Mutex<()> = Mutex::new(());
