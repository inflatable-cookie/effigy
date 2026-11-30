use std::collections::{HashMap, HashSet};
use std::num::NonZeroU16;
use std::time::Instant;

use vt100::Parser as VtParser;

use crate::core::{InputMode, LogEntry};

use super::{ProcessStartupState, SessionState};

impl SessionState {
    pub fn new(
        process_names: Vec<String>,
        vt_rows: u16,
        vt_cols: u16,
        vt_scrollback: usize,
    ) -> Self {
        let logs = map_for_processes(&process_names, std::collections::VecDeque::<LogEntry>::new);
        let scroll_offsets = map_for_processes(&process_names, || 0usize);
        let follow_mode = map_for_processes(&process_names, || true);
        let output_seen = map_for_processes(&process_names, || false);
        let restart_pending = map_for_processes(&process_names, || false);
        let process_started_at = map_for_processes(&process_names, Instant::now);
        let process_restart_count = map_for_processes(&process_names, || 0usize);
        let startup_states = map_for_processes(&process_names, || ProcessStartupState::Waiting);
        let vt_parsers = map_for_processes(&process_names, || {
            // vt100 rejects a zero dimension; clamp it to one cell instead.
            VtParser::new(
                NonZeroU16::new(vt_rows).unwrap_or(NonZeroU16::MIN),
                NonZeroU16::new(vt_cols).unwrap_or(NonZeroU16::MIN),
                vt_scrollback,
            )
        });
        let vt_saw_chunk = map_for_processes(&process_names, || false);

        Self {
            process_names,
            logs,
            scroll_offsets,
            follow_mode,
            output_seen,
            restart_pending,
            process_started_at,
            process_restart_count,
            active_index: 0,
            startup_focus: None,
            startup_focus_overridden: false,
            input_line: String::new(),
            input_mode: InputMode::Command,
            shell_capture_mode: false,
            show_help: false,
            show_options: false,
            options_index: 0,
            footer_message: None,
            exit_states: HashMap::new(),
            startup_states,
            entry_waits: HashMap::new(),
            startup_failed: false,
            pending_startup: 0,
            shutdown_on_exit_processes: HashSet::new(),
            shutdown_requested: false,
            spinner_tick: 0,
            vt_enabled_processes: HashSet::new(),
            vt_parsers,
            vt_saw_chunk,
            vt_history_cache: HashMap::new(),
        }
    }
}

fn map_for_processes<T, F>(process_names: &[String], mut value_fn: F) -> HashMap<String, T>
where
    F: FnMut() -> T,
{
    process_names
        .iter()
        .map(|name| (name.clone(), value_fn()))
        .collect::<HashMap<String, T>>()
}
