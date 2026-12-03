use super::{
    parse_compose_step_event, service_from_container_name, ComposeStepEventExt, ProgressKind,
};

#[test]
fn the_labels_and_done_summaries_name_the_service_and_strip_registry_hosts() {
    let creating = parse_compose_step_event(" Container demo-web-dev-db-1  Creating").unwrap();
    assert_eq!(creating.kind, ProgressKind::Creating);
    assert_eq!(creating.label("demo-web-dev"), "creating db");
    assert_eq!(creating.done_summary("demo-web-dev"), None);

    let started = parse_compose_step_event(" Container demo-web-dev-db-1  Started").unwrap();
    assert!(started.is_final());
    assert_eq!(
        started.done_summary("demo-web-dev"),
        Some("started db".to_owned())
    );

    let pulling = parse_compose_step_event(" Image docker.io/library/postgres:16 Pulling").unwrap();
    assert_eq!(pulling.label("demo-web-dev"), "pulling postgres:16");
    assert_eq!(pulling.done_summary("demo-web-dev"), None);

    let pulled = parse_compose_step_event(" Image postgres:16 Pulled").unwrap();
    assert_eq!(
        pulled.done_summary("demo-web-dev"),
        Some("pulled postgres:16".to_owned())
    );
}

#[test]
fn a_teardown_reads_as_stopping_and_removing_per_service() {
    let events = [
        " Container demo-web-dev-web-1  Stopping",
        " Container demo-web-dev-web-1  Stopped",
        " Container demo-web-dev-web-1  Removing",
        " Container demo-web-dev-web-1  Removed",
    ]
    .iter()
    .filter_map(|line| parse_compose_step_event(line))
    .collect::<Vec<_>>();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].label("demo-web-dev"), "stopping web");
    assert_eq!(events[2].label("demo-web-dev"), "removing web");
    assert_eq!(
        events[3].done_summary("demo-web-dev"),
        Some("removed web".to_owned())
    );
    assert!(events.iter().all(ComposeStepEventExt::is_teardown));
}

#[test]
fn a_container_name_reduces_to_its_service() {
    assert_eq!(
        service_from_container_name("demo-web-dev", "demo-web-dev-db-1"),
        "db"
    );
    assert_eq!(
        service_from_container_name("demo-web-dev", "demo-web-dev_web_1"),
        "web"
    );
    assert_eq!(
        service_from_container_name("demo-web-dev", "other-project-web-1"),
        "other-project-web-1"
    );
    assert_eq!(
        service_from_container_name("demo-web-dev", "demo-web-dev-cache"),
        "demo-web-dev-cache"
    );
}
