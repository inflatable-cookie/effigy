//! Ecosystem `prepare` steps for a remote placement: which lockfiles and Rust
//! manifests a command targets, and the Barge v2 `prepare` command that installs
//! or fetches them on the machine before the command runs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use effigy_core::shell::shell_quote;

use crate::runner::error::RunnerError;

use super::relative_cwd;

/// Directory flags whose following value names a directory a command runs in.
const DIRECTORY_FLAGS: &[&str] = &["-C", "--cwd", "--prefix", "--dir", "--working-directory"];

/// The JavaScript package manager whose lockfile a directory holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum JsLockfile {
    Bun,
    Pnpm,
    Npm,
}

#[cfg(test)]
pub(super) fn prepare_command(
    checkout: &Path,
    cwd: &Path,
    command: &str,
) -> Result<Option<Vec<String>>, RunnerError> {
    prepare_command_with_preamble(checkout, cwd, command, &[])
}

/// Automatically build a Barge v2 `prepare` command for JS/TS and Rust
/// lockfiles present in `cwd` or `checkout` (or referenced via `--manifest-path`
/// / literal `cd`). Returns `None` when no known lockfile applies.
pub(super) fn prepare_command_with_preamble(
    checkout: &Path,
    cwd: &Path,
    command: &str,
    preamble: &[String],
) -> Result<Option<Vec<String>>, RunnerError> {
    let mut steps = Vec::new();
    let target_dirs = command_target_dirs(checkout, cwd, command);
    let rust_manifests = detect_rust_manifests(checkout, cwd, command, &target_dirs)?;
    let uploaded = if rust_manifests.is_empty() {
        BTreeSet::new()
    } else {
        uploaded_paths(checkout)?
    };
    for rel_manifest in rust_manifests {
        // `--locked` makes cargo refuse to write a lockfile the machine does not
        // hold, so it is passed only when the lockfile is part of the upload.
        let locked = if lockfile_uploaded(checkout, &rel_manifest, &uploaded) {
            " --locked"
        } else {
            ""
        };
        let is_root_from_root =
            rel_manifest == "Cargo.toml" && relative_cwd(checkout, cwd)?.is_none();
        if is_root_from_root {
            steps.push(format!(
                "if command -v cargo >/dev/null 2>&1; then CARGO_NET_GIT_FETCH_WITH_CLI=\"${{CARGO_NET_GIT_FETCH_WITH_CLI:-true}}\" cargo fetch{locked}; fi"
            ));
        } else {
            let quoted = shell_quote(&rel_manifest);
            steps.push(format!(
                "if command -v cargo >/dev/null 2>&1; then CARGO_NET_GIT_FETCH_WITH_CLI=\"${{CARGO_NET_GIT_FETCH_WITH_CLI:-true}}\" cargo fetch{locked} --manifest-path \"$BARGE_WORK_DIR\"/{quoted}; fi"
            ));
        }
    }

    let js_targets = detect_js_lockfiles(checkout, cwd, command, &target_dirs)?;
    for (rel_dir, lockfile) in js_targets {
        let dir_expr = match rel_dir {
            Some(rel) => format!("\"$BARGE_WORK_DIR\"/{}", shell_quote(&rel)),
            None => "\"$BARGE_WORK_DIR\"".to_owned(),
        };
        let step = match lockfile {
            JsLockfile::Bun => format!(
                "if command -v bun >/dev/null 2>&1; then (cd {dir_expr} && bun install --frozen-lockfile); fi"
            ),
            JsLockfile::Pnpm => format!(
                "if command -v pnpm >/dev/null 2>&1; then (cd {dir_expr} && pnpm install --frozen-lockfile); elif command -v corepack >/dev/null 2>&1; then (cd {dir_expr} && corepack pnpm install --frozen-lockfile); fi"
            ),
            JsLockfile::Npm => format!(
                "if command -v npm >/dev/null 2>&1; then (cd {dir_expr} && npm ci --prefer-offline); fi"
            ),
        };
        steps.push(step);
    }

    if steps.is_empty() {
        return Ok(None);
    }
    let mut script = String::from("set -eu\n");
    if !preamble.is_empty() {
        script.push_str(&preamble.join("\n"));
        script.push('\n');
    }
    script.push_str(&steps.join("\n"));
    Ok(Some(vec!["sh".to_owned(), "-c".to_owned(), script]))
}

fn detect_rust_manifests(
    checkout: &Path,
    cwd: &Path,
    command: &str,
    target_dirs: &[PathBuf],
) -> Result<BTreeSet<String>, RunnerError> {
    let mut manifests = BTreeSet::new();
    for raw_path in extract_manifest_paths(command) {
        if raw_path.contains(['$', '`', '~', '*', '?', '[', '{']) {
            continue;
        }
        let resolved = normalize_lexical(&cwd.join(&raw_path));
        if resolved.starts_with(checkout)
            && resolved.is_file()
            && has_cargo_lock_in_ancestors(&resolved, checkout)
        {
            if let Some(rel) = relative_cwd(checkout, &resolved)? {
                manifests.insert(rel);
            }
        }
    }
    if !manifests.is_empty() {
        return Ok(manifests);
    }

    if cwd.join("Cargo.lock").is_file() && cwd.join("Cargo.toml").is_file() {
        manifests.insert(
            relative_cwd(checkout, &cwd.join("Cargo.toml"))?.unwrap_or_else(|| "Cargo.toml".into()),
        );
        return Ok(manifests);
    }
    if cwd.join("Cargo.toml").is_file() {
        if let Some(lock_dir) = find_ancestor_with_file(cwd, checkout, "Cargo.lock") {
            let manifest = if lock_dir.join("Cargo.toml").is_file() {
                lock_dir.join("Cargo.toml")
            } else {
                cwd.join("Cargo.toml")
            };
            manifests
                .insert(relative_cwd(checkout, &manifest)?.unwrap_or_else(|| "Cargo.toml".into()));
            return Ok(manifests);
        }
    }

    for dir in target_dirs {
        if dir.join("Cargo.lock").is_file() && dir.join("Cargo.toml").is_file() {
            manifests.insert(
                relative_cwd(checkout, &dir.join("Cargo.toml"))?
                    .unwrap_or_else(|| "Cargo.toml".into()),
            );
        } else if dir.join("Cargo.toml").is_file() {
            if let Some(lock_dir) = find_ancestor_with_file(dir, checkout, "Cargo.lock") {
                let manifest = if lock_dir.join("Cargo.toml").is_file() {
                    lock_dir.join("Cargo.toml")
                } else {
                    dir.join("Cargo.toml")
                };
                manifests.insert(
                    relative_cwd(checkout, &manifest)?.unwrap_or_else(|| "Cargo.toml".into()),
                );
            }
        }
    }
    if !manifests.is_empty() {
        return Ok(manifests);
    }

    let dedicated_js_subdir = cwd != checkout
        && (cwd.join("package.json").is_file() || js_lockfile_in(cwd).is_some())
        && !command_mentions_rust(command);
    if !dedicated_js_subdir
        && checkout.join("Cargo.lock").is_file()
        && checkout.join("Cargo.toml").is_file()
    {
        manifests.insert("Cargo.toml".to_owned());
    }
    Ok(manifests)
}

fn detect_js_lockfiles(
    checkout: &Path,
    cwd: &Path,
    command: &str,
    target_dirs: &[PathBuf],
) -> Result<BTreeMap<Option<String>, JsLockfile>, RunnerError> {
    let mut found = BTreeMap::new();
    if let Some(lockfile) = js_lockfile_in(cwd) {
        found.insert(relative_cwd(checkout, cwd)?, lockfile);
        return Ok(found);
    }
    for dir in target_dirs {
        if let Some(lockfile) = js_lockfile_in(dir) {
            found.insert(relative_cwd(checkout, dir)?, lockfile);
        }
    }
    if !found.is_empty() {
        return Ok(found);
    }

    let wants_js = cwd == checkout
        || cwd.join("package.json").is_file()
        || target_dirs
            .iter()
            .any(|dir| dir.join("package.json").is_file())
        || command_mentions_js(command);
    if wants_js {
        for ancestor in cwd.ancestors() {
            if let Some(lockfile) = js_lockfile_in(ancestor) {
                found.insert(relative_cwd(checkout, ancestor)?, lockfile);
                break;
            }
            if ancestor == checkout {
                break;
            }
        }
    }
    Ok(found)
}

fn js_lockfile_in(dir: &Path) -> Option<JsLockfile> {
    if dir.join("bun.lock").is_file() || dir.join("bun.lockb").is_file() {
        Some(JsLockfile::Bun)
    } else if dir.join("pnpm-lock.yaml").is_file() {
        Some(JsLockfile::Pnpm)
    } else if dir.join("package-lock.json").is_file() {
        Some(JsLockfile::Npm)
    } else {
        None
    }
}

/// The checkout-relative paths the remote upload carries: Git's tracked files
/// plus its untracked, non-ignored files. This is the closure
/// `workspace_artifact_source::working_tree_source` ships, so a lockfile outside
/// it never reaches the machine.
fn uploaded_paths(checkout: &Path) -> Result<BTreeSet<PathBuf>, RunnerError> {
    let output = effigy_core::git_exec::run_git_output(
        Some(checkout),
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
        |error| {
            RunnerError::task_invocation(format!(
                "cannot list the files a remote task uploads: {error}"
            ))
        },
        |detail| {
            RunnerError::task_invocation(format!(
                "cannot list the files a remote task uploads: {detail}"
            ))
        },
    )?;
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|record| std::str::from_utf8(record).ok())
        .filter(|record| !record.is_empty())
        .map(PathBuf::from)
        .collect())
}

/// Whether the `Cargo.lock` cargo reads for `rel_manifest` is uploaded: the
/// nearest one at or above the manifest's directory, within the checkout.
fn lockfile_uploaded(checkout: &Path, rel_manifest: &str, uploaded: &BTreeSet<PathBuf>) -> bool {
    let Some(start) = checkout.join(rel_manifest).parent().map(Path::to_path_buf) else {
        return false;
    };
    let Some(lock_dir) = find_ancestor_with_file(&start, checkout, "Cargo.lock") else {
        return false;
    };
    lock_dir
        .join("Cargo.lock")
        .strip_prefix(checkout)
        .is_ok_and(|relative| uploaded.contains(relative))
}

fn has_cargo_lock_in_ancestors(manifest: &Path, checkout: &Path) -> bool {
    let Some(start) = manifest.parent() else {
        return false;
    };
    find_ancestor_with_file(start, checkout, "Cargo.lock").is_some()
}

fn find_ancestor_with_file(start: &Path, checkout: &Path, file: &str) -> Option<PathBuf> {
    for ancestor in start.ancestors() {
        if ancestor.join(file).is_file() {
            return Some(ancestor.to_path_buf());
        }
        if ancestor == checkout {
            break;
        }
    }
    None
}

fn extract_manifest_paths(command: &str) -> Vec<String> {
    let tokens = shell_tokens(command);
    let mut paths = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let token = &tokens[index];
        if let Some(value) = token.strip_prefix("--manifest-path=") {
            if !value.is_empty() {
                paths.push(value.to_owned());
            }
            index += 1;
            continue;
        }
        if token == "--manifest-path" {
            if let Some(value) = tokens.get(index + 1) {
                paths.push(value.clone());
                index += 2;
                continue;
            }
        }
        index += 1;
    }
    paths
}

fn command_target_dirs(checkout: &Path, cwd: &Path, command: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for segment in command.split(['\n', ';', '&', '|']) {
        let tokens = shell_tokens(segment);
        if let [word, target] = tokens.as_slice() {
            if matches!(word.as_str(), "cd" | "pushd") {
                if let Some(dir) = resolve_literal_subdir(checkout, cwd, target) {
                    dirs.push(dir);
                }
            }
        }
        let mut index = 0;
        while index < tokens.len() {
            if DIRECTORY_FLAGS.contains(&tokens[index].as_str()) {
                if let Some(target) = tokens.get(index + 1) {
                    if let Some(dir) = resolve_literal_subdir(checkout, cwd, target) {
                        dirs.push(dir);
                    }
                    index += 2;
                    continue;
                }
            }
            index += 1;
        }
    }
    dirs
}

fn resolve_literal_subdir(checkout: &Path, cwd: &Path, value: &str) -> Option<PathBuf> {
    if value.contains(['$', '~', '*', '?', '[', '{']) {
        return None;
    }
    let resolved = normalize_lexical(&cwd.join(value));
    (resolved.starts_with(checkout) && resolved.is_dir()).then_some(resolved)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(
                    normalized.components().next_back(),
                    Some(Component::RootDir | Component::Prefix(_)) | None
                ) {
                    normalized.pop();
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn shell_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;
    for ch in text.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if !in_single && ch == '\\' {
            escaped = true;
            has_token = true;
            continue;
        }
        if !in_double && ch == '\'' {
            in_single = !in_single;
            has_token = true;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
            has_token = true;
            continue;
        }
        if !in_single && !in_double && ch.is_whitespace() {
            if has_token {
                tokens.push(std::mem::take(&mut current));
                has_token = false;
            }
            continue;
        }
        current.push(ch);
        has_token = true;
    }
    if has_token {
        tokens.push(current);
    }
    tokens
}

fn command_mentions_rust(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    lower.contains("cargo") || lower.contains("oxide") || lower.contains("rustc")
}

fn command_mentions_js(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    [
        "bun",
        "npm",
        "pnpm",
        "yarn",
        "vitest",
        "vite",
        "node",
        "npx",
        "tsx",
        "svelte-kit",
        "svelte-check",
    ]
    .iter()
    .any(|tool| lower.contains(tool))
}
