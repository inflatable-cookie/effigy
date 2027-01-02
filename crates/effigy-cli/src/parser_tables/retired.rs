//! Retired CLI spellings and their actionable refusal messages in one table.

#[test]
fn retired_spellings_refuse_with_actionable_messages() {
    let cases: &[(&[&str], &[&str])] = &[
        // service pack
        (
            &["service", "pack"],
            &[
                "`effigy service pack` is retired",
                "[catalog.sources.<name>]",
                "effigy service list",
            ],
        ),
        (
            &["service", "pack", "status", "--json"],
            &[
                "`effigy service pack` is retired",
                "[catalog.sources.<name>]",
                "effigy service list",
            ],
        ),
        (
            &["service", "pack", "install", "--path", "./catalog-pack"],
            &[
                "`effigy service pack` is retired",
                "[catalog.sources.<name>]",
                "effigy service list",
            ],
        ),
        (
            &["service", "pack", "update"],
            &[
                "`effigy service pack` is retired",
                "[catalog.sources.<name>]",
                "effigy service list",
            ],
        ),
        (
            &["service", "pack", "rollback"],
            &[
                "`effigy service pack` is retired",
                "[catalog.sources.<name>]",
                "effigy service list",
            ],
        ),
        (
            &["service", "pack", "reset"],
            &[
                "`effigy service pack` is retired",
                "[catalog.sources.<name>]",
                "effigy service list",
            ],
        ),
        // catalog
        (&["catalog", "list"], &["`effigy catalog` was removed"]),
        (&["catalog", "--help"], &["`effigy catalog` was removed"]),
        (
            &["catalog", "cache", "clear", "--repo", "/tmp/demo", "--json"],
            &["`effigy catalog` was removed", "declare members"],
        ),
        // container eject
        (
            &["container", "web", "eject"],
            &["effigy container render <NAME>"],
        ),
        // system -> container
        (
            &["system", "up"],
            &[
                "`effigy system up` is retired in v0.15",
                "effigy container up",
                "CHANGELOG.md",
            ],
        ),
        (
            &["system", "down"],
            &[
                "`effigy system down` is retired in v0.15",
                "effigy container down",
                "CHANGELOG.md",
            ],
        ),
        (
            &["system", "status"],
            &[
                "`effigy system status` is retired in v0.15",
                "effigy container status",
                "CHANGELOG.md",
            ],
        ),
        (
            &["system", "logs"],
            &[
                "`effigy system logs` is retired in v0.15",
                "effigy container logs",
                "CHANGELOG.md",
            ],
        ),
        (
            &["system", "repair"],
            &[
                "`effigy system repair` is retired in v0.15",
                "effigy container profile repair",
                "CHANGELOG.md",
            ],
        ),
        (
            &["system", "reset-runtime"],
            &[
                "`effigy system reset-runtime` is retired in v0.15",
                "effigy container profile reset-runtime",
                "CHANGELOG.md",
            ],
        ),
        (
            &["system", "foo"],
            &[
                "`effigy system foo` is retired in v0.15",
                "effigy container up|down|status|logs",
                "CHANGELOG.md",
            ],
        ),
        (
            &["system", "--help"],
            &[
                "`effigy system` is retired in v0.15",
                "effigy help container",
                "CHANGELOG.md",
            ],
        ),
        // host-run request client & tasks request
        (
            &[
                "--host-run-request-id",
                "00000000-0000-4000-8000-000000000001",
                "heavy-check",
            ],
            &["--run-id <key>"],
        ),
        (
            &["tasks", "request", "status"],
            &["effigy run status <key>"],
        ),
        // graph
        (
            &["graph"],
            &["was removed in v0.15", "effigy test --plan", "CHANGELOG.md"],
        ),
        (
            &["graph", "--help"],
            &["was removed in v0.15", "effigy test --plan", "CHANGELOG.md"],
        ),
        (
            &["graph", "explore", "x"],
            &["was removed in v0.15", "effigy test --plan", "CHANGELOG.md"],
        ),
        // tasks migrate
        (
            &["tasks", "migrate"],
            &["`effigy tasks migrate` is retired"],
        ),
        // docs context
        (
            &["docs", "context", "release gates"],
            &[
                "was removed in v0.15",
                "docs/README.md",
                "effigy docs check",
                "CHANGELOG.md",
            ],
        ),
        // contracts validate-selection
        (
            &[
                "contracts",
                "validate-selection",
                "--artifact",
                "tmp/selected.json",
            ],
            &[
                "validate-selection",
                "check-json --validate-selection",
                "--artifact",
                "CHANGELOG.md",
            ],
        ),
        // release retired subcommands
        (
            &["release", "validate"],
            &["retired in v0.15", "release:metadata"],
        ),
        (
            &["release", "preflight"],
            &[
                "retired in v0.15",
                "effigy release:preflight",
                "`pre-gates` stage",
            ],
        ),
        (
            &["release", "proof"],
            &["retired in v0.15", "release:proof"],
        ),
        (
            &["release", "check-binary"],
            &["retired in v0.15", "release:check-binary"],
        ),
        (
            &["release", "verify-install"],
            &["retired in v0.15", "release:verify:install"],
        ),
        (
            &["release", "evidence"],
            &["retired in v0.15", "release receipt"],
        ),
        (
            &["release", "simulate"],
            &["retired", "effigy release --plan"],
        ),
        // gateway repair & listener-handoff
        (
            &["gateway", "repair"],
            &["retired in v0.15", "reclaimed automatically"],
        ),
        (
            &["gateway", "repair", "--yes"],
            &["retired in v0.15", "reclaimed automatically"],
        ),
        (
            &[
                "gateway",
                "repair",
                "--owner-checkout",
                "/worktrees/deleted",
            ],
            &["retired in v0.15", "reclaimed automatically"],
        ),
        (
            &["gateway", "repair", "--yes", "--expect-plan", "abc123"],
            &["retired in v0.15", "reclaimed automatically"],
        ),
        (
            &["gateway", "setup-listener-handoff"],
            &["retired", "effigy gateway up", "CHANGELOG.md"],
        ),
        (
            &["gateway", "listener-handoff-status"],
            &["retired", "effigy gateway up", "CHANGELOG.md"],
        ),
        (
            &["gateway", "remove-listener-handoff"],
            &["retired", "effigy gateway up", "CHANGELOG.md"],
        ),
        // deploy
        (
            &["deploy"],
            &["`effigy deploy` was removed", "[tasks.deploy]"],
        ),
        (
            &["deploy", "model"],
            &["`effigy deploy` was removed", "[tasks.deploy]"],
        ),
        (
            &["deploy", "plan", "uat"],
            &["`effigy deploy` was removed", "[tasks.deploy]"],
        ),
        // state stack verbs & top-level artifact
        (
            &["state", "plan"],
            &[
                "`effigy state plan` was removed in v0.16",
                "docs/knowledge/deployment-data-workflows.md",
            ],
        ),
        (
            &["state", "apply"],
            &[
                "`effigy state apply` was removed in v0.16",
                "docs/knowledge/deployment-data-workflows.md",
            ],
        ),
        (
            &["state", "capture"],
            &[
                "`effigy state capture` was removed in v0.16",
                "docs/knowledge/deployment-data-workflows.md",
            ],
        ),
        (
            &["state", "capture-set"],
            &[
                "`effigy state capture-set` was removed in v0.16",
                "docs/knowledge/deployment-data-workflows.md",
            ],
        ),
        (
            &["state", "history"],
            &[
                "`effigy state history` was removed in v0.16",
                "docs/knowledge/deployment-data-workflows.md",
            ],
        ),
        (
            &["artifact", "inspect", "seed.sql"],
            &[
                "removed in v0.15",
                "effigy state artifact inspect|stage|capture",
                "CHANGELOG.md",
            ],
        ),
    ];
    super::assert_err_contains(cases);
}
