//! Where the machine-wide gateway keeps its state, and how an Effigy host is
//! configured to serve it.
//!
//! Barge resolves the machine gateway's location; this module never invents one.
//! `barge_gateway::Paths::production()` is the single source of truth for a real
//! machine (the account state directory's `gateway` subdirectory, honouring
//! `BARGE_STATE_DIR`, with the per-user runtime directory for the lock and
//! control socket), and `barge_gateway::Paths::new(root)` is the same thing
//! inside a caller-owned private root.

use std::path::{Path, PathBuf};
use std::time::Duration;

use barge_gateway::{Config, Mkcert, Paths};
use serde::Deserialize;

use super::GatewayClientError;

/// The host identity Effigy serves under: what `Client::stop` matches and what
/// Barge's status output names.
pub(crate) const IDENTITY: &str = "effigy";

/// Effigy's own status namespace on a shared gateway, beside Barge's.
const STATUS_PREFIX: &str = "/_effigy";

/// Barge's install receipt, written beside the gateway state. It names the
/// suffixes the installed host answers for and the CA it signs with, so an
/// Effigy-hosted gateway agrees with the one Barge installed.
const INSTALLATION_RECEIPT: &str = "installation.json";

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
    Ok(config)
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
