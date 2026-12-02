use std::path::Path;

use effigy_core::data_loading::{parse_toml, read_utf8};
use effigy_manifest::config_sections::ManifestJsPackageManager;
use effigy_manifest::{load_task_manifest_with_inspection, LoadedCatalog, LoadedTaskManifest};
use effigy_routing::{default_alias, effective_manifest_paths, RoutingError};
use toml::Value;

use super::super::finding_templates::ManifestParseFinding;
use super::ManifestScanResult;
use crate::{check_id, remediation, DoctorError, DoctorState};

pub(super) fn collect_manifest_findings(
    resolved_root: &Path,
    state: &mut DoctorState,
) -> Result<ManifestScanResult, DoctorError> {
    let manifest_paths = match effective_manifest_paths(resolved_root) {
        Ok(paths) => paths,
        Err(RoutingError::Manifest(_)) => {
            vec![resolved_root.join(effigy_manifest::TASK_MANIFEST_FILE)]
        }
        Err(error) => return Err(error.into()),
    };
    let mut context = ScanContext::new(resolved_root, state);
    for manifest_path in &manifest_paths {
        context.process_manifest_path(manifest_path);
    }
    Ok(context.finish(manifest_paths))
}

struct ScanContext<'a, 'b> {
    resolved_root: &'a Path,
    state: &'b mut DoctorState,
    parsed_catalogs: Vec<LoadedCatalog>,
    preferred_js_pm: Option<ManifestJsPackageManager>,
    parse_ok_any: bool,
}

impl<'a, 'b> ScanContext<'a, 'b> {
    fn new(resolved_root: &'a Path, state: &'b mut DoctorState) -> Self {
        Self {
            resolved_root,
            state,
            parsed_catalogs: Vec::new(),
            preferred_js_pm: None,
            parse_ok_any: false,
        }
    }

    fn process_manifest_path(&mut self, manifest_path: &Path) {
        let Some(source) = self.read_manifest_source(manifest_path) else {
            return;
        };
        if !self.validate_manifest_syntax_and_schema(manifest_path, &source) {
            return;
        }
        let Some(loaded) = self.parse_manifest_strict(manifest_path) else {
            return;
        };
        self.capture_manifest_catalog(manifest_path, loaded);
    }

    fn read_manifest_source(&mut self, manifest_path: &Path) -> Option<String> {
        match read_utf8(manifest_path) {
            Ok(source) => Some(source),
            Err(error) => {
                self.push_manifest_parse_error(ManifestParseFinding::read_failure(
                    manifest_path,
                    error,
                ));
                None
            }
        }
    }

    fn validate_manifest_syntax_and_schema(&mut self, manifest_path: &Path, source: &str) -> bool {
        match parse_toml::<Value>(source) {
            Ok(raw) => {
                self.emit_grammar_diagnostics(manifest_path, &raw);
                true
            }
            Err(error) => {
                self.push_manifest_parse_error(ManifestParseFinding::toml_syntax_failure(
                    manifest_path,
                    error,
                ));
                false
            }
        }
    }

    /// Manifest shape findings come from the production grammar: doctor asks
    /// `effigy_manifest` about each table instead of keeping its own schema
    /// tables, so a key is reported here exactly when the loader refuses it.
    fn emit_grammar_diagnostics(&mut self, manifest_path: &Path, raw: &Value) {
        for diagnostic in effigy_manifest::diagnose_manifest_value(raw) {
            let evidence = if diagnostic.path.is_empty() {
                format!("{} {}", manifest_path.display(), diagnostic.message)
            } else {
                format!(
                    "{} has an invalid manifest shape at `{}`: {}",
                    manifest_path.display(),
                    diagnostic.path,
                    diagnostic.message
                )
            };
            self.state.add_check_error(
                check_id::MANIFEST_SCHEMA,
                evidence,
                remediation::MANIFEST_SCHEMA.to_owned(),
            );
        }
    }

    fn parse_manifest_strict(&mut self, manifest_path: &Path) -> Option<LoadedTaskManifest> {
        match load_task_manifest_with_inspection(manifest_path) {
            Ok(loaded) => {
                for field in &loaded.manifest.unknown_task_fields {
                    self.state.add_check_error(
                        check_id::MANIFEST_PARSE,
                        format!(
                            "{}: unknown field `{}` in [{}]",
                            manifest_path.display(),
                            field.field,
                            field.section
                        ),
                        "Check spelling or upgrade Effigy if this field requires a newer version."
                            .to_owned(),
                    );
                }
                Some(loaded)
            }
            Err(error) => {
                self.push_manifest_parse_error(ManifestParseFinding::strict_parse_failure(
                    manifest_path,
                    error,
                ));
                None
            }
        }
    }

    fn capture_manifest_catalog(&mut self, manifest_path: &Path, loaded: LoadedTaskManifest) {
        self.parse_ok_any = true;
        let catalog_root = manifest_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.resolved_root.to_path_buf());
        let alias = loaded
            .manifest_defined_catalog_alias()
            .map(str::to_owned)
            .unwrap_or_else(|| default_alias(&catalog_root, self.resolved_root));
        let manifest = loaded.manifest;
        if self.preferred_js_pm.is_none() {
            self.preferred_js_pm = manifest.package_manager.as_ref().and_then(|pm| pm.js);
        }
        let depth = catalog_root
            .strip_prefix(self.resolved_root)
            .map(|rel| rel.components().count())
            .unwrap_or(usize::MAX);

        self.parsed_catalogs.push(LoadedCatalog {
            alias,
            catalog_root,
            manifest_path: manifest_path.to_path_buf(),
            bundle_root: None,
            effective_digest: None,
            defer_run: manifest.defer.as_ref().map(|defer| defer.run.clone()),
            deferred_builtins: manifest
                .defer
                .as_ref()
                .map(|defer| defer.explicitly_deferred_builtins())
                .unwrap_or_default(),
            depth,
            manifest,
        });
    }

    fn push_manifest_parse_error(&mut self, finding: ManifestParseFinding) {
        finding.emit(self.state);
    }

    fn finish(self, manifest_paths: Vec<std::path::PathBuf>) -> ManifestScanResult {
        (
            manifest_paths,
            self.parsed_catalogs,
            self.preferred_js_pm,
            self.parse_ok_any,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::collect_manifest_findings;
    use crate::{check_id, DoctorState};

    fn schema_evidence(manifest: &str) -> Vec<String> {
        let root = tempfile::tempdir().expect("doctor fixture");
        std::fs::write(
            root.path().join(effigy_manifest::TASK_MANIFEST_FILE),
            manifest,
        )
        .expect("write manifest");
        let mut state = DoctorState::new();
        collect_manifest_findings(root.path(), &mut state).expect("scan manifest");
        state
            .findings
            .into_iter()
            .filter(|finding| finding.check_id == check_id::MANIFEST_SCHEMA)
            .map(|finding| finding.evidence)
            .collect()
    }

    /// Doctor and the published schema come from one model: no top-level table
    /// the schema lists is unknown to doctor, and an unlisted one is.
    #[test]
    fn doctor_knows_exactly_the_published_top_level_tables() {
        let schema = effigy_json_schema::project_manifest_schema().expect("published schema");
        let published = schema["properties"]
            .as_object()
            .expect("top-level properties");
        assert!(published.contains_key("tasks"), "{published:?}");

        let every_table = published
            .keys()
            .map(|key| format!("[{key}]\n"))
            .collect::<String>();
        let findings = schema_evidence(&every_table);
        // An empty table may still lack a required key, such as `defer.run`.
        assert!(
            findings
                .iter()
                .all(|finding| !finding.contains("unknown field")),
            "{findings:#?}"
        );

        let findings = schema_evidence("[unpublished]\n");
        assert_eq!(findings.len(), 1, "{findings:#?}");
        assert!(
            findings[0].contains("unknown field `unpublished`"),
            "{findings:#?}"
        );
    }
    #[test]
    fn unknown_fields_in_composed_task_tables_are_errors() {
        let root = tempfile::tempdir().expect("doctor fixture");
        std::fs::write(root.path().join("effigy.toml"), "[task_defaults]\nfuture = true\n[tasks.build]\nrun = 'true'\nplatfrom = 'x'\n[test.suites.unit]\nrun = 'true'\nfuture = true\n").expect("write manifest");
        let mut state = DoctorState::new();
        collect_manifest_findings(root.path(), &mut state).expect("scan manifest");
        for section in ["task_defaults", "tasks.build", "test.suites.unit"] {
            assert!(
                state
                    .findings
                    .iter()
                    .any(|f| f.severity == crate::DoctorSeverity::Error
                        && f.evidence.contains(section)
                        && f.evidence.contains("unknown field")),
                "missing {section}: {:?}",
                state.findings
            );
        }
    }
}
