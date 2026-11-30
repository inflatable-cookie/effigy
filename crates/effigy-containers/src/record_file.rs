//! Checkout record files, written through the kernel's gated atomic replace.
//!
//! Each change holds the store gate for its own record name, so one writer at
//! a time replaces the file, and a reader sees the old bytes or the new ones,
//! never a torn file. The kernel refuses a symlinked or foreign-owned target.
//! Callers keep their own error text; these return `io::Error`.
//!
//! A returned error does not always mean the old bytes stand: the rename can
//! land before the directory sync fails. A caller that must know what is on
//! disk reads the file back rather than trusting the error.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use effigy_kernel::ctx::{CancelToken, EffectClass, EffectContext};
use effigy_kernel::fs::{DirFd, FileName};
use effigy_kernel::gate::{Gate, GateGuard, Wait};
use effigy_kernel::id::{ResourceId, Scope};
use effigy_kernel::location::CheckoutLocation;
use effigy_kernel::record::{self, CreateMode};
use effigy_kernel::root::StateRoot;

/// How long a change waits for another writer of the same record.
const GATE_WAIT: Duration = Duration::from_secs(30);

/// Mode of a file that holds secret material: owner read and write only.
const PRIVATE: CreateMode = CreateMode::Exact(0o600);

/// Atomically publish `bytes` at `path`, created as `std::fs::write` creates a
/// file: `0666` through the process umask. The parent must exist.
pub fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish_with(path, bytes, CreateMode::Umask)
}

/// Atomically publish `bytes` at `path` as owner read and write only, whatever
/// the umask. For material that must not be readable by other accounts.
pub fn publish_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    publish_with(path, bytes, PRIVATE)
}

/// Atomically publish `bytes` as `name` in the state directory of `root`,
/// created as `std::fs::write` creates a file.
pub fn publish_in_state(root: &StateRoot, name: &str, bytes: &[u8]) -> io::Result<()> {
    let cx = effects()?;
    let name = FileName::new(name).map_err(io::Error::other)?;
    replace(
        &cx,
        root,
        root.state_directory(),
        &name,
        bytes,
        CreateMode::Umask,
    )
}

/// Remove the record at `path`. A missing record, or a missing parent, is done.
pub fn remove(path: &Path) -> io::Result<()> {
    let (parent, name) = split(path)?;
    if !parent.is_dir() {
        return Ok(());
    }
    let cx = effects()?;
    let location = CheckoutLocation {
        root: effigy_core::worktree_scope::checkout_root(parent),
    };
    let root = StateRoot::foreground_effects(&cx, &location).map_err(io::Error::other)?;
    let dir = DirFd::open(parent).map_err(io::Error::other)?;
    let guard = gate(&cx, &root, &name)?;
    record::remove_record_as(&cx, &guard, &dir, &name, CreateMode::Umask).map_err(io::Error::other)
}

fn publish_with(path: &Path, bytes: &[u8], mode: CreateMode) -> io::Result<()> {
    let (parent, name) = split(path)?;
    let cx = effects()?;
    let location = CheckoutLocation {
        root: effigy_core::worktree_scope::checkout_root(parent),
    };
    let root = StateRoot::foreground_effects(&cx, &location).map_err(io::Error::other)?;
    let dir = DirFd::open(parent).map_err(io::Error::other)?;
    replace(&cx, &root, &dir, &name, bytes, mode)
}

fn replace(
    cx: &EffectContext,
    root: &StateRoot,
    dir: &DirFd,
    name: &FileName,
    bytes: &[u8],
    mode: CreateMode,
) -> io::Result<()> {
    let guard = gate(cx, root, name)?;
    record::atomic_replace_as(cx, &guard, dir, name, bytes, mode, false)
        .map(|_| ())
        .map_err(io::Error::other)
}

fn gate(cx: &EffectContext, root: &StateRoot, name: &FileName) -> io::Result<GateGuard> {
    let id = ResourceId::store(
        Scope::Checkout(root.checkout_gate_identity()),
        &format!("record {}", name.as_str()),
    )
    .map_err(io::Error::other)?;
    Gate::acquire(cx, root, &[id], Wait::Until(Instant::now() + GATE_WAIT))
        .map_err(io::Error::other)
}

fn effects() -> io::Result<EffectContext> {
    crate::environment::operation(EffectClass::Mutate, CancelToken::default(), GATE_WAIT)
        .effects()
        .map_err(io::Error::other)
}

fn split(path: &Path) -> io::Result<(&Path, FileName)> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "not a record path");
    let parent = path.parent().ok_or_else(invalid)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(invalid)?;
    Ok((parent, FileName::new(name).map_err(io::Error::other)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A restrictive umask keeps a record restrictive, a common umask keeps it
    /// `0644`, and the private helper stays `0600` under either. The umask is
    /// set only inside this test process, which nextest runs on its own.
    #[test]
    fn records_take_the_umask_creation_mode_and_secrets_stay_private() {
        use nix::sys::stat::{umask, Mode};
        let dir = tempfile::tempdir().expect("fresh checkout");
        let previous = umask(Mode::from_bits_truncate(0o077));
        let restrictive = dir.path().join("restrictive.json");
        let private = dir.path().join("private.env");
        let result = publish(&restrictive, b"{}");
        let private_result = publish_private(&private, b"A=1");
        umask(Mode::from_bits_truncate(0o022));
        let common = dir.path().join("common.json");
        let common_result = publish(&common, b"{}");
        umask(previous);
        result.expect("restrictive publish");
        private_result.expect("private publish");
        common_result.expect("common publish");
        let mode = |path: &Path| {
            std::fs::metadata(path)
                .expect("record")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&restrictive), 0o600);
        assert_eq!(mode(&private), 0o600);
        assert_eq!(mode(&common), 0o644);
    }

    /// Under a group-writable umask a new record is created `0644`: the kernel
    /// refuses group or other write bits, so the group write that `0664` would
    /// give is not kept. A record an earlier version left `0664` is still
    /// removable, because removal checks its owner and type, not its write bits.
    #[test]
    fn a_legacy_group_writable_record_is_removable_and_new_ones_are_not_group_writable() {
        use nix::sys::stat::{umask, Mode};
        let dir = tempfile::tempdir().expect("fresh checkout");
        let legacy = dir.path().join("legacy.json");
        let fresh = dir.path().join("fresh.json");
        let previous = umask(Mode::from_bits_truncate(0o002));
        std::fs::write(&legacy, b"{}").expect("legacy record");
        let published = publish(&fresh, b"{}");
        umask(previous);
        published.expect("publish under umask 002");
        let mode = |path: &Path| {
            std::fs::metadata(path)
                .expect("record")
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(&legacy), 0o664, "the legacy record was group-writable");
        assert_eq!(mode(&fresh), 0o644);
        remove(&legacy).expect("a legacy group-writable record is removed");
        assert!(!legacy.exists());
        remove(&fresh).expect("a new record is removed");
        assert!(!fresh.exists());
    }

    /// A legacy `0664` record is replaced in place: the new bytes land, the
    /// record is `0644` afterwards (no group write), and the replacement is
    /// verified by reading it back. This is the upgrade path for records an
    /// earlier umask left group-writable.
    #[test]
    fn a_legacy_group_writable_record_is_replaced_in_place() {
        use nix::sys::stat::{umask, Mode};
        let dir = tempfile::tempdir().expect("fresh checkout");
        let legacy = dir.path().join("lease.json");
        let previous = umask(Mode::from_bits_truncate(0o002));
        std::fs::write(&legacy, b"old-lease").expect("legacy record");
        umask(previous);
        assert_eq!(
            std::fs::metadata(&legacy)
                .expect("legacy")
                .permissions()
                .mode()
                & 0o777,
            0o664
        );
        publish(&legacy, b"new-lease").expect("a legacy group-writable record is replaced");
        assert_eq!(std::fs::read(&legacy).expect("replaced"), b"new-lease");
        assert_eq!(
            std::fs::metadata(&legacy)
                .expect("replaced")
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
    }
}
