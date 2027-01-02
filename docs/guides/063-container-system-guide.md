# 063 - Containers for Local Dev

Use this guide when a repo wants a host-clean local environment with:

- databases, queues, or other backing services
- a workspace container for Linux-native app work
- local domains and gateway routing
- explicit lifecycle control through `effigy container ...`

This is the practical command guide for the container commands.

Use:
- this guide for the direct `effigy container ...` commands and container
  manifest shape
- [`064-system-workspace-and-dev-contract.md`](064-system-workspace-and-dev-contract.md)
  for the model behind `container`, `[systems]`, `workspace`, and `dev`
- [`067-catalog-services-reference.md`](067-catalog-services-reference.md)
  for the shipped service catalog inputs

## Inspect the exact environment render

Run `effigy container render <NAME>` (or add `--json`) to inspect the exact
Compose files and generated assets, generation path and digest without changing
runtime state. The reported path is prospective until `container up` prepares
and publishes that immutable generation. Unassigned ports stay explicit in the
render. Existing generated files migrate automatically on the next Prepare.
Reset removes only that environment's references; sibling renders are preserved.

Each catalog `isolated_dirs` path is a separate named volume over the source
bind, including root `node_modules`, nested dependencies and Rust targets in
worktree stacks. Mounts are part of a service's rendered configuration, so
there is no separate mount-drift detector: `container up` runs one apply
(`compose up -d --build --remove-orphans`, no recreate flag) and Compose
recreates exactly the services whose configuration changed, mounts included. A
live task holder keeps the running stack and is attached to it; it is never
recreated under.

An isolated volume overlays a directory inside the checkout, so that host
mount point must exist for the runtime to mount over it. `container up` and
routed-task preparation create a missing host directory for the primary
service's nested isolated volumes before the apply. The created directory never
replaces a file and never follows a symlink. Effigy never repairs a host bind
by recursively changing its ownership.


## Container secret runtime files

Local container bring-ups can use the adjacent local-dev vault key without a
prompt, including `container up` and tasks that start the container. CI and
isolated external task sources do not use that key. Compose environment delivery
recreates an unheld stack when its resolved secret values change.

With `secrets.delivery = "runtime-files"`, generated stacks mount staged secret
files read-only before the primary service starts. They survive container
restarts and are removed on teardown. See the [secrets guide](075-secrets-and-vault-guide.md)
for configuration and refresh behavior.

## Start Here

Shortest path:

1. declare a named container in `effigy.toml`
2. run `effigy container up`
3. use `effigy container shell` or a task such as `effigy dev`
4. run `effigy container down` when you want the environment gone

## Catalog paths in container tasks

Existing standard commands such as `run = "cd {repo} && bun x tsc --noEmit"`
keep their placeholders when a host aggregate invokes a container leaf.
`{repo}` and `{project}` become the selected catalog's container-mapped path;
a nested catalog keeps its suffix under the workspace mount. The same aliases
in task environment values use that path. Host tasks continue to use host
paths, and env-file/configuration lookup stays on the host.

Use `effigy <catalog>/<task> --plan` to inspect the selected runtime and rendered
command. Catalog and `cwd` metadata still describe host selection. Arbitrary
literal host paths and arguments are preserved, so a hard-coded host path is
not automatically portable. Mapping a command does not prove that its service
mounted the workspace. Mixed container sequences keep their existing handoff
behavior; this does not add inline standard-task support or Linux admission.

## Host prerequisites (macOS)

Container features are host-dependent. Install only what the features you use
require.

### Containers (required)

Effigy supports two local backends today:

- Colima/containerd
- Docker Desktop

Repo manifests still declare their runtime intent, so many repos remain
Colima-first. Docker/Desktop is now a first-class override and bootstrap path,
not a side escape hatch.

```bash
brew install colima
```

Effigy starts the configured Colima **profile** on demand (from
`[containers.<name>].profile`). You can still manage it directly when needed:

```bash
colima list
colima stop --profile <profile>
```

Docker Desktop is optional. Install it when a repo or bootstrap session should
run through the Docker backend:

```bash
brew install --cask docker
```

Useful backend controls:

```sh
effigy config set containers.backend containerd
effigy config set containers.backend docker
effigy doctor --verbose
```

### OCI artifacts (optional)

If you use `data dump --push`, `data seed` with OCI refs, or
`effigy state artifact` commands, install `oras`:

```bash
brew install oras
oras login ghcr.io
```

Effigy uses the normal registry-client auth store. It does not accept tokens in
artifact refs or env files.

### HTTPS gateway routes (optional)

In ordinary operator mode, if you use local domains with `tls = true`, install
`mkcert` and run the one-time trust-store install:

```bash
brew install mkcert
mkcert -install
```

Effigy also provides `effigy gateway setup-tls` as the “do the right thing”
helper for mkcert-backed TLS. For disposable mode without host trust changes,
use the [private gateway workflow](#private-gateway-for-disposable-consumers)
instead; do not run `mkcert -install` for that fixture.

Common commands:

```sh
effigy container up [--require-fresh-volumes]
effigy container <NAME> up [--require-fresh-volumes]
effigy container down [--no-vm-cache-drop] [--expect-lease-id <ID> [--expect-lease-revision <N>]]
effigy container <NAME> down [--no-vm-cache-drop] [--expect-lease-id <ID> [--expect-lease-revision <N>]]
effigy container status --global
effigy container stats --global
effigy container <NAME> status
effigy container profile status
effigy container profile resize
effigy container profile purge --yes
effigy container profile recreate --disk 180 --yes
effigy container <NAME> logs
effigy container <NAME> shell
effigy container <NAME> data list
effigy container <NAME> data export <VOLUME> <PATH>
effigy container <NAME> data import <VOLUME> <PATH>
effigy container <NAME> data pull-production
effigy container <NAME> reset --keep-data [--no-vm-cache-drop]
effigy container migrate <NAME>
effigy container hosts
effigy container scope [--repo <PATH>] [--json]
effigy container retire --yes
effigy container retire --worktree --yes --json
effigy container retire --dead --yes
effigy container cache list --global
effigy container volume list --dormant
```

Default resolution:

- when `<NAME>` is omitted, Effigy resolves `[containers].default`
- if no default exists, Effigy fails clearly instead of guessing

Useful flags:

- `--attach` / `--detach` override manifest startup mode for `up`
- `--service <NAME>` focuses `logs` or `shell` on one service
- `--global` turns `status` and `stats` into cross-project views
- `--command <CMD>` runs one command string inside the service via `sh -lc`
- `--bounded` opts a `--command` run into bounded finite capture and requires `--deadline-ms`, `--stdout-limit-bytes` and `--stderr-limit-bytes`; a bounds failure, read failure, incomplete output or deadline is an error even when the inner command exits `0`, and `--json` emits the `effigy.container.bounded-exec.v1` payload on both success and refusal
- `reset` preserves persistent named volumes by default
- `--wipe-data` deletes persistent named volumes during `reset`
- `--keep-data` remains accepted as a compatibility alias for reset's default
- `--json` returns machine-readable payloads for non-interactive paths
- `down --project <PROJECT> --profile <PROFILE> [--volumes]` tears one project's stack down on one Colima profile from any directory, with no checkout or `effigy.toml`. It removes the project's Effigy-labelled containers and its Compose networks, then (with `--volumes`) its volumes, including persistent ones. It reads only the named profile: a stopped or unreachable profile is an error, never started, and unlabelled or other projects' resources are never touched. Routes of a removed checkout are withdrawn once no container on the profile still belongs to it
- `hosts` prints the effective HTTP and TCP host map for this checkout
- `retire --yes` removes every container, volume (including rendered compact `efv-` caches and container anonymous volumes) and network the backend labels for this checkout; `--keep-data` keeps named and anonymous volumes and lists them, `--worktree` safely retires only a runtime-scoped worktree or marked ephemeral clone (with additive JSON `outcome`: `retired`, `nothing_to_retire`, `not_applicable`, or `incomplete`), and `--dead` retires stacks whose checkout path is gone

### Bounded finite command capture

The plain command shell captures the whole command output before emission with
no caller deadline and no stream budget. When a caller needs a hard bound, opt
in explicitly:

```sh
effigy container web shell \
  --command "php artisan some:report" \
  --bounded --deadline-ms 30000 \
  --stdout-limit-bytes 1048576 --stderr-limit-bytes 262144 --json
```

Each bound is a strictly parsed positive integer validated before any effect
(`--deadline-ms` 1..3600000, stream limits 1..67108864). One absolute deadline
is created before runtime discovery and carried through runtime liveness and
identity inspection, primary workspace Effigy identity and architecture
probes, pinned guest verification, user command execution and the final drain.
It never builds, downloads or copies a workspace artifact: an unprepared or
stale guest refuses and names the host re-prepare command. Each process capture
uses the same bounded reader; requests and processes use the remaining deadline.
A phase that
returns after expiry refuses before the next phase or user command is spawned.
Synchronous local filesystem calls cannot be interrupted mid-call; the shared
deadline is checked before the next external operation and at phase boundaries.

Discovery also proves which container the command will reach: one compact,
budgeted runtime listing must show exactly one running, non-oneoff container of
the selected service whose checkout and scope labels name this checkout. Every
later effect that needs the container (the pinned guest verification and the
command itself) targets it by full ID, so a same-named project in another
checkout is never used. The listing is one extra preparation capture of roughly
a hundred bytes.

Workspace identity refresh keeps the existing primary-service repair selection,
but the bounded runtime may refuse a repair that the plain shell would have
more time to complete. The repair uses the operation's remaining deadline and
budgets; bounded refusal does not fall back to unbounded shell preparation or
launch the requested command.

The stdout and stderr budgets are cumulative across the whole operation,
including preparation captures and the existing missing-workspace-user
fallback, so neither preparation nor a second attempt can reset the hard total.
`retained` reports all bytes retained by the operation. The returned `stdout`,
`stderr`, `stdout_bytes` and `stderr_bytes` contain only the completed user
command capture. JSON also reports `preparation.captures` and per-stream
preparation retained counts; these are additive fields in schema v1. Those
retained counts cover process stdout/stderr; downloaded artifact bytes are not
stream output. Local manifest and artifact selection checks are synchronous
and do not capture command output.

Overflow of either stream, a stream read failure, incomplete output, or an
expired deadline all refuse, and the retained prefix is never reported as
success. Selection stays on the existing checkout/profile/service/working-
directory resolution. A complete in-budget capture with a nonzero inner exit
still fails with the inner code, which is distinct from the bounds and deadline
reasons. Human mode emits retained command stdout/stderr only after a successful
inner exit; a nonzero exit returns safe failure details without writing captured
bytes.

The `--json` payload is versioned `effigy.container.bounded-exec.v1`. Success
returns the bounded command bytes and counts; a refusal returns a stable reason,
phase, optional stream name, limit and safe counts, plus a versioned
`refusal_observations` block. Every observation in that block is structural and
secret-free, taken at one snapshot from the original operation clock:
`operation_elapsed_ms`, `remaining_budget_ms`, `preparation_elapsed_ms` and
`attempt_elapsed_ms` (the attempt fields are null when no attempt began), a
`spawn_disposition` (`not_attempted`, `attempted_not_confirmed`, `spawned` or
`unknown`) for the owned host client only, and per-stream `stdout`/`stderr`
objects with a `state` (`pending`, `eof`, `overflow`, `read_error`, `unknown`)
and `retained_prefix_bytes`/`read_bytes` counts carrying explicit
`exact`, `lower_bound` or `unknown` semantics. A pending stream is a lower
bound, never a zero claim; an EOF-complete or overflowed stream's retained
prefix is exact; a read failure's counters are final and exact for a prefix
that was never delivered. The refused attempt's prefix is the failed-prefix
accounting: it is reported separately from the completed-capture `retained`
totals, never added to them, and never charged twice against the cumulative
caps. `leader_exit_observed` stays `unknown` unless the leader was safely
seen still running within the budget. The block appears only on transport
refusals and true pre-step budget boundaries; phase failures that are decided
about completed captures (a probe that exited nonzero or returned unusable
identity data) or about non-transport steps carry no block, so a spawned and
completed capture is never mislabeled `not_attempted`. A stream `read_error`
is not inducible through real spawned pipes; it is qualified at the
production reader plus the snapshot mapping. The block never carries bytes,
argv, environment, raw errors or digests, and equal preparation and
cumulative counts still prove nothing about a failed command's output.
Launch diagnostics on both
human and JSON surfaces exclude raw argv, command strings, configured
container/service names, output, credentials and host error payloads. The
schema-v1 `container` and `service` keys retain their shape and contain the
literal `[redacted]` on launch failure. Other failures also do not echo
captured output or credentials. Terminating the owned host client group is not
proof that a remote container process stopped:
`remote_cancellation` stays `unverified`, no remote PID is guessed and an
uncertain command is never automatically repeated.

## QA Recipe

When container shell behavior changes, rerun the two repo-owned checks below
before trusting the result.

### 1. Prove exec readiness handling

This task pins the drift path end to end:

- status reporting exposes `primary_service_exec_ready`
- runtime status warning text stays stable

```sh
effigy qa:architecture:container-exec-readiness
```

Use this when the change touches:

- `container status`
- workspace or container handoff
- primary-service exec probes
- runtime drift or recovery behavior

### 2. Re-profile the live shell path

This task runs the real `container shell --command 'true'` path against the
maintained local fixture matrix and writes reports under:

- `.effigy/perf/container-shell-matrix/README.md`
- `.effigy/perf/container-shell-matrix/summary.json`
- `.effigy/perf/container-shell-matrix/*.md`

```sh
effigy perf:container-shell-matrix
```

Each report now includes:

- full `container status` output
- `primary_service_exec_ready`
- traced backend invocations
- steady-state timings

The JSON summary is the compact machine-readable view:

- one entry per target repo
- `primary_service_exec_ready` as a boolean
- traced `real` time as the exact `/usr/bin/time -p` value
- steady-state `real` timings as exact `/usr/bin/time -p` values
- the matching markdown report path

Current matrix intent:

- a decodelabs library fixture
- a decodelabs app fixture
- an underlay workspace fixture

If a timing result looks good but `primary_service_exec_ready` is `no`, treat
that runtime as unhealthy and fix the drift before trusting the number.

If you need to compare runs later, keep the emitted `summary.json` as a saved
baseline and diff it outside the task. The repo-owned surface stops at
producing one clean cross-repo report plus one compact machine-readable
artifact.

## When To Use `container`

Use `container` when you want to:

- bring a declared local environment up or down directly
- inspect logs or open a shell in one container service
- export, import or reset environment data
- operate a simple compose-backed repo without the fuller systems and
  workspaces wiring

If the question is instead:

- how should `dev`, `[systems]`, and `workspace` fit together?
  - use [`064`](064-system-workspace-and-dev-contract.md)
- which service inputs does a catalog support?
  - use [`067`](067-catalog-services-reference.md)

## Manifest Shapes

### Managed host listeners

Host processes that serve a browser route can declare the listener they own.
Effigy gives the listener its address and verifies the child generation's own
listening socket against it: no adapter is needed. Declare a fixed unprivileged
loopback port such as `bind = "127.0.0.1:4173"`, or declare port `0` to let
Effigy choose one: before any child launches it takes the address that process
last published (a restart or a re-`up` keeps it, so a dependent's
`internal_url` stays valid) or, on a first start, asks the OS for a free
loopback port. There is no port range behind that choice, and nothing else
records it.
A declared port is the manifest's own: it is used untouched and is never
reserved.
For disposable profiles, point `EFFIGY_GATEWAY_PRIVATE_STATE_ROOT` at an owned
private root and start that instance with `gateway setup-tls` and `gateway up`
using the same `--private-state-root`. This keeps trust and route state scoped
to the profile.

```toml
[[containers.web.host_processes]]
name = "frontend"
run = 'exec ./scripts/start-frontend'
cwd = "."
restart = "on-failure"

[containers.web.host_processes.listener]
bind = "127.0.0.1:4173"

[containers.web.host_processes.listener.readiness]
path = "/health"
status = 200
timeout_secs = 60

[containers.web.host_processes.listener.route]
domain = "frontend.example.test"
tls = true
```

Listener routes go to the shared gateway, so browsers reach them like any
other container route. Set `EFFIGY_GATEWAY_PRIVATE_STATE_ROOT` to publish them
to a private gateway instead (see below).

After the container services are ready, independent host listeners can start
while other listeners are still building or answering their readiness probes.
A host process waits only for the processes its `depends_on` names; no earlier
process holds it. Use `depends_on` when a process needs another listener's
verified route before it starts. Bring-up still waits for every listener's readiness result before
reporting the stack ready or reporting partial exposure.

Switching between the container environment and managed host listeners needs no
manual route cleanup. When a listener claims a gateway domain that the same
checkout and scope already published as a container route, Effigy hands the
route over in one locked transaction, and the container environment may keep
running. Starting the container environment again takes the domain back once
the recorded listener generation is no longer live. Starting either
environment while a conflicting environment of the same checkout and scope is
live is one preflighted handover: Effigy first checks everything that could
refuse (foreign route claims, loopback pool capacity, manifest, policy and
ownership validation), ends every live headless managed owner bound to
the losing environment through the same path as `effigy <task> stop`
(one line names each managed task ended; any other environment's owner is
never touched) and waits for the owner's real settle: its whole stop
cascade finishes - owned processes gone, exec'd container-side groups
ended through the exec adapter, every task lock released through the
lock owner-token rules - on a derived settle budget, never a fixed
guess. The owner's cascade already brought its environment down, so
the handover verifies that and races no second conflicting down, then
brings the live environment down whole if anything is somehow still
live - host processes and listeners stopped, routes withdrawn,
containers stopped, data kept - and starts the requested one, printing
one line naming the handover. The handover refuses only when ending a
bound managed owner or stopping the live environment itself fails, and
names what is still running without advising the stop that is already
in progress; the stopped environment restarts with a plain `up`. Another checkout or
worktree generation still refuses, and stopping the old container
environment never removes the handed-over listener route.

Host processes are environment-owned kernel runs. Each
`[[containers.<env>.host_processes]]` entry is one detached run in the
checkout's environment journal, owned by its own kernel resource, with custody
of its child process group. They start after the environment's services are
ready, in `depends_on` order (a dependency must declare a `listener`), and the
declared `restart`, `restart_delay_ms`, `shutdown_signal` and
`shutdown_grace_secs` apply. `effigy container up` waits for each listener's
declared readiness and then detaches; that wait has no deadline of its own, so
an app that compiles for minutes before it binds does not fail the `up`. If the
bring-up is interrupted, the kernel stops what it started.

A host process that fails keeps being replaced on its restart backoff (the
declared delay, doubling to a 30-second cap, with no attempt limit), so a
failure that clears by itself, such as macOS refusing access to a drive until
it is granted, recovers without a new `up`. When the same failure repeats, the
log keeps its first full block and then one summary line on the second
occurrence and every tenth after it, naming the cause, the attempt count, when
it began, the next retry and `effigy container <env> restart <process>` to retry
at once. A different cause (another exit code or HTTP status counts as one), a
clean exit, a dependency-driven replacement, or a generation that ran for at
least the 30-second cap begins a new count. `effigy container status` appends
the same facts to the process's row, and `status --json` carries them under
`host_processes[].failure` (`cause`, `attempts`, `since`, `next_retry`,
`retry`) from the second occurrence, while the supervisor is still retrying a
launch, listener startup or route failure. Repeated non-zero exits of a running
process are counted in the log only.

Before any host process starts, Effigy also checks the JavaScript install
behind the process's package root against the checkout's lock, when the
manifest declares `[package_manager].js` and the lock is the text Bun lock or
npm's `package-lock.json`. The comparison uses the resolution visible to that
package: in a Bun workspace a member with its own scoped
`<workspace>/<dependency>` lock entry is compared against that entry, and a
member without one against the hoisted root resolution, so a multi-version
workspace needs no special handling. An installed copy that disagrees refuses
the start and names the frozen install that fixes it (`bun install
--frozen-lockfile`, `npm ci`, or `effigy bootstrap` when declared). A missing
install, an unreadable lock format, and a machine-local `effigy deps link`
package are not drift and never refuse here.

A managed session bound to this environment shows each host process as its own
tab, in declaration order, with a status line and its live log, next to the
session's workloads — in hybrid and container placement alike
([guide 012](012-dev-process-manager-tui.md#3-managed-contract)). A plain
`[tasks.dev]` bound to the environment needs no `concurrent` entry per host
process; the environment's declaration is the tab set.

`effigy container down`, `reset` and a session's settle stop host processes
through the kernel and report every stop, for example
`[host process] frontend stopped (run 7k2…, pid 47120, SIGTERM then SIGKILL, exit 137)`.
A process that ignores its shutdown signal is killed after its grace and named
with its PID and the signals that were sent; a process that could not be
confirmed stopped is reported as residue, never dropped. A host process that
exits is recorded with its exit code and its last log lines under
`.effigy/runtime/host-processes/<env>/<name>.log` (mode `0600`, redacted before
writing). Each supervisor run starts a fresh file and rotates the previous
run's redacted log to `<name>.previous.log` so one restart of history stays
readable; any older raw log from an earlier version is set aside under a
`<name>.log.legacy.<run>` name without deleting it and is never shown. A
damaged or half-written log never blocks the next start, though a power cut can
lose the last few lines. `effigy container status`
(and `status --json` under `host_processes`) shows each host process's run,
state, PID, last exit and listener state.

An environment started by a pre-v0.15 build can leave a `<name>.pid` record or
its `<name>.spec.json` input behind. The next `container up` or `container down`
deletes it with one line and carries on: those supervisors are gone, so a
record from one that died with a reboot never blocks an `up`.

`container up --detach --json` returns each ready listener's actual address,
internal URL, public URL, generation and state-file path. A linked worktree
or marked ephemeral clone publishes its checkout-scoped name, so the same
declared `domain` can run in several checkouts at once. The primary checkout
keeps the declared name. A listener result looks like this:

```json
{
  "name": "frontend",
  "status": "ready",
  "runtime_generation": "runtime-generation-token",
  "generation": "child-generation-token",
  "address": "127.0.0.1:4173",
  "internal_url": "http://127.0.0.1:4173",
  "public_url": "https://frontend.example.test",
  "declared_route_domain": "frontend.example.test",
  "route_domain": "frontend.example.test",
  "route_tls": true
}
```

Effigy sets `EFFIGY_MANAGED_HOST_LISTENER_BIND` to the listener's loopback
address (the declared one, or the one it chose for a port `0`), `HOST` and
`PORT` to that address and port, and `EFFIGY_HOST_PROCESS_PUBLIC_URL` and
`EFFIGY_HOST_PROCESS_INTERNAL_URL` to its own route origin and listener
endpoint. Any ordinary server that listens on `$HOST`/`$PORT` is a managed
listener: Effigy sends the readiness request to that address and publishes the
route when it answers.
`run = 'exec effigy profile:api'` is enough. A server that compiles for minutes
before it serves needs no adapter and no oversized timeout: while its port is
closed the wait has no deadline, and a cold build's compile time is never spent
against `readiness.timeout_secs`.

`HOST` and `PORT` are the listener's address, so they replace
an ambient `HOST`/`PORT` inherited from the shell Effigy was started in: a
server that reads them binds the port the gateway route points at. Only a value
the manifest itself declares outranks them (for example an adapter that must
see a specific `HOST`), and `EFFIGY_MANAGED_HOST_LISTENER_BIND` always carries
that address unconditionally.
The process must bind strictly to the requested address: a wildcard bind
(`0.0.0.0:<port>`) is a different address, so the port stays closed and
the wait continues until that child exits. Readiness is an
HTTP `GET` to the configured path with the effective route domain as `Host`;
only the configured status makes the listener ready.

Startup has two phases, and only the second one has a deadline. While the
listener's port is still closed and the child is alive, Effigy waits with no
deadline at all and writes a progress line to the process log about every thirty
seconds; the child exiting is what fails the generation. `readiness.timeout_secs`
starts once the port first accepts a connection and bounds reaching the
configured status from there, so a build that takes twenty minutes and a server
that answers in a second both start. A failed startup returns an error and
leaves a `failed` state instead of publishing an endpoint, and the diagnostic
names the listener address, the readiness request and the last probe outcome (or
the child's exit code). A listener address that another process already answers
fails the start naming that port.

Once published, the route stays published while the supervisor's run is alive
and the port keeps answering: Effigy probes that port every five seconds, and
three consecutive misses withdraw the route until it answers again. A miss
never restarts the child, and a dependency change replaces a dependent only
when the dependency's supervisor generation changed.

The host process run's checkout journal remains the current status source after
startup. Use `depends_on = ["frontend"]` on another host process to wait for
readiness and receive `EFFIGY_MANAGED_HOST_FRONTEND_INTERNAL_URL`,
`EFFIGY_MANAGED_HOST_FRONTEND_PUBLIC_URL`, and
`EFFIGY_MANAGED_HOST_FRONTEND_GENERATION`. When the listener's supervisor
replaces its child generation, the dependent process restarts with its new
endpoint environment. Effigy withdraws the route before stopping or replacing a
child generation.

A host process starts when the listeners in its `depends_on` are ready, and
holds no later process. Launches still run one at a time, in declared order
among the processes that are ready to start. `background` and `start_after_ms`
were removed; a manifest that sets either is refused with the file and the
entry named.

Fixed ports must bind exactly and fail on collision. Static `target_host` routes
keep their existing external-target behavior.

### Restart one host process

`effigy container <NAME> restart <process> [<process>...]` is `up`'s start path
for the processes you name. Each one's current generation is replaced, its
declared readiness is awaited and its route is published again; the
environment's containers and every other host process keep running untouched.
It is the way to act on one process - stop `farmyard-jobs` with
`effigy run stop <run>`, work through the API, then
`effigy container web restart farmyard-jobs` - without paying for a whole
`container up`. A process stopped with `run stop` is simply started again.

A process that `depends_on` a restarted process is restarted after it, in
dependency order, and named as a dependent in the output, because its readiness
and route read that dependency. A process that does not depend on a restarted
one is never touched. An unknown process name fails before anything changes. An
environment that is not up is named in one warning and the named processes start
anyway: an environment that declares only host processes has no containers to
prove. A restarted listener keeps the address it published, so a
dependent's `internal_url` keeps working. A restart holds the environment's gate
for its replace step - the stop plus the spawn - and releases it before the
readiness wait, so a `down` from another shell still stops a listener that never
answers instead of waiting out the restart's gate budget.

```
[host process] farmyard-jobs restarted (run 7k2…, listener 127.0.0.1:41873, route https://jobs.example.test)
[host process] scheduler restarted (run 91x…, dependent)
```

`--json` reports the same set under the container envelope as
`effigy.container.restart.v1`, with one `restarted` entry per process naming its
`run`, whether it was a `dependent`, and its `listener` when it declares one.

### Host process environment

A host process `env` value is literal text plus `${...}` references to facts
Effigy has already resolved for this environment. Effigy validates the names
when the container policy loads, so a typo fails at load with the offending
`env` key and the list of valid names. Values resolve when the process starts,
after Prepare assigned the published ports and after every declared service
reported ready. `$${` writes a literal `${`.

| Reference | Value |
| --- | --- |
| `${service.<name>.host}` | address the service is published on (`127.0.0.1` by default) |
| `${service.<name>.port}` | the service's published host port |
| `${route.<domain>.public_url}` | a gateway route's public origin, by declared or scoped domain (container route or managed listener) |
| `${host_process.<name>.public_url}` | a managed host listener's own public origin (its own name included) |
| `${host_process.<name>.internal_url}` | a managed host listener's loopback endpoint |
| `${domains}` | the declared domain set, comma separated |
| `${apex}` | the shared apex of the declared domains (the cookie domain) |
| `${gateway.https_port}` | the active gateway's HTTPS port |

```toml
[[containers.web.host_processes]]
name = "api"
run = 'exec ./scripts/api'
env = { DATABASE_URL = "postgres://app:secret@${service.postgres.host}:${service.postgres.port}/app",
        COOKIE_DOMAIN = ".${apex}",
        SELF = "${host_process.api.public_url}" }
```

A reference whose value is not knowable yet (a service the render publishes no
host port for, or gateway TLS that is not configured) fails when the process
starts rather than guessing.

Host processes also receive the active gateway's CA, so a host-side client can
call its own HTTPS route:

- `EFFIGY_GATEWAY_CA_FILE` is the neutral name, set whenever the CA is known.
  A private gateway (`EFFIGY_GATEWAY_PRIVATE_STATE_ROOT`) contributes
  `<root>/ca/rootCA.pem`; the shared gateway contributes mkcert's root CA.
- `NODE_EXTRA_CA_CERTS` and `SSL_CERT_FILE` are filled in for Node/Bun and for
  curl, Python and Ruby respectively. Effigy sets these only when the operator
  has not already exported them and the process does not declare them, so an
  operator trust store is never replaced.

### Secrets for a host process

Set `secrets = "required"` to start a host process with the repository's
declared secrets that target `tasks`:

```toml
[[containers.web.host_processes]]
name = "api"
run = "python3 scripts/profile_env.py exec dev -- ./target/debug/api"
secrets = "required"
```

Any command works, including a wrapped one. The process gets the values in its
environment, and keeps them when it restarts. It never gets the vault
passphrase, and no other host process gets its values. An `env` entry wins over
a secret of the same name, and values are redacted from the process's log.

`effigy dev` opens the vault with the local-dev key when it has one, so it
doesn't ask. It still asks once if another host process runs `effigy ...`
directly, because that command needs the passphrase. `effigy container up` and
`effigy container <env> restart <process>` need the passphrase: from
`effigy secrets unlock`, `EFFIGY_SECRET_PASSPHRASE` or a prompt. Without any of
those, nothing starts or stops.

### Readiness failures

A readiness request is one HTTP/1.1 `GET` to the configured path. Effigy reads
the status line and accepts only the configured status. A refused connection
means the app has not opened its port yet, so the wait carries on without a
deadline; missing or malformed status lines, and other statuses, mean the port
is open and the declared timeout runs. A consumer server does not need to keep
its read side open or answer in one write.

When startup fails, `<name>.listener.json` keeps a one-line `diagnostic` for
the failed generation: the listener address, the readiness path and status, and
the last probe outcome (or the port that already answered, or the child's exit
code). The diagnostic does not release, signal, or publish anything, and the
top-level `status` remains the current state. It is described in the managed
host listener section of the container runtime contract.

- declare services from the catalog; a service the catalog lacks gets a
  project fragment under `infra/dev/catalog/<name>/`
- a repo-owned `compose_file` is retired; `effigy container migrate` writes
  its catalog fragments (below)

### Catalog-Driven

```toml
[containers]
default = "web"

[containers.web]
driver = "colima"
startup = "attached"
profile = "effigy"
project_name = "my-app-dev"
primary_service = "app"

[containers.web.services.app]
catalog = "workspace-rust-bun"

[containers.web.services.db]
catalog = "postgres"

[containers.web.services.cache]
catalog = "redis"

[containers.web.dns]
routes = [{ domain = "my-app.test", tls = true }]

[containers.web.lifecycle]
on_task_exit = "stop"
shutdown = "graceful"
detach_timeout_secs = 10

[containers.web.host]
mounts = ["./:/workspace"]
```

`workspace-rust-bun` stays a toolchain image by default (`browser_runtime =
"none"`). Set `browser_runtime = "chromium"` on that service to install
Debian Trixie Chromium shared libraries and a basic font set at image
build. The image does not ship Chromium, Playwright, or Node; the consuming
repo still downloads its own browser revision. Changing the value requires
an image rebuild. See [`067`](067-catalog-services-reference.md) for the
full parameter surface.

### Sharing service data with another environment (`data_from`)

A container environment can borrow another environment's service data volumes
with `data_from`. Services that both environments declare with the same name
and the same catalog entry mount the named environment's volumes — one
Postgres, one Silo bucket per checkout. Switching between the two
environments hands the other live environment over whole: `container up`
brings it down with data kept before starting the requested one and prints
one line naming the handover, with no refusal.

The hybrid shape from a bundle `dev` profile plus its container twin is the
canonical example:

```toml
[containers.dev]
primary_service = "app"

[containers.dev.services.app]
catalog = "workspace-rust-bun"

[containers.dev.services.db]
catalog = "postgres"

[containers.dev.services.s3]
catalog = "silo"

[containers.dev-hybrid]
primary_service = "app"
data_from = "dev"

[containers.dev-hybrid.services.app]
catalog = "workspace-rust-bun"

[containers.dev-hybrid.services.db]
catalog = "postgres"

[containers.dev-hybrid.services.s3]
catalog = "silo"
```

`dev-hybrid` mounts `dev`'s `db` and `s3` volumes for the same checkout and
worktree scope; a linked worktree borrows that worktree's volumes, never the
primary checkout's. `app` and everything else about the environment —
project name, published ports, routes — stays separate. Services that only
one side declares keep their own volumes.

Validation refuses, at manifest load, an unknown or self target, chains or
cycles, driver mismatches, a `compose_file` awaiting migration on either side,
`share_runtime_identity` on the borrower, and the same service name bound to
different catalogs.

The owner's data is protected: borrowed volumes are declared `external` in
the generated Compose, so `reset`, `reset --wipe-data`, `retire`,
`retire --dead` on the borrowing environment never deletes
or claim them. `reset --wipe-data` on the owner still removes them. An
environment without `data_from` keeps its own fresh volumes.

### Optional extra workspace mounts

Use `systems.<name>.workspaces.<workspace>.mounts` for optional sibling or
external workspace paths. The legacy string and structured forms preserve
their source, target, and option meanings:

```toml
[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
working_dir = "/workspace"
mounts = [
  "../shared:/workspace/shared:ro",
  { source = "../tooling", target = "/workspace/tooling", options = ["ro"] },
]
```

Two structured forms declare machine-shared state instead of a sibling path.
Each table sets exactly one of `member`, `source`, `shared_volume` or
`shared_cache`, and the two shared forms also need a `target`:

```toml
[systems.dev.workspaces.app]
container = "web"
mounts = [
  { shared_volume = "effigy-shared-composer-home", target = "/home/dev/.config/composer" },
  { shared_cache = "composer-cache", target = "/home/dev/.cache/composer" },
]
```

`shared_volume` mounts a named volume every checkout on this machine shares.
Compose sees it as external, and ownership never verifies, adopts or removes it
as checkout data. `shared_cache` binds `<effigy_home>/shared/<name>`, which
Effigy creates before Compose runs. The name must be a Docker volume name, or a
single path segment, so it cannot leave its root. Neither form can declare
`catalog = true`. No catalog service adds Composer mounts on its own: a
workspace or bundle that wants a shared Composer home or cache declares them as
above.

`container up` resolves these optional sources after runtime and shared
service preparation, just before it submits the primary Compose up. A source
that is absent then is skipped; a required catalog member still fails if it
is missing. Status and other policy reads do not announce a runtime skip, and
Effigy does not create the host source directory for an optional mount.

After a new create spec is submitted and Compose up succeeds, the diagnostic
reports each included or skipped source/target pair. Detached
`container up --json` adds
`workspace_extra_mounts` with `compose_up_dispatch: "succeeded"` and
`runtime_mount_verification: "not_performed"`. This records the requested
Compose spec, not proof that the runtime created or recreated a container or
applied a mount. Unreadable sources and sources that disappear during
resolution fail before Compose up.

Effigy assembles runtime Compose and assets in memory. `container render <env>`
prints their exact paths under `~/.effigy/state/objects/<digest>`. Prepare
publishes that complete immutable generation; a generated asset is named
relatively inside it, and Compose resolves that against the project directory,
so neither a container environment nor the Compose command line carries an
Effigy interpolation value. A catalog service's Dockerfile is rendered inline
(`dockerfile_inline`) from that content instead of a path, because Compose
reads `build.dockerfile` against the build context. Anything left under the
former mutable `.effigy/runtime/compose` is ignored and never rewritten.

A shared service is rendered outside any checkout's generation, into one
machine-wide content-addressed directory under the Effigy home
(`~/.effigy/shared-services/<project>/<digest>/`) with absolute bind sources. So
every checkout that shares it hands Compose byte-identical input at the same
absolute path, and an unchanged stack is not recreated: a second `container up`
leaves every container, the shared service included, exactly where it is, and
deleting a checkout leaves the shared render's files in place. Only a service
whose rendered configuration really changed is replaced; a changed shared
service is stopped and removed before its replacement is created, so its
published port is never held by both, and its data volume is kept. One machine
gate per shared Compose project serialises checkouts whose `up`s overlap.

Treat the object directory as runtime output, not repo-owned source.

A fresh linked worktree needs no preparatory command before its first container start.

Runtime-scoped checkouts — linked Git worktrees and full clones whose local
Git config sets `effigy.runtimeScope = ephemeral` — get a stable generation
suffix on generated Compose project names (`-wt-` for a worktree, `-ec-` for
a marked clone). Containers, networks and managed volumes therefore use
different identities from the primary checkout, other worktrees and other
clones. Unpinned host ports use Compose or OS assignment. A scoped checkout
replaces fixed `host.ports` pins with OS-assigned ports unless
`stable_ports = true` opts into checkout-path-derived ports; the primary and
unmarked clones keep their declared pins unless that option is set. Repeated
commands in one scoped checkout reach the same stack; deleting and recreating
it at the same path gets a new identity. To intentionally share one Compose
stack, set
`share_runtime_identity = true` under `[containers.<name>]`.

An environment that must own one stack per checkout even on an unmarked primary
checkout declares `checkout_scoped_identity = true` under
`[containers.<name>]`. Its project name then gains a `-co-<digest>` suffix
derived from the canonical checkout path, so two primary checkouts on one host
use separate projects while repeated commands in one checkout reuse it. The
private Linux workspace artifact builder uses this so automatic artifact
builds never share a builder with another checkout's source. A runtime-scoped
checkout keeps its generation token instead, and the flag cannot be combined
with `share_runtime_identity = true`.

Containers that declare `workspace_source = "staged"` bind a staged source
closure under the Colima profile's own writable mount instead of a host path the
VM would silently replace with an empty directory. Inside a shared mount the
checkout's own path stays bound and nothing is staged. Build contexts that name
the checkout also use that staged tree, so the guest can read the Dockerfile;
relative Dockerfile names and unrelated build fields stay unchanged. For local
development installs, Linux guest binaries are built ahead of time by
`effigy install:local` (or `EFFIGY_INSTALL_LINUX_TARGETS=<triple> effigy
install:local:linux`) and co-located beside the host binary at
`<host_binary.parent()>/guest/<triple>/effigy` (or overridden via
`EFFIGY_WORKSPACE_GUEST_BINARY=<path>`), so container boot performs only a
read-only lookup. Runtime
path checks run after Compose staging and judge the effective source and
Compose inputs, rather than rejecting a temporary checkout whose staged paths
are reachable. The profile configuration is only read: no mount, profile
setting or VM is added or changed. Profile reads and managed writes use
`COLIMA_HOME` when set, matching Colima itself; otherwise they use
`HOME/.colima`.

The clone marker is read from that checkout's own `.git/config` only — never
from global or system Git configuration, and `[include]` directives are not
followed. Only the tool that created the clone (Nucleus sets this marker on
every task workspace clone) can scope it. A marked clone owns its `.git`
directory outright, so no linked-worktree shared-Git-directory mount is
added to its container.

Scoped checkouts also get a distinct gateway host map. Declared `app.test`
becomes `app-w<host-key>.test`; helpers such as `mail.app.test` stay under
that apex. Managed listener `domain` values follow the same rule: a listener
declared as `api.acme.test` publishes as `api.acme-w<host-key>.test` in a
linked worktree. The primary checkout and unmarked clones keep the declared
names. `effigy container hosts --json` is the machine-readable map for
public URLs, origins, cookie scope, WebAuthn and test selectors, and
reports scope kind `worktree` or `ephemeral-clone`. Listener-only routes
appear there with their declared and effective names. Effigy does not
rewrite application configuration. `effigy container retire --yes`,
`effigy container retire --worktree --yes --json` and
`effigy container retire --dead --yes` remove
that stack's containers (running, stopped, or Created), networks, mutable
volumes, compact caches, eligible anonymous container volumes, isolated
routes and ports, by the backend's own
`com.docker.compose.project` plus `com.effigy.checkout` and
`com.effigy.scope` labels. Shared services, host-shared volumes, external
volumes, borrowed volumes, shared-identity routes and every volume
retained by `--keep-data` stay.
Nothing is recorded beside those labels: there is no
`.effigy/state/runtime-scopes/` journal, no checkout generation and no custody
fence, so deleting a checkout deletes nothing else and a re-cloned checkout at
the same path needs no reconciliation. Each container is stopped before it is
removed, so a `restart: unless-stopped` service does not come back while it is
being retired. A backend that cannot list resources, or that returns malformed
inspect output, fails instead of reporting an empty stack; a stopped Colima
profile is a warning, because nothing on it is running and it cannot be read
without starting its VM. TLS certificates for isolated routes are a cache keyed
by domain:
`down` and retirement keep them, and the gateway daemon removes a certificate
no route names once it is seven days old.

Tools removing a worktree (such as Nucleus) should run
`effigy container retire --worktree --yes --json`. It acts only in a linked
worktree or marked ephemeral clone that has an Effigy manifest and does not set
`share_runtime_identity = true`, deleting that worktree's databases along with
any older-token leftovers at the same path while leaving the primary checkout's
database untouched. A volume with only a Compose project label must name a
project ending in `-wt-<prefix>` or `-ec-<prefix>`, with the first 12
characters of a runtime scope token on a resource labelled for this path.
In any primary checkout, unmarked clone, shared-identity
worktree, or directory without an Effigy manifest it returns `not_applicable`
and exits 0 without contacting any runtime; a scoped worktree with no scope
token yet returns `nothing_to_retire` and exits 0 without contacting any
runtime. Unreadable scope metadata or incomplete removal returns `incomplete`
and exits non-zero.

Archive callers that need the identity before the checkout disappears should
run `effigy container scope --json`. It reports the absolute checkout path,
scope kind and full generation token without loading a container policy or
contacting a backend or writing state. A scoped checkout with no prepared
runtime returns its scope kind and a null token; Prepare establishes the token
in its private Git directory. A primary checkout or unmarked clone returns kind
`none` and a null token. Persist the token before archive and use
`effigy container retire --scope <token> --yes` while its checkout exists.
After deletion, use `container retire --dead` from any directory.

Paseo worktree archive should call retire from `paseo.json`
`worktree.teardown` before the checkout disappears. After the directory is
gone, run `effigy container retire --dead --yes` from any directory (or name a
checkout with `--repo`). Bootstrap has no teardown of its own: environments own reset and retirement, so worker
scopes are retired exactly as above. A failed retire must stay non-zero so the
leftovers stay visible and archive does not swallow residue.

Worktrees removed without running their teardown (for example Queue task
checkouts) leave their stacks behind. `effigy container retire --dead` groups
the backend's Effigy ownership labels by checkout path and retires the groups
whose path is missing on an available mount. It removes labelled compact caches
and keeps unlabelled ones with a reason. It keeps and reports named volumes
that lack a token of their own unless they carry `com.effigy.persist=false` or
their Compose project has the scoped suffix described above for a token in
the group. It also keeps and reports anonymous volumes of unscoped containers.
`--keep-data` keeps named and anonymous volumes for all forms of retirement.

`--dead` treats paths under unmounted
conventional drive roots (`/Volumes`, `/mnt`, `/media`, `/run/media`) as
`unknown` rather than dead, re-checks each path before deletion and again
before releasing gateway routes, and keeps volumes whose scope token is still
live under another existing path (a moved worktree). A relative or unreadable
path label is reported under `unknown` and never guessed about; a live path's
stack is left alone. Without a
terminal or `--yes` it refuses and prints the stacks it would retire. Each stack
is retired independently: one that cannot be fully retired is named with the
runtime's error and makes the command exit non-zero. `--json` reports every
stack in one `effigy.container.retire-dead.v1` document. To prune on a host schedule, run
it periodically from any directory, for example from cron:

```text
0 4 * * * /usr/local/bin/effigy container retire --dead --yes
```

Older stacks lacking verifiable generation and custody labels remain unknown.
Inspect them with the runtime’s own tooling; absence of a local record never
grants automatic deletion authority.

Generated compose binds every published port to loopback by default —
the port policy rewrites fragment entries like `"3000:3000"` into
`"127.0.0.1:<allocated-host-port>:3000"`, so dev services (dbgate,
postgres, silo, mailpit, ...) are reachable from the local machine and
the gateway's TCP aliases but not from the LAN. Opt back into public
binding per container environment:

```toml
[containers.web.host]
publish_address = "0.0.0.0"
```

### Migrating a Repo-Owned `compose_file`

`compose_file` is retired. Ordinary commands refuse it with the command that
migrates it; v0.15 was the last release that read it automatically. Write the
fragments out once:

```sh
effigy container migrate linux-release
```

`migrate` writes `infra/dev/catalog/<container>-<service>/` (`service.toml`
and `compose.fragment.yml`), replaces `compose_file` with
`[containers.<name>.services.<service>] catalog = "<fragment>"` in the manifest
file that declared it, and checks that the render did not change. Comments and
other keys stay. Delete the old Compose file afterwards; it is no longer read.
Rerunning after an interruption completes the migration.

The migrated environment is a normal catalog environment:

- every service carries Effigy's checkout and scope labels, so the first `up`
  after upgrade recreates it once
- named volumes become `<project>-<volume>`; the old `<project>_<volume>`
  volumes are left alone and never adopted
- published ports follow catalog port policy: Prepare assigns the host port
  (assigned by Compose or the OS) on the publish address (`127.0.0.1` by
  default) unless `[host].ports` fixes it
- `data`, `cache` and `reset` commands apply

A direct upgrade from v0.14.1 goes through `effigy container migrate`; there is
no automatic translation left. Compose features a fragment cannot express
(custom networks, volume options, `extends`, `$` interpolation and similar)
refuse with the key to move. `eject` is retired: generated Compose stays
internal.

## Core Rules

Current v1 rules:

- repo-bound operations follow the manifest driver unless a stronger
  session-scoped override is active
- Docker/Desktop is a supported backend for bootstrap and runtime use, not just
  an ambient CLI fallback
- `primary_service` is required
- a `compose_file` awaiting migration must stay repo-relative
- repo-relative `host.mounts` may not escape the repo root unless they use the
  structured `external = true` form
- every volume and data action runs on the environment's exact backend and
  touches only volumes whose Effigy labels name this project; a same-named
  lookalike is reported and left alone

## Host File Events

A dev server inside a VM often misses saves made on the host. Effigy relays
them for the containers that need it:

```toml
[containers.web.host]
fs_events = "auto" # or "on", "off"

# or, with settings
[containers.web.host.fs_events]
mode = "on"
paths = ["src"]       # default: every writable bind mount
ignore = ["dist"]     # added to .git, node_modules, vendor, target, .effigy/runtime
debounce_ms = 100
services = ["app"]    # default: every service
```

`paths` are subpaths of writable bind mounts, relative to the checkout unless
absolute; each must resolve inside a running writable mount. `services` filters
the receiving services. `ignore` adds glob patterns to the built-in ignores
`.git`, `node_modules`, `vendor`, `target`, and `.effigy/runtime`; it does not
replace them. `debounce_ms` coalesces repeated events for the same path,
defaults to 100 ms, and must be greater than zero.

| Command | `auto` | `on` |
| --- | --- | --- |
| `effigy dev` with a client attached | relay for the session, on a terminal | relay for the session |
| foreground `container up`, interactive `container shell`, `workspace` | relay for the session, on a terminal | relay for the session |
| `container up --detach` | nothing starts | relay stays with the stack |
| CI, no terminal, ephemeral clone | nothing starts | relay |

`auto` enables a session relay for interactive `dev`, foreground `container up`
and `shell` when a terminal is attached. It stays off for detached `up`, CI,
headless commands, and ephemeral clones. Explicit `on` requests relay for those
cases too, if a writable target exists, except inside a guest or when the
backend already provides native inotify. `off` never relays. Linux Docker and OrbStack already deliver host
events, so Effigy reports a no-op there, including when explicitly set to `on`.

The guest signal preserves the file's current permission mode by applying that
same mode after a host change. This produces an `IN_ATTRIB` event in the guest;
watchers that ignore `IN_ATTRIB` may not react. The relay avoids feedback in two
places: the host watcher forwards create, data, rename, and remove events, not
metadata-only events such as the chmod signal; and it ignores Effigy's own
`.effigy/runtime` relay records and stream state.

One environment has one relay at a time, and a running stack relay is reused.
The stack relay is a supervised host process: `container down`, `reset`,
`retire`, an idle stop and a failed `up` stop it. `effigy container status` (JSON field
`fs_events`) and `effigy doctor` show its state, reason and targets.

Effigy's managed Colima profiles (`effigy`, `effigy-release`) default to
`mountInotify: false` on create, recreate, or next start. On interactive hosts,
when an already-running managed profile still has `mountInotify: true` and zero
running containers, Effigy migrates it automatically with a clean restart before
bring-up; it never interrupts running containers and never restarts a running
profile from non-interactive or CI callers. Serialization via a per-profile
`flock` coordinates cooperating Effigy callers across admission and bring-up
(Colima has no atomic stop-if-idle flag, so non-cooperating direct
`colima nerdctl` or pre-upgrade Effigy invocations during that brief stop window
are an accepted limitation). If a running profile still has `mountInotify: true`
(for example while containers are active or on a non-interactive host), both
relays run and `doctor` warns until it switches to `mountInotify: false` on the
next idle start or planned restart.
For the machine-readable status shape, see [JSON payload examples](026-json-payload-examples.md#container-status-effigycontainerstatusv1).

## External Host Mounts

`[containers.<name>.host].mounts` accepts:

- legacy `"source:target[:options]"` strings for repo-relative sources
- structured tables for out-of-repo mounts

```toml
[containers.web.host]
mounts = [
  ".:/workspace",
  { host = "${PERSONAL_SSH_CONFIG}",
    container = "/home/dev/.ssh/config",
    external = true,
    options = ["ro"] },
]
```

Rules:

- `host` supports `${VAR}` and `~`
- without `external = true`, absolute resolved paths are rejected
- with `external = true`, the path may be absolute or repo-relative
- the source must exist when policy loads
- `options` is passed through to the compose layer unchanged

Use this with `effigy.local.toml` for per-machine mounts.

## Runtime Behavior

`effigy container up` means:

1. ensure the selected runtime is usable; for Colima containerd, Effigy waits
   for profile-scoped `nerdctl info` and BuildKit workers. If a running
   profile's runtime stays unavailable (for example after the VM restarted
   outside Colima's boot provisioning and came back with containerd and
   BuildKit stopped), Effigy first starts those units inside the VM and
   reports it; if that fails it refuses and names the explicit profile repair
   and reset commands
2. bring the compose environment up
3. prove the owned binding of the primary service; readiness is every
   service Running with its own health check healthy, and the runtime restarts
   a stopped service because `up` asked it for `restart: unless-stopped` once
   the stack was started
4. wait for declared environment readiness when present
5. wait for each declared gateway service port to appear on the matching
   Compose project before registering its route
6. either return immediately or attach, based on startup mode

For an explicit `effigy container profile repair` or `reset-runtime`, Effigy
tries a graceful stop and then checks the selected profile's Lima pidfiles. It
signals only an agent whose profile arguments and start identity are proven.
If evidence is missing or changed, it refuses and reports the PID and reason.
When a residual host agent requires escalation, Effigy checks `ha.pid` and
`vz.pid`. For a QEMU profile with `qemu.pid` instead, it reports the missing
`vz.pid` without signalling the QEMU driver.
Before manually using `colima stop -p <profile> --force`, verify the pidfiles
belong to that profile: Colima's force stop can signal reused PIDs. Shell and
SSH clients are never directly signalled by Effigy.

These waits are bounded. A readiness wait polls every service's own health
check and names it while it waits:
`waiting for web to report healthy (attempt 4, last: GET / 404)`. The
preparation before Compose names the stage it is in — recording the checkout
identity, resolving the declaration with its ports and loopback, preparing
render inputs, rendering the stack, preparing mount sources — and Compose's own
step moves to the `restart: unless-stopped` read as soon as Compose returns, so
a stalled read never shows a finished call. A timeout
lists each service that is not ready with its health status, failing streak and
bounded last check output, plus each exited service's exit code and last log
line, and then the next commands (`effigy container logs --service <service>`,
`effigy container status`). A stack whose unready services all fail the same
way — every check reporting `command not found`, for example — is diagnosed
after a few observations rather than waited out. `container status` shows an
unhealthy service's last check output next to its status, and a readiness frame
names which of the probe's two runtime reads is running — the project's
container list, or the inspect of the names that list returned. A read that
fails keeps that identity in the retry frame, the timeout diagnostic and the
`--json` `waiting_on` probe entry, which also names the containers it covered.
The timeout diagnostic's per-service log reads name the runtime container each
one is reading (which can differ from the service name when Compose declares
`container_name`), and report a read the runtime does not answer.
An environment that
declares `[containers.<name>.health]` keeps that check as its final gate: the
wait names that probe and its attempt, and a check that answers a complete
definite status outside `2xx`/`3xx` is refused at once with the status it
observed and
the primary container's last output, because waiting cannot change an answer
the service already gave; a check that closes after a partial status line keeps
waiting, because it has not answered. The container is the one the runtime's own row names
for that service, so a declared Compose `container_name` is never guessed from
the project and service names; that identity comes from the readiness probe's
own observation, and only a wait that observed no services reads it again,
under its own named step. The failed container's log tail is read under a step
that names that container, and a log read the runtime does not answer is
reported as unavailable. When no container can be read, the message names the
environment and its primary service instead. The restart policy that
follows Compose reports its own stages — the Compose declaration read, the
runtime inventory read, then the update.
A stopped Compose service is reported with its exit status.
`container status` lists stopped owned services instead of omitting them.
Effigy never hand-starts a stopped service and never stops or mutates
nerdctl's health-check units: the `restart: unless-stopped` policy `up` applies
through the runtime is the
restart path, and `effigy container retire --yes` / `effigy container retire
--dead --yes` removes owned mutable volumes only when asked; it is not restart
recovery. Gateway registration keeps the project, service, published-port and host-listener
ownership checks, and does not claim a route while its declared runtime
binding is missing.

Interrupted detached bring-up: a completed backend launch followed by failed
inventory, exec readiness or exposure verification leaves the scope in place.
`effigy container up --detach` exits non-zero and reports the activation as
unavailable. It never treats an unavailable probe as an empty or ready stack,
and there is nothing to clean up: the next `up` reconciles from what is running.
A host listener that fails its own readiness is the one exception that is not
unavailable: the activation settles, the container's verified routes stay
published, and the command reports partial exposure naming the withheld route
and the published ones.

The supported reconciliation command is `effigy container up --detach`.
Each environment has one record (contract 053): the backend it runs on and why,
whether an explicit `up` owns it, and the runs holding it. Every `up` runs the
same one apply, and Compose recreates only the services whose rendered
configuration changed; an edit to an image, environment or mount is applied by
the next `up`, with no `down` first. A failed or interrupted `up` needs no
cleanup. Success makes the explicit `up` the persistent owner. `effigy
container down` is the explicit stop: it ends that ownership and keeps volumes,
and it refuses while a run (for example `dev`) still holds the environment.
Retirement removes owned mutable data and is not restart recovery.

JSON failure details expose `state` (`unavailable`),
`phase = "detached_activation"`, unverified readiness/exposure and supported
recovery/stop commands. `activation_stage` uses the closed vocabulary
`preparation`, `environment_handover`, `compose_activation`,
`readiness`, `runtime_integrations`, or
`persistent_owner`, `identity` names the environment and checkout, and `cause`
carries the sanitized underlying refusal (secret-shaped values redacted,
bounded). Manifest-declared detached mode
also reports preparation failures as unavailable with no recovery authority.
These stages and codes identify caller boundaries, not readiness proof; the
cause is what refused. Details contain no raw backend output, argv or
environment.

Partial exposure is reported separately, because the activation settled. When
the container's routes are published and a managed host listener kept only its
own route withheld, the JSON `state` is `partial`, `phase` is
`listener_exposure`, `readiness` is `verified`, `exposure` is `partial` and
`failure_kind` is `managed_listener_exposure`. `exposed_routes` lists every
route the activation published as `domain -> target`, and `withheld_routes`
names each failed listener with its `route_domain`, `status`,
`observed_status`, bounded `detail`, bounded `output_tail` and its own
`restart` recovery. The text form names the same published and withheld routes.
A listener that answers the wrong status is refused as soon as that answer is
seen, and a still-closed port's progress line carries the child's own bounded,
redacted output tail. Host builds and listener readiness are separate from the
container observation budget: `up --detach` keeps waiting while a child builds,
then uses its declared readiness timeout once the port accepts a connection.
Only verified listeners publish routes and start dependents. A child that exits
or fails readiness is settled before the command reports its route withheld.
Use `effigy container <NAME> down` to stop a build that is still running.
A dependent of a withheld listener withholds its own route too, through a whole `depends_on`
chain, instead of waiting for a record that process never wrote.
Fresh full-ID inspect must match project, service, non-oneoff running state and
checkout ownership; bindings come from current inspect published ports. An
owned replacement updates its TCP target in the same locked route transaction,
without changing foreign or shared routes. Command exit zero is not binding or
readiness proof.

Detached Compose launch sends stdout/stderr to null sinks so service writers
cannot inherit Effigy capture pipes. Failure reports command/phase and status;
use `effigy container logs` for service output. Finite inventory capture drains
both nonblocking pipes without reader threads, retains at most 1 MiB per stream,
and refuses overflow or incomplete EOF. Cancellation signals only its created
client process group and positively reaps the direct client. This does not prove
remote engine cancellation. The private-process/transport proofs do not
reconstruct historical SIGPIPE provenance or qualify real Linux/containerd
behavior; non-Unix bounded capture lacks a nonblocking adapter and refuses.

Attached mode behavior:

- attached mode is the default when `startup = "attached"`
- Effigy owns that session lifecycle
- Ctrl+C follows the normal shutdown path
- `on_task_exit = "stop"` is the default shutdown posture
- interactive runs use Effigy's tabbed session runtime
- non-interactive runs fall back to stream-mode output

Use `effigy --verbose container up` or `effigy --verbose container down`
to measure lifecycle phases. Stderr carries one JSON object per timing event
with `kind: "container_phase"`, the process ID, Compose project and phase,
the Unix timestamp in milliseconds, and elapsed milliseconds since the phase
started. A Compose teardown can also emit progress events when the backend
reports which service it is stopping or removing. With `--verbose --json`,
stdout still carries the command result envelope.

For managed tasks, put `--verbose` before the selector, as in
`effigy --verbose dev:container --detach`. A detached launch relays startup
diagnostics to stderr. The run keeps supervisor diagnostics, including
teardown, in `effigy dev:container logs lifecycle`. With `--headless`, the
client follows diagnostics until the run settles.

`effigy container down` is intentionally narrow:

- it tears down the compose environment
- it does not stop the Colima profile itself
- on an environment this checkout never prepared whose Compose project owns no
  container, network or volume, it is a one-line no-op: `nothing to stop for
  <name>`, with `ok: true` and a `noop` reason in JSON. It renders nothing and
  calls no Compose, so the unassigned ports of a render that was never
  prepared never reach interpolation
- a stop never assigns, reserves or reclaims a port. A generation whose ports
  were never assigned (a first start that failed) is torn down with a
  teardown-only interpolation value, so its cleanup succeeds; `up` and
  `prepare` still fail closed on that render
- pass `--no-vm-cache-drop` to `effigy container down` (including `<NAME> down`
  and `down --global`) or `effigy container reset` to skip the post-teardown
  Colima guest `drop_caches` call while leaving container stop, gateway route
  removal, lease release, and volume handling unchanged. Use this on a shared
  Colima VM when another workload or benchmark depends on a warm guest page
  cache. `down --project --profile` never runs the guest cache drop; omitting
  the flag preserves the default cache drop

Use `effigy container <NAME> up --attach --no-vm-cache-drop` when the same
invocation should own the stack through an attached session. The flag applies
when its exit policy stops the environment and when an interrupted or failed
bring-up performs teardown.

For automation, `up --detach --json` includes the selected backend,
environment record, persistent named volume dispositions and Barge lease
evidence. The retired container creation fields were
`environment.creation_unproven`, `environment.created_container_ids` and
`environment.creation_image_identities`. Check `barge_lease.status` and, for a lease, its `lease_id`,
`revision`, `owner`, `fresh`, `borrowed` and `held` fields alongside
`environment.record.retention` and `environment.record.holders`. Check
`volumes` for each declared persistent named volume (`name`, `service`,
`ownership`: `checkout`, `borrowed`, `external` or `host_shared`, and
`disposition`: `created`, `reused` or `unknown`). Only a volume found absent under the volume gate whose Effigy-labelled create
is confirmed by re-inspecting its per-invocation `com.effigy.create-nonce`
label is `created` (including borrowed volumes created by handover's gated
ensure); host-shared volumes and any volume whose exclusive creation cannot be
established report `unknown`, never `created`, and when `up` keeps a running
stack held by other runs it reports `reused`. `created`
describes the volume itself, not what the service later writes into it.
Non-persistent cache volumes are omitted. Pass `--require-fresh-volumes` to
`container up` or `container <NAME> up` to refuse before running Compose if
the environment is already running, declares a `borrowed`, `external` or
`host_shared` persistent volume, declares a persistent volume with a
non-ordinary Compose definition whose exclusive creation cannot be proved, or
has any persistent volume that already exists, cannot be read, or races with
another client between listing and `volume create`. It never deletes volumes. If a later persistent volume races or fails
verification in a multi-volume fresh start, the refusal names both the
offending volume and any volumes already created and kept. Freshness checks
ignore non-persistent cache volumes (even if already listed with a failing
inspection), and any reservation this command took is returned. Note
that default `effigy container down` preserves persistent named volumes
(`volume_disposition: "preserved"`), and `barge_lease.fresh` reflects lease
state (a newly acquired Barge reservation), not empty database or persistent
volume storage; use `effigy container reset` or `effigy container retire` when
you need disposable storage wiped. A later `status --json` reports the lease
it can currently read from Barge, including its `revision` and `owner`.
`down --json` accepts `--expect-lease-id <ID>` and optional
`--expect-lease-revision <N>` to fence teardown against a lease replacement
between `up` and `down`, refusing before stopping containers if the observed
lease ID, revision, or checkout owner does not match. It reports the verified
post-teardown container inventory (`backend_stop`: `completed`, `incomplete`
with `surviving_containers`, or `inventory_unverified` with `inventory_error`),
volume preservation, desired and live gateway withdrawal
(`gateway_live_withdrawal.status`), and the reservation return. If post-teardown
inventory, live gateway withdrawal, lease fencing, or reservation return fails,
the command exits nonzero and the full teardown report is in `error.details`.
See the [container runtime contract](../knowledge/contracts/005-container-runtime-contract.md).

Cross-project views:

- `effigy container status --global`
- `effigy container stats --global`
- `effigy container cache list --global`
- `effigy container volume list --global`

Repo-local cleanup views:

- `effigy container cache list`
- `effigy container volume list`
- `effigy container volume list --dormant`

Use `cache` for disposable build/install artifacts. Use `volume` for named
volume ownership, dormant repo leftovers, and global orphan discovery.

Before `up` mounts a named volume or `reset` dismantles the project, Effigy
checks the selected runtime's ownership labels. A volume owned by another checkout
blocks the operation even if that checkout's directory is gone. The error
names the volume and both checkouts. To bring up a separate stack, choose a
distinct `project_name` or set `checkout_scoped_identity = true`. To work with
the existing data, use the owning checkout if it is available. An inspection
failure or a volume without usable ownership labels also blocks the operation.

Older Compose volumes can still be used when their project label matches the
declared project. `data_from` can use the owner's volumes in the same checkout
and creates them if they are absent. A declared `share_runtime_identity = true`
allows the shared project's volumes to be mounted across checkouts. Reset
protects volumes labelled with a different checkout.

Workspace data volumes that `data_from` and workspace-bound environments mount
are stricter: the volume must resolve a checkout label, because an owned
data volume is shared across a checkout's worktrees and a borrower mounts it
from the owner's scope. A volume carrying only Compose labels is refused even
when its project label matches. See
[Upgrading volumes created before checkout labels](#upgrading-volumes-created-before-checkout-labels).

### Upgrading volumes created before checkout labels

Effigy labels the volumes it creates with `com.effigy.managed`,
`com.effigy.project`, `com.effigy.volume-name` and `com.effigy.repo-root`
(plus `com.effigy.scope` when the checkout has a scope token), and creates a
workspace data volume itself before Compose mounts it. On a runtime where
Compose creates the volume instead, such as a Colima containerd profile that
applies only its own project and volume labels, an older Effigy release let
Compose create those workspace data volumes. Those volumes carry no Effigy
checkout label, so the first `up`, `reset` or other volume action after the
upgrade refuses them:

```text
verify checkout volume ownership failed: cannot verify ownership of volume
`<project>-<service>-data` for checkout `<path>`. It carries no Effigy checkout
labels; its `com.docker.compose.project` label matches `<project>`, so this is
an older Effigy release's own volume from before checkout labels ...
```

Effigy never adopts, relabels or deletes a volume whose checkout ownership it
cannot prove, so each affected volume is an explicit one-time migration:

1. `effigy container <NAME> down` stops the stack and keeps the volumes.
2. Copy the data out with the runtime's own tooling, using the same archive
   shape `data import` expects:

   ```sh
   docker run --rm -v <VOLUME>:/source:ro -v "$PWD":/output alpine:latest \
     tar czf /output/<VOLUME>.tar.gz -C /source .
   ```

   On a Colima profile, run the same recipe as
   `nerdctl --profile <PROFILE> run --rm ...`.
3. Remove the volume on the same runtime with `docker volume rm <VOLUME>`
   (`nerdctl --profile <PROFILE> volume rm <VOLUME>` for Colima). Effigy has
   no command for this step by design: it only deletes volumes its labels
   prove it owns.
4. `effigy container <NAME> up` recreates the volume with checkout labels, and
   `effigy container <NAME> data import <VOLUME> <archive>` restores the copy.

To discard the data instead, stop the stack, remove the volume as in step 3
and run `effigy container <NAME> up`; the next `up` starts from an empty,
correctly labelled volume. A borrowed volume belongs to the environment named
by `data_from`, so run the steps on that owner environment.

Nothing is cleared automatically. `reset --wipe-data` does not clear such a
volume either, because reset refuses every volume it cannot prove it owns. The
volume stays on the runtime until an operator removes it.

### Runtime inventory participation

Loopback stale reclamation and the cross-project `--global` views read the
running Compose inventory. Before any `ps`, Effigy decides whether each
runtime is participating, without launching Docker, Colima, or a container:

- Docker participates when any endpoint it could be using — `DOCKER_CONTEXT`,
  `DOCKER_HOST`, the stored current context, or the platform default socket —
  is remote or reachable. Docker is inactive only when every candidate is an
  absent local Unix socket, so Docker Desktop not running means Docker is
  skipped rather than reported as a failed inventory. A stale, unreadable,
  schema-invalid, or unresolvable endpoint stays fail-closed, and a remote
  context selected by `DOCKER_CONTEXT` is never omitted by an absent local
  `DOCKER_HOST`. The `DOCKER_CONFIG` path and context names are read exactly
  as given.
- Colima participates when its CLI is installed, and also when its CLI is
  missing but Colima or Lima instance state remains, because a running Colima
  VM can outlive its client CLI. Only a host with neither is Colima-inactive.

A proven-inactive runtime cannot poison an otherwise complete inventory, so a
Colima-only host lists its running environments without starting Docker
Desktop. Genuine failures still make the inventory incomplete and report the
backend, profile, and error once per launch.

### Container leases (Barge)

Barge can cap how many stacks run on a Colima profile. It applies only when the
account's `container-profiles.json` declares the profile, for example:

```json
{"profiles": [{"name": "effigy", "max": 4}, {"name": "effigy-release", "max": 1}]}
```

Without Barge, or on an undeclared profile, nothing changes.

On a declared profile, `container up`, task-started stacks and the
`effigy-release` builder reserve a lease before Compose runs, and every
generated service carries `barge.lease=<id>`.

| Stack | Lease lasts |
| --- | --- |
| `up --detach` | until teardown, or its checkout or worktree ends |
| Attached `up`, task stacks, `effigy dev` | held while in use and through the idle linger |
| Release builder | held for each build, then reclaimable |

A **worker** lease uses one of the profile's `max` slots: linked worktrees,
ephemeral clones, CI, a detached `up` with no terminal, and the release builder.
Everything else in a primary checkout is **interactive**, uses no slot, and
lasts until teardown or until the checkout is gone.

When the profile is full, a worker waits up to 300 seconds
(`EFFIGY_CONTAINER_LEASE_WAIT_SECS`), sweeping between tries, then refuses
before starting anything; both the wait notice and the refusal name the worker
leases occupying slots (project, worktree or checkout path, and ended reason if
retained).

- **Immediate return.** `down` (all forms), `reset`, `retire`, the idle stop, a
  task's own stop and a failed bring-up that leaves nothing running return the
  lease in the same step. `profile purge`, `profile recreate` and `uninstall`
  return every lease of the profile they delete.
- **Sweep.** A worker whose holder crashed, or any lease whose owner is gone, is
  reclaimed by the next `up` on that profile or by
  `effigy container prune [--profile <PROFILE>]`. Acquisition checks ended leases
  in Barge first (avoiding Colima calls when none have ended), runs at most one
  orphan container scan on the first full-pool wait slice, and serializes
  per-profile sweeps across processes without blocking concurrent waiters;
  `effigy container prune` waits for any active sweep on the profile before
  running its full pass. A crashed holder keeps its volumes; a gone owner's
  volumes are removed.
- **Coming back.** If the same checkout returns before a sweep, it gets a new
  lease ID without a teardown. The next `up` or task apply then recreates its
  containers (the label changed) and keeps the volumes. Inline workspace
  containers are never leased.
- **Release builder.** The builder stays between builds with its hold released,
  so another checkout's build can reclaim the slot. The next build then
  recreates the builder.

## Task Activation

Container-backed tasks now use two distinct lifecycle models.

### Commands inside the workspace container

An Effigy invocation that already runs inside its own workspace container
(`EFFIGY_INTERNAL_CONTAINER_HANDOFF=1`, set by every compose exec into the
target service) never probes a host runtime. `container shell --command`,
`container exec`, and `exec` execute the requested command directly where
the caller already is — same working directory, inherited handoff
environment — instead of spawning `colima`, `nerdctl`, `docker`, or
`compose`, which are unreachable from inside. A bare interactive
`container shell` opens the login shell locally for the same reason. Task
routing already stays local under handoff; this closes the remaining
exec surfaces so a task invoked inside its own container runs as the
in-container execution instead of failing on host-only runtime probes.
The opt-in bounded shell (`--bounded`) takes the same local path: the
absolute deadline and stdout/stderr caps still apply to the local
execution and the same bounded-exec schema renders, with no discovery,
hold, or workspace-user fallback phases.

### Public Shell Sessions

Interactive public shell/session surfaces include:

- `effigy dev`
- `effigy workspace`
- tasks that end in `stay_in_shell = true`

These are session-owned lifecycles:

- Effigy prepares the runtime for an interactive shell or handoff
- public gateway routes are reconciled before the shell opens
- the session asks whether to bring the container down on exit and defaults to
  yes
- `on_task_exit` still governs attached container-session shutdown, but public
  shell exits now use the explicit exit prompt instead of ownership heuristics

This is the right model when the user is being dropped into a live workspace.

### Non-Shell Container Tasks

Non-interactive container-backed tasks include:

- explicit tasks with `run_in = "container"`
- deferred requests with `[defer].run_in = "container"`
- bootstrap `run` steps that route into a container but do not open a shell
- builtin `effigy test` suites of a catalog whose declared runtime target
  resolves a named container (each target resolves with the same binding
  grammar tasks use; host-scoped catalogs keep suites on the host)

These use shared task activation instead of session ownership:

- Effigy auto-starts the runtime when needed
- sibling-service bring-up and exec-readiness recovery run before dispatch
- a runtime-scoped checkout (linked worktree or marked ephemeral clone)
  proves its selected checkout is readable and writable in the primary
  service before dispatch; a mismatched mount stops the task before it runs.
  Changed Cargo inputs are touched inside the container so host edits
  invalidate stale build artifacts.
- public gateway/runtime route registration is reconciled when the container
  declares a gateway surface
- the task holds its environment while it runs: `container down`, a handover,
  a reset or an idle stop refuses until the task ends

#### Idle stop

- A stack a task starts stays warm for five minutes after the last run using
  it ends. If another task reuses it, the countdown starts again after that
  task finishes.
- Set `EFFIGY_CONTAINER_IDLE_TIMEOUT_SECS` to change the wait, or use `0` to
  stop as soon as the last run ends. Effigy reads the legacy
  `EFFIGY_HOST_CONTAINER_LEASE_TIMEOUT_SECS` only when the new variable is
  unset. `EFFIGY_DISABLE_HOST_CONTAINER_LEASE_REAPER=1` skips launching the
  detached reaper for a positive timeout.
- An explicit `effigy container up` outside a managed run that leaves the
  stack running makes it persistent. Tasks borrow it and every form of
  `effigy container down` ends that ownership, including `--global` and the
  cwd-scoped form. An `effigy container up` run inside a managed run follows
  that run's retention: a stack it starts is held unless
  `EFFIGY_DISABLE_HOST_CONTAINER_LEASE=1` is set, and a stack that is already
  persistent stays so (`run_container` in
  `src/runner/container_command/mod.rs`). Check
  `environment.record.retention` when it matters.
- Run `effigy container up --detach` to keep the stack running indefinitely
  or `effigy container down` to stop it now. Set
  `EFFIGY_DISABLE_HOST_CONTAINER_LEASE=1` to make task-started stacks persistent.
- `effigy container status` and `effigy doctor` show each environment's
  backend, why that backend was chosen, and its record.

The goal is one warm-runtime contract for non-shell tasks instead of separate
behavior for deferred versus explicit container routing.

For a fresh Bun worktree, prepare dependencies with the repo's own dependency
task before QA (normally the committed lock with `bun install
--frozen-lockfile`). Built-in tests report this gap when a selected Bun suite
has no installed dependencies, before reporting source test failures.

### Workspace Exec Identity

Host-routed tasks and `effigy exec` use the container's declared
`workspace_user` and `workspace_home` when they target the primary service.
Explicit execs against another service keep that service's configured user.
Interactive terminals retain a TTY; pipes, agents, and other non-console
callers run without one.

Plain primary-service `effigy exec` requires the primary service to already
be running. If it is down, Effigy gives the explicit `effigy container up
<NAME>` command and returns without starting the VM, service, or gateway.
`effigy dev` is also a project start path. Routed tasks keep their existing
activation lifecycle.

Headless workspace, primary-service exec, and routed tasks prepare declared
disposable Rust build/cache paths for that resolved numeric user before
children launch. Named cargo/target volumes exclusive to the primary
service are repaired and then verified with an actual read/write/create-lock
probe. Named volumes written by another compose or managed service are not
mutated: rust caches are probed only, and other shared named volumes are
refused. Sharing follows the writer set, not every reference: a service that
mounts the volume read-only is a consumer, so a primary-owned Composer
`vendor` or JS `node_modules` volume with one writable service (the app) and
read-only Nginx-style consumers stays repairable, while a volume written by
two or more services still is not. Bind-mounted rust paths are probed only;
Effigy never recursively chowns host source, siblings, or shared caches.
Isolate `target` with catalog `isolated_dirs` when the host bind is unwritable
inside the container. A matching owner at the mount root is not enough:
nested `target/debug/.cargo-build-lock` and Cargo `registry/src` /
`git/checkouts` must be usable by the resolved user, and owned dependency
volumes get the same root-and-contents repair with mount modes preserved (no
group/world write is added for read-only consumers). Anonymous colon-less
compose mounts such as `/workspace-root/api/target` stay classified as
named-volume owned-disposable rust targets.

Recursive repair also prunes every declared child mount from its parent scan,
including nested binds and volumes on the same filesystem device. A nested
host bind under an image-owned cache is checked for read/write access as the
numeric workspace user. Effigy does not compare its root-observed owner to the
workspace uid or write a probe file in the bind; a root-owned cache passes when
the numeric user's access works. An unwritable bind fails with its mount
source and guidance to grant that uid access, while its root and contents stay
untouched. Same-parent dependency trees (`vendor` beside `node_modules` as
separate volumes) are distinct mount scopes and each gets its own recursive
repair. The host-mount ruling is recorded in
[`005-container-runtime-contract.md`](../knowledge/contracts/005-container-runtime-contract.md).

Exec preparation batches metadata and numeric-user access probes for the
whole ownership plan, and scans owned paths together before repairing only
dirty volumes. Clean paths launch no repair. Each invocation still checks
current ownership and access because nested paths can change externally and
there is no exact invalidation proof for a cached result.

`container up` runs the same workspace permission preparation as an
integration stage once the owned binding is verified, before secrets,
gateway exposure, and readiness reporting. `up` is the one stage every
first creation, reuse, and handover passes through, while managed children
and `container shell` enter through exec without their own preparation —
so owned-disposable cache volumes (Cargo registry/git, target dirs) are
writable by the workspace user however the stack was created. A
detached named-volume mount is the exception: `up` recreates the primary
service once without deleting volumes when no task holds the environment, then
checks the mount again. An active holder prevents recreation; the refusal names
the run and asks you to retry after it releases. If it is still detached, `up`
refuses without scanning or repairing the isolated host mountpoint underneath.
Normal checkout-journal access and configured media-source validation continue
before the mount check.
Other preparation failures refuse closed: detached `up` leaves the started
scope in place for the next activation to reconcile, and attached `up` cleans
up.

For a running workspace, `effigy doctor` remains read-only and reports
`container.workspace-ownership` when declared cargo/target mounts, their
nested rust lock/cache paths, managed disposable volumes, Composer `vendor`
or JS `node_modules` volumes that are nonrepairable (shared between writers,
external, or mounted read-only in the primary), or
`$BUN_INSTALL/install` are unusable by the resolved workspace uid/gid.
Dependency volumes are never silently omitted: an unwritable forbidden or
shared dependency volume is a finding before any repair, and the same
fixture reads clean after the numeric user's access actually passes. The
check batches metadata reads for the known mount roots and each required
nested path depth, then checks read/write access as the resolved numeric
uid/gid for present non-symlink paths. Overlapping declared targets reuse a
sampled nested path. A sample on a mount stops its later nested probes; it
does not walk the mount. Every preliminary liveness probe (Colima `status`,
the primary service Colima/`compose ps` check, `colima ssh` socket preflight)
and every batch child converts the same remaining doctor deadline once, just
before it spawns, so none gets a fresh budget. The Colima direct-exec path
keeps that absolute deadline through uncached service discovery and the
capture it supervises, so a slow spawn cannot rebase it and an already-expired
deadline never spawns. A hung probe is killed and reaped at the deadline; an
unavailable batch discards partial permission samples and reports verification
incomplete with the sampled paths; it never reports clean or proves a
permission fault. A bounded doctor run never restarts Colima.
Stopped, unavailable, and no-workspace-user states are distinct from clean.
The finding is not a license to chown the checkout.

## Data Lifecycle

Generated-compose environments support:

- `data list`
- `data export`
- `data import`
- `data pull-production`
- `data dump`
- `data seed`
- data-safe `reset`
- explicit `reset --wipe-data`

These stay on the generated-compose path so Effigy can keep the runtime data
behavior predictable.

`data import`, `data pull-production`, and `reset --wipe-data` are guarded
because they can overwrite or delete local generated-compose data. In a real
interactive terminal, Effigy asks for confirmation and defaults to no. In
non-interactive or JSON mode it does not prompt; automation must pass `--yes`
when the data change is intentional.

### Data Dump and Push

`effigy container data dump` exports logical SQL dumps from generated-compose
database services. By default it writes local files:

```sh
# Bare target writes ./<target>.sql
effigy container data dump legacy_mysql

# Explicit local path
effigy container data dump app=./app.sql app_test=./app_test.sql
```

You can also target an OCI registry. This stages the dump locally and reports
the planned destination without publishing:

```sh
effigy container data dump app=oci://ghcr.io/acme/uat-content:2026-05-07 --json
```

To publish after staging, add `--push`:

```sh
effigy container data dump app=oci://ghcr.io/acme/uat-content:2026-05-07 --push --json
```

Push rules:

- `--push` is required for live registry writes
- local-only dumps reject `--push`
- digest-pinned refs are invalid push destinations
- the pushed digest is reported in JSON output
- use `oras login` beforehand for registry auth

### Data Seed

`effigy container data seed` stages local or OCI artifacts and invokes the
standard `data:seed` task in the selected container environment (`--name`),
which defaults to the manifest's default environment.

```sh
# Local file
effigy container data seed --db-seed ./latest.sql

# OCI artifact
effigy container data seed --db-seed app=oci://ghcr.io/acme/private-data:uat

# Multiple targets
effigy container data seed --db-seed cbs=./cbs.sql --db-seed cbs-mortcalc=./mortcalc.sql
```

OCI refs must use the explicit `oci://` prefix. `data seed` stages the artifact
under `.effigy/local/db-seeds/` before the app-specific seed logic runs. The
`<target>` in `<target>=<file>` is a logical name, not a path: it is
percent-encoded into the staged file name, so every payload stays inside
`.effigy/local/db-seeds/` even for labels with slashes or leading dots
(`legacy/mysql` stages as `legacy%2Fmysql--dump.sql`).

The staged file is cleaned up when the seed succeeds. A refusal or an aborted
import leaves it in place, so a corrected re-run does not need the source
artifact again.

### Shared database targets

A data target whose declared service is `shared = true` is removed from the
environment's own generated Compose, so `data seed` and `data dump` exec in the
shared service's own machine-wide project and render instead of the
checkout-local stack. `stack` and `hybrid` environments that declare the same
shared service identity therefore seed and dump one machine-wide database and
volume, exactly as `container up` starts one shared service. `data_from` stays a
checkout-local volume feature and never redirects a shared target.

Before the first statement Effigy proves the declared shared service: every
file of the expected render (the Compose input and the configuration it binds,
such as the database init SQL) must be present, readable and unchanged, and the
runtime must report exactly one running container of the declared service in
the declared project, created from the declared render digest. A missing,
unreadable or altered render file, a stopped or absent container, a container
created from another render, more than one running container for the service,
or environments that declare the same service with different shared identities
all refuse with the exact project and the recovery command.

A data step never publishes a render, starts or replaces a shared service, or
falls back to a local service of the same name, including an unrelated shared
service the target does not use. `data seed` therefore does not activate its
environment when any selected target is shared, and a seed's environment
activation never reconciles shared services: an unshared target still seeds
through the checkout-local route while any shared service of that environment is
left untouched. The decision belongs to the environment actually being
activated: a sequence or catalog-routed step into another catalog's container is
judged by that catalog's declaration, so a seed cannot start an unrelated shared
service elsewhere. Because bringing a stopped environment that has shared
services up would reconcile them, a data seed for a target in such an
environment refuses when it is stopped and names `effigy container <NAME> up`
instead of starting anything. An environment with no shared services keeps its
prior behaviour: a stopped local stack is still brought up before the seed.
`data dump` stays read-only and starts nothing.

Credentials travel by variable name only. The exec forwards the database
client's variable (`MYSQL_PWD` or `PGPASSWORD`) with `compose exec -e NAME`, and
the value lives in a private file under the Effigy home that the Compose client
sources before it runs: on the host for Docker, or inside the Colima VM through
the same `colima ssh` transport that carries managed task secrets. Each exec
creates its own file (0600 inside a 0700 directory, created exclusively and
never rewritten) and removes it when the call returns, so concurrent data
commands never share a credential path. A checkout-local target uses the same
name-only transport. No credential value appears in a command line, a report or
a diagnostic.

Each shared Compose call is bounded. A control call (an ensure's `compose up`)
gets 15 minutes and a data exec (reset, import or dump) gets one hour; on
expiry Effigy terminates the call's whole process group. The call's complete
output is still captured, so a logical dump is never truncated.

## Cache Lifecycle

`effigy container cache list` and `cache prune` manage purge-safe isolated
build cache volumes. These are disposable build artifacts, not persistent app
data.

Cache volumes are created by catalog-generated compose files based on mount
targets. Global inventory does not classify volume kinds, and rejects the
former `--kind` filter. Missing per-volume sizes keep `size_complete` false
instead of pretending the total is complete.
`cache prune` deletes only volumes whose own Effigy labels prove ownership
(`com.effigy.managed=true`, `com.effigy.project`, `com.effigy.volume-name`)
whose labelled project is stopped. Global cache prune also requires
`com.effigy.persist=false` and a provably missing checkout at the volume's
absolute `com.effigy.repo-root`. It keeps mounted volumes, lookalikes,
persistent volumes and volumes whose checkout still exists or cannot be
resolved. Global cache list exits 0 when it reads its configured endpoint and
reports discovery failures on other endpoints as a partial inventory.

Cache volume names include the container workspace path, so moving a mount from
`/var/www/html` to `/var/www/inventors` gives a fresh `node_modules` volume
instead of reusing one with stale absolute-path metadata.

```sh
# List caches for the current repo
effigy container cache list

# List caches across all projects on the Colima profile
effigy container cache list --global

# Filter by project
effigy container cache list --project example-app-dev

# Prune (requires confirmation)
effigy container cache prune --yes
effigy container cache prune --global --yes
```

Safety rules:

- `--global` prune removes only volumes carrying Effigy's own ownership
  labels whose labelled project is not running; lookalike and unlabelled
  legacy volumes are kept and reported as warnings
- prune requires confirmation unless `--yes` is passed
- volume orphan cleanup is separate; use cache cleanup for Rust `target`
  pressure, not `container volume prune --global --orphans`
- cache volumes are recreated automatically on the next build

## Volume Lifecycle

`effigy container volume list` and `volume prune` manage Effigy-managed named
volumes, including persistent app data and orphaned volumes.

`volume list` is read-only. By default it shows volumes for the current repo:

```sh
# List volumes for the current repo
effigy container volume list

# Show repo-scoped volumes that are no longer declared (superseded)
effigy container volume list --dormant
```

Add `--global` to inspect the current Docker endpoint and running Colima
containerd profiles. Stopped Colima profiles are outside this inventory.
The full list includes persistent data, even when the owning checkout is
gone.

```sh
# List all Effigy-managed volumes across repos
effigy container volume list --global

# Show orphan candidates whose owning repo is gone or no longer declares them
effigy container volume list --global --orphans
```

An incomplete inventory shows the volumes it found and names the failed
profiles and probes. With `--json`, check `result.complete` before treating
the counts as definitive. `result.failures` contains the backend, profile,
stage, and error for each failed probe. Volume sizes are optional and can
be unavailable in a complete inventory.

`volume prune` removes volumes. It requires either `--dormant` for repo-scoped
cleanup or `--global --orphans` for machine-wide orphan cleanup:

```sh
# Remove superseded volumes for the current repo
effigy container volume prune --dormant --yes

# Remove orphaned volumes across all repos
effigy container volume prune --global --orphans --yes
```

Safety rules:

- `--orphans` is only valid with `--global`
- `--dormant` and `--global` are mutually exclusive
- prune requires confirmation unless `--yes` is passed
- prune requires complete container, mount and volume discovery on each
  endpoint it cleans. A failed removal stops further removals on that
  endpoint. Partial prune exits 1 and reports completed removals and failures
  in JSON `error.details`. If no target endpoint can be read, the command
  fails before removing anything
- global prune only removes explicitly disposable Effigy volumes whose
  owning checkout is provably missing. If the checkout drive cannot be
  confirmed, prune keeps the volume and reports why. Use `--dormant` for
  stale volumes whose checkout still exists
- prune removes each volume from the endpoint that reported it, even when
  `EFFIGY_COMPOSE_BACKEND` names a different backend
- persistent app data volumes are never included in orphan or dormant cleanup

Repo-scoped prune removes only volumes whose runtime labels identify the
current checkout. The read-only dormant list can also show volumes matched by
project name, including older volumes without checkout labels.

## DNS and Gateway

`[containers.<name>.dns]` integrates with the gateway:

- route registration and cleanup happen during container lifecycle
- `tls = true` works after `effigy gateway setup`
- when TLS is enabled, plain HTTP requests are redirected to HTTPS

TCP catalog services such as postgres, mariadb, redis, and memcached also
answer on their checkout's loopback alias address. That means host and
container code can use the same stable names without hand-written
`/etc/hosts` edits.

A linked worktree or marked ephemeral clone answers those aliases on its own
scoped apex (`postgres.acme-w<key>.test`). Its container targets resolve the
declared name too, and a task Effigy runs on the host receives the scoped name
where its configuration carries the declared one - in `[tasks.<name>].env`, an
env-schema or `.env` value, a declared secret, or a sequence step's
environment - so `php artisan test` or `cargo test` in a worktree reaches that
worktree's database. The consumer's manifest keeps the declared name and its
value source precedence is unchanged.

That covers a task's own `env`, an env-schema or `.env` value, a declared
secret, a sequence step's environment, a managed session's process plan
(`mode = "tui"`), a configured test suite's own environment, command and
`setup`/`teardown` step environments, and a value the child would otherwise
inherit unchanged from your own shell — such as an exported `DATABASE_URL` — for
a host task, a sequence step, a managed host workload and a selected host suite.
Each child boundary decides its own precedence: a key the run delivers to that
child wins, while a `setup` step's assignment is its own statement, and a key
that only appears in a command's text assigns nothing — neither hides the
caller's value from the workload or suite command after it. Every alias a selected suite would use is
proved before any suite starts, and the proof reads only the endpoints Effigy
delivered — text that merely mentions the alias proves nothing. Only an endpoint is rewritten - a value
that is exactly the host, the host of a URL authority, or a host carrying its
own port - so text that merely names the alias (a search pattern, a JSON blob,
a comma-separated list), a URL credential and a URL naming another server keep
their bytes. Effigy rewrites the environment it
delivers, never a command body.

Before such a run starts, Effigy proves the scope's backing service: its route
must belong to this checkout and publish an upstream port. When it does not,
the task refuses with the alias, the service and the command that starts the
stack (`effigy container <NAME> up`), and nothing runs. The primary checkout
keeps its declared name, and a container-bound task is not rewritten because
its target's own network already answers both names. A `--plan` render refuses
nothing: a task plan shows the aliases it would deliver.

By default, generated TCP aliases, the `container hosts` cookie apex and
gateway service-alias registration all use the same apex.
For a linked worktree, that effective apex includes its checkout host key even
when the environment declares a base domain and managed listener but no DNS
routes. The primary keeps its declared apex.

An undeclared apex is inferred from the HTTP routes. Effigy picks the
shallowest route host served by the primary service (the service of the front
route) or by a managed host listener, and route order decides a tie at the
same depth. That keeps a bundle whose front route is a subdomain
(`s3.acme.test`) from naming that subdomain as the apex, as long as a route or
a host listener publishes the apex (`acme.test`). Only when neither the
primary service nor a managed listener serves a usable host does the
shallowest route host of any service stand in. A wildcard route never becomes
the apex, and the inferred apex is always one of the declared route hosts,
never a parent domain the routes happen to share. The resolved apex is the one
added to Compose service aliases and route-parity `extra_hosts`, and the one
the gateway registers for `postgres`/`mysql`/`redis` style service aliases.
When the inferred apex is not a suffix of every HTTP route, `container hosts`
warns, and its JSON `base_domain` object carries `"inferred": true` with the
warning.

**An undeclared base is inferred; declare `[containers.<name>.dns]
base_domain` to choose it.** Set it when the routes do not share the apex you
want, or when a single subdomain route is all Effigy can see. For example,
with routes `s3.acme.test` and `app.s3.acme.test`, setting
`base_domain = "acme.test"` gives the postgres service the alias
`postgres.acme.test` and reports `acme.test` as `cookie_domain`. A declared
value is never inferred or rewritten, and it does not change the declared HTTP
routes.

```toml
[containers.web.dns]
base_domain = "acme.test"
routes = [
  { domain = "s3.acme.test", tls = true },
  { domain = "app.s3.acme.test", tls = true },
]
```

### Operator gateway setup and control

For fresh-machine setup across macOS and Linux, see
[`086-v0.18.0-consumer-migration.md`](086-v0.18.0-consumer-migration.md). Its
`v0.16`/`v0.17` migration steps are historical: the automatic migration needs
Effigy `v0.18` through `v0.21`, and a machine still on `v0.16` or `v0.17` must
run `effigy gateway setup` with `v0.21` before upgrading further.

If Barge already hosts your gateway, run `effigy gateway up` to publish
Effigy's routes to it. Use Barge to change its system setup, stop it, or
replace it.

For an Effigy-hosted gateway, install mkcert and run setup from your normal
user account. Setup configures split DNS and CA trust, adopting an existing
mkcert CA when one is already present instead of creating a duplicate. On macOS
it also installs the shared bind broker for HTTP and HTTPS. A standalone Effigy
host on Linux uses ports 18080 and 18443 for HTTP and HTTPS.

```sh
effigy gateway setup
effigy gateway up
effigy gateway status --json
effigy gateway restart
effigy gateway down
```

To resolve an additional development suffix, include `--suffix dev.example.org`
when setting up. To change the installed suffixes, run `effigy gateway setup
--remove` first. Removal stops the Effigy host, removes its system
configuration, and untrusts only a CA Effigy created (leaving an adopted
mkcert CA trusted). Resolver files with unexpected contents are reported before
the administrator prompt.

`gateway up` and managed startup reuse the current host or start an Effigy
host as your user. They reconcile the desired routes in
`~/.effigy/state/machine.db`. Status reports the host identity, PID, listeners,
traffic counters and live routes. `gateway restart` stops the current Effigy
host and starts or joins the next host. Listener service is briefly interrupted
while the next host starts. Run `gateway up` after changing the desired route
record out of band.

### A deleted checkout's domain and address

A route is owned by its checkout path. A checkout that published container
routes and was then deleted does not block a new checkout: the next `up`
elsewhere takes the domain automatically, because the recorded checkout path no
longer exists. A checkout whose target stopped listening is treated the same
way. The takeover is logged in one line. Only a checkout that still exists and
still serves the domain refuses the write, and that message names it and the
command that stops it (`effigy container down` there).

Any route write also drops routes whose recorded checkout path is missing, for
every domain, so a deleted worktree never keeps a domain or a loopback address.
A path that is only unreadable, or that sits on a volume which is not mounted
yet, is unknown rather than missing, so its routes stay. Nothing withdraws a
route because its target is briefly down.
The same checkout path always replaces its own route, so a new run, a new
generation or a container-to-listener handover needs no repair command.
Named environments with independent routes can run side by side. `container
up` reconciles its environment's routes, and `down` and `reset` withdraw them.
A shared-service alias stays available while another environment still uses
it. When two live environments claim the same domain for different workloads,
`up` hands the domain over by stopping the conflicting environment first.

Routes from older Effigy versions may have only checkout ownership. Bring up
their environment again to record its ownership of the published domains.
Explicit checkout retirement removes all routes owned by that checkout,
including legacy routes.

### Private gateway for disposable consumers

Use an owner-only state root for a disposable gateway with ephemeral
loopback listeners and an isolated CA. Private TLS uses mkcert with
`CAROOT` set to the fixture's `ca/` directory.

```sh
gateway_root=$(cd "$(mktemp -d)" && pwd -P)
chmod 700 "$gateway_root"
export EFFIGY_GATEWAY_PRIVATE_STATE_ROOT="$gateway_root"

effigy gateway setup-tls --private-state-root "$gateway_root" --json
effigy container up
effigy gateway status --json
```

Trust `ca/rootCA.pem` in the client that needs it and keep `ca/rootCA-key.pem`
private. Use the bound address from status when resolving the route in that
client. For a private TCP alias, read its assigned `tcp_addr` from the live
route in `gateway status --json`.

```sh
https_addr=$(effigy gateway status --json | jq -r '.result.https_addr')
https_port=${https_addr##*:}
curl --cacert "$gateway_root/ca/rootCA.pem" \
  --resolve "app.example.test:$https_port:127.0.0.1" \
  "https://app.example.test:$https_port/"

effigy gateway down --private-state-root "$gateway_root"
```

Scoped checkouts — linked worktrees and marked ephemeral clones — register
the effective host map from `effigy container hosts`, not the raw declared
domains. If another checkout that still serves a name owns it, registration
fails and names that checkout. This also protects TLS certificates and TCP
service aliases: stopping one scope never removes a sibling's current route.
A route from a deleted checkout or a checkout whose target stopped listening is
reclaimed on the next registration.

### Route-table trust

Effigy records desired routes in its machine database and publishes them
over Barge's per-user control socket. A refused read of the desired record
stops reconciliation and preserves the host's live routes. The storage and
lifetime model is in [architecture 035](../knowledge/architecture/035-gateway-endpoint-store.md).

To restart a repository's managed session while keeping the gateway available,
use the [task-local restart](012-dev-process-manager-tui.md#restart-the-managed-dev-session).

## Troubleshooting: stale SSH-agent forwarding

Symptom: `effigy container up` fails the workspace container with

```
fatal: failed to mkdir "/run/host-services/ssh-auth.sock": ... file exists
```

Cause: Colima's `--ssh-agent` forwarding points a symlink at
`/run/host-services/ssh-auth.sock` inside the VM to the host's SSH-agent
socket. On a long-running VM the host agent socket can rotate, leaving that
symlink **dangling**. The container runtime cannot bind-mount a dangling-symlink
source, so the workspace container never starts. (Not an Effigy regression — the
compose is unchanged.)

Fix: restart the profile so Colima re-forwards a live socket, then bring the
workspace back up:

```bash
colima restart <profile>
effigy container up
```

Effigy pre-empts this for workspaces that mount the host agent. `container up`
first repairs a broken forwarded socket inside the running VM when a live agent
socket exists in the guest, and logs an `[info]` line. The VM is not restarted.
When no live agent exists, `container up` refuses to start the workspace and
names the next step, for both a dangling and an absent socket. Interactive
callers get the `colima restart <profile>` remediation. Automated callers are
told to report the profile to the host operator instead. A workspace that sets
`forward_host_ssh_agent = false` is not checked. `effigy doctor` still flags a
stale socket for any running colima profile.

A cold start can also exit `DEGRADED` when the forwarded-socket boot hook runs
before `/run/host-services` exists. `container up` then repairs the link and
starts `containerd` and BuildKit inside the VM, without stopping it. If that
fails, the refusal names the profile and the next step.

## Troubleshooting: services stay Exited after Colima restart

Symptom: after the Colima VM restarts, Postgres or MySQL may stay `Exited`
while `nerdctl compose up` returns success.

Cause: a Compose service with no restart policy is never restarted by the
runtime. `up` gives every service whose stack declares no policy of its own
`restart: unless-stopped` through the runtime's own `update`, once the stack is
started, so a service whose stack an installed Effigy brought up comes back by
itself after a VM restart, a Colima restart or a crash. A service that declares
`restart: "no"`, or a stack brought up by an older Effigy, keeps the policy it
has.

Fix: run `effigy container up`. `up` applies the policy through the runtime, and
the runtime restarts the service. Effigy starts no container by hand, and it
issues no `systemctl` command on nerdctl's health-check units. If a service
stays stopped, the error is the readiness failure that names the service and
its own health check; diagnose it with:

```bash
effigy container status                 # live row, including stopped services
effigy container logs --service <name>
```

`effigy container status` shows the live `Exited` row rather than an empty
or assumed-running service list.

Under host saturation Effigy distinguishes the machine from the service: an
owned inspect that times out while the host is saturated is retried with the
same bound. When a bounded call still cannot answer, the error names the
observed host load (`load average 40.00 over 18 CPU(s)`) and says the service's
state is unproven instead of blaming it. `Exited (141)` is reported as SIGPIPE —
a closed stdout/stderr pipe — not as a health verdict; read the service log for
the writer that closed. Detached `container up` writes backend output to one
retained file, so Effigy holds no pipe a service could lose, and the original
nerdctl reader was never identified. Let the host quiesce and retry once rather
than widening timeouts or recreating the stack.

## Troubleshooting: host `docker` cannot see a Colima container

Symptom: the stack is up (`effigy container status` lists every service
`Up`), but on the host

```
$ docker inspect <container>
Error: No such object: <container>
```

Cause: the Docker CLI talks to whatever context it is pointed at. A host with
Docker Desktop installed usually has `context = desktop-linux`, which is a
different engine from the Colima profile Effigy manages (`effigy` by default).
`docker ps`, `docker inspect` and `docker compose` therefore see Docker
Desktop's containers, never the ones running in the Colima VM. Effigy's own
commands select the profile and backend from the manifest, not from the host
Docker context, so they see the real stack.

This is a context boundary, not a missing or failed container. Do not restart,
recreate or reset the environment because host `docker` cannot see it.

Use the supported per-service route instead:

```bash
effigy container status                 # every service, with its live status
effigy container logs --service db      # one service's log
effigy container logs --service db --follow
effigy container shell --service db --command "psql -U postgres"
effigy container hosts                  # this checkout's HTTP/TCP host map
```

`effigy doctor` prints the host's `docker-context` and warns when it differs
from the backend Effigy will use for the declared Colima containers. To inspect
the VM directly, address the profile explicitly:
`colima nerdctl --profile effigy -- inspect <container>`. Do not point the host
`docker` context at Colima while other projects rely on Docker Desktop.

## Troubleshooting: `/run` inodes exhausted by nerdctl health-check pid files

Symptom: every `exec` and container create in the profile starts failing with

```
no space left on device
```

even though the disk has room, and `colima ssh --profile <profile> -- df -i /run`
shows `IUse%` at or near 100%.

Cause: nerdctl 2.3.1 starts each health check as a containerd exec process and
never deletes it, so the VM keeps one pid file per check under
`/run/containerd/io.containerd.runtime.v2.task/<namespace>/<container>/`. A
busy stack leaks tens of thousands of `health-check-<id>.pid` files per
container per day, and `/run` is a tmpfs with a finite inode count. It is a
runtime defect, not an Effigy or application failure. nerdctl **2.4.1** deletes
the exec process (`process.Delete` in a `defer`, added after 2.3.1), which
stops the leak at the source. The VM's nerdctl is whatever the Colima image
ships: Colima 0.10.3 ships nerdctl 2.3.1, so check it with
`colima ssh --profile <profile> -- nerdctl --version` and upgrade Colima (or
the VM's nerdctl) for the fix.

Effigy prunes it:

```bash
effigy container profile prune-health-pid-files --profile effigy
```

`container up` and a task that starts an environment run the same bounded prune
automatically and say nothing about it in a normal run; a prune that could not
run warns once. No other command runs the prune. The prune removes only files
whose name matches exactly `health-check-*.pid`, that sit directly inside a
containerd runtime-v2 task directory, and that are older than ten minutes; a
younger file may belong to a check still in flight, so it is kept. Nothing else
under `/run` is read or removed. The command reports the counts before and
after, and `--json` emits `effigy.container.profile-prune-health-pid-files.v1`
with those counts.

Do not delete other files under `/run/containerd/io.containerd.runtime.v2.task`
or remove a container's task directory: those belong to the runtime, not to
Effigy. Pruning keeps a profile usable until its nerdctl is upgraded to 2.4.1
or later inside the VM.

## Troubleshooting: Colima VM DNS proxy timeouts during image pulls

Symptom: a `nerdctl build` of a catalog image (for example
`workspace-rust-bun`) fails after a few minutes with

```
lookup registry-1.docker.io on 192.168.5.3:53: read udp ...: i/o timeout
```

while the same name resolves on the macOS host in milliseconds.

Cause: Colima's VM resolver is a DNS proxy at `192.168.5.3` that forwards to
the host resolver. Under load or after a network change that proxy can stop
answering for a while even though the host resolves normally. It is not a
registry-credential or repository problem.

Fix: retry the pull or image build a bounded number of times, and confirm the
proxy recovered rather than changing the catalog or credentials:

```bash
# Two bounded attempts; each one is a fresh pull, not a longer timeout.
colima nerdctl --profile <profile> -- pull <image> || \
  { sleep 30; colima nerdctl --profile <profile> -- pull <image>; }
```

A second timeout means the VM resolver is still unavailable: restart the
profile (`colima restart <profile>`) and retry once. Do not treat one DNS
proxy timeout as a failed catalog image or a wrong pull credential, and do not
widen the build timeout to hide it.

## Host Runtime Fallback

On hosts with Docker CLI installed, Effigy uses `docker compose`.

When Colima exists but `docker` is not on `PATH`, Effigy falls back to:

- `colima nerdctl -- compose`

with the profile started under `containerd`.

### A deleted or stopped profile is recreated

Deleting a profile is recoverable, and it needs no manual step. The next Effigy
command that needs the profile creates it (with Effigy's managed arguments) or
starts it, and reconciles the containers the deletion left behind:

```bash
# Both of these are enough; there is nothing to start by hand afterwards.
colima delete --profile effigy-release
effigy dev                       # or any command that needs the profile
```

Every path that needs an Effigy-managed profile uses one helper:
`effigy` for stacks, `effigy-release` for the Linux workspace artifact builder,
and any other profile a container declaration names. The helper:

- creates the profile when `colima list` does not have it, and says so in one
  line (`creating Colima profile ... (first use, or it was deleted)`);
- starts it with the managed arguments when it is stopped;
- never stops or restarts a *running* profile: other checkouts' stacks share
  it. When a required managed setting drifted, for example a profile started
  outside Effigy with `forwardAgent: false`, it writes Effigy's managed settings
  and warns with the deliberate command `colima restart <profile>`;
- names what the deletion lost after it recreates the profile: that profile's
  containers, images and volumes are gone, and Effigy rebuilds the containers
  the run needs.

Creation never deletes the profile itself. `effigy container profile
purge --yes` remains the explicit way to remove one and keep it removed until
something needs it again.

An owned container whose canonical identity can no longer be read (what a
profile creation or restart leaves behind) is stopped and recreated on the next
activation, under the same exact-owner checks as every other transition: the
project, service, checkout and scope labels must all name this owner. A foreign
or unknown owner still refuses, and no check is relaxed for a container this
checkout cannot prove it owns. A run that reconciles such containers says how
many it removed.

Effigy manages the default `effigy` Colima profile for workspace-heavy local
development. New or recreated profiles use the configured
`containers.profile_disk_gib` user-global target, falling back to 300GiB, plus
memory and swap sizing based on host memory. Preparing managed settings and
ordinary starts never change an existing profile's disk. The explicit resize
command stops and restarts the profile and passes `--disk` only when the
existing disk is below target; Colima's disk grow is irreversible. Effigy warns
when a running managed profile is below target and points at this explicit
resize path.

Use the profile commands for that workflow:

```sh
# Inspect actual profile sizing against Effigy's managed targets
effigy container profile status

# Apply managed memory sizing by stopping and restarting the profile. If its
# disk is below target, this explicitly grows it irreversibly to that target.
effigy container profile resize

# Persist a different managed disk target
effigy config set containers.profile_disk_gib 180

# Delete the managed profile and all profile runtime data without restarting it
effigy container profile purge --yes

# Recreate only if resize cannot get the profile to the managed target
# This deletes local profile data, including containers, images, and volumes.
effigy container profile recreate --disk 180 --yes
```

When `container profile recreate` runs interactively without `--disk`, Effigy
prompts for the disk size before continuing. Non-interactive runs use the
configured/default target unless `--disk` is supplied.

## Host ports

Generated container ports are assigned by Compose or the OS. A generated
service publishes `127.0.0.1::<container-port>`, and `up` reads the assigned
host port back from the running container into its route. Nothing is reserved
between runs, so two worktrees of one project come up together and `down`
followed by `up` is immediate. A manifest pin in `[containers.<NAME>.host].ports`
is used as written; a collision fails naming the process that holds it.
`[containers.<NAME>.host].stable_ports = true` derives one port per published
container port from the checkout path, never records and never probes it, so an
unchanged stack renders the same port on every `up`.

## Loopback aliases

TCP aliases share addresses from the bounded `127.1.0.1`–`127.1.0.250`
loopback pool within a checkout. Two aliases using the same port for different
upstreams, such as two Postgres environments on port 5432, get distinct
addresses. Existing aliases keep their addresses across sibling lifecycle
operations. The route table keeps an address in use for as long as any route
references it. On macOS the standard gateway adds an address to `lo0` before
binding a TCP listener and removes it when the last listener using it stops.
A deleted worktree's routes and addresses become available on the next route
registration.

## Current Limits

Still intentionally narrow:

- no broad multi-driver abstraction
- no richer per-service health DSL yet

## Related

- [`022-manifest-cookbook.md`](022-manifest-cookbook.md)
- [`025-command-reference-matrix.md`](025-command-reference-matrix.md)
- [`055-everyday-workflows.md`](055-everyday-workflows.md)
- [`064-system-workspace-and-dev-contract.md`](064-system-workspace-and-dev-contract.md)
- [`072-artifact-commands-guide.md`](072-artifact-commands-guide.md)
- [`014-artifact-substrate-contract.md`](../knowledge/contracts/014-artifact-substrate-contract.md)

## Next Step

Use this page when deciding whether a repo should stay on direct
`effigy container ...` commands or move to the broader systems and
`workspace` model.
