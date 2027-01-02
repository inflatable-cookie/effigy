use crate::runner::tests::prelude::{
    builtin_test_max_parallel, load_effective_catalogs, temp_workspace, write_root_manifest,
};

#[test]
fn builtin_test_max_parallel_reads_root_manifest_config() {
    let root = temp_workspace("builtin-test-max-parallel-config");
    write_root_manifest(
        &root,
        r#"[test]
max_parallel = 1
"#,
    );
    let catalogs = load_effective_catalogs(&root).expect("load catalogs");
    assert_eq!(builtin_test_max_parallel(&catalogs, &root), 1);
}

#[test]
fn builtin_test_max_parallel_falls_back_when_invalid_or_missing() {
    let root = temp_workspace("builtin-test-max-parallel-default");
    write_root_manifest(
        &root,
        r#"[test]
max_parallel = 0
"#,
    );
    let catalogs = load_effective_catalogs(&root).expect("load catalogs");
    assert_eq!(builtin_test_max_parallel(&catalogs, &root), 3);
}
