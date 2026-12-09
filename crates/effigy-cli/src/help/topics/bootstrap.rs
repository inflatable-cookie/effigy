use super::super::{HelpRenderer, HelpResult};
use super::shared::{
    option_rows, render_standard_topic_help_spec, text_lines, CommonOption, StandardTopicHelpSpec,
};

pub(crate) fn render_bootstrap_help<R: HelpRenderer + ?Sized>(renderer: &mut R) -> HelpResult<()> {
    render_standard_topic_help_spec(renderer, &BOOTSTRAP_HELP)
}

const BOOTSTRAP_HELP: StandardTopicHelpSpec = StandardTopicHelpSpec {
    topic: "bootstrap",
    notices: text_lines![
        "The one command for downloading and starting someone else's project.",
        "It clones the repo (or uses this checkout when no URL is given), materialises the pinned bundle, catalog and `[sources.<name>]` sources, initialises submodules when `[bootstrap] submodules = true`, runs `setup`, optional `seed`, then `start`.",
        "`setup`, `seed` and `start` are ordinary task selectors, so environment, gateway, readiness, secrets and cleanup behave exactly as they do for `effigy <selector>`.",
        "Interactive URL onboarding runs seed by default; non-interactive worktree preparation skips seed and start by default.",
        "Nothing resets a working copy: an existing destination, pinned source or submodule with local changes or at another commit is reported as drift and left untouched.",
    ],
    usage: text_lines![
        "effigy bootstrap [<GIT_URL>] [--path <DIR>] [--branch <NAME>] [--seed|--no-seed] [--no-start] [--ephemeral] [--plan] [--json]",
        "effigy bootstrap",
        "effigy --json bootstrap <GIT_URL> --plan",
    ],
    leading_common_options: &[],
    options: option_rows![
        "--path <DIR>" => "Use this destination directory instead of the URL-derived clone directory",
        "--branch <NAME>" => "Clone or update this branch/ref instead of the remote default",
        "--seed" => "Run the ordered seed entries (including in an existing checkout)",
        "--no-seed" => "Skip seed entries",
        "--no-start" => "Run the repo's `setup` selectors but skip its `start` selector",
        "--ephemeral" => "Isolate this clone's containers, volumes and gateway routes",
        "--plan" => "List the clone, sources, submodules, setup, seed and start without changing anything",
    ],
    trailing_common_options: &[
        CommonOption::Json("Render machine-readable `effigy.bootstrap.v1` payloads"),
        CommonOption::Help,
    ],
    examples: text_lines![
        "effigy bootstrap git@github.com:acme/app.git --plan",
        "effigy bootstrap https://github.com/acme/app.git --path ./app --plan",
        "effigy bootstrap git@github.com:Cumberland-BS/cbs.git --branch main",
        "effigy bootstrap",
        "effigy bootstrap --no-start",
        "effigy bootstrap --ephemeral",
    ],
};
