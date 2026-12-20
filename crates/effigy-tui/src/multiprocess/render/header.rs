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
            let (status, accent) = tab_status(
                entry_waits.get(name),
                startup_states.get(name).copied(),
                exit_states.get(name).copied(),
                restart_pending.get(name).copied().unwrap_or(false),
            );
            // The state's own colour marks its words, so the name is free to
            // say which tab is selected. Reversing the terminal's own colours
            // reads on a dark and on a light background alike.
            let name_style = if idx == active_index {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default().fg(muted())
            };
            let mut spans = vec![Span::styled(name.clone(), name_style)];
            match status {
                Some(status) => spans.push(Span::styled(status, Style::default().fg(accent))),
                // An exit is told by the tab's colour alone.
                None if idx != active_index => spans[0].style = Style::default().fg(accent),
                None => spans[0].style = name_style.fg(accent),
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

/// What one tab says after its process's name, and the colour that says it again:
/// green is up, yellow is on its way, red failed, muted is not running.
fn tab_status(
    entry: Option<&EntryState>,
    startup: Option<ProcessStartupState>,
    exit: Option<ProcessExitState>,
    restarting: bool,
) -> (Option<String>, Color) {
    // The session's own entry state is authoritative: a waiting entry names
    // what it waits for, and never shows a generic wait.
    if let Some(entry) = entry {
        let color = match entry.phase {
            EntryPhase::Running | EntryPhase::Ready => Color::Green,
            EntryPhase::Waiting | EntryPhase::Starting => Color::Yellow,
            EntryPhase::Failed => Color::Red,
            EntryPhase::NotStarted => muted(),
            EntryPhase::Exited => exit.map_or(muted(), exit_color),
        };
        let label = entry.tab_label();
        let status = label.strip_prefix(&entry.entry).unwrap_or(&label);
        return (Some(status.to_owned()), color);
    }
    let says = |status: &str, color| (Some(format!(" [{status}]")), color);
    if restarting {
        return says("restarting", Color::Yellow);
    }
    match (startup, exit) {
        (Some(ProcessStartupState::Waiting), _) => says("waiting", Color::Yellow),
        (Some(ProcessStartupState::Starting), _) => says("starting", Color::Yellow),
        (Some(ProcessStartupState::Failed), _) => says("failed", Color::Red),
        (_, Some(exit)) => (None, exit_color(exit)),
        (Some(ProcessStartupState::Running), None) => says("running", Color::Green),
        (None, None) => (None, muted()),
    }
}

fn exit_color(exit: ProcessExitState) -> Color {
    match exit {
        ProcessExitState::Success => Color::Green,
        ProcessExitState::Failure => Color::Red,
        ProcessExitState::Stopped => muted(),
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

    #[test]
    fn each_state_has_its_own_words_and_colour() {
        use EntryPhase as Phase;
        use ProcessExitState as Exit;
        use ProcessStartupState as Startup;
        let says = |status: &str, color| (Some(format!(" [{status}]")), color);
        for (phase, exit, expected) in [
            (Phase::Ready, None, says("ready", Color::Green)),
            (Phase::Running, None, says("running", Color::Green)),
            (Phase::Waiting, None, says("waiting", Color::Yellow)),
            (Phase::Starting, None, says("starting", Color::Yellow)),
            (Phase::Failed, None, says("failed", Color::Red)),
            (Phase::NotStarted, None, says("not started", muted())),
            (Phase::Exited, None, says("exited", muted())),
            (
                Phase::Exited,
                Some(Exit::Failure),
                says("exited", Color::Red),
            ),
            // An entry that waits again is not its previous attempt's failure.
            (
                Phase::Waiting,
                Some(Exit::Failure),
                says("waiting", Color::Yellow),
            ),
        ] {
            assert_eq!(
                tab_status(Some(&entry(phase)), Some(Startup::Running), exit, false),
                expected,
                "{phase:?} {exit:?}"
            );
        }
        for (startup, exit, restarting, expected) in [
            (Startup::Running, None, false, says("running", Color::Green)),
            (
                Startup::Waiting,
                None,
                false,
                says("waiting", Color::Yellow),
            ),
            (
                Startup::Starting,
                None,
                false,
                says("starting", Color::Yellow),
            ),
            (
                Startup::Running,
                None,
                true,
                says("restarting", Color::Yellow),
            ),
            (
                Startup::Failed,
                Some(Exit::Failure),
                false,
                says("failed", Color::Red),
            ),
            (
                Startup::Running,
                Some(Exit::Failure),
                false,
                (None, Color::Red),
            ),
            (
                Startup::Running,
                Some(Exit::Success),
                false,
                (None, Color::Green),
            ),
            (
                Startup::Running,
                Some(Exit::Stopped),
                false,
                (None, muted()),
            ),
        ] {
            assert_eq!(
                tab_status(None, Some(startup), exit, restarting),
                expected,
                "{startup:?} {exit:?} {restarting}"
            );
        }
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
            assert_eq!(cell("[running]").fg, Color::Green);
            assert_eq!(cell("jobs").fg, Color::Red);
            for (index, name) in names.iter().enumerate() {
                let modifier = cell(name).modifier;
                assert_eq!(
                    modifier.contains(Modifier::REVERSED | Modifier::BOLD),
                    index == active_index,
                    "{name} with tab {active_index} selected"
                );
            }
        }
    }
}
