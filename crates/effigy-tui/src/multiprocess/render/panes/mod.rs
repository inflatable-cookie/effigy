use std::collections::HashMap;
use std::time::Duration;

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap};
use ratatui::Frame;

use super::super::state::ProcessStartupState;
use crate::core::{InputMode, LogEntry, ProcessExitState};
use crate::waits::EntryState;

mod input;
pub(crate) mod output;
mod shell_cursor;
#[cfg(test)]
mod tests;

use input::render_input_pane_impl;
use output::{output_lines, waiting_for_output_lines};
pub(crate) use output::{pinned_wait, pinned_wait_line};
use shell_cursor::{shell_cursor_position, should_show_output_scrollbar, should_show_shell_caret};

pub(crate) struct OutputPaneRenderArgs<'a> {
    pub(crate) active_logs: &'a [LogEntry],
    pub(crate) active_output_lines: Option<&'a [Line<'static>]>,
    pub(crate) scroll_offset: usize,
    pub(crate) max_offset: usize,
    pub(crate) render_scroll_offset: usize,
    pub(crate) scrollbar_total: usize,
    pub(crate) active_process: &'a str,
    pub(crate) active_startup_state: ProcessStartupState,
    // Forwarded by callers; the previous render branched on this but the
    // two branches converged to identical output. Kept on the struct so
    // call sites compile unchanged; reintroduce a real consumer if the
    // branches need to diverge again.
    #[allow(dead_code)]
    pub(crate) active_vt: bool,
    pub(crate) process_name: &'a str,
    pub(crate) shell_capture_mode: bool,
    pub(crate) active_output_seen: bool,
    pub(crate) spinner_tick: usize,
    pub(crate) active_elapsed: Duration,
    pub(crate) active_restart_count: usize,
    pub(crate) exit_states: &'a HashMap<String, ProcessExitState>,
    pub(crate) shell_cursor: Option<(u16, u16)>,
    /// The active entry's own wait, when the session publishes one.
    pub(crate) active_entry_wait: Option<&'a EntryState>,
}

pub(crate) fn render_output_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    args: OutputPaneRenderArgs<'_>,
) {
    let OutputPaneRenderArgs {
        active_logs,
        active_output_lines,
        scroll_offset,
        max_offset,
        render_scroll_offset,
        scrollbar_total,
        active_process,
        active_startup_state,
        active_vt: _,
        process_name,
        shell_capture_mode,
        active_output_seen,
        spinner_tick,
        active_elapsed,
        active_restart_count,
        exit_states,
        shell_cursor,
        active_entry_wait,
    } = args;
    let active_is_shell = active_process == "shell";
    // A starting process that is already printing keeps its live wait on the
    // top row; the build output scrolls in the rows beneath it (effigy#1407).
    let (pinned_banner, area) = match pinned_wait(
        active_output_seen,
        exit_states,
        process_name,
        active_entry_wait,
    ) {
        Some(entry) if area.height > 0 => (
            Some((entry, Rect { height: 1, ..area })),
            Rect {
                y: area.y.saturating_add(1),
                height: area.height - 1,
                ..area
            },
        ),
        _ => (None, area),
    };
    if let Some((entry, banner_area)) = pinned_banner {
        frame.render_widget(Paragraph::new(pinned_wait_line(entry)), banner_area);
    }
    let content_area = Rect {
        width: area.width.saturating_sub(1),
        ..area
    };
    let scrollbar_area = Rect {
        x: area.x.saturating_add(area.width.saturating_sub(1)),
        width: u16::from(area.width > 0),
        ..area
    };
    let output_height = content_area.height as usize;
    let lines = active_output_lines.map_or_else(
        || {
            output_lines(
                active_logs,
                active_is_shell,
                active_elapsed,
                active_restart_count,
            )
        },
        <[Line<'static>]>::to_vec,
    );

    let shell_inactive_style = if active_is_shell && !shell_capture_mode {
        Style::default()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::DIM)
    } else {
        Style::default()
    };
    let logs = if !active_output_seen && !exit_states.contains_key(process_name) {
        Paragraph::new(waiting_for_output_lines(
            spinner_tick,
            active_elapsed,
            active_restart_count,
            active_startup_state,
            active_entry_wait,
        ))
        .style(shell_inactive_style)
    } else {
        Paragraph::new(lines)
            .style(shell_inactive_style)
            .scroll((render_scroll_offset.min(u16::MAX as usize) as u16, 0))
            .wrap(Wrap { trim: false })
    };
    frame.render_widget(logs, content_area);

    if active_is_shell && shell_capture_mode && should_show_shell_caret(spinner_tick) {
        if let Some((cursor_x, cursor_y)) = shell_cursor_position(content_area, shell_cursor) {
            frame.set_cursor_position((cursor_x, cursor_y));
        }
    }

    if should_show_output_scrollbar(active_output_seen, exit_states, process_name) {
        let mut scrollbar_state = ScrollbarState::new(scrollbar_total.max(1))
            .viewport_content_length(output_height.max(1))
            .position(scroll_offset.min(max_offset));
        frame.render_stateful_widget(
            Scrollbar::default().orientation(ScrollbarOrientation::VerticalRight),
            scrollbar_area,
            &mut scrollbar_state,
        );
    }
}

pub(super) fn render_input_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    active_is_shell: bool,
    input_mode: InputMode,
    input_line: &str,
) {
    render_input_pane_impl(frame, area, active_is_shell, input_mode, input_line);
}
