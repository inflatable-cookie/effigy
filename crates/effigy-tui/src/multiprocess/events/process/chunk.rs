use effigy_process::ProcessEvent;

use super::super::super::state::SessionState;
use crate::terminal_text::config::{VT_PARSER_COLS, VT_PARSER_ROWS, VT_PARSER_SCROLLBACK};

pub(super) fn handle_chunk_event_impl(event_item: &ProcessEvent, state: &mut SessionState) {
    let had_output = state.mark_process_received_output(&event_item.process);
    if !state.vt_enabled_for(&event_item.process) {
        return;
    }
    if !had_output {
        state.vt_history_cache.remove(&event_item.process);
        state.vt_parsers.insert(
            event_item.process.clone(),
            vt100::Parser::new(VT_PARSER_ROWS, VT_PARSER_COLS, VT_PARSER_SCROLLBACK),
        );
        state.set_vt_saw_chunk_for(&event_item.process, false);
    }
    let Some(chunk) = event_item.chunk.as_ref() else {
        return;
    };
    let Some(parser) = state.vt_parsers.get_mut(&event_item.process) else {
        return;
    };
    state
        .vt_history_cache
        .entry(event_item.process.clone())
        .or_default()
        .process_chunk(parser, chunk);
    state.set_vt_saw_chunk_for(&event_item.process, true);
}
