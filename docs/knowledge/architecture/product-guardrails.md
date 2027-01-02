# Effigy Product Guardrails

Effigy is an operator-first task runner and automation surface.

These guardrails define what must stay true while the product expands.

## Product Guardrails

- Keep one stable operator entry surface. New capability should strengthen
  `effigy` as the obvious place to ask for work instead of reopening wrapper
  sprawl or repo-local folklore.
- Keep capabilities in core when Effigy owns deterministic routing, planning,
  lifecycle, safety, or transaction semantics. Façade reachability alone does
  not transfer provider or consumer implementation ownership into core.
- Organize the operator surface by job while preserving direct ergonomic
  shortcuts. Grouping does not imply deprecation or removal.
- Prefer built-ins and manifest contracts over ad hoc shell orchestration when
  the workflow is broadly reusable.
- Do not hide meaningful state behind machine-global config when repo-local or
  cwd-relative behavior can stay explicit.
- Favor deterministic routing, explainability, and failure clarity over clever
  fallback behavior.
- Keep JSON and text output aligned to the same underlying facts; machine
  safety is not a second-class mode.
- Do not let release, bootstrap, or validation flows drift into opaque
  side-channel scripts when Effigy can own the surface directly.
- Keep consumer-repo adoption honest. If a repo needs more structure, improve
  the Effigy contract or docs rather than teaching more folklore.
- Treat polish or verification work as real product work only when it changes
  adoption confidence, operator clarity, or release readiness. Avoid endless
  “one more pass” churn.

## Human-Facing Feedback

Tom confirmed on 2026-10-27 (Q-017) that the full feedback behavior below is
a v0.15 release gate across every command plane. Earlier foundation and
command-plane batches do not waive exact-candidate coverage.

Tom, 2026-10-24: "We need much better human facing feedback in all command
planes in effigy - asynchronous spinners with a short label that says what is
happening as it happens, and error messages that actually describe what is
wrong." This followed an `effigy dev` that sat for four minutes and then
reported only `run refused: Interrupted(TimedOut { phase: "settle", … })`,
when the real cause was two named services failing their health checks.

- **Producers stream their own output live; spinners are for silent waits.**
  On a terminal, builds, installs and script steps print one short header,
  their live output, then a success or failure line with duration. Keep JSON,
  piped and managed-pane output unchanged. Tom, 2026-11-10, watching the Linux
  artifact build behind a bare spinner: "I think it would be better to still
  show that output so you know what it's actually doing rather than hiding it
  behind a spinner".

- **A producer's live output on a terminal is bounded.** Tom, 2026-11-12,
  watching `effigy` launch a Colima/nerdctl stack: "it's now showing me ALL of
  the colima output - there's multiple pages of it". The producer's own lines
  draw as a rolling window of about seven width-truncated lines under its
  stage line, rewritten in place, and collapse into that stage's timed finish
  line when the work succeeds (effigy#925). The runtime's own stream is kept
  in the run's retained backend log: #277's 64 KiB bound with its `earlier
  backend output was dropped` marker stands (planner ruling 2026-11-12), so the
  record is a bounded tail and never claims to be a complete log. Its path is
  printed once, dim, as `output log (last 64 KiB): <path>`. A failure
  prints the last ~30 lines and that path, then one failure sentence: the tail
  carries the detail, so a multi-line error keeps its first line. A runtime's
  known capability warnings are counted, never echoed - nerdctl's structured
  `level=warning msg="Ignoring: …"` report for a volume `[Labels]` or
  `[Driver Labels]`, or a service `depends_on: … [Required]` - into one summary
  line such as `nerdctl ignored 15 unsupported compose fields (see log)`. Any
  other warning keeps its place in the window. Piped, CI, `--json` and
  managed-pane output keep their existing behaviour, and no JSON field changes.

- **Show what is happening as it happens.** On a terminal, any step that can
  take more than a moment and waits silently runs under an asynchronous spinner whose short label
  names the current step and its subject, for example `starting web`,
  `waiting for web to report healthy (attempt 4, last: HTTP 404)` or
  `fetching bundle decodelabs`. The label changes as the work moves on, and
  each step ends with a one-line success or failure. Spinners write to stderr
  and never appear in `--json`, piped or non-terminal output. A terminal a
  person watches is the only place a spinner is correct. Every process a
  managed run starts writes into a captured, line-oriented log: the TUI panes,
  the `--headless` relay, the run's own output and a host process's log. Each
  of those children carries the pane fact `EFFIGY_MANAGED_PANE=1`, so a nested
  Effigy process inside it writes plain `Started:`/`✓`/`✗` lines with no banner
  and no spinner redraws, and so do the Effigy processes that child starts. The
  fact sits outside the `EFFIGY_INTERNAL_` namespace because that prefix is
  exactly what Effigy's own child environment and consumer wrappers (the
  shipped bundle's `profile_env.py`) scrub: a marker they cannot drop is what
  keeps the pane bounded rather than a staircase of stale frames (effigy#729).
  The first spelling, `EFFIGY_INTERNAL_MANAGED_PANE=1`, is still honoured. The
  pane fact is presentation only: it never carries session, vault or listener
  authority. Named-container managed workloads stream stdout and stderr into
  that same host capture while they run, and the retained logs remain readable
  after stop.
- **Managed producer colour belongs behind custody.** Tom reversed the v0.16
  colour deferral on 2026-10-30: Cargo/Oxide colour in ANSI-capable managed
  panes is a v0.15 requirement. The canonical host log must contain only
  writer-sanitized, writer-redacted plain text; live style is separate data
  from that same parsed/redacted stream. Underlay's path/offset follower must
  continue to read that plain file directly. Reader-time normalization,
  inherited raw child log descriptors and unclassified known secrets do not
  satisfy this boundary. Producer colour must remain disabled until the
  fault/security harness, strict touched-crate Clippy and independent exhaustive
  review qualify the boundary. Host supervisor message appends and environment
  provenance still require that qualification; a child-pipe capture alone is
  insufficient.
  Under the 2027-01-02 supervision plan ruling, host logs append already-redacted
  bytes directly to a fresh private 0600 file per supervisor run (rotating the
  previous run's redacted file beside it and setting aside any older raw log
  without deleting or serving it); readers use the file's length, hold back an
  incomplete trailing UTF-8 character, and reset on replacement or shrink. A
  power cut can lose the last few lines, and a damaged log never blocks a start.
- **A spinner must carry live state.** Tom confirmed on 2026-10-29 that a
  canned label fixed for the whole wait is noise. Show the current sub-step or
  object (service, image, dependency, layer or gate), known counts or ratios,
  elapsed time, and the last meaningful event or exact blocker. If no further
  event can be observed, name the precise wait alongside elapsed time. The
  label continues to name the operation when an event arrives; do not repeat
  it in a separate waiting tail. A changing glyph alone is not progress.
  Managed TUI entries have their own dependency-derived state; a waiting entry
  never borrows another entry's label. This rule applies to every command plane
  for the v0.15 gate (Q-017).
- **Keep progress labels concise.** Tom, 2026-11-10, watching `effigy container
  up`: "I notice the spinner labels are very wordy - can we make them more human
  friendly?" Use a short present-tense verb phrase and subject, about 50
  characters or less. Keep known counts; add elapsed time as `· 21s` after
  about two seconds. Add a blocker or meaningful event only when it helps,
  in plain words. Never restate the label as "waiting for". Engine, context,
  project, policy literals and paths belong in verbose output, run logs and
  structured output. Use leading `--verbose` (for example, `effigy --verbose
  container up`) for detailed progress in any plane. Success uses one short past-tense phrase with duration;
  failure says what is wrong, with detail on the next line or in verbose.
- **A managed entry's wait comes from the ordering graph.** Each entry's tab
  and status say what actually blocks it: the entry the resolved start order or
  a host process's `depends_on` puts first and that entry's current phase, the
  environment phase with the containers that are healthy, the listener's
  declared readiness request with its elapsed time. A prerequisite failure is
  terminal and attributed (`front: not started — api failed (status 500)`), and
  no dependent starts, and a host tab is never announced as started while its
  published wait still holds it (a missing record is never evidence of a start),
  no host waits for a launch that is not its own `depends_on`,
  an aborted plan leaves every unstarted entry terminal with the plan's own
  attribution, and the environment's phase and host entries share one complete kernel-run
  snapshot, selected by exact parent run. The same state reaches the tab, the
  `--headless` text and `status --json` (`waiting_on`, and a `waits` list scoped
  `workload`, `host` or `environment`), published before the environment phase
  can block; nothing derives a label from screen or tab order, and no wait
  borrows another entry's clock (effigy#458).
  The UI's `ProgressSource` supplies the current subject, count, latest event
  and elapsed wait to `live_step`. When no event is available, it names the
  exact awaited object or probe with the elapsed time. `lint:feedback` is the
  gate, and `validate`, `qa` and `qa:gates` all run it: `effigy-ui` keeps its
  legacy fixed-label constructors only as deprecated anchors, and the check
  fails on every compiler-resolved use in any workspace target, including
  through an alias or wrapper in another crate, naming the file, the line and
  the migration. There is no allowlist, no exemption to add and no ceiling: a
  new fixed-label spinner fails the lint instead of joining an inventory, and
  a suppressed diagnostic fails it too. The gate also owns the spinner crate
  itself: `indicatif` may be named in exactly one production file (the reviewed
  step sink), and that file may build exactly one bar with one style and one
  steady tick, so a fixed-label spinner built through another constructor
  (`ProgressBar::no_length`, `ProgressBar::new`, `ProgressStyle::default_spinner`,
  `enable_steady_tick`) fails at its own file and line whether it is written
  directly or behind a wrapper. `clippy::disallowed_methods` rejects every
  bar constructor as a second gate. Every site's disposition is recorded in
  [live progress sites](036-live-progress-sites.md).
- **Errors describe what is wrong.** Every error a person can see names:
  - the thing that failed (service, file, command, route or checkout);
  - the evidence (exit code, the last relevant output, the health check's
    own message, the conflicting owner);
  - the next action, as an exact command when one exists.
  Bounded command evidence retains representative test failure identities and
  assertion lines through nested task errors, alongside other causes and stream
  endings. It reports omissions when the evidence exceeds its budget; it does
  not promise to retain every failure. Redaction applies before storage.
- **No internal structures in human output.** Rust `Debug` renderings, enum
  and variant names, and nested `Unknown(StoreUnreadable(…))` chains never
  reach a person unrendered. Keep those details for `--json` and verbose
  diagnostics.
- **Every suggested command works.** A command a message tells someone to run
  parses under this checkout's grammar and reaches the command it names in that
  checkout: a repository task may own a built-in word (contract `043`), so a
  message never spells `effigy <built-in> …` where the repository routes that
  word to its own task. A mistyped or unknown argument gets a short, targeted
  answer — the nearest command's own `Usage` lines, the words it accepts there,
  and a "did you mean" when there is a close match — never the whole help
  panel; `effigy <command> --help` is the pointer for the rest.

## Anti-Patterns

- adding new command surfaces without a clear routing or adoption reason
- letting handoff notes become the only source of queue authority
- claiming release readiness without explicit evidence and gates
- widening a focused built-in or migration lane into general workspace
  management by accident
- solving downstream friction with custom scripts when the issue belongs in the
  manifest, built-ins, or docs contract
- treating a callable provider implementation as core merely because Effigy
  exposes it
- externalizing assets in a way that adds mandatory setup ceremony or weakens
  offline use
