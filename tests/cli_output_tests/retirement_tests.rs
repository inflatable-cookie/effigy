use effigy_test_support::process::FixtureCommandExt;
use std::fs;
use std::process::Command;

use super::support::private_effigy_home;

#[test]
fn retirement_commands_emit_json_errors_without_effects() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("private fixture");
    fs::write(
        fixture.path().join("effigy.toml"),
        "[tasks.build]\nrun = \"touch started\"\n",
    )
    .unwrap();
    for args in [
        vec!["watch", "--once", "build"],
        vec!["tasks", "migrate", "--apply"],
        vec!["gateway", "recover", "--yes"],
        vec!["docs", "qualified", "resolve"],
        vec!["demo", "list"],
        vec!["demo", "run", "build"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(fixture.path())
            .arg("--json")
            .args(args)
            .env("NO_COLOR", "1")
            .output_owned()
            .expect("retirement command");
        assert!(!output.status.success(), "{output:?}");
        let packet: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("one JSON envelope");
        assert_eq!(packet["schema"], "effigy.command.v1");
        assert_eq!(packet["ok"], false);
        assert!(packet.to_string().contains("retired"), "{packet}");
        assert!(!fixture.path().join("started").exists());
    }
}

#[test]
fn retirement_user_catalog_is_ignored_and_preserved() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("private fixture");
    let home = fixture.path().join("home");
    let old = home.join(".effigy/catalog/retired-only");
    fs::create_dir_all(&old).unwrap();
    let sentinel = old.join("service.toml");
    fs::write(&sentinel, "malformed retired content").unwrap();
    let repo = fixture.path().join("repo");
    fs::create_dir(&repo).unwrap();
    fs::write(repo.join("effigy.toml"), "[tasks]\nbuild = \"true\"\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(&repo)
        .args(["--json", "service", "list"])
        .env("HOME", &home)
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("service list");
    assert!(output.status.success(), "{output:?}");
    let packet: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("JSON service inventory");
    assert_eq!(packet["ok"], true);
    assert!(!packet.to_string().contains("retired-only"));
    let stderr = String::from_utf8(output.stderr).unwrap();
    // v0.16 removed the one-release notice: retired user catalog state is
    // ignored silently and stays untouched on disk.
    assert!(!stderr.contains("is retired and ignored"), "{stderr}");
    assert_eq!(
        fs::read_to_string(sentinel).unwrap(),
        "malformed retired content"
    );
}

#[test]
fn retired_v015_sections_load_and_list_tasks_with_one_notice_each() {
    for (section, body, expected) in [
        (
            "scan.attention_markers",
            "[scan.attention_markers]\nwarn = 1",
            "`[scan.attention_markers]` is ignored",
        ),
        (
            "scan.comment_ratio",
            "[scan.comment_ratio]\nwarn = 1",
            "`[scan.comment_ratio]` is ignored",
        ),
        (
            "scan.generated_assets",
            "[scan.generated_assets]\nwarn = 1",
            "`[scan.generated_assets]` is ignored",
        ),
        (
            "scan.generated_in_src",
            "[scan.generated_in_src]\nwarn = 1",
            "`[scan.generated_in_src]` is ignored",
        ),
        (
            "scan.stale_suppressions",
            "[scan.stale_suppressions]\nwarn = 1",
            "`[scan.stale_suppressions]` is ignored",
        ),
        (
            "scan.boundary_violations",
            "[scan.boundary_violations]\nwarn = 1",
            "`[scan.boundary_violations]` is ignored",
        ),
        (
            "scan.dead_code",
            "[scan.dead_code]\nwarn = 1",
            "`[scan.dead_code]` is ignored",
        ),
        (
            "scan.validation_gaps",
            "[scan.validation_gaps]\nwarn = 1",
            "`[scan.validation_gaps]` is ignored",
        ),
        (
            "catalog.graph",
            "[catalog]\nalias = \"bovine\"\n\n[catalog.graph]\nsegmented = true",
            "`[catalog.graph]` is ignored",
        ),
        (
            "demos",
            "[demos.checkout]\ntitle = \"Checkout\"\nsummary = \"Pay for a cart\"\nrun = \"bun run demo\"",
            "each `[demos.<name>]` becomes a plain `[tasks.\"demo:<name>\"]`",
        ),
        (
            "shell",
            "[shell]\nrun = \"exec zsh -i\"",
            "`[shell]` is ignored",
        ),
    ] {
        let fixture =
            effigy_test_support::Fixture::new("effigy-cli-private-").expect("private fixture");
        fs::write(
            fixture.path().join("effigy.toml"),
            format!("{body}\n\n[tasks.build]\nrun = \"printf built\"\n"),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(fixture.path())
            .args(["tasks", "--all"])
            .env("NO_COLOR", "1")
            .output_owned()
            .expect("tasks inventory");
        assert!(output.status.success(), "{section}: {output:?}");
        let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
        assert!(stdout.contains("build"), "{section}: {stdout}");
        let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
        assert_eq!(
            stderr
                .matches("retired v0.15 config still loads for one release")
                .count(),
            1,
            "{section}: exactly one notice per manifest: {stderr}"
        );
        assert!(stderr.contains(expected), "{section}: {stderr}");
        assert!(stderr.contains("CHANGELOG.md"), "{section}: {stderr}");
    }
}

#[test]
fn several_retired_v015_sections_print_one_notice_per_manifest() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("private fixture");
    fs::write(
        fixture.path().join("effigy.toml"),
        r#"
[scan.attention_markers]
warn = 1

[scan.generated_in_src]
include = ["src/**"]

[catalog]
alias = "bovine"

[catalog.graph]
segmented = true

[shell]
run = "exec zsh -i"

[tasks.build]
run = "printf built"
"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(fixture.path())
        .args(["tasks"])
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("tasks inventory");
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert_eq!(
        stderr
            .matches("retired v0.15 config still loads for one release")
            .count(),
        1,
        "{stderr}"
    );
    assert_eq!(stderr.matches(" is ignored").count(), 4, "{stderr}");
}

const RETIRED_MARKER_MANIFEST: &str =
    "[scan.attention_markers]\nwarn = 1\n\n[tasks.build]\nrun = \"printf built\"\nconcurrent = [{ name = 'api', run = 'a' }, { name = 'jobs', run = 'b' }]\n";

fn retired_notice_fixture(name: &str) -> effigy_test_support::Fixture {
    let fixture = effigy_test_support::Fixture::new("effigy-cli-private-").expect(name);
    fs::write(fixture.path().join("effigy.toml"), RETIRED_MARKER_MANIFEST).unwrap();
    fixture
}

fn retired_notice_stderr(fixture: &effigy_test_support::Fixture, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(fixture.path())
        .args(args)
        .env("NO_COLOR", "1")
        .env("EFFIGY_TEST_CONTAINERS_HOME", private_effigy_home())
        .output_owned()
        .expect("effigy command");
    String::from_utf8(output.stderr).expect("utf8 stderr")
}

#[test]
fn the_retired_sections_notice_moves_to_the_json_envelope_warnings() {
    let fixture = retired_notice_fixture("retired-notice-json");
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(fixture.path())
        .args(["--json", "tasks"])
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("tasks inventory");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert!(
        !stderr.contains("retired v0.15 config"),
        "--json stderr stays quiet: {stderr}"
    );
    // stdout is one parseable document; the notice is inside it, not around it.
    let packet: serde_json::Value = serde_json::from_str(&stdout).expect("one JSON envelope");
    let warnings = packet["warnings"]
        .as_array()
        .expect("warnings array in every envelope");
    assert_eq!(warnings.len(), 1, "{packet}");
    let warning = warnings[0].as_str().expect("warning text");
    for text in [
        "retired v0.15 config still loads for one release",
        "`[scan.attention_markers]` is ignored",
        "CHANGELOG.md",
    ] {
        assert!(warning.contains(text), "{warning}");
    }
}

#[test]
fn retired_sections_notice_prints_once_for_manifests_and_bundles() {
    for bundled in [false, true] {
        let fixture = retired_notice_fixture("retired-notice-once");
        if bundled {
            let bundle = fixture.path().join("bundle");
            fs::create_dir(&bundle).unwrap();
            fs::write(bundle.join("bundle.toml"), "[bundle]\nname = 'delays'\ndescription = 'Legacy delays'\ndefaults = 'export.toml'\n").unwrap();
            fs::write(bundle.join("export.toml"), RETIRED_MARKER_MANIFEST).unwrap();
            fs::write(
                fixture.path().join("effigy.toml"),
                "[bundle]\nbase = { type = 'path', dir = 'bundle' }\n",
            )
            .unwrap();
        }
        let first = retired_notice_stderr(&fixture, &["tasks"]);
        let second = retired_notice_stderr(&fixture, &["tasks"]);
        assert!(
            !second.contains("retired v0.15 config"),
            "the checkout already named this manifest: {second}"
        );
        let doctor = retired_notice_stderr(&fixture, &["doctor"]);
        for notice in [&first, &doctor] {
            for text in [
                "retired v0.15 config still loads for one release",
                "`[scan.attention_markers]` is ignored",
            ] {
                assert_eq!(notice.matches(text).count(), 1, "{notice}");
            }
        }
        fs::write(
            fixture.path().join("effigy.toml"),
            "[shell]\nrun = \"exec zsh -i\"\n\n[tasks.build]\nrun = \"printf built\"\n",
        )
        .unwrap();
        let edited = retired_notice_stderr(&fixture, &["tasks"]);
        assert!(
            edited.contains("`[shell]` is ignored"),
            "an edited manifest is named again: {edited}"
        );
    }
}

/// A manifest, or a pinned bundle that lags behind Effigy, that still sets a
/// removed ordering key is refused with the file and the entry named.
#[test]
fn removed_ordering_keys_are_refused_naming_the_file_and_the_entry() {
    let with_timer = "[tasks.dev]\nmode = 'tui'\nconcurrent = [{ name = 'jobs', run = 'b', start_after_ms = 1500 }]\n";
    let with_background = "[containers.web]\nprimary_service = 'app'\n[[containers.web.host_processes]]\nname = 'worker'\nrun = 'w'\nbackground = true\n";
    for (bundled, manifest, consumer, expected) in [
        (
            false,
            with_timer,
            "",
            [
                "`start_after_ms` was removed",
                "effigy.toml",
                "task `dev` profile `default` entry `jobs`",
            ],
        ),
        (
            true,
            with_timer,
            "",
            [
                "`start_after_ms` was removed",
                "export.toml",
                "task `dev` profile `default` entry `jobs`",
            ],
        ),
        (
            false,
            with_background,
            "",
            [
                "`background` was removed",
                "effigy.toml",
                "container `web` host process `worker`",
            ],
        ),
        (
            true,
            with_background,
            "",
            [
                "`background` was removed",
                "export.toml",
                "container `web` host process `worker`",
            ],
        ),
        (
            true,
            with_timer,
            "[tasks.dev]\ndescription = 'overridden by the consumer'\n",
            [
                "`start_after_ms` was removed",
                "export.toml",
                "task `dev` profile `default` entry `jobs`",
            ],
        ),
        (
            true,
            with_background,
            "[containers.web]\nstartup_grace_secs = 5\n",
            [
                "`background` was removed",
                "export.toml",
                "container `web` host process `worker`",
            ],
        ),
    ] {
        let fixture = retired_notice_fixture("removed-ordering-keys");
        if bundled {
            let bundle = fixture.path().join("bundle");
            fs::create_dir(&bundle).unwrap();
            fs::write(
                bundle.join("bundle.toml"),
                "[bundle]\nname = 'lagging'\ndescription = 'Pinned'\ndefaults = 'export.toml'\n",
            )
            .unwrap();
            fs::write(bundle.join("export.toml"), manifest).unwrap();
            fs::write(
                fixture.path().join("effigy.toml"),
                format!("[bundle]\nbase = {{ type = 'path', dir = 'bundle' }}\n\n{consumer}"),
            )
            .unwrap();
        } else {
            fs::write(fixture.path().join("effigy.toml"), manifest).unwrap();
        }
        let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
            .current_dir(fixture.path())
            .args(["tasks"])
            .env("NO_COLOR", "1")
            .output_owned()
            .expect("tasks inventory");
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
        for text in expected {
            assert!(stderr.contains(text), "{text}: {stderr}");
        }
    }
}

#[test]
fn a_nested_effigy_invocation_keeps_the_retired_notice_quiet() {
    let fixture = retired_notice_fixture("retired-notice-nested");
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(fixture.path())
        .args(["tasks"])
        .env("EFFIGY_INTERNAL_SUPPRESS_HEADER", "1")
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("nested tasks inventory");
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).expect("utf8 stderr");
    assert!(
        !stderr.contains("retired v0.15 config"),
        "a nested invocation stays quiet: {stderr}"
    );
    // The parent's own invocation still names it for this checkout.
    let parent = retired_notice_stderr(&fixture, &["tasks"]);
    assert!(
        parent.contains("retired v0.15 config still loads for one release"),
        "{parent}"
    );
}

#[test]
fn retired_demo_command_gives_the_task_recipe() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("private fixture");
    fs::write(
        fixture.path().join("effigy.toml"),
        "[tasks.build]\nrun = \"true\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(fixture.path())
        .arg("demo")
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("retired demo command");
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("`effigy demo` is retired in v0.15"),
        "{stderr}"
    );
    assert!(
        stderr.contains("`[tasks.\"demo:<name>\"]`"),
        "the retirement must give the conversion recipe: {stderr}"
    );
    assert!(
        !stderr.contains("external tool"),
        "recording sessions elsewhere is no longer the answer: {stderr}"
    );
    assert!(stderr.contains("CHANGELOG.md"), "{stderr}");
}

#[test]
fn retired_deploy_command_explains_removal_and_project_task() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("private fixture");
    fs::write(
        fixture.path().join("effigy.toml"),
        "[tasks.build]\nrun = \"true\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(fixture.path())
        .arg("deploy")
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("retired deploy command");
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("`effigy deploy` was removed"),
        "expected removal notice: {stderr}"
    );
    assert!(
        stderr.contains("[tasks.deploy]"),
        "expected project task guidance: {stderr}"
    );
}

#[test]
fn project_defined_deploy_task_runs_and_receives_arguments() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("private fixture");
    fs::write(
        fixture.path().join("effigy.toml"),
        "[tasks.deploy]\nrun = \"printf 'project-deploy:%s\\n' {args}\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(fixture.path())
        .args(["deploy", "production", "--dry-run"])
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("project deploy task");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("project-deploy:production\n")
            && stdout.contains("project-deploy:--dry-run\n"),
        "expected project deploy task to receive arguments: {stdout}"
    );
}

#[test]
fn retired_config_target_demos_fails_with_its_explanation() {
    let fixture =
        effigy_test_support::Fixture::new("effigy-cli-private-").expect("private fixture");
    fs::write(
        fixture.path().join("effigy.toml"),
        "[tasks.build]\nrun = \"true\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_effigy"))
        .current_dir(fixture.path())
        .args(["config", "--target", "demos"])
        .env("NO_COLOR", "1")
        .output_owned()
        .expect("config target demos");
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("`effigy config --target demos` was removed in v0.15"),
        "{stderr}"
    );
    assert!(
        stderr.contains("`[tasks.\"demo:<name>\"]`"),
        "the config error must give the conversion recipe: {stderr}"
    );
    assert!(
        stderr.contains("group = \"Demos\""),
        "the config error must name the optional group: {stderr}"
    );
    assert!(stderr.contains("CHANGELOG.md"), "{stderr}");
    assert!(
        !stderr.contains("supported: manifest"),
        "the generic choice list must not stand in for the retirement reason: {stderr}"
    );
}

/// A manifest that still sets `[containers.web].compose_file` is refused at
/// load, before any command writes or reaches the container runtime.
#[cfg(unix)]
#[test]
fn retired_compose_file_is_refused_before_any_write_or_runtime_call() {
    use crate::fake_containers::{Backend, FakeContainers};

    let fake = FakeContainers::new("effigy-compose-file-retired-", Backend::Docker);
    fs::write(
        fake.root.join("effigy.toml"),
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\n",
    )
    .unwrap();
    fs::write(
        fake.root.join("compose.yml"),
        "services:\n  app:\n    image: busybox\n",
    )
    .unwrap();
    for args in [
        &["tasks"][..],
        &["container", "up"],
        &["container", "render"],
    ] {
        let output = fake.run(args);
        assert!(!output.status.success(), "{args:?}: {output:?}");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            text.contains("`[containers.web].compose_file` is no longer supported"),
            "{args:?}: {text}"
        );
        assert!(
            text.contains("v0.21.0 is the last version"),
            "{args:?}: {text}"
        );
        assert!(!fake.root.join(".effigy").exists(), "{args:?} wrote state");
        assert!(
            !fake.root.join("infra/dev/catalog").exists(),
            "{args:?} wrote a catalog fragment"
        );
        assert_eq!(fake.calls(), "", "{args:?} reached the container runtime");
    }

    let migrate = fake.run(&["container", "migrate", "web"]);
    assert!(!migrate.status.success(), "{migrate:?}");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&migrate.stdout),
        String::from_utf8_lossy(&migrate.stderr)
    );
    assert!(
        text.contains(
            "`effigy container migrate` was removed with `compose_file`: v0.21.0 is the last version"
        ),
        "{text}"
    );
    assert!(!fake.root.join(".effigy").exists());
    assert!(!fake.root.join("infra/dev/catalog").exists());
    assert_eq!(fake.calls(), "");
    let manifest = fs::read_to_string(fake.root.join("effigy.toml")).unwrap();
    assert!(
        manifest.contains("compose_file"),
        "migrate must not rewrite"
    );
}
