# First Commands By Job

Do not treat these as a mandatory startup ritual. Pick the first command that
matches the job in front of you.

For the full agent sequence and the code-understanding lane, see
`agent-operating-loop.md`.

**Selector reminder:** most names in `effigy tasks` are **manifest tasks**.
Built-ins include `test`, `init`, `doctor`, `tasks`, `scan`, and a few others
(see `effigy --help`). A repo's **`dev`** is almost always a **task**, not a
special CLI verb.

## 1. `effigy doctor`

Health check + routing diagnostic. Reports manifest validity, missing
dependencies, orphan tasks, container readiness, and whether the repo's
selectors resolve cleanly.

Expected: a list of checks with PASS/WARN/FAIL. If FAIL: stop and read the
explanation; the manifest is structurally broken or a required dependency is
missing.

Useful flags:

- `effigy doctor --json` — machine-readable envelope.
- `effigy doctor <selector> <args...>` — show why a selector resolves where it
  does.

Use this when routing is unclear, the repo may be drifted, or selector
resolution itself is the task.

## 2. `effigy tasks`

List the tasks the repo defines or composes. A composed task appears with its
underlying chain expanded.

Expected: a flat or grouped list like:

```
dev
api/test
web/build
```

If the list is empty, the repo doesn't define tasks — it may rely entirely on
built-ins (`test`, `init`, `doctor`, …) or only nested-catalog tasks you have
not opened yet.

Use this when you need task inventory or the selectors named by the current
work brief.

## 3. `effigy test --plan`

Show the resolved test plan **without running it**. Tells you which test
runners will fire, in what order, with what selectors.

Expected output is a plan tree. It never executes tests. The plan combines
named `[test.suites]` when configured, or built-in detection otherwise
(Vitest plus cargo-nextest with a cargo-test fallback, for example).

For machine parsing: `effigy test --plan --json`.

Use this when you need to know what `effigy test` would actually do before you
run it.

## 4. `effigy config`

Show every `effigy.toml` setting with its type and description, grouped by
section. The reference is generated from the manifest model and embedded in the
binary, so it works offline and outside Effigy's repository.

- `effigy config --schema` prints only the full JSON Schema for the manifest.
- `effigy config --inspect` shows the effective merged config — `effigy.toml` +
  includes + bundle defaults + catalog imports — and `--inspect --path <path>`
  focuses one effective value and its source.
- `effigy config path|get|set|unset` manages user-global machine settings.

For machine parsing: `effigy --json config` or `effigy --json config --inspect`.

Use bare `effigy config` to look up a setting or its accepted type; use
`--inspect` when the effective merged config is what you need to check.

## 5. `effigy --json tasks`

Same as `effigy tasks` but as the canonical `effigy.command.v1` envelope.
Use this when you need to programmatically pick a task to run or feed
results into another tool.

```bash
effigy --json tasks | jq -r '.result.catalog_tasks[].task'
```

Use this when another tool or agent step needs task inventory in a stable JSON
envelope.

## What to do with the results

- **The first command answered the job** → proceed with the work the user asked for.
- **Need code ownership or flow next** → `rg` the symbol and read the owning knowledge file.
- **`doctor` reports FAIL** → fix the underlying issue or hand back to user.
  Don't paper over a structural error.
- **`tasks` is empty + user asked for a workflow** → the repo may use raw
  tooling or have no manifest yet. For a new project, follow `project-setup.md`
  (read `package.json`, `Cargo.toml`, etc., and write `effigy.toml`); otherwise
  ask the user which surface they prefer.
- **Selector ambiguous in `effigy doctor <selector> <args...>`** → ask the user for the intended
  scope rather than guessing.
