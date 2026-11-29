//! The committed files generated from the schema, and their drift check.

use std::io;
use std::path::Path;

use serde_json::Value;

use super::reference::render_reference;

/// Workspace-relative path of the JSON Schema `effigy-json-schema` embeds.
pub const SCHEMA_ARTIFACT_PATH: &str =
    "crates/effigy-json-schema/schemas/effigy.manifest.schema.json";
/// Workspace-relative path of the generated key reference.
pub const REFERENCE_ARTIFACT_PATH: &str = "docs/guides/086-manifest-key-reference.md";

/// One generated file and the contents the current model produces for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestArtifact {
    pub path: &'static str,
    pub contents: String,
}

fn render_artifacts(schema: &Value) -> Vec<ManifestArtifact> {
    vec![
        ManifestArtifact {
            path: SCHEMA_ARTIFACT_PATH,
            contents: format!("{schema:#}\n"),
        },
        ManifestArtifact {
            path: REFERENCE_ARTIFACT_PATH,
            contents: render_reference(schema),
        },
    ]
}

/// The artifacts under `workspace_root` that are missing or differ from what
/// `schema` generates. Each carries the contents it should have.
pub fn drifted_artifacts(
    workspace_root: &Path,
    schema: &Value,
) -> io::Result<Vec<ManifestArtifact>> {
    let mut drifted = Vec::new();
    for artifact in render_artifacts(schema) {
        match std::fs::read_to_string(workspace_root.join(artifact.path)) {
            // A Windows checkout may rewrite line endings.
            Ok(committed) if committed.replace("\r\n", "\n") == artifact.contents => {}
            Ok(_) => drifted.push(artifact),
            Err(error) if error.kind() == io::ErrorKind::NotFound => drifted.push(artifact),
            Err(error) => return Err(error),
        }
    }
    Ok(drifted)
}

/// Regenerate every drifted artifact and return the ones that were written.
pub fn write_artifacts(workspace_root: &Path, schema: &Value) -> io::Result<Vec<ManifestArtifact>> {
    let drifted = drifted_artifacts(workspace_root, schema)?;
    for artifact in &drifted {
        let path = workspace_root.join(artifact.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, &artifact.contents)?;
    }
    Ok(drifted)
}
