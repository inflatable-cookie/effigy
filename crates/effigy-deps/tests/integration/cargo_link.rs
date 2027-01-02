use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use effigy_deps::{
    execute_cargo_link, execute_cargo_unlink, CargoLinkOutcome, CargoLockBaseline,
    CargoLockBaselineStore, CargoLockBaselines, CargoLockfileState, CargoUnlinkOutcome,
    CargoVersionTransition, DepsError, ProcessOutput, ProcessRequest, ReadOnlyProcess,
    RepoLinkStateStore, VerificationStatus,
};
use effigy_test_support::cargo::{fixture_cargo_home, isolate_command};
use tempfile::TempDir;

/// Keeps every `cargo` process started by `effigy_deps` inside a private
/// `CARGO_HOME` sibling of the consumer repo (so `effigy_deps` never walks
/// `cargo-home/git/checkouts` as a consumer manifest and `git status` stays
/// clean) and out of the outer build directory.
struct IsolatedReadOnlyProcess {
    _cargo_home_dir: TempDir,
    cargo_home: PathBuf,
}

impl IsolatedReadOnlyProcess {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let cargo_home = fixture_cargo_home(dir.path());
        Self {
            _cargo_home_dir: dir,
            cargo_home,
        }
    }

    fn cargo_home(&self) -> &Path {
        &self.cargo_home
    }
}

impl ReadOnlyProcess for IsolatedReadOnlyProcess {
    fn run(&self, request: &ProcessRequest) -> Result<ProcessOutput, DepsError> {
        let mut command = Command::new(&request.program);
        command.args(&request.args).current_dir(&request.cwd);
        if request.program == "cargo" {
            isolate_command(&mut command, &self.cargo_home);
        }
        let output = command.output().map_err(|source| DepsError::ProcessSpawn {
            program: request.program.clone(),
            cwd: request.cwd.clone(),
            source,
        })?;
        let result = ProcessOutput {
            status: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        if output.status.success() {
            Ok(result)
        } else {
            Err(DepsError::ProcessFailed {
                program: request.program.clone(),
                cwd: request.cwd.clone(),
                status: result.status,
                stderr: result.stderr,
            })
        }
    }
}

fn run_cargo(cwd: &Path, cargo_home: &Path, args: &[&str]) -> String {
    let mut command = Command::new("cargo");
    command.args(args).current_dir(cwd);
    isolate_command(&mut command, cargo_home);
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("failed to run cargo: {error}"));
    assert!(
        output.status.success(),
        "cargo {} failed in {}:\n{}",
        args.join(" "),
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn write(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
}

fn run(cwd: &Path, program: &str, args: &[&str]) -> String {
    let output = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap_or_else(|error| panic!("failed to run {program}: {error}"));
    assert!(
        output.status.success(),
        "{program} {} failed in {}:\n{}",
        args.join(" "),
        cwd.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn create_library() -> TempDir {
    create_named_library(
        "effigy-link-fixture-core",
        "effigy-link-fixture-protocol",
        "0.1.0",
    )
}

fn create_named_library(core: &str, protocol: &str, version: &str) -> TempDir {
    let library = TempDir::new().unwrap();
    write(
        &library.path().join("Cargo.toml"),
        "[workspace]\nmembers=['crates/core','crates/protocol']\nresolver='2'\n",
    );
    write(
        &library.path().join("crates/protocol/Cargo.toml"),
        &format!("[package]\nname='{protocol}'\nversion='{version}'\nedition='2021'\n"),
    );
    write(
        &library.path().join("crates/protocol/src/lib.rs"),
        "pub fn value() -> u8 { 42 }\n",
    );
    write(
        &library.path().join("crates/core/Cargo.toml"),
        &format!(
            "[package]\nname='{core}'\nversion='{version}'\nedition='2021'\n[dependencies]\n{protocol}={{path='../protocol'}}\n"
        ),
    );
    write(
        &library.path().join("crates/core/src/lib.rs"),
        &format!(
            "pub const LINK_PROBE: u8 = 1;\npub fn value() -> u8 {{ {}::value() }}\n",
            protocol.replace('-', "_")
        ),
    );
    run(library.path(), "git", &["init", "-q"]);
    run(
        library.path(),
        "git",
        &["config", "user.email", "effigy-fixture@example.test"],
    );
    run(
        library.path(),
        "git",
        &["config", "user.name", "Effigy Fixture"],
    );
    run(library.path(), "git", &["add", "."]);
    run(library.path(), "git", &["commit", "-qm", "fixture"]);
    run(library.path(), "git", &["tag", &format!("v{version}")]);
    library
}

/// Move the library checkout onto an unreleased candidate: the tag still names
/// the released version, the working tree carries the next one.
fn bump_library_version(library_root: &Path, from: &str, to: &str) {
    for member in ["crates/core", "crates/protocol"] {
        let manifest = library_root.join(member).join("Cargo.toml");
        let raw = fs::read_to_string(&manifest).unwrap();
        let bumped = raw.replace(&format!("version='{from}'"), &format!("version='{to}'"));
        assert_ne!(raw, bumped, "library manifest did not declare v{from}");
        write(&manifest, &bumped);
    }
    run(library_root, "git", &["commit", "-qam", "candidate bump"]);
}

fn git_dependency(git_url: &str, version: &str) -> String {
    format!("{{git='{git_url}',tag='v{version}'}}")
}

/// A Git pin that also constrains the version, so a later candidate can never
/// satisfy it.
fn exact_git_dependency(git_url: &str, version: &str) -> String {
    format!("{{git='{git_url}',tag='v{version}',version='={version}'}}")
}

fn consumer_manifest(name: &str, dependency: &str) -> String {
    format!(
        "[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n[dependencies]\neffigy-link-fixture-core={dependency}\n"
    )
}

fn prepare_consumer(repo: &Path, cargo_home: &Path, roots: &[PathBuf], dependency: &str) {
    for (index, root) in roots.iter().enumerate() {
        write(
            &root.join("Cargo.toml"),
            &consumer_manifest(&format!("effigy-link-consumer-{index}"), dependency),
        );
        write(
            &root.join("src/lib.rs"),
            "pub fn consumer() -> u8 { effigy_link_fixture_core::value() }\n",
        );
        run_cargo(
            repo,
            cargo_home,
            &[
                "generate-lockfile",
                "--manifest-path",
                root.join("Cargo.toml").to_str().unwrap(),
            ],
        );
    }
    run(repo, "git", &["init", "-q"]);
    run(
        repo,
        "git",
        &["config", "user.email", "effigy-fixture@example.test"],
    );
    run(repo, "git", &["config", "user.name", "Effigy Fixture"]);
    run(repo, "git", &["add", "."]);
    run(repo, "git", &["commit", "-qm", "consumer fixture"]);
}

fn assert_real_round_trip(roots: Vec<PathBuf>) {
    let library = create_library();
    let library_root = fs::canonicalize(library.path()).unwrap();
    let git_url = format!("file://{}", library_root.display());
    let repo_temp = TempDir::new().unwrap();
    let repo = fs::canonicalize(repo_temp.path()).unwrap();
    let process = IsolatedReadOnlyProcess::new();
    let cargo_home = process.cargo_home();
    let roots = roots
        .into_iter()
        .map(|root| repo.join(root))
        .collect::<Vec<_>>();
    prepare_consumer(
        &repo,
        cargo_home,
        &roots,
        &git_dependency(&git_url, "0.1.0"),
    );

    let report = execute_cargo_link(&repo, &library_root, false, &process).unwrap();

    assert_eq!(report.outcome, CargoLinkOutcome::Applied);
    assert_eq!(report.verification.status, VerificationStatus::Passed);
    assert!(
        report.plan.version_transitions.is_empty(),
        "a same-version link must not refresh anything: {:#?}",
        report.plan.version_transitions
    );
    assert_eq!(report.verification.evidence.len(), roots.len() * 2);
    assert!(report
        .verification
        .evidence
        .iter()
        .all(|evidence| evidence.observed_source == Some(evidence.expected_source.clone())));
    assert!(repo.join(".cargo/config.toml").exists());
    assert_eq!(
        RepoLinkStateStore::for_repo(&repo)
            .read()
            .unwrap()
            .links
            .len(),
        1
    );

    write(
        &library_root.join("crates/core/src/lib.rs"),
        "pub const LINK_PROBE: u8 = 2;\npub fn value() -> u8 { effigy_link_fixture_protocol::value() }\n",
    );
    for root in &roots {
        write(
            &root.join("src/lib.rs"),
            "const _: [(); 2] = [(); effigy_link_fixture_core::LINK_PROBE as usize];\npub fn consumer() -> u8 { effigy_link_fixture_core::value() }\n",
        );
        run_cargo(
            &repo,
            cargo_home,
            &[
                "check",
                "--manifest-path",
                root.join("Cargo.toml").to_str().unwrap(),
            ],
        );
        write(
            &root.join("src/lib.rs"),
            "pub fn consumer() -> u8 { effigy_link_fixture_core::value() }\n",
        );
    }

    let unlink = execute_cargo_unlink(&repo, &library_root, false, &process).unwrap();
    assert_eq!(unlink.outcome, CargoUnlinkOutcome::Unlinked, "{unlink:#?}");
    assert_eq!(unlink.verification.status, VerificationStatus::Passed);
    assert!(unlink
        .lockfiles
        .iter()
        .all(|lock| lock.after_state == CargoLockfileState::Clean));
    assert!(!repo.join(".cargo/config.toml").exists());
    assert!(!RepoLinkStateStore::for_repo(&repo).path().exists());
    for root in &roots {
        run_cargo(
            &repo,
            cargo_home,
            &[
                "check",
                "--manifest-path",
                root.join("Cargo.toml").to_str().unwrap(),
            ],
        );
        let status = run(
            &repo,
            "git",
            &[
                "status",
                "--porcelain=v1",
                "--",
                root.join("Cargo.lock").to_str().unwrap(),
            ],
        );
        assert!(status.is_empty(), "Cargo.lock remained dirty: {status}");
    }
}

#[test]
fn real_flat_git_dependency_resolves_the_full_local_closure() {
    assert_real_round_trip(vec![PathBuf::new()]);
}

#[test]
fn real_nested_git_dependencies_share_the_repo_root_patch_and_verify_per_workspace() {
    assert_real_round_trip(vec![PathBuf::from("apps/one"), PathBuf::from("apps/two")]);
}

#[test]
fn managed_link_can_be_planned_and_applied_again_after_library_head_changes() {
    let library = create_library();
    let library_root = fs::canonicalize(library.path()).unwrap();
    let git_url = format!("file://{}", library_root.display());
    let repo_temp = TempDir::new().unwrap();
    let repo = fs::canonicalize(repo_temp.path()).unwrap();
    let process = IsolatedReadOnlyProcess::new();
    prepare_consumer(
        &repo,
        process.cargo_home(),
        std::slice::from_ref(&repo),
        &git_dependency(&git_url, "0.1.0"),
    );

    let first = execute_cargo_link(&repo, &library_root, false, &process).unwrap();
    assert_eq!(first.outcome, CargoLinkOutcome::Applied, "{first:#?}");
    assert_eq!(first.verification.status, VerificationStatus::Passed);
    let config_path = repo.join(".cargo/config.toml");
    let ledger_path = RepoLinkStateStore::for_repo(&repo).path().to_path_buf();
    let lock_path = repo.join("Cargo.lock");
    let ignore_path = repo.join(".gitignore");
    let config_before = fs::read(&config_path).unwrap();
    let ledger_before = fs::read(&ledger_path).unwrap();
    let lock_before = fs::read(&lock_path).unwrap();
    let ignore_before = fs::read(&ignore_path).unwrap();

    let dry_run = execute_cargo_link(&repo, &library_root, true, &process).unwrap();
    assert_eq!(dry_run.outcome, CargoLinkOutcome::DryRun, "{dry_run:#?}");
    assert!(dry_run.plan.operation.changes.is_empty());
    assert_eq!(fs::read(&config_path).unwrap(), config_before);
    assert_eq!(fs::read(&ledger_path).unwrap(), ledger_before);
    assert_eq!(fs::read(&lock_path).unwrap(), lock_before);
    assert_eq!(fs::read(&ignore_path).unwrap(), ignore_before);

    let repeated = execute_cargo_link(&repo, &library_root, false, &process).unwrap();
    assert_eq!(repeated.outcome, CargoLinkOutcome::Applied, "{repeated:#?}");
    assert_eq!(repeated.verification.status, VerificationStatus::Passed);
    assert!(repeated.plan.operation.changes.is_empty());
    assert_eq!(fs::read(&config_path).unwrap(), config_before);
    assert_eq!(fs::read(&ledger_path).unwrap(), ledger_before);
    assert_eq!(fs::read(&lock_path).unwrap(), lock_before);
    assert_eq!(fs::read(&ignore_path).unwrap(), ignore_before);

    let old_head = run(&library_root, "git", &["rev-parse", "HEAD"]);
    write(
        &library_root.join("crates/core/src/lib.rs"),
        "pub const LINK_PROBE: u8 = 2;\npub fn value() -> u8 { effigy_link_fixture_protocol::value() }\n",
    );
    run(&library_root, "git", &["add", "crates/core/src/lib.rs"]);
    run(
        &library_root,
        "git",
        &["commit", "-qm", "update linked library source"],
    );
    assert_ne!(run(&library_root, "git", &["rev-parse", "HEAD"]), old_head);

    let refreshed = execute_cargo_link(&repo, &library_root, false, &process).unwrap();
    assert_eq!(
        refreshed.outcome,
        CargoLinkOutcome::Applied,
        "{refreshed:#?}"
    );
    assert_eq!(refreshed.verification.status, VerificationStatus::Passed);
    assert!(refreshed.plan.operation.changes.is_empty());
    assert_eq!(fs::read(&config_path).unwrap(), config_before);
    assert_eq!(fs::read(&ledger_path).unwrap(), ledger_before);
    assert_eq!(fs::read(&lock_path).unwrap(), lock_before);
    assert_eq!(fs::read(&ignore_path).unwrap(), ignore_before);
}

#[test]
fn compatible_hand_managed_patch_is_adopted_without_dry_run_lock_churn() {
    let library = create_library();
    let library_root = fs::canonicalize(library.path()).unwrap();
    let git_url = format!("file://{}", library_root.display());
    let repo_temp = TempDir::new().unwrap();
    let repo = fs::canonicalize(repo_temp.path()).unwrap();
    let process = IsolatedReadOnlyProcess::new();
    prepare_consumer(
        &repo,
        process.cargo_home(),
        std::slice::from_ref(&repo),
        &git_dependency(&git_url, "0.1.0"),
    );
    write(&repo.join(".gitignore"), ".cargo/config.toml\n.effigy/\n");
    run(&repo, "git", &["add", ".gitignore"]);
    run(&repo, "git", &["commit", "-qm", "ignore local link state"]);

    let manual_config = format!(
        "# existing local Signal patch\n[net]\ngit-fetch-with-cli = true\n\n[patch.\"{git_url}\"]\neffigy-link-fixture-core = {{ path = \"{}\" }}\neffigy-link-fixture-protocol = {{ path = \"{}\" }}\n",
        library_root.join("crates/core").display(),
        library_root.join("crates/protocol").display()
    );
    write(&repo.join(".cargo/config.toml"), &manual_config);
    let lock_before = fs::read(repo.join("Cargo.lock")).unwrap();

    let unlink_dry_run = execute_cargo_unlink(&repo, &library_root, true, &process).unwrap();
    assert_eq!(unlink_dry_run.outcome, CargoUnlinkOutcome::DryRun);
    assert!(unlink_dry_run
        .plan
        .operation
        .warnings
        .iter()
        .any(|warning| warning.contains("pre-Effigy Cargo patch")));
    assert_eq!(
        fs::read_to_string(repo.join(".cargo/config.toml")).unwrap(),
        manual_config
    );
    assert_eq!(fs::read(repo.join("Cargo.lock")).unwrap(), lock_before);

    let direct_unlink = execute_cargo_unlink(&repo, &library_root, false, &process).unwrap();
    assert_eq!(
        direct_unlink.outcome,
        CargoUnlinkOutcome::Unlinked,
        "{direct_unlink:#?}"
    );
    assert_eq!(
        direct_unlink.verification.status,
        VerificationStatus::Passed
    );
    assert!(!fs::read_to_string(repo.join(".cargo/config.toml"))
        .unwrap()
        .contains("[patch."));
    assert_eq!(fs::read(repo.join("Cargo.lock")).unwrap(), lock_before);
    write(&repo.join(".cargo/config.toml"), &manual_config);

    let dry_run = execute_cargo_link(&repo, &library_root, true, &process).unwrap();

    assert_eq!(dry_run.outcome, CargoLinkOutcome::DryRun);
    assert!(dry_run
        .plan
        .operation
        .warnings
        .iter()
        .any(|warning| warning.contains("adopting 1 compatible hand-managed")));
    assert_eq!(
        fs::read_to_string(repo.join(".cargo/config.toml")).unwrap(),
        manual_config
    );
    assert_eq!(fs::read(repo.join("Cargo.lock")).unwrap(), lock_before);
    assert!(!RepoLinkStateStore::for_repo(&repo).path().exists());

    let link = execute_cargo_link(&repo, &library_root, false, &process).unwrap();
    assert_eq!(link.outcome, CargoLinkOutcome::Applied, "{link:#?}");
    assert_eq!(link.verification.status, VerificationStatus::Passed);
    let managed_config = fs::read_to_string(repo.join(".cargo/config.toml")).unwrap();
    assert!(managed_config.contains("# existing local Signal patch"));
    assert!(managed_config.contains("[net]"));
    assert_eq!(managed_config.matches("# >>> effigy deps cargo").count(), 1);

    let unlink = execute_cargo_unlink(&repo, &library_root, false, &process).unwrap();
    assert_eq!(unlink.outcome, CargoUnlinkOutcome::Unlinked, "{unlink:#?}");
    assert_eq!(unlink.verification.status, VerificationStatus::Passed);
    let unlinked_config = fs::read_to_string(repo.join(".cargo/config.toml")).unwrap();
    assert!(unlinked_config.contains("# existing local Signal patch"));
    assert!(unlinked_config.contains("[net]"));
    assert!(!unlinked_config.contains("[patch."));
    assert!(!unlinked_config.contains("effigy deps cargo"));
    assert_eq!(fs::read(repo.join("Cargo.lock")).unwrap(), lock_before);
    assert!(!RepoLinkStateStore::for_repo(&repo).path().exists());
}

#[test]
fn unlink_preserves_foreign_cargo_state_and_another_active_library() {
    let first = create_library();
    let second = create_named_library(
        "effigy-link-other-core",
        "effigy-link-other-protocol",
        "0.1.0",
    );
    let first_root = fs::canonicalize(first.path()).unwrap();
    let second_root = fs::canonicalize(second.path()).unwrap();
    let first_url = format!("file://{}", first_root.display());
    let second_url = format!("file://{}", second_root.display());
    let repo_temp = TempDir::new().unwrap();
    let repo = fs::canonicalize(repo_temp.path()).unwrap();
    let process = IsolatedReadOnlyProcess::new();
    let cargo_home = process.cargo_home();
    write(
        &repo.join("Cargo.toml"),
        &format!(
            "[package]\nname='effigy-link-two-libraries'\nversion='0.1.0'\nedition='2021'\n[dependencies]\neffigy-link-fixture-core={{git='{first_url}',tag='v0.1.0'}}\neffigy-link-other-core={{git='{second_url}',tag='v0.1.0'}}\n"
        ),
    );
    write(&repo.join("src/lib.rs"), "pub fn consumer() {}\n");
    write(&repo.join(".gitignore"), ".cargo/config.toml\n.effigy/\n");
    run_cargo(&repo, cargo_home, &["generate-lockfile"]);
    run(&repo, "git", &["init", "-q"]);
    run(
        &repo,
        "git",
        &["config", "user.email", "effigy-fixture@example.test"],
    );
    run(&repo, "git", &["config", "user.name", "Effigy Fixture"]);
    run(&repo, "git", &["add", "."]);
    run(&repo, "git", &["commit", "-qm", "consumer fixture"]);
    let foreign_config = "# foreign cargo config\n[net]\ngit-fetch-with-cli = true\n";
    let foreign_credentials = "[registry]\ntoken = 'fixture'\n";
    write(&repo.join(".cargo/config.toml"), foreign_config);
    write(&repo.join(".cargo/credentials.toml"), foreign_credentials);

    let first_link = execute_cargo_link(&repo, &first_root, false, &process).unwrap();
    let second_link = execute_cargo_link(&repo, &second_root, false, &process).unwrap();
    assert_eq!(
        first_link.outcome,
        CargoLinkOutcome::Applied,
        "{first_link:#?}"
    );
    assert_eq!(
        second_link.outcome,
        CargoLinkOutcome::Applied,
        "{second_link:#?}"
    );
    let before = fs::read_to_string(repo.join(".cargo/config.toml")).unwrap();
    let second_marker = format!("# >>> effigy deps cargo {} >>>", second_root.display());
    let second_block_start = before.find(&second_marker).unwrap();
    let second_block = before[second_block_start..].to_owned();

    let unlink = execute_cargo_unlink(&repo, &first_root, false, &process).unwrap();

    assert_eq!(unlink.outcome, CargoUnlinkOutcome::Unlinked);
    assert_eq!(unlink.verification.status, VerificationStatus::Passed);
    assert!(unlink
        .lockfiles
        .iter()
        .all(|lock| lock.after_state == CargoLockfileState::ActiveLinks));
    let after = fs::read_to_string(repo.join(".cargo/config.toml")).unwrap();
    assert!(after.starts_with(foreign_config));
    assert!(after.ends_with(&second_block));
    assert_eq!(
        fs::read_to_string(repo.join(".cargo/credentials.toml")).unwrap(),
        foreign_credentials
    );
    let state = RepoLinkStateStore::for_repo(&repo).read().unwrap();
    assert_eq!(state.links.len(), 1);
    assert_eq!(state.links[0].key.library_path, second_root);

    let config_before_refusal = fs::read_to_string(repo.join(".cargo/config.toml")).unwrap();
    let state_before_refusal =
        fs::read_to_string(RepoLinkStateStore::for_repo(&repo).path()).unwrap();
    let lock_path = repo.join("Cargo.lock");
    let lock = fs::read_to_string(&lock_path).unwrap();
    assert!(lock.contains("version = 4"));
    write(&lock_path, &lock.replacen("version = 4", "version = 3", 1));

    let refused = execute_cargo_unlink(&repo, &second_root, false, &process).unwrap();
    assert_eq!(refused.outcome, CargoUnlinkOutcome::VerificationFailed);
    assert!(refused.applied_files.is_empty());
    assert_eq!(
        refused.lockfiles[0].before_state,
        CargoLockfileState::UnexpectedDrift
    );
    assert_eq!(
        fs::read_to_string(repo.join(".cargo/config.toml")).unwrap(),
        config_before_refusal
    );
    assert_eq!(
        fs::read_to_string(RepoLinkStateStore::for_repo(&repo).path()).unwrap(),
        state_before_refusal
    );
}

/// The released tag and the local candidate carry different versions, so the
/// consumer lockfile pins a version the patch cannot supply.
fn create_release_library(version: &str) -> TempDir {
    create_named_library(
        "effigy-link-fixture-core",
        "effigy-link-fixture-protocol",
        version,
    )
}

#[test]
fn real_version_transition_links_the_local_candidate_over_the_pinned_release() {
    let library = create_release_library("0.4.3");
    let library_root = fs::canonicalize(library.path()).unwrap();
    let git_url = format!("file://{}", library_root.display());
    let repo_temp = TempDir::new().unwrap();
    let repo = fs::canonicalize(repo_temp.path()).unwrap();
    let process = IsolatedReadOnlyProcess::new();
    let cargo_home = process.cargo_home();
    prepare_consumer(
        &repo,
        cargo_home,
        std::slice::from_ref(&repo),
        &git_dependency(&git_url, "0.4.3"),
    );
    let baseline = fs::read_to_string(repo.join("Cargo.lock")).unwrap();
    assert!(baseline.contains("version = \"0.4.3\""), "{baseline}");
    bump_library_version(&library_root, "0.4.3", "0.4.4");

    let report = execute_cargo_link(&repo, &library_root, false, &process).unwrap();

    assert_eq!(report.outcome, CargoLinkOutcome::Applied, "{report:#?}");
    assert_eq!(report.verification.status, VerificationStatus::Passed);
    assert_eq!(
        report.plan.version_transitions,
        [
            CargoVersionTransition {
                consumer_root: repo.clone(),
                package: "effigy-link-fixture-core".to_owned(),
                locked_version: "0.4.3".to_owned(),
                local_version: "0.4.4".to_owned(),
            },
            CargoVersionTransition {
                consumer_root: repo.clone(),
                package: "effigy-link-fixture-protocol".to_owned(),
                locked_version: "0.4.3".to_owned(),
                local_version: "0.4.4".to_owned(),
            },
        ]
    );
    let linked = fs::read_to_string(repo.join("Cargo.lock")).unwrap();
    assert!(!linked.contains("[[patch.unused]]"), "{linked}");
    assert!(linked.contains("version = \"0.4.4\""), "{linked}");
    assert!(!linked.contains("tag=v0.4.3"), "{linked}");
    run_cargo(
        &repo,
        cargo_home,
        &[
            "check",
            "--manifest-path",
            repo.join("Cargo.toml").to_str().unwrap(),
        ],
    );

    let unlink = execute_cargo_unlink(&repo, &library_root, false, &process).unwrap();

    assert_eq!(unlink.outcome, CargoUnlinkOutcome::Unlinked, "{unlink:#?}");
    assert_eq!(unlink.verification.status, VerificationStatus::Passed);
    assert!(unlink
        .lockfiles
        .iter()
        .all(|lock| lock.after_state == CargoLockfileState::Clean));
    assert_eq!(
        fs::read_to_string(repo.join("Cargo.lock")).unwrap(),
        baseline
    );
}

#[test]
fn failed_verification_restores_every_affected_lockfile_across_the_version_transition() {
    let library = create_release_library("0.4.3");
    let library_root = fs::canonicalize(library.path()).unwrap();
    let git_url = format!("file://{}", library_root.display());
    let repo_temp = TempDir::new().unwrap();
    let repo = fs::canonicalize(repo_temp.path()).unwrap();
    let process = IsolatedReadOnlyProcess::new();
    let roots = vec![repo.join("apps/one"), repo.join("apps/two")];
    prepare_consumer(
        &repo,
        process.cargo_home(),
        &roots,
        &exact_git_dependency(&git_url, "0.4.3"),
    );
    let baselines = roots
        .iter()
        .map(|root| fs::read_to_string(root.join("Cargo.lock")).unwrap())
        .collect::<Vec<_>>();
    bump_library_version(&library_root, "0.4.3", "0.4.4");

    let report = execute_cargo_link(&repo, &library_root, false, &process).unwrap();

    assert_eq!(
        report.outcome,
        CargoLinkOutcome::VerificationFailed,
        "{report:#?}"
    );
    assert!(
        report
            .errors
            .iter()
            .any(|error| error.contains("`effigy-link-fixture-core`")
                && error.contains("[[patch.unused]]")),
        "verification must name the unapplied patch: {report:#?}"
    );
    assert!(report.rollback.attempted);
    assert!(report.rollback.failures.is_empty(), "{report:#?}");
    for (root, baseline) in roots.iter().zip(&baselines) {
        let lockfile = root.join("Cargo.lock");
        assert!(report.rollback.restored.contains(&lockfile), "{report:#?}");
        assert_eq!(&fs::read_to_string(&lockfile).unwrap(), baseline);
    }
    assert!(!repo.join(".cargo/config.toml").exists());
    assert!(!repo.join(".cargo").exists());
    assert!(!RepoLinkStateStore::for_repo(&repo).path().exists());
    assert!(
        run(&repo, "git", &["status", "--porcelain=v1"]).is_empty(),
        "rolled-back link left the consumer checkout dirty"
    );
}

/// One consumer that both links a local library and depends on an unrelated
/// library whose release tag moves after the consumer commit.
fn prepare_consumer_with_moved_pin(
    cargo_home: &Path,
    core_dependency: &str,
    unrelated_dependency: &str,
) -> (TempDir, PathBuf) {
    let repo_temp = TempDir::new().unwrap();
    let repo = fs::canonicalize(repo_temp.path()).unwrap();
    write(
        &repo.join("Cargo.toml"),
        &format!(
            "[package]\nname='effigy-link-consumer-0'\nversion='0.1.0'\nedition='2021'\n[dependencies]\neffigy-link-fixture-core={core_dependency}\neffigy-pin-fixture-core={unrelated_dependency}\n"
        ),
    );
    write(
        &repo.join("src/lib.rs"),
        "pub fn consumer() -> u8 {\n    let _ = effigy_pin_fixture_core::value();\n    effigy_link_fixture_core::value()\n}\n",
    );
    run_cargo(
        &repo,
        cargo_home,
        &["generate-lockfile", "--manifest-path", "Cargo.toml"],
    );
    run(&repo, "git", &["init", "-q"]);
    run(
        &repo,
        "git",
        &["config", "user.email", "effigy-fixture@example.test"],
    );
    run(&repo, "git", &["config", "user.name", "Effigy Fixture"]);
    run(&repo, "git", &["add", "."]);
    run(&repo, "git", &["commit", "-qm", "consumer fixture"]);
    (repo_temp, repo)
}

#[test]
fn unlink_restores_the_recorded_clean_lockfile_bytes() {
    let library = create_release_library("0.4.3");
    let library_root = fs::canonicalize(library.path()).unwrap();
    let git_url = format!("file://{}", library_root.display());
    let repo_temp = TempDir::new().unwrap();
    let repo = fs::canonicalize(repo_temp.path()).unwrap();
    let process = IsolatedReadOnlyProcess::new();
    prepare_consumer(
        &repo,
        process.cargo_home(),
        std::slice::from_ref(&repo),
        &git_dependency(&git_url, "0.4.3"),
    );
    let baseline = fs::read_to_string(repo.join("Cargo.lock")).unwrap();

    let link = execute_cargo_link(&repo, &library_root, false, &process).unwrap();
    assert_eq!(link.outcome, CargoLinkOutcome::Applied, "{link:#?}");
    let record = CargoLockBaselineStore::for_checkout(&repo).read().unwrap();
    let recorded = record
        .baseline_for(&repo.join("Cargo.lock"))
        .expect("link must record the clean lockfile baseline");
    assert_eq!(recorded.blob.len(), 40, "{recorded:#?}");

    // A later tool rewrites the linked lockfile by hand: the bytes drift while
    // the link-owned resolution is unchanged. Cargo's own re-resolution keeps
    // that formatting, so only the recorded baseline restores the file.
    let linked = fs::read_to_string(repo.join("Cargo.lock")).unwrap();
    let drifted = linked.replacen("version = \"0.4.3\"", "version  = \"0.4.3\"", 1);
    assert_ne!(drifted, linked, "the fixture must move the linked bytes");
    fs::write(repo.join("Cargo.lock"), &drifted).unwrap();

    let unlink = execute_cargo_unlink(&repo, &library_root, false, &process).unwrap();

    assert_eq!(unlink.outcome, CargoUnlinkOutcome::Unlinked, "{unlink:#?}");
    assert_eq!(unlink.verification.status, VerificationStatus::Passed);
    assert!(
        unlink
            .lockfiles
            .iter()
            .all(|lock| lock.after_state == CargoLockfileState::Clean),
        "{:#?}",
        unlink.lockfiles
    );
    assert_eq!(
        fs::read_to_string(repo.join("Cargo.lock")).unwrap(),
        baseline,
        "unlink must restore the exact recorded bytes"
    );
    assert!(
        CargoLockBaselineStore::for_checkout(&repo)
            .read()
            .unwrap()
            .entries
            .is_empty(),
        "the restored baseline record is consumed by the unlink"
    );
    let status = run(
        &repo,
        "git",
        &["status", "--porcelain=v1", "--", "Cargo.lock"],
    );
    assert!(
        status.is_empty(),
        "restored unlink left Cargo.lock dirty: {status}"
    );
}

#[test]
fn unlink_tolerates_a_committed_pin_advance_outside_the_linked_packages() {
    let library = create_release_library("0.4.3");
    let library_root = fs::canonicalize(library.path()).unwrap();
    let library_url = format!("file://{}", library_root.display());
    let unrelated = create_named_library(
        "effigy-pin-fixture-core",
        "effigy-pin-fixture-protocol",
        "0.1.0",
    );
    let unrelated_root = fs::canonicalize(unrelated.path()).unwrap();
    let unrelated_url = format!("file://{}", unrelated_root.display());

    let process = IsolatedReadOnlyProcess::new();
    let cargo_home = process.cargo_home();
    let (_repo_temp, repo) = prepare_consumer_with_moved_pin(
        cargo_home,
        &git_dependency(&library_url, "0.4.3"),
        &git_dependency(&unrelated_url, "0.1.0"),
    );
    let baseline = fs::read_to_string(repo.join("Cargo.lock")).unwrap();

    // The unrelated release tag moves after the consumer committed its lock.
    bump_library_version(&unrelated_root, "0.1.0", "0.1.1");
    run(&unrelated_root, "git", &["tag", "-f", "v0.1.0"]);

    let link = execute_cargo_link(&repo, &library_root, false, &process).unwrap();
    assert_eq!(link.outcome, CargoLinkOutcome::Applied, "{link:#?}");

    // The operator advances that one package while the link is active, so the
    // lockfile legitimately differs from HEAD in a package the link does not
    // own. Before this change that unrelated drift refused the unlink and left
    // stale machine-local link state behind.
    run_cargo(
        &repo,
        cargo_home,
        &[
            "update",
            "-p",
            "effigy-pin-fixture-core",
            "--manifest-path",
            "Cargo.toml",
        ],
    );
    let advanced = fs::read_to_string(repo.join("Cargo.lock")).unwrap();
    assert_ne!(
        advanced, baseline,
        "the committed pin advance must move the lockfile off the baseline"
    );

    let unlink = execute_cargo_unlink(&repo, &library_root, false, &process).unwrap();

    assert_eq!(unlink.outcome, CargoUnlinkOutcome::Unlinked, "{unlink:#?}");
    assert_eq!(unlink.verification.status, VerificationStatus::Passed);
    assert!(
        unlink
            .lockfiles
            .iter()
            .all(|lock| lock.before_state == CargoLockfileState::CommittedTransition),
        "the committed advance must be classified before the unlink writes: {:#?}",
        unlink.lockfiles
    );
    assert!(
        unlink
            .lockfiles
            .iter()
            .all(|lock| lock.after_state == CargoLockfileState::CommittedTransition),
        "{:#?}",
        unlink.lockfiles
    );
    let after = fs::read_to_string(repo.join("Cargo.lock")).unwrap();
    assert!(
        after.contains("name = \"effigy-pin-fixture-core\"\nversion = \"0.1.1\""),
        "an unrelated dependency update is not the unlink's to discard: {after}"
    );
    assert_eq!(
        CargoLockBaselineStore::for_checkout(&repo)
            .read()
            .unwrap()
            .entries
            .len(),
        1,
        "a baseline that no longer matches HEAD stays recorded for a later unlink"
    );
    assert!(!repo.join(".cargo/config.toml").exists());
}

fn read_optional(path: &Path) -> Option<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => panic!("read {}: {error}", path.display()),
    }
}

fn apply_planned_change(change: &effigy_deps::PlannedChange) {
    match &change.after {
        Some(after) => write(&change.target, after),
        None => match fs::remove_file(&change.target) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("remove {}: {error}", change.target.display()),
        },
    }
}

/// Kill the link after each write of its transaction and prove `unlink`
/// restores the exact original Cargo config and lockfile bytes.
#[test]
fn unlink_restores_every_write_prefix_of_an_interrupted_link() {
    let config_cases = [
        None,
        Some("# keep this foreign config\n[net]\ngit-fetch-with-cli = true\n"),
        Some("# keep this foreign config\n[net]\ngit-fetch-with-cli = true"),
    ];
    for preexisting_config in config_cases {
        let library = create_library();
        let library_root = fs::canonicalize(library.path()).unwrap();
        let git_url = format!("file://{}", library_root.display());
        let repo_temp = TempDir::new().unwrap();
        let repo = fs::canonicalize(repo_temp.path()).unwrap();
        let process = IsolatedReadOnlyProcess::new();
        prepare_consumer(
            &repo,
            process.cargo_home(),
            std::slice::from_ref(&repo),
            &git_dependency(&git_url, "0.1.0"),
        );
        if let Some(config) = preexisting_config {
            write(&repo.join(".cargo/config.toml"), config);
        }
        let original_config = read_optional(&repo.join(".cargo/config.toml"));
        let original_gitignore = read_optional(&repo.join(".gitignore"));
        let original_lock = fs::read(repo.join("Cargo.lock")).unwrap();
        let baseline_blob = run(&repo, "git", &["rev-parse", "HEAD:Cargo.lock"]);
        let plan = execute_cargo_link(&repo, &library_root, true, &process)
            .unwrap()
            .plan;
        let ledger_path = RepoLinkStateStore::for_checkout(&repo).path().to_path_buf();
        let baseline_path = CargoLockBaselineStore::for_checkout(&repo)
            .path()
            .to_path_buf();
        let ledger_change = plan
            .operation
            .changes
            .iter()
            .find(|change| change.target == ledger_path)
            .expect("link plan records the ledger")
            .clone();
        let config_change = plan
            .operation
            .changes
            .iter()
            .find(|change| change.target == repo.join(".cargo/config.toml"))
            .cloned();
        let gitignore_change = plan
            .operation
            .changes
            .iter()
            .find(|change| change.target == repo.join(".gitignore"))
            .cloned();

        for stage in 0..=5 {
            let _ = fs::remove_dir_all(repo.join(".cargo"));
            let _ = fs::remove_dir_all(repo.join(".effigy"));
            if let Some(raw) = &original_config {
                write(
                    &repo.join(".cargo/config.toml"),
                    &String::from_utf8_lossy(raw),
                );
            }
            match &original_gitignore {
                Some(raw) => write(&repo.join(".gitignore"), &String::from_utf8_lossy(raw)),
                None => {
                    let _ = fs::remove_file(repo.join(".gitignore"));
                }
            }
            fs::write(repo.join("Cargo.lock"), &original_lock).unwrap();

            if stage >= 1 {
                apply_planned_change(&ledger_change);
            }
            if stage >= 2 {
                let mut record = CargoLockBaselines::empty();
                record.entries.push(CargoLockBaseline {
                    lockfile: repo.join("Cargo.lock"),
                    blob: baseline_blob.clone(),
                });
                CargoLockBaselineStore::for_checkout(&repo)
                    .write(&record)
                    .unwrap();
            }
            if stage >= 3 {
                if let Some(change) = &config_change {
                    apply_planned_change(change);
                }
            }
            if stage >= 4 {
                if let Some(change) = &gitignore_change {
                    apply_planned_change(change);
                }
            }
            if stage >= 5 {
                let store = RepoLinkStateStore::for_checkout(&repo);
                let mut state = store.read().unwrap();
                state.links[0].cargo_pending_verification = false;
                store.write(&state).unwrap();
            }

            let unlink = execute_cargo_unlink(&repo, &library_root, false, &process).unwrap();
            if stage == 0 {
                assert_eq!(
                    unlink.outcome,
                    CargoUnlinkOutcome::NoOp,
                    "config={preexisting_config:?} stage={stage}: {unlink:#?}"
                );
            } else {
                assert_eq!(
                    unlink.outcome,
                    CargoUnlinkOutcome::Unlinked,
                    "config={preexisting_config:?} stage={stage}: {unlink:#?}"
                );
                assert_eq!(
                    unlink.verification.status,
                    VerificationStatus::Passed,
                    "config={preexisting_config:?} stage={stage}: {unlink:#?}"
                );
            }
            assert_eq!(
                read_optional(&repo.join(".cargo/config.toml")),
                original_config,
                "config={preexisting_config:?} stage={stage}"
            );
            assert_eq!(
                read_optional(&repo.join("Cargo.lock")),
                Some(original_lock.clone()),
                "config={preexisting_config:?} stage={stage}"
            );
            assert!(
                !ledger_path.exists(),
                "config={preexisting_config:?} stage={stage} left the ledger behind"
            );
            assert!(
                !baseline_path.exists(),
                "config={preexisting_config:?} stage={stage} left the lockfile baseline behind"
            );
        }
    }
}

#[test]
fn cargo_isolation_keeps_fixture_packages_out_of_inherited_outer_build_dirs() {
    const CHILD_FLAG: &str = "EFFIGY_CARGO_ISOLATION_PROBE";
    if let Ok(fixture_str) = std::env::var(CHILD_FLAG) {
        let fixture = PathBuf::from(fixture_str);
        let repo = fixture.join("repo");
        let cargo_home = fixture_cargo_home(&fixture);
        let process = IsolatedReadOnlyProcess {
            _cargo_home_dir: TempDir::new().unwrap(),
            cargo_home: cargo_home.clone(),
        };
        let library = create_library();
        let library_root = fs::canonicalize(library.path()).unwrap();
        let git_url = format!("file://{}", library_root.display());
        prepare_consumer(
            &repo,
            &cargo_home,
            std::slice::from_ref(&repo),
            &git_dependency(&git_url, "0.1.0"),
        );
        let report = execute_cargo_link(&repo, &library_root, false, &process).unwrap();
        assert_eq!(report.outcome, CargoLinkOutcome::Applied, "{report:#?}");
        run_cargo(
            &repo,
            &cargo_home,
            &[
                "check",
                "--manifest-path",
                repo.join("Cargo.toml").to_str().unwrap(),
            ],
        );
        return;
    }

    let outer = TempDir::new().unwrap();
    let outer_home = outer.path().join("cargo-home");
    let outer_target = outer.path().join("target");
    let outer_build = outer.path().join("build");
    for dir in [&outer_home, &outer_target, &outer_build] {
        fs::create_dir_all(dir).unwrap();
    }
    let fixture_temp = TempDir::new().unwrap();
    let fixture = fs::canonicalize(fixture_temp.path()).unwrap();
    let repo = fixture.join("repo");
    fs::create_dir_all(&repo).unwrap();

    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "cargo_link::cargo_isolation_keeps_fixture_packages_out_of_inherited_outer_build_dirs",
        ])
        .env(CHILD_FLAG, &fixture)
        .env("CARGO_HOME", &outer_home)
        .env("CARGO_TARGET_DIR", &outer_target)
        .env("CARGO_BUILD_BUILD_DIR", &outer_build)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "isolated child failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(
        fs::read_dir(&outer_home).unwrap().next().is_none(),
        "fixture wrote into inherited CARGO_HOME"
    );
    assert!(
        fs::read_dir(&outer_target).unwrap().next().is_none(),
        "fixture wrote into inherited CARGO_TARGET_DIR"
    );
    assert!(
        fs::read_dir(&outer_build).unwrap().next().is_none(),
        "fixture wrote into inherited CARGO_BUILD_BUILD_DIR"
    );
    assert!(
        fixture_cargo_home(&fixture).join("git/db").is_dir(),
        "fixture must store git dependencies in its private CARGO_HOME"
    );
    assert!(
        repo.join("target").is_dir(),
        "fixture build output must stay inside the fixture directory"
    );
}
