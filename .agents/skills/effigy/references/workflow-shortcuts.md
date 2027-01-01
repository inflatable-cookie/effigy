# Workflow Shortcuts

Common command chains, ordered by frequency.

Pick the chain that matches the current job. `rg` plus the docs index is the
right default for code-understanding questions, but not for every Effigy
interaction.

## Map code before scanning

```bash
rg -n "<symbol>" crates src
```

Read `docs/README.md` for the owning knowledge file. Effigy has no code graph in
v0.15, so there is no index to build or refresh.

## Run tests

```bash
effigy test --plan                    # inspect execution shape
effigy test <suite-or-runner-filter>  # run a focused test selection
effigy --json test --plan            # JSON envelope for another tool
```

Use the selector named in the current work brief or a current draft. Filtered
validation should cover changed code and compile touched targets;
`effigy test --plan` never executes a suite.

## Bring local dev up

```bash
effigy container up          # start containers declared in catalog
effigy gateway status        # confirm gateway routing reachable
effigy dev                   # repo task (commonly named dev); not a built-in verb
```

To tear down:

```bash
effigy container down
```

For deeper container ops: `docs/guides/063-container-system-guide.md` and
`docs/guides/064-system-workspace-and-dev-contract.md`.

## Test against local library edits

```bash
effigy deps link cargo ../signal --dry-run
effigy deps link cargo ../signal
effigy --json deps status cargo
effigy deps unlink cargo ../signal
```

Use `bun` for a Bun package library. Re-run the same Bun link after
`bun install` if status reports symlink drift. Never edit the committed
manifest or use Bun `--save`. Guide:
`docs/guides/077-local-dependency-linking.md`.

## Validation for changed work

```bash
effigy tasks
effigy --plan <focused-selector>
effigy test <suite-or-runner-filter>
```

Use the current work brief's named Effigy selectors or a current task draft's
plan to choose tests for changed code and compile touched targets. Run the
repository's docs selector once when docs changed. Record each exit status;
for a background command, record its PID and stop only that process or group.
Effigy selectors preserve host-wide admission for admission-aware work.

For declaring ordinary path and package gaps in QA groups, including how a
matching gap takes precedence over member coverage, see the QA-group scope
section in `docs/guides/081-bounded-qa-groups-workflow.md` and its linked
contract and architecture references.

The planner owns full `effigy qa` on `main` at Nucleus milestones. It is not the
default per-task or pre-push recommendation. See
`docs/guides/080-host-wide-validation-admission.md` for binary and admission
proof.

## Project setup and baseline scaffolding

For a project without `effigy.toml` (or with only a placeholder), follow
`project-setup.md`: read the project's existing commands, write `effigy.toml`
with its real everyday tasks, let built-in test detection work where it can,
and check it with `effigy tasks`, `effigy doctor`, `effigy test --plan`, and a
real run of each safe task.

`effigy init` only adds baseline files and a placeholder manifest:

```bash
effigy init                        # idempotent baseline repo setup
effigy init --check --json         # no-write setup report for agents/tools
```

## Repo scanners

```bash
effigy doctor --verbose              # health + enabled scan checks
effigy scan god-files --json
effigy scan duplicate-blocks --json
```

Use this lane only when health, drift, or scanner output is the actual job.
Do not insert `doctor` into ordinary code-understanding or task-execution work.

## Changelog

```bash
effigy changelog extract --version X.Y.Z         # extract a release section
effigy changelog extract CHANGELOG.md --version X.Y.Z  # explicit file
effigy --json changelog extract --version X.Y.Z   # JSON envelope
```

## Secrets import

When `[secrets]` is declared and values live in a dotenv file:

```bash
effigy secrets import
effigy secrets import infra/local.env --json
```

## Release inspection (read-only)

First prove the clean, pushed candidate commit through manually dispatched
`ci.yml` and `ci-macos.yml` runs. Release inspection checks both exact-SHA
runs; it does not accept a green run from another commit.

```bash
effigy release --plan                  # dry-run the release flow
effigy release status --check-gates    # show gate states
effigy release gates                   # list gates and current pass/fail
effigy release receipt                 # print what the last Run recorded
```

These are safe to run unprompted. They read and report; none of them writes a
version file, commits, tags or pushes.

## Release mutations (require explicit human ask)

`release run` mutates. Its `prepare` stage commits, its `publish` stage pushes
tags and its `closeout` stage pushes the release commit, so no form of it is
safe to run unprompted:

```bash
effigy release run --to certify       # prepare and certify, publish nothing
effigy release run                    # publish tags and the release commit
effigy release resume <run>           # continue an interrupted Run
```

See `release-protocol.md` and `footguns.md`.

Distribution evidence (`preflight`, `proof`, `evidence validate`, …) also
lives under `effigy release`, not a separate `effigy distribution` command.
See `built-in-surfaces.md` and `docs/guides/062-distribution-system-guide.md`.

## Doctor + explain

```bash
effigy doctor                       # health + routing diagnostic
effigy doctor <selector> --           # why does this selector resolve here
effigy doctor --json                # machine-readable envelope
```

This is the right surface for ambiguity and repo health, not a default greeting.

## JSON output

For command modes that support JSON, append `--json` (or prefix with
`effigy --json <command>`) to get an `effigy.command.v1` envelope.
`container <NAME> logs --json` snapshots support JSON; their `--follow`
modes reject it. `workspace` and interactive `container shell` have no JSON
form. For a finite shell command, supply all required bounds:

```bash
effigy container <NAME> shell --command 'printf hello' --bounded --deadline-ms 30000 --stdout-limit-bytes 1048576 --stderr-limit-bytes 262144 --json
```

See `json-envelope.md`.

## Bootstrap from outside the repo

When you don't have the binary on PATH yet:

```bash
effigy bootstrap git@github.com:inflatable-cookie/effigy.git
```

Or run from source:

```bash
cargo run --bin effigy -- <command>
```
