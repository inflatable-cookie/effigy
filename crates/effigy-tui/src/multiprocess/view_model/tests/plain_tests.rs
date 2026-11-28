use crate::multiprocess::view_model::build_active_view_model;

use super::state_with_logs;

#[test]
fn non_vt_view_clamps_scroll_offset() {
    let mut state = state_with_logs(20);
    state.scroll_offsets.insert("api".to_owned(), 999);
    state.follow_mode.insert("api".to_owned(), false);

    let view = build_active_view_model(&mut state, 5, 80, false);
    assert_eq!(view.max_offset, 16);
    assert_eq!(view.scroll_offset, 16);
    assert_eq!(view.render_scroll_offset, 16);
    assert_eq!(view.scrollbar_total, 17);
    assert!(!view.is_follow);
}

#[test]
fn non_vt_follow_mode_tracks_end() {
    let mut state = state_with_logs(12);
    state.scroll_offsets.insert("api".to_owned(), 0);
    state.follow_mode.insert("api".to_owned(), true);

    let view = build_active_view_model(&mut state, 5, 80, false);
    assert_eq!(view.max_offset, 8);
    assert_eq!(view.render_scroll_offset, 8);
    assert_eq!(view.scroll_offset, 8);
    assert_eq!(view.scrollbar_total, 9);
    assert!(view.is_follow);
    assert_eq!(state.scroll_offset_for("api"), 8);
}

#[test]
fn plain_follow_counts_wrapping_and_runtime_meta_and_keeps_up_one_line_from_bottom() {
    let mut state = state_with_logs(1);
    state.logs.get_mut("api").unwrap().front_mut().unwrap().line =
        "a long output line that wraps several times".to_owned();
    state.follow_mode.insert("api".to_owned(), true);

    let view = build_active_view_model(&mut state, 3, 10, false);
    assert!(view.max_offset > 0);
    assert_eq!(view.scroll_offset, view.max_offset);
    assert_eq!(view.render_scroll_offset, view.max_offset);
    assert_eq!(state.scroll_offset_for("api"), view.max_offset);
}
