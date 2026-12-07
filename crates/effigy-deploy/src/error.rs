use std::sync::OnceLock;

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
    Manifest(ManifestError),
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
            Self::Manifest(error) => human_error_from_display(&error.to_string()),
        }
    }
}

impl std::fmt::Display for DeployError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TaskInvocation(message) => write!(f, "{message}"),
            Self::Manifest(error) => write!(f, "{error}"),
            Self::StructuredJson(_) => write!(f, "command failed (json output available)"),
        }
    }
}

impl std::error::Error for DeployError {}

impl From<ManifestError> for DeployError {
    fn from(value: ManifestError) -> Self {
        Self::Manifest(value)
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
