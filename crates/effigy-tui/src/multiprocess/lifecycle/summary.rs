use std::collections::{HashMap, VecDeque};
use std::io::IsTerminal;
use std::time::Instant;

use effigy_core::widgets::KeyValue;
use effigy_ui::theme::{resolve_color_enabled, Theme};
use effigy_ui::{OutputMode, PlainRenderer, Renderer};

use super::super::diagnostics::RuntimeDiagnostics;
use super::super::terminal_text::{format_elapsed, styled_text};
use super::super::{MultiProcessTuiError, SessionEntry, SessionEntryState};
use crate::core::{LogEntry, LogEntryKind};

const FAILURE_TAIL_LINES: usize = 24;
const FAILURE_TAIL_MAX_BYTES: usize = 4096;
const FAILURE_ERROR_BLOCK_MAX_LINES: usize = 64;
const FAILURE_ERROR_BLOCK_MAX_BYTES: usize = 8192;
const STARTUP_FAILED_MARKER: &str = "[managed] startup failed:";

pub(super) fn render_process_summary(
    entries: &[SessionEntry],
    process_logs: &HashMap<String, VecDeque<LogEntry>>,
    process_started_at: &HashMap<String, Instant>,
    diagnostics: &RuntimeDiagnostics,
) -> Result<(), MultiProcessTuiError> {
    let mut renderer = PlainRenderer::stdout(OutputMode::from_env());
    renderer.section("Process Results")?;
    let color_enabled =
        resolve_color_enabled(OutputMode::from_env(), std::io::stdout().is_terminal());
    let theme = Theme::default();
    let now = Instant::now();

    for entry in entries {
        let elapsed = process_started_at
            .get(&entry.name)
            .map(|started| format_elapsed(now.saturating_duration_since(*started)))
            .unwrap_or_else(|| "0s".to_owned());
        renderer.key_values(&[KeyValue::new(
            entry.name.clone(),
            format_process_status(&entry.state, &elapsed, color_enabled, theme),
        )])?;
    }
    renderer.text("")?;
    render_failure_output_section(&mut renderer, entries, process_logs)?;

    render_diagnostics_section(&mut renderer, diagnostics)?;
    Ok(())
}

fn render_failure_output_section(
    renderer: &mut PlainRenderer<effigy_core::output_cap::ProcessStdout>,
    entries: &[SessionEntry],
    process_logs: &HashMap<String, VecDeque<LogEntry>>,
) -> Result<(), MultiProcessTuiError> {
    let failures = failure_output(entries, process_logs);
    if failures.is_empty() {
        return Ok(());
    }

    renderer.section("Failure Output")?;
    for (name, tail) in failures {
        renderer.text(&format!("{name}:"))?;
        for line in tail {
            if line.is_empty() {
                renderer.text("")?;
            } else {
                renderer.text(&format!("  {line}"))?;
            }
        }
        renderer.text("")?;
    }
    Ok(())
}

/// The output a failed entry left behind, by entry. A stopped or unstarted
/// entry produced no failure to explain, so it contributes nothing.
fn failure_output<'a>(
    entries: &'a [SessionEntry],
    process_logs: &'a HashMap<String, VecDeque<LogEntry>>,
) -> Vec<(&'a str, Vec<String>)> {
    entries
        .iter()
        .filter(|entry| matches!(entry.state, SessionEntryState::Failed { .. }))
        .filter_map(|entry| {
            let logs = process_logs.get(&entry.name)?;
            let tail = failure_log_tail(logs);
            (!tail.is_empty()).then_some((entry.name.as_str(), tail))
        })
        .collect::<Vec<(&str, Vec<String>)>>()
}

fn failure_log_tail(logs: &VecDeque<LogEntry>) -> Vec<String> {
    let all_lines = extract_log_lines(logs);
    if all_lines.is_empty() {
        return Vec::new();
    }
    // Only apply `[error]`-block extraction and teardown scoping to the
    // managed startup output log (marked by `[managed] startup failed:`).
    // Workloads and host processes keep their trailing lines so app logs that
    // prefix lines with `[error]` never lose later unindented failure text.
    if let Some(idx) = all_lines
        .iter()
        .rposition(|line| line.trim_start().starts_with(STARTUP_FAILED_MARKER))
    {
        let scope = &all_lines[..=idx];
        if let Some(block) = extract_error_block(scope) {
            return block;
        }
        return bounded_log_tail(scope, FAILURE_TAIL_LINES, FAILURE_TAIL_MAX_BYTES);
    }
    bounded_log_tail(&all_lines, FAILURE_TAIL_LINES, FAILURE_TAIL_MAX_BYTES)
}

fn extract_log_lines(logs: &VecDeque<LogEntry>) -> Vec<String> {
    let mut lines = Vec::new();
    for entry in logs {
        if matches!(entry.kind, LogEntryKind::Exit) {
            continue;
        }
        if entry.styles.is_some() {
            let text = entry.line.strip_suffix('\n').unwrap_or(&entry.line);
            for line in text.split('\n') {
                lines.push(line.trim_end().to_owned());
            }
        } else {
            for line in entry.line.lines() {
                lines.push(line.trim_end().to_owned());
            }
        }
    }
    lines
}

fn is_next_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with("Next:") || trimmed.starts_with("next:")
}

fn is_error_continuation(line: &str) -> bool {
    !line.trim().is_empty()
        && (line.starts_with(' ') || line.starts_with('\t') || is_next_line(line))
}

fn extract_error_block(lines: &[String]) -> Option<Vec<String>> {
    let start = lines.iter().rposition(|line| {
        let trimmed = line.trim_start();
        trimmed.starts_with("[error] ") || trimmed == "[error]"
    })?;
    let mut block = vec![lines[start].clone()];
    let mut index = start + 1;
    while index < lines.len() {
        if lines[index].trim().is_empty() {
            let mut lookahead = index + 1;
            while lookahead < lines.len() && lines[lookahead].trim().is_empty() {
                lookahead += 1;
            }
            if lookahead < lines.len() && is_error_continuation(&lines[lookahead]) {
                block.push(String::new());
                index = lookahead;
                continue;
            }
            break;
        }
        if is_error_continuation(&lines[index]) {
            block.push(lines[index].clone());
            index += 1;
        } else {
            break;
        }
    }
    Some(bound_error_block(block))
}

fn bound_error_block(block: Vec<String>) -> Vec<String> {
    let total_bytes: usize = block.iter().map(|line| line.len() + 1).sum();
    if block.len() <= FAILURE_ERROR_BLOCK_MAX_LINES && total_bytes <= FAILURE_ERROR_BLOCK_MAX_BYTES
    {
        return block;
    }
    let next_line = block.iter().rev().find(|line| is_next_line(line)).cloned();
    let reserve = next_line.as_ref().map_or(0, |line| line.len() + 6);
    let byte_limit = FAILURE_ERROR_BLOCK_MAX_BYTES.saturating_sub(reserve);
    let line_limit = FAILURE_ERROR_BLOCK_MAX_LINES.saturating_sub(usize::from(next_line.is_some()));
    let mut out = Vec::new();
    let mut used_bytes = 0usize;
    let mut truncated = false;
    for line in &block {
        let cost = line.len() + 1;
        if out.len() >= line_limit || (!out.is_empty() && used_bytes + cost > byte_limit) {
            truncated = true;
            break;
        }
        if cost > byte_limit && out.is_empty() {
            let mut end = byte_limit;
            while !line.is_char_boundary(end) {
                end = end.saturating_sub(1);
            }
            out.push(line[..end].to_owned());
            truncated = true;
            break;
        }
        used_bytes += cost;
        out.push(line.clone());
    }
    if truncated {
        if let Some(next) = next_line {
            if !out.iter().any(|line| line == &next) {
                out.push("  …".to_owned());
                out.push(next);
            }
        }
    }
    out
}

fn bounded_log_tail(lines: &[String], max_lines: usize, max_bytes: usize) -> Vec<String> {
    let non_empty: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .filter(|line| !line.trim().is_empty())
        .collect();
    let start = non_empty.len().saturating_sub(max_lines);
    let slice = &non_empty[start..];
    let mut kept: Vec<String> = Vec::new();
    let mut used_bytes = 0usize;
    for line in slice.iter().rev() {
        let cost = line.len() + usize::from(!kept.is_empty());
        if used_bytes + cost > max_bytes {
            if kept.is_empty() {
                let mut offset = line.len().saturating_sub(max_bytes);
                while !line.is_char_boundary(offset) {
                    offset += 1;
                }
                kept.push(line[offset..].to_owned());
            }
            break;
        }
        used_bytes += cost;
        kept.push((*line).to_owned());
    }
    kept.reverse();
    kept
}

fn render_diagnostics_section(
    renderer: &mut PlainRenderer<effigy_core::output_cap::ProcessStdout>,
    diagnostics: &RuntimeDiagnostics,
) -> Result<(), MultiProcessTuiError> {
    if !diagnostics.enabled() {
        return Ok(());
    }

    renderer.section("TUI Diagnostics")?;
    renderer.key_values(&[
        KeyValue::new("elapsed-ms", diagnostics.elapsed_ms().to_string()),
        KeyValue::new("frames", diagnostics.frame_count().to_string()),
        KeyValue::new("keypresses", diagnostics.keypress_count().to_string()),
        KeyValue::new("stdout-chunks", diagnostics.stdout_chunks().to_string()),
        KeyValue::new("stderr-chunks", diagnostics.stderr_chunks().to_string()),
        KeyValue::new("stdout-lines", diagnostics.stdout_lines().to_string()),
        KeyValue::new("stderr-lines", diagnostics.stderr_lines().to_string()),
        KeyValue::new("exit-events", diagnostics.exit_events().to_string()),
        KeyValue::new("vt-resets", diagnostics.vt_resets().to_string()),
    ])?;
    renderer.text("")?;
    let traces = diagnostics.traces();
    if !traces.is_empty() {
        renderer.bullet_list("trace", &traces)?;
        renderer.text("")?;
    }
    Ok(())
}

fn format_process_status(
    state: &SessionEntryState,
    elapsed: &str,
    color_enabled: bool,
    theme: Theme,
) -> String {
    match state {
        SessionEntryState::Passed if color_enabled => format!(
            "{} {}",
            styled_text(theme.success, "✓ OK"),
            styled_text(theme.muted, elapsed)
        ),
        SessionEntryState::Passed => format!("OK {elapsed}"),
        SessionEntryState::Failed { detail, .. } if color_enabled => format!(
            "{} {}",
            styled_text(theme.error, detail),
            styled_text(theme.muted, elapsed)
        ),
        SessionEntryState::Failed { detail, .. } => format!("{detail} {elapsed}"),
        SessionEntryState::Stopped { detail } if color_enabled => format!(
            "{} {}",
            styled_text(theme.muted, detail),
            styled_text(theme.muted, elapsed)
        ),
        SessionEntryState::Stopped { detail } => format!("{detail} {elapsed}"),
        SessionEntryState::NotStarted if color_enabled => format!(
            "{} {}",
            styled_text(theme.muted, "not started"),
            styled_text(theme.muted, elapsed)
        ),
        SessionEntryState::NotStarted => format!("not started {elapsed}"),
    }
}

#[cfg(test)]
#[path = "summary/tests.rs"]
mod tests;
