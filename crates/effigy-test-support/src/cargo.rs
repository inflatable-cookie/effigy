//! Isolate fixture Cargo invocations from the caller's Cargo home and outer
//! build directory while keeping the installed Rustup toolchain reachable.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Environment variables that redirect a child Cargo invocation into an outer
/// build, cache wrapper, install root, or Oxide session.
pub const OUTER_BUILD_ENV_VARS: &[&str] = &[
    "CARGO_TARGET_DIR",
    "CARGO_BUILD_BUILD_DIR",
    "CARGO_BUILD_TARGET_DIR",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    "CARGO_PROFILE_DEV_DEBUG",
    "CARGO_INSTALL_ROOT",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "OXIDE_KACHE_HINT_FILE",
    "OXIDE_MANAGED_KACHE",
    "OXIDE_SESSION_BROKER",
    "OXIDE_SESSION_TOKEN",
];

/// Directory inside a fixture root reserved for that fixture's private Cargo
/// home.
pub fn fixture_cargo_home(fixture_root: &Path) -> PathBuf {
    fixture_root.join("cargo-home")
}

/// Apply Cargo isolation to a [`Command`] using `cargo_home` as its private
/// `CARGO_HOME`, clearing [`OUTER_BUILD_ENV_VARS`], and preserving the active
/// `RUSTUP_HOME` so rustup never downloads toolchains.
pub fn isolate_command(command: &mut Command, cargo_home: &Path) {
    for key in OUTER_BUILD_ENV_VARS {
        command.env_remove(key);
    }
    command.env("CARGO_HOME", cargo_home);
    if let Some(rustup_home) = inherited_rustup_home() {
        command.env("RUSTUP_HOME", rustup_home);
    }
}

/// Environment overrides (`Some` to set, `None` to remove) for callers that
/// hold a scoped process-environment guard instead of owning the [`Command`].
pub fn isolated_env_entries(cargo_home: &Path) -> Vec<(&'static str, Option<String>)> {
    let mut entries: Vec<(&'static str, Option<String>)> = OUTER_BUILD_ENV_VARS
        .iter()
        .map(|key| (*key, None))
        .collect();
    entries.push(("CARGO_HOME", Some(cargo_home.display().to_string())));
    if let Some(rustup_home) = inherited_rustup_home() {
        entries.push((
            "RUSTUP_HOME",
            Some(rustup_home.to_string_lossy().into_owned()),
        ));
    }
    entries
}

/// The active `RUSTUP_HOME`, falling back to `$HOME/.rustup` when `RUSTUP_HOME`
/// is unset so a fixture that also overrides `HOME` still reaches the installed
/// toolchain.
fn inherited_rustup_home() -> Option<OsString> {
    std::env::var_os("RUSTUP_HOME")
        .filter(|value| !value.is_empty())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".rustup").into_os_string())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn isolate_command_clears_outer_build_vars_and_sets_private_cargo_home() {
        let fixture = tempfile::tempdir().expect("fixture");
        let cargo_home = fixture_cargo_home(fixture.path());
        let mut command = Command::new("cargo");
        for key in OUTER_BUILD_ENV_VARS {
            command.env(key, "/outer/sentinel");
        }
        command.env("CARGO_HOME", "/outer/cargo-home");

        isolate_command(&mut command, &cargo_home);

        let envs: Vec<(&OsStr, Option<&OsStr>)> = command.get_envs().collect();
        for key in OUTER_BUILD_ENV_VARS {
            assert_eq!(
                envs.iter()
                    .find(|(k, _)| *k == OsStr::new(key))
                    .map(|(_, v)| *v),
                Some(None),
                "{key} must be explicitly removed"
            );
        }
        assert_eq!(
            envs.iter()
                .find(|(k, _)| *k == OsStr::new("CARGO_HOME"))
                .map(|(_, v)| *v),
            Some(Some(cargo_home.as_os_str())),
            "CARGO_HOME must point into the fixture"
        );
        if let Some(expected_rustup) = inherited_rustup_home() {
            assert_eq!(
                envs.iter()
                    .find(|(k, _)| *k == OsStr::new("RUSTUP_HOME"))
                    .map(|(_, v)| *v),
                Some(Some(expected_rustup.as_os_str())),
                "RUSTUP_HOME must stay pinned to the host toolchain"
            );
        }
    }

    #[test]
    fn isolated_env_entries_clear_every_outer_build_var_and_set_cargo_home() {
        let fixture = tempfile::tempdir().expect("fixture");
        let cargo_home = fixture_cargo_home(fixture.path());
        let entries = isolated_env_entries(&cargo_home);

        for key in OUTER_BUILD_ENV_VARS {
            assert!(
                entries.iter().any(|(k, v)| k == key && v.is_none()),
                "{key} must be cleared"
            );
        }
        assert!(entries.iter().any(|(k, v)| {
            *k == "CARGO_HOME" && v.as_deref() == Some(cargo_home.to_string_lossy().as_ref())
        }));
    }
}
