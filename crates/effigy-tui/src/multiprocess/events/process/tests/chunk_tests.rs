use effigy_process::ProcessEventKind;

use super::super::handle_chunk_event;
use super::{diagnostics, process_event, state_with_process, state_with_vt_process};

#[test]
fn chunk_event_marks_output_and_sets_vt_chunk_seen_for_vt_process() {
    let mut state = state_with_vt_process("api");
    let mut diagnostics = diagnostics();
    let event = process_event(
        "api",
        ProcessEventKind::StdoutChunk,
        "",
        Some(b"hello\r\n".to_vec()),
    );

    handle_chunk_event(&event, &mut state, &mut diagnostics, true);

    assert!(state.output_seen_for("api"));
    assert!(state.vt_saw_chunk_for("api"));
}

#[test]
fn chunk_event_for_plain_process_only_marks_output_seen() {
    let mut state = state_with_process("api");
    let mut diagnostics = diagnostics();
    let event = process_event(
        "api",
        ProcessEventKind::StderrChunk,
        "",
        Some(b"err\r\n".to_vec()),
    );

    handle_chunk_event(&event, &mut state, &mut diagnostics, true);

    assert!(state.output_seen_for("api"));
    assert!(!state.vt_saw_chunk_for("api"));
}

#[test]
fn live_chunks_update_cached_filled_vt_history_without_rebuilding_it() {
    use crate::multiprocess::view_model::build_active_view_model;

    let mut state = state_with_vt_process("api");
    let mut diagnostics = diagnostics();
    let mut output = String::with_capacity(10_100 * 13);
    for index in 0..10_100 {
        output.push_str(&format!("line-{index:05}\r\n"));
    }
    let initial = process_event(
        "api",
        ProcessEventKind::StdoutChunk,
        "",
        Some(output.into_bytes()),
    );
    handle_chunk_event(&initial, &mut state, &mut diagnostics, true);
    let view = build_active_view_model(&mut state, 20, 80, true);
    assert!(view.max_offset > 0);
    let cache = state.vt_history_cache.get("api").expect("VT history cache");
    assert_eq!(cache.history_build_count(), 1);
    let initial_measure_count = cache.visual_line_measure_count();

    for index in 0..4 {
        let chunk = process_event(
            "api",
            ProcessEventKind::StdoutChunk,
            "",
            Some(format!("live-{index}\r\n").into_bytes()),
        );
        handle_chunk_event(&chunk, &mut state, &mut diagnostics, true);
        assert!(
            state.vt_history_cache.contains_key("api"),
            "ordinary output chunks keep the VT history cache"
        );
        let view = build_active_view_model(&mut state, 20, 80, true);
        assert_eq!(view.scroll_offset, view.max_offset);
        let marker = format!("live-{index}");
        assert!(
            view.active_logs
                .iter()
                .any(|entry| entry.line.contains(&marker)),
            "followed output includes {marker}"
        );
    }

    let cache = state.vt_history_cache.get("api").expect("cached history");
    assert_eq!(
        cache.history_build_count(),
        1,
        "ordinary chunks retain history"
    );
    assert!(
        cache.visual_line_measure_count() - initial_measure_count <= 100,
        "live chunks should only rewrap changed rows, measured {} lines",
        cache.visual_line_measure_count() - initial_measure_count
    );
}

#[test]
fn bottom_row_wrap_reconciles_full_vt_history_without_a_newline() {
    use crate::multiprocess::view_model::build_active_view_model;
    use crate::terminal_text::config::VT_PARSER_SCROLLBACK;

    let mut state = state_with_vt_process("api");
    let mut diagnostics = diagnostics();
    let mut output = String::with_capacity(9_999 * 13);
    for index in 0..9_999 {
        output.push_str(&format!("line-{index:05}\r\n"));
    }
    output.push_str("\x1b[100;1H\x1b[");
    let initial = process_event(
        "api",
        ProcessEventKind::StdoutChunk,
        "",
        Some(output.into_bytes()),
    );
    handle_chunk_event(&initial, &mut state, &mut diagnostics, true);
    let mut view = build_active_view_model(&mut state, 5, 80, true);
    let initial_max_offset = view.max_offset;
    assert!(initial_max_offset > 9_000);

    state.set_follow_for("api", false);
    state.set_scroll_offset_for("api", 0);
    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(view
        .active_logs
        .iter()
        .any(|entry| entry.line.contains("line-00000")));

    let split_csi_final = process_event(
        "api",
        ProcessEventKind::StdoutChunk,
        "",
        Some(b"1S".to_vec()),
    );
    handle_chunk_event(&split_csi_final, &mut state, &mut diagnostics, true);

    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(view
        .active_logs
        .iter()
        .all(|entry| !entry.line.contains("line-00000")));
    state.set_scroll_offset_for("api", VT_PARSER_SCROLLBACK - 1);
    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(
        view.active_logs
            .iter()
            .any(|entry| entry.line.contains("line-08000")),
        "a CSI prefix received before the first view remains tracked and its final byte scrolls history"
    );

    let wrapped_write = process_event(
        "api",
        ProcessEventKind::StdoutChunk,
        "",
        Some(b"\x1b[2000;240HXY".to_vec()),
    );
    handle_chunk_event(&wrapped_write, &mut state, &mut diagnostics, true);
    state.set_scroll_offset_for("api", 0);
    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(view
        .active_logs
        .iter()
        .all(|entry| !entry.line.contains("line-00000")));
    state.set_scroll_offset_for("api", VT_PARSER_SCROLLBACK - 1);
    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(
        view.active_logs
            .iter()
            .any(|entry| entry.line.contains("line-08001")),
        "cursor positioning and a wrapping write in one chunk reconcile full history"
    );

    let wide_write = process_event(
        "api",
        ProcessEventKind::StdoutChunk,
        "",
        Some("\x1b[2000;240H界".as_bytes().to_vec()),
    );
    handle_chunk_event(&wide_write, &mut state, &mut diagnostics, true);
    state.set_scroll_offset_for("api", 0);
    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(view
        .active_logs
        .iter()
        .all(|entry| !entry.line.contains("line-00000")));
    state.set_scroll_offset_for("api", VT_PARSER_SCROLLBACK - 1);
    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(
        view.active_logs
            .iter()
            .any(|entry| entry.line.contains("line-08002")),
        "a two-cell character at the last column reconciles full history"
    );

    let scroll_up = process_event(
        "api",
        ProcessEventKind::StdoutChunk,
        "",
        Some(b"\x1b[1S".to_vec()),
    );
    handle_chunk_event(&scroll_up, &mut state, &mut diagnostics, true);
    state.set_scroll_offset_for("api", 0);
    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(view
        .active_logs
        .iter()
        .all(|entry| !entry.line.contains("line-00000")));

    state.set_scroll_offset_for("api", VT_PARSER_SCROLLBACK - 1);
    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(
        view.active_logs
            .iter()
            .any(|entry| entry.line.contains("line-08003")),
        "CSI S scrolls screen rows into retained history"
    );
    assert!(view.max_offset >= initial_max_offset);
}

#[test]
fn non_scrolling_update_preserves_repeated_vt_history_rows() {
    use crate::multiprocess::view_model::build_active_view_model;

    let mut state = state_with_vt_process("api");
    let mut diagnostics = diagnostics();
    let mut output = String::from("OLDEST-MARKER\r\n");
    for _ in 0..2_999 {
        output.push_str("same-row\r\n");
    }
    let initial = process_event(
        "api",
        ProcessEventKind::StdoutChunk,
        "",
        Some(output.into_bytes()),
    );
    handle_chunk_event(&initial, &mut state, &mut diagnostics, true);
    let mut view = build_active_view_model(&mut state, 5, 80, true);
    let max_offset = view.max_offset;
    assert!(max_offset > 0);

    state.set_follow_for("api", false);
    state.set_scroll_offset_for("api", 0);
    view = build_active_view_model(&mut state, 5, 80, true);
    assert!(
        view.active_logs
            .iter()
            .any(|entry| entry.line.contains("OLDEST-MARKER")),
        "oldest row is present before the screen update"
    );

    let update = process_event(
        "api",
        ProcessEventKind::StdoutChunk,
        "",
        Some(b"\x1b[2000;1Hchanged".to_vec()),
    );
    handle_chunk_event(&update, &mut state, &mut diagnostics, true);
    view = build_active_view_model(&mut state, 5, 80, true);

    assert_eq!(view.max_offset, max_offset);
    assert!(
        view.active_logs
            .iter()
            .any(|entry| entry.line.contains("OLDEST-MARKER")),
        "a write without a scrolling newline preserves the oldest history row"
    );
}
