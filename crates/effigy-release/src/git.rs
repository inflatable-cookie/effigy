use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command as ProcessCommand;

use crate::ReleaseError;

/// The working tree's changed paths.
///
/// `GIT_OPTIONAL_LOCKS=0` keeps this a pure read: `release status` and
/// `release --plan` never take the index lock.
fn git_status_paths(repo_root: &Path) -> Result<Vec<String>, ReleaseError> {
    let repo_check = ProcessCommand::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("rev-parse")
        .arg("--is-inside-work-tree")
        .output()
        .map_err(|error| {
            ReleaseError::TaskInvocation(format!("failed to inspect git repository: {error}"))
        })?;
    if !repo_check.status.success() || String::from_utf8_lossy(&repo_check.stdout).trim() != "true"
    {
        return Err(ReleaseError::TaskInvocation(format!(
            "the release run requires a git work tree at {}",
            repo_root.display()
        )));
    }

    let output = ProcessCommand::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["status", "--porcelain=v1", "--untracked-files=all"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|error| {
            ReleaseError::TaskInvocation(format!("failed to inspect git working tree: {error}"))
        })?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(ReleaseError::TaskInvocation(if detail.is_empty() {
            "failed to inspect git working tree".to_owned()
        } else {
            format!("failed to inspect git working tree: {detail}")
        }));
    }

    let stdout = String::from_utf8(output.stdout).map_err(|error| {
        ReleaseError::TaskInvocation(format!("git status output was not utf-8: {error}"))
    })?;
    let mut paths = stdout
        .lines()
        .filter_map(parse_git_status_path)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    paths.sort();
    Ok(paths)
}

/// Whether `repo_root` is a git work tree, and whether its tree is clean.
///
/// `None` means "not a git work tree": resolution reports that rather than
/// failing, because `release status` and `release --plan` read any directory a
/// consumer points them at, and the Run's validate stage is what refuses a
/// release from outside a work tree.
pub fn git_work_tree_clean(repo_root: &Path) -> Result<Option<bool>, ReleaseError> {
    let repo_check = ProcessCommand::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("rev-parse")
        .arg("--is-inside-work-tree")
        .output()
        .map_err(|error| {
            ReleaseError::TaskInvocation(format!("failed to inspect git repository: {error}"))
        })?;
    if !repo_check.status.success() || String::from_utf8_lossy(&repo_check.stdout).trim() != "true"
    {
        return Ok(None);
    }
    git_status_paths(repo_root).map(|paths| Some(paths.is_empty()))
}

pub fn git_head_sha(repo_root: &Path) -> Result<String, ReleaseError> {
    let output = ProcessCommand::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|error| {
            ReleaseError::TaskInvocation(format!("failed to resolve current HEAD: {error}"))
        })?;
    if !output.status.success() {
        return Err(ReleaseError::TaskInvocation(
            "the release run requires a readable current HEAD".to_owned(),
        ));
    }
    let sha = String::from_utf8(output.stdout).map_err(|error| {
        ReleaseError::TaskInvocation(format!("git HEAD output was not utf-8: {error}"))
    })?;
    let trimmed = sha.trim();
    if trimmed.is_empty() {
        Err(ReleaseError::TaskInvocation(
            "the release run requires a readable current HEAD".to_owned(),
        ))
    } else {
        Ok(trimmed.to_owned())
    }
}

pub fn git_tag_exists(repo_root: &Path, tag: &str) -> Result<bool, ReleaseError> {
    let output = ProcessCommand::new("git")
        .arg("-C")
        .arg(repo_root)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/tags/{tag}"),
        ])
        .output()
        .map_err(|error| {
            ReleaseError::TaskInvocation(format!("failed to inspect local git tags: {error}"))
        })?;
    Ok(output.status.success())
}

fn parse_git_status_path(line: &str) -> Option<String> {
    let raw_path = line.get(3..)?.trim();
    if raw_path.is_empty() {
        return None;
    }
    let path = raw_path
        .split_once(" -> ")
        .map(|(_, new_path)| new_path)
        .unwrap_or(raw_path)
        .trim();
    if path.is_empty() {
        None
    } else {
        Some(path.to_owned())
    }
}
