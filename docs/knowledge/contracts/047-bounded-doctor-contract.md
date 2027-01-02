# Bounded Doctor Contract

Owner: doctor, scan, catalog-routing, and task-execution maintainers

## Purpose

This contract makes doctor bounded and useful in large monorepos without
weakening diagnosis. It separates cheap structural health from explicit deep
work, reuses one exact catalog-scoped inventory, and defines timeout and
partial-report behavior. A deep run keeps no persistent scan state.

## CLI contract

1. `effigy doctor` runs only the structural tier. It never executes repository
   `health` and never performs a content-scan tree walk.
2. `effigy doctor --deep` runs structural checks, enabled content scans, and
   the selected scope's `health` task.
3. `--catalog <alias>` and `--all-catalogs` are deep-only and mutually
   exclusive.
4. `doctor <task>` explanation mode retains existing behavior and rejects
   deep, catalog, and fan-out combinations before work begins.
5. `--fix` retains its current structural repair boundary. Deep mode creates
   no new mutation permission.

## Catalog scope contract

1. Scope comes only from the composed manifest's effective catalog membership.
2. Root scope prunes all effective member roots.
3. Cwd member selection or `--catalog` touches only that member.
4. `--all-catalogs` is the only implicit root-plus-members fan-out.
5. Declared external members follow the same rules.
6. A selected scope's inventory, findings, and `health` execution cannot read
   or mutate a sibling scope.

## Health precondition contract

1. Before deep doctor runs a selected scope's `health` task, it checks one
   rule: when the scope manifest declares a non-`direct`
   `[package_manager].js` and its `package.json` has non-empty `dependencies`,
   `devDependencies`, or `peerDependencies`, a `node_modules` directory in
   the scope or any parent up to the root of the same git repository satisfies
   the precondition. The repository root is the nearest ancestor containing a
   `.git` entry, so a linked worktree or nested repository has its own root
   and the search never rises above it. A `node_modules` that is a file, or a
   link to a missing target, does not count.
2. When no `node_modules` directory is found, the scope emits a
   `health.task.bootstrap` error naming the repo's own dependency task (the
   one `[bootstrap].setup` selects) and `effigy bootstrap --path <route>`, and
   does not run that scope's `health` task. Bootstrap has no installer of its
   own since v0.15 (Q-009). The finding keeps its name, severity, non-fixable
   JSON shape and non-zero exit behaviour, with reason
   `missing-local-install`.
3. The guard does not copy package-manager resolution: it ignores lockfiles,
   workspace membership, linker and install strategies, symlink targets,
   package metadata, and partial or mismatched installs. Those cases run
   `health` and surface the package manager's own error. The reasons
   `missing-local-lock` and `ancestor-lock-without-workspace-membership` can no
   longer appear.
4. A scope whose `package.json` declares no dependencies and a catalog without
   a declared JS package manager keep running `health` unchanged.

## Budget contract

1. Fast mode defaults to 10,000 milliseconds overall. Deep mode defaults to
   120,000 milliseconds overall.
2. `EFFIGY_DOCTOR_TIMEOUT_MS` replaces that default. `0` means unbounded and
   must be visible in the report.
3. One monotonic deadline is propagated through checks, per-file work, and
   health execution. A phase cannot reset it. Container work a health probe
   performs keeps the same absolute deadline: uncached service discovery
   shares the remaining budget, and a spawned capture is supervised against
   the original deadline instead of a fresh one measured after spawn.
4. Budget exhaustion returns non-zero, marks the report incomplete, identifies
   the phase, preserves completed evidence, and gives a useful retry action.
5. A timed-out health task has its owned process tree terminated and reaped.
   No health side effect may continue after doctor exits.
6. Deep mode starts the `health` task beside the content scans, under the
   same deadline. If a scan runs out of budget, a health task that
   completed keeps its findings and reports `complete`; one the deadline cut
   off reports `budget-exhausted`. A health task that never started, or a scan
   that fails for a reason other than the budget, leaves the state as the
   checks above describe. Neither task outlasts the shared deadline.

## Inventory contract

1. Deep mode runs each enabled content scanner through the same code as its
   standalone scan command, so it performs one content walk per enabled scanner
   per selected scope: one with the default configuration, where only
   `god-files` is enabled.
2. Doctor adds only its deadline, the pruned child scopes, a non-UTF-8 file
   read as empty text instead of refused, and one gitignore posture for the
   enabled scanners (honoured only when every enabled scanner honours it).
3. The findings and their ordering are the standalone scan commands'.
4. Deep mode keeps no persistent scan cache. It writes no per-file facts under
   the workspace, runs no Git identity subprocess, and re-reads the selected
   scope's files on every run.
5. Interrupted work leaves no scan state behind and publishes nothing.

## Report contract

Human and JSON reports expose:

- mode, selected scopes, configured budget, elapsed time, and completeness;
- per-check `complete`, `skipped`, or `budget-exhausted` state;
- per-check duration;
- timeout phase and next steps when incomplete.

JSON changes are additive unless the existing schema contract requires an
explicit version bump. The v0.16 report removed the `run.cache` counters and
the `cached` check state; no other field moved. A spinner may improve
interactive feedback but cannot carry evidence absent from the terminal
report.

## Compatibility and migration

Moving content scans and repository `health` out of default doctor is a
documented behavior change. Release notes and doctor help must point consumers
needing the old breadth to `effigy doctor --deep`.

Standalone scan commands, scan thresholds, finding semantics, catalog aliases,
task resolution, health task execution semantics, and current JSON fields stay
compatible unless this contract explicitly adds data.

v0.16 removed the persistent deep-scan cache and its `--refresh` flag. `effigy
doctor --refresh` is now an unknown option, and a deep run always reads the
selected scope. Existing `.effigy/doctor/cache/` directories are inert; Effigy
ignores them and does not delete them, so an operator may remove one by hand.

## Required proof

- A synthetic large repository proves default doctor performs no content walk
  and never invokes a health sentinel within the 10-second default budget.
- A deep run proves all enabled scanners retain standalone-equivalent
  findings, and proves the run creates no scan state under the workspace.
- One selected catalog does not touch sibling files or health; explicit
  all-catalog fan-out visits each declared scope once.
- Deadline expiry during inventory and health produces partial evidence,
  non-zero exit, and no surviving child process.
- A fresh worktree with no install reports the missing bootstrap and never
  invokes its health sentinel; after a local `node_modules` directory appears
  the same scope runs health. A nested repository inside an installed parent,
  even with a parent `node_modules`, is reported as a gap because the search
  stops at its own repository root; an installed workspace member sharing a
  parent `node_modules` within the same repository runs health. A
  `node_modules` file or dangling link does not satisfy the guard, a
  dependency-free project and a non-JS catalog keep running health, and a
  scope-local install satisfies it.
- Explain mode, structural `--fix`, text output, and JSON consumers retain
  their defined behavior.

## Drift triggers

Revisit this contract when doctor tier membership, catalog selection, timeout
defaults, scan observation semantics, process-tree cancellation, or doctor JSON
completeness fields change.
