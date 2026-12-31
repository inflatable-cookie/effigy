//! The bound on a host log's readers while an append's outcome is undecided.
//!
//! Unlinking the pending record takes effect at once but is durable only after
//! a directory sync. Until that sync, a reader that trusted the unlink could
//! show bytes a reboot takes back. So the writer marks the previous extent here
//! before the unlink and clears it after the sync.
//!
//! The mark is never synced, and it counts only on the boot that wrote it: a
//! later boot reads what reached the disk, where a missing pending record means
//! its removal did too.
use super::atomic::FileIdentity;
use super::migration::hidden;
use crate::fs::{self, DirFd, FileName, Trust};
use crate::ident::{boot_identity, BootComparison, BootIdentity};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;

const MARK_MAX: u64 = 512;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mark {
    inode: u64,
    committed: u64,
    boot: String,
}

/// The writer's half. Its caller holds the log's exclusive lock.
#[derive(Debug)]
pub(super) struct Unsettled {
    file: File,
    inode: u64,
    boot: BootIdentity,
}
impl Unsettled {
    /// Open for a log whose earlier appends are all settled.
    pub(super) fn open(dir: &DirFd, log: &FileName, identity: FileIdentity) -> io::Result<Self> {
        let boot = boot_identity()
            .verified()
            .cloned()
            .ok_or_else(|| io::Error::other("the boot identity is unavailable"))?;
        let (file, stat) = dir
            .open_file(
                &hidden(log, "unsettled")?,
                libc::O_RDWR,
                Some(0o600),
                Trust::Private,
            )
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("unsettled mark creation missing"))?;
        if stat.st_nlink != 1 {
            return Err(io::Error::other("linked unsettled mark"));
        }
        fs::fchmod(&file, 0o600)?;
        let unsettled = Self {
            file,
            inode: identity.inode,
            boot,
        };
        unsettled.clear()?;
        Ok(unsettled)
    }
    /// Bound readers at `committed`. The pending record still stands while this
    /// is written, so a partial mark is never the only bound.
    pub(super) fn mark(&self, committed: u64) -> io::Result<()> {
        let mark = serde_json::to_vec(&Mark {
            inode: self.inode,
            committed,
            boot: self.boot.as_str().to_owned(),
        })?;
        self.file.write_all_at(&mark, 0)?;
        self.file.set_len(mark.len() as u64)
    }
    pub(super) fn clear(&self) -> io::Result<()> {
        self.file.set_len(0)
    }
}

/// The extent an undecided append on this boot started from.
pub(super) fn extent(
    dir: &DirFd,
    log: &FileName,
    identity: FileIdentity,
) -> io::Result<Option<u64>> {
    let Some((file, _)) = dir
        .open_file(
            &hidden(log, "unsettled")?,
            libc::O_RDONLY,
            None,
            Trust::Private,
        )
        .map_err(io::Error::other)?
    else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(MARK_MAX).read_to_end(&mut bytes)?;
    // A mark is complete before anything relies on it, so an unreadable one was
    // torn by a crash of the host and belongs to an earlier boot.
    let Ok(mark) = serde_json::from_slice::<Mark>(&bytes) else {
        return Ok(None);
    };
    // Only a proven different boot discards the bound.
    let earlier_boot = boot_identity()
        .verified()
        .is_some_and(|boot| boot.compare_recorded(&mark.boot) == BootComparison::Different);
    Ok((mark.inode == identity.inode && !earlier_boot).then_some(mark.committed))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_mark_binds_only_its_own_log_and_boot() {
        let home = effigy_test_support::short_tempdir("us-").unwrap();
        let dir = DirFd::open(home.path()).unwrap();
        let log = FileName::new("app.log").unwrap();
        let identity = FileIdentity {
            device: 1,
            inode: 2,
        };
        assert_eq!(extent(&dir, &log, identity).unwrap(), None);
        let mut unsettled = Unsettled::open(&dir, &log, identity).unwrap();
        unsettled.mark(7).unwrap();
        assert_eq!(extent(&dir, &log, identity).unwrap(), Some(7));
        let other = FileIdentity {
            device: 1,
            inode: 3,
        };
        assert_eq!(extent(&dir, &log, other).unwrap(), None);
        unsettled.clear().unwrap();
        assert_eq!(extent(&dir, &log, identity).unwrap(), None);
        unsettled.boot = serde_json::from_str("\"aaaaaaaa-0000-4000-8000-000000000000\"").unwrap();
        unsettled.mark(7).unwrap();
        assert_eq!(extent(&dir, &log, identity).unwrap(), None);
    }
}
