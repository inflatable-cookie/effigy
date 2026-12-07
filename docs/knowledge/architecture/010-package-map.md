# Package Map


## Purpose

This is the live code-ownership map for Effigy's runtime/container core.

Use it when you need current module truth:

- which crate owns a subsystem
- which runner module owns a runtime seam
- which docs are current authority versus background design history

Do not use older design docs as the primary ownership source when this file
 says otherwise.

## Authority Boundary

Current authority surfaces:

- [000-overview.md](000-overview.md) for the short architecture frame
- this file for current crate and module ownership
- [container runtime contract](../contracts/005-container-runtime-contract.md)
  for longer-form container design background, not the live runtime ownership
  map
- [021-production-deployment-export-architecture.md](021-production-deployment-export-architecture.md)
  for deploy/export architecture
- `docs/knowledge/contracts/005-container-runtime-contract.md` for local runtime guarantees
- `docs/knowledge/contracts/009-execution-surface-convergence.md` for cross-surface
  execution responsibility rules
- `docs/knowledge/contracts/011-runtime-context-contract.md` for boot-time context and
  path authority
- `docs/knowledge/contracts/012-container-manager-contract.md` for backend manager
  ownership
- `docs/knowledge/contracts/013-task-execution-request-contract.md` for task request and
  resolved-plan ownership
- `docs/knowledge/contracts/014-artifact-substrate-contract.md` for artifact transport,
  staging, seed, and dump handoff ownership
- `docs/knowledge/contracts/015-runtime-operation-pipeline-contract.md` for the `g04`
  request/plan/report/adapter pipeline boundaries
- `docs/knowledge/contracts/037-explicit-catalog-membership-contract.md` for root-owned
  catalog membership, typed system mounts, and routing normalization
- `docs/knowledge/architecture/025-external-skill-task-execution.md` and
  `docs/knowledge/contracts/042-external-skill-task-runner-contract.md` for isolated
  external task-source and consumer-target ownership

## YAML dependency boundary

The root, catalog, containers, doctor, Rhai and runtime crates use the YAML
organization's maintained `yaml_serde` compatibility backend, named `serde_yaml`
in Cargo so existing call sites share the same `Value` and `Mapping` types.
Compose documents, pnpm workspace discovery and the Rhai YAML helpers retain
their existing data formats and error handling. The backend uses `libyaml-rs`;
this replaces the archived `unsafe-libyaml` dependency without an advisory
exception. It is not a claim that the third-party parser contains no unsafe code.

The `test:audit:yaml`, `check:audit:yaml` and `lint:audit:yaml` selectors cover
these callers. `deny.toml` remains the dependency policy authority.

## Enforced crate dependency layers

`qa:architecture:crate-dag` checks production dependencies and rejects cycles.
New workspace crates must be classified in `scripts/check-crate-dag.py` and
this map. Dependencies point down through these layers:

- **0 Foundation:** core, catalog, changelog, data, env, exec, json-schema,
  process, runtime-plan and state. These have no internal dependencies.
- **1 Primitives:** ui, context, deps, kernel, test-support, tui, cli and
  secrets. The only same-layer edges are kernel, cli and tui to ui, and
  secrets and test-support to kernel.
- **2 Manifest:** manifest, routing, scan, bootstrap and docs-policy. The
  latter four may depend on manifest, but not each other.
- **3 Task core and domains:** tasks and execution form the task core, with
  execution allowed to depend on tasks. Containers, release, rhai, managed and
  contracts are isolated domain peers above the task core.
- **4 Facades:** runtime, builtin, doctor and deploy may depend on lower layers,
  but not one another.

All names above carry the `effigy-` prefix. The retired `effigy-gateway` is
forbidden. Only the root crate consumes `barge-gateway`; its production Rust
references stay in `src/runner/gateway_client/`, `src/runner/gateway_command/`
and `src/bin/effigy.rs`. Among workspace crates only `effigy-containers` may
depend on `barge-containers`. Dev dependencies are excluded from layering.

## Runner module boundaries

`qa:architecture:runner-boundaries` checks production references between
top-level `src/runner/` modules. `config/runner-boundaries.json` classifies
shared plumbing, command facades and core modules, and ratchets existing
non-plumbing edges. Remove an allowed edge when its last reference disappears;
new edges require an explicit baseline change. The gate excludes test-only code.

## Runner JSON contracts

`qa:architecture:json-contracts` checks production `src/runner/` JSON. Every
`effigy.<name>.v<N>` schema literal must be indexed in
`docs/knowledge/contracts/json-schema-index.json`, or listed in
`config/json-contracts-ratchet.json` as an internal wire format or as an
unindexed CLI schema. Hand-built `json!(` and `.as_object_mut()` payloads are
ratcheted per file. Build new `--json` output as a `#[derive(Serialize)]`
payload struct, and index a schema once a contract doc covers it: an entry
moves out of the ratchet when it is indexed. The gate excludes test-only code.

## Workspace Crates

### Surface and presentation

| Crate | Responsibility |
| --- | --- |
| `effigy` | top-level binary/library crate; wires CLI entry, runner orchestration, and TUI export surfaces |
| `effigy-cli` | CLI argument models, parse helpers, header/help/version presentation. Task and draft runs put the framed header on stderr so stdout stays the task payload |
| `effigy-ui` | renderer abstraction, theme, plain/JSON output helpers |
| `effigy-tui` | reusable TUI runtime and multiprocess terminal UI building blocks |

### Task, manifest, and routing model

| Crate | Responsibility |
| --- | --- |
| `effigy-manifest` | manifest model, composition, explicit catalog-member schema, typed system/workspace mounts, bundles, and deploy-model derivation inputs |
| `effigy-routing` | explicit catalog membership normalization, canonical member identity, catalog loading, selector routing, and task lookup order |
| `effigy-tasks` | shared task model and task-shape helpers |
| `effigy-builtin` | builtin task inventory and builtin-facing task helpers |
| `effigy-exec` | execution-binding model and routing helpers shared below the runner |
| `effigy-execution` | canonical task execution request, dispatch/preflight/binding summaries, surface, runtime-policy, environment-plan, and resolved-route model |
| `effigy-managed` | managed-run/task-plan support |
| `effigy-rhai` | Rhai integration and scripting support |

The serde types in `effigy-manifest` are the one source of truth for the shape
of `effigy.toml`. Its `schema` module generates the JSON Schema that
`effigy-json-schema` embeds and the
[manifest key reference](../../guides/086-manifest-key-reference.md);
`effigy manifest:schema:write` regenerates both and `effigy qa:docs` fails when
either drifts. Doctor takes shape findings from the loader's own grammar.
Hand-written deserializers name the shape they parse with `schema_from_shape!`,
serde aliases are repeated as `x-effigy-aliases`, and a parity test compares
every closed table with the keys the parser accepts. Cross-key rules stay in the
loader.

### Container and local runtime

| Crate | Responsibility |
| --- | --- |
| `effigy-context` | boot-time runtime context, cwd/repo target authority, optional external task-source identity, host facts, and container handoff capture |
| `effigy-containers` | effective container policy, scoped host maps, runtime ownership labels, labelled retirement planning, backend facade, compose assembly, typed system/workspace mount rendering, workspace mount rewrite, and lower-level container/runtime compatibility helpers |
| `effigy-catalog` | compiled baseline catalog, ordered catalog-source resolution, qualified names, fragment requirements, compose assembly inputs, and catalog schema |
| `effigy-runtime-plan` | typed runtime activation request, activation plan, readiness/alias/lease plan, and activation report substrate |
| `effigy-runtime` | runtime metadata, data/read/write/shell adapter helpers, and manager-backed runtime IO wrappers |
| `effigy-process` | host process/runtime process primitives used by runner surfaces |
| `effigy-data` | data target resolution, seed/dump source normalization, artifact handoff planning, and database command rendering |
| `effigy-state` | the artifact substrate (artifact refs, OCI adapter, staging/apply/capture plans, metadata, and operation reports; folded in from `effigy-artifacts` in v0.15) plus the two path-display helpers deployment reports share; the layered state-stack model retired in v0.16 |

### Operator and policy domains

| Crate | Responsibility |
| --- | --- |
| `effigy-bootstrap` | bootstrap repo bring-up model and helpers |
| `effigy-deploy` | deployment model derivation, external provider-package resolution and Rhai phase execution, plan/status/history/export surfaces, and deploy report schemas |
| `effigy-release` | release orchestration helpers |
| `effigy-changelog` | changelog parsing, extraction, and release-note support |
| `effigy-contracts` | contract file loading, project `[contracts]` configuration, and contract-surface helpers |
| `effigy-json-schema` | the one JSON Schema (Draft 2020-12) validation engine and the published, generated `effigy.toml` schema; no Effigy dependencies, so `effigy-rhai` can depend on it ([055](../contracts/055-project-json-contract-validation-contract.md)) |
| `effigy-docs-policy` | docs checks and policy validation helpers; recursive walks skip generated `target/` and `node_modules/` at entry ([030](030-docs-check-source-traversal.md)) |
| `effigy-doctor` | doctor findings and diagnostics model |
| `effigy-env` | env-schema integration and env contract helpers |
| `effigy-deps` | machine-local dependency-link identities, Cargo/Bun inventory, Cargo and Bun planning/application/verification, observed status, and atomic desired-state stores |
| `effigy-scan` | repository scans used by doctor/policy surfaces |
| `effigy-core` | shared low-level primitives: build info, shell helpers, runtime-dir helpers (implicit `.effigy` / overlay ignore uses `$GIT_COMMON_DIR/info/exclude`, never `.gitignore`) |

## Top-Level Binary Surface

| Module | Responsibility |
| --- | --- |
| [`src/lib.rs`](../../../src/lib.rs) | library exports for CLI entry, JSON envelope helpers, and rendered version/header surfaces |
| [`src/cli/`](../../../src/cli) | CLI entrypoint, execution context, help/version dispatch, JSON envelope emission, parse-error rendering |
| [`src/runner/mod.rs`](../../../src/runner/mod.rs) | runner entry module and command-surface registration |

## Runner Ownership Map

### Command entry and target resolution

| Module | Responsibility |
| --- | --- |
| [`src/runner/entrypoints.rs`](../../../src/runner/entrypoints.rs) | top-level command dispatch into runner surfaces |
| [`src/runner/command_context/*`](../../../src/runner/command_context.rs) | context-backed cwd/repo helper wrappers, resolved-root semantics, embedded repo override handling; `command_context/cwd.rs` is the single owned `current_dir` fallback |
| [`src/runner/embedded_runner.rs`](../../../src/runner/embedded_runner.rs) | shared embedded command replay for Rhai, bootstrap, and builtin nested dispatch |

### Runtime/container activation

| Module | Responsibility |
| --- | --- |
| [`src/runner/runtime_session_context.rs`](../../../src/runner/runtime_session_context.rs) | typed runtime/session context for activation retention and public-workspace cleanup policy |
| [`src/runner/container_runtime.rs`](../../../src/runner/container_runtime.rs) | handoff marker and in-container recursion guard surface |
| [`src/runner/container_runtime_prep.rs`](../../../src/runner/container_runtime_prep/mod.rs) | side-effect adapter for `effigy-runtime-plan` activation stages: policy validation, running-state checks, mount prep, compose up, readiness, alias reconciliation, gateway readiness, and the command's environment hold |
| [`src/runner/environment.rs`](../../../src/runner/environment.rs) | the runner's handle on the environment reconciler (contract 053): transitions, holds and idle stop |
| [`crates/effigy-containers/src/environment.rs`](../../../crates/effigy-containers/src/environment.rs) | environment record, reconciler runs, hold API and backend seam |

### Execution surfaces

| Module | Responsibility |
| --- | --- |
| [`src/runner/execute/*`](../../../src/runner/execute.rs) | routed task execution, managed/deferred activation handoff, execution binding consumption, and `effigy-execution` request/dispatch-plan consumption |
| [`src/runner/owned_children.rs`](../../../src/runner/owned_children.rs) | shared signal forwarding for registered child groups (heavy-run scope and isolated sequence/managed waits); Unix process-group spawn and timeout reap for in-process sequence shells and managed lifecycle cleanup |
| [`src/runner/skill_command.rs`](../../../src/runner/skill_command.rs) | explicit external task-source resolution, isolated inventory/run preflight, host-only rejection, and source/target evidence rendering |
| [`src/runner/exec_command/mod.rs`](../../../src/runner/exec_command/mod.rs) | `effigy exec` command surface and container exec dispatch over runtime activation and transport adapters |
| [`src/runner/exec_command/surface.rs`](../../../src/runner/exec_command/surface.rs) | dev-container and named-container selection for exec surfaces |
| [`src/runner/exec_command/transport/argv.rs`](../../../src/runner/exec_command/transport/argv.rs) | compose-exec argv owner: the arguments for a routed exec, an owned compose exec, and a verified container target, plus the parser that reads them back |
| [`src/runner/deferral/*`](../../../src/runner/deferral.rs) | deferral selection, tracing, and delegated runtime activation |
| [`src/runner/script_command.rs`](../../../src/runner/script_command/mod.rs) | Rhai-owned runner entry surface over captured runtime context and execution request helpers |

### Container operation and data surfaces

| Module | Responsibility |
| --- | --- |
| [`src/runner/container_command/*`](../../../src/runner/container_command/mod.rs) | container command-surface glue: parse resolved CLI model, call operation/runtime/data helpers, render operator output |
| [`src/runner/container_command/lifecycle.rs`](../../../src/runner/container_command/lifecycle.rs) | entrypoints; `lifecycle/` owns up, down, reset, status, stats, logs, shell and exec separately, with shared preparation, reporting and runtime integration effects |
| [`src/runner/container_command/hosts.rs`](../../../src/runner/container_command/hosts.rs) | effective host map for one checkout: declared and scoped HTTP/TCP names |
| [`src/runner/container_command/retire.rs`](../../../src/runner/container_command/retire.rs) | retirement over the backend's own ownership labels: containers, volumes, networks, gateway state |
| [`src/runner/container_command/data.rs`](../../../src/runner/container_command/data.rs) | container data command glue over `effigy-data`, `effigy-state::artifact`, and runtime IO adapters |
| [`src/runner/db_seed.rs`](../../../src/runner/db_seed.rs) | bootstrap and task-facing DB seed glue over `effigy-data` source normalization, artifact staging, and task execution requests |
| [`src/runner/state_command_artifact.rs`](../../../src/runner/state_command_artifact.rs) | `effigy state artifact` command glue over `effigy_state::artifact` refs, OCI transport, staging, and capture plans |
| [`src/runner/container_command/workspace_artifact_builder.rs`](../../../src/runner/container_command/workspace_artifact_builder.rs) | source-bound Linux builder staging and build adapter, including the Colima VM OOM-kill diagnostic read |

### Deploy surfaces

| Module | Responsibility |
| --- | --- |
| [`src/runner/deploy_command.rs`](../../../src/runner/deploy_command.rs) | thin runner adapter: resolves active repo root, supplies the Rhai script runner callback, and maps `DeployError` to `RunnerError` |
| [`crates/effigy-deploy/src/lib.rs`](../../../crates/effigy-deploy/src/lib.rs) | `deploy` dispatch only: one arm per subcommand, naming the module that answers it |
| [`crates/effigy-deploy/src/model/`](../../../crates/effigy-deploy/src/model/mod.rs) | managed deployment-model vocabulary: `deploy.model.v1` output, `[deploy.model]` manifest wire shapes, per-environment override merging and provenance, derivation, the closed runtime/backing-service mode sets, development-value suppression |
| [`crates/effigy-deploy/src/provider/`](../../../crates/effigy-deploy/src/provider/mod.rs) | external provider-package vocabulary: package identity and resolution, `provider.toml` descriptor, path/git source materialization and cache, Rhai phase invocation and its workspace, phase-report contract, phase context document |
| [`crates/effigy-deploy/src/plan.rs`](../../../crates/effigy-deploy/src/plan.rs), [`status.rs`](../../../crates/effigy-deploy/src/status.rs), [`export.rs`](../../../crates/effigy-deploy/src/export.rs) | the read and transaction command surfaces; `deploy model` and `deploy export` stay static derivation and export |
| [`crates/effigy-deploy/src/report.rs`](../../../crates/effigy-deploy/src/report.rs) | report schemas, active/latest/history path conventions, JSON read/write; `path_display` and `safe_path_component` come from `effigy-state` |
| [`crates/effigy-deploy/src/text.rs`](../../../crates/effigy-deploy/src/text.rs) | human-facing deploy rendering |

Report paths, JSON schemas and the provider context/report contracts are stable
across internal moves. Provider-specific live behavior, resource provisioning
and secret management stay outside Effigy core and outside these modules.

### Workspace/session ownership

| Module | Responsibility |
| --- | --- |
| [`src/runner/workspace_command/session.rs`](../../../src/runner/workspace_command/session.rs) | public workspace session lifecycle, ownership classification, shell-plus-cleanup combination |
| [`src/runner/workspace_command/provisioning.rs`](../../../src/runner/workspace_command/provisioning.rs) | workspace artifact install, permission-prep progress, linux workspace binary provisioning; `provisioning/guest_io.rs` owns guest-side compose exec argv and verified-guest filesystem/identity I/O |
| [`src/runner/workspace_command/permissions.rs`](../../../src/runner/workspace_command/permissions.rs) | resolved-user rust/cache permission prep, non-root write/lock verification, read-only doctor diagnosis; compose exec goes through the manager invocation plan |
| [`src/runner/workspace_command/permissions_gnu_accept.rs`](../../../src/runner/workspace_command/permissions_gnu_accept.rs) | private ignored GNU-findutils Colima acceptance fixture; not a production compose or raw-runtime adapter |
| [`src/runner/workspace_command/mod.rs`](../../../src/runner/workspace_command/mod.rs) | command-surface glue, workspace handoff shell, residual session helpers, shutdown/render helpers |
| [`src/runner/interactive_session.rs`](../../../src/runner/interactive_session.rs) | shared interactive ownership classification model |

### Gateway/runtime exposure

| Module | Responsibility |
| --- | --- |
| [`src/runner/container_command/gateway_registration.rs`](../../../src/runner/container_command/gateway_registration/mod.rs) | gateway route reconciliation, runtime target translation, route-table mutation, and Colima profile restart/reachability probing |
| [`src/runner/container_command/support.rs`](../../../src/runner/container_command/support.rs) | gateway/runtime support facade shared by lifecycle and runtime prep; `support/shared_compose.rs` owns shared-service compose argv and bounded exec capture, `support/shared_services.rs` owns shared-service bring-up |
| [`src/runner/gateway_command/*`](../../../src/runner/gateway_command/mod.rs) | operator gateway commands and Effigy host lifecycle |
| [`src/runner/gateway_client/*`](../../../src/runner/gateway_client/mod.rs) | desired routes, reconciliation and control client for Barge-owned `barge-gateway` |

### Failure model

| Module | Responsibility |
| --- | --- |
| [`src/runner/error.rs`](../../../src/runner/error.rs) | typed runner/runtime/container error families |
| [`src/runner/error/display.rs`](../../../src/runner/error/display.rs) | operator-facing rendering for runner errors |
| [`src/runner/error/rendered_output.rs`](../../../src/runner/error/rendered_output.rs) | rendered error payload helpers |

## Container Runtime Ownership Map

These are the current `effigy-containers` ownership seams that matter most to
 the runtime/container core.

| Module | Responsibility |
| --- | --- |
| [`crates/effigy-containers/src/lib.rs`](../../../crates/effigy-containers/src/lib.rs) | top-level exports and compatibility facade for policy, workspace, runtime, compose, exec, session, and report modules |
| [`crates/effigy-containers/src/policy/`](../../../crates/effigy-containers/src/policy/mod.rs) | effective policy model, loading, project-name shaping, validation, and inline workspace policy |
| [`crates/effigy-containers/src/policy_support.rs`](../../../crates/effigy-containers/src/policy_support.rs) | facade for generated-compose support |
| [`crates/effigy-containers/src/policy_support/generated_compose.rs`](../../../crates/effigy-containers/src/policy_support/generated_compose.rs) | typed generated-compose document, policy application over compose assembly, generated mount and env attachment |
| [`crates/effigy-containers/src/workspace.rs`](../../../crates/effigy-containers/src/workspace.rs) | workspace compatibility facade and top-level mount assembly |
| [`crates/effigy-containers/src/workspace/`](../../../crates/effigy-containers/src/workspace/) | host integration, library mounts, isolation mounts, compose path/volume rewrite, and workspace rust/cache ownership classification |
| [`crates/effigy-containers/src/runtime/`](../../../crates/effigy-containers/src/runtime/mod.rs) | runtime DNS override materialization and generated compose eject helpers |
| [`crates/effigy-containers/src/compose.rs`](../../../crates/effigy-containers/src/compose.rs) | lower-level compose backend compatibility wrappers and compose invocation argument building |
| [`crates/effigy-containers/src/exec.rs`](../../../crates/effigy-containers/src/exec.rs) | exec compatibility facade for process, parsing, Colima runtime, and runtime-inspection helpers |
| [`crates/effigy-containers/src/exec/`](../../../crates/effigy-containers/src/exec/) | process spawning/capture, runtime output parsing, Colima runtime repair, owned-service start after VM restart, and low-level runtime inspection helpers |
| [`crates/effigy-containers/src/session.rs`](../../../crates/effigy-containers/src/session.rs) | container-local Effigy invocation prefix and session-related shell helpers |
| [`crates/effigy-containers/src/report.rs`](../../../crates/effigy-containers/src/report.rs) | container command report rendering models |

## Runtime Operation Pipeline Crates

`g04` introduced small planning crates so runner modules describe intent instead
of owning every runtime/container decision locally.

| Crate | Main types | Responsibility |
| --- | --- | --- |
| [`effigy-runtime-plan`](../../../crates/effigy-runtime-plan/src/lib.rs) | `RuntimeActivationRequest`, `RuntimeActivationPlan`, `RuntimeReadinessPlan`, `RuntimeAliasPlan`, `RuntimeLeasePlan`, `RuntimeActivationReport` | Pure runtime activation planning and report shape. Side effects remain in runner/runtime adapters. |
| [`effigy-containers`](../../../crates/effigy-containers/src/lib.rs) | `ContainerManager`, `BackendId`, and captured exec requests | Canonical container-domain crate for backend selection, container lifecycle, read, exec, data, cache and volume operations, compose/runtime compatibility helpers, and workspace-aware container policy handling. |
| [`effigy-data`](../../../crates/effigy-data/src/lib.rs) | `DataTargetRef`, `ResolvedDataTarget`, `DataSeedPlan`, `DataDumpPlan`, `DatabaseCommandPlan`, `ArtifactDataHandoff` | Data seed/dump planning, logical target resolution, database command rendering, and artifact handoff normalization. |

## Artifact Substrate Ownership Map

The artifact substrate is the `effigy_state::artifact` module. It was the
standalone `effigy-artifacts` crate until v0.15 folded it into `effigy-state`
(Q-009), because `effigy-state` and the binary were its only consumers. v0.16
retired the layered state-stack model around it (`state plan|apply|capture|
history` and `[state.*]`), so `effigy-state` now holds the artifact substrate and
the display helpers deployment reports use; see
[deployment data workflows](../deployment-data-workflows.md).

| Module | Responsibility |
| --- | --- |
| [`crates/effigy-state/src/artifact/mod.rs`](../../../crates/effigy-state/src/artifact/mod.rs) | public module facade |
| [`crates/effigy-state/src/artifact/refs.rs`](../../../crates/effigy-state/src/artifact/refs.rs) | local/OCI source refs, source types, artifact kinds, and reference parsing |
| [`crates/effigy-state/src/artifact/metadata.rs`](../../../crates/effigy-state/src/artifact/metadata.rs) | artifact metadata schema and metadata builder |
| [`crates/effigy-state/src/artifact/staging.rs`](../../../crates/effigy-state/src/artifact/staging.rs) | local and pulled-OCI staging requests, reports, copy logic, kind inference, and metadata writes |
| [`crates/effigy-state/src/artifact/oci.rs`](../../../crates/effigy-state/src/artifact/oci.rs) | OCI request/report models, ORAS adapter, descriptor parsing, and ORAS failure remediation |
| [`crates/effigy-state/src/artifact/reports.rs`](../../../crates/effigy-state/src/artifact/reports.rs) | artifact operation report model and operation/result enums |
| [`crates/effigy-state/src/artifact/errors.rs`](../../../crates/effigy-state/src/artifact/errors.rs) | artifact ref, staging, and OCI error families |
| [`crates/effigy-state/src/artifact/util.rs`](../../../crates/effigy-state/src/artifact/util.rs) | private path, slug, digest, and redaction helpers |
| [`crates/effigy-state/src/artifact/tests.rs`](../../../crates/effigy-state/src/artifact/tests.rs) | artifact substrate tests |

Media/object-store work should build on this artifact substrate. It should not
reimplement OCI ref parsing, staging metadata, digest handling, or ORAS
redaction in runner/app code.

## Small Crate Boundary Posture

Small crates are not merge candidates by line count. They stay separate when
they own a stable public seam used by more than one shell surface or when they
protect dependency direction.

Current retained small-crate rationale:

| Crate | Keep / defer note |
| --- | --- |
| `effigy-core` | Keep. Bottom utility layer for build info, shell helpers, resolver helpers, and runtime-dir helpers. |
| `effigy-catalog` | Keep. Owns service-catalog sources, fragment requirements, schema and template assembly without pulling in runner, manifest, or CLI policy; callers locate source directories. |
| `effigy-changelog` | Keep. Owns changelog AST, parse, format, validate, and extract logic behind one reusable seam. |
| `effigy-exec` | Keep. Owns pure container-exec routing, cwd mapping, and alias logic without runtime side effects. |
| `effigy-routing` | Keep. Explicit catalog membership, selector routing, and catalog lookup order stay independent from CLI and runner orchestration. |
| `effigy-runtime-plan` | Keep. Pure activation request/plan/report model; small by design because side effects stay in runtime adapters. |
| `effigy-deps` | Keep. Shared dependency-link state and report owner consumed by command and doctor surfaces without importing either shell. |
| `effigy-process` | Keep. Host process primitives are reused across runner surfaces without importing container/runtime crates. |
| `effigy-ui` | Keep. Renderer abstraction and output primitives keep domain crates out of top-level CLI rendering details. |
| `effigy-tui` | Keep. Thin TUI-only composition boundary; intentionally tiny because the managed-run terminal and projection modules stay behind one crate-local seam. |

Current defer notes after the `g07.056` cleanup pass:

- `effigy-runtime` stays separate. It is a runtime-facing facade across read,
  write, session, shell, data, task-status, and signal flows, not a dead shim.
- `effigy-context` stays separate. It is still the typed captured-context owner
  used by several runner-facing paths.
- `effigy-doctor` stays separate. It is no longer a tiny library; it owns the
  doctor workflow and report model.
- `effigy-bootstrap` and `effigy-release` remain cleanup targets for future
  internal decomposition, not crate-merge candidates.

No small crate is currently a merge candidate on ownership grounds. Future
merge proposals must prove the boundary has no useful API, not just that the
crate has few lines.

## Runtime/Container Hardening Deltas

The current runtime/container architecture is not the same shape described by
 older modularization-era docs.

The important live hardening seams are now:

- typed runtime/session context instead of bootstrap-only env steering
- captured `effigy-context` authority instead of direct cwd/root rediscovery in
  new runner code
- `effigy-containers` facade for runner-facing backend selection and operation reports
- `effigy-execution` request builder for direct and embedded task plan
  construction
- `effigy-runtime-plan` activation requests/plans for runtime prep identity,
  lease policy, and report shape
- `effigy-data` seed/dump planning for DB targets, artifact handoff, and
  database command rendering
- `effigy-state::artifact` artifact transport/staging/capture substrate for OCI
  and local payloads
- typed generated-compose ownership instead of repeated YAML reparsing for the
  main generated policy seams
- explicit workspace session and provisioning owners instead of one mixed
  hotspot
- typed runtime/container error families instead of string-first translation as
  the dominant failure shape

Any architecture update that ignores those seams is stale on arrival.
