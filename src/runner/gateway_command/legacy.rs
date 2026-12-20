use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use barge_gateway::setup::{Command, ElevatedStep, ManagedFile, Resolver};
use effigy_kernel::ident::{
    self, BootComparison, ProcessIdentity, ProcessStartIdentity, ProcessState,
};
use effigy_kernel::observe::Observed;
use serde::Deserialize;

use super::elevation;

pub(in crate::runner) const MIGRATION_HINT: &str = "legacy Effigy gateway installation detected; run `effigy gateway setup` to migrate in place, or `effigy gateway setup --remove` before `barge gateway install`";

const SETUP_MARKER: &str = "Managed by Effigy gateway setup v1";
const RESOLVER_MARKER: &str = "Managed by Effigy gateway";
const LOOPBACK_LABEL: &str = "dev.effigy.gateway.loopback";
const USER_UNIT: &str = "effigy-gateway.service";
const DNS_UNIT: &str = "effigy-gateway-dns.service";
const MAX_RECORD_BYTES: u64 = 64 * 1024;

pub(in crate::runner) struct LegacyPaths {
    home: PathBuf,
    root: PathBuf,
    user_units: PathBuf,
    resolver: Resolver,
}

impl LegacyPaths {
    pub(in crate::runner) fn production(home: &Path) -> Self {
        let user_config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Self::new(
            home,
            Path::new("/"),
            &user_config,
            if cfg!(target_os = "macos") {
                Resolver::Macos
            } else {
                Resolver::SystemdResolved
            },
        )
    }

    pub(in crate::runner) fn new(
        home: &Path,
        root: &Path,
        user_config: &Path,
        resolver: Resolver,
    ) -> Self {
        Self {
            home: home.to_owned(),
            root: root.to_owned(),
            user_units: user_config.join("systemd/user"),
            resolver,
        }
    }

    fn state(&self) -> PathBuf {
        self.home.join(".effigy/gateway")
    }

    fn jobs(&self) -> PathBuf {
        self.root.join("Library/LaunchDaemons")
    }

    fn helper(&self, uid: u32) -> PathBuf {
        self.root
            .join("Library/PrivilegedHelperTools")
            .join(broker_label(uid))
    }

    fn broker_socket(&self, uid: u32) -> PathBuf {
        self.root
            .join("private/var/run")
            .join(format!("{}.sock", broker_label(uid)))
    }
}

fn broker_label(uid: u32) -> String {
    format!("dev.effigy.gateway.bind-broker.{uid}")
}

#[derive(Deserialize)]
struct Receipt {
    version: u8,
    uid: u32,
    suffixes: Vec<String>,
}

enum SystemFiles {
    Macos {
        broker: Option<ManagedFile>,
        loopback: Option<ManagedFile>,
        resolvers: Vec<ManagedFile>,
    },
    Linux {
        user_unit: Option<ManagedFile>,
        dns_unit: Option<ManagedFile>,
    },
}

pub(in crate::runner) struct LegacyObservation {
    receipt: Option<(ManagedFile, Receipt)>,
    pid_file: Option<(ManagedFile, u32)>,
    pub(super) daemon: Option<ProcessIdentity>,
    system: SystemFiles,
}

impl LegacyObservation {
    pub(in crate::runner) fn is_present(&self) -> bool {
        self.receipt.is_some()
            || self.daemon.is_some()
            || match &self.system {
                SystemFiles::Macos {
                    broker,
                    loopback,
                    resolvers,
                } => broker.is_some() || loopback.is_some() || !resolvers.is_empty(),
                SystemFiles::Linux {
                    user_unit,
                    dns_unit,
                } => user_unit.is_some() || dns_unit.is_some(),
            }
    }

    pub(super) fn suffixes(&self) -> &[String] {
        self.receipt
            .as_ref()
            .map_or(&[], |(_, receipt)| &receipt.suffixes)
    }

    pub(super) fn owns_resolver(&self, path: &Path) -> Result<bool, barge_gateway::Error> {
        if let SystemFiles::Macos { resolvers, .. } = &self.system {
            if let Some(file) = resolvers.iter().find(|file| file.path == path) {
                return file.present();
            }
        }
        Ok(false)
    }

    // Keep the receipt through installation so a failed setup can recover the same suffixes.
    pub(super) fn remove_receipt(&self) -> Result<(), barge_gateway::Error> {
        if let Some((receipt, _)) = &self.receipt {
            elevation::remove_user_file(receipt)?;
        }
        Ok(())
    }

    pub(super) fn validate_system_targets(&self, paths: &LegacyPaths, uid: u32) -> io::Result<()> {
        let files: Vec<&ManagedFile> = match &self.system {
            SystemFiles::Macos {
                broker,
                loopback,
                resolvers,
            } => {
                if broker.is_some() {
                    elevation::trusted_target(&paths.helper(uid))?;
                    elevation::trusted_target(&paths.broker_socket(uid))?;
                }
                broker.iter().chain(loopback).chain(resolvers).collect()
            }
            SystemFiles::Linux { dns_unit, .. } => dns_unit.iter().collect(),
        };
        for file in files {
            elevation::trusted_target(&file.path)?;
            let meta = file.path.symlink_metadata()?;
            if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return Err(io::Error::other(format!(
                    "{} must be a protected root-owned file",
                    file.path.display()
                )));
            }
        }
        Ok(())
    }
}

pub(in crate::runner) fn observe_legacy(paths: &LegacyPaths, uid: u32) -> LegacyObservation {
    let state = paths.state();
    let trusted_state = paths.home.is_absolute()
        && [paths.home.join(".effigy"), state.clone()]
            .iter()
            .all(|dir| {
                dir.symlink_metadata().is_ok_and(|meta| {
                    meta.is_dir()
                        && (meta.uid() == 0 || meta.uid() == uid)
                        && meta.mode() & 0o022 == 0
                })
            });
    let receipt = trusted_state
        .then(|| {
            read_regular(state.join("setup.json"), Some(uid))
                .ok()
                .flatten()
        })
        .flatten()
        .and_then(|(file, _)| {
            let receipt: Receipt = serde_json::from_str(&file.contents).ok()?;
            (receipt.version == 1 && receipt.uid == uid).then_some((file, receipt))
        });
    let mut daemon = None;
    let pid_file = trusted_state
        .then(|| {
            read_regular(state.join("gateway.pid"), Some(uid))
                .ok()
                .flatten()
        })
        .flatten()
        .and_then(|(file, modified)| {
            let pid: u32 = file.contents.trim().parse().ok()?;
            if !(2..=i32::MAX as u32).contains(&pid) {
                return None;
            }
            daemon = verify_daemon(&file, modified, pid, uid);
            Some((file, pid))
        });

    let system = match paths.resolver {
        Resolver::Macos => {
            let resolver = paths.root.join("private/etc/resolver");
            let mut resolvers = Vec::new();
            if resolver.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                for entry in fs::read_dir(&resolver).into_iter().flatten().flatten() {
                    if let Some(file) = marked(entry.path(), RESOLVER_MARKER, None) {
                        resolvers.push(file);
                    }
                }
            }
            resolvers.sort_unstable_by(|left, right| left.path.cmp(&right.path));
            SystemFiles::Macos {
                broker: marked(
                    paths.jobs().join(format!("{}.plist", broker_label(uid))),
                    SETUP_MARKER,
                    None,
                ),
                loopback: marked(
                    paths.jobs().join(format!("{LOOPBACK_LABEL}.plist")),
                    SETUP_MARKER,
                    None,
                ),
                resolvers,
            }
        }
        Resolver::SystemdResolved => SystemFiles::Linux {
            user_unit: marked(paths.user_units.join(USER_UNIT), SETUP_MARKER, Some(uid)),
            dns_unit: marked(
                paths.root.join("etc/systemd/system").join(DNS_UNIT),
                SETUP_MARKER,
                None,
            ),
        },
    };
    LegacyObservation {
        receipt,
        pid_file,
        daemon,
        system,
    }
}

fn read_regular(
    path: PathBuf,
    owner: Option<u32>,
) -> io::Result<Option<(ManagedFile, SystemTime)>> {
    let before = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !before.is_file() {
        return Err(io::Error::other(format!(
            "not a regular legacy gateway file: {}",
            path.display()
        )));
    }
    let file = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || (meta.dev(), meta.ino()) != (before.dev(), before.ino())
        || meta.nlink() != 1
        || owner
            .is_some_and(|uid| (meta.uid() != uid && meta.uid() != 0) || meta.mode() & 0o022 != 0)
        || meta.len() > MAX_RECORD_BYTES
    {
        return Err(io::Error::other(format!(
            "untrusted legacy gateway file {}",
            path.display()
        )));
    }
    let mut contents = String::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_string(&mut contents)?;
    if contents.len() as u64 > MAX_RECORD_BYTES {
        return Err(io::Error::other(format!(
            "legacy gateway file {} grew while reading",
            path.display()
        )));
    }
    Ok(Some((ManagedFile { path, contents }, meta.modified()?)))
}

fn marked(path: PathBuf, marker: &str, owner: Option<u32>) -> Option<ManagedFile> {
    let (file, _) = read_regular(path, owner).ok()??;
    file.contents
        .lines()
        .any(|line| {
            let line = line.trim();
            let comment = line
                .strip_prefix("# ")
                .or_else(|| line.strip_prefix("<!-- ")?.strip_suffix(" -->"))
                .unwrap_or(line);
            comment == marker
                || (marker == RESOLVER_MARKER
                    && (comment == SETUP_MARKER
                        || comment.starts_with("Managed by Effigy gateway —")))
        })
        .then_some(file)
}

#[derive(Deserialize)]
struct RecordedIdentity {
    format_version: u32,
    pid: u32,
    boot_identity: String,
    start_identity: RecordedStart,
}

#[derive(Deserialize)]
#[serde(tag = "platform", rename_all = "snake_case")]
enum RecordedStart {
    Linux {
        start_ticks: u64,
    },
    Macos {
        start_seconds: u64,
        start_microseconds: u64,
    },
}

impl RecordedIdentity {
    fn matches(&self, identity: &ProcessIdentity) -> bool {
        let start = match self.start_identity {
            RecordedStart::Linux { start_ticks } => ProcessStartIdentity::LinuxTicks(start_ticks),
            RecordedStart::Macos {
                start_seconds,
                start_microseconds,
            } => ProcessStartIdentity::MacOs {
                seconds: start_seconds,
                microseconds: start_microseconds,
            },
        };
        self.format_version == 1
            && self.pid == identity.pid
            && identity.boot.compare_recorded(&self.boot_identity) == BootComparison::Same
            && start == identity.start
    }
}

fn verify_daemon(
    file: &ManagedFile,
    modified: SystemTime,
    pid: u32,
    uid: u32,
) -> Option<ProcessIdentity> {
    let identity = ident::process_identity(pid).verified()?.clone();
    if !matches!(
        ident::process_state(pid),
        Observed::Verified(ProcessState::Active | ProcessState::Stopped, _)
    ) || !legacy_process(pid, uid)
    {
        return None;
    }
    let record = read_regular(file.path.with_extension("identity"), Some(uid)).ok()?;
    // Both releases publish an identity sidecar. A PID-only record also needs
    // to postdate the process start, in addition to the exact daemon argv.
    let matches = match record {
        Some((record, _)) => serde_json::from_str::<RecordedIdentity>(&record.contents)
            .is_ok_and(|record| record.matches(&identity)),
        None => {
            ident::started_before(&identity, modified)
                && ident::process_executable(pid).is_ok_and(|path| {
                    path.file_name()
                        .is_some_and(|name| name == "effigy" || name == "effigy (deleted)")
                })
        }
    };
    (matches && ident::process_identity(pid).verified() == Some(&identity)).then_some(identity)
}

fn legacy_process(pid: u32, uid: u32) -> bool {
    ident::process_effective_uid(pid).ok() == Some(uid)
        && ident::process_arguments(pid)
            .is_ok_and(|args| matches!(args.as_slice(), [_, entry] if entry == "__gateway-run"))
}

pub(super) fn stop_daemon(identity: &ProcessIdentity, uid: u32) -> io::Result<()> {
    let pid = identity.pid;
    let signaled = effigy_kernel::custody::signal_verified_process(identity, libc::SIGTERM, || {
        legacy_process(pid, uid)
    });
    if matches!(signaled, Observed::Unknown(_)) && !process_gone(pid) {
        return Err(io::Error::other(format!(
            "could not stop legacy gateway PID {pid}: {}",
            signaled.unproven()
        )));
    }
    let deadline = Instant::now() + super::LEGACY_STOP_TIMEOUT;
    loop {
        if process_gone(pid)
            || ident::process_identity(pid)
                .verified()
                .is_some_and(|live| live != identity)
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!(
                "legacy gateway PID {pid} did not exit after SIGTERM"
            )));
        }
        std::thread::sleep(super::CONTROL_POLL);
    }
}

fn process_gone(pid: u32) -> bool {
    matches!(
        ident::process_state(pid),
        Observed::Absent(_) | Observed::Verified(ProcessState::Zombie, _)
    )
}

pub(super) fn retire_legacy(
    observation: &LegacyObservation,
    paths: &LegacyPaths,
    uid: u32,
    stop_pid: impl FnOnce(&ProcessIdentity, u32) -> io::Result<()>,
    mut elevate_step: impl FnMut(&ElevatedStep) -> Result<(), barge_gateway::Error>,
    mut run_user_systemctl: impl FnMut(&[&str]) -> io::Result<()>,
) -> Result<(), barge_gateway::Error> {
    if let Some(daemon) = &observation.daemon {
        stop_pid(daemon, uid)?;
    }
    match &observation.system {
        SystemFiles::Macos {
            broker,
            loopback,
            resolvers,
        } => {
            if let Some(file) = broker {
                retire_launch_job(
                    file,
                    &broker_label(uid),
                    &paths.helper(uid).join("effigy"),
                    &mut elevate_step,
                )?;
                if file.present()? {
                    elevate_step(&elevation::legacy_broker_cleanup(
                        &paths.helper(uid),
                        &paths.broker_socket(uid),
                    ))?;
                    elevate_step(&ElevatedStep::Remove(file.clone()))?;
                }
            }
            if let Some(file) = loopback {
                retire_launch_job(
                    file,
                    LOOPBACK_LABEL,
                    Path::new("/bin/sh"),
                    &mut elevate_step,
                )?;
                remove_system_file(file, &mut elevate_step)?;
            }
            for file in resolvers {
                remove_system_file(file, &mut elevate_step)?;
            }
        }
        SystemFiles::Linux {
            user_unit,
            dns_unit,
        } => {
            if let Some(file) = user_unit {
                if file.present()? {
                    // Warn about any remaining login activation link and continue
                    // with the content-checked removal of the unit itself.
                    if let Err(error) = run_user_systemctl(&["--root=/", "disable", USER_UNIT]) {
                        eprintln!(
                            "[gateway] disabling {USER_UNIT} failed ({error}). Its login activation link may remain"
                        );
                    }
                    elevation::remove_user_file(file)?;
                    if let Err(error) = run_user_systemctl(&["daemon-reload"]) {
                        eprintln!(
                            "[gateway] reloading the systemd user manager after removing {USER_UNIT} failed ({error})"
                        );
                    }
                }
            }
            if let Some(file) = dns_unit {
                if file.present()? {
                    elevate_step(&ElevatedStep::Run(Command::new(
                        "/usr/bin/systemctl",
                        ["disable", "--now", DNS_UNIT],
                    )))?;
                    elevate_step(&ElevatedStep::Remove(file.clone()))?;
                    elevate_step(&ElevatedStep::Run(Command::new(
                        "/usr/bin/systemctl",
                        ["daemon-reload"],
                    )))?;
                }
            }
        }
    }
    if let Some((file, pid)) = &observation.pid_file {
        if process_gone(*pid) {
            elevation::remove_user_file(file)?;
        }
    }
    Ok(())
}

fn retire_launch_job(
    file: &ManagedFile,
    label: &str,
    program: &Path,
    elevate: &mut impl FnMut(&ElevatedStep) -> Result<(), barge_gateway::Error>,
) -> Result<(), barge_gateway::Error> {
    if file.present()? {
        elevate(&elevation::legacy_bootout(label, &file.path, program))?;
    }
    Ok(())
}

fn remove_system_file(
    file: &ManagedFile,
    elevate: &mut impl FnMut(&ElevatedStep) -> Result<(), barge_gateway::Error>,
) -> Result<(), barge_gateway::Error> {
    if file.present()? {
        elevate(&ElevatedStep::Remove(file.clone()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use effigy_test_support::Fixture;
    use serde_json::json;

    use super::*;

    fn fixture_paths(root: &Path, resolver: Resolver) -> LegacyPaths {
        LegacyPaths::new(root, root, &root.join("xdg"), resolver)
    }

    fn write(path: PathBuf, contents: &str) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    fn write_receipt(paths: &LegacyPaths, uid: u32) -> PathBuf {
        write(
            paths.state().join("setup.json"),
            &json!({"version": 1, "uid": uid, "suffixes": ["cumberland.co.uk", "test"]})
                .to_string(),
        )
    }

    #[test]
    fn macos_retirement_only_removes_marked_legacy_files() {
        let root = Fixture::new("gateway-legacy-").unwrap();
        let paths = fixture_paths(root.path(), Resolver::Macos);
        let uid = nix::unistd::Uid::effective().as_raw();
        let receipt = write_receipt(&paths, uid);
        let broker = write(
            paths.jobs().join(format!("{}.plist", broker_label(uid))),
            &format!("<!-- {SETUP_MARKER} -->"),
        );
        let loopback = write(
            paths.jobs().join(format!("{LOOPBACK_LABEL}.plist")),
            SETUP_MARKER,
        );
        let resolver_dir = root.path().join("private/etc/resolver");
        let resolver = write(
            resolver_dir.join("cumberland.co.uk"),
            "# Managed by Effigy gateway setup v1\nnameserver 127.0.0.1\nport 15353\n",
        );
        let older_resolver = write(
            resolver_dir.join("test"),
            "# Managed by Effigy gateway — do not edit manually.\nnameserver 127.0.0.1\n",
        );
        let foreign = write(resolver_dir.join("custom"), "nameserver 1.1.1.1\n");
        let marked_elsewhere = write(
            root.path().join("elsewhere"),
            "# Managed by Effigy gateway\n",
        );
        let symlinked = resolver_dir.join("linked");
        symlink(&marked_elsewhere, &symlinked).unwrap();
        let database = write(root.path().join(".effigy/state/machine.db"), "database");
        let certificate = write(paths.state().join("certs/cert.pem"), "certificate");
        let ca = write(root.path().join(".local/share/mkcert/rootCA.pem"), "CA");

        let observation = observe_legacy(&paths, uid);
        assert!(observation.is_present());
        assert_eq!(observation.suffixes(), ["cumberland.co.uk", "test"]);
        let mut commands = Vec::new();
        let mut removed = Vec::new();
        retire_legacy(
            &observation,
            &paths,
            uid,
            |_, _| panic!("there is no daemon"),
            |step| {
                match step {
                    ElevatedStep::Run(command) => commands.push(command.args.clone()),
                    ElevatedStep::Remove(file) => {
                        assert!(file.present()?);
                        fs::remove_file(&file.path)?;
                        removed.push(file.path.clone());
                    }
                    ElevatedStep::Create(_) => panic!("legacy teardown cannot create system files"),
                }
                Ok(())
            },
            |_| panic!("macOS must not use systemctl"),
        )
        .unwrap();
        assert_eq!(removed, [broker, loopback, resolver, older_resolver]);
        assert_eq!(commands.len(), 3);
        assert_eq!(commands[0][4], format!("system/{}", broker_label(uid)));
        assert_eq!(commands[1][4], paths.helper(uid).display().to_string());
        assert_eq!(
            commands[1][5],
            paths.broker_socket(uid).display().to_string()
        );
        assert_eq!(commands[2][4], format!("system/{LOOPBACK_LABEL}"));
        observation.remove_receipt().unwrap();
        assert!(!receipt.exists());
        for path in [
            foreign,
            marked_elsewhere,
            symlinked,
            database,
            certificate,
            ca,
        ] {
            assert!(path.exists(), "preserved {}", path.display());
        }
        assert!(!observe_legacy(&paths, uid).is_present());
    }

    #[test]
    fn linux_retirement_disables_marked_units_and_preserves_a_foreign_replacement() {
        let root = Fixture::new("gateway-legacy-").unwrap();
        let paths = fixture_paths(root.path(), Resolver::SystemdResolved);
        let uid = nix::unistd::Uid::effective().as_raw();
        let unit = write(
            paths.user_units.join(USER_UNIT),
            &format!("# {SETUP_MARKER}\n"),
        );
        let dns = write(
            root.path().join("etc/systemd/system").join(DNS_UNIT),
            SETUP_MARKER,
        );
        let observation = observe_legacy(&paths, uid);
        let mut system = Vec::new();
        let mut user = Vec::new();
        retire_legacy(
            &observation,
            &paths,
            uid,
            |_, _| panic!("there is no daemon"),
            |step| {
                match step {
                    ElevatedStep::Run(command) => system.push(command.args.clone()),
                    ElevatedStep::Remove(file) => fs::remove_file(&file.path)?,
                    ElevatedStep::Create(_) => panic!("legacy teardown cannot create system files"),
                }
                Ok(())
            },
            |args| {
                user.push(args.join(" "));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            user,
            [
                format!("--root=/ disable {USER_UNIT}"),
                "daemon-reload".to_owned()
            ]
        );
        assert_eq!(
            system,
            [vec!["disable", "--now", DNS_UNIT], vec!["daemon-reload"]]
        );
        assert!(!unit.exists());
        assert!(!dns.exists());
        assert!(!observe_legacy(&paths, uid).is_present());

        write(dns.clone(), SETUP_MARKER);
        let observation = observe_legacy(&paths, uid);
        fs::write(&dns, "foreign replacement").unwrap();
        assert!(retire_legacy(
            &observation,
            &paths,
            uid,
            |_, _| panic!("there is no daemon"),
            |_| panic!("a changed file cannot authorize systemctl"),
            |_| panic!("there is no user unit"),
        )
        .is_err());
        assert_eq!(fs::read_to_string(dns).unwrap(), "foreign replacement");
    }

    #[test]
    fn a_pid_file_alone_cannot_authorize_signaling_an_unrelated_process() {
        let root = Fixture::new("gateway-legacy-").unwrap();
        let paths = fixture_paths(root.path(), Resolver::Macos);
        let uid = nix::unistd::Uid::effective().as_raw();
        let pid = write(
            paths.state().join("gateway.pid"),
            &std::process::id().to_string(),
        );
        let observation = observe_legacy(&paths, uid);
        assert!(!observation.is_present());
        retire_legacy(
            &observation,
            &paths,
            uid,
            |_, _| panic!("an unrelated process must never be signaled"),
            |_| panic!("no system artifacts"),
            |_| panic!("no user unit"),
        )
        .unwrap();
        assert!(pid.exists());
    }

    #[test]
    fn linux_retirement_removes_the_marked_unit_when_user_systemctl_fails() {
        let root = Fixture::new("gateway-legacy-").unwrap();
        let paths = fixture_paths(root.path(), Resolver::SystemdResolved);
        let uid = nix::unistd::Uid::effective().as_raw();
        let unit = write(
            paths.user_units.join(USER_UNIT),
            &format!("# {SETUP_MARKER}\n"),
        );
        let activation = paths
            .user_units
            .join("default.target.wants")
            .join(USER_UNIT);
        fs::create_dir(activation.parent().unwrap()).unwrap();
        symlink(&unit, &activation).unwrap();
        let observation = observe_legacy(&paths, uid);
        let mut user = Vec::new();
        retire_legacy(
            &observation,
            &paths,
            uid,
            |_, _| panic!("there is no daemon"),
            |_| panic!("there is no system unit"),
            |args| {
                user.push(args.join(" "));
                match args {
                    ["--root=/", "disable", USER_UNIT] => {
                        assert!(unit.exists(), "disable is attempted before removal");
                    }
                    ["daemon-reload"] => {
                        assert!(!unit.exists(), "the unit is removed before reload");
                    }
                    _ => panic!("unexpected user manager command: {args:?}"),
                }
                Err(io::Error::from(io::ErrorKind::ConnectionRefused))
            },
        )
        .unwrap();
        assert_eq!(
            user,
            [
                format!("--root=/ disable {USER_UNIT}"),
                "daemon-reload".to_owned()
            ]
        );
        assert_eq!(fs::read_link(activation).unwrap(), unit);
        assert!(!observe_legacy(&paths, uid).is_present());
    }

    #[test]
    fn setup_inherits_custom_suffixes_and_remove_without_current_receipt_retires_legacy() {
        let root = Fixture::new("gateway-legacy-").unwrap();
        let paths = fixture_paths(root.path(), Resolver::Macos);
        let uid = nix::unistd::Uid::effective().as_raw();
        let receipt = write_receipt(&paths, uid);
        let stale_pid = write(paths.state().join("gateway.pid"), &i32::MAX.to_string());
        let observation = observe_legacy(&paths, uid);
        let suffixes = super::super::setup::setup_suffixes(
            None,
            &["new.example".to_owned(), "test".to_owned()],
            observation.suffixes(),
        )
        .unwrap();
        assert_eq!(suffixes, ["cumberland.co.uk", "new.example", "test"]);
        let plan =
            super::super::setup::resolver_plan(root.path(), Resolver::Macos, &suffixes, false)
                .unwrap();
        assert!(plan
            .files()
            .iter()
            .any(|file| file.path.ends_with("cumberland.co.uk")));

        let retired = super::super::setup::remove_without_current(&observation, &[], false, || {
            retire_legacy(
                &observation,
                &paths,
                uid,
                |_, _| panic!("there is no daemon"),
                |_| panic!("no system artifacts"),
                |_| panic!("no user unit"),
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(
            retired,
            "Removed legacy Effigy gateway setup for cumberland.co.uk, test"
        );
        assert!(!receipt.exists());
        assert!(!stale_pid.exists());
    }
}
