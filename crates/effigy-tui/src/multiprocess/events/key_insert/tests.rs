use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use ratatui::Terminal;

use crate::core::ProcessExitState;
use crate::core::{InputMode, LogEntry, LogEntryKind};
use crate::multiprocess::render::panes::{render_output_pane, OutputPaneRenderArgs};
use crate::multiprocess::state::ProcessStartupState;
use crate::multiprocess::view_model::build_active_view_model;
use effigy_process::ProcessSupervisor;

use super::{handle_insert_key, SessionState};

fn empty_supervisor() -> ProcessSupervisor {
    ProcessSupervisor::spawn(PathBuf::from("."), Vec::new()).expect("spawn empty supervisor")
}

#[test]
fn insert_mode_char_backspace_and_escape_update_input_state() {
    let supervisor = empty_supervisor();
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    state.input_mode = InputMode::Insert;

    handle_insert_key(
        &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
        &supervisor,
        &mut state,
        0,
    )
    .expect("insert char");
    assert_eq!(state.input_line, "x");

    handle_insert_key(
        &KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        &supervisor,
        &mut state,
        0,
    )
    .expect("backspace");
    assert!(state.input_line.is_empty());

    state.input_mode = InputMode::Insert;
    handle_insert_key(
        &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
        &supervisor,
        &mut state,
        0,
    )
    .expect("escape to command");
    assert_eq!(state.input_mode, InputMode::Command);
}

#[test]
fn insert_mode_enter_with_non_empty_line_clears_buffer_after_send() {
    let supervisor = empty_supervisor();
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    state.input_mode = InputMode::Insert;
    state.input_line = "run now".to_owned();

    handle_insert_key(
        &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        &supervisor,
        &mut state,
        0,
    )
    .expect("enter send");

    assert!(state.input_line.is_empty());
}

#[test]
fn insert_mode_scroll_down_to_bottom_reenables_follow() {
    let supervisor = empty_supervisor();
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    state.input_mode = InputMode::Insert;
    seed_scrollable_output(&mut state);
    let initial_max = build_active_view_model(&mut state, 5, 80, false).max_offset;
    assert!(initial_max > 10);
    handle_insert_key(
        &KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
        &supervisor,
        &mut state,
        initial_max,
    )
    .expect("page up");
    assert!(!state.follow_for("api"));
    assert_eq!(state.scroll_offset_for("api"), initial_max - 10);

    handle_insert_key(
        &KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        &supervisor,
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
fn insert_mode_down_to_bottom_reenables_follow_for_incoming_output() {
    let supervisor = empty_supervisor();
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    state.input_mode = InputMode::Insert;
    seed_scrollable_output(&mut state);
    let initial_max = build_active_view_model(&mut state, 5, 80, false).max_offset;
    assert!(initial_max > 0);
    handle_insert_key(
        &KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
        &supervisor,
        &mut state,
        initial_max,
    )
    .expect("scroll up");
    assert!(!state.follow_for("api"));
    assert_eq!(state.scroll_offset_for("api"), initial_max - 1);

    handle_insert_key(
        &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        &supervisor,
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
