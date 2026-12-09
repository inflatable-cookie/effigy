# Cargo routes

Status: active. Owner: this file. Guarded by `effigy qa:docs:cargo-routes`.

Every Effigy route that runs Cargo is exactly one of:

- **transitioned** — it runs through `oxide`, through
  `scripts/oxide-selector.sh` where it is a selector;
- **pending one-use** — labelled *one-use workspace*, left on Cargo until
  Oxide ships one-use workspace support, because it builds a private
  one-shot workspace with its own `CARGO_TARGET_DIR`;
- **genuine exception** — stays on Cargo, with one reason.

"Transitioned" is the default and needs no row here. The drift selector
`effigy qa:docs:cargo-routes` (`scripts/check-cargo-routes.py`, part of
`qa:docs`) fails on a plain-`cargo` command word in a catalog route or a route
script that this file does not record, and fails on a row whose route no
longer runs plain Cargo. Comments, `cargo-*` binaries, `$CARGO`,
`EFFIGY_OXIDE_ESCAPE=cargo` and a `scripts/oxide-selector.sh exec -- <tool>`
route (the nested `cargo` word belongs to the tool Oxide leases) are not
routes and never need a row. `effigy test:qa:static-guards` proves those
diagnostics on an owned synthetic tree; it does not replace the live check.

## Transitioned routes

- Ordinary build, check, clippy, test, nextest and format selectors call
  `sh scripts/oxide-selector.sh <cargo subcommand> …`. The script owns the two
  escapes: `EFFIGY_OXIDE_ESCAPE=cargo effigy <selector>` runs the whole
  selector as plain Cargo, and `GITHUB_ACTIONS=true` does the same on hosted
  runners that have no Oxide. A local run without `oxide` fails loudly and
  names the escape; it never falls back silently. No selector has a
  plain-Cargo sibling task: the whole-selector escape is the only one.
- The built-in test command routes a detected Rust suite the same way:
  `effigy test` runs `oxide nextest run …` (or `oxide test …` for the
  `cargo test` fallback) when `oxide pool describe --json` answers
  `oxide.pool.describe/1`, and plain Cargo otherwise. `EFFIGY_OXIDE_ESCAPE=cargo`
  and a host without `oxide` keep the plain-Cargo route; a present but unusable
  `oxide` fails the run naming the escape. Container-runtime targets and
  `[test.runners]` overrides keep their own command. See
  [contract 038](../knowledge/contracts/038-unified-test-orchestration-contract.md#host-cargo-route).
- The same script owns the private-HOME pool pass-through: when `OXIDE_POOL` is
  unset and `$HOME` is not the account's real home, it resolves the real pool
  from `oxide status` under that home and exports `OXIDE_POOL` before
  `exec oxide`. A review or fixture harness can therefore set a temporary HOME
  without creating a cold pool under it (3.3-3.8 GB per run on the internal
  SSD). It covers every selector and the `exec -- <tool>` route; an unresolved
  pool warns once, naming `OXIDE_POOL`, and the run continues.
- Custom Cargo profiles reach Cargo through the tool: `cargo nextest run
  --cargo-profile <name>` passes through unchanged, and a *modelled* command
  with a custom profile (`cargo test --profile <name>`, `cargo build --profile
  <name>`) runs as `oxide exec -- cargo …`, because Oxide's modelled commands
  own `--profile` and accept only `quick`, `debug` and `release`.
- A tool that runs Cargo itself (the fixture-hygiene and vault-validation
  wrappers) runs as `oxide exec -- <tool> …`: Oxide leases the slot and
  exports the storage environment, and the tool's own `cargo` word stays
  literal.
- Final outputs stay in `<workspace>/target/<profile>/` whatever pool holds
  the intermediates, so a route may keep reading `target/debug/effigy`.
- `install:local` builds this checkout's optimized release binary through
  `oxide build --release --bin effigy` and installs the exact release binary
  Oxide uplifts to `target/release/effigy`; a missing release output fails
  instead of falling back to another profile or to Cargo. In parallel it builds
  the selected Linux guests through Oxide and activates them beside the host.
  `install:local:linux` builds and activates guests without rebuilding the host;
  `EFFIGY_INSTALL_LINUX_TARGETS` selects supported triples or `off`.
  `EFFIGY_OXIDE_ESCAPE=cargo effigy install:local` runs the same build as plain
  Cargo and produces the same `target/release/effigy`. Signing the activated
  copy (guide 010) runs after that build, through `scripts/local-codesign.sh`,
  and runs no Cargo command.
- `test:install:local` runs the installer's private fixture suite. The fixture
  builds the driver through the same selector and then stubs `oxide` inside the
  fixture, so the suite exercises release-artifact selection without a real
  release build. It also stubs `security` and `codesign` against a private
  keychain file, so identity selection, provisioning and signing are exercised
  without reading or writing the host keychain; `openssl` is real, so the
  identity the stub imports is the certificate the script generated.
  `EFFIGY_OXIDE_ESCAPE=cargo effigy test:install:local` runs it as plain Cargo.
- The scan covers every repository-relative script path a catalog route names,
  including a crate-owned one
  (`crates/effigy-kernel/tests/scripts/linux-custody.sh`); `./scripts/x.sh` and
  `scripts/x.sh` are one route.
- Rule-2 repair: a test that found a sibling binary by walking up from
  `current_exe()` now resolves `$CARGO_TARGET_DIR/<profile>/` first and keeps
  the sibling path as the fallback, because Cargo's build directory lives in
  Oxide's shared slot. See `crates/effigy-kernel/src/fixture.rs`.

## Recorded routes

| Route | Kind | Rule | Reason |
| --- | --- | --- | --- |
| `scripts/build-local-linux-guest.rhai` | transitioned | — | Guest builds use the Oxide selector; the Cargo escape omits Oxide-only cross-build options. |
| `scripts/oxide-selector.sh` | transitioned | — | The one place that spells a plain Cargo command: it owns the `EFFIGY_OXIDE_ESCAPE=cargo` and `GITHUB_ACTIONS=true` escapes and the private-HOME `OXIDE_POOL` pass-through for every routed selector. |
| `release.gates.format` | genuine exception | 8 | `config/release.toml` stays on Cargo until formal v0.15: release workflow callers, and hosted runners have no Oxide. |
| `release.gates.test` | genuine exception | 8 | Release gate uses the hosted CI nextest configuration for process isolation, followed by Cargo doc tests. Hosted runners have no Oxide. |
| `release.gates.qa` | genuine exception | 8 | Same: `config/release.toml` gate caller. |
| `release.gates.build` | genuine exception | 8 | Same: `config/release.toml` gate caller. |
| `release.gates.smoke` | genuine exception | 8 | Same: `config/release.toml` gate caller. |
| `scripts/release/checks.sh` | genuine exception | 8 | Release check caller: it proves `cargo install --git … --tag` of the released binary, which is Cargo's own install surface. |
| `scripts/build-linux-workspace-artifact.rhai` | genuine exception | 8 | Tier 4 container fallback: when native and Oxide cross-build tiers are unavailable, the Linux release artifact is built inside the release container with a container-local `CARGO_TARGET_DIR`. |
| `scripts/worktree-lifecycle.sh` | genuine exception | 8 | Paseo worktree setup/teardown hook (a warm-merge-style hook) pins `CARGO_TARGET_DIR=target/worktree-hooks` so `CARGO_TARGET_DIR` and `.cargo/config.toml` cannot move the staged binary between the two shells. |
| `scripts/test_hygiene_guards.py` | genuine exception | 8 | Cargo is the subject: owned synthetic-tree proofs of the Cargo-route detector; every `cargo` word is a fixture string or assertion, and the cases run the copied detector rather than Cargo. |
| `tests/scripts/worktree-lifecycle-hooks.sh` | genuine exception | 8 | Cargo is the subject: every case runs against a stub `cargo` that records the pinned target directory and the arguments. |
| `tests/scripts/install-local-bin.sh` | genuine exception | 8 | Cargo is the subject: a stub `cargo` records and refuses any fallback so the fixture can prove `install:local` uses the Oxide-routed release build, and the assertions name that stub. |
| `tests/scripts/assurance-boundary-tests.sh` | genuine exception | 8 | Cargo is the subject: `cargo nextest list --message-format json` is the membership oracle the proof asserts against. |
| `crates/effigy-kernel/tests/scripts/linux-custody.sh` | genuine exception | 8 | Container/VM guest build: eight `test:kernel:*:linux` and `proof:runtime-*:linux` routes run this script, which builds and runs `cargo test`/`build`/`clippy`/`nextest` inside a disposable Colima VM with a VM-local `CARGO_TARGET_DIR`. One route uses its `task-engine` mode for the root task-engine kill matrix (`test:task-engine:kill-matrix:linux`). |
| `tests/scripts/container-render-consumers.py` | pending one-use | 7 | One-use workspace: it copies the tree into a fresh fixture, sets its own `CARGO_TARGET_DIR`, and writes fixture `effigy.toml` routes that build a baseline example. Waits on Oxide one-use workspace support. |
| `tests/scripts/sequence-consumer-baseline.py` | pending one-use | 7 | One-use workspace: it extracts a commit into a private fixture checkout and builds `--profile discovery-proof` there with its own `CARGO_TARGET_DIR`. Waits on Oxide one-use workspace support. |

## Vault-backed Linux proof build

A native Linux proof packet never assumes the guest toolchain: it records the
guest's actual tools before any source transfer or privileged step. This is a
deliberate proof-build exception, not a Mac selector route: the guest VM and
its build output live on Vault, and the build does not write to the Mac's
internal SSD. The host Oxide rule is unchanged.

Each packet records, from inside the disposable guest and before moving any
source:

- the VM and snapshot identity (the Parallels Ubuntu arm64 VM and its
  `clean-base` snapshot);
- the actual toolchain: `cargo --version`, `rustc --version`, and
  `oxide --version` or its recorded absence;
- a non-mutating entry rehearsal: version probes only, which transfer no
  source, install nothing and change no guest state.

Routing follows the record, not the assumption. Require `oxide --version`
only when the pinned guest image actually contains Oxide; then normal
selector routing through Oxide applies. When the guest has no Oxide — as both
named snapshots showed in the #476 r2/r3 windows, which stopped before source
transfer — the packet names the repository-sanctioned
`EFFIGY_OXIDE_ESCAPE=cargo effigy <selector>` for that disposable guest and
that exact selector, with the recorded need (guest without Oxide). A guest
whose toolchain record contradicts the packet stops before source transfer.
Never install Oxide in the guest to satisfy the check, never add a blanket
Cargo fallback, and never add a host plain-Cargo route.

Record the source commit and built binary checksum with each Linux proof. The
release workflow is separate and is not invoked for this build.

## Host note: permanent-drive outputs and multi-step runs

With Oxide's permanent-drive placement (`target` is a link to the build
volume), a multi-step Effigy task whose first step rebuilds `effigy` admits its
next step from whatever binary the path names; a state root on another volume
is irrelevant. This is host state, not routing. The routes that used to expose
cross-volume pinning are `proof:containers:isolated-mount-points`,
`test:containers:generations:cli` and
`test:containers:generations:consumers`; they are the ones to re-check on a
host that links `target` to another volume.

## Dogfood findings for the Oxide owner

- **Custom profiles on modelled commands.** `cargo test --profile
  discovery-proof` and `cargo build --profile discovery-proof` cannot move as
  written: `oxide test` and `oxide build` consume `--profile` and accept only
  `quick`, `debug` and `release`. Effigy routes those two through
  `oxide exec -- cargo …`, which works, but a first-class answer (pass an
  unlisted Cargo profile through, or name it in the refusal) would remove the
  workaround.

### Task 829 interactive guest bootstrap

Planner answer `ee843c6e0dada82e0dcefc89203d23ec1bb648218b702048ee1956df0d3fba42`
(2026-11-09) confirms the existing guest-without-Oxide route for interactive
exploration on VM `433c9e5b-c7b9-469f-9633-24b4addcd3b5`. The installed-host
Oxide source pin `e68c8f3c…` cannot compile natively: its pinned Barge dependency
emits a compile error because its Linux OS layer is absent. No guest Oxide was
installed. `build:qualification:linux-native` runs on the installed host Effigy,
transfers a commit-bound current-main bundle over pinned private SSH, then calls
that guest source's `scripts/oxide-selector.sh build --locked --bin effigy` with
`EFFIGY_OXIDE_ESCAPE=cargo`. The exact need is the observed absence of guest
Oxide. Subsequent guest builds use native Effigy selectors with the same named
need. Outputs remain on the guest's native filesystem in the Stash-backed VM;
no host Cargo command or silent fallback is introduced. A newly present Oxide
refuses this bootstrap until the route is rebound. This grants no native proof
or release credit and does not alter host placement rules.

The `build:qualification:linux-native` selector is retired with the #531
packet (effigy#1056); this dated answer stays as the record of that route.

The native GNU producer uses the same guest-only route through a native Effigy
skill selector and `scripts/oxide-selector.sh zigbuild --locked --release --bin
effigy --target aarch64-unknown-linux-gnu.2.31`. Its tools and linker cache live in
the owned guest, with a private stable build HOME under its toolchain. The local task overlay
selects this producer explicitly; it is not a Colima recipe receipt or a host
Cargo fallback. Native test-input builds likewise use guest Effigy selectors;
the session selector executes their pinned prebuilt nextest binaries.

## Hosted binary partitioner

`scripts/ci-shared-process.py` drives Cargo directly on hosted CI, where Oxide
is unavailable. The local inventory-only selector leases this driver through
`oxide exec`; it builds and lists tests without executing their bodies. Both ambient
cohorts build all workspace targets with the same feature selection, including
examples; only ambient library tests and the gateway binary replay. The root
library inventory checks the ambient selection and its nextest-only complement.
Normal CI retains doc tests on each OS. Local selectors continue to use Oxide. Unit controls
mock subprocess calls and do not build or execute Cargo.

| Route | Rule | Reason |
| --- | --- | --- |
| `scripts/ci-shared-process.py` | genuine exception | Hosted driver has no Oxide; local inventory runs it under `oxide exec`. |
