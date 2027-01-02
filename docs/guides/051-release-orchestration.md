# 051 - Release Workflow

Use this guide when you want Effigy to own release readiness, preparation,
execution preflight, install verification, and release-note extraction from a
repo-local `[release]` contract.

This is the canonical guide for the shipped `effigy release` surface.

Use:
- this guide for the release workflow and `[release]` config
- [`049-ci-binary-distribution-and-release-protocol.md`](049-ci-binary-distribution-and-release-protocol.md)
  for maintainer policy and binary channel rules
- [`062-distribution-system-guide.md`](062-distribution-system-guide.md) for
  the retired distribution surface, its repo tasks and what replaced it
- [`052-changelog-workflows-and-northstar-profile.md`](052-changelog-workflows-and-northstar-profile.md)
  for changelog-specific work

## Start Here

Use this guide when a repo is ready to put release work behind one built-in
surface instead of a growing set of shell steps.

If you only need the shortest operator path, use:

- `--plan`
- `status --check-gates`
- `run --to certify`
- `run`
- `resume <run>`
- `settle <run>`
- `approve <run>`
- `decide <run> --published|--not-published`
- `receipt <run>`

If you are approaching the release flow for the first time, start with:

```sh
effigy release --plan
effigy release status --check-gates
effigy release run --to certify
effigy release receipt
```

Use the commands by intent:

- `--plan` for the whole pipeline with no mutation: every identity's next
  version, the files to change, gates by stage, artifacts, targets and
  approval checkpoints
- `status --check-gates` for current readiness plus the configured gate verdict, reported independently of the optional next-version proposal
- `run --to <stage>` to stop after a named stage boundary, for example
  `--to certify` to prepare and certify without publishing
- `run` for the whole pipeline: validate, gates, prepare, certify, publish,
  verify and closeout, with a checkpoint after every stage
- `resume <run>` to continue an interrupted Run from its last checkpoint,
  including a Run whose gate found no evidence yet; it takes no `--to`
  bound and defaults to `closeout`, so it is an unrestricted continuation,
  not a certify-only recovery (see §5)
- `settle <run>` to settle an interrupted invocation without executing another stage; inspect its receipt before deciding whether to resume
- `approve <run>` to pass an approval checkpoint
- `decide <run> --published|--not-published` to record an unknown `task` target
  outcome that has no `check` task to reconcile it
- `receipt <run>` to print what the Run recorded: candidate, digests,
  destinations and verification results
- `release gates` when you want the same local release-gate verdict CI should
  reach before you mutate anything

## 1a) Breaking Command Moves In Release Notes

When a breaking release re-homes existing commands, keep the migration note
short and explicit. Do not make operators infer the new home from a broad CLI
cleanup summary.

Good shape:

- say which old command is gone
- show the exact replacement command
- group related moves into one short section instead of scattering them across
  multiple bullets

For the current helper-command cleanup, the release-note section should read
roughly like this:

- `effigy unlock` and `effigy cache ...` were removed (v0.15 task engine):
  task locks are run gates that release themselves, and the task cache is gone
- `effigy completion ...` -> `effigy config completion ...`
- `effigy catalogs` removed; use `effigy tasks`

## 1) Core Commands

Contract
[054](../knowledge/contracts/054-release-platform-contract.md) §3 makes a
release one durable Run through fixed stages:

```
validate → [pre-gates] → prepare → certify → publish → verify → closeout
```

Every stage boundary is a checkpoint in Effigy-owned state, so an interrupted
release resumes from where it stopped with the same source commit, versions
and artifact digests. It never restarts silently.

Current built-in release commands:

- `effigy release status`
  - inspect version-file state, changelog validity, suggested bump, optional
    gate results, and the active or last Run's stage and status
- `effigy release gates`
  - run configured release gates as a standalone fail-fast timed check
- `effigy release --plan`
  - the whole pipeline with no mutation: identities with their current and next
    versions, files to change, gates by stage, artifacts, targets and approval
    checkpoints; accepts `--version <SEMVER>` for a single `semver` identity
    and `--identity <name>` to scope the release (section 4a), as `status` and
    `run` do
- `effigy release run [--to <stage>] [--version <SEMVER>]`
  - start a release Run, or continue the active one, up to `--to` (default
    `closeout`). `validate` checks a clean tree, the changelog, the version
    sources and that no tag already exists; `pre-gates` runs `stage = "pre"`
    gates; `prepare` writes each identity's version, syncs lockfiles, renders
    the changelog notes and commits; `certify` runs `stage = "certify"` gates
    and artifact tasks, copying each artifact into the Run's candidate
    directory and recording its sha256; `publish` handles each target in
    declared order, pushing one annotated tag per identity and running each
    `task` target's publish task with the certified candidate; `verify` runs
    each target's `verify` task; `closeout` pushes the release commit if no
    target did and writes the receipt
- `effigy release resume <run>`
  - continue an interrupted Run from its last checkpoint. An interrupted tag
    push is reconciled by looking the tag up on the remote first, and an
    interrupted `task` target by running its `check` task; a release never
    re-publishes something it cannot prove was absent. A failed gate is
    re-run by a resume too, and the gates already recorded as passed are not
- `effigy release approve <run>`
  - pass an approval checkpoint (`approve = ["publish"]` in `[release]`) and
    continue. The approval records who approved and when
- `effigy release decide <run> --published|--not-published`
  - record the operator's ruling on a `task` target whose publish outcome is
    unknown and which declares no `check` task, then continue. The decision
    records who decided and when
- `effigy release receipt [<run>] [--json]`
  - print the receipt: inputs, checkpoints, gate results, artifact digests,
    approvals, decisions, destination IDs and verification results. This is the
    authoritative view of the last durable release Run. The receipt shows the
    recorded stage outcome: `complete` means every stage finished, not that
    cleanup settled
  - `receipt.json` in the state directory is the same receipt, kept current at
    each checkpoint. Check `effigy release status` for settlement: a
    `Settlement: pending` or `incomplete` line means run
    `effigy release settle <run>`. After a crash, `receipt.json` can lag the
    record until the next `release run`, `resume`, `approve` or `decide` reopens
    the Run; `release receipt` always reads the record
  - a release whose journal or record cannot be read, including a journal that
    has gone missing while its record remains, is reported with its error. It
    never reads as "no release Run"

- `effigy release abort [<run>] [--yes]`
  - discard a Run that never published: its record, receipt and candidate are
    removed and its checkpoint clears, so the next `effigy release run` starts a
    fresh Run instead of resuming the failed one. `<run>` defaults to this
    checkout's active Run
  - it refuses, and changes nothing, when the release commit was pushed, the Run
    is complete, any publish target is `published`, `failed` or `unknown`, or the
    journal leaves a publish outcome unsettled. The refusal names the command
    that moves the Run on (`resume`, `decide` or `receipt`)
  - without `--yes` it checks every gate and discards nothing. It never runs
    `git reset`: the report names the `git reset --keep <source>` that discards
    an unpushed prepared commit still on `HEAD`, and that command is the
    operator's to run

Retired in v0.15 (contract 054 §5 and §4.4), each refusing with the
replacement above:

- `release prepare` and `release execute` → `release run`
- `release simulate` → `release --plan`
- the plain `release resume` prepared-state review → `release resume <run>`
- the `.release-prepared.json` state file: the Run's checkpoint and record live
  in Effigy-owned state outside the repo
- `release validate`, `preflight`, `proof`, `check-binary`, `verify-install`
  and `evidence validate|closeout|summary` → Effigy's own repo tasks
  (`release:metadata`, `release:preflight`, `release:proof`,
  `release:check-binary`, `release:verify:install`,
  `release:evidence:validate`, `release:evidence:closeout`), or
  `release receipt` for `evidence summary`
- the `[distribution]` table: a manifest that still declares it is refused, and
  the error says to delete it, because the release platform owns release
  settings now

Related built-ins:

- `effigy changelog extract CHANGELOG.md --version X.Y.Z`
  - extracts the per-version changelog body used as release-note source
    material

## 2) Minimal `[release]` Config

Smallest useful release config:

```toml
[release]
changelog = "CHANGELOG.md"
tag_format = "v{version}"
```

With that in place, Effigy will auto-detect the version file from the repo
root in this order:

1. `Cargo.toml`
2. `package.json`
3. `pyproject.toml`
4. `VERSION`

Use explicit `version_file` when the repo should not rely on autodetection.

## 3) Config Reference

Supported `[release]` fields (the hyphenated kebab-case spellings `version-file`,
`version-path`, `pre-1-0`, `initial-tag-current-version`, `sync-files` and
`tag-format` remain accepted as deprecated aliases in v0.16):

- `version_file`
  - optional explicit path to the version source
  - supported formats: `Cargo.toml`, `package.json`, `pyproject.toml`, `VERSION`
- `version_path`
  - optional field path for structured files
  - examples:
    - `package.version` for TOML
    - `version` for JSON
  - not supported for plain `VERSION`
- `changelog`
  - optional path to the changelog file
  - defaults to `CHANGELOG.md`
- `pre_1_0`
  - optional boolean
  - when `true`, breaking unreleased changes in `0.x` releases produce a minor
    bump policy instead of forcing a major bump
  - `Breaking` and `Removed` entries both count as breaking; `Removed` names a
    deleted public API, so it is not routed to PATCH
- `initial_tag_current_version`
  - optional boolean; defaults to `false`
  - permits the first changelog release to tag the version already declared in
    the version file
  - applies only while the changelog has no released versions and the matching
    local tag does not exist
  - does not permit a lower version or a repeated release
- `sync_files`
  - optional list of extra files Effigy should keep in sync during prepare
  - supported:
    - `Cargo.lock`
      - obtains actual workspace package identities from `cargo metadata` in the
        workspace directory containing the declared `Cargo.lock` (supporting
        both root Cargo workspaces and nested Cargo workspaces such as
        `engine/Cargo.lock` without requiring a root `Cargo.toml`)
      - refreshes those member versions without accepting unrelated dependency
        changes, including a third-party move to a workspace member's target
        version. Mixed-version workspaces retain each member's own
        metadata-reported package version
      - may name a nested lockfile, such as
        `sync_files = ["Cargo.lock", "prototypes/fixture/Cargo.lock"]`, to
        refresh a workspace-excluded Cargo consumer. The nested lockfile must
        sit beside its own `Cargo.toml`; Effigy runs `cargo update -p <package>`
        in that directory and refuses a lockfile whose owning workspace is
        anchored somewhere else, so an undeclared lockfile is never rewritten
      - every entry is repo-relative: an absolute path, a `..` component or a
        path that resolves outside the repository (through a symlink included)
        is refused
    - `package.json`
      - updates the root `version` field to the selected release version while
        preserving file layout
      - may be used when another file, such as `Cargo.toml`, is the primary
        version source
    - `package-lock.json`
      - updates top-level `version` and, when present (npm lockfile v2/v3),
        `packages[""].version` to the selected release version while preserving
        JSON indentation and trailing newline
      - supports root and nested paths such as `client/package-lock.json`, and
        fails closed on invalid JSON or missing expected version structure
- `tag_format`
  - optional tag template
  - must contain the `{version}` placeholder
- `[release.gates]`
  - optional named gate map
  - supports string shorthand or table form with `command`, `task`,
    `description` and optional `stage` (`pre` or `certify`)

During the Run's `prepare` stage, supported structured version files keep their
existing layout:
- `Cargo.toml` and `pyproject.toml` preserve comments and table ordering
- `package.json` preserves existing spacing and object layout around the
  targeted version field

Gate forms:

```toml
[release.gates]
fmt = "cargo fmt --all -- --check"

[release.gates.test]
command = "cargo test"
description = "Run the Rust test suite"

[release.gates.metadata]
task = "release:metadata"
```

Gates run in declaration order. Put cheap checks first. A gate is an ordinary
command or repo task: Effigy knows no provider, so a provider-specific gate
such as hosted CI evidence is a `[tasks]` entry wired in with `task = "<name>"`.
The runner exports the commit the gate must prove as `EFFIGY_RELEASE_COMMIT` —
the source commit for a `stage = "pre"` gate, the prepared candidate for a
`stage = "certify"` gate — so the task verifies that commit, not whichever
commit its work tree holds.

A gate that cannot prove its evidence exits non-zero, so the stage fails: no
artifact is captured, no target publishes, and nothing is left running.
`effigy release resume <run>` re-runs that gate and skips the gates already
recorded as passed, but it carries no `--to` bound and defaults to
`closeout`: it is an unrestricted continuation toward publish, not a
stage-bounded retry. To re-run the gate and stop at the same stage boundary,
continue with `effigy release run --to <stage>` instead. For a dispatched
workflow, query for the candidate first, dispatch once only where no run
exists, wait for it, then continue.

A release with a `task` target can publish to any destination without Effigy
knowing its protocol. The task runs as an ordinary Effigy task and reads the
candidate at `$EFFIGY_RELEASE_INPUT` (`effigy.release.input.v1`): the Run and
invocation ids, the stage, the source and candidate commits, every identity's
name, kind, version or ID and tag, every certified artifact's path and sha256,
and the target name. It writes `effigy.release.output.v1` to
`$EFFIGY_RELEASE_OUTPUT`:

```json
{
  "schema": "effigy.release.output.v1",
  "committed": true,
  "destinations": ["@scope/pkg@1.4.0", "https://example.test/releases/1"],
  "note": "uploaded by the registry task"
}
```

`committed` is `true`, `false` or `"unknown"`. `true` publishes the candidate
and records its destinations; `false` fails the target without recording a
destination; `"unknown"` is never retried blind. A task that exits 0 without
writing an output records `committed = "unknown"`. A target's `check` task
writes the same document and answers whether this candidate is already at the
destination (`true`), is not (`false`), or cannot tell (`"unknown"`). With no
`check` task, an unknown outcome stops the Run at `awaiting-decision` in that
same invocation, until the operator records `--published` or `--not-published`.
A target is written unknown before its publish task starts, so a crash mid-task
is reconciled the same way instead of being published again blind.

For a new project that already declares its intended first release version,
opt in explicitly:

```toml
[release]
version_file = "Cargo.toml"
changelog = "CHANGELOG.md"
tag_format = "v{version}"
initial_tag_current_version = true
```

In this mode, `release status`, `release --plan`, and the Run's `prepare` stage
select the current version. Prepare promotes `[Unreleased]` without rewriting
the version file. The exception closes as soon as the changelog contains a
released version or the matching local tag exists.

## 4) Version File Formats

### Cargo (`Cargo.toml`)

```toml
[release]
version_file = "Cargo.toml"
changelog = "CHANGELOG.md"
sync_files = ["Cargo.lock"]
tag_format = "v{version}"
```

Default version path:
- `package.version`

Mixed Rust/Node packages can keep both manifests aligned:

```toml
[release]
version_file = "Cargo.toml"
sync_files = ["Cargo.lock", "package.json"]
```

### Node.js (`package.json`)

```toml
[release]
version_file = "package.json"
changelog = "CHANGELOG.md"
tag_format = "v{version}"

[release.gates]
test = "npm test"
```

Default version path:
- `version`

### Python (`pyproject.toml`)

```toml
[release]
version_file = "pyproject.toml"
changelog = "CHANGELOG.md"
tag_format = "v{version}"

[release.gates]
test = "pytest -q"
```

Autodetected version paths:
- `project.version`
- `tool.poetry.version`

### Plain `VERSION`

```toml
[release]
version_file = "VERSION"
changelog = "CHANGELOG.md"
tag_format = "release-{version}"

[release.gates]
validate = "sh -lc './scripts/validate-all.sh'"
```

Use this for multi-language repos where the release version should not be owned
by one language manifest.

## 4a) Identities, Targets and the Plan

Contract [054](../knowledge/contracts/054-release-platform-contract.md) settles
the shape every project's release fits. `effigy release status` and
`effigy release --plan` resolve it and mutate nothing.

Today's single-identity keys stay the shorthand for a one-identity release:

```toml
[release]
version_file = "Cargo.toml"
version_path = "workspace.package.version"
changelog = "CHANGELOG.md"
sync_files = ["Cargo.lock"]
tag_format = "v{version}"
gates = { test = "qa", build = "build:release" }
```

That means one identity named after the repository, gates in `certify`, one
`tag` target and no artifacts. Existing projects declaring `[release]` (including
those still using the deprecated kebab-case aliases) keep working unchanged.

A release with several things that get a version names them:

```toml
[release]
changelog = "CHANGELOG.md"
approve = ["publish"]

[release.identities.core]
version_file = "packages/core/package.json"
tag_format = "core-v{version}"

[release.identities.react]
version_file = "packages/react/package.json"
tag_format = "react-v{version}"
follows = "core"

[release.gates]
qa = { task = "qa", stage = "pre" }
pack = { task = "release:pack", stage = "certify" }

[release.artifacts]
core = { task = "release:pack:core", path = "dist/core-*.tgz" }

[release.targets.tags]
kind = "tag"

[release.targets.npm]
kind = "task"
task = "release:publish:npm"
check = "release:check:npm"
verify = "release:verify:npm"
```

- `kind` is `semver` (the default, a version file bumped from the changelog),
  `digest` (the artifact digest is the identity), `source` (the commit SHA) or
  `task` (a project task prints the identity). Changelog bump rules apply only
  to `semver`, so a release with none of them never reads a changelog: the file
  may be absent, and `release --plan` and `release status` report
  `changelog.used: false` rather than failing.
- `follows` releases the follower at its leader's version under its own
  `tag_format`; omit it for an independent bump.
- A gate runs `command` or a project `task` in `stage = "pre"` or
  `stage = "certify"`; the shorthand's gates run in `certify`.
- A target is `kind = "tag"` or `kind = "task"`; a task target declares the
  `task` that publishes and may declare a `check` (idempotency probe) and a
  `verify` task. Publish is irreversible: Effigy records it before it runs,
  reconciles an unknown outcome before any retry, and never unpublishes.
- `approve` names the stage boundaries that stop for approval. Absent, it
  defaults to `["publish"]` when any target is not a `tag` target, and to none
  for a tag-only release; `approve = []` means never.

`effigy release --plan` prints every identity's current and next version and
tag, the files to change, gates with their stage, artifacts, targets and
approval checkpoints. `effigy release status` prints the same pipeline with the
readiness, changelog and gate verdict it always reported. `release --plan`
replaces the retired `release simulate`, which now refuses with that
replacement.

The single-identity shorthand and a release with named identities both run
through `release run`. A release with several identities gets one version file
per identity, a `follows` link where they must move together, and its own
`tag_format` per identity; the Run's `publish` stage pushes one annotated tag
per identity.

### Release trains and `--identity`

A repository that cuts several trains on their own schedules gives each
identity its own changelog, and its own sync files where it has them:

```toml
[release.identities.rust]
version_file = "rust/Cargo.toml"
changelog = "rust/CHANGELOG.md"      # fragments in rust/changelog.d/
sync_files = ["rust/Cargo.lock"]
tag_format = "rust-v{version}"

[release.identities.ts]
version_file = "ts/package.json"
changelog = "ts/CHANGELOG.md"
sync_files = ["ts/package-lock.json"]
tag_format = "ts-v{version}"

[release.targets.tags]
kind = "tag"
```

```bash
effigy release --plan --identity rust
effigy release run --identity rust --identity ts
```

- `changelog` and `sync_files` belong to `semver` identities. An identity that
  omits one inherits the release-level value. An inherited `Cargo.lock` follows
  only the identities versioned by a `Cargo.toml`.
- Each changelog's version bump comes from its own notes and fragments. Two
  different changelogs can't sit in one directory, because they would share a
  `changelog.d/`.
- `--identity` works on `release status`, `release --plan` and `release run`.
  Omit it to release every identity; a train with no notes then blocks the
  whole release, so select the trains that have something to ship.
- A selection is refused when it would half-release something shared: a
  `follows` group (which must also share one `changelog`), a changelog, or a
  sync file. A multi-train repository therefore gives each train its own.
- A Run records its selection. `resume`, `approve` and `decide` keep it, and
  `release run` refuses a different one until the Run finishes or is aborted.
  Without the flag, `release status` reports an unfinished Run's selection.
- An artifact or target named after an identity is skipped when that identity
  isn't selected. Every other artifact, target and gate runs for any selection,
  and a task reads the selected identities from `$EFFIGY_RELEASE_INPUT`.

## 5) Workflow Walkthrough

Recommended operator flow:

```sh
source_sha="$(git rev-parse HEAD)"
# Per workflow, query for $source_sha first (query below). Dispatch
# `gh workflow run <WORKFLOW> --ref main` once only where zero runs match;
# watch an existing single run instead of dispatching a duplicate; stop
# and surface the candidates where several match.
gh run watch <CI_RUN_ID> --exit-status        # the $source_sha ci.yml run
gh run watch <CI_MACOS_RUN_ID> --exit-status  # the $source_sha ci-macos.yml run
effigy release --plan
effigy release --plan --version 0.2.8
effigy release status --check-gates
effigy release run --to certify     # prepare; stops at the certify `ci` gate (below)
# The prepare stage committed the prepared candidate locally:
prepared_sha="$(git rev-parse HEAD)"
git push origin HEAD:main          # fast-forward only; publishes nothing, tags nothing
# Per workflow, query for $prepared_sha first. Dispatch once only where
# zero runs match — `--ref main` now resolves to $prepared_sha; watch an
# existing single run; stop and surface the candidates where several match.
gh run watch <CI_RUN_ID> --exit-status        # the $prepared_sha ci.yml run
gh run watch <CI_MACOS_RUN_ID> --exit-status  # the $prepared_sha ci-macos.yml run
effigy release run --to certify     # continue the same Run; publishes nothing
effigy release run                  # the whole Run, including tags
effigy release run --version 0.12.0 # cut 0.12.0 instead of the fragment-implied patch
effigy release receipt
# Effigy binary releases only, after the Run published and verified:
effigy release:verify:install --tag vX.Y.Z
```

Two commits carry two separate hosted-CI evidence sets, and neither set
substitutes for the other. The first dispatch proves the **source** commit
before `prepare` mutates the tree. Effigy's `ci` gate is a shorthand
`[release.gates]` entry, so it runs in the `certify` stage against the
**prepared** candidate `prepare` just committed; the runner exports that
prepared SHA as `$EFFIGY_RELEASE_COMMIT`. A prepared commit cannot have
hosted runs before it exists, so the first `run --to certify` stops at the
`ci` gate. That stop is the prepared-CI checkpoint, not a failure to dodge:
push the prepared commit, query before dispatching, await its own runs, then
continue the same Run as shown above. Keep both run IDs and URLs in the
release record;
source runs never satisfy the certify `ci` gate, and prepared runs never
retroactively prove the source tree.

The source must be a clean commit already pushed to `main`. Select its CI
run with:

```sh
gh run list --workflow <WORKFLOW> --branch main --commit "$sha_to_prove" \
  --event workflow_dispatch --limit 20 \
  --json databaseId,headSha,status,conclusion,url,createdAt
```

Run this query separately for `ci.yml` and `ci-macos.yml`, once with
`$source_sha` and again with `$prepared_sha`, and always **before**
dispatching for that SHA: source evidence may already exist from an earlier
attempt, and re-dispatching would create a second run the gate refuses.
Dispatch `gh workflow run <WORKFLOW> --ref main` once only where the query
shows zero matches; where exactly one run already exists, watch that run
instead. There must be exactly one `workflow_dispatch` run for the SHA
being proved from each workflow by the time its gate runs. Never take the
newest run: a sibling dispatch of the same commit is a different run, so
several matches refuse and name the candidates instead of choosing one. Effigy's self-hosted `ci` release gate
(`release:ci-evidence` in `config/tasks.toml`, running
`scripts/check-release-ci.sh`) applies the same rule to both workflows for
`$EFFIGY_RELEASE_COMMIT` — at `certify`, the prepared candidate. Missing,
pending, red, cancelled, or different-commit evidence from either workflow
fails the gate. The other local certify gates then validate the
deterministic version, changelog, and lockfile mutations on the prepared
tree whose hosted CI has just passed.

#### Resume from the prepared-CI checkpoint

When the first `run --to certify` stops at the `ci` gate, the prepared
commit and the Run checkpoint stay in place. Recover it without aborting,
re-preparing, or skipping the gate:

1. Confirm the checkpoint: `effigy release status` and
   `effigy release receipt` name the same Run and its prepared candidate;
   `prepared_sha="$(git rev-parse HEAD)"` on a clean tree equals it. If
   `HEAD` moved, stop — the gate refuses a tree that is not the candidate.
2. Push exactly that commit: `git push origin HEAD:main`. Only a
   fast-forward from the source SHA is acceptable; a refusal means remote
   `main` moved, so surface it instead of forcing or re-preparing. Pushing
   the commit makes it the `main` tip a dispatch resolves to; it creates no
   tag and publishes nothing, and `closeout` still owns the final push.
3. Query each workflow for `$prepared_sha` **before** dispatching. Dispatch
   `gh workflow run <WORKFLOW> --ref main` once only for a workflow with
   zero matches. With exactly one match, watch that run instead of
   dispatching a duplicate. With several matches, stop and surface the
   named candidates: the `ci` gate refuses ambiguity rather than picking
   one, and another dispatch only deepens it.
4. Watch both prepared runs to success with
   `gh run watch <RUN_ID> --exit-status`. Record their IDs and URLs beside
   the distinct source evidence.
5. Continue the same Run to `certify` only — `effigy release run --to
   certify` again for a generic repo, or for Effigy the heavy `release:run`
   selector again (see below), which is the admitted, certify-bounded form.
   The continuation re-runs the `ci` gate against `$prepared_sha`, skips
   gates already recorded as passed, and runs the remaining certify gates
   and artifact capture. It neither re-prepares nor creates a new commit,
   and it publishes nothing. `effigy release resume <run>` is **not** a
   certify-only continuation: it takes no `--to` bound and defaults to
   `closeout`, so past certify it proceeds toward publish — in a repo with
   no publish approval it can publish outright, and for Effigy it would run
   the certify work outside the heavy selector's admission and advance to
   the publish checkpoint. Use `resume` only when the operator intends that
   unrestricted continuation, never as the checkpoint recovery.

Only then does the separately authorized publish step run: `effigy release
run` continues to the `publish` approval checkpoint, `effigy release
approve <run>` passes it, and `publish`, `verify`, and `closeout` proceed
with every gate intact.

For Effigy's own binary publication, the Run's second target does the
dispatch. `[release.targets.binaries]` is a `task` target whose publish task is
`effigy release:publish:binaries`: it reads the certified candidate at
`$EFFIGY_RELEASE_INPUT`, runs `gh workflow run release-binaries.yml -f
tag=<tag>`, identifies the newly dispatched run, waits for it to complete
(unless `--no-wait` or `EFFIGY_RELEASE_NO_WAIT=1` is used), and records the run
URL and GitHub Release as destinations. Its
`check` task (`release:check:binaries`) reports whether the release already
exists, and its `verify` task (`release:verify:binaries`) checks the GitHub
Release assets, the Homebrew formula and the tagged-source install. The
workflow definition runs from `main`, but every release job checks out and
validates the supplied annotated tag. Pushing a tag alone does not publish.

A manifest that wants a workflow dispatch as a destination needs no Effigy
change: it declares a `task` target and keeps the dispatch in a repo task.

For Effigy's own release prep, the useful pre-cut habit is:

```sh
effigy release gates
```

Treat a red gate as a fix-the-repo signal, not something to work around.

The install proof is the repo task `effigy release:verify:install`. It needs
`--tag <TAG>` (or a release input) and takes `--repo-url <URL>`; without that
flag it uses the checkout's `origin` remote, and scp-style SSH remotes such as
`git@github.com:owner/repo.git` are passed to `cargo install --git` as they are.

What each step is for:

1. `--plan`
   - the whole pipeline, no mutation, no state file
   - optional `--version <SEMVER>` keeps the same no-write contract while
     previewing a deliberate valid override for the single `semver` identity
     (the leader that no other identity `follows`)
2. `status --check-gates`
   - release readiness from current repo state plus gates
   - an empty `[Unreleased]` section means there is nothing to release, not
     that the gates failed: passed gates still exit successfully
     (`Gate check: passed`, `gate_check_passed: true`) while the status keeps
     `ready: false`, `next_version: null`, and the explicit unreleased-entries
     blocker. `release --plan` and `release run` still require a derivable next
     version
3. `run --to certify`
   - the whole in-place preparation: version and changelog writes, the release
     commit, the `certify` gates and the artifact digests, with no publish
   - a repo whose `certify` gates include hosted-CI evidence for the prepared
     candidate stops at that gate on the first invocation, because the
     prepared commit has no runs yet; push it, dispatch and await its runs,
     then continue the same Run (see the checkpoint recovery above)
4. `run`
   - the full Run. `publish` pushes one annotated tag per identity; `verify`
     runs the target verify tasks; `closeout` pushes the release commit and
     writes the receipt
5. `receipt`
   - the durable record, including which destination received which commit and
     whether the artifact digests still matched at publish
6. `release:verify:install` (Effigy binary releases only)
   - validates Effigy's tagged install path after the `binaries` target's
     workflow publishes its artifacts; the Run's `verify` stage runs it through
     `release:verify:binaries`
   - library and service repos use their own consumer smoke as the target's
     `verify` task instead

Interruptions resume; they never restart. A Run that fails at `certify` leaves
its prepared commit and checkpoints in place — including the prepared-CI
checkpoint above, where the missing evidence is the prepared candidate's own
hosted runs and the recovery is push, query, dispatch once, await, then
continue to `certify` only:

```sh
effigy release status
effigy release run --to certify   # generic repo; Effigy: the heavy release:run selector
```

`effigy release resume <run>` also continues such a Run, but unrestricted:
with no `--to` bound it defaults to `closeout` and proceeds past `certify`
toward publish (outside heavy admission for Effigy). Reserve it for an
operator who intends that full continuation.

To abandon a Run that never published instead of resuming it, run
`effigy release abort --yes`. The next `effigy release run` then starts fresh.
If the report says the prepared commit is still an unpushed commit on `HEAD`,
run the `git reset --keep <source>` it names yourself before that run.

An unknown tag push is reconciled before any retry: the Run looks the tag up
locally and on the remote, records it if it is already there at the candidate
commit, and only pushes when it is absent. A published tag is never moved.

### Starting the next patch after a failed tagged publish

Use the checkout that owns the failed Run. Commit the fix on the original
release branch so the clean HEAD descends from the prior tagged candidate.
Read the failed release ID with `effigy release receipt` and confirm
`effigy release status` reports a settled failure. For Effigy's own release,
use the checkout binary and the admitted selector:

```sh
oxide build --bin effigy
effigy release:run -- --after-failed <failed-run> --version <next-patch>
```

The selector stops at certify. In other projects the built-in is
`effigy release run --after-failed <failed-run> --version <next-patch> --to certify`.
It applies to one stable semver identity, one published annotated tag and one
failed or unknown task target. The local and remote tag must match the receipt's
candidate, and the next patch's tag must be unused. A recovery-capable target
check receives the old candidate and must prove its attempts are terminal and
its destinations clear. Effigy's check reads Actions, GitHub Releases
(including drafts) and the Homebrew formula. Keep other publishers idle during
recovery, including manual dispatches and reruns of the failed workflow.

The failed run's record, receipt and candidate tree are preserved under
`.effigy/state/release-failed/<owner>/<failed-run>/`. The preserved receipt
retains its original artifact paths. Use the corresponding files under the
archive's `candidate/` directory to inspect their preserved bytes. The archive's
`recovery.json` records the checkpoint and the evidence for starting the new
patch. `release receipt <failed-run>` on the new binary still shows the failed
outcome. If Effigy reports that archiving finished before the new checkpoint
was published, escalate the interrupted handoff and preserve the checkout,
archive and journal for inspection.

Continue the new patch with the normal certify and approval sequence. For
Effigy, follow the prepared-CI steps in §5 and re-run `effigy release:run`
without `--after-failed` or `--version` once the patch Run has started.

### Effigy's own admitted release Run selector

Effigy's own repository wraps authorized in-place release work in a maintained
`admission = "heavy"` task, `effigy release:run`.

```sh
./target/debug/effigy release:run -- --to certify
```

The selector runs `./target/debug/effigy release run --to certify {args}` from a
source-built binary, so the Run itself never uses an installed or PATH binary.
A gate declared as `task` still runs as `effigy <task>` (contract 054 §11), so
keep the installed `effigy` at least as new as the checkout; a stale one fails
the gate loudly at config parse. It never forwards a different subcommand: publishing is a separate,
explicitly authorized `release run` with no `--to`, or the `release:run -- --to
closeout` form when the operator has decided to publish. The whole operation is
admitted once; nested gate work reuses that run. This selector is for approved
Effigy release work only, not worker per-task QA. See
[the release contract](../knowledge/contracts/release.md).

The first selector invocation prepares the release commit, then stops at the
certify `ci` gate: `EFFIGY_RELEASE_COMMIT` is that new prepared SHA, which has
no hosted runs yet, and the source SHA's green runs do not count for it. Run
the checkpoint recovery in §5 — push the prepared commit to `main`, query
before dispatching so no workflow is dispatched twice for the prepared SHA,
await exactly one successful `workflow_dispatch` run of each of `ci.yml` and
`ci-macos.yml` for it, then re-run this same selector. The re-run continues
the active Run under a fresh heavy admission: it skips the gates already
recorded as passed, re-runs `ci` against the prepared SHA, and finishes
certify without preparing a new commit or publishing anything. Do not abort
the Run or reset the prepared commit to get past the checkpoint; that would
discard the checkpoint the recovery resumes from. Plain
`effigy release resume <run>` is not a substitute here: it has no `--to`
bound, defaults to `closeout`, runs outside this selector's heavy admission,
and advances past `certify` to the publish checkpoint.

### Effigy's admitted install verification task

After Effigy's release assets publish, use the maintained
`admission = "heavy"` task for the isolated tagged-source install proof:

```sh
effigy release:verify:install --tag vX.Y.Z
```

The task runs `sh scripts/release/checks.sh verify-install {args}`; the task
runner shell-quotes each argument, so a value cannot become another shell
command. `release:verify:binaries` (the `binaries` target's verify) also checks
the GitHub Release assets and the Homebrew formula, and fails when `brew` is
missing instead of reporting an unverified tap. The script installs the tag with `cargo install --git` into its own
temporary root and checks the installed command's version, fixture tasks,
prefixed builtin tasks and JSON help envelope. It never replaces the installed
local Effigy.

This admitted path is for the planner's authorized post-publication proof. It
does not replace milestone QA (a report-only Nucleus task with
`queue.reportOnly: true` and `queue.reportLane`), authorize release preparation,
or grant tag, publish, workflow-edit or live-operation authority. See
[the release contract](../knowledge/contracts/release.md).

## 6) Gate Configuration

Gate commands are normal shell commands. They do not need to be Rust-specific.
A gate may also declare `task = "<task>"`, which runs as `effigy <task>`; use it
when the gate needs no arguments, and the command form when it does (Effigy's
own `preflight` gate runs `sh scripts/release/checks.sh preflight --skip-smoke`
for that reason).

Examples:

```toml
[release.gates]
rust = "cargo test"
node = "npm test"
python = "pytest -q"
smoke = "sh -lc './scripts/smoke.sh'"
```

Gate behavior:

- runs sequentially
- records timing per gate
- stops on first failure
- surfaces captured output for failed gates
- can be invoked directly with `effigy release gates`
- writes `.effigy/reports/release/gates/<gate-name>.log` for every executed
  gate and `.effigy/reports/release/gates/environment.json` once per run
  (latest run wins). Before writing, it invokes the existing `.effigy`
  gitignore helper so those artifacts are not untracked working-tree
  changes.
- redacts captured environment values whose names contain `TOKEN`, `SECRET`,
  `KEY`, `PASSWORD`, or `CREDENTIAL`
- announces `configured gates (N): <names>` on stderr before the first gate
  starts, then one progress line per gate, even when stderr is not a terminal

After a failed gate, look at that gate's log first. Prepare and execute text
also print the last 20 lines of combined stdout/stderr plus the log path.
`--json` adds optional `log_path` per gate result and `environment_path` for
the run. Those fields do not change schema ids.

A provider-specific gate, hosted CI included:

```toml
# config/tasks.toml
[tasks]
"release:ci-evidence" = { run = "sh scripts/check-release-ci.sh" }
```

```toml
# config/release.toml
[release.gates]
ci = { task = "release:ci-evidence" }
```

- the task proves `$EFFIGY_RELEASE_COMMIT`, the commit the gate stage gates
- a GitHub lookup uses authenticated `gh run list --repo <origin-owner/name>`
- exactly one `workflow_dispatch` run of both `ci.yml` and `ci-macos.yml` for
  that commit is required: zero or several for either workflow refuse rather
  than taking the newest, because a sibling dispatch, re-dispatch or re-run is
  a different run
- missing, pending, failed, ambiguous, wrong-repository or wrong-SHA evidence
  fails the gate; `status --check-gates` and `release gates` share that verdict
- the gate belongs in the stage whose commit it proves: `pre` for the source
  commit, `certify` for the prepared candidate

Effigy's own release declares `ci = { task = "release:ci-evidence" }`, with the
task in `config/tasks.toml`. It declares no `stage`, so it is a `certify`
gate and proves the prepared candidate; the source commit's hosted runs are
earlier, separate evidence and never satisfy it. A repo that wants hosted CI
to prove the source instead declares the same task with `stage = "pre"`.

## 7) Run State and Safety

A release Run writes gitignored state in its owning checkout (contract 054 §10
ruling 2, amended by Q-010):

- `<checkout>/.effigy/state/kernel.db` — the kernel journal. Each invocation is one
  journalled Run that holds the release gate, journals every irreversible
  publish before it happens, and settles whatever an interrupted invocation
  left behind. The kernel engine record carries the checkpoint pointer: release
  id, invocation id, stage, status and the record's path
- `<checkout>/.effigy/state/release/<owner>/record.json` — the durable record: source
  commit, candidate commit, each identity's version and tag, each artifact's
  path and sha256, gate results, approvals, destinations and errors
- `<checkout>/.effigy/state/release/<owner>/receipt.json` — the receipt `release
  receipt` prints
- `<checkout>/.effigy/state/release/<owner>/candidate/` — the certified artifact copies
  publish is allowed to use

Runtime state is not tracked in Git. A project that wants a versioned receipt
adds a `closeout` task that exports it.

Safety rules the Run enforces:

- `validate` refuses a dirty tree, an invalid changelog, a version mismatch, an
  existing tag, or a `task` target this version does not publish
- `prepare` rolls the working tree back when a write, a lockfile sync or the
  commit fails
- `certify` re-records every artifact digest, and `publish` re-hashes those
  exact files first: a task that rebuilt instead of using the certified
  candidate is refused
- `publish` journals each tag push as an irreversible effect before it runs;
  an unknown outcome stops the Run and is reconciled on resume, never retried
  blind, and a published tag is never moved
- partial fan-out is normal: targets and identities that already published stay
  recorded, and a resume continues with the remaining ones
- a failed verification leaves the release published-but-unverified in the
  receipt. Effigy never unpublishes
- release tags are annotated Git objects; signing and configurable annotation
  templates are not implied

## 8) Release Notes Baseline

Use the changelog extractor before drafting human-reviewed release notes:

```sh
effigy changelog extract CHANGELOG.md --version X.Y.Z
```

This prints the release body without the outer version heading, which makes it a
good baseline for:

- reviewed GitHub release notes
- release PR summaries
- later workflow automation once `.github/workflows/` changes are explicitly
  approved

## 9) Migration from Custom Scripts

Recommended migration direction:

- move release gate definitions into `[release.gates]`
- keep wrapper scripts only when an external caller still depends on them
- prefer `effigy release --plan/status/run/resume/receipt` for operator-driven
  runs
- for Effigy's binary release, use `effigy release:verify:install` instead of
  bespoke tag-install helpers
- for library and service repos, retain an honest repo-owned consumer smoke

## 10) Current Limits

Still intentionally not shipped:

- native publish providers (GitHub Release, npm, Homebrew, OCI, Packagist) as
  target kinds: v0.15 publishes `tag` targets and project `task` targets
  through the §6 input/output protocol, and v0.16 adds the providers behind
  the same interface
- custom interactive editing flows beyond a single semver override, or full
  inline/unified diffs before apply
- automatic workflow migration in `.github/workflows/` without explicit human
  approval
- a claim that Effigy's `release:proof` task is universally generic across
  non-Cargo consumer repos: it proves Effigy's own release asset directory
- generic library or service install verification; `release:verify:install`
  deliberately validates the Effigy binary and refuses another root package

## Expected Outcome

After applying this guide, a repo can describe release operation in one
`[release]` section and run readiness, the checkpointed release Run and
verification through built-in commands instead of wrapper scripts.

## Related Guides

- [`014-release-checklist-template.md`](014-release-checklist-template.md)
- [`036-release-notes-authoring-template-and-examples.md`](036-release-notes-authoring-template-and-examples.md)
- [`047-agent-and-cross-repo-adoption.md`](047-agent-and-cross-repo-adoption.md)
- [`049-ci-binary-distribution-and-release-protocol.md`](049-ci-binary-distribution-and-release-protocol.md)

## Next Step

After adding `[release]` to a repo, run `effigy release --plan` and
`effigy release status --check-gates` before replacing any existing release
wrapper or CI entrypoint.
