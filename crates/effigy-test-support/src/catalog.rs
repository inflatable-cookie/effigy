//! Project catalog fixtures for container environments.
//!
//! A container environment declares its services through the catalog
//! (`[containers.<name>.services.<service>] catalog = "<fragment>"`). A fixture
//! that only needs a plain Compose service writes one project-layer fragment
//! for it here and names it in the manifest.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Where a project's own catalog fragments live, relative to the checkout.
pub const PROJECT_CATALOG_DIR: &str = "infra/dev/catalog";

/// Write the project-layer fragment `fragment` under `repo_root` and return
/// its directory. `service_yaml` is the body of the Compose service, written at
/// the top level (`image: busybox\nports: ...`); it is indented under the
/// fragment's `{{ service_name }}` key. Name the fragment in the manifest with
/// `[containers.<name>.services.<service>]` and `catalog = "<fragment>"`.
pub fn write_catalog_service(
    repo_root: &Path,
    fragment: &str,
    service_yaml: &str,
) -> io::Result<PathBuf> {
    let directory = repo_root.join(PROJECT_CATALOG_DIR).join(fragment);
    fs::create_dir_all(&directory)?;
    fs::write(
        directory.join("service.toml"),
        format!(
            "[service]\nname = \"{fragment}\"\ndescription = \"Fixture service `{fragment}`.\"\n"
        ),
    )?;
    let body = service_yaml
        .lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("    {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        directory.join("compose.fragment.yml"),
        format!("services:\n  {{{{ service_name }}}}:\n{body}\n"),
    )?;
    Ok(directory)
}
