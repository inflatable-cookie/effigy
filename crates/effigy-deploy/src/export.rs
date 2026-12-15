use std::path::Path;

use serde_json::json;

use super::config::load_deploy_config;
use super::model::derive::derive_deploy_model_from_config;
use super::model::production::reserved_local_domains;
use super::model::*;
use super::provider::context::{build_provider_context, DeployProviderContextRequest};
use super::provider::phase::{run_provider_export, DeployScriptRunner};
use super::provider::{resolve_provider_package, DeployProviderFetch};
use crate::DeployError;

pub(super) fn run_deploy_export(
    repo_root: &Path,
    provider: String,
    env: Option<&str>,
    path: &Path,
    plan: bool,
    output_json: bool,
    script_runner: &dyn DeployScriptRunner,
) -> Result<String, DeployError> {
    let config = load_deploy_config(repo_root)?;
    let resolved_env = config.resolve_environment(env)?;
    // Reuse the config loaded above instead of loading the manifest twice.
    let model = derive_deploy_model_from_config(repo_root, &config, resolved_env.name.as_deref())?;
    let provider_name = provider.as_str();

    if let Some(env_config) = resolved_env.config.as_ref() {
        let env_provider = env_config.provider.adapter();
        if env_provider != provider_name {
            return Err(DeployError::task_invocation(format!(
                "deploy environment `{}` is configured for provider `{env_provider}`, not `{provider_name}`",
                resolved_env.name_or_unscoped()
            )));
        }
    }

    // A production export must not describe local-only hosts. The model records
    // this as an error warning; the export refuses outright.
    if model.environment_state.as_deref() == Some("production") {
        let reserved = reserved_local_domains(&model.domains, &model.services);
        if !reserved.is_empty() {
            return Err(DeployError::task_invocation(format!(
                "deploy export refused: production environment `{}` declares reserved local domains {}; declare provider-managed hosts under `[deploy.{}.model]`",
                resolved_env.name_or_unscoped(),
                reserved
                    .iter()
                    .map(|(_, host)| host.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                resolved_env.name_or_unscoped()
            )));
        }
    }

    // A preview is an offline operation: it reuses the provider cache and never
    // reaches the network. A real export refreshes the cache when needed.
    let fetch = if plan {
        DeployProviderFetch::Offline
    } else {
        DeployProviderFetch::Online
    };
    let package = resolve_provider_package(repo_root, provider_name, &config.providers, fetch)?
        .ok_or_else(|| {
            DeployError::task_invocation(format!(
                "deploy provider `{provider_name}` is not configured under `[deploy.providers]`"
            ))
        })?;

    let (provider_context, provider_project, state, code_ref, release_policy, artifact_policy) =
        match resolved_env.config.as_ref() {
            Some(env_config) => (
                env_config.provider.config_value(),
                env_config.provider_project.clone(),
                env_config.state.clone(),
                env_config.code_ref.clone(),
                env_config.release_policy.as_str().to_owned(),
                env_config.artifact_policy.as_str().to_owned(),
            ),
            None => (
                json!({ "adapter": provider_name }),
                None,
                None,
                String::new(),
                String::new(),
                String::new(),
            ),
        };

    let context = build_provider_context(DeployProviderContextRequest {
        phase: "export",
        env: resolved_env.name_or_unscoped(),
        provider: provider_context,
        provider_project: provider_project.as_deref(),
        package: &package,
        state: state.as_deref(),
        code_ref: &code_ref,
        release_policy: &release_policy,
        artifact_policy: &artifact_policy,
        model: &model,
        export_path: Some(path),
        plan,
    })?;

    let report = run_provider_export(
        repo_root,
        provider_name,
        &package,
        context,
        plan,
        script_runner,
    )?;

    let mut warnings = collect_model_warnings(&model);
    for warning in package.warnings.iter() {
        warnings.push(DeployWarning {
            code: "provider-source-warning".to_owned(),
            scope: "export".to_owned(),
            target: Some(provider_name.to_owned()),
            message: warning.clone(),
            severity: "warn".to_owned(),
        });
    }
    for warning in report.warnings {
        warnings.push(DeployWarning {
            code: "provider-warning".to_owned(),
            scope: "export".to_owned(),
            target: None,
            message: warning,
            severity: "warn".to_owned(),
        });
    }

    let file_paths = report.files;

    if output_json {
        return serde_json::to_string_pretty(&DeployExportResult {
            schema: "effigy.deploy.export.v1".to_owned(),
            schema_version: 1,
            provider: provider_name.to_owned(),
            environment: model.environment.clone(),
            environment_state: model.environment_state.clone(),
            plan,
            path: path.display().to_string(),
            provider_provenance: package.provenance.clone(),
            files: file_paths,
            warnings,
        })
        .map_err(|error| {
            DeployError::task_invocation(format!("failed to encode deploy export result: {error}"))
        });
    }

    let scope = match model.environment.as_deref() {
        Some(environment) => format!("environment `{environment}`"),
        None => "the shared deployment model".to_owned(),
    };
    let mut lines = vec![if plan {
        format!(
            "[deploy] planned {provider_name} export for {scope} to {}",
            path.display()
        )
    } else {
        format!(
            "[deploy] exported {provider_name} files for {scope} to {}",
            path.display()
        )
    }];
    lines.push(String::new());
    lines.push(format!("Files ({})", file_paths.len()));
    lines.extend(file_paths.iter().map(|file| format!("- {file}")));
    if !warnings.is_empty() {
        lines.push(String::new());
        lines.push(format!("Warnings ({})", warnings.len()));
        lines.extend(
            warnings
                .into_iter()
                .map(|warning| format!("- [{}] {}", warning.code, warning.message)),
        );
    }
    Ok(lines.join("\n"))
}
