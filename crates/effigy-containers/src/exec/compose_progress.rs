//! Effigy's progress formatting adapter over [`barge_containers::compose::parse_progress`].
//!
//! `barge_containers::compose` owns parsing Compose and nerdctl progress lines
//! into [`ProgressEvent`]. This module adds Effigy's live-step labels and
//! completion summaries ([`ComposeStepEventExt`]) so a terminal shows
//! `creating web` / `started web` while Compose runs.

pub use barge_containers::compose::{
    parse_progress, parse_progress as parse_compose_step_event, ProgressEvent as ComposeStepEvent,
    ProgressEvent, ProgressKind,
};

/// Effigy presentation helpers over [`barge_containers::compose::ProgressEvent`].
pub trait ComposeStepEventExt {
    /// The image, container or service the runtime named.
    fn subject(&self) -> &str;
    /// What is happening now, in words: `creating web`.
    fn label(&self, project: &str) -> String;
    /// The finished step's summary, once the runtime reports the past tense.
    fn done_summary(&self, project: &str) -> Option<String>;
    /// Whether this event ends the work it names.
    fn is_final(&self) -> bool;
    /// Whether this event is part of a teardown rather than an activation.
    fn is_teardown(&self) -> bool;
}

impl ComposeStepEventExt for ProgressEvent {
    fn subject(&self) -> &str {
        &self.subject
    }

    fn label(&self, project: &str) -> String {
        let service = self.service(project);
        match self.kind {
            ProgressKind::EnsuringImage | ProgressKind::Pulling | ProgressKind::Pulled => {
                format!("pulling {}", image_label(&self.subject))
            }
            ProgressKind::Building | ProgressKind::Built => format!("building {service}"),
            ProgressKind::Creating | ProgressKind::Created => format!("creating {service}"),
            ProgressKind::Recreating | ProgressKind::Recreated => {
                format!("recreating {service}")
            }
            ProgressKind::Starting | ProgressKind::Started => format!("starting {service}"),
            ProgressKind::Stopping | ProgressKind::Stopped => format!("stopping {service}"),
            ProgressKind::Removing | ProgressKind::Removed => format!("removing {service}"),
            _ => format!("updating {service}"),
        }
    }

    fn done_summary(&self, project: &str) -> Option<String> {
        let service = self.service(project);
        let summary = match self.kind {
            ProgressKind::Pulled => format!("pulled {}", image_label(&self.subject)),
            ProgressKind::Built => format!("built {service}"),
            ProgressKind::Started => format!("started {service}"),
            ProgressKind::Removed => format!("removed {service}"),
            ProgressKind::Recreated => format!("recreated {service}"),
            ProgressKind::EnsuringImage
            | ProgressKind::Pulling
            | ProgressKind::Building
            | ProgressKind::Creating
            | ProgressKind::Created
            | ProgressKind::Recreating
            | ProgressKind::Starting
            | ProgressKind::Stopping
            | ProgressKind::Stopped
            | ProgressKind::Removing
            | _ => return None,
        };
        Some(summary)
    }

    fn is_final(&self) -> bool {
        self.kind.is_final()
    }

    fn is_teardown(&self) -> bool {
        self.kind.is_teardown()
    }
}

/// The label for an image reference: the repository name without a registry
/// host, so `docker.io/library/postgres:16` reads as `postgres:16`.
fn image_label(image: &str) -> String {
    let without_host = match image.split_once('/') {
        Some((first, rest)) if first.contains('.') || first.contains(':') => rest,
        _ => image,
    };
    without_host
        .strip_prefix("library/")
        .unwrap_or(without_host)
        .to_owned()
}

/// Reduce a runtime container name to the Compose service that owns it.
///
/// Delegates to [`ProgressEvent::service`] so Effigy and Barge share one
/// project-prefix/index rule.
pub fn service_from_container_name(project: &str, container: &str) -> String {
    let container = container.trim();
    match parse_progress(&format!("Container {container} Started")) {
        Some(event) => event.service(project).to_owned(),
        None => container.to_owned(),
    }
}

#[cfg(test)]
#[path = "compose_progress/tests.rs"]
mod tests;
