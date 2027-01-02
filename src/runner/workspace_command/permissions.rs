#[cfg(test)]
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use effigy_containers::{
    load_workspace_ownership_plan, ContainerAction, EffectiveContainerPolicy, WorkspaceMountKind,
    WorkspaceOwnershipPlan, WorkspaceOwnershipTarget, WorkspaceRepairAuthority,
    WorkspaceRustCacheKind,
};

use super::permission_prep::{
    is_dependency_tree_path, plan_workspace_permission_prep, WorkspacePermissionMode,
};
use super::RunnerError;
use crate::runner::exec_command::run_compose_exec_plan_with_deadline;

pub(in crate::runner) const WORKSPACE_PERMISSIONS_MARKER: &str = "effigy-workspace-permissions";
pub(in crate::runner) const WORKSPACE_PERMISSIONS_SCRIPT: &str = include_str!("permissions.sh");

/// Upper bound for a single permission-script run when the caller supplies no
/// tighter deadline. A 44k-entry volume repairs in seconds; this only bounds a
/// hung or pathological child.
const PERMISSION_SCRIPT_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct ResolvedWorkspaceIdentity {
    pub user: String,
    pub uid: u32,
    pub gid: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::runner) enum WorkspaceOwnershipProbeStatus {
    NotProbedNoUser,
    NotProbedStopped,
    Unavailable,
    Clean,
    Finding,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::runner) struct WorkspaceOwnershipDiagnosis {
    pub status: WorkspaceOwnershipProbeStatus,
    pub evidence: Option<String>,
    pub warning: Option<String>,
    pub samples: Vec<String>,
    pub identity: Option<ResolvedWorkspaceIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PermissionPrepContext {
    profile: String,
    project_name: String,
    container_name: String,
    service: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreparedTarget {
    path: String,
    authority: WorkspaceRepairAuthority,
    mode: WorkspacePermissionMode,
    rust_cache: Option<WorkspaceRustCacheKind>,
    mount_kind: WorkspaceMountKind,
    source: Option<String>,
    read_only: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ScriptReport {
    identity: Option<(u32, u32)>,
    detached: Vec<String>,
    unidentified: Vec<(String, String)>,
    findings: Vec<(String, String)>,
    failure: Option<(String, String, String)>,
    ok: bool,
}

pub(in crate::runner) fn verify_workspace_named_volumes(
    root: &Path,
    policy: &EffectiveContainerPolicy,
    container_name: Option<&str>,
) -> Result<(), RunnerError> {
    let Some(user) = policy.workspace_user.as_deref() else {
        return Ok(());
    };
    let plan = load_workspace_ownership_plan(policy)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    let declared = declared_named_volume_targets(&plan);
    if declared.is_empty() {
        return Ok(());
    }
    let context = context_for(policy, container_name);
    let mut args = vec![
        "--mounts-only".to_owned(),
        "--user".to_owned(),
        user.to_owned(),
    ];
    for volume in &declared {
        args.push("--named-volume".to_owned());
        args.push(volume.path.clone());
    }
    let (success, stdout, stderr) = run_permission_script(
        root,
        policy,
        &args,
        "workspace named-volume mount verification",
        None,
        PERMISSION_SCRIPT_TIMEOUT,
    )?;
    let report = parse_script_output(&stdout)?;
    if !report.detached.is_empty() {
        return Err(detached_error(
            user,
            report.identity,
            &declared,
            &report.detached,
            &context,
        ));
    }
    if let Some((path, reason)) = report.unidentified.first() {
        return Err(unidentified_error(
            user,
            report.identity,
            &declared,
            path,
            reason,
            &context,
        ));
    }
    if !success || !report.ok {
        return Err(RunnerError::task_invocation(script_failure_detail(
            &report,
            &stderr,
            "workspace named-volume mount verification",
        )));
    }
    Ok(())
}

pub(super) fn ensure_workspace_permissions_ready(
    root: &Path,
    policy: &EffectiveContainerPolicy,
    container_name: Option<&str>,
    allow_repair: bool,
) -> Result<(), RunnerError> {
    ensure_workspace_permissions_ready_bounded(
        root,
        policy,
        container_name,
        allow_repair,
        None,
        PERMISSION_SCRIPT_TIMEOUT,
    )
}

fn ensure_workspace_permissions_ready_bounded(
    root: &Path,
    policy: &EffectiveContainerPolicy,
    container_name: Option<&str>,
    allow_repair: bool,
    deadline: Option<Instant>,
    timeout: Duration,
) -> Result<(), RunnerError> {
    let Some(user) = policy.workspace_user.as_deref() else {
        return Ok(());
    };
    let mut plan = load_workspace_ownership_plan(policy)
        .map_err(|error| RunnerError::task_invocation(error.to_string()))?;
    if !allow_repair {
        for target in &mut plan.targets {
            if target.repair_authority == WorkspaceRepairAuthority::OwnedDisposable {
                target.repair_authority = WorkspaceRepairAuthority::VerifyOnly;
            }
        }
    }
    let targets = prepared_targets(&plan, policy.workspace_home.as_deref());
    let declared = declared_named_volume_targets(&plan);
    if targets.is_empty() && declared.is_empty() {
        return Ok(());
    }
    let context = context_for(policy, container_name);
    let args = build_repair_args(user, &plan, &targets, &declared);
    let (success, stdout, stderr) = run_permission_script(
        root,
        policy,
        &args,
        "workspace permission preparation",
        deadline,
        timeout,
    )?;
    let report = parse_script_output(&stdout)?;
    if !report.detached.is_empty() {
        return Err(detached_error(
            user,
            report.identity,
            &declared,
            &report.detached,
            &context,
        ));
    }
    if let Some((path, reason)) = report.unidentified.first() {
        return Err(unidentified_error(
            user,
            report.identity,
            &declared,
            path,
            reason,
            &context,
        ));
    }
    if success && report.ok {
        return Ok(());
    }
    Err(format_repair_failure(
        user, &targets, &context, &report, &stderr,
    ))
}

pub(in crate::runner) fn diagnose_workspace_ownership(
    root: &Path,
    policy: &EffectiveContainerPolicy,
    running: Result<bool, String>,
    extra_env_targets: &[String],
    deadline: Option<Instant>,
) -> WorkspaceOwnershipDiagnosis {
    let Some(user) = policy.workspace_user.as_deref() else {
        return WorkspaceOwnershipDiagnosis {
            status: WorkspaceOwnershipProbeStatus::NotProbedNoUser,
            evidence: Some(format!(
                "container `{}` workspace ownership: not probed (no workspace user)",
                policy.name
            )),
            warning: None,
            samples: Vec::new(),
            identity: None,
        };
    };
    match running {
        Ok(false) => {
            return WorkspaceOwnershipDiagnosis {
                status: WorkspaceOwnershipProbeStatus::NotProbedStopped,
                evidence: Some(format!(
                    "container `{}` workspace ownership: not probed (primary service stopped)",
                    policy.name
                )),
                warning: None,
                samples: Vec::new(),
                identity: None,
            };
        }
        Err(error) => {
            return WorkspaceOwnershipDiagnosis {
                status: WorkspaceOwnershipProbeStatus::Unavailable,
                evidence: None,
                warning: Some(format!(
                    "container `{}` workspace ownership probe skipped: {error}",
                    policy.name
                )),
                samples: Vec::new(),
                identity: None,
            };
        }
        Ok(true) => {}
    }
    let plan = match load_workspace_ownership_plan(policy) {
        Ok(plan) => plan,
        Err(error) => {
            return WorkspaceOwnershipDiagnosis {
                status: WorkspaceOwnershipProbeStatus::Unavailable,
                evidence: None,
                warning: Some(format!(
                    "container `{}` workspace ownership probe failed: {error}",
                    policy.name
                )),
                samples: Vec::new(),
                identity: None,
            };
        }
    };
    let args = build_check_args(user, &plan, extra_env_targets);
    let (success, stdout, stderr) = match run_permission_script(
        root,
        policy,
        &args,
        "workspace ownership probe",
        deadline,
        PERMISSION_SCRIPT_TIMEOUT,
    ) {
        Ok(output) => output,
        Err(error) => return unavailable_diagnosis(policy, None, error.to_string()),
    };
    let report = match parse_script_output(&stdout) {
        Ok(report) => report,
        Err(error) => return unavailable_diagnosis(policy, None, error.to_string()),
    };
    let identity = report.identity.map(|(uid, gid)| ResolvedWorkspaceIdentity {
        user: user.to_owned(),
        uid,
        gid,
    });
    if !success || !report.ok {
        return unavailable_diagnosis(
            policy,
            identity,
            script_failure_detail(&report, &stderr, "workspace ownership probe"),
        );
    }
    let Some(identity) = identity else {
        return unavailable_diagnosis(
            policy,
            None,
            "workspace ownership probe returned no resolved identity".to_owned(),
        );
    };

    let mut samples = Vec::new();
    for (kind, path) in report.findings {
        match kind.as_str() {
            "symlink" => samples.push(format!("{path}\tsymlink")),
            "unwritable" => samples.push(format!("{path}\tunwritable-by-uid-{}", identity.uid)),
            "unowned" => samples.push(format!("{path}\t{path}")),
            _ => samples.push(format!("{path}\t{kind}")),
        }
    }
    for path in report.detached {
        samples.push(format!(
            "{path}\tdetached named volume; recover with effigy container down && effigy container up --detach"
        ));
    }
    for (path, reason) in report.unidentified {
        samples.push(format!(
            "{path}\tunidentified mount ({reason}); left untouched"
        ));
    }

    if samples.is_empty() {
        WorkspaceOwnershipDiagnosis {
            status: WorkspaceOwnershipProbeStatus::Clean,
            evidence: Some(format!(
                "container `{}` workspace ownership: clean for user `{user}` (uid={} gid={})",
                policy.name, identity.uid, identity.gid
            )),
            warning: None,
            samples,
            identity: Some(identity),
        }
    } else {
        WorkspaceOwnershipDiagnosis {
            status: WorkspaceOwnershipProbeStatus::Finding,
            evidence: None,
            warning: None,
            samples,
            identity: Some(identity),
        }
    }
}

fn build_repair_args(
    user: &str,
    plan: &WorkspaceOwnershipPlan,
    targets: &[PreparedTarget],
    declared_named_volumes: &[&WorkspaceOwnershipTarget],
) -> Vec<String> {
    let mut args = vec!["--user".to_owned(), user.to_owned()];
    for volume in declared_named_volumes {
        args.push("--named-volume".to_owned());
        args.push(volume.path.clone());
    }
    for target in &plan.targets {
        args.push("--boundary".to_owned());
        args.push(target.path.clone());
    }
    for target in targets {
        let dependency_volume = target.mount_kind == WorkspaceMountKind::NamedVolume
            && is_dependency_tree_path(&target.path);
        match target.authority {
            WorkspaceRepairAuthority::OwnedDisposable => {
                let flag = match target.mode {
                    WorkspacePermissionMode::Recursive => "--owned-recursive",
                    WorkspacePermissionMode::Shallow => "--owned-shallow",
                };
                args.push(flag.to_owned());
                args.push(target.path.clone());
            }
            WorkspaceRepairAuthority::Forbidden if target.rust_cache.is_some() => {
                args.push("--forbidden-rust".to_owned());
                args.push(target.path.clone());
            }
            WorkspaceRepairAuthority::Forbidden if !dependency_volume => {
                args.push("--ro-child".to_owned());
                args.push(target.path.clone());
            }
            WorkspaceRepairAuthority::VerifyOnly | WorkspaceRepairAuthority::Forbidden => {
                let flag = if target.mount_kind != WorkspaceMountKind::Image {
                    "--verify-required"
                } else {
                    "--verify"
                };
                args.push(flag.to_owned());
                args.push(target.path.clone());
            }
        }
        for nested in rust_nested_probe_paths(&target.path, target.rust_cache) {
            args.push("--nested".to_owned());
            args.push(target.path.clone());
            args.push(nested);
        }
    }
    args
}

fn build_check_args(
    user: &str,
    plan: &WorkspaceOwnershipPlan,
    extra_env_targets: &[String],
) -> Vec<String> {
    let mut args = vec!["--check".to_owned(), "--user".to_owned(), user.to_owned()];
    for volume in declared_named_volume_targets(plan) {
        args.push("--named-volume".to_owned());
        args.push(volume.path.clone());
    }
    for target in plan.targets.iter().filter(|target| {
        target.rust_cache.is_some()
            || target.repair_authority == WorkspaceRepairAuthority::OwnedDisposable
            || (target.mount_kind == WorkspaceMountKind::NamedVolume
                && is_dependency_tree_path(&target.path))
    }) {
        args.push("--verify".to_owned());
        args.push(target.path.clone());
        for nested in rust_nested_probe_paths(&target.path, target.rust_cache) {
            args.push("--nested".to_owned());
            args.push(target.path.clone());
            args.push(nested);
        }
    }
    for path in extra_env_targets {
        args.push("--extra".to_owned());
        args.push(path.clone());
    }
    args
}

fn run_permission_script(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    script_args: &[String],
    label: &str,
    caller_deadline: Option<Instant>,
    timeout: Duration,
) -> Result<(bool, String, String), RunnerError> {
    if caller_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(RunnerError::task_invocation(format!("{label} timed out")));
    }
    let effective_deadline = Some(match caller_deadline {
        Some(outer) => outer.min(Instant::now() + timeout),
        None => Instant::now() + timeout,
    });
    let mut tail = vec![
        "exec",
        "-T",
        "-u",
        "0",
        policy.primary_service.as_str(),
        "sh",
        "-c",
        WORKSPACE_PERMISSIONS_SCRIPT,
        WORKSPACE_PERMISSIONS_MARKER,
    ];
    tail.extend(script_args.iter().map(String::as_str));
    let plan = effigy_runtime::container_manager::compose_invocation_plan(
        repo_root,
        policy,
        tail,
        ContainerAction::Exec,
        label,
    )
    .map_err(|error| RunnerError::task_invocation(format!("{label}: {error}")))?;
    let output = run_compose_exec_plan_with_deadline(policy, &plan, true, None, effective_deadline)
        .map_err(|error| RunnerError::task_invocation(format!("{label}: {error}")))?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

fn parse_script_output(stdout: &str) -> Result<ScriptReport, RunnerError> {
    let mut report = ScriptReport::default();
    if stdout.is_empty() {
        return Ok(report);
    }
    let tokens: Vec<&str> = stdout.split('\0').collect();
    let mut index = 0usize;
    while index < tokens.len() {
        let tag = tokens[index];
        if tag.is_empty() && index + 1 == tokens.len() {
            break;
        }
        index += 1;
        match tag {
            "OK" => report.ok = true,
            "IDENTITY" => {
                let Some(uid_raw) = tokens.get(index) else {
                    return Err(RunnerError::task_invocation(
                        "permission script returned truncated IDENTITY record",
                    ));
                };
                let Some(gid_raw) = tokens.get(index + 1) else {
                    return Err(RunnerError::task_invocation(
                        "permission script returned truncated IDENTITY record",
                    ));
                };
                index += 2;
                let uid = uid_raw.parse::<u32>().map_err(|_| {
                    RunnerError::task_invocation(format!(
                        "workspace identity probe returned non-numeric id `{uid_raw}`"
                    ))
                })?;
                let gid = gid_raw.parse::<u32>().map_err(|_| {
                    RunnerError::task_invocation(format!(
                        "workspace identity probe returned non-numeric id `{gid_raw}`"
                    ))
                })?;
                report.identity = Some((uid, gid));
            }
            "DETACHED" => {
                let Some(path) = tokens.get(index) else {
                    return Err(RunnerError::task_invocation(
                        "permission script returned truncated DETACHED record",
                    ));
                };
                index += 1;
                report.detached.push((*path).to_owned());
            }
            "UNIDENTIFIED" => {
                let (Some(path), Some(reason)) = (tokens.get(index), tokens.get(index + 1)) else {
                    return Err(RunnerError::task_invocation(
                        "permission script returned truncated UNIDENTIFIED record",
                    ));
                };
                index += 2;
                report
                    .unidentified
                    .push(((*path).to_owned(), (*reason).to_owned()));
            }
            "FINDING" => {
                let (Some(kind), Some(path)) = (tokens.get(index), tokens.get(index + 1)) else {
                    return Err(RunnerError::task_invocation(
                        "permission script returned truncated FINDING record",
                    ));
                };
                index += 2;
                report
                    .findings
                    .push(((*kind).to_owned(), (*path).to_owned()));
            }
            "FAIL" => {
                let (Some(code), Some(path), Some(detail)) = (
                    tokens.get(index),
                    tokens.get(index + 1),
                    tokens.get(index + 2),
                ) else {
                    return Err(RunnerError::task_invocation(
                        "permission script returned truncated FAIL record",
                    ));
                };
                index += 3;
                report.failure =
                    Some(((*code).to_owned(), (*path).to_owned(), (*detail).to_owned()));
            }
            other => {
                return Err(RunnerError::task_invocation(format!(
                    "permission script returned unexpected record tag `{other}`"
                )));
            }
        }
    }
    Ok(report)
}

fn context_for(
    policy: &EffectiveContainerPolicy,
    container_name: Option<&str>,
) -> PermissionPrepContext {
    PermissionPrepContext {
        profile: policy.profile.clone(),
        project_name: policy.project_name.clone(),
        container_name: container_name.unwrap_or(policy.name.as_str()).to_owned(),
        service: policy.primary_service.clone(),
    }
}

fn unavailable_diagnosis(
    policy: &EffectiveContainerPolicy,
    identity: Option<ResolvedWorkspaceIdentity>,
    message: String,
) -> WorkspaceOwnershipDiagnosis {
    WorkspaceOwnershipDiagnosis {
        status: WorkspaceOwnershipProbeStatus::Unavailable,
        evidence: None,
        warning: Some(format!(
            "container `{}` workspace ownership verification incomplete (workspace ownership probe failed): {message}",
            policy.name
        )),
        samples: Vec::new(),
        identity,
    }
}

fn script_failure_detail(report: &ScriptReport, stderr: &str, label: &str) -> String {
    if let Some((_, _, detail)) = &report.failure {
        if !detail.is_empty() {
            return detail.clone();
        }
    }
    let trimmed = stderr.trim();
    if !trimmed.is_empty() {
        format!("{label} failed: {trimmed}")
    } else {
        format!("{label} failed without diagnostic output")
    }
}

fn detached_error(
    user: &str,
    identity_pair: Option<(u32, u32)>,
    declared: &[&WorkspaceOwnershipTarget],
    detached_paths: &[String],
    context: &PermissionPrepContext,
) -> RunnerError {
    let first_path = &detached_paths[0];
    let volume = declared.iter().find(|v| &v.path == first_path);
    let (uid, gid) = identity_pair.unwrap_or((0, 0));
    let identity = ResolvedWorkspaceIdentity {
        user: user.to_owned(),
        uid,
        gid,
    };
    let mount_kind = volume
        .map(|v| v.mount_kind)
        .unwrap_or(WorkspaceMountKind::NamedVolume);
    let source = volume.and_then(|v| v.source.as_deref());
    let detail = format!(
        "declared named-volume mount `{first_path}` is detached from the running container: it is absent from /proc/self/mountinfo, so the container sees the host directory underneath instead of the volume. A host tool likely replaced that directory under a VirtioFS mountpoint. Effigy will not scan or change the host directory.\n{}\nrecover with: effigy container down && effigy container up --detach",
        runtime_identity_line(&identity, first_path, mount_kind, source, context),
    );
    RunnerError::DetachedNamedVolumes {
        mounts: detached_paths.to_vec(),
        detail,
    }
}

fn unidentified_error(
    user: &str,
    identity_pair: Option<(u32, u32)>,
    declared: &[&WorkspaceOwnershipTarget],
    path: &str,
    reason: &str,
    context: &PermissionPrepContext,
) -> RunnerError {
    let volume = declared.iter().find(|v| v.path == path);
    let (uid, gid) = identity_pair.unwrap_or((0, 0));
    let identity = ResolvedWorkspaceIdentity {
        user: user.to_owned(),
        uid,
        gid,
    };
    let mount_kind = volume
        .map(|v| v.mount_kind)
        .unwrap_or(WorkspaceMountKind::NamedVolume);
    let source = volume.and_then(|v| v.source.as_deref());
    RunnerError::task_invocation(format!(
        "declared mount `{path}` could not be identified ({reason}); leaving it untouched.\n{}",
        runtime_identity_line(&identity, path, mount_kind, source, context),
    ))
}

fn format_repair_failure(
    user: &str,
    targets: &[PreparedTarget],
    context: &PermissionPrepContext,
    report: &ScriptReport,
    stderr: &str,
) -> RunnerError {
    let Some((code, path, detail)) = &report.failure else {
        return RunnerError::task_invocation(script_failure_detail(
            report,
            stderr,
            "workspace permission preparation",
        ));
    };
    let Some((uid, gid)) = report.identity else {
        return RunnerError::task_invocation(detail.clone());
    };
    let identity = ResolvedWorkspaceIdentity {
        user: user.to_owned(),
        uid,
        gid,
    };
    if code == "root-uid" {
        return RunnerError::task_invocation(format!(
            "workspace user `{}` resolved to uid 0 in container `{}` service `{}`; refusing to treat root as the declared workspace identity",
            identity.user, context.container_name, context.service
        ));
    }
    let Some(target) = target_for_probe_path(targets, path) else {
        return RunnerError::task_invocation(detail.clone());
    };
    let reason = match code.as_str() {
        "symlink" => format!("{detail} `{path}`"),
        "missing-mount" => format!("declared child mount `{path}` is missing"),
        "not-dir" => format!("disposable path `{path}` is not a directory"),
        "forbidden-rust" => {
            format!(
                "declared rust build/cache path `{path}` is a foreign, shared, or read-only mount"
            )
        }
        "mkdir-failed" => {
            return RunnerError::task_invocation(format!(
                "failed to create owned workspace path: {detail}"
            ))
        }
        "chown-failed" => format!("failed to repair ownership under `{path}`: {detail}"),
        "changed-identity" => {
            format!("`{path}` changed identity during ownership repair; refusing to continue")
        }
        "unowned-remains" => {
            format!("ownership entries remain under `{path}` after repair (first: `{detail}`)")
        }
        "unwritable" => format!(
            "resolved user `{}` (uid={} gid={}) cannot read/write `{path}`",
            identity.user, identity.uid, identity.gid
        ),
        "lock-failed" => format!(
            "resolved user `{}` (uid={} gid={}) cannot create a lock under `{path}`",
            identity.user, identity.uid, identity.gid
        ),
        "missing-after-prep" => {
            format!("declared workspace mount path `{path}` is missing after preparation")
        }
        "chmod-failed" => {
            return RunnerError::task_invocation(format!(
                "failed to restore owner write during workspace preparation: {detail}"
            ));
        }
        "still-unwritable" => format!(
            "resolved user `{}` (uid={} gid={}) still cannot use `{path}` after owner-write repair",
            identity.user, identity.uid, identity.gid
        ),
        _ => return RunnerError::task_invocation(detail.clone()),
    };
    RunnerError::task_invocation(format!(
        "{reason}\n{}\n{}",
        runtime_identity_line(
            &identity,
            &target.path,
            target.mount_kind,
            target.source.as_deref(),
            context
        ),
        safe_repair_guidance(&identity, target, context),
    ))
}

fn prepared_targets(
    plan: &WorkspaceOwnershipPlan,
    workspace_home: Option<&str>,
) -> Vec<PreparedTarget> {
    let mut prepared = Vec::new();
    let mut owned_paths = Vec::new();
    let mut verification_targets = Vec::new();
    for target in &plan.targets {
        if let Some(home) = workspace_home {
            if target.path == home && target.repair_authority != WorkspaceRepairAuthority::Forbidden
            {
                prepared.push(PreparedTarget::from_ownership(
                    target,
                    WorkspacePermissionMode::Shallow,
                ));
                if target.repair_authority == WorkspaceRepairAuthority::OwnedDisposable {
                    for suffix in [".cache", ".config", ".local"] {
                        prepared.push(PreparedTarget {
                            path: format!("{home}/{suffix}"),
                            authority: WorkspaceRepairAuthority::OwnedDisposable,
                            mode: WorkspacePermissionMode::Recursive,
                            rust_cache: None,
                            mount_kind: target.mount_kind,
                            source: target.source.clone(),
                            read_only: false,
                        });
                    }
                }
                continue;
            }
        }
        match target.repair_authority {
            WorkspaceRepairAuthority::OwnedDisposable => owned_paths.push(target.path.clone()),
            WorkspaceRepairAuthority::VerifyOnly | WorkspaceRepairAuthority::Forbidden => {
                verification_targets.push(target);
            }
        }
    }
    let owned_plan = plan_workspace_permission_prep(&owned_paths);
    for target in owned_plan.targets {
        let source = plan
            .targets
            .iter()
            .find(|candidate| candidate.path == target.path)
            .or_else(|| {
                plan.targets
                    .iter()
                    .filter(|candidate| path_is_under(&target.path, &candidate.path))
                    .max_by_key(|candidate| candidate.path.len())
            });
        prepared.push(PreparedTarget {
            path: target.path,
            authority: source
                .map(|value| value.repair_authority)
                .unwrap_or(WorkspaceRepairAuthority::OwnedDisposable),
            mode: target.mode,
            rust_cache: source.and_then(|value| value.rust_cache),
            mount_kind: source
                .map(|value| value.mount_kind)
                .unwrap_or(WorkspaceMountKind::NamedVolume),
            source: source.and_then(|value| value.source.clone()),
            read_only: source.is_some_and(|value| value.read_only),
        });
    }

    // A declared nested volume is a separate repair scope even when its path
    // sits below an image-owned cache.
    let nested_owned_targets = plan
        .targets
        .iter()
        .filter(|target| {
            target.repair_authority == WorkspaceRepairAuthority::OwnedDisposable
                && target.mount_kind != WorkspaceMountKind::Image
                && !prepared.iter().any(|existing| existing.path == target.path)
        })
        .collect::<Vec<_>>();
    for target in nested_owned_targets {
        prepared.push(PreparedTarget::from_ownership(
            target,
            WorkspacePermissionMode::Recursive,
        ));
    }

    let recursive_owned_paths = prepared
        .iter()
        .filter(|target| {
            target.authority == WorkspaceRepairAuthority::OwnedDisposable
                && target.mode == WorkspacePermissionMode::Recursive
        })
        .map(|target| target.path.clone())
        .collect::<Vec<_>>();
    for target in verification_targets.into_iter().filter(|target| {
        target.rust_cache.is_some()
            || (target.mount_kind == WorkspaceMountKind::NamedVolume
                && is_dependency_tree_path(&target.path))
            || (target.mount_kind != WorkspaceMountKind::Image
                && recursive_owned_paths
                    .iter()
                    .any(|parent| path_is_under(&target.path, parent)))
    }) {
        if !prepared.iter().any(|existing| existing.path == target.path) {
            prepared.push(PreparedTarget::from_ownership(
                target,
                WorkspacePermissionMode::Recursive,
            ));
        }
    }
    prepared
}

impl PreparedTarget {
    fn from_ownership(target: &WorkspaceOwnershipTarget, mode: WorkspacePermissionMode) -> Self {
        Self {
            path: target.path.clone(),
            authority: target.repair_authority,
            mode,
            rust_cache: target.rust_cache,
            mount_kind: target.mount_kind,
            source: target.source.clone(),
            read_only: target.read_only,
        }
    }
}

fn declared_named_volume_targets(plan: &WorkspaceOwnershipPlan) -> Vec<&WorkspaceOwnershipTarget> {
    plan.targets
        .iter()
        .filter(|target| target.mount_kind == WorkspaceMountKind::NamedVolume)
        .collect()
}

fn path_is_under(path: &str, parent: &str) -> bool {
    let path = path.trim_end_matches('/');
    let parent = parent.trim_end_matches('/');
    if parent.is_empty() || path == parent {
        return false;
    }
    if parent == "/" {
        return path.starts_with('/');
    }
    path.starts_with(parent) && path.as_bytes().get(parent.len()) == Some(&b'/')
}

fn target_for_probe_path<'a>(
    targets: &'a [PreparedTarget],
    path: &str,
) -> Option<&'a PreparedTarget> {
    targets
        .iter()
        .find(|target| target.path == path)
        .or_else(|| {
            targets
                .iter()
                .filter(|target| path_is_under(path, &target.path))
                .max_by_key(|target| target.path.len())
        })
}

pub(in crate::runner) fn rust_nested_probe_paths(
    path: &str,
    rust_cache: Option<WorkspaceRustCacheKind>,
) -> Vec<String> {
    match rust_cache {
        Some(WorkspaceRustCacheKind::RustTarget) => vec![
            format!("{path}/debug"),
            format!("{path}/debug/.cargo-build-lock"),
        ],
        Some(WorkspaceRustCacheKind::CargoGit) => vec![format!("{path}/checkouts")],
        Some(WorkspaceRustCacheKind::CargoRegistry) => vec![format!("{path}/src")],
        Some(WorkspaceRustCacheKind::CargoHome) => vec![
            format!("{path}/registry/src"),
            format!("{path}/git/checkouts"),
        ],
        None => Vec::new(),
    }
}

fn runtime_identity_line(
    identity: &ResolvedWorkspaceIdentity,
    path: &str,
    mount_kind: WorkspaceMountKind,
    source: Option<&str>,
    context: &PermissionPrepContext,
) -> String {
    format!(
        "runtime profile=`{}` project=`{}` container=`{}` service=`{}` path=`{}` user=`{}` uid={} gid={} mount={} source=`{}`",
        context.profile,
        context.project_name,
        context.container_name,
        context.service,
        path,
        identity.user,
        identity.uid,
        identity.gid,
        mount_kind_label(mount_kind),
        source.unwrap_or("-"),
    )
}

fn mount_kind_label(kind: WorkspaceMountKind) -> &'static str {
    match kind {
        WorkspaceMountKind::NamedVolume => "named-volume",
        WorkspaceMountKind::Bind => "bind",
        WorkspaceMountKind::Tmpfs => "tmpfs",
        WorkspaceMountKind::Image => "image",
    }
}

fn safe_repair_guidance(
    identity: &ResolvedWorkspaceIdentity,
    target: &PreparedTarget,
    context: &PermissionPrepContext,
) -> String {
    match target.authority {
        WorkspaceRepairAuthority::OwnedDisposable => format!(
            "safe repair (owned disposable {}): compose exec -u 0 {} chown -R {}:{} {}",
            mount_kind_label(target.mount_kind),
            context.service,
            identity.uid,
            identity.gid,
            target.path
        ),
        WorkspaceRepairAuthority::VerifyOnly | WorkspaceRepairAuthority::Forbidden
            if target.mount_kind == WorkspaceMountKind::Bind
                && target.rust_cache.is_none()
                && target.read_only =>
        {
            format!(
                "Effigy will not change read-only host bind source `{}`. If this cache must be writable, change the declared mount to read/write and grant numeric uid {} access to the source.",
                target.source.as_deref().unwrap_or("-"),
                identity.uid
            )
        }
        WorkspaceRepairAuthority::VerifyOnly | WorkspaceRepairAuthority::Forbidden
            if target.mount_kind == WorkspaceMountKind::Bind && target.rust_cache.is_none() =>
        {
            format!(
                "Effigy will not chown this host bind source `{}`. Grant numeric uid {} read/write access to the mounted path without recursively changing shared host contents.",
                target.source.as_deref().unwrap_or("-"),
                identity.uid
            )
        }
        WorkspaceRepairAuthority::VerifyOnly | WorkspaceRepairAuthority::Forbidden => format!(
            "Effigy will not chown this {} path. Isolate disposable rust caches with catalog `isolated_dirs`, or repair the host mount for uid {} without a recursive host-source chown.",
            mount_kind_label(target.mount_kind),
            identity.uid
        ),
    }
}

/// Mount points from `/proc/self/mountinfo`, with kernel octal escapes decoded
/// and trailing slashes normalized.
#[cfg(test)]
pub(in crate::runner) fn parse_mountinfo_mountpoints(raw: &str) -> BTreeSet<String> {
    raw.lines()
        .filter_map(|line| line.split_whitespace().nth(4))
        .map(|escaped| normalize_mount_path(&unescape_mountinfo_field(escaped)))
        .collect()
}

#[cfg(test)]
fn unescape_mountinfo_field(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 4 <= bytes.len() {
            let digits = &bytes[index + 1..index + 4];
            if digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                let value = digits
                    .iter()
                    .fold(0u32, |acc, digit| acc * 8 + u32::from(digit - b'0'));
                if let Ok(byte) = u8::try_from(value) {
                    decoded.push(byte);
                    index += 4;
                    continue;
                }
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
fn normalize_mount_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(all(test, unix))]
#[path = "permissions_gnu_accept.rs"]
mod gnu_accept;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::test_support::effective_container_policy;
    use effigy_catalog::volumes::ManagedVolume;
    use effigy_containers::WorkspaceOwnershipTarget;
    #[cfg(unix)]
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    #[cfg(unix)]
    use std::process::Command;

    #[cfg(unix)]
    fn current_user_spec() -> (String, u32, u32) {
        let uid = Command::new("id").arg("-u").output().expect("id -u").stdout;
        let gid = Command::new("id").arg("-g").output().expect("id -g").stdout;
        let uid_str = String::from_utf8_lossy(&uid).trim().to_owned();
        let gid_str = String::from_utf8_lossy(&gid).trim().to_owned();
        let uid_num = uid_str.parse::<u32>().expect("numeric uid");
        let gid_num = gid_str.parse::<u32>().expect("numeric gid");
        (uid_str, uid_num, gid_num)
    }

    #[cfg(unix)]
    fn run_script_local(args: &[&str], path_prefix: Option<&Path>) -> (bool, ScriptReport, String) {
        let mut cmd = Command::new("sh");
        cmd.arg("-c")
            .arg(WORKSPACE_PERMISSIONS_SCRIPT)
            .arg(WORKSPACE_PERMISSIONS_MARKER)
            .args(args);
        if let Some(prefix) = path_prefix {
            let base = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned());
            cmd.env("PATH", format!("{}:{base}", prefix.display()));
        }
        let output = cmd.output().expect("run permissions.sh");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let report = parse_script_output(&stdout).unwrap_or_else(|error| {
            panic!("parse failed ({error}): stdout={stdout} stderr={stderr}")
        });
        (output.status.success(), report, stderr)
    }

    #[cfg(unix)]
    fn encode_mountinfo_path(path: &Path) -> String {
        let raw = path.to_string_lossy();
        let trimmed = raw.trim_end_matches('/');
        let norm = if trimmed.is_empty() { "/" } else { trimmed };
        norm.replace('\\', "\\134")
            .replace(' ', "\\040")
            .replace('\t', "\\011")
            .replace('\n', "\\012")
    }

    #[cfg(unix)]
    fn write_mountinfo(dir: &Path, mounts: &[&Path]) -> std::path::PathBuf {
        let file = dir.join("mountinfo");
        let mut content = String::from("1 0 0:1 / / rw,relatime - overlay overlay rw\n");
        for (idx, mount) in mounts.iter().enumerate() {
            let id = 100 + idx;
            content.push_str(&format!(
                "{id} 1 0:{id} / {} rw,relatime - ext4 /dev/vdb rw\n",
                encode_mountinfo_path(mount)
            ));
        }
        std::fs::write(&file, content).expect("write mountinfo");
        file
    }

    /// Installs recording shims for `chown`, `chmod`, and `mkdir` in `bin/`.
    #[cfg(unix)]
    fn install_mutation_spy(root: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let bin = root.join("spy-bin");
        let log = root.join("mutations.log");
        std::fs::create_dir_all(&bin).expect("spy bin");
        for tool in ["chown", "chmod", "mkdir"] {
            let real = Command::new("sh")
                .args(["-c", &format!("command -v {tool}")])
                .output()
                .expect("which");
            let real_path = String::from_utf8_lossy(&real.stdout).trim().to_owned();
            let shim = bin.join(tool);
            std::fs::write(
                &shim,
                format!(
                    "#!/bin/sh\nprintf '%s:%s\\n' '{tool}' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
                    log.display(),
                    real_path
                ),
            )
            .expect("write spy");
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))
                .expect("chmod spy");
        }
        (bin, log)
    }

    #[cfg(unix)]
    fn read_mutations(log: &Path) -> String {
        std::fs::read_to_string(log).unwrap_or_default()
    }

    // -----------------------------------------------------------------------
    // Data-safety rule 1: Refuse a detached volume before any ownership change.
    // -----------------------------------------------------------------------
    #[cfg(unix)]
    #[test]
    fn temp_tree_detached_volume_refuses_before_any_mutation() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let (user, _, _) = current_user_spec();
        let (spy_bin, log) = install_mutation_spy(root);

        let detached = root.join("target");
        let missing_owned = root.join("missing-owned");
        let symlink_detached = root.join("sym-vol");
        let outside = root.join("outside");
        std::fs::create_dir_all(&detached).expect("detached dir");
        std::fs::create_dir_all(&outside).expect("outside dir");
        std::fs::set_permissions(&detached, std::fs::Permissions::from_mode(0o500)).expect("ro");
        symlink(&outside, &symlink_detached).expect("symlink detached");
        let mountinfo = write_mountinfo(root, &[]);

        // Repair mode: refuses detached volumes BEFORE mkdir, chown, or chmod,
        // even when a detached mountpoint was replaced by a symlink or is a
        // shared volume outside prep scope.
        let (ok, report, _) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                detached.to_str().unwrap(),
                "--named-volume",
                symlink_detached.to_str().unwrap(),
                "--owned-recursive",
                detached.to_str().unwrap(),
                "--owned-recursive",
                missing_owned.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(!ok, "detached volume must fail repair");
        assert_eq!(
            report.detached,
            vec![
                detached.to_string_lossy().into_owned(),
                symlink_detached.to_string_lossy().into_owned()
            ]
        );
        assert!(!missing_owned.exists(), "must not mkdir after detach");
        assert_eq!(
            read_mutations(&log),
            "",
            "detached volume must stop before any mkdir/chown/chmod"
        );

        // --check mode: reports detached volumes without probing under them
        // (including extra env paths beneath the detached volume).
        let extra_under = detached.join("bun/install");
        let (ok_chk, chk_report, _) = run_script_local(
            &[
                "--check",
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                detached.to_str().unwrap(),
                "--verify",
                detached.to_str().unwrap(),
                "--extra",
                extra_under.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(ok_chk, "check mode succeeds with detached findings");
        assert_eq!(
            chk_report.detached,
            vec![detached.to_string_lossy().into_owned()]
        );
        assert!(
            chk_report.findings.is_empty(),
            "must not probe host dir or extra paths under detached volume: {:?}",
            chk_report.findings
        );
        assert_eq!(read_mutations(&log), "");
        std::fs::set_permissions(&detached, std::fs::Permissions::from_mode(0o755)).ok();
    }

    // -----------------------------------------------------------------------
    // Data-safety rule 2: Never change ownership on a host folder, or on a
    // shared or external volume.
    // -----------------------------------------------------------------------
    #[cfg(unix)]
    #[test]
    fn temp_tree_never_mutates_host_bind_shared_or_external_volumes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let (user, _, _) = current_user_spec();
        let (spy_bin, log) = install_mutation_spy(root);

        let host_bind = root.join("host-bind");
        let shared_vol = root.join("shared-vol");
        let external_rust = root.join("external-rust");
        let ro_child = root.join("ro-child");
        for dir in [&host_bind, &shared_vol, &external_rust, &ro_child] {
            std::fs::create_dir_all(dir).expect("mkdir");
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).expect("ro");
        }
        let mountinfo = write_mountinfo(root, &[&shared_vol, &external_rust]);

        // Unwritable host bind (--verify-required) fails without chown/chmod.
        let (ok, report, _) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--verify-required",
                host_bind.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(!ok);
        assert_eq!(
            report.failure.as_ref().map(|(c, _, _)| c.as_str()),
            Some("unwritable")
        );
        assert_eq!(read_mutations(&log), "", "host bind must never be mutated");

        // Unwritable shared volume (--verify) fails without chown/chmod.
        let (ok, report, _) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                shared_vol.to_str().unwrap(),
                "--verify",
                shared_vol.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(!ok);
        assert_eq!(
            report.failure.as_ref().map(|(c, _, _)| c.as_str()),
            Some("unwritable")
        );
        assert_eq!(
            read_mutations(&log),
            "",
            "shared volume must never be mutated"
        );

        // External/forbidden rust cache fails immediately with forbidden-rust.
        let (ok, report, _) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                external_rust.to_str().unwrap(),
                "--forbidden-rust",
                external_rust.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(!ok);
        assert_eq!(
            report.failure.as_ref().map(|(c, _, _)| c.as_str()),
            Some("forbidden-rust")
        );
        assert_eq!(
            read_mutations(&log),
            "",
            "external volume must never be mutated"
        );

        // Read-only child mount (--ro-child) is verified for presence/no-symlink
        // and never mutated or write-probed.
        let (ok, report, _) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--ro-child",
                ro_child.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(ok && report.ok);
        assert_eq!(read_mutations(&log), "", "ro-child must never be mutated");

        for dir in [&host_bind, &shared_vol, &external_rust, &ro_child] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).ok();
        }
    }

    // -----------------------------------------------------------------------
    // Data-safety rule 3: Skip mounts inside the tree, and never follow a symlink.
    // -----------------------------------------------------------------------
    #[cfg(unix)]
    #[test]
    fn temp_tree_skips_child_mounts_and_never_follows_symlinks() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let (_, uid, gid) = current_user_spec();
        // Use a foreign target gid so `find ! ( -user uid -a -group foreign_gid )`
        // genuinely matches every owned file and invokes `chown`. A dry-run `chown`
        // spy records every resolved path (handling `-execdir` relative `./name`
        // arguments via `$PWD`) without mutating on-disk ownership.
        let foreign_gid = gid.saturating_add(1);
        let foreign_user = format!("{uid}:{foreign_gid}");
        let spy_bin = root.join("chown-spy-bin");
        let chown_log = root.join("chown-targets.log");
        std::fs::create_dir_all(&spy_bin).expect("spy bin");
        let chown_shim = spy_bin.join("chown");
        std::fs::write(
            &chown_shim,
            format!(
                "#!/bin/sh\nseen=0\nfor arg in \"$@\"; do\n  if [ \"$seen\" -eq 1 ]; then\n    case \"$arg\" in\n      /*) printf '%s\\n' \"$arg\" >> '{}' ;;\n      *) printf '%s/%s\\n' \"$(pwd -P)\" \"${{arg#./}}\" >> '{}' ;;\n    esac\n  elif [ \"$arg\" = '--' ]; then\n    seen=1\n  fi\ndone\nexit 0\n",
                chown_log.display(),
                chown_log.display()
            ),
        )
        .expect("write chown spy");
        std::fs::set_permissions(&chown_shim, std::fs::Permissions::from_mode(0o755))
            .expect("chmod chown spy");

        let owned = root.join("owned");
        let inside_file = owned.join("inside.txt");
        let declared_child = owned.join("declared-bind");
        let undeclared_child = owned.join("undeclared mount\\child");
        let outside = root.join("outside");
        std::fs::create_dir_all(&declared_child).expect("declared child");
        std::fs::create_dir_all(&undeclared_child).expect("undeclared child");
        std::fs::create_dir_all(&outside).expect("outside");
        std::fs::write(&inside_file, b"owned").expect("inside file");
        std::fs::write(declared_child.join("host.txt"), b"host").expect("host file");
        std::fs::write(undeclared_child.join("extra.txt"), b"extra").expect("extra file");
        let secret = outside.join("secret.txt");
        std::fs::write(&secret, b"secret").expect("secret");
        let escape_file_link = owned.join("escape-link");
        let escape_dir_link = owned.join("escape-dir-link");
        symlink(&secret, &escape_file_link).expect("file symlink");
        symlink(&outside, &escape_dir_link).expect("dir symlink");

        // `undeclared_child` (with a space and backslash) is listed ONLY in
        // mountinfo, not in --boundary, proving mountinfo child-mount pruning
        // and awk octal-escape handling directly.
        let mountinfo = write_mountinfo(root, &[&owned, &undeclared_child]);

        let (_ok, _report, _stderr) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &foreign_user,
                "--named-volume",
                owned.to_str().unwrap(),
                "--boundary",
                declared_child.to_str().unwrap(),
                "--owned-recursive",
                owned.to_str().unwrap(),
                "--ro-child",
                declared_child.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        let chowned = std::fs::read_to_string(&chown_log).unwrap_or_default();
        assert!(
            chowned.lines().any(|line| line.ends_with("/inside.txt")),
            "repair must actually invoke chown on owned entries (non-vacuous): {chowned}"
        );
        for forbidden in [
            "declared-bind",
            "host.txt",
            "undeclared mount\\child",
            "extra.txt",
            "escape-link",
            "escape-dir-link",
            "secret.txt",
            "/outside",
        ] {
            assert!(
                !chowned.contains(forbidden),
                "child mounts and symlink targets must never be passed to chown ({forbidden}): {chowned}"
            );
        }

        // A symlink at a target path itself must fail closed before any chown.
        let _ = std::fs::remove_file(&chown_log);
        let sym_target = root.join("sym-target");
        symlink(&outside, &sym_target).expect("sym target");
        let (ok, report, _) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &foreign_user,
                "--owned-recursive",
                sym_target.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(!ok, "symlink target must fail");
        assert_eq!(
            report.failure.as_ref().map(|(c, _, _)| c.as_str()),
            Some("symlink")
        );
        assert_eq!(
            std::fs::read_to_string(&chown_log).unwrap_or_default(),
            "",
            "symlink target must stop before any chown"
        );
    }

    // -----------------------------------------------------------------------
    // Data-safety rule 4: If a mount can't be identified, leave it alone and report it.
    // -----------------------------------------------------------------------
    #[cfg(unix)]
    #[test]
    fn temp_tree_unidentifiable_mount_is_left_alone_and_reported() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let (user, _, _) = current_user_spec();
        let (spy_bin, log) = install_mutation_spy(root);

        let vol = root.join("mystery-vol");
        std::fs::create_dir_all(&vol).expect("vol");
        std::fs::set_permissions(&vol, std::fs::Permissions::from_mode(0o500)).expect("ro");

        // Malformed mountinfo entry: missing `- <fstype> <source>`.
        let bad_mountinfo = root.join("bad-mountinfo");
        std::fs::write(
            &bad_mountinfo,
            format!(
                "200 1 0:200 / {} rw,relatime\n",
                encode_mountinfo_path(&vol)
            ),
        )
        .expect("write bad mountinfo");

        let (ok, report, _) = run_script_local(
            &[
                "--mountinfo",
                bad_mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                vol.to_str().unwrap(),
                "--owned-recursive",
                vol.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(!ok, "unidentifiable mount must refuse repair");
        assert_eq!(report.unidentified.len(), 1);
        assert_eq!(report.unidentified[0].0, vol.to_string_lossy());
        assert_eq!(
            read_mutations(&log),
            "",
            "unidentifiable mount must be left completely untouched"
        );

        // --check mode reports UNIDENTIFIED and does not probe under it.
        let (ok_chk, chk_report, _) = run_script_local(
            &[
                "--check",
                "--mountinfo",
                bad_mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                vol.to_str().unwrap(),
                "--verify",
                vol.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(ok_chk && chk_report.ok);
        assert_eq!(chk_report.unidentified.len(), 1);
        assert!(chk_report.findings.is_empty());

        // Empty or missing mountinfo fails closed with zero mutations.
        let empty_mountinfo = root.join("empty-mountinfo");
        std::fs::write(&empty_mountinfo, "").expect("empty mountinfo");
        let (ok_empty, empty_report, _) = run_script_local(
            &[
                "--mountinfo",
                empty_mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                vol.to_str().unwrap(),
                "--owned-recursive",
                vol.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(!ok_empty);
        assert_eq!(
            empty_report.failure.as_ref().map(|(c, _, _)| c.as_str()),
            Some("mountinfo-error")
        );
        assert_eq!(read_mutations(&log), "");
        std::fs::set_permissions(&vol, std::fs::Permissions::from_mode(0o755)).ok();
    }

    // -----------------------------------------------------------------------
    // Adversarial path names: spaces, newlines, leading dash, glob chars.
    // -----------------------------------------------------------------------
    #[cfg(unix)]
    #[test]
    fn temp_tree_handles_spaces_newlines_leading_dashes_and_globs() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let (user, _, _) = current_user_spec();

        let spaced = root.join("dir with spaces");
        let newlined = root.join("dir\nwith\nnewline");
        let slashed = root.join("dir\\with\\backslash");
        let dashed = root.join("-leading-dash");
        let globbed = root.join("glob[1]*?");
        let child_with_nl = spaced.join("child mount\nname");
        for dir in [
            &spaced,
            &newlined,
            &slashed,
            &dashed,
            &globbed,
            &child_with_nl,
        ] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        std::fs::write(spaced.join("-dash file.txt"), b"ok").expect("write");
        std::fs::write(newlined.join("line\nfile.txt"), b"ok").expect("write");
        std::fs::write(slashed.join("back\\slash.txt"), b"ok").expect("write");
        std::fs::write(dashed.join("--weird"), b"ok").expect("write");
        std::fs::write(globbed.join("a*b?c[1]"), b"ok").expect("write");

        let mountinfo = write_mountinfo(
            root,
            &[
                &spaced,
                &newlined,
                &slashed,
                &dashed,
                &globbed,
                &child_with_nl,
            ],
        );

        let (ok, report, stderr) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                spaced.to_str().unwrap(),
                "--named-volume",
                newlined.to_str().unwrap(),
                "--named-volume",
                slashed.to_str().unwrap(),
                "--named-volume",
                dashed.to_str().unwrap(),
                "--named-volume",
                globbed.to_str().unwrap(),
                "--boundary",
                child_with_nl.to_str().unwrap(),
                "--owned-recursive",
                spaced.to_str().unwrap(),
                "--owned-recursive",
                newlined.to_str().unwrap(),
                "--owned-recursive",
                slashed.to_str().unwrap(),
                "--owned-recursive",
                dashed.to_str().unwrap(),
                "--owned-recursive",
                globbed.to_str().unwrap(),
            ],
            None,
        );
        assert!(
            ok && report.ok,
            "repair failed: report={report:?} stderr={stderr}"
        );

        // --check mode with a symlink on a newline-containing path preserves the
        // exact path byte-for-byte through NUL-delimited output.
        let nl_link = root.join("link\nwith spaces");
        symlink(&dashed, &nl_link).expect("nl symlink");
        let (ok_chk, chk_report, _) = run_script_local(
            &[
                "--check",
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--verify",
                nl_link.to_str().unwrap(),
                "--verify",
                dashed.to_str().unwrap(),
            ],
            None,
        );
        assert!(ok_chk && chk_report.ok);
        assert_eq!(
            chk_report.findings,
            vec![("symlink".to_owned(), nl_link.to_string_lossy().into_owned())]
        );
    }

    // -----------------------------------------------------------------------
    // Repair & --check semantics on real temp trees.
    // -----------------------------------------------------------------------
    #[cfg(unix)]
    #[test]
    fn temp_tree_repair_creates_missing_dir_and_restores_owner_write_without_world_write() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let (user, _, _) = current_user_spec();

        let missing_owned = root.join("fresh-vol");
        let ro_owned = root.join("ro-vol");
        let ro_file = ro_owned.join("lock");
        std::fs::create_dir_all(&ro_owned).expect("ro-vol");
        std::fs::write(&ro_file, b"lock").expect("lock");
        std::fs::set_permissions(&ro_file, std::fs::Permissions::from_mode(0o400))
            .expect("ro file");
        std::fs::set_permissions(&ro_owned, std::fs::Permissions::from_mode(0o500))
            .expect("ro dir");
        let mountinfo = write_mountinfo(root, &[&missing_owned, &ro_owned]);

        let (ok, report, stderr) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                missing_owned.to_str().unwrap(),
                "--named-volume",
                ro_owned.to_str().unwrap(),
                "--owned-recursive",
                missing_owned.to_str().unwrap(),
                "--owned-recursive",
                ro_owned.to_str().unwrap(),
                "--nested",
                ro_owned.to_str().unwrap(),
                ro_file.to_str().unwrap(),
            ],
            None,
        );
        assert!(
            ok && report.ok,
            "repair failed: report={report:?} stderr={stderr}"
        );
        assert!(
            missing_owned.is_dir(),
            "missing owned target must be created"
        );
        let dir_mode = std::fs::metadata(&ro_owned).expect("meta").mode() & 0o777;
        let file_mode = std::fs::metadata(&ro_file).expect("meta").mode() & 0o777;
        assert_eq!(dir_mode & 0o700, 0o700, "owner rwx restored: {dir_mode:o}");
        assert_eq!(
            dir_mode & 0o002,
            0,
            "must never become world-writable: {dir_mode:o}"
        );
        assert_eq!(file_mode & 0o600, 0o600, "owner rw restored: {file_mode:o}");
        assert_eq!(
            file_mode & 0o002,
            0,
            "file must never become world-writable: {file_mode:o}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn temp_tree_check_mode_is_read_only_and_short_circuits_nested_probes() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let (user, _, _) = current_user_spec();
        let (spy_bin, log) = install_mutation_spy(root);

        let target = root.join("target");
        let debug = target.join("debug");
        let lock = debug.join(".cargo-build-lock");
        std::fs::create_dir_all(&debug).expect("debug");
        std::fs::write(&lock, b"").expect("lock");
        // Make debug unwritable; lock is also unwritable, so short-circuiting
        // must report debug and stop before probing lock.
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o400)).expect("ro lock");
        std::fs::set_permissions(&debug, std::fs::Permissions::from_mode(0o500)).expect("ro debug");
        let mountinfo = write_mountinfo(root, &[&target]);

        let (ok, report, _) = run_script_local(
            &[
                "--check",
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                target.to_str().unwrap(),
                "--verify",
                target.to_str().unwrap(),
                "--nested",
                target.to_str().unwrap(),
                debug.to_str().unwrap(),
                "--nested",
                target.to_str().unwrap(),
                lock.to_str().unwrap(),
            ],
            Some(&spy_bin),
        );
        assert!(ok && report.ok);
        assert_eq!(
            report.findings,
            vec![(
                "unwritable".to_owned(),
                debug.to_string_lossy().into_owned()
            )]
        );
        assert_eq!(read_mutations(&log), "", "--check must never mutate");

        std::fs::set_permissions(&debug, std::fs::Permissions::from_mode(0o755)).ok();
        std::fs::set_permissions(&lock, std::fs::Permissions::from_mode(0o644)).ok();
    }

    #[cfg(unix)]
    #[test]
    fn temp_tree_mounts_only_and_preflight_refusals() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let (user, _, _) = current_user_spec();
        let vol = root.join("vol");
        std::fs::create_dir_all(&vol).expect("vol");
        let mountinfo = write_mountinfo(root, &[&vol]);

        // --mounts-only succeeds when mounted.
        let (ok, report, _) = run_script_local(
            &[
                "--mounts-only",
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--named-volume",
                vol.to_str().unwrap(),
            ],
            None,
        );
        assert!(ok && report.ok);

        // Missing --verify-required child mount fails before parent repair.
        let missing_child = vol.join("missing-child");
        let (ok, report, _) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                &user,
                "--owned-recursive",
                vol.to_str().unwrap(),
                "--verify-required",
                missing_child.to_str().unwrap(),
            ],
            None,
        );
        assert!(!ok);
        assert_eq!(
            report.failure.as_ref().map(|(c, _, _)| c.as_str()),
            Some("missing-mount")
        );

        // Root uid (0) is refused in repair mode.
        let (ok, report, _) = run_script_local(
            &[
                "--mountinfo",
                mountinfo.to_str().unwrap(),
                "--user",
                "0",
                "--owned-recursive",
                vol.to_str().unwrap(),
            ],
            None,
        );
        assert!(!ok);
        assert_eq!(
            report.failure.as_ref().map(|(c, _, _)| c.as_str()),
            Some("root-uid")
        );
    }

    // -----------------------------------------------------------------------
    // Planning, mountinfo parsing, and deadline/hung-child enforcement.
    // -----------------------------------------------------------------------
    #[test]
    fn parse_mountinfo_mountpoints_handles_escapes_trailing_slashes_and_malformed_lines() {
        let raw = "\
1 0 0:1 / / rw,relatime - overlay overlay rw
2 1 0:2 / /workspace/cache/ rw - ext4 /dev/vdb rw
301 210 0:70 / /mnt/my\\040dir rw - virtiofs mac rw
302 210 0:71 / /mnt/tab\\011x rw - virtiofs mac rw
303 210 0:72 / /mnt/back\\134slash rw - virtiofs mac rw
304 210 0:73 / /mnt/nl\\012x rw - virtiofs mac rw
305 210 0:74 / /mnt/literal\\zz rw - virtiofs mac rw
306 210 0:75 / /mnt/over\\777 rw - virtiofs mac rw

short line
";
        let mounted = parse_mountinfo_mountpoints(raw);
        for expected in [
            "/",
            "/workspace/cache",
            "/mnt/my dir",
            "/mnt/tab\tx",
            "/mnt/back\\slash",
            "/mnt/nl\nx",
            "/mnt/literal\\zz",
            "/mnt/over\\777",
        ] {
            assert!(
                mounted.contains(expected),
                "missing {expected} in {mounted:?}"
            );
        }
        assert_eq!(mounted.len(), 8);
    }

    #[test]
    fn prepared_targets_and_args_preserve_authority_home_expansion_and_nested_scopes() {
        let plan = WorkspaceOwnershipPlan {
            targets: vec![
                WorkspaceOwnershipTarget {
                    path: "/home/dev".to_owned(),
                    mount_kind: WorkspaceMountKind::Image,
                    source: None,
                    repair_authority: WorkspaceRepairAuthority::OwnedDisposable,
                    rust_cache: None,
                    read_only: false,
                },
                WorkspaceOwnershipTarget {
                    path: "/home/dev/.config/composer".to_owned(),
                    mount_kind: WorkspaceMountKind::Bind,
                    source: Some("/Users/dev/.composer".to_owned()),
                    repair_authority: WorkspaceRepairAuthority::VerifyOnly,
                    rust_cache: None,
                    read_only: false,
                },
                WorkspaceOwnershipTarget {
                    path: "/workspace/target".to_owned(),
                    mount_kind: WorkspaceMountKind::NamedVolume,
                    source: Some("demo-target".to_owned()),
                    repair_authority: WorkspaceRepairAuthority::OwnedDisposable,
                    rust_cache: Some(WorkspaceRustCacheKind::RustTarget),
                    read_only: false,
                },
                WorkspaceOwnershipTarget {
                    path: "/var/www/app/vendor".to_owned(),
                    mount_kind: WorkspaceMountKind::NamedVolume,
                    source: Some("shared-vendor".to_owned()),
                    repair_authority: WorkspaceRepairAuthority::Forbidden,
                    rust_cache: None,
                    read_only: false,
                },
            ],
        };

        let targets = prepared_targets(&plan, Some("/home/dev"));
        let declared = declared_named_volume_targets(&plan);
        // Derived home subpaths (.cache/.config/.local) are NOT declared mountpoints.
        assert_eq!(
            declared.iter().map(|t| t.path.as_str()).collect::<Vec<_>>(),
            vec!["/workspace/target", "/var/www/app/vendor"]
        );
        let args = build_repair_args("dev", &plan, &targets, &declared);
        assert!(args
            .windows(2)
            .any(|w| w == ["--owned-shallow", "/home/dev"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--owned-recursive", "/home/dev/.config"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--verify-required", "/home/dev/.config/composer"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--boundary", "/home/dev/.config/composer"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--owned-recursive", "/workspace/target"]));
        // Forbidden dependency volume is still verify-required (probed, never chowned).
        assert!(args
            .windows(2)
            .any(|w| w == ["--verify-required", "/var/www/app/vendor"]));
        assert!(!args
            .windows(2)
            .any(|w| w == ["--owned-recursive", "/var/www/app/vendor"]));

        // Doctor check args always include --check and the nested Rust probe paths.
        let check_args = build_check_args("dev", &plan, &["/opt/bun/install".to_owned()]);
        assert_eq!(check_args[0], "--check");
        assert!(check_args
            .windows(2)
            .any(|w| w == ["--extra", "/opt/bun/install"]));
        assert!(check_args.windows(3).any(|w| {
            w == [
                "--nested",
                "/workspace/target",
                "/workspace/target/debug/.cargo-build-lock",
            ]
        }));
    }

    #[test]
    fn doctor_distinguishes_no_user_stopped_and_unavailable_before_spawning() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut policy =
            effective_container_policy("dev", "demo", "workspace", temp.path().join("compose.yml"));
        policy.workspace_user = None;
        assert_eq!(
            diagnose_workspace_ownership(temp.path(), &policy, Ok(true), &[], None).status,
            WorkspaceOwnershipProbeStatus::NotProbedNoUser
        );
        policy.workspace_user = Some("dev".to_owned());
        assert_eq!(
            diagnose_workspace_ownership(temp.path(), &policy, Ok(false), &[], None).status,
            WorkspaceOwnershipProbeStatus::NotProbedStopped
        );
        assert_eq!(
            diagnose_workspace_ownership(
                temp.path(),
                &policy,
                Err("colima down".to_owned()),
                &[],
                None,
            )
            .status,
            WorkspaceOwnershipProbeStatus::Unavailable
        );
    }

    #[cfg(unix)]
    #[test]
    fn bulk_production_constructor_bounds_and_reaps_a_hung_child() {
        let _lock = crate::contract_test_support::lock_test();
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let compose = root.join("compose.yml");
        std::fs::write(
            &compose,
            "services:\n  workspace:\n    image: alpine\n    volumes:\n      - demo-target:/workspace/target\nvolumes:\n  demo-target:\n",
        )
        .expect("compose");
        let mut policy = effective_container_policy("dev", "demo", "workspace", compose);
        policy.workspace_user = Some("dev".to_owned());
        policy.managed_volumes = vec![ManagedVolume {
            name: "demo-target".to_owned(),
            service: "workspace".to_owned(),
            persist: true,
            size_bytes: None,
            mount_point: None,
            mount_target: Some("/workspace/target".to_owned()),
        }];
        let bin = root.join("bin");
        let pid_file = root.join("hung-pids");
        std::fs::create_dir_all(&bin).expect("bin");
        let docker = bin.join("docker");
        std::fs::write(
            &docker,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$$\" > '{}'\nsleep 300 &\nprintf '%s\\n' \"$!\" >> '{}'\nwait\n",
                pid_file.display(),
                pid_file.display(),
            ),
        )
        .expect("fake docker");
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let base_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned());
        let _env = crate::contract_test_support::EnvGuard::set_many(&[
            ("EFFIGY_COMPOSE_BACKEND", Some("docker".to_owned())),
            ("PATH", Some(format!("{}:{base_path}", bin.display()))),
        ]);

        // Expired caller deadline does not spawn at all.
        let expired = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        let err = ensure_workspace_permissions_ready_bounded(
            root,
            &policy,
            None,
            true,
            Some(expired),
            Duration::from_secs(5),
        )
        .expect_err("expired deadline must fail");
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(!pid_file.exists(), "expired deadline must not spawn");

        // Tight timeout bounds and reaps the hung child and its descendant.
        let started = Instant::now();
        let err = ensure_workspace_permissions_ready_bounded(
            root,
            &policy,
            None,
            true,
            None,
            Duration::from_millis(250),
        )
        .expect_err("hung script must time out");
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let pids: Vec<i32> = std::fs::read_to_string(&pid_file)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse::<i32>().ok())
            .collect();
        assert!(
            pids.len() >= 2,
            "hung fixture must have spawned leader + child: {pids:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if pids
                .iter()
                .all(|&pid| nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err())
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        for pid in pids {
            assert!(
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err(),
                "leaked pid {pid} after timeout"
            );
        }
    }
}
