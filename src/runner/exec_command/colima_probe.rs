//! One Colima profile reachability probe, shared by container startup and
//! doctor so both name the same states.

use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::time::Instant;

use effigy_containers::colima::{classify_colima_profile_state, ColimaProfileState};

use super::run_command_capture_until;

/// Classify `profile` from `colima list`, `colima status` and, for a profile
/// reported running, a one-word `colima ssh`. `next_deadline` bounds each
/// command. Fails only when `colima` cannot be run at all.
pub(in crate::runner) fn probe_colima_profile(
    cwd: &Path,
    profile: &str,
    next_deadline: impl Fn() -> Option<Instant>,
) -> Result<ColimaProfileState, String> {
    let colima = |args: &[&str]| {
        let args = args.iter().map(OsString::from).collect::<Vec<_>>();
        run_command_capture_until(cwd, OsStr::new("colima"), &args, None, next_deadline())
    };
    let listed = colima(&["list", "--json"]).map_err(|error| error.to_string())?;
    let listed_status = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|row| row.get("name").and_then(serde_json::Value::as_str) == Some(profile))
        .and_then(|row| {
            row.get("status")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    let status_succeeded =
        colima(&["status", "--profile", profile]).is_ok_and(|output| output.status.success());
    let ssh_reachable = (status_succeeded
        && listed_status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("running")))
    .then(|| {
        colima(&["ssh", "--profile", profile, "--", "true"])
            .is_ok_and(|output| output.status.success())
    });
    Ok(classify_colima_profile_state(
        listed.status.success(),
        listed_status.as_deref(),
        status_succeeded,
        ssh_reachable,
    ))
}
