# 034 - Retired Gateway Migration and Listener Handoff

The root-daemon migration, Effigy-specific platform services and the
experimental launchd handoff are retired. Git holds their design and
implementation history. Barge's shared gateway supersedes them.

## Migration boundary

Use the current [operator gateway workflow](../../guides/063-container-system-guide.md#operator-gateway-setup-and-control)
to set up an Effigy host or publish to a Barge host. Effigy reconciles desired
routes already recorded in its machine database when it starts or joins the
gateway. Older daemon receipts and JSON route files do not authorize stops,
takeover or import. Operators who still have an old service installed need to
stop and remove it with the tool that installed it before setting up the
shared gateway.

See [architecture 035](035-gateway-endpoint-store.md) for route storage and
reconciliation.
