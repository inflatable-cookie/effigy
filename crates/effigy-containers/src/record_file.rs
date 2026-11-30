//! Checkout record files, written through the kernel's gated atomic replace.
//!
//! Each change holds the store gate for its own record name, so one writer at
//! a time replaces the file, and a reader sees the old bytes or the new ones,
//! never a torn file. The kernel refuses a symlinked or foreign-owned target.
//! Callers keep their own error text; these return `io::Error`.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use effigy_kernel::ctx::{CancelToken, EffectClass, EffectContext};
use effigy_kernel::fs::{DirFd, FileName};
use effigy_kernel::gate::{Gate, GateGuard, Wait};
use effigy_kernel::id::{ResourceId, Scope};
use effigy_kernel::location::CheckoutLocation;
use effigy_kernel::record::{self, ReplaceOpts};
use effigy_kernel::root::StateRoot;

/// How long a change waits for another writer of the same record.
const GATE_WAIT: Duration = Duration::from_secs(30);

/// Atomically publish `bytes` at `path` with `mode`. The parent must exist.
pub fn publish(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let (parent, name) = split(path)?;
    let cx = effects()?;
    let location = CheckoutLocation {
        root: effigy_core::worktree_scope::checkout_root(parent),
    };
    let root = StateRoot::foreground_effects(&cx, &location).map_err(io::Error::other)?;
    let dir = DirFd::open(parent).map_err(io::Error::other)?;
    replace(&cx, &root, &dir, &name, bytes, mode)
}

/// Atomically publish `bytes` as `name` in the state directory of `root`.
pub fn publish_in_state(root: &StateRoot, name: &str, bytes: &[u8], mode: u32) -> io::Result<()> {
    let cx = effects()?;
    let name = FileName::new(name).map_err(io::Error::other)?;
    replace(&cx, root, root.state_directory(), &name, bytes, mode)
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
    record::remove_record(&cx, &guard, &dir, &name).map_err(io::Error::other)
}

fn replace(
    cx: &EffectContext,
    root: &StateRoot,
    dir: &DirFd,
    name: &FileName,
    bytes: &[u8],
    mode: u32,
) -> io::Result<()> {
    let guard = gate(cx, root, name)?;
    let opts = ReplaceOpts {
        mode,
        keep_previous: false,
    };
    record::atomic_replace(cx, &guard, dir, name, bytes, opts)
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
