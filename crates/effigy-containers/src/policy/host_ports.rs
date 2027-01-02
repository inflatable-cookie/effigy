//! Host ports for bindings that must exist before `up`.
//!
//! Ordinary container ports are assigned by the OS or Compose
//! (`127.0.0.1::<container-port>`) and read back after `up`. A binding whose
//! value must be known before the stack starts - a shared data service, or a
//! service that opted into `stable_ports` - derives its port from a hash of
//! its owner path instead. The derivation reads nothing but its own inputs: a
//! port is never probed, so an unchanged plan renders an unchanged stack and a
//! re-up recreates nothing. If a derived port is taken, the runtime's bind
//! failure names it and the caller reports that.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener};

use sha2::{Digest, Sha256};

use crate::ContainerPolicyError;

/// First port a derived binding may take. Above the ephemeral range's usual
/// low end, below the ports a developer is likely to hard-code.
const STABLE_BASE: u16 = 20000;

/// How many ports above the derived candidate are candidates for the next
/// unused binding in the same plan.
const STABLE_SPAN: u16 = 1000;

/// Maximum kernel ephemeral bind attempts per requested host-verified port.
const MAX_EPHEMERAL_ALLOC_ATTEMPTS: usize = 64;

/// A stable host port for `owner`'s `container_port` binding.
///
/// The candidate comes from the owner path and container port, so the same
/// checkout asks for the same port every time. `taken` carries the ports a
/// caller has already handed out in this plan, so two bindings never collide.
pub fn stable_host_port(owner: &str, container_port: u16, taken: &mut Vec<u16>) -> u16 {
    let digest = Sha256::digest(format!("{owner}\u{0}{container_port}").as_bytes());
    let offset = u16::from_be_bytes([digest[0], digest[1]]) % STABLE_SPAN;
    let start = STABLE_BASE + offset;
    for step in 0..STABLE_SPAN {
        let candidate = STABLE_BASE + (start - STABLE_BASE + step) % STABLE_SPAN;
        if !taken.contains(&candidate) {
            taken.push(candidate);
            return candidate;
        }
    }
    STABLE_BASE
}

/// Whether this process can bind `127.0.0.1:port`.
pub fn port_is_free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// Allocate `count` distinct host-verified free loopback ports on `127.0.0.1`,
/// avoiding every port in `avoid` and any port with an active TCP listener.
///
/// Listeners stay open until every requested port is selected so two ports in
/// the same batch never collide, then drop before the caller passes them to
/// Compose.
pub fn allocate_free_host_loopback_ports(
    count: usize,
    avoid: &BTreeSet<u16>,
) -> Result<Vec<u16>, ContainerPolicyError> {
    if count == 0 {
        return Ok(Vec::new());
    }
    let mut seen = avoid.clone();
    let mut held = Vec::with_capacity(count);
    let mut blocked = Vec::new();
    let mut ports = Vec::with_capacity(count);

    for _ in 0..count {
        let mut allocated = None;
        for _ in 0..MAX_EPHEMERAL_ALLOC_ATTEMPTS {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|error| {
                ContainerPolicyError::TaskInvocation(format!(
                    "failed to bind ephemeral loopback port on 127.0.0.1: {error}"
                ))
            })?;
            let port = listener
                .local_addr()
                .map_err(|error| {
                    ContainerPolicyError::TaskInvocation(format!(
                        "failed to inspect bound loopback port on 127.0.0.1: {error}"
                    ))
                })?
                .port();
            if seen.contains(&port) {
                blocked.push(listener);
                continue;
            }
            if let Err(error) = TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
                if error.kind() == std::io::ErrorKind::AddrInUse {
                    blocked.push(listener);
                    continue;
                }
            }
            seen.insert(port);
            held.push(listener);
            allocated = Some(port);
            break;
        }
        let Some(port) = allocated else {
            return Err(ContainerPolicyError::TaskInvocation(
                "unable to allocate a free host loopback port for ephemeral container binding"
                    .to_owned(),
            ));
        };
        ports.push(port);
    }

    drop(held);
    drop(blocked);
    Ok(ports)
}

/// A process listening on a loopback port: its short name, and its full command
/// line when the process can still be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortHolder {
    pub name: String,
    pub pid: Option<u32>,
    pub command_line: Option<String>,
}

impl PortHolder {
    /// The holder in a collision message: its name and pid.
    pub fn describe(&self) -> String {
        match self.pid {
            Some(pid) => format!("{} (pid {pid})", self.name),
            None => self.name.clone(),
        }
    }

    /// Whether the container runtime owns this listener. Compose reports its own
    /// bind failure for such a port, so the pre-up check does not refuse it.
    pub fn is_runtime_managed(&self) -> bool {
        listener_command_looks_runtime_managed(self.command_line.as_deref().unwrap_or(&self.name))
    }
}

/// Every process listening on TCP `port`, in the inventory's order. Best
/// effort: an unreadable or absent inventory yields none, which a caller cannot
/// tell from a free port.
pub fn port_listeners(port: u16) -> Vec<PortHolder> {
    let Ok(output) = std::process::Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fcp"])
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    // `-Fcp` writes one `p<pid>` line then its `c<command>` line per process.
    let mut holders = Vec::new();
    let mut pid = None;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(value) = line.strip_prefix('p') {
            pid = value.parse::<u32>().ok();
        } else if let Some(name) = line.strip_prefix('c').filter(|name| !name.is_empty()) {
            holders.push(PortHolder {
                name: name.to_owned(),
                pid,
                command_line: pid.and_then(process_command_line),
            });
        }
    }
    holders
}

/// The first listener on `port` that the container runtime does not own.
/// Compose reports its own bind failure for a runtime-owned listener, so that
/// one never counts; any other listener does, even when a runtime listener
/// answers first.
pub fn non_runtime_port_holder(port: u16) -> Option<PortHolder> {
    port_listeners(port)
        .into_iter()
        .find(|holder| !holder.is_runtime_managed())
}

/// The full command line of `pid`, when `ps` can still read it.
fn process_command_line(pid: u32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!line.is_empty()).then_some(line)
}

/// Executables that are the container runtime's own listeners: a port
/// publisher, a runtime daemon, or a virtual machine's network stack. Matched
/// by the executable's exact name, never by a path or argument that happens to
/// contain one of these words.
const RUNTIME_EXECUTABLES: &[&str] = &[
    "colima",
    "limactl",
    "docker",
    "docker-proxy",
    "com.docker.backend",
    "vpnkit",
    "containerd",
    "rootlesskit",
    "slirp4netns",
    "gvproxy",
    "qemu-system-aarch64",
    "qemu-system-x86_64",
    "podman",
    "orb",
];

/// The state directories a Lima VM keeps its port forwarder's control socket
/// under. A plain `ssh` listener is the runtime's only when it names one.
const LIMA_STATE_DIRECTORIES: &[&str] = &["/.colima/_lima/", "/.lima/"];

/// Whether a listener's full command line belongs to the container runtime or
/// its virtual machine, rather than to an ordinary host process.
///
/// The executable decides: the first word of the command line, reduced to its
/// file name. OpenSSH rewrites its own title to `ssh: <control path> [mux]`, so
/// a trailing colon is part of the name, not of the executable. A Lima VM's
/// port forwarder is an `ssh` whose control socket lives in that VM's state
/// directory; any other `ssh` is an ordinary forward.
pub fn listener_command_looks_runtime_managed(command: &str) -> bool {
    let first = command.split_whitespace().next().unwrap_or_default();
    let executable = first
        .rsplit('/')
        .next()
        .unwrap_or(first)
        .trim_end_matches(':')
        .to_ascii_lowercase();
    if RUNTIME_EXECUTABLES.contains(&executable.as_str()) {
        return true;
    }
    executable == "ssh"
        && LIMA_STATE_DIRECTORIES
            .iter()
            .any(|directory| command.contains(directory))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A held loopback port names the process holding it. The inventory query
    /// once passed the port as a separate argument, so no holder was ever
    /// named and every collision read as "another process".
    #[test]
    fn a_held_loopback_port_names_its_holder() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        let holder = non_runtime_port_holder(port).expect("the inventory names the listener");
        assert_eq!(holder.pid, Some(std::process::id()), "{holder:?}");
        assert!(
            holder
                .describe()
                .ends_with(&format!("(pid {})", std::process::id())),
            "{}",
            holder.describe()
        );
        assert!(!holder.is_runtime_managed(), "{holder:?}");
    }

    /// A runtime listener is recognised by its executable: the publisher, the
    /// daemon or the VM's network stack, under its own name.
    #[test]
    fn runtime_executables_are_recognised_by_their_name() {
        assert!(listener_command_looks_runtime_managed(
            "/usr/local/bin/docker-proxy -host-ip 127.0.0.1 -host-port 8080"
        ));
        assert!(listener_command_looks_runtime_managed(
            "/Applications/Docker.app/Contents/MacOS/com.docker.backend"
        ));
        assert!(listener_command_looks_runtime_managed("limactl"));
        assert!(!listener_command_looks_runtime_managed(
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale"
        ));
    }

    /// A marker word in a path or an argument does not make a process the
    /// runtime's. Only the executable decides.
    #[test]
    fn a_runtime_word_in_an_argument_does_not_make_a_host_listener_runtime_owned() {
        assert!(!listener_command_looks_runtime_managed(
            "python3 /work/docker-project/server.py"
        ));
        assert!(!listener_command_looks_runtime_managed(
            "node /work/orbit/server.js"
        ));
        assert!(!listener_command_looks_runtime_managed(
            "python3 /tmp/work/matrix-docker-proxy.py /tmp/work/address"
        ));
        assert!(!listener_command_looks_runtime_managed(
            "/usr/bin/ssh -N -L 49178:127.0.0.1:80 user@lima.example"
        ));
    }

    /// A Lima VM's forwarder is an `ssh` whose control socket sits in that VM's
    /// state directory, and OpenSSH's mux title keeps that path.
    #[test]
    fn a_lima_vm_forwarder_is_runtime_owned_and_a_plain_ssh_forward_is_not() {
        assert!(listener_command_looks_runtime_managed(
            "ssh: /Users/tom/.colima/_lima/colima-effigy/ssh.sock [mux]"
        ));
        assert!(!listener_command_looks_runtime_managed(
            "ssh: /tmp/mux [mux]"
        ));
    }

    /// One plan hands out distinct ports, and a later plan asks for the same
    /// ones again: the derivation reads nothing about what is already running,
    /// so a re-up of an unchanged stack renders the same services (effigy#362).
    #[test]
    fn a_derived_port_repeats_across_plans_and_stays_distinct_within_one() {
        let mut plan = Vec::new();
        let database = stable_host_port("/tmp/acme", 3306, &mut plan);
        let cache = stable_host_port("/tmp/acme", 6379, &mut plan);
        assert_ne!(database, cache, "two bindings in one plan never collide");
        assert_eq!(
            stable_host_port("/tmp/acme", 3306, &mut Vec::new()),
            database,
            "the same owner and port derive the same port every time"
        );
    }

    #[test]
    fn allocate_free_host_loopback_ports_skips_held_and_avoided_ports() {
        let busy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind busy port");
        let busy_port = busy.local_addr().expect("busy addr").port();
        let avoid = BTreeSet::from([busy_port, 49164]);

        let allocated = allocate_free_host_loopback_ports(3, &avoid).expect("allocate free ports");
        assert_eq!(allocated.len(), 3);
        let unique: BTreeSet<u16> = allocated.iter().copied().collect();
        assert_eq!(unique.len(), 3, "allocated ports must be distinct");
        for port in &allocated {
            assert!(!avoid.contains(port), "allocated avoided port {port}");
            assert!(
                port_is_free(*port),
                "allocated port {port} should be bindable"
            );
        }
        drop(busy);
    }
}
