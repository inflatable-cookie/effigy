# Effigy

Effigy is a Rust task runner for monorepos. Its CLI and `effigy.toml` give agents and humans one predictable surface for tasks, tests, local systems, diagnostics, and release checks. Keep routing explicit and JSON output stable.

## Where things live

- Docs entry point: `docs/README.md`
- Current knowledge: `docs/knowledge/README.md`
- Open questions: `docs/knowledge/questions.md`
- User documentation: `docs/guides/README.md`

The plan (lanes, their documents and their order), leads, papercuts, brief drafts, tasks and status live in Nucleus. Read what's next with `plan.get` (see the Nucleus skill). The repository holds product knowledge and code.

## Commands

- `rg` and the docs index (`docs/README.md`) for code and documentation understanding.
- `effigy tasks` for selector inventory; `effigy doctor` for routing or health ambiguity.
- `effigy test --plan` when test selection matters; narrow Effigy selectors for task validation.
- Run individual tests with `effigy test:focused -- <nextest filter args>`. Every `package(...)` in the filter needs `-p <package>` (or `--workspace`): `test:focused` refuses an unscoped one before building, because an unscoped run silently skips that package's tests (`docs/guides/013-testing-orchestration.md`). It goes through Oxide. Don't use `effigy test -- -E …` or raw `cargo` for that: they build with plain Cargo into `target`, which lands unmanaged in Oxide's outputs (Oxide Supervisor, at Tom's request, 2026-10-25).
- Install this checkout's `effigy` with `effigy install:local`; it builds through `oxide build --bin effigy`. With no Effigy installed at all, `cargo run --bin effigy -- install:local` bootstraps the install.
- The old `cargo qa`, `qa-docs`, `qa-json`, `qa-json-ci`, `qa-release` and `prepush-ci` aliases are gone: a Cargo alias either needs unsupported `!sh` syntax or makes plain Cargo compile Effigy's dependency graph first. Use the tasks they selected - `effigy qa:gates`, `effigy qa:docs`, `effigy qa:json`, `effigy qa:json:ci`, `effigy release gates`, `effigy prepush:ci`.

## Guardrails

- Use the current checkout. Do not add a current-directory `--repo` override.
- Do not change `.github/workflows/` or start a release without explicit human instruction. Never bypass release gates or re-tag a failed release.
- Do not add package scripts that re-export Effigy tasks.
- Update the owning knowledge file when product truth changes. Record operator rulings there before handing over.
- Dispatch product implementation and retirement work as Nucleus tasks with approved briefs. Chatterbox owns planning and knowledge maintenance.
- Tom's standing authority (2026-09-30): "You have blanket approval from me, you don't need to keep asking." Chatterbox may brief, approve and dispatch bounded work within the agreed Effigy plan without asking per task. Preserve independent review, CI, prerequisites and closeout. Escalate material direction changes or actions outside the plan; the explicit workflow, release and destructive host-cleanup boundaries still apply.
- File small recurring friction with Nucleus `papercut.add`; record unplanned ideas and observations with `lead.add`.
- Add user-facing changes as one fragment under `changelog.d/`, named `<task-number>-<slug>.<type>.md` with one paragraph and type `added`, `changed`, `fixed`, `removed` or `security`. Never edit `CHANGELOG.md` `[Unreleased]` directly; release prepare folds the fragments.

## Keep working

Context compaction is automatic. Never stop, block or hand off because your context is long or was compacted (Tom, 2026-10-22). Keep committed, pushed progress and carry on. Block only for a real decision or an external blocker the brief names.

## Validate

Workers run the changed-code tests, compile the touched targets, and run docs checks when docs changed, once. Briefs name those targeted Effigy selectors. Then open the PR and report; no whole suites or repeat passes. Reviewers read the diff, run the same targeted checks, and exercise the behavior. A re-review checks only the change since the last reviewed head, plus the targeted checks for that change. A base that has moved on is not a content finding. Anyone who starts fixture processes stops them by recorded PID, and removes the fixture, before reporting. Hosted CI is not a task gate (Tom, 2026-10-20). Workers and reviewers don't wait for it or hold a PR for it. A task merges once the targeted checks for its change pass. Hosted failures outside the change are noted in the PR and fixed holistically at milestone QA.

The planner runs milestone full QA on `main` as an ordinary report-only Nucleus task (brief frontmatter `queue.reportOnly: true` and `queue.reportLane`), reads its report in the lane document, and briefs fixes for failures. Do not configure a per-task Nucleus validation command.

Run validation through Effigy selectors, not raw Cargo, Bun, or Vitest commands. **Run selectors with the installed `effigy`** (Tom, 2026-10-22). It's a `install:local` install of current main and reads this checkout's config. An installed `effigy` runs a check in a newer checkout as itself, not as that checkout's build, so validate this checkout's checks with the checkout binary's absolute path. Don't build Effigy just to run a selector: tests build what they test. When your change alters config parsing, selector syntax or the task runner, build your binary once per head (`oxide build --bin effigy`) and run those checks with the checkout binary's absolute path (`"$(pwd)/target/debug/effigy"`); a host admission hook that resolves the admitted image from the process argv cannot resolve a relative `./target/...` against its own cwd, and refuses the run as an unidentifiable workload, so reuse the absolute path until you edit source again. Run independent selectors one after another in a single shell command. Selectors run Cargo through `scripts/oxide-selector.sh`, so Rust intermediates land in Oxide's shared slot pool instead of `target/`; a wrapper that runs Cargo itself goes through `oxide exec -- <tool>`, and every route still on plain Cargo is recorded with its rule and reason in `docs/knowledge/cargo-routes.md` (`effigy qa:docs:cargo-routes` fails on an unrecorded one). There is no per-selector plain-Cargo escape: the one escape is `EFFIGY_OXIDE_ESCAPE=cargo effigy <selector>`, which runs that selector's Cargo command exactly as written; beyond it, run `cargo` by hand. During an Oxide outage the machine-wide switch is `[programs.oxide] fallback = "cargo"` with `force = true` in `~/.effigy/config.toml` (Effigy's per-program fallback; Tom's config carries it with `force = false`). The escapes are for a named, recorded need, not a fallback: if Oxide refuses a build, report its exact failure to the task owner instead of switching to plain Cargo, which writes a checkout-local `target/` to the internal SSD (Oxide planner advisory, 2026-10-25). Selectors now pass the real Oxide pool through themselves; a harness that runs `oxide` directly under a private HOME must still pass `OXIDE_POOL` through from the real environment first (from `OXIDE_POOL`, or the first `pool:` line of `oxide status` under the real HOME). Otherwise Oxide creates a cold pool on the internal SSD under the fake HOME. Ad-hoc scratch (probes, logs, packets, throwaway fixtures you create by hand) gets a root from `barge scratch new --label <what>` and is released with `barge scratch done <path>` when you finish; fall back to the run's `TMPDIR` only when Barge is not installed. When a worker runs inside an already-assigned pinned Nucleus/Barge scratch root, it removes its own fixture subdirectories before reporting and leaves the pinned run root for Nucleus to release rather than calling `barge scratch done` on it. Never hand-make a loose folder at a drive root, in `~`, or directly in a scratch area (on Tom's Mac that is `/Volumes/Stash/scratch`, where hand-made folders are flagged as stragglers; forgotten Barge roots expire on their own). Machine-specific scratch paths live in Nucleus Storage settings, never in committed repository docs. Record background exit codes. Stop only processes you started, using their recorded PIDs or process groups; never use pattern kills (`pkill -f`, `killall`, or `pgrep` piped into `kill`).

<!-- oxide:begin -->
<!-- oxide:workspaces: . -->
## Rust commands: use `oxide`

Covers Cargo workspaces `.`, relative to this file's folder.

- Write `oxide` wherever you would write `cargo`: `oxide check`, `oxide test`, `oxide run -- <args>`, `oxide add <crate>`.
- Profiles: `quick` (default), `--profile debug` for a debugger, `--release`. Oxide places build output, so it refuses `--target-dir`.
- A tool that runs Cargo itself (Tauri CLI, npm or bun scripts): `oxide exec -- <command>`.
- A `waiting for …` line means another build holds a slot; let it wait. `oxide status` shows the pool, slots and waits.
- Use `oxide clean`, not `cargo clean`.

Managed by `oxide init`; edits between these markers are replaced.
<!-- oxide:end -->
