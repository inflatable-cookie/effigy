# 005 - Container Runtime Contract

Owner: Platform
Last Updated: 2026-11-20

This contract defines the required runtime guarantees for container-backed
task execution in Effigy.

It covers the execution surfaces that depend on a running local container
environment, not production deployment export.

Kernel supersession (2026-10-18): the runtime kernel contract
[052](052-runtime-kernel-contract.md) supersedes this contract's lifecycle and
ownership sections for v0.15: activation and session ownership, `data_from`
handover, managed host listener
lifecycle, owned completion and stop authority, fallback ownership and failure
semantics. Those sections describe current behavior.

## Purpose

Effigy now has several public surfaces that rely on the same local runtime:

- managed `dev` tasks
- standard routed tasks with `run_in = "container"`
- workspace shell handoff
- bootstrap flows that dispatch container-backed tasks

Those surfaces must not drift in semantics based on whether the command was
launched through a TUI, a plain shell, or a one-shot bootstrap path.

This contract exists to keep one explicit runtime guarantee across those
surfaces.

Colima profile metadata and managed configuration use the explicit
`COLIMA_HOME` namespace, falling back to `HOME/.colima` only when it is unset
or empty. A profile name never selects configuration from another home.
For a declared, resolved staged workspace, the source bind and checkout build
context use the owned staged tree. Builder runtime preflight checks the staged
Compose inputs before any runtime effect; the original temporary checkout path
is not treated as a guest bind. Mount-size and ownership checks still apply.

Detached workspace supervisors bind explicit host routing in their post-preparation
declaration: Colima home/cache, Docker config, temporary paths and the supported
artifact-source choice. These values cross the cleared kernel environment; no
arbitrary environment key or credential does. Paths must be absolute without
parent traversal. A changed routing declaration refuses before publication.

Before Compose applies on any bring-up path (including `container data
pull-production`), volume-ownership admission pre-creates each absent
checkout-owned named volume under its gate with both Effigy's ownership labels
(`com.effigy.managed`, `com.effigy.project`, `com.effigy.service`,
`com.effigy.volume-name` set to the actual runtime name, `com.effigy.persist`,
`com.effigy.repo-root`, `com.effigy.checkout`, and `com.effigy.scope` /
`com.effigy.mount-target` when applicable) and Compose's project and volume
labels (`com.docker.compose.project`, `com.docker.compose.volume`). Because
`nerdctl compose` drops per-volume `labels:`, pre-creation ensures newly created
service volumes, compact `efv-` workspace caches, secondary-service volumes and
state-mask volumes carry both label sets on nerdctl Compose as well as Docker
Compose. `com.effigy.persist=false` is set only when the declaration or every
mount target proves a disposable cache; anything uncertain is labelled
`com.effigy.persist=true`. Existing volumes (including older volumes carrying
only Compose's project label) are untouched — never relabelled, recreated,
adopted or newly refused — and host-shared, external and `data_from` borrowed
volumes keep their current owners and never receive this checkout's labels. A
failed volume listing or create refuses before Compose runs and is never read as
absence.

Generated workspace state-mask volumes retain their checkout/scope ownership
labels after name compaction and let Compose derive their physical names from
its scoped project, so pre-created masks carry full labels while legacy masks
remain attributable by project-prefixed name. An original mask declaration
with no remaining service reference is removed across the ordered overlays, so Compose creates
one owned physical mask per target. Explicit borrowed/shared volumes retain
their existing ownership semantics.

Host-to-container staging on Colima streams the host file through stdin to
an exclusive mode-0600 guest staging path on the verified full container ID.
It never assumes Colima's `nerdctl cp` can read an unshared host path. Optional
guest file, link and digest reads carry explicit presence framing in successful
replies; a nonzero transport exit never supplies absence. This preserves empty
and binary file contents despite Colima collapsing guest exit codes to host 1.
The same caller deadline and process supervision cover the transfer; existing paths
refuse before replacement. Docker keeps its native copy path. Selector writes
prepare their missing parent directories inside the same verified guest and
operation budget before replacement; creating immutable object directories does
not establish the legacy entry or binary-selector directories.

Nerdctl may inspect a container's digest-pinned image as a local tag. For a new
full container ID in the guarded creation window, that observed spelling must
independently resolve to the same config ID as the frozen rendered reference.
The receipt records reference-resolution evidence, without claiming a container
image ID. Reobservation checks both mappings again; an attached alias, changed
resolution or unknown lookup refuses. Docker retains its container-ID comparison.

A retained artifact builder keeps its strict ownership/capability witness across
build phases. Each reinspection uses that operation's caller deadline unchanged;
the initial inventory deadline is not a lifetime limit for a later source probe,
compile or artifact transfer. An expired current deadline still refuses before
spawning, and changed identity or mount/capability witnesses still refuse.
Builder preparation decodes one inspect record and makes one pure decision to
reuse, activate or refuse. Never-started Colima records share the running
ownership, mount and capability evidence, with their additional creation proof.
Recovery rechecks the exact observed identity immediately before activation.

For the Colima nerdctl compose fallback, runtime preflight estimates the
`nerdctl/mounts` label from recognized explicit primary-service bind and volume
mounts in the ordered Compose files, including target-based overlay merging,
bind-source resolution, and JSON escaping. The estimate reproduces nerdctl
v2.3.1's row serialization exactly. nerdctl builds each row from
`dockercompat.MountPoint`, whose field order is `Type`, `Name`, `Source`,
`Destination`, `Driver`, `Mode`, `RW`, `Propagation`; `Name` and `Driver` carry
`omitempty` and `Driver` is `local` for volume rows, so a bind or tmpfs row has
six fields and a volume row has eight. A bind row's source is the resolved host
path. A volume row's source is the containerd volume store data directory
`/var/lib/nerdctl/<8-hex socket digest>/volumes/default/<platform name>/_data`,
and its platform name is the top-level `name:` alias verbatim, the owner's
platform name for a `data_from` borrow, or Compose's `{project}_{key}` default
when a declaration omits `name:` (verified with `nerdctl compose config`). An
anonymous volume reserves the 64-hex generated-id width nerdctl allocates. The
sanitized r13 structure fixture measured 21 bind rows as 20 × 171 bytes plus one
174-byte read-only row; with 22 array delimiter bytes and the 14-byte key, the
modeled key-plus-value size is 3630 bytes, matching the observed fixture. A
recorded two-row label from a running nerdctl 2.3.1 container (one named-volume
row and one read-only config bind) measures 570 bytes key plus value, and the
estimate reproduces both rows byte for byte. nerdctl owns the label format and
runtime serialization; this estimate is not a runtime oracle or a universal
guarantee. Two limits stay separate. containerd refuses one label whose key plus
value exceeds 4096 bytes (`pkg/labels.Validate`), and nerdctl before 2.3.2
writes every mount row into that single label, so a set above that size fails at
container create; 2.3.2 and later chunk the rows across labels. Preflight is
stricter than the engine: it adds a 2% reserve rounded up and refuses when the
guarded estimate reaches the 3900-byte budget. An option-less primary-service
`tmpfs` list is a modelled mount input: each absolute path counts as a
writable tmpfs row beside the merged volume mounts, with the literal `tmpfs`
source and the `noexec,nosuid,nodev` mode nerdctl applies to `--tmpfs`, so
generated service tmpfs mounts are admissible and their bytes are budgeted. A
`tmpfs` mapping form or an option-carrying entry (`/path:size=…`), unsupported
volume syntax, and the known unmodelled service mount contributors (`extends`,
`configs`, `secrets`, and `volumes_from`), and referenced top-level
named-volume options that are not modelled refuse before apply with path-free
diagnostics. One top-level volume definition is modelled beyond those managed
defaults: the `data_from` generated
`{owner_volume_name: {external: true}}` entry, optionally repeating that same
platform name as `name`. Effigy only writes that form for a borrowed volume it
ensures idempotently before `up`, so the estimate resolves the mount to the
owner's platform volume path rather than adding this project's prefix. Every
other external definition stays unmodelled and refuses: an unknown external
name, a key aliased off the owner's name, `external: false` or a malformed
`external` value, external combined with driver or label fields,
`driver_opts`/plugins, and a borrowed key redefined as a managed volume by a
later Compose input. Admission remains a read-only size estimate: it never
creates, removes or relabels a volume, and borrowed volumes stay outside
owned-volume classification. Docker backends do not use this guard. The
estimate does not inspect image metadata for implicit
`VOLUME` entries or account for other runtime-created mounts. Variable modes,
propagation, escaping, paths and nerdctl versions still need qualification, so
the measured reserve does not establish a universal bound. The guard does not
consolidate mounts, relax workspace isolation or make a consumer whose declared
mounts exceed the budget runnable. Real Colima and consumer qualification
remain required. The preflight is apply-time admission: surfaces that may cause
Compose to create or replace containers (activation and `up`, pull-production,
workspace artifact builds, runtime activation prep and workspace sessions) run
it before the apply; read-only surfaces (`container status`, `container logs`,
data list, cache list, cache prune, data export and import) and attach-only
exec and shell sessions target an already-running stack whose mounts were
admitted when it was created, so they do not run the preflight and a report or
session cannot refuse on a budget the operation would never consume.

The runtime DNS renderer can emit a null primary-service value when a
`network_mode` service has no DNS or route additions. Preflight treats that
empty value as an empty service mapping and continues through the other Compose
inputs; scalar, sequence and other non-mapping primary-service definitions
remain unmodelled and refuse.

## Catalog paths in standard commands

For a standard string `run` command, `{repo}` and `{project}` identify the
selected catalog root in the command's execution filesystem. A host task uses
the host catalog path. A host-dispatched container command maps that catalog
through the owning runtime's host root and container working directory,
including the relative catalog suffix. Both aliases and plain task environment
values are rendered with that mapped root before shell quoting and transport.
The same contained `CwdMapper` boundary governs raw exec working directories;
an unmapped catalog path refuses rather than sending a host path into the
container. A catalog that owns its own system uses that system's namespace.

Human and JSON selector plans render the command with this runtime path. The
plan's catalog and `cwd` fields remain host-side selection evidence; they are
not an assertion that a host directory exists inside the container. Task
schema and env-file discovery, cache inputs, configuration and run-control
paths remain host-rooted. Literal command text, user arguments,
secret values and bundle/skill source paths are not rewritten by replacing a
host-path substring. This contract does not promise that a selected service
has mounted a path merely because a command was mapped successfully.

An invocation already running inside a container handoff uses its locally
resolved catalog path. Legacy handoffs retain their selector and original env
metadata for that inner resolution. Mixed container sequences retain their
existing handoff route; host-owned aggregate task references resolve each
standard leaf independently. This change does not enable inline standard
routing, alter managed command mapping or interpret builtin `exec` raw argv as
manifest placeholders. It transfers no host credentials into a container
and establishes no real Linux or remote cancellation proof.

## Isolated directory mounts and reuse

Catalog `isolated_dirs` entries belong to the immutable rendered closure in
every checkout scope. Each entry is a distinct named volume layered over the
source bind. Workspace rewriting preserves those entries; scope identity keeps
worktree volume names separate from the primary checkout.

Mounts are part of a service's rendered configuration, so they need no separate
change detector. One apply (`compose up -d --build --remove-orphans`, no
recreate flag) converges the stack, and Compose recreates exactly the services
whose configuration changed, mounts included ([053](053-environment-reconciler-contract.md)
§3). After apply, workspace permission preflight verifies declared named-volume
mounts against the live mount table. If one is detached, `container up` and
routed task activation recreate only the primary service once with
`--force-recreate --no-deps`, preserving volumes, then verify again. A live
holder prevents the apply; a detached mount then refuses with the holder's run
ID and asks the caller to retry after release. If holder evidence is unreadable,
activation with named volumes refuses before Compose can replace the service. A
second mount verification failure refuses. Exec and doctor report detached
mounts without recreating the container or inspecting the host directory
underneath. The host checkout journal remains under `.effigy/state` and is
accessed for `Gate(Env)` even when its container mask is detached. The planner
permits this normal journal access and configured media-source validation; the
no-host-touch rule forbids ownership repair, preparation, scanning or deletion
of the isolated host mountpoint underneath a named volume.

An isolated volume overlays a directory inside the checkout, so its host mount
point must exist for a fresh stack. Before a cold apply, preparation creates a
missing host mount-point directory for a named volume of the primary service
nested under the working directory (the isolated `target` and `node_modules`
trees). If any project container is running, or the inventory is unavailable,
isolated mountpoint creation is skipped. Task bind-mount preparation excludes
named-volume host paths and their ancestors from permission widening: a
detached mount could expose the host directory underneath. Normal configured
media-source validation may inspect a source before mount verification. A non-directory or symlink at a cold mount point refuses; creation
never replaces a file and never follows a link, and the refusal names
`oxide outputs adopt` as the fix, because an Oxide output link on an isolated
path is the shape that meets it. This is a host-side preparation step, not
permission repair: it changes no ownership or mode.

Permission preflight checks the declared mounts before repair, including
explicit exec paths: a declared volume absent from a live stack cannot grant
chown authority over the host bind beneath it. Permission target metadata uses
the most specific declared mount and retains its repair authority. `container
status` reports the services, their runtime state and readiness; it has no
separate mount-drift field. The `effigy.container.status.v1` payload always
carries `services` as an array: known-running includes observed rows (including
Exited owned containers); known-stopped is `runtime_running: false` with
`services: []`. An unavailable or unparsable runtime observation fails the
command with envelope `error.kind=unavailable` and grants nothing.

Container lifecycle JSON carries these custody observations in additive fields.
Each `barge_lease` object uses a `status` discriminator.

- Detached `up` reports `leased` with the `lease_id` used to render the
  stack, its `revision` and `owner`, its `profile` and `project`, and the
  `fresh`, `borrowed` and `held` flags. `fresh` confirms a new Barge lease
  reservation (not empty persistent storage; default `down` preserves
  persistent volumes, while disposable storage uses `reset` or `retire`).
  `borrowed` identifies a guard already held in this process. `held` confirms
  this process has the guard, and `ended` reports Barge's view. An `unmanaged`
  activation reports the profile and project. Unverifiable lease evidence
  reports `unreadable` with an `error`. A Barge read failure that prevents
  activation includes the same evidence in `error.details`.
- Detached `up` also reports the selected `environment.backend` including
  its profile or context. `environment.record` reports `state`, `retention`,
  `generation`, `desired` (the render digest), and `holders` (run IDs and
  liveness). A null record or null holder list supplies no custody proof.
- Detached `up` reports `volumes`: one entry per persistent named volume the
  environment declares, with `name`, `service`, `ownership` (`checkout`,
  `borrowed`, `external` or `host_shared`) and `disposition` (`created`,
  `reused` or `unknown`). Results are recorded during the single gated
  admission pass in `check_compose_volumes` (no second inspection pass runs),
  with borrowed-volume dispositions carried from handover's gated
  `ensure_borrowed_data_volumes_with_dispositions` call. Each Effigy-labelled
  `volume create` carries a fresh per-invocation `com.effigy.create-nonce`
  label and is re-inspected under the gate: only a volume observed absent under
  the gate whose post-create inspection echoes that nonce is `created`.
  Host-shared volumes (which carry no Effigy labels) and any volume whose
  exclusive creation cannot be established report `unknown`, never `created`.
  `created` describes the volume itself, not what the service later writes
  into it. When `up` keeps a running stack held by other runs and applies
  nothing, its declared persistent volumes are reported as `reused`.
  Non-persistent cache volumes are omitted.
- `container up` and `container <NAME> up` accept `--require-fresh-volumes`.
  When set, `up` refuses with a non-zero exit naming the offending volumes
  before running Compose if the environment is already running, if it declares
  any `borrowed`, `external` or `host_shared` persistent volume, if any
  persistent volume has a non-ordinary Compose definition whose exclusive
  creation cannot be proved, if any persistent volume is not absent under the
  gate or its state cannot be read, or if a persistent volume is created
  concurrently between listing and `volume create` (nonce check fails closed).
  It never deletes volumes. If a later persistent volume races or fails
  post-create verification in a multi-volume fresh admission, the refusal names
  both the offending volume and any volumes already created and kept before
  stopping. Freshness decisions apply only to persistent volumes;
  non-persistent cache volumes neither appear nor cause a refusal (including
  when already listed and their inspection fails). Any reservation taken by the
  command is returned through the failed-`up` path. Without the flag,
  behaviour is unchanged.
- `status` reads Barge without opening a writable account, returning
  `leased` with `lease_id`, `revision`, `owner`, `ended` and `held`, `none`
  for a managed profile with no reservation, `unmanaged` for a stack outside
  Barge lease management, or `unreadable` with an `error`.
- `down` preserves volumes (`volume_disposition: "preserved"`) and verifies
  post-teardown container inventory whenever `compose down` ran. It reports
  `backend_stop` as `completed` only when post-teardown inventory confirmed
  zero surviving non-oneoff containers, `incomplete` (with
  `surviving_containers`) when non-oneoff containers still exist,
  `inventory_unverified` (with `inventory_error`) when inventory listing
  failed, `already_down` when the runtime was stopped, `nothing_to_stop` when
  the scope was proven empty, or `not_dispatched` when the stop did not
  prepare a render or was refused before stopping containers.
  `gateway_routes_removed: true` confirms successful withdrawal of this
  environment's desired routes and verified live daemon withdrawal, with
  `gateway_live_withdrawal.status` distinguishing `withdrawn`, `none_present`,
  `daemon_unreachable`, and `owner_conflict`. Even when desired routes are
  absent, `down` still checks the live daemon for declared container domains
  not retained by another environment in the checkout. Owner conflicts or
  unreachable configured gateway sockets set `gateway_routes_removed: false`
  and carry `gateway_withdrawal_error`. Projects that declare no gateway
  routes or run without a gateway daemon continue cleanly.
- `down` accepts optional `--expect-lease-id <ID>` and
  `--expect-lease-revision <N>` (`--expect-lease-revision` requires
  `--expect-lease-id`). When supplied, `down` verifies before stopping
  containers that the observed Barge lease matches `(id, revision, owner)` for
  the current checkout; any mismatch, absence, unmanaged profile, or read error
  refuses without stopping containers or returning another owner's lease,
  exiting nonzero with `backend_stop: "not_dispatched"` and `lease_fence`
  details in `error.details`. When verified, that exact `(id, revision, owner)`
  fence is carried into `container_return_if` on return.
- `down` returns only the Barge reservation observed before teardown, using
  its revision and owner to fence renewals. `barge_lease` reports `returned`
  with the `lease_id`, `none`, `unmanaged`, or `error` with the cause and any
  known `lease_id`. Post-teardown inventory, gateway, lease-fence, and
  reservation failures give a nonzero exit and preserve the
  `effigy.container.down.v1` report with `ok: false` in `error.details`. The
  backend stop and volume evidence still describe the work that completed.

`runtime_running` reports the backend (the Colima profile or Docker daemon), not
the stack. The `primary_service_exec_ready` probe, and its "runtime state may be
drifted" warning, run only when the stack's own project has a running
non-one-off container. A stack that was never started, or was cleanly stopped,
reports no probe even while the backend or a shared-service sibling is up; a
partially up stack still probes.

## Optional workspace mounts at creation

The operator-authorized Acowtancy feedback on 2026-10-11 requests that optional
workspace extra mounts be resolved for the actual container creation, after
preceding preparation steps, with an included-or-skipped decision diagnostic
at that boundary. Configuration loading must not describe a mount as skipped
by a container that has not yet been created. Required catalog-member mounts
keep their strict validation; missing optional sibling paths remain optional.

`container up` re-resolves the workspace mount spec after runtime and shared
service preparation, immediately before dispatching the primary Compose up.
Legacy string and structured mount forms keep their existing source, target,
and option meanings. Included sources are canonicalized through the existing
mount rewrite and boundary checks. A missing optional source is omitted from
that create spec; catalog members remain required. Policy, status, and doctor
loads do not emit runtime skip diagnostics. They may render a snapshot, but
that snapshot is not evidence about a later creation.

### Retired `compose_file`

Direct `compose_file` ownership is retired (Q-004). v0.15 read a `compose_file`
environment as project-layer catalog fragments for one release; v0.16 refuses
it. Ordinary policy resolution returns the actionable error that names
`effigy container migrate <name>`, and nothing else in the runtime reads the
Compose file. `effigy container migrate` is the only caller that renders the
retired declaration: it renders the old form through the translated fragments,
so its before/after comparison is a comparison of real renders.

The migration rewrites Compose-relative paths against the template's
`{{ repo_root }}` (build contexts, bind sources, `env_file`), names each
project volume `{{ project_name }}-<volume>` once for every service that mounts
it, and keeps published container ports. As in any catalog fragment, Prepare
assigns the host side unless `[host].ports` fixes it, and the publish address
applies; a gateway route keeps naming the container port. A declared
`[host].ports` mapping no service publishes is published by the primary
service. Generated Compose attaches `[host].mounts` to services that
bind the repo root, or to the primary service when none does, so the binds
direct mode only described now exist. Everything else a fragment cannot express
refuses with the offending key: top-level `networks`, `configs`, `secrets`,
`include`, `name` and extension fields; volume options; service `extends`,
`networks`, `network_mode`, `configs`, `secrets`, `volumes_from`,
`build.additional_contexts`; long-syntax named volumes; non-TCP or
non-loopback port bindings; Compose `$` interpolation; template syntax; YAML
merge keys. A fragment directory already on disk must hold exactly the
migration's bytes, or the migration render refuses.

Translated services carry generated-Compose identity: every service has the
`com.effigy.checkout` label (and `com.effigy.scope` with a runtime token), and
project volumes carry Effigy's volume labels. The first `up` after upgrade
therefore recreates a direct service, and the old `<project>_<volume>` volumes
are left in place and never adopted. Data, cache and reset commands now apply
to these environments.

`effigy container migrate [<name>]` is a Mutate command. It writes each fragment
(`service.toml`, `compose.fragment.yml`) and replaces `compose_file` in the one
checkout manifest file that declares it, preserving comments and unrelated
keys, then re-resolves and compares the render. A changed render restores the
manifest and removes the fragments it wrote. A foreign fragment directory
refuses before anything is written; a matching one is reused, so an interrupted
migration completes on retry. A key declared in a bundle refuses. JSON uses
`effigy.container.migrate.v1` with `environment`, `compose_file`, `manifest`,
`fragments` (`name`, `service`, `path`, `written`) and `render_unchanged`.
`effigy container eject` is retired with it: generated Compose stays internal
and `effigy container render` shows it.

Each shared service a bring-up ensures is its own wait: entering the next
service replaces the awaited subject and drops the previous service's event, so
a stalled gate, inventory read, render or Compose call never displays a
finished service's wait.

The route-registration stage polls the runtime for the declared gateway service
ports for up to 60s; its frame names the read in flight (`reading the runtime's
containers for the declared gateway service ports (attempt 2)`) and then the
blocker that read reported, with the service and domain when the detail knows
them, instead of holding the stage label. The work after a ready poll is
reported as its own stages too — confirming the primary container's binding,
resolving the declared routes against the published ports, writing the route
table, and, on timeout, reading the exited containers for the diagnostic — and
entering a stage clears the previous stage's blocker so a resolved one is never
shown against later work.

Readiness is Running plus the service's own health check. Its progress names
which of the probe's two runtime reads is running — the project's container
list, or the inspect of the container names that list returned, with those
names in the frame — because a stalled `ps` and a stalled `inspect` are
different waits. A read that fails keeps that identity: the retry frame and the
timeout diagnostic name the read, its probe number and, for an inspect, the
containers it was reading, and the `waiting_on` probe entry carries the same
facts as `probe` (`container_list` or `containers_inspect`), `probe_number` and
`containers`. A service whose health regresses after reporting healthy opens
a fresh step with its own attempt and last check output. The timeout diagnostic
reads each exited service's own last log line under a live step that names the
runtime container the read is issued against — an explicit Compose
`container_name` may differ from the service name — with its position in the
set, and reports a read the runtime does not answer instead of leaving the
finished probe on screen. A service that
declared `restart: "no"` and exited successfully is complete, not unready, so a
one-shot job does not fail the stack's readiness; a failed exit is unready. A declared environment health check that answers
a definite status line outside `2xx`/`3xx` is refused at once, naming the status
it observed and the primary container's own last output, instead of spending
the declared budget on an answer waiting cannot change (effigy#455). Only a
complete, well-formed status line is evidence: the probe reads one bounded
status line across partial reads, so a check that does not answer, that splits
its response, or that closes after a prefix keeps the budgeted wait instead of
reporting readiness or a mismatch it never observed. The container named in
that evidence — in the human diagnostic as well as `waiting_on` — is the one the
runtime's own row reports for the primary service, so a declared Compose
`container_name` is read and reported as it is rather than assumed from the
project and service names; when the runtime cannot name one, the diagnostic
describes the environment and its primary service instead of calling the
environment a container. The identity is carried from the readiness probe that
already observed that service, so naming it costs no second runtime read; only
when the readiness wait observed no services is one inventory read made, under
its own live step naming that row and its elapsed wait. The failed container's
log tail is the same kind of bounded runtime read, so it too runs under its own
live step, naming the container it reads and reporting when the runtime does
not answer it; the refusal then carries no tail rather than an unread one. The restart-policy apply after Compose names its own
stages as they start: the Compose declaration read, the runtime inventory read,
then the update, which may not be sent at all when no service qualifies. Each
listed container is updated only after its full ID, project, declared service,
canonical checkout and scope verify against the current policy, and a strict
inspection re-verifies it immediately before the update; the update names the
verified full ID, never the listed name. A foreign, replaced or unknown listed
container, including a sibling of another owner, receives no update and is named
in a warning; the selected service's own owned-binding check still refuses it
separately. A shared service's stack belongs to no checkout, so its listed
containers are proven by their own identity instead: the full ID, the shared
project, the declared service, the running state, and the
`com.effigy.shared-render` label equal to the render `up` just published. The
same strict re-inspection runs before the update. A missing, foreign,
stale-render, changed or ambiguous (more than one listed container of the
service) identity receives no update and is named in a warning; no path falls
back to a container name. A service's declared
Verbose lifecycle diagnostics emit `container_phase` JSON lines on stderr as
Compose, health waits, shared services, and gateway integration run. Each
event carries a Unix timestamp and monotonic elapsed time in milliseconds.
These diagnostics leave command result envelopes unchanged.

`restart:` always wins, `"no"` included; a service whose stack declares none
keeps running because `up` asks the runtime for `restart: unless-stopped` with
its own `update` once the stack is started (effigy#383), so a one-shot job stays
down and a service that stops after a VM restart, a Colima restart or a crash
comes back by itself. The rendered Compose file names no restart policy at all:
a policy there let nerdctl's restart manager settle a container between
Compose's create and start, which failed the create, and it would also make the
Compose config-hash depend on the policy Effigy applied. Effigy never probes exec readiness, hand-starts an exited service or
restarts one to repair it: an unlabelled, foreign or wrong-checkout primary
fails the owned-binding check, and a user's own `effigy exec` reports its own
error (a `working_dir` the image does not have fails that command, not `up`).

No path may stop, restart or recreate an environment's containers while a
run holds that environment, except that run's own stop. A bring-up that a live
run holds is not applied: it attaches the requesting runs to the running stack
and reports the holder and that the edit applies on the next up, so an edit is
never silently skipped. A holder list that cannot be read is unknown, not held:
the bring-up warns and applies (Q-011). The environment
reconciler makes this structural ([053](053-environment-reconciler-contract.md)):
every stop, restart, recreation, reset, handover and idle stop is a transition
that owns the environment's gate and needs a permit, refused while any live or
unknown holder remains. Runs hold an environment through the hold API: task
activation, `exec`, shells and data commands hold through a session run; a
managed run is attached by its lifecycle's bring-up. A holder's own stop is
exempt only once that run is settling. Gates are host-only (R1): Effigy inside
a workspace container holds no host gate, and host actions run in the host CLI
(contract 052 §8).

A bring-up under live holders keeps the running generation and applies a
changed render once they end. Lifecycle EXIT traps, including inline-workspace
traps, only write lifecycle state. Runner finish owns exactly one down per
managed stop; parent death gives an orphaned lifecycle shell no teardown
authority over a successor.

A judged-failed managed predecessor is settled by the kernel when its successor
is admitted; its environment is not torn down, and the successor's bring-up
reconciles whatever stack it left. Handover first ends known bound owners
through `effigy <task> stop` and waits for their complete settle, then runs a
handover transition of the losing environment, which refuses while any other
run still holds it.

An Effigy invocation that already runs inside its own workspace container
(`EFFIGY_INTERNAL_CONTAINER_HANDOFF=1`) never calls host runtime commands.
`container shell --command`, `container exec`, and `exec` resolve the policy
and working directory from the filesystem only and execute the requested
command directly where the caller already is; a bare `container shell`
opens the login shell locally. No `colima`/`nerdctl`/`docker` probe, no
workspace effigy refresh, and no owned-binding recheck runs from inside —
the marker is only ever set by Effigy's own compose exec into the target
service, so the local container is the requested one by construction.
Task routing, suite targeting, and workspace-shell handoff already stay
local under the same marker; this closes the remaining exec surfaces.
The opt-in bounded shell takes the same local path with its absolute
deadline and stream caps intact, rendering the same bounded-exec schema
without discovery, hold, or workspace-user fallback phases.

Ordinary workload entry gives the selected service's owned-binding observation
(runtime inventory followed by strict inspect) a bounded 15-second window.
The initial workload exec probe then has its separate two-second window; the
existing post-restart probe remains 15 seconds. Final ownership rechecks before
ordinary native exec also have a 15-second bound. This allows Colima transport
hops to complete without spending the workload probe window on initial binding.
Only the selected service is inspected to acquire that binding, and every
effect still rechecks and targets its retained immutable full ID. An explicit
caller absolute deadline bounds verification and execution unchanged: no fresh
phase allowance extends it. Unavailable or foreign ownership still refuses;
the longer observation window grants no restart or successor-adoption authority.

The stopped-inclusive project inventory (`runtime ps --all`) used by task
preparation and owned-service recovery is label-filtered to the Compose project
and retried once, after a short backoff, only when Effigy's own observation
bound expired. It is a read-only observation, so the retry cannot duplicate an
effect; a second timeout, a refused runtime, a parse failure and a non-timeout
failure are all returned unchanged. Two timeouts name the failure as a runtime
inventory admission failure: the task did not run, and the message points at
`container status` and the task's host route where the repository defines one.
No assertion, timeout budget or ownership requirement is relaxed.

The up diagnostic and detached JSON report describe only the Compose create
spec decision and whether the Compose up command succeeded. They identify
included or absent source/target pairs and report runtime mount verification as
`not_performed`. Compose command success does not prove that a new container
was created, that a running container was recreated, or that the runtime
applied a mount. An unreadable source or one removed after the presence check
fails closed. Effigy does not create missing host paths to satisfy an optional
mount. This ruling changes no scheduler credential or admission boundary.

## Managed host listener routes

`[[containers.<name>.host_processes]]` may opt a process into Effigy's
language-neutral listener contract. The manifest selects the process, bind
address, HTTP readiness request and browser route. Effigy gives the listener
its address, verifies that it answers, and publishes the route. An ordinary
server that listens on the `HOST`/`PORT` it receives needs no Effigy-specific
convention: the answering port is the whole readiness and ownership story.

```toml
[[containers.web.host_processes]]
name = "frontend"
run = 'exec ./scripts/start-frontend'
cwd = "."
restart = "on-failure"
restart_delay_ms = 500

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

`readiness.timeout_secs` bounds only the wait after the listener's port first
answers; a child still building has not opened its port, and the supervisor's
own readiness budget starts when it does. The container runtime-observation budget
does not bound host listener startup. The activation keeps its
owning supervisor clients and waits for each listener's verified readiness or
actual failure before returning. An eligible listener can launch while another
listener is still becoming ready. Each `depends_on` edge still requires the
named listener's verified readiness and published route before launch.
While the port is closed it prints progress at a fixed interval and carries
the child's own output tail, bounded and with secret-shaped values redacted,
so a long build is never a silent count. Progress uses the
supervisor's last probe observation. A socket that accepted a connection but supplied no HTTP status is
reported as waiting for the declared HTTP status, with its readiness clock
running. A later connection failure does not reset that clock. A record with no
probe observation makes no closed-port claim. A listener that answers the
declared readiness request with a different status is refused as soon as that
answer is observed.
The refusal names the status it answered, the status the manifest required and
the same bounded child-output tail, and the declared budget is not spent on a
question the child has already answered: a `500` where `200` is required ends
the start, it does not wait out `timeout_secs`.

A start whose checkout JavaScript install disagrees with its own lock is
refused before any managed host process runs. When the manifest declares
`[package_manager].js`, Effigy compares each declared dependency's installed
copy against the version the checkout's lock resolves, for the package root at
or above each process's working directory and along that package's own
resolution path. The refusal names the dependency, the installed and resolved
versions, and the preparation that fixes it: the manager's frozen install and,
when `[bootstrap].setup` is declared, `effigy bootstrap`. Only proof refuses:
a lock format this build cannot read (the binary Bun lock, pnpm's and yarn's
locks), a package in the machine-local `effigy deps link` ledger, and a
dependency with no installed copy at all are left alone. An install that never
ran stays the `doctor --deep` missing-install finding rather than a start
refusal, because a checkout may keep its JavaScript install beside the
container that runs it.

For Bun's text lock, the compared resolution is the one visible to the
importing package. Bun records a non-hoisted resolution per importer under
`<importer>/<dependency>` in `packages` (the importer is the workspace
package's name for a direct dependency, and may itself be scoped), beside the
plain hoisted entry other importers resolve. A package root with a scoped
entry for a dependency is compared against that entry; a package root without
one falls back to the plain root resolution. A scoped entry that resolves to
something other than a plain registry version (a `workspace:`, `link:`,
`file:` or git specifier) carries no comparable version and is left alone,
exactly like an unrecorded dependency.

A terminal `stopped` lifecycle observation ends an in-flight readiness wait immediately.
The supervisor's process identity can remain observable as a Linux zombie after
stop; that does not make the listener still starting or spend its readiness budget.

## Host file-event relay lifecycle

`[containers.<name>.host].fs_events` resolves to one relay per environment.
Shorthand accepts `"auto"`, `"on"` or `"off"`; table form fields are `mode`,
`paths`, `ignore`, `debounce_ms` (100 ms by default) and `services`. Empty
`paths` selects all writable bind mounts, empty `services` selects all eligible
services, and custom ignore patterns extend `.git`, `node_modules`, `vendor`,
`target` and `.effigy/runtime`.
The process that holds `.effigy/runtime/fs-events/<container>.lock` is the only
watcher, and it writes `<container>.json` beside it.

- Attached owners (`dev` with a client, foreground `container up`, interactive
  `container shell`, `workspace`) hold a session relay. It stops when the
  command ends, and before that command's own environment stop.
- Only a successful detached `container up` with explicit `on` starts a
  stack-owned relay: a kernel-supervised host process under the reserved name
  `__fs-relay`, outside the declared `host_processes`. `auto` detached starts
  none and removes a leftover one.
- `down`, `reset`, handover, idle stop, `retire`, project teardown from a known
  checkout and a failed `up` stop the stack relay before containers are removed.
- `dev` under `auto` needs a client on a terminal; other managed tasks relay
  only under explicit `on`.
- A relay that cannot start or stop is a warning. It never fails or blocks the
  container operation.
- `container status --json` always carries `fs_events`: `mode`, `state` (`active`,
  `reconnecting`, `inactive`, `noop`, `interrupted`, `unknown`), `reason`,
  `owner`, `pid` and `targets`. The field is additive to
  `effigy.container.status.v1`. `doctor` reports the same state, warns on a
  Colima profile that also sets `mountInotify: true`, and warns on an
  unsettled stack relay run. Effigy's managed Colima profiles (`effigy`,
  `effigy-release`) default to `mountInotify: false` on create, recreate, or
  next start. On interactive hosts, when an already-running managed profile
  still has `mountInotify: true` and 0 running containers, Effigy migrates it
  automatically with a clean stop and restart before bring-up; it never
  interrupts running containers and never restarts a running profile from
  non-interactive or CI callers. A per-profile advisory `flock` serializes the
  idle `ps -q` check and `colima stop` against concurrent cooperating Effigy
  admissions and bring-ups. Barge's Colima module holds that lock in
  `$COLIMA_HOME/.effigy-profile-locks`, and it owns the managed-profile
  lifecycle these rules describe. Colima offers no atomic stop-if-idle primitive, so
  non-cooperating external invocations (such as direct `colima nerdctl` or
  pre-upgrade Effigy processes) during that brief window are an accepted
  limitation.

### Relay architecture and loop prevention

The host watches only runtime-observed, writable bind mounts that match the
policy's declared mounts. `paths` narrows those roots; `services` selects
receivers. The relay sends each changed guest path over a persistent runtime
exec stream, grouped by target container, and uses a per-environment lock and
record under `.effigy/runtime/fs-events/` so there is only one owner.

On VM backends, services share a guest kernel and a shared host mount needs one
target; duplicate paths are deduplicated, preferring the primary service. On
per-container-VM backends, each container has its own kernel, so the same host
path fans out to each selected container. Runtime-observed container IDs keep
each stream bound to its verified running service.

The guest loop signals a host change by applying the file's existing mode with
`chmod`, producing a guest `IN_ATTRIB` event without changing permissions. Two
filters prevent relay feedback: the host watcher forwards create, data, rename,
and remove events but drops metadata-only events; it also excludes
`.effigy/runtime`, where the relay writes its own records and stream state.
Watchers that ignore `IN_ATTRIB` may therefore miss the guest-side signal.

## Per-route exposure

Exposure is decided per declared route target, not per activation. `up`
registers the container's own verified routes first, then starts host
listeners in `depends_on` order, and each listener publishes only its own route
after its own readiness. A listener that never reaches readiness withholds
exactly its own route: the container's published routes, and every other
listener that did publish, stay exposed, and no unrelated route is withdrawn
with it.

After a TLS route is registered, `up` performs one advisory reload check and,
when the gateway confirms that route's certificate is loaded, one TLS
handshake. A pending reload records that route's exposure as `pending`; a
failed status read or handshake records it as `unverified`. Either state adds
one warning with the route and recovery commands, but neither refuses or rolls
back workload activation. Successful checks are `verified` and silent. The
detached `up` JSON `gateway_routes` rows and `container status` expose the same
per-route `exposure` field; status reads the gateway's current live route view.

The gateway's single route-reload worker is signalled by endpoint-store
filesystem events, coalesces a burst into one observation, and applies the
whole committed snapshot while refreshing SNI certificates. It checks every
route in the snapshot; each acknowledgement polls that route's own live view
entry. There is no debounce. If an event is missed, periodic re-observation
recovers within 250 ms, rather than the former 5-second interval that could
outlast the post-registration check's 4-second reload window.

A detached `up` still fails when a listener is withheld, and it reports the
partial exposure instead of one blanket verdict: the text and JSON name the
routes that are published, the listener whose route is not, its observed status
where there was one, and the bounded, redacted child-output tail. That tail's
window starts on a line boundary whenever the line begins within a bounded
context read behind it; a line whose `key=` marker sits outside that context is
dropped whole rather than printed with a value the redactor can no longer
recognise. The failure
is never phrased as an activation whose readiness and exposure are unverified,
because the activation settled. A process whose `depends_on` listener was
withheld does not start and withholds its own route too, naming the dependency
that never became ready. That decision is this activation's own: a dependent
reads it before observing a listener generation, so a chain `A -> B -> C` settles with
every route withheld instead of waiting for a record a skipped process never
wrote, and a non-listener at the end of the chain is not started either. A retry
after the listener recovers publishes that listener's own route and leaves the
container's routes exactly as they were: a route is replaced only by its own
owner, so a retry never duplicates another target's route. An uncertain
container identity still publishes no route at all, because the readiness wait
refuses before any route write.

The current dependency declaration takes precedence over a previous generation.
If this activation withholds a dependency, it settles the dependent's exact
owned run before reporting its route withheld, even when that run started
without the dependency. A dependent without a listener also has its previous
run stopped. An incomplete stop remains a settlement refusal; it cannot become
a claim that the route was withheld.

The container runtime-observation budget bounds container observations, not a
host child's build or readiness. Host startup remains synchronous: the
activation retains custody while a child builds, then its declared
`readiness.timeout_secs` bounds the wait from the first accepted connection.
A child that never opens its port keeps waiting while it is alive;
`effigy container <NAME> down` can interrupt it because the readiness wait
holds no environment gate. There is no pending success or late route claim:
only verified listeners are reported exposed, and every actually failed or
withheld generation is **settled before the command returns**, under the same
fenced kernel stop `down` uses. An explicit restart or later `up` retries it.

This settlement also applies to definite listener failures with a restart
policy. A supervisor that failed before spawning its first child cannot be
detached while waiting for an `Active` event it never emitted. A withheld
supervisor is stopped, so a retry cannot publish after the partial-exposure
report; an explicit restart or a later `up` retries that listener.

A supervisor that fails to start is an activation failure in its own right,
whether or not any declared process carries a listener (effigy#559). The
bring-up refuses in attached and detached modes alike and names the process
and its cause; it never reports success while a declared workload's
supervisor never started, and a plain workload's start failure is never
demoted to a warning only the detached supervisor's own output would carry.
The same refusal applies when the supervisor starts and the kernel refuses
the first generation before exec: a plain workload never reaches `Active`,
and the bring-up names the process and the kernel's key-only cause instead
of reporting success while that run settles failed (effigy#574). An ordinary
later application exit or readiness failure happens after `Active` and is
not this seam. A withheld or failed listener keeps the partial-exposure
semantics above; this sentence covers the start seam those reports already
name for listener-bearing environments.

On each `up`, Effigy considers host processes in resolved dependency order.
Listeners that can start proceed without waiting for unrelated readiness.
Plain host processes wait for earlier entries to settle and hold later
entries until their own launch settles. A plain process with `background = true`
waits for its declared dependencies without holding unrelated later entries;
it does not act as an ordering barrier. Listeners cannot set `background`.
Supervision and shutdown remain unchanged. Each process's previous owned
generation is settled before its successor launches.
A listener is included in `exposed_routes` only after that successor verifies
the current readiness request and publishes its declared route. An independent
listener can start before another listener's readiness succeeds or fails.
A withheld dependent's previous generation is settled under the dependency
rules above.

The child receives `EFFIGY_MANAGED_HOST_LISTENER_BIND`, `HOST` and `PORT`, and
the process's own `EFFIGY_HOST_PROCESS_PUBLIC_URL` and
`EFFIGY_HOST_PROCESS_INTERNAL_URL`. `HOST`/`PORT` are the listener's own address:
they replace an ambient value inherited from the caller's environment, because
a process reading them must bind the port the published route targets. Only a
value the manifest declares outranks them.

A declared port is the manifest's own: it is used untouched, is never reserved
and must be bound exactly, and a port another process already answers fails the
start naming that port. A `bind` whose port is `0` asks Effigy for one: before
any child launches, Effigy takes the address this process last published (so a
restart or a re-`up` keeps every `internal_url` a dependent resolved) or, when
there is none, asks the OS for a free loopback port; the child receives the
result as its bind, `HOST` and `PORT`, and the `internal_url` fact carries it.
There is no port range and no endpoint-store reservation behind that choice,
and nothing is recorded beside the listener's own state file.

## Host process environment

A host-process `env` value is literal text plus `${...}` references resolved
from declared environment facts; `$${` writes a literal `${`. Names are
validated when the container policy loads and an unknown name fails with the
offending `env` key and the valid names. Values resolve when the process
starts, after Prepare assigned published ports and after every declared service
reported ready. The references are `${service.<name>.host}`,
`${service.<name>.port}`, `${route.<domain>.public_url}`,
`${host_process.<name>.public_url}`, `${host_process.<name>.internal_url}`,
`${domains}`, `${apex}` and `${gateway.https_port}`. A value that is not
knowable yet (an unassigned published port, gateway TLS that is not configured)
fails at start rather than guessing.

Each process also receives the active gateway's CA in `EFFIGY_GATEWAY_CA_FILE`.
`NODE_EXTRA_CA_CERTS` and `SSL_CERT_FILE` are filled in only when the operator
has not exported them and the process does not declare them, so an operator
trust store is never replaced. The gateway contract records which runtimes read
which variable and why. Effigy reads no adapter report: only the listener
address answering publishes the route, and the report path is a write-only
courtesy for shipped adapters, removed when the generation stops. A child that
binds a different address never answers the one it was given, so its generation
stays in the no-deadline phase until that child exits, and the failure names
that address, the readiness request it never answered and the exit code.

Routes publish to the caller's private gateway when
`EFFIGY_GATEWAY_PRIVATE_STATE_ROOT` selects one, and otherwise to the shared
operator gateway. A private root keeps its ownership and permission checks on
every use; the shared gateway directory is the operator's own state and is not
validated as a private root. Route claims, generation binding and owner-checked
withdrawal are the same in both.

See [gateway legacy upgrade and recovery](../architecture/034-gateway-legacy-upgrade-recovery.md)
for the v0.16/v0.17 migration available through v0.21.

A private root's directories are owner-only (`0700`) and its files deny group
and other writes. Creation paths state that mode instead of inheriting the
process umask: the state root's subdirectories and a created gateway parent are
made owner-only explicitly, and the `mkcert` subprocess that writes the CA, the
CA serial file and each certificate pair runs with a child-scoped umask, so a
Linux caller's default `0002` cannot leave group-writable state that Effigy's
own validation then refuses. The files it leaves are pinned to `0600` before
validation. The refusals themselves are unchanged: a pre-existing group- or
other-writable file or directory, a symlink, or a foreign owner is still
refused rather than repaired.

Gateway route publication and withdrawal write the owner-checked route table
without gating on daemon identity. Managed startup reuses a running daemon and
warns when its build differs; only positive absence starts one. An unavailable
observation warns and proceeds without starting a second daemon. Replacement
belongs to explicit `gateway down` / `gateway up` or `gateway restart`. On an
interactive terminal a managed start or `gateway up` asks once whether to
reload a daemon on another build; a non-interactive run, `--json`, CI or a
fixture/test process never prompts, never reads stdin and never replaces the
machine gateway. Fixture commands require a private root, including stops.

`gateway restart` is one operator action: it is recorded as the `up` event that
requested the replacement, with its cause naming the stop it performs.

Every operative `gateway up`, `gateway down` and `gateway setup` action appends
one bounded event to `gateway.stderr.log` in the gateway state directory it
targets, when it starts, so an action that then refuses, finds nothing to do or
fails is attributable too. Recording appends to the log the gateway already
keeps and never creates its directory, so an `up` or `setup` on a machine
without gateway state stays read-only. Kernel custody settlement appends the
same record for a machine gateway stop it performs. The event is written at the
command boundary and nowhere else: the shared gateway lifecycle (`operator::up`,
`operator::down`, the signal helpers) appends none, so a `setup` step that starts
or stops the gateway emits its single `gateway_setup` event and nothing more, and
a task run that starts the gateway in-process is recorded with the cause
`managed gateway start` rather than as an operator `gateway up`. One action is
one record, and a replacement or a migration stop stays attributable through the
`up` or `setup` action that requested it. An event carries only what a consumer
uses: `event`, `action`, `pid`, `caller`, `cwd` and `cause`.

- `caller` is the fixed identifier `effigy`; process arguments are never recorded.
  It is the one attribution field: no ancestor is walked, no controlling
  terminal is resolved, no argument token is classified and no environment
  variable is read, so a password pasted into an argument or a marker variable
  is never at risk and no process-table read can delay the action.
- `cause` is the bounded reason the action ran, such as `route table empty for
  300 s` or `managed gateway start`. A control byte is replaced, so the record
  stays one line.

This record is diagnostic evidence only. It never authorizes, refuses or
delays an operator action, and an unavailable log never fails one. The
elevated child of `gateway setup` writes no record, because root would own the
operator's log file; the operator's own invocation records the action and its
chain already names that child.


Dependencies use `depends_on` and must name a declared managed listener. They
start after that listener is ready. A dependent process receives
`EFFIGY_MANAGED_HOST_<NAME>_INTERNAL_URL`, `_PUBLIC_URL`, and
`_GENERATION`; `<NAME>` is ASCII-uppercased with punctuation converted to
`_`. Effigy reserves the `EFFIGY_MANAGED_HOST_` prefix. If a dependency
restarts or loses readiness, Effigy stops the dependent generation and starts
it with the current endpoint values.

After manifest resolution, host policy rendering builds one in-memory kernel
`objects::Closure` containing
Original and effective declarations, Compose inputs, generated Dockerfiles/configs,
shared-service Compose, workspace
and DNS rewrites, and inline workspaces. It writes no files, Git exclusions,
scope tokens, ports or loopback addresses. The render's digest determines its
prospective `~/.effigy/state/objects/<digest>` path. An unprepared scoped checkout
uses an explicit `-wt-unprepared` or `-ec-unprepared` project suffix and never
queries its primary checkout's project. Prepare establishes its persistent token
and resolves the final isolated identity.

Manifest resolution reads per-checkout source pins and immutable bundle source
generations (contract 020). Observe never acquires the source cache lock or
fetches a bundle. Existing materialized bytes remain readable during migration;
Prepare imports them, host Prepare paths refresh a stale pin, and
`effigy bundle sync` explicitly updates selected pins.

The Prepare stage of `up` and other Mutate commands publishes through kernel
Objects under the environment owner gate. Published files and directories keep
Effigy's private modes (0600 and 0700); the digest proves integrity.
A rendered input names the generation's other files relatively, and Compose
resolves them against its project directory — the directory of the invocation's
first `-f` input — so no Effigy value is interpolated into the stack and no
container environment carries one. Internal policy readers resolve those
relative inputs to the generation's own paths before parsing bind syntax or
estimating mount budgets; the immutable file bytes keep the relative spelling.
Relocation visits Compose file references; commands, environment and config bodies
stay literal. Reports derive input names in invocation order, including overrides.
A shared service belongs to no checkout, so it is not part of a generation. Its
Compose input and every file its fragment binds (MariaDB and Postgres init SQL)
are published at one machine-wide, content-addressed directory under the Effigy
home — `<effigy home>/shared-services/<project>/<digest>/` — with absolute bind
sources. Its digest covers relative file references before their absolute binding.
Those files are published at mode `0644` inside traversable `0755` directories, up
to and including the `shared-services` root: the container's own non-root user
reads them through the bind mount, so the host umask never decides that access
(a `0077` umask otherwise left MariaDB's entrypoint unable to read its init
SQL). Nothing above that root is changed, so the Effigy home keeps the user's
own modes.
Two checkouts with the same shared declaration therefore hand Compose
byte-identical input at the same absolute path, and its config-hash does not
change with the checkout. That render also names itself on the service it
creates (`com.effigy.shared-render`). `up` reads the label from the runtime: a
shared container from another render is stopped and removed before Compose
creates the new one, so its published host port is never held twice, and its
named data volume is kept. An unchanged shared container is not touched. One
machine gate per shared Compose project serialises the ensure, so two checkouts'
`up`s never interleave a replacement. Gate or inventory failure refuses before
publication or runtime mutation, even when the render is present. Invalid UTF-8,
incomplete rows or mismatched project labels make inventory unknown; a valid
empty inventory permits first creation. Replacement stops each stale container before
removing it; a failed stop prevents removal and apply. Every runtime call is
bounded, and a refusal names its exact phase. The render is published by that
ensure, not by `prepare`, so a vanished directory is seen before it is restored. A
container whose own render directory is gone (its `<project>/<digest>` the
runtime labels it with) refuses the ensure before any publish, stop, remove or
Compose call, and the refusal names the container. The container and its named
data volume are left as they are; the operator removes that exact container with the runtime's `rm -f`, and a re-run
of `up` publishes the render and creates the service on the preserved volume.
A container whose render is present and differs from the current one is
replaced as before, and a missing render with no container is created.
`build.dockerfile` is the one relative input Compose reads against the *build
context* rather than the project directory, so a catalog Dockerfile is rendered
inline as `dockerfile_inline` from the generation's own content: the stack names
no path outside the generation and a copied or moved checkout renders the same
image.
`container up` renders once: the creation load allocates ports, prepares every
mount source and publishes the generation, and every later stage and the apply
use that one policy. A task's environment ensure runs the same apply as
`container up` — the same shared-service start, the same secret delivery and the
same Compose arguments — so alternating the two paths recreates nothing.

Prepare establishes owned mount directories before
admission, so creating a cache cannot change canonical bind paths afterward.
Relative user build contexts, mapping- and sequence-form
`build.additional_contexts`, and Dockerfiles keep their Compose meaning. A
relative additional context is rewritten against the file that names it, so
Compose does not resolve it against the generation. Remote and already-absolute
values stay as written. A mapping-form `service:<name>` named context stays as
written; sequence form still rewrites that value. `compose.override.yml` inputs are copied into the closure. Existing mutable generated files are not imported
or rewritten; the next Prepare renders their replacement automatically.

`effigy container render [<env>]` is read-only and prints every closure file,
its generation path and digest. The path may not exist before Prepare. JSON
uses `effigy.container.render.v1` with `environment`, `path`, `digest`,
`compose_files`, `environment_variables`, and `files` (`name`, `path`, `content`).
`environment_variables` stays in the contract and is always empty: a render
hands Effigy no value to interpolate.
Missing allocated ports remain explicit placeholders until Prepare. Scope
queries also leave an unprepared checkout's identity absent. Logs discover the
selected backend's service container directly, including stopped containers,
without opening an unpublished render. Activation stages share one prepared
policy snapshot and return it to exec, deferred tasks and workspace handoff,
so later commands, probes and holds use its final identity and paths.

Detached admission pins the kernel's desired object reference and verifies its
complete immutable closure; it never fingerprints mutable declarations and
renderer outputs, and it writes no receipt file. The environment record
([053](053-environment-reconciler-contract.md)) holds the object reference the
environment points at, and every Prepare publishes a new desired generation.
Canonical checkout identity and scope remain fenced,
including a checkout moved behind a symlink. Attached workflows use the same
immutable render path. Execution-only workspace builder recovery compares fresh
source render references against the running stack.

Reset and bootstrap fresh-session teardown resolve Prepare inputs and publish
the selected generation before planning Compose or removing generated images,
including on fresh checkouts and after declaration changes. A scoped checkout without a runtime identity performs
no reset effects and does not mint an identity. Every Compose spawn, including
shared-service startup, supplies its immutable generation root to the child.

Reset then drops only the selected environment's object references through kernel
`Objects::reset`; physical reclamation is kernel retention's responsibility.
Sibling environment references survive.

After a Colima stack teardown, Effigy asks the guest to sync and drop its
caches unless the caller passes `--no-vm-cache-drop` to `effigy container down`
(including `<NAME> down` and `down --global`), `effigy container reset`, or
`effigy container [<NAME>] up`. On attached `up` the flag covers configured
session-exit teardown and teardown after an interrupted or failed activation.
When `--no-vm-cache-drop` is set, container stop, gateway route removal, lease
release, and volume handling proceed normally while the guest `drop_caches` call
(and its `virtiofs_release` timing phase) is skipped so other workloads on the
shared Colima VM keep their page cache warm. Managed-run settle release
(`release_managed_environment`) propagates `no_vm_cache_drop` through the same
`down` path rather than hardcoding a cache drop. `down --project --profile` does not
run the guest cache drop in any mode. When omitted, the default cache drop stays
unchanged. The cache command starts from `/` on both the host and guest so
Colima's working-directory forwarding does not reopen the checkout. The guest
cache drop must clear page cache, dentries and inodes (write `3` to
`/proc/sys/vm/drop_caches`), not only dentries and inodes (write `2`). The
working hypothesis for the residual host descriptors under each
`.effigy/state/objects/<digest>` generation (effigy#1429) is that cached guest
page-cache pages pin the inode, so the guest never sends FUSE FORGET for the
render files Compose read and the host Virtualization process retains their
descriptors and parent-directory descriptors. The pinned `barge-containers`
rev (`27c8d4f4`) runs `echo 3`, which meets this requirement. The repro
(`host-test-db-exec`) still needs to confirm that the host `lsof` handle count
stays flat.
On macOS, a bounded check looks for open checkout descriptors in the
Virtualization service identified by the profile's Lima disk. Confirmed
survivors warn on stderr with the PID, a count, sample paths and the recovery
command `colima restart <profile>`. Effigy leaves the VM running and preserves
the teardown result and JSON stdout when this check is unavailable.

### Exact backend and resource adoption

Every Compose, volume and data action targets one exact backend, resolved in
this order: `EFFIGY_COMPOSE_BACKEND` for the invocation, the environment's
kernel `resources` row, the user preference, then the driver default. Prepare
records the engine, its context (the Colima profile, or `DOCKER_CONTEXT`/
`default`) and the source that chose it in the same owner run that publishes
the desired generation, before any engine effect. The v0.14
`.effigy/runtime/compose/.effigy-runtime.json` file is no longer read: an
upgrader whose only engine evidence is that file names the backend with
`EFFIGY_COMPOSE_BACKEND` before the first destructive or data action, and the
file itself stays untouched on disk. A record Effigy cannot read is `Unknown`:
activation may fall through to the next source, but volume and data actions
refuse until the backend is named, and Prepare records nothing from a guess.
`container status` reports `backend_source` (and `backend_unknown`).

Volume actions run on the environment's endpoint: `docker`, or its Colima
profile. The profile name no longer implies the engine; the exact backend
chooses the endpoint, `EFFIGY_COMPOSE_BACKEND` never redirects the Docker
endpoint, and shared services start on the dependent environment's backend.

Before Compose mounts or removes named volumes, Effigy lists the selected
runtime's volume names and inspects every existing name the operation targets.
An unreadable listing, incomplete inspection, or unverified owner refuses
the effect. A volume's `com.effigy.repo-root` or `com.effigy.checkout` label
must resolve to the current checkout. A missing owner directory still names
the owning checkout. With no checkout label, the exact Compose project label
on a declared volume is accepted for compatibility with older Compose-created
volumes. The existing Effigy project, managed, and volume-name labels also
identify a legacy managed volume. Equal names alone never authorize reuse.
`share_runtime_identity = true` allows mounting volumes of the declared shared
project across checkouts. Reset still requires checkout ownership before
deleting a checkout-labelled volume. Machine-wide shared services keep their
own Compose projects and volumes.

Host-shared named volumes are outside checkout ownership. A workspace mount
declares its named volume's owner, and the render carries the resulting names
into the policy (`Rendered::shared_named_volumes`), so ownership never infers
the classification from a volume name. A workspace mount table's `shared_volume`
declares it for the named volume the manifest names; a shared Composer home, for
example, is one such declaration, never a catalog default. A host-shared volume
enters the rendered workspace Compose as an external volume, whether or not the input already
declares that source: the mount uses the compact platform name and the rewrite
keeps the injected source definition beside it, so both names are the
machine's. Compose therefore never creates, relabels or deletes it, and an
activation creates it host-wide when it is missing. The ownership check skips
every name the render reports for it, for reuse and for reset alike: no
checkout labels, verifies, prunes or removes it — including a raw-source-name
volume an earlier release created — and a reset's `down --volumes` cannot take
state every other workspace uses (effigy#1368).

A workspace data volume is stricter than a declared Compose volume: the same
volume is shared across a checkout's worktrees and borrowed by a `data_from`
peer, so it must resolve a checkout label even when its Compose project label
matches. `container up` creates it with Effigy's labels before Compose mounts
it. A volume that does not resolve one — typically created by an older Effigy
release whose Compose backend applied only its own project and volume labels —
refuses with guidance that names the runtime removal, because Effigy never
adopts, relabels or deletes unproven volumes. `reset --wipe-data` refuses it
too; the operator migrates or discards it on the runtime. Foreign-checkout
volumes keep their existing "belongs to checkout" refusal and are never
removal candidates.

A managed volume is adopted for data transfer, cache pruning, or explicit reset cleanup
only when Effigy's labels prove it: `com.effigy.managed=true`,
`com.effigy.project` naming the environment's project and
`com.effigy.volume-name` naming the volume. Data-preserving reset and cache prune remove only
such volumes; a same-named lookalike is reported and left alone, and data
import and export refuse it. Transfer into a fresh volume applies Effigy's
ownership labels before the runtime mounts it. A listing or inspection failure is an error,
never an absence (contract 052 R3). Profile-wide cache prune additionally
requires `com.effigy.persist=false` and an absolute `com.effigy.repo-root`
whose absence can be verified. If `com.effigy.checkout` is also present, that
path must be verifiably absent too. Cleanup keeps volumes with missing
repo-root labels, relative or unreadable paths, or existing checkouts. An
absent checkout under `/Volumes`, `/mnt`, `/media` or `/run/media` requires
evidence of a mounted filesystem beneath that directory. A volume mounted by a running or stopped container or
a running container for its labelled project also protects the volume.
The inventory lists Effigy's `efv-` candidates and reports a cache it cannot
classify as `unknown`. Names and contents confer no removal authority.

Global orphan prune requires a volume's own Effigy management, disposable
persistence and missing checkout labels. An orphan list may also identify
volumes a readable checkout no longer declares. It checks declarations under
both their original and compact runtime names and keeps unresolved ownership
out of the orphan classification.

Global cache and volume cleanup and repo-scoped dormant cleanup evaluate
container listing, mount inspection, volume listing and volume inspection on
each endpoint. A failure in any of those probes prevents all removal on that
endpoint. An explicit in-use removal refusal is reported as `volume-in-use`
and cleanup continues with later volumes on that endpoint. Other removal failures
stop further removals on their endpoint and are reported as `volume-remove`. Partial cleanup exits 1 after processing the
other endpoints and includes `complete: false`, `failures` and the removal
report in JSON `error.details`. With no readable target, the command fails
before removal. Unresolved checkout ownership keeps the affected volume and
is reported as a warning in global prune. Dormant prune uses its own checkout
verification and reports unverified candidates by count.
Global cache list targets one endpoint and exits 0 when it can read that
endpoint, with `result.complete` and `result.failures` recording any gaps in
discovery elsewhere.

Repo-scoped `container volume prune --dormant` checks the volume's own
`com.effigy.repo-root` and `com.effigy.checkout` labels on the endpoint that
reported it before removing it. At least one label must resolve to the current
root or checkout, respectively, and all present checkout labels must agree.
Project matches and inferred ownership are read-only inventory signals.
Prune preserves in-use and persistent volumes. Explicit
`--global --orphans` uses the global orphan policy (effigy#1324).

Repo-scoped volume prune reports `persistent_skipped_count` and
`unverified_skipped_count` as aggregate JSON counts, without identifying
unverified volumes. These repo-only counts are separate from `skipped_count`:
an in-use volume with unverified ownership is counted as unverified rather than
included in `volumes` or `skipped_count`, to avoid exposing its identity. A
`disappeared_skipped_count` records candidates absent from the recheck. Rechecks finish before removal begins, and an inspection failure
protects all candidates on its endpoint. A non-forced runtime removal still
decides whether a volume acquired after the recheck can be removed.

The focused `test:containers:generations:cli` proof snapshots bytes and filesystem
metadata around status, hosts, scope, plan, render and logs for a migrated `compose_file`
and pinned bundles. The operator-only `test:containers:generations:consumers`
selector requires Python with PyYAML and the cbs/Acowtancy checkouts. It archives
the pre-cutover main renderer into a private temporary fixture, copies the
consumers' evaluated inputs, bundle bytes and host configuration, imports those
bytes through source Prepare, then compares normalized Compose with the pure
CLI's render of the same pins. It never updates a real consumer or its cache.
Engine tests cover concurrent render/publication with admitted readers, refused
admission preserving the desired reference, and reset preserving its sibling.

Every bring-up is one apply: `compose up -d --build --remove-orphans`, with no
recreate flag, from one render. Compose recreates exactly the services whose
rendered configuration changed; an edit to an image, environment or mount is
applied by the next `up`, with no `down` first. A failed or interrupted `up`
leaves nothing to clean up: the next `up` reconciles from what is actually
running. A live run holding the environment keeps the running stack and is
attached to it; it is never recreated under.

When the record holds no applied render and the backend project owns no
container, network or volume, `container down` is a no-op that renders nothing
and calls no Compose. A stop of a never-activated render still renders and
interpolates with the teardown-only value, never assigning a port; `up` and
`prepare` still fail closed on the unassigned-port refusal.

A missing or stopped primary does not require operator intervention: one
labelled `ps` reports every existing project container, including stopped
siblings, and the same apply recovers the stack. A container whose Compose
project or Effigy checkout and scope labels name another owner is not this
checkout's. A container from an earlier release that carries no Effigy checkout
label is reported, never adopted: `effigy container down` and `up` relabel it.
A profile Effigy created or restarted leaves nothing to repair: the apply
recreates each service whose rendered configuration differs.

Operator ruling (Tom, 2026-10-15, v0.15.0 pre-release audit): "Restore for
complete stacks". Detached `up` must not refuse a complete stack whose inputs
changed or that predates the admission record; a changed declaration is simply
applied.

Exec readiness keeps v0.14.1's soft budget: the 2-second and 15-second windows
decide whether another probe attempt starts, and each attempt (ownership
re-inspection plus exec) gets its own 10-second bound. Owned-binding
verification likewise allows 10 seconds, because VM-backed runtimes such as
Colima route every call through an SSH hop. A caller-supplied deadline (bounded
commands) stays absolute. Detached JSON
retains closed-vocabulary managed-listener readiness observations (including HTTP
status mismatch) without copying backend output, process names or arguments.
Inventory and exposure failures report the activation as
unavailable and do not tear down or restart running services. Reconciliation
with `effigy container up --detach` verifies owned full-ID bindings before
registering exposure. Verified checkout/scope ownership allows the apply when
any declared service is missing or stopped, including the primary. A managed
owner that died with failed
or incomplete settling is settled by its successor's admission (contract 052
K5); its environment is not torn down, and the successor's bring-up reconciles
it. Unavailable ownership observations still refuse before Compose effects.
Activation publishes `active` and makes an explicit `up` the persistent owner.
Explicit `container down` ends
that ownership and keeps volumes. Attached bring-up keeps its existing cleanup
policy, run as a stop transition after the bring-up's own runs close.

`container up` runs workspace permission preparation as an integration stage
before secrets, gateway exposure, and
readiness reporting. `up` is the one stage every first creation, reuse, and
handover passes through; managed children and `container shell` enter through
exec without their own preparation. Owned-disposable cache and build volumes
(Cargo registry/git, target dirs) are therefore writable by the workspace
user however the stack was created. A preparation failure refuses closed with
the container named: detached `up` leaves the started scope in place and the
next activation reconciles from what is running, while attached `up` runs the
ordinary failed bring-up cleanup. Neither retries, recreates or adopts
anything.

Managed concurrent children share the task's readiness budget
(`health_wait_timeout_secs`, default 60 seconds) for container exec
readiness instead of a fixed guess, with the same per-probe windows as
`container up`. Children wait while the lifecycle state reports `starting`
(the lifecycle writes `started` once `up` — including preparation —
succeeds, and `ready` after readiness waiting) and only then poll the
readiness probe. A slow-but-healthy first start therefore no longer times
children out while the stack is still coming up, and reuse or handover
starts from prepared volumes.

Detached JSON failures contain bounded structural details: state, phase,
unverified readiness/exposure, and supported recovery/stop commands. For a
host dependency-drift refusal, `recovery` may carry the same bounded install
or bootstrap remediation sentence as `remediation`, including its rerun advice.
No raw backend logs, argv or environment enter these details. A failed detached
backend's output now lives in the checkout's retained runtime record
(`.effigy/runtime/logs/<project>.compose.log`, bounded to its last 64 KiB) and
its tail enters the operator-facing error text, which is not part of the JSON
detail vocabulary. Current inspect must
verify full ID, project, service, explicit non-oneoff running state, canonical
checkout ownership and published-port associations. These are fixture-qualified
production adapters, not evidence of the original consumer incident or real
Linux/containerd preservation.

Detached `container up --json` includes `managed_host_listeners` entries for
listeners that passed readiness. Entries report status, runtime and child
generations, assigned address, internal and public URLs, the declared route
domain, the effective route domain, TLS setting, and the versioned state-file
path.

The declared route domain is the manifest value. The effective route domain is
the name every Effigy surface uses: readiness `Host`, TLS certificate
preparation, gateway publication, `public_url` and dependent endpoint
variables. A linked worktree or marked ephemeral clone rewrites the apex with
the same checkout host-key rule as container DNS routes, once, during policy
resolution. The primary checkout and an explicit `share_runtime_identity = true`
keep the declared name. Scope is the checkout generation token, never a port,
process or log. A manifest that declares the same host as both a static DNS
route and a listener is still refused. Listener-only declarations appear in
`container hosts --json` as declared-to-effective HTTP routes. The route table
still refuses a live foreign owner of the effective name. The state file is the ongoing
status source: `starting`, `ready`, `unavailable`, `failed`, or `stopped`. A
child restart keeps the runtime generation and changes the child generation
and address. The internal URL uses HTTP to the actual loopback socket. The
public URL is `http[s]://<domain>`; the gateway terminates TLS when `tls = true`.

Before a child is stopped or replaced, its state becomes unavailable and its
exact route generation is removed. Stale stop callbacks can remove only their
route generation. Teardown signals recorded supervisor/child generations and
removes only their recorded routes. Nothing about a listener is re-proved per
connection: the gateway forwards the route to its published target like any
other route. `ready` records listener readiness and committed route publication;
the gateway installs that snapshot asynchronously. A caller proving public
serving must observe the expected response through the gateway, within its
existing readiness deadline.

A published listener stays published while the supervisor's run is alive and
the listener port answers. The supervisor connects to that port every five
seconds; three consecutive misses withdraw the route and record `unavailable`,
and the next answer republishes it and records `ready` again. A republication
that fails while the port keeps answering is retried on the next probe, so a
brief gateway-store failure never leaves a healthy child unreachable: the
generation stays `unavailable` with no route until a retry succeeds. A probe
miss never kills or restarts the child, and never replaces a dependent: the
child's own exit drives restarts, and a dependent is replaced only when its
dependency's supervisor generation changes. A restart, a watch-mode respawn
that replaces the process serving the port, a double fork and a long compile
are all ordinary.

Readiness is one bounded HTTP/1.1 `GET` on the listener's loopback socket. Effigy
reads the first status line and accepts only the configured status. The line
must be `HTTP/1.<digit>`, a space, a three-digit code, and a space before the
reason phrase. The reason phrase may be empty and may contain only tabs,
spaces, visible ASCII and non-ASCII bytes; control bytes make the line malformed. The request
side stays open after the request; `Connection: close` ends it, and an ordinary
server may drop a response it sees as abandoned after EOF. A status line split
across writes is read to its line break within a bounded response deadline.
Connection failure, write failure, EOF or silence before a status line,
malformed status and any other status keep the listener not ready. The probe
does not retry within one attempt. A closed port is not a failure while the
child is alive: the supervisor waits with no deadline and reports progress to
the process log, and the child exiting is the failure. The declared readiness
deadline starts when the port first accepts a connection and then governs
repeated attempts, so a cold build's compile time is never spent against it.

A generation that fails keeps a one-line `diagnostic` string in its state file
after its child is cleaned up, and a settling supervisor does not replace that
evidence with a blank terminal record. The line names the listener address, the
readiness path and status, and the last probe outcome (`connect_failed`,
`write_failed`, `no_status_line`, `malformed_status` or `status_mismatch`); a
start refused because the port already answered names that port, and one whose
child exited first names the exit code. It keeps no response body, headers,
environment or credentials, and it is evidence, never authority: read the
top-level `status` for current state.

The gateway's process and socket interfaces (`socket_ownership`, `macos_socket`
and `linux_net`) stay for the bind broker's activation socket and descriptor
adoption. A managed listener no longer reads them.
Existing container defaults and non-listener host-process behavior are
unchanged; core does not select a framework or add a built-in dev verb.

## Bounded finite container command ruling

Tom's standing bounded hybrid-profile approval and deliberate owner coordination
on 2026-10-11 authorize an opt-in, language-neutral finite container-command
capability. Existing captured shell commands collect output before emission;
finite streaming surfaces exist but do not expose a native caller deadline and
independent stdout/stderr budgets. An external reader cap cannot bound an
intermediate captured `Output`. This ruling specifies a required capability,
not an available invocation or a retrospective consumer diagnosis.

The caller must select the checkout, project/profile, service, user and working
directory through the existing supported resolution. One absolute deadline
covers discovery, preparation, spawn, eligible identity fallback and final
draining. Independent hard stream budgets apply before collection; their
accounting must remain bounded across any eligible fallback. Both streams drain
fairly without unbounded buffers or reader joins. Overflow, truncation, read
failure, incomplete output or deadline cannot report success or trigger fallback
or retry. Existing command-exit distinctions and identity-fallback eligibility
remain intact; unrelated interactive and default execution retain their
semantics.

Cancellation terminates and reaps only the exact owned host exec process group.
Local client termination is not proof that a remote container command stopped.
Remote cancellation and effects remain explicitly uncertain unless separately
proved through a supported mechanism. No guessed remote PID, service kill,
automatic repeat or cleanup authority follows from that uncertainty. Diagnostics
must exclude raw output, commands, configuration and credentials; supported
results are bounded and incomplete capture remains an error.

Private generic production-path fixtures, independent review and existing CI
must qualify the public spelling, result/error contract and platform limits.
Coherent main assurance and exact-source/platform checksum provenance precede
consumer admission. No consumer runtime attempt, binary replacement, release,
default migration or scheduler authority is granted by this ruling.

### Supported bounded finite command surface

`effigy container <NAME> shell --command <CMD> --bounded --deadline-ms <MS>
--stdout-limit-bytes <N> --stderr-limit-bytes <N> [--service <SERVICE>] [--json]`
is the opt-in invocation of that capability. All four bounded flags are
required together with `--command`; each bound is strictly parsed as a positive
integer and validated before any effect (`deadline_ms` 1..3600000,
`stdout_limit_bytes` and `stderr_limit_bytes` 1..67108864). A missing, zero,
negative, fractional, out-of-range or misplaced bound is refused at parse time;
there is no partial-bound execution. Flags without `--bounded` are refused so
the default command shell keeps its existing unbounded behavior.

While the bounded option is present, the operation enforces one absolute
deadline created before discovery and one cumulative stdout/stderr retention
budget. Runtime liveness and identity discovery, primary workspace Effigy
identity/architecture probes, pinned guest verification and the user command
all use the same bounded reader and consume that same budget. Bounded
preparation never builds, downloads or copies a workspace artifact: an
unprepared or stale guest refuses and names the host re-prepare command.
Their network request and process execution use the remaining absolute
deadline; the deadline is checked before each spawn/request, through process
draining and at phase boundaries. A phase that returns after expiry refuses
without starting the next phase or user command. Local manifest and artifact
selection checks are synchronous and have no command-output capture. Local
filesystem calls cannot be interrupted mid-call; the shared deadline is checked
before the next external operation and at phase boundaries.

Workspace identity refresh keeps the existing primary-service repair selection,
but the bounded runtime may refuse a repair that the plain shell would have
more time to complete. The repair uses the operation's remaining deadline and
budgets; bounded refusal does not fall back to unbounded shell preparation or
launch the requested command.

Both streams drain concurrently into bounded buffers; a stream that produces
more than its remaining budget is an error even when the client exits `0`, and
the retained prefix is never reported as success. Preparation captures and
the eligible existing missing-workspace-user fallback draw from the same
remaining per-stream budgets, so neither preparation nor a second attempt can
reset the hard total. Preparation bytes count toward the whole-operation
`retained` totals, but returned `stdout`, `stderr`, `stdout_bytes` and
`stderr_bytes` contain only the completed user command capture. JSON success
and failure payloads add `preparation.captures` and
`preparation.retained.{stdout_bytes,stderr_bytes}`; failures identify their
stable `phase` and the `owned_host_client_group` termination scope. These are
additive fields in schema v1; existing command-output fields retain their
command-only meaning. Preparation retained counts are bounded subprocess
stdout/stderr, not downloaded artifact bytes. Overflow, read failure, incomplete output and deadline
refuse before any fallback or repeat. The client is launched into an exactly
owned process group; on refusal Effigy terminates and reaps only that group
with a fixed bounded SIGTERM-to-SIGKILL grace that does not rebase the command
deadline.

Selection stays on the existing supported resolution: checkout, named
profile, service and working directory resolve exactly as the plain command
shell resolves them, and the same workspace-user identity is attempted first.
An inner command exit distinction is preserved: a complete in-budget capture
with a nonzero client status is an `inner_command_failed` result carrying the
inner code, distinct from the bounds/deadline reasons. Credentials are excluded
by the shared secret-env rules; neither a bounds failure nor an inner failure
dumps raw command output, arguments or configuration into diagnostics.
Human mode emits retained command stdout/stderr only after a successful inner
exit; a nonzero exit returns safe failure details without writing captured
bytes.

`--json` is accepted only because the bounded mode is non-interactive. It emits
the versioned `effigy.container.bounded-exec.v1` payload with `ok`, status,
bounded command bytes and counts, the declared limits, whole-operation retained
totals, preparation capture accounting, the attempt count, the workspace-user
fallback flag and a `remote_cancellation: "unverified"` fact. Failure payloads
carry a stable reason, phase, stream name when applicable, limit and safe
counts. A launch failure is sanitized at capture construction and rendering:
human and JSON diagnostics exclude raw argv, command strings, configured
container/service names, output, credentials and host error payloads. The v1
failure payload keeps its `container` and `service` keys and uses the literal
`[redacted]` for launch failures. Other bounded diagnostics also never echo
captured command output or credentials.

Transport refusals additionally carry a versioned `refusal_observations`
block, additive in schema v1 and internally versioned (`version: 1`). Every
fact comes from the original monotonic operation origin/deadline and the
capture's own transitions; no bytes, argv, environment, raw errors, content
digests or names are exposed:

- `operation_elapsed_ms` and `remaining_budget_ms` from the original
  operation clock at one coherent snapshot instant, with
  `preparation_elapsed_ms` (origin to the refused attempt's start) and
  `attempt_elapsed_ms` (attempt start to the snapshot); the attempt fields
  are null when no attempt began. The origin is never rebased and no budget
  is reset or extended for diagnostics.
- `spawn_disposition`: `not_attempted` (refusal before the spawn syscall),
  `attempted_not_confirmed` (spawn failed), `spawned` (a host client child
  was created) or `unknown`. It observes the owned host client only and is
  never a claim that a remote or guest process began. A true pre-spawn
  expiry is not an attempt, and the legacy attempt count keeps its
  call-level meaning: `attempts` is not spawn confirmation.
- Per-stream `stdout`/`stderr` objects with `state` (`pending`, `eof`,
  `overflow`, `read_error`, `unknown`), `retained_prefix_bytes` and
  `read_bytes`, each count carrying explicit `exact`, `lower_bound` or
  `unknown` semantics. Pending readers report lower bounds; EOF-complete and
  overflowed readers report exact retained prefixes; read failures report
  final exact counters for a prefix that was never delivered. An exact zero
  from a real EOF is distinct from unknown, and unknown is never zero or
  proof of no effect.
- `leader_exit_observed`: `alive` only after the existing safe `try_wait`
  window observed the leader still running (returning `None` reaps
  nothing); otherwise explicitly `unknown`. The snapshot never calls
  `try_wait`, so no diagnostic observation reaps the leader, spawns a
  process, or looks past the deadline.

The refused attempt's per-stream retained prefix is the failed-prefix
accounting: it is reported separately from the completed-capture `retained`
totals, is never added to them, and draws nothing twice from the cumulative
caps, so fallback eligibility is unchanged. Equal preparation and cumulative
counts therefore still establish nothing about a failed command's output.
Budget-boundary refusals that never reached a transport (for example an
expired budget before a phase) carry the same versioned block with
`not_attempted` and explicit unknown streams. Phase failures that are neither
transport refusals nor budget boundaries carry no block: they are decided
about completed captures (for example a probe that exited nonzero or returned
unusable identity data) or about non-transport steps, where no refused
capture exists to observe, and fabricating a snapshot there would misreport
spawned work as `not_attempted`.

A stream `read_error` is not inducible through the spawned production path:
`Stdio::piped` builds each pipe internally and a child closing a stream yields
EOF, not a read error. That state is qualified at the production reader
itself, with a real owned reader that delivers bytes and then fails, plus the
refusal-snapshot mapping; producing it inside the production transport would
require new injection authority that does not exist.
Terminating the owned host client group is not proof that a remote container
process stopped: remote cancellation stays explicitly unverified, and no remote
PID is guessed, no service or sibling is stopped, and an uncertain command is
never automatically repeated. The bounded path uses the selected Docker or
Colima runtime invocation and bounds each preparatory capture as well as the
user command and eligible fallback. The plain command shell remains unchanged.

## Runtime-backed execution surfaces

The contract applies to any Effigy surface that:

- resolves a task or shell into a container-backed workspace
- auto-starts or reuses a local runtime
- dispatches work through container exec or container-local Effigy handoff

The first covered surfaces are:

- managed `dev` flows
- standard routed task execution
- `effigy workspace`
- bootstrap-driven container task execution
- Rhai container-targeted execution helpers

Direct operator use of raw compose commands is outside this contract.

## Linked worktree ownership

Effigy gives each linked Git worktree generation a stable runtime token stored
in Git's private worktree directory, outside the checkout. Generated Compose
project names include that token even when a manifest supplies `project_name`.
The project name scopes Compose containers, networks and managed volumes, not
host-port allocation. Unpinned published ports use Compose or OS assignment;
`stable_ports` opts into a checkout-path-derived host port. In a runtime-scoped
checkout, a manifest's fixed host port is replaced with an OS-assigned value
unless `stable_ports` is enabled, so it does not compete with the primary.
Repeated commands in one worktree reuse the token. Recreating a worktree at the
same path creates a new token. Without `stable_ports`, the primary checkout
keeps its existing project name and explicit-port behavior.

`effigy bootstrap --ephemeral` marks a full clone in local Git config before setup, seed or start; an already scoped checkout needs no new marker. A plan does not write it. For an unmarked full clone, bootstrap checks declared non-shared projects and gateway claims for another checkout before those phases. It offers isolation on an interactive terminal and otherwise refuses a detected collision with the `--ephemeral` remedy. Volume-only evidence requires no prior environment record, so an existing primary checkout can bootstrap again. Live inventory never starts a stopped Colima profile.

`effigy container scope --json` is the policy-independent checkout identity
query for archive callers. It resolves the selected checkout before deletion
without loading a container declaration, starting a backend, or inspecting
containers. Its versioned result reports the absolute checkout path, scope
kind (`worktree`, `ephemeral-clone`, or `none`), and the full token or `null`.
The exact success payload is:

```json
{
  "schema": "effigy.container.scope.v1",
  "schema_version": 1,
  "ok": true,
  "checkout": "/absolute/path/to/checkout",
  "scope": {
    "kind": "worktree",
    "token": "0123456789abcdef0123456789abcdef"
  }
}
```

For an unscoped checkout, `scope.kind` is `none` and `scope.token` is JSON
`null`. The token is always the full 32-character generation identity, never
the shortened host key.
For a scoped checkout with no token yet, the query creates that generation's
token in its private Git directory; it does not create runtime resources.
Primary checkouts and unmarked clones return `none` and `null`. Invalid Git
metadata is an error, not an unscoped result. Queue persists the token before
archive and uses the same value with `container retire --scope <token> --yes`
afterward. `container hosts --json` also exposes a scope token when a container
policy loads, but it is a host-map query rather than this general identity
contract.

`share_runtime_identity = true` is an explicit opt-in to one Compose identity
across worktrees. It must not arise merely from equal `project_name` values.
`checkout_scoped_identity = true` is the opposite opt-in: the environment owns
one Compose project per correct checkout even where that checkout keeps
primary-checkout behaviour, with a canonical-checkout digest (`-co-`) suffix; a
runtime-scoped checkout keeps its generation token instead. The private Linux
workspace artifact builder declares it, so two checkouts on one host never
share a builder project. The two flags contradict each other and manifest
validation refuses a declaration that sets both.
Repo-owned Compose files keep their own resource rules: linked worktrees fail
closed when they contain fixed published ports, container names, or named
external resources that Effigy cannot scope.

The gateway uses the checkout path as the domain owner. The endpoint store
records the environment memberships of container routes and the publisher and
generation of managed listener routes. Normal registration and teardown change
only the selected environment's membership. A shared-service alias stays live
while any environment still holds it. Checkout retirement can withdraw every
route the path owns. The endpoint store gate serializes ownership checks and
withdrawal. A live foreign owner blocks a domain claim, including HTTP, TLS and
TCP alias routes. Only a *missing* checkout
path is gone: an unreadable path (permission refusal, a stale network handle)
and a path whose own parent is missing (a volume that is not mounted yet) are
unknown, and their routes stay. Nothing withdraws a route because its target is
briefly down, so a container restart, a Colima restart or a listener that has
not bound yet keeps its route. A missing worktree path is stale and may be
claimed by another worktree. A fixed domain therefore refuses a second live
worktree until the consumer supplies distinct domains. The route table never
silently moves a live sibling's domain.

A TLS certificate is a cache keyed by domain. `down` and `retire` keep it, so a
stack that comes back finds its certificate ready, and the gateway daemon
prunes a certificate no route names once it is seven days old.

A checkout may switch between its container environment and hybrid managed
listener mode in either direction, and between any two of its environments,
as one preflighted handover. Before any effect, `container up` of the
incoming environment evaluates everything that could refuse: route claims,
loopback pool capacity, manifest, policy, ownership and backend validation. A
live route owned by another checkout path refuses with no effects. When
another environment of the same checkout and scope is live
and conflicts — the pair shares data volumes through `data_from`, or the
incoming environment's route claims collide with the live environment's
declared claims — the live environment comes down whole with the ordinary
`container down` semantics: managed host processes and listeners stopped,
routes withdrawn, Compose containers stopped, all volumes kept, scope
records cleared. Before the live environment comes down, the handover
ends every live headless or TUI managed owner of the same checkout whose plan
is bound to that environment, through the same path as
`effigy <task> stop`, and waits for the owner's real settle: the stop
cascade finishes whole - the owned host processes are gone, the
process groups the owner exec'd into the environment are ended through
the exec adapter (or by the environment's own `container down`, which
the cascade runs), and every task lock the run took is released
through the lock owner-token rules. The wait uses the derived managed
settle budget - a bounded remote cleanup attempt per exec child, the child
shutdown grace, the managed lifecycle cleanup's own `container down` budget,
and environment inspection slack - never a fixed guess. Because the owner's cascade already
brought its environment down, the handover withdraws any routes an
inline cascade could not, verifies the environment is down, and runs
the ordinary down only as a backstop if a live remainder somehow
survived; it never races a second conflicting down. One line names
each managed task ended. An owner bound to any other environment is
never touched. If ending an owner fails, the handover refuses before
stopping the environment and names what is still running; it never
advises the stop that is already in progress. A stale lock from a dead
holder is still reclaimed only by the existing lock rules; lock
ownership is never weakened. One line names the handed-over environment and what
moved.

Headless and TUI runs publish the same owner/session identity and run token.
Final cleanup records an optional completion result before owner locks release;
`stop` checks it so an owner whose `container down` failed cannot report a
successful settle merely because its process exited. Older session records
retain the existing process/lock checks. Remote group cleanup resolves full
container IDs from fresh checkout/scope labels, without a published-port
requirement. A missing container is already ended; a cleanup failure against a
still-live exact container remains a failure. Whole-stack
cleanup proves every project container's labels, including stopped services and
orphans, before down and keeps every volume.

A managed run's stop - `effigy <task> stop`, a SIGINT/SIGTERM settle,
or a handover-driven stop - reports settled only after that same whole
cascade finished and nothing the run owns is left. Task runs started by
the managed run's processes carry its settle token in their spawn
environment and record its digest; a dead holder's gate is already free,
and a genuinely live holder carrying the token, or a live foreign holder,
still refuses.
The handover refuses only when ending a bound managed owner or
stopping that environment itself fails, or when another run still holds it;
it then names the failure and leaves the environment recoverable by its own
`up` or `down`. The stop is a journalled transition of the losing environment,
so its next `up` reconciles it. An ownership-verified stopped stack restarts;
unattributable state still refuses. A
managed listener claiming a domain held by a `source = container` route from
the same checkout replaces it with the listener route in the same locked
transaction, and the container environment may keep running. Container
registration takes the domain back the same way: the checkout path is the whole
owner, so the last writer wins between a container environment and its
listener. `down` removes the checkout's routes by path, listener routes
included.

## Shared backing-service clients

A shared backing service is reached through environment variables, so those
variables go to the stack's own clients: services whose catalog is an exec
target and neither publishes a loopback endpoint nor is shared-eligible itself.
That is the workspace service and the app services. Catalog infrastructure — a
backing service or an appliance whose own connection it declares — keeps the
environment it declares, so a local MariaDB catalog service never honours the
shared `MYSQL_HOST` in its own health check. A value a service already declares
wins over the injected one.

Each client that receives those variables also carries
`extra_hosts: host.docker.internal:<host address>`. On Colima the address is the
profile gateway address the runtime DNS override maps host gateway domains to,
because that override replaces the VM's own resolver and with it the host
alias. A Docker engine backend supplies `host-gateway` for the same name, which
Docker Desktop and Linux Docker both resolve. A service that receives no shared
environment gets no entry.

## Shared data targets (`data seed`, `data dump`)

A declared data target whose manifest service is `shared = true` runs in that
shared service's own machine-wide Compose project and render. The environment's
generated Compose removes the service, so the checkout-local route could only
ever reach a local service of the same name; the seed reset, staged-file import
and logical dump instead use the shared render's Compose input and project
name. `stack` and `hybrid` declarations of one shared identity therefore seed
and dump the same project and named volume, and `data_from` does not redirect
them, because `data_from` is a checkout-local volume feature (see below).

Before the first statement Effigy proves the declared shared service: every
file of the expected render (its Compose input and every configuration it
binds) must be present, readable and unchanged, and the runtime must report
exactly one running container of the declared service in the declared project,
created from the declared render digest. A missing, unreadable or altered
render file, a stopped or absent container, a container created from another
render, more than one running container for the service, an unreadable
inventory, or environments that declare the same service name with different
shared identities all refuse and name the project and recovery command. The
data step never publishes a render, starts or replaces a shared service — its
own or an unrelated one — and never falls back to a checkout-local service of
the same name. A seed that selects a shared target therefore skips its
environment activation, and every activation a data seed performs (including an
app-defined `data:seed` task's routed activation, through the data-seed runtime
session) leaves shared services alone. Because bringing a stopped environment
up would reconcile them, such a seed refuses and names `effigy container up
<env>` instead of starting anything; an environment with no shared services keeps
its ordinary activation, so a stopped local stack is still brought up before the
seed. The decision is made per activated environment from that environment's own
policy, so a sequence or catalog-routed step into another catalog's container
also leaves that catalog's shared services alone. `data dump` starts nothing.

A credential travels by name only. The exec forwards the client variable
(`MYSQL_PWD`, `PGPASSWORD`) with `compose exec -e NAME`; its value lives in a
per-operation private file under the Effigy home that the Compose client sources
before it runs — on the host for a host backend, and through `colima ssh` inside
the VM for the VM-hosted backend, the same transport managed task secrets use.
The file is 0600 inside a 0700 directory, created exclusively, never rewritten
and removed when the call returns, so concurrent data commands never share a
credential path. The checkout-local route uses the same transport, so an
unshared target does not regress to an `env NAME=value` prefix in argv. No value
reaches a command line, the Compose invocation, a report or a diagnostic.

Every shared Compose call carries one absolute deadline: 15 minutes for a
control call and one hour for a data exec. Expiry terminates the owned process
group, and the call's complete output stays captured so a dump is never
truncated. An unshared target keeps the checkout-local route unchanged.

## Shared service data volumes (`data_from`)

A container environment may declare `data_from = "<other-env>"`. Every service
the two environments declare with the same name and the same catalog entry —
excluding host-global `shared = true` services — mounts the owner environment's
named volumes instead of its own. Volume names resolve from the owner's
resolved Compose project identity in the same checkout and worktree scope, so a
linked worktree borrows the owner's worktree-scoped volumes and never the
primary checkout's. Services without a match keep their own volumes. Ports,
published addresses, gateway routes and the Compose project name stay per
environment; a borrowing environment's containers carry their own environment
identity labels.

The manifest layer validates every reference at load: the target must exist and
not be the environment itself, chains and cycles are refused, both environments
must use the same driver, and neither side may declare the retired
`compose_file` or `share_runtime_identity`. A service name declared in both
environments with different catalogs is refused rather than silently split.

Borrowed volumes are declared `external: true` in the borrowing environment's
generated Compose under the owner's volume names. Compose therefore never
creates, removes or re-labels them, and `compose down -v` cannot delete them.
Before a handover, Effigy checks the borrowed volumes on the selected runtime
against the current checkout and owner project. It creates genuinely absent
volumes with the owner's labels, so a fresh checkout can bring up the borrower
first. Existing volumes keep their data and labels.

When either environment is bound to a Colima workspace, the offline render
checks the generated catalog mount in both stacks and keeps the same physical
volume name on both sides. A Compose override, interpolated mount, or workspace
mount that replaces or shadows that declaration refuses the render. The
selected backend must confirm the named volume uses its ordinary local store
and carries the expected owner project, checkout and scope before reuse.
Effigy creates missing volumes with those labels and inspects them again
before Compose starts. In particular, a legacy nerdctl volume carrying only a
project label cannot prove checkout ownership. If an older workspace render
left a shortened volume name that may hold the shared data, activation refuses
to switch identities automatically and preserves that volume.

The two linked environments must never run their shared data services against
the same volumes at once. `container up` of either environment first brings
the other live environment down whole (its shared data services stop with it,
data kept), then prints one line naming what it handed over. There is no
refusal for a running sibling — switching is seamless; only a failed stop
refuses the activation, and it names the environment, project and failure.

Data safety is absolute in the borrowing direction. `container reset` and
`reset --wipe-data` classify only owned volumes, so borrowed volumes are never
removed; `retire` and `retire --dead` never delete or claim
the owner's volumes, because a borrowed volume carries the owner's Compose
project label, not the borrower's. Retiring the owner's checkout still removes
its own resources. Environments without `data_from` keep their own fresh
volumes, and manifests without `data_from` generate byte-identical Compose.

A linked worktree that does not share runtime identity gets one effective host
map for its declared HTTP routes and TCP aliases. The apex becomes
`<apex>-w<host-key>.<tld>` (for `app.test`, `app-w<host-key>.test`); helper
hosts such as `mail.app.test` stay under that apex. The primary checkout keeps
declared names. `effigy container hosts` returns declared and effective names,
origins, cookie domain and WebAuthn relying-party id. Effigy registers those
effective names on the gateway. It does not rewrite application configuration.
For a container manifest, `dns.base_domain` declares the apex for generated TCP
aliases and the reported cookie domain and RP ID; the same checkout-scoping
rule applies to that configured apex. Without a declaration Effigy infers the
base from the HTTP routes: the shallowest route host served by the primary
service (the service of the front route) or by a managed host listener wins,
route order breaks a depth tie, and only when neither serves a usable host
does the shallowest route host of any service stand in. A wildcard route never
becomes the apex, and an inferred base is one of the declared route hosts,
never a parent domain the routes share. So a bundle whose first route is a
subdomain no longer names that subdomain as the apex, while a project whose
services already use a deeper name keeps it. Policy load resolves that one
apex (declared or inferred, in the checkout's scope) and passes it to the
generated TCP aliases, the Compose route-parity `extra_hosts` and gateway
service-alias registration, so `container hosts` never advertises a different
apex than the gateway or the container's own aliases. When an inferred base is
not a suffix of every HTTP route, `container hosts` warns and its JSON
`base_domain` object carries `"inferred": true` and the `warning`. An
undeclared base is inferred; a manifest that needs a different apex declares
`base_domain` explicitly. A declared value is never inferred or rewritten.

Ownership is the runtime's own labels: `com.docker.compose.project=<project>`
plus Effigy's checkout labels (`com.effigy.checkout` and `com.effigy.repo-root`,
written on pre-created checkout-owned and `data_from` volumes alongside
`com.effigy.managed`, `com.effigy.project`, `com.effigy.volume-name`,
`com.effigy.persist` and `com.docker.compose.volume`) and, when a scope is
selected, the `com.effigy.scope` token. Effigy keeps no record beside them: `effigy container
retire` asks the backend what carries those labels and deletes all of it, on
every profile the runtime reports and on the configured endpoint except a
stopped Colima profile, which is a warning: nothing on it runs and it cannot be
read without starting its VM. There is no
runtime-scope journal, no checkout generation and no custody-lease fence.

Listing uses `ps -a`, and each kind is read with one labelled `ps` or `ls`, so
Created and exited containers retire with running ones. A container is stopped
before it is removed, so a `restart: unless-stopped` service is not restarted
while it is being retired. Compose networks carry
no Effigy label of their own, so they are found by their
`com.docker.compose.project` label and attributed to the one checkout the
project's labelled resources name; a project two checkouts share is never
attributed and its networks stay.

`nerdctl compose` copies neither Compose's per-volume `labels:` nor Effigy's
labels onto a named volume: it leaves `com.docker.compose.project` and the name
Compose gave the volume, `<project>-<volume>` (`<project>_<volume>` on Docker
Compose). That name, found through the checkout's own project names, is the
volume's ownership proof, so `retire --yes` removes those volumes instead of
reporting them as unlabelled. In-checkout `retire` also claims a compact
`efv-<hash>` volume when its Compose project label names one of this checkout's
projects and its exact name is one this checkout's own Compose render produces;
an `efv-` prefix plus a project label alone is not enough because earlier
releases let Compose create host-shared volumes under compact names with one
project's label. Host-shared, external and borrowed volumes, and projects two
checkouts share, are never claimed. A volume of a project whose containers are
already gone is still found, because the checkout's manifest names its
projects. Without `--keep-data`, `retire` removes a container's anonymous
image-declared volumes alongside the container (`rm -f -v`); `down`, idle stop,
handover and every other caller of the shared removal helper keep `rm -f`
without `-v`. `retire --keep-data` keeps every labelled volume (naming which
ones are persistent `com.effigy.persist=true` data volumes) and keeps anonymous
container volumes (reporting `anonymous_volumes_kept: true` and a text line
saying so). What the backend still lists afterwards is named with the runtime's own
error and retirement exits non-zero; a resource already gone is removed, not a
failure, so it never reports a clean result while an owned resource survives.
An endpoint that fails to list is never treated as empty, and retirement does
not report a clean result for it.
Retirement also releases the checkout's gateway routes by checkout path alone,
which frees its loopback address with them. Its certificates stay as a cache
the daemon prunes by age. A second retire with nothing left is success and
reports `idempotent: true`.

Retirement reports containers of this checkout's Compose projects under
`kept` when they lack an Effigy checkout label. Run `effigy container down`
and `up` to relabel a stack from an earlier release.

Retirement does not accept a container environment name. `container <NAME>
retire` fails before checkout resolution, inventory, confirmation, or mutation,
including when `--scope`, `--worktree` or `--yes` is supplied. `container retire`
retires the current checkout; `container retire --scope <TOKEN>` restricts it to
one scope token of that checkout.

`container retire --worktree` is the cleanup entrypoint for tools that remove
worktrees. It acts only when the checkout has its own runtime scope (a linked
worktree or a marked ephemeral clone) and does not share the primary checkout's
runtime identity (`share_runtime_identity = true`). In any other checkout
(primary checkout, unmarked clone, shared-identity worktree), or one with no
Effigy manifest, it removes nothing, says why, and exits 0 without contacting
any runtime. If the scope or manifest cannot be read, it removes nothing and
exits non-zero. When it acts, it deletes the worktree's databases with the rest
of its stack (leaving the primary checkout's database untouched), and because
worktree paths are reused (nucleus#2161) while each worktree gets a new scope
token, it also retires resources labelled with this worktree's exact path and
an older scope token and reports them. It claims volumes without checkout
ownership labels only when their Compose project ends in `-wt-<prefix>` or
`-ec-<prefix>`, where `<prefix>` is the first 12 characters of a runtime scope
token on a resource labelled for this worktree path. A scoped worktree with no
scope token of its own returns `nothing_to_retire` without contacting a runtime.
This command never waits on a runtime for a no-op or starts a stopped Colima profile. With
`--json`, `--worktree` adds `outcome` and `reason` to `effigy.container.retire.v1`:
`retired`, `nothing_to_retire`, `not_applicable` (not a scoped worktree,
shared-identity worktree, or no manifest), or `incomplete`. The first three
exit 0 and `incomplete` exits non-zero. `effigy container retire --help` lists
`--worktree`, which callers such as Nucleus use to detect support for both
`--worktree` and the `--dead` guards below. Operator rulings (Tom, 2026-12-22):
a removed worktree's databases are deleted with it, "as long as the main
database isn't touched"; and Nucleus runs Effigy's cleanup when it removes a
worktree ("Yes definitely, we need to stop it building up like this").

For a checkout whose path is gone, `container retire --dead` groups the
labelled resources by checkout path and retires the groups whose path no longer
exists, safely unattended from any directory (including on a schedule) while
other worktrees are being created or used. `retire --dead` claims compact
volumes by Effigy's ownership labels only; unlabelled compact volumes carrying
a missing checkout's Compose project label are reported under `kept` as
unproven and not removed. A missing `com.effigy.persist` label leaves
persistence unknown. For an otherwise eligible volume with no scope token of
its own, `--dead` requires either an explicit `com.effigy.persist=false` label
or a Compose project ending in `-wt-<prefix>` or `-ec-<prefix>`, where
`<prefix>` is the first 12 characters of a token on the group's own labelled
resources. It reports volumes kept by this guard with a reason. Without
`--keep-data`, `--dead` uses `rm -f -v` only for containers that carry a scope
token. It removes unscoped containers with `rm -f` and reports that it kept
their anonymous volumes, including `anonymous_volumes_kept: true` in JSON.

A dead checkout's path is missing on an available mount. `retire --dead`
reuses the unavailable-drive check from effigy#1418
(`effigy_runtime::data::checkout_state`), treating an
unreadable or relative path label or a missing path under an unmounted
conventional mount root (`/Volumes`, `/mnt`, `/media`, `/run/media`) as
`unknown` rather than dead so unplugging a drive cannot make a live checkout
look gone. Limit: a drive mounted outside those conventional roots (for example
`/data`) can still read as a missing checkout when detached. To stay safe
against concurrent worktree creation and moves, `retire --dead` checks the path
again immediately before deleting each group and again immediately before
releasing its gateway routes (skipping what is left and reporting it if the
path reappeared), and treats any resource whose scope token also appears on
resources under an existing (or unknown) path as live so a moved worktree keeps
its volumes. Retirement never recreates a checkout path.

Resolving, discovering, planning, or reporting container policy does not
register runtime ownership, and no activation writes ownership state either.
Ownership exists only on the runtime objects themselves, so a re-cloned
checkout at the same path retires its stack with no generation or record to
reconcile, and a deleted worktree's stack is still findable by label.

Loopback allocation follows the same ownership boundary. An isolated project's
alias key is `project:<project-name>:<absolute-checkout>` in both generated
Compose preparation and gateway registration; a shared service uses
`shared:<project-name>:<absolute-checkout>`. The alias is allocated at `up`,
released by `down` and retirement, and reclaimed by an allocation whose recorded
checkout path is definitely missing. Domain ownership is separate: a route is
the whole claim on a domain, and a dead route's domain is taken over on the next
route write.
Status/doctor alias reporting is static route-table analysis (conflicting
bind tuples, missing/invalid fallbacks); live OS-level listener bind failures
remain daemon-log-only.

Participation is decided before any `ps` discovery, without launching Docker,
Colima, or a container. A proven-inactive optional runtime is skipped rather
than reported as a failed inventory. Docker considers every endpoint that could
be effective — `DOCKER_CONTEXT`, then `DOCKER_HOST`, then the stored current
context, then the platform default Unix sockets — so a remote context selected
by `DOCKER_CONTEXT` is never omitted when `DOCKER_HOST` names an absent local
socket. The `DOCKER_CONFIG` path and context names are read exactly as given,
so normalization cannot hide a selected context. Docker is inactive only when
every candidate is an absent local Unix
endpoint, including a dangling `/var/run/docker.sock` symlink. A reachable local
endpoint, any remote or unresolvable configured endpoint (`tcp://`, `ssh://`,
`npipe://`, a missing context, unreadable or schema-invalid config, or
`DOCKER_HOST`), and a socket that exists but cannot be connected are all
ambiguous and stay authoritative, so a later failure remains actionable and
fail-closed. Colima is
inactive only when its CLI is absent, its Colima home can be inspected, and no
Colima or Lima instance state remains, because a running Colima VM can outlive
its client CLI. Docker context names are case-sensitive, so a context named
`DEFAULT` is selectable and is not collapsed into the default context. Neither
the preferred backend, CLI presence, CLI absence alongside remaining or
uninspectable state, stderr text, nor an absent socket on its own proves that a
runtime owns nothing. Identical skipped-reclamation warnings are emitted once
per process; distinct failures still print.

Workspace archive must invoke `effigy container retire --yes` while the
checkout still exists. After the checkout is gone, retry with
`effigy container retire --scope <token> --yes`. Failure is non-zero and
leaves the durable record. Bootstrap has no teardown since v0.15 (Q-009);
environments own reset and retirement, so worker scopes are retired exactly as
above. The intended Paseo hook is
`paseo.json` `worktree.teardown`; Queue `workspace.archive` does not call
retire itself. A consumer that still calls the retired `bootstrap teardown`,
checks only running containers, or returns 0 on residue needs its own change.
This repository's own `paseo.json` hooks call `scripts/worktree-lifecycle.sh`
instead of an installed `effigy`. `setup` discards any staged binary, runs
`nucleus worktree prepare`, builds `effigy` from the checkout with
`CARGO_TARGET_DIR` pinned to `target/worktree-hooks`, stages it at
`.local-install/worktree-hooks/effigy`, then runs `nucleus worktree link`.
`teardown` first archives this checkout's kernel run logs with
`scripts/worktree-archive-run-logs.sh`, then runs `container retire --yes`
with the staged binary and finally `nucleus worktree unlink`, so Queue
milestone cleanup exercises the lifecycle code under test. The
archive copies the available original files from only this checkout's
`.effigy/state/runs/` (exactly `<run>/<segment>`, regular files only) into
a fresh private `0700` directory under the configured `[scratch].root` — outside Nucleus run
cleanup so the evidence survives checkout removal —
with a manifest binding each copy to its checkout-relative path, byte count
and SHA-256. Empty regular segments are retained as zero-byte copies with the
SHA-256 of empty bytes. Symlinks, nonregular files and anything outside that
tree are refused and recorded, never followed; per-file (1 MiB), total (16 MiB) and
file-count (200) caps, changed sources and unreadable files are recorded
honestly; a missing runs tree is a no-op, while a refused (symlinked
state component) or unavailable (unusable scratch base) archive fails
with exit 1; only the artifact location,
manifest hash and status are printed, never log contents. An archive
failure is reported but the retire/unlink cleanup is still attempted, and
the teardown exits non-zero when the archive failed even if cleanup
succeeded. Setup
stages the binary even if later QA fails. A missing or failed build, link or
retire exits non-zero; teardown never falls back to the PATH `effigy` and does
not unlink after a retire failure. Limits: the helper compiles with raw
`cargo` as bootstrap, does not install anything globally, and a checkout whose
setup never ran cannot be torn down by this hook. Covered by
`test:worktree:lifecycle-hooks` (hook wiring and order) and
`test:worktree:run-log-archive` (helper byte/manifest/bounds/refusal proof).
Worktree setup calls `nucleus worktree prepare` before the pinned checkout
build, then `nucleus worktree link` after the binary is staged. Teardown calls
`nucleus worktree unlink` only after run-log archival and successful scoped
container retirement. These lifecycle hooks require the supported `nucleus`
CLI on `PATH`; CLI failures are surfaced and do not fall back to the retired
Northstar skill task. The private shell harness stubs Nucleus in its fixture
PATH and asserts the action arguments and lifecycle order.

Repo-owned Compose is classified as such: cleanup uses the scoped project
label, not a name prefix, and named volumes in those projects stay unless
labelled `com.effigy.persist=false`. `share_runtime_identity = true` skips
stack deletion. A TLS certificate outlives the route that needed it: nothing
removes one on a stop or a retirement, and the gateway daemon prunes the
certificates no route names once they are seven days old.

## Approved ephemeral clone extension

Tom approved the same runtime scope for a full clone whose local Git config
sets `effigy.runtimeScope = ephemeral`. The orchestrator sets this marker when
it creates the clone. Effigy stores that clone's token in its own
`.git/effigy-runtime-scope`; deleting and recreating the clone creates a new
generation. `is_live`, effective hosts, route ownership and `container retire`
must use the same scope behavior as linked worktrees. An unmarked full clone
keeps primary-checkout behavior. A marked clone has its own Git directory and
needs no linked-worktree shared-Git-directory mount in the container.

The marker read is local-only: Effigy parses the checkout's own `.git/config`
without a `git` subprocess and without following `[include]`/`[includeIf]`
directives, consulting `--system`/`--global` scope, or reading `GIT_CONFIG_*`
environment. Only a writer that puts the marker inside the checkout's own Git
directory can scope it, so inherited or global configuration can never mark
an unmarked checkout. Section and key names compare case-insensitively as
Git does; the value must be exactly `ephemeral`.

Generated Compose project names carry the token behind a scope-shape tag:
`-wt-` for linked worktrees, `-ec-` for marked ephemeral clones. `effigy
container hosts` reports scope kind `ephemeral-clone` for a marked clone and
`worktree` for a linked worktree; host rewriting is identical for both.

## Contract goals

When Effigy routes work into a container-backed runtime, it should guarantee:

- one clear runtime-prep phase before exec or handoff
- one stable container-handoff marker contract
- one honest alias-resolution contract inside the execution target
- one explicit fallback boundary when the compose backend does not provide the
  expected runtime behavior directly

## Source of truth

The runtime contract derives from:

- the captured `EffigyRuntimeContext`
- the effective manifest
- the resolved container policy
- the generated compose/runtime metadata
- the live runtime state when readiness or published-port inspection is needed

It must not depend on whether a user happened to start the runtime previously
through `dev`, `workspace`, `container up`, or `bootstrap`.

It must also not depend on caller-local cwd, env, Docker, Colima, or nerdctl
probing in runner command modules.

## Runtime prep contract

Before Effigy dispatches work into a container-backed target, it must treat
runtime preparation as a required phase, not an optional side effect.

The runtime-prep phase owns:

- ensuring the selected runtime exists and is running
- ensuring required shared services are available
- ensuring the target exec surface is ready for the requested working
  directory and command style
- reconciling runtime guarantees that the compose backend failed to materialize
  directly
- reconciling gateway/runtime exposure needed by the selected execution target
- holding the environment for the command through a session run (contract 053)
- for scoped worktrees, proving a fresh host checkout marker is readable at
  the container working directory and a container write reaches the selected
  checkout before dispatch
- refreshing changed Cargo input mtimes inside that mounted checkout before a
  container-routed check, so host edits invalidate stale container artifacts

Surface-specific presentation may differ. The prep contract must not.

**A deleted Colima profile is recreated, never a dead end (Tom, 2026-10-24).**
"Deleting the colima should be recoverable in effigy - a user should be able to
blindly remove the profile and it be recreated on next run when needed, it
shouldn't something you have to do." Every path that needs an Effigy-managed
Colima profile (`effigy` for stacks, `effigy-release` for the Linux workspace
artifact builder, and any other profile Effigy names) creates it when absent,
with Effigy's managed start arguments (`--ssh-agent`, DNS fallbacks, managed
resources, platform overrides), and starts it when stopped. Owned containers
that a deleted or recreated profile left stale are reconciled on the next run,
without `down` or manual cleanup. Deletion loses only that profile's data
volumes and images; the user sees which, in one line.

Runtime prep must consume captured context facts and typed execution policy. It
must not rediscover invocation cwd or handoff state after request construction.

Colima workspace-heavy memory, swap and disk recommendations are advisory and
appear only when the selected render proves a workspace binding to a service
present in the environment. An unbound catalog service, default workspace
identity or unknown direct Compose does not establish that proof. Other Colima
warnings, including default-profile sharing, remain independent.

## Cold container launch readiness

For Colima-backed `effigy container up`, Compose must not start until the
runtime is usable. A running VM is not enough: both a profile-scoped
`nerdctl info` and `buildctl debug workers` inside that profile must succeed.
A warm profile returns after those probes. A running profile that stays
unavailable through the bounded grace period gets one bounded start of the
`containerd` and `buildkit` units inside Effigy's own profile, then the same
probes again. Unit start and the re-probe are both bounded. If the runtime is
still not ready, Effigy refuses before Compose: the failure names the profile,
both readiness observations and the explicit
`effigy container profile repair` and `effigy container profile reset-runtime`
commands. Nothing stops or restarts the VM automatically — neither a task
bring-up nor a failed apply, and no failure text (an offline registry lookup
included) triggers one — because that would take down every stack on the
profile. A detected problem prints the manual command instead. Other Colima
profiles are never touched.
Explicit profile repair and reset first request a graceful stop. Their only
direct escalation reads the selected Lima instance's `ha.pid` and `vz.pid`,
checks the exact host-agent arguments and process start against the pidfile's
write time, and rechecks the evidence before signalling. Missing or changed
evidence is a refusal. External shell and SSH clients are not signalled.
When a residual host agent requires escalation on a QEMU profile with
`qemu.pid` instead of `vz.pid`, Effigy reports the missing `vz.pid` and does
not signal the QEMU driver.
Effigy does not invoke Colima's force-stop route, whose PID-file handling can
signal a reused PID; the operator may choose it after verifying ownership.
A newly started profile also waits for both probes. Failures identify the
runtime stage and include the last probe result.

After Compose up, Effigy waits before registering gateway routes until the
runtime reports the matching project and declared service publishing each
selected port. The same wait covers declared TCP service aliases. Stopped
runtime rows are inspected on timeout so an exited service is named with its
exit status. The existing project, service, published-port and host-listener
ownership checks still gate every route claim. No route is claimed from a
fallback port while the declared runtime binding is absent.

## Host load and profile VM maintenance

Every bounded Colima/nerdctl call keeps its own bound. A timeout on a loaded
host is evidence about the host, not about the service, and the contract
distinguishes the two:

- Before a bounded observation is retried, Effigy reads the host's own load
  (`/proc/loadavg`, or `sysctl vm.loadavg` on macOS). A host at or above one
  runnable task per CPU is saturated. The observation is read-only and never
  starts a container, VM or runtime command.
- An owned inspect that times out on a saturated host is retried at most twice
  with the same bound before the failure is reported. The failure names the
  observed load and states that the container's state is
  unproven and that Effigy did not start, stop or recreate it.
- A readiness refusal that ran out on a saturated host names the host in the
  same error. Without an overload observation the error keeps its
  service-language and its existing meaning.
- A service observed `Exited (141)` is reported as SIGPIPE (a closed
  stdout/stderr pipe whose reader went away), not as a health verdict. Detached
  `container up` keeps backend output in a retained file, so Effigy owns no
  reader lifetime there; see
  [Detached activation and exit-141 writer ownership](#detached-activation-and-exit-141-writer-ownership).

### Detached activation and exit-141 writer ownership

`Exited (141)` names a SIGPIPE death in the container's own leader: a write to
a pipe whose read end was closed. It does not name the reader. The private
fault controls for effigy#300 (selector `test:containers:exit141`) establish,
with native pipes and processes and a strict fake runtime, exactly what this
checkout owns and what it does not:

- Detached activation opens one regular file
  (`.effigy/runtime/logs/<project>.compose.log`) before spawn and gives the
  client that file on both stdout and stderr. A service writer that inherits it
  and outlives the reaped client has no reader to lose: it keeps writing after
  the client exits and never receives SIGPIPE.
- A bounded inventory or inspect capture does own a pipe. Cancelling it signals
  only the client's process group and positively reaps that direct child; it
  gives up its read end only after its post-exit drain grace. An independent
  writer that inherited the pipe and outlived the client survives the
  cancellation and then dies of SIGPIPE: 141 = 128 + 13.
- An exhausted absolute deadline never spawns the observation. A pending
  inventory fails as an unavailable observation and is never restart
  authority: no activation runs after it. A foreign checkout label or an
  inspect with no canonical identity is refused, and a live holder still
  forbids recreating a service under an active run.
- A genuine non-zero service exit is reported as a service failure; the SIGPIPE
  explanation is never manufactured for it.

What remains unproven is the identity of the reader in the original report. No
retained nerdctl log, process or pipe evidence names the writer, the pipe, or
the process whose read end closed, and this checkout's detached launch path
creates no pipe at all. The original papercut therefore stays open for that
observation; these controls do not claim it.

nerdctl 2.3.1 never deletes the exec process behind a health check, so the
profile VM accumulates one `health-check-<id>.pid` file per check under
`/run/containerd/io.containerd.runtime.v2.task/<namespace>/<container>/`.
`/run` is a finite-inode tmpfs; once it fills, every exec and container create
in the profile fails with `no space left on device`. nerdctl 2.4.1 deletes the
exec process and stops the leak. Effigy cannot upgrade a running profile's
runtime, so it prunes files matching exactly `health-check-*.pid`, directly
inside a containerd runtime-v2 task directory and older than ten minutes, on
`container up` (bounded, never failing and never speaking on success) and on
`effigy container profile prune-health-pid-files [--profile <NAME>]`, which
reports the counts before and after.

No other path under the task root is read or removed, and a younger file may
belong to a health check still in flight, so it is kept.

## Restarting a stopped service

A running Colima VM can still leave Compose containers stopped after the VM
restarts, a Colima restart or a crash. The runtime answers that, not Effigy:
once `up` has started the stack it asks the runtime for
`restart: unless-stopped` on every container whose stack declares no policy of
its own, and a declared policy (`no`, `always`, `on-failure`, …) wins. The
rendered Compose file names no restart policy, so the restart manager cannot
settle a container between Compose's create and start (effigy#383) and a re-up
finds an unchanged render and recreates nothing. Detached `up` and `dev` apply it
as soon as the stack is up; an attached `up` applies it when the attached run
ends, because Compose offers no started hook. The runtime restarts the
service; Effigy issues no
hand-start, no recovery start of an exited container by name, and no
`systemctl` command on nerdctl's health-check units. A stack the runtime has
not restarted reports the readiness failure that names the service and its own
health check, and `container status` lists stopped owned rows instead of
omitting them.

### Refusal-accounting observation boundary

The bounded-execution receipt's legacy cumulative retained counts describe
completed captures. A failed command can have private partial output without
that output appearing in those counts. Equal preparation and cumulative counts
therefore do not establish zero command output or absence of remote execution;
the recorded attempt count is not spawn or remote-execution attestation.

The 2026-10-14 owning hybrid coordination authorizes a bounded generic
diagnostic extension: additive, versioned structural refusal observations from
the original operation clock, truthful spawn disposition, and independent
stdout/stderr count and completion states. Keep legacy meanings, failure
behavior, deadlines, cumulative byte caps and fallback policy unchanged.
Failed bytes, argv, environment, raw errors and content digests stay private.
Unavailable or partial observations must say unknown or lower-bound explicitly.
That block is delivered as the versioned `refusal_observations` payload
described under the supported bounded surface above. It reports structure from
the refused operation only: it does not capture, aggregate or drain beyond the
existing bounded retention, and it adds no observation subprocess.

The leader remains unreaped while either pipe is incomplete. Pretermination
leader state is reported explicitly unknown unless safely observed without
reaping within the original budget (the existing `try_wait` window); no new
subprocess or post-deadline observation is implied. Host-client group
cancellation does not prove remote cancellation or grant cleanup authority.
Controlled private transport proof is separate from the selected image's
PATH-resolved shell and login-input admission, and the observations cannot
establish the historical deadline's cause, a remote process, or any consumer
diagnosis: they distinguish missing host transport observations, nothing more.
No qualified binary or consumer admission is claimed by this source delivery.

### Activation failure and recovery boundary

The 2026-10-14 Acowtancy report establishes a consumer observation: a scoped
bring-up can time out before route registration despite containers starting.
Sibling exit codes and a recurring transient health-check timer collision were
also reported. The proposed link between the timed-out process, log pipes and
SIGPIPE is unestablished; an exit code alone does not identify the sender or
pipe owner. Current Compose startup already requests `up -d`, and scoped
non-interactive retirement already supports `container retire --yes`.

The requested recovery follow-through must preserve explicit failure-state
reporting, exact project/service/container ownership and fresh published-port
evidence. An unavailable inventory cannot authorize a route or be treated as
an empty or ready stack. A later exposure reconciliation must preserve sibling
routes and running exec sessions rather than require whole-stack recreation.
Effigy recreates no service to restart it: the `restart: unless-stopped`
policy `up` applies through the runtime does that. Existing retirement
confirmation does not authorize agents to delete the reported live stack.

Detached publication retains the originally admitted context across probes and
requires it at the locked route save. A publication refusal does not rewrite
its marker from changed inputs. The checked interval and cooperative-source-
writer limits are owned by
[the gateway route trust contract](033-gateway-route-table-trust-contract.md#detached-admission-at-publication).
Detached JSON also reports `activation_stage` from a closed vocabulary:
`preparation`, `reconciliation_inventory`, `compose_activation`,
`admission_record`, `readiness`,
`runtime_integrations`, or `persistent_owner`. This identifies the checked
caller boundary without exposing backend output, argv or environment. It is
not a cause attribution, an absent-resource verdict, or readiness proof.
While that stage is `preparation`, `preparation_step` identifies the checked
boundary: `declaration`, `policy`, `admission`, `validation`, `runtime`, `mounts`,
`inventory`, `refresh`, or `dispatch`; it is null outside preparation.
`failure_kind` is one of `endpoint_observation_unknown`, `endpoint_store_refusal`,
`invocation_refusal`, `managed_readiness`, `managed_listener_exposure`,
`gateway_route_refusal`, or `other`;
`identity` names the requested environment and checkout. These closed codes do
not turn an unavailable observation into absence or stop authority. `cause`
carries the underlying refusal itself — for example the gateway claim or
admission refusal that stopped the run — with secret-shaped `key=value` values
redacted and the text bounded. It is the actionable cause the earlier envelope
discarded, not backend output: no environment, argv or unredacted secret value
is retained.

Restore that admitted context before supported reconciliation; unavailable
context cannot authorize recreation, cleanup or guessed exposure.

Effigy does not recreate a stopped service to repair it: the `restart:
unless-stopped` policy `up` applies through the runtime is the restart path, and
`container retire --yes`
removes owned mutable volumes only when the operator asks. Retained file
markers establish only fixture non-mutation, not real engine volume preservation
or live exec/session continuity.

Source and controlled private-process proofs may establish the generic
mechanism. They do not retrospectively explain the reported exits or qualify
an unobserved real Linux backend. Live profile repair, held-resource cleanup,
consumer proof waivers and global installation remain separate boundaries.

Runtime activation planning belongs to `effigy-runtime-plan`. The runner
runtime-prep modules are side-effect adapters for that plan: they may start
the runtime, perform readiness checks, reconcile aliases/routes, and hold the
environment, but they must not invent a separate activation model.

## Dead-owner collection (loopback pool and domains)

The gateway holds one live route per domain. A different checkout takes
over when the recorded owner path is missing or the numeric upstream
definitively refuses a connection within the observation budget. An uncertain
observation keeps the existing claim. Named lifecycle commands withdraw
the environment's own routes, and retirement releases the whole checkout.
A route whose target is briefly down stays until its owner withdraws it or
the domain is claimed again.

The route table is the whole record of loopback ownership. An address
is in use while any route references it as its `dns_ip` or target. Aliases
reuse a checkout's addresses where their TCP bindings are compatible. A
different upstream on the same address and port needs another pool address.
Removal and its endpoint claims commit together. Route registration also
drops routes whose recorded checkout path is gone, freeing their domains
and addresses. A released address is immediately allocatable, and the gateway answers DNS with a
one-second TTL. The pool is the 250 addresses `127.1.0.1`-`127.1.0.250`, sized
for worktree churn. On macOS the standard gateway asks the bind broker to
install a pool address as a `lo0` /32 alias before binding its first TCP service
port. Ports share the alias until the last listener closes. The gateway removes
its aliases on shutdown, and setup retires the legacy job that installed the
entire pool.

Host-process status preserves an unreadable journal as `unknown`, with its
diagnostic alongside the log locator. Stop reports retain request, custody and
settlement failures instead of claiming a missing or stopped process. A managed
session that cannot read pending stop requests fails that phase and settles;
unknown request state never permits another start or readiness attempt.

### Detached activation failures

A detached `container up` that fails before or during admission reports the
underlying refusal in both text and JSON. The JSON failure keeps the sanitized
cause, the activation stage, the preparation step when the stage is preparation,
and the environment/checkout identity, alongside its unavailable state, failure
kind and recovery advice. Secret-shaped `key=value` details in the cause
are redacted and the cause is bounded; the generic reconciliation advice never
replaces the actionable cause.

A settled activation whose exposure is partial is not an unavailable
activation, and it reports differently. Its state is `partial`, its phase is
`listener_exposure`, its `failure_kind` is `managed_listener_exposure`, its
`readiness` is `verified` and its `exposure` is `partial`. It carries
`exposed_routes` (`domain -> target` for every route this activation published)
and `withheld_routes`, one entry per failed listener with its `listener`,
`route_domain`, `status`, `observed_status`, bounded `detail`, bounded
`output_tail`, `log` and its own `restart` recovery. `activation_stage` keeps
the stage the activation reached, and the text form names the same published
and withheld routes. A host listener that answers the wrong status withholds
only its own route; it never withdraws an unrelated verified container route
(effigy#455).

## Handoff contract

Effigy has two valid execution modes inside a running container:

- container-local Effigy handoff
- raw container exec

The decision may depend on container capabilities, but the recursion guard
must be one shared contract.

The runtime handoff marker is:

- env var: `EFFIGY_INTERNAL_CONTAINER_HANDOFF=1`

Meaning:

- when present inside the container, Effigy is already executing inside a
  container handoff
- routing must not recurse back into container dispatch
- `stay_in_shell` and related handoff-only behavior must treat that state
  consistently across managed and standard surfaces

The marker name and meaning are product contract, not incidental plumbing.
`EffigyRuntimeContext` captures marker presence at process entry; downstream
runtime code should consume that captured state when a context is available.

Guest-local shell and exec resolve only manifest execution coordinates: the
container name, selected service and working directory. They never load host
container policy, resolve host catalogs or mounts, render Compose, allocate
ports, mint checkout scope tokens or probe a host backend. A missing host-side
Compose file or catalog does not prevent an already-running guest from
executing locally. Bounded guest commands preserve the same deadline, output
budgets and JSON schema as host-routed commands.

A task admitted inside that handoff keeps its own task state beside the
container's HOME (`<HOME>/.effigy/guest-checkouts/<checkout-digest>/.effigy/state`,
private to the workspace user), not the mounted checkout's `.effigy/state`.
That path is the intentional read-only host-state mask, so the guest journal is
opened, gated and settled locally while host state and secrets stay masked
(effigy#1037). Host placement is unchanged: a host run still owns
`<checkout>/.effigy/state`. A guest with no absolute HOME refuses and names the
missing fact instead of falling back to the host root.

### Generated host-port preparation

Host ports are assigned by Compose or the OS. A generated service publishes
`<publish-address>::<container-port>`, so Compose picks the host port when the
service starts and Effigy reads it back from the running container when it
registers the route. Nothing is reserved, recorded or released, and no port is
"owned" across runs.

A manifest may pin a fixed host port in `[containers.<NAME>.host].ports`. The
pin is rendered as written; `up` refuses one another process already holds,
naming the holder. A runtime-scoped checkout takes an OS-assigned port for that
binding instead of competing for the primary's pin.

`[containers.<NAME>.host].stable_ports = true` opts into a stable port: one
derived from the checkout path and the published container port, and never
stored. Deriving reads nothing but those inputs, so an unchanged stack renders
the same port every time and a re-up recreates nothing; if the derived port is
taken, the runtime's bind failure names it. A shared backing service uses the
same derivation because the environment variables an app render injects need
its port before the app starts.

Prepare allocates no port and no loopback alias: a generated environment's
alias address belongs to the routes registered at `up`.

### Bind-source preparation

Policy assembly and validation resolve declared media paths and `shared_cache`
mounts without creating their directories. Activation calls
`policy::mounts::prepare_container_mount_sources` before Compose uses them,
including detached admission and task preparation. Media sources are revalidated
against the checkout at Prepare; other host mounts remain user-owned.

### Loopback alias addresses

Policy resolution reads the route table without writing it. An aliased route's
address is the checkout's recorded one, or the lowest pool address no route
references, and the registration transaction decides it; shared services and
environments without published ports use the same checkout address.

Nothing is allocated before rendering and nothing lives until `down`: the
checkout's routes are the record, they are written after the environment starts,
and `down` or retirement frees the address by removing them. No manifest change
is required for existing consumers.

## Container manager contract

Runner-facing container operations must route through `ContainerManager`.

This covers:

- backend selection
- compose invocation shape
- container exec and shell operation shape
- copy, logs, status, stats, up, and down operation shape
- backend-owned repair or retry behavior
- attached-session interrupt closeout
- internal operation reports

Backend-specific Docker Compose and Colima/nerdctl behavior belongs behind the
manager facade. Runner command modules may request a container operation, but
must not branch on backend internals or construct `docker`, `colima`, or
`nerdctl` process commands locally.

The detailed manager contract lives in
`012-container-manager-contract.md`. The cross-pipeline runner boundary lives
in `015-runtime-operation-pipeline-contract.md`.

## Activation ownership

Effigy has two valid ownership models for container-backed local work:

- public shell/session ownership
- non-shell task activation ownership

These must not drift by caller path.

### Public shell/session ownership

This covers:

- `effigy dev`
- `effigy workspace`
- `stay_in_shell` handoff flows

Contract:

- Effigy prepares the runtime for interactive access
- gateway/public route exposure must be reconciled before the shell opens
- session shutdown ownership depends on whether Effigy completed runtime
  readiness for that shell

This is not held task activation.

### Non-shell task activation ownership

This covers:

- standard routed tasks with `run_in = "container"`
- deferred requests with `[defer].run_in = "container"`
- bootstrap `run` steps that dispatch into a container without opening a shell
- Rhai `exec::run(...)` requests with container runtime policy

Contract:

- the runtime-prep phase runs before user command dispatch
- the command holds its environment through a session run for as long as it
  uses it ([053](053-environment-reconciler-contract.md) §4)
- a stack the activation starts is held and stays warm for five minutes after
  the last run using it ends. Another run can reuse it and restart the timer.
  [Contract 053 §5](053-environment-reconciler-contract.md#5-retention-and-idle-stop)
  defines the timeout and the environment variables that override it.
- a stack that an explicit `effigy container up` left running is persistent:
  task activation borrows it and never stops it, and only an explicit teardown
  ends that ownership - every `effigy container down` form that stops the stack
  (`--global` and cwd-scoped included)
- holding must not depend on whether the request came from deferral or
  explicit task routing

This is the required shared contract for warm non-shell container reuse.
Task-shaped requests should reach this contract through
`TaskExecutionRequestBuilder` and a resolved execution plan.

## Catalog sources in workspace guests

Catalog resolution is host authority (Q-005). Workspace preparation installs
the Effigy binary only; it copies no catalog content into the guest and keeps
no guest catalog state. A guest Effigy resolves services from the same
checkout-local sources the host does: the mounted project catalog, and the
bundle and `[catalog.sources]` snapshots pinned in `.effigy/sources.lock.json`.
Only a host `effigy bundle sync` moves those pins; inside a workspace it
refuses. The v0.14 selected-pack handoff (`service pack status` and
`service pack install --path --prepare-content` inside the guest) is retired
with the catalog-pack runtime, and existing guest pack stores are ignored.

## Workspace identity and disposable build paths

When a container declares `workspace_user`, these entry paths must prepare
declared disposable Rust build/cache paths for the resolved numeric uid/gid
before children launch:

- headless workspace / public session handoff
- primary-service `effigy exec`
- routed and deferred container tasks

Plain primary-service `effigy exec` requires that the primary service is
already running. If it is down, Effigy reports `effigy container <NAME> up`
and returns before workspace repair or the requested child. `effigy dev` is
also a project start path. Plain exec does not start the VM, service, or
gateway. Explicit `container up` and the existing routed-task activation path
continue to own provisioning.

Preparation classifies each declared mount from current policy and compose
source, not from the host login name:

- Effigy-owned named volumes exclusive to the primary service, and
  image-layer home caches: repair unowned nested contents, then verify
  actual read/write/create-lock as the resolved non-root user. Repair is one
  bounded `find -P -xdev ! -type l ... -execdir chown -h` exec per volume
  (runtime round trips are O(volumes), not O(files); native traversal still
  scales with entries). Exec preparation batches plan metadata and numeric-user
  access checks; one bounded ownership scan checks all owned paths and launches
  the bulk repair only for dirty volumes. Clean paths therefore launch no
  repair. Effigy rechecks on every exec because nested permissions can change
  through external writers and the current runtime provides no exact cache
  invalidation signal; no cached pass skips those checks. `-execdir` runs
  `chown` on `./name` from a directory fd held by `find`, so an intermediate
  directory swapped for a symlink mid-run cannot redirect ownership changes
  outside the volume. It needs GNU findutils in the image; without it repair
  fails not-ready. The child is bounded by a 600 s cap (or the caller deadline
  if sooner) and reaped on expiry. The batched ownership scan has the same cap.
  Recursive scans prune every declared child mount path from the current
  compose ownership plan, including bind and nested-volume targets. `-xdev`
  remains an additional guard; path pruning also protects mounts that share a
  filesystem device. A nested owned volume is scanned in its own scope after
  the parent scan skips it. A nested host bind is checked for read/write access
  as the resolved numeric workspace user, without comparing its observed owner
  to that identity and without creating a probe file in the bind. Unwritable
  binds fail with the mount source and numeric-user repair guidance; Effigy
  never repairs their root or contents. Scans never follow symlinks or leave
  the current repair scope. Readiness requires a post-repair unowned listing,
  a scope identity re-check and the access probe, not chown exit alone.
  Private acceptance (disposable container from a
  local GNU-find image, no host mounts or network, `--ignored` case in
  `test:workspace:rust-ownership:bulk`): 44339 entries over three volumes were
  repaired to 501:20 in 3 runtime execs and 193 batched native `chown`
  invocations (about 2.2 s real; the per-file model would be 88678 execs), then
  to 1000:1000, with content manifests identical, numeric-user
  read/write/create verified, idempotent reruns doing no chown, a deep failing
  path returning not-ready after partial progress, and the directory-swap race
  leaving outside files untouched (the old `-exec` form escapes). This is a
  private fixture, not installed-consumer acceptance
- bind-mounted rust `target` or cargo paths: verify only; never chown host
  source, siblings, or shared caches
- named volumes written by two or more compose or managed services: rust
  caches verify only; other shared named volumes are forbidden. Sharing is
  decided by the actual writer set, not by every reference: a service whose
  compose entry mounts the volume read-only (effective Compose short `:ro`
  or long `read_only: true` semantics, resolved across every declared
  overlay and managed volume) is a consumer, not a writer. An Effigy-owned
  primary volume with exactly one writable service therefore stays
  repairable even when Nginx-style services mount it read-only. A service
  whose access mode is ambiguous or malformed conservatively counts as a
  writer, and the primary's own read-only mount keeps non-mutating
  authority: a writer elsewhere never grants the primary mutation power
- read-only, external, or foreign mounts: refuse mutation; fail closed when
  they are declared rust caches

Dependency volumes (Composer `vendor`, JS `node_modules`) that remain
nonrepairable under the rules above - two writers, external or foreign
sources, or a read-only primary mount - are still probed and verified, never
silently omitted. Preparation checks numeric-user read/write access on them
and refuses readiness when it fails, without mutating them; doctor reports an
actionable `container.workspace-ownership` finding for an unusable dependency
volume instead of a clean bill. Doctor stays read-only: no write probes,
chown, or restarts, and an expired or unavailable observation stays
incomplete rather than clean or a permission fault.

A matching owner at the mount root is not enough. Nested unwritable
`target/debug/.cargo-build-lock` and Cargo `registry/src` / `git/checkouts`
must be repaired when the path is owned-disposable, or reported with an
exact safe command (runtime profile, container, path, numeric identity)
when it is not. Failures are not swallowed and must not claim ready.
Symlinks and path escapes are not followed. World-writable `chmod 777` and
recursive host-source chown are forbidden. Repair may restore owner write
(`u+w` / `u+wx`) on owned disposable paths after a failed write probe.

Tom's 2026-10-05 ruling: “host-mounted ownership is expected, do not
restructure the container to appease ownership.” Preserve intended host bind
layout; do not move a shared cache to a named volume or disable its mount to
avoid ownership preparation. Root-observed ownership differences are
acceptable when numeric-user access works.

`effigy doctor` remains read-only. Finding id `container.workspace-ownership`
covers declared cargo/target mounts, their nested rust lock/cache paths, and
managed disposable paths. It batches read-only metadata for known mount roots
and each required nested path depth, then checks read/write access as the
resolved numeric uid/gid for present non-symlink paths. Overlapping declared
targets reuse a sampled nested path. A sample on a mount stops its later
nested probes; the doctor does not walk the whole tree. Every preliminary
liveness probe (the selected backend's own runtime probe: Colima profile
`status`, or `docker ps` when Docker is the selected backend, then the
primary-service `ps` check, and the SSH-agent socket preflight) and every
metadata or numeric user batch converts the same remaining doctor deadline
exactly once, immediately before spawning, so no subprocess gets a fresh
budget of its own. An already-expired deadline never spawns a probe, and a
hung probe is killed and reaped at that deadline (only its own recorded
process group). The Colima direct-exec path keeps that absolute deadline
through its uncached service discovery and the capture it supervises:
discovery converts the remaining budget once, and a spawn that returns after
the deadline has its owned process group terminated and reaped instead of
being granted a fresh origin. An unavailable batch discards partial permission
samples and reports verification incomplete with its sampled paths; it never
reports a permission fault or clean ownership. A bounded doctor run never
triggers a Colima runtime repair. Stopped, unavailable, and no-workspace-user
states are distinct from clean.

## Alias contract

Effigy owns two related but distinct alias surfaces:

- host-visible local domains and service names
- container-local service resolution needed by container-backed tasks

Those must not be conflated.

### Host-visible alias contract

Effigy gateway and runtime orchestration own the host-visible `.test` naming
surface.

That includes:

- HTTP route domains
- TCP service aliases derived from shipped service catalogs
- project-owned aliases
- shared-service aliases where several project-facing names collapse onto one
  shared backing-service identity

This surface is validated against live runtime port data where needed.

### Container-local alias contract

Container-backed tasks must be able to resolve the service aliases they
depend on from inside the container execution target.

The first guaranteed alias class is:

- TCP backing-service aliases such as `mysql.<site>.legacy.test`

The guarantee applies inside any container target Effigy uses for:

- workspace handoff
- routed task execution
- container-local Effigy handoff

It does not promise that every arbitrary compose service in the runtime sees
those aliases automatically. The guarantee is scoped to Effigy-owned execution
targets.

### Alias source rules

Container-local aliases must derive from the same effective service-alias
model as the host-visible TCP alias surface.

That means:

- project-owned aliases keep their declared domain
- shared-service aliases may resolve through one shared backing-service host
- explicit route/alias precedence must remain stable

Effigy must not invent a second alias naming scheme for container-local
resolution.

A linked worktree or marked ephemeral clone is included in the guarantee. Its
container targets resolve both the canonical declared alias
(`postgres.<apex>`, the value application configuration carries) and the
scope's effective alias. The canonical name is
attached to the backing service on that scope's own Compose project network,
next to the scoped name, so it can only ever name this checkout's backing
service. Compose projects, networks and volumes stay per scope; the
host-visible HTTP route keeps the scoped apex and application configuration is
never rewritten. An explicit route for the canonical name keeps its precedence
over the generated alias.

Host-native execution in a scoped checkout needs the same resolution without
machine-wide DNS and without another scope's route. A host process cannot be
given a Compose network alias, and the gateway answers one route per domain, so
the declared name stays with the checkout that published it. Effigy therefore
resolves the canonical declared alias in every environment it delivers to a
host run in a scoped checkout (`crates/effigy-core/src/host_alias.rs` is the one
rewrite, used by the runner and by the managed session's run specs):

- a task's own `env`
- an env-schema value, plain or `@sensitive`, including one read from `.env`
- a declared secret env value
- a sequence step's environment, including values chained from earlier steps
- a managed session's process plan (`mode = "tui"`), its entry `env`, its
  sequence steps, its `setup` steps and the nested task references it renders
- a configured test suite's own delivered environment, its rendered command,
  and the step environment of that suite's `setup`/`teardown` commands — proved
  for the suites the run selects, before any suite starts
- a value the child would otherwise inherit unchanged from the caller's
  environment, such as an exported `DATABASE_URL`, for a host task, a sequence
  step, a managed host workload and a selected host suite with its lifecycle:
  each naming an endpoint is resolved and proved like a declared value and
  delivered to the child

Each is delivered with this checkout's effective alias in place of the
declared one. That env map is the one Effigy already owns: a consumer whose
configuration carries `postgres.<apex>` reaches its own database with no
manifest change, because the delivered value wins over the app's own `.env`
read as it already does for an env-schema value. Value source precedence is
decided first and is unchanged — a task's `env` still beats an env-schema
value, which still beats a `.env` value or a schema default — and the winning
value is then resolved.

Only an endpoint is rewritten: a value that is exactly the host, the host of a
URL authority (`scheme://host`, `user@host`), or a host carrying its own port
(`host:5432`). URL credentials are never the host: a name that appears in
`user:password@`, or a URL naming another server, keeps its exact bytes and
proves nothing. Text that merely names the alias keeps its exact bytes — a
search pattern, a JSON blob, a comma-separated list, a note, or a longer host
such as `postgres.<apex>.example.com`. Effigy rewrites the environment it
delivers; it never rewrites a command body or configuration text it only passes
through.

A managed session proves the alias in the processes it places on the host and
nowhere else: a container-routed session keeps the declared name in its own
processes, which its target's network answers, and resolves the scope's alias
only in the entries it runs on the host.

Before the child starts, Effigy proves the alias: the record for the effective
domain must belong to this checkout's path, must carry a published upstream
port, and that upstream must accept a connection within the gateway's own short
deadline. A record left behind by a stopped stack is stale, not published. The proof reads the endpoints Effigy delivered, with the same shape rule
as the rewrite, so text that merely mentions an effective alias proves nothing
and refuses nothing. A missing route, a route another checkout owns, or a route with no
published port refuses the run with the declared alias, the backing service and
`effigy container <NAME> up`, and the task's command never runs. A primary
checkout keeps its declared name and resolves nothing, and a container-bound
run is untouched: its target's own network already answers both names.

A worktree's first host run is scoped: Effigy records the checkout's scope
token before resolving, exactly as the container path does, so a fresh worktree
never falls back to the declared names. A checkout that names no default
container environment still resolves its aliases from all of its environments.
A container registry this scoped checkout declares but Effigy cannot read is
refused — without it there is no way to know which names belong to this scope,
so host execution could quietly deliver the canonical alias and reach another
checkout's service. A sensitive value the declaring environment overrides — the
task's own `env`, or a sequence step's — is dropped rather than delivered, so it
is neither resolved nor proved: the declared value outranks the secret source.
An inherited value is resolved and proved **at the boundary of the child that
receives it**. Only that child's own *spawn-level* delivered environment — its
task `env`, env-schema values, secrets, and a suite's `env` — keeps a key from
being re-resolved, so the source that wins still wins. A `setup` step is its own
statement in the same script, and a key that merely appears in a command's text
(log line, pattern, quoted literal) is no assignment at all: neither hides the
caller's value from the workload or suite command that inherits it. A managed
session decides inherited values per host workload so a value no workload
receives is never proved, its client hands the resolved values to its supervisor
in the supervisor's own environment, and the supervisor inherits what was
proved. Managed plans carry declared delivery beside the rendered command;
command text never supplies that fact. A chained sequence carries only keys
delivered from its first statement.

A plan (`--plan`) runs nothing, so it refuses nothing: a task plan renders the
aliases it would deliver, and the built-in `test` plan keeps the declared
names.

## Fallback ownership

Compose backends do not all materialize runtime features equally.

When a supported backend fails to provide the required alias behavior or other
covered runtime guarantees directly, Effigy may repair that gap during the
runtime-prep phase.

That fallback is legitimate product behavior when:

- the repaired state preserves the documented runtime contract
- the repair derives from the same effective model as the non-fallback path
- the repair is scoped to Effigy-owned execution targets

The current expected fallback class is:

- container-local TCP alias reconciliation when the backend does not expose
  service aliases reliably inside the execution target

Fallback ownership must stay explicit in code and docs. It is not acceptable
for one surface to rely on backend luck while another surface performs the
repair.

The same rule applies to task activation:

- one non-shell caller path must not hold its environment while another caller path
  tears the runtime down immediately
- one caller path must not reconcile gateway/public routes while another
  caller path silently skips them for the same container policy

## Failure semantics

If runtime preparation cannot establish the contract required for the selected
execution target, Effigy should fail before dispatching the user command.

Examples:

- the target service never reports Running with a healthy status
- required alias reconciliation cannot resolve its backing service
- runtime policy and live runtime state disagree in a way Effigy cannot repair

Failure should report the runtime guarantee that could not be established, not
just the downstream task failure it would have caused.

A scoped worktree whose running primary service reads a different checkout
fails before task execution. Effigy removes the temporary probe on both success
and failure. A sibling's live runtime and persistent data are left alone.

## Validation direction

This contract should be covered by targeted compatibility tests rather than
large generic runtime smoke tests.

Artifact-recovery and reverse-handover fixtures isolate `HOME`; compiled
children also use the fixture cwd. Run identity and admission follow
[contract 049](049-heavy-validation-admission-contract.md).
Bounded-exec public children snapshot inherited handoff markers under the
same test environment lock used by their mutators.
`test:environment:ci` covers these fixtures, DNS and Compose generation,
mkcert mounts, and health-check recovery in isolated and shared test processes.
The environment snapshot proof checks the child-spawn boundary directly.
Artifact identity and legacy-namespace matrices give each case its own test
and per-test timeout. Semantic public-path fixtures allow kernel/process startup
within their absolute operation budget; deadline-refusal cases still require
refusal at the original deadline and preserve all byte/phase assertions.

The minimum proof set should cover:

- managed execution and standard execution reaching the same handoff semantics
- workspace handoff and bootstrap-backed task execution sharing the same alias
  guarantees
- runtime prep repairing backend-sensitive gaps before the user command runs
- compatibility behavior on the supported Colima + `nerdctl compose` path
- runner container commands routing through `ContainerManager`
- container-targeted execution plans consuming captured runtime context instead
  of caller-local cwd/env probes
- runtime activation plans preserving repo root, repo override, policy name,
  container identity, and hold policy across `effigy exec`, workspace, and
  managed surfaces
- one primary checkout and two marked linked scopes, proving each host run
  receives only its own scope's declared backing-service alias, that the alias
  reaches only that scope's own backing service, that an absent backing service
  refuses before the command runs, and that a primary checkout, a plan render
  and a container-bound run keep the declared name

## Drift triggers

Update this contract when Effigy changes:

- the handoff marker name or meaning
- where a task admitted inside a handoff keeps its own task state, and what
  proves the mounted checkout's host-state mask is left untouched
- which execution targets receive container-local alias guarantees
- the boundary between gateway-owned and runtime-owned alias behavior
- the runtime-prep steps required before exec or handoff
- the supported backend fallback model
- runner-facing container manager operation ownership
- runtime context facts used by container-backed execution
- runtime activation request/plan/report fields
- which host runs receive scoped declared-alias resolution, and what proves a
  scope's backing service before such a run starts

## MinIO service retirement

MinIO is unsupported (Tom, 2026-10-28, v0.15, effigy#424). Effigy removed the
built-in `minio` catalog service: `effigy service list` no longer offers it, and
a manifest whose `catalog = "minio"` would fall back to it is refused with a
message naming `silo`, never remapped. Q-005 precedence still applies: a
project, bundle or declared source that defines its own `minio` fragment
resolves from that source, and list and render name it. Silo keeps the
`MINIO_ROOT_*` environment names and `minioadmin` default credentials as its own
compatibility surface, not as a MinIO service. Existing MinIO volumes and data
are not migrated, deleted or otherwise touched, and Convergence is neither a
migration target nor edited.

## Owned completion observation and stop authority

A bounded process-table observation can be unavailable while Effigy still owns
an unreaped child and its created process group. That unavailable observation
must not abort the existing TERM/KILL sequence or reset its clocks. The original
grace (minimum 100 ms) and fixed two-second force phase remain unchanged.
Production observes exit with the kernel's own non-reaping child peek and
inventories group members through a bounded process-table capture; tests inject
only negative outcomes and use real owned children for positive completion.

Only positive root-exit and whole-group settlement evidence followed by the
actual owned wait permits reaping and a successful exit status. Persistent
observation uncertainty leaves the generation held. An actual wait failure
remains fatal and held; it is not retried as observation unavailability. A signal
permission refusal remains a refusal unless positive settlement and actual wait
resolve the race. Because macOS answers a group signal with `EPERM` when every
remaining member is a zombie (papercut 91d3fd91), a refusal from a group this
spawn path created is decided by a fresh live-member inventory: no live member
settles the group, while a live member that refused and an unreadable inventory
both keep the refusal. A zombie member holds no workload, so it keeps no group
open. Process IDs and status observations grant no signal authority, and no
signal is sent after reaping.

This correction changes no unsafe/FFI block, doctor deadline, admission,
container cancellation or public API.


### Exit observation evidence and published dependent replacement

The owned child's exit is no longer sampled from `/bin/ps`. `waitid` with
`WNOHANG | WNOWAIT` reports the retained child's exit without reaping it, so the
Child keeps pinning the PID and group and only the actual owned wait supplies a
status (papercut 24e9c4ab). The observation is retained once the kernel reports
the exit: macOS consumes the wait state for a repeated non-reaping peek and an
exit is monotone. `ECHILD` after the owned wait, and an expired deadline, remain
unavailable observations, never clean ones. The earlier `ps`-based typed
categories, its 500 ms per-capture cap, its 64/128-byte limits and its SHA-256
diagnostics are retired with the sampler; no parser fallback or absent-PID
inference authorizes reaping or signals.

Group membership still comes from a finite bounded `ps -Ao pid=,pgid=,stat=`
inventory, which retains only member PIDs and whether each holds workload.
Captured output, arguments, environment and credentials are excluded.

The controlled public proof publishes both a dependency and its dependent,
replaces the dependency's child generation in the published phase, then requires
a new dependent generation with the current dependency assignments after actual
owned-group settlement. Scoped teardown must preserve sibling and foreign
listeners. It uses private host fixtures and the production native observer; it does not
certify consumer VM cleanup, real Linux or remote cancellation.


## nerdctl health-check rendering — 2026-10-24

`nerdctl compose` does not support the Compose `CMD` exec form of a health
check. It logs that it converts the form and joins the argv with single spaces,
unquoted, into one `--health-cmd` for `/bin/sh -c`, so an argument holding a
space or a shell metacharacter changes the command: the dbgate and phpMyAdmin
probes exited `sh: 1: Syntax error: "(" unexpected` on every interval, and
every stack containing one stayed unhealthy (effigy#324).

Effigy therefore renders every `services.<name>.healthcheck.test` exec form for
the nerdctl backend as `["CMD-SHELL", <each argument quoted for /bin/sh>]`. The
rule lives in the render (`policy::render::healthcheck`), so it covers catalog
fragments, extracted fragments and project fragments in the one immutable
generation. `CMD-SHELL`, `NONE` and bare-string checks are left as written, and
a Docker render keeps the exec form Docker honours.

A stack whose checks use the exec form gets a new nerdctl render digest. That
is expected: the next `container up` publishes the new generation and Compose
recreates the containers whose configuration changed (generated stacks already
pass `--force-recreate`), so the corrected check replaces the broken one.

A catalog check that needs an argument with a space or a metacharacter — a
`node -e` or `php -r` probe — writes shell form with its own quoting, so it is
exact on any backend instead of depending on the render's conversion.

## MariaDB catalog init process — 2026-11-26

The MariaDB catalog fragment declares `init: true` on every backend (effigy#1130).
Its health check runs `healthcheck.sh` every five seconds. Children that such a
script can leave behind are reparented to the container's PID 1, which is
`mariadbd` when no init runs, and `mariadbd` does not reap them. Long-lived
local containers were reported to accumulate zombies this way. The qualification
below did not reproduce that, so the init change is justified as reaping
orphans in principle, not as a proven fix for the reported zombies.

With `init: true`, PID 1 is an init process that reaps orphans and forwards
signals. Docker runs `docker-init`. `nerdctl` maps the key to `--init`, which
runs `tini`. The `effigy` Colima profile's VM ships `/usr/local/bin/tini` (nerdctl
2.4.2), and the `default` profile runs the Docker runtime, so it is not a
nerdctl target. The entrypoint execs `mariadbd`, and `tini` forwards SIGTERM to
its child, so a stop still reaches `mariadbd` directly and shuts it down
gracefully.

The key changes the render digest of every MariaDB stack, shared MariaDB
included. The next `container up` recreates the MariaDB container once and
reuses its named data volume. The exec-form health check is rendered as before.

Qualification on 2026-11-26 used a disposable containerd profile with the same
components as the `effigy` profile: nerdctl 2.4.2, containerd 2.3.1 and runc
1.4.2. The stack was Effigy's own render from this checkout's build
(`effigy container render`), with its named data volume renamed in one copy.
A control copy had `init: true` removed. `nerdctl compose` translated
`init: true` to `--init`. The `init` container ran `tini` as PID 1, and the
control ran `mariadbd`. Both reported `healthy` across ten minutes of 5s
intervals, 40 samples each, with zero zombie processes in either. The zombie
condition did not reproduce on this path, so this run shows no reaping benefit.
A SIGTERM stop took 3 seconds and exited 0 in both, with `mariadbd: Shutdown
complete` logged. The shared MariaDB was not touched.

An earlier run on nerdctl 2.3.1 with a hand-written Compose file of the same
shape gave the same health and zero-zombie results over three minutes.

Not proven: reaping of the reported zombies under the original incident's
conditions, which may need a longer window or a different probe path.

## Barge container leases

Effigy reserves per-profile container slots through the pinned Barge library
(effigy#1143, effigy#1144). Barge owns the reservation; Effigy starts, stops and
labels stacks.

**Pass-through.** Without a Barge account holding container state, or when the
profile is not declared (`NotManaged`), no lease is taken, no label is rendered
and no Barge state is created. Unreadable Barge state is an error.

Barge's `barge_containers::leases` owns acquisition, wait and sweep coordination.
Effigy adapts runtime inventory and teardown and retains the existing sweep-lock
directory for interoperability. Checkout lease records remain under Effigy's
gated record boundary.

Barge's `ProcessTransport` is non-interactive and accepts buffered stdin with a
new relative timeout. Effigy's direct Colima exec also inherits terminal and
TTY streams and carries one absolute deadline through target verification and
execution, so that path remains in Effigy. The kernel remote adapter retains
its secret-free relay and sentinel recovery.

**Acquire before apply.** `container up`, a task activation's apply and the
`effigy-release` builder acquire `(profile, project)` before Compose runs. The
owner is the Barge worktree lease holding the checkout, else the checkout path.
Workers are linked worktrees, ephemeral clones, CI, detached `up` without a
terminal, and the release builder; everything else is interactive. A full pool
waits, sweeps, then refuses before any apply, naming the active worker leases
(project, resolved worktree or checkout owner, and ended reason when retained)
in both the wait notice and the refusal.

Builder placement is Barge's run layer. The Linux workspace artifact builder
reads the declared run targets through `Barge::run_targets()`, which returns
`None` only when `run-targets.json` is absent, and resolves its target with
`Barge::run_resolve`; Effigy does not parse that file. It resolves its target
with the checkout-scoped Compose project. With no declared
remote machine, or with no Git identity to reproduce (no `origin` or no HEAD),
it resolves `local_only`. A matching Linux host builds natively in private
scratch; otherwise the supported local container is the managed
`effigy-release` Colima profile. Other selected profiles are refused by name.
With a declared remote machine and a Git identity, it resolves `local_allowed`
and a matching remote machine with a free slot builds the artifact; see
[contract 012](012-container-manager-contract.md#remote-linux-workspace-artifact-placement).
A local resolution reserves a persistent worker slot before resolution, which
adopts and holds it for the build; the retained stack keeps that reservation
until it is stopped. An ended prior builder lease requires stopping that
retained stack before retrying. Without run targets, the existing builder path
remains in use. When run targets declare no matching platform for the requested
target, local or remote, the standard local builder path remains in use.

**Label.** The ID is recorded in
`.effigy/runtime/barge-lease/<profile>.<project>`, and every render of that
environment adds `barge.lease=<id>` to each generated service. Only generated
stacks are leased. Shared backing services and inline workspace containers are
not.

**Hold.** Attached sessions, task-started stacks and builds hold the lease in
their process. A managed run holds it until it settles; the idle reaper takes
the hold from the exiting command before that command ends. A persistent stack's
lease is unheld, and a task's ensure never demotes it. An attached session that
leaves its stack running promotes its lease to persistent before releasing its
own hold; a borrowed task hold remains with the task. Barge keeps the same ID
and the running stack needs no teardown.

**Immediate return.** Each teardown Effigy performs returns the lease in the
same step, only after it succeeds: every environment stop transition (`down`,
`down --global`, handover, failed attached `up`, attached session and managed
run stop), `reset`, the idle stop, `down --project`, and `retire` /
`retire --dead` for a stack with no container left. Deleting a profile's VM
(`profile purge`, `profile recreate`, `uninstall`) returns every lease of that
profile. A failed bring-up returns
its lease when it never applied a newly acquired one, or when no container of
the project is running. A failed teardown keeps the lease. A narrow peer
data-service stop is not a teardown.

**Sweep.** Only crashes and ended owners wait for the sweep
(`HoldReleased` keeps volumes, `OwnerEnded` removes them), run before and during
acquisition and by `effigy container prune`. Pre-acquisition and subsequent wait
slices run an ended-only sweep that inspects Barge state first and makes zero
Colima calls when no lease on the profile has ended; only the first full-pool
wait slice and `effigy container prune` run an orphan `list_containers` scan.
Per-profile sweeps serialize across processes on an advisory file lock under
`<barge-state>/.effigy-sweep-locks` (non-blocking during acquisition wait slices,
blocking in `effigy container prune`) and re-read Barge status after acquiring
the lock so concurrent waiters skip already-returned leases. A release builder
whose previous lease was returned may be recreated even though its environment
record is still active.

**Renewal.** When the owner of a `HoldReleased` lease acquires it again, the
lease is returned and a new one taken, without a teardown. Barge never revives
an ended lease, so the ID changes. The next Compose apply renders the new label
and recreates the services, keeping volumes. An exec and a reused release
builder apply nothing: their containers stay, labelled with the returned ID,
and the live `(profile, project)` lease keeps the orphan sweep off them. A live
lease keeps its ID on every re-acquire.

## Barge container substrate delegation

Phase 5B completes the substrate boundary: Barge owns Colima lifecycle,
Docker, nerdctl and Podman adapters, Compose operations and progress, health
probes, lease waits and sweeps, and scope and label primitives. Effigy owns
Contract 052 environment custody, pinned `DirFd` store-gated record and lease
publication, checkout retirement, policy, workspace provisioning, DNS, gateway,
secrets, data seeding, and CLI. Existing scope labels use `com.effigy`.

Pinned `barge-containers` owns the engine-level container primitives underneath
Effigy's policy, workspace, kernel-custody, gateway, data, secrets, and CLI
surfaces:

- **Backend, engine, mount spec, and parsers (`barge_containers::{backend, docker, nerdctl, mount_spec, parse}`):**
  `BackendId`, `EngineCapabilities`, `EngineAbsence`, `Docker`, `Nerdctl`
  (including the `nerdctl/mounts` v2.3.1 label-size estimator), `MountSpec`
  parsing/`${VAR}`/`~` expansion/scope normalization, and container
  `ps`/`stats`/`inspect` decoders. Effigy's `backend`, `mount_spec`,
  `exec::engine`, and `exec::parse` modules remain thin adapters mapping into
  `ContainerPolicyError` and `ContainerExecError` (and adding Effigy's
  manifest-marker fallback for `infer_host_working_dir_from_inspect`).
- **Compose execution, progress, and managed exec-group stop (`barge_containers::compose`):**
  `ComposeTarget` (`Docker`/`Nerdctl`), `Compose` `up`/`kill`/`down_with_progress`/`ps`/`logs`/`logs_invocation`/`exec`,
  `ProgressEvent`/`parse_progress`, `ComposeContainer`/`PsScope`, and
  `Compose::stop_exec_group`. `effigy-containers::exec::compose_ops`,
  `effigy-runtime` (`session::run_attached_container_stream` via
  `Compose::logs_invocation`, `write`, `read`), and runner lifecycle/teardown
  callers execute Compose work through Barge (`run_compose_up_with_env_owner`
  enforcing caller deadlines before every attempt including conflict retries,
  `shutdown_container_with_progress`, `compose_ps_for_policy`,
  `run_compose_exec_for_policy`, `run_compose_logs_for_policy`, and
  `prepare_compose_logs_command`) while preserving K12 secret-free env
  handling (`--env` key-only argv, private stdin/relay, and
  `Compose::up_invocation` retained kernel custody for value-bearing Colima VM
  interpolation), `DetachedOutputRecord` log tail retention, `TerminalGuard` /
  process-group signal teardown on attached sessions, `effigy_ui::steps`
  live-step labels (`ComposeSteps`, `ComposeStepEventExt`), and
  `OwnershipContext` verification before exec-group teardown. Whole-project
  container-preserving `Compose::stop_managed` has no Phase 5A Effigy caller
  (`shutdown_container_with_progress` removes containers via `Compose::kill` /
  `Compose::down_with_progress`, and peer data handover stops only selected
  peer service subsets without caller ownership labels).
- **Health and readiness probes (`barge_containers::health`):** TCP, HTTP, and
  exec probes and budgeted readiness waits (`run_probe`, `wait_until_ready`,
  `wait_until_ready_with`). When Effigy resolves a non-IP, non-`localhost`
  hostname before handing targets to Barge, it preserves the declared URI
  authority (`Host[:port]`) via `HealthProbe::with_host_header`, supplies every
  resolved candidate IP via `HealthProbe::with_fallback_host` so multi-address
  targets (including IPv6/IPv4 localhost resolution) try every address, and
  re-resolves hostnames per readiness attempt through `wait_until_ready_with`,
  while retaining Effigy's `effigy_ui::steps` frames and Compose-inspect
  per-service readiness diagnostics (`health::readiness`).
