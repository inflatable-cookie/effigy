use std::path::PathBuf;

use crate::{Command, GatewayArgs, GatewayPrivateArgs, GatewaySubcommand, InternalGatewayArgs};

fn gw(
    subcommand: GatewaySubcommand,
    private: Option<GatewayPrivateArgs>,
    output_json: bool,
) -> Command {
    Command::Gateway(GatewayArgs {
        subcommand,
        private,
        output_json,
    })
}

fn private_all() -> GatewayPrivateArgs {
    let addr = Some("127.0.0.1:0".parse().unwrap());
    GatewayPrivateArgs {
        state_root: PathBuf::from("/tmp/private-gateway"),
        dns_addr: addr,
        proxy_addr: addr,
        https_addr: addr,
    }
}

#[test]
fn parse_gateway_argv_parses() {
    use GatewaySubcommand as Sub;

    super::assert_cmd_rows(&[
        ("gateway status --json", gw(Sub::Status, None, true)),
        ("gateway up", gw(Sub::Up, None, false)),
        ("gateway down", gw(Sub::Down, None, false)),
        ("gateway restart --json", gw(Sub::Restart, None, true)),
        ("gateway setup-tls --json", gw(Sub::SetupTls, None, true)),
        (
            "gateway up --private-state-root /tmp/private-gateway --dns-addr 127.0.0.1:0 --proxy-addr 127.0.0.1:0 --https-addr 127.0.0.1:0 --json",
            gw(Sub::Up, Some(private_all()), true),
        ),
        (
            "gateway setup-tls --private-state-root /tmp/private-gateway",
            gw(
                Sub::SetupTls,
                Some(GatewayPrivateArgs {
                    state_root: PathBuf::from("/tmp/private-gateway"),
                    dns_addr: None,
                    proxy_addr: None,
                    https_addr: None,
                }),
                false,
            ),
        ),
        (
            "gateway restart --private-state-root /tmp/private-gateway --dns-addr 127.0.0.1:0 --proxy-addr 127.0.0.1:0 --https-addr 127.0.0.1:0 --json",
            gw(Sub::Restart, Some(private_all()), true),
        ),
        (
            "gateway setup --suffix dev.cumberland.co.uk --json",
            gw(Sub::Setup { suffixes: vec!["dev.cumberland.co.uk".into()], remove: false }, None, true),
        ),
        (
            "gateway setup --remove",
            gw(Sub::Setup { suffixes: Vec::new(), remove: true }, None, false),
        ),
        ("__gateway-run", Command::InternalGateway(InternalGatewayArgs { private: None })),
        ("__gateway-user-run", super::task("__gateway-user-run", &[])),
    ]);
}

#[test]
fn parse_gateway_argv_refuses() {
    super::assert_cmd_err_eq(&[
        (
            "gateway up --dns-addr 127.0.0.1:0",
            "gateway bind overrides require `--private-state-root`",
        ),
        (
            "gateway setup --remove --private-state-root /unused",
            "unknown argument: --private-state-root",
        ),
        (
            "__gateway-run --idle-grace-secs 30",
            "unknown argument: --idle-grace-secs",
        ),
        (
            "__gateway-run --listener-handoff",
            "unknown argument: --listener-handoff",
        ),
    ]);
}
