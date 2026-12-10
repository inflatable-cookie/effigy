# 034 - Gateway legacy upgrade and recovery

The root-daemon migration, Effigy-specific platform services and the
experimental launchd handoff are retired. Git holds their design and
implementation history. Barge's shared gateway supersedes them.

## Migration boundary

Use the current [operator gateway workflow](../../guides/063-container-system-guide.md#operator-gateway-setup-and-control)
to set up an Effigy host or publish to a Barge host. Effigy reconciles desired
routes already recorded in its machine database when it starts or joins the
gateway.
Older JSON route files remain on disk outside that route store.

To migrate from v0.16 or v0.17 after upgrading Effigy, run `effigy gateway
setup`. It carries forward custom DNS suffixes from the legacy setup receipt,
verifies the legacy daemon's owner and process identity before stopping it,
and retires positively identified Effigy launchd jobs, resolver files and
systemd units before applying Barge's configuration. Setup keeps the old
receipt until the new configuration applies so a retry can recover the same
suffixes. On Linux, setup attempts to disable the old user unit on disk,
removes the verified unit file, and tries to reload the user manager.
Failures to disable or reload produce warnings. A failed disable can leave
a login activation link behind.

To switch to a Barge-managed installation, run `effigy gateway setup --remove`
before `barge gateway install`. Legacy teardown preserves the machine route
store, certificates and mkcert trust. If the current control socket has no
listener, gateway startup, status and doctor show both recovery commands.
Gateway status JSON exposes `legacy_gateway_detected`. With only legacy
configuration left, `gateway down` reports the migration guidance and
succeeds. A live legacy daemon needs one of the two recovery commands.

See [architecture 035](035-gateway-endpoint-store.md) for route storage and
reconciliation.

## Missing setup during container startup

When container or managed-task startup finds no completed Effigy setup
receipt and no Barge installation receipt, or finds a legacy installation
still in place, an interactive terminal invocation offers to run
`effigy gateway setup` on the spot (default yes; sudo is never invoked
without that confirmation) and then continues startup. Non-interactive,
`--json`, managed-pane and fixture invocations never prompt: they fail with
a `Next:` remedy naming `effigy gateway setup`. Private gateway roots
never trigger the offer.
