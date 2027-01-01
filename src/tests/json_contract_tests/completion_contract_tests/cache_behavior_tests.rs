use crate::runner::json_contract_tests::prelude::{
    assert_candidates_cache_policy, fs, lock_test, run_completion_candidates_json, temp_workspace,
    write_manifest,
};

#[test]
fn builtin_completion_candidates_json_contract_reports_constant_cache_fields() {
    let _guard = lock_test();
    let root = temp_workspace("completion-candidates-constant-cache-fields");
    write_manifest(
        &root.join("effigy.toml"),
        "[tasks.build]\nrun = \"printf root\"\n",
    );

    let first_parsed = run_completion_candidates_json(root.to_path_buf());
    assert_eq!(first_parsed["schema"], "effigy.completion.candidates.v1");
    assert_candidates_cache_policy(&first_parsed, false, "miss_initial", 2000, "default");
    assert!(first_parsed["cache_age_ms"].is_null());
    assert!(first_parsed["cache_ttl_ms"].is_null());
    assert_eq!(first_parsed["manifest_count"], 1);

    let second_parsed = run_completion_candidates_json(root);
    assert_candidates_cache_policy(&second_parsed, false, "miss_initial", 2000, "default");
    assert!(second_parsed["cache_age_ms"].is_null());
    assert!(second_parsed["cache_ttl_ms"].is_null());
    assert_eq!(second_parsed["manifest_count"], 1);
}

#[test]
fn builtin_completion_candidates_json_contract_discovers_manifest_change_with_preserved_mtime() {
    let _guard = lock_test();
    let root = temp_workspace("completion-candidates-mtime-change");
    let manifest_path = root.join("effigy.toml");
    write_manifest(&manifest_path, "[tasks.build]\nrun = \"printf root\"\n");

    let first_parsed = run_completion_candidates_json(root.to_path_buf());
    assert_candidates_cache_policy(&first_parsed, false, "miss_initial", 2000, "default");
    assert!(first_parsed["cache_age_ms"].is_null());
    assert!(first_parsed["cache_ttl_ms"].is_null());

    let original_modified = fs::metadata(&manifest_path)
        .expect("manifest metadata")
        .modified()
        .expect("manifest modified");
    write_manifest(
        &manifest_path,
        "[tasks.build]\nrun = \"printf root\"\n[tasks.deploy]\nrun = \"printf deploy\"\n",
    );
    let manifest_file = fs::OpenOptions::new()
        .write(true)
        .open(&manifest_path)
        .expect("open manifest for timestamp reset");
    manifest_file
        .set_times(fs::FileTimes::new().set_modified(original_modified))
        .expect("restore manifest modified time");

    let second_parsed = run_completion_candidates_json(root);
    assert_candidates_cache_policy(&second_parsed, false, "miss_initial", 2000, "default");
    assert!(second_parsed["cache_age_ms"].is_null());
    assert!(second_parsed["cache_ttl_ms"].is_null());
    assert!(second_parsed["candidates"]
        .as_array()
        .expect("candidates array")
        .iter()
        .any(|value| value.as_str() == Some("deploy")));
}
