//! Where the machine-wide gateway keeps its state, and how an Effigy host is
//! configured to serve it.
//!
//! Barge resolves the machine gateway's location; this module never invents one.
//! `barge_gateway::Paths::production()` is the single source of truth for a real
//! machine (the account state directory's `gateway` subdirectory, honouring
//! `BARGE_STATE_DIR`, with the per-user runtime directory for the lock and
//! control socket), and `barge_gateway::Paths::new(root)` is the same thing
//! inside a caller-owned private root.

use std::os::unix::fs::MetadataExt;
use std::os::unix::net::SocketAddr as UnixSocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use barge_gateway::{Config, Mkcert, Paths};
use serde::{Deserialize, Serialize};

use super::GatewayClientError;

pub(crate) const PRIVATE_STATE_ROOT_ENV: &str = "EFFIGY_GATEWAY_PRIVATE_STATE_ROOT";
const PRIVATE_MKCERT_ENV: &str = "EFFIGY_GATEWAY_MKCERT_BIN";

pub(crate) fn validate_private_root(root: &Path) -> Result<(), GatewayClientError> {
    let error = |detail| GatewayClientError::new("use the private gateway state root", detail);
    let metadata = root
        .symlink_metadata()
        .map_err(|cause| error(format!("{}: {cause}", root.display())))?;
    if !metadata.is_dir()
        || metadata.uid() != nix::unistd::Uid::effective().as_raw()
        || metadata.mode() & 0o077 != 0
    {
        return Err(error(format!(
            "{} must be an owner-only directory and cannot be a symlink",
            root.display()
        )));
    }
    Ok(())
}

pub(crate) fn selected_private_root() -> Option<PathBuf> {
    std::env::var_os(PRIVATE_STATE_ROOT_ENV).map(PathBuf::from)
}

pub(crate) fn active_paths(private_root: Option<&Path>) -> Result<Paths, GatewayClientError> {
    let selected = selected_private_root();
    if let Some(root) = private_root.or(selected.as_deref()) {
        validate_private_root(root)?;
        return Ok(private_paths(root));
    }
    #[cfg(test)]
    return Ok(private_paths(&test_gateway_home()));

    #[cfg(not(test))]
    production_paths()
}

/// Check the pathname before binding a host or starting a readiness wait.
pub(super) fn validate_control_socket(control: &Path) -> Result<(), GatewayClientError> {
    UnixSocketAddr::from_pathname(control)
        .map(|_| ())
        .map_err(|error| {
            GatewayClientError::new(
                "resolve the gateway control socket",
                format!("{}: {error}", control.display()),
            )
        })
}

pub(crate) fn active_home(private_root: Option<&Path>) -> Result<PathBuf, GatewayClientError> {
    let selected = selected_private_root();
    if let Some(root) = private_root.or(selected.as_deref()) {
        validate_private_root(root)?;
        return Ok(root.to_owned());
    }
    #[cfg(test)]
    return Ok(test_gateway_home());

    #[cfg(not(test))]
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
        GatewayClientError::new(
            "resolve the machine gateway route store",
            "`HOME` is not set",
        )
    })
}

#[cfg(test)]
thread_local! {
    static TEST_GATEWAY_HOME: std::cell::RefCell<Option<PathBuf>> = const {
        std::cell::RefCell::new(None)
    };
    static DEFAULT_TEST_GATEWAY_HOME: effigy_test_support::Fixture =
        effigy_test_support::Fixture::short_home("gw").expect("private gateway test home");
}

#[cfg(test)]
fn test_gateway_home() -> PathBuf {
    TEST_GATEWAY_HOME
        .with(|home| home.borrow().clone())
        .unwrap_or_else(|| DEFAULT_TEST_GATEWAY_HOME.with(|home| home.path().to_owned()))
}

#[cfg(test)]
pub(crate) struct TestGatewayHomeGuard(Option<PathBuf>);

#[cfg(test)]
pub(crate) fn set_test_gateway_home(path: &Path) -> TestGatewayHomeGuard {
    TestGatewayHomeGuard(TEST_GATEWAY_HOME.with(|home| home.replace(Some(path.to_owned()))))
}

#[cfg(test)]
impl Drop for TestGatewayHomeGuard {
    fn drop(&mut self) {
        TEST_GATEWAY_HOME.with(|home| home.replace(self.0.take()));
    }
}

/// The host identity Effigy serves under: what `Client::stop` matches and what
/// Barge's status output names.
pub(crate) const IDENTITY: &str = "effigy";

/// Effigy's own status namespace on a shared gateway, beside Barge's.
const STATUS_PREFIX: &str = "/_effigy";

/// Barge's install receipt, written beside the gateway state. It names the
/// suffixes the installed host answers for and the CA it signs with, so an
/// Effigy-hosted gateway agrees with the one Barge installed.
pub(in crate::runner) const INSTALLATION_RECEIPT: &str = "installation.json";

/// Caller choices for one host configuration that are not Barge defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HostOptions {
    /// Exit after the route table stays empty for this long. Off by default.
    pub(crate) idle_grace: Option<Duration>,
}

/// The machine-wide gateway's paths, resolved by Barge.
pub(crate) fn production_paths() -> Result<Paths, GatewayClientError> {
    Paths::production().map_err(|error| {
        GatewayClientError::new("resolve the machine gateway state directory", error)
    })
}

/// The same paths inside a caller-owned private root, for fixtures.
pub(crate) fn private_paths(root: &Path) -> Paths {
    Paths::new(root)
}

/// The configuration an `effigy`-identified host serves with.
///
/// A production host takes its suffixes and CA from Barge's own installation
/// receipt when one is present, so the two tools never disagree about what the
/// machine's gateway answers for or which CA it signs with. A private host is
/// `barge_gateway::Config::private` with the same identity, so a fixture runs
/// the same host loop on ephemeral loopback listeners.
pub(crate) fn host_config(
    paths: Paths,
    private_root: Option<&Path>,
    options: HostOptions,
) -> Result<Config, GatewayClientError> {
    let Some(root) = private_root else {
        return production_config(paths, options);
    };
    let mut config = Config::private(root);
    config.identity = IDENTITY.to_owned();
    config.control_shutdown = true;
    config.status_prefix = Some(STATUS_PREFIX.to_owned());
    config.idle_grace = options.idle_grace;
    Ok(config.with_issuer(private_issuer(root)?))
}

fn production_config(paths: Paths, options: HostOptions) -> Result<Config, GatewayClientError> {
    let state = paths.state.clone();
    let mut config = Config::new(paths);
    config.identity = IDENTITY.to_owned();
    config.control_shutdown = true;
    config.status_prefix = Some(STATUS_PREFIX.to_owned());
    config.idle_grace = options.idle_grace;
    #[cfg(target_os = "macos")]
    {
        // The installed host obtains its conventional HTTP(S) descriptors from
        // Barge's root broker, which also keeps the loopback aliases in place.
        config.use_bind_broker = true;
    }
    match installation(&state) {
        Some(installation) => {
            if !installation.suffixes.is_empty() {
                config.local_tlds = installation.suffixes;
            }
            if installation.high_ports {
                config = config.with_high_ports();
            }
        }
        None => {
            if let Some(setup) = read_effigy_setup(&state)?.filter(|setup| !setup.pending) {
                config.local_tlds = setup.suffixes;
            }
            #[cfg(target_os = "linux")]
            {
                config = config.with_high_ports();
            }
        }
    }
    Ok(config.with_issuer(gateway_issuer(&state)?))
}

pub(in crate::runner) fn private_issuer(root: &Path) -> Result<Mkcert, GatewayClientError> {
    let mkcert = match std::env::var_os(PRIVATE_MKCERT_ENV).map(PathBuf::from) {
        None => Mkcert::default(),
        Some(program) if program.is_absolute() && program.is_file() => Mkcert::new(program),
        Some(_) => {
            return Err(GatewayClientError::new(
                "select mkcert for the private gateway",
                format!("`{PRIVATE_MKCERT_ENV}` must name an absolute path to a file"),
            ));
        }
    };
    Ok(mkcert.with_ca_root(config_ca_root(root)))
}

fn config_ca_root(state: &Path) -> PathBuf {
    state.join("ca")
}

pub(in crate::runner) fn gateway_issuer(state: &Path) -> Result<Mkcert, GatewayClientError> {
    if let Some(installation) = installation(state) {
        let ca_root = installation
            .ca_root
            .unwrap_or_else(|| config_ca_root(state));
        return issuer(&ca_root, installation.ca_external, installation.mkcert);
    }
    if let Some(setup) = read_effigy_setup(state)? {
        if let Some(ca_root) = setup.ca_root {
            return issuer(&ca_root, setup.ca_external, None);
        }
        if setup.ca_external {
            return Err(GatewayClientError::new(
                "adopt the installed machine gateway CA",
                "the Effigy gateway setup receipt marks an external CA without `ca_root`",
            ));
        }
    }
    Ok(Mkcert::default().with_ca_root(config_ca_root(state)))
}

/// The certificate issuer for the CA an installed host signs with. An external
/// CA is adopted only when both its certificate and key are still present, so
/// `mkcert` can never quietly create a new one underneath a running gateway.
/// A CA that was named but cannot be adopted is refused rather than replaced:
/// signing with a different CA would silently break the machine's trust.
///
/// The program is the one the receipt names, exactly as Barge's own `configure`
/// uses it: a host started by launchd or systemd has a minimal `PATH`, and a
/// bare `mkcert` lookup would fail where the installed absolute path works.
fn issuer(
    ca_root: &Path,
    external: bool,
    program: Option<PathBuf>,
) -> Result<Mkcert, GatewayClientError> {
    let issuer = match program {
        Some(program) => Mkcert::new(program),
        None => Mkcert::default(),
    };
    if external {
        return issuer.with_existing_ca_root(ca_root).map_err(|error| {
            GatewayClientError::new(
                "adopt the installed machine gateway CA",
                format!("{}: {error}", ca_root.display()),
            )
        });
    }
    Ok(issuer.with_ca_root(ca_root))
}

/// Barge's installation receipt beside the gateway state, read best-effort: a
/// missing, unreadable or unfamiliar receipt leaves the built-in defaults, and
/// never stops Effigy from serving a gateway.
fn installation(state: &Path) -> Option<Installation> {
    let text = std::fs::read_to_string(state.join(INSTALLATION_RECEIPT)).ok()?;
    serde_json::from_str(&text).ok()
}

pub(crate) fn gateway_ca_file() -> Option<PathBuf> {
    let paths = active_paths(None).ok()?;
    gateway_ca_file_in(&paths.state)
}

pub(in crate::runner) fn gateway_ca_file_in(state: &Path) -> Option<PathBuf> {
    let root = if let Some(receipt) = installation(state) {
        receipt.ca_root
    } else {
        read_effigy_setup(state)
            .ok()
            .flatten()
            .and_then(|setup| setup.ca_root)
    }
    .unwrap_or_else(|| config_ca_root(state));
    let certificate = root.join("rootCA.pem");
    certificate.is_file().then_some(certificate)
}

/// Effigy's resolver setup receipt. Barge's installation receipt belongs
/// to Barge and takes precedence when the machine has one.
pub(in crate::runner) const EFFIGY_SETUP_RECEIPT: &str = "effigy-setup.json";

#[derive(Debug, Serialize, Deserialize)]
pub(in crate::runner) struct EffigySetup {
    /// An incomplete setup records ownership for retry and removal.
    #[serde(default)]
    pub(in crate::runner) pending: bool,
    pub(in crate::runner) suffixes: Vec<String>,
    #[cfg(target_os = "macos")]
    pub(in crate::runner) broker_digest: String,
    #[serde(default)]
    pub(in crate::runner) ca_root: Option<PathBuf>,
    #[serde(default)]
    pub(in crate::runner) ca_external: bool,
}

pub(in crate::runner) fn read_effigy_setup(
    state: &Path,
) -> Result<Option<EffigySetup>, GatewayClientError> {
    let read_error = |error: &dyn std::fmt::Display| {
        GatewayClientError::new("read the Effigy gateway setup receipt", error)
    };
    match std::fs::read(state.join(EFFIGY_SETUP_RECEIPT)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| read_error(&error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(read_error(&error)),
    }
}

/// Only the receipt fields an Effigy host honours. Everything else in the
/// receipt describes Barge's own service installation.
#[derive(Debug, Clone, Deserialize)]
struct Installation {
    #[serde(default)]
    suffixes: Vec<String>,
    #[serde(default)]
    ca_root: Option<PathBuf>,
    #[serde(default)]
    ca_external: bool,
    #[serde(default)]
    high_ports: bool,
    /// The mkcert program the CA belongs to, as installed.
    #[serde(default)]
    mkcert: Option<PathBuf>,
}
