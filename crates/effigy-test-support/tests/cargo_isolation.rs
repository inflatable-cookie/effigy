//! A real fixture build keeps Git and compiler output inside its own directory.

use std::fs;
use std::path::Path;
use std::process::Command;

use effigy_test_support::cargo::{fixture_cargo_home, isolate_command};

#[test]
fn cargo_isolation_keeps_fixture_packages_out_of_outer_build_dirs() {
    let fixture = tempfile::tempdir().expect("fixture");
    let root = fixture.path().canonicalize().expect("canonical fixture");
    let outer_home = root.join("outer-home");
    let outer_target = root.join("outer-target");
    let outer_build = root.join("outer-build");
    for directory in [&outer_home, &outer_target, &outer_build] {
        fs::create_dir(directory).expect("sentinel directory");
    }

    let library = root.join("library");
    write_package(&library, "fixture-library", "");
    run(Command::new("git")
        .current_dir(&library)
        .args(["init", "-q"]));
    run(Command::new("git").current_dir(&library).args(["add", "."]));
    run(Command::new("git").current_dir(&library).args([
        "-c",
        "user.name=Effigy Fixture",
        "-c",
        "user.email=effigy-fixture@example.test",
        "-c",
        "commit.gpgSign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "commit",
        "-qm",
        "fixture",
    ]));

    let consumer = root.join("consumer");
    write_package(
        &consumer,
        "fixture-consumer",
        &format!(
            "[dependencies]\nfixture-library = {{ git = 'file://{}' }}\n",
            library.display()
        ),
    );
    let cargo_home = fixture_cargo_home(&root);
    let mut cargo = Command::new("cargo");
    cargo
        .current_dir(&consumer)
        .args(["check", "--offline"])
        .env("CARGO_HOME", &outer_home)
        .env("CARGO_TARGET_DIR", &outer_target)
        .env("CARGO_BUILD_BUILD_DIR", &outer_build);
    isolate_command(&mut cargo, &cargo_home);
    // Cargo needs to fetch the local file:// repository once into its private
    // cache before it would be available to an offline check.
    let mut lockfile = Command::new("cargo");
    lockfile.current_dir(&consumer).arg("generate-lockfile");
    isolate_command(&mut lockfile, &cargo_home);
    run(&mut lockfile);
    run(&mut cargo);

    for directory in [&outer_home, &outer_target, &outer_build] {
        assert!(
            fs::read_dir(directory)
                .expect("sentinel directory")
                .next()
                .is_none(),
            "fixture wrote into {}",
            directory.display()
        );
    }
    assert!(
        cargo_home.join("git/db").is_dir(),
        "private Cargo Git cache"
    );
    assert!(
        consumer.join("target/debug/deps").is_dir(),
        "private build output"
    );
}

fn write_package(root: &Path, name: &str, manifest_tail: &str) {
    fs::create_dir_all(root.join("src")).expect("package directory");
    fs::write(
        root.join("Cargo.toml"),
        format!("[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2021'\n{manifest_tail}"),
    )
    .expect("package manifest");
    fs::write(root.join("src/lib.rs"), "").expect("package source");
}

fn run(command: &mut Command) {
    let output = command.output().expect("fixture command");
    assert!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}
