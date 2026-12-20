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
    assert_eq!(view.render_scroll_offset, 0);
    assert_eq!(view.scrollbar_total, 17);
    assert!(!view.is_follow);
}

/// The path a managed tab takes: typed writer output in, rendered lines out.
#[test]
fn producer_colour_wins_and_only_plain_lines_are_highlighted() {
    use effigy_core::terminal_text::{StyledChunk, StyledSpan};
    use ratatui::style::{Color, Style};
    let span = |text: &str, style| StyledSpan {
        text: text.into(),
        style,
    };
    let magenta = Style::default().fg(Color::Magenta);
    for (process, highlighted) in [("api", true), ("shell", false)] {
        let mut state =
            crate::multiprocess::state::SessionState::new(vec![process.to_owned()], 40, 120, 500);
        crate::terminal_text::ingest_styled_chunk(
            state.logs.get_mut(process).unwrap(),
            StyledChunk {
                offset: 0,
                spans: vec![
                    span("vite", magenta),
                    span(" ERROR styled\nERROR plain\n", Style::default()),
                ],
            },
        );
        let view = build_active_view_model(&mut state, 10, 80, false);
        let lines = view.active_output_lines.unwrap();
        let [.., styled, plain] = lines.as_slice() else {
            panic!("two log lines");
        };
        assert_eq!(styled.spans[0].style, magenta);
        assert_eq!(styled.spans[1].content, " ERROR styled");
        assert_eq!(styled.spans[1].style, Style::default());
        let expected = if highlighted {
            Style::default().fg(Color::Red)
        } else {
            Style::default()
        };
        assert_eq!(plain.spans[0].style, expected, "{process}");
    }
}

#[test]
fn non_vt_follow_mode_tracks_end() {
    let mut state = state_with_logs(12);
    state.scroll_offsets.insert("api".to_owned(), 0);
    state.follow_mode.insert("api".to_owned(), true);

    let view = build_active_view_model(&mut state, 5, 80, false);
    assert_eq!(view.max_offset, 8);
    assert_eq!(view.render_scroll_offset, 0);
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
    assert!(view.render_scroll_offset < view.max_offset);
    assert_eq!(state.scroll_offset_for("api"), view.max_offset);
}

/// The pinned wait banner takes one row of the output window, so bottom-follow
/// and the scroll ceiling stay exact beneath it, and the row returns once the
/// wait clears (effigy#1407).
#[test]
fn a_pinned_wait_banner_takes_one_row_from_the_scroll_window() {
    use crate::waits::{EntryPhase, EntryState, WaitOn};

    let mut state = state_with_logs(20);
    state.output_seen.insert("api".to_owned(), true);
    state.follow_mode.insert("api".to_owned(), true);
    let without = build_active_view_model(&mut state, 5, 80, false);
    assert_eq!(without.max_offset, 16);

    state.entry_waits.insert(
        "api".to_owned(),
        EntryState {
            entry: "api".to_owned(),
            phase: EntryPhase::Starting,
            waiting_on: Some(WaitOn::Probe {
                probe: "GET / -> 200".to_owned(),
            }),
            not_started_because: None,
            detail: None,
            elapsed_ms: 4_000,
        },
    );
    let with_banner = build_active_view_model(&mut state, 5, 80, false);
    assert_eq!(with_banner.max_offset, 17);
    assert_eq!(with_banner.scroll_offset, 17);
    assert_eq!(state.scroll_offset_for("api"), 17);
    assert_eq!(with_banner.scrollbar_total, 18);

    state.entry_waits.remove("api");
    let cleared = build_active_view_model(&mut state, 5, 80, false);
    assert_eq!(cleared.max_offset, 16);
}
