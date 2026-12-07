use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use barge_gateway::setup::{
    normalize_suffixes, Resolver, ResolverAction, ResolverPlan, DEFAULT_SUFFIX, DNS_PORT,
};
use barge_gateway::CertificateIssuer;
use nix::fcntl::{Flock, FlockArg};
use serde::Serialize;

use crate::runner::error::RunnerError;
use crate::runner::gateway_client::{
    paths::{
        gateway_issuer, private_issuer, read_effigy_setup, EffigySetup, EFFIGY_SETUP_RECEIPT,
        INSTALLATION_RECEIPT,
    },
    runtime, GatewayClientError,
};
use crate::runner::render::json_text;

use super::{daemon, elevation, legacy, GatewayLocation};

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
    let legacy_paths = legacy::LegacyPaths::production(&location.home);
    let legacy = legacy::observe_legacy(&legacy_paths, uid);
    let retire_legacy = || -> Result<(), RunnerError> {
        legacy
            .validate_system_targets(&legacy_paths, uid)
            .map_err(|error| bail(&error))?;
        legacy::retire_legacy(
            &legacy,
            &legacy_paths,
            uid,
            legacy::stop_daemon,
            elevation::apply,
            elevation::run_user_systemctl,
        )
        .map_err(|error| bail(&error).into())
    };
    if remove && current.is_none() {
        return remove_without_current(&legacy, suffixes, output_json, retire_legacy);
    }
    let suffixes = setup_suffixes(
        current.as_ref(),
        suffixes,
        if remove { &[] } else { legacy.suffixes() },
    )
    .map_err(|error| bail(&error))?;
    if current
        .as_ref()
        .is_some_and(|setup| setup.suffixes != suffixes)
    {
        return Err(
            bail(&"configured suffixes differ; run `effigy gateway setup --remove` first").into(),
        );
    }
    #[cfg(target_os = "macos")]
    let broker = broker::Plan::new(current.as_ref(), uid, remove).map_err(|error| bail(&error))?;

    if !remove && legacy.is_present() {
        ensure_mkcert_available()?;
        let preview = ResolverPlan::preview_install(Path::new("/"), RESOLVER, &suffixes, DNS_PORT)
            .map_err(|error| bail(&error))?;
        for file in preview.files() {
            let path = elevation::trusted_target(&file.path).map_err(|error| bail(&error))?;
            if !legacy.owns_resolver(&path).map_err(|error| bail(&error))? {
                validate_resolver(file, current.as_ref()).map_err(|error| bail(&error))?;
            }
        }
        retire_legacy()?;
    }
    let plan =
        resolver_plan(Path::new("/"), RESOLVER, &suffixes, remove).map_err(|error| bail(&error))?;
    for file in plan.files() {
        validate_resolver(file, current.as_ref()).map_err(|error| bail(&error))?;
    }

    if remove {
        let needs_untrust = should_untrust_on_remove(state, current.as_ref());
        if needs_untrust {
            ensure_mkcert_available()?;
        }
        runtime()?.block_on(super::stop_effigy_host(&location.paths))?;
        #[cfg(target_os = "macos")]
        broker
            .apply(remove, elevation::apply, elevation::install_executable)
            .map_err(|error| bail(&error))?;
        plan.apply(elevation::apply).map_err(|error| bail(&error))?;
        remove_trust(state, current.as_ref(), || set_trust(&location, false))?;
        save_receipt(state, None)?;
    } else {
        ensure_mkcert_available()?;
        let (ca_root, ca_external) = resolve_setup_ca(state, current.as_ref());
        let pending = current
            .as_ref()
            .is_none_or(|setup| setup.pending)
            .then(|| EffigySetup {
                pending: true,
                suffixes: suffixes.clone(),
                #[cfg(target_os = "macos")]
                broker_digest: broker.digest.clone(),
                ca_root,
                ca_external,
            });
        install(state, pending, || {
            set_trust(&location, true)?;
            plan.apply(elevation::apply).map_err(|error| bail(&error))?;
            #[cfg(target_os = "macos")]
            broker
                .apply(remove, elevation::apply, elevation::install_executable)
                .map_err(|error| bail(&error))?;
            legacy.remove_receipt().map_err(|error| bail(&error))?;
            Ok(())
        })?;
    }
    Ok(render_setup(&suffixes, remove, output_json))
}

fn validate_resolver(
    file: &barge_gateway::setup::ManagedFile,
    current: Option<&EffigySetup>,
) -> Result<(), barge_gateway::Error> {
    elevation::trusted_target(&file.path)?;
    if file.present()? && current.is_none() {
        return Err(io::Error::other(format!(
            "{} belongs to an existing gateway installation",
            file.path.display()
        ))
        .into());
    }
    Ok(())
}

pub(super) fn setup_suffixes(
    current: Option<&EffigySetup>,
    requested: &[String],
    legacy_suffixes: &[String],
) -> Result<Vec<String>, barge_gateway::Error> {
    if requested.is_empty() {
        if let Some(setup) = current {
            return Ok(setup.suffixes.clone());
        }
    }
    let mut names = requested.to_vec();
    names.extend_from_slice(legacy_suffixes);
    names.push(DEFAULT_SUFFIX.to_owned());
    normalize_suffixes(&names)
}

pub(super) fn remove_without_current(
    legacy: &legacy::LegacyObservation,
    requested: &[String],
    output_json: bool,
    retire: impl FnOnce() -> Result<(), RunnerError>,
) -> Result<String, RunnerError> {
    if !legacy.is_present() {
        return Ok(render_setup(requested, true, output_json));
    }
    retire()?;
    legacy.remove_receipt().map_err(|error| {
        GatewayClientError::new("remove the legacy Effigy gateway setup receipt", error)
    })?;
    let suffixes = legacy.suffixes();
    Ok(if output_json {
        json_text(&LegacySetupRemovedPayload {
            schema: "effigy.gateway.command.v1",
            command: "setup",
            status: "removed",
            legacy_gateway_detected: true,
            suffixes,
        })
    } else if suffixes.is_empty() {
        "Removed legacy Effigy gateway setup".to_owned()
    } else {
        format!(
            "Removed legacy Effigy gateway setup for {}",
            suffixes.join(", ")
        )
    })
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

fn ensure_mkcert_available() -> Result<(), RunnerError> {
    ensure_mkcert_in_path(std::env::var_os("PATH").as_deref())
}

pub(super) fn ensure_mkcert_in_path(path_env: Option<&OsStr>) -> Result<(), RunnerError> {
    if find_mkcert_in_path(path_env).is_some() {
        return Ok(());
    }
    Err(GatewayClientError::new("verify mkcert is installed", missing_mkcert_message()).into())
}

fn find_mkcert_in_path(path_env: Option<&OsStr>) -> Option<PathBuf> {
    let path = path_env?;
    std::env::split_paths(path)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("mkcert"))
        .find(|candidate| {
            candidate
                .metadata()
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

fn missing_mkcert_message() -> &'static str {
    if cfg!(target_os = "macos") {
        "mkcert was not found on PATH; install it with `brew install mkcert` (or your package manager) and retry"
    } else {
        "mkcert was not found on PATH; install `mkcert` with your package manager (for example `brew install mkcert` on macOS) and retry"
    }
}

fn resolve_setup_ca(state: &Path, current: Option<&EffigySetup>) -> (Option<PathBuf>, bool) {
    resolve_setup_ca_from(
        state,
        current,
        std::env::var_os("CAROOT").as_deref(),
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

pub(super) fn resolve_setup_ca_from(
    state: &Path,
    current: Option<&EffigySetup>,
    caroot: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> (Option<PathBuf>, bool) {
    if let Some(setup) = current {
        return (setup.ca_root.clone(), setup.ca_external);
    }
    match discover_existing_ca_root_from(state, caroot, xdg_data_home, home) {
        Some(ca_root) => (Some(ca_root), true),
        None => (None, false),
    }
}

pub(super) fn discover_existing_ca_root_from(
    state: &Path,
    caroot: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    let candidate = mkcert_caroot_candidate(caroot, xdg_data_home, home)?;
    let canonical = std::fs::canonicalize(&candidate).ok()?;
    let managed = state.join("ca");
    if managed == candidate
        || managed == canonical
        || std::fs::canonicalize(&managed).is_ok_and(|managed| managed == canonical)
    {
        return None;
    }
    barge_gateway::Mkcert::default()
        .with_existing_ca_root(&canonical)
        .ok()?;
    Some(canonical)
}

fn mkcert_caroot_candidate(
    caroot: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(explicit) = caroot.filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    if let Some(xdg) = xdg_data_home
        .filter(|value| !value.is_empty())
        .map(Path::new)
        .filter(|path| path.is_absolute())
    {
        return Some(xdg.join("mkcert"));
    }
    let home = home.filter(|value| !value.is_empty()).map(Path::new)?;
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Application Support/mkcert"))
    } else {
        Some(home.join(".local/share/mkcert"))
    }
}

fn should_untrust_on_remove(state: &Path, current: Option<&EffigySetup>) -> bool {
    if current.is_some_and(|setup| setup.ca_external) {
        return false;
    }
    let ca_root = current
        .and_then(|setup| setup.ca_root.clone())
        .unwrap_or_else(|| state.join("ca"));
    ca_root.join("rootCA.pem").is_file()
}

pub(super) fn remove_trust(
    state: &Path,
    current: Option<&EffigySetup>,
    untrust: impl FnOnce() -> Result<(), RunnerError>,
) -> Result<bool, RunnerError> {
    if !should_untrust_on_remove(state, current) {
        return Ok(false);
    }
    untrust()?;
    Ok(true)
}

fn set_trust(location: &GatewayLocation, install: bool) -> Result<(), RunnerError> {
    ensure_mkcert_available()?;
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
            json_text(&TlsPreparedPayload {
                schema: "effigy.gateway.command.v1",
                command: "setup-tls",
                status: "prepared",
                private: true,
                client_trust: "explicit_fixture_ca",
                client_ca_file: &ca_file,
            })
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
        json_text(&SetupTlsTrustedPayload {
            schema: "effigy.gateway.command.v1",
            command: "setup-tls",
            status: "trusted",
        })
    } else {
        "Gateway CA trusted".to_owned()
    })
}

/// Every `effigy gateway setup` result. Only the legacy removal adds a field.
#[derive(Serialize)]
struct SetupPayload<'a> {
    schema: &'static str,
    command: &'static str,
    status: &'a str,
    suffixes: &'a [String],
}

#[derive(Serialize)]
struct LegacySetupRemovedPayload<'a> {
    schema: &'static str,
    command: &'static str,
    status: &'static str,
    legacy_gateway_detected: bool,
    suffixes: &'a [String],
}

#[derive(Serialize)]
struct TlsPreparedPayload<'a> {
    schema: &'static str,
    command: &'static str,
    status: &'static str,
    private: bool,
    client_trust: &'static str,
    client_ca_file: &'a Path,
}

#[derive(Serialize)]
struct SetupTlsTrustedPayload {
    schema: &'static str,
    command: &'static str,
    status: &'static str,
}

fn render_setup(suffixes: &[String], remove: bool, output_json: bool) -> String {
    let status = if remove { "removed" } else { "installed" };
    if output_json {
        json_text(&SetupPayload {
            schema: "effigy.gateway.command.v1",
            command: "setup",
            status,
            suffixes,
        })
    } else if suffixes.is_empty() {
        "No Effigy gateway setup to remove".to_owned()
    } else {
        format!("Gateway setup {status} for {}", suffixes.join(", "))
    }
}
