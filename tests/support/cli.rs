use std::path::Path;
use std::process::Command;

pub(crate) const EFFIGY: &str = env!("CARGO_BIN_EXE_effigy");

/// Build the real CLI invocation. Each caller supplies its own environment
/// and chooses the appropriate stdio and ownership for the test.
pub(crate) fn command(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(EFFIGY);
    command.current_dir(cwd).args(args);
    command
}

#[cfg(unix)]
pub(crate) fn remove_env(command: &mut Command, keys: &[&str]) {
    for key in keys {
        command.env_remove(key);
    }
}

/// Drop ambient custody and lock controls for proofs that start a new run.
#[cfg(unix)]
pub(crate) const NESTED_RUN_ENV: &[&str] = &[
    "EFFIGY_LOCK_WAIT_MS",
    "EFFIGY_MANAGED_RUN_TOKEN",
    "EFFIGY_CUSTODY_NONCE",
];

#[cfg(unix)]
pub(crate) const ADMISSION_ENV: &[&str] = &[
    "EFFIGY_ADMISSION_HOOK",
    "EFFIGY_ADMISSION_HOOK_TIMEOUT_MS",
    "EFFIGY_ADMITTED",
];
