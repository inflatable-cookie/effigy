use std::collections::BTreeMap;

use super::ManifestIsolationAdoption;

/// Optional named container environments for Colima-backed web/dev stacks.
#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
pub struct ManifestContainersConfig {
    /// Default container environment name.
    #[serde(default)]
    pub default: Option<String>,
    #[serde(flatten)]
    pub environments: BTreeMap<String, ManifestContainerConfig>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
pub struct ManifestSystemsConfig {
    /// Default system name.
    #[serde(default)]
    pub default: Option<String>,
    #[serde(flatten)]
    pub systems: BTreeMap<String, ManifestSystemConfig>,
}

/// One named system and its workspaces.
#[derive(Debug, Clone, serde::Deserialize, Default, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestSystemConfig {
    /// Default workspace name under this system.
    #[serde(default)]
    pub default_workspace: Option<String>,
    /// Named workspaces under this system.
    #[serde(default)]
    pub workspaces: BTreeMap<String, ManifestWorkspaceConfig>,
    /// Default container environment or inline container definition for this system.
    #[serde(default)]
    pub container: Option<ManifestWorkspaceContainerRef>,
    /// Working directory inside the system container.
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Additional mounts for system workspaces.
    #[serde(default)]
    pub mounts: Vec<ManifestSystemMount>,
    /// Optional container user override.
    #[serde(default)]
    pub user: Option<String>,
    /// Optional container home directory override.
    #[serde(default)]
    pub home: Option<String>,
    /// Isolated workspace adoption declarations.
    #[serde(default)]
    pub isolation: Vec<ManifestIsolationAdoption>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, PartialEq, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestWorkspaceConfig {
    /// Container environment name or inline container definition for this workspace.
    #[serde(default)]
    pub container: Option<ManifestWorkspaceContainerRef>,
    /// Working directory inside the workspace container.
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Additional mounts for this workspace.
    #[serde(default)]
    pub mounts: Vec<ManifestSystemMount>,
    /// Optional container user override.
    #[serde(default)]
    pub user: Option<String>,
    /// Optional container home directory override.
    #[serde(default)]
    pub home: Option<String>,
    #[serde(skip)]
    pub isolation: Vec<ManifestIsolationAdoption>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ManifestSystemMount {
    /// A legacy `source:target:options` string, decoded once at load.
    Spec(ManifestSystemMountSpec),
    Table(ManifestSystemMountTable),
}

/// A legacy `source:target:options` mount string, decoded once. The grammar
/// lives here and nowhere else: the manifest accessors and the container policy
/// read these parts instead of splitting the string again per call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestSystemMountSpec {
    raw: String,
    source: Option<String>,
    target: Option<String>,
    options: Option<String>,
}

impl ManifestSystemMountSpec {
    pub fn parse(raw: impl Into<String>) -> Self {
        let raw = raw.into();
        let mut parts = raw.splitn(3, ':').map(|part| match part.trim() {
            "" => None,
            trimmed => Some(trimmed.to_owned()),
        });
        Self {
            source: parts.next().flatten(),
            target: parts.next().flatten(),
            options: parts.next().flatten(),
            raw,
        }
    }

    /// The declaration exactly as the manifest wrote it.
    pub fn raw(&self) -> &str {
        &self.raw
    }

    pub fn source(&self) -> Option<&str> {
        self.source.as_deref()
    }

    pub fn target(&self) -> Option<&str> {
        self.target.as_deref()
    }

    /// The options field as written, before it is split on commas.
    pub fn options_spec(&self) -> Option<&str> {
        self.options.as_deref()
    }
}

impl<'de> serde::Deserialize<'de> for ManifestSystemMount {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct MountVisitor;

        impl<'de> serde::de::Visitor<'de> for MountVisitor {
            type Value = ManifestSystemMount;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a legacy mount string or structured mount table")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(ManifestSystemMount::Spec(ManifestSystemMountSpec::parse(
                    value,
                )))
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                <ManifestSystemMountTable as serde::Deserialize>::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )
                .map(ManifestSystemMount::Table)
            }
        }

        deserializer.deserialize_any(MountVisitor)
    }
}

/// A structured system mount. Exactly one of `member`, `source`,
/// `shared_volume` or `shared_cache` is set.
///
/// `shared_volume` mounts a host-shared named volume every checkout on the
/// machine uses; `shared_cache` mounts an Effigy-managed directory under
/// `<effigy_home>/shared/`. Neither is a catalog member.
#[derive(Debug, Clone, PartialEq)]
pub struct ManifestSystemMountTable {
    pub member: Option<String>,
    pub source: Option<String>,
    pub shared_volume: Option<String>,
    pub shared_cache: Option<String>,
    pub target: Option<String>,
    pub options: Vec<String>,
    pub catalog: bool,
}

// The two spellings `ManifestSystemMount`'s deserializer accepts.
#[derive(schemars::JsonSchema)]
#[serde(untagged)]
#[allow(dead_code)]
enum SystemMountShape {
    Spec(String),
    Table(ManifestSystemMountTable),
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct RawManifestSystemMountTable {
    /// Catalog member name to mount; exactly one of member, source, shared_volume, or shared_cache is set.
    #[serde(default)]
    member: Option<String>,
    /// Host path to mount; exactly one of member, source, shared_volume, or shared_cache is set.
    #[serde(default)]
    source: Option<String>,
    /// Host-shared named volume to mount; requires `target`.
    #[serde(default)]
    shared_volume: Option<String>,
    /// Effigy-managed cache under `<effigy_home>/shared/<name>` to mount; requires `target`.
    #[serde(default)]
    shared_cache: Option<String>,
    /// Container-side absolute target path; required for shared_volume and shared_cache mounts.
    #[serde(default)]
    target: Option<String>,
    /// Extra mount options passed to Compose, such as `ro`.
    #[serde(default)]
    options: Vec<String>,
    /// Whether a legacy source mount is treated as a catalog member; ignored for member mounts.
    #[serde(default)]
    catalog: Option<bool>,
}

impl<'de> serde::Deserialize<'de> for ManifestSystemMountTable {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawManifestSystemMountTable::deserialize(deserializer)?;
        let member = validate_mount_string::<D::Error>(raw.member, "member")?;
        let source = validate_mount_string::<D::Error>(raw.source, "source")?;
        let shared_volume = validate_mount_string::<D::Error>(raw.shared_volume, "shared_volume")?;
        let shared_cache = validate_mount_string::<D::Error>(raw.shared_cache, "shared_cache")?;
        let target = validate_mount_string::<D::Error>(raw.target, "target")?;
        let declared = [
            member.is_some(),
            source.is_some(),
            shared_volume.is_some(),
            shared_cache.is_some(),
        ]
        .into_iter()
        .filter(|set| *set)
        .count();
        if declared != 1 {
            return Err(serde::de::Error::custom(
                "structured mount must declare exactly one of `member`, `source`, `shared_volume` or `shared_cache`",
            ));
        }
        if member.is_some() && raw.catalog.is_some() {
            return Err(serde::de::Error::custom(
                "structured member mount cannot declare `catalog`; member mounts imply catalog membership",
            ));
        }
        if let Some(name) = &shared_volume {
            if !is_plain_mount_name(name) {
                return Err(serde::de::Error::custom(format!(
                    "structured mount `shared_volume` `{name}` must be a Docker volume name: \
                     letters, digits, `_`, `.` or `-`, starting with a letter or digit"
                )));
            }
        }
        if let Some(name) = &shared_cache {
            if !is_plain_mount_name(name) {
                return Err(serde::de::Error::custom(format!(
                    "structured mount `shared_cache` `{name}` must be a single path segment: \
                     letters, digits, `_`, `.` or `-`, starting with a letter or digit"
                )));
            }
        }
        if shared_volume.is_some() || shared_cache.is_some() {
            if raw.catalog == Some(true) {
                return Err(serde::de::Error::custom(
                    "structured shared mount cannot declare `catalog`; shared mounts are host state, not catalog members",
                ));
            }
            let Some(target) = target.as_deref() else {
                return Err(serde::de::Error::custom(
                    "structured `shared_volume` and `shared_cache` mounts must declare `target`",
                ));
            };
            if !target.starts_with('/')
                || target.contains(':')
                || target.split('/').any(|part| part == "..")
            {
                return Err(serde::de::Error::custom(format!(
                    "structured mount `target` `{target}` must be an absolute guest path without `..` or `:`"
                )));
            }
        }
        if raw.options.iter().any(|option| option.trim().is_empty()) {
            return Err(serde::de::Error::custom(
                "structured mount `options` entries must be non-empty strings",
            ));
        }
        Ok(Self {
            member,
            source,
            shared_volume,
            shared_cache,
            target,
            options: raw.options,
            catalog: raw.catalog.unwrap_or(false),
        })
    }
}

/// `[A-Za-z0-9][A-Za-z0-9_.-]*` with no `..`: the shape of a Docker volume name
/// and of the single path segment under `<effigy_home>/shared/`. Neither can
/// contain `/`, `\`, `:` or `~`, so neither can name a path outside its root.
fn is_plain_mount_name(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
        && !value.contains("..")
}

crate::schema::schema_from_shape!(ManifestSystemMount, SystemMountShape);
crate::schema::schema_from_shape!(ManifestSystemMountTable, RawManifestSystemMountTable);

fn validate_mount_string<E: serde::de::Error>(
    value: Option<String>,
    field: &str,
) -> Result<Option<String>, E> {
    if value.as_ref().is_some_and(|value| value.trim().is_empty()) {
        return Err(E::custom(format!(
            "structured mount `{field}` must be a non-empty string"
        )));
    }
    Ok(value)
}

impl ManifestSystemMount {
    pub fn member(&self) -> Option<&str> {
        match self {
            Self::Spec(_) => None,
            Self::Table(table) => table.member.as_deref(),
        }
    }

    pub fn source(&self) -> Option<&str> {
        match self {
            Self::Spec(spec) => spec.source(),
            Self::Table(table) => table.source.as_deref(),
        }
    }

    pub fn target(&self) -> Option<&str> {
        match self {
            Self::Spec(spec) => spec.target(),
            Self::Table(table) => table.target.as_deref(),
        }
    }

    /// The options field as the manifest wrote it.
    pub fn options_spec(&self) -> Option<&str> {
        match self {
            Self::Spec(spec) => spec.options_spec(),
            Self::Table(_) => None,
        }
    }

    pub fn is_catalog(&self) -> bool {
        match self {
            Self::Spec(_) => true,
            Self::Table(table) => table.member.is_some() || table.catalog,
        }
    }

    pub fn resolved(&self, members: &BTreeMap<String, String>) -> Result<Self, String> {
        let Self::Table(table) = self else {
            return Ok(self.clone());
        };
        let Some(member) = table.member.as_deref() else {
            return Ok(self.clone());
        };
        let source = members
            .get(member)
            .ok_or_else(|| format!("system mount references unknown catalog member `{member}`"))?;
        Ok(Self::Table(ManifestSystemMountTable {
            member: None,
            source: Some(source.clone()),
            shared_volume: None,
            shared_cache: None,
            target: table.target.clone(),
            options: table.options.clone(),
            catalog: true,
        }))
    }
}

impl PartialEq<String> for ManifestSystemMount {
    fn eq(&self, other: &String) -> bool {
        matches!(self, Self::Spec(spec) if spec.raw() == other)
    }
}

impl PartialEq<&str> for ManifestSystemMount {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Self::Spec(spec) if spec.raw() == *other)
    }
}

impl ManifestWorkspaceConfig {
    pub fn resolve_member_mounts(
        &mut self,
        members: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.mounts = self
            .mounts
            .iter()
            .map(|mount| mount.resolved(members))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(())
    }
}

#[derive(Debug, Clone, serde::Deserialize, PartialEq, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestWorkspaceContainerRef {
    Named(String),
    Inline(ManifestInlineWorkspaceContainerConfig),
}

#[derive(Debug, Clone, serde::Deserialize, Default, PartialEq, schemars::JsonSchema)]
pub struct ManifestInlineWorkspaceContainerConfig {
    /// Container image used by an inline workspace container.
    #[serde(default)]
    pub image: Option<String>,
    /// Workspace bind mount in `source:target[:options]` form; required unless the workspace sets `working_dir`.
    #[serde(default)]
    pub mount: Option<String>,
    #[serde(flatten)]
    #[schemars(with = "BTreeMap<String, serde_json::Value>")]
    pub extra: BTreeMap<String, toml::Value>,
}

/// One named container environment.
#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerConfig {
    /// Container runtime driver; Colima is the supported driver.
    #[serde(default)]
    pub driver: Option<ManifestContainerDriver>,
    /// Start the container attached in the foreground or detached in the background.
    #[serde(default)]
    pub startup: Option<ManifestContainerStartup>,
    /// Colima profile name used for this environment.
    #[serde(default)]
    pub profile: Option<String>,
    /// Compose file for a direct Compose environment, relative to the repository root.
    #[serde(default)]
    pub compose_file: Option<String>,
    /// Compose project name; defaults to a derived name.
    #[serde(default)]
    pub project_name: Option<String>,
    /// Deliberately reuse one Compose identity across linked worktrees.
    #[serde(default)]
    pub share_runtime_identity: bool,
    /// Own one Compose identity per checkout even when the checkout keeps
    /// primary-checkout behaviour. The identity's suffix is derived from the
    /// canonical checkout path, so two primary checkouts on one host never
    /// share this environment's project while repeated commands in one
    /// checkout reuse it. Runtime-scoped checkouts keep their generation
    /// token. Contradicts `share_runtime_identity`.
    #[serde(default)]
    pub checkout_scoped_identity: bool,
    /// Where this environment's `/workspace` source comes from. `checkout`, the
    /// default, binds this checkout's own host path. `staged` binds the
    /// checkout's staged source closure under the runtime profile's writable
    /// host mount whenever that profile does not share the checkout's path, so
    /// a builder the VM could not reach never compiles an empty directory.
    #[serde(default)]
    pub workspace_source: Option<String>,
    /// Borrow this environment's service data volumes from another
    /// environment: services present in both environments with the same
    /// catalog entry mount the target environment's named volumes, so the
    /// two environments see one database per checkout. Validated at manifest
    /// load; see `TaskManifest::validate`.
    #[serde(default)]
    pub data_from: Option<String>,
    /// Primary Compose service used as the workspace container target.
    #[serde(default)]
    pub primary_service: Option<String>,
    /// Catalog-backed services for this environment.
    #[serde(default)]
    pub services: BTreeMap<String, ManifestContainerServiceConfig>,
    /// Working directory inside the workspace container.
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Named exec aliases for this container environment.
    #[serde(default)]
    pub aliases: BTreeMap<String, ManifestContainerExecAliasConfig>,
    /// DNS routes published for this environment.
    #[serde(default)]
    pub dns: Option<ManifestContainerDnsConfig>,
    /// Container lifecycle policy tied to task execution.
    #[serde(default)]
    pub lifecycle: Option<ManifestContainerLifecycleConfig>,
    /// Container health check configuration.
    #[serde(default)]
    pub health: Option<ManifestContainerHealthConfig>,
    /// Secret delivery into this container environment.
    #[serde(default)]
    pub secrets: Option<ManifestContainerSecretsConfig>,
    /// Host port publishing and bind mount configuration.
    #[serde(default)]
    pub host: Option<ManifestContainerHostConfig>,
    /// Data service media and production pull configuration.
    #[serde(default)]
    pub data: Option<ManifestContainerDataConfig>,
    /// Host-side processes that follow this container's lifecycle.
    /// Each entry is started after `compose up` succeeds and stopped
    /// before `compose down`. Useful for sidecars that the containerised
    /// app depends on but that must run on the developer's host
    /// (e.g. an `autossh` SSH tunnel that needs the host's ssh_config).
    /// Crashes are restarted per the entry's `restart` policy. Output
    /// streams to `.effigy/runtime/host-processes/<container>/<name>.log`.
    #[serde(default)]
    pub host_processes: Vec<ManifestContainerHostProcess>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerSecretsConfig {
    /// Container secrets use runtime files. The explicit `runtime-files` value is optional.
    #[serde(default)]
    pub delivery: Option<ManifestContainerSecretDelivery>,
    /// Container directory for runtime secret files. Defaults to `/run/effigy/secrets`.
    #[serde(default)]
    pub runtime_dir: Option<String>,
    /// Allow declared secret values as a source for deferred requests.
    #[serde(default)]
    pub source_for_deferrals: Option<bool>,
}

impl ManifestContainerSecretsConfig {
    pub fn runtime_dir(&self) -> &str {
        self.runtime_dir
            .as_deref()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .unwrap_or(DEFAULT_CONTAINER_SECRET_RUNTIME_DIR)
    }
}

pub const DEFAULT_CONTAINER_SECRET_RUNTIME_DIR: &str = "/run/effigy/secrets";

#[derive(Debug, Clone, Copy, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestContainerSecretDelivery {
    RuntimeFiles,
}

impl<'de> serde::Deserialize<'de> for ManifestContainerSecretDelivery {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = <String as serde::Deserialize>::deserialize(deserializer)?;
        match value.as_str() {
            "runtime-files" => Ok(Self::RuntimeFiles),
            "compose-env" => Err(serde::de::Error::custom(
                "container secret delivery `compose-env` was removed; use `delivery = \"runtime-files\"` or omit `delivery`",
            )),
            _ => Err(serde::de::Error::unknown_variant(&value, &["runtime-files"])),
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerDnsConfig {
    /// Apex used for generated TCP aliases and the container host-map cookie
    /// domain. Defaults to the first resolved route's domain.
    #[serde(default)]
    pub base_domain: Option<String>,
    /// Literal DNS routes published by the gateway.
    #[serde(default)]
    pub routes: Vec<ManifestContainerDnsRouteConfig>,
    /// Sugar: a flat list of domain names that expand into routes
    /// inheriting from `domain_defaults`. Literal entries in `routes`
    /// with the same domain win over their sugar form, so power users
    /// can still override individual entries.
    #[serde(default)]
    pub domains: Vec<String>,
    /// Defaults applied to each `domains[i]` entry when expanded into
    /// a route. Ignored if `domains` is empty.
    #[serde(default)]
    pub domain_defaults: Option<ManifestContainerDnsDomainDefaults>,
}

impl ManifestContainerDnsConfig {
    /// Returns the fully resolved set of DNS routes — literal `routes`
    /// entries followed by any `domains[i]` sugar entries that aren't
    /// already covered by a literal route on the same domain. Sugar
    /// entries inherit `domain_defaults`.
    pub fn resolved_routes(&self) -> Vec<ManifestContainerDnsRouteConfig> {
        let mut resolved = self.routes.clone();
        if self.domains.is_empty() {
            return resolved;
        }
        let defaults = self.domain_defaults.clone().unwrap_or_default();
        for domain in &self.domains {
            let trimmed = domain.trim();
            if trimmed.is_empty() {
                continue;
            }
            if resolved
                .iter()
                .any(|existing| existing.domain.trim() == trimmed)
            {
                continue;
            }
            resolved.push(ManifestContainerDnsRouteConfig {
                domain: domain.clone(),
                tls: defaults.tls,
                port: defaults.port,
                service: defaults.service.clone(),
                target_host: defaults.target_host.clone(),
            });
        }
        resolved
    }
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerDnsDomainDefaults {
    /// Serve routes over TLS.
    #[serde(default)]
    pub tls: Option<bool>,
    /// Target container port for expanded routes.
    #[serde(default)]
    pub port: Option<u16>,
    /// Compose service that receives expanded routes.
    #[serde(default)]
    pub service: Option<String>,
    /// External target in `host:port` form. When set, the gateway
    /// registers the route directly against this host listener and
    /// skips the container-service resolution. Mutually exclusive
    /// with `service`.
    #[serde(default)]
    pub target_host: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerDnsRouteConfig {
    /// Domain name published by the gateway.
    pub domain: String,
    /// Serve this route over TLS.
    #[serde(default)]
    pub tls: Option<bool>,
    /// Target container port.
    #[serde(default)]
    pub port: Option<u16>,
    /// Compose service that receives this route.
    #[serde(default)]
    pub service: Option<String>,
    /// External target in `host:port` form. See `domain_defaults`.
    /// Mutually exclusive with `service` on the same route.
    #[serde(default)]
    pub target_host: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
pub struct ManifestContainerServiceConfig {
    /// Catalog entry this service instantiates.
    pub catalog: String,
    /// Optional catalog variant name.
    #[serde(default)]
    pub variant: Option<String>,
    /// Optional named service configuration.
    #[serde(default)]
    pub config: Option<String>,
    /// Share this service across environments instead of creating a per-environment instance.
    #[serde(default)]
    pub shared: Option<bool>,
    /// Size of the service's `/dev/shm`, as a Compose byte value such as
    /// `256m` or `1g`. Overrides any catalog default. Rendered as the
    /// service's `shm_size`.
    #[serde(default, deserialize_with = "deserialize_shm_size")]
    pub shm_size: Option<String>,
    #[serde(flatten)]
    #[schemars(with = "BTreeMap<String, serde_json::Value>")]
    pub params: BTreeMap<String, toml::Value>,
}

/// Whether `value` is a Compose byte value: digits with an optional
/// `b`, `k`/`kb`, `m`/`mb` or `g`/`gb` unit (case-insensitive).
pub fn is_valid_shm_size(value: &str) -> bool {
    let digits = value.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let unit = &value[digits..];
    if unit.is_empty() {
        return true;
    }
    matches!(
        unit.to_ascii_lowercase().as_str(),
        "b" | "k" | "kb" | "m" | "mb" | "g" | "gb"
    )
}

fn deserialize_shm_size<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    if let Some(raw) = value.as_deref() {
        if !is_valid_shm_size(raw) {
            return Err(serde::de::Error::custom(format!(
                "`shm_size` must be a Compose byte value such as `256m` or `1g`; found `{raw}`"
            )));
        }
    }
    Ok(value)
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestContainerExecAliasConfig {
    Service(String),
    Config(ManifestContainerExecAliasTableConfig),
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerExecAliasTableConfig {
    /// Target Compose service for the alias.
    pub service: String,
    /// Command run inside the service; defaults to the alias name.
    #[serde(default)]
    pub command: Option<String>,
}

impl ManifestContainerExecAliasConfig {
    pub fn service(&self) -> &str {
        match self {
            Self::Service(service) => service,
            Self::Config(config) => &config.service,
        }
    }

    pub fn command<'a>(&'a self, alias_name: &'a str) -> &'a str {
        match self {
            Self::Service(_) => alias_name,
            Self::Config(config) => config.command.as_deref().unwrap_or(alias_name),
        }
    }
}

#[derive(Debug, Clone, Copy, serde::Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ManifestContainerDriver {
    Colima,
}

#[derive(Debug, Clone, Copy, serde::Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ManifestContainerStartup {
    Attached,
    Detached,
}

#[derive(Debug, Clone, Copy, serde::Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestContainerOnTaskExit {
    Stop,
    LeaveRunning,
}

#[derive(Debug, Clone, Copy, serde::Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ManifestContainerShutdownMode {
    Graceful,
    Immediate,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerLifecycleConfig {
    /// What happens to the container when its owning task exits.
    #[serde(default)]
    pub on_task_exit: Option<ManifestContainerOnTaskExit>,
    /// How the container shuts down: graceful or immediate.
    #[serde(default)]
    pub shutdown: Option<ManifestContainerShutdownMode>,
    /// Seconds to wait during shutdown before detaching or forcing.
    #[serde(default)]
    pub detach_timeout_secs: Option<u64>,
}

/// A host-side process tied to a container's lifecycle.
///
/// Started after `compose up` for the parent container, stopped before
/// `compose down`. Output is appended to a per-process log file under
/// `.effigy/runtime/host-processes/<container>/<name>.log`. The kernel run
/// owns the process lifecycle; legacy PID, spec and listener records in this
/// directory are ignored and do not establish ownership.
#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerHostProcess {
    /// Stable identifier for this process. Used for its log name and
    /// kernel-run lifecycle lookup. Must be unique within the container's
    /// `host_processes` list and contain only `[A-Za-z0-9_-]` characters.
    pub name: String,
    /// Host shell command to execute. Runs under `sh -lc <run>`.
    pub run: String,
    /// Optional working directory, resolved relative to the manifest
    /// checkout. Defaults to the checkout root.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Literal environment values provided to this process. Managed
    /// dependency endpoint variables are added by Effigy.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// `required` adds the repository's declared secrets that target `tasks`
    /// to this process's environment, and to no other host process's. `env`
    /// wins over a secret of the same name.
    #[serde(default)]
    pub secrets: Option<crate::ManifestTaskSecretsMode>,
    /// Named host processes whose endpoint files this process consumes.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Bind, readiness, and route contract for an actually owned TCP listener.
    #[serde(default)]
    pub listener: Option<ManifestManagedHostListener>,
    /// Restart policy when the process exits. Defaults to `on-failure`
    /// (restart only when the exit code is non-zero). `always` restarts
    /// regardless; `never` exits the supervisor on first exit.
    #[serde(default)]
    pub restart: Option<ManifestContainerHostProcessRestart>,
    /// Delay between restart attempts, in milliseconds. Defaults to 1000.
    #[serde(default)]
    pub restart_delay_ms: Option<u64>,
    /// Signal sent during graceful shutdown. Defaults to `SIGTERM`.
    /// Accepts `SIGTERM`, `SIGINT`, `SIGHUP`, or `SIGKILL`.
    #[serde(default)]
    pub shutdown_signal: Option<String>,
    /// Seconds to wait after the shutdown signal before escalating to
    /// `SIGKILL`. Defaults to 5.
    #[serde(default)]
    pub shutdown_grace_secs: Option<u64>,
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestManagedHostListener {
    /// Loopback preference passed to the adapter. Port 0 asks the adapter and
    /// OS for a dynamic port; fixed ports must be bound strictly.
    pub bind: String,
    /// HTTP readiness probe that must succeed before the listener route is published.
    pub readiness: ManifestManagedHostListenerReadiness,
    /// Gateway route published for this listener.
    pub route: ManifestManagedHostListenerRoute,
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestManagedHostListenerReadiness {
    /// Absolute HTTP path polled for readiness.
    pub path: String,
    /// HTTP status that marks the listener ready (default 200).
    #[serde(default = "default_listener_status")]
    pub status: u16,
    /// Readiness timeout in seconds (default 60).
    #[serde(default = "default_listener_timeout_secs")]
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestManagedHostListenerRoute {
    /// Canonical gateway domain published for the listener.
    pub domain: String,
    /// Serve the listener route over TLS (default false).
    #[serde(default)]
    pub tls: bool,
}

fn default_listener_status() -> u16 {
    200
}

fn default_listener_timeout_secs() -> u64 {
    60
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ManifestContainerHostProcessRestart {
    #[default]
    OnFailure,
    Always,
    Never,
}

impl ManifestContainerHostProcessRestart {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OnFailure => "on-failure",
            Self::Always => "always",
            Self::Never => "never",
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerHealthConfig {
    /// Health check address: an `http://` URL or a `tcp://host:port` address; commands are not executed.
    #[serde(default)]
    pub check: Option<String>,
    /// Health check timeout in seconds.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerHostConfig {
    /// Host port mappings.
    #[serde(default)]
    pub ports: Vec<String>,
    /// Host bind mounts into the workspace.
    #[serde(default)]
    pub mounts: Vec<ManifestContainerHostMount>,
    /// Host address used when publishing generated compose ports.
    /// Defaults to `127.0.0.1` so generated services are only reachable
    /// from the local machine. Set to `0.0.0.0` to publish on all
    /// interfaces (previous behavior).
    #[serde(default)]
    pub publish_address: Option<String>,
    /// Derive a stable host port for every published container port from this
    /// checkout's path and probe it at `up`, instead of letting Compose assign
    /// one per start. The derived port is never recorded. Off by default.
    #[serde(default)]
    pub stable_ports: bool,
    /// Scoped host-to-guest file-event relay for this environment's bind
    /// mounts. Shorthand `fs_events = "auto"` or the table form.
    #[serde(default)]
    pub fs_events: Option<ManifestContainerFsEventsConfig>,
}

/// Whether the host-to-guest file-event relay runs for an environment.
///
/// `auto` runs it when the environment has a writable bind mount to watch,
/// `on` requires it, and `off` never runs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ManifestContainerFsEventsMode {
    #[default]
    Auto,
    On,
    Off,
}

/// The table form of `[containers.<name>.host].fs_events`.
#[derive(Debug, Clone, Default, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerFsEventsTable {
    /// Defaults to `auto`.
    #[serde(default)]
    pub mode: ManifestContainerFsEventsMode,
    /// Subpaths of the writable bind mounts to watch. Empty watches every
    /// writable bind mount.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Paths to skip, added to the built-in default ignores.
    #[serde(default)]
    pub ignore: Vec<String>,
    /// Coalescing window in milliseconds. Defaults to 100; must be greater
    /// than zero.
    #[serde(default)]
    pub debounce_ms: Option<u64>,
    /// Explicit target services for relayed events. Empty targets the
    /// primary service.
    #[serde(default)]
    pub services: Vec<String>,
}

/// `[containers.<name>.host].fs_events`, in shorthand or table form.
#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestContainerFsEventsConfig {
    /// `fs_events = "auto" | "on" | "off"`.
    Mode(ManifestContainerFsEventsMode),
    /// `[containers.<name>.host.fs_events]` with per-field settings.
    Table(ManifestContainerFsEventsTable),
}

/// A host -> container bind mount declaration on `[containers.<name>.host]`.
///
/// Two forms accepted at the manifest layer:
///
/// - **Legacy string form** — a colon-separated `host:container[:options]`
///   spec. Source must be repo-relative; absolute and `~`-prefixed paths
///   are rejected.
/// - **Structured form** — a table that opts into out-of-repo sources via
///   `external = true` and supports `${VAR}` / `~` expansion in `host`.
///
/// Both forms render down to the same internal mount string before
/// reaching the compose layer.
#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum ManifestContainerHostMount {
    /// `"host:container[:options]"` — legacy form, repo-relative only.
    Spec(String),
    /// Structured form. Use `external = true` to source the mount from
    /// outside the repo root (with `${VAR}` / `~` expansion in `host`).
    Table(ManifestContainerHostMountTable),
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerHostMountTable {
    /// Host-side path. Supports `${VAR}` (process env) and `~` expansion.
    /// Without `external = true`, must resolve to a repo-relative path
    /// under the manifest root; with `external = true`, may live
    /// anywhere on disk.
    pub host: String,
    /// Container-side mount target. Absolute path inside the container.
    pub container: String,
    /// Opt-in: source the mount from outside the repo root. Required
    /// to use absolute paths, `~` expansion, or `${VAR}` references
    /// that resolve outside the repo. Defaults to false.
    #[serde(default)]
    pub external: bool,
    /// Extra option tokens (e.g. `["ro"]`) appended after the container
    /// path in the rendered mount spec. Reserved for future use; the
    /// container layer passes them through unchanged today.
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestContainerDataConfig {
    /// Data media kinds this environment can seed or dump.
    #[serde(default)]
    pub media: Vec<String>,
    /// Production source used to pull data into this environment.
    #[serde(default)]
    pub pull_production: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, Default, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestDataConfig {
    /// Named database targets, keyed by target name.
    #[serde(default)]
    pub targets: BTreeMap<String, ManifestDataTargetConfig>,
}

#[derive(Debug, Clone, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ManifestDataTargetConfig {
    /// Compose service that hosts this database.
    pub service: String,
    /// Database name inside the service.
    pub database: String,
}

#[cfg(test)]
mod tests {
    use super::{ManifestSystemMount, ManifestSystemMountSpec};

    /// The legacy grammar decodes once into typed parts, and every accessor
    /// reads those parts rather than splitting the declaration again.
    #[test]
    fn a_legacy_mount_spec_decodes_into_typed_parts() {
        let spec = ManifestSystemMountSpec::parse("shared:/workspace-root/shared:ro,cached");
        assert_eq!(spec.raw(), "shared:/workspace-root/shared:ro,cached");
        assert_eq!(spec.source(), Some("shared"));
        assert_eq!(spec.target(), Some("/workspace-root/shared"));
        assert_eq!(spec.options_spec(), Some("ro,cached"));
        assert_eq!(spec.options_spec(), Some("ro,cached"));

        let mount = ManifestSystemMount::Spec(spec);
        assert_eq!(mount.source(), Some("shared"));
        assert_eq!(mount.target(), Some("/workspace-root/shared"));
        assert_eq!(mount.options_spec(), Some("ro,cached"));
        assert!(mount.is_catalog(), "a legacy spec is a catalog member");
    }

    /// Parts are trimmed and empty parts stay absent, so a short declaration
    /// does not invent a target or options.
    #[test]
    fn a_legacy_mount_spec_keeps_absent_parts_absent() {
        for (raw, source, target, options) in [
            ("../book", Some("../book"), None, None),
            (
                " ../book : /workspace-root/book ",
                Some("../book"),
                Some("/workspace-root/book"),
                None,
            ),
            (":/target", None, Some("/target"), None),
            ("::", None, None, None),
        ] {
            let spec = ManifestSystemMountSpec::parse(raw);
            assert_eq!(spec.source(), source, "{raw}");
            assert_eq!(spec.target(), target, "{raw}");
            assert_eq!(spec.options_spec(), options, "{raw}");
        }
    }

    /// A mount declared as a string in a manifest keeps its declaration and
    /// decodes through the same grammar as the enum accessors.
    #[test]
    fn a_manifest_string_mount_decodes_at_load() {
        let manifest = toml::from_str::<crate::TaskManifest>(
            r#"
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
working_dir = "."
mounts = ["shared:/workspace-root/shared:ro"]

[containers]
default = "web"

[containers.web]
compose_file = "compose.yml"
"#,
        )
        .expect("manifest parses");

        let workspace =
            &manifest.systems.as_ref().expect("systems").systems["dev"].workspaces["app"];
        let mount = workspace.mounts.first().expect("one mount");
        assert_eq!(mount.source(), Some("shared"));
        assert_eq!(mount.target(), Some("/workspace-root/shared"));
        assert_eq!(mount.options_spec(), Some("ro"));
        assert_eq!(
            match mount {
                ManifestSystemMount::Spec(spec) => Some(spec.raw()),
                ManifestSystemMount::Table(_) => None,
            },
            Some("shared:/workspace-root/shared:ro")
        );
    }
}
