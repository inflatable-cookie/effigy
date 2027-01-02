# Scripts

Repo-owned Rhai and shell helpers invoked from `effigy.toml` tasks. Prefer
Effigy from the repo root for the default maintenance loop:

```bash
effigy tasks
effigy doctor
effigy qa
```

## Runtime policy

- prefer `effigy <task>` when the manifest already covers the operation
- keep Rhai scripts small and task-scoped (release rehearsal, drift checks,
  local bootstrap, benchmark harnesses)
- use `bash` only for thin glue (`check-release-ci.sh`) or compatibility
  boundaries
- do not grow a parallel workflow system beside the Effigy task surface

## Rust build routing

Rust intermediates for this checkout's selectors go to Oxide's shared slot
pool instead of `target/`, so the bulk of the writes stay off the internal SSD
(Tom approved switching Effigy itself on 2026-10-21).

- `oxide-selector.sh` — runs one selector's Cargo command through `oxide`. One
  place owns the escape (`EFFIGY_OXIDE_ESCAPE=cargo`) and the hosted-runner rule
  (`GITHUB_ACTIONS=true` uses Cargo, so `.github/workflows` are unchanged).
- There is no per-selector plain-Cargo sibling task: `EFFIGY_OXIDE_ESCAPE=cargo
  effigy <selector>` is the one escape.
- There are no Cargo aliases. A Cargo alias cannot run a wrapper (`!sh` is
  rejected, and `run --bin ...` compiles Effigy's dependency graph with plain
  Cargo first), so the former `qa*`/`prepush-ci` aliases are replaced by the
  tasks they selected: `qa:gates`, `qa:docs`, `qa:json`, `qa:json:ci`,
  `release gates` and `prepush:ci`.
- Selectors that pin a `target/` binary path, a non-Oxide Cargo profile
  (`discovery-proof`, `fixture-proof`) or a scrubbed `HOME` keep calling Cargo
  directly.

## Layout

- `*.rhai` — task-backed automation (release, distribution, graph benchmark,
  container profiling, JSON contract artifacts, local bin bootstrap)
- `local-codesign.sh` — selects or provisions the one stable macOS code-signing
  identity that `install:local` signs each activated binary with (guide 010)
- `oxide-selector.sh` — Cargo-to-Oxide routing for Effigy selectors
- `focused-executable.sh` — ignores any inherited `EFFIGY_EXECUTABLE` and
  exports this checkout's `target/debug/effigy` (building it once through
  `oxide-selector.sh` when missing), so checkout test selectors (`test:focused`,
  `test:focused:journal-heavy`, `test:ci:fixtures`, `qa:ci:fast`, `qa:ci:local`,
  `prepush:ci`, `test:workspace:artifact-builder`, and `effigy test` via
  `workspace-tests.sh`) run nested Effigy invocations against this checkout's CLI
- `focused-package-scope.sh` — first in the `test:focused` chain: refuses an
  unscoped `package()` filter (it needs `-p` per package, or `--workspace`)
  before anything builds, since an unscoped run would skip those tests
- `check-release-ci.sh` — hosted CI status helper for release proof lanes

Bundle- and provider-owned scripts live under `external/` and crate fixtures;
they are not part of this directory's maintenance contract.
