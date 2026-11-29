# 020 - Ordered Sequences and Task Locks

Run arrays execute in declaration order. A failed, timed-out or stopped step
prevents later steps from starting. The same engine runs host sequences in text
and JSON modes; JSON only captures output and reports each step. Nothing runs
concurrently unless a step opts in with [`parallel`](#parallel-steps).

```toml
[tasks.validate]
run = [
  { id = "tests", task = "test vitest \"user service\"" },
  { id = "report", run = "printf validate-ok", timeout_ms = 120000 }
]
```

Each step is a child kernel run. Host shell, built-in and Rhai processes run
under custody; nested task references acquire their canonical Task gate.
References to an active ancestor fail with a cycle error before gate acquisition.
A nested task inherits a shared lock already held by an ancestor; unrelated
holders still exclude it. Nested admissions fail immediately on other busy gates,
so opposing reference trees cannot wait on one another.

`id` labels a step and must be non-empty and unique when supplied. `timeout_ms`
bounds host steps, including nested task commands. Expiry returns 124 and settles
owned descendants before any later step can start. INT, TERM and HUP stop the
active step and return 128 + signal. Owner SIGKILL triggers sentinel settlement.
Rerunning starts at step one after settling an interrupted predecessor; it never
resumes mutation steps silently.

Sequence `depends_on`, `retry`, `retry_delay_ms` and `fail_fast` were removed in
v0.15. Remove these keys and place steps in their required order. Use the invoked
tool's retry policy when needed. The one exception is `fail_fast` on a
`parallel` step. Container steps run in the same engine: the
workload runs in its service container under the step's remote custody, and a
stop, signal or timeout reaches the container session, not only the local
client. Guest re-entry remains unchanged. Container setup embedded in a
lifecycle-managed process command retains its existing readiness and startup
order and reports only its process exit until the run supervisor takes custody
of managed processes.

## Parallel Steps

A `parallel` step runs independent members concurrently, up to `concurrency`
at a time. It is one step of its sequence, so setup finishes before the first
member starts, and later steps run only after every member passed.

```toml
[tasks."qa:stage"]
run = [
  { task = "qa:setup" },
  { parallel = [
      { task = "proof:api" },
      { task = "proof:web" },
      { id = "lint", run = "bun run lint", timeout_ms = 120000 },
    ], concurrency = 4 },
  { task = "qa:report" },
]
```

| Key | Meaning |
| --- | --- |
| `parallel` | Members: command strings, or `run`, `task` or `rhai` steps. Members start in this order. |
| `concurrency` | Required, at least 1. The most members in flight at once. |
| `fail_fast` | Default `false`: every member runs. `true`: the first failure stops the running members and starts no more. |
| `env`, `env_file` | Apply to every member and to later steps. A member's own `env` or `env_file` applies to that member only. |
| `id`, `timeout_ms` | The step's label, and a time limit for the whole group. |

### Bounding workers from the host

Set `EFFIGY_TASK_CONCURRENCY=<N>` to cap every `parallel` step without editing
the manifest. The effective bound is the lowest of `concurrency`, `N` and the
member count. It only lowers a declared bound: sequences stay sequential. Each
member inherits an equal share of `N` (at least 1), so nested groups stay inside
the cap. Anything but a positive integer refuses the run before any step starts.

### Output and failures

Each member's output is held until it ends, then printed as one block under
`==> <task> [<n>/<total>] <member>: <result>`, in completion order. Both of its
streams go to stdout. A member is named by its `id`, else by what it runs. A
failed member's block is held for the end summary, which lists every failure
with its exit code and output, then the members that were cancelled or never
started. Effigy keeps the newest 8 MiB of each member's output. With `--json`,
the step's `parallel` record keeps `stdout` and `stderr` apart for each member.

A failed group exits with the code of its first failed member as declared, or,
with `fail_fast`, of the member that failed first. A group that was interrupted
exits 128 + signal, and one that outran `timeout_ms` exits 124.

### How members run

- Every member is its own process under custody with its own child run. A
  `task` member runs as a separate `effigy` process. Ctrl-C, TERM, `fail_fast`,
  a time limit and an owner SIGKILL stop each member and its descendants.
- Members read no stdin.
- The composed task is admitted once. If any member task is
  `admission = "heavy"`, the whole run is admitted as heavy before its first
  step ([guide 080](080-host-wide-validation-admission.md)). Effigy cannot see
  inside a `run` command: if one starts a heavy `effigy` run, declare the
  composed task `admission = "heavy"` so it does not ask the hook itself.
- `effigy <task> --plan` lists each group, its effective bound and its members.

### What is refused

These are refused before any step runs:

- Two members that would run the same task, or take the same `lock`, including
  through tasks they compose. Neither can run twice at once. `test:focused`
  with different arguments is allowed.
- A member needing a `lock` the composed task holds.
- A nested `parallel` group (reference a task that declares one instead).
- A shell command member in a container-bound task (give it its own task).
- A `task` member in an external skill task.

`parallel` works in a task's `run`. It is refused in managed `setup` and in test
suites, and a task that declares it cannot be flattened into a managed process
command; use `run = "effigy <task>"` there.

## Lock Scopes

Every task run holds a kernel gate for its resolved task identity
([017](../knowledge/contracts/017-task-status-record-and-active-run-model-contract.md)):

- `task:<selector>`: one gate per declared task. `build` from inside a catalog,
  `api/build` and `./apps/api/build` are the same task and share it; `a:b` and
  `a-b` never do.
- `shared:<name>` when a task opts into a shared lock name; every task
  declaring the name excludes the others.
- `test:focused` keys its gate by its own arguments (Q-015): the resolved task
  plus the arguments its command receives, normalized. Two different filters
  run together; two identical invocations exclude one another. Effigy's flags
  (including the wait) and shell quoting are not part of the key, and argument
  order and repetition are kept, so two different filters are always two
  keys. An invocation with no task arguments keeps the plain
  `task:test:focused` gate. The run still records `test:focused` as its task,
  so `effigy runs`, `effigy run status <id>` and `effigy tasks status
  test:focused` read it as that task.
- A managed profile is recorded on its run; the gate stays per task.

Independent tasks keep independent gates. Two validation or QA selectors can
run together unless they share an explicit `lock` name.

The gate is held exactly while the run's Effigy process lives and is released
when it exits, `kill -9` included. Nothing reclaims, steals or unlocks a live
gate, and a SIGSTOPped holder keeps it.

On conflict (exit 75), Effigy names the holder from the gate probe: pid on this
host, run id, age, and `stopped` when SIGSTOPped, plus
`effigy tasks status <selector>` and the wait flag. JSON callers get
`effigy.lock-wait.v2` as `error.details`.

Callers may wait for a live run with `--lock-wait-ms <N>` before the task name,
or `EFFIGY_LOCK_WAIT_MS`. `0` (the default) fails immediately. For
`test:focused` the default is about two minutes: an identical normalized
invocation waits that long for its peer, while an explicit flag or
environment value, `0` included, replaces the default.

The flag is exported as `EFFIGY_LOCK_WAIT_MS` to the run's process
environment, so a nested `effigy <selector>` that a task step starts waits on
the same terms as the outer run. An explicit flag replaces an inherited
environment value; without the flag the environment value stands. A skill run
takes the flag too: `effigy --lock-wait-ms <MS> skill run <skill>/<task>`.

## Related Guides

- [Manifest cookbook](022-manifest-cookbook.md)
- [Task routing](016-task-routing-precedence.md)
- [JSON output](017-json-output-contracts.md)

## Next Step

Use `effigy --plan <task>` to inspect selection, then run the targeted task and
inspect `effigy tasks status <task>` for child-run outcomes.
