//! Short-lived proof of a successful pool schema probe. Cache failures are misses.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const TTL_SECONDS: u64 = 300;

#[derive(Serialize, Deserialize)]
struct Entry {
    key: String,
    verified_at: u64,
    schema: String,
}

/// Cache when the first PATH candidate is clearly executable, or when every
/// candidate resolves to the same file. `execvp` can skip an inaccessible
/// candidate, so an ambiguous PATH must probe live.
pub(super) fn oxide_path() -> Option<PathBuf> {
    let mut resolved = None;
    for candidate in std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join("oxide"))
        .filter(|candidate| candidate.is_file())
    {
        let canonical = candidate.canonicalize().ok()?;
        match resolved.as_ref() {
            Some(previous) if previous != &canonical => return None,
            Some(_) => {}
            None => {
                if is_clearly_executable(&candidate) {
                    return Some(canonical);
                }
                resolved = Some(canonical);
            }
        }
    }
    resolved
}

#[cfg(unix)]
fn is_clearly_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 == 0o111)
}

#[cfg(not(unix))]
fn is_clearly_executable(_path: &Path) -> bool {
    false
}

#[cfg(unix)]
fn fingerprint(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let path = path.canonicalize().ok()?;
    let metadata = path.metadata().ok()?;
    let mut hash = Sha256::new();
    // Length delimiters distinguish absent, empty and arbitrary non-UTF-8 values.
    let pool = std::env::var_os("OXIDE_POOL");
    for part in [Some(path.as_os_str()), pool.as_deref()] {
        match part {
            Some(value) => {
                hash.update([1]);
                let bytes = value.as_encoded_bytes();
                hash.update((bytes.len() as u64).to_le_bytes());
                hash.update(bytes);
            }
            None => hash.update([0]),
        }
    }
    for value in [
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime() as u64,
        metadata.mtime_nsec() as u64,
        metadata.mode() as u64,
    ] {
        hash.update(value.to_le_bytes());
    }
    Some(hex::encode(hash.finalize()))
}

#[cfg(not(unix))]
fn fingerprint(_path: &Path) -> Option<String> {
    // Without an inode, do not reuse a proof for a replaced executable.
    None
}

fn cache_path() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_CACHE_HOME")
        .filter(|p| Path::new(p).is_absolute())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|p| Path::new(p).is_absolute())
                .map(|p| PathBuf::from(p).join(".cache"))
        })
        .unwrap_or_else(std::env::temp_dir);
    if !root.is_absolute() {
        return None;
    }
    // Never place cache files under the checkout, even with an overridden cache dir.
    let root = root.join("effigy");
    let cwd = std::env::current_dir().ok()?.canonicalize().ok()?;
    let mut ancestor = root.as_path();
    while !ancestor.exists() {
        ancestor = ancestor.parent()?;
    }
    let ancestor = ancestor.canonicalize().ok()?;
    if ancestor.starts_with(cwd) || ancestor.ancestors().any(|dir| dir.join(".git").exists()) {
        return None;
    }
    Some(root.join("oxide-pool-probe-v1.json"))
}

fn now() -> Option<u64> {
    Some(SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs())
}

pub(super) fn key(path: &Path) -> Option<String> {
    fingerprint(path)
}

pub(super) fn hit(key: &str) -> bool {
    let Some(entry) = (|| {
        let path = cache_path()?;
        if path.metadata().ok()?.len() > 4096 {
            return None;
        }
        serde_json::from_slice::<Entry>(&std::fs::read(path).ok()?).ok()
    })() else {
        return false;
    };
    entry.key == key
        && entry.schema == super::POOL_SCHEMA
        && now()
            .and_then(|n| n.checked_sub(entry.verified_at))
            .is_some_and(|age| age < TTL_SECONDS)
}

pub(super) fn store(key: &str) {
    let Some((path, verified_at)) = cache_path().zip(now()) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let entry = Entry {
        key: key.to_owned(),
        verified_at,
        schema: super::POOL_SCHEMA.to_owned(),
    };
    let Ok(data) = serde_json::to_vec(&entry) else {
        return;
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = parent.join(format!(
        ".oxide-pool-probe-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
    else {
        return;
    };
    let result = (|| -> std::io::Result<()> {
        file.write_all(&data)?;
        std::fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
}
