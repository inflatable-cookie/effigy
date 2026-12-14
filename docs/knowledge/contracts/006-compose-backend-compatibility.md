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

### VM Compose interpolation

Expected product guarantee:

- a rendered generation carries no Effigy interpolation value, and a plan value
  the VM-hosted backend must interpolate reaches Compose on that backend

Backend status:

- `colima nerdctl` runs Compose inside the VM, so the host process environment
  (including any value the plan forwards for `secrets.delivery =
  "compose-env"`) never reaches Compose interpolation
- `nerdctl compose` accepts exactly one `--env-file` and resolves it against
  paths the VM can read; host paths under the user's home are mounted there
- `nerdctl compose` also hands that file to every service's `nerdctl run`, so
  whatever it holds lands in each container's environment

Private interpolation custody checks compare `st_mode` directly with inferred
octal masks. This preserves the exact permission predicates across libc's
platform-specific `mode_t` widths.

Effigy ownership:

- generated assets are named relatively and resolved by Compose against the
  project directory, so the generation root is never interpolated and no
  container receives it
- a catalog Dockerfile is rendered as `dockerfile_inline` from the generation's
  own content, because Compose resolves `build.dockerfile` against the build
  context (the checkout) rather than the project directory. Every `$` in that
  content is doubled, Compose's literal dollar, because interpolation runs over
  every string in the file and would otherwise blank the Dockerfile's own
  `${…}` and shell `$VAR`. Both backends read it: `nerdctl compose` 2.3.1 and
  Docker Compose v2.17 and later
- only the plan's forwarded secret values travel in the file; the shared
  invocation transform in `policy::render` (reached by attached, detached,
  `config`, `ps`, `logs`, `restart` and shared-service invocations) writes them
  to a per-invocation file `<effigy home>/compose-env/compose-<32 hex>.env`
  and inserts `--env-file` after the Compose subcommand
- every invocation that needs interpolation writes its own file: the name is
  fresh random bytes, never derived from the contents, so nothing is reused.
  The file is created `O_EXCL|O_NOFOLLOW` with mode 0600 and a single link,
  inside `compose-env` verified through descriptor-relative no-follow opens as
  the operator's own 0700 directory (an owned directory with other bits is
  repaired to 0700; a foreign or symlinked one is refused). The value is written
  only after the invocation holds the file's shared lock and the name still
  names that inode
- every secret-bearing VM Compose launch runs in the retained kernel Run that
  owns its transition. `container up` (attached and detached) and the task
  environment's apply borrow that Run through
  `environment::reconcile_owned`, so the Compose child's group, receipts and
  interpolation file all belong to the one owner `Gate(Env)` serialises. The
  launcher enables the Run's helper-backed custody the first time a
  value-bearing launch needs it, passes the complete child environment through
  the custody spec with the delivered values classified as secrets (so captured
  bytes are redacted), and records the child's exit with the Run. A launcher
  with no Run to borrow — a direct-child route, or a private route — refuses
  before spawn, naming the refusal; the file owner still cleans up an
  invocation that never started. Removal first
  moves the name to a quarantine name by a no-replace rename (`renameatx_np`
  with `RENAME_EXCL` on macOS, `renameat2` with `RENAME_NOREPLACE` on Linux) and
  unlinks only the inode it created. Before rename, it checks the original
  name under the directory lock and leaves a mismatched entry in place. It
  rechecks the held and named file's identity, owner, regular-file type,
  single-link count and private mode; a drifted file is retained as Unknown.
  An occupied quarantine name is refused with nothing moved. A platform without a no-replace rename refuses removal before
  anything moves, with no replacing fallback. A foreign entry moved after the
  initial check is restored without overwrite and reported as unknown; a name already gone, or a
  quarantine that vanishes after the move, is never reported as confirmed
  removal. A failed write whose removal also fails returns the write error with
  the cleanup state named as unknown
- before each creation a sweep removes nothing. It counts `compose-` files,
  quarantine names left by an interrupted removal, and legacy `<16 hex>.env`
  files, and reports the count once per process; each stays in place. A free
  file lock does not prove that the Compose group behind a file has closed, so
  removal waits for a durable binding between file, invocation and group. The
  layout never follows a symlink or removes a hard-linked, non-regular,
  foreign-owned or unrecognised name
- a crash leaves its `compose-` file in place until an operator or a later
  durable-binding sweep removes it; it does not claim that every secret copy is
  erased
- threat model, ruled by Tom on 2026-11-01: cooperative directory locking for
  every Effigy writer and sweep. A non-cooperating same-user process that swaps
  an entry after its stat can cause deletion of a foreign entry before any check
  runs, and that deletion is not guaranteed to be detected. A no-replace rename
  does not close that stat-to-unlink window. Effigy locks the verified directory
  across creation, sweep and removal; the per-file lock remains held throughout
  the file owner’s lifetime. The directory lock does not prove group closure
- Tom’s ruling for #534: every secret-bearing VM Compose invocation moves to a
  retained kernel Run; if it cannot be admitted, refuse before spawn. The
  production launchers that carry values are the task apply and `container up`
  (attached and detached); a launch whose custody cannot be enabled refuses
  with that root cause named. Resident Env custody and production Discard
  remain refused until separately qualified.
- a Compose launch refusal is one long line whose end names the cause, so the
  one human-output bound keeps both ends of a line rather than its head only
  (effigy#1003)
- the VM can only read what its Colima profile shares: the checkout and every
  Compose input, and the state home that holds the interpolation file. A
  secret-bearing launch whose interpolation directory the named profile does
  not share refuses before spawn, naming the directory and the profile, instead
  of failing inside the VM as `couldn't find env file`. This is exact: the file
  lives under the Effigy state home, which is normally the operator's home and
  therefore Colima's own default share, so an ordinary host run needs nothing
  extra
- the VM can only read a checkout its Colima profile shares. The runtime
  preflight reads the profile's own `colima.yaml`: `$HOME` is the default
  share, `mounts:` adds to it, and a checkout or Compose input outside both
  refuses before any Compose launch, naming the path and the two fixes (move
  the checkout, or add a Colima mount — the operator's host decision). A
  profile this host cannot read is not guessed at
- the live owner can prepare duplicates of its exact locked file and directory
  descriptions, original name and current original/quarantine phase for a
  custody handoff. Preparation disables drop cleanup and refuses ordinary
  removal; a free lock does not authorize removal. The file lock follows the
  open file description until its last duplicate closes, rather than being
  explicitly unlocked when the original owner drops. A failed preparation
  retains the original owner and leaves its entry for review
- a captured launch's output is redacted **in place**: the delivered value's own
  bytes become `[REDACTED]` where they were (`DATABASE_URL=[REDACTED]`), and
  everything the runtime wrote before and after it is kept, in order. The one
  blocking case is `Redactor::blocked`: when every candidate printable ASCII byte
  occurs in some secret, no replacement exists that a reader could not re-join, so
  `ProcessCore::sink` refuses that stream outright — it returns before writing any
  byte, and because `blocked()` is a property of the secret set, the Compose path
  emits **nothing from the first byte** of that launch, not a prefix. A captured
  Compose invocation therefore returns an empty capture, and its detached relay
  writes an empty retained record; Effigy adds no marker to either. The invariant
  in every case is that no secret is emitted, never that the projection stops at an
  ordinary printable value: an ordinary printable value loses nothing, and a
  blocked secret set yields an empty capture with the process exit status still
  reported. Other custody output consumers are outside this slice and are not
  described here
- limits of this slice: explicit removal borrows the file owner, retaining its
  descriptor and lock after failure, and drop does not retry a failed removal.
  The retained Run's own settlement is the production cleanup authority; a
  direct-child route still refuses rather than approximating it.
  A captured invocation can also lose trailing bytes the runtime wrote just
  before it exited: the kernel's capture drains and then observes the exit, and
  the retained capture path takes the drained queues without a further post-exit
  drain, so those bytes are dropped rather than kept (output lost, never leaked:
  a failed Compose capture can therefore miss its diagnostic tail). This is a
  pre-existing kernel capture limit, unchanged by this slice and named here so it
  is not mistaken for the redaction behaviour above; planner lead `b80d7f37`
  dispatches a post-exit drain straight after this merges.
  The live owner retains its quarantine name across a failed cleanup and can
  retry that exact phase. The phase is not durable: there is no durable attempt
  or group binding, no production helper handoff, and no caller-drop Unknown
  lifecycle under a Run.
  Discard stays refused. These belong to the retained-lifecycle follow-up, #534,
  which depends on #532 and #533
- a value both readers can take literally stays unquoted, and anything
  else is double quoted with `\`, `"`, newlines and `$` escaped so Compose
  substitutes it literally and the container's copy keeps its value; a
  non-identifier name, a non-UTF-8 value or a carriage return refuses before
  spawning
- the file is outside the immutable closure, so the generation digest never
  depends on the state-home path; an activation that this failure interrupted
  is reconciled by a plain `effigy container up`
- Compose's default `.env` lookup is the first Compose file's directory, which
  inside a generation is the object directory and never holds one, so naming
  this file drops no interpolation the invocation had
- deleting the directory by hand is harmless to a finished invocation; a live
  one that has not yet read its file fails with its own error

Target compatibility cases:

- `a_vm_hosted_invocation_names_a_file_the_vm_can_read`
- `the_same_values_name_the_same_file_and_new_values_add_one`
- `a_render_generation_matches_across_state_home_paths`
- one real-Colima fixture whose Compose stack mounts a generated closure file
  through a relative input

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
- how a VM-hosted backend receives its Compose interpolation environment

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
