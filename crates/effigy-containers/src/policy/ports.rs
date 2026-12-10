//! Pinned host ports.
//!
//! Host ports come from Compose or the OS unless the manifest pins one, so
//! there is nothing to allocate or release here.
use std::collections::BTreeSet;

pub use super::host_ports::{listener_command_looks_runtime_managed, PortHolder};
use super::host_ports::{port_holder, port_is_free};

/// The host port a `stable_ports` environment derives for a container port.
/// Re-exported so a caller can hold that port and test the pre-up gate.
pub use super::host_ports::stable_host_port;

/// The concrete host port a declared binding pins, if it pins one.
///
/// A binding is `[<publish-address>:]<host>:<container>`. Compose's
/// `127.0.0.1::<container>` form leaves the host empty: the OS assigns it and
/// nothing pins anything.
pub fn pinned_host_port(declared: &str) -> Option<u16> {
    let mut parts = declared.rsplit(':');
    let container = parts.next()?.trim();
    let host = parts.next().unwrap_or_default().trim();
    if container.is_empty() || host.is_empty() {
        return None;
    }
    host.parse().ok()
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
}
