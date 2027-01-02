# Container Infrastructure Design

Effigy's local container infrastructure combines catalog assembly, workspace
execution, managed sessions, gateway routing, and data lifecycle. This document
keeps the detailed design and ownership boundaries together. For command syntax
use the [container guide](../../guides/063-container-system-guide.md); for exact
runtime guarantees use [contract 005](../contracts/005-container-runtime-contract.md)
and [contract 009](../contracts/009-execution-surface-convergence.md). The
[package map](010-package-map.md) owns current module locations.

The container backend runs Compose against Colima or Docker. A container
manifest may declare catalog services or point at a repo-owned Compose file.
Generated compose receives the richer data, cache, and lifecycle management
because Effigy owns its shape. A repo-owned Compose file remains a supported
escape hatch with narrower guarantees.

## Architecture Overview

The local environment is assembled from these cooperating layers:

```
+-----------------------------------------------------+
|  effigy manifest (effigy.toml)                       |
|  +-----------------------------------------------+  |
|  | [containers.web]                               |  |
|  |   services.app = { catalog = "php-fpm", ... }  |  |
|  |   services.web = { catalog = "nginx", ... }    |  |
|  |   dns.routes = [{ domain = "project.test" }]  |  |
|  | [systems.dev.workspaces.app]                   |  |
|  |   container = "web"                            |  |
|  +-----------------------------------------------+  |
+-----------------------------------------------------+
|  effigy runtime                                      |
|  +-----------+ +----------+ +----------+ +--------+  |
|  | Catalog / | | Context  | | Gateway  | | Data   |  |
|  | Compose   | | Routing  | | DNS +    | | Volume |  |
|  | Assembly  | | + Exec   | | Proxy +  | | Mgmt   |  |
|  |           | |          | | HTTPS    | |        |  |
|  +-----------+ +----------+ +----------+ +--------+  |
+-----------------------------------------------------+
|  container backend (Colima or Docker + Compose)      |
+-----------------------------------------------------+
```

## 1. Service Catalog and Compose Assembly

### Problem

A repo-owned Compose environment can require hand-written Compose files
and Dockerfiles for every project. For a PHP project needing nginx, MariaDB, Redis, and Memcached,
that's significant boilerplate that gets copied between projects and maintained
in parallel.

### Solution

Effigy ships a **service catalog** — a collection of composable service
fragments that are assembled into a Compose document from manifest
declarations. The catalog is just files (compose snippets, Dockerfiles, config
files). Effigy's Rust code knows nothing about PHP, nginx, or MySQL. It knows
how to read fragment metadata, substitute parameters, and assemble compose
files.

### Catalog structure

```
catalog/
  php-fpm/
    compose.fragment.yml        # templated compose service definition
    Dockerfile                  # accepts build args for version, extensions
    service.toml                # parameter schema, defaults, capabilities
  nginx/
    compose.fragment.yml
    service.toml
    configs/
      default.conf              # generic PHP front-controller passthrough
      laravel.conf              # Laravel try_files + front controller
      wordpress.conf            # WordPress rewrite rules
      spa.conf                  # SPA with API proxy
  mariadb/
    compose.fragment.yml
    service.toml
    configs/
      my.cnf                    # sensible defaults
  postgres/
    compose.fragment.yml
    service.toml
  redis/
    compose.fragment.yml
    service.toml
  memcached/
    compose.fragment.yml
    service.toml
```

Each fragment's `service.toml` declares its parameter interface:

```toml
# php-fpm/service.toml
name = "php-fpm"
description = "PHP-FPM application server"

[params]
version = { type = "string", default = "8.3" }
extensions = { type = "list", default = [] }
document_root = { type = "string", default = "public" }
working_dir = { type = "string", default = "/var/www/html" }

[capabilities]
exec_target = true
shell = "/bin/bash"
```

### Manifest declaration

```toml
[containers.web.services.app]
catalog = "php-fpm"
version = "8.3"
extensions = ["pdo_mysql", "gd", "redis", "memcached", "intl", "exif"]
document_root = "public"

[containers.web.services.web]
catalog = "nginx"
variant = "default"
# OR: config = "infra/nginx.conf" for custom configs

[containers.web.services.db]
catalog = "mariadb"
version = "10.11"

[containers.web.services.cache]
catalog = "redis"

[containers.web.services.sessions]
catalog = "memcached"
```

### Assembly flow

1. Read service declarations from manifest.
2. Load matching catalog fragments (project > bundle `catalog/` > declared `[catalog.sources]` > compiled baseline).
3. Substitute parameters into fragment templates.
4. Assemble into a complete compose file.
5. Collect generated Compose, Dockerfiles/configs, shared-service renders,
   workspace/DNS rewrites, and user overrides in one in-memory kernel closure.
6. Observe returns the closure's digest and prospective immutable object path;
   it performs no runtime or Git writes. Prepare publishes through kernel
   Objects and the backend receives the generation root for asset references.
7. A changed render creates a new immutable generation. Admission pins the
   desired object reference; reset drops only its environment's references.

The [container runtime contract](../contracts/005-container-runtime-contract.md)
owns rendering, migration, export and reset semantics.

### Scoped host-to-guest file-event relay

Effigy watches only policy-approved writable bind mounts and relays changed
paths over per-container runtime exec streams. A shared-VM backend deduplicates
shared mount targets because one guest kernel sees the event; per-container
VMs receive one stream per selected container. The relay avoids feedback by
dropping metadata-only host events (including the `IN_ATTRIB` signal it creates
in the guest) and ignoring `.effigy/runtime` state. See the
[container runtime contract](../contracts/005-container-runtime-contract.md#host-file-event-relay-lifecycle)
for configuration, ownership, status and lifecycle details.

### Catalog distribution

The baseline catalog fragments are **embedded in the Effigy binary**. The
assembler reads the selected layer and contributes Compose and rendered assets
to the in-memory closure. Prepare publishes the complete immutable generation. A consumer
does not need a separate catalog checkout or network access for the baseline.

Catalog sources layer on top, highest priority first (Q-005, architecture
[026](026-feature-placement-and-command-surface.md#service-catalogs)):

1. **Project:** `infra/dev/catalog/` in the repo
2. **Bundle:** the pinned bundle's shipped `catalog/`
3. **Declared sources:** `[catalog.sources.<name>]`, pinned per checkout and
   moved by a host Prepare or `effigy bundle sync`
4. **Baseline:** embedded in the binary (lowest priority)

`effigy service list` shows each service's source and what it shadows.
`effigy service extract <service>` copies a baseline fragment into the project
catalog for customization. The installed catalog-pack layer is retired.

### Repo-owned Compose (retired)

Effigy owns the environment; Compose is the engine adapter (Q-004). Direct
`compose_file` ownership and `eject` are retired. v0.15 read a `compose_file`
environment for one release; v0.16 refuses it and names
`effigy container migrate <name>`, which writes the project-layer fragments
under `infra/dev/catalog/` with an unchanged render (contract 005).
`effigy container render <name>` shows the exact render.

### Design reference: DDEV

This model absorbs key patterns from DDEV:

- **Compose generation with layered overrides** (not static compose files)
- **Complexity lives in Docker images, not the orchestrator** (the PHP
  Dockerfile knows about extensions; effigy doesn't)
- **Framework-specific web configs are just files** selected by a parameter
  (the web-server config stays a selected file)
- **Composable add-on model** (additional services are compose fragments)

What this explicitly does NOT absorb from DDEV:

- DDEV as a dependency or driver
- DDEV's framework detection / auto-configuration
- DDEV's hosting provider integration
- DDEV's Traefik router (replaced by a Rust-native gateway)

### Nginx config flexibility

The nginx fragment ships named config variants (default, laravel, wordpress,
spa) selected via `variant =` in the manifest, plus explicit params for
rewrite/fallback behavior. For custom frameworks, the user either:

- provides their own config via `config = "infra/nginx.conf"`
- extracts the default variant and modifies it
- adds a new variant to their project-local catalog

The `default.conf` variant is a simple PHP front-controller passthrough that
works for most custom frameworks using `mod_rewrite`-style routing:

```nginx
location / {
    try_files $uri $uri/ /index.php?$query_string;
}
```

Genesis-style apps that do not use a `public/` front controller can stay on
the generic nginx config and set explicit params instead, for example:

```toml
[containers.web.services.web]
catalog = "nginx"
document_root = "."
rewrite_all_to = "/vendor/genesis.php"
asset_fallback = "/vendor/genesis.php"
error_page_404 = "/vendor/genesis.php"
```

## 2. Workspace Execution

A system can select a default workspace backed by a container:

```toml
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"

```

The built-in `test` command is configured under `[test]`, not as a task.
Ordinary repository tasks may set
`workspace = "app"` or `run_in = "container"`; `run_in = "host"` keeps a task
on the host. The selected system, workspace, execution binding, and effective
container policy determine the target. Built-ins that inspect or manage the
host remain host owned. Routing is explicit, and ambiguous or invalid targets
fail before side effects.

The host runner detects when it is already inside the workspace container. A
container handoff executes Effigy there when present; otherwise host-owned
transport runs the command with the mapped working directory and declared
workspace identity. `effigy exec` is the explicit ad-hoc path:

```sh
effigy exec composer install
effigy exec php artisan migrate
effigy exec --service db mysql
```

For the primary service, host-routed tasks and `effigy exec` use
`workspace_user` and `workspace_home`. An explicitly selected other service
retains its own user. Interactive terminals get a TTY; pipes and agents do
not. Host-to-container cwd mapping follows the declared mount, rather than
assuming the caller started at repository root.

Aliases provide named access to tools in another service:

```toml
[containers.web.aliases]
mysql = { service = "db", command = "mysql" }
redis-cli = "cache"
```

Host-visible aliases and container-local aliases have distinct installation
and cleanup owners. [Contract 005](../contracts/005-container-runtime-contract.md)
sets their precedence and safety rules. Most project commands remain normal
manifest tasks; aliases are for small interactive tools.

## 3. Dev Front Door and Managed Lifecycle

`effigy dev` is a repository task, normally a managed concurrent task with a
lifecycle process and workspace shell. The task selector resolves through the
ordinary task graph; the runner does not reserve `dev` as a built-in. Managed
mode gives the operator tabs for process output and a terminal, readiness
feedback, and an interrupt-aware closeout path.

There are two activation owners:

1. **Public shell sessions** (`effigy dev`, `effigy workspace`, and
   `stay_in_shell` tasks) prepare the runtime, reconcile gateway routes before
   opening the shell, then ask whether to bring the container down at exit.
   The prompt defaults to yes. Attached `effigy container up` still follows
   `on_task_exit`.
2. **Non-shell tasks** (`run_in = "container"`, deferred container requests,
   and bootstrap tasks) auto-start a needed runtime, bring up sibling services,
   wait for exec readiness, reconcile declared routes, and refresh a host
   lease. The default lease is five minutes; reuse refreshes it. An explicit
   `container up` or owned shell session keeps the runtime up beyond that
   lease.

The activation pipeline is typed in `effigy-runtime-plan`. The runner executes
its stages through adapters: policy validation, runtime start, mount
preparation, sibling-service readiness, exec readiness and recovery, gateway
and alias reconciliation, and lease refresh. Cleanup authority depends on
whether a public session or a task lease owns the environment. This avoids a
container task unexpectedly tearing down a workspace still in use.

`effigy container down` tears down the Compose environment; it does not stop
the Colima profile. `startup = "attached"` makes `container up` session owned,
with graceful shutdown on interrupt. Detached startup returns after readiness.

Every runtime read Effigy makes is bounded. A bring-up's reads after Compose
returns are bounded by one deadline: the environment's own declared
`[containers.<NAME>.health].timeout_secs` (60s when it declares none), started
when Compose returned. The restart-policy read that follows the apply spends
that budget first and the readiness wait spends the rest of it, so a runtime
that stops answering an inventory read is reported once, with the readiness
evidence and the probe child stopped and reaped at the deadline, instead of
holding the command open or being answered with a second Compose activation
(effigy#411). A read that names no deadline of its own still gets the standard
runtime read budget, so no inventory read waits out a hung runtime.

## 4. Host Gateway, DNS, HTTP, and TCP Aliases

Barge owns the gateway host in `barge-gateway`. It answers local DNS,
proxies HTTP and HTTPS by hostname, and listens for TCP service aliases.
Effigy's [gateway client](../../../src/runner/gateway_client/mod.rs) publishes
container and managed-listener routes and can serve the same gateway under
Effigy's identity. [Architecture 035](035-gateway-endpoint-store.md) owns the
machine database and reconciliation rules.

A manifest route can target a container service or a declared host listener:

```toml
[containers.web.dns]
[[containers.web.dns.routes]]
domain = "app.test"
service = "web"
port = 80
tls = true
```

`domains = ["app.test"]` with `domain_defaults` is shorthand for repeated
routes; an explicit route for the same domain wins. `target_host` takes a
`host:port` target and cannot be combined with `service` in one route. Linked
worktrees that do not share runtime identity rewrite the declared apex to
`<apex>-w<host-key>.<tld>` so HTTP routes and TCP aliases stay one set.
Generated TCP aliases and `container hosts` cookie domains use the first
resolved route's domain by default; `containers.<name>.dns.base_domain` can
override that apex without changing HTTP route names.
`effigy container hosts` exposes that map. The primary checkout keeps declared
names. Consumer apps still feed those names into public URLs, origins, cookies
and selectors; see Queue lead `af3ab7c7-b631-4d4f-9da7-f2949ded82f3`
for remaining consumer wiring.

Managed listener transitions keep a separate bounded receipt beside listener
state. The receipt records the supervisor's selected cause and launch
assignments, but does not authorize route, process or cleanup effects. Contract
005 owns its v2 schema, historical v1 reader behavior and incomplete-evidence
limits.

Managed listener startup distinguishes an explicit stop observed while waiting
from a readiness or report failure. That selected outcome is fixed before child
teardown; a later rollback signal cannot turn a failed startup into stopped.
Generic route cleanup preserves failed status and its bounded phase diagnostic.
An incomplete pre-publication cleanup retains the exact child generation as
unavailable, rather than claiming that startup continues or teardown succeeded.
Supervision admission and listener readiness are separate phases: the supervisor
publishes this activation's `starting` record before it waits on dependencies or
spawns a child, so a slow supervisor start or a slow activation publication is
supervision admission, never readiness. Readiness itself has two phases: while
the reserved port is closed and the child is alive the wait has no deadline, and
the declared readiness budget starts when the port first answers. The caller
waits on the supervisor's own record rather than a deadline of its own, so its
refusal keeps the supervisor's phase diagnostic, and a supervisor that exited
without publishing readiness is the failure it names.

For a directly spawned child, the supervisor observes kernel exit state without
reaping the leader. It stops surviving group members before reaping that leader
and returns the real child exit status. The unreaped child reserves its PID
through TERM, the existing grace period and bounded KILL settlement. This applies to directly owned readiness/stop cleanup, including a leader that
has already exited but remains unreaped. Ordinary natural-exit selection still
records the actual exit before state or route effects; surviving descendants
after that reap keep the generation held and prevent automatic restart. A bounded system process-table observation
is completion evidence, not identity or signal authority. Recorded-process
recovery still refuses absent, changed or uncertain leader identities when group
members remain; it cannot borrow the supervisor's owned Child capability.
Private public-CLI and native descendant controls cover this boundary. Real
Linux runtime and remote container cancellation remain separate unverified
limits; no consumer qualification exception follows from these controls.

Private loopback fixtures that read synchronously normalize accepted sockets to
blocking mode while retaining their existing read timeouts. Acceptance alone
does not prove request bytes are ready; a foreign-listener sentinel must not
lose its positive isolation probe to inherited nonblocking mode.

### Gateway process identity

Barge's per-user control socket authenticates the live host and reports its
identity and bound listeners. Effigy requests a stop only for a host with
identity `effigy`. Status and readiness use that control connection. On macOS,
Barge's bind broker supplies the privileged listeners and applies loopback
aliases on demand. The old gateway daemon and root migration are retired
[architecture 034](034-gateway-legacy-upgrade-recovery.md).

### Private gateway state

A disposable consumer selects an owner-only directory with
`--private-state-root` or `EFFIGY_GATEWAY_PRIVATE_STATE_ROOT`. Explicit DNS,
HTTP and HTTPS address overrides use loopback and port `0`. Consult status
for the actual bound addresses. The fixture root also holds the control
socket and the fixture's own machine database. Use the CA returned by
`gateway setup-tls` to verify HTTPS. See the
[private gateway workflow](../../guides/063-container-system-guide.md#private-gateway-for-disposable-consumers).

## 5. Persistent Data, Cache, and Volume Lifecycle

Generated Compose gives Effigy enough ownership to classify data safely.
Catalog fragments declare their named volumes. Project-scoped names prevent
accidental cross-project reuse. `container down` preserves data; `reset`
preserves data unless `--wipe-data` is explicit. `reset --keep-data` remains a
supported explicit preservation path. Import, production pull, and wipe
operations require confirmation; non-interactive callers use `--yes`.

The data surface covers `list`, `export`, `import`, `pull-production`, logical
SQL `dump`, and `seed`. `dump` writes local files by default. OCI destinations
are staged first and published only with `--push`, which reports the resulting
digest. `seed` stages local or `oci://` artifacts under
`.effigy/local/db-seeds/`, then dispatches the repository's
`data:seed` task. It currently targets the default container. The
[container guide](../../guides/063-container-system-guide.md#data-lifecycle)
shows command syntax and confirmation rules. The main shapes are:

```sh
effigy container data list
effigy container data export mysql-data ./mysql-data.tar
effigy container data import mysql-data ./mysql-data.tar --yes
effigy container data dump app=./app.sql
effigy container data dump app=oci://ghcr.io/acme/uat:2026-09-26 --push
effigy container data seed --db-seed app=oci://ghcr.io/acme/uat:2026-09-26
```

Import and production pull can overwrite local data. A JSON or non-interactive
caller gets no prompt and must pass `--yes` for an intentional mutation.
Dumping to an OCI address without `--push` only plans and stages the payload;
a digest-pinned reference is not a writable destination.

`effigy-data` owns pure target selection and database command plans. The runner
owns prompting, artifact adapters, container execution, and report rendering.
The shared database resolver classifies Postgres, MariaDB, and MySQL catalog
entries, reads declared databases and credential references, and rejects
missing or ambiguous targets. Secret values stay out of reports, and a
credential travels by name only
([contract 005](../contracts/005-container-runtime-contract.md#shared-data-targets-data-seed-data-dump)).

Cache and persistent volume cleanup are separate. Before Compose applies on any
bring-up path, volume-ownership admission pre-creates absent checkout-owned
named volumes (service volumes, compact `efv-` workspace caches and
secondary-service mounts) under its gate with both Effigy's ownership labels
and Compose's project/volume labels, because `nerdctl compose` drops per-volume
`labels:`. Only volumes whose declaration or mount targets prove a disposable
cache receive `com.effigy.persist=false`; anything uncertain is labelled
persistent, and existing, external, host-shared and `data_from` borrowed
volumes are left untouched. Generated Compose can put
Rust `target`, `node_modules`, and pnpm store paths on disposable named
volumes. `container cache list/prune` classifies those build caches;
`container volume list/prune` handles named volume ownership, dormant repo
volumes, and global orphans. Global cache prune requires the volume's own
Effigy ownership labels (`com.effigy.managed`, `com.effigy.project`,
`com.effigy.volume-name`). Both global prune commands require an explicit
disposable persistence label and a provably missing checkout. Paths under
conventional mount roots require evidence that the checkout filesystem is
available. Global prune warns when checkout ownership cannot be resolved.
Both commands protect
mounted volumes and volumes owned by a running project. Global orphan
classification compares both original and compact names against the checkout's
declarations. Explicit destructive operations require confirmation.

Global volume inventory uses the observed Docker endpoint and running Colima
containerd profiles. Cache inventory targets the configured profile or Docker
endpoint. The collectors inspect named volumes in bounded batches because
Colima forwards arguments through a VM command string. Container-list,
mount-inspect, volume-list and volume-inspect failures protect the affected
endpoint. List reports can retain rows from successful probes and mark gaps
with `complete: false` and per-profile `failures`. Prune applies through the
endpoints that supplied complete evidence. A failed removal stops further
removals on that endpoint. Prune exits 1 for incomplete discovery or removal,
with completed effects and endpoint failures in JSON `error.details`.

```sh
effigy container cache list --global
effigy container cache prune --global --yes
effigy container volume list --dormant
effigy container volume list --global --orphans
effigy container volume prune --global --orphans --yes
```

Cache classification uses mount targets as well as names so older opaque
`efv-*` volumes can still be recognized in the read-only inventory; it never
authorizes deletion. A named volume under an application data path is never
reclassified as disposable only because it is idle.

External host mounts use structured tables with `external = true`; legacy
string mounts remain repo-relative. Generated published ports bind to
`127.0.0.1` by default; a container may opt into `publish_address =
"0.0.0.0"`. These defaults protect local databases and admin endpoints from
unintentional LAN exposure.

## 6. Multi-Project Coordination

Host ports come from the OS or Compose: a generated service publishes
`127.0.0.1::<container-port>`, and `up` reads the assigned port back from the
running container into its route. Several environments therefore run together
without hand-assigned ports and without a machine-wide registry. A manifest pin
in `[containers.<NAME>.host].ports` is used as written and a collision names the
process holding it; `[containers.<NAME>.host].stable_ports = true` derives an
unrecorded port from the checkout path instead, without probing the runtime.

`container status --global`,
`container stats --global`, `container cache list --global`, and
`container volume list --global` expose machine-wide state; gateway status
shows registered routes.

A generated service may declare `shared = true` for bounded shared backing
services. The policy rejects unsupported variant/config combinations and
requires at least one local service. Sharing trades isolation for resource
use; it is explicit, not an automatic optimization.

Gateway domains are globally keyed by hostname. Linked worktrees receive
distinct effective names from the declared apex, so two live stacks can
register together. `effigy container retire` removes one scope's owned
resources by label and recorded identity without a global prune, and only
on the backend that produced each observation. Shared
routes stay when a worktree mixes isolated and shared-identity stacks;
repo-owned Compose volumes stay unless labelled mutable.

## Crate and Module Ownership

| Owner | Role |
| --- | --- |
| `effigy-catalog` | fragment schema, layered lookup, template rendering, compose assembly, volume classification and identity, catalog sources and fragment requirements |
| `effigy-manifest` | systems, workspaces, containers, DNS routes, services, lifecycle, host, data, and alias grammar |
| `effigy-containers` | effective policy, generated Compose, manager facade, Barge container-engine adapters, workspace transport |
| `effigy-exec` | host/container route decision, cwd translation, aliases, capability detection, readiness model |
| `effigy-runtime-plan` | typed activation stages and policy |
| `effigy-runtime` | runtime read/write/data/shell adapters |
| `effigy-data` | database target and seed/dump domain plans |
| Barge’s `barge-gateway` | DNS, HTTP(S), TLS, TCP aliases, host election and control |
| `effigy-managed` / `effigy-tui` | managed task process and tabbed operator session |
| runner | CLI dispatch, prompts, side effects, output, cleanup, and gateway reconciliation |

Engine primitives and Colima lifecycle live in the pinned `barge-containers`
crate (`barge_containers::{backend, docker, nerdctl, mount_spec, parse, compose,
health, colima, leases, environment}`), including scope and label primitives.
Phase 5B completes the substrate cutover. Effigy retains kernel environment
custody, pinned-directory store-gated record and lease publication, checkout
retirement, policy, workspace provisioning, DNS, gateway, data seeding, secrets
vault, and CLI/UI contracts:

- `colima.rs` declares Effigy's two managed profiles (`effigy`, `effigy-release`)
  and builds the one Barge handle, with `exec/colima_runtime.rs` mapping Barge
  errors to exec failures.
- `backend.rs`, `mount_spec.rs`, `exec/engine.rs`, and `exec/parse.rs` adapt
  `barge_containers::{backend, docker, nerdctl, mount_spec, parse}` into
  Effigy's store-backed backend selection, `ContainerPolicyError`, and
  `ContainerExecError`.
- `compose.rs`, `exec/compose_ops.rs`, `exec/compose_progress.rs`,
  `exec/compose_steps.rs`, and `exec/managed_stop.rs` delegate Compose targets,
  `up`/`kill`/`down`/`ps`/`logs`/`logs_invocation`/`exec` execution, progress
  parsing, and exec-group teardown (`stop_exec_group`) to
  `barge_containers::compose::Compose` across `effigy-containers`,
  `effigy-runtime` (`session`, `write`, `read`), and runner lifecycle/teardown
  paths while keeping Effigy's `effigy_ui::steps` presentation, K12 secret-free
  env handling (`Compose::up_invocation` retained custody for VM values),
  deadline enforcement before every `up` attempt/retry, `DetachedOutputRecord`
  log tail retention, `TerminalGuard` / process-group supervision on attached
  log streaming, and `OwnershipContext` guards. Whole-project
  container-preserving `Compose::stop_managed` has no Phase 5A Effigy caller.
- `health.rs` delegates TCP/HTTP health probes and readiness wait loops to
  `barge_containers::health` (`run_probe`, `wait_until_ready_with`), resolving
  non-`localhost` hostnames per attempt while preserving HTTP `Host` headers
  (`with_host_header`) and trying every resolved candidate address
  (`with_fallback_host`), while `health/readiness.rs` retains Compose-inspect
  per-service readiness diagnostics.

The current runner module locations are in the [package map](010-package-map.md).
The [runtime operation contract](../contracts/015-runtime-operation-pipeline-contract.md)
defines request, plan, adapter, and report responsibilities. Pure decisions
belong below the runner; host side effects and human prompts remain at its
edge.

## Example Manifest Boundary

```toml
[containers]
default = "web"

[containers.web]
driver = "colima"
profile = "effigy"
project_name = "client-dev"
primary_service = "app"
startup = "attached"

[containers.web.services.app]
catalog = "php-fpm"
version = "8.3"

[containers.web.services.web]
catalog = "nginx"
variant = "default"

[containers.web.services.db]
catalog = "mariadb"

[containers.web.dns]
[[containers.web.dns.routes]]
domain = "client.test"
service = "web"
port = 80

[containers.web.lifecycle]
on_task_exit = "stop"
shutdown = "graceful"

[containers.web.host]
mounts = ["./:/var/www/html"]

[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"

[tasks.seed]
workspace = "app"
run = "rhai:scripts/seed.rhai"
```

The manifest declares local infrastructure and task binding, not a production
provider topology. A repository that needs its own service definition writes
a project catalog fragment; the retired `compose_file` translates to one.
Release and provider export remain separate surfaces.

## Design Boundaries

- The catalog is data and templates. Rust assembly knows how to validate and
  merge fragments; it does not contain PHP, nginx, or database-specific
  branching for application behavior.
- The effective manifest and selected catalog determine generated Compose.
  Live container inspection cannot silently rewrite that source of truth.
- The gateway is a localhost developer tool, not a multi-tenant proxy.
  Owner/marker checks protect against foreign writes; they do not defend
  against the same UID or root.
- Persistent data, disposable cache, and orphan volume cleanup have distinct
  ownership and confirmation rules.
- Public shell closeout, non-shell task leases, and detached container
  operations have distinct lifecycle owners.
- Service and domain names are explicit. No framework detection or
  provider deployment assumption follows from a local catalog declaration.
- Linux workspace artifact builder placement, remote run, source sync and
  output collection belong to Barge's run layer (`run_targets`, `run_resolve`,
  `run_remote`, output records). Effigy keeps its CLI, artifact paths, publish
  gate and source-closure packaging.

Lease coordination and sweeps use `barge_containers::leases` with Effigy runtime
adapters and the existing sweep-lock directory. Checkout records remain gated by
Effigy. Kernel remote execution retains its own secret-free relay and recovery;
the Barge process transport does not replace that boundary.

`effigy qa:architecture:barge-container-boundary`, included in
`effigy qa:architecture`, keeps placement reads behind Barge's
`run_targets`/`run_resolve` APIs and leaves profile and sweep lock creation to
Barge. Effigy passes the existing `.effigy-profile-locks` and
`.effigy-sweep-locks` directories into those adapters; it does not create
duplicate locks or parse `run-targets.json` itself.

The gate also records the remaining raw runtime command sites and why they stay
at the runner edge: `doctor_ports.rs` performs a bounded Colima swap check and
reads the user's Docker context; `exec_command/colima_probe.rs` is the one
bounded Colima reachability probe that doctor and gateway recovery share; `permissions_gnu_accept.rs` creates and removes
the explicitly scoped GNU acceptance container; and
`gateway_registration/mod.rs` performs the confirmed profile restart during
gateway recovery. The profile and uninstall
commands retain direct Colima lifecycle and inventory operations, while
`exec_command/transport/colima.rs` preserves interactive terminal transport and
`support/runtime_commands.rs` performs bounded guest `du` queries over SSH.
`effigy-containers::colima` and `effigy-containers::compose` only resolve the
programs they pass into Barge's Colima and Compose adapters. The gate's
path-and-count allowances keep these exceptions narrow and require a matching
reason here when one changes.
