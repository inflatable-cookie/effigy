//! Host identity primitives shared by admission and QA-group run records.
//!
//! Owner-liveness decisions must survive PID reuse: a process ID alone never
//! identifies an owner. The boot identity plus per-PID start identity let a
//! reader prove that the process holding a record is still the same process,
//! not a recycled PID.

use std::sync::OnceLock;

static BOOT_IDENTITY: OnceLock<Option<String>> = OnceLock::new();

/// Stable per-boot identity, or `None` on unsupported hosts.
pub fn boot_identity() -> Option<String> {
    BOOT_IDENTITY.get_or_init(read_boot_identity).clone()
}

/// Read the per-boot identity without consulting the process-wide cache.
///
/// Verification and cross-process proofs use this to show the value comes from
/// the kernel rather than from an earlier in-process read.
pub fn boot_identity_uncached() -> Option<String> {
    read_boot_identity()
}

fn read_boot_identity() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    }
    #[cfg(target_os = "macos")]
    {
        boot_identity_with(
            || sysctl_by_name(c"kern.bootsessionuuid"),
            launchd_start_identity,
        )
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Session identity from `primary`. Only a sandbox refusal (`EPERM`/`EACCES`)
/// falls back to `fallback`, the launchd start identity; any other failure, or
/// malformed output, is `None` (unknown), never a guessed identity.
#[cfg(any(target_os = "macos", test))]
fn boot_identity_with(
    primary: impl FnOnce() -> std::io::Result<Vec<u8>>,
    fallback: impl FnOnce() -> Option<String>,
) -> Option<String> {
    match primary() {
        Ok(stdout) => parse_session_uuid(&stdout),
        Err(error) if matches!(error.raw_os_error(), Some(libc::EPERM | libc::EACCES)) => {
            fallback()
        }
        Err(_) => None,
    }
}

/// Validate a `kern.bootsessionuuid` value as a canonical 8-4-4-4-12 UUID.
#[cfg(any(target_os = "macos", test))]
fn parse_session_uuid(stdout: &[u8]) -> Option<String> {
    let value = std::str::from_utf8(stdout).ok()?.trim();
    canonical_uuid(value).then(|| value.to_owned())
}

/// Read a numeric or string sysctl by name in-process, so a refusal keeps its
/// errno (a `sysctl` subprocess reports only its exit status).
#[cfg(target_os = "macos")]
fn sysctl_by_name(name: &std::ffi::CStr) -> std::io::Result<Vec<u8>> {
    let mut data = [0u8; 256];
    let mut size = data.len();
    // SAFETY: name is NUL-terminated; data is writable for size bytes and lives
    // through the call; null newp and zero newlen make this a pure read.
    if unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            data.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let bytes = data
        .get(..size)
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
    Ok(bytes.strip_suffix(&[0]).unwrap_or(bytes).to_vec())
}

/// PID 1's start time, `launchd-start:<seconds>.<microseconds:06>`: fixed for the
/// life of `launchd`, which starts once per boot. Readable inside a Seatbelt
/// profile that denies `kern.bootsessionuuid`. This mirrors the reader in
/// `effigy-kernel` (`ident.rs`), which must produce the same string.
#[cfg(target_os = "macos")]
fn launchd_start_identity() -> Option<String> {
    // The `extern_proc` prefix of `kinfo_proc`; `p_starttime` is the first
    // union member and `p_pid` follows the flags and status bytes.
    #[repr(C)]
    struct Prefix {
        start: libc::timeval,
        vmspace: usize,
        sigacts: usize,
        flags: libc::c_int,
        status: libc::c_char,
        pid: libc::pid_t,
    }
    let mut mib = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, 1];
    let mut storage = [0usize; 512];
    let mut size = std::mem::size_of_val(&storage);
    // SAFETY: mib names kern.proc.pid.1; storage is aligned and writable for size
    // bytes; null newp makes this a pure read.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            4,
            storage.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || size < std::mem::size_of::<Prefix>()
    {
        return None;
    }
    // SAFETY: the kernel wrote a kinfo_proc of at least Prefix's size into the
    // aligned storage.
    let prefix = unsafe { &*storage.as_ptr().cast::<Prefix>() };
    let (seconds, microseconds) = (prefix.start.tv_sec, prefix.start.tv_usec);
    (prefix.pid == 1 && seconds >= 0 && (0..1_000_000).contains(&microseconds))
        .then(|| format!("launchd-start:{seconds}.{microseconds:06}"))
}

/// Result of comparing a recorded boot identity with supported kernel
/// evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootIdentityComparison {
    /// The recorded identity is proven to describe the current boot session.
    Match,
    /// The recorded identity is proven to describe a different boot session.
    DifferentSession,
    /// The recorded evidence cannot be compared safely. Records with this
    /// result are preserved and refused, never classified as replaced.
    Unknown,
}

/// Compare `recorded` with the current boot session.
///
/// New records persist the stable kernel boot-session identity and match exactly
/// or name a different session. Records written before that change persisted
/// the macOS `kern.boottime` timeval. `kern.boottime` is wall-clock-adjusted
/// within one boot, so a changed or unreadable legacy value cannot distinguish
/// a reboot from a clock adjustment; it is [`BootIdentityComparison::Unknown`],
/// never a different session. The caller still requires the exact process
/// start identity. Unreadable current evidence is always `Unknown`.
pub fn compare_boot_identity(recorded: &str) -> BootIdentityComparison {
    let Some(current) = boot_identity() else {
        return BootIdentityComparison::Unknown;
    };
    compare_with_current(&current, recorded, current_boot_time_seconds)
}

/// Classify `recorded` against the current boot identity.
///
/// Two values of one scheme are the same boot when equal and another boot when
/// not. A session UUID and a `launchd-start:` identity are never compared: a
/// sandboxed reader and an unsandboxed writer therefore get `Unknown`, never
/// `DifferentSession`. `current_seconds` reads the live `kern.boottime` seconds,
/// consulted only for a legacy timeval record under the session UUID scheme.
fn compare_with_current(
    current: &str,
    recorded: &str,
    current_seconds: impl FnOnce() -> Option<u64>,
) -> BootIdentityComparison {
    if recorded == current {
        return BootIdentityComparison::Match;
    }
    if canonical_uuid(recorded) {
        return if canonical_uuid(current) {
            BootIdentityComparison::DifferentSession
        } else {
            BootIdentityComparison::Unknown
        };
    }
    if parse_launchd_start(recorded).is_some() {
        return if parse_launchd_start(current).is_some() {
            BootIdentityComparison::DifferentSession
        } else {
            BootIdentityComparison::Unknown
        };
    }
    // A legacy `kern.boottime` record is compared by its seconds, and only with
    // the session UUID scheme. A changed value is ambiguous (a same-boot clock
    // adjustment and a real reboot look alike), so it is preserved and refused.
    match parse_legacy_boot_time_seconds(recorded) {
        Some(recorded_seconds)
            if canonical_uuid(current) && current_seconds() == Some(recorded_seconds) =>
        {
            BootIdentityComparison::Match
        }
        _ => BootIdentityComparison::Unknown,
    }
}

/// Raw macOS `kern.boottime` timeval string.
///
/// Compatibility-only evidence: records written before the stable boot-session
/// identity change persisted this value, whose microsecond field drifts. New
/// records must use [`boot_identity`] instead.
#[cfg(target_os = "macos")]
pub fn legacy_boot_time_identity() -> Option<String> {
    run_sysctl("kern.boottime")
        .and_then(|(success, stdout)| success.then_some(stdout))
        .and_then(|stdout| String::from_utf8(stdout).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Raw macOS `kern.boottime` timeval string; `None` off macOS.
#[cfg(not(target_os = "macos"))]
pub fn legacy_boot_time_identity() -> Option<String> {
    None
}

#[cfg(target_os = "macos")]
fn run_sysctl(name: &str) -> Option<(bool, Vec<u8>)> {
    let output = std::process::Command::new("sysctl")
        .args(["-n", name])
        .output()
        .ok()?;
    Some((output.status.success(), output.stdout))
}

/// Whether `value` is a canonical 8-4-4-4-12 UUID.
fn canonical_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// Whether `value` is the canonical `launchd-start:<seconds>.<microseconds:06>`
/// identity, with microseconds below one million.
fn parse_launchd_start(value: &str) -> Option<(u64, u64)> {
    let rest = value.strip_prefix("launchd-start:")?;
    let (seconds, microseconds) = rest.split_once('.')?;
    let seconds = seconds.parse::<u64>().ok()?;
    let microseconds = microseconds.parse::<u64>().ok()?;
    (microseconds < 1_000_000 && format!("launchd-start:{seconds}.{microseconds:06}") == value)
        .then_some((seconds, microseconds))
}

#[cfg(target_os = "macos")]
fn current_boot_time_seconds() -> Option<u64> {
    let (true, stdout) = run_sysctl("kern.boottime")? else {
        return None;
    };
    let current = String::from_utf8(stdout).ok()?;
    parse_legacy_boot_time_seconds(&current)
}

/// Legacy `kern.boottime` evidence exists on macOS only.
#[cfg(not(target_os = "macos"))]
fn current_boot_time_seconds() -> Option<u64> {
    None
}

/// Seconds component of a legacy `kern.boottime` timeval.
///
/// The recorded value is `sysctl -n kern.boottime` output, for example
/// `{ sec = 1791182898, usec = 362055 } Mon Oct  5 07:48:18 2026`. Both `sec`
/// and `usec` must be exact decimal fields inside the braced timeval; unknown,
/// duplicate, missing, or non-decimal fields and a missing brace are rejected.
/// Trailing kernel-provided text after `}` is allowed.
fn parse_legacy_boot_time_seconds(value: &str) -> Option<u64> {
    let rest = value.trim().strip_prefix('{')?;
    let (timeval, trailing) = rest.split_once('}')?;
    if !(trailing.is_empty() || trailing.starts_with(char::is_whitespace)) {
        return None;
    }
    let mut seconds = None;
    let mut microseconds = None;
    for field in timeval.split(',') {
        let (name, number) = field.split_once('=')?;
        let number = number.trim();
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        match name.trim() {
            "sec" if seconds.is_none() => seconds = Some(number.parse::<u64>().ok()?),
            "usec" if microseconds.is_none() => {
                let parsed = number.parse::<u64>().ok()?;
                // A timeval microsecond field is in 0..1_000_000. An
                // out-of-range value is malformed evidence, never a match.
                if parsed > 999_999 {
                    return None;
                }
                microseconds = Some(parsed);
            }
            _ => return None,
        }
    }
    microseconds?;
    seconds
}

/// Start identity for one PID (process start time on supported hosts), or
/// `None` when it cannot be read.
pub fn process_start_identity(pid: u32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let raw = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let close = raw.rfind(')')?;
        raw[close + 1..]
            .split_whitespace()
            .nth(19)
            .map(str::to_owned)
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Whether `pid` is live *and* still the process that recorded
/// `start_identity`. Fails closed: an unreadable identity is not a match, and
/// on hosts without start identities only a None-recorded identity counts.
pub fn process_start_identity_matches(pid: u32, start_identity: &str) -> bool {
    match process_start_identity(pid) {
        Some(current) => current == start_identity,
        // Hosts without start identities fall back to plain liveness only
        // when the record also could not have recorded one.
        None => start_identity.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    use super::{boot_identity, boot_identity_uncached};
    use super::{
        compare_boot_identity, process_start_identity, process_start_identity_matches,
        BootIdentityComparison,
    };

    #[test]
    fn own_process_identity_matches_itself_and_not_a_placeholder() {
        let pid = std::process::id();
        if let Some(identity) = process_start_identity(pid) {
            assert!(process_start_identity_matches(pid, &identity));
            assert!(!process_start_identity_matches(pid, "not-the-start"));
        }
        assert!(!process_start_identity_matches(u32::MAX - 1, "whatever"));
    }

    #[test]
    fn session_uuid_parser_rejects_malformed_output() {
        use super::parse_session_uuid;
        let canonical = "5c42afa5-6f5c-420b-b203-86a715e66c68";
        assert_eq!(
            parse_session_uuid(format!("{canonical}\n").as_bytes()),
            Some(canonical.to_owned())
        );
        assert_eq!(
            parse_session_uuid(canonical.to_uppercase().as_bytes()),
            Some(canonical.to_uppercase())
        );
        assert_eq!(parse_session_uuid(b"\n"), None);
        assert_eq!(parse_session_uuid(b"not-a-uuid"), None);
        assert_eq!(parse_session_uuid(b"{ sec = 1, usec = 2 }"), None);
        assert_eq!(parse_session_uuid(&[0xff, 0xfe]), None);
        // 36 characters but wrong separators is malformed, not a session id.
        assert_eq!(
            parse_session_uuid(b"5c42afa56f5c420bb20386a715e66c68----"),
            None
        );
    }

    #[test]
    fn boot_identity_falls_back_only_on_sandbox_refusal() {
        use super::boot_identity_with;
        use std::io::{Error, ErrorKind};
        let uuid = b"5c42afa5-6f5c-420b-b203-86a715e66c68\n".to_vec();
        let launchd = || Some("launchd-start:1700000000.000002".to_owned());
        // A readable session identity is primary, and the fallback is not read.
        assert_eq!(
            boot_identity_with(|| Ok(uuid.clone()), || panic!("fallback read")),
            Some("5c42afa5-6f5c-420b-b203-86a715e66c68".to_owned())
        );
        // A sandbox refusal (EPERM or EACCES) takes the launchd identity.
        for errno in [libc::EPERM, libc::EACCES] {
            assert_eq!(
                boot_identity_with(|| Err(Error::from_raw_os_error(errno)), launchd),
                Some("launchd-start:1700000000.000002".to_owned())
            );
        }
        // Any other failure is unknown and never reads the fallback.
        assert_eq!(
            boot_identity_with(
                || Err(Error::from_raw_os_error(libc::ENOENT)),
                || panic!("fallback read")
            ),
            None
        );
        assert_eq!(
            boot_identity_with(
                || Err(Error::from(ErrorKind::Other)),
                || panic!("fallback read")
            ),
            None
        );
    }

    #[test]
    fn launchd_start_identity_parser_requires_the_canonical_form() {
        use super::parse_launchd_start;
        assert_eq!(
            parse_launchd_start("launchd-start:1700000000.000002"),
            Some((1_700_000_000, 2))
        );
        assert_eq!(
            parse_launchd_start("launchd-start:0.999999"),
            Some((0, 999_999))
        );
        for malformed in [
            "launchd-start:1700000000.2",
            "launchd-start:1700000000.1000000",
            "launchd-start:+1700000000.000002",
            "launchd-start:01700000000.000002",
            "launchd-start:1700000000.-00002",
            "launchd-start:1700000000",
            "launchd-start:",
            "LAUNCHD-START:1700000000.000002",
            "5c42afa5-6f5c-420b-b203-86a715e66c68",
        ] {
            assert_eq!(parse_launchd_start(malformed), None, "{malformed}");
        }
    }

    /// The mixed-scheme rule: a session UUID and a launchd start identity are
    /// never compared as the same boot or as different boots. A sandboxed reader
    /// and an unsandboxed writer get `Unknown`, which reclaims nothing.
    #[test]
    fn mixed_boot_schemes_are_unknown_never_different_session() {
        use super::compare_with_current;
        let uuid = "5c42afa5-6f5c-420b-b203-86a715e66c68";
        let other_uuid = "00000000-0000-0000-0000-000000000000";
        let launchd = "launchd-start:1700000000.000002";
        let other_launchd = "launchd-start:1700000999.000002";
        let no_seconds = || None;
        let same = BootIdentityComparison::Match;
        // Same scheme: equal is the same boot, unequal is another boot.
        assert_eq!(compare_with_current(uuid, uuid, no_seconds), same);
        assert_eq!(
            compare_with_current(uuid, other_uuid, no_seconds),
            BootIdentityComparison::DifferentSession
        );
        assert_eq!(compare_with_current(launchd, launchd, no_seconds), same);
        assert_eq!(
            compare_with_current(launchd, other_launchd, no_seconds),
            BootIdentityComparison::DifferentSession
        );
        // Mixed schemes, in both directions, are Unknown.
        assert_eq!(
            compare_with_current(launchd, uuid, no_seconds),
            BootIdentityComparison::Unknown
        );
        assert_eq!(
            compare_with_current(uuid, launchd, no_seconds),
            BootIdentityComparison::Unknown
        );
        // A malformed record is never a different session.
        assert_eq!(
            compare_with_current(uuid, "launchd-start:nonsense", no_seconds),
            BootIdentityComparison::Unknown
        );
        assert_eq!(
            compare_with_current(launchd, "not-a-boot", no_seconds),
            BootIdentityComparison::Unknown
        );
    }

    #[test]
    fn legacy_timeval_is_matched_only_against_session_uuid_seconds() {
        use super::compare_with_current;
        let uuid = "5c42afa5-6f5c-420b-b203-86a715e66c68";
        let launchd = "launchd-start:1700000000.000002";
        let legacy = "{ sec = 1791182898, usec = 362055 } Mon Oct  5 07:48:18 2026";
        assert_eq!(
            compare_with_current(uuid, legacy, || Some(1_791_182_898)),
            BootIdentityComparison::Match
        );
        // A changed seconds value is ambiguous, so it is Unknown and never a
        // different session.
        assert_eq!(
            compare_with_current(uuid, legacy, || Some(1_791_182_899)),
            BootIdentityComparison::Unknown
        );
        // Under the launchd scheme the kernel's boottime is not consulted.
        assert_eq!(
            compare_with_current(launchd, legacy, || Some(1_791_182_898)),
            BootIdentityComparison::Unknown
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn launchd_start_identity_is_a_valid_stable_pid_one_identity() {
        use super::{launchd_start_identity, parse_launchd_start};
        let first = launchd_start_identity().expect("launchd start identity");
        let second = launchd_start_identity().expect("launchd start identity");
        assert_eq!(first, second);
        assert!(
            parse_launchd_start(&first).is_some(),
            "canonical launchd-start form: {first}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn boot_session_identity_reader_is_stable_and_ignores_boot_time() {
        use super::boot_identity_with;
        // The injected kernel read yields the same session identity on both
        // reads even though the host separately reports a changing
        // `kern.boottime` microsecond field. The session identity must not be
        // re-derived from that drifting value.
        let read = || Ok(b"5c42afa5-6f5c-420b-b203-86a715e66c68\n".to_vec());
        let first = boot_identity_with(read, || None).expect("first same-session identity");
        let second = boot_identity_with(read, || None).expect("second same-session identity");
        assert_eq!(first, second);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn legacy_boot_time_identity_matches_across_microsecond_drift() {
        use super::legacy_boot_time_identity;
        let raw = legacy_boot_time_identity().expect("kernel kern.boottime");
        let (prefix, _) = raw.split_once("usec").expect("timeval usec field");
        let drifted = format!("{prefix}usec = 999999 }}");
        assert_ne!(raw, drifted);
        // Microsecond drift within one boot still matches through the seconds
        // component plus the caller's exact process start identity.
        assert_eq!(
            compare_boot_identity(&drifted),
            BootIdentityComparison::Match
        );
        // The stable session identity exact-matches.
        assert_eq!(
            compare_boot_identity(&boot_identity().expect("boot session identity")),
            BootIdentityComparison::Match
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn legacy_boot_time_change_is_unknown_not_a_different_session() {
        // `kern.boottime` is wall-clock-adjusted within one boot, so a changed
        // seconds component cannot be read as a reboot. It must stay unknown so
        // a live record is preserved rather than cleaned up as replaced.
        assert_eq!(
            compare_boot_identity("{ sec = 1, usec = 2 }"),
            BootIdentityComparison::Unknown
        );
        assert_eq!(
            compare_boot_identity("{ sec = 999999999999, usec = 0 } extra text"),
            BootIdentityComparison::Unknown
        );
        // The exact reported defect: a record with the current boot seconds but
        // an out-of-range microsecond field is malformed evidence and must be
        // Unknown, not a same-boot Match.
        let raw = super::legacy_boot_time_identity().expect("kernel kern.boottime");
        let (prefix, _) = raw.split_once("usec").expect("timeval usec field");
        assert_eq!(
            compare_boot_identity(&format!("{prefix}usec = 1000000 }}")),
            BootIdentityComparison::Unknown
        );
        assert_eq!(
            compare_boot_identity(&format!("{prefix}usec = 4294967296 }}")),
            BootIdentityComparison::Unknown
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn legacy_boot_time_parser_rejects_malformed_fields() {
        use super::parse_legacy_boot_time_seconds;
        assert_eq!(
            parse_legacy_boot_time_seconds("{ sec = 12, usec = 34 } Mon Oct  5 07:48:18 2026"),
            Some(12)
        );
        assert_eq!(
            parse_legacy_boot_time_seconds("{ sec = 12, usec = 34 }"),
            Some(12)
        );
        // The microsecond field is valid across its whole inclusive range.
        assert_eq!(
            parse_legacy_boot_time_seconds("{ sec = 12, usec = 0 }"),
            Some(12)
        );
        assert_eq!(
            parse_legacy_boot_time_seconds("{ sec = 12, usec = 999999 }"),
            Some(12)
        );
        for malformed in [
            "not-a-boot-identity",
            "sec = 12, usec = 34",
            "{ sec = 12, usec = 34",
            "{ sec = 12abc, usec = 34 }",
            "{ sec = 12, usec = 34, bogus = 1 }",
            "{ sec = 12 }",
            "{ sec = 12, sec = 13, usec = 34 }",
            "{ sec = , usec = 34 }",
            "{ sec = 12, usec = 34 }garbage",
            // Out-of-range microseconds are malformed and must never compare
            // as a match for old-record compatibility.
            "{ sec = 12, usec = 1000000 }",
            "{ sec = 12, usec = 4294967296 }",
            "{ sec = 12, usec = 18446744073709551615 }",
            "{ sec = 12, usec = 999999999999999999999999 }",
        ] {
            assert_eq!(
                parse_legacy_boot_time_seconds(malformed),
                None,
                "malformed legacy timeval must be rejected: {malformed}"
            );
        }
    }

    #[test]
    fn different_session_identity_is_known_different_and_malformed_is_unknown() {
        // A different canonical session id is provably another boot on every
        // supported host.
        assert_eq!(
            compare_boot_identity("00000000-0000-0000-0000-000000000000"),
            BootIdentityComparison::DifferentSession
        );
        // Recorded garbage that is neither the current id nor a legacy timeval
        // is unknown, never a claimed different session.
        assert_eq!(
            compare_boot_identity("not-a-boot-identity"),
            BootIdentityComparison::Unknown
        );
        assert_eq!(compare_boot_identity(""), BootIdentityComparison::Unknown);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn boot_identity_uncached_is_stable_across_separate_processes() {
        const HELPER_ENV: &str = "EFFIGY_TEST_BOOT_IDENTITY_HELPER";
        if std::env::var_os(HELPER_ENV).is_some() {
            println!(
                "BOOT_IDENTITY={}",
                boot_identity_uncached().unwrap_or_default()
            );
            return;
        }
        let executable = std::env::current_exe().expect("test executable");
        let read_uncached = || {
            let output = std::process::Command::new(&executable)
                .args([
                    "--exact",
                    "identity::tests::boot_identity_uncached_is_stable_across_separate_processes",
                    "--nocapture",
                ])
                .env(HELPER_ENV, "1")
                .output()
                .expect("spawn uncached identity helper");
            assert!(
                output.status.success(),
                "uncached identity helper failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout)
                .expect("uncached identity helper is UTF-8")
                .lines()
                .find_map(|line| line.strip_prefix("BOOT_IDENTITY="))
                .expect("uncached identity helper printed its value")
                .trim()
                .to_owned()
        };
        let first = read_uncached();
        let second = read_uncached();
        assert!(!first.is_empty(), "session identity must not be empty");
        assert_eq!(
            first, second,
            "separate processes must read one session identity"
        );
        assert_eq!(
            Some(first),
            boot_identity(),
            "uncached cross-process read must agree with the cached value"
        );
    }
}
