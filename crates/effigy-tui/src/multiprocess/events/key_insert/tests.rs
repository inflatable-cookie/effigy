use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::core::InputMode;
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
    state.set_follow_for("api", false);
    state.set_scroll_offset_for("api", 8);

    handle_insert_key(
        &KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
        &supervisor,
        &mut state,
        10,
    )
    .expect("page down");

    assert_eq!(state.scroll_offset_for("api"), 10);
    assert!(state.follow_for("api"));

    state
        .logs
        .get_mut("api")
        .unwrap()
        .push_back(crate::core::LogEntry {
            styles: None,
            kind: crate::core::LogEntryKind::Stdout,
            line: "incoming output".to_owned(),
        });
    let view = crate::multiprocess::view_model::build_active_view_model(&mut state, 5, 80, false);
    assert_eq!(view.scroll_offset, view.max_offset);
    assert_eq!(view.active_logs.last().unwrap().line, "incoming output");
}

#[test]
fn insert_mode_down_to_bottom_reenables_follow_for_incoming_output() {
    let supervisor = empty_supervisor();
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    state.input_mode = InputMode::Insert;
    state.set_follow_for("api", false);
    state.set_scroll_offset_for("api", 9);

    handle_insert_key(
        &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
        &supervisor,
        &mut state,
        10,
    )
    .expect("down");
    assert_eq!(state.scroll_offset_for("api"), 10);
    assert!(state.follow_for("api"));

    state
        .logs
        .get_mut("api")
        .unwrap()
        .push_back(crate::core::LogEntry {
            styles: None,
            kind: crate::core::LogEntryKind::Stdout,
            line: "incoming output".to_owned(),
        });
    let view = crate::multiprocess::view_model::build_active_view_model(&mut state, 5, 80, false);
    assert_eq!(view.scroll_offset, view.max_offset);
    assert_eq!(view.active_logs.last().unwrap().line, "incoming output");
}
