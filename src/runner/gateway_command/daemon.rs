use std::io;
use std::os::unix::fs::DirBuilderExt;
#[cfg(not(test))]
use std::os::unix::process::CommandExt;
use std::process::Child;
#[cfg(not(test))]
use std::process::{Command, Stdio};
use std::time::Duration;

use barge_gateway::Paths;
use effigy_cli::{GatewayPrivateArgs, InternalGatewayArgs};
use tokio::signal::unix::{signal, SignalKind};

use crate::runner::error::RunnerError;
use crate::runner::gateway_client::{
    paths::{host_config, HostOptions},
    runtime, serve_host, GatewayClientError,
};

use super::GatewayLocation;

#[cfg(not(test))]
const ENTRY: &str = "__gateway-run";

pub fn run_internal_gateway(args: InternalGatewayArgs) -> Result<String, RunnerError> {
    let location = GatewayLocation::resolve(args.private.as_ref())?;
    super::refuse_fixture_mutation(location.is_private())?;
    let runtime = runtime()?;
    runtime.block_on(async {
        let mut config = host_config(
            location.paths,
            location.private_root.as_deref(),
            HostOptions {
                idle_grace: args.idle_grace_secs.map(Duration::from_secs),
            },
        )?;
        if let Some(private) = args.private {
            config.dns_bind = private.dns_addr.unwrap_or(config.dns_bind);
            config.http_bind = private.proxy_addr.unwrap_or(config.http_bind);
            config.https_bind = private.https_addr.unwrap_or(config.https_bind);
        }
        let mut terminate = signal(SignalKind::terminate()).map_err(RunnerError::Cwd)?;
        let mut interrupt = signal(SignalKind::interrupt()).map_err(RunnerError::Cwd)?;
        serve_host(config, Some(location.home), args.replace, async {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = interrupt.recv() => {}
            }
        })
        .await?;
        Ok(String::new())
    })
}

pub(super) fn prepare_state(paths: &Paths) -> io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&paths.state)?;
    super::super::gateway_client::paths::validate_private_root(&paths.state)
        .map_err(io::Error::other)
}

pub(super) fn spawn_detached_host(
    location: &GatewayLocation,
    private: Option<&GatewayPrivateArgs>,
    replace: bool,
) -> Result<Child, GatewayClientError> {
    #[cfg(test)]
    return {
        let _ = (location, private, replace);
        Err(GatewayClientError::new(
            "launch the Effigy gateway host",
            "the test harness requires a private in-process host",
        ))
    };

    #[cfg(not(test))]
    let spawn = || -> io::Result<Child> {
        prepare_state(&location.paths)?;
        let uid = nix::unistd::Uid::effective().as_raw();
        let log = effigy_kernel::fs::open_gateway_log_append(
            &location.paths.state,
            super::STDERR_LOG,
            Some(uid),
            Some(uid),
            false,
        )?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg(ENTRY)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        if replace {
            command.arg("--replace");
        }
        if let Some(root) = &location.private_root {
            command.arg("--private-state-root").arg(root);
        }
        if let Some(private) = private {
            for (flag, address) in [
                ("--dns-addr", private.dns_addr),
                ("--proxy-addr", private.proxy_addr),
                ("--https-addr", private.https_addr),
            ] {
                if let Some(address) = address {
                    command.arg(flag).arg(address.to_string());
                }
            }
        }
        // SAFETY: setsid is async-signal-safe and the closure runs in the child.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        command.spawn()
    };
    #[cfg(not(test))]
    spawn().map_err(|error| GatewayClientError::new("launch the Effigy gateway host", error))
}
