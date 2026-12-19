use super::super::{HelpRenderer, HelpResult};
use super::shared::{
    option_rows, render_standard_topic_help_spec, text_lines, CommonOption, StandardTopicHelpSpec,
};

pub(crate) fn render_release_help<R: HelpRenderer + ?Sized>(renderer: &mut R) -> HelpResult<()> {
    render_standard_topic_help_spec(renderer, &RELEASE_HELP)
}

const RELEASE_HELP: StandardTopicHelpSpec = StandardTopicHelpSpec {
    topic: "release",
    notices: text_lines![
        "Inspect release readiness from changelog state, version files, and configured gates.",
        "`release --plan` shows the whole pipeline (contract 054 §5) with no mutation: every identity's current and next version, the files to change, gates by stage, artifacts, targets and approval checkpoints. It replaces the retired `release simulate`.",
        "`--identity <name>` (repeatable) scopes `release status`, `--plan` and `run` to the named `[release.identities]`: only their version files, changelogs, fragments, sync files and tags change, and an artifact or target named after an unselected identity is skipped. Identities that share a `follows` link, a changelog or a sync file are selected together. A Run records the selection, so `resume`, `approve` and `decide` keep it.",
        "`release run` runs one durable Run through validate → [pre-gates] → prepare → certify → publish → verify → closeout with a checkpoint at every boundary. `release resume <run>` continues an interrupted Run from its last checkpoint with the same candidate commit, versions and artifact digests, reconciling an unknown tag push before any retry. `release approve <run>` passes an approval checkpoint and `release receipt <run>` prints what the Run recorded.",
        "`release settle <run>` settles an interrupted invocation without running release stages; the receipt reports the interrupted stage and settlement state separately.",
        "`release run --after-failed <run> --version <patch> --to certify` preserves a settled failed tagged Run and prepares its next patch after reconciling the failed publish.",
        "`release abort [<run>] [--yes]` discards an unpublished failed Run: its record, receipt and candidate go, and its checkpoint clears, so the next `release run` starts fresh. It refuses a Run with a published or unknown target, a pushed release commit or a complete Run, and it never runs `git reset`: when the prepared commit is still an unpushed commit on HEAD, the report names the `git reset --keep <source>` that discards it.",
        "`release run` publishes every target in declared order: one annotated tag per identity, and each `task` target through its project task. A `task` target, artifact task and verify task read the certified candidate at `$EFFIGY_RELEASE_INPUT` (`effigy.release.input.v1`) and write `effigy.release.output.v1` to `$EFFIGY_RELEASE_OUTPUT` with `committed` true, false or unknown, destination IDs and an optional note.",
        "An unknown publish is never retried blind: `release resume` runs the target's `check` task first, and a target with no `check` stops at `awaiting-decision` until `release decide <run> --published|--not-published`.",
        "A gate is an ordinary command or repo task, so a provider-specific gate such as hosted CI evidence is a `[tasks]` entry wired under `[release.gates]`. The runner exports `EFFIGY_RELEASE_COMMIT` for the exact candidate the gate proves; a gate that has no evidence yet fails where it runs, and `release resume` re-runs that gate and continues without publishing anything behind it.",
        "`release prepare`, `release execute` and the prepared-state `release resume` are retired in v0.15: use `release run`, `release resume <run>` and `release receipt`. Run state and receipts live in Effigy-owned state outside the repo.",
        "`release validate`, `preflight`, `proof`, `check-binary`, `verify-install` and `evidence validate|closeout|summary` are retired in v0.15: Effigy's own checks are the repo tasks `release:metadata`, `release:preflight`, `release:proof`, `release:check-binary`, `release:verify:install` and `release:evidence:validate|closeout` in `config/tasks.toml`, and `release receipt <run>` replaces the summary. A project keeps its own checks as `[tasks]` wired as `[release.gates]` or a target's `verify` (contract 054 §4.4).",
        "Gated runs persist each executed gate's full output and a redacted environment under `.effigy/reports/release/gates/`. Progress and the configured-gate inventory always go to stderr.",
    ],
    usage: text_lines![
        "effigy release status [--repo <PATH>] [--check-gates] [--identity <NAME>]... [--json]",
        "effigy release --plan [--repo <PATH>] [--version <SEMVER>] [--identity <NAME>]... [--json]",
        "effigy release run [--repo <PATH>] [--to <STAGE>] [--version <SEMVER>] [--after-failed <RUN>] [--identity <NAME>]... [--json]",
        "effigy release resume [--repo <PATH>] <RUN> [--json]",
        "effigy release settle [--repo <PATH>] <RUN> [--json]",
        "effigy release approve [--repo <PATH>] <RUN> [--json]",
        "effigy release decide [--repo <PATH>] <RUN> --published|--not-published [--json]",
        "effigy release receipt [--repo <PATH>] [<RUN>] [--json]",
        "effigy release abort [--repo <PATH>] [<RUN>] [--yes] [--json]",
        "effigy release gates [--repo <PATH>] [--json]",
        "effigy --json release status [--repo <PATH>] [--check-gates]",
    ],
    leading_common_options: &[
        CommonOption::Repo,
        CommonOption::Plan,
    ],
    options: RELEASE_OPTIONS,
    trailing_common_options: &[
        CommonOption::Json("Render machine-readable release payload"),
        CommonOption::Help,
    ],
    examples: text_lines![
        "effigy release status",
        "effigy release status --repo /path/to/workspace",
        "effigy release status --check-gates",
        "effigy release gates",
        "effigy release --plan",
        "effigy release --plan --version 0.2.8",
        "effigy release run",
        "effigy release run --to certify",
        "effigy release run --version 0.12.0",
        "effigy release --plan --identity rust",
        "effigy release run --identity rust --identity ts",
        "effigy release resume 4f3c2b1a",
        "effigy release approve 4f3c2b1a",
        "effigy release decide 4f3c2b1a --published",
        "effigy release receipt",
        "effigy release receipt 4f3c2b1a --json",
        "effigy release abort --yes",
        "effigy release:metadata --tag v0.2.5",
        "effigy release:preflight --tag v0.2.5 --output ./artifacts/release-preflight-v0.2.5.env",
        "effigy release:check-binary ./effigy-x86_64-unknown-linux-gnu --glibc-floor 2.35",
        "effigy release:verify:install --tag v0.2.5",
        "effigy release:proof --artifacts-dir .effigy/release/artifacts",
        "effigy --json release status --check-gates",
    ],
};

const RELEASE_OPTIONS: &[(&str, &str)] = option_rows![
    "--to <STAGE>" => "Stop the release Run after this stage boundary: validate, pre-gates, prepare, certify, publish, verify or closeout (default closeout)",
    "--after-failed <RUN>" => "Preserve this failed tagged Run and start its next patch. Requires an explicit patch version and a stopping stage at or before certify",
    "--identity <NAME>" => "Release only this identity, for `release status`, `release --plan` and `release run`. Repeat it to select several; omit it for all",
    "--published" => "With `release decide`: the unknown `task` target published the candidate",
    "--not-published" => "With `release decide`: the unknown `task` target did not publish the candidate",
    "--version <SEMVER>" => "Cut this version instead of the changelog-derived one, for `release --plan` and `release run`. It applies to the one `semver` identity that no other identity follows; the version must be greater than the current version and absent from CHANGELOG.md. A Run records it, so `release resume` continues under the same version",
    "--yes" => "With `release abort`: confirm the discard. Without it, abort checks its gates and changes nothing",
];
