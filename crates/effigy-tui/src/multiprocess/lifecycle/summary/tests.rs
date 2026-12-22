use std::collections::{HashMap, VecDeque};

use super::{failure_log_tail, format_process_status};
use crate::core::{LogEntry, LogEntryKind};
use crate::multiprocess::{SessionEntry, SessionEntryState};
use effigy_ui::theme::Theme;

/// A text record from a supervisor that keeps no typed state is read
/// honestly: only `exit=0` is a pass, a signal a stop sends is a stop the
/// session ended, a crash signal is the process's own failure, an entry the
/// supervisor never tracked never started, and anything else is a failure.
#[test]
fn a_text_record_projects_every_supervised_entry_honestly() {
    let stopped = |detail: &str| SessionEntryState::Stopped {
        detail: detail.to_owned(),
    };
    let failed = |detail: &str| SessionEntryState::Failed {
        detail: detail.to_owned(),
        exit: None,
    };
    let failed_with_exit = |detail: &str, exit: i32| SessionEntryState::Failed {
        detail: detail.to_owned(),
        exit: Some(exit),
    };
    let cases = [
        ("exit=0", SessionEntryState::Passed),
        ("exit=7", failed_with_exit("exit=7", 7)),
        // Only a signal a stop sends says the session ended the entry.
        ("signal=15", stopped("signal=15")),
        ("signal=1", stopped("signal=1")),
        ("signal=2", stopped("signal=2")),
        ("signal=9", stopped("signal=9")),
        // A crash is the process's own failure, and never a pass either.
        ("signal=6", failed("signal=6")),
        ("signal=11", failed("signal=11")),
        ("signal=7", failed("signal=7")),
        ("not-tracked", SessionEntryState::NotStarted),
        ("not started", SessionEntryState::NotStarted),
        ("unknown exit", failed("unknown exit")),
    ];

    for (record, expected) in cases {
        assert_eq!(
            SessionEntryState::from_record(record),
            expected,
            "record {record}"
        );
    }
}

#[test]
fn format_process_status_names_the_recorded_state() {
    let theme = Theme::default();
    assert_eq!(
        format_process_status(&SessionEntryState::Passed, "12s", false, theme),
        "OK 12s".to_owned()
    );
    assert_eq!(
        format_process_status(
            &SessionEntryState::Stopped {
                detail: "signal=15".to_owned()
            },
            "3s",
            false,
            theme
        ),
        "signal=15 3s".to_owned()
    );
    assert_eq!(
        format_process_status(
            &SessionEntryState::Failed {
                detail: "exit=9".to_owned(),
                exit: Some(9),
            },
            "5s",
            false,
            theme
        ),
        "exit=9 5s".to_owned()
    );
    assert_eq!(
        format_process_status(&SessionEntryState::NotStarted, "0s", false, theme),
        "not started 0s".to_owned()
    );
}

#[test]
fn failure_log_tail_returns_recent_lines_for_failed_process_only() {
    let logs = VecDeque::from([
        LogEntry {
            styles: None,
            kind: LogEntryKind::Stdout,
            line: "line one".to_owned(),
        },
        LogEntry {
            styles: None,
            kind: LogEntryKind::Stderr,
            line: "bad thing".to_owned(),
        },
        LogEntry {
            styles: None,
            kind: LogEntryKind::Exit,
            line: "exit=1".to_owned(),
        },
    ]);

    assert_eq!(
        failure_log_tail(&logs),
        vec!["line one".to_owned(), "bad thing".to_owned()]
    );
}

#[test]
fn failure_log_tail_keeps_the_styled_tail_a_program_drew() {
    let logs = VecDeque::from([LogEntry {
        styles: Some(Vec::new()),
        kind: LogEntryKind::Stdout,
        line: "drawn output".to_owned(),
    }]);

    assert_eq!(failure_log_tail(&logs), vec!["drawn output".to_owned()]);
}

#[test]
fn a_failed_entry_names_its_logs_and_a_stopped_entry_does_not() {
    let entries = vec![
        SessionEntry {
            name: "failed".to_owned(),
            state: SessionEntryState::Failed {
                detail: "exit=1".to_owned(),
                exit: Some(1),
            },
        },
        SessionEntry {
            name: "stopped".to_owned(),
            state: SessionEntryState::Stopped {
                detail: "signal=15".to_owned(),
            },
        },
    ];
    let logs = HashMap::from([
        (
            "failed".to_owned(),
            VecDeque::from([
                LogEntry {
                    styles: None,
                    kind: LogEntryKind::Stdout,
                    line: "failure detail".to_owned(),
                },
                LogEntry {
                    styles: None,
                    kind: LogEntryKind::Exit,
                    line: "exit=1".to_owned(),
                },
            ]),
        ),
        (
            "stopped".to_owned(),
            VecDeque::from([LogEntry {
                styles: None,
                kind: LogEntryKind::Stdout,
                line: "stopped detail".to_owned(),
            }]),
        ),
    ]);

    let failures = super::failure_output(&entries, &logs);

    assert_eq!(
        failures,
        vec![("failed", vec!["failure detail".to_owned()])]
    );
}

#[test]
fn failure_log_tail_keeps_error_block_and_next_line_past_long_teardown() {
    let styled = |line: &str| LogEntry {
        styles: Some(Vec::new()),
        kind: LogEntryKind::Stdout,
        line: format!("{line}\n"),
    };
    let mut logs = VecDeque::from([
        styled("[environment] starting `hybrid`: bringing it up"),
        styled("[error] Host JavaScript dependencies have drifted"),
        styled("  JavaScript dependencies for `apps/cream` disagree with `bun.lock`."),
        styled("  Next: Run `bun install --frozen-lockfile` or `effigy bootstrap`"),
        styled("[managed] startup failed: environment `hybrid` did not come up: `up` exited 1 after 1s"),
    ]);
    // Simulate a long Colima VirtioFS teardown warning (>5 KiB) after failure.
    let warning = format!(
        "[warn] Colima profile `dev` still has open VirtioFS handles: {}",
        "path/to/residual/handle ".repeat(240)
    );
    logs.push_back(styled(&warning));
    logs.push_back(styled(
        "[managed] settled: workload Failed { code: 1 }, cleanup Complete",
    ));

    let tail = failure_log_tail(&logs);
    let joined = tail.join("\n");
    assert!(
        joined.contains("[error] Host JavaScript dependencies have drifted"),
        "missing error headline: {joined}"
    );
    assert!(
        joined.contains("Next: Run `bun install --frozen-lockfile` or `effigy bootstrap`"),
        "missing Next line: {joined}"
    );
    assert!(
        !joined.contains("VirtioFS"),
        "teardown warning should not be included in the error block: {joined}"
    );
}

#[test]
fn failure_log_tail_without_error_block_returns_bounded_tail_before_teardown() {
    let styled = |line: &str| LogEntry {
        styles: Some(Vec::new()),
        kind: LogEntryKind::Stdout,
        line: format!("{line}\n"),
    };
    let mut logs = VecDeque::new();
    for idx in 0..40 {
        logs.push_back(styled(&format!("up line {idx}")));
    }
    logs.push_back(styled(
        "[managed] startup failed: environment `hybrid` did not come up: `up` exited 1 after 1s",
    ));
    let warning = format!(
        "[warn] Colima profile `dev` still has open VirtioFS handles: {}",
        "residual ".repeat(600)
    );
    logs.push_back(styled(&warning));

    let tail = failure_log_tail(&logs);
    let joined = tail.join("\n");
    assert!(
        tail.len() <= super::FAILURE_TAIL_LINES,
        "tail exceeded line bound: {}",
        tail.len()
    );
    assert!(
        joined.len() <= 4096,
        "tail exceeded byte bound: {}",
        joined.len()
    );
    assert!(
        joined.contains("up line 39"),
        "missing final `up` line: {joined}"
    );
    assert!(
        !joined.contains("VirtioFS"),
        "teardown warning should not bury `up` tail: {joined}"
    );
}

#[test]
fn failure_log_tail_preserves_blank_lines_inside_human_error_block() {
    let styled = |line: &str| LogEntry {
        styles: Some(Vec::new()),
        kind: LogEntryKind::Stdout,
        line: format!("{line}\n"),
    };
    let logs = VecDeque::from([
        styled("[error] Invalid effigy.toml"),
        styled(""),
        styled("  detail line"),
        styled(""),
        styled("  Next: Run `effigy doctor`"),
        styled("[managed] startup failed: `up` exited 1"),
    ]);

    let tail = failure_log_tail(&logs);
    assert_eq!(
        tail,
        vec![
            "[error] Invalid effigy.toml",
            "",
            "  detail line",
            "",
            "  Next: Run `effigy doctor`",
        ]
    );
}

#[test]
fn host_failure_is_named_with_its_own_output_and_quit_has_no_failure_section() {
    let entries = vec![
        SessionEntry {
            name: "api".to_owned(),
            state: SessionEntryState::Failed {
                detail: "exit=2".to_owned(),
                exit: Some(2),
            },
        },
        SessionEntry {
            name: "web".to_owned(),
            state: SessionEntryState::NotStarted,
        },
    ];
    let logs = HashMap::from([(
        "api".to_owned(),
        VecDeque::from([LogEntry {
            styles: Some(Vec::new()),
            kind: LogEntryKind::Stdout,
            line: "address already in use\n".to_owned(),
        }]),
    )]);
    assert_eq!(
        super::failure_output(&entries, &logs),
        vec![("api", vec!["address already in use".to_owned()])]
    );

    let quit_entries = vec![
        SessionEntry {
            name: "api".to_owned(),
            state: SessionEntryState::Stopped {
                detail: "signal=15".to_owned(),
            },
        },
        SessionEntry {
            name: "web".to_owned(),
            state: SessionEntryState::Passed,
        },
    ];
    assert!(super::failure_output(&quit_entries, &logs).is_empty());
}

#[test]
fn failed_workload_with_error_prefix_keeps_later_unindented_lines() {
    let styled = |line: &str| LogEntry {
        styles: Some(Vec::new()),
        kind: LogEntryKind::Stdout,
        line: format!("{line}\n"),
    };
    let logs = VecDeque::from([
        styled("[error] connection refused"),
        styled("Error: ECONNREFUSED 127.0.0.1:5432"),
        styled("panic: failed to start server"),
    ]);

    let tail = failure_log_tail(&logs);
    assert_eq!(
        tail,
        vec![
            "[error] connection refused",
            "Error: ECONNREFUSED 127.0.0.1:5432",
            "panic: failed to start server",
        ]
    );
}
