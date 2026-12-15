//! Catalog fragment loading and resolution.
//!
//! Fragments resolve from catalog sources, highest priority first:
//!
//! 1. `project`: the repository's `infra/dev/catalog/`, plus in-memory
//!    fragments the explicit `container migrate` render supplies (see
//!    [`CatalogResolver::with_overlay`]).
//! 2. `bundle`: the `catalog/` directory shipped inside the pinned bundle.
//! 3. Declared sources: `[catalog.sources.<name>]`, pinned per checkout.
//! 4. `baseline`: the compiled catalog embedded in the binary.
//!
//! A name may be qualified as `source/service` to select one source. Every
//! layer is a local directory or embedded asset: resolution never fetches,
//! and pins move only through explicit `effigy bundle sync` on the host.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use semver::Version;

use crate::error::CatalogError;
use crate::requirements::{current_effigy_version, FragmentRequirements};
use crate::schema::ServiceSchema;

/// Source handles with a fixed meaning; declared sources may not use them.
pub const RESERVED_SOURCE_HANDLES: &[&str] = &["project", "bundle", "baseline"];

/// A loaded catalog fragment — everything needed to render a service.
#[derive(Debug, Clone)]
pub struct CatalogFragment {
    /// Fragment name (directory name, never source-qualified).
    pub name: String,

    /// Parsed service schema from `service.toml`.
    pub schema: ServiceSchema,

    /// Raw compose fragment template (Jinja2).
    pub compose_template: String,

    /// Raw Dockerfile contents, if present.
    pub dockerfile: Option<String>,

    /// Available config variants (key -> contents).
    pub config_variants: HashMap<String, String>,

    /// Original filenames under `configs/` keyed by `config_variants` key, so
    /// legacy `file_stem` compatibility aliases apply only to non-`.conf`
    /// files and extraction preserves exact filenames.
    pub(crate) config_variant_filenames: HashMap<String, String>,

    /// Available parameter preset variants (filename stem -> param table).
    pub param_variants: HashMap<String, HashMap<String, toml::Value>>,

    /// Which source this fragment was loaded from.
    pub source: FragmentSource,
}

impl CatalogFragment {
    /// Resolve a config variant selector, preserving compatibility with the
    /// prior directory-loader `file_stem` key for non-`.conf` files.
    ///
    /// Exact key matches (such as `"default"` or `"my.cnf"`) win first. When no
    /// exact key matches, a stem selector (such as `"my"` for `my.cnf`)
    /// resolves only when exactly one `config_variants` entry shares that
    /// `file_stem`.
    pub fn resolve_config_variant(&self, variant: &str) -> Option<&str> {
        if let Some(content) = self.config_variants.get(variant) {
            return Some(content.as_str());
        }
        let mut matches = self.config_variants.iter().filter(|(key, _)| {
            let filename = self
                .config_variant_filenames
                .get(key.as_str())
                .map(String::as_str)
                .unwrap_or(key.as_str());
            !filename.ends_with(".conf")
                && Path::new(filename)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    == Some(variant)
        });
        let (_, content) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(content.as_str())
    }
}

/// Where a fragment was loaded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FragmentSource {
    /// The repository's project catalog.
    Project(PathBuf),
    /// The pinned bundle's shipped `catalog/` directory.
    Bundle(PathBuf),
    /// A declared `[catalog.sources.<name>]` source.
    Declared {
        /// Source handle from the manifest.
        name: String,
        /// Fragment directory inside the pinned source.
        path: PathBuf,
    },
    /// Embedded in the binary — the compiled baseline.
    Baseline,
}

impl FragmentSource {
    /// Handle used in qualified names (`<handle>/<service>`).
    pub fn handle(&self) -> &str {
        match self {
            Self::Project(_) => "project",
            Self::Bundle(_) => "bundle",
            Self::Declared { name, .. } => name,
            Self::Baseline => "baseline",
        }
    }

    /// Layer kind: `project`, `bundle`, `declared` or `baseline`.
    pub fn layer(&self) -> &'static str {
        match self {
            Self::Project(_) => "project",
            Self::Bundle(_) => "bundle",
            Self::Declared { .. } => "declared",
            Self::Baseline => "baseline",
        }
    }

    /// Fragment directory on disk, when the source is not embedded.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Project(path) | Self::Bundle(path) | Self::Declared { path, .. } => Some(path),
            Self::Baseline => None,
        }
    }
}

impl std::fmt::Display for FragmentSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.handle())
    }
}

/// Embedded catalog assets — bundled into the binary at compile time.
#[derive(rust_embed::RustEmbed)]
#[folder = "catalog/"]
struct BundledCatalog;

/// A fragment directory source below the project layer.
#[derive(Debug, Clone)]
struct SourceDir {
    /// `None` for the bundle's catalog, the handle for a declared source.
    declared: Option<String>,
    root: PathBuf,
}

impl SourceDir {
    fn handle(&self) -> &str {
        self.declared.as_deref().unwrap_or("bundle")
    }

    fn source(&self, path: PathBuf) -> FragmentSource {
        match &self.declared {
            Some(name) => FragmentSource::Declared {
                name: name.clone(),
                path,
            },
            None => FragmentSource::Bundle(path),
        }
    }
}

/// Resolves catalog fragments from the ordered catalog sources.
pub struct CatalogResolver {
    /// Project catalog path (e.g., `<repo>/infra/dev/catalog/`).
    project_local: Option<PathBuf>,

    /// In-memory project fragments that are not on disk yet, below the
    /// project directory. The explicit `container migrate` render uses this so
    /// its before/after comparison reads the same content.
    overlay: HashMap<String, CatalogFragment>,

    /// Bundle catalog, then declared sources, in precedence order.
    sources: Vec<SourceDir>,

    /// Release checked against each fragment's `[requires]`.
    effigy: Version,
}

/// Config variant contents keyed by variant key, plus the original
/// `configs/` filename each key came from.
type ConfigVariants = (HashMap<String, String>, HashMap<String, String>);

impl CatalogResolver {
    /// Create a resolver with the project catalog directory, if any, above
    /// the compiled baseline.
    pub fn new(project_local: Option<PathBuf>) -> Self {
        Self {
            project_local,
            overlay: HashMap::new(),
            sources: Vec::new(),
            effigy: current_effigy_version(),
        }
    }

    /// Attach in-memory project fragments, keyed by fragment name.
    #[must_use]
    pub fn with_overlay(mut self, overlay: HashMap<String, CatalogFragment>) -> Self {
        self.overlay = overlay;
        self
    }

    /// Attach the pinned bundle's `catalog/` directory, below the project
    /// layer and above declared sources.
    #[must_use]
    pub fn with_bundle_catalog(mut self, root: Option<PathBuf>) -> Self {
        self.sources.retain(|source| source.declared.is_some());
        if let Some(root) = root {
            self.sources.insert(
                0,
                SourceDir {
                    declared: None,
                    root,
                },
            );
        }
        self
    }

    /// Append a declared source below the bundle and earlier declared
    /// sources. The handle must be a plain name that is not reserved.
    pub fn with_declared_source(mut self, name: &str, root: PathBuf) -> Result<Self, CatalogError> {
        validate_source_handle(name).map_err(|reason| CatalogError::InvalidSourceName {
            name: name.to_owned(),
            reason,
        })?;
        if self.sources.iter().any(|source| source.handle() == name) {
            return Err(CatalogError::InvalidSourceName {
                name: name.to_owned(),
                reason: "declared twice".to_owned(),
            });
        }
        self.sources.push(SourceDir {
            declared: Some(name.to_owned()),
            root,
        });
        Ok(self)
    }

    /// Check fragment requirements against `effigy` instead of the running
    /// release.
    #[must_use]
    pub fn with_effigy_version(mut self, effigy: Version) -> Self {
        self.effigy = effigy;
        self
    }

    /// Handles of every source, in precedence order.
    pub fn source_handles(&self) -> Vec<&str> {
        let mut handles = vec!["project"];
        handles.extend(self.sources.iter().map(SourceDir::handle));
        handles.push("baseline");
        handles
    }

    /// Resolve a fragment by name, or by `source/service` from one source.
    pub fn resolve(&self, name: &str) -> Result<CatalogFragment, CatalogError> {
        let (qualifier, service) = split_qualified(name);
        if !is_fragment_segment(service) {
            return Err(CatalogError::FragmentNotFound {
                name: name.to_owned(),
            });
        }
        let found = match qualifier {
            None => self.resolve_any(service)?,
            Some("project") => self.resolve_project(service)?,
            Some("baseline") => self.load_from_embedded(service).map(Some)?,
            Some(handle) => {
                let source = self
                    .sources
                    .iter()
                    .find(|source| source.handle() == handle)
                    .ok_or_else(|| CatalogError::UnknownSource {
                        name: name.to_owned(),
                        source_handle: handle.to_owned(),
                        known: self.source_handles().join(", "),
                    })?;
                self.resolve_in(source, service)?
            }
        };
        found.ok_or_else(|| CatalogError::FragmentNotFound {
            name: name.to_owned(),
        })
    }

    fn resolve_any(&self, service: &str) -> Result<Option<CatalogFragment>, CatalogError> {
        if let Some(fragment) = self.resolve_project(service)? {
            return Ok(Some(fragment));
        }
        for source in &self.sources {
            if let Some(fragment) = self.resolve_in(source, service)? {
                return Ok(Some(fragment));
            }
        }
        self.load_from_embedded(service).map(Some)
    }

    fn resolve_project(&self, service: &str) -> Result<Option<CatalogFragment>, CatalogError> {
        if let Some(ref dir) = self.project_local {
            let fragment_dir = dir.join(service);
            // A directory without `service.toml` is not a fragment (stray
            // dirs like `docs/`): it must not shadow a lower layer.
            if fragment_dir.join("service.toml").is_file() {
                return self
                    .load_from_dir(
                        service,
                        &fragment_dir,
                        FragmentSource::Project(fragment_dir.clone()),
                    )
                    .map(Some);
            }
        }
        Ok(self.overlay.get(service).cloned())
    }

    fn resolve_in(
        &self,
        source: &SourceDir,
        service: &str,
    ) -> Result<Option<CatalogFragment>, CatalogError> {
        let fragment_dir = source.root.join(service);
        if !fragment_dir.join("service.toml").is_file() {
            return Ok(None);
        }
        self.load_from_dir(service, &fragment_dir, source.source(fragment_dir.clone()))
            .map(Some)
    }

    /// List every resolvable fragment with the source that wins and the
    /// lower sources it shadows.
    pub fn list(&self) -> Vec<FragmentInfo> {
        fn record(seen: &mut HashMap<String, FragmentInfo>, name: &str, source: FragmentSource) {
            match seen.get_mut(name) {
                Some(info) => info.shadows.push(source),
                None => {
                    seen.insert(
                        name.to_owned(),
                        FragmentInfo {
                            name: name.to_owned(),
                            source,
                            shadows: Vec::new(),
                        },
                    );
                }
            }
        }
        let mut seen: HashMap<String, FragmentInfo> = HashMap::new();

        if let Some(ref dir) = self.project_local {
            for (name, path) in fragment_dirs(dir) {
                record(&mut seen, &name, FragmentSource::Project(path));
            }
        }
        // The overlay sits in the project layer, behind the project directory.
        let mut overlay = self.overlay.iter().collect::<Vec<_>>();
        overlay.sort_by(|a, b| a.0.cmp(b.0));
        for (name, fragment) in overlay {
            if !seen.contains_key(name) {
                record(&mut seen, name, fragment.source.clone());
            }
        }
        for source in &self.sources {
            for (name, path) in fragment_dirs(&source.root) {
                record(&mut seen, &name, source.source(path));
            }
        }
        let mut bundled = BundledCatalog::iter()
            .filter_map(|path| bundled_fragment_name_from_asset_path(&path).map(str::to_owned))
            .collect::<Vec<_>>();
        bundled.sort();
        bundled.dedup();
        for name in bundled {
            record(&mut seen, &name, FragmentSource::Baseline);
        }

        let mut infos: Vec<_> = seen.into_values().collect();
        infos.sort_by(|a, b| a.name.cmp(&b.name));
        infos
    }

    /// Build a fragment from its `service.toml` and compose template text,
    /// exactly as a directory holding those two files would load.
    pub fn fragment_from_sources(
        name: &str,
        service_toml: &str,
        compose_template: &str,
        source: FragmentSource,
    ) -> Result<CatalogFragment, CatalogError> {
        FragmentRequirements::parse(service_toml, name)?.check(
            name,
            source.handle(),
            &current_effigy_version(),
        )?;
        Ok(CatalogFragment {
            name: name.to_string(),
            schema: ServiceSchema::parse(service_toml, name)?,
            compose_template: compose_template.to_string(),
            dockerfile: None,
            config_variants: HashMap::new(),
            config_variant_filenames: HashMap::new(),
            param_variants: HashMap::new(),
            source,
        })
    }

    /// Load a fragment from a filesystem directory.
    fn load_from_dir(
        &self,
        name: &str,
        dir: &Path,
        source: FragmentSource,
    ) -> Result<CatalogFragment, CatalogError> {
        // service.toml (required)
        let service_toml_path = dir.join("service.toml");
        let service_toml = std::fs::read_to_string(&service_toml_path).map_err(|_| {
            CatalogError::MissingServiceToml {
                name: name.to_string(),
            }
        })?;
        FragmentRequirements::parse(&service_toml, name)?.check(
            name,
            source.handle(),
            &self.effigy,
        )?;
        let schema = ServiceSchema::parse(&service_toml, name)?;

        // compose.fragment.yml (required)
        let compose_path = dir.join("compose.fragment.yml");
        let compose_template = std::fs::read_to_string(&compose_path).map_err(|_| {
            CatalogError::MissingComposeFragment {
                name: name.to_string(),
            }
        })?;

        // Dockerfile (optional, but an unreadable or non-UTF-8 one is an
        // error: silently dropping it would render a different service).
        let dockerfile_path = dir.join("Dockerfile");
        let dockerfile = match std::fs::read_to_string(&dockerfile_path) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(CatalogError::Io(error)),
        };

        // Config variants (optional)
        let (config_variants, config_variant_filenames) =
            Self::load_config_variants_from_dir(&dir.join("configs"))?;
        let param_variants = Self::load_param_variants_from_dir(&dir.join("variants"), name)?;

        Ok(CatalogFragment {
            name: name.to_string(),
            schema,
            compose_template,
            dockerfile,
            config_variants,
            config_variant_filenames,
            param_variants,
            source,
        })
    }

    /// Load a fragment from the embedded compiled baseline.
    fn load_from_embedded(&self, name: &str) -> Result<CatalogFragment, CatalogError> {
        let service_toml_key = format!("{name}/service.toml");
        let compose_key = format!("{name}/compose.fragment.yml");
        let dockerfile_key = format!("{name}/Dockerfile");

        // service.toml (required)
        let service_toml_data = BundledCatalog::get(&service_toml_key).ok_or_else(|| {
            CatalogError::FragmentNotFound {
                name: name.to_string(),
            }
        })?;
        let service_toml = std::str::from_utf8(service_toml_data.data.as_ref()).map_err(|_| {
            CatalogError::InvalidServiceToml {
                name: name.to_string(),
                reason: "invalid UTF-8".to_string(),
            }
        })?;
        FragmentRequirements::parse(service_toml, name)?.check(name, "baseline", &self.effigy)?;
        let schema = ServiceSchema::parse(service_toml, name)?;

        // compose.fragment.yml (required)
        let compose_data = BundledCatalog::get(&compose_key).ok_or_else(|| {
            CatalogError::MissingComposeFragment {
                name: name.to_string(),
            }
        })?;
        let compose_template = std::str::from_utf8(compose_data.data.as_ref())
            .map_err(|_| CatalogError::TemplateRenderError {
                name: name.to_string(),
                reason: "invalid UTF-8 in compose fragment".to_string(),
            })?
            .to_string();

        // Dockerfile (optional, but a non-UTF-8 one is an error rather than
        // a silently dropped Dockerfile).
        let dockerfile = match BundledCatalog::get(&dockerfile_key) {
            Some(data) => Some(
                std::str::from_utf8(data.data.as_ref())
                    .map_err(|_| CatalogError::TemplateRenderError {
                        name: name.to_string(),
                        reason: "invalid UTF-8 in Dockerfile".to_string(),
                    })?
                    .to_string(),
            ),
            None => None,
        };

        // Config variants (optional) — scan embedded assets for configs/<name>/*
        let config_prefix = format!("{name}/configs/");
        let mut config_variants = HashMap::new();
        let mut config_variant_filenames = HashMap::new();
        for path in BundledCatalog::iter().filter(|path| path.starts_with(&config_prefix)) {
            let Some(filename) = path.strip_prefix(&config_prefix) else {
                continue;
            };
            let Some(data) = BundledCatalog::get(&path) else {
                continue;
            };
            let content = std::str::from_utf8(data.data.as_ref()).map_err(|_| {
                CatalogError::InvalidServiceToml {
                    name: name.to_string(),
                    reason: format!("invalid UTF-8 in config variant `{filename}`"),
                }
            })?;
            let key = config_variant_key(filename).to_string();
            config_variant_filenames.insert(key.clone(), filename.to_string());
            config_variants.insert(key, content.to_string());
        }
        let variants_prefix = format!("{name}/variants/");
        let mut param_variants = HashMap::new();
        for path in BundledCatalog::iter().filter(|path| path.starts_with(&variants_prefix)) {
            let Some(filename) = path.strip_prefix(&variants_prefix) else {
                continue;
            };
            // Only `.toml` presets are variants; anything else under
            // `variants/` (README, .DS_Store, …) is ignored.
            let Some(stem) = filename
                .strip_suffix(".toml")
                .filter(|stem| !stem.is_empty())
            else {
                continue;
            };
            let Some(data) = BundledCatalog::get(&path) else {
                continue;
            };
            let contents = std::str::from_utf8(data.data.as_ref()).map_err(|_| {
                CatalogError::InvalidServiceToml {
                    name: name.to_string(),
                    reason: format!("invalid UTF-8 in variant preset `{stem}`"),
                }
            })?;
            let parsed = Self::parse_param_variant(name, stem, contents)?;
            param_variants.insert(stem.to_string(), parsed);
        }

        Ok(CatalogFragment {
            name: name.to_string(),
            schema,
            compose_template,
            dockerfile,
            config_variants,
            config_variant_filenames,
            param_variants,
            source: FragmentSource::Baseline,
        })
    }

    /// Load config variants from a `configs/` directory. A missing
    /// directory is simply no variants; a present-but-unreadable or
    /// non-UTF-8 variant file is an error, never a silently dropped variant.
    fn load_config_variants_from_dir(configs_dir: &Path) -> Result<ConfigVariants, CatalogError> {
        let mut variants = HashMap::new();
        let mut filenames = HashMap::new();
        let entries = match std::fs::read_dir(configs_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok((variants, filenames));
            }
            Err(error) => return Err(CatalogError::Io(error)),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                if let Some(filename) = path.file_name().and_then(|s| s.to_str()) {
                    let key = config_variant_key(filename).to_string();
                    let content = std::fs::read_to_string(&path)?;
                    filenames.insert(key.clone(), filename.to_string());
                    variants.insert(key, content);
                }
            }
        }
        Ok((variants, filenames))
    }

    fn load_param_variants_from_dir(
        variants_dir: &Path,
        fragment_name: &str,
    ) -> Result<HashMap<String, HashMap<String, toml::Value>>, CatalogError> {
        let mut variants = HashMap::new();
        let entries = match std::fs::read_dir(variants_dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(variants),
            Err(error) => return Err(CatalogError::Io(error)),
        };
        for entry in entries {
            let path = entry?.path();
            if !path.is_file() {
                continue;
            }
            // Only `.toml` presets are variants; anything else under
            // `variants/` (README.md, .DS_Store, …) is ignored.
            if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let contents = std::fs::read_to_string(&path).map_err(|error| {
                CatalogError::InvalidServiceToml {
                    name: fragment_name.to_string(),
                    reason: format!(
                        "failed to read variant preset `{stem}` from {}: {error}",
                        path.display()
                    ),
                }
            })?;
            variants.insert(
                stem.to_string(),
                Self::parse_param_variant(fragment_name, stem, &contents)?,
            );
        }
        Ok(variants)
    }

    fn parse_param_variant(
        fragment_name: &str,
        variant_name: &str,
        contents: &str,
    ) -> Result<HashMap<String, toml::Value>, CatalogError> {
        let table = toml::from_str::<toml::Table>(contents).map_err(|error| {
            CatalogError::InvalidServiceToml {
                name: fragment_name.to_string(),
                reason: format!("invalid variant preset `{variant_name}`: {error}"),
            }
        })?;
        Ok(table
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect())
    }

    /// Extract a baseline fragment to a target directory for customization.
    ///
    /// Writes `service.toml`, `compose.fragment.yml`, optional `Dockerfile`,
    /// and any config variants to `<target_dir>/<fragment_name>/`. A
    /// `baseline/` qualifier is accepted; other sources are not extracted.
    ///
    /// Returns the path to the extracted fragment directory.
    pub fn extract(&self, name: &str, target_dir: &Path) -> Result<PathBuf, CatalogError> {
        let name = match split_qualified(name) {
            (None | Some("baseline"), service) if is_fragment_segment(service) => service,
            _ => {
                return Err(CatalogError::FragmentNotFound {
                    name: name.to_owned(),
                })
            }
        };
        // Always extract from the compiled baseline, regardless of overrides.
        let fragment = self.load_from_embedded(name)?;
        let fragment_dir = target_dir.join(name);

        std::fs::create_dir_all(&fragment_dir)?;

        // service.toml
        let service_toml_key = format!("{name}/service.toml");
        if let Some(data) = BundledCatalog::get(&service_toml_key) {
            std::fs::write(fragment_dir.join("service.toml"), data.data.as_ref())?;
        }

        // compose.fragment.yml
        std::fs::write(
            fragment_dir.join("compose.fragment.yml"),
            &fragment.compose_template,
        )?;

        // Dockerfile
        if let Some(ref dockerfile) = fragment.dockerfile {
            std::fs::write(fragment_dir.join("Dockerfile"), dockerfile)?;
        }

        // Config variants
        if !fragment.config_variants.is_empty() {
            let configs_dir = fragment_dir.join("configs");
            std::fs::create_dir_all(&configs_dir)?;
            for (variant_name, content) in &fragment.config_variants {
                let filename = fragment
                    .config_variant_filenames
                    .get(variant_name)
                    .cloned()
                    .unwrap_or_else(|| config_variant_filename(variant_name));
                std::fs::write(configs_dir.join(filename), content)?;
            }
        }

        if !fragment.param_variants.is_empty() {
            let variants_dir = fragment_dir.join("variants");
            std::fs::create_dir_all(&variants_dir)?;
            for (variant_name, params) in &fragment.param_variants {
                let encoded =
                    toml::to_string(params).map_err(|error| CatalogError::InvalidServiceToml {
                        name: name.to_string(),
                        reason: format!(
                            "failed to serialize extracted variant preset `{variant_name}`: {error}"
                        ),
                    })?;
                std::fs::write(variants_dir.join(format!("{variant_name}.toml")), encoded)?;
            }
        }

        Ok(fragment_dir)
    }
}

/// Summary info for a catalog fragment (for listing).
#[derive(Debug, Clone)]
pub struct FragmentInfo {
    /// Fragment name.
    pub name: String,
    /// The source that wins resolution.
    pub source: FragmentSource,
    /// Lower sources that also provide this name, in precedence order.
    pub shadows: Vec<FragmentSource>,
}

impl FragmentInfo {
    /// Qualified name selecting the winning source.
    pub fn qualified_name(&self) -> String {
        format!("{}/{}", self.source.handle(), self.name)
    }
}

/// Split `source/service` into its qualifier and service name.
pub fn split_qualified(name: &str) -> (Option<&str>, &str) {
    match name.split_once('/') {
        Some((source, service)) => (Some(source), service),
        None => (None, name),
    }
}

/// The unqualified service name, used wherever behaviour keys on a catalog
/// entry rather than on where it came from.
pub fn service_name(catalog: &str) -> &str {
    split_qualified(catalog).1
}

/// Whether a declared source handle is usable in qualified names.
pub fn validate_source_handle(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name != name.trim() {
        return Err("source names must be non-empty and trimmed".to_owned());
    }
    if name.contains('/') || name.contains(':') {
        return Err("source names must not contain '/' or ':'".to_owned());
    }
    if RESERVED_SOURCE_HANDLES.contains(&name) {
        return Err(format!(
            "`{name}` is reserved; reserved handles are {}",
            RESERVED_SOURCE_HANDLES.join(", ")
        ));
    }
    Ok(())
}

fn is_fragment_segment(name: &str) -> bool {
    let mut components = Path::new(name).components();
    !name.contains('/')
        && matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(_)), None)
        )
}

/// First-level directories of a source that hold a `service.toml`, sorted
/// by name. Stray directories (`docs/`, `scripts/`, …) are not fragments,
/// matching the embedded baseline, which lists only `<name>/service.toml`.
fn fragment_dirs(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut dirs = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !path.join("service.toml").is_file() {
                return None;
            }
            let name = path.file_name()?.to_str()?.to_owned();
            Some((name, path))
        })
        .collect::<Vec<_>>();
    dirs.sort();
    dirs
}

/// Derive the variant key from a `configs/` filename.
///
/// `.conf` is stripped as the default extension; non-`.conf` filenames such as
/// `my.cnf` keep their extension so embedded loading, directory loading, and
/// extraction round-trip consistently.
fn config_variant_key(filename: &str) -> &str {
    filename.strip_suffix(".conf").unwrap_or(filename)
}

/// Reconstruct the `configs/` filename for an extracted config variant key.
fn config_variant_filename(variant_name: &str) -> String {
    if Path::new(variant_name).extension().is_some() {
        variant_name.to_owned()
    } else {
        format!("{variant_name}.conf")
    }
}

/// Return the fragment name when `path` is a first-level bundled service
/// manifest (`<name>/service.toml`).
fn bundled_fragment_name_from_asset_path(path: &str) -> Option<&str> {
    let name = path.strip_suffix("/service.toml")?;
    if name.is_empty() || name.contains('/') {
        return None;
    }
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::{
        bundled_fragment_name_from_asset_path, config_variant_filename, config_variant_key,
        fragment_dirs, validate_source_handle, CatalogResolver, FragmentSource,
    };
    use crate::error::CatalogError;
    use std::path::Path;

    const MINIMAL_SERVICE_TOML: &str = "[service]\nname = \"svc\"\n";

    fn write_fragment(root: &Path, name: &str) -> std::path::PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).expect("fragment dir");
        std::fs::write(
            dir.join("service.toml"),
            MINIMAL_SERVICE_TOML.replace("svc", name),
        )
        .expect("service.toml");
        std::fs::write(dir.join("compose.fragment.yml"), "services: {}\n")
            .expect("compose fragment");
        dir
    }

    #[test]
    fn non_fragment_asset_paths_are_rejected() {
        // Every shape that must not resolve to a bundled fragment name:
        // root-level files, manifest-less directories, and service.toml
        // paths that are not first-level `<name>/service.toml`.
        for path in [
            "README.md",
            "compose.override.example.yml",
            "scratch/compose.fragment.yml",
            "scratch/Dockerfile",
            "scratch/configs/default.conf",
            "group/postgres/service.toml",
            "service.toml",
        ] {
            assert_eq!(
                bundled_fragment_name_from_asset_path(path),
                None,
                "{path:?} must not resolve to a fragment"
            );
        }
    }

    #[test]
    fn first_level_service_toml_is_the_fragment_name() {
        assert_eq!(
            bundled_fragment_name_from_asset_path("postgres/service.toml"),
            Some("postgres")
        );
        assert_eq!(
            bundled_fragment_name_from_asset_path("php-fpm/service.toml"),
            Some("php-fpm")
        );
    }

    #[test]
    fn non_conf_config_variants_round_trip_across_embedded_extract_and_dir_load() {
        assert_eq!(config_variant_key("default.conf"), "default");
        assert_eq!(config_variant_key("my.cnf"), "my.cnf");
        assert_eq!(config_variant_filename("default"), "default.conf");
        assert_eq!(config_variant_filename("my.cnf"), "my.cnf");

        let dir = tempfile::tempdir().expect("tempdir");
        let resolver = CatalogResolver::new(None);
        let embedded = resolver.resolve("mariadb").expect("embedded mariadb");
        assert!(embedded.config_variants.contains_key("default"));
        assert!(embedded.config_variants.contains_key("my.cnf"));

        let extracted_dir = resolver
            .extract("mariadb", dir.path())
            .expect("extract mariadb");
        assert!(extracted_dir.join("configs/default.conf").is_file());
        assert!(extracted_dir.join("configs/my.cnf").is_file());
        assert!(!extracted_dir.join("configs/my.cnf.conf").exists());

        let disk_resolver = CatalogResolver::new(Some(dir.path().to_path_buf()));
        let reloaded = disk_resolver
            .resolve("project/mariadb")
            .expect("disk mariadb");
        assert_eq!(reloaded.config_variants, embedded.config_variants);
        assert_eq!(
            reloaded.config_variant_filenames,
            embedded.config_variant_filenames
        );
        assert_eq!(
            reloaded.resolve_config_variant("my"),
            reloaded.resolve_config_variant("my.cnf")
        );
        assert_eq!(
            embedded.resolve_config_variant("my"),
            embedded.resolve_config_variant("my.cnf")
        );
    }

    #[test]
    fn resolve_config_variant_requires_unambiguous_stem_alias_and_prefers_exact_match() {
        let mut fragment = CatalogResolver::new(None)
            .resolve("mariadb")
            .expect("embedded mariadb");
        fragment.config_variants.clear();
        fragment.config_variant_filenames.clear();
        fragment
            .config_variants
            .insert("my.cnf".to_owned(), "cnf-body".to_owned());
        fragment
            .config_variant_filenames
            .insert("my.cnf".to_owned(), "my.cnf".to_owned());
        fragment
            .config_variants
            .insert("my.ini".to_owned(), "ini-body".to_owned());
        fragment
            .config_variant_filenames
            .insert("my.ini".to_owned(), "my.ini".to_owned());
        fragment
            .config_variants
            .insert("default.staging".to_owned(), "staging-body".to_owned());
        fragment.config_variant_filenames.insert(
            "default.staging".to_owned(),
            "default.staging.conf".to_owned(),
        );

        assert_eq!(fragment.resolve_config_variant("my.cnf"), Some("cnf-body"));
        assert_eq!(fragment.resolve_config_variant("my.ini"), Some("ini-body"));
        assert_eq!(
            fragment.resolve_config_variant("my"),
            None,
            "ambiguous stem selector across my.cnf and my.ini must be rejected"
        );
        assert_eq!(
            fragment.resolve_config_variant("default"),
            None,
            "dotted .conf filenames must not synthesize a stem alias"
        );
        assert_eq!(
            fragment.resolve_config_variant("default.staging"),
            Some("staging-body")
        );

        fragment
            .config_variants
            .insert("my".to_owned(), "conf-body".to_owned());
        fragment
            .config_variant_filenames
            .insert("my".to_owned(), "my.conf".to_owned());
        assert_eq!(
            fragment.resolve_config_variant("my"),
            Some("conf-body"),
            "exact match from my.conf must take precedence over stem aliases"
        );
    }

    #[test]
    fn stray_directories_without_service_toml_are_not_fragments() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        for stray in ["docs", "scripts"] {
            std::fs::create_dir_all(root.join(stray)).expect("stray dir");
        }
        write_fragment(root, "real");

        let names: Vec<_> = fragment_dirs(root)
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["real"], "only dirs holding service.toml list");

        let resolver = CatalogResolver::new(Some(root.to_path_buf()));
        let listed: Vec<_> = resolver
            .list()
            .into_iter()
            .map(|info| info.name)
            .collect::<Vec<_>>();
        assert!(!listed.contains(&"docs".to_owned()), "{listed:?}");
        assert!(!listed.contains(&"scripts".to_owned()), "{listed:?}");
        assert!(listed.contains(&"real".to_owned()), "{listed:?}");
    }

    #[test]
    fn stray_project_directory_does_not_shadow_the_baseline() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A manifest-less `postgres/` directory in the project catalog is
        // not a fragment, so resolution falls through to the baseline
        // instead of failing on the missing service.toml.
        std::fs::create_dir_all(dir.path().join("postgres")).expect("stray dir");

        let resolver = CatalogResolver::new(Some(dir.path().to_path_buf()));
        let fragment = resolver.resolve("postgres").expect("baseline postgres");
        assert!(
            matches!(fragment.source, FragmentSource::Baseline),
            "{:?}",
            fragment.source
        );
    }

    #[test]
    fn non_toml_files_in_variants_are_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fragment_dir = write_fragment(dir.path(), "svc");
        let variants = fragment_dir.join("variants");
        std::fs::create_dir_all(&variants).expect("variants dir");
        std::fs::write(variants.join("good.toml"), "key = \"value\"\n").expect("preset");
        // Each of these would fail a TOML parse if it were read as a preset.
        std::fs::write(variants.join("README.md"), "# not {{ toml\n").expect("readme");
        std::fs::write(variants.join(".DS_Store"), [0xff, 0xfe]).expect("ds store");
        std::fs::write(variants.join("notes.txt"), "not = [toml\n").expect("notes");

        let resolver = CatalogResolver::new(Some(dir.path().to_path_buf()));
        let fragment = resolver.resolve("project/svc").expect("project svc");
        assert_eq!(
            fragment.param_variants.keys().collect::<Vec<_>>(),
            ["good"],
            "only .toml presets load"
        );
    }

    #[test]
    fn unreadable_dockerfile_and_config_variant_are_errors_not_dropped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let with_dockerfile = write_fragment(dir.path(), "svc-a");
        std::fs::write(with_dockerfile.join("Dockerfile"), [0xff, 0xfe])
            .expect("invalid utf-8 dockerfile");
        let with_config = write_fragment(dir.path(), "svc-b");
        let configs = with_config.join("configs");
        std::fs::create_dir_all(&configs).expect("configs dir");
        std::fs::write(configs.join("default.conf"), [0xff, 0xfe])
            .expect("invalid utf-8 config variant");

        let resolver = CatalogResolver::new(Some(dir.path().to_path_buf()));
        let dockerfile_error = resolver.resolve("project/svc-a").unwrap_err();
        assert!(
            matches!(dockerfile_error, CatalogError::Io(_)),
            "{dockerfile_error:?}"
        );
        let config_error = resolver.resolve("project/svc-b").unwrap_err();
        assert!(
            matches!(config_error, CatalogError::Io(_)),
            "{config_error:?}"
        );
    }

    #[test]
    fn variants_directory_io_errors_are_not_silently_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fragment_dir = write_fragment(dir.path(), "svc");
        std::fs::write(fragment_dir.join("variants"), "not a directory")
            .expect("variants path file");

        let resolver = CatalogResolver::new(Some(dir.path().to_path_buf()));
        let error = resolver.resolve("project/svc").unwrap_err();
        assert!(matches!(error, CatalogError::Io(_)), "{error:?}");
    }

    #[test]
    fn fragment_from_sources_enforces_requirements() {
        let unmet = "[service]\nname = \"svc\"\n\n[requires]\neffigy = \">=999\"\nschema = 2\n";
        let error = CatalogResolver::fragment_from_sources(
            "svc",
            unmet,
            "services: {}\n",
            FragmentSource::Baseline,
        )
        .unwrap_err();
        assert!(
            matches!(error, CatalogError::UnsupportedFragment { .. }),
            "{error:?}"
        );

        let met = "[service]\nname = \"svc\"\n\n[requires]\neffigy = \">=0.1\"\nschema = 1\ncapabilities = [\"loopback-alias\"]\n";
        assert!(CatalogResolver::fragment_from_sources(
            "svc",
            met,
            "services: {}\n",
            FragmentSource::Baseline,
        )
        .is_ok());
    }

    #[test]
    fn validate_source_handle_error_wording_is_accurate() {
        assert_eq!(
            validate_source_handle(" acme").unwrap_err(),
            "source names must be non-empty and trimmed"
        );
    }
}
