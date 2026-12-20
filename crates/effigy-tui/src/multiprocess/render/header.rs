use std::collections::HashMap;

use super::super::state::ProcessStartupState;
use crate::core::{accent, effigy_panel_block, muted, ProcessExitState};
use crate::waits::{EntryPhase, EntryState};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Tabs};
use ratatui::Frame;

/// What the tab bar draws for one session: the processes, the selected tab,
/// and each entry's own state.
pub(super) struct TabBar<'a> {
    pub(super) process_names: &'a [String],
    pub(super) active_index: usize,
    pub(super) shell_capture_mode: bool,
    pub(super) exit_states: &'a HashMap<String, ProcessExitState>,
    pub(super) startup_states: &'a HashMap<String, ProcessStartupState>,
    pub(super) entry_waits: &'a HashMap<String, EntryState>,
    pub(super) restart_pending: &'a HashMap<String, bool>,
}

pub(super) fn render_tabs(frame: &mut Frame<'_>, area: ratatui::layout::Rect, bar: TabBar<'_>) {
    let TabBar {
        process_names,
        active_index,
        shell_capture_mode,
        exit_states,
        startup_states,
        entry_waits,
        restart_pending,
    } = bar;
    let titles = process_names
        .iter()
        .enumerate()
        .map(|(idx, name)| {
            let status = tab_status(
                entry_waits.get(name),
                startup_states.get(name).copied(),
                exit_states.get(name).copied(),
                restart_pending.get(name).copied().unwrap_or(false),
            );
            // Keep every name's styling stable: selection is reversed, while
            // the compact status glyph carries the process state colour.
            let name_style = if idx == active_index {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default().fg(muted())
            };
            let mut spans = vec![Span::styled(name.clone(), name_style)];
            if let Some((glyph, color)) = status {
                spans.push(Span::styled(glyph, Style::default().fg(color)));
            }
            if name == "shell" && shell_capture_mode {
                spans.push(Span::styled(
                    " [live]",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            Line::from(spans)
        })
        .collect::<Vec<Line>>();

    let tabs = Tabs::new(titles)
        .select(active_index)
        .block(panel_block(Some(" EFFIGY "), true, accent()))
        .highlight_style(Style::default().add_modifier(Modifier::BOLD));
    frame.render_widget(tabs, area);
}

/// A fixed-width status glyph and its state colour, when the tab has a state.
fn tab_status(
    entry: Option<&EntryState>,
    startup: Option<ProcessStartupState>,
    exit: Option<ProcessExitState>,
    restarting: bool,
) -> Option<(&'static str, Color)> {
    // The session's own entry state is authoritative: a waiting entry names
    // what it waits for in the active pane, and never changes the tab glyph.
    if let Some(entry) = entry {
        return Some(match entry.phase {
            EntryPhase::Running | EntryPhase::Ready => (" ●", Color::Green),
            EntryPhase::Waiting | EntryPhase::Starting => (" ◌", Color::Yellow),
            EntryPhase::Failed => (" ✕", Color::Red),
            EntryPhase::NotStarted => (" ○", muted()),
            EntryPhase::Exited => exit_glyph(exited_state(entry)),
        });
    }
    if restarting {
        return Some((" ◌", Color::Yellow));
    }
    match (startup, exit) {
        (Some(ProcessStartupState::Waiting | ProcessStartupState::Starting), _) => {
            Some((" ◌", Color::Yellow))
        }
        (Some(ProcessStartupState::Failed), _) => Some((" ✕", Color::Red)),
        (_, Some(exit)) => Some(exit_glyph(exit)),
        (Some(ProcessStartupState::Running), None) => Some((" ●", Color::Green)),
        (None, None) => None,
    }
}

/// The exit state an exited entry itself reports. The entry is authoritative
/// for its tab (above), so its own code decides: `0` is a success, any other
/// code a failure, and no code a stop. A recorded exit from an earlier
/// attempt must not outlive the entry that replaces it (effigy#1413).
fn exited_state(entry: &EntryState) -> ProcessExitState {
    let code = entry.detail.as_deref().and_then(|detail| {
        detail
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .parse::<i32>()
            .ok()
    });
    match code {
        Some(0) => ProcessExitState::Success,
        Some(_) => ProcessExitState::Failure,
        None => ProcessExitState::Stopped,
    }
}

fn exit_glyph(exit: ProcessExitState) -> (&'static str, Color) {
    match exit {
        ProcessExitState::Success => (" ✓", Color::Green),
        ProcessExitState::Failure => (" ✕", Color::Red),
        ProcessExitState::Stopped => (" ○", muted()),
    }
}

pub(super) fn panel_block<'a>(
    title: Option<&'a str>,
    show_version: bool,
    border_color: Color,
) -> Block<'a> {
    effigy_panel_block(title, show_version, border_color)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn entry(phase: EntryPhase) -> EntryState {
        EntryState {
            entry: "api".to_owned(),
            phase,
            waiting_on: None,
            not_started_because: None,
            detail: None,
            elapsed_ms: 0,
        }
    }

    fn exited(detail: Option<&str>) -> EntryState {
        EntryState {
            detail: detail.map(str::to_owned),
            ..entry(EntryPhase::Exited)
        }
    }

    #[test]
    fn each_state_has_a_compact_glyph_and_colour() {
        use EntryPhase as Phase;
        use ProcessExitState as Exit;
        use ProcessStartupState as Startup;
        let glyph = |status, color| Some((status, color));
        for (phase, exit, expected) in [
            (Phase::Ready, None, glyph(" ●", Color::Green)),
            (Phase::Running, None, glyph(" ●", Color::Green)),
            (Phase::Waiting, None, glyph(" ◌", Color::Yellow)),
            (Phase::Starting, None, glyph(" ◌", Color::Yellow)),
            (Phase::Failed, None, glyph(" ✕", Color::Red)),
            (Phase::NotStarted, None, glyph(" ○", muted())),
            // An exited entry reports its own code: no code is a stop, even
            // when an earlier attempt's recorded exit says otherwise.
            (Phase::Exited, Some(Exit::Failure), glyph(" ○", muted())),
            (Phase::Exited, Some(Exit::Success), glyph(" ○", muted())),
            // An entry that waits again is not its previous attempt's failure.
            (
                Phase::Waiting,
                Some(Exit::Failure),
                glyph(" ◌", Color::Yellow),
            ),
        ] {
            assert_eq!(
                tab_status(Some(&entry(phase)), Some(Startup::Running), exit, false),
                expected,
                "{phase:?} {exit:?}"
            );
        }
        for (startup, exit, restarting, expected) in [
            (Startup::Running, None, false, glyph(" ●", Color::Green)),
            (Startup::Waiting, None, false, glyph(" ◌", Color::Yellow)),
            (Startup::Starting, None, false, glyph(" ◌", Color::Yellow)),
            (Startup::Running, None, true, glyph(" ◌", Color::Yellow)),
            (
                Startup::Failed,
                Some(Exit::Failure),
                false,
                glyph(" ✕", Color::Red),
            ),
            (
                Startup::Running,
                Some(Exit::Failure),
                false,
                glyph(" ✕", Color::Red),
            ),
            (
                Startup::Running,
                Some(Exit::Success),
                false,
                glyph(" ✓", Color::Green),
            ),
            (
                Startup::Running,
                Some(Exit::Stopped),
                false,
                glyph(" ○", muted()),
            ),
        ] {
            assert_eq!(
                tab_status(None, Some(startup), exit, restarting),
                expected,
                "{startup:?} {exit:?} {restarting}"
            );
        }
        // The entry's own code decides its glyph, in either detail spelling
        // producers use (a bare code, or the wait ledger's parenthesized one).
        for (detail, expected) in [
            (Some("0"), glyph(" ✓", Color::Green)),
            (Some("1"), glyph(" ✕", Color::Red)),
            (Some("(2)"), glyph(" ✕", Color::Red)),
            (None, glyph(" ○", muted())),
        ] {
            assert_eq!(
                tab_status(
                    Some(&exited(detail)),
                    Some(Startup::Running),
                    Some(Exit::Failure),
                    false
                ),
                expected,
                "{detail:?}"
            );
        }
    }

    /// A host that exits 1, restarts, recovers and later stops follows each
    /// transition: the recorded failure from the first exit stays in
    /// `exit_states` throughout, and no step may resurrect it (effigy#1413).
    #[test]
    fn a_live_sequence_never_resurrects_a_recorded_failure() {
        use ProcessStartupState as Startup;
        let recorded = Some(ProcessExitState::Failure);
        let glyph =
            |entry: &EntryState| tab_status(Some(entry), Some(Startup::Running), recorded, false);
        assert_eq!(
            glyph(&exited(Some("1"))),
            Some((" ✕", Color::Red)),
            "exited 1"
        );
        assert_eq!(
            glyph(&entry(EntryPhase::Starting)),
            Some((" ◌", Color::Yellow)),
            "restarting"
        );
        assert_eq!(
            glyph(&entry(EntryPhase::Ready)),
            Some((" ●", Color::Green)),
            "ready again"
        );
        assert_eq!(
            glyph(&exited(None)),
            Some((" ○", muted())),
            "stopped after recovery"
        );
        assert_eq!(
            glyph(&entry(EntryPhase::Failed)),
            Some((" ✕", Color::Red)),
            "failed"
        );
        assert_eq!(
            glyph(&entry(EntryPhase::Running)),
            Some((" ●", Color::Green)),
            "running again"
        );
    }

    #[test]
    fn the_selected_tab_is_marked_without_relying_on_its_colour() {
        let names = ["api".to_owned(), "jobs".to_owned()];
        let startup = HashMap::from([
            ("api".to_owned(), ProcessStartupState::Running),
            ("jobs".to_owned(), ProcessStartupState::Running),
        ]);
        let exits = HashMap::from([("jobs".to_owned(), ProcessExitState::Failure)]);
        for active_index in [0, 1] {
            let mut terminal = Terminal::new(TestBackend::new(40, 3)).expect("test terminal");
            terminal
                .draw(|frame| {
                    let bar = TabBar {
                        process_names: &names,
                        active_index,
                        shell_capture_mode: false,
                        exit_states: &exits,
                        startup_states: &startup,
                        entry_waits: &HashMap::new(),
                        restart_pending: &HashMap::new(),
                    };
                    render_tabs(frame, frame.area(), bar);
                })
                .expect("the tab bar renders");
            let buffer = terminal.backend().buffer();
            let row: String = (0..40).map(|x| buffer[(x, 1)].symbol()).collect();
            // The border glyph is one column but three bytes.
            let cell = |text: &str| {
                let x = row[..row.find(text).expect(text)].chars().count();
                &buffer[(x as u16, 1)]
            };
            assert_eq!(cell("●").fg, Color::Green);
            assert_eq!(cell("✕").fg, Color::Red);
            for (index, name) in names.iter().enumerate() {
                assert_eq!(
                    cell(name).fg,
                    if index == active_index {
                        Color::Reset
                    } else {
                        muted()
                    },
                    "{name} with tab {active_index} selected"
                );
                let modifier = cell(name).modifier;
                assert_eq!(
                    modifier.contains(Modifier::REVERSED | Modifier::BOLD),
                    index == active_index,
                    "{name} with tab {active_index} selected"
                );
            }
        }
    }

    #[test]
    fn eight_starting_tabs_keep_the_last_status_visible() {
        let names = [
            "api", "front", "admin", "jobs", "proxy", "assets", "shell", "db",
        ]
        .map(str::to_owned);
        let startup = names
            .iter()
            .map(|name| (name.clone(), ProcessStartupState::Waiting))
            .collect::<HashMap<_, _>>();
        let mut terminal = Terminal::new(TestBackend::new(80, 3)).expect("test terminal");
        terminal
            .draw(|frame| {
                render_tabs(
                    frame,
                    frame.area(),
                    TabBar {
                        process_names: &names,
                        active_index: 0,
                        shell_capture_mode: false,
                        exit_states: &HashMap::new(),
                        startup_states: &startup,
                        entry_waits: &HashMap::new(),
                        restart_pending: &HashMap::new(),
                    },
                );
            })
            .expect("the tab bar renders");
        let buffer = terminal.backend().buffer();
        let row: String = (0..80).map(|x| buffer[(x, 1)].symbol()).collect();
        assert!(
            row.contains("db ◌"),
            "the last startup tab is visible: {row}"
        );
    }
}
