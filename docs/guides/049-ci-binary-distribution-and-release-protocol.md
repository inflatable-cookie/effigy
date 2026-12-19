# 049 - CI Binary Distribution and Release Policy

Use this guide when the job is maintainership policy:
- how Effigy binaries are published
- how consumer CI should install them
- what release rules agents and maintainers must follow

This is not the first page for cutting a release.

Use:
- [`051-release-orchestration.md`](051-release-orchestration.md) for the
  actual `effigy release ...` workflow
- [`062-distribution-system-guide.md`](062-distribution-system-guide.md) for
  the shipped distribution commands
- [`052-changelog-workflows-and-northstar-profile.md`](052-changelog-workflows-and-northstar-profile.md)
  for changelog-specific work

## Start Here

If you only need the operational policy surface, read these sections first:

1. `2) Target Channel Stack for CI`
2. `4) Release Workflow Pipeline`
3. `5) Consumer CI Install Pattern`
4. `7) Agent Thread Protocols`

Read the rest when you need platform matrix, versioning rules, or rollback
detail.

## 1) Current Policy Surface

- Release posture: use exact versions in consumer CI instead of relying on this
  guide to imply a moving "current" number
- Active workflows in `.github/workflows/`:
  - `ci.yml` — pull-request or on-demand Linux validation (format, clippy, tests)
  - `ci-macos.yml` — pull-request or on-demand macOS test validation
  - `release-binaries.yml` — explicit annotated-tag dispatch: gates → build → GitHub Release → Homebrew tap
  - `json-contracts.yml` — pull-request or on-demand JSON contract and docs link validation
- Distribution channels:
  - **Homebrew** — `brew install inflatable-cookie/tap/effigy` (macOS, prebuilt binaries)
  - **GitHub Releases** — prebuilt binaries for macOS (arm64, x86_64) and Linux (x86_64, arm64)
  - **`cargo install` from tag** — fallback when prebuilt binaries are unavailable

## 2) Target Channel Stack for CI

Priority order for CI consumption:

1. **GitHub Releases** (prebuilt binaries) — preferred for CI runners
2. **Homebrew** — preferred for developer machines on macOS
3. **`cargo install` from tag** — fallback when prebuilt binaries are unavailable

The prebuilt binary channel is the primary path for CI. It requires no Rust
toolchain, no Homebrew, and installs in seconds via `curl`.

## 3) Platform Matrix

Prebuilt binaries must cover these targets at minimum:

| Target triple                   | OS    | Arch   | Priority |
|---------------------------------|-------|--------|----------|
| `x86_64-unknown-linux-gnu`      | Linux | x86_64 | Required |
| `aarch64-apple-darwin`          | macOS | arm64  | Required |
| `x86_64-apple-darwin`           | macOS | x86_64 | Required |
| `aarch64-unknown-linux-gnu`     | Linux | arm64  | Required |

All four targets are built and smoke-tested in CI (`release-binaries.yml`).
The ARM Linux target builds natively on `ubuntu-22.04-arm`. The
`x86_64-apple-darwin` target cross-compiles on the ARM `macos-15` runner and
its smoke test runs under Rosetta 2.

Linux GNU compatibility policy:
- Linux release binaries are built on `ubuntu-22.04` to keep the glibc floor
  stable at `GLIBC_2.35`
- Effigy's `release:check-binary` repo task (`sh scripts/release/checks.sh
  check-binary`) runs in the release build job and fails the workflow if a
  Linux artifact starts requiring a newer glibc symbol version. The workflow
  still calls the retired `effigy release check-binary` command until an
  approved workflow edit replaces that step, so a publication needs that edit
  first (see the release contract).
- Local Linux guest binaries for development installs are built ahead of time by
  `effigy install:local` (or `EFFIGY_INSTALL_LINUX_TARGETS=<triple> effigy
  install:local:linux`) and co-located beside the host binary at
  `<host_binary.parent()>/guest/<triple>/effigy`; container boot performs only a
  read-only lookup against that verified guest (or
  `EFFIGY_WORKSPACE_GUEST_BINARY=<path>`). The former on-demand
  `workspace:linux:artifact` and `release:linux:rehearse` container builder
  tasks have been retired.

Binary naming convention:

```
effigy-<target-triple>
```

Example: `effigy-x86_64-unknown-linux-gnu`, `effigy-aarch64-apple-darwin`

## 4) Release Workflow Pipeline

### 4a) Trigger

The release pipeline is explicitly dispatched with an existing annotated tag:

```sh
gh workflow run release-binaries.yml -f tag=vX.Y.Z
```

The workflow checks out that tag, rejects lightweight or non-semver tags, and
confirms the tagged manifest version before running gates or builds. Branch
pushes and tag pushes do not publish automatically. This avoids spending CI
minutes on ordinary pushes and lets an operator recover a dropped GitHub event
without deleting or recreating an immutable release tag.

### 4b) Pipeline Stages

```
manual dispatch (existing annotated vX.Y.Z tag)
  │
  ├─ 1. Release gates (existing: format, test, QA, smoke)
  │
  ├─ 2. Cross-compile (parallel matrix build)
  │     ├─ x86_64-unknown-linux-gnu
  │     ├─ aarch64-apple-darwin
  │     ├─ x86_64-apple-darwin
  │     └─ aarch64-unknown-linux-gnu
  │
  ├─ 3. Check Linux GLIBC floor before publish
  │
  ├─ 4. Smoke test each binary on native runner
  │
  ├─ 5. Generate and verify SHA-256 sidecars for all four binaries
  │
  ├─ 6. Create GitHub Release with binaries and sidecars attached
  │
  ├─ 7. Homebrew tap metadata + formula PR (existing)
  │
   └─ 8. Source install path documented (not crates.io; see Section 5d)
```

The cross-compile and publish stages must not run unless release gates pass.

Starting with the next normally authorized release, GitHub Releases include a
`.sha256` sidecar beside each of the four unchanged binaries. Each sidecar is
one ASCII line containing the binary's 64-character lowercase SHA-256 digest,
two spaces, its basename, and a newline. The release job computes and verifies
each sidecar against the final downloaded binary before creating the release,
then selects all four raw binaries and all four sidecars explicitly for either
release-notes path. These checksums are unsigned and published alongside the
binaries; the workflow has no artifact-signing step, so a sidecar alone does not establish
artifact provenance.

The local `test:release:macos-checksums` selector exercises sidecar generation,
verification, and both release-asset selection paths with fixture bytes and a
stub `gh` command. It does not build or run any platform binary, or exercise the
hosted release workflow. Those proofs remain separate: the release job builds
and smoke-tests its four target binaries, and publication still requires the
exact-candidate hosted gates and post-publish verification below.

## 5) Consumer CI Install Pattern

### 5a) Recommended: `setup-effigy` Action

The preferred way to install Effigy in GitHub Actions workflows:

```yaml
- uses: inflatable-cookie/setup-effigy@v1
  with:
    version: 'X.Y.Z'
```

This handles platform detection, downloading, and caching automatically.
See [`inflatable-cookie/setup-effigy`](https://github.com/inflatable-cookie/setup-effigy)
for full documentation.

### 5a-alt) Manual curl Snippet

For non-GitHub-Actions CI systems, or if the action is not suitable:

```yaml
- name: Install effigy
  run: |
    EFFIGY_VERSION="${EFFIGY_VERSION:-X.Y.Z}"
    TARGET="$(uname -s | tr '[:upper:]' '[:lower:]')-$(uname -m)"
    case "$TARGET" in
      linux-x86_64)   TRIPLE="x86_64-unknown-linux-gnu" ;;
      linux-aarch64)  TRIPLE="aarch64-unknown-linux-gnu" ;;
      darwin-arm64)   TRIPLE="aarch64-apple-darwin" ;;
      darwin-x86_64)  TRIPLE="x86_64-apple-darwin" ;;
      *) echo "Unsupported platform: $TARGET" && exit 1 ;;
    esac
    curl -fsSL \
      "https://github.com/inflatable-cookie/effigy/releases/download/v${EFFIGY_VERSION}/effigy-${TRIPLE}" \
      -o /usr/local/bin/effigy
    chmod +x /usr/local/bin/effigy
    effigy --help > /dev/null
```

### 5b) Version Pinning Policy

During `v0.x`:
- Consumer CI must pin an exact version (`EFFIGY_VERSION=0.3.3`)
- Floating or latest-tag references are not supported
- Version bumps in consumer repos should be explicit commits, not automated

### 5d) Source Install (Fallback)

For Rust-native environments where prebuilt binaries are unavailable:

```bash
cargo install \
  --locked \
  --git https://github.com/inflatable-cookie/effigy.git \
  --tag vX.Y.Z \
  effigy \
  --force
```

This is the supported source-build path. Effigy does not publish to crates.io
because its workspace contains app-specific internal crates that are not
intended as reusable library dependencies.

The source checkout currently pins `rust-toolchain.toml` to Rust 1.100.0.
Workspace package manifests do not declare `rust-version`, and CI uses stable
Rust rather than a lower-toolchain compatibility matrix. The pin documents the
current build toolchain; it is not evidence of a wider supported MSRV range.
The release workflow installs Rust first, then runs `rustup target add` for
each matrix target, so the target is added to the toolchain selected by
`rust-toolchain.toml` — the pinned toolchain, not whatever stable happened
to be installed. Every target builds on a matching-OS runner (the
`x86_64-apple-darwin` binary cross-compiles on the ARM `macos-15` runner
with the rustup target alone), so the workflow needs no separate
cross-compilation toolchain setup.

### 5c) Caching

Consumer CI may cache the downloaded binary keyed on version:

```yaml
- uses: actions/cache@v4
  with:
    path: /usr/local/bin/effigy
    key: effigy-${{ env.EFFIGY_VERSION }}-${{ runner.os }}-${{ runner.arch }}
```

## 6) Versioning Protocol

### 6a) Current Policy

Versioning policy for `v0.x` (previously the live release contract):
- Format: `0.MINOR.PATCH`
- `PATCH`: bug fixes and output polish with no intentional breaking behavior.
- `MINOR`: may include breaking changes, but must include migration notes.
- Public references should use exact versions in automation and CI during `v0.x`.

Released-surface rule for deliberate `0.x` minor cuts:
- keep the previous shipped tag as the compatibility floor until the next
  release ships
- for the `v0.3.0` cut, `v0.2.13` was that floor
- every intentional break from the floor is recorded with a migration note in
  the release's changelog section, not in a test fixture
- the recorded intentional break for `v0.3.0` is retirement of the legacy
  release wrapper scripts

Supported-boundary rule for `v0.3` messaging:

- describe Effigy's release/distribution story as strong native self-hosting
  plus reusable validation/evidence primitives
- do not describe `release:proof` as universally generic: it proves Effigy's
  own release asset directory and keeps Effigy-specific assumptions

### 6d) Support Window (Early v0.x)

- Maintain the latest `MINOR` line only during early `v0.x`.
- No long-term support branch until `v1` planning.

### 6e) Promotion Criteria to v1 Planning

Start the `v1` contract planning when all are true:

- distribution channels are stable for at least two release cycles;
- no major migration pain is reported across active workspaces;
- the CLI/config surface is mostly additive for one full `MINOR` cycle.

### 6b) Tagging Rules

- Tags must match `vMAJOR.MINOR.PATCH` exactly (e.g., `v0.1.0`)
- The tag version must match `Cargo.toml` version
- Tags must only be created on the `main` branch
- Tags must only be created after all release gates pass

### 6c) Release Execution Protocol

When a human asks an agent to create a release, the agent must follow these
steps in order. No step may be skipped. If any step fails, the agent must stop
and resolve the failure before continuing.

1. **Prove the source commit in hosted CI.**
   - Start from a clean `main` checkout whose `HEAD` is already pushed.
   - Record `source_sha=$(git rev-parse HEAD)`.
   - For each workflow, query first with `gh run list --workflow <WORKFLOW>
     --branch main --commit "$source_sha" --event workflow_dispatch --limit
     20 --json databaseId,headSha,status,conclusion,url`: source evidence
     may already exist from an earlier attempt, and dispatching again would
     create a second run the gate refuses. Dispatch
     `gh workflow run <WORKFLOW> --ref main` once only where zero runs
     match; watch an existing single run instead; stop and surface the
     candidates where several match.
   - Exactly one run per workflow must match. Never take the newest one: a
     sibling dispatch of the same commit is a different run, so zero or several
     matches refuse and name the candidates.
   - Verify each `headSha` equals `$source_sha`, then watch both runs with
     `gh run watch <RUN_ID> --exit-status`.
   - Stop if either run is missing, pending, red, cancelled, or for a different
     commit. A recent green run for another SHA is not release evidence.
   - This is **source** evidence only. Effigy's `ci` release gate runs in the
     `certify` stage against the prepared candidate `prepare` commits later,
     so these runs never satisfy that gate; the prepared commit needs its own
     exactly-one dispatch per workflow before certification can complete
     (step 2). Keep the two evidence sets, IDs, and URLs distinct.

2. **Determine the release version.**
   - Run `effigy release status --check-gates` first.
   - Run `effigy release --plan` for the whole pipeline with no mutation.
   - Run `effigy release --plan` for the exact file mutation preview and gate staging.
   - Use `effigy release run --to certify` to prepare and certify in place,
     publishing nothing. Its first invocation stops at the certify `ci` gate:
     `prepare` has just committed a new prepared SHA that hosted CI has never
     run. That checkpoint is recovered, not bypassed — record
     `prepared_sha=$(git rev-parse HEAD)`, push exactly that commit to `main`
     (`git push origin HEAD:main`, fast-forward only; no tag, no publish),
     query each workflow for `$prepared_sha` before dispatching so neither
     `ci.yml` nor `ci-macos.yml` is dispatched twice for it, dispatch each
     workflow with zero matches once on `--ref main`, watch both runs whose
     `headSha` equals `$prepared_sha` to success, then continue the same Run
     to `certify` only (`effigy release run --to certify` again; for Effigy
     the heavy `release:run` selector again, which is the admitted form).
     The continuation re-runs the `ci` gate against `$prepared_sha` and skips
     gates already recorded as passed, publishing nothing.
     `effigy release resume <run>` is not this recovery: it has no `--to`
     bound, defaults to `closeout`, and proceeds past `certify` toward
     publish — outside heavy admission for Effigy, and outright publish in a
     repo with no publish approval. Never abort the Run, reset the
     prepared commit, re-dispatch a workflow that already has its run, or
     take the newest run when several match; surface several matches instead.
     Guide 051 §5 owns the full sequence.
   - Use `effigy release run` only for the irreversible publish and closeout.
   - The Run's `binaries` task target (`release:publish:binaries`) dispatches
     `release-binaries.yml` with the pushed tag, identifies the newly dispatched
     run, and waits for it to complete (`--no-wait` or
     `EFFIGY_RELEASE_NO_WAIT=1` for non-blocking manual dispatch); its `verify`
     task (`release:verify:binaries`) then checks the GitHub Release, the
     Homebrew tap and the tagged-source install once the workflow has finished.
   - Treat the built-in release previews as the source of truth for version
     selection:
     - `effigy release status --check-gates`
     - `effigy release --plan`
     - `effigy release --plan --version X.Y.Z`
   - If the human specifies a version, use it.
   - If the human says "patch" or "minor", compute the next version from the
     current release version and changelog state surfaced by the built-in
     release commands.
   - Confirm the target version with the human before proceeding.

3. **Prepare the version bump and changelog.**
   - Prefer the Run's own prepare stage:
     - `effigy release run --to certify` prepares, commits, gates and certifies
       in one admitted operation
   - For repos using `[release].sync_files`, the `prepare` stage updates the
     primary version file, moves `[Unreleased]` entries into a dated release
     heading, and syncs the configured `Cargo.lock`, `package-lock.json`, and
     secondary `package.json` files. The Run keeps its record and checkpoint in
     `$HOME/.effigy/state`, not in the repo.
   - Review versioned install examples in user-facing docs, especially the root
     `README.md`, and refresh any explicit release tags so the front door does
     not lag the newly prepared version.
   - Review the changes. If the human specified a different version than the
     built-in suggestion, review it with `effigy release --plan --version
     X.Y.Z` and adjust the changelog before running the Run.

4. **Draft release notes.**
   - Follow `036-release-notes-authoring-template-and-examples.md`.
   - Draft the notes for Tom and publish the reviewed text with the GitHub release.
   - Use `effigy changelog extract CHANGELOG.md --version X.Y.Z` to extract the
     changelog body for that release as the starting point.
   - Treat the extracted changelog body as source material, then add summary,
     validation, rollback notes, and compatibility context for human review.
   - Present the draft to the human for review before continuing.

5. **Run release gates.**
   - Run `effigy release gates` when the repo has `[release.gates]` configured
     and you want the built-in sequential fail-fast gate runner.
   - Otherwise execute `effigy release gates`.
   - All gates must pass. If any fail, fix the issue and re-run.
   - Do not proceed until gates pass cleanly.
   - Effigy's `ci` gate rechecks that the successful manual `ci.yml` and
     `ci-macos.yml` runs belong to the exact prepared candidate SHA it gates
     at `certify`. Step 1's hosted runs prove the source commit before
     `prepare` mutates the tree; the remaining local gates prove the
     deterministic release-file mutations on the prepared tree. Neither
     hosted evidence set substitutes for the other.

6. **Commit the version bump and release notes.**
   - Single commit with message: `release: vX.Y.Z`
   - This commit must be on `main`.

7. **Create and push the git tag.**
   - Prefer `effigy release run`, which creates and pushes the annotated tag
     after committing the prepared files.
   - Pushing the tag does not automatically consume GitHub Actions minutes.

8. **Dispatch the release pipeline.**
   - `gh workflow run release-binaries.yml -f tag=vX.Y.Z`
   - The workflow must reject a missing, lightweight, mismatched, or
     non-semver tag before build work starts.

9. **Verify the release pipeline.**
   - Monitor CI to confirm the release workflow completes.
   - If CI fails, do not re-tag. Fix the issue, bump to the next `PATCH`, and
     start from step 1.

## 7) Agent Thread Protocols

### 7a) What Agents Must Do

- Treat the release gate pipeline as the single source of truth for publish
  readiness
- Require successful `workflow_dispatch` CI evidence for the exact clean,
  pushed source SHA before any release preview or prepare step, and separate
  exactly-one evidence for the exact prepared SHA before certification
  completes or anything publishes
- Use `effigy release gates` to validate before
  any release action
- Reference exact version numbers, never floating references
- Update consumer CI snippets to use the pattern in Section 5a
- Follow the release execution protocol in Section 6c exactly when asked to
  create a release
- Confirm the target version with the human before making any changes
- When making changes that affect user-facing behavior, append an entry to
  `CHANGELOG.md` under the appropriate `[Unreleased]` subsection (Breaking,
  Added, Changed, or Fixed)

### 7b) What Agents Must Not Do

- **Never initiate a release without explicit human instruction.** A human must
  ask for a release; agents do not decide when to release.
- **Never publish to crates.io.** Effigy does not use crates.io distribution
  because its workspace contains app-specific internal crates that are not
  intended as reusable library dependencies. Binary distribution is the
  primary channel.
- **Never modify `.github/workflows/` without explicit human approval.** Workflow
  changes affect the release pipeline and require review.
- **Never bypass release gates.** If gates fail, fix the underlying issue; do
  not skip or weaken the gate.
- **Never re-tag a failed release.** If a tagged release fails in CI, the fix
  goes into the next `PATCH` version.

### 7c) What Agents May Do Autonomously

- Read and reference release documentation
- Run release gate checks locally (`effigy release gates`, `smoke:release`)
- Draft release notes for human review
- Use `effigy changelog extract` as the preferred release-note baseline
  generator before any workflow-level cutover
- Update consumer repo CI snippets to match the documented install pattern
- Add or update documentation about release processes
- Fix code issues that cause release gate failures

## 8) Active Workflows

All release workflows are now active in `.github/workflows/`:

| Workflow | Trigger | Purpose |
|----------|---------|---------|
| `ci.yml` | PR, manual | Linux format, clippy, tests |
| `ci-macos.yml` | PR, manual | macOS tests |
| `release-binaries.yml` | Manual with existing annotated tag | Gates → build → release → Homebrew tap |
| `json-contracts.yml` | PR, manual | JSON contract and docs link validation |

Workflow changes still require explicit human approval.

## 8b) Wrapper Retirement Record

Effigy's compatibility-only release wrappers are already retired. The historical
retirement-record template lives at
[`archive/053-release-wrapper-retirement-record-template.md`](archive/053-release-wrapper-retirement-record-template.md)
and is kept for older external links.

If a new wrapper layer is retired, update the owning contract and the reviewed release notes rather than reviving the retired template.

Current operating stance:
- prefer built-in release commands for operator-driven runs
- legacy release compatibility wrappers are retired in this repo
- do not reintroduce wrapper-first guidance unless a new external contract
  genuinely requires it

## 9) Setup Action

The [`inflatable-cookie/setup-effigy`](https://github.com/inflatable-cookie/setup-effigy)
GitHub Action is published at `v1`. It is the recommended install method for
GitHub Actions workflows (see Section 5a).

Features:
- Platform detection (Linux x86_64/ARM64, macOS x86_64/ARM64)
- Binary caching via `actions/cache@v4`
- Self-hosted runner support (`$RUNNER_TOOL_CACHE` fallback)

```yaml
- uses: inflatable-cookie/setup-effigy@v1
  with:
    version: 'X.Y.Z'
```

## 10) Rollback

If a released binary is broken:
- Do not delete the GitHub Release or tag.
- Pause new channel publishes.
- Communicate affected versions and impact.
- Re-point install guidance to the previous known-good version.
- Create a new `PATCH` release with the fix.
- Update consumer repos to pin the new version.

Rollback trigger examples:

- broad task-resolution regression;
- built-in task routing failures;
- install/upgrade failures in the primary channel.

Hotfix expectations:

- Use a `PATCH` bump within the same `MINOR` line.
- Include a focused regression test for the root cause.
- Keep failed-release evidence in the GitHub run and Queue outcome.

## Related Guides

- [`010-path-installation-and-release.md`](010-path-installation-and-release.md)
- [`014-release-checklist-template.md`](014-release-checklist-template.md)
- [`036-release-notes-authoring-template-and-examples.md`](036-release-notes-authoring-template-and-examples.md)
- [`041-distribution-ci-pinning-and-wrapper-migration.md`](041-distribution-ci-pinning-and-wrapper-migration.md)
- [`042-homebrew-tap-and-release-automation.md`](042-homebrew-tap-and-release-automation.md)
- [`044-distribution-first-publish-execution-runbook.md`](044-distribution-first-publish-execution-runbook.md)
- [`047-agent-and-cross-repo-adoption.md`](047-agent-and-cross-repo-adoption.md)

## Next Step

Use the built-in release flow in guide `051` for the actual release cut, then
return here only when you need channel policy, consumer CI install rules, or
agent-governed release constraints.
