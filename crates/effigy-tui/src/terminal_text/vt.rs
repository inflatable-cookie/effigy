use std::num::NonZeroU16;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use vt100::{Parser as VtParser, Screen};

use crate::core::{LogEntry, LogEntryKind};
use crate::terminal_text::config::VT_PARSER_SCROLLBACK;

/// The screen's (rows, cols) as plain integers. vt100 0.18 stores them as
/// `NonZeroU16`; every size it reports is non-zero, so the widening is lossless.
fn screen_size(screen: &Screen) -> (u16, u16) {
    let (rows, cols) = screen.size();
    (rows.get(), cols.get())
}

/// A screen dimension for `set_size`, which rejects zero. Panel sizes are
/// clamped to at least one row or column before they reach here.
fn screen_dimension(value: usize) -> NonZeroU16 {
    let clamped = u16::try_from(value.max(1)).unwrap_or(u16::MAX);
    NonZeroU16::new(clamped).unwrap_or(NonZeroU16::MIN)
}

pub fn vt_logs(
    parser: &mut VtParser,
    panel_rows: usize,
    panel_cols: usize,
    ui_scroll_offset: usize,
    follow: bool,
) -> (Vec<LogEntry>, usize, usize) {
    let safe_rows = panel_rows.max(1);
    let (_, current_cols) = screen_size(parser.screen());
    parser.screen_mut().set_size(
        screen_dimension(safe_rows),
        screen_dimension(usize::from(current_cols)),
    );
    let max_offset = vt_max_scrollback(parser);
    let clamped = if follow {
        max_offset
    } else {
        ui_scroll_offset.min(max_offset)
    };
    let vt_scrollback = max_offset.saturating_sub(clamped);
    parser.screen_mut().set_scrollback(vt_scrollback);
    let render_cols = current_cols.max(panel_cols.max(1) as u16);
    let rows = parser
        .screen()
        .rows_formatted(0, render_cols)
        .map(|row| LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: row,
        })
        .collect();
    (rows, clamped, max_offset)
}

/// Cached VT rows and width-specific wrapping measurements for one parser size.
#[derive(Default)]
pub(crate) struct VtHistoryCache {
    screen_rows: u16,
    parser_cols: u16,
    scrollback_rows: usize,
    pending_scroll_rows: usize,
    reconcile_after_chunk: bool,
    input_state: VtInputState,
    csi_parameters: Vec<u8>,
    pending_wrap: bool,
    rows: Vec<VtRow>,
    layout_width: Option<u16>,
    layout: Option<VtVisualLayout>,
    #[cfg(test)]
    history_build_count: usize,
    #[cfg(test)]
    visual_line_measure_count: usize,
}

#[derive(Clone)]
struct VtRow {
    entry: LogEntry,
    line: Line<'static>,
}

pub(crate) struct VtVisualLayout {
    pub(crate) entries: Vec<LogEntry>,
    pub(crate) lines: Vec<Line<'static>>,
    /// Logical row where the parser's live screen begins, before blank rows are trimmed.
    pub(crate) screen_start: usize,
    /// Visual line start for each terminal row, followed by the total height.
    pub(crate) visual_starts: Vec<usize>,
    visual_heights: Vec<usize>,
}

struct HistoryChanges {
    dropped_prefix: usize,
    changed_rows: Vec<usize>,
}

#[derive(Clone, Copy, Default)]
enum VtInputState {
    #[default]
    Ground,
    Escape,
    Csi,
    Osc,
    OscEscape,
    String,
    StringEscape,
}

struct CursorEstimate {
    row: u16,
    col: u16,
    rows: u16,
    cols: u16,
    pending_wrap: bool,
}

impl CursorEstimate {
    fn new(cursor_position: (u16, u16), screen_size: (u16, u16), pending_wrap: bool) -> Self {
        let (rows, cols) = screen_size;
        Self {
            row: cursor_position.0.min(rows.saturating_sub(1)),
            col: cursor_position.1.min(cols.saturating_sub(1)),
            rows: rows.max(1),
            cols: cols.max(1),
            pending_wrap,
        }
    }

    fn carriage_return(&mut self) {
        self.col = 0;
        self.pending_wrap = false;
    }

    fn line_feed(&mut self) {
        self.pending_wrap = false;
        self.row = self.row.saturating_add(1).min(self.rows.saturating_sub(1));
    }

    fn line_feed_at_bottom(&mut self, history_is_full: bool) -> bool {
        let at_bottom = self.row.saturating_add(1) >= self.rows;
        self.line_feed();
        history_is_full && at_bottom
    }

    fn write_cell(&mut self, history_is_full: bool) -> bool {
        let mut scrolled = false;
        if self.pending_wrap {
            self.pending_wrap = false;
            if self.row.saturating_add(1) >= self.rows {
                scrolled = history_is_full;
            } else {
                self.row += 1;
            }
            self.col = 0;
        }

        if self.col.saturating_add(1) >= self.cols {
            self.pending_wrap = true;
        } else {
            self.col += 1;
        }
        scrolled
    }

    fn write_wide_cell(&mut self, history_is_full: bool) -> bool {
        let mut scrolled = self.advance_wrap(history_is_full);
        if usize::from(self.col).saturating_add(2) > usize::from(self.cols) {
            if self.row.saturating_add(1) >= self.rows {
                scrolled |= history_is_full;
            } else {
                self.row += 1;
            }
            self.col = 0;
        }

        if usize::from(self.col).saturating_add(2) >= usize::from(self.cols) {
            self.col = self.cols.saturating_sub(1);
            self.pending_wrap = true;
        } else {
            self.col += 2;
        }
        scrolled
    }

    fn advance_wrap(&mut self, history_is_full: bool) -> bool {
        if !self.pending_wrap {
            return false;
        }
        self.pending_wrap = false;
        if self.row.saturating_add(1) >= self.rows {
            self.col = 0;
            history_is_full
        } else {
            self.row += 1;
            self.col = 0;
            false
        }
    }

    fn apply_csi(&mut self, final_byte: u8, parameters: &[u8]) {
        let mut values = parameters
            .split(|byte| *byte == b';')
            .map(|value| parse_csi_parameter(value).unwrap_or(1));
        let first = values.next().unwrap_or(1).max(1);
        let second = values.next().unwrap_or(1).max(1);
        match final_byte {
            b'H' | b'f' => {
                self.row = first
                    .saturating_sub(1)
                    .min(usize::from(self.rows.saturating_sub(1)))
                    as u16;
                self.col = second
                    .saturating_sub(1)
                    .min(usize::from(self.cols.saturating_sub(1)))
                    as u16;
                self.pending_wrap = false;
            }
            b'G' | b'`' => {
                self.col = first
                    .saturating_sub(1)
                    .min(usize::from(self.cols.saturating_sub(1)))
                    as u16;
                self.pending_wrap = false;
            }
            b'C' | b'a' => {
                self.col = usize::from(self.col)
                    .saturating_add(first)
                    .min(usize::from(self.cols.saturating_sub(1)))
                    as u16;
                self.pending_wrap = false;
            }
            b'D' => {
                self.col = usize::from(self.col)
                    .saturating_sub(first)
                    .min(usize::from(self.cols.saturating_sub(1)))
                    as u16;
                self.pending_wrap = false;
            }
            b'A' => {
                self.row = usize::from(self.row)
                    .saturating_sub(first)
                    .min(usize::from(self.rows.saturating_sub(1)))
                    as u16;
                self.pending_wrap = false;
            }
            b'B' | b'e' => {
                self.row = usize::from(self.row)
                    .saturating_add(first)
                    .min(usize::from(self.rows.saturating_sub(1)))
                    as u16;
                self.pending_wrap = false;
            }
            b'd' => {
                self.row = first
                    .saturating_sub(1)
                    .min(usize::from(self.rows.saturating_sub(1)))
                    as u16;
                self.pending_wrap = false;
            }
            _ => {}
        }
    }
}

fn parse_csi_parameter(parameter: &[u8]) -> Option<usize> {
    let mut value = 0usize;
    let mut found_digit = false;
    for byte in parameter.iter().filter(|byte| byte.is_ascii_digit()) {
        value = value
            .saturating_mul(10)
            .saturating_add(usize::from(*byte - b'0'));
        found_digit = true;
    }
    found_digit.then_some(value)
}

impl VtHistoryCache {
    pub(crate) fn process_chunk(&mut self, parser: &mut VtParser, chunk: &[u8]) {
        let screen_rows = usize::from(screen_size(parser.screen()).0);
        let mut segment_start = 0;
        for (index, byte) in chunk.iter().enumerate() {
            if *byte != b'\n' {
                continue;
            }
            let segment = &chunk[segment_start..index];
            self.reconcile_after_chunk |= self.inspect_chunk(parser, segment);
            parser.process(segment);
            if usize::from(parser.screen().cursor_position().0).saturating_add(1) >= screen_rows {
                self.pending_scroll_rows = self.pending_scroll_rows.saturating_add(1);
            }
            self.reconcile_after_chunk |= self.inspect_chunk(parser, &chunk[index..=index]);
            parser.process(&chunk[index..=index]);
            segment_start = index + 1;
        }
        let segment = &chunk[segment_start..];
        self.reconcile_after_chunk |= self.inspect_chunk(parser, segment);
        parser.process(segment);
    }

    fn inspect_chunk(&mut self, parser: &mut VtParser, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let history_is_full = vt_max_scrollback(parser) >= VT_PARSER_SCROLLBACK;
        let wraps_or_controls_scroll =
            chunk_may_scroll_full_history(parser.screen(), bytes, history_is_full);
        let command_scrolls = self.scan_scroll_commands(
            bytes,
            history_is_full,
            parser.screen().cursor_position(),
            screen_size(parser.screen()),
        );
        wraps_or_controls_scroll || command_scrolls
    }

    fn scan_scroll_commands(
        &mut self,
        bytes: &[u8],
        history_is_full: bool,
        cursor_position: (u16, u16),
        screen_size: (u16, u16),
    ) -> bool {
        let mut should_reconcile = false;
        let mut cursor = CursorEstimate::new(cursor_position, screen_size, self.pending_wrap);
        for byte in bytes {
            match self.input_state {
                VtInputState::Ground => match *byte {
                    0x1b => self.input_state = VtInputState::Escape,
                    b'\r' => cursor.carriage_return(),
                    b'\n' | 0x0b | 0x0c => cursor.line_feed(),
                    0x20..=0x7e => {
                        should_reconcile |= cursor.write_cell(history_is_full);
                    }
                    0x7f..=0xbf => {}
                    0xc0..=0xff => {
                        // Non-ASCII glyphs may use two cells; a false positive only refreshes history.
                        should_reconcile |= cursor.write_wide_cell(history_is_full);
                    }
                    _ => {}
                },
                VtInputState::Escape => {
                    self.input_state = match *byte {
                        b'[' => {
                            self.csi_parameters.clear();
                            VtInputState::Csi
                        }
                        b']' => VtInputState::Osc,
                        b'P' | b'^' | b'_' => VtInputState::String,
                        b'D' | b'E' => {
                            should_reconcile |= cursor.line_feed_at_bottom(history_is_full);
                            VtInputState::Ground
                        }
                        0x1b => VtInputState::Escape,
                        _ => VtInputState::Ground,
                    };
                }
                VtInputState::Csi => {
                    if (0x40..=0x7e).contains(byte) {
                        if *byte == b'S' {
                            should_reconcile |= history_is_full;
                        }
                        cursor.apply_csi(*byte, &self.csi_parameters);
                        self.csi_parameters.clear();
                        self.input_state = VtInputState::Ground;
                    } else if self.csi_parameters.len() < 32 {
                        self.csi_parameters.push(*byte);
                    }
                }
                VtInputState::Osc => match *byte {
                    0x07 => self.input_state = VtInputState::Ground,
                    0x1b => self.input_state = VtInputState::OscEscape,
                    _ => {}
                },
                VtInputState::OscEscape => match *byte {
                    b'\\' => self.input_state = VtInputState::Ground,
                    0x1b => {}
                    _ => self.input_state = VtInputState::Osc,
                },
                VtInputState::String => {
                    if *byte == 0x1b {
                        self.input_state = VtInputState::StringEscape;
                    }
                }
                VtInputState::StringEscape => match *byte {
                    b'\\' => self.input_state = VtInputState::Ground,
                    0x1b => {}
                    _ => self.input_state = VtInputState::String,
                },
            }
        }
        self.pending_wrap = cursor.pending_wrap;
        should_reconcile
    }

    pub(crate) fn layout(&mut self, parser: &mut VtParser, width: u16) -> &VtVisualLayout {
        let width = width.max(1);
        let (screen_rows, parser_cols) = screen_size(parser.screen());
        if self.screen_rows != screen_rows || self.parser_cols != parser_cols {
            let (rows, _, _) = collect_vt_history_rows(parser);
            self.rows = rows;
            self.screen_rows = screen_rows;
            self.parser_cols = parser_cols;
            self.scrollback_rows = vt_max_scrollback(parser);
            // This snapshot includes all input processed before the cache was laid out.
            self.pending_scroll_rows = 0;
            self.reconcile_after_chunk = false;
            self.layout_width = None;
            self.layout = None;
            #[cfg(test)]
            {
                self.history_build_count += 1;
            }
        } else {
            let changes = self.sync_history(parser);
            let layout_matches_width = self.layout_width == Some(width) && self.layout.is_some();
            if layout_matches_width && changes.dropped_prefix > 0 {
                if let Some(layout) = self.layout.as_mut() {
                    let dropped = changes.dropped_prefix.min(layout.lines.len());
                    layout.entries.drain(..dropped);
                    layout.lines.drain(..dropped);
                    layout.visual_heights.drain(..dropped);
                }
            }
            if layout_matches_width && !changes.changed_rows.is_empty() {
                self.update_layout_rows(width, changes.changed_rows);
            }
        }

        if self.layout_width != Some(width) || self.layout.is_none() {
            self.rebuild_layout(width, parser);
            self.layout_width = Some(width);
        } else {
            self.refresh_layout_extent(parser);
        }
        self.layout
            .as_ref()
            .expect("VT visual layout was inserted above")
    }

    fn sync_history(&mut self, parser: &mut VtParser) -> HistoryChanges {
        let screen_rows = usize::from(self.screen_rows);
        let previous_scrollback = parser.screen().scrollback();
        let new_scrollback = vt_max_scrollback(parser);
        if self.reconcile_after_chunk {
            self.reconcile_after_chunk = false;
            let (rows, _, _) = collect_vt_history_rows(parser);
            self.rows = rows;
            self.scrollback_rows = new_scrollback;
            self.pending_scroll_rows = 0;
            self.layout_width = None;
            self.layout = None;
            #[cfg(test)]
            {
                self.history_build_count += 1;
            }
            parser.screen_mut().set_scrollback(previous_scrollback);
            return HistoryChanges {
                dropped_prefix: 0,
                changed_rows: Vec::new(),
            };
        }
        if new_scrollback < self.scrollback_rows {
            let (rows, _, _) = collect_vt_history_rows(parser);
            self.rows = rows;
            self.scrollback_rows = new_scrollback;
            self.pending_scroll_rows = 0;
            self.layout_width = None;
            self.layout = None;
            #[cfg(test)]
            {
                self.history_build_count += 1;
            }
            return HistoryChanges {
                dropped_prefix: 0,
                changed_rows: Vec::new(),
            };
        }

        let mut changes = HistoryChanges {
            dropped_prefix: 0,
            changed_rows: Vec::new(),
        };
        let new_screen = current_screen_rows(parser, screen_rows);
        let scroll_rows = self.pending_scroll_rows;
        self.pending_scroll_rows = 0;
        let scrolled_rows = scroll_rows.max(new_scrollback.saturating_sub(self.scrollback_rows));
        let new_len = new_scrollback.saturating_add(screen_rows);
        if new_scrollback == 0 && scrolled_rows > 0 {
            self.rows = new_screen.clone();
            changes.dropped_prefix = self.layout.as_ref().map_or(0, |layout| layout.lines.len());
            changes.changed_rows.extend(0..self.rows.len());
        } else if scrolled_rows > 0 {
            if scrolled_rows > new_len {
                let (rows, _, _) = collect_vt_history_rows(parser);
                self.rows = rows;
                self.scrollback_rows = new_scrollback;
                self.layout_width = None;
                self.layout = None;
                #[cfg(test)]
                {
                    self.history_build_count += 1;
                }
                parser.screen_mut().set_scrollback(previous_scrollback);
                return HistoryChanges {
                    dropped_prefix: 0,
                    changed_rows: Vec::new(),
                };
            }
            let grew = new_scrollback.saturating_sub(self.scrollback_rows);
            let dropped = scrolled_rows.saturating_sub(grew);
            self.rows.drain(..dropped.min(self.rows.len()));
            changes.dropped_prefix = dropped;
            let first_new_row = new_len.saturating_sub(scrolled_rows);
            for logical_row in first_new_row..new_len {
                self.rows
                    .push(history_row_at(parser, logical_row, new_scrollback));
                changes.changed_rows.push(self.rows.len() - 1);
            }
            self.scrollback_rows = new_scrollback;
        } else {
            self.scrollback_rows = new_scrollback;
        }

        let screen_start = new_scrollback;
        for (row_index, row) in new_screen.into_iter().enumerate() {
            let logical_row = screen_start.saturating_add(row_index);
            if self
                .rows
                .get(logical_row)
                .is_some_and(|old| !same_vt_row(old, &row))
            {
                if logical_row >= self.rows.len() {
                    self.rows.resize_with(logical_row + 1, empty_vt_row);
                }
                self.rows[logical_row] = row;
                changes.changed_rows.push(logical_row);
            }
        }
        self.scrollback_rows = new_scrollback;
        parser.screen_mut().set_scrollback(previous_scrollback);
        changes.changed_rows.sort_unstable();
        changes.changed_rows.dedup();
        changes
    }

    fn rebuild_layout(&mut self, width: u16, parser: &mut VtParser) {
        let visible_rows = self.visible_row_count(parser);
        let mut entries = Vec::with_capacity(visible_rows);
        let mut lines = Vec::with_capacity(visible_rows);
        let mut visual_heights = Vec::with_capacity(visible_rows);
        for row_index in 0..visible_rows {
            let entry = self.rows[row_index].entry.clone();
            let line = self.rows[row_index].line.clone();
            visual_heights.push(self.measure_line(&line, width));
            entries.push(entry);
            lines.push(line);
        }
        self.layout = Some(VtVisualLayout {
            entries,
            lines,
            screen_start: self.scrollback_rows,
            visual_starts: Vec::new(),
            visual_heights,
        });
        self.rebuild_visual_starts();
    }

    fn update_layout_rows(&mut self, width: u16, changed_rows: Vec<usize>) {
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        let layout_len = layout.lines.len();
        let mut updates = Vec::new();
        for row_index in changed_rows {
            let Some(row) = self.rows.get(row_index) else {
                continue;
            };
            if row_index < layout_len {
                let line = row.line.clone();
                let entry = row.entry.clone();
                let height = self.measure_line(&line, width);
                updates.push((row_index, entry, line, height));
            }
        }
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        for (row_index, entry, line, height) in updates {
            if row_index >= layout.lines.len() {
                continue;
            }
            layout.entries[row_index] = entry;
            layout.lines[row_index] = line;
            layout.visual_heights[row_index] = height;
        }
        layout.screen_start = self.scrollback_rows;
        self.rebuild_visual_starts();
    }

    fn refresh_layout_extent(&mut self, parser: &mut VtParser) {
        let visible_rows = self.visible_row_count(parser);
        let Some(layout) = self.layout.as_ref() else {
            return;
        };
        let layout_len = layout.lines.len();
        if visible_rows < layout_len {
            let layout = self.layout.as_mut().expect("layout checked above");
            layout.entries.truncate(visible_rows);
            layout.lines.truncate(visible_rows);
            layout.visual_heights.truncate(visible_rows);
        } else if visible_rows > layout_len {
            let width = self.layout_width.unwrap_or(1);
            let start = layout_len;
            let mut appended = Vec::new();
            for row_index in start..visible_rows {
                let Some(row) = self.rows.get(row_index) else {
                    break;
                };
                let entry = row.entry.clone();
                let line = row.line.clone();
                let height = self.measure_line(&line, width);
                appended.push((entry, line, height));
            }
            let layout = self.layout.as_mut().expect("layout checked above");
            for (entry, line, height) in appended {
                layout.entries.push(entry);
                layout.lines.push(line);
                layout.visual_heights.push(height);
            }
        }
        self.layout
            .as_mut()
            .expect("layout checked above")
            .screen_start = self.scrollback_rows;
        self.rebuild_visual_starts();
    }

    fn visible_row_count(&self, parser: &VtParser) -> usize {
        let cursor_row = usize::from(parser.screen().cursor_position().0)
            .min(usize::from(self.screen_rows).saturating_sub(1));
        let cursor_history_row = self.scrollback_rows.saturating_add(cursor_row);
        let last_content_row = self
            .rows
            .iter()
            .rposition(|row| !row.entry.line.trim().is_empty())
            .unwrap_or_default();
        cursor_history_row
            .max(last_content_row)
            .saturating_add(1)
            .min(self.rows.len())
    }

    fn measure_line(&mut self, line: &Line<'static>, width: u16) -> usize {
        #[cfg(test)]
        {
            self.visual_line_measure_count += 1;
        }
        Paragraph::new(line.clone())
            .wrap(Wrap { trim: false })
            .line_count(width)
    }

    fn rebuild_visual_starts(&mut self) {
        let Some(layout) = self.layout.as_mut() else {
            return;
        };
        layout.visual_starts.clear();
        layout
            .visual_starts
            .reserve(layout.visual_heights.len() + 1);
        let mut visual_height = 0usize;
        for height in &layout.visual_heights {
            layout.visual_starts.push(visual_height);
            visual_height = visual_height.saturating_add(*height);
        }
        layout.visual_starts.push(visual_height);
    }

    #[cfg(test)]
    pub(crate) fn history_build_count(&self) -> usize {
        self.history_build_count
    }

    #[cfg(test)]
    pub(crate) fn visual_line_measure_count(&self) -> usize {
        self.visual_line_measure_count
    }
}

fn chunk_may_scroll_full_history(screen: &Screen, bytes: &[u8], history_is_full: bool) -> bool {
    if bytes.is_empty() || !history_is_full {
        return false;
    }

    let (rows, cols) = screen_size(screen);
    let (cursor_row, cursor_col) = screen.cursor_position();
    let printable_bytes = bytes
        .iter()
        .filter(|byte| **byte >= b' ' && **byte != 0x7f)
        .count();
    let available_cells =
        usize::from(rows.saturating_sub(cursor_row)).saturating_mul(usize::from(cols));
    let could_scroll_by_wrap =
        usize::from(cursor_col).saturating_add(printable_bytes) > available_cells;
    let could_scroll_by_line_feed = cursor_row.saturating_add(1) >= rows
        && bytes.iter().any(|byte| matches!(*byte, 0x0b | 0x0c));

    could_scroll_by_wrap || could_scroll_by_line_feed
}

/// Returns the complete VT history as logical terminal rows, oldest first.
/// Only the newly exposed row is read at each scrollback position.
pub fn vt_history_logs(parser: &mut VtParser, _panel_rows: usize) -> Vec<LogEntry> {
    collect_vt_history_rows(parser)
        .0
        .into_iter()
        .map(|row| row.entry)
        .collect()
}

pub(crate) fn vt_screen_row_line(
    parser: &mut VtParser,
    row: u16,
    cursor_col: Option<u16>,
) -> Option<Line<'static>> {
    vt_row(parser.screen(), row, cursor_col).map(|row| row.line)
}

fn collect_vt_history_rows(parser: &mut VtParser) -> (Vec<VtRow>, usize, usize) {
    let (screen_rows, _) = screen_size(parser.screen());
    let safe_rows = usize::from(screen_rows.max(1));
    let previous_scrollback = parser.screen().scrollback();
    let cursor_row = usize::from(parser.screen().cursor_position().0);
    let max_scrollback = vt_max_scrollback(parser);

    parser.screen_mut().set_scrollback(max_scrollback);
    let mut history = (0..safe_rows)
        .filter_map(|row| vt_row(parser.screen(), row as u16, None))
        .collect::<Vec<_>>();
    for scrollback in (0..max_scrollback).rev() {
        parser.screen_mut().set_scrollback(scrollback);
        if let Some(row) = vt_row(parser.screen(), (safe_rows - 1) as u16, None) {
            history.push(row);
        }
    }
    parser.screen_mut().set_scrollback(previous_scrollback);
    (history, safe_rows, cursor_row)
}

fn current_screen_rows(parser: &mut VtParser, screen_rows: usize) -> Vec<VtRow> {
    let previous_scrollback = parser.screen().scrollback();
    parser.screen_mut().set_scrollback(0);
    let rows = (0..screen_rows)
        .filter_map(|row| vt_row(parser.screen(), row as u16, None))
        .collect();
    parser.screen_mut().set_scrollback(previous_scrollback);
    rows
}

fn history_row_at(parser: &mut VtParser, logical_row: usize, scrollback_rows: usize) -> VtRow {
    let (screen_rows, _) = screen_size(parser.screen());
    let screen_rows = usize::from(screen_rows.max(1));
    if logical_row < screen_rows {
        parser.screen_mut().set_scrollback(scrollback_rows);
        return vt_row(parser.screen(), logical_row as u16, None).unwrap_or_else(empty_vt_row);
    }
    let scrollback = scrollback_rows.saturating_sub(1 + logical_row.saturating_sub(screen_rows));
    parser.screen_mut().set_scrollback(scrollback);
    vt_row(parser.screen(), (screen_rows - 1) as u16, None).unwrap_or_else(empty_vt_row)
}

fn same_vt_row(left: &VtRow, right: &VtRow) -> bool {
    left.entry.line == right.entry.line && left.line == right.line
}

fn vt_row(screen: &Screen, row: u16, cursor_col: Option<u16>) -> Option<VtRow> {
    let (rows, cols) = screen_size(screen);
    if cols == 0 || row >= rows {
        return None;
    }
    let cursor_col = cursor_col.map(|col| col.min(cols.saturating_sub(1)));
    let last_content_col = (0..cols).rev().find(|col| {
        screen
            .cell(row, *col)
            .is_some_and(|cell| !is_default_cell(cell))
    });
    let last_col = last_content_col.into_iter().chain(cursor_col).max();
    let Some(last_col) = last_col else {
        return Some(VtRow {
            entry: vt_log_entry(String::new()),
            line: Line::default(),
        });
    };

    let mut text = String::new();
    let mut spans = Vec::new();
    let mut span_text = String::new();
    let mut span_style = Style::default();
    let mut has_span = false;

    for col in 0..=last_col {
        if cursor_col == Some(col) {
            push_styled_text(
                &mut spans,
                &mut span_text,
                &mut span_style,
                &mut has_span,
                Style::default(),
                "\u{e000}",
            );
        }
        let Some(cell) = screen.cell(row, col) else {
            continue;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let contents = if cell.has_contents() {
            cell.contents()
        } else {
            " "
        };
        text.push_str(contents);
        push_styled_text(
            &mut spans,
            &mut span_text,
            &mut span_style,
            &mut has_span,
            vt_cell_style(cell),
            contents,
        );
    }
    if has_span {
        spans.push(Span::styled(span_text, span_style));
    }
    Some(VtRow {
        entry: vt_log_entry(text),
        line: Line::from(spans),
    })
}

fn empty_vt_row() -> VtRow {
    let entry = vt_log_entry(String::new());
    VtRow {
        entry,
        line: Line::default(),
    }
}

fn push_styled_text(
    spans: &mut Vec<Span<'static>>,
    span_text: &mut String,
    span_style: &mut Style,
    has_span: &mut bool,
    style: Style,
    text: &str,
) {
    if *has_span && *span_style != style {
        spans.push(Span::styled(std::mem::take(span_text), *span_style));
        *has_span = false;
    }
    if !*has_span {
        *span_style = style;
        *has_span = true;
    }
    span_text.push_str(text);
}

fn is_default_cell(cell: &vt100::Cell) -> bool {
    cell.contents().is_empty()
        && cell.fgcolor() == vt100::Color::Default
        && cell.bgcolor() == vt100::Color::Default
        && !cell.bold()
        && !cell.dim()
        && !cell.italic()
        && !cell.underline()
        && !cell.inverse()
}

fn vt_cell_style(cell: &vt100::Cell) -> Style {
    let mut modifiers = Modifier::empty();
    if cell.bold() {
        modifiers |= Modifier::BOLD;
    }
    if cell.dim() {
        modifiers |= Modifier::DIM;
    }
    if cell.italic() {
        modifiers |= Modifier::ITALIC;
    }
    if cell.underline() {
        modifiers |= Modifier::UNDERLINED;
    }
    if cell.inverse() {
        modifiers |= Modifier::REVERSED;
    }
    Style::default()
        .fg(ratatui_color(cell.fgcolor()))
        .bg(ratatui_color(cell.bgcolor()))
        .add_modifier(modifiers)
}

fn ratatui_color(color: vt100::Color) -> Color {
    match color {
        vt100::Color::Default => Color::Reset,
        vt100::Color::Idx(index) => Color::Indexed(index),
        vt100::Color::Rgb(red, green, blue) => Color::Rgb(red, green, blue),
    }
}

fn vt_log_entry(line: String) -> LogEntry {
    LogEntry {
        styles: None,
        kind: LogEntryKind::Stdout,
        line,
    }
}

fn vt_max_scrollback(parser: &mut VtParser) -> usize {
    let current = parser.screen().scrollback();
    parser.screen_mut().set_scrollback(usize::MAX);
    let max = parser.screen().scrollback();
    parser.screen_mut().set_scrollback(current);
    max
}
