# 012 - Container Manager Contract

Owner: Platform
Created: 2026-05-05
Last Updated: 2026-12-03

## Backend authority

`effigy_containers::environment::BackendSelection` resolves the engine,
context and source for an environment. Docker Compose uses
`docker-compose`. Colima with nerdctl uses `colima-nerdctl`.
[Contract 053](053-environment-reconciler-contract.md) defines precedence,
recorded context and holder authority.

Runner code uses the `effigy-containers` or `effigy-runtime` adapters for
Compose, runtime commands and attached-session closeout. Compatibility
command lines use `ContainerInvocation`; verified targets retain their
exact context. The backend adapters own Compose argv, Colima repair,
health-check compatibility and target verification. Attached sessions
retain their interrupt and closeout policy.

The runtime/container drift guard allows direct selection and raw argv
only at the named adapter boundaries. It also covers private fixtures.

## Hybrid startup observation

The container observation budget does not limit managed host
listener builds or readiness. Hybrid `up --detach` retains supervisor custody
and waits for verified listeners before reporting success and starting their
dependents. Actual listener failure is settled before reporting withheld
exposure, so a failed activation cannot publish a route late. The listener's
two startup phases and per-route reporting are owned by
[contract 005](005-container-runtime-contract.md#managed-host-listener-routes).

## Barge adapter boundaries

- `effigy-containers::backend` re-exports Barge's engine identifiers, capabilities and handle types. Effigy resolves per-environment and profile-wide inventory endpoints.
- `effigy-containers::mount_spec`, `exec::engine`, and `exec::parse` delegate mount parsing/canonicalization, `EngineAbsence`, and `ps`/`stats`/`inspect` decoding to `barge_containers::{mount_spec, backend, parse}` while keeping Effigy's error mapping and `RunningComposeContainer` / `InspectedContainerIdentity` adapter surface
- `effigy-containers::compose` builds Barge `Compose` handles for most Compose operations. Its compatibility command plans use the same engine selection.
- `effigy-containers::exec::compose_progress` and `exec::compose_steps` delegate progress parsing to `barge_containers::compose::parse_progress` while keeping Effigy's `effigy_ui::steps` live progress formatting
- `effigy-containers::exec::managed_stop` delegates exec-group teardown (`stop_exec_group`) to `barge_containers::compose::Compose` after Effigy `OwnershipContext` verification (whole-project container-preserving `Compose::stop_managed` is not invoked in Phase 5A because Effigy teardown removes containers via `kill`/`down` and peer data handover targets service subsets)
- `effigy-containers::health` delegates TCP/HTTP probes and budgeted waits to `barge_containers::health` (`run_probe`, `wait_until_ready`, `wait_until_ready_with`), preserving HTTP virtual-host `Host` headers (`with_host_header`), supplying all resolved address candidates (`with_fallback_host`), and re-resolving hostnames per attempt while `health::readiness` retains Compose-inspect per-service readiness diagnostics
- `effigy-containers::colima` builds Effigy's Barge handle and holds the
  Compose argument builders; `effigy-containers::exec` keeps the Colima adapter
  (`exec/colima_runtime.rs`) and direct exec helpers. Colima lifecycle,
  recovery, PID-verified hostagent cleanup, SSH-agent repair and guest
  maintenance live in `barge_containers::colima`, not here. Colima command
  failures preserve a terminating signal in the runner diagnostic, and launch
  failures distinguish a missing program from a missing working directory
- drift allowances for named adapter boundaries and private fixtures stay
  path-scoped in `scripts/check-runtime-container-drift.rhai` and are owned by
  the [package map](../architecture/010-package-map.md) and
  [contract 015](015-runtime-operation-pipeline-contract.md)

Phase 5B completes the generic substrate cutover: Barge owns Colima lifecycle,
engine and Compose adapters, health probes, lease coordination, and scope and
label primitives. Effigy retains Contract 052 environment custody, pinned
`DirFd` store-gated record and lease publication, checkout retirement, policy,
workspace provisioning, DNS, gateway, secrets, data seeding, and CLI.

Lease acquisition and sweeps delegate to `barge_containers::leases` through
Effigy's runtime adapter. Effigy preserves its sweep-lock directory and gated
checkout records. Barge transport does not replace Effigy's kernel remote
execution boundary.

Barge's `ProcessTransport` is non-interactive and accepts buffered stdin with a
new relative timeout. Effigy's direct Colima exec also inherits terminal and
TTY streams and carries one absolute deadline through target verification and
execution, so that path remains in Effigy. The kernel remote adapter retains
its secret-free relay and sentinel recovery.

## Lifecycle reports

Commands render their public reports from observed runtime and lifecycle
outcomes. Down, reset and handover use a single gated stop transition.
Reset drops its render references after successful teardown. A managed
settle can exempt only the settling run's own hold.

## Validation Direction

Minimum proof:

- backend selection honors an explicit override
- Docker Compose invocation shape is stable
- Colima/nerdctl invocation shape is stable
- attached interrupt path runs lifecycle cleanup
- copy, exec, status, logs, and stats route through the selected backend
- runner drift guards reject caller-local backend branching

Lightweight drift check:

```sh
effigy qa:architecture:runtime-container-drift
```

The command should pass with only documented, path-scoped allowances.

## Detached reconciliation and capture

Detached Compose launch uses null stdout/stderr sinks so service children cannot
inherit an Effigy capture pipe. Backend failures retain phase/exit classification;
service output is available through the existing logs command. Finite inventory
capture owns its client group, drains nonblocking streams on the supervising
thread, caps retention at 1 MiB per stream and requires both child exit and pipe
EOF before success. Overflow or incomplete capture refuses. Direct-client reap
is not remote container cancellation proof. No detached reader threads remain.

The runner retains an admitted source/context marker across detached success.
Warm/partial reconciliation does not authorize Compose up, primary restart or
cleanup from an unavailable probe. Fresh full-ID/project/service/oneoff/scope/
checkout and published-port inspection gates exposure. Source changes and a
missing primary refuse until explicit scope stop. See contract 005 and guide 063
for command/result ownership and native limits.

### Linux workspace artifact builder execution

The maintained artifact task has a narrow execution-only recovery operation for
an owned running source-bound builder. Its stable private project base is
`effigy-artifact-builder-v1` with a checkout-scoped suffix: the scope generation
token for a runtime-scoped checkout, and a canonical-checkout digest (`-co-`)
for an unmarked primary checkout. Each exact source checkout therefore owns one
builder project on a host, and repeated builds in it reuse that project. Its
`/workspace` source is the checkout itself. The runtime profile must share
that host path. The one-time namespace migration creates a new labelled builder and leaves legacy
`effigy-linux-release` containers, admissions and caches untouched; ambiguous
legacy objects are never adopted or executed. Later upgrades reuse the same
managed project. Separate new caches can cost downloads and disk space; no
cleanup is required to proceed. It does not readmit changed Compose inputs or
grant general application recovery authority. The
[backend compatibility contract](006-compose-backend-compatibility.md) owns its
identity, bind, locking, deadline and refusal rules.

The managed Colima `effigy-release` profile has a fixed plan of 4 CPUs, 8 GiB
memory and 8 GiB swap; it does not scale with host memory. Cold release compiles
run Cargo with one build job. A running profile with an Effigy resource plan is
refused when its observed memory is below that plan, with the deliberate
restart command; Effigy never restarts it. This applies to both `effigy-release`
and the development `effigy` profile, whose memory plan derives from host
memory. The release profile uses a 100 GiB disk plan when it is new. Preparing
managed settings never changes an existing profile's disk value, and ordinary
managed starts do not pass a disk resize. An explicit `effigy container profile
resize` passes `--disk` only when the existing disk is below its managed target;
that grow is irreversible. Explicit `profile recreate --disk` sets the size of
the replacement profile after deleting its runtime data. A builder exec exit
255 is named as an OOM kill when the Colima VM kernel log confirms an OOM kill.

The artifact producer receipt binds a successful build to its target, binary
digest, completion time and source closure digest. Acquisition accepts
unchanged bytes after a version bump only when that receipt proves the producer
completed after the current build began; version-sidecar writes alone never
make a refused artifact current.

### Remote Linux workspace artifact placement

When the run targets from `Barge::run_targets()` declare a remote machine and the
checkout has an `origin` and a HEAD, the Linux workspace artifact builder resolves
`local_allowed`. A matching remote machine with a free slot builds the artifact.
Barge's run layer places the build and carries the run: source sync, the
remote command, and output collection with its records. Effigy still packages
the source closure (`git_source`, its tree and its patch), because that closure
is Effigy's authorization policy and Barge takes the tree and patch as inputs.
The request names the checkout's `origin`, its base commit, and the expected
tree of the authorized source closure: the same tracked regular files, at their
working-tree bytes, that the source digest covers, with submodules at their
recorded commits. Untracked files, ignored files, staged deletions and excluded
paths never enter the remote tree. A dirty closure also sends a
binary patch from the base to that tree. A deletion hunk for a committed excluded
path repeats its committed content, which the base history carries to the
machine as it always does; the patch adds no content beyond that history. The machine runs the same builder
script in a private `.effigy-remote-build` tree inside its work tree. The three
roles (`effigy`, `effigy.receipt`, `effigy.active-version`) are declared outputs
with the same caps as the local producer. Each one is fetched by its declared
path. Barge's output fetch checks the transferred bytes against the size and
SHA-256 the run recorded and places the file only once they match. Effigy then
rechecks the checkout's source
closure, its host identity and the interruption flag, both after the transfer
and before the atomic publish that the native and container builds use. A
mismatched, missing, over-cap, unverifiable, changed or interrupted build leaves
the prior artifact untouched.

The machine lease is returned before any outcome is acted on. A return that
fails is retried once. If it still fails, nothing is published and no local
fallback runs; the error names the lease, the machine and the recovery path, and
the slot stays reserved until Barge returns it or its owner ends.

Only a confirmed infrastructure failure before the command starts, such as an
unreachable machine after its wake timeout, a refused daemon or a machine that
was full, falls back to local placement. A non-zero exit, a signal, a
cancellation, a budget expiry, or any failure after start fails closed. Its
diagnosis names the machine, stage and log reference, and the command is not
retried. A platform that no declared target covers still falls back to the
standard local builder without contacting a machine.
