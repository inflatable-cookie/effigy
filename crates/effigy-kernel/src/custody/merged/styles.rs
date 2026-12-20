//! Presentation styles beside a canonical host log, for a front end in another
//! process. The writer records which committed byte ranges carry colour; the
//! text itself stays only in the plain log, after sanitizing and redaction, so
//! this file can hold neither a secret nor a terminal control.
//!
//! It is a disposable hint: it is not synced, it is bounded, and any doubt
//! about it renders plain text. It never fails a capture or a plain read.
use super::migration::{hidden, names};
use crate::fs::{self, DirFd, FileName, Trust};
use effigy_core::terminal_text::style::{Color, Modifier, Style};
use effigy_core::terminal_text::StyledSpan;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::Path;

const MAGIC: &[u8; 8] = b"EFGSTY01";
/// The header and every range are one record, so a record's place is its index.
const RECORD: usize = 24;
/// Older ranges are dropped together at this size; their text stays readable.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
const PAGE: usize = 256;

const NAMED: [Color; 16] = [
    Color::Black,
    Color::Red,
    Color::Green,
    Color::Yellow,
    Color::Blue,
    Color::Magenta,
    Color::Cyan,
    Color::Gray,
    Color::DarkGray,
    Color::LightRed,
    Color::LightGreen,
    Color::LightYellow,
    Color::LightBlue,
    Color::LightMagenta,
    Color::LightCyan,
    Color::White,
];

/// `[kind, a, b, c]`. The terminal's own colour is kind 0, like no colour.
fn pack(color: Option<Color>) -> [u8; 4] {
    match color {
        None | Some(Color::Reset) => [0; 4],
        Some(Color::Indexed(index)) => [2, index, 0, 0],
        Some(Color::Rgb(r, g, b)) => [3, r, g, b],
        Some(named) => NAMED
            .iter()
            .position(|color| *color == named)
            .map_or([0; 4], |index| [1, index as u8, 0, 0]),
    }
}
fn unpack(bytes: [u8; 4]) -> Option<Color> {
    match bytes {
        [1, index, ..] => NAMED.get(usize::from(index)).copied(),
        [2, index, ..] => Some(Color::Indexed(index)),
        [3, r, g, b] => Some(Color::Rgb(r, g, b)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StyledRange {
    start: u64,
    len: u32,
    style: Style,
}
impl StyledRange {
    fn end(&self) -> u64 {
        self.start.saturating_add(u64::from(self.len))
    }
    /// `None` when the style draws nothing a plain line would not.
    fn encode(start: u64, len: usize, style: Style) -> Option<[u8; RECORD]> {
        let (fg, bg) = (pack(style.fg), pack(style.bg));
        let modifiers = style.add_modifier.bits();
        if len == 0 || (fg == [0; 4] && bg == [0; 4] && modifiers == 0) {
            return None;
        }
        let mut record = [0; RECORD];
        record[..8].copy_from_slice(&start.to_le_bytes());
        record[8..12].copy_from_slice(&u32::try_from(len).ok()?.to_le_bytes());
        record[12..16].copy_from_slice(&fg);
        record[16..20].copy_from_slice(&bg);
        record[20..22].copy_from_slice(&modifiers.to_le_bytes());
        Some(record)
    }
    fn decode(record: &[u8]) -> Option<Self> {
        Some(Self {
            start: u64::from_le_bytes(record.get(..8)?.try_into().ok()?),
            len: u32::from_le_bytes(record.get(8..12)?.try_into().ok()?),
            style: Style {
                fg: unpack(record.get(12..16)?.try_into().ok()?),
                bg: unpack(record.get(16..20)?.try_into().ok()?),
                add_modifier: Modifier::from_bits_truncate(u16::from_le_bytes(
                    record.get(20..22)?.try_into().ok()?,
                )),
                ..Style::default()
            },
        })
    }
}

/// The header binds the ranges to the one log inode they describe.
fn header(inode: u64) -> [u8; RECORD] {
    let mut header = [0; RECORD];
    header[..8].copy_from_slice(MAGIC);
    header[8..16].copy_from_slice(&inode.to_le_bytes());
    header
}
fn open(dir: &DirFd, name: &FileName, flags: i32, create: bool) -> io::Result<Option<File>> {
    let opened = dir
        .open_file(name, flags, create.then_some(0o600), Trust::Private)
        .map_err(io::Error::other)?;
    match opened {
        Some((_, stat)) if stat.st_nlink != 1 => Err(io::Error::other("linked style file")),
        opened => Ok(opened.map(|(file, _)| file)),
    }
}
/// The number of ranges held for `inode`, or `None` for any other content.
fn ranges(file: &File, inode: u64) -> io::Result<Option<u64>> {
    let length = file.metadata()?.len();
    if length < RECORD as u64 || !length.is_multiple_of(RECORD as u64) {
        return Ok(None);
    }
    let mut found = [0; RECORD];
    file.read_exact_at(&mut found, 0)?;
    Ok((found == header(inode)).then_some(length / RECORD as u64 - 1))
}
fn range(file: &File, index: u64) -> io::Result<StyledRange> {
    let mut record = [0; RECORD];
    file.read_exact_at(&mut record, (index + 1) * RECORD as u64)?;
    StyledRange::decode(&record).ok_or_else(|| io::Error::other("invalid style range"))
}

/// The canonical log writer's style half. Any failure drops colour for the
/// rest of this writer's life and nothing else.
#[derive(Debug)]
pub(super) struct Styles {
    dir: DirFd,
    name: FileName,
    inode: u64,
    file: Option<File>,
    disabled: bool,
}
impl Styles {
    pub(super) fn open(path: &Path, log: &File, committed: u64) -> io::Result<Self> {
        let (dir, log_name, _, _) = names(path)?;
        let name = hidden(&log_name, "styles")?;
        let inode = super::FileIdentity::of(&fs::fstat(log.as_raw_fd())?).inode;
        let mut styles = Self {
            dir,
            name,
            inode,
            file: None,
            disabled: false,
        };
        styles.disabled = styles.reopen(committed).is_err();
        Ok(styles)
    }
    /// Keep an earlier writer's ranges only when all of them lie inside this
    /// log's committed text; a crash can leave ranges for bytes that never
    /// committed, and later text must not inherit them.
    fn reopen(&mut self, committed: u64) -> io::Result<()> {
        let Some(file) = open(&self.dir, &self.name, libc::O_RDWR | libc::O_APPEND, false)? else {
            return Ok(());
        };
        let usable = match ranges(&file, self.inode)? {
            Some(0) => true,
            Some(count) => range(&file, count - 1)?.end() <= committed,
            None => false,
        };
        self.file = Some(file);
        if !usable {
            self.restart()?;
        }
        Ok(())
    }
    fn restart(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.set_len(0)?;
            file.write_all(&header(self.inode))?;
        }
        Ok(())
    }
    /// Record the styles of text about to be committed at `offset`. Written
    /// first, so a reader that sees the committed text can see its colour.
    pub(super) fn record(&mut self, offset: u64, spans: &[StyledSpan]) {
        if self.disabled {
            return;
        }
        let mut start = offset;
        let mut records = Vec::new();
        for span in spans {
            if let Some(record) = StyledRange::encode(start, span.text.len(), span.style) {
                records.extend_from_slice(&record);
            }
            start = start.saturating_add(span.text.len() as u64);
        }
        if !records.is_empty() {
            self.disabled = self.append(&records).is_err();
        }
    }
    fn append(&mut self, records: &[u8]) -> io::Result<()> {
        if self.file.is_none() {
            let file = open(&self.dir, &self.name, libc::O_RDWR | libc::O_APPEND, true)?
                .ok_or_else(|| io::Error::other("style file creation missing"))?;
            fs::fchmod(&file, 0o600)?;
            self.file = Some(file);
            self.restart()?;
        }
        let file = self
            .file
            .as_ref()
            .ok_or_else(|| io::Error::other("style file missing"))?;
        if file.metadata()?.len().saturating_add(records.len() as u64) > MAX_BYTES {
            self.restart()?;
        }
        match self.file.as_mut() {
            Some(file) => file.write_all(records),
            None => Ok(()),
        }
    }
}

/// The styled ranges that overlap `from..to` of the log with this inode.
fn overlapping(path: &Path, inode: u64, from: u64, to: u64) -> io::Result<Vec<StyledRange>> {
    let (dir, log_name, _, _) = names(path)?;
    let Some(file) = open(&dir, &hidden(&log_name, "styles")?, libc::O_RDONLY, false)? else {
        return Ok(Vec::new());
    };
    let Some(count) = ranges(&file, inode)? else {
        return Ok(Vec::new());
    };
    // Ranges are written in log order, so the first overlap is a binary search.
    let (mut low, mut high) = (0, count);
    while low < high {
        let middle = low + (high - low) / 2;
        if range(&file, middle)?.end() <= from {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    let mut found = Vec::new();
    while low < count {
        let take = (count - low).min(PAGE as u64);
        let mut page = vec![0; take as usize * RECORD];
        file.read_exact_at(&mut page, (low + 1) * RECORD as u64)?;
        for range in page
            .as_chunks::<RECORD>()
            .0
            .iter()
            .filter_map(|record| StyledRange::decode(record))
        {
            if range.start >= to {
                return Ok(found);
            }
            found.push(range);
        }
        low += take;
    }
    Ok(found)
}

/// `text`, read from `from` in the log with this inode, split into its styles.
/// The spans always concatenate to exactly `text`.
pub(super) fn spans(path: &Path, inode: u64, from: u64, text: &str) -> Vec<StyledSpan> {
    if text.is_empty() {
        return Vec::new();
    }
    let to = from.saturating_add(text.len() as u64);
    let found = overlapping(path, inode, from, to).unwrap_or_default();
    let mut spans = Vec::new();
    let mut push = |part: &str, style| {
        if !part.is_empty() {
            spans.push(StyledSpan {
                text: part.to_owned(),
                style,
            });
        }
    };
    let mut done = 0;
    for range in found {
        let start = (range.start.saturating_sub(from) as usize).max(done);
        let end = (range.end().saturating_sub(from) as usize).min(text.len());
        // A range that splits a character or runs backwards is not this log's.
        let (Some(plain), Some(styled)) = (text.get(done..start), text.get(start..end)) else {
            continue;
        };
        push(plain, Style::default());
        push(styled, range.style);
        done = end;
    }
    push(&text[done..], Style::default());
    spans
}

#[cfg(test)]
mod tests {
    use super::super::MergedLog;
    use super::*;
    use std::path::PathBuf;

    fn span(text: &str, style: Style) -> StyledSpan {
        StyledSpan {
            text: text.into(),
            style,
        }
    }
    fn red() -> Style {
        Style::default().fg(Color::Red)
    }
    fn style_file(path: &Path) -> PathBuf {
        let (_, name, _, _) = names(path).unwrap();
        path.with_file_name(hidden(&name, "styles").unwrap().as_str())
    }
    fn read(path: &Path, offset: u64, max: usize) -> Vec<StyledSpan> {
        let (read, spans) = MergedLog::read_styled(path, None, 0, 64 * 1024).unwrap();
        let (from, spans) = if offset == 0 && max >= read.bytes.len() {
            (0, spans)
        } else {
            let (part, spans) =
                MergedLog::read_styled(path, Some(read.log.identity), offset, max).unwrap();
            (part.from, spans)
        };
        assert_eq!(from, offset);
        spans
    }

    #[test]
    fn every_colour_and_modifier_survives_a_record() {
        for color in NAMED
            .into_iter()
            .chain([Color::Indexed(212), Color::Rgb(1, 2, 3)])
        {
            let style = Style::default()
                .fg(color)
                .bg(color)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
            let record = StyledRange::encode(7, 9, style).unwrap();
            assert_eq!(
                StyledRange::decode(&record).unwrap(),
                StyledRange {
                    start: 7,
                    len: 9,
                    style
                }
            );
        }
        // `ESC[39m` names the terminal's own colour, which is plain text.
        let reset = Style::default().fg(Color::Reset);
        assert!(StyledRange::encode(0, 4, reset).is_none());
    }

    #[test]
    fn styled_reads_follow_any_offset_and_survive_a_writer_restart() {
        let home = effigy_test_support::short_tempdir("hs-").unwrap();
        let path = home.path().join("app.log");
        let mut log = MergedLog::prepare_test(&path).unwrap();
        log.append_styled(&[span("plain\n", Style::default())])
            .unwrap();
        assert!(!style_file(&path).exists(), "plain output writes no styles");
        log.append_styled(&[span("née", red()), span(" ok\n", Style::default())])
            .unwrap();
        drop(log);
        let mut log = MergedLog::open(&path).unwrap();
        log.append_styled(&[span("again", red())]).unwrap();

        assert_eq!(
            read(&path, 0, 4096),
            [
                span("plain\n", Style::default()),
                span("née", red()),
                span(" ok\n", Style::default()),
                span("again", red()),
            ]
        );
        // From inside a styled range, and bounded inside the next one.
        assert_eq!(read(&path, 7, 3), [span("ée", red())]);
        assert_eq!(
            read(&path, 10, 6),
            [span(" ok\n", Style::default()), span("ag", red())]
        );
    }

    #[test]
    fn doubtful_styles_render_plain_and_never_stop_the_log() {
        use std::os::unix::fs::PermissionsExt;
        let home = effigy_test_support::short_tempdir("hs-").unwrap();
        let path = home.path().join("app.log");
        let mut log = MergedLog::prepare_test(&path).unwrap();
        log.append_styled(&[span("first\n", red())]).unwrap();
        let styles = style_file(&path);
        assert_eq!(
            std::fs::metadata(&styles).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let plain = [span("first\n", Style::default())];

        // A range that outlived its uncommitted text is dropped on restart.
        let stale = StyledRange::encode(6, 10, red()).unwrap();
        let mut bytes = std::fs::read(&styles).unwrap();
        bytes.extend_from_slice(&stale);
        std::fs::write(&styles, &bytes).unwrap();
        drop(log);
        let mut log = MergedLog::open(&path).unwrap();
        assert_eq!(read(&path, 0, 4096), plain);

        for damaged in [&b"torn"[..], &header(0)[..], &[0xff; RECORD * 3][..]] {
            std::fs::write(&styles, damaged).unwrap();
            assert_eq!(read(&path, 0, 4096), plain);
        }
        // A style file this writer may not use costs colour, not output.
        drop(log);
        std::fs::remove_file(&styles).unwrap();
        std::fs::create_dir(&styles).unwrap();
        log = MergedLog::open(&path).unwrap();
        log.append_styled(&[span("second\n", red())]).unwrap();
        assert!(!log.incomplete());
        assert_eq!(
            MergedLog::read_plain(&path, None, 0, 4096).unwrap().bytes,
            b"first\nsecond\n"
        );
        assert_eq!(
            read(&path, 0, 4096),
            [span("first\nsecond\n", Style::default())]
        );
    }

    #[test]
    fn the_style_file_stays_bounded() {
        let home = effigy_test_support::short_tempdir("hs-").unwrap();
        let path = home.path().join("app.log");
        let mut log = MergedLog::prepare_test(&path).unwrap();
        log.append_styled(&[span("old\n", red())]).unwrap();
        let styles = style_file(&path);
        // Fill the file to its bound with ranges inside the committed text.
        let record = StyledRange::encode(0, 4, red()).unwrap();
        let mut bytes = std::fs::read(&styles).unwrap();
        while bytes.len() as u64 + RECORD as u64 <= MAX_BYTES {
            bytes.extend_from_slice(&record);
        }
        std::fs::write(&styles, bytes).unwrap();
        log.append_styled(&[span("new\n", red())]).unwrap();
        assert_eq!(std::fs::metadata(&styles).unwrap().len(), 2 * RECORD as u64);
        assert_eq!(
            read(&path, 0, 4096),
            [span("old\n", Style::default()), span("new\n", red())]
        );
    }
}
