//! Where one invocation delivers a manifest warning, and how manifest warnings
//! and errors are formatted.
//!
//! [`warn`] prints a warning to stderr once per process, and always collects it
//! for the JSON envelope. A `--json` invocation never writes it to stderr and
//! carries it in the envelope's `warnings` ([`take_pending`]); a nested Effigy
//! invocation stays quiet on stderr, because its parent already said it.
//! Parents mark nested invocations by setting the same
//! `EFFIGY_INTERNAL_SUPPRESS_HEADER` marker they use to keep the CLI header
//! from repeating. The marker routes warnings and the header only: a nested
//! invocation that asked for `--json` still gets its `effigy.command.v1`
//! envelope (effigy#330).

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// The marker a parent sets on a nested Effigy invocation.
const NESTED_INVOCATION_ENV: &str = "EFFIGY_INTERNAL_SUPPRESS_HEADER";

/// Where this invocation delivers a warning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RetiredNoticeDelivery {
    /// stderr, once per process.
    #[default]
    Stderr,
    /// The JSON envelope's `warnings`; never stderr.
    JsonEnvelope,
}

#[derive(Debug, Default)]
struct Ledger {
    delivery: RetiredNoticeDelivery,
    /// Warnings this process already printed or collected.
    seen: HashSet<String>,
    /// Warnings waiting for the JSON envelope.
    pending: Vec<String>,
}

fn ledger() -> &'static Mutex<Ledger> {
    static LEDGER: OnceLock<Mutex<Ledger>> = OnceLock::new();
    LEDGER.get_or_init(|| Mutex::new(Ledger::default()))
}

fn lock_ledger() -> std::sync::MutexGuard<'static, Ledger> {
    match ledger().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// One plain-English warning or error, rendered the same way everywhere in
/// `effigy-manifest` (which must stay self-contained: it does not depend on
/// `effigy-ui`). The shape matches [`effigy_ui::HumanError`]: a short
/// headline up top, an optional one-paragraph explanation, a clear `Next:`
/// action, and a separated `Details:` block for paths, pins, declared inputs
/// and keys. Sections are separated by blank lines; the body lines carry a
/// two-space indent and each `Details:` row a four-space indent. Empty
/// sections are omitted cleanly, so a headline-only message stays one line.
///
/// ```text
/// [warning] Ignoring `php_version` from your global config for `acme`
///
///   The pinned copy of `acme` does not declare `php_version`.
///
///   Next: Remove or fix `[bundle.acme].inputs.php_version` in ~/.effigy/config.toml.
///
///   Details:
///     manifest: /repo/effigy.toml
///     bundle: acme (abc12345…)
/// ```
#[allow(clippy::too_many_arguments)]
fn format_report(
    tag: Option<&str>,
    headline: &str,
    explanation: Option<&str>,
    next: Option<&str>,
    details: &[(&str, &str)],
) -> String {
    let mut report = String::new();
    if let Some(tag) = tag {
        report.push_str(&format!("[{tag}] "));
    }
    report.push_str(headline.trim());
    let mut section = |body: &str| {
        let body = body.trim();
        if !body.is_empty() {
            report.push_str("\n\n  ");
            report.push_str(&body.replace('\n', "\n  "));
        }
    };
    if let Some(explanation) = explanation {
        section(explanation);
    }
    if let Some(next) = next {
        let next = next.trim();
        if !next.is_empty() {
            section(&format!("Next: {next}"));
        }
    }
    let rows = details
        .iter()
        .map(|(key, value)| (key.trim(), value.trim()))
        .filter(|(key, value)| !key.is_empty() && !value.is_empty())
        .collect::<Vec<_>>();
    if !rows.is_empty() {
        report.push_str("\n\n  Details:");
        for (key, value) in rows {
            report.push_str(&format!("\n    {key}: {value}"));
        }
    }
    report
}

/// Format one manifest warning for the notice ledger.
pub(crate) fn format_warning(
    headline: &str,
    explanation: Option<&str>,
    next: Option<&str>,
    details: &[(&str, &str)],
) -> String {
    format_report(Some("warning"), headline, explanation, next, details)
}

/// Format one manifest error body: the same headline / `Next:` / `Details:`
/// shape without the `[warning]` tag, since the error channel already names
/// the failure (`manifest compose failed in …`).
pub(crate) fn format_error_detail(
    headline: &str,
    explanation: Option<&str>,
    next: Option<&str>,
    details: &[(&str, &str)],
) -> String {
    format_report(None, headline, explanation, next, details)
}

/// Choose this invocation's notice channel. The binary calls this before it
/// answers a command; the default is the ordinary stderr notice.
pub fn set_delivery(delivery: RetiredNoticeDelivery) {
    lock_ledger().delivery = delivery;
}

/// Notices collected for the JSON envelope, drained once.
pub fn take_pending() -> Vec<String> {
    std::mem::take(&mut lock_ledger().pending)
}

/// Deliver one configuration warning this invocation found.
///
/// A warning is a fact about this process's own configuration, so it
/// prints once per process to stderr in text mode and joins the JSON
/// envelope's `warnings` in `--json` mode. Both channels dedupe exact repeats,
/// so a manifest that composes more than once still says it once. The warning
/// is always collected for the envelope as well as printed, because routing
/// may load a manifest before the invocation has decided it is a JSON one.
///
/// A nested invocation's parent already spoke for the checkout, so stderr
/// stays quiet. The
/// envelope still carries the warning when the child asked for `--json`.
pub fn warn(message: impl Into<String>) {
    let message = message.into();
    let mut ledger = lock_ledger();
    if !ledger.seen.insert(message.clone()) {
        return;
    }
    ledger.pending.push(message.clone());
    if ledger.delivery != RetiredNoticeDelivery::JsonEnvelope && !is_nested_invocation() {
        let _ = effigy_core::output_cap::write(
            effigy_core::output_cap::Stream::Stderr,
            format!("{message}\n").as_bytes(),
        );
    }
}

fn is_nested_invocation() -> bool {
    std::env::var(NESTED_INVOCATION_ENV)
        .map(|value| matches!(value.trim(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_warning_names_the_headline_the_next_action_and_the_details() {
        let rendered = super::format_warning(
            "Ignoring `php_version` from your global config for `acme`",
            Some("The pinned copy of `acme` does not declare `php_version`."),
            Some("Remove or fix `[bundle.acme].inputs.php_version`."),
            &[("manifest", "/repo/effigy.toml"), ("bundle", "acme")],
        );
        assert_eq!(
            rendered,
            "[warning] Ignoring `php_version` from your global config for `acme`\n\
             \n  The pinned copy of `acme` does not declare `php_version`.\n\
             \n  Next: Remove or fix `[bundle.acme].inputs.php_version`.\n\
             \n  Details:\n    manifest: /repo/effigy.toml\n    bundle: acme",
            "{rendered}"
        );
    }

    #[test]
    fn empty_warning_sections_are_omitted_cleanly() {
        assert_eq!(
            super::format_warning(" headline ", None, Some(" "), &[]),
            "[warning] headline"
        );
        assert_eq!(
            super::format_error_detail("headline", Some("why"), None, &[]),
            "headline\n\n  why"
        );
    }
}
