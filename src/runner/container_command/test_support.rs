pub(super) fn temp_repo(prefix: &str, name: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(&format!("effigy-{prefix}-{name}-"))
        .tempdir()
        .expect("mkdir")
}
