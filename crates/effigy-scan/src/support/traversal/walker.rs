use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::{WalkBuilder, WalkState};

use super::super::ScanError;
use super::paths::rel_path_str;

pub fn compile_glob_set(patterns: &[String], label: &str) -> Result<Option<GlobSet>, ScanError> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = Glob::new(pattern).map_err(|error| {
            ScanError::invocation(format!("invalid `{label}` glob `{pattern}`: {error}"))
        })?;
        builder.add(glob);
    }
    let set = builder.build().map_err(|error| {
        ScanError::invocation(format!("failed to compile `{label}` glob set: {error}"))
    })?;
    Ok(Some(set))
}

fn build_scan_walk(root: &Path, respect_gitignore: bool) -> WalkBuilder {
    let mut walk = WalkBuilder::new(root);
    let has_git_dir = root.join(".git").exists();
    walk.hidden(false)
        .ignore(respect_gitignore)
        .git_ignore(respect_gitignore)
        .git_exclude(respect_gitignore && has_git_dir)
        .git_global(respect_gitignore)
        .require_git(has_git_dir)
        .parents(respect_gitignore && has_git_dir)
        .follow_links(false);
    if respect_gitignore && !has_git_dir {
        for ignore_name in [".ignore", ".gitignore"] {
            let ignore_path = root.join(ignore_name);
            if ignore_path.is_file() {
                let _ = walk.add_ignore(ignore_path);
            }
        }
    }
    walk
}

/// A walk-visible file that passed the ignore rules, the skipped roots and
/// the include/exclude filters.
pub struct ScanCandidate {
    pub path: PathBuf,
    pub rel: PathBuf,
    pub rel_str: String,
}

/// Walks `root` in parallel and returns every file a scan should read, sorted
/// by relative path. Sorting makes the order independent of directory-read
/// order and of which walker thread finished first.
///
/// Errors are selected deterministically: walk and path errors are collected
/// from every thread, and when several occur the one with the smallest
/// rendered message is returned.
pub fn collect_scan_candidates<ShouldSkip>(
    root: &Path,
    skipped_roots: &[PathBuf],
    respect_gitignore: bool,
    include_patterns: &[String],
    exclude_patterns: &[String],
    should_skip: ShouldSkip,
) -> Result<Vec<ScanCandidate>, ScanError>
where
    ShouldSkip: Fn(&Path, &str, Option<&GlobSet>, Option<&GlobSet>) -> bool + Sync,
{
    let include = compile_glob_set(include_patterns, "include")?;
    let exclude = compile_glob_set(exclude_patterns, "exclude")?;
    let candidates = Mutex::new(Vec::<ScanCandidate>::new());
    let errors = Mutex::new(Vec::<ScanError>::new());

    build_scan_walk(root, respect_gitignore)
        .build_parallel()
        .run(|| {
            Box::new(|entry| {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        // A walk entry that cannot be produced (unreadable
                        // directory, broken traversal) is a typed read
                        // failure naming the walk root plus the underlying
                        // error, never a bare label.
                        push_locked(&errors, ScanError::read_failed(root.display(), error));
                        return WalkState::Continue;
                    }
                };
                if !entry
                    .file_type()
                    .map(|kind| kind.is_file())
                    .unwrap_or(false)
                {
                    return WalkState::Continue;
                }

                let path = entry.path();
                if skipped_roots
                    .iter()
                    .any(|skip_root| path.starts_with(skip_root))
                {
                    return WalkState::Continue;
                }

                let rel = path.strip_prefix(root).unwrap_or(path);
                let rel_str = match rel_path_str(rel) {
                    Ok(rel_str) => rel_str,
                    Err(error) => {
                        push_locked(&errors, error);
                        return WalkState::Continue;
                    }
                };
                if rel_str.is_empty()
                    || should_skip(rel, &rel_str, include.as_ref(), exclude.as_ref())
                {
                    return WalkState::Continue;
                }

                push_locked(
                    &candidates,
                    ScanCandidate {
                        path: path.to_path_buf(),
                        rel: rel.to_path_buf(),
                        rel_str,
                    },
                );
                WalkState::Continue
            })
        });

    let errors = take_locked(errors);
    if let Some(error) = errors
        .into_iter()
        .min_by(|left, right| left.to_string().cmp(&right.to_string()))
    {
        return Err(error);
    }

    let mut candidates = take_locked(candidates);
    candidates.sort_by(|left, right| left.rel_str.cmp(&right.rel_str));
    Ok(candidates)
}

/// Walks files and calls `visit` on each one in relative-path order.
pub fn walk_scan_files<ShouldSkip, Visit>(
    root: &Path,
    skipped_roots: &[PathBuf],
    respect_gitignore: bool,
    include_patterns: &[String],
    exclude_patterns: &[String],
    should_skip: ShouldSkip,
    mut visit: Visit,
) -> Result<(), ScanError>
where
    ShouldSkip: Fn(&Path, &str, Option<&GlobSet>, Option<&GlobSet>) -> bool + Sync,
    Visit: FnMut(&Path, &Path, &str) -> Result<(), ScanError>,
{
    let candidates = collect_scan_candidates(
        root,
        skipped_roots,
        respect_gitignore,
        include_patterns,
        exclude_patterns,
        should_skip,
    )?;
    for candidate in &candidates {
        visit(&candidate.path, &candidate.rel, &candidate.rel_str)?;
    }
    Ok(())
}

fn push_locked<T>(slot: &Mutex<Vec<T>>, value: T) {
    slot.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(value);
}

fn take_locked<T>(slot: Mutex<Vec<T>>) -> Vec<T> {
    slot.into_inner().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_walk_root_is_a_typed_read_failure() {
        // A walk root that cannot even be listed must fail closed as a
        // typed `ReadFailed` naming the root, never a bare label.
        let missing = Path::new("/definitely/not/here/effigy-scan-walk-test");
        let error = walk_scan_files(
            missing,
            &[],
            false,
            &[],
            &[],
            |_, _, _, _| false,
            |_, _, _| Ok(()),
        )
        .expect_err("missing walk root must fail");
        assert!(
            matches!(error, ScanError::ReadFailed { .. }),
            "got: {error}"
        );
        assert!(
            error.to_string().contains("effigy-scan-walk-test"),
            "got: {error}"
        );
    }

    #[test]
    fn candidates_are_sorted_by_relative_path() {
        let temp = tempfile::tempdir().expect("tempdir");
        for name in ["zeta.rs", "alpha.rs", "mid/beta.rs", "mid/aaa.rs"] {
            let path = temp.path().join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, "fn f() {}\n").expect("write");
        }
        let candidates =
            collect_scan_candidates(temp.path(), &[], false, &[], &[], |_, _, _, _| false)
                .expect("walk");
        let names = candidates
            .iter()
            .map(|candidate| candidate.rel_str.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, ["alpha.rs", "mid/aaa.rs", "mid/beta.rs", "zeta.rs"]);
    }
}
