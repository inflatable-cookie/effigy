use std::path::PathBuf;

use crate::{
    BootstrapDbSeedInput, BundleArgs, BundleSubcommand, Command, ContainerArgs,
    ContainerCacheSubcommand, ContainerDataSubcommand, ContainerDbDumpInput,
    ContainerProfileSubcommand, ContainerSubcommand, ContainerVolumeSubcommand, DeferArgs,
    ExecArgs, ServiceArgs, ServiceSubcommand, TaskInvocation, UninstallArgs, WorkspaceArgs,
};

fn c(subcommand: ContainerSubcommand, repo: Option<&str>, output_json: bool) -> Command {
    Command::Container(ContainerArgs {
        subcommand,
        repo_override: repo.map(PathBuf::from),
        output_json,
    })
}

fn down(name: Option<&str>, global: bool, no_vm_cache_drop: bool) -> ContainerSubcommand {
    ContainerSubcommand::Down {
        name: name.map(str::to_owned),
        system: None,
        global,
        project: None,
        profile: None,
        volumes: false,
        no_vm_cache_drop,
        expect_lease_id: None,
        expect_lease_revision: None,
    }
}

fn retire(scope: Option<&str>, dead: bool, worktree: bool, yes: bool) -> ContainerSubcommand {
    ContainerSubcommand::Retire {
        name: None,
        scope: scope.map(str::to_owned),
        dead,
        worktree,
        keep_data: false,
        yes,
    }
}

fn reset(
    keep_data: bool,
    wipe_data: bool,
    yes: bool,
    no_vm_cache_drop: bool,
) -> ContainerSubcommand {
    ContainerSubcommand::Reset {
        name: Some("web".into()),
        keep_data,
        wipe_data,
        yes,
        no_vm_cache_drop,
    }
}

fn cache_list(global: bool, project: Option<&str>, kind: Option<&str>) -> ContainerSubcommand {
    ContainerSubcommand::Cache {
        name: None,
        subcommand: ContainerCacheSubcommand::List {
            global,
            project: project.map(str::to_owned),
            kind: kind.map(str::to_owned),
        },
    }
}

fn cache_prune(global: bool, project: Option<&str>, kind: Option<&str>) -> ContainerSubcommand {
    ContainerSubcommand::Cache {
        name: None,
        subcommand: ContainerCacheSubcommand::Prune {
            global,
            yes: true,
            project: project.map(str::to_owned),
            kind: kind.map(str::to_owned),
        },
    }
}

fn vol_list(global: bool, orphans: bool, dormant: bool) -> ContainerSubcommand {
    ContainerSubcommand::Volume {
        subcommand: ContainerVolumeSubcommand::List {
            global,
            orphans,
            dormant,
        },
    }
}

fn vol_prune(global: bool, orphans: bool, dormant: bool) -> ContainerSubcommand {
    ContainerSubcommand::Volume {
        subcommand: ContainerVolumeSubcommand::Prune {
            global,
            yes: true,
            orphans,
            dormant,
        },
    }
}

fn data(name: Option<&str>, subcommand: ContainerDataSubcommand) -> ContainerSubcommand {
    ContainerSubcommand::Data {
        name: name.map(str::to_owned),
        subcommand,
    }
}

fn dump_input(target: Option<&str>, path: &str) -> ContainerDbDumpInput {
    ContainerDbDumpInput {
        target: target.map(str::to_owned),
        path: PathBuf::from(path),
    }
}

fn seed_input(target: Option<&str>, path: &str) -> BootstrapDbSeedInput {
    BootstrapDbSeedInput {
        target: target.map(str::to_owned),
        path: PathBuf::from(path),
    }
}

fn profile(subcommand: ContainerProfileSubcommand) -> ContainerSubcommand {
    ContainerSubcommand::Profile { subcommand }
}

fn up(system: Option<&str>, detach: bool) -> ContainerSubcommand {
    ContainerSubcommand::Up {
        name: None,
        system: system.map(str::to_owned),
        attach: false,
        detach,
        no_vm_cache_drop: false,
        require_fresh_volumes: false,
    }
}

fn logs(name: Option<&str>, system: Option<&str>, service: Option<&str>) -> ContainerSubcommand {
    ContainerSubcommand::Logs {
        name: name.map(str::to_owned),
        system: system.map(str::to_owned),
        service: service.map(str::to_owned),
        follow: true,
    }
}

#[test]
fn container_argv_parses() {
    use ContainerDataSubcommand as Data;
    use ContainerProfileSubcommand as Prof;
    use ContainerSubcommand as Sub;

    let cases: &[(&[&str], Command)] = &[
        // `catalogue` stays a task selector while removed `catalog` refuses.
        (&["catalogue", "list"], super::task("catalogue", &["list"])),
        // Action-first and name-first container migrate/render forms match.
        (
            &["container", "migrate", "linux-release", "--json"],
            c(
                Sub::Migrate {
                    name: Some("linux-release".into()),
                },
                None,
                true,
            ),
        ),
        (
            &["container", "linux-release", "migrate", "--json"],
            c(
                Sub::Migrate {
                    name: Some("linux-release".into()),
                },
                None,
                true,
            ),
        ),
        (
            &["container", "render", "web", "--json"],
            c(
                Sub::Render {
                    name: Some("web".into()),
                },
                None,
                true,
            ),
        ),
        (
            &["container", "web", "render", "--json"],
            c(
                Sub::Render {
                    name: Some("web".into()),
                },
                None,
                true,
            ),
        ),
        // Uninstall, bundle, exec, service, defer, workspace
        (
            &["uninstall"],
            Command::Uninstall(UninstallArgs {
                plan: false,
                yes: false,
                output_json: false,
            }),
        ),
        (
            &["uninstall", "--plan", "--json"],
            Command::Uninstall(UninstallArgs {
                plan: true,
                yes: false,
                output_json: true,
            }),
        ),
        (
            &["uninstall", "--yes"],
            Command::Uninstall(UninstallArgs {
                plan: false,
                yes: true,
                output_json: false,
            }),
        ),
        (
            &["bundle", "inspect", "--json"],
            Command::Bundle(BundleArgs {
                subcommand: BundleSubcommand::Inspect,
                repo_override: None,
                output_json: true,
            }),
        ),
        (
            &["bundle", "sync", "--json"],
            Command::Bundle(BundleArgs {
                subcommand: BundleSubcommand::Sync,
                repo_override: None,
                output_json: true,
            }),
        ),
        (
            &["bundle", "inspect", "--repo", "/tmp/repo", "--json"],
            Command::Bundle(BundleArgs {
                subcommand: BundleSubcommand::Inspect,
                repo_override: Some("/tmp/repo".into()),
                output_json: true,
            }),
        ),
        (
            &[
                "exec",
                "--repo",
                "demo",
                "--service",
                "db",
                "--json",
                "mysql",
                "-uroot",
            ],
            Command::Exec(ExecArgs {
                repo_override: Some("demo".into()),
                output_json: true,
                service: Some("db".into()),
                command: vec!["mysql".into(), "-uroot".into()],
            }),
        ),
        (
            &["service", "list", "--repo", "demo", "--json"],
            Command::Service(ServiceArgs {
                subcommand: ServiceSubcommand::List,
                repo_override: Some("demo".into()),
                output_json: true,
            }),
        ),
        (
            &[
                "service",
                "extract",
                "php-fpm",
                "--dir",
                "infra/dev/catalog-custom",
            ],
            Command::Service(ServiceArgs {
                subcommand: ServiceSubcommand::Extract {
                    service: "php-fpm".into(),
                    dir: Some("infra/dev/catalog-custom".into()),
                },
                repo_override: None,
                output_json: false,
            }),
        ),
        (
            &["defer", "--repo", "/tmp/demo", "--json", "prep", "--watch"],
            Command::Defer(DeferArgs {
                task: TaskInvocation {
                    options: None,
                    name: "prep".into(),
                    args: vec!["--watch".into()],
                },
                repo_override: Some("/tmp/demo".into()),
                output_json: true,
            }),
        ),
        (
            &["workspace", "admin", "--system", "dev", "--repo", "demo"],
            Command::Workspace(WorkspaceArgs {
                workspace: Some("admin".into()),
                system: Some("dev".into()),
                repo_override: Some("demo".into()),
                output_json: false,
            }),
        ),
        // Container hosts, scope, retire, status, down, stats, reset, up, logs, shell
        (
            &["container", "hosts", "--json"],
            c(Sub::Hosts { name: None }, None, true),
        ),
        (
            &["container", "scope", "--repo", "/tmp/repo", "--json"],
            c(Sub::Scope, Some("/tmp/repo"), true),
        ),
        (
            &[
                "container",
                "retire",
                "--scope",
                "abcdef0123456789abcdef0123456789",
                "--yes",
                "--json",
            ],
            c(
                retire(Some("abcdef0123456789abcdef0123456789"), false, false, true),
                None,
                true,
            ),
        ),
        (
            &["container", "retire", "--dead", "--yes"],
            c(retire(None, true, false, true), None, false),
        ),
        (
            &["container", "retire", "--worktree", "--yes", "--json"],
            c(retire(None, false, true, true), None, true),
        ),
        (
            &["container", "status", "--global", "--json"],
            c(
                Sub::Status {
                    name: None,
                    system: None,
                    global: true,
                },
                None,
                true,
            ),
        ),
        (
            &["container", "down", "--global", "--json"],
            c(down(None, true, false), None, true),
        ),
        (
            &["container", "down", "--no-vm-cache-drop", "--json"],
            c(down(None, false, true), None, true),
        ),
        (
            &["container", "web", "down", "--no-vm-cache-drop"],
            c(down(Some("web"), false, true), None, false),
        ),
        (
            &["container", "down", "--global", "--no-vm-cache-drop"],
            c(down(None, true, true), None, false),
        ),
        (
            &["container", "stats", "--global", "--json"],
            c(Sub::Stats { global: true }, None, true),
        ),
        (
            &["container", "web", "reset", "--keep-data", "--json"],
            c(reset(true, false, false, false), None, true),
        ),
        (
            &["container", "web", "reset", "--no-vm-cache-drop", "--json"],
            c(reset(false, false, false, true), None, true),
        ),
        (
            &[
                "container",
                "web",
                "reset",
                "--wipe-data",
                "--yes",
                "--json",
            ],
            c(reset(false, true, true, false), None, true),
        ),
        (
            &[
                "container",
                "up",
                "--system",
                "dev",
                "--repo",
                "demo",
                "--json",
            ],
            c(up(Some("dev"), false), Some("demo"), true),
        ),
        (
            &[
                "container",
                "up",
                "--repo",
                "/tmp/repo",
                "--detach",
                "--json",
            ],
            c(up(None, true), Some("/tmp/repo"), true),
        ),
        (
            &["container", "logs", "--system", "dev", "--follow"],
            c(logs(None, Some("dev"), None), None, false),
        ),
        (
            &[
                "container",
                "web",
                "logs",
                "--service",
                "db",
                "--follow",
                "--json",
            ],
            c(logs(Some("web"), None, Some("db")), None, true),
        ),
        (
            &[
                "container",
                "web",
                "shell",
                "--repo",
                "/tmp/repo",
                "--command",
                "php artisan tinker",
            ],
            c(
                Sub::Shell {
                    name: Some("web".into()),
                    service: None,
                    command: Some("php artisan tinker".into()),
                    bounded: None,
                },
                Some("/tmp/repo"),
                false,
            ),
        ),
        // Container cache
        (
            &["container", "cache", "list", "--json"],
            c(cache_list(false, None, None), None, true),
        ),
        (
            &["container", "cache", "list", "--global"],
            c(cache_list(true, None, None), None, false),
        ),
        (
            &[
                "container",
                "cache",
                "list",
                "--project",
                "acowtancy-dev",
                "--kind",
                "rust-target",
            ],
            c(
                cache_list(true, Some("acowtancy-dev"), Some("rust-target")),
                None,
                false,
            ),
        ),
        (
            &["container", "cache", "prune", "--yes"],
            c(cache_prune(false, None, None), None, false),
        ),
        (
            &["container", "cache", "prune", "--global", "--yes", "--json"],
            c(cache_prune(true, None, None), None, true),
        ),
        (
            &[
                "container",
                "cache",
                "prune",
                "--project",
                "acowtancy-dev",
                "--kind",
                "rust-target",
                "--yes",
            ],
            c(
                cache_prune(true, Some("acowtancy-dev"), Some("rust-target")),
                None,
                false,
            ),
        ),
        // Container profile
        (
            &["container", "profile", "status"],
            c(profile(Prof::Status { profile: None }), None, false),
        ),
        (
            &[
                "container",
                "profile",
                "recreate",
                "--profile",
                "effigy",
                "--disk",
                "180",
                "--yes",
            ],
            c(
                profile(Prof::Recreate {
                    profile: Some("effigy".into()),
                    disk_gib: Some(180),
                    yes: true,
                }),
                None,
                false,
            ),
        ),
        (
            &[
                "container",
                "profile",
                "prune-health-pid-files",
                "--profile",
                "effigy",
                "--json",
            ],
            c(
                profile(Prof::PruneHealthPidFiles {
                    profile: Some("effigy".into()),
                }),
                None,
                true,
            ),
        ),
        (
            &[
                "container",
                "profile",
                "purge",
                "--profile",
                "effigy",
                "--yes",
            ],
            c(
                profile(Prof::Purge {
                    profile: Some("effigy".into()),
                    yes: true,
                }),
                None,
                false,
            ),
        ),
        (
            &["container", "profile", "resize", "--profile", "effigy"],
            c(
                profile(Prof::Resize {
                    profile: Some("effigy".into()),
                }),
                None,
                false,
            ),
        ),
        (
            &[
                "container",
                "profile",
                "repair",
                "--system",
                "dev",
                "--repo",
                "demo",
            ],
            c(
                profile(Prof::Repair {
                    system: Some("dev".into()),
                }),
                Some("demo"),
                false,
            ),
        ),
        (
            &[
                "container",
                "profile",
                "reset-runtime",
                "--system",
                "dev",
                "--repo",
                "demo",
            ],
            c(
                profile(Prof::ResetRuntime {
                    system: Some("dev".into()),
                }),
                Some("demo"),
                false,
            ),
        ),
        // Container volume
        (
            &["container", "volume", "list", "--json"],
            c(vol_list(false, false, false), None, true),
        ),
        (
            &["container", "volume", "list", "--dormant", "--json"],
            c(vol_list(false, false, true), None, true),
        ),
        (
            &["container", "volume", "list", "--global"],
            c(vol_list(true, false, false), None, false),
        ),
        (
            &[
                "container",
                "volume",
                "list",
                "--global",
                "--orphans",
                "--json",
            ],
            c(vol_list(true, true, false), None, true),
        ),
        (
            &[
                "container",
                "volume",
                "prune",
                "--dormant",
                "--yes",
                "--json",
            ],
            c(vol_prune(false, false, true), None, true),
        ),
        (
            &[
                "container",
                "volume",
                "prune",
                "--global",
                "--orphans",
                "--yes",
            ],
            c(vol_prune(true, true, false), None, false),
        ),
        // Container data
        (
            &["container", "web", "data", "list", "--json"],
            c(data(Some("web"), Data::List), None, true),
        ),
        (
            &[
                "container",
                "web",
                "data",
                "export",
                "fixture-web-dev-db-data",
                "./backup.tar.gz",
                "--json",
            ],
            c(
                data(
                    Some("web"),
                    Data::Export {
                        volume: "fixture-web-dev-db-data".into(),
                        path: "./backup.tar.gz".into(),
                    },
                ),
                None,
                true,
            ),
        ),
        (
            &[
                "container",
                "data",
                "dump",
                "--db-dump",
                "./latest.sql",
                "--json",
            ],
            c(
                data(
                    None,
                    Data::Dump {
                        db_dumps: vec![dump_input(None, "./latest.sql")],
                        push: false,
                    },
                ),
                None,
                true,
            ),
        ),
        (
            &["container", "data", "dump", "--db-dump", "legacy_mysql"],
            c(
                data(
                    None,
                    Data::Dump {
                        db_dumps: vec![dump_input(Some("legacy_mysql"), "legacy_mysql.sql")],
                        push: false,
                    },
                ),
                None,
                false,
            ),
        ),
        (
            &[
                "container",
                "data",
                "dump",
                "legacy_mysql",
                "acowtancy=./acowtancy.sql",
                "--json",
            ],
            c(
                data(
                    None,
                    Data::Dump {
                        db_dumps: vec![
                            dump_input(Some("legacy_mysql"), "legacy_mysql.sql"),
                            dump_input(Some("acowtancy"), "./acowtancy.sql"),
                        ],
                        push: false,
                    },
                ),
                None,
                true,
            ),
        ),
        (
            &[
                "container",
                "stack",
                "data",
                "dump",
                "--db-dump",
                "app=./app.sql",
            ],
            c(
                data(
                    Some("stack"),
                    Data::Dump {
                        db_dumps: vec![dump_input(Some("app"), "./app.sql")],
                        push: false,
                    },
                ),
                None,
                false,
            ),
        ),
        (
            &[
                "container",
                "data",
                "dump",
                "--db-dump",
                "app=oci://ghcr.io/acme/uat-content:2026-05-07",
                "--push",
                "--json",
            ],
            c(
                data(
                    None,
                    Data::Dump {
                        db_dumps: vec![dump_input(
                            Some("app"),
                            "oci://ghcr.io/acme/uat-content:2026-05-07",
                        )],
                        push: true,
                    },
                ),
                None,
                true,
            ),
        ),
        (
            &[
                "container",
                "web",
                "data",
                "import",
                "fixture-web-dev-db-data",
                "./backup.tar.gz",
                "--json",
            ],
            c(
                data(
                    Some("web"),
                    Data::Import {
                        volume: "fixture-web-dev-db-data".into(),
                        path: "./backup.tar.gz".into(),
                        yes: false,
                    },
                ),
                None,
                true,
            ),
        ),
        (
            &[
                "container",
                "web",
                "data",
                "import",
                "fixture-web-dev-db-data",
                "./backup.tar.gz",
                "--yes",
            ],
            c(
                data(
                    Some("web"),
                    Data::Import {
                        volume: "fixture-web-dev-db-data".into(),
                        path: "./backup.tar.gz".into(),
                        yes: true,
                    },
                ),
                None,
                false,
            ),
        ),
        (
            &["container", "web", "data", "pull-production", "--json"],
            c(
                data(Some("web"), Data::PullProduction { yes: false }),
                None,
                true,
            ),
        ),
        (
            &["container", "web", "data", "pull-production", "--yes"],
            c(
                data(Some("web"), Data::PullProduction { yes: true }),
                None,
                false,
            ),
        ),
        (
            &[
                "container",
                "data",
                "seed",
                "--db-seed",
                "./latest.sql",
                "--json",
            ],
            c(
                data(
                    None,
                    Data::Seed {
                        db_seeds: vec![seed_input(None, "./latest.sql")],
                        no_prompt: false,
                        yes: false,
                    },
                ),
                None,
                true,
            ),
        ),
        (
            &[
                "container",
                "data",
                "seed",
                "--db-seed",
                "cbs=./cbs.sql",
                "--db-seed",
                "cbs-mortcalc=./mortcalc.sql",
                "--no-prompt",
                "--yes",
            ],
            c(
                data(
                    None,
                    Data::Seed {
                        db_seeds: vec![
                            seed_input(Some("cbs"), "./cbs.sql"),
                            seed_input(Some("cbs-mortcalc"), "./mortcalc.sql"),
                        ],
                        no_prompt: true,
                        yes: true,
                    },
                ),
                None,
                false,
            ),
        ),
        (
            &[
                "container",
                "data",
                "seed",
                "--db-seed",
                "app=oci://ghcr.io/acme/private-data:uat",
            ],
            c(
                data(
                    None,
                    Data::Seed {
                        db_seeds: vec![seed_input(
                            Some("app"),
                            "oci://ghcr.io/acme/private-data:uat",
                        )],
                        no_prompt: false,
                        yes: false,
                    },
                ),
                None,
                false,
            ),
        ),
        (
            &["container", "data", "seed", "--db-seed", "legacy_mysql"],
            c(
                data(
                    None,
                    Data::Seed {
                        db_seeds: vec![seed_input(Some("legacy_mysql"), "legacy_mysql.sql")],
                        no_prompt: false,
                        yes: false,
                    },
                ),
                None,
                false,
            ),
        ),
    ];
    super::assert_rows(cases);
}

#[test]
fn container_argv_refuses() {
    let cases: &[(&[&str], &[&str])] = &[
        (&["container", "render", "web", "other"], &["other"]),
        (
            &[
                "container",
                "web",
                "data",
                "seed",
                "--db-seed",
                "./latest.sql",
            ],
            &["`effigy container web data seed` is not supported"],
        ),
        (
            &[
                "container",
                "web",
                "retire",
                "--scope",
                "abcdef0123456789abcdef0123456789",
                "--yes",
                "--json",
            ],
            &["is unsupported; use `effigy container retire`"],
        ),
        (
            &[
                "container",
                "retire",
                "--dead",
                "--scope",
                "abcdef0123456789abcdef0123456789",
            ],
            &["cannot be combined with `--scope`"],
        ),
        (
            &["container", "web", "up", "--system", "dev"],
            &["does not accept `--system`"],
        ),
        (
            &["container", "volume", "list", "--orphans"],
            &["requires `--global`"],
        ),
        (
            &["container", "volume", "list", "--global", "--dormant"],
            &["does not accept `--global`"],
        ),
        (
            &["container", "volume", "prune", "--yes"],
            &["requires either `--dormant` or `--global --orphans`"],
        ),
        (
            &[
                "container",
                "profile",
                "prune-health-pid-files",
                "--repo",
                "demo",
            ],
            &["--repo"],
        ),
    ];
    super::assert_err_contains(cases);
}
