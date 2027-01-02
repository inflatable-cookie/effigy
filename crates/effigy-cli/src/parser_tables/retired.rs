//! Retired CLI spellings and their exact refusal messages in one table.

const SERVICE_PACK: &str = "`effigy service pack` is retired in v0.15 with the catalog-pack runtime. Services resolve from the project catalog (`infra/dev/catalog/`), the bundle's `catalog/`, declared `[catalog.sources.<name>]` sources pinned by `effigy bundle sync`, and the compiled baseline; `effigy service list` shows where each service comes from. Installed pack state is ignored and left untouched";
const CATALOG: &str = "`effigy catalog` was removed with ambient catalog discovery; declare members in root `effigy.toml` and use `effigy tasks` to inspect effective membership";
const GRAPH: &str = "`effigy graph` was removed in v0.15 with no replacement: the code graph, its SQLite index and the graph-backed scanners are gone. Use `rg` to navigate code, `docs/README.md` for the documentation index, and `effigy test --plan` to choose tests. See the v0.15.0 Removed entry in CHANGELOG.md";
const GATEWAY_REPAIR: &str = "`effigy gateway repair` is retired in v0.15: a dead owner's route and loopback address are reclaimed automatically, and a live owner refuses by name. Retry `effigy container up`; if another checkout still serves the domain, stop it there with `effigy container down`";
const GATEWAY_HANDOFF: &str = "`effigy gateway setup-listener-handoff`, `listener-handoff-status` and `remove-listener-handoff` are retired in v0.15 (Q-009); there is no replacement: the gateway runs as your user, so use `effigy gateway up` and `effigy gateway status`. See CHANGELOG.md `[Unreleased]`";
const CONTAINER_MIGRATE: &str = "`effigy container migrate` was removed with `compose_file`: v0.21.0 is the last version that can convert a Compose file. Declare the services under `[containers.<NAME>.services]` with project catalog fragments under `infra/dev/catalog/`";
const DEPLOY: &str = "`effigy deploy` was removed: deployment belongs in each project's own scripts. Define a `[tasks.deploy]` task in `effigy.toml` to run `effigy deploy …` (see CHANGELOG.md)";

#[test]
fn retired_spellings_refuse_with_exact_messages() {
    super::assert_cmd_invalid_args_eq(&[
        ("service pack", SERVICE_PACK),
        ("service pack status --json", SERVICE_PACK),
        ("service pack install --path ./catalog-pack", SERVICE_PACK),
        ("service pack update", SERVICE_PACK),
        ("service pack rollback", SERVICE_PACK),
        ("service pack reset", SERVICE_PACK),
        ("catalog list", CATALOG),
        ("catalog --help", CATALOG),
        ("catalog cache clear --repo /tmp/demo --json", CATALOG),
        (
            "container web eject",
            "`effigy container eject` is retired in v0.15 with `compose_file`: generated Compose stays internal. Run `effigy container render <NAME>` to read the exact render, and customise a service with a project catalog fragment under `infra/dev/catalog/`",
        ),
        ("container migrate", CONTAINER_MIGRATE),
        ("container migrate linux-release --json", CONTAINER_MIGRATE),
        ("container linux-release migrate --json", CONTAINER_MIGRATE),
        (
            "system up",
            "`effigy system up` is retired in v0.15. Run `effigy container up` to start the environment. See CHANGELOG.md `[Unreleased]` > Removed for the v0.15 surface cut",
        ),
        (
            "system down",
            "`effigy system down` is retired in v0.15. Run `effigy container down` to stop the environment. See CHANGELOG.md `[Unreleased]` > Removed for the v0.15 surface cut",
        ),
        (
            "system status",
            "`effigy system status` is retired in v0.15. Run `effigy container status` to read environment state. See CHANGELOG.md `[Unreleased]` > Removed for the v0.15 surface cut",
        ),
        (
            "system logs",
            "`effigy system logs` is retired in v0.15. Run `effigy container logs` to read environment logs. See CHANGELOG.md `[Unreleased]` > Removed for the v0.15 surface cut",
        ),
        (
            "system repair",
            "`effigy system repair` is retired in v0.15. Run `effigy container profile repair` to recover the Colima runtime. See CHANGELOG.md `[Unreleased]` > Removed for the v0.15 surface cut",
        ),
        (
            "system reset-runtime",
            "`effigy system reset-runtime` is retired in v0.15. Run `effigy container profile reset-runtime` to stop the Colima runtime without deleting it. See CHANGELOG.md `[Unreleased]` > Removed for the v0.15 surface cut",
        ),
        (
            "system foo",
            "`effigy system foo` is retired in v0.15. Use `effigy container up|down|status|logs` for environment lifecycle and `effigy container profile repair|reset-runtime` for runtime recovery. See CHANGELOG.md `[Unreleased]` > Removed for the v0.15 surface cut",
        ),
        (
            "system --help",
            "`effigy system` is retired in v0.15. Use `effigy help container` for environment lifecycle and recovery help. See CHANGELOG.md `[Unreleased]` > Removed for the v0.15 surface cut",
        ),
        (
            "--host-run-request-id 00000000-0000-4000-8000-000000000001 heavy-check",
            crate::RETIRED_HOST_RUN_REQUEST_ID,
        ),
        ("tasks request status", crate::RETIRED_TASKS_REQUEST),
        ("graph", GRAPH),
        ("graph --help", GRAPH),
        ("graph explore x", GRAPH),
        (
            "tasks migrate",
            "`effigy tasks migrate` is retired; define tasks explicitly in effigy.toml, using `effigy config` for examples",
        ),
        (
            "contracts validate-selection --artifact tmp/selected.json",
            "`effigy contracts validate-selection` was removed in v0.15: `check-json` validates the selection payload itself — run `effigy contracts check-json --validate-selection` (implied by `--print-selected=json`), or pass `--artifact <PATH>` to validate a stored artifact. The schema index and selection contract now come from `[contracts]` in effigy.toml (see CHANGELOG.md `[Unreleased]`)",
        ),
        (
            "release validate",
            "`effigy release validate` is retired in v0.15: Effigy's own release metadata check is the repo task `effigy release:metadata`, which the `metadata` certify gate runs. A project keeps its own checks in `[tasks]` wired as `[release.gates]` or a target's `verify` (contract 054 §4.4). See the v0.15.0 Removed entry in CHANGELOG.md",
        ),
        (
            "release preflight",
            "`effigy release preflight` is retired in v0.15: Effigy's own preflight is the repo task `effigy release:preflight`, which the `preflight` pre gate runs in the `pre-gates` stage before `prepare` writes a version. A project keeps its own checks in `[tasks]` wired as `[release.gates]` or a target's `verify` (contract 054 §4.4). See the v0.15.0 Removed entry in CHANGELOG.md",
        ),
        (
            "release proof",
            "`effigy release proof` is retired in v0.15: Effigy's own artifact proof is the repo task `effigy release:proof`; `effigy release run` certifies the artifacts and `effigy release receipt <run>` records their digests (contract 054 §3, §6, §5). See the v0.15.0 Removed entry in CHANGELOG.md",
        ),
        (
            "release check-binary",
            "`effigy release check-binary` is retired in v0.15: Effigy's own GLIBC floor check is the repo task `effigy release:check-binary -- <bin> --glibc-floor <VER>`. See the v0.15.0 Removed entry in CHANGELOG.md",
        ),
        (
            "release verify-install",
            "`effigy release verify-install` is retired in v0.15: Effigy's own tagged-install proof is the repo task `effigy release:verify:install --tag <TAG>`, wired as a release target's `verify` (contract 054 §4.4). See the v0.15.0 Removed entry in CHANGELOG.md",
        ),
        (
            "release evidence",
            "`effigy release evidence` is retired in v0.15: `effigy release receipt <run> [--json]` prints what a Run recorded, and `effigy release:evidence:validate` / `effigy release:evidence:closeout` are Effigy repo tasks for artifact evidence (contract 054 §5). See the v0.15.0 Removed entry in CHANGELOG.md",
        ),
        (
            "release simulate",
            "`effigy release simulate` is retired in v0.15: use `effigy release --plan`, which shows the whole pipeline (next versions, files, gates by stage, artifacts, targets and approval checkpoints) and still mutates nothing. See the v0.15.0 Removed entry in CHANGELOG.md",
        ),
        ("gateway repair", GATEWAY_REPAIR),
        ("gateway repair --yes", GATEWAY_REPAIR),
        (
            "gateway repair --owner-checkout /worktrees/deleted",
            GATEWAY_REPAIR,
        ),
        ("gateway repair --yes --expect-plan abc123", GATEWAY_REPAIR),
        ("gateway setup-listener-handoff", GATEWAY_HANDOFF),
        ("gateway listener-handoff-status", GATEWAY_HANDOFF),
        ("gateway remove-listener-handoff", GATEWAY_HANDOFF),
        ("deploy", DEPLOY),
        ("deploy model", DEPLOY),
        ("deploy plan uat", DEPLOY),
        (
            "state plan",
            "`effigy state plan` was removed in v0.16: layered state stacks moved to repository tasks (see docs/knowledge/deployment-data-workflows.md). `effigy state artifact inspect|stage|capture` stays for plain data artifacts",
        ),
        (
            "state apply",
            "`effigy state apply` was removed in v0.16: layered state stacks moved to repository tasks (see docs/knowledge/deployment-data-workflows.md). `effigy state artifact inspect|stage|capture` stays for plain data artifacts",
        ),
        (
            "state capture",
            "`effigy state capture` was removed in v0.16: layered state stacks moved to repository tasks (see docs/knowledge/deployment-data-workflows.md). `effigy state artifact inspect|stage|capture` stays for plain data artifacts",
        ),
        (
            "state capture-set",
            "`effigy state capture-set` was removed in v0.16: layered state stacks moved to repository tasks (see docs/knowledge/deployment-data-workflows.md). `effigy state artifact inspect|stage|capture` stays for plain data artifacts",
        ),
        (
            "state history",
            "`effigy state history` was removed in v0.16: layered state stacks moved to repository tasks (see docs/knowledge/deployment-data-workflows.md). `effigy state artifact inspect|stage|capture` stays for plain data artifacts",
        ),
        (
            "artifact inspect seed.sql",
            "`effigy artifact` was removed in v0.15: the standalone data-artifact verbs live under `effigy state artifact inspect|stage|capture` (see CHANGELOG.md), and layered captures retired with the state stack in v0.16, leaving ordinary repository tasks (see docs/knowledge/deployment-data-workflows.md)",
        ),
    ]);
    super::assert_invalid_args_eq(&[(
        &["docs", "context", "release gates"],
        "`effigy docs context` was removed in v0.15 with no replacement: the code graph that served its evidence is gone. Read `docs/README.md` for the documentation index, and `rg` the docs tree for exact text; `effigy docs check links` is unchanged. See the v0.15.0 Removed entry in CHANGELOG.md",
    )]);
}
