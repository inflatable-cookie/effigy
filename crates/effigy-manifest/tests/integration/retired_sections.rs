//! Sections for features v0.15 removed are refused, not ignored.
//!
//! A project that still declares a removed scanner table, `[catalog.graph]`,
//! `[shell]`, `[demos]` or `[distribution]` fails to
//! load from the composed manifest, and the error names the section and says
//! to delete it. The scanners that remain still configure the scan section.

use std::path::Path;

use effigy_manifest::{load_task_manifest_with_inspection, TaskManifest};

fn tempdir(name: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("effigy-retired-sections-{name}-"))
        .tempdir()
        .expect("owned fixture root")
}

fn write_manifest(root: &Path, body: &str) -> std::path::PathBuf {
    let manifest = root.join("effigy.toml");
    std::fs::write(&manifest, body).expect("write manifest");
    manifest
}

#[test]
fn every_removed_section_is_refused_from_the_composed_manifest() {
    for (section, body) in [
        (
            "scan.attention_markers",
            "[scan.attention_markers]\nwarn = 1",
        ),
        ("scan.comment_ratio", "[scan.comment_ratio]\nwarn = 1"),
        ("scan.generated_assets", "[scan.generated_assets]\nwarn = 1"),
        ("scan.generated_in_src", "[scan.generated_in_src]\nwarn = 1"),
        (
            "scan.stale_suppressions",
            "[scan.stale_suppressions]\nwarn = 1",
        ),
        (
            "scan.boundary_violations",
            "[scan.boundary_violations]\nwarn = 1",
        ),
        ("scan.dead_code", "[scan.dead_code]\nwarn = 1"),
        ("scan.validation_gaps", "[scan.validation_gaps]\nwarn = 1"),
        (
            "catalog.graph",
            "[catalog]\nalias = \"bovine\"\n\n[catalog.graph]\nsegmented = true",
        ),
        (
            "demos",
            "[demos.checkout]\ntitle = \"Checkout\"\nrun = \"bun run demo\"",
        ),
        ("distribution", "[distribution.package]\nname = \"my-tool\""),
        ("shell", "[shell]\nrun = \"exec zsh -i\""),
    ] {
        let root = tempdir(section);
        let manifest_path = write_manifest(
            root.path(),
            &format!("{body}\n\n[tasks.build]\nrun = \"printf built\"\n"),
        );
        let Err(error) = load_task_manifest_with_inspection(&manifest_path) else {
            panic!("{section} must be refused");
        };
        let error = error.to_string();
        assert!(
            error.contains(&format!("`[{section}]` was removed")),
            "{section}: {error}"
        );
        assert!(
            error.contains(&format!("Delete the `[{section}]` section.")),
            "{section}: {error}"
        );
    }
}

#[test]
fn an_include_carrying_a_removed_section_is_refused_too() {
    let root = tempdir("include");
    let fragments = root.path().join("fragments");
    std::fs::create_dir_all(&fragments).expect("mkdir");
    std::fs::write(
        fragments.join("scan.toml"),
        "[scan.generated_in_src]\ninclude = [\"src/**\"]\n",
    )
    .expect("write fragment");
    let manifest_path = write_manifest(
        root.path(),
        "[manifest]\ninclude = [\"fragments/scan.toml\"]\n\n[tasks.build]\nrun = \"printf built\"\n",
    );
    let Err(error) = load_task_manifest_with_inspection(&manifest_path) else {
        panic!("the composed manifest must be refused");
    };
    let error = error.to_string();
    assert!(
        error.contains("`[scan.generated_in_src]` was removed"),
        "{error}"
    );
}

#[test]
fn the_remaining_scanners_still_configure_the_scan_section() {
    let root = tempdir("kept-scanners");
    let manifest_path = write_manifest(
        root.path(),
        "[scan.god_files]\nwarn = 1200\n\n[tasks.build]\nrun = \"printf built\"\n",
    );
    let TaskManifest { scan, .. } =
        effigy_manifest::load_task_manifest(&manifest_path).expect("manifest loads");
    assert_eq!(
        scan.and_then(|scan| scan.god_files)
            .and_then(|god_files| god_files.warn),
        Some(1200)
    );
}
