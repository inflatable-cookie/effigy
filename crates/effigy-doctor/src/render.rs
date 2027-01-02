#[path = "render/contracts.rs"]
mod contracts;
#[path = "render/json_output.rs"]
mod json_output;
#[path = "render/scan_reports.rs"]
mod scan_reports;
#[path = "render/section_output.rs"]
mod section_output;
#[path = "render/shared_contracts.rs"]
pub(crate) mod shared_contracts;
#[path = "render/text.rs"]
mod text;

use crate::DoctorError;
use crate::DoctorReport;

/// Reports show sections at warning severity and above.
pub(crate) fn renders_section(section: &crate::DoctorFindingSection) -> bool {
    section.severity != crate::DoctorSeverity::Info
}

pub(super) fn render_text(report: &DoctorReport, verbose: bool) -> Result<String, DoctorError> {
    text::render_text(report, verbose)
}

pub(super) fn render_json(report: &DoctorReport) -> Result<String, DoctorError> {
    json_output::render_json(report)
}
