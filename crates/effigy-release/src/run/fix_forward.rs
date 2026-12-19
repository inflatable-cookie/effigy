//! Preserve a settled failed publish before starting its next patch.

use std::fs;
use std::path::{Component, Path};

use effigy_kernel::fs::{DirFd, FileName};
use effigy_kernel::id::RunId;
use effigy_kernel::outcome::WorkloadOutcome;
use effigy_kernel::run::{Effect, Run, RunStatus};
use semver::Version;
use serde_json::json;

use super::kernel::{COMMIT_PUSH_EFFECT, TAG_PUSH_EFFECT, TASK_PUBLISH_EFFECT};
use super::{
    approver_name, invoke_release_task, now, verify_artifact_digests, Committed, RecordTargetState,
    ReleaseCheckpoint, ReleaseEffects, ReleaseReceipt, ReleaseRecord, ReleaseRunRequest,
    ReleaseRunStatus, ReleaseSession, ReleaseStage, ReleaseTaskSubject,
};
use crate::pipeline::{
    plan_release_pipeline_scoped, IdentityKind, ReleasePipelinePlan, TargetKind,
};
use crate::ReleaseError;

fn refused(reason: impl std::fmt::Display) -> ReleaseError {
    ReleaseError::TaskInvocation(format!("release recovery refused: {reason}"))
}

fn plan(
    request: &ReleaseRunRequest,
    record: &ReleaseRecord,
) -> Result<ReleasePipelinePlan, ReleaseError> {
    if !request.identities.is_empty()
        && !crate::same_identity_selection(&request.identities, &record.selected_identities)
    {
        return Err(refused(
            "`--identity` must match the failed release's selection; omit it to reuse that selection",
        ));
    }
    let version = request
        .version_override
        .as_ref()
        .ok_or_else(|| refused("`--after-failed` requires an explicit `--version <patch>`"))?;
    if !matches!(
        request.to,
        Some(
            ReleaseStage::Validate
                | ReleaseStage::PreGates
                | ReleaseStage::Prepare
                | ReleaseStage::Certify
        )
    ) {
        return Err(refused(
            "`--after-failed` requires `--to` at or before certify",
        ));
    }
    let plan = plan_release_pipeline_scoped(
        &request.repo_root,
        Some(version),
        &record.selected_identities,
    )?;
    if !plan.ready {
        return Err(refused(plan.blockers.join("; ")));
    }
    Ok(plan)
}

pub(super) struct PreservedPatch {
    pub plan: ReleasePipelinePlan,
    pub head: String,
    pub branch: String,
}

pub(super) fn preserve(
    requested: &str,
    request: &ReleaseRunRequest,
    record: Option<&ReleaseRecord>,
    checkpoint: Option<&ReleaseCheckpoint>,
    session: &ReleaseSession,
    effects: &mut dyn ReleaseEffects,
    run: &mut Run<'_>,
) -> Result<PreservedPatch, ReleaseError> {
    let record = record.ok_or_else(|| refused("this checkout has no release Run"))?;
    let state = session.state_for_owner();
    let id = record.release_id.parse::<RunId>().map_err(refused)?;
    if requested.trim() != record.release_id {
        return Err(refused(format!(
            "name this checkout's active release Run {id}"
        )));
    }
    if checkpoint != Some(&record.checkpoint(&state.record_path))
        || Path::new(&record.root) != session.repo_root
    {
        return Err(refused("the release record and owner checkpoint disagree"));
    }
    let prior_run = record.run_id.parse::<RunId>().map_err(refused)?;
    let RunStatus::Closed {
        workload: WorkloadOutcome::Failed { .. },
        complete: true,
        effects: journal,
    } = session.journal_status(prior_run)?
    else {
        return Err(refused(
            "the failed invocation must have a settled, recorded failure",
        ));
    };
    if record.status != ReleaseRunStatus::Failed
        || record.stage() != Some(ReleaseStage::Certify)
        || record.pushed_commit
        || !record.decisions.is_empty()
        || !record.verifications.is_empty()
    {
        return Err(refused("only a failed publish after certify is eligible"));
    }

    let candidate = record
        .candidate_commit
        .as_deref()
        .ok_or_else(|| refused("the failed release has no candidate"))?;
    let head = effects.head_commit(run)?;
    let branch = effects.current_branch(run)?;
    if record.branch.as_deref() != Some(branch.as_str())
        || !effects.working_tree_clean(run)?
        || head == candidate
        || !effects.is_ancestor(run, candidate, &head)?
    {
        return Err(refused(
            "a clean descendant of the tagged candidate on the original release branch is required",
        ));
    }
    let plan = plan(request, record)?;
    let [identity] = record.identities.as_slice() else {
        return Err(refused("one tagged semver identity is required"));
    };
    let [next] = plan.identities.as_slice() else {
        return Err(refused(
            "the next patch must keep the same tagged semver identity",
        ));
    };
    let old_version = identity
        .identity
        .as_deref()
        .and_then(|value| Version::parse(value).ok())
        .ok_or_else(|| refused("the failed release has no recorded semver version"))?;
    let next_version = old_version
        .patch
        .checked_add(1)
        .map(|patch| Version::new(old_version.major, old_version.minor, patch))
        .ok_or_else(|| refused("the failed release version has no next patch"))?;
    let tag = identity
        .tag
        .as_deref()
        .ok_or_else(|| refused("the failed release has no recorded tag"))?;
    let tag_format = next
        .tag_format
        .as_deref()
        .ok_or_else(|| refused("the next patch must declare a tag format"))?;
    if identity.kind != IdentityKind::Semver.label()
        || next.kind != IdentityKind::Semver
        || identity.name != next.name
        || !old_version.pre.is_empty()
        || !old_version.build.is_empty()
        || next.current_version.as_ref() != Some(&old_version)
        || next.next_version.as_ref() != Some(&next_version)
        || crate::format_release_tag(tag_format, &old_version) != tag
    {
        return Err(refused(format!(
            "the same tagged identity must advance from {old_version} to {next_version}"
        )));
    }
    let new_tag = next
        .tag
        .as_deref()
        .filter(|next_tag| *next_tag != tag)
        .ok_or_else(|| refused("the next patch needs a different tag"))?;
    let [tag_target, task_target] = record.targets.as_slice() else {
        return Err(refused(
            "one published tag followed by one failed task target is required",
        ));
    };
    let [next_tag_target, next_task_target] = plan.targets.as_slice() else {
        return Err(refused(
            "the next patch must keep the same tag and task targets",
        ));
    };
    if tag_target.kind != TargetKind::Tag.label()
        || tag_target.state != RecordTargetState::Published
        || task_target.kind != TargetKind::Task.label()
        || !matches!(
            task_target.state,
            RecordTargetState::Unknown | RecordTargetState::Failed
        )
        || !task_target.destinations.is_empty()
        || next_tag_target.kind != TargetKind::Tag
        || next_tag_target.name != tag_target.name
        || next_task_target.kind != TargetKind::Task
        || next_task_target.name != task_target.name
        || !matches!(tag_target.destinations.as_slice(), [destination]
            if destination.identity.as_ref() == Some(&identity.name)
                && destination.destination == tag && destination.commit == candidate)
    {
        return Err(refused("the record must identify the published candidate tag and one failed or unknown task target"));
    }
    let task = next_task_target
        .task
        .as_deref()
        .ok_or_else(|| refused("the task target has no publisher"))?;
    check_publish_journal(&journal, tag, candidate, &task_target.name, task)?;
    let check = next_task_target
        .check
        .as_deref()
        .ok_or_else(|| refused("the task target needs a recovery-capable check"))?;
    if check == task {
        return Err(refused(
            "the task target's check and publisher must be distinct",
        ));
    }
    if !plan
        .approvals
        .iter()
        .any(|stage| stage == ReleaseStage::Publish.label())
    {
        return Err(refused("the next patch must require publish approval"));
    }

    let tag_object = effects.matching_annotated_tag(run, tag, candidate)?;
    if effects.local_tag_commit(run, new_tag)?.is_some()
        || effects.remote_tag_commit(run, new_tag)?.is_some()
    {
        return Err(refused(format!(
            "the next patch tag `{new_tag}` already exists"
        )));
    }
    let original_record = fs::read(&state.record_path).map_err(refused)?;
    let original_receipt = fs::read(
        state
            .record_path
            .with_file_name(super::RELEASE_RECEIPT_FILE),
    )
    .map_err(refused)?;
    if serde_json::from_slice::<ReleaseRecord>(&original_record).map_err(refused)? != *record
        || original_receipt
            != serde_json::to_vec_pretty(&ReleaseReceipt::from_record(record)).map_err(refused)?
    {
        return Err(refused(
            "the record and receipt must agree at the failed checkpoint",
        ));
    }

    let archive = session.prepare_failed_history(id)?;
    let exchange = session.prepare_child(&archive, &run.id().to_string())?;
    let outcome = invoke_release_task(
        effects,
        run,
        record,
        &state.candidate_dir,
        check,
        ReleaseStage::Publish,
        ReleaseTaskSubject::Target(&task_target.name),
        Some(exchange.path()),
    )?;
    let evidence = match outcome.output {
        Ok(Some(output)) if outcome.response.success && output.reconciled
            && output.committed == Committed::No && output.destinations.is_empty() => output.note,
        _ => None,
    }.ok_or_else(|| refused(format!(
        "check `{check}` did not prove all prior attempts are terminal and the task published nothing{}",
        super::stderr_suffix(&outcome.response)
    )))?;

    let archived_candidate = session.prepare_child(&archive, "candidate")?;
    copy_candidate(session, run, &state.candidate_dir, &archived_candidate)?;
    let mut artifacts = record.artifacts.clone();
    for file in artifacts
        .iter_mut()
        .flat_map(|artifact| &mut artifact.files)
    {
        let relative = Path::new(&file.path)
            .strip_prefix(&state.candidate_dir)
            .map_err(refused)?;
        if !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(refused(
                "a certified artifact path leaves the archived candidate directory",
            ));
        }
        file.path = archived_candidate
            .path()
            .join(relative)
            .display()
            .to_string();
    }
    verify_artifact_digests(&artifacts)?;
    store(run, &archive, "record.json", &original_record)?;
    store(
        run,
        &archive,
        super::RELEASE_RECEIPT_FILE,
        &original_receipt,
    )?;
    if effects.head_commit(run)? != head
        || effects.current_branch(run)? != branch
        || !effects.working_tree_clean(run)?
    {
        return Err(refused(
            "the release source changed while its failed run was being preserved",
        ));
    }

    // This file commits the archive. If we stop before the kernel points
    // at a new release, normal invocations refuse to use the old checkpoint.
    let manifest = json!({
        "schema": "effigy.release.failed-recovery.v1",
        "checkpoint": checkpoint,
        "publish_journal": journal,
        "tag": tag,
        "tag_object": tag_object,
        "candidate": candidate,
        "check": check,
        "evidence": evidence,
        "next_release": run.id().to_string(),
        "next_source": head,
        "branch": branch,
        "next_version": next_version.to_string(),
        "operator": approver_name(effects, run),
        "at": now(),
    });
    store(
        run,
        &archive,
        "recovery.json",
        &serde_json::to_vec_pretty(&manifest).map_err(refused)?,
    )?;
    Ok(PreservedPatch { plan, head, branch })
}

fn check_publish_journal(
    journal: &[Effect],
    tag: &str,
    candidate: &str,
    target: &str,
    task: &str,
) -> Result<(), ReleaseError> {
    let mut attempts = 0;
    for effect in journal {
        let payload = &effect.spec.payload;
        match effect.spec.kind.as_str() {
            TAG_PUSH_EFFECT if payload["tag"] == tag && payload["commit"] == candidate => {}
            TASK_PUBLISH_EFFECT
                if payload["target"] == target
                    && payload["task"] == task
                    && payload["commit"] == candidate =>
            {
                attempts += 1
            }
            TAG_PUSH_EFFECT | COMMIT_PUSH_EFFECT | TASK_PUBLISH_EFFECT => {
                return Err(refused(
                    "the failed invocation journal contains a different publish effect",
                ));
            }
            _ => {}
        }
    }
    if attempts != 1 {
        return Err(refused(
            "the failed invocation journal must identify one attempt to publish the task target",
        ));
    }
    Ok(())
}

fn copy_candidate(
    session: &ReleaseSession,
    run: &mut Run<'_>,
    source: &Path,
    destination: &DirFd,
) -> Result<(), ReleaseError> {
    DirFd::open(source).map_err(refused)?;
    for entry in fs::read_dir(source).map_err(refused)? {
        let entry = entry.map_err(refused)?;
        let name = entry.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| refused("non-UTF-8 candidate name"))?;
        let kind = entry.file_type().map_err(refused)?;
        if kind.is_dir() {
            let child = session.prepare_child(destination, name)?;
            copy_candidate(session, run, &entry.path(), &child)?;
        } else if kind.is_file() {
            store(
                run,
                destination,
                name,
                &fs::read(entry.path()).map_err(refused)?,
            )?;
        } else {
            return Err(refused(format!(
                "candidate entry `{name}` is not a regular file or directory"
            )));
        }
    }
    Ok(())
}

fn store(
    run: &mut Run<'_>,
    directory: &DirFd,
    name: &str,
    bytes: &[u8],
) -> Result<(), ReleaseError> {
    let file = FileName::new(name).map_err(refused)?;
    run.replace_file(directory, &file, bytes, Default::default())
        .map_err(refused)
}
