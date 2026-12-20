use std::collections::HashMap;
use std::time::Duration;

use crate::core::{InputMode, LogEntry, ProcessExitState};
use ratatui::backend::TestBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::{Frame, Terminal};

use super::state::ProcessStartupState;
use super::OptionsAction;
use crate::waits::EntryState;

mod footer;
mod header;
mod help_overlay;
pub(crate) mod panes;

use footer::render_footer;
use header::{render_tabs, TabBar};
use help_overlay::{render_help_overlay, render_options_overlay};
use panes::{render_input_pane, render_output_pane, OutputPaneRenderArgs};

pub(super) fn options_actions(follow_enabled: bool) -> Vec<OptionsAction> {
    help_overlay::options_actions(follow_enabled)
}

pub(super) struct RenderUiState<'a> {
    pub(super) process_names: &'a [String],
    pub(super) active_index: usize,
    pub(super) active_logs: &'a [LogEntry],
    pub(super) active_output_lines: Option<&'a [Line<'static>]>,
    pub(super) scroll_offset: usize,
    pub(super) max_offset: usize,
    pub(super) render_scroll_offset: usize,
    pub(super) scrollbar_total: usize,
    pub(super) follow: bool,
    pub(super) active_process: &'a str,
    pub(super) active_startup_state: ProcessStartupState,
    pub(super) active_vt: bool,
    pub(super) input_line: &'a str,
    pub(super) input_mode: InputMode,
    pub(super) shell_capture_mode: bool,
    pub(super) exit_states: &'a HashMap<String, ProcessExitState>,
    pub(super) startup_states: &'a HashMap<String, ProcessStartupState>,
    /// Each entry's own wait from the session that supervises it, when it
    /// publishes one.
    pub(super) entry_waits: &'a HashMap<String, EntryState>,
    pub(super) active_entry_wait: Option<&'a EntryState>,
    pub(super) show_help: bool,
    pub(super) show_options: bool,
    pub(super) options_index: usize,
    pub(super) footer_message: Option<&'a str>,
    pub(super) active_output_seen: bool,
    pub(super) spinner_tick: usize,
    pub(super) active_elapsed: Duration,
    pub(super) active_restart_count: usize,
    pub(super) shell_cursor: Option<(u16, u16)>,
    /// Processes asked to restart that have not started again.
    pub(super) restart_pending: &'a HashMap<String, bool>,
    /// False when the operator asked for no colour.
    pub(super) color: bool,
}

pub(super) fn render_ui(frame: &mut Frame<'_>, state: RenderUiState<'_>) {
    let RenderUiState {
        process_names,
        active_index,
        active_logs,
        active_output_lines,
        scroll_offset,
        max_offset,
        render_scroll_offset,
        scrollbar_total,
        follow,
        active_process,
        active_startup_state,
        active_vt,
        input_line,
        input_mode,
        shell_capture_mode,
        exit_states,
        startup_states,
        entry_waits,
        active_entry_wait,
        show_help,
        show_options,
        options_index,
        footer_message,
        active_output_seen,
        spinner_tick,
        active_elapsed,
        active_restart_count,
        shell_cursor,
        restart_pending,
        color,
    } = state;
    let active_is_shell = active_process == "shell";
    let chunks = main_areas(frame.area(), active_is_shell, input_mode);

    render_tabs(
        frame,
        chunks[0],
        TabBar {
            process_names,
            active_index,
            shell_capture_mode,
            exit_states,
            startup_states,
            entry_waits,
            restart_pending,
        },
    );

    if show_help {
        render_help_overlay(frame, chunks[2]);
    } else {
        render_output_pane(
            frame,
            chunks[2],
            OutputPaneRenderArgs {
                active_logs,
                active_output_lines,
                scroll_offset,
                max_offset,
                render_scroll_offset,
                scrollbar_total,
                active_process,
                active_startup_state,
                active_vt,
                process_name: &process_names[active_index],
                shell_capture_mode,
                active_output_seen,
                spinner_tick,
                active_elapsed,
                active_restart_count,
                exit_states,
                shell_cursor,
                active_entry_wait,
            },
        );
        // Log text is wholly unstyled without colour; a shell keeps the
        // attributes its own screen relies on.
        if !color && !active_is_shell {
            frame.buffer_mut().set_style(chunks[2], Style::reset());
        }
    }

    if show_options {
        render_options_overlay(
            frame,
            process_names[active_index].as_str(),
            options_index,
            follow,
        );
    }

    render_input_pane(frame, chunks[3], active_is_shell, input_mode, input_line);
    render_footer(
        frame,
        chunks[4],
        footer::FooterState {
            input_mode,
            active_is_shell,
            shell_capture_mode,
            show_help,
            show_options,
            message: footer_message,
        },
    );
    if !color {
        let uncoloured = Style::default().fg(Color::Reset).bg(Color::Reset);
        let area = frame.area();
        frame.buffer_mut().set_style(area, uncoloured);
    }
}

pub(super) fn main_areas(area: Rect, active_is_shell: bool, input_mode: InputMode) -> Vec<Rect> {
    let input_height = if active_is_shell {
        0
    } else if input_mode == InputMode::Insert {
        3
    } else {
        0
    };
    Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(input_height),
            Constraint::Length(1),
        ])
        .split(area)
        .to_vec()
}

/// One session frame built from the entry snapshot another process published.
///
/// The interactive loop draws the same renderer from the same state; a
/// supervising process uses this to prove its projections frame by frame, so
/// what a proof asserts is the frame a person sees (effigy#458).
#[derive(Debug, Clone)]
pub struct FrameSnapshot<'a> {
    /// Every tab, in order.
    pub process_names: &'a [String],
    /// The selected tab.
    pub active: &'a str,
    /// The session's published entry waits.
    pub entry_waits: &'a [EntryState],
    /// The active tab's log.
    pub logs: &'a [LogEntry],
    pub width: u16,
    pub height: u16,
}

/// Draws one frame of a session from [`FrameSnapshot`] and returns its text.
pub fn render_snapshot_frame(snapshot: FrameSnapshot<'_>) -> Result<String, String> {
    let mut state = super::state::SessionState::new(snapshot.process_names.to_vec(), 40, 120, 500);
    state.apply_entry_waits(snapshot.entry_waits.to_vec());
    let names = snapshot.process_names;
    let active_index = names
        .iter()
        .position(|name| name == snapshot.active)
        .ok_or_else(|| format!("`{}` is not one of the session's tabs", snapshot.active))?;
    let startup_states = names
        .iter()
        .map(|name| (name.clone(), ProcessStartupState::Waiting))
        .collect::<HashMap<_, _>>();
    let active_entry_wait = state.entry_waits.get(snapshot.active);
    let mut terminal = match Terminal::new(TestBackend::new(snapshot.width, snapshot.height)) {
        Ok(terminal) => terminal,
        Err(never) => match never {},
    };
    let logs = snapshot.logs;
    terminal
        .draw(|frame| {
            render_ui(
                frame,
                RenderUiState {
                    process_names: names,
                    active_index,
                    active_logs: logs,
                    active_output_lines: None,
                    scroll_offset: 0,
                    max_offset: 0,
                    render_scroll_offset: 0,
                    scrollbar_total: 0,
                    follow: true,
                    active_process: snapshot.active,
                    active_startup_state: ProcessStartupState::Running,
                    active_vt: false,
                    input_line: "",
                    input_mode: InputMode::Command,
                    shell_capture_mode: false,
                    exit_states: &state.exit_states,
                    startup_states: &startup_states,
                    entry_waits: &state.entry_waits,
                    active_entry_wait,
                    show_help: false,
                    show_options: false,
                    options_index: 0,
                    footer_message: None,
                    active_output_seen: !logs.is_empty(),
                    spinner_tick: 0,
                    active_elapsed: Duration::ZERO,
                    active_restart_count: 0,
                    shell_cursor: None,
                    restart_pending: &state.restart_pending,
                    color: true,
                },
            )
        })
        .unwrap_or_else(|never| match never {});
    let buffer = terminal.backend().buffer();
    let mut text = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{InputMode, LogEntry, LogEntryKind};
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    /// Renders one frame of the same composition the runtime loop draws and
    /// returns the whole screen as text.
    fn frame_text(configure: impl FnOnce(&mut RenderUiState<'_>)) -> String {
        text_of(&frame_buffer(configure))
    }

    fn frame_buffer(configure: impl FnOnce(&mut RenderUiState<'_>)) -> Buffer {
        let names = vec!["build".to_owned(), "serve".to_owned()];
        let logs = vec![LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: "compiled in 2.1s".to_owned(),
        }];
        let exit_states = HashMap::new();
        let startup_states = HashMap::new();
        let entry_waits = HashMap::new();
        let restart_pending = HashMap::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).expect("test terminal");
        terminal
            .draw(|frame| {
                let mut state = RenderUiState {
                    process_names: &names,
                    active_index: 0,
                    active_logs: &logs,
                    active_output_lines: None,
                    scroll_offset: 0,
                    max_offset: 0,
                    render_scroll_offset: 0,
                    scrollbar_total: 0,
                    follow: true,
                    active_process: "build",
                    active_startup_state: ProcessStartupState::Running,
                    active_vt: false,
                    input_line: "",
                    input_mode: InputMode::Command,
                    shell_capture_mode: false,
                    exit_states: &exit_states,
                    startup_states: &startup_states,
                    entry_waits: &entry_waits,
                    active_entry_wait: None,
                    show_help: false,
                    show_options: false,
                    options_index: 0,
                    footer_message: None,
                    active_output_seen: true,
                    spinner_tick: 0,
                    active_elapsed: Duration::ZERO,
                    active_restart_count: 0,
                    shell_cursor: None,
                    restart_pending: &restart_pending,
                    color: true,
                };
                configure(&mut state);
                render_ui(frame, state);
            })
            .expect("the frame renders");
        terminal.backend().buffer().clone()
    }

    fn text_of(buffer: &Buffer) -> String {
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                text.push_str(buffer[(x, y)].symbol());
            }
            text.push('\n');
        }
        text
    }

    #[test]
    fn the_input_row_is_reserved_only_while_inserting_and_never_on_the_shell_tab() {
        let area = Rect::new(0, 0, 100, 20);
        let command = main_areas(area, false, InputMode::Command);
        let insert = main_areas(area, false, InputMode::Insert);
        let shell = main_areas(area, true, InputMode::Insert);

        assert_eq!(command[3].height, 0, "command mode takes no input row");
        assert_eq!(insert[3].height, 3, "insert mode owns a framed row");
        assert_eq!(shell[3].height, 0, "the shell tab types in its own pane");
        assert_eq!(
            insert[2].height + 3,
            command[2].height,
            "the input row comes out of the output pane, not the frame"
        );
        for areas in [command, insert, shell] {
            assert_eq!(areas[0].height, 3, "tab bar");
            assert_eq!(areas[1].height, 1, "separator");
            assert_eq!(areas[4].height, 1, "footer");
            assert_eq!(areas[4].bottom(), area.bottom(), "the frame is filled");
        }
    }

    #[test]
    fn the_frame_composes_tabs_output_and_footer_legend() {
        let text = frame_text(|_| {});
        assert!(text.contains("build"), "{text}");
        assert!(text.contains("serve"), "{text}");
        assert!(text.contains("compiled in 2.1s"), "{text}");
        assert!(text.contains("mode:command (tab)"), "{text}");
        assert!(text.contains("help (h)"), "{text}");
        assert!(text.contains("options (o)"), "{text}");
    }

    #[test]
    fn a_frame_without_colour_keeps_its_text_and_selection_only() {
        use ratatui::style::Modifier;
        let styled = Style::default()
            .fg(Color::Magenta)
            .bg(Color::Blue)
            .add_modifier(Modifier::BOLD);
        let lines: &'static [Line<'static>] =
            Box::leak(Box::new([Line::styled("compiled", styled)]));
        let frame = |color| {
            frame_buffer(|state| {
                state.active_output_lines = Some(lines);
                state.color = color;
            })
        };
        let (coloured, plain) = (frame(true), frame(false));
        assert_eq!(text_of(&coloured), text_of(&plain));
        assert_eq!(coloured[(0, 4)].fg, Color::Magenta);
        assert!(plain
            .content
            .iter()
            .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset));
        assert!(plain[(0, 4)].modifier.is_empty(), "log text is unstyled");
        assert!(
            plain
                .content
                .iter()
                .any(|cell| cell.modifier.contains(Modifier::REVERSED)),
            "the selected tab is still marked"
        );
    }

    #[test]
    fn the_help_overlay_replaces_the_output_pane() {
        let text = frame_text(|state| state.show_help = true);
        assert!(text.contains("Command Mode"), "{text}");
        assert!(
            !text.contains("compiled in 2.1s"),
            "help replaces the pane rather than covering half of it: {text}"
        );
        assert!(
            text.contains("help (h)"),
            "the footer still names its toggles: {text}"
        );
    }

    #[test]
    fn the_options_overlay_names_the_active_process_and_its_actions() {
        let text = frame_text(|state| {
            state.show_options = true;
            state.options_index = 1;
        });
        assert!(text.contains("Options"), "{text}");
        assert!(text.contains("process: build"), "{text}");
        assert!(text.contains("Disable follow (f)"), "{text}");
    }

    #[test]
    fn the_insert_row_draws_the_input_line_and_a_footer_message() {
        let text = frame_text(|state| {
            state.input_mode = InputMode::Insert;
            state.input_line = "git status";
            state.footer_message = Some("output ready");
        });
        assert!(text.contains("Input (Esc command, Enter send)"), "{text}");
        assert!(text.contains("> git status"), "{text}");
        assert!(text.contains("mode:insert (tab)"), "{text}");
        assert!(text.contains("output ready"), "{text}");
    }

    #[test]
    fn a_snapshot_frame_names_its_tabs_and_refuses_an_unknown_active_tab() {
        let names = vec!["build".to_owned(), "serve".to_owned()];
        let text = render_snapshot_frame(FrameSnapshot {
            process_names: &names,
            active: "serve",
            entry_waits: &[],
            logs: &[],
            width: 80,
            height: 16,
        })
        .expect("known active tab");
        assert!(text.contains("build"), "{text}");
        assert!(text.contains("serve"), "{text}");

        let error = render_snapshot_frame(FrameSnapshot {
            process_names: &names,
            active: "lint",
            entry_waits: &[],
            logs: &[],
            width: 80,
            height: 16,
        })
        .expect_err("unknown active tab");
        assert!(
            error.contains("`lint` is not one of the session's tabs"),
            "{error}"
        );
    }
}
