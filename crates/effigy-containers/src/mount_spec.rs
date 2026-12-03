//! Resolution layer for `[containers.<name>.host].mounts`.
//!
//! Manifests accept two forms (see [`ManifestContainerHostMount`]):
//!
//! - Legacy `"host:container[:options]"` strings — repo-relative only.
//! - Structured tables — opt into out-of-repo sources via `external = true`,
//!   and support `${VAR}` (process env) and `~` expansion in `host`.
//!
//! Both forms delegate grammar parsing, `${VAR}`/`~` expansion, validation,
//! and scope-checked bind canonicalization to [`barge_containers::mount_spec`],
//! mapping failures into [`ContainerPolicyError`].

use std::path::Path;
use std::str::FromStr;

pub use barge_containers::mount_spec::{
    expand_host_path, looks_like_bind_mount_source, parse_mount_parts, BindScope, MountOption,
    MountSpec, MountSpecError,
};
use effigy_manifest::{ManifestContainerHostMount, ManifestContainerHostMountTable};

use crate::ContainerPolicyError;

/// Render a manifest-level host mount declaration into a canonical
/// `host:container[:options]` mount-spec string.
pub(crate) fn resolve_host_mount(
    repo_root: &Path,
    container_name: &str,
    mount: &ManifestContainerHostMount,
) -> Result<String, ContainerPolicyError> {
    match mount {
        ManifestContainerHostMount::Spec(raw) => {
            resolve_legacy_spec(repo_root, container_name, raw)
        }
        ManifestContainerHostMount::Table(table) => {
            resolve_structured(repo_root, container_name, table)
        }
    }
}

fn resolve_legacy_spec(
    repo_root: &Path,
    container_name: &str,
    raw: &str,
) -> Result<String, ContainerPolicyError> {
    let trimmed = raw.trim();
    let Some((source, target, options)) = parse_mount_parts(trimmed) else {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` has invalid mount `{raw}`; expected `<source>:<target>[:options]`"
        )));
    };
    if Path::new(source).is_absolute() {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount `{raw}` must use a repo-relative source path; declare `external = true` in the structured form to source from outside the repo"
        )));
    }
    let parsed_options = options
        .map(|raw_opts| {
            raw_opts
                .split(',')
                .map(MountOption::from_str)
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()
        .map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` has invalid mount `{raw}`: {error}"
            ))
        })?
        .unwrap_or_default();
    let spec = MountSpec::bind(source, target)
        .and_then(|spec| spec.with_options(parsed_options))
        .map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` has invalid mount `{raw}`: {error}"
            ))
        })?;
    let normalized = spec
        .normalize_bind_source(repo_root, BindScope::WithinRoot)
        .map_err(|error| map_bind_error(repo_root, container_name, source, raw, false, error))?;
    Ok(normalized.to_string())
}

fn resolve_structured(
    repo_root: &Path,
    container_name: &str,
    table: &ManifestContainerHostMountTable,
) -> Result<String, ContainerPolicyError> {
    let target = table.container.trim();
    if target.is_empty() {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount has empty `container` path"
        )));
    }
    let raw_host = table.host.trim();
    if raw_host.is_empty() {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount has empty `host` path"
        )));
    }

    let expanded = expand_host_path(raw_host).map_err(|error| {
        ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount `host` value `{raw_host}` could not be expanded: {error}"
        ))
    })?;

    let expanded_path = Path::new(&expanded);
    if !table.external && expanded_path.is_absolute() {
        return Err(ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount `host` value `{raw_host}` resolved to an absolute path `{expanded}`; declare `external = true` to source from outside the repo"
        )));
    }

    let parsed_options = table
        .options
        .iter()
        .map(|raw_opt| MountOption::from_str(raw_opt))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` mount has invalid option: {error}"
            ))
        })?;
    let spec = MountSpec::bind(&expanded, target)
        .and_then(|spec| spec.with_options(parsed_options))
        .map_err(|error| {
            ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` mount `{raw_host}` is invalid: {error}"
            ))
        })?;
    let scope = if table.external {
        BindScope::External
    } else {
        BindScope::WithinRoot
    };
    let normalized = spec
        .normalize_bind_source(repo_root, scope)
        .map_err(|error| {
            map_bind_error(
                repo_root,
                container_name,
                &expanded,
                raw_host,
                table.external,
                error,
            )
        })?;
    Ok(normalized.to_string())
}

fn map_bind_error(
    repo_root: &Path,
    container_name: &str,
    source: &str,
    raw_for_error: &str,
    external: bool,
    error: MountSpecError,
) -> ContainerPolicyError {
    match error {
        MountSpecError::Io {
            operation: "canonicalize mount root",
            source,
        } => ContainerPolicyError::Read {
            path: repo_root.to_path_buf(),
            error: source,
        },
        MountSpecError::Io { source: io_err, .. } if external => {
            let resolved = if Path::new(source).is_absolute() {
                Path::new(source).to_path_buf()
            } else {
                repo_root.join(source)
            };
            ContainerPolicyError::TaskInvocation(format!(
                "container `{container_name}` external mount source `{raw_for_error}` (resolved to `{}`) is invalid: {io_err}",
                resolved.display()
            ))
        }
        MountSpecError::Io { source: io_err, .. } => ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount source `{source}` is invalid: {io_err}"
        )),
        MountSpecError::EscapesRoot => ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount `{raw_for_error}` escapes the repo root"
        )),
        other => ContainerPolicyError::TaskInvocation(format!(
            "container `{container_name}` mount `{raw_for_error}` is invalid: {other}"
        )),
    }
}

/// Resolve every host mount on a container into a `Vec<String>` of
/// canonical mount-spec strings, preserving ordering. The returned
/// strings are what the compose / docker-run layer consumes.
pub(crate) fn resolve_host_mounts(
    repo_root: &Path,
    container_name: &str,
    mounts: &[ManifestContainerHostMount],
) -> Result<Vec<String>, ContainerPolicyError> {
    mounts
        .iter()
        .map(|mount| resolve_host_mount(repo_root, container_name, mount))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use effigy_manifest::ManifestContainerHostMountTable;
    use std::path::{Path, PathBuf};

    fn make_table(
        host: &str,
        container: &str,
        external: bool,
        options: Vec<String>,
    ) -> ManifestContainerHostMountTable {
        ManifestContainerHostMountTable {
            host: host.to_owned(),
            container: container.to_owned(),
            external,
            options,
        }
    }

    fn temp_repo() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    /// The legacy `"host:container[:options]"` form: a repo-relative source
    /// resolves against the checkout, options are kept, and an absolute source
    /// is refused with the `external = true` remedy.
    #[test]
    fn legacy_form_cases() {
        let cases: [(&str, &str); 3] = [
            ("a repo-relative source resolves", "./assets:/srv/assets"),
            ("options are kept", "./assets:/srv/assets:ro"),
            ("an absolute source is refused", "/etc/foo:/etc/foo"),
        ];
        for (name, spec) in cases {
            let repo = temp_repo();
            std::fs::create_dir_all(repo.path().join("assets")).unwrap();
            let expected_root = repo.path().canonicalize().unwrap();
            match resolve_legacy_spec(repo.path(), "web", spec) {
                Ok(resolved) => assert_eq!(
                    resolved,
                    format!("{}/{}", expected_root.display(), spec.trim_start_matches("./")),
                    "{name}: got `{resolved}`"
                ),
                Err(ContainerPolicyError::TaskInvocation(message)) => assert_eq!(
                    message,
                    format!(
                        "container `web` mount `{spec}` must use a repo-relative source path; declare `external = true` in the structured form to source from outside the repo"
                    ),
                    "{name}"
                ),
                Err(other) => panic!("{name}: expected the repo-relative refusal, got {other}"),
            }
        }
    }

    /// What one structured-mount row expects from `resolve_structured`.
    enum Expect {
        /// A resolved bind string that starts with the canonical source and
        /// ends with this target and options.
        Resolved { source: String, tail: &'static str },
        /// A refusal naming this token.
        Refused(&'static str),
    }

    struct Case {
        host: &'static str,
        external: bool,
        options: Vec<&'static str>,
        env: Option<(&'static str, String)>,
        expect: Expect,
        /// A host file the row's environment names, kept alive for the row.
        keep: Option<tempfile::NamedTempFile>,
    }

    /// A checkout with a repo-relative source, for the rows that resolve one.
    fn assets_repo(root: &Path) -> PathBuf {
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("assets")).expect("mkdir assets");
        repo
    }

    /// A checkout beside a sibling directory, for the escape row.
    fn escaping_repo(root: &Path) -> PathBuf {
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
        std::fs::create_dir_all(root.join("sibling/assets")).expect("mkdir sibling assets");
        repo
    }

    /// The structured `[containers.<name>.host.mounts]` form: `external = true`
    /// admits an absolute or escaping source, options render comma-separated,
    /// and an unexpanded or absent source is refused by name.
    #[test]
    fn structured_form_cases() {
        type Row = (&'static str, fn(&Path) -> PathBuf, fn(&Path, &Path) -> Case);
        let cases: [Row; 6] = [
            (
                "an absolute source without external",
                assets_repo,
                |_root, _repo| Case {
                    host: "${EFFIGY_TEST_MOUNT_ABS}",
                    external: false,
                    options: Vec::new(),
                    env: Some(("EFFIGY_TEST_MOUNT_ABS", "/etc/passwd".to_owned())),
                    expect: Expect::Refused("declare `external = true`"),
                    keep: None,
                },
            ),
            (
                "an external absolute source",
                assets_repo,
                |_root, _repo| {
                    let file = tempfile::NamedTempFile::new().unwrap();
                    let source = file.path().canonicalize().unwrap();
                    Case {
                        host: "${EFFIGY_TEST_MOUNT_EXT}",
                        external: true,
                        options: vec!["ro"],
                        env: Some(("EFFIGY_TEST_MOUNT_EXT", file.path().display().to_string())),
                        expect: Expect::Resolved {
                            source: source.display().to_string(),
                            tail: ":/etc/x:ro",
                        },
                        keep: Some(file),
                    }
                },
            ),
            (
                "options render comma-separated",
                assets_repo,
                |_root, _repo| {
                    let file = tempfile::NamedTempFile::new().unwrap();
                    let source = file.path().canonicalize().unwrap();
                    Case {
                        host: "${EFFIGY_TEST_MOUNT_OPTS}",
                        external: true,
                        options: vec!["ro", "z"],
                        env: Some(("EFFIGY_TEST_MOUNT_OPTS", file.path().display().to_string())),
                        expect: Expect::Resolved {
                            source: source.display().to_string(),
                            tail: ":/etc/x:ro,z",
                        },
                        keep: Some(file),
                    }
                },
            ),
            (
                "an absent environment variable",
                assets_repo,
                |_root, _repo| Case {
                    host: "${EFFIGY_TEST_MOUNT_ABSENT}",
                    external: true,
                    options: Vec::new(),
                    env: None,
                    expect: Expect::Refused("EFFIGY_TEST_MOUNT_ABSENT"),
                    keep: None,
                },
            ),
            (
                "an external source that does not exist",
                assets_repo,
                |_root, _repo| Case {
                    host: "/definitely/not/a/real/path/effigy/12345",
                    external: true,
                    options: Vec::new(),
                    env: None,
                    expect: Expect::Refused("external mount source"),
                    keep: None,
                },
            ),
            (
                "an external repo-relative escape",
                escaping_repo,
                |root, _repo| {
                    let source = root.join("sibling/assets").canonicalize().unwrap();
                    Case {
                        host: "../sibling/assets",
                        external: true,
                        options: Vec::new(),
                        env: None,
                        expect: Expect::Resolved {
                            source: source.display().to_string(),
                            tail: ":/etc/x",
                        },
                        keep: None,
                    }
                },
            ),
        ];
        for (name, setup, build) in cases {
            let root = temp_repo();
            let repo = setup(root.path());
            let case = build(root.path(), &repo);
            // The absence row needs the variable gone, not unset by accident.
            std::env::remove_var("EFFIGY_TEST_MOUNT_ABSENT");
            let _lock = crate::test_env_lock();
            if let Some((variable, value)) = &case.env {
                std::env::set_var(variable, value);
            }
            let table = make_table(
                case.host,
                "/etc/x",
                case.external,
                case.options
                    .iter()
                    .map(|option| (*option).to_owned())
                    .collect(),
            );
            let resolved = resolve_structured(&repo, "web", &table);
            for (variable, _) in case.env.iter() {
                std::env::remove_var(variable);
            }
            match (&case.expect, resolved) {
                (Expect::Resolved { source, tail }, Ok(resolved)) => {
                    assert!(
                        resolved.starts_with(&format!("{source}:")),
                        "{name}: got `{resolved}`, expected source `{source}`"
                    );
                    assert!(resolved.ends_with(tail), "{name}: got `{resolved}`");
                }
                (Expect::Resolved { .. }, Err(error)) => {
                    panic!("{name}: expected a resolved mount, got `{error}`")
                }
                (Expect::Refused(token), Err(error)) => {
                    let message = format!("{error}");
                    assert!(message.contains(token), "{name}: {message}");
                }
                (Expect::Refused(_), Ok(resolved)) => {
                    panic!("{name}: expected a refusal, got `{resolved}`")
                }
            }
            drop(case.keep);
        }
    }
}
