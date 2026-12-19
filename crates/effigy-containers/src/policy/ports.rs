//! Pinned host ports.
//!
//! Host ports come from Compose or the OS unless the manifest pins one, so
//! there is nothing to allocate or release here.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_yaml::Value as YamlValue;

use super::host_ports::port_is_free;
pub use super::host_ports::{
    allocate_free_host_loopback_ports, listener_command_looks_runtime_managed, port_holder,
    PortHolder,
};
use crate::{ContainerPolicyError, EffectiveContainerPolicy};

/// The host port a `stable_ports` environment derives for a container port.
/// Re-exported so a caller can hold that port and test the pre-up gate.
pub use super::host_ports::stable_host_port;

/// The concrete host port a declared binding pins, if it pins one.
///
/// A binding is `[<publish-address>:]<host>:<container>[/proto]`. Compose's
/// `127.0.0.1::<container>` and `0:<container>` forms leave the host
/// unassigned: the OS picks it and nothing pins anything. Non-numeric container
/// specs (such as `8080:${APP_PORT}` or `8080:80-81`) still return their
/// pinned host port.
pub fn pinned_host_port(declared: &str) -> Option<u16> {
    let body = declared
        .split_once('/')
        .map_or(declared, |(prefix, _)| prefix)
        .trim();
    let mut parts = body.rsplit(':');
    let container = parts.next()?.trim();
    let host = parts.next().unwrap_or_default().trim();
    if container.is_empty() || host.is_empty() || host == "0" {
        return None;
    }
    host.parse().ok()
}

/// Parse `[<publish-address>:]<host>:<container>[/proto]` or `<container>[/proto]`
/// into `(optional_pinned_host_port, container_port)`.
///
/// An omitted, empty, or `0` host port yields `None` for the host port.
pub fn declared_binding_ports(declared: &str) -> Option<(Option<u16>, u16)> {
    let body = declared
        .split_once('/')
        .map_or(declared, |(prefix, _)| prefix)
        .trim();
    let mut parts = body.rsplit(':');
    let container_raw = parts.next()?.trim();
    if container_raw.is_empty() {
        return None;
    }
    let container = container_raw.parse::<u16>().ok()?;
    let host = pinned_host_port(declared);
    if host.is_some() {
        return Some((host, container));
    }
    let host_raw = parts.next().unwrap_or_default().trim();
    if host_raw.is_empty() || host_raw == "0" {
        Some((None, container))
    } else {
        None
    }
}

/// Refuse a manifest pin whose port another process already holds, naming the
/// holder. A port this project's own containers publish is not a conflict:
/// Compose reuses its own binding.
pub fn pinned_host_port_conflict(
    container: &str,
    declared_ports: &[String],
    owned_ports: &BTreeSet<u16>,
) -> Option<String> {
    for declared in declared_ports {
        let Some(port) = pinned_host_port(declared) else {
            continue;
        };
        if owned_ports.contains(&port) || port_is_free(port) {
            continue;
        }
        // A listener the container runtime owns is left to Compose's own bind
        // failure. Any other holder is refused, and one the inventory cannot
        // name is refused as "another process".
        let holder = port_holder(port);
        if holder.as_ref().is_some_and(PortHolder::is_runtime_managed) {
            continue;
        }
        let holder = holder
            .map(|holder| holder.describe())
            .unwrap_or_else(|| "another process".to_owned());
        return Some(format!(
            "container `{container}` pins host port {port} ({declared}), but 127.0.0.1:{port} is already held by {holder}; stop that process or change `[containers.{container}.host].ports`"
        ));
    }
    None
}

const PORT_RECOVERY_DIR: &str = ".effigy/runtime/port-recovery";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PersistedPortRecovery {
    /// Service -> container_port -> allocated host port.
    allocations: BTreeMap<String, BTreeMap<u16, u16>>,
}

impl PersistedPortRecovery {
    fn from_flat(allocations: &BTreeMap<(String, u16), u16>) -> Self {
        let mut nested: BTreeMap<String, BTreeMap<u16, u16>> = BTreeMap::new();
        for ((service, container_port), host_port) in allocations {
            nested
                .entry(service.clone())
                .or_default()
                .insert(*container_port, *host_port);
        }
        Self {
            allocations: nested,
        }
    }

    fn into_flat(self) -> BTreeMap<(String, u16), u16> {
        let mut flat = BTreeMap::new();
        for (service, ports) in self.allocations {
            for (container_port, host_port) in ports {
                flat.insert((service.clone(), container_port), host_port);
            }
        }
        flat
    }
}

fn port_recovery_paths(repo_root: &Path, project_name: &str) -> Option<(PathBuf, PathBuf)> {
    if repo_root.as_os_str().is_empty()
        || !repo_root.is_dir()
        || project_name.is_empty()
        || project_name.contains('/')
        || project_name.contains('\\')
        || project_name.contains("..")
    {
        return None;
    }
    let root = repo_root.join(PORT_RECOVERY_DIR);
    Some((
        root.join(format!("{project_name}.json")),
        root.join(project_name),
    ))
}

fn write_file_atomically(path: &Path, bytes: &[u8]) -> Result<(), ContainerPolicyError> {
    if let Ok(existing) = std::fs::read(path) {
        if existing == bytes {
            return Ok(());
        }
    }
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().ok_or_else(|| {
        ContainerPolicyError::TaskInvocation(format!(
            "port-recovery path {} has no parent directory",
            path.display()
        ))
    })?;
    std::fs::create_dir_all(parent).map_err(|error| ContainerPolicyError::Read {
        path: parent.to_path_buf(),
        error,
    })?;
    let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let temp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    if let Err(error) = std::fs::write(&temp_path, bytes) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(ContainerPolicyError::Read {
            path: temp_path,
            error,
        });
    }
    if let Err(error) = std::fs::rename(&temp_path, path) {
        let _ = std::fs::remove_file(&temp_path);
        return Err(ContainerPolicyError::Read {
            path: path.to_path_buf(),
            error,
        });
    }
    Ok(())
}

fn load_persisted_port_recovery(record_path: &Path) -> Option<BTreeMap<(String, u16), u16>> {
    let raw = std::fs::read(record_path).ok()?;
    let record: PersistedPortRecovery = serde_json::from_slice(&raw).ok()?;
    if record.allocations.is_empty() {
        return None;
    }
    Some(record.into_flat())
}

fn save_persisted_port_recovery_json(
    repo_root: &Path,
    record_path: &Path,
    allocations: &BTreeMap<(String, u16), u16>,
) -> Result<(), ContainerPolicyError> {
    let _ = effigy_core::runtime_dir::ensure_effigy_ignored_in_git_root(repo_root);
    let payload =
        serde_json::to_vec(&PersistedPortRecovery::from_flat(allocations)).map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "failed to serialize port-recovery state for {}: {error}",
                record_path.display()
            ))
        })?;
    write_file_atomically(record_path, &payload)
}

/// Remove any persisted ephemeral port recovery override and generated Compose
/// copies for `policy.project_name` under `repo_root`.
pub fn clear_ephemeral_port_recovery(repo_root: &Path, policy: &EffectiveContainerPolicy) {
    let Some((record_path, files_dir)) = port_recovery_paths(repo_root, &policy.project_name)
    else {
        return;
    };
    let _ = std::fs::remove_file(&record_path);
    let _ = std::fs::remove_dir_all(&files_dir);
}

/// RAII transaction that stages persistent per-project ephemeral port recovery
/// Compose files at stable paths under `.effigy/runtime/port-recovery/` so
/// subsequent ordinary applies keep the recovered bindings and gateway routes
/// stay live. Rolls back unapplied staged changes on drop.
#[derive(Debug)]
pub struct PortRecoveryTransaction {
    repo_root: PathBuf,
    policy: EffectiveContainerPolicy,
    baseline: Option<BTreeMap<(String, u16), u16>>,
    staged: bool,
    committed: bool,
}

impl PortRecoveryTransaction {
    /// Start a transaction anchored at whatever recovery state is currently on disk.
    pub fn begin(repo_root: &Path, policy: &EffectiveContainerPolicy) -> Self {
        let baseline = port_recovery_paths(repo_root, &policy.project_name)
            .and_then(|(record_path, _)| load_persisted_port_recovery(&record_path));
        Self {
            repo_root: repo_root.to_path_buf(),
            policy: policy.clone(),
            baseline,
            staged: false,
            committed: false,
        }
    }

    /// Return the previously persisted allocations whose bindings are still
    /// declared ephemerally in `policy.compose_files`, dropping stale entries
    /// whose ports were pinned or removed.
    pub fn active_baseline(&self) -> Result<BTreeMap<(String, u16), u16>, ContainerPolicyError> {
        let Some(baseline) = &self.baseline else {
            return Ok(BTreeMap::new());
        };
        let mut ephemeral_by_service: BTreeMap<&str, BTreeSet<u16>> = BTreeMap::new();
        let mut active = BTreeMap::new();
        for ((service, container_port), host_port) in baseline {
            let ports = match ephemeral_by_service.entry(service.as_str()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let discovered = service_ephemeral_container_ports(&self.policy, service)?
                        .into_iter()
                        .collect();
                    entry.insert(discovered)
                }
            };
            if ports.contains(container_port) {
                active.insert((service.clone(), *container_port), *host_port);
            }
        }
        Ok(active)
    }

    /// Write deterministic recovery Compose files for `allocations` at the
    /// project's stable recovery path and record them as the staged override.
    pub fn stage(
        &mut self,
        allocations: &BTreeMap<(String, u16), u16>,
    ) -> Result<Vec<PathBuf>, ContainerPolicyError> {
        let Some((record_path, files_dir)) =
            port_recovery_paths(&self.repo_root, &self.policy.project_name)
        else {
            return Err(ContainerPolicyError::TaskInvocation(format!(
                "cannot persist ephemeral port recovery for project `{}` under {}",
                self.policy.project_name,
                self.repo_root.display()
            )));
        };
        let _ = effigy_core::runtime_dir::ensure_effigy_ignored_in_git_root(&self.repo_root);
        let (rewrote_any, compose_files) =
            write_recovery_compose_files_into(&files_dir, &self.policy, allocations)?;
        if !rewrote_any {
            return Err(ContainerPolicyError::TaskInvocation(
                "ephemeral port recovery matched no ephemeral bindings in compose files".to_owned(),
            ));
        }
        save_persisted_port_recovery_json(&self.repo_root, &record_path, allocations)?;
        self.staged = true;
        Ok(compose_files)
    }

    /// Advance the rollback baseline after Compose has actually applied `allocations`.
    pub fn record_applied(&mut self, allocations: &BTreeMap<(String, u16), u16>) {
        self.baseline = Some(allocations.clone());
    }

    /// Keep the staged/applied recovery state after the recovery loop succeeds.
    pub fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for PortRecoveryTransaction {
    fn drop(&mut self) {
        if self.committed || !self.staged {
            return;
        }
        let Some((record_path, files_dir)) =
            port_recovery_paths(&self.repo_root, &self.policy.project_name)
        else {
            return;
        };
        match &self.baseline {
            Some(previous) => {
                if let Ok((true, _)) =
                    write_recovery_compose_files_into(&files_dir, &self.policy, previous)
                {
                    let _ =
                        save_persisted_port_recovery_json(&self.repo_root, &record_path, previous);
                } else {
                    clear_ephemeral_port_recovery(&self.repo_root, &self.policy);
                }
            }
            None => clear_ephemeral_port_recovery(&self.repo_root, &self.policy),
        }
    }
}

/// If `policy.project_name` has persisted ephemeral port recovery allocations
/// that still match ephemeral bindings in `policy.compose_files`, materialize
/// (or reuse unchanged) the stable recovery Compose files and return them.
///
/// Stale records whose bindings were pinned or removed in the source Compose
/// files are cleared and return `Ok(None)`.
pub fn resolved_ephemeral_port_recovery_compose_files(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<Option<Vec<PathBuf>>, ContainerPolicyError> {
    if policy.compose_files.is_empty() {
        return Ok(None);
    }
    let Some((record_path, files_dir)) = port_recovery_paths(repo_root, &policy.project_name)
    else {
        return Ok(None);
    };
    let Some(allocations) = load_persisted_port_recovery(&record_path) else {
        return Ok(None);
    };
    let (rewrote_any, compose_files) =
        write_recovery_compose_files_into(&files_dir, policy, &allocations)?;
    if !rewrote_any {
        clear_ephemeral_port_recovery(repo_root, policy);
        return Ok(None);
    }
    Ok(Some(compose_files))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedComposePort {
    host_ip: Option<String>,
    host_port: Option<u16>,
    container_port: u16,
    protocol: Option<String>,
}

fn parse_compose_port_entry(entry: &YamlValue) -> Option<ParsedComposePort> {
    match entry {
        YamlValue::Number(number) => {
            let container_port = u16::try_from(number.as_u64()?).ok()?;
            Some(ParsedComposePort {
                host_ip: None,
                host_port: None,
                container_port,
                protocol: None,
            })
        }
        YamlValue::String(raw) => {
            let (body, protocol) = match raw.split_once('/') {
                Some((body, proto)) => {
                    let proto = proto.trim();
                    let protocol = (!proto.is_empty()).then(|| proto.to_owned());
                    (body.trim(), protocol)
                }
                None => (raw.trim(), None),
            };
            let segments: Vec<&str> = body.split(':').collect();
            let parse_host = |raw_host: &str| -> Option<Option<u16>> {
                let trimmed = raw_host.trim();
                if trimmed.is_empty() || trimmed == "0" {
                    Some(None)
                } else {
                    trimmed.parse::<u16>().ok().map(Some)
                }
            };
            match segments.as_slice() {
                [container] => Some(ParsedComposePort {
                    host_ip: None,
                    host_port: None,
                    container_port: container.trim().parse::<u16>().ok()?,
                    protocol,
                }),
                [host, container] => Some(ParsedComposePort {
                    host_ip: None,
                    host_port: parse_host(host)?,
                    container_port: container.trim().parse::<u16>().ok()?,
                    protocol,
                }),
                [host_ip, host, container] => {
                    let ip = host_ip.trim();
                    Some(ParsedComposePort {
                        host_ip: (!ip.is_empty()).then(|| ip.to_owned()),
                        host_port: parse_host(host)?,
                        container_port: container.trim().parse::<u16>().ok()?,
                        protocol,
                    })
                }
                _ => None,
            }
        }
        YamlValue::Mapping(mapping) => {
            let text = |key: &str| match mapping.get(key) {
                Some(YamlValue::Number(number)) => Some(number.to_string()),
                Some(YamlValue::String(value)) => Some(value.clone()),
                _ => None,
            };
            let container_port = text("target")?.trim().parse::<u16>().ok()?;
            let host_port = match text("published") {
                None => None,
                Some(raw) => {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() || trimmed == "0" {
                        None
                    } else {
                        Some(trimmed.parse::<u16>().ok()?)
                    }
                }
            };
            let host_ip = text("host_ip")
                .map(|ip| ip.trim().to_owned())
                .filter(|ip| !ip.is_empty());
            let protocol = text("protocol")
                .map(|proto| proto.trim().to_owned())
                .filter(|proto| !proto.is_empty());
            Some(ParsedComposePort {
                host_ip,
                host_port,
                container_port,
                protocol,
            })
        }
        _ => None,
    }
}

fn read_raw_compose_file(
    policy: &EffectiveContainerPolicy,
    path: &Path,
) -> Result<String, ContainerPolicyError> {
    if let Some(render) = &policy.render {
        if let Ok(name) = path.strip_prefix(&render.path) {
            let key = name.to_string_lossy().replace('\\', "/");
            if let Some(bytes) = render.closure.files().get(&key) {
                return String::from_utf8(bytes.clone()).map_err(|error| {
                    ContainerPolicyError::TaskInvocation(format!(
                        "compose file {} is not UTF-8: {error}",
                        path.display()
                    ))
                });
            }
        }
    }
    std::fs::read_to_string(path).map_err(|error| ContainerPolicyError::Read {
        path: path.into(),
        error,
    })
}

/// Whether any service in `policy.compose_files` publishes at least one
/// ephemeral port (without a fixed non-zero host port).
pub fn policy_has_ephemeral_published_ports(
    policy: &EffectiveContainerPolicy,
) -> Result<bool, ContainerPolicyError> {
    for path in &policy.compose_files {
        let raw = read_raw_compose_file(policy, path)?;
        let document: YamlValue = serde_yaml::from_str(&raw).map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "failed to parse compose file {} while checking for ephemeral ports: {error}",
                path.display()
            ))
        })?;
        let Some(services) = document.get("services").and_then(YamlValue::as_mapping) else {
            continue;
        };
        for service in services.keys().filter_map(YamlValue::as_str) {
            if !service_ephemeral_container_ports(policy, service)?.is_empty() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn resolve_relative_compose_path(source_dir: &Path, raw: &str) -> String {
    if raw.contains('$') {
        return raw.to_owned();
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return raw.to_owned();
    }
    source_dir.join(path).to_string_lossy().into_owned()
}

fn resolve_relative_compose_references(document: &mut YamlValue, source_dir: &Path) {
    if let Some(include) = document
        .get_mut("include")
        .and_then(YamlValue::as_sequence_mut)
    {
        for entry in include.iter_mut() {
            match entry {
                YamlValue::String(raw) => {
                    *raw = resolve_relative_compose_path(source_dir, raw);
                }
                YamlValue::Mapping(mapping) => match mapping.get_mut("path") {
                    Some(YamlValue::String(raw)) => {
                        *raw = resolve_relative_compose_path(source_dir, raw);
                    }
                    Some(YamlValue::Sequence(paths)) => {
                        for path in paths.iter_mut() {
                            if let YamlValue::String(raw) = path {
                                *raw = resolve_relative_compose_path(source_dir, raw);
                            }
                        }
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
    if let Some(services) = document
        .get_mut("services")
        .and_then(YamlValue::as_mapping_mut)
    {
        for body in services.values_mut().filter_map(YamlValue::as_mapping_mut) {
            if let Some(YamlValue::String(file)) = body
                .get_mut("extends")
                .and_then(YamlValue::as_mapping_mut)
                .and_then(|extends| extends.get_mut("file"))
            {
                *file = resolve_relative_compose_path(source_dir, file);
            }
        }
    }
}

/// Return the container ports that `service` publishes ephemerally (without a
/// fixed non-zero host port) across `policy.compose_files`.
pub fn service_ephemeral_container_ports(
    policy: &EffectiveContainerPolicy,
    service: &str,
) -> Result<Vec<u16>, ContainerPolicyError> {
    let mut ephemeral = BTreeSet::new();
    let mut explicit = BTreeSet::new();
    for path in &policy.compose_files {
        let raw = read_raw_compose_file(policy, path)?;
        let document: YamlValue = serde_yaml::from_str(&raw).map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "failed to parse compose file {} while inspecting service `{service}` ports: {error}",
                path.display()
            ))
        })?;
        let Some(ports) = document
            .get("services")
            .and_then(YamlValue::as_mapping)
            .and_then(|services| services.get(service))
            .and_then(YamlValue::as_mapping)
            .and_then(|body| body.get("ports"))
            .and_then(YamlValue::as_sequence)
        else {
            continue;
        };
        for entry in ports {
            let Some(parsed) = parse_compose_port_entry(entry) else {
                continue;
            };
            if parsed.host_port.is_some() {
                explicit.insert(parsed.container_port);
            } else {
                ephemeral.insert(parsed.container_port);
            }
        }
    }
    Ok(ephemeral
        .into_iter()
        .filter(|port| !explicit.contains(port))
        .collect())
}

/// Whether `service` publishes `container_port` ephemerally (without a fixed
/// non-zero host port) in `policy.compose_files`.
pub fn service_publishes_ephemeral_container_port(
    policy: &EffectiveContainerPolicy,
    service: &str,
    container_port: u16,
) -> Result<bool, ContainerPolicyError> {
    Ok(service_ephemeral_container_ports(policy, service)?.contains(&container_port))
}

fn rewrite_compose_port_entry(entry: &mut YamlValue, parsed: &ParsedComposePort, host_port: u16) {
    let host_ip = parsed.host_ip.as_deref().unwrap_or("127.0.0.1");
    match entry {
        YamlValue::Mapping(mapping) => {
            mapping.insert(
                YamlValue::String("published".to_owned()),
                YamlValue::String(host_port.to_string()),
            );
            mapping
                .entry(YamlValue::String("host_ip".to_owned()))
                .or_insert_with(|| YamlValue::String(host_ip.to_owned()));
        }
        YamlValue::String(_) | YamlValue::Number(_) => {
            let mut formatted = format!("{host_ip}:{host_port}:{}", parsed.container_port);
            if let Some(protocol) = parsed.protocol.as_deref() {
                formatted.push('/');
                formatted.push_str(protocol);
            }
            *entry = YamlValue::String(formatted);
        }
        _ => {}
    }
}

fn write_recovery_compose_files_into(
    dir: &Path,
    policy: &EffectiveContainerPolicy,
    allocations: &BTreeMap<(String, u16), u16>,
) -> Result<(bool, Vec<PathBuf>), ContainerPolicyError> {
    std::fs::create_dir_all(dir).map_err(|error| ContainerPolicyError::Read {
        path: dir.to_path_buf(),
        error,
    })?;
    let mut rewrote_any = false;
    let mut compose_files = Vec::with_capacity(policy.compose_files.len());
    for (index, source_path) in policy.compose_files.iter().enumerate() {
        let raw = read_raw_compose_file(policy, source_path)?;
        let mut document: YamlValue = serde_yaml::from_str(&raw).map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "failed to parse compose file {} for ephemeral port recovery: {error}",
                source_path.display()
            ))
        })?;
        if let Some(services) = document
            .get_mut("services")
            .and_then(YamlValue::as_mapping_mut)
        {
            for ((service, container_port), allocated_host_port) in allocations {
                let Some(ports) = services
                    .get_mut(service.as_str())
                    .and_then(YamlValue::as_mapping_mut)
                    .and_then(|body| body.get_mut("ports"))
                    .and_then(YamlValue::as_sequence_mut)
                else {
                    continue;
                };
                for entry in ports.iter_mut() {
                    let Some(parsed) = parse_compose_port_entry(entry) else {
                        continue;
                    };
                    if parsed.host_port.is_none() && parsed.container_port == *container_port {
                        rewrite_compose_port_entry(entry, &parsed, *allocated_host_port);
                        rewrote_any = true;
                    }
                }
            }
        }
        if let Some(source_dir) = source_path
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
        {
            resolve_relative_compose_references(&mut document, source_dir);
        }
        let rendered = serde_yaml::to_string(&document).map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "failed to serialize port-recovery compose file for {}: {error}",
                source_path.display()
            ))
        })?;
        let file_name = source_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("compose.yml");
        let target_path = dir.join(format!("{index}-{file_name}"));
        write_file_atomically(&target_path, rendered.as_bytes())?;
        compose_files.push(target_path);
    }
    Ok((rewrote_any, compose_files))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_os_assigned_binding_pins_nothing() {
        assert_eq!(pinned_host_port("127.0.0.1::80"), None);
        assert_eq!(pinned_host_port("::80"), None);
        assert_eq!(pinned_host_port("18080:80"), Some(18080));
        assert_eq!(pinned_host_port("127.0.0.1:18080:80"), Some(18080));
    }

    #[test]
    fn uncontended_pins_are_never_a_conflict() {
        // An OS-assigned binding pins nothing, so it can never collide.
        assert_eq!(
            pinned_host_port_conflict("web", &["127.0.0.1::80".to_owned()], &BTreeSet::new()),
            None
        );

        // A pin this project already publishes is owned, not a conflict.
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("reserve a port held by this test");
        let port = listener.local_addr().expect("bound address").port();
        let owned = BTreeSet::from([port]);

        assert_eq!(
            pinned_host_port_conflict("web", &[format!("127.0.0.1:{port}:80")], &owned),
            None
        );
        drop(listener);
    }

    #[test]
    fn a_pinned_port_that_another_process_holds_names_the_holder() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("reserve a port held by this test");
        let port = listener.local_addr().expect("bound address").port();

        let message =
            pinned_host_port_conflict("web", &[format!("127.0.0.1:{port}:80")], &BTreeSet::new())
                .expect("a held pin is a conflict");

        // Every stable segment of the refusal is exact; only the lsof-derived
        // holder name depends on the host (this test binary when `lsof` runs,
        // otherwise the documented fallback).
        let head = format!(
            "container `web` pins host port {port} (127.0.0.1:{port}:80), but 127.0.0.1:{port} is already held by "
        );
        let tail = "; stop that process or change `[containers.web.host].ports`";
        let holder = message
            .strip_prefix(head.as_str())
            .and_then(|rest| rest.strip_suffix(tail))
            .expect(
                "the refusal names the container, port, declaration and remediation: {message}",
            );
        // This process is the holder, so the refusal names it by pid.
        assert!(
            holder.ends_with(&format!("(pid {})", std::process::id())),
            "the refusal names its holder by pid: {holder:?}"
        );
        drop(listener);
    }

    /// A real loopback listener started under `argv0` with `marker` among its
    /// arguments, the way a process presents its own name. It listens until the
    /// test drops it.
    struct NamedListener {
        child: std::process::Child,
        port: u16,
    }

    impl NamedListener {
        fn start(argv0: &str, marker: &str) -> Self {
            use std::io::{BufRead, BufReader};
            use std::os::unix::process::CommandExt;
            // perl is a native binary on macOS and Linux. A Python shim on macOS
            // re-executes the real interpreter, which drops the name set here.
            let script = "use IO::Socket::INET;\n\
                $| = 1;\n\
                my $s = IO::Socket::INET->new(LocalAddr => '127.0.0.1:0', Listen => 5, ReuseAddr => 1) or die \"listen: $!\";\n\
                print $s->sockport, \"\\n\";\n\
                sleep 60;";
            let mut child = std::process::Command::new("perl")
                .arg0(argv0)
                .arg("-e")
                .arg(script)
                .arg(marker)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("start a loopback listener");
            let stdout = child.stdout.take().expect("listener stdout");
            let mut line = String::new();
            BufReader::new(stdout)
                .read_line(&mut line)
                .expect("the listener reports its port");
            let port = line.trim().parse().expect("a port number");
            Self { child, port }
        }
    }

    impl Drop for NamedListener {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// A host process whose command line carries a runtime word is still a
    /// foreign listener, so the pre-up gate refuses its port (effigy#1277).
    #[test]
    fn a_foreign_listener_with_a_runtime_word_in_its_arguments_still_conflicts() {
        let listener = NamedListener::start("python3", "/work/docker-project/server.py");
        let holder = port_holder(listener.port).expect("the inventory names the listener");
        assert!(!holder.is_runtime_managed(), "{holder:?}");
        let conflict =
            pinned_host_port_conflict("web", &[format!("{}:80", listener.port)], &BTreeSet::new());
        assert!(conflict.is_some(), "a foreign listener is refused");
    }

    /// A listener the runtime owns presents itself as `docker-proxy`, the name a
    /// real publisher has, and is left to Compose's own bind failure.
    #[test]
    fn a_runtime_proxy_on_the_pinned_port_is_left_to_compose() {
        let listener = NamedListener::start("docker-proxy", "matrix");
        let holder = port_holder(listener.port).expect("the inventory names the listener");
        assert!(holder.is_runtime_managed(), "{holder:?}");
        assert_eq!(
            pinned_host_port_conflict("web", &[format!("{}:80", listener.port)], &BTreeSet::new(),),
            None
        );
    }

    /// A derived or explicit host port reaches this gate as `host:container`
    /// (the same shape as a pin), so a foreign holder is caught before `up`
    /// (effigy#1277).
    #[test]
    fn a_derived_host_port_held_by_another_process_is_a_conflict() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .expect("reserve a port held by this test");
        let port = listener.local_addr().expect("bound address").port();

        let message =
            pinned_host_port_conflict("silo", &[format!("{port}:9000")], &BTreeSet::new())
                .expect("a derived port another process holds is a conflict");
        assert!(
            message.contains(&format!("pins host port {port} ({port}:9000)")),
            "{message}"
        );

        // The same derived port is fine when this project's own container holds it.
        assert_eq!(
            pinned_host_port_conflict("silo", &[format!("{port}:9000")], &BTreeSet::from([port]),),
            None
        );
        drop(listener);
    }

    #[test]
    fn ephemeral_port_inspection_and_recovery_rewrite_only_ephemeral_mappings() {
        let repo = tempfile::tempdir().expect("temp repo");
        let compose_path = repo.path().join("docker-compose.yml");
        std::fs::write(
            &compose_path,
            r#"services:
  mailpit:
    image: axllent/mailpit
    ports:
      - "127.0.0.1::1025"
      - "127.0.0.1::8025"
  web:
    image: nginx
    ports:
      - "127.0.0.1:18080:80"
"#,
        )
        .expect("write compose");

        let mut policy = crate::policy::model::test_policy(repo.path());
        policy.compose_files = vec![compose_path];

        assert_eq!(
            service_ephemeral_container_ports(&policy, "mailpit").expect("mailpit ports"),
            vec![1025, 8025]
        );
        assert!(
            service_publishes_ephemeral_container_port(&policy, "mailpit", 8025)
                .expect("mailpit 8025")
        );
        assert!(
            !service_publishes_ephemeral_container_port(&policy, "web", 80)
                .expect("web 80 is explicit")
        );

        let allocations = BTreeMap::from([
            (("mailpit".to_owned(), 1025), 51025),
            (("mailpit".to_owned(), 8025), 58025),
        ]);
        let mut tx = PortRecoveryTransaction::begin(repo.path(), &policy);
        let staged = tx.stage(&allocations).expect("stage recovery files");
        let rewritten = std::fs::read_to_string(&staged[0]).expect("read rewritten");
        assert!(rewritten.contains("127.0.0.1:51025:1025"), "{rewritten}");
        assert!(rewritten.contains("127.0.0.1:58025:8025"), "{rewritten}");
        assert!(rewritten.contains("127.0.0.1:18080:80"), "{rewritten}");

        // Dropping an uncommitted transaction rolls back cleanly.
        drop(tx);
        assert_eq!(
            resolved_ephemeral_port_recovery_compose_files(repo.path(), &policy)
                .expect("resolve after rollback"),
            None
        );

        // Committing persists the exact path/bytes across ordinary resolves,
        // and clearing removes them.
        let mut tx = PortRecoveryTransaction::begin(repo.path(), &policy);
        let staged = tx.stage(&allocations).expect("stage again");
        tx.record_applied(&allocations);
        tx.commit();
        assert_eq!(
            resolved_ephemeral_port_recovery_compose_files(repo.path(), &policy)
                .expect("resolve committed"),
            Some(staged.clone())
        );

        // Updating the source Compose file to pin the ports drops the stale record.
        let pinned_source = r#"services:
  mailpit:
    image: axllent/mailpit
    ports:
      - "127.0.0.1:21025:1025"
      - "127.0.0.1:28025:8025"
"#;
        std::fs::write(&policy.compose_files[0], pinned_source).expect("rewrite pinned compose");
        assert_eq!(
            resolved_ephemeral_port_recovery_compose_files(repo.path(), &policy)
                .expect("stale record cleared when ports are pinned"),
            None
        );
        assert!(
            !staged[0].exists(),
            "stale recovery files should be removed"
        );
    }

    #[test]
    fn port_recovery_transaction_keeps_previously_applied_state_when_later_retry_fails() {
        let repo = tempfile::tempdir().expect("temp repo");
        let compose_path = repo.path().join("docker-compose.yml");
        std::fs::write(
            &compose_path,
            r#"services:
  mailpit:
    image: axllent/mailpit
    ports:
      - "127.0.0.1::8025"
  silo:
    image: minio/minio
    ports:
      - "127.0.0.1::9000"
"#,
        )
        .expect("write compose");
        let mut policy = crate::policy::model::test_policy(repo.path());
        policy.compose_files = vec![compose_path];

        let first = BTreeMap::from([(("mailpit".to_owned(), 8025), 58025)]);
        let second = BTreeMap::from([
            (("mailpit".to_owned(), 8025), 58025),
            (("silo".to_owned(), 9000), 59000),
        ]);
        let mut tx = PortRecoveryTransaction::begin(repo.path(), &policy);
        let _ = tx.stage(&first).expect("stage first");
        tx.record_applied(&first);
        let _ = tx.stage(&second).expect("stage second");
        // Drop without commit or record_applied(&second): rolls back to `first`.
        drop(tx);

        let files = resolved_ephemeral_port_recovery_compose_files(repo.path(), &policy)
            .expect("resolve rolled back")
            .expect("first applied state preserved");
        let rendered = std::fs::read_to_string(&files[0]).expect("read rendered");
        assert!(rendered.contains("127.0.0.1:58025:8025"), "{rendered}");
        assert!(rendered.contains("127.0.0.1::9000"), "{rendered}");

        clear_ephemeral_port_recovery(repo.path(), &policy);
        assert_eq!(
            resolved_ephemeral_port_recovery_compose_files(repo.path(), &policy)
                .expect("resolve after clear"),
            None
        );
    }

    #[test]
    fn pinned_host_port_preserves_non_numeric_container_specs() {
        assert_eq!(pinned_host_port("8080:${APP_PORT}"), Some(8080));
        assert_eq!(pinned_host_port("127.0.0.1:8080:${APP_PORT}"), Some(8080));
        assert_eq!(pinned_host_port("8080:80-81"), Some(8080));
        assert_eq!(pinned_host_port("8080:80/tcp"), Some(8080));
        assert_eq!(pinned_host_port("0:80"), None);
        assert_eq!(pinned_host_port("127.0.0.1:0:80"), None);
        assert_eq!(declared_binding_ports("8080:${APP_PORT}"), None);
        assert_eq!(declared_binding_ports("127.0.0.1:0:80"), Some((None, 80)));
    }

    #[test]
    fn policy_ephemeral_detection_distinguishes_pinned_and_ephemeral_stacks() {
        let repo = tempfile::tempdir().expect("temp repo");
        let pinned_path = repo.path().join("pinned.yml");
        std::fs::write(
            &pinned_path,
            "services:\n  web:\n    image: nginx\n    ports:\n      - \"127.0.0.1:18080:80\"\n",
        )
        .expect("write pinned compose");
        let mut policy = crate::policy::model::test_policy(repo.path());
        policy.compose_files = vec![pinned_path];
        assert!(!policy_has_ephemeral_published_ports(&policy).expect("pinned only"));

        let ephemeral_path = repo.path().join("ephemeral.yml");
        std::fs::write(
            &ephemeral_path,
            "services:\n  mailpit:\n    image: axllent/mailpit\n    ports:\n      - \"127.0.0.1::8025\"\n",
        )
        .expect("write ephemeral compose");
        policy.compose_files = vec![ephemeral_path];
        assert!(policy_has_ephemeral_published_ports(&policy).expect("has ephemeral"));
    }

    #[test]
    fn recovery_compose_files_resolve_relative_include_and_extends_paths() {
        let repo = tempfile::tempdir().expect("temp repo");
        let subdir = repo.path().join("infra");
        std::fs::create_dir_all(&subdir).expect("create infra");
        let compose_path = subdir.join("compose.yml");
        std::fs::write(
            &compose_path,
            r#"include:
  - ./base.yml
  - path: ../shared/net.yml
  - path:
      - ./extra.yml
      - /abs/keep.yml
      - ${VAR_COMPOSE}
services:
  mailpit:
    extends:
      file: ./templates/mailpit.yml
      service: mailpit
    ports:
      - "127.0.0.1::8025"
  other:
    extends:
      file: /abs/other.yml
      service: other
"#,
        )
        .expect("write compose");

        let mut policy = crate::policy::model::test_policy(repo.path());
        policy.compose_files = vec![compose_path];
        let allocations = BTreeMap::from([(("mailpit".to_owned(), 8025), 58025)]);
        let mut tx = PortRecoveryTransaction::begin(repo.path(), &policy);
        let staged = tx.stage(&allocations).expect("stage");
        let doc: YamlValue =
            serde_yaml::from_str(&std::fs::read_to_string(&staged[0]).expect("read"))
                .expect("parse yaml");

        assert_eq!(
            doc["include"][0].as_str(),
            Some(subdir.join("./base.yml").to_string_lossy().as_ref())
        );
        assert_eq!(
            doc["include"][1]["path"].as_str(),
            Some(subdir.join("../shared/net.yml").to_string_lossy().as_ref())
        );
        assert_eq!(
            doc["include"][2]["path"][0].as_str(),
            Some(subdir.join("./extra.yml").to_string_lossy().as_ref())
        );
        assert_eq!(doc["include"][2]["path"][1].as_str(), Some("/abs/keep.yml"));
        assert_eq!(
            doc["include"][2]["path"][2].as_str(),
            Some("${VAR_COMPOSE}")
        );
        assert_eq!(
            doc["services"]["mailpit"]["extends"]["file"].as_str(),
            Some(
                subdir
                    .join("./templates/mailpit.yml")
                    .to_string_lossy()
                    .as_ref()
            )
        );
        assert_eq!(
            doc["services"]["other"]["extends"]["file"].as_str(),
            Some("/abs/other.yml")
        );
    }
}
