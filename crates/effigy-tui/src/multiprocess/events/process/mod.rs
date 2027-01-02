use std::collections::HashMap;

use crate::core::ProcessExitState;
use effigy_process::ProcessEvent;

use super::super::state::SessionState;

mod chunk;
mod exit;
mod line;
#[cfg(test)]
mod tests;

pub(super) fn all_processes_exited(
    exit_states: &HashMap<String, ProcessExitState>,
    process_count: usize,
) -> bool {
    process_count > 0 && exit_states.len() >= process_count
}

pub(super) fn handle_chunk_event(event_item: &ProcessEvent, state: &mut SessionState) {
    chunk::handle_chunk_event_impl(event_item, state);
}

pub(super) fn handle_stdout_event(event_item: &ProcessEvent, state: &mut SessionState) -> bool {
    line::handle_stdout_event_impl(event_item, state)
}

pub(super) fn handle_stderr_event(event_item: &ProcessEvent, state: &mut SessionState) -> bool {
    line::handle_stderr_event_impl(event_item, state)
}

pub(super) fn handle_exit_event(event_item: &ProcessEvent, state: &mut SessionState) {
    exit::handle_exit_event_impl(event_item, state);
}
