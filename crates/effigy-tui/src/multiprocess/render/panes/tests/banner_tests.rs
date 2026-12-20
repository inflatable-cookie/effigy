//! The pinned wait banner: a starting process that is already printing build
//! output keeps its live probe wait on the top row, and the output scrolls
//! beneath it, so the wait never splits the log (effigy#1407).

use std::collections::HashMap;
use std::time::Duration;

use ratatui::backend::TestBackend;
use ratatui::Terminal;

use crate::core::{InputMode, LogEntry, LogEntryKind, ProcessExitState};
use crate::multiprocess::render::{render_ui, RenderUiState};
use crate::multiprocess::state::{ProcessStartupState, SessionState};
use crate::waits::{EntryPhase, EntryState, WaitOn};

const PROBE: &str = "GET / -> 200";

fn probing_entry(elapsed_ms: u64) -> EntryState {
    EntryState {
        entry: "api".to_owned(),
        phase: EntryPhase::Starting,
        waiting_on: Some(WaitOn::Probe {
            probe: PROBE.to_owned(),
        }),
        not_started_because: None,
        detail: None,
        elapsed_ms,
    }
}

fn build_output() -> Vec<LogEntry> {
    ["compiling alpha", "compiling beta", "compiling gamma"]
        .into_iter()
        .map(|line| LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: line.to_owned(),
        })
        .collect()
}

/// Renders the `api` tab with output already seen, and returns the screen as
/// rows of text.
fn render_api(
    entry_wait: Option<&EntryState>,
    exit_states: &HashMap<String, ProcessExitState>,
) -> Vec<String> {
    let names = vec!["api".to_owned()];
    let state = SessionState::new(names.clone(), 40, 120, 500);
    let startup_states = HashMap::from([("api".to_owned(), ProcessStartupState::Starting)]);
    let logs = build_output();
    let mut terminal = Terminal::new(TestBackend::new(100, 24)).expect("test terminal");
    terminal
        .draw(|frame| {
            render_ui(
                frame,
                RenderUiState {
                    process_names: &names,
                    active_index: 0,
                    active_logs: &logs,
                    active_output_lines: None,
                    scroll_offset: 0,
                    max_offset: 0,
                    render_scroll_offset: 0,
                    scrollbar_total: 0,
                    follow: true,
                    active_process: "api",
                    active_startup_state: ProcessStartupState::Starting,
                    active_vt: false,
                    input_line: "",
                    input_mode: InputMode::Command,
                    shell_capture_mode: false,
                    exit_states,
                    startup_states: &startup_states,
                    entry_waits: &HashMap::new(),
                    active_entry_wait: entry_wait,
                    show_help: false,
                    show_options: false,
                    options_index: 0,
                    footer_message: None,
                    active_output_seen: true,
                    spinner_tick: 0,
                    active_elapsed: Duration::from_secs(3),
                    active_restart_count: 0,
                    shell_cursor: None,
                    restart_pending: &state.restart_pending,
                    color: true,
                },
            )
        })
        .expect("the frame renders");
    let buffer = terminal.backend().buffer();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

fn row_of(rows: &[String], needle: &str) -> Option<usize> {
    rows.iter().position(|row| row.contains(needle))
}

/// The banner names the probe with its elapsed time, on the row above the
/// build output, and the build output renders uninterrupted beneath it.
#[test]
fn the_pinned_banner_names_the_probe_above_uninterrupted_build_output() {
    let entry = probing_entry(12_000);
    let rows = render_api(Some(&entry), &HashMap::new());
    let screen = rows.join("\n");

    let banner = row_of(&rows, "waiting for GET / -> 200 (12s)")
        .unwrap_or_else(|| panic!("the banner names the probe:\n{screen}"));
    let alpha = row_of(&rows, "compiling alpha")
        .unwrap_or_else(|| panic!("build output renders:\n{screen}"));
    let beta = row_of(&rows, "compiling beta").expect("build output renders");
    let gamma = row_of(&rows, "compiling gamma").expect("build output renders");

    assert!(
        banner < alpha,
        "the banner sits above the output:\n{screen}"
    );
    assert_eq!(
        (beta, gamma),
        (alpha + 1, alpha + 2),
        "the build output is not split by the banner:\n{screen}"
    );
    assert!(
        !rows[alpha].contains("waiting for"),
        "the banner row holds no build output:\n{screen}"
    );
}

/// The banner updates in place as the probe's elapsed time advances.
#[test]
fn the_pinned_banner_updates_in_place_with_elapsed_time() {
    let first = probing_entry(12_000);
    let later = probing_entry(15_000);
    let rows = render_api(Some(&first), &HashMap::new());
    assert!(row_of(&rows, "waiting for GET / -> 200 (12s)").is_some());
    let rows = render_api(Some(&later), &HashMap::new());
    let screen = rows.join("\n");
    assert!(
        row_of(&rows, "waiting for GET / -> 200 (15s)").is_some(),
        "{screen}"
    );
    assert!(
        row_of(&rows, "(12s)").is_none(),
        "the old elapsed time is replaced:\n{screen}"
    );
}

/// Once the probe answers, the banner disappears and the build output takes
/// its rows back.
#[test]
fn the_pinned_banner_disappears_when_the_wait_clears() {
    let entry = probing_entry(12_000);
    let waiting = render_api(Some(&entry), &HashMap::new());
    let cleared = render_api(None, &HashMap::new());
    let screen = cleared.join("\n");

    assert!(row_of(&waiting, "waiting for GET / -> 200").is_some());
    assert!(
        row_of(&cleared, "waiting for GET / -> 200").is_none(),
        "the banner is gone once the wait clears:\n{screen}"
    );
    let alpha = row_of(&cleared, "compiling alpha").expect("build output renders");
    let beta = row_of(&cleared, "compiling beta").expect("build output renders");
    assert_eq!(beta, alpha + 1, "{screen}");
}

/// A process that has exited shows no banner, even if its last wait lingers.
#[test]
fn an_exited_process_shows_no_banner() {
    let entry = probing_entry(12_000);
    let exited = HashMap::from([("api".to_owned(), ProcessExitState::Failure)]);
    let rows = render_api(Some(&entry), &exited);
    assert!(
        row_of(&rows, "waiting for GET / -> 200").is_none(),
        "{}",
        rows.join("\n")
    );
}
