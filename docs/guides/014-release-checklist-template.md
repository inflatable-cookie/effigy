# 014 - Release Checklist Template

Use this template for every release tag while Effigy is in `v0.x`.

Copy this into a dated release note/checklist and check items as you execute.

---

# Effigy Release Checklist

Release version: `v0.__.__`  
Release date: `YYYY-MM-DD`  
Owner: `name/team`

## 1) Scope and Risk

- [ ] Confirm release scope summary is written (what changed, why it matters).
- [ ] Confirm migration notes are written for any behavior/config changes.
- [ ] Confirm known risks are listed with mitigation/rollback notes.

## 2) Quality Gates

- [ ] Clean candidate commit is pushed to `main`; exact SHA recorded.
- [ ] Manually dispatched `ci.yml` and `ci-macos.yml` runs for that exact SHA
  both complete green:
  - [ ] `gh workflow run ci.yml --ref main`
  - [ ] `gh workflow run ci-macos.yml --ref main`
  - [ ] both matching runs watched with `gh run watch <RUN_ID> --exit-status`
- [ ] Release preflight passes:
  - [ ] `effigy release:preflight --tag v0.__.__` (Effigy repo task)
- [ ] Safe release simulation passes:
  - [ ] `effigy release --plan`
- [ ] Release readiness check passes:
  - [ ] `effigy release status --check-gates`
- [ ] Consolidated release gate pass:
  - [ ] `effigy release gates`
- [ ] `cargo fmt` clean.
- [ ] `cargo test` passes.
- [ ] Local quality gates pass:
  - [ ] `effigy qa`
- [ ] Docs link integrity check passes:
  - [ ] `effigy qa:docs`
- [ ] JSON contract checks are green before tag:
  - [ ] `json-contracts / Validate docs links`
  - [ ] `json-contracts / Validate JSON contracts`
- [ ] Focused smoke checks pass in active workspace(s):
  - [ ] `effigy help`
  - [ ] `effigy tasks`
  - [ ] `effigy catalog-a/tasks`
  - [ ] `effigy test --plan`
  - [ ] `effigy --plan catalog-a/test`

## 3) Versioning and Notes

- [ ] Version bump matches policy (`PATCH` vs `MINOR`) from the release policy in guide `049`.
- [ ] Planned version reviewed in the pipeline preview:
  - [ ] `effigy release --plan`
- [ ] Changelog entry drafted.
- [ ] Root `README.md` and other front-door install examples updated when they
  pin a specific release tag/version.
- [ ] Release notes drafted:
  - [ ] highlights
  - [ ] vision target delta (tags, movement, remaining gap)
  - [ ] breaking changes (if any)
  - [ ] migration steps

## 4) Built-In Release Flow

- [ ] Operator path chosen explicitly:
  - [ ] built-in commands are the primary path for this release
- [ ] The Run prepares and certifies in place, with the same candidate it will
      publish:
  - [ ] `effigy release:run -- --to certify`
- [ ] Status shows the `certify` checkpoint and its artifact digests:
  - [ ] `effigy release status`
- [ ] Human approval recorded before the irreversible publish step.
- [ ] The Run publishes and closes out:
  - [ ] `effigy release run`
- [ ] The receipt records the destinations and verification results:
  - [ ] `effigy release receipt`

## 5) Channel Artifacts

### GitHub Releases and Source Install
- [ ] Package metadata verified.
- [ ] Release metadata validation passes:
  - [ ] `effigy release:metadata --tag v0.__.__` (Effigy repo task; the `metadata` certify gate)
- [ ] Tag points to intended commit.
- [ ] Install validated from git tag:
  - [ ] `effigy release:verify:install --tag v0.__.__` (Effigy repo task; the `binaries` target's `verify`)
- [ ] Source-install path validated:
  - [ ] `cargo install --locked --git https://github.com/inflatable-cookie/effigy.git --tag v0.__.__ effigy --force`
- [ ] First-publish artifact bundle captured:
  - [ ] `effigy release:proof --artifacts-dir ./artifacts/distribution-v0.__.__`
  - [ ] `effigy release:evidence:validate --artifacts-dir ./artifacts/distribution-v0.__.__`

### Homebrew
- [ ] Formula updated to new version.
- [ ] Checksums updated.
- [ ] Tap commit merged/pushed.
- [ ] Fresh install + upgrade path validated.
- [ ] Tap automation workflow ran for release tag and attached evidence.

## 6) Rollback Preparedness

- [ ] Previous known-good version documented.
- [ ] Rollback command/instructions prepared.
- [ ] Communication template prepared for incident/hotfix.

## 7) Post-Release Validation

- [ ] Validate install on at least one clean machine/session.
- [ ] Validate prefixed built-ins still route correctly.
- [ ] Validate `test` summary output in compact mode.
- [ ] Review the release procedure and candidate evidence.
  - [ ] `effigy release:evidence:closeout --tag v0.__.__ --artifacts-dir ./artifacts/distribution-v0.__.__ [--expect-homebrew]`
  - [ ] `effigy release receipt <run>`

## 8) Sign-off

- [ ] Release approved by owner.
- [ ] Release announcement sent.
- [ ] Release log and roadmap status updated.

---

## Related Guides

- [`049-ci-binary-distribution-and-release-protocol.md`](049-ci-binary-distribution-and-release-protocol.md)
- [`036-release-notes-authoring-template-and-examples.md`](036-release-notes-authoring-template-and-examples.md)
- [`054-release-checkpoint-log-template.md`](054-release-checkpoint-log-template.md)
- [`042-homebrew-tap-and-release-automation.md`](042-homebrew-tap-and-release-automation.md)

## Next Step

After running this checklist for a release, publish the reviewed notes with the GitHub release and link the release from your PR.
