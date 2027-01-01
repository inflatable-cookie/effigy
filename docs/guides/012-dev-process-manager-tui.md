# 012 - Dev Front Door And Managed Sessions

Use this guide when a repo wants one honest `effigy dev` front door on top of
the shipped managed runtime, container surface, gateway, and ad-hoc exec path.

This is no longer just a TUI guide. The shipped `v0.3` model is a repo-owned
managed task contract that can compose:

- ordinary concurrent tasks and processes
- one lifecycle-owned container environment
- one embedded shell tab
- one readiness gate and ready message
- one gateway auto-start path when the container declares local domains

## Vision Alignment

- Primary tags: `OPERATE`, `ROUTE`, `ADOPT`
- Target movement: multi-command local bring-up turns into one repo-owned dev
  task instead of wrapper-script glue and compose muscle memory.

## 1) Invocation

The default path is still repo-owned task dispatch:

```bash
effigy dev
effigy dev <profile>
effigy dev --headless
effigy dev --detach
effigy dev status
effigy dev logs [process]
effigy dev stop
```

- `effigy dev` is not a global built-in command.
- It is the repo's own managed task, usually `[tasks.dev]`.
- `effigy dev <profile>` selects a repo-owned profile under
  `[tasks.dev.profiles.<name>]`.
- On interactive terminals, Effigy launches the managed session runtime.
- `--headless` follows the same run as text instead of a terminal UI.
  `EFFIGY_MANAGED_HEADLESS=1` selects the same mode.
- `--detach` starts the run in the background and returns once every
  workload has started, with the run id and its `status`, `logs` and `stop`
  commands.
- Without an interactive terminal, a run refuses with a non-zero exit before it
  starts or stops anything, and names `--headless` and `--detach`.
  `effigy --plan dev` shows the task plan, then the managed plan table, and
  exits `0`.

The interactive view keeps an outline around the tabs, leaves one blank row
below them, and renders process output without a surrounding frame. The
scrollbar uses its own rightmost column so it does not cover output text.

Managed Cargo/Oxide producers use the initiating ANSI pane capability and
respect `NO_COLOR`, CI and explicit colour preferences. Their canonical logs
contain sanitized, redacted plain text. A host process's pane shows its
producer's colour, including when you attach later; very old output can lose its
colour. A managed workload's colour is live-only, so its replayed log is plain.
Plain/JSON readers do not interpret terminal controls.

Lines without producer colour get light highlighting: dim timestamps and debug
lines, red errors, yellow warnings, cyan or green info and ready words, and
underlined URLs. Managed tabs use one compact, colour-coded glyph: green `●`
for ready or running, yellow `◌` for waiting, starting or restarting, red `✕`
for failure, green `✓` for a successful exit, and muted `○` for stopped, not
started or neutral exits. The selected tab name is shown in reverse video;
other names are muted. `NO_COLOR` or `EFFIGY_COLOR=never` turns colour off while
keeping the glyphs and selected-tab mark.

Effigy readers show only the committed extent. A failed or interrupted append
stops capture. The next start, including one after a reboot, continues the log
from its committed text and keeps the unfinished bytes in a private file beside
it; the log names that file, and you can delete it once you don't need it. If the
log or its records are damaged, or the host stopped at the one moment that leaves
the last output undecided, the start is refused and lists the files to move aside
together before starting again.
Underlay and direct file reads are presentation-only: they can show a safe line
awaiting sync that is later lost on crash, and acknowledge no durability.

A host log left by the raw-log writer is never converted automatically. On the
first start after upgrading, Effigy refuses to append to it and names the path;
move that file aside once and start again, and the same public path admits a
fresh canonical log. The old file keeps its bytes and permissions, and no
Effigy reader serves it as canonical. **Stop and reopen pre-upgrade attached log
followers after upgrading** as well: an already-open POSIX descriptor cannot be
revoked. The bundled Underlay follower detects the new inode and reports a
log-restarted gap, including when the replacement grew beyond the old byte
offset. Old bytes are not replayed, and continuity across this one-time
transition is not promised.

## 2) Two Valid Shapes

There are now two honest ways to use managed sessions.

### A. Concurrent TUI Without Container Ownership

This is the older and still valid shape when the repo only wants one managed
multi-process session:

```toml
[tasks.dev]
mode = "tui"

concurrent = [
  { task = "catalog-a/api", start = 1, tab = 3 },
  { task = "catalog-a/jobs", start = 2, tab = 4, start_after_ms = 1200 },
  { task = "catalog-b/dev", start = 3, tab = 2, shutdown_on_exit = true },
  { run = "my-other-arbitrary-process", start = 4, tab = 1 },
  { task = "shell", start = 5, tab = 5 }
]
```

Use this when the repo already owns startup elsewhere and only wants managed
tabs, process ownership, and shell access.

### B. Repo-Owned Dev Front Door With Managed Metadata

This is the fuller shipped `v0.3` shape when the repo wants one named task to
own the local environment:

```toml
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
working_dir = "."

[tasks.dev]
mode = "tui"
workspace = "app"
container_lifecycle = true
health_wait = true
health_wait_timeout_secs = 90
ready_message = "App ready at http://project.test"
gateway = true

concurrent = [
  { name = "app", role = "lifecycle", start = 1, tab = 1 },
  { name = "terminal", role = "shell", start = 2, tab = 2 },
  { task = "catalog-a/jobs", start = 3, tab = 3 }
]
```

Use this when the repo wants `effigy dev` to feel like one daily-driver entry
point instead of a sequence of `service`, `container`, `gateway`, `exec`, and
ad-hoc shell steps.

## 3) Managed Contract

The shipped managed-task additions live directly under `[tasks.<name>]`.

### The environment is the session

`effigy dev` is the session in both placements. A managed task bound to a
container environment (`workspace = "app"` resolving to a
`[containers.<name>]` environment) owns that environment, and its tabs are the
environment's own:

- the run's own output tab (named `lifecycle` by default; it carries the
  `[environment]` readiness lines, starts and exits),
- one tab per `[[containers.<env>.host_processes]]` entry, in declaration
  order, with a status line (`starting`, `running`, `ready on <url>`,
  `restarting`, `exited <code>`) and that process's live log,
- one tab per declared workload (`concurrent` entries or the task's own
  `run`), and a local shell tab when the profile declares one.

Placement is the environment's property, not the selector's. Whether a
workload `run_in = "host"` or execs into the environment's primary service,
the session brings the environment up the same way, shows the same host
process tabs, and closes the same way. A bundle therefore needs no `*:tui`
selector and no wrapper task: `effigy dev` in hybrid and container mode is one
session.

A plain task needs no `concurrent` entry per process:

```toml
[tasks.dev]
mode = "tui"
workspace = "app"
run = "bun run dev"          # optional: the one workload of the session
```

That session owns the environment because it declares no entries of its own.
A task that does list `concurrent` entries keeps the older shape unless it
says `container_lifecycle = true` (then the environment is owned, and the
entries add tabs), or `container_lifecycle = false` (the environment is
whoever else started it). `role = "lifecycle"` keeps working, and is no longer
required for `gateway`, `health_wait` or a plain bound session.

Readiness orders the session: workloads start after the environment's `up`
finished and its primary service is running and healthy. Declare that dependency with
`after = ["environment"]` when you want it written down, and order an
environment's host processes with their own `depends_on`.

Current bounded fields:

- `container_lifecycle = true`
  - lets one managed task own the resolved workspace-backed container lifecycle
- `health_wait = true`
  - waits on container-owned routes started by the lifecycle entry before
    projecting readiness; routes targeting external host processes are not
    probed at this stage
- `health_wait_timeout_secs = 90`
  - sets the readiness deadline; defaults to 60 seconds and requires
    `health_wait = true`
- `ready_message = "..."`
  - projects one repo-owned ready message after `health_wait` succeeds
  - requires `health_wait = true`
- `gateway = true`
  - starts the shipped gateway path before the managed runtime starts
  - requires a workspace-backed container binding on the task
  - requires one `concurrent` entry with `role = "lifecycle"`
  - requires the resolved container to declare local DNS ownership

Current special concurrent roles:

- `role = "lifecycle"`
  - the lifecycle-owned process that starts the task's named container session
- `role = "shell"`
  - opens the primary-service container shell through the shipped
    `effigy container shell` path

The important boundary is that this remains repo-owned task configuration. The
guide is describing one richer task contract, not a special-case built-in dev
command.

## 4) Concurrent Entry Options

Profile entries support:

- direct task references (`catalog/task`) via `task = "..."`, or
- arbitrary process commands via `run = "..."`, or
- relative path task references (`../repo/task`) via `task = "..."`, resolved
  from the current catalog root
- integrated shell access through either:
  - legacy `task = "shell"` for the older concurrent-session shape
  - `role = "shell"` for the managed dev-front-door shape
- optional lifecycle root via `shutdown_on_exit = true` on one process or a
  small set of processes when their exit should stop the whole managed session
- optional profile overrides via `[tasks.dev.profiles.<name>]` with their own
  `concurrent = [...]`
- `start = <N>` controls spawn order. Equal ranks keep manifest order.
- `after = ["environment"]` states the ordering dependency the session already
  has: the environment phase finishes before any workload starts. It is the
  one accepted value; order environment host processes with `depends_on`.
- `start_after_ms` still delays its entry for the v0.15 line, but it no longer
  orders a managed session. A manifest or bundle declaration emits one
  deprecation notice naming the readiness/dependency replacement and removal in v0.16.

Run-array note:

- if another task sequence uses `{ task = "dev" }` to reference a
  managed/concurrent task, Effigy delegates through a nested `effigy <task>`
  invocation rather than requiring that managed task to also define an inline
  `run = ...`

Managed shell tabs always use:

- `exec ${SHELL:-/bin/zsh} -i`

`[shell]` was removed in v0.15: there is no manifest override. A manifest that
still declares it loads, and the table is ignored with one deprecation notice
per manifest.

## 5) Profile Example

Profile overrides still work on the fuller managed contract:

```toml
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "web"
working_dir = "."

[tasks.dev]
mode = "tui"
workspace = "app"
container_lifecycle = true
health_wait = true
ready_message = "App ready at http://project.test"
gateway = true

concurrent = [
  { name = "app", role = "lifecycle", start = 1, tab = 1 },
  { name = "terminal", role = "shell", start = 2, tab = 2 },
  { task = "catalog-a/jobs", start = 3, tab = 3 }
]

[tasks.dev.profiles.admin]
concurrent = [
  { name = "app", role = "lifecycle", start = 1, tab = 1 },
  { name = "terminal", role = "shell", start = 2, tab = 2 },
  { task = "catalog-a/jobs", start = 3, tab = 3 },
  { task = "catalog-c/admin", start = 4, tab = 4 }
]
```

## 6) Runtime Behavior

- One tab per managed process or role, and one per environment host process
  when the session owns its environment. Host process tabs show the status the
  process's own supervisor reports and follow its log; the status line is
  `starting`, `running`, `ready on <url>` (a declared listener that published
  its route), `restarting` (the restart policy replaces the exited generation)
  or `exited <code>`.
- `--headless` shows the same facts as text: `[name] [host] <status>` and
  `[name] <line>` for each environment host process, beside each workload's
  `[name] <line>`.
- If a process has `shutdown_on_exit = true`, its exit becomes a full-session
  stop signal for the rest of the managed stack.
- `role = "lifecycle"` owns the task's resolved workspace container bring-up
  and shutdown.
- `role = "shell"` uses the primary-service container shell and coexists with
  the lifecycle-owned container session.
- `health_wait = true` delays the final ready projection until the
  task-owned container health gate succeeds.
- `ready_message` is shown only after that ready state is reached.
- `gateway = true` starts the gateway before the managed runtime when
  the task-owned container environment declares local DNS ownership.
- The interactive TUI renders its first frame without waiting for configured
  startup delays to finish; zero-delay children may start concurrently with
  that first paint. Tabs show waiting, starting, running, and failed startup
  states; child output and key input continue to be handled while a configured
  `start_after_ms` delay is pending.
- Child startup still follows the configured order, and each
  `start_after_ms` remains a delay before that entry is spawned. `Ctrl+C`
  cancels pending startup and gracefully stops only children already owned by
  the session. A child startup failure is shown in its tab and stops the
  already-started session children before terminal restoration.
- Non-shell tabs use input panel mode (`Tab` toggles command/insert; `Enter`
  sends input).
- Shell tab uses direct terminal capture mode:
  - `Ctrl+G` toggles shell capture on/off
  - when capture is on, keypresses go directly to shell, including `Tab`
    completion
  - shell tab label shows `shell [live]` when capture is active
- `Tab` / `Shift+Tab` cycles tabs.
- `q` or `Ctrl+C` exits and terminates child processes.

## 7) Local Dev Relationship

For repos using the fuller bundle-backed local-dev story, `effigy dev` sits at the
end of this chain:

1. `effigy bundle inspect` / `effigy bundle sync` to inspect or refresh the
   active bundle source the repo already declares
2. `effigy service list` / `effigy service extract` for bundled service
   fragments when the repo needs to take ownership of one
3. `effigy container up` / `effigy container status` for substrate lifecycle;
   without a name it resolves the `[systems].default` workspace container, and
   `--system <NAME>` selects one declared system
4. `effigy gateway up` / `effigy gateway status` for local domains and
   TLS-backed routes (usually auto-started via `gateway = true` on the
   managed task)
5. `effigy workspace` for an interactive Linux-native maintenance shell
   inside the resolved workspace service
6. `effigy exec ...` for one ad-hoc command inside the dev container
7. repo-owned managed task such as `effigy dev` when the repo wants all of
   that under one named session front door

That means `effigy dev` should normally be the repo's opinionated aggregator,
not the only way the substrate can be used. Use `effigy container` + `effigy
workspace` when you want substrate access without launching the whole app
concurrent; use `effigy dev` for daily runtime.

## 8) Environment Controls

### One supervisor per run

Every managed run has one supervisor: a detached Effigy process in its own
session that owns the run. It admits the run in the kernel journal, then runs
setup, the gateway, the environment and every workload, and its one settle is
the only cleanup. The TUI, `--headless` and `--detach` are front ends over that
run:

- The TUI and `--headless` stay attached. `--headless` prints the run's own
  lines (`[environment]`, `[managed]`) and every workload's output as
  `[name] line`. Closing the terminal, SIGHUP, SIGINT, SIGTERM or SIGKILL to
  that client stops and settles the run, and the client exits non-zero when
  the settle leaves residue. A second interrupt within two seconds escalates
  the stop.
- When a TUI session ends because startup failed (for example, the environment
  `up` step exited non-zero, a host process failed, or a readiness check
  failed), the client drains final output before rendering the summary, marks
  the output tab (and any failing host process tab) as failed in Process
  Results, prints the environment's `[error]` block (including its `Next:`
  line) or a bounded tail of its output before teardown lines in Failure
  Output, and ends with `next:` pointing to `effigy <task> logs`
  (adding `--profile <name>` for a non-default profile). A normal quit (`q`) or
  `Ctrl+C` prints no Failure Output section.
- `--detach` returns once every workload has started, before `health_wait`
  routes have answered (`status` and `logs lifecycle` show them). The run
  keeps going until `effigy dev stop`. Killing a detaching client before that point stops
  the run it started.

The journal is the run's only record. `.effigy/runtime/managed/` session
files, stop markers and lifecycle state files are gone. A live run left by
v0.14 is refused with its own stop command and never adopted.

Headless runs never allocate an interactive TTY and never start shell-role
tabs: shells belong to a terminal.

The active tab's output pane shows full wait details from the resolved ordering
graph. Before output arrives it names the wait directly; while output streams,
the pinned one-line wait banner keeps that detail visible. For example, it can
show `waiting for environment (containers 3/4 healthy)` while the tab bar stays
compact, or name a host process's `depends_on`, a listener's declared readiness
request such as `waiting for GET / -> 200 (12s)`, or the accepted legacy
`start_after_ms` delay as `scheduled delay: 1.2s remaining`. That delay orders
nothing and therefore names no dependency.

The environment's host processes are managed entries from the moment the run
starts: the run publishes their graph and the environment identity before its
phase can block, so during a slow bring-up `api`, `front` and `admin` all name
the environment and its healthy container count, and a tab is announced as
started only once its published wait is over. The activation records the phase and the complete host graph on one kernel
operation before it can block, then names each process's `depends_on` reader. A host that declares no dependency of its own still has a real wait: the plan
launches entries one at a time, in the resolved dependency order, so its tab
names the launch the plan is performing now and that entry's actual phase
(`jobs [waiting: api starting]`) instead of leaving it blank, naming a queued
neighbour or inventing a dependency. If a launch aborts the plan, every entry it
never started is terminal and says so (`not started — plan stopped after api
failed: …500…`), so no tab waits after the plan has ended. A restart re-confirms
the reader it declares even when another call started it, and names that wait
while it blocks (`front [waiting: api running]`); it publishes only the entries
it starts, never claiming another call's running processes ready. Every observation is a complete journal snapshot, matched to the exact parent
run. The parent graph stays visible until the matching activation observes its
hosts, and another run cannot replace it. Text, panes and status read the same
snapshot even when an event notification is lost. If the planner
published a failure, that entry and its report stay: the run's generic `up`
exit never replaces them, and the run's own error names the failing entry and
what it observed. A prerequisite failure is terminal
and attributed — `front [not started: api failed]`, and the pane reads
`not started — api failed (status 500)` — and no dependent starts. Only a
dependent that needs the failed entry's *readiness* loses it: a workload that
only needed its predecessor to start keeps going after that predecessor exits
non-zero (`fail_on_non_zero = false`), even inside its own scheduled delay. The
environment phase's own record is terminal on every exit — settled on a
success, a stop or a nothing-to-await fallback, and attributed with its headline
and first evidence on a failure or timeout — and a new session resets it at its
own boundary — for every named environment, with or without host processes —
before polling and before composing, so the previous run's counts never appear
in the new one; the reset never touches the staged host snapshot. The same
state reaches `--headless` (`[managed] front: waiting for api (starting) (4s)`,
`[api] [host] waiting for GET / -> 200 (12s)`) and `status`.

The environment phase runs before any workload: `container up` as a child of
the run, then the service's own readiness, polled with backoff until the
workspace service answers or the readiness budget runs out
(`health_wait_timeout_secs`, default 60 seconds). Readiness is observed and
never a fixed timer, so a slow first engine start delays the workloads
instead of failing them, and workloads need no `start_after_ms` to wait for
the environment. With `health_wait = true`, the task's routes are probed once
every workload has started, since the workloads serve them; the ready
message prints when they answer. Under the default 60-second budget (when
`health_wait_timeout_secs` is not explicitly configured), while live container
workloads are still compiling or starting and the backend listener has not
opened yet, the readiness clock waits until the listener becomes reachable,
bounded by a 300-second workload-silence stall window and an 1800-second
per-route cold-build ceiling. During `health_wait`, any non-zero workload
exit, a manifest-proven route owner (`PORT`, `[[deploy.model.services]]`,
distinct container `service`, or a single container workload) exiting `0`, or
all relevant workloads exiting before the route answers fails fast immediately;
when route ownership is unknown, a clean `exit 0` sibling is preserved while
another relevant workload remains alive (within the 300-second silence window
and 1800-second ceiling). Once a listener opens, a route that stays unhealthy
fails at the 60-second budget, and an explicit `health_wait_timeout_secs`
always enforces a hard deadline from workload start.

The environment's host processes belong to the run's environment, so the same
close applies to them in both placements: a run that started the environment
stops its host processes and the backend, and a run that borrowed an
environment leaves both running. `effigy <task> status` lists the run's
workloads; `effigy container status` lists the environment's host process runs,
their PIDs and their last exits.

A run holds its environment while it lives, so `container down`, handover
and recovery refuse until it settles. A run that brought its environment up
stops it when the run settles. A run that found an environment already
running from an explicit `container up` borrows it and leaves it running. A run that holds an environment stays up
when its workloads exit, until a stop; `shutdown_on_exit` still ends it.

A stop reports settled only after the run's settle finished:
- every owned host process has ended, including the process groups the run
  exec'd into its container environment. Those are ended through the container
  adapter after checking the marker's run nonce, so an in-container
  `cargo run` cannot outlive the stop;
- the environment the run started is down (volumes kept);
- the run is `closed` in the journal. `cleanup incomplete` lists the residue
  in `status`, `stop` exits non-zero, and the next run settles it first.

Use another shell or automation process to inspect or stop it:

```sh
effigy dev status
effigy dev status --json
effigy dev status admin
effigy dev logs
effigy dev logs api
effigy dev logs api --follow
effigy dev logs --profile admin
effigy dev logs lifecycle
effigy dev stop
effigy dev stop admin
```

`status` reports the run, its environment and each started process with PID,
state and exit code, then every entry that has not started with the prerequisite
or probe it waits for; when multiple entries share the same failure cause,
`status` prints that cause once and lists `effigy <task> logs` (with
`--profile <name>` when non-default) in `next`. `--json` prints `effigy.managed.status.v1`: each process
carries `waiting_on` when it is starting against a named wait, and the additive
`waits` list carries `scope` (`workload`, `host` or `environment`), `phase`,
`waiting_on` (`kind`, and `name`/`phase`, `healthy`/`total`, `probe` or
`remaining_ms`) and `not_started_because` for an entry that never started. The
environment's host processes and phase publish their waits in the environment's
own scope, so a `depends_on` wait and a listener's readiness probe are part of
the same projection; a wait that settled is recorded as settled and never
reported. The run publishes its environment identity before its phase can
block, so `status` reports those host waits throughout bring-up rather than
only once the environment effect is recorded. `logs <name>` reads a workload's log; `logs lifecycle` reads the run's own output (setup,
environment, readiness, starts and exits). A failed run names the failing
process, its log command and the log's tail in the task error. `stop` is
idempotent: on a closed run it reports the run's outcome. If the supervisor
died, the run's sentinel has already settled it, or `stop` settles it.

Start delays remain interruptible: stop cancels children that have not
started yet. While a run is live, recovery, lease expiry and another
environment's handover cannot stop its environment before that run settles;
a handover asks the run to stop and waits for its settle. Use the task's
`stop` control before an unrelated explicit `container down`.

- `EFFIGY_MANAGED_HEADLESS=1`
  - follows the run as text (`--headless`)
- `EFFIGY_MANAGED_TUI=0|false`
  - disables TUI auto-launch; a run then needs `--headless` or `--detach`, or it
    refuses before starting anything
- `EFFIGY_MANAGED_TUI=1|true`
  - forces TUI launch on an interactive terminal; without one, a run refuses
    like any other run with no `--headless` or `--detach`
- `EFFIGY_TUI_DIAGNOSTICS=1|true`
  - enables post-run TUI diagnostics summary for emulator/runtime debugging

### One vault question per session

When the checkout declares a built-in vault and that vault exists, a managed
session resolves vault access **once, before any front end renders** — TUI,
`--headless` or `--detach` — and everything it starts uses that access:
the environment `up`, the run's supervisor, nested `effigy` steps Effigy
launches itself, and environment host processes whose `run` is one Effigy
command (`effigy ...` or `exec effigy ...`). A locked vault asks on the real
terminal once, before the session takes the screen, instead of inside a tab.
Your own commands never receive the passphrase: a shell tab, a `run` command,
or a host process wrapped in a shell (`cd api && effigy ...`) resolves its own
access. A host process that only needs secret values declares
`secrets = "required"` instead
([guide 063](063-container-system-guide.md#secrets-for-a-host-process)). Nothing is persisted: the session does not seal a command
credential, so the workaround of running `effigy secrets unlock` before the
TUI is no longer needed for this.

The order is the one secrets already use: a passphrase this invocation holds,
the sealed command credential `effigy secrets unlock` leaves, or one prompt.
With no terminal and none of those the session refuses before it starts
anything and names the fix — `effigy secrets unlock` once, or
`EFFIGY_SECRET_PASSPHRASE` for one invocation. The local-dev key serves a
resolved `dev` session's own secrets, and those its host processes declare,
without a passphrase. It is never handed to another task's children.

### Restart the managed dev session

To restart the repository's managed `dev` session, inspect and stop that run,
then start the same task in the background:

```sh
effigy dev status
effigy dev stop
effigy dev --detach
```

This sequence restarts the managed application processes and leaves the shared
gateway available to other sessions. Gateway auto-start prints an operator
notice before waiting if administrator approval may be needed. If startup times
out, run `effigy gateway status` before retrying; an unknown process identity
keeps its records held for reconciliation.

## 9) Validation Checklist

1. Run `effigy dev` from repo root and verify the expected default profile
   opens.
2. If the repo uses a workspace-backed container binding, verify the resolved
   environment starts and shuts down with the managed session.
3. If the repo uses `gateway = true`, verify the gateway starts only
  when the container declares the expected local domain route.
4. If the repo uses `health_wait = true`, verify readiness is delayed
  until the health gate passes.
5. If the repo uses `ready_message`, verify the final ready message is
  honest and repo-specific.
6. If the repo uses `role = "shell"`, verify shell input capture and completion
   work in the embedded terminal tab.
7. If the repo uses `shutdown_on_exit`, close the designated root process and
   verify Effigy tears down the remaining child processes automatically.

## Related Guides

- [`025-command-reference-matrix.md`](025-command-reference-matrix.md)
- [`055-everyday-workflows.md`](055-everyday-workflows.md)
- [`063-container-system-guide.md`](063-container-system-guide.md)
- [`064-system-workspace-and-dev-contract.md`](064-system-workspace-and-dev-contract.md)
- [`022-manifest-cookbook.md`](022-manifest-cookbook.md)
- [`023-troubleshooting-and-failure-recipes.md`](023-troubleshooting-and-failure-recipes.md)

## Next Step

After choosing whether your repo needs the older concurrent-only shape or the
full managed dev-front-door contract, codify that task in `effigy.toml` and
verify the full local session with `effigy dev` before adding more onboarding
prose or wrapper scripts.
