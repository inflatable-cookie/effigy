//! The runtime target one selection resolves to.
//!
//! A task's `run_in` default, `[systems]` table, `[containers]` config and the
//! scope root they bind to are decided once here, so routing, standard task
//! execution and host-alias resolution read the same decision instead of
//! re-deriving it from the selected task.

use std::path::{Path, PathBuf};

use effigy_manifest::{
    LoadedCatalog, ManifestContainersConfig, ManifestSystemsConfig, ManifestTaskRunIn,
    TaskSelection,
};

/// The runtime binding inputs for one selected task, plus the catalog root
/// that owns the resolved runtime target.
///
/// `scope_root` is the manifest root that container policy loading, runtime
/// activation, and container exec must use. When the selected catalog declares
/// its own `[systems]` table it owns its runtime target, so `scope_root` is the
/// selected catalog root — not the invocation-scope (workspace) root. This
/// keeps a root-qualified nested selection (`cattle-grid/check` invoked from
/// the repo root) on the nested catalog's declared container target instead of
/// letting root workspace ownership replace it.
#[derive(Debug, Clone)]
pub(in crate::runner) struct EffectiveRuntimeInputs {
    pub(in crate::runner) default_run_in: Option<ManifestTaskRunIn>,
    pub(in crate::runner) systems: Option<ManifestSystemsConfig>,
    pub(in crate::runner) containers: Option<ManifestContainersConfig>,
    pub(in crate::runner) scope_root: PathBuf,
}

pub(in crate::runner) fn effective_runtime_inputs(
    invocation_cwd: &Path,
    catalogs: &[LoadedCatalog],
    selection: &TaskSelection<'_>,
) -> EffectiveRuntimeInputs {
    let scope_catalog = scope_root_catalog_from_catalogs(invocation_cwd, catalogs);
    let default_run_in = selection
        .catalog
        .manifest
        .task_defaults
        .as_ref()
        .and_then(|defaults| defaults.run_in)
        .or_else(|| {
            scope_catalog.and_then(|catalog| {
                catalog
                    .manifest
                    .task_defaults
                    .as_ref()
                    .and_then(|defaults| defaults.run_in)
            })
        });
    // The selected catalog's declared `[systems]` table is authoritative for
    // its tasks. The invocation-scope table is only a fallback for catalogs
    // that declare no systems of their own; tables are never merged, so a
    // root default system cannot capture tasks owned by a nested catalog.
    let systems = selection.catalog.manifest.systems.clone().or_else(|| {
        scope_catalog
            .and_then(|catalog| catalog.manifest.systems.as_ref())
            .cloned()
    });
    let containers = merge_containers_config(
        scope_containers_config_from_catalogs(invocation_cwd, catalogs),
        selection.catalog.manifest.containers.as_ref(),
    );
    let selected_catalog_owns_runtime_target = selection.catalog.manifest.systems.is_some();
    let scope_root = if selected_catalog_owns_runtime_target {
        selection.catalog.catalog_root.clone()
    } else {
        scope_catalog
            .map(|catalog| catalog.catalog_root.clone())
            .unwrap_or_else(|| selection.catalog.catalog_root.clone())
    };
    EffectiveRuntimeInputs {
        default_run_in,
        systems,
        containers,
        scope_root,
    }
}

pub(in crate::runner) fn effective_task_binding_inputs<'a>(
    invocation_cwd: &Path,
    catalogs: &'a [LoadedCatalog],
    selection: &TaskSelection<'a>,
) -> (
    Option<ManifestTaskRunIn>,
    Option<ManifestSystemsConfig>,
    Option<ManifestContainersConfig>,
) {
    let inputs = effective_runtime_inputs(invocation_cwd, catalogs, selection);
    (inputs.default_run_in, inputs.systems, inputs.containers)
}

pub(in crate::runner) fn execution_scope_root<'a>(
    invocation_cwd: &Path,
    catalogs: &'a [LoadedCatalog],
    selection: &TaskSelection<'a>,
) -> &'a Path {
    if selection.catalog.manifest.systems.is_some() {
        return &selection.catalog.catalog_root;
    }
    scope_root_catalog_from_catalogs(invocation_cwd, catalogs)
        .map(|catalog| catalog.catalog_root.as_path())
        .unwrap_or(selection.catalog.catalog_root.as_path())
}

fn scope_root_catalog_from_catalogs<'a>(
    invocation_cwd: &Path,
    catalogs: &'a [LoadedCatalog],
) -> Option<&'a LoadedCatalog> {
    effigy_manifest::nearest_catalog(catalogs, invocation_cwd)
}

fn scope_containers_config_from_catalogs<'a>(
    invocation_cwd: &Path,
    catalogs: &'a [LoadedCatalog],
) -> Option<&'a ManifestContainersConfig> {
    effigy_manifest::nearest_declaring_catalog(catalogs, invocation_cwd, |catalog| {
        catalog.manifest.containers.as_ref()
    })
    .map(|(_, containers)| containers)
}

fn merge_containers_config(
    scope: Option<&ManifestContainersConfig>,
    selected: Option<&ManifestContainersConfig>,
) -> Option<ManifestContainersConfig> {
    let mut merged = scope.cloned().unwrap_or_default();
    if let Some(selected) = selected {
        if selected.default.is_some() {
            merged.default.clone_from(&selected.default);
        }
        for (name, config) in &selected.environments {
            merged.environments.insert(name.clone(), config.clone());
        }
    }
    if merged.default.is_none() && merged.environments.is_empty() {
        None
    } else {
        Some(merged)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use effigy_manifest::{LoadedCatalog, TaskManifest};
    use effigy_tasks::CatalogSelectionMode;

    use super::*;

    const ROOT: &str = "/workspace-root/acowtancy";

    fn manifest_from_toml(body: &str) -> TaskManifest {
        toml::from_str(body).expect("parse manifest")
    }

    /// What `task` of a nested catalog resolves to when invoked from `cwd`,
    /// under a root catalog declared at `ROOT`.
    struct Case {
        root: &'static str,
        child: &'static str,
        child_toml: &'static str,
        task: &'static str,
        mode: CatalogSelectionMode,
        cwd: &'static str,
    }

    struct Resolved {
        default_run_in: Option<ManifestTaskRunIn>,
        systems: Option<ManifestSystemsConfig>,
        containers: Option<ManifestContainersConfig>,
        scope_root: PathBuf,
    }

    impl Case {
        fn resolve(&self) -> Resolved {
            let catalogs = vec![
                LoadedCatalog::for_test(
                    "root",
                    PathBuf::from(ROOT),
                    manifest_from_toml(self.root),
                    0,
                ),
                LoadedCatalog::for_test(
                    self.child,
                    PathBuf::from(format!("{ROOT}/{}", self.child)),
                    manifest_from_toml(self.child_toml),
                    1,
                ),
            ];
            let selection = TaskSelection {
                catalog: &catalogs[1],
                task: catalogs[1]
                    .manifest
                    .tasks
                    .get(self.task)
                    .expect("child task exists"),
                mode: self.mode,
                evidence: vec!["test".to_owned()],
                surface: effigy_tasks::TaskSurface::Published,
            };
            let cwd = Path::new(self.cwd);
            let (default_run_in, systems, containers) =
                effective_task_binding_inputs(cwd, &catalogs, &selection);
            Resolved {
                default_run_in,
                systems,
                containers,
                scope_root: execution_scope_root(cwd, &catalogs, &selection).to_path_buf(),
            }
        }
    }

    #[test]
    fn effective_task_binding_inputs_fall_back_to_root_catalog_runtime_config() {
        let resolved = Case {
            root: r#"
[task_defaults]
run_in = "container"

[containers]
default = "workspace"

[containers.workspace]
primary_service = "workspace"
"#,
            child: "farmyard",
            child_toml: r#"
[tasks.build]
run = "cargo test"
"#,
            task: "build",
            mode: CatalogSelectionMode::RootShallowest,
            cwd: ROOT,
        }
        .resolve();

        assert_eq!(resolved.default_run_in, Some(ManifestTaskRunIn::Container));
        assert!(resolved.systems.is_none());
        let containers = resolved
            .containers
            .expect("root containers should be reused");
        assert_eq!(containers.default.as_deref(), Some("workspace"));
        assert!(containers.environments.contains_key("workspace"));
    }

    #[test]
    fn effective_task_binding_inputs_use_nearest_invocation_scope_catalog() {
        let resolved = Case {
            root: r#"
[task_defaults]
run_in = "host"

[containers]
default = "stack"

[containers.stack]
primary_service = "workspace"
"#,
            child: "farmyard",
            child_toml: r#"
[task_defaults]
run_in = "container"

[containers]
default = "farmyard"

[containers.farmyard]
primary_service = "api"

[tasks.build]
run = "cargo test"
"#,
            task: "build",
            mode: CatalogSelectionMode::RootShallowest,
            cwd: "/workspace-root/acowtancy/farmyard",
        }
        .resolve();

        assert_eq!(resolved.default_run_in, Some(ManifestTaskRunIn::Container));
        let containers = resolved
            .containers
            .expect("child containers should win in child scope");
        assert_eq!(containers.default.as_deref(), Some("farmyard"));
        assert!(containers.environments.contains_key("farmyard"));
    }

    #[test]
    fn effective_task_binding_inputs_merge_partial_child_containers_with_scope_root() {
        let resolved = Case {
            root: r#"
[task_defaults]
run_in = "container"

[containers]
default = "stack"

[containers.stack]
primary_service = "workspace"
"#,
            child: "farmyard",
            child_toml: r#"
[containers.services.data]
media = ["storage"]

[tasks."db:migrate"]
run = "cargo run -p farmyard-db --bin migrate_dev_db"
"#,
            task: "db:migrate",
            mode: CatalogSelectionMode::ExplicitPrefix,
            cwd: ROOT,
        }
        .resolve();

        assert_eq!(resolved.default_run_in, Some(ManifestTaskRunIn::Container));
        let containers = resolved.containers.expect("merged containers should exist");
        assert_eq!(containers.default.as_deref(), Some("stack"));
        assert!(containers.environments.contains_key("stack"));
        assert!(containers.environments.contains_key("services"));
    }

    #[test]
    fn effective_task_binding_inputs_fall_back_to_ancestor_containers_from_child_scope() {
        let resolved = Case {
            root: r#"
[containers]
default = "workspace"

[containers.workspace]
primary_service = "workspace"
"#,
            child: "cp-api",
            child_toml: r#"
[tasks.build]
run_in = "container"
run = "cargo test"
"#,
            task: "build",
            mode: CatalogSelectionMode::RootShallowest,
            cwd: "/workspace-root/acowtancy/cp-api",
        }
        .resolve();

        let containers = resolved
            .containers
            .expect("ancestor containers should fill the child scope");
        assert_eq!(containers.default.as_deref(), Some("workspace"));
        assert!(containers.environments.contains_key("workspace"));
    }

    #[test]
    fn effective_task_binding_inputs_prefer_selected_catalog_systems_table() {
        let resolved = Case {
            root: r#"
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "workspace"

[containers]
default = "workspace"

[containers.workspace]
primary_service = "workspace"
"#,
            child: "farmyard",
            child_toml: r#"
[systems]
default = "ranch"

[systems.ranch]
default_workspace = "main"

[systems.ranch.workspaces.main]
container = "cattle"

[containers]
default = "cattle"

[containers.cattle]
primary_service = "cattle"

[tasks.check]
run_in = "container"
run = "cargo test"
"#,
            task: "check",
            mode: CatalogSelectionMode::ExplicitPrefix,
            cwd: ROOT,
        }
        .resolve();

        let systems = resolved
            .systems
            .expect("selected catalog systems should be authoritative");
        assert_eq!(systems.default.as_deref(), Some("ranch"));
        assert!(!systems.systems.contains_key("dev"));
        let containers = resolved.containers.expect("merged containers should exist");
        assert_eq!(containers.default.as_deref(), Some("cattle"));
    }

    #[test]
    fn execution_scope_root_follows_selected_catalog_when_it_declares_systems() {
        let resolved = Case {
            root: r#"
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "workspace"
"#,
            child: "farmyard",
            child_toml: r#"
[systems]
default = "ranch"

[systems.ranch]
default_workspace = "main"

[systems.ranch.workspaces.main]
container = "cattle"

[tasks.check]
run = "cargo test"
"#,
            task: "check",
            mode: CatalogSelectionMode::ExplicitPrefix,
            cwd: ROOT,
        }
        .resolve();

        assert_eq!(
            resolved.scope_root,
            Path::new("/workspace-root/acowtancy/farmyard")
        );
    }

    #[test]
    fn execution_scope_root_falls_back_to_invocation_scope_without_selected_systems() {
        let resolved = Case {
            root: r#"
[systems]
default = "dev"

[systems.dev]
default_workspace = "app"

[systems.dev.workspaces.app]
container = "workspace"
"#,
            child: "farmyard",
            child_toml: r#"
[tasks.check]
run = "cargo test"
"#,
            task: "check",
            mode: CatalogSelectionMode::ExplicitPrefix,
            cwd: ROOT,
        }
        .resolve();

        assert_eq!(resolved.scope_root, Path::new("/workspace-root/acowtancy"));
    }
}
