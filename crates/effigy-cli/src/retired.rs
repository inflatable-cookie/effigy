//! Every retired CLI spelling and its one-line refusal.

use crate::CliParseError;

type RetiredWord = (&'static str, &'static str, &'static str);

macro_rules! retired_rows {
    ($($word:expr => $version:expr => $replacement:expr),+ $(,)?) => {
        &[ $(($word, $version, $replacement)),+ ]
    };
}

pub(crate) const RETIRED_WORDS: &[RetiredWord] = retired_rows![
    "watch" => "v0.15" => "Run a task with its tool’s native watch option, or rerun it explicitly.",
    "catalog" => "v0.10" => "Declare members in root `effigy.toml` and use `effigy tasks` to inspect effective membership.",
    "deploy" => "v0.22" => "Define a `[tasks.deploy]` task in `effigy.toml` to run `effigy deploy …`.",
    "demo" => "v0.15" => "Move each `[demos.<name>]` to a `[tasks.\"demo:<name>\"]` task.",
    "graph" => "v0.15" => "Use `rg` to navigate code and `effigy test --plan` to choose tests.",
    "artifact" => "v0.15" => "Use `effigy state artifact inspect|stage|capture`; layered captures are ordinary repository tasks.",
    "artefact" => "v0.15" => "Use `effigy state artifact inspect|stage|capture`; layered captures are ordinary repository tasks.",
    "drafts" => "v0.15" => "Use `effigy tasks --all`; move each `[drafts]` definition to `[tasks.<name>]` with `visibility = \"internal\"`.",
    "draft" => "v0.15" => "Run `effigy <task>` directly.",
    "system up" => "v0.15" => "Use `effigy container up`.",
    "system down" => "v0.15" => "Use `effigy container down`.",
    "system status" => "v0.15" => "Use `effigy container status`.",
    "system logs" => "v0.15" => "Use `effigy container logs`.",
    "system repair" => "v0.15" => "Use `effigy container profile repair`.",
    "system reset-runtime" => "v0.15" => "Use `effigy container profile reset-runtime`.",
    "system --help" => "v0.15" => "Use `effigy help container`.",
    "system" => "v0.15" => "Use `effigy container up|down|status|logs` for lifecycle and `effigy container profile repair|reset-runtime` for recovery.",
    "service pack" => "v0.15" => "Use a catalog source and `effigy service list`; installed pack state is left untouched.",
    "container eject" => "v0.15" => "Use `effigy container render <NAME>`; generated Compose stays internal.",
    "container migrate" => "v0.22" => "v0.21.0 is the last version that can convert `compose_file`; declare services under `[containers.<NAME>.services]`.",
    "container data pull-production" => "v0.22" => "Use an ordinary task.",
    "gateway repair" => "v0.15" => "Retry `effigy container up`; stop another checkout's route with `effigy container down`.",
    "gateway recover" => "v0.15" => "Use `effigy gateway up`; ask the host administrator to stop a pre-0.14 gateway.",
    "gateway setup-listener-handoff" => "v0.15" => "Use `effigy gateway up` and `effigy gateway status`; the gateway runs as your user.",
    "gateway listener-handoff-status" => "v0.15" => "Use `effigy gateway up` and `effigy gateway status`; the gateway runs as your user.",
    "gateway remove-listener-handoff" => "v0.15" => "Use `effigy gateway up` and `effigy gateway status`; the gateway runs as your user.",
    "run prepare" => "v0.16" => "Remove the call; runs need no preparation step.",
    "run release" => "v0.22" => "Use `effigy run stop <run>`; add `--abandon-pipe-holders` only for an escaped pipe holder.",
    "run acknowledge" => "v0.22" => "Use `effigy run stop <run>`.",
    "tasks migrate" => "v0.15" => "Define tasks explicitly in `effigy.toml`; `effigy config` shows examples.",
    "tasks request" => "v0.15" => "Use `effigy --run-id <key> <task>` and `effigy run status <key>`.",
    "--host-run-request-id" => "v0.15" => "Use `effigy --run-id <key> <task>`; `effigy run status <key>` inspects it.",
    "docs qualified" => "v0.15" => "Run `effigy qa:docs` directly.",
    "docs context" => "v0.15" => "Use `effigy docs check links`; navigate code with `rg`.",
    "contracts validate-selection" => "v0.15" => "Use `effigy contracts check-json --validate-selection`.",
    "state plan" => "v0.16" => "Use ordinary repository tasks; `effigy state artifact inspect|stage|capture` stays for plain artifacts.",
    "state apply" => "v0.16" => "Use ordinary repository tasks; `effigy state artifact inspect|stage|capture` stays for plain artifacts.",
    "state capture" => "v0.16" => "Use ordinary repository tasks; `effigy state artifact inspect|stage|capture` stays for plain artifacts.",
    "state capture-set" => "v0.16" => "Use ordinary repository tasks; `effigy state artifact inspect|stage|capture` stays for plain artifacts.",
    "state history" => "v0.16" => "Use ordinary repository tasks; `effigy state artifact inspect|stage|capture` stays for plain artifacts.",
    "release validate" => "v0.15" => "Use the repo task `effigy release:metadata`.",
    "release preflight" => "v0.15" => "Use the repo task `effigy release:preflight`.",
    "release proof" => "v0.15" => "Use the repo task `effigy release:proof`.",
    "release check-binary" => "v0.15" => "Use the repo task `effigy release:check-binary`.",
    "release verify-install" => "v0.15" => "Use the repo task `effigy release:verify:install`.",
    "release evidence" => "v0.15" => "Use `effigy release receipt <run>` for recorded evidence.",
    "release simulate" => "v0.15" => "Use `effigy release --plan`.",
    "release prepare" => "v0.15" => "Use `effigy release run`; `effigy release resume <run>` continues an interrupted Run.",
    "release execute" => "v0.15" => "Use `effigy release run`; `effigy release resume <run>` continues an interrupted Run.",
    "bootstrap children" => "v0.15" => "Declare siblings as pinned `[sources.<name>]` tables and inspect them with `effigy doctor`.",
    "bootstrap deps" => "v0.15" => "Put dependency preparation in `[bootstrap].setup`.",
    "bootstrap teardown" => "v0.15" => "Use `effigy container <name> down`.",
    "bootstrap --start" => "v0.15" => "Drop the flag; start is the default, or pass `--no-start` to skip `[bootstrap].start`.",
    "bootstrap --db-seed" => "v0.15" => "Use `effigy container data seed` in `[bootstrap].seed`, or run it directly.",
    "bootstrap --fresh" => "v0.15" => "Use `effigy container <name> down` and a named environment.",
    "bootstrap --backend" => "v0.15" => "The project environment and machine backend preference choose the backend.",
    "bootstrap --no-prompt" => "v0.15" => "Use `--no-seed` to skip bootstrap seeding.",
    "bootstrap --reuse-path" => "v0.15" => "Use `--no-seed` to skip bootstrap seeding.",
];

pub(crate) fn find(word: &str) -> Option<&'static RetiredWord> {
    RETIRED_WORDS.iter().find(|(entry, _, _)| *entry == word)
}

pub(crate) fn message(row: &RetiredWord) -> String {
    message_for(row, row.0)
}

pub(crate) fn message_for((_, version, replacement): &RetiredWord, display: &str) -> String {
    let label = if display.starts_with('-') {
        format!("`{display}`")
    } else {
        format!("`effigy {display}`")
    };
    format!("{label} was removed in {version}. {replacement} See CHANGELOG.md.")
}

pub(crate) fn error_for(word: &str) -> Option<CliParseError> {
    find(word).map(|row| CliParseError::InvalidArguments(message(row)))
}

pub(crate) fn error_for_display(row: &RetiredWord, display: &str) -> CliParseError {
    CliParseError::InvalidArguments(message_for(row, display))
}
