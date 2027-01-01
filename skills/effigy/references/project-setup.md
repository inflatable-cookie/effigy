# Project Setup

Use this page when a project has no `effigy.toml`, or has only a placeholder.
Write a working manifest for the project's real everyday tasks instead of
running `effigy init`: init emits a placeholder `ping` task and ignores the
project's own scripts. Finish with a small manifest you checked, not a model of
every tool in the repository.

## 1. Read what the project already does

Inspect the files that already own commands:

- `package.json` scripts, and the lockfile to see which JS package manager is used
- `Cargo.toml` and any `[workspace]` members
- `composer.json` scripts
- `Makefile`, `justfile`, `Taskfile`, or `pyproject.toml` task definitions
- CI workflow steps (read them; do not edit `.github/workflows/`)
- `README.md` and any existing `AGENTS.md`

Pick the commands people and CI actually run every day. Keep their arguments
and working directory. Note any nested app or service with its own package,
Cargo, or Composer file and its own everyday commands. If `effigy.toml`
already exists, edit it rather than overwriting it.

## 2. Write `effigy.toml`

Name the catalog and define the everyday tasks that really exist. Most
projects need `dev` and `build`; add `lint`, `typecheck`, or other tasks only
when the project has those commands. Each task should call the project's own
command (`npm run ...`, `cargo ...`, `make ...`, or the project script), not a
new wrapper.

- `test` is always Effigy's built-in test orchestrator. Never define
  `[tasks].test`; configure tests with detection or `[test.suites]` in step 3.
- Do not add `package.json` scripts that call Effigy back.
- Use `{args}` when a task should forward arguments, for example
  `lint = "npm run lint -- {args}"`.

Minimal shape:

```toml
[catalog]
alias = "app"

[tasks]
dev = "npm run dev"
build = "npm run build"
```

## 3. Use built-in test detection first

Run `effigy test --plan` and read the selected command.

Built-in `test` detects:

1. Vitest from `package.json` (dependency or script evidence) or a
   `vitest.config.*` / Vite `test` block;
2. Cargo nextest when a `Cargo.toml` exists and `cargo-nextest` is on PATH,
   otherwise `cargo test`. A root `[workspace]` selects the whole workspace.

Set `[package_manager] js = "npm"` (or `bun` / `pnpm`) when the project uses
that manager; it makes detected Vitest run as `npx vitest run`, `bun x vitest
run`, or `pnpm exec vitest run`.

Add `[test.suites]` only when detection has no runner or would run the wrong
command for this repository. Point the suite at the project's own test command:

```toml
[test.suites]
unit = "npm test"
```

If a project has no detectable runner and no suites, `effigy test --plan`
fails with ``Task `test` is not defined``; that means it needs a named suite.
Use `default = false` for a focused suite you do not want on the default board.

## 4. Add optional surfaces only when the project needs them

Do not add these speculatively:

- **Nested projects** — when a nested app or service has its own everyday
  commands, repeat steps 2–3 inside its directory to write its own
  `effigy.toml`, then declare it in the root manifest under
  `[catalog.members]` (for example `web = "apps/web"`). A child manifest is
  ignored until the root declares it; nothing walks the tree. See
  [task routing and catalog membership](https://github.com/inflatable-cookie/effigy/blob/main/docs/guides/016-task-routing-precedence.md).
- **Containers and dev systems** — only when the project needs a
  container-managed stack, services, or workspace. See the
  [container guide](https://github.com/inflatable-cookie/effigy/blob/main/docs/guides/063-container-system-guide.md).
- **Secrets** — only for values that grant access (database URLs with
  credentials, tokens, signing keys), not ports, hostnames, or flags. See the
  [secrets and vault guide](https://github.com/inflatable-cookie/effigy/blob/main/docs/guides/075-secrets-and-vault-guide.md).
- **Bundles** — only when the project consumes a shared manifest bundle. See
  [external bundle adoption](https://github.com/inflatable-cookie/effigy/blob/main/docs/guides/065-external-bundle-adoption.md).

## 5. Check it before handing over

From the project root — and from each nested member you added — run:

```sh
effigy tasks
effigy doctor
effigy test --plan
```

Confirm:

- `effigy tasks` lists the tasks you wrote and the expected catalog/members.
- `effigy doctor` reports no structural findings. Fix errors before continuing.
- `effigy test --plan` shows the real test command(s) and executes nothing.

Then run each safe task for real. Usually that means `effigy build` and
`effigy test`, plus any other finite tasks you declared. For a long-running
`dev`, start it only long enough to confirm it reaches its normal ready
output, then stop only the process you started and record its PID. If it needs
services or credentials you do not have, skip the run and say so. Do not leave
background processes running.

## 6. Leave a short note in the project

Add a short section to the existing `AGENTS.md` (or `README.md` when there is
no `AGENTS.md`), without replacing or rewriting what is already there. Name the
main commands and point at `effigy.toml`. For example:

```markdown
## Effigy

Project tasks run through Effigy: `effigy dev`, `effigy build`, and
`effigy test` (built-in). See `effigy.toml`.
```

## 7. Tell the user what you set up and left out

Report briefly:

- the tasks and test route you wrote, and the commands they call;
- which checks passed and which safe tasks ran;
- what you left out and why (for example nested members, containers, secrets,
  bundles, or a `dev` run that needs an unavailable service).

## Complete examples

### JavaScript project

`package.json` scripts:

```json
{
  "name": "web",
  "private": true,
  "scripts": {
    "dev": "node src/server.js",
    "build": "node scripts/build.js",
    "test": "node --test test/"
  }
}
```

`effigy.toml`:

```toml
[catalog]
alias = "web"

[tasks]
dev = "npm run dev"
build = "npm run build"

[test.suites]
unit = "npm test"
```

Node's built-in test runner is not one of Effigy's detected runners, so this
example declares the suite. A Vitest project would omit `[test.suites]` and let
built-in detection plan its test command.

### Rust workspace

`Cargo.toml` (workspace root):

```toml
[workspace]
members = ["crates/app"]
resolver = "2"
```

`effigy.toml`:

```toml
[catalog]
alias = "store"

[tasks]
dev = "cargo run -p app"
build = "cargo build --workspace"
```

Built-in `test` detects Cargo and selects the full workspace, so no
`[test.suites]` entry is needed.
