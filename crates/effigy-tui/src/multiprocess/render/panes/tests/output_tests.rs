use std::collections::HashMap;
use std::time::Duration;

use ratatui::backend::TestBackend;
use ratatui::layout::{Position, Rect};
use ratatui::Terminal;

use crate::core::{LogEntry, LogEntryKind};
use crate::multiprocess::state::{ProcessStartupState, SessionState};
use crate::multiprocess::view_model::{build_active_view_model, ActiveViewModel};

use super::super::output::{output_lines, waiting_for_output_lines};

fn render_view(view: &ActiveViewModel, active_process: &str) -> (Vec<String>, Vec<String>) {
    use crate::core::ProcessExitState;
    use crate::multiprocess::render::panes::{render_output_pane, OutputPaneRenderArgs};

    let exits = HashMap::<String, ProcessExitState>::new();
    let mut terminal = Terminal::new(TestBackend::new(11, 5)).expect("test terminal");
    terminal
        .draw(|frame| {
            render_output_pane(
                frame,
                Rect::new(0, 0, 11, 5),
                OutputPaneRenderArgs {
                    active_logs: &view.active_logs,
                    active_output_lines: view.active_output_lines.as_deref(),
                    scroll_offset: view.scroll_offset,
                    max_offset: view.max_offset,
                    render_scroll_offset: view.render_scroll_offset,
                    scrollbar_total: view.scrollbar_total,
                    active_process,
                    active_startup_state: ProcessStartupState::Running,
                    active_vt: false,
                    process_name: active_process,
                    shell_capture_mode: active_process == "shell",
                    active_output_seen: view.active_output_seen,
                    spinner_tick: 0,
                    active_elapsed: view.active_elapsed,
                    active_restart_count: view.active_restart_count,
                    exit_states: &exits,
                    shell_cursor: view.shell_cursor,
                    active_entry_wait: None,
                },
            );
        })
        .expect("render output pane");
    let buffer = terminal.backend().buffer();
    let output = (0..5)
        .map(|row| {
            (0..10)
                .map(|col| buffer[(col, row)].symbol())
                .collect::<String>()
        })
        .collect();
    let scrollbar = (0..5)
        .map(|row| buffer[(10, row)].symbol().to_owned())
        .collect();
    (output, scrollbar)
}

fn rendered_cursor_position(view: &ActiveViewModel, active_process: &str) -> Position {
    use crate::core::ProcessExitState;
    use crate::multiprocess::render::panes::{render_output_pane, OutputPaneRenderArgs};

    let exits = HashMap::<String, ProcessExitState>::new();
    let mut terminal = Terminal::new(TestBackend::new(11, 5)).expect("test terminal");
    terminal
        .draw(|frame| {
            render_output_pane(
                frame,
                Rect::new(0, 0, 11, 5),
                OutputPaneRenderArgs {
                    active_logs: &view.active_logs,
                    active_output_lines: view.active_output_lines.as_deref(),
                    scroll_offset: view.scroll_offset,
                    max_offset: view.max_offset,
                    render_scroll_offset: view.render_scroll_offset,
                    scrollbar_total: view.scrollbar_total,
                    active_process,
                    active_startup_state: ProcessStartupState::Running,
                    active_vt: true,
                    process_name: active_process,
                    shell_capture_mode: true,
                    active_output_seen: view.active_output_seen,
                    spinner_tick: 0,
                    active_elapsed: view.active_elapsed,
                    active_restart_count: view.active_restart_count,
                    exit_states: &exits,
                    shell_cursor: view.shell_cursor,
                    active_entry_wait: None,
                },
            );
        })
        .expect("render shell output pane");
    terminal.backend().cursor_position()
}

#[test]
fn plain_and_vt_view_models_drive_the_scrollbar_to_both_endpoints() {
    fn assert_endpoints(state: &mut SessionState, vt: bool, process: &str, bottom_marker: &str) {
        state.set_follow_for(process, false);
        state.set_scroll_offset_for(process, 0);
        let top_view = build_active_view_model(state, 5, 10, vt);
        let (_, top_bar) = render_view(&top_view, process);
        assert_eq!(top_bar[1], "█", "top track: {top_bar:?}");

        state.set_scroll_offset_for(process, top_view.max_offset / 2);
        let middle_view = build_active_view_model(state, 5, 10, vt);
        let (_, middle_bar) = render_view(&middle_view, process);
        let middle_thumb = middle_bar
            .iter()
            .position(|cell| cell == "█")
            .expect("middle scrollbar thumb");
        assert!(
            (1..3).contains(&middle_thumb),
            "middle track: {middle_bar:?}"
        );

        state.set_follow_for(process, true);
        let bottom_view = build_active_view_model(state, 5, 10, vt);
        let (bottom_output, bottom_bar) = render_view(&bottom_view, process);
        assert!(bottom_view.max_offset > 0);
        assert_eq!(bottom_bar[3], "█", "bottom track: {bottom_bar:?}");
        assert!(
            bottom_output.join("\n").contains("NEWEST"),
            "output: {bottom_output:?}"
        );
        assert!(
            bottom_output[4].contains(bottom_marker),
            "bottom row: {bottom_output:?}"
        );
    }

    let mut plain = SessionState::new(vec!["plain".to_owned()], 40, 40, 500);
    plain.output_seen.insert("plain".to_owned(), true);
    plain.logs.get_mut("plain").unwrap().extend([
        LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: "historical output that wraps in this pane".to_owned(),
        },
        LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: "NEWEST".to_owned(),
        },
    ]);
    assert_endpoints(&mut plain, false, "plain", "NEWEST");

    let mut vt = SessionState::new(vec!["vt".to_owned()], 3, 40, 500);
    vt.output_seen.insert("vt".to_owned(), true);
    vt.vt_saw_chunk.insert("vt".to_owned(), true);
    vt.vt_parsers
        .get_mut("vt")
        .unwrap()
        .process(b"BEGIN--1234567890--MIDDLE--abcdefghij--END\r\nNEWEST\r\n");
    vt.logs.get_mut("vt").unwrap().push_back(LogEntry {
        styles: None,
        kind: LogEntryKind::Exit,
        line: "final exit".to_owned(),
    });
    assert_endpoints(&mut vt, true, "vt", "final exit");
}

#[test]
fn fitting_content_renders_a_full_track_thumb() {
    let mut state = SessionState::new(vec!["plain".to_owned()], 40, 40, 500);
    state.output_seen.insert("plain".to_owned(), true);
    state.logs.get_mut("plain").unwrap().push_back(LogEntry {
        styles: None,
        kind: LogEntryKind::Stdout,
        line: "short".to_owned(),
    });
    let view = build_active_view_model(&mut state, 5, 10, false);
    assert_eq!(view.max_offset, 0);
    let (_, bar) = render_view(&view, "plain");
    assert_eq!(&bar[1..4], &["█", "█", "█"]);

    let mut vt = SessionState::new(vec!["vt".to_owned()], 3, 40, 500);
    vt.output_seen.insert("vt".to_owned(), true);
    vt.vt_saw_chunk.insert("vt".to_owned(), true);
    vt.vt_parsers.get_mut("vt").unwrap().process(b"short");
    let vt_view = build_active_view_model(&mut vt, 5, 10, true);
    assert_eq!(vt_view.max_offset, 0);
    let (_, vt_bar) = render_view(&vt_view, "vt");
    assert_eq!(&vt_bar[1..4], &["█", "█", "█"]);
}

#[test]
fn wrapped_vt_history_remains_reachable_across_visual_scroll_rows() {
    let mut state = SessionState::new(vec!["vt".to_owned()], 3, 40, 500);
    state.output_seen.insert("vt".to_owned(), true);
    state.vt_saw_chunk.insert("vt".to_owned(), true);
    state
        .vt_parsers
        .get_mut("vt")
        .unwrap()
        .process(b"BEGIN--1234567890--MIDDLE--abcdefghij--END\r\nNEWEST\r\n");

    let max_offset = build_active_view_model(&mut state, 5, 10, true).max_offset;
    let mut all_frames = String::new();
    for offset in 0..=max_offset {
        state.set_follow_for("vt", false);
        state.set_scroll_offset_for("vt", offset);
        let view = build_active_view_model(&mut state, 5, 10, true);
        let (rows, _) = render_view(&view, "vt");
        all_frames.push_str(&rows.join(""));
    }

    for marker in [
        "BEGIN",
        "1234567890",
        "MIDDLE",
        "abcdefghij",
        "END",
        "NEWEST",
    ] {
        assert!(
            all_frames.contains(marker),
            "missing {marker}: {all_frames}"
        );
    }
}

#[test]
fn vt_follow_renders_history_above_u16_range_from_a_cached_window() {
    let mut state = SessionState::new(vec!["vt".to_owned()], 40, 240, 8000);
    state.output_seen.insert("vt".to_owned(), true);
    state.vt_saw_chunk.insert("vt".to_owned(), true);
    let mut output = String::with_capacity(8_001 * 242);
    let filled_row = "x".repeat(233);
    for index in 0..8_000 {
        output.push_str(&format!("{index:04}-{filled_row}"));
        output.push_str("\r\n");
    }
    output.push_str("LATEST");
    state
        .vt_parsers
        .get_mut("vt")
        .unwrap()
        .process(output.as_bytes());

    let view = build_active_view_model(&mut state, 5, 10, true);
    assert!(view.max_offset > u16::MAX as usize);
    assert!(view.render_scroll_offset <= u16::MAX as usize);
    assert_eq!(view.scroll_offset, view.max_offset);
    let (rows, scrollbar) = render_view(&view, "vt");
    assert!(rows[4].contains("LATEST"), "bottom row: {rows:?}");
    assert_eq!(scrollbar[3], "█", "scrollbar: {scrollbar:?}");

    let cache = state.vt_history_cache.get("vt").expect("VT history cache");
    assert_eq!(cache.history_build_count(), 1);
    let next_frame = build_active_view_model(&mut state, 5, 10, true);
    assert_eq!(next_frame.max_offset, view.max_offset);
    assert_eq!(
        state
            .vt_history_cache
            .get("vt")
            .expect("cached history")
            .history_build_count(),
        1,
        "a redraw reuses the VT history rows"
    );
}

#[test]
fn plain_follow_renders_history_above_u16_range_from_a_bounded_window() {
    let mut state = SessionState::new(vec!["plain".to_owned()], 40, 40, 500);
    state.output_seen.insert("plain".to_owned(), true);
    let logs = state.logs.get_mut("plain").unwrap();
    for _ in 0..2_000 {
        logs.push_back(LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: "x".repeat(400),
        });
    }
    logs.push_back(LogEntry {
        styles: None,
        kind: LogEntryKind::Stdout,
        line: "LATEST".to_owned(),
    });

    let view = build_active_view_model(&mut state, 5, 10, false);
    assert!(view.max_offset > u16::MAX as usize);
    assert_eq!(view.scroll_offset, view.max_offset);
    assert!(view.render_scroll_offset <= u16::MAX as usize);
    let (rows, scrollbar) = render_view(&view, "plain");
    assert!(rows[4].contains("LATEST"), "bottom row: {rows:?}");
    assert_eq!(scrollbar[3], "█", "scrollbar: {scrollbar:?}");
}

#[test]
fn plain_follow_slices_a_single_line_past_the_u16_visual_offset_limit() {
    let mut state = SessionState::new(vec!["plain".to_owned()], 40, 40, 500);
    state.output_seen.insert("plain".to_owned(), true);
    let mut line = "x".repeat(800_000);
    line.push_str("LATEST");
    state.logs.get_mut("plain").unwrap().push_back(LogEntry {
        styles: None,
        kind: LogEntryKind::Stdout,
        line,
    });

    let view = build_active_view_model(&mut state, 5, 10, false);
    assert!(view.max_offset > u16::MAX as usize);
    assert_eq!(view.scroll_offset, view.max_offset);
    assert_eq!(view.render_scroll_offset, 0);
    let (rows, scrollbar) = render_view(&view, "plain");
    assert!(rows[4].contains("LATEST"), "bottom row: {rows:?}");
    assert_eq!(scrollbar[3], "█", "scrollbar: {scrollbar:?}");
}

#[test]
fn shell_capture_cursor_tracks_the_visible_prompt_after_scrollback() {
    let mut state = SessionState::new(vec!["shell".to_owned()], 40, 40, 500);
    state.output_seen.insert("shell".to_owned(), true);
    state.vt_saw_chunk.insert("shell".to_owned(), true);
    let parser = state.vt_parsers.get_mut("shell").unwrap();
    let mut shell_output = String::new();
    for index in 0..60 {
        shell_output.push_str(&format!("old-{index}\r\n"));
    }
    shell_output.push_str("PROMPT> ");
    parser.process(shell_output.as_bytes());

    let view = build_active_view_model(&mut state, 5, 10, true);
    let (rows, _) = render_view(&view, "shell");
    let cursor = rendered_cursor_position(&view, "shell");
    let local_cursor = view.shell_cursor.expect("visible shell cursor");
    assert_eq!(cursor, Position::new(local_cursor.1, local_cursor.0));
    assert!(
        rows[usize::from(local_cursor.0)].contains("PROMPT>"),
        "rows: {rows:?}; cursor: {local_cursor:?}; logs: {:?}",
        view.active_logs
            .iter()
            .map(|entry| entry.line.as_str())
            .collect::<Vec<_>>()
    );
    assert!(view.max_offset > 0, "fixture includes VT scrollback");

    state.set_follow_for("shell", false);
    state.set_scroll_offset_for("shell", 0);
    let scrolled_view = build_active_view_model(&mut state, 5, 10, true);
    assert_eq!(scrolled_view.scroll_offset, 0);
    assert_eq!(scrolled_view.shell_cursor, None);
}

#[test]
fn shell_capture_cursor_tracks_home_after_scrollback_is_cleared() {
    let mut state = SessionState::new(vec!["shell".to_owned()], 40, 40, 500);
    state.output_seen.insert("shell".to_owned(), true);
    state.vt_saw_chunk.insert("shell".to_owned(), true);
    let parser = state.vt_parsers.get_mut("shell").unwrap();
    let mut shell_output = String::new();
    for index in 0..60 {
        shell_output.push_str(&format!("old-{index}\r\n"));
    }
    parser.process(shell_output.as_bytes());
    let _ = build_active_view_model(&mut state, 5, 10, true);

    state
        .vt_parsers
        .get_mut("shell")
        .unwrap()
        .process(b"\x1b[2J\x1b[HPROMPT>");
    let view = build_active_view_model(&mut state, 5, 10, true);
    let (rows, _) = render_view(&view, "shell");
    let cursor = rendered_cursor_position(&view, "shell");
    let local_cursor = view.shell_cursor.expect("home cursor remains visible");
    assert_eq!(cursor, Position::new(local_cursor.1, local_cursor.0));
    assert!(rows[usize::from(local_cursor.0)].contains("PROMPT>"));
}

#[test]
fn output_lines_include_runtime_meta_for_non_shell_processes() {
    let logs = vec![
        LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: "hello".to_owned(),
        },
        LogEntry {
            styles: None,
            kind: LogEntryKind::Stderr,
            line: "oops".to_owned(),
        },
        LogEntry {
            styles: None,
            kind: LogEntryKind::Exit,
            line: "code=1".to_owned(),
        },
    ];

    let lines = output_lines(&logs, false, Duration::from_secs(2), 0);
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0].spans[0].content.as_ref(), "started: ");
    assert_eq!(lines[2].spans[0].content.as_ref(), "oops");
    assert_eq!(lines[3].spans[0].content.as_ref(), "[exit] ");
}

#[test]
fn output_lines_render_stderr_lines_plainly() {
    let logs = vec![
        LogEntry {
            styles: None,
            kind: LogEntryKind::Stderr,
            line: "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.25s"
                .to_owned(),
        },
        LogEntry {
            styles: None,
            kind: LogEntryKind::Stderr,
            line: "     Running `target/debug/acme-api`".to_owned(),
        },
    ];

    let lines = output_lines(&logs, false, Duration::from_secs(2), 0);
    assert_eq!(lines.len(), 3);
    assert_eq!(
        lines[1].spans[0].content.as_ref(),
        "    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.25s"
    );
    assert_eq!(
        lines[2].spans[0].content.as_ref(),
        "     Running `target/debug/acme-api`"
    );
}

#[test]
fn output_lines_skip_runtime_meta_for_shell_processes() {
    let logs = vec![LogEntry {
        styles: None,
        kind: LogEntryKind::Stdout,
        line: "shell-output".to_owned(),
    }];

    let lines = output_lines(&logs, true, Duration::from_secs(3), 1);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].spans[0].content.as_ref(), "shell-output");
}

#[test]
fn output_lines_render_writer_styles_without_ansi_bytes() {
    use effigy_core::terminal_text::StyledSpan;
    let green =
        effigy_core::terminal_text::style::apply_sgr(Default::default(), "32", Default::default());
    let logs = vec![LogEntry {
        kind: LogEntryKind::Stdout,
        line: "ready [REDACTED]\n".into(),
        styles: Some(vec![
            StyledSpan {
                text: "ready ".into(),
                style: green,
            },
            StyledSpan {
                text: "[REDACTED]\n".into(),
                style: Default::default(),
            },
        ]),
    }];
    let lines = output_lines(&logs, true, Duration::ZERO, 0);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].spans[0].style, green);
    assert_eq!(lines[0].spans[0].content, "ready ");
    assert_eq!(lines[0].spans[1].style, Default::default());
    assert_eq!(lines[0].spans[1].content, "[REDACTED]");
}

#[test]
fn a_starting_pane_names_its_wait_and_the_elapsed_time_not_just_a_glyph() {
    let frame = |elapsed| {
        let lines = waiting_for_output_lines(
            0,
            Duration::from_secs(elapsed),
            0,
            ProcessStartupState::Starting,
            None,
        );
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let early = frame(2);
    let later = frame(45);
    assert_ne!(early, later, "a fixed label under a moving glyph is noise");
    assert!(early.contains("startup: starting (2s elapsed)"), "{early}");
    assert!(later.contains("starting process..."), "{later}");
    assert!(later.contains("startup: starting (45s elapsed)"), "{later}");

    let waiting = waiting_for_output_lines(
        3,
        Duration::from_secs(1),
        0,
        ProcessStartupState::Running,
        None,
    );
    assert_eq!(waiting.len(), 2);
    assert_eq!(waiting[0].spans[0].content.as_ref(), "started: ");
    assert_eq!(waiting[1].spans[0].content.as_ref(), "⠸");
    assert_eq!(
        waiting[1].spans[1].content.as_ref(),
        " waiting for first output..."
    );
}

#[test]
fn an_entry_with_its_own_state_does_not_borrow_the_session_clock() {
    use crate::waits::{EntryPhase, EntryState};

    let entry = EntryState {
        entry: "web".to_owned(),
        phase: EntryPhase::Starting,
        waiting_on: None,
        not_started_because: None,
        detail: None,
        elapsed_ms: 7_000,
    };
    let lines = waiting_for_output_lines(
        0,
        Duration::from_secs(60),
        0,
        ProcessStartupState::Starting,
        Some(&entry),
    );
    let text = lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("startup: starting (7s elapsed)"), "{text}");
    assert!(!text.contains("60s"), "{text}");
}
