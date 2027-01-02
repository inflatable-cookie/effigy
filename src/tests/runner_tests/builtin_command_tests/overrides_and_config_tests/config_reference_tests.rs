use crate::runner::tests::prelude::{run_builtin_ok, temp_workspace, write_root_manifest};

#[test]
fn run_manifest_task_builtin_config_prints_reference() {
    let root = temp_workspace("builtin-config");
    write_root_manifest(&root, "");

    let out = run_builtin_ok(root, "config", &[]);
    for expected in [
        "# 086 - Manifest Key Reference",
        "## Top level",
        "## BundleConfig",
        "| `base` | table ([BundleBase](#bundlebase)) | Where the bundle comes from: a path, git, or oci base. |",
        "| `update` | `\"auto\"` or `\"manual\"` | How Prepare paths treat a pin that is behind its declaration or upstream: auto (default) or manual. |",
        "## ContainersConfig",
        "| `default` | string | Default container environment name. |",
        "| `driver` | `\"colima\"` | Container runtime driver; Colima is the supported driver. |",
        "## TestConfig",
        "| `max_parallel` | integer | Maximum number of test targets to run in parallel. |",
        "## Task",
        "| `mode` | string | Managed dev task mode, such as `tui`. Run without a terminal UI with `effigy dev --headless` or `EFFIGY_MANAGED_HEADLESS=1`; inspect the supervisor from another shell with `effigy dev status\\|logs\\|stop`. |",
    ] {
        assert!(
            out.lines().any(|line| line == expected),
            "reference output must include {expected:?}: {out}"
        );
    }
    for heading in [
        "## BundleConfig",
        "## ContainersConfig",
        "## TestConfig",
        "## Task",
    ] {
        assert!(
            out.contains(heading),
            "reference sections include {heading}: {out}"
        );
    }
}
