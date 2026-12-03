//! Container health check probing, delegated to [`barge_containers::health`].
//!
//! Effigy parses declared `http://` and `tcp://` health check strings,
//! resolves any non-`localhost` hostnames to IP literals (because Barge only
//! accepts IP literals and `localhost` so attempt teardown stays exact), and
//! delegates probing and readiness loops to `barge_containers::health`.

use barge_containers::health::readiness::{
    wait_until_ready, ReadinessBudget, ReadinessConfig, ReadinessOutcome,
};
pub use barge_containers::health::{
    run_probe, CommandProbeTransport, HealthError, HealthProbe as BargeHealthProbe, HttpStatus,
    ProbeFailure, ProbeKind, ProbeOutcome,
};
use barge_containers::transport::LocalTransport;
use effigy_ui::steps::ProgressFrame;

pub mod readiness;

use std::net::{IpAddr, ToSocketAddrs};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Per-attempt connect and HTTP status-line timeout.
const PROBE_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(400);
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// The answer one probe of a declared health check gave.
///
/// A definite status line is evidence, not an unfinished attempt: the service
/// answered the request Effigy sent, so waiting cannot change that answer
/// (effigy#455). A probe with no answer at all keeps its existing budgeted
/// wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthProbe {
    /// The check answered in the ready class its form declares.
    Ready,
    /// The check answered a definite status line outside the ready class,
    /// reported with the status it observed.
    StatusMismatch(u16),
    /// The check did not answer: a closed port, an incomplete response, or a
    /// form this probe cannot test.
    Unanswered,
}

/// Probe a health check once and return whether the service is healthy.
pub fn probe_health(check: &str) -> bool {
    probe_health_detail(check) == HealthProbe::Ready
}

/// Probe a health check once, keeping the answer the service gave.
pub fn probe_health_detail(check: &str) -> HealthProbe {
    let Some(kind) = parse_probe_kind(check) else {
        return HealthProbe::Unanswered;
    };
    let probe = BargeHealthProbe::new(kind, PROBE_ATTEMPT_TIMEOUT);
    match run_probe(&probe, &LocalTransport::new()) {
        Ok(ProbeOutcome::Ready) => HealthProbe::Ready,
        Ok(ProbeOutcome::StatusMismatch(status)) => HealthProbe::StatusMismatch(status),
        _ => HealthProbe::Unanswered,
    }
}

/// Quick health status check — returns a label for display.
pub fn probe_health_status(check: Option<&str>) -> Option<&'static str> {
    match check {
        None => None,
        Some(check) if probe_health(check) => Some("ready"),
        Some(_) => Some("waiting"),
    }
}

/// Why a declared container health check did not come ready.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthWaitError {
    /// The declared budget was spent without the check answering ready.
    NotReady {
        subject: String,
        check: String,
        timeout_secs: u64,
    },
    /// The check answered a definite status line outside its ready class, so
    /// the declared budget is not spent (effigy#455).
    StatusMismatch {
        subject: String,
        check: String,
        status: u16,
        timeout_secs: u64,
    },
}

impl HealthWaitError {
    /// What the check belonged to: a container identity, or the honest
    /// environment-and-service description the caller supplied when the
    /// runtime could not name the container.
    pub fn subject(&self) -> &str {
        match self {
            Self::NotReady { subject, .. } | Self::StatusMismatch { subject, .. } => subject,
        }
    }

    /// The declared check itself.
    pub fn check(&self) -> &str {
        match self {
            Self::NotReady { check, .. } | Self::StatusMismatch { check, .. } => check,
        }
    }

    /// How the wait ended, as a stable token.
    pub fn outcome(&self) -> &'static str {
        match self {
            Self::NotReady { .. } => "not_ready",
            Self::StatusMismatch { .. } => "status_mismatch",
        }
    }

    /// The status the check answered, when it answered a definite one.
    pub fn observed_status(&self) -> Option<u16> {
        match self {
            Self::NotReady { .. } => None,
            Self::StatusMismatch { status, .. } => Some(*status),
        }
    }

    /// The declared budget this wait had.
    pub fn timeout_secs(&self) -> u64 {
        match self {
            Self::NotReady { timeout_secs, .. } | Self::StatusMismatch { timeout_secs, .. } => {
                *timeout_secs
            }
        }
    }
}

impl std::fmt::Display for HealthWaitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotReady {
                subject,
                check,
                timeout_secs,
            } => write!(
                formatter,
                "the health check of {subject} (`{check}`) did not become ready within {timeout_secs}s"
            ),
            Self::StatusMismatch {
                subject,
                check,
                status,
                timeout_secs,
            } => write!(
                formatter,
                "the health check of {subject} (`{check}`) answered HTTP {status} where a 2xx or 3xx status is required (status_mismatch); a definite answer is terminal, so the declared {timeout_secs}s budget is not spent"
            ),
        }
    }
}

/// Wait for a container health check to pass within a timeout.
///
/// `subject` is what the check belongs to: the container identity the runtime
/// reports, or an honest environment-and-service description when the runtime
/// could not name one. Frames and the refusal use that phrase instead of
/// calling an environment a container (effigy#460).
///
/// Returns `Some("ready")` on success, `Some("interrupted")` if the
/// stop flag is set, or the reason the check did not come ready. A check that
/// answers a definite status line outside its ready class ends the wait at
/// once and reports what it answered (effigy#455).
pub fn wait_for_ready(
    subject: &str,
    check: Option<&str>,
    timeout_secs: u64,
    stop_requested: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Option<&'static str>, HealthWaitError> {
    let Some(check) = check else {
        return Ok(None);
    };
    let started = Instant::now();
    let total_budget = Duration::from_secs(timeout_secs);
    let (progress, step) = health_wait_progress(subject, check);
    let cancel = || stop_requested.is_some_and(|flag| flag.load(Ordering::Relaxed));

    // If the check uses a non-localhost hostname that cannot yet be resolved,
    // wait until it resolves or the overall budget expires, then hand off to
    // Barge's readiness loop for the remaining budget.
    let mut attempts_offset = 0_u32;
    let kind = loop {
        if cancel() {
            step.finish_clear();
            return Ok(Some("interrupted"));
        }
        if let Some(kind) = parse_probe_kind(check) {
            break Some(kind);
        }
        let Some(remaining) = total_budget
            .checked_sub(started.elapsed())
            .filter(|left| !left.is_zero())
        else {
            break None;
        };
        attempts_offset = attempts_offset.saturating_add(1);
        progress.update(|previous| {
            ProgressFrame::new(format!(
                "probing `{check}` for {subject} (attempt {attempts_offset})"
            ))
            .label(format!("Checking {subject}"))
            .observations_from(previous)
        });
        progress.blocker(
            format!("`{check}` did not answer healthy"),
            "Health check has not answered",
        );
        std::thread::sleep(POLL_INTERVAL.min(remaining));
    };

    if let Some(kind) = kind {
        let remaining = total_budget.saturating_sub(started.elapsed());
        let config = ReadinessConfig {
            probe: BargeHealthProbe::new(kind, PROBE_ATTEMPT_TIMEOUT),
            budget: ReadinessBudget {
                total: remaining,
                poll_interval: POLL_INTERVAL,
            },
        };
        let mut on_progress = |info: &readiness::ReadinessProgress<'_>| {
            if info.last_failure.is_some() {
                progress.blocker(
                    format!("`{check}` did not answer healthy"),
                    "Health check has not answered",
                );
            }
            let attempt = attempts_offset.saturating_add(info.attempt);
            progress.update(|previous| {
                ProgressFrame::new(format!(
                    "probing `{check}` for {subject} (attempt {attempt})"
                ))
                .label(format!("Checking {subject}"))
                .observations_from(previous)
            });
        };
        match wait_until_ready(&config, &LocalTransport::new(), &cancel, &mut on_progress) {
            Ok(ReadinessOutcome::Ready { .. }) => {
                step.succeed(&format!("{subject} reports healthy"));
                return Ok(Some("ready"));
            }
            Ok(ReadinessOutcome::Cancelled { .. }) => {
                step.finish_clear();
                return Ok(Some("interrupted"));
            }
            Ok(ReadinessOutcome::StatusMismatch { status, .. }) => {
                let error = HealthWaitError::StatusMismatch {
                    subject: subject.to_owned(),
                    check: check.to_owned(),
                    status,
                    timeout_secs,
                };
                step.fail(&format!(
                    "{subject} answered HTTP {status} for `{check}`, not a ready status"
                ));
                return Err(error);
            }
            Ok(_) | Err(_) => {
                // Timed out or invalid probe specs (e.g., whitespace in HTTP path) cannot pass.
            }
        }
    }

    step.fail(&format!(
        "{subject} did not report healthy within {timeout_secs}s ({check})"
    ));
    Err(HealthWaitError::NotReady {
        subject: subject.to_owned(),
        check: check.to_owned(),
        timeout_secs,
    })
}

/// One health wait's live state: the probe now in flight, its attempt, the last
/// answer and the elapsed wait. `wait_for_ready` starts from this and moves it
/// on every attempt.
fn health_wait_progress(
    subject: &str,
    check: &str,
) -> (effigy_ui::steps::ProgressSource, effigy_ui::steps::Step) {
    let progress = effigy_ui::steps::ProgressSource::new(
        ProgressFrame::default()
            .waiting_for(format!("`{check}` to report {subject} healthy"))
            .label(format!("Waiting for {subject}")),
    );
    let step = effigy_ui::steps::live_step(progress.clone());
    (progress, step)
}

/// Parse an HTTP health check URL.
///
/// Returns `(host, port, path)` or None if not an HTTP URL.
pub fn parse_http_health_check(check: &str) -> Option<(String, u16, String)> {
    let rest = check.strip_prefix("http://")?;
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, "/".to_owned()),
    };
    let (host, port) = split_host_port(authority, 80)?;
    Some((host, port, path))
}

/// Parse a TCP health check address.
///
/// Returns `(host, port)` or None if not a TCP check.
pub fn parse_tcp_health_check(check: &str) -> Option<(String, u16)> {
    let rest = check.strip_prefix("tcp://")?;
    split_host_port(rest, 0)
}

/// Split an authority string into host and port.
///
/// Uses `default_port` if no port is specified. Returns None if the
/// port is required but missing (when `default_port` is 0).
pub fn split_host_port(authority: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some((host, port)) = authority.rsplit_once(':') {
        let port = port.parse::<u16>().ok()?;
        return Some((host.to_owned(), port));
    }
    if default_port == 0 {
        return None;
    }
    Some((authority.to_owned(), default_port))
}

fn parse_probe_kind(check: &str) -> Option<ProbeKind> {
    if let Some((host, port, path)) = parse_http_health_check(check) {
        let host = resolve_probe_host(&host, port)?;
        return Some(ProbeKind::Http {
            host,
            port,
            path,
            status: HttpStatus::Success,
        });
    }
    if let Some((host, port)) = parse_tcp_health_check(check) {
        let host = resolve_probe_host(&host, port)?;
        return Some(ProbeKind::Tcp { host, port });
    }
    None
}

/// Barge health probes accept IP literals and `localhost` only so attempt
/// teardown stays exact; resolve any other hostname to an IP literal first.
fn resolve_probe_host(host: &str, port: u16) -> Option<String> {
    let bare = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    if bare.eq_ignore_ascii_case("localhost") || bare.parse::<IpAddr>().is_ok() {
        return Some(bare.to_owned());
    }
    (bare, port)
        .to_socket_addrs()
        .ok()?
        .next()
        .map(|addr| addr.ip().to_string())
}

#[cfg(test)]
#[path = "health/tests.rs"]
mod tests;
