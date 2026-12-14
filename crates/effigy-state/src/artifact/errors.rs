use std::fmt;
use std::io;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactRefError {
    Empty,
    MissingOciReference,
    InvalidOciReference { value: String },
    UnsupportedScheme { value: String },
    AmbiguousOciReference { value: String },
}

impl fmt::Display for ArtifactRefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "artifact reference is empty"),
            Self::MissingOciReference => write!(f, "OCI artifact reference is missing"),
            Self::InvalidOciReference { value } => write!(f, "invalid OCI artifact reference `{value}`: cannot start with a hyphen"),
            Self::UnsupportedScheme { value } => {
                write!(f, "unsupported artifact reference scheme in `{value}`")
            }
            Self::AmbiguousOciReference { value } => write!(
                f,
                "artifact reference `{value}` looks like an OCI registry reference; use `oci://{value}` explicitly"
            ),
        }
    }
}

impl std::error::Error for ArtifactRefError {}

#[derive(Debug)]
pub enum ArtifactStagingError {
    MissingFileName {
        path: PathBuf,
    },
    SourceNotFile {
        path: PathBuf,
    },
    /// A pulled file path that is absolute, climbs with `..`, or resolves
    /// outside the pull directory.
    UnsafePulledPath {
        path: PathBuf,
    },
    Symlink {
        path: PathBuf,
    },
    NoPrimaryFiles,
    DigestMismatch {
        pinned: String,
        observed: String,
    },
    CreateDir {
        path: PathBuf,
        error: io::Error,
    },
    Copy {
        source: PathBuf,
        destination: PathBuf,
        error: io::Error,
    },
    ReadDir {
        path: PathBuf,
        error: io::Error,
    },
    SerializeMetadata(serde_json::Error),
    WriteMetadata {
        path: PathBuf,
        error: io::Error,
    },
}

impl fmt::Display for ArtifactStagingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFileName { path } => {
                write!(
                    f,
                    "artifact source path has no file name: {}",
                    path.display()
                )
            }
            Self::SourceNotFile { path } => {
                write!(f, "artifact source is not a file: {}", path.display())
            }
            Self::UnsafePulledPath { path } => write!(
                f,
                "pulled artifact path escapes its pull directory: {}",
                path.display()
            ),
            Self::Symlink { path } => {
                write!(f, "artifact source contains a symlink: {}", path.display())
            }
            Self::NoPrimaryFiles => write!(f, "artifact has no primary files to stage"),
            Self::DigestMismatch { pinned, observed } => write!(
                f,
                "staged OCI digest `{observed}` does not match digest-pinned source `{pinned}`"
            ),
            Self::CreateDir { path, error } => {
                write!(
                    f,
                    "failed to create artifact staging directory {}: {error}",
                    path.display()
                )
            }
            Self::Copy {
                source,
                destination,
                error,
            } => write!(
                f,
                "failed to copy artifact source {} to {}: {error}",
                source.display(),
                destination.display()
            ),
            Self::ReadDir { path, error } => {
                write!(
                    f,
                    "failed to read artifact directory {}: {error}",
                    path.display()
                )
            }
            Self::SerializeMetadata(error) => {
                write!(f, "failed to serialize artifact metadata: {error}")
            }
            Self::WriteMetadata { path, error } => {
                write!(
                    f,
                    "failed to write artifact metadata {}: {error}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for ArtifactStagingError {}

/// What a failed `oras` operation means, decoded once from its own output so a
/// caller never re-reads the message to classify it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OciFailureClass {
    /// `oras` itself could not be run.
    ClientMissing,
    /// The registry rejected the credentials.
    NotAuthenticated,
    /// The credentials lack the scope this operation needs.
    NotPermitted,
    /// The registry could not be reached: DNS, transport, TLS or a timeout.
    Unreachable,
    /// The reference is not a shape the registry accepts.
    InvalidReference,
    /// Nothing in the output named a class this crate knows.
    Unclassified,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OciArtifactError {
    InspectFailed {
        reference: String,
        message: String,
        class: OciFailureClass,
    },
    PullFailed {
        reference: String,
        message: String,
        class: OciFailureClass,
    },
    PushFailed {
        reference: String,
        message: String,
        class: OciFailureClass,
    },
}

impl OciArtifactError {
    /// What went wrong, for a caller deciding how to report it.
    pub fn class(&self) -> OciFailureClass {
        match self {
            Self::InspectFailed { class, .. }
            | Self::PullFailed { class, .. }
            | Self::PushFailed { class, .. } => *class,
        }
    }
}

impl fmt::Display for OciArtifactError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InspectFailed {
                reference, message, ..
            } => {
                write!(f, "failed to inspect OCI artifact `{reference}`: {message}")
            }
            Self::PullFailed {
                reference, message, ..
            } => {
                write!(f, "failed to pull OCI artifact `{reference}`: {message}")
            }
            Self::PushFailed {
                reference, message, ..
            } => {
                write!(f, "failed to push OCI artifact `{reference}`: {message}")
            }
        }
    }
}

impl std::error::Error for OciArtifactError {}
