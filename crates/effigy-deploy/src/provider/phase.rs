use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use effigy_rhai::RhaiSecretPolicy;
use effigy_rhai::RhaiSecretTarget;
use serde_json::Value;

use super::report::{validate_provider_phase_report, DeployProviderPhaseReport};
use super::DeployProviderPackage;
use crate::DeployError;

/// Host callback for executing a deploy provider's Rhai script under a secret policy.
///
/// `env` carries host values visible only to this script run (the provider
/// context and report paths); implementations must not publish them into
/// the process environment.
pub trait DeployScriptRunner {
    fn run_script(
        &self,
        repo_root: &Path,
        task_name: &str,
        file: &Path,
        args: &[String],
        env: &[(String, String)],
        policy: RhaiSecretPolicy<'_>,
    ) -> Result<(), DeployError>;
}

pub(crate) fn run_provider_preflight(
    repo_root: &Path,
    provider_name: &str,
    package: &DeployProviderPackage,
    context: Value,
    script_runner: &dyn DeployScriptRunner,
) -> Result<Option<DeployProviderPhaseReport>, DeployError> {
    let Some(script) = &package.descriptor.capabilities.preflight else {
        return Ok(None);
    };
    run_provider_phase(
        repo_root,
        provider_name,
        package,
        "preflight",
        script,
        context,
        true,
        script_runner,
    )
}

pub(crate) fn run_provider_status(
    repo_root: &Path,
    provider_name: &str,
    package: &DeployProviderPackage,
    context: Value,
    script_runner: &dyn DeployScriptRunner,
) -> Result<Option<DeployProviderPhaseReport>, DeployError> {
    let Some(script) = &package.descriptor.capabilities.status else {
        return Ok(None);
    };
    run_provider_phase(
        repo_root,
        provider_name,
        package,
        "status",
        script,
        context,
        false,
        script_runner,
    )
}

pub(crate) fn run_provider_export(
    repo_root: &Path,
    provider_name: &str,
    package: &DeployProviderPackage,
    context: Value,
    plan: bool,
    script_runner: &dyn DeployScriptRunner,
) -> Result<DeployProviderPhaseReport, DeployError> {
    let Some(script) = &package.descriptor.capabilities.export else {
        return Err(DeployError::task_invocation(format!(
            "deploy provider `{provider_name}` package does not declare an export capability"
        )));
    };
    run_provider_phase(
        repo_root,
        provider_name,
        package,
        "export",
        script,
        context,
        plan,
        script_runner,
    )?
    .ok_or_else(|| {
        DeployError::task_invocation(format!(
            "deploy provider `{provider_name}` export capability did not produce a report"
        ))
    })
}

/// `plan` phases are previews: they run with no secret access at all, so a
/// provider script that asks for a secret fails instead of reaching the vault.
#[allow(clippy::too_many_arguments)]
fn run_provider_phase(
    repo_root: &Path,
    provider_name: &str,
    package: &DeployProviderPackage,
    phase: &str,
    script: &str,
    context: Value,
    plan: bool,
    script_runner: &dyn DeployScriptRunner,
) -> Result<Option<DeployProviderPhaseReport>, DeployError> {
    let workspace = provider_phase_workspace(repo_root, provider_name, phase)?;
    let refusal = plan_mode_secret_refusal(provider_name, phase);
    let secret_policy = if plan {
        RhaiSecretPolicy::Refuse(&refusal)
    } else {
        RhaiSecretPolicy::Targets(&[RhaiSecretTarget::Deploy])
    };
    let context_path = workspace.path.join("context.json");
    let report_path = workspace.path.join("report.json");
    write_provider_json(&context_path, &context)?;
    let env = [
        (
            "EFFIGY_DEPLOY_PROVIDER_CONTEXT".to_owned(),
            context_path.display().to_string(),
        ),
        (
            "EFFIGY_DEPLOY_PROVIDER_REPORT".to_owned(),
            report_path.display().to_string(),
        ),
    ];
    script_runner.run_script(
        repo_root,
        &format!("deploy-provider:{provider_name}:{phase}"),
        &package.root.join(script),
        &[],
        &env,
        secret_policy,
    )?;
    if !report_path.is_file() {
        return Err(DeployError::task_invocation(format!(
            "deploy provider `{provider_name}` {phase} script did not write a provider report"
        )));
    }
    let raw = std::fs::read_to_string(&report_path).map_err(|error| {
        DeployError::task_invocation(format!(
            "failed to read deploy provider `{provider_name}` {phase} report {}: {error}",
            report_path.display()
        ))
    })?;
    let report = serde_json::from_str::<DeployProviderPhaseReport>(&raw).map_err(|error| {
        DeployError::task_invocation(format!(
            "failed to parse deploy provider `{provider_name}` {phase} report: {error}"
        ))
    })?;
    validate_provider_phase_report(provider_name, phase, &report)?;
    Ok(Some(report))
}

/// A provider phase's context/report directory. It lives under the checkout's
/// v0.15 state root, not the retired `.effigy/runtime/` tree, and the guard
/// removes it when the phase ends, whatever the outcome.
struct ProviderPhaseWorkspace {
    path: PathBuf,
}

impl Drop for ProviderPhaseWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Leftovers exist only when a previous process died mid-phase. The sweep is
/// bounded like other per-checkout cleanup and only removes Effigy's own
/// `<millis>-<phase>` directories, never anything else under the provider root.
const PROVIDER_PHASE_RETENTION: std::time::Duration = std::time::Duration::from_secs(3600);
const PROVIDER_PHASE_SWEEP_LIMIT: usize = 32;
static WORKSPACE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn provider_phase_workspace(
    repo_root: &Path,
    provider_name: &str,
    phase: &str,
) -> Result<ProviderPhaseWorkspace, DeployError> {
    let provider_dir = repo_root
        .join(".effigy/state/deploy/provider")
        .join(provider_name);
    sweep_stale_provider_phases(&provider_dir);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    std::fs::create_dir_all(&provider_dir).map_err(|error| {
        DeployError::task_invocation(format!("failed to create provider directory: {error}"))
    })?;
    let path = provider_dir.join(format!(
        "{millis}-{}-{}-{phase}",
        std::process::id(),
        WORKSPACE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&path).map_err(|error| {
        DeployError::task_invocation(format!(
            "failed to create deploy provider `{provider_name}` {phase} workspace {}: {error}",
            path.display()
        ))
    })?;
    Ok(ProviderPhaseWorkspace { path })
}

fn sweep_stale_provider_phases(provider_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(provider_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        if removed >= PROVIDER_PHASE_SWEEP_LIMIT {
            return;
        }
        if !is_provider_phase_workspace_name(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let stale = now
            .duration_since(modified)
            .map(|age| age >= PROVIDER_PHASE_RETENTION)
            .unwrap_or(false);
        if stale && std::fs::remove_dir_all(entry.path()).is_ok() {
            removed += 1;
        }
    }
}

fn is_provider_phase_workspace_name(name: &str) -> bool {
    match name.split_once('-') {
        Some((millis, suffix)) => {
            let phase = if let Some((pid, rest)) = suffix.split_once('-') {
                if let Some((sequence, phase)) = rest.split_once('-') {
                    if pid.is_empty()
                        || sequence.is_empty()
                        || !pid.bytes().all(|b| b.is_ascii_digit())
                        || !sequence.bytes().all(|b| b.is_ascii_digit())
                    {
                        return false;
                    }
                    phase
                } else {
                    return false;
                }
            } else {
                suffix
            };
            !millis.is_empty()
                && millis.bytes().all(|byte| byte.is_ascii_digit())
                && matches!(
                    phase,
                    "preflight" | "export" | "validate" | "status" | "apply"
                )
        }
        None => false,
    }
}

/// Plan-mode phases receive no secrets. The refusal names the phase and the
/// requested secret; the vault and manifest are never read.
fn plan_mode_secret_refusal(provider_name: &str, phase: &str) -> String {
    format!(
        "deploy provider `{provider_name}` {phase} phase runs in plan mode and receives no secret values"
    )
}

fn write_provider_json(path: &Path, value: &Value) -> Result<(), DeployError> {
    let raw = serde_json::to_string_pretty(value).map_err(|error| {
        DeployError::task_invocation(format!("failed to encode deploy provider context: {error}"))
    })?;
    std::fs::write(path, raw).map_err(|error| {
        DeployError::task_invocation(format!(
            "failed to write deploy provider context {}: {error}",
            path.display()
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::{
        is_provider_phase_workspace_name, run_provider_preflight, PROVIDER_PHASE_SWEEP_LIMIT,
    };
    use crate::provider::descriptor::{
        DeployProviderCapabilities, DeployProviderDescriptor, DeployProviderMetadata,
    };
    use crate::provider::{DeployProviderPackage, DeployProviderProvenance};
    use crate::{DeployError, DeployScriptRunner};
    use effigy_rhai::RhaiSecretPolicy;
    use std::path::Path;
    use std::sync::Mutex;

    struct CapturingRunner {
        env: Mutex<Vec<(String, String)>>,
    }

    impl DeployScriptRunner for CapturingRunner {
        fn run_script(
            &self,
            _repo_root: &Path,
            _task_name: &str,
            _file: &Path,
            _args: &[String],
            env: &[(String, String)],
            _policy: RhaiSecretPolicy<'_>,
        ) -> Result<(), DeployError> {
            *self.env.lock().expect("capture lock") = env.to_vec();
            let report_path = env
                .iter()
                .find(|(key, _)| key == "EFFIGY_DEPLOY_PROVIDER_REPORT")
                .map(|(_, value)| value.clone())
                .expect("report path is passed to the runner");
            std::fs::write(
                report_path,
                r#"{"schema":"effigy.deploy-provider.report.v1","phase":"preflight","provider":"acme","status":"planned","checks":[],"warnings":[],"blockers":[],"files":[]}"#,
            )
            .map_err(|error| DeployError::task_invocation(error.to_string()))
        }
    }

    #[test]
    fn provider_phase_env_reaches_the_runner_without_touching_the_process_env() {
        let root = tempfile::tempdir().expect("temp dir");
        let package = DeployProviderPackage {
            root: root.path().to_path_buf(),
            descriptor: DeployProviderDescriptor {
                provider: DeployProviderMetadata {
                    schema: "effigy.deploy-provider.v1".to_owned(),
                    name: "acme".to_owned(),
                    display_name: "Acme".to_owned(),
                    version: "1.0.0".to_owned(),
                },
                capabilities: DeployProviderCapabilities {
                    preflight: Some("preflight.rhai".to_owned()),
                    ..DeployProviderCapabilities::default()
                },
                policy: Default::default(),
            },
            provenance: DeployProviderProvenance::path(),
            warnings: Vec::new(),
        };
        let runner = CapturingRunner {
            env: Mutex::new(Vec::new()),
        };
        let before = std::env::var("EFFIGY_DEPLOY_PROVIDER_CONTEXT").ok();
        let report = run_provider_preflight(
            root.path(),
            "acme",
            &package,
            serde_json::json!({ "phase": "preflight" }),
            &runner,
        )
        .expect("preflight phase runs")
        .expect("preflight capability reports");
        assert_eq!(report.provider, "acme");
        let captured = runner.env.lock().expect("capture lock").clone();
        let context_path = captured
            .iter()
            .find(|(key, _)| key == "EFFIGY_DEPLOY_PROVIDER_CONTEXT")
            .map(|(_, value)| value.clone())
            .expect("context path is passed to the runner");
        assert!(context_path.ends_with("context.json"), "{context_path}");
        assert_eq!(
            std::env::var("EFFIGY_DEPLOY_PROVIDER_CONTEXT").ok(),
            before,
            "the process environment is never mutated"
        );
    }

    #[test]
    fn simultaneous_workspaces_are_distinct() {
        let root = tempfile::tempdir().unwrap();
        let first = super::provider_phase_workspace(root.path(), "provider", "status").unwrap();
        let second = super::provider_phase_workspace(root.path(), "provider", "status").unwrap();
        assert_ne!(first.path, second.path);
        drop(first);
        assert!(second.path.is_dir());
    }

    #[test]
    fn the_sweep_only_removes_effigys_own_phase_workspaces() {
        assert!(is_provider_phase_workspace_name("1700000000000-export"));
        assert!(is_provider_phase_workspace_name("1-preflight"));
        assert!(is_provider_phase_workspace_name("1700000000000-status"));
        assert!(is_provider_phase_workspace_name(
            "1700000000000-123-4-status"
        ));
        // An operator's own directory, a phase name Effigy never writes, and a
        // non-numeric prefix all stay untouched.
        assert!(!is_provider_phase_workspace_name("notes"));
        assert!(!is_provider_phase_workspace_name("1700000000000-anything"));
        assert!(!is_provider_phase_workspace_name("millis-export"));
        assert!(!is_provider_phase_workspace_name("1700000000000"));
        assert_eq!(PROVIDER_PHASE_SWEEP_LIMIT, 32);
    }
}
