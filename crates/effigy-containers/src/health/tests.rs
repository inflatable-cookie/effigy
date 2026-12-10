use super::*;
use effigy_ui::steps::ProgressFrame;

/// Health-check URLs: an HTTP check keeps its path (and defaults to `/` on
/// port 80), a TCP check needs an explicit port, and the wrong scheme for each
/// is refused.
#[test]
fn health_check_url_cases() {
    let http = [
        (
            "http://localhost:8080/health",
            Some(("localhost", 8080, "/health")),
        ),
        ("http://localhost:8080", Some(("localhost", 8080, "/"))),
        ("http://localhost", Some(("localhost", 80, "/"))),
        ("tcp://localhost:3306", None),
    ];
    for (url, expected) in http {
        assert_eq!(
            parse_http_health_check(url),
            expected.map(|(host, port, path)| (host.to_owned(), port, path.to_owned())),
            "{url}"
        );
    }

    let tcp = [
        ("tcp://127.0.0.1:5432", Some(("127.0.0.1", 5432))),
        ("tcp://localhost", None),
        ("http://localhost:80", None),
    ];
    for (url, expected) in tcp {
        assert_eq!(
            parse_tcp_health_check(url),
            expected.map(|(host, port)| (host.to_owned(), port)),
            "{url}"
        );
    }
}

/// `host:port` with a fallback default: an explicit port wins, the default
/// applies when one is given, and a zero default requires an explicit port.
#[test]
fn split_host_port_cases() {
    let cases = [
        ("localhost:3000", 80, Some(("localhost", 3000))),
        ("localhost", 80, Some(("localhost", 80))),
        ("localhost", 0, None),
    ];
    for (raw, default, expected) in cases {
        assert_eq!(
            split_host_port(raw, default),
            expected.map(|(host, port)| (host.to_owned(), port)),
            "{raw} with default {default}"
        );
    }
}

/// The same health wait, read on a fake clock: the attempt, the probe and the
/// elapsed wait move, and the last answer the check gave sticks.
#[test]
fn a_health_wait_frame_names_the_probe_attempt_elapsed_and_last_answer() {
    let (progress, step) = health_wait_progress("web", "http://127.0.0.1:8080/healthz");
    progress.update(|_| {
        ProgressFrame::new("probing `http://127.0.0.1:8080/healthz` for web (attempt 3)")
    });
    assert_eq!(
        progress.detailed_frame_at(std::time::Duration::from_secs(4)),
        "probing `http://127.0.0.1:8080/healthz` for web (attempt 3); waiting for `http://127.0.0.1:8080/healthz` to report web healthy; 4s elapsed"
    );
    progress.event("`http://127.0.0.1:8080/healthz` did not answer healthy");
    // The observation keeps the probe and attempt named.
    assert_eq!(
        progress.detailed_frame_at(std::time::Duration::from_secs(9)),
        "probing `http://127.0.0.1:8080/healthz` for web (attempt 3); waiting for `http://127.0.0.1:8080/healthz` to report web healthy; last: `http://127.0.0.1:8080/healthz` did not answer healthy; 9s elapsed"
    );
    step.finish_clear();
}

#[test]
fn failed_health_waits_report_their_terminal_outcome() {
    // Timeout 0 keeps the wait from probing: the contract under test is the
    // error a caller reports, and that a non-terminal run draws no step text.
    let error = wait_for_ready("container `web`", Some("tcp://127.0.0.1:9"), 0, None)
        .expect_err("an unreachable health check must fail the wait");
    assert_eq!(error.outcome(), "not_ready");
    assert_eq!(
        error.to_string(),
        "the health check of container `web` (`tcp://127.0.0.1:9`) did not become ready within 0s"
    );
    assert_eq!(error.subject(), "container `web`");
    assert_eq!(effigy_ui::steps::mode(), effigy_ui::StepMode::Silent);

    // A 500 is a definite refusal, not a slow start: the wait ends at once
    // with the status it observed instead of spending its 300s budget.
    let port = answer_once("HTTP/1.1 500 Internal Server Error");
    let check = format!("http://127.0.0.1:{port}/health");
    let started = std::time::Instant::now();
    let error = wait_for_ready("container `web`", Some(&check), 300, None)
        .expect_err("a 500 is a definite refusal, not a slow start");
    assert_eq!(error.observed_status(), Some(500));
    assert_eq!(error.outcome(), "status_mismatch");
    assert_eq!(
        error.to_string(),
        format!(
            "the health check of container `web` (`{check}`) answered HTTP 500 where a 2xx or 3xx status is required (status_mismatch); a definite answer is terminal, so the declared 300s budget is not spent"
        )
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "a definite status is terminal, not a 300s wait: {:?}",
        started.elapsed()
    );
}

/// One in-process HTTP answer on a loopback port, so the probe's own reading of
/// a status line is exercised without a container runtime.
fn answer_once(status_line: &str) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let answer = status_line.to_owned();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut request = [0u8; 256];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(
                format!("{answer}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes(),
            );
        }
    });
    port
}

#[test]
fn probe_readings_distinguish_answers_prefixes_and_silence() {
    // A status line split across reads is read to its terminator: a
    // fragmented complete line is still a definite answer.
    let port = scripted_http_server(vec![vec![
        b"HTTP/1.1 500 Internal",
        b" Server Error\r\nContent-Length: 0\r\n\r\n",
    ]]);
    let check = format!("http://127.0.0.1:{port}/health");
    assert_eq!(
        probe_health_detail(&check),
        HealthProbe::StatusMismatch(500),
        "a status line split across reads is read to its terminator"
    );

    // The first connection answers `HTTP/1.1 500` and closes: incomplete, so
    // the wait keeps its budget. The second connection answers ready.
    let port = scripted_http_server(vec![
        vec![b"HTTP/1.1 500"],
        vec![b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"],
    ]);
    let check = format!("http://127.0.0.1:{port}/health");
    let started = std::time::Instant::now();
    let outcome = wait_for_ready("container `web`", Some(&check), 10, None)
        .expect("an incomplete prefix is not a terminal refusal");
    assert_eq!(outcome, Some("ready"));
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the wait continued instead of spending its whole budget: {:?}",
        started.elapsed()
    );

    // No answer at all is unanswered, not a mismatch.
    assert_eq!(
        probe_health_detail("tcp://127.0.0.1:9"),
        HealthProbe::Unanswered
    );
    assert!(!probe_health("tcp://127.0.0.1:9"));
}

/// A loopback server that answers `responses.len()` connections. Each response
/// is written in parts with a short pause between them, so a fragmented status
/// line and a peer that closes after a prefix are both exercised.
fn scripted_http_server(responses: Vec<Vec<&'static [u8]>>) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    std::thread::spawn(move || {
        for parts in responses {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = [0u8; 256];
            let _ = stream.read(&mut request);
            for part in parts {
                if stream.write_all(part).is_err() {
                    break;
                }
                let _ = stream.flush();
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            // Dropping the stream ends this connection; a response whose parts
            // ended without a terminator is a truncated one.
        }
    });
    port
}

#[test]
fn a_truncated_ready_prefix_is_not_readiness() {
    // The first connection answers `HTTP/1.1 200` and closes: incomplete, so it
    // proves nothing. The second connection answers a definite 500.
    let port = scripted_http_server(vec![
        vec![b"HTTP/1.1 200"],
        vec![b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n"],
    ]);
    let check = format!("http://127.0.0.1:{port}/health");
    let error = wait_for_ready("container `web`", Some(&check), 10, None)
        .expect_err("an incomplete 200 prefix never reports readiness");
    assert_eq!(error.observed_status(), Some(500));
    assert_eq!(error.outcome(), "status_mismatch");
}

#[test]
fn hostname_http_health_check_preserves_virtual_host_header() {
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let handle = std::thread::spawn(move || {
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut request = [0u8; 1024];
            let read = stream.read(&mut request).unwrap_or(0);
            let text = String::from_utf8_lossy(&request[..read]);
            let has_expected_host = text
                .lines()
                .any(|line| line.eq_ignore_ascii_case("host: app.example.test"));
            let response = if has_expected_host {
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let resolve_loopback = |host: &str, _: u16| {
        assert_eq!(host, "app.example.test");
        Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
    };
    let resolve_wrong_host = |host: &str, _: u16| {
        assert_eq!(host, "other.example.test");
        Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
    };

    let expected_check = format!("http://app.example.test:{port}/health");
    assert_eq!(
        probe_health_detail_with(&expected_check, resolve_loopback),
        HealthProbe::Ready,
        "virtual-hosted endpoint must see original hostname in Host header"
    );
    assert_eq!(
        wait_for_ready_with_lookup(
            "container `web`",
            Some(&expected_check),
            5,
            None,
            resolve_loopback
        )
        .expect("virtual-hosted readiness must succeed"),
        Some("ready")
    );

    let wrong_check = format!("http://other.example.test:{port}/health");
    let error = wait_for_ready_with_lookup(
        "container `web`",
        Some(&wrong_check),
        5,
        None,
        resolve_wrong_host,
    )
    .expect_err("virtual host returning 404 must still fail immediately");
    assert_eq!(error.observed_status(), Some(404));
    assert_eq!(error.outcome(), "status_mismatch");
    let _ = handle.join();
}

#[test]
fn multi_address_health_check_tries_every_resolved_candidate() {
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ipv4 loopback");
    let port = listener.local_addr().expect("local addr").port();
    let handle = std::thread::spawn(move || {
        // One connection for TCP probe, one for HTTP probe.
        if let Ok((stream, _)) = listener.accept() {
            drop(stream);
        }
        if let Ok((mut stream, _)) = listener.accept() {
            let mut request = [0u8; 1024];
            let read = stream.read(&mut request).unwrap_or(0);
            let text = String::from_utf8_lossy(&request[..read]);
            let ok = text
                .lines()
                .any(|line| line.eq_ignore_ascii_case("host: multi.example.test"));
            let response = if ok {
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let resolve_multi = |_: &str, _: u16| {
        Ok(vec![
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::LOCALHOST),
        ])
    };
    assert_eq!(
        probe_health_detail_with(&format!("tcp://multi.example.test:{port}"), resolve_multi),
        HealthProbe::Ready,
        "TCP probe must fall back past unreachable first address on one attempt"
    );
    assert_eq!(
        probe_health_detail_with(
            &format!("http://multi.example.test:{port}/ready"),
            resolve_multi,
        ),
        HealthProbe::Ready,
        "HTTP probe must fall back to reachable second address while keeping original Host header"
    );
    let _ = handle.join();
}

#[test]
fn readiness_re_resolves_hostname_on_each_attempt() {
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ipv4 loopback");
    let port = listener.local_addr().expect("local addr").port();
    let handle = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut request = [0u8; 1024];
            let read = stream.read(&mut request).unwrap_or(0);
            let text = String::from_utf8_lossy(&request[..read]);
            let ok = text
                .lines()
                .any(|line| line.eq_ignore_ascii_case("host: shifting.example.test"));
            let response = if ok {
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let calls = AtomicUsize::new(0);
    let outcome = wait_for_ready_with_lookup(
        "container `web`",
        Some(&format!("http://shifting.example.test:{port}/health")),
        10,
        None,
        |_, _| match calls.fetch_add(1, Ordering::Relaxed) {
            0 => Err(ProbeFailure::Unresolved),
            1 => Ok(vec![IpAddr::V6(Ipv6Addr::LOCALHOST)]),
            _ => Ok(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]),
        },
    )
    .expect("readiness wait must re-resolve across attempts");
    assert_eq!(outcome, Some("ready"));
    assert!(calls.load(Ordering::Relaxed) >= 3);
    let _ = handle.join();
}

/// A check that never answers keeps what its last attempt found, so the
/// timeout says nothing listened rather than only that time ran out (effigy#1277).
#[test]
fn readiness_timeout_names_its_last_probe() {
    let error = wait_for_ready("container `web`", Some("tcp://127.0.0.1:9"), 1, None)
        .expect_err("an unreachable health check must fail the wait");
    assert_eq!(error.outcome(), "not_ready");
    assert_eq!(error.last_probe(), Some("no connection could be made"));
    assert!(
        error
            .to_string()
            .ends_with("; last probe: no connection could be made"),
        "{error}"
    );
}

/// A foreign listener that answers 401 (Tailscale on a published loopback port,
/// effigy#1277) is a definite answer: the wait ends at once with that status.
#[test]
fn readiness_foreign_listener_401_ends_the_wait_with_its_status() {
    let port = answer_once("HTTP/1.1 401 Unauthorized");
    let check = format!("http://127.0.0.1:{port}/minio/health/live");
    let started = std::time::Instant::now();
    let error = wait_for_ready("container `silo`", Some(&check), 300, None)
        .expect_err("a definite 401 is a terminal refusal");
    assert_eq!(error.outcome(), "status_mismatch");
    assert_eq!(error.observed_status(), Some(401));
    assert_eq!(error.last_probe(), None);
    assert!(error.to_string().contains("answered HTTP 401"), "{error}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "a definite answer does not spend the 300s budget"
    );
}
