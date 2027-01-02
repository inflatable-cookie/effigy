use std::path::{Path, PathBuf};

use super::super::model::{
    DuplicateBlockFinding, DuplicateBlockLocation, DuplicateBlockScanOptions,
    DuplicateBlockScanResult, DuplicateBlockSeverity,
};
use super::super::support::{
    classify_duplicate_block_severity, duplicate_block_severity_rank, is_generated_artifact,
    is_literal_only_block, normalized_code_lines, rebase_finding_path, should_skip_path,
    trim_snippet, NormalizedCodeLine,
};
use super::{
    analyze_text_scan_files, run_workspace_scan, ScanError, ScanLimits, ScanWorkspaceCounts,
    WorkspaceScan,
};

pub(super) mod engine;

pub(super) use engine::{candidate_block_count, detect_duplicate_blocks, DuplicateBlockFile};

pub fn run_duplicate_block_scan_workspace(
    target_root: &Path,
    scan_roots: &[PathBuf],
    options: &DuplicateBlockScanOptions,
) -> Result<DuplicateBlockScanResult, ScanError> {
    run_workspace_scan(
        WorkspaceScan {
            target_root,
            scan_roots,
            stats: ScanWorkspaceCounts::default(),
        },
        |root, skipped_roots| {
            run_duplicate_block_scan_single(root, skipped_roots, options, ScanLimits::default())
        },
        |counts, result| {
            counts.scanned_files += result.scanned_files;
            counts.secondary += result.candidate_blocks;
        },
        |result| result.findings,
        |root, finding| {
            for location in &mut finding.locations {
                location.path = rebase_finding_path(target_root, root, &location.path);
            }
        },
        sort_duplicate_block_findings,
        |root, counts, findings| DuplicateBlockScanResult {
            root,
            scanned_files: counts.scanned_files,
            candidate_blocks: counts.secondary,
            findings,
            thresholds: options.thresholds.clone(),
        },
    )
}

/// Per-file outcome computed on the scan workers; folded in path order.
enum DuplicateProbe {
    Generated,
    Measured(Option<DuplicateBlockFile>),
}

pub(crate) fn run_duplicate_block_scan_single(
    root: &Path,
    skipped_roots: &[PathBuf],
    options: &DuplicateBlockScanOptions,
    limits: ScanLimits,
) -> Result<DuplicateBlockScanResult, ScanError> {
    options.validate()?;
    let mut scanned_files = 0usize;
    let mut file_blocks = Vec::<DuplicateBlockFile>::new();

    analyze_text_scan_files(
        root,
        skipped_roots,
        options.respect_gitignore,
        &options.include,
        &options.exclude,
        should_skip_path,
        limits,
        |rel, rel_str, contents| {
            if is_generated_artifact(rel, &contents) {
                return Ok(DuplicateProbe::Generated);
            }

            let lines = normalized_code_lines(rel, &contents);
            let block_file = (lines.len() >= options.thresholds.warn).then(|| {
                DuplicateBlockFile::new(rel_str.to_owned(), lines, options.thresholds.warn)
            });
            Ok(DuplicateProbe::Measured(block_file))
        },
        |probe| match probe {
            DuplicateProbe::Generated => {}
            DuplicateProbe::Measured(block_file) => {
                scanned_files += 1;
                file_blocks.extend(block_file);
            }
        },
    )?;

    let candidate_blocks = candidate_block_count(&file_blocks, options.thresholds.warn);
    let mut findings = detect_duplicate_blocks(&file_blocks, options, limits.deadline)?;
    sort_duplicate_block_findings(&mut findings);

    Ok(DuplicateBlockScanResult {
        root: root.display().to_string(),
        scanned_files,
        candidate_blocks,
        findings,
        thresholds: options.thresholds.clone(),
    })
}

fn sort_duplicate_block_findings(findings: &mut [DuplicateBlockFinding]) {
    findings.sort_by(|left, right| {
        duplicate_block_severity_rank(right.severity)
            .cmp(&duplicate_block_severity_rank(left.severity))
            .then_with(|| right.block_lines.cmp(&left.block_lines))
            .then_with(|| right.occurrences.cmp(&left.occurrences))
            .then_with(|| left.fingerprint.cmp(&right.fingerprint))
    });
}
