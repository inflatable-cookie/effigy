//! Working-tree source closure for general remote task offload (effigy#1244).
//!
//! [`working_tree_source`] collects the checkout's tracked working tree plus
//! untracked, non-ignored files so newly written source files reach a remote
//! machine just as they reach local execution. Tracked relative symlinks that
//! stay inside the checkout ship as Git links (effigy#1261). Effigy's private
//! state, local secret files, ignored paths, untracked links, and non-regular
//! entries are excluded.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use effigy_containers::artifact_source::{STAGED_SOURCE_CAP_BYTES, STAGE_EXCLUDED_PREFIXES};

use crate::runner::error::RunnerError;

fn refusal(reason: impl std::fmt::Display) -> RunnerError {
    RunnerError::task_invocation(reason.to_string())
}

fn is_executable(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

/// The entries of a source closure: regular files with their executable bit,
/// submodules with the commit they record, and tracked in-repo symlinks.
#[derive(Debug)]
pub(in crate::runner) struct AuthorizedSource {
    pub(in crate::runner) files: Vec<(String, bool)>,
    pub(in crate::runner) submodules: Vec<(String, String)>,
    /// Tracked in-repo symlinks as `(path, raw target)`. The link is recorded
    /// as a Git link, never followed.
    pub(in crate::runner) symlinks: Vec<(String, String)>,
}

/// The working-tree source closure a general remote task ships: the tracked
/// working tree plus the checkout's untracked, non-ignored files, so a file that
/// was just written reaches the remote machine as it reaches local execution
/// (effigy#1244). A tracked relative symlink that stays inside the checkout
/// appears as a link (effigy#1261). Effigy's private state, local secret files,
/// ignored paths, untracked links and other non-regular entries never appear.
pub(in crate::runner) fn working_tree_source(
    caller: &Path,
) -> Result<AuthorizedSource, RunnerError> {
    let output = effigy_core::git_exec::run_git_output(
        Some(caller),
        &["ls-files", "-s", "-z"],
        |error| {
            refusal(format!(
                "cannot list the tracked source of `{}`: {error}",
                caller.display()
            ))
        },
        |detail| {
            refusal(format!(
                "cannot list the tracked source of `{}`: {detail}",
                caller.display()
            ))
        },
    )?;
    let raw = String::from_utf8(output.stdout).map_err(|error| {
        refusal(format!(
            "the tracked source list of `{}` is not UTF-8: {error}",
            caller.display()
        ))
    })?;
    let mut files = BTreeMap::new();
    let mut submodules = BTreeMap::new();
    let mut symlinks = BTreeMap::new();
    let mut bytes_total = 0u64;
    // Every tracked link, known before any is validated, so a target can be checked
    // against links that come later in Git's path order (effigy#1261).
    let tracked_links: BTreeSet<String> = raw
        .split('\0')
        .filter_map(|record| {
            let (meta, relative) = record.split_once('\t')?;
            (meta.split(' ').next() == Some("120000")).then(|| relative.to_owned())
        })
        .collect();
    for record in raw.split('\0').filter(|record| !record.is_empty()) {
        let (meta, relative) = record.split_once('\t').ok_or_else(|| {
            refusal(format!(
                "tracked source record `{record}` of `{}` has no path",
                caller.display()
            ))
        })?;
        let mut fields = meta.split(' ');
        let mode = fields.next().unwrap_or_default();
        let object = fields.next().unwrap_or_default();
        // Git already uses `/` between components; a Unix backslash is literal path data.
        let relative = relative.to_owned();
        if excluded_path(&relative) {
            continue;
        }
        let path = caller.join(&relative);
        // A submodule has no working-tree bytes here: its contents are never
        // copied, and the commit the caller records is kept as evidence.
        if mode == "160000" {
            submodules.insert(relative, object.to_owned());
            continue;
        }
        let metadata = std::fs::symlink_metadata(&path).map_err(|error| {
            refusal(format!(
                "tracked source `{}` is missing or unreadable: {error}",
                path.display()
            ))
        })?;
        if mode == "120000" {
            if !metadata.is_symlink() {
                return Err(refusal(format!(
                    "tracked symlink `{}` is no longer a symlink in the working tree; it is not staged",
                    path.display()
                )));
            }
            let target = in_repo_link_target(&relative, &path, &tracked_links)?;
            bytes_total += target.len() as u64;
            working_tree_cap(bytes_total)?;
            symlinks.insert(relative, target);
            continue;
        }
        if metadata.is_symlink() {
            return Err(refusal(format!(
                "tracked source `{}` is a symlink in the working tree but Git records a regular file; it is not staged",
                path.display()
            )));
        }
        if !metadata.is_file() {
            return Err(refusal(format!(
                "tracked source `{}` is not a regular file; it is not staged",
                path.display()
            )));
        }
        working_tree_cap(bytes_total + metadata.len())?;
        let bytes = std::fs::read(&path).map_err(|error| {
            refusal(format!(
                "tracked source `{}` is unreadable: {error}",
                path.display()
            ))
        })?;
        let executable = mode == "100755";
        bytes_total += bytes.len() as u64;
        files.insert(relative, executable);
    }
    add_untracked_files(caller, &mut files, &mut bytes_total)?;
    Ok(AuthorizedSource {
        files: files.into_iter().collect(),
        submodules: submodules.into_iter().collect(),
        symlinks: symlinks.into_iter().collect(),
    })
}

/// Whether a closure path is excluded by rule: Effigy's private state, local
/// secret files and Git's own directory, as `STAGE_EXCLUDED_PREFIXES` declares
/// them for the tracked closure.
fn excluded_path(relative: &str) -> bool {
    STAGE_EXCLUDED_PREFIXES
        .iter()
        .any(|prefix| relative == prefix.trim_end_matches('/') || relative.starts_with(prefix))
}

/// Whether an untracked path may never enter a remote tree.
///
/// The tracked closure applies `STAGE_EXCLUDED_PREFIXES` to the path as a whole.
/// An untracked file is placed by the working tree rather than by Git, so the
/// same safety and secret rules are applied per component: a `.effigy` or `.git`
/// directory anywhere on the path belongs to Effigy or Git, and a local secret
/// file is recognised by its own name wherever it sits.
fn untracked_path_excluded(relative: &str) -> bool {
    if excluded_path(relative)
        || relative
            .split('/')
            .any(|component| component == ".effigy" || component == ".git")
    {
        return true;
    }
    let name = relative
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    name == ".env" || name.starts_with(".env.") || name.ends_with(".env")
}

/// The declared staged-source cap bounds a general remote task's whole
/// working-tree closure: the tracked bytes and every untracked file it adds.
fn working_tree_cap(bytes: u64) -> Result<(), RunnerError> {
    if bytes > STAGED_SOURCE_CAP_BYTES {
        return Err(refusal(format!(
            "this checkout's working-tree source closure is {bytes} bytes, above the declared {STAGED_SOURCE_CAP_BYTES}-byte staged-source cap; nothing is sent"
        )));
    }
    Ok(())
}

/// The target text of a tracked symlink a general remote task ships as a Git link
/// (effigy#1261).
fn in_repo_link_target(
    relative: &str,
    path: &Path,
    tracked_links: &BTreeSet<String>,
) -> Result<String, RunnerError> {
    let refuse = |why: &str| {
        refusal(format!(
            "tracked symlink `{}` {why}; it is not staged",
            path.display()
        ))
    };
    let link =
        std::fs::read_link(path).map_err(|error| refuse(&format!("is unreadable: {error}")))?;
    let target = link
        .into_os_string()
        .into_string()
        .map_err(|_| refuse("has a target that is not UTF-8"))?;
    if target.is_empty() {
        return Err(refuse("has an empty target"));
    }
    if target.contains(['\0', '\n']) {
        return Err(refuse("has a target with a NUL or newline"));
    }
    if Path::new(&target).is_absolute() {
        return Err(refuse("points at an absolute path"));
    }
    let mut resolved: Vec<&str> = relative.split('/').collect();
    resolved.pop();
    let mut through_link = false;
    for component in target.split('/') {
        match component {
            "" | "." => {}
            ".." if through_link => {
                return Err(refuse("climbs back up through another tracked symlink"));
            }
            ".." => {
                if resolved.pop().is_none() {
                    return Err(refuse("points outside the checkout"));
                }
            }
            name => {
                resolved.push(name);
                if tracked_links.contains(&resolved.join("/")) {
                    through_link = true;
                }
            }
        }
    }
    if untracked_path_excluded(&resolved.join("/")) {
        return Err(refuse(
            "points into a path Effigy keeps home (private state, Git or a local secret file)",
        ));
    }
    Ok(target)
}

/// Extend the closure with this checkout's untracked, non-ignored files, so a
/// newly written source file reaches a general remote task the way it reaches
/// local execution (effigy#1244).
fn add_untracked_files(
    caller: &Path,
    files: &mut BTreeMap<String, bool>,
    bytes_total: &mut u64,
) -> Result<(), RunnerError> {
    let output = effigy_core::git_exec::run_git_output(
        Some(caller),
        &["ls-files", "--others", "--exclude-standard", "-z"],
        |error| {
            refusal(format!(
                "cannot list the untracked source of `{}`: {error}",
                caller.display()
            ))
        },
        |detail| {
            refusal(format!(
                "cannot list the untracked source of `{}`: {detail}",
                caller.display()
            ))
        },
    )?;
    for record in output.stdout.split(|byte| *byte == 0) {
        let Ok(relative) = std::str::from_utf8(record) else {
            continue;
        };
        if relative.is_empty() || untracked_path_excluded(relative) || files.contains_key(relative)
        {
            continue;
        }
        let path = caller.join(relative);
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(refusal(format!(
                    "untracked source `{}` is unreadable: {error}",
                    path.display()
                )))
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            continue;
        }
        working_tree_cap(*bytes_total + metadata.len())?;
        let bytes = std::fs::read(&path).map_err(|error| {
            refusal(format!(
                "untracked source `{}` is unreadable: {error}",
                path.display()
            ))
        })?;
        *bytes_total += bytes.len() as u64;
        files.insert(relative.to_owned(), is_executable(&metadata));
    }
    Ok(())
}

#[cfg(test)]
mod working_tree_tests {
    use std::path::Path;
    use std::process::Command;

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "effigy test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "effigy test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A checkout with an origin, a tracked source tree and one ignored directory.
    fn checkout() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &["init", "--quiet"]);
        git(
            repo.path(),
            &[
                "remote",
                "add",
                "origin",
                "https://example.invalid/effigy.git",
            ],
        );
        std::fs::create_dir_all(repo.path().join("src")).unwrap();
        std::fs::write(repo.path().join("src/lib.rs"), "mod old;\n").unwrap();
        std::fs::write(repo.path().join("kept.txt"), "one\n").unwrap();
        std::fs::write(repo.path().join(".gitignore"), "target/\n").unwrap();
        git(repo.path(), &["add", "."]);
        git(repo.path(), &["commit", "--quiet", "-m", "base"]);
        repo
    }

    fn names(source: &AuthorizedSource) -> Vec<String> {
        source.files.iter().map(|(path, _)| path.clone()).collect()
    }

    fn executable(source: &AuthorizedSource, path: &str) -> bool {
        source
            .files
            .iter()
            .find(|(name, _)| name == path)
            .map(|(_, executable)| *executable)
            .unwrap_or_else(|| panic!("`{path}` is not in the closure"))
    }

    #[test]
    fn working_tree_source_carries_untracked_files_and_keeps_secrets_ignored_paths_and_links_home()
    {
        let repo = checkout();
        std::fs::write(repo.path().join("src/lib.rs"), "mod old;\nmod new_mod;\n").unwrap();
        std::fs::write(repo.path().join("src/new_mod.rs"), "pub fn fresh() {}\n").unwrap();
        std::fs::create_dir_all(repo.path().join("scripts")).unwrap();
        std::fs::write(repo.path().join("scripts/run.sh"), "#!/bin/sh\necho hi\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                repo.path().join("scripts/run.sh"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        std::fs::create_dir_all(repo.path().join("target")).unwrap();
        std::fs::write(repo.path().join("target/ignored.rs"), "ignored\n").unwrap();
        std::fs::create_dir_all(repo.path().join(".effigy")).unwrap();
        std::fs::write(repo.path().join(".effigy/state.json"), "{}\n").unwrap();
        std::fs::write(repo.path().join(".env"), "TOKEN=root\n").unwrap();
        std::fs::write(repo.path().join(".env.local"), "TOKEN=local\n").unwrap();
        std::fs::create_dir_all(repo.path().join("sub")).unwrap();
        std::fs::write(repo.path().join("sub/secret.env"), "TOKEN=nested\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(repo.path().join("kept.txt"), repo.path().join("link.txt"))
            .unwrap();

        let source = working_tree_source(repo.path()).unwrap();

        assert_eq!(
            names(&source),
            vec![
                ".gitignore".to_owned(),
                "kept.txt".to_owned(),
                "scripts/run.sh".to_owned(),
                "src/lib.rs".to_owned(),
                "src/new_mod.rs".to_owned(),
            ],
            "the working-tree closure is the tracked tree plus untracked source, and nothing else"
        );
        #[cfg(unix)]
        assert!(
            executable(&source, "scripts/run.sh"),
            "an untracked executable keeps its executable bit"
        );
        assert!(!executable(&source, "src/new_mod.rs"));
        assert!(
            source.submodules.is_empty(),
            "no submodule is recorded in this checkout"
        );
    }

    #[cfg(unix)]
    fn commit_all(repo: &Path) {
        git(repo, &["add", "."]);
        git(repo, &["commit", "--quiet", "-m", "fixture"]);
    }

    #[cfg(unix)]
    fn tracked_link(repo: &Path, relative: &str, target: &str) {
        let link = repo.join(relative);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target, &link).unwrap();
        commit_all(repo);
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_ships_a_tracked_in_repo_symlink_as_a_link() {
        let repo = checkout();
        std::fs::create_dir_all(repo.path().join(".agents/skills/impeccable")).unwrap();
        std::fs::write(
            repo.path().join(".agents/skills/impeccable/SKILL.md"),
            "skill\n",
        )
        .unwrap();
        tracked_link(
            repo.path(),
            ".claude/skills/impeccable",
            "../../.agents/skills/impeccable",
        );

        let source = working_tree_source(repo.path()).unwrap();

        assert_eq!(
            source.symlinks,
            vec![(
                ".claude/skills/impeccable".to_owned(),
                "../../.agents/skills/impeccable".to_owned()
            )],
            "the link carries its raw target text"
        );
        assert!(
            !names(&source).contains(&".claude/skills/impeccable".to_owned()),
            "a link is never staged as a file"
        );
        assert!(names(&source).contains(&".agents/skills/impeccable/SKILL.md".to_owned()));
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_refuses_a_tracked_link_that_escapes_or_reaches_a_secret_path() {
        let cases = [
            ("link", "/etc/passwd", "points at an absolute path"),
            ("link", "../outside", "points outside the checkout"),
            (
                "sub/link",
                "../../../etc/passwd",
                "points outside the checkout",
            ),
            (
                "sub/link",
                "../.env",
                "private state, Git or a local secret file",
            ),
            (
                "sub/link",
                "../.effigy/state.json",
                "private state, Git or a local secret file",
            ),
            (
                "sub/link",
                "../.git/config",
                "private state, Git or a local secret file",
            ),
            (
                "sub/link",
                "../sub/secret.env",
                "private state, Git or a local secret file",
            ),
        ];
        for (link, target, cause) in cases {
            let repo = checkout();
            tracked_link(repo.path(), link, target);
            let error = working_tree_source(repo.path()).unwrap_err().to_string();
            assert!(
                error.contains("symlink") && error.contains(cause),
                "`{link}` -> `{target}`: {error}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_refuses_a_link_that_climbs_back_up_through_another_tracked_link() {
        let repo = checkout();
        tracked_link(repo.path(), "d", ".");
        tracked_link(repo.path(), "escape", "d/../outside");
        let error = working_tree_source(repo.path()).unwrap_err().to_string();
        assert!(
            error.contains("symlink")
                && error.contains("climbs back up through another tracked symlink"),
            "{error}"
        );

        let repo = checkout();
        std::fs::create_dir_all(repo.path().join("sub")).unwrap();
        std::fs::write(repo.path().join("sub/inner.txt"), "in\n").unwrap();
        tracked_link(repo.path(), "d", "sub");
        tracked_link(repo.path(), "reach", "d/inner.txt");
        let source = working_tree_source(repo.path()).unwrap();
        assert!(source.symlinks.iter().any(|(path, _)| path == "reach"));
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_refuses_a_link_that_git_and_the_working_tree_disagree_on() {
        let repo = checkout();
        tracked_link(repo.path(), "ln", "src/lib.rs");
        std::fs::remove_file(repo.path().join("ln")).unwrap();
        std::fs::write(repo.path().join("ln"), "plain\n").unwrap();
        let error = working_tree_source(repo.path()).unwrap_err().to_string();
        assert!(error.contains("no longer a symlink"), "{error}");

        let repo = checkout();
        std::fs::remove_file(repo.path().join("kept.txt")).unwrap();
        std::os::unix::fs::symlink("src/lib.rs", repo.path().join("kept.txt")).unwrap();
        let error = working_tree_source(repo.path()).unwrap_err().to_string();
        assert!(error.contains("Git records a regular file"), "{error}");
    }

    #[test]
    fn working_tree_source_refuses_an_untracked_file_above_the_staged_source_cap() {
        let repo = checkout();
        let huge = repo.path().join("huge.bin");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(STAGED_SOURCE_CAP_BYTES + 1).unwrap();
        drop(file);

        let error = working_tree_source(repo.path()).unwrap_err();

        assert!(error.to_string().contains("staged-source cap"), "{error}");
    }

    #[test]
    fn working_tree_source_refuses_a_tracked_closure_above_the_staged_source_cap() {
        let repo = checkout();
        let huge = repo.path().join("kept.txt");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(STAGED_SOURCE_CAP_BYTES + 1).unwrap();
        drop(file);

        let error = working_tree_source(repo.path()).unwrap_err();

        assert!(error.to_string().contains("staged-source cap"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_opens_the_path_git_listed_not_a_backslash_rewrite() {
        let repo = checkout();
        git(repo.path(), &["rm", "--quiet", "kept.txt"]);
        std::fs::write(repo.path().join(".gitignore"), "private/\n").unwrap();
        git(repo.path(), &["add", ".gitignore"]);
        git(repo.path(), &["commit", "--quiet", "-m", "ignore private"]);
        std::fs::create_dir_all(repo.path().join("private")).unwrap();
        std::fs::write(repo.path().join("private/data.txt"), "TOKEN=never-sent\n").unwrap();
        std::fs::write(repo.path().join("private\\data.txt"), "benign\n").unwrap();

        let source = working_tree_source(repo.path()).unwrap();

        assert_eq!(
            names(&source),
            vec![
                ".gitignore".to_owned(),
                "private\\data.txt".to_owned(),
                "src/lib.rs".to_owned(),
            ],
            "the ignored file is never a closure entry, and the literal name Git listed is"
        );
        assert!(
            !executable(&source, "private\\data.txt"),
            "the untracked file keeps its own mode"
        );
    }

    #[cfg(unix)]
    #[test]
    fn working_tree_source_tracks_literal_backslash_path_without_reading_ignored_slash_path() {
        let repo = checkout();
        std::fs::write(repo.path().join(".gitignore"), "private/\n").unwrap();
        git(repo.path(), &["add", ".gitignore"]);
        git(repo.path(), &["commit", "--quiet", "-m", "ignore private"]);
        std::fs::create_dir_all(repo.path().join("private")).unwrap();
        std::fs::write(
            repo.path().join("private/data.txt"),
            b"ignored secret bytes\n",
        )
        .unwrap();
        std::fs::write(
            repo.path().join("private\\data.txt"),
            b"tracked source bytes\n",
        )
        .unwrap();
        git(repo.path(), &["add", "--all"]);
        git(
            repo.path(),
            &["commit", "--quiet", "-m", "track literal backslash path"],
        );

        let source = working_tree_source(repo.path()).unwrap();
        let entry_names = names(&source);

        assert!(
            entry_names.contains(&"private\\data.txt".to_owned()),
            "the tracked literal backslash path enters the closure"
        );
        assert!(
            !entry_names.contains(&"private/data.txt".to_owned()),
            "the ignored file at the slash path is never in the closure"
        );
    }

    #[test]
    fn untracked_path_exclusion_covers_secret_names_at_any_depth() {
        for excluded in [
            ".env",
            ".env.local",
            "sub/.env.production",
            "secret.env",
            "sub/secret.env",
            ".effigy/state.json",
            "sub/.effigy/state.json",
            ".git/config",
        ] {
            assert!(
                untracked_path_excluded(excluded),
                "`{excluded}` is excluded"
            );
        }
        for included in [
            "src/new_mod.rs",
            "environment.rs",
            "scripts/run.sh",
            "src/env.rs",
        ] {
            assert!(!untracked_path_excluded(included), "`{included}` is source");
        }
    }
}
