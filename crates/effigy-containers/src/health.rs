//! Container health check probing, delegated to [`barge_containers::health`].
//!
//! Effigy parses declared `http://` and `tcp://` health check strings,
//! resolves non-`localhost`/non-IP hostnames per attempt, preserves declared
//! virtual-host HTTP `Host` headers and multi-address fallback candidates, and
//! delegates probing and readiness loops to `barge_containers::health`.

use barge_containers::health::readiness::{
    wait_until_ready_with, ReadinessBudget, ReadinessOutcome,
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
use std::time::Duration;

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
    probe_health_detail_with(check, system_lookup)
}

fn probe_health_detail_with(
    check: &str,
    lookup: impl FnMut(&str, u16) -> Result<Vec<IpAddr>, ProbeFailure>,
) -> HealthProbe {
    let Ok(probe) = resolve_probe_with(check, lookup) else {
        return HealthProbe::Unanswered;
    };
    match run_probe(&probe, &LocalTransport::new()) {
        Ok(ProbeOutcome::Ready) => HealthProbe::Ready,
        Ok(ProbeOutcome::StatusMismatch(status)) => HealthProbe::StatusMismatch(status),
        _ => HealthProbe::Unanswered,
    }
}

/// One host-side read of a declared check's address, as the words a readiness
/// refusal names: what answered (`answered HTTP 401`), or why nothing did
/// (`no connection could be made`). A readiness wait that gives up reads this
/// once, so the operator sees when a foreign listener, not the service, owns
/// the published port (effigy#1277).
pub fn probe_health_evidence(check: &str) -> String {
    let probe = match resolve_probe_with(check, system_lookup) {
        Ok(probe) => probe,
        Err(failure) => return failure.to_string(),
    };
    match run_probe(&probe, &LocalTransport::new()) {
        Ok(ProbeOutcome::Ready) => "answered ready".to_owned(),
        Ok(ProbeOutcome::StatusMismatch(status)) => format!("answered HTTP {status}"),
        Ok(ProbeOutcome::NotReady(failure)) => failure.to_string(),
        Ok(_) => "gave no usable answer".to_owned(),
        Err(error) => error.to_string(),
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
        /// What the last attempt found, when one ran: a refused connection, a
        /// timeout, or an answer with no complete status line.
        last_probe: Option<String>,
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

    /// What the last attempt found before the budget ran out, when one ran.
    pub fn last_probe(&self) -> Option<&str> {
        match self {
            Self::NotReady { last_probe, .. } => last_probe.as_deref(),
            Self::StatusMismatch { .. } => None,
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
                last_probe,
            } => {
                write!(
                    formatter,
                    "the health check of {subject} (`{check}`) did not become ready within {timeout_secs}s"
                )?;
                match last_probe {
                    Some(probe) => write!(formatter, "; last probe: {probe}"),
                    None => Ok(()),
                }
            }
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
    wait_for_ready_with_lookup(subject, check, timeout_secs, stop_requested, system_lookup)
}

fn wait_for_ready_with_lookup(
    subject: &str,
    check: Option<&str>,
    timeout_secs: u64,
    stop_requested: Option<&std::sync::atomic::AtomicBool>,
    mut lookup: impl FnMut(&str, u16) -> Result<Vec<IpAddr>, ProbeFailure>,
) -> Result<Option<&'static str>, HealthWaitError> {
    let Some(check) = check else {
        return Ok(None);
    };
    let (progress, step) = health_wait_progress(subject, check);
    let cancel = || stop_requested.is_some_and(|flag| flag.load(Ordering::Relaxed));
    let budget = ReadinessBudget {
        total: Duration::from_secs(timeout_secs),
        poll_interval: POLL_INTERVAL,
    };
    let mut on_progress = |info: &readiness::ReadinessProgress<'_>| {
        if info.last_failure.is_some() {
            progress.blocker(
                format!("`{check}` did not answer healthy"),
                "Health check has not answered",
            );
        }
        let attempt = info.attempt;
        progress.update(|previous| {
            ProgressFrame::new(format!(
                "probing `{check}` for {subject} (attempt {attempt})"
            ))
            .label(format!("Checking {subject}"))
            .observations_from(previous)
        });
    };
    let mut resolve = || resolve_probe_with(check, &mut lookup);
    let mut last_probe = None;
    match wait_until_ready_with(
        budget,
        &LocalTransport::new(),
        &cancel,
        &mut on_progress,
        &mut resolve,
    ) {
        Ok(ReadinessOutcome::Ready { .. }) => {
            step.succeed(&format!("{subject} reports healthy"));
            return Ok(Some("ready"));
        }
        Ok(ReadinessOutcome::Cancelled { .. }) => {
            step.finish_clear();
            return Ok(Some("interrupted"));
        }
        Ok(ReadinessOutcome::TimedOut { last_failure, .. }) => {
            last_probe = last_failure.map(|failure| failure.to_string());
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

    step.fail(&format!(
        "{subject} did not report healthy within {timeout_secs}s ({check})"
    ));
    Err(HealthWaitError::NotReady {
        subject: subject.to_owned(),
        check: check.to_owned(),
        timeout_secs,
        last_probe,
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

fn resolve_probe_with(
    check: &str,
    lookup: impl FnMut(&str, u16) -> Result<Vec<IpAddr>, ProbeFailure>,
) -> Result<BargeHealthProbe, ProbeFailure> {
    if let Some((host, port, path)) = parse_http_health_check(check) {
        let resolved = resolve_candidate_hosts(&host, port, lookup)?;
        let (first, rest) = resolved
            .candidates
            .split_first()
            .ok_or(ProbeFailure::Unresolved)?;
        let mut probe = BargeHealthProbe::new(
            ProbeKind::Http {
                host: first.clone(),
                port,
                path,
                status: HttpStatus::Success,
                host_header: None,
            },
            PROBE_ATTEMPT_TIMEOUT,
        );
        for candidate in rest {
            probe = probe.with_fallback_host(candidate.clone());
        }
        if let Some(authority) = resolved.http_host_header {
            probe = probe
                .with_host_header(authority)
                .map_err(|_| ProbeFailure::Unresolved)?;
        }
        return Ok(probe);
    }
    if let Some((host, port)) = parse_tcp_health_check(check) {
        let resolved = resolve_candidate_hosts(&host, port, lookup)?;
        let (first, rest) = resolved
            .candidates
            .split_first()
            .ok_or(ProbeFailure::Unresolved)?;
        let mut probe = BargeHealthProbe::new(
            ProbeKind::Tcp {
                host: first.clone(),
                port,
            },
            PROBE_ATTEMPT_TIMEOUT,
        );
        for candidate in rest {
            probe = probe.with_fallback_host(candidate.clone());
        }
        return Ok(probe);
    }
    Err(ProbeFailure::Unresolved)
}

struct ResolvedHosts {
    candidates: Vec<String>,
    http_host_header: Option<String>,
}

/// Barge health probes accept IP literals and `localhost` so attempt
/// teardown stays exact. Resolve any other hostname to all unique candidate
/// IP literals and retain the original hostname for the HTTP `Host` header.
fn resolve_candidate_hosts(
    host: &str,
    port: u16,
    mut lookup: impl FnMut(&str, u16) -> Result<Vec<IpAddr>, ProbeFailure>,
) -> Result<ResolvedHosts, ProbeFailure> {
    let bare = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    if bare.eq_ignore_ascii_case("localhost") || bare.parse::<IpAddr>().is_ok() {
        return Ok(ResolvedHosts {
            candidates: vec![bare.to_owned()],
            http_host_header: None,
        });
    }
    let addrs = lookup(bare, port)?;
    let mut candidates = Vec::new();
    for addr in addrs {
        let rendered = addr.to_string();
        if !candidates.contains(&rendered) {
            candidates.push(rendered);
        }
    }
    if candidates.is_empty() {
        return Err(ProbeFailure::Unresolved);
    }
    Ok(ResolvedHosts {
        candidates,
        http_host_header: Some(bare.to_owned()),
    })
}

fn system_lookup(host: &str, port: u16) -> Result<Vec<IpAddr>, ProbeFailure> {
    (host, port)
        .to_socket_addrs()
        .map(|iter| iter.map(|addr| addr.ip()).collect())
        .map_err(|_| ProbeFailure::Unresolved)
}

#[cfg(test)]
#[path = "health/tests.rs"]
mod tests;
