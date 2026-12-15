use super::errors::ArtifactStagingError;
use super::metadata::ArtifactMetadata;
use super::refs::{ArtifactKind, ArtifactSourceRef, LocalArtifactRef, OciArtifactRef};
use super::util::{digest_from_ref, resolve_local_path, staging_dir_name};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedArtifactReport {
    pub metadata: ArtifactMetadata,
    pub metadata_path: PathBuf,
}

impl StagedArtifactReport {
    pub fn staged_root(&self) -> &Path {
        &self.metadata.staged_root
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalArtifactStagingRequest {
    pub source: LocalArtifactRef,
    pub base_dir: PathBuf,
    pub artifact_root: PathBuf,
    pub kind: Option<ArtifactKind>,
    pub environment_label: Option<String>,
}

impl LocalArtifactStagingRequest {
    pub fn new(source: LocalArtifactRef, base_dir: PathBuf, artifact_root: PathBuf) -> Self {
        Self {
            source,
            base_dir,
            artifact_root,
            kind: None,
            environment_label: None,
        }
    }

    pub fn with_kind(mut self, kind: ArtifactKind) -> Self {
        self.kind = Some(kind);
        self
    }

    pub fn with_environment_label(mut self, label: impl Into<String>) -> Self {
        self.environment_label = Some(label.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OciArtifactStagingRequest {
    pub source: OciArtifactRef,
    pub pulled_root: PathBuf,
    pub artifact_root: PathBuf,
    pub primary_files: Vec<PathBuf>,
    pub kind: ArtifactKind,
    pub digest: Option<String>,
    pub environment_label: Option<String>,
}

impl OciArtifactStagingRequest {
    pub fn new(
        source: OciArtifactRef,
        pulled_root: PathBuf,
        artifact_root: PathBuf,
        primary_files: Vec<PathBuf>,
        kind: ArtifactKind,
    ) -> Self {
        Self {
            source,
            pulled_root,
            artifact_root,
            primary_files,
            kind,
            digest: None,
            environment_label: None,
        }
    }

    pub fn with_digest(mut self, digest: impl Into<String>) -> Self {
        self.digest = Some(digest.into());
        self
    }

    pub fn with_environment_label(mut self, label: impl Into<String>) -> Self {
        self.environment_label = Some(label.into());
        self
    }
}

pub fn default_local_artifact_root(repo_root: impl AsRef<Path>) -> PathBuf {
    repo_root.as_ref().join(".effigy/local/artifacts")
}

pub fn stage_local_artifact(
    request: &LocalArtifactStagingRequest,
) -> Result<StagedArtifactReport, ArtifactStagingError> {
    let source_path = resolve_local_path(&request.base_dir, request.source.path());

    let source_metadata =
        fs::symlink_metadata(&source_path).map_err(|_| ArtifactStagingError::SourceNotFile {
            path: source_path.clone(),
        })?;
    if source_metadata.file_type().is_symlink() {
        return Err(ArtifactStagingError::Symlink { path: source_path });
    }
    if !source_metadata.is_file() && !source_metadata.is_dir() {
        return Err(ArtifactStagingError::SourceNotFile { path: source_path });
    }

    let source_ref = ArtifactSourceRef::Local(request.source.clone());
    let kind = request
        .kind
        .or_else(|| request.source.inferred_kind())
        .unwrap_or(ArtifactKind::AppSpecific);
    let staged_root = request
        .artifact_root
        .join(staging_dir_name(request.source.path()));
    if source_metadata.is_dir() {
        let mut files = Vec::new();
        collect_local_files(&source_path, &mut files)?;
        if files.is_empty() {
            return Err(ArtifactStagingError::NoPrimaryFiles);
        }
    }
    prepare_staging_root(&staged_root, &source_path)?;

    let staged_files = if source_metadata.is_dir() {
        copy_directory_contents(&source_path, &staged_root)?
    } else {
        let file_name =
            source_path
                .file_name()
                .ok_or_else(|| ArtifactStagingError::MissingFileName {
                    path: source_path.clone(),
                })?;
        let staged_payload = staged_root.join(file_name);
        copy_file(&source_path, &staged_payload)?;
        vec![staged_payload]
    };

    let mut metadata = ArtifactMetadata::new(kind, &source_ref, staged_root.clone(), staged_files);
    if let Some(label) = &request.environment_label {
        metadata = metadata.with_environment_label(label.clone());
    }

    write_staged_report(staged_root, metadata)
}

pub fn stage_oci_artifact(
    request: &OciArtifactStagingRequest,
) -> Result<StagedArtifactReport, ArtifactStagingError> {
    if request.primary_files.is_empty() {
        return Err(ArtifactStagingError::NoPrimaryFiles);
    }

    let source_ref = ArtifactSourceRef::Oci(request.source.clone());

    // Validate everything before `prepare_staging_root` wipes the staged
    // directory: a failed re-stage must never destroy a previously valid
    // staged artifact that a consumer may still be reading.
    let digest = match (
        digest_from_ref(request.source.reference()),
        request.digest.as_deref(),
    ) {
        (Some(pinned), Some(observed)) if pinned != observed => {
            return Err(ArtifactStagingError::DigestMismatch {
                pinned,
                observed: observed.to_owned(),
            });
        }
        (Some(pinned), _) => Some(pinned),
        (None, observed) => observed.map(str::to_owned),
    };

    let pulled_root = request.pulled_root.canonicalize().ok();
    let mut validated_sources = Vec::with_capacity(request.primary_files.len());
    for primary_file in &request.primary_files {
        // Pull reports are untrusted input: a staged path must stay inside both
        // the pull directory and the staging directory.
        let contained = primary_file.components().all(|component| {
            matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        });
        if !contained || primary_file.as_os_str().is_empty() {
            return Err(ArtifactStagingError::UnsafePulledPath {
                path: primary_file.clone(),
            });
        }
        let source_path = resolve_local_path(&request.pulled_root, primary_file);
        let mut checked = request.pulled_root.clone();
        for component in primary_file.components() {
            checked.push(component.as_os_str());
            if fs::symlink_metadata(&checked).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(ArtifactStagingError::UnsafePulledPath {
                    path: primary_file.clone(),
                });
            }
        }
        if !source_path.is_file() {
            return Err(ArtifactStagingError::SourceNotFile {
                path: source_path.clone(),
            });
        }
        let inside_pull_root = source_path
            .canonicalize()
            .ok()
            .zip(pulled_root.as_ref())
            .is_some_and(|(source, root)| source.starts_with(root));
        if !inside_pull_root {
            return Err(ArtifactStagingError::UnsafePulledPath {
                path: primary_file.clone(),
            });
        }
        validated_sources.push((primary_file.clone(), source_path));
    }

    let staged_root = request
        .artifact_root
        .join(staging_dir_name(Path::new(&request.source.redacted())));
    prepare_staging_root(&staged_root, &request.pulled_root)?;

    let mut staged_files = Vec::with_capacity(validated_sources.len());
    for (primary_file, source_path) in &validated_sources {
        let staged_payload = staged_root.join(primary_file);
        copy_file(source_path, &staged_payload)?;
        staged_files.push(staged_payload);
    }

    let mut metadata =
        ArtifactMetadata::new(request.kind, &source_ref, staged_root.clone(), staged_files);
    if let Some(digest) = digest {
        metadata = metadata.with_digest(digest);
    }
    if let Some(label) = &request.environment_label {
        metadata = metadata.with_environment_label(label.clone());
    }

    write_staged_report(staged_root, metadata)
}

fn prepare_staging_root(root: &Path, source: &Path) -> Result<(), ArtifactStagingError> {
    // Reject overlapping trees before removing or copying either one.
    if let (Ok(source), Some(parent)) = (source.canonicalize(), root.parent()) {
        fs::create_dir_all(parent).map_err(|error| ArtifactStagingError::CreateDir {
            path: parent.to_path_buf(),
            error,
        })?;
        if parent
            .canonicalize()
            .is_ok_and(|parent| parent.starts_with(&source))
        {
            return Err(ArtifactStagingError::SourceNotFile { path: source });
        }
    }
    // Never remove a staging directory containing the source itself.
    if let (Ok(existing), Ok(source)) = (root.canonicalize(), source.canonicalize()) {
        if source.starts_with(&existing) {
            return Err(ArtifactStagingError::SourceNotFile { path: source });
        }
    }
    match fs::symlink_metadata(root) {
        Ok(metadata) => {
            let result = if metadata.is_dir() {
                fs::remove_dir_all(root)
            } else {
                fs::remove_file(root)
            };
            result.map_err(|error| ArtifactStagingError::CreateDir {
                path: root.to_path_buf(),
                error,
            })?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(ArtifactStagingError::CreateDir {
                path: root.to_path_buf(),
                error,
            })
        }
    }
    fs::create_dir_all(root).map_err(|error| ArtifactStagingError::CreateDir {
        path: root.to_path_buf(),
        error,
    })
}

fn collect_local_files(dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), ArtifactStagingError> {
    let entries = fs::read_dir(dir).map_err(|error| ArtifactStagingError::ReadDir {
        path: dir.to_path_buf(),
        error,
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| ArtifactStagingError::ReadDir {
            path: dir.to_path_buf(),
            error,
        })?;
        let path = entry.path();
        let metadata =
            fs::symlink_metadata(&path).map_err(|error| ArtifactStagingError::ReadDir {
                path: path.clone(),
                error,
            })?;
        if metadata.file_type().is_symlink() {
            return Err(ArtifactStagingError::Symlink { path });
        }
        if metadata.is_dir() {
            collect_local_files(&path, files)?;
        } else if metadata.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

fn copy_directory_contents(
    source_root: &Path,
    staged_root: &Path,
) -> Result<Vec<PathBuf>, ArtifactStagingError> {
    let mut staged_files = Vec::new();
    copy_directory_contents_inner(source_root, source_root, staged_root, &mut staged_files)?;
    staged_files.sort();
    if staged_files.is_empty() {
        return Err(ArtifactStagingError::NoPrimaryFiles);
    }
    Ok(staged_files)
}

fn copy_directory_contents_inner(
    source_root: &Path,
    current: &Path,
    staged_root: &Path,
    staged_files: &mut Vec<PathBuf>,
) -> Result<(), ArtifactStagingError> {
    let entries = fs::read_dir(current).map_err(|error| ArtifactStagingError::ReadDir {
        path: current.to_path_buf(),
        error,
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| ArtifactStagingError::ReadDir {
            path: current.to_path_buf(),
            error,
        })?;
        let path = entry.path();
        let metadata =
            fs::symlink_metadata(&path).map_err(|error| ArtifactStagingError::ReadDir {
                path: path.clone(),
                error,
            })?;
        if metadata.file_type().is_symlink() {
            return Err(ArtifactStagingError::Symlink { path });
        }
        if metadata.is_dir() {
            copy_directory_contents_inner(source_root, &path, staged_root, staged_files)?;
        } else if metadata.is_file() {
            let relative_path =
                path.strip_prefix(source_root)
                    .map_err(|_| ArtifactStagingError::Copy {
                        source: path.clone(),
                        destination: staged_root.to_path_buf(),
                        error: std::io::Error::other("failed to compute relative artifact path"),
                    })?;
            let staged_payload = staged_root.join(relative_path);
            copy_file(&path, &staged_payload)?;
            staged_files.push(staged_payload);
        }
    }
    Ok(())
}

fn copy_file(source: &Path, destination: &Path) -> Result<(), ArtifactStagingError> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|error| ArtifactStagingError::CreateDir {
            path: parent.to_path_buf(),
            error,
        })?;
    }
    fs::copy(source, destination).map_err(|error| ArtifactStagingError::Copy {
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        error,
    })?;
    Ok(())
}

fn write_staged_report(
    staged_root: PathBuf,
    metadata: ArtifactMetadata,
) -> Result<StagedArtifactReport, ArtifactStagingError> {
    let metadata_path = staged_root.join("effigy-artifact.json");
    let metadata_json =
        serde_json::to_vec_pretty(&metadata).map_err(ArtifactStagingError::SerializeMetadata)?;
    // A consumer reads this metadata while a re-stage of the same source may be
    // rewriting it, so publish one complete generation.
    crate::atomic::write_atomic(&metadata_path, &metadata_json).map_err(|error| {
        ArtifactStagingError::WriteMetadata {
            path: metadata_path.clone(),
            error,
        }
    })?;

    Ok(StagedArtifactReport {
        metadata,
        metadata_path,
    })
}

/// Infer an artifact kind from the first staged payload path that names one.
///
/// Pulled OCI artifacts carry no kind of their own; the primary file names it.
pub fn infer_kind_from_primary_files(primary_files: &[PathBuf]) -> ArtifactKind {
    primary_files
        .iter()
        .find_map(|path| ArtifactKind::from_path(path))
        .unwrap_or(ArtifactKind::AppSpecific)
}
