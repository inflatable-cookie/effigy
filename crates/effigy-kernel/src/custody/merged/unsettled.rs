//! The durable step between "not acknowledged" and "acknowledged" for a host
//! log append.
//!
//! No single write can be both: one whose sync fails may still reach the disk,
//! so an append reported as failed could look committed after a reboot. The
//! writer therefore syncs a mark holding the previous extent before it unlinks
//! the pending record, and acknowledges by clearing the mark once the unlink is
//! synced. What a mark without a pending record means depends on the boot:
//!
//! - on the boot that wrote it, the mark was never cleared, so the append was
//!   never acknowledged and can be recovered;
//! - on a later boot, a clear may have been lost, so nothing proves either way.
//!   Readers stay at the previous extent and admission refuses.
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

/// A mark as the next reader or admission finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Undecided {
    /// The extent the append started from.
    pub(super) committed: u64,
    /// This boot wrote the mark, so its append was never acknowledged.
    pub(super) unacknowledged: bool,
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
        unsettled.file.set_len(0)?;
        unsettled.file.sync_all()?;
        // The mark protects nothing after a reboot unless its name is there.
        dir.sync().map_err(io::Error::other)?;
        Ok(unsettled)
    }
    /// Record durably that the append after `committed` is undecided. The
    /// pending record still stands, so a torn mark is never the only evidence.
    pub(super) fn mark(&self, committed: u64) -> io::Result<()> {
        let mark = serde_json::to_vec(&Mark {
            inode: self.inode,
            committed,
            boot: self.boot.as_str().to_owned(),
        })?;
        self.file.write_all_at(&mark, 0)?;
        self.file.set_len(mark.len() as u64)?;
        self.file.sync_all()
    }
    /// Acknowledge the append. An error means it was not. `false` means it was,
    /// but a reboot may bring the mark back, so the writer must stop here.
    pub(super) fn acknowledge(&self) -> io::Result<bool> {
        self.file.set_len(0)?;
        Ok(crate::fault_point!(CaptureAcknowledgeSync)
            .and_then(|()| self.file.sync_all())
            .is_ok())
    }
}

/// The undecided append of this log, for a caller that found no pending record.
pub(super) fn undecided(
    dir: &DirFd,
    log: &FileName,
    identity: FileIdentity,
) -> io::Result<Option<Undecided>> {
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
    if bytes.is_empty() {
        return Ok(None);
    }
    let mark: Mark = serde_json::from_slice(&bytes)?;
    if mark.inode != identity.inode {
        return Ok(None);
    }
    let unacknowledged = boot_identity()
        .verified()
        .is_some_and(|boot| boot.compare_recorded(&mark.boot) == BootComparison::Same);
    Ok(Some(Undecided {
        committed: mark.committed,
        unacknowledged,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_mark_proves_its_append_unacknowledged_only_on_its_own_boot() {
        let home = effigy_test_support::short_tempdir("us-").unwrap();
        let dir = DirFd::open(home.path()).unwrap();
        let log = FileName::new("app.log").unwrap();
        let identity = FileIdentity {
            device: 1,
            inode: 2,
        };
        assert_eq!(undecided(&dir, &log, identity).unwrap(), None);
        let mut unsettled = Unsettled::open(&dir, &log, identity).unwrap();
        unsettled.mark(7).unwrap();
        let found = |unacknowledged| {
            Some(Undecided {
                committed: 7,
                unacknowledged,
            })
        };
        assert_eq!(undecided(&dir, &log, identity).unwrap(), found(true));
        let other = FileIdentity {
            device: 1,
            inode: 3,
        };
        assert_eq!(undecided(&dir, &log, other).unwrap(), None);
        assert!(unsettled.acknowledge().unwrap());
        assert_eq!(undecided(&dir, &log, identity).unwrap(), None);
        // After a reboot the same mark proves nothing, but still bounds.
        unsettled.boot = serde_json::from_str("\"aaaaaaaa-0000-4000-8000-000000000000\"").unwrap();
        unsettled.mark(7).unwrap();
        assert_eq!(undecided(&dir, &log, identity).unwrap(), found(false));
        std::fs::write(
            home.path()
                .join(hidden(&log, "unsettled").unwrap().as_str()),
            b"{torn",
        )
        .unwrap();
        assert!(undecided(&dir, &log, identity).is_err());
    }
}
