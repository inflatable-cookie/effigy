use std::path::{Path, PathBuf};

use effigy_manifest::{ManifestJsPackageManager, TaskManifest};

/// A JS dependency bootstrap gap for the selected catalog scope.
///
/// The selected catalog declares a JS package manager and a `package.json`
/// with declared dependencies, but no `node_modules` directory exists in the
/// scope or a parent inside the same git repository. Running the `health`
/// task from that scope would fail with the package manager's own missing
/// install error instead of the bootstrap gap this guard reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct JsBootstrapGap {
    pub(super) manager: &'static str,
    pub(super) scope_root: PathBuf,
    pub(super) package_json: PathBuf,
    route: String,
}

impl JsBootstrapGap {
    pub(super) fn evidence(&self) -> String {
        format!(
            "observed=missing-local-install; reason=missing-local-install; manager={}; scope={}; package_json={}; node_modules={}",
            self.manager,
            self.scope_root.display(),
            self.package_json.display(),
            self.scope_root.join("node_modules").display(),
        )
    }

    /// Dependency preparation is a repo-owned task selector, so the
    /// remediation names the one-command bootstrap that runs `[bootstrap].setup`
    /// rather than a bootstrap-owned installer.
    pub(super) fn remediation(&self) -> String {
        format!(
            "JavaScript dependencies are missing for `{}`; prepare this checkout with the repo's dependency task (selected by `[bootstrap].setup`, or `effigy bootstrap --path {}`) using the {} install, then rerun `effigy doctor --deep`.",
            self.route, self.route, self.manager,
        )
    }
}

/// Returns the missing JS dependency bootstrap for `scope_root`, if any.
///
/// When the scope declares a non-direct JS package manager and its
/// `package.json` declares dependencies, a `node_modules` directory in the
/// scope or any parent up to the root of the same git repository satisfies
/// the precondition. A file or a link to a missing target does not count.
/// The search never rises above the repository root, so a linked worktree's
/// or nested repository's own root is its boundary.
pub(super) fn health_js_bootstrap_gap(
    scope_root: &Path,
    workspace_root: &Path,
    manifest: &TaskManifest,
) -> Option<JsBootstrapGap> {
    let manager = manifest
        .package_manager
        .as_ref()
        .and_then(|config| config.js)?;
    if manager == ManifestJsPackageManager::Direct {
        return None;
    }

    let package_json = scope_root.join("package.json");
    if !package_json.is_file() || !declares_dependencies(&package_json) {
        return None;
    }
    if node_modules_in_repository(scope_root, workspace_root) {
        return None;
    }

    Some(JsBootstrapGap {
        manager: manager_label(manager),
        scope_root: scope_root.to_path_buf(),
        package_json,
        route: bootstrap_route(scope_root, workspace_root),
    })
}

fn manager_label(manager: ManifestJsPackageManager) -> &'static str {
    match manager {
        ManifestJsPackageManager::Bun => "bun",
        ManifestJsPackageManager::Pnpm => "pnpm",
        ManifestJsPackageManager::Npm => "npm",
        ManifestJsPackageManager::Direct => "direct",
    }
}

fn declares_dependencies(package_json: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(package_json) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    ["dependencies", "devDependencies", "peerDependencies"]
        .iter()
        .any(|key| {
            value
                .get(*key)
                .and_then(serde_json::Value::as_object)
                .is_some_and(|entries| !entries.is_empty())
        })
}

fn node_modules_in_repository(scope_root: &Path, workspace_root: &Path) -> bool {
    let fallback = if scope_root.starts_with(workspace_root) {
        workspace_root
    } else {
        scope_root
    };
    let repository_root = scope_root
        .ancestors()
        .find(|ancestor| ancestor.join(".git").exists())
        .unwrap_or(fallback);
    scope_root
        .ancestors()
        .take_while(|ancestor| ancestor.starts_with(repository_root))
        .any(|ancestor| ancestor.join("node_modules").is_dir())
}

fn bootstrap_route(scope_root: &Path, workspace_root: &Path) -> String {
    match scope_root.strip_prefix(workspace_root) {
        Ok(relative) if relative.as_os_str().is_empty() => ".".to_owned(),
        Ok(relative) => relative.display().to_string(),
        Err(_) => scope_root.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effigy_manifest::load_task_manifest;

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, contents).expect("write");
    }

    fn manifest(dir: &Path, manager: &str) -> TaskManifest {
        let path = dir.join("effigy.toml");
        write(&path, &format!("[package_manager]\njs = \"{manager}\"\n"));
        load_task_manifest(&path).expect("manifest")
    }

    fn temp_root(label: &str) -> PathBuf {
        effigy_test_support::Fixture::process_lifetime(&format!(
            "effigy-doctor-health-bootstrap-{label}-"
        ))
        .expect("fixture directory")
    }

    fn mark_repo(dir: &Path) {
        std::fs::create_dir_all(dir.join(".git")).expect("git boundary");
    }

    fn write_dependency_project(dir: &Path) {
        write(
            &dir.join("package.json"),
            r#"{"dependencies":{"left-pad":"1.3.0"}}"#,
        );
    }

    #[test]
    fn fresh_worktree_without_install_is_a_gap() {
        let root = temp_root("fresh-worktree");
        let worktree = root.join("worktree");
        let child = worktree.join("child");
        write(
            &worktree.join(".git"),
            "gitdir: /tmp/main/.git/worktrees/worktree\n",
        );
        write_dependency_project(&child);
        // An install above the worktree root is never accepted.
        std::fs::create_dir_all(root.join("node_modules")).expect("parent install");

        let gap =
            health_js_bootstrap_gap(&child, &worktree, &manifest(&child, "bun")).expect("gap");

        assert_eq!(gap.manager, "bun");
        assert_eq!(gap.route, "child");
        assert_eq!(gap.scope_root, child);
        assert!(gap.evidence().contains("reason=missing-local-install"));
        assert!(gap.remediation().contains("effigy bootstrap --path child"));

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn nested_repository_inside_installed_parent_is_a_gap() {
        let root = temp_root("nested-repo");
        let parent = root.join("parent");
        let child = parent.join("child");
        mark_repo(&parent);
        write_dependency_project(&child);
        mark_repo(&child);
        std::fs::create_dir_all(parent.join("node_modules")).expect("parent install");

        let gap = health_js_bootstrap_gap(&child, &parent, &manifest(&child, "bun")).expect("gap");

        assert_eq!(gap.route, "child");
        assert!(gap.remediation().contains("effigy bootstrap --path child"));

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn installed_workspace_member_shares_parent_install() {
        let root = temp_root("workspace-member");
        let workspace = root.join("workspace");
        let child = workspace.join("child");
        mark_repo(&workspace);
        write_dependency_project(&child);
        std::fs::create_dir_all(workspace.join("node_modules")).expect("parent install");

        assert!(health_js_bootstrap_gap(&child, &workspace, &manifest(&child, "bun")).is_none());

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn project_without_dependencies_is_not_a_gap() {
        let root = temp_root("no-dependencies");
        let workspace = root.join("workspace");
        let child = workspace.join("child");
        mark_repo(&workspace);
        write(&child.join("package.json"), r#"{"dependencies":{}}"#);

        assert!(health_js_bootstrap_gap(&child, &workspace, &manifest(&child, "bun")).is_none());

        std::fs::remove_dir_all(root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn node_modules_file_or_dangling_link_does_not_count() {
        let root = temp_root("invalid-install");
        let workspace = root.join("workspace");
        mark_repo(&workspace);
        let file_child = workspace.join("file-child");
        write_dependency_project(&file_child);
        write(&file_child.join("node_modules"), "");
        let link_child = workspace.join("link-child");
        write_dependency_project(&link_child);
        std::os::unix::fs::symlink(
            link_child.join("missing-target"),
            link_child.join("node_modules"),
        )
        .expect("symlink node_modules");

        for child in [file_child, link_child] {
            let gap =
                health_js_bootstrap_gap(&child, &workspace, &manifest(&child, "bun")).expect("gap");
            assert!(gap.evidence().contains("reason=missing-local-install"));
        }

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn scope_local_node_modules_satisfies_the_rule() {
        let root = temp_root("local-install");
        let workspace = root.join("workspace");
        let child = workspace.join("child");
        mark_repo(&workspace);
        write_dependency_project(&child);
        std::fs::create_dir_all(child.join("node_modules")).expect("child install");

        assert!(health_js_bootstrap_gap(&child, &workspace, &manifest(&child, "bun")).is_none());

        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn non_js_direct_and_dependency_free_scopes_are_not_gaps() {
        let root = temp_root("unaffected");
        let workspace = root.join("workspace");
        mark_repo(&workspace);
        let non_js = workspace.join("non-js");
        write(&non_js.join("effigy.toml"), "[tasks]\nhealth = \"true\"\n");
        write_dependency_project(&non_js);
        let non_js_manifest = load_task_manifest(&non_js.join("effigy.toml")).expect("manifest");
        assert!(health_js_bootstrap_gap(&non_js, &workspace, &non_js_manifest).is_none());

        let direct = workspace.join("direct");
        write_dependency_project(&direct);
        assert!(
            health_js_bootstrap_gap(&direct, &workspace, &manifest(&direct, "direct")).is_none()
        );

        let empty = workspace.join("empty");
        write(&empty.join("package.json"), "{}");
        assert!(health_js_bootstrap_gap(&empty, &workspace, &manifest(&empty, "bun")).is_none());

        std::fs::remove_dir_all(root).ok();
    }
}
