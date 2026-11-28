use crate::core::{LogEntry, LogEntryKind};
use vt100::Parser as VtParser;

use super::super::state::SessionState;
use super::snapshot::ActiveSnapshot;
use crate::multiprocess::render::panes::output::output_lines;
use crate::terminal_text::vt_logs;
use ratatui::widgets::{Paragraph, Wrap};
use std::time::Duration;

pub(super) struct ViewScroll {
    pub(super) logs: Vec<LogEntry>,
    pub(super) scroll_offset: usize,
    pub(super) max_offset: usize,
    pub(super) render_scroll_offset: usize,
    pub(super) scrollbar_total: usize,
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

pub(super) fn shell_cursor(
    state: &SessionState,
    active_process: &str,
    vt_emulator_enabled: bool,
) -> Option<(u16, u16)> {
    if active_process != "shell" || !vt_emulator_enabled {
        return None;
    }
    state
        .vt_parser_for(active_process)
        .map(VtParser::screen)
        .map(|screen| screen.cursor_position())
}

fn build_vt_scroll_view(
    state: &mut SessionState,
    snapshot: &ActiveSnapshot,
    output_height: usize,
    output_width: usize,
    active_elapsed: Duration,
    active_restart_count: usize,
) -> ViewScroll {
    let parser = state
        .vt_parsers
        .get_mut(&snapshot.name)
        .expect("active vt parser missing unexpectedly");
    let (mut rendered, _, max_vt) = vt_logs(
        parser,
        output_height.saturating_sub(1).max(1),
        output_width.max(1),
        snapshot.stored_offset,
        snapshot.is_follow,
    );
    if let Some(buffer) = state.logs_for(&snapshot.name) {
        rendered.extend(
            buffer
                .iter()
                .filter(|entry| matches!(entry.kind, LogEntryKind::Exit))
                .cloned(),
        );
    }
    let lines = output_lines(
        &rendered,
        snapshot.name == "shell",
        active_elapsed,
        active_restart_count,
    );
    let visual_line_count = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .line_count(output_width.max(1).min(u16::MAX as usize) as u16);
    let trailing_offset = visual_line_count.saturating_sub(output_height.max(1));
    let max_offset = max_vt.saturating_add(trailing_offset);
    let clamped = if snapshot.is_follow {
        max_offset
    } else {
        snapshot.stored_offset.min(max_offset)
    };
    state.set_scroll_offset_for(&snapshot.name, clamped);
    ViewScroll {
        logs: rendered,
        scroll_offset: clamped,
        max_offset,
        render_scroll_offset: if snapshot.is_follow {
            trailing_offset
        } else {
            clamped.saturating_sub(max_vt)
        },
        scrollbar_total: max_offset.saturating_add(1),
    }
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
    let visual_line_count = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .line_count(output_width.max(1).min(u16::MAX as usize) as u16);
    let max_offset = visual_line_count.saturating_sub(output_height);
    let clamped = if snapshot.is_follow {
        max_offset
    } else {
        snapshot.stored_offset.min(max_offset)
    };
    state.set_scroll_offset_for(&snapshot.name, clamped);
    ViewScroll {
        logs: rendered,
        scroll_offset: clamped,
        max_offset,
        render_scroll_offset: if snapshot.is_follow {
            max_offset
        } else {
            clamped
        },
        scrollbar_total: max_offset.saturating_add(1),
    }
}
