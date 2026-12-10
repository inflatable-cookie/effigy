use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use barge_gateway::setup::{Command as SetupCommand, ElevatedStep, ManagedFile};

pub(super) fn apply(step: &ElevatedStep) -> Result<(), barge_gateway::Error> {
    match step {
        ElevatedStep::Run(command) => elevated(&command.program, command.args.iter()),
        ElevatedStep::Create(file) => {
            let mut staged = tempfile::NamedTempFile::new()?;
            staged.write_all(file.contents.as_bytes())?;
            install_file(staged.path(), &file.path, "0644")
        }
        ElevatedStep::Remove(file) => remove_file(file, &trusted_target(&file.path)?, true),
    }?;
    Ok(())
}

pub(super) fn remove_user_file(file: &ManagedFile) -> Result<(), barge_gateway::Error> {
    if file.present()? {
        remove_file(file, &file.path, false)?;
    }
    Ok(())
}

fn remove_file(file: &ManagedFile, target: &Path, elevate: bool) -> io::Result<()> {
    let mut staged = tempfile::NamedTempFile::new()?;
    staged.write_all(file.contents.as_bytes())?;
    let args = [
        OsStr::new("-eu"),
        OsStr::new("-c"),
        OsStr::new("[ -f \"$2\" ] && [ ! -L \"$2\" ] && /usr/bin/cmp -s \"$1\" \"$2\" && /bin/rm -- \"$2\""),
        OsStr::new("gateway-remove"),
        staged.path().as_os_str(),
        target.as_os_str(),
    ];
    let result = if elevate {
        elevated(Path::new("/bin/sh"), args)
    } else {
        command_status(Path::new("/bin/sh"), args, false).and_then(|status| {
            if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!("removal failed ({status})")))
            }
        })
    };
    result.map_err(|error| io::Error::other(format!("remove {}: {error}", target.display())))
}

pub(super) fn run_user_systemctl(args: &[&str]) -> io::Result<()> {
    let status = command_status(
        Path::new("/usr/bin/systemctl"),
        std::iter::once(&"--user").chain(args),
        false,
    )?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "systemctl --user {} failed ({status})",
            args.join(" ")
        )))
    }
}

pub(super) fn legacy_bootout(label: &str, plist: &Path, program: &Path) -> ElevatedStep {
    const BOOTOUT: &str = r#"
        status=0
        job=$(/bin/launchctl print "$1") || status=$?
        case $status in 3|113) exit 0;; 0) ;; *) exit "$status";; esac
        job=$(printf '%s\n' "$job" | /usr/bin/sed 's/^[[:space:]]*//')
        printf '%s\n' "$job" | /usr/bin/grep -Fxq "path = $2"
        printf '%s\n' "$job" | /usr/bin/grep -Fxq "program = $3"
        /bin/launchctl bootout "$1" || {
            status=$?
            case $status in 3|113) exit 0;; *) exit "$status";; esac
        }
    "#;
    ElevatedStep::Run(SetupCommand::new(
        "/bin/sh",
        [
            "-eu".into(),
            "-c".into(),
            BOOTOUT.into(),
            "gateway-legacy-bootout".into(),
            format!("system/{label}"),
            plist.display().to_string(),
            program.display().to_string(),
        ],
    ))
}

pub(super) fn legacy_broker_cleanup(helper: &Path, socket: &Path) -> ElevatedStep {
    // The old helper directory is mode 0700 and its identity records the
    // installed executable's digest. Verify both inside the elevated step.
    const CLEANUP: &str = r#"
        if [ -d "$1" ] && [ ! -L "$1" ] && [ -f "$1/identity" ] && [ ! -L "$1/identity" ] &&
            [ "$(/usr/bin/stat -f '%u:%Lp' "$1")" = 0:700 ]; then
            {
                IFS= read -r marker
                IFS= read -r digest
            } < "$1/identity"
            if [ "$marker" = 'Managed by Effigy gateway setup v1' ]; then
                if [ -f "$1/effigy" ] && [ ! -L "$1/effigy" ]; then
                    actual=$(/usr/bin/shasum -a 256 < "$1/effigy")
                    if [ "${actual%% *}" = "$digest" ]; then
                        /bin/rm "$1/effigy"
                    fi
                fi
                if [ ! -e "$1/effigy" ] && [ ! -L "$1/effigy" ]; then
                    /bin/rm "$1/identity"
                fi
            fi
        fi
        if [ -d "$1" ] && [ ! -L "$1" ] && [ -z "$(/bin/ls -A "$1")" ]; then
            /bin/rmdir "$1"
        fi
        if [ -S "$2" ] && [ ! -L "$2" ]; then
            /bin/rm "$2"
        fi
    "#;
    ElevatedStep::Run(SetupCommand::new(
        "/bin/sh",
        [
            "-eu",
            "-c",
            CLEANUP,
            "gateway-legacy-broker",
            &helper.display().to_string(),
            &socket.display().to_string(),
        ],
    ))
}

#[cfg(target_os = "macos")]
pub(super) fn install_executable(source: &Path, target: &Path) -> io::Result<()> {
    install_file(source, target, "0755")
}

/// Stage the final mode in a privileged directory. The hard link publishes
/// the finished file and fails if another installer has claimed its name.
fn install_file(source: &Path, target: &Path, mode: &str) -> io::Result<()> {
    let target = trusted_target(target)?;
    const INSTALL: &str = r#"
        umask 022
        dir=${2%/*}
        /bin/mkdir -p "$dir"
        stage=$(/usr/bin/mktemp "$dir/.gateway.XXXXXXXX")
        trap '/bin/rm -f "$stage"' EXIT
        /usr/bin/install -m "$3" "$1" "$stage"
        [ ! -e "$2" ] && [ ! -L "$2" ]
        /bin/ln "$stage" "$2"
    "#;
    elevated(
        Path::new("/bin/sh"),
        [
            OsStr::new("-eu"),
            OsStr::new("-c"),
            OsStr::new(INSTALL),
            OsStr::new("gateway-install"),
            source.as_os_str(),
            target.as_os_str(),
            OsStr::new(mode),
        ],
    )
}

pub(super) fn trusted_target(path: &Path) -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let path = {
        let path = match path.strip_prefix("/etc") {
            Ok(suffix) => Path::new("/private/etc").join(suffix),
            Err(_) => path.to_owned(),
        };
        match path.strip_prefix("/var/run") {
            Ok(suffix) => Path::new("/private/var/run").join(suffix),
            Err(_) => path,
        }
    };
    #[cfg(not(target_os = "macos"))]
    let path = path.to_owned();
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing setup directory"))?;
    for directory in parent.ancestors() {
        match directory.symlink_metadata() {
            Ok(meta)
                if meta.is_dir()
                    && is_trusted_directory(directory, meta.uid(), meta.gid(), meta.mode()) => {}
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "{} must be a protected root-owned directory",
                    directory.display()
                )))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(path)
}

fn is_trusted_directory(directory: &Path, uid: u32, gid: u32, mode: u32) -> bool {
    // `directory` only feeds the macOS-only exception below; keep it live on
    // every target so the Linux lint gate sees no unused parameter.
    let _ = directory;
    if uid != 0 || mode & 0o002 != 0 {
        return false;
    }
    if mode & 0o020 == 0 || gid == 0 {
        return true;
    }
    #[cfg(target_os = "macos")]
    if gid == 1 && directory == Path::new("/private/var/run") {
        return true;
    }
    false
}

pub(super) fn elevated(
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> io::Result<()> {
    let _terminal = effigy_ui::steps::suspend_terminal();
    let status = command_status(program, args, true)?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "administrator command {} failed ({status})",
            program.display(),
        )))
    }
}

pub(super) fn command_status(
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    elevate: bool,
) -> io::Result<ExitStatus> {
    let mut command = Command::new(if elevate {
        Path::new("/usr/bin/sudo")
    } else {
        program
    });
    if elevate {
        command.arg("--").arg(program);
    } else {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }
    command.args(args).spawn()?.wait()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_directory_predicate_keeps_the_strict_rule() {
        let strict = Path::new("/Library/LaunchDaemons");
        assert!(is_trusted_directory(strict, 0, 0, 0o755));
        assert!(is_trusted_directory(strict, 0, 0, 0o775));
        assert!(!is_trusted_directory(strict, 0, 1, 0o775));
        assert!(!is_trusted_directory(strict, 0, 0, 0o777));
        assert!(!is_trusted_directory(strict, 501, 0, 0o755));
        assert!(!is_trusted_directory(strict, 0, 20, 0o775));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn trusted_directory_predicate_rejects_the_macos_exception_shape() {
        // The `gid == 1` allowance is macOS-only: elsewhere the strict rule
        // applies to `/private/var/run` like any other directory.
        let system_run = Path::new("/private/var/run");
        assert!(!is_trusted_directory(system_run, 0, 1, 0o775));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn trusted_directory_predicate_accepts_the_system_var_run() {
        let system_run = Path::new("/private/var/run");
        assert!(is_trusted_directory(system_run, 0, 1, 0o775));
        assert!(!is_trusted_directory(system_run, 0, 1, 0o777));
        assert!(!is_trusted_directory(system_run, 501, 1, 0o775));
        assert!(!is_trusted_directory(system_run, 0, 20, 0o775));
        let elsewhere = Path::new("/Library/LaunchDaemons");
        assert!(!is_trusted_directory(elsewhere, 0, 1, 0o775));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn trusted_target_accepts_the_real_system_var_run_socket() {
        let socket = Path::new("/private/var/run/dev.effigy.gateway.bind-broker.501.sock");
        assert_eq!(trusted_target(socket).unwrap(), socket.to_path_buf());
        let aliased = Path::new("/var/run/dev.effigy.gateway.bind-broker.501.sock");
        assert_eq!(trusted_target(aliased).unwrap(), socket.to_path_buf());
    }
}
