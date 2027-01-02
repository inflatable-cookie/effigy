# Local Dependency Linking Architecture

Contracts: [`034`](../contracts/034-local-dependency-linking-contract.md),
[`040`](../contracts/040-bun-committed-dependency-pinning-contract.md)

## Purpose

Effigy needs one package-manager-aware dependency domain with two explicit
local-checkout modes:

- temporary links are machine-local overlays and never edit committed
  dependency manifests
- committed Bun pins author consumer overrides inherited by CI and teammates

The modes share package inventory but not mutation semantics or desired state.

The shipped link surface is:

```text
effigy deps
effigy deps status [cargo|bun]
effigy deps link <cargo|bun> <LIBRARY_PATH> [--dry-run]
effigy deps unlink <cargo|bun> <LIBRARY_PATH> [--dry-run]
```

`deps` is the domain. `link` and `unlink` describe the common state transition.
`cargo` and `bun` select the package manager and therefore the physical
mechanism.

The accepted committed-pin surface is:

```text
effigy deps pin bun <LIBRARY_PATH> [--dry-run]
effigy deps unpin bun <LIBRARY_PATH> [--dry-run]
```

[Contract 040](../contracts/040-bun-committed-dependency-pinning-contract.md) owns committed Bun pins. The command and JSON contracts are implemented.

## System Inventory

| Surface | Authority |
| --- | --- |
| Consumer manifests | Committed dependency intent: Cargo git/tag sources, Bun package versions, and explicit Bun pin overrides |
| Consumer lockfiles | Committed resolved baseline; never the desired-state store for local links |
| Library manifests | Package/crate names, workspace membership, package roots, and peer declarations |
| `.effigy/local/dependency-links.json` | Repo-local desired link state, ignored by git |
| `~/.effigy/deps/bun-registrations.json` | Machine-local claims for Effigy-managed Bun registrations while a link is in flight |
| `.cargo/config.toml` | Cargo's repo-local physical patch mechanism, ignored by git |
| Bun global link registry | Bun's machine-global registration, used only while a link is being made |
| Consumer `node_modules` symlinks | Bun's ephemeral physical link mechanism |
| Consumer root `package.json` `overrides` | Committed Bun pin desired state |
| `effigy deps` | Shared inventory plus mode-specific planning, mutation, verification, status, and JSON reporting |
| `effigy doctor` | Independent hygiene and drift observer |

## Authority Map

- Effigy owns desired link state, managed markers, operation plans, verification,
  and actionable findings.
- Cargo owns dependency resolution through config-level `[patch]` tables.
- Bun owns package registration and save-less consumer symlinks.
- Library repositories own their crate/package inventories.
- Consumer repositories own committed manifests and lockfiles. Effigy may edit
  only the root consumer `package.json` through explicit pin/unpin commands.
- Portfolio strategy documents provide adoption rationale and proof targets;
  Effigy's contract owns the shipped command behavior.

Effigy must not treat a local link as a manifest migration or implicit pin.
Migration from path dependencies to tagged or published dependencies remains
separate future work.

## Shared Operation Pipeline

Every manager follows the same observable pipeline:

1. resolve the consumer and canonical library path
2. inventory library packages
3. inventory the consumer dependency graph
4. match the full direct-and-transitive library closure
5. detect preconditions and conflicts
6. produce a deterministic plan
7. apply manager-specific changes unless `--dry-run` (Cargo writes its ledger
   record before the patch, marked pending until verification)
8. verify actual resolution
9. persist desired state
10. report per-package before/after state

No-match, already-linked, and already-unlinked outcomes are reports, not
opportunities to write partial state.

## Desired State

The repo-local ledger records enough information to detect drift without
re-running a mutating operation. Effigy ensures the repo's `.effigy/` local
state is ignored and reports any ignore-file change.

- schema version
- package manager
- canonical library path
- affected consumer workspace roots
- matched package names and local package roots
- expected committed source identity
- manager mechanism
- ownership metadata needed for safe unlink

The ledger is desired state, not proof of current resolution. Status and doctor
compare it with `.cargo/config.toml`, Cargo resolution, Bun registrations, and
consumer symlinks.

Bun also needs a locked, atomic machine-local index at
`~/.effigy/deps/bun-registrations.json`. It records the canonical package path,
whether Effigy created the registration, the consumer/link identities that still
desire it, and the checkout boundary that owned the consumer when the claim was
written. Repo-local state alone cannot safely decide whether a global
registration is shared, and a deleted checkout can no longer show its own
boundaries.

Registrations are transient. `bun link` registers a package so the consumer's
save-less `bun link` can resolve it; the owner retires that registration when
the consumer symlink exists and the ledger records the desired link. Keeping it
between commands is what left registrations pointing at deleted worktrees.

## Cargo Adapter

Cargo links use one config at the git/repo root. Canonical absolute paths make
the same patch visible to nested workspaces without per-workspace relative-path
ambiguity.

The adapter:

- inventories real Cargo workspaces through `cargo metadata`
- also finds workspace-less multi-crate layouts
- treats explicit workspace roots as boundaries, skips archived reference
  trees and orphaned descendant manifests, and uses locked metadata for
  planning/status so observation cannot rewrite locks
- observes committed resolution from outside the consumer config search tree
  when a compatible legacy patch makes the normal locked query stale
- matches library crates present in the consumer graph and groups them by exact
  declared git source URL
- accepts path-resolved crates during re-link only when the validated ledger
  and exact owned patch block prove the same package, consumer root, local
  crate path, and committed Git source
- patches the full matching closure inside Effigy-managed marker blocks
- adopts or directly removes a compatible pre-Effigy patch only when its table
  contains no unrelated crates and every path matches the requested checkout
- checks every exact planned before-state before the first write, writes the
  pending ledger record first, then applies the lockfile baseline, config and
  ignore files atomically, and clears the pending marker after verification
- preserves unrelated and hand-managed Cargo config and restores its exact
  bytes when the managed block is removed
- refuses tracked config files, mixed legacy tables, and mismatched collisions
- refuses first-link mutation when an affected tracked `Cargo.lock` is dirty;
  later links allow only drift owned by already-active package closures
- verifies every workspace/crate pair with Cargo metadata and tree evidence
  before persisting desired state
- scopes post-plan verification and observation to persisted consumer roots so
  the repo-root patch does not touch unrelated nested workspace locks
- rolls back only exact config/ignore content applied by the failed operation;
  lockfiles are never restored destructively
- records the committed Git blob of every affected tracked lockfile in
  `.effigy/local/cargo-lock-baselines.json` as part of the link transaction, so
  a failed link rolls the record back with its other changes
- removes only the selected managed block on unlink (including a record whose
  patch was never written), re-runs Cargo resolution, and proves exact Git
  sources plus clean or remaining-link-only lock state; records written by
  older versions still unlink
- reports a Cargo record with no patch or an unverified or unchecked patch as
  an unfinished link whose next action is `unlink`
- on unlink, restores a tracked lockfile from that record only while the record
  still matches `HEAD` and the current content differs from it solely in
  packages the unlinked link owned; another active link, an unrelated edit, or
  a moved `HEAD` leaves the file and the record for review

Cargo may rewrite lockfiles while a patch is active. That is expected local
state and must be surfaced as do-not-commit state.

### Lock-State Classification

The kernel for "is this lockfile dirty" is one classifier shared by link, unlink
and status (contract `034`):

- `clean`: byte-identical to the tracked baseline
- `active-links`: differs only in packages owned by active links
- `committed-transition`: outside the owned packages, every package name,
  entry count and source identity is unchanged and only version, checksum or a
  package's own dependency list moved — a committed release-pin advance or an
  operator dependency update, reported and never reverted
- `unexpected-drift`: anything else, including a split version, a package that
  moved to a path source, a changed repository URL, or a parked
  `[[patch.unused]]` entry

Unlink accepts a committed transition because it belongs to the consumer's
dependency history, not to Effigy's link. Link-time and re-link validation stay
strict, so a dirty lockfile still refuses a link it cannot attribute to an
existing link.

## Bun Adapter

Bun links use explicit `--no-save` on every `bun link`/`bun unlink` process;
the package manager's version-dependent save default is never trusted and
`--save` is forbidden.

The adapter:

- inventories root and workspace packages from library manifests
- matches the full package closure present in the consumer dependency tree
- registers each matched local package with Bun
- links every matched package into the consumer through one explicit
  full-closure invocation without manifest or lockfile changes
- removes consumer links through exact symlink target checks because Bun's
  `unlink` command unregisters the current package rather than accepting
  consumer package names
- invokes `bun unlink --no-save` only for a provably unshared Effigy-owned
  global registration
- records enough ownership to avoid unregistering another consumer's or a
  hand-created global registration
- verifies consumer symlinks resolve to the requested library paths
- detects missing links after `bun install`
- checks for duplicated framework peers such as Svelte across symlinked raw
  source packages

Bun symlinks are ephemeral. Re-running the same link operation repairs drift.
Complete loss of the desired symlink closure is repairable drift; a mixed
local/registry closure is a correctness error.

## Committed Bun Pin Adapter

Committed pins use only the root consumer `package.json` `overrides` object.
They do not use the local-link ledger, Bun registration index, global registry,
or consumer symlink mutation.

The adapter:

- reuses library inventory and read-only consumer graph inspection
- selects the full direct-and-transitive library package closure by name
- writes relative `file:` values from the consumer manifest to canonical local
  package roots; absolute paths are forbidden
- warns when the relative path escapes the consumer because other machines
  need the same checkout topology
- preserves unrelated overrides, manifest ordering, indentation, and newline
  posture
- refuses the complete operation on one conflicting override, invalid manifest
  shape, concurrent manifest change, or active overlapping Effigy link
- applies one atomic manifest replacement and proves Bun lockfiles unchanged
- removes only exact package/path matches during explicit unpin
- leaves install and lockfile review to the operator

Pin state is deliberately visible to Git. It needs no hidden ownership ledger:
pin never overwrites a conflict, and unpin removes only values that canonically
resolve to the named library package roots.

Link planning must recognize an overlapping committed pin and decline link
mutation. Pin planning must recognize overlapping Effigy-managed links and
require unlink first. Neither mode silently converts into the other.

## Ownership Boundary

The target implementation should use a focused dependency domain owner shared
by the command and doctor surfaces. CLI parsing/help stays in `effigy-cli`;
command dispatch and rendering stay in the normal built-in/runner shell;
dependency inventory, plans, state, manifest authoring, and manager verification
stay below that shell. `effigy-doctor` consumes read-only inspection rather
than duplicating manager parsing.

Dependency-direction review selected a focused `effigy-deps` crate. It remains
below CLI, doctor, and runner shells so both command and health surfaces can
consume one model without circular ownership.

## Expansion Boundary

The `deps` namespace leaves room for dependency inspection, health, and
explicit mutation commands. Shipped status/link/unlink behavior stays governed
by contract `034`; accepted Bun pin/unpin behavior stays governed by contract
`040`. Neither contract permits passthrough wrappers for arbitrary Cargo or
Bun commands.
