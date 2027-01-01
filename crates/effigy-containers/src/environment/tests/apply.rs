//! Proofs for the journalled backend apply.
use super::*;
use effigy_kernel::run::{EffectState, RunStatus};
use serde_json::json;
use std::time::{Duration, Instant};

#[test]
fn owned_apply_borrows_the_same_gated_run_and_original_deadline() {
    let fixture = home();
    let state = root(fixture.path());
    let ctx = EnvContext::new(&state, CancelToken::default()).unwrap();
    let stack = env("stack");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut env_run = EnvRun::begin(&ctx, &stack, Operation::Up, Wait::FailFast).unwrap();
    let expected_run = env_run.run.id();
    let mut called = false;
    let outcome = env_run.apply_owned(&selection(), PROJECT, deadline, |run, effect, until| {
        called = true;
        assert_eq!(run.id(), expected_run);
        assert_eq!(until, deadline);
        assert!(effect.operation().check("owned apply").is_ok());
        assert!(
            !effigy_kernel::store::in_transaction(),
            "backend I/O must not span a journal transaction"
        );
        assert!(
            EnvRun::begin(&ctx, &stack, Operation::Up, Wait::FailFast).is_err(),
            "the same Env gate remains held"
        );
        Ok(())
    });
    assert!(outcome.is_ok(), "owned apply should complete: {outcome:?}");
    assert!(called);
    env_run.finish(true).unwrap();
}

#[test]
fn owned_apply_never_runs_after_the_original_deadline() {
    let fixture = home();
    let state = root(fixture.path());
    let ctx = EnvContext::new(&state, CancelToken::default()).unwrap();
    let stack = env("stack");
    let deadline = Instant::now();
    let mut env_run = EnvRun::begin(&ctx, &stack, Operation::Up, Wait::FailFast).unwrap();
    let mut called = false;
    let result = env_run.apply_owned(&selection(), PROJECT, deadline, |_, _, _| {
        called = true;
        Ok(())
    });
    assert!(matches!(
        result,
        Err(EnvError::Backend(BackendError::NotStarted(_)))
    ));
    assert!(!called, "an expired deadline cannot start the callback");
    env_run.finish(false).unwrap();
}

#[test]
fn owned_apply_effect_context_expires_at_earlier_request_deadline() {
    let fixture = home();
    let state = root(fixture.path());
    let ctx = EnvContext::new(&state, CancelToken::default()).unwrap();
    let stack = env("stack");
    let mut env_run = EnvRun::begin(&ctx, &stack, Operation::Up, Wait::FailFast).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut entered = false;
    let result = env_run.apply_owned(&selection(), PROJECT, deadline, |_, effect, until| {
        entered = true;
        assert_eq!(until, deadline);
        assert!(matches!(effect.operation().deadline(), effigy_kernel::ctx::Deadline::At(actual) if actual == deadline));
        while Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(effect.operation().check("backend apply").is_err());
        assert!(ctx.cx.operation().check("parent still live").is_ok());
        Err(BackendError::Uncertain("timed out while applying".into()))
    });
    assert!(
        entered,
        "the callback must enter before testing in-flight expiry"
    );
    // The effect's own error propagates unchanged: the settlement reports
    // what the apply said, not a substituted failure.
    match result {
        Err(EnvError::Backend(BackendError::Uncertain(reason))) => {
            assert_eq!(reason, "timed out while applying")
        }
        other => panic!("expected the propagated timeout, got {other:?}"),
    }
    env_run.finish(false).unwrap();
}

#[test]
fn owned_apply_uncertainty_never_replays_the_callback() {
    let fixture = home();
    let state = root(fixture.path());
    let ctx = EnvContext::new(&state, CancelToken::default()).unwrap();
    let stack = env("stack");
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut env_run = EnvRun::begin(&ctx, &stack, Operation::Up, Wait::FailFast).unwrap();
    let mut calls = 0;
    let first = env_run.apply_owned(&selection(), PROJECT, deadline, |_, _, _| {
        calls += 1;
        Err(BackendError::Uncertain("backend apply unsettled".into()))
    });
    assert!(matches!(
        first,
        Err(EnvError::Backend(BackendError::Uncertain(_)))
    ));
    assert!(env_run
        .apply_owned(&selection(), PROJECT, deadline, |_, _, _| {
            calls += 1;
            Ok(())
        })
        .is_err());
    assert_eq!(calls, 1, "an uncertain apply cannot be repeated");
    let effects = env_run.run.effects().unwrap();
    let [apply] = effects.as_slice() else {
        panic!("expected the one apply intent");
    };
    assert_eq!(apply.state, EffectState::Unknown);
    assert_eq!(apply.receipt, None);
    env_run.finish(false).unwrap();
}

#[test]
fn interrupted_up_keeps_an_unknown_apply_outcome_without_replaying_it() {
    use effigy_test_support::process::FixtureCommandExt;
    use std::os::unix::process::ExitStatusExt;

    const FIXTURE: &str = "EFFIGY_TEST_INTERRUPTED_UP";
    if let Some(path) = std::env::var_os(FIXTURE) {
        let path = PathBuf::from(path);
        let state = root(&path);
        let ctx = EnvContext::new(&state, CancelToken::default()).unwrap();
        let stack = env("stack");
        let fake = Fake::with_log(Some(path.join("backend-calls")));
        let mut run = EnvRun::begin(&ctx, &stack, Operation::Up, Wait::FailFast).unwrap();
        std::fs::write(path.join("run"), run.id().to_string()).unwrap();
        run.apply_owned(
            &selection(),
            PROJECT,
            Instant::now() + RUN_BUDGET,
            |_, _, _| {
                fake.apply()?;
                nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGKILL)
                    .unwrap();
                panic!("fault child survived SIGKILL");
            },
        )
        .unwrap();
        panic!("apply did not reach the interruption");
    }

    let fixture = home();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "environment::tests::apply::interrupted_up_keeps_an_unknown_apply_outcome_without_replaying_it",
        ])
        .env(FIXTURE, fixture.path())
        .current_dir(fixture.path())
        .spawn_owned()
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(status.signal(), Some(9));

    let id: RunId = std::fs::read_to_string(fixture.path().join("run"))
        .unwrap()
        .parse()
        .unwrap();
    let state = root(fixture.path());
    let ctx = EnvContext::new(&state, CancelToken::default()).unwrap();
    let stack = env("stack");
    let observe = ctx.observe();
    let Observed::Verified(reader, _) = Store::read(&observe, &state) else {
        panic!("interrupted journal did not open");
    };
    let next = Invocation::validated(
        vec![
            "effigy".into(),
            "container".into(),
            "stack".into(),
            "status".into(),
        ],
        |_| true,
    )
    .unwrap();
    assert!(matches!(
        effigy_kernel::run::status(&observe, &state, &reader, id, next.clone()),
        Observed::Verified(RunStatus::Interrupted { .. }, _)
    ));
    let effects = effigy_kernel::run::effects(&reader, id);
    let [intent] = effects.verified().unwrap().as_slice() else {
        panic!("expected the one apply intent");
    };
    assert_eq!(intent.state, EffectState::Intended);
    assert_eq!(intent.receipt, None, "backend outcome is unconfirmed");
    drop(reader);

    // The next admission first settles the interrupted run. It cannot replay
    // that run's apply or mark it successful.
    let successor = EnvRun::begin(&ctx, &stack, Operation::Up, Wait::FailFast).unwrap();
    successor.finish(false).unwrap();
    let Observed::Verified(reader, _) = Store::read(&observe, &state) else {
        panic!("settled journal did not open");
    };
    let observed = effigy_kernel::run::status(&observe, &state, &reader, id, next);
    let Observed::Verified(
        RunStatus::Closed {
            workload: WorkloadOutcome::Interrupted,
            complete: true,
            effects,
        },
        _,
    ) = observed
    else {
        panic!("apply must settle with an interrupted outcome: {observed:?}");
    };
    let [apply] = effects.as_slice() else {
        panic!("expected the one apply intent");
    };
    assert_eq!(apply.receipt, None, "settlement cannot invent success");
    assert_eq!(
        std::fs::read_to_string(fixture.path().join("backend-calls")).unwrap(),
        "apply\n"
    );
}

#[test]
fn legacy_apply_journal_opens_with_creation_evidence() {
    use effigy_kernel::run::{Attachments, EffectSpec, Settlement};

    const KIND: &str = "environment:gate-scoped-id-difference";
    let fixture = home();
    let state = root(fixture.path());
    let ctx = EnvContext::new(&state, CancelToken::default()).unwrap();
    let stack = env("stack");
    let mut run = EnvRun::begin(&ctx, &stack, Operation::Up, Wait::FailFast).unwrap();

    // The old writer used this kind, payload and v5 receipt shape.
    let fence = run.fence().clone();
    let mut permit = Attachments::permit(&mut run.run).unwrap();
    let ticket = permit
        .intend(EffectSpec {
            target: fence.clone(),
            kind: KIND.into(),
            payload: json!({
                "engine": "docker-compose", "context": "default",
                "project": PROJECT, "primary_service": "app"
            }),
            settlement: Settlement::Retain,
            required: true,
        })
        .unwrap();
    let container_id = "a".repeat(64);
    let image_id = format!("sha256:{}", "b".repeat(64));
    let receipt = json!({
        "schema": "effigy.environment.gate-scoped-creation.v5",
        "record": {
            "state": "attributed", "engine": "docker-compose", "context": "default",
            "project": PROJECT, "primary_service": "app", "generation": fence.generation.get(),
            "workdir": "/fixture", "compose_files": ["/fixture/compose.yml"],
            "expected_created": { "app": null }, "workspace_predecessor": null,
            "observed": [{
                "id": container_id, "name": "acme-stack-app-1", "running": true,
                "labels": { "com.docker.compose.project": PROJECT }, "binds": [],
                "image": image_id, "image_reference": "fixture:latest"
            }],
            "image_identities": { "app": {
                "rendered_reference": "fixture:latest", "observed_reference": "fixture:latest",
                "resolved_id": image_id, "config_hash": null, "capability": "container_image_id"
            } },
            "reference_resolutions": { "fixture:latest": image_id },
            "created": [{
                "container_id": container_id, "name": "acme-stack-app-1", "service": "app",
                "image_id": image_id, "image_reference": "fixture:latest",
                "image_capability": "container_image_id"
            }],
            "attached": []
        }
    });
    permit.applied(&ticket, receipt.clone()).unwrap();
    permit
        .completed(&ticket, effigy_kernel::outcome::RequiredObligation::Applied)
        .unwrap();
    run.apply_owned(
        &selection(),
        PROJECT,
        Instant::now() + RUN_BUDGET,
        |_, _, _| panic!("the completed legacy apply must not be replayed"),
    )
    .unwrap();
    let id = run.id();
    run.finish(true).unwrap();
    drop(state);

    let state = root(fixture.path());
    let ctx = EnvContext::new(&state, CancelToken::default()).unwrap();
    let observe = ctx.observe();
    let Observed::Verified(reader, _) = Store::read(&observe, &state) else {
        panic!("legacy journal did not open");
    };
    let next = Invocation::validated(
        vec![
            "effigy".into(),
            "container".into(),
            "stack".into(),
            "status".into(),
        ],
        |_| true,
    )
    .unwrap();
    let status = effigy_kernel::run::status(&observe, &state, &reader, id, next);
    let Observed::Verified(RunStatus::Closed { effects, .. }, _) = status else {
        panic!("legacy run did not decode: {status:?}");
    };
    let [apply] = effects.as_slice() else {
        panic!("expected the legacy apply");
    };
    assert_eq!(apply.spec.kind, KIND);
    assert_eq!(apply.state, EffectState::Retained);
    assert_eq!(apply.receipt, Some(receipt));
}
