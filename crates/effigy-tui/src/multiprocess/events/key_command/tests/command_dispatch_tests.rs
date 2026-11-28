use std::collections::HashMap;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;

use crate::core::{InputMode, LogEntry, LogEntryKind, ProcessExitState};
use crate::multiprocess::events::LoopControl;
use crate::multiprocess::render::panes::{render_output_pane, OutputPaneRenderArgs};
use crate::multiprocess::state::ProcessStartupState;
use crate::multiprocess::state::SessionState;
use crate::multiprocess::view_model::build_active_view_model;

use super::super::handle_command_key;

#[test]
fn command_key_i_enters_insert_mode_for_non_shell_tabs() {
    let mut state = SessionState::new(vec!["api".to_owned(), "shell".to_owned()], 2000, 240, 8000);
    state.active_index = 0;
    state.input_mode = InputMode::Command;
    state.show_help = true;
    state.show_options = true;

    let control = handle_command_key(
        &KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
        &mut state,
        10,
    )
    .expect("handle command key");

    assert!(matches!(control, LoopControl::Continue));
    assert_eq!(state.input_mode, InputMode::Insert);
    assert!(!state.show_help);
    assert!(!state.show_options);
}

#[test]
fn command_key_end_enables_follow_and_jumps_to_max_offset() {
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    state.set_follow_for("api", false);
    state.set_scroll_offset_for("api", 2);

    let control = handle_command_key(
        &KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
        &mut state,
        42,
    )
    .expect("handle command key");

    assert!(matches!(control, LoopControl::Continue));
    assert!(state.follow_for("api"));
    assert_eq!(state.scroll_offset_for("api"), 42);
}

#[test]
fn command_key_page_down_to_bottom_reenables_follow() {
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    seed_scrollable_output(&mut state);
    let initial_max = build_active_view_model(&mut state, 5, 80, false).max_offset;
    assert!(initial_max > 10);
    handle_command_key(
        &KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        &mut state,
        initial_max,
    )
    .expect("page up");
    assert!(!state.follow_for("api"));
    assert_eq!(state.scroll_offset_for("api"), initial_max - 10);

    handle_command_key(
        &KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        &mut state,
        initial_max,
    )
    .expect("page down");

    assert_eq!(state.scroll_offset_for("api"), initial_max);
    assert!(state.follow_for("api"));
    append_output(&mut state, "page-down head", 12);
    let view = build_active_view_model(&mut state, 5, 80, false);
    assert!(view.max_offset > initial_max);
    assert_eq!(view.scroll_offset, view.max_offset);
    assert_eq!(view.render_scroll_offset, view.max_offset);
    assert_eq!(view.active_logs.last().unwrap().line, "page-down head 11");
    assert_rendered_head(&view, "page-down head 11");
}

#[test]
fn command_key_down_to_bottom_reenables_follow_for_incoming_output() {
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    seed_scrollable_output(&mut state);
    let initial = build_active_view_model(&mut state, 5, 80, false);
    let initial_max = initial.max_offset;
    assert!(initial_max > 0);
    handle_command_key(
        &KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        &mut state,
        initial_max,
    )
    .expect("scroll up");
    assert!(!state.follow_for("api"));
    assert_eq!(state.scroll_offset_for("api"), initial_max - 1);

    handle_command_key(
        &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        &mut state,
        initial_max,
    )
    .expect("down");
    assert_eq!(state.scroll_offset_for("api"), initial_max);
    assert!(state.follow_for("api"));

    append_output(&mut state, "down head", 12);
    let view = build_active_view_model(&mut state, 5, 80, false);
    assert!(view.max_offset > initial_max);
    assert_eq!(view.scroll_offset, view.max_offset);
    assert_eq!(view.render_scroll_offset, view.max_offset);
    assert_eq!(view.active_logs.last().unwrap().line, "down head 11");
    assert_rendered_head(&view, "down head 11");
}

#[test]
fn command_key_up_from_wrapped_follow_position_moves_one_visual_line() {
    use crate::core::{LogEntry, LogEntryKind};
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    state.logs.get_mut("api").unwrap().push_back(LogEntry {
        styles: None,
        kind: LogEntryKind::Stdout,
        line: "a long output line that wraps several times".to_owned(),
    });
    state.set_follow_for("api", true);
    let view = build_active_view_model(&mut state, 3, 10, false);
    assert!(view.max_offset > 0);
    assert_eq!(view.scroll_offset, view.max_offset);

    handle_command_key(
        &KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        &mut state,
        view.max_offset,
    )
    .expect("scroll up");

    assert_eq!(state.scroll_offset_for("api"), view.max_offset - 1);
    assert!(!state.follow_for("api"));
}

fn seed_scrollable_output(state: &mut SessionState) {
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

fn append_output(state: &mut SessionState, prefix: &str, count: usize) {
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

fn assert_rendered_head(view: &crate::multiprocess::view_model::ActiveViewModel, head: &str) {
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
