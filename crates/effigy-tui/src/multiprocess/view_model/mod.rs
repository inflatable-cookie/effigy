use ratatui::text::Line;
use std::time::{Duration, Instant};

use super::state::SessionState;
use crate::core::LogEntry;

mod scroll;
mod snapshot;
#[cfg(test)]
mod tests;

use crate::multiprocess::render::panes::pinned_wait;
use scroll::build_scroll_view;
use snapshot::active_snapshot;

pub struct ActiveViewModel {
    pub active_process: String,
    pub active_logs: Vec<LogEntry>,
    pub active_output_lines: Option<Vec<Line<'static>>>,
    pub active_vt: bool,
    pub scroll_offset: usize,
    pub max_offset: usize,
    pub render_scroll_offset: usize,
    pub scrollbar_total: usize,
    pub is_follow: bool,
    pub shell_cursor: Option<(u16, u16)>,
    pub active_elapsed: Duration,
    pub active_restart_count: usize,
    pub active_output_seen: bool,
}

pub fn build_active_view_model(
    state: &mut SessionState,
    output_height: usize,
    output_width: usize,
    vt_emulator_enabled: bool,
) -> ActiveViewModel {
    let snapshot = active_snapshot(state);
    let now = Instant::now();
    let active_elapsed = state
        .process_started_at_for(&snapshot.name)
        .map(|started| now.saturating_duration_since(started))
        .unwrap_or_default();
    let active_restart_count = snapshot.restart_count;
    // The pinned wait banner takes the top row the renderer draws, so the
    // scroll math sees one row fewer (effigy#1407).
    let banner_rows = usize::from(
        pinned_wait(
            snapshot.output_seen,
            &state.exit_states,
            &snapshot.name,
            state.entry_waits.get(&snapshot.name),
        )
        .is_some(),
    );
    let scroll = build_scroll_view(
        state,
        &snapshot,
        output_height.saturating_sub(banner_rows),
        output_width,
        vt_emulator_enabled,
        active_elapsed,
        active_restart_count,
    );
    let shell_cursor = if scroll.shell_cursor.is_some() || snapshot.vt_has_chunks {
        scroll.shell_cursor
    } else if snapshot.name == "shell" && vt_emulator_enabled {
        state
            .vt_parser_for(&snapshot.name)
            .map(|parser| parser.screen().cursor_position())
    } else {
        None
    };
    ActiveViewModel {
        active_process: snapshot.name,
        active_logs: scroll.logs,
        active_output_lines: scroll.output_lines,
        active_vt: vt_emulator_enabled && snapshot.vt_has_chunks,
        scroll_offset: scroll.scroll_offset,
        max_offset: scroll.max_offset,
        render_scroll_offset: scroll.render_scroll_offset,
        scrollbar_total: scroll.scrollbar_total,
        is_follow: snapshot.is_follow,
        shell_cursor,
        active_elapsed,
        active_restart_count,
        active_output_seen: snapshot.output_seen,
    }
}
