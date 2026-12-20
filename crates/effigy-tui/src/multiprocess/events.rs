use crossterm::event::KeyEvent;

use effigy_process::ProcessEventKind;

use super::SessionProcesses;
use std::time::Instant;

use super::config::{EVENT_DRAIN_WAIT, MAX_EVENT_DRAIN_TIME};
use super::diagnostics::RuntimeDiagnostics;
use super::state::{ProcessStartupState, SessionState};
use super::{MultiProcessTuiError, MultiProcessTuiOptions};

mod input;
mod key_command;
mod key_insert;
mod options;
mod process;
use key_command::{handle_command_key, handle_pre_dispatch_key, handle_shell_shortcuts};
use key_insert::handle_insert_key;
use process::{handle_chunk_event, handle_exit_event, handle_stderr_event, handle_stdout_event};

pub(super) enum LoopControl {
    Continue,
    Quit,
}

pub(super) struct KeyEventContext<'a> {
    pub(super) supervisor: &'a dyn SessionProcesses,
    pub(super) state: &'a mut SessionState,
    pub(super) diagnostics: &'a mut RuntimeDiagnostics,
    pub(super) options: MultiProcessTuiOptions,
    pub(super) max_offset: usize,
}

pub(super) fn drain_process_events(
    supervisor: &dyn SessionProcesses,
    state: &mut SessionState,
    diagnostics: &mut RuntimeDiagnostics,
    max_events: usize,
    vt_emulator_enabled: bool,
) {
    let started_at = Instant::now();
    let mut drained_events = 0usize;
    while drained_events < max_events {
        if should_stop_draining(started_at, drained_events) {
            break;
        }
        let Some(event_item) = supervisor.next_event_timeout(EVENT_DRAIN_WAIT) else {
            break;
        };
        drained_events += 1;
        let render_startup_state = match event_item.kind {
            ProcessEventKind::Starting => {
                state.record_startup_state(&event_item.process, ProcessStartupState::Starting);
                true
            }
            ProcessEventKind::Started => {
                if let Some(buffer) = state.logs.get_mut(&event_item.process) {
                    crate::terminal_text::ingest_generation_boundary(buffer);
                }
                // It has started, so it no longer waits: the tab follows the
                // process's own state from here (effigy#458).
                state.entry_waits.remove(&event_item.process);
                state.clear_restart_pending_for(&event_item.process);
                state.record_startup_state(&event_item.process, ProcessStartupState::Running);
                state.pending_startup = state.pending_startup.saturating_sub(1);
                true
            }
            ProcessEventKind::StartupFailed => {
                state.record_startup_state(&event_item.process, ProcessStartupState::Failed);
                state.clear_restart_pending_for(&event_item.process);
                state.exit_states.insert(
                    event_item.process.clone(),
                    crate::core::ProcessExitState::Failure,
                );
                state.set_footer_message(format!("{} failed to start", event_item.process));
                state.startup_failed = true;
                state.shutdown_requested = true;
                state.pending_startup = state.pending_startup.saturating_sub(1);
                true
            }
            _ => false,
        };
        if render_startup_state {
            break;
        }
        if !state.logs.contains_key(&event_item.process) {
            continue;
        }
        match event_item.kind {
            ProcessEventKind::Starting
            | ProcessEventKind::Started
            | ProcessEventKind::StartupFailed => {}
            ProcessEventKind::StdoutChunk | ProcessEventKind::StderrChunk => {
                handle_chunk_event(&event_item, state, diagnostics, vt_emulator_enabled)
            }
            ProcessEventKind::Styled => {
                if let Ok(chunk) = serde_json::from_str::<effigy_core::terminal_text::StyledChunk>(
                    &event_item.payload,
                ) {
                    if let Some(buffer) = state.logs.get_mut(&event_item.process) {
                        crate::terminal_text::ingest_styled_chunk(buffer, chunk);
                    }
                    state.mark_process_received_output(&event_item.process);
                }
            }
            ProcessEventKind::Stdout => {
                if handle_stdout_event(&event_item, state, diagnostics, vt_emulator_enabled) {
                    continue;
                }
            }
            ProcessEventKind::Stderr => {
                if handle_stderr_event(&event_item, state, diagnostics, vt_emulator_enabled) {
                    continue;
                }
            }
            ProcessEventKind::Exit => handle_exit_event(&event_item, state, diagnostics),
        }
    }
}

fn should_stop_draining(started_at: Instant, drained_events: usize) -> bool {
    drained_events > 0 && started_at.elapsed() >= MAX_EVENT_DRAIN_TIME
}

pub(super) fn handle_key_event(
    key: &KeyEvent,
    context: KeyEventContext<'_>,
) -> Result<LoopControl, MultiProcessTuiError> {
    let KeyEventContext {
        supervisor,
        state,
        diagnostics,
        options,
        max_offset,
    } = context;
    diagnostics.record_keypress(key);
    let active_process = state.active_process().to_owned();
    let active_is_shell = active_process == "shell";

    if let Some(control) =
        handle_shell_shortcuts(key, supervisor, state, &active_process, active_is_shell)?
    {
        return Ok(control);
    }
    if let Some(control) = handle_pre_dispatch_key(key, state, options) {
        return Ok(control);
    }
    if let Some(control) = options::handle_options_overlay_key(key, supervisor, state, max_offset)?
    {
        return Ok(control);
    }
    if state.input_mode == crate::core::InputMode::Insert {
        handle_insert_key(key, supervisor, state, max_offset)?;
        return Ok(LoopControl::Continue);
    }
    handle_command_key(key, state, max_offset)
}
#[cfg(test)]
#[path = "events/tests.rs"]
mod tests;
