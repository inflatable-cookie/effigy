use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::core::InputMode;
use crate::multiprocess::events::output_fixture::assert_scroll_to_bottom_reenables_follow;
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

fn assert_insert_scroll_to_bottom_reenables_follow(
    keys: (KeyCode, KeyCode),
    scrolled: usize,
    head: &str,
) {
    let supervisor = empty_supervisor();
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    state.input_mode = InputMode::Insert;
    assert_scroll_to_bottom_reenables_follow(
        &mut state,
        |key, state, max| {
            handle_insert_key(
                &KeyEvent::new(key, KeyModifiers::NONE),
                &supervisor,
                state,
                max,
            )
            .expect("insert key");
        },
        keys,
        scrolled,
        head,
    );
}

#[test]
fn insert_mode_scroll_down_to_bottom_reenables_follow() {
    assert_insert_scroll_to_bottom_reenables_follow(
        (KeyCode::PageUp, KeyCode::PageDown),
        10,
        "page-down head",
    );
}

#[test]
fn insert_mode_down_to_bottom_reenables_follow_for_incoming_output() {
    assert_insert_scroll_to_bottom_reenables_follow((KeyCode::Up, KeyCode::Down), 1, "down head");
}
