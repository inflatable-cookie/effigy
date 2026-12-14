# 025 - Deploy Provider Package Contract

Effigy deployment provider support must be portable. Core Effigy owns the
provider-neutral deployment transaction. Provider packages own provider-specific
export, checklist, validation, preflight, apply, and status behavior.

## Package Shape

A deploy provider package is a git, path, or OCI materialized directory with:

```text
provider.toml
scripts/
  checklist.rhai
  export.rhai
  validate.rhai
  preflight.rhai
  apply.rhai
  status.rhai
templates/
docs/
```

Only `provider.toml` is required. Scripts are optional and phase-scoped.
Missing scripts mean the phase is unsupported by that provider package.

## Provider Descriptor

```toml
[provider]
schema = "effigy.deploy-provider.v1"
name = "render"
display_name = "Render"
version = "0.1.0"

[capabilities]
checklist = "scripts/checklist.rhai"
export = "scripts/export.rhai"
validate = "scripts/validate.rhai"
preflight = "scripts/preflight.rhai"
apply = "scripts/apply.rhai"
status = "scripts/status.rhai"

[policy]
creates_projects = false
creates_services = false
creates_resources = false
creates_variables = false
creates_domains = false
prints_secret_values = false
```

Capability paths are provider-package-relative Rhai files.

## Consumer Config

Provider packages should be configured separately from environment selection:

```toml
[deploy.providers.render]
source = { type = "git", url = "git@github.com:inflatable-cookie/effigy-provider-render.git", ref = "main", rev = "0f3c9a4c1b7d2e8f5a6b3c9d0e1f2a3b4c5d6e7f" }

[deploy.uat]
state = "uat"
code_ref = "branch:main"

[deploy.uat.provider]
adapter = "render"
```

First-party provider packages are maintained in standalone repositories. Use
a Git source pinned to a commit for reproducible Effigy repo examples; a path
source is useful while developing against a local checkout:

```toml
[deploy.providers.render]
source = { type = "git", url = "git@github.com:inflatable-cookie/effigy-provider-render.git", ref = "main", rev = "<commit>" }
```

The provider name in `[deploy.<env>]` must resolve to a configured
`[deploy.providers.<name>]` package. v0.6.0 removes the built-in provider
adapter fallback; provider-specific behavior belongs in provider packages.
The implementation validates `path` and `git` provider package sources during
deploy planning. OCI provider package materialization is reserved for a later
slice.

### Pinned sources

`source.rev` pins a git provider package to a full commit SHA (40 hex
characters). `source.ref` may name a branch or tag alongside it or on its own.
With `rev` set:

- a cached checkout already at that commit is reused with no network access;
- `deploy plan` and `deploy export --plan` resolve only from the cache and
  refuse when it is missing or at another commit, naming the command that
  populates it;
- `deploy export` (without `--plan`) and `deploy status` fetch the pin when the
  cache does not hold it.

Without `rev`, the source is floating: `export`, `plan` and `status` warn that
the package is not reproducible, and the cache follows `ref` (default `main`).
`deploy apply` and `deploy redeploy` refuse in v0.15 before provider
resolution, so a floating ref can never be applied; a mutation-capable resolver
would refuse one outright.

### Offline previews

A preview never reaches the network. `deploy plan` and `deploy export --plan`
read the provider package from the existing cache and refuse, naming both
`effigy deploy export <provider> --path <dir>` (without `--plan`) and
`effigy deploy status <env>`, when the cache has no usable checkout. A preview
that needs a new pin therefore runs one of those commands first, deliberately.

### Provider provenance

Every provider-resolving deploy report records where the package came from:
`provider_provenance` carries `kind` (`path` or `git`), `url`, `requested_ref`,
`requested_rev`, `commit` and `resolution` (`path`, `cached` or `fetched`).
`effigy.deploy.export.v1`, `effigy.deploy.plan.v1` and
`effigy.deploy.status.v1` include it; the plan's `provider_preflight.checks`
also carries a `provider-source` check whose target is the resolved commit.
The provider context's `provider_package` block exposes `commit` and
`resolution` to provider scripts. `deploy model` is provider-neutral and
resolves no provider package, so it records no provider commit.

The context also names the environment: `env` is the selected
`[deploy.<env>]` name (`unscoped` when the project declares none), `model` is
that environment's resolved model (including `environment`, `provenance` and
`missing`), and `deploy` carries the environment's `state`, `code_ref`,
`release_policy` and `artifact_policy`. A provider package therefore cannot
silently use development values.

The phase workspace that carries the context and report files lives under
`<checkout>/.effigy/state/deploy/provider/<provider>/`, not the retired
`.effigy/runtime/` tree. It is removed when the phase ends, and a bounded sweep
removes leftovers from a crashed process after an hour.

## Execution Contract

Effigy invokes provider scripts with a versioned JSON context file and expects
a versioned JSON report through the provider Rhai surface.

Provider scripts read context with:

```rhai
let context = deploy::provider_context();
```

Provider scripts write their phase report with:

```rhai
deploy::provider_report(#{
    schema: "effigy.deploy-provider.report.v1",
    phase: "preflight",
    provider: "render",
    status: "planned",
    checks: [],
    warnings: [],
    blockers: [],
    files: [],
});
```

Effigy also exposes `deploy::provider_context_path()` and
`deploy::provider_report_path()` for scripts that need file paths directly.

Context schema:

```json
{
  "schema": "effigy.deploy-provider.context.v1",
  "phase": "preflight",
  "env": "uat",
  "provider": {
    "adapter": "render",
    "project_id": "prj-...",
    "environment_id": "env-...",
    "services": {
      "front": "srv-..."
    }
  },
  "provider_project": "example-app-uat",
  "provider_package": {
    "root": "/repo/.effigy/cache/providers/render",
    "name": "render",
    "display_name": "Render",
    "version": "0.1.0",
    "commit": "0f3c9a4c1b7d2e8f5a6b3c9d0e1f2a3b4c5d6e7f",
    "resolution": "cached"
  },
  "deploy": {
    "state": "uat",
    "code_ref": "branch:main",
    "release_policy": "optional",
    "artifact_policy": "digest-preferred"
  },
  "export_path": "/repo/infra/render",
  "plan": true
}
```

Report schema:

```json
{
  "schema": "effigy.deploy-provider.report.v1",
  "phase": "preflight",
  "provider": "render",
  "status": "planned",
  "checks": [],
  "warnings": [],
  "blockers": [],
  "files": []
}
```

Allowed report `status` values are phase-bounded:

- `preflight`: `planned`, `ok`, `warning`, `blocked`, `failed`, `skipped`
- `apply`: `succeeded`, `failed`, `skipped`
- `status`: `planned`, `ok`, `warning`, `blocked`, `failed`, `skipped`
- `export`: `planned`, `succeeded`, `warning`, `failed`, `skipped`

Allowed check `status` values:

- `planned`
- `ok`
- `warning`
- `blocked`
- `succeeded`
- `failed`
- `skipped`

Unknown report or check statuses are rejected during provider report parsing.

Provider scripts must not invent Effigy transaction state. They can add
provider evidence, warnings, blockers, generated files, and operation reports.
Core Effigy remains responsible for final report persistence and command
success/failure semantics.

`deploy plan` runs provider-package `preflight.rhai` when declared. Effigy
merges reported `checks` into `provider_preflight.checks`, converts
warnings/files into provider checks, and blocks the plan when the provider
report returns blockers or a non-progress status without explicit blockers.

In v0.15, `deploy apply` and `deploy redeploy` are not yet supported and refuse
before provider loading, even with `--yes`. A declared `apply.rhai` capability
remains readable for config compatibility but is never invoked by these
commands. No deployment or success report is produced. The full execution
design is in Queue's deploy lane (Q-003); see the
[deployment guide](../../guides/074-deployment-guide.md).

`deploy status` runs provider-package `status.rhai` when the deploy environment
and provider package can be resolved, and includes the returned provider report
as `provider_status` in `effigy.deploy.status.v1`. Provider resolution or
status failures are warnings, as are unreadable or corrupt deploy history files;
both JSON and text reports show those warnings.

## Safety Rules

Provider packages must default to read-only planning.

Plan-mode phases (`preflight`, and `export` when `--plan` is set) run with no
secret access at all. Effigy resolves no secret targets and reads neither the
manifest's secret declarations nor the vault, so a provider script that asks
for a secret fails. The failure names the phase and the secret, for example
`secret `DATABASE_URL` is unavailable: deploy provider `render` preflight phase
runs in plan mode and receives no secret values`. It never contains a value.
Provider scripts that need secrets must run outside plan mode, where the
`deploy` secret target applies.

For future execution, mutating phases require an explicit `--yes` gate from
core Effigy; v0.15 grants no apply/redeploy mutation approval. Provider
scripts must receive the approved mutation mode in context; they must not infer
approval from environment variables or TTY state.

Provider packages must never:

- print secret values
- write secret values into reports
- create projects, services, resources, variables, or domains unless their
  descriptor policy explicitly allows that capability and core Effigy passed a
  mutating approval
- silently select fallback projects or services
- perform database rollback

Secrets are referenced by name and provenance only. Secret values come from
operator-owned inputs, not committed provider config.

## Rhai Surface Requirements

Core Effigy must expose enough Rhai API for provider packages to avoid shell
glue:

- runtime context: repo root, invocation cwd, catalog root
- provider context/report helpers under `deploy::*`
- JSON/TOML/YAML read/write helpers
- template rendering or deterministic text file writing
- HTTP helpers with redaction support
- process helpers for provider CLIs with redacted output capture
- report writing helpers
- path helpers scoped to provider root and repo root
- deploy context helpers for phase, model, plan, state, artifacts, and secrets

When a provider script needs a shell escape or raw env secret lookup, that is a
signal to widen the typed Rhai surface before making the provider package
canonical.

## Core Boundary

Provider-specific behavior belongs in provider packages. Core Effigy should
keep provider dispatch, context/report validation, transaction persistence, and
safety gates generic.
