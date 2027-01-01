use std::path::PathBuf;

use effigy_catalog::{volumes::ManagedVolume, CatalogError};
use effigy_manifest::{
    ManifestContainerDriver, ManifestContainerOnTaskExit, ManifestContainerSecretDelivery,
    ManifestContainerShutdownMode, ManifestContainerStartup, ManifestError,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveAttachMode {
    Attached,
    Detached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectiveComposeSource {
    Direct,
    Generated,
}

#[derive(Debug, Clone)]
pub struct EffectiveContainerPolicy {
    pub render: Option<super::render::Rendered>,
    pub repo_root: PathBuf,
    pub name: String,
    pub driver: ManifestContainerDriver,
    pub startup: ManifestContainerStartup,
    pub profile: String,
    pub compose_source: EffectiveComposeSource,
    pub compose_files: Vec<PathBuf>,
    pub managed_volumes: Vec<ManagedVolume>,
    /// Named volumes this environment mounts from a `data_from` owner's
    /// Compose project. They are declared `external` in the generated
    /// Compose so no Effigy or Compose path ever creates, deletes or claims
    /// them; retirement records list them as retained, never owned.
    pub borrowed_volumes: Vec<ManagedVolume>,
    /// Container environments sharing this environment's service data
    /// volumes through `data_from`, in whichever direction, with the
    /// services whose volumes are shared.
    pub data_peers: Vec<EffectiveDataPeer>,
    /// The environment this one borrows service data volumes from, as
    /// declared by `data_from`.
    pub data_from: Option<String>,
    pub shared_services: Vec<SharedServiceBinding>,
    pub project_name: String,
    pub primary_service: String,
    pub dns_domain: Option<String>,
    pub dns_base_domain: Option<String>,
    /// Checkout host key resolved during policy loading, even without DNS routes.
    pub runtime_host_key: Option<String>,
    pub dns_tls: bool,
    pub dns_port: Option<u16>,
    pub dns_routes: Vec<EffectiveDnsRoute>,
    pub service_aliases: Vec<EffectiveServiceAlias>,
    pub declared_ports: Vec<String>,
    pub ports_declared_explicitly: bool,
    pub declared_mounts: Vec<String>,
    pub declared_media_mounts: Vec<String>,
    /// Where this environment's `/workspace` source comes from (effigy#715).
    pub workspace_source: crate::artifact_source::WorkspaceSource,
    pub pull_production_hook: Option<String>,
    pub health_check: Option<String>,
    pub health_timeout_secs: u64,
    pub secret_delivery: ManifestContainerSecretDelivery,
    pub secret_runtime_dir: Option<String>,
    pub source_secret_runtime_for_deferrals: bool,
    pub workspace_user: Option<String>,
    pub workspace_home: Option<String>,
    pub on_task_exit: ManifestContainerOnTaskExit,
    pub shutdown: ManifestContainerShutdownMode,
    pub detach_timeout_secs: u64,
    pub host_processes: Vec<EffectiveHostProcess>,
    /// Host-to-guest file-event relay policy for this environment's bind
    /// mounts. Defaults when `[containers.<name>.host].fs_events` is omitted.
    pub fs_events: EffectiveFsEventsConfig,
}

impl EffectiveContainerPolicy {
    /// Whether this policy was synthesized for an inline workspace container
    /// rather than loaded from a `[containers.<name>]` declaration.
    pub fn is_inline_workspace(&self) -> bool {
        self.render
            .as_ref()
            .is_some_and(|render| matches!(render.request, super::render::Request::Inline { .. }))
    }

    /// Whether `name` is a named volume this render mounts from the host
    /// machine. Such a volume is shared by every checkout that mounts it, so
    /// checkout-scoped ownership never verifies, adopts or removes it.
    pub fn is_host_shared_volume(&self, name: &str) -> bool {
        self.render
            .as_ref()
            .is_some_and(|render| render.shared_named_volumes.contains(name))
    }

    /// Host-shared named volumes declared by this render.
    pub fn host_shared_volumes(&self) -> impl Iterator<Item = &str> {
        self.render
            .iter()
            .flat_map(|render| render.shared_named_volumes.iter().map(String::as_str))
    }
}

/// Coalescing window, in milliseconds, applied when `debounce_ms` is omitted.
pub const DEFAULT_FS_EVENTS_DEBOUNCE_MS: u64 = 100;

/// Paths the file-event relay always skips. Manifest `ignore` entries are
/// added to these rather than replacing them.
pub const DEFAULT_FS_EVENTS_IGNORES: [&str; 5] = [
    ".git",
    "node_modules",
    "vendor",
    "target",
    ".effigy/runtime",
];

/// Whether the file-event relay runs. See [`EffectiveFsEventsConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EffectiveFsEventsMode {
    /// Runs when the environment has a writable bind mount to watch.
    #[default]
    Auto,
    /// Requires the relay to run.
    On,
    /// Never runs the relay.
    Off,
}

/// Resolved `[containers.<name>.host].fs_events`. `ignore` holds only the
/// manifest additions; the built-in defaults are [`DEFAULT_FS_EVENTS_IGNORES`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveFsEventsConfig {
    pub mode: EffectiveFsEventsMode,
    /// Subpaths of the writable bind mounts to watch. Empty watches all.
    pub paths: Vec<String>,
    /// Additional ignored paths, on top of the built-in defaults.
    pub ignore: Vec<String>,
    pub debounce_ms: u64,
    /// Explicit target services. Empty targets the primary service.
    pub services: Vec<String>,
}

impl Default for EffectiveFsEventsConfig {
    fn default() -> Self {
        Self {
            mode: EffectiveFsEventsMode::Auto,
            paths: Vec::new(),
            ignore: Vec::new(),
            debounce_ms: DEFAULT_FS_EVENTS_DEBOUNCE_MS,
            services: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveHostProcess {
    pub name: String,
    pub run: String,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// Whether this process declares `secrets = "required"`.
    pub secrets_required: bool,
    pub depends_on: Vec<String>,
    pub background: bool,
    pub listener: Option<EffectiveManagedHostListener>,
    pub restart: HostProcessRestart,
    pub restart_delay_ms: u64,
    pub shutdown_signal: HostProcessSignal,
    pub shutdown_grace_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EffectiveManagedHostListener {
    pub bind: String,
    pub readiness_path: String,
    pub readiness_status: u16,
    pub readiness_timeout_secs: u64,
    /// The manifest's declared host, before checkout scoping.
    pub declared_route_domain: String,
    /// The effective host for this checkout: the declared host for primary
    /// and explicit shared-identity checkouts, otherwise the scoped apex.
    pub route_domain: String,
    pub route_tls: bool,
}

/// How the supervisor replaces a generation that ended by itself. The value is
/// the manifest's own spelling, so a run spec carries it as it was declared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostProcessRestart {
    #[default]
    OnFailure,
    Always,
    Never,
}

impl HostProcessRestart {
    /// Whether one completed generation is replaced under this policy. A child
    /// that took a signal is reported as `128 + signal`, so it counts as a
    /// failure under `on-failure`; `always` replaces a clean exit too, and
    /// `never` settles whatever the code.
    pub fn restarts_after(self, code: i32) -> bool {
        match self {
            Self::Always => true,
            Self::OnFailure => code != 0,
            Self::Never => false,
        }
    }
}

/// The signal a supervisor delivers before the kernel's own TERM and grace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HostProcessSignal {
    #[default]
    #[serde(rename = "SIGTERM")]
    Sigterm,
    #[serde(rename = "SIGINT")]
    Sigint,
    #[serde(rename = "SIGHUP")]
    Sighup,
    #[serde(rename = "SIGKILL")]
    Sigkill,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveDnsRoute {
    pub domain: String,
    /// Manifest domain before worktree host rewriting. Empty means `domain`.
    pub declared_domain: String,
    pub tls: bool,
    pub port: Option<u16>,
    pub service: Option<String>,
    /// External `host:port` target. When set, the gateway registers
    /// this route directly against the listener and skips the
    /// container-service host-port resolution. Mutually exclusive
    /// with `service` at the manifest layer.
    pub target_host: Option<String>,
}

impl EffectiveDnsRoute {
    pub fn declared(&self) -> &str {
        if self.declared_domain.is_empty() {
            &self.domain
        } else {
            &self.declared_domain
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveServiceAlias {
    pub service: String,
    pub domain_label: String,
    pub container_port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveDataPeer {
    /// The peer environment's manifest name.
    pub environment: String,
    /// The peer environment's resolved Compose project name in this
    /// checkout and worktree scope.
    pub project_name: String,
    /// Service names declared with the same catalog entry in both
    /// environments; their named volumes are shared, sorted.
    pub services: Vec<String>,
}

/// Generated-compose rewrite input when this environment borrows another
/// environment's service data volumes through `data_from`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeVolumeBorrow {
    /// The owner environment's resolved Compose project name in this
    /// checkout and worktree scope. Borrowed volume names are resolved
    /// against it, so a linked worktree borrows the owner's
    /// worktree-scoped volumes, never the primary checkout's.
    pub owner_project_name: String,
    /// Borrowing services with the same name and catalog entry in the
    /// owner environment, sorted.
    pub services: std::collections::BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedServiceBinding {
    pub service_name: String,
    pub catalog: String,
    pub domain_label: String,
    pub project_name: String,
    pub compose_file: PathBuf,
    pub host: String,
    pub host_port: u16,
    pub container_port: u16,
    pub host_env_vars: Vec<String>,
    pub port_env_vars: Vec<String>,
    /// Identity of this shared service's render, written onto the container it
    /// creates. A later `up` compares it with the one the runtime reports to
    /// decide whether the shared service has to be replaced (effigy#377).
    pub render_digest: String,
}

impl SharedServiceBinding {
    pub fn standard_env_vars(&self) -> Vec<(String, String)> {
        let port = self.host_port.to_string();
        let mut vars = Vec::new();
        vars.extend(
            self.host_env_vars
                .iter()
                .cloned()
                .map(|name| (name, self.host.clone())),
        );
        vars.extend(
            self.port_env_vars
                .iter()
                .cloned()
                .map(|name| (name, port.clone())),
        );
        vars
    }
}

/// One shared service's rendered Compose input and the files it binds, at one
/// machine-wide content-addressed directory.
///
/// A shared service belongs to no checkout, so its render cannot name a
/// checkout either: two checkouts with the same shared declaration publish the
/// same bytes at the same absolute path, and Compose therefore keeps one
/// shared container instead of recreating it per checkout (effigy#377).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedRender {
    /// Machine-wide directory, named by the digest of what it holds.
    pub directory: PathBuf,
    /// Files to write under `directory`, keyed by their relative path.
    pub files: std::collections::BTreeMap<PathBuf, Vec<u8>>,
}

#[derive(Debug)]
pub enum ContainerPolicyError {
    Manifest(ManifestError),
    Catalog(CatalogError),
    TaskInvocation(String),
    PredecessorUnsettled {
        run: String,
        effects: usize,
    },
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
}

impl std::fmt::Display for ContainerPolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Manifest(error) => write!(f, "{error}"),
            Self::Catalog(error) => write!(f, "{error}"),
            Self::TaskInvocation(message) => write!(f, "{message}"),
            Self::PredecessorUnsettled { run, effects } => write!(
                f,
                "container render: run {run} has {effects} unsettled effect(s) from incomplete cleanup; inspect with `effigy run status {run}` and acknowledge dead residue with `effigy run acknowledge {run}`"
            ),
            Self::Read { path, error } => {
                write!(f, "failed to read {}: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for ContainerPolicyError {}

#[cfg(test)]
pub(crate) fn test_policy(repo_root: &std::path::Path) -> EffectiveContainerPolicy {
    use effigy_manifest::{
        ManifestContainerDriver, ManifestContainerOnTaskExit, ManifestContainerSecretDelivery,
        ManifestContainerShutdownMode, ManifestContainerStartup,
    };

    EffectiveContainerPolicy {
        render: None,
        repo_root: repo_root.to_path_buf(),
        name: "hybrid".to_owned(),
        driver: ManifestContainerDriver::Colima,
        startup: ManifestContainerStartup::Detached,
        profile: "effigy".to_owned(),
        compose_source: EffectiveComposeSource::Generated,
        compose_files: vec![],
        managed_volumes: vec![],
        borrowed_volumes: vec![],
        data_peers: vec![],
        data_from: None,
        shared_services: vec![],
        project_name: "app-dev-wt-abcdef012345".to_owned(),
        primary_service: "app".to_owned(),
        dns_domain: Some("app-wabcdef01.test".to_owned()),
        dns_base_domain: None,
        runtime_host_key: None,
        dns_tls: true,
        dns_port: Some(80),
        dns_routes: vec![EffectiveDnsRoute {
            domain: "app-wabcdef01.test".to_owned(),
            declared_domain: "app.test".to_owned(),
            tls: true,
            port: Some(80),
            service: Some("web".to_owned()),
            target_host: None,
        }],
        service_aliases: vec![],
        declared_ports: vec![],
        ports_declared_explicitly: false,
        declared_mounts: vec![],
        declared_media_mounts: vec![],
        workspace_source: crate::artifact_source::WorkspaceSource::Checkout,
        pull_production_hook: None,
        health_check: None,
        health_timeout_secs: 60,
        secret_delivery: ManifestContainerSecretDelivery::ComposeEnv,
        secret_runtime_dir: None,
        source_secret_runtime_for_deferrals: false,
        workspace_user: None,
        workspace_home: None,
        on_task_exit: ManifestContainerOnTaskExit::Stop,
        shutdown: ManifestContainerShutdownMode::Graceful,
        detach_timeout_secs: 10,
        host_processes: Vec::new(),
        fs_events: EffectiveFsEventsConfig::default(),
    }
}

impl From<ManifestError> for ContainerPolicyError {
    fn from(value: ManifestError) -> Self {
        Self::Manifest(value)
    }
}

impl From<CatalogError> for ContainerPolicyError {
    fn from(value: CatalogError) -> Self {
        Self::Catalog(value)
    }
}
