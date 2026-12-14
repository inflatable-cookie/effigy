# 020 - Remote Bundle Sources: Git And OCI Delivery Contract

Owner: Platform
Created: 2026-05-10

## Purpose

Effigy needs one bundle-source contract that replaces the accidental
`base`/`base_path` split with one extensible source model. That model must
cover local directories, git repositories, and OCI-delivered bundle sources
without changing the downstream bundle materialization boundary.

This contract sits above manifest parsing and cache/update policy and below the
later CLI/help/docs surface for `bundle inspect` and `bundle sync`.

## Scope

This contract owns:

- the unified `[bundle].base` configuration surface
- removal of `[bundle].base_path`
- the typed source taxonomy for path, git, and OCI bundle origins
- the canonical materialization boundary each source must produce
- cache-key identity and stale/update detection rules for git and OCI sources
- the bounded first-round `bundle sync` and `bundle inspect` source metadata
  expectations
- pinned extra sources (`[sources.<name>]`), the bootstrap replacement for
  `[bootstrap].children`

This contract does not own:

- pushing local bundle edits back to remote sources
- machine-global background polling
- bundle publishing workflows
- deployment provider delivery
- shell completion, release, or runtime task-status surfaces

## Unified Bundle Source Surface

The first-round surface is:

```toml
[bundle]
base = { type = "path", dir = "bundles/acme" }

[bundle]
base = { type = "git", url = "git@github.com:acme/effigy-bundle.git", ref = "main" }

[bundle]
base = { type = "oci", url = "ghcr.io/acme/effigy-bundle:v1.2.3" }
```

The legacy `name` field is removed in this lane.

## `base_path` Removal

`[bundle].base_path` is removed in this lane.

If it is present, manifest loading must fail with a direct migration error:

> `[bundle].base_path` has been removed. Use `base = { type = "path", dir = "..." }` instead.`

No silent upgrade or fallback is allowed.

## Typed Source Model

The internal source boundary is one typed enum:

- `path`
- `git`
- `oci`

All three source types must resolve into one shared materialized source result.

## Materialization Boundary

Every bundle source must produce one shared resolved result:

```rust
struct ResolvedBundleSource {
    source_type: BundleSourceType,
    local_path: PathBuf,
    version_hint: Option<String>,
    stale: bool,
}
```

Rules:

- `local_path` is an absolute local directory Effigy can read as a bundle root
- downstream bundle loading consumes `local_path` exactly once, regardless of
  source origin
- `version_hint` carries the selected Git revision, OCI digest or source-byte digest
- `stale` means the declaration changed or another explicit sync recorded different
  source bytes; it is never based on a remote probe during a read

## Checkout pins and preparation

`<checkout>/.effigy/sources.lock.json` selects immutable directories under
`.effigy/cache/sources/<run-id>/`. Each pin records its declaration, source-byte
SHA-256, optional Git revision or OCI digest, and checkout-relative object path.
The same lock holds the bundle (`bundle`) and declared catalog sources
(`catalog:<name>`). Catalog sources use the same typed source grammar:

```toml
[catalog.sources.team]
type = "git"
url = "git@github.com:example/services.git"
ref = "main"
```

`resolve_catalog_source` exposes these pinned directories to the catalog
resolver. Service lookup precedence belongs to the catalog owner (Q-005).

**Ruling (Tom, 2026-10-23):** "I shouldn't need to do that - effigy needs to
handle this stuff gracefully." Stale sources update themselves on the Prepare
paths (`dev`, `bootstrap`, `container up`), not on a manual `bundle sync`, with
pinned sources never moving and a `manual` opt-out. It replaces the earlier rule
that only `effigy bundle sync` moved selected bytes.

### Who updates selected bytes

- `effigy bundle sync` stays as the explicit command: it re-acquires every
  declared source, including path sources.
- Ordinary task runs and Prepare paths update stale sources once at command
  start, before composing the manifest. A later Prepare in the same process
  only fills a missing pin, so resolved text keeps its selected bytes.
- Task listing and planning acquire missing pins without moving usable ones.
  Managed (`mode = "tui"`) task-local `status`, `logs` and `stop` inspect or
  stop the existing session without acquiring. A task whose first argument
  happens to be those words still acquires.

Every acquisition is bounded to 120 seconds and non-interactive
(`GIT_TERMINAL_PROMPT=0`, and an SSH command with `BatchMode=yes` when the
operator has not set `GIT_SSH_COMMAND`), so an unreachable or credential-asking
remote fails the task instead of holding it. A failed acquisition removes the
half checkout it created, so a later run does not read it as silent drift.

A Prepare path resolves each declared source against its pin:

1. No usable pin for the declaration: acquire it.
2. The declaration changed (url, ref or path differs from the pin): re-acquire
   it, with no TTL. A pinned `[sources.<name>]` `rev` is a committed input, not
   a checkout pin, and never moves automatically.
3. A path source whose directory content digest differs from the pin:
   re-snapshot it. That is local and cheap, and the walk skips `target/`,
   `node_modules/` and `.git/`, so build output is never source state.
4. A floating Git source (`ref` absent, or a branch or tag): one bounded
   `git ls-remote` of that ref, at most once per checkout per 10 minutes. The
   check is recorded in `.effigy/sources.update.json` beside the lock and is
   bounded to 5 seconds, so a slow network keeps the pin rather than holding
   `dev` or `container up`. If upstream moved, the new revision is acquired.
5. Pinned sources never move: a full commit id in `ref` (40 or 64 hex
   characters), an OCI digest, or a tag still at the pinned commit. An OCI tag
   is pinned by the digest it resolved to, so changing its upstream bytes means
   changing the tag or running `effigy bundle sync`.
6. Opt out per source with `[bundle] update = "manual"`, or
   `update = "manual"` inside one `[catalog.sources.<name>]` table. That
   restores strict reproducibility: only `effigy bundle sync` moves the pin.
   The default is `auto`.

Success prints one line per refreshed source,
`bundle updated <old-short> → <new-short> (<reason>)` (and the same for
`catalog:<name>`), and adds it to the JSON envelope's `notes`. The command then
continues with the newly selected bytes.

A failed attempt (offline, authentication, validation) keeps the current pins
and warns once with the reason; it never fails the command by itself. The one
hard error is a changed declaration with no usable pin for it, which fails with
the acquisition error. Prior bytes are preserved, no cache is deleted, and one
checkout lock still selects every source.

`--plan`, inventory, help, version, completion, config views, status, doctor,
bundle inspection and Observe graph paths never refresh a pin, run a remote
check, or register Git excludes. `--plan`, `--help` and `effigy tasks` still
apply rule 1: a pin this checkout does not hold yet is acquired, so the first
command an agent runs in a fresh worktree works. Managed (`mode = "tui"`)
task-local `status`, `logs` and `stop` never apply rule 1. A task whose first
argument happens to be those words still acquires. When a declaration has changed, the
read notice names the locked revision and says that the next `effigy dev` or
`effigy container up` will update it. Static help and version
remain available while source preparation is unavailable.

Preparation runs as a kernel Prepare operation under the declaring checkout's
`Gate(Store bundles)` and `.effigy/state/kernel.db`, with a persisted checkout
identity. It never journals source acquisition in the machine store.
Gate admission and source acquisition share a 120-second deadline. Git and ORAS
run through `Custody::spawn_source`, with journalled intent and a registered
sentinel. Source command output is consumed only after both captured streams reach
EOF within the original command deadline; incomplete or truncated capture fails
the acquisition or check. Failure and cancellation settle through the kernel. Guests consume
materialized pins. When a floating-Git remote-check TTL expires, a guest keeps
its valid materialized pin without probing the remote. An explicit `bundle sync`,
a missing or unimported pin, or a pin behind its declaration or path content
refuses and tells the operator to exit the container and run
`effigy bundle sync` on the host.

## Pinned extra sources

`[sources.<name>]` declares one extra checkout beside the project, usually for
content that is not a published package (a manuscript, an artwork tree, a client
content repository):

```toml
[sources.book]
git = "git@github.com:contact-patch/book.git"
rev = "<commit>"           # or rev_file = "book.rev"; exactly one
path = "../book"           # relative to the manifest, so siblings are normal
```

- The pin is committed in the manifest. `rev` or `rev_file` must supply exactly
  one commit; declaring both or neither is a manifest error.
- Bootstrap, the first `dev` and any task run acquire only a missing checkout:
  clone, then check out exactly the pin. The clone is bounded to 120 seconds and
  never prompts, and a task run leaves a source it already has alone without
  inspecting it.
- A missing checkout is cloned into a hidden `.effigy-source.<name>.<pid>.<n>`
  staging directory beside its destination and published with one rename, so a
  declared path that exists is a complete checkout. Two fresh linked worktrees
  whose manifests resolve one declared destination therefore both acquire it:
  the run that publishes first owns it, and the run that arrives second adopts
  the published checkout only when the inspection below finds it clean, at the
  pin and from the pinned remote. A published checkout at another revision fails
  that run with the mismatch instead of being used. Staging bytes are removed on
  every failed acquisition; nothing reads, republishes or reclaims them later,
  and there is no lock or shared cache keeping two runs apart.
- An existing checkout is verified against the remote on the Prepare paths. A
  different HEAD or local changes are reported as drift and left untouched.
  Nothing resets, fetches
  forward or cleans a developer's working copy, and nothing advances a pin
  silently. Moving a pin means editing `rev` or `rev_file`.
- `effigy doctor` reports drift in its `sources.pinned-drift` check. Drift is
  never repaired automatically.
- These are working copies, not cache objects, so they add no entry to
  `.effigy/sources.lock.json`. There is exactly one lock, and it stays the lock
  for cache-backed bundle and catalog sources. No second lock file is allowed.
- A source is usable outside bootstrap. `[systems.*.mounts]` and repo tasks can
  reference the same path.

## Acquisition and publication

Git defaults to `main`, accepts a branch, tag or revision, and fetches/checks out
only in a new generation. It never edits a previously selected checkout. OCI
resolves a digest during sync and pulls that immutable digest, avoiding a tag
changing between inspection and pull. Path sources are snapshotted by sync too.

Snapshots retain executable file modes, reject symlinks and special files, and
are bounded to depth 32, 65,536 entries, 32 MiB per file and 256 MiB per source.
A snapshot and the path-source digest that decides a re-snapshot walk the same
entries and skip the same ones: `target/` and `node_modules/` directories
anywhere, and `.git/`, `.effigy/` and `.effigy-bundle-source.*` at the source
root. Source directories and the checkout lock remain readable by workspace
users; host kernel state stays private and outside workspace mounts.

All requested source snapshots and the effective bundle manifest are validated
before one kernel `atomic_replace` publishes the checkout lock. Acquisition or
validation failure preserves the prior selected bytes, and the failed
replacement's bytes are never pinned. Git exclude registration occurs only in
Prepare and Mutate paths, never during manifest composition.

After the lock is published, a successful Prepare removes every generation
under `.effigy/cache/sources/` that the lock does not reference and that no live
invocation holds, and reports `pruned N source generations nothing pins` once.
Every generation the lock selects is kept, so repeated syncs no longer
accumulate copies of each source.

A command selects its sources once, at its start, before any task, command or
Rhai text resolves. Everything it renders (task and step commands, Rhai step
paths, managed run commands) names the generation that selection published, and
nothing later in the same invocation moves it. A step that runs `effigy bundle
sync` or `container up` publishes a generation for the next command; it does
not rewrite the paths this one already rendered. Source paths are not relocated
after they are resolved.

Holds keep those bytes on disk. A command that resolves sources writes one
symlink per object its lock selects into `.effigy/cache/source-holds/<pid>.<n>`,
after its start-of-command refresh and before anything resolves, and removes
them when it exits. A managed run's supervisor writes its own holds before it is
admitted, because it outlives its client. A prune skips every generation a
live holder names. A link whose pid is gone is stale, and the next prune removes
it; a reused pid only keeps bytes longer. No hold is written inside a workspace
container, because a container pid means nothing to the host.

A read emits at most one `<source> behind: locked <rev>, declaration changed;
the next `effigy dev` or `effigy container up` will update` notice per process
when a declaration no longer matches its pin. Reads perform no network request
and never change the selection. There is no machine-wide known-version hint: the
only read-path notice is the declaration change, and only the start-of-command
check learns that a floating source moved. A missing or unreadable update record
grants no TTL: the next Prepare checks again.

## v0.14.1 import

Before fetching anything for an existing checkout, Prepare snapshots the bytes
currently used by its path source or its existing Git/OCI cache and records the
pins. If the subsequent sync fails, those imported bytes remain selected. Reads
before this first Prepare use the existing bytes without changing them.
A missing-pin read that only imports legacy bytes uses the checkout Prepare run,
gates and atomic pin publication without starting a sentinel: it launches no
child. Any fetch or remote check still requires full sentinel custody. If a
planned legacy directory disappears before import, the read refuses rather than
falling through to an unplanned fetch. Deadline and cancellation checks still
apply to the local snapshot and publication.

The old Git URL/ref and OCI registry/name/version cache layouts are import inputs
only; their refresh writer and cache lock are removed.

`EFFIGY_GIT_BUNDLE_REMOTE_CHECK_TTL_SECS` no longer controls source selection:
the 10-minute floating-source window is fixed, and setting the variable is
ignored without a warning.

## Inspection and synchronization

`bundle inspect` retains its v1 source type, materialized path, version hint and
stale fields, and includes `compatibility_fallback` when the active pin is on an
automatic compatibility-fallback tag. `bundle sync` retains its v1 result fields
and adds a `sources` map covering the bundle and catalog pins (and `notes` when
update or fallback notes were emitted). A catalog-only declaration can sync too.
Local path sources now report `applicable = true` because sync snapshots them.
When a declaration changes while its old pin is kept, inspection reports the
pinned source and marks it stale until sync selects the new declaration.

Bundle descriptor input names must not be dotted prefixes of one another. The
`bundle.defaults` path must be relative and stay within the bundle directory,
including when it resolves through a symlink.

## Bundle Effigy version compatibility and tag fallback

A bundle may declare optional SemVer bounds (`minimum_effigy_version` and
`maximum_effigy_version`) under `[bundle]` in `bundle.toml` and/or under
`[manifest]` in its defaults template. Bounds are validated strictly on load
(`X.Y.Z`, with `minimum_effigy_version <= maximum_effigy_version`) and compared
against the running Effigy binary's `major.minor.patch` core (ignoring
pre-release and `+local.<sha>` build metadata).

- **Floating Git branch (`ref` absent, `HEAD`, `refs/heads/...`, or a remote
  branch):** when `ref` is absent or `HEAD`, Effigy resolves and monitors the
  remote repository's actual default branch (`HEAD`) rather than assuming
  `main`. When the fetched branch tip fails the bundle's compatibility bounds,
  Prepare inspects remote tags via one bounded `git ls-remote --tags`, sorts
  them newest-first (SemVer descending, then non-SemVer descending), skips tags
  at the incompatible tip commit, and probes at most 12 candidates to select
  the newest compatible tag. The selected pin records
  `SourceCompatibilityFallback` (`selected_tag`, `skipped_ref`,
  `skipped_revision`, `required_effigy`, `running_effigy`, `kind`), reuses the
  10-minute `REMOTE_CHECK_TTL` cache while on the same Effigy version, re-probes
  bounded tag candidates after the TTL expires (picking up newly published
  compatible tags even if the skipped branch tip did not move), and surfaces a
  clear notice in `UPDATE_NOTES`, `bundle inspect`, and `effigy doctor`
  (`sources.bundle-compatibility`) tailored to whether the running version is
  below `minimum_effigy_version` or above `maximum_effigy_version`. Upgrading
  Effigy immediately re-evaluates the floating branch without waiting for the
  TTL.
- **Explicit commit `rev` (`rev = "<sha>"` or a full SHA in `ref`) or explicit
  tag pin:** never falls back silently; refuses with a human-readable
  version-mismatch error naming the required and running Effigy versions before
  parsing bundle defaults. Declaring both `ref` and `rev` is rejected.
- **No compatible tag found (or consumer `effigy.toml` `[manifest].minimum_effigy_version`
  not satisfied, including `+local.` builds):** refuses with a clear
  version-mismatch error tailored to the mismatch direction before parsing
  bundle defaults.

## Drift Triggers

Update this contract when any of these change:

- `[bundle].base` grammar
- `base_path` removal behavior or error wording
- supported source-type set
- shared `ResolvedBundleSource` fields
- git or OCI cache-key layout
- stale/update detection ownership: which paths update a pin, the 10-minute
  floating-source window, the 5-second remote-check bound, the
  `sources.update.json` record, the `update = "auto" | "manual"` policy and the
  `bundle updated …` wording
- `[sources.<name>]` grammar, pin identity, the declared-path resolution and
  the publication of a missing checkout (staging name, the rename, and when a
  concurrent run's checkout is adopted or reported)
- source generation layout under `.effigy/cache/sources/`, the hold links under
  `.effigy/cache/source-holds/`, and which generations a Prepare prunes
- `bundle inspect` or `bundle sync` minimum source metadata
