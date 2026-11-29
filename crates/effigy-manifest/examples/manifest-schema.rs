//! Check or regenerate the committed manifest schema and key reference.
//!
//! `effigy qa:docs` runs the check; `effigy manifest:schema:write` rewrites the
//! files after the serde model changes.

use std::path::Path;
use std::process::ExitCode;

use effigy_manifest::schema::{drifted_artifacts, project_manifest_schema, write_artifacts};

fn main() -> ExitCode {
    let write = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [flag] if flag == "--check" => false,
        [flag] if flag == "--write" => true,
        _ => {
            eprintln!("usage: manifest-schema --check | --write");
            return ExitCode::from(2);
        }
    };
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let schema = project_manifest_schema();
    let result = if write {
        write_artifacts(&workspace, &schema)
    } else {
        drifted_artifacts(&workspace, &schema)
    };
    match result {
        Ok(artifacts) if write => {
            for artifact in &artifacts {
                println!("wrote {}", artifact.path);
            }
            println!("manifest schema artifacts match the serde model");
            ExitCode::SUCCESS
        }
        Ok(artifacts) if artifacts.is_empty() => {
            println!("manifest schema artifacts match the serde model");
            ExitCode::SUCCESS
        }
        Ok(artifacts) => {
            for artifact in &artifacts {
                eprintln!(
                    "manifest schema drift: {} does not match the serde model",
                    artifact.path
                );
            }
            eprintln!("run `effigy manifest:schema:write` and commit the result");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("manifest schema artifacts could not be read or written: {error}");
            ExitCode::FAILURE
        }
    }
}
