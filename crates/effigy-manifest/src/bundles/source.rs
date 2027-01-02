//! Source resolution is local-only. The Prepare owner lives in `prepare`.
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use effigy_core::git_source::sha256_hex;
use effigy_kernel::{
    ctx::{CancelToken, Deadline, EffectClass, Limits, OperationContext, Placement},
    fs::{DirFd, FileName},
    observe::Observed,
    record::{read_record, Record},
};
use serde::{Deserialize, Serialize};

use super::BundleSourceType;
use crate::{ManifestBundleBase, ManifestError};
mod hold;
mod prepare;
mod progress;
pub use hold::{hold_selected_sources, SourceHold};
pub use prepare::{
    bundle_update_notes, prepare_bundle_sources, prepare_missing_bundle_sources,
    sync_bundle_source, SourcePreparation, SourceSettlement,
};
pub use progress::{SourceProgress, SourceProgressEvent};

const LOCK_FILE: &str = "sources.lock.json";
const LOCK_MAX: u64 = 1024 * 1024;

/// Metadata recorded when a floating Git bundle branch tip required an
/// incompatible Effigy version and Effigy automatically selected the newest
/// compatible tag instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceCompatibilityFallback {
    pub selected_tag: String,
    pub skipped_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_revision: Option<String>,
    pub required_effigy: String,
    pub running_effigy: String,
    #[serde(default)]
    pub kind: super::compatibility::CompatibilityMismatchKind,
}

impl SourceCompatibilityFallback {
    pub fn notice(&self, name: &str) -> String {
        match self.kind {
            super::compatibility::CompatibilityMismatchKind::BelowMinimum => format!(
                "{name} selected compatible tag `{}` (skipped `{}` which requires Effigy {}, running {}); upgrade Effigy to unlock the latest bundle release",
                self.selected_tag,
                self.skipped_ref,
                self.required_effigy,
                self.running_effigy,
            ),
            super::compatibility::CompatibilityMismatchKind::AboveMaximum => format!(
                "{name} selected compatible tag `{}` (skipped `{}` which only supports Effigy {}, running {}); wait for a bundle release supporting this Effigy version or use a compatible Effigy release",
                self.selected_tag,
                self.skipped_ref,
                self.required_effigy,
                self.running_effigy,
            ),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ResolvedBundleSource {
    pub source_type: BundleSourceType,
    pub local_path: PathBuf,
    pub source_path: PathBuf,
    pub version_hint: Option<String>,
    pub stale: bool,
    pub fallback: Option<SourceCompatibilityFallback>,
    pub git_provenance: Option<super::BundleGitProvenance>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BundleSyncReport {
    pub source_type: BundleSourceType,
    pub source_path: PathBuf,
    pub local_path: Option<PathBuf>,
    pub version_hint: Option<String>,
    pub changed: bool,
    pub applicable: bool,
    pub sources: BTreeMap<String, BundleSourceInspectReport>,
    /// One line per source this Prepare selected new bytes for, also printed on
    /// stderr and carried into a JSON envelope's `notes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// A refresh this Prepare could not complete. The pin it kept is still
    /// selected, so the caller carries on (contract 020 §Failure).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BundleSourceInspectReport {
    pub source_type: BundleSourceType,
    pub source_path: PathBuf,
    pub local_path: PathBuf,
    pub version_hint: Option<String>,
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<SourceCompatibilityFallback>,
}

#[derive(Debug)]
pub(super) enum BundleSelection {
    Path {
        path: PathBuf,
    },
    Git {
        url: String,
        reference: Option<String>,
        rev: Option<String>,
    },
    Oci {
        url: String,
    },
}

impl BundleSelection {
    fn from_spec(manifest: &Path, spec: &ManifestBundleBase) -> Result<Self, ManifestError> {
        match spec {
            ManifestBundleBase::Path { dir } if !dir.trim().is_empty() => {
                let path = Path::new(dir.trim());
                Ok(Self::Path {
                    path: if path.is_absolute() {
                        path.into()
                    } else {
                        parent(manifest).join(path)
                    },
                })
            }
            ManifestBundleBase::Git { url, r#ref, rev } if !url.trim().is_empty() => {
                let reference = r#ref
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned);
                let rev = rev
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned);
                if reference.is_some() && rev.is_some() {
                    return Err(error(
                        manifest,
                        "git bundle source cannot declare both `ref` and `rev`",
                    ));
                }
                Ok(Self::Git {
                    url: url.trim().into(),
                    reference,
                    rev,
                })
            }
            ManifestBundleBase::Oci { url } if !url.trim().is_empty() => Ok(Self::Oci {
                url: url.trim().into(),
            }),
            _ => Err(error(
                manifest,
                "source must declare a non-empty path, git URL or OCI URL",
            )),
        }
    }
    fn spec(&self) -> ManifestBundleBase {
        match self {
            Self::Path { path } => ManifestBundleBase::Path {
                dir: path.to_string_lossy().into(),
            },
            Self::Git {
                url,
                reference,
                rev,
            } => ManifestBundleBase::Git {
                url: url.clone(),
                r#ref: reference.clone(),
                rev: rev.clone(),
            },
            Self::Oci { url } => ManifestBundleBase::Oci { url: url.clone() },
        }
    }
    pub(super) fn kind(&self) -> BundleSourceType {
        match self {
            Self::Path { .. } => BundleSourceType::Path,
            Self::Git { .. } => BundleSourceType::Git,
            Self::Oci { .. } => BundleSourceType::Oci,
        }
    }
    pub(super) fn label(&self) -> PathBuf {
        match self {
            Self::Path { path } => path.clone(),
            Self::Git { url, .. } => url.into(),
            Self::Oci { url } => format!("oci://{url}").into(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct SourceLock {
    version: u8,
    sources: BTreeMap<String, SourcePin>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SourcePin {
    declaration: ManifestBundleBase,
    object: PathBuf,
    version: String,
    #[serde(default)]
    revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fallback: Option<SourceCompatibilityFallback>,
}
fn state_location(
    manifest: &Path,
) -> Result<effigy_kernel::location::CheckoutLocation, ManifestError> {
    let root = effigy_core::resolver::resolve_target_root(parent(manifest).into(), None)
        .map_err(|err| error(manifest, err.to_string()))?
        .resolved_root;
    // Prepared sources belong to the checkout that owns the manifest, never to
    // a nested catalog's directory (contract 052 §7.1).
    Ok(effigy_kernel::location::CheckoutLocation {
        root: effigy_core::worktree_scope::checkout_root(&root),
    })
}

impl Record for SourceLock {
    const MAX_BYTES: u64 = LOCK_MAX;
    fn decode(bytes: &[u8]) -> Result<Self, String> {
        let lock: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        if lock.version != 1 {
            return Err("unsupported source lock version".into());
        }
        for pin in lock.sources.values() {
            if !pin.object.starts_with("cache/sources")
                || !pin
                    .object
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
            {
                return Err("source lock object must stay inside cache/sources".into());
            }
        }
        Ok(lock)
    }
}
/// Declarations match when they select the same source. A path source compares
/// by its real directory, so a lock written through one alias of the checkout
/// (a symlinked temp root, say) still matches a read through another.
fn same_declaration(declaration: &ManifestBundleBase, selection: &BundleSelection) -> bool {
    let selected = selection.spec();
    if declaration == &selected {
        return true;
    }
    match (declaration, &selected) {
        (ManifestBundleBase::Path { dir: pinned }, ManifestBundleBase::Path { dir }) => {
            real_dir(Path::new(pinned.trim())) == real_dir(Path::new(dir.trim()))
        }
        _ => false,
    }
}

fn real_dir(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn parent(manifest: &Path) -> &Path {
    manifest.parent().unwrap_or_else(|| Path::new("."))
}
fn error(manifest: &Path, detail: impl Into<String>) -> ManifestError {
    ManifestError::Compose {
        path: manifest.into(),
        detail: detail.into(),
    }
}
fn io_error(path: &Path, error: std::io::Error) -> ManifestError {
    ManifestError::Read {
        path: path.into(),
        error,
    }
}
fn observe_context() -> OperationContext {
    OperationContext::new(
        Deadline::At(Instant::now() + Duration::from_secs(5)),
        CancelToken::default(),
        Limits {
            capture_tail: 1024,
            log_rotate: 4096,
            log_keep: 1,
            line_max: 4096,
            queue_bytes: 4096,
            probe_concurrency: 1,
        },
        EffectClass::Observe,
        Placement::Host,
    )
}
fn read_lock(manifest: &Path) -> Result<Option<SourceLock>, ManifestError> {
    let directory = parent(manifest).join(".effigy");
    if !directory.exists() {
        return Ok(None);
    }
    let dir = DirFd::open(&directory).map_err(|err| error(manifest, err.to_string()))?;
    let op = observe_context();
    let cx = op
        .observe()
        .map_err(|err| error(manifest, err.to_string()))?;
    let file = FileName::new(LOCK_FILE).map_err(|err| error(manifest, err.to_string()))?;
    match read_record(&cx, &dir, &file) {
        Observed::Verified(lock, _) => Ok(Some(lock)),
        Observed::Absent(_) => Ok(None),
        Observed::Unknown(reason) => Err(error(
            manifest,
            format!("source lock unavailable: {reason}"),
        )),
    }
}

pub(super) fn resolve_bundle_selection(
    manifest: &Path,
    bundle: &crate::ManifestBundleConfig,
) -> Result<BundleSelection, ManifestError> {
    BundleSelection::from_spec(
        manifest,
        bundle
            .base
            .as_ref()
            .ok_or_else(|| error(manifest, "`[bundle]` must set a typed `base` source"))?,
    )
}
pub(super) fn resolve_materialized_bundle_source(
    manifest: &Path,
    selection: &BundleSelection,
) -> Result<ResolvedBundleSource, ManifestError> {
    resolve_source(manifest, "bundle", selection)
}
fn resolve_source(
    manifest: &Path,
    name: &str,
    selection: &BundleSelection,
) -> Result<ResolvedBundleSource, ManifestError> {
    let lock = read_lock(manifest)?;
    if let Some(pin) = lock.as_ref().and_then(|lock| lock.sources.get(name)) {
        let root = parent(manifest).join(".effigy").join(&pin.object);
        if !root.is_dir() {
            return Err(error(
                manifest,
                format!("pinned source `{name}` is unavailable; run `effigy bundle sync`"),
            ));
        }
        let stale = !same_declaration(&pin.declaration, selection);
        if stale {
            // Reads stay network-free and never select new bytes (contract 020).
            notice(&behind_notice(name, pin));
        }
        let selected = BundleSelection::from_spec(manifest, &pin.declaration)?;
        return Ok(ResolvedBundleSource {
            source_type: selected.kind(),
            source_path: selected.label(),
            local_path: root,
            version_hint: pin.revision.clone().or_else(|| Some(pin.version.clone())),
            stale,
            fallback: pin.fallback.clone(),
            git_provenance: git_provenance(
                selection,
                &selected,
                pin.revision.as_deref().or(Some(&pin.version)),
                pin.fallback.as_ref(),
            ),
        });
    }
    // A local path bundle works before the first snapshot/pin is written.
    if let BundleSelection::Path { path } = selection {
        return Ok(ResolvedBundleSource {
            source_type: selection.kind(),
            source_path: selection.label(),
            version_hint: None,
            local_path: path.clone(),
            stale: false,
            fallback: None,
            git_provenance: None,
        });
    }
    Err(error(manifest, format!("source `{name}` is not prepared; run `effigy bundle sync` (or start `effigy dev` / `effigy bootstrap`)")))
}
fn git_provenance(
    requested: &BundleSelection,
    selected: &BundleSelection,
    revision: Option<&str>,
    fallback: Option<&SourceCompatibilityFallback>,
) -> Option<super::BundleGitProvenance> {
    fn declared(selection: &BundleSelection) -> Option<String> {
        match selection {
            BundleSelection::Git { reference, rev, .. } => {
                reference.clone().or_else(|| rev.clone())
            }
            _ => None,
        }
    }
    if !matches!(selected, BundleSelection::Git { .. }) {
        return None;
    }
    let revision = revision
        .filter(|value| {
            (value.len() == 40 || value.len() == 64)
                && value.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map(str::to_owned);
    Some(super::BundleGitProvenance {
        requested_ref: declared(requested),
        selected_ref: fallback
            .map(|entry| entry.selected_tag.clone())
            .or_else(|| declared(selected)),
        revision,
    })
}
fn inspect(resolved: ResolvedBundleSource) -> BundleSourceInspectReport {
    BundleSourceInspectReport {
        source_type: resolved.source_type,
        source_path: resolved.source_path,
        local_path: resolved.local_path,
        version_hint: resolved.version_hint,
        stale: resolved.stale,
        fallback: resolved.fallback,
    }
}
pub fn inspect_bundle_source(
    manifest: &Path,
) -> Result<Option<BundleSourceInspectReport>, ManifestError> {
    let (bundle, _) = crate::composition::load_manifest_source_declarations(manifest)?;
    bundle
        .as_ref()
        .map(|bundle| {
            resolve_bundle_selection(manifest, bundle)
                .and_then(|selection| resolve_source(manifest, "bundle", &selection))
                .map(inspect)
        })
        .transpose()
}
/// Resolve a declared catalog source from the same checkout lock as bundles.
/// This does no acquisition and is available to the catalog fragment resolver.
pub fn resolve_catalog_source(
    manifest: &Path,
    name: &str,
    source: &ManifestBundleBase,
) -> Result<BundleSourceInspectReport, ManifestError> {
    let selection = BundleSelection::from_spec(manifest, source)?;
    resolve_source(manifest, &format!("catalog:{name}"), &selection).map(inspect)
}
/// Pinned catalog source directories, in resolver precedence order below the
/// project catalog. Local reads only: nothing is acquired, and an unprepared
/// source is an error naming `effigy bundle sync`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogSourceRoots {
    /// The bundle's shipped `catalog/` directory, when the bundle has one.
    pub bundle: Option<PathBuf>,
    /// Declared `[catalog.sources.<name>]` roots, in handle order.
    pub declared: Vec<(String, PathBuf)>,
}

pub fn catalog_source_roots(manifest: &Path) -> Result<CatalogSourceRoots, ManifestError> {
    if !manifest.is_file() {
        return Ok(CatalogSourceRoots::default());
    }
    let (bundle, catalogs) = crate::composition::load_manifest_source_declarations(manifest)?;
    let bundle = match bundle.as_ref().filter(|bundle| bundle.base.is_some()) {
        Some(bundle) => {
            let selection = resolve_bundle_selection(manifest, bundle)?;
            Some(
                resolve_source(manifest, "bundle", &selection)?
                    .local_path
                    .join("catalog"),
            )
            .filter(|root| root.is_dir())
        }
        None => None,
    };
    let declared = catalogs
        .iter()
        .map(|(name, source)| {
            resolve_catalog_source(manifest, name, &source.base)
                .map(|pin| (name.clone(), pin.local_path))
        })
        .collect::<Result<_, _>>()?;
    Ok(CatalogSourceRoots { bundle, declared })
}
fn notice(message: &str) {
    // A single bounded diagnostic per process; nested manifest discovery can
    // resolve the same checkout repeatedly (completion in particular).
    static EMITTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !EMITTED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let _ = effigy_core::output_cap::write(
            effigy_core::output_cap::Stream::Stderr,
            format!("[bundle] {message}\n").as_bytes(),
        );
    }
}
/// A revision or content digest, short enough for one diagnostic line.
fn short_version(value: &str) -> String {
    let value = value.strip_prefix("sha256:").unwrap_or(value);
    let short: String = value.chars().take(8).collect();
    if short.is_empty() {
        "unknown".to_owned()
    } else {
        short
    }
}

/// The `<source> behind` line for a pin whose declaration changed. Reads never
/// select new bytes; the next Prepare path acquires the declared source.
fn behind_notice(name: &str, pin: &SourcePin) -> String {
    format!(
        "{name} behind: locked {}, declaration changed; the next `effigy dev` or `effigy container up` will update",
        short_version(pin.revision.as_deref().unwrap_or(&pin.version))
    )
}

fn read_small(path: &Path, max: u64) -> Option<String> {
    let mut bytes = String::new();
    let file = std::fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    file.take(max + 1).read_to_string(&mut bytes).ok()?;
    (bytes.len() as u64 <= max).then_some(bytes)
}

fn git_head_revision(root: &Path) -> Option<String> {
    let head = read_small(&root.join(".git/HEAD"), 4096)?;
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref: ") {
        if !reference.starts_with("refs/")
            || !Path::new(reference)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return None;
        }
        read_small(&root.join(".git").join(reference), 4096)
            .map(|value| value.trim().to_owned())
            .or_else(|| {
                let packed = read_small(&root.join(".git/packed-refs"), 1024 * 1024)?;
                packed
                    .lines()
                    .filter_map(|line| line.split_once(' '))
                    .find_map(|(sha, name)| (name == reference).then(|| sha.to_owned()))
            })
    } else {
        Some(head.into())
    }
}

#[cfg(test)]
mod tests {
    use super::hold::held_generations;
    use super::*;
    use std::collections::BTreeSet;
    #[test]
    fn git_head_revision_reads_packed_ref_and_prefers_loose_ref() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(".git/refs/heads")).unwrap();
        std::fs::write(root.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            root.path().join(".git/packed-refs"),
            "# pack-refs\nother refs/heads/main-extra\nabc123 refs/heads/main\n^peeled\n",
        )
        .unwrap();
        assert_eq!(git_head_revision(root.path()).as_deref(), Some("abc123"));
        std::fs::write(root.path().join(".git/refs/heads/main"), "loose\n").unwrap();
        assert_eq!(git_head_revision(root.path()).as_deref(), Some("loose"));
    }

    #[test]
    fn unpinned_remote_sources_ignore_old_bundle_cache_while_path_resolves() {
        let home = tempfile::tempdir().unwrap();
        let manifest = home.path().join("effigy.toml");
        let git_cache = home.path().join(format!(
            ".effigy/cache/bundles/git/{}/main",
            effigy_core::git_source::sha256_hex(
                effigy_core::git_source::canonical_git_cache_identity(
                    "https://invalid.invalid/bundle"
                )
                .as_bytes()
            )
        ));
        let oci_cache = home
            .path()
            .join(".effigy/cache/bundles/oci/ghcr.io/example/bundle/latest");
        for dir in [&git_cache, &oci_cache] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("bundle.toml"), "[bundle]\nname = \"old\"\n").unwrap();
        }
        for selection in [
            BundleSelection::Git {
                url: "https://invalid.invalid/bundle".into(),
                reference: None,
                rev: None,
            },
            BundleSelection::Oci {
                url: "ghcr.io/example/bundle:latest".into(),
            },
        ] {
            let err = resolve_materialized_bundle_source(&manifest, &selection)
                .unwrap_err()
                .to_string();
            assert!(err.contains("effigy bundle sync"), "{selection:?}: {err}");
        }
        // Old cache folders are never deleted.
        assert!(git_cache.join("bundle.toml").is_file());
        assert!(oci_cache.join("bundle.toml").is_file());

        // Local path bundles still resolve with no pin.
        let local_bundle = home.path().join("local-bundle");
        let local = BundleSelection::Path {
            path: local_bundle.clone(),
        };
        let resolved = resolve_materialized_bundle_source(&manifest, &local).unwrap();
        assert_eq!(resolved.local_path, local_bundle);
        assert_eq!(resolved.source_type, BundleSourceType::Path);
    }
    #[test]
    fn missing_remote_source_is_a_pure_error() {
        let home = tempfile::tempdir().unwrap();
        let manifest = home.path().join("effigy.toml");
        std::fs::write(
            &manifest,
            r#"[bundle]
base = { type = "git", url = "https://invalid.invalid/bundle" }
"#,
        )
        .unwrap();
        let source = BundleSelection::Git {
            url: "https://invalid.invalid/bundle".into(),
            reference: None,
            rev: None,
        };
        assert!(resolve_materialized_bundle_source(&manifest, &source)
            .unwrap_err()
            .to_string()
            .contains("effigy bundle sync"));
        assert!(!home.path().join(".effigy").exists());
    }
    #[test]
    fn catalog_source_handles_reject_reserved_and_qualified_names() {
        let home = tempfile::tempdir().unwrap();
        let manifest = home.path().join("effigy.toml");
        for name in ["project", "bundle", "baseline", "\"a/b\"", "\"a:b\""] {
            std::fs::write(
                &manifest,
                format!("[catalog.sources.{name}]\ntype = \"path\"\ndir = \"catalog\"\n"),
            )
            .unwrap();
            let error = crate::load_task_manifest(&manifest)
                .unwrap_err()
                .to_string();
            assert!(error.contains("needs a plain handle"), "{name}: {error}");
        }
    }
    #[test]
    fn catalog_source_roots_read_pins_without_acquiring() {
        let home = tempfile::tempdir().unwrap();
        let manifest = home.path().join("effigy.toml");
        assert_eq!(
            catalog_source_roots(&manifest).unwrap(),
            CatalogSourceRoots::default()
        );
        std::fs::create_dir_all(home.path().join("extra/queue")).unwrap();
        std::fs::write(
            &manifest,
            "[catalog.sources.extra]\ntype = \"path\"\ndir = \"extra\"\n",
        )
        .unwrap();
        let roots = catalog_source_roots(&manifest).unwrap();
        assert_eq!(roots.bundle, None);
        assert_eq!(
            roots.declared,
            vec![("extra".to_owned(), home.path().join("extra"))]
        );
        std::fs::write(
            &manifest,
            "[catalog.sources.remote]\ntype = \"git\"\nurl = \"https://invalid.invalid/catalog\"\n",
        )
        .unwrap();
        assert!(catalog_source_roots(&manifest)
            .unwrap_err()
            .to_string()
            .contains("effigy bundle sync"));
        assert!(!home.path().join(".effigy").exists());
    }
    #[test]
    fn lock_rejects_escaping_objects_and_unknown_versions() {
        for object in ["../outside", "/outside", "cache/sources/../../outside"] {
            let bytes = serde_json::to_vec(&SourceLock {
                version: 1,
                sources: BTreeMap::from([(
                    "bundle".into(),
                    SourcePin {
                        declaration: ManifestBundleBase::Path {
                            dir: "bundle".into(),
                        },
                        object: object.into(),
                        version: "v1".into(),
                        revision: None,
                        fallback: None,
                    },
                )]),
            })
            .unwrap();
            assert!(SourceLock::decode(&bytes).is_err());
        }
        assert!(SourceLock::decode(br#"{"version":2,"sources":{}}"#).is_err());
    }

    fn pin(revision: Option<&str>, version: &str) -> SourcePin {
        SourcePin {
            declaration: ManifestBundleBase::Git {
                url: "https://example.invalid/bundle".into(),
                r#ref: None,
                rev: None,
            },
            object: "cache/sources/one".into(),
            version: version.into(),
            revision: revision.map(str::to_owned),
            fallback: None,
        }
    }

    #[test]
    fn behind_notice_names_a_changed_declaration_by_the_locked_revision() {
        let locked = pin(Some("544c0cc9b30c2a5d0b6e6c5d4f0d1c2b3a4f5e60"), "ignored");
        assert_eq!(
            behind_notice("bundle", &locked),
            "bundle behind: locked 544c0cc9, declaration changed; the next `effigy dev` or `effigy container up` will update"
        );
    }

    /// A checkout whose lock selects `bundle` from `object`.
    fn pinned_checkout(object: &str) -> (tempfile::TempDir, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        let manifest = home.path().join("effigy.toml");
        std::fs::write(
            &manifest,
            "[bundle]\nbase = { type = \"path\", dir = \"bundle\" }\n",
        )
        .unwrap();
        std::fs::create_dir(home.path().join(".effigy")).unwrap();
        std::fs::write(
            home.path().join(".effigy").join(LOCK_FILE),
            serde_json::to_vec(&SourceLock {
                version: 1,
                sources: BTreeMap::from([(
                    "bundle".to_owned(),
                    SourcePin {
                        declaration: ManifestBundleBase::Path {
                            dir: "bundle".into(),
                        },
                        object: object.into(),
                        version: "sha256:selected".into(),
                        revision: None,
                        fallback: None,
                    },
                )]),
            })
            .unwrap(),
        )
        .unwrap();
        (home, manifest)
    }

    /// A lock that cannot be read reports the kernel's own sentence — the
    /// evidence and the next action — instead of an `Unparsable(…)` `Debug`
    /// structure (effigy#402, Q-017).
    #[test]
    fn an_unreadable_source_lock_names_its_cause_in_words() {
        let (home, manifest) = pinned_checkout("cache/sources/generation-b/bundle-object");
        std::fs::write(
            home.path().join(".effigy").join(LOCK_FILE),
            b"{\"version\": 1, \"sources\":",
        )
        .unwrap();
        let error = read_lock(&manifest).expect_err("a corrupt lock is a failure");
        let rendered = error.to_string();
        assert!(
            rendered.contains("source lock unavailable"),
            "the failure names the lock: {rendered}"
        );
        assert!(
            rendered.contains("could not tell: a recorded value could not be parsed"),
            "the cause is the kernel's sentence: {rendered}"
        );
        assert!(
            rendered.contains("run `effigy doctor`"),
            "the next action survives: {rendered}"
        );
        assert!(
            !rendered.contains("Unparsable"),
            "no variant name reaches a person: {rendered}"
        );
    }

    #[test]
    fn a_hold_keeps_its_selected_generation_until_it_is_released() {
        let (home, manifest) = pinned_checkout("cache/sources/generation-a/bundle-object");
        let held = hold_selected_sources(&manifest)
            .expect("hold")
            .expect("a pinned checkout holds its selection");
        assert_eq!(
            held_generations(&manifest),
            BTreeSet::from(["generation-a".to_owned()])
        );
        drop(held);
        assert!(held_generations(&manifest).is_empty());
        drop(home);
    }

    #[test]
    fn a_hold_left_by_a_dead_process_is_removed_and_keeps_nothing() {
        let (home, manifest) = pinned_checkout("cache/sources/generation-a/bundle-object");
        let holds = home.path().join(".effigy/cache/source-holds");
        std::fs::create_dir_all(&holds).unwrap();
        // No process has this pid, so the link no longer holds anything.
        std::os::unix::fs::symlink(
            "../../cache/sources/generation-a/bundle-object",
            holds.join("999999999.0"),
        )
        .unwrap();
        assert!(held_generations(&manifest).is_empty());
        assert!(!holds.join("999999999.0").exists());
    }
}
