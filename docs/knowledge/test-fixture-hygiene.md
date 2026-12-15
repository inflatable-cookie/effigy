# Test fixture ownership

No test helper outlives its test. The suite owns the sweep; a fixture owns only
its own process group.

## The suite sweep

`scripts/oxide-selector.sh` starts `tests/scripts/suite_guard.py` for every
`nextest` and `test` selector. The guard generates one `EFFIGY_TEST_SUITE`
value, exports it to the runner and holds an open marker descriptor that every
descendant inherits, including a daemon that calls `setsid` and a process the
real `effigy` binary launches. Nothing is recorded and nothing is repaired: the
sweep reads live kernel state once.

After the runner ends — passing, failing, killed by the guard's `--timeout`, or
killed with the guard — the guard lists the current user's processes that still
carry the suite (the marker descriptor on macOS, `/proc/<pid>/environ` on
Linux), naming none whose executable is an installed Effigy (`.local-install`).
It sends TERM, waits two seconds, KILLs the survivors, and **fails the
selector**, printing every PID with its command. A leaked process is the one
hard boundary: it fails the run even when the tests passed.

macOS 26 no longer returns another process's environment (`ps -E`, and
`KERN_PROCARGS2` for a PID other than the caller), so the marker descriptor is
the discovery primitive there; the environment marker still reaches every
descendant and is what Linux reads.

The guard clears the suite's own unit: negative controls live in
`crates/effigy-test-support/tests/suite_guard.rs` — a `setsid` child that traps
TERM and HUP and then panics, and a runner killed mid-test. Both require the
failure report to name the child and the child to be gone afterwards.
`test:fixtures:hygiene:guards` runs them.

### The built-in test route

`effigy test` starts its own suite instead of a selector, so it owns the same
sweep in `crates/effigy-builtin/src/test/sweep.rs`: one fresh token per
invocation, the `EFFIGY_TEST_SUITE` environment for Linux, and a marker file
whose descriptor a host suite's own shell opens (`exec 9>>…`) before running.
That prologue matters because the route runs suites through kernel custody,
whose descriptor plan would otherwise drop an inherited marker. After the last
suite, the sweep names, TERMs and then KILLs whatever still carries the suite
and fails the route with the same one-hard-boundary rule. Container suites run
on another host and are not swept. `test:fixtures:hygiene:builtin-sweep` runs
the `run_manifest_task_builtin_test_sweeps_a_leaked_suite_process` proof: a
suite that leaves a process in its own process group, which the route must name
and reap.

The handoff descriptor controls re-exec a fresh test process for each source
slot (11, 3 and 10). Its launcher first moves inherited non-stdio descriptors
above fd 11, preserving suite markers and runner pipes while leaving the
controlled slots available. Each cell then claims only its own source slot.

The workspace guest's exact-version control uses a private child environment.
Changing `EFFIGY_ACTIVE_VERSION` in the shared harness would race concurrent
terminal/context proofs that correctly compare their pinned binary identities.

The remote admission protocol-2 refusal control also uses a private child.
Positive admission fixtures capture their hook under the shared environment
lock and restore it with `EnvGuard` before concurrent remote lifecycle work.
The registration deadline begins after admission setup and stays unchanged.
Both remote fixture allocators capture the scratch parent under that lock.
`shared_process_remote_admission_and_guest_version_inputs_stay_private` runs
all eight admission cases and both guest version/terminal cases together in
one libtest process with eight test threads, requiring all ten receipts.

The shared Compose timeout fixture publishes its PID by rename from a complete
pending file. Its readiness barrier therefore observes a complete identity
before advancing the unchanged controlled deadline.

Container capture fixture clocks bind to their owning thread; capture workers
join explicitly through a shared clock handle. Unlinked calls keep the real
clock, so one fixture's expiry cannot time out a concurrent healthy call.
The descendant timeout proof observes its live recorded child before expiring
the unchanged 200 ms budget; termination/EOF cleanup use real time, and the
original 150 ms disappearance bound is polled instead of slept through.

The nested-pane colour proof gates its adjacent producer instead of sleeping.
It pauses only its own TUI reader, releases the coloured line, observes the
writer's optional style publication, then resumes the reader. Canonical plain
append deliberately precedes that publication; reading the plain fallback in
that interval cannot prove colour loss. The red SGR assertion and the 180-second
fixture and three-second render bounds remain. Standalone producer checks observe bytes before releasing the workload. A
separate non-streaming live-step PTY control retains at least five redraw frames
and escape-byte assertions, independently of label wording.

### The kernel-custody boundary

Kernel custody is an explicit boundary, not a sweep target. A helper started
through `custody::spawn` inherits no suite marker: the payload's descriptor plan
overwrites slots 3 and 4 and closes everything above them, its environment holds
only the custody nonce, and `__kernel-anchor` exists as positive evidence of the
original group identity. Owner death, a settled checkout or a missing state root
does not prove group closure, so nothing here retires on those grounds and
the sweep never signals a custody anchor, supervisor, sentinel or payload.
Contract 052 settlement owns them: it stops workload members only on that
evidence, stops the anchor last, and then releases the shared checkout lease.
What does retire an anchor is the group itself: it stays while any workload
member is live, and once the group has no live member it exits by itself within a
bounded deadline (effigy#520), so an owner killed without settling leaves no
anchor behind. SIGTERM stays the cooperative exit (Q-014), which retires evidence
a harness stopped rather than leaving it to survive indefinitely.
The §12.1 fault drives use that retirement boundary without racing it: each
scenario pins the anchors it spawned (SIGSTOP) for the length of the faulted
run, because a free-running anchor can retire itself within one poll of its
group closing — legitimately, before settlement reaches it — and the required
`AnchorStop`/`AnchorStopped` crossings then miss delivery under shard load
(effigy#618). A stopped anchor is still positive evidence (`Stopped` verifies),
settlement still stops it last by identity, and recovery stops it the same way,
so the pin freezes exactly the boundary the points observe; dropping it
continues the anchors, so an abandoned run still leaves no anchor behind. The
pin checks the launch's own recorded generation immediately before it stops and
records a pid: a bare state observation, like a bare `kill` return, says nothing
once the anchor has retired and the kernel has given its pid to another process
(effigy#678). The check and the signal are separate calls, so a retirement plus
reuse between them is narrowed, not excluded.
A fault drive's run identity is unique per drive, because the journal's custody
nonce is `<run>:<effect sequence>` and the nonce is the only evidence a
non-grouped survivor carries: O1a judges a complete run by the nonce, so one run
has to own it. A fixed identity gave every concurrent drive of a scenario the
same nonce, so a pid one drive wrote to `pids` was, after ordinary pid reuse, a
sibling drive's live process, and O1a named a complete run for a stranger whose
own groups had all reached verified closure (candidate QA 763eb846, effigy#1011).
`fresh_run_epoch` mints the namespace from time, process and a counter, and
`faults::home` gives each drive a fresh one; `id(tag)` stays stable inside a
drive, so a scenario's later request still names the run it started. The filter
`EFFIGY_KERNEL_FAULT_ONLY` narrows a drive to one labelled run and is diagnostic
only: it runs that run and its oracles, and leaves the whole-plan coverage
assertions to an unfiltered drive.
The retained log of candidate QA 763eb846 cannot attribute its pid 75922 to a
sibling drive: it carries only the shard's panic, and the run id it names is the
constant identity every drive of that scenario minted, so the nonce string in it
matched all of them at once. It says nothing about that pid's group membership, and
this task makes no claim about it or about the original run's inventory. The
failing-before proof is the collision control
`a_complete_run_owns_no_process_another_drive_minted`, which reproduces the QA
panic's shape before the identity fix and passes after; a race the evidence shows
is not there has no failing-before form.
The post-recovery witness is
`faults_multi_child_anchor_stop_unknown_recovers_to_a_clean_world`: the QA job
with its second child (spawn sequence 2, the sequence the panic named) blocking on a
named pipe in its own HOME until this process writes a byte at the settle's first
group stop, so no sleep and no load stand in for the QA drive's timing. The child's
marker shows that the release reached it; it does not show the child alive at any
instant of the settle, and nothing is claimed about one. It judges one thing: the
world after recovery. Every custody effect of that run reads `Released`, every
recorded group inventories no live member, every recorded anchor is gone, and O1a
and O1b accept it. That is the whole claim: one replay's post-recovery world carries
no owned survivor; it is not proof that no custody race exists anywhere. It makes no
claim about the order the settle wrote those records in: on the pinned path the
residue is settled by the run's sentinel in another process, where no harness
instrument can see the write order, and that ordering is follow-up work.
A custody receipt or group inventory nobody can read is unproven, never absent. The
driver keeps an unreadable receipt as `Custodied::unreadable`, and a failed group
inventory and an unreadable receipt each make `survivors` name the effect, so O1a
fails rather than pass on evidence it could not read. A recorded effect with no
receipt is exempt only when it reads `Released`, because `custody::settle_effect`
releases every effect that has no receipt except `Unknown` and `Residue`. So once a run
reads `Complete`, a recorded effect without a receipt can only legitimately read
`Released`; any other state means settlement did not resolve it, and O1a fails. The
incomplete-subject scan stays recorded-only, because its residue listing is what
names its survivors. The witness reads the same evidence with `expect`, and three
synthetic controls in the oracle controls module pin all three paths — a complete run
whose effect has no receipt and is not `Released`, an unreadable receipt, and an
unavailable group inventory — without spawning a process. A workload's unreadable
custody nonce stays "not this run's process" on purpose: on macOS a platform binary
hides its environment, which is why lingering workloads exec the custody fixture
instead.
The one pinned proof that has to be positive about its own premise —
`faults_anchor_retirement_delivery_is_pinned_to_settlement` — holds its workload
at the launch's own owner-written stdin until the recorded anchor reads
`Stopped`, then releases it. That workload exit is what makes the pin a premise
rather than a race: a workload that exits as it starts closes its group at once,
so the anchor can retire itself (effigy#520) before a pin runs, and the stop
proof then has nothing of this launch's to observe. The test's first arm keeps
that old premise as an observed control. The source mechanism is that ordering;
the later-stage occurrence of `bounded wait expired: pinned anchor stopped` at
effigy#666 is consistent with it under load, but no retained record identifies
what that run's pin actually reached.
The recovery step's rerun settles on the recovery budget, not the one-second
injected-scenario budget a faulted settle waits out (effigy#618).
Whether a faulted child is stuck is measured by its own progress, not by a
wall clock that also charges it for real work (effigy#955). A `Kill`/`Stall`
child appends one byte per scenario boundary it crosses, and the driver fails
the job only when that counter stands still for the same 60 s the bound always
had; the window restarts when the harness itself has stopped the child for the
stall inspection, so the inspection's own time is never charged to the child.
Measured on an 18-core host at load 30-60, one durable store commit
(`StoreCommitBefore` to `StoreCommitAfter`) took 0.7-1.3 s, and whole
environment jobs progressed for 10-20 s while every step advanced
(`/Volumes/Stash/scratch/effigy/955-audit/env-part-0-progress.log`), so the
whole-run wall bound reported a healthy child as hung.
The probe half of the observe scenario follows the same rule. `probe_process`
gives the *workload* its window, and that window starts at release; setup — the
runtime lock, a cold guard's start, the fork, the spawn barrier and the
registration handshake — rides the caller's observe budget instead. A fork the
scheduler delayed past the workload's 1.5 s window used to fail the trace with
`Unknown(Inconsistent("timed out after 2s during spawn barrier"))` and never
cross `ProbeRegister`, `ProbeBeforeGo`, `ProbeAfterGo` or `ProbeCloseBefore`; it
no longer can, and the window itself is neither spent nor extended
(`probe_setup_delay_never_spends_or_extends_the_workload_window`).
O14's sampler follows the probe's exit instead of judging one instant. The
guard's wake-up after `deadline + grace` belongs to the host scheduler, and the
sampler could only confirm a probe gone between 0.2 ms and 887 ms after that
bound (median 75 ms, p90 553 ms over 167 observations at load 14-63); a later
observation cannot show an earlier exit, so those are upper bounds on the
departure, and the fixed 250 ms sample was never a product promise. The oracle,
the registered deadline, the grace period and the scenario's points,
observations and case set are unchanged. The sampler's own ceiling is 2 s after
that bound — about 2.25 times the worst observation — so a delayed but healthy
guard passes. It is a hung-guard ceiling, not a promptness promise: a guard that
acts 3 s late, or never, leaves a live probe and O14 reports it.
`probe_evidence_follows_the_exit_event_not_one_sampled_instant` pins all three
arms: a 0.4 s late exit is not a survivor, a probe no guard ends fails, and a
probe that exits more than 2 s after the bound still fails.
The six fault shards rotate the starting shard at each traced crossing. With
six fault types, plain modulo assigned every Stall and its parent-side
inspection to one process. Rotation spreads those jobs without changing the
crossing/fault or observation inventory, increasing concurrency, or changing
any deadline. Each shard retains plan order. Whole-job receipts include HOME
preparation, delivery, recovery, oracle checks and HOME cleanup; the parent
checks that every planned job appears exactly once on its assigned shard.
Progress names unfinished work; a missing cost row is unknown, never zero.
Old versus rotated cost sums are a scheduling model using measured jobs,
not a measured speedup, causal timeout repair or proof of runtime closure.
Tom's operator decision `f6d749dc-b601-4e3b-9eca-c17373752e4f` v2
(2026-11-04) admits this coverage-preserving scheduling improvement on that
basis. It supersedes the causal-repair outcome, not the evidence limits in
[review 5770051968](https://github.com/inflatable-cookie/effigy/pull/756#pullrequestreview-5770051968).

The environment handover timeout in QA `80c1ea79-08d2-4465-8371-a3d0e438359c`
at `34999093f5c6c32b71e1770a3f5364c176bd6fb4` remains unexplained
(600.004s). Planner lead `0d76b0ea-5e87-4ec2-9f47-d4f923ecaa07` owns
that residual and subsequent integrated QA; shard balancing does not close it.
Private evidence manifests under `/Volumes/Builds/scratch/effigy/` (that evidence
predates the 2026-11 move to `/Volumes/Stash/scratch/effigy/`) are
`636-handover.jGCpYT/MANIFEST.json` (assignment/cost receipts) and
`636-phase-diagnostic.OwegYV/MANIFEST.json` (the additional original-assignment
diagnostic passed in 400.638s without identifying a causal dependency).
The original QA records remain in `milestone-gateway-bundle-integrated.mm55sff6/`.
A custody group that owes the caller no terminal also gets its own session, so a
suite, a nested task session or a harness census never meets a custody helper of
another run in the session it started.
`custody_deleted_checkout_lease_survives_owner_kill_until_positive_group_closure`
proves the anchor and lease survive deletion until closure; the same test proves
the anchor is gone once settlement completes.

Helpers started any other way — `__kernel-sentinel`, the gateway daemon, the
supervisors, fixture shells — inherit the marker and are swept.

## In-test ownership

`effigy-test-support::process` gives a fixture child its own group and stops
that group (TERM, 300 ms, KILL) on `Drop`. `Drop` runs during unwinding, so a
panic is covered. `OwnedChild::group_closed` reads process states and ignores
zombies, which have exited and hold no fixture resources; `kill(-pgid, 0)` alone
mistakes delayed zombie reaping for a live group member. Output readers still
wait for pipe EOF and the child wait still observes the leader's exit before
this group check. If a live member has closed its pipes but is still exiting,
the helper waits on its kqueue/pidfd exit event before reading the group again;
it uses the existing output deadline. The `parent_exit_guard` is for a fixture
that must outlive a workload but stop when its runner's pipe closes. The
foreign kernel-fault witness owns that pipe, so runner death produces EOF
without polling. This is deliberately the only in-test
mechanism: a ledger, a receipt, a nonce and a pre-exec socket barrier recorded
state the suite now reads from the kernel directly.

The built-in suite sweep also passes its owner PID to host suites. The
deliberate leak fixture uses that PID to stay alive after its workload shell
exits, so the sweep still detects it; if the Effigy runner is killed before
the sweep, the fixture exits once its owner PID disappears. Kernel sentinels
and supervisors instead own a piped stdin channel: closing the owning
`Run`'s writer on settlement or process exit gives their existing EOF path a
bounded lifetime without killing a helper that still owes settlement.

`Fixture` removes its tree on drop, waiting for kernel sentinels first
(`wait_kernel_helpers`), and never follows a symlink inside it. An unreadable
journal is never read as proof that no helper exists: the wait keeps retrying
until its bounded budget and then fails the removal naming the last
observation. A failing kernel proof prints the identities its fixture home still
records before that removal — each workload PID it published and the owner,
supervisor and sentinel of every run in its journal, with the kernel start
identity and process group — so its leftovers are attributable and stoppable by
pid instead of by a host-level search (effigy#962).
`failing_custody_proof_prints_recorded_identities_before_fixture_cleanup` runs
that path through a real failing child proof and stops exactly the pids the
receipt names. A fixture that deliberately makes a store unreadable — a corrupt
`kernel.db`, a schema-less one or a symlink standing in for it — is holding
its own test data, not a HOME that launched kernel helpers, so the test
removes that data before its `Fixture` drops and cleanup settles on the
journal's absence (effigy#550). The observation's own controls pin both
halves: unreadable and untrusted journals are never accepted as settled, and
a readable journal with no recorded helper settles without waiting.

An adapterless listener proof starts plain servers through Effigy, so the
child is a generation Effigy supervises, not the fixture's own. Its state file
records the child's PID with its boot and start identity, and the private
gateway's `gateway.identity` records the daemon the same way.
`tests/gateway_private/fixture_sweep.rs` signals a recorded leader only while it
still holds that identity. A background job in the leader's group is captured
while the leader lives, by its own identity, so it is still stopped after the
leader exits. A group member the sweep never captured is left alone once its
leader is gone: nothing then proves it belongs to the record. A PID reused by
the OS, or a changed boot, is never signalled.

The fixture's `Drop` runs the sweep after the proof's own `container down`, so
an unwinding or unsettled proof is covered. A killed process runs no `Drop`, so
each `AdapterlessSetup` also starts a watchdog: it keeps capturing the fixture's
generations and their group members into `sweep-ledger.json` under the fixture
root while its owner lives, and stops them by identity once the owner is gone,
publishing an exit receipt that names its owner's PID and its own boot/start
identity as its final write. The normal cleanup reads that ledger too. A
settled `down` clears the listener's record, so a member captured before the
stop would otherwise be lost. The interrupted-parent proof
(`managed_host_adapterless_cleanup_stops_survivors_after_an_interrupted_parent`)
runs that path through the real adapterless fixture, and its root removal
follows recorded-generation liveness with two positive waits: the watchdog's
exit receipt, and the same kernel helper settlement `Fixture` removal uses
(`close_root`). The owner's detached host-process supervisor may still owe
its stop report and journal settlement after the watchdog killed the listener
child; recorded liveness proves nothing about such writers, and QA
918de4a0's DirectoryNotEmpty removal shows the gap without naming the racer
(effigy#617).

## Gateway publication and readiness

A managed listener's route is published to the endpoint store before the
gateway daemon consumes it, and its certificate is written before the daemon's
SNI resolver loads it. Both steps are asynchronous, so a proof that reads the
store or the listener state has not proven the proxy serves the route. QA
130acca8 surfaced both observations in real private fixtures: a handshake
answered with the TLS `access_denied` alert rustls sends when the SNI resolver
resolves no certificate, and `503 No Route` while the daemon still served its
previous snapshot. Both are not-ready observations. QA cbef4a23 showed the
certificate half can stay not-ready after the daemon has consumed the route:
the live `/_effigy/routes` view named the domain while HTTPS still answered
`tlsv1 alert access denied` for the whole listener budget, because only the
cert-directory watcher loaded SNI and that notification never arrived. The
daemon now reloads the SNI resolver from the selected private root on the same
route observation that applies the snapshot (effigy#737), so a missed
cert-directory event cannot strand a published TLS route.

The gateway-private probes therefore follow evidence instead of a first probe
or a hidden window. `wait_for_listener_https` and `curl_https` poll through a
handshake the daemon cannot serve yet inside a fixture-owned bound: the caller's
own deadline where it has one, otherwise the 30-second managed-listener bound
that matches the widest readiness window those fixtures declare
(`readiness.timeout_secs`, 20-30 s). It is a fixture bound on asynchronous
daemon consumption, not a production timeout. Only the wanted verified response
ends a wait, and a timeout names the last probe, the last response and the
gateway's own record. The adapterless fixtures first wait for
the daemon's applied publication through `GET /_effigy/routes` on the plain
HTTP proxy `gateway up` reports - the same live snapshot the proxy routes from -
so a store read is never mistaken for consumption. A proof that reads the store
before the daemon applies it, or forces its own snapshot, is testing publication
rather than readiness.

`milestone_130acca8_https_waits_poll_through_a_missing_certificate_and_an_unconsumed_route`
holds each producer behind the wait with the real route snapshot loader, TLS
acceptor and private certificate producer: a certificate the resolver has not
loaded, and a route the consumer has not installed past the five-second window
the fixtures used to assume. Each wait must reach the verified response, and the
same control reads an unpublished route as absent from a real daemon's live view
before the publication appears there.

`milestone_cbef4a23_applied_route_serves_verified_https_from_a_late_certificate`
produces the pair in the selected private root, waits for the daemon's live
route view, then requires a CA/SNI-verified response from that domain and a
TLS refusal for `unknown.host.test`. The crate's `milestone_cbef4a23_`
controls prove the route worker loads that pair without a filesystem event.

A server that double-forks and calls `setsid` has left every recorded process
group, so the generation sweep can never name it. The double-fork proof records
that server's own published PID together with the live boot and start identity
while it is alive, and closes it by that identity both on the success path and
on an unwinding proof, reporting the terminal absence it observed. QA 130acca8
leaked exactly such a server from this fixture when the proof panicked before
its own stop. A PID whose start identity has changed is someone else's and is
left alone; the negative control
`milestone_130acca8_double_fork_server_cleanup_leaves_a_foreign_identity_alone`
pins that.

The container workspace handoff fixtures (the scoped-clone switch, the managed
clone lifecycle) acquire their Linux guest artifact from a private local host
layout: this run's own build hard-linked at `<root>/target/debug/effigy`, with
the co-located guest binary at `<root>/target/debug/guest/<triple>/effigy` and
its `active-version` and `.receipt` sidecars (`release_triple`, `sha256`,
`build_kind=local-install`) beside it, and the artifact source set to `local`.
They no longer seed a release-shaped cache and force `download`: a local Effigy
build refusing the published release as its substitute is product truth
(effigy#701), covered by `artifact_acquisition`. The artifact bytes are never
executed - the private guest adapter stands in for the guest - and the fixture
still exercises the real stack-to-listener switch and its ownership assertions.

## The fixture CLI environment

Fixtures that need a clean CLI environment clear it and copy only their declared
host-tool and runtime inputs. `fixture_environment_command`, managed-matrix case
commands and in-process `clean_fixture_environment` use an allowlist; new
agent, runner or queue variables cannot silently enter a fixture. Fixture-specific
values are supplied explicitly after that boundary. Do not extend a strip list
when a new ambient variable appears.

The product classifier independently handles ordinary ambient settings: values
shorter than eight bytes and signed ASCII decimal integers are not inferred to be
secrets. Schema-declared sensitive values and Effigy-injected secrets keep full
protection at every length, as do aliases containing their bytes (contract 052).
Tests of that boundary construct classification inputs directly, rather than
relying on the test runner's environment.

Native prerequisites remain part of a proof. The planner's ruling for task 812
(2026-11-09, Nucleus question `71b475bca204ee3436eb0a4af8d3c44af8490fd9271fec08d139d3f25793f9ec`)
permits a named prerequisite skip only when `GITHUB_ACTIONS=true` and a probe
positively establishes that distinct loopback aliases or the selected real
Compose backend are unavailable. Other probe errors remain failures. Local and
milestone QA still fail when a prerequisite is missing; supported hosts execute
every original assertion. This is not permission to substitute an adapter for a
native-equivalence assertion.

`hosted_prerequisite_skip` records the exact test, missing prerequisite and
detection in stderr and `GITHUB_STEP_SUMMARY`; failure to publish either record
fails the test. Narrow nextest success-output overrides expose those records in
hosted logs. The author lists every gated test and observed skip in the PR.
Call the helper before clearing a fixture's environment. Runner setup that
could satisfy a prerequisite belongs to a separately approved workflow change.

The disposable Docker command adapters model the production Compose
invocation, including the detached bring-up's `--project-directory
<render-dir>` pin: a value-taking long option is two tokens. An adapter whose
argument parser strands a flag's value silently no-ops its `up`/`down`
branches, which shows up as an activation that reports the primary service
not running after a seemingly successful bring-up.

## Placement

Fixtures live in the run's temporary directory: with `[scratch]` configured
that is the run's directory under `<root>/effigy/` on the Stash drive, so
nothing lands in `/tmp`, `/private/tmp` or `/Users/Shared`. `short_tempdir` and
`Fixture::short_home` stay inside that root and use the caller's prefix when it
fits the Unix socket budget, falling back to the minimal `e` prefix when it does
not. Outside that namespace only the immediate parent is considered; an unusable
root is named instead of falling back to `/tmp` or the internal SSD.

`Fixture::short_home` owns the whole path a fixture binds by absolute pathname,
not just the caller's prefix. A private gateway binds `control.sock` directly in
the fixture home (`barge_gateway::Paths::new(root)`), so the home budget is the
kernel's 103 usable `sun_path` bytes less that `/control.sock` suffix. A root too
deep for the preferred managed-run layout (a `/var/folders/.../T/` selector root)
still holds such a home: the guard shortens the caller's prefix to the longest
head that fits, so no test has to know the limit (effigy#1275, after
`scoped-managed-database-reach` overflowed it in effigy#1274). A root that cannot
hold even the minimal name is refused by name at fixture creation rather than
failing later at bind time. Managed run sockets in a deep home are bound relative
to a verified directory on macOS and Linux; other platforms still require the
short absolute layout.

The vault-validation wrapper (`tests/scripts/vault-validation.sh`) follows
the same budget from the shell side. Its root becomes `HOME` and `TMPDIR`, so
a fixture home inside it owes the same 84-byte root cap: a minimal home plus
`/control.sock` must fit the 103-byte socket budget. The wrapper therefore
creates its root with the minimal `e.XXXXXX` template, the shell form of the
minimal `e` prefix above, inside the run's `TMPDIR`, never outside it. A
descriptive template name spent that budget on the name alone under a long
managed root and every short-home fixture in `test:secrets:callers` was
refused at creation (effigy#1329). `tests/scripts/vault-validation-tests.sh`
is the regression: it pads the managed root to 75 bytes, and again at the
74-byte boundary where no padding component fits, runs the real wrapper, and
proves an actual `control.sock` bind inside a minimal home, isolation,
`OXIDE_POOL` pass-through, and cleanup on success and failure. It runs as the
first step of `test:secrets:callers`.

The recovery fixtures (`builder_fixture`) follow that same root, with
`EFFIGY_RECOVERY_FIXTURE_PARENT` for a confined worker. They used to fall back
to `HOME`, which is unmanaged scratch: a lost volume left one under `/Users/tom`
with its kernel children for 50 minutes (effigy#962). Their Colima guard proof
uses the run's own root for the accepted arm and a nested temp directory for the
refused one, so a fixture root inside the fixed Colima temp roots fails the
proof naming that cause instead of quietly passing. Children a recovery run
starts belong to kernel custody: the fixture waits for the recorded helpers
before removing its tree and refuses to delete a tree a helper still writes, so
no test-side group kill reaches outside a recorded identity.

Committed test and agent scratch rules stay portable: tests write under the
run's `TMPDIR` (or `[scratch].root` in `~/.effigy/config.toml` when configured
on a host), and ad-hoc agent scratch (probes, logs, packets, hand-made
fixtures) gets a root from `barge scratch new --label <what>` and is released
with `barge scratch done <path>`, falling back to the run's `TMPDIR` only when
Barge is not installed. A loose folder made at a drive root, in the home
folder, or directly in a scratch area (on Tom's Mac, `/Volumes/Stash/scratch`)
is a straggler rather than a shortcut; forgotten Barge roots expire on their
own. Machine-specific volume paths live in user config and Nucleus Storage
settings, never in committed repository guidance; dated historical logs,
receipts or decision records stay as written.

Shell harnesses follow the same rule through `${TMPDIR:-/tmp}` `mktemp`
templates; `effigy qa:docs:mktemp` fails a bare `mktemp` or a `/tmp`-shaped
template. A single-quoted literal, a double-quoted mention, and an escaped
dollar-paren or backtick opener are not calls; an unescaped `$(...)` or
backtick substitution inside double quotes is a call and still needs a
`${TMPDIR:-/tmp}` template. The detector is line-local lexical matching of
that subset (eval, aliases, and substitutions that span lines are out of
scope), not a shell parser. `effigy test:qa:static-guards` proves those
diagnostics on an owned synthetic tree, including crate `tests/scripts` and
the guest `mktemp-exempt` annotation; it does not replace the live check.

Live Colima container fixtures stage under `~/.cache` until the `effigy`
profile mounts the host's configured scratch root. The profile's `colima.yaml` has
`mounts: []`, and Effigy writes no mounts, so the change is a host edit that
needs a profile restart. Its gate is Q-016 in `questions.md`; no repository
change can close it.

## Shared-process controls

Controlled capture clocks are local to their test thread. Companion capture or
controller threads enter an explicitly shared clock; unrelated tests keep the
wall clock. One-shot process-global cleanup tests run in their own test process,
and publisher fault hooks belong to the thread that installs them. Preflight
staging hooks are bound to their owned state root, including across the sealing
helper thread; a sibling root must never consume another fixture’s handoff. Follow retry
budget overrides are scoped to the test thread and restored on drop. Proofs of
fixed descriptor numbers or permanently adopted secret grants run their original
assertions in an exact-test child process. Foreground gate controls retain an
unrelated pre-exec fork copy through successful settlement, and separately prove
that an unconfirmed descendant still retains its ancestors’ gates. Dispatch
fixtures own a cleared environment through context capture and final status.

All in-process fixture environment writers use the same reentrant guard. Setup
and bounded read workers retain that ownership until their observations finish.
Start a private server's deadline after acquiring the fixture environment, so
waiting for another fixture cannot consume its serving budget. FIFO timeout
fixtures release their owned writer and replace the FIFO after the assertion;
the fragment deadline proof waits for actual read completion before teardown.

Local submodule fixtures scope `GIT_ALLOW_PROTOCOL=file` under the shared
environment guard, restoring inherited policy afterward. Fake container
lifecycle proofs omit unrelated fixed host publications; their real health
listeners use OS-assigned ports. Status-contract fixtures retain the explicit
port declarations they assert. A shared CLI cohort exercises those lifecycle
proofs together and retains the JSON failure and private backend call logs.

The detached exit-141 writer waits for the returned caller to acknowledge its
reaped client, then counts real writes at its original cadence. A fixed runtime
does not imply a minimum number of writes on a loaded host. The proof retains
its regular-file, no-SIGPIPE, write-count, elapsed-time and cleanup assertions.
Terminal redaction fixtures wait for verified group closure and complete capture
after leader exit before reading their final sink bytes. Leader exit alone does
not prove the final PTY read or redactor flush has happened.
A scratch-retention proof reads the allocated scratch scope directly and asserts
that it has no kernel process effects before abandonment. Subprocess TMPDIR
delivery and custody recovery have their own controls: recording a leader exit
and discarding live custody does not prove recoverable group closure.

An admission hook that tests EOF after report delivery consumes and records that
complete frame before exiting without acknowledgement. Immediate exit races the
decision poll, frame write and EOF read, so it cannot select one error branch.

Umask proofs run in exact-test child processes: restoring the old mask does not
protect another thread that creates a file during the mutation. Trusted unit
fixtures establish and assert their directory/file permissions before testing a
stale executable, so an unsafe directory cannot select an earlier refusal.

A fixture that stands in for private state writes it 0600, and the directories
it creates itself 0700, whatever the process umask is
(`effigy_test_support::write_private_fixture`). `effigy qa:fixtures:umask` is
the route that holds this: it re-runs the custody, object, publication,
serving-host, environment and test-support fixture families under umask 0002,
0027 and 0077, so a fixture leaning on the ambient mask fails on any host
rather than only under a Linux native run. It is host umask coverage and never
a substitute for native Linux qualification.

Recorded-generation closure requires positive absence, zombie state or an
identity mismatch. An unknown identity or state stays unresolved within the
fixture's existing wait bound; repeated failed observations do not prove closure.

## Kernel fault fixtures

The kernel fault-injection sweep is no longer an exception: it runs in the
run's temp root like every other fixture. The kernel fault selectors are its
proof on the scratch volume.

The adapterless republication fixture holds its initial serving phase until
verified HTTPS succeeds, then keeps the port closed until route withdrawal and
listener state agree. A private control connection releases each phase; elapsed
server uptime does not schedule the outage. Same-child/generation/address
assertions and the real three-miss probes remain. This is owned fixture ordering
proof, not a reconstruction of historical QA scheduling or native qualification.

The producer-ordering discriminator shares that fixture's Python HTTPServer
source and parks the initial HTTP consumer at outage admission. For the original
input, an observer pauses the producer after its real three-second timer and
socket close, before the 25-second recovery wait: the first connection refuses.
For the fixed input, admission reports before waiting for the consumer's release,
so the same consumer receives the expected body. The observer selects a legal
thread ordering, not a historical schedule. The lifecycle case separately keeps
verified HTTPS and route/child/generation/address assertions.

## Bundle import deadline proof

`bundle_pins::first_legacy_cli_plan_finishes_without_waiting_for_sentinel_readiness`
runs the first real CLI plan in a fresh fixture with the original eight-second
limit. With `fault-injection` only, `EFFIGY_TEST_BUNDLE_SENTINEL` can select a
wrapper inside that fixture's canonical private HOME. Ordinary builds contain
no override and always use their own executable.

The wrapper blocks before the real sentinel acknowledges readiness; it is
released only after the CLI returns or reaches its unchanged deadline. The
fixture records the CLI and helper start identities, stops and waits its own CLI
group on timeout, then verifies helper quiescence before removing its root.
Unproved quiescence fails and retains the fixture. Import must finish without
starting a helper; acquisition controls still require real custody and Git's
expected absent-remote error. The controlled first-call failure establishes a
causal source path, not the schedule of an earlier QA occurrence.

Run this case through `test:focused` with `--features fault-injection` and its
exact test filter. `lint:bundle:deadline-proof` covers that feature's targets;
the ordinary bundle controls also run without the feature.

Worktree archive controls use private synthetic scratch roots and retain the explicit archive-base and fixture override routes. They must not probe or move real host archives.

## Test scheduling

Nextest's default suite runs up to four cold-start fixtures at once in the
`cold-start` group; their private roots and listeners keep those fixtures
independent. The durable supervisor matrix retains its own single-writer
`journal-matrix` group. All managed-host gateway listener fixtures share the
default suite's cold-start group, including terminal readiness failure. Focused
exposure checks use the same group with a one-test cap. Neither class reserves
every runner thread; activation deadlines and assertions remain unchanged.

Hosted nextest runs use four hash partitions on each operating system. Shared-
process CI replays two ambient-state cohorts per OS through
`scripts/ci-shared-process.py`: `library-ambient` and the whole `gateway_private`
binary. Tom approved this narrowing on 2026-11-10 (effigy#881). Normal nextest
retains every workspace test; its first shard also runs doc tests on each OS.
Both shared-process jobs compile all workspace targets, including examples,
with identical build/execution selections to preserve feature unification.
Cargo retains each package's runtime cwd/environment. Hosted jobs omit debug
symbols, retaining default debug assertions and optimization levels.

`tests/ambient-state-filters.txt` owns `library-ambient`: the ambient guard
regressions plus explicit cwd, environment, descriptor and umask families.
Both the partitioner and `shared_process_ambient_guard_regressions` read this
list. The partitioner checks the real compiled library's ambient selection and
its nextest-only remainder are disjoint and complete, including ignored names,
and rejects stale filters. `test:ci:inventory` lists every compiled workspace
test without running bodies; `test:ci:scheduling` covers missing, overlapping,
misrouted and duplicate names. The real `test:ci:partitioner` fixture proves
example compilation, inventory without execution, workspace feature unification
and selective replay. Unknown executable paths fail closed; new compiled targets
remain inventoried and covered by normal nextest without joining ambient replay.

The ambient cohort excludes its outer harness to avoid recursion. Generic
EnvGuard fixtures remain covered by normal nextest; exhaustive EnvGuard
membership is not required (planner ruling, 2026-11-11, Nucleus question
`15ae13e406d020a52000e67fc4d17d4a0d6f86b5b128a30985aff9c0b0ddbec9`).
The deferral cwd fixture uses the common reentrant guard and owned scratch to
coordinate with other guarded library fixtures. The release-sidecar producer
also holds that guard while launching its checksum script, so a concurrent PATH
fixture cannot hide `bash`. Libtest concurrency, ignored
status, assertions and deadlines remain unchanged; the focused ambient harness
uses eight threads. Release retains full unpartitioned `cargo test --workspace`;
local QA retains full unpartitioned nextest.

The healthy headless lifecycle fixture retains its 35-second cold engine start,
but its host window now ends when status positively reports both exec children
exited zero, rather than waiting 60 seconds on each activation. The cold-start
regression, immediate reuse, permission preparation and final cleanup assertions
are unchanged.

Workspace-client fixture contexts and peer replies reuse one observation of
their immutable compiled executable while the active-version input is unchanged.
Changed version inputs call the real observer again, keeping its wire-version
format authoritative rather than reconstructing that version in a fixture. Rehashing that
same file for each context, live-run record and peer response inflated every
matrix cell. Production dispatch still calls the real binary observer, and the
version/digest mismatch controls retain their original assertions.

Planner ruling (2026-11-10, Nucleus question
`6c7a912f7c11c5b27ef562003add8ffc14d8190764a15a73be32ece9c94ba199`)
assigns the fixture regressions exposed by integrating task 830 to task 814.
Guest adapters must model successful optional reads as `P\n` plus bytes or
`A\n` for absence, including hashes and links, and create selector parents
inside their private guest tree. The staged-source preflight models an existing
non-temporary mount without writing there: a sibling under `/tmp` cannot prove
the positive path. Fake volume inspection must also model Compose's default
project-scoped names for mask volumes. These fixture repairs retain every
assertion and deadline; they do not change production behavior.

Provisioning-guest fixtures take the existing reentrant environment lock before
allocating temporary paths, including standalone guest homes and staged files.
Taking it only later in `EnvGuard` can allocate beneath a concurrent builder
fixture's TMPDIR; that fixture then removes the still-needed checkout when its
own test ends. The lock protects allocation, not a larger runner reservation.

The serving-supervisor closure proof binds a distinct loopback client source
port while its listener is still live, then retains the original TCP-refusal
assertion after settlement. An unbound connect to a retired ephemeral port can
self-connect on Linux if its automatically chosen source is the destination.
The hosted failure did not record peer addresses, so that occurrence's cause
is unproven; the bound probe removes this false-positive path without accepting
an open listener or changing the production shutdown path.

The queued-resize lifetime proof releases its owning row from inside the fake
writer's first full resize attempt, then opens the handle. Its receipt replaces
the fixed sleep: the next pump turn must re-read the released row before any
effect. Releasing from the parent and then opening the handle could instead
race a turn that had already observed a live row. The original no-geometry,
retirement and post-retirement assertions and existing wait bounds remain.

A five-iteration census (effigy#998) ran the whole suite five times with a
second full suite beside it, plus sixteen nice-19 CPU hogs for the first ten
minutes, and recorded every failure and whether it also passes alone. Two
classes came out of it, and only the first is a test-timing defect. Timing
bounds a loaded host spent on work that is not the behaviour under test now
follow one of two rules. A wait for an event keeps its floor on a quiet host
and stretches with measured load through the shared helper, so the peer's
end-of-file, a spawned sentinel and the fixture's own record keep their
original numbers instead of the scheduler's. A budget that is the behaviour
under test and also a product promise is neither moved nor handed extra room:
the container settlement budget stays 700ms even though one settle-store commit
measured 0.7-1.3s at load 30-60 (effigy#955). The proof that the settle starts
its own budget therefore moves the deterministic monotonic clock past that
budget and then *holds its reading still* for the settle, so the settle's own
commit cannot spend the budget it must receive in full, while a settle that
inherited the activation's deadline is still spent at the held reading
(`an_interrupted_activation_settles_without_another_effect`). An offset alone is
not enough: it moves with the real clock, so only a held reading keeps real time
out of the result (`freeze_clock_for_tests` in effigy-core, `#[doc(hidden)]` and
inert in production). The test also asserts the reading did not move across the
settle, so the mechanism is checked rather than assumed. nextest gives each test
its own process, so the seam reaches nothing else. Its sibling,
`settlements_start_their_own_budget_after_slow_or_failed_activations`, keeps
`main`'s wall clock and reports the miss a loaded host causes. The same rule
replaces the run lookup's host-sensitive promptness bounds with structural
proofs (`tests/cli_integration/run_control_cli.rs`): a pending SQLite write transaction stays
open through `effigy runs`, and fifty configured peers include damaged
journals while local and peer-key lookups retain their ownership assertions.
The two invoked run-deadline ceilings remain at their original numbers,
measurement and failures. A host slow enough to miss them reports a miss
(planner ruling, 2026-11-15, after reviews 5911198438 and 5911236644), and the
doubled-suite tail those misses belong to is tracked separately. A fixture's
own guard that is not a product promise may still keep its floor and stretch
with measured load, as the observation window's 900ms floor does. Fixture
state that a second process can collide on is isolated rather than waited out:
the listener fixtures seed their port probe with a per-process nonce, the
checkout-scoped run lock is waited for like any other caller, and the
hypervisor-dependent dependent-replacement proof reports the phase it is in,
because the suite's slow timeout is a silence bound and not a runtime bound.
The one class this census does not own is running two builds of one checkout at
once: the `builder_recovery` proofs read the checkout's uplifted host-binary
identity, which each concurrent build necessarily rewrites through the shared
profile links, so they run outside a doubled suite.

## Custody descriptor remapping (effigy#814)

The hosted macOS core cohort exposed a missing secret grant in
`run_manifest_task_required_secrets_generate_missing_key_in_existing_vault`
(PR #884, job 129663652328). Its source descriptor was not recorded, so the
exact cause of that occurrence remains unproven. A bounded production custody
control independently proved the descriptor-plan defect: the source-11 control
preserved its payload, but source 3 delivered empty bytes after a successful
child exit and complete settlement. The startup barrier replaced descriptor 3
before custody copied that handoff source into slot 11.

Planner continuation `e10ce6da0f5bf7f65e13a50e21e155ef26ef46b9f0d79bc430e1fdca6526d81c`
authorizes the bounded production repair in task 814. Before fork, every source
used by the child's `dup2` plan is copied with `F_DUPFD_CLOEXEC` above slot 11,
the highest destination. No destination can overwrite a source still needed.
The existing child sweep closes the temporary copies; parent RAII closes its
copies on return or error. Stdio, startup barrier/status, anchor, cleanup pin
and handoff retain their existing targets and meanings.

The isolated regression retains sources 11 and 3 and adds source 10, covering
handoff, startup-barrier and cleanup-pin target aliases. Each cell uses a fresh
test process, since kernel signal descriptors persist for that process's lifetime. Only descriptors
the cell claimed are replaced. The original payload and child-exit assertions
and settlement requirements remain; ordinary custody terminal tests cover
copies of the harness-owned standard descriptors.

The workspace lifetime integration proof checks the contract's exact causes:
owner EOF settles as `OwnerLost`, while the detached owner stays live until an
explicit `Requested` stop. Its foreign/resolved-stop cells must not mask owner
loss as a requested stop. The production cause mapping is unchanged.

Deploy fixtures invoke their in-process command under the shared environment
lock. Provider phases set temporary context/report variables under a private
production lock; that lock alone does not exclude test fixtures that scrub the
ambient environment. The Linux core cohort exposed a missing provider-report
variable during a pinned-cache status observation. A direct concurrency control
holds the ambient scrubber guard, observes the provider worker queued behind it,
then restores the environment and requires a valid provider plan. No preview,
offline-cache or provider-report assertion is relaxed.

The dependent-replacement gateway proof uses `fixture_listener_address` for its
dependent listener, outside the OS client ephemeral range. A hosted Linux start
was refused because that listener's reserved port already answered before its
child existed; the log did not record the peer identity, so its precise cause
is unproven. The bounded address avoids client traffic taking the dependent's
port. Every app still uses `:0`, preserving automatic allocation in all three
scopes and both text/JSON fronts. Dependency generation, route replacement,
foreign identity, restart-port retention and scope teardown assertions remain.
Startup failures in this proof and the leader-exit proof snapshot listener
owners (`lsof`/`ss`), Linux owner working directories and the owned listener
records before cleanup. An occupied-port refusal alone does not identify a
foreign listener, self-connect or another generation; retain those facts before
assigning a cause.

Functional bootstrap-command fixtures acquire the same clean environment guard
before root allocation, Git setup or bootstrap invocation, as the failing-setup
fixture already did. Hosted shared-process execution caught a Git reader using
a prerequisite fixture's deleted fake-Git path. Hold the guard across the whole
functional case, preserving every selector, plan/schema and failure assertion.

Managed invalid-definition and invalid-reference matrices likewise acquire a
clean environment guard before fixture setup and validation. Their expected
manifest errors must not observe the headless retirement proof's temporary
`EFFIGY_MANAGED_STREAM` flag. The retirement proof keeps all three values and
its before-effects assertions; every matrix cell and expected error stays.

## Checked probe terminal readiness

The checked-pause probe control releases its held observer only after the OS
positively reports the still-unreaped leader as a zombie. On macOS, identity
absence can precede that terminal state; it proves neither waitability nor
what the observer's next `waitid(WNOWAIT)` will return. Other descendants still
require absence, while cleanup retains its existing closure predicate. The
fixture's five-second observation bound, 1200 ms probe deadline, three-second
O14 assertion and terminal-result assertions remain unchanged. A controlled
sequence covers absent, unknown, active and stopped observations before the
positive zombie state; none may release the observer.

The Bun watcher cold-start and simulated-interrupt controls run in private
children. Installing the watcher is irreversible process-wide state, and the
cold-start assertion must not observe a sibling's installation. Both original
assertion sets remain; the child harness requires one actual passing case.
`test:deps:shared-process` runs the complete dependency library with eight
libtest threads to retain its shared-process coverage.

Planner ruling `8f2c4183773f8836bd196fc20baf2f63018c6ffdbf7e105d96a769bbacbca7e6`
keeps both feedback planes after approved task 835: streaming producers must
publish bytes before completion; a separate non-streaming live-step fixture
still proves five animated redraws and escape bytes. The pane/plain/JSON/width
assertions remain. Hosted `Lint & format` also executes the real partitioner
fixture so independent proof owns only disposable runner fixtures.

`test:kernel:probe:load` repeats the unchanged checked-pause case twenty times
under up to twelve owned CPU workers. Admission precedes the load, workers
self-expire after five minutes, and the driver stops and reaps only its recorded
PIDs before removing its own fixture. Every iteration requires a passing exact
case and live load workers; probe assertions and deadlines are unchanged.
