//! Bounded, read-only observation. Probe custody never opens state or a journal.
mod guard;
mod io;
mod process;
#[cfg(all(test, feature = "fault-injection"))]
mod tests;

use crate::ctx::ObserveContext;
use crate::observe::{Evidence, UnknownReason};
#[cfg(all(test, feature = "fault-injection"))]
pub(crate) use guard::GRACE;
pub use guard::{internal_entry, ProbeRuntime};
pub use io::{ObservationTarget, ProbeIo};
pub use process::{ProbeCommand, ProbeOutput};

fn evidence() -> Evidence {
    Evidence::new("kernel read-only probe".into(), None).expect("fixed source")
}
fn failure(error: std::io::Error) -> UnknownReason {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => UnknownReason::PermissionDenied,
        std::io::ErrorKind::NotFound => UnknownReason::ToolUnavailable("probe executable".into()),
        std::io::ErrorKind::TimedOut => UnknownReason::TimedOut {
            phase: "probe".into(),
        },
        _ => UnknownReason::Inconsistent(error.to_string()),
    }
}
fn check(cx: &ObserveContext, phase: &str) -> Result<(), UnknownReason> {
    cx.check(phase).map_err(|interrupt| match interrupt {
        crate::ctx::Interrupt::TimedOut { phase, .. } => UnknownReason::TimedOut { phase },
        other => UnknownReason::Inconsistent(format!("{other:?}")),
    })
}
