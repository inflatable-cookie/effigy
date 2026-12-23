//! Runtime ownership labels.
//!
//! A checkout owns a container, volume or network exactly when the runtime
//! object carries that checkout's labels: the Compose project plus Effigy's
//! checkout and scope labels. Nothing is recorded beside them, so ownership
//! after a deleted worktree is read from the runtime itself (contract 052).

pub const SCOPE_LABEL: &str = "com.effigy.scope";
pub const MANAGED_LABEL: &str = "com.effigy.managed";
pub const PROJECT_LABEL: &str = "com.effigy.project";
pub const PERSIST_LABEL: &str = "com.effigy.persist";
pub const SERVICE_LABEL: &str = "com.effigy.service";
pub const VOLUME_NAME_LABEL: &str = "com.effigy.volume-name";
pub const MOUNT_TARGET_LABEL: &str = "com.effigy.mount-target";
pub const REPO_ROOT_LABEL: &str = "com.effigy.repo-root";
/// Canonical checkout path a generated Compose resource was created for.
pub const CHECKOUT_LABEL: &str = "com.effigy.checkout";
/// Digest of the render a shared service container was created from. The
/// render writes it on its own service, so a later `up` reads from the runtime
/// whether the shared service it is about to start is the one that is there
/// (effigy#377).
pub const SHARED_RENDER_LABEL: &str = "com.effigy.shared-render";
pub const COMPOSE_PROJECT_LABEL: &str = "com.docker.compose.project";
pub const COMPOSE_VOLUME_LABEL: &str = "com.docker.compose.volume";

pub use barge_containers::environment::named_volume_belongs_to;

/// An explicit checkout label is positive ownership evidence even when its
/// path no longer exists. Existing path aliases can still name one checkout.
pub fn verify_volume_checkout_labels(
    name: &str,
    repo_root: &std::path::Path,
    labels: &std::collections::BTreeMap<String, String>,
    shared_mount: bool,
) -> Result<bool, String> {
    let mut labelled = false;
    for key in [REPO_ROOT_LABEL, CHECKOUT_LABEL] {
        let Some(owner) = labels.get(key) else {
            continue;
        };
        let path = std::path::Path::new(owner);
        if !path.is_absolute() {
            return Err(format!(
                "volume `{name}` has an invalid checkout label `{key}` for checkout `{}`. Inspect its labels on the selected runtime.",
                repo_root.display()
            ));
        }
        labelled = true;
        let checkout = if key == CHECKOUT_LABEL {
            effigy_core::worktree_scope::checkout_root(repo_root)
        } else {
            repo_root.to_owned()
        };
        let checkout = checkout.canonicalize().unwrap_or(checkout);
        if !shared_mount
            && path != checkout
            && !path.canonicalize().is_ok_and(|path| path == checkout)
        {
            return Err(format!(
                "volume `{name}` belongs to checkout `{owner}`; current checkout is `{}`. Use a separate runtime identity for this checkout, or work from the owning checkout if available.",
                repo_root.display()
            ));
        }
    }
    Ok(labelled)
}

/// Construct labels using the namespace shared by existing Effigy resources.
pub(crate) fn labels(
    project: &str,
    checkout: &std::path::Path,
    token: &str,
) -> std::io::Result<std::collections::BTreeMap<String, String>> {
    use barge_containers::environment::{Label, LabelNamespace, Scope, ScopeId};

    let namespace = LabelNamespace::new("com.effigy")?;
    let id = ScopeId::parse(token)?;
    if let Ok(scope) = Scope::new(project, checkout, Some(id.clone())) {
        return Ok(scope.labels(&namespace));
    }
    // Existing renders also accept long project names and non-UTF-8 paths.
    Ok([
        (Label::Checkout, checkout.display().to_string()),
        (Label::Scope, id.as_str().to_owned()),
        (Label::Managed, "true".to_owned()),
        (Label::Project, project.to_owned()),
    ]
    .into_iter()
    .map(|(label, value)| (namespace.key(label), value))
    .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_labels_preserve_existing_effigy_ownership() {
        let labels = labels(
            "app",
            std::path::Path::new("/checkout"),
            "0123456789abcdef0123456789abcdef",
        )
        .expect("valid checkout scope");
        assert_eq!(
            labels.get(CHECKOUT_LABEL).map(String::as_str),
            Some("/checkout")
        );
        assert_eq!(
            labels.get(SCOPE_LABEL).map(String::as_str),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(labels.get(MANAGED_LABEL).map(String::as_str), Some("true"));
        assert_eq!(labels.get(PROJECT_LABEL).map(String::as_str), Some("app"));
        assert_eq!(labels.len(), 4);
    }
    #[test]
    fn scope_labels_keep_long_existing_project_names() {
        let project = "a".repeat(201);
        let labels = labels(
            &project,
            std::path::Path::new("/checkout"),
            "0123456789abcdef0123456789abcdef",
        )
        .expect("existing project name");
        assert_eq!(labels.get(PROJECT_LABEL), Some(&project));
    }
}
