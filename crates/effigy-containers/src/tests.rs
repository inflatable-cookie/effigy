use super::{
    data_list_report, data_transfer_report, effective_attach_mode, load_container_exec_working_dir,
    load_workspace_ownership_targets, stats_global_report, status_global_report, status_report,
    with_test_compose_backend, with_test_effigy_home, ContainerDataTransferAction,
    ContainerDataVolumeEntry, ContainerPolicyError, ContainerServiceHealth, ContainerStatsAllEntry,
    ContainerStatsService, ContainerStatusAllEntry, ContainerStatusService, EffectiveAttachMode,
    EffectiveComposeSource, SharedServiceBinding, WorkspaceExtraMountDecisionKind,
};
use crate::compose::ComposeBackend;
use effigy_catalog::volumes::VolumeClassification;
use std::fs;
use std::path::{Path, PathBuf};

mod compose;
mod data_from;
mod policies;
mod volumes_reports;

pub(super) fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let dest = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_all(&path, &dest)?;
        } else {
            std::fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

pub(super) fn temp_repo(name: &str) -> PathBuf {
    effigy_test_support::Fixture::process_lifetime(&format!("effigy-containers-{name}-"))
        .expect("fixture directory")
}

pub(super) fn with_temp_effigy_home<T>(name: &str, run: impl FnOnce(PathBuf) -> T) -> T {
    let home = temp_repo(&format!("home-{name}")).join(".effigy");
    fs::create_dir_all(&home).expect("mkdir effigy home");
    with_test_effigy_home(&home, || run(home.clone()))
}
