# Secret and Local Config Management Contract

Owner: Platform maintainers

## Managed task transport

Managed host workloads receive task values in their spawn environment. Managed
inline Compose exec and named workloads forward only `-e NAME` to the runtime;
neither host nor guest arguments, rendered wrappers, plans, logs or JSON carry
task values. Named exec retains its runtime, exact container ownership,
workspace identity and process-group settlement checks.

When stdin is free, a private environment entry carries a shell bootstrap which
shell builtins write to stdin of the guest `sh -s` (or a local `sh -s` for Docker).
The bootstrap exports values before exec; no script contents enter argv or logs.
Colima uses `colima ssh --profile … -- sh -s` and name-only sudo environment
preservation before nerdctl. Multiline values and trailing newlines survive. Capture also redacts the CRLF
display representation of multiline values produced by a PTY.

Interactive exec keeps stdin for terminal input. Before launch the supervisor
journals an exact-owned cleanup obligation, then writes a 0600 `env.delivery`
inside a 0700 per-launch directory under the owner's HOME
(`~/.effigy/managed-secrets/`). The VM reads the host HOME mount, sources and
unlinks the file before sudo or the runtime starts. That removal acknowledges
the first read; the supervisor refuses a launch that has not acknowledged in
60 seconds. A launch that exits before the read fails and immediately settles
its unread file; only the guest read can acknowledge delivery. The kernel settles
the owned directory after success, stop, kill or supervisor loss. Cleanup checks the
recorded directory device/inode, process identity, file type, owner and modes;
it never follows symlinks or recursively removes a tree. The next invocation,
including doctor, sweeps only directories whose recorded process identity is
proven non-live; unknown liveness retains them, and a live run is untouched.

Effigy Supervisor ruling, 2026-10-28 (brief approved by Tom): the threat model
excludes secret values in host and guest argv and routine output. Residual
same-user-readable process environments and the bounded 0600 file window are
accepted at the trust level of repository `.env` files. HOME must be visible to
the Colima guest for interactive delivery; failure to read it refuses the
launch without weakening process custody. This does not add an OwnedRemote
interface or a separate runtime registry.

## Purpose

Define Effigy's next-generation secret and local configuration contract.

The contract separates portable non-secret configuration from true secret
material, then provides a human-gated secret vault and runtime injection model
that works across tasks, containers, Rhai scripts, deploy provider packages,
and Underlay-based applications.

## Problem

Current `.env` usage mixes unrelated concerns:

- local ports, hosts, service names, bucket names, and feature toggles
- generated container/runtime values
- actual credentials and API tokens

That shape is no longer acceptable for agent-heavy development. Agents often
need broad read access to repo files, but they should not automatically gain
plaintext credentials from `.env`.

Varlock support exists, but it has not become the portable default because it
adds dependency and integration friction around containers, deploy providers,
and consumer repo setup.

## Core Rules

- Derive behavior from the requested operation and existing declarations
  first. Add configuration only for a choice Effigy cannot safely infer, and
  record why the existing model is insufficient (Tom, 2026-12-13).
- Non-secret config belongs in typed config files or generated runtime config,
  not secret stores.
- Secret declarations belong in the Effigy manifest so required names,
  consumers, and validation rules are repo-portable.
- Secret values must not be committed to the repo.
- Secret values must not be written to persistent `.env` files by default.
- Direct vault inspection and mutation must remain an explicit operator act.
- `dev` task execution may use a repo-local runtime unlock key created during
  an earlier operator-authorized vault write or unlock.
- SSH-agent access alone is not enough to make a vault agent-safe.
- The default Effigy vault requires a human-gated passphrase.
- Effigy may support external adapters later, but the Effigy manifest contract
  is the durable source of truth.
- Secrets must be redacted in text output, JSON reports, errors, logs, and
  provider script reports.
- Runtime injection must avoid shell command strings where possible.

## Vault policy retirement

Tom required consumer cleanup before removal (2026-10-19); that cleanup
removed the inert declarations from all nine consumer files. The
`[secrets.vault].identity`, `[secrets.vault].unlock` and
`[secrets.vault].external` keys are retired. Any declaration fails with the
source file, line and instruction: "delete this line; it only restated the
passphrase default". Vault paths, values and runtime unlock behavior are
unchanged. The built-in vault always uses its passphrase policy.

## Public Manifest Shape

Initial target:

```toml
[secrets]
backend = "effigy-vault"

[secrets.vault]
path = ".effigy/secrets/local.vault"
generate = { rhai = "scripts/generate-dev-secrets.rhai", run_in = "host" }

[secrets.keys.database_url]
required = true
targets = ["tasks", "containers"]
description = "Application database connection URL"

[secrets.keys.render_api_key]
required = false
targets = ["deploy"]
description = "Render API key for deployment checks and apply"
```

The final parser may use snake-case or kebab-case field aliases if that is
consistent with existing manifest grammar, but the semantic model is fixed:

- one `[secrets]` root
- one backend selector
- backend-specific configuration under `[secrets.<backend>]`
- named secret declarations under `[secrets.keys.<name>]`
- explicit consumer targets

For the built-in `effigy-vault` backend, `[secrets.vault].generate` is a
local/dev bootstrap hook only. Effigy may use it from `effigy secrets init`
and from `secrets = "required"` task startup when a required local vault is
missing or incomplete. It is not a generic deploy/state/artifact generation
hook.

While the hook runs, a Rhai step may read and write declared rhai-targeted
secrets even when `required` keys are still absent: creating them is the
hook's purpose. Vault existence, unlock, declaration and target checks still
apply. Outside the hook, Rhai secret access refuses before side effects when
a `required` rhai-targeted key is missing.

The hook is a declared durable descendant of task startup, so the tree
classifier includes it before the first effect (contract
[052](052-runtime-kernel-contract.md) §3.1). A direct-shell task with
`secrets = "required"`, a task-targeted declared key and a configured
`[secrets.vault].generate` is admitted checkout-durable, and the hook's
`secrets init` and task run execute inside that admitted tree. The join is
static: the vault's contents cannot choose a run class, so such a task is
admitted durable even when its required keys are already stored. An
undeclared durable child, such as shell code launching a named or detached
Effigy run, still refuses before its effects.

Task-target keys, a relative vault path, and that generate-hook join belong
to the **selected task catalog**. Prefix selection from the workspace root
and cwd-nearest selection inside the child directory load the same catalog
declarations and vault. Nested generate-hook builtins (`secrets init`,
`secrets set`) keep that catalog as `--repo`. Other nested builtins whose
public grammar accepts `--repo` (`tasks`, `deps`, `changelog`, `doctor`,
`release`, `deploy`, `bundle inspect`) pin the same way so a child catalog
does not walk up to the workspace root. A stored parsed `--repo` override
is not a license to append the flag when that would break the subcommand:
`docs check` keeps invoking-cwd path resolution, `{repo}`/`{cwd}` expansion,
the root-relative transition warning, and repository-root default scope;
`bundle sync` does not accept `--repo`. Bare help-shaped builtins (`docs`,
`secrets`, `release`, and the same family) do not take `--repo`.
An `exec` step does not take a trailing `--repo`; that token would become
command payload.
Root-catalog tasks keep the root vault. Catalogs do not union parent or sibling secret sets. Isolated
external skill tasks never inherit consumer secrets. Explicit task `env`
still outranks an injected vault value. A managed session still resolves
vault access once against the checkout root (Q-007); task-secret injection
then reads the selected catalog's declarations and vault with that session
access.

## Config Versus Secrets

Effigy must help repos move these values out of secret storage:

- ports
- local hostnames
- service aliases
- container image names
- object-store bucket names when not confidential
- database names
- non-secret usernames
- feature flags
- environment names
- generated internal URLs

These values should live in one of:

- Underlay or app config such as `config/local.toml`
- bundle-provided defaults
- Effigy manifest config
- generated runtime config under `.effigy/runtime/`

Only credentials, tokens, private keys, signing secrets, and values that grant
access should be handled as secrets.

## Vault Model

The built-in vault should use conservative, standard primitives rather than a
novel crypto design:

- encrypted records or an encrypted document for key/value entries
- random data-encryption key per vault
- authenticated encryption for vault payloads
- passphrase-derived unlock material using a memory-hard KDF
- explicit metadata for algorithm and version
- a separately encrypted local-dev payload, unlocked by ignored machine-local
  state rather than the vault passphrase

The MVP should support one local operator vault. Team recipient management,
remote sharing, and hosted secret sync are future work.

The built-in `effigy-vault` backend is the local/dev backend. Production or
team-hosted secret storage remains a separate concern.

## Unlock Policy

The built-in vault uses a passphrase. Mutation, `import`, `change-passphrase`
and `export` operations follow that policy until an operator runs
`effigy secrets unlock`.
That command verifies the passphrase and seals a local command credential with
the adjacent local-dev key. Secret-backed tasks and direct commands can then
run unattended until `effigy secrets lock` removes both local files. A resolved `dev` task may decrypt the separate local-dev payload with `.effigy`
state without the command credential while the local-dev key file exists.
`effigy secrets doctor` and `effigy secrets get` also read through that key
when it exists, reporting `unlocked (local-dev key)`; doctor prints stored key
names and never a value, and `get` is the only command that prints one. New
vaults create that key at initialization. A legacy vault that has never had a
local-dev payload requires one final passphrase unlock from `effigy dev` or
`effigy secrets unlock`, which upgrades it in place.

An envelope that carries a local-dev payload with no adjacent `.local-dev-key`
file is locked — whether `effigy secrets lock` removed the files or the key was
deleted by hand — and stays locked until an explicit `effigy secrets unlock`.
No vault write (`effigy dev`, `[secrets.vault].generate`, `set`, `unset`,
`import`, `change-passphrase`, or Rhai `secrets::set*`) creates the key file
again while locked; writes keep a local-dev payload encrypted with a discarded
ephemeral key so the vault stays locked and a revoked copy of the old key
cannot open the new generation. On a locked vault, a resolved `dev` session asks
for the passphrase once before any front end renders (or uses
`EFFIGY_SECRET_PASSPHRASE`), shares that session access with its tasks,
containers and host processes, and writes nothing that lets a later command skip
the prompt. With no terminal and no passphrase, it refuses before starting
anything and names `effigy secrets unlock` or `EFFIGY_SECRET_PASSPHRASE`.
Changing the passphrase also rotates an active command credential when unlocked.

Tom's 2026-11-28 ruling: the adjacent local-dev key unlocks container-targeted
secrets for any non-CI, non-isolated local container bring-up, including `dev`,
`container up`, `seed`, and container-activating tasks. Vault mutations, CI and
isolated external task sources retain their existing guards.

The local-dev key is a runtime capability, not an isolation boundary against a
repo-owner process. A process allowed to run or alter the application can also
influence how injected secrets are consumed. Mutation and export remain
passphrase-gated; disclosure is limited to `secrets get` and doctor's key names.

## Runtime Injection

Effigy-owned injection targets:

- task execution
- container services
- Rhai scripts
- deploy provider packages
- state and artifact workflows that need credentials

Injection rules:

- pass secret values directly to child process environments where possible
- avoid putting secrets into shell command strings
- selection classifies the minimum secret scope for the selected local
  operation before any vault prompt
- task execution receives referenced `targets = ["tasks"]` values through
  process environment injection
- managed tasks that set `secrets = "required"` receive declared
  `targets = ["tasks"]` values across their child process launches, even when
  the child shell commands do not spell out the env names directly. This is
  session-wide task delivery, with no per-pane isolation
- schema-sensitive and Effigy-injected secrets remain protected at any length;
  unprovenanced ambient host-process values qualify at eight bytes or more,
  excluding signed ASCII decimal integers and whole absolute paths equal to or
  above the checkout root or child working directory (052 K12 classification
  boundary); schema sensitivity and known secret aliases still take precedence
- managed host process launches receive those task secrets through the child
  process environment, outside the rendered shell command and argv; captured
  headless log output drops terminal controls and then redacts the resolved
  values in merged arrival order (052 K12, 052 §5.7 output capture)
- resolved `dev` tasks use the local-dev payload without prompting; after an
  explicit `secrets unlock`, other task names and direct vault commands use the
  sealed local command credential without prompting
- a managed session resolves the secret scope it needs **once**, before any
  front end renders (TUI, headless or detach), in this order: what the
  invocation already holds, the sealed command credential `effigy secrets
  unlock` leaves, or one prompt on the real terminal (Tom 2026-10-23, recorded
  in Q-007 "Secrets before the TUI"). With no terminal and no other source it
  refuses before starting anything, naming what is locked and the next
  command: `effigy secrets unlock`, or `EFFIGY_SECRET_PASSPHRASE`
- the session's access reaches **Effigy's own child processes only**, and only
  through a one-shot inherited descriptor the child reads once at startup and
  closes (052 K12, 052 §5.7). Named children: the run's supervisor, the managed
  environment `up`, a nested Effigy step Effigy itself launches, and a host
  process whose `run` is one Effigy command (below). It never
  reaches a command line, a rendered shell string, a spawn environment a
  workload inherits, or any later child of a workload; a process listing shows
  neither argv nor an environment value for it (effigy#338)
- a user workload never receives the passphrase or the local-dev marker: every
  workload and host-process spawn starts from an ambient environment with the
  session-access keys removed, and the kernel no longer offers a command-string
  route for them. That one spawn helper also removes every other Effigy control
  marker: no `EFFIGY_INTERNAL_*` key, `EFFIGY_MANAGED_RUN_TOKEN` or
  `EFFIGY_SECRETS_REQUIRED` is inherited from ambient, so a workload sees the
  user's environment plus the documented Effigy variables. Three exceptions
  stand, each because a child depends on it: `EFFIGY_INTERNAL_CONTAINER_HANDOFF`,
  which a consumer's Rhai task reads to detect the workspace container;
  `EFFIGY_INTERNAL_TASK_SECRET_GENERATION_ACTIVE`, which stops a
  `[secrets.vault].generate` hook's own child Effigy from running the hook
  again; and `EFFIGY_INTERNAL_EXTERNAL_TASK_SOURCE_ISOLATION`, which makes a
  nested Effigy under an isolated external task source resolve no consumer
  secrets (effigy#341). A nested `effigy` started from user code (a shell tab, a
  task's `run` command, a seeded workspace task) is therefore a top-level
  invocation: the local-dev key's own rules apply, or it asks once on its own
  terminal. It does not inherit the session's access
- one manifest command is Effigy's own child: a host process whose `run` is a
  single `effigy ...` or `exec effigy ...` command, with no quoting, expansion,
  assignment, redirection or chaining (Q-007, effigy#1414). Effigy launches it
  by argv with the running binary, never through a shell or a `PATH` lookup,
  and hands its supervisor and then that child the passphrase by descriptor,
  never the local-dev marker. Any other `run` gets nothing, and what that child
  starts gets nothing
- a host process may declare `secrets = "required"` (effigy#1453), with the
  meaning it has on a task: the environment's repository keys with
  `targets = ["tasks"]`. Any other value fails when the manifest loads. Any
  command qualifies, and the process gets values, never access:
  - the session resolves them in its one resolution, before a front end
    renders; `container up` resolves them before the runtime starts, and a
    named restart before it stops the running generation. Each uses the access
    it already holds: the local-dev key for a resolved `dev` session, else the
    held, sealed or typed passphrase. With none and no terminal it refuses,
    naming `effigy secrets unlock` or `EFFIGY_SECRET_PASSPHRASE`. This never
    mints a local-dev key for an existing vault, and the key alone never
    answers a direct `container up` or `container <env> restart`
  - a `dev` session asks nothing when a host process declares secrets, the
    local-dev key opens the vault and no host process is an `effigy` command.
    Such a command still takes the session's passphrase, so the session still
    asks for it
  - the values reach that process's supervisor on its one-shot descriptor and
    the process as typed secrets in its spawn environment. The supervisor keeps
    them in memory for every restart it makes; its spec and journal hold only
    their names, and it refuses to start when they did not arrive
  - a declared `env` entry wins over a secret of the same name. Captured output
    is redacted like any task secret, and no other host process receives them
- a command that runs inside a container never carries session access either:
  a container command string is not a descriptor handoff, so an Effigy process
  there resolves its own access
- the session never writes a sealed credential for itself: sharing is not an
  implicit `secrets unlock`, and no value reaches argv, a rendered shell string
  or a log; a value a child echoes is redacted like any other resolved secret
- `EFFIGY_SECRET_PASSPHRASE` names the passphrase a caller supplies for one
  invocation, which is what a headless session with no terminal uses. It is a
  source, not a credential: nothing is sealed or written
- the local-dev key permits prompt-free container secret delivery on eligible
  local bring-ups as described in Unlock Policy. Other task-secret access keeps
  its existing `dev` session rules; the key is never handed to another task's
  children
- explicit container bring-up and implicit environment ensure select keys
  targeting `containers` before consulting the vault. With no such keys the
  container operation skips the vault. A JWT consumed only by later managed
  exec belongs to `tasks`
- a declared container key that is not delivered is reported once, naming the
  key, the reason and the fix, and recorded under `warnings` in the bring-up's
  JSON envelope; required keys still fail the bring-up, and no bring-up writes
  an empty runtime secret file
- container secrets use runtime files. Omit `delivery` or set
  `delivery = "runtime-files"`. Manifest loading refuses `"compose-env"`.
  Generated stacks stage owner-only files under the ignored
  `.effigy/runtime/secrets/<environment>/` before Compose starts and mount the
  directory read-only into the primary service. The default destination is
  `/run/effigy/secrets`. Refresh replaces the files, restarts retain them, and
  teardown removes them. Secret values stay out of Compose and its process
  environment
- `effigy doctor` counts legacy files in `~/.effigy/compose-env/` by directory
  entry. Operators remove the files after any older invocation has stopped
- container operations unlock `targets = ["containers"]` values only when the
  selected operation starts a runtime (`container up`); read, exec, logs,
  stats, reset, and teardown stay secret-free. Reset tears down runtime
  artifacts and does not inject secrets; a later `container up` is the
  secret-consuming bring-up
- Rhai scripts can request declared values through `secrets::get(name)` and
  test availability with `secrets::has(name)`
- a Rhai script unlocks required `targets = ["rhai"]` values only when the
  selected source has an executable `secrets` module path (`secrets::`).
  Comments, string literals, and longer identifiers such as `mysecrets::`
  do not count. Secret-free scripts do not open the vault
- `eval` and imported modules that first call `secrets::` after other side
  effects stay fail-closed at the `secrets::*` call rather than at script
  start; classify those as secret-consuming when the selected source itself
  has an executable `secrets::` path
- isolated skill runs never resolve or unlock the consumer vault
- a secret-consuming operation still fails closed with a precise missing-secret
  diagnostic when a required value in that scope is absent or the vault is
  locked
- deploy provider package scripts run with `targets = ["deploy"]` access
- artifact-targeted Rhai workflow callers may opt into `targets = ["artifacts"]`
  when an artifact workflow has a script execution point
- avoid persistent `.env` files by default
- if a compatibility file is required, write it under `.effigy/runtime/`,
  redact it from reports, and make lifecycle/cleanup explicit
- the `secrets export` writer secures the opened destination to owner-only
  (0600) before the first secret byte is written, including when the file
  already exists, and secures the held descriptor rather than a later pathname
  lookup. On Unix, a reader that already holds the destination keeps its
  access: the writer neither revokes open descriptors nor publishes atomically
- export normalizes `.` and `..` before refusing the repo-root `.env`, including
  aliases that resolve to that file. On Unix, it opens the destination with
  `O_NOFOLLOW`, so a pre-existing final-component symlink is refused without
  changing its target
- double-quoted export values encode carriage returns as `\r` and dollars as
  `\$`. `effigy secrets import` decodes those escapes for a lossless
  export/import round trip. The shared `effigy-env` parser only strips matching
  quote marks: it preserves escape text and does not expand dollar expressions
- never print secret values in JSON or text output

## Command Surface

Target command family:

```sh
effigy secrets init [--if-missing]
effigy secrets list [--json]
effigy secrets get <name>
effigy secrets set <name>
effigy secrets unset <name>
effigy secrets doctor [--json]
effigy secrets change-passphrase
effigy secrets export --format env --output <PATH> --yes
```

The `export` command is a compatibility escape hatch, not the default runtime
path.

If `[secrets.vault].generate` is configured, `effigy secrets init` should
create the local vault and then run that hook instead of stopping at an empty
vault.

Bare `effigy secrets init` is fail-closed when a vault already exists.
`--if-missing` makes the bootstrap step rerunnable: a valid existing vault is a
successful no-op (`changed: false`, `vault already initialized`) that neither
re-keys nor unlocks it, while a corrupt, unreadable or invalid vault at the
configured path still fails.

## `.env.schema` Relationship

`.env.schema` remains useful for validation and legacy task environments, but
it is not the long-term source of truth for secrets.

Current compatibility rule:

- `.env.schema` continues as a compatibility and validation layer
- `.env.schema @sensitive` behavior is preserved for existing task execution
- `[secrets]` supersedes `.env.schema` as the portable declaration surface for
  true secret values
- no automatic bridge from `.env.schema` to `[secrets]` is added

Changes to `.env.schema` behavior require an explicit compatibility decision.

## Varlock Posture

Varlock remains deferred.

Effigy keeps the parts already internalised from the earlier env-schema work:

- native `.env.schema` parsing
- validation
- redaction for `@sensitive` values
- task-time environment resolution

Effigy does not ship a live Varlock backend adapter .

Reasons:

- the built-in vault now provides the no-dependency local secret path
- the `[secrets]` manifest model is the durable cross-surface contract
- a Varlock adapter would need a separate command, unlock, status, error, and
  provider boundary review
- adding that adapter now would increase integration risk after task,
  container, Rhai, state, artifact, and deploy injection already work through
  one model

Parser support for `backend = "external"` is a reserved manifest shape only.
It should not be documented as an operational Varlock path until a future product decision defines and tests the adapter contract.

## Underlay Contract

Underlay should become the documentation authority for Underlay-based app
implementation:

- standard local config layout
- which values belong in `config/local.toml`
- which values are generated by Effigy
- which values must be declared as Effigy secrets
- how containerized local development receives secrets

Effigy owns the tooling. Underlay owns the app-facing convention.

## Non-Goals

- No provider-hosted secret provisioning in the first pass.
- No automatic migration of production secrets.
- No team secret-sharing protocol in the MVP.
- No hidden reads from arbitrary `.env` files as the primary secret source.
- No promise that unlocked secrets are safe from a process the operator chooses
  to run with those secrets.
- No bespoke cryptographic primitives.

## Vault persistence

`effigy-secrets::storage` owns reads and writes for the CLI, runtime local-dev
upgrades and Rhai. A bounded machine `Gate(Store vault)` covers each complete
read–modify–write, including passphrase rotation and unlock/lock mutations.
Prompts and generation hooks run outside the gate. Writers resolving through
linked worktrees use the same gate as direct primary-checkout writers.

The configured vault path selects a kernel generation. Its single part,
`<vault>.ciphertext.g<N>`, contains the existing encrypted envelope, including
both passphrase and optional local-dev ciphertext, salts and nonces. Kernel
`commit_generation` writes and fsyncs that part, then atomically replaces the
pointer. Ciphertext never enters `kernel.db`. The previous pointer is
`<vault>.prev`; the selected and previous ciphertext generations are retained.
A legacy envelope at the configured path is read directly and preserved as
`.prev` on the first successful write. Unknown or unreadable state refuses
mutation, rather than being replaced with an empty vault.

The existing `.local-dev-key` remains stable while present. It is created
with kernel `atomic_replace` before selecting a local-dev-enabled envelope for
a new vault, a legacy upgrade, or an explicit `effigy secrets unlock`;
a failed first installation cannot remove the old passphrase ciphertext.
`secrets lock` removes that key and the `.local-unlock` credential, and
writes to a locked vault never recreate the key.
Auxiliary key and credential writes also use private (0600) atomic replacement
under the same gate. Unlock policy and passphrase delivery are unchanged.

`test:secrets:vault` proves legacy migration, retained decryptability,
cross-process exclusion and Kill/ENOSPC/EPERM at every crossed kernel boundary
during migration and passphrase rotation. The ratchet explicitly treats the
CLI, Rhai and shared storage modules as state writers even though their vault
paths arrive as parameters; the removed raw writes cannot return unnoticed.
The engine proof
`faults_engine_vault_rotation` lives with the shared writer, replacing the
kernel's engine placeholder. `test:secrets:callers` and `test:secrets:cli` cover
CLI/Rhai/task/container parity, including simultaneous CLI and Rhai updates.

## Moving delivery from containers to tasks

Target changes govern future resolution. A live holder can keep a Compose
service and its old environment running. Reapply refuses before reusing or
refreshing Effigy-staged host runtime files when a staged environment name
matches a declared secret and no declaration for that name still targets
containers. An empty delivery by itself leaves the previous files in place,
including when an unchanged optional container secret is unavailable.

Finish the affected sessions and tear down the old environment before changing
targets. Verify that the old services are gone and remove remaining Effigy
`runtime.env` and `runtime.json` files from persistent delivery locations.
Rotate the value when previously delivered copies need to lose access. See the
[secrets guide](../../guides/075-secrets-and-vault-guide.md#use-in-containers).

## Acceptance Criteria

- Repos can declare required secrets without storing values.
- A local developer can initialize, set, unlock, validate, and inject secrets
  without Varlock.
- Unlock requires explicit operator participation.
- Task, container, Rhai, and deploy paths can consume declared secrets through
  one model.
- Secret-free local operations do not prompt for an unrelated required vault
  value. Secret-consuming operations still fail closed.
- Secret values are redacted from normal output and reports.
- Underlay and Example App can move non-secret `.env` values into ordinary config.
- Varlock is clearly documented as deferred.
