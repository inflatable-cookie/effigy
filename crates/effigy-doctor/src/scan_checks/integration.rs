use super::core::DoctorIntegratedScanResult;
use super::*;

impl DoctorIntegratedScanResult for GodFileScanResult {
    type Finding = GodFileFinding;

    fn into_findings(self) -> Vec<Self::Finding> {
        self.findings
    }
}

impl DoctorIntegratedScanResult for DuplicateBlockScanResult {
    type Finding = DuplicateBlockFinding;

    fn into_findings(self) -> Vec<Self::Finding> {
        self.findings
    }
}
