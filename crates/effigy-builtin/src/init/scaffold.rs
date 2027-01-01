use effigy_catalog::{Starter, StarterResolver};

use crate::BuiltinError;

/// Load a starter from the bundled catalog by name.
///
/// Multi-file starters share the same load path; the emitter in `init.rs`
/// handles per-file existence checks and write semantics.
pub(super) fn load_starter(starter_name: &str) -> Result<Starter, BuiltinError> {
    let resolver = StarterResolver::new();
    resolver.resolve(starter_name).map_err(|error| {
        BuiltinError::task_invocation(format!("failed to load starter `{starter_name}`: {error}"))
    })
}

#[cfg(test)]
mod tests {
    use super::load_starter;

    fn uncomment_examples(source: &str) -> String {
        let mut rendered = String::new();
        let mut in_example = false;
        for line in source.lines() {
            if line.starts_with("# Example ") {
                in_example = true;
                rendered.push_str(line);
                rendered.push('\n');
                continue;
            }
            if in_example {
                if let Some(example) = line.strip_prefix("# ") {
                    rendered.push_str(example);
                    rendered.push('\n');
                    continue;
                }
                in_example = false;
            }
            rendered.push_str(line);
            rendered.push('\n');
        }
        rendered
    }

    /// The starter's commented examples are valid manifests once uncommented.
    #[test]
    fn minimal_starter_examples_load_when_uncommented() {
        let starter = load_starter("minimal").expect("minimal starter");
        let manifest = starter
            .files
            .iter()
            .find(|file| file.target == "effigy.toml")
            .expect("starter effigy.toml");
        let uncommented = uncomment_examples(&manifest.contents);
        assert!(!uncommented.contains("depends_on"));
        let fixture = tempfile::tempdir().expect("starter fixture");
        let path = fixture.path().join(effigy_manifest::TASK_MANIFEST_FILE);
        std::fs::write(&path, uncommented).expect("write starter manifest");
        let loaded = effigy_manifest::load_task_manifest(&path)
            .unwrap_or_else(|error| panic!("starter examples must load: {error}"));
        for task in ["ping", "dev", "validate"] {
            assert!(loaded.tasks.contains_key(task), "missing task {task}");
        }
    }
}
