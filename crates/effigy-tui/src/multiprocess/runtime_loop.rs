use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind};

use effigy_ui::theme::{resolve_color_enabled, OutputMode};

use super::config::{INPUT_POLL_WAIT, MAX_EVENTS_PER_TICK};
use super::events::{drain_process_events, handle_key_event, KeyEventContext, LoopControl};
use super::render::{main_areas, render_ui, RenderUiState};
use super::view_model::build_active_view_model;
use super::{MultiProcessTuiError, MultiProcessTuiOptions, SessionRuntime};

pub(super) fn run_event_loop_with_control(
    runtime: &mut SessionRuntime<'_>,
    options: MultiProcessTuiOptions,
    control: Option<&super::MultiProcessTuiControl<'_>>,
) -> Result<bool, MultiProcessTuiError> {
    // This front end only runs on a terminal.
    let color = resolve_color_enabled(OutputMode::from_env(), true);
    loop {
        if let Some(control) = control {
            if (control.poll)(runtime.supervisor.as_ref()).map_err(MultiProcessTuiError::Control)? {
                return Ok(true);
            }
        }
        drain_process_events(
            runtime.supervisor.as_ref(),
            &mut runtime.state,
            &mut runtime.diagnostics,
            MAX_EVENTS_PER_TICK,
            runtime.vt_emulator_enabled,
        );
        // The session's own entry state is authoritative: it names what each
        // entry waits for, so the tab never borrows another entry's label. The
        // snapshot is replaced, never merged, so a wait that settled — a
        // listener that became ready, the run's own probe after it answered —
        // leaves its tab instead of lingering (effigy#458).
        runtime
            .state
            .apply_entry_waits(runtime.supervisor.entry_waits());
        let focus = runtime
            .supervisor
            .startup_focus()
            .or_else(|| runtime.state.blocking_tab().map(str::to_owned));
        runtime.state.apply_startup_focus(focus.as_deref());
        if may_stop_before_drawing(&runtime.state, runtime.supervisor.startup_finished()) {
            break;
        }
        runtime.state.spinner_tick = runtime.state.spinner_tick.wrapping_add(1);

        let size = runtime.terminal.size()?;
        let active_is_shell = runtime.state.active_process() == "shell";
        let output_area = main_areas(
            ratatui::layout::Rect::new(0, 0, size.width, size.height),
            active_is_shell,
            runtime.state.input_mode,
        )[2];
        let output_height = output_area.height as usize;
        // Keep the scrollbar in its own column so output and the VT screen do
        // not lose their final character to the thumb.
        let output_width = output_area.width.saturating_sub(1) as usize;
        let active_view = build_active_view_model(
            &mut runtime.state,
            output_height,
            output_width,
            runtime.vt_emulator_enabled,
        );

        let drawn = runtime.terminal.draw(|frame| {
            render_ui(
                frame,
                RenderUiState {
                    process_names: &runtime.state.process_names,
                    active_index: runtime.state.active_index,
                    active_logs: &active_view.active_logs,
                    active_output_lines: active_view.active_output_lines.as_deref(),
                    scroll_offset: active_view.scroll_offset,
                    max_offset: active_view.max_offset,
                    render_scroll_offset: active_view.render_scroll_offset,
                    scrollbar_total: active_view.scrollbar_total,
                    follow: active_view.is_follow,
                    active_process: &active_view.active_process,
                    active_startup_state: runtime
                        .state
                        .startup_states
                        .get(&active_view.active_process)
                        .copied()
                        .unwrap_or(super::state::ProcessStartupState::Running),
                    active_vt: active_view.active_vt,
                    input_line: &runtime.state.input_line,
                    input_mode: runtime.state.input_mode,
                    shell_capture_mode: runtime.state.shell_capture_mode,
                    exit_states: &runtime.state.exit_states,
                    startup_states: &runtime.state.startup_states,
                    entry_waits: &runtime.state.entry_waits,
                    active_entry_wait: runtime.state.entry_waits.get(&active_view.active_process),
                    show_help: runtime.state.show_help,
                    show_options: runtime.state.show_options,
                    options_index: runtime.state.options_index,
                    footer_message: runtime.state.footer_message.as_deref(),
                    active_output_seen: active_view.active_output_seen,
                    spinner_tick: runtime.state.spinner_tick,
                    active_elapsed: active_view.active_elapsed,
                    active_restart_count: active_view.active_restart_count,
                    shell_cursor: active_view.shell_cursor,
                    restart_pending: &runtime.state.restart_pending,
                    color,
                },
            )
        });
        if let Err(error) = drawn {
            // A write to a closed terminal can fail before its input reports
            // the hangup; a hung-up input says the terminal is gone.
            if matches!(terminal_input(Duration::ZERO), TerminalInput::HungUp) {
                runtime.terminal_lost = true;
                return Ok(true);
            }
            return Err(error.into());
        }
        runtime.diagnostics.record_frame();
        if shutdown_settled(&runtime.state, runtime.supervisor.startup_finished()) {
            break;
        }

        // Every event crossterm already read, then whatever the terminal has.
        // A closed terminal ends the session like a quit: the caller's
        // shutdown stops and settles what the session started.
        let mut wait = INPUT_POLL_WAIT;
        loop {
            if matches!(terminal_input(wait), TerminalInput::HungUp) {
                runtime.terminal_lost = true;
                return Ok(true);
            }
            wait = Duration::ZERO;
            if !event::poll(Duration::ZERO)? {
                break;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind != KeyEventKind::Press {
                continue;
            }
            let active_index_before_key = runtime.state.active_index;
            match handle_key_event(
                &key,
                KeyEventContext {
                    supervisor: runtime.supervisor.as_ref(),
                    state: &mut runtime.state,
                    diagnostics: &mut runtime.diagnostics,
                    options,
                    max_offset: active_view.max_offset,
                },
            )? {
                LoopControl::Continue => {}
                LoopControl::Quit => return Ok(true),
            }
            if active_tab_changed(active_index_before_key, runtime.state.active_index) {
                // Leave queued keys for the next frame, which will recompute
                // the newly selected tab's scroll range before handling them.
                break;
            }
        }
    }
    Ok(false)
}

fn active_tab_changed(previous: usize, current: usize) -> bool {
    previous != current
}

enum TerminalInput {
    Ready,
    Idle,
    HungUp,
}

/// Waits up to `wait` for terminal input without letting crossterm wait on
/// it: crossterm's tty reader retries a zero-byte read forever, so after the
/// terminal closes (POLLHUP) any crossterm poll spins. `Idle` with a zero
/// wait still lets crossterm hand out events it already parsed.
fn terminal_input(wait: Duration) -> TerminalInput {
    // SAFETY: isatty on this process's standard input.
    if unsafe { libc::isatty(libc::STDIN_FILENO) } != 1 {
        // crossterm reads /dev/tty instead; it alone can wait on it.
        return match event::poll(wait) {
            Ok(true) => TerminalInput::Ready,
            _ => TerminalInput::Idle,
        };
    }
    terminal_input_on(libc::STDIN_FILENO, wait)
}

fn terminal_input_on(fd: libc::c_int, wait: Duration) -> TerminalInput {
    let mut input = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let millis = i32::try_from(wait.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: one initialized pollfd for this process's standard input.
    let ready = unsafe { libc::poll(&mut input, 1, millis) };
    if ready <= 0 {
        return TerminalInput::Idle;
    }
    if input.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        TerminalInput::HungUp
    } else {
        TerminalInput::Ready
    }
}

/// The loop's stop decision: shutdown was requested and no entry is still
/// starting. The session's own count decides the last condition, so a wait
/// that settled on this tick ends the session instead of leaving it drawing.
fn shutdown_settled(state: &super::state::SessionState, startup_finished: bool) -> bool {
    state.shutdown_requested
        && (state.startup_failed || (startup_finished && state.pending_startup == 0))
}

/// Whether drawing another frame would tell the operator nothing new. A failed
/// startup is the exception: the loop draws one last frame so the failure is
/// on screen, then stops through [`shutdown_settled`].
fn may_stop_before_drawing(state: &super::state::SessionState, startup_finished: bool) -> bool {
    !state.startup_failed && shutdown_settled(state, startup_finished)
}

#[cfg(test)]
mod terminal_input_tests {
    use super::*;

    /// A closed terminal reads as hangup, never as idle input, so the loop
    /// ends instead of handing crossterm a reader that spins on EOF.
    #[test]
    #[cfg_attr(
        effigy_shared_process,
        ignore = "hangup needs every master reference closed, which a shared test process cannot promise; nextest runs this proof in its own process"
    )]
    fn terminal_input_reports_idle_ready_and_hangup_on_a_real_pty() {
        // Close-on-exec from birth: other tests in a shared process spawn
        // children, and one that inherited the master would keep it open.
        // SAFETY: opens a new PTY master this test owns and closes.
        let master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
        assert!(master >= 0, "private PTY");
        // SAFETY: grant and unlock the slave of the master this test owns.
        assert_eq!(unsafe { libc::grantpt(master) }, 0);
        assert_eq!(unsafe { libc::unlockpt(master) }, 0);
        let mut name = [0 as libc::c_char; 128];
        #[cfg(target_os = "linux")]
        // SAFETY: the reentrant name lookup writes into this test's buffer.
        let named = unsafe { libc::ptsname_r(master, name.as_mut_ptr(), name.len()) } == 0;
        #[cfg(target_os = "macos")]
        // SAFETY: TIOCPTYGNAME (_IOC(IOC_OUT, 't', 83, 128)) writes the slave
        // name into this 128-byte buffer; ptsname's static one is shared.
        let named = unsafe { libc::ioctl(master, 0x4080_7453, name.as_mut_ptr()) } == 0;
        assert!(named, "PTY slave name");
        // SAFETY: opens the NUL-terminated slave path the kernel just named.
        let slave = unsafe {
            libc::open(
                name.as_ptr(),
                libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
            )
        };
        assert!(slave >= 0, "PTY slave");
        assert!(matches!(
            terminal_input_on(slave, Duration::ZERO),
            TerminalInput::Idle
        ));
        // A whole line: the fresh slave is canonical, unlike the TUI's raw one.
        // SAFETY: a two-byte write to the live master this test owns.
        assert_eq!(unsafe { libc::write(master, b"x\n".as_ptr().cast(), 2) }, 2);
        assert!(matches!(
            terminal_input_on(slave, Duration::from_millis(500)),
            TerminalInput::Ready
        ));
        // SAFETY: closes the master this test owns: the terminal goes away.
        unsafe { libc::close(master) };
        assert!(matches!(
            terminal_input_on(slave, Duration::from_millis(500)),
            TerminalInput::HungUp
        ));
        // SAFETY: closes the slave this test owns.
        unsafe { libc::close(slave) };
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use crate::multiprocess::state::SessionState;
    fn state() -> SessionState {
        SessionState::new(vec!["build".to_owned()], 40, 120, 500)
    }

    #[test]
    fn a_session_stops_only_after_every_entry_settles() {
        let mut session = state();
        assert!(!shutdown_settled(&session, false), "nothing asked to stop");

        session.shutdown_requested = true;
        session.pending_startup = 1;
        assert!(
            !shutdown_settled(&session, true),
            "an entry is still starting"
        );

        session.pending_startup = 0;
        assert!(
            !shutdown_settled(&session, false),
            "startup has not finished"
        );
        assert!(shutdown_settled(&session, true));
        assert!(may_stop_before_drawing(&session, true));
    }

    #[test]
    fn a_failed_startup_draws_one_last_frame_before_stopping() {
        let mut session = state();
        session.shutdown_requested = true;
        session.startup_failed = true;
        session.pending_startup = 2;
        assert!(shutdown_settled(&session, false), "failure ends the wait");
        assert!(
            !may_stop_before_drawing(&session, false),
            "the failure frame must still be drawn"
        );
    }
}

#[cfg(test)]
mod tab_switch_tests {
    use std::path::PathBuf;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use effigy_process::ProcessSupervisor;

    use super::*;
    use crate::core::{LogEntry, LogEntryKind};
    use crate::multiprocess::diagnostics::RuntimeDiagnostics;
    use crate::multiprocess::events::{handle_key_event, KeyEventContext};
    use crate::multiprocess::state::SessionState;
    use crate::multiprocess::view_model::build_active_view_model;

    #[test]
    fn a_queued_scroll_key_uses_the_new_tabs_range_after_switching_tabs() {
        let supervisor =
            ProcessSupervisor::spawn(PathBuf::from("."), Vec::new()).expect("empty supervisor");
        let mut state =
            SessionState::new(vec!["short".to_owned(), "history".to_owned()], 40, 120, 500);
        state.follow_mode.insert("history".to_owned(), false);
        state.scroll_offsets.insert("history".to_owned(), 3);
        state
            .logs
            .get_mut("history")
            .unwrap()
            .extend((0..30).map(|idx| LogEntry {
                styles: None,
                kind: LogEntryKind::Stdout,
                line: format!("history-{idx}"),
            }));
        let short_view = build_active_view_model(&mut state, 5, 20, false);
        assert_eq!(short_view.max_offset, 0);

        let previous = state.active_index;
        handle_key_event(
            &KeyEvent::new(KeyCode::Right, KeyModifiers::NONE),
            KeyEventContext {
                supervisor: &supervisor,
                state: &mut state,
                diagnostics: &mut RuntimeDiagnostics::from_env(),
                options: Default::default(),
                max_offset: short_view.max_offset,
            },
        )
        .expect("switch tab");
        assert!(active_tab_changed(previous, state.active_index));

        // The runtime yields the key batch here, rebuilds the selected view,
        // then handles the still-queued Down key with its fresh range.
        let history_view = build_active_view_model(&mut state, 5, 20, false);
        assert!(history_view.max_offset > 3);
        handle_key_event(
            &KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            KeyEventContext {
                supervisor: &supervisor,
                state: &mut state,
                diagnostics: &mut RuntimeDiagnostics::from_env(),
                options: Default::default(),
                max_offset: history_view.max_offset,
            },
        )
        .expect("scroll selected tab");

        assert_eq!(state.scroll_offset_for("history"), 4);
        assert!(!state.follow_for("history"));
    }
}
