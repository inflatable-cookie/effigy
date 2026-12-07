use std::sync::OnceLock;

use effigy_core::build_info::{stale_repo_local_install, StaleLocalInstall};
use effigy_core::path_error_text::{
    failed_to_parse_path, failed_to_read_path, failed_to_render_path,
    strict_manifest_parse_failed_in_path,
};
use effigy_manifest::ManifestError;
use effigy_ui::human::{bound_text, RELAY_MAX_BYTES};
use effigy_ui::HumanError;

/// Boxed payload for structured JSON deploy failures to keep `DeployError` small.
#[derive(Debug)]
pub struct StructuredDeployFailure {
    pub payload: serde_json::Value,
    pub pretty: bool,
    pub human: HumanError,
    rendered: OnceLock<String>,
}

/// Error type for deploy model derivation, provider resolution, and deploy commands.
#[derive(Debug)]
pub enum DeployError {
    TaskInvocation(String),
    Manifest {
        error: ManifestError,
        stale_local_install: Option<Box<StaleLocalInstall>>,
    },
    StructuredJson(Box<StructuredDeployFailure>),
}

impl DeployError {
    /// Construct a plain invocation or validation error message.
    pub fn task_invocation(message: impl Into<String>) -> Self {
        Self::TaskInvocation(message.into())
    }

    /// Construct a structured JSON failure with its paired human error facts.
    pub fn structured_json(payload: serde_json::Value, pretty: bool, human: HumanError) -> Self {
        Self::StructuredJson(Box::new(StructuredDeployFailure {
            payload,
            pretty,
            human,
            rendered: OnceLock::new(),
        }))
    }

    /// Return the pre-rendered JSON payload for structured failures, if any.
    pub fn rendered_output(&self) -> Option<&str> {
        match self {
            Self::StructuredJson(failure) => {
                let text = failure.rendered.get_or_init(|| {
                    if failure.pretty {
                        serde_json::to_string_pretty(&failure.payload)
                    } else {
                        serde_json::to_string(&failure.payload)
                    }
                    .expect("JSON value encodes")
                });
                (!text.trim().is_empty()).then_some(text.as_str())
            }
            _ => None,
        }
    }

    /// Lift this failure into structured human-readable error facts.
    pub fn human_error(&self) -> HumanError {
        match self {
            Self::StructuredJson(failure) => failure.human.clone(),
            Self::TaskInvocation(message) => human_error_from_display(message),
            Self::Manifest { .. } => human_error_from_display(&self.to_string()),
        }
    }
}

impl std::fmt::Display for DeployError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TaskInvocation(message) => write!(f, "{message}"),
            Self::Manifest {
                error,
                stale_local_install,
            } => fmt_manifest_error(error, stale_local_install.as_deref(), f),
            Self::StructuredJson(_) => write!(f, "command failed (json output available)"),
        }
    }
}

impl std::error::Error for DeployError {}

impl From<ManifestError> for DeployError {
    fn from(error: ManifestError) -> Self {
        let stale_local_install = match &error {
            ManifestError::Parse { path, .. } => stale_repo_local_install(path).map(Box::new),
            ManifestError::Read { .. }
            | ManifestError::Compose { .. }
            | ManifestError::Render { .. } => None,
        };
        Self::Manifest {
            error,
            stale_local_install,
        }
    }
}

fn fmt_manifest_error(
    error: &ManifestError,
    stale_local_install: Option<&StaleLocalInstall>,
    f: &mut std::fmt::Formatter<'_>,
) -> std::fmt::Result {
    match error {
        ManifestError::Read { path, error } => write!(f, "{}", failed_to_read_path(path, error)),
        ManifestError::Parse { path, error } => {
            write!(f, "{}", failed_to_parse_path(path, error))?;
            if let Some(stale) = stale_local_install {
                write!(f, "\n\n{}", stale.behind_checkout_notice())?;
            }
            Ok(())
        }
        ManifestError::Compose { path, detail } => {
            write!(f, "{}", strict_manifest_parse_failed_in_path(path, detail))
        }
        ManifestError::Render { path, detail } => {
            write!(f, "{}", failed_to_render_path(path, detail))
        }
    }
}

fn human_error_from_display(rendered: &str) -> HumanError {
    let mut lines = rendered.lines();
    let first = lines.next();
    let raw_what_failed = first
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .unwrap_or("the command failed");
    let what_failed = raw_what_failed
        .strip_prefix("[error]")
        .map(str::trim_start)
        .filter(|line| !line.is_empty())
        .unwrap_or(raw_what_failed);
    let mut error = HumanError::new(bound_text(what_failed, RELAY_MAX_BYTES));
    for line in lines.map(str::trim).filter(|line| !line.is_empty()) {
        match line.strip_prefix("next:") {
            Some(action) => error = error.next_action(action.trim()),
            None => {
                let mut cleaned = line;
                while let Some(rest) = cleaned.strip_prefix("cause:") {
                    cleaned = rest.trim_start();
                }
                if !cleaned.is_empty() {
                    error = error.evidence(cleaned);
                }
            }
        }
    }
    error
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use effigy_core::build_info::StaleLocalInstall;
    use effigy_manifest::ManifestError;

    use super::DeployError;

    #[test]
    fn manifest_compose_error_formats_with_runner_strict_parse_prefix() {
        let error = DeployError::from(ManifestError::Compose {
            path: Path::new("/repo/effigy.toml").to_path_buf(),
            detail: "unknown field `bogus`".to_owned(),
        });
        assert_eq!(
            error.to_string(),
            "strict manifest parse failed in /repo/effigy.toml: unknown field `bogus`"
        );
    }

    #[test]
    fn manifest_parse_error_with_stale_install_includes_checkout_notice() {
        let parse_error = toml::from_str::<toml::Value>("unknown =").expect_err("invalid toml");
        let error = DeployError::Manifest {
            error: ManifestError::Parse {
                path: Path::new("/repo/effigy.toml").to_path_buf(),
                error: parse_error,
            },
            stale_local_install: Some(Box::new(StaleLocalInstall {
                executable: Path::new("/repo/.local-install/bin/effigy").to_path_buf(),
                repo_root: Path::new("/repo").to_path_buf(),
                installed_identity: "v0.12.1+local.abc1234".to_owned(),
                current_identity: "v0.12.1+local.def5678".to_owned(),
            })),
        };
        let rendered = error.to_string();
        assert!(
            rendered.starts_with("failed to parse /repo/effigy.toml:"),
            "{rendered}"
        );
        assert!(
            rendered.contains("repository-local install is behind this checkout: /repo/.local-install/bin/effigy records v0.12.1+local.abc1234, but /repo is at v0.12.1+local.def5678"),
            "{rendered}"
        );
        assert!(
            rendered.contains("cargo run --bin effigy -- install:local"),
            "{rendered}"
        );
    }
}
