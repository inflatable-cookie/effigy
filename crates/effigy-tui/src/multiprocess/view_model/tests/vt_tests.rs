use std::time::Duration;

use crate::multiprocess::view_model::build_active_view_model;

#[test]
fn vt_mode_clamps_scroll_offset_safely() {
    let mut state =
        crate::multiprocess::state::SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    let parser = state.vt_parsers.get_mut("api").expect("api vt parser");
    parser.process(b"test-one\r\n");
    parser.process(b"test-two\r\n");
    state.vt_saw_chunk.insert("api".to_owned(), true);
    state.scroll_offsets.insert("api".to_owned(), usize::MAX);
    state.follow_mode.insert("api".to_owned(), false);

    let view = build_active_view_model(&mut state, 3, 80, true);
    assert!(view.scroll_offset <= view.max_offset);
    assert!(view.scrollbar_total >= view.max_offset);
    assert!(view.active_elapsed >= Duration::from_millis(0));
}

#[test]
fn vt_follow_includes_appended_exit_rows_in_the_rendered_bottom() {
    use crate::core::{LogEntry, LogEntryKind};

    let mut state =
        crate::multiprocess::state::SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    let parser = state.vt_parsers.get_mut("api").expect("api vt parser");
    parser.process(b"one\r\ntwo\r\nthree\r\n");
    state.vt_saw_chunk.insert("api".to_owned(), true);
    state.logs.get_mut("api").unwrap().push_back(LogEntry {
        styles: None,
        kind: LogEntryKind::Exit,
        line: "code=0".to_owned(),
    });
    state.follow_mode.insert("api".to_owned(), true);

    let view = build_active_view_model(&mut state, 3, 80, true);
    assert_eq!(view.scroll_offset, view.max_offset);
    assert_eq!(view.scrollbar_total, view.max_offset + 1);
    assert!(view.render_scroll_offset <= u16::MAX as usize);
    assert_eq!(view.active_logs.last().unwrap().line, "code=0");
    assert_eq!(state.scroll_offset_for("api"), view.max_offset);
}
