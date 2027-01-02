use crate::DoctorSeverity;

pub(crate) trait DoctorIntegratedScanResult {
    type Finding: DoctorIntegratedScanFinding;

    fn into_findings(self) -> Vec<Self::Finding>;
}

pub(crate) trait DoctorIntegratedScanFinding {
    fn doctor_severity(&self) -> DoctorSeverity;
    fn doctor_evidence(&self) -> String;
}
