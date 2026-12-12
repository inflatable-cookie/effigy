use super::*;

const NEW_PATCH: &str = "0.2.6";

fn failed_publish(label: &str) -> (Fixture, TestEffects, ReleaseRunOutcome) {
    let fixture = fixture(label);
    single_identity_project(&fixture);
    append_manifest(&fixture, NPM_TARGET_WITH_CHECK);
    commit_and_push(&fixture);
    let mut effects = TestEffects::new(&fixture.root);
    effects.artifact_path = Some("dist/app-0.2.5.tgz".into());
    let paused = run(&fixture, &mut effects, ReleaseAction::Run, None);
    let failed = approve_publish(&fixture, &mut effects, &paused);
    assert_eq!(failed.record.status, ReleaseRunStatus::Failed);
    assert_eq!(
        failed.record.target("tags").unwrap().state,
        RecordTargetState::Published
    );
    assert_eq!(
        failed.record.target("npm").unwrap().state,
        RecordTargetState::Unknown
    );
    (fixture, effects, failed)
}

fn fix_commit(fixture: &Fixture) {
    write(
        &fixture.root,
        "gates/certify.sh",
        "#!/bin/sh\ngrep -q 'version = \"0.2.6\"' Cargo.toml\n",
    );
    write(
        &fixture.root,
        "CHANGELOG.md",
        &fs::read_to_string(fixture.root.join("CHANGELOG.md"))
            .unwrap()
            .replace(
                "## [Unreleased]\n",
                "## [Unreleased]\n\n### Fixed\n- Make the publisher recoverable.\n",
            ),
    );
    commit_all(&fixture.root, "fix the release");
}

fn recovery_request(fixture: &Fixture, previous: &str) -> ReleaseRunRequest {
    let mut request = request(
        fixture,
        ReleaseAction::AfterFailed {
            run: previous.to_owned(),
        },
        Some(ReleaseStage::Certify),
    );
    request.version_override = Some(NEW_PATCH.parse().unwrap());
    request
}

fn conclusive_check(effects: &mut TestEffects) {
    effects.task_outputs.insert(
        "release:check:npm".into(),
        serde_json::json!({
            "committed": false,
            "reconciled": true,
            "note": "fake publish job terminated before creating a destination",
        })
        .to_string(),
    );
}

use std::fs;

#[test]
fn preserves_failed_tagged_run_and_certifies_a_fresh_patch() {
    let (fixture, mut effects, failed) = failed_publish("fix-forward");
    let previous = &failed.record.release_id;
    let tags = remote_tags(&fixture);
    let receipt = fs::read(&failed.receipt_path).unwrap();
    let record = fs::read(failed.receipt_path.with_file_name("record.json")).unwrap();
    let artifact = &failed.record.artifacts[0].files[0];
    let prior_checkpoint = ReleaseSession::open(&fixture.home, &fixture.root)
        .unwrap()
        .read_checkpoint()
        .unwrap()
        .unwrap();
    fix_commit(&fixture);
    conclusive_check(&mut effects);
    effects.artifact_path = Some("dist/app-0.2.6.tgz".into());
    effects.artifact_contents = b"new artifact bytes".to_vec();
    let next = run_release(&recovery_request(&fixture, previous), &mut effects).unwrap();
    assert!(next.succeeded(), "{:?}", next.record.errors);
    assert_eq!(next.record.stage, "certify");
    assert_ne!(&next.record.release_id, previous);
    assert_eq!(
        next.record.identities[0].identity.as_deref(),
        Some(NEW_PATCH)
    );
    assert_eq!(next.record.gates.len(), 2);
    assert!(next.record.gates.iter().all(|gate| gate.passed));
    assert!(next.record.approvals.is_empty());
    assert!(next
        .record
        .targets
        .iter()
        .all(|target| target.state == RecordTargetState::Pending));
    assert_eq!(remote_tags(&fixture), tags);
    assert!(effects.commit_pushes.is_empty());
    assert_eq!(effects.pushes, ["v0.2.5"]);
    assert_eq!(
        effects.tasks,
        [
            "release:pack",
            "release:publish:npm",
            "release:check:npm",
            "release:pack"
        ]
    );
    assert_eq!(effects.inputs[2]["run"], *previous);
    assert_eq!(
        effects.inputs[2]["candidate_commit"],
        failed.record.candidate_commit.as_deref().unwrap()
    );
    assert_eq!(effects.inputs[3]["run"], next.record.release_id);

    let state = ReleaseSession::open(&fixture.home, &fixture.root)
        .unwrap()
        .state_for_owner();
    let history = state.failed_history(previous.parse().unwrap());
    assert_eq!(fs::read(history.join("receipt.json")).unwrap(), receipt);
    assert_eq!(fs::read(history.join("record.json")).unwrap(), record);
    let relative = Path::new(&artifact.path)
        .strip_prefix(&state.candidate_dir)
        .unwrap();
    assert_eq!(
        fs::read(history.join("candidate").join(relative)).unwrap(),
        b"certified artifact"
    );
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(history.join("recovery.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["checkpoint"],
        serde_json::to_value(prior_checkpoint).unwrap()
    );
    assert_eq!(manifest["next_release"], next.record.release_id);
    assert_eq!(
        release_receipt_for_run(&fixture.home, &fixture.root, Some(previous))
            .unwrap()
            .release
            .status,
        "failed"
    );

    let awaiting = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(awaiting.record.status, ReleaseRunStatus::AwaitingApproval);
    assert_eq!(awaiting.record.release_id, next.record.release_id);
    assert_eq!(remote_tags(&fixture), tags);

    abort_release(
        &fixture.home,
        &fixture.root,
        Some(&next.record.release_id),
        true,
    )
    .unwrap();
    assert_eq!(fs::read(history.join("receipt.json")).unwrap(), receipt);
    assert!(release_receipt_for_run(&fixture.home, &fixture.root, Some(previous)).is_ok());
}

#[test]
fn recovery_refuses_the_wrong_run_and_unsafe_source_or_tag() {
    let (fixture, mut effects, failed) = failed_publish("unsafe-fix-forward");
    let previous = &failed.record.release_id;
    let error = |effects: &mut TestEffects, request| {
        run_release(&request, effects).unwrap_err().to_string()
    };
    assert!(error(&mut effects, recovery_request(&fixture, "wrong-id")).contains(previous));
    assert!(error(&mut effects, recovery_request(&fixture, previous)).contains("clean descendant"));
    fix_commit(&fixture);
    write(&fixture.root, "dirty", "untracked");
    assert!(error(&mut effects, recovery_request(&fixture, previous)).contains("clean descendant"));
    fs::remove_file(fixture.root.join("dirty")).unwrap();
    let mut too_late = recovery_request(&fixture, previous);
    too_late.to = Some(ReleaseStage::Publish);
    assert!(error(&mut effects, too_late).contains("at or before certify"));
    let mut later_minor = recovery_request(&fixture, previous);
    later_minor.version_override = Some("0.3.0".parse().unwrap());
    assert!(error(&mut effects, later_minor).contains(NEW_PATCH));
    let candidate = failed.record.candidate_commit.as_deref().unwrap();
    git(
        &fixture.root,
        &[
            "tag",
            "-fa",
            "v0.2.5",
            candidate,
            "-m",
            "different tag object, same commit",
        ],
    );
    assert!(
        error(&mut effects, recovery_request(&fixture, previous)).contains("same annotated tag")
    );
    assert_eq!(current_record(&fixture), failed.record);
    assert_eq!(effects.tasks, ["release:pack", "release:publish:npm"]);
}

#[test]
fn an_authorized_patch_requires_the_same_source_until_validation_completes() {
    struct CommitBeforeValidate<'a>(&'a Path);

    impl GateObserver for CommitBeforeValidate<'_> {
        fn stage(&mut self, stage: &str) {
            assert_eq!(stage, "validate");
            git(
                self.0,
                &["commit", "--allow-empty", "-m", "move HEAD during handoff"],
            );
        }
    }

    let (fixture, mut effects, failed) = failed_publish("patch-source-changed");
    fix_commit(&fixture);
    conclusive_check(&mut effects);
    let source = git(&fixture.root, &["rev-parse", "HEAD"]);
    let tags = remote_tags(&fixture);
    let patch = run_release_with_observer(
        &recovery_request(&fixture, &failed.record.release_id),
        &mut effects,
        &mut CommitBeforeValidate(&fixture.root),
    )
    .unwrap();
    assert_eq!(patch.record.status, ReleaseRunStatus::Failed);
    assert!(patch.record.stage.is_empty());
    assert_eq!(patch.record.source_commit.as_deref(), Some(source.as_str()));
    assert!(patch
        .record
        .errors
        .iter()
        .any(|error| error.contains("changed before validation")));

    let resume = ReleaseAction::Resume {
        run: patch.record.release_id.clone(),
    };
    let refused = run(
        &fixture,
        &mut effects,
        resume.clone(),
        Some(ReleaseStage::Validate),
    );
    assert_eq!(refused.record.status, ReleaseRunStatus::Failed);
    assert_eq!(refused.record.release_id, patch.record.release_id);
    assert_eq!(
        effects.tasks,
        ["release:pack", "release:publish:npm", "release:check:npm"]
    );

    git(&fixture.root, &["reset", "--keep", &source]);
    let validated = run(&fixture, &mut effects, resume, Some(ReleaseStage::Validate));
    assert_eq!(validated.record.status, ReleaseRunStatus::Paused);
    assert_eq!(validated.record.stage(), Some(ReleaseStage::Validate));
    assert_eq!(validated.record.release_id, patch.record.release_id);
    assert!(validated.record.pending_recovery_from.is_none());
    assert_eq!(remote_tags(&fixture), tags);
}

#[test]
fn inconclusive_or_published_recovery_checks_leave_normal_abort_and_resume_in_place() {
    let (fixture, mut effects, failed) = failed_publish("unresolved-fix-forward");
    let previous = &failed.record.release_id;
    let tags = remote_tags(&fixture);
    let receipt = fs::read(&failed.receipt_path).unwrap();
    fix_commit(&fixture);
    for output in [
        npm_output("false", &[]),
        npm_output("unknown", &[]),
        serde_json::json!({
            "committed": true,
            "reconciled": true,
            "note": "destination exists",
            "destinations": ["fixture@0.2.5"],
        })
        .to_string(),
    ] {
        effects
            .task_outputs
            .insert("release:check:npm".into(), output);
        let error = run_release(&recovery_request(&fixture, previous), &mut effects).unwrap_err();
        assert!(error.to_string().contains("did not prove"), "{error}");
        assert_eq!(current_record(&fixture), failed.record);
        assert_eq!(fs::read(&failed.receipt_path).unwrap(), receipt);
        assert_eq!(remote_tags(&fixture), tags);
    }
    assert!(
        abort_release(&fixture.home, &fixture.root, Some(previous), true)
            .unwrap_err()
            .to_string()
            .contains("published")
    );
    effects
        .task_outputs
        .insert("release:check:npm".into(), npm_output("unknown", &[]));
    let resumed = run(&fixture, &mut effects, ReleaseAction::Run, None);
    assert_eq!(&resumed.record.release_id, previous);
    assert_eq!(resumed.record.status, ReleaseRunStatus::AwaitingDecision);
    assert_eq!(
        effects
            .tasks
            .iter()
            .filter(|task| *task == "release:publish:npm")
            .count(),
        1
    );
    assert_eq!(remote_tags(&fixture), tags);
}

#[test]
fn a_crash_after_archiving_refuses_to_execute_the_old_or_new_publish() {
    let (fixture, mut effects, failed) = failed_publish("interrupted-fix-forward");
    let previous = &failed.record.release_id;
    let session = ReleaseSession::open(&fixture.home, &fixture.root).unwrap();
    let mut adapter = ReportsOnly;
    let mut invocation = session.begin(new_run_id().unwrap(), &mut adapter).unwrap();
    let archive = session
        .prepare_failed_history(previous.parse().unwrap())
        .unwrap();
    invocation
        .replace_file(
            &archive,
            &effigy_kernel::fs::FileName::new("recovery.json").unwrap(),
            b"{}",
            Default::default(),
        )
        .unwrap();
    // A crash can leave the archive durable ahead of the engine checkpoint.
    // Even if kernel cleanup can settle the invocation, stages must refuse.
    drop(invocation);

    let tags = remote_tags(&fixture);
    for request in [
        recovery_request(&fixture, previous),
        request(&fixture, ReleaseAction::Run, None),
        request(
            &fixture,
            ReleaseAction::Resume {
                run: previous.clone(),
            },
            None,
        ),
    ] {
        let error = run_release(&request, &mut effects).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("before the new checkpoint was published"),
            "{error}"
        );
    }
    assert_eq!(remote_tags(&fixture), tags);
    assert_eq!(effects.tasks, ["release:pack", "release:publish:npm"]);
    assert_eq!(
        session.state_for_owner().read_record().unwrap().unwrap(),
        failed.record
    );
}
