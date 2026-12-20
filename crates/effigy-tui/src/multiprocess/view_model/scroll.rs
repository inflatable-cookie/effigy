use crate::core::{LogEntry, LogEntryKind};

use super::super::state::SessionState;
use super::snapshot::ActiveSnapshot;
use crate::multiprocess::render::panes::output::output_lines;
use crate::terminal_text::{highlight_plain_line, vt_screen_row_line, VtVisualLayout};
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span, StyledGrapheme};
use ratatui::widgets::{Paragraph, Widget, Wrap};
use std::ops::Range;
use std::time::Duration;

pub(super) struct ViewScroll {
    pub(super) logs: Vec<LogEntry>,
    pub(super) output_lines: Option<Vec<Line<'static>>>,
    pub(super) scroll_offset: usize,
    pub(super) max_offset: usize,
    pub(super) render_scroll_offset: usize,
    pub(super) scrollbar_total: usize,
    pub(super) shell_cursor: Option<(u16, u16)>,
}

#[derive(Default)]
struct RenderedWindow {
    lines: Vec<Line<'static>>,
    logs: Vec<LogEntry>,
    first_line_start: Option<usize>,
}

struct WindowSegment<'a> {
    lines: &'a [Line<'static>],
    logs: Option<&'a [LogEntry]>,
    log_line_offset: usize,
    visual_starts: &'a [usize],
    global_start: usize,
    window: Range<usize>,
}

pub(super) fn build_scroll_view(
    state: &mut SessionState,
    snapshot: &ActiveSnapshot,
    output_height: usize,
    output_width: usize,
    vt_emulator_enabled: bool,
    active_elapsed: Duration,
    active_restart_count: usize,
) -> ViewScroll {
    if vt_emulator_enabled && snapshot.vt_has_chunks {
        return build_vt_scroll_view(
            state,
            snapshot,
            output_height,
            output_width,
            active_elapsed,
            active_restart_count,
        );
    }
    build_plain_scroll_view(
        state,
        snapshot,
        output_height,
        output_width,
        active_elapsed,
        active_restart_count,
    )
}

fn build_vt_scroll_view(
    state: &mut SessionState,
    snapshot: &ActiveSnapshot,
    output_height: usize,
    output_width: usize,
    active_elapsed: Duration,
    active_restart_count: usize,
) -> ViewScroll {
    let is_shell = snapshot.name == "shell";
    let output_height = output_height.max(1);
    let width = output_width.max(1).min(u16::MAX as usize) as u16;
    let exit_logs = state
        .logs_for(&snapshot.name)
        .map(|logs| {
            logs.iter()
                .filter(|entry| matches!(entry.kind, LogEntryKind::Exit))
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let exit_lines = output_lines(&exit_logs, true, active_elapsed, active_restart_count);
    let metadata = if is_shell {
        None
    } else {
        output_lines(&[], false, active_elapsed, active_restart_count)
            .into_iter()
            .next()
    };
    let metadata_height = metadata
        .as_ref()
        .map(|line| visual_line_count(line, width))
        .unwrap_or_default();
    let exit_starts = line_starts(&exit_lines, width);

    let parser = state
        .vt_parsers
        .get_mut(&snapshot.name)
        .expect("active vt parser missing unexpectedly");
    let cache = state
        .vt_history_cache
        .entry(snapshot.name.clone())
        .or_default();
    let layout = cache.layout(parser, width);
    let vt_height = *layout
        .visual_starts
        .last()
        .expect("VT visual history includes a terminal row");
    let exit_base = metadata_height.saturating_add(vt_height);
    let total_height = exit_base.saturating_add(*exit_starts.last().unwrap_or(&0));
    let max_offset = total_height.saturating_sub(output_height);
    let clamped = if snapshot.is_follow {
        max_offset
    } else {
        snapshot.stored_offset.min(max_offset)
    };
    let visible_end = clamped.saturating_add(output_height).min(total_height);
    let mut rendered = RenderedWindow::default();

    if let Some(metadata) = metadata {
        if clamped < metadata_height && visible_end > 0 {
            rendered.first_line_start = Some(0);
            rendered.lines.push(metadata);
        }
    }
    append_window_segment(
        &mut rendered,
        WindowSegment {
            lines: layout.lines.as_slice(),
            logs: Some(layout.entries.as_slice()),
            log_line_offset: 0,
            visual_starts: layout.visual_starts.as_slice(),
            global_start: metadata_height,
            window: clamped..visible_end,
        },
    );
    append_window_segment(
        &mut rendered,
        WindowSegment {
            lines: exit_lines.as_slice(),
            logs: Some(exit_logs.as_slice()),
            log_line_offset: 0,
            visual_starts: exit_starts.as_slice(),
            global_start: exit_base,
            window: clamped..visible_end,
        },
    );
    let local_offset = rendered
        .first_line_start
        .map(|line_start| clamped.saturating_sub(line_start))
        .unwrap_or_default();
    let shell_cursor = if is_shell {
        map_shell_cursor(parser, layout, width, clamped, output_height)
    } else {
        None
    };
    state.set_scroll_offset_for(&snapshot.name, clamped);

    ViewScroll {
        logs: rendered.logs,
        output_lines: Some(rendered.lines),
        scroll_offset: clamped,
        max_offset,
        render_scroll_offset: local_offset,
        scrollbar_total: max_offset.saturating_add(1),
        shell_cursor,
    }
}

fn map_shell_cursor(
    parser: &mut vt100::Parser,
    layout: &VtVisualLayout,
    width: u16,
    scroll_offset: usize,
    output_height: usize,
) -> Option<(u16, u16)> {
    parser.screen_mut().set_scrollback(0);
    let (cursor_row, cursor_col) = parser.screen().cursor_position();
    let history_row = layout.screen_start.saturating_add(cursor_row as usize);
    let row_start = *layout.visual_starts.get(history_row)?;
    let cursor_line = vt_screen_row_line(parser, cursor_row, Some(cursor_col))?;
    let (cursor_x, cursor_y) = find_cursor_marker(cursor_line, width, output_height)?;
    let global_cursor_y = row_start.saturating_add(cursor_y as usize);
    let local_cursor_y = global_cursor_y.checked_sub(scroll_offset)?;
    (local_cursor_y < output_height).then_some((local_cursor_y as u16, cursor_x))
}

fn find_cursor_marker(line: Line<'static>, width: u16, height: usize) -> Option<(u16, u16)> {
    let height = height.max(1).min(u16::MAX as usize) as u16;
    let area = Rect::new(0, 0, width.max(1), height);
    let mut buffer = Buffer::empty(area);
    Paragraph::new(line)
        .wrap(Wrap { trim: false })
        .render(area, &mut buffer);
    (0..area.height).find_map(|y| {
        (0..area.width).find_map(|x| (buffer[(x, y)].symbol() == "\u{e000}").then_some((x, y)))
    })
}

fn append_window_segment(rendered: &mut RenderedWindow, segment: WindowSegment<'_>) {
    let Some(total_height) = segment.visual_starts.last().copied() else {
        return;
    };
    let overlap_start = segment.window.start.max(segment.global_start);
    let overlap_end = segment
        .window
        .end
        .min(segment.global_start.saturating_add(total_height));
    if overlap_start >= overlap_end || segment.lines.is_empty() {
        return;
    }
    let local_start = overlap_start - segment.global_start;
    let local_end = overlap_end - segment.global_start;
    let line_count = segment.lines.len();
    let first = segment.visual_starts[..line_count]
        .partition_point(|line_start| *line_start <= local_start)
        .saturating_sub(1)
        .min(line_count - 1);
    let last = segment.visual_starts[..line_count]
        .partition_point(|line_start| *line_start < local_end)
        .max(first + 1)
        .min(line_count);
    for index in first..last {
        let _ = rendered
            .first_line_start
            .get_or_insert(segment.global_start + segment.visual_starts[index]);
        rendered.lines.push(segment.lines[index].clone());
        if index >= segment.log_line_offset {
            if let Some(log) = segment
                .logs
                .and_then(|logs| logs.get(index - segment.log_line_offset))
            {
                rendered.logs.push(log.clone());
            }
        }
    }
}

fn line_starts(lines: &[Line<'static>], width: u16) -> Vec<usize> {
    let mut starts = Vec::with_capacity(lines.len() + 1);
    let mut visual_height = 0usize;
    for line in lines {
        starts.push(visual_height);
        visual_height = visual_height.saturating_add(visual_line_count(line, width));
    }
    starts.push(visual_height);
    starts
}

fn visual_line_count(line: &Line<'static>, width: u16) -> usize {
    Paragraph::new(line.clone())
        .wrap(Wrap { trim: false })
        .line_count(width.max(1))
}

fn wrapped_line_window(
    line: &Line<'static>,
    width: u16,
    start_row: usize,
    max_rows: usize,
) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut output = Vec::with_capacity(max_rows);
    let mut row_index = 0usize;
    let mut pending_line = Vec::<StyledGrapheme<'_>>::new();
    let mut pending_word = Vec::<StyledGrapheme<'_>>::new();
    let mut pending_whitespace = std::collections::VecDeque::<StyledGrapheme<'_>>::new();
    let mut line_width = 0u16;
    let mut word_width = 0u16;
    let mut whitespace_width = 0u16;
    let mut non_whitespace_previous = false;

    for grapheme in line.styled_graphemes(Style::default()) {
        let is_whitespace = grapheme.is_whitespace();
        let symbol_width = grapheme.symbol.cell_width();
        if symbol_width > width {
            continue;
        }

        let word_found = non_whitespace_previous && is_whitespace;
        let untrimmed_overflow = pending_line.is_empty()
            && word_width
                .saturating_add(whitespace_width)
                .saturating_add(symbol_width)
                > width;
        if word_found || untrimmed_overflow {
            pending_line.extend(pending_whitespace.drain(..));
            line_width = line_width.saturating_add(whitespace_width);
            pending_line.append(&mut pending_word);
            line_width = line_width.saturating_add(word_width);
            pending_whitespace.clear();
            whitespace_width = 0;
            word_width = 0;
        }

        let line_full = line_width >= width;
        let pending_word_overflow = symbol_width > 0
            && line_width
                .saturating_add(whitespace_width)
                .saturating_add(word_width)
                >= width;
        if line_full || pending_word_overflow {
            let mut remaining_width = width.saturating_sub(line_width);
            push_wrapped_line(
                &mut output,
                &mut row_index,
                std::mem::take(&mut pending_line),
                start_row,
                max_rows,
            );
            line_width = 0;
            while let Some(grapheme) = pending_whitespace.front() {
                let whitespace_cell_width = grapheme.symbol.cell_width();
                if whitespace_cell_width > remaining_width {
                    break;
                }
                whitespace_width = whitespace_width.saturating_sub(whitespace_cell_width);
                remaining_width = remaining_width.saturating_sub(whitespace_cell_width);
                pending_whitespace.pop_front();
            }
            if is_whitespace && pending_whitespace.is_empty() {
                continue;
            }
        }

        if is_whitespace {
            whitespace_width = whitespace_width.saturating_add(symbol_width);
            pending_whitespace.push_back(grapheme);
        } else {
            word_width = word_width.saturating_add(symbol_width);
            pending_word.push(grapheme);
        }
        non_whitespace_previous = !is_whitespace;
    }

    pending_line.extend(pending_whitespace.drain(..));
    pending_line.append(&mut pending_word);
    if !pending_line.is_empty() {
        push_wrapped_line(
            &mut output,
            &mut row_index,
            pending_line,
            start_row,
            max_rows,
        );
    } else if row_index == 0 {
        push_wrapped_line(&mut output, &mut row_index, Vec::new(), start_row, max_rows);
    }
    output
}

fn push_wrapped_line(
    output: &mut Vec<Line<'static>>,
    row_index: &mut usize,
    graphemes: Vec<StyledGrapheme<'_>>,
    start_row: usize,
    max_rows: usize,
) {
    if *row_index >= start_row && output.len() < max_rows {
        let mut spans = Vec::<Span<'static>>::new();
        let mut content = String::new();
        let mut style = None;
        for grapheme in graphemes {
            if let Some(current_style) = style {
                if current_style != grapheme.style {
                    spans.push(Span::styled(std::mem::take(&mut content), current_style));
                }
            }
            style = Some(grapheme.style);
            content.push_str(grapheme.symbol);
        }
        if let Some(style) = style {
            spans.push(Span::styled(content, style));
        }
        output.push(Line::from(spans));
    }
    *row_index = row_index.saturating_add(1);
}

fn build_plain_scroll_view(
    state: &mut SessionState,
    snapshot: &ActiveSnapshot,
    output_height: usize,
    output_width: usize,
    active_elapsed: Duration,
    active_restart_count: usize,
) -> ViewScroll {
    let rendered = state
        .logs_for(&snapshot.name)
        .map(|entries| entries.iter().cloned().collect::<Vec<LogEntry>>())
        .unwrap_or_default();
    let lines = output_lines(
        &rendered,
        snapshot.name == "shell",
        active_elapsed,
        active_restart_count,
    );
    let width = output_width.max(1).min(u16::MAX as usize) as u16;
    let visual_starts = line_starts(&lines, width);
    let total_visual_lines = visual_starts.last().copied().unwrap_or_default();
    let max_offset = total_visual_lines.saturating_sub(output_height);
    let clamped = if snapshot.is_follow {
        max_offset
    } else {
        snapshot.stored_offset.min(max_offset)
    };
    let visible_end = clamped
        .saturating_add(output_height)
        .min(total_visual_lines);
    let metadata_lines = usize::from(snapshot.name != "shell");
    let mut window = RenderedWindow::default();
    append_window_segment(
        &mut window,
        WindowSegment {
            lines: &lines,
            logs: Some(&rendered),
            log_line_offset: metadata_lines,
            visual_starts: &visual_starts,
            global_start: 0,
            window: clamped..visible_end,
        },
    );
    // Highlighting changes no widths, so only the lines on screen pay for it.
    // A shell draws its own interactive screen.
    if snapshot.name != "shell" {
        window.lines = std::mem::take(&mut window.lines)
            .into_iter()
            .map(highlight_plain_line)
            .collect();
    }
    let render_scroll_offset = window
        .first_line_start
        .map(|line_start| clamped.saturating_sub(line_start))
        .unwrap_or_default();
    let mut render_scroll_offset = render_scroll_offset;
    if render_scroll_offset > u16::MAX as usize {
        if let Some(first_line) = window.lines.first() {
            let remaining_rows = visual_line_count(first_line, width)
                .saturating_sub(render_scroll_offset)
                .min(output_height);
            let mut bounded_lines =
                wrapped_line_window(first_line, width, render_scroll_offset, remaining_rows);
            if remaining_rows < output_height {
                bounded_lines.extend(window.lines.iter().skip(1).cloned());
            }
            window.lines = bounded_lines;
            render_scroll_offset = 0;
        }
    }
    state.set_scroll_offset_for(&snapshot.name, clamped);
    ViewScroll {
        logs: window.logs,
        output_lines: Some(window.lines),
        scroll_offset: clamped,
        max_offset,
        render_scroll_offset,
        scrollbar_total: max_offset.saturating_add(1),
        shell_cursor: None,
    }
}
