use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use effigy_cli::HelpTopic;
use effigy_ui::PlainRenderer;
use serde_json::Value;

pub(super) use effigy_test_support::process::{FixtureCommandExt, OwnedChild as OwnedCliChild};

pub(super) fn assert_cli_help_matches_topic(stdout: &str, topic: HelpTopic, color: bool) {
    let mut renderer = PlainRenderer::new(Vec::<u8>::new(), color);
    effigy_cli::help::ui::render_help(&mut renderer, topic).expect("render typed help panel");
    let expected = String::from_utf8(renderer.into_inner()).expect("utf8 help panel");
    assert!(
        stdout.contains(&expected),
        "CLI route must render the exact typed {topic:?} panel\nexpected suffix:\n{expected}\nactual:\n{stdout}"
    );
}

pub(super) fn temp_workspace(name: &str) -> PathBuf {
    let root = effigy_test_support::Fixture::thread_lifetime(&format!("effigy-{name}-"))
        .expect("owned CLI fixture");
    fs::write(root.join("package.json"), "{}\n").expect("write package marker");
    root
}

/// An empty Effigy home for a command that would otherwise read the operator's
/// real one. Pass it as `EFFIGY_TEST_CONTAINERS_HOME`.
pub(super) fn private_effigy_home() -> PathBuf {
    effigy_test_support::Fixture::thread_lifetime("effigy-private-home-")
        .expect("owned private Effigy home")
}

// Use only when the real binary's invocation cwd enters task execution.
// Discovery and explicit --repo fixtures retain their separate OS-temp roots.
pub(super) fn temp_execution_workspace(name: &str) -> PathBuf {
    let root = super::execution_fixture_support::temp_workspace("effigy-cli", name);
    fs::write(root.join("package.json"), "{}\n").expect("write package marker");
    root
}

pub(super) fn write_effigy_release_root_marker(root: &Path) {
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"effigy\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Effigy release root marker");
}

pub(super) fn wait_for_path_exists(path: &Path, timeout: Duration, label: &str) {
    let started = Instant::now();
    while !path.exists() {
        assert!(
            started.elapsed() < timeout,
            "{label} was not created in time: {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn wait_for_positive_pid(path: &Path, timeout: Duration, label: &str) -> u32 {
    let started = Instant::now();
    loop {
        if let Ok(contents) = fs::read_to_string(path) {
            if let Ok(pid) = contents.trim().parse::<u32>() {
                if pid > 0 {
                    return pid;
                }
            }
        }
        assert!(
            started.elapsed() < timeout,
            "{label} did not contain a pid in time: {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn run_json_task_success(name: &str, task: &str, run: &str) -> Value {
    let root = temp_workspace(name);
    write_manifest_task(&root, task, run);

    let output = run_json_cli_command(&root, &[task]);

    assert!(output.status.success());
    parse_stdout_json(&output)
}

pub(super) fn write_manifest_task(root: &Path, task: &str, run: &str) {
    fs::write(
        root.join("effigy.toml"),
        format!("[tasks.{task}]\nrun = \"{run}\"\n"),
    )
    .expect("write manifest");
}

pub(super) fn write_release_changelog(
    root: &Path,
    unreleased_heading: &str,
    unreleased_item: &str,
    released_version: &str,
) {
    fs::write(
        root.join("CHANGELOG.md"),
        format!(
            "# Changelog\n\nAll notable changes to this project will be documented in this file.\n\n## [Unreleased]\n\n### {unreleased_heading}\n- {unreleased_item}\n\n## [{released_version}] - 2026-03-10\n\n### Fixed\n- Prior release\n"
        ),
    )
    .expect("write changelog");
}

pub(super) fn write_release_manifest(root: &Path, manifest: &str) {
    fs::write(root.join("effigy.toml"), manifest).expect("write manifest");
}

pub(super) fn write_release_cargo_fixture(
    root: &Path,
    version: &str,
    unreleased_heading: &str,
    unreleased_item: &str,
) {
    fs::write(
        root.join("Cargo.toml"),
        format!("[package]\nname = \"fixture\"\nversion = \"{version}\"\nedition = \"2021\"\n"),
    )
    .expect("write cargo manifest");
    write_release_changelog(root, unreleased_heading, unreleased_item, version);
}

pub(super) fn release_cargo_project(
    name: &str,
    version: &str,
    unreleased_heading: &str,
    unreleased_item: &str,
    manifest: &str,
) -> PathBuf {
    let root = temp_workspace(name);
    write_release_cargo_fixture(&root, version, unreleased_heading, unreleased_item);
    write_release_manifest(&root, manifest);
    root
}

pub(super) fn run_json_cli_command(root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
    command.arg("--json");
    command.arg("--repo").arg(root);
    for arg in args {
        command.arg(arg);
    }
    command
        .env("NO_COLOR", "1")
        .env("EFFIGY_TEST_CONTAINERS_HOME", private_effigy_home())
        .output_owned()
        .expect("run effigy")
}

pub(super) fn run_cli_command(root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
    command.arg("--repo").arg(root);
    for arg in args {
        command.arg(arg);
    }
    command
        .env("NO_COLOR", "1")
        .env("EFFIGY_TEST_CONTAINERS_HOME", private_effigy_home())
        .output_owned()
        .expect("run effigy")
}

pub(super) fn parse_stdout_json(output: &Output) -> Value {
    let stdout = String::from_utf8(output.stdout.clone()).expect("utf8 stdout");
    serde_json::from_str(&stdout).expect("json parse")
}

pub(super) fn init_git_repo(root: &Path) {
    let init = Command::new("git")
        .arg("init")
        .arg(root)
        .output()
        .expect("git init");
    assert!(init.status.success(), "git init failed: {init:?}");

    let email = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["config", "user.email", "effigy-tests@example.com"])
        .output()
        .expect("git config email");
    assert!(email.status.success(), "git config email failed: {email:?}");

    let name = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["config", "user.name", "Effigy Tests"])
        .output()
        .expect("git config name");
    assert!(name.status.success(), "git config name failed: {name:?}");
}

pub(super) fn git_commit_all(root: &Path, message: &str) {
    let add = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["add", "."])
        .output()
        .expect("git add");
    assert!(add.status.success(), "git add failed: {add:?}");

    let commit = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["commit", "-m", message])
        .output()
        .expect("git commit");
    assert!(commit.status.success(), "git commit failed: {commit:?}");
}

pub(super) fn init_git_repo_with_commit(root: &Path, message: &str) {
    init_git_repo(root);
    git_commit_all(root, message);
}

pub(super) fn git_stdout(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .expect("run git");
    assert!(output.status.success(), "git command failed: {output:?}");
    String::from_utf8(output.stdout)
        .expect("utf8 git stdout")
        .trim()
        .to_owned()
}

pub(super) fn attach_bare_remote(root: &Path) -> PathBuf {
    let remote = effigy_test_support::Fixture::thread_lifetime("effigy-release-remote-")
        .expect("owned bare remote fixture")
        .join("remote.git");
    let init = Command::new("git")
        .arg("init")
        .arg("--bare")
        .arg(&remote)
        .output()
        .expect("git init bare");
    assert!(init.status.success(), "git init bare failed: {init:?}");

    let add_remote = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["remote", "add", "origin"])
        .arg(&remote)
        .output()
        .expect("git remote add");
    assert!(
        add_remote.status.success(),
        "git remote add failed: {add_remote:?}"
    );

    let branch = git_stdout(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let push = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["push", "-u", "origin", &branch])
        .output()
        .expect("git push initial");
    assert!(push.status.success(), "git push initial failed: {push:?}");

    remote
}

pub(super) fn write_fake_effigy_install_repo(root: &Path, version: &str, tag: &str) -> String {
    fs::create_dir_all(root.join("src")).expect("mkdir src");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"effigy\"\nversion = \"{version}\"\nedition = \"2021\"\n\n[[bin]]\nname = \"effigy\"\npath = \"src/main.rs\"\n",
        ),
    )
    .expect("write cargo manifest");
    fs::write(
        root.join("src/main.rs"),
        format!(
            r###"use std::env;

fn main() {{
    let args = env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {{
        [flag, cmd] if flag == "--json" && cmd == "help" => {{
            println!(
                "{{}}",
                r##"{{"schema":"effigy.command.v1","ok":true,"result":{{"schema":"effigy.help.v1"}}}}"##
            );
        }}
        [cmd] if cmd == "version" => println!("effigy v{version}"),
        [cmd] if cmd == "help" => println!("Effigy Help"),
        [cmd, subcmd, shell] if cmd == "config" && subcmd == "completion" && shell == "bash" => {{
            println!("complete -F _effigy effigy");
        }}
        [cmd, subcmd, action, ..]
            if cmd == "config" && subcmd == "completion" && action == "candidates" =>
        {{
            println!("noop");
        }}
        [cmd, ..] if cmd == "tasks" || cmd == "catalog_a/tasks" => {{
            println!("noop");
        }}
        other => {{
            eprintln!("unexpected args: {{:?}}", other);
            std::process::exit(1);
        }}
    }}
}}
"###,
        ),
    )
    .expect("write main");
    init_git_repo_with_commit(root, "initial");
    let tag_output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["tag", tag])
        .output()
        .expect("git tag");
    assert!(
        tag_output.status.success(),
        "git tag failed: {tag_output:?}"
    );
    format!("file://{}", root.display())
}

pub(super) fn run_json_cli_command_with_manifest(
    name: &str,
    manifest: &str,
    args: &[&str],
) -> (PathBuf, Output, Value) {
    let root = temp_workspace(name);
    fs::write(root.join("effigy.toml"), manifest).expect("write manifest");
    let output = run_json_cli_command(&root, args);
    let parsed = parse_stdout_json(&output);
    (root, output, parsed)
}

#[test]
#[ignore = "private fake remote transport entrypoint"]
fn fixture_remote_process_child() {
    let owner = std::env::var_os("EFFIGY_FIXTURE_PROCESS_OWNER").expect("fixture owner");
    let done = std::env::var_os("EFFIGY_FIXTURE_PROCESS_DONE").expect("fixture completion");
    let script = std::env::var("EFFIGY_FIXTURE_PROCESS_SCRIPT").expect("fixture script");
    effigy_test_support::process::run_recorded(
        Command::new("sh").args(["-c", &script]).current_dir(&owner),
        Path::new(&done),
    )
    .expect("settled fake remote command");
}
