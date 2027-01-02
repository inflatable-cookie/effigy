use crate::core::LogEntryKind;
use effigy_process::ProcessEvent;

use super::super::super::state::SessionState;
use super::super::super::terminal_text::ingest_log_payload;

pub(super) fn handle_stdout_event_impl(
    event_item: &ProcessEvent,
    state: &mut SessionState,
) -> bool {
    if state.vt_enabled_for(&event_item.process) {
        return true;
    }
    state.mark_process_received_output(&event_item.process);
    if let Some(buffer) = state.logs.get_mut(&event_item.process) {
        ingest_log_payload(buffer, LogEntryKind::Stdout, &event_item.payload);
    }
    false
}

pub(super) fn handle_stderr_event_impl(
    event_item: &ProcessEvent,
    state: &mut SessionState,
) -> bool {
    if state.vt_enabled_for(&event_item.process) {
        return true;
    }
    state.mark_process_received_output(&event_item.process);
    if let Some(buffer) = state.logs.get_mut(&event_item.process) {
        ingest_log_payload(buffer, LogEntryKind::Stderr, &event_item.payload);
    }
    false
}
