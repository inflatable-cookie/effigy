//! Fail-fast JavaScript dependency drift before managed host processes start.
//!
//! A stale install used to surface only as the child's own runtime failure:
//! the supervisor started every process, the front end answered `500`, and
//! only then did the start abort. The preflight compares the installed copy of
//! each *declared* dependency against the checkout's own lock resolution and
//! refuses the drift here instead, naming the repository's dependency
//! preparation.
//!
//! The check is driven by the manifest's declared `[package_manager].js` and a
//! lockfile this build can read. It is never a universal `node_modules` rule: a
//! checkout with no declaration, a lock format this build cannot read, a
//! package symlinked outside the checkout, and a dependency with no installed
//! copy are left alone. Only a comparable installed copy that disagrees with
//! the lock is proof of drift.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use effigy_containers::EffectiveContainerPolicy;
use effigy_manifest::{ManifestJsPackageManager, TaskManifest};

use super::configuration::resolve_host_process_cwd;
use crate::runner::error::RunnerError;

const MANIFEST_FILE: &str = "effigy.toml";

/// Dependency sections a declared install must satisfy. Optional dependencies
/// stay out: their absence is a valid platform outcome, so requiring them would
/// invent a refusal the lock never asked for.
const DECLARED_SECTIONS: [&str; 3] = ["dependencies", "devDependencies", "peerDependencies"];

/// Reported drift entries per refusal. The full count stays in the message.
const DRIFT_REPORT_LIMIT: usize = 5;

/// A reader that turns one manager's lock into the resolutions it records.
type LockReader = fn(&Path) -> Option<LockResolutions>;

/// Resolved versions from one lockfile, as visible to an importing package.
///
/// `plain` holds the hoisted resolution by dependency name. `scoped` holds a
/// per-importer resolution by `<importer>/<dependency>` (Bun's workspace
/// entries; npm records none here). A `None` version marks an entry that
/// exists but resolves to something other than a plain registry version
/// (`workspace:`, `link:`, `file:`, a git or registry URL): present, so it
/// shadows the plain entry, but carrying no comparable version.
/// `workspace_names` maps a workspace's lock-relative path to its package
/// name (Bun only).
#[derive(Default)]
struct LockResolutions {
    plain: BTreeMap<String, Option<String>>,
    scoped: BTreeMap<String, Option<String>>,
    workspace_names: BTreeMap<String, String>,
}

/// What a lock resolves one dependency to, for one importing package.
enum Resolution<'a> {
    /// A plain registry version to compare the install against.
    Version(&'a str),
    /// The lock resolves this dependency for this importer, but not to a
    /// plain version; there is nothing comparable.
    Uncomparable,
    /// The lock records no resolution visible to this importer.
    Absent,
}

impl LockResolutions {
    /// The resolution visible to one of `importers` (the candidate names for
    /// the importing package): an importer's scoped entry if the lock has
    /// one, else the plain hoisted entry.
    fn resolution(&self, importers: &[String], name: &str) -> Resolution<'_> {
        let entry = importers
            .iter()
            .find_map(|importer| self.scoped.get(&format!("{importer}/{name}")))
            .or_else(|| self.plain.get(name));
        match entry {
            None => Resolution::Absent,
            Some(None) => Resolution::Uncomparable,
            Some(Some(version)) => Resolution::Version(version),
        }
    }
}

/// One declared dependency whose installed copy disagrees with the lock.
struct DriftedDependency {
    name: String,
    expected: String,
    observed: String,
}

struct DependencyDrift {
    package_root: PathBuf,
    lock_file: PathBuf,
    entries: Vec<DriftedDependency>,
    total: usize,
}

/// Refuse a managed host process start whose checkout install is stale.
///
/// `checkout_root` is the canonical checkout the policy was loaded for. The
/// refusal happens before any child starts, so a stale front end costs one
/// preflight read instead of a readiness budget.
pub(super) fn validate_dependency_install(
    checkout_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), RunnerError> {
    if policy.host_processes.is_empty() {
        return Ok(());
    }
    // The policy was loaded from this checkout already; a manifest that cannot
    // be re-read here has no declaration to check against, and the loader's own
    // error has already been reported on that path.
    let Ok(manifest) = effigy_manifest::load_task_manifest(&checkout_root.join(MANIFEST_FILE))
    else {
        return Ok(());
    };
    let Some(manager) = manifest
        .package_manager
        .as_ref()
        .and_then(|config| config.js)
    else {
        return Ok(());
    };
    if manager.install_command().is_none() {
        return Ok(());
    }
    let mut package_roots = BTreeSet::new();
    for process in &policy.host_processes {
        let cwd = resolve_host_process_cwd(checkout_root, process)?;
        if let Some(root) = nearest_package_root(&cwd, checkout_root) {
            package_roots.insert(root);
        }
    }
    for root in package_roots {
        let Some(drift) = drifted_install(&root, checkout_root, manager) else {
            continue;
        };
        return Err(drift_refusal(&manifest, manager, &drift));
    }
    Ok(())
}

/// The nearest package root at or above the process working directory, staying
/// inside the checkout. A working directory with no `package.json` below the
/// checkout has no JavaScript install to compare.
fn nearest_package_root(cwd: &Path, checkout_root: &Path) -> Option<PathBuf> {
    let mut directory = Some(cwd);
    while let Some(current) = directory {
        if current.join("package.json").is_file() {
            return Some(current.to_path_buf());
        }
        if current == checkout_root {
            break;
        }
        directory = current.parent();
    }
    None
}

fn drifted_install(
    package_root: &Path,
    checkout_root: &Path,
    manager: ManifestJsPackageManager,
) -> Option<DependencyDrift> {
    let (lock_file, expected) = manager_lock(package_root, checkout_root, manager)?;
    let declared = declared_dependency_names(&package_root.join("package.json"));
    let importers = importer_names(package_root, &lock_file, &expected);
    let mut entries = Vec::new();
    let mut total = 0;
    for name in declared {
        if !is_resolvable_package_name(&name) {
            continue;
        }
        // Compare against the resolution visible to this package: its scoped
        // lock entry when the lock records one for it, else the plain hoisted
        // entry. A dependency the lock does not resolve for this package (a
        // workspace member, a file or git spec) carries no comparable version.
        let Resolution::Version(expected_version) = expected.resolution(&importers, &name) else {
            continue;
        };
        let observed = installed_version(package_root, checkout_root, &name);
        // An absent copy is the doctor's missing-install finding, not drift: a
        // checkout may keep its JavaScript install beside the container that
        // runs it, and this preflight cannot tell that apart from never having
        // installed. Only a copy that exists and disagrees is proof.
        let Some(observed) = observed else {
            continue;
        };
        if observed == expected_version {
            continue;
        }
        total += 1;
        if entries.len() < DRIFT_REPORT_LIMIT {
            entries.push(DriftedDependency {
                name,
                expected: expected_version.to_owned(),
                observed,
            });
        }
    }
    (total > 0).then(|| DependencyDrift {
        package_root: package_root.to_path_buf(),
        lock_file,
        entries,
        total,
    })
}

/// The manager's lock at or above `package_root`, with the resolutions it
/// records. Managers and lock formats this build cannot read return `None`:
/// an unread lock can never prove drift.
fn manager_lock(
    package_root: &Path,
    checkout_root: &Path,
    manager: ManifestJsPackageManager,
) -> Option<(PathBuf, LockResolutions)> {
    let (file_name, parse): (&str, LockReader) = match manager {
        ManifestJsPackageManager::Bun => ("bun.lock", bun_lock_resolutions),
        ManifestJsPackageManager::Npm => ("package-lock.json", npm_lock_resolutions),
        // pnpm's and yarn's resolution formats have no reader here yet, and the
        // binary Bun lock is opaque; both stay unchanged rather than guess.
        ManifestJsPackageManager::Pnpm | ManifestJsPackageManager::Direct => return None,
    };
    let lock_file = nearest_ancestor_file(package_root, checkout_root, file_name)?;
    let resolved = parse(&lock_file)?;
    Some((lock_file, resolved))
}

fn nearest_ancestor_file(
    directory: &Path,
    checkout_root: &Path,
    file_name: &str,
) -> Option<PathBuf> {
    let mut current = Some(directory);
    while let Some(candidate) = current {
        let path = candidate.join(file_name);
        if path.is_file() {
            return Some(path);
        }
        if candidate == checkout_root {
            break;
        }
        current = candidate.parent();
    }
    None
}

/// The names under which a lock may record this package's own resolutions:
/// the lock's workspace name for its path relative to the lock, and the
/// `name` in its `package.json`. Either may be the one the lock's scoped
/// entries use (a manifest renamed since install, or one carrying no name),
/// so both are candidates; empty when neither names it, and the plain
/// hoisted resolution is then the only comparable one.
fn importer_names(
    package_root: &Path,
    lock_file: &Path,
    resolutions: &LockResolutions,
) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(lock_directory) = lock_file.parent() {
        if let Ok(relative) = package_root.strip_prefix(lock_directory) {
            let workspace_path = relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            if let Some(name) = resolutions.workspace_names.get(&workspace_path) {
                names.push(name.clone());
            }
        }
    }
    if let Ok(raw) = fs::read_to_string(package_root.join("package.json")) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(name) = value.get("name").and_then(serde_json::Value::as_str) {
                if is_resolvable_package_name(name) && !names.iter().any(|known| known == name) {
                    names.push(name.to_owned());
                }
            }
        }
    }
    names
}

/// Declared dependency names from one `package.json`.
fn declared_dependency_names(package_json: &Path) -> BTreeSet<String> {
    let Ok(raw) = fs::read_to_string(package_json) else {
        return BTreeSet::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return BTreeSet::new();
    };
    let mut names = BTreeSet::new();
    for section in DECLARED_SECTIONS {
        if let Some(entries) = value.get(section).and_then(serde_json::Value::as_object) {
            names.extend(entries.keys().cloned());
        }
    }
    names
}

/// A dependency name that can only name a directory under `node_modules`.
fn is_resolvable_package_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
}

/// The version of the first installed copy found on the resolution path:
/// this package root's `node_modules`, then each ancestor's inside the
/// checkout, which is how a hoisted workspace install resolves. An entry
/// symlinked to an external directory is a deliberate local link.
fn installed_version(package_root: &Path, checkout_root: &Path, name: &str) -> Option<String> {
    let mut current = Some(package_root);
    while let Some(directory) = current {
        let installed = directory.join("node_modules").join(name);
        if installed.is_dir() {
            if installed.is_symlink()
                && installed
                    .canonicalize()
                    .is_ok_and(|target| !target.starts_with(checkout_root))
            {
                return None;
            }
            let metadata = installed.join("package.json");
            if let Ok(raw) = fs::read_to_string(&metadata) {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) {
                    return value
                        .get("version")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                }
            }
        }
        if directory == checkout_root {
            break;
        }
        current = directory.parent();
    }
    None
}

/// Bun's text lock, resolved versions as visible to each importing package.
///
/// `packages` maps a lock key to `[<name>@<version>, ...]`. The plain key is
/// the dependency name and holds the hoisted resolution other importers see.
/// A non-hoisted resolution is recorded per importer under
/// `<importer>/<dependency>` — for a workspace's direct dependency the
/// importer is the workspace package's name (which may itself be scoped, as
/// may the dependency). The dependency name and version come from the
/// specifier, not the key. An entry that resolves to something other than a
/// plain version (`workspace:`, `link:`, `file:`, a git or registry URL) is
/// recorded as present but uncomparable: it shadows the plain entry for its
/// importer and has no registry version to compare.
fn bun_lock_resolutions(lock_file: &Path) -> Option<LockResolutions> {
    let raw = fs::read_to_string(lock_file).ok()?;
    let value: serde_json::Value =
        serde_json::from_str(&jsonc_without_trailing_commas(&raw)).ok()?;
    let packages = value.get("packages")?.as_object()?;
    let mut resolutions = LockResolutions::default();
    if let Some(workspaces) = value
        .get("workspaces")
        .and_then(serde_json::Value::as_object)
    {
        for (path, workspace) in workspaces {
            if let Some(name) = workspace.get("name").and_then(serde_json::Value::as_str) {
                resolutions
                    .workspace_names
                    .insert(path.clone(), name.to_owned());
            }
        }
    }
    for (key, entry) in packages {
        let Some(spec) = entry
            .as_array()
            .and_then(|fields| fields.first())
            .and_then(|field| field.as_str())
        else {
            continue;
        };
        let Some((name, version)) = split_package_spec(spec) else {
            continue;
        };
        let comparable = !version.is_empty()
            && !version.contains(':')
            && version.starts_with(|ch: char| ch.is_ascii_digit());
        let version = comparable.then(|| version.to_owned());
        if key == name {
            resolutions.plain.insert(name.to_owned(), version);
        } else if let Some(importer) = key.strip_suffix(&format!("/{name}")) {
            if !importer.is_empty() {
                resolutions
                    .scoped
                    .insert(format!("{importer}/{name}"), version);
            }
        }
    }
    Some(resolutions)
}

/// Split a lock specifier's first token into package name and version text:
/// everything after the separator `@` that follows the name, where a scoped
/// name's `@` is the one after its `/`.
fn split_package_spec(spec: &str) -> Option<(&str, &str)> {
    let entry = spec.split_whitespace().next()?;
    let separator = if let Some(scope_end) = entry.find('/') {
        if entry.starts_with('@') {
            scope_end + 1 + entry[scope_end + 1..].find('@')?
        } else {
            entry.find('@')?
        }
    } else {
        entry.find('@')?
    };
    let (name, rest) = entry.split_at(separator);
    let version = rest.strip_prefix('@')?;
    (!name.is_empty() && !version.is_empty()).then_some((name, version))
}

/// npm's `package-lock.json` (lockfile v2/v3), resolved versions by package
/// name for root-level and hoisted entries.
fn npm_lock_resolutions(lock_file: &Path) -> Option<LockResolutions> {
    let raw = fs::read_to_string(lock_file).ok()?;
    let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let packages = value.get("packages")?.as_object()?;
    let mut resolutions = LockResolutions::default();
    for (path, entry) in packages {
        let Some(name) = path.strip_prefix("node_modules/") else {
            continue;
        };
        if name.is_empty() || name.contains("/node_modules/") || !is_resolvable_package_name(name) {
            continue;
        }
        let Some(version) = entry.get("version").and_then(serde_json::Value::as_str) else {
            continue;
        };
        resolutions
            .plain
            .insert(name.to_owned(), Some(version.to_owned()));
    }
    Some(resolutions)
}

/// JSON with the trailing commas Bun's text lock keeps.
fn jsonc_without_trailing_commas(raw: &str) -> String {
    let mut rendered = String::with_capacity(raw.len());
    let mut characters = raw.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(character) = characters.next() {
        if in_string {
            rendered.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        if character == '"' {
            in_string = true;
            rendered.push(character);
            continue;
        }
        if character == ',' {
            let mut lookahead = characters.clone();
            while lookahead.peek().is_some_and(|next| next.is_whitespace()) {
                lookahead.next();
            }
            if matches!(lookahead.peek(), Some('}') | Some(']')) {
                continue;
            }
        }
        rendered.push(character);
    }
    rendered
}

/// The install command that makes this lock authoritative again.
fn frozen_install(manager: ManifestJsPackageManager) -> &'static str {
    match manager {
        ManifestJsPackageManager::Bun => "bun install --frozen-lockfile",
        ManifestJsPackageManager::Npm => "npm ci",
        ManifestJsPackageManager::Pnpm => "pnpm install --frozen-lockfile",
        ManifestJsPackageManager::Direct => "your JavaScript install",
    }
}

fn drift_refusal(
    manifest: &TaskManifest,
    manager: ManifestJsPackageManager,
    drift: &DependencyDrift,
) -> RunnerError {
    let lock_name = drift
        .lock_file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("the lockfile");
    let mut described = Vec::new();
    for entry in &drift.entries {
        described.push(format!(
            "`{}` is installed at {} but `{lock_name}` resolves {}",
            entry.name, entry.observed, entry.expected
        ));
    }
    if drift.total > drift.entries.len() {
        described.push(format!("and {} more", drift.total - drift.entries.len()));
    }
    let detail = format!(
        "JavaScript dependencies for `{}` disagree with `{lock_name}`: {}. Effigy refused to launch this environment's managed host processes because a stale install can fail after launch.",
        drift.package_root.display(),
        described.join("; "),
    );
    let mut remediation = format!("Run `{}`", frozen_install(manager));
    if manifest
        .bootstrap
        .as_ref()
        .is_some_and(|bootstrap| !bootstrap.setup.is_empty())
    {
        remediation.push_str(" or `effigy bootstrap` (this checkout's `[bootstrap].setup`)");
    }
    remediation.push_str(", then rerun the container start.");
    RunnerError::host_dependency_drift(detail, remediation)
}

#[cfg(test)]
mod tests {
    use super::super::configuration::validate_host_process_preflight;
    use super::*;

    fn fixture(
        label: &str,
        package_manager: Option<&str>,
        host_process_cwd: Option<&str>,
    ) -> (effigy_test_support::Fixture, PathBuf) {
        let fixture = effigy_test_support::Fixture::new(label).expect("fixture");
        let root = fixture.path().join("project");
        fs::create_dir_all(root.join(".git")).expect("checkout");
        effigy_test_support::catalog::write_catalog_service(
            &root,
            "stack-app",
            "image: example:test\n",
        )
        .expect("fixture service");
        let package_manager = package_manager
            .map(|manager| format!("[package_manager]\njs = \"{manager}\"\n"))
            .unwrap_or_default();
        let cwd = host_process_cwd
            .map(|cwd| format!("cwd = \"{cwd}\"\n"))
            .unwrap_or_default();
        fs::write(
            root.join("effigy.toml"),
            format!(
                r#"
{package_manager}
[bootstrap]
setup = ["bootstrap:deps"]

[containers]
default = "stack"

[containers.stack]
primary_service = "app"

[containers.stack.services.app]
catalog = "stack-app"

[[containers.stack.host_processes]]
name = "front"
run = "bun run dev"
{cwd}"#
            ),
        )
        .expect("manifest");
        (fixture, root)
    }

    fn policy(root: &Path) -> EffectiveContainerPolicy {
        effigy_containers::load_container_policy(root, Some("stack")).expect("policy")
    }

    fn write_package_json(directory: &Path, name: &str, dependencies: &[(&str, &str)]) {
        fs::create_dir_all(directory).expect("package root");
        let dependencies = dependencies
            .iter()
            .map(|(name, spec)| format!("\"{name}\": \"{spec}\""))
            .collect::<Vec<_>>()
            .join(",");
        // An empty name writes a nameless manifest.
        let manifest = if name.is_empty() {
            format!("{{\"dependencies\":{{{dependencies}}}}}")
        } else {
            format!("{{\"name\":\"{name}\",\"dependencies\":{{{dependencies}}}}}")
        };
        fs::write(directory.join("package.json"), manifest).expect("package.json");
    }

    fn write_installed(root: &Path, name: &str, version: &str) {
        let installed = root.join("node_modules").join(name);
        fs::create_dir_all(&installed).expect("installed package");
        fs::write(
            installed.join("package.json"),
            format!("{{\"name\":\"{name}\",\"version\":\"{version}\"}}"),
        )
        .expect("installed metadata");
    }

    /// Bun's text lock keeps trailing commas: the reader has to accept them.
    fn write_bun_lock(root: &Path, name: &str, version: &str) {
        write_bun_lock_raw(
            root,
            &format!(
                r#"{{
  "lockfileVersion": 1,
  "configVersion": 1,
  "workspaces": {{
    "": {{ "name": "app", "dependencies": {{ "{name}": "{version}" }}, }},
  }},
  "packages": {{
    "{name}": ["{name}@{version}", "", {{}}, "sha512-aaaa"],
  }},
}}"#
            ),
        );
    }

    fn write_bun_lock_raw(root: &Path, contents: &str) {
        fs::write(root.join("bun.lock"), contents).expect("bun lock");
    }

    fn write_npm_lock(root: &Path, name: &str, version: &str) {
        fs::write(
            root.join("package-lock.json"),
            format!(
                r#"{{"name":"app","lockfileVersion":3,"packages":{{"":{{"name":"app"}},"node_modules/{name}":{{"version":"{version}"}}}}}}"#
            ),
        )
        .expect("npm lock");
    }

    /// The failure this preflight exists for: an installed package that the
    /// checkout's own lock resolves elsewhere.
    #[test]
    fn stale_installed_dependency_refuses_to_launch_managed_host_processes() {
        let (_fixture, root) = fixture("drift-stale", Some("bun"), None);
        write_package_json(&root, "app", &[("praxis", "0.7.1")]);
        write_bun_lock(&root, "praxis", "0.7.1");
        write_installed(&root, "praxis", "0.6.0");
        let error = validate_host_process_preflight(&root, &policy(&root))
            .expect_err("a stale install refuses the start");
        let RunnerError::HostDependencyDrift {
            detail,
            remediation,
        } = error
        else {
            panic!("expected a typed dependency drift refusal");
        };
        assert!(detail.contains("praxis"), "{detail}");
        assert!(
            detail.contains("0.6.0") && detail.contains("0.7.1"),
            "{detail}"
        );
        assert!(
            detail.contains("Effigy refused to launch this environment's managed host processes"),
            "{detail}"
        );
        assert!(
            remediation.contains("bun install --frozen-lockfile"),
            "{remediation}"
        );
        assert!(remediation.contains("effigy bootstrap"), "{remediation}");
        assert!(
            remediation.contains("rerun the container start"),
            "{remediation}"
        );
    }

    #[test]
    fn an_install_matching_the_lock_passes() {
        let (_fixture, root) = fixture("drift-clean", Some("bun"), None);
        write_package_json(&root, "app", &[("praxis", "0.7.1")]);
        write_bun_lock(&root, "praxis", "0.7.1");
        write_installed(&root, "praxis", "0.7.1");
        validate_host_process_preflight(&root, &policy(&root)).expect("a matching install");
    }

    /// An install that never ran is the doctor's missing-install finding, not
    /// drift: this preflight only refuses a copy that exists and disagrees.
    #[test]
    fn an_absent_install_is_left_to_the_doctor_finding() {
        let (_fixture, root) = fixture("drift-missing", Some("bun"), None);
        write_package_json(&root, "app", &[("praxis", "0.7.1")]);
        write_bun_lock(&root, "praxis", "0.7.1");
        validate_host_process_preflight(&root, &policy(&root))
            .expect("no installed copy to compare");
    }

    /// The check follows the manifest declaration, never a universal
    /// `node_modules` rule: no `[package_manager].js` means no opinion.
    #[test]
    fn a_checkout_without_a_declared_package_manager_is_not_checked() {
        let (_fixture, root) = fixture("drift-undeclared", None, None);
        write_package_json(&root, "app", &[("praxis", "0.7.1")]);
        write_bun_lock(&root, "praxis", "0.7.1");
        write_installed(&root, "praxis", "0.6.0");
        validate_host_process_preflight(&root, &policy(&root)).expect("no declaration");
    }

    /// A lock this build cannot read proves nothing, so it refuses nothing.
    #[test]
    fn an_unreadable_lock_format_is_not_drift() {
        let (_fixture, root) = fixture("drift-pnpm", Some("pnpm"), None);
        write_package_json(&root, "app", &[("praxis", "0.7.1")]);
        fs::write(
            root.join("pnpm-lock.yaml"),
            "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      praxis:\n        specifier: 0.7.1\n",
        )
        .expect("pnpm lock");
        write_installed(&root, "praxis", "0.6.0");
        validate_host_process_preflight(&root, &policy(&root)).expect("unread lock");
    }

    /// npm's own lock resolution is compared the same way.
    #[test]
    fn npm_lock_resolution_drift_refuses_the_start() {
        let (_fixture, root) = fixture("drift-npm", Some("npm"), None);
        write_package_json(&root, "app", &[("praxis", "0.7.1")]);
        write_npm_lock(&root, "praxis", "0.7.1");
        write_installed(&root, "praxis", "0.6.0");
        let error =
            validate_host_process_preflight(&root, &policy(&root)).expect_err("npm drift refuses");
        let RunnerError::HostDependencyDrift {
            detail,
            remediation,
        } = error
        else {
            panic!("expected a typed dependency drift refusal");
        };
        assert!(detail.contains("package-lock.json"), "{detail}");
        assert!(remediation.contains("npm ci"), "{remediation}");
    }

    #[cfg(unix)]
    #[test]
    fn dependency_drift_accepts_a_package_symlink_to_another_checkout() {
        let (fixture, root) = fixture("drift-linked", Some("bun"), Some("web"));
        let web = root.join("web");
        write_package_json(&web, "web", &[("praxis", "0.7.1")]);
        write_bun_lock(&root, "praxis", "0.7.1");
        write_installed(&root, "praxis", "0.6.0");
        let library = fixture.path().join("library");
        fs::create_dir(&library).expect("external package");
        fs::write(
            library.join("package.json"),
            r#"{"name":"praxis","version":"0.5.0"}"#,
        )
        .expect("external package metadata");
        // A manual link in this workspace takes precedence over the stale
        // hoisted copy. Other workspaces can still resolve that hoisted copy.
        fs::create_dir(web.join("node_modules")).expect("local node_modules");
        std::os::unix::fs::symlink("../../../library", web.join("node_modules/praxis"))
            .expect("external package link");
        validate_host_process_preflight(&root, &policy(&root)).expect("a deliberate link");
    }

    #[cfg(unix)]
    #[test]
    fn dependency_drift_refuses_a_stale_bun_symlink_inside_the_checkout() {
        let (_fixture, root) = fixture("drift-bun-store", Some("bun"), None);
        write_package_json(&root, "app", &[("praxis", "0.7.1")]);
        write_bun_lock(&root, "praxis", "0.7.1");
        let store = root.join("node_modules/.bun/praxis@0.6.0");
        write_installed(&store, "praxis", "0.6.0");
        std::os::unix::fs::symlink(
            ".bun/praxis@0.6.0/node_modules/praxis",
            root.join("node_modules/praxis"),
        )
        .expect("Bun's isolated install link");
        let error = validate_host_process_preflight(&root, &policy(&root))
            .expect_err("a stale package in Bun's store refuses the start");
        let RunnerError::HostDependencyDrift { detail, .. } = error else {
            panic!("expected a typed dependency drift refusal");
        };
        assert!(detail.contains("praxis"), "{detail}");
        assert!(
            detail.contains("0.6.0") && detail.contains("0.7.1"),
            "{detail}"
        );
    }

    /// The package root follows the process working directory, so a nested
    /// front end's install is the one compared.
    #[test]
    fn drift_is_reported_for_the_process_own_package_root() {
        let (_fixture, root) = fixture("drift-nested", Some("bun"), Some("web"));
        write_package_json(&root, "root-app", &[]);
        write_package_json(&root.join("web"), "web-app", &[("praxis", "0.7.1")]);
        write_bun_lock(&root, "praxis", "0.7.1");
        write_installed(&root.join("web"), "praxis", "0.6.0");
        let error = validate_host_process_preflight(&root, &policy(&root))
            .expect_err("the nested install is stale")
            .to_string();
        assert!(error.contains("web"), "{error}");
        assert!(error.contains("0.6.0"), "{error}");
    }

    /// A workspace whose lock resolution differs from the hoisted root copy:
    /// Bun records the workspace-scoped resolution under
    /// `<workspace-package>/<dependency>`, and that entry — not the root
    /// hoist — is what the importing package's install must match.
    fn write_multi_version_svelte_lock(root: &Path) {
        write_package_json(
            root,
            "@acowtancy/market",
            &[("@sveltejs/adapter-static", "^3.0.10")],
        );
        write_package_json(
            &root.join("apps/dairy"),
            "acowtancy-dairy",
            &[("@sveltejs/adapter-static", "^4.0.1")],
        );
        write_bun_lock_raw(
            root,
            r#"{
  "lockfileVersion": 1,
  "configVersion": 1,
  "workspaces": {
    "": { "name": "@acowtancy/market", "dependencies": { "@sveltejs/adapter-static": "^3.0.10" } },
    "apps/dairy": { "name": "acowtancy-dairy", "dependencies": { "@sveltejs/adapter-static": "^4.0.1" }, },
  },
  "packages": {
    "@sveltejs/adapter-static": ["@sveltejs/adapter-static@3.0.11", "", {}, "sha512-aaaa"],
    "acowtancy-dairy/@sveltejs/adapter-static": ["@sveltejs/adapter-static@4.0.1", "", {}, "sha512-bbbb"],
  },
}"#,
        );
    }

    /// A workspace manifest with no `name` still resolves through the name
    /// the lock records for its workspace path.
    #[test]
    fn a_nameless_workspace_manifest_uses_the_locks_workspace_name() {
        let (_fixture, root) = fixture("drift-scoped-nameless", Some("bun"), Some("apps/dairy"));
        write_multi_version_svelte_lock(&root);
        write_package_json(
            &root.join("apps/dairy"),
            "",
            &[("@sveltejs/adapter-static", "^4.0.1")],
        );
        write_installed(
            &root.join("apps/dairy"),
            "@sveltejs/adapter-static",
            "4.0.1",
        );
        validate_host_process_preflight(&root, &policy(&root))
            .expect("the scoped resolution matches the install");
    }

    #[test]
    fn an_install_matching_the_workspace_scoped_resolution_passes() {
        let (_fixture, root) = fixture("drift-scoped-clean", Some("bun"), Some("apps/dairy"));
        write_multi_version_svelte_lock(&root);
        write_installed(
            &root.join("apps/dairy"),
            "@sveltejs/adapter-static",
            "4.0.1",
        );
        validate_host_process_preflight(&root, &policy(&root))
            .expect("the scoped resolution matches the install");
    }

    /// The root hoist installed into a workspace that resolves its own version
    /// is real drift, even though that version exists elsewhere in the lock.
    #[test]
    fn the_root_hoist_installed_in_a_scoped_workspace_refuses() {
        let (_fixture, root) = fixture("drift-scoped-stale", Some("bun"), Some("apps/dairy"));
        write_multi_version_svelte_lock(&root);
        write_installed(
            &root.join("apps/dairy"),
            "@sveltejs/adapter-static",
            "3.0.11",
        );
        let error = validate_host_process_preflight(&root, &policy(&root))
            .expect_err("the hoisted root version is stale for this workspace");
        let RunnerError::HostDependencyDrift { detail, .. } = error else {
            panic!("expected a typed dependency drift refusal");
        };
        assert!(detail.contains("@sveltejs/adapter-static"), "{detail}");
        assert!(
            detail.contains("4.0.1") && detail.contains("3.0.11"),
            "{detail}"
        );
    }

    /// A workspace with no scoped entry for a dependency falls back to the
    /// root resolution, including a copy hoisted at the checkout root.
    #[test]
    fn a_workspace_without_a_scoped_entry_falls_back_to_the_root_resolution() {
        let (_fixture, root) = fixture("drift-root-fallback", Some("bun"), Some("apps/web"));
        write_multi_version_svelte_lock(&root);
        write_package_json(
            &root.join("apps/web"),
            "web-app",
            &[("@sveltejs/adapter-static", "^3.0.10")],
        );
        write_installed(&root, "@sveltejs/adapter-static", "3.0.11");
        validate_host_process_preflight(&root, &policy(&root))
            .expect("the root resolution matches the hoisted install");
    }
}
