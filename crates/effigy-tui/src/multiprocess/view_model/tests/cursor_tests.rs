use crate::multiprocess::view_model::build_active_view_model;

#[test]
fn shell_cursor_is_reported_only_for_shell() {
    let mut shell_state =
        crate::multiprocess::state::SessionState::new(vec!["shell".to_owned()], 2000, 240, 8000);
    let shell_view = build_active_view_model(&mut shell_state, 5, 80);
    assert!(shell_view.shell_cursor.is_some());

    let mut api_state =
        crate::multiprocess::state::SessionState::new(vec!["api".to_owned()], 2000, 240, 8000);
    let api_view = build_active_view_model(&mut api_state, 5, 80);
    assert!(api_view.shell_cursor.is_none());
}
