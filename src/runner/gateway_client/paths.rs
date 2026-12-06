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
use std::path::{Path, PathBuf};
use std::time::Duration;

use barge_gateway::{Config, Mkcert, Paths};
use serde::Deserialize;

use super::GatewayClientError;

pub(crate) const PRIVATE_STATE_ROOT_ENV: &str = "EFFIGY_GATEWAY_PRIVATE_STATE_ROOT";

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
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const IDENTITY: &str = "effigy";

/// Effigy's own status namespace on a shared gateway, beside Barge's.
#[cfg_attr(not(test), allow(dead_code))]
const STATUS_PREFIX: &str = "/_effigy";

/// Barge's install receipt, written beside the gateway state. It names the
/// suffixes the installed host answers for and the CA it signs with, so an
/// Effigy-hosted gateway agrees with the one Barge installed.
const INSTALLATION_RECEIPT: &str = "installation.json";

/// Caller choices for one host configuration that are not Barge defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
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
#[cfg_attr(not(test), allow(dead_code))]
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
    Ok(config)
}

#[cfg_attr(not(test), allow(dead_code))]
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
                config.local_tlds = installation.suffixes.clone();
            }
            let ca_root = installation
                .ca_root
                .clone()
                .unwrap_or_else(|| state.join("ca"));
            let issuer = issuer(
                &ca_root,
                installation.ca_external,
                installation.mkcert.clone(),
            )?;
            config = config.with_issuer(issuer);
        }
        None => {
            let ca = state.join("ca");
            let issuer = match ca.join("rootCA.pem").is_file() {
                true => Mkcert::default().with_ca_root(ca),
                false => Mkcert::default(),
            };
            config = config.with_issuer(issuer);
        }
    }
    Ok(config)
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
#[cfg_attr(not(test), allow(dead_code))]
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
    let root = installation(&paths.state)
        .and_then(|receipt| receipt.ca_root)
        .unwrap_or_else(|| paths.state.join("ca"));
    let certificate = root.join("rootCA.pem");
    certificate.is_file().then_some(certificate)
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
    /// The mkcert program the CA belongs to, as installed.
    #[serde(default)]
    mkcert: Option<PathBuf>,
}
