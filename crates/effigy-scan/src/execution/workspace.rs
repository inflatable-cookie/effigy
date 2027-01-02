use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Instant;

use super::super::support::{collect_scan_candidates, workspace_scan_roots, ScanCandidate};
use super::ScanError;

/// Upper bound on scan worker threads. Scans share the machine with builds,
/// so the pool stays well below the core count of large hosts.
const MAX_SCAN_WORKERS: usize = 16;

/// Each worker needs at least this many files to pay for its thread.
const MIN_FILES_PER_WORKER: usize = 64;

pub fn run_workspace_scan<
    TStats,
    TLocalResult,
    TFinding,
    TResult,
    FSingle,
    FMerge,
    FExtract,
    FRebase,
    FSort,
    FBuild,
>(
    request: WorkspaceScan<'_, TStats>,
    run_single: FSingle,
    mut merge_stats: FMerge,
    extract_findings: FExtract,
    mut rebase_finding: FRebase,
    sort_findings: FSort,
    build_result: FBuild,
) -> Result<TResult, ScanError>
where
    FSingle: Fn(&Path, &[PathBuf]) -> Result<TLocalResult, ScanError>,
    FMerge: FnMut(&mut TStats, &TLocalResult),
    FExtract: Fn(TLocalResult) -> Vec<TFinding>,
    FRebase: FnMut(&Path, &mut TFinding),
    FSort: FnOnce(&mut [TFinding]),
    FBuild: FnOnce(String, TStats, Vec<TFinding>) -> TResult,
{
    let WorkspaceScan {
        target_root,
        scan_roots,
        mut stats,
    } = request;
    let mut findings = Vec::new();
    for (root, skipped_roots) in workspace_scan_roots(target_root, scan_roots) {
        let result = run_single(&root, &skipped_roots)?;
        merge_stats(&mut stats, &result);
        let mut root_findings = extract_findings(result);
        for finding in &mut root_findings {
            rebase_finding(&root, finding);
        }
        findings.extend(root_findings);
    }

    sort_findings(findings.as_mut_slice());
    Ok(build_result(
        target_root.display().to_string(),
        stats,
        findings,
    ))
}

/// What a doctor run asks of a text scan beyond the standalone command. The
/// default is the standalone scan.
#[derive(Clone, Copy, Default)]
pub struct ScanLimits {
    /// Stop between files once this instant has passed.
    pub deadline: Option<Instant>,
    /// Read a non-UTF-8 file as empty text instead of refusing it.
    pub binary_as_empty: bool,
}

impl ScanLimits {
    pub fn ensure_budget(self) -> Result<(), ScanError> {
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(ScanError::budget_exhausted("inventory"));
        }
        Ok(())
    }
}

pub struct WorkspaceScan<'a, TStats> {
    pub target_root: &'a Path,
    pub scan_roots: &'a [PathBuf],
    pub stats: TStats,
}

/// Reads and analyzes every text file under `root` in parallel, then folds the
/// per-file results in relative-path order.
///
/// `analyze` receives the relative path, its validated text form and the file
/// contents. Unreadable files are typed read failures and non-UTF-8 contents
/// are typed refusals, unless `limits` reads them as empty text. When several
/// files fail, the first failure in relative-path order is returned,
/// whichever worker hit it first.
#[allow(clippy::too_many_arguments)]
pub fn analyze_text_scan_files<T, ShouldSkip, Analyze, Fold>(
    root: &Path,
    skipped_roots: &[PathBuf],
    respect_gitignore: bool,
    include_patterns: &[String],
    exclude_patterns: &[String],
    should_skip: ShouldSkip,
    limits: ScanLimits,
    analyze: Analyze,
    mut fold: Fold,
) -> Result<(), ScanError>
where
    T: Send,
    ShouldSkip:
        Fn(&Path, &str, Option<&globset::GlobSet>, Option<&globset::GlobSet>) -> bool + Sync,
    Analyze: Fn(&Path, &str, String) -> Result<T, ScanError> + Sync,
    Fold: FnMut(T),
{
    let candidates = collect_scan_candidates(
        root,
        skipped_roots,
        respect_gitignore,
        include_patterns,
        exclude_patterns,
        should_skip,
    )?;
    limits.ensure_budget()?;
    let analyzed = map_candidates_in_parallel(&candidates, |candidate| {
        limits.ensure_budget()?;
        // Text scans need text: unreadable files are typed read failures and
        // non-UTF-8 bytes are typed content refusals, never a generic
        // invocation string.
        let contents =
            std::fs::read_to_string(&candidate.path).or_else(|error| match error.kind() {
                std::io::ErrorKind::InvalidData if limits.binary_as_empty => Ok(String::new()),
                std::io::ErrorKind::InvalidData => {
                    Err(ScanError::non_utf8_contents(&candidate.path))
                }
                _ => Err(ScanError::read_failed(candidate.path.display(), error)),
            })?;
        analyze(candidate.rel.as_path(), &candidate.rel_str, contents)
    });
    for result in analyzed {
        fold(result?);
    }
    Ok(())
}

/// Applies `map` to every candidate on a small pool of scoped threads. The
/// results come back in candidate order regardless of scheduling.
fn map_candidates_in_parallel<T, Map>(
    candidates: &[ScanCandidate],
    map: Map,
) -> Vec<Result<T, ScanError>>
where
    T: Send,
    Map: Fn(&ScanCandidate) -> Result<T, ScanError> + Sync,
{
    let workers = scan_worker_count(candidates.len());
    if workers <= 1 {
        return candidates.iter().map(&map).collect();
    }

    let next = AtomicUsize::new(0);
    let mut indexed = thread::scope(|scope| {
        let handles = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(candidate) = candidates.get(index) else {
                            break;
                        };
                        local.push((index, map(candidate)));
                    }
                    local
                })
            })
            .collect::<Vec<_>>();

        let mut indexed = Vec::with_capacity(candidates.len());
        for handle in handles {
            match handle.join() {
                Ok(local) => indexed.extend(local),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
        indexed
    });
    indexed.sort_unstable_by_key(|(index, _)| *index);
    indexed.into_iter().map(|(_, result)| result).collect()
}

fn scan_worker_count(file_count: usize) -> usize {
    let available = thread::available_parallelism().map_or(1, NonZeroUsize::get);
    available
        .min(MAX_SCAN_WORKERS)
        .min(file_count / MIN_FILES_PER_WORKER)
        .max(1)
}

#[derive(Default)]
pub struct ScanWorkspaceCounts {
    pub scanned_files: usize,
    pub secondary: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(root: &std::path::Path) -> Result<Vec<String>, ScanError> {
        collect_with(root, ScanLimits::default())
    }

    fn collect_with(root: &std::path::Path, limits: ScanLimits) -> Result<Vec<String>, ScanError> {
        let mut seen = Vec::new();
        analyze_text_scan_files(
            root,
            &[],
            false,
            &[],
            &[],
            |_, _, _, _| false,
            limits,
            |_, rel_str, _| Ok(rel_str.to_owned()),
            |rel_str| seen.push(rel_str),
        )?;
        Ok(seen)
    }

    #[test]
    fn non_utf8_contents_are_a_typed_contents_refusal() {
        // `read_to_string` fails with `InvalidData` on non-UTF-8 bytes;
        // the text walk reports `NonUtf8Contents`, not a generic string.
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("binary.rs"), [0xff, 0xfe, 0x62]).expect("write");
        let error = collect(temp.path()).expect_err("non-UTF-8 contents must fail");
        assert!(
            matches!(error, ScanError::NonUtf8Contents { .. }),
            "got: {error}"
        );
    }

    #[test]
    fn limits_read_non_utf8_as_empty_text_and_stop_at_the_deadline() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("binary.rs"), [0xff, 0xfe, 0x62]).expect("write");
        let tolerant = ScanLimits {
            binary_as_empty: true,
            ..ScanLimits::default()
        };
        assert_eq!(
            collect_with(temp.path(), tolerant).expect("walk"),
            ["binary.rs"]
        );

        let expired = ScanLimits {
            deadline: Some(Instant::now()),
            ..tolerant
        };
        let error = collect_with(temp.path(), expired).expect_err("deadline must stop the scan");
        assert!(error.is_budget_exhausted(), "{error}");
    }

    #[test]
    fn parallel_scan_visits_every_file_in_path_order() {
        // Enough files to take the threaded path; results must still fold in
        // sorted relative-path order.
        let temp = tempfile::tempdir().expect("tempdir");
        for index in (0..200).rev() {
            std::fs::write(
                temp.path().join(format!("file_{index:03}.rs")),
                "fn f() {}\n",
            )
            .expect("write");
        }
        let seen = collect(temp.path()).expect("walk");
        let mut expected = (0..200)
            .map(|index| format!("file_{index:03}.rs"))
            .collect::<Vec<_>>();
        expected.sort();
        assert_eq!(seen, expected);
    }

    #[test]
    fn parallel_scan_reports_the_first_bad_file_in_path_order() {
        // Two files fail. Whichever worker reaches them first, the error must
        // name the one that sorts first, every time.
        let temp = tempfile::tempdir().expect("tempdir");
        for index in 0..200 {
            let contents: &[u8] = if index == 17 || index == 150 {
                &[0xff, 0xfe]
            } else {
                b"fn f() {}\n"
            };
            std::fs::write(temp.path().join(format!("file_{index:03}.rs")), contents)
                .expect("write");
        }
        for _ in 0..5 {
            let error = collect(temp.path()).expect_err("non-UTF-8 contents must fail");
            assert!(
                matches!(error, ScanError::NonUtf8Contents { .. }),
                "got: {error}"
            );
            assert!(error.to_string().contains("file_017.rs"), "got: {error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_files_are_a_typed_read_failure() {
        // A permissionless regular file still lists in the walk, so the
        // text read fails with `PermissionDenied`: typed `ReadFailed`.
        // Root can read anything, so only assert when the read refuses.
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("secret.rs");
        std::fs::write(&path, b"fn secret() {}\n").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        if std::fs::read_to_string(&path).is_err() {
            let error = collect(temp.path()).expect_err("unreadable file must fail");
            assert!(
                matches!(error, ScanError::ReadFailed { .. }),
                "got: {error}"
            );
            assert!(error.to_string().contains("secret.rs"), "got: {error}");
        }
    }
}
