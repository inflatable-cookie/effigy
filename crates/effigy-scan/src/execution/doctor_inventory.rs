use std::path::{Path, PathBuf};
use std::time::Instant;

use super::duplicate_blocks::run_duplicate_block_scan_single;
use super::file_scans::run_god_file_scan_single;
use super::{ScanError, ScanLimits};
use crate::model::*;

#[derive(Debug, Clone)]
pub struct DoctorScanInventoryOptions {
    pub god_files: GodFileScanOptions,
    pub duplicate_blocks: DuplicateBlockScanOptions,
}

#[derive(Debug, Clone)]
pub struct DoctorScanInventoryResult {
    pub god_files: Option<GodFileScanResult>,
    pub duplicate_blocks: Option<DuplicateBlockScanResult>,
}

/// Runs the enabled scanners over one scope through the same code as the
/// standalone scan commands. Doctor adds its deadline, reads non-UTF-8 files as
/// empty text instead of refusing them, and gives the enabled scanners one
/// gitignore posture: honoured only when every enabled scanner honours it.
pub fn run_doctor_scan_inventory(
    scope_root: &Path,
    pruned_roots: &[PathBuf],
    options: &DoctorScanInventoryOptions,
    deadline: Option<Instant>,
) -> Result<DoctorScanInventoryResult, ScanError> {
    let limits = ScanLimits {
        deadline,
        binary_as_empty: true,
    };
    let respect_gitignore = [
        (
            options.god_files.doctor_enabled,
            options.god_files.respect_gitignore,
        ),
        (
            options.duplicate_blocks.doctor_enabled,
            options.duplicate_blocks.respect_gitignore,
        ),
    ]
    .into_iter()
    .all(|(enabled, posture)| !enabled || posture);

    let god_files = options
        .god_files
        .doctor_enabled
        .then(|| {
            let options = GodFileScanOptions {
                respect_gitignore,
                ..options.god_files.clone()
            };
            run_god_file_scan_single(scope_root, pruned_roots, &options, limits)
        })
        .transpose()?;
    let duplicate_blocks = options
        .duplicate_blocks
        .doctor_enabled
        .then(|| {
            let options = DuplicateBlockScanOptions {
                respect_gitignore,
                ..options.duplicate_blocks.clone()
            };
            run_duplicate_block_scan_single(scope_root, pruned_roots, &options, limits)
        })
        .transpose()?;
    limits.ensure_budget()?;

    Ok(DoctorScanInventoryResult {
        god_files,
        duplicate_blocks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> DoctorScanInventoryOptions {
        DoctorScanInventoryOptions {
            god_files: GodFileScanOptions::default(),
            duplicate_blocks: DuplicateBlockScanOptions {
                doctor_enabled: true,
                ..DuplicateBlockScanOptions::default()
            },
        }
    }

    #[test]
    fn pruned_sibling_is_not_observed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let sibling = root.join("apps/sibling");
        std::fs::create_dir_all(&sibling).expect("sibling");
        std::fs::write(root.join("main.rs"), "fn main() {}\n").expect("root source");
        std::fs::write(sibling.join("secret.rs"), "fn sibling() {}\n").expect("sibling source");
        let options = options();

        let result =
            run_doctor_scan_inventory(root, std::slice::from_ref(&sibling), &options, None)
                .expect("root inventory");
        assert_eq!(result.god_files.expect("god files").scanned_files, 1);
    }

    #[test]
    fn expired_deadline_stops_the_inventory() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::write(root.join("main.rs"), "fn main() {}\n").expect("source");
        let options = options();
        let error = run_doctor_scan_inventory(root, &[], &options, Some(Instant::now()))
            .expect_err("deadline should fail");
        assert!(error.is_budget_exhausted(), "{error}");
        assert!(error.to_string().contains("budget exhausted"));
    }

    #[test]
    fn non_utf8_file_is_binary_not_a_refusal() {
        // The standalone scans refuse a non-UTF-8 code file; doctor reads it as
        // empty text so one odd file cannot hide every other finding.
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        std::fs::write(root.join("binary.rs"), [0xff, 0xfe, 0x62]).expect("write");
        let options = options();

        let result =
            run_doctor_scan_inventory(root, &[], &options, None).expect("doctor inventory");
        assert!(result.god_files.expect("god files").findings.is_empty());
        let standalone =
            run_god_file_scan_single(root, &[], &options.god_files, ScanLimits::default())
                .expect_err("the standalone scan refuses non-UTF-8 contents");
        assert!(matches!(standalone, ScanError::NonUtf8Contents { .. }));
    }
}
