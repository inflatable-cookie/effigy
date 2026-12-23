use crate::multiprocess::{SessionEntry, SessionProcesses};

use super::diagnostics::RuntimeDiagnostics;
use super::events;
use super::state::SessionState;
use super::MultiProcessTuiError;

mod progress;
mod summary;
mod terminal;

pub(super) use terminal::{init_terminal, TuiTerminal};

pub(super) fn restore_terminal(terminal: &mut TuiTerminal) -> Result<(), std::io::Error> {
    terminal::restore_terminal(terminal)
}

pub(super) fn shutdown_and_render_summary(
    terminal: &mut TuiTerminal,
    supervisor: &dyn SessionProcesses,
    state: &mut SessionState,
    diagnostics: &mut RuntimeDiagnostics,
    vt_emulator_enabled: bool,
) -> Result<Vec<SessionEntry>, MultiProcessTuiError> {
    progress::run_shutdown_with_progress(terminal, supervisor);
    // Drain bytes and host statuses produced just before the session closed so
    // they reach the summary instead of being lost when the event loop exits.
    events::drain_pending_events(supervisor, state, diagnostics, vt_emulator_enabled);

    // The session's own final state for every entry it supervised is the one
    // outcome authority: the same facts the summary renders are the facts a
    // caller projects, so no caller re-derives a pass from the absence of a
    // failure.
    let mut entries = supervisor
        .entry_states()
        .into_iter()
        .map(|(name, state)| SessionEntry { name, state })
        .collect::<Vec<SessionEntry>>();
    entries.sort_by(|left, right| left.name.cmp(&right.name));

    terminal::restore_terminal(terminal)?;
    summary::render_process_summary(
        &entries,
        &state.logs,
        &state.process_started_at,
        diagnostics,
    )?;

    Ok(entries)
}
