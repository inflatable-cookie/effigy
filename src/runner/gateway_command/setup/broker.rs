use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use barge_gateway::bind_broker::{launch_daemon, LABEL, PLIST_PATH};
use barge_gateway::setup::{Command, ElevatedStep, ManagedFile};
use sha2::{Digest, Sha256};

use crate::runner::gateway_client::paths::EffigySetup;

use super::elevation;

const LAUNCHCTL: &str = "/bin/launchctl";
const PAYLOAD: &str = "/Library/PrivilegedHelperTools/dev.effigy.barge-gateway";

pub(super) struct Plan {
    plist: ManagedFile,
    present: bool,
    loaded: bool,
    payload: bool,
    source: Option<tempfile::NamedTempFile>,
    pub(super) digest: String,
}

impl Plan {
    pub(super) fn new(
        current: Option<&EffigySetup>,
        uid: u32,
        remove: bool,
    ) -> Result<Self, barge_gateway::Error> {
        let payload = elevation::trusted_target(Path::new(PAYLOAD))?;
        let plist = ManagedFile {
            path: elevation::trusted_target(Path::new(PLIST_PATH))?,
            contents: launch_daemon(&payload, uid, nix::unistd::Gid::effective().as_raw())?,
        };
        let present = plist.present()?;
        let loaded =
            elevation::command_status(Path::new(LAUNCHCTL), ["print", &job()], false)?.success();
        if (current.is_none() && present) || (loaded && !present) {
            return Err(io::Error::other(format!(
                "launchd broker {LABEL} belongs to another installation"
            ))
            .into());
        }
        let installed = installed_digest(&payload)?;
        if let Some(installed) = &installed {
            if current.is_none_or(|setup| setup.broker_digest != *installed) {
                return Err(io::Error::other(format!(
                    "unexpected broker executable at {}",
                    payload.display()
                ))
                .into());
            }
        }
        let (source, digest) = if installed.is_none() && !remove {
            let mut source = tempfile::NamedTempFile::new()?;
            io::copy(&mut File::open(std::env::current_exe()?)?, &mut source)?;
            let digest = digest(source.reopen()?)?;
            if current.is_some_and(|setup| !setup.pending && setup.broker_digest != digest) {
                return Err(io::Error::other(
                    "the receipt names a different broker executable; remove the gateway setup before installing this build",
                ).into());
            }
            (Some(source), digest)
        } else {
            (None, installed.clone().unwrap_or_default())
        };
        Ok(Self {
            plist,
            present,
            loaded,
            payload: installed.is_some(),
            source,
            digest,
        })
    }

    pub(super) fn apply(
        &self,
        remove: bool,
        mut elevate: impl FnMut(&ElevatedStep) -> Result<(), barge_gateway::Error>,
        install_payload: impl FnOnce(&Path, &Path) -> io::Result<()>,
    ) -> Result<(), barge_gateway::Error> {
        if remove {
            if self.loaded && self.plist.present()? {
                elevate(&ElevatedStep::Run(Command::new(
                    LAUNCHCTL,
                    ["bootout", &job()],
                )))?;
            }
            if self.present && self.plist.present()? {
                elevate(&ElevatedStep::Remove(self.plist.clone()))?;
            }
            if self.payload {
                let target = Path::new(PAYLOAD);
                match installed_digest(target)? {
                    Some(digest) if digest == self.digest => {
                        elevate(&ElevatedStep::Run(Command::new("/bin/rm", [PAYLOAD])))?;
                    }
                    Some(_) => {
                        return Err(io::Error::other(format!(
                            "broker executable changed at {PAYLOAD}"
                        ))
                        .into());
                    }
                    None => {}
                }
            }
        } else {
            if let Some(source) = &self.source {
                install_payload(source.path(), Path::new(PAYLOAD))?;
            }
            if !self.plist.present()? {
                elevate(&ElevatedStep::Create(self.plist.clone()))?;
            }
            if self.plist.present()? && !self.loaded {
                elevate(&ElevatedStep::Run(Command::new(
                    LAUNCHCTL,
                    ["bootstrap", "system", PLIST_PATH],
                )))?;
            }
        }
        if self.plist.present()? == remove {
            return Err(io::Error::other(format!(
                "launchd broker {LABEL} did not reach the requested file state"
            ))
            .into());
        }
        Ok(())
    }
}

fn job() -> String {
    format!("system/{LABEL}")
}

fn installed_digest(path: &Path) -> io::Result<Option<String>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != 0 || meta.nlink() != 1 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(format!(
            "{} is not a protected root-owned executable",
            path.display()
        )));
    }
    digest(file).map(Some)
}

fn digest(mut file: File) -> io::Result<String> {
    let mut digest = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use effigy_test_support::Fixture;

    use super::*;

    #[test]
    fn broker_payload_and_launch_steps_use_injected_elevation() {
        let root = Fixture::new("gateway-broker-").unwrap();
        let source = tempfile::NamedTempFile::new_in(root.path()).unwrap();
        let plan = Plan {
            plist: ManagedFile {
                path: root.path().join("broker.plist"),
                contents: "fixture plist".to_owned(),
            },
            present: false,
            loaded: false,
            payload: false,
            source: Some(source),
            digest: String::new(),
        };
        let payload_staged = Cell::new(false);
        let launched = Cell::new(false);
        plan.apply(
            false,
            |step| {
                assert!(payload_staged.get());
                match step {
                    ElevatedStep::Create(file) => std::fs::write(&file.path, &file.contents)?,
                    ElevatedStep::Run(command) => {
                        assert!(plan.plist.present()?);
                        assert_eq!(command.args, ["bootstrap", "system", PLIST_PATH]);
                        launched.set(true);
                    }
                    ElevatedStep::Remove(_) => panic!("install must leave existing files alone"),
                }
                Ok(())
            },
            |source, target| {
                assert!(source.starts_with(root.path()));
                assert_eq!(target, Path::new(PAYLOAD));
                payload_staged.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert!(launched.get());
    }
}
