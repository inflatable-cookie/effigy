# 023 - Troubleshooting and Failure Recipes

This guide maps common Effigy failures to focused diagnosis steps and concrete fixes.

Use [`025-command-reference-matrix.md`](025-command-reference-matrix.md) for full command syntax and flag details.


## Vision Alignment

- Primary tags: `OPERATE`, `ROUTE`
- Target movement: failure triage paths reduce time-to-diagnosis and keep remediation steps action-oriented.

## When To Use This

Reach for this guide when:

- a task does not resolve where you expected
- a built-in command fails and you need the shortest diagnosis path
- locks, env resolution, or deferral behavior feels unclear
- CI is failing and you need the human-first version of the fix path

## 1) Fast Triage Flow

Start with:

```sh
effigy tasks --resolve test
effigy doctor --verbose
```

For CI/automation cases, capture machine output:

```sh
effigy --json tasks --resolve test
effigy --json doctor
```

## 2) Task Resolution Failures

### Symptom: `task catalog prefix <...> not found`

Diagnosis:

```sh
effigy tasks
```

Fix:
- use a real catalog alias from `effigy tasks`, or
- update `[catalog].alias` in the target `effigy.toml`, then retry.

### Symptom: `task <...> is not defined in effective catalogs`

Diagnosis:

```sh
effigy tasks --task <task-name>
effigy tasks --resolve <task-name>
```

Fix:
- add the missing task under `[tasks]` in the right catalog, or
- declare that catalog under root `[catalog.members]` or a typed catalog mount,
  or
- call an existing prefixed task (`<catalog>/<task>`).

### Symptom: `task <...> is ambiguous; matched multiple catalogs`

Diagnosis:

```sh
effigy tasks --resolve <task-name>
```

Fix:
- run with explicit prefix (`<catalog>/<task>`), or
- run from a deeper directory to trigger nearest in-scope resolution.

### Symptom: workspace root defines duplicate shim tasks for child-owned commands

Example:
- root `effigy.toml` defines `db:reset`
- one child catalog already uniquely owns `db:reset`

Diagnosis:

```sh
effigy tasks --task db:reset
effigy tasks --resolve db:reset
```

Fix:
- remove the duplicate root shim when a single child catalog already owns the task
- keep the task in the owning child catalog and let unprefixed routing resolve it
- add a root task only if the root is introducing distinct orchestration behavior
  rather than mirroring a child task

## 3) Catalog Discovery and Manifest Issues

### Symptom: `skill` source is rejected before execution

Diagnosis:

```sh
effigy skill tasks --path <SKILL_DIR|EFFIGY_TOML> --json
effigy skill --help
```

Fix:

- pass the directory that directly owns `effigy.toml`, or the manifest itself
- keep all composed includes and bundle roots inside the canonical skill root
- keep every reachable Rhai path inside the canonical skill root; absolute and
  symlink paths are accepted only when their canonical target stays inside it
- remove `[catalog.members]`; the v1 skill surface accepts one isolated catalog
- make the selected task and every nested source task explicitly host-compatible
  (`run_in = "host"`) and remove system/workspace or manifest-secrets binding
- replace managed/TUI/concurrent task shapes with standard host run sequences,
  or keep those tasks in the consumer repository

Do not replace `--path` with `--repo`. `--path` selects task code; `--repo`
selects the consumer where runtime effects belong. When `--path` is absent, a
qualified `<skill>/<task>` selector resolves the skill name from the invocation
project first, then from one unique installed global root; a partial
project-local directory or two distinct global copies fail closed instead of
falling through.

### Symptom: `skill run` cannot resolve a consumer target

Run from inside the consumer repository or pass it explicitly:

```sh
effigy skill run --path <SKILL_DIR> <SELECTOR> --repo /path/to/consumer --json
```

The JSON result should show distinct `source.root` and `target.root` values,
plus the original `invocation_cwd` and target-owned `execution_cwd`.

### Symptom: `skill run --stdio passthrough` produced no output or a diagnostic

Passthrough is not JSON mode. A preflight or launch failure writes a diagnostic
to stderr with empty stdout and a non-zero status; a task failure exits with the
child's own status and adds no Effigy text. If you see an incompatibility error,
remove `--json` from either its global or local position:

```sh
effigy skill run <SKILL>/<TASK> --stdio passthrough < payload.json
```

### Symptom: `no task catalogs found under ...`

Diagnosis:

```sh
find . -name effigy.toml
```

Fix:
- run from correct workspace root, or
- create a manifest with `effigy init`.

### Symptom: `duplicate task catalog alias <...> found in ...`

Diagnosis:

```sh
effigy tasks
```

Fix:
- make aliases unique across all discovered manifests.

### Symptom: `failed to parse ...effigy.toml`

Diagnosis:

```sh
effigy doctor --verbose
```

Fix:
- correct TOML syntax and key names,
- remove unsupported keys (manifest uses strict unknown-field rejection).

### Symptom: `task <...> run step references unknown env entry <...>`

Diagnosis:

```sh
effigy tasks --resolve <task-selector>
```

Inspect the selected catalog `effigy.toml`:
- verify `[env]` contains the referenced entry name (`env = "<name>"`), or
- verify cross-catalog path refs (`env = "../shared/<name>"`) point to a real catalog root.

Fix:
- define the missing entry in `[env]`, or
- export it in process environment, or
- add it to `.env` / `env_file` fallback for that catalog.

### Symptom: `failed to read env file <...>`

Diagnosis:

```sh
effigy doctor --verbose
ls -la <catalog-root>/<env-file>
```

Fix:
- correct the `env_file` path (task-level or run-step),
- ensure file permissions allow read access,
- use an ordered fallback list (`env_file = [".env.local", ".env.test"]`) when files are optional per environment.

## 4) Built-in Test Routing Errors

### Symptom: `built-in test is ambiguous for arguments ...`

Diagnosis:

```sh
effigy test --plan <args>
```

Fix:

```sh
effigy test vitest <args>
effigy test nextest <args>
```

### Symptom: `built-in test runner <...> is not available ... Did you mean ...`

Diagnosis:

```sh
effigy test --plan <args>
```

Fix:
- use suggested suite name from error output,
- optionally define `[test.suites]` for explicit suite source-of-truth.

### Symptom: one or more built-in test targets failed

Diagnosis:

```sh
effigy test --verbose-results
```

Fix:
- inspect per-target command/exit diagnostics,
- rerun failing suite directly in that catalog root.

### Symptom: `CARGO_HOME` / `CARGO_TARGET_DIR` is missing during `effigy test`

Diagnosis:

```sh
effigy tasks --resolve test
effigy test --plan
```

Inspect:
- whether the planned command is cargo-shaped vs shell-wrapped
- whether the selected catalog defines `[env]` `CARGO_*` entries, or has fallback values in process env / `.env`

Fix:
- move custom cargo commands into named `[test.suites]` entries
- define `CARGO_*` values in the selected catalog `[env]` (highest precedence), or set `CARGO_HOME` / `CARGO_TARGET_DIR` in process env or `<target-root>/.env`
- by default (`cargo_env_match = "prefix-aware"`), use cargo command forms directly (for example `cargo test ...`, `env FOO=bar cargo test ...`) instead of `sh -lc "cargo ..."` wrappers
- if shell wrapping is required, set `[test].cargo_env_match = "shell-aware"`

### Symptom: built-in cargo suite command did not receive manifest `CARGO_*` env

Diagnosis:
- inspect command shape in `[test.suites]` and `effigy test --plan`

Fix:
- use a supported cargo executable form such as:

```sh
cargo test --workspace
cargo-nextest run --workspace
env RUST_LOG=info cargo test --workspace
/usr/local/bin/cargo nextest run --workspace
```

- when using default matching (`prefix-aware`), avoid shell-string wrappers where cargo is not the executable token (for example `sh -lc "cargo test --workspace"`)
- if shell wrappers are unavoidable, opt in with `[test].cargo_env_match = "shell-aware"`

### Symptom: lifecycle suite cleanup did not run after a failed test

Diagnosis:

```sh
effigy test --plan
```

Inspect:
- the selected `[test.suites.<name>]` table
- `teardown-steps`
- `teardown-policy`

Fix:
- set `teardown_policy = "always"` for suites that must clean up shared state even after setup or runner failure
- keep cleanup commands in `teardown`, not appended manually to the suite `run` command

### Symptom: runner filters or flags are being treated as Effigy arguments

Diagnosis:

```sh
effigy test --plan <args>
```

Fix:
- put the suite name first when needed, then use `--` before runner-specific arguments

Examples:

```sh
effigy test managed -- --package catalog_a-db --test learning_soft_delete
effigy test vitest -- --runInBand
effigy test nextest -- user_service --nocapture
```

### Symptom: setup or teardown commands cannot see suite env values

Diagnosis:

```sh
effigy test --plan
```

Inspect:
- `suite-env`
- `suite-env-files`
- whether the named env entry exists in `[env]`

Fix:
- define the missing env entry in `[env]`, or
- add the value to the selected dotenv file, or
- correct `env_file` on the suite table

## 5) Lock Errors

### Symptom: `<task>` is already running

A task's lock is its run's gate, held while that run's Effigy process lives.
The error names the holder: pid on this host, run id, age, whether it is
attached to a terminal, and `stopped` for a SIGSTOPped holder. Nothing
reclaims or unlocks a live gate.

If the holder crashed or was killed, its guard process keeps the lock until it
has stopped everything the run started. The error then says the run's owner is
gone. Wait for it with `--lock-wait-ms`, or run the task again in a moment.

Diagnosis, by the holder's run id (a managed profile or a catalog-scoped
selector has no `tasks status` row of its own, so the run is the reliable
handle):

```sh
effigy run status <run>
effigy runs            # every run of this checkout, newest first
```

Fix: wait for the run, stop it through its own owner, or press Ctrl-C in its
terminal when the error says one is attached.

```sh
effigy --lock-wait-ms 600000 <selector>
effigy run stop <run>
```

A shared `lock = "<name>"` or a built-in section can be held by another task or
command: the same run id, pid, age and terminal facts name it, and
`effigy runs` lists every holder. Stop the holder, or let it finish, to
release it.

### Symptom: the error says an environment is busy

One environment changes through one transition at a time. An `up`, `down`,
`reset`, `handover` or `reap` that finds another transition holding the
environment's gate is refused, and the error names the observed owner:

- the holder's run id and pid on this host, with its freshly observed process
  state: `reported live`, `stopped (SIGSTOP)`, or `has exited`;
- `its process identity is unverifiable` when the pid no longer matches the
  gate's recorded identity (a successor process owns that pid), or the gate's
  owner record is torn or unreadable;
- the environment record's observed state and generation, or that there is no
  record yet, or that the record is unreadable;
- for a refused wait, how long it waited and the deadline it was given.

```sh
effigy container status <name>
```

names the same record and holders. The refusal itself changes nothing: it
contacts no backend, releases nobody and never retries. Wait for that
transition to finish, then run the command again. There is no force-unlock: the
gate belongs to a live run, and a crashed or killed transition has already
released it.

The refusal is one sentence naming the holder (its run, pid and task) and its
state; the command's exit code and `--json` error shape are unchanged.

### Symptom: `refused to stop, restart or recreate environment`

The environment still has runs attached (task holders, `exec` sessions or an
attached dev session). That is a different refusal from a busy gate: it names
each holding run with its task, pid, age and whether a terminal is attached,
and each ends through its own stop.

```sh
effigy run status <run>
effigy run stop <run>
effigy runs
```

### Symptom: a selector waits on `oxide: waiting for the admission lock ...`

The wait is Oxide's shared pool, not an Effigy task lock: another Oxide command
holds the pool's admission lock, and the notice names the slot when that
slot's record says it is being deleted while its current writer is unknown.

```sh
oxide status   # read-only: the pool, its slots and a pending reconciliation
```

Nothing this checkout owns is stuck, and the selector cannot report the result
of a compilation that already finished until the lock is released. Effigy
bounds its own step: `test:focused` declares `timeout_ms = 1800000` on the
shell step that runs the selector, so the finite lifetime ends the wait rather
than holding the run open forever. A foreground selector you started can also
be stopped through its own run:

```sh
effigy runs
effigy run stop <run>
```

Do not delete slots, edit the pool, retry into the same lock or fall back to
plain Cargo: the lock and its deletion reconciliation belong to Oxide. Report
the exact notice with the slot id to the Oxide owner, which owns reconciling a
slot whose writer cannot be proven.

### Symptom: `<task>` status reads `interrupted`

Its owner exited without recording a result (for example after `kill -9`).
Rerunning the task settles the interrupted run first, then starts.

## 6) Managed TUI and Argument Errors

### Symptom: `managed task <...> profile <...> not found`

Diagnosis:

```sh
effigy tasks --task <task-name>
```

Fix:
- define `[tasks.<name>.profiles.<profile>]`, or
- run an existing profile.

### Symptom: `unknown argument` or `requires a value`

Diagnosis:

```sh
effigy <command> --help
```

Fix:
- correct flag shape and placement,
- for machine usage, prefer `effigy --json <command>`.

### Symptom: a headless managed task failed or appears stuck

Diagnosis:

```sh
effigy <task> status
effigy <task> logs
effigy <task> logs <process> --follow
```

The supervisor stores session state and numbered process logs under
`.effigy/runtime/managed/<task>-<profile>/`. A failed run reports the failing
process log path and tail. Readiness waits cover only container-owned routes
started by the lifecycle entry; `health_wait_timeout_secs` controls their
deadline.

Fix:
- inspect the named process log before restarting the whole stack
- correct the failing lifecycle, setup, or process command
- use `effigy <task> stop` to terminate a surviving supervisor cleanly
- use `EFFIGY_MANAGED_HEADLESS=1` when automation cannot pass `--headless`

## 7) Container and System Recovery

### Symptom: Docker Desktop is installed but Effigy still tries to use Colima, or vice versa

Diagnosis:

```sh
effigy doctor --verbose
```

The `Root Resolution` section shows:
- the backend Effigy selected
- whether a user-global backend/profile preference is pinned
- the active Docker context, when Docker is installed

Fix:
- pin the machine preference with `effigy config set containers.backend docker`
  or `effigy config set containers.backend containerd`; bootstrap has no
  per-invocation backend flag (Q-009), so this preference and the repo's
  declared environment choose the backend
- clear a pinned preference with `effigy config unset containers.backend`

When the repo is already bootstrapped and you are trying to understand what it
will use next, also check:

```sh
effigy container status
```

That shows both:

- the manifest driver the repo declares
- the effective backend the current runtime is actually using

### Symptom: container environment is half-up or unresponsive

If the guest reports filesystem or I/O errors, follow the read-only triage
below before attempting runtime repair or reset.

Diagnosis:

```sh
effigy container status
```

Fix:

```sh
# Gentle repair: restart the Colima runtime without data loss
effigy container profile repair

# Stop the runtime without deleting it, then bring the environment up again
effigy container profile reset-runtime
effigy container up
```

Use `container profile repair` when:
- one service crashed but others are healthy
- you want to preserve container data and volumes
- the issue looks like a transient process failure

Use `container profile reset-runtime` when:
- compose state is corrupted or inconsistent
- multiple services are stuck in a bad state
- `repair` did not resolve the issue

### Symptom: Colima lists a profile as running but guest I/O fails

`Running` in `colima list` establishes profile liveness, not guest filesystem
or container runtime health. For example, `colima status` and `nerdctl` reads
may fail even while the profile is listed as running.

Stop new work on the affected profile. Inspect its status and, if guest access
still works, its current boot's kernel log without changing the guest:

```sh
colima list --json
colima status --profile <profile>
colima ssh --profile <profile> -- journalctl -k -b --no-pager
```

An unavailable or incomplete log is unknown, not evidence of a healthy guest.
Likewise, a failed or incomplete inventory, including an orphan scan, does not
prove resources are absent or safe to remove. Preserve the errors and log
evidence. If the guest reports I/O errors, filesystem errors, or a filesystem
check recommendation, do not repair, reset, restart, delete, or prune the
profile as a troubleshooting step. Escalate to the host operator for offline
filesystem maintenance; a runtime failure alone does not establish its cause.

### Symptom: `error retrieving current runtime: empty value`

Colima prints `error retrieving current runtime: empty value` when a profile is
still listed as running but its runtime state can no longer be read (for
example, after an external drive holding the profile's disk briefly dropped
off). Effigy reports that the Colima container machine stopped responding and
includes the original error underneath.

If the guest is not reporting filesystem or I/O errors (see the section above),
restart the profile in place without losing data:

```sh
effigy container profile repair
```

This restarts the profile VM and keeps its data volumes, but interrupts every
project using that profile. Do not delete or recreate the profile — deleting it
destroys every project's databases and volumes.

### Symptom: `colima [profile=effigy] is not running`, or a Colima profile was deleted

A deleted or stopped profile is repaired on the next command that needs it, so
there is no manual start step:

```sh
colima delete --profile effigy
effigy dev          # recreates the profile with Effigy's managed settings
```

The run prints one line for what it did (`creating Colima profile … (first use,
or it was deleted)` or `starting Colima profile …`) and one line naming what
the deletion lost: that profile's containers, images and volumes. The
containers the run needs are rebuilt afterwards.

Do not start the profile by hand with a bare `colima start <profile>`. That
misses the managed arguments (`--ssh-agent`, the DNS fallbacks, managed
resources and platform overrides); the missing SSH-agent socket then surfaces
later as `mkdir /run/host-services/ssh-auth.sock: file exists` or a failing
workspace `git push`. A profile that is already running is never stopped or
restarted by Effigy, because other checkouts' stacks share the VM: when it
lacks a managed setting, Effigy writes the managed config and warns with the
command that applies it, `colima restart <profile>`.

An owned container that survives the transition with an unreadable identity
(`inspect owned binding … canonical full container identity is missing`) is
stopped and recreated on the next activation, so `effigy container down` is not
part of this recovery. A refusal that names a container Effigy cannot prove it
owns is a different case: another checkout may own it, and `effigy container
status` shows the running stacks.

### Symptom: doctor reports `container.workspace-ownership`

The running primary service has declared rust/cargo/target mounts, managed
disposable volumes, or `$BUN_INSTALL/install` that the resolved workspace
user (numeric uid/gid) cannot use. A writable mount root with an unwritable
nested `target/debug/.cargo-build-lock` or Cargo `registry/src` /
`git/checkouts` is enough. Host `tom:staff` ownership does not prove
in-container write access.

Diagnosis:

```sh
effigy doctor --verbose
```

Fix:
- use the reported samples, numeric identity, and mount kind
- owned named volumes are repaired on the next headless workspace,
  primary-service exec, or routed task; rerun that path, then doctor
- bind-mounted rust paths stay verify-only: isolate `target` with catalog
  `isolated_dirs`, or repair the host mount for the resolved uid without a
  recursive host-source chown
- named volumes also mounted by another compose or managed service are not
  mutated; isolate them or give the primary service an exclusive volume
- rerun `effigy doctor --verbose`

The finding is read-only. Stopped or unavailable workspaces are not reported
as clean. A hung or deadline-expired inspect is unavailable, never clean.
Host-routed workspace tasks and primary-service `effigy exec`
calls use the declared workspace user and HOME. Explicit non-primary
`--service` execs keep that service's configured user; pipes, agents, and
other non-console callers run without requesting a TTY.

### Symptom: caches or named volumes are piling up

Diagnosis:

```sh
effigy container cache list --global
effigy container volume list --dormant
```

Fix:

```sh
# drop only safe disposable build caches
effigy container cache prune --project <project-name> --yes

# drop repo-scoped stale named volumes the current repo no longer declares
effigy container volume prune --dormant --yes
```

Use `cache` for disposable artifacts such as `target`, `node_modules`,
`pnpm-store`, and Cargo caches. Use `volume` for repo-owned named volumes that
have gone stale as the repo evolved.

When Docker or a Colima profile is unavailable, cleanup can still remove
eligible volumes on healthy endpoints. A partial prune exits 1 and names the
failed endpoint. With `--json`, read `error.details.failures` alongside the
removal counts before retrying. A `volume-remove` failure means the runtime
refused a removal or became unavailable during cleanup. Global cleanup
preserves volumes owned by existing checkouts, including stopped stacks, and
keeps volumes on checkout drives it cannot confirm are mounted.

### Symptom: `cannot verify ownership of volume ...` after upgrading Effigy

A named volume on the runtime either has no `com.effigy.repo-root` or
`com.effigy.checkout` label that resolves to this checkout, or its labels name
another checkout's project and worktree scope, so Effigy refuses to mount,
relabel or delete it. On a Colima containerd profile the first case is usually
a workspace data volume that an older Effigy release let Compose create with
only Compose's labels. The refusal says which case it is, names the environment
that can recreate the volume, and gives the migration steps.

Diagnosis:

```sh
# Docker backend
docker volume inspect <VOLUME> --format '{{json .Labels}}'

# Colima profile
nerdctl --profile <PROFILE> volume inspect <VOLUME>
```

Fix: the one-time migration in
[the container guide](063-container-system-guide.md#upgrading-volumes-created-before-checkout-labels).
Stop the environment, copy the data out, remove the volume on the runtime, run
`effigy container <NAME> up` to recreate it with checkout labels, then
`effigy container <NAME> data import`. `reset --wipe-data` does not clear it,
because reset refuses every volume it cannot prove it owns. Relabelling the
volume by hand is unsupported: a fabricated label is not ownership evidence.

### Symptom: need to extract a bundled service for customization

```sh
# See what services are available
effigy service list

# Extract one service into your repo for modification
effigy service extract postgres --dir ./services
```

This writes the bundled service definition to `./services/postgres.toml` so you
can modify it without losing upstream updates.

### Symptom: need container resource usage or the generated compose

```sh
# Show resource usage for running containers
effigy container stats

# Print the exact immutable render, without writing anything
effigy container render <name>
```

Use `stats` when you need to debug memory/CPU issues.
Use `render` to inspect the generated Compose. To change a service, write a
project catalog fragment under `infra/dev/catalog/`; `eject` is retired.

## 8) Deferral Failures

### Symptom: `deferral loop detected (...)`

Diagnosis:
- the unresolved request is bouncing through defer rules repeatedly.

Fix:
- tighten `[defer].run` conditions in the active manifest,
- avoid recursive calls that re-invoke the same unresolved selector chain.

## 8) When to Use `doctor` vs `tasks --resolve` vs `--plan`

- use `effigy tasks --resolve <selector>` for routing evidence only,
- use `effigy <selector> --plan` for the resolved task, catalog, and command
  without starting a process; `--json` is output format, not a plan flag.
  Unresolved selectors fail without deferral.
- use `effigy doctor <selector> <args...>` for full explain output including selection and deferral reasoning.

## 9) Doctor Deep Health Preconditions

### Symptom: `doctor --deep` reports `health.task.bootstrap` and skips health

Diagnosis:
- the selected scope declares `[package_manager].js`, its `package.json`
  declares dependencies, and it has no complete local `node_modules` (a
  `node_modules` symlinked into an ancestor checkout, or to a file, does not
  count, and neither does an empty or partial install that omits a declared
  dependency). A complete child-local `node_modules` directory satisfies the
  precondition even without a child lock. The finding names the missing
  declared dependencies in its evidence,
- the scope has its own git boundary (or no lock at all) and its own install
  root is missing, so running health would let Bun or Node resolve packages
  from an ancestor checkout and report a misleading task failure.

Each declared package must have readable `package.json` metadata with a
nonempty name, and its resolved directory and metadata must stay inside the
install boundary. An empty package directory or a package symlink into a
standalone child's parent does not count. Exports-only and type-only packages
need no `index.js`. Local manager store links and verified workspace store
links remain valid, including isolated member layouts.

Fix:
- prepare the named checkout with the repo's own dependency task (the one
  `[bootstrap].setup` selects, normally a frozen Bun install for a committed
  `bun.lock`). When the scope has no valid local install and no lock at all —
  `missing-local-lock`, typically a standalone child repository — create the
  lock with the repo's lock-refresh task for Bun (pnpm and npm installs create
  their own lock), then rerun `effigy doctor --deep`,
- when the scope intentionally shares an ancestor locked workspace, declare it
  as a member in the manager-authoritative source: that ancestor's
  `package.json` `workspaces` patterns for Bun/npm, or its
  `pnpm-workspace.yaml` `packages` list for pnpm. The sources are not unioned,
  so a pnpm exclusion still applies; a scope with its own git boundary cannot
  be satisfied by an ancestor install, and an ancestor lock without matching
  workspace membership (or one that only matches a nested path below a
  declared package) is reported as a foreign installation and does not
  satisfy the scope,
- membership alone is not enough when the manager's effective layout keeps
  dependencies member-local:
  - Bun uses the hoisted linker unless `bunfig.toml` `[install] linker =
    "isolated"` or a `configVersion = 1` workspace lockfile selects isolated
    installs; under hoisting, a member with `installConfig.hoistingLimits =
    "workspaces"` in its own `package.json`, or one named in the root
    `workspaces.selfContained` list, needs its own `node_modules`.
  - pnpm's default isolated layout needs the member's own `node_modules`
    unless `.npmrc` sets `node-linker=hoisted`.
  - npm hoists by default; `.npmrc` `install-strategy = nested | shallow |
    linked` needs the member's own `node_modules`.

  Run the member's own dependency task so the member install is created.

## Expected Outcome

After this guide, you should be able to:

- choose the shortest useful diagnosis command for a failure
- separate routing issues from manifest, env, and test issues
- turn a symptom into a concrete fix or a more precise follow-up question

## Related Guides

- [`016-task-routing-precedence.md`](016-task-routing-precedence.md)
- [`018-doctor-explain-mode.md`](018-doctor-explain-mode.md)
- [`022-manifest-cookbook.md`](022-manifest-cookbook.md)
- [`024-ci-and-automation-recipes.md`](024-ci-and-automation-recipes.md)
- [`025-command-reference-matrix.md`](025-command-reference-matrix.md)
- [`048-built-in-test-suite-lifecycle-and-env.md`](048-built-in-test-suite-lifecycle-and-env.md)

## Next Step

When symptom-level fixes are done, codify the preventative CI checks in [`024-ci-and-automation-recipes.md`](024-ci-and-automation-recipes.md).
