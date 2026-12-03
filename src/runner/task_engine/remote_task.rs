//! Remote placement for a host command whose scope selects a platform
//! (effigy#1213, Barge v2).
//!
//! A command with a non-local platform in its scope is a placement candidate.
//! Barge decides where it runs. The checkout's working directory and submodule
//! needs are part of the placement request, so Barge only chooses a machine that
//! can take them. A remote placement sends the checkout to that machine and
//! returns its exit status and output. Otherwise the command runs on this host
//! only when this host natively satisfies the requirement. A container match is
//! refused: this dispatcher does not run tasks in containers. A checkout the
//! machine cannot receive takes the same host rule.
//!
//! A stop that arrives before the remote run starts sends nothing. A stop that
//! arrives during the run cancels it through Barge's cancellation flag.
//!
//! Commands that invoke Oxide, or reach one through a file, package script, make
//! or just recipe, or effigy task, never leave this host yet. Task 2 retires that
//! guard once Oxide runs on the remote targets. A literal directory or workspace
//! the command selects is followed, so a non-Oxide package stays remote-eligible.
//! A selection the guard cannot read may run only where this host natively
//! satisfies the platform, so it is never sent to a remote target.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use barge::run::{
    Capabilities, Fallback, MachineLease, PlatformConstraint, PlatformRequirement, Resolution,
    RunOutcome, RunRequest, RunResult, RunSource, RunVersion, SubmoduleMode,
};
use barge::Barge;
use barge_machine::{RunEvent, RunOutputStream};
use effigy_kernel::ctx::StopCause;
use effigy_kernel::outcome::WorkloadOutcome;
use effigy_manifest::ManifestTaskPlatform;

use super::process::{workload, EnvOverride, PlainCommand, PlainExit};
use crate::runner::container_command::barge_remote_build::{
    self as remote_build, BargeTransport, GitSource, LeaseGuard, RemoteTransport,
};
use crate::runner::container_command::workspace_artifact_source;
use crate::runner::container_command::{barge_leases, barge_lifecycle};
use crate::runner::error::RunnerError;

/// The budget a remote run gets when neither the command nor its scope bounds it.
const DEFAULT_BUDGET: Duration = Duration::from_secs(3600);
/// The exit status of a remote run that outlived its budget, as `timeout(1)` reports it.
const TIMED_OUT_CODE: i32 = 124;
/// How often the waiting caller reads the stop state while the remote run is in flight.
const POLL: Duration = Duration::from_millis(20);
/// The scope variable Oxide reads; it never reaches a remote command.
const OXIDE_PLATFORM: &str = "OXIDE_PLATFORM";
/// A file the Oxide guard reads up to this size. A larger file counts as
/// Oxide-capable, so an unread script keeps the command on this host.
const SCRIPT_SCAN_LIMIT: u64 = 4 * 1024 * 1024;
/// How many references deep the Oxide guard follows. Past this depth a further
/// reference keeps the command on this host.
const SCAN_DEPTH: usize = 4;
/// How many distinct files one Oxide decision may read before it keeps the
/// command on this host.
const SCAN_FILES: usize = 128;
/// Package managers that run a script from `package.json`.
const PACKAGE_RUNNERS: &[&str] = &["bun", "npm", "pnpm", "yarn"];
/// Shell words that change the directory a chain runs in. `cd` and `pushd` name
/// the directory; `popd` returns to one the guard does not track.
const DIRECTORY_WORDS: &[&str] = &["cd", "pushd", "popd"];
/// Flags whose value is the directory a tool runs in.
const DIRECTORY_FLAGS: &[&str] = &["-C", "--cwd", "--prefix", "--dir", "--working-directory"];
/// Flags whose value names a workspace or package, by name or by path. A yarn
/// `workspace <name>` names one the same way.
const WORKSPACE_FLAGS: &[&str] = &["-w", "--workspace", "-F", "--filter"];
/// Flags that select every workspace or package, which the guard does not read.
const ALL_WORKSPACES_FLAGS: &[&str] = &["-ws", "--workspaces", "-r", "--recursive"];
/// The lifecycle scripts npm runs by name around install, publish, version and
/// test commands. An invocation other than `run` may run any of them.
const LIFECYCLE: &[&str] = &[
    "prepare",
    "preinstall",
    "install",
    "postinstall",
    "preuninstall",
    "uninstall",
    "postuninstall",
    "prepublish",
    "prepublishOnly",
    "prepack",
    "postpack",
    "publish",
    "postpublish",
    "preversion",
    "version",
    "postversion",
    "pretest",
    "test",
    "posttest",
    "prestart",
    "start",
    "poststart",
    "prestop",
    "stop",
    "poststop",
    "prerestart",
    "restart",
    "postrestart",
];

/// A stop the run observed: its exit status and the workload it settles as.
type StopState = (i32, WorkloadOutcome);

/// Where Barge placed a command that does not reach a remote machine.
#[derive(Debug, PartialEq, Eq)]
enum Placement {
    /// This host natively satisfies the requirement.
    Host,
    /// Only a container profile matches. The container lease is returned.
    Container { lease_id: String },
    /// Barge refused the placement.
    Refused { why: String },
}

/// A reference the Oxide guard cannot resolve or read. The command stays local.
#[derive(Debug)]
struct Unresolved;

/// Run `command` on the Barge target its scope selects. `None` means the caller
/// runs it on this host. `label` names the run whose stop state governs it.
pub(super) fn try_run(
    label: &str,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    let Some(candidate) = remote_candidate(
        super::spawn_env::platform_override(),
        command.command,
        command.cwd,
    ) else {
        return Ok(None);
    };
    // Accounts with no Barge state keep their existing local behavior.
    let Some(barge) = barge_lifecycle::open_wired_barge()? else {
        return Ok(None);
    };
    // A stop already pending means the command does not start, here or elsewhere.
    if let Some(stop) = pending_stop(label) {
        return Ok(Some(stopped_exit(stop)));
    }
    place_and_run(&barge, label, &candidate, command)
}

/// The platform a command's scope names, when that command may leave the host.
fn remote_candidate(scope: Option<Option<String>>, command: &str, cwd: &Path) -> Option<Candidate> {
    let platform = scope.flatten()?;
    if ManifestTaskPlatform::parse(&platform).ok()?.is_local() {
        return None;
    }
    match reach(command, cwd) {
        Reach::Oxide => None,
        Reach::Clean => Some(Candidate {
            platform,
            unresolved: None,
        }),
        Reach::Selection => Some(Candidate {
            platform,
            unresolved: Some(UNRESOLVED_SELECTION),
        }),
    }
}

/// A command that may leave the host, with the platform its scope names. A
/// `Some` `unresolved` reason means the guard could not read a directory or
/// workspace the command selects, so it may run only where this host natively
/// satisfies the platform.
#[derive(Debug, PartialEq, Eq)]
struct Candidate {
    platform: String,
    unresolved: Option<&'static str>,
}

const UNRESOLVED_SELECTION: &str = "the command selects a directory or workspace this guard cannot read, so it runs only on a host that natively satisfies the platform";

/// What the Oxide guard found a command reaching. The variants are ordered by how
/// strongly they keep the command on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Reach {
    /// Nothing the command reaches invokes Oxide, and every directory and workspace it
    /// selects was read.
    Clean,
    /// A directory or workspace selection the guard could not read. Nothing it read
    /// invokes Oxide, but the command may run in a package the guard did not read.
    Selection,
    /// The command invokes Oxide, reads `OXIDE_PLATFORM`, or reaches a reference the
    /// guard could not read. It stays on this host.
    Oxide,
}

/// Whether a command invokes Oxide, reads `OXIDE_PLATFORM`, or reaches Oxide
/// through what it names. Only the invocation's own references are followed, so
/// an unrelated Oxide task in the same manifest does not taint it.
#[cfg(test)]
fn uses_oxide_contract(command: &str, cwd: &Path) -> bool {
    reach(command, cwd) == Reach::Oxide
}

/// What a command reaches, from `cwd`.
fn reach(command: &str, cwd: &Path) -> Reach {
    reaches_oxide(command, cwd, 0, &mut Walk::default())
}

/// What one Oxide decision has read and followed. A script, recipe or task is
/// followed once, and a file is read once. A reference reached again was already
/// checked by its first visit, so a cycle ends without counting as Oxide.
#[derive(Default)]
struct Walk {
    files: HashSet<PathBuf>,
    scripts: HashSet<(PathBuf, String)>,
}

impl Walk {
    /// Marks a script, recipe or task as followed. `Ok(false)` when it already was.
    fn follow(&mut self, dir: &Path, key: String) -> Result<bool, Unresolved> {
        let entry = (dir.to_path_buf(), key);
        if self.scripts.contains(&entry) {
            return Ok(false);
        }
        if self.scripts.len() >= SCAN_FILES {
            return Err(Unresolved);
        }
        self.scripts.insert(entry);
        Ok(true)
    }
}

/// A script, recipe or effigy task a command runs: the directory it runs in, the
/// key that names it in the walk, and its text.
type Invocation = (PathBuf, String, String);

/// What `text`, run from `cwd`, reaches. The text is a command or a script body.
/// A file it names, a package script it runs, a make or just recipe it runs, and
/// an effigy task it runs are each followed in turn, in the directory the command
/// runs them in.
///
/// The text is split into chain segments on newlines and `;`, `&`, `|`. A plain
/// `cd` or `pushd` moves the directory for the rest of the chain. Anything the guard
/// does not follow keeps a result from being `Clean`: a directory it cannot read,
/// `popd`, a subshell, a pipeline, or a workspace selection it cannot resolve. A
/// reference that cannot be read is `Oxide`, as before.
fn reaches_oxide(text: &str, cwd: &Path, depth: usize, walk: &mut Walk) -> Reach {
    if depth > SCAN_DEPTH || text.to_ascii_lowercase().contains("oxide") {
        return Reach::Oxide;
    }
    let complex = has_complex_shell(text);
    let mut dir = cwd.to_path_buf();
    let mut found = Reach::Clean;
    for segment in text.split(['\n', ';', '&', '|']) {
        let words: Vec<&str> = command_words(segment).collect();
        if words.is_empty() {
            continue;
        }
        // Expansion in the segment means its words are not what the shell runs.
        let opaque = complex || segment.contains(['$', '~', '*', '?', '[', '{', '"', '\'', '`']);
        let raw: Vec<&str> = segment.split_whitespace().collect();
        if matches!(raw.as_slice(), [word, _] if DIRECTORY_WORDS.contains(word)) && !opaque {
            match literal_dir(&dir, raw[1]) {
                Some(next) if raw[0] != "popd" => dir = next,
                _ => found = found.max(Reach::Selection),
            }
            continue;
        }
        if words.iter().any(|word| DIRECTORY_WORDS.contains(word)) {
            found = found.max(Reach::Selection);
        }
        let (invocation_dir, unresolved, words) = take_selectors(&dir, &words, opaque);
        if unresolved {
            found = found.max(Reach::Selection);
        }
        for (index, word) in words.iter().enumerate() {
            let following = &words[index + 1..];
            let invoked = if PACKAGE_RUNNERS.contains(word) {
                package_scripts(&invocation_dir, following)
            } else if *word == "make" || *word == "just" {
                recipe(&invocation_dir, word, following)
            } else if *word == "effigy" {
                effigy_task(&invocation_dir, following)
            } else {
                Ok(Vec::new())
            };
            let invoked = match invoked {
                Ok(invoked) => invoked,
                Err(Unresolved) => return Reach::Oxide,
            };
            for (script_dir, key, body) in invoked {
                match walk.follow(&script_dir, key) {
                    Ok(true) => match reaches_oxide(&body, &script_dir, depth + 1, walk) {
                        Reach::Oxide => return Reach::Oxide,
                        below => found = found.max(below),
                    },
                    Ok(false) => {}
                    Err(Unresolved) => return Reach::Oxide,
                }
            }
            match take_file(&invocation_dir.join(word), walk) {
                Ok(Some(body)) => match reaches_oxide(&body, &invocation_dir, depth + 1, walk) {
                    Reach::Oxide => return Reach::Oxide,
                    below => found = found.max(below),
                },
                Ok(None) => {}
                Err(Unresolved) => return Reach::Oxide,
            }
        }
    }
    found
}

/// Whether a chain uses shell syntax the guard does not follow: a pipeline, a
/// subshell, a command substitution or backgrounding. A directory change inside one
/// of them does not reach the commands after it, so the guard reads none of it.
fn has_complex_shell(text: &str) -> bool {
    if text.contains(['|', '(', ')', '`']) {
        return true;
    }
    text.replace("&&", "")
        .replace(">&", "")
        .replace("<&", "")
        .replace("&>", "")
        .contains('&')
}

/// Takes the directory and workspace selectors out of one chain segment's words.
/// The directory a tool runs in is the one its flag names, or the workspace's
/// directory. The rest of the words are returned, with the selectors removed. A
/// selector the guard cannot read, or a selector in an opaque segment, reports
/// `unresolved` and leaves the directory unchanged.
fn take_selectors<'a>(
    dir: &Path,
    words: &[&'a str],
    opaque: bool,
) -> (PathBuf, bool, Vec<&'a str>) {
    let mut selected: Option<PathBuf> = None;
    let mut unresolved = false;
    let mut remaining = Vec::new();
    let mut index = 0;
    while index < words.len() {
        let word = words[index];
        let value = words.get(index + 1).copied();
        let yarn_workspace = word == "workspace" && index > 0 && words[index - 1] == "yarn";
        if ALL_WORKSPACES_FLAGS.contains(&word) {
            unresolved = true;
            index += 1;
            continue;
        }
        if DIRECTORY_FLAGS.contains(&word) || WORKSPACE_FLAGS.contains(&word) || yarn_workspace {
            let target = value.and_then(|value| {
                if DIRECTORY_FLAGS.contains(&word) {
                    literal_dir(dir, value)
                } else {
                    resolve_workspace(dir, value)
                }
            });
            match target {
                Some(target) if selected.is_none() && !opaque => selected = Some(target),
                _ => unresolved = true,
            }
            index += if value.is_some() { 2 } else { 1 };
            continue;
        }
        remaining.push(word);
        index += 1;
    }
    (
        selected.unwrap_or_else(|| dir.to_path_buf()),
        unresolved,
        remaining,
    )
}

/// The directory a literal relative path names from `dir`, when it names a
/// directory inside `dir`. Absolute paths, parent steps, and anything a shell would
/// expand are not literal, so they return `None`.
fn literal_dir(dir: &Path, value: &str) -> Option<PathBuf> {
    if value.contains(['$', '~', '*', '?', '[', '{', '"', '\'']) {
        return None;
    }
    let mut next = dir.to_path_buf();
    for part in Path::new(value).components() {
        match part {
            Component::Normal(name) => next.push(name),
            Component::CurDir => {}
            _ => return None,
        }
    }
    next.is_dir().then_some(next)
}

/// The workspace or package a workspace selector names, from the root at `dir`: a
/// literal directory that has a `package.json`, or the one package whose name is
/// the value among the workspaces the root declares. `None` when the guard cannot
/// tell which package is meant.
fn resolve_workspace(dir: &Path, value: &str) -> Option<PathBuf> {
    if let Some(path) = literal_dir(dir, value).filter(|path| path.join("package.json").is_file()) {
        return Some(path);
    }
    let mut matches: Vec<PathBuf> = Vec::new();
    let mut candidates = vec![dir.to_path_buf()];
    for pattern in workspace_patterns(dir)? {
        candidates.extend(pattern_dirs(dir, &pattern)?);
    }
    for candidate in candidates {
        if package_name(&candidate).as_deref() == Some(value) {
            matches.push(candidate);
        }
    }
    (matches.len() == 1).then(|| matches.swap_remove(0))
}

/// The workspace patterns the root declares: `workspaces` in its `package.json`,
/// and `packages` in a `pnpm-workspace.yaml`. `None` when a file cannot be read.
fn workspace_patterns(dir: &Path) -> Option<Vec<String>> {
    let mut patterns = Vec::new();
    let manifest = dir.join("package.json");
    if manifest.is_file() {
        let value: serde_json::Value =
            serde_json::from_slice(&read_scanned(&manifest).ok()?).ok()?;
        if let Some(workspaces) = value.get("workspaces") {
            let list: Vec<serde_json::Value> = match workspaces {
                serde_json::Value::Array(list) => list.clone(),
                serde_json::Value::Object(object) => object
                    .get("packages")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                _ => return None,
            };
            for entry in list {
                patterns.push(entry.as_str()?.to_owned());
            }
        }
    }
    let pnpm = dir.join("pnpm-workspace.yaml");
    if pnpm.is_file() {
        patterns.extend(pnpm_packages(&std::fs::read_to_string(&pnpm).ok()?)?);
    }
    Some(patterns)
}

/// The `packages` list of a `pnpm-workspace.yaml`, read as block-style items. `None`
/// for any other layout.
fn pnpm_packages(text: &str) -> Option<Vec<String>> {
    let mut patterns = Vec::new();
    let mut in_packages = false;
    for line in text.lines() {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if !line.starts_with(char::is_whitespace) {
            if line.starts_with("packages") {
                if line.trim_end() != "packages:" {
                    return None;
                }
                in_packages = true;
            } else {
                in_packages = false;
            }
            continue;
        }
        if in_packages {
            let item = line.trim().strip_prefix("- ")?;
            patterns.push(item.trim().trim_matches(['"', '\'']).to_owned());
        }
    }
    Some(patterns)
}

/// The package directories one workspace pattern names. Only a literal directory or
/// `dir/*` is read; any other glob is `None`.
fn pattern_dirs(dir: &Path, pattern: &str) -> Option<Vec<PathBuf>> {
    let pattern = pattern.strip_prefix("./").unwrap_or(pattern);
    if let Some(prefix) = pattern.strip_suffix("/*") {
        if prefix.contains(['*', '?', '[', '{', '!']) {
            return None;
        }
        let base = literal_dir(dir, prefix)?;
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&base).ok()? {
            let path = entry.ok()?.path();
            if path.join("package.json").is_file() {
                found.push(path);
            }
        }
        return Some(found);
    }
    if pattern.contains(['*', '?', '[', '{', '!']) {
        return None;
    }
    Some(vec![literal_dir(dir, pattern)?])
}

/// The `name` of the package at `path`, when its `package.json` names one.
fn package_name(path: &Path) -> Option<String> {
    let bytes = read_scanned(&path.join("package.json")).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value.get("name")?.as_str().map(str::to_owned)
}

/// The words of a command or a script, split on whitespace and shell punctuation.
/// `:` stays inside a word, because effigy task names such as `test:unit` contain it.
fn command_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|character: char| {
        character.is_whitespace() || ";&|()<>\"'`${}[],=".contains(character)
    })
    .filter(|word| !word.is_empty())
}

/// The text of a file the guard has not read yet. `Ok(None)` for anything that is
/// not an unread file. `Err` when the file cannot be read, or when the decision
/// has read its file budget, so the command stays local.
fn take_file(path: &Path, walk: &mut Walk) -> Result<Option<String>, Unresolved> {
    if !path.is_file() || walk.files.contains(path) {
        return Ok(None);
    }
    if walk.files.len() >= SCAN_FILES {
        return Err(Unresolved);
    }
    walk.files.insert(path.to_path_buf());
    let bytes = read_scanned(path).map_err(|_| Unresolved)?;
    Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
}

fn read_scanned(path: &Path) -> std::io::Result<Vec<u8>> {
    if std::fs::metadata(path)?.len() > SCRIPT_SCAN_LIMIT {
        return Err(std::io::Error::other("too large to scan"));
    }
    std::fs::read(path)
}

/// The `package.json` scripts a package-manager invocation runs, from `cwd`.
///
/// A `run` names one script. Without `run`, the words are taken as script names
/// too, since yarn runs scripts by bare name and bun and npm may. Each named script
/// comes with the `pre` and `post` scripts npm runs around it. An invocation other
/// than `run` also runs the lifecycle scripts the package defines, which covers
/// `npm install`, `npm publish` and `npm test`. `bun test` is followed only as far
/// as the package defines a `test` script, so the tool's own commands do not
/// count as Oxide.
fn package_scripts(cwd: &Path, following: &[&str]) -> Result<Vec<Invocation>, Unresolved> {
    let words: Vec<&str> = following
        .iter()
        .copied()
        .filter(|word| !word.starts_with('-'))
        .collect();
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let manifest = cwd.join("package.json");
    if !manifest.is_file() {
        return Ok(Vec::new());
    }
    let bytes = read_scanned(&manifest).map_err(|_| Unresolved)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| Unresolved)?;
    let Some(scripts) = value.get("scripts").and_then(serde_json::Value::as_object) else {
        return Ok(Vec::new());
    };
    // A flag with a value leaves the value among the words, so the script is the
    // word after `run` wherever it appears. Without `run`, every word may name a
    // script, which over-follows rather than mistaking a flag value for the script.
    let mut names: Vec<&str> = Vec::new();
    match words
        .iter()
        .position(|word| *word == "run" || *word == "run-script")
    {
        Some(index) => names.extend(words.get(index + 1).copied()),
        None => {
            names.extend(words.iter().copied());
            names.extend(LIFECYCLE.iter().copied());
        }
    }
    let mut invoked = Vec::new();
    for name in names {
        for key in [format!("pre{name}"), name.to_owned(), format!("post{name}")] {
            if let Some(body) = scripts.get(&key).and_then(serde_json::Value::as_str) {
                invoked.push((cwd.to_path_buf(), format!("script {key}"), body.to_owned()));
            }
        }
    }
    Ok(invoked)
}

/// The recipe a make or just invocation runs. Its prerequisites run first, so
/// each is included as an invocation of the same tool.
fn recipe(cwd: &Path, runner: &str, following: &[&str]) -> Result<Vec<Invocation>, Unresolved> {
    let Some(target) = following.first() else {
        return Err(Unresolved);
    };
    if target.starts_with('-') {
        return Err(Unresolved);
    }
    let names: &[&str] = if runner == "make" {
        &["GNUmakefile", "Makefile", "makefile"]
    } else {
        &["justfile", "Justfile"]
    };
    let Some(path) = names
        .iter()
        .map(|name| cwd.join(name))
        .find(|path| path.is_file())
    else {
        return Ok(Vec::new());
    };
    let text = std::fs::read_to_string(&path).map_err(|_| Unresolved)?;
    Ok(recipe_text(&text, runner, target)
        .map(|body| (cwd.to_path_buf(), format!("recipe {runner} {target}"), body))
        .into_iter()
        .collect())
}

/// The recipe lines of `target` in a Makefile or justfile, preceded by a line for
/// each prerequisite. `None` when the manifest does not define the target.
fn recipe_text(manifest: &str, runner: &str, target: &str) -> Option<String> {
    let mut found = false;
    let mut body = String::new();
    for line in manifest.lines() {
        let indented = line.starts_with(char::is_whitespace);
        if found && indented && !line.trim().is_empty() {
            body.push_str(line.trim());
            body.push('\n');
            continue;
        }
        if indented || line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        if found {
            break;
        }
        if line.contains(":=") {
            continue;
        }
        let Some((head, prerequisites)) = line.split_once(':') else {
            continue;
        };
        if head.split_whitespace().next() != Some(target) {
            continue;
        }
        found = true;
        for prerequisite in prerequisites
            .split_whitespace()
            .filter(|word| *word != "|" && !word.starts_with('#'))
        {
            body.push_str(&format!("{runner} {prerequisite}\n"));
        }
    }
    found.then_some(body)
}

/// The text an effigy task invocation runs, from the manifest that defines it.
/// A task the manifests do not define keeps the command local.
fn effigy_task(cwd: &Path, following: &[&str]) -> Result<Vec<Invocation>, Unresolved> {
    let Some(name) = following.first() else {
        return Err(Unresolved);
    };
    if name.starts_with('-') {
        return Err(Unresolved);
    }
    let Some(manifest) = cwd
        .ancestors()
        .map(|dir| dir.join("effigy.toml"))
        .find(|path| path.is_file())
    else {
        return Err(Unresolved);
    };
    let tasks = effigy_tasks(&manifest)?;
    let Some(task) = tasks.get(*name) else {
        return Err(Unresolved);
    };
    let mut text = String::new();
    task_text(task, &mut text);
    let dir = manifest.parent().unwrap_or(cwd).to_path_buf();
    Ok(vec![(dir, format!("effigy {name}"), text)])
}

/// The tasks an effigy manifest defines, including those its includes define.
/// Includes sit under `[manifest]` and resolve against the file that declares
/// them. A missing include defines nothing, so a task it would have held is
/// unresolved.
fn effigy_tasks(manifest: &Path) -> Result<BTreeMap<String, toml::Value>, Unresolved> {
    let mut tasks = BTreeMap::new();
    let mut pending = vec![manifest.to_path_buf()];
    let mut seen = HashSet::new();
    while let Some(path) = pending.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) if path != manifest => continue,
            Err(_) => return Err(Unresolved),
        };
        let table: toml::Table = text.parse().map_err(|_| Unresolved)?;
        let base = path.parent().unwrap_or(Path::new("."));
        if let Some(toml::Value::Array(includes)) = table
            .get("manifest")
            .and_then(|section| section.get("include"))
        {
            pending.extend(
                includes
                    .iter()
                    .filter_map(toml::Value::as_str)
                    .map(|include| base.join(include)),
            );
        }
        if let Some(toml::Value::Table(entries)) = table.get("tasks") {
            for (name, value) in entries {
                tasks.entry(name.clone()).or_insert_with(|| value.clone());
            }
        }
    }
    Ok(tasks)
}

/// The text an effigy task runs: its strings, and an `effigy` line for each task
/// it references.
fn task_text(value: &toml::Value, out: &mut String) {
    match value {
        toml::Value::String(text) => {
            out.push_str(text);
            out.push('\n');
        }
        toml::Value::Table(table) => {
            if let Some(toml::Value::String(task)) = table.get("task") {
                out.push_str("effigy ");
                out.push_str(task);
                out.push('\n');
            }
            for value in table.values() {
                task_text(value, out);
            }
        }
        toml::Value::Array(values) => {
            for value in values {
                task_text(value, out);
            }
        }
        _ => {}
    }
}

fn pending_stop(label: &str) -> Option<StopState> {
    super::pending_stop(label)
}

fn stopped_exit((code, workload): StopState) -> PlainExit {
    PlainExit {
        code,
        workload,
        stopped: true,
        stdout: Vec::new(),
        stderr: Vec::new(),
    }
}

/// The checkout's needs, computed before Barge chooses a machine. A machine must
/// be able to take the working directory and any submodule checkout.
#[derive(Debug, PartialEq, Eq)]
struct Requirements {
    cwd: Option<String>,
    submodules: Option<SubmoduleMode>,
}

/// The checkout's requirements from its read-only Git state. Its error is the
/// reason a remote machine cannot receive the checkout.
fn preflight(checkout: &Path, cwd: &Path) -> Result<Requirements, String> {
    let origin = git(checkout, &["remote", "get-url", "origin"])
        .ok()
        .filter(|url| !url.trim().is_empty());
    if origin.is_none()
        || git(
            checkout,
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        )
        .is_err()
    {
        return Err("the checkout has no `origin` or HEAD to reproduce".to_owned());
    }
    let closure = workspace_artifact_source::authorized_source(checkout)
        .map_err(|error| error.to_string())?;
    if let Some(problem) = submodule_problem(checkout)? {
        return Err(problem);
    }
    Ok(Requirements {
        cwd: relative_cwd(checkout, cwd).map_err(|error| error.to_string())?,
        submodules: (!closure.submodules.is_empty()).then_some(SubmoduleMode::Checkout),
    })
}

/// Put the checkout's requirements on the placement request.
fn require(request: &mut RunRequest, requirements: &Requirements) -> Result<(), RunnerError> {
    request
        .set_cwd(requirements.cwd.as_deref())
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    request.submodules = requirements.submodules;
    Ok(())
}

fn place_and_run(
    barge: &Barge,
    label: &str,
    candidate: &Candidate,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    let checkout = effigy_core::worktree_scope::checkout_root(command.cwd);
    let owner = barge_leases::resolve_container_owner(barge, &checkout, command.cwd)?;
    let mut request = placement_request_for(candidate, command, owner)?;
    let wait = barge_leases::lease_wait_budget_for(None)?;
    // A checkout that cannot be shipped, or a selection the guard could not read, is
    // placed on this host only, so Barge never chooses a remote machine for it.
    let note = match (preflight(&checkout, command.cwd), candidate.unresolved) {
        (Ok(requirements), None) => {
            require(&mut request, &requirements)?;
            None
        }
        (Ok(requirements), Some(reason)) => {
            require(&mut request, &requirements)?;
            Some(reason.to_owned())
        }
        (Err(reason), _) => Some(reason),
    };
    if note.is_some() {
        request.fallback = Fallback::LocalOnly;
    }
    let resolution =
        barge_machine::run_resolve(barge, &request, Some(wait), &mut |_| {}).map_err(|error| {
            RunnerError::task_invocation(format!("Barge task placement failed: {error}"))
        })?;
    match (resolution, note) {
        (Resolution::Remote { lease, .. }, None) => {
            dispatch_remote(barge, label, lease, request, wait, command)
        }
        // A local-only placement cannot be remote. A lease that arrives anyway is returned.
        (Resolution::Remote { lease, .. }, Some(reason)) => {
            let id = lease.id().to_owned();
            drop(lease);
            barge.machine_return(&id).map_err(|error| {
                RunnerError::task_invocation(format!(
                    "cannot return machine lease `{id}` after a refused placement: {error}"
                ))
            })?;
            Err(refusal(
                command.command,
                Some(&reason),
                "a remote placement was not allowed",
            ))
        }
        (other, note) => host_run(barge, placement_of(other), command.command, note.as_deref()),
    }
}

/// The request placement judges: platform, needs, budget and the command. The
/// source, environment and patch are added only once a remote machine is chosen,
/// so a local placement never reads the Git state.
fn placement_request(
    platform: &str,
    command: &PlainCommand<'_>,
    owner: barge::run::RunOwner,
) -> Result<RunRequest, RunnerError> {
    let requirement = PlatformRequirement::parse(platform).map_err(|error| {
        RunnerError::task_invocation(format!("invalid task platform `{platform}`: {error}"))
    })?;
    let mut request = RunRequest {
        platform: PlatformConstraint::Local,
        needs: Capabilities::default(),
        source: empty_source(),
        version: RunVersion::V2,
        prepare: None,
        command: vec!["sh".to_owned(), "-c".to_owned(), command.command.to_owned()],
        cwd: None,
        command_offline: false,
        env: BTreeMap::new(),
        budget: budget(command.timeout_ms),
        fallback: Fallback::LocalAllowed,
        container_project: None,
        owner,
        outputs: Vec::new(),
        outputs_max_bytes: None,
        secrets: Vec::new(),
        submodules: None,
    };
    request.set_platform(requirement);
    Ok(request)
}

/// The placement request for a candidate. A selection the guard could not read is
/// placed local-only, so Barge can only keep the command on this host.
fn placement_request_for(
    candidate: &Candidate,
    command: &PlainCommand<'_>,
    owner: barge::run::RunOwner,
) -> Result<RunRequest, RunnerError> {
    let mut request = placement_request(&candidate.platform, command, owner)?;
    if candidate.unresolved.is_some() {
        request.fallback = Fallback::LocalOnly;
    }
    Ok(request)
}

fn empty_source() -> RunSource {
    RunSource {
        repo: String::new(),
        base: String::new(),
        tree: String::new(),
        bundle: None,
        archive: None,
        patch: None,
    }
}

/// The tighter of the command's timeout and the scope's remaining time.
fn budget(timeout_ms: Option<u64>) -> Duration {
    timeout_ms
        .map(Duration::from_millis)
        .into_iter()
        .chain(super::spawn_env::remaining())
        .min()
        .unwrap_or(DEFAULT_BUDGET)
}

/// Run the command on the machine Barge chose. A checkout that cannot be read
/// into a source takes the host rule.
fn dispatch_remote(
    barge: &Barge,
    label: &str,
    lease: MachineLease,
    mut request: RunRequest,
    wait: Duration,
    command: &PlainCommand<'_>,
) -> Result<Option<PlainExit>, RunnerError> {
    let transport = BargeTransport { barge };
    // The guard returns the lease on every path out, including the failures
    // below that happen before the machine is asked to run anything.
    let mut held = LeaseGuard::hold(&transport, lease);
    let checkout = effigy_core::worktree_scope::checkout_root(command.cwd);
    let source = match remote_build::git_source(&checkout) {
        Ok(Some(source)) => source,
        Ok(None) => {
            return fall_back(
                barge,
                &mut held,
                request,
                wait,
                command,
                "the checkout has no `origin` or HEAD to reproduce",
            )
        }
        Err(error) => {
            return fall_back(barge, &mut held, request, wait, command, &error.to_string())
        }
    };
    // Scratch holds the patch until the run has finished.
    let _scratch = request_source(&mut request, &source, &checkout, command)?;
    let launch = launch(
        &held,
        &mut || pending_stop(label),
        &request,
        command.capture,
    );
    release(&mut held, command.command)?;
    finish(launch, command.command).map(Some)
}

/// Return the remote lease and apply the host rule to a local-only placement.
fn fall_back(
    barge: &Barge,
    held: &mut LeaseGuard<'_, BargeTransport<'_>>,
    mut request: RunRequest,
    wait: Duration,
    command: &PlainCommand<'_>,
    reason: &str,
) -> Result<Option<PlainExit>, RunnerError> {
    release(held, command.command)?;
    request.fallback = Fallback::LocalOnly;
    let resolution =
        barge_machine::run_resolve(barge, &request, Some(wait), &mut |_| {}).map_err(|error| {
            RunnerError::task_invocation(format!("Barge host placement failed: {error}"))
        })?;
    host_run(
        barge,
        placement_of(resolution),
        command.command,
        Some(reason),
    )
}

/// The placement's host rule. Only a native match runs here. A container match
/// is refused, and its lease is returned. Any other placement is refused with
/// Barge's reason.
fn placement_of(resolution: Resolution) -> Placement {
    match resolution {
        Resolution::LocalNative { .. } | Resolution::LocalDisplay { .. } => Placement::Host,
        Resolution::LocalContainer { lease, .. } => Placement::Container {
            lease_id: lease.id().to_owned(),
        },
        Resolution::Denied { why, .. } => Placement::Refused {
            why: why.to_string(),
        },
        _ => Placement::Refused {
            why: "Barge did not place the command on this host or a remote target".to_owned(),
        },
    }
}

/// Run the command here when the placement is a native host match. Otherwise
/// return any container lease and refuse with the reason.
fn host_run(
    barge: &Barge,
    placement: Placement,
    command: &str,
    note: Option<&str>,
) -> Result<Option<PlainExit>, RunnerError> {
    let Some(error) = host_refusal(&placement, command, note) else {
        return Ok(None);
    };
    if let Placement::Container { lease_id } = &placement {
        barge.container_return(lease_id).map_err(|error| {
            RunnerError::task_invocation(format!(
                "cannot return container lease `{lease_id}` after a task placement: {error}"
            ))
        })?;
    }
    Err(error)
}

/// The refusal for a placement that does not run on this host, or `None` when
/// this host natively satisfies it.
fn host_refusal(placement: &Placement, command: &str, note: Option<&str>) -> Option<RunnerError> {
    let detail = match placement {
        Placement::Host => return None,
        Placement::Container { .. } => {
            "its only match is a container placement, which this dispatcher does not run".to_owned()
        }
        Placement::Refused { why } => why.clone(),
    };
    Some(refusal(command, note, &detail))
}

fn refusal(command: &str, note: Option<&str>, detail: &str) -> RunnerError {
    let note = note.map(|note| format!("{note}; ")).unwrap_or_default();
    RunnerError::task_invocation(format!(
        "`{command}` cannot run on this host or a Barge target: {note}{detail}"
    ))
}

fn release(
    held: &mut LeaseGuard<'_, BargeTransport<'_>>,
    command: &str,
) -> Result<(), RunnerError> {
    held.release().map_err(|error| {
        RunnerError::task_invocation(format!(
            "the Barge machine lease was not returned after `{command}`: {error}"
        ))
    })
}

/// The first submodule the machine would not receive as it is here: not checked
/// out, at a commit the superproject does not record, in conflict, or with
/// uncommitted changes.
fn submodule_problem(checkout: &Path) -> Result<Option<String>, String> {
    let status = git(checkout, &["submodule", "status", "--recursive"])?;
    for line in status.lines() {
        let Some(marker) = line.chars().next() else {
            continue;
        };
        let path = line[marker.len_utf8()..]
            .split_whitespace()
            .nth(1)
            .unwrap_or_default();
        let problem = match marker {
            ' ' => {
                let dirty = git(&checkout.join(path), &["status", "--porcelain"])?;
                (!dirty.trim().is_empty())
                    .then(|| format!("submodule `{path}` has uncommitted changes"))
            }
            '-' => Some(format!("submodule `{path}` is not checked out")),
            '+' => Some(format!(
                "submodule `{path}` is checked out at a commit the superproject does not record"
            )),
            'U' => Some(format!("submodule `{path}` has a merge conflict")),
            _ => None,
        };
        if problem.is_some() {
            return Ok(problem);
        }
    }
    Ok(None)
}

/// Stdout of a Git command that succeeds.
fn git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let output = effigy_core::git_exec::git_capture(Some(cwd), &[], args)
        .map_err(|error| format!("cannot run git for a remote task: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Fill the request with the checkout's source, explicit environment and, for a
/// dirty tree, the patch that completes it.
fn request_source(
    request: &mut RunRequest,
    source: &GitSource,
    checkout: &Path,
    command: &PlainCommand<'_>,
) -> Result<Option<tempfile::TempDir>, RunnerError> {
    request.source = RunSource {
        repo: source.repo.clone(),
        base: source.base.clone(),
        tree: source.tree.clone(),
        bundle: None,
        archive: None,
        patch: None,
    };
    request.env = remote_env(command)?;
    if !source.dirty {
        return Ok(None);
    }
    let scratch = tempfile::Builder::new()
        .prefix("effigy-remote-task-")
        .tempdir_in(crate::runner::scratch::current_dir().unwrap_or_else(std::env::temp_dir))
        .map_err(|error| {
            RunnerError::task_invocation(format!("cannot create remote task scratch: {error}"))
        })?;
    let patch = scratch.path().join("source.patch");
    remote_build::write_patch(checkout, source, &patch)?;
    request.source.patch = Some(patch);
    Ok(Some(scratch))
}

/// The checkout-relative working directory, `None` at the checkout root.
fn relative_cwd(checkout: &Path, cwd: &Path) -> Result<Option<String>, RunnerError> {
    let relative = cwd.strip_prefix(checkout).map_err(|_| {
        RunnerError::task_invocation(format!(
            "working directory `{}` is outside the checkout `{}`",
            cwd.display(),
            checkout.display()
        ))
    })?;
    let parts = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    Ok((!parts.is_empty()).then(|| parts.join("/")))
}

/// The remote command's environment: the scope's explicit entries and the
/// command's own, never this host's ambient environment. Oxide's selector never
/// leaves this host.
fn remote_env(command: &PlainCommand<'_>) -> Result<BTreeMap<String, String>, RunnerError> {
    let mut env = BTreeMap::new();
    let scoped = super::spawn_env::entries()
        .into_iter()
        .chain(command.env.iter().cloned());
    for (key, value) in scoped {
        if key == OXIDE_PLATFORM
            || crate::runner::secret_session::is_session_access_key(OsStr::new(&key))
        {
            continue;
        }
        match value {
            EnvOverride::Plain(value) => {
                env.insert(key, value);
            }
            EnvOverride::Remove => {
                env.remove(&key);
            }
            EnvOverride::Secret(_) => {
                return Err(RunnerError::task_invocation(format!(
                    "secret `{key}` cannot be sent to a remote task yet"
                )));
            }
        }
    }
    Ok(env)
}

/// The outcome of asking the machine to run: the stop that prevented the run, or
/// the run itself with any stop observed while it was in flight.
enum Launch {
    Stopped(StopState),
    // Boxed: a run's result and captured output are far larger than a stop.
    Ran(Box<Ran>),
}

/// A run the machine carried out: its result, the output the caller captured, and
/// any stop observed while it was in flight.
struct Ran {
    result: Result<RunResult, String>,
    collected: Collected,
    stop: Option<StopState>,
}

/// Ask the machine to run, while the caller watches for a stop. The stop is
/// probed on this thread, which owns the run state. A stop before launch sends
/// nothing. A stop during the run sets the flag Barge checks, and the run settles
/// as cancelled.
fn launch<T: RemoteTransport + Sync>(
    held: &LeaseGuard<'_, T>,
    probe: &mut dyn FnMut() -> Option<StopState>,
    request: &RunRequest,
    capture: bool,
) -> Launch
where
    T::Lease: Sync,
{
    if let Some(stop) = probe() {
        return Launch::Stopped(stop);
    }
    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let mut collected = Collected::new(capture);
            let result = held.run(request, &cancel, &mut |event| collected.event(event));
            (result, collected)
        });
        let mut stop = None;
        while !worker.is_finished() {
            if stop.is_none() {
                stop = probe();
                if stop.is_some() {
                    cancel.store(true, Ordering::SeqCst);
                }
            }
            std::thread::sleep(POLL);
        }
        let (result, collected) = worker
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        Launch::Ran(Box::new(Ran {
            result,
            collected,
            stop,
        }))
    })
}

/// The caller's exit for a launch: the stop that prevented the run, a run that a
/// stop cancelled and settles as that stop, or the machine's own outcome.
fn finish(launch: Launch, command: &str) -> Result<PlainExit, RunnerError> {
    match launch {
        Launch::Stopped(stop) => Ok(stopped_exit(stop)),
        Launch::Ran(run) => {
            let Ran {
                result,
                collected,
                stop,
            } = *run;
            match result {
                Err(error) => Err(RunnerError::task_invocation(format!(
                    "`{command}` has no confirmed outcome on the remote machine: {error}"
                ))),
                Ok(result) => match (&result.outcome, stop) {
                    (RunOutcome::Cancelled, Some((code, workload))) => Ok(PlainExit {
                        code,
                        workload,
                        stopped: true,
                        stdout: collected.stdout,
                        stderr: collected.stderr,
                    }),
                    _ => collected.settle(&result),
                },
            }
        }
    }
}

/// One remote run's streams, relayed or kept for the caller.
struct Collected {
    capture: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Collected {
    fn new(capture: bool) -> Self {
        Self {
            capture,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    fn event(&mut self, event: RunEvent) {
        let RunEvent::Output { stream, data } = event else {
            return;
        };
        if self.capture {
            match stream {
                RunOutputStream::Stdout => self.stdout.extend_from_slice(&data),
                RunOutputStream::Stderr => self.stderr.extend_from_slice(&data),
                _ => {}
            }
        } else {
            // Output the caller does not keep goes straight to the operator. A
            // closed terminal never changes the run's outcome.
            let _ = match stream {
                RunOutputStream::Stdout => std::io::stdout().write_all(&data),
                RunOutputStream::Stderr => std::io::stderr().write_all(&data),
                _ => Ok(()),
            };
        }
    }

    fn settle(self, result: &RunResult) -> Result<PlainExit, RunnerError> {
        let (code, workload, stopped) = exit_of(&result.outcome, &result.machine)?;
        Ok(PlainExit {
            workload,
            code,
            stopped,
            stdout: self.stdout,
            stderr: self.stderr,
        })
    }
}

/// The exit status, workload outcome and stop fact of a remote run. Only an
/// infrastructure or unknown outcome is an error: the command's own failure is
/// its exit status.
fn exit_of(
    outcome: &RunOutcome,
    machine: &str,
) -> Result<(i32, WorkloadOutcome, bool), RunnerError> {
    match outcome {
        RunOutcome::Exited { code } => Ok((*code, workload(Some(*code), None), false)),
        RunOutcome::Signalled { signal } => {
            Ok((128 + signal, workload(None, Some(*signal)), false))
        }
        RunOutcome::Cancelled => Ok((
            1,
            WorkloadOutcome::Cancelled {
                cause: StopCause::Requested,
                signal: None,
            },
            true,
        )),
        RunOutcome::BudgetExpired => Ok((
            TIMED_OUT_CODE,
            WorkloadOutcome::TimedOut {
                phase: "remote task".to_owned(),
            },
            false,
        )),
        RunOutcome::Infrastructure { stage, reason } => Err(RunnerError::task_invocation(format!(
            "remote task on `{machine}` failed at {}: {reason}",
            remote_build::stage_label(*stage)
        ))),
        _ => Err(RunnerError::task_invocation(format!(
            "remote task on `{machine}` returned an outcome this Effigy does not know"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use barge::run::{
        LogRef, Platform, RemoteLiveState, RemoteStateProbe, RunOwner, RunPreview, RunStage,
    };
    use barge_machine::{FetchedOutput, OutputSelector};

    use super::*;

    fn command<'a>(command: &'a str, cwd: &'a Path) -> PlainCommand<'a> {
        PlainCommand {
            command,
            cwd,
            env: Vec::new(),
            capture: true,
            timeout_ms: None,
        }
    }

    fn linux() -> Option<Option<String>> {
        Some(Some("linux-x86_64".to_owned()))
    }

    fn git_fixture(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "protocol.file.allow=always",
                "-c",
                "user.name=effigy-test",
                "-c",
                "user.email=effigy-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(dir)
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} in {}", dir.display());
    }

    /// A plain checkout with an origin, so the Git source is named.
    fn plain_checkout(root: &Path) -> PathBuf {
        let app = root.join("app");
        std::fs::create_dir_all(&app).expect("app");
        git_fixture(&app, &["init", "-q"]);
        std::fs::write(app.join("README"), "app\n").expect("app file");
        git_fixture(&app, &["add", "."]);
        git_fixture(&app, &["commit", "-q", "-m", "app"]);
        git_fixture(
            &app,
            &["remote", "add", "origin", "https://example.invalid/app.git"],
        );
        app
    }

    /// A checkout that tracks `vendor/lib` as a clean, checked-out submodule.
    fn checkout_with_submodule(root: &Path) -> PathBuf {
        let lib = root.join("lib");
        std::fs::create_dir_all(&lib).expect("lib");
        git_fixture(&lib, &["init", "-q"]);
        std::fs::write(lib.join("README"), "lib\n").expect("lib file");
        git_fixture(&lib, &["add", "."]);
        git_fixture(&lib, &["commit", "-q", "-m", "lib"]);

        let app = plain_checkout(root);
        git_fixture(
            &app,
            &[
                "submodule",
                "add",
                "-q",
                lib.to_str().expect("utf-8 path"),
                "vendor/lib",
            ],
        );
        git_fixture(&app, &["commit", "-q", "-m", "add submodule"]);
        app
    }

    #[test]
    fn remote_task_scope_selects_only_non_local_commands_off_the_oxide_contract() {
        let cwd = Path::new("/nonexistent-checkout");
        assert_eq!(
            remote_candidate(linux(), "bun run test", cwd).map(|candidate| candidate.platform),
            Some("linux-x86_64".to_owned())
        );
        assert_eq!(remote_candidate(linux(), "oxide test", cwd), None);
        assert_eq!(
            remote_candidate(linux(), "cd web && oxide check", cwd),
            None
        );
        assert_eq!(
            remote_candidate(linux(), "printf '%s' ${OXIDE_PLATFORM-unset}", cwd),
            None
        );
        assert_eq!(remote_candidate(Some(None), "bun run test", cwd), None);
        assert_eq!(remote_candidate(None, "bun run test", cwd), None);
        assert_eq!(
            remote_candidate(Some(Some("local".to_owned())), "bun run test", cwd),
            None
        );
    }

    #[test]
    fn remote_task_oxide_guard_covers_wrappers_and_the_repository_selectors() {
        let cwd = Path::new("/nonexistent-checkout");
        assert!(uses_oxide_contract("oxide test", cwd));
        assert!(uses_oxide_contract(
            "bun run build && /usr/local/bin/oxide build",
            cwd
        ));
        assert!(uses_oxide_contract("(oxide run -- x)", cwd));
        assert!(uses_oxide_contract("echo $OXIDE_PLATFORM", cwd));
        // The repository's own wrappers: `oxide` only inside a script path.
        assert!(uses_oxide_contract(
            "sh scripts/focused-executable.sh sh scripts/oxide-selector.sh nextest run",
            cwd
        ));
        assert!(uses_oxide_contract(
            "sh scripts/oxide-selector.sh clippy -p effigy-changelog",
            cwd
        ));
        // Conservative by design: any word containing `oxide` stays local.
        assert!(uses_oxide_contract("bun run oxide-lint", cwd));
        assert!(!uses_oxide_contract("bun run test", cwd));
    }

    #[test]
    fn remote_task_oxide_guard_follows_a_named_script_into_the_checkout() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::create_dir_all(dir.path().join("scripts")).expect("scripts");
        std::fs::write(
            dir.path().join("scripts/build.sh"),
            "#!/bin/sh\nexec oxide build\n",
        )
        .expect("script");
        std::fs::write(
            dir.path().join("scripts/plain.sh"),
            "#!/bin/sh\nbun run test\n",
        )
        .expect("plain script");
        assert!(uses_oxide_contract("sh scripts/build.sh", dir.path()));
        assert!(!uses_oxide_contract("sh scripts/plain.sh", dir.path()));
    }

    #[test]
    fn remote_task_oxide_guard_follows_a_script_that_calls_another_script() {
        let dir = tempfile::tempdir().expect("checkout");
        let scripts = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts).expect("scripts");
        std::fs::write(scripts.join("build.sh"), "sh scripts/inner.sh\n").expect("outer");
        std::fs::write(scripts.join("inner.sh"), "exec oxide build\n").expect("inner");
        assert!(uses_oxide_contract("sh scripts/build.sh", dir.path()));

        std::fs::write(scripts.join("inner.sh"), "exec bun run build\n").expect("plain");
        assert!(!uses_oxide_contract("sh scripts/build.sh", dir.path()));
    }

    #[test]
    fn remote_task_oxide_guard_follows_package_scripts_for_package_manager_commands() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"oxide build"}}"#,
        )
        .expect("manifest");
        assert!(uses_oxide_contract("bun run build", dir.path()));
        assert!(uses_oxide_contract("npm run build", dir.path()));

        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"bun build src/index.ts"}}"#,
        )
        .expect("manifest");
        assert!(!uses_oxide_contract("bun run build", dir.path()));
    }

    #[test]
    fn remote_task_oxide_guard_follows_npm_pre_and_post_hooks_and_lifecycle_scripts() {
        let dir = tempfile::tempdir().expect("checkout");
        let manifest = dir.path().join("package.json");
        std::fs::write(
            &manifest,
            r#"{"scripts":{"build":"echo build","prebuild":"oxide check"}}"#,
        )
        .expect("manifest");
        assert!(
            uses_oxide_contract("npm run build", dir.path()),
            "npm runs prebuild before build, so an Oxide prebuild keeps the command local"
        );

        std::fs::write(
            &manifest,
            r#"{"scripts":{"build":"echo build","postbuild":"oxide check"}}"#,
        )
        .expect("manifest");
        assert!(
            uses_oxide_contract("npm run build", dir.path()),
            "npm runs postbuild after build"
        );

        std::fs::write(
            &manifest,
            r#"{"scripts":{"build":"echo build","postinstall":"oxide check"}}"#,
        )
        .expect("manifest");
        assert!(
            uses_oxide_contract("npm install", dir.path()),
            "npm install runs the package's own postinstall"
        );
        assert!(
            !uses_oxide_contract("npm run build", dir.path()),
            "a lifecycle script that a run does not reach stays out of its decision"
        );

        std::fs::write(&manifest, r#"{"scripts":{"build":"echo build"}}"#).expect("manifest");
        assert!(!uses_oxide_contract("npm run build", dir.path()));

        std::fs::write(&manifest, r#"{"scripts":{"build":"oxide build"}}"#).expect("manifest");
        assert!(
            uses_oxide_contract("npm --cache cache run build", dir.path()),
            "a flag's value is not taken for the script name"
        );
    }

    #[test]
    fn remote_task_oxide_guard_follows_a_plain_directory_change_into_a_nested_package() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::create_dir_all(dir.path().join("web")).expect("web");
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"echo root"}}"#,
        )
        .expect("root manifest");
        std::fs::write(
            dir.path().join("web/package.json"),
            r#"{"scripts":{"build":"oxide build","test":"bun test"}}"#,
        )
        .expect("web manifest");
        let root = dir.path();
        assert_eq!(
            reach("cd web && npm run build", root),
            Reach::Oxide,
            "the nested package's Oxide build is reached after cd"
        );
        assert_eq!(
            reach("cd web && bun test", root),
            Reach::Clean,
            "a non-Oxide nested package stays eligible for remote placement"
        );
        assert_eq!(reach("pushd web && bun test", root), Reach::Clean);
        assert_eq!(reach("cd web; bun test", root), Reach::Clean);
        assert_eq!(
            reach("npm run build && cd web && bun test", root),
            Reach::Clean,
            "the root build runs before the directory change, so it is read in the root"
        );
    }

    #[test]
    fn remote_task_oxide_guard_keeps_an_unresolved_directory_selection_out_of_clean() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::create_dir_all(dir.path().join("web")).expect("web");
        std::fs::write(
            dir.path().join("web/package.json"),
            r#"{"scripts":{"test":"bun test"}}"#,
        )
        .expect("web manifest");
        let root = dir.path();
        for command in [
            "cd missing && bun test",
            "cd ../elsewhere && bun test",
            "cd $HOME && bun test",
            "cd $web && bun test",
            "cd web && popd && bun test",
            "(cd web && bun test)",
            "cd web | cat",
            "cd web && cd ..",
        ] {
            assert_eq!(
                reach(command, root),
                Reach::Selection,
                "`{command}` selects a directory the guard cannot read"
            );
        }
    }

    #[test]
    fn remote_task_oxide_guard_follows_workspace_selections_it_can_read() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"workspaces":["packages/*"],"scripts":{"build":"echo root"}}"#,
        )
        .expect("root manifest");
        for (name, body) in [
            (
                "web",
                r#"{"name":"web","scripts":{"build":"oxide build","test":"bun test"}}"#,
            ),
            ("api", r#"{"name":"api","scripts":{"test":"bun test"}}"#),
        ] {
            let package = dir.path().join("packages").join(name);
            std::fs::create_dir_all(&package).expect("package");
            std::fs::write(package.join("package.json"), body).expect("manifest");
        }
        let root = dir.path();
        assert_eq!(reach("npm -w web run build", root), Reach::Oxide);
        assert_eq!(reach("npm --workspace api run test", root), Reach::Clean);
        assert_eq!(reach("yarn workspace api test", root), Reach::Clean);
        assert_eq!(reach("yarn workspace web build", root), Reach::Oxide);
        assert_eq!(reach("pnpm --filter web test", root), Reach::Clean);
        assert_eq!(
            reach("pnpm --filter ./packages/api test", root),
            Reach::Clean
        );
        assert_eq!(
            reach("npm -w missing run build", root),
            Reach::Selection,
            "a workspace no package declares is a selection the guard cannot read"
        );
        assert_eq!(reach("npm --workspaces run test", root), Reach::Selection);
        assert_eq!(
            reach("npm run build", root),
            Reach::Clean,
            "without a selection the root is read as before"
        );
    }

    #[test]
    fn remote_task_oxide_guard_reads_pnpm_workspace_packages() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::write(
            dir.path().join("pnpm-workspace.yaml"),
            "packages:\n  - \"apps/*\"\n",
        )
        .expect("workspace");
        let web = dir.path().join("apps/web");
        std::fs::create_dir_all(&web).expect("web");
        std::fs::write(
            web.join("package.json"),
            r#"{"name":"web","scripts":{"build":"oxide build","test":"bun test"}}"#,
        )
        .expect("manifest");
        let root = dir.path();
        assert_eq!(reach("pnpm --filter web test", root), Reach::Clean);
        assert_eq!(reach("pnpm --filter web build", root), Reach::Oxide);
        assert_eq!(reach("pnpm --filter nobody test", root), Reach::Selection);
    }

    #[test]
    fn remote_task_placement_sends_a_non_oxide_nested_package_to_a_remote_target() {
        let checkout = tempfile::tempdir().expect("checkout");
        std::fs::create_dir_all(checkout.path().join("web")).expect("web");
        std::fs::write(
            checkout.path().join("package.json"),
            r#"{"workspaces":["web"]}"#,
        )
        .expect("root manifest");
        std::fs::write(
            checkout.path().join("web/package.json"),
            r#"{"name":"web","scripts":{"test":"bun test"}}"#,
        )
        .expect("web manifest");
        let account = tempfile::tempdir().expect("account");
        let barge = barge_with_targets(account.path(), &["old"]);
        let probe = TargetCapabilities::new(&[("old", &[])]);
        for text in ["cd web && bun test", "pnpm --filter web test"] {
            let spec = command(text, checkout.path());
            let candidate = remote_candidate(
                Some(Some("linux-x86_64".to_owned())),
                spec.command,
                spec.cwd,
            )
            .expect("a non-Oxide nested package may leave the host");
            assert_eq!(candidate.unresolved, None, "`{text}` is fully resolved");
            let request = placement_request_for(
                &candidate,
                &spec,
                RunOwner::Checkout(PathBuf::from("/repo")),
            )
            .expect("request");
            assert_eq!(
                chosen_machine(&barge, &request, &probe).as_deref(),
                Some("old"),
                "`{text}` is placed on the remote target that matches its platform"
            );
        }
    }

    #[test]
    fn remote_task_placement_keeps_an_oxide_nested_package_on_this_host() {
        let checkout = tempfile::tempdir().expect("checkout");
        std::fs::create_dir_all(checkout.path().join("web")).expect("web");
        std::fs::write(
            checkout.path().join("package.json"),
            r#"{"workspaces":["web"]}"#,
        )
        .expect("root manifest");
        std::fs::write(
            checkout.path().join("web/package.json"),
            r#"{"name":"web","scripts":{"build":"oxide build"}}"#,
        )
        .expect("web manifest");
        let spec = command("cd web && npm run build", checkout.path());
        assert_eq!(
            remote_candidate(
                Some(Some("linux-x86_64".to_owned())),
                spec.command,
                spec.cwd
            ),
            None,
            "an Oxide nested package is never a remote candidate during the transition"
        );
    }

    #[test]
    fn remote_task_placement_never_sends_an_unresolved_selection_to_a_remote_target() {
        let checkout = tempfile::tempdir().expect("checkout");
        std::fs::write(
            checkout.path().join("package.json"),
            r#"{"scripts":{"test":"bun test"}}"#,
        )
        .expect("root manifest");
        let account = tempfile::tempdir().expect("account");
        let barge = barge_with_targets(account.path(), &["old"]);
        let probe = TargetCapabilities::new(&[("old", &[])]);
        let spec = command("npm -w missing run test", checkout.path());
        let candidate = remote_candidate(
            Some(Some("linux-x86_64".to_owned())),
            spec.command,
            spec.cwd,
        )
        .expect("an unresolved selection is still a candidate");
        assert_eq!(candidate.unresolved, Some(UNRESOLVED_SELECTION));

        let allowed = placement_request(
            "linux-x86_64",
            &spec,
            RunOwner::Checkout(PathBuf::from("/repo")),
        )
        .expect("request");
        assert_eq!(
            chosen_machine(&barge, &allowed, &probe).as_deref(),
            Some("old"),
            "without the local-only fallback the remote target would win"
        );
        let local = placement_request_for(
            &candidate,
            &spec,
            RunOwner::Checkout(PathBuf::from("/repo")),
        )
        .expect("request");
        assert_eq!(
            chosen_machine(&barge, &local, &probe),
            None,
            "a local-only placement is never sent to a remote target"
        );
    }

    #[test]
    fn remote_task_oxide_guard_ends_a_script_that_runs_itself() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"npm test"}}"#,
        )
        .expect("manifest");
        assert!(
            !uses_oxide_contract("npm test", dir.path()),
            "a script that runs itself ends without counting as Oxide"
        );
        assert!(!uses_oxide_contract("bun run test", dir.path()));
    }

    #[test]
    fn remote_task_oxide_guard_reaches_a_package_script_through_a_shell_script() {
        let dir = tempfile::tempdir().expect("checkout");
        let scripts = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts).expect("scripts");
        std::fs::write(scripts.join("build.sh"), "#!/bin/sh\nbun run build\n").expect("script");
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"oxide build"}}"#,
        )
        .expect("manifest");
        assert!(
            uses_oxide_contract("sh scripts/build.sh", dir.path()),
            "the shell script's bun invocation reaches the Oxide package script"
        );
    }

    #[test]
    fn remote_task_an_unrelated_oxide_task_does_not_taint_a_bun_test() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"bun test"}}"#,
        )
        .expect("manifest");
        std::fs::create_dir_all(dir.path().join("config")).expect("config");
        std::fs::write(
            dir.path().join("config/tasks.toml"),
            "[tasks]\n\"check:oxide\" = { run = \"sh scripts/oxide-selector.sh check\" }\n",
        )
        .expect("tasks");
        assert!(
            !uses_oxide_contract("bun run test", dir.path()),
            "a Bun test that does not reach the Oxide task stays eligible"
        );
    }

    #[test]
    fn remote_task_oxide_guard_follows_make_and_just_recipes() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::write(
            dir.path().join("Makefile"),
            "ci: build\n\ttest\nbuild:\n\toxide build\ntest:\n\tbun test\n",
        )
        .expect("makefile");
        assert!(uses_oxide_contract("make ci", dir.path()));
        assert!(
            !uses_oxide_contract("make test", dir.path()),
            "the test recipe does not reach Oxide"
        );

        std::fs::write(dir.path().join("justfile"), "check:\n    oxide check\n").expect("justfile");
        assert!(uses_oxide_contract("just check", dir.path()));
    }

    #[test]
    fn remote_task_oxide_guard_follows_effigy_tasks_and_their_references() {
        let dir = tempfile::tempdir().expect("checkout");
        std::fs::create_dir_all(dir.path().join("config")).expect("config");
        std::fs::write(
            dir.path().join("effigy.toml"),
            "[manifest]\ninclude = [\"config/tasks.toml\"]\n",
        )
        .expect("manifest");
        std::fs::write(
            dir.path().join("config/tasks.toml"),
            concat!(
                "[tasks]\n",
                "\"check:oxide\" = { run = \"sh scripts/oxide-selector.sh check\" }\n",
                "\"test:unit\" = { run = \"bun test\" }\n",
                "wrapper = { task = \"check:oxide\" }\n",
            ),
        )
        .expect("tasks");
        assert!(uses_oxide_contract("effigy check:oxide", dir.path()));
        assert!(uses_oxide_contract("effigy wrapper", dir.path()));
        assert!(!uses_oxide_contract("effigy test:unit", dir.path()));
        assert!(
            uses_oxide_contract("effigy not-defined", dir.path()),
            "a task the manifests do not define stays local"
        );
    }

    #[test]
    fn remote_task_oxide_guard_stays_local_past_its_bounds() {
        let dir = tempfile::tempdir().expect("checkout");
        let scripts = dir.path().join("scripts");
        std::fs::create_dir_all(&scripts).expect("scripts");
        // A chain deeper than the scan depth: the guard cannot follow it, so it
        // keeps the command on this host.
        for index in 1..=5 {
            std::fs::write(
                scripts.join(format!("s{index}.sh")),
                format!("sh scripts/s{}.sh\n", index + 1),
            )
            .expect("chain");
        }
        assert!(uses_oxide_contract("sh scripts/s1.sh", dir.path()));

        // A large script is not read, so it counts as Oxide-capable.
        let big = vec![b'#'; SCRIPT_SCAN_LIMIT as usize + 1];
        std::fs::write(dir.path().join("big.sh"), big).expect("large script");
        assert!(uses_oxide_contract("sh big.sh", dir.path()));
    }

    #[test]
    fn remote_task_request_is_v2_with_cwd_and_explicit_env_only() {
        let root = Path::new("/repo");
        let app = root.join("web/app");
        let mut spec = command("bun run test", &app);
        spec.env = vec![
            ("CI".to_owned(), EnvOverride::Plain("1".to_owned())),
            ("GONE".to_owned(), EnvOverride::Remove),
        ];
        let owner = RunOwner::Checkout(root.to_path_buf());
        let mut request = placement_request("linux-x86_64+display", &spec, owner).expect("request");
        assert_eq!(request.version, RunVersion::V2);
        assert_eq!(
            request.command,
            vec!["sh", "-c", "bun run test"],
            "the rendered command runs through sh"
        );
        assert!(request.needs.display);
        assert_eq!(request.fallback, Fallback::LocalAllowed);
        assert_eq!(
            request.submodules, None,
            "no submodule policy until a checkout needs one"
        );

        let source = GitSource {
            repo: "git@example.com:org/repo.git".to_owned(),
            base: "a".repeat(40),
            tree: "b".repeat(40),
            dirty: false,
        };
        request.source = RunSource {
            repo: source.repo.clone(),
            base: source.base.clone(),
            tree: source.tree.clone(),
            bundle: None,
            archive: None,
            patch: None,
        };
        require(
            &mut request,
            &Requirements {
                cwd: relative_cwd(root, &app).expect("cwd"),
                submodules: None,
            },
        )
        .expect("requirements");
        request.env = remote_env(&spec).expect("env");
        assert_eq!(request.cwd.as_deref(), Some("web/app"));
        assert_eq!(request.env.get("CI").map(String::as_str), Some("1"));
        assert!(!request.env.contains_key("GONE"));
        assert!(request.source.patch.is_none());
    }

    #[test]
    fn remote_task_cwd_stays_inside_the_checkout() {
        let root = Path::new("/repo");
        assert_eq!(relative_cwd(root, root).expect("root"), None);
        assert_eq!(
            relative_cwd(root, &root.join("a/b")).expect("nested"),
            Some("a/b".to_owned())
        );
        assert!(relative_cwd(root, Path::new("/elsewhere")).is_err());
    }

    #[test]
    fn remote_task_a_container_match_is_not_a_host_match() {
        let command = "bun run test";
        assert!(host_refusal(&Placement::Host, command, None).is_none());

        let container = host_refusal(
            &Placement::Container {
                lease_id: "lease-1".to_owned(),
            },
            command,
            None,
        )
        .expect("a container-only match is refused");
        assert!(
            container.to_string().contains("container placement"),
            "{container}"
        );

        let refused = host_refusal(
            &Placement::Refused {
                why: "no target matches".to_owned(),
            },
            command,
            Some("the checkout cannot be sent"),
        )
        .expect("a refused placement is refused");
        let text = refused.to_string();
        assert!(text.contains("no target matches"), "{text}");
        assert!(text.contains("the checkout cannot be sent"), "{text}");
    }

    #[test]
    fn remote_task_preflight_names_a_plain_checkout_and_its_cwd() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = plain_checkout(dir.path());
        std::fs::create_dir_all(app.join("web/app")).expect("nested");
        assert_eq!(
            preflight(&app, &app).expect("ships"),
            Requirements {
                cwd: None,
                submodules: None
            }
        );
        assert_eq!(
            preflight(&app, &app.join("web/app")).expect("ships"),
            Requirements {
                cwd: Some("web/app".to_owned()),
                submodules: None
            }
        );
    }

    #[test]
    fn remote_task_preflight_refuses_a_checkout_without_origin() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = dir.path().join("app");
        std::fs::create_dir_all(&app).expect("app");
        git_fixture(&app, &["init", "-q"]);
        std::fs::write(app.join("README"), "app\n").expect("file");
        git_fixture(&app, &["add", "."]);
        git_fixture(&app, &["commit", "-q", "-m", "app"]);
        let refused = preflight(&app, &app).expect_err("no origin");
        assert!(refused.contains("no `origin`"), "{refused}");
    }

    #[test]
    fn remote_task_preflight_ships_a_clean_submodule_with_checkout_mode() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = checkout_with_submodule(dir.path());
        let requirements = preflight(&app, &app).expect("a clean submodule ships");
        assert_eq!(requirements.submodules, Some(SubmoduleMode::Checkout));
    }

    #[test]
    fn remote_task_preflight_refuses_a_dirty_submodule() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = checkout_with_submodule(dir.path());
        std::fs::write(app.join("vendor/lib/README"), "changed\n").expect("edit submodule");
        let refused = preflight(&app, &app).expect_err("a dirty submodule is unshippable");
        assert!(refused.contains("uncommitted changes"), "{refused}");
    }

    #[test]
    fn remote_task_preflight_refuses_an_uninitialized_submodule() {
        let dir = tempfile::tempdir().expect("fixtures");
        let app = checkout_with_submodule(dir.path());
        git_fixture(
            &app,
            &["submodule", "deinit", "-q", "-f", "--", "vendor/lib"],
        );
        let refused = preflight(&app, &app).expect_err("an uninitialized submodule is unshippable");
        assert!(refused.contains("not checked out"), "{refused}");
    }

    /// A Barge account whose remote targets all run linux-x86_64, in the order named.
    fn barge_with_targets(root: &Path, machines: &[&str]) -> Barge {
        let state = root.join("state");
        std::fs::create_dir_all(&state).expect("state");
        let remotes: Vec<serde_json::Value> = machines
            .iter()
            .map(|machine| {
                serde_json::json!({"machine": machine, "platform": "linux-x86_64", "max": 1})
            })
            .collect();
        std::fs::write(
            state.join("run-targets.json"),
            serde_json::json!({ "remote": remotes }).to_string(),
        )
        .expect("targets");
        Barge::open_with(
            state,
            barge::os::platform(),
            Arc::new(barge::SystemClock::new()),
        )
        .expect("account")
    }

    /// Reports each machine's run capabilities, as its daemon would.
    struct TargetCapabilities(BTreeMap<String, Vec<String>>);

    impl TargetCapabilities {
        fn new(machines: &[(&str, &[&str])]) -> Self {
            Self(
                machines
                    .iter()
                    .map(|(machine, capabilities)| {
                        (
                            (*machine).to_owned(),
                            capabilities.iter().map(|cap| (*cap).to_owned()).collect(),
                        )
                    })
                    .collect(),
            )
        }
    }

    impl RemoteStateProbe for TargetCapabilities {
        fn probe(&self, machine: &str) -> RemoteLiveState {
            RemoteLiveState::Awake {
                load: None,
                labels: Vec::new(),
                run_capabilities: self.0.get(machine).cloned().unwrap_or_default(),
            }
        }
    }

    /// The machine Barge would choose for `request`, or `None` when no remote wins.
    fn chosen_machine(
        barge: &Barge,
        request: &RunRequest,
        probe: &TargetCapabilities,
    ) -> Option<String> {
        match barge
            .run_preview_with_probe(request, probe)
            .expect("preview")
        {
            RunPreview::Remote { machine, .. } => Some(machine),
            _ => None,
        }
    }

    #[test]
    fn remote_task_placement_chooses_only_a_target_that_can_take_the_checkout() {
        let dir = tempfile::tempdir().expect("account");
        // `old` is listed first, so it wins any tie that the requirements do not break.
        let barge = barge_with_targets(dir.path(), &["old", "new"]);
        let probe = TargetCapabilities::new(&[("old", &[]), ("new", &["cwd", "submodules"])]);
        let spec = command("bun run test", Path::new("/repo"));
        let owner = || RunOwner::Checkout(PathBuf::from("/repo"));
        let cwd_needs = Requirements {
            cwd: Some("web/app".to_owned()),
            submodules: None,
        };
        let submodule_needs = Requirements {
            cwd: None,
            submodules: Some(SubmoduleMode::Checkout),
        };

        let mut plain = placement_request("linux-x86_64", &spec, owner()).expect("request");
        require(
            &mut plain,
            &Requirements {
                cwd: None,
                submodules: None,
            },
        )
        .expect("no needs");
        assert_eq!(
            chosen_machine(&barge, &plain, &probe).as_deref(),
            Some("old"),
            "without a need, the first target wins: the choice the requirements must change"
        );

        let mut in_subdirectory =
            placement_request("linux-x86_64", &spec, owner()).expect("request");
        require(&mut in_subdirectory, &cwd_needs).expect("cwd need");
        assert_eq!(
            chosen_machine(&barge, &in_subdirectory, &probe).as_deref(),
            Some("new"),
            "a working directory skips the target that cannot take it"
        );

        let mut with_submodules =
            placement_request("linux-x86_64", &spec, owner()).expect("request");
        require(&mut with_submodules, &submodule_needs).expect("submodule need");
        assert_eq!(
            chosen_machine(&barge, &with_submodules, &probe).as_deref(),
            Some("new"),
            "a submodule checkout skips the target that cannot take it"
        );
    }

    #[test]
    fn remote_task_placement_refuses_when_no_target_can_take_the_checkout() {
        let dir = tempfile::tempdir().expect("account");
        let barge = barge_with_targets(dir.path(), &["old"]);
        let probe = TargetCapabilities::new(&[("old", &[])]);
        let spec = command("bun run test", Path::new("/repo"));
        let mut request = placement_request(
            "linux-x86_64",
            &spec,
            RunOwner::Checkout(PathBuf::from("/repo")),
        )
        .expect("request");
        require(
            &mut request,
            &Requirements {
                cwd: Some("web/app".to_owned()),
                submodules: Some(SubmoduleMode::Checkout),
            },
        )
        .expect("needs");
        assert_eq!(
            chosen_machine(&barge, &request, &probe),
            None,
            "a target that lacks the needs is never chosen"
        );
    }

    /// A transport whose run lives until it is cancelled, as Barge's own does.
    struct Fake {
        runs: AtomicUsize,
        saw_cancel: AtomicBool,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                runs: AtomicUsize::new(0),
                saw_cancel: AtomicBool::new(false),
            }
        }
    }

    fn run_result(outcome: RunOutcome) -> RunResult {
        RunResult {
            machine: "bazzite".into(),
            platform: Platform {
                os: "linux".into(),
                arch: "x86_64".into(),
            },
            repo: "https://example.invalid/effigy.git".into(),
            base: "a".repeat(40),
            patch_digest: None,
            tree: "b".repeat(40),
            toolchain: None,
            command: Vec::new(),
            cwd: None,
            started_ms: 1,
            finished_ms: 2,
            waking_ms: None,
            outcome,
            failed_stage: None,
            log: LogRef {
                digest: "sha256:log".into(),
                location: "/v1/runs/logs/run-1".into(),
            },
            area: None,
            outputs: Vec::new(),
            source_mode: None,
            image: None,
            mode: None,
            labels: Vec::new(),
        }
    }

    impl RemoteTransport for Fake {
        type Lease = ();

        fn lease_id(&self, _lease: &()) -> String {
            "fake".to_owned()
        }

        fn run(
            &self,
            _lease: &(),
            _request: &RunRequest,
            cancel: &AtomicBool,
            _events: &mut dyn FnMut(RunEvent),
        ) -> Result<RunResult, String> {
            self.runs.fetch_add(1, Ordering::SeqCst);
            let started = std::time::Instant::now();
            while !cancel.load(Ordering::SeqCst) {
                if started.elapsed() > Duration::from_secs(10) {
                    return Err("the run was never cancelled".to_owned());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            self.saw_cancel.store(true, Ordering::SeqCst);
            Ok(run_result(RunOutcome::Cancelled))
        }

        fn fetch(
            &self,
            _log: &LogRef,
            _output: OutputSelector<'_>,
            _dest: &Path,
        ) -> Result<FetchedOutput, String> {
            Err("unused by these tests".to_owned())
        }

        fn return_lease(&self, _lease: &()) -> Result<(), String> {
            Ok(())
        }
    }

    fn fake_request() -> RunRequest {
        let spec = command("bun run test", Path::new("/repo"));
        placement_request(
            "linux-x86_64",
            &spec,
            RunOwner::Checkout(PathBuf::from("/repo")),
        )
        .expect("request")
    }

    fn cancelled(code: i32) -> StopState {
        (
            code,
            WorkloadOutcome::Cancelled {
                cause: StopCause::Requested,
                signal: None,
            },
        )
    }

    #[test]
    fn remote_task_exit_status_propagates_from_the_machine() {
        let machine = "bazzite";
        let exited = exit_of(&RunOutcome::Exited { code: 0 }, machine).expect("exit");
        assert_eq!(
            (exited.0, exited.1, exited.2),
            (0, WorkloadOutcome::Succeeded, false)
        );

        let failed = exit_of(&RunOutcome::Exited { code: 3 }, machine).expect("failure");
        assert_eq!(
            (failed.0, failed.1),
            (3, WorkloadOutcome::Failed { code: 3 })
        );

        let signalled = exit_of(&RunOutcome::Signalled { signal: 9 }, machine).expect("signal");
        assert_eq!(signalled.0, 137);

        let timed_out = exit_of(&RunOutcome::BudgetExpired, machine).expect("budget");
        assert_eq!(timed_out.0, TIMED_OUT_CODE);
        assert!(matches!(timed_out.1, WorkloadOutcome::TimedOut { .. }));

        let stopped = exit_of(&RunOutcome::Cancelled, machine).expect("cancelled");
        assert!(stopped.2, "a stop the run recorded is a stopped workload");

        assert!(exit_of(
            &RunOutcome::Infrastructure {
                stage: RunStage::Syncing,
                reason: "no route".to_owned(),
            },
            machine,
        )
        .is_err());
    }

    #[test]
    fn remote_task_stop_before_launch_sends_nothing_to_the_machine() {
        let fake = Fake::new();
        let held = LeaseGuard::hold(&fake, ());
        let launch = launch(&held, &mut || Some(cancelled(1)), &fake_request(), true);
        let exit = finish(launch, "bun run test").expect("stopped exit");
        assert!(exit.stopped);
        assert_eq!(exit.workload, cancelled(1).1);
        assert_eq!(fake.runs.load(Ordering::SeqCst), 0, "no run was sent");
    }

    #[test]
    fn remote_task_stop_during_the_run_cancels_the_machine_and_settles_as_stopped() {
        let fake = Fake::new();
        let held = LeaseGuard::hold(&fake, ());
        // Quiet before launch, then a stop observed while the run is in flight.
        let probes = Cell::new(0);
        let mut probe = || {
            probes.set(probes.get() + 1);
            (probes.get() >= 2).then(|| cancelled(1))
        };
        let launch = launch(&held, &mut probe, &fake_request(), true);
        let exit = finish(launch, "bun run test").expect("cancelled exit");
        assert!(
            fake.saw_cancel.load(Ordering::SeqCst),
            "Barge observed the cancellation"
        );
        assert!(exit.stopped);
        assert_eq!(exit.workload, cancelled(1).1);
        assert_eq!(exit.code, 1);
        assert_eq!(fake.runs.load(Ordering::SeqCst), 1);
    }
}
