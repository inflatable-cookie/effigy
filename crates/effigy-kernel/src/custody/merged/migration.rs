//! The canonical host log's admission. The caller holds the admitted
//! host-process gate, so no predecessor can still own this path. A log without
//! this writer's provenance is never read, renamed or overwritten: the writer
//! refuses and leaves it for its operator to move aside once. An append that
//! writer left unfinished is settled here, before the next writer opens.
use crate::fs::{self, DirFd, FileName, Trust};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::Path;

use super::atomic::publish;
pub use super::atomic::FileIdentity;
use super::unsettled::Unsettled;
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Provenance {
    version: u8,
    owner: [u8; 32],
    canonical: FileIdentity,
    committed: u64,
    /// Files that keep recovered bytes the log itself has not named yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    retained: Vec<RetainedBytes>,
}
/// Repeated crashes before the log can name its retained files stay inside the
/// provenance record's own size bound; the newest are kept.
const RETAINED_MAX: usize = 16;
/// A condition a plain restart meets again, as opposed to a busy lock or a
/// failed syscall. [`refusal`] turns it into its operator's sentence.
#[derive(Debug)]
struct Refusal(String);
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "host log admission refused: {}; retain the named data and repair the ownership/identity condition before restarting", self.0)
    }
}
impl std::error::Error for Refusal {}
fn refused(reason: impl Into<String>) -> io::Error {
    io::Error::other(Refusal(reason.into()))
}
/// The operator's sentence for a refused admission: the log, every private
/// record beside it and the one step that clears it. `None` for an error that
/// may pass by itself.
pub(super) fn refusal(path: &Path, error: &io::Error) -> Option<String> {
    let Refusal(reason) = error.get_ref()?.downcast_ref()?;
    let mut sentence = format!("host log `{}` cannot be used: {reason}", path.display());
    let records = records(path);
    if records.is_empty() {
        sentence.push_str("; restarting unchanged fails the same way");
        return Some(sentence);
    }
    let shown = records
        .iter()
        .take(RECORDS_SHOWN)
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    sentence.push_str(&format!("; its records in the same directory: {shown}"));
    if let Some(more) = records.len().checked_sub(RECORDS_SHOWN).filter(|n| *n > 0) {
        sentence.push_str(&format!(" and {more} more"));
    }
    sentence.push_str("; restarting unchanged fails the same way: move the log and all of these records aside together, keep them, then start again with a fresh log");
    Some(sentence)
}
/// Records one refusal names, so the sentence fits a relayed event.
const RECORDS_SHOWN: usize = 8;
const ENTRIES_MAX: usize = 4096;
fn records(path: &Path) -> Vec<String> {
    let found = || -> io::Result<Vec<String>> {
        let (dir, name, _, _) = names(path)?;
        let prefix = hidden(&name, "")?;
        let mut records: Vec<_> = dir
            .list(ENTRIES_MAX)
            .map_err(io)?
            .into_iter()
            .filter_map(|entry| entry.into_string().ok())
            .filter(|entry| entry.starts_with(prefix.as_str()))
            .collect();
        records.sort_unstable();
        Ok(records)
    };
    found().unwrap_or_default()
}
fn io(error: impl std::fmt::Display) -> io::Error {
    std::io::Error::other(error.to_string())
}
pub(super) fn names(path: &Path) -> io::Result<(DirFd, FileName, FileName, FileName)> {
    let parent = path.parent().ok_or_else(|| refused("log parent missing"))?;
    let name = FileName::new(
        path.file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| refused("invalid log name"))?,
    )
    .map_err(io)?;
    let (stage, ready) = (hidden(&name, "stage")?, hidden(&name, "ready")?);
    Ok((
        DirFd::walk(parent, Trust::Operator).map_err(io)?,
        name,
        stage,
        ready,
    ))
}
/// A private record this writer keeps beside the public log.
pub(super) fn hidden(name: &FileName, record: &str) -> io::Result<FileName> {
    let hash = crate::id::Digest::of(name.as_str().as_bytes())
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    FileName::new(&format!(".{hash}.host-log-{record}")).map_err(io)
}
fn record<T: serde::de::DeserializeOwned>(dir: &DirFd, name: &FileName) -> io::Result<Option<T>> {
    Ok(record_identity(dir, name)?.map(|(value, _)| value))
}
fn record_identity<T: serde::de::DeserializeOwned>(
    dir: &DirFd,
    name: &FileName,
) -> io::Result<Option<(T, FileIdentity)>> {
    let Some((file, stat)) = dir
        .open_file(name, libc::O_RDONLY, None, Trust::Private)
        .map_err(io)?
    else {
        return Ok(None);
    };
    if stat.st_size < 0 || stat.st_size > 4096 {
        return Err(refused("unbounded provenance record"));
    }
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes)
        .map(|value| Some((value, FileIdentity::of(&stat))))
        .map_err(|_| refused("invalid provenance record"))
}
fn opened(dir: &DirFd, name: &FileName, trust: Trust) -> io::Result<Option<(File, libc::stat)>> {
    let result = dir
        .open_file(name, libc::O_RDWR | libc::O_APPEND, None, trust)
        .map_err(io)?;
    if result.as_ref().is_some_and(|(_, stat)| stat.st_nlink != 1) {
        return Err(refused("linked log"));
    }
    Ok(result)
}
fn dir_device(dir: &DirFd) -> io::Result<u64> {
    Ok(FileIdentity::of(&fs::fstat(dir.raw())?).device)
}
/// A persisted identity survives a reboot's device renumbering only when its
/// inode still names the live file and that file remains on the verified
/// parent directory's current filesystem.
fn same_persisted_identity(
    dir: &DirFd,
    persisted: FileIdentity,
    live: &libc::stat,
) -> io::Result<bool> {
    let live = FileIdentity::of(live);
    Ok(persisted.inode == live.inode && live.device == dir_device(dir)?)
}
fn trusted(dir: &DirFd, name: &FileName, proof: &Provenance) -> io::Result<File> {
    let (file, stat) =
        opened(dir, name, Trust::Private)?.ok_or_else(|| refused("canonical log missing"))?;
    if proof.version != 2 || !same_persisted_identity(dir, proof.canonical, &stat)? {
        return Err(refused("canonical log identity changed"));
    }
    Ok(file)
}

#[cfg(test)]
pub(super) fn open(path: &Path) -> io::Result<File> {
    let (dir, name, _, ready) = names(path)?;
    let proof = record::<Provenance>(&dir, &ready)?.ok_or_else(|| {
        refused("no durable canonical provenance; restart through the host-process owner")
    })?;
    trusted(&dir, &name, &proof)
}

/// An append its dead writer never finished, as the next admission settled it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveredAppend {
    /// Where the log ends again: the boundary readers already enforced.
    pub committed: u64,
    /// Every file holding bytes past that boundary which the log has not named
    /// yet, also from a recovery that was itself interrupted. Empty when the
    /// append had written nothing.
    pub retained: Vec<RetainedBytes>,
}
/// A private file beside the log that keeps bytes no reader was shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedBytes {
    pub name: String,
    pub bytes: u64,
}
/// An admitted canonical log, positioned at its committed extent.
#[derive(Debug)]
pub(super) struct Admitted {
    pub(super) file: File,
    pub(super) recovered: Option<RecoveredAppend>,
}

/// Settle the append `pending` describes. The caller proves its writer dead by
/// holding the owner gate, and holds the log's exclusive lock.
///
/// The bytes past the boundary are copied and synced, and the ready record
/// names their file, before the log is cut back. The pending record goes last:
/// until then readers stay at the same boundary, and an interruption here
/// simply recovers again. This writer acknowledges nothing until its pending
/// record is durably gone, so moving that window loses no acknowledged output.
/// An older writer's record cannot prove that about a published extent.
fn recover_append(
    dir: &DirFd,
    ready: &FileName,
    file: &File,
    (mut proof, record): (Provenance, FileIdentity),
    pending: &super::atomic::Pending,
    nonce: &str,
) -> io::Result<RecoveredAppend> {
    let boundary = pending.committed;
    let length = file.metadata()?.len();
    if boundary > proof.committed || length < proof.committed {
        return Err(refused(format!(
            "an interrupted append is pending at byte {boundary}, but the log holds {length} bytes and records {} committed, so committed output is missing",
            proof.committed
        )));
    }
    if proof.committed > boundary && !pending.proves_unacknowledged() {
        return Err(refused(format!(
            "an older Effigy left a pending append at byte {boundary} after recording {} committed, and whether that output was acknowledged is unknown",
            proof.committed
        )));
    }
    if length > boundary {
        let name = ready
            .with_suffix(&format!(".unacknowledged.{nonce}"))
            .map_err(io)?;
        retain_suffix(dir, &name, file, boundary, length)?;
        proof.retained.push(RetainedBytes {
            name: name.as_str().to_owned(),
            bytes: length - boundary,
        });
        let excess = proof.retained.len().saturating_sub(RETAINED_MAX);
        proof.retained.drain(..excess);
        proof.committed = boundary;
        proof.canonical = FileIdentity::of(&fs::fstat(file.as_raw_fd())?);
        publish(dir, ready, &proof, nonce, Some(record))?;
    }
    crate::fault_point!(CaptureRecoveryTruncate)?;
    file.set_len(boundary)?;
    file.sync_all()?;
    if !super::atomic::finish_append(dir, ready)? {
        return Err(io::Error::other("its removal could not be synced"));
    }
    Ok(RecoveredAppend {
        committed: boundary,
        retained: proof.retained,
    })
}
fn retain_suffix(dir: &DirFd, name: &FileName, log: &File, from: u64, to: u64) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    let (mut copy, _) = dir
        .open_file(
            name,
            libc::O_WRONLY | libc::O_EXCL,
            Some(0o600),
            Trust::Private,
        )
        .map_err(io)?
        .ok_or_else(|| io::Error::other("retained append creation missing"))?;
    let written = (|| {
        fs::fchmod(&copy, 0o600)?;
        let mut log = log;
        log.seek(SeekFrom::Start(from))?;
        if std::io::copy(&mut log.take(to - from), &mut copy)? != to - from {
            return Err(io::Error::other("the log changed while it was retained"));
        }
        copy.sync_all()?;
        dir.sync().map_err(io)
    })();
    if written.is_err() {
        // This call created the partial copy; the log still holds every byte.
        let _ = dir.remove(name, false);
    }
    written
}

/// Admit this writer's canonical log, or refuse and leave any other content
/// untouched. `nonce` names this admission's own private files.
pub(super) fn prepare(path: &Path, owner: [u8; 32], nonce: &str) -> io::Result<Admitted> {
    let (dir, name, stage, ready) = names(path)?;
    if let Some((proof, record)) = record_identity::<Provenance>(&dir, &ready)? {
        if proof.owner != owner {
            return Err(refused("canonical provenance belongs to another owner"));
        }
        // A crash between its ready record and its rename leaves the bound
        // stage private; publishing it is the only recovery this needs.
        if dir.entry(&name).map_err(io)?.is_none() {
            if let Some((_, stat)) = opened(&dir, &stage, Trust::Private)? {
                if same_persisted_identity(&dir, proof.canonical, &stat)? && stat.st_size == 0 {
                    super::atomic::rename(
                        &dir,
                        &stage,
                        &dir,
                        &name,
                        super::atomic::Rename::Exclusive,
                    )?;
                    dir.sync().map_err(io)?;
                }
            }
        }
        let file = trusted(&dir, &name, &proof)?;
        let live_identity = FileIdentity::of(&fs::fstat(file.as_raw_fd())?);
        let _lock = super::atomic::FileLock::exclusive(trusted(&dir, &name, &proof)?)?;
        if super::atomic::pending_extent(&dir, &ready, live_identity).is_ok_and(|at| at.is_none()) {
            let undecided = super::unsettled::undecided(&dir, &name, live_identity)
                .map_err(|error| {
                    refused(format!("its unsettled append mark is unusable ({error})"))
                })?
                .filter(|mark| mark.committed < proof.committed);
            if let Some(mark) = undecided {
                if !mark.unacknowledged {
                    return Err(refused(format!(
                        "the host stopped while output from byte {} to {} was being settled, and whether it was acknowledged is unknown",
                        mark.committed, proof.committed
                    )));
                }
                // Give it a pending record first, so recovery can itself be
                // interrupted, even by a reboot.
                super::atomic::begin_append(
                    &dir,
                    &ready,
                    live_identity,
                    mark.committed,
                    super::atomic::PENDING_UNACKNOWLEDGED,
                )
                .map_err(|error| {
                    refused(format!(
                        "its unsettled append could not be recovered ({error}), and no output was discarded"
                    ))
                })?;
            }
        }
        let pending = super::atomic::pending_append(&dir, &ready, live_identity)
            .map_err(|error| refused(format!("its pending append record is unusable ({error})")))?;
        if let Some(pending) = pending {
            let recovered =
                recover_append(&dir, &ready, &file, (proof, record), &pending, nonce).map_err(
                    |error| match error.get_ref() {
                        Some(inner) if inner.is::<Refusal>() => error,
                        _ => refused(format!(
                            "its interrupted append could not be recovered ({error}), and no output was discarded"
                        )),
                    },
                )?;
            return Ok(Admitted {
                file,
                recovered: Some(recovered),
            });
        }
        if file.metadata()?.len() != proof.committed {
            return Err(refused("canonical log has a torn or unacknowledged suffix and no pending append explains it"));
        }
        file.sync_all()?;
        dir.sync().map_err(io)?;
        // An earlier start recovered these but never got to name them.
        let recovered = (!proof.retained.is_empty()).then_some(RecoveredAppend {
            committed: proof.committed,
            retained: proof.retained,
        });
        return Ok(Admitted { file, recovered });
    }
    // No provenance: whatever holds this name came from another writer. It is
    // never served as canonical and never removed automatically.
    if dir.entry(&name).map_err(io)?.is_some() {
        return Err(refused(
            "the log at this path was written by an older Effigy; move it aside once and restart, because untrusted old content is never served",
        ));
    }
    if dir.entry(&stage).map_err(io)?.is_some() {
        return Err(refused("an earlier first start was interrupted"));
    }
    let (file, stat) = dir
        .open_file(
            &stage,
            libc::O_RDWR | libc::O_APPEND | libc::O_EXCL,
            Some(0o600),
            Trust::Private,
        )
        .map_err(io)?
        .ok_or_else(|| refused("canonical stage creation missing"))?;
    fs::fchmod(&file, 0o600)?;
    file.sync_all()?;
    let canonical = FileIdentity::of(&stat);
    publish(
        &dir,
        &ready,
        &Provenance {
            version: 2,
            owner,
            canonical,
            committed: 0,
            retained: Vec::new(),
        },
        nonce,
        None,
    )?;
    super::atomic::rename(&dir, &stage, &dir, &name, super::atomic::Rename::Exclusive)?;
    if dir
        .entry(&name)
        .map_err(io)?
        .map(|stat| FileIdentity::of(&stat))
        != Some(canonical)
    {
        dir.sync().map_err(io)?;
        return Err(refused(
            "published canonical inode changed; no ready provenance granted",
        ));
    }
    dir.sync().map_err(io)?;
    Ok(Admitted {
        file,
        recovered: None,
    })
}

/// Durable extent publication. This is writer commit metadata, never terminal
/// parser state or replay/checkpoint machinery. Readers must clamp to it.
#[derive(Debug)]
pub(super) struct Commit {
    dir: DirFd,
    ready: FileName,
    name: FileName,
    proof: Provenance,
    record_identity: FileIdentity,
    unsettled: Unsettled,
}
impl Commit {
    pub(super) fn lock(&self) -> io::Result<super::atomic::FileLock> {
        super::atomic::FileLock::exclusive(trusted(&self.dir, &self.name, &self.proof)?)
    }
    pub(super) fn open(path: &Path, file: &File) -> io::Result<Self> {
        let (dir, name, _, ready) = names(path)?;
        let (mut proof, record_identity) = record_identity::<Provenance>(&dir, &ready)?
            .ok_or_else(|| refused("ready provenance missing"))?;
        let live_stat = fs::fstat(file.as_raw_fd())?;
        if proof.version != 2
            || !same_persisted_identity(&dir, proof.canonical, &live_stat)?
            || file.metadata()?.len() != proof.committed
        {
            return Err(refused(
                "canonical extent or identity changed; producer refused",
            ));
        }
        proof.canonical.device = FileIdentity::of(&live_stat).device;
        let unsettled = Unsettled::open(&dir, &name, proof.canonical)?;
        Ok(Self {
            dir,
            ready,
            name,
            proof,
            record_identity,
            unsettled,
        })
    }
    pub(super) fn extent(&self) -> u64 {
        self.proof.committed
    }
    pub(super) fn begin(&self) -> io::Result<()> {
        self.begin_at(self.proof.committed)
    }
    fn begin_at(&self, committed: u64) -> io::Result<()> {
        super::atomic::begin_append(
            &self.dir,
            &self.ready,
            self.proof.canonical,
            committed,
            super::atomic::PENDING_UNACKNOWLEDGED,
        )
    }
    /// Publish `extent`, or fail with readers still at the previous one.
    ///
    /// Every durable step leaves evidence that the append is undecided until
    /// the last one acknowledges it; see [`super::unsettled`]. A failed append
    /// is therefore never taken for a committed one, on this boot or a later
    /// one, and nothing has to be put back. `false` acknowledges the append but
    /// stops the writer, because a reboot may make it look undecided again.
    pub(super) fn publish(&mut self, extent: u64) -> io::Result<bool> {
        if self
            .dir
            .entry(&self.name)
            .map_err(io)?
            .map(|stat| FileIdentity::of(&stat))
            != Some(self.proof.canonical)
        {
            return Err(refused("canonical inode changed before commit"));
        }
        let mut proof = self.proof.clone();
        proof.committed = extent;
        self.record_identity = publish(
            &self.dir,
            &self.ready,
            &proof,
            "commit",
            Some(self.record_identity),
        )?;
        let previous = std::mem::replace(&mut self.proof, proof).committed;
        crate::fault_point!(CaptureCommitAfterPublish)?;
        self.unsettled.mark(previous)?;
        let removed = super::atomic::finish_append(&self.dir, &self.ready);
        if !matches!(removed, Ok(true)) {
            // The mark already covers this. The record would let the next boot
            // recover by itself instead of refusing, so keep it if possible.
            let _ = self.begin_at(previous);
            removed?;
            return Err(io::Error::other(
                "the removal of the pending append record could not be synced",
            ));
        }
        self.unsettled.acknowledge()
    }
    /// Forget the retained files once the log durably names them.
    pub(super) fn retained_named(&mut self) -> io::Result<()> {
        if self.proof.retained.is_empty() {
            return Ok(());
        }
        let mut proof = self.proof.clone();
        proof.retained.clear();
        self.record_identity = publish(
            &self.dir,
            &self.ready,
            &proof,
            "named",
            Some(self.record_identity),
        )?;
        self.proof = proof;
        Ok(())
    }
}

/// Identity and snapshot extent of a canonical file, without exposing a writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlainLog {
    pub identity: FileIdentity,
    pub length: u64,
}
/// A bounded read addressed in canonical file bytes. Cutover is metadata, never
/// a replacement marker inserted into child text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainRead {
    pub log: PlainLog,
    pub from: u64,
    pub bytes: Vec<u8>,
    pub cutover: bool,
}
fn readable(path: &Path) -> io::Result<(DirFd, FileName, File, PlainLog)> {
    let (dir, name, _, ready) = names(path)?;
    let (file, stat) = dir
        .open_file(&name, libc::O_RDONLY, None, Trust::Private)
        .map_err(io)?
        .ok_or_else(|| refused("canonical log missing"))?;
    let _lock = super::atomic::FileLock::shared(&file)?;
    let proof = record::<Provenance>(&dir, &ready)?.ok_or_else(|| {
        refused("log has no canonical provenance yet; reopen after its host owner starts")
    })?;
    if proof.version != 2
        || !same_persisted_identity(&dir, proof.canonical, &stat)?
        || stat.st_nlink != 1
        || stat.st_size < 0
        || (stat.st_size as u64) < proof.committed
    {
        return Err(refused("canonical read identity changed"));
    }
    let live_identity = FileIdentity::of(&stat);
    let bound = match super::atomic::pending_extent(&dir, &ready, live_identity)? {
        Some(pending) => Some(pending),
        None => super::unsettled::undecided(&dir, &name, live_identity)?.map(|mark| mark.committed),
    };
    let committed = bound.map_or(proof.committed, |bound| bound.min(proof.committed));
    let log = PlainLog {
        identity: live_identity,
        length: committed,
    };
    Ok((dir, name, file, log))
}
pub(super) fn identity(path: &Path) -> io::Result<PlainLog> {
    readable(path).map(|(_, _, _, log)| log)
}
pub(super) fn read(
    path: &Path,
    expected: Option<FileIdentity>,
    offset: u64,
    max: usize,
) -> io::Result<PlainRead> {
    use std::io::{Seek, SeekFrom};
    let (dir, name, mut file, log) = readable(path)?;
    let cutover = expected.is_some_and(|id| id != log.identity)
        || (expected.is_none() && offset != 0)
        || offset > log.length;
    let from = if cutover { 0 } else { offset };
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take((log.length - from).min(max.min(64 * 1024) as u64))
        .read_to_end(&mut bytes)?;
    // Hold incomplete scalars instead of lossily constructing a secret. This
    // validates framing; it never strips or interprets terminal controls.
    match std::str::from_utf8(&bytes) {
        Ok(text) if text.chars().any(|ch| ch.is_control() && ch != '\n') => {
            return Err(refused("canonical log contains controls"))
        }
        Ok(_) => {}
        Err(error) if error.error_len().is_none() => {
            bytes.truncate(error.valid_up_to());
            if std::str::from_utf8(&bytes)
                .map_err(io)?
                .chars()
                .any(|ch| ch.is_control() && ch != '\n')
            {
                return Err(refused("canonical log contains controls"));
            }
        }
        Err(_) => {
            return Err(refused(
                "canonical log contains invalid text; no bytes were exposed",
            ))
        }
    }
    if dir
        .entry(&name)
        .map_err(io)?
        .map(|stat| FileIdentity::of(&stat))
        != Some(log.identity)
    {
        return Err(refused(
            "log was replaced during read; reopen at offset zero",
        ));
    }
    Ok(PlainRead {
        log,
        from,
        bytes,
        cutover,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    fn write_committed(path: &Path, file: &mut File, bytes: &[u8]) {
        let mut commit = Commit::open(path, file).unwrap();
        let _lock = commit.lock().unwrap();
        let next = commit.extent() + bytes.len() as u64;
        commit.begin().unwrap();
        file.write_all(bytes).unwrap();
        file.sync_all().unwrap();
        assert!(commit.publish(next).unwrap());
    }
    #[test]
    fn a_log_without_this_writers_provenance_is_refused_and_kept() {
        let home = effigy_test_support::short_tempdir("lm-").unwrap();
        let path = home.path().join("app.log");
        let raw = b"\x1b[31mlegacy-secret-457\x1b[0m\n";
        effigy_test_support::write_private(&path, raw).unwrap();
        let old = std::fs::metadata(&path).unwrap();
        let error = prepare(&path, [3; 32], "legacy").unwrap_err().to_string();
        assert!(error.contains("move it aside"), "{error}");
        // The bytes, their inode and their mode are untouched, and no reader
        // can serve them as canonical.
        let now = std::fs::metadata(&path).unwrap();
        assert_eq!((now.ino(), now.mode() & 0o777), (old.ino(), 0o600));
        assert_eq!(std::fs::read(&path).unwrap(), raw);
        assert!(open(&path).is_err() && identity(&path).is_err());
        // Once the operator moves it aside the same path admits a canonical
        // log, and a second start reopens that one.
        std::fs::rename(&path, home.path().join("legacy-app.log")).unwrap();
        let mut canonical = prepare(&path, [3; 32], "fresh").unwrap().file;
        write_committed(&path, &mut canonical, b"safe\n");
        assert_eq!(std::fs::read(&path).unwrap(), b"safe\n");
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        let again = prepare(&path, [3; 32], "restart").unwrap().file;
        assert_eq!(
            again.metadata().unwrap().ino(),
            canonical.metadata().unwrap().ino()
        );
    }
    #[test]
    fn a_private_stage_left_by_a_crash_is_published_by_the_next_start() {
        let home = effigy_test_support::short_tempdir("ls-").unwrap();
        let path = home.path().join("app.log");
        // Simulate the crash by writing the ready record and stage by hand,
        // exactly as `prepare` does before its rename.
        let (dir, name, stage, ready) = names(&path).unwrap();
        let (file, stat) = dir
            .open_file(
                &stage,
                libc::O_RDWR | libc::O_APPEND | libc::O_EXCL,
                Some(0o600),
                Trust::Private,
            )
            .unwrap()
            .unwrap();
        file.sync_all().unwrap();
        let canonical = FileIdentity::of(&stat);
        publish(
            &dir,
            &ready,
            &Provenance {
                version: 2,
                owner: [3; 32],
                canonical,
                committed: 0,
                retained: Vec::new(),
            },
            "crash",
            None,
        )
        .unwrap();
        assert!(dir.entry(&name).unwrap().is_none());
        drop(file);
        let mut recovered = prepare(&path, [3; 32], "restart").unwrap().file;
        let recovered_stat = crate::fs::fstat(recovered.as_raw_fd()).unwrap();
        assert_eq!(FileIdentity::of(&recovered_stat), canonical);
        write_committed(&path, &mut recovered, b"safe\n");
        assert_eq!(std::fs::read(&path).unwrap(), b"safe\n");
    }
    fn rewrite_ready_identity(path: &Path, canonical: FileIdentity) {
        let (dir, _, _, ready) = names(path).unwrap();
        let (mut proof, record_identity) = record_identity::<Provenance>(&dir, &ready)
            .unwrap()
            .unwrap();
        proof.canonical = canonical;
        publish(&dir, &ready, &proof, "reboot", Some(record_identity)).unwrap();
    }
    fn live_identity(path: &Path) -> FileIdentity {
        FileIdentity::of(&fs::fstat(File::open(path).unwrap().as_raw_fd()).unwrap())
    }
    #[test]
    fn reboot_renumbered_device_is_admitted_and_refreshed_on_commit() {
        let home = effigy_test_support::short_tempdir("lb-").unwrap();
        let path = home.path().join("app.log");
        let mut writer = prepare(&path, [3; 32], "first").unwrap().file;
        write_committed(&path, &mut writer, b"before\n");
        drop(writer);
        let live = live_identity(&path);
        let old = FileIdentity {
            device: live.device.wrapping_add(1),
            inode: live.inode,
        };
        assert_ne!(old.device, live.device);
        rewrite_ready_identity(&path, old);
        let (dir, _, _, ready) = names(&path).unwrap();
        assert_eq!(
            record::<Provenance>(&dir, &ready)
                .unwrap()
                .unwrap()
                .canonical,
            old
        );
        let mut writer = prepare(&path, [3; 32], "restart").unwrap().file;
        let commit = Commit::open(&path, &writer).unwrap();
        assert_eq!(commit.proof.canonical, live);
        drop(commit);
        write_committed(&path, &mut writer, b"after\n");
        let refreshed = record::<Provenance>(&dir, &ready).unwrap().unwrap();
        assert_eq!(refreshed.canonical, live);
        assert_eq!(refreshed.committed, 13);
        let result = read(&path, Some(live), 0, 4096).unwrap();
        assert_eq!(result.log.identity, live);
        assert_eq!(result.bytes, b"before\nafter\n");
        assert!(!result.cutover);
    }
    #[test]
    fn persisted_inode_change_is_still_refused() {
        let home = effigy_test_support::short_tempdir("li-").unwrap();
        let path = home.path().join("app.log");
        let mut writer = prepare(&path, [3; 32], "first").unwrap().file;
        write_committed(&path, &mut writer, b"before\n");
        drop(writer);
        let live = live_identity(&path);
        let wrong = FileIdentity {
            device: live.device,
            inode: live.inode.wrapping_add(1),
        };
        assert_ne!(wrong.inode, live.inode);
        rewrite_ready_identity(&path, wrong);
        let error = prepare(&path, [3; 32], "restart").unwrap_err().to_string();
        assert!(error.contains("canonical log identity changed"), "{error}");
        assert!(read(&path, None, 0, 4096).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"before\n");
    }
    /// A log whose writer committed `before\n`, then left `suffix` behind a
    /// pending record from another boot, where the device had another number.
    fn interrupted_before_reboot(path: &Path, suffix: &[u8]) -> (DirFd, FileName) {
        let mut writer = prepare(path, [3; 32], "first").unwrap().file;
        write_committed(path, &mut writer, b"before\n");
        let live = live_identity(path);
        let old = FileIdentity {
            device: live.device.wrapping_add(1),
            inode: live.inode,
        };
        rewrite_ready_identity(path, old);
        let (dir, _, _, ready) = names(path).unwrap();
        super::super::atomic::begin_append(
            &dir,
            &ready,
            old,
            7,
            super::super::atomic::PENDING_UNACKNOWLEDGED,
        )
        .unwrap();
        writer.write_all(suffix).unwrap();
        (dir, ready)
    }
    #[test]
    fn pre_reboot_pending_append_is_recovered_at_its_committed_extent() {
        for suffix in [&b"never acknowledged\n"[..], b"\xc3", b""] {
            let home = effigy_test_support::short_tempdir("lp-").unwrap();
            let path = home.path().join("app.log");
            let (dir, ready) = interrupted_before_reboot(&path, suffix);
            let live = live_identity(&path);
            // Readers hold the boundary before the restart as well as after it.
            assert_eq!(read(&path, None, 0, 4096).unwrap().bytes, b"before\n");
            let admitted = prepare(&path, [3; 32], "restart").unwrap();
            let recovered = admitted.recovered.unwrap();
            assert_eq!(recovered.committed, 7);
            match recovered.retained.first() {
                Some(retained) => {
                    assert_eq!(retained.bytes, suffix.len() as u64);
                    let kept = home.path().join(&retained.name);
                    assert_eq!(std::fs::read(&kept).unwrap(), suffix);
                    assert_eq!(std::fs::metadata(&kept).unwrap().mode() & 0o777, 0o600);
                }
                None => assert!(suffix.is_empty()),
            }
            assert_eq!(
                super::super::atomic::pending_extent(&dir, &ready, live).unwrap(),
                None
            );
            // The same inode continues, so a follower keeps its offset.
            let mut writer = admitted.file;
            write_committed(&path, &mut writer, b"after\n");
            let next = read(&path, Some(live), 7, 4096).unwrap();
            assert!(!next.cutover);
            assert_eq!(next.bytes, b"after\n");
            // Until the log names a retained file, every start reports it.
            let again = prepare(&path, [3; 32], "again").unwrap();
            assert_eq!(
                again.recovered.map(|again| again.retained),
                (!suffix.is_empty()).then_some(recovered.retained)
            );
            let mut commit = Commit::open(&path, &again.file).unwrap();
            commit.retained_named().unwrap();
            assert!(prepare(&path, [3; 32], "named")
                .unwrap()
                .recovered
                .is_none());
        }
    }
    /// An older writer acknowledged a commit even when its pending record's
    /// removal was not synced, so its record proves nothing about that extent.
    #[test]
    fn an_older_writers_published_extent_is_never_cut_back() {
        let home = effigy_test_support::short_tempdir("lo-").unwrap();
        let path = home.path().join("app.log");
        let mut writer = prepare(&path, [3; 32], "first").unwrap().file;
        write_committed(&path, &mut writer, b"before\n");
        write_committed(&path, &mut writer, b"delivered\n");
        let (dir, _, _, ready) = names(&path).unwrap();
        super::super::atomic::begin_append(
            &dir,
            &ready,
            live_identity(&path),
            7,
            super::super::atomic::PENDING,
        )
        .unwrap();
        let error = prepare(&path, [3; 32], "restart").unwrap_err();
        let reason = refusal(&path, &error).unwrap();
        assert!(reason.contains("whether that output was acknowledged is unknown"));
        assert_eq!(std::fs::read(&path).unwrap(), b"before\ndelivered\n");
    }
    #[test]
    fn a_held_log_lock_leaves_a_pending_append_untouched() {
        let home = effigy_test_support::short_tempdir("ll-").unwrap();
        let path = home.path().join("app.log");
        let (dir, ready) = interrupted_before_reboot(&path, b"in flight\n");
        let _writer =
            super::super::atomic::FileLock::exclusive(File::open(&path).unwrap()).unwrap();
        let error = prepare(&path, [3; 32], "restart").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        // A busy lock can clear by itself, so it is not a refusal.
        assert!(refusal(&path, &error).is_none());
        assert_eq!(std::fs::read(&path).unwrap(), b"before\nin flight\n");
        assert_eq!(
            super::super::atomic::pending_extent(&dir, &ready, live_identity(&path)).unwrap(),
            Some(7)
        );
    }
    #[test]
    fn an_unrecoverable_append_names_the_log_and_every_record_to_move() {
        for damage in ["pending record", "committed bytes"] {
            let home = effigy_test_support::short_tempdir("ln-").unwrap();
            let path = home.path().join("app.log");
            let (_, ready) = interrupted_before_reboot(&path, b"suffix\n");
            let pending = format!("{}.pending", ready.as_str());
            if damage == "pending record" {
                std::fs::write(home.path().join(&pending), b"{torn").unwrap();
            } else {
                File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_len(3)
                    .unwrap();
            }
            let log = std::fs::read(&path).unwrap();
            let error = prepare(&path, [3; 32], "restart").unwrap_err();
            let reason = refusal(&path, &error).unwrap();
            for named in [path.to_str().unwrap(), ready.as_str(), &pending] {
                assert!(reason.contains(&format!("`{named}`")), "{reason}");
            }
            assert!(reason.contains("fails the same way"), "{reason}");
            assert_eq!(std::fs::read(&path).unwrap(), log);
            // The step it names works.
            let aside = home.path().join("aside");
            std::fs::create_dir(&aside).unwrap();
            for name in ["app.log", ready.as_str(), &pending] {
                std::fs::rename(home.path().join(name), aside.join(name)).unwrap();
            }
            assert!(prepare(&path, [3; 32], "fresh").is_ok());
        }
    }
    #[test]
    fn direct_reader_resets_on_new_inode_even_when_new_file_is_larger() {
        let home = effigy_test_support::short_tempdir("lr-").unwrap();
        let path = home.path().join("app.log");
        effigy_test_support::write_private(&path, b"\x1b[31mlegacy-secret\n").unwrap();
        let old = std::fs::metadata(&path).unwrap();
        let old_identity = FileIdentity {
            device: old.dev(),
            inode: old.ino(),
        };
        assert!(read(&path, Some(old_identity), old.len(), 64 * 1024).is_err());
        std::fs::rename(&path, home.path().join("moved-aside")).unwrap();
        let mut writer = prepare(&path, [3; 32], "cutover").unwrap().file;
        let safe = "safe output\n".repeat(100);
        write_committed(&path, &mut writer, safe.as_bytes());
        let result = read(&path, Some(old_identity), old.len(), 64 * 1024).unwrap();
        assert!(result.cutover);
        assert_eq!(result.from, 0);
        assert_eq!(result.bytes, safe.as_bytes());
        let next = read(
            &path,
            Some(result.log.identity),
            result.bytes.len() as u64,
            64 * 1024,
        )
        .unwrap();
        assert!(!next.cutover);
        assert!(next.bytes.is_empty());
    }

    #[test]
    fn cutover_refuses_symlinks_directories_and_linked_operator_data() {
        for kind in 0..3 {
            let home = effigy_test_support::short_tempdir("lr-").unwrap();
            let path = home.path().join("app.log");
            let other = home.path().join("operator-data");
            effigy_test_support::write_private(&other, b"retain all operator bytes").unwrap();
            match kind {
                0 => std::os::unix::fs::symlink(&other, &path).unwrap(),
                1 => std::fs::create_dir(&path).unwrap(),
                _ => std::fs::hard_link(&other, &path).unwrap(),
            }
            assert!(prepare(&path, [3; 32], "refusal").is_err());
            assert!(identity(&path).is_err());
            assert_eq!(std::fs::read(&other).unwrap(), b"retain all operator bytes");
        }
    }
    #[test]
    fn replacement_and_foreign_owner_are_left_untouched() {
        let home = effigy_test_support::short_tempdir("lm-").unwrap();
        let path = home.path().join("app.log");
        let file = prepare(&path, [3; 32], "first").unwrap().file;
        drop(file);
        assert!(prepare(&path, [4; 32], "other").is_err());
        let replacement = home.path().join("replacement");
        effigy_test_support::write_private(&replacement, b"operator data").unwrap();
        std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(prepare(&path, [3; 32], "retry").is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"operator data");
    }
    // Overrides the expected owner through `crate::fault`, which exists only with
    // `fault-injection`; ordinary builds keep the rest of the migration tests.
    #[cfg(feature = "fault-injection")]
    #[test]
    fn unowned_log_is_refused_without_changing_operator_data() {
        struct RestoreUid;
        impl Drop for RestoreUid {
            fn drop(&mut self) {
                crate::fault::set_operator_uid(None);
            }
        }
        let home = effigy_test_support::short_tempdir("lu-").unwrap();
        let path = home.path().join("app.log");
        effigy_test_support::write_private(&path, b"operator data").unwrap();
        let (dir, name, _, _) = names(&path).unwrap();
        let owner = std::fs::metadata(&path).unwrap().uid();
        let _restore = RestoreUid;
        // The existing strict fake changes the expected owner only on this
        // thread. No host UID, real file owner or other test is changed.
        crate::fault::set_operator_uid(Some(owner.wrapping_add(1)));
        assert!(opened(&dir, &name, Trust::Operator)
            .unwrap_err()
            .to_string()
            .contains("wrong owner"));
        assert!(prepare(&path, [3; 32], "unowned").is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"operator data");
    }
}
