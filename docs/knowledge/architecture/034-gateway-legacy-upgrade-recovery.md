# 034 - Gateway legacy upgrade and recovery

The root-daemon migration, Effigy-specific platform services and the
experimental launchd handoff are retired. Git holds their design and
implementation history. Barge's shared gateway supersedes them.

## Migration boundary

Use the current [operator gateway workflow](../../guides/063-container-system-guide.md#operator-gateway-setup-and-control)
to set up an Effigy host or publish to a Barge host. Effigy reconciles desired
routes already recorded in its machine database when it starts or joins the
gateway. Older JSON route files remain on disk outside that route store.

Effigy removed the automatic migration for a gateway installation left by
v0.16 or v0.17 after v0.21. A machine still on v0.16 or v0.17 must run
`effigy gateway setup` with v0.21 before upgrading further. Versions v0.18
through v0.21 carry the old installation forward: setup copies custom DNS
suffixes from the legacy setup receipt, verifies the legacy daemon's owner and
process identity before stopping it, and retires positively identified Effigy
launchd jobs, resolver files and systemd units before applying Barge's
configuration. Later releases do not detect or retire a legacy installation.

To switch to a Barge-managed installation in v0.18 through v0.21, run
`effigy gateway setup --remove` before `barge gateway install`, as described in
[guide 086](../../guides/086-v0.18.0-consumer-migration.md). Gateway status
JSON keeps `legacy_gateway_detected` as a constant `false` so the payload
version does not change. Doctor no longer reports a legacy gateway
installation.

See [architecture 035](035-gateway-endpoint-store.md) for route storage and
reconciliation.

## Missing setup during container startup

When container or managed-task startup finds no completed Effigy setup
receipt and no Barge installation receipt, an interactive terminal invocation
offers to run `effigy gateway setup` on the spot (default yes; sudo is never
invoked without that confirmation) and then continues startup. Non-interactive,
`--json`, managed-pane and fixture invocations never prompt: they fail with
a `Next:` remedy naming `effigy gateway setup`. Private gateway roots
never trigger the offer.
