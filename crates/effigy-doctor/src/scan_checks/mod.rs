use crate::DoctorSeverity;
use effigy_scan::{
    DuplicateBlockFinding, DuplicateBlockScanResult, DuplicateBlockSeverity, GodFileFinding,
    GodFileScanResult, GodFileSeverity,
};

pub(crate) mod core;
mod findings;
mod integration;
