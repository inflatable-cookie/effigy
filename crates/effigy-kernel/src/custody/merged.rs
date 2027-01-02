//! Private, redacted host-process logs.
//!
//! Each supervisor run starts a fresh 0600 file at the process's log path and
//! rotates the previous run's redacted file beside it so history across one
//! restart stays readable. Any unrecognized file at the path (such as a raw log
//! written by an older version) is set aside without deleting it and is never
//! shown by Effigy readers.
mod styles;

use crate::fs::{self, DirFd, FileName, Trust};
use effigy_core::terminal_text::StyledSpan;
use serde::{Deserialize, Serialize};
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static STAGING: AtomicU64 = AtomicU64::new(0);
const MARKER_MAX: u64 = 256;
const MARKER_VERSION: u8 = 1;

/// Device and inode identity of an opened log file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

impl FileIdentity {
    // libc device/inode widths differ across supported Unix targets.
    #[allow(clippy::unnecessary_cast)]
    pub(crate) fn of(stat: &libc::stat) -> Self {
        Self {
            device: stat.st_dev as u64,
            inode: stat.st_ino as u64,
        }
    }
}

/// Identity and current byte length of a verified redacted host log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlainLog {
    pub identity: FileIdentity,
    pub length: u64,
}

/// A bounded read addressed in log bytes. Cutover is metadata indicating the
/// file was replaced or got shorter and reading restarted from byte zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainRead {
    pub log: PlainLog,
    pub from: u64,
    pub bytes: Vec<u8>,
    pub cutover: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u8,
    inode: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<u64>,
}

/// A private, redacted host log. Child bytes can only enter through
/// `CanonicalOutput`'s sanitize/redact pipeline; this type exposes no raw
/// public write API. A failed append poisons this destination.
#[derive(Debug)]
pub struct MergedLog {
    file: File,
    failed: bool,
    written: u64,
    styles: styles::Styles,
}

impl MergedLog {
    /// Start a fresh private log file under a newly admitted host-process run.
    ///
    /// If `path` holds the previous run's redacted log, it is rotated to
    /// [`previous_path`](Self::previous_path) so one restart of history stays
    /// readable. If `path` holds an unrecognized file (such as an older
    /// version's raw log), it is set aside without deleting it and never shown.
    pub fn prepare(run: &mut crate::run::Run<'_>, path: &Path) -> Result<Self, super::SpawnError> {
        run.verify_custody()?;
        if run.fence().resource.kind() != crate::id::ResourceKind::HostProcess
            || run.phase()? != crate::run::Phase::Admitted
        {
            return Err(super::SpawnError::Refused(
                "host log admission needs a newly admitted host-process owner with all predecessors settled".into(),
            ));
        }
        Self::prepare_inner(path, &run.id().to_string()).map_err(super::SpawnError::Io)
    }

    #[cfg(test)]
    pub(super) fn prepare_test(path: &Path) -> io::Result<Self> {
        Self::prepare_inner(path, "test")
    }

    fn prepare_inner(path: &Path, nonce: &str) -> io::Result<Self> {
        let (dir, name) = open_parent(path)?;
        let marker_name = hidden(&name, "marker")?;
        let existing_marker = read_marker(&dir, &marker_name);
        let mut previous_inode = None;

        if let Some(stat) = dir.entry(&name).map_err(io_err)? {
            let file_type = stat.st_mode & libc::S_IFMT;
            if file_type != libc::S_IFREG {
                return Err(io::Error::other("host log path is not a regular file"));
            }
            let stat_inode = FileIdentity::of(&stat).inode;
            let is_previous_redacted =
                stat.st_nlink == 1 && existing_marker.is_some_and(|m| m.inode == stat_inode);
            if is_previous_redacted {
                let prev_name = previous_name(&name)?;
                if rename_replace(&dir, &name, &prev_name).is_ok() {
                    previous_inode = Some(stat_inode);
                } else {
                    set_aside(&dir, &name, nonce)?;
                }
            } else {
                set_aside(&dir, &name, nonce)?;
            }
        }

        let seq = STAGING.fetch_add(1, Ordering::Relaxed);
        let stage = hidden(&name, &format!("new.{nonce}.{}.{seq}", std::process::id()))?;
        let (file, stat) = dir
            .open_file(
                &stage,
                libc::O_RDWR | libc::O_APPEND | libc::O_EXCL,
                Some(0o600),
                Trust::Private,
            )
            .map_err(io_err)?
            .ok_or_else(|| io::Error::other("host log creation missing"))?;
        if let Err(error) =
            fs::fchmod(&file, 0o600).and_then(|()| rename_exclusive(&dir, &stage, &name))
        {
            let _ = dir.remove(&stage, false);
            return Err(error);
        }

        let inode = FileIdentity::of(&stat).inode;
        write_marker(
            &dir,
            &marker_name,
            &Marker {
                version: MARKER_VERSION,
                inode,
                previous: previous_inode,
            },
            nonce,
        )?;

        Ok(Self {
            styles: styles::Styles::open(path, &file)?,
            file,
            failed: false,
            written: 0,
        })
    }

    /// The sibling path where the previous run's redacted log is kept.
    pub fn previous_path(path: &Path) -> Option<PathBuf> {
        let name = FileName::new(path.file_name()?.to_str()?).ok()?;
        let prev = previous_name(&name).ok()?;
        Some(path.with_file_name(prev.as_str()))
    }

    /// Read-only identity and current length of a verified redacted host log.
    pub fn identity(path: &Path) -> io::Result<PlainLog> {
        let (_, _, _, log) = open_verified(path, false)?;
        Ok(log)
    }

    /// Read a bounded plain slice of the current redacted host log.
    ///
    /// Readers use the file's length, hold back an incomplete trailing UTF-8
    /// character, and reset to byte zero if the file is replaced or gets shorter.
    pub fn read_plain(
        path: &Path,
        expected: Option<FileIdentity>,
        offset: u64,
        max: usize,
    ) -> io::Result<PlainRead> {
        let (dir, name, file, log) = open_verified(path, false)?;
        read_opened(&dir, &name, file, log, expected, offset, max)
    }

    /// Read a bounded plain slice of the previous run's redacted host log.
    pub fn read_previous(
        path: &Path,
        expected: Option<FileIdentity>,
        offset: u64,
        max: usize,
    ) -> io::Result<PlainRead> {
        let (dir, name, file, log) = open_verified(path, true)?;
        read_opened(&dir, &name, file, log, expected, offset, max)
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

    /// Byte offset after the last successful append.
    pub fn committed_offset(&self) -> u64 {
        self.written
    }

    /// Append already sanitized and redacted text, plain, beside its styles.
    pub(super) fn append_styled(&mut self, spans: &[StyledSpan]) -> io::Result<()> {
        let text: String = spans.iter().map(|span| span.text.as_str()).collect();
        if !self.failed {
            self.styles.record(self.written, spans);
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
        // Poison first: a partial write or disk-full error must not be retried
        // as though nothing was written.
        self.failed = true;
        for part in bytes.chunks(4096) {
            crate::fault_point!(CaptureWrite)?;
            self.file.write_all(part)?;
        }
        self.written = self
            .written
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("host log length overflow"))?;
        self.failed = false;
        Ok(())
    }

    pub(super) fn incomplete(&self) -> bool {
        self.failed
    }
}

fn io_err(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

pub(super) fn open_parent(path: &Path) -> io::Result<(DirFd, FileName)> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("log parent missing"))?;
    let name = FileName::new(
        path.file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("invalid log name"))?,
    )
    .map_err(io_err)?;
    Ok((DirFd::walk(parent, Trust::Operator).map_err(io_err)?, name))
}

pub(super) fn hidden(name: &FileName, record: &str) -> io::Result<FileName> {
    let hash = crate::id::Digest::of(name.as_str().as_bytes())
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    FileName::new(&format!(".{hash}.host-log-{record}")).map_err(io_err)
}

fn previous_name(name: &FileName) -> io::Result<FileName> {
    let previous = match name.as_str().strip_suffix(".log") {
        Some(stem) if !stem.is_empty() => format!("{stem}.previous.log"),
        _ => format!("{}.previous", name.as_str()),
    };
    FileName::new(&previous).map_err(io_err)
}

fn read_marker(dir: &DirFd, name: &FileName) -> Option<Marker> {
    let (file, stat) = dir
        .open_file(name, libc::O_RDONLY, None, Trust::Private)
        .ok()??;
    if stat.st_nlink != 1 || stat.st_size < 0 || stat.st_size as u64 > MARKER_MAX {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MARKER_MAX + 1).read_to_end(&mut bytes).ok()?;
    let marker: Marker = serde_json::from_slice(&bytes).ok()?;
    (marker.version == MARKER_VERSION).then_some(marker)
}

fn write_marker(dir: &DirFd, name: &FileName, marker: &Marker, nonce: &str) -> io::Result<()> {
    let seq = STAGING.fetch_add(1, Ordering::Relaxed);
    let stage = name
        .with_suffix(&format!(".{nonce}.{}.{seq}", std::process::id()))
        .map_err(io_err)?;
    let (mut file, _) = dir
        .open_file(
            &stage,
            libc::O_WRONLY | libc::O_EXCL,
            Some(0o600),
            Trust::Private,
        )
        .map_err(io_err)?
        .ok_or_else(|| io::Error::other("host log marker creation missing"))?;
    let bytes = serde_json::to_vec(marker).map_err(io_err)?;
    let result = fs::fchmod(&file, 0o600)
        .and_then(|()| file.write_all(&bytes))
        .and_then(|()| rename_replace(dir, &stage, name));
    if result.is_err() {
        let _ = dir.remove(&stage, false);
    }
    result
}

fn set_aside(dir: &DirFd, name: &FileName, nonce: &str) -> io::Result<()> {
    for attempt in 0u32..1024 {
        let candidate = if attempt == 0 {
            format!("{}.legacy.{nonce}", name.as_str())
        } else {
            format!("{}.legacy.{nonce}.{attempt}", name.as_str())
        };
        let target = FileName::new(&candidate).map_err(io_err)?;
        match rename_exclusive(dir, name, &target) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(
        "could not find a free set-aside name for legacy host log",
    ))
}

fn open_verified(path: &Path, previous: bool) -> io::Result<(DirFd, FileName, File, PlainLog)> {
    let (dir, current_name) = open_parent(path)?;
    let marker = read_marker(&dir, &hidden(&current_name, "marker")?)
        .ok_or_else(|| io::Error::other("host log has no verified redacted marker"))?;
    let (target_name, expected_inode) = if previous {
        let prev_inode = marker
            .previous
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no previous host log"))?;
        (previous_name(&current_name)?, prev_inode)
    } else {
        (current_name, marker.inode)
    };
    let (file, stat) = dir
        .open_file(&target_name, libc::O_RDONLY, None, Trust::Private)
        .map_err(io_err)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "host log missing"))?;
    let live = FileIdentity::of(&stat);
    if stat.st_nlink != 1 || stat.st_size < 0 || live.inode != expected_inode {
        return Err(io::Error::other("host log identity does not match marker"));
    }
    let log = PlainLog {
        identity: live,
        length: stat.st_size as u64,
    };
    Ok((dir, target_name, file, log))
}

fn read_opened(
    dir: &DirFd,
    name: &FileName,
    mut file: File,
    log: PlainLog,
    expected: Option<FileIdentity>,
    offset: u64,
    max: usize,
) -> io::Result<PlainRead> {
    let cutover = expected.is_some_and(|id| id != log.identity)
        || (expected.is_none() && offset != 0)
        || offset > log.length;
    let from = if cutover { 0 } else { offset };
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take((log.length - from).min(max.min(64 * 1024) as u64))
        .read_to_end(&mut bytes)?;
    // Hold back an incomplete trailing UTF-8 scalar instead of emitting
    // replacement characters or exposing invalid bytes.
    match std::str::from_utf8(&bytes) {
        Ok(text) if text.chars().any(|ch| ch.is_control() && ch != '\n') => {
            return Err(io::Error::other("host log contains control characters"));
        }
        Ok(_) => {}
        Err(error) if error.error_len().is_none() => {
            bytes.truncate(error.valid_up_to());
            if std::str::from_utf8(&bytes)
                .map_err(io_err)?
                .chars()
                .any(|ch| ch.is_control() && ch != '\n')
            {
                return Err(io::Error::other("host log contains control characters"));
            }
        }
        Err(_) => {
            return Err(io::Error::other(
                "host log contains invalid text; no bytes were exposed",
            ));
        }
    }
    if dir
        .entry(name)
        .map_err(io_err)?
        .map(|stat| FileIdentity::of(&stat))
        != Some(log.identity)
    {
        return Err(io::Error::other(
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

fn rename_exclusive(dir: &DirFd, from: &FileName, to: &FileName) -> io::Result<()> {
    let from = CString::new(from.as_str()).map_err(io_err)?;
    let to = CString::new(to.as_str()).map_err(io_err)?;
    // SAFETY: `dir` retains a live directory descriptor; `from` and `to` own
    // initialized, NUL-terminated relative file names with no interior NUL.
    // Neither flag follows final symlinks or overwrites an existing entry.
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renameatx_np(
            dir.raw(),
            from.as_ptr(),
            dir.raw(),
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    // SAFETY: `dir` retains a live directory descriptor; `from` and `to` own
    // initialized, NUL-terminated relative file names with no interior NUL.
    // `RENAME_NOREPLACE` does not follow final symlinks or overwrite `to`.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            dir.raw(),
            from.as_ptr(),
            dir.raw(),
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn rename_replace(dir: &DirFd, from: &FileName, to: &FileName) -> io::Result<()> {
    let from = CString::new(from.as_str()).map_err(io_err)?;
    let to = CString::new(to.as_str()).map_err(io_err)?;
    // SAFETY: `dir` retains a live directory descriptor; `from` and `to` own
    // initialized, NUL-terminated relative file names with no interior NUL.
    // `renameat` does not follow final symlinks.
    let result = unsafe { libc::renameat(dir.raw(), from.as_ptr(), dir.raw(), to.as_ptr()) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn fresh_file_per_run_rotates_previous_and_keeps_it_readable() {
        let home = effigy_test_support::short_tempdir("ml-").unwrap();
        let path = home.path().join("host.log");

        let mut first = MergedLog::prepare_test(&path).unwrap();
        let first_id = MergedLog::identity(&path).unwrap().identity;
        first.append(b"run one\n").unwrap();
        assert_eq!(first.committed_offset(), 8);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        drop(first);

        let mut second = MergedLog::prepare_test(&path).unwrap();
        let second_id = MergedLog::identity(&path).unwrap().identity;
        assert_ne!(first_id.inode, second_id.inode);
        second.append(b"run two\n").unwrap();

        // Readers tracking the first identity cut over to byte zero of the new file.
        let read = MergedLog::read_plain(&path, Some(first_id), 8, 4096).unwrap();
        assert!(read.cutover);
        assert_eq!(read.from, 0);
        assert_eq!(read.bytes, b"run two\n");

        // The previous run's file stays readable beside the current log.
        let prev_path = MergedLog::previous_path(&path).unwrap();
        assert_eq!(std::fs::read(&prev_path).unwrap(), b"run one\n");
        let prev = MergedLog::read_previous(&path, None, 0, 4096).unwrap();
        assert_eq!(prev.bytes, b"run one\n");
    }

    #[test]
    fn older_raw_log_is_set_aside_never_shown_and_never_deleted() {
        let home = effigy_test_support::short_tempdir("ml-").unwrap();
        let path = home.path().join("app.log");
        let raw = b"\x1b[31mlegacy-secret-457\x1b[0m\n";
        effigy_test_support::write_private(&path, raw).unwrap();
        let old_ino = std::fs::metadata(&path).unwrap().ino();

        // No reader shows an unmarked log.
        assert!(MergedLog::identity(&path).is_err());
        assert!(MergedLog::read_plain(&path, None, 0, 4096).is_err());

        // Starting sets it aside without deleting it and opens a fresh 0600 file.
        let mut log = MergedLog::prepare_test(&path).unwrap();
        log.append(b"safe\n").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"safe\n");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_ne!(std::fs::metadata(&path).unwrap().ino(), old_ino);

        let set_aside = std::fs::read_dir(home.path())
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("app.log.legacy.")
            })
            .expect("legacy log set aside");
        assert_eq!(std::fs::read(set_aside.path()).unwrap(), raw);
        assert_eq!(std::fs::metadata(set_aside.path()).unwrap().ino(), old_ino);

        // Previous log is not the set-aside raw log.
        assert!(MergedLog::read_previous(&path, None, 0, 4096).is_err());
    }

    #[test]
    fn damaged_or_half_written_log_never_blocks_start_and_holds_back_partial_utf8() {
        let home = effigy_test_support::short_tempdir("ml-").unwrap();
        let path = home.path().join("app.log");

        // Half-written UTF-8 character at EOF.
        let mut log = MergedLog::prepare_test(&path).unwrap();
        log.append(b"ok ").unwrap();
        // Simulate a writer killed mid-multibyte character by writing only the leading byte of 'é'.
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(&[0xc3])
            .unwrap();
        let read = MergedLog::read_plain(&path, None, 0, 4096).unwrap();
        assert_eq!(read.bytes, b"ok ");
        drop(log);

        // Next start succeeds without blocking, and previous read still holds back the torn byte.
        let mut next = MergedLog::prepare_test(&path).unwrap();
        next.append(b"fresh\n").unwrap();
        assert_eq!(
            MergedLog::read_plain(&path, None, 0, 4096).unwrap().bytes,
            b"fresh\n"
        );
        assert_eq!(
            MergedLog::read_previous(&path, None, 0, 4096)
                .unwrap()
                .bytes,
            b"ok "
        );
        drop(next);

        // A corrupt marker file never blocks the next start either.
        let (_, name) = open_parent(&path).unwrap();
        let marker = home.path().join(hidden(&name, "marker").unwrap().as_str());
        std::fs::write(&marker, b"{corrupt").unwrap();
        assert!(MergedLog::read_plain(&path, None, 0, 4096).is_err());
        let mut recovered = MergedLog::prepare_test(&path).unwrap();
        recovered.append(b"after-corrupt-marker\n").unwrap();
        assert_eq!(
            MergedLog::read_plain(&path, None, 0, 4096).unwrap().bytes,
            b"after-corrupt-marker\n"
        );
    }

    #[test]
    fn reader_resets_when_file_gets_shorter() {
        let home = effigy_test_support::short_tempdir("ml-").unwrap();
        let path = home.path().join("app.log");
        let mut log = MergedLog::prepare_test(&path).unwrap();
        log.append(b"long line of output\n").unwrap();
        let first = MergedLog::read_plain(&path, None, 0, 4096).unwrap();
        assert_eq!(first.bytes.len(), 20);

        // Truncate the file externally so it becomes shorter than the reader's offset.
        std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap()
            .write_all(b"short\n")
            .unwrap();
        let second = MergedLog::read_plain(&path, Some(first.log.identity), 20, 4096).unwrap();
        assert!(second.cutover);
        assert_eq!(second.from, 0);
        assert_eq!(second.bytes, b"short\n");
    }

    #[test]
    fn failed_append_poisons_destination_and_rejects_symlinks() {
        let home = effigy_test_support::short_tempdir("ml-").unwrap();
        let path = home.path().join("host.log");
        let mut log = MergedLog::prepare_test(&path).unwrap();
        log.append(b"old\n").unwrap();
        log.file = File::open(&path).unwrap(); // deterministic EBADF writer
        assert!(log.append(b"unwritten\n").is_err());
        assert_eq!(log.committed_offset(), 4);
        assert!(log.incomplete());
        log.file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        assert!(log.append(b"must not retry\n").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"old\n");

        let link = home.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(MergedLog::prepare_test(&link).is_err());
        assert!(MergedLog::read_plain(&link, None, 0, 4096).is_err());
        assert!(MergedLog::prepare_test(home.path()).is_err());
    }
}
