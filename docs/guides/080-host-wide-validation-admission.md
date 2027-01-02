# Heavy tasks and run control

Effigy runs heavy tasks itself. If you want them to wait for capacity, give
Effigy an admission hook; Effigy never schedules work on its own. Every run,
heavy or not, can be named, inspected, followed, stopped and released.
Contract [049](../knowledge/contracts/049-heavy-validation-admission-contract.md)
is the authority.

## Mark a task heavy

```toml
[tasks."qa:ci:fast"]
admission = "heavy"
run = "cargo nextest run --workspace"
```

The class is metadata. With no hook set, a heavy task runs exactly as any
other. `effigy --json tasks` and `effigy --json --plan <task>` show
`"admission": "heavy"`. Task names mean nothing: `qa`, `ci` and `ci:fresh` are
heavy only when they declare it.

## Gate heavy runs with a hook

Set `EFFIGY_ADMISSION_HOOK` in the environment you launch agents or shells
from:

```sh
export EFFIGY_ADMISSION_HOOK="$HOME/bin/heavy-slot"
```

Before a heavy run starts its command, Effigy runs the hook with the request
in `EFFIGY_ADMISSION_REQUEST`:

```json
{"schema":"effigy.admission-request.v1","run_id":"agqvltk3r7jktaa6vi23dpcu4a","task":"qa:ci:fast","class":"heavy","cwd":"/work/app","root":"/work/app"}
```

The hook prints `admit` or `deny <reason>` on stdout. Anything it prints on
stderr reaches the operator while they wait. After `admit` it keeps running;
Effigy stops it (TERM) when the run ends, however the run ends. Hold your slot
for as long as the hook lives:

```sh
#!/bin/sh
# heavy-slot: take a host slot, hold it until Effigy stops this process.
slot=$(my-scheduler acquire --request "$EFFIGY_ADMISSION_REQUEST") || {
  echo "deny no capacity"; exit 0; }
trap 'my-scheduler release "$slot"; exit 0' TERM
echo admit
while :; do sleep 1; done
```

Effigy waits up to `EFFIGY_ADMISSION_HOOK_TIMEOUT_MS` (default one hour).
Denial, a timeout, a crash or a malformed answer refuses the run: its command
never starts, and `--json` errors carry `effigy.admission.v1` details.

Nested heavy invocations inside an admitted run do not call the hook again:
children inherit `EFFIGY_ADMITTED`, and QA-group members run inside the
group's one admission.

A task with a [`parallel` step](020-dag-lock-policy-baseline.md#parallel-steps)
whose members include a heavy task is admitted once, as heavy, before its first
step. To bound how many members run inside that admission, set
`EFFIGY_TASK_CONCURRENCY`.

## Resolve the admitted image against the request's cwd

The request's `cwd` and `root` are the paths Effigy ran in. A hook that reads
the admitted workload's image from the process argv must resolve a relative
`argv[0]` (for example `./target/debug/effigy`) against the request's `cwd`:
resolved against the hook's own working directory it is a different path, and
the run is refused as an unidentifiable workload whose image does not resolve.
Effigy cannot resolve a caller's relative argv for the hook — the process
image stays exactly as the caller typed it — so an absolute invocation
(`"$(pwd)/target/debug/effigy"`) is the one form a hook needs to resolve
nothing to identify.

Effigy's own wait for the hook is bounded by
`EFFIGY_ADMISSION_HOOK_TIMEOUT_MS`; an expired wait refuses the run with its
`effigy.admission.v1` details rather than waiting forever.

## When the owner dies

If the Effigy process that admitted a run dies before the run settles, the
run's memory guard settles it and writes one row to the checkout journal, so
`run status` still answers after the process has gone:

```sh
effigy --json run status agqvltk3r7jktaa6vi23dpcu4a
# "evidence_source": "foreground-terminal-record.v1",
# "checkout_id": "4:6f0106cdfc7327d913ccf9dd28c91c7d", "boot": "..."
```

The row records the guard's cleanup evidence. It carries no process identity
for recovery or signaling. `run logs` reports no retained log and `run stop`
refuses.

## Name and control runs

```sh
effigy --run-id ci-1234 qa:ci:fast        # start, or attach if ci-1234 exists
effigy runs                               # this checkout's runs
effigy run status ci-1234                 # by key or run id
effigy run logs ci-1234 --follow          # output until it settles, then its exit code
effigy run stop ci-1234                   # stop a live run, release a parked sentinel, or clear dead residue
effigy run stop ci-1234 --abandon-pipe-holders # let a parked sentinel drop custody when an escaped process still holds its pipe
```

A parked sentinel is a guard whose owner is gone and whose process-group
closure is still unproved. `run status`, a lock-wait timeout and `doctor` name
that holder (run id, task, sentinel or owner PID, checkout, state) and print
`effigy run stop <run>` when a parked snapshot exists. `run stop` re-inventories
the same membership the sentinel uses; live PIDs are named and nothing is
signalled. If the sentinel is proven dead and its recorded groups are empty,
`run stop` removes the stale snapshot directly. If an escaped process still
holds the run's watch pipe (or the snapshot was written by an older Effigy
version that did not record watch-pipe state), plain `run stop` refuses without
signalling; pass `--abandon-pipe-holders` to ask the sentinel to drop custody
without signalling that process. An older sentinel that never wrote a parked
snapshot cannot handle the request.

A `closed` run with `incomplete` cleanup and unacknowledged residue blocks later
admissions for the same owner (`PredecessorUnsettled`). `effigy run stop <run>`
verifies the run is `closed`, `incomplete`, and unacknowledged, re-checks that
every recorded owner, supervisor, sentinel, and residue effect process or
process group is dead (refusing by PID and signalling nothing if any process is
alive), and records `residue_ack` through the kernel store so later runs admit
again. When an older journal records a Compose interpolation file, clearing
residue leaves it for manual cleanup and directs the operator to `effigy doctor`.
`run release` and `run acknowledge` have been removed and point callers to
`effigy run stop <run>`.

A repeat of `--run-id ci-1234` never starts a second run: it attaches to the
first and exits with that run's result, even when the run already finished.

A single workload started with `--run-id` logs its output, redacted, unless
both stdout and stderr were terminals. Built-in `test` and multi-step tasks
own child runs rather than one workload log: `run logs <key>` reports the
parent outcome and that no parent log was kept. Other runs keep no log. A
follower that loses its connection resumes exactly where it stopped:

```sh
effigy run logs ci-1234 --follow --stdout-offset 5120 --stderr-offset 96
```

The offsets are the bytes you already received on each stream. In `--json`
mode, `run logs` returns base64 data and each stream's `next_offset` to poll
with. Bytes older than the kept log are reported as expired, never skipped.
If the log is gone, `run logs --follow` still exits with the run's real
result from the journal; only an unreadable journal reports `unknown`.

## Migration note for Queue

Queue workers used the host-run client: `--host-run-request-id`, parent
tokens, `effigy tasks request status|follow`, and the scheduler socket. Those
are gone, and the old flag and command refuse with a pointer here. To keep
host-wide capacity control, Queue:

1. Sets `EFFIGY_ADMISSION_HOOK` in each worker's environment to a small
   command that asks Queue's scheduler for a slot, prints `admit` once it has
   one (or `deny <reason>`), and holds the slot until it receives TERM. The
   request's `run_id` correlates the slot with the Effigy run.
2. Replaces `--host-run-request-id <uuid>` with `--run-id <key>`. Keys are
   1–128 of `A–Z a–z 0–9 . _ : -`; use the Queue task or attempt id. A
   retried submission with the same key attaches instead of running twice.
3. Replaces `tasks request status|follow` with `run status <key>` and
   `run logs <key> --follow`, resuming a lost stream with the offsets already
   received. Exit codes are the task's own; 75 now means only that the task's
   gate is held by another live run.
4. Stops setting `HOST_RUN_TOKEN`, `HOST_RUN_ID`, `EFFIGY_HOST_RUN_ROOT`,
   `EFFIGY_HOST_SCHEDULER` and `EFFIGY_SCHEDULER_OVERRIDE`; Effigy ignores
   them.

Heavy selectors need no scheduler: with no hook set they run directly, on CI
runners too.


## Runtime migration state

v0.15 imports nothing (contract 052 §11), so there is no migration command to
run and no state to report. A retired `$HOME/.effigy/state/kernel.db`, a
cutover manifest and a v0.14.1 stack's lifecycle markers are all ignored: never
read, never changed, never deleted, and never a refusal. Host-wide admission
capacity is unaffected: legacy state is not a machine-wide gate.

