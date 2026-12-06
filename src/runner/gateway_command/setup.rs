use std::io;
use std::path::Path;

use barge_gateway::setup::{
    normalize_suffixes, Resolver, ResolverAction, ResolverPlan, DEFAULT_SUFFIX, DNS_PORT,
};
use barge_gateway::CertificateIssuer;
use nix::fcntl::{Flock, FlockArg};
use serde_json::json;

use crate::runner::error::RunnerError;
use crate::runner::gateway_client::{
    paths::{
        gateway_issuer, private_issuer, read_effigy_setup, EffigySetup, EFFIGY_SETUP_RECEIPT,
        INSTALLATION_RECEIPT,
    },
    runtime, GatewayClientError,
};

use super::{daemon, elevation, GatewayLocation};

#[cfg(target_os = "macos")]
mod broker;

#[cfg(target_os = "macos")]
const RESOLVER: Resolver = Resolver::Macos;
#[cfg(target_os = "linux")]
const RESOLVER: Resolver = Resolver::SystemdResolved;

pub(super) fn run(
    suffixes: &[String],
    remove: bool,
    output_json: bool,
) -> Result<String, RunnerError> {
    super::refuse_fixture_mutation(false)?;
    let location = GatewayLocation::resolve(None)?;
    if location.is_private() || nix::unistd::Uid::effective().is_root() {
        return Err(RunnerError::task_invocation(
            "run gateway setup as the host user with no private gateway root; setup asks for administrator access when required",
        ));
    }
    let state = &location.paths.state;
    let bail = |error: &dyn std::fmt::Display| {
        GatewayClientError::new("set up the machine gateway", error)
    };
    daemon::prepare_state(&location.paths).map_err(|error| bail(&error))?;
    let uid = nix::unistd::Uid::effective().as_raw();
    let lock = effigy_kernel::fs::open_gateway_log_append(
        state,
        "effigy-setup.lock",
        Some(uid),
        Some(uid),
        false,
    )
    .map_err(|error| bail(&error))?;
    let _setup = Flock::lock(lock, FlockArg::LockExclusiveNonblock)
        .map_err(|(_, error)| bail(&format!("another Effigy setup is in progress ({error})")))?;
    match state.join(INSTALLATION_RECEIPT).symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(bail(&error).into()),
        Ok(_) => return Err(bail(&"Barge manages this gateway installation; use `barge gateway install` to manage its system setup").into()),
    }
    let current = read_effigy_setup(state)?;
    if remove && current.is_none() {
        return Ok(render_setup(suffixes, remove, output_json));
    }
    let suffixes = if suffixes.is_empty() {
        current.as_ref().map_or_else(
            || vec![DEFAULT_SUFFIX.to_owned()],
            |setup| setup.suffixes.clone(),
        )
    } else {
        let mut names = suffixes.to_vec();
        names.push(DEFAULT_SUFFIX.to_owned());
        normalize_suffixes(&names).map_err(|error| bail(&error))?
    };
    if current
        .as_ref()
        .is_some_and(|setup| setup.suffixes != suffixes)
    {
        return Err(
            bail(&"configured suffixes differ; run `effigy gateway setup --remove` first").into(),
        );
    }
    let plan =
        resolver_plan(Path::new("/"), RESOLVER, &suffixes, remove).map_err(|error| bail(&error))?;
    for file in plan.files() {
        elevation::trusted_target(&file.path).map_err(|error| bail(&error))?;
        if current.is_none() && file.present().map_err(|error| bail(&error))? {
            return Err(bail(&format!(
                "{} belongs to an existing gateway installation",
                file.path.display()
            ))
            .into());
        }
    }
    #[cfg(target_os = "macos")]
    let broker = broker::Plan::new(current.as_ref(), uid, remove).map_err(|error| bail(&error))?;

    if remove {
        runtime()?.block_on(super::down(&location, false))?;
        #[cfg(target_os = "macos")]
        broker
            .apply(remove, elevation::apply, elevation::install_executable)
            .map_err(|error| bail(&error))?;
        plan.apply(elevation::apply).map_err(|error| bail(&error))?;
        if state.join("ca/rootCA.pem").is_file() {
            set_trust(&location, false)?;
        }
        save_receipt(state, None)?;
    } else {
        let pending = current
            .as_ref()
            .is_none_or(|setup| setup.pending)
            .then(|| EffigySetup {
                pending: true,
                suffixes: suffixes.clone(),
                #[cfg(target_os = "macos")]
                broker_digest: broker.digest.clone(),
            });
        install(state, pending, || {
            set_trust(&location, true)?;
            plan.apply(elevation::apply).map_err(|error| bail(&error))?;
            #[cfg(target_os = "macos")]
            broker
                .apply(remove, elevation::apply, elevation::install_executable)
                .map_err(|error| bail(&error))?;
            Ok(())
        })?;
    }
    Ok(render_setup(&suffixes, remove, output_json))
}

pub(super) fn resolver_plan(
    root: &Path,
    resolver: Resolver,
    suffixes: &[String],
    remove: bool,
) -> Result<ResolverPlan, barge_gateway::Error> {
    ResolverPlan::new(
        root,
        resolver,
        suffixes,
        DNS_PORT,
        if remove {
            ResolverAction::Remove
        } else {
            ResolverAction::Install
        },
    )
}

pub(super) fn install(
    state: &Path,
    mut pending: Option<EffigySetup>,
    apply: impl FnOnce() -> Result<(), RunnerError>,
) -> Result<(), RunnerError> {
    if let Some(setup) = pending.as_ref() {
        save_receipt(state, Some(setup))?;
    }
    apply()?;
    if let Some(setup) = pending.as_mut() {
        setup.pending = false;
        save_receipt(state, Some(setup))?;
    }
    Ok(())
}

fn save_receipt(state: &Path, setup: Option<&EffigySetup>) -> Result<(), RunnerError> {
    let write = || -> io::Result<()> {
        let file = tempfile::NamedTempFile::new_in(state)?;
        serde_json::to_writer(file.as_file(), &setup)?;
        file.persist(state.join(EFFIGY_SETUP_RECEIPT))?;
        Ok(())
    };
    write().map_err(|error| {
        GatewayClientError::new("write the Effigy gateway setup receipt", error).into()
    })
}

fn set_trust(location: &GatewayLocation, install: bool) -> Result<(), RunnerError> {
    let _terminal = effigy_ui::steps::suspend_terminal();
    gateway_issuer(&location.paths.state)?
        .set_trust(install)
        .map_err(|error| {
            GatewayClientError::new(
                if install {
                    "trust the gateway CA with mkcert -install"
                } else {
                    "remove gateway CA trust with mkcert -uninstall"
                },
                error,
            )
        })?;
    Ok(())
}

pub(super) fn setup_tls(
    location: &GatewayLocation,
    output_json: bool,
) -> Result<String, RunnerError> {
    if location.is_private() {
        let ca_file = location.paths.state.join("ca/rootCA.pem");
        private_issuer(&location.paths.state)?
            .issue("localhost")
            .map_err(|error| {
                GatewayClientError::new("prepare the private gateway CA with mkcert", error)
            })?;
        return Ok(if output_json {
            json!({
                "schema": "effigy.gateway.command.v1",
                "command": "setup-tls",
                "status": "prepared",
                "private": true,
                "client_trust": "explicit_fixture_ca",
                "client_ca_file": ca_file,
            })
            .to_string()
        } else {
            format!("Private gateway CA available at {}", ca_file.display())
        });
    }
    if nix::unistd::Uid::effective().is_root() {
        return Err(RunnerError::task_invocation(
            "run gateway setup-tls as the host user",
        ));
    }
    daemon::prepare_state(&location.paths).map_err(RunnerError::Cwd)?;
    set_trust(location, true)?;
    Ok(if output_json {
        json!({"schema": "effigy.gateway.command.v1", "command": "setup-tls", "status": "trusted"})
            .to_string()
    } else {
        "Gateway CA trusted".to_owned()
    })
}

fn render_setup(suffixes: &[String], remove: bool, output_json: bool) -> String {
    let status = if remove { "removed" } else { "installed" };
    if output_json {
        json!({
            "schema": "effigy.gateway.command.v1",
            "command": "setup",
            "status": status,
            "suffixes": suffixes,
        })
        .to_string()
    } else if suffixes.is_empty() {
        "No Effigy gateway setup to remove".to_owned()
    } else {
        format!("Gateway setup {status} for {}", suffixes.join(", "))
    }
}
