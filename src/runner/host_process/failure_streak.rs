//! Repeating host-process failures, summarised once (effigy#1437).
//!
//! A supervisor keeps retrying a failed generation on its restart backoff for
//! as long as the policy allows. When the same failure repeats (macOS refusing
//! access to a drive, say) the log keeps its first full block and then a
//! one-line count, and `container status` shows the cause, the count, when it
//! began, when the next retry is due and the command that retries at once.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

/// The longest cause a summary or status row repeats.
const CAUSE_MAX_CHARS: usize = 240;
/// After the second occurrence the log counts again every this many attempts.
const SUMMARY_EVERY: u32 = 10;

/// A run of consecutive identical failures, as the lifecycle record carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::runner) struct FailureStreak {
    /// The first occurrence's cause, on one line.
    pub(in crate::runner) cause: String,
    pub(in crate::runner) attempts: u32,
    pub(in crate::runner) since_unix: u64,
    pub(in crate::runner) next_retry_unix: u64,
}

/// A streak as `container status` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(in crate::runner) struct StatusFailure {
    pub(in crate::runner) cause: String,
    pub(in crate::runner) attempts: u32,
    pub(in crate::runner) since: String,
    pub(in crate::runner) next_retry: String,
    /// The command that retries now instead of waiting.
    pub(in crate::runner) retry: String,
}

impl StatusFailure {
    /// The one-line text a status row appends.
    pub(in crate::runner) fn text(&self) -> String {
        format!(
            "failing the same way {} times since {}: {}; next retry {}; retry now: {}",
            self.attempts, self.since, self.cause, self.next_retry, self.retry
        )
    }
}

impl FailureStreak {
    pub(in crate::runner) fn status(&self, process: &str, environment: &str) -> StatusFailure {
        StatusFailure {
            cause: self.cause.clone(),
            attempts: self.attempts,
            since: timestamp(self.since_unix),
            next_retry: timestamp(self.next_retry_unix),
            retry: retry_command(process, environment),
        }
    }

    fn summary_line(&self, process: &str, environment: &str) -> String {
        let mut line = format!(
            "[effigy host-process] `{process}` failed the same way {} times since {}: {}; next retry {}; retry now: {}",
            self.attempts,
            timestamp(self.since_unix),
            self.cause,
            timestamp(self.next_retry_unix),
            retry_command(process, environment),
        );
        if self.attempts == 2 {
            line.push_str(
                "; the same failure is now counted here every 10 attempts instead of repeated",
            );
        }
        line
    }
}

fn retry_command(process: &str, environment: &str) -> String {
    format!("effigy container {environment} restart {process}")
}

fn timestamp(unix: u64) -> String {
    i64::try_from(unix)
        .ok()
        .and_then(|unix| OffsetDateTime::from_unix_timestamp(unix).ok())
        .and_then(|time| time.format(&Rfc3339).ok())
        .unwrap_or_else(|| format!("unix {unix}"))
}

fn unix(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// One line, bounded. A cause is never a block.
fn one_line(cause: &str) -> String {
    let joined = cause.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= CAUSE_MAX_CHARS {
        return joined;
    }
    let mut cut: String = joined.chars().take(CAUSE_MAX_CHARS).collect();
    cut.push('…');
    cut
}

/// What makes two failures the same: the cause with its incidental numbers
/// (pids, generations, ports, timings) blanked, so only the words are compared.
/// A number that names the failure, an exit code or an HTTP status, is kept: a
/// listener that answered 503 and then 404 has changed its cause.
fn fingerprint(cause: &str) -> String {
    const KEPT: [&str; 3] = ["code ", "HTTP ", "status "];
    let mut print = String::with_capacity(cause.len());
    let mut digits = String::new();
    let flush = |print: &mut String, digits: &mut String| {
        if digits.is_empty() {
            return;
        }
        if KEPT.iter().any(|name| print.ends_with(name)) {
            print.push_str(digits);
        } else {
            print.push('#');
        }
        digits.clear();
    };
    for character in cause.chars() {
        if character.is_ascii_digit() {
            digits.push(character);
        } else {
            flush(&mut print, &mut digits);
            print.push(character);
        }
    }
    flush(&mut print, &mut digits);
    print
}

/// What one recorded failure asks the supervisor to log.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Recorded {
    pub(super) streak: FailureStreak,
    /// The first occurrence: its full block is logged.
    pub(super) full_block: bool,
    /// A repeat the log counts: the second, then every tenth.
    pub(super) summarise: bool,
}

/// The consecutive identical failures of one supervised process.
#[derive(Debug, Default)]
pub(super) struct FailureTracker {
    fingerprint: String,
    streak: Option<FailureStreak>,
}

impl FailureTracker {
    /// Records one failed generation that will be retried after `retry_in`.
    /// A different cause starts a new streak.
    pub(super) fn record(
        &mut self,
        note: &FailureNote,
        now: SystemTime,
        retry_in: Duration,
    ) -> Recorded {
        let cause = one_line(&note.cause);
        let print = note.key.clone();
        let now_unix = unix(now);
        let next_retry_unix = now_unix.saturating_add(retry_in.as_secs_f64().ceil() as u64);
        let streak = match &mut self.streak {
            Some(streak) if self.fingerprint == print => {
                streak.attempts = streak.attempts.saturating_add(1);
                streak.next_retry_unix = next_retry_unix;
                streak.clone()
            }
            _ => {
                let streak = FailureStreak {
                    cause,
                    attempts: 1,
                    since_unix: now_unix,
                    next_retry_unix,
                };
                self.fingerprint = print;
                self.streak = Some(streak.clone());
                streak
            }
        };
        Recorded {
            full_block: streak.attempts == 1,
            summarise: streak.attempts == 2
                || (streak.attempts > 2 && streak.attempts.is_multiple_of(SUMMARY_EVERY)),
            streak,
        }
    }

    /// A clean start, or a generation that served for a while, ends the streak.
    pub(super) fn reset(&mut self) {
        self.fingerprint.clear();
        self.streak = None;
    }
}

/// What a failed generation hands the tracker. `key` is what makes two
/// failures the same; `line` is the full block logged for the first
/// occurrence, and a plain exit has none, as its own lines are in the log.
pub(super) struct FailureNote {
    key: String,
    cause: String,
    pub(super) line: Option<String>,
}

impl FailureNote {
    /// A generation that failed before it could serve.
    pub(super) fn launch(cause: &str, line: String) -> Self {
        Self {
            key: fingerprint(&one_line(cause)),
            cause: cause.to_owned(),
            line: Some(line),
        }
    }

    /// A generation that ended with a non-zero `code`: each code is its own cause.
    pub(super) fn exit(code: i32) -> Self {
        Self {
            key: format!("exit:{code}"),
            cause: format!("exited with code {code}"),
            line: None,
        }
    }
}

/// Logs what one retried failure asks for: its first full block, or a repeat's
/// summary.
pub(super) fn log_recorded(
    spec: &super::HostProcessRuntimeSpec,
    note: &FailureNote,
    recorded: &Recorded,
) {
    if recorded.full_block {
        if let Some(line) = &note.line {
            super::append_log_line(spec.output.as_ref(), line);
        }
    }
    if recorded.summarise {
        super::append_log_line(
            spec.output.as_ref(),
            &recorded
                .streak
                .summary_line(&spec.process_name, &spec.environment),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn launch(cause: &str) -> FailureNote {
        FailureNote::launch(cause, String::new())
    }

    const TCC: &str = "managed listener could not start: Operation not permitted (os error 1) for /Volumes/Stash/api";

    #[test]
    fn identical_failures_count_up_from_the_first() {
        let mut tracker = FailureTracker::default();
        let first = tracker.record(&launch(TCC), at(1_000), Duration::from_secs(30));
        assert!(first.full_block && !first.summarise);
        assert_eq!(first.streak.attempts, 1);

        let second = tracker.record(&launch(TCC), at(1_030), Duration::from_secs(30));
        assert!(!second.full_block && second.summarise);
        assert_eq!(second.streak.attempts, 2);
        assert_eq!(
            second.streak.since_unix, 1_000,
            "the streak keeps its start"
        );
        assert_eq!(second.streak.next_retry_unix, 1_060);

        // Attempts 3 to 9 are counted but not logged; the tenth is.
        let logged: Vec<u32> = (3..=20)
            .filter_map(|attempt| {
                let recorded = tracker.record(
                    &launch(TCC),
                    at(1_000 + 30 * attempt),
                    Duration::from_secs(30),
                );
                assert_eq!(recorded.streak.attempts, attempt as u32);
                assert!(!recorded.full_block);
                recorded.summarise.then_some(recorded.streak.attempts)
            })
            .collect();
        assert_eq!(logged, [10, 20]);
    }

    #[test]
    fn numbers_in_a_cause_do_not_make_it_a_different_failure() {
        let mut tracker = FailureTracker::default();
        tracker.record(
            &launch("exited with code 1 after 12ms (pid 4410)"),
            at(0),
            Duration::ZERO,
        );
        let again = tracker.record(
            &launch("exited with code 1 after 9ms (pid 77)"),
            at(5),
            Duration::ZERO,
        );
        assert_eq!(again.streak.attempts, 2);
    }

    #[test]
    fn a_different_exit_code_or_http_status_is_a_different_failure() {
        let mut tracker = FailureTracker::default();
        let exit = |code| FailureNote::exit(code);
        tracker.record(&exit(1), at(0), Duration::ZERO);
        assert_eq!(
            tracker
                .record(&exit(1), at(1), Duration::ZERO)
                .streak
                .attempts,
            2
        );
        let killed = tracker.record(&exit(137), at(2), Duration::ZERO);
        assert_eq!(killed.streak.attempts, 1, "137 is not the failure 1 was");
        assert_eq!(killed.streak.cause, "exited with code 137");

        let refused = |status| {
            launch(&format!(
                "managed listener at 127.0.0.1:4000 answered /health with HTTP {status} where 200 is required"
            ))
        };
        tracker.reset();
        tracker.record(&refused(503), at(10), Duration::ZERO);
        assert_eq!(
            tracker
                .record(&refused(503), at(11), Duration::ZERO)
                .streak
                .attempts,
            2
        );
        assert_eq!(
            tracker
                .record(&refused(404), at(12), Duration::ZERO)
                .streak
                .attempts,
            1
        );
    }

    #[test]
    fn a_changed_cause_starts_a_new_streak() {
        let mut tracker = FailureTracker::default();
        tracker.record(&launch(TCC), at(100), Duration::from_secs(30));
        tracker.record(&launch(TCC), at(130), Duration::from_secs(30));
        let changed = tracker.record(
            &launch("managed listener could not start: No such file or directory (os error 2)"),
            at(160),
            Duration::from_secs(30),
        );
        assert!(changed.full_block && !changed.summarise);
        assert_eq!(changed.streak.attempts, 1);
        assert_eq!(changed.streak.since_unix, 160);
    }

    #[test]
    fn a_clean_start_resets_the_streak() {
        let mut tracker = FailureTracker::default();
        tracker.record(&launch(TCC), at(100), Duration::from_secs(30));
        tracker.record(&launch(TCC), at(130), Duration::from_secs(30));
        tracker.reset();
        let after = tracker.record(&launch(TCC), at(500), Duration::from_secs(30));
        assert!(after.full_block, "the failure is new again: {after:?}");
        assert_eq!(after.streak.since_unix, 500);
    }

    #[test]
    fn a_cause_is_one_bounded_line() {
        let long = format!("first\n  second {}", "x".repeat(400));
        let line = one_line(&long);
        assert!(!line.contains('\n') && line.starts_with("first second x"));
        assert_eq!(line.chars().count(), CAUSE_MAX_CHARS + 1);
    }

    #[test]
    fn the_log_summary_and_status_row_name_cause_count_start_retry_and_command() {
        let streak = FailureStreak {
            cause: "Operation not permitted".to_owned(),
            attempts: 2,
            since_unix: 1_766_412_191,
            next_retry_unix: 1_766_412_251,
        };
        let line = streak.summary_line("api", "dev");
        assert_eq!(
            line,
            "[effigy host-process] `api` failed the same way 2 times since 2025-12-22T14:03:11Z: \
             Operation not permitted; next retry 2025-12-22T14:04:11Z; retry now: \
             effigy container dev restart api; the same failure is now counted here every 10 \
             attempts instead of repeated"
        );
        let later = FailureStreak {
            attempts: 10,
            ..streak.clone()
        };
        assert!(!later
            .summary_line("api", "dev")
            .contains("every 10 attempts"));

        let status = streak.status("api", "dev");
        assert_eq!(
            status.text(),
            "failing the same way 2 times since 2025-12-22T14:03:11Z: Operation not permitted; \
             next retry 2025-12-22T14:04:11Z; retry now: effigy container dev restart api"
        );
        let json = serde_json::to_value(&status).expect("status json");
        assert_eq!(json["attempts"], 2);
        assert_eq!(json["retry"], "effigy container dev restart api");
    }
}
