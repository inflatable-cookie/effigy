use super::super::{HelpRenderer, HelpResult};
use super::shared::render_standard_topic_help;

pub(crate) fn render_gateway_help<R: HelpRenderer + ?Sized>(renderer: &mut R) -> HelpResult<()> {
    render_standard_topic_help(
        renderer,
        "gateway",
        &[
            "Operate the shared Barge DNS and reverse-proxy gateway.",
            "`gateway up` reuses a running host or starts one as your user, then reconciles the routes Effigy has recorded.",
            "`gateway status` reports the host identity and its bound listeners, routes and counters.",
            "`gateway down` stops an Effigy host. `gateway restart` stops it before starting or joining the next host. Use Barge to stop or restart a Barge host.",
            "Run `gateway setup` to configure DNS and mkcert trust for an Effigy-hosted gateway. macOS setup installs the shared bind broker. A standalone Effigy host on Linux uses HTTP port 18080 and HTTPS port 18443.",
            "`--private-state-root <DIR>` (or `EFFIGY_GATEWAY_PRIVATE_STATE_ROOT=<DIR>` for managed startup) runs a disposable, unprivileged loopback gateway with its own CA. It never touches host trust or resolver state; clients trust `<DIR>/ca/rootCA.pem` and use the reported addresses.",
        ],
        &[
            "effigy gateway setup [--suffix <DOMAIN>] [--remove] [--json]",
            "effigy gateway up [--private-state-root <DIR>] [--dns-addr <IP:PORT>] [--proxy-addr <IP:PORT>] [--https-addr <IP:PORT>] [--json]",
            "effigy gateway restart [--private-state-root <DIR>] [--dns-addr <IP:PORT>] [--proxy-addr <IP:PORT>] [--https-addr <IP:PORT>] [--json]",
            "effigy gateway down [--private-state-root <DIR>] [--json]",
            "effigy gateway status [--private-state-root <DIR>] [--json]",
            "effigy gateway setup-tls [--private-state-root <DIR>] [--json]",
            "effigy --json gateway status",
        ],
        &[
            ("--suffix <DOMAIN>", "Setup only: add a resolver suffix alongside test"),
            ("--json", "Render machine-readable gateway payloads"),
            ("--private-state-root <DIR>", "Use an existing owner-only fixture state root without host trust, resolver, alias, or privilege effects"),
            ("--dns-addr <IP:PORT>", "Private mode only: choose a loopback DNS UDP address with port 0"),
            ("--proxy-addr <IP:PORT>", "Private mode only: choose a loopback HTTP address with port 0"),
            ("--https-addr <IP:PORT>", "Private mode only: choose a loopback HTTPS address with port 0"),
            ("-h, --help", "Print command help"),
        ],
        &[
            "effigy gateway up",
            "effigy gateway status --json",
            "effigy gateway setup",
            "effigy gateway restart",
            "effigy gateway down",
        ],
    )
}
