use super::super::{HelpRenderer, HelpResult};
use super::shared::{
    option_rows, render_standard_topic_help_spec, text_lines, CommonOption, StandardTopicHelpSpec,
};

pub(crate) fn render_runs_help<R: HelpRenderer + ?Sized>(renderer: &mut R) -> HelpResult<()> {
    render_standard_topic_help_spec(renderer, &RUNS_HELP)
}

const RUNS_HELP: StandardTopicHelpSpec = StandardTopicHelpSpec {
    topic: "runs",
    notices: text_lines![
        "Every task run has an identity in the kernel run journal, heavy or not.",
        "`effigy --run-id <key> <task>` names a run with your own key. A repeat with the same key attaches to that run and exits with its result; it never starts a second run.",
        "A run reads by its run id or its key. A run started with `--run-id` logs each stream's output (redacted) unless both were terminals; other runs keep no log.",
        "`run logs --follow` ends when the run settles. Resume a lost follow with the byte offsets you already received; expired bytes are reported, never skipped.",
        "`run stop` asks a live run's owner to stop through the kernel journal, re-inventories a parked sentinel and asks it to drop custody when its recorded process groups are proven empty, and clears verified-dead `closed` + `incomplete` residue (`residue_ack`). When a process is still live or an escaped process still holds the run's watch pipe, `run stop` refuses without signalling it; pass `--abandon-pipe-holders` only to abandon an escaped pipe holder once recorded groups are empty. `doctor` reports leftover files from retired Compose environment delivery.",
    ],
    usage: text_lines![
        "effigy runs [--limit <N>] [--all] [--json]",
        "effigy run status <run> [--json]",
        "effigy run logs <run> [--follow] [--stdout-offset <N>] [--stderr-offset <N>] [--json]",
        "effigy run stop <run> [--wait-ms <MS>] [--abandon-pipe-holders] [--json]",
        "effigy --run-id <key> <task> [task args]",
    ],
    leading_common_options: &[],
    options: RUNS_OPTIONS,
    trailing_common_options: &[
        CommonOption::Json("Render machine-readable run payloads; `run logs --json` streams one frame per line"),
        CommonOption::Help,
    ],
    examples: text_lines![
        "effigy --run-id ci-1234 test",
        "effigy run status ci-1234",
        "effigy run logs ci-1234 --follow",
        "effigy run logs ci-1234 --follow --stdout-offset 5120 --stderr-offset 96",
        "effigy run stop ci-1234",
        "effigy run stop ci-1234 --abandon-pipe-holders",
    ],
};

const RUNS_OPTIONS: &[(&str, &str)] = option_rows![
    "--limit <N>" => "Runs to list, newest first (default 20)",
    "--all" => "List runs from every checkout on this host, not only this one",
    "--follow" => "Keep reading until the run settles, then exit with its result",
    "--stdout-offset <N>" => "Resume stdout at this byte offset",
    "--stderr-offset <N>" => "Resume stderr at this byte offset",
    "--wait-ms <MS>" => "How long `run stop` waits for the owner or sentinel to drop its gates (default 30000)",
    "--abandon-pipe-holders" => "Let a parked sentinel drop custody when recorded groups are proven empty even if an escaped process still holds its watch pipe (never signals)",
];
