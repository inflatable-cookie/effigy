# Changelog

All notable changes to this project will be documented in this file.
The format is based on [Keep a Changelog](https://keepachangelog.com/).
During v0.x, MINOR bumps may include breaking changes.

## [Unreleased]

## [0.21.0] - 2027-01-01

### Added
- Generated `catalog = "postgres"` services now render `shm_size: 256m`, so parallel queries no longer exhaust the 64 MB default `/dev/shm` ("could not resize shared memory segment"). Any container service in `effigy.toml` accepts an optional `shm_size` (a Compose byte value such as `512m` or `1g`) that overrides the catalog default; malformed values are rejected when the manifest loads.
- Added `--no-vm-cache-drop` to `effigy container down` (including `<NAME> down` and `down --global`) and `effigy container reset` so callers on a shared Colima VM can skip the post-teardown guest `drop_caches` call without affecting container stop, gateway route removal, lease release, or volume handling. Default teardown behavior when the flag is omitted is unchanged.
- Container lifecycle JSON reports Barge reservation custody, the environment record, gateway withdrawal and volume preservation. Teardown exits nonzero with a partial report if gateway withdrawal or reservation return fails, and attached `container up --no-vm-cache-drop` can stop without clearing the shared Colima VM page cache.

### Changed
- `effigy container retire` now claims checkout-owned compact (`efv-`) volumes produced by the checkout's render and removes anonymous volumes unless `--keep-data` is set. Tools can use `retire --worktree` to clean up a scoped worktree and read the JSON `outcome` and `reason`. It claims Compose-only volumes only for projects scoped to that worktree path. `retire --dead` removes labelled compact caches, keeps unproven volumes, and removes anonymous volumes only from containers with a scope token. It checks for unavailable drives and moved worktrees, re-checks paths before deletion and gateway route release, and reports runtime listing failures.
- A host process that keeps failing the same way, such as macOS refusing access to a drive, is still retried on its existing backoff with no attempt limit, but its log no longer repeats the failure block on every retry. The log keeps the first full block, then one summary line on the second occurrence and every tenth after it, giving the cause, the attempt count, when it began, the next retry and the `effigy container <env> restart <process>` command that retries at once. `effigy container status` shows the same facts on the process's row, and `--json` adds them under `host_processes[].failure`. A different cause, or a clean start, resets the count.
- The `workspace-rust-bun` catalog image now builds on `rust:<rust_version>-trixie` instead of Debian Bookworm. Trixie supplies Git 2.47.3 (>= 2.47), so offline missing-object inspection in filtered clones (`GIT_NO_LAZY_FETCH=1` with an empty `GIT_ALLOW_PROTOCOL`) succeeds where Bookworm's Git 2.39 exited 128; the optional Chromium layer moves to Trixie's `t64` package names, and the existing Rust, Bun, Clippy, and workspace packages keep their names and versions. Rebuild the workspace image to adopt it: `effigy container up` rebuilds the changed catalog Dockerfile and applies the new image.
- When a managed host listener stops before it becomes ready, its failure now names the stop that ended it: an unreadable stop-request record, a recorded stop or escalation, a routed interrupt, the output log failing, or the owning client being lost before detach. Previously the failure said only that the listener was stopped.

### Fixed
- Isolate container volume discovery failures to the affected runtime endpoint, report completed removals when another endpoint fails, and keep global prune from removing volumes whose checkout still exists or cannot be verified missing, including when its drive is unavailable. Orphan inventory now recognizes declared volumes mounted under their compact runtime names.
- Pre-create absent checkout-owned named volumes (including service data volumes, compact `efv-` workspace caches, and secondary-service mounts) with both Effigy ownership labels and Compose project/volume labels before Compose runs on every bring-up path, including `container data pull-production`. This ensures newly created volumes remain attributable to their checkout on `nerdctl compose` as well as Docker Compose, marks only proven disposable caches with `com.effigy.persist=false`, and leaves existing, host-shared, external, and `data_from` borrowed volumes untouched.
- When a managed TUI session fails to start (whether the environment `up` command exits non-zero, a host process fails, or a readiness check fails), Effigy now drains final output before rendering the summary, marks the output tab and any failed host process tab as failed in Process Results, prints the `[error]` block (including its `Next:` line) or a bounded output tail unaffected by trailing teardown warnings, and ends with the matching `effigy <task> logs` command (with `--profile <name>` for non-default profiles). `effigy <task> status` now deduplicates shared failure causes, fixes the doubled `environment environment` wording, and lists the logs command in `next`.
- A deadline or stop that terms a task's process group now signals the group leader before its descendants. On macOS the group inventory lists newest members first, so a shell leader could previously be termed after the child it was waiting on and run its next command past the deadline; the leader now receives SIGTERM first and exits with its group.
- `qa:ci:local`, `qa:ci:fast` and `test:ci:fixtures` now prepare this checkout's `effigy` binary through `scripts/focused-executable.sh` before their workspace nextest run, so they succeed on a fresh checkout without a manual `oxide build --bin effigy` beforehand.
- `effigy container status` no longer reports a never-started or cleanly stopped stack as "not exec-ready; runtime state may be drifted" just because the shared Colima profile or a shared-service sibling is running; the exec-readiness probe now runs only when the stack's own containers are running.
- A host process whose log append was cut off by a reboot or crash now starts again by itself. Effigy continues the log from its committed text and keeps the unfinished bytes in a private file that the log names, so one stale record no longer rolls back the other host processes. When a log can't be recovered, or whether its last output was acknowledged can't be proved, the error names the log and the records to move aside instead of advising a retry.
- After a Colima stack teardown, the guest now drops its page cache along with dentries and inodes. The aim is to let the host release checkout descriptors that the guest had kept pinned under rendered object generations. Effigy pins the Barge release that runs this cache drop.
- Volume cleanup now protects mounts held by stopped containers and continues removing later volumes when an individual removal is refused because the volume is in use.
- Mount DbGate's declared `dbgate-data` named volume at `/root/.dbgate` in the generated Compose service, so DbGate persists its settings, saved queries, and connection cache in the named volume instead of leaking an anonymous volume on every container recreation.
- Closed four container lifecycle custody gaps after `#1442`: `effigy container up --json` and `status --json` now emit Barge lease `revision` and `owner`, and `effigy container [<NAME>] down` accepts `--expect-lease-id` and `--expect-lease-revision` to fence teardown and lease return against lease replacement; `release_managed_environment` now propagates `no_vm_cache_drop` instead of hardcoding `false`; `container down` now verifies post-teardown container inventory and fails honestly (`incomplete` / `inventory_unverified`) instead of discarding listing errors; and live gateway route withdrawal now checks declared container domains on the live daemon even when desired routes are absent and surfaces owner conflicts or unreachable configured sockets through `DownCloseout`.
- Host listeners now start when an undeclared terminal variable contains the checkout path or its parent, while declared secrets and unrelated credential values remain protected.

## [0.20.0] - 2026-12-20

### Added
- Release identities can now ship as independent trains: `[release.identities.<name>]` accepts its own `changelog` (with `changelog.d/` beside it) and `sync_files`, and `--identity <name>` (repeatable) scopes `release status`, `release --plan` and `release run` to the named identities, which `resume` and `approve` keep.
- Plain host processes can opt into `background = true` so independent later processes can start while their dependencies become ready.
- Managed TUI tabs now show host processes' own colours, highlight timestamps, levels and URLs in plain log lines, and colour each tab by its process state. Logs stay plain redacted text, and `NO_COLOR` or `EFFIGY_COLOR=never` turns the colour off.
- Exiting the managed TUI over a borrowed persistent environment now asks whether to bring it down now (default No); leaving it running prints the `effigy container <name> down` command that stops it.

### Changed
- Effigy no longer caches the `oxide pool describe --json` probe on disk: every Oxide route decision probes `oxide` directly and no `oxide-pool-probe-v1.json` cache file is read or written, now that Oxide answers the probe in milliseconds.
- Repo-scoped volume prune reports counts of persistent and ownership-unverified skips and checks for newly attached volumes before removal.
- Managed `effigy dev` host-process tabs now start at the log's committed end from before the new run, so a fresh session shows only its own output instead of replaying every earlier run into each service tab. An attach to a log the session did not start shows its recent tail, aligned to a line, rather than the file from byte zero. The canonical log files are not truncated or changed.
- Managed TUI tabs now use compact colour-coded status glyphs for startup, running, failure and exit states, keeping multi-process tab bars readable while full wait details remain in the active output pane and pinned wait banner.

### Removed
- The `php-fpm` catalog no longer adds Composer mounts on its own, and its `mount_host_composer_home`, `mount_shared_composer_auth` and `mount_shared_composer_cache` params are gone (manifests that still set them load, but they do nothing). To keep a shared Composer home and cache, declare `{ shared_volume = "effigy-shared-composer-home", target = "/home/dev/.config/composer" }` and `{ shared_cache = "composer-cache", target = "/home/dev/.cache/composer" }` in the workspace `mounts`, or use a bundle that does.

### Fixed
- Ephemeral container host port bindings now detect and recover from unrelated host loopback listeners during container bring-up inside the reconciled apply (with its resolved secrets and custody) by recreating the colliding service with a host-verified free loopback port without `--force-recreate` (and with `--no-deps` on Docker; nerdctl leaves unchanged dependencies alone). Recovered bindings persist under `.effigy/runtime/port-recovery/` so subsequent ordinary applies (including task routes) keep the recovered port and gateway route intact until `container down` clears them or the source Compose binding changes, while explicit port collisions and gateway registration outside bring-up continue to refuse unrelated host listeners.
- `effigy release status` no longer fails with `invalid --version` on an unfinished release Run that was started with `--version` once its `prepare` stage has committed the bumped version. Status now plans the candidate the same way a resume does, so it reports the paused Run instead of refusing the version the Run already cut.
- Remote task preparation passes `cargo fetch --locked` only when the manifest's `Cargo.lock` is part of the uploaded tree. A library crate with a gitignored local lockfile no longer fails remote prepare with exit 101 (`--locked` refusing to create the lock file); Cargo fetches without `--locked` instead.
- Restarting a host process while its previous generation is still stopping no longer fails with a gate refusal: activation now waits boundedly for a predecessor already in `Phase::Stopping` to finish closing and release its gate, then retries admission, while a live holder is still refused immediately.
- Managed TUI tabs no longer write a `[effigy] waiting for …` line into a process's build log every second while it waits for a readiness probe. A starting process that is already printing output now keeps its live wait on a pinned top row, and the output scrolls beneath it. Headless runs print each wait once when it begins or changes, not on every tick.
- A `run`-array step ended by an intentional stop (SIGTERM/SIGINT or a run stop) now ends quietly: no failed-step output record is retained, the step progress clears without a "failed with exit code 143" line, and the sequence settles with its signal exit code (143/130) and cancelled outcome instead of a failure banner. Genuine step failures keep their retained record and exit-code report unchanged. A step that exits 143 or 130 on its own is classified the same way, matching the run journal's existing signal-exit classification.
- Managed TUI panes and host processes now get colour from Effigy when the ambient environment sets `CLICOLOR=1`, the default on macOS terminals such as Ghostty and cmux. Before, that ambient value suppressed the forced `CARGO_TERM_COLOR=always`, `CLICOLOR_FORCE=1` and `FORCE_COLOR=1`, so Cargo (including through `oxide`) printed plain output in piped panes. Only an explicit off value (`CLICOLOR=0`, `false`, `no` or `never`) and the other existing opt-outs now keep Effigy from forcing colour.
- Headless runs print a managed entry's wait only when it begins or changes, and a phase change on the same probe, such as a readiness probe that becomes not started, prints its new line once. Ticking elapsed time on an unchanged wait stays quiet.
- Managed TUI host-process tabs now follow the process after it starts: a later failure, non-zero exit, stop or restart loop replaces the running glyph with the matching failed, exited, stopped or starting mark, and a return to ready or running restores it, instead of staying green from the first start.
- A managed `dev` session now hands its vault passphrase, including one from `EFFIGY_SECRET_PASSPHRASE`, to environment host processes whose `run` is one `effigy ...` or `exec effigy ...` command, so headless `effigy dev --detach` no longer needs a prior `effigy secrets unlock`. Other host commands still receive no vault access, and the locked-vault errors now name both ways out.
- Gateway stop timeout errors now include the final control probe result and whether the host PID is still running, helping distinguish a live host from a socket that is closing.

## [0.19.2] - 2026-12-15

### Added
- Workspace `mounts` tables accept `shared_volume` and `shared_cache`. `shared_volume` mounts a named volume every checkout on the machine shares, and `shared_cache` binds a directory under `<effigy_home>/shared/` that Effigy creates before Compose runs. A bundle can declare its Composer home and cache this way, without Effigy core naming a service. Each table sets exactly one source selector and a `target`, and neither can be a catalog member.

### Fixed
- Prevent path traversal and symlink traversal during artifact staging, clear stale staged and pulled files, and preserve deploy status and history output when provider or history reads fail.
- Fixed bundle pin inspection, defaults path validation and input normalization, and made bootstrap repository URLs and submodule paths handle common Git formats safely.
- Fixed S7 P0 correctness and safety issues in `effigy-catalog` and `effigy-deps`, including normalizing qualified catalog names in compose sibling lookup and database parameter resolution, keeping non-`.conf` config variant keys such as `my.cnf` consistent across embedded loading, directory loading, and `extract()`, handling empty `Path::parent()` for bare filenames in volume commands and `write_atomic()`, propagating `DepsError::ProcessTimeout` and canonicalizing symlinked Git roots in `head_blob()`, guarding `terminate_owned_tree()` against zero and overflowing PIDs, and ensuring `interrupt_cleanup()` cleans up state and leftover children on panic.
- Hardened OCI artifact staging and deploy configuration: registry credentials no longer reach pull directory names, push digest mismatches and unsafe staged paths fail before any staged artifact is wiped, symlinks in pulled artifacts and provider capability scripts are refused, unknown `[deploy]` keys and option-shaped git references are rejected, provider IDs keep their configured case, and deploy provider scripts receive their context paths without mutating the process environment.
- Bundle source holds, sync reporting, and the bootstrap collision probe no longer lose or hide failures: concurrent holds in one process keep separate links, a failed refresh can be retried in the same process, bundle sync surfaces its warnings in text and JSON, padded extend paths and input names resolve consistently, `HEAD`-suffixed branch names survive symref parsing, commented `[manifest]` bounds are honoured, option-like `--branch` values are rejected, collision-probe Docker and Colima errors abort instead of reading as empty, and bootstrap phases are typed instead of stringly named.
- Fixed S7 Round 2 P0 issues in `effigy-catalog` and `effigy-deps`: volume usage parsing keeps mount points containing spaces intact, catalog listing and resolution ignore directories without `service.toml`, overlay fragments from `fragment_from_sources` now enforce `[requires]`, only `.toml` files under `variants/` load as presets, unreadable Dockerfile and config-variant errors surface instead of being dropped, and atomic writes now create the temporary file exclusively and sync before renaming. Cargo unlink canonicalizes symlinked Git roots so macOS `/var` links no longer refuse tracked lockfiles, a recorded lockfile missing from disk is reported without aborting the unlink, Bun link reports keep retirement failures when the index commit fails, and Cargo lockfile baseline schema mismatches report as unsupported-schema errors.
- Fix bootstrap submodule checks and ephemeral validation, preserve staged artifacts on invalid local inputs, surface OCI pull discovery errors, and correct deploy history statuses and active state paths.
- Deduplicate legacy and current Bun claims without orphaning registrations, preserve task executor replacements during bundle extension, and report bundle source and catalog variant I/O errors accurately.
- Host-process logs remain readable after a macOS reboot renumbers `st_dev`: persisted provenance now matches the canonical file by inode on its verified parent filesystem, refreshes the current boot's device on commit, and still refuses replaced inodes or interrupted pre-reboot appends.

## [0.19.1] - 2026-12-14

### Fixed
- Gate status diagnostics now retry briefly when a concurrent in-place update exposes an empty or partial body, avoiding transient unknown-state warnings.
- `effigy run stop` on an interrupted foreground run whose sentinel still holds the gate now names the retained custody instead of a bare unknown: the held gate and recorded holder, what the parked-snapshot read proved (absent, or unreadable so release may still apply), and `effigy run status` as the next step, with the surviving-child recovery offered only conditionally. The JSON envelope gains an additive `retained_custody` object; no signal is sent and settlement is never claimed from unverified evidence.
- Non-bring-up container activations (routed tasks, `exec`, Rhai container steps, deferrals, and data seeds) now reuse an unchanged published Compose render and skip redundant reconciliation when attaching to an active, live-held environment such as `dev:container`, preventing spurious environment generation bumps and keeping managed guest app panes' workspace context fences valid.
- Container startup now reports TCP host aliases that resolve inside the guest as written and names unresolved aliases as skipped in text and JSON output.
- `effigy --repo <PATH> bundle sync` now resolves the bundle source from the selected repo.
- Host-shared named volumes are modeled as host state rather than checkout state: a workspace mount declares that its named volume belongs to the machine, and the render carries every name Compose resolves for it into the policy, so the built-in shared Composer home (`effigy-shared-composer-home`) and any future host-shared volume are no longer rejected by checkout volume ownership checks across projects — including the raw-source-name volume an earlier release created beside the compact name a workspace mounts. A second PHP environment reusing the volume another Compose project created now starts, a single checkout's reset never verifies, prunes or removes it, and the volume enters the rendered workspace Compose as an external volume, even when the input already declares that source, so Compose neither creates, relabels nor deletes it. An activation creates it host-wide when it is missing.

## [0.19.0] - 2026-12-14

### Added
- Document read-only triage for a running Colima profile with guest I/O failures, including when to stop work and escalate filesystem errors.
- `effigy config inspect` now shows the requested and selected Git bundle refs and the full revision actually loaded, including on cached and focused inspections. JSON exposes the same information under `bundle_git`.
- `effigy secrets init` now accepts `--if-missing` for rerunnable bootstrap: when a valid vault already exists it exits 0 with a `vault already initialized` no-op (`changed: false` in `--json`) instead of refusing, while a missing vault is created as before. Bare `effigy secrets init` still refuses an existing vault, and `--if-missing` still fails closed on a corrupt, unreadable or invalid vault.

### Changed
- `effigy scan god-files` and `effigy scan duplicate-blocks` walk and analyze files in parallel and find duplicate windows with a single sorted pass, so both run several times faster on large repositories. Findings, counts and JSON output are unchanged.
- Container-mode workspace preparation now publishes the pinned Effigy binary, source snapshots and context in two guest execs, with one additional transfer when the binary is absent. Publication verifies the guest identity and pinned digests before switching the workspace pointers.
- Cache successful Oxide pool schema probes briefly, speeding up repeated Rust test planning while rechecking when the Oxide binary or pool changes.
- Container up and down avoid redundant runtime probes, and warm shared services skip restart policy updates when the running container already has the desired policy. Run either command with `--verbose` for timestamped lifecycle events on stderr, including Compose teardown progress when the runtime reports it.
- `effigy release gates` with piped (non-TTY) text output now emits plain, flushed per-gate start and finish lines on stderr (gate index/total, gate name, pass/fail status and elapsed duration) while stdout keeps the final report. `--json` stdout is unchanged and TTY progress rendering is unchanged.
- A named data volume that an older Effigy release created with only Compose labels is now refused with migration guidance instead of a bare ownership error: the diagnostic distinguishes a legacy Compose-only volume from one that belongs to another checkout or project, names the environment that owns it, and gives the one-time upgrade steps. Stop the environment, copy the data out with the runtime's own tooling, remove the volume on the runtime, then `effigy container <name> up` recreates it with checkout labels before `effigy container <name> data import` restores the copy. Effigy still never adopts, relabels or deletes a volume whose checkout ownership it cannot prove, and `reset --wipe-data` does not clear it, so releases carrying this check need that manual step for pre-existing Compose-only dev volumes.
- Generated Rust and Bun workspaces stop promptly under Compose's init process. Managed tasks started with `--verbose` now publish container lifecycle timings to stderr and the supervisor log in both detached and headless mode.

### Fixed
- Fix anchored recovery reporting residue during detached supervisor kill when a self-retiring anchor briefly exposes an unreadable or missing nonce mid-exit before reaching zombie or absent state, by re-observing within a bounded window instead of aborting on the transient read.
- Container startup and reset now check runtime volume ownership before mounting or deleting named data. A matching name owned by another checkout is refused even when that checkout is gone, and `data_from` checks its volumes before handing over the running stack.
- Global volume inventory now reports managed Colima volumes on large profiles, including persistent data from missing checkouts. Incomplete discovery identifies the failed profiles and blocks volume pruning, and persistent data stays out of orphan and dormant cleanup.
- Recognize `OXIDE_SCRATCH_ROOT` as non-secret host path metadata in host-process environment provenance alongside `TMPDIR`, allowing checkouts below an exported Oxide scratch root to launch managed host listeners without relaxing schema sensitivity, injected secrets, known-secret alias protection, unknown ambient credential classification, or the kernel argv guard.
- Repo-scoped `effigy container volume prune --dormant` now requires checkout ownership labels before removing a volume, protecting persistent data, volumes from other checkouts, and legacy volumes with unverified ownership.
- Managed tasks whose names shadow retired commands now start and recover consistently with their plans.
- The vault-validation wrapper now creates its HOME and TMPDIR root with a minimal template name, so its path stays within the control-socket budget under long managed temp roots and the secrets caller tests run there instead of every short-home fixture being refused at creation.
- Workspace-bound environments can plan and start with catalog volumes shared through `data_from`. Plans and host maps resolve the owner's volume names offline, and startup verifies the backend source and checkout ownership before mounting the shared data.
- Container reapply now refuses when Effigy's staged runtime files still hold explicitly retargeted secrets. The error explains how to stop the old stack and clear leftover files before retrying.
- Task and managed secret resolution now checks whether the vault file exists before prompting or attempting an unlock, without treating permission or other I/O errors as missing and without auto-creating a vault unless `[secrets.vault].generate` is configured. Tasks with required secrets now guide operators to run `effigy secrets init` when the vault is absent and `effigy secrets unlock` when an existing vault is locked.
- Managed tasks can own a hybrid container lifecycle through an identity-free workspace when every workload targeting it declares `run_in = "host"` and no guest shell targets it. Effigy skips guest publication and entry verification for that binding in both managed sessions and standalone container commands, including environments that borrow stack data.
- Managed container-mode tabs keep a valid guest context when a host `effigy exec` reuses the running stack's published Compose render.
- Read-only container inspection (`effigy container hosts` and the other inspection loaders) no longer refuses when the checkout's `.effigy/state` root is unreadable, as it is for the non-root workspace user inside a container-mode guest where host state stays root-masked by design (contract 052 §7.1): the recorded-backend read at render finish now degrades to the declared backend selection for inspection callers, so guest tooling gets the exact manifest host map for the default and sibling containers, while render, prepare, and creation loads keep failing closed on unreadable state.
- Preserve the workspace guest context fence when restarting a host process in an active container environment.
- Nested prefixed task references now pass `--repo` before the child selector, keeping repository discovery flags out of forwarded task arguments.
- Aligned managed `health_wait` route readiness with cold-build liveness so default 60-second waits do not expire while live container workloads are still compiling before their backend listener opens. The readiness budget now starts once the listener becomes reachable (bounded by a 300-second workload-silence stall window and an 1800-second per-route cold-build ceiling), while non-zero workload exits, manifest-proven route owners exiting `0`, or all relevant workloads exiting during `health_wait` fail fast immediately; clean `exit 0` siblings with unknown route ownership remain preserved while another relevant workload is alive, and explicit `health_wait_timeout_secs` values continue to enforce a hard deadline from workload start.
- Listener refusals for a secret in argv now name the rule that classified the withheld key: a key declared `@sensitive` in the env schema, a value containing a declared secret, or an undeclared ambient value of eight bytes or more, which says to declare the key non-sensitive if it is not a credential. The classification and the withholding rule are unchanged.
- Managed container-mode stops now settle `managed:exec-group` and `kernel:attachment` cleanly when a remote process group is mid-compile during teardown: `end_owned_container_process_group` re-checks whether the backing container is still running after a failed exec-group stop (and retries once within budget if a heavy compile is still draining), and kernel settlement re-verifies unresolved non-attachment effects after a later effect releases the backing environment before evaluating holder attachments, while preserving fail-closed residue reporting when a live remote group genuinely survives on a still-running container.
- Fixed named container managed panes so their stdout and stderr stream live to the run logs and remain available after stopping.
- `effigy gateway down` now waits until the private gateway's control socket is gone before it reports success. A stop that raced the host closing its listener could previously return while the socket path still existed; the wait now continues through a refused connection while the stopping process is still running.

## [0.18.3] - 2026-12-12

### Fixed
- Fixed Intel Mac release builds by installing the target for the repository's pinned Rust toolchain.
- An authorized next patch can now start in the checkout that owns a failed tagged release after its publish effects are reconciled. Effigy preserves the failed receipt, certified artifacts, and recovery evidence, then validates the patch as a fresh release run.

## [0.18.2] - 2026-12-12

### Changed
- A managed task run such as `effigy dev` without an interactive terminal now exits non-zero before it starts or stops any environment, and its message names `--headless` (follow the run as text) and `--detach` (start it in the background). It used to print the plan and exit `0`, which scripts read as a started session. `effigy --plan <task>` still exits `0`; its text now appends the managed plan table after the task plan, and `--json --plan` output is unchanged.

### Fixed
- Release certification avoids duplicate work, waits for in-progress hosted CI, and clears recovered stage failures from receipts.
- An explicit `effigy --platform <SPEC>` now reaches nested `run`-array subtasks, parallel member processes, and release gate tasks (`effigy --platform local release gates`) instead of being replaced by a subtask's own manifest platform, and a portable `platform = "any"` task falls back to local execution with a warning when its remote machine fails before the command starts (such as waking an offline machine) rather than failing hard.
- Non-TTY vault passphrase refusals now name `EFFIGY_SECRET_PASSPHRASE` while retaining `EFFIGY_TEST_SECRETS_PASSPHRASE` as the test harness fallback.
- Colima failures now report terminating signals and distinguish missing programs from missing working directories.
- Scoped `test:focused` runs refuse an unscoped `package()` filter before building: a filter naming `effigy-containers` needs `-p effigy-containers` (or `--workspace`), so its tests are never silently skipped.
- Container up, down and reset preserve sibling environments’ HTTP, managed-listener and TCP routes. Shared service aliases stay available until their last environment releases them, and independent databases can use the same service port with separate loopback addresses.
- Managed host listeners can now start while unrelated listeners await readiness. A plain host process still holds later entries until its launch completes, and declared dependencies still wait for verified readiness. Bring-up waits for all listener results before reporting the stack ready or partially exposed.
- Fixed the host-process dependency drift preflight refusing a clean Bun workspace install: a workspace member that resolves its own version of a dependency (recorded in `bun.lock` under a workspace-scoped `<workspace>/<dependency>` entry, beside the hoisted root copy) is now compared against that scoped resolution, falling back to the root resolution only when no scoped entry exists, so multi-version workspaces launch on a frozen install while a genuinely stale copy — including the root hoist installed where a workspace resolves differently — still refuses.

## [0.18.1] - 2026-12-11

### Added
- Container and managed-task startup now offer to run `effigy gateway setup` interactively when the machine gateway is missing or a legacy Effigy gateway installation needs in-place migration, instead of failing with a setup error the operator must act on separately. Accepting the prompt runs the same setup or migration and then continues startup; declining, or running non-interactively or with `--json`, fails with a `Next:` hint naming `effigy gateway setup` and never invokes `sudo` unconfirmed.

### Changed
- VirtioFS teardown warnings now state that the stack stopped cleanly and leave any shared Colima VM restart decision to the operator after confirming no other stacks are active.
- Retired the `distribution` built-in command (repository tasks named `distribution` keep working), refreshed the `state` listing to describe the `artifact inspect|stage|capture` surface, and removed the unsupported task `cache` key from the manifest JSON Schema while keeping a clear refusal for manifests that still declare it.

### Removed
- The unwired `portfolio.toml` loader and the cross-repository `[docs_policy.sources]` declaration are gone from the manifest schema, the `effigy config` templates and the agent skill. A manifest that still carries `[docs_policy.sources]` keeps loading and names the table once in the deprecation notice, so delete it. Nothing read either surface after `effigy docs context` was removed in v0.15.

### Fixed
- Detached host processes now get their own temp directory, owned by their supervisor, instead of inheriting `TMPDIR`, `TMP` and `TEMP` from the command that started them. A host process that keeps compiling after `dev:hybrid` returns no longer loses its temp files when that run's scratch directory is removed, and a restart's new generation gets a fresh directory that goes when the process stops.
- A readiness wait that gives up now names, for each service still unready, the answer its own host-side read last gave while the wait ran. The service the environment's declared health check belongs to, or the service whose published port that check names, reports the check's answer, such as `answered HTTP 401` from a foreign process on the port. Any other service with a published loopback port reports the answer at that port's root, because the environment declares no check for it. A service that publishes no loopback port says so. The same answers appear in the refusal's machine-readable waits as `host_probe` entries with `last_probe`. A pinned or derived host port that another process already holds is refused before `up` with the holder named; a listener the container runtime owns is left to Compose's own bind error, and a port the project's own containers publish is not a conflict. Runtime-assigned ports keep Compose's allocation and are diagnosed, not prevented.
- Fixed legacy gateway migration on macOS by trusting the system `/private/var/run` directory (`root:daemon`, `0775`) in the gateway `trusted_target` check, so `effigy gateway setup` and `effigy gateway setup --remove` no longer fail with `/private/var/run must be a protected root-owned directory`.
- Re-running `effigy bootstrap` from the same checkout after an interrupted run no longer treats that checkout's own containers and named volumes as a foreign collision. When the existing project resources are positively owned by this checkout, or this checkout already minted its primary checkout identity, bootstrap resumes in primary scope instead of prompting for ephemeral mode. Volumes, containers and gateway routes held by a different checkout still collide and still offer `--ephemeral`.
- `effigy release gates` now runs every configured gate on releases that declare named identities, artifacts, targets or approval checkpoints, instead of refusing with the single-identity shorthand error. Gate loading no longer resolves a version or requires a changelog; only the retired shorthand commands keep that refusal. A refused gate configuration or a failed gate exits non-zero in both text and `--json` modes.

### Security
- `effigy secrets export` now rejects normalized and symlink aliases of repo-root `.env`, refuses destination symlinks, safely quotes carriage returns and dollar signs, and zeroizes temporary plaintext buffers; stale advisory ignores were removed.

## [0.18.0] - 2026-12-09

### Added
- Platform constraints in task defaults, task tables, test suites, and `--platform` now accept Barge capability needs such as `+display`, `+gpu`, `+cores=8`, `+memory=16g`, `+vram=512m`, and `+label=oxide`.
- A task whose platform selects a Barge target now runs there when the account declares run targets: Effigy sends the checkout, runs the command in its working directory, forwards only the task's explicit environment, and returns the remote exit status and output. Commands that invoke Oxide or read `OXIDE_PLATFORM` stay on this host, and so do test suites for now.
- Effigy gateway setup now migrates v0.16 and v0.17 installations in place and carries over custom DNS suffixes. Use `effigy gateway setup --remove` to retire the old setup before switching to Barge. Gateway commands and doctor point to both options when they detect legacy state without a current host.
- `effigy release run --version <SEMVER>` cuts the named version instead of the one changelog fragments imply, the same override `effigy release --plan --version` previews. A single-version repository can now release a deliberate minor bump such as `0.12.0` from patch-only fragments. The version applies to the one identity no other identity `follows`, and its followers move with it. The Run records the version, so a resumed Run cuts the same release. It refuses a version at or below the current one, a version the changelog already released, a tag that already exists locally, and a second `--version` while a Run is unfinished.
- Bootstrap can mark a clone ephemeral with `--ephemeral`, isolating its containers, named volumes and gateway routes. It also detects existing instances and prompts to isolate an unmarked clone, or refuses in non-interactive mode.
- Local installs now build Linux guest binaries alongside the host binary, allowing workspace containers to reuse a verified matching guest without building at startup.

### Changed
- The Linux workspace artifact builder now reads its run targets and collects its remote outputs through Barge's run layer. A remote build whose transferred output does not match its run record now fails closed with Barge's digest message. CLI flags, JSON output and artifact paths are unchanged.
- Colima profile lifecycle, recovery, SSH-agent repair and guest maintenance now run in Barge's Colima module instead of Effigy's copy. Managed profiles, adoption rules and the per-profile lock are unchanged. Colima warnings now print with a `[warn]` prefix, the no-change refusal reads "differs from the declared plan", and a timed-out Colima command reports "command timed out after" with its duration. CLI flags, JSON output and the exit codes are unchanged.
- Container lease coordination and cleanup now use Barge’s shared lease implementation while preserving Effigy’s existing checkout records and sweep locks.
- Tasks and `[test.suites.<name>]` suites across Rust/Oxide, JS/TS, Python, and shell now dispatch through the unified Barge v2 remote execution path (`barge::run_resolve` + `barge::run_remote`) without Oxide exclusion guards or `OXIDE_PLATFORM` export special-casing; remote v2 runs inject persistent cache defaults when the target advertises `env_places`, supply lockfile-aware ecosystem `prepare` commands for Bun, pnpm, npm, and Cargo, and local runs clear inherited `OXIDE_PLATFORM`.
- Workspace containers now trust a Barge gateway CA only from the state directory Barge itself resolves (`BARGE_STATE_DIR`, otherwise the platform default), which is where the gateway Barge `8dee76f9` installs keeps it; the hard-coded `~/.barge` fallback is gone, and `mkcert -CAROOT` stays the fallback when no Barge CA is present.
- Container, managed listener, host alias, doctor, and bootstrap commands now use the Barge gateway control socket and Effigy’s desired route record. Barge acknowledges live route registration after preparing its TLS certificate and TCP alias, and Effigy reconciles changes made while the host was stopped.
- Effigy now shares Barge's gateway host. Gateway and managed startup reuse the running host or start an Effigy host and restore Effigy's desired routes. Status reports the host identity and live routes, and restart stops the Effigy host before starting or joining the next host.
- Architecture QA now enforces workspace crate dependency layers and the Barge gateway boundary.
- `effigy install:local` and other multi-step streaming tasks are easier to scan. Each streaming step's header, ✓/✗ mark and elapsed time are styled on a colour terminal, with one blank line between consecutive steps and none inside a script's own output. Scripts' `[ok]`, `[note]` and Cargo/Oxide output keep their colour when Effigy relays it live, unless `NO_COLOR` or another colour preference is set. `install:local` names its steps `build`, `launcher` and `activate`, prints one `built and staged` line and one `installed <version> -> <path>` line, shows the launcher's current state on one line, and reminds about a shell alias only when the wrapper is written or refreshed.
- Bumped the `barge` workspace git pins to `bd8ddd2` (barge#288) so Effigy's Barge machine placement reclaims ended leases before reporting a machine as full.

### Removed
- Effigy retires `crates/effigy-gateway` in favor of Barge's shared `barge-gateway` crate. Effigy automatically reconciles its desired routes from `machine.db` when it starts a gateway host, including after a restart, or joins a running host. Effigy-hosted gateway diagnostics now go to `gateway.stderr.log` in the gateway state directory.
- Removed the in-product on-demand Linux workspace artifact builder (`workspace:linux:artifact`, Colima `effigy-release` builder wiring, in-binary Oxide cross-build, staged artifact export/transfer, and `container::workspace_artifact_build` Rhai helper) and simplified container boot to perform a fast, read-only guest binary lookup from `<host_binary.parent()>/guest/<triple>/effigy` (or `EFFIGY_WORKSPACE_GUEST_BINARY=<path>`) for local installs while keeping verified GitHub Release downloads for published binaries.

### Fixed
- Warm and cold-wake remote Barge runs now receive persistent cache defaults on compatible daemons, while explicit task environment values retain precedence.
- Fixed workspace mount isolation to allow the generated read-only runtime-files secrets mount under `/run/effigy` while continuing to reject other mounts over the guest store.
- Standalone Effigy gateway hosts now pick up Barge's macOS launchd bind-broker staged-socket activation fix and fresh-certificate clock-skew validity check (`bdb70627d08b`).
- Fixed workspace mount isolation to restrict the `runtime-files` secret mount exemption under `/run/effigy` strictly to `/run/effigy/secrets` and reject dangling symlinks at `.effigy/runtime/secrets/<container>`.
- Gateway setup now checks for `mkcert` before modifying trust, adopts an existing `mkcert` root CA without untrusting it on `--remove`, fails fast when the macOS bind broker socket is missing, and mounts custom `ca_root` CAs from `installation.json` or `effigy-setup.json` into workspace containers.
- Preserve unrecognized entries and fields in shared Barge operator files when Effigy updates them.
- Update the Barge dependencies to a revision that supports the short RAM volume layout; Effigy’s own volume handling is unchanged.
- Bundle source acquisition now treats short flag values and decimal integers in ambient credential-named variables as plain environment values.
- Rhai `process::stream` now inherits the caller's terminal and preserves non-TTY behavior for piped runs, while kernel-created PTYs inherit a valid parent window size.
- General remote task execution now ships newly created, untracked, non-ignored working-tree files to the remote machine, so a new source file alongside an edit to a tracked file builds there as it does locally. Ignored files, `.effigy` and `.git` paths, `.env` secrets and untracked symlinks stay on the host, and release Linux artifact builds remain tracked-only.
- Failed-step records now stay inside the caller's explicit non-default `TMPDIR` instead of writing under the configured `[scratch]` root's `effigy/failed-steps/`, so worker-assigned temp directories keep their own failure logs.
- Workspace startup no longer repeats work or output. A clean `container up` with named volumes waits for readiness once instead of twice, and a workspace handoff no longer publishes the guest a second time or warns that its own session holds the environment. Internal environment transitions finish without repeating `✓ environment '<name>' settled`, so a single command prints each step once.
- Scaled `effigy container down` Compose teardown timeouts by declared service count (60 s floor, up to 300 s) so multi-service stacks have enough budget to finish graceful container stops without being killed early, and clarified timeout diagnostics to report the deadline duration and recommend re-running `effigy container down` to settle state and clean up any remaining gateway routes.
- Workspace artifact preparation now shows when it is waiting for another artifact build or download lock, including the holder PID when available.
- Bumped the pinned `barge*` workspace dependencies to `8c90180b633f` so Colima starts tolerate slow machines: the start timeout grows from 90s to 180s and a timed-out start rechecks the profile status before failing.
- Refuse stray non-`.md` files in `changelog.d/` as `fragment-name` diagnostics instead of silently ignoring them, so an accidental `notes.txt` or editor backup blocks release planning with a rename-or-remove remedy like Northstar's `changelog.py`.
- Tracked source staging preserves literal backslashes in Unix filenames, keeping the Git path, staged bytes, cleanup and closure digest aligned.
- Retry an unbounded running-container `runtime ps` read once after a timeout, so a transient runtime stall does not fail an otherwise healthy container stack.
- Scaled Compose shutdown deadlines with more per-service and base-buffer time for multi-service stacks, giving Colima and VirtioFS-backed teardown additional headroom while retaining the 60-second floor and 300-second cap.
- `effigy run stop` on a signalled foreground run whose custody gate is still held past the wait window no longer reports the run as unaffected or claims no signal was sent; it says the stop signal was delivered to the verified foreground owner, names the wait window, and directs the caller to recheck cancellation with `effigy run status <id>` (plus the parked holder and release command when a snapshot exists).
- Remote tasks now ship a tracked relative symlink that stays inside the checkout as a Git symlink, so a repository such as one that links `.claude/skills/impeccable` to `.agents/skills/impeccable` runs on a remote Barge target instead of being refused as a whole. Links that are absolute, escape the checkout, or reach private, Git or secret paths are still refused with the symlink as the stated cause. When a checkout cannot be staged for a remote target and this host cannot run it, the error now names the staging refusal rather than ending with `denied: no matching platform`.
- Remote tasks no longer send this host's checkout path to a Barge machine. A regular task whose command or task-level environment uses `{repo}` or `{project}`, such as a nested-catalog `cd {repo} && bun ...`, and a sequence step whose command uses them now run on the machine with those placeholders expanded to that machine's own working directory. Before, Barge could place such a task on another machine with the host's checkout path in its command, which failed with `can't cd`. Local runs are unchanged.
- A sequence step's `env` values now reach a Barge machine with `{repo}` and `{project}` expanded there, not with this host's checkout path, including when the step runs a referenced task (`task = "..."`) that inherits them. Before, a step such as `env = { DATA_DIR = "{repo}/data" }` sent the host path in the remote request, so the step read a directory the machine does not have. The local run still receives the host's checkout path, which is unchanged.
- `effigy container retire --dead` without `--json` now prints concise, human-readable text instead of pretty-printed JSON: one block per retired checkout using the same report `effigy container retire` renders, a gateway-release error on the checkout it belongs to, and a warning for each checkout label it could not read. `[ok] no dead checkout stacks found` appears only when nothing was retired and every label was readable, since an unreadable label may name a dead checkout. `--json` keeps emitting the unchanged `effigy.container.retire-dead.v1` payload.
- Fixed `effigy release resume` after `prepare` for runs started with `--version`: once prepare has committed the bumped version files, the resume no longer re-passes the recorded override into release planning, so it does not fail with `invalid --version` and instead continues through certify, publish, verify and closeout.

## [0.17.0] - 2026-12-02

### Added
- Release `prepare` now supports nested Cargo workspace `Cargo.lock` sync (such as `engine/Cargo.lock` without a root `Cargo.toml`) and root or nested `package-lock.json` entries in `[release].sync_files` (updating top-level `version` and npm lockfile v2/v3 `packages[""].version` while preserving formatting), and cleanly rolls back `prepare` file mutations and staged index entries on pre-commit failure while verifying any remaining dirty residuals.
- Tasks can declare platform constraints through manifest defaults, per-task settings, or `--platform`; Effigy resolves host components and manages `OXIDE_PLATFORM` for child workloads. Bare architecture aliases are supported: `arm64`/`aarch64` select the canonical `any-aarch64`, and `x86_64`/`amd64` select `any-x86_64`.
- Built-in test suites can declare per-suite Oxide platform constraints with the same grammar and precedence as tasks.

### Changed
- Unknown fields in task defaults, task tables, and test suite tables now warn and are ignored during normal runs for forward compatibility. `effigy doctor` reports them as errors, and manifests can require newer behavior with `minimum_effigy_version`.

### Removed
- Removed the unused managed host listener report file and generation environment variables.

### Fixed
- Foreground tasks now run inside macOS Seatbelt sandboxes, such as Claude Code's, that refuse the kernel boot session UUID. Effigy previously stopped every such run with `foreground owner identity unavailable`. When the session UUID is refused with a permission error, the boot identity now falls back to PID 1's start time, a value that stays fixed for the life of `launchd`. Unsandboxed runs and persisted UUID records are unchanged, and a sandboxed identity is never compared with an unsandboxed one as the same boot or a different boot, so cross-boot cleanup and deadlines stay refused rather than guessed.
- Managed `health_wait` probes now reach routes through the private gateway a run selects with `EFFIGY_GATEWAY_PRIVATE_STATE_ROOT`. The probe connects to that gateway's verified HTTP or HTTPS listener while keeping the route's host for the `Host` header and TLS SNI, so it no longer resolves the name to the shared operator gateway and waits out its budget. Shared-gateway readiness is unchanged, and a selected private gateway with no verified listener fails the wait with an actionable error instead of probing the operator gateway.
- Stopping a managed workspace no longer fails when its exec groups have already exited. Their processes stayed as zombies under the workspace's PID 1 (such as `sleep infinity`), which never reaps them, and the stop counted them as live, so the environment kept its hold and `container up` could not restart the stack on its retained volumes. The stop now counts only live members, leaves a group that cannot be observed in custody, and never signals a group it has already proven gone.
- `skill run --stdio passthrough` keeps child stderr byte-exact when a failed task's scratch directory is retained.

## [0.16.0] - 2026-12-01

### Added
- QA group members can set `covers = "targets"` to reuse their declared targets as scope coverage while omitted `covers` remains empty.
- `effigy container down --project <PROJECT> --profile <PROFILE> [--volumes]` tears down one project's Effigy stack on one Colima profile from any directory, without a checkout or `effigy.toml`. It removes the project's labelled containers and networks, and its volumes (including persistent ones) only with `--volumes`. A stopped or unreachable profile is an error rather than a silent skip, and the same teardown is available in-process for Barge's lease sweep.
- Added `effigy run acknowledge <RUN_ID>` (`--json` and human output) to verify all recorded processes and process groups on a `closed` + `incomplete` run are dead, remove verified-unheld orphaned temporary compose interpolation files, and record `runs.residue_ack` through the kernel store, along with updating `PredecessorUnsettled` errors in `effigy run` and container lifecycle commands to point directly to `effigy run acknowledge <RUN_ID>`.
- Added a scoped host-to-guest file-event relay, configured by `[containers.<name>.host].fs_events` (`auto`, `on` or `off`, with optional `paths`, `ignore`, `debounce_ms` and `services`): under `auto` it runs for the life of an attached `dev`, foreground `container up`, interactive `container shell` or `workspace` session, explicit `on` also keeps one supervised relay with a detached stack until it goes down, `container status` and `doctor` report its state, and `doctor` warns while a Colima profile's `mountInotify: true` relays the same events.
- Pin the Barge container-lease library, add Effigy's container-lease coordinator and ended/orphan sweep, and add `effigy container prune [--profile <PROFILE>] [--json]` to tear down ended leases and orphaned `barge.lease`-labelled stacks without requiring a manifest.
- On a machine whose Barge account declares a Colima profile, `effigy container up`, task-started stacks and the `effigy-release` builder now reserve a container lease before Compose runs, label their containers `barge.lease=<id>`, and wait for a worker slot when the profile is full; every teardown Effigy performs (`down`, `retire`, `reset`, a failed bring-up and the idle stop) returns the lease at once, while a crashed holder's stack is reclaimed by the sweep or `effigy container prune`. Without Barge, or on an undeclared profile, behaviour is unchanged.
- `effigy release abort [<run>] [--yes] [--json]` discards an unpublished failed release Run. It removes the Run's record, receipt and candidate and clears its checkpoint, so the next `effigy release run` starts a fresh Run instead of resuming the failed one. Abort refuses, changing nothing, when the release commit was pushed, the Run is complete, or any publish target is published, failed or unknown. It never runs `git reset`: the report names the `git reset --keep <source>` that discards an unpushed prepared commit still on `HEAD`.
- Added optional `minimum_effigy_version` and `maximum_effigy_version` compatibility bounds for bundles (`bundle.toml` `[bundle]` and defaults `[manifest]`), with automatic bounded fallback to the newest compatible Git tag when a floating branch tip requires a newer Effigy version, explicit refusal on incompatible `rev` or tag pins before manifest parsing, and clear fallback notices in command notes, `effigy bundle inspect`, and `effigy doctor`.
- A task can now run independent steps concurrently with `run = [{ parallel = [...], concurrency = N }]`; everything without that step stays sequential. Each member runs as its own process under custody, prints one labelled block, and every failure is summarised with its exit code and output (`fail_fast = true` stops the others instead). `EFFIGY_TASK_CONCURRENCY` caps the bound from the host, a task with a heavy member is admitted once, and `--plan` shows each group. See [parallel steps](docs/guides/020-dag-lock-policy-baseline.md#parallel-steps).
- Linux workspace artifact builds can use Barge local placement, building natively on matching hosts or using the retained managed release builder without selecting remote machines.
- Linux workspace artifact builds can run on a declared Barge remote machine. The checkout's authorized source closure, base commit and any dirty-tracked patch are sent, untracked files stay on the host, and the three artifact roles return as declared outputs, each verified against its recorded size and SHA-256 and rechecked against the checkout before publication. A confirmed failure before the command starts falls back to local placement; any later failure fails closed without a retry, and a lease that will not return stops the build with a recovery diagnosis.

### Changed
- The MariaDB catalog service now runs under an init process (`init: true`) on Docker and Colima `nerdctl` backends, so orphaned child processes are reaped by an init rather than left under `mariadbd`. Health checks and graceful shutdown were unchanged in qualification. The change alters the render of every MariaDB stack, so the next `container up` recreates each MariaDB container once and keeps its data volume.
- `effigy container retire --dead` can now run outside a repository and also finds labelled containers on running Colima profiles such as `effigy-release`.
- Document the scoped `[containers.<name>.host].fs_events` relay, its activation and backend rules, anti-echo behavior and limitations, runtime targeting, and additive container status JSON contract.
- Container retirement now stops and removes a profile's containers with one batched `stop -t 2` and one `rm -f`, removes its networks and volumes with one batched command each, and confirms what is gone with one listing per kind instead of a command per resource, so a stack tears down in seconds rather than minutes. Containers still stop before they are removed, and a batch the runtime refuses is retried one resource at a time so each failure keeps its own reason.
- Effigy's managed Colima profiles (`effigy`, `effigy-release`) now default to `mountInotify: false` in `colima.yaml` and pass `--mount-inotify=false` on start, and on interactive hosts automatically migrate an already-running managed profile with `mountInotify: true` via a clean restart when zero containers are running (serialized across cooperating Effigy callers via a per-profile `flock` without interrupting running stacks or restarting from non-interactive/CI callers; non-cooperating external `colima nerdctl` or pre-upgrade Effigy starts during the `ps -q` to `colima stop` window cannot be excluded by Colima).
- The pinned Rust toolchain is now 1.100.0, enabling Oxide's Cargo layout-v2 cache management.
- `effigy container up` now recreates the affected service once when a declared named-volume submount has detached, preserving named volumes and verifying the mount again before continuing.
- Human-readable CLI errors now use Effigy's color palette for badges, headlines, inline commands, actions, and details, with blank lines around top-level error output; plain-text and JSON error contracts remain unchanged.
- Replaced `chrono` with `time` across Effigy's workspace crates (`effigy`, `effigy-manifest`, `effigy-release`, `effigy-gateway`, `effigy-runtime`, and `effigy-rhai`), removing `chrono` from `Cargo.lock` and clearing the `RUSTSEC-2026-0543` exception in `deny.toml` while preserving RFC 3339 timestamps, `YYYY-MM-DD` lifecycle dates, and Rhai `time::now_utc()` behavior.
- The `effigy.toml` shape now has one source, the serde model the loader parses. Effigy publishes a Draft 2020-12 JSON Schema generated from it (`crates/effigy-json-schema/schemas/effigy.manifest.schema.json`) and a [manifest key reference](docs/guides/086-manifest-key-reference.md), `effigy qa:docs` fails when either drifts until `effigy manifest:schema:write` regenerates them, and doctor reads the same model. No manifest key, alias or composition behaviour changed.
- Promoted `snake_case` keys (`version_file`, `version_path`, `pre_1_0`, `initial_tag_current_version`, `sync_files`, `tag_format`) as primary on `[release]` and `[release.identities.<name>]`, while keeping their kebab-case spellings as deprecated accepted aliases for v0.16.
- Dependency majors are upgraded across the workspace: `base64` 0.23, `nix` 0.32, `vt100` 0.18, `minijinja` 3, `x509-parser` 0.18, `rusqlite` 0.43, `notify` 9, `jsonc-parser` 0.34, `jsonschema` 0.63 and `syn` 3, with `toml_edit` and the other compatible crates refreshed to their latest patch releases. Behaviour is unchanged except for the vt100 0.18 terminal emulator, which now reflows scrollback differently when a pane's height changes: rows are pushed into scrollback instead of discarded.
- Bootstrap now separates deterministic setup from ordered first-time seeding, with interactive URL onboarding and explicit seed controls. Non-interactive runs in existing checkouts also skip the start selector by default. Bootstrap reports observed container state when setup or seed fails or start is skipped.

### Removed
- Removed legacy `[package_manager]` keys `js_ts` and `typescript`, `[scan]` key `threshold`, and `[docs_policy]` kebab-case keys `next-actions`, `front-doors`, `skill-roots`, and `allowlist-file`; each now produces a refusal diagnostic naming its canonical `snake_case` replacement (`js`, `warn`, `next_actions`, `front_doors`, `skill_roots`, or `allowlist_file`).

### Fixed
- Release verification now checks the `inflatable-cookie/tap/effigy` Homebrew formula and converts SCP-style Git remotes to valid SSH URLs before running `cargo install`.
- Host JavaScript lockfile drift now keeps its refusal and repair steps visible in human and JSON output during detached container starts.
- `effigy bootstrap` now runs each `[bootstrap].setup` and `start` entry exactly as `effigy <entry>` would at the checkout. Built-in commands such as `secrets init`, multi-token entries and quoted arguments work, where they previously failed with "Task is not defined". Manifest tasks still run on the bootstrap surface.
- `effigy release:publish:binaries` (`scripts/release/checks.sh publish-binaries`) now identifies the newly dispatched `release-binaries.yml` workflow run ID and waits for it to complete via `gh run watch` (with a `gh run view` polling fallback and an optional `--no-wait` / `EFFIGY_RELEASE_NO_WAIT=1` opt-out for manual dispatch), failing before `verify` if the workflow concludes non-success instead of returning immediately after dispatch.
- Non-interactive Colima diagnostics now direct callers to report a degraded shared profile to the host operator instead of suggesting a whole-profile stop, repair, reset, or forced stop.
- Colima starts now use a stable host working directory and discard temporary-directory overrides, preventing shared VMs from retaining disposable checkout and scratch paths.
- Effigy now skips Colima profiles with an explicit non-containerd runtime when discovering profiles for nerdctl inventory and cleanup.
- Checkout lease sweeps now retain `OwnerEnded` leases when a checkout's parent directory is missing or an empty `/Volumes/<name>` mount stub, avoiding teardown of stacks on temporarily unmounted volumes.
- The stack file-event relay no longer loops on macOS, where the guest's own `chmod` echoed back as a host event and re-sent the same file every ~300 ms. An event whose path still matches the fingerprint of its last send is now dropped. `container up --detach` also waits briefly for the relay to publish, so `container status` right after it reports the relay as running.
- Compute `build_tree_retained_bytes` in the Linux workspace artifact builder boundary probes with POSIX shell integer arithmetic instead of `awk '{print $1 * 1024}'`, avoiding `mawk` scientific-notation formatting once the retained Cargo build tree exceeds 2 GiB.
- A Colima profile that cold-starts `DEGRADED` because the forwarded SSH-agent boot hook ran before `/run/host-services` existed now recovers in place instead of failing the bring-up. Effigy repairs `/run/host-services/ssh-auth.sock` inside the running VM when a live guest agent socket exists, then starts `containerd` and BuildKit without stopping the VM. For a workspace that mounts the host agent, `container up` repairs a broken forwarded socket when a live guest agent exists, and otherwise refuses to start the workspace and names the profile. Workspaces that do not mount the agent are not checked, and non-interactive callers are never told to restart the profile.
- Generated container stacks now receive runtime secret files before services start, retain them across restarts, and remove staged files on teardown.
- Local container bring-ups now use the adjacent local-dev vault key, and Compose environment delivery recreates an unheld stack when its resolved secrets change.
- `effigy gateway up`, `down`, and `restart` now settle interrupted gateway runs before starting or stopping, while refusing to replace live or unsettled runs.
- Fixed TUI output scrolling so the scrollbar reaches both ends of its track, wrapped output stays aligned with the live head, and scrolling back to the bottom re-enables follow mode.
- Foreground guard startup and closure errors now include a bounded stderr tail, making early guard failures easier to diagnose without blocking a healthy guard.
- Linux workspace artifact builds now use the standard local builder when Barge run targets declare no matching local placement.
- Automated runs no longer block on gateway or Colima prompts when they inherit a terminal; they keep the gateway running and defer Colima profile migration until an interactive start.
- Ended Barge builder leases are swept before direct `effigy-release` placement, and failed recovery now points to the working profile prune command while remote-only placement falls back to the local builder lifecycle.
- Detached managed host listeners no longer inherit the invocation deadline of the command that starts them, so their own readiness timeout can finish before the listener is settled.
- Gateway setup now adopts legacy gateway logs, locks, and loopback state files so an upgrade can reclaim them for the unprivileged gateway.
- `effigy gateway setup` now resolves symlinked executables before staging them, so Homebrew and other symlinked installs work while privileged image reads still refuse direct symlinks.
- Foreground sentinels release fully settled custody when a terminal write fails, and verify owner exit before recording interrupted runs after earlier EOF.

## [0.15.0] - 2026-11-25

### Added
- `effigy run release <run>` is the supported way to drop a parked sentinel: it re-inventories the run's process group with the same membership the sentinel uses, names every live PID and signals nothing if anything is still alive, and only then asks that sentinel to drop its gates and record `released`. `run status`, a lock-wait timeout, `run stop` and `doctor` (`runtime.parked-sentinel`) name the holding run id, task, sentinel or owner PID, checkout path and state, and print the exact release command when a parked snapshot exists. An older sentinel that never wrote that snapshot cannot handle the request.
- `effigy gateway restart` stops the running gateway, if one runs, and starts this build, so an upgraded binary can take over a daemon that still serves an older one without remembering two commands; `--json` reports `action: "restart"` with the previous and the current build. `effigy gateway status` now names the running build in its text output and, when that build is not this binary, prints a structured warning whose next action is `effigy gateway restart`. On an interactive terminal, `effigy dev`, `effigy container up` and `effigy gateway up` ask once whether to reload an outdated gateway and reload it on this build when the answer is Enter, `y` or `yes`; a non-interactive run, `--json`, CI and fixture or test processes never prompt, never read stdin and never replace the machine gateway, printing the same warning instead.
- Task-started containers stay warm for five minutes after the last run finishes, and another run resets the countdown when it finishes. Set `EFFIGY_CONTAINER_IDLE_TIMEOUT_SECS` to change the wait or use `0` for immediate stop. Use `effigy container up --detach` to keep the stack running or `effigy container down` to stop it now.
- A whole-suite test census and assurance contract (task effigy#555): `docs/knowledge/test-assurance.md` states what the suite promises, the six proof tiers, the conditional families and their selector routes, and the rules a pruning wave must follow; `scripts/test-inventory.py` (proved by the new `test:inventory` selector) reconciles every collected nextest ID against a static source scan, attributing macro-generated and `include!`-spliced cases and naming every non-collected declaration's gate.
- Stage the development Linux artifact builder's source through the release profile's own supported host mount (effigy#715). A normal incremental `install:local` from a checkout the `effigy-release` profile does not share can now produce its matching Linux artifact automatically: the maintained `workspace:linux:artifact` task snapshots the checkout's tracked working tree (uncommitted edits included, Effigy state, secret files, ignored/untracked paths and submodule contents excluded by rule) into an owned `effigy-release`-profile child, stages the published Compose inputs beside it so the VM-hosted client can read them, binds that directory at `/workspace`, proves through the container that the bound bytes are the whole recorded closure (digest inventory plus source-file count), and copies only receipt-blessed artifact bytes, target and active version back into the checkout atomically. The checkout's project identity, caches and builder stay stable across incremental builds; changed source and deleted paths are refreshed in place; another checkout's staged source, an empty runtime-created directory, a missing or ambiguous profile mount, a symlink and an unreadable tracked path all refuse by name before compiling, while a link planted in the staged tree, or between the profile's mount and the owned child, is unlinked rather than followed out of it, and nothing outside the owned child is created or removed. A staged child that already holds entries without this checkout's own binding record is refused whole — nothing in it is written, cleaned, adopted or published — and the record is written before the first staged file lands as a `pending` record that proves ownership without claiming a closure, and the record becomes `complete` only once every file and its inventory were verified. Recovery never trusts the record for content: a staged file is rewritten whenever its bytes or its executable bit no longer carry the closure's entry, so a mode-only change in the caller is restaged rather than reused, and an interruption during an incremental refresh is completed by the next run instead of refusing forever. A caller or staged-tree edit during the build publishes nothing: the caller's current closure and the staged tree are re-proved against the compiled digest before any byte is copied back. The environment declares it with the new `workspace_source = "staged"` container option, which the private Linux builder sets; no VM, profile setting or mount is added or changed, and a release host still downloads.
- Prepare boot-complete Linux Stage1 readiness and protected config transition admission (effigy#732). Stage1 S1.3 now requests systemd 259 `systemctl is-system-running --wait` with a host remaining-absolute deadline that keeps the 120 s reserve; only `running`/exit 0 admits, and degraded, unknown, timeout, transport, nonzero or missing terminal facts refuse. After wait, the reviewed probe must match the same boot and VM. Post-stop config comparison is semantic: structure, order, attributes and tails stay exact, originals and hashes are retained, and only source-reviewed leaf rules may change — `Identification/VmUptimeInSeconds` and `UsbConnectHistory/USBPort/Timestamp` when both values are non-negative integers and the later value is not smaller. A `NetworkAdapter/VMNetUuid` rewrite stays unadmitted because the published Parallels NetworkAdapter schema does not define that field or say whether a rewrite is a per-session diagnostic or a virtual-network identity change; a syntactically valid UUID is not a harmless transition. Source controls only: no VM, SSH, account or service effect.
- Source-admit the accepted narrow Parallels disk-association mechanism `parallels-host-inventory-trust-v1` (effigy#774). For pinned Desktop 27.1.0-58756 and registered VM `433c9e5b-…`, a complete freshly authenticated host inventory is trusted to describe every block device presented to that same VM/guest boot; it cannot detect unreported or stale/misreported presentation and is not independent presentation proof. Inventory completeness requires exactly one optical device matching the registered config's one CdRom. Serial is an informative observation. Source admission of the verifier is not a fresh read or native credit. Controls inject fixture transport; no VM or guest effect.
- Bind the fixed Parallels host-inventory reader to its boot handoff (effigy#782). The helper bytes are pinned by a committed literal in `linux_disk_association`, not by a digest the helper computes from itself, so modified helper bytes refuse. `read_inventory` takes the stage's already authenticated boot identity and a guest boot-original reader, calls it once immediately before and once immediately after the one bounded dispatch, and derives the selected VM UUID and home from the helper's own output; a changed or malformed bracket, a nonzero or unwaited exit, a timeout, a resource or output-cap refusal, an over-cap, partial or non-ASCII read, a malformed read and another VM all refuse rather than becoming a host record. The diagnostic observation stage now assembles the complete association record inside its same-VM boot bracket and feeds it through production `setup.verify_disk_association`. The outcome stores that fact document (raw config, descriptor and host-read stdout/stderr as bounded base64 envelopes with length and digest), because `setup_plan` E7* re-verifies that key as facts; the reduced verify result is kept beside it and is never the stored record. Controls use fixture transport; no VM or guest effect.
- Route the fixed Parallels host-inventory reader through the supported CLI instead of the withdrawn SDK (effigy#792). Parallels KB 130091 states the Virtualization SDK is unsupported from Desktop 19.3.0 and directs automation to the CLI, so the one fixed read is now the documented configuration read `prlctl list --info <vm_uuid> --json`: the bundle CLI pinned to the exact binary the retained 747 occurrence ran (Desktop 27.1.0-58756, canonical path only — the `/usr/local/bin` wrapper alias refuses), executed in the retained environment through the occurrence's own supervised route: the handoff dispatch runs through the same recorded-step call with the same inputs, resource monitor and stage deadlines as every other fixed prlctl call in the stage, behind an adapter that re-checks the fixed argv, stdin, timeout and cap; the entry control asserts the monitor, deadlines, pinned inputs and environment that reach that dispatch. The helper verifies that tool custody by local metadata, runs the one bounded dispatch, parses the genuine retained 747 JSON grammar exactly (duplicate keys, an unknown or second hardware section, a changed data-disk/optical/USB field, a nested object under an allowed section and a JSON 1 standing in for a pinned true all refuse) and passes the exact original stdout through, so stored fact documents keep the genuine CLI bytes and the caller re-parses them with the same parser. The reader is now executable and owes no external source; the SDK scaffold (`PARALLELS_API_VER`, `PRL_HANDLE`, `SOURCE_GAP`) is retired from the dispatch path and kept only as recorded history — that route was never executed and no receipt claims otherwise. The association binds the CLI VM/home/hardware to the registered XML, the sole image-backed internal data disk, the reviewed optical/USB shapes and the boot bracket; it carries no host serial and infers none. The inventory remains configuration evidence under the accepted narrow Parallels trust, not independently observed presentation. Controls exercise the genuine retained CLI stdout offline with fixture transport; no prlctl process, VM, SDK or guest effect ran.
- Colima C2–C6 proof stages now support launch-time windows naming their exact original predecessor receipts. Planning and launch verify the complete genuine chain before the claim, with C4’s first-use input directory required absent; existing stage budgets, steps and plain proof requests are unchanged.
- `~/.effigy/config.toml` can set bundle inputs for the whole machine. A `[bundle.<name>]` block, matched on the bundle's declared name for a path, Git or OCI base exactly as `library_mounts` already matches, accepts `inputs`: values for that bundle's declared `[[inputs]]`. They sit above the bundle's own `default` and below the project's `[bundle]` keys and `effigy.local.toml`, so one machine-local edit (for example `inputs = { php_version = "8.5" }`) moves every project using the bundle while a repo that sets a value keeps it. Values are validated against the declared input names and types: an undeclared or wrong-typed value is ignored with a warning naming the file, the bundle and the input rather than failing every checkout that shares the file, and a block for a bundle the project does not use does nothing. The warning keeps the retired-config notice's contract: a nested Effigy invocation stays quiet on stderr while a `--json` child still carries it in its own envelope. `effigy config inspect` reports each effective input and its source (`php_version = 8.5 (user config)`), and `--json` carries the same facts under `bundle_inputs`.
- A new opt-in `EFFIGY_RUN_DEADLINE_MS` gives one invocation a single absolute deadline, sampled once at process start on the monotonic clock. Admission (including a hung hook and a late grant), the workload and Effigy's own settlement all draw on the same ceiling, with a stated 10-second settlement allowance; a deadline that cannot fit the allowance refuses before anything starts, admission expiry refuses with a typed `deadline` decision before the workload spawns, and any settlement that is not positively complete is reported as an interrupted run with residue, named retained resources, no completeness footer and exit 124 — never success. Nested Effigy children receive only the remaining workload budget, so they cannot extend the parent's deadline. The run's evidence line and the task JSON record the clock, an observable origin and the remaining time observed in each phase. The feature is off by default and changes nothing when unset.
- Project container inventories refuse incomplete, duplicate or replaced full-ID inspect answers. Docker and Colima adapters also expose inventory and image inspection under one caller deadline; expired reads launch no engine process.
- **Workspace creation uses a complete gate-scoped ID difference.** The environment's one frozen Compose apply journals `environment:gate-scoped-id-difference`. Full before/after inventories must match the frozen project, service and checkout ownership labels and immutable image identities; attached IDs stay attached. The inference excludes concurrent Effigy activations through the environment gate. A same-user actor forging identical labels inside that window is outside v0.15's guarantee. Unreadable or incomplete evidence produces no receipt, and retries never reapply or fabricate attribution from a later inventory. Missing journal evidence is Unknown. Newly created Colima containers may carry explicit reference/resolved-ID evidence with matching references and stable pre/post resolution. Attached reference-only rows instead report reference and matching rendered config hash, with no resolved container-image ID: a pre-window tag move is undetectable there. Partial extra-hosts overrides preserve custom service networks. Digest-pinned references remain explicit. Missing nerdctl one-off labels require matching Compose membership, name and frozen network evidence. Same-user retag/restore inside the gate is excluded; detected tag moves refuse. Workspace attribution requires a sealed render with explicit managed, scope and checkout labels; ordinary unsealed applies provide no creation receipt. Docker observations and apply plans pin the recorded context or endpoint. The pre-apply expectation distinguishes required fresh services, verified dependency image-reference replacements and the workspace predecessor. Workspace environment, mount and entrypoint edits may recreate at the same image reference: exactly one new workspace ID replaces the absent predecessor, while unchanged services stay attached and extra/foreign IDs refuse. The v5 receipt records image capabilities and the workspace predecessor separately from required creations; container-up JSON exposes the image-identity evidence.
- **A container-mode workspace is prepared for its guest.** Host Prepare publishes an immutable guest context and a version-locked Linux Effigy into the container, outside the bind-mounted checkout. Activation publishes it — `effigy container up`, a task's environment apply and the workspace handoff all go through the same Prepare — so the recovery command the entry refusals name really does repair the state. The context carries: `/run/effigy/context/<generation>/context.json` with the exact host and guest versions, the executable digest, the protocol, and the checkout, environment, container and VM-boot generations it belongs to; `/run/effigy/bin/<digest>/effigy` in a guest-private store that new invocations reach through `/usr/local/bin/effigy`. The artifact family is the image's platform **and** C library — a glibc image takes the `*-gnu` artifact and a musl image the `*-musl` one — and an image whose libc the host cannot prove, or that has no artifact for its family, refuses Prepare instead of running bytes built against another C library. The digest is verified, not declared: the artifact must carry a producer receipt naming its target and SHA-256, a release download must match the checksum the release publishes beside it, and the executable the guest will run is re-hashed in the container. A guest authenticates it with one digest probe, so a multi-megabyte executable never lands in a bounded command's stdout budget. A published generation and an installed executable are never rewritten, so a run that started on one keeps its exact bytes. Hybrid mode publishes none of this. The context document is `effigy.workspace-context.v1` (contract 052 §8.2, §8.5).
- Add a live-state progress source and a feedback lint ratchet for migrating legacy spinner construction.
- **Environment and Colima profile progress shows live state.** A container environment transition is one step whose label moves with the work: while it waits it names `Gate(Env)` and the holder the gate's own body records (run, pid, task and process state), then each reconcile phase and what it observed (the published render, the record it wrote, the live runs attached, the backend effect). A refused transition shows the live holder that refused it, and every frame carries the elapsed wait. `effigy container profile repair|reset-runtime|resize|recreate|purge|prune-health-pid-files` run under the same live step: the profile operation now running, how many Colima calls it has left, and the state `colima list --json` last reported for the profile. Timeouts, gate authority and repair behavior are unchanged; the lint baseline for these sites is reduced to zero.
- **Linux runs the operator gateway from a launch-only systemd user unit.** `effigy gateway setup` installs and enables `~/.config/systemd/user/effigy-gateway.service`, whose only actions are `effigy gateway up` at login and `effigy gateway down` on stop; the daemon's kernel Run stays the lifecycle authority, so the unit declares no restart policy and `systemctl --user restart` is an ordinary reconcile request. A login-less boot start is your explicit `loginctl enable-linger "$USER"` opt-in (undo with `disable-linger`). After the administrator step, setup re-execs the installed binary as you and binds the configured low ports to prove the `CAP_NET_BIND_SERVICE` capability, refusing a changed, linked or group/world-writable binary, and refusing an image this account cannot execute (`launcher.unit: "stale"`), because an execute bit alone does not mean the operator can run it: the check follows the account's real access, including POSIX group precedence for a root-owned image. An access refusal names the bit that decided it (owner, matched group or other) and the `chmod` for that bit with the path as a safe POSIX shell word (single-quoted, so `$`, backticks, backslashes and quotes arrive literally), rather than advising an other-execute bit a matching group ignores; an identity refusal (a link, a foreign owner, a writable image) names the install recovery instead, because no permission bit can repair it. `gateway status --json` reports the observed `launcher` facts and recovery commands, and `gateway setup --remove` removes only unit and capability records Effigy wrote. A replaced binary is reported as a missing capability instead of being trusted, a link at the installed path is refused for the unit and the capability, an upgrade rewrites the owned unit to name the image setup ran, and a rollback that leaves the unit naming a deleted, linked or no-longer-owner-only image is reported as `launcher.unit: "stale"` with the restore and `effigy gateway setup` routes. A changed definition disables the login activation first, so a user manager that cannot be reached, refuses or does not answer keeps the unit installed and not enabled and prints the exact `systemctl --user` commands that finish the enable; an `enable` that fails after writing the link is observed as enabled, because the link is the fact, and a repeated setup whose unit is unchanged reports the link it keeps. Effigy never deletes an activation entry: `systemctl --user disable` removes it and Effigy re-observes the result afterwards — even for a disabled unit or a missing activation directory — refusing with the exact command (and deleting nothing) when an entry is there or is not its own link, and a missing unit directory counts as no activation so a fresh or partially removed installation still tears down; an activation directory that is a symlink, is not a directory or is owned by another account is an identity failure refused with the move-aside recovery (never a `chmod` through the link), a directory refusal's `chmod` is one quoted shell word naming the directory that failed rather than the service entry inside it, and only a mode problem is repaired by that command; `gateway status` keeps a foreign or unsafe activation as its own refusal (it is never reported as merely disabled, so its advice cannot hand the manager a path Effigy refuses), and an unsafe unit file is named as that file rather than as an unrelated directory, the unit file must pass the same owner-and-mode trust the kernel applies (a foreign-owned or foreign-writable file is `unsafe`, never `installed`, and removal refuses it before any `systemctl` request), and a post-request activation that is foreign or unsafe is reported as that refusal rather than as a missing link — after `daemon-reload` as well as after `enable`, and in a failed rewrite's recovery, which also re-observes after a failed restore (typed and neutral, so no nested message carries enable advice), names an unreadable, missing or changed unit file as what it is, and describes the activation it observed instead of claiming it is off — with `enable` offered only for a verified absent activation and a unit file to enable; a changed definition disables the activation before it rewrites the unit and refuses if it remains. `setup --remove` completes the filesystem removal and then reports a `daemon-reload` that refuses, cannot be reached or times out, with the exact `systemctl --user daemon-reload` command, instead of a silent teardown. A failed unit rewrite restores the previous file's activation and says the installed route still works, never enables a unit the operator had disabled, and only calls a restore successful when the restored entry verifies as Effigy's own link.
- `effigy bundle sync`, `bootstrap`, and deploy provider resolution show what they are waiting on as time passes: each bundle or catalog source names its exact revision, a `setup` or `start` phase names its selector, and a git provider fetch names its source and pin, with elapsed time on every frame. Immediate outcomes stay one line.
- Run control for every run: `effigy --run-id <key> <task>` names a run, `effigy runs` lists them, and `effigy run status|logs|stop <run>` inspects and stops one. A managed task's `--detach` returns once every workload has started.
- `effigy container <NAME> restart <process> [<process>...]` restarts only the named host processes and the processes that depend on them, in dependency order, while the containers and other host processes keep running. Its `--json` payload is `effigy.container.restart.v1`.
- `data_from` on `[containers.<env>]` borrows another environment's service data volumes, so a container environment and its hybrid twin see one database and one bucket per checkout.
- Managed host listeners: `[[containers.<name>.host_processes]]` with `listener`, HTTP `readiness`, a `route` and `depends_on`. Effigy verifies the declared port, publishes the route and withdraws it after three consecutive probe misses.
- `effigy container <NAME> shell --command <CMD> --bounded` runs a finite command with a deadline and byte bound and reports `effigy.container.bounded-exec.v1`.
- `EFFIGY_ADMISSION_HOOK` gates `admission = "heavy"` tasks with the launcher's own command, held for the whole run.
- `effigy gateway setup-tls` and `gateway up --private-state-root <DIR>` give a disposable, unprivileged gateway instance its own trust and route state.
- `effigy fmt rust <FILE>... [--check]` formats an explicit Rust file set with rustfmt and each file's nearest config; `effigy fmt-rust` is the built-in's explicit spelling when the repository owns the word `fmt`.
- Catalog sources: services resolve from the project's `infra/dev/catalog/`, a bundle's `catalog/` or a declared `[catalog.sources.<name>]`, and a source that is behind updates itself on the next `dev`, `bootstrap` or `container up`. `effigy bundle sync` stays the explicit command, and `update = "manual"` makes a source strict.
- Optional task `description` and `group`, and `visibility = "internal"`, with the same shapes for every task definition.
- The release platform: `effigy release run`, `resume`, `approve`, `receipt` and `release --plan`, with named `[release.identities]`, `[release.targets]`, `[release.artifacts]`, gate `stage` and `approve`, and checkpoints at every boundary. An existing shorthand `[release]` runs unchanged.
- Environment-aware deploy: `effigy deploy model [<ENV>]` and `effigy deploy export <PROVIDER> [<ENV>] --path <DIR>` resolve sparse overrides over the shared model and report `environment`, `provenance` and `missing`. Plans are offline and secret-free, and `apply`/`redeploy` refuse as not yet supported.
- Per-run scratch on a configured volume: with `[scratch] root` set, a run's directory is `<root>/effigy/<run name>/`, still exported as `TMPDIR`, `TMP` and `TEMP`.
- Project-owned JSON contract validation: `[contracts]` declares the schema index and selection contract, an index may carry `payload_schemas`, and `effigy contracts check-json --validate-selection` replaces `contracts validate-selection`.
- **`install:local` signs what it installs on macOS.** The binary it activates carries one stable local code-signing identity, `Effigy Local Signing`, so successive rebuilds keep the same designated requirement instead of looking like a new program to Gatekeeper. The identity is reused if the keychain already offers it and provisioned once in the user's own keychain otherwise, with no `sudo` and no trust change. `EFFIGY_LOCAL_CODESIGN_IDENTITY` pins a different identity, `EFFIGY_LOCAL_CODESIGN=off` skips signing, a refused signature fails the install before activation, and non-macOS hosts are unchanged.
- **A container render can be sealed and verified before it is applied, then published by the one fenced publisher.** `effigy_kernel::objects:: Objects::seal_for_preflight` hands the frozen closure to one helper that mints a random token, locks an owner lease (`preflight-<token>.lock`) *before* creating `state/staging/preflight-<token>/` (`O_EXCL`/0600, synced content and directories), verifies the tree with the kernel's closure verifier inside the caller's deadline, and returns a typed `SealedPreflight` receipt (digest, token, verified-at, byte/mode inventory). The calling thread performs no filesystem work, takes no gate and publishes nothing: a helper that outlives its caller can only write its own leased private tree, and a later call cannot race or remove a live lease. `Objects::publish_sealed_desired` is the existing fenced publisher consuming that receipt — same intent, objects gate and reference transaction — re-verifying the tree under the gate, moving it with one exclusive no-replace rename (`renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on macOS; a filesystem without one refuses rather than replacing), verifying any concurrent winner in full against the receipt's bytes, digest and per-entry private modes (including existing canonical objects and consumed-receipt replay), refusing any altered seal still present even when canonical bytes already exist, and reclaiming one provably dead seal artifact per publication after its own fenced commit. The staging token records the minting process's pid and incarnation before any file exists, so a live helper is never raced even between creating its lease and locking it, and a crash in that instant leaves a lease a later publication provably reclaims instead of accumulating. Otherwise removal needs positive proof — an absent lease, or one that can be acquired; a lease that cannot be opened or inspected leaves the tree untouched. Receipt consumption is refused unless the run is owned by an environment and its `Gate(Env)` is held, so the objects gate and a run fence never stand in for that authority. Recovery is infallible and post-commit, so residue can never turn a committed publication into a failure. Replay is idempotent, and a private tree altered after sealing never becomes canonical. The kernel's object verifier also refuses an entry the closure digest cannot name, such as an extra empty directory.

### Changed
- Changed the handover and multi-child fault matrices to run in smaller deterministic parts while preserving every fault point, observation and oracle.
- A workspace container running the legacy production context now behaves the way Effigy behaves on the host: it reads the checkout's `effigy.toml` with its includes and bundles, resolves tasks, built-ins, exec aliases and every deferral form normally, and runs them in the container it is already inside. The earlier pinned-manifest task classification, the in-container task allowlist and the long host-authority refusal are gone; the only refusal left is the one thing the container cannot do, a task explicitly declared `run_in = "host"`, which now fails in one line naming the host checkout. This restores `effigy prep` in deferring legacy sites (effigy#1044) and the ordinary declared tasks that the removed allowlist refused (effigy#1015).
- Knowledge contracts are current again: contract 052 drops its 893-line deferred sequence appendix and pre-reduction workspace API reference, architecture 032 is a short map instead of a repeated implementation walkthrough, contracts 005 and architecture 020 drop dated install, incident and qualification narrative while keeping every live runtime, gateway-identity and health rule, and `contracts/release.md` is the current sequence and rules instead of a dated authorization ledger. The completed structural contracts (021, 022, 023, 024, 026, 027, 028, 029, 030), `architecture/022` and `053-workspace-activation-interface.md` are retired, with their still-normative deploy module, state-domain and test-placement rules moved to the package map and test assurance.
- Bundle sources refresh once, when a command starts, and the command keeps the bytes it selected until it exits: a refresh by another command never removes them, and a running task or managed process no longer switches sources mid-run. Source paths in running steps are no longer rewritten. The machine-wide known-version hint is gone, so a read reports a behind source only when its declaration changed, and setting `EFFIGY_GIT_BUNDLE_REMOTE_CHECK_TTL_SECS` no longer warns.
- Doctor's manifest shape findings now come from the production manifest parser instead of a schema table maintained beside it, so a key or value is reported exactly when the loader refuses it and each finding names the narrowest refused key path. The `manifest.schema.unsupported_key` and `manifest.schema.unsupported_value` check ids become one `manifest.schema` id, and manifests that declare a task `admission` no longer produce false unsupported-key errors.
- Pane colour is now live-only, and the extra surfaces the simplification audit found unneeded are gone. A pane shows typed styles while it follows a running producer, and a log you attach to or replay later is the plain redacted text the canonical log holds; the persisted `.styled-tap` window and its readers are removed. A host log left by the raw-log writer is no longer converted automatically: the first start after upgrading refuses, names the path, and leaves its bytes untouched, so move it aside once. `gateway up`, `down` and `setup` still record one bounded operator event, now with a fixed caller identifier instead of an ancestor chain, controlling terminal and marker list. QA-group records keep declared members, one admitted run and member history without the always-null scheduler and build-timing fields or the repeated coverage prose, and `container cache list` names an `efv-` cache it cannot classify as `unknown` instead of reading its contents or guessing from a foreign name; the global `--kind` filter is refused. The managed TUI's `y` "Export transcript" action and its separate `.effigy/exports/managed-tui/` writer are removed.
- `effigy doctor --deep` runs the `health` task while the shared repository walk runs, instead of after it, so a deep scan on a large repository takes about the longer of the two rather than their sum. Findings, check order and the JSON contract are unchanged. If the walk runs out of budget, a health task that finished keeps its findings and reports `complete`, and one the deadline cut off reports `budget-exhausted`; previously the health task was always reported as skipped.
- Simplified internal container operation plumbing while retaining explicit consent for data wipes.
- A declared task whose name matches an Effigy command (for example `doctor`, `tasks` or `release`) now routes by its own `run_in` and binding like any other task. Previously a default container forced such a task onto the host by name. Declare `run_in = "host"` to keep it on the host.
- Improved command failure reporting while simplifying CLI option routing.
- Human errors from `effigy` now lead with a short plain-English headline, an optional one-line explanation and a clear `Next:` action, with machine-oriented context — manifest paths, catalog lists and backend diagnostics — in a separated `Details:` block underneath instead of glued onto one long run-on line. `effigy_ui::HumanError` gained `explain`/`detail` builders and `render_warning_text()`; existing errors that set neither keep their exact earlier text and `--json` shape, and `error.human` only gains a `details` array when one is present. The day-to-day `RunnerError` variants (manifest read/parse/compose, task routing, container surface and runtime policy, the environment capability refusal, and the gateway variants) are mapped onto it, so they no longer fall back to a raw `Display` chain (effigy#1090).
- Manifest, bundle, and retired-config errors and warnings now read in short, plain English with a clear `Next:` action up top and a separated `Details:` block underneath for paths, bundle pins, declared input lists, and keys, instead of dense multi-clause run-on paragraphs.
- Improved container bring-up, readiness wait, workspace cleanup, runtime/ownership refusal, bundle preparation, and secrets human errors to surface short plain-English headlines, `Next:` actions, and separated `Details:` blocks while preserving `ManifestError::Compose` structure through bundle preparation and keeping `effigy.command.v1` JSON envelopes backward-compatible.
- Applied rustfmt formatting to the two files touched by #1093; behavior is unchanged.
- `container up` activation and preparation report their own state instead of a fixed label. Compose's whole-stack step moves to the restart-policy read once Compose returns, and a shared service's step does the same, so a stalled `restart: unless-stopped` read never shows a finished Compose call. The creation-time policy load names the preparation stage now running (checkout identity, declaration with ports and loopback, render inputs, the second declaration resolution that follows them, render, mount sources), and environment activation draws only the transition's own live step instead of a second fixed one. A declared `[containers.<NAME>.health]` check that answers a definite status outside `2xx`/`3xx` is refused at once with the status it observed and the primary container's last output, instead of spending the whole health budget on an answer waiting cannot change (effigy#455). Only a complete status line counts as that answer: the probe reads one bounded line across partial reads, so a split response or a peer that closes after a prefix keeps the budgeted wait instead of reporting readiness or a mismatch it never observed. That container is the identity the runtime's own row reports for the service, so an explicit Compose `container_name` reads its own logs and is the one the diagnostic and `waiting_on` name. That identity is carried from the readiness probe's own observation, so naming it costs no extra runtime read; a wait that observed no services reads it once, under a live step naming the runtime row it waits on; the failed container's log tail is read under its own named step too, and a log read the runtime does not answer is reported as unavailable. When the runtime cannot name a container, the diagnostic describes the environment and its primary service instead of calling the environment a container. The restart-policy apply that follows Compose names its own stages — the Compose declaration read, the runtime inventory read, then the update — for the whole stack and for each shared service, so a stalled read never claims an update was sent.
- Census self-test and the Cargo-route / TMPDIR hygiene detectors now prove named scanner and detector claims on owned fixtures: include! / file-module / tokio / unknown-gate attribution, ignored-missing uncovered, ignored-flag mismatch, unrecorded vs stale Cargo routes, and bare vs hardcoded vs quoted-string `mktemp`. `effigy test:qa:static-guards` runs the synthetic trees; live `test:inventory`, `qa:docs:cargo-routes` and `qa:docs:mktemp` stay the repository checks (effigy#591).
- Focus the compiler-feedback inventory tests on distinct detector claims: the synthetic renamed-helper case is folded into the real rustc alias-resolver fixture, the string/comment lexing cases into one code-only contract, and new controls pin the test-target diagnostic skip, the `steps::step` migration row, char literals (plain and escaped spellings), lifetimes, raw strings, the missing-sink refusal, the sink's one allowed non-import mention, and the migration message's marker text. The production detector is unchanged (effigy#593).
- Changelog entries are recorded as `changelog.d/` fragments, one per change. `effigy changelog validate`, `analyze` and `extract`, and the release `status`, `--plan` and prepare, read them beside `CHANGELOG.md`; prepare folds exactly the planned set into the new version section, deletes those fragments and leaves `[Unreleased]` empty (effigy#804).
- Run hosted tests in complete, checked cohorts on both operating systems while retaining the full unpartitioned release test gate. Bound cold-start fixture contention, reuse immutable fixture digests and end readiness windows on observed completion so test jobs finish sooner. Preserve child handoff data when its source descriptor overlaps a reserved child slot.
- Shortened terminal progress labels, kept live counts and useful blockers, and show compact elapsed time after two seconds. Container preparation, restart policy and environment waits keep runtime details in verbose output; the rendered-stack line no longer names a stale file path. Leading `--verbose` exposes detailed progress for every command; deployment, bootstrap, gateway, vault, workspace, volume and doctor progress keep concise terminal subjects and preserve exact probes in detailed output.
- Reduced duplicate kernel supervision scenarios and replaced minute-long test waits with checks for route retention, stopped-holder protection and fresh settlement budgets.
- Host readiness and managed waits now use complete journal observations shared by activation, dependencies, status and panes. Missing event notifications cannot erase a wait or announce a workload that never started. Exact child generations, readiness budgets and running older supervisors retain their existing guarantees.
- Workspace activation now validates reservation and resume bindings together through the workspace-session owner, preserving predecessor access and exact cleanup custody across failed successor attempts.
- Consolidated integration fixtures for Rhai task calls and scoped gateway aliases, and reduced the default permissions traversal sample while retaining the full-scale native acceptance test on demand.
- Simplify supervised child descriptor setup by preparing reserved source and destination mappings together, preserving the existing fd 10/11 handoff and cleanup semantics.
- Consolidate engine, progress and CLI inventory regression tests while preserving catalog boundaries, public command spellings and terminal behavior.
- Linux artifact builder preparation now makes one decision from a shared inspect record, preserving strict ownership, source and capability checks before reuse or recovery.
- Container up and workspace activation now share their integration order, preserving attached cleanup, detached partial exposure and workspace recovery. Workspace handoff no longer carries redundant gateway startup and route registration plumbing.
- Manifest fragments, bundle defaults and direct deserialisation share compatibility normalisation and notice collection, preserving include conflicts, local overlay precedence and bootstrap setup replacement.
- Repository validation runs workspace clippy once through `validate`; shortcut descriptions now state their actual coverage. Shared-process ambient regressions use one explicit cohort shared with the CI partitioner, and the deferral fixture restores cwd through the common guard.
- The `start_after_ms` deprecation notice now names removal in v0.16 and directs manifest and bundle users to express prerequisites through readiness and dependencies. Configured delays continue to run throughout v0.15.
- Narrow hosted shared-process test replay from seven cohorts to two per operating system, retaining ambient library and gateway coverage alongside the complete sharded nextest suite, example compilation and doc tests.
- Clear the retired-concepts baseline: released `changelog.d/legacy-*` fragments are now frozen history exempt from every retirement, over-broad patterns that collided with live code (`Next Task`, `effigy.run-status.v1`, the shared checkout-generation/fence labels, `verify_binding`/`binding_identity`, `executable_identity`) are tightened with the live use cited, and point-in-time evidence (test-value rating snapshots, the secret-audit allowlist, the Acow packet helper) plus tests that assert a retirement message are explicitly allowed.
- Strengthened container tests to check typed refusals, exact routing and lifecycle outcomes, secret delivery, and isolated host-file updates. Consolidated repeated fixtures while preserving process, custody, deadline and handoff checks.
- Lifted the Containers-crate tests rated 6 or below to floor 7: 35 data-only variants folded into table or phased tests, one duplicate removed, and 19 weak oracles sharpened to exact typed outcomes, with a further 80-plus overlapping keeps merged by family and hardened the same way. Net result is 89 fewer test declarations with no lost behaviour and no product change.
- Consolidated repeated root runner fixtures into named cases that preserve their assertions while checking related options and inputs together.
- Consolidate redundant gateway, managed fault, and lifecycle test declarations while preserving their distinct behavior checks.
- Round 4 B8 test-value sweep (effigy#914): folded data-only Rust test variants into table tests and sharpened weak assertions across the remaining root/library crates and the kernel custody/session suites, cutting 81 test declarations with no lost behaviour. Retired-key, stale-install, JS bootstrap-layout, gateway legacy-identity, park-reacquisition and post-write refusal families now prove the same contracts from shared tables; exact-argv, error-kind, content round-trip and causal liveness assertions replace loose substring and one-sided checks.
- Consolidate duplicate workspace, exec, and runtime preparation tests while strengthening assertions around refused operations and their observable effects.
- Consolidated duplicate CLI output and execution pipeline test cases while keeping each distinct refusal, filter and handoff outcome asserted by name.
- Changed qualification and hygiene tests to share repeated boundary cases while keeping each distinct refusal and acceptance assertion visible.
- The repository's test quality tables are current: every row that changed, arrived or was recorded as an exception across the round 4 test-value work has been re-rated against the clarified cost rule, the 422 rows whose tests no longer exist are gone, and the 151 merged or new survivors are in. The tables now record `b5b54db3538b57416f8cc1b8d0fb1e8ec0d0bae8` as the rated commit with a body hash per row, so `effigy qa:quality:tests` reports no drift. 119 scored tests still sit below the floor of 7 — presentation echo, substring oracles and a few overlapping siblings rather than lost custody, refusal or identity coverage — and the summary names each improvable one. The table's drift check also sees `async fn` test items again, so an async test can no longer disappear from the tables as a silent "gone" row.
- Container tests group adjacent progress-frame cases under shared contract entries, exercise shell and exec handoff-local behavior through one host-probe fixture, and assert the complete staged-identity refusal reason.
- Consolidate overlapping gateway, progress, and host refusal test entrypoints while retaining process fixture helpers and real custody proofs.
- The test quality tables are current again after the round 4b work (PRs #957-#959): the 65 rows whose body changed are re-rated, the 36 rows whose test was merged into a consolidated entrypoint or converted into a helper are gone, as are six duplicate Python rows that named a class which never declared the test, and the 19 survivors, including four new drift-tool tests, are in, and 25 Python rows now name the class that actually declares their test. Where a consolidation moved the overlapping sibling away, uniqueness rises; where a substring became an exact typed panel, refusal or whole row, effectiveness rises. 39 scored tests remain below the floor of 7 instead of 119, and the summary names each one with its reason. The tables record `5db5437b48de595c5a597036da4c7013ef658b74` as the rated commit, and `effigy qa:quality:tests --summary` reports no drift. Its Rust item scanner now skips raw strings, char literals, lifetimes and comments, so a brace inside one of those no longer ends an item early, hides a test from drift or reports an untouched row as changed.
- The Round 4c test quality pass brings every scored test to a rating of 7 or higher, consolidates duplicate refusal accounting coverage, and moves the anchor timing utility behind an on-demand ignore gate.
- **The standard execution pipeline carries facts instead of re-reading them from text.** A supervised suite's result now carries the exit code the session observed, so `effigy test` reports the code even when recording it in the run journal failed, and no consumer parses an `exit=` display record back into a status. A task run's secret values, the aliases resolved in them and the values it would otherwise inherit are resolved in one place (`task_secrets` for the delivery policy, the host-alias owner for the resolution) instead of three near-copies across the standard, sequence and managed routes. A local-dev vault read now distinguishes "this machine has no local-dev key yet" from an unreadable vault or an unsafe key, so the second kind fails with its own message instead of hiding behind an interactive upgrade prompt. `effigy config inspect --json` propagates a selected value's render error rather than reporting a placeholder, and the JSON and text forms share the one rendering.
- Hardened six small low-scoring modules to rubric floor 6 and consolidated four duplicate helper families to single owners: typed `ScanError::BudgetExhausted` with non-UTF-8 binary handling in `effigy-scan`, typed history records in `effigy-state`, typed budget matching in `effigy-doctor`, an explicit testable self-executable order in `effigy-core`, one `style_text` owner in `effigy-ui`, scoped lock guards in `effigy-builtin`, plus shared `parse_mount_parts`, `shell_quote`, hex/sha and task-engine `Tail` owners (effigy#932).
- `container_command/support.rs` is now a module of owned jobs instead of one grab-bag: readiness and its declared-health refusal, runtime identity, gateway TCP aliases, pinned host ports, shared-service ensure, shared Compose transport, the runtime commands and volume removal, report annotations, repo scope and the workspace-preparation seam each live in the module that owns them. Failures that used to be classified by matching message prefixes are typed where the error originates: `effigy-containers` decodes an engine's own "not running" answer once into `EngineAbsence` (so a daemon refusal printed on stdout counts), and a gateway endpoint-store refusal carries `EndpointStoreRefusal` into `RunnerError::GatewayEndpointStore`, so the detached activation envelope takes its `failure_kind` from the type rather than the sentence.
- Split container lifecycle handling into command-owned modules with shared preparation, reports and runtime integration effects, preserving command behavior and failure diagnostics.
- `deploy` now decodes a service `runtime` and a backing-service `mode` once into a closed set, and reports exactly what the manifest declares: the warning-text guess that could turn a `mode = "managed"` resource into a migration notice is gone, and an unsupported `code_ref` kind is refused with the accepted forms instead of planning an unpinned deployment. A Rhai task that calls `effigy.run(...)` or a feature helper now receives the failed command's own sentence and its JSON payload, including the run-control and admission details it used to drop.
- Kernel fault scenarios hold workloads during anchor pinning and distribute the environment fault matrix across independently scheduled parts.
- Closing or merging a pull request cancels its in-progress CI runs, and close-event workflows skip every job.
- Remove unconsumed internals and clear the retirement sweep. Container operation plans are no longer built and dropped at the runtime read/data and runner data/exec/down call sites (the lifecycle reset confirmation plan remains, and the thrown-away constructors are gone); the `effigy-process` process-group observer writer, its notification helpers and `ProcessSupervisor::process_ids`, which no caller installed or read, are retired with the always-false builtin test-child evidence fields that depended on them; and the unused `ResolvedExec::command_string` helper is removed. The container-to-host path mapping no longer appends a separator when it maps the container working directory itself, matching the existing host-to-container case, and the exec capability probe's bash-present branch now has a real detector beside the bash-miss fallback. The retired-concept registry allow-lists the shared-render fixture that proves the retired interpolation value is absent, records the reviewed Created-builder compatibility label reads, and now reports a clean sweep.
- The repository's validation instruction now names the checkout binary by its absolute path (`"$(pwd)/target/debug/effigy"`): a host admission hook that reads the admitted image from the process argv resolves a relative `./target/...` against its own working directory, not the request's, and refuses the run as an unidentifiable workload. The admission guide records that contract — the request's `cwd` and `root` are the paths a hook resolves an image against, and Effigy's own wait for the hook stays bounded by `EFFIGY_ADMISSION_HOOK_TIMEOUT_MS` — and the troubleshooting guide maps the `oxide: waiting for the admission lock` notice to its Oxide pool owner, the selector step's finite lifetime that ends the wait, and the read-only `oxide status` diagnosis, without pool mutation or a plain-Cargo escape (effigy#948).
- Code that names a scratch location now resolves it instead of hard-coding `/Volumes/Builds/scratch/effigy`: the consumer-shapes proof writes under the run's temp directory and stages under the configured `[scratch].root` (or a root the owner names), and worktree teardown archives run logs under the configured root, or under `$HOME/.effigy/run-log-archive` when no root is configured (effigy#952).
- Wall-clock-bounded proof fixtures no longer race the host's scheduling, so a loaded machine reports the behaviour they assert instead of a spent budget. The workspace-integration orchestrator's budget checks read a clock the adapter supplies (production keeps the monotonic clock) and its fake adapters advance that clock themselves. The detached runtime-integration success proofs declare the fixture's original two-second readiness budget stretched by one measured host spawn round trip, instead of a flat two seconds that spent itself on fork latency. The nested remote-deadline proof measures the run's life from the adapter's launch to the enforced stop (excluding start-up and publication) and installs the model session's exit trap before it registers. The detached-capture inventory proof holds its caller's deadline at a frozen reading until the workload publishes its own identity atomically, then spends the same deadline, and the bounded secret-delivery helper publishes its ready marker atomically. Kernel custody fixtures mint one cleanup clock per phase instead of sharing one across a run's whole life, express the escalation bound relative to the fixture's ten-second grace, and keep each poll bound at its original value scaled by measured host load. The checks, their assertions and every real timeout are unchanged (effigy#957).
- The code quality table is re-rated at current main. Round 5's splits left 95 new, 150 changed and 2 gone rows (30.8% stale) against the `a9b3213f9` snapshot, so `docs/knowledge/quality/code/C1`–`C5.csv` now hold 799 modules re-read with the same rubric and evidence standard: 150 rows re-scored, 94 new rows for the split children (each named under its former parent's domain), and the two gone parents recorded as splits in `SUMMARY.md`. Every row's `body_sha` matches the tree it was judged on, so `effigy qa:quality:code -- --summary` reports 0 new, 0 changed and 0 gone. `SUMMARY.md` gains the round-5 section with the new corrected distribution, the eight targets before and after, the six modules still at 5 or below, and which calibration defects the round fixed; the eight targets moved from 4–5 to 7–8 corrected, and the modules at 5 or below fell from 15 to 6.
- The code-quality table's round-5 correction is recalibrated from the planner's blind check. Reusing the `a9b3213f9` offsets (−1.9/−1.3) on the `effigy#958` re-rate over-corrected its 244 re-scored and new rows: independent Sonnet raters blind-scored 12 of them at a mean 0.75 above the corrected column. The 12 sampled rows now take their blind score (`source: blind-r5`) and the other 232 a uniform −1 (`source: offset-r5`), leaving the 555 frozen rows untouched. The corrected mean moves from 7.89 to 7.95, modules at 5 or below fall from 6 to 2, and `SUMMARY.md` records the blind table, the new rule and the recomputed distribution and lowest modules.
- Effigy can now cap its cumulative stdout and stderr output with `EFFIGY_OUTPUT_CAP_BYTES`, reporting discarded output with an in-cap marker while leaving inherited child output unchanged.
- The fault-injection QA stage now shares one custody-fixture build across its kernel selections, and isolated cold-start tests can use four runner slots; slow fixtures use event handoffs or shorter injected deadlines without changing their assertions.
- Custody and supervision now each have one owner per mechanism, with the behaviour they already promised. The secret-bearing output path (terminal sanitizing, then redaction, then per-stream projection) is its own module instead of living inside the 2,307-line custody file, and a process intent's stored identity is built from typed values again: its lifetime variant and its grace are encoded as themselves rather than from derived `Debug` text. The supervisor's helper pipes, event stream and owning-client stream share one length-prefixed frame codec that owns the wire bound, short writes and nonblocking retries, so the foreground sentinel no longer carries a second copy. A process-tree termination now reports a process table it could not read instead of treating it as an empty tree: the root's own group is still signalled, and the narrowed termination is stated rather than silent. A stored attachment mode is decoded back into its typed mode instead of being compared against a hand-written JSON literal.
- Gateway PID and version observations now use the trusted identity record owner, TLS trust checks match the current mkcert CA against platform trust stores, and proxy keep-alive reuse has a deterministic suite contract.
- The CLI, UI and TUI now own their shared mechanisms once instead of once per caller. Effigy's colour decision (`NO_COLOR`, then `EFFIGY_COLOR`, then the terminal) lives only in `effigy_ui::theme`, so the CLI banner, the managed renderer and the plain renderer all ask the same function and `NO_COLOR` now wins even under `EFFIGY_COLOR=always`; the banner colours through `effigy_ui::style_text` and the one palette. Step progress is split into owned modules (source, streaming window, terminal hand-over) with no change to what an operator sees, and the multi-process TUI projects its ratatui colours from the same theme instead of keeping a second ANSI-256 table. Every CLI subcommand parses `--repo`, `--json` and help through one shared table, and `tasks unlock`/`tasks cache` hand the built-in task its argv instead of the parser mirroring it a second time (effigy#968).
- Shell completion now derives its command list from the CLI's single built-in command inventory instead of a third hand-written copy, so the menu offers the commands that exist: `rhai`, `skill`, `run`, `runs` and `uninstall` are offered for the first time, and the retired `demo` word is classified in the inventory but never offered. A completion command without a menu description now fails its own test rather than rendering a blank row.
- The task, manifest, doctor and Rhai surfaces now own their shared mechanisms once instead of once per caller. `effigy-tasks` keeps a refused request and a renderer refusal as different failure classes, so the runner reports a renderer failure as a UI failure instead of bad user input, and the catalog resolver callback carries a typed failure class: a managed task reference now falls back to a same-named builtin only when no catalog declares the task, so an unreadable catalog graph or an ambiguous selection refuses instead of quietly running the builtin. The nearest-declaring-ancestor catalog rule has one owner, the legacy `source:target:options` system mount decodes once at load, the manifest schema's container and alias checks come from one value table, and the doctor's scan inventory reports invalid options and a budget stop through typed outcomes. The Vitest config scanner is its own module, reports a config it cannot read instead of silently widening the run, and now decodes string literals as text, so a non-ASCII `test.dir` such as `tést` reaches `--dir` intact. The Rhai `fs::` surface registers its functions from one table and answers every env-file read from one projection and one dotenv key grammar, and a recursive listing refuses a missing or non-directory root instead of reporting an empty directory (effigy#970).
- Container exec argv, task status and managed wait observations now have one owner each. Compose-exec argv building and parsing moved out of the exec transport into `exec_command::transport::argv`, and the bounded capture API moved into `exec_command::bounded`, so the transport keeps only its plans. `execute/api.rs` keeps request assembly and hands runtime-target resolution to a new `execute::runtime_inputs` module, and the runner's duplicate `ExecutionBindingKind` is gone in favour of the shared `effigy_execution` enum. `effigy tasks status` reports one typed `TaskState` (JSON and text unchanged) and fails instead of printing a shortened status when a render fails. A managed wait observation that cannot be recorded, and a receipt that cannot be settled, are now reported to the run owner rather than discarded, and an unobserved host graph reads as absent instead of as a complete empty one. The container cargo-input refresh now includes untracked Cargo inputs and carries path names as their own bytes, failing closed on a platform that cannot represent them, and both preparation commands now hand the plan builder a `compose exec` tail, so the plan they run carries the Compose prefix once. The unused `support/workspace_private.rs` refusal scaffold is retired and the managed `scheduler` shim is folded into run-spec sequence rendering.
- Container detection, OCI artifact failures, runtime failures and container probes now report typed facts instead of collapsing them: a container probe that could not be read is reported as unknown rather than as "not a container", an unreachable registry or missing capability is reported as an unavailable environment rather than as a refused or fabricated command, a container that answers neither shell probe is refused instead of silently running through `/bin/sh`, and state report names use one UTC calendar (`chrono`) so a clock before the epoch keeps its own date. `effigy-core::repo` and the exec probe spec are now the single owners of path identity and probe results, replacing three duplicate `canonicalize_or_original` copies and the string-keyed probe map.
- When `EFFIGY_OUTPUT_CAP_BYTES` is set, plain-text output now ends with a positive completeness footer after a clean run, and any Effigy-side write failure suppresses that footer.
- A plain foreground admitted task has a bounded persistence footprint: each `.gate` body is at most 4096 bytes, a `.scope` marker stays empty, and a foreground admission refuses more than four aliased gates. A closing writable store truncates its write-ahead log inside a short window (effigy#977).
- The code-module quality tables (`docs/knowledge/quality/code/C1.csv`–`C5.csv`) were re-rated after round 6 and floor 7: 815 rows (was 799). The 152 changed rows were re-read at current main, 23 rows were added for the modules that round 6 and floor 7 split out or extracted, and every re-rated row is calibrated `corrected = given − 1` (`source: offset-f7`). Five split rows became module rows, two unused scaffolding modules left the table, and `effigy qa:quality:code` now reports 0 drift; no module scores 6 or below.
- Changed detached activation success fixtures to use an unbounded observation budget while their fake runtime runs; production deadlines and bounded refusal proofs remain unchanged.
- The remaining wall-clock-bounded proof fixtures no longer let a loaded host decide their outcome, so a candidate QA run reports the behaviour each test asserts instead of a spent budget. The kernel HTTP probe and its integration counterpart scale their fixture request budgets with measured host load instead of a flat 200/250ms. The process-supervisor proofs wait for the event they assert under a load-scaled guard instead of spending a fixed number of short receive slices, and the kernel, container and gateway fixtures that wait on another thread or a peer now use the same load-scaled floor. The named checks, their assertions and every product timeout are unchanged (effigy#994).
- Remaining wall-clock-bounded proof fixtures no longer let a loaded host decide their outcome, so a repeated full suite run beside a second one reports the behaviour each test asserts. The workspace-client panic guard waits for its peer's end-of-file under a load-scaled floor instead of a flat five seconds. The host-process listener fixture seeds its port with a per-process nonce so two concurrent suites cannot probe and then race for one address, the sentinel guard's wait for a spawned helper stretches with measured load, the lock-wait proof's owner holds the checkout until the test releases it instead of running for eight seconds, the exit-141 fixture waits for the dispatched observation's own record rather than charging the child's interpreter start to the product's window, the interrupted-activation settlement proof moves the deterministic monotonic clock past its 700ms settlement budget and holds that reading still for the settle, so the settle's own store commit is never charged to the budget the settle must receive in full (and the test asserts the reading did not move), and the dependent-replacement proof reports each phase so the suite's silence bound measures silence. A run lookup's one-second and four-second promptness guarantees beside a writer or fifty peer worktrees, the two invoked run-deadline ceilings and the container settlement budget keep their original numbers and measurement: those are absolute product promises, not fixture guards, so a host slow enough to miss them still reports a miss rather than having the sample or the budget adjusted. Every assertion, exit code and product timeout is unchanged (effigy#998).
- Remove the frame around managed-session output, leave one blank row below the outlined tabs, and reserve the scrollbar's own column.
- Release process settlement refusals include bounded, payload-free diagnostic categories.
- Worktree QA log archives follow the configured user scratch root for future teardowns.
- **Group closure and anchor retirement are honest about their limits.** An anchor retires only when one inventory round positively accounts for every in-group row (a zombie cannot fork) and positively observes the anchor itself. A listed row unreadable at its state or identity read, a failed read, or an inventory without the anchor's own row keeps it alive. An unresolved row reports `unproven group closure`. Group closure observed through an inventory follows the same rule. Group signals keep their authority rules unchanged: a verified anchor (member by member), a leader whose live identity is verified immediately before the signal, or an owner that holds its unreaped child; on macOS and Linux before 6.9 the numeric check-to-signal window remains and is documented rather than papered over, so Effigy makes no absolute no-recycled-PGID guarantee there (leads `0453e055`, `b013f65a`).
- **No command plane shows a canned progress label.** The Q-017 live-state rule is now a required lint gate rather than a migration list. A task-run step names its ordinal, the exact child step it waits on and the elapsed wait; every frame keeps the awaited object next to the last event, so publishing a Compose progress line no longer hides the `docker compose up` still running (an artifact capture's push frame likewise keeps its destination while the finished capture stays as its last event), and a Colima profile command waits on the command now in flight — the list probe, then `colima stop`, the pidfile termination, `colima status`, the managed configuration or `colima start` as the recovery reports each phase, with configuration preparation its own phase before the start — rather than a generic recovery or a probe that already answered; a heavy admission wait names the hook's decision probe and the hook's own progress line, and its immediate refusals are one plain line; a teardown the runtime never narrates names its phase, the runtime report it awaits and the elapsed wait; and a managed TUI pane's generic start state shows its elapsed wait, with the shutdown footer naming the completion's real counts. `effigy lint:feedback` no longer reads a baseline or ceiling file: it fails on every compiler-resolved use of a fixed-label constructor in any workspace crate, including through an alias or wrapper, naming the file, the line and the migration. The gate also owns the spinner crate: `indicatif` may be named in one production file (the reviewed sink) and that file may build one bar, so a fixed-label spinner built through `ProgressBar::no_length`, `ProgressStyle::default_spinner` and `enable_steady_tick` fails at its own file and line, and `clippy::disallowed_methods` rejects every bar constructor as a second gate. The gate is part of `effigy validate`, `effigy qa` and `effigy qa:gates`, so the normal validation path and the milestone QA path both refuse a bare spinner instead of depending on someone running the selector. A managed pane's start clock now belongs to the process's current attempt, so an entry that queued behind its prerequisite starts its own count at zero rather than showing the time it spent waiting, and a silent teardown names the command's exit as the thing it awaits instead of a runtime report that never comes. Each site's disposition is recorded in [live progress sites](docs/knowledge/architecture/036-live-progress-sites.md).
- **A managed pane keeps the colour its captured child would have drawn, and its captured byte stream stays plain.** A nested Cargo or Oxide producer whose output Effigy captures through its custody writer receives the initiating pane's ANSI capability and keeps its colour in the pane, while that captured log and every `--json`, doctor, status and error reader keep sanitized plain text and never interpret terminal controls. `NO_COLOR`, CI and an explicit colour preference still win, and a pane without ANSI support, or one whose style window expired, renders plain text. This is a statement about the captured stream only: output a child writes through a descriptor it inherited, instead of through that writer, is outside it, and securing that direct log path is open lead `a52a71e5`, not a v0.15 claim. See [guide 012](docs/guides/012-dev-process-manager-tui.md).
- **A managed session names what each entry waits for.** Every tab, the `--headless` text and `status` show the entry's own dependency-derived state instead of a generic waiting spinner: `front [waiting: api starting]` while the resolved start order or a host process's `depends_on` blocks it, `waiting for environment (containers 3/4 healthy)` during the environment phase, `waiting for GET / -> 200 (12s)` for a listener's declared readiness request, and `scheduled delay: 1.2s remaining` for the accepted legacy `start_after_ms` — which names no dependency. A prerequisite failure is terminal and attributed (`front: not started — api failed (status 500)`), and no dependent starts. `effigy <task> status --json` keeps every existing field and adds `waiting_on` to a waiting process plus a `waits` list of entries that have not started, each with the `scope` that published it (`workload`, `host` or `environment`) so the run's own phase, its workloads and its environment's host processes appear in one projection. The run publishes its host graph and environment identity before its phase can block, so a host tab says it waits for the environment (and its healthy container count) during bring-up and is announced as started only once it actually is. Each publisher of the environment's entries — the run before readiness, the host planner after — stages a complete snapshot and commits it with one atomic record, so readers always resolve a whole snapshot: a write that races the handoff never replaces the other's state, and the window before the commit still shows the run's environment waits instead of announcing a host as started. The environment phase keeps its own reserved record, so a host an operator names `environment` keeps its own wait, and the run's owner reads its container counts from that record — the one the container readiness publisher writes. A read accepts a snapshot only while it is still the visible one, re-resolving one a commit retires mid-read, so an in-flight tab or status never observes a missing or partial snapshot across the handoff. A host process that declares no dependency of its own still names its real wait while the plan launches entries one at a time in its resolved order — the launch being performed now and that entry's actual phase, `jobs [waiting: api starting]` — reported as its own `launch` identity in JSON and never attributed as a dependency. A launch that aborts the plan marks every entry it never started terminal (`not started — plan stopped after api failed: …500…`), so no wait outlives the plan, a restart names the reader readiness it re-confirms (`waiting for api (running)`) while publishing only the entries it replaces, and a host nothing has observed yet reports no status at all, so neither the headless text nor a tab claims it is starting before the bring-up launched it. A non-listener's launch stops holding the scheduler as soon as it returns, so a queued entry never names an entry that already finished. Only a dependent that needs a failed entry's readiness loses it: a workload that only needed its predecessor to start keeps going after that predecessor exits non-zero, even inside its own scheduled delay. The environment phase's record is terminal on every exit (settled on success, stop or nothing-to-await, attributed on failure or timeout), and a new session resets it at its own boundary — for every named environment, with or without host processes, before the run starts polling it, and before a bring-up composes — so an interrupted prior run's counts are never projected into the new run; the reset never touches the staged host snapshot. A host failure the planner published survives the run's generic `up` exit: the run's error names the failing entry and its observed status. A wait is recorded as settled when it ends, and only a changed meaning or a live wait's refresh writes a record, so a settled entry is never rewritten on an owner-loop tick and a tab or a status never keeps a wait the entry has left behind. Record paths encode an accepted entry or scope name injectively, so two distinct names (`api-v1` and `api v1`, or the task/profile pairs `a-b`/`c` and `a`/`b-c`) never share a record and `status` reports each one.
- Doctor scan checks and vault lock, unlock and generate-hook waits now draw through the live progress source: the current sub-step, known count, elapsed wait and last event or exact probe, instead of a label fixed for the whole operation. Unlock and lock name the machine vault write gate until that acquire returns (up to 60s), then the decrypt or lock sub-step. Secret values and credential paths stay out of those labels. JSON, piped and quiet output stay silent. The feedback-spinner inventory dropped the four owned call sites.
- Cache and volume list/prune and workspace context, permission and shutdown waits now draw through the same live progress source: the current volume, guest sub-step or system, known count, elapsed wait and last event or the exact inspect, remove, identity, path or `container down` probe. Existing piped workspace waiting lines remain unchanged. Nested invocations still hide the CLI header; a nested cache or volume command on a terminal now draws the same live step as a direct one. The feedback-spinner inventory dropped the two owned call sites.
- Explicitly selected non-default workspace containers receive the same pinned guest preparation and entry identity verification as the default workspace.
- **Workspace entry verifies the prepared guest instead of installing one.** `effigy exec`, `effigy container shell` and a workspace task no longer download, build or copy Effigy into the workspace container. They read the published context and refuse before the command runs when it is missing, pins another version, names an executable that is not installed, or belongs to another container, VM boot or environment generation, naming `effigy container up` to re-prepare. Hybrid mode, which declares no operator workspace, needs none of it. Container-mode Prepare owns acquisition and consumes a produced artifact only: it never builds from a checkout at consumer runtime (contract 052 §8.2, §8.9).
- **A workspace container no longer sees the checkout's host-only state.** The checkout's `.effigy/state` and `.effigy/secrets` (the local vault, its previous generation and key wraps) are masked with empty read-only volumes applied last, so an entry the source Compose file already declared cannot be mounted over them. Every Compose input file is rewritten and validated, not only the first, because an overlay — later or intermediate — replaces an entry at the same guest target: a state root bound at another target in any overlay is refused, and an overlay entry at a masked target is stripped while the masks are appended to the last file that defines the service. The complete effective mount set — short and long form, injected and retained — is validated with Compose interpolation expanded and bind-backed named volumes resolved through their driver options: a host state root, an ancestor of one (such as `<checkout>/.effigy`) mounted anywhere but the masked checkout mount, a second source for one guest path, an entry whose source cannot be proven, or anything overlapping the guest's own `/run/effigy` store is refused by name (contract 052 §7.3 families 1 and 10-11, §8.10 R1).
- **A gateway operator action names its caller, not just its arguments.** `gateway up`, `gateway down` and `gateway setup` each append one bounded event to `gateway.stderr.log` — when its gateway state directory exists — as they start, so a refused action or one with nothing to do is attributable too. The existing `event`, `pid`, `argv`, `cwd` and `cause` fields stay, and a `caller` record adds the invoking process's start identity, session and controlling terminal, its parent chain up to the session leader with each pid's start identity and redacted command, and only allowlisted `PASEO_*`, `NS_*` and `EFFIGY_RUN_*` identity markers whose value is a UUID, a decimal id or Effigy's own base32 run id, recorded as that form plus a SHA-256 fingerprint rather than the value. Command text is published by role, not by spelling: an event records only the program's file name and one of Effigy's own flag names, so a positional argument (whatever its spelling), a path, an unknown flag, a URL, a `KEY=value` pair and the value of any flag in `--flag value` or `--flag=value` form are `<redacted>` — `gateway setup --suffix down` records `--suffix <redacted>`. An ancestor's command publishes only its program name (the executable the operating system reports, never `argv[0]`) and no option token of it; a shell command string publishes nothing inside itself. The walk stays inside the invoking process's session, so a reparented child ends the chain with an unknown reason instead of naming another session's leader, and the controlling terminal is the session's real device (`/dev/ttysNNN` on macOS, `/dev/pts/N` on Linux), resolved from the kernel's own record of it rather than from a standard descriptor, and never the generic `/dev/tty` alias. The `unknown` list is capped and says how many reasons it omitted, so invalid markers never hide a broken chain. The event is written at the command boundary only: `gateway setup` emits its one setup event and no extra up or down event, and a task run that starts the gateway records `managed gateway start`. Anything unreadable or invalid becomes a bounded `unknown` reason, no other environment value is read, and logging still never authorizes, refuses or delays the action. The 2026-10-28 15:26:25Z Mac gateway stop could not have been traced to a terminal, session, agent or task from the old record.
- **Manual `[manifest].include` `optional`/`override` and kebab-case aliases still load through v0.15, with one deprecation notice.** `optional` is replaced by omitting a missing include or auto-discovered `effigy.local.toml`; `override` by auto-discovered `effigy.local.toml` or `[manifest].extend`. Write `schema_index`, `selection_contract` and `rev_file` instead of the kebab spellings at `[contracts]` and `[sources.<name>]`. The forms are removed in v0.16. A task named `schema-index` is not an alias. Contract 041's `default-currentness` stays the kind spelling. Canonical snake_case and path-only includes stay silent. `--json` carries the notice in `warnings`, never stdout.
- Deep doctor now bounds owned v2 scan-cache generations to 128 MiB and 32 scopes after changed publications. Legacy v1 cache is left for manual cleanup.
- **A pinned `[sources.<name>]` checkout is published in one step.** A missing checkout is cloned into a hidden staging directory beside its declared path and moved into place with one rename, so a path that exists is complete. Two fresh linked worktrees whose manifests resolve the same path now both acquire it: the first publishes, and the second adopts that checkout when it matches the pin. A published checkout at another revision fails the second run and is left untouched. Where the checkout lands does not change.
- **A text-only command failure carries its next action in `--json`.** A failure whose payload is text, not a JSON object, now puts its `next:` line in `error.human.next_action`, the same action the text form prints. Its `what_failed` is the payload's first line, not a generic `json output available` sentence. A failure with no action keeps `next_action: null`.
- **Bundle source steps name what they do, and warnings stay off `--json`.** A local `path` source reads `snapshotting local bundle <name>` and `snapshotted local bundle <name>`, not a fetch. Each source's step ends once, with ✓ or ✗ naming the failure. On a terminal, a warning or note from source acquisition prints above the spinner, and `--json` writes nothing to stderr for it.
- **Gateway setup and operator steps show the phase they are in.** `gateway up` and `gateway down` show the supervisor admitting the run, then the daemon's own reported status and the blocker that status carries while it self-tests or winds down. `gateway up` and `gateway setup` name each route already in the route table as they read it, with its position and certificate state; they read the published table and never publish a route, and a table that cannot be read ends that step with the read error while the command itself still succeeds. That step performs only the reads it names — the table snapshot and each certificate file — so mkcert and trust-store state stay in `gateway status` instead of blocking an already-started gateway. `gateway setup` probes each low-port address in turn and names it as its outcome lands (bound, already in use, denied); a refusal stops at that address with the probe's own sentence. The platform setup action names each operation as it runs too — the resolver files, the loopback launch job, the privileged bind broker, the loopback addresses, or the DNS unit and low-port capability on Linux — including after the administrator prompt, when the elevated child reports each phase back through its own captured stdout. Each step names the exact port, record, route or suffix list it awaits, with elapsed time, and still ends with one line. `--json` and piped output are unchanged.
- **`test:focused` locks per invocation, not per task.** Its gate is keyed by the arguments its command receives as well as the resolved task, so two different test filters run at the same time and two identical invocations still exclude one another. The second identical invocation waits about two minutes by default; `--lock-wait-ms` or `EFFIGY_LOCK_WAIT_MS`, `0` included, replaces that default. An invocation with no task arguments keeps the plain `task:test:focused` gate, and every other task keeps one gate per declared task (Q-015).
- **A refusal says which of three kinds it is.** Every kernel and runner error reads `Refused` (ask again after a change), `Unavailable` (retry when it answers) or `Broken` (the record contradicts itself and names its repair), in text and in JSON.
- **A failed command shows both streams and keeps the cause.** Output is folded head and tail with one redactor, so a failure that printed to stdout while warning on stderr no longer hides the error.
- **`container up` is one apply.** `compose up -d --build --remove-orphans` from one render: an unchanged stack is not recreated, an edited image, environment or mount is applied by the next `up` with no `down` first, and a failed or interrupted `up` leaves nothing to clean because the next `up` reconciles from what is running.
- **A catalog service with a `build:` section builds from its Dockerfile.** The Dockerfile is rendered as `dockerfile_inline` from the generation's own content, with every `$` doubled so Compose interpolation leaves the Dockerfile's `${…}` and `$VAR` intact for the shell inside the image.
- **A shared backing service renders identically from every checkout.** Its Compose input and init SQL live at one content-addressed directory under the Effigy home, and a shared container from another render is replaced before Compose creates the new one, so its port is never held twice and its named data volume is kept.
- **Managed listener readiness has two phases.** While the port is closed and the child is alive the wait has no deadline and reports progress; once the port accepts a connection, `readiness.timeout_secs` bounds reaching the declared status. A restart binds the address its declaration names.
- **A host run in a linked worktree reaches that worktree's database.** A scoped checkout answers its backing services on its own apex, and everything Effigy delivers to a host run receives the scoped alias where the declaration carries the canonical one - `[tasks.<name>].env`, an env-schema or `.env` value, a declared secret, a sequence step's environment, a managed session's (`mode = "tui"`) process plan and setup steps, and a configured test suite's own environment, command and `setup`/`teardown` steps - so application configuration keeps `postgres.<apex>` and the run still reaches this checkout's own database. Value precedence is unchanged, a primary checkout keeps its declared name, and a `--plan` render refuses nothing (a task plan shows the aliases it would deliver). Only an endpoint is rewritten - the whole value, a URL authority host, or `host:port` - so text that merely names the alias keeps its bytes, and Effigy never rewrites a command body. URL credentials are never the host: a name that appears in `user:password@`, or a URL naming another server, keeps its bytes and proves nothing. Before the run starts - including every alias a selected test suite would use, before any suite runs - Effigy proves the scope's route belongs to this checkout and publishes an upstream port; otherwise it refuses with the alias, the service and `effigy container up <NAME>`, and the command never runs. The proof reads the endpoints Effigy delivered, so text that merely mentions the alias proves nothing, and a suite this run does not select is never proved. It also asks the recorded upstream to accept a connection, so a route a stopped stack left behind refuses instead of authorizing a run that cannot connect, and a managed session proves only the processes it places on the host. A value the child would otherwise inherit unchanged - an exported `DATABASE_URL`, say - is resolved and proved the same way for a host task, a sequence step, a managed host workload and a selected host suite with its lifecycle, so the caller's own environment cannot reach another checkout's service; each child boundary decides its own precedence, so a `setup` step's assignment — and a key that only appears in a command's text — hides nothing from the workload or suite command that inherits the value, and a managed session decides inherited values per host workload. A worktree's first host run records the checkout's scope token before resolving, so a fresh worktree is scoped rather than canonical; a container registry this scoped checkout declares but Effigy cannot read is refused instead of falling back to the canonical names; and a sensitive value the task's or a sequence step's own environment overrides is dropped rather than delivered, so it is neither resolved nor proved. A container-bound run is untouched: its target's own network already answers both names. A checkout that names no default container environment still resolves. See [contract 005](docs/knowledge/contracts/005-container-runtime-contract.md).
- **Host processes get resolved facts instead of a wrapper script:** `${service.<name>.host}`, `${route.<domain>.public_url}`, `${host_process.<name>.internal_url}`, `${apex}`, `${domains}` and `${gateway.https_port}` resolve when the process starts, and the reserved `HOST`/`PORT` outrank an ambient value. A crash-looping child backs off to a declared delay and doubles to a 30 s cap.
- **The gateway keeps one endpoint table in one transaction.** The endpoint quarantine, the v0.14.1 handback and the legacy `routes.json`/`loopback-ips.json`/`ports.json` import are gone; the store is the only source. The route table is also the whole record of loopback ownership: an address is in use exactly when some route references it, and any route write drops routes whose recorded checkout path is gone.
- **A checkout journal is opened by its location.** No checkout, Git or home generation is recorded, so a moved checkout, a recreated `.git`, `git worktree repair` and a reboot just work. A journal read is one plain read-only SQLite read; a store whose write-ahead log has an unreadable index no longer refuses.
- **`effigy tasks status` reads the run journal and the task's gate** (`effigy.tasks-status.v3`). With no live or unresolved run the state is `not-recorded`; a durable run whose owner died reads `interrupted` with its recovery command.
- **A task run acquires a missing pinned source** non-interactively and bounded, instead of refusing. Read paths still never fetch: `effigy tasks` lists the checkout's own tasks and names the `effigy bundle sync` that adds bundle tasks. A source that is behind prints one line per source (`bundle updated <old> → <new>`) and the command continues on the new bytes.
- **`effigy doctor` names only retired cache files**, not the whole `.effigy/cache`, and `bundle sync` prunes unpinned generations.
- **`effigy state` captures moved out of `.effigy/state/`.** `.effigy/state/` is the kernel's private 0700 root; capture and apply context now live under `.effigy/state-captures/`. A checkout whose state root still carries a v0.14 mode is tightened to 0700 by its next effect.
- **`effigy install:local` builds this checkout through Oxide**, and every route that runs Cargo goes through Oxide or is recorded in `docs/knowledge/cargo-routes.md`; the 489 `:cargo` escape tasks are gone.
- **`docs check` with explicit paths resolves them from the task's cwd**, so a nested `docs/effigy.toml` catalog can check its own files; `effigy skill run --repo <DIR>` accepts a bare target directory.
- **`[bootstrap]` and other retired shapes keep loading for this release**: the retired spellings are read and translated, and one deprecation notice per manifest names them. A `[demos]` table, a removed scanner's `[scan.<name>]` table, `[catalog.graph]` and `[shell]` are ignored the same way. `[secrets.vault].identity`, `.unlock` and `.external` are errors that name the file and line.
- **The vendored Underlay bundle uses Silo.** `external/bundles/underlay` now points at `61dc5aa8405698ea757f0ff5c481cb6d7cb92314` (from `4d4eb230979ce30ecb051388d1510ca471e781ad`): `services.silo`, `catalog = "silo"`, `silo:reconcile` / `bootstrap-silo.rhai`, and `silo.<host>`. `minimum_effigy_version` moves from `0.10.0` to `0.15.0`. Default object-store credentials stay `minioadmin`.
- **The built-in `minio` catalog service is retired.** Effigy no longer ships the MinIO fragment. A manifest whose `catalog = "minio"` would fall back to it - unqualified with no project, bundle or declared-source definition, or an explicit `baseline/minio` - fails with a refusal that names `silo`, and nothing is remapped. A `minio` fragment a consumer's own catalog source defines still resolves from that source, as Q-005 precedence requires. Silo keeps the same S3 API on `9000`, console on `9001`, `MINIO_ROOT_*` credentials (`minioadmin` defaults), persistent `/data` volume and `mc ready local` health check, so moving a service is a catalog-name change. Existing volumes and data are untouched; there is no migration. See [guide 085](docs/guides/085-v0.15.0-consumer-migration.md#service-catalog-packs-retired-sources-added).
- Release gates and stages show live progress that names the current gate, its known count, and the exact command or source they wait on, in place of one fixed label. JSON, piped and quiet output are unchanged.
- `container up` progress now follows the bring-up's actual state. Readiness counts the healthy services (`2/3`) and names the first one still failing with its own problem; each waiting service shows its attempt and last check output. A runtime that does not answer the health read names that exact read with its error. Activation shows the Compose call it waits on and the last runtime line it read, and each Compose child step moves with the runtime's reports instead of holding one fixed label. Integration stages count the stages finished (`3/8`) and name the one now running; the gateway-route stage names the runtime read polling the declared service ports and the blocker it last reported, with the service and domain that blocker knows; the work after that poll — confirming the primary container's binding, resolving the declared routes, writing the route table, and the timeout diagnostic's read of exited containers — is reported as its own stages, and entering a new stage clears the previous stage's blocker; shared services name the service they are awaiting, and entering the next service replaces the previous one's subject and event. Every frame carries elapsed time. JSON, piped and quiet output stay silent. Rendering is a single finished line, not a spinner. A readiness refusal carries its machine-readable `waiting_on` list in `--json`: one entry per service still unready, with its problem, and one for a health read the runtime did not answer, naming that read (`container_list` or `containers_inspect`), its probe number and, for an inspect, the container names it covered. A failed read keeps that identity in the retry frame and in the timeout diagnostic too. Shared-service waits name the machine gate, the runtime container read, the render publication, or the `docker compose up` they are in. A readiness frame names which of the probe's two runtime reads is in flight — the project's container list, then the inspect of the names that list returned, with those names shown — alongside its probe number, budget and the last known counts and event. A service whose health regresses after reporting healthy opens a fresh step with its own attempt and last check output. When an exited service's own last log line is read for the timeout diagnostic, each read runs under a live step naming the runtime container it is issued against (which can differ from the service name when Compose declares `container_name`), and a read the runtime does not answer is reported rather than shown as the finished probe. A declared health check names its probe and attempt. A failed shared-service step, and a declared health check that times out, carry the same `waiting_on` list in `--json` and keep their text unchanged.

### Removed
- **Retired configuration and internal surfaces.** `[docs_policy.graph]` is retired: a manifest that still carries the table loads, earns one warning per invocation naming it, and nothing reads it, so delete the table. The optional direct-daemon launchd mode behind the internal `__gateway-run --listener-handoff` flag is gone — the gateway binds its own loopback listeners and privileged binds keep the production bind broker. `effigy docs check` and every other user command are unchanged.
- Four QA routes are gone because a simpler one covers each job. The frozen test and code rating tables and their drift selectors (`qa:quality:tests`, `qa:quality:code`, `test:quality:table`) are replaced by one closed review artifact, `docs/knowledge/quality.md`; scores, locators and body hashes are no longer refreshed, and the tables stay readable at the commits they were judged on. The whole-suite census is `nextest list`'s collected IDs: `test:inventory` and its static Rust parser, with the zero-unattributed attribution gate, are retired. Later-stage diagnosis runs the stage's own selector, so `qa:later-stages`, its per-stage evidence protocol and `test:qa:later-stages-wrapper` are retired. The kernel boundary ratchet now fails only on new raw authority: a construct total that falls, or an existing boundary that moves to another file at the same total, passes, while a rise still fails and names the files that carry it.
- Automatic cleanup of a probe that outlives both its observer and its backup guard is removed: a probe's environment marker alone never granted host signal authority, so orphan maintenance could only be reached from a test fixture and an orphaned probe now needs operator cleanup. A parked sentinel also publishes its diagnostic snapshot once instead of rewriting the same bytes every 250 ms, which changes no output: `run status`, `run stop`, a lock-wait timeout and `doctor` name the holder as before.
- Retired the guest-to-host authority channel, the private workspace activation fork and the guest PTY. A container-mode guest now runs its commands locally on its own checkout and state, and reads `effigy version` and `effigy tasks` from the published context; host actions run in the host CLI. A task declared `run_in = "host"` refuses in one line naming the host checkout. The `workspace-private-qualification` and `workspace-serving-fixture` Cargo features are gone.
- Removed the qualification packets and replaced them with one small proof per supported backend. `docs/qualification/` now indexes the retired ordinary-Compose, Acow, workspace-subset, private-workspace, task-engine signal and consumer packets by reviewed commit and keeps only the changelog migration record; the private workspace proof language retires with the guest-to-host channel. Each backend proof (`effigy qualification:backend:colima`, `:desktop`, `:linux`) brings up a real workspace with ordinary Effigy commands, runs one representative task, tears the stack down, checks the engine inventory returned to its starting state and writes one verdict file below `/Volumes/Stash/scratch/effigy/evidence/<run>/`. Consumer continuity is the owner-run checklist in `docs/qualification/consumer-continuity-checklist.md`, real-engine signal settlement stays with `test:task-engine:kill-matrix`, and the `signal-qualification-fixture` and `qualification-observer` Cargo features are gone.
- `effigy state plan`, `state apply`, `state capture`, `state capture-set` and `state history` are removed, and so is the `[state.*]` manifest table: a manifest that still declares it now refuses with one actionable error instead of loading. The layered workflow's phase and layer policy, capture profiles, lineage and history reports, state hooks and `.effigy/reports/state/` report files went with them, and `state::plan|apply|capture|capture_set|history` plus the capture/apply context helpers are gone from Rhai. Keep building deployment data with ordinary tasks: `effigy container data seed|dump` for the database, and `effigy state artifact inspect|stage|capture` for plain local and OCI payloads with their immutable digests. The replacement path, including the legacy Acowtancy `[state.legacy-source]` block, is written up in `docs/knowledge/deployment-data-workflows.md`. `[deploy.<env>].state` stays as the environment state label, but a deploy plan no longer reports a retired state stack, and the `before_state`/`after_state` deploy hooks and the `"state"` secret target are removed. Existing `.effigy/reports/state/`, `.effigy/state-captures/` and staged artifact files are left on disk and are no longer read.
- The one-release compatibility translations are gone. `compose_file` is refused by ordinary commands with an error naming `effigy container migrate <name>`, which remains the converter and still proves the render is unchanged; retired `[bootstrap]` spellings (`run`, inline `setup`/`start` definitions and chains, the `submodules` policy string, `children`), the manual `[manifest].include` `optional`/`override` flags and the kebab-case `[contracts].schema-index`, `[contracts].selection-contract` and `[sources.<name>].rev-file` keys are manifest errors that name their replacement, and the v0.14 `.effigy/runtime/compose/.effigy-runtime.json` backend file is no longer read (name the engine with `EFFIGY_COMPOSE_BACKEND`). The one-release notices for retired `~/.effigy/catalog-packs/` and `~/.effigy/catalog/` state and for the retired baseline `minio` service are removed too: existing directories, volumes and data stay untouched, and an unresolvable service is the ordinary not-found. A direct upgrade from v0.14.1 goes through the explicit migration steps in guide 085.
- **Breaking:** Release gates no longer carry a built-in GitHub hosted-evidence mode. `reuse-hosted-evidence` on a `[release.gates]` entry, the `[release.hosted-evidence]` table, the `awaiting-hosted-evidence` Run status, and the gate result's `reused`, `hosted_run_url`, `hosted_head_sha` and `hosted_repository` JSON fields are gone. Declare a provider-specific gate as an ordinary repo task instead — `ci = { task = "release:ci-evidence" }` in `[release.gates]`, with the task in `[tasks]` — and read the exact commit it must prove from `EFFIGY_RELEASE_COMMIT`. A gate without evidence now fails where it runs, so nothing publishes behind it and `release resume` re-runs that gate; Effigy's own release keeps its `ci` gate as the `release:ci-evidence` task.
- Strict persistence and the reported admission protocol are retired before their first release. `EFFIGY_STRICT_PERSISTENCE`, `effigy run prepare` and `EFFIGY_ADMISSION_PROTOCOL` now return migration guidance. Foreground settlement writes one terminal row to the checkout journal. The hook still uses `EFFIGY_ADMISSION_HOOK`, the `effigy.admission-request.v1` request and the `admit` or `deny <reason>` answer.
- `effigy doctor --deep` keeps no persistent scan cache: every deep run reads the selected scope and writes nothing under `.effigy/doctor/`. The `--refresh` flag, the JSON `run.cache` counters and the `cached` per-check state are gone; an existing `.effigy/doctor/cache/` directory is ignored and safe to delete by hand.
- Remove the retired Linux quota preparation plan and executor while preserving offline historical evidence readers and the refusing compatibility entry. Replace duplicate macOS preparation simulations with refusal tables and real-handler controls; supported preparation modes and root administration roles are unchanged.
- **Breaking:** Workspace guest mount targets must be absolute and contain no `..` components. Equivalent spellings using repeated separators or `.` share the same private store, state-mask and duplicate-target checks.
- **Breaking:** Workspace declarations sharing one container must have identical effective configuration; give workspaces with different paths, mounts or identities distinct container names. Declared workspaces without a usable `user` and absolute `home` now refuse preparation and entry with configuration guidance.
- **Breaking:** **Read [guide 085](docs/guides/085-v0.15.0-consumer-migration.md) before upgrading.** These entries change what a consumer sees or relies on.
- **Breaking:** **Host ports come from the OS or Compose.** A generated service publishes `127.0.0.1::<container-port>` and `up` reads the assigned port back into its route, so nothing is reserved between runs and a recreate or a VM restart can move a port. A database client, bookmark, `.env` value or editor connection that hardcodes a generated port breaks. Pin it in `[containers.<NAME>.host].ports`, or opt into `[containers.<NAME>.host].stable_ports = true`, which derives one host port per published container port from the checkout path and never records or probes it. A pin is used as written and a collision now fails naming the process that holds it. The 100-port project ranges, the port registry and `effigy container ports status|reclaim` are gone.
- **Breaking:** **A stopped service comes back by itself.** Once `up` has started the stack it asks the runtime for `restart: unless-stopped` on every container whose stack declares no policy of its own; a declared policy (`no`, `always`, `on-failure`, …) wins. The rendered Compose file names no restart policy, because a policy there let nerdctl's restart manager settle a container between Compose's create and start. Effigy no longer hand-starts exited containers by name and issues no `systemctl` command on nerdctl's health-check units.
- **Breaking:** **Readiness is Running plus the service's own health check.** The `exec -w <working_dir> true` readiness probe and the restart it could trigger are gone, so `container up` no longer fails when the image lacks the declared working directory; a user's own `effigy exec` reports its own error. A service that declares `restart: "no"` and exits successfully is complete, not unready.
- **Breaking:** **`effigy container retire` deletes data by default.** It removes every labelled container, network and named volume the checkout owns. `--keep-data` keeps the named volumes and lists the ones kept. A script that used `retire` as cleanup now loses the stack's data.
- **Breaking:** **A run holds its environment.** Every stop, restart, recreation, reset, handover and idle stop is one transition that refuses while a run holds the environment, except that run's own stop: `container down` under a live `dev` names the holding run and changes nothing. A stack a task starts stops when the last run using it ends, not five minutes later; `container up --detach` keeps a stack running. The lease file, `EFFIGY_HOST_CONTAINER_LEASE_TIMEOUT_SECS`, `EFFIGY_DISABLE_HOST_CONTAINER_LEASE_REAPER` and the hidden `__container-lease-reaper` command are gone.
- **Breaking:** **A managed listener's `bind` may ask for a port, and keeps the one it gets.** A declared port such as `bind = "127.0.0.1:4173"` is used untouched. A `bind` whose port is `0` asks Effigy for one: before any child launches, Effigy takes the address the process last published or asks the OS for a free loopback port, hands that address to the child as `EFFIGY_MANAGED_HOST_LISTENER_BIND`, `HOST` and `PORT`, verifies it answers the readiness request, and publishes the route on it. A restart or a re-`up` keeps that published address, so a dependent's `internal_url` stays valid; there is no port range, no endpoint store reservation and no port registry behind it.
- **Breaking:** **Task runs are kernel runs, and Effigy's flags go before the task.** `effigy [--json] [--plan] [--repo <PATH>] [--lock-wait-ms <MS>] [--env-schema <PATH>] <task> [args]`. Everything after the task name belongs to the task, so `effigy lint --json` reaches the linter; `<task> --plan` and `<task> --json` are still read as Effigy's for this release, with a note. One task identity has one lock, held exactly while its run lives and released when it exits, `kill -9` included: a conflict names the holder and exits 75. `effigy tasks unlock` is gone.
- **Breaking:** **Heavy tasks no longer queue through a host-run client.** `admission = "heavy"` is metadata only: with no hook set a heavy task runs like any other, CI runners included. When the launcher sets `EFFIGY_ADMISSION_HOOK`, a heavy run calls it, waits bounded for `admit` or `deny <reason>`, and holds the admitted hook under the run's custody. `--host-run-request-id`, `tasks request status|follow`, `HOST_RUN_TOKEN` and `EFFIGY_SCHEDULER_OVERRIDE` are removed; exit 77 is gone.
- **Breaking:** **`visibility` and `group` on tasks, and no draft namespace.** Human inventory, `work` help and completion show public tasks; `tasks --all` and `tasks --json` show everything. `[drafts]`, `draft` step keys, QA member `surface = "draft"` and `effigy draft`/`effigy drafts` are refused with the replacement: move each definition under `[tasks.<name>]` with `visibility = "internal"` and replace `draft` steps with `task = "<name>"`.
- **Breaking:** **Sequences run on one typed engine.** `depends_on`, `retry`, `retry_delay_ms` and `fail_fast` are removed; order steps explicitly and note that a sequence stops on the first failure. Steps are child kernel runs that settle their descendants on timeout, stop, INT, TERM, HUP and owner loss.
- **Breaking:** **`[shell]` and `[manifest].root` are gone.** Managed shell tabs always run `exec ${SHELL:-/bin/zsh} -i`, and a `[manifest].root` key is a manifest error.
- **Breaking:** **`compose_file` is deprecated and generated Compose stays internal.** Each Compose service is read as a project catalog fragment for this release, with a warning; `effigy container migrate` writes the fragments and checks the render is unchanged. `effigy container eject` is retired, and `.effigy/runtime/` render files are no longer written: read hosts and ports from `effigy container <name> hosts --json` and `effigy container <name> status --json`.
- **Breaking:** **A gateway route is one claim: `domain -> (checkout path, target)`.** The same checkout path always replaces its own route. Another checkout takes the domain over automatically when the recorded path is missing or its target does not accept a TCP connection within 200 ms, logging one line; otherwise the write is refused naming the other checkout and the command that stops it. An unreadable or unmounted path is unknown, so its routes stay. `down`, `retire` and settle remove the checkout's routes by path. `effigy gateway repair` and `effigy gateway recover` are retired, certificates are a cache that `down` and `retire` keep, and no separate loopback assignment or route lock is recorded.
- **Breaking:** **A shared service's connection environment reaches only its clients**, which resolve it through `host.docker.internal`. A local service that read a shared service's host and port variables no longer receives them.
- **Breaking:** **Bootstrap is rebuilt around task selectors and pinned sources.** `run` is `setup` (an ordered list of task selectors), `start` takes one selector, `submodules` is a boolean, `[[bootstrap.children]]` becomes a pinned `[sources.<name>]` table, `bootstrap deps sync`, `--db-seed`, `--fresh`, `teardown`, `--backend` and `--start` are gone. A v0.14.1 manifest still loads and Effigy prints one deprecation notice per manifest for this release.
- **Breaking:** **The service-catalog pack runtime is retired.** `effigy service pack` refuses with the replacement; add or change services with a catalog source (`infra/dev/catalog/`, a bundle's `catalog/`, or `[catalog.sources.<name>]`). `release.sync-catalog-pack-support-policy` is a manifest error.
- **Breaking:** **Retired commands and surfaces.** `effigy system` (use `effigy container up|down|status|logs`), `effigy watch`, `effigy tasks migrate`, `effigy tasks cache`, `effigy artifact` (use `effigy state artifact …`), `effigy demo`, `effigy graph` and the code-graph crate, five scanners (`scan attention-markers`, `comment-ratio`, `generated-assets`, `generated-in-src`, `stale-suppressions`), the gateway listener-handoff commands, `effigy release simulate`, `release prepare`/`execute`, `release validate|preflight|proof|check-binary|verify-install` and the `[distribution]` table. Each refuses or is absent; guide 085 lists every replacement.
- **Breaking:** **Upgrading from v0.14.1 imports nothing.** The first `up` reconciles a running v0.14.1 stack through the ordinary apply: Compose recreates each service whose labels or render changed, once, on the same named volumes, so the data stays. Lifecycle markers, leases, old status history and lock files are ignored, never changed and never deleted. The environment importer, the `effigy run migrate` report and the PID-only v0.14 refusals are gone. [Guide 085](docs/guides/085-v0.15.0-consumer-migration.md#upgrading-from-v0141) documents the proven steps.
- The fixed-label spinner API: `Renderer::spinner` and `SpinnerHandle`. A step is driven by a `ProgressSource` (`steps::live_step`) or is one `steps::finish_line`, so a bare spinner with a canned label cannot be constructed.
- The gateway's dead-route sweep, certificate deletion on `down`, the route-table lock and the route's scope token.
- The exec-ready probe and its recovery restart, restart recovery of exited containers by name, the nerdctl health-check timer surgery, the `/run` inode-pressure parsing, automatic Colima repair and Effigy's own Colima restart. A running profile is never stopped or restarted: when it lacks a managed setting Effigy writes the managed config and warns with `colima restart <profile>`.
- The runtime scope journal, the environment's generation journal, partial activations, the admission context, the managed listener ownership proof and the listener transition receipts.
- The v0.14/v0.14.1 legacy layer: the environment importer, `effigy run migrate`, the PID-only task refusals, the managed-session refusal and the leftover-`.pid` cleanup.
- `EFFIGY_RENDER_ROOT` and every other Effigy value interpolated into a container, `EFFIGY_PARENT_CAPABILITY` with descriptor 9, Effigy's control markers in a workload's environment, `EFFIGY_INTERNAL_ENVIRONMENT_EXEMPT`, `EFFIGY_MANAGED_STREAM` and the host-container lease variables.
- The kernel's invalid-request error and its per-site variants; a kernel request that cannot be read is `Broken`.
- The startup image pin and executable identity: the supervisor and sentinel exec whatever binary the startup path names.
- The online-backup snapshot behind a store read, the hard foreground refusals on an unreadable journal, the object sealing modes and the v0.14-to-v0.15 cutover and import seals.
- `effigy contracts check-json --fast`, the `:cargo` selector escapes and `effigy gateway repair`/`recover`.
- The baseline `minio` catalog fragment. `effigy service list` no longer offers it and a manifest that names it is refused; use `silo`.
- Removed the bundled `northstar` starter: `effigy init` now offers only `minimal`. Northstar's docs structure is the opt-in `northstar-docs` skill, adopted by copying its template; guide 056 points there.
- Retired the Northstar language-quality package: removed the Rust quality profile, deviations and activation files and the `northstar:rust-quality` AGENTS.md block. Workspace lints and normal validation are unchanged.
- Removed the Northstar retired-concepts check: `docs/knowledge/retired.toml`, its `qa:docs:knowledge` path check and `qa:secrets:policy:docs` step, and the file from the Northstar starter. Docs and help examples now use `northstar/check-links`.

### Fixed
- The kernel now retries transient SQLite WAL locking protocol errors within its existing bounded contention window.
- The Colima nerdctl compose fallback now estimates the `nerdctl/mounts` label from the row shape nerdctl 2.3.1 actually serializes. Volume rows carry `Type`, `Name`, `Source`, `Destination`, `Driver`, `Mode`, `RW` and `Propagation`, their source is the containerd volume-store data path under an eight-hex socket digest, and the platform name is the top-level `name:` alias, the `data_from` owner's name, or Compose's `{project}_{key}` default. `tmpfs` rows carry the literal `tmpfs` source and the `noexec,nosuid,nodev` mode. The previous model counted every volume as a bind of a project-prefixed name below a 64-byte hash segment, which overstated volume rows by a prefix and understated them by the name and driver fields; a recorded two-row label from a running 2.3.1 container now matches the estimate byte for byte. The refusal states containerd's real limit separately: one label whose key plus value exceeds 4096 bytes fails at container create on nerdctl before 2.3.2, while the conservative 3900-byte preflight budget is Effigy's own headroom. A refused set also reports how many bind, volume and tmpfs rows it holds, so an over-limit environment knows which kind of mount to reduce.
- On the Colima nerdctl fallback, a repository whose containers receive secrets through the default Compose environment delivery can now run `effigy container up` (attached and detached) and a task's environment apply: each secret-bearing VM Compose launch runs in the retained kernel `Run` that owns its transition, so the interpolation file stays in kernel custody until the Compose group has provably closed instead of the launch being refused. A launch whose custody cannot be admitted still refuses before it starts, its root cause reaches the human output untruncated, and a checkout the Colima profile does not share into the VM is refused with the path and the fix named.
- Kernel object read purity now allows SQLite's transient WAL index to update the state directory modification time while preserving all directory entries and file metadata.
- The run lookup and dependent replacement integration tests now assert lock and ownership behavior structurally instead of relying on host-sensitive elapsed-time limits.
- Retained Compose captures now drain output through pipe EOF after the leader exits, within the existing operation deadline.
- Colima share validation now treats explicit mounts as the complete share set and expands `~` and `~/` paths before checking whether host files are visible to the VM.
- The kernel fault oracle now ignores directory modification times while continuing to compare entries, file metadata, and file contents, so query-only WAL reads do not appear as filesystem writes.
- Stabilize the Linux artifact PTY proof under load and release the escaped-descendant output fixture after its CLI leader exits so its helper can settle.
- The §12.1 fault drive now mints a unique run identity per drive, as production does, so a custody nonce names one run: O1a no longer reports a complete run for another concurrent drive's live process that only shared the nonce string (candidate QA 763eb846). The same job is replayed deterministically with its second child held by an event instead of load, and that replay's post-recovery world carries no live group member, no surviving anchor and no owned survivor; `EFFIGY_KERNEL_FAULT_ONLY` isolates one labelled run for diagnosis.
- **Linux workspace artifact acquisition now accepts an unchanged no-op rebuild after a version bump only when a fresh producer receipt matches the target, artifact digest, and staged source closure; long human error details wrap without dropping fields.**
- Size the managed `effigy-release` Colima profile for cold Rust builds, limit the compile to one Cargo job, and name confirmed VM OOM kills and undersized running profiles clearly (effigy#1013).
- Record the pinned guest version beside the executable a container-mode guest runs, so a locally built (stamped) Linux artifact agrees with the context that pins it instead of failing publication with "context probe version or generation differs". A failed publication now names the failing call in the CLI cause and the journal, with a class only where the host can observe one: the staged probe's own refusal class, a host file operation's error kind, or the collapsed exit status the guest command left behind. A collapsed Colima exit is reported as that status and never interpreted, and the guest's own stream is never echoed (effigy#1014).
- Container-mode guests read the legacy `effigy.workspace-context.v1` document every production workspace still publishes, so `effigy version`, `effigy tasks` and pinned source/checkout reads work again inside the container. The guest routes a published generation by the schema it declares and reads v1 through one explicitly named legacy reader that checks the placement identity and the running executable's SHA-256; the qualified path keeps its strict v2 reader and its guarantees. A declared task whose steps are bound to this workspace container runs there, because the verified placement proves the process already is that container, and only the task declaration the context pinned is allowed to run: a checkout whose manifest, or an included task file, changed after publication refuses before any effect. A command or task that needs host authority refuses by name — the production context pins no admitted session and no host authority channel, and re-preparing republishes the same legacy document — instead of claiming a re-prepare would fix it.
- Keep the `effigy-release` Colima plan fixed at 4 CPUs and 8 GiB of memory and swap, preserve existing managed profile disk settings during preparation and ordinary starts, allow an explicit profile resize to irreversibly grow a disk only when it is below target, and refuse a running release builder only below its 8 GiB floor (effigy#1016).
- **`--lock-wait-ms` now reaches nested Effigy runs and skill runs.** The flag is exported as `EFFIGY_LOCK_WAIT_MS` to the task's process environment, so a nested `effigy <selector>` that a step starts waits on the same lock instead of failing fast with exit 75. `effigy --lock-wait-ms <MS> skill run <skill>/<task>` is accepted, where it was rejected as an unknown argument. Other commands that take no task still refuse the flag, naming the supported forms.
- Hybrid startup now keeps managed host listeners under supervision while cold builds finish, then waits for their declared readiness before starting dependents. The container observation budget no longer terminates a still-starting listener; progress shows its probe state and recent output, while real failures still settle and withhold their routes.
- Managed development sessions show startup progress as it happens and focus the startup tab while it blocks other work, returning to the previous tab unless you choose another.
- Qualification packet source differences under `docs/` are now treated as packet-equivalent, while code, config and Cargo changes remain outside the allowed scope.
- Hybrid mode now forwards the TUI's ANSI colour preference to container services and enables colour in Node tooling while preserving user opt-outs.
- Mixing an older Effigy helper with a newer Effigy now refuses cleanly instead of reporting broken-guard residue, and checkout-backup cleanup errors retain their underlying cause.
- A foreground memory sentinel whose owner is SIGKILLed no longer parks forever when the run's process group is empty. After owner-loss it inventories the recorded groups with the same membership rows the sentinel uses (including Darwin `getpgid` ESRCH skips so a stale `proc_listpgrppids` pid is not Unproven residue) and, once those groups and the cleanup pin are closed, settles `interrupted` and drops the checkout gates (`supervise/memory.rs` `wait_for_closure` / `park_unproved`). An unproved closure still parks, then re-checks every 250 ms.
- Workspace activation refusals now include the bounded cause from frozen publication planning and bind/reacquire, making failures easier to diagnose without changing their category or recovery behavior.
- A passphrase prompt is no longer hidden under a running progress display, and a resolution whose container keys are all optional no longer waits on one: `effigy workspace` on a healthy stack could sit at "Updating containers" for minutes while an invisible prompt waited on a passphrase nobody knew to type. The prompt now clears the step lines, shows the question, and resumes the steps afterwards, in every prompt Effigy reads (container and task secrets, `secrets` commands, Rhai secrets); inside a managed pane, whose output is captured, Effigy refuses to prompt and names `effigy secrets unlock` instead. When this machine holds a local-dev key but the run is not an `effigy dev` session, the undelivered-key warning now says exactly that — "the local-dev key only unlocks `effigy dev`, and this run is not a dev session; for direct commands run `effigy secrets unlock` once at a terminal" — instead of claiming a locked vault, and the previous message stays for a genuinely locked vault with no key. Every prompt now obeys the same pane rule — container and task secrets, the local-dev upgrade, `effigy secrets` prompts and Rhai secret access — so no path can ask a question into a captured pane, and a value read for `effigy secrets set` never becomes the session's vault passphrase. A dev session that reuses an environment a direct `container up` started now delivers the keys it resolves: the task apply writes `runtime.env`/`runtime.json` once the primary service is verified, and reports the keys it changed in that apply — once, naming them and never a value — stating that a service which reads the files only at startup needs its process restarted to see them (delivery timing for startup-only readers is a pre-existing limitation, tracked separately). Nothing is carried between applies: an apply that writes what the service already holds says nothing. The local-dev key's command scope is unchanged (effigy#1036).
- An ordinary container-routed task run from an `effigy workspace` handoff (for example `effigy sync:db`) no longer stops before its wrapped command with `open <checkout>/.effigy/state: Permission denied`. A guest keeps its own task journal, gates and custody beside the container's HOME (`<HOME>/.effigy/guest-checkouts/<checkout-digest>/.effigy/state`, private to the workspace user), keyed by the mounted checkout, so admission, execution, output and exit status are preserved while the read-only host-state mask is never opened, adopted or repaired. Host-routed tasks keep `<checkout>/.effigy/state` and their existing ownership and error handling, and a guest with no absolute HOME refuses naming the missing fact rather than falling back to host state.
- Guest preparation publishes the pinned active-version file beside the executable before the digest-addressed store directory is sealed, so a workspace container or an adapter that does not run as root no longer refuses preparation with `mktemp: Permission denied`; a bounded command that runs out of time or overflows an output budget during workspace preparation now reports its own deadline or overflow verdict instead of a generic `workspace_preparation_failed` refusal; an isolated mount point that is itself a symlink is described as that mount point even when the checkout is reached through a host link such as macOS `/var` to `/private/var`; and a parked-sentinel release refusal now prints the exact parseable command `effigy run release <run>` with the run id it names.
- The `effigy artifact` refusal no longer points at the retired `effigy state capture`; it names the plain `effigy state artifact` verbs and the deployment-data note for everything the v0.16 state-stack retirement moved into ordinary repository tasks. The project-local Effigy skill copies and the distributed `skills/effigy/` copies carry the same current guidance again, including the deployment-data and provider-gate shapes.
- Fast host commands no longer drop captured or relayed output when they write and exit between a poll turn's drain and its exit check: the exit observation now drains whatever the child left in the pipe before reporting it, so short-lived commands still report their output.
- Fixed Colima readiness probe timeout and error chain formatting so sub-second probe remainders report milliseconds instead of `timed out after 0s` while naming the overall readiness window, `ContainerExecError::Failure` and related wrappers omit empty `stdout:`/`stderr:` headers, nested human error rendering strips duplicate `cause:` prefixes, and live-streamed sequence helpers no longer print their error chain a second time under the outer step failure.
- `effigy install:local` now succeeds when the new build crosses a helper protocol bump, such as upgrading from v0.14.1 to v0.15. The install replaced the active binary before its last steps ran, so the still-running previous binary could not start its next step and exited 1 after activation, and a retry overwrote the preserved rollback binary with the new build. The active binary is now replaced in the final step, after the version, source receipt and launcher are staged, and nothing starts after it. A rerun of the same build keeps the existing rollback binary instead of replacing it. Customized launchers and custom symlinks at the launcher path are still left untouched.
- A shared MariaDB or Postgres render now publishes its bind-mounted init file (and the directories leading to it) with the modes the container's own non-root user needs, instead of whatever the host umask allowed. A restrictive `0077` umask previously left the `.conf` at `0600` inside `0700` directories, so the entrypoint could not read `10-extra-databases.sql` and the service exited 1.
- Docker Desktop and Native Linux no longer refuse an unscoped primary checkout's own immutable Compose render directory. `effigy container up`, `exec` and managed teardown accept that directory when its `com.effigy.checkout` label names the same checkout, and repo discovery now finds the repo root from the eight-level render path. Foreign checkouts, mismatched checkout labels and malformed render digests stay refused.
- Effigy's runtime liveness, start and exec preparation now ask the backend actually selected instead of always asking Colima. On a Docker backend (Docker Desktop, or any Native Linux host without a `colima` binary) `effigy exec`, routed-task liveness and task exec preparation probe `docker ps` and never spawn `colima`; a Colima host keeps its existing read-only status probe. This fixes the `failed to launch task command 'colima status --profile effigy': No such file or directory` failure that stopped tasks from starting on Native Linux, and an expired caller deadline still refuses before any probe is spawned.
- Machine-local bundle input warnings now name the manifest being loaded, show pinned Git or OCI revisions, and explain how to sync a remote pin or fix the local config entry.
- Guests now keep valid materialized bundle pins when a floating Git remote-check TTL expires, while missing or outdated pins direct operators to sync on the host.
- Structured manifest parse errors now show their `Next:` action separately, and the retired-bootstrap CLI and managed exec marker tests handle current behavior and partial writes.
- Explicit `run_in = "either"` tasks now run directly on the host when invoked there, without probing or starting containers, and continue to run locally when invoked inside a workspace container; omitted `run_in` still follows the configured default workspace.
- Host-routed Colima container tasks now allocate a terminal for interactive commands.
- Gateway reload and Colima restart prompts now suspend live progress output and stay disabled inside managed panes, while gateway notices print cleanly above active spinners.
- A detached container bring-up that does not finish now reports one clean error that names the container, says what Compose left running, and gives the next command to finish or stop it. A runtime command that hits its deadline reads as a timeout instead of a signal stop with a stray stderr line.
- Built-in `test` runs now accept `--run-id` and retain their results under the caller’s chosen key.
- Gateway startup now waits for an in-flight identity publication instead of mistaking a delayed PID file for an interrupted record. Incomplete records still fail closed once publication settles.
- Fixed Linux artifact startup reporting when the running Colima release profile has lost its runtime record, with a concrete recovery command.
- The macOS gateway bind broker now accepts the private socket path launchd stages after a reboot, so `effigy gateway up` and `effigy container up` keep working instead of crash-looping. A bind broker that does not answer within three seconds now reports the broker's socket and log, and points to `effigy gateway setup`, instead of a raw `Resource temporarily unavailable` error.
- Guaranteed that live progress spinners never cover interactive terminal prompts or foreground child prompts (such as `sudo` during `effigy gateway setup`). `effigy_ui::steps` now clears and hides active spinners before any prompt or terminal suspension, `effigy-kernel` automatically suspends spinners across foreground and terminal-inheriting child lifetimes, all workspace prompts and inherited-stdio child spawns route through reviewed `effigy_ui::steps` helpers, and `effigy lint:feedback` statically rejects raw `Stdin::read_line`, `Stdin::lock`, `rpassword::*`, and `Stdio::inherit` outside `crates/effigy-ui/src/steps/terminal.rs`.
- Fixed the Linux `dead_code` clippy error on `bind_broker::Kind::Other` by exercising the variant in the staged-socket trust tests, and updated `url` to 2.5.9 for RUSTSEC-2026-0592.
- Host-only tasks and read-only container policy inspection (such as host-alias resolution, `effigy container hosts`, `effigy container status`, `effigy doctor`, volume inventory, and retirement project discovery) now skip live Colima staging-mount probing for unrelated `workspace_source = "staged"` environments whose Colima profile shares no existing writable host mount. Container preparation, Compose rendering, runtime validation, and workspace artifact builds continue to enforce live writable Colima mount checks for staged containers.
- Fixed `usage_hint` falsely reporting `` `effigy tasks qa-group` is not a form: did you mean `qa-groups`? `` when a `tasks qa-group run` invocation failed on a trailing argument or unknown flag. Positional words that some usage line matches literally are now treated as already valid, so sibling forms can no longer blame them, and a fully matching command reports its own usage lines with the unknown flag instead of a sibling suggestion. Genuine subcommand typos still suggest the closest form.
- Process command lines and the managed process table are now read in-process on macOS through the kernel's own `KERN_PROCARGS2` and public libproc interfaces instead of the setuid `/bin/ps`, which `sandbox-exec` refuses to execute with `EPERM`. Gateway target validation therefore names Colima/Lima's `ssh` ControlMaster (`ssh: …/.colima/_lima/…/ssh.sock [mux]`) as the container runtime's own port forwarder rather than an unrelated host listener, so `effigy container up` works inside a Seatbelt profile, and suite reporting and process-tree supervision keep working under the same profile.
- On macOS, the gateway now adds loopback aliases only for active TCP service listeners and removes them as listeners stop. For an upgrade from the legacy loopback boot job, run `effigy gateway down` before re-running `effigy gateway setup` to retire the job, clear its pre-created aliases, and remove Effigy-owned resolver backups that macOS treated as resolver domains.
- Fixed `effigy gateway setup` failing on its first run right after the privileged bind-broker binary is replaced: the gateway now retries transient `ConnectionRefused` / `NotFound` broker connects for up to 2 seconds while `launchd` finishes binding the activated socket, and a broker that never comes up reports the socket path, log path, and `effigy gateway setup` through `listener acquisition failed` instead of an opaque `I/O error: Connection refused`.
- No-op bundle refresh checks no longer create empty source generations that are immediately pruned and reported; failed refresh generations are cleaned up quietly while older unpinned generations remain visible in pruning notes.
- Workspace permission preparation now checks the running container's mount table before it scans or chowns a named volume. When a declared named volume has been detached, which happens when a host tool replaces the directory under a VirtioFS mountpoint, Effigy stops with a diagnosis that names the volume and the recovery, `effigy container down && effigy container up --detach`. It no longer walks or changes the host directory underneath, and no longer suggests a `chown -R` that cannot fix a detached mount. The doctor reports the same finding.
- Effigy best-effort drops Colima guest dentry and inode caches after successful container stack teardown to release VirtioFS host references.
- Colima container teardown now drops guest caches from outside the checkout after the last workspace-dependent checks. On macOS, Effigy warns when the profile’s Virtualization process still holds checkout files or directories and names the PID, sample paths, and restart command.
- A failing managed host listener withholds only its own route. `container up` now decides exposure per declared route target: a listener that answers its readiness request with the wrong status, or never opens its port, keeps its own route absent while the container's verified routes and every other ready listener stay published. `container up --detach` reports the partial exposure in text and JSON, naming the published routes and the withheld listener with its observed status and a bounded, redacted child-output tail, instead of the whole activation's readiness and exposure as unverified. A definite status mismatch is refused as soon as it is observed rather than spending `readiness.timeout_secs`, and a still-closed port's progress line carries the child's own bounded output tail. Progress and activation-budget refusals name the supervisor's actual probe phase: an open port with no HTTP status keeps its running readiness clock and is never described as closed. A port that never opens is bounded by the bring-up's observation budget instead of holding `up` open, and its progress carries that same bounded, redacted tail. The timed-out generation is settled before the command returns, so it cannot publish a route after the report. A listener the activation did not start is reconciled against its own published generation and the current declaration (domain, TLS, bind, live readiness), so only a generation that still serves the declared target keeps its route; a generation that fails that check is settled and its route withdrawn, and a withheld listener's `depends_on` chain withholds every dependent route, settling previously running dependents under the current declaration even after the activation budget expires. Retrying listener failures are settled too, including failures before the first child, so detach cannot hang waiting for them to become active or let them publish a late route. An incomplete settlement remains a refusal. A log line whose `key=` marker falls outside the bounded read window is dropped rather than printed unredacted (effigy#455).
- A plain `effigy container up` is the ordinary Compose invocation again for a container a legacy bundle declares as its default system/workspace, so a consumer whose export writes `[systems.<s>] container`, `default_workspace` and an empty `[systems.<s>.workspaces.<w>]` while `[containers].default` names the same container prepares and applies its stack instead of refusing on the private workspace preparation capability. The guarded workspace activation is now the explicit system/workspace selection's route: `effigy container up --system <NAME>` resolves through that system's default workspace and still refuses by name before preparation or apply, as do private Compose and Discard. A task's own ensure and the workspace handoff keep the ordinary path, and a source refresh cannot turn an ordinary invocation into a private apply (effigy#535).
- The Colima nerdctl mounts-budget preflight no longer refuses before commands that never apply Compose. The admission guard is apply-time: activation and `up`, pull-production, workspace artifact builds, runtime activation prep and workspace sessions still refuse before their apply, while `container status`, `container logs`, data list, cache list, cache prune, data export and import and attach-only exec and shell sessions read or attach to an already-running stack whose mounts were admitted when it was created, so a query or session can no longer fail on a budget its operation would never consume (effigy#546).
- The mounts-budget estimate now models an option-less primary-service `tmpfs` list as writable tmpfs rows with an empty source beside the merged volume mounts, counting their bytes against the same guarded budget. Effigy's own php-fpm catalog renders a `/run/effigy/secrets` tmpfs on the primary service, and the previous refusal of the whole `tmpfs` field made every such stack inadmissible on the Colima nerdctl fallback before seed, data, status or any up could run. A `tmpfs` mapping form or an option-carrying entry (`/path:size=…`) still refuses as an unmodelled serialization, with paths omitted (effigy#546).
- A capture pump drain commits at most one bounded 64 KiB window per stream instead of one durable append per pipe read. A chatty producer's full pipe paid the append-and-provenance dance (and the styled-tap window rewrite) up to sixteen times per drain, so the canonical full-pipe capture fixture could exceed its committed-extent observation bound under shared I/O load and fail intermittently (effigy#558, effigy#548). Arrival order, redaction, the per-turn read bound, prompt stop and capture identity are unchanged; the burst the fixture observes now commits in about a sixth of the time.
- A host-process restart no longer refuses while its predecessor drains. A supervisor releases its gate flock only after settle has journaled the run closed, so a replace that started its successor on the journal's closure alone could be refused by the still-held gate and report a workload that never started. The replace now waits for the gate itself within the stop's own pickup budget before its successor's admission reads it (effigy#567).
- Restore the `COMPOSER_HOME/vendor/bin` PATH preference for `composer global exec …` deferrals on the handoff-local container branch. Dispatching the rendered runtime command there (color wrapper, runtime env) meant the raw `composer global exec` prefix never matched, so the child could not resolve `composer` from the global vendor bin and exited 127. The preference again keys on the semantic command while the rendered command remains the execution text; host routing, the wrapper, secret delivery, depth and loop protection are unchanged (effigy#568).
- A SQLite durability-write failure (`SQLITE_IOERR_FSYNC` and the sibling write, directory-fsync, and atomic-write extended codes) stays `unavailable` and keeps the extended code, but no longer says "nothing is broken, and retrying once it answers is safe". That write is unknown, not proved corrupt: do not replay the operation or run the explicit repair; observations still work (effigy#580). A process-custody refusal now prints the same sentence instead of a Debug tree.
- Predecessor compatibility of an unpublished render takes NoPredecessor only from a verified empty project listing. An unavailable inventory stays Unknown and grants nothing; a quiet fixture is not an empty observation (effigy#586).
- A managed listener that fails readiness keeps that `failed` record through settlement of an unpublished successor generation. A retrying supervisor stopped during the next generation's admission delay no longer replaces the refusal (status, diagnostic, generation) with a blank `stopped` terminal (effigy#587). An explicit later activation still writes its own `starting` record. HTTP 503 remains a definite terminal refusal.
- `container status --json` no longer emits `services: null` when the runtime is not running. A known-stopped host reports `runtime_running: false` with an empty `services` array. A failed, unparsable, or otherwise unusable Colima status probe fails the command with envelope `error.kind=unavailable` instead of flattening uncertainty into an empty or successful payload (effigy#588). The JSON contract rows for this surface now run against hermetic fake-runtime fixtures.
- The harness `mktemp` TMPDIR guard treats an unescaped `$(mktemp …)` or backtick substitution inside double quotes as a command again, while still ignoring quoted mentions, single-quoted literals, and escaped dollar-paren or backtick openers (effigy#592). `effigy test:qa:static-guards` names those cases; `qa:docs:mktemp` stays the live-tree check. This restores the placement policy that effigy#591's quoted-mention skip had missed; it is not a new safety rule.
- The feedback checker no longer hides the code after an escaped character literal. Its escape scan started on the escaped character, so `'\\'` — or a byte literal like `b'\\'` — skipped its own closing quote and blanked every following column through the next quote, letting a fixed-label spinner written after it pass unreported. The scan now recognizes exactly rustc's char literals — one character, or one `\n`/`\x`/`\u{...}` escape closed by the very next quote — and leaves anything else (a lifetime, a malformed or unterminated literal) visible as code, so uncertain input can only over-report, never quietly blank executable code. Escaped-backslash, escaped-quote, malformed-escape and literal/comment-contents controls pin the repaired scan (effigy#594). This restores the documented promise that literal contents are blanked while real code and exact line locations stay visible; no feedback policy or sink exemption changes.
- The kernel boundary ratchet passes again on main. Effigy#588's hermetic container-status contract fixtures wrote their manifest, Compose file and fake runtime scripts with raw `std::fs::write` calls in ordinary library code, and the sentinel fixture's environment marker did the same in a statement-gated block the scanner counts as production. The status fixture now writes every file through the owned `create_contract_fixture_files` boundary (which gained nested-name parent creation), executable bits are applied by a permissions-only helper, and the marker moved into a named cfg-gated function. Ownership, bytes, permissions, row environment and cleanup behavior are unchanged; the baseline inventory is unchanged (effigy#597).
- Retention no longer deletes an object a concurrent publication has just made desired or last-applied (effigy#608). A sweep selected its orphan candidates without the objects gate, then removed each selected digest's canonical bytes and row under the gate without rechecking it, so a publication that journalled its intent before the gate and committed its desired reference under it could lose exactly the bytes its references name, leaving `object_refs` and `resources.desired` pointing at a missing object. Retention now rechecks every candidate against the same unreferenced predicate under the gate and skips a digest that gained an intent or a reference between the selection and the delete, so either ordering of the race keeps bytes, row and references coherent. Genuine orphans are still reclaimed, the recheck is one read per candidate — its reference half is a digest lookup and its staging-event half scans the journal, the shape the selection already pays — and the per-candidate writer batches stay as short as before.
- `effigy run logs` can no longer hang forever on a workload observation it cannot verify, and can no longer report bytes it never read as drained. A successful journal lookup reset the follow's only retry deadline, so a workload-process read that stayed `Unknown` polled forever in follow and ordinary snapshots alike. Every observation now owns its deadline — the journal, the workload evidence, each stream's log read — retrying within the same 30-second budget; one stage's success never renews another's; a spent budget ends the follow as the existing `unknown` envelope with the reason it saw. An unverifiable stream read no longer passes as the log's end: settled and snapshot success require verified reads, and the retry holds the exact delivered offset, so a recovered read adds no gap and no duplicate. Verified EOF, absent logs, expiry and truncation reports, and lost-stream reattach are unchanged (effigy#609).
- Restrict `effigy container cache prune --global` to volumes whose complete runtime evidence proves Effigy ownership (effigy#611). The prune removed every cache-shaped candidate the backend did not report in use, so a cache-like name alone — or a legacy content match on an opaque `efv-*` volume — could send an unrelated lookalike volume to `volume rm`, and a failed batch inspect read as missing metadata. The prune now inspects every candidate completely and removes only volumes carrying Effigy's own `com.effigy.managed`, `com.effigy.project` and `com.effigy.volume-name` labels whose labelled project is not discovered running; lookalike and unlabelled legacy volumes are reported as warnings and left intact, and listing, inspection or running-project discovery failures are errors, never absence or success. The read-only `cache list --global` keeps its name and content classification, so legacy `efv-*` inventory stays visible; pruning such unlabelled legacy volumes is no longer offered.
- Refuse a keyed invocation when a different task publishes that key during admission, instead of attaching it to the other task's run (effigy#629).
- Collect every remaining default-suite failure at milestone QA instead of cancelling the selection at the first one: canonical `effigy qa` now runs its built-in default suite as `test -- --no-fail-fast`, so the resolved command is `oxide nextest run --workspace --no-fail-fast` and the run still exits non-zero on failure. Generic `effigy test` keeps nextest's own fail-fast default and focused selectors keep their explicit `--no-fail-fast` / `--max-fail` choices (effigy#630).
- Preserve this checkout's kernel run logs before worktree teardown removes the checkout: `scripts/worktree-lifecycle.sh teardown` first runs the bounded `scripts/worktree-archive-run-logs.sh` helper, which copies the available original files from only this checkout's `.effigy/state/runs/` into a fresh private directory under `/Volumes/Builds/scratch/effigy/` with a manifest binding each copy to its checkout-relative path, byte count and SHA-256. Symlinks and nonregular files are refused, per-file/total/file-count caps and changed/unreadable sources are recorded honestly, a missing runs tree is a no-op, and only the artifact location, manifest hash and status are printed. An archive failure — including a refused symlinked state component or an unusable scratch base — is reported but the container retire and skill unlink cleanup is still attempted; the teardown stays non-zero. (effigy#632).
- Preserve empty regular kernel run-log segments as zero-byte archive copies with their SHA-256 manifest entry during worktree teardown (effigy#633).
- Import cached legacy bundle bytes during planning without starting an unused sentinel. Fetches still require full custody, and planning keeps its original deadline and checkout publication gates (effigy#635).
- Resolve ordinary catalog task secrets and the declared vault generate-hook join from the selected task catalog, so a child catalog's task-target keys and relative vault apply for both a root-prefixed selector and a child-cwd run. Nested `secrets init`/`set` pin `--repo` to that catalog; bare help-shaped builtins and `exec` payloads do not. Root-catalog tasks keep the root vault; parent and sibling secret sets are not merged (effigy#662).
- Nested sequence builtins pin `--repo` to the selected catalog except the forms shown to break public grammar or cwd semantics: `docs check` keeps invoking-cwd paths and repository-root default scope; `bundle sync` still rejects `--repo`. Other catalog-scoped builtins (`tasks`, `deps`, `changelog`, `doctor`, `release`, `deploy`, `bundle inspect`) keep the pin. Nested `secrets init`/`set`, bare help, and `exec` payloads are unchanged (effigy#663).
- Record fixed-category Git settlement refusal facts on synthetic release TestEffects before fixture cleanup, including checkpoint-resume prepare commits, with Run versus Resume and `--to` checkpoint labels. Test-only; production output is unchanged (effigy#664).
- Accept Compose progress only when its image, service or container subject is a single supported name token. BuildKit and package-manager output that ends in words such as `start` or `built` stays in the captured runtime output and no longer opens a new live row for each log line (effigy#700).
- Restored automatic Linux workspace artifact acquisition (effigy#701). A development install (`install:local` or a checkout build) builds its missing or stale artifact during host Prepare, once, and rebuilds after a same-version incremental change. A released Effigy downloads the matching GitHub asset on a cold cache, verifies its checksum and reuses the verified cache. Neither builds during publication or task entry. `EFFIGY_WORKSPACE_EFFIGY_ARTIFACT_SOURCE=download` now refuses on a development install instead of substituting the release.
- Avoid a false cleanup failure when a custody anchor retires during its final stop, while retaining independent workload group checks and positive group closure (effigy#709).
- Give automatic Linux workspace artifact builds an exact checkout-owned builder (effigy#710). The private builder's project is now scoped to the exact canonical checkout: a runtime-scoped checkout keeps its generation token, and an unmarked primary checkout gains a `-co-<digest>` suffix through the new `checkout_scoped_identity` container option the builder declares. A build therefore selects or creates only its own builder and reuses it across ordinary incremental builds, instead of colliding with another checkout's retained builder in the old shared project. A foreign or legacy builder is never inspected for effect, executed in, stopped, relabelled, mounted or adopted, and every full-ID, project, service, oneoff, running, checkout/scope, working-directory and writable-source-bind check is unchanged. A refused builder observation now names its concrete cause (malformed JSON, record count, short id, missing name or `State.Status`, ownership or bind mismatch) and no longer reports a validation refusal as a process exit code or a signal.
- Keep a running gateway's routes converging when a filesystem notification is missed or its first reload is refused (effigy#716). One owned worker is now the only place an observed endpoint snapshot is applied: the directory watcher only signals it, and it re-observes the committed Store snapshot on a five-second interval, retrying a failed observation from one second up to thirty. A missed event therefore no longer strands a route until something publishes again. Re-applying the already applied revision changes nothing - no revision-fence move, no DNS cache clear and no second idle stop - while a changed snapshot still updates the fence, cache, routes and idle generation. An Unknown, unreadable or out-of-contract observation keeps the applied table and reports its cause instead of becoming an empty success. Shutdown and every startup failure after the watcher was installed stop and join the worker.
- Keep managed panes bounded when a tab starts Effigy itself (effigy#729). The pane fact is `EFFIGY_MANAGED_PANE=1`, outside the `EFFIGY_INTERNAL_` namespace that Effigy's child environment and consumer wrappers scrub, so a nested child draws one start and finish per step with no banner or frame staircase. Every captured child a managed run starts marks its own children, whatever the front end. Standalone terminals keep live spinners; piped and `--json` are unchanged.
- Admit the borrowing environment's generated `data_from` volumes to the Colima nerdctl mount-budget preflight (effigy#730). Preflight now models the one supported external volume definition — `{owner_volume_name: {external: true}}`, optionally repeating that same platform name as `name` — and estimates the owner's platform volume path instead of adding this project's prefix, so a within-budget hybrid environment is admitted. Unknown external names, aliases, `external: false` or malformed external values, driver options, conflicting redefinitions and unresolved interpolation still refuse before apply, and admission only reads: borrowed volumes stay unowned, uncreated, unremoved and unrelabelled.
- Close four Stage1 admission holes found in review of PR 826 (effigy#732). `stage1_run` now requires occurrence identity before any step, so a wrong-boot probe cannot pass by omitting identity; a launched start that times out or returns nonzero still attempts the graceful stop and retains post-state; Unicode numeric lookalikes (`²`, `①`) and unknown XML encodings refuse as malformed config instead of raising; the genuine 719 replay skips when the private evidence is absent.
- Load a private gateway's TLS certificates when the daemon applies a committed route snapshot, so a missed cert-directory notification cannot leave a published HTTPS route answering `tlsv1 alert access denied` (effigy#737, QA cbef4a23). The route worker already re-observes the Store when the directory watcher is silent (effigy#716); that same observation now reloads the SNI resolver from the selected private root. An incomplete or invalid pair keeps the last loaded set and does not unwind the applied snapshot. Operator reloads replace the resolver in one write, so a handshake never sees an empty map between `clear` and the first `add`.
- Verify the Linux artifact builder's remount-capability drop on Colima nerdctl from the native OCI spec of the same full container ID (effigy#768). nerdctl's compatibility inspect rebuilds CapDrop only from the 14 default capabilities, so a dropped SYS_ADMIN never appears there, and the owned builder was refused on every ordinary automatic acquisition. The native witness requires no process capability beyond containerd's default set in bounding, effective, permitted, inheritable or ambient (so CAP_SYS_ADMIN and any other added power are refused), with CapAdd an empty list and the container unprivileged. A replaced ID, malformed or missing capability data, or a failed read refuses without replacing the builder. Docker keeps its CapDrop witness. No live engine, build or artifact is produced here.
- Finish the source preparation for the macOS Colima and Desktop runtime checks (effigy#769). C5's disposable check runs through the fixed guest helper with its own cidfile and is then inspected, removed and checked absent by exact ID, after the guest nerdctl version is observed to be the source-qualified one. D3 and D4 are proof-entry windows bound to their predecessors, and C5 and C6 are plain proof requests. D2 links Docker Desktop's pinned Buildx into the private config and creates fresh per-activation outputs, so a failed occurrence is never replayed. The proof selector clock now covers the largest declared proof stage. Source only; no native run.
- Install the pinned offline runtime-image debs in pre-depends order: `python3-minimal` and `python3` now install after their Pre-Depends are configured, a 22-package configured-state check gates the image, and D2 gets a fresh private Docker config per occurrence, so the earlier plugin link is never re-entered (effigy#776).
- The Linux setup's always-refusing accounting placeholder is replaced by the fresh-project witness when genuine complete evidence exists: a fixed offline collector proves no inode carries project 531 or the inheritance flag before the ext4 project/quota features are enabled (complete checksummed superblock/group/inode coverage of the supported layout, retained as bounded digests and counters), the activation completion consumer requires that witness bound to the activation's own rescue boot, and both production quota reads now require the kernel charge to equal the owned tree census exactly in both directions; missing or unsupported evidence still refuses (effigy#796).
- Qualification packet: prepare the fixed Linux engine-input observation source route (effigy#802). The boot-bound Linux diagnostic occurrence now also runs two read-only guest reads, `engine-artifacts` and `engine-units`, that pin the resident engine/builder artifact identities (`dockerd`, `containerd`, `runc` and the documented `docker-buildx` CLI plugin) by resolved path, stat, SHA-256 file hash and bounded dpkg owner/version metadata, and record the packaged `docker.service`, `docker.socket`, `containerd.service` and BuildKit-unit-or-absence launch metadata with only the allowlisted `ExecStart`-token, `ListenStream`, config-file, data-root and `--containerd` relationships, distinguishing custom overrides and drop-ins whose bodies stay unread. This is the accepted 783 §3.4 source action only: no engine binary is executed for its version, no daemon or socket is contacted, no process ancestry or storage location is established, and no fact grants E12 admission, confinement, a quota bound or setup credit. Outcome schema moves to `linux-diagnostic-observation-v7` and the launch request to `linux-diagnostic-window-v4`; a later separately pinned occurrence does the actual observation. Source-only; unarmed.
- Hosted CI now installs `cargo-nextest` for the released-surface lane and adds the checkout-built Effigy CLI to `PATH` for docs and JSON validation subprocesses.
- ### Fixed - The kernel probe's checked-pause control no longer releases a held observer until a reparented descendant has left the process table. A zombie still listed in its group was an unproven closure round, and the held observer had already passed its deadline, so the probe family could fail intermittently on macOS.
- The JSON contracts workflow now uses the supported selection artifact validation command and runs the existing contract library test that exercises valid and malformed artifact files.
- Managed host processes no longer infer credentials from short ambient switches or decimal integer settings, preventing false argv refusals and output redaction. Declared and Effigy-supplied secrets retain full protection. Stopped listeners now end readiness waits promptly, and process cleanup avoids an anchor-retirement race while reporting available verification details. Test fixtures use explicit environments and controlled startup, including Linux and shared-process corrections.
- Linux diagnostic guest-transport readiness now retries bounded failed probes with empty stdout throughout its existing shared readiness window, without depending on Parallels error wording. Each attempt retains bounded stderr text and stream hashes, and exhaustion reports the distinct stderr classes while preserving strict sentinel checks and all existing deadlines.
- Linux diagnostic observations now retry bounded failures before fixed read-only programs produce output, retain every attempt, and read applied slice limits directly from cgroup v2 files, including explicit empty IO limits. Guest loopbacks are classified separately from VM devices; writable-top and hard-quota gates remain unchanged.
- Fix native Colima image and container identity checks, isolated profile routing, guest file staging and builder freshness binding. Add repeatable unsealed chain and full-session smoke selectors, and prepare C2–C6 through one chained request while preserving every stage’s limits and receipts. Runtime input downloads reuse HTTPS connections within that same bounded operation. Workspace state masks retain scoped ownership for retirement, and retained builders use each operation’s original deadline. Forwarded host shell tasks keep their reserved run, separate redacted streams, signal outcomes and owner-loss cleanup. Durable workspace sessions use fresh bounded phases for each request.
- Fixed `effigy dev` handoff failing before it could start a stopped or never-started container stack with gateway routes. Running services with no published route port still fail validation, with the route domain, service and selected port named in the error.
- Builds, installs and script steps now show their output live on a terminal, with a short header and timed outcome instead of hiding progress behind a spinner. Linux artifact receipts and builder safeguards remain intact; JSON, piped and managed-pane output keep their existing behavior.
- Shared-service startup now refuses before publishing or changing containers when its machine gate or runtime inventory is unavailable or malformed. Replacement stops on a failed stop or removal, reports the failed phase, and preserves named data volumes.
- Gateway TLS reloads now share one worker and preserve all previously loaded certificates when any cached pair is invalid, incomplete or unreadable. The live routes endpoint reports TLS availability, including wildcard certificates, separately from route application. Restart an existing gateway explicitly with down/up to load the fix.
- Run status now distinguishes a missing journal row from unreadable state, and log following uses process purpose so tasks named `admission hook` or `env-schema exec` retain their workload output. Older journal logs remain readable.
- Nested task steps now share one resolved execution tree with foreground admission. Builtins launch exact arguments under supervision, preserving catalog targeting, payload boundaries, scoped environments and parent/child timeout limits without a shell rendering round trip.
- Docker target routing and container runtime observations now use shared typed adapters, keeping pinned endpoints and published ports consistent across startup, workspace handoff and gateway registration.
- Progress phases now publish their short label, detailed wait, count and blocker together, so terminal updates cannot briefly mix evidence from different phases. Moving to a new phase clears its previous events while verbose detail, managed panes and streaming output keep their existing modes.
- Deferrals that resolve to a container now refresh bundle sources before resolving their environment, keeping preparation and execution on the same container policy under one hold. A first run after a bundle update no longer probes the previous project or stops the stack before the deferred command starts. Missing container targets report the environment state or resolved project.
- The unsealed Colima full-session check now refuses a symlinked PATH executable or a missing writable session share before creating the checkout or starting activation, with a message explaining the required preparation.
- Managed output followers now share canonical cursor handling, preserving split UTF-8 text, log cutovers, redacted colours and final partial host lines across text and pane views.
- Host-process replacements retain the environment’s secret provenance and schema sensitivity from startup, while preserving ordinary ambient settings and wrapper environment precedence.
- Container rendering relocates Compose file references without changing matching text in commands, environment values or generated configs. Reports derive Compose input names from the render and include its overrides.
- Private Linux diagnostic probes retry empty transport refusals within the existing shared deadline and distinguish transport unavailability from malformed guest program output.
- Failed non-interactive task steps now retain their complete captured output in a private log under the run scratch and name it in failure evidence. Bounded summaries prioritize failing test names with their first panic or assertion lines over passing progress.
- Hosted test harnesses use their absolute built Effigy binary for builtin and Rhai child steps, without an executable override or nested Cargo build. Fix strict Clippy checks, read lifecycle fixtures from their run journals, and isolate executable-copy fixtures from concurrent test forks.
- Fixed load-sensitive environment fault-injection delivery by keeping unfaulted transition and holder cleanup on the recovery fixture budget until a fault has fired. Product deadlines and deterministic delivery assertions remain unchanged.
- Fixed Docker Desktop workspace activation when its host alias has both IPv4 and IPv6 entries, and fixed bounded cleanup of retained activation owners after publication fails.
- Session smokes read the live kernel journal with WAL-aware read-only access and recheck corruption reports through a consistent SQLite backup before failing.
- Fix custody residue after owner SIGKILL when the anchor exits during recovery verification. A positively observed anchor exit now reaches the existing bounded full-group closure observation, which still requires positive closure evidence and grants no new signal authority.
- Gateway route takeover now uses a shared 200 ms probe deadline outside the endpoint store gate and rechecks the recorded claim before publishing. Only a definitively refused numeric target or a missing checkout permits automatic takeover; hostnames, timeouts and observation errors retain the claim and explain how to retry or stop its owner.
- Kernel fault fixtures now give unfaulted cleanup steps the recovery budget, preventing slow predecessor settlement from truncating the supervisor matrix. Injected faults and deliberate stuck-effect wait-outs retain their short budget; product deadlines are unchanged.
- Make the successive workspace-client loopback fixture use blocking accepted sockets on macOS and report indexed connection failures, keeping replay ownership checks reliable under contention.
- Align the guarded workspace capture test with committed-output reads, checking that unfinished bytes stay hidden while keeping its original deadline and reporting observations under QA load.
- Make scratch sweep completeness checks independent of wall-clock load, and test expired-budget stopping separately.
- Scratch sweep behavior tests no longer depend on the production time budget, so their assertions stay deterministic under load.
- Linux native smoke cleanup now exports the GNU guest artifact, producer receipt, active-version marker and install identity under the host evidence root before removing guest outputs, and binds every exported file's SHA-256 in the completion record.
- Session smoke journal reads now recover committed WAL data from a private database copy when a crashed writer leaves SQLite without its shared-memory sidecar.
- A workspace activation whose frozen render names its image by content digest (`sha256:<digest>`) now binds the created container when the engine reports that same immutable digest under another repository spelling, which is what nerdctl answers (`import@sha256:<digest>`) for an OCI layout it imported without a name; the identity is still the backend's own resolved id, and a tag or another digest still refuses (effigy#901). A failed activation's sentence also no longer claims "exact owner cleanup settled" from custody alone: it reports the owned containers that remain, or that their absence is unproven, and names `effigy container down` (effigy#901).
- Manifest composition now calls the shared normalized conversion directly, removing its redundant deserialization wrapper while preserving path-aware errors and validation.
- Strengthen and consolidate tests across manifest, CLI, task planning, Rhai, UI and TUI behavior without changing product behavior.
- The round 4 package-manager test table now uses a named row type to satisfy strict Clippy without changing its cases or behavior.
- `effigy container up` now shows a runtime's own output as a bounded rolling window of its latest lines under the stage label instead of printing the whole stream, and the window collapses into the stage's timed result. The terminal points at the run's retained backend log: #277's 64 KiB bound and its `earlier backend output was dropped` marker stand, so it is a bounded tail rather than a complete log. Its path is printed once, labelled `output log (last 64 KiB): <path>`; a failure prints the last ~30 lines and that path before one failure sentence. nerdctl's known unsupported-Compose-field warnings (`Ignoring: … [Labels]`, `[Driver Labels]`, `depends_on … [Required]`) are counted into one summary line rather than echoed. Piped, CI, `--json` and managed-pane output keep their existing behaviour and no JSON field changes.
- Make the detached listener redaction test assert that raw secrets never appear on any surface, with deterministic redaction markers in the final JSON and captured log.
- A bind mount an inline workspace container declares is now resolved through the filesystem instead of compared as a string: a source that does not exist yet still refuses when its parent, or a link in the middle of its path, resolves outside the checkout, and an absolute source is refused rather than mounted. Preparing a task's host bind mounts now reports the Compose input it cannot read or parse, and the directory it cannot create, instead of skipping each and starting the stack against a missing host path; the runtime data tree is only widened for entries the host user created, never through a symlink and never for files another user owns (effigy#929).
- Host-process supervisors now retain cleanup and custody failures, and status reports preserve unknown observations with a diagnostic. Managed sessions refuse to continue when stop requests cannot be read, and environment inheritance uses typed declarations instead of parsing shell commands.
- Failed environment admission now preserves its typed settlement result and reports unresolved effects or cleanup errors alongside the original refusal. Workspace provisioning is split into owners for artifact planning and acquisition, authenticated receipts, release downloads, source inputs, bounded reads, guest I/O, permissions and publication.
- A failed step now records the output it produced even when that output was relayed live instead of captured, so `effigy qa` and `effigy test -- --no-fail-fast` failures keep their real stream, and the failure summary names the first failing and panic/assertion lines. The record is written to the configured scratch root's `effigy/failed-steps/<run id>/`, which outlives a harness teardown of the run's temporary directory, and the existing bounded sweep retires it after 24 hours.
- **Existing file mount sources are preserved.** Bind mount preparation now creates only missing host paths, leaves existing files and other filesystem entries alone, and still reports failures when a missing directory cannot be created.
- Detect Colima profiles that appear running but cannot be reached, show the targeted restart repair in doctor and runtime errors, offer restart only after an interactive confirmation, and run managed swap setup with the required privileges.
- Six diagnostics from the lead and papercut backlog now say what actually happened. Machine-local `[bundle.<name>].inputs` values are judged against the effective bundle rather than a pinned snapshot that the next `dev` or `container up` replaces, so a stale pin no longer warns that the bundle "does not declare that input" when the refreshed one does. An operator or private directory refusal names the mode rule it broke — `Trust::Operator` refuses a group or other write bit while accepting a group-readable 0755, and `Trust::Private` refuses any group or other bit — instead of calling both "readable by other users", and one helper renders that sentence for the store, gate and state-root paths so the wording and the `chmod 700` remedy cannot drift. A failed command whose `--json` payload is a whole envelope now carries the nested `error.human.what_failed`, evidence and `next_action` into the outer form, instead of "command failed (json output available)" with a null action. A retained failed-step record under a scratch root that is itself named `effigy` stays at `<root>/effigy/failed-steps/<run id>/` — the doubled segment is the namespace a later sweep descends into, and the guide now says so. `effigy test:focused` exports `EFFIGY_EXECUTABLE` as this checkout's `target/debug/effigy`, building it once through the Oxide selector route when it is missing, so a focused integration or lib test that nests an Effigy invocation no longer fails late as a relative custody executable. The feedback source scan requires the opening brace of a `\u{...}` escape, so a brace-less `'\uAB}'` is left visible as malformed code rather than blanked as a literal, and its docstring now claims only the notation it checks instead of rustc's whole grammar (effigy#946).
- `container up` and `dev` now prove a newly registered TLS route is servable: they complete a local TLS handshake for the route's SNI and, on failure, name the running gateway build and the `effigy gateway down` then `effigy gateway up` remedy instead of leaving the browser to fail. The loopback alias pool grows to 250 addresses, with `gateway setup` materialising one `lo0` alias per address so worktree churn no longer exhausts it. An isolated mount point reached through a symlinked ancestor is now refused exactly like a symlink at the mount point itself, so mount preparation never creates outside the checkout.
- A read of the kernel store now retries a store another process is writing instead of reporting the journal as unavailable. The read's open mode comes from the store's own side files, and a supervisor writes the same checkout journal beside every status, log and teardown read, so one attempt could meet SQLite's busy condition on files that changed underneath it and a `container status`, `logs` or `down` read could answer "host journal read is unavailable" under load. Each attempt now re-reads those side files, inside the caller's own remaining observation window and for at most five seconds, and a store that stays held for the whole window is still reported as busy rather than retried forever. No store is created, repaired or locked for writing, and the bounded read never waits on the store's writer gate (effigy#954).
- A managed host process no longer starts on a stale JavaScript install. When the manifest declares `[package_manager].js`, the preflight before any child or container starts compares each declared dependency's installed copy with the version the checkout's own lock resolves, for the package root at or above the process's working directory, and refuses a disagreement before the readiness budget is spent. The refusal names the dependency with its installed and resolved versions and the preparation that fixes it (the manager's frozen install, or `effigy bootstrap` when `[bootstrap].setup` is declared). Only readable locks and installed copies are compared: the binary Bun lock, pnpm and yarn locks, machine-linked packages and dependencies with no installed copy are left alone, so `effigy deps link` layouts and installs that live beside their container keep working. A listener that answers with the wrong status already ends the start as soon as it answers, so the stale front end's `500` is now reported instead of waiting out the readiness budget (effigy#954).
- A probe's deadline now bounds the workload it released rather than the observer's own fork, spawn barrier and registration handshake, so a delayed fork on a busy host no longer turns a bounded probe into an early "timed out during spawn barrier" refusal. The kernel fault harness also measures a faulted child's progress instead of its wall time and follows a guarded probe's exit instead of judging one sampled instant; the scenario points, observations, oracles, deadlines and grace periods are unchanged.
- The recovery test fixtures now live in the run's temporary directory (or the confined worker's `EFFIGY_RECOVERY_FIXTURE_PARENT`) instead of falling back to `HOME`, so a lost volume no longer strands unmanaged fixture scratch and its children under the operator's home; the Colima path-guard proof keeps both arms and names the cause when the run's own root is one of the fixed OS temp roots it refuses. A failing kernel-custody proof now prints the process identities its fixture home still records — each workload PID it published and the run's owner, supervisor and sentinel, with kernel start identity and process group — before that home is removed, so leftover processes can be attributed and stopped by recorded pid. The adapterless double-fork gateway fixture, the failing-path identity receipt and the lone-pid controls are unchanged in behaviour; they are proven again with the `gateway_private` listener and kernel custody selectors.
- Unknown recorded container engines now remain unknown and refuse volume and data actions until a backend is explicitly selected.
- The config schema templates Effigy prints are now loaded through the manifest loader by a test, and that test found two defects the text assertions could not: the canonical template's `include` override of `docs_policy.indexes.topic` named a path the template never declared, so a verbatim copy failed composition with "unused override path(s)", and the minimal starter declared `[tasks] test`, which the loader has refused since v0.11. The canonical template now carries the docs index it shows being overridden, and the minimal starter maps `check` instead of the reserved word. The minimal starter also no longer includes a docs fragment whose sections it does not document, so both templates now load exactly as printed.
- Stopping a workspace container is one progress line instead of three stacked spinners. Leaving a workspace used to draw `stopping workspace system`, the runtime's `stopping the stack`, and the transition's `Checking environment` at once, all timing the same stop; the outermost transition now keeps the single step while the runtime's own stopping and removing reports arrive as that step's sub-step text, so a slow stop still names the service holding it up. The stop-phase title keeps the lowercase sub-step wording the runtime reports, matching the sibling steps in the same paths. A failed stop still returns the teardown's own failure, naming the layer that failed and why (effigy#974).
- A capped output completeness footer now requires positive settlement of every foreground task's owned process group; incomplete or unknown settlement suppresses the footer without changing the task's exit status.
- A remote task whose workload deadline expires while its session is still registering no longer abandons that session. Identity, intent and client spawn run inside the workload deadline plus the launch's own stop grace, registration adds its acknowledgement budget as a further cap, and a registration that arrives there is recorded and then stopped under the already-expired deadline, so the run settles as timed out with its session stopped and settled instead of left unowned. A registration that already arrived is never discarded for a deadline, and a launch that registers nothing in that window still refuses and leaves the intent to settlement's nonce recovery (effigy#978).
- Test fixtures now stop when their runner exits, and owned process groups ignore exited zombie members.
- The documented `effigy.completion.v2` payload now matches what completion emits: `commands` lists each live built-in command once, in the CLI inventory's order, including `rhai`, `skill`, `run`, `runs` and `uninstall`. The payload schema id and shape are unchanged; the retired `demo` word is never offered.
- `effigy container shell` reports one completion step on every route. Inside a workspace container the handoff-local shell finished cell reported a hand-written `[ok] finished container shell for …` literal that ignored the colour decision every other step takes; it now renders through the same `effigy_runtime::shell::container_shell_completion` owner as the interactive and command-mode host routes, so the line is styled (and suppressed under `NO_COLOR`) exactly as elsewhere, and a failing handoff command still refuses with its status. The environment facade behind `container up/down/reset/shell` now keeps the class of a failed container inventory read — an engine that answered it is not running or a runtime that cannot launch is reported as unavailable tooling, a refused observation as unparsable evidence, and only a plain failed command as an inconsistent observation — instead of flattening every case into one text, and it no longer panics when its fixed evidence cannot be built (effigy#983).
- Fixed the post-registration TLS route probe racing the gateway's certificate reload: the handshake now waits on the daemon's live routes view until the reload owner has applied the route and loaded its certificate, then handshakes exactly once. A handshake failure after that acknowledgement still refuses with the build and remedy, and a reload that is never acknowledged reports the route as unverified (pending reload) instead of claiming the build cannot serve it.
- A foreground run whose owner dies no longer leaves its checkout gate held by an orphaned sentinel in an unreadable `unknown` state. The memory guard now observes the owner it recorded by boot and start identity, so a verifiably dead owner ends its cleanup-pin wait: the guard settles the run, releases the gate so the next invocation is admitted, and records one honest journal row — `interrupted` when the run's custody closed, `unknown` with `cleanup: "incomplete"` when a descendant or effect kept it open — never a success and never a process identity. `effigy run status` reports such a run as `interrupted` with `effigy run stop <run>` as its settlement, `effigy run stop` signals nothing for it, waits for that guard and reports the row it wrote, and a new invocation names the gone owner instead of reporting a dead PID as running. An owner whose identity cannot be verified keeps its custody held and still refuses, exactly as before.
- The task-engine kill-matrix cells now accept the honest owner-death record that a surviving memory sentinel writes after a SIGKILLed owner (interrupted with complete cleanup, or unknown with incomplete cleanup, never a success or a process identity), instead of requiring the pre-#986 absence of any record, while routed-signal cells keep proving the gate releases and no result is reported.
- Post-registration TLS checks now report per-route exposure as advisory state, so a pending reload or failed handshake no longer refuses container activation; missed reload events recover within 250 ms instead of waiting up to five seconds.
- Kill-matrix and run-control tests now wait for each run's recorded sentinel process to exit before finishing, with bounded fixture cleanup on timeout.
- Effigy CLI test helpers now wait for each fixture run's recorded supervisor and sentinel to exit, and suite leak reports identify the test that started the process.
- A reader of `kernel.db` or `machine.db` can no longer see a torn store when a writer checkpoints beside it. The read of a checkpointed store used an immutable SQLite open, which takes no lock and sees no checkpoint: a writer that opened beside it and carried its log into the database mid-read left the reader a mixture of the old and the new page trees, reported as `database disk image is malformed` for a store that was never damaged (and, in a tighter race, as a committed row that read as absent). A checkpointed store on a writable root is now read through SQLite's own write-ahead log with one query-only connection, which sees committed records and a consistent checkpoint image while a writer beside it is no obstacle; it materialises the write-ahead index for the length of the read only, writes no database page of its own, leaves no file behind and changes no database byte. A read-only or copied checkout has no writer to race and keeps the immutable open, which needs no lock, no index and no file (effigy#999).
- Keep private Compose interpolation permission checks portable across Linux and macOS by applying unchanged octal masks directly to `st_mode`.
- Publish and verify SHA-256 sidecars for all four release binaries, including Linux assets, so cold-cache workspace acquisition can verify the binary it downloads. The Linux build workflow also uses the maintained GLIBC check script while keeping its 2.35 floor.
- Recover this checkout's own never-started Linux builder (`Created`, empty inspect status) through the maintained activation when the staged source replaces its old direct bind, instead of refusing automatic artifact acquisition on the missing `State.Status`. The running parser keeps its refusal; the never-started shape is proven separately.
- Use the supported Nucleus CLI to prepare, link and unlink checkout worktrees in the developer lifecycle hooks.
- Preserve bounded anchor verification and follow-up closure facts in custody recovery refusals, with owner-loss matrix failure evidence in captured test logs.
- Bind repository JSON QA to the invoking Effigy checker so a stale PATH installation cannot misread current container-status fixtures.
- Distinguish unresolved release process group, residue and capture conditions in refusal messages.
- Coordinate private gateway first-start identity reads with a record lock created during the read, avoiding a false interrupted-publication refusal.
- Name environment recovery commands with the CLI's `container <NAME> <verb>` argument order so actual sentinel admission accepts them.
- Capture complete Git source command output before deciding whether a floating bundle ref moved, and preserve the pin when capture is incomplete.
- Preserve representative failing test names in nested task error output.
- Stop routed remote tasks when the admission hook held by their run exits, including during remote registration, and settle the recorded session.
- The `.styled-tap` sidecar publishes its style window through the atomic stage-and-rename boundary without fsync barriers. The sidecar is optional presentation data that grants no durability acknowledgement; a lost or torn window renders plain text, the designed fallback, and the canonical log is unaffected.
- A managed run whose owning client dies while its environment is still being brought up no longer leaks the environment behind a `cleanup complete` report. The run journals its environment-stop obligation once `up` ends, so the settle walks it in reverse order (K4); when the journal refuses the obligation because the run is already settling (the window a client's death opens), an owned environment's stop is discharged before the run ends and a borrowed environment's failure propagates. The `up` transition is also stopped and recorded when the stop is noticed, so no gate-holding child outlives the poll.
- Record pre-exec closure on a retained process core when a spawn is refused after retaining its core and before custody transfer (a refusing workload gate, a lost interpolation registration or a lost identity re-proof). The refused child never execs and its pre-exec group is killed and reaped at the refusal, so the settle reads release instead of contradicting live-custody evidence that reported cleanup residue for work that never ran: a v2 admission refusal settled its durable record with cleanup `incomplete`.
- Colima's nerdctl compose preflight estimates the serialized `nerdctl/mounts` label from recognized explicit primary-service bind and volume mounts across compose overlays, including resolved bind sources and JSON escaping. It models nerdctl v2.3.1's `Type`, `Source`, `Destination`, `Mode`, `RW`, and `Propagation` row shape, plus the label key and JSON delimiters. A sanitized 21-row structure fixture matches the observed 3630 bytes. Preflight adds a 2% reserve rounded up and refuses at the guarded 3900-byte budget. Unsupported volume syntax, known unmodelled service mount inputs and referenced top-level named-volume options refuse before apply. The estimate does not inspect image metadata for implicit `VOLUME` entries and the measured reserve is not a universal runtime bound. Docker backends keep their existing behavior; this guard does not consolidate mounts or make a consumer whose declared mounts exceed the budget runnable. An empty/null service entry in a runtime DNS overlay is treated as an empty mapping; other non-mapping primary-service definitions still refuse.
- Keep the workspace alias override and canonical environment identity in frozen publication inputs. Enrolment credentials use the reserved environment generation independently of the guest context generation.
- Render sealed Compose read refusals as human-readable messages.
- An interactive `effigy test` run that the operator stops can no longer report a terminated suite as passed or as a failed check. The supervised session records how each attempt ended — its own result, or a stop the session caused — and that record is the one outcome authority: a suite that finished keeps its own result, a suite the stop ended is `cancelled`, and a suite that never started is `not_started`. `effigy.test.results.v1` targets carry `outcome` (`passed`, `failed`, `cancelled`, `not_started`) beside the unchanged `success` and `code` fields, the text results name the same state, and a cancelled run exits `130`. A run the operator stopped is cancelled even when the stop arrived before any suite started, while a suite that reported its own failure keeps that failure: a cancellation is the run's own record, never a suite's exit status. An ordinary `130` or `143` exit is therefore a failure, in a terminal or without one; a suite that died from a signal no stop sends (`SIGSEGV`, `SIGABRT`) is a failure too. Only a suite the run that owns it recorded as stopped is `cancelled`, and that attempt's own child run closes as `cancelled` while a failed attempt closes with the code it reported. A nested helper invocation keeps its own exit code instead of collapsing to `1`, and a run's closeout uses that error's own outcome, so a cancelled `effigy test` closes its run as `cancelled` instead of `failed` and its step is recorded `Cancelled` with code `130`; a cancelled QA-group run closes its durable kernel run the same way. The session summary no longer renders a signal-terminated process as `OK`.
- A host task in a linked or detached worktree whose manifest declares no `[containers]` registry runs again. The absence is read from the manifest's shape, so it no longer surfaces as a container-policy refusal. A declared registry that cannot load still refuses, and a declared backing-service alias whose stack is not up still refuses before the run starts.
- Concurrent first use of a runtime-scoped checkout no longer refuses one caller with `invalid worktree scope`. The scope token is staged in full and hard-linked into place, so a reader never sees a partial token; racing callers all read the one published token. A malformed persisted scope is still refused.
- A managed host listener whose supervisor exits right after writing its final `failed` state reports that listener's own diagnostic, such as a reserved port that was already bound, instead of the generic "its supervisor exited before publishing readiness" error.
- The restart-policy update after `up` (`restart: unless-stopped` for services that declare none) reaches only containers whose full ID, project, service, checkout and scope verify against the current policy. It names the verified full ID and is re-verified right before it is sent. A foreign or same-name container gets no update, and the owned-binding refusal for the selected service is unchanged.
- A shared service's restart-policy update reaches only a container whose full ID, shared project, declared service, running state and render label equal the render `up` just published. It is re-verified right before it is sent, and a missing, foreign, stale, changed or ambiguous container gets no update.
- A direct foreground task stays in memory custody and records no `latest` or `history` entry, even when the user config declares a `[programs]` block. Only a block that puts a shim on the run's `PATH` (program absent, or `force = true`) moves the run to durable custody, since foreground runs carry no shims. `effigy tasks status` for such a task now reports `not-recorded` again.
- `effigy container <name> status --json` always includes its required `warnings` array, even when empty.
- A floating Git bundle source updates on `dev` again. The remote check read `git ls-remote` output that the terminal sanitizer had stripped of its TAB, so every check kept the old pin without a warning. The check now reads the object id and ref name with or without that TAB.
- Database seed and dump keep the database password out of every spawned command's arguments. The command plan carries `MYSQL_PWD` / `PGPASSWORD` by variable name and never the value, and each exec sources it from a private per-exec file that is removed afterwards, so `MYSQL_PWD=<value>` and `PGPASSWORD=<value>` no longer appear in a host argv, a process listing, a receipt or a diagnostic on either the checkout-local or the shared Compose route. Target resolution, the selected Compose project, seed/dump results, reports and cleanup are unchanged.
- A declared database data target whose service is `shared = true` now seeds and dumps in that service's own machine-wide Compose project and render, so `stack` and `hybrid` declarations of one shared identity feed one database and volume instead of failing against the checkout-local Compose that removed the service. The selected environment's declarations are used, so `--name hybrid` seeds hybrid's target rather than the manifest default. Before the first statement Effigy proves the expected render's every file (Compose input and bound configuration) is present, readable and unchanged, and that the runtime reports exactly one running container of the declared service in the declared project from the declared render digest; a missing, unreadable or altered render file, stopped or absent container, stale render, several running containers, an unreadable runtime or environments that declare the same service with different shared identities refuse and name the project and recovery command. A data step never publishes a render, starts or replaces a shared service — its own or an unrelated one — or falls back to a local service of the same name; a seed that selects a shared target skips its environment activation, and every activation a data seed performs (including a routed app-defined `data:seed` task) leaves shared services alone. A seed whose environment has shared services and is stopped refuses and names `effigy container up <NAME>` instead of bringing it up, because that would reconcile them; an environment with no shared services keeps its prior bring-up behaviour, and the decision is made per activated environment, so a catalog-routed step cannot start another catalog's shared service. The exec forwards the client credential by name only: each call creates its own private 0600 file that the Compose client sources before it runs, on the host or through the Colima VM transport, and removes it afterwards, so concurrent data commands never share a credential path and no value reaches a command line or a report. Every shared Compose call is bounded (15 minutes for a control call, one hour for a data exec) and takes its process group with it on expiry, while the complete output still feeds the dump artifact. Unshared targets keep the checkout-local route.
- Linux workspace artifact builds select the requested Rust architecture/libc target and retain a separate receipt beside each target binary. Missing target libraries or linkers refuse the build before it can attest an artifact.
- Workspace entry refuses a missing or retargeted `/usr/local/bin/effigy` link before handoff and authenticates the bytes launched through that entry.
- `effigy gateway setup` settles on Linux after it installs the low-port capability. The installed `effigy` then carries `cap_net_bind_service=ep`, so every later custody exec of it is a secure exec: the kernel clears the process's dumpable attribute, and `/proc/<pid>/environ` refuses the operator's own reads. Two kernel rules did it: the secure exec cleared the anchor's dumpable attribute, and the ptrace access check grants a read only when the reader's permitted capabilities cover the target's, which an unprivileged operator never does. The group anchor re-execs that same image, so custody could no longer read the anchor's nonce, refused to signal it, and the setup run timed out in settle with the process group still held by an anchor nobody could verify. The anchor now drops every capability it inherited and restores the ordinary dumpable state at entry, then verifies both — it runs no workload code, needs no capability and holds no secret beyond the nonce the contract asks it to expose — so the recorded generation, group and nonce still prove identity before any signal, while the work it belongs to keeps its own capabilities and low-port bind. A settle that still cannot finish now names the effect's own sequence, the redacted label its intent recorded and the recorded custody reason instead of only the elapsed wait, and `gateway setup` reports those entries when cleanup is incomplete — including when the last open effect is the one that stayed unresolved and no later effect can carry its reason. Every setup adapter child also records which program it runs, so two identically labelled setup commands stay attributable.
- `effigy gateway setup` works on a machine where the operator home has never held Effigy state. A gateway directory that is verified absent is no legacy state to migrate, so first-ever setup reaches the platform step instead of failing with `I/O error: No such file or directory`. Absence is never inferred from an error, and it is the operator's own answer rather than the root setup child's: a symlinked, unsafe or unreadable `.effigy` or gateway directory, a `.effigy` owned by root or another account, a home the operator cannot read or search, and a partial existing identity all still refuse and change nothing, naming the path and the repair. The refusal for an executable past setup's 512 MiB staging bound names the bound and points at a release build.
- Let completed machine gateway setup runs close their sentinel promptly, avoiding a setup failure caused by a sentinel-close timeout.
- Managed TUI panes now show nested Effigy progress as plain start and finish lines instead of repeated spinner redraws and banners. Shutdown takes over the progress display cleanly, and sequence labels name useful work instead of generated step numbers.
- Show Colima workspace sizing recommendations only for a selected workspace service, avoiding misleading advice for hybrid and database-only environments.
- An environment transition settles on a budget that starts when settlement does. The cleanup context used to be made when the transition opened, so a cold stack whose activation ran past 60 seconds left its settlement already expired and the command failed with `environment record ... timed out ... waiting for the environment to settle` after an apply that had succeeded. Each settlement now takes a fresh bounded 60-second budget: admission makes its own once `Gate(Env)` is held, so a transition that queued behind another one settles an interrupted predecessor on a whole budget, and the run's own settle and every settling holder make theirs when they start. `container up` and `container down` show the gate wait and the settlement as steps.
- A container workload's spawn environment drops every session vault access key, exactly as a host workload's does. A `.env` or task `env` entry named `EFFIGY_SECRET_PASSPHRASE`, `EFFIGY_INTERNAL_SECRET_PASSPHRASE`, `EFFIGY_INTERNAL_LOCAL_DEV_SECRET_ACCESS`, `EFFIGY_INTERNAL_SECRET_GRANT` or `EFFIGY_TEST_SECRETS_PASSPHRASE` no longer reaches a container; the run's declared secrets and the user's own variables still do.
- State stack `depends_on` now requires an earlier layer. A self-reference or a later key fails closed instead of planning in declaration order that ignored the edge.
- Digest-pinned `oci://` refs bind to their `@sha256:` pin through userinfo, and inspect/pull/stage refuse an observed digest that does not match.
- Builtin `effigy test` now routes a named-container suite's setup and teardown with the suite command, so those hooks run inside the selected container. Nested effigy re-entries still keep their own routing.
- `effigy contracts check-json` reports a payload schema or selection contract that is not valid Draft 2020-12 as `effigy.json-contract-body.v1` inside `effigy.contracts.check-json.v1`, and stops before any indexed command.
- Bun links no longer leave a machine-wide registration behind. `deps link bun` retires the registration it created once the consumer symlink and ledger exist, and an interrupt retires the same registrations before the signal stops the command. Retiral is the exact `(consumer root, library)` claim, so a sibling Bun root in the same checkout keeps its own claim. The completion retiral runs inside the apply's own index transaction after the ledger commits: a failed ledger write leaves the claim, registration and ledger untouched, a failed index commit restores any registration it retired and rolls the ledger and consumer links back, and a re-link over an existing claim always writes the retired claim out. An interrupted owner retires only what its own apply started. The transaction marks the moment it becomes able to create a registration, so a link that merely wanted the index lock retires nothing; the watcher then takes the index lock itself with a bounded wait and retains any registration another consumer claims, or one it cannot verify. It stops the whole `bun` process tree first — handler installed before the owner can create anything, spawns reserved and published, children in their own process group — and the command waits for the pending cleanup before returning. A shared or foreign registration is never removed. This is what stopped registrations pointing at deleted worktrees accumulating.
- Bun `deps unlink` now retires only the named consumer's claims when that checkout is already gone, instead of no-op'ing and leaving the worktree claim behind. Each claim records the checkout that wrote it, so `--repo` recovers a nested Bun root without reaching into an independently nested checkout, and a claim without that evidence is reported with the root to name. Recovery without the ledger releases claims only: it never inspects, removes or verifies a consumer `node_modules` link, because a claim names a registration rather than the consumer tree that owns a link, so an unreadable or malformed consumer path cannot block releasing the claim.
- Bun `deps status` and `doctor` now verify the consumer's `node_modules` symlink, which is the link. An absent machine-wide registration is expected; one pointing at another path is still reported as a conflict.
- Keep managed task secret values out of host and container process arguments, using stdin bootstrap or a private, acknowledged environment file for interactive container exec.
- Auto-discovered `effigy.local.toml` now replaces conflicting committed manifest leaves, with source and override details available in inspection.
- A release's `receipt.json` now matches `effigy release receipt <run> --json` at every checkpoint. It used to be written only once, before the final `complete` status, so a completed Run's file read as unfinished. It is now rewritten with each record write, through the same atomic route, and a paused or failed Run keeps its recorded non-complete status.
- Release settlement is no longer written into a release's receipt. A completed release stays `complete` even when its cleanup has not settled; `effigy release status` shows `Settlement: pending` or `incomplete` with the `effigy release settle <run>` action, and the JSON `run` object gains a `settlement` field only while settlement is pending. An unreadable release journal, a journal that has gone missing while release state remains, or an unreadable record now blocks `release status` instead of reporting no Run.
- Bundle step overrides replace the execution kind, including retired `draft` defaults, while retaining other step metadata.
- A shared service whose render directory is gone is refused before anything changes. When a container whose own render is gone still exists, whichever render it was created from, `container up` names it and the recovery (remove that exact container with `rm -f`, then `effigy container up <NAME>`), and does not restore the render or stop, remove or start anything. Its named data volume is kept. A container whose render is present and differs is replaced as before, and a missing render with no container takes the normal creation path.
- A container runtime that stops answering an inventory read can no longer hold one `container up` open for minutes. Every runtime read Effigy makes is bounded, and a bring-up's read after Compose returns and its readiness wait share one deadline: the environment's declared `[containers.<NAME>.health].timeout_secs` (60s by default), measured from the moment Compose returned. A hung read therefore spends that budget once, its probe child is stopped and reaped at the deadline, and the activation ends with one refusal carrying the usual `state: unavailable`, `readiness: unverified` evidence instead of a second Compose activation.
- Managed-task `status`, `logs` and `stop` (`mode = "tui"`) inspect or stop an existing session without acquiring a missing pinned source. The skip follows the selected task's own `mode`, including a prefixed catalog name and a task declared in an included manifest fragment. A real task run, including one whose first argument is those words, still acquires the pin.
- Mapping-form `build.additional_contexts` (`src: ../frontend`) now resolve against the Compose file that names them, the same as sequence-form `src=../frontend`. After render the path stays checkout-rooted instead of being read against the generation directory. Remote, already-absolute, and `service:<name>` named-context values are unchanged.
- An unreadable run-holder list warns. `container up` still applies the edit, since an unreadable list is not held, and prints a `[warn]` line on stderr that the holders were not checked. A readable list keeps its held-environment warning.
- Explicit Colima profile repair and reset no longer kill processes by command pattern. They refuse unprovable pidfiles and name the manual recovery option.
- A container readiness refusal and a Colima profile refusal name the failed service or profile, the cause they observed and one `next:` command. A bring-up that never becomes ready ends its diagnostic with a single `next:` line (`effigy container logs --service <NAME>`, then `effigy container up`), and a failed health read points at `effigy doctor`. A failed Colima command names its profile and carries its output as evidence. `--json` carries the same action in `error.human.next_action`.
- Human failures name their cause in words instead of printing a Rust `Debug` tree, across the container, release, managed-run and bundle-source planes: an unreadable kernel record reports the store's own sentence and next action, a failed container command reports `exit code 1` rather than `Some(1)`, a release refusal lists its unsettled effects as `publish tag` is `unknown`, and a manifest's unparsable source lock names what could not be read. A stop that interrupts a managed release now reads as the cancellation it is, instead of reporting that the evidence contradicts itself. The human-error Debug ratchet now covers the container policy, manifest and managed-run vocabularies that the Q-017 audit found outside it, and its baseline dropped to 102 specifiers from 135.
- `effigy doctor` shows a named step for each scan check while it runs: `scanning for god files`, `scanning for duplicate blocks` and `running health task`. Each ends with one line that names the check: `✓ god files: no problems found`, or `✗ god files: 2 errors, see the findings below`. Before, the deep scan showed no step and the health step cleared without a result. JSON and piped output are unchanged.
- A failing `bootstrap` setup or start step ends with `✗ running setup <selector> failed` (or `✗ starting <selector> failed`) instead of clearing, so the failed selector stays on screen above the error and its next action. A failed workspace shutdown names the system and its cause on one line: `✗ workspace system <name> shutdown failed: <cause>`. JSON and piped output are unchanged.
- A failed task run and a refused `deploy apply`/`redeploy` carry their next action in `--json` as `error.human.next_action`, the same instruction the text `next:` line prints. The deploy refusal's runnable command is now that line, not prose inside its message.
- A managed listener whose route republication failed retries while its port keeps answering, instead of staying unreachable until the child next goes silent. `container <env> restart` holds `Gate(Env)` for its stop and spawn only, so a hung readiness wait still yields to `down`, and a failed detach rollback settles only the restarted process, never an unrelated host process. The private orphan-certificate proof now waits on the actual `certs/` pair, and `test:gateway:endpoints` selects the fresh-store watcher proof.
- A custody anchor no longer ignores SIGTERM: an idle `__kernel-anchor` exits within a bounded grace when a harness stops the tree it started, and a run that completes still retires its anchor during settlement, so a settled run leaves none. SIGINT and SIGHUP stay ignored, because a terminal delivers them to the whole foreground group. Losing the anchor on TERM while workload members remain stays the existing `Unknown` outcome; no numeric group signal is inferred (Q-014).
- The built-in `effigy test` route owns the same suite sweep as a named test selector: after its last host suite it names, TERMs and KILLs any process that still carries the suite, and fails the route listing it. The marker rides the environment for Linux and a descriptor the suite's own shell opens for macOS, so a kernel custody payload still carries it.
- Concurrent runs no longer refuse each other with `state store: store busy`: the store uses write-ahead logging, one writer gate and a bounded busy timeout, and a racing first open of a checkout journal waits instead of refusing.
- A `--json` invocation always emits the command envelope, including one answered from the parent process, and documents its own version identity.
- A failed detached `container up` keeps the sanitized cause, the activation stage and its preparation step, and the backend's own last lines.
- A corrupt store's refusal names the one repair, and a journal mode that is not Effigy's is `Broken` rather than `Corrupt`.
- A task run from a nested catalog directory opens the enclosing checkout's journal, and commands run from the home directory no longer read `~/.effigy/state`.
- `effigy dev` delivers a project's container secrets every time the vault can answer, and a nested `effigy` launched through a tool that closes inherited descriptors still runs.
- Shared-service project names stay stable and shared-service port reservations no longer move on every `up`.
- A second `container up` on a running, unchanged stack recreates nothing, and a shared backing service no longer loses its port when another checkout brings it up.
- A gateway started before any route store existed serves the first route published after it, and a deleted checkout's stale route no longer blocks another checkout.
- Retiring a container stops it before removing it, so a `restart: unless-stopped` service is not restarted mid-retirement.
- Managed host cleanup keeps its owned TERM/KILL sequence, and a stopped service reports "container service `<name>` is not running" with the next step.
- `effigy test` host suites run nested Effigy invocations through the binary, and a detected Rust suite in `effigy test` runs through Oxide.
- `effigy container` without a name resolves `[containers].default` and then the `[systems].default` workspace container.
- A rendered Compose stack works on the `colima-nerdctl` (containerd) backend, including health checks written as a Compose `CMD` exec form.
- An edit a live run holds is reported rather than silently skipped, and a changed configuration under live holders keeps the running generation until they end.
- A checkout path that cannot be read is not a deleted checkout, so an unmounted volume or a permission refusal never prunes routes.
- A repository task named `fmt` runs again for `effigy fmt`, and `effigy changelog` accepts a CommonMark lazy continuation line instead of refusing it.
- The machine gateway stays running after its last route is withdrawn; it no longer stops five minutes after `container down`. A private gateway still stops once its route table stays empty for five minutes, and its operator log records the cause as `route table empty for 300 s`. A managed `container up` that finds the machine gateway positively stopped starts it, and a start that cannot verify a running gateway refuses instead of claiming it up.
- Shared-service and alias refusals suggest the environment's up command in the order the grammar accepts (`effigy container <NAME> up`); the previous `effigy container up <NAME>` form never parsed.

### Security
- Fail a container activation whose declared host process cannot start, in attached and detached modes alike, instead of demoting a plain (non-listener) workload's start failure to a warning only the detached supervisor's own output carries. An environment never reports success while its declared workload never started: the refusal names the process and its cause (effigy#559).
- Fail a detached `container up` when a plain host workload is refused before its first exec. The supervisor reports that launch on the owning client's event pipe, and the activation carries the kernel's key-only diagnostic instead of reporting success while the run settles failed (effigy#574). An ordinary later application exit still happens after the workload started. Secret classification and the argv guard are unchanged.
- Bind remote task recovery to its selected backend executable and working directory. Missing or changed identity leaves cleanup unknown rather than selecting another executable after the owner exits (effigy#590).
- Secure `effigy secrets export` plaintext destinations before writing secret bytes: the opened file is set to owner-only (0600) first, including when the destination already exists with broader permissions, and the held descriptor is secured rather than a later pathname lookup. A securing or write failure now refuses before any secret byte lands. On Unix, readers that already hold the destination keep their access; the export neither revokes open descriptors nor publishes atomically (effigy#610).
- Keep copied database seed payloads inside the owned `.effigy/local/db-seeds` staging root: target labels are percent-encoded into the staged file name instead of being joined onto the staging root raw, so an absolute or parent-bearing `--db-seed <target>=<file>` label can no longer write the payload outside that root or outside the checkout. The returned paths, the seed environment handoff, both metadata files and cleanup now name the same staged object; distinct labels stay distinct names, existing overwrite and duplicate-refusal behavior is unchanged, and ordinary `<target>--<file>.sql` output names are preserved (effigy#612).
- Supervise macOS preparation helpers against the stage deadline and live storage counter, retaining an unknown result if a child cannot be reaped. Native execution still requires a separately activated Nucleus proof and operator GO (effigy#694).
- Keep macOS proof input bindings stable across equivalent pinned checkouts (effigy#695).
- Allow a pinned macOS proof request to start its bounded stage window at the externally approved launch (effigy#696).
- Secure existing gateway stdout/stderr logs to owner-only mode on the held descriptor before appending or giving them to the daemon child. Existing bytes are preserved; unopened legacy files, directory permissions and raw diagnostic contents are not changed (effigy#736).
- Extend that proof-only Linux diagnostic occurrence with fixed, read-only writer-bound capability observations: every guest block disk and partition with major:minor, parent and sysfs controller path, the root mount/source/filesystem/UUID and its resolved ancestry, documented ext2/3/4 features, read-only quota-tool capability, and cgroup-v2 controllers with existing slice properties. Originals and per-read statuses (`observed`, `absent`, `unsupported`, `not-found`, `ambiguous`, `failed`, `malformed`, `not-attempted`) are retained; the facts stay observations and grant no setup, disk, hard-limit, association or trust credit (effigy#740).
- Wait for the guest session before systemd readiness in that proof-only Linux diagnostic occurrence: one fixed bounded read-only echo sentinel proves transport first, only the exact Parallels session refusal observed in the 745 run is retried inside the same readiness window, and transport retries, the one systemd wait and the first boot-ID read share that window with no extra start or extended budget. Ancillary metadata keeps an observed owner instead of only refusing it: the kernel's stat of a regular non-aliased file supplies its byte charge and owner without granting it input, config, extent or ownership authority, while bound inputs and the strict default still refuse and every refusal retains the complete observed stat identity (effigy#746).
- Read a partition's `removable` flag as `na` in the proof-only Linux writer-bound block inventory: the kernel exposes that attribute on whole disks only, so its absence on a partition no longer refuses the inventory or hides the root ancestry. Whole-disk flags stay strict, an unavailable or malformed inventory reads `unknown` rather than `ambiguous`, and invalid or unobserved cgroup properties stay visible findings. The retained effigy#747 original replays only through the legacy selector (effigy#748).
- Enforce the Linux artifact builder's host-write boundary (effigy#749, closing the SO-host-write gap left by effigy#743). The `/workspace` source bind is read-only and inspect requires HostConfig CapDrop to contain `SYS_ADMIN` (CapAdd empty, Privileged false) so remount cannot restore writability; the running builder's exact mount set is the one `/workspace` bind plus two owned cargo cache volumes and nothing else; compile output stays in the owned builder's private tree; after positive closure the host transfers the three capped roles (200 MiB / 64 KiB / 4 KiB) while receiving and atomically publishes a complete verified set. `export.released` is the observed leftover staged-export release. The compiler has no writable host bind and cannot choose the destination. A failed, oversize or interrupted transfer publishes nothing. Ordinary auto-build may recover an owned leftover still carrying a writable bind, extra host bind or missing SYS_ADMIN drop; restricted E14 refuses an old, writable or mismatched builder before claim. `release:linux:rehearse` uses the same maintained producer and does not write through `/workspace`. The cargo tree remains VM-side disclosed storage, not a host-bind counter. Caps and floors are unchanged.
- Close the fixed Colima route-echo, probe, stage and verify helpers through an authenticated guest envelope (effigy#754). The pinned helper records Linux `/proc` identity, waits the contained child, and the host binds a one-use nonce before launch. Helper bytes cross the Colima route as hex behind a pinned one-argv launcher; `own_source_sha256` hashes that payload from `sys.orig_argv`, `/proc/self/cmdline`, or the `-c` hex in `sys.argv`. The helper sets `PR_SET_CHILD_SUBREAPER` before spawn and refuses if `prctl` fails; after wait a live or zombie descendant whose ppid chain still reaches the helper cannot close. A local `colima ssh` exit stays `guest_unknown`. C2, C3 and C4 are admitted as plain proof requests. D2 is admitted on the host OCI/deb path from 756. Inner streams replace the step records and the raw transport is retained.
- Pin finite Ubuntu 22.04 arm64 OCI blobs and offline apt debs as the C4/D2 runtime-image inputs, fetch and hash them with exact size on the host, and build with `--network none` plus local `--build-context` oci-layout/debs so FROM cannot contact a registry (effigy#756). D2 is admitted on that host path. No image or package payload is produced here.
- Close the C4 runtime-input transfer and entry (effigy#765, closing the gap left by effigy#754 and effigy#756). C4 fetches the pinned OCI/deb set into an owned host input root, frames it once as a fixed finite stream of the exact allowlisted file identities with per-input, aggregate and framing caps enforced while copying, and streams it to the guest through the fixed helper, which writes `{guest_context}.oci` and `{guest_context}.debs` exclusively, re-hashes the readback and re-derives the OCI relationships. A second guest check re-derives the same layout immediately before the build. C4's four remote commands (`nerdctl build --help`, the build, the iidfile read and the by-ID inspect) now run inside the fixed helper, which rebuilds each reviewed command from bounded hex and reports the argv it ran; a local ssh exit closes nothing. C4 step envelopes are rebalanced inside the same 1200 s stage and 120 s reserve, and the receipt re-derives the retained spec, stream and guest receipts. C5 stays unadmitted because its remote `nerdctl run` still crosses as a local ssh exec step.
- Bind the macOS C1 stage to a launch-time proof window. Its window request names the original executor C0 receipt by exact path and sha256, re-verifies that complete genuine chain at the plan and at launch, and binds the token's first-use cache, image, Docker-config, profile and Lima state paths as absent before the claim. The plain C1 request keeps its pre-created absolute-time activation; C2–C6 keep plain-request-only windows (effigy#788).
- Recognize Docker 29.8.0's exact daemon-wrapped full-ID not-found response in the receipt-bound Desktop observation. Classification requires the source-qualified stdout and stderr bytes, a waited exit 1 and a previously matched engine identity (effigy#795).
- Update bundled SQLite to 3.54.1 through rusqlite 0.41.1 and libsqlite3-sys 0.39.1, fixing RUSTSEC-2026-0459 (CVE-2026-119375). The store schema, migrations and WAL policy are unchanged.
- Update the locked `ctutils` and Tokio dependencies to patched releases (`ctutils` 0.4.4 and Tokio 1.53.3) for RUSTSEC-2026-0385 and RUSTSEC-2026-0386. Cargo deny policy and runtime behavior remain unchanged.
- Prepare a private, proof-only Linux VM diagnostic observation route with complete extent accounting and retained originals.
- Redact a managed listener's quoted child output on every surface again: progress lines, detached text refusals and JSON withheld-route envelopes replace the values of secret-shaped `key=value` words with `<redacted>` (keeping the key), even when the value is a credential Effigy never classified, and the bounded tail stays bounded across long and truncated values. Capture-time redaction of classified secrets is unchanged.
- Add retained interpolation handoff to the existing kernel backup, binding the exact file descriptions to the Run and process before execution. Caller drop and Unknown preserve custody; helper loss preserves crash residue. Direct VM Compose and production Discard remain refused.
- Keep the Env Run's exact exclusion gates in checkout backup custody before acknowledging process registration; install live process custody before a caller's final spawn handoff.
- Preserve the interpolation file lock while a transferred file description is still held; preparing custody leaves cleanup refused without group closure.
- Preserve interpolation cleanup candidates when their ownership, mode, type or link count no longer matches the private-file policy.
- Check interpolation file identity before moving a cleanup candidate; leave a mismatched entry in place.
- Refuse secret-bearing VM Compose direct-child launches until retained kernel custody is available.
- Serialize Compose interpolation file creation, sweep and removal with a cooperative directory lock.
- Process custody proves the recorded group anchor before it records a receipt and again immediately before the workload `go` byte: the anchor's generation, readable custody nonce, group membership and start order must all verify. An unproven anchor now refuses the spawn with no receipt and no exec, and the blocked pre-exec child is reaped. A retained memory backup re-proves its own exact incarnation before it is sent a custody receipt, so a backup that exited or was replaced gets no frame and the refusal names the retained guard instead of reporting a broken pipe. A memory-backup receipt frame now names a per-guard request number that is reserved before the frame is written and never reused, so a lost or late acknowledgement can never answer a later receipt. The helper handshake protocol is version 3: an older helper binary and this one refuse each other by name instead of exchanging a frame they cannot interpret. Workspace `Discard` stays refused.
- Container-mode `up` validates checkout and backend identity, then refuses before preparation while private workspace preparation diagnostics are unavailable. Detached requests also refuse before admission. Private Compose entrypoints refuse before interpolation files or child launch. Startup intent accepts declarative prepared-input fingerprints and rejects serialized seals, backend evidence and session credentials. The production-shaped fake-backend proof does not qualify a native backend or the currently guarded path.
- Workspace startup refusal preserves primary and cleanup errors. A settlement error retains the stopped serving owner until explicit recovery or an owner-loss transition retries with a fresh cleanup budget.
- Compose interpolation files for the VM-hosted Colima backend are per invocation: a fresh random name, `O_EXCL|O_NOFOLLOW`, mode 0600 inside a verified 0700 `$EFFIGY_HOME/compose-env/` directory, removed when the Compose child is reaped. The v0.15 development line reused content-named `$EFFIGY_HOME/compose-env/<digest>.env` files that carried explicit environment values, possibly secrets, and never pruned them; that exposure was introduced and fixed in this development line. Legacy `<16 hex>.env` files are not removed automatically: they carry no lock, so no invocation can prove they are idle. The first invocation reports how many it left. Development builds may have left such artifacts. Once no pre-fix build is running, delete `$EFFIGY_HOME/compose-env/<16 hex>.env` by hand. A crash leaves its `compose-` file in place: no invocation removes it automatically, and the next invocation reports how many such files remain. A free file lock does not prove the Compose group closed, so the sweep no longer removes them. Removing a `compose-` file by hand is safe once no Effigy process is running. Interpolation file removal refuses an occupied quarantine name and never replaces it, so a removal no longer clobbers a file. This does not mean no durable secret copies exist.
- Host-process children use custody-owned output pipes instead of inheriting raw log descriptors. Their merged output is sanitized and redacted before append to the existing plain follower path; failed appends stop capture fanout rather than acknowledge unwritten output. Schema-sensitive and unclassified application-specific inherited environment values are passed to custody as secrets. At the first proven stopped boundary, an untrusted legacy host log is retained in private quarantine and replaced at the same path with a fresh canonical inode and durable provenance. Stop and reopen pre-upgrade followers after upgrading; already-open descriptors cannot be revoked. The bundled Underlay follower resets on inode change even when the replacement is larger than its previous byte offset. Effigy readers honor a durable committed extent and hide failed or torn appends; a poisoned log refuses restart for explicit operator recovery. Direct file/Underlay presentation reads may show a safe line before sync that is later lost on crash; they do not acknowledge durability.
- Managed panes consume redacted typed style spans from a bounded tap after successful plain append. Managed Standard output remains merged plain text in its canonical stdout log; plain and JSON readers use those bytes directly. Text followers bound partial lines and report expired-byte gaps without joining text across them. Host status uses owner/generation records rather than child log markers, and clears readiness when a listener becomes unavailable. A bounded generation drain gap resets terminal framing and reports truncation while preserving the declared restart policy and merged secret lookahead. Approved launcher boolean switches no longer cause spurious secret-in-argv refusals; schema-sensitive values, secret-bearing keys and unclassified environment values remain protected. Cargo/Oxide colour follows the initiating ANSI-pane capability and respects explicit colour preferences, NO_COLOR and CI.
- Workspace guest probes read bounded independent mount-root, boot and ELF facts before alias resolution or pinned TLS-only qualification. Session context verification also requires the exact admitted session generation; missing or stale generations refuse host access.
- An emulated image (one built for another machine type) still cannot publish a reserved workspace: no owner observes emulation qualification, so execution is claimed only for this host's own machine type and the input builder refuses the rest instead of guessing. A reserved publication also refuses to download a guest artifact inside its deadline; the host must already hold a current one.
- Secret-bearing process output drops terminal controls (CSI, OSC, DCS, SOS, PM, APC and the other non-printing bytes) *before* redaction, over merged stdout/stderr arrival order, so a value a child split with a control sequence can no longer reappear unredacted in a log, tail, JSON envelope or TUI transcript; a sideways carriage return inside a value is dropped, so it cannot erase or join what a display shows after redaction, while a `CR LF` line ending keeps its CR. Secret-bearing output is well-formed text: a C1 control (a UTF-8 `U+009B` CSI, for example) and an invalid byte are dropped, because a renderer drops them and joins what is either side; a TAB is dropped too, because a renderer moves the bytes after it to the next tab stop and the pane drops the escape that moves them. Ordinary processes keep their layout. Each stream's log and queue is redacted again over its own bytes, because keeping the streams apart can join halves that arrival order separated. A redaction replacement is a byte readers keep and no secret contains, so no reader can join across it; if no such byte exists for a secret set, captured output stops rather than write a joinable marker. Output for those processes is plain; ordinary processes keep their colour. The merged redacted arrival-order tail is the canonical captured tail.
- Require the release secret audit to scan the committed candidate tree and history since the pinned v0.14.1 commit, with exact fixture-blob exemptions.
- Bump `rustls-webpki` 0.103.15 → 0.103.16 and `webpki-root-certs` 1.0.9 → 1.0.10, clearing RUSTSEC-2026-0382 and RUSTSEC-2026-0383 in every TLS path Effigy ships (the workspace host channel and the gateway). Lockfile-only: no API, behaviour or configuration change. These were the versions the `check:supply-chain` (`cargo deny`) gate refused on `main`, which is what bounced unrelated work until the bump landed.

## [0.14.1] - 2026-10-08

### Added
- `effigy gateway recover` restores an ordinary upgrade past a live
  pre-identity gateway. It captures the trusted legacy PID/version pair,
  holds `gateway.transition.lock` for `up`/`down`/`recover`, inspects a live
  candidate through the bounded elevated `__gateway-legacy-candidate` reader
  (canonical live path, kernel UID, boot, precise start, UDP 15353 plus TCP
  80/443 role sockets), requires interactive digest consent (`--yes` cannot
  adopt), and stops only that adopted generation through
  `__gateway-legacy-stop` with per-signal revalidation. The adoption prompt
  renders the live executable path as lossless printable-ASCII with every
  other scalar escaped (`\n`/`\t`/`\r`/`\\` and `\u{xx}`), including bidi
  and zero-width format characters; the candidate digest still binds the
  canonical path. Version-only, malformed, or symlink `gateway.version`
  records are unknown in the shared lifecycle classifier, so `status`/`up`/
  `down` and managed auto-start refuse before start can overwrite them;
  version publication refuses to follow a symlink target. Confirmed selected-
  generation absence then compare-and-removes the unchanged records and
  releases the lock before a normal `gateway up`. A missing gateway directory
  is the absent-only start path. `recover --json` refusals emit
  `effigy.gateway.recover.v1` (`ok: false`) on stdout; `status --json` emits
  `effigy.gateway.status.v1` the same way. Unlocked `up` and `status` classify
  without stopping, deleting records, or staging elevated state; mutation
  runs after the transition lock (or in the elevated child that acquires it).
  Privileged vacant first-start stages operator-owned files under that lock,
  then releases before elevation. A vanished captured PID/version pair is
  refused as a changed record. Lock acquisition, elevated-state preparation,
  and daemon spawn refuse a symlink `.effigy` ancestor before creating a
  missing gateway parent, so the symlink target is left untouched. Custom,
  partial, or ambiguous endpoints refuse with no confirmation path. Managed
  and container auto-start still refuse a legacy record and point at recover.
  The local installer stages owner-only `effigy.previous` plus `.version` as
  evidence; recover never executes it. Live role evidence is not historical
  spawn proof; the last
  check-to-signal interval remains a disclosed TOCTOU.
- Gateway lifecycle commands now identify a numeric-only pre-identity record
  as requiring operator migration, distinct from an unavailable process
  probe. They preserve its files and refuse to signal, clear, or replace it
  from `up`/`down` or managed auto-start; `effigy gateway recover` is the
  supported consumer path, including when the previous executable was already
  replaced.
- `effigy release:verify-install` is a maintained heavy-admission selector for
  Effigy's post-publication tagged-source install proof. Invoke it through
  `./target/debug/effigy`; it runs the fixed child command
  `./target/debug/effigy release verify-install {args}` and forwards
  shell-quoted task arguments without replacing the installed local Effigy.
  This source follow-up is after v0.14.0 and is not in the published binary.

### Fixed
- Managed gateway build replacement now uses a local-only read-only preflight.
  If the recorded live identity is inaccessible, one existing elevated
  `gateway up` lifecycle performs the locked replacement; its process polls
  and immediate pre-TERM/pre-KILL checks read identity afresh without launching
  another administrator reader. A noninteractive or declined handoff preserves
  records and starts no replacement. Post-signal process-probe uncertainty is
  retried only within the existing bounded wait; cleanup and restart still
  require confirmed absence or a readable different generation. A failed
  signal is reconciled only after a fresh confirmed-absence probe, and
  persistent unknown evidence remains refused.
- Managed gateway auto-start keeps the operator terminal on the child's stdin
  (`sh -lc` now inherits stdin instead of replacing it with null) so the
  bounded read-only elevated identity reader can authenticate, while
  stdout/stderr stay captured for diagnostics. A noninteractive, declined, or
  otherwise unknown identity read still returns Unknown, so the lifecycle
  refuses without signalling or launching a replacement. Startup text now
  reports the preflight state
  (stopped, replacing a different build, or unverified) instead of calling an
  unknown or mismatched live daemon simply "down".
- macOS gateway boot identity is now the stable `kern.bootsessionuuid` session
  identity with validated command status and canonical-UUID parsing; missing,
  failed, empty, or malformed output is Unknown rather than a guessed value.
  Records written before this change stored the `kern.boottime` timeval, whose
  microsecond field drifts and whose seconds component is wall-clock adjusted
  within one boot. Those records still match the live daemon they published
  through the boot-time seconds plus the still-mandatory exact process start
  identity. A changed, unreadable, or malformed legacy value is Unknown: the
  lifecycle preserves the record and refuses instead of deleting a live
  daemon, so an old sidecar is never reclassified as absent or rewritten to
  match. That ambiguous case is honestly refused rather than guessed at; the
  approved `effigy gateway recover` route currently rejects sidecar-bearing
  records, so there is no automatic supported transition for an ambiguous
  identity-bearing record yet. A bounded, implementable specification of the
  recovery input boundary and the ordered confirmed-absent cleanup (resumable
  only from the full triple or the numeric-only pair, with a version-only
  remnant kept fail-closed and actionably refused) is recorded in architecture
  034 for an operator ruling; it is not implemented and does not widen the
  numeric-only route.
- Elevated gateway lifecycle now accepts the authenticated operator-owned
  gateway directory instead of rejecting it as unsafe. An elevated root caller
  behind the existing administrator-elevation marker trusts a directory owned
  by the forwarded operator UID only when that UID is non-root, matches an
  ambient `SUDO_UID` when present, and owns the forwarded `HOME` per the
  system passwd database. Unauthenticated root ownership checks, parent
  safety, no-follow file checks, owner-only `0600` records, fail-closed
  legacy/unknown handling, and fixed HOME/path target binding are unchanged.

## [0.14.0] - 2026-10-06

### Breaking
- Retired Effigy's heavy-admission lease store, store-writing backend, and
  `effigy admission status|run|runs` commands and JSON schemas after Queue
  removed its legacy joins. `EFFIGY_ADMISSION_DIR` is no longer read;
  `EFFIGY_HOST_SCHEDULER=0` now returns an unsupported-retired diagnostic
  before effects. Existing default or custom state files are untouched and
  treated as opaque historical data; no reader or migration is added. The
  prior `48183cf` binary is local rollout evidence, not a published consumer
  rollback target.
- Removed the Rhai object-storage host surface (`storage::provider`, `status`,
  `ls`, `head`, `get`, `put`, `delete`), the `effigy-rhai` `s3` dependency, and
  the vendored `vendor/s3` library, per the independent-retirement ruling in
  contract 043. Scripts calling any removed helper now fail with an
  unknown-function error and no compatibility shim exists. Live objects,
  buckets, secrets, and assets are untouched; generic MinIO catalog services
  and independent consumer S3 adapters are unrelated and unchanged. Residual
  consumer callers (for example `bovine-accelerator` Rhai tasks) break by
  design and are retired in their own repository.
- Lean Northstar repositories no longer carry a Queue manifest. `effigy init
  northstar` omits it; Queue closeout is the default, and repository overrides
  use Queue's `repository.set` / `repository.get` settings API. Project
  membership remains on `project.get` / `project.upsert`.
- Removed the `effigy papercuts` command and JSON schemas, `effigy-papercuts`
  crate, Northstar starter papercut file, contract 036, and guide 078. Queue's
  papercuts table owns capture and inventory after the portfolio import.
- The default `effigy docs` log index path and distribution closeout output move from `docs/logs/` to `docs/notes/`. Pass explicit paths for repositories retaining the former layout.

### Added
- `effigy release:prepare` is a maintained, `admission = "heavy"` selector for
  authorized in-place release preparation. It admits the whole operation before
  any compilation or file mutation, fixes the subcommand to `release prepare`,
  rejects `--repo`, enforces `--check-gates` for a mutating run, and forwards an
  explicit target version to the Effigy built from the invocation checkout. It
  never selects `execute`, `resume`, tag or publish, and it deliberately keeps
  prepared state in the invocation `main` checkout; ordinary milestone QA stays
  on Queue `project.qa.run`. `effigy release:prepare --plan` is the outer,
  no-write task plan, while `-- --plan` runs the inner prepare plan.
- Gateway lifecycle now persists `gateway.identity` beside the compatible
  decimal PID file and verifies boot plus precise process start identity before
  reporting or signalling a gateway. Legacy PID-only or unknown records are
  preserved and refuse lifecycle actions; root publication keeps records
  readable by the gateway-directory owner. When the kernel denies a live
  identity read, the existing administrator prompt can run a bounded,
  read-only check of the trusted gateway target. Authentication failure stays
  unknown. Old binaries ignore the sidecar on rollback, and the final
  identity-check-to-signal interval remains a documented TOCTOU.
- GitHub Releases will include verified, unsigned SHA-256 sidecars for both
  macOS binaries starting with the next normally authorized release. The raw
  binaries keep their existing names.
- Added a [v0.14.0 consumer migration checklist](docs/guides/083-v0.14.0-consumer-migration.md)
  covering breaking changes and compatibility from v0.13.1, with an
  incremental first-parent supplement for the later reviewed repair wave.
- Unset or `EFFIGY_HOST_SCHEDULER=1` routes heavy tasks (`qa`, `ci`, `ci:fresh`,
  `admission = "heavy"`) and heavy QA groups through the host-run scheduler
  (Queue/Nucleus owns capacity and scheduling). `EFFIGY_HOST_SCHEDULER=0` is
  retired and rejected before task effects; malformed values also fail closed.
  The scheduler launches the same invocation with a run token; nested calls
  reuse it in place, and an invalid token exits 77. An unreachable scheduler
  fails heavy work with exit 75 (no legacy fallback);
  `EFFIGY_SCHEDULER_OVERRIDE=<reason>` records a
  durable override and runs directly. Output, exit status and JSON envelopes are
  the child's; `capacity_timeout`, prelaunch cancel, run timeout and lost
  runs stay distinct, and interrupts ask the scheduler to cancel. Owned
  container start/removal facts report `true`, `false` or `unknown` and replay
  until acknowledged. QA-group run records gain an optional `backend` object
  (schema stays `effigy.qa-group-run.v1`). Run stop/logs commands and group
  `hard_timeout_ms` remain unavailable. Run tokens are strict per contract 010
  at pin `16fcb59`: keys are 44-character RFC 4648 standard padded base64 of
  exactly 32 bytes, token parts are unpadded base64url, claims are exactly
  `runId`/`epoch`/`class`/`root`/`exp` with integer UTC millisecond expiry
  (valid strictly `now_ms < exp`), and anything else — URL-safe or unpadded
  keys, padded or standard-alphabet token parts, RFC 3339, string or fractional
  expiry, unknown or out-of-range claims — exits 77 without queueing.
- Host-run followers recover a lost attach for at most five monotonic seconds
  with capped backoff, and only for endpoint absence/refusal or transport
  closure. Recovery revalidates trusted authority, peer identity, epoch and
  token keys, checks status for the same run, and resumes stdout/stderr at their
  exact delivered byte offsets. Trusted status or attach responses without
  stream-offset progress do not reset the five-second budget; advancing output
  or `output_expired` offsets do. Interrupt cancellation retries the same run
  ID through the same bounded endpoint roll. It never resubmits; trust/protocol
  failures fail closed, and exhaustion reports exit 75 with final state unknown.
- Host-run followers now treat socket read timeouts during attach as temporary
  idleness. They keep the same connection and any partial frame bytes while
  waiting for later output or settlement; request/status deadlines and the
  bounded endpoint recovery window are unchanged.
- Bounded QA groups (contract 051) land through the existing task pipeline:
  `effigy tasks qa-groups list [FILTER] [--file PATH]` inventories maintained
  `[qa.groups]` definitions plus at most one explicit temporary definition
  file, and `effigy tasks qa-group run/status/logs` resolve a non-executing
  plan (`--plan`), run every member sequentially through the standard
  pipeline, and persist a versioned run record with run-scoped
  pipeline-redacted logs. Group selectors resolve only on the group surface
  and never fall through to a same-named task or draft; temporary
  definitions are selected only by their explicit `--file` (relative paths
  resolve inside the selected repository) and carry a content digest.
  Required/advisory scope comparison returns `needs_planner` with exact
  tokens and reasons before any run exists; a declared match still runs
  every member. Heavy groups run as one Queue/Nucleus scheduler invocation;
  nested task references reuse its token, with scheduler wait reported apart
  from execution;
  over-budget evidence never changes check outcomes. Member records carry
  the task's real exit code (including 130, classified as cancellation for
  the member and the group), never a placeholder. `tasks qa-group stop`
  and `hard_timeout_ms` parse only to be refused before any side effect:
  owned-run supervision (contract 052) has not landed, and
  interrupted runs reconcile to `unknown`, never a pass. Payload schemas:
  `effigy.qa-groups.v1`, `effigy.qa-group-plan.v1`, `effigy.qa-group-run.v1`,
  `effigy.qa-group-status.v1`.
- `[drafts]` accept the same optional `admission = "heavy"` metadata as
  `[tasks]` (contract 046 extension). A declared heavy draft opts into heavy
  admission on direct runs and is classified heavy inside QA groups; absent
  metadata keeps today's ordinary classification, and the drafts inventory,
  direct draft plan, and run JSON carry the field only when a definition
  declares it. `effigy draft <SELECTOR> --plan` now also parses: the
  documented non-executing draft inspection was rejected by the parser
  despite the contract, and a global `--repo` before `draft` was silently
  ignored; both resolve against the selected repository now.
- `effigy tasks --json` (`effigy.tasks.v1`) carries an additive `selectors`
  inventory: one deterministic array of invocation-ready names
  (`effigy <selector>`) with `kind` (`task`, `managed-profile`, `builtin`),
  `source` (`catalog`, `builtin`), and the catalog alias (`null` for
  builtins). Query `.result.selectors[].selector` instead of flattening
  `catalog_tasks`, `managed_profiles`, and `builtin_tasks`, which stay
  stable. Display-only empty-catalog rows contribute nothing and deferred
  builtins stay excluded.
- `fs::write_file_if_absent(path, contents)` publishes a complete Rhai file
  payload to an absent destination with atomic create-if-absent semantics: the
  payload is staged on the destination filesystem and linked into place, so
  exactly one concurrent publisher wins and a reader never observes a partial
  winner. A losing call returns `false` without altering the winner; an occupied
  destination, including a dangling symlink, is never replaced. Failed staged
  writes clean up their temporary file, unsupported filesystems fail clearly,
  and `fs::move_path` now documents its replacement and race limits.
- `effigy container scope --json` reports the selected checkout's absolute
  path, scope kind and full generation token before archive without loading a
  container policy or contacting a runtime backend. It creates a missing
  token only for linked worktrees and locally marked ephemeral clones.
- `effigy release prepare` can satisfy a gate marked
  `reuse-hosted-evidence = true` with a successful GitHub Actions run for this
  repository's exact `HEAD` SHA, verified through authenticated `gh`. Unlisted
  gates still run locally. Missing, pending, failed, ambiguous,
  wrong-repository, or wrong-SHA evidence fails closed. The release record
  names each reused gate and links to its run.
- Task lock waits are bounded by `--lock-wait-ms` or `EFFIGY_LOCK_WAIT_MS`.
  Independent selectors keep distinct `task:<selector>` locks. A timed-out
  waiter names the live owner and `effigy tasks status <selector>`; that
  query keeps the still-running owner, including in-process sequence tasks,
  so the caller can retry after release.
  Lock-wait JSON stays in `--json` `error.details`. `effigy tasks unlock`
  accepts a task selector such as `validate:activity-routing` as
  `task:validate:activity-routing`.
- `effigy <selector> --plan` and `effigy draft <selector> --plan` resolve the
  task, catalog, and command without starting a task process. `--plan` is
  consumed by Effigy and is not passed through to the task. Unresolved
  selectors do not run deferral, exec aliases, or other builtins;
  `effigy test --plan` keeps the test builtin. `--json` remains an output
  format: `effigy --json <selector>` still executes.
- Graph lookups name a live refresh-lock holder (pid and age) and serve the
  last complete snapshot as `stale-index` instead of reading a partial rebuild
  or spending the query budget on the lock. Without a snapshot they return
  `missing-index` and do not query the live database. The snapshot is published
  after the search index is rebuilt, via an atomic replace that keeps the prior
  file until the new copy is complete. `--stale-index` reads that snapshot
  without waiting or refreshing; a cold checkout returns `missing-index` and
  names `effigy graph index --json`. A dead lock pid is a stale holder and does
  not consume the full in-flight wait.
- Container-routed worktree tasks verify the live checkout mount and refresh
  changed Cargo inputs before execution. Built-in Bun tests report the frozen
  `bootstrap deps sync` route when a fresh worktree lacks dependencies.
- `effigy bootstrap deps sync` runs Bun installs frozen against a committed
  `bun.lock` or `bun.lockb`. Use `--refresh-lock` to explicitly generate or
  refresh `bun.lock`; successful managed Bun installs also remove Finder and
  AppleDouble metadata copied into `node_modules` without changing local
  dependency sources.
- Linked Git worktrees receive stable, distinct generated-Compose identities
  and allocated host ports by default. `share_runtime_identity = true` opts
  into a shared Compose stack.
- Gateway route claims and teardown now check worktree generation ownership
  under a route-table lock, including TLS and TCP aliases; live foreign domain
  claims fail with the owning checkout path.
- Linked worktrees expose one effective host map (`effigy container hosts`)
  that rewrites declared HTTP routes and TCP aliases onto
  `<apex>-w<scope>.test` while the primary checkout keeps declared names.
- A full clone marked `effigy.runtimeScope = ephemeral` in its local Git
  config now receives the same isolated runtime identity as a linked Git
  worktree: a token in the clone's own `.git/effigy-runtime-scope`, distinct
  generated Compose names (`-ec-` tag) and allocated ports, the same
  effective gateway hosts (`scope.kind = "ephemeral-clone"` in `container
  hosts --json`), gateway route ownership, and `container retire` with
  retry-by-token after the clone is deleted. The marker is read from the
  checkout's own `.git/config` only — no global or system Git config, no
  include expansion — and no shared-Git-directory mount is added because a
  marked clone is self-contained. Unmarked clones keep primary-checkout
  behavior; recreated clones get a new generation token.
- `effigy container retire` removes one runtime scope's owned containers,
  networks, mutable volumes, isolated routes and ports using label proofs
  and a durable record under `~/.effigy/runtime-scopes/`, so cleanup can
  retry after the checkout is gone. The record aggregates every container
  environment and runtime profile in that worktree. Shared, persistent,
  external, and shared-identity resources stay, including repo-owned
  Compose volumes unless labelled mutable. Discovery failures and
  malformed inspect output keep the record. Deletion uses the profile that
  produced each labelled observation. TLS certificates are recorded, then
  removed under the route lock after an owner check; a foreign claim keeps
  its certificate. A second retire is success
  when nothing owned remains, and a shared-only retire then drops the
  durable record.
- Generated Compose and gateway registration now reuse one checkout-qualified
  loopback assignment. Retirement removes matching qualified and legacy keys
  only when their recorded checkout scope proves ownership. Stale reclamation
  requires complete Docker and Colima inventory; listing, runtime, or parse
  failures preserve assignments and report why reclamation was skipped.
- `effigy secrets unlock` accepts one operator passphrase, repairs the local
  dev key, and allows direct vault commands and secret-backed tasks to run
  without a prompt. `effigy secrets lock` revokes both local unlock files.
- `qa:docs` now runs `effigy changelog validate CHANGELOG.md`, so docs QA
  applies the same strict changelog heading grammar as release status and an
  em-dash release heading fails before review.
- Doctor rejects empty dependency entries and package symlinks into a
  standalone child's parent before running health. Installed packages require
  readable, named package metadata within the authorized install boundary;
  exports-only and type-only shapes remain valid. Local manager store links
  and verified workspace store links remain supported, including isolated
  workspace layouts.
- `effigy doctor --deep` checks the selected catalog's declared
  `[package_manager].js` and local JS install posture before running its
  `health` task.
  A child scope with a declared JS dependency and no complete local
  `node_modules` now reports `health.task.bootstrap` and names
  `effigy bootstrap deps sync <path>` instead of running health and letting
  Bun/Node resolve packages from an ancestor checkout. The guard verifies the
  declared runtime, development, and peer dependencies are present, so an
  empty or partial child install reports the missing dependency names too. A
  `node_modules`
  symlinked into an ancestor checkout or to a file is not a local install and
  cannot bypass the guard; a complete child-local `node_modules` directory
  satisfies the precondition even without a child lock. A scope with its own
  git boundary cannot be satisfied by an ancestor install, so a standalone
  child repository with no complete local install and no in-boundary lock is
  reported as `missing-local-lock` even when an ancestor provides a lock and
  install. An ancestor lock only satisfies the scope when the
  ancestor declares it in the manager-authoritative workspace source
  (`package.json` `workspaces` for Bun/npm, `pnpm-workspace.yaml` `packages`
  for pnpm) without matching a nested path below a declared package; the
  sources are never unioned, and an unverified ancestor lock is reported as a
  gap. A verified member also shares the ancestor install only when the
  manager's effective layout hoists member dependencies: Bun uses the hoisted
  linker unless `bunfig.toml` `[install] linker = "isolated"` or a
  `configVersion = 1` workspace lockfile selects isolated installs, and under
  hoisting a self-contained member (`installConfig.hoistingLimits =
  "workspaces"` or the root `workspaces.selfContained` list of member paths
  or names) needs its own `node_modules`; pnpm's default isolated layout and
  npm's `.npmrc` `install-strategy = nested | shallow | linked` also need a
  member-local install, while npm's default and pnpm's `node-linker=hoisted`
  share the root. Non-JS catalogs and dependency-free children keep running
  health unchanged.
- Focused validation selectors cover runtime inventory participation
  (`test:containers:runtime-inventory`), loopback reclamation
  (`test:containers:loopback`, `test:containers:loopback-policy`), backend
  selection (`test:containers:backend-selection`), and gateway registration
  (`test:gateway:registration-loopback`).
- The public `HostRunRoot`, `ScriptContext`, `RouteTableLock` and
  `LiveRouteTable` types now implement `Debug` for caller diagnostics.
  `HostRunRoot` and `RouteTableLock` redact their raw descriptors, and
  `LiveRouteTable` neither locks nor traverses the live table, so formatter
  output cannot block on the route lock or expose live route contents.
  `TokenKeys` and other secret-bearing types remain without `Debug`.

### Changed
- Release preparation can opt in to syncing a catalog pack support policy with
  the selected release before gates run. The policy joins the existing
  mutation preview and rollback protections.
- Plain primary-service `effigy exec` now requires a running service and
  reports explicit `container up` guidance when it is stopped, without
  starting the VM, service, or gateway. Workspace preparation batches
  metadata and numeric access checks, repairs only dirty owned volumes, and
  rechecks mutable paths on every invocation because they have no exact cache
  invalidation signal.
- Heavy host-run submissions now send only reviewed Cargo/Rust runtime controls,
  routing settings, and process variables explicitly referenced by the selected
  task or its transitively composed published tasks and drafts. Heavy QA-group
  submissions union those names from each resolved member using its declared
  task or draft surface. Resolution follows existing catalog selectors and
  guards composition cycles. Explicitly named process profiles retain their
  existing process-environment fallback, while catalog-defined and qualified
  profiles resolve from their manifests. Scheduler-provided PATH, HOME, run ID
  and token, ambient credentials, and unrelated shell variables are excluded.
- Host-run follow errors now direct unknown results to Queue/Nucleus for
  reconciliation by run id; they no longer recommend a nonexistent
  `host-run status` command.
- Read-only doctor workspace ownership checks batch the known mount metadata
  samples and numeric uid/gid read/write tests under the shared doctor
  deadline. Overlapping Rust cache paths reuse nested samples; wrong
  permissions remain path-specific findings, while an expired or hung batch
  reports verification incomplete without partial permission samples. The
  focused proof runs through `test:doctor:ownership-latency`.
- The embedded catalog baseline now tracks published catalog-pack `v1.1.1`
  (`ghcr.io/inflatable-cookie/effigy-catalog-pack@sha256:a83b723e14a131d9bba0eaddeb931c8b881157948f5a8e47e68610e62ba91989`).
  The generated `workspace-rust-bun` and `php-fpm` entrypoints start safely
  as the non-root workspace user when the root-owned bridge log
  (`/var/log/effigy-ssh-bridge.log`) is unwritable: diagnostics, including
  unavailable-forwarding warnings, fall back to stderr, and non-root starts
  honestly refuse what needs root (the mkcert system-trust update and
  php-fpm's root-owned secrets/msmtp initialization) instead of failing
  startup. Root-mode starts keep the full bridge and trust behavior.
- Container policy reads, discovery, plans and retirement lookup no longer
  register runtime ownership. Container activation records the checkout scope
  before starting the backend or creating owned resources; a failed start
  keeps that record for retry. Retiring a configured but never activated
  checkout reports no owned scope without probing its runtime profile.
- Plain `effigy init` no longer creates, refreshes, downloads, or installs a
  project-local Effigy skill snapshot. It preserves existing local skill files
  and reports installed guidance roots, canonical symlink aliases, missing
  installs, and distinct-root ambiguity. The stable `skill.codex_project`
  action remains an explicit opt-in snapshot and warns that maintained local
  paths may be replaced. Managed `AGENTS.md` points to the installed shared
  skill; fresh agent discovery and the executable on `PATH` must be verified
  separately.
- Vitest auto-detection requires package-owned evidence (`package.json`
  dependency/script, `vitest.config.*`, or `vite.config.*` with a `test`
  block, including `.cts`). A transitive `node_modules/.bin/vitest` is not
  enough. Commented-out or string-embedded `test` / `dir` syntax is not
  active. Quoted `test` / `dir` keys and regex literals that contain `//`
  stay active. When the selected package's config sets `test.dir`, the
  detected command includes that root. Explicit `[test.suites]` and
  `[test.runners]` stay authoritative.
- `effigy container cache list` (repo and `--global`) now reports reclaimable
  size totals in text and JSON, plus in-use size on the global report.
  Unknown per-volume sizes keep `size_complete` false instead of inflating
  the total. Prune still uses the same cache inventory; it does not widen
  which volumes can be removed.
- `effigy container retire` lists Created and stopped containers with
  running ones, discovers owned resources by `com.effigy.project` as well as
  scope and Compose project labels, and removes disposable scoped caches
  while retaining persistent data. This repository's `paseo.json` worktree
  teardown now calls `effigy container retire --yes` before unlink. Archive
  callers outside Effigy must invoke that command (or `--scope` after the
  checkout is gone) and must not treat `bootstrap teardown` or a zero exit
  on residue as success.
- Container startup now waits for profile-scoped Colima containerd and
  BuildKit probes, repairs a running but incomplete profile once, and waits
  for declared Compose gateway ports to appear in the matching runtime
  project before claiming routes. Bounded failures identify the runtime stage
  or exited service while preserving project, service, port and host-listener
  checks.
- `effigy init northstar` now directs planning and leads to Queue and omits
  repository plan and triage files. Effigy's own planning records moved there too.
- Task and draft text runs send the framed CLI header to stderr so stdout is
  only the task's own bytes. Command substitution no longer needs to strip the
  banner.
- Installed skill examples now invoke `northstar/retired-concepts`. The
  temporary `northstar-lean` alias is no longer taught in help, guides,
  parse tests, or `AGENTS.md`.
- Local operations classify the minimum secret scope before any vault
  prompt. Secret-free installed skill tasks and container checks that
  do not start a runtime (`status`, `logs`, `stats`, `reset`, `down`)
  no longer unlock an unrelated required project vault. Secret-consuming
  tasks, Rhai scripts with an executable `secrets::` path, and
  `container up` still fail closed with a precise missing-secret
  diagnostic. Comments, string literals, and longer identifiers such
  as `mysecrets::` do not unlock the vault.
- Generated Nginx health checks keep the wget exit-code shell variable
  after Compose interpolation. A site whose root returns 404 can become
  healthy; transport failures stay unhealthy.
- Migrated repository planning and current technical knowledge to lean Northstar. Queue now owns task briefs, status, and outcomes; user guides retain their existing paths.

### Fixed
- QA-group heavy submission reuses the captured invocation cwd instead of
  rediscovering process cwd, so nested or already-dispatched group runs keep
  the original caller directory. Member execution discovers catalogs from the
  group's resolved root (`environment.cwd` plus a capture at that root unless
  a nested task source is present), so `tasks qa-group run` with `--repo`
  still resolves members such as `root/ok` when the process cwd is another
  checkout.
- Inline-workspace scheduler start and remove facts share the manager
  compose-plan backend id. A Colima policy reports `colima-nerdctl` for both.
- Managed TUI sessions now render startup feedback before sequential child
  startup delays finish. Waiting, starting, running, and failed tabs remain
  visible while child output and cancellation are handled; the configured
  startup order and delays are preserved, and startup failure or early exit
  restores terminal state and cleans up only recorded session children.
- Remaining Unix `pre_exec` `setpgid` error paths now convert `nix::Error` with
  the allocation-free `io::Error::from` mapping used by the earlier doctor,
  exec-transport, and container spawn callbacks. A failed group setup cannot
  allocate in the forked child. Spawn still fails closed. The old direct
  mapper (`Error::other(error.to_string())`) returned `ErrorKind::Other` with
  a formatted message and no `raw_os_error`. On rustc 1.97.1 Unix,
  `Command::spawn` then surfaced that to the parent as `EINVAL` /
  `ErrorKind::InvalidInput` through std's errno-pipe fallback
  (`raw_os_error().unwrap_or(EINVAL)` in `sys/process/unix/unix.rs`). The
  mapper now preserves the original errno, so the parent sees that errno
  rather than the `EINVAL` fallback. Prove with `test:rust:postfork-safety`.
- Gateway lifecycle now distinguishes a confirmed-absent PID from an
  unavailable or ambiguous process probe. A `ps` launch failure, a failed `ps`
  with a diagnostic, or malformed/mismatched/multiple rows is `Unknown`; status,
  up, down and daemon start refuse to report a false stop, keep the PID and
  version records byte-identical for reconciliation, and never start a
  replacement. Status leaves confirmed-absent authenticated records in place;
  locked start or stop compare-and-remove clears them. Stop stays
  idempotent. The probe result is now explicit (`GatewayProcessProbe`), so it is
  no longer collapsed to a `bool`. The task 104 identity sidecar and fail-closed
  legacy policy described above now prevent a PID-only record from authorizing
  lifecycle actions. The final identity-check-to-signal TOCTOU remains. Tom's
  Q-001 publication block remains pending exact-candidate release assurance;
  the earlier PID-only risk was not accepted
  ([Q-001](docs/knowledge/questions.md#q-001--gateway-pid-identity), answered).
  Prove the probe behavior with `test:gateway:probe-state`.
- Gateway PID-file reads and direct probe/signal paths reject PID 0, PID 1, and
  values outside the positive signed PID domain before dispatch. Unix status
  requires one exact PID row from `ps`. The numeric-domain repair does not by
  itself establish start identity or remove the final signal TOCTOU; task 104's
  sidecar policy is described above. Prove with `test:gateway:pid-domain`.
- In-process run-array shell timeouts and managed lifecycle cleanup now stop
  the owned Unix process group on expiry and reap the direct child, so
  descendants cannot leak after a sequence `124` or a cleanup timeout,
  including descendants that ignore SIGTERM (group SIGKILL after grace).
  Isolated groups acquire the existing owned-children signal scope so Ctrl+C
  still reaches them when no heavy-run scope is active; a recorded
  cancellation then reaps the group (SIGTERM, then SIGKILL) because a
  background descendant may ignore SIGINT. The caller group is never
  targeted. Non-Unix hosts keep pid-only kill. Prove with
  `test:runner:timeout-descendants`.
- Owned in-process waits now terminate and reap the already-spawned child tree
  when signal-supervision initialization fails. The wait guard takes ownership
  of the child before the fallible signal-scope install, so a `Signals::new` or
  forwarder-thread error reports the original failure (never a command exit or
  success) and cleans up exactly that child's process group. The caller group
  and unrelated siblings are never targeted, and non-Unix hosts keep pid-only
  kill. Prove with `test:runner:supervision-init`.
- `effigy container <NAME> retire` now fails before scope resolution or
  runtime inventory, even with `--scope` or `--yes`. Unnamed retirement keeps
  checkout-wide selection, and `--scope <TOKEN>` keeps exact-record selection.
- `fs::copy_if_missing(source, destination)` now publishes through the same
  atomic create-if-absent path as `fs::write_file_if_absent`: the source is
  streamed into a staged file on the destination filesystem and linked into
  place, so a concurrent winner is never overwritten and the helper returns
  `true` only when its complete independent copy is published. Occupied
  destinations, including dangling symlinks, stay in place even when the
  source is missing or unreadable; a later write to the source cannot change
  the copy; unsupported filesystems fail instead of falling back to an
  overwriting copy. `fs::copy` and `fs::move_path` keep their replacement
  behavior.
- Container exec discovery and capture now keep the caller's absolute
  deadline. Colima service-name resolution shares the remaining budget
  instead of probing unbounded on a cache miss, and a spawned capture is
  supervised against the original deadline rather than a fresh timeout
  measured after spawn. An expired deadline never spawns, a slow spawn
  cannot extend the budget, and a timed-out child is terminated and reaped
  by its own process group. Cache hits and unbounded callers are unchanged.
- Recursive workspace ownership scans now prune every declared child mount,
  including same-device nested binds and volumes. Nested host binds are checked
  as the numeric workspace user without owner-equality requirements or probe
  writes, while nested owned volumes retain separate repair scopes.
- Implicit cache, lock, and local-overlay ignore registration now writes Git's
  local `$GIT_COMMON_DIR/info/exclude` and leaves the working tree, including
  tracked or missing `.gitignore`, unchanged. Linked worktrees resolve the
  shared admin dir from the `.git` file; invalid or dangling markers, a
  gitfile, `.git` symlink, linked common dir, or real `.git` directory
  that is a bare repository (Git last-wins for duplicate `core.bare`),
  read-only metadata, and symlink escapes fail without a working-tree
  fallback. Failures whose `.git` is a file or symlink report that marker
  rather than a fabricated `.git/info/exclude` path. `effigy init` still
  generates its reviewed `.gitignore` block.
- Provisioning Effigy-owned Rust target/Cargo volumes now repairs numeric-user
  ownership in one bounded exec per volume instead of two container execs per
  unowned file. Private 44339-entry fixture across three volumes: 88991 → 28
  runtime calls (same per-exec latency model). Protected bind, shared,
  persistent, foreign and read-only scopes are unchanged; timeouts and
  permission failures report not-ready. The bulk child uses `-execdir`
  (GNU find) so a mid-run symlink swap cannot redirect ownership outside the
  volume, and is capped at 600 s. A private GNU-find container fixture (44339 entries,
  three volumes, numeric 501:20 and 1000:1000) repaired in 3 execs and 193
  batched chown calls, about 2.2 s real. Not yet accepted against an installed
  consumer stack.
- QA-group local `--json` list, plan, run, and status output now suppresses the
  CLI banner while keeping each QA-group schema as one complete stdout JSON
  document. Global `effigy --json` continues to emit the command envelope.
- `effigy doctor` preliminary container liveness probes (Colima profile
  `status`, the primary-service Colima/`compose ps` check, and the SSH-agent
  socket preflight) now share one monotonic remaining-doctor-budget deadline
  instead of each granting a fresh per-subprocess timeout. An expired deadline
  never spawns a probe, a hung probe is killed and reaped at the deadline
  (only its own recorded process group), and timeout/unavailable never report
  a running, stopped, or clean result. The bounded doctor path stays read-only:
  it does not trigger a Colima runtime repair. Prove with
  `test:doctor:workspace-liveness`.
- After a Colima/nerdctl restart, a stopped owned stack container can recover
  its own stale transient health-check timer/service collision. Effigy
  inspects the full hexadecimal container ID, requires stopped status and the
  selected project/service labels, confirms `{id}.timer` and `{id}.service`
  in the selected profile are transient, then `systemctl stop`s only
  `{id}.timer` and `reset-failed` `{id}.service`/`{id}.timer` before one
  bounded start retry and inspect readiness. A stop/reset that exits 0 while
  the transient pair stays loaded is not recovery: Effigy proves the exact
  pair actually unloaded with bounded re-probes, so a late unload recovers
  once and a never-unloaded pair fails with its still-loaded load/fragment
  state instead of a false success. A start that reports the collision while
  inspect shows the container running is recorded as an unresolved health
  check with the exact inspect/start commands, never as a clean recovery.
  Already-gone units are idempotent; persistent, foreign, one-off, running,
  undeclared, mismatched,
  or unverified units are refused with inspected identity, the reason, and
  profile-scoped operator commands. Unit files are never deleted. Docker
  start is unchanged. Prove with `test:containers:healthcheck-timer` and
  `test:containers:healthcheck-unload`.
- Workspace permission prep no longer skips nested rust build/cache repair
  when the mount root already matches `workspace_user`, and no longer
  swallows chown failures with `|| true`. Headless workspace, primary-service
  exec, and routed tasks resolve numeric uid/gid, classify named cargo/target
  volumes as owned-disposable versus bind rust paths as verify-only, then
  verify actual read/write/create-lock as that non-root user before claiming
  ready. Named volumes used by two or more compose or managed services are
  not mutated (rust caches verify-only; other shared named volumes
  forbidden). `effigy doctor` `container.workspace-ownership` stays
  read-only, covers Cargo paths and declared target mounts, probes nested
  rust lock/cache paths with per-mount inspect subprocesses and early-exit
  after the first sample, kills those inspect children at the remaining
  doctor deadline, and distinguishes not-probed/stopped/unavailable from
  clean. Bind host sources, shared volumes, and symlinks are not
  mutated. Anonymous colon-less rust target mounts stay owned-disposable.
- Generated `AGENTS.md` Effigy Agent Contract now links its reference docs as
  upstream Effigy repository URLs instead of nonexistent consumer-relative
  paths; rerunning init rewrites the managed block only.
- `container retire` probes each recorded runtime profile first. A stopped
  profile no longer aborts teardown with a raw query error: host-side and live
  resources are still retired, the stopped profile is reported as unverified
  (`unverified_profiles` in JSON), the scope record is kept, and the command
  exits non-zero until the profile is started and retire is rerun.
- Running-Compose inventory decides runtime participation before any `ps`
  probe, without launching Docker, Colima, or a container. Docker is inactive
  only when every endpoint it could be using (`DOCKER_CONTEXT`, `DOCKER_HOST`,
  the stored current context, and the platform default socket) is an absent
  local Unix socket, so a Colima-only host whose Docker Desktop is stopped no
  longer invokes the Docker CLI or reports its absent `/var/run/docker.sock`
  as a failed authoritative inventory. A remote context selected by
  `DOCKER_CONTEXT` is never omitted by an absent local `DOCKER_HOST`, the
  `DOCKER_CONFIG` path and context names are read exactly as given, and any
  remote, reachable, stale, unreadable, schema-invalid, or unresolvable
  endpoint stays fail-closed. Colima participates when its CLI exists or when
  Colima/Lima instance state remains or cannot be inspected, because a running
  VM can outlive its client CLI; only a host with neither is Colima-inactive.
  Those failures still preserve uncertain owners, and identical
  skipped-reclamation warnings print once per launch while distinct failures
  still print.
- Built-in `test` honors explicit Cargo package scope. Passthrough that
  selects packages (`-p`, `--package`, including `--package=<package>`,
  attached `-p<package>`, and repeated selections) no longer widens to the
  workspace in auto-detected Cargo test and nextest plans or executions: the
  detection-added `--workspace` flag yields, so `effigy test -p app` runs only
  `app` and `--plan` shows the scoped command. Passthrough that selects the
  workspace itself (`--workspace`, `--all`) keeps the full-workspace run
  without repeating the flag (previously a runner usage error). Combining an
  explicit workspace selection with an explicit package selection is rejected
  as ambiguous instead of silently running every workspace member.
- Reapplying an active Cargo link now recognizes its patched path resolutions
  only after the desired-state ledger and the library's managed config block
  agree on each package, workspace, source, and local path. This refreshes the
  existing link without unlink/relink churn while unrelated path dependencies
  and damaged ownership state still refuse.
- Nested catalog selections keep their declared container target. When a
  nested member declares its own `[systems]` runtime target,
  `effigy <member>/<task>` executes on that member's container — its compose
  project, activation, and exec — even when invoked from the repository root;
  root workspace ownership no longer replaces the selected catalog's declared
  target. Container policy loading, runtime activation, and container exec
  use the owning catalog root. A selected catalog without its own `[systems]`
  table still inherits the invocation-scope (ancestor) runtime, and
  `run_in = "container"` with no resolvable target fails before execution
  instead of silently running on the host.
- Builtin `effigy test` routes each target catalog's suites through that
  catalog's declared container runtime, resolved with the same execution
  binding grammar tasks use. Suites of a catalog with a named-container
  target (and their setup/teardown steps) execute inside that container;
  host-scoped catalogs keep running suites on the host; suites carrying
  nested effigy re-entries keep their own routing; and a declared but
  unusable target fails before execution instead of silently running on the
  host. `effigy <selector> --plan` exposes the resolved runtime target
  (additive `runtime` section in `effigy.task.plan.v1`), and
  `effigy test --plan` reports `runtime` per target in
  `effigy.test.plan.v1`.
- Failed task runs under `effigy --json` keep their captured output:
  `effigy --json <task>` and `effigy --json draft <selector>` already attached
  the `effigy.task.run.v1` payload — including Rhai script diagnostics written
  before the failure — to `error.details`; nested built-in surfaces such as
  `effigy --json watch --once <target>` now preserve the same payload instead
  of reporting `error.details: null`. Envelope shape is unchanged; failures
  still exit non-zero and text mode still streams script output untouched.
- The documentation graph indexes tracked Markdown files whose
  repository-relative paths contain spaces. Graph record ids percent-encode
  whitespace, control characters, and `%`, so `docs/my file.md` and a literal
  `docs/my%20file.md` get distinct identities while every previously valid
  path keeps its existing id. `docs context` output still shows original
  paths and exact source text, and declared typed-relation destinations are
  recovered byte-exact.
- After a Colima VM restart, `effigy container up` starts owned Compose
  services that stayed `Exited` or `Created` instead of treating compose
  success as readiness. Start keeps volumes, including Postgres
  crash-recovery data, and does not delete systemd units. A nerdctl stale
  health-check timer warning is recorded when the owned container is
  running; a still-stopped service fails with its status, the start
  backend text, and
  `colima nerdctl --profile <profile> -- start <container>`.
  Inspect and start are bounded so a hung nerdctl command cannot hide that
  diagnosis. Recovery starts only currently declared Compose services;
  one-off `compose run` containers and undeclared orphans stay stopped.
  `effigy container status` lists those stopped owned rows.
- Recursive `effigy docs check` walks skip `target/` and `node_modules/` at
  directory entry, so a parallel Cargo or package-manager build cannot fail
  the check when a generated path vanishes. Default scope is still
  `README.md` plus Markdown under `docs/`. An explicit file path is still
  checked; a missing or unreadable owned Markdown file still fails.
- `effigy doctor` accepts test-suite `run` commands, managed run-step arrays,
  and single run-step tables using the same command and task reference forms as
  `effigy test`; empty or malformed suite runs include their manifest paths.
- `effigy release status`, `effigy release simulate`, and `effigy changelog
  analyze` treat a `Removed` changelog entry as a breaking change instead of a
  compatible fix. Under `pre-1-0 = true` a `0.x` removal now proposes MINOR,
  matching the documented pre-1.0 compatibility policy; PATCH stays reserved
  for `Fixed` and `Security` entries.
- A release heading that separates the version and date with a Unicode em dash
  (or any non-ASCII dash) now reports that the separator must be ASCII ` - `.
  `effigy changelog validate` and `effigy release status` reject it with the
  same actionable message instead of an unexplained "invalid release header".
- `effigy release status --check-gates` reports the configured gate verdict
  independently of the optional next-version proposal. An empty
  `[Unreleased]` section keeps `ready: false`, `next_version: null`, and the
  explicit unreleased-entries blocker, but no longer turns passed gates into
  a failed gate check. The status payload adds `gates_passed` and
  `gate_check_passed`; `simulate`, `prepare`, and `execute` still require a
  derivable next version.

### Security
- Managed host task secrets now reach child processes through their
  environment, stay out of command arguments, and are redacted from managed
  stream and headless logs.

## [0.13.1] - 2026-09-25

### Added
- `workspace-rust-bun` accepts `browser_runtime = "chromium"` to install
  Debian Chromium shared libraries and a basic font set at image build.
  Default remains `"none"`. The image still does not ship a browser,
  Playwright, or Node; consumers download their own revision after rebuild.
  Unknown values fail the build.

### Changed
- The generated `workspace-rust-bun` catalog snapshot and
  `catalog-pack.lock.toml` now track published catalog-pack `v1.1.0`
  (`ghcr.io/inflatable-cookie/effigy-catalog-pack@sha256:5699fcb8641424cc6365feb2a4c4cc7f6056de385fc9dc49f771aec63f6078ba`).

## [0.13.0] - 2026-09-24

### Breaking
- Executable `local`, `repo`, `deliver`, `extend`, and `admin` namespace aliases
  and their migration warnings are removed. Use built-ins directly as
  `effigy <command> ...`; the former namespace words now follow ordinary
  repository selector routing. Help groups remain for discovery.

### Added
- Published and draft task surfaces. `[tasks]` stays the small published
  command surface, and a new lifecycle-labelled `[drafts]` table carries
  provisional proofs and environments without polluting normal discovery.
  Drafts require the full table form with a strict `created` date, a non-empty
  `purpose`, and an optional strict `expires` date; compact shorthand is
  rejected. `effigy drafts [FILTER] [--json]` inventories selector, catalog,
  purpose, lifecycle, expiry, and composed source, and `effigy draft
  <SELECTOR> [--json] [-- <ARGS>]` runs one explicitly through the ordinary
  catalog routing, request, and execution pipeline. Drafts never appear in
  `effigy tasks`, help task inventories, completion task candidates, routing,
  or default task-status queries. Published tasks cannot reference drafts;
  drafts may reference published tasks, and draft-to-draft composition is
  explicit through `{ draft = "..." }` steps. Expiry is advisory evidence in
  `effigy drafts` and `effigy doctor`; it never disables, mutates, or deletes a
  draft. New `effigy.drafts.v1` JSON and additive draft fields on the ordinary
  task-run payload leave repositories with no `[drafts]` unchanged.
- Code-graph catalog scopes. A composed catalog manifest may declare
  `[catalog.graph] segmented = true` to make that catalog an independently lazy
  graph scope (pruned from its parent's scan) and `independent = true` to give
  it a deterministic database and lock under
  `.effigy/graph/catalogs/<encoded-alias>/`. All `effigy graph` subcommands
  accept common `--catalog <ALIAS>` and `--all-catalogs` selectors; without
  `--catalog` the invocation cwd's deepest segmented catalog, or the root
  scope, is selected. Graph JSON payloads carry additive `catalog.alias`,
  `catalog.root`, `catalog.selection`, `catalog.segmented`, and
  `catalog.independent` evidence, and `--all-catalogs` renders
  `effigy.graph.fanout.v1` with one complete outcome per catalog. A repository
  with no `[catalog.graph]` keeps its existing database, paths, schemas, and
  values. `[catalog.graph] independent = true` without `segmented = true` and
  segmented catalog roots that escape the workspace are rejected before any
  index access.
- `effigy skill run` can resolve an installed agent skill by name. When
  `--path` is omitted, the qualified `<skill>/<task>` selector's first segment
  selects the skill, resolved from the invocation project's
  `.agents/skills/<skill>` first and then from the unique installed global root
  under `~/.agents/skills`, `~/.codex/skills`, `~/.claude/skills`, or
  `~/.cursor/skills`. Project-local wins, symlink aliases of one directory count
  once, an incomplete project-local copy and distinct global collisions fail
  closed before any task side effect, and `--repo` never changes discovery.
  An explicit `--path` stays authoritative and unchanged.
- `effigy skill run --stdio passthrough` runs the selected host task with raw
  stdin/stdout/stderr and its own exit status, adding no Effigy header, footer,
  spinner, envelope, or newline. Preflight and launch failures keep stdout
  empty and write one diagnostic to stderr. `--json` is rejected with
  passthrough in either global or local flag position before execution.
- `effigy docs context --sources <PATH>` can query explicitly named,
  repository-opted-in sources sequentially, returning grouped
  `effigy.docs.context.sources.v1` evidence with per-repository status,
  provenance, freshness, and content identity. No consumer repository is
  modified.
- Release gate runs now persist full per-gate output and a redacted execution
  environment under `.effigy/reports/release/gates/`, with additive JSON paths
  and failure diagnostics that include a bounded output tail.
- Consumer-contract guidance now states that `effigy doctor --deep` may execute
  eligible repo-owned health tasks and is not guaranteed read-only, and
  documents `effigy doctor <task>` (doctor explain) as the non-executing
  routing probe that reports root, catalog, and selection mode without
  running anything. Proven by the Acowtancy consumer replay (card `1111`).
- `effigy service pack update` resolves the compiled official `stable` channel
  on `ghcr.io/inflatable-cookie/effigy-catalog-pack` to an exact
  `sha256:`-plus-64-lowercase-hex digest with no surrounding whitespace, then
  reuses the existing
  acquire-validate-store-activate transaction. A pulled descriptor digest that
  is absent, malformed, or different from the requested pin is refused before
  activation. Text and JSON report the channel and digest. A verified
  already-active digest is a no-op whose decision and report snapshot are taken
  under the durable store lock. Resolution, pull, compatibility, validation,
  and activation failures leave active, previous, and channel identity
  unchanged. Ordinary catalog use stays network-silent. The support-policy
  `oldest_update_capable_release` records 0.13.0 as the first release with
  public update support.
- Effigy now owns `support/catalog-pack-update.toml`, the machine-readable
  catalog-pack update support floor. A typed `effigy-catalog` validator checks
  schema, semantic versions, current-release membership, and the
  `oldest_update_capable_release` rule locally. Pack selection, acquisition,
  and activation do not read the file. Pack repositories may consume it only
  by resolved commit and blob digest.
- `storage::put` accepts an optional boolean `create_only`. When true, Effigy
  attaches S3 `If-None-Match: *` to the same PutObject request that carries the
  bytes, so exactly one of two writers racing for an absent key succeeds and an
  occupied key is never overwritten. The loser receives one stable diagnostic
  that names the create-only collision and never carries signed URLs,
  credentials, or response bodies. Omitting the option or passing `false`
  preserves the existing unconditional write byte-for-byte.
- `effigy service pack` manages independently versioned catalog packs:
  `status`, `install oci://<REPO>@sha256:<DIGEST>`, `install --path <DIR>`,
  `update`, `rollback`, and `reset`, each with text output, a standard JSON payload, and
  standard leading `--repo` / `--json`. Catalog fragments now resolve through
  four layers — project override, user override, active installed pack, then
  the compiled baseline. The compiled baseline is permanent: a machine with no
  pack store, no `oras`, and no network resolves exactly the fragments it
  resolved before, and no ordinary catalog-backed command performs a network
  probe. Installation is explicit and transactional — acquire, validate, store,
  then activate — so a malformed, incompatible, or failed candidate leaves the
  previous selection and previously installed content untouched. An active pack
  that later becomes unreadable or incompatible falls back to the compiled
  baseline and says so on stderr — a `[warn]` line normally, one
  `effigy.catalog-pack.fallback.v1` object under `--json` — for every
  catalog-backed command including container, system, workspace, and task
  paths, leaving existing stdout contracts unchanged. `effigy doctor` adds a
  `catalog.pack-health` finding naming one repair command. Selection re-proves
  the active pack on every use: manifest and fragments revalidate, the stored
  manifest is cross-checked against the install record, and the whole tree is
  re-hashed against its recorded content identity, so edited or deleted bytes
  cannot stay selected. `rollback` re-proves its target with that same check
  before mutating state and refuses rather than activating another unhealthy
  pack, and `doctor` recommends `rollback` only when that proof passes,
  otherwise `reset`. `reset` is also the recovery path for damaged store
  metadata: an unreadable or unsupported `state.json` is preserved under a
  `state.json.unreadable-*` name rather than deleted, a valid
  baseline-selected document is written, selection pointers naming no retained
  record are dropped, and every install directory is kept. Pack content may contain only regular files and
  directories with valid UTF-8 names; symlinks — including the pack root and
  `pack.toml` — are rejected before anything is read, hashed, or copied. Durable store mutation is serialized across processes by an
  advisory lock. Every successfully installed pack is retained — `install`,
  `rollback`, and `reset` never delete installed content — and reinstalling
  content the store already holds re-verifies it, repairing rather than
  reactivating a corrupt tree. `rollback` selects the previous validated
  install and `reset` selects the baseline without touching project/user
  overrides. The official channel is compiled in, so installed content cannot
  redirect it.
- `effigy --help` and `effigy help` now group the built-in command surface by
  operator job under the topics `work`, `local`, `repo`, `deliver`, `extend`,
  and `admin`. `effigy help <group>` renders one group's inventory, and
  `effigy help <command>` renders the same panel as `effigy <command> --help`.
  Grouping is discovery only: no `effigy <group> <command>` route exists, no new
  top-level built-in name is reserved, and a manifest task named after a group
  keeps its current routing.
- The `northstar` starter now emits the full Northstar documentation ontology as
  a `[docs_policy.graph]` block: 14 document kinds with authority weights,
  `Status:`-driven currentness, and typed `contract`, `architecture`, `spec`,
  `roadmap`, `card`, `evidence`, `supersedes`, and `next-task` relations. The
  emitted block states in its own text that it is copied configuration, not an
  inherited runtime dependency: `effigy init northstar` materializes it into the
  consumer `effigy.toml`, and from then on those committed bytes are the only
  runtime authority. Effigy reads no starter, installed skill directory, or
  template cache while answering a query, so upgrading Effigy or a skill cannot
  reinterpret an existing repository; adopting a newer template is an explicit
  merge.
- `effigy perf:docs-context-benchmark` replays a predeclared documentation
  retrieval corpus over an arbitrary-vocabulary fixture and the current
  repository, and fails when a declared live authority falls outside the top
  three, a declared historical rival outranks it, a directly named historical
  source is not retrieved, an unrelated high-authority document enters a report,
  or a fixture no-match query returns anything. Empty-result cases run only
  against fixture corpora; a live-target empty case is rejected before the
  matrix executes. Reports land under `.effigy/perf/docs-context-benchmark/`.
- `docs/guides/079-documentation-graph-profiles-and-context.md` documents the
  repository-owned profile, the copied-not-inherited adoption boundary, the five
  query shapes worth memorizing, and how ranking actually behaves.
- `effigy docs context <QUERY> [--max-sections N] [--max-bytes N] [--max-hops N]`
  retrieves bounded documentation evidence from the shared graph. Results are
  exact deduplicated Markdown sections with path, heading, span, source text,
  extracted fields, typed relation path, and machine-readable match reasons. A
  traversed result names its lexical origin in `seed_path` and prefixes every
  inherited reason with that path, so it never claims its own section contains a
  seed-only term.
  Relevance gates inclusion, so currentness and authority only order results
  that already match, and they outrank heading specificity across documents; a
  query naming historical material still retrieves it. Corpus term weighting
  only reorders and never suppresses the query's only lexical evidence.
  Budgets default to 8 sections, 24000 bytes, and 1 hop, with maxima of 32,
  100000, and 3; a section that does not fit is omitted whole and reported
  rather than truncated mid-section, and `truncation.truncated` covers section,
  byte, and hop exhaustion alike. An empty query is a usage error and a
  no-match query is a successful empty report. Text and the versioned
  `effigy.docs.context.v1` JSON payload carry the same evidence, and the command
  works in baseline mode without `[docs_policy.graph]`.
- `effigy skill tasks --path <SKILL>` and `effigy skill run --path <SKILL>
  <SELECTOR>` execute one explicit installed-skill catalog against an
  independently resolved consumer repository. Versioned JSON exposes source,
  target, invocation, and execution evidence; v1 rejects members, escaping
  composition or Rhai assets, manifest runtime/secrets inheritance,
  container-bound task graphs, and managed/TUI/concurrent shapes before side
  effects.
- Optional `[docs_policy.graph]` lets a repository name documentation roots,
  field labels, currentness sets, kinds, authority weights, and typed link
  relations. Invalid roots, currentness references, overlaps, and unknown keys
  fail before indexing. A normalized profile fingerprint participates in graph
  freshness, so a profile-only edit reindexes Markdown semantics.
- Markdown heading records now span the exact hierarchical section (heading
  through the next same-or-higher heading, or EOF) instead of the whole file.
  Configured `Label: value` facts and heading/label relations are stored on the
  shared graph with exact provenance. Repositories without a profile keep
  baseline document/section/link extraction with kind `document`.
- `effigy deps status` reports committed local dependencies as observed links.
  A Cargo `path` dependency or a Bun `file:`/`link:` specifier resolving into a
  sibling checkout is grouped by library checkout and reported with
  `committed_local` (`cargo-path-dependency` / `bun-file-dependency`) and no
  `desired` entry, so a consumer that already declares a sibling library can
  see the local dependency in force instead of only the correct `deps link`
  refusal. The reports are read-only observations; `deps link` and
  `deps unlink` behavior is unchanged.
- Generated `workspace-rust-bun` images install Clippy (`rustup component add
  clippy`) so consumer validate tasks do not need an extra rustup step after
  `container up`.
- `effigy --json deps status` detects a root Bun workspace (`package.json` plus
  `bun.lock` / `bun.lockb`, Bun `packageManager`, or workspaces) and reports
  `manager: "bun"` with `detected_managers` even when no local-link record
  exists.

### Changed
- `effigy doctor` is now a bounded structural-only check by default (10
  seconds). `--deep` explicitly adds enabled content scans and selected-scope
  `health` under a 120-second overall budget, with `--catalog`,
  `--all-catalogs`, `--refresh`, and `EFFIGY_DOCTOR_TIMEOUT_MS` controls. Deep
  scans share one scope walk and an exact atomic cache under
  `.effigy/doctor/cache/v1/`; doctor text and JSON now expose run scope,
  budget, completeness, per-check state and timing, and cache counts.
- `effigy docs context` keeps a repository-owned documentation corpus: catalog
  segmentation no longer removes an explicitly configured documentation root,
  and refreshing documentation context does not refresh a source catalog. Its
  provenance stamp is now stored per scope, so it does not reuse or overwrite a
  code scope's git stamp.
- The bundled Northstar starter now uses the flattened generation-plus-task
  model: generation READMEs own the approved frontier, executable planning
  units are top-level `gNN.NNN` tasks, and the documentation graph exposes
  `task` and `archived-roadmap` kinds instead of nested ready cards.
- `effigy docs context` answers a warm query on this repository roughly three
  times faster (p50 1935 ms to 602 ms on a current index; 2045 ms to 682 ms
  with a dirty working tree), and a stale docs-only refresh of 50 Markdown
  files drops from 12.8 s to 10.2 s under the default budget. The cause was
  glob recompilation: every documentation-profile compile revalidated kind
  overlap across every in-scope document, and every scope build asked each
  document for its kind, rebuilding the same `docs_policy.graph` matchers each
  time. Each distinct pattern now compiles once per process. Ranking,
  provenance, budgets, freshness identity, and every default are unchanged; the
  frozen `perf:docs-context-benchmark` matrix stays green and its results are
  byte-identical.
- The shared `effigy.graph.timeout.v1` detail now carries an additive `phase`
  block naming what the bounded run was doing when the budget expired
  (`freshness-scan`, `refresh-lock-wait`, `index-walk`, `index-files`,
  `search-index-rebuild`, `docs-scope`, `docs-rank`, `docs-select`), with
  `items_done`/`items_total` for the file-proportional phases, plus a matching
  recovery line. The schema id, schema version, and every existing field are
  unchanged.
- `release gates` announces its configured inventory and always emits progress
  on stderr, keeping JSON stdout contract-pure; first-time `.effigy` writers
  use the existing gitignore convention.
- Retired the `docs/roadmaps/backlog/` intake layer. Roadmaps now hold only
  promoted executable tasks while `docs/triage/` temporarily holds unresolved
  or deferred candidates with no execution authority; the two surviving
  candidates (consumer cohort expansion, vendored skill portfolio sync) moved
  to timestamped triage notes. Guide `049` is self-contained for versioning,
  rollback, support-window, and v1-planning policy, live references point at
  current guides and triage notes, and both repo-owned `qa:docs` and the
  bundled Northstar starter reject a reintroduced `docs/roadmaps/backlog/`
  through a `test ! -e` absence check. The starter also emits a
  `docs/triage/README.md` intake anchor.
- `effigy help <topic>` no longer silently falls back to general help. An
  unknown topic now fails with exit code `2` and names the valid groups and
  commands. When a manifest selector or `[defer] builtins` entry owns a built-in
  name, `effigy help <command>` defers with `effigy <command> --help` instead of
  showing the built-in panel, and never executes the repository's task.
- Markdown graph documents no longer infer kinds from path prefixes such as
  `docs/knowledge/contracts/` or `docs/guides/`. Baseline kind is `document`; a
  repository profile assigns kinds.
- This repository now ships its own `[docs_policy.graph]` profile in
  `docs/effigy.docs.toml`, so `effigy docs context` runs here with Northstar
  semantics instead of baseline mode. It is the starter block adapted to
  Effigy's real docs tree, and it deliberately differs from the template:
  `status` and `owner` are multi-valued because Effigy's roadmap and
  architecture documents carry per-section metadata lines.
- The `effigy` agent skill now routes documentation-authority questions to
  `effigy docs context` and no longer claims the graph profile ships without a
  docs-context command.
- Effigy's embedded catalog is now a generated snapshot of the official
  `inflatable-cookie/effigy-catalog-pack` `v1.0.1` artifact. The checked-in
  `crates/effigy-catalog/catalog/` tree is a byte-for-byte copy of the pack
  repository's canonical `pack/` root (now including `pack.toml`) at source
  commit `5ef0ec2b64612c7803cc6105a65ea462862a0b21`, and fragment behavior is
  unchanged. A typed `catalog-pack.lock.toml` records the source
  repository/commit, pack version, OCI manifest digest, and unpacked content
  identity; offline repository tests recompute manifest facts, content
  identity, and the deterministic OCI manifest digest from the snapshot and
  reject byte, manifest, version, content-identity, or lock drift, so a hand
  edit now fails `cargo test`. No public command is added and ordinary QA and
  use stay offline.

### Fixed
- `effigy graph` selects the invocation catalog from the captured runtime
  context, including embedded calls, so a process cwd outside the selected
  catalog cannot redirect graph indexing or queries.
- `effigy doctor` now bounds its subprocess work with the selected overall
  deadline. A stalled Cargo metadata or Git identity child spawned during
  dependency health or the deep scan inventory is terminated with its owned
  process tree and reaped, and doctor reports a non-zero incomplete result
  naming the `dependency_health` or `scan_inventory` phase with the completed
  evidence instead of hanging past its budget. The `0`
  `EFFIGY_DOCTOR_TIMEOUT_MS` override stays deliberately unbounded.
- `effigy skill run --stdio passthrough` now carries raw stdio and the leaf
  exit status through nested task steps, without adding a trailing newline
  to nested output.
- Cross-repository docs sources now require sharing consent from the neighbor's
  committed root manifest, decode Git dirty paths and rename endpoints exactly,
  reject duplicate checkout handles before querying, and distinguish absent
  portfolio directories from directory read failures.
- `effigy changelog validate` now rejects duplicate category headings under
  `[Unreleased]` while retaining historical released sections, and `changelog
  analyze` counts every entry even before duplicates are consolidated.
  Previously a repeated heading could silently hide earlier entries from
  release status and bump analysis.
- Committed Cargo resolution now uses patched `rustls 0.23.45` and non-yanked
  `chacha20 0.10.2`, clearing RUSTSEC-2026-0285 and the yanked-release warning
  with no `deny.toml` exception and no manifest, requirement, or feature change.
  Cargo also moved the resolver-required `aws-lc-rs 1.18.1`, `aws-lc-sys
  0.45.0`, and `rustls-webpki 0.103.15` transitives; full `cargo deny check`
  passes.
- The attached container startup SIGINT CLI test now waits for a fixture-owned
  marker written after the delayed startup child is active, with separate
  startup-delay and marker-wait budgets, instead of racing equal three-second
  deadlines.
- A provably stale repository-local install — the checkout's own
  `.local-install/bin/effigy` whose recorded `+local.<sha>` identity resolves
  in that checkout as a strict ancestor of its `HEAD` — now fails a strict
  manifest parse with the original TOML error plus the installed and current
  revisions and the source-build refresh
  `cargo run --bin effigy -- bootstrap:local`. Current installs, unprovable or
  divergent recorded commits, release/global binaries, and consumer
  repositories keep the ordinary parse error unchanged. Proven by card `1117`.
- `effigy deps link cargo` now links across a package version transition.
  Pointing a consumer whose `Cargo.lock` pins a released Git tag at a local
  candidate carrying a different version previously left Cargo holding the
  locked packages, recorded the patch entries under `[[patch.unused]]`, and
  failed verification. Planning now detects the transition per package and
  reports it, and link refreshes exactly those packages before verifying; a
  same-version link refreshes nothing. A patch Cargo still leaves unapplied is
  a verification failure that names the package instead of a silent Git
  resolution. Every affected lockfile is also part of the transaction, so a
  failed apply, refresh, or verification restores each one byte-for-byte
  instead of leaving lock residue behind.
- `effigy docs context` now keeps identifier-shaped query tokens
  (`catalog_tasks`, `foo::bar`) whole alongside their split words and ranks
  exact whole-term containment above split-word density. `catalog_tasks`
  retrieves the guide `026` section that contains that literal; `graph` still
  does not match `graphql`. Candidate recall still uses the shared FTS index.
  Proven by card `1114`.
- Cargo lockfile release sync now authorizes version changes by actual Cargo
  workspace package identity and each member's metadata-reported package
  version, preserving independent versions in mixed-version workspaces. A
  third-party package move is rejected and the pre-prepare tree restored even
  when that package's new version matches a workspace member's target version.
- Child-catalog test-suite task references now keep the originating repository's
  loaded container registry while using the selected child task's cwd. An
  explicit child registry still wins, and direct child invocation keeps normal
  discovery semantics.
- `effigy docs context` now shares `EFFIGY_GRAPH_TIMEOUT_MS`, typed timeout
  detail, health snapshot, and recovery guidance with graph queries. Cold and
  stale rebuilds announce progress on stderr; JSON stdout stays contract-pure,
  `0` disables the bound, and usage errors are validated before the timer.
- Documentation-context selection now reserves one fitting traversed result
  when at least two section slots are available, while retaining the best
  lexical result first. One-slot, no-traversal, and oversized-result behavior
  stays unchanged.
- `perf:docs-context-benchmark` empty-result proof is fixture-owned. The live
  Effigy target keeps its authority and historical cases and no longer carries a
  query that fails when its terms appear in documentation. A live-target empty
  case is rejected before the matrix runs. Current matrix is 11 cases;
  historical freeze logs keep the older 12-case counts.
- Leading YAML frontmatter in Markdown documents is no longer indexed as one
  synthetic setext heading. A complete leading `---` … `---` block — including
  an empty body or a body that begins with blank lines — stays metadata: real
  ATX/setext headings keep their original spans, and profile-configured field
  facts and labelled relations inside the block remain available. Incomplete or
  non-leading `---` delimiters keep ordinary Markdown heading behavior. The
  Markdown extractor identity bumps to `0.2.1` so unchanged files reindex after
  upgrade instead of retaining a stale synthetic heading.
- `effigy service list` no longer advertises root bundled catalog assets such as
  `README.md` or `compose.override.example.yml` as callable fragments. Bundled
  inventory membership is the set of first-level directories that carry
  `service.toml`. Filesystem override and installed-pack listing remain
  directory-based and unchanged.
- Rhai script hosts now set explicit expression-depth limits (`64` global /
  `32` in functions) on every production engine, matching the previous release
  defaults instead of inheriting Rhai's lower `debug_assertions` parser caps.
  A checked-in script that parsed under an installed release binary no longer
  fails the documented `cargo run --bin effigy -- <task>` fallback solely
  because of build-profile drift.
- `effigy docs add-log-index` now inserts a missing log entry as the first item
  under the `## Active logs` section of `docs/logs/README.md` (newest first),
  ahead of any current entries and never below a later section such as
  `## Next Task`. A missing or duplicated `## Active logs` heading is an error
  that leaves the index file byte-identical. Path normalization, report
  schemas, and repeat-run idempotence are unchanged.
- `effigy skill run` no longer resolves the consumer secret vault. A consumer
  that declares required Rhai-target secrets could not run an unrelated
  external skill task non-interactively, because Rhai secret-store construction
  eagerly unlocked the vault before the isolated script started. The isolated
  task source now runs with an empty secret store: `secrets::get`, `has`, `set`
  and `set_many` are refused with an explicit boundary error, and consumer
  `tasks`-target secrets are no longer injected into an external skill task's
  environment. Ordinary consumer task and Rhai secret behavior is unchanged.
- Project-local skill sync now manages every file in the public Effigy skill,
  including the built-in surface reference, with a parity test guarding future
  additions.
- `effigy rhai surface` catalog signatures for `regex::is_match`,
  `regex::replace`, and `regex::captures` now match the live host argument
  order `(pattern, value[, replacement])`. The previous catalog order was
  reversed and made wrong-order calls look like silent no-ops.
- Generic config reference/schema output now uses a repository-neutral
  `[docs_policy.graph]` example, while the Northstar starter owns its profile
  and the minimal schema stays profile-free. Agent guidance now routes by job,
  and graph status documents `--refresh` as its explicit mutation boundary.
- `effigy-rhai` state/deploy host helpers read an optional thread-local env
  override map before the process environment, so in-process runtime-context
  tests no longer mutate `EFFIGY_STATE_CAPTURE_CONTEXT` (and kin) with
  `std::env::set_var`. Production hooks keep using the parent-supplied process
  env when the override map is empty.
- `deps link cargo <library>` anchors the library inventory on the library's
  root workspace and links only its members, so a package the root does not
  list — a `[workspace]`-less example under `examples/`, or a self-contained
  prototype workspace whose package name collides with a root member — no
  longer fails the whole link.
- `deps link bun <library>` resolves the consumer's Bun package root instead of
  requiring `package.json` at the Git root. Without a root manifest the
  shallowest manifests are candidate roots, and the one declaring a library
  package is selected; an ambiguous choice is refused with the candidates.
  Links are keyed by that package root while the ledger, `.gitignore`, and link
  backups stay with the enclosing checkout, so `deps status` still reports them
  from the repo root and `deps unlink` removes the entry it wrote.
  `deps status` detects Bun below the root the same way.
- Bun root discovery keeps every manifest with no package-root ancestor rather
  than only the shallowest, so independent roots at different depths
  (`harness/` and `apps/studio/`) are both candidates for selection and
  package-manager detection. Discovery stops at a vendored checkout's `.git`,
  and `deps link bun` refuses a consumer root inside one, so a parent-level
  invocation cannot run Bun or change `node_modules` in a checkout that owns
  its own link state.
- Machine-local link state resolves to one ledger per checkout for every read
  path, so `deps status`, `deps pin`, and `doctor` see a nested-root link from
  either entry point. `deps pin bun --repo <nested-root>` no longer reads an
  empty nested store and bypasses its own active-link guard, and a vendored
  checkout with its own `.git` is no longer claimed by its parent's status.
- Workspace permission prep keeps one recursive chown for the authoritative
  root `node_modules` / `vendor` tree, shallow-chowns redundant child package
  trees, skips targets nested under another recursive prep path, and reports
  prep progress counts instead of silently walking every dependency volume.
- Workspace container handoff reuses an existing linux Effigy artifact with a
  matching rehearsal receipt instead of rebuilding through Docker Hub while the
  consumer stack is already Up. Reuse preserves the artifact's install identity
  instead of stamping the current host freshness onto a stale binary. When a
  rebuild is still required and fails, the error names cached-image / offline
  reuse options.
- Agent skill task-inventory examples now query `.result.catalog_tasks[].task`
  instead of the stale `.result.payload.tasks[]` path.
- Documentation and CLI help now agree on live JSON envelope paths, graph
  refresh/timeout recovery, special help families, and the generated
  `[docs_policy.graph]` reference; the project-local and distributed Effigy
  skills remain synchronized.
- Parallel git-bundle materialization serializes clone/fetch/checkout and
  `rev-parse HEAD` behind a per-cache file lock, so overlapping
  `docs/qa:*`-style manifest loads no longer lose HEAD mid-checkout.
- `effigy <task> -- <args>` now forwards the tokens after `--` into `{args}`
  instead of dropping them, so focused `test:unit -- paths` stays focused.
- `effigy test <suite> <catalog>` treats a matching catalog alias as a target,
  not a Vitest filter copied across sibling suites.
- `deps link bun` replaces Bun registry package symlinks (targets under
  `node_modules/.bun`) instead of refusing them as conflicting.
- `[release.gates]` run in declaration order, so cheap-first is buyable
  without renaming gates.
- `container volume list` marks a declared volume in use when its service
  container is Up, even if inspect missed the mount.
- Test suite task-refs keep container routing — explicit `run_in`, inherited
  `[task_defaults]`, or a workspace binding — by dispatching through the nested
  task instead of inlining the command on the host.
- `effigy tasks` still lists managed profiles alphabetically after
  `[release.gates]` started preserving declaration order.
- `effigy scan attention-markers --warning-marker/--high-marker/--critical-marker`
  now changes the rendered pattern lists.
- Generated compose can now combine explicitly pinned host ports with
  automatically allocated ports without panicking. Container status reports a
  stopped or non-exec-ready primary service instead of failing the command.
- `--` now ends task runtime-flag parsing, so `effigy <task> -- --repo <path>`
  forwards `--repo` to the task instead of switching catalogs. Leading
  `effigy --repo <PATH> <task>` still selects the target repo. `--json` after
  `--` is a task argument, not the CLI JSON envelope.
- `effigy doctor` accepts built-in `docs` sequence references and compact
  `{ rhai = "..." }` task values that the runner already executes.
- Graph queries now run under a wall-clock budget and report an
  `effigy.graph.timeout.v1` error envelope with index and refresh-lock health
  instead of stalling. Override with `EFFIGY_GRAPH_TIMEOUT_MS` (`0` disables);
  `graph index` and `graph watch` stay unbounded.
- The graph index skips installed packages and build output at any depth
  (nested `node_modules`, `dist`, `.svelte-kit`, `.next`, `.nuxt`, `.output`,
  `.turbo`, `.parcel-cache`, `coverage`, `__pycache__`, `.venv`) and prunes
  them during the walk.
- Workspace containers started from a linked git worktree now mount the shared
  git directory, so in-container `git` works instead of failing on a host-only
  gitdir pointer.
- A missing non-catalog workspace extra mount now warns and is skipped instead
  of aborting `container status` and `doctor`. Catalog members still fail.
- Bun package discovery skips macOS Finder metadata (`__MACOSX/`,
  `.AppleDouble/`, `.DS_Store`, `._*`), and `deps status bun` reports Finder
  metadata found inside a `file:` dependency with a removal command that clears
  every reported class.
- Secret vault reads and mutations from a linked git worktree resolve to the
  primary checkout's vault, so worktrees share one machine-local vault instead
  of forking a partial local one. Vault creation still writes where it was
  asked to.

## [0.12.1] - 2026-08-25

### Added
- Release `sync-files` now accepts secondary `package.json` manifests and
  updates their root version during prepare with layout-preserving edits.

### Fixed
- `release verify-install` now rejects non-Effigy repository roots before
  network work and directs library or service releases to repo-owned consumer
  smoke validation. CLI help, release docs, and the bundled agent protocol now
  describe the command as Effigy's self-hosting binary verifier instead of a
  generic release closer.

## [0.12.0] - 2026-08-24

### Breaking
- Effigy now requires Rust 1.97.1. The Rhai and vendored S3 transport graph is
  unified on reqx 0.2.0 instead of carrying separate reqx major versions.

### Added
- `effigy doctor` now reports a named `container.workspace-ownership` finding
  when a running workspace has root-owned paths in managed workspace volumes
  or its Bun install cache.
- Managed `mode = "tui"` tasks now have a headless concurrent runtime through
  `effigy <task> --headless` or `EFFIGY_MANAGED_HEADLESS=1`, with persisted
  per-process state and logs under `.effigy/runtime/managed/` plus task-local
  `status`, `logs`, and `stop` companions. Headless failures report the failing
  process log and tail instead of reducing lifecycle failures to a bare exit.
- Managed readiness deadlines are configurable with
  `health_wait_timeout_secs` (default 60 seconds).
- `deps pin bun <LIBRARY_PATH>` and `deps unpin bun <LIBRARY_PATH>` now author
  an explicit committed root-consumer override closure without running install
  or changing Bun lockfiles. Text and `effigy.deps.pin.v1` JSON reports expose
  conflicts, writes, verification, portability warnings, and next actions.
  Disposable Soundcheck/Poodle proof covers cross-repository `file:` edges,
  one canonical local package identity, exact unpin recovery, and untouched
  intermediate repositories.
- `deps status bun` and doctor now warn when a cross-repository `file:`
  dependency exposes a package symlink from its own `node_modules` into a
  third checkout. Findings name the dependency, package, symlink, target, and
  unlink-or-override remediation.

### Changed
- CLI help, generated task configuration guidance, active reference docs, and
  the bundled agent skill now expose managed headless companions, readiness
  scope and timeout, process ordering, workspace ownership diagnosis, and
  non-console exec identity consistently.
- `effigy dev` now unlocks task, container, and Rhai secrets through a separate
  mode-`0600` local-dev key after vault setup. Direct vault commands remain
  passphrase-gated; existing vaults prompt once on the next `dev` run to add
  the local-dev channel.
- Effigy's release protocol now requires a successful manually dispatched
  `ci.yml` run for the exact candidate source commit before release prepare or
  execute. The self-hosted release configuration enforces the
  proof and rejects missing, red, pending, or different-commit CI runs.

### Fixed
- Debug builds now embed bundled catalog and starter assets, preventing
  parallel tests that change process cwd from making `effigy init` and
  container fixtures fail nondeterministically.
- Release preparation no longer fails nondeterministically when parallel
  contract-selection tests race on a timestamp-derived temporary directory.
- Updated the locked `h2` dependency to `0.4.16`, resolving
  `RUSTSEC-2026-0258`. `deps pin bun --dry-run` can now use its existing
  read-only text-lock fallback when the Bun executable is unavailable.
- `effigy exec` now works from non-console sessions without requesting a TTY.
  Primary-service execs use the same declared workspace user and `HOME` as
  host-routed tasks, while explicit non-primary service execs retain their
  service-defined user.
- Container secret forcing no longer promotes keys declared
  `required = false` into required values. Managed readiness skips gateway
  routes targeting host processes that the lifecycle entry has not started,
  concurrent `start` ranks remain the process spawn order in headless mode,
  and host-dispatched workspace tasks now run as the declared workspace user
  instead of root-poisoning shared volumes before the dev handoff.
- `effigy doctor` now accepts the supported root `[secrets]` surface and task
  `secrets = "required"` mode instead of reporting them as unsupported keys.
- `deps pin bun` now falls back to read-only package enumeration from a valid
  text `bun.lock` when `bun pm ls --all` fails. The warning-bearing fallback
  understands Bun's JSONC format and nested package keys, while malformed or
  unsafe lock data still refuses with zero writes and Bun link inventory stays
  process-authoritative.
- `deps link bun` mixed-closure refusals now explain that consumer-level Bun
  overrides are the transitive cross-repository mechanism and print a
  paste-ready block covering every matched local-library package. The command
  remains save-less and does not edit `package.json`.
- Docs index exclusions now apply to links collected from the index as well as
  files discovered under its directory. Linked child indexes in excluded
  subtrees are no longer misreported as nonexistent or subjected to the parent
  next-action policy.

## [0.11.0] - 2026-08-11

### Breaking
- `effigy test` is now always the built-in test orchestrator. Legacy
  `[tasks.test]` manifests are rejected with migration guidance; custom and
  polyglot test commands belong under named `[test.suites]` entries. Package
  migration writes package test scripts there. Configured suites now accept
  managed run-step sequences, including task references, and `test --plan`
  resolves those sequences without executing setup, suite, or teardown work.

### Changed
- Auto-detected Cargo test runners now select `--workspace` when the root
  manifest declares `[workspace]`, so `effigy test` covers member-crate tests
  without requiring a custom suite. Explicit runner and suite overrides remain
  the authority for intentionally narrower boards.
- Built-in test plans now distinguish default-board suites from focused
  on-demand suites through `test.suites.<name>.default = false`. Root test
  fanout can omit catalogs with `test.exclude_catalogs` while direct
  `catalog/test` selection remains available. Plans report exclusions and warn
  when nested Cargo targets appear to cover overlapping workspaces.
- Manually dispatched binary release runs now include the selected version tag
  in their GitHub Actions title.

### Fixed
- `effigy deps link` now resolves relative Cargo and Bun library paths from the
  selected consumer repo, including when `--repo` targets it from another
  working directory. Absolute library paths remain unchanged.
- Graph help now matches runtime behavior: data queries self-refresh stale or
  missing indexes, while `graph status` remains the report-only surface.
- `scan validation-gaps` now prepares graph traversal indexes once per scan
  instead of reopening and rebuilding the full affected-query state for every
  hotspot. Its `include_heuristic` option now also governs unresolved-symbol
  matching during nearby-test traversal.
- Cargo workspace release preparation now bumps version requirements on
  coordinated `[workspace.dependencies]` path entries alongside
  `workspace.package.version`. Plans preview the edits, failed preparation
  restores them with the version manifest, and registry, Git, external,
  excluded, or independently versioned packages remain untouched.
- `effigy deps link bun` now treats same-version peer installs across consumer
  and library trees (including Bun `.bun` copies) as shared instead of
  duplicate. Only mismatched peer versions fail verification, status, and
  doctor.
- Mutating `effigy deps` commands now exit non-zero when their operation report
  contains errors or a failed outcome, while preserving the detailed human or
  JSON report. Shell recovery such as `effigy deps link bun ... || recovery`
  now runs as expected. Cargo link failures also include their error list in
  human output.
- `effigy doctor` now warns and skips project health delegation when
  `tasks.health` reaches `qa`, built-in `test`, or a recognizable full-suite
  command. Agent guidance and the Northstar starter now enforce the intended
  cheap `health` → mid-cost `validate` → full `qa` ladder.
- Graph-context scan enrichment now refreshes a stale or missing index before
  reading it. Explicit indexing and watch refreshes also honor the same
  cross-process lock as lazy graph queries instead of allowing unlocked writers.
- The bundled Effigy agent skill now starts code-understanding work with the
  self-refreshing graph query instead of requiring a status and manual reindex
  preflight.

## [0.10.0] - 2026-08-10

### Breaking
- Catalog membership is now explicit. The root catalog is always included;
  child and sibling catalogs must be declared through `[catalog.members]`, a
  structured `member` mount, or a structured `source` mount with
  `catalog = true`. Recursive filesystem discovery, automatic membership from
  legacy/ordinary mounts, `[catalog.discovery]`, discovery caches, and
  `effigy catalog cache clear` have been removed. To migrate, remove
  `[catalog.discovery]` and cache-clear calls, then list every intended child
  or sibling directory under the root `[catalog.members]`; use typed catalog
  mounts only when the same declaration also owns runtime mounting.

### Added
- Catalog manifests can declare explicit handle-to-directory membership through
  `[catalog.members]`. System and workspace mounts now accept structured
  `member` or `source` forms with typed targets, options, and source-only
  catalog membership while preserving legacy mount strings.
- `effigy papercuts` discovers conventional root `PAPERCUTS.md` queues from
  one project or the immediate projects below a collection directory, with
  open-only/default and `--all` human output plus agent-ready
  `effigy.papercuts.v1` JSON. `effigy papercuts add` safely creates or updates
  one project queue with required canonical fields, duplicate-title refusal,
  locking, and atomic replacement.

### Changed
- Removed the repo-wide Clippy allowances for large error variants, excessive
  argument lists, and complex types. The affected APIs now use focused error,
  request, and context types, and the workspace passes Clippy with warnings
  denied.
- Graph data queries (`search`, `node`, `callers`, `callees`, `impact`, `context`,
  `explore`, `affected`, `files`) now refresh a stale or missing index on demand
  instead of returning stale results. A cross-process lock
  (`.effigy/graph/refresh.lock`) guarantees only one process re-indexes at a time;
  concurrent queries wait a short budget and then report the true trust state.
  `graph status` stays report-only, and `graph index` and `graph watch` share the
  same lock so parallel refreshes never race. On git repos whose indexed HEAD
  still matches with a clean working tree, freshness is verified via `git status`
  without a full scan; non-git repos and any git failure fall back to the
  scan-state walk. Correctness-gated scans (`dead-code`, `validation-gaps`,
  `boundary-violations`) refresh through the same gate instead of refusing on a
  stale or missing index, and only refuse when the refresh itself cannot
  complete. `effigy graph status --refresh` provides the same on-demand
  rebuild for the status surface, which stays report-only by default.
  `effigy doctor` gains a `graph.index` check that flags a stale or degraded
  index with the `graph status --refresh` remediation (a missing index is
  self-healing, so it stays silent).
- Effigy's CI and JSON-contract workflows now run for pull requests or explicit
  manual dispatch instead of every push to `main`. Binary publication is also
  explicitly dispatched with an existing annotated tag; the workflow validates
  the tag, version, and checkout identity before building immutable tagged
  source, so a dropped GitHub tag event can be recovered without re-tagging.

## [0.9.1] - 2026-08-06

### Changed
- `release execute --allow-stale` is now documented and reported as an
  age-only acknowledgement. Branch, HEAD, or prepared-file source drift still
  requires re-prepare because the recorded gates belong to the original source
  identity; JSON execute plans now include the same `suggested_actions`
  recovery guidance as resume.
- `release.sync-files` now syncs `Cargo.lock` with `cargo update --workspace` instead of `cargo generate-lockfile`, and refuses to apply if anything other than the workspace members' own versions moved. `generate-lockfile` rebuilt the lockfile from scratch and resolved every dependency to newest-compatible — on signal's `0.1.0` prepare that silently moved ~40 third-party crates including `syn 2 -> 3`, which is why signal removed `sync-files` entirely and then had to carry the lockfile in a separate hand-made commit. A tag whose manifest and lockfile disagree cannot be built with `--locked`, and every `--locked` gate refuses to run between the bump and the sync, so this is what makes a Cargo release consistent by construction.

### Fixed
- Unit tests that load generated container policies or gateway state no longer
  allocate and prune loopback identities in the user's persistent registry.
  The leak could exhaust the 50-address pool and make Effigy's own release
  `test` gate fail nondeterministically under parallel execution.
- `release execute` no longer requires the prepared-state file to appear as a working-tree change. The presence check runs through `git status`, which honours `.gitignore`, so any repository that gitignores `.release-prepared.json` — signal and swallowtail both do, correctly, since it is single-run local state — reported it permanently missing and could never execute at all. It is now tolerated whether tracked or ignored.
- `release prepare` now rolls its mutations back when it reports `Prepared: no`. It applied the version bump and changelog roll before running the gates, so a failing gate left a half-applied release in the working tree with nothing in the output saying the tree had been touched. Paths that cannot be restored are reported as blockers rather than silently left.
- `release resume`, `prepare` and `execute` no longer hang without a terminal. The review menus read from stdin, and `resume` has no `--yes` escape, so running it from a script or non-interactive shell blocked forever with no output. They now render the same read-only summary `--plan` produces.

## [0.9.0] - 2026-08-06

### Added
- `effigy deps` and `effigy deps status [cargo|bun]` expose read-only machine-local Cargo/Bun link state. `effigy deps link cargo <PATH>` plans, atomically applies, and verifies full-closure repo-local Cargo patches. `effigy deps unlink cargo <PATH>` removes only owned state, re-resolves exact committed Git sources, and rejects unrelated lockfile drift without Git restore commands. `effigy deps link bun <PATH>` registers and links the full local package closure through explicit `--no-save` operations, verifies every symlink, diagnoses duplicate peer resolution, and rejects manifest/lock churn. `effigy deps unlink bun <PATH>` removes only exact matching consumer symlinks and unregisters only provably unshared Effigy-owned packages. All operations support exact dry-run plans and versioned JSON reports.
- Release configuration can opt into `initial-tag-current-version` so a repository that already declares its intended first version can prepare that exact tag without a fake prior version. The exception is limited to changelogs with no released versions and refuses an existing matching tag.

### Changed
- Refreshed the Rust and CI dependency graph, including `base64 0.23`, `reqwest 0.13`, current compatible transitive releases, direct OS randomness through `getrandom 0.4` for vault salt and nonce generation, and `actions/checkout` plus `actions/setup-node` v7.
- `effigy deps status` now reports typed warning/error severity, exact evidence, and remediation for Cargo config/lock hygiene, Bun closure and saved-link drift, registration conflicts, and duplicate peer resolution; text and JSON use the same dependency-domain observations.
- `effigy doctor` now surfaces healthy machine-local dependency links as information, repairable Bun link loss as a warning, and closure, config, lock, registration, saved-link, and duplicate-peer failures as errors using the same evidence and remediation as `effigy deps status`.

### Fixed
- Release execution now creates and pushes an annotated Git tag whose message
  exactly equals the rendered tag, instead of flattening release identity into
  a lightweight tag.
- Cargo dependency link/unlink now recognise compatible pre-Effigy patch tables: link adopts them into managed state, unlink can remove them directly, and locked planning observes the committed graph outside repo-local Cargo config without mutating `Cargo.lock`. Mixed tables and mismatched paths remain refused.
- S3 XML responses now resolve through `quick-xml 0.41`, avoiding the CPU and memory denial-of-service vulnerabilities reported as RUSTSEC-2026-0194 and RUSTSEC-2026-0195 while upstream `s3` remains constrained to the vulnerable 0.40 line.
- Managed Bun re-link now repairs a partial local package closure left by `bun install`; the same partial shape remains rejected when no Effigy desired-state record proves ownership.
- Cargo dependency discovery, dry-run, status, and verification now ignore archived reference trees and non-member workspace manifests, keep planning/status metadata locked and read-only, scope post-link inspection to persisted consumer roots, and classify owned `patch.unused` lock entries as active-link state. Nested repositories no longer rewrite unrelated workspace lockfiles while linking or observing local dependencies.
- `effigy secrets doctor` now prompts for the vault passphrase in interactive terminals so it can validate stored values; non-interactive runs still report the vault as locked without blocking.
- `effigy graph affected` now indexes resolved graph adjacency once and evaluates unresolved references once per query, avoiding runaway CPU on large indexes with many changed symbols.
- Linux workspace artifact builds now stream in-container Cargo output while refreshing the managed container binary, instead of buffering the log until the build exits.
- Container runtime failures caused by `no space left on device` now report targeted Colima profile restart and cache-prune remediation instead of only dumping raw compose output.
- Routed container tasks on workspace containers now install the workspace effigy binary before probing container exec capabilities, so a container that has only seen `container up` and routed tasks no longer degrades to running host-rendered commands through raw exec.
- Task-time container activation now repairs workspace volume ownership (cargo/git caches, isolated dirs, workspace home) even when no workspace shell session has run yet, so fresh or recreated named volumes no longer fail with permission errors.
- Invoking a `run_in = "container"` task from a child catalog directory now falls back to the nearest ancestor catalog's `[containers]` registry instead of failing with `no container target is defined`.
- Tasks in child catalogs without their own `[env_schema]` now inherit the nearest ancestor catalog's env schema (resolved against the ancestor's catalog root), so bundle/workspace-level dev env reaches app processes in child catalogs.
- Managed dev-session `shell` and `lifecycle` role processes now receive the resolved catalog env schema (including ancestor-catalog fallback) through the same `env KEY=VALUE` command prefix used for vault secrets, so commands run manually in the dev-session shell tab see the same schema env as task-rendered processes.

## [0.8.17] - 2026-06-17

### Added
- `effigy catalog cache clear` removes the repo-local catalog discovery cache, forcing the next catalog walk to inspect previously pruned large empty subtrees.

### Changed
- Catalog discovery now caches discovered manifest paths and large no-catalog subtrees under `.effigy/cache`, avoiding repeated full-tree walks in repos with large generated data directories.

### Fixed
- Generated asset scans now ignore Effigy's internal `.effigy` state, so catalog cache files do not inflate scan counts or trip generated-assets reports.
- Container project names are normalized before backend calls, so bundle-derived names from mixed-case paths such as `r7-webCore` no longer fail Docker/nerdctl project-name validation.

## [0.8.16] - 2026-06-16

### Fixed
- Port auto-allocation now fails with an explicit registry-exhausted error when no full project range remains, instead of creating a truncated `65535..65535` allocation that later breaks container bootstrap.
- Explicit and implicit container deferrals run from inside a managed container no longer re-resolve host-side external mount paths against the container repo root, so mounts like `host = "../../libraries"` remain host-relative instead of failing under `/var/www/...`.

## [0.8.15] - 2026-06-15

### Added
- Managed Colima profile disk sizing is now configurable via `effigy config set containers.profile_disk_gib <GiB>` and `effigy container profile recreate --disk <GiB>`. Interactive `profile recreate` runs prompt for the disk size when `--disk` is omitted.
- `effigy container profile purge` deletes the managed Colima profile and its runtime data without recreating or restarting it.
- `effigy uninstall` now plans or removes initial Effigy-owned local machine state: user-global config, user-global catalog overrides, and the managed Colima profile.

## [0.8.14] - 2026-06-15

### Fixed
- Bootstrap and catalog discovery now ignore `catalog.alias` values supplied only by bundle defaults. Repos without an explicit project alias use the repo/folder name, so bootstrapping a repo like `git@github.com:acowtancy/acowtancy.git` keeps the `acowtancy` destination instead of renaming it to an inherited `root`.
- Bootstrap's built-in database seed fallback now prepares the default container runtime before importing SQL dumps, so bundle-backed repos without an explicit `bootstrap:db-seed` task do not fail with `container service ... is not running` immediately after root setup.

## [0.8.13] - 2026-06-11

### Fixed
- Workspace/container handoff no longer fails when a TCP alias domain maps to a service name that is not resolvable inside the primary container yet. Effigy now warns and skips that `/etc/hosts` patch instead of aborting `docker compose exec tcp alias hosts`, so optional sidecars like `memcached` do not block container bring-up.

## [0.8.12] - 2026-06-11

### Added
- Supply-chain policy via `cargo-deny` (`deny.toml`): enforces RUSTSEC advisories, an OSI-permissive license allowlist, registry-wildcard bans, and a crates.io-only source rule. Enforced in CI by a `cargo deny check` job and paired with Dependabot weekly cargo + GitHub-Actions update PRs. Run `cargo deny check` locally before changing dependencies.

### Added
- The gateway now verifies route-table integrity before the (possibly elevated) daemon trusts it: the route table is written owner-only (`0o600`) with an Effigy-managed provenance marker, and the daemon's read path refuses a group/other-writable or unmarked/foreign-marked table, keeping its last-known-good in-memory routes instead. `effigy gateway status` reports `route_table_trust` and `effigy doctor` warns when the table is untrusted. (Migration: a `routes.json` written by an older Effigy lacks the marker and will be treated as untrusted until the next route registration re-stamps it — re-run `effigy container up` or re-register routes once after upgrading.)

### Changed
- The repo-wide clippy allows (`result_large_err`, `too_many_arguments`, `type_complexity`) now live in `[workspace.lints.clippy]` instead of CLI `-A` flags, and the 33 redundant per-site `#[allow(clippy::too_many_arguments)]` attributes were removed. A plain `cargo clippy` now matches CI with no extra flags.
- Updated dependencies (regex, s3, reqx, tabled, sha2 0.11, rusqlite 0.40) and pinned the toolchain to Rust 1.96 via `rust-toolchain.toml`. The newer `sha2`/`rusqlite` releases require rustc ≥ 1.95; this raises the project's effective minimum supported Rust to 1.96.

### Fixed
- Container bring-up now warns pre-emptively when the colima-forwarded host SSH-agent socket is stale (a dangling `/run/host-services/ssh-auth.sock` after the host agent socket rotates on a long-running VM), naming the `colima restart <profile>` fix — instead of failing later with the cryptic nerdctl `mkdir /run/host-services/ssh-auth.sock: file exists`.
- `effigy scan dead-code` now refuses a stale graph index (not just an unusable one) and points to `effigy graph index`, instead of reporting false positives from drifted symbol positions and missing edges.
- `SecretValue` now serializes as `[REDACTED]` instead of plaintext. A secret accidentally included in a `Serialize`-derived struct (logs, JSON output, diagnostics) can no longer leak; the encrypted vault payload is the only path that serializes real secret bytes, and it now opts in explicitly.
- The local gateway daemon and the process supervisor no longer cascade a panic across every subsequent request or child-reap when a lock is poisoned by an unrelated thread panic. Poisoned route-table, TLS-cert, and child/process-map locks now recover the inner guard and keep serving instead of aborting.
- `effigy doctor` no longer reports a schema error on this repo's own clean tree. Test-fixture manifests under `tests/` are excluded from ambient catalog discovery via `[catalog.discovery] ignore`, so partial/malformed fixture `effigy.toml` files are no longer treated as live catalogs.
- The manifest schema validator now recognizes the `[catalog.discovery]` table (`enabled`, `ignore`) that catalog discovery already consumes, so configuring it no longer trips `manifest.schema.unsupported_key`.

## [0.8.11] - 2026-06-09

### Fixed
- The release-binaries workflow now pins macOS runners by CPU architecture so Apple Silicon and Intel release builds run their smoke checks on matching GitHub-hosted images.
- Gateway loopback migration now persists repo-scoped identity upgrades back to the registry file instead of only updating the in-memory assignment map.

## [0.8.10] - 2026-06-09

### Fixed
- `effigy container down` now removes derived gateway TCP service-alias routes reliably after container shutdown, and gateway TCP alias registration now rejects conflicting bind tuples while deduplicating identical shared listeners.
- `effigy gateway status` now reports duplicate TCP bind tuples, and `effigy gateway repair [--yes]` can inspect and remove stale conflicting container TCP alias routes already left behind in local gateway state.
- Gateway TCP alias loopback assignment is now scoped by repo path, so separate repos that share the same container `project_name` can coexist without collapsing onto the same `127.1.0.x` bind IP.
- When multiple repos ask a local Effigy checkout to build the shared Linux workspace artifact at the same time, later callers now wait for the in-progress `workspace:linux:artifact` task to finish and reuse its output instead of failing on the task lock.

## [0.8.9] - 2026-06-09

### Fixed
- `effigy container profile resize` now applies managed Colima sizing by stopping and restarting the profile in place, and `container profile status` now points operators at that non-destructive path instead of only the destructive recreate workflow.

## [0.8.8] - 2026-06-07

### Fixed
- `release:linux:rehearse` now streams in-container Linux build output as it
  runs instead of buffering the full build log until the container command
  exits.
- `effigy container cache list --global` now detects legacy opaque `efv-*`
  volumes that contain Rust target directories, so
  `effigy container cache prune --kind rust-target --yes` can clear old
  container build caches instead of relying on orphan volume cleanup.
- The managed default `effigy` Colima profile now targets a 300GiB disk for
  new or recreated profiles, and running-profile warnings include undersized
  disks as well as undersized memory.
- `effigy container profile status` and `effigy container profile recreate`
  now provide an explicit inspect-and-rebuild workflow for applying managed
  Colima profile sizing to existing local profiles.

## [0.8.7] - 2026-06-05

### Fixed
- `effigy scan dead-code` now recognizes Rust public/test/API roots,
  descriptor and dispatch roots, data-shape references, impl/call references,
  serde default helpers, binary entrypoints, nested crate modules, and
  cross-file references more accurately, reducing Effigy's own current
  dead-code findings to zero after removing confirmed dead artifacts.

## [0.8.6] - 2026-06-04

### Changed
- JSON Contracts CI now runs on PRs, pushes to `main`, and manual dispatch only;
  the daily scheduled run has been removed.

### Fixed
- `effigy bootstrap` no longer renames an existing reused default destination
  after reading the root catalog alias, and missing root catalog aliases now
  default to the repository directory name instead of `root`.
- Container policy port allocation now handles near-exhausted host-port ranges
  without overflowing internal `u16` arithmetic.
- Container and data command tests no longer depend on the caller's live
  `~/.effigy` port registry for auto-port allocation.
- Concurrent-runner demo fixtures now use valid shell command fragments, and
  the demo CLI tests wait for terminal-session and handoff readiness instead of
  racing the active-attempt file.

## [0.8.5] - 2026-05-28

### Added
- Rhai scripts now have an adapter-shaped `storage::*` host module, with an
  S3-compatible first provider for object-store status, listing, metadata,
  download, upload, and delete workflows against AWS S3 or compatible
  endpoints such as MinIO.

### Fixed
- `storage::head` now returns S3-compatible user metadata from
  `x-amz-meta-*` headers, and `storage::put` reports the uploaded byte count.

## [0.8.4] - 2026-05-25

### Added
- `effigy rhai surface` now prints the registered Rhai host API surface, with
  `--json` support for agents that need module/function discovery without
  leaving the runtime.
- Rhai scripts now have a first-class `git::*` host module for common local git
  operations such as status, branch inspection, changed-file lookup, switching,
  staging, committing, pulling, and pushing.
- Rhai scripts now have an adapter-shaped `forge::*` host module, with GitHub
  support through the `gh` CLI for provider/status checks and pull request
  view, list, create, and checkout workflows.
- Rhai `git::*` now includes safety and ref-inspection helpers for clean-tree
  assertions, commit existence, merge-base checks, remote URLs, and upstream
  branch lookup.
- Rhai scripts now have `prompt::*` helpers for TTY-only confirmation and
  free-text input in interactive automation.
- Rhai scripts now have `semver::*` helpers for parsing, validating,
  comparing, requirement matching, and bumping semantic versions.

## [0.8.3] - 2026-05-25

### Added
- `effigy scan` now accepts `--graph-context` and exposes graph-readiness
  metadata in JSON and text output when graph context is requested, without
  changing the underlying scan findings yet.
- `effigy scan --graph-context` now enriches `god-files` and
  `attention-markers` findings with optional file-level graph facts when a
  usable graph index exists.
- `effigy scan boundary-violations` now checks configured path-layer rules
  against graph edges and reports disallowed cross-layer dependencies with
  concrete source and target evidence.
- `effigy scan dead-code` now reports likely isolated implementation files and
  unreferenced symbols from concrete graph evidence, with confidence labels,
  reason fields, and path/symbol allowlists for intentional isolation.
- `effigy scan validation-gaps` now reports hotspot owners and changed owners
  without nearby graph-backed test targets, and surfaces likely test files and
  tasks separately when the graph can justify them.

### Changed
- **Effigy agent routing guidance is now job-based:** the bundled skill, repo
  contract, and adoption docs no longer teach `doctor -> tasks -> test --plan`
  as an automatic entry ritual. Agents are now directed to start with the
  surface that matches the work: graph for code understanding, tasks for
  selector inventory, doctor for routing or health ambiguity, and `test --plan`
  only when test execution shape matters.

### Fixed
- **Workspace-local version strings no longer leak install cache keys:** Linux
  workspace handoff now keeps the human-facing `effigy.active-version` file as
  a plain build version and stores the handoff freshness/install identity in a
  separate sidecar, so local workspace containers stop reporting long internal
  strings like `vlocal:...` from `effigy version`.

## [0.8.2] - 2026-05-21

### Fixed
- **Workspace handoff no longer fails early when Colima is stopped:** the
  gateway route readiness probe now treats “runtime not running yet” as
  `not ready` instead of aborting workspace/dev handoff before activation can
  start the container runtime.

## [0.8.1] - 2026-05-20

### Fixed
- **Release glibc guard command:** The GitHub release-binary workflow and Linux
  release rehearsal now use `effigy release check-binary --glibc-floor ...`
  instead of the removed top-level `distribution check-glibc-floor` command.

## [0.8.0] - 2026-05-20

### Breaking
- **Removed `context = "dev"` container targeting:** Manifests can no longer
  mark containers with `context = "dev"`. Default task and `effigy exec`
  container targeting now resolves through `[systems].default` and the selected
  workspace's backing `container`; legacy `context` keys are rejected.
- **Distribution commands moved under release:** The top-level
  `effigy distribution` command has been removed for v0.8.0. Use
  `effigy release validate`, `release check-binary`,
  `release preflight`, `release proof`, and
  `release evidence <validate|summary|closeout>` instead.

### Added
- **Secrets import command:** `effigy secrets import [<PATH>]` now imports
  declared secret keys from a `.env`-style file into the local Effigy vault,
  lowercasing env names to match manifest keys, defaulting to `./.env`, and
  skipping undeclared values without printing secrets.
- **Native code graph surface:** Effigy now ships `graph index`, `status`,
  `search`, `files`, `node`, `callers`, `callees`, `impact`, and bounded
  `context` commands backed by a local `.effigy/graph/graph.db` index. The
  first-party extractors cover Rust, Effigy manifests/TOML, Markdown docs,
  PHP, Python, and JavaScript/TypeScript, and `graph context` returns ranked
  items with reasons, provenance, snippet budgets, and overflow counts for
  agent-friendly repo navigation.
- **Foreground graph watch mode:** `effigy graph watch` now keeps the local
  graph warm with filesystem events, a conservative debounce, and the existing
  incremental index path, including newline-delimited JSON watch events for
  agent consumers that want direct freshness updates without polling.
- **Graph explore command:** `effigy graph explore "<question>"` now returns a
  one-call agent navigation packet with primary owners, excerpts, related
  symbols, index freshness, overflow, and exact-search fallback guidance under
  the `effigy.graph.explore.v1` JSON contract.
- **Graph affected command:** `effigy graph affected` now turns changed-file
  input from args or stdin into a bounded impact packet with affected files,
  likely test files, candidate Effigy test tasks, confidence labels, and
  traversal reasons under the `effigy.graph.affected.v1` JSON contract.
- **Rhai state capture-set helper:** Rhai scripts can now call
  `state::capture_set(options_map)` to drive the existing CLI `state capture-set`
  feature surface with stack, profile set, key, confirmation, and push options.
- **Typed Rhai deploy and distribution helpers:** Rhai now exposes the deploy
  transaction surface (`deploy::plan`, `deploy::apply`, `deploy::status`,
  `deploy::history`, `deploy::redeploy`) and the distribution command family
  (`distribution::validate_metadata`, `distribution::check_glibc_floor`,
  `distribution::preflight`, `distribution::first_publish`,
  `distribution::validate_artifacts`, `distribution::generate_closeout`,
  `distribution::write_summary`) through the same typed CLI-backed command
  contracts and confirmation semantics as the main Effigy surface.
- **Idempotent agentic init:** `effigy init` now provides a cohesive
  human-and-agent setup surface with `--check`, `--apply`, `--repair`, and
  `--json`. It plans or writes a baseline manifest and README when missing, the
  managed `AGENTS.md` contract, project-local `.agents/skills/effigy` skill
  files, and local `.effigy/` ignore policy while preserving existing project
  manifests and READMEs.
- **Interactive TTY init wizard:** plain `effigy init` now enters a bounded
  yes/no setup wizard on a real TTY, starting with baseline repo files and
  agent setup while preserving the existing deterministic non-interactive
  behavior for `--apply`, `--check`, JSON mode, and non-TTY invocation.
- **Checklist-driven init execution:** `effigy init` now exposes
  `--checklist --json` for a machine-readable setup-job inventory and
  `--apply-actions <ID>[,<ID>...]` for explicit non-interactive execution with
  per-action outcomes under the `effigy.init.checklist.v1` and
  `effigy.init.actions.v1` contracts.
- **Container exec-readiness architecture proof task:** Effigy now ships
  `qa:architecture:container-exec-readiness`, a focused regression task that
  pins the status report, runtime drift warning, and runner recovery surfaces
  behind `primary_service_exec_ready`.

### Changed
- **Catalog discovery can now be disabled at the root:** repos can now set
  `[catalog.discovery] enabled = false` to keep ambient catalog discovery
  root-only. In that mode, Effigy skips child catalog walking and mounted
  catalog expansion entirely, which keeps task routing predictable for
  single-app repos that do not need nested catalogs.
- **Container secret runtime files are now an explicit generic opt-in:**
  containers can now declare `[containers.<name>.secrets] delivery =
  "runtime-files"` with a `runtime_dir` and optional deferral sourcing. In
  that mode, Effigy writes `runtime.env` and `runtime.json` inside the running
  primary service instead of using compose env injection. Bundles can then wire
  those files into their own runtime shape without hard-coded Rust knowledge of
  the app stack. Repo `.env` files remain available for non-secret local
  overrides.
- **Vendored repo-local Effigy skills now hide from generic skills-cli
  discovery:** `effigy init` now writes the project-local
  `.agents/skills/effigy/SKILL.md` with `metadata.internal: true`, so the
  repo-authoritative vendored copy stays available to in-repo agents without
  competing with the public `skills/effigy` distribution surface.
- **Graph adoption now has a cross-repo benchmark surface:** Effigy now ships
  `perf:graph-agent-benchmark`, a fixture-backed and skip-safe benchmark that
  records graph command count, fallback search count, timing, first-hit
  correctness, and packet sufficiency across synthetic cases plus optional live
  repo targets. It writes both markdown and JSON output under
  `.effigy/perf/graph-agent-benchmark/` so closeout and follow-up work can use
  repo-owned evidence instead of ad hoc thread notes.
- **Graph guidance is sharper about when to use graph versus `rg`:** the
  project-local and distributed Effigy skills, plus the active adoption guide,
  now steer agents toward implementation-shaped graph questions, explicit
  trust-state checks, and portable query examples while keeping exact-token
  lookup and final pre-edit proof on the `rg` path.
- **Graph freshness now exposes a compact trust signal across repos:** `effigy
  graph status` and graph query JSON payloads now include a compact
  freshness/trust state with a summary, usability flag, and stale/failed path
  counts, so agents can distinguish `missing-index`, `refresh-recommended`,
  `degraded`, and `ready` without inferring trust from large path lists. The
  detailed stale/new/changed/deleted diagnostics remain available for operator
  follow-up.
- **Graph behavior-shaped queries are less phrasing-sensitive:** request
  ranking now drops repo-name tokens, adds light singular/plural normalization,
  and expands generic behavior vocabulary for prompt, shutdown, exit,
  validation, redirect, migration, cache, and index terms, so natural
  implementation questions land closer to the owner file without hard-coded
  repo-specific boosts.
- **Graph explore packets now surface edit and test targets:** `effigy graph
  explore --json` now includes bounded `edit_targets`, `likely_test_files`,
  and `likely_test_tasks` projections so agents can move from navigation into
  editing and validation with less manual inference. The packet keeps confidence
  labels explicit and still treats likely tests as bounded candidates rather
  than exhaustive proof.
- **Graph context ranking is now role-aware:** implementation-oriented context
  requests prefer implementation files over tests/docs, test and docs requests
  still promote those surfaces, and repeated same-file symbol matches are capped
  so broad terms do not drown out better owner files.
- **Graph explore ranking is now closer to agent navigation intent:** ranked
  owners now use source-body evidence, distinct request-token coverage,
  stronger stop-word filtering, and Effigy-domain query synonyms so task-shaped
  questions are less likely to land on docs, comments, or generic parser files
  before the implementation owner.
- **Graph ranking now uses indexed source evidence:** file-body token evidence
  is now stored in the local SQLite FTS graph index and reused during ranking,
  so `graph context` and `graph explore` no longer need broad candidate-file
  reads just to decide which owners matter.
- **Graph explore now walks bounded topology around primary owners:** one-hop
  traversal can now add call/import/doc neighbors from resolved edges and from
  bounded unresolved Rust/JS targets, so the explore packet can surface related
  files with explicit traversal reasons instead of only ranked owners.
- **Graph now understands first route and entrypoint facts:** the code graph
  now emits bootstrap task selectors from Effigy manifests, Python HTTP route
  symbols from FastAPI/Flask-style decorators, exact `entrypoint-task` and
  `route-handler` edges where resolution is reliable, and route-shaped queries
  now preserve literal path tokens such as `/users`.
- **Graph explore packets now label section completeness:** excerpt payloads now
  include `section_kind` and `completeness`, same-path excerpts are deduplicated,
  and supported Python/Markdown sections expand to fuller local blocks so
  agents can trust when a packet is complete versus when a file still needs to
  be opened.
- **Graph storage now upgrades more predictably:** the local graph DB now uses
  storage schema `2`, backfills indexed source-search rows when opening older
  graph databases that predate file-body FTS evidence, rejects newer unknown
  storage schemas instead of guessing, and opens SQLite with a steadier local
  read/write posture for watch-mode and query overlap.
- **Graph search and context output are more actionable:** graph search now
  includes snippets for file and symbol matches, and file-level context items
  prefer snippets near matched symbol evidence instead of always starting at the
  top of the file.
- **Init now routes follow-up setup through a shared adapter inventory:** the
  TTY init wizard now builds a repo-context inventory for task migration,
  health checks, graph setup, bundle/secrets/runtime follow-up, validation,
  and read-only advanced surfaces, and only recommends commands that actually
  exist while keeping release/deploy/state/distribution mutation out of init.
- **TTY init now executes runnable setup jobs:** when plain `effigy init` runs
  on a real TTY, it now continues past satisfied baseline setup and asks yes/no
  questions for runnable setup jobs such as task migration, graph status/index,
  bundle inspection, and secrets inspection instead of only listing those
  commands as follow-up text. Health checks such as `doctor`, `tasks`, and
  `test --plan` remain end-of-wizard next-step guidance.
- **Interactive workspace and container shell exits now ask before shutdown:**
  leaving `effigy workspace`, `effigy dev`, and direct `effigy container <NAME>
  shell` sessions now prompts whether to bring the runtime down, with Enter
  accepting the default `yes`, instead of tying shell-exit cleanup to whether
  the runtime was session-owned or adopted.
- **Container shell perf matrix now records runtime readiness too:** the
  `perf:container-shell-matrix` task now captures each target repo's
  `container status` output and calls out `primary_service_exec_ready` beside
  the shell timing report, so decodelabs, underlay, and other workspace-style
  stacks can be compared on both latency and actual exec readiness.
- **Container shell perf matrix now covers decodelabs library and app fixtures
  plus underlay:** the maintained live matrix now exercises a decodelabs
  library archetype, a decodelabs site, and the underlay workspace reference

### Fixed
- **Runtime-files container secret delivery now writes through exec:** the
  generic `secrets.delivery = "runtime-files"` path now streams `runtime.env`
  and `runtime.json` into the running primary service over `exec` instead of
  relying on backend `cp` behavior against runtime-mounted paths like tmpfs.
- **Ambient task discovery now respects nested Effigy roots:** `effigy tasks`
  and other catalog discovery surfaces no longer walk into nested child
  projects whose local `effigy.toml` declares `[manifest].root = true`, so
  repo-root task listings do not leak example or fixture catalogs from
  self-contained subprojects.
  so shell-path changes are checked across more than one container shape.
- **Container shell perf matrix now emits a compact JSON summary:** alongside
  the markdown reports, `perf:container-shell-matrix` now writes
  `.effigy/perf/container-shell-matrix/summary.json` with per-target readiness
  and timing fields so regressions can be compared without scraping text.
- **Effigy's own task catalog is leaner:** the repo-local
  `config/tasks.toml` now groups related tasks, removes stale one-off aliases,
  and inlines private implementation steps so `effigy tasks` is easier to scan
  without changing the main QA, release, bootstrap, or container proof
  workflows.

### Fixed
- **PHP workspace catalogs now pin pnpm 11 to the dedicated store volume:**
  the `php-fpm` generated-compose surface now exports
  `pnpm_config_store_dir` as well as the older npm-compatible store env, so
  modern pnpm releases stop creating repo-local `.pnpm-store` directories in
  bind-mounted project roots. The shipped PHP workspace image also now keeps
  Corepack's cache tree writable for the `dev` user, so `pnpm` can actually
  run inside those containers instead of failing on a root-owned
  `/home/dev/.cache`.
- **Workspace container handoff no longer runs full Linux release rehearsal:**
  when Effigy needs a Linux binary for `workspace`, `dev`, or `container shell`
  handoff into a workspace container, it now runs a dedicated artifact-build
  path instead of invoking `release:linux:rehearse`, so normal container access
  avoids release smoke checks and GLIBC validation noise. The shared
  `linux-release` builder now also keeps Cargo registry and git caches on named
  volumes so cold-path rebuilds do not redownload dependencies every time the
  container is recreated. Repeated handoffs now also skip the workspace
  container copy/install step when the target already has the same install
  identity, so unchanged local builds now bypass both the architecture probe
  and the copy/install path on steady-state entry. Workspace home permission
  prep now fixes targeted subtrees instead of recursively chowning the whole
  home directory on every entry. Direct `container shell --command` handoff now
  also reuses the runner's already-resolved container session instead of
  resolving and validating the same shell session twice, and Colima-backed
  direct exec now reuses the resolved running service container name across the
  process so the same shell handoff stops re-running identical `ps` lookups
  before every internal `exec`. Command-mode shell handoff now also tries the
  configured workspace user on the real exec path first and only falls back to
  root if the runtime reports that the user is missing, so the steady-state
  path no longer pays a separate `id -u <workspace_user>` probe exec.
- **Container status now reports primary-service exec readiness:** `effigy
  container status` now distinguishes “runtime backend is up” from “the
  primary service can actually exec in its working dir” through a
  `primary_service_exec_ready` field and warning output, so drifted workspace
  stacks stop looking healthy when the service runtime is unusable.
- **Container-local deferral avoids host runtime probes:** `effigy defer` now
  treats Effigy workspace containers as local execution contexts even when
  containerd/cgroup-v2 does not expose `/.dockerenv`, `/run/.containerenv`, or
  useful cgroup names, so external bundle deferrals do not stall while trying
  to launch host runtime tools from inside the container.
- **Workspace containers trust materialized git bundles on normal loads:**
  cached git-backed bundles no longer run remote freshness probes during
  ordinary manifest loading inside Effigy workspace containers, preventing
  slow repeated SSH timeouts for commands such as `effigy tasks` and
  `effigy defer`.
- **Ambient catalog discovery can be scoped per repo:** root manifests can now
  declare `[catalog.discovery].ignore` to keep task-catalog discovery out of
  repo-specific generated trees such as media exports or state snapshots
  without growing Effigy's hard-coded internal skip list.
- **Workspace shell tool baseline is now explicit across workspace catalogs:**
  the `node` catalog now builds through a real workspace Dockerfile instead of
  using a bare Alpine image, and the workspace-flavored catalogs now ship a
  shared baseline of shell and agent tools including `bash`, `git`, `jq`,
  `ripgrep`, `fd`, `less`, `curl`, and `wget` so bundles and repos can rely on
  `rg`-style tooling being present in workspace containers.

## [0.7.1] - 2026-05-15

### Fixed
- **External PHP bundle nginx ownership restored:** generated compose now lets
  container service config paths resolve under `{{ bundle.root }}` for
  materialized external bundles, nginx mirrors sibling php-fpm isolated dirs
  like `vendor` and `node_modules` read-only into web services, shared named
  volume identity stays stable across sibling service rewrite/compaction, and
  bundled nginx PHP configs now pass `SERVER_PROTOCOL` through to php-fpm so
  Decodelabs-style external bundles work again without core-owned provider
  variants.

## [0.7.0] - 2026-05-14

### Breaking
- **Maintainer dev wrapper removed:** the repo no longer ships `scripts/effigy-dev`
  or links `~/.local/bin/effigy-dev`. Current-checkout validation should use
  `cargo run --bin effigy -- ...`, while `effigy ...` remains the installed or
  locally linked binary path.
- **No-op secrets session commands removed:** `effigy secrets unlock` and
  `effigy secrets lock` are gone. Effigy does not keep a cross-command unlock
  session, so these commands only added misleading ceremony around the vault
  flow.

### Added
- **Manifest minimum Effigy version gate:** any manifest fragment can now set
  `[manifest].minimum_effigy_version = "X.Y.Z"` so older Effigy binaries fail
  early, including when the requirement comes from an included partial
  manifest.
- **Vault-backed task secret injection:** declared `[secrets.keys.*]` entries
  with `targets = ["tasks"]` are now loaded from the local Effigy vault and
  injected into referenced task process environments, with missing required
  values blocking before spawn only when the selected shell task actually
  references that secret env name, and captured JSON output redacted.
- **Invocation-local vault passphrase reuse** is now generic across the
  `secrets` command family, task/container secret resolution, and Rhai secret
  helpers, so one top-level Effigy run reuses the first entered passphrase
  instead of prompting again at each secret-aware sub-step.
- **Local vault generator hook:** `[secrets.vault].generate` can now point at
  an inline task such as a host-side Rhai script. `effigy secrets init` and
  `secrets = "required"` task startup use that hook to create or fill the
  built-in local vault before launch instead of only failing on a missing or
  incomplete vault.
- **Scoped Rhai secret API:** Rhai scripts can now call `secrets::get(name)`,
  `secrets::has(name)`, `secrets::set(name, value)`, and
  `secrets::set_many(map)` for declared `targets = ["rhai"]` vault secrets,
  with undeclared or wrong-target access rejected and known values redacted
  from Rhai errors and host output maps.
- **Structured Rhai data helpers:** Rhai scripts can now write and read JSON
  and TOML files directly through `json::write_file`, `json::read_file`,
  `json::stringify_compact`, `toml::write_file`, and `toml::read_file`, and
  can extract regex groups through `regex::captures(...)`.
- **YAML Rhai helpers:** Rhai scripts can now parse, stringify, read, and
  write YAML through `yaml::parse`, `yaml::stringify`, `yaml::read_file`, and
  `yaml::write_file`, giving provider packages enough structured file support
  to own deployment exports outside Effigy core.
- **Rhai URL and DSN helpers:** Rhai scripts can now parse generic URLs with
  `url::parse(...)` and MySQL DSNs with `url::parse_mysql_dsn(...)` instead of
  hand-rolling regex extraction for host, port, database, and query params.
  The same surface now includes `url::query_get(...)` plus
  `url::parse_pg_dsn(...)` for Postgres DSNs.
- **Secret-scoped deployment and state hooks:** internal Rhai execution can now
  opt into `deploy`, `state`, and `artifacts` secret targets. Deploy provider
  packages run with `deploy` secret access, and state apply hook tasks receive
  declared `state` secrets through process environment injection.
- **Provider-package deployment exports:** `effigy deploy export <PROVIDER>`
  now dispatches to the configured `[deploy.providers.<provider>]` package
  export capability instead of a fixed built-in provider list, and
  `deploy::emit(...)` can target any configured provider id.
- **Container startup secret injection:** `effigy container up` now resolves
  declared `targets = ["containers"]` vault secrets before startup, blocks
  missing required values before compose mutation, and passes resolved values
  through the compose process environment instead of writing repo-root
  plaintext files.
- **Directory artifact capture:** `effigy artifact capture` and staging now
  accept local directories as artifact payloads, preserving relative file paths
  for object-store/media-library bundles and OCI push inputs.
- **State capture sets:** `effigy state capture-set <STACK> <PROFILE>...` can
  run multiple named capture profiles with one shared key, reducing app-local
  orchestration glue for DB/media legacy snapshot exports.
- **State apply layer skipping:** `effigy state apply <STACK> --skip-layer
  <KEY>` can now leave named layers as `skipped` in the apply report, letting
  wrapper workflows pre-run prerequisite layers without duplicating work.
- **Rhai state apply context helpers:** state apply hooks can now call
  `state::apply_context()` and `state::apply_context_path()` to consume the
  structured layer handoff without reading `EFFIGY_STATE_APPLY_CONTEXT`
  manually.
- **Rhai path parent helper:** Rhai scripts can now call `path::parent(...)`
  instead of carrying app-local dirname helpers.
- **Compact task `run_in`:** shorthand task objects under `[tasks]` can now set
  task-level execution context directly, for example
  `{ rhai = "scripts/capture.rhai", run_in = "host" }`, instead of wrapping the
  step in `{ run = { ... }, run_in = "host" }`.
- **Compact state inline tasks:** state capture `task` definitions and state
  layer `hook` definitions can now use the same compact single-step inline task
  shape with `run_in`.
- **Compact bootstrap inline tasks:** root `[bootstrap].run` and child
  `bootstrap.children[].run` definitions can now use compact single-step inline
  task syntax with `run_in`.

### Changed
- **Rhai task steps** in fully in-process sequences now execute directly inside
  the runner during normal task execution, and managed-process setup sequences
  do the same when they can stay on the local route and every setup step is
  in-process-capable, instead of shelling out through a nested internal script
  command path. Container-routed managed setup keeps the routed fallback so
  container-local script behavior does not drift.
- **Managed setup execution** no longer glues named-container setup onto
  `process.run`; Effigy now executes those setup sequences through a dedicated
  routed prelaunch step before the managed process starts.
- **Remote Rhai setup invocations** now render through the internal
  `script run --file ...` surface instead of the older raw hidden Rhai
  pseudo-command.
- **Manifest version floors** now treat repo-local `+local` development builds
  as ahead of tagged releases, so local feature work is not blocked by
  unreleased `minimum_effigy_version` bumps.
- **State apply hooks** now run during `effigy state apply --yes` after a
  layer is successfully executed, staged, or imported. Apply reports now carry
  hook status/output/error plus a structured
  `EFFIGY_STATE_APPLY_CONTEXT` handoff file for repo-owned finalize work.
- **Container data seed** now prepares the selected container runtime before
  import execution, so host-run seed commands can stage local file paths
  without requiring a manual `effigy container up` first.
- **State capture profile tasks** can now be declared inline with normal task
  run syntax, such as `task = [{ rhai = "capture.rhai" }]`, instead of forcing
  a named `[tasks.*]` indirection.
- **State apply hooks** in composed manifests can now be declared inline with
  normal task run syntax, such as `hook = [{ rhai = "apply-media.rhai" }]`,
  while standalone state manifests keep selector-string hooks.
- **Single-step task refs** can now use `run = { task = "..." }` without a
  one-element array wrapper, and the Decodelabs bundle now uses that native
  shape for its `release` deferral wrapper. Shorthand task definitions under
  `[tasks]` now accept the same single-object form.
- **Built-in DB seed fallback** now removes its staged seed copies and
  metadata from `.effigy/local/db-seeds/` after a successful import instead of
  leaving consumed hidden files behind.
- **Decodelabs bundle seeding** now relies on Effigy's built-in
  `container data seed` and bootstrap DB-seed fallback instead of shipping a
  custom `bootstrap:db-seed` override and helper script.
- **Git-backed bundle sources** now reuse a short shared remote-check freshness
  window during manifest load, so repeated runs across many repos stop paying
  for a fresh `git ls-remote` probe on every invocation while still picking up
  remote bundle updates automatically and letting `effigy bundle sync` force a
  refresh immediately.
- **Repo-local JSON contract artifact capture** now runs through a native Rhai
  task helper instead of bash-plus-Python glue, and the old
  `scripts/lib/check-json-contracts/*` shell library is gone.
- **Runtime/container drift guarding** now runs through a native Rhai script
  with in-process file search and regex filtering instead of the old shell
  `rg`/`awk` guard wrapper.
- **Linux GLIBC floor validation** now runs through the native
  `release check-binary` command in release workflow/test surfaces,
  and the old `scripts/check-linux-glibc-floor.sh` wrapper is gone.

### Fixed
- **Bundle manifest version floors:** remote and path bundle defaults now
  accept and validate `[manifest].minimum_effigy_version` instead of rejecting
  the field as an unknown bundle manifest key during defaults composition.
- **Leading global CLI flags** now work consistently across built-ins and task
  selectors: top-level `--repo <PATH>` and `--json` apply before built-in
  commands like `doctor`, `tasks`, and deferred built-ins like `test`, while
  task-only globals `--verbose-root` and `--env-schema <PATH>` now work before
  the selector instead of only after it.
- **Linux rehearsal version floors** now carry the invoking binary's active
  version into the container-built Linux binary, so repo-local `+local`
  development builds still satisfy `[manifest].minimum_effigy_version` during
  in-container smoke checks.
- **Rhai state capture context paths** now resolve relative
  `EFFIGY_STATE_CAPTURE_CONTEXT` values against the task runtime CWD, so
  `state::capture_context()` works reliably with `--repo` execution.
- **State capture task source paths** are now passed to repo tasks as absolute
  paths when the manifest source is relative, preventing capture scripts from
  writing into the caller's current directory.
- **Rhai container exec cwd mapping** now translates explicit repo-host `cwd`
  paths into the matching in-container working directory before `docker
  compose exec -w ...`, while still preserving true container-native absolute
  paths.
- **Database seed/dump service resolution** now uses one shared resolver and
  treats `catalog = "mysql"` consistently with `mariadb` as a MariaDB/MySQL
  service.
- **Builtin task refs** now resolve against the full shared root-command
  catalog inside `task = "..."` run steps, fixing missing builtins like
  `defer` and `docs` in wrapper-task/task-ref paths.
- **Managed task secret injection** now reaches managed child processes when a
  task sets `secrets = "required"`, so container-backed `dev`/TUI tasks can
  pass declared task-target auth/runtime env values into their API/front/jobs
  processes instead of only unlocking the vault for lifecycle/container
  startup.
- **Vault passphrase reuse within one Effigy invocation** now covers container
  startup, managed task secret injection, and nested internal Linux workspace
  rehearsal calls, so `effigy dev` does not need to prompt again just because
  workspace handoff prepares a Linux Effigy artifact or task/container secret
  resolution hits a second internal path.

## [0.6.1] - 2026-05-12

### Fixed
- **Git-tag installs with external submodules** now use absolute
  `ssh://git@github.com/...` URLs in `.gitmodules`, so `cargo install` from
  Effigy git tags can initialize external bundle, provider, and setup
  submodules instead of failing on scp-style `git@github.com:...` URLs.

## [0.6.0] - 2026-05-12

### Breaking
- **Built-in shipped bundle catalog removed:** `effigy bundle` now supports only
  active-source `inspect` and `sync`, `[bundle].base` must use typed
  `path|git|oci` sources, legacy string `base = "name"` and `[bundle].name`
  are removed, and first-party starter/config/help surfaces now assume
  self-owned or remote bundle repos instead of compiled-in bundle presets.
- **Helper-style root built-ins** have been tightened into clearer nested
  homes: use **`effigy tasks migrate`**, **`effigy tasks unlock`**,
  **`effigy tasks cache`**, and **`effigy config completion`** instead of the
  old root forms. The legacy **`effigy catalogs`** alias is gone; use
  **`effigy tasks`** for catalog and task discovery.
- **Container crate sprawl** has been collapsed into **`effigy-containers`**:
  the old **`effigy-container-manager`** and **`effigy-container-ops`** crates
  are gone, and backend selection plus typed container operation planning now
  live in one canonical container-domain crate.
- **Bundle base config** no longer accepts **`[bundle].base_path`**. Local
  bundle directories must now use **`base = { type = "path", dir = "..." }`**,
  and the `[bundle].base` surface is widened for later git/OCI source forms.
- **Docs check commands** are now consolidated under **`effigy docs check
  <KIND>`**. Old flat forms such as **`docs check-links`** and
  **`docs check-paths`** are removed and fail with migration guidance.

### Added
- Added `[manifest].root = true` so nested Effigy manifests can opt out of
  parent workspace root promotion.
- Added table-form `[deploy.<env>.provider]` config for external
  deploy-provider packages, with `adapter` selecting the package.
- Added an HTTPS `s3.<host>` route and MinIO bucket/CORS bootstrap helper to
  the Underlay starter bundle, with generated S3-style local blob environment
  values for API workspaces.
- Added state-stack parser support for `role = "media-library"` and
  `artifact_kind = "object-store"` so media/object-store bundles can be modeled
  as first-class state layers before generic object-store apply lands.
- **Git bundle sources:** `[bundle].base = { type = "git", ... }` now resolves
  local or remote git-backed bundle sources into the shared Effigy bundle cache
  and records a commit-sha version hint on the materialized bundle root.
- **OCI bundle sources:** `[bundle].base = { type = "oci", ... }` now resolves
  registry-backed bundle sources through the shared artifact/ORAS transport,
  materializes them into the shared Effigy bundle cache, records digest-backed
  version hints, and marks cached bundle roots stale when the remote digest
  drifts.
- **`effigy bundle sync`:** the bundle surface now adds an explicit repo-local
  refresh command for git and OCI bundle sources, reports whether the cached
  bundle root changed, and returns `effigy.bundle.sync.v1` in JSON mode.
- **`effigy bundle inspect`:** bare `effigy bundle inspect` now reports the
  active repo bundle source, including source type, local path, version hint,
  stale state, and manifest path.
- **Decodelabs bundle git hosting:** the `decodelabs` bundle (and
  `decodelabs-library`) now works when loaded from a git bundle source. The
  `host_dir_name` derivation and `zest_port` validation that were previously
  shipped-only now run for all bundle source types, and the PHP extensions list
  is baked into the template so no shipped-only placeholder replacement is
  required.
- **Task status read surface:** `effigy tasks status <selector>` now resolves
  one task selector through normal routing and reports live-or-last-known task
  status in text or JSON using the persisted active/latest task-status record
  model, and `effigy tasks status --all` now inventories the current repo plus
  descendants, including declared unknown rows and stale no-longer-declared
  rows.
- **Deployment transaction system:** `effigy deploy` now has
  `plan/apply/status/history/redeploy` surfaces for provider-neutral
  UAT/production deployment transactions across code refs, state stacks, OCI
  artifact policy, release evidence, provider reports, hooks, health checks,
  durable report history, and evidence-backed redeploy. Railway and Render are
  supported through the shared deployment transaction report boundary, while
  provider setup creation, secret creation, release execution, and
  database/media rollback remain out of scope.
- **Render deployment transaction planning:** Render provider configs now get
  explicit transaction preflight checks for adapter boundary, required variable
  names, and domains, and unknown deploy providers block at plan time.
- **Deploy provider packages:** `[deploy.providers.<name>]` can now resolve
  path and git provider packages with `provider.toml` descriptors during
  deploy planning, validate declared Rhai capability scripts, and block unsafe
  provider package policies before any live provider mutation is attempted.
  Provider package `preflight.rhai` scripts now run during `deploy plan` through
  `deploy::provider_context()` and `deploy::provider_report(...)`, and their
  reported checks, warnings, files, and blockers are merged into provider
  preflight output. `deploy apply` and `deploy status` now dispatch to provider
  package `apply.rhai` and `status.rhai`, and deploy environments without a
  configured provider package block instead of falling back to built-in
  Railway/Render stubs.
- **External package workspace:** Effigy-adjacent action, provider, and bundle
  repos now live under `external/` as Git submodules, and repo discovery skips
  `external/` so provider/bundle manifests do not become ambient task catalogs.
- **State stack planning foundation:** `effigy state plan [<STACK>]` now
  validates `effigy.state-stack.v1` manifests and reports ordered lineage in
  text or JSON without executing app hooks. When no standalone manifest is
  supplied, it reads `[state]` from the composed Effigy manifest and supports
  positional stack selection, `state.default`, and `--stack <NAME>`.
  `--write-report` persists the plan to
  `.effigy/reports/state/<stack>/plan.json`. `effigy state apply` now adds a
  guarded apply surface that executes `apply_mode = "task"` layers and stages
  `apply_mode = "artifact"` layers only when `--yes` is supplied. SQL layers can
  now declare `target = "<data-target>"` and import through the existing
  database seed/import path after target preflight. `effigy state capture` now
  emits plan-only `effigy.state-stack.capture.v1` reports for future capture
  layers and can stage an already-produced local payload with
  `--yes --source <PATH> --ref oci://...`; adding `--push` explicitly publishes
  the staged capture artifact and reports the digest. `--task <TASK>` now runs
  one repo-owned capture task before staging and records task output or failure,
  while built-in app payload semantics remain unsupported. `effigy state history`
  now provides a read-only JSON/text lookup over existing state report files.
  Plan, apply, and capture reports now write latest pointers and timestamped
  history entries; the legacy `plan.json` write is preserved for plan reports.
  Capture tasks now receive a versioned JSON context file through
  `EFFIGY_STATE_CAPTURE_CONTEXT` and report it as `tasks[].context_path`.
  Named capture profiles under `[state.<stack>.captures.<profile>]` let
  operators run concise captures such as `effigy state capture uat new-content`
  while preserving flag overrides for one-off captures.
  Rhai tasks can now use the `state` module to read capture context through
  `state::capture_context()`, `state::capture_context_path()`,
  `state::capture_source()`, and `state::capture_destination_ref()` without
  reaching directly into environment variables.
  Task env overrides now propagate through routed workspace-container handoff,
  so state capture context reaches app-owned tasks that execute inside the
  workspace container.
- **Rhai typed surface closeout:** `.rhai` scripts now expose typed helpers for
  state orchestration (`state::plan`, `state::apply`, `state::capture`,
  `state::history`), artifacts (`artifact::inspect`, `artifact::stage`,
  `artifact::capture`), container cleanup and logical DB flows
  (`container::cache_*`, `container::volume_*`, `container::data_dump`,
  `container::data_seed`, `container::data_pull_production`), and user-global
  config mutation (`config::user_path`, `config::user_get`,
  `config::user_set`, `config::user_unset`) so first-party scripts no longer
  need `effigy::run_json(...)` escape hatches for those shipped operator
  surfaces.
- **Rhai catalog context:** `.rhai` steps now expose `catalog_root` and
  `invocation_cwd`, and file imports resolve from the selected catalog root so
  cross-catalog routed tasks can import their own local Rhai modules.
- **Rhai shell-replacement helpers:** `.rhai` scripts now expose
  `fs::make_temp_file`, `fs::list_recursive`, `fs::env_file_map`,
  `str::parse_int`, and `http::capture(...)` so repo automation can replace
  common `mktemp`, `find`, dotenv-map, integer parsing, and `curl -o/-w`
  shell script patterns.
- **Interactive completion setup:** `effigy config completion` now supports
  `--install` and `--export`, prompts for shell and action on a real TTY when
  omitted, installs user-local completion files for bash/zsh/fish, wires
  bash/zsh startup automatically when `--install` is selected, and upgrades the
  JSON surface to `effigy.completion.v2`.

### Changed
- **Repo-local bundle and changelog commands** now accept `--repo <PATH>` on
  the bounded surfaces from `g04.024`: `bundle inspect|sync` and
  `changelog validate|format|analyze|extract`. Relative changelog file paths
  and active bundle-source resolution now anchor to the selected repo root
  when `--repo` is supplied.
- **Documentation:** quick-start, command matrix, glossary, docs front door,
  and crate-level rustdoc now spell out task-runtime prefix flags
  (`--repo`, `--verbose-root`, `--env-schema`), JSON placement, scan deep-help,
  and which built-ins reject the prefix flags on the built-in invocation.
- **`deploy model` bundle source handling** now derives the active bundle name
  from the materialized bundle descriptor for path, git, and OCI bundle
  sources, so deployment planning works with remote bundle-backed repos.
- **Bundle cache location** moved from `~/.effigy/cache/bundles/` to
  `<project>/.effigy/cache/bundles/` so cached bundles are available inside
  workspace containers that mount the project root.

### Fixed
- **Submodule install verification** now uses absolute `ssh://git@github.com/...`
  URLs in `.gitmodules`, so `cargo install` from Effigy git tags can
  initialize external bundle/provider/setup submodules during release
  verification instead of failing on scp-style `git@github.com:...` URLs.
- **Global `--json` on `config completion`** now preserves the nested
  `completion` subcommand position, so commands like
  `effigy --json config completion bash --export` and
  `effigy --json config completion candidates --prefix ...` route through the
  completion built-in instead of falling back to plain `config` argument
  validation.
- **Nested Effigy repos without Cargo/npm workspace markers** now promote to a
  parent `effigy.toml` root during repo resolution, so sibling catalog
  discovery and relative task prefixes keep working inside repos that use
  parent/child Effigy manifests without an extra package-manager workspace.
- **Standalone nested Effigy repos** no longer get incorrectly promoted back
  to a parent `effigy.toml` root just because they live under another Effigy
  repo, so `--repo child` and in-repo commands keep using the child repo's
  own docs policy, tasks, and manifest authority unless the child manifest is
  explicitly acting as a catalog/workspace child.
- **Git bundle refresh visibility** now prints a short `[bundle] ...` status
  line on real TTY runs when Effigy clones, refreshes, or updates a git-backed
  bundle cache during manifest load, so operators can see when a newer bundle
  revision is being pulled.
- **Git bundle loads** now refresh stale cached clones during manifest load
  when the remote ref has advanced, so repos do not get stranded on outdated
  bundle templates until someone runs `effigy bundle sync` by hand.
- **Git bundle stale detection** now compares the cached local `HEAD` to
  `git ls-remote` for the configured ref, so `bundle inspect` correctly reports
  when a git-backed bundle source has drifted, and `bundle sync` no longer
  unconditionally fetches on every manifest load.
- **Bundle-owned route labels** now render through a generic template helper
  and generic optional-string input normalization, so external bundle repos can
  add or rename route labels like Underlay `routes.s3` without adding new
  Rust-side `*_route_domain` wiring inside Effigy.
- **Colima/containerd runtime row recovery** now repairs transient
  `error retrieving current runtime: empty value` state-loss failures on the
  runtime `ps` path used by gateway registration and container discovery, so
  detached bring-up and managed handoff no longer fail after the runtime has
  already been started.
- **State capture standalone manifest parsing** now treats a positional
  `*.toml` argument the same way across `state plan`, `state apply`, and
  `state capture`, so JSON contract and operator flows like
  `effigy state capture path/to/state-stack.toml ...` no longer misroute the
  manifest path into the stack selector. Ambiguous manifest-stack errors also
  again point users at `--stack <NAME>`.
- **Scoped runtime backend persistence** now stores container backend overrides
  per container policy instead of one repo-wide backend value, so helper
  containers like Effigy's `linux-release` rehearsal container no longer drift
  onto stale Docker metadata from unrelated repo-local runtime sessions.

## [0.5.0] - 2026-05-08

### Breaking
- **Container machine-scope flags** now use **`--global`** instead of
  **`--all`** on container status, stats, down, cache, and volume surfaces.
- **Volume cleanup semantics** are now split by scope:
  repo inventory/prune uses **`--dormant`**, while machine-wide ownerless
  cleanup uses **`--global --orphans`**.

### Added
- **First-class Docker/Desktop backend control:** `effigy config` now manages
  machine-local container defaults with **`config path|get|set|unset`**,
  `~/.effigy/config.toml` accepts `[containers] backend/profile`, and
  **`effigy bootstrap --backend containerd|docker`** adds a one-shot override
  with real-TTY backend prompting when both Docker and Colima are available.
- **Container cleanup surfaces:** **`effigy container cache list/prune`**
  inventories and removes purge-safe build caches such as Rust **`target`**,
  **`node_modules`**, **`pnpm-store`**, and shared Cargo caches, while
  **`effigy container volume list/prune`** adds repo-scoped **`--dormant`**
  cleanup for superseded named volumes and machine-scoped
  **`--global --orphans`** cleanup for ownerless ones.
- **`effigy container data dump --push`** publishes explicit **`oci://`** dump
  destinations after the local SQL dump is staged, using the artifact capture
  push path and returning the pushed digest in JSON reports.
- **Logical database targets:** optional **`[data.targets.<name>]`** entries let
  bootstrap DB seed, **`effigy container data seed`**, and
  **`effigy container data dump`** address sidecar databases without overloading
  **`[bundle].databases`**.

### Changed
- **Container backend selection** is now stable across Docker Desktop and
  Colima: repo-bound operations keep their declared runtime, repo-local runtime
  choices persist after bootstrap, unscoped runtime/cache flows honor the new
  machine preference, and **`effigy doctor`** / **`effigy container status`**
  now report the selected backend more clearly.
- **Decodelabs bundles** now default their PHP-FPM workspace service to
  **Node.js 24** instead of **20**, so current pnpm and newer Node built-ins
  like **`node:sqlite`** work out of the box in bundle-based sites while
  staying on the current LTS line.

### Fixed
- **Release prepare gate reruns** now build the current Effigy binary and run
  it directly for self-hosted `qa`, `smoke`, and metadata checks, avoiding the
  nested `cargo run --bin effigy` wrapper stalls that could leave
  `prepare --yes --check-gates` half-applied without writing prepared release
  state.
- **OCI artifact failures** now add operator-facing remediation for common
  `oras` failure classes such as missing auth, denied push access, malformed
  refs, and registry reachability, so inspect/pull/push errors say what to do
  next instead of only echoing raw registry stderr.
- **Bundled nginx healthchecks** now treat any HTTP response as runtime-ready,
  so Decodelabs-style PHP stacks no longer hang bootstrap just because `/`
  returns a bootstrap-time **`404`**.
- **Container volume ownership and cleanup** are now much more accurate:
  path-sensitive isolated volumes get fresh names when their container mount
  path changes, generated named volumes carry explicit ownership labels,
  Redis now uses an explicit named `/data` volume, cache-like mounts are marked
  ephemeral correctly, repo-scoped dormant detection catches stale legacy
  `efv-*` generations, and cache/volume prune reports now include reclaimed and
  skipped byte totals.
- **Shipped PHP workspaces** now install a sendmail-compatible `msmtp` shim and
  point PHP `mail()` at the local Mailpit SMTP service by default, so legacy
  mail code is captured in development instead of disappearing into an
  unconfigured container mail path.
- **Shipped PHP workspaces** now keep pnpm's content-addressable store on a
  dedicated named volume at **`/home/dev/.local/share/pnpm/store`** instead of
  under the repo bind mount, so local projects stop accumulating
  **`.pnpm-store`** and repo-local store state. The cache inventory/prune
  surface now reports that volume as **`pnpm-store`**.

## [0.4.0] - 2026-05-06

### Breaking
- **Rhai script steps:** host helpers are grouped into namespaces (`scan::…`,
  `fs::…`, `deploy::…`, and so on). Only `log`, `log_warn`, and `env` stay at the
  top level. Remove any reliance on the old `module.func(...)` rewrite; use
  `module::func(...)` (or the real module path) instead.

### Added
- **`effigy bootstrap`:** repeatable **`--db-seed`** (`<file>` or
  `<database>=<file>`). Single-database bundles can omit the target; multi-database
  bundles must name each target. Staged dumps are available to your bootstrap
  tasks via the documented env vars (see bootstrap guide).
- **`effigy bootstrap`:** on a real TTY, optional prompts for missing DB seed
  paths and before reusing a non-empty clone destination. No prompts for
  **`--json`**, **`--plan`**, non-interactive I/O, or **`--no-prompt`**.
- **`effigy bootstrap --fresh`** isolates generated-compose runtime state with
  a session-scoped project-name suffix, and **`effigy bootstrap teardown`**
  tears that recorded fresh session back down afterward.
- **`effigy container data pull-production`**, **`data import`**, and broad
  **`effigy unlock`** use the same confirmation pattern: TTY asks (default no);
  JSON or non-interactive runs need **`--yes`** where applicable or they fail
  clearly.
- **`effigy container data seed`** matches the bootstrap DB-seed contract after
  bring-up (repeatable **`--db-seed`**, optional TTY prompts, staging under
  **`.effigy/local/db-seeds/`**, then **`bootstrap:db-seed`**).
- **`effigy container data dump`** exports logical SQL dumps from generated-compose
  Postgres or MariaDB services using repeatable **`--db-dump <FILE>|<TARGET>=<FILE>`**
  inputs. Single-database bundles can omit the target; multi-database bundles
  must name one, mirroring the `data seed` target contract.
- **`effigy bootstrap children sync`** refreshes the composed
  **`bootstrap.children`** checkouts for the active repo, with safe
  fast-forward defaults plus **`--fetch-only`** and **`--checkout`** modes.
- **`effigy bootstrap children status`** reports the composed child checkout
  state without network calls.
- **`effigy bootstrap`** now has explicit **`--reuse-path`** for reusing a
  non-empty destination without an interactive confirmation.
- **`effigy init`** with the **`minimal`** starter (the default) now also emits a
  root **`README.md`** next to **`effigy.toml`**: first commands, tasks vs
  built-ins, and stable links into the Effigy docs on GitHub.

### Changed
- **`effigy init`** leaves an existing root **`README.md`** untouched by default
  (JSON: per-file **`skipped: true`** on that entry); use **`--force`** to replace
  it like any other starter target. Documented in **`019`**, **`021`**, **`025`**,
  **`effigy init --help`**, and the **`minimal`** starter README.
- **Shipped catalog Postgres/MariaDB** services use **named volumes** for DB
  data. **`effigy container reset`** keeps that data unless you pass
  **`--wipe-data`**.
- **`effigy bootstrap`** picks the default clone directory from **`[catalog].alias`**
  when the repo defines it and you did not pass **`--path`**.
- **`effigy release verify-install`** installs with **`cargo install --locked`**
  so release verification matches the locked dependency graph.
- **`effigy release verify-install`** now checks the installed binary's reported
  version and command output contract instead of trusting zero exit codes alone.
- **`effigy container status`** and **`effigy container down`** can discover Effigy
  repos under the current directory when you are not at a repo root, so you
  often do not need **`--global`** for subtree checks.
- **`effigy container data seed`** is documented and implemented only for the
  repo default container on the **generated-compose** path.
- **DecodeLabs starter bundle:** default **`[bootstrap].start`** is **`dev`**;
  bootstrap may copy **`infra/dev/bootstrap/app.env`** to **`.env`** when that
  template exists (otherwise it logs a skip).
- Fewer unused dependencies on the main **`effigy`** crate (no expected impact
  for normal installs).
- **First-read docs:** root **`README`**, **`docs/README`**, **`docs/guides/README`**,
  **`021`**, and **`055`** now spell out manifest-driven behavior, **`dev`** as a
  normal task name, built-in **`test`** vs overrides, contributor-only **`qa:`**
  tasks, and the split between the short docs front door and the full guides map.
- **Agent surfaces:** **`AGENTS.md`**, **`skills/README.md`**, **`skills/effigy/`**
  (including **`references/workflow-shortcuts.md`** link fixes to **`063`**/**`064`**
  guides), and **`references/config-shapes.md`** carry the same mental model for
  cross-repo use.
- **Starters:** **`underlay`** and **`northstar`** starter readmes and
  **`northstar/AGENTS.md`** clarify selectors vs built-ins;
  **`crates/effigy-catalog/catalog/README.md`** points consumers at **`067`**.

### Fixed
- **Docs and bundled agent skill:** bootstrap default **`[bootstrap].start`**
  behavior matches the CLI; command matrix includes **`effigy defer`**; skill uses
  **`effigy doctor <selector> <args...>`** for routing explain.
- **`effigy bootstrap`** no longer treats **`--no-prompt`** as implicit approval
  to reuse a non-empty destination; use **`--reuse-path`** for that explicit
  destructive choice.
- **`effigy qa`** exits cleanly with a clear message when **`cargo`** is not on
  **`PATH`** (instead of panicking).
- **Fresh clones** of this repository are much smaller after a one-time history
  cleanup.
- **Install examples** in docs now reference **`v0.3.3`** where they were stale.
- **DecodeLabs / DB seeding:** MySQL imports run through the container (no host
  **`mysql`** client required); seeding is more reliable on **Colima** (stdin from
  files, working directory, staged dumps, **`PATH`** for host tools).
- **DecodeLabs `bootstrap:db-seed`:** MySQL import no longer nests container exec
  in a way that broke from inside the workspace container.
- **Linux** installs that ship **`effigy.active-version`** next to the binary keep
  the full local version string visible inside dev containers.
- **Generated compose:** when readiness recovery restarts the **primary** service,
  **dependent** services in the same project are refreshed so they do not keep a
  stale upstream address (avoids **502**-class failures on multi-service stacks).

## [0.3.3] - 2026-05-03

### Fixed
- DecodeLabs deferral CI fixtures now use realistic published-port metadata
  and fully sandbox gateway/TLS state. The macOS and Linux release gates no
  longer fail on fake runtime rows, ambient `HOME` gateway state, or trusted
  host `mkcert` discovery leaking into the test harness.

## [0.3.2] - 2026-05-03

### Added
- `effigy deploy export railway` now generates the first bounded Railway
  deployment bundle for Underlay repos: service-local `railway.toml` files
  plus a machine-facing `report.json` that leaves domains, Postgres creation,
  and secret wiring explicit instead of guessed.
- The `decodelabs` bundle now includes Mailpit as a first-class service and
  default route. DecodeLabs stacks now publish `mailpit.<host>` out of the box,
  and apps inside the stack can send local SMTP traffic to `mail:1025`.
- Rhai scripts now have `run_process_tee(...)` for commands that should stream
  live output and still return captured `stdout` / `stderr` to the script.
- Rhai subprocess helpers now share optional `cwd` and `env` overrides across
  `run_process(...)`, `run_process_stream(...)`, and `run_process_tee(...)`,
  so scripts can change working directory or inject scoped environment without
  dropping to shell wrappers.
- Rhai subprocess helpers now also accept `stdin_file`, so scripts can feed
  file-backed stdin to buffered, streaming, or teeing commands without
  shell redirection. The shipped DecodeLabs seed helper now uses that path
  instead of `sh -lc 'mysql ... < dump.sql'`.

### Added
- `[bootstrap].start` now accepts an array of selectors in addition to the
  original single-string form, so `effigy bootstrap --start` can run a
  short chain (e.g. `start = ["container:up", "dev"]`) without needing a
  dedicated aggregator task. Selectors run sequentially in declaration
  order and the first failure aborts the chain. The `effigy.bootstrap.v1`
  envelope now carries both `start.task` (first selector, for back-compat)
  and `start.tasks` (full array). Array entries can be bare selector
  strings or table form (`{ task = "..." }`) — mixed arrays allowed,
  mirroring the shape of `[bootstrap].run`.
- `effigy deploy model --json` now has a first Underlay-only foundation.
  It emits the new `deploy.model.v1` envelope from the effective bundle-backed
  manifest, deriving `front`, `admin`, `api`, optional `jobs`, primary
  Postgres, routed domains, secret references, and promotion warnings without
  depending on runtime state or provider-specific export logic yet.
- `effigy deploy export render` now exists as the first provider adapter
  foundation. It consumes the Underlay-derived deployment model, writes a
  first `render.yaml`, supports `--plan`, and maps static sites, Rust web and
  worker services, managed Postgres, and operator-owned secrets onto the
  bounded Render Blueprint surface.
- The first Underlay deploy-model derivation now promotes three more pieces of
  production metadata directly into `deploy.model.v1`: static-service output
  directories, static fallback files for SPA rewrites, the shared API health
  probe (`/v1/health`), and `db:migrate` as the release hook when the API
  package exposes it.
- The Rhai host API now exposes a fuller low-level automation layer for
  file-oriented scripts: direct `copy_file`, `move_path`, `read_lines`,
  `is_dir`, string predicates/transforms such as `string_contains` and
  `replace_string`, plus `http_download` for writing HTTP responses
  straight to disk without round-tripping large files through script
  memory.
- Rhai file-oriented bootstrap helpers now also include `copy_if_missing`
  and `replace_in_file`, so common template-copy plus local-substitution
  flows no longer need manual `path_exists` guards or full read/modify/write
  plumbing in script code.
- Rhai now exposes envfile-aware helpers `env_file_get` and `env_file_set`
  for common `.env` mutation flows, so bootstrap scripts that mean “set this
  key” no longer have to treat dotenv files as unstructured text.
- The envfile Rhai surface now also includes `env_file_entries` and
  `env_file_remove`, rounding it out for simple inspect/set/remove flows
  without forcing scripts back into raw text handling.

### Fixed
- `effigy exec` container-surface resolution now uses typed `RunnerError`
  families for missing `[containers]`, missing default workspace targets,
  missing named containers, not-running container operators, and one
  container-policy translation seam. Those failures no longer flatten into
  generic `task_invocation` strings before they reach the runner surface.
- Public workspace shell handoff and host-container lease translation now use
  typed `RunnerError` families for combined shell-plus-cleanup failure
  reporting and lease encode/reaper bootstrap failures instead of flattening
  those session and lease seams into generic `task_invocation` strings.
- Gateway reconciliation now uses typed `RunnerError` families for route-table
  load/save, route register/deregister, and the first route-shape validation
  seams in `gateway_registration.rs` instead of flattening those failures into
  generic `task_invocation` strings.
- Gateway reconciliation closeout now covers loopback registry load/save/allocation,
  runtime-row discovery, service-alias lookup, raw port-binding translation,
  and remaining route-target validation in `gateway_registration.rs`. The
  runtime/container gateway path no longer relies on generic
  `task_invocation` strings as its dominant failure shape.
- Container runtime prep now uses typed `RunnerError` families for
  policy-validation and exec-readiness failures instead of collapsing those
  high-signal seams into generic `task_invocation` strings. The runtime core
  now preserves failure category while keeping the operator-facing messages
  intact.
- Public workspace entry and bootstrap start handoff now delegate through a
  shared workspace-session orchestrator instead of keeping the full session
  lifecycle inline in `system_command/workspace.rs`. The public shell
  ownership and cleanup boundary now has one explicit owner.
- Generated compose assembly now has a first typed internal policy layer in
  `effigy-containers` for shared-service env injection and generated port
  publication. Those main generated-compose seams no longer each reparse the
  compose YAML string as their working data model before writeout.
- Bootstrap setup work, public workspace handoff, seeded shells, routed
  container activation, deferred container activation, and `effigy exec` now
  share a typed runtime/session context for lease refresh and bootstrap
  stop-on-exit behavior. The runtime core no longer depends on bootstrap-only
  ambient env flags as the primary control path for those ownership seams.
- `effigy bootstrap` root-run and task phases no longer create temporary
  host-container leases for container-backed setup work. Bootstrap can now
  hand off into a DecodeLabs `dev` shell without an earlier five-minute
  lease reaper killing the interactive session underneath it.
- `effigy bootstrap --start` now treats the final public workspace handoff as
  session-owned even when earlier bootstrap setup already started and readied
  the container. Exiting the handed-off DecodeLabs `dev` shell once again
  stops the stack instead of preserving it as an adopted runtime.
- Bootstrap-start cleanup overrides now flow explicitly through both the
  public workspace handoff and the interactive seeded-task shell paths. That
  closes the split where DecodeLabs bootstrap shells stopped the runtime on
  exit but Underlay/TUI bootstrap shells still preserved it.
- `effigy gateway up` and managed gateway auto-start now compare the running
  daemon's recorded build identity against the current Effigy binary. Rebuilt
  local binaries now restart stale gateway daemons instead of silently
  reusing an older process after upgrade.
- `effigy bootstrap:local` no longer kills the running installed binary when
  invoked through the local wrapper. The local build script now stages the new
  binary into `effigy.new` and atomically renames it into place instead of
  copying over `.local-install/bin/effigy` in place.
- Local `bootstrap:local` installs now write a sibling active-version stamp
  for the installed binary, and the CLI header, `effigy version`, and TUI
  version surfaces now prefer that stamp when present. Local installs can
  now show distinct build identities such as
  `v0.3.1+local.abc123` instead of always rendering the last
  released semver with no visible distinction between builds.
- Bootstrap task dispatch, Rhai `run_effigy_command(...)`, and run-array
  builtin replay now share one embedded-runner foundation for nested command
  parsing, repo targeting, JSON propagation, and dispatch instead of keeping
  separate local replay paths.
- Interactive workspace shells and seeded task shells now share one ownership
  classifier for adopted versus session-owned runtimes. Direct
  `effigy workspace` entry and overlapping `stay_in_shell` / managed seeded
  shell paths now derive cleanup from the same readiness and cleanup policy
  model instead of separate local booleans.
- Inline workspace container capability checks now go through one shared
  binding-layer helper across standard task routing, managed attached
  session fallback, and `effigy workspace` / `effigy system`. Unsupported
  surfaces now fail through one explicit message family instead of keeping
  separate caller-local rejection branches.
- `effigy exec` and exec aliases now use the shared non-shell runtime
  activation contract. Stopped container runtimes now get the same startup,
  exec-readiness, gateway/route reconciliation, and temporary host-container
  lease behavior as container-backed task execution instead of acting like a
  separate already-running-only path.
- Nested Effigy command re-entry now uses one shared embedded repo-targeting
  helper instead of separate per-surface allowlists. Run-array builtin
  dispatch still force-pins nested builtins to the parent repo, while Rhai
  `run_effigy_command(...)` now uses the same shared helper in
  default-if-missing mode so explicit nested `--repo` still wins. This
  also widens the default nested coverage to `system`, `workspace`, and
  `defer`, removing another common-path split where embedded commands
  behaved differently depending on whether they came from run-array or
  Rhai.
- Public workspace handoff now reconciles container gateway routes before
  entering the shell, and treats an adopted-but-route-incomplete stack as
  session-owned for shutdown. This fixes `effigy bootstrap` landing in a
  shell with a running DecodeLabs stack but missing `*.legacy.test` route
  registration, and restores the expected "stop on shell exit" behavior
  for that path without changing healthy already-running `effigy dev`
  sessions.
- Non-shell container task activation now uses one shared runtime-prep
  contract across explicit `run_in = "container"` tasks and deferred
  container requests. Auto-started runtimes now get the same temporary
  host-container lease and gateway/route reconciliation either way,
  instead of keeping deferred DecodeLabs/DecodeLabs-library tasks warm
  for five minutes while explicit container tasks used a separate
  one-shot startup path.
- Workspace-seeded container tasks now share one handoff implementation
  across managed and standard execution, so `stay_in_shell` semantics no
  longer drift based on whether a task ran under the TUI.
- Standard container bring-up now repairs primary-service TCP alias host
  entries before workspace handoff and routed exec. That restores
  reliable in-container resolution for aliases such as
  `mysql.<site>.legacy.test` during `effigy bootstrap` and other
  non-managed flows that previously skipped the alias hydration path.
- `CwdMapper::host_to_container` no longer emits a trailing path
  separator when the host CWD equals the repo root. `PathBuf::join("")`
  was producing `/var/www/html/`, which nerdctl/runc rejects as
  `current working directory is outside of container mount namespace
  root` because the literal `-w` argument has to match the container's
  WORKDIR exactly. The mapper now returns the container working dir
  unchanged when the relative path from repo root is empty, and a
  regression test covers the case.
- Container exec under Colima/nerdctl now recovers from the persistent
  "current working directory is outside of container mount namespace root"
  failure that runc surfaces after a transitional `compose up
  --force-recreate` cycle. The auto-up path now probes `-w <working_dir>`
  exec readiness (matching the condition real exec uses, not a generic
  `true` exec) and, on failure, runs `compose restart <primary_service>`
  once and re-probes. The same recovery also runs when entering a routed
  task exec while the container is reported running, so a broken
  mount-namespace state inherited from a previous run is repaired before
  dispatch instead of failing the user's task. This unblocks `effigy
  bootstrap` of consumer repos whose `[bootstrap].run` chains include
  `run_in = "container"` tasks (e.g. `seed` running mysql commands).
- `effigy` now pre-creates host bind-mount directories declared in the
  generated compose before `compose up` runs. `nerdctl-compose` (unlike
  `docker-compose`) does not auto-create missing host paths, so catalog
  fragments such as `mariadb` that declare `<repo>/.effigy/runtime/data/db/mysql:/var/lib/mysql`
  previously caused runc to abort with `failed to fulfil mount request:
  open <path>: no such file or directory` when the project state directory
  had been cleaned. We now walk the generated compose YAML, find bind
  mounts under `repo_root`, and `mkdir -p` the host side. File-typed
  mounts (`*.conf`, `*.sql`, `*.yml`, etc.) are left to the catalog writer
  that produces them. The same pre-create + idempotent `compose up -d`
  also runs on the routed-exec-ready path, so sibling services (e.g.
  `db`) that were left in `Created` state by a previous failed `compose
  up` are brought online before a routed task dispatches its exec —
  fixing `effigy bootstrap` re-runs where the primary service is
  reported running but a dependent service never started, surfacing as
  `mysql -h db` returning `Unknown server host 'db' (-2)` from inside
  the workspace container.
- Tasks that route into a container via the standard pipeline (e.g.
  `[bootstrap].run` entries declared with `run_in = "container"`, or any
  manifest-resolved task whose binding lands in a container) now auto-up
  the compose stack when it is not running, instead of failing with
  `container service \`<name>\` is not running`. The standard pipeline
  now uses `is_primary_service_running` (compose-stack check) for routing
  rather than the looser colima-profile check, and brings the stack up via
  `compose up` + `ensure_colima_running` before re-routing — mirroring the
  behaviour previously only available on the deferral path. This unblocks
  `[bootstrap]` shapes like `run = [..., { task = "seed" }] start = "dev"`
  where seed is declared `run_in = "container"`.
- Running-container discovery across the runner now walks up from the Docker
  compose `working_dir` label to find the nearest `effigy.toml` (up to six
  levels) instead of requiring the label to equal the repo root, and treats
  the absence of the label as a match (rather than a reject) when
  `project_name` and `service` already agree. This fixes generated-compose
  stacks (decodelabs and any other bundle that emits compose into
  `<repo>/.effigy/runtime/compose/`) and Colima-backed stacks (where
  `nerdctl-compose` does not emit the
  `com.docker.compose.project.working_dir` label at all). The same logic
  is now used by the routing decision that decides whether a container
  task can execute in-container, the exec transport that picks which
  compose service container to attach to, the runtime-mismatch filter,
  and the gateway registration project filter. A shared
  `working_dir_belongs_to_repo` helper in `effigy-runtime` is used
  everywhere these comparisons happen. Previously, container tasks
  dispatched via the standard pipeline (e.g. `[bootstrap].run = [{ task =
  "seed" }]` with `seed` declared `run_in = "container"`) would auto-up
  the compose stack and then immediately fall through to host execution
  because the just-started Colima stack carried no `working_dir` label,
  so `mysql` ran on the host with `command not found`. Note: `effigy
  container status --all` and `stats --all` still need the
  `working_dir` label to attribute a stack back to its source repo, so
  Colima-backed stacks remain absent from those views; that gap is
  separate from per-repo container task execution.
- `effigy bootstrap` start tasks that open a workspace shell (decodelabs-style
  `[tasks.dev]` with no `run`, only a workspace binding) now use the cloned
  repo as the resolved root instead of re-resolving from the parent invocation
  cwd. Previously, running `effigy bootstrap <repo>` from a parent directory
  could fail with `could not resolve a project root from cwd <parent>` even
  though the clone destination was a valid project root.

## [0.3.1] - 2026-04-29

### Added
- Cross-repo agent skill at `skills/effigy/` teaching AI coding assistants
  (Claude Code, OpenAI Codex, Cursor, etc.) how to discover tasks, run
  common workflows, parse `--json` envelopes, and avoid release/CI footguns
  in any repo that uses Effigy. Installs via
  `npx skills add inflatable-cookie/effigy` and follows the open
  [Agent Skills](https://agentskills.io/specification) standard.
- `php-fpm` now accepts explicit `host_ports`, and the shipped `decodelabs`
  bundle now supports optional `zest_port` / `zest_domain` inputs so legacy
  DecodeLabs sites can route a temporary Zest/Vite dev server through the
  local gateway instead of leaving it stranded on an internal container port.

### Changed
- The shipped `decodelabs` bundle now derives its container working directory
  from the first label of `[bundle].host`, so DecodeLabs repos mount at paths
  like `/var/www/cbs` or `/var/www/contact-patch` instead of the generic
  `/var/www/html`. The bundled seed helper now follows the repo-root-relative
  dump path instead of hardcoding the old container root.
- JSON command envelopes plus help/version payloads now expose shared binary
  metadata, including the active local build version when present.
- Shipped DecodeLabs, DecodeLabs-library, and Underlay bundles now use a single
  canonical `export.toml` template source for both bundled defaults and
  exported local bundle generation.
- PHP workspaces now share one Effigy-managed Composer-home volume by default
  instead of only sharing auth/config files, so Composer tokens and global
  state persist across repos unless the host Composer home is mounted
  explicitly.
- Workspace SSH integration is simpler and more explicit now: host
  `~/.ssh/config` is no longer mounted or rewritten by default, container-safe
  config mounting is opt-in via `ssh_config_path`, and trusted local-dev cases
  can mount a full read-only SSH directory via `mount_host_ssh_dir` /
  `ssh_dir_path`.
- The docs front doors and core guides were heavily tightened for new users:
  onboarding, install, local-dev, release, and catalog-authoring paths are now
  clearer, less repetitive, and less maintainers-only in tone.

### Fixed
- Task catalog discovery now skips `vendor/` as well as `node_modules/`,
  `target/`, and `.effigy/`, avoiding slow scans and accidental task discovery
  from dependency and build trees.
- `php-fpm` catalog builds no longer fetch `install-php-extensions` from a live GitHub release URL during image build, avoiding transient 5xx failures on fresh PHP workspace and `decodelabs-library` builds.

## [0.3.0] - 2026-04-28

### Breaking
- `concurrent = [...]` now requires `mode = "tui"`. Sidecars that should follow container lifecycle now belong on `[[containers.<name>.host_processes]]`.
- Legacy root deferral is no longer inferred from `composer.json` or `effigy.json`. Repos that relied on it now need an explicit `[defer]` block or a shipped bundle that provides one.
- The workspace/container config contract has moved: default workspace settings now live under `[systems.<name>]`, managed task settings live directly on `[tasks.<name>]`, generated compose output lives under `.effigy/runtime/compose`, and task-level `host = true` is replaced by `run_in = "host" | "container" | "either"`.
- Compatibility-only release wrapper scripts are gone. Call the native Effigy release surfaces directly instead of relying on the old shell entrypoints.

### Added
- A full container and system surface: `effigy container ...`, `effigy system ...`, `effigy workspace`, generated compose ownership, data lifecycle commands, cross-project `status --global` / `stats --global`, shared backing services, and bounded reset/eject/import/export flows.
- A native local gateway surface: `effigy gateway up/down/status/setup-tls`, HTTP reverse proxying, DNS routing, TCP aliases, auto port allocation, TLS management, and support for non-`.test` local domains via macOS `/etc/resolver` integration.
- A shipped service catalog with extract/list tooling plus new built-in fragments such as `workspace-rust-bun`, `php-fpm`, `phpmyadmin`, `dbgate`, `mailpit`, and `minio`.
- A first-class demo system: manifest-owned `[demos.*]`, `effigy demo list/inspect/run/stop/rerun/history`, receipts and artifact tracking, and the interactive `effigy demo browser`.
- A native distribution and release-support surface: `effigy release preflight`, `validate`, `check-glibc-floor`, `first-publish`, `validate-artifacts`, `generate-closeout`, and `write-summary`.
- File-backed Rhai task steps plus a substantially wider host API, allowing repo automation to use typed Effigy helpers instead of shell-script glue.
- Structured host mounts with `external = true`, `${VAR}` / `~` expansion, target-host DNS routes, host-side companion processes, and `run_in = "host"` concurrent entries for sidecars such as SSH tunnels.
- `effigy.local.toml` auto-discovery, optional includes, fragment-owned `[manifest].extend`, and `effigy bundle export ...` for local bundle customization without forking shipped bundles.
- A shipped `decodelabs-library` bundle, a shipped `decodelabs` `seed` task, and broader underlay bundle defaults for bootstrap, root `dev`, `health`, `validate`, and `qa`.
- Repo-owned `qa:ci:fast` and `qa:ci:local` tasks that reproduce the current GitHub Actions CI and JSON-contract lanes locally before push.

### Changed
- Existing local manifest composition now uses fragment-owned `[manifest].extend`; the old include-side `extend = [...]` form is gone.
- Existing workspace-backed local dev now stages generated compose and other runtime state under `.effigy/runtime`, with clearer ownership boundaries between repo source, generated runtime artifacts, and container-local writable state.
- Existing underlay consumers now resolve sibling task catalogs from declared mounts, so selectors like `underlay/*` no longer depend on symlinked sibling repos.
- The pre-release bundle/config contract was tightened before the first `v0.3` cut: shipped `decodelabs` and `underlay` bundles now take `databases = ["app"]` as the single database input shape, and `workspace-rust-bun` now uses one `isolated_dirs` list instead of split `cargo_target_dirs` / `node_modules_dirs` knobs.

### Fixed
- Generated compose stacks now honor declared host mounts on catalog-backed repo-root services, and direct-compose workspace runtimes now auto-adopt mounted sibling isolation contracts without requiring duplicate config.
- Workspace and deferred container execution now handle isolated writable dirs correctly, fixing permission failures, accidental cross-repo `vendor` reuse, read-only bind edge cases, and a broad class of handoff/startup regressions.
- The gateway/runtime path is more resilient: stale loopback assignments are reclaimed, unreachable host runtimes no longer crash registration, health waits now probe real route readiness, and route registration rejects invalid or conflicting upstreams more honestly.
- Gateway elevation and TLS helper lookup are now tighter: elevated runs no longer inherit a caller-controlled `PATH`, and mkcert lookup is resolved through an explicit or bounded trusted path instead of ambient shell state.
- Gateway-managed DNS suffixes are now validated before resolver-file writes, and manifest DNS route domains reject invalid label shapes instead of letting unsafe path-like values drift into runtime routing.
- Env-schema `exec('...')` resolution now drains stderr safely, fixing a false-timeout / apparent hang class when commands produce large stderr output.
- Task catalog discovery now skips `.effigy` runtime artifacts instead of walking generated runtime trees during selector resolution.
- Doctor and catalog discovery now correctly accept `[bundle]`, skip shipped starter assets, avoid treating starter templates as live project catalogs, and surface strict-parse failures as findings instead of crashing out of the sweep.
- DecodeLabs PHP workspaces now correctly use the shared Composer cache mount, and the shipped `php-fpm` image now carries the broader extension set needed by current DecodeLabs consumers.
- The built-in release flow now resolves workspace-inherited Cargo versions correctly, so self-hosted `release status` and `release simulate` work against repos using `workspace.package.version` plus `version.workspace = true`.
- Container/dev regressions were fixed across SSH agent forwarding, mkcert trust propagation, git safe-directory handling, bootstrap start behavior, VT/TUI rendering, bundle default drift, and manifest-driven MariaDB/Postgres database selection.

## [0.2.13] - 2026-04-13

### Added
- Demo registry entries now accept task-style `run` sequences directly under
  `[demos.*]`, so repos can inline small proof chains without separate
  `demo:*` wrapper tasks.

### Added
- Make `effigy demo browser` launch browser-owned live attached terminal
  sessions for browser-launched run-backed interactive demos, so the `Terminal`
  tab can host the actual running demo with direct input while runner-owned
  logs, receipts, and history still populate behind it
- Extend browser-owned live attached terminal sessions to browser-launched
  single-process concurrent-runner-backed interactive demos, while keeping
  multi-process concurrent demos on the existing projected terminal/session
  path instead of launching nested TUIs
- Add general manifest composition through `[manifest].include`, including
  nested partial-fragment loading, path-scoped override enforcement, and
  deterministic conflict failures so features like `tasks`, `docs_policy`, and
  `release` can share one config-splitting model instead of growing
  feature-local file-loading semantics
- Add `effigy config --inspect` so operators can inspect the effective composed
  manifest, include graph, evaluation order, overridden paths, effective value
  sources, and rendered merged TOML in both text and JSON mode
- Add focused manifest inspection via `effigy config --inspect --path <dotted.path>`
  so operators can inspect one effective value, its source file, and any
  matching override history without scanning the full manifest dump
- Add first-class demo registry loading through `[demos.<id>]` plus `effigy demo list`
  and `effigy demo inspect <id>` so repos can expose proof/demo inventory,
  coverage, source provenance, and the latest known receipt/artifact state
  without depending on project-local script catalogs
- Add `effigy demo run <id>` so task-backed and run-backed demos can execute
  through a first-class CLI surface, write normalized latest-attempt receipts,
  and immediately refresh the state reported by `demo inspect`
- Add runner-owned demo active-attempt state plus `effigy demo stop <id>` and
  `effigy demo rerun <id>` so run-backed demos can expose honest lifecycle
  control without pretending generic task cancellation already exists
- Add focused browser-facing demo discovery via `effigy demo list` filters and
  grouping so operators and future TUI clients can browse proof inventory by
  owner, tag, mode, coverage, status, gap, and stale state without project-
  local script glue
- Add self-hosted demo proofs in the Effigy repo itself, including a
  task-backed browser proof report and a run-backed lifecycle window, so the
  shipped demo registry, receipts, artifacts, and stop/rerun lifecycle can be
  exercised against a real repo-local proof surface before browser/TUI work
  hardens around them
- Add `effigy demo browser` as the first interactive demo browser/TUI
  foundation, with grouped list/detail browsing plus bounded in-browser
  `run`, `stop`, `rerun`, and refresh actions on top of the shipped demo
  runner surface
- Add bounded artifact-opening support inside `effigy demo browser`, so
  operators can select a recorded artifact reference and open it without
  leaving the browser or depending on project-local glue
- Add bounded recent-output visibility inside `effigy demo browser`, so
  operators can inspect active or latest runner-owned stdout/stderr without
  leaving the browser or dropping into a second terminal
- Add bounded in-browser query controls to `effigy demo browser`, so operators
  can narrow proof inventory by search, owner, status, gap, and stale state
  without leaving the browser for `demo list`
- Add bounded detail-pane navigation to `effigy demo browser`, so longer
  selected-demo records with receipts, artifacts, and recent output remain
  reachable from one interactive surface
- Add metadata-query parity to `effigy demo browser`, so operators can filter
  by tag, mode, and cover and cycle through the full shipped grouping
  contract without dropping back to `demo list`
- Add bounded persisted attempt history for `effigy demo inspect <id>`, so
  repos can retain and review recent terminal demo outcomes beyond the single
  latest-attempt summary while keeping the first history slice runner-side
- Add `effigy demo history <id>` so one demo's retained terminal-attempt
  history can be queried directly, with optional `--limit <N>` trimming,
  without widening `demo list` or the browser
- Add `effigy demo history <id> --attempt <ATTEMPT_ID>` so operators can
  select one retained historical attempt and inspect its receipt, artifacts,
  and log references directly from the dedicated history surface
- Add bounded history-query controls to `effigy demo history <id>`, including
  `--outcome <OUTCOME>` filtering and `--ordinal <N>` selection, so operators
  can narrow one demo's retained results and select a displayed attempt
  without copying long attempt ids for common review flows
- Add an integrated retained-history view inside `effigy demo browser`, so
  operators can open one demo's settled `demo history` result set from the
  action menu and review retained attempts without leaving the browser
- Add a runner-owned active demo terminal/session handoff to `effigy demo inspect`,
  `demo run`, and `demo stop`, including transport metadata, bounded recent
  output snapshots, and explicit no-nested-TUI signaling for later browser
  terminal views
- Add a bounded live terminal view inside `effigy demo browser`, so operators
  can inspect one selected demo's active terminal/session metadata and a live
  tail from runner-owned logs in-place without launching nested TUIs
- Add bounded demo-scoped tabs to `effigy demo browser`, so one selected demo
  can switch between `Overview`, `History`, `Terminal`, and `Artifacts`
  without leaving the detail surface
- Add `effigy demo input <DEMO_ID> --text <TEXT> [--append-newline]` plus a
  bounded active-terminal input-forwarding contract shape, so later browser
  terminal work can target one demo-scoped forwarding surface without
  inventing client-side transport semantics
- Add embedded terminal emulation to `effigy demo browser`, plus browser-side
  terminal input capture and a real runner-owned input handoff for active
  run-backed demo sessions, so the terminal tab can act like a live terminal
  surface instead of a plain log page without launching nested TUIs
- Add `effigy demo resize <DEMO_ID> --cols <COLS> --rows <ROWS>` plus
  runner-owned terminal size/resize contract fields, so active demo sessions
  can report terminal geometry and browser-consumed demo terminals can hand
  resize intent back through the runner instead of inventing browser-local
  session semantics

### Changed
- Keep `effigy demo browser` on one stable `28/72` list/detail split so the
  terminal detail pane no longer expands only after a demo starts and the TUI
  layout stays visually steady while demos launch
- Force `effigy demo browser` live terminal sessions to launch demo children
  with `EFFIGY_COLOR=always` and no `NO_COLOR`, so ANSI-colored demo output
  can render inside the browser terminal tab instead of being downgraded to
  plain text by piped stdout auto-detection
- Tighten `effigy demo browser` live terminal rendering so browser-launched
  attached demo sessions seed their initial terminal geometry from the detail
  pane and strip the stray literal `^D` wrapper noise that could leak into the
  terminal tab for interactive demos like `lifecycle-window`
- Make the Effigy CLI header width-aware in browser-owned live demo terminal
  sessions so narrow terminal tabs keep the header but truncate long repo paths
  instead of wrapping stray path fragments like `/effigy` onto a second line
- Deepen concurrent-runner-backed projected demo runtime reporting with
  runner-owned `projected_output_provenance` facts so inspect and active
  terminal/session payloads now say whether flattened concurrent output is
  `single-source` or `flattened-unlabeled` instead of making browser
  consumers guess how source attribution survives projection
- Deepen concurrent-runner-backed projected demo runtime reporting with
  runner-owned `projected_process_summary` facts so inspect and active
  terminal/session payloads now expose the managed process names behind one
  flattened demo-owned terminal/session and whether that projected surface is
  merging output from multiple named managed processes
- Deepen concurrent-runner-backed demo runtime reporting with runner-owned
  `projection_shape` facts so inspect and active terminal/session payloads now
  say whether a demo is `single-terminal` or `projected-multi-process`,
  whether one live browser terminal is eligible, and how many managed
  processes sit behind the projection when that count is known
- Deepen demo inspect/active-session contracts with runner-owned
  `runtime_backend` identity and capability facts so task-backed, run-backed,
  and future richer demo runtimes can stay demo-scoped without forcing meaning
  through browser-only semantics or nested TUI launch
- Project concurrent-runner-backed demos through the shipped demo session
  contract so `demo inspect`, active terminal/session reporting, and `demo stop`
  expose honest flattened concurrent-runner facts without launching a nested
  TUI
- Deepen concurrent-runner-backed demo sessions with bounded input-forwarding
  and resize projection so detached browser and CLI consumers can use the same
  demo-owned interaction contract already exposed by run-backed demos without
  nested TUI launch
- Deepen active demo terminal/session reporting with explicit terminal size,
  resize posture, and detached-session resize handoff metadata, and have
  `effigy demo browser` auto-sync the terminal tab viewport through that
  runner-owned resize surface when the active session supports it
- Trim `effigy demo browser` history, terminal, and artifacts tabs down to
  their core content, strengthen the right-panel title/tab chrome, and let the
  terminal tab fall back to latest-attempt logs when no active session exists
- Tighten `effigy demo browser` right-panel chrome so the selected demo title
  owns the panel frame, the tab strip drops the redundant `tabs:` label, and
  in-body duplicate tab titles are removed
- Swap `effigy demo browser` to a panel-first control model so `Tab` and
  `Shift+Tab` switch between the demo list and detail pane while `←` and `→`
  switch the selected detail view and `↑` and `↓` stay inside the focused
  panel
- Make text-mode `effigy demo run <DEMO_ID>` attach directly for interactive
  and hybrid run-backed demos while still teeing live stdout/stderr into the
  runner-owned log, receipt, and active-session surfaces so human terminal use
  stays first-class without dropping the shipped machine/client contract
- Deepen text-mode interactive and hybrid run-backed `effigy demo run <DEMO_ID>`
  into a PTY-backed terminal session on macOS, reporting honest `pty`
  transport metadata and merged terminal transcript capture instead of
  pretending PTY demos still have a split stdout/stderr stream
- Rework `effigy demo browser` around the same magenta-framed visual language
  as the concurrent TUI and collapse the interaction model down to arrow-key
  browsing, enter-led action dispatch, escape-to-close, direct search, and one
  bounded filter sheet instead of a large exposed hotkey surface
- Simplify the `effigy demo browser` detail pane into a shorter high-signal
  structure, grouping run state and metadata more tightly and replacing the
  old artifact dump with a selected-artifact summary
- Reshape `effigy demo browser` around explicit list/detail panel focus so
  `←`/`→` switches panes, `↑`/`↓` acts inside the focused pane, and the detail
  side now opens directly into the selected artifact instead of acting like a
  scrolling receipt wall
- Route catalog discovery, doctor strict-parse checks, docs-policy loading, and
  scan manifest options through the same composed-manifest loader so split
  config behaves consistently across runtime, health, and validation surfaces
- Make composition conflict errors and inspect output more actionable by naming
  both source fragments in conflict/override reporting and grouping effective
  value sources by fragment in text-mode inspection
- Make `effigy demo inspect <id>` report active in-flight attempt state
  separately from the latest terminal receipt, so operators can distinguish
  `running now` from `last known proof result`
- Make `effigy demo inspect <id>` and `demo list` expose browser-facing
  freshness, receipt presence, grouped discovery output, and action
  availability so the next browser/TUI slice can build on honest runner state
- Remove artifact opening from the `effigy demo browser` action sheet so
  retained artifacts are activated only through detail-pane navigation instead
  of a redundant action that bypassed the current selection flow
- Make `effigy demo browser` hide the `Result` section until the current
  session runs or reruns a demo, move `covers:` directly under `tags:`, and
  keep the result summary at the bottom of the detail pane so fresh-session
  overview layouts stay focused on metadata, actions, and artifacts first
- Remove the redundant bracketed action summary from `effigy demo browser`
  list rows now that run/history/artifact affordances are owned by the detail
  pane instead of the left-hand list
- Make `Esc` in `effigy demo browser` return from nested detail-pane history
  back to the demo overview before quitting, so `Esc` only exits the browser
  from the root overview surface
- Replace the `effigy demo browser` terminal tab's text/log summary with a
  demo-scoped terminal screen, letting `↑` and `↓` scroll terminal output,
  `Enter` toggle terminal input capture when the active session supports it,
  and `Esc` leave terminal input mode before it navigates the browser

### Fixed
- Make stop-requested run-backed demos persist `stop-requested` state before
  sending the termination signal, so fast-exiting demo processes are recorded
  as `terminated` instead of racing into `failed` receipts on CI or other
  fast hosts

## [0.2.12] - 2026-03-24

### Added
- Managed concurrent tasks now support `shutdown_on_exit = true` on
  individual `concurrent` entries, allowing one process such as an Electron
  main window to shut down the whole stack when it exits.

### Fixed
- Switch `release.sync-files = ["Cargo.lock"]` preparation from
  `cargo check --quiet` to `cargo generate-lockfile --quiet`, so
  `effigy release prepare --yes` can refresh the lockfile without stalling in a
  build-oriented Cargo path.

## [0.2.11] - 2026-03-18

### Fixed
- Make text-mode release orchestration report live phase, mutation, and gate
  progress on TTYs across `status`, `simulate`, `prepare`, `gates`, and
  `execute`, so long-running steps like `cargo check`, `cargo test`, and
  `cargo build` no longer appear to hang while the release pipeline is still
  making forward progress

## [0.2.10] - 2026-03-18

### Added
- Start `g02.001` with a first-class `effigy bootstrap` command surface and
  initial runtime: parser/help/JSON-envelope wiring, root clone-or-update,
  repo-owned `[bootstrap]` manifest loading, optional submodule sync, child
  repo checkout, declared setup tasks, explicit `--start`, and preview support
  through `--plan`

### Fixed
- Harden `effigy bootstrap` around real bring-up edge cases by failing cleanly
  on dirty or remote-mismatched existing checkouts, preserving optional-child
  failures as warnings instead of hard errors, and making text-mode execution
  summaries report missing setup/child state more explicitly
- Expand `effigy.bootstrap.v1` and text-mode output to report root checkout
  decisions, per-child destination/branch outcome details, and the difference
  between “no manifest file” and “manifest exists but has no `[bootstrap]`
  contract”
- Pin Linux release artifacts to an Ubuntu 22.04 glibc baseline and add a
  release-time GLIBC floor check so GNU binaries do not regress to newer libc
  requirements like `GLIBC_2.39` without the workflow failing first
- Make `effigy docs check-json-examples` resilient to numbered section drift by
  matching semantic H2 titles like `Completion Candidates` even when guide
  insertions change the visible ordinal, and fix the bootstrap no-manifest test
  expectation that was still asserting an `effigy.toml` existed in the plain
  fixture repo

## [0.2.9] - 2026-03-16

### Added
- Add explicit built-in deferral through `[defer].builtins = ["release", ...]`
  so legacy repos can route selected parser-level command families back through
  defer instead of Effigy's native built-ins
- Defer `release` by default in automatic PHP-legacy mode (`composer.json` +
  `effigy.json`), so legacy repos do not need an explicit
  `builtins = ["release"]` entry just to preserve their existing release flow

### Changed
- Hide explicitly deferred built-ins from general help and the built-in section
  of `effigy tasks`, so legacy-command ownership is reflected consistently in
  both routing and discovery surfaces
- Run-array `task = "..."` steps now support managed/concurrent task targets by
  delegating through a nested Effigy invocation when the referenced task has no
  inline `run = ...`, instead of failing with a misleading missing-run error

## [0.2.8] - 2026-03-15

### Changed
- Refresh Effigy's own install and `setup-effigy` examples to `0.2.7` after the
  patch release, while leaving consumer repos alone because no active CI/docs
  pins below `0.2.7` were found in the rollout audit
- Change default task locking from workspace-wide to per-task scopes, and add
  per-task shared lock names via `tasks.<name>.lock = "<shared-name>"` for the
  cases that still need explicit cross-task serialization

### Fixed
- Keep `effigy doctor` aligned with the live manifest surface by accepting
  `[docs_policy]` and `[release]`, add coverage against the current repo
  manifest so new top-level sections do not silently drift out of the schema,
  and tighten attention-marker matching so category words in changelog/docs
  prose no longer report as real attention markers
- Stop `qa:docs:agent-defaults` from failing in CI when the `setup-effigy`
  submodule is not checked out, and calibrate this repo's `scan.god_files`
  baseline so doctor focuses on unexpected new mega-hubs instead of known
  intentional command/test aggregation points

## [0.2.7] - 2026-03-12

### Added
- Add built-in `effigy docs check-paths` so repos can validate required
  contract files/directories such as `README.md`, `AGENTS.md`, and the minimum
  Northstar docs spine without bespoke shell checks

### Changed
- Define the reusable `qa:northstar` starter bundle around existing native docs
  validators (`check-index`, `check-next-action`, `check-headings`,
  `check-forbidden`) and document the product boundary between Effigy-native
  validation engines and the `northstar-effigy` skill/template layer
- Package the starter native consumer `[docs_policy]` bundle for vision index
  and next-action validation, fix the contract docs to use the real
  `check-headings --require-heading` flag, and prove the reusable `qa:docs` /
  `qa:northstar` shape against a neutral fixture instead of only migrated repos
- Extend the starter `qa:northstar` bundle with root/front-door/docs-spine
  drift checks using `check-paths` plus generic `check-contains` rules for
  agent-loop and discoverability surfaces
- Prove the completed starter bundle on both single-repo and workspace-root +
  nested-docs-authority fixtures, and keep bootstrap scaffolding in the
  `northstar-effigy` skill/templates layer instead of productizing an Effigy
  `init` surface prematurely
- Align the README, docs landing pages, agent-adoption guide, and roadmap
  indexes with the finished product boundary so the source-of-truth docs no
  longer describe `g01.029` as a future migration milestone

### Fixed
- Normalize scp-style SSH remotes such as `git@github.com:owner/repo.git`
  during `effigy release verify-install`, so tagged install verification works
  from auto-detected `origin` remotes without requiring manual `--repo-url`
  rewriting

## [0.2.6] - 2026-03-12

### Added
- Add top-level `effigy --version` and `effigy version`, with matching JSON
  envelope output so operators and automation can inspect the current binary
  version without parsing the general help banner
- Add built-in `effigy docs` validation commands for markdown link checks, JSON
  example section checks, and docs-index consistency checks, with the matching
  `scripts/check-doc-*.sh` entrypoints reduced to thin compatibility wrappers
- Add built-in `effigy contracts check-json` to run schema-index-driven JSON
  contract validation, selected-schema reporting, and changed-only checks
  without the previous shell-library implementation, with
  `scripts/check-json-contracts*.sh` reduced to thin wrappers over the built-in
- Add built-in `effigy contracts validate-selection` for JSON selection
  artifact validation, replacing the prior jq-heavy shell implementation behind
  `scripts/validate-json-contract-selection-artifact.sh`
- Add built-in `effigy release validate`,
  `validate-artifacts`, `generate-closeout`, and `write-summary` so
  distribution metadata checks, first-publish summary contracts,
  artifact-bundle validation, and acceptance-closeout log generation no longer
  depend on shell as the primary implementation language

### Changed
- Route `qa:json` and `qa:json:ci` directly through `effigy contracts
  check-json`, and reduce `scripts/check-selection-artifact-validator-smoke.sh`
  to a compatibility wrapper over targeted Rust coverage instead of owning its
  own validator fixture logic in shell
- Route `dist:metadata` and the release `metadata` gate through `effigy
  release validate`, and reduce
  `scripts/check-distribution-artifact-pipeline-smoke.sh` to a compatibility
  wrapper over targeted CLI coverage for the built-in distribution flow
- Route `qa:docs` and release-gate `qa` orchestration through native
  `effigy.toml` task composition, broaden `effigy docs check-links` default
  scope to the full `docs/` tree, and reduce `scripts/check-quality-gates.sh`
  plus `src/bin/effigy-qa.rs` to compatibility delegation over those task
  surfaces
- Reduce `scripts/check-distribution-first-publish.sh` so the
  `distribution-summary.env` contract is written by `effigy distribution
  write-summary`; the wrapper now retains only publish/install side effects,
  step-log capture, and final built-in artifact validation
- Add built-in `effigy release preflight` with summary-file output for
  the non-publish distribution gate path, and reduce
  `scripts/check-distribution-preflight.sh` to a compatibility wrapper over
  the native preflight surface
- Replace `scripts/check-prepush-ci.sh` with a thin wrapper over native
  `prepush:ci` task aliases, and update active operator docs to lead with
  `effigy` task/command entrypoints instead of the old shell-first QA wording
- Reduce `scripts/check-distribution-first-publish.sh` to the intentional
  external side-effect boundary by delegating tag verification, summary
  writing, and artifact validation to native Effigy commands instead of
  shell-wrapper entrypoints
- Retire redundant docs/knowledge/contracts/distribution wrapper scripts and update
  active workflows, tasks, and operator guides to call native `effigy`
  commands or targeted Rust tests directly where no external script boundary
  is needed
- Remove the unused `scripts/check-json-contracts-ci.sh` wrapper and keep
  pull-request versus mainline JSON-contract policy in workflow YAML instead of
  duplicating it in shell
- Add built-in `effigy docs add-log-index` and retire the old
  `scripts/add-log-index-entry.sh` helper so docs/log index maintenance stays
  inside the native docs command surface
- Add built-in `effigy docs check-workflow-paths` and retire the old
  `docs/scripts/check-doc-workflow-paths.sh` helper so docs workflow-reference
  validation no longer depends on a standalone shell script
- Add optional `[docs_policy.indexes]` manifest support and
  `effigy docs check-index --policy-index <NAME>` so repo-specific markdown
  index rules can be supplied declaratively instead of hardcoded into generic
  built-ins
- Add optional `[docs_policy.next_actions]` manifest support and
  `effigy docs check-next-action --policy <NAME>` so repo-specific heading and
  actionable-verb rules can be enforced by a reusable built-in engine instead
  of a standalone shell checker
- Move the active vision index validation path onto
  `effigy docs check-index --policy-index vision`, so
  `docs/scripts/check-vision-index.sh` is no longer needed as a standalone
  entrypoint in the repo's active docs QA flow
- Move the active vision next-action validation path onto
  `effigy docs check-next-action --policy vision`, so
  `docs/scripts/check-vision-next-task.sh` is no longer needed as a standalone
  entrypoint in the repo's active docs QA flow
- Move next-action negative-path coverage out of a shell regression harness and
  into Rust CLI tests, so docs QA validates the live repo state without mixing
  in fixture-only shell checks
- Replace the last docs-policy shell bundle with visible `qa:docs:vision` task
  composition plus generic `effigy docs check-headings` /
  `effigy docs check-contains` validators, so repo policy stays in the
  manifest/task graph instead of a dedicated bash entrypoint
- Remove the redundant `effigy-release-qa` helper binary and point
  `cargo qa-release` directly at `effigy release gates`, reducing one
  more compatibility layer without changing the operator-facing release gate
  path
- Stop advertising the broken `qa:release` task alias and lead with
  `effigy release gates` plus `cargo qa-release`, because
  manifest-task wrapping around release gates still self-nests under the
  workspace lock when release gates invoke nested Effigy commands
- Classify the remaining top-level release/bootstrap scripts into durable
  external boundaries versus timed compatibility backups, and document explicit
  retirement criteria for the three release wrapper scripts instead of keeping
  their lifespan open-ended
- Add a dedicated release-wrapper retirement record template guide so the next
  real release cycle can capture a concrete keep/retire decision in one
  reusable checkpoint artifact
- Add a dedicated release checkpoint log template guide so real release evidence,
  distribution evidence, and wrapper-retirement decisions can be captured in a
  single dated maintainer artifact
- Rewrite the top-level README, docs landing pages, and the first layer of
  workflow guides around newcomer, day-to-day, troubleshooting, automation,
  release, contribution, and support-doc user flows, add an
  everyday-workflows guide, refresh the IA snapshot, and move repo-specific
  self-hosting detail plus redundant `--repo .` examples out of the primary
  docs paths so the main Effigy feature set is easier to discover without
  teaching unnecessary flags before readers drop into the deeper reference
  material
- Add built-in `effigy docs check-forbidden`, wire `qa:docs` through a
  self-hosted agent-defaults guard, and update active adoption/setup/help
  surfaces plus workflow examples, and remove the same bad default from live
  release remediation hints and completion help examples so copied `--repo .`
  usage fails validation instead of spreading into downstream agent instructions
- Add a concrete Northstar + Effigy consumer repo contract guide, a cross-repo
  adoption landscape scan, and a first `monkey` pilot gap assessment so the
  new consumer-adoption roadmap has an explicit Wave 1 source of truth instead
  of only roadmap intent
- Refine the Northstar + Effigy consumer-adoption contract after the
  `compli-me` pilot so the active guidance now models both single-repo
  adoption and thin-workspace-root plus nested docs-authority adoption instead
  of assuming every consumer project should carry one root-level docs/release
  surface
- Prove the same contract on `underlay` as a shared foundation repo, showing
  the native single-repo path works outside app repos while also surfacing the
  remaining question of when changelog/release posture becomes mandatory for
  adoption
- Prove the same contract on `acowtancy` as a thin workspace container with
  `ledger` as the docs authority, and tighten the portable `northstar-effigy`
  skill plus templates around the explicit split between orchestration roots,
  docs-authority repos, and releasable repos

## [0.2.5] - 2026-03-11

### Added
- Add changelog library implementing the Northstar Changelog Profile — parse,
  format, validate, analyze, and extract changelogs with `effigy changelog`
  subcommands (`validate`, `format`, `analyze`, `extract`)
- Add `effigy release status` and non-destructive `effigy release prepare --plan`
  with `[release]` manifest config, version-file autodetection (`Cargo.toml`,
  `package.json`, `pyproject.toml`, `VERSION`), changelog readiness checks,
  version/changelog mutation previews, optional gate execution, and JSON
  payloads
- Add non-interactive `effigy release prepare --yes` to apply supported
  version/changelog updates and write `.release-prepared.json` state without
  committing, tagging, or pushing
- Add `effigy release execute --plan` as a preflight that loads
  `.release-prepared.json`, warns on stale prepared state, and verifies the git
  working tree matches the prepared file set before any commit/tag/push work
- Add non-interactive `effigy release execute --yes` to create the release
  commit and tag, push branch and tag to `origin`, print post-release checks,
  remove `.release-prepared.json` only after full success, and refuse to re-tag
  after a failed push
- Add standalone `effigy release gates` with sequential timed gate execution,
  fail-fast behavior, JSON output, and captured failed-gate output for release
  readiness checks outside the full prepare flow
- Add `effigy release simulate` as a full dry-run that runs release gates,
  previews version/changelog mutations plus commit/tag creation, reports
  fail-fast gate metadata, and guarantees no files or `.release-prepared.json`
  state are written
- Add `--dry-run` as a non-destructive alias for `effigy release prepare --plan`
  and `effigy release execute --plan`, so preview-first release flows can use
  either spelling while still producing the same plan payloads
- Preserve existing layout for release version-file updates in `Cargo.toml`,
  `pyproject.toml`, and `package.json` by mutating only the targeted version
  field instead of reformatting the whole file during `effigy release prepare`
  flows
- Add a self-hosted `[release]` section to this repo’s `effigy.toml` and route
  `qa:release` through `effigy release gates`, with contract tests that keep
  the configured baseline gate set aligned with `scripts/check-release-gates.sh`
- Add real `release.sync-files = ["Cargo.lock"]` support for Cargo-based
  release preparation, including prepare-plan/prepare-apply coverage and a
  Cargo-fixture parity test against `scripts/prepare-release.sh --apply`
- Add built-in `effigy release verify-install` for tag-based install
  validation, with the legacy `scripts/check-release-install-from-tag.sh`
  helper now delegating to the built-in command
- Turn `scripts/check-release-gates.sh` into a compatibility wrapper over
  `effigy release gates` plus optional `effigy release verify-install`, and add
  self-hosting contract checks that keep both legacy wrapper entrypoints aligned
  with the built-in release surfaces
- Add end-to-end migration parity tests showing the legacy release wrappers
  execute the same built-in `release gates` and `release verify-install` paths
  on Effigy-shaped fixtures, closing the remaining section-8 parallel-validation
  proof for shipped release surfaces
- Update the release checklist template and maintainer/operator docs to prefer
  the built-in `effigy release simulate/status/prepare/execute/verify-install`
  flow while keeping legacy release scripts documented as backup channels
- Tighten release protocol/checklist wording so built-in commands are clearly
  the primary operator path, legacy shell wrappers remain explicit backup
  channels until the first successful live built-in release, and workflow
  cutover tasks stay clearly human-gated
- Add end-to-end CLI coverage and maintainer guidance for
  `effigy changelog extract` as the preferred release-note baseline generator
  ahead of any approved workflow migration
- Add cross-project release orchestration coverage for `package.json`,
  `pyproject.toml`, and plain `VERSION` repos, plus agent-adoption examples for
  Node.js, Python, and multi-language release configs
- Add dedicated release orchestration guide `051`, update the command matrix to
  include `release` and `changelog` surfaces, and align `CLAUDE.md` with the
  built-in release workflow reference
- Add text-mode interactive confirmation flows for `effigy release prepare` and
  `effigy release execute`, while keeping `--plan` as preview-only and `--yes`
  as the explicit non-interactive path
- Expand text-mode `effigy release prepare` and `effigy release execute` into
  staged review flows with separate version/state, mutation/working-tree, gate,
  and final approval prompts before any release changes are applied
- Require explicit stale-state acknowledgement for `effigy release execute`:
  text-mode execute now inserts a stale-state approval step, while `--plan` and
  `--yes` require `--allow-stale` to proceed when `.release-prepared.json` is
  older than the default threshold
- Allow text-mode `effigy release prepare` to accept a deliberate custom semver
  override during version review, and carry suggested-versus-selected version
  metadata through prepare output and `.release-prepared.json`
- Add `--version <SEMVER>` override support to `effigy release prepare --plan`
  and `effigy release prepare --yes`, so non-interactive preview/apply flows
  can use the same deliberate version-selection contract as interactive prepare
- Tighten `release prepare --version` validation and surface
  suggested-versus-selected version metadata consistently in `release simulate`
- Add `effigy release simulate --version <SEMVER>` so full dry-run previews can
  exercise the same deliberate selected-version contract as non-interactive
  `release prepare` without writing files or state
- Upgrade `effigy release simulate` and `effigy release prepare --plan` with
  richer per-file mutation details and concise inline diff previews for
  supported write mutations
- Add interactive mutation drill-down to plain `effigy release prepare`, so
  Step 2 review can inspect one planned file mutation in detail before apply
- Add interactive drill-down to plain `effigy release execute`, so stale
  warnings and working-tree items can be inspected in detail before approval or
  before a blocked preflight returns failure
- Replace the fixed linear interactive release review flow with compact prepare
  and execute review menus, so operators can jump directly between review
  sections before apply/execute
- Keep interactive release review menus self-describing with a compact command
  legend plus persistent selected-version or stale-acknowledgement summaries,
  so operators can see the active state without re-reading prompt footers
- Mark reviewed sections directly inside interactive release menus and append
  suggested remediation actions to blocked prepare/execute output, so operators
  can track review progress and see the likely next fix path
- Add `effigy release resume` as a dedicated prepared-state recovery command
  that summarizes `.release-prepared.json`, highlights drift since prepare
  time, and can hand operators directly back into interactive execute review
- Add prepared-state source fingerprints to `.release-prepared.json`, so
  `effigy release resume` and `effigy release execute --plan/--yes` can detect
  branch drift, HEAD movement, and changed prepared-file contents since
  prepare time
- Add direct interactive recovery shortcuts to `effigy release resume` and
  `effigy release execute`: operators can now run `gates`, `reprepare`, or
  `discard` from the review flow, and blocked execute preflight exposes the
  same shortcuts before failing
- Add `@env-spec` integration: declarative `.env.schema` files with annotation
  DSL (`@type`, `@required`, `@sensitive`), value expressions (`exec()`,
  `env()`, `${VAR}` templates), type validation, topological dependency
  resolution, and dual environment injection (plain values via shell wrapping,
  secrets via `Command::env()` to avoid `ps` exposure)
- Add `[env_schema]` configuration section in `effigy.toml` with `enabled`,
  `schema` path override, and `exec_timeout` options
- Add `--env-schema <PATH>` task-runtime override so one-off task invocations
  can select a non-default `.env.schema` file without editing `effigy.toml`
- Allow run-array env directives, task-ref expansions, and configured built-in
  test suite env resolution to consume resolved `.env.schema` values for
  internal Effigy planning/runtime behavior
- Add env-schema string constraint annotations (`@min`, `@max`) and regex
  validation via `@pattern`, with task execution now failing before launch when
  resolved values violate those schema rules
- Redact sensitive env-schema validation values from task/runtime error output
  and back `SecretString` with `zeroize::Zeroizing<String>` for stronger
  in-memory secret handling
- Round out the public env-schema library surface with autodetection helpers,
  explicit `resolve_env` / `validate_env` entry points, and `ResolvedEnv`
  export helpers that return `HashMap<String, EnvValue>`
- Validate `[env_schema]` manifest configuration more strictly and add runtime
  coverage for `enabled`, `schema`, and `exec_timeout` behavior
- Extend env-schema secret redaction coverage across JSON-mode runner failures
  and resolved-env debug output so sensitive values stay masked across normal
  Effigy reporting surfaces
- Add roadmaps for Varlock @env-spec integration (025), changelog library and
  Northstar Profile (026), and release orchestration system (027)

### Changed
- Cut over `.github/workflows/release-binaries.yml` to use built-in
  `effigy changelog extract` for GitHub Release notes with the existing
  generated-notes fallback preserved, and refresh the touched GitHub-managed
  action versions used by release/CI/JSON-contract workflows ahead of the
  Node 24 runtime transition

### Fixed
- Align `scripts/check-distribution-metadata.sh` with the actual
  `release-binaries.yml` workflow and current distribution helper scripts, so
  release metadata validation no longer fails on obsolete workflow file names
  during built-in release rehearsals

## [0.2.4] - 2026-03-10

### Added
- Publish `inflatable-cookie/setup-effigy@v1` GitHub Action for CI binary
  installation with caching
- Add ARM Linux (`aarch64-unknown-linux-gnu`) binary to release pipeline and
  Homebrew formula (for AWS Graviton, Docker on Apple Silicon)

## [0.2.3] - 2026-03-10

### Added
- Homebrew formula now supports Linux (Linuxbrew) via `on_linux` block for
  x86_64 binaries

## [0.2.2] - 2026-03-10

### Fixed
- Fix release pipeline failure caused by using `secrets` context in job-level
  `if` condition — `secrets` is only available at step level in GitHub Actions

## [0.2.1] - 2026-03-10

### Added
- Homebrew tap auto-update in release pipeline — formula in
  `inflatable-cookie/homebrew-tap` is updated automatically on each tagged
  release
- JSON contracts CI workflow (`.github/workflows/json-contracts.yml`) now
  active on PRs, pushes to main, and daily schedule
- CHANGELOG-based release notes — GitHub Releases now use entries from
  CHANGELOG.md instead of auto-generated notes
- Install section in README with three channels: Homebrew, prebuilt binary,
  and cargo install from source

### Changed
- Replace ripgrep (`rg`) with POSIX `grep` in all QA and docs-check scripts
  so CI runners work without ripgrep installed
- Remove `.github-bak/` staging directory — all workflows are now active or
  superseded
- Update doc 042 (Homebrew Tap) to reflect prebuilt binary formula approach
- Update doc 049 (Release Protocol) to reflect current active workflow state

### Fixed
- Fix JSON contracts CI failure caused by `rg` not being available on
  ubuntu-latest runners
- Fix stale `.github-bak/` workflow references across documentation

## [0.2.0] - 2026-03-09

### Breaking
- Change process spawn from login shell (`sh -lc`) to non-login shell (`sh -c`)
  across all execution paths. Fixes PATH clobbering on Linux where `/etc/profile`
  unconditionally resets PATH in login shells. Parent process environment is now
  inherited correctly on all platforms.

### Added
- CI workflow (`.github/workflows/ci.yml`) with format, clippy, and test jobs
  on Linux and macOS
- Release binaries workflow (`.github/workflows/release-binaries.yml`) for
  cross-platform binary distribution via GitHub Releases
- Changelog and automated release preparation (`scripts/prepare-release.sh`)

### Changed
- Rename test fixture catalogs from project-specific names (`farmyard`, `dairy`,
  `cream`) to generic names (`catalog_a`, `catalog_b`, `catalog_c`) across all
  test suites, scripts, and documentation
- Use `frontend` in user-facing help text examples instead of project-specific names

### Fixed
- Resolve 5 pre-existing clippy warnings (needless return, vec init-then-push,
  field reassign with default, manual contains)
- fix Rhai `exec::run(..., #{ run_in: "host" })` inside workspace container handoff so host-context `cwd` and `stdin_file` paths are remapped onto the local workspace repo before execution
