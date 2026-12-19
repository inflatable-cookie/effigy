//! Pinned host ports.
//!
//! Host ports come from Compose or the OS unless the manifest pins one, so
//! there is nothing to allocate or release here.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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
/// A binding is `[<publish-address>:]<host>:<container>`. Compose's
/// `127.0.0.1::<container>` form leaves the host empty: the OS assigns it and
/// nothing pins anything.
pub fn pinned_host_port(declared: &str) -> Option<u16> {
    declared_binding_ports(declared).and_then(|(host, _)| host)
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
    let host_raw = parts.next().unwrap_or_default().trim();
    if host_raw.is_empty() || host_raw == "0" {
        return Some((None, container));
    }
    let host = host_raw.parse::<u16>().ok()?;
    Some((Some(host), container))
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

/// Temporary Compose files rewritten with host-verified free loopback ports
/// for colliding ephemeral bindings. Dropped as soon as `compose up` finishes.
#[derive(Debug)]
pub struct EphemeralPortRecoveryFiles {
    _dir: RecoveryDir,
    pub compose_files: Vec<PathBuf>,
}

#[derive(Debug)]
struct RecoveryDir {
    path: PathBuf,
}

impl RecoveryDir {
    fn create(
        repo_root: &Path,
        policy: &EffectiveContainerPolicy,
    ) -> Result<Self, ContainerPolicyError> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let parent = if let Some(plan) = crate::artifact_source::policy_stage(policy)? {
            plan.stage_root.join("port-recovery")
        } else if repo_root.is_dir() {
            let _ = effigy_core::runtime_dir::ensure_effigy_ignored_in_git_root(repo_root);
            repo_root
                .join(".effigy")
                .join("runtime")
                .join("port-recovery")
        } else {
            std::env::temp_dir().join("effigy-port-recovery")
        };
        std::fs::create_dir_all(&parent).map_err(|error| ContainerPolicyError::Read {
            path: parent.clone(),
            error,
        })?;
        for _ in 0..32 {
            let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!("run-{}-{seq}", std::process::id()));
            match std::fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(ContainerPolicyError::Read {
                        path: candidate,
                        error,
                    })
                }
            }
        }
        Err(ContainerPolicyError::TaskInvocation(format!(
            "unable to create temporary port-recovery directory under {}",
            parent.display()
        )))
    }
}

impl Drop for RecoveryDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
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

/// Write temporary copies of `policy.compose_files` where ephemeral port
/// bindings in `allocations` (`(service, container_port) -> host_port`) are
/// replaced with explicit host-verified loopback bindings.
pub fn materialize_ephemeral_port_recovery_compose_files(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    allocations: &BTreeMap<(String, u16), u16>,
) -> Result<EphemeralPortRecoveryFiles, ContainerPolicyError> {
    let dir = RecoveryDir::create(repo_root, policy)?;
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
                    }
                }
            }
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
        let target_path = dir.path.join(format!("{index}-{file_name}"));
        std::fs::write(&target_path, rendered).map_err(|error| ContainerPolicyError::Read {
            path: target_path.clone(),
            error,
        })?;
        compose_files.push(target_path);
    }
    Ok(EphemeralPortRecoveryFiles {
        _dir: dir,
        compose_files,
    })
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
        let recovery =
            materialize_ephemeral_port_recovery_compose_files(repo.path(), &policy, &allocations)
                .expect("materialize recovery files");
        let rewritten =
            std::fs::read_to_string(&recovery.compose_files[0]).expect("read rewritten");
        assert!(rewritten.contains("127.0.0.1:51025:1025"), "{rewritten}");
        assert!(rewritten.contains("127.0.0.1:58025:8025"), "{rewritten}");
        assert!(rewritten.contains("127.0.0.1:18080:80"), "{rewritten}");

        let recovery_dir = recovery.compose_files[0]
            .parent()
            .expect("recovery parent")
            .to_path_buf();
        assert!(recovery_dir.is_dir());
        drop(recovery);
        assert!(
            !recovery_dir.exists(),
            "recovery directory should clean up on drop"
        );
    }
}
