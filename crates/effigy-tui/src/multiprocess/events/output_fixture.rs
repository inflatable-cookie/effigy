//! Output-pane fixtures shared by the key handler tests.

use std::collections::HashMap;
use std::time::Duration;

use crossterm::event::KeyCode;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;

use crate::core::{LogEntry, LogEntryKind, ProcessExitState};
use crate::multiprocess::render::panes::{render_output_pane, OutputPaneRenderArgs};
use crate::multiprocess::state::{ProcessStartupState, SessionState};
use crate::multiprocess::view_model::build_active_view_model;

pub(super) fn seed_scrollable_output(state: &mut SessionState) {
    state.output_seen.insert("api".to_owned(), true);
    state.set_follow_for("api", true);
    state
        .logs
        .get_mut("api")
        .unwrap()
        .extend((0..20).map(|index| LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: format!("initial output {index}"),
        }));
}

pub(super) fn append_output(state: &mut SessionState, prefix: &str, count: usize) {
    state
        .logs
        .get_mut("api")
        .unwrap()
        .extend((0..count).map(|index| LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: format!("{prefix} {index}"),
        }));
}

pub(super) fn assert_rendered_head(
    view: &crate::multiprocess::view_model::ActiveViewModel,
    head: &str,
) {
    let exits = HashMap::<String, ProcessExitState>::new();
    let mut terminal = Terminal::new(TestBackend::new(81, 5)).expect("test terminal");
    terminal
        .draw(|frame| {
            render_output_pane(
                frame,
                Rect::new(0, 0, 81, 5),
                OutputPaneRenderArgs {
                    active_logs: &view.active_logs,
                    active_output_lines: view.active_output_lines.as_deref(),
                    scroll_offset: view.scroll_offset,
                    max_offset: view.max_offset,
                    render_scroll_offset: view.render_scroll_offset,
                    scrollbar_total: view.scrollbar_total,
                    active_process: "api",
                    active_startup_state: ProcessStartupState::Running,
                    active_vt: false,
                    process_name: "api",
                    shell_capture_mode: false,
                    active_output_seen: true,
                    spinner_tick: 0,
                    active_elapsed: Duration::ZERO,
                    active_restart_count: 0,
                    exit_states: &exits,
                    shell_cursor: None,
                    active_entry_wait: None,
                },
            );
        })
        .expect("render output frame");
    let buffer = terminal.backend().buffer();
    let bottom = (0..80)
        .map(|column| buffer[(column, 4)].symbol())
        .collect::<String>();
    assert!(bottom.contains(head), "bottom row was {bottom:?}");
}

/// Scroll back `scrolled` rows with `up`, return to the bottom with `down`,
/// and check that follow resumes so the next output shows on the bottom row.
/// `press` delivers one key, given the scroll bound, to the handler under test.
pub(super) fn assert_scroll_to_bottom_reenables_follow(
    state: &mut SessionState,
    mut press: impl FnMut(KeyCode, &mut SessionState, usize),
    (up, down): (KeyCode, KeyCode),
    scrolled: usize,
    head: &str,
) {
    seed_scrollable_output(state);
    let initial_max = build_active_view_model(state, 5, 80).max_offset;
    assert!(initial_max > scrolled);
    press(up, state, initial_max);
    assert!(!state.follow_for("api"));
    assert_eq!(state.scroll_offset_for("api"), initial_max - scrolled);

    press(down, state, initial_max);
    assert_eq!(state.scroll_offset_for("api"), initial_max);
    assert!(state.follow_for("api"));

    append_output(state, head, 12);
    let view = build_active_view_model(state, 5, 80);
    assert!(view.max_offset > initial_max);
    assert_eq!(view.scroll_offset, view.max_offset);
    assert_eq!(view.render_scroll_offset, 0);
    assert_eq!(view.active_logs.last().unwrap().line, format!("{head} 11"));
    assert_rendered_head(&view, &format!("{head} 11"));
}
