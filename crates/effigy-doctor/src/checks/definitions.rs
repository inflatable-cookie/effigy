use std::path::Path;
use std::time::Instant;

use super::catalog_checks::{
    run_environment_tools_check, run_manifest_conflicts_check, run_task_references_check,
};
use super::source_checks::{run_bundle_compatibility_check, run_pinned_source_drift_check};
use crate::progress::{ScanLabel, DUPLICATE_BLOCKS, GOD_FILES, HEALTH_TASK};
use crate::{manifest_snapshot::ManifestSnapshot, DoctorState};

pub(super) struct DoctorCheckContext<'a> {
    pub(super) resolved_root: &'a Path,
    pub(super) manifest: &'a ManifestSnapshot,
    pub(super) deadline: Option<Instant>,
}

impl<'a> DoctorCheckContext<'a> {
    pub(super) fn new(
        resolved_root: &'a Path,
        manifest: &'a ManifestSnapshot,
        deadline: Option<Instant>,
    ) -> Self {
        Self {
            resolved_root,
            manifest,
            deadline,
        }
    }
}

pub(super) type DoctorCheckFn = fn(&DoctorCheckContext<'_>, &mut DoctorState);

#[derive(Clone, Copy)]
pub(super) struct DoctorCheckDefinition {
    pub(super) name: &'static str,
    pub(super) progress_label: Option<ScanLabel>,
    pub(super) run: DoctorCheckFn,
}

const STRUCTURAL_CHECKS: [DoctorCheckDefinition; 5] = [
    DoctorCheckDefinition {
        name: "manifest_conflicts",
        progress_label: None,
        run: run_manifest_conflicts_check,
    },
    DoctorCheckDefinition {
        name: "environment_tools",
        progress_label: None,
        run: run_environment_tools_check,
    },
    DoctorCheckDefinition {
        name: "task_references",
        progress_label: None,
        run: run_task_references_check,
    },
    DoctorCheckDefinition {
        name: "pinned_sources",
        progress_label: None,
        run: run_pinned_source_drift_check,
    },
    DoctorCheckDefinition {
        name: "bundle_compatibility",
        progress_label: None,
        run: run_bundle_compatibility_check,
    },
];

/// A deep check's name and progress step. The deep scan and the health task
/// run from `deep_inventory` and `HealthStep`, not from a function here.
#[derive(Clone, Copy)]
pub(super) struct DeepCheckDefinition {
    pub(super) name: &'static str,
    pub(super) progress_label: ScanLabel,
}

const DEEP_CHECKS: [DeepCheckDefinition; 3] = [
    DeepCheckDefinition {
        name: "god_files",
        progress_label: GOD_FILES,
    },
    DeepCheckDefinition {
        name: "duplicate_blocks",
        progress_label: DUPLICATE_BLOCKS,
    },
    DeepCheckDefinition {
        name: "health_task",
        progress_label: HEALTH_TASK,
    },
];

pub(super) fn structural_check_definitions() -> &'static [DoctorCheckDefinition] {
    &STRUCTURAL_CHECKS
}

pub(super) fn deep_check_definitions() -> &'static [DeepCheckDefinition] {
    &DEEP_CHECKS
}

#[cfg(test)]
pub(super) fn doctor_check_definitions() -> Vec<(&'static str, Option<ScanLabel>)> {
    STRUCTURAL_CHECKS
        .iter()
        .map(|check| (check.name, check.progress_label))
        .chain(
            DEEP_CHECKS
                .iter()
                .map(|check| (check.name, Some(check.progress_label))),
        )
        .collect()
}
