# 086 - Manifest Key Reference

<!-- Generated from the serde manifest model. Do not edit by hand: change the
     Rust types, then run `effigy manifest:schema:write`. -->

Every key `effigy.toml` accepts, generated from the types the loader parses.
For patterns and examples, use the
[manifest cookbook](022-manifest-cookbook.md). Editors and validators can use
the [JSON Schema](../../crates/effigy-json-schema/schemas/effigy.manifest.schema.json).

The tables describe shape after includes and bundle defaults are composed.
Rules that span keys are enforced by the loader. `<name>` stands for a key you
choose and `[]` for a list item.

## Top level

| Key | Value | Notes |
| --- | --- | --- |
| `bootstrap` | table ([BootstrapConfig](#bootstrapconfig)) | What `effigy bootstrap` prepares and starts. |
| `bundle` | table ([BundleConfig](#bundleconfig)) | The bundle that supplies manifest defaults. |
| `catalog` | table ([Catalog](#catalog)) | This catalog's alias, members and external sources. |
| `containers` | table ([ContainersConfig](#containersconfig)) | Container environments. |
| `contracts` | table ([ContractsConfig](#contractsconfig)) | The project's own JSON contract paths. |
| `data` | table ([DataConfig](#dataconfig)) | Named database targets for data commands. |
| `defer` | table ([Defer](#defer)) | Where selectors this catalog does not define are sent. |
| `demos` | any value | Retired. Removed in v0.15. Loads and is ignored. |
| `deploy` | table | Raw `[deploy...]` tables retained for compatibility; `[deploy.model]` is read only for dev route ownership. |
| `distribution` | any value | Retired. Removed in v0.15. Loads and is ignored. |
| `docs_policy` | table ([DocsPolicyConfig](#docspolicyconfig)) | Documentation indexes and cross-repository sharing. |
| `env` | table of (string or list of table of string) | Reusable env entries for run-array directives (`{ env = "<name>" }` or `{ env = "<catalog-path>/<name>" }`). Missing named entries fall back to process env, then `<catalog-root>/.env`. |
| `env_schema` | table ([EnvSchemaConfig](#envschemaconfig)) | Env schema resolution for task environments. |
| `isolation` | table ([IsolationConfig](#isolationconfig)) | Paths kept separate for each isolated workspace. |
| `manifest` | table ([CompositionSection](#compositionsection)) | Composition: other files to include and version bounds. |
| `package_manager` | table ([PackageManagerConfig](#packagemanagerconfig)) | Preferred package managers. |
| `qa` | table ([QaSection](#qasection)) | Maintained bounded QA groups keyed under `[qa.groups.<name>]` (contract 051). Selected only through the explicit `tasks qa-group` surfaces; never task aliases and never implicit discovery. |
| `release` | table ([ReleaseConfig](#releaseconfig)) | Release identities, gates, artifacts and targets. |
| `scan` | table ([ScanConfig](#scanconfig)) | Built-in repository scanners. |
| `secrets` | table ([SecretsConfig](#secretsconfig)) | Declared secrets and the backend that holds them. |
| `shell` | any value | Retired. Removed in v0.15. Loads and is ignored. |
| `sources` | table of table ([PinnedSourceConfig](#pinnedsourceconfig)) | Pinned extra sources acquired beside this checkout (contract 020). Declared as `[sources.<name>]`; replaces the removed `[bootstrap].children`. |
| `systems` | table ([SystemsConfig](#systemsconfig)) | Systems and the workspaces tasks run in. |
| `task_defaults` | table ([TaskDefaultsConfig](#taskdefaultsconfig)) | Optional defaults applied to tasks defined in this manifest only. |
| `tasks` | table of (string or list of (string or table ([ManagedRunStepTable](#managedrunsteptable)) or table ([ParallelStep](#parallelstep))) or table ([Task](#task)) or table ([InlineTaskDefinitionShorthand](#inlinetaskdefinitionshorthand)) or table ([ManagedRunStepTableShorthand](#managedrunsteptableshorthand))) | Compact task command mappings: tasks by selector name. |
| `test` | table ([TestConfig](#testconfig)) | Suites and settings for the built-in `effigy test`. |

## BootstrapConfig

At `bootstrap`.

| Key | Value | Notes |
| --- | --- | --- |
| `seed` | list of string | Ordered optional seeding selectors run after setup. |
| `setup` | list of string | Ordered task selectors run after the checkout, its sources and its submodules are ready. |
| `start` | string | The one task selector started last unless `--no-start` is passed. |
| `submodules` | boolean | Recursively initialise submodules at their recorded commits. Default `false`. |

## BundleConfig

At `bundle`.

Optional top-level bundle resolver for repo-local, git-hosted, or OCI-hosted manifest presets; bundle-defined inputs depend on the selected preset.

| Key | Value | Notes |
| --- | --- | --- |
| `base` | table ([BundleBase](#bundlebase)) | Where the bundle comes from: a path, git, or oci base. |
| `update` | `"auto"` or `"manual"` | How Prepare paths treat a pin that is behind its declaration or upstream: auto (default) or manual. |
| `<name>` | any value | Further keys are passed through. |

## Catalog

At `catalog`.

| Key | Value | Notes |
| --- | --- | --- |
| `alias` | string | Catalog alias used as the selector prefix for this catalog. |
| `graph` | any value | Retired. Removed in v0.15. Loads and is ignored. |
| `members` | table of string | Child catalogs included as workspace members. |
| `sources` | table of table ([CatalogSourceConfig](#catalogsourceconfig)) | External catalog sources acquired beside this checkout. |

## ContainersConfig

At `containers`.

Optional named container environments for Colima-backed web/dev stacks.

| Key | Value | Notes |
| --- | --- | --- |
| `default` | string | Default container environment name. |
| `<name>` | table ([ContainerConfig](#containerconfig)) | One named container environment. |

## ContractsConfig

At `contracts`.

| Key | Value | Notes |
| --- | --- | --- |
| `schema_index` | string | Project-relative path to the JSON schema index. |
| `selection_contract` | string | Project-relative path to the selection payload contract. |

## DataConfig

At `data`.

| Key | Value | Notes |
| --- | --- | --- |
| `targets` | table of table ([DataTargetConfig](#datatargetconfig)) | Named database targets, keyed by target name. |

## Defer

At `defer`.

| Key | Value | Notes |
| --- | --- | --- |
| `builtins` | list of string | Optional built-in command families that should bypass Effigy's built-in implementation. |
| `run` (required) | string | Fallback command for unresolved task requests. |
| `run_in` | `"host"` or `"container"` or `"either"` | Optional task execution routing: host, container, or either (default). |

## DocsPolicyConfig

At `docs_policy`.

| Key | Value | Notes |
| --- | --- | --- |
| `graph` | any value | Retired. Retired in v0.16 (delivery D1): the repository-defined documentation graph. Accepted only so an older manifest still loads; nothing reads it and validation names it once so the owner can delete the table. Default `false`. |
| `indexes` | table of table ([DocsPolicyIndexConfig](#docspolicyindexconfig)) | Repository-owned docs indexes an agent reads first. |
| `next_actions` | table of table ([DocsPolicyNextActionConfig](#docspolicynextactionconfig)) | Next-action policy tables. |
| `sources` | any value | Retired. Removed in v0.16. Loads and is ignored. |

## EnvSchemaConfig

At `env_schema`.

Env schema resolution for task environments.

| Key | Value | Notes |
| --- | --- | --- |
| `enabled` | boolean | Enable env schema resolution; `false` skips it unless a command-line schema override is supplied. |
| `exec_timeout` | integer | Timeout in seconds for commands run by env schema resolution (default 30; minimum 1). |
| `schema` | string | Env schema file path relative to the catalog root; defaults to `.env.schema`. |

## IsolationConfig

At `isolation`.

| Key | Value | Notes |
| --- | --- | --- |
| `paths` | list of string | Paths kept separate for each isolated workspace. |

## CompositionSection

At `manifest`.

| Key | Value | Notes |
| --- | --- | --- |
| `extend` | list of string | Files applied over the composed manifest. |
| `include` | list of (string or table ([IncludeDirective](#includedirective))) | Ordered partial-manifest fragments resolved relative to the including file. |
| `maximum_effigy_version` | string | Newest Effigy version the bundle declares support for. |
| `minimum_effigy_version` | string | Optional binary floor for this manifest fragment and anything that includes it. |

## PackageManagerConfig

At `package_manager`.

| Key | Value | Notes |
| --- | --- | --- |
| `js` | `"bun"` or `"pnpm"` or `"npm"` or `"direct"` | Preferred JS/TS package manager for built-in test runners. |

## QaSection

At `qa`.

Bounded QA groups (contract 051).

| Key | Value | Notes |
| --- | --- | --- |
| `groups` | table of table ([QaGroupTable](#qagrouptable)) | Maintained QA groups keyed by group name. |

## ReleaseConfig

At `release`.

One `[release]` table (contract 054 §4).

| Key | Value | Notes |
| --- | --- | --- |
| `approve` | list of string | Stage boundaries that stop the Run for approval. `null` (the key is absent) means the §10 ruling 3 default: `publish` when any target is not a `tag` target, nothing otherwise. An explicit empty list means never. |
| `artifacts` | table of table ([ReleaseArtifactConfig](#releaseartifactconfig)) | Build artifacts recorded by certify and carried by every target. |
| `changelog` | string | Changelog path for the shorthand identity; defaults to `CHANGELOG.md`. |
| `gates` | table of (string or table ([ReleaseGateDetails](#releasegatedetails))) | Release gates keyed by name: a shell command string or a table with command/task and stage. |
| `identities` | table of table ([ReleaseIdentityConfig](#releaseidentityconfig)) | Named identities (contract 054 §4.2, §4.3). Absent or empty means the shorthand's single identity. |
| `initial_tag_current_version` | boolean | Use the current version for the initial tag instead of bumping it. Also accepts `initial-tag-current-version`. |
| `pre_1_0` | boolean | Treat the shorthand identity as pre-1.0 for version bump rules. Also accepts `pre-1-0`. |
| `sync_files` | list of string | Files that carry the identity's version and are updated together with the version file. Also accepts `sync-files`. |
| `tag_format` | string | Tag template with `{version}` placeholder; defaults to `v{version}`. Also accepts `tag-format`. |
| `targets` | table of table ([ReleaseTargetConfig](#releasetargetconfig)) | Publish destinations, in declared order (contract 054 §4.2). |
| `version_file` | string | File carrying the single identity's version; the shorthand sets `kind = "semver"`. Also accepts `version-file`. |
| `version_path` | string | Dotted path to the version inside `version_file` when it is not at the root. Also accepts `version-path`. |

## ScanConfig

At `scan`.

| Key | Value | Notes |
| --- | --- | --- |
| `attention_markers` | any value | Retired. `[scan.attention_markers]` is ignored; search markers with `rg -n 'TODO\|FIXME' <path>` instead |
| `boundary_violations` | any value | Retired. `[scan.boundary_violations]` is ignored; the graph-backed boundary layers are gone and have no replacement |
| `comment_ratio` | any value | Retired. `[scan.comment_ratio]` is ignored; the scanner was removed and has no replacement |
| `dead_code` | any value | Retired. `[scan.dead_code]` is ignored; the graph-backed scanner is gone and has no replacement |
| `duplicate_blocks` | table ([DuplicateBlocksConfig](#duplicateblocksconfig)) | Duplicate-block scanner thresholds use normalized code-only line spans. |
| `generated_assets` | any value | Retired. `[scan.generated_assets]` is ignored; keep bulky generated output out of versioned paths with `.gitignore` |
| `generated_in_src` | any value | Retired. `[scan.generated_in_src]` is ignored; keep generated output outside source trees |
| `god_files` | table ([GodFilesConfig](#godfilesconfig)) | Oversized code-file scanner thresholds use code-only lines. |
| `stale_suppressions` | any value | Retired. `[scan.stale_suppressions]` is ignored; let each tool report its own unused suppressions |
| `validation_gaps` | any value | Retired. `[scan.validation_gaps]` is ignored; use `effigy test --plan` to choose tests for changed files |

## SecretsConfig

At `secrets`.

Secret declarations with consumer targets (tasks, containers, rhai, deploy, state, artifacts).

| Key | Value | Notes |
| --- | --- | --- |
| `backend` | `"effigy-vault"` or `"external"` | Declared secrets backend; `effigy-vault` is the default local backend. |
| `external` | table ([SecretsExternalConfig](#secretsexternalconfig)) | External secret backend adapter configuration. |
| `keys` | table of table ([SecretKeyConfig](#secretkeyconfig)) | Named secret declarations and their consumer targets. |
| `vault` | table ([SecretsVaultConfig](#secretsvaultconfig)) | Local encrypted Effigy vault configuration. |

## PinnedSourceConfig

At `sources.<name>`.

One pinned extra source acquired beside the project checkout.

| Key | Value | Notes |
| --- | --- | --- |
| `git` (required) | string | Git URL of the pinned source repository. |
| `path` (required) | string | Pinned working-copy path, relative to the manifest. |
| `rev` | string | Exact commit revision to pin; mutually exclusive with `rev_file`. |
| `rev_file` | string | A file holding the pinned commit, relative to the manifest. |

## SystemsConfig

At `systems`.

| Key | Value | Notes |
| --- | --- | --- |
| `default` | string | Default system name. |
| `<name>` | table ([SystemConfig](#systemconfig)) | One named system and its workspaces. |

## TaskDefaultsConfig

At `task_defaults`.

Optional defaults applied to tasks defined in this manifest only.

| Key | Value | Notes |
| --- | --- | --- |
| `platform` | string | Platform constraint for Oxide placement. |
| `run_in` | `"host"` or `"container"` or `"either"` | Optional task execution routing: host, container, or either (default). |

## ManagedRunStepTable

At `tasks.<name>.concurrent[].setup[]`, `tasks.<name>.run`, `tasks.<name>.run[]`, `tasks.<name>[]`, `tasks.<name>[].parallel[]`, `test.suites.<name>.run`, `test.suites.<name>.run[]`, `test.suites.<name>.setup[]`, `test.suites.<name>.teardown[]`.

| Key | Value | Notes |
| --- | --- | --- |
| `env` | table of string or string | Environment directive for this step and later steps. |
| `env_file` | string or list of string | Dotenv directive for this step and later steps. |
| `id` | string | Stable step id for reports and references. |
| `rhai` | string | Rhai script path this step runs. |
| `run` | string | Shell command for this step. |
| `task` | string | Task selector this step invokes. |
| `timeout_ms` | integer | Per-step timeout in milliseconds. |

## ParallelStep

At `tasks.<name>.concurrent[].setup[]`, `tasks.<name>.run`, `tasks.<name>.run[]`, `tasks.<name>[]`, `tasks.<name>[].parallel[]`, `test.suites.<name>.run`, `test.suites.<name>.run[]`, `test.suites.<name>.setup[]`, `test.suites.<name>.teardown[]`.

An opt-in group of independent steps that run concurrently. The group is one step of its `run` sequence: steps before it finish first, and steps after it start only when every member has passed.

| Key | Value | Notes |
| --- | --- | --- |
| `concurrency` (required) | integer | The most members in flight at once, at least 1. Required. `EFFIGY_TASK_CONCURRENCY` can lower it for one invocation. |
| `env` | table of string or string | Environment for every member and for the steps after the group. |
| `env_file` | string or list of string | Dotenv directive for every member and for the steps after the group. |
| `fail_fast` | boolean | `true` stops the other members as soon as one fails. The default runs every member and reports all failures together. Default `false`. |
| `id` | string | Stable identifier for the group in reports. |
| `parallel` (required) | list of (string or table ([ManagedRunStepTable](#managedrunsteptable)) or table ([ParallelStep](#parallelstep))) | The member steps. Each is a command string or a `run`, `task` or `rhai` step; a nested `parallel` group is refused. |
| `timeout_ms` | integer | A time limit for the whole group. |

## Task

At `tasks.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `admission` | `"heavy"` | Execution admission class; `heavy` requires the admission hook. |
| `concurrent` | list of table ([ManagedConcurrentEntry](#managedconcurrententry)) | Concurrent launch plan with explicit start and tab ordering. |
| `container_lifecycle` | boolean | First bounded dev-front-door contract: let one managed task own container lifecycle. |
| `description` | string | One line of human context for a public selector, shown by `effigy tasks` and `effigy <task> --help` (200 characters, one line). |
| `durable` | boolean | Declare opaque script descendants that open journals or launch retained Effigy work before workload start. The whole declared tree is admitted durably before go. Default `false`. |
| `env` | table of string | Task-local environment variables with `{project}`/`{repo}` path substitution. |
| `env_file` | string or list of string | Optional dotenv fallback override for this task. |
| `fail_on_non_zero` | boolean | Fail the task when a step exits non-zero. |
| `gateway` | boolean | Optional: auto-start the shipped gateway when the task-owned container session declares DNS. |
| `group` | string | Optional task group shown in inventory and help. |
| `health_wait` | boolean | Optional: wait only on container-owned routes started by the lifecycle entry before showing ready. |
| `health_wait_timeout_secs` | integer | Optional: readiness deadline in seconds (default 60). |
| `lock` | string | Optional shared lock name when multiple tasks should serialize together. |
| `mode` | string | Managed dev task mode, such as `tui`. Run without a terminal UI with `effigy dev --headless` or `EFFIGY_MANAGED_HEADLESS=1`; inspect the supervisor from another shell with `effigy dev status\|logs\|stop`. |
| `platform` | string | Platform constraint for Oxide placement. |
| `profiles` | table of table ([ManagedProfile](#managedprofile)) | Optional profile-specific concurrent overrides. |
| `ready_message` | string | Optional: project one manifest-owned ready message through the managed runtime. |
| `run` | string or list of (string or table ([ManagedRunStepTable](#managedrunsteptable)) or table ([ParallelStep](#parallelstep))) or table ([ManagedRunStepTable](#managedrunsteptable)) or table ([ParallelStep](#parallelstep)) | Shell command string, ordered run sequence with optional step ids, or single step table. |
| `run_in` | `"host"` or `"container"` or `"either"` | Optional task execution routing: host, container, or either (default). |
| `scratch` | boolean | `false` keeps this task out of the configured per-run scratch directory (user config `[scratch]`). Unset or `true` uses it. |
| `secrets` | `"required"` | Set `"required"` to inject this manifest's required tasks secrets into the task. |
| `stay_in_shell` | boolean | Keep this task in its managed shell session. |
| `system` | string | Optional system name for workspace and container resolution. |
| `visibility` | `"public"` or `"internal"` | Discovery only: public tasks appear in human inventory and completion; internal tasks still run by name. |
| `workspace` | string | Optional workspace name; a repo-owned task alias for an attached named workspace shell. |

## InlineTaskDefinitionShorthand

At `tasks.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `description` | string | Optional one-line task description. |
| `durable` | boolean | Declare opaque script descendants that open journals or launch retained Effigy work before workload start. The whole declared tree is admitted durably before go. Default `false`. |
| `group` | string | Optional task group shown in inventory and help. |
| `platform` | string | Platform constraint for Oxide placement. |
| `rhai` | string | Rhai script path the inline task runs. |
| `run` | string | Shell command for the inline task. |
| `run_in` | `"host"` or `"container"` or `"either"` | Optional task execution routing: host, container, or either (default). |
| `task` | string | Task selector the inline task invokes. |
| `visibility` | `"public"` or `"internal"` | Discovery only: public tasks appear in human inventory and completion; internal tasks still run by name. |

## ManagedRunStepTableShorthand

At `tasks.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `description` | string | One line of human context for a public selector, shown by `effigy tasks` and `effigy <task> --help` (200 characters, one line). |
| `durable` | boolean | Declare opaque script descendants that open journals or launch retained Effigy work before workload start. The whole declared tree is admitted durably before go. Default `false`. |
| `env` | table of string or string | Environment directive for this step and later steps. |
| `env_file` | string or list of string | Dotenv directive for this step and later steps. |
| `group` | string | Optional task group shown in inventory and help. |
| `id` | string | Stable step id for reports and references. |
| `platform` | string | Platform constraint for Oxide placement. |
| `rhai` | string | Rhai script path this step runs. |
| `run` | string | Shell command for this step. |
| `task` | string | Task selector this step invokes. |
| `timeout_ms` | integer | Per-step timeout in milliseconds. |
| `visibility` | `"public"` or `"internal"` | Discovery only: public tasks appear in human inventory and completion; internal tasks still run by name. |

## TestConfig

At `test`.

Built-in test fanout and execution behavior.

| Key | Value | Notes |
| --- | --- | --- |
| `cargo_env_match` | `"executable-only"` or `"prefix-aware"` or `"shell-aware"` | Cargo env auto-apply matcher: executable-only, prefix-aware, or shell-aware. |
| `exclude_catalogs` | list of string | Catalog aliases omitted from root test fanout; direct alias/test still works. |
| `max_parallel` | integer | Maximum number of test targets to run in parallel. |
| `runners` | table of (string or table ([TestRunnerOverrideTable](#testrunneroverridetable))) | Per-runner command overrides for built-in detection. |
| `suites` | table of (string or table ([TestSuiteTable](#testsuitetable))) | Optional named suite commands used as the source of truth. |

## BundleBase

At `bundle.base`.

Bundle source selection: a repo-local path, Git repository, or OCI artifact.

### `type = "path"`

| Key | Value | Notes |
| --- | --- | --- |
| `dir` (required) | string | Repository-relative directory containing `bundle.toml` and its `effigy.toml` defaults template. |
| `type` (required) | `"path"` | Repo-local bundle directory; requires `dir`. |

### `type = "git"`

| Key | Value | Notes |
| --- | --- | --- |
| `ref` | string | Branch, tag, or ref name to select; defaults to the bundle repository's default branch. |
| `rev` | string | Exact commit revision to pin. |
| `type` (required) | `"git"` | Git-hosted bundle repository; requires `url`, with optional `ref` and `rev`. |
| `url` (required) | string | Git URL of the bundle repository. |

### `type = "oci"`

| Key | Value | Notes |
| --- | --- | --- |
| `type` (required) | `"oci"` | OCI-hosted bundle artifact; requires an OCI artifact `url`. |
| `url` (required) | string | OCI artifact reference of the bundle. |

## CatalogSourceConfig

At `catalog.sources.<name>`.

Bundle source selection: a repo-local path, Git repository, or OCI artifact.

### `type = "path"`

| Key | Value | Notes |
| --- | --- | --- |
| `dir` (required) | string | Repository-relative directory containing `bundle.toml` and its `effigy.toml` defaults template. |
| `type` (required) | `"path"` | Repo-local bundle directory; requires `dir`. |
| `update` | `"auto"` or `"manual"` | How Prepare paths treat a pin that is behind its declaration or upstream: auto (default) or manual. |

### `type = "git"`

| Key | Value | Notes |
| --- | --- | --- |
| `ref` | string | Branch, tag, or ref name to select; defaults to the bundle repository's default branch. |
| `rev` | string | Exact commit revision to pin. |
| `type` (required) | `"git"` | Git-hosted bundle repository; requires `url`, with optional `ref` and `rev`. |
| `update` | `"auto"` or `"manual"` | How Prepare paths treat a pin that is behind its declaration or upstream: auto (default) or manual. |
| `url` (required) | string | Git URL of the bundle repository. |

### `type = "oci"`

| Key | Value | Notes |
| --- | --- | --- |
| `type` (required) | `"oci"` | OCI-hosted bundle artifact; requires an OCI artifact `url`. |
| `update` | `"auto"` or `"manual"` | How Prepare paths treat a pin that is behind its declaration or upstream: auto (default) or manual. |
| `url` (required) | string | OCI artifact reference of the bundle. |

## ContainerConfig

At `containers.<name>`.

One named container environment.

| Key | Value | Notes |
| --- | --- | --- |
| `aliases` | table of (string or table ([ContainerExecAliasTableConfig](#containerexecaliastableconfig))) | Named exec aliases for this container environment. |
| `checkout_scoped_identity` | boolean | Own one Compose identity per checkout even when the checkout keeps primary-checkout behaviour. The identity's suffix is derived from the canonical checkout path, so two primary checkouts on one host never share this environment's project while repeated commands in one checkout reuse it. Runtime-scoped checkouts keep their generation token. Contradicts `share_runtime_identity`. Default `false`. |
| `compose_file` | string | Compose file for a direct Compose environment, relative to the repository root. |
| `data` | table ([ContainerDataConfig](#containerdataconfig)) | Data service media and production pull configuration. |
| `data_from` | string | Borrow this environment's service data volumes from another environment: services present in both environments with the same catalog entry mount the target environment's named volumes, so the two environments see one database per checkout. Validated at manifest load; see `TaskManifest::validate`. |
| `dns` | table ([ContainerDnsConfig](#containerdnsconfig)) | DNS routes published for this environment. |
| `driver` | `"colima"` | Container runtime driver; Colima is the supported driver. |
| `health` | table ([ContainerHealthConfig](#containerhealthconfig)) | Container health check configuration. |
| `host` | table ([ContainerHostConfig](#containerhostconfig)) | Host port publishing and bind mount configuration. |
| `host_processes` | list of table ([ContainerHostProcess](#containerhostprocess)) | Host-side processes that follow this container's lifecycle. Each entry is started after `compose up` succeeds and stopped before `compose down`. Useful for sidecars that the containerised app depends on but that must run on the developer's host (e.g. an `autossh` SSH tunnel that needs the host's ssh_config). Crashes are restarted per the entry's `restart` policy. Output streams to `.effigy/runtime/host-processes/<container>/<name>.log`. |
| `lifecycle` | table ([ContainerLifecycleConfig](#containerlifecycleconfig)) | Container lifecycle policy tied to task execution. |
| `primary_service` | string | Primary Compose service used as the workspace container target. |
| `profile` | string | Colima profile name used for this environment. |
| `project_name` | string | Compose project name; defaults to a derived name. |
| `secrets` | table ([ContainerSecretsConfig](#containersecretsconfig)) | Secret delivery into this container environment. |
| `services` | table of table ([ContainerServiceConfig](#containerserviceconfig)) | Catalog-backed services for this environment. |
| `share_runtime_identity` | boolean | Deliberately reuse one Compose identity across linked worktrees. Default `false`. |
| `startup` | `"attached"` or `"detached"` | Start the container attached in the foreground or detached in the background. |
| `working_dir` | string | Working directory inside the workspace container. |
| `workspace_source` | string | Where this environment's `/workspace` source comes from. `checkout`, the default, binds this checkout's own host path. `staged` binds the checkout's staged source closure under the runtime profile's writable host mount whenever that profile does not share the checkout's path, so a builder the VM could not reach never compiles an empty directory. |

## DataTargetConfig

At `data.targets.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `database` (required) | string | Database name inside the service. |
| `service` (required) | string | Compose service that hosts this database. |

## DocsPolicyIndexConfig

At `docs_policy.indexes.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `dir` (required) | string | Directory the index routes over. |
| `exclude` | list of string | Optional repository-relative paths excluded from the index. |
| `file` (required) | string | Repository-owned docs index an agent reads first. |
| `section` | string | Optional heading in the index file that lists the routed entries. |

## DocsPolicyNextActionConfig

At `docs_policy.next_actions.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `allowlist_file` (required) | string | File listing allowed next-action targets. |
| `heading` (required) | string | Heading under which next actions are listed. |
| `index` (required) | string | Docs index validated by this next-action policy. |

## IncludeDirective

At `manifest.include[]`.

| Key | Value | Notes |
| --- | --- | --- |
| `path` (required) | string | Path to a partial manifest fragment, relative to the including file. |

## QaGroupTable

At `qa.groups.<name>`.

Raw `[qa.groups.<name>]` / `[qa_group]` table before validation.

| Key | Value | Notes |
| --- | --- | --- |
| `catalog` | string | Owning catalog alias; required for temporary groups. |
| `coverage_gaps` | list of table ([QaCoverageGapTable](#qacoveragegaptable)) | Known inputs with no trustworthy member mapping, each with `input` and `reason`. |
| `created` | string | Creation date (`YYYY-MM-DD`) for temporary groups. |
| `expectation_basis` | string | Conditions behind `expected_wall_ms`; the pair must appear together or not at all. |
| `expected_wall_ms` | integer | Expected total group execution wall time in milliseconds; paired with `expectation_basis`. |
| `expires` | string | Expiry date (`YYYY-MM-DD`) for temporary groups; expiry is advisory and never blocks selection. |
| `lifecycle` (required) | string | Group lifecycle: `maintained` in the manifest or `temporary` in an explicit file. |
| `members` (required) | list of table ([QaMemberTable](#qamembertable)) | Ordered non-empty list of member definitions, each with its own `id` and `task`. |
| `name` | string | Group name; required for temporary groups and matched against the selector. |
| `proof_limits` (required) | list of string | One or more concrete proof limits or gaps. |
| `purpose` (required) | string | Concise work context the group covers. |
| `scope_policy` (required) | string | Whether explicit caller scope is `required` or `advisory`. |

## ReleaseArtifactConfig

At `release.artifacts.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `path` (required) | string | Path to the built artifact, relative to the repository root. |
| `task` (required) | string | Task selector that builds this release artifact. |

## ReleaseGateDetails

At `release.gates.<name>`.

A gate runs either a shell `command` or an Effigy `task`, in one `stage`.

| Key | Value | Notes |
| --- | --- | --- |
| `command` | string | Shell command that runs the gate. |
| `description` | string | Optional human description of the gate. |
| `stage` | `"pre"` or `"certify"` | Stage that runs the gate: `pre` or `certify` (default `certify`). |
| `task` | string | Effigy task selector that runs the gate. |

## ReleaseIdentityConfig

At `release.identities.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `changelog` | string | For `kind = "semver"`: this identity's own changelog. Its fragments live in `changelog.d/` beside it. Absent means `release.changelog`. |
| `follows` | string | Bump together with this identity instead of independently. |
| `kind` | `"semver"` or `"digest"` or `"source"` or `"task"` | Identity kind: `semver` (default), `digest`, `source`, or `task`. |
| `sync_files` | list of string | For `kind = "semver"`: the files that carry this identity's version. Absent or empty means `release.sync_files`. Also accepts `sync-files`. |
| `tag_format` | string | For `kind = "semver"`: tag template with `{version}` placeholder. Also accepts `tag-format`. |
| `task` | string | For `kind = "task"`: the task that prints this identity. |
| `version_file` | string | For `kind = "semver"`: file carrying this identity's version. Also accepts `version-file`. |
| `version_path` | string | For `kind = "semver"`: dotted path to the version inside `version_file`. Also accepts `version-path`. |

## ReleaseTargetConfig

At `release.targets.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `check` | string | For `kind = "task"`: the idempotency probe that reports whether this candidate is already at the destination (contract 054 §7). |
| `kind` (required) | `"tag"` or `"task"` | Target kind: `tag` pushes one annotated tag per identity, `task` runs a project publish task. |
| `task` | string | For `kind = "task"`: the task that publishes the candidate. |
| `verify` | string | The task that verifies what was published. |

## DuplicateBlocksConfig

At `scan.duplicate_blocks`.

Duplicate-block scanner thresholds use normalized code-only line spans.

| Key | Value | Notes |
| --- | --- | --- |
| `critical` | integer | Critical threshold in normalized code-only lines. |
| `doctor` | boolean | Keep this opt-in for `effigy doctor` until runtime/noise is validated. |
| `exclude` | list of string | Optional glob overrides for excluded paths. |
| `fail_on_findings` | boolean | Fail the scan when findings are present. |
| `format` | `"text"` or `"markdown"` | Output format for the scan report: text or markdown. |
| `high` | integer | High-severity threshold in normalized code-only lines. |
| `include` | list of string | Optional glob overrides for included paths. |
| `min_occurrences` | integer | Minimum repeated occurrences before a block is reported. |
| `out` | string | Optional file path to write the scan report to. |
| `respect_gitignore` | boolean | Respect `.gitignore` when collecting files. |
| `warn` | integer | Warning threshold in normalized code-only lines. |

## GodFilesConfig

At `scan.god_files`.

Oversized code-file scanner thresholds use code-only lines. Without explicit thresholds each file uses its language defaults: typescript/javascript/vue/ svelte/python/ruby/php: 800/1400/2400; rust/c/c++/c#/go/java/kotlin/scala/ swift: 1000/1800/3000; sql/css/html: 1200/2000/3200; shell/lua: 500/900/1500.

| Key | Value | Notes |
| --- | --- | --- |
| `critical` | integer | Critical threshold in code-only lines. |
| `doctor` | boolean | Include this scanner in `effigy doctor` by default. |
| `exclude` | list of string | Optional glob overrides for excluded paths. |
| `fail_on_findings` | boolean | Fail the scan when findings are present. |
| `format` | `"text"` or `"markdown"` | Output format for the scan report: text or markdown. |
| `high` | integer | High-severity threshold in code-only lines. |
| `include` | list of string | Optional glob overrides for included paths. |
| `out` | string | Optional file path to write the scan report to. |
| `respect_gitignore` | boolean | Respect `.gitignore` when collecting files. |
| `warn` | integer | Warning threshold in code-only lines. |

## SecretsExternalConfig

At `secrets.external`.

| Key | Value | Notes |
| --- | --- | --- |
| `adapter` | string | External adapter name. |

## SecretKeyConfig

At `secrets.keys.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `description` | string | Human description of the secret's purpose. |
| `required` | boolean | Whether task/consumer startup requires this secret. Default `false`. |
| `targets` | list of (`"tasks"` or `"containers"` or `"rhai"` or `"deploy"` or `"artifacts"`) | Consumers that may read this secret: tasks, containers, rhai, deploy, or artifacts. |

## SecretsVaultConfig

At `secrets.vault`.

Local encrypted Effigy vault configuration. The vault uses a passphrase by default; `effigy dev` uses a separate ignored local-dev key after vault setup.

| Key | Value | Notes |
| --- | --- | --- |
| `generate` | table ([InlineTaskDefinition](#inlinetaskdefinition)) | Optional local/dev bootstrap hook used by `effigy secrets init` and required-secret task startup. |
| `path` | string | Local encrypted vault file path. |

## SystemConfig

At `systems.<name>`.

One named system and its workspaces.

| Key | Value | Notes |
| --- | --- | --- |
| `container` | string or table ([InlineWorkspaceContainerConfig](#inlineworkspacecontainerconfig)) | Default container environment or inline container definition for this system. |
| `default_workspace` | string | Default workspace name under this system. |
| `home` | string | Optional container home directory override. |
| `isolation` | list of table ([IsolationAdoption](#isolationadoption)) | Isolated workspace adoption declarations. |
| `mounts` | list of (string or table ([SystemMountTable](#systemmounttable))) | Additional mounts for system workspaces. |
| `user` | string | Optional container user override. |
| `working_dir` | string | Working directory inside the system container. |
| `workspaces` | table of table ([WorkspaceConfig](#workspaceconfig)) | Named workspaces under this system. |

## ManagedConcurrentEntry

At `tasks.<name>.concurrent[]`, `tasks.<name>.profiles.<name>.concurrent[]`.

| Key | Value | Notes |
| --- | --- | --- |
| `after` | list of string | What this entry must wait for before it starts. `environment` names the managed run's environment phase, which always completes (or is observed ready) before any workload starts; declaring it is optional and states the dependency the session already has. Ordering between host processes is `depends_on` on the container's declaration. |
| `label` | string | Human label for this entry. |
| `name` | string | Process name shown in the managed session. |
| `role` | string | Entry role, such as `lifecycle` or `shell`. |
| `run` | string | Shell command this entry runs. |
| `run_in` | `"host"` or `"container"` or `"either"` | Per-entry execution context override. When the parent task binds to a container/workspace, individual concurrent entries can opt out of that wrap with `run_in = "host"` — useful for host-only sidecars (e.g. an `autossh` tunnel that depends on the developer's local ssh_config). Defaults to `Either`, meaning the entry inherits the parent task's execution context. |
| `service` | string | Catalog service this entry runs. |
| `setup` | list of (string or table ([ManagedRunStepTable](#managedrunsteptable)) or table ([ParallelStep](#parallelstep))) | Steps that run before this entry starts. |
| `shutdown_on_exit` | boolean | Stop the whole managed stack when this specific process exits. |
| `start` | integer | Explicit start order. |
| `tab` | integer | Presentation tab order. |
| `task` | string | Task selector this entry runs. |

## ManagedProfile

At `tasks.<name>.profiles.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `concurrent` | list of table ([ManagedConcurrentEntry](#managedconcurrententry)) | Profile-specific concurrent overrides. |

## TestRunnerOverrideTable

At `test.runners.<name>`.

Optional nested override for a single test runner.

| Key | Value | Notes |
| --- | --- | --- |
| `command` | string | Shell command for this runner override. |

## TestSuiteTable

At `test.suites.<name>`.

Optional lifecycle-aware suite for managed test environments.

| Key | Value | Notes |
| --- | --- | --- |
| `default` | boolean | Set false for a focused suite that only runs when named explicitly. Default `true`. |
| `env` | table of string or string | Suite environment values or named profile. |
| `env_file` | string or list of string | Dotenv files loaded for this suite. |
| `platform` | string | Platform constraint for Oxide placement. |
| `run` (required) | string or list of (string or table ([ManagedRunStepTable](#managedrunsteptable)) or table ([ParallelStep](#parallelstep))) or table ([ManagedRunStepTable](#managedrunsteptable)) or table ([ParallelStep](#parallelstep)) | Command or managed run sequence for this suite. |
| `setup` | list of (string or table ([ManagedRunStepTable](#managedrunsteptable)) or table ([ParallelStep](#parallelstep))) | Steps that run before the suite. |
| `teardown` | list of (string or table ([ManagedRunStepTable](#managedrunsteptable)) or table ([ParallelStep](#parallelstep))) | Steps that run after the suite. |
| `teardown_policy` | `"always"` or `"on-success"` | Whether teardown runs always or only on success. |

## ContainerExecAliasTableConfig

At `containers.<name>.aliases.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `command` | string | Command run inside the service; defaults to the alias name. |
| `service` (required) | string | Target Compose service for the alias. |

## ContainerDataConfig

At `containers.<name>.data`.

| Key | Value | Notes |
| --- | --- | --- |
| `media` | list of string | Data media kinds this environment can seed or dump. |
| `pull_production` | string | Production source used to pull data into this environment. |

## ContainerDnsConfig

At `containers.<name>.dns`.

| Key | Value | Notes |
| --- | --- | --- |
| `base_domain` | string | Apex used for generated TCP aliases and the container host-map cookie domain. Defaults to the first resolved route's domain. |
| `domain_defaults` | table ([ContainerDnsDomainDefaults](#containerdnsdomaindefaults)) | Defaults applied to each `domains[i]` entry when expanded into a route. Ignored if `domains` is empty. |
| `domains` | list of string | Sugar: a flat list of domain names that expand into routes inheriting from `domain_defaults`. Literal entries in `routes` with the same domain win over their sugar form, so power users can still override individual entries. |
| `routes` | list of table ([ContainerDnsRouteConfig](#containerdnsrouteconfig)) | Literal DNS routes published by the gateway. |

## ContainerHealthConfig

At `containers.<name>.health`.

| Key | Value | Notes |
| --- | --- | --- |
| `check` | string | Health check address: an `http://` URL or a `tcp://host:port` address; commands are not executed. |
| `timeout_secs` | integer | Health check timeout in seconds. |

## ContainerHostConfig

At `containers.<name>.host`.

| Key | Value | Notes |
| --- | --- | --- |
| `fs_events` | `"auto"` or `"on"` or `"off"` or table ([ContainerFsEventsTable](#containerfseventstable)) | Scoped host-to-guest file-event relay for this environment's bind mounts. Shorthand `fs_events = "auto"` or the table form. |
| `mounts` | list of (string or table ([ContainerHostMountTable](#containerhostmounttable))) | Host bind mounts into the workspace. |
| `ports` | list of string | Host port mappings. |
| `publish_address` | string | Host address used when publishing generated compose ports. Defaults to `127.0.0.1` so generated services are only reachable from the local machine. Set to `0.0.0.0` to publish on all interfaces (previous behavior). |
| `stable_ports` | boolean | Derive a stable host port for every published container port from this checkout's path and probe it at `up`, instead of letting Compose assign one per start. The derived port is never recorded. Off by default. Default `false`. |

## ContainerHostProcess

At `containers.<name>.host_processes[]`.

A host-side process tied to a container's lifecycle.

| Key | Value | Notes |
| --- | --- | --- |
| `cwd` | string | Optional working directory, resolved relative to the manifest checkout. Defaults to the checkout root. |
| `depends_on` | list of string | Named host processes whose endpoint files this process consumes. |
| `env` | table of string | Literal environment values provided to this process. Managed dependency endpoint variables are added by Effigy. |
| `listener` | table ([ManagedHostListener](#managedhostlistener)) | Bind, readiness, and route contract for an actually owned TCP listener. |
| `name` (required) | string | Stable identifier for this process. Used for its log name and kernel-run lifecycle lookup. Must be unique within the container's `host_processes` list and contain only `[A-Za-z0-9_-]` characters. |
| `restart` | `"on-failure"` or `"always"` or `"never"` | Restart policy when the process exits. Defaults to `on-failure` (restart only when the exit code is non-zero). `always` restarts regardless; `never` exits the supervisor on first exit. |
| `restart_delay_ms` | integer | Delay between restart attempts, in milliseconds. Defaults to 1000. |
| `run` (required) | string | Host shell command to execute. Runs under `sh -lc <run>`. |
| `secrets` | `"required"` | `required` adds the repository's declared secrets that target `tasks` to this process's environment, and to no other host process's. `env` wins over a secret of the same name. |
| `shutdown_grace_secs` | integer | Seconds to wait after the shutdown signal before escalating to `SIGKILL`. Defaults to 5. |
| `shutdown_signal` | string | Signal sent during graceful shutdown. Defaults to `SIGTERM`. Accepts `SIGTERM`, `SIGINT`, `SIGHUP`, or `SIGKILL`. |

## ContainerLifecycleConfig

At `containers.<name>.lifecycle`.

| Key | Value | Notes |
| --- | --- | --- |
| `detach_timeout_secs` | integer | Seconds to wait during shutdown before detaching or forcing. |
| `on_task_exit` | `"stop"` or `"leave-running"` | What happens to the container when its owning task exits. |
| `shutdown` | `"graceful"` or `"immediate"` | How the container shuts down: graceful or immediate. |

## ContainerSecretsConfig

At `containers.<name>.secrets`.

| Key | Value | Notes |
| --- | --- | --- |
| `delivery` | `"runtime-files"` | Container secrets use runtime files. The explicit `runtime-files` value is optional. |
| `runtime_dir` | string | Container directory for runtime secret files. Defaults to `/run/effigy/secrets`. |
| `source_for_deferrals` | boolean | Allow declared secret values as a source for deferred requests. |

## ContainerServiceConfig

At `containers.<name>.services.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `catalog` (required) | string | Catalog entry this service instantiates. |
| `config` | string | Optional named service configuration. |
| `shared` | boolean | Share this service across environments instead of creating a per-environment instance. |
| `shm_size` | string | Size of the service's `/dev/shm`, as a Compose byte value such as `256m` or `1g`. Overrides any catalog default. Rendered as the service's `shm_size`. |
| `variant` | string | Optional catalog variant name. |
| `<name>` | any value | Further keys are passed through. |

## QaCoverageGapTable

At `qa.groups.<name>.coverage_gaps[]`.

| Key | Value | Notes |
| --- | --- | --- |
| `input` (required) | string | Typed scope input token that has no trustworthy member mapping. |
| `reason` (required) | string | Why this input cannot be mapped to a member. |

## QaMemberTable

At `qa.groups.<name>.members[]`.

| Key | Value | Notes |
| --- | --- | --- |
| `args` | list of string | Fixed argument vector passed to the member task. |
| `catalog` | string | Optional effective-catalog alias pinning cross-catalog lookup. |
| `companions` | list of string | Other member ids in the same group that accompany this member. |
| `covers` | list of string or string | Scope patterns the member proves, or the exact shorthand `"targets"` to copy `targets`. |
| `id` (required) | string | Unique member id within the group, matching `[a-z][a-z0-9-]*`. |
| `kind` (required) | string | Proof role: `test`, `compile`, `docs`, `proof`, or `setup`. |
| `limits` (required) | list of string | Non-empty list of what this member does not prove. |
| `surface` | string | Task surface: `published` (the default; legacy `draft` translates to `published`). |
| `targets` (required) | list of string | Non-empty list of typed scope tokens naming what the member exercises. |
| `task` (required) | string | Exact task selector within the member's catalog. |

## InlineTaskDefinition

At `secrets.vault.generate`.

| Key | Value | Notes |
| --- | --- | --- |
| `description` | string | Optional one-line task description. |
| `rhai` | string | Rhai script path the inline task runs. |
| `run` | string | Shell command for the inline task. |
| `run_in` | `"host"` or `"container"` or `"either"` | Optional task execution routing: host, container, or either (default). |
| `task` | string | Task selector the inline task invokes. |

## InlineWorkspaceContainerConfig

At `systems.<name>.container`, `systems.<name>.workspaces.<name>.container`.

| Key | Value | Notes |
| --- | --- | --- |
| `image` | string | Container image used by an inline workspace container. |
| `mount` | string | Workspace bind mount in `source:target[:options]` form; required unless the workspace sets `working_dir`. |
| `<name>` | any value | Further keys are passed through. |

## IsolationAdoption

At `systems.<name>.isolation[]`.

| Key | Value | Notes |
| --- | --- | --- |
| `repo` (required) | string | Path to another checked-out repository whose declared isolation paths are adopted. |

## SystemMountTable

At `systems.<name>.mounts[]`, `systems.<name>.workspaces.<name>.mounts[]`.

| Key | Value | Notes |
| --- | --- | --- |
| `catalog` | boolean | Whether a legacy source mount is treated as a catalog member; ignored for member mounts. |
| `member` | string | Catalog member name to mount; exactly one of member, source, shared_volume, or shared_cache is set. |
| `options` | list of string | Extra mount options passed to Compose, such as `ro`. |
| `shared_cache` | string | Effigy-managed cache under `<effigy_home>/shared/<name>` to mount; requires `target`. |
| `shared_volume` | string | Host-shared named volume to mount; requires `target`. |
| `source` | string | Host path to mount; exactly one of member, source, shared_volume, or shared_cache is set. |
| `target` | string | Container-side absolute target path; required for shared_volume and shared_cache mounts. |

## WorkspaceConfig

At `systems.<name>.workspaces.<name>`.

| Key | Value | Notes |
| --- | --- | --- |
| `container` | string or table ([InlineWorkspaceContainerConfig](#inlineworkspacecontainerconfig)) | Container environment name or inline container definition for this workspace. |
| `home` | string | Optional container home directory override. |
| `mounts` | list of (string or table ([SystemMountTable](#systemmounttable))) | Additional mounts for this workspace. |
| `user` | string | Optional container user override. |
| `working_dir` | string | Working directory inside the workspace container. |

## ContainerDnsDomainDefaults

At `containers.<name>.dns.domain_defaults`.

| Key | Value | Notes |
| --- | --- | --- |
| `port` | integer | Target container port for expanded routes. |
| `service` | string | Compose service that receives expanded routes. |
| `target_host` | string | External target in `host:port` form. When set, the gateway registers the route directly against this host listener and skips the container-service resolution. Mutually exclusive with `service`. |
| `tls` | boolean | Serve routes over TLS. |

## ContainerDnsRouteConfig

At `containers.<name>.dns.routes[]`.

| Key | Value | Notes |
| --- | --- | --- |
| `domain` (required) | string | Domain name published by the gateway. |
| `port` | integer | Target container port. |
| `service` | string | Compose service that receives this route. |
| `target_host` | string | External target in `host:port` form. See `domain_defaults`. Mutually exclusive with `service` on the same route. |
| `tls` | boolean | Serve this route over TLS. |

## ContainerFsEventsTable

At `containers.<name>.host.fs_events`.

The table form of `[containers.<name>.host].fs_events`.

| Key | Value | Notes |
| --- | --- | --- |
| `debounce_ms` | integer | Coalescing window in milliseconds. Defaults to 100; must be greater than zero. |
| `ignore` | list of string | Paths to skip, added to the built-in default ignores. |
| `mode` | `"auto"` or `"on"` or `"off"` | Defaults to `auto`. |
| `paths` | list of string | Subpaths of the writable bind mounts to watch. Empty watches every writable bind mount. |
| `services` | list of string | Explicit target services for relayed events. Empty targets the primary service. |

## ContainerHostMountTable

At `containers.<name>.host.mounts[]`.

| Key | Value | Notes |
| --- | --- | --- |
| `container` (required) | string | Container-side mount target. Absolute path inside the container. |
| `external` | boolean | Opt-in: source the mount from outside the repo root. Required to use absolute paths, `~` expansion, or `${VAR}` references that resolve outside the repo. Defaults to false. Default `false`. |
| `host` (required) | string | Host-side path. Supports `${VAR}` (process env) and `~` expansion. Without `external = true`, must resolve to a repo-relative path under the manifest root; with `external = true`, may live anywhere on disk. |
| `options` | list of string | Extra option tokens (e.g. `["ro"]`) appended after the container path in the rendered mount spec. Reserved for future use; the container layer passes them through unchanged today. |

## ManagedHostListener

At `containers.<name>.host_processes[].listener`.

| Key | Value | Notes |
| --- | --- | --- |
| `bind` (required) | string | Loopback preference passed to the adapter. Port 0 asks the adapter and OS for a dynamic port; fixed ports must be bound strictly. |
| `readiness` (required) | table ([ManagedHostListenerReadiness](#managedhostlistenerreadiness)) | HTTP readiness probe that must succeed before the listener route is published. |
| `route` (required) | table ([ManagedHostListenerRoute](#managedhostlistenerroute)) | Gateway route published for this listener. |

## ManagedHostListenerReadiness

At `containers.<name>.host_processes[].listener.readiness`.

| Key | Value | Notes |
| --- | --- | --- |
| `path` (required) | string | Absolute HTTP path polled for readiness. |
| `status` | integer | HTTP status that marks the listener ready (default 200). Default `200`. |
| `timeout_secs` | integer | Readiness timeout in seconds (default 60). Default `60`. |

## ManagedHostListenerRoute

At `containers.<name>.host_processes[].listener.route`.

| Key | Value | Notes |
| --- | --- | --- |
| `domain` (required) | string | Canonical gateway domain published for the listener. |
| `tls` | boolean | Serve the listener route over TLS (default false). Default `false`. |
