use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::super::scripts::command_names;
use crate::BuiltinError;
use effigy_routing::{load_effective_catalogs, RoutingError};

pub(super) fn discover_completion_candidates(
    repo_root: &Path,
) -> Result<(Vec<String>, usize), BuiltinError> {
    let mut candidates: BTreeSet<String> = command_names().into_iter().map(str::to_owned).collect();
    let mut manifest_paths: Vec<PathBuf> = Vec::new();
    match load_effective_catalogs(repo_root) {
        Ok(catalogs) => {
            let visibility = effigy_tasks::TaskVisibilityIndex::new(&catalogs);
            for catalog in &catalogs {
                let loaded =
                    effigy_manifest::load_task_manifest_with_inspection(&catalog.manifest_path)
                        .map_err(effigy_routing::RoutingError::from)?;
                manifest_paths.extend(
                    loaded
                        .evaluation_order
                        .into_iter()
                        .chain(loaded.value_sources.into_iter().map(|source| source.source)),
                );
                for (task_name, task) in &catalog.manifest.tasks {
                    if visibility.effective(catalog, task_name, task).0
                        != effigy_manifest::ManifestTaskVisibility::Public
                    {
                        continue;
                    }
                    candidates.insert(task_name.clone());
                    candidates.insert(format!("{}/{}", catalog.alias, task_name));
                }
            }
            // Root tasks own their bare names ahead of built-ins. A public
            // task in another catalog must not re-expose an internal root task.
            if let Some(root) = catalogs
                .iter()
                .find(|catalog| catalog.catalog_root == repo_root)
            {
                for (name, task) in &root.manifest.tasks {
                    if visibility.effective(root, name, task).0
                        == effigy_manifest::ManifestTaskVisibility::Internal
                    {
                        candidates.remove(name);
                    }
                }
            }
        }
        Err(RoutingError::TaskCatalogsMissing { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    manifest_paths.sort();
    manifest_paths.dedup();

    Ok((
        candidates.into_iter().collect::<Vec<String>>(),
        manifest_paths.len(),
    ))
}

#[cfg(test)]
mod tests {
    use super::discover_completion_candidates;

    #[test]
    fn completion_visibility_reflects_included_task_metadata() {
        let root = tempfile::tempdir().expect("fresh fixture");
        std::fs::write(
            root.path().join("effigy.toml"),
            "[manifest]\ninclude = ['tasks.toml']\n",
        )
        .expect("root");
        let fragment = root.path().join("tasks.toml");
        std::fs::write(
            &fragment,
            "[tasks.x]\nrun = 'echo x'\nvisibility = 'public'\n",
        )
        .expect("fragment");
        let (candidates, manifest_count) =
            discover_completion_candidates(root.path()).expect("initial inventory");
        assert!(candidates.iter().any(|name| name == "x"));
        assert_eq!(manifest_count, 2);
        std::fs::write(
            &fragment,
            "[tasks.x]\nrun = 'echo x'\nvisibility = 'internal'\n",
        )
        .expect("metadata change");
        let (candidates, manifest_count) =
            discover_completion_candidates(root.path()).expect("updated inventory");
        assert_eq!(manifest_count, 2);
        assert!(!candidates.iter().any(|name| name == "x"));
    }

    #[test]
    fn completion_visibility_excludes_internal_and_referenced_tasks() {
        let root = tempfile::tempdir().expect("fresh fixture directory");
        std::fs::write(
            root.path().join("effigy.toml"),
            r#"
[catalog]
alias = "sample"
[tasks]
entry = [{ task = "step:helper" }, { task = "kept" }]
"step:helper" = "echo step:helper"
kept = { run = "echo kept", visibility = "public" }
hidden = { run = "echo hidden", visibility = "internal" }
release = { run = "echo internal release", visibility = "internal" }
"#,
        )
        .expect("fixture manifest");
        let (candidates, _) = discover_completion_candidates(root.path()).expect("completion");
        for public in ["entry", "sample/entry", "kept", "sample/kept"] {
            assert!(
                candidates.iter().any(|candidate| candidate == public),
                "{public}"
            );
        }
        for internal in [
            "step:helper",
            "sample/step:helper",
            "hidden",
            "sample/hidden",
            "release",
            "sample/release",
        ] {
            assert!(
                !candidates.iter().any(|candidate| candidate == internal),
                "{internal}"
            );
        }
    }
}
