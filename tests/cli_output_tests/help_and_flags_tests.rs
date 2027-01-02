use effigy_test_support::process::FixtureCommandExt;
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use effigy_cli::HelpTopic;

use super::support::{
    assert_cli_help_matches_topic, git_commit_all, git_stdout, init_git_repo,
    temp_execution_workspace, temp_workspace, write_effigy_release_root_marker,
};

#[test]
fn cli_help_supports_colorized_sections_when_forced() {
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--help")
        .env("EFFIGY_COLOR", "always")
        .env_remove("NO_COLOR")
        .output_owned()
        .expect("run effigy");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert_cli_help_matches_topic(&stdout, effigy_cli::HelpTopic::General, true);
    assert!(stdout.contains("EFFIGY"));
    assert!(stdout.contains("Commands"));
    assert!(stdout.contains('\u{1b}'));
}

#[test]
fn cli_version_prints_single_line_version() {
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--version")
        .env("NO_COLOR", "1")
        .env("EFFIGY_ACTIVE_VERSION", env!("CARGO_PKG_VERSION"))
        .output_owned()
        .expect("run effigy");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert_eq!(stdout, format!("effigy v{}\n", env!("CARGO_PKG_VERSION")));
}

#[test]
fn cli_version_json_mode_emits_machine_readable_payload() {
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--json")
        .arg("--version")
        .env("NO_COLOR", "1")
        .env("EFFIGY_ACTIVE_VERSION", env!("CARGO_PKG_VERSION"))
        .output_owned()
        .expect("run effigy");

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let parsed: Value = serde_json::from_str(&stdout).expect("json parse");
    assert_eq!(parsed["schema"], "effigy.command.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["command"]["kind"], "version");
    assert_eq!(parsed["command"]["name"], "version");
    assert_eq!(parsed["result"]["schema"], "effigy.version.v1");
    assert_eq!(parsed["result"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        parsed["result"]["active_version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(parsed["result"]["binary"]["name"], "effigy");
    assert_eq!(
        parsed["result"]["binary"]["version"],
        effigy_core::build_info::package_version()
    );
    assert_eq!(
        parsed["result"]["binary"]["active_version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        parsed["result"]["binary"]["display_version"],
        format!("v{}", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(
        parsed["result"]["display"],
        format!("effigy v{}", env!("CARGO_PKG_VERSION"))
    );
}

// `cli_general_help_mentions_json_flags` was consolidated into
// `cli_general_help_renders_the_six_operator_groups` (effigy#556): both ran
// plain `--help` and asserted content facts of the same single output panel.

#[test]
fn cli_json_raw_flag_is_rejected_after_removal() {
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--json-raw")
        .arg("tasks")
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run effigy");

    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert!(stderr.contains("unknown argument: --json-raw"));
}

/// One general-help JSON contract, both argv routes.
///
/// `--json --help` and `--json help` previously had one test each asserting
/// identical fact sets (effigy#556 consolidation). The equality assertion is
/// strictly stronger than the two separate fact checks: either route
/// drifting from the shared envelope now fails by name.
#[test]
fn cli_general_help_json_envelope_is_identical_across_the_flag_and_command_routes() {
    let via_flag = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--json")
        .arg("--help")
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run effigy");
    let via_command = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("--json")
        .arg("help")
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run effigy");

    assert!(via_flag.status.success(), "{via_flag:?}");
    assert!(via_command.status.success(), "{via_command:?}");
    let flag_stdout = String::from_utf8(via_flag.stdout).expect("utf8 stdout");
    let command_stdout = String::from_utf8(via_command.stdout).expect("utf8 stdout");
    let flag_parsed: Value = serde_json::from_str(&flag_stdout).expect("json parse");
    let command_parsed: Value = serde_json::from_str(&command_stdout).expect("json parse");
    for parsed in [&flag_parsed, &command_parsed] {
        assert_eq!(parsed["schema"], "effigy.command.v1");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["command"]["kind"], "help");
        assert_eq!(parsed["command"]["name"], "general");
        assert_eq!(parsed["result"]["schema"], "effigy.help.v1");
        assert_eq!(parsed["result"]["topic"], "general");
        assert!(parsed["result"]["text"]
            .as_str()
            .is_some_and(|text| text.contains("Commands")));
    }
    assert_eq!(
        flag_parsed, command_parsed,
        "the flag and command routes must emit the same general help envelope"
    );
}

fn checked_help(root: &Path, args: &[&str]) -> String {
    let output = run_help_cli(root, args);
    assert_eq!(output.status.code(), Some(0), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).expect("utf8 help")
}

#[test]
fn cli_command_help_is_specific() {
    type HelpCase = (
        &'static str,
        Option<HelpTopic>,
        &'static [&'static str],
        &'static [&'static str],
        bool,
    );
    let root = temp_workspace("command-help");
    let cases: &[HelpCase] = &[
        (
            "tasks",
            Some(HelpTopic::Tasks),
            &[
                "tasks Help",
                "effigy tasks [--all] [--repo <PATH>] [--task <TASK_NAME>] [--resolve <SELECTOR>]",
            ],
            &["doctor Help"],
            true,
        ),
        (
            "doctor",
            Some(HelpTopic::Doctor),
            &[
                "doctor Help",
                "effigy doctor [--repo <PATH>] [--fix] [--verbose] [--json]",
            ],
            &["tasks Help"],
            false,
        ),
        (
            "docs",
            Some(HelpTopic::Docs),
            &[
                "docs Help",
                "effigy docs check links [--repo <PATH>] [<FILE>...] [--json]",
                "effigy docs check headings [--repo <PATH>] <FILE>... --require-heading <TEXT>... [--json]",
                "effigy docs check paths [--repo <PATH>] <PATH>... [--json]",
                "effigy docs check contains [--repo <PATH>] <FILE>... --require <TEXT>... [--json]",
                "effigy docs check forbidden [--repo <PATH>] <FILE>... --forbid <TEXT>... [--json]",
                "effigy docs check index [--repo <PATH>] [--policy-index <NAME>] [--dir <PATH>] [--index <PATH>] [--json]",
                "effigy docs check next-action [--repo <PATH>] [--policy <NAME>] [--json]",
                "effigy docs check workflow-paths [--repo <PATH>] [--dir <PATH>] [--json]",
                "effigy docs add-log-index [--repo <PATH>] <LOG_FILE> [--json]",
            ],
            &["contracts Help"],
            true,
        ),
        (
            "contracts",
            Some(HelpTopic::Contracts),
            &[
                "contracts Help",
                "effigy contracts check-json [--repo <PATH>] [--index <PATH>] [--contract <PATH>] [--changed-only <BASE>] [--print-selected[=text|json]] [--validate-selection] [--artifact <PATH>] [--json]",
                "--validate-selection",
            ],
            &["effigy contracts validate-selection", "docs Help"],
            false,
        ),
        (
            "release",
            Some(HelpTopic::Release),
            &[
                "release Help",
                "effigy release:preflight",
                "effigy release:metadata",
                "effigy release receipt",
            ],
            &["contracts Help"],
            true,
        ),
        (
            "container",
            Some(HelpTopic::Container),
            &[
                "container Help",
                "effigy container <NAME> up [--repo <PATH>] [--attach|--detach] [--no-vm-cache-drop] [--require-fresh-volumes] [--json]",
                "effigy container <NAME> logs [--repo <PATH>] [--service <NAME>] [--follow] [--json]",
                "effigy container <NAME> shell [--repo <PATH>] [--service <NAME>] [--command <CMD>]",
                "effigy container cache list [--repo <PATH>] [--global] [--project <NAME>] [--kind <KIND>] [--json]",
                "effigy container cache prune [--repo <PATH>] [--global] [--project <NAME>] [--kind <KIND>] [--yes] [--json]",
                "effigy container volume list --global [--orphans] [--json]",
                "effigy container <NAME> cache list [--repo <PATH>] [--json]",
                "effigy container <NAME> data list [--repo <PATH>] [--json]",
                "effigy container <NAME> data export <VOLUME> <PATH> [--repo <PATH>] [--json]",
                "effigy container [<NAME>] data dump [<FILE>|<TARGET>|<TARGET>=<FILE|OCI>]... [--db-dump <FILE>|<TARGET>|<TARGET>=<FILE|OCI>]... [--push] [--repo <PATH>] [--json]",
                "effigy container <NAME> data import <VOLUME> <PATH> [--repo <PATH>] [--yes] [--json]",
                "effigy container data seed [--db-seed <FILE|OCI>|<TARGET>=<FILE|OCI>]... [--no-prompt] [--yes] [--repo <PATH>] [--json]",
            ],
            &["distribution Help"],
            false,
        ),
        ("state", None, &[], &[], true),
    ];
    for &(command, topic, required, absent, check_alias) in cases {
        let direct = checked_help(&root, &[command, "--help"]);
        if let Some(topic) = topic {
            assert_cli_help_matches_topic(&direct, topic, false);
        }
        for marker in required {
            assert!(direct.contains(marker), "{command}: missing {marker}");
        }
        for marker in absent {
            assert!(!direct.contains(marker), "{command}: unexpected {marker}");
        }
        if check_alias {
            assert_eq!(checked_help(&root, &["help", command]), direct, "{command}");
        }
    }
}

#[test]
fn cli_repo_pulse_prints_migration_guidance() {
    let root = temp_workspace("cli-repo-pulse-migration");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.build]\nrun = \"printf ok\"\n",
    )
    .expect("write manifest");

    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .arg("repo-pulse")
        .arg("--repo")
        .arg(&root)
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("run effigy");

    assert!(!output.status.success());
    assert!(
        output.stdout.is_empty(),
        "refusal has no stdout: {output:?}"
    );
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    let diagnostic_lines = stderr
        .lines()
        .filter(|line| line.starts_with("note:") || line.starts_with("[error]"))
        .collect::<Vec<_>>();
    assert_eq!(
        diagnostic_lines,
        [
            "note: `--repo` after the task name is passed to the task; put Effigy's `--repo` before the task name",
            "[error] `repo-pulse` is no longer a built-in command. Use `effigy doctor` for consolidated health checks, or define `tasks.health` in your manifest for project-owned checks.",
        ]
    );
}

fn help_cli_command(executable: &Path, root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(executable);
    // Help parity compares complete output. Its version input must not sample
    // another test's mutable executable checkout between separate CLI calls.
    command
        .args(args)
        .current_dir(root)
        .env("NO_COLOR", "1")
        .env("EFFIGY_ACTIVE_VERSION", env!("CARGO_PKG_VERSION"));
    command
}

fn run_help_cli(root: &Path, args: &[&str]) -> Output {
    help_cli_command(Path::new(env!("CARGO_BIN_EXE_effigy")), root, args)
        .output_owned()
        .expect("run effigy")
}

#[test]
fn cli_help_repo_group_lists_only_repository_intelligence_commands() {
    let root = temp_workspace("help-group-repo");
    let output = run_help_cli(&root, &["help", "repo"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert!(stdout.contains("Repo Commands"), "got: {stdout}");
    for command in ["effigy scan", "effigy docs", "effigy contracts"] {
        assert!(stdout.contains(command), "missing {command}: {stdout}");
    }
    for foreign in [
        "effigy container",
        "effigy exec",
        "effigy release",
        "effigy deploy",
        "effigy bundle",
        "effigy skill",
    ] {
        assert!(!stdout.contains(foreign), "leaked {foreign}: {stdout}");
    }
}

#[test]
fn cli_help_parity_is_stable_across_owned_checkout_identity_changes() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-help-version-").expect("owned checkout");
    let root = fixture.path();
    write_effigy_release_root_marker(root);
    fs::write(root.join(".gitignore"), "/target/\n").unwrap();
    init_git_repo(root);
    git_commit_all(root, "private version fixture");
    let binary = root.join("target/debug/effigy");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::copy(env!("CARGO_BIN_EXE_effigy"), &binary).unwrap();
    assert_eq!(git_stdout(root, &["status", "--porcelain"]), "");

    #[cfg(unix)]
    let git_path = {
        use std::os::unix::fs::PermissionsExt;
        let dir = root.join("target");
        let shim = dir.join("git");
        fs::write(&shim, "#!/bin/sh\ntouch target/git-probed\nexit 1\n").unwrap();
        fs::set_permissions(shim, fs::Permissions::from_mode(0o755)).unwrap();
        std::env::join_paths(
            std::iter::once(dir).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap()
    };
    let invoke = |args: &[&str], pinned: bool| {
        let mut command = help_cli_command(&binary, root, args);
        if !pinned {
            command.env_remove("EFFIGY_ACTIVE_VERSION");
        }
        #[cfg(unix)]
        command.env("PATH", &git_path);
        let output = command.output_owned().expect("run owned effigy");
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let clean = format!(
        "v{}+local.{}",
        env!("CARGO_PKG_VERSION"),
        git_stdout(root, &["rev-parse", "--short=7", "HEAD"])
    );
    let dirty = format!("{clean}.dirty");
    let stamp = binary.with_extension("active-version");
    let assert_version = |version: &str| {
        assert_eq!(invoke(&["--version"], false), format!("effigy {version}\n"));
        let json: Value = serde_json::from_str(&invoke(&["--json", "--version"], false)).unwrap();
        assert_eq!(json["binary"], json["result"]["binary"]);
        assert_eq!(json["binary"]["active_version"], version);
        assert_eq!(json["binary"]["display_version"], version);
        assert_eq!(json["result"]["active_version"], version);
        assert_eq!(json["result"]["display"], format!("effigy {version}"));
    };

    assert_eq!(
        invoke(&["--version"], false),
        format!("effigy v{}\n", env!("CARGO_PKG_VERSION"))
    );
    fs::write(&stamp, &clean).unwrap();
    assert_version(&clean);
    let clean_help = invoke(&["help", "docs"], false);
    let pinned_help = invoke(&["help", "docs"], true);

    fs::write(root.join("untracked-fixture"), "owned change\n").unwrap();
    assert_eq!(invoke(&["--version"], false), format!("effigy {clean}\n"));
    fs::write(&stamp, &dirty).unwrap();
    assert_version(&dirty);
    let dirty_help = invoke(&["docs", "--help"], false);
    assert!(clean_help.contains(&clean));
    assert!(dirty_help.contains(&dirty));
    assert_ne!(clean_help, dirty_help);
    assert_eq!(
        clean_help.split_once("\ndocs Help\n").unwrap().1,
        dirty_help.split_once("\ndocs Help\n").unwrap().1,
    );
    assert_eq!(pinned_help, invoke(&["docs", "--help"], true));
    assert!(
        !root.join("target/git-probed").exists(),
        "help or version probed Git"
    );
}

#[test]
fn cli_manifest_selector_named_after_a_help_group_keeps_task_routing() {
    let root = temp_execution_workspace("help-group-selector-collision");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.repo]\nrun = \"printf repo-task\"\n",
    )
    .expect("write manifest");

    let task = run_help_cli(&root, &["repo"]);
    assert!(task.status.success());
    let task_stdout = String::from_utf8(task.stdout).expect("utf8 stdout");
    assert!(task_stdout.contains("repo-task"), "got: {task_stdout}");
    assert!(!task_stdout.contains("Repo Commands"), "got: {task_stdout}");

    let grouped = run_help_cli(&root, &["repo", "docs"]);
    let grouped_stdout = String::from_utf8(grouped.stdout).expect("utf8 stdout");
    assert!(
        !grouped_stdout.contains("Repo Commands"),
        "`effigy repo docs` must not become a grouped built-in route: {grouped_stdout}"
    );
    assert!(
        !grouped_stdout.contains("docs Help"),
        "`effigy repo docs` must not become a grouped built-in route: {grouped_stdout}"
    );

    let help = run_help_cli(&root, &["help", "repo"]);
    assert!(help.status.success());
    let help_stdout = String::from_utf8(help.stdout).expect("utf8 stdout");
    assert!(help_stdout.contains("Repo Commands"), "got: {help_stdout}");
    assert!(!help_stdout.contains("effigy graph"), "got: {help_stdout}");
}

#[test]
fn cli_unknown_help_topic_fails_with_valid_group_and_command_guidance() {
    let root = temp_workspace("help-unknown-topic");
    let output = run_help_cli(&root, &["help", "not-a-topic"]);

    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert!(
        stderr.contains("unknown help topic `not-a-topic`"),
        "got: {stderr}"
    );
    assert!(stderr.contains("effigy help <group>"), "got: {stderr}");
    assert!(stderr.contains("effigy help <command>"), "got: {stderr}");
    for group in ["work", "local", "repo", "deliver", "extend", "admin"] {
        assert!(stderr.contains(group), "missing group {group}: {stderr}");
    }
}

#[test]
fn cli_help_group_json_mode_emits_machine_readable_payload() {
    let root = temp_workspace("help-group-json");
    let output = run_help_cli(&root, &["--json", "help", "extend"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let parsed: Value = serde_json::from_str(&stdout).expect("json parse");
    assert_eq!(parsed["schema"], "effigy.command.v1");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["command"]["kind"], "help");
    assert_eq!(parsed["command"]["name"], "extend");
    assert_eq!(parsed["result"]["schema"], "effigy.help.v1");
    assert_eq!(parsed["result"]["topic"], "extend");
    assert!(parsed["result"]["text"]
        .as_str()
        .is_some_and(|text| text.contains("Extend Commands")));
}

#[test]
fn cli_general_help_renders_the_six_operator_groups() {
    let root = temp_workspace("help-general-groups");
    let output = run_help_cli(&root, &["--help"]);

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    assert_cli_help_matches_topic(&stdout, effigy_cli::HelpTopic::General, false);
    for title in [
        "Work Commands",
        "Local Commands",
        "Repo Commands",
        "Deliver Commands",
        "Extend Commands",
        "Admin Commands",
    ] {
        assert!(stdout.contains(title), "missing {title}: {stdout}");
    }
    assert!(stdout.contains("effigy help <group>"), "got: {stdout}");
    // The same panel must mention the two global flags (the removed
    // `cli_general_help_mentions_json_flags` probe's whole claim, effigy#556:
    // one spawn, one panel, every fact kept).
    assert!(stdout.contains("--json"), "got: {stdout}");
    assert!(stdout.contains("--version"), "got: {stdout}");
}

#[test]
fn cli_help_command_topic_defers_with_the_direct_command_when_a_selector_shadows_it() {
    let root = temp_execution_workspace("help-command-deferral");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.docs]\nrun = \"printf docs-task\"\n",
    )
    .expect("write manifest");

    let direct = run_help_cli(&root, &["docs", "--help"]);
    assert!(direct.status.success());
    let direct_stdout = String::from_utf8(direct.stdout).expect("utf8 stdout");
    assert!(direct_stdout.contains("docs-task"), "got: {direct_stdout}");
    assert!(!direct_stdout.contains("docs Help"), "got: {direct_stdout}");

    let via_help = run_help_cli(&root, &["help", "docs"]);
    assert_eq!(via_help.status.code(), Some(2));
    let via_help_stdout = String::from_utf8(via_help.stdout).expect("utf8 stdout");
    assert!(
        !via_help_stdout.contains("docs Help"),
        "`effigy help docs` must not resurface the deferred built-in panel: {via_help_stdout}"
    );
    let stderr = String::from_utf8(via_help.stderr).expect("utf8 stderr");
    assert!(stderr.contains("`docs` is deferred"), "got: {stderr}");
    assert!(stderr.contains("run `effigy docs --help`"), "got: {stderr}");

    let group = run_help_cli(&root, &["help", "repo"]);
    assert!(group.status.success());
    let group_stdout = String::from_utf8(group.stdout).expect("utf8 stdout");
    assert!(!group_stdout.contains("effigy docs"), "got: {group_stdout}");
    assert!(group_stdout.contains("effigy scan"), "got: {group_stdout}");
}

/// `config` and `scan` own their detailed help inside the built-in rather than
/// a typed help panel. Prove the `effigy help <name>` route reaches that owner
/// with the same facts, the same stdout, and the same exit status — and that
/// the compared output is real help, not two empty strings.
#[test]
fn cli_help_for_builtin_owned_help_matches_the_direct_command_exactly() {
    let root = temp_workspace("help-builtin-owned-parity");

    let cases: [(&str, &[&str]); 2] = [
        ("config", &["# 086 - Manifest Key Reference", "## Task"]),
        ("scan", &["god-files", "duplicate-blocks"]),
    ];

    for (command, required) in cases {
        let help = checked_help(&root, &["help", command]);
        assert!(help.len() > 200, "{command}: {help}");
        for token in required {
            assert!(help.contains(token), "{command}: missing {token}");
        }
        for token in ["Invalid command arguments", "Work Commands"] {
            assert!(!help.contains(token), "{command}: unexpected {token}");
        }
        assert_eq!(help, checked_help(&root, &[command, "--help"]), "{command}");
    }
}

#[test]
fn cli_help_for_builtin_owned_help_emits_the_same_json_envelope() {
    let root = temp_workspace("help-builtin-owned-json-parity");

    for command in ["config", "scan"] {
        let via_help = run_help_cli(&root, &["--json", "help", command]);
        let via_flag = run_help_cli(&root, &["--json", command, "--help"]);

        assert!(via_help.status.success());
        assert!(via_flag.status.success());

        let help_json: Value =
            serde_json::from_str(&String::from_utf8(via_help.stdout).expect("utf8 stdout"))
                .expect("json parse");
        let flag_json: Value =
            serde_json::from_str(&String::from_utf8(via_flag.stdout).expect("utf8 stdout"))
                .expect("json parse");

        assert_eq!(help_json["ok"], true);
        assert_eq!(help_json["command"]["kind"], "task");
        assert_eq!(help_json["command"]["name"], command);
        assert!(
            help_json["result"]["text"]
                .as_str()
                .is_some_and(|text| text.len() > 200),
            "`effigy --json help {command}` carried no substantive help text"
        );
        assert_eq!(
            help_json, flag_json,
            "`effigy --json help {command}` drifted from `effigy --json {command} --help`"
        );
    }
}

/// Help must never execute repository work. When a selector owns `config` or
/// `scan`, the direct flag answers from the repository task's declaration and
/// the `help` route refuses rather than following the shadowing selector.
#[test]
fn cli_help_for_builtin_owned_help_refuses_to_run_a_shadowing_selector() {
    let root = temp_execution_workspace("help-builtin-owned-shadowed");
    fs::write(
        root.join("effigy.toml"),
        "[tasks.config]\nrun = \"touch config-task-ran.txt\"\n[tasks.scan]\nrun = \"touch scan-task-ran.txt\"\n",
    )
    .expect("write manifest");

    for command in ["config", "scan"] {
        let marker = root.join(format!("{command}-task-ran.txt"));
        let direct = run_help_cli(&root, &[command, "--help"]);
        let direct_stdout = String::from_utf8(direct.stdout).expect("utf8 stdout");
        assert!(
            direct_stdout.contains(&format!("Task: {command}")),
            "`effigy {command} --help` should answer with the repository task: {direct_stdout}"
        );
        assert!(
            !marker.exists(),
            "`effigy {command} --help` must not execute repository work: {direct_stdout}"
        );

        let via_help = run_help_cli(&root, &["help", command]);
        assert_eq!(via_help.status.code(), Some(2));
        let help_stdout = String::from_utf8(via_help.stdout).expect("utf8 stdout");
        assert!(
            !help_stdout.contains(&format!("{command} Help")),
            "`effigy help {command}` must not resurface the built-in panel: {help_stdout}"
        );
        assert!(
            !marker.exists(),
            "`effigy help {command}` must not execute repository work: {help_stdout}"
        );
        let stderr = String::from_utf8(via_help.stderr).expect("utf8 stderr");
        assert!(
            stderr.contains(&format!("`{command}` is deferred")),
            "got: {stderr}"
        );
    }
}

#[test]
fn cli_general_and_work_help_show_grouped_public_tasks_only() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("help visibility fixture");
    let root = fixture.path();
    fs::write(
        root.join("effigy.toml"),
        r#"
[tasks.launch]
run = "printf public-marker"
group = "Development"
[tasks.hidden]
run = "printf secret-marker"
visibility = "internal"
"#,
    )
    .expect("write manifest");
    for args in [
        &["--help"][..],
        &["help"],
        &["help", "work"],
        &["--json", "help"],
    ] {
        let output = run_help_cli(root, args);
        assert!(output.status.success(), "help failed: {output:?}");
        let stdout = String::from_utf8(output.stdout).expect("utf8");
        let text = if args.contains(&"--json") {
            serde_json::from_str::<Value>(&stdout).expect("json")["result"]["text"]
                .as_str()
                .expect("help text")
                .to_owned()
        } else {
            stdout
        };
        assert!(text.contains("Repository Tasks"), "{text}");
        assert!(text.contains("Development"), "{text}");
        assert!(text.contains("launch"), "{text}");
        assert!(!text.contains("secret-marker"), "{text}");
    }
}

#[test]
fn cli_help_remains_available_when_repository_task_discovery_fails() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("invalid help fixture");
    fs::write(fixture.path().join("effigy.toml"), "[tasks.invalid\n")
        .expect("write invalid manifest");
    let output = run_help_cli(fixture.path(), &["--help"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert!(text.contains("Work Commands"));
    assert!(text.contains("repository tasks unavailable"), "{text}");
}

#[test]
fn cli_public_task_help_json_disables_forced_color() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("JSON color fixture");
    fs::write(
        fixture.path().join("effigy.toml"),
        "[tasks.launch]\nrun = 'printf launch'\ngroup = 'Development'\n",
    )
    .expect("manifest");
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(fixture.path())
        .args(["--json", "help"])
        .env("EFFIGY_COLOR", "always")
        .env_remove("NO_COLOR")
        .output_owned()
        .expect("run help");
    assert!(output.status.success());
    let payload: Value = serde_json::from_slice(&output.stdout).expect("JSON help");
    let text = payload["result"]["text"].as_str().expect("text");
    assert!(text.contains("Development"), "{text}");
    assert!(text.contains("launch"), "{text}");
    assert!(!text.contains('\u{1b}'), "{text}");
}

#[test]
fn cli_config_help_and_schema_omit_retired_vault_keys() {
    let root = temp_workspace("config-help-vault-retirement");
    for args in [
        ["config", "--help"],
        ["help", "config"],
        ["config", "--schema"],
    ] {
        let output = run_help_cli(&root, &args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("UTF-8 config output");
        if args == ["config", "--schema"] {
            let schema: Value = serde_json::from_str(&stdout).expect("schema JSON");
            let vault = schema["$defs"]["ManifestSecretsVaultConfig"]["properties"]
                .as_object()
                .expect("vault schema properties");
            assert!(vault.contains_key("path"), "{stdout}");
            assert!(vault.contains_key("generate"), "{stdout}");
            for key in ["identity", "unlock", "external"] {
                assert!(
                    !vault.contains_key(key),
                    "{args:?} advertises retired vault key {key}"
                );
            }
        } else {
            let (_, vault_section) = stdout
                .split_once("## SecretsVaultConfig")
                .expect("vault reference section");
            let (vault_section, _) = vault_section
                .split_once("\n## ")
                .expect("next reference section");
            assert!(vault_section.contains("| `path` |"), "{vault_section}");
            assert!(vault_section.contains("| `generate` |"), "{vault_section}");
            for key in ["identity", "unlock", "external"] {
                assert!(
                    !vault_section.contains(&format!("| `{key}` |")),
                    "{args:?} advertises retired vault key {key}: {vault_section}"
                );
            }
        }
        assert!(
            !stdout.contains("key-and-passphrase"),
            "{args:?} advertises a retired policy"
        );
    }
}
