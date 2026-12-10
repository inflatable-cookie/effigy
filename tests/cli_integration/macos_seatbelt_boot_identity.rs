//! macOS Seatbelt boot identity (effigy#1196).
//!
//! Claude Code's sandbox runs commands under a deny-by-default Seatbelt profile
//! that refuses `kern.bootsessionuuid` and `kern.boottime`. A foreground task
//! must still run and settle there, with the boot identity falling back to PID
//! 1's start time. Both checks below run under `sandbox-exec` with the same
//! profile, so the fallback is exercised for real rather than injected.
//!
//! If `sandbox-exec` cannot apply a profile in the environment running the
//! tests (a nested sandbox refuses `sandbox_apply`), the tests fail with that
//! message rather than passing without exercising Seatbelt.
#![cfg(target_os = "macos")]

use effigy_kernel::ident::{boot_identity, process_identity};
use effigy_kernel::observe::Observed;
use effigy_test_support::Fixture;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Deny-by-default: every operation is refused unless allowed. The two boot
/// sysctls are refused by name, and `kern.proc.pid.` (PID 1's `kinfo_proc`) is
/// the one process-table read the fallback needs.
const SEATBELT_PROFILE: &str = r#"(version 1)
(deny default)
(allow process*)
(allow file*)
(allow mach*)
(allow ipc*)
(allow signal)
(allow system-socket)
(allow sysctl-read (sysctl-name-prefix "kern.") (sysctl-name-prefix "hw.") (sysctl-name-prefix "vm."))
(deny sysctl-read (sysctl-name "kern.bootsessionuuid") (sysctl-name "kern.boottime"))
(allow sysctl-read (sysctl-name-prefix "kern.proc.pid."))
"#;

const PROBE_ENV: &str = "EFFIGY_SEATBELT_BOOT_PROBE";
const PROBE_MARKER: &str = "SEATBELT_BOOT=";
const PROBE_TEST: &str = "macos_seatbelt_boot_identity::seatbelt_boot_identity_probe";

fn write_profile(root: &Path) -> PathBuf {
    let path = root.join("seatbelt.sb");
    fs::write(&path, SEATBELT_PROFILE).expect("write Seatbelt profile");
    path
}

fn sandboxed(profile: &Path, program: &Path) -> Command {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.arg("-f").arg(profile).arg(program);
    command
}

/// Fail loudly when the profile could not be applied, so a nested sandbox is
/// reported as the reason rather than read as a pass.
fn assert_profile_applied(output: &Output, what: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("sandbox_apply"),
        "sandbox-exec could not apply the Seatbelt profile for {what}; this test needs an \
         unsandboxed macOS host or a host that permits nested sandboxes: {stderr}"
    );
}

/// Runs only inside the sandbox that `sandboxed_boot_identity_is_pid_one_start`
/// spawns. Outside that spawn it does nothing.
#[test]
fn seatbelt_boot_identity_probe() {
    if std::env::var_os(PROBE_ENV).is_none() {
        return;
    }
    let boot = match boot_identity() {
        Observed::Verified(boot, _) => boot,
        other => panic!("boot identity under Seatbelt: {}", other.unproven()),
    };
    assert!(
        boot.as_str().starts_with("launchd-start:"),
        "under Seatbelt the boot identity is PID 1's start time, got {}",
        boot.as_str()
    );
    assert!(
        process_identity(std::process::id()).verified().is_some(),
        "the sandboxed process has a verified identity"
    );
    println!("{PROBE_MARKER}{}", boot.as_str());
}

#[test]
fn sandboxed_boot_identity_is_pid_one_start() {
    let root = Fixture::new("effigy-seatbelt-probe-").expect("probe fixture");
    let profile = write_profile(root.path());
    let test_binary = std::env::current_exe().expect("test binary");
    let output = sandboxed(&profile, &test_binary)
        .args(["--exact", PROBE_TEST, "--nocapture"])
        .env(PROBE_ENV, "1")
        .output()
        .expect("run probe under sandbox-exec");
    assert_profile_applied(&output, "the boot identity probe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "probe under Seatbelt failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The marker proves the probe body ran inside the sandbox, not a skip.
    assert!(
        stdout.contains(PROBE_MARKER),
        "the probe did not run inside the sandbox: {stdout}"
    );
}

#[test]
fn foreground_task_settles_inside_seatbelt_that_denies_boot_sysctls() {
    let root = Fixture::new("effigy-seatbelt-run-").expect("run fixture");
    let home = Fixture::new("effigy-seatbelt-home-").expect("home fixture");
    let repo = root.path().join("repo");
    fs::create_dir_all(&repo).expect("repo directory");
    fs::write(
        repo.join("effigy.toml"),
        "[tasks.hello]\nrun = \"echo hello-from-task > out.txt\"\n",
    )
    .expect("manifest");
    let profile = write_profile(root.path());

    let output = sandboxed(&profile, Path::new(env!("CARGO_BIN_EXE_effigy")))
        .arg("hello")
        .current_dir(&repo)
        .env("HOME", home.path())
        .env_remove("EFFIGY_ADMISSION_HOOK")
        .env_remove("EFFIGY_ADMITTED")
        .env_remove("EFFIGY_MANAGED_RUN_TOKEN")
        .env_remove("EFFIGY_CUSTODY_NONCE")
        .output()
        .expect("run effigy under sandbox-exec");
    assert_profile_applied(&output, "the foreground task");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "foreground task under Seatbelt failed: {stderr}"
    );
    assert!(
        !stderr.contains("identity unavailable"),
        "the foreground owner identity must resolve under Seatbelt: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(repo.join("out.txt")).expect("task output"),
        "hello-from-task\n",
        "the task ran to completion inside the sandbox"
    );
}
