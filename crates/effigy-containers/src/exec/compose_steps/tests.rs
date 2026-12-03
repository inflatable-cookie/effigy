use super::{ComposeSteps, TimedStep};
use crate::exec::{parse_compose_step_event, ComposeStepEventExt};
use effigy_ui::steps::ProgressSource;

#[test]
fn a_duration_is_named_the_way_a_person_reads_it() {
    assert_eq!(
        super::with_duration("started web", std::time::Duration::from_millis(800)),
        "started web (800ms)"
    );
    assert_eq!(
        super::with_duration("started web", std::time::Duration::from_millis(1_400)),
        "started web (1s)"
    );
}

/// The step lines a terminal shows for one detached activation: one per image,
/// build and container, each ending with what now holds. Piped and `--json`
/// output draws nothing, so the lines are captured instead.
#[test]
fn an_activation_draws_one_finished_line_per_service_move() {
    let (_, lines) = effigy_ui::steps::capture_lines(|| {
        let mut steps = ComposeSteps::new("demo-web-dev");
        let events = [
            "Image postgres:16 Pulling",
            "Image postgres:16 Pulled",
            "Service demo-web-dev-web-1 Building",
            "Service demo-web-dev-web-1 Built",
            "Container demo-web-dev-web-1 Creating",
            "Container demo-web-dev-web-1 Created",
            "Container demo-web-dev-web-1 Starting",
            "Container demo-web-dev-web-1 Started",
            // A container the runtime reports but never started is still
            // finished, so no spinner is left behind.
            "Container demo-web-dev-pma-1 Creating",
        ];
        for line in events {
            let event = parse_compose_step_event(line).expect(line);
            steps.observe(&event);
        }
        steps.finish_unfinished(true, "the runtime reported the stack as reconciled");
    });
    let rendered = lines.join("\n");
    for expected in [
        "✓ pulled postgres:16",
        "✓ built web",
        "✓ started web",
        "✓ the runtime reported the stack as reconciled",
    ] {
        assert!(
            rendered.contains(expected),
            "{expected} missing from {rendered}"
        );
    }
    assert_eq!(
        lines.len(),
        4,
        "one line per image, build and container: {rendered}"
    );
}

/// `container down` draws the runtime's own stopping and removing, one step per
/// service, while it happens (effigy#313).
#[test]
fn a_teardown_draws_stopping_and_removing_as_the_runtime_reports_them() {
    let (_, lines) = effigy_ui::steps::capture_lines(|| {
        let mut steps = ComposeSteps::new("demo-web-dev");
        for line in [
            "Container demo-web-dev-web-1 Stopping",
            "Container demo-web-dev-web-1 Stopped",
            "Container demo-web-dev-web-1 Removing",
            "Container demo-web-dev-web-1 Removed",
        ] {
            let event = parse_compose_step_event(line).expect(line);
            steps.observe(&event);
            if !event.is_final() {
                assert_eq!(steps.touched(), 1);
            }
        }
        steps.finish_unfinished_teardown(None);
    });
    assert_eq!(
        lines.len(),
        1,
        "one step per service, whatever moves it: {lines:?}"
    );
    assert!(
        lines[0].starts_with("✓ removed web ("),
        "the step names the removed service and its duration: {lines:?}"
    );
}

#[test]
fn a_teardown_step_the_runtime_did_not_narrate_still_says_what_happened() {
    let (_, lines) = effigy_ui::steps::capture_lines(|| {
        let mut steps = ComposeSteps::new("demo-web-dev");
        let stopping = parse_compose_step_event("Container demo-web-dev-web-1 Stopping").unwrap();
        steps.observe(&stopping);
        steps.finish_unfinished_teardown(Some(&["demo-web-dev-web-1".to_owned()]));
    });
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with("✗ web is still present after the teardown ("),
        "{lines:?}"
    );
    assert!(
        lines[0].contains("`effigy container logs --service web`"),
        "{lines:?}"
    );
}

#[test]
fn compose_steps_stay_distinct_and_finished_steps_are_never_rewritten() {
    let mut steps = ComposeSteps::new("demo");
    for line in [
        "Image postgres:16 Pulling",
        "Service demo-web-1 Building",
        "Container demo-web-1 Creating",
    ] {
        steps.observe(&parse_compose_step_event(line).unwrap());
    }
    assert_eq!(steps.touched(), 3);

    let (_, lines) = effigy_ui::steps::capture_lines(|| {
        let mut steps = ComposeSteps::new("demo-web-dev");
        let removed = parse_compose_step_event("Container demo-web-dev-web-1 Removed").unwrap();
        steps.observe(&removed);
        steps.observe(&removed);
        let step = TimedStep::live(ProgressSource::waiting_for("the stack check"));
        step.succeed("the stack is checked");
        step.fail("a second ending would be wrong");
        step.finish_clear();
    });
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with("✓ removed web ("), "{lines:?}");
    assert!(
        lines[1].starts_with("✓ the stack is checked ("),
        "the second ending is the only one drawn: {lines:?}"
    );
}

#[test]
fn reconstructed_build_lines_do_not_accumulate_fake_steps() {
    let lines = [
        "#10 31.29 invoke-rc.d: policy-rc.d denied execution of start.",
        "#13 [web build 7/9] compiling source files",
        "#13 [web build 8/9] generated source files",
        "#13 [web build 9/9] final source files built",
        "web Building",
        "web Built",
        "Container demo-web-dev-web-1 Starting",
        "Container demo-web-dev-web-1 Started",
    ];
    let (_, rendered) = effigy_ui::steps::capture_lines(|| {
        let mut steps = ComposeSteps::new("demo-web-dev");
        for line in lines {
            if let Some(event) = parse_compose_step_event(line) {
                steps.observe(&event);
            }
        }
        assert_eq!(steps.touched(), 2, "one build and one container step");
    });
    assert_eq!(rendered.len(), 2, "{rendered:?}");
    assert!(rendered
        .iter()
        .any(|line| line.starts_with("✓ built web (")));
    assert!(rendered
        .iter()
        .any(|line| line.starts_with("✓ started web (")));
}

#[test]
fn a_runtime_step_frame_moves_with_the_runtime_and_names_its_wait() {
    let step = super::runtime_wait("pulling postgres:16", "the runtime's next report");
    let frame = step.frame_at(std::time::Duration::from_secs(2));
    assert_eq!(frame, "pulling postgres:16 · 2s");
    assert_eq!(
        step.frame_at(std::time::Duration::from_secs(45)),
        "pulling postgres:16 · 45s"
    );
    step.set_label("starting web");
    assert_eq!(
        step.frame_at(std::time::Duration::from_secs(46)),
        "starting web · 46s"
    );
}
