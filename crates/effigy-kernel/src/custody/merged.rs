//! The append destination installed before a captured child is released.
pub(crate) mod atomic;
mod migration;
mod styles;
mod unsettled;
use effigy_core::terminal_text::StyledSpan;
pub use migration::{FileIdentity, PlainLog, PlainRead, RecoveredAppend, RetainedBytes};
use std::fs::File;
#[cfg(test)]
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::Path;

/// A canonical host log. Child bytes can only enter through `ProcessCore`'s
/// sanitize/redact pipeline; this type deliberately exposes no raw write API.
/// A failed append poisons this destination, including after a partial write.
#[derive(Debug)]
pub struct MergedLog {
    file: File,
    failed: bool,
    committed: u64,
    commit: migration::Commit,
    styles: styles::Styles,
    recovered: Option<RecoveredAppend>,
}

impl MergedLog {
    #[cfg(test)]
    const TEST_OWNER: [u8; 32] = [7; 32];

    /// Admit the canonical log under a newly admitted host owner. Run
    /// admission proves predecessor settlement and retains the owner gate. A
    /// path holding another writer's bytes is refused, never converted. That
    /// same proof makes an append left unfinished here a dead writer's, so it
    /// is recovered; see [`recovered`](Self::recovered). `SpawnError::Refused`
    /// is a condition that restarting unchanged cannot clear.
    pub fn prepare(run: &mut crate::run::Run<'_>, path: &Path) -> Result<Self, super::SpawnError> {
        run.verify_custody()?;
        if run.fence().resource.kind() != crate::id::ResourceKind::HostProcess
            || run.phase()? != crate::run::Phase::Admitted
        {
            return Err(super::SpawnError::Refused("canonical host log admission needs a newly admitted host-process owner with all predecessors settled".into()));
        }
        let owner = crate::id::Digest::of(
            &serde_json::to_vec(&run.fence().resource).map_err(io::Error::other)?,
        )
        .0;
        let ticket = run.intend(crate::run::EffectSpec {
            target: run.fence().clone(),
            kind: "host-log-cutover".into(),
            payload: serde_json::json!({"version":1,"path_digest":crate::id::Digest::of(path.as_os_str().as_encoded_bytes())}),
            settlement: crate::run::Settlement::Retain,
            required: false,
        })?;
        let admitted = migration::prepare(path, owner, &run.id().to_string()).map_err(|error| {
            match migration::refusal(path, &error) {
                Some(reason) => super::SpawnError::Refused(reason),
                None => super::SpawnError::Io(error),
            }
        })?;
        let log = Self::from_file(path, admitted)?;
        let identity = Self::identity(path)?;
        run.applied(
            &ticket,
            match &log.recovered {
                None => serde_json::json!({"version":1,"canonical":identity.identity}),
                Some(recovered) => serde_json::json!({
                    "version": 1,
                    "canonical": identity.identity,
                    "recovered": {
                        "committed": recovered.committed,
                        "retained": recovered.retained,
                    },
                }),
            },
        )?;
        Ok(log)
    }

    /// Open only a previously published canonical identity, never a legacy file.
    #[cfg(test)]
    fn open(path: &Path) -> io::Result<Self> {
        let admitted = migration::Admitted {
            file: migration::open(path)?,
            recovered: None,
        };
        Self::from_file(path, admitted)
    }

    fn from_file(path: &Path, admitted: migration::Admitted) -> io::Result<Self> {
        let migration::Admitted { file, recovered } = admitted;
        let commit = migration::Commit::open(path, &file)?;
        let committed = commit.extent();
        Ok(Self {
            styles: styles::Styles::open(path, &file, committed)?,
            file,
            failed: false,
            committed,
            commit,
            recovered,
        })
    }

    /// A test's own log never inherits another writer's file: a conversion is
    /// refused in production, so the fixture moves it aside the same way.
    #[cfg(test)]
    pub(super) fn prepare_test(path: &Path) -> io::Result<Self> {
        if path.exists() {
            std::fs::rename(path, path.with_extension("test-legacy"))?;
        }
        Self::from_file(path, migration::prepare(path, Self::TEST_OWNER, "test")?)
    }

    /// The unfinished append this admission recovered from a dead writer. The
    /// caller's first append must name its retained files: that append is what
    /// stops later admissions from reporting them again.
    pub fn recovered(&self) -> Option<&RecoveredAppend> {
        self.recovered.as_ref()
    }

    /// Read-only canonical provenance and snapshot extent.
    /// Returns `WouldBlock` during writer commit; polling fronts retry rather
    /// than blocking their UI or bypassing the durable boundary.
    pub fn identity(path: &Path) -> io::Result<PlainLog> {
        migration::identity(path)
    }

    /// Read an identity-addressed plain slice. Unknown/replaced identities reset
    /// the byte offset with a typed cutover event; legacy bytes are refused.
    /// Returns `WouldBlock` during writer commit. One-shot callers may retry
    /// within their own deadline, without reading an unacknowledged suffix.
    pub fn read_plain(
        path: &Path,
        expected: Option<FileIdentity>,
        offset: u64,
        max: usize,
    ) -> io::Result<PlainRead> {
        migration::read(path, expected, offset, max)
    }

    /// [`read_plain`](Self::read_plain), with the same text split into the
    /// styles its writer recorded after redaction. The spans concatenate to
    /// exactly the plain bytes; missing or doubtful styles leave them unstyled.
    pub fn read_styled(
        path: &Path,
        expected: Option<FileIdentity>,
        offset: u64,
        max: usize,
    ) -> io::Result<(PlainRead, Vec<StyledSpan>)> {
        let read = Self::read_plain(path, expected, offset, max)?;
        let text = std::str::from_utf8(&read.bytes).map_err(io::Error::other)?;
        let spans = styles::spans(path, read.log.identity.inode, read.from, text);
        Ok((read, spans))
    }

    /// Absolute plain-text offset after the last successful durable append.
    /// A failed write can leave an unacknowledged partial suffix on disk.
    pub fn committed_offset(&self) -> u64 {
        self.committed
    }

    /// Commit already sanitized and redacted text, plain, beside its styles.
    pub(super) fn append_styled(&mut self, spans: &[StyledSpan]) -> io::Result<()> {
        let text: String = spans.iter().map(|span| span.text.as_str()).collect();
        if !self.failed {
            self.styles.record(self.committed, spans);
        }
        self.append(text.as_bytes())
    }

    pub(super) fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("merged capture destination failed"));
        }
        if bytes.is_empty() {
            return Ok(());
        }
        // Poison first: neither partial writes nor sync failures may be retried
        // as though they had written nothing, duplicating a follower's bytes.
        self.failed = true;
        let _lock = self.commit.lock()?;
        if self.file.metadata()?.len() != self.committed {
            return Err(io::Error::other(
                "canonical length changed outside its committed writer",
            ));
        }
        self.commit.begin()?;
        for part in bytes.chunks(4096) {
            crate::fault_point!(CaptureWrite)?;
            self.file.write_all(part)?;
        }
        crate::fault_point!(CaptureSync)?;
        self.file.sync_data()?;
        let next = self
            .committed
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("canonical extent overflow"))?;
        if self.file.metadata()?.len() != next {
            return Err(io::Error::other("canonical length changed during append"));
        }
        let settled = self.commit.publish(next)?;
        self.committed = next;
        // The owner's first text names what this admission recovered. If that
        // cannot be recorded, these bytes stand and the next start repeats it.
        self.failed = self.commit.retained_named().is_err() || !settled;
        Ok(())
    }
    pub(super) fn incomplete(&self) -> bool {
        self.failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_preserves_existing_follower_offsets() {
        let home = effigy_test_support::short_tempdir("ml-").unwrap();
        let path = home.path().join("host.log");
        effigy_test_support::write_private(&path, b"old\n").unwrap();
        let mut log = MergedLog::prepare_test(&path).unwrap();
        assert_eq!(log.committed_offset(), 0);
        log.append(b"next\n").unwrap();
        assert_eq!(log.committed_offset(), 5);
        assert_eq!(std::fs::read(&path).unwrap(), b"next\n");
        drop(log);
        let mut restarted = MergedLog::open(&path).unwrap();
        restarted.append(b"restart\n").unwrap();
        assert_eq!(restarted.committed_offset(), 13);
        assert_eq!(std::fs::read(&path).unwrap(), b"next\nrestart\n");
    }

    #[test]
    fn failed_append_does_not_acknowledge_and_poison_is_sticky() {
        let home = effigy_test_support::short_tempdir("ml-").unwrap();
        let path = home.path().join("host.log");
        effigy_test_support::write_private(&path, b"old\n").unwrap();
        let mut log = MergedLog::prepare_test(&path).unwrap();
        log.append(b"old\n").unwrap();
        log.file = File::open(&path).unwrap(); // a deterministic EBADF writer
        assert!(log.append(b"unwritten\n").is_err());
        assert_eq!(log.committed_offset(), 4);
        log.file = OpenOptions::new().append(true).open(&path).unwrap();
        assert!(log.append(b"must not retry\n").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old\n");
    }

    #[test]
    fn rejects_symlinks_and_non_regular_destinations() {
        let home = effigy_test_support::short_tempdir("ml-").unwrap();
        let path = home.path().join("host.log");
        let link = home.path().join("link");
        effigy_test_support::write_private(&path, b"old\n").unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(MergedLog::open(&link).is_err());
        assert!(MergedLog::open(home.path()).is_err());
    }
    #[cfg(feature = "fault-injection")]
    #[test]
    fn readers_and_restarts_exclude_valid_and_torn_unacknowledged_suffixes() {
        use crate::fault::{self, Fault, Point};
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                fault::hook(None);
                fault::arm(None);
            }
        }
        for point in [
            Point::CaptureSync,
            Point::CaptureCommitAfterPublish,
            Point::CapturePendingRemoval,
        ] {
            let home = effigy_test_support::short_tempdir("mc-").unwrap();
            let path = home.path().join("app.log");
            let mut log = MergedLog::prepare_test(&path).unwrap();
            log.append(b"before\n").unwrap();
            let probe = path.clone();
            let seen = std::rc::Rc::new(std::cell::Cell::new(false));
            let observed = seen.clone();
            let _reset = Reset;
            fault::hook(Some(Box::new(move |at| {
                if at == Point::CaptureSync {
                    observed.set(true);
                    // This read is deliberately between write_all and failed
                    // sync. A concurrent writer may refuse the read; it may never
                    // expose the unacknowledged suffix.
                    if let Ok(read) = MergedLog::read_plain(&probe, None, 0, 4096) {
                        assert_eq!(read.bytes, b"before\n");
                    }
                }
            })));
            fault::arm_point(point, Fault::Enospc);
            assert!(log.append(b"valid but unacknowledged\n").is_err());
            assert!(seen.get() && fault::fired());
            fault::hook(None);
            fault::arm(None);
            assert_eq!(log.committed_offset(), 7);
            assert_eq!(
                MergedLog::read_plain(&path, None, 0, 4096).unwrap().bytes,
                b"before\n"
            );
            assert_eq!(
                std::fs::read(&path).unwrap(),
                b"before\nvalid but unacknowledged\n"
            );
            drop(log);
            restart_recovers(&path, b"before\n", b"valid but unacknowledged\n");
        }
        let home = effigy_test_support::short_tempdir("mt-").unwrap();
        let path = home.path().join("app.log");
        let mut log = MergedLog::prepare_test(&path).unwrap();
        let mut bytes = vec![b'x'; 4095];
        bytes.extend_from_slice("é tail".as_bytes());
        let _reset = Reset;
        fault::arm_nth(Point::CaptureWrite, 1, Fault::Enospc);
        assert!(log.append(&bytes).is_err());
        fault::arm(None);
        let torn = std::fs::read(&path).unwrap();
        assert_eq!(torn.len(), 4096);
        assert!(std::str::from_utf8(&torn).is_err());
        assert!(MergedLog::read_plain(&path, None, 0, 4096)
            .unwrap()
            .bytes
            .is_empty());
        drop(log);
        restart_recovers(&path, b"", &torn);
    }
    /// The next owner starts at the committed extent, the bytes past it stay in
    /// a private file, and its first append follows the committed text.
    #[cfg(feature = "fault-injection")]
    fn restart_recovers(path: &Path, committed: &[u8], unacknowledged: &[u8]) {
        use std::os::unix::fs::PermissionsExt;
        let admitted = migration::prepare(path, MergedLog::TEST_OWNER, "restart").unwrap();
        let mut log = MergedLog::from_file(path, admitted).unwrap();
        let recovered = log.recovered().unwrap().clone();
        assert_eq!(recovered.committed, committed.len() as u64);
        let [retained] = recovered.retained.as_slice() else {
            panic!("one retained file: {recovered:?}");
        };
        let kept = path.with_file_name(&retained.name);
        assert_eq!(retained.bytes, unacknowledged.len() as u64);
        assert_eq!(std::fs::read(&kept).unwrap(), unacknowledged);
        assert_eq!(
            std::fs::metadata(&kept).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read(path).unwrap(), committed);
        log.append(b"after\n").unwrap();
        assert_eq!(
            MergedLog::read_plain(path, None, 0, 4096).unwrap().bytes,
            [committed, b"after\n"].concat()
        );
    }
    /// Recovery that stops part way loses nothing, and the next start finishes.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn an_interrupted_recovery_keeps_every_byte_and_is_finished_by_the_next_start() {
        use crate::fault::{self, Fault, Point};
        for point in [Point::CaptureRecoveryTruncate, Point::CapturePendingRemoval] {
            let home = effigy_test_support::short_tempdir("mr-").unwrap();
            let path = home.path().join("app.log");
            let mut log = MergedLog::prepare_test(&path).unwrap();
            log.append(b"before\n").unwrap();
            // The extent is published but its pending record survives.
            fault::arm_point(Point::CaptureCommitAfterPublish, Fault::Enospc);
            assert!(log.append(b"window\n").is_err());
            drop(log);
            fault::arm_point(point, Fault::Enospc);
            let error = migration::prepare(&path, MergedLog::TEST_OWNER, "first").unwrap_err();
            assert!(fault::fired());
            fault::arm(None);
            let reason = migration::refusal(&path, &error).unwrap();
            assert!(reason.contains("could not be recovered"), "{reason}");
            let kept = reason
                .split('`')
                .find(|name| name.ends_with(".unacknowledged.first"))
                .unwrap();
            assert_eq!(
                std::fs::read(path.with_file_name(kept)).unwrap(),
                b"window\n"
            );
            assert_eq!(
                MergedLog::read_plain(&path, None, 0, 4096).unwrap().bytes,
                b"before\n"
            );
            let admitted = migration::prepare(&path, MergedLog::TEST_OWNER, "second").unwrap();
            let mut log = MergedLog::from_file(&path, admitted).unwrap();
            // The finishing start still knows the file the first one wrote.
            let retained = log.recovered().unwrap().retained.clone();
            assert!(
                retained
                    .iter()
                    .any(|file| file.name == kept && file.bytes == 7),
                "{retained:?}"
            );
            // So does the one after an interrupted attempt to name it.
            fault::arm_point(Point::CaptureSync, Fault::Enospc);
            assert!(log.append(b"named\n").is_err());
            fault::arm(None);
            drop(log);
            let admitted = migration::prepare(&path, MergedLog::TEST_OWNER, "third").unwrap();
            let mut log = MergedLog::from_file(&path, admitted).unwrap();
            let retained = log.recovered().unwrap().retained.clone();
            assert!(
                retained.iter().any(|file| file.name == kept)
                    && retained.iter().any(|file| file.name.ends_with(".third")),
                "{retained:?}"
            );
            log.append(b"after\n").unwrap();
            assert!(!log.incomplete());
            drop(log);
            assert_eq!(std::fs::read(&path).unwrap(), b"before\nafter\n");
            let admitted = migration::prepare(&path, MergedLog::TEST_OWNER, "fourth").unwrap();
            assert!(admitted.recovered.is_none());
        }
    }
    /// A pending record whose removal was not synced can come back after a
    /// crash. The append that could suffer it is therefore never acknowledged
    /// or shown, whether the record then survives or the host reboots.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn an_unsynced_pending_removal_never_acknowledges_what_a_reboot_could_revoke() {
        use crate::fault::{self, Fault, Point};
        let home = effigy_test_support::short_tempdir("mu-").unwrap();
        let path = home.path().join("app.log");
        let mut log = MergedLog::prepare_test(&path).unwrap();
        log.append(b"acknowledged\n").unwrap();
        fault::arm_point(Point::CapturePendingSync, Fault::Enospc);
        let result = log.append(b"uncertain\n");
        let fired = fault::fired();
        fault::arm(None);
        assert!(result.is_err() && fired && log.incomplete());
        assert_eq!(log.committed_offset(), 13);
        assert_eq!(
            MergedLog::read_plain(&path, None, 0, 4096).unwrap().bytes,
            b"acknowledged\n"
        );
        assert!(log.append(b"late").is_err());
        drop(log);
        restart_recovers(&path, b"acknowledged\n", b"uncertain\n");
    }
    /// Fails or kills the writer after its pending record is unlinked, with no
    /// record put back, and proves the append stays invisible until the next
    /// admission retains it. If the host reboots first, the synced mark is all
    /// that says the append is undecided, and admission refuses instead.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn a_pending_removal_that_never_settles_is_bounded_without_restoring_the_record() {
        use crate::fault::{self, Fault, Point};
        use std::os::unix::fs::PermissionsExt;
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                fault::hook(None);
                fault::arm(None);
            }
        }
        for (killed, rebooted) in [(false, false), (true, false), (false, true), (true, true)] {
            let home = effigy_test_support::short_tempdir("mk-").unwrap();
            let path = home.path().join("app.log");
            let mut log = MergedLog::prepare_test(&path).unwrap();
            log.append(b"acknowledged\n").unwrap();
            let directory = home.path().to_owned();
            let mode = move |mode| {
                std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(mode)).unwrap()
            };
            let read_only = mode.clone();
            let _reset = Reset;
            fault::arm_point(Point::CapturePendingSync, Fault::Enospc);
            fault::hook(Some(Box::new(move |at| {
                if at == Point::CapturePendingSync {
                    if killed {
                        // Unwinding runs none of the writer's later steps.
                        std::panic::panic_any("writer killed");
                    }
                    read_only(0o500); // no record can be put back
                }
            })));
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                log.append(b"never settled\n")
            }));
            mode(0o700);
            assert_eq!(result.is_err(), killed);
            assert!(!result.is_ok_and(|append| append.is_ok()));
            fault::hook(None);
            fault::arm(None);
            drop(log);
            assert!(
                !std::fs::read_dir(home.path()).unwrap().any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".pending")),
                "the scenario needs the record to be gone"
            );
            for _ in 0..2 {
                assert_eq!(
                    MergedLog::read_plain(&path, None, 0, 4096).unwrap().bytes,
                    b"acknowledged\n"
                );
            }
            if rebooted {
                mark_from_an_earlier_boot(&path, 13);
                restart_refuses_undecided(
                    &path,
                    b"acknowledged\n",
                    b"acknowledged\nnever settled\n",
                );
            } else {
                restart_recovers(&path, b"acknowledged\n", b"never settled\n");
            }
        }
    }
    /// Replaces the log's mark with one from an earlier boot, as a reboot
    /// leaves it when `committed` was the extent before the undecided append.
    #[cfg(feature = "fault-injection")]
    fn mark_from_an_earlier_boot(path: &Path, committed: u64) {
        let mark = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|entry| entry.to_string_lossy().ends_with(".host-log-unsettled"))
            .unwrap();
        let inode = MergedLog::identity(path).unwrap().identity.inode;
        std::fs::write(
            mark,
            serde_json::to_vec(&serde_json::json!({
                "inode": inode,
                "committed": committed,
                "boot": "aaaaaaaa-0000-4000-8000-000000000000",
            }))
            .unwrap(),
        )
        .unwrap();
    }
    /// The start is refused, readers stay at `shown`, and no byte moves.
    #[cfg(feature = "fault-injection")]
    fn restart_refuses_undecided(path: &Path, shown: &[u8], held: &[u8]) {
        for _ in 0..2 {
            let error =
                migration::prepare(path, MergedLog::TEST_OWNER, "after-reboot").unwrap_err();
            let reason = migration::refusal(path, &error).unwrap();
            assert!(reason.contains("acknowledged is unknown"), "{reason}");
            assert!(reason.contains(".host-log-unsettled`"), "{reason}");
            assert_eq!(
                MergedLog::read_plain(path, None, 0, 4096).unwrap().bytes,
                shown
            );
            assert_eq!(std::fs::read(path).unwrap(), held);
        }
    }
    /// Once acknowledged, an append is never cut out of the log, even if the
    /// clearing of its mark was lost with the host.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn an_acknowledged_append_survives_a_lost_acknowledgement_sync() {
        use crate::fault::{self, Fault, Point};
        for rebooted in [false, true] {
            let home = effigy_test_support::short_tempdir("ma-").unwrap();
            let path = home.path().join("app.log");
            let mut log = MergedLog::prepare_test(&path).unwrap();
            log.append(b"first\n").unwrap();
            fault::arm_point(Point::CaptureAcknowledgeSync, Fault::Enospc);
            let result = log.append(b"second\n");
            let fired = fault::fired();
            fault::arm(None);
            assert!(result.is_ok() && fired && log.incomplete());
            assert_eq!(log.committed_offset(), 13);
            assert_eq!(
                MergedLog::read_plain(&path, None, 0, 4096).unwrap().bytes,
                b"first\nsecond\n"
            );
            assert!(log.append(b"late").is_err());
            drop(log);
            if rebooted {
                mark_from_an_earlier_boot(&path, 6);
                restart_refuses_undecided(&path, b"first\n", b"first\nsecond\n");
            } else {
                let admitted = migration::prepare(&path, MergedLog::TEST_OWNER, "restart").unwrap();
                assert!(admitted.recovered.is_none());
                assert_eq!(std::fs::read(&path).unwrap(), b"first\nsecond\n");
            }
        }
    }
}
