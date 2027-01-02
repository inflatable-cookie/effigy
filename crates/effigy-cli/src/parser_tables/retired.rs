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
            &["`effigy system up` is retired in v0.15", "effigy container up", "CHANGELOG.md"],
        ),
        (
            &["system", "down"],
            &["`effigy system down` is retired in v0.15", "effigy container down", "CHANGELOG.md"],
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
            &["`effigy system logs` is retired in v0.15", "effigy container logs", "CHANGELOG.md"],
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
    ];
    super::assert_err_contains(cases);
}
