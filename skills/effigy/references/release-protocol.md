# Release Protocol

> **Interim placement.** A dedicated `effigy-release` skill is planned. Until
> it ships, this reference holds the strict release rules.

## Top rule

**Do not run release commands without explicit human instruction.** Releases
have public side effects — tags, GitHub releases, distribution manifest
updates — and a wrong release is hard to recover from cleanly.

See also `footguns.md` rules 1–4.

## Read-only release commands (safe to run unprompted)

Use these for inspection, planning, and reporting:

| Command | What it does |
|---------|--------------|
| `effigy release --plan` | Resolve the whole release pipeline with no mutation |
| `effigy release status --check-gates` | Show current gate states |
| `effigy release receipt [<run>]` | Print the last Run's receipt |
| `effigy release gates` | List release gates |
| `effigy changelog extract --version X.Y.Z` | Extract changelog section |

## Mutating release commands (require explicit human ask)

Never run these unprompted:

| Command | Side effect |
|---------|-------------|
| `effigy release run --to certify` | Prepare stage commits the version and changelog in place |
| `effigy release run` | `publish` pushes one annotated tag per identity, `closeout` pushes the release commit |
| `effigy release resume <run>` | Continues an interrupted Run unrestricted toward `closeout` (no `--to` bound), reconciling an unknown tag push |
| `gh workflow run release-binaries.yml -f tag=vX.Y.Z` | Starts binary publication for the immutable tag |
| `effigy release:verify:install --tag vX.Y.Z` | Effigy binary network-side verification; not for library or service repos |

## Canonical sequence

When a human explicitly asks for a release:

1. Confirm the clean source commit is pushed to `main`, then record
   `source_sha=$(git rev-parse HEAD)`.
2. For each hosted CI workflow (`ci.yml`, `ci-macos.yml`), query for
   `$source_sha` first (query below): source evidence may already exist from
   an earlier attempt, and dispatching again creates a second run the gate
   refuses. Dispatch `gh workflow run <WORKFLOW> --ref main` once only
   where zero runs match.
3. Find the `workflow_dispatch` run from each workflow whose `headSha` equals
   `$source_sha` — the existing single run, or the one just dispatched — and
   watch both with `gh run watch <RUN_ID> --exit-status`. Where several runs
   match, stop and surface the candidates instead of dispatching again or
   taking the newest.
   This is source evidence only: Effigy's `ci` gate runs at `certify`
   against the prepared candidate, so these runs never satisfy it.
4. `effigy release --plan`
5. `effigy release status --check-gates`
6. `effigy release run --to certify` — for Effigy, the heavy selector
   `./target/debug/effigy release:run -- --to certify`. The first invocation
   prepares and commits the prepared candidate, then stops at the certify
   `ci` gate, which has no runs for that new SHA yet.
7. Recover the prepared-CI checkpoint (next section): push the prepared
   commit to `main`, dispatch each workflow for its exact SHA once, await
   both, then continue the same Run to finish certification.
8. `effigy release status` (the `certify` checkpoint and its artifact digests)
9. `effigy release run`, then `effigy release approve <run>` at the `publish`
   approval checkpoint Effigy's non-`tag` target declares by default
10. `effigy release receipt`
11. Run the target repo's declared publication and consumer verification.
    - Effigy itself: the Run's `binaries` task target dispatches
      `release-binaries.yml`, and its `verify` task checks the GitHub Release,
      the Homebrew tap and the tagged-source install
      (`effigy release:verify:install --tag vX.Y.Z`). Do not dispatch the
      workflow by hand.
    - Library or service repos: use their repo-owned consumer smoke as the
      target's `verify` task. Do not run Effigy's fixed binary verifier.
11. `effigy changelog extract CHANGELOG.md --version X.Y.Z`

Use this query to select the run; never substitute a merely recent green run:

```sh
gh run list --workflow <WORKFLOW> --branch main --commit "$sha_to_prove" \
  --event workflow_dispatch --limit 20 \
  --json databaseId,headSha,status,conclusion,url
```

Run the query once for each workflow and once per SHA being proved: the
source SHA in step 3, and the prepared SHA from step 7. Exactly one run per
workflow must match each SHA: zero or several refuse and name the candidates.
Effigy's configured `ci` release gate is the repo task
`release:ci-evidence` (`config/tasks.toml`), and it checks that same
exact-SHA invariant for both workflows against `$EFFIGY_RELEASE_COMMIT`. The
gate declares no `stage`, so it runs at `certify` and that commit is the
prepared candidate — source runs never satisfy it. Missing, pending, red, or
different-commit evidence from either workflow fails the gate. Local release
gates then validate deterministic release file mutations on the prepared
tree; they do not replace hosted CI on either commit.

## Resume from the prepared-CI checkpoint

The first `run --to certify` (Effigy's heavy `release:run` selector) stops at
the certify `ci` gate after `prepare` commits. The prepared commit and the
Run checkpoint stay in place. Recover, without aborting, re-preparing,
resetting the prepared commit, or skipping any gate:

1. `effigy release status` and `effigy release receipt` name the Run and its
   prepared candidate. Record `prepared_sha="$(git rev-parse HEAD)"` on a
   clean tree; it must equal the recorded candidate, or stop.
2. Push exactly that commit: `git push origin HEAD:main`, fast-forward only.
   A refusal means remote `main` moved; surface it. The push creates no tag
   and publishes nothing; `closeout` still owns the final push.
3. Query each workflow for `$prepared_sha` before dispatching. Dispatch
   `gh workflow run <WORKFLOW> --ref main` once only where zero runs match —
   `main` now resolves to the prepared SHA. Where exactly one run matches,
   watch it; do not dispatch a duplicate. Where several match, stop and
   surface the named candidates rather than taking the newest.
4. Watch both prepared runs with `gh run watch <RUN_ID> --exit-status`.
   Keep their IDs and URLs distinct from the source evidence.
5. Continue the same Run to `certify` only: re-run
   `effigy release run --to certify` — for Effigy, the heavy `release:run`
   selector again, which is the admitted form. It re-runs the `ci` gate
   against `$prepared_sha`, skips gates already recorded as passed, and
   finishes certification publishing nothing. It never re-prepares or
   commits anew. `effigy release resume <run>` is **not** this recovery: it
   has no `--to` bound, defaults to `closeout`, runs outside the heavy
   selector's admission for Effigy, and proceeds past `certify` toward
   publish (straight to publish where no approval checkpoint exists). Use
   `resume` only when the operator intends that unrestricted continuation.

A provider gate is a project task: declare it in `[tasks]` and wire it under
`[release.gates]` with `task = "<name>"`. The runner exports
`EFFIGY_RELEASE_COMMIT` for the exact commit the gate must prove, and a gate
that cannot prove it exits non-zero so the stage fails and nothing publishes
behind it. A continuation re-runs that gate: `release run --to <stage>`
stays at the stage boundary, while `release resume` re-runs it and continues
unrestricted toward `closeout`.

If any step fails, **stop**. Surface the failure to the human. Do not retry
with bypass flags.

The tagged-source install proof is not a generic release closer. It installs the
`effigy` Cargo package and runs Effigy CLI checks against a fixture repo.
Invoking it from a non-Effigy root is a routing error, not evidence that the
target library or service tag is broken.

## Failed release recovery

If `release run` fails partway through publish:

1. **Do not re-tag and do not re-run publish blind.** `effigy release resume
   <run>` looks the tag up locally and on the remote first, records a tag that
   is already there at the candidate commit, and only pushes one that is
   absent.
2. Identify the underlying cause from gate output or error envelope.
3. Add a `Fixed` entry to `CHANGELOG.md` under `[Unreleased]` describing the
   problem.
4. Bump the next PATCH version.
5. Run the standard release flow for the new version.

The broken release stays in history; consumers who pulled it learn the fix
landed in the next PATCH.

## CI workflow files

`.github/workflows/` files gate the release pipeline. **Never modify them
without explicit human approval.** A silent edit can:

- Skip a required gate.
- Leak secrets.
- Break artifact uploads.
- Corrupt the distribution manifest.

If a workflow change is needed, propose it to the human and let them apply.

## Full spec

- `docs/guides/049-ci-binary-distribution-and-release-protocol.md` — CI
  policy, distribution rules, install protocol.
- `docs/guides/051-release-orchestration.md` — release command sequence,
  manifest format, gate definitions.
