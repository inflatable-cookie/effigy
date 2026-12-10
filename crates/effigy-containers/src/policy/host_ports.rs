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

use sha2::{Digest, Sha256};

/// First port a derived binding may take. Above the ephemeral range's usual
/// low end, below the ports a developer is likely to hard-code.
const STABLE_BASE: u16 = 20000;

/// How many ports above the derived candidate are candidates for the next
/// unused binding in the same plan.
const STABLE_SPAN: u16 = 1000;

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
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).is_ok()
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

/// The process holding a listening `127.0.0.1:port`, for a collision message.
/// Best effort: an unreadable or absent inventory yields `None` and the
/// caller still reports the port.
pub fn port_holder(port: u16) -> Option<PortHolder> {
    let output = std::process::Command::new("lsof")
        .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fcp"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // `-Fcp` writes one `p<pid>` line then its `c<command>` line per process.
    // The first listener is the holder a collision names.
    let text = String::from_utf8_lossy(&output.stdout);
    let mut name = None;
    let mut pid = None;
    for line in text.lines() {
        if let Some(value) = line.strip_prefix('p') {
            if name.is_some() {
                break;
            }
            pid = value.parse::<u32>().ok();
        } else if let Some(value) = line.strip_prefix('c') {
            name = Some(value.to_owned());
        }
    }
    let name = name?;
    let command_line = pid.and_then(process_command_line);
    Some(PortHolder {
        name,
        pid,
        command_line,
    })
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

/// Whether a listener's command belongs to the container runtime or its
/// virtual machine, not to an ordinary host process. Matched by the same
/// markers the gateway uses for its host-listener validation.
pub fn listener_command_looks_runtime_managed(command: &str) -> bool {
    let lowered = command.to_ascii_lowercase();
    [
        "colima",
        "limactl",
        "docker",
        "docker-proxy",
        "containerd",
        "rootlesskit",
        "slirp4netns",
        "gvproxy",
        "vpnkit",
        "qemu",
        "lima",
        "podman",
        "orb",
        ".colima/_lima/",
        "ssh.sock",
    ]
    .iter()
    .any(|marker| lowered.contains(marker))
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
        let holder = port_holder(port).expect("the inventory names the listener");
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

    /// A container runtime's listener is recognised by its command line; an
    /// ordinary host app is not.
    #[test]
    fn runtime_listeners_are_recognised_and_host_apps_are_not() {
        assert!(listener_command_looks_runtime_managed(
            "python3 /tmp/work/matrix-docker-proxy.py /tmp/work/address"
        ));
        assert!(listener_command_looks_runtime_managed(
            "/Applications/Docker.app/Contents/MacOS/com.docker.backend"
        ));
        assert!(!listener_command_looks_runtime_managed(
            "/Applications/Tailscale.app/Contents/MacOS/Tailscale"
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
}
