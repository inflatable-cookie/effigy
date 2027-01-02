pub mod config;

mod ansi;
mod format;
mod ingest;
mod sanitize;
mod semantic;
mod vt;

pub use ansi::ansi_line;
pub use format::{format_elapsed, runtime_meta_line, styled_text};
pub use ingest::{ingest_generation_boundary, ingest_styled_chunk};
pub use ingest::{ingest_log_payload, push_entry};
pub use sanitize::sanitize_log_text;
pub use semantic::highlight_plain_line;
pub(crate) use vt::{vt_screen_row_line, VtHistoryCache, VtVisualLayout};

#[cfg(test)]
mod tests;
