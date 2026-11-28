use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use vt100::{Parser as VtParser, Screen};

use crate::core::{LogEntry, LogEntryKind};

pub fn vt_logs(
    parser: &mut VtParser,
    panel_rows: usize,
    panel_cols: usize,
    ui_scroll_offset: usize,
    follow: bool,
) -> (Vec<LogEntry>, usize, usize) {
    let safe_rows = panel_rows.max(1);
    let (_, current_cols) = parser.screen().size();
    parser.screen_mut().set_size(safe_rows as u16, current_cols);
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
            line: String::from_utf8_lossy(&row).into_owned(),
        })
        .collect();
    (rows, clamped, max_offset)
}

/// Cached VT rows and width-specific wrapping measurements for one parser size.
#[derive(Default)]
pub(crate) struct VtHistoryCache {
    screen_rows: u16,
    parser_cols: u16,
    rows: Vec<VtRow>,
    layout_width: Option<u16>,
    layout: Option<VtVisualLayout>,
    #[cfg(test)]
    history_build_count: usize,
}

struct VtRow {
    entry: LogEntry,
    line: Line<'static>,
}

pub(crate) struct VtVisualLayout {
    pub(crate) entries: Vec<LogEntry>,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) screen_rows: usize,
    /// Visual line start for each terminal row, followed by the total height.
    pub(crate) visual_starts: Vec<usize>,
}

impl VtHistoryCache {
    pub(crate) fn layout(&mut self, parser: &mut VtParser, width: u16) -> &VtVisualLayout {
        let (screen_rows, parser_cols) = parser.screen().size();
        if self.screen_rows != screen_rows || self.parser_cols != parser_cols {
            self.rows = vt_history_rows(parser);
            self.screen_rows = screen_rows;
            self.parser_cols = parser_cols;
            self.layout_width = None;
            self.layout = None;
            #[cfg(test)]
            {
                self.history_build_count += 1;
            }
        }

        let width = width.max(1);
        if self.layout_width != Some(width) {
            let mut visual_starts = Vec::with_capacity(self.rows.len() + 1);
            let mut visual_height = 0usize;
            let lines = self
                .rows
                .iter()
                .map(|row| {
                    let line = row.line.clone();
                    visual_starts.push(visual_height);
                    visual_height = visual_height.saturating_add(
                        Paragraph::new(line.clone())
                            .wrap(Wrap { trim: false })
                            .line_count(width),
                    );
                    line
                })
                .collect();
            visual_starts.push(visual_height);
            self.layout = Some(VtVisualLayout {
                entries: self.rows.iter().map(|row| row.entry.clone()).collect(),
                lines,
                screen_rows: usize::from(self.screen_rows),
                visual_starts,
            });
            self.layout_width = Some(width);
        }
        self.layout
            .as_ref()
            .expect("VT visual layout was inserted above")
    }

    #[cfg(test)]
    pub(crate) fn history_build_count(&self) -> usize {
        self.history_build_count
    }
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

fn vt_history_rows(parser: &mut VtParser) -> Vec<VtRow> {
    let (mut history, screen_rows, cursor_row) = collect_vt_history_rows(parser);
    let cursor_history_row = history
        .len()
        .saturating_sub(screen_rows)
        .saturating_add(cursor_row.min(screen_rows.saturating_sub(1)));
    let last_content_row = history
        .iter()
        .rposition(|row| !row.entry.line.trim().is_empty())
        .unwrap_or_default();
    history.truncate(cursor_history_row.max(last_content_row).saturating_add(1));
    history
}

fn collect_vt_history_rows(parser: &mut VtParser) -> (Vec<VtRow>, usize, usize) {
    let (screen_rows, _) = parser.screen().size();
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

fn vt_row(screen: &Screen, row: u16, cursor_col: Option<u16>) -> Option<VtRow> {
    let (rows, cols) = screen.size();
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
