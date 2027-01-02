# 006 - Compose Backend Compatibility

This contract defines the local compose-backend capability model that Effigy
expects for container-backed execution.

It exists to stop Docker Compose and Colima + `nerdctl compose` behavior from
being treated as accidental equals.

## Purpose

Effigy does not support "any backend that happens to parse compose YAML".

It supports a bounded local runtime contract. Some parts of that contract must
come directly from the backend. Other parts may be repaired by Effigy when a
supported backend is known to fall short.

This document names that boundary.

## Supported backend posture

Current supported posture:

- Docker Compose-compatible local runtime
- Colima + `nerdctl compose` compatibility path

The second path is supported because Effigy owns fallback behavior for known
gaps, not because `nerdctl compose` is assumed to be behavior-identical to
Docker Compose.

Docker target pins retain their string wire shape. One `DockerTarget` adapter
classifies them as contexts or endpoints for both argv and detached child
environments; context selection still outranks `DOCKER_HOST`. Runtime rows
decode lifecycle, health and published-port bindings at ingress. Route resolution
uses lifecycle independently of health; wait, handoff and registration own their
missing-publication decisions. Participation enumeration remains conservative
across every potential runtime endpoint.

## Capability classes

Effigy should classify backend-sensitive runtime behavior into three buckets:

- backend-required
- Effigy-repaired
- unsupported

### Backend-required

These must work from the backend/runtime itself for Effigy to function:

- compose file parsing and multi-file merge
- basic service bring-up and teardown
- `compose exec` against the selected service
- published-port reporting good enough for runtime inspection
- bind-mounted repo workspace visibility inside the execution target
- Compose `init: true` support for the generated Rust and Bun workspace.
  The init process forwards the stop signal to its idle child and reaps
  orphaned processes.

If these fail, Effigy should stop rather than layering more repair logic on
top.

### Effigy-repaired

These may be repaired by Effigy on supported backend paths when the backend
does not provide them directly:

- missing host bind-mount directory creation before `compose up`
- sibling-service bring-up after a partial or failed runtime start
- a declared service Compose left stopped, brought back by the next apply
- container-local TCP alias visibility inside Effigy-owned execution targets
- generated Compose values that need a literal `$` for the container shell
  (`$code` written as `$$code` so Compose interpolation does not blank it)
- exclusive owned disposable rust/cargo/target named volumes prepared for
  the resolved workspace uid/gid, with actual non-root write/lock
  verification before children launch; named volumes shared by two or more
  compose or managed services are not mutated

These are legitimate product behaviors as long as:

- the repair is derived from the same effective model as the non-repaired path
- runtime repairs run through shared runtime-prep ownership
- the repaired behavior is explicitly documented and tested

### Unsupported

Effigy does not currently promise:

- arbitrary backend parity beyond the supported local paths
- alias visibility inside every compose service regardless of whether Effigy
  dispatches work there
- zero-repair semantics on the Colima + `nerdctl compose` path
- recursive chown of host bind sources, shared/external volumes, or
  arbitrary checkout trees to make rust `target`/cargo writable

Those may widen later, but they are not current contract.

## Current capability matrix

### Host bind-mount preparation

Expected product guarantee:

- repo-owned bind mounts required for runtime bring-up exist before the user
  command dispatches

Backend status:

- Docker Compose commonly auto-creates missing host directories
- `nerdctl compose` may not

Effigy ownership:

- shared runtime-prep now creates repo-owned directory-style bind mounts before
  runtime prep continues

Target compatibility case:

- `bind_mount_host_dirs_are_prepared_before_exec_runtime`

### Sibling-service bring-up

Expected product guarantee:

- if the primary service is considered runnable, required sibling services are
  also brought online before container-backed exec or handoff

Backend status:

- partial `compose up` failure may leave sibling services in `Created` or
  otherwise unavailable state

Effigy ownership:

- shared runtime-prep performs an idempotent `compose up -d` before readiness
  and alias reconciliation

Target compatibility case:

- `runtime_prep_recovers_missing_sibling_services_before_dispatch`


### Owned-container exec binding and retired Linux artifact builder

Effigy ownership:

- exec into an owned container resolves and reverifies an inspected binding:
  full container ID, project, declared service, non-oneoff/running status,
  canonical checkout and exact scope, then a native ID-targeted exec. No
  service-name cache authorizes those execs.
- a missing, foreign or replaced binding refuses before exec rather than being
  followed into the successor. Legacy dependent-service recovery keeps its
  declared dependency selection.
- argv, workdir, user, environment, capture/TTY and stdin-file behavior survive
  native transport. Unsupported exec options refuse rather than being dropped.
- inspections and remote exec are separate observations, not an atomic remote
  transaction. A replacement after final inspect cannot redirect ID-targeted
  exec into the successor; the old ID can fail. In-place label/state changes
  after the final observation and remote cancellation are not guaranteed.
- the existing deadline-aware diagnosis/permission transport retains its
  observation sequencing and budgets. Doctor does not gain a workload-readiness
  prerequisite or restart authority from this change.

Target compatibility case:

- `direct_builder_activation_tests` exercises direct and generated no-port,
  no-route activation through policy admission, readiness, registration and
  native exec, including replacement and sibling-state preservation.

Note (effigy#1268, effigy#1269): the former in-product on-demand Linux workspace
artifact builder (`workspace:linux:artifact`, `container::workspace_artifact_build(args)`,
and the Colima `effigy-release` builder container) has been retired. Local
development installs build and co-locate Linux guest binaries ahead of time via
`effigy install:local` / `effigy install:local:linux`, and container boot
performs only a read-only verified lookup at
`<host_binary.parent()>/guest/<triple>/effigy` (or
`EFFIGY_WORKSPACE_GUEST_BINARY=<path>`), while published release binaries
continue to download and verify the GitHub Release asset (see
[052 §8.9](052-runtime-kernel-contract.md#89-binary-provisioning)). Pre-existing
user containers or legacy `effigy-linux-release` resources remain untouched by
container boot.

### Container-local TCP alias visibility

Expected product guarantee:

- Effigy-owned execution targets can resolve documented TCP backing-service
  aliases such as `mysql.<site>.legacy.test`

Backend status:

- compose-network alias materialization is not reliable enough on the
  supported Colima + `nerdctl compose` path

Effigy ownership:

- shared runtime-prep reconciles container-local TCP aliases inside the
  execution target from the same effective alias model used by host-visible
  service routing

Target compatibility case:

- `runtime_prep_reconciles_container_local_tcp_aliases`

### Generated Compose literal dollars

Expected product guarantee:

- generated Compose values keep container-shell `$` after Compose interpolation
  so health commands such as the Nginx wget `0`/`8` check still see `$code`

Backend status:

- Docker Compose and `nerdctl compose` interpolate `$VAR` in YAML values,
  warn when the variable is unset, and substitute an empty string

Effigy ownership:

- compose assembly escapes `$` in generated values (`$code` → `$$code`,
  already-escaped `$$` left alone) before writing the Compose file

Target compatibility case:

- `nginx_healthcheck_survives_compose_interpolation_and_treats_http_responses_as_ready`

### Container secret runtime files

Docker Compose and Colima use the same file delivery for Effigy vault values.
Effigy stages owner-only runtime files before a generated stack or guarded
workspace activation starts and mounts the directory read-only at the primary service's configured secret path
(`/run/effigy/secrets` by default). The generated Compose document contains the
mount and its paths. Vault values stay out of Compose interpolation,
environment overrides, argv and labels. The private host store lives outside
the checkout, and Compose build inputs that overlap the store are refused.
Managed inline sessions require a named container environment for container
secret delivery.

A Colima VM can read only paths its profile shares. The preflight reads that
profile's `colima.yaml`. The default share is the operator's home. A nonempty
`mounts:` list overrides it. A checkout or Compose input outside that set
refuses before launch and names the path. An unreadable profile is unverified.

Compose resolves generated assets relative to the project directory and resolves
`build.dockerfile` against the build context. Effigy renders a catalog Dockerfile
as `dockerfile_inline` from the generation's own content and doubles its dollar
signs so Compose preserves the Dockerfile's variable references. Nerdctl Compose
2.3.1 and Docker Compose v2.17 and later read the inline form.

Earlier versions wrote `--env-file` inputs under `~/.effigy/compose-env/`.
`effigy doctor` counts leftover files and explains manual cleanup. See the
[secrets guide](../../guides/075-secrets-and-vault-guide.md#use-in-containers).

### Init process for health-check children

A catalog service whose periodic health check leaves children behind declares
`init: true` in its fragment (effigy#1130; MariaDB is the first). Both backends
accept the key. Docker Compose 5.5.1 keeps it in `docker compose config` and
runs `docker-init` as PID 1. `nerdctl compose` maps it to `--init`, which runs
`tini`: the containerd `effigy` profile's VM ships `tini`, and `nerdctl run
--init` is present in its nerdctl 2.4.2. On a disposable profile with that
nerdctl 2.4.2 and the same containerd and runc, `nerdctl compose` translated
`init: true` to `--init`, with `tini` as PID 1, healthy checks and a clean
SIGTERM stop. That run did not reproduce the zombie condition, so the init
change is not evidence of zombie reaping (see the MariaDB section in
`005-container-runtime-contract.md`).

## Validation direction

Compatibility coverage should prefer small targeted tests over one broad smoke
suite.

The first useful coverage set is:

- one proof that standard routed exec and workspace handoff both pass through
  the shared runtime-prep path
- one proof that bind-mount preparation happens before exec runtime dispatch
- one proof that workspace rust ownership prep classifies named volumes as
  owned-disposable and bind rust paths as verify-only, then observes
  non-root write/lock rather than mount-root owner heuristics
- one proof that doctor ownership inspects share the remaining doctor budget
  and report timeout as unavailable rather than clean
- one proof that container-local alias reconciliation runs on the supported
  Colima-sensitive path

Where live backend behavior is hard to reproduce in unit tests, coverage may
combine:

- unit tests for decision/ordering
- narrow live-repro tests for backend-sensitive behavior

## Drift triggers

Update this contract when Effigy changes:

- the supported local backend set
- which capability gaps are repaired by shared runtime prep
- the alias guarantee scope for Effigy-owned execution targets
- the expected compatibility cases used to prove backend-sensitive behavior
- how generated Compose values escape `$` for backend interpolation
- how each backend receives the staged runtime secret files

## Detached subprocess evidence boundary

Compose detach alone does not isolate stdout/stderr inheritance. The launch
adapter sends a detached backend's stdout and stderr to one regular file in the
checkout's retained runtime record (`.effigy/runtime/logs/<project>.compose.log`)
instead of an Effigy-owned pipe or a null sink: a regular file has no reader
lifetime and stays writable after the CLI exits. After the backend exits the
record keeps only its last 64 KiB behind a visible truncation marker, and a
failure names the file and prints its last 4 KiB. That tail is operator-facing
error text; detached `--json` failure details keep their fixed structural
vocabulary and never carry raw backend bytes. A detached `up` whose record
cannot be created refuses before spawning rather than reverting to a
throwaway sink. Finite Unix inventory capture uses nonblocking reads with
bounded retention and no reader threads. Success requires client exit and both
EOFs; overflow or unverified settlement refuses. Cancellation owns only the
client process group and positively reaps its direct child. Remote engine
cancellation and historical SIGPIPE sender/pipe provenance remain unverified.
The private exit-141 controls (`test:containers:exit141`, effigy#300) add what
this checkout does own: a detached launch gives the client one regular file on
stdout and stderr, so a writer that outlives the client never loses a reader;
a cancelled capture signals only the client's group, and a writer that
inherited the capture pipe dies of SIGPIPE only when Effigy gives up its own
read end. Those controls do not identify the original nerdctl reader, so the
papercut stays open for that observation. Non-Unix bounded pipe capture
requires a missing nonblocking adapter and returns an explicit unsupported
error.

The private CLI matrix runs three overlapping scoped stacks through production
adapters, maintains persistent exec sentinel connections, tests warm
reconciliation and full-ID/port replacement, and exercises noninteractive
retirement ownership refusals. Native engine semantics remain separate from
these private command-transport controls.
