//! Effigy's seam onto `barge_containers::colima`.
//!
//! Colima lifecycle, observation, recovery, SSH-agent and virtiofs maintenance,
//! and profile drift live in Barge. This module declares Effigy's managed
//! profiles, builds the one Barge handle Effigy uses, re-exports the Barge types
//! Effigy's callers name, and keeps the Compose argument builders Effigy owns.

use crate::compose::compose_args;
use crate::{
    user_global_backend_preference, BackendId, ContainerBackendDetection, ContainerManager,
};
use crate::{EffectiveContainerPolicy, DEFAULT_COLIMA_PROFILE};
use barge_containers::colima::{Colima, GibRange, ManagedProfile};
use effigy_manifest::ManifestContainerShutdownMode;
use std::ffi::OsString;

pub use barge_containers::colima::{
    classify_colima_observation, classify_colima_profile_state, colima_profile_creation_notice,
    colima_profile_mounts_in_config, colima_profile_recreated_notice, colima_profile_start_notice,
    colima_status_command, configure_colima_start, parse_colima_running, ColimaObservation,
    ColimaObservationDetail, ColimaProfileMount, ColimaProfileState, ColimaResourcePlan,
    CommandSpec, ManagedColimaProfileDrift,
};

/// Effigy's second managed profile, sized for release builds.
pub(crate) const EFFIGY_RELEASE_PROFILE: &str = "effigy-release";
/// The swap marker both managed profiles carry in `colima.yaml`.
const EFFIGY_SWAP_MARKER: &str = "# effigy-managed-swap";
const FALLBACK_COLIMA_DNS_SERVERS: [&str; 2] = ["1.1.1.1", "8.8.8.8"];
const COLIMA_ARCH_OVERRIDE_ENV: &str = "EFFIGY_COLIMA_ARCH";
const COLIMA_VM_TYPE_OVERRIDE_ENV: &str = "EFFIGY_COLIMA_VM_TYPE";
/// Test seam: a positive byte count replaces the detected host memory.
const HOST_MEMORY_OVERRIDE_ENV: &str = "EFFIGY_INTERNAL_HOST_MEMORY_BYTES";
const EFFIGY_PROFILE_LOCK_DIR: &str = ".effigy-profile-locks";

/// Whether `profile` is one of Effigy's managed Colima profiles (`effigy` or `effigy-release`).
pub fn is_managed_colima_profile(profile: &str) -> bool {
    matches!(profile, DEFAULT_COLIMA_PROFILE | EFFIGY_RELEASE_PROFILE)
}

/// Effigy's managed-profile declarations, in Barge's shape. The user's
/// preferred disk applies to `effigy` only, as before.
fn managed_profiles() -> Vec<ManagedProfile> {
    let mut effigy = ManagedProfile::new(
        DEFAULT_COLIMA_PROFILE,
        GibRange::new(4, 32),
        GibRange::new(4, 16),
        300,
        EFFIGY_SWAP_MARKER,
    );
    effigy.configured_disk_gib = crate::user_global_colima_profile_disk_gib();
    let mut release = ManagedProfile::new(
        EFFIGY_RELEASE_PROFILE,
        GibRange::new(8, 8),
        GibRange::new(8, 8),
        100,
        EFFIGY_SWAP_MARKER,
    );
    release.cpu = Some(4);
    vec![effigy, release]
}

/// Build Effigy's Barge handle: Effigy's lock directory, DNS fallbacks, platform
/// overrides, caller name and managed profiles. Every lifecycle entry point goes
/// through this one builder.
pub(crate) fn colima_handle() -> Result<Colima, String> {
    let home = crate::runtime::dns::colima_home_dir().unwrap_or_default();
    let mut colima = Colima::new(home.clone(), colima_start_runtime_for_policy())
        .with_program(crate::resolve_host_cli_program("colima"))
        .with_caller_name("Effigy")
        .with_dns(FALLBACK_COLIMA_DNS_SERVERS)
        .with_platform(colima_arch_override(), colima_vm_type_override());
    if !home.as_os_str().is_empty() {
        colima = colima.with_lock_dir(home.join(EFFIGY_PROFILE_LOCK_DIR));
    }
    if let Some(bytes) = host_memory_override_bytes() {
        colima = colima.with_host_memory_bytes(bytes);
    }
    // Test builds, including the spawned CLI binary that integration tests run,
    // treat the host as macOS so fake-colima proofs also run on Linux CI. Barge
    // exposes this seam only under its `testing` feature, which the `testing`
    // feature here forwards and only dev-dependencies enable.
    #[cfg(any(test, feature = "testing"))]
    {
        colima = colima.with_host_os("macos");
    }
    for profile in managed_profiles() {
        let name = profile.name.clone();
        colima = colima
            .with_managed(profile)
            .map_err(|error| format!("managed Colima profile `{name}`: {error}"))?;
    }
    Ok(colima)
}

/// Barge's resource plan for a managed profile. An explicit disk wins, then the
/// user's preferred disk for `effigy`, then the profile default.
pub fn managed_colima_profile_resources(profile: &str) -> Option<ColimaResourcePlan> {
    let disk_gib = (profile == DEFAULT_COLIMA_PROFILE)
        .then(crate::user_global_colima_profile_disk_gib)
        .flatten();
    managed_colima_profile_resources_with_disk(profile, disk_gib)
}

pub fn managed_colima_profile_resources_with_disk(
    profile: &str,
    disk_gib: Option<u64>,
) -> Option<ColimaResourcePlan> {
    colima_handle().ok()?.resources(profile, disk_gib)
}

/// Start a managed profile with `colima start`, through Barge's bounded start
/// invocation: a neutral working directory, scratch variables removed. The caller
/// prepares the managed config first.
pub fn start_colima_profile(profile: &str, explicit_disk_gib: Option<u64>) -> Result<(), String> {
    let output = colima_handle()?
        .start_invocation(
            profile,
            explicit_disk_gib,
            barge_containers::colima::COLIMA_START_TIMEOUT,
        )
        .map_err(|error| error.to_string())?
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    Err(format!(
        "colima start failed for profile `{profile}`: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

/// The drift between a running managed profile and Effigy's settings, if any.
pub fn managed_colima_profile_drift(profile: &str) -> Option<ManagedColimaProfileDrift> {
    colima_handle().ok()?.drift(profile)
}

/// The mounts a profile's `colima.yaml` declares, or `None` when unreadable.
pub fn colima_profile_mounts(profile: &str) -> Option<Vec<ColimaProfileMount>> {
    colima_handle().ok()?.profile_mounts(profile)
}

/// Write Effigy's managed settings for a managed profile, before `colima start`.
pub fn prepare_managed_colima_profile(policy: &EffectiveContainerPolicy) -> Result<(), String> {
    prepare_managed_colima_profile_name(&policy.profile)
}

pub fn prepare_managed_colima_profile_name(profile: &str) -> Result<(), String> {
    let disk_gib = (profile == DEFAULT_COLIMA_PROFILE)
        .then(crate::user_global_colima_profile_disk_gib)
        .flatten();
    prepare_managed_colima_profile_name_with_disk(profile, disk_gib)
}

pub fn prepare_managed_colima_profile_name_with_disk(
    profile: &str,
    disk_gib: Option<u64>,
) -> Result<(), String> {
    colima_handle()?
        .prepare(profile, disk_gib)
        .map_err(|error| error.to_string())
}

fn colima_start_runtime_for_policy() -> &'static str {
    let mut detection = ContainerBackendDetection::new(false);
    detection.backend_override = ContainerBackendDetection::from_env_and_path()
        .backend_override
        .or_else(user_global_backend_preference)
        .or_else(|| Some(BackendId::colima_nerdctl()));
    ContainerManager::defaults()
        .colima_start_runtime(&detection)
        .unwrap_or("containerd")
}

fn host_memory_override_bytes() -> Option<u64> {
    std::env::var(HOST_MEMORY_OVERRIDE_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
}

fn colima_arch_override() -> Option<String> {
    std::env::var(COLIMA_ARCH_OVERRIDE_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn colima_vm_type_override() -> Option<String> {
    std::env::var(COLIMA_VM_TYPE_OVERRIDE_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Build the compose args for checking service status.
pub fn compose_ps_args(policy: &EffectiveContainerPolicy) -> Vec<OsString> {
    compose_args(policy, ["ps"])
}

/// Build the compose args for tearing down with volume removal.
pub fn compose_reset_args(policy: &EffectiveContainerPolicy) -> Vec<OsString> {
    compose_args(policy, ["down", "-v", "--remove-orphans"])
}

/// Build the ordered list of compose args for shutting down a container
/// according to its configured shutdown policy.
///
/// Graceful: `docker compose down --remove-orphans`
/// Immediate: `docker compose kill` then `docker compose down --remove-orphans`
pub fn shutdown_compose_commands(
    policy: &EffectiveContainerPolicy,
) -> Vec<(Vec<OsString>, &'static str)> {
    match policy.shutdown {
        ManifestContainerShutdownMode::Graceful => {
            vec![(
                compose_args(policy, ["down", "--remove-orphans"]),
                "docker compose down",
            )]
        }
        ManifestContainerShutdownMode::Immediate => {
            vec![
                (compose_args(policy, ["kill"]), "docker compose kill"),
                (
                    compose_args(policy, ["down", "--remove-orphans"]),
                    "docker compose down",
                ),
            ]
        }
    }
}

/// Build compose args for following logs of a specific service.
pub fn compose_logs_follow_args(policy: &EffectiveContainerPolicy, service: &str) -> Vec<OsString> {
    compose_args(policy, ["logs", "--follow", service])
}

/// Build compose args for following logs with tail.
pub fn compose_logs_follow_tail_args(
    policy: &EffectiveContainerPolicy,
    service: &str,
    tail: &str,
) -> Vec<OsString> {
    compose_args(policy, ["logs", "--follow", "--tail", tail, service])
}

/// Build compose args for exec into a service with a shell.
pub fn compose_exec_shell_args(
    policy: &EffectiveContainerPolicy,
    service: &str,
    shell: &str,
) -> Vec<OsString> {
    compose_args(policy, ["exec", service, shell])
}

/// Build compose args for exec into a service with a command.
pub fn compose_exec_command_args(
    policy: &EffectiveContainerPolicy,
    service: &str,
    command: &str,
) -> Vec<OsString> {
    let mut args = compose_args(policy, ["exec", service, "sh", "-lc"]);
    args.push(OsString::from(command));
    args
}

/// Adapter proofs: Effigy's managed-profile inputs reach Barge unchanged. Barge
/// owns the lifecycle itself, and its own suite covers that.
#[cfg(test)]
mod adapter_tests {
    use super::*;
    use crate::exec::{colima_profile_force_stop_advice, ColimaAdviceMode};

    const GIB: u64 = 1024 * 1024 * 1024;

    /// Restores the environment variables a proof changed, even on panic.
    struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (name, value) in self.0.drain(..) {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    /// Run `body` with a fixed host memory size and a private `COLIMA_HOME`.
    fn with_host_memory(memory_bytes: u64, body: impl FnOnce(&std::path::Path)) {
        let _lock = crate::test_env_lock();
        let home = tempfile::tempdir().expect("private COLIMA_HOME");
        let _restore = EnvRestore(
            [HOST_MEMORY_OVERRIDE_ENV, "COLIMA_HOME"]
                .into_iter()
                .map(|name| (name, std::env::var_os(name)))
                .collect(),
        );
        std::env::set_var(HOST_MEMORY_OVERRIDE_ENV, memory_bytes.to_string());
        std::env::set_var("COLIMA_HOME", home.path());
        body(home.path());
    }

    #[test]
    fn effigy_profile_memory_follows_a_quarter_of_host_within_managed_bounds() {
        for (host_gib, expected_memory) in [(16, 4), (64, 16), (512, 32)] {
            with_host_memory(host_gib * GIB, |_| {
                let plan = managed_colima_profile_resources_with_disk("effigy", None)
                    .expect("effigy is managed");
                assert_eq!(plan.memory_gib, expected_memory, "{host_gib}GiB host");
                assert_eq!(plan.swap_gib, expected_memory.clamp(4, 16));
                assert_eq!(plan.host_memory_gib, Some(host_gib));
            });
        }
    }

    #[test]
    fn effigy_release_profile_is_fixed_at_eight_gib_and_four_cpus() {
        with_host_memory(512 * GIB, |_| {
            let plan = managed_colima_profile_resources_with_disk(EFFIGY_RELEASE_PROFILE, Some(50))
                .expect("effigy-release is managed");
            assert_eq!((plan.memory_gib, plan.swap_gib, plan.disk_gib), (8, 8, 50));
            let colima = colima_handle().expect("handle");
            let start = colima.start_command(EFFIGY_RELEASE_PROFILE, None).args;
            assert!(
                start.windows(2).any(|pair| pair == ["--cpu", "4"]),
                "{start:?}"
            );
        });
    }

    #[test]
    fn unmanaged_profiles_are_never_sized_or_started_with_managed_flags() {
        with_host_memory(16 * GIB, |_| {
            assert!(!is_managed_colima_profile("work"));
            assert!(managed_colima_profile_resources_with_disk("work", None).is_none());
            let colima = colima_handle().expect("handle");
            let start = colima.start_command("work", None).args;
            assert!(
                !start.iter().any(|arg| arg == "--mount-inotify=false"),
                "{start:?}"
            );
        });
    }

    #[test]
    fn managed_start_keeps_ssh_agent_dns_and_inotify_flags() {
        with_host_memory(16 * GIB, |_| {
            let start = colima_handle()
                .expect("handle")
                .start_command(DEFAULT_COLIMA_PROFILE, None)
                .args;
            assert!(start.iter().any(|arg| arg == "--ssh-agent"), "{start:?}");
            assert!(
                start.windows(2).any(|pair| pair == ["--dns", "1.1.1.1"]),
                "{start:?}"
            );
            assert!(
                start.iter().any(|arg| arg == "--mount-inotify=false"),
                "{start:?}"
            );
        });
    }

    #[test]
    fn lock_directory_is_effigys_profile_lock_dir_under_colima_home() {
        with_host_memory(16 * GIB, |home| {
            let colima = colima_handle().expect("handle");
            assert_eq!(
                colima.lock_dir(),
                Some(home.join(".effigy-profile-locks").as_path())
            );
        });
    }

    #[test]
    fn advice_carries_effigys_branding() {
        assert!(
            colima_profile_force_stop_advice("effigy", ColimaAdviceMode::Automated)
                .ends_with("Effigy did not run it.")
        );
    }
}
