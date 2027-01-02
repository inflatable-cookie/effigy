//! `container down --project <PROJECT> --profile <PROFILE>` against the scripted
//! runtime from `retire_label_tests`: one project's Effigy stack is torn down on
//! one profile, from a directory that is no checkout at all.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use effigy_kernel::ctx::{CancelToken, Deadline, EffectClass, Limits, OperationContext, Placement};
use effigy_kernel::id::{ResourceId, Scope};
use effigy_kernel::root::StateRoot;
use effigy_kernel::store::Store;
use effigy_test_support::process::FixtureCommandExt;
use serde_json::{json, Value};

use crate::fake_containers::Backend;

use super::retire_label_tests::{names, report, Fixture};

const PROJECT: &str = "acme-web";
const OTHER: &str = "other-web";

/// Run `effigy --json container down <args>` from outside any checkout, with
/// the scripted runtime. `gateway` names a private gateway state root.
fn down(fixture: &Fixture, args: &[&str], gateway: Option<&Path>) -> (bool, Value) {
    let mut command = fixture.effigy(Backend::Docker);
    command
        .args(["--json", "container", "down"])
        .args(args)
        .current_dir(&fixture.home);
    if let Some(root) = gateway {
        command.env("EFFIGY_GATEWAY_PRIVATE_STATE_ROOT", root);
    }
    let output = command.output_owned().expect("run effigy");
    report(&output)
}

fn sorted(values: &Value) -> Vec<String> {
    let mut found = names(values);
    found.sort();
    found
}

fn expect_sorted(items: &[&str]) -> Vec<String> {
    let mut items = items
        .iter()
        .map(|item| (*item).to_owned())
        .collect::<Vec<_>>();
    items.sort();
    items
}

/// Seed the persisted desired-route snapshot directly in a fresh machine store.
fn seed_route_record(home: &Path, routes: &[(&str, &str)]) {
    let operation = OperationContext::new(
        Deadline::At(Instant::now() + Duration::from_secs(10)),
        CancelToken::default(),
        Limits {
            capture_tail: 64 * 1024,
            log_rotate: 1 << 20,
            log_keep: 3,
            line_max: 64 * 1024,
            queue_bytes: 1 << 20,
            probe_concurrency: 1,
        },
        EffectClass::Mutate,
        Placement::Host,
    );
    let effects = operation.effects().expect("fixture can write");
    let root = StateRoot::runtime_machine_effects(&effects, home).expect("machine state root");
    let mut store = Store::open(&effects, &root).expect("open machine store");
    let owner = ResourceId::store(Scope::Machine, "gateway-endpoints").expect("route record ID");
    store
        .txn(&effects, |txn| txn.resource(&owner, "machine-facts"))
        .expect("create route record");
    drop(store);

    let routes = routes
        .iter()
        .map(|(domain, project)| {
            (
                domain.to_string(),
                json!({
                    "domain": domain,
                    "project": project,
                    "source": "container",
                    "target": "127.0.0.1:19900",
                    "registered": "2026-12-06T00:00:00Z",
                }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let state = json!({
        "schema": 1, "revision": 0,
        "documents": { "routes": { "routes": routes } },
        "imported_sha256": {}, "domains": {}, "quarantined": {},
    });
    let db = rusqlite::Connection::open(home.join(".effigy/state/machine.db"))
        .expect("open fixture database");
    let updated = db
        .execute(
            "UPDATE resources SET state = ?1 WHERE name = ?2",
            [state.to_string(), owner.name().to_string()],
        )
        .expect("seed desired routes");
    assert_eq!(updated, 1);
}

fn route_domains(home: &Path) -> Vec<String> {
    let db = rusqlite::Connection::open(home.join(".effigy/state/machine.db"))
        .expect("open fixture database");
    let owner = ResourceId::store(Scope::Machine, "gateway-endpoints").expect("route record ID");
    let state: String = db
        .query_row(
            "SELECT state FROM resources WHERE name = ?1",
            [owner.name().to_string()],
            |row| row.get(0),
        )
        .expect("read desired routes");
    let record: Value = serde_json::from_str(&state).expect("route snapshot");
    record["documents"]["routes"]["routes"]
        .as_object()
        .expect("route table")
        .keys()
        .cloned()
        .collect()
}

/// A project with containers, networks and every kind of volume, beside
/// another project and foreign resources no label claims.
fn populated_fixture(name: &str) -> Fixture {
    let fixture = Fixture::new(name);
    let scope = "cccccccccccccccccccccccccccccccc";
    let other_scope = "dddddddddddddddddddddddddddddddd";
    fixture.colima_profile("work", "Running");
    fixture.container("web-1", PROJECT, scope);
    fixture.container("other-1", OTHER, other_scope);
    fixture.unowned_container("acme-web-helper", PROJECT);
    fixture.network("acme-web_default", PROJECT);
    fixture.network("other-web_default", OTHER);
    fixture.volume("acme-web-target", PROJECT, scope, false);
    fixture.volume("acme-web-db-data", PROJECT, scope, true);
    fixture.project_volume("acme-web-cache", PROJECT);
    fixture.volume("other-web-target", OTHER, other_scope, false);
    fixture.unlabelled_volume("acme-web-foreign");
    fixture
}

#[test]
fn down_project_works_from_a_directory_outside_any_checkout() {
    let fixture = populated_fixture("effigy-down-project-outside-");
    let (ok, report) = down(&fixture, &["--project", PROJECT, "--profile", "work"], None);
    assert!(ok, "{report}");
    assert_eq!(report["schema"], "effigy.container.retire.v1");
    assert_eq!(report["ok"], true);
    assert_eq!(
        names(&report["removed"]),
        vec!["web-1", "acme-web_default"],
        "containers go before networks"
    );
}

#[test]
fn down_project_without_volumes_removes_containers_and_networks_and_keeps_every_volume() {
    let fixture = populated_fixture("effigy-down-project-keep-volumes-");
    let volumes_before = fixture.state_lines("volumes");

    let (ok, report) = down(&fixture, &["--project", PROJECT, "--profile", "work"], None);
    assert!(ok, "{report}");
    assert_eq!(
        sorted(&report["removed"]),
        expect_sorted(&["web-1", "acme-web_default"])
    );
    assert_eq!(fixture.state_lines("volumes"), volumes_before);
    assert!(
        report["kept"].as_array().is_some_and(Vec::is_empty),
        "{report}"
    );
    // The unlabelled helper and the other project survive.
    assert_eq!(
        fixture
            .state_lines("containers")
            .iter()
            .map(|line| line.split('|').next().unwrap_or_default().to_owned())
            .collect::<Vec<_>>(),
        vec!["other-1".to_owned(), "acme-web-helper".to_owned()]
    );
    assert_eq!(
        fixture
            .state_lines("networks")
            .iter()
            .map(|line| line.split('|').next().unwrap_or_default().to_owned())
            .collect::<Vec<_>>(),
        vec!["other-web_default".to_owned()]
    );
}

#[test]
fn down_project_with_volumes_removes_the_projects_volumes_including_persistent_ones() {
    let fixture = populated_fixture("effigy-down-project-volumes-");

    let (ok, report) = down(
        &fixture,
        &["--project", PROJECT, "--profile", "work", "--volumes"],
        None,
    );
    assert!(ok, "{report}");
    assert_eq!(
        sorted(&report["removed"]),
        expect_sorted(&[
            "web-1",
            "acme-web_default",
            "acme-web-target",
            "acme-web-db-data",
            "acme-web-cache",
        ]),
        "{report}"
    );
    // Other projects and unlabelled foreign volumes are left exactly as they were.
    let remaining_volumes = fixture
        .state_lines("volumes")
        .iter()
        .map(|line| line.split('|').next().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(
        remaining_volumes,
        vec!["other-web-target".to_owned(), "acme-web-foreign".to_owned()]
    );
    assert!(fixture
        .state_lines("networks")
        .iter()
        .all(|line| line.starts_with("other-web_")));
}

#[test]
fn down_project_is_idempotent_when_the_project_is_already_absent() {
    let fixture = populated_fixture("effigy-down-project-idempotent-");
    let absent = "zeta-api";
    for _ in 0..2 {
        let (ok, report) = down(
            &fixture,
            &["--project", absent, "--profile", "work", "--volumes"],
            None,
        );
        assert!(ok, "{report}");
        assert_eq!(
            report,
            serde_json::json!({
                "schema": "effigy.container.retire.v1", "schema_version": 2,
                "ok": true, "idempotent": true, "checkout": null,
                "removed": [], "kept": [], "remaining": [], "gateway": {"routes": []},
                "anonymous_volumes_kept": false, "barge_lease": {"status": "unmanaged"}
            })
        );
        assert_eq!(report["idempotent"], true, "{report}");
        assert!(names(&report["removed"]).is_empty(), "{report}");
    }
    // Nothing of the populated project was touched by a teardown of another.
    assert_eq!(fixture.state_lines("containers").len(), 3);
}

#[test]
fn down_project_refuses_a_stopped_or_unknown_profile_and_queries_nothing_on_it() {
    let fixture = populated_fixture("effigy-down-project-stopped-");
    fixture.colima_profile("sleeping", "Stopped");
    fixture.container("sleep-1", PROJECT, "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee");
    let containers_before = fixture.state_lines("containers");

    for profile in ["sleeping", "ghost"] {
        let (ok, report) = down(
            &fixture,
            &["--project", PROJECT, "--profile", profile, "--volumes"],
            None,
        );
        assert!(!ok, "{profile} must fail: {report}");
        assert!(report.to_string().contains("is not running"), "{report}");
    }
    assert_eq!(fixture.state_lines("containers"), containers_before);
    let calls = fs::read_to_string(fixture.state.join("calls.log")).unwrap_or_default();
    assert!(
        !calls.contains("docker ps")
            && !calls.contains("docker volume")
            && !calls.contains("docker network"),
        "a refused profile is never read: {calls}"
    );
}

#[test]
fn legacy_inline_workspace_container_can_be_removed_by_down_or_retire() {
    for by_project in [true, false] {
        let fixture = Fixture::new("effigy-down-old-inline-");
        let checkout = fixture.root().canonicalize().unwrap();
        let catalog = checkout.file_name().unwrap().to_str().unwrap();
        let project = format!("{catalog}-dev__app-inline");
        let object = checkout.join(".effigy/state/objects").join("a".repeat(64));
        let input = "checkout/.effigy/inline-workspaces/dev__app/docker-compose.yml";
        let compose = object.join(input);
        fs::create_dir_all(compose.parent().unwrap()).unwrap();
        fs::write(&compose, "services:\n  workspace:\n    image: alpine\n").unwrap();
        fs::create_dir(object.join("inputs")).unwrap();
        fs::write(
            object.join("inputs/environment.json"),
            json!({
                "repo_root": checkout,
                "name": "dev__app",
                "project_name": project,
                "primary_service": "workspace",
                "compose_files": [input],
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            checkout.join("effigy.toml"),
            "[systems.dev.workspaces.app]\ncontainer = { image = 'alpine', mount = './:/workspace' }\n",
        )
        .unwrap();

        // Project teardown queries the named profile. Checkout retirement
        // uses the Docker fixture alone, without a second endpoint mirroring
        // its rows through the forced Docker backend.
        let config_file = if by_project {
            fixture.colima_profile("work", "Running");
            compose.display().to_string()
        } else {
            String::new()
        };
        fs::write(
            fixture.state.join("containers"),
            format!(
                "workspace-1|{project}||||||||running|{}|{config_file}|workspace\n",
                compose.parent().unwrap().display(),
            ),
        )
        .unwrap();
        fixture.running_unless_stopped("workspace-1");
        fixture.unowned_container("foreign-1", &project);
        let network = format!("{project}_default");
        fixture.network(&network, &project);
        fixture.project_volume(&format!("{project}-foreign-db"), &project);
        let volumes_before = fixture.state_lines("volumes");

        let (ok, report) = if by_project {
            down(
                &fixture,
                &["--project", &project, "--profile", "work", "--volumes"],
                None,
            )
        } else {
            fixture.retire(&["container", "retire", "--yes"])
        };
        assert!(ok, "{report}");
        assert_eq!(
            names(&report["removed"]),
            ["workspace-1", &network],
            "{report}"
        );
        assert!(fixture.state_lines("running").is_empty());
        assert_eq!(fixture.state_lines("volumes"), volumes_before);
        assert!(fixture.state_lines("containers")[0].starts_with("foreign-1|"));
    }
}

#[test]
fn down_project_removes_a_barge_leased_container_with_no_checkout() {
    let fixture = Fixture::new("effigy-down-project-lease-");
    fixture.colima_profile("work", "Running");
    fixture.leased_container("lease-web-1", PROJECT, "lease-0123");
    fixture.unowned_container("acme-web-helper", PROJECT);

    let (ok, report) = down(&fixture, &["--project", PROJECT, "--profile", "work"], None);
    assert!(ok, "{report}");
    assert_eq!(names(&report["removed"]), vec!["lease-web-1"]);
    assert_eq!(
        fixture.state_lines("containers"),
        vec!["acme-web-helper|acme-web|||".to_owned()]
    );
}

#[test]
fn down_project_withdraws_the_gateway_routes_of_the_checkout_it_removed() {
    let fixture = Fixture::new("effigy-down-project-gateway-");
    fixture.colima_profile("work", "Running");
    fixture.container("web-1", PROJECT, "ffffffffffffffffffffffffffffffff");

    let gateway = fixture.root.join("gateway-".repeat(16));
    fs::create_dir_all(&gateway).expect("gateway root");
    fs::set_permissions(&gateway, fs::Permissions::from_mode(0o700)).expect("private root");
    let gateway = gateway.canonicalize().expect("canonical gateway root");
    assert!(
        std::os::unix::net::SocketAddr::from_pathname(gateway.join("control.sock")).is_err(),
        "the fixture should require only durable route withdrawal"
    );
    let elsewhere = fixture.root.join("elsewhere");
    fs::create_dir_all(&elsewhere).expect("other checkout");
    let elsewhere = elsewhere.canonicalize().expect("canonical other checkout");
    seed_route_record(
        &gateway,
        &[
            ("acme.test", &fixture.checkout()),
            (
                "other.test",
                elsewhere.to_str().expect("fixture checkout path"),
            ),
        ],
    );

    let (ok, report) = down(
        &fixture,
        &["--project", PROJECT, "--profile", "work"],
        Some(&gateway),
    );
    assert!(ok, "{report}");
    assert_eq!(
        report["gateway"]["routes"],
        json!(["acme.test"]),
        "{report}"
    );
    assert_eq!(route_domains(&gateway), vec!["other.test".to_owned()]);
}
