use std::path::{Path, PathBuf};
use std::process::Command;

const ACTIVE_VERSION_ENV: &str = "EFFIGY_ACTIVE_VERSION";
const LOCAL_ACTIVE_VERSION_EXTENSION: &str = "active-version";
const LOCAL_INSTALL_DIR_NAME: &str = ".local-install";
const LOCAL_INSTALL_BIN_DIR_NAME: &str = "bin";
const LOCAL_INSTALL_EXECUTABLE_NAME: &str = "effigy";
const LOCAL_INSTALL_IDENTITY_MARKER: &str = "+local.";
const LOCAL_INSTALL_DIRTY_SUFFIX: &str = ".dirty";

/// Provenance facts proving a repository-local Effigy install is behind the
/// checkout whose manifest failed a strict parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleLocalInstall {
    /// Installed executable under `<repo_root>/.local-install/bin/effigy`.
    pub executable: std::path::PathBuf,
    /// Checkout both the executable and the failing manifest belong to.
    pub repo_root: std::path::PathBuf,
    /// Identity recorded next to the installed binary at install time, such
    /// as `v0.12.1+local.abc1234`.
    pub installed_identity: String,
    /// Identity of the current checkout, such as
    /// `v0.12.1+local.def5678.dirty`.
    pub current_identity: String,
}

impl StaleLocalInstall {
    /// Operator-facing diagnostic appended to manifest parse failures when a
    /// repository-local install is behind the checkout.
    pub fn behind_checkout_notice(&self) -> String {
        format!(
            "repository-local install is behind this checkout: {} records {}, but {} is at {}\nrefresh it from the checkout root with: cargo run --bin effigy -- install:local",
            self.executable.display(),
            self.installed_identity,
            self.repo_root.display(),
            self.current_identity
        )
    }
}

/// Reports a stale repository-local install for the running executable when
/// the manifest at `failing_manifest` could not be parsed: the executable is
/// the failing manifest's checkout `.local-install/bin/effigy`, its recorded
/// `+local.<sha>` identity resolves in that checkout, and the recorded commit
/// is a strict ancestor of the checkout `HEAD`. Returns `None` whenever any
/// of those facts cannot be proved, so release binaries, consumer
/// repositories, and current or divergent local builds keep the ordinary
/// error.
pub fn stale_repo_local_install(failing_manifest: &Path) -> Option<StaleLocalInstall> {
    let executable = std::env::current_exe().ok()?;
    stale_repo_local_install_for(&executable, failing_manifest)
}

/// Testable form of [`stale_repo_local_install`] that takes the executable
/// path explicitly instead of reading the running process.
pub fn stale_repo_local_install_for(
    executable: &Path,
    failing_manifest: &Path,
) -> Option<StaleLocalInstall> {
    if !is_repo_local_install_executable(executable) {
        return None;
    }
    let repo_root = discover_repo_root_from_path(executable)?;
    if discover_repo_root_from_path(failing_manifest)? != repo_root {
        return None;
    }
    let installed_identity = read_active_version_file_for(executable)?;
    let recorded_commit = local_commit_from_identity(&installed_identity)?;
    let recorded = git_stdout(
        &repo_root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{recorded_commit}^{{commit}}"),
        ],
    )?;
    let head = git_stdout(&repo_root, &["rev-parse", "HEAD"])?;
    if recorded == head {
        return None;
    }
    if !git_command_succeeds(
        &repo_root,
        &["merge-base", "--is-ancestor", &recorded, &head],
    ) {
        return None;
    }
    Some(StaleLocalInstall {
        executable: executable.to_path_buf(),
        current_identity: infer_repo_local_version(executable)?,
        repo_root,
        installed_identity,
    })
}

pub fn package_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Return the environment or installed build stamp, falling back to semver.
/// This presentation read never infers identity by invoking Git.
pub fn active_version() -> String {
    active_version_with_env(std::env::var(ACTIVE_VERSION_ENV).ok())
}

/// Testable form of [`active_version`] that takes the active-version env
/// override explicitly instead of reading the process environment, so
/// parallel build-identity tests cannot overwrite one another's env.
fn active_version_with_env(env_override: Option<String>) -> String {
    if let Some(version) = read_active_version_env_value(env_override) {
        return version;
    }
    std::env::current_exe()
        .ok()
        // Discovery reads recorded identity only. Inferring a debug build's
        // identity via `git status` can wait on hooks or locks and refresh the
        // index, even for help, version and plans.
        .and_then(|path| read_active_version_file_for(&path))
        .unwrap_or_else(|| package_version().to_owned())
}

pub fn display_version() -> String {
    let active = active_version();
    if active.starts_with('v') {
        active
    } else {
        format!("v{active}")
    }
}

/// The file that records a build's active version beside its executable.
///
/// [`active_version`] reads exactly this path for the process it runs in, so a
/// publisher that installs an executable somewhere else (a container's pinned
/// guest object, an installed copy) must write this file beside it. Exposing
/// the convention is what keeps one owner for it: a publisher cannot invent a
/// sidecar name the reader never looks at.
pub fn active_version_file(executable: &Path) -> PathBuf {
    executable.with_extension(LOCAL_ACTIVE_VERSION_EXTENSION)
}

/// The active version recorded beside one executable, if any.
///
pub fn recorded_active_version(executable: &Path) -> Option<String> {
    read_active_version_file_for(executable)
}

fn active_version_file_for(executable: &Path) -> PathBuf {
    active_version_file(executable)
}

/// Pure form of the active-version env reader over an injected value.
fn read_active_version_env_value(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    Some(value.to_owned())
}

fn read_active_version_file_for(executable: &Path) -> Option<String> {
    let path = active_version_file_for(executable);
    let raw = std::fs::read_to_string(path).ok()?;
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    Some(value.to_owned())
}

fn infer_repo_local_version(executable: &Path) -> Option<String> {
    let repo_root = discover_repo_root_from_executable(executable)?;
    let hash = git_stdout(&repo_root, &["rev-parse", "--short=7", "HEAD"])?;
    let dirty_suffix = if git_repo_is_dirty(&repo_root)? {
        ".dirty"
    } else {
        ""
    };
    Some(format!(
        "{}+local.{hash}{dirty_suffix}",
        display_version_prefix(package_version()),
    ))
}

fn discover_repo_root_from_executable(executable: &Path) -> Option<PathBuf> {
    discover_repo_root_from_path(executable)
}

fn discover_repo_root_from_path(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|ancestor| {
        let cargo_toml = ancestor.join("Cargo.toml");
        let git_dir = ancestor.join(".git");
        if cargo_toml.is_file() && git_dir.exists() {
            Some(ancestor.to_path_buf())
        } else {
            None
        }
    })
}

fn is_repo_local_install_executable(executable: &Path) -> bool {
    let Some(executable_name) = executable.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if executable_name != LOCAL_INSTALL_EXECUTABLE_NAME {
        return false;
    }
    let Some(bin_dir) = executable.parent().and_then(|parent| parent.file_name()) else {
        return false;
    };
    if bin_dir != LOCAL_INSTALL_BIN_DIR_NAME {
        return false;
    }
    let Some(install_dir) = executable
        .parent()
        .and_then(|parent| parent.parent())
        .and_then(|parent| parent.file_name())
    else {
        return false;
    };
    install_dir == LOCAL_INSTALL_DIR_NAME
}

fn local_commit_from_identity(identity: &str) -> Option<&str> {
    let suffix = identity.split_once(LOCAL_INSTALL_IDENTITY_MARKER)?.1;
    let commit = suffix
        .strip_suffix(LOCAL_INSTALL_DIRTY_SUFFIX)
        .unwrap_or(suffix);
    let is_hex = !commit.is_empty() && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
    if !is_hex || commit.len() < 7 || commit.len() > 40 {
        return None;
    }
    Some(commit)
}

fn git_stdout(repo_root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    Some(value.to_owned())
}

fn git_repo_is_dirty(repo_root: &Path) -> Option<bool> {
    let output = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["status", "--short", "--untracked-files=normal"])
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout).ok()?;
    Some(!value.trim().is_empty())
}

fn git_command_succeeds(repo_root: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn display_version_prefix(version: &str) -> String {
    if version.starts_with('v') {
        version.to_owned()
    } else {
        format!("v{version}")
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        active_version, active_version_file_for, active_version_with_env,
        discover_repo_root_from_executable, display_version_prefix, git_repo_is_dirty,
        infer_repo_local_version, local_commit_from_identity, package_version,
        read_active_version_env_value, read_active_version_file_for, stale_repo_local_install_for,
        ACTIVE_VERSION_ENV,
    };

    #[test]
    fn the_public_sidecar_path_is_what_a_publisher_and_a_reader_share() {
        use super::{active_version_file, recorded_active_version};
        let temp = tempfile::tempdir().expect("tempdir");
        let executable = temp.path().join("effigy");
        std::fs::write(&executable, "").expect("write exe");
        assert_eq!(
            active_version_file(&executable),
            temp.path().join("effigy.active-version")
        );
        assert_eq!(recorded_active_version(&executable), None);
        std::fs::write(active_version_file(&executable), "v0.14.1+local.fixture\n")
            .expect("write sidecar");
        assert_eq!(
            recorded_active_version(&executable).as_deref(),
            Some("v0.14.1+local.fixture")
        );
    }

    #[test]
    fn read_active_version_file_trims_and_ignores_empty_values() {
        let temp = tempfile::tempdir().expect("tempdir");
        let executable = temp.path().join("effigy");
        std::fs::write(&executable, "").expect("write exe");
        std::fs::write(
            active_version_file_for(&executable),
            " v0.3.1+local.abc123 \n",
        )
        .expect("write active version");

        assert_eq!(
            read_active_version_file_for(&executable).as_deref(),
            Some("v0.3.1+local.abc123")
        );

        std::fs::write(active_version_file_for(&executable), "   \n").expect("write empty");
        assert!(read_active_version_file_for(&executable).is_none());
    }

    #[test]
    fn env_isolation_injected_env_value_trims_and_ignores_empty_values() {
        assert_eq!(
            read_active_version_env_value(Some(" v0.3.1+local.abc123 \n".to_owned())).as_deref(),
            Some("v0.3.1+local.abc123")
        );

        assert!(read_active_version_env_value(Some("   ".to_owned())).is_none());
    }

    #[test]
    fn env_isolation_active_version_prefers_injected_env_override() {
        assert_eq!(
            active_version_with_env(Some("v9.9.9+local.override".to_owned())),
            "v9.9.9+local.override"
        );
    }

    /// Deterministic regression for the process-global `EnvGuard` conflict:
    /// build-identity tests used to write the live process environment with
    /// no boundary, so any parallel test could overwrite the value mid-read.
    /// The live environment now holds one guarded sentinel while parallel
    /// threads read only injected values; neither the sentinel nor another
    /// thread's value may leak into a result.
    #[test]
    fn env_isolation_sentinel_and_parallel_reads_stay_independent() {
        let _restore = ProcessEnvRestore::set(ACTIVE_VERSION_ENV, " v0.0.0-process-sentinel ");

        // The live reader stays wired to the process environment and trims.
        assert_eq!(active_version(), "v0.0.0-process-sentinel");

        let readers: Vec<_> = (0..4)
            .map(|reader| {
                std::thread::spawn(move || {
                    for round in 0..100 {
                        let injected = format!("v9.{reader}.{round}+local.override");
                        assert_eq!(
                            active_version_with_env(Some(injected.clone())),
                            injected,
                            "a parallel writer or the process sentinel leaked into a \
                             build-identity read"
                        );
                    }
                })
            })
            .collect();
        for reader in readers {
            reader.join().expect("reader thread");
        }

        // Injected readers never touch the process environment.
        assert_eq!(
            std::env::var(ACTIVE_VERSION_ENV).ok().as_deref(),
            Some(" v0.0.0-process-sentinel ")
        );
    }

    #[test]
    fn discover_repo_root_from_executable_walks_up_to_cargo_and_git() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("cargo");
        std::fs::create_dir(temp.path().join(".git")).expect("git dir");
        let exe = temp.path().join("target/debug/effigy");
        std::fs::create_dir_all(exe.parent().expect("parent")).expect("mkdir exe dir");
        std::fs::write(&exe, "").expect("exe");

        assert_eq!(
            discover_repo_root_from_executable(&exe),
            Some(temp.path().to_path_buf())
        );
    }

    #[test]
    fn infer_repo_local_version_returns_none_without_git_commit() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("cargo");
        std::fs::create_dir(temp.path().join(".git")).expect("git dir");
        let exe = temp.path().join("target/debug/effigy");
        std::fs::create_dir_all(exe.parent().expect("parent")).expect("mkdir exe dir");
        std::fs::write(&exe, "").expect("exe");

        // The checkout itself is discovered; only the commit is missing, so
        // the None proves "no commit", not "not a checkout".
        assert_eq!(
            discover_repo_root_from_executable(&exe),
            Some(temp.path().to_path_buf())
        );
        assert!(infer_repo_local_version(&exe).is_none());
    }

    #[test]
    fn git_repo_is_dirty_returns_none_without_git_commit() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("cargo");
        std::fs::create_dir(temp.path().join(".git")).expect("git dir");
        assert!(git_repo_is_dirty(temp.path()).is_none());
    }

    #[test]
    fn diagnostic_status_does_not_refresh_the_git_index() {
        let temp = tempfile::tempdir().expect("owned Git fixture");
        let root = temp.path();
        assert!(git_ok(root, &["init", "-q"]));
        assert!(git_ok(root, &["config", "core.fsmonitor", "false"]));
        let tracked = root.join("clean.md");
        std::fs::write(&tracked, "same bytes\n").unwrap();
        assert!(git_ok(root, &["add", "clean.md"]));
        commit_empty(root, "fixture");
        let index = root.join(".git/index");
        let first = std::fs::read(&index).unwrap();
        let file = std::fs::File::open(&tracked).unwrap();
        let now = std::time::SystemTime::now();
        file.set_modified(now - std::time::Duration::from_secs(60))
            .unwrap();
        let control = std::process::Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["status", "--porcelain"])
            .env("GIT_OPTIONAL_LOCKS", "1")
            .current_dir(root)
            .output()
            .unwrap();
        assert!(control.status.success());
        assert_ne!(
            std::fs::read(&index).unwrap(),
            first,
            "control must refresh cached stat data"
        );
        file.set_modified(now - std::time::Duration::from_secs(120))
            .unwrap();
        let before = std::fs::read(&index).unwrap();
        let before_time = std::fs::metadata(&index).unwrap().modified().unwrap();
        let git_time = std::fs::metadata(root.join(".git"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(git_repo_is_dirty(root), Some(false));
        assert_eq!(std::fs::read(&index).unwrap(), before);
        assert_eq!(
            std::fs::metadata(&index).unwrap().modified().unwrap(),
            before_time
        );
        assert_eq!(
            std::fs::metadata(root.join(".git"))
                .unwrap()
                .modified()
                .unwrap(),
            git_time
        );
    }

    #[test]
    fn display_version_prefix_is_idempotent_for_prefixed_values() {
        assert_eq!(display_version_prefix("0.3.1"), "v0.3.1");
        assert_eq!(
            display_version_prefix("v0.3.1+local.abc123"),
            "v0.3.1+local.abc123"
        );
    }

    #[test]
    fn stale_repo_local_install_reports_proven_ancestor_install() {
        for (name, dirty) in [("clean ancestor", false), ("recorded dirty ancestor", true)] {
            let temp = tempfile::tempdir().expect("tempdir");
            let (root, ancestor, head) = checkout_with_two_commits(temp.path());
            let installed_identity = if dirty {
                format!("v0.12.1+local.{}.dirty", &ancestor[..7])
            } else {
                format!("v0.12.1+local.{}", &ancestor[..7])
            };
            let executable = write_local_install(&root, &installed_identity);
            let manifest = root.join("effigy.toml");

            let stale =
                stale_repo_local_install_for(&executable, &manifest).expect("stale install");
            assert_eq!(stale.executable, executable, "{name}");
            assert_eq!(stale.repo_root, root, "{name}");
            // The recorded identity is preserved verbatim, including a recorded
            // dirty marker (the preserves_recorded_dirty_identity row).
            assert_eq!(stale.installed_identity, installed_identity, "{name}");
            assert_eq!(
                stale.current_identity,
                format!(
                    "{}+local.{}.dirty",
                    display_version_prefix(package_version()),
                    &head[..7]
                ),
                "fixture files stay untracked, so the checkout is dirty"
            );
        }
    }

    #[test]
    fn stale_repo_local_install_skips_current_install() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (root, _ancestor, head) = checkout_with_two_commits(temp.path());
        let executable = write_local_install(&root, &format!("v0.12.1+local.{}.dirty", &head[..7]));

        assert!(
            stale_repo_local_install_for(&executable, &root.join("effigy.toml")).is_none(),
            "an install recorded at the current checkout revision is not stale"
        );
    }

    #[test]
    fn stale_repo_local_install_skips_descendant_commit() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (root, _ancestor, head) = checkout_with_two_commits(temp.path());
        let descendant = commit_empty(&root, "third");
        assert!(git_ok(&root, &["reset", "-q", "--hard", &head]));
        let executable = write_local_install(&root, &format!("v0.12.1+local.{}", &descendant[..7]));

        assert!(
            stale_repo_local_install_for(&executable, &root.join("effigy.toml")).is_none(),
            "a recorded commit that is not an ancestor of the checkout cannot prove staleness"
        );
    }

    #[test]
    fn stale_repo_local_install_skips_unprovable_records() {
        // A record that cannot prove staleness keeps None instead of
        // guessing: an unresolvable commit, an unknown local identity, and
        // a missing stamp file.
        for (name, recorded) in [
            (
                "unresolvable recorded commit",
                Some("v0.12.1+local.deadbee"),
            ),
            ("unknown local identity", Some("v0.12.1+local.unknown")),
            ("missing stamp", None),
        ] {
            let temp = tempfile::tempdir().expect("tempdir");
            let (root, _ancestor, _head) = checkout_with_two_commits(temp.path());
            let executable = root.join(".local-install/bin/effigy");
            std::fs::create_dir_all(executable.parent().expect("parent")).expect("mkdir");
            std::fs::write(&executable, "").expect("exe");
            if let Some(recorded) = recorded {
                std::fs::write(
                    active_version_file_for(&executable),
                    format!("{recorded}\n"),
                )
                .expect("stamp");
            }
            assert!(
                stale_repo_local_install_for(&executable, &root.join("effigy.toml")).is_none(),
                "{name} must not diagnose a stale install"
            );
        }
    }

    #[test]
    fn stale_repo_local_install_skips_non_local_install_placement() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (root, ancestor, _head) = checkout_with_two_commits(temp.path());
        let executable = root.join("target/debug/effigy");
        std::fs::create_dir_all(executable.parent().expect("parent")).expect("mkdir");
        std::fs::write(&executable, "").expect("exe");
        std::fs::write(
            active_version_file_for(&executable),
            format!("v0.12.1+local.{}\n", &ancestor[..7]),
        )
        .expect("stamp");

        assert!(
            stale_repo_local_install_for(&executable, &root.join("effigy.toml")).is_none(),
            "only the checkout's own .local-install/bin/effigy can be diagnosed"
        );
    }

    #[test]
    fn stale_repo_local_install_skips_foreign_or_non_repo_manifest() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (root, ancestor, _head) = checkout_with_two_commits(temp.path());
        let executable = write_local_install(&root, &format!("v0.12.1+local.{}", &ancestor[..7]));

        let foreign = temp.path().join("consumer");
        std::fs::create_dir_all(&foreign).expect("mkdir");
        std::fs::write(foreign.join("Cargo.toml"), "[package]\nname=\"c\"\n").expect("cargo");
        std::fs::create_dir(foreign.join(".git")).expect("git dir");
        std::fs::write(foreign.join("effigy.toml"), "# consumer\n").expect("manifest");
        assert!(
            stale_repo_local_install_for(&executable, &foreign.join("effigy.toml")).is_none(),
            "a manifest outside the executable's checkout cannot prove staleness"
        );

        let plain = temp.path().join("plain-dir");
        std::fs::create_dir_all(&plain).expect("mkdir");
        std::fs::write(plain.join("effigy.toml"), "# plain\n").expect("manifest");
        assert!(
            stale_repo_local_install_for(&executable, &plain.join("effigy.toml")).is_none(),
            "a manifest outside any checkout keeps the ordinary parse error"
        );
    }

    #[test]
    fn local_commit_from_identity_accepts_only_hex_commit_suffixes() {
        assert_eq!(
            local_commit_from_identity("v0.3.1+local.abc1234"),
            Some("abc1234")
        );
        assert_eq!(
            local_commit_from_identity("v0.3.1+local.abc1234.dirty"),
            Some("abc1234")
        );
        assert_eq!(
            local_commit_from_identity("0.3.1+local.abcdef0123456789"),
            Some("abcdef0123456789")
        );
        assert_eq!(local_commit_from_identity("v0.3.1"), None);
        assert_eq!(local_commit_from_identity("v0.3.1+local."), None);
        assert_eq!(local_commit_from_identity("v0.3.1+local.unknown"), None);
        assert_eq!(local_commit_from_identity("v0.3.1+local.abc12"), None);
        assert_eq!(
            local_commit_from_identity(&format!("v0.3.1+local.{}", "a".repeat(41))),
            None
        );
        let forty = "a".repeat(40);
        assert_eq!(
            local_commit_from_identity(&format!("v0.3.1+local.{forty}")),
            Some(forty.as_str())
        );
    }

    static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Restores one process-environment key while holding the crate env lock.
    struct ProcessEnvRestore {
        key: &'static str,
        previous: Option<String>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl ProcessEnvRestore {
        fn set(key: &'static str, value: &str) -> Self {
            let lock = TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let previous = std::env::var(key).ok();
            unsafe {
                std::env::set_var(key, value);
            }
            Self {
                key,
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for ProcessEnvRestore {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => unsafe {
                    std::env::set_var(self.key, value);
                },
                None => unsafe {
                    std::env::remove_var(self.key);
                },
            }
        }
    }

    /// Creates a checkout with two empty commits and returns the root, the
    /// first commit, and `HEAD`. Fixture files stay untracked so the checkout
    /// reports itself dirty, mirroring a live `.local-install` layout.
    fn checkout_with_two_commits(temp_root: &std::path::Path) -> (PathBuf, String, String) {
        let root = temp_root.join("checkout");
        std::fs::create_dir_all(root.join(".local-install/bin")).expect("mkdir install");
        std::fs::write(root.join("Cargo.toml"), "[package]\nname=\"x\"\n").expect("cargo");
        std::fs::write(root.join("effigy.toml"), "# fixture manifest\n").expect("manifest");
        assert!(git_ok(&root, &["init", "-q"]), "git init");
        let first = commit_empty(&root, "first");
        let head = commit_empty(&root, "second");
        (root, first, head)
    }

    /// Writes an executable and its sibling active-version stamp under the
    /// checkout's `.local-install/bin` and returns the executable path.
    fn write_local_install(root: &Path, recorded_identity: &str) -> PathBuf {
        let executable = root.join(".local-install/bin/effigy");
        std::fs::create_dir_all(executable.parent().expect("parent")).expect("mkdir bin");
        std::fs::write(&executable, "").expect("exe");
        std::fs::write(
            active_version_file_for(&executable),
            format!("{recorded_identity}\n"),
        )
        .expect("stamp");
        executable
    }

    fn commit_empty(repo_root: &Path, message: &str) -> String {
        assert!(git_ok(
            repo_root,
            &[
                "-c",
                "user.name=effigy-test",
                "-c",
                "user.email=effigy-test@example.com",
                "commit",
                "--allow-empty",
                "-q",
                "-m",
                message,
            ],
        ));
        git_out(repo_root, &["rev-parse", "HEAD"]).expect("head sha")
    }

    fn git_ok(repo_root: &Path, args: &[&str]) -> bool {
        std::process::Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", repo_root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .current_dir(repo_root)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    fn git_out(repo_root: &Path, args: &[&str]) -> Option<String> {
        let output = std::process::Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", repo_root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .current_dir(repo_root)
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let value = String::from_utf8(output.stdout).ok()?;
        let value = value.trim();
        if value.is_empty() {
            return None;
        }
        Some(value.to_owned())
    }
}
