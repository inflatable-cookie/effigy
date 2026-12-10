//! The temp directory a detached host process's supervisor owns (effigy#1276).
//!
//! A host process outlives the command that started it. Its supervisor used to
//! inherit that command's `TMPDIR`, which for a run with per-run scratch is
//! removed when the run returns, so a child's compiler or linker lost its temp
//! files while it was still building. Each generation now gets one directory
//! under the process's own runtime directory: the spawner creates it before the
//! supervisor starts, and the child sees it as `TMPDIR`. The supervisor removes
//! it when it ends, and a stop of the process removes whatever is left, since a
//! supervisor can end before it gets that far. A restart is a new generation
//! with its own directory.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::configuration::sanitize;

/// The environment names a process reads its temp directory from.
const TEMP_ENV_KEYS: [&str; 3] = ["TMPDIR", "TMP", "TEMP"];

/// The directory holding every generation's temp directory for one process.
pub(in crate::runner::host_process) fn root(host_dir: &Path, process: &str) -> PathBuf {
    host_dir.join("tmp").join(sanitize(process))
}

/// The environment entries that point a child at `dir`. Empty when no
/// directory is owned, so a supervisor that predates this field keeps the
/// environment it was started with.
pub(in crate::runner::host_process) fn env(dir: &Path) -> Vec<(OsString, OsString)> {
    if dir.as_os_str().is_empty() {
        return Vec::new();
    }
    TEMP_ENV_KEYS
        .iter()
        .map(|key| (OsString::from(key), dir.as_os_str().to_owned()))
        .collect()
}

/// Creates a new generation's directory, after its predecessor has settled.
/// Directories an earlier generation left behind, such as one whose supervisor
/// was killed, are removed first.
pub(in crate::runner::host_process) fn prepare(root: &Path, dir: &Path) -> io::Result<()> {
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if entry.path() != dir {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
    ensure(dir)
}

/// Creates `dir` as a private directory when it is missing.
pub(in crate::runner::host_process) fn ensure(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// Removes every generation's directory under `root`. The caller has confirmed
/// that no generation of the process is still running.
pub(in crate::runner::host_process) fn remove_all(root: &Path) {
    let _ = fs::remove_dir_all(root);
}

/// A generation's temp directory, removed when its supervisor ends.
pub(in crate::runner::host_process) struct Owned(PathBuf);

impl Owned {
    pub(in crate::runner::host_process) fn new(dir: PathBuf) -> Self {
        Self(dir)
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_generation_clears_what_earlier_generations_left() {
        let host = tempfile::tempdir().expect("host dir");
        let root = root(host.path(), "app/worker");
        assert_eq!(root, host.path().join("tmp").join("app-worker"));
        let stale = root.join("old-generation");
        ensure(&stale).expect("a stale generation");
        fs::write(stale.join("leftover"), b"x").expect("leftover");
        let fresh = root.join("new-generation");

        prepare(&root, &fresh).expect("the new generation is prepared");

        assert!(!stale.exists(), "an earlier generation is removed");
        assert!(fresh.is_dir());
        let mode = fs::metadata(&fresh).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "the directory is private");
    }

    #[test]
    fn an_owned_directory_goes_when_its_supervisor_ends() {
        let host = tempfile::tempdir().expect("host dir");
        let dir = host.path().join("generation");
        ensure(&dir).expect("the generation's directory");
        {
            let _owned = Owned::new(dir.clone());
            assert!(dir.is_dir(), "it lives while its supervisor does");
        }
        assert!(!dir.exists(), "it is removed when the supervisor ends");
    }

    #[test]
    fn no_owned_directory_means_no_temp_environment() {
        assert!(env(Path::new("")).is_empty());
        let names = env(Path::new("/owned"))
            .into_iter()
            .map(|(key, _)| key.into_string().expect("utf-8 name"))
            .collect::<Vec<_>>();
        assert_eq!(names, ["TMPDIR", "TMP", "TEMP"]);
    }
}
