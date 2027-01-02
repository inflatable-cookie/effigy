use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::core::InputMode;
use crate::multiprocess::events::output_fixture::assert_scroll_to_bottom_reenables_follow;
use crate::multiprocess::events::LoopControl;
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

fn assert_command_scroll_to_bottom_reenables_follow(
    keys: (KeyCode, KeyCode),
    scrolled: usize,
    head: &str,
) {
    let mut state = SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    assert_scroll_to_bottom_reenables_follow(
        &mut state,
        |key, state, max| {
            handle_command_key(&KeyEvent::new(key, KeyModifiers::NONE), state, max)
                .expect("command key");
        },
        keys,
        scrolled,
        head,
    );
}

#[test]
fn command_key_page_down_to_bottom_reenables_follow() {
    assert_command_scroll_to_bottom_reenables_follow(
        (KeyCode::PageUp, KeyCode::PageDown),
        10,
        "page-down head",
    );
}

#[test]
fn command_key_down_to_bottom_reenables_follow_for_incoming_output() {
    assert_command_scroll_to_bottom_reenables_follow((KeyCode::Up, KeyCode::Down), 1, "down head");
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
    let view = build_active_view_model(&mut state, 3, 10);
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
