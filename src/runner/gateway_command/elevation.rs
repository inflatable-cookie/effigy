use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};

use barge_gateway::setup::ElevatedStep;

pub(super) fn apply(step: &ElevatedStep) -> Result<(), barge_gateway::Error> {
    match step {
        ElevatedStep::Run(command) => elevated(&command.program, command.args.iter()),
        ElevatedStep::Create(file) => {
            let mut staged = tempfile::NamedTempFile::new()?;
            staged.write_all(file.contents.as_bytes())?;
            install_file(staged.path(), &file.path, "0644")
        }
        ElevatedStep::Remove(file) => {
            let mut staged = tempfile::NamedTempFile::new()?;
            staged.write_all(file.contents.as_bytes())?;
            let target = trusted_target(&file.path)?;
            elevated(
                Path::new("/bin/sh"),
                [
                    OsStr::new("-eu"),
                    OsStr::new("-c"),
                    OsStr::new("[ -f \"$2\" ] && [ ! -L \"$2\" ] && /usr/bin/cmp -s \"$1\" \"$2\" && /bin/rm \"$2\""),
                    OsStr::new("effigy-gateway-remove"),
                    staged.path().as_os_str(),
                    target.as_os_str(),
                ],
            )
        }
    }?;
    Ok(())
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
        stage=$(/usr/bin/mktemp "$dir/.effigy-gateway.XXXXXXXX")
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
            OsStr::new("effigy-gateway-install"),
            source.as_os_str(),
            target.as_os_str(),
            OsStr::new(mode),
        ],
    )
}

pub(super) fn trusted_target(path: &Path) -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    let path = match path.strip_prefix("/etc") {
        Ok(suffix) => Path::new("/private/etc").join(suffix),
        Err(_) => path.to_owned(),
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
                    && meta.uid() == 0
                    && meta.mode() & 0o002 == 0
                    && (meta.mode() & 0o020 == 0 || meta.gid() == 0) => {}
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
