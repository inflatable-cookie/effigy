# 035 - Desired gateway routes and reconciliation

Owner: `src/runner/gateway_client/`.

## Machine database

Effigy owns the desired routes for its checkouts. The CLI, container lifecycle
and managed listeners share a versioned payload in the `gateway-endpoints`
machine-facts row of `~/.effigy/state/machine.db`:

- `documents.routes.routes` maps each domain to its checkout, upstream and
  optional TLS, TCP alias, container ownership and managed-listener metadata.
- The machine-facts gate serializes alias allocation, ownership checks and
  writes. The kernel commits the payload under one advancing generation without
  writing separate endpoint claims; existing databases that still hold claim
  rows remain readable.
- Reads take no mutation gate. A missing store or row means no desired routes.
  An unreadable record refuses reconciliation and preserves the live host's
  routes. Existing snapshots retain their format and unknown fields.

A checkout can replace its own route. For a competing checkout, a missing
owner path with an available parent, or a numeric upstream that definitively
refuses a connection, can prove the old claim is gone. Inconclusive probes
refuse takeover. The publisher compares the observed claim under the gate
before replacing it.

Container route publication records the environment name within the checkout
owner. Registration and teardown remove only that environment's membership,
including from domains it no longer declares. A TCP alias backed by the same
shared-service project can have several environment members. Its live route
stays until the last member leaves. An older container row without environment
metadata remains checkout-owned. Publishing that domain again records its
environment, and explicit checkout retirement also removes legacy rows.

TCP aliases reuse the checkout's pool addresses. When two aliases need the
same port for different upstreams, each uses a distinct address. An existing
alias keeps its address while its binding still fits. Removing the last route
referencing an address frees it. Host ports come from the OS or the container
runtime. Managed listeners record their publisher and child generation so
delayed teardown cannot remove a successor route. Withdrawal has a bounded
cleanup context independent of workload cancellation.

## Live host

Barge owns the live DNS, HTTP(S) and TCP listeners in `barge-gateway`.
Effigy sends route changes over Barge's authenticated control socket. The
host acknowledges registration once the route and its listeners are ready.
When a host starts, and when Effigy joins a running host, Effigy reconciles
the durable record. It reapplies wanted routes, withdraws obsolete Effigy
routes and reports conflicts with other owners. A restarted managed listener's
route uses the upstream that its new generation published.

Status reads live state over the control socket, or reports desired routes
when the host is stopped. Effigy stops only a host serving under identity
`effigy`. Restart waits for that host's control socket to close and then runs
ordinary startup and reconciliation.

Private hosts use ephemeral loopback binds for TCP aliases, reported in live
status. The desired record retains the native address and service port.
A private root holds `control.sock` and `endpoints.json`, and is the fixture
home for its own `.effigy/state/machine.db`. Production resolves Barge's
per-user socket independently of Effigy's home. The endpoint snapshot
describes the bound listeners, while the authenticated control response
identifies the process and supplies current status.

## No downgrade handback

The legacy route JSON export and import are retired. The machine database
holds Effigy's desired routes across host replacement.
