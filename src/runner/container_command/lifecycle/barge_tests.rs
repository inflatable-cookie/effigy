//! Barge leases through the container lifecycle, against a fake runtime and a
//! temporary Barge account.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use barge::container::{ContainerClass, ContainerEndReason, ContainerLeaseStatus};
use barge::{Barge, FakeOs, ManualClock};
use effigy_containers::environment::Retention;
use effigy_containers::EffectiveContainerPolicy;

use super::down::run_container_down_command;
use super::up::run_container_up;
use crate::contract_test_support::{
    clean_fixture_environment, lock_test, with_cwd, EnvGuard, ReentrantTestLockGuard,
};
use crate::runner::container_command::barge_lifecycle;
use crate::runner::container_runtime_prep::activate_routed_container_runtime;
use crate::runner::error::RunnerError;

const FAKE_DOCKER: &str = r#"#!/bin/sh
state="@STATE@"
printf '%s\n' "$*" >> "$state/args.log"
subcmd=""
for arg in "$@"; do
  case "$arg" in
    up|down|ps|inspect|logs) subcmd="$arg"; break ;;
  esac
done
case "$subcmd" in
  "") case "$*" in *version*) printf 'Docker Compose version v2.30.0\n' ;; esac ;;
  up)
    previous=""
    : > "$state/up-compose"
    for arg in "$@"; do
      if [ "$previous" = -f ] || [ "$previous" = --file ]; then cat "$arg" >> "$state/up-compose"; fi
      previous="$arg"
    done
    n=0
    while [ -e "$state/apply-$n" ]; do n=$((n + 1)); done
    grep -o 'barge.lease: .*' "$state/up-compose" > "$state/apply-$n" || true
    if [ -f "$state/fail-up" ]; then echo 'no such image' >&2; exit 1; fi
    : > "$state/running"
    ;;
  ps)
    if [ -f "$state/running" ]; then
      printf 'barge-fixture-app-1\tUp 1 second\t\tbarge-fixture\t@REPO@\tapp\tFalse\n'
    fi
    ;;
  inspect)
    id=$(printf '%064d' 0 | tr 0 a)
    printf '[{"Id":"%s","Name":"/barge-fixture-app-1","State":{"Status":"running","Running":true,"ExitCode":0},"Config":{"Labels":{"com.docker.compose.project":"barge-fixture","com.docker.compose.service":"app","com.docker.compose.oneoff":"False","com.docker.compose.project.working_dir":"@REPO@","com.effigy.checkout":"@REPO@"}},"Mounts":[{"Type":"bind","Source":"@REPO@","Destination":"/workspace","RW":true}],"NetworkSettings":{"Ports":{}}}]\n' "$id"
    ;;
  down)
    rm -f "$state/running"
    if [ -f "$state/replace-lease" ]; then
      mv "$state/replace-lease" "$(cat "$state/lease-path")"
    fi
    ;;
esac
exit 0
"#;

struct LeaseFixture {
    _temp: effigy_test_support::Fixture,
    repo: PathBuf,
    state: PathBuf,
    bin: PathBuf,
    barge: PathBuf,
    _env: EnvGuard,
    _ambient: EnvGuard,
    _lock: ReentrantTestLockGuard,
}

impl LeaseFixture {
    /// `profiles` is the Barge account's `container-profiles.json`.
    fn new(profiles: &str, lifecycle: &str) -> Self {
        let lock = lock_test();
        let ambient = clean_fixture_environment();
        let temp = effigy_test_support::Fixture::workspace("effigy-barge-leases-")
            .expect("private fixture root");
        let root = temp.path().canonicalize().expect("canonical root");
        let repo = root.join("checkout");
        let state = root.join("runtime");
        let bin = root.join("bin");
        let home = root.join("home");
        let barge = root.join("barge");
        for dir in [&repo, &state, &bin, &home, &barge] {
            fs::create_dir_all(dir).expect("fixture directory");
        }
        fs::write(barge.join("container-profiles.json"), profiles).expect("profiles");
        let git = std::process::Command::new("git")
            .args(["init", "-q", "--initial-branch=main"])
            .current_dir(&repo)
            .status()
            .expect("git");
        assert!(git.success(), "fixture git init");
        effigy_core::worktree_scope::prepare_checkout_token(&repo).expect("checkout identity");
        effigy_test_support::catalog::write_catalog_service(
            &repo,
            "dev-app",
            "image: example:one\n",
        )
        .expect("fixture service");
        fs::write(
            repo.join("effigy.toml"),
            format!(
                "[containers]\ndefault = \"dev\"\n\n[containers.dev]\nprimary_service = \"app\"\nproject_name = \"barge-fixture\"\nworking_dir = \"/workspace\"\n\n[containers.dev.services.app]\ncatalog = \"dev-app\"\n\n[containers.dev.host]\nmounts = [\"./:/workspace\"]\n{lifecycle}\n"
            ),
        )
        .expect("manifest");
        write_executable(
            &bin.join("docker"),
            &FAKE_DOCKER
                .replace("@STATE@", &state.display().to_string())
                .replace("@REPO@", &repo.display().to_string()),
        );
        write_executable(&bin.join("colima"), "#!/bin/sh\nexit 0\n");
        let env = EnvGuard::set_many(&[
            ("HOME", Some(home.display().to_string())),
            ("PATH", Some(format!("{}:/usr/bin:/bin", bin.display()))),
            ("EFFIGY_COMPOSE_BACKEND", Some("docker".to_owned())),
            ("DOCKER_HOST", Some("tcp://127.0.0.1:1".to_owned())),
            ("BARGE_STATE_DIR", Some(barge.display().to_string())),
            ("CI", None),
            ("EFFIGY_CONTAINER_LEASE_WAIT_SECS", Some("0".to_owned())),
            (
                "EFFIGY_TEST_HOST_CONTAINER_LEASE_HOME",
                Some(home.display().to_string()),
            ),
        ]);
        Self {
            _temp: temp,
            repo,
            state,
            bin,
            barge,
            _env: env,
            _ambient: ambient,
            _lock: lock,
        }
    }

    fn managed(lifecycle: &str) -> Self {
        Self::new(r#"{"profiles":[{"name":"effigy","max":1}]}"#, lifecycle)
    }

    fn enable_colima(&self) -> EnvGuard {
        write_executable(
            &self.bin.join("colima"),
            &format!(
                "#!/bin/sh\nprintf '%s\n' "$*" >> '{state}/colima.log'\ncase "$1" in\n list) printf '%s\n' '{{"name":"effigy","status":"Running","runtime":"containerd"}}' ;;\n status) printf '%s\n' 'colima is running (fake)' ;;\n nerdctl) exec '{bin}/docker' "$@" ;;\nesac\n",
                state = self.state.display(),
                bin = self.bin.display(),
            ),
        );
        EnvGuard::set_many(&[
            ("EFFIGY_COMPOSE_BACKEND", Some("colima".to_owned())),
            (
                "EFFIGY_TEST_SKIP_COLIMA_HOST_PATH_CHECK",
                Some("1".to_owned()),
            ),
        ])
    }

    fn policy(&self) -> EffectiveContainerPolicy {
        effigy_containers::load_container_policy(&self.repo, None).expect("fixture policy")
    }

    fn up(&self, attach: bool, retention: Retention) -> Result<String, RunnerError> {
        with_cwd(&self.repo, || {
            run_container_up(
                &self.repo,
                None,
                attach,
                !attach,
                false,
                false,
                retention,
                &[],
            )
        })
    }

    fn cli(&self, args: &[&str]) -> Result<String, RunnerError> {
        let effigy_cli::Command::Container(args) =
            effigy_cli::parse_command(args.iter().map(|arg| (*arg).to_owned()))
                .expect("container CLI parses")
        else {
            panic!("expected a container command");
        };
        with_cwd(&self.repo, || {
            crate::runner::container_command::run_container_command(args)
        })
    }

    fn lease_path(&self, id: &str) -> PathBuf {
        self.barge
            .join("container-leases")
            .join(format!("{id}.json"))
    }

    fn down(&self) {
        with_cwd(&self.repo, || {
            run_container_down_command(Some(self.repo.clone()), None, false, false, None, false)
        })
        .expect("container down");
    }

    fn account(&self) -> Barge {
        Barge::open_with(
            &self.barge,
            std::sync::Arc::new(FakeOs::new()),
            std::sync::Arc::new(ManualClock::new(1_700_000_000_000)),
        )
        .expect("temporary Barge account")
    }

    fn leases(&self) -> Vec<ContainerLeaseStatus> {
        self.account().container_status().expect("lease status")
    }

    fn only_lease(&self) -> ContainerLeaseStatus {
        let mut leases = self.leases();
        assert_eq!(leases.len(), 1, "{leases:?}");
        leases.remove(0)
    }

    /// Whether the lease record expects its holder to keep it.
    fn recorded_hold(&self, id: &str) -> bool {
        let record = fs::read(self.lease_path(id)).expect("lease record");
        serde_json::from_slice::<serde_json::Value>(&record).expect("lease JSON")["hold"]
            .as_bool()
            .expect("hold flag")
    }

    /// The lease labels of each Compose apply, in order.
    fn applies(&self) -> Vec<Vec<String>> {
        let mut applies = Vec::new();
        loop {
            let path = self.state.join(format!("apply-{}", applies.len()));
            if !path.exists() {
                break;
            }
            let capture = fs::read_to_string(path).expect("recorded apply");
            applies.push(capture.lines().map(parse_lease_label).collect());
        }
        applies
    }

    fn fail_up(&self) {
        fs::write(self.state.join("fail-up"), "").expect("fail the next apply");
    }
}

fn parse_lease_label(line: &str) -> String {
    let label: serde_yaml::Value = serde_yaml::from_str(line).expect("lease label YAML");
    label["barge.lease"]
        .as_str()
        .expect("lease label must be a string")
        .to_owned()
}

#[test]
fn lease_label_capture_reads_yaml_string_values() {
    assert_eq!(
        parse_lease_label("barge.lease: '01063165523841e0'"),
        "01063165523841e0"
    );
    assert_eq!(parse_lease_label("barge.lease: abc123"), "abc123");
    assert!(std::panic::catch_unwind(|| parse_lease_label("barge.lease: 123")).is_err());
}

/// Idle stops are armed but no reaper process is spawned from the test binary.
fn no_reaper() -> EnvGuard {
    EnvGuard::set_many(&[(
        "EFFIGY_DISABLE_HOST_CONTAINER_LEASE_REAPER",
        Some("1".to_owned()),
    )])
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).expect("write fake program");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod fake program");
}

#[test]
fn detached_up_takes_an_unheld_worker_lease_labels_it_and_down_returns_it() {
    let fixture = LeaseFixture::managed("");

    fixture.up(false, Retention::Persistent).expect("up");

    let lease = fixture.only_lease();
    assert_eq!(lease.profile, "effigy");
    assert_eq!(lease.project, "barge-fixture");
    assert_eq!(lease.class, ContainerClass::Worker);
    assert_eq!(lease.ended, None);
    assert!(!fixture.recorded_hold(&lease.id));
    assert_eq!(fixture.applies(), [vec![lease.id.clone()]]);

    fixture.up(false, Retention::Persistent).expect("repeat up");
    assert_eq!(fixture.only_lease().id, lease.id, "a repeat keeps its ID");
    // A task's ensure never demotes the persistent stack to a held lease.
    fixture.up(false, Retention::Held).expect("task ensure");
    assert!(!fixture.recorded_hold(&lease.id));

    fixture.down();
    assert_eq!(fixture.leases(), Vec::new());
}

/// The real down and reset callers and the narrow peer transition, with an
/// owned runtime double and a temporary Barge account for each cell.
#[test]
fn container_stop_matrix_preserves_runtime_and_holder_authority() {
    use crate::runner::environment::{self, Held, Stop};
    use effigy_containers::environment::EnvState;

    for backend in ["docker", "colima"] {
        for action in ["down", "reset", "peer"] {
            let fixture = LeaseFixture::managed("");
            let _colima = (backend == "colima").then(|| fixture.enable_colima());
            fixture.up(false, Retention::Persistent).expect("up");
            let policy = fixture.policy();
            let mut incoming = policy.clone();
            incoming.name = "fixture-incoming".into();
            incoming.project_name = incoming.name.clone();
            let lease = fixture.only_lease();
            let args_log = fixture.state.join(if backend == "colima" {
                "colima.log"
            } else {
                "args.log"
            });
            let stop_calls = || {
                fs::read_to_string(&args_log)
                    .unwrap()
                    .lines()
                    .filter(|line| {
                        line.split_whitespace()
                            .any(|arg| matches!(arg, "down" | "stop"))
                    })
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            let secret = fixture
                .repo
                .join(".effigy/runtime/secrets")
                .join(if action == "peer" {
                    &incoming.name
                } else {
                    &policy.name
                });
            effigy_test_support::write_private_fixture(&secret.join("runtime.env"), b"fixture")
                .expect("private runtime secret");

            let run_stop = || match action {
                "down" => fixture.cli(&[
                    "container",
                    "dev",
                    "down",
                    "--expect-lease-id",
                    &lease.id,
                    "--no-vm-cache-drop",
                    "--json",
                ]),
                "reset" => fixture.cli(&[
                    "container",
                    "dev",
                    "reset",
                    "--keep-data",
                    "--no-vm-cache-drop",
                    "--json",
                ]),
                "peer" => {
                    let args = effigy_containers::compose::compose_project_args(
                        &incoming,
                        &policy.project_name,
                        ["stop".into(), "app".into()],
                    );
                    let plan = effigy_containers::compose::compose_invocation_plan(
                        &fixture.repo,
                        &incoming,
                        args,
                        "fixture peer stop",
                    );
                    environment::stop(
                        &fixture.repo,
                        &incoming,
                        Stop::Peer {
                            name: &policy.name,
                            project: &policy.project_name,
                        },
                        |_| {
                            effigy_runtime::signals::run_compose_plan_capture(&plan)
                                .map(|_| ())
                                .map_err(RunnerError::from)
                        },
                    )
                    .map(|_| String::new())
                    .map_err(RunnerError::from)
                }
                _ => unreachable!(),
            };

            let mut hold = Held::begin(&fixture.repo, &policy, "stop matrix holder")
                .unwrap()
                .unwrap();
            assert!(hold.attach_active().unwrap());
            let error = run_stop().expect_err("a different live holder refuses the stop");
            assert!(
                error.to_string().contains("hold"),
                "{backend}/{action}: {error}"
            );
            assert!(stop_calls().is_empty(), "{backend}/{action}");
            assert_eq!(fixture.only_lease().id, lease.id);
            assert!(secret.exists());
            drop(hold);

            let result = run_stop().unwrap_or_else(|error| panic!("{backend}/{action}: {error}"));
            let calls = stop_calls();
            assert_eq!(calls.len(), 1, "{backend}/{action}: {calls:?}");
            let call = &calls[0];
            assert!(call.contains(&policy.project_name), "{call}");
            assert_eq!(
                call.starts_with("nerdctl --profile effigy -- "),
                backend == "colima",
                "{call}"
            );
            assert!(
                call.contains(if action == "peer" {
                    "stop app"
                } else {
                    "down --remove-orphans"
                }),
                "{call}"
            );
            let record = environment::record(&policy).unwrap();
            assert_eq!(record.state, EnvState::Stopped);
            assert_eq!(record.engine().unwrap().retention, Retention::Held);
            assert_eq!(record.desired.is_none(), action == "reset");
            if action == "peer" {
                assert!(
                    secret.exists(),
                    "narrow peer stop leaves the incoming policy alone"
                );
                assert_eq!(fixture.only_lease().id, lease.id);
                fixture.down();
            } else {
                assert!(!secret.exists());
                assert!(fixture.leases().is_empty());
                if action == "down" {
                    assert_eq!(
                        json_report(result)["barge_lease"],
                        serde_json::json!({
                            "status": "returned", "lease_id": lease.id,
                        })
                    );
                }
            }
        }
    }
}

fn json_report(rendered: String) -> serde_json::Value {
    serde_json::from_str(&rendered).expect("JSON report")
}

fn validate_payload(report: &serde_json::Value, schema: &str) {
    let schema = serde_json::from_str(schema).expect("JSON schema");
    let errors = effigy_json_schema::validate(&schema, report).expect("valid schema");
    assert!(errors.is_empty(), "{errors:#?}\n{report}");
}

const STATUS_SCHEMA: &str = include_str!(
    "../../../../docs/knowledge/contracts/payload-schemas/effigy.container.status.v1.json"
);

const UP_SCHEMA: &str = include_str!(
    "../../../../docs/knowledge/contracts/payload-schemas/effigy.container.up.v1.json"
);

const DOWN_SCHEMA: &str = include_str!(
    "../../../../docs/knowledge/contracts/payload-schemas/effigy.container.down.v1.json"
);

#[test]
fn detached_json_attests_to_fresh_persistent_and_borrowed_lease_custody() {
    let fixture = LeaseFixture::managed("");
    let up = json_report(
        fixture
            .cli(&["container", "dev", "up", "--detach", "--json"])
            .unwrap(),
    );
    let lease = fixture.only_lease();
    validate_payload(&up, UP_SCHEMA);
    assert_eq!(
        up["barge_lease"],
        serde_json::json!({
            "status": "leased", "lease_id": lease.id, "revision": lease.revision,
            "owner": lease.owner, "profile": lease.profile, "project": lease.project,
            "fresh": true, "borrowed": false, "held": false, "ended": null
        })
    );
    assert_eq!(up["barge_lease"]["status"], "leased");
    assert_eq!(up["barge_lease"]["lease_id"], lease.id);
    assert_eq!(up["barge_lease"]["profile"], lease.profile);
    assert_eq!(up["barge_lease"]["project"], lease.project);
    assert_eq!(up["barge_lease"]["fresh"], true);
    assert_eq!(up["barge_lease"]["borrowed"], false);
    assert_eq!(up["barge_lease"]["held"], false);
    assert!(up["environment"]["backend"]
        .as_str()
        .unwrap()
        .contains("Docker"));
    assert_eq!(up["environment"]["record"]["state"], "active");
    assert_eq!(up["environment"]["record"]["retention"], "persistent");
    assert!(up["environment"]["record"]["generation"].as_u64().unwrap() > 0);
    assert!(up["environment"]["record"]["desired"].is_string());
    assert_eq!(
        up["environment"]["record"]["holders"],
        serde_json::json!([])
    );
    assert_eq!(up["volumes"], serde_json::json!([]));

    let status = json_report(fixture.cli(&["container", "status", "--json"]).unwrap());
    validate_payload(&status, STATUS_SCHEMA);
    assert_eq!(
        status["barge_lease"],
        serde_json::json!({
            "status": "leased", "lease_id": lease.id, "revision": lease.revision,
            "owner": lease.owner, "ended": null, "held": false
        })
    );
    assert_eq!(status["barge_lease"]["status"], "leased");
    assert_eq!(status["barge_lease"]["lease_id"], lease.id);
    assert!(status["barge_lease"]["ended"].is_null());
    assert_eq!(
        fixture.only_lease().revision,
        lease.revision,
        "status is read-only"
    );

    let down = json_report(fixture.cli(&["container", "down", "--json"]).unwrap());
    validate_payload(&down, DOWN_SCHEMA);
    assert_eq!(down["barge_lease"]["status"], "returned");
    assert_eq!(down["barge_lease"]["lease_id"], lease.id);
    assert_eq!(down["gateway_routes_removed"], true);
    assert_eq!(down["volume_disposition"], "preserved");
    assert_eq!(down["backend_stop"], "completed");
    let status = json_report(fixture.cli(&["container", "status", "--json"]).unwrap());
    assert_eq!(status["barge_lease"], serde_json::json!({"status": "none"}));
    validate_payload(&status, STATUS_SCHEMA);

    let held_up = || {
        json_report(
            with_cwd(&fixture.repo, || {
                run_container_up(
                    &fixture.repo,
                    None,
                    false,
                    true,
                    false,
                    true,
                    Retention::Held,
                    &[],
                )
            })
            .unwrap(),
        )
    };
    let up = held_up();
    assert_eq!(up["barge_lease"]["fresh"], true);
    assert_eq!(up["barge_lease"]["held"], true);
    assert_eq!(up["environment"]["record"]["retention"], "held");
    let borrowed = held_up();
    validate_payload(&borrowed, UP_SCHEMA);
    assert_eq!(borrowed["barge_lease"]["borrowed"], true);
    assert_eq!(borrowed["barge_lease"]["fresh"], false);
    assert_eq!(borrowed["barge_lease"]["held"], true);
    assert_eq!(
        borrowed["barge_lease"]["lease_id"],
        up["barge_lease"]["lease_id"]
    );
    fixture.down();
}

#[test]
fn unreadable_barge_records_are_reported_and_block_a_clean_down_claim() {
    let fixture = LeaseFixture::managed("");
    fixture.up(false, Retention::Persistent).expect("up");
    let lease_path = fixture.lease_path(&fixture.only_lease().id);
    let bytes = fs::read(&lease_path).unwrap();
    fs::write(&lease_path, "malformed lease").unwrap();

    let status = json_report(fixture.cli(&["container", "status", "--json"]).unwrap());
    validate_payload(&status, STATUS_SCHEMA);
    assert_eq!(
        status["barge_lease"],
        serde_json::json!({
            "status": "unreadable", "error": status["barge_lease"]["error"]
        })
    );
    assert!(status["barge_lease"]["error"]
        .as_str()
        .unwrap()
        .contains("invalid"));
    let up = fixture
        .cli(&["container", "up", "--detach", "--json"])
        .unwrap_err();
    assert_eq!(
        up.json_error_value().unwrap()["barge_lease"]["status"],
        "unreadable"
    );

    let down = fixture.cli(&["container", "down", "--json"]).unwrap_err();
    assert_ne!(down.process_exit_code(), 0);
    let details = down.json_error_value().unwrap();
    validate_payload(&details, DOWN_SCHEMA);
    assert_eq!(details["ok"], false);
    assert_eq!(details["backend_stop"], "completed");
    assert_eq!(details["gateway_routes_removed"], true);
    assert_eq!(details["barge_lease"]["status"], "error");
    assert!(details["barge_lease"]["error"]
        .as_str()
        .unwrap()
        .contains("invalid"));
    assert!(!fixture.state.join("running").exists());
    assert_eq!(fs::read_to_string(&lease_path).unwrap(), "malformed lease");
    fs::write(&lease_path, bytes).unwrap();
    fixture.down();
}

#[test]
fn gateway_failure_and_a_renewed_reservation_both_survive_down_reporting() {
    let fixture = LeaseFixture::managed("");
    fixture.up(false, Retention::Persistent).expect("up");
    let lease = fixture.only_lease();
    let path = fixture.lease_path(&lease.id);
    let mut renewed: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    renewed["revision"] = serde_json::json!(lease.revision + 1);
    fs::write(fixture.state.join("replace-lease"), renewed.to_string()).unwrap();
    fs::write(
        fixture.state.join("lease-path"),
        path.as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    let gateway = fixture.state.join("missing-gateway");
    let env = EnvGuard::set_many(&[(
        "EFFIGY_GATEWAY_PRIVATE_STATE_ROOT",
        Some(gateway.display().to_string()),
    )]);

    let error = fixture
        .cli(&["container", "dev", "down", "--json"])
        .unwrap_err();
    let report = error.json_error_value().expect("partial teardown");
    validate_payload(&report, DOWN_SCHEMA);
    assert_ne!(error.process_exit_code(), 0);
    assert_eq!(report["ok"], false);
    assert_eq!(report["backend_stop"], "completed");
    assert_eq!(report["gateway_routes_removed"], false);
    assert!(report["gateway_withdrawal_error"]
        .as_str()
        .unwrap()
        .contains("missing-gateway"));
    assert_eq!(report["barge_lease"]["status"], "error");
    assert_eq!(report["barge_lease"]["lease_id"], lease.id);
    assert!(report["barge_lease"]["error"]
        .as_str()
        .unwrap()
        .contains("changed during teardown"));
    assert_eq!(report["volume_disposition"], "preserved");
    assert!(!fixture.state.join("running").exists());
    assert_eq!(fixture.only_lease().revision, lease.revision + 1);
    drop(env);
    fixture.down();
}

#[test]
fn attached_up_cli_skips_colima_cache_drop_on_exit_and_startup_failure() {
    for failed_up in [false, true] {
        for no_vm_cache_drop in [false, true] {
            let fixture =
                LeaseFixture::managed("\n[containers.dev.lifecycle]\non_task_exit = \"stop\"");
            let env = EnvGuard::set_many(&[
                ("EFFIGY_COMPOSE_BACKEND", Some("colima".to_owned())),
                ("EFFIGY_CONTAINER_STREAM", Some("1".to_owned())),
                (
                    "EFFIGY_TEST_SKIP_COLIMA_HOST_PATH_CHECK",
                    Some("1".to_owned()),
                ),
            ]);
            write_executable(
                &fixture.bin.join("colima"),
                &format!(
                    "#!/bin/sh\nprintf '%s\n' \"$*\" >> '{state}/colima.log'\ncase \"$1\" in\n list) printf '%s\n' '{{\"name\":\"effigy\",\"status\":\"Running\",\"runtime\":\"containerd\"}}' ;;\n nerdctl) exec '{bin}/docker' \"$@\" ;;\nesac\n",
                    state = fixture.state.display(),
                    bin = fixture.bin.display(),
                ),
            );
            if failed_up {
                fixture.fail_up();
            }
            let mut args = vec!["container", "dev", "up", "--attach"];
            if no_vm_cache_drop {
                args.push("--no-vm-cache-drop");
            }
            let outcome = fixture.cli(&args);
            assert_eq!(outcome.is_err(), failed_up, "{outcome:?}");
            let calls = fs::read_to_string(fixture.state.join("colima.log")).unwrap();
            assert_eq!(
                calls
                    .lines()
                    .filter(|line| line.split_whitespace().any(|arg| arg == "down"))
                    .count(),
                1,
                "{calls}",
            );
            assert_eq!(
                calls.matches("drop_caches").count(),
                usize::from(!no_vm_cache_drop),
                "{calls}"
            );
            assert!(fixture.leases().is_empty());
            drop(env);
        }
    }
}

#[test]
fn failed_up_returns_its_new_lease_and_keeps_a_running_stacks_lease() {
    let fixture = LeaseFixture::managed("");
    fixture.fail_up();
    fixture
        .up(false, Retention::Persistent)
        .expect_err("compose up fails");
    assert_eq!(fixture.applies()[0].len(), 1);
    assert_eq!(fixture.leases(), Vec::new());

    fs::remove_file(fixture.state.join("fail-up")).expect("restore");
    fixture.up(false, Retention::Persistent).expect("up");
    let lease = fixture.only_lease();
    fixture.fail_up();
    fixture
        .up(false, Retention::Persistent)
        .expect_err("repeat up fails");
    assert_eq!(fixture.only_lease().id, lease.id);
    fixture.down();
}

#[test]
fn a_full_pool_refuses_before_compose_runs() {
    let fixture = LeaseFixture::new(r#"{"profiles":[{"name":"effigy","max":0}]}"#, "");

    let error = fixture
        .up(false, Retention::Persistent)
        .expect_err("no slot");

    assert!(error.to_string().contains("is full"), "{error}");
    assert!(!fixture.state.join("up-compose").exists());
    assert_eq!(fixture.leases(), Vec::new());
}

#[test]
fn held_stack_keeps_its_lease_through_idle_linger_and_the_reaper_returns_it() {
    let fixture = LeaseFixture::managed("");
    // A CI checkout's stacks are workers, whose released hold ends the lease.
    let _ci = EnvGuard::set_many(&[("CI", Some("true".to_owned()))]);
    fixture.up(false, Retention::Held).expect("task ensure");
    let lease = fixture.only_lease();
    assert_eq!(lease.class, ContainerClass::Worker);
    assert!(fixture.recorded_hold(&lease.id));
    assert_eq!(lease.ended, None, "this process holds it");
    let policy = fixture.policy();

    // A crashed holder leaves the lease for a sweep; a session of the same
    // checkout that applies nothing takes it back and leaves the stack alone.
    barge_lifecycle::release_hold(&policy);
    assert_eq!(
        fixture.only_lease().ended.map(|ending| ending.reason),
        Some(ContainerEndReason::HoldReleased)
    );
    barge_lifecycle::hold_for_session(&policy);
    let lease = fixture.only_lease();
    assert_eq!(lease.ended, None);
    assert!(
        fixture.state.join("running").exists(),
        "nothing was torn down"
    );

    let _reaper = EnvGuard::set_many(&[
        (
            "EFFIGY_DISABLE_HOST_CONTAINER_LEASE_REAPER",
            Some("1".to_owned()),
        ),
        ("EFFIGY_CONTAINER_IDLE_TIMEOUT_SECS", Some("1".to_owned())),
    ]);
    crate::runner::environment::release(&fixture.repo, &policy);
    assert_eq!(fixture.leases().len(), 1, "the stack is lingering");
    let token = crate::runner::environment::record(&policy)
        .and_then(|record| record.engine().and_then(|e| e.idle_reap_token.clone()))
        .expect("armed idle reap");
    crate::runner::environment::run_idle_reaper(effigy_cli::InternalContainerLeaseReaperArgs {
        repo_root: fixture.repo.clone(),
        container_name: "dev".to_owned(),
        token,
    })
    .expect("idle reap");

    assert!(!fixture.state.join("running").exists());
    assert_eq!(fixture.leases(), Vec::new());
}

#[test]
fn attached_session_returns_its_lease_on_stop_and_keeps_it_for_a_stack_left_running() {
    let _stream = EnvGuard::set_many(&[("EFFIGY_CONTAINER_STREAM", Some("1".to_owned()))]);
    {
        let fixture =
            LeaseFixture::managed("\n[containers.dev.lifecycle]\non_task_exit = \"stop\"");
        fixture
            .up(true, Retention::Persistent)
            .expect("attached up");
        assert_eq!(fixture.applies()[0].len(), 1);
        assert_eq!(fixture.leases(), Vec::new());
    }
    let fixture =
        LeaseFixture::managed("\n[containers.dev.lifecycle]\non_task_exit = \"leave-running\"");
    let _ci = EnvGuard::set_many(&[("CI", Some("true".to_owned()))]);
    fixture
        .up(true, Retention::Persistent)
        .expect("attached up");
    let lease = fixture.only_lease();
    assert_eq!(lease.class, ContainerClass::Worker);
    assert!(!fixture.recorded_hold(&lease.id));
    assert_eq!(lease.ended, None);
    fixture
        .up(true, Retention::Persistent)
        .expect("reuse persistent lease");
    assert_eq!(fixture.only_lease().id, lease.id);
    assert_eq!(fixture.only_lease().ended, None);
    fixture.down();
    assert_eq!(fixture.leases(), Vec::new());
}

#[test]
fn leave_running_session_promotes_a_live_held_task_lease() {
    let _stream = EnvGuard::set_many(&[("EFFIGY_CONTAINER_STREAM", Some("1".to_owned()))]);
    let fixture =
        LeaseFixture::managed("\n[containers.dev.lifecycle]\non_task_exit = \"leave-running\"");
    let _ci = EnvGuard::set_many(&[("CI", Some("true".to_owned()))]);
    fixture.up(false, Retention::Held).expect("held task stack");
    let lease = fixture.only_lease();
    assert!(fixture.recorded_hold(&lease.id));
    fixture
        .up(true, Retention::Persistent)
        .expect("promote the live held lease");
    assert_eq!(fixture.only_lease().id, lease.id);
    assert_eq!(fixture.only_lease().ended, None);
    assert!(!fixture.recorded_hold(&lease.id));
    assert!(fixture.state.join("running").exists());
    assert_eq!(
        fixture.applies(),
        [vec![lease.id.clone()], vec![lease.id.clone()]]
    );
    barge_lifecycle::release_hold(&fixture.policy());
    assert_eq!(
        fixture.only_lease().ended,
        None,
        "the promoted lease survives the task hold"
    );
    assert!(fixture.state.join("running").exists());
    let calls = fs::read_to_string(fixture.state.join("args.log")).expect("runtime calls");
    assert!(
        !calls
            .lines()
            .any(|line| line.split_whitespace().any(|arg| arg == "down")),
        "promotion must not tear down the stack: {calls}"
    );
    fixture.down();
}

/// A long-lived process that held a lease another teardown returned reserves
/// the stack again instead of reusing the returned ID.
#[test]
fn a_returned_lease_is_not_reused_by_its_former_holder() {
    let fixture = LeaseFixture::managed("");
    fixture.up(false, Retention::Held).expect("task ensure");
    let first = fixture.only_lease();
    fixture
        .account()
        .container_return(&first.id)
        .expect("return from elsewhere");

    fixture.up(false, Retention::Held).expect("next ensure");

    let second = fixture.only_lease();
    assert_ne!(second.id, first.id);
    assert_eq!(fixture.applies().last().unwrap(), &vec![second.id.clone()]);
    fixture.down();
}

/// A task loads its policy before it has a lease. Its first apply must still
/// carry the label, whether that apply is the `up` of a stopped stack or the
/// task's own apply over a running one, and the next activation must render the
/// same stack.
#[test]
fn every_task_activation_apply_is_labelled_from_the_first() {
    for already_running in [false, true] {
        let fixture = LeaseFixture::managed("");
        if already_running {
            fs::write(fixture.state.join("running"), "").expect("running stack");
        }
        let _reaper = no_reaper();
        let activate = || {
            with_cwd(&fixture.repo, || {
                activate_routed_container_runtime(&fixture.repo, "dev")
            })
            .expect("task activation")
        };

        let first = activate();
        let lease = fixture.only_lease();
        let labels = vec![lease.id.clone()];
        assert_eq!(
            fixture.applies(),
            std::slice::from_ref(&labels),
            "{already_running}"
        );
        let rendered = first.policy.compose_files.clone();
        drop(first);

        let second = activate();
        assert_eq!(fixture.only_lease().id, lease.id);
        assert_eq!(second.policy.compose_files, rendered, "one render digest");
        assert!(fixture.applies().iter().all(|apply| apply == &labels));
        drop(second);
        fixture.down();
        assert_eq!(fixture.leases(), Vec::new());
    }
}

/// A released hold is renewed under a new ID, which the next apply renders:
/// Compose sees a changed label and recreates the services.
#[test]
fn a_renewed_lease_renders_its_new_id_on_the_next_apply() {
    let fixture = LeaseFixture::managed("");
    let _ci = EnvGuard::set_many(&[("CI", Some("true".to_owned()))]);
    fixture.up(false, Retention::Held).expect("task ensure");
    let first = fixture.only_lease();
    barge_lifecycle::release_hold(&fixture.policy());

    fixture.up(false, Retention::Held).expect("next ensure");

    let second = fixture.only_lease();
    assert_ne!(second.id, first.id);
    assert_eq!(
        fixture.applies(),
        [vec![first.id.clone()], vec![second.id.clone()]]
    );
    fixture.down();
}

/// Deleting a profile's VM destroys every stack on it, so all of its leases go
/// back at once.
#[test]
fn purging_a_profile_returns_all_of_its_leases_and_no_others() {
    let fixture = LeaseFixture::new(
        r#"{"profiles":[{"name":"effigy","max":2},{"name":"effigy-release","max":1}]}"#,
        "",
    );
    fixture.up(false, Retention::Persistent).expect("up");
    let account = fixture.account();
    let lease = |profile: &str| barge::container::ContainerLeaseRequest {
        profile: profile.to_owned(),
        project: "another-stack".to_owned(),
        owner: barge::container::ContainerOwner::Checkout(fixture.repo.clone()),
        class: ContainerClass::Worker,
        hold: false,
        wait: None,
    };
    for profile in ["effigy", "effigy-release"] {
        let _ = account.container_lease(&lease(profile)).expect("lease");
    }
    assert_eq!(fixture.leases().len(), 3);
    // The profile exists until Colima deletes it.
    write_executable(
        &fixture.bin.join("colima"),
        &format!(
            "#!/bin/sh\nstate='{}'\ncase \"$1\" in\n  list) [ -f \"$state/deleted\" ] || echo '{{\"name\":\"effigy\",\"status\":\"Stopped\",\"cpus\":4,\"memory\":8589934592,\"disk\":107374182400}}' ;;\n  delete) : > \"$state/deleted\" ;;\nesac\nexit 0\n",
            fixture.state.display()
        ),
    );

    with_cwd(&fixture.repo, || {
        crate::runner::container_command::run_container_command(effigy_cli::ContainerArgs {
            subcommand: effigy_cli::ContainerSubcommand::Profile {
                subcommand: effigy_cli::ContainerProfileSubcommand::Purge {
                    profile: Some("effigy".to_owned()),
                    yes: true,
                },
            },
            repo_override: None,
            output_json: true,
        })
    })
    .expect("purge");

    assert!(fixture.state.join("deleted").exists());
    assert_eq!(fixture.only_lease().profile, "effigy-release");
}

#[test]
fn undeclared_profile_passes_through_without_a_lease_or_label() {
    let fixture = LeaseFixture::new(r#"{"profiles":[{"name":"other","max":1}]}"#, "");

    let up = json_report(
        fixture
            .cli(&["container", "up", "--detach", "--json"])
            .unwrap(),
    );
    validate_payload(&up, UP_SCHEMA);
    assert_eq!(
        up["barge_lease"],
        serde_json::json!({
            "status": "unmanaged", "profile": "effigy", "project": "barge-fixture"
        })
    );
    let status = json_report(fixture.cli(&["container", "status", "--json"]).unwrap());
    validate_payload(&status, STATUS_SCHEMA);
    assert_eq!(status["barge_lease"], up["barge_lease"]);

    assert_eq!(fixture.applies(), [Vec::<String>::new()]);
    assert_eq!(fixture.leases(), Vec::new());
    let down = json_report(fixture.cli(&["container", "down", "--json"]).unwrap());
    validate_payload(&down, DOWN_SCHEMA);
    assert_eq!(down["barge_lease"]["status"], "unmanaged");
}

/// A pinned host port that another process holds refuses the bring-up before a
/// lease is taken and before Compose applies anything (effigy#1277).
#[test]
fn a_held_pinned_host_port_refuses_before_compose_applies_anything() {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .expect("hold a loopback port");
    let port = listener.local_addr().expect("bound address").port();
    let fixture = LeaseFixture::managed(&format!("ports = [\"{port}:80\"]"));
    assert!(
        publish_app_mapping(&fixture.repo, &format!("{port}:80")) > 0,
        "the fixture service publishes the pinned mapping"
    );

    let error = fixture
        .up(false, Retention::Persistent)
        .expect_err("a held pinned port refuses the bring-up");

    let message = error.to_string();
    assert!(
        message.contains(&format!("pins host port {port}"))
            && message.contains("is already held by"),
        "{message}"
    );
    assert!(
        !fixture.state.join("up-compose").exists(),
        "Compose applied nothing"
    );
    assert_eq!(fixture.leases(), Vec::new(), "no lease was taken");
    drop(listener);
}

/// A derived host port (`stable_ports`) that another process holds refuses the
/// same way, before Compose or a lease (effigy#1277).
#[test]
fn a_held_derived_host_port_refuses_before_compose_applies_anything() {
    let fixture = LeaseFixture::managed("stable_ports = true");
    assert!(
        publish_app_port(&fixture.repo) > 0,
        "the fixture compose declares the app service"
    );
    let owner = fixture.repo.display().to_string();
    let port = effigy_containers::policy::ports::stable_host_port(&owner, 80, &mut Vec::new());
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
        .expect("hold the derived loopback port");

    let error = fixture
        .up(false, Retention::Persistent)
        .expect_err("a held derived port refuses the bring-up");

    let message = error.to_string();
    assert!(
        message.contains(&format!("pins host port {port}"))
            && message.contains("is already held by"),
        "{message}"
    );
    assert!(
        !fixture.state.join("up-compose").exists(),
        "Compose applied nothing"
    );
    assert_eq!(fixture.leases(), Vec::new(), "no lease was taken");
    drop(listener);
}

/// Publish container port 80 of the fixture's `app` service, wherever the
/// fixture's catalog fragment keeps its image line. Returns how many files were edited.
fn publish_app_port(dir: &Path) -> usize {
    publish_app_mapping(dir, "80:80")
}

fn publish_app_mapping(dir: &Path, mapping: &str) -> usize {
    let mut edited = 0;
    for entry in fs::read_dir(dir).expect("fixture directory") {
        let path = entry.expect("fixture entry").path();
        if path.is_dir() {
            edited += publish_app_mapping(&path, mapping);
            continue;
        }
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if !text.lines().any(|line| line.trim() == "image: example:one") {
            continue;
        }
        let mut out = String::new();
        for line in text.lines() {
            out.push_str(line);
            out.push('\n');
            if line.trim() == "image: example:one" {
                let indent: String = line.chars().take_while(|c| *c == ' ').collect();
                // `stable_ports` replaces the host port, so the source names only the container port's pair.
                out.push_str(&format!("{indent}ports:\n{indent}  - \"{mapping}\"\n"));
            }
        }
        fs::write(&path, out).expect("publish the app port");
        edited += 1;
    }
    edited
}

#[test]
fn up_and_status_emit_revision_and_owner_and_down_fences_on_expected_lease() {
    let fixture = LeaseFixture::managed("");
    let up = json_report(
        fixture
            .cli(&["container", "dev", "up", "--detach", "--json"])
            .expect("up"),
    );
    validate_payload(&up, UP_SCHEMA);
    let lease = fixture.only_lease();
    assert_eq!(up["barge_lease"]["lease_id"], lease.id);
    assert_eq!(up["barge_lease"]["revision"], lease.revision);
    assert_eq!(
        up["barge_lease"]["owner"],
        serde_json::to_value(&lease.owner).unwrap()
    );

    let status = json_report(
        fixture
            .cli(&["container", "dev", "status", "--json"])
            .unwrap(),
    );
    validate_payload(&status, STATUS_SCHEMA);
    assert_eq!(status["barge_lease"]["revision"], lease.revision);
    assert_eq!(
        status["barge_lease"]["owner"],
        serde_json::to_value(&lease.owner).unwrap()
    );

    // Wrong lease ID refuses without stopping containers or returning the lease.
    let wrong_id = fixture
        .cli(&[
            "container",
            "dev",
            "down",
            "--expect-lease-id",
            "lease-wrong",
            "--json",
        ])
        .expect_err("mismatched lease id must refuse");
    assert_ne!(wrong_id.process_exit_code(), 0);
    let wrong_id_json = wrong_id.json_error_value().expect("structured refusal");
    validate_payload(&wrong_id_json, DOWN_SCHEMA);
    let reason = format!("observed Barge lease `{}` does not match expected lease `lease-wrong`; refusing teardown without stopping containers", lease.id);
    assert_eq!(
        wrong_id_json["lease_fence"],
        serde_json::json!({
            "mismatch": "lease_id_mismatch", "reason": reason,
            "expected_lease_id": "lease-wrong", "expected_lease_revision": null,
            "expected_owner": lease.owner,
            "observed": {"status": "leased", "lease_id": lease.id, "revision": lease.revision,
                "owner": lease.owner, "ended": null, "held": false}
        })
    );
    assert_eq!(
        wrong_id_json["barge_lease"],
        serde_json::json!({
            "status": "error", "lease_id": lease.id, "error": reason
        })
    );
    assert_eq!(wrong_id_json["volume_disposition"], "preserved");
    assert_eq!(wrong_id_json["gateway_routes_removed"], false);
    assert_eq!(wrong_id_json["ok"], false);
    assert_eq!(wrong_id_json["backend_stop"], "not_dispatched");
    assert_eq!(
        wrong_id_json["lease_fence"]["mismatch"],
        "lease_id_mismatch"
    );
    assert!(
        fixture.state.join("running").exists(),
        "containers must stay running when lease fence refuses"
    );
    assert_eq!(fixture.only_lease().id, lease.id);

    // Wrong revision refuses without stopping containers or returning the lease.
    let wrong_rev = (lease.revision + 1).to_string();
    let wrong_rev_err = fixture
        .cli(&[
            "container",
            "dev",
            "down",
            "--expect-lease-id",
            &lease.id,
            "--expect-lease-revision",
            &wrong_rev,
            "--json",
        ])
        .expect_err("mismatched revision must refuse");
    assert_ne!(wrong_rev_err.process_exit_code(), 0);
    let wrong_rev_json = wrong_rev_err
        .json_error_value()
        .expect("structured refusal");
    validate_payload(&wrong_rev_json, DOWN_SCHEMA);
    assert_eq!(wrong_rev_json["backend_stop"], "not_dispatched");
    assert_eq!(
        wrong_rev_json["lease_fence"]["mismatch"],
        "revision_mismatch"
    );
    assert!(fixture.state.join("running").exists());
    assert_eq!(fixture.only_lease().id, lease.id);

    // Exact match succeeds and returns the lease cleanly.
    let expected_rev = lease.revision.to_string();
    let down = json_report(
        fixture
            .cli(&[
                "container",
                "dev",
                "down",
                "--expect-lease-id",
                &lease.id,
                "--expect-lease-revision",
                &expected_rev,
                "--json",
            ])
            .expect("matching fence succeeds"),
    );
    validate_payload(&down, DOWN_SCHEMA);
    assert_eq!(down["ok"], true);
    assert_eq!(down["backend_stop"], "completed");
    assert_eq!(down["barge_lease"]["status"], "returned");
    assert_eq!(down["barge_lease"]["lease_id"], lease.id);
    assert!(!fixture.state.join("running").exists());
    assert!(fixture.leases().is_empty());

    // Absent lease refuses when `--expect-lease-id` is supplied.
    let absent_err = fixture
        .cli(&[
            "container",
            "dev",
            "down",
            "--expect-lease-id",
            &lease.id,
            "--json",
        ])
        .expect_err("absent lease must refuse");
    let absent_json = absent_err.json_error_value().expect("structured refusal");
    validate_payload(&absent_json, DOWN_SCHEMA);
    let reason = &absent_json["lease_fence"]["reason"];
    assert_eq!(
        absent_json["lease_fence"],
        serde_json::json!({
            "mismatch": "absent", "reason": reason, "expected_lease_id": lease.id,
            "expected_lease_revision": null, "expected_owner": lease.owner,
            "observed": {"status": "none"}
        })
    );
    assert_eq!(
        absent_json["barge_lease"],
        serde_json::json!({
            "status": "error", "lease_id": null, "error": reason
        })
    );
}

#[test]
fn release_managed_environment_propagates_no_vm_cache_drop() {
    for no_vm_cache_drop in [false, true] {
        let fixture = LeaseFixture::managed("");
        let env = fixture.enable_colima();
        fixture.up(false, Retention::Persistent).expect("up");
        let run_id = effigy_kernel::id::RunId::new(1, [0; 10]).expect("run id");
        with_cwd(&fixture.repo, || {
            crate::runner::container_command::release_managed_environment(
                &fixture.repo,
                Some("dev"),
                run_id,
                no_vm_cache_drop,
                false,
            )
        })
        .expect("managed release succeeds");

        let calls = fs::read_to_string(fixture.state.join("colima.log")).unwrap();
        assert_eq!(
            calls.matches("drop_caches").count(),
            usize::from(!no_vm_cache_drop),
            "no_vm_cache_drop={no_vm_cache_drop}: {calls}"
        );
        drop(env);
    }
}

const FAKE_DOCKER_WITH_VOLUMES: &str = r#"#!/bin/sh
state="@STATE@"
barge="@BARGE@"
printf '%s\n' "$*" >> "$state/args.log"
subcmd=""
for arg in "$@"; do
  case "$arg" in
    volume|up|down|ps|inspect|logs) subcmd="$arg"; break ;;
  esac
done
case "$subcmd" in
  "") case "$*" in *version*) printf 'Docker Compose version v2.30.0\n' ;; esac ;;
  volume)
    case "$*" in
      *"volume ls --quiet"*)
        count=0
        if [ -f "$state/volume-ls-count" ]; then
          count=$(cat "$state/volume-ls-count")
        fi
        count=$((count + 1))
        printf '%s\n' "$count" > "$state/volume-ls-count"
        if [ -f "$state/record-leases-on-ls-$count" ]; then
          : > "$state/leases-at-admission"
          if [ -d "$barge/container-leases" ]; then
            for lf in "$barge/container-leases"/*.json; do
              [ -f "$lf" ] && printf '%s\n' "${lf##*/}" >> "$state/leases-at-admission"
            done
          fi
        fi
        if [ -f "$state/fail-volume-ls" ] || [ -f "$state/fail-volume-ls-$count" ]; then
          echo 'volume store unavailable' >&2
          exit 1
        fi
        mkdir -p "$state/volumes"
        if [ -f "$state/create-db-on-ls-$count" ]; then
          printf 'com.docker.compose.project=barge-fixture\n' > "$state/volumes/db-data"
        fi
        for p in "$state/volumes"/*; do
          [ -f "$p" ] && printf '%s\n' "${p##*/}"
        done
        ;;
      *"volume create"*)
        mkdir -p "$state/volumes"
        name=''
        for arg do name="$arg"; done
        if [ ! -f "$state/volumes/$name" ]; then
          : > "$state/volumes/$name.tmp"
          expect_label=0
          for arg do
            if [ "$expect_label" -eq 1 ]; then
              printf '%s\n' "$arg" >> "$state/volumes/$name.tmp"
              expect_label=0
            elif [ "$arg" = "--label" ]; then
              expect_label=1
            fi
          done
          mv "$state/volumes/$name.tmp" "$state/volumes/$name"
        fi
        printf '%s\n' "$*" > "$state/volume-create-$name"
        ;;
      *"volume inspect"*)
        if [ -f "$state/fail-volume-inspect" ]; then echo 'volume inspect failed' >&2; exit 1; fi
        printf '['
        sep=''
        ready=0
        for arg do
          if [ "$ready" -eq 0 ]; then
            [ "$arg" = inspect ] && ready=1
            continue
          fi
          case "$arg" in
            --format) ;;
            *)
              labels=''
              lsep=''
              if [ -f "$state/volumes/$arg" ]; then
                while IFS= read -r line; do
                  [ -z "$line" ] && continue
                  k="${line%%=*}"
                  v="${line#*=}"
                  labels="${labels}${lsep}\"${k}\":\"${v}\""
                  lsep=','
                done < "$state/volumes/$arg"
              fi
              printf '%s{"Name":"%s","Labels":{%s}}' "$sep" "$arg" "$labels"
              sep=','
              ;;
          esac
        done
        printf ']\n'
        ;;
    esac
    ;;
  up)
    : > "$state/up-compose"
    if [ -f "$state/fail-up" ]; then echo 'no such image' >&2; exit 1; fi
    : > "$state/running"
    ;;
  ps)
    if [ -f "$state/running" ]; then
      printf 'barge-fixture-app-1\tUp 1 second\t\tbarge-fixture\t@REPO@\tapp\tFalse\n'
    fi
    ;;
  inspect)
    id=$(printf '%064d' 0 | tr 0 a)
    printf '[{"Id":"%s","Name":"/barge-fixture-app-1","State":{"Status":"running","Running":true,"ExitCode":0},"Config":{"Labels":{"com.docker.compose.project":"barge-fixture","com.docker.compose.service":"app","com.docker.compose.oneoff":"False","com.docker.compose.project.working_dir":"@REPO@","com.effigy.checkout":"@REPO@"}},"Mounts":[{"Type":"bind","Source":"@REPO@","Destination":"/workspace","RW":true}],"NetworkSettings":{"Ports":{}}}]\n' "$id"
    ;;
  down)
    rm -f "$state/running"
    ;;
esac
exit 0
"#;

fn install_volume_fixture(fixture: &LeaseFixture, services: &[(&str, &str)]) {
    let catalog_root = fixture.repo.join("infra/dev/catalog");
    let _ = fs::remove_dir_all(&catalog_root);
    let mut service_lines = String::new();
    for (name, fragment) in services {
        let id = format!("fixture-{name}");
        let dir = catalog_root.join(&id);
        fs::create_dir_all(&dir).expect("catalog dir");
        fs::write(
            dir.join("service.toml"),
            format!("[service]\nname = \"{id}\"\n"),
        )
        .expect("service.toml");
        fs::write(dir.join("compose.fragment.yml"), fragment).expect("compose fragment");
        service_lines.push_str(&format!("{name} = {{ catalog = \"{id}\" }}\n"));
    }
    fs::write(
        fixture.repo.join("effigy.toml"),
        format!(
            "[containers]\ndefault = \"dev\"\n\n[containers.dev]\nprimary_service = \"app\"\nproject_name = \"barge-fixture\"\nworking_dir = \"/workspace\"\n\n[containers.dev.host]\nmounts = [\"./:/workspace\"]\n\n[containers.dev.services]\n{service_lines}"
        ),
    )
    .expect("manifest");
    write_executable(
        &fixture.bin.join("docker"),
        &FAKE_DOCKER_WITH_VOLUMES
            .replace("@STATE@", &fixture.state.display().to_string())
            .replace("@BARGE@", &fixture.barge.display().to_string())
            .replace("@REPO@", &fixture.repo.display().to_string()),
    );
}

#[test]
fn detached_up_reports_created_then_reused_after_down_and_mixed() {
    let fixture = LeaseFixture::managed("");
    install_volume_fixture(
        &fixture,
        &[
            (
                "app",
                "services:\n  app:\n    image: example:one\n    volumes:\n      - app-node-modules:/workspace/node_modules\nvolumes:\n  app-node-modules: {}\n",
            ),
            (
                "db",
                "services:\n  db:\n    image: postgres:16\n    volumes:\n      - db-data:/var/lib/postgresql/data\nvolumes:\n  db-data: {}\n",
            ),
            (
                "redis",
                "services:\n  redis:\n    image: redis:7\n    volumes:\n      - redis-data:/data\nvolumes:\n  redis-data: {}\n",
            ),
        ],
    );

    let first = json_report(
        fixture
            .cli(&["container", "dev", "up", "--detach", "--json"])
            .expect("first up"),
    );
    validate_payload(&first, UP_SCHEMA);
    assert_eq!(
        first["volumes"],
        serde_json::json!([
            {"name": "db-data", "service": "db", "ownership": "checkout", "disposition": "created"},
            {"name": "redis-data", "service": "redis", "ownership": "checkout", "disposition": "created"},
        ])
    );

    fixture.down();
    let second = json_report(
        fixture
            .cli(&["container", "dev", "up", "--detach", "--json"])
            .expect("second up after down"),
    );
    validate_payload(&second, UP_SCHEMA);
    assert_eq!(
        second["volumes"],
        serde_json::json!([
            {"name": "db-data", "service": "db", "ownership": "checkout", "disposition": "reused"},
            {"name": "redis-data", "service": "redis", "ownership": "checkout", "disposition": "reused"},
        ])
    );

    fixture.down();
    fs::remove_file(fixture.state.join("volumes/redis-data")).unwrap();
    let mixed = json_report(
        fixture
            .cli(&["container", "dev", "up", "--detach", "--json"])
            .expect("mixed up"),
    );
    validate_payload(&mixed, UP_SCHEMA);
    assert_eq!(
        mixed["volumes"],
        serde_json::json!([
            {"name": "db-data", "service": "db", "ownership": "checkout", "disposition": "reused"},
            {"name": "redis-data", "service": "redis", "ownership": "checkout", "disposition": "created"},
        ])
    );
    fixture.down();
}

#[test]
fn require_fresh_volumes_refuses_existing_unreadable_running_and_borrowed_returning_lease() {
    let fixture = LeaseFixture::managed("");
    install_volume_fixture(
        &fixture,
        &[
            (
                "app",
                "services:\n  app:\n    image: example:one\n    volumes:\n      - app-node-modules:/workspace/node_modules\nvolumes:\n  app-node-modules: {}\n",
            ),
            (
                "db",
                "services:\n  db:\n    image: postgres:16\n    volumes:\n      - db-data:/var/lib/postgresql/data\nvolumes:\n  db-data: {}\n",
            ),
        ],
    );

    // Pre-existing cache volume must neither appear nor cause a refusal.
    fs::create_dir_all(fixture.state.join("volumes")).unwrap();
    fs::write(
        fixture.state.join("volumes/app-node-modules"),
        "com.docker.compose.project=barge-fixture\n",
    )
    .unwrap();

    // Absent persistent volume starts normally.
    let fresh = json_report(
        fixture
            .cli(&[
                "container",
                "dev",
                "up",
                "--detach",
                "--require-fresh-volumes",
                "--json",
            ])
            .expect("fresh up succeeds"),
    );
    validate_payload(&fresh, UP_SCHEMA);
    assert_eq!(
        fresh["volumes"],
        serde_json::json!([
            {"name": "db-data", "service": "db", "ownership": "checkout", "disposition": "created"},
        ])
    );

    // Already running environment refuses before Compose and keeps running.
    let running_err = fixture
        .cli(&[
            "container",
            "dev",
            "up",
            "--detach",
            "--require-fresh-volumes",
            "--json",
        ])
        .expect_err("already running must refuse");
    let running_msg = refusal_cause(&running_err);
    assert!(running_msg.contains("already running"), "{running_msg}");

    // Down keeps db-data; next --require-fresh-volumes refuses naming db-data,
    // runs no volume create, runs no Compose, and returns the reservation.
    fixture.down();
    assert_eq!(fixture.leases(), Vec::new());
    let _ = fs::remove_file(fixture.state.join("up-compose"));
    let _ = fs::remove_file(fixture.state.join("args.log"));
    let existing_err = fixture
        .cli(&[
            "container",
            "dev",
            "up",
            "--detach",
            "--require-fresh-volumes",
            "--json",
        ])
        .expect_err("existing volume must refuse");
    let existing_msg = refusal_cause(&existing_err);
    assert!(existing_msg.contains("db-data"), "{existing_msg}");
    assert!(!fixture.state.join("up-compose").exists());
    assert!(!fs::read_to_string(fixture.state.join("args.log"))
        .unwrap_or_default()
        .contains("volume create"));
    assert_eq!(fixture.leases(), Vec::new(), "reservation must be returned");

    // Unreadable listing refuses naming db-data, runs no volume create, runs no
    // Compose, and returns the reservation.
    fs::remove_file(fixture.state.join("volumes/db-data")).unwrap();
    fs::write(fixture.state.join("fail-volume-ls"), "").unwrap();
    let _ = fs::remove_file(fixture.state.join("args.log"));
    let ls_err = fixture
        .cli(&[
            "container",
            "dev",
            "up",
            "--detach",
            "--require-fresh-volumes",
            "--json",
        ])
        .expect_err("unreadable listing must refuse");
    let ls_msg = refusal_cause(&ls_err);
    assert!(ls_msg.contains("db-data"), "{ls_msg}");
    assert!(!fixture.state.join("up-compose").exists());
    assert!(!fs::read_to_string(fixture.state.join("args.log"))
        .unwrap_or_default()
        .contains("volume create"));
    assert_eq!(fixture.leases(), Vec::new(), "reservation must be returned");
}

fn refusal_cause(err: &RunnerError) -> String {
    err.json_error_value()
        .and_then(|v| v["cause"].as_str().map(str::to_owned))
        .unwrap_or_else(|| err.to_string())
}

#[test]
fn require_fresh_volumes_refuses_borrowed_persistent_volume_returning_lease() {
    let fixture = LeaseFixture::managed("");
    write_executable(
        &fixture.bin.join("docker"),
        &FAKE_DOCKER_WITH_VOLUMES
            .replace("@STATE@", &fixture.state.display().to_string())
            .replace("@BARGE@", &fixture.barge.display().to_string())
            .replace("@REPO@", &fixture.repo.display().to_string()),
    );
    fs::write(
        fixture.repo.join("effigy.toml"),
        r#"[containers]
default = "peer"

[containers.owner]
primary_service = "db"
project_name = "barge-owner"
working_dir = "/workspace"

[containers.owner.services]
db = { catalog = "postgres" }

[containers.peer]
primary_service = "db"
project_name = "barge-fixture"
working_dir = "/workspace"
data_from = "owner"

[containers.peer.services]
db = { catalog = "postgres" }
"#,
    )
    .expect("manifest with borrowed data_from");
    let err = fixture
        .cli(&[
            "container",
            "peer",
            "up",
            "--detach",
            "--require-fresh-volumes",
            "--json",
        ])
        .expect_err("borrowed persistent volume must refuse");
    let msg = refusal_cause(&err);
    assert!(
        msg.contains("-db-data") && msg.contains("borrowed"),
        "{msg}"
    );
    assert!(!fixture.state.join("up-compose").exists());
    assert_eq!(fixture.leases(), Vec::new(), "reservation must be returned");
}

#[test]
fn borrowing_environment_first_up_reports_borrowed_created_then_reused() {
    let fixture = LeaseFixture::managed("");
    let app_dir = fixture.repo.join("infra/dev/catalog/fixture-app");
    fs::create_dir_all(&app_dir).expect("catalog dir");
    fs::write(
        app_dir.join("service.toml"),
        "[service]\nname = \"fixture-app\"\n",
    )
    .expect("service.toml");
    fs::write(
        app_dir.join("compose.fragment.yml"),
        "services:\n  app:\n    image: example:one\n",
    )
    .expect("compose fragment");
    let db_dir = fixture.repo.join("infra/dev/catalog/fixture-db");
    fs::create_dir_all(&db_dir).expect("db catalog dir");
    fs::write(
        db_dir.join("service.toml"),
        "[service]\nname = \"fixture-db\"\n\n[capabilities]\nshared_service = true\n\n[volumes.data]\nmount = \"/var/lib/postgresql/data\"\nnamed = true\npersist = true\ndescription = \"Database storage\"\n",
    )
    .expect("db service.toml");
    fs::write(
        db_dir.join("compose.fragment.yml"),
        "services:\n  {{ service_name }}:\n    image: postgres:16\n    volumes:\n      - {{ project_name }}-{{ service_name }}-data:/var/lib/postgresql/data\n",
    )
    .expect("db compose fragment");
    write_executable(
        &fixture.bin.join("docker"),
        &FAKE_DOCKER_WITH_VOLUMES
            .replace("@STATE@", &fixture.state.display().to_string())
            .replace("@BARGE@", &fixture.barge.display().to_string())
            .replace("@REPO@", &fixture.repo.display().to_string()),
    );
    fs::write(
        fixture.repo.join("effigy.toml"),
        r#"[containers]
default = "peer"

[containers.owner]
primary_service = "app"
project_name = "barge-owner"
working_dir = "/workspace"

[containers.owner.host]
mounts = ["./:/workspace"]

[containers.owner.services]
app = { catalog = "fixture-app" }
db = { catalog = "fixture-db" }

[containers.peer]
primary_service = "app"
project_name = "barge-fixture"
working_dir = "/workspace"
data_from = "owner"

[containers.peer.host]
mounts = ["./:/workspace"]

[containers.peer.services]
app = { catalog = "fixture-app" }
db = { catalog = "fixture-db" }
"#,
    )
    .expect("manifest with borrowed data_from");

    // First up: handover creates the initially absent borrowed volume with a
    // verified nonce label; the report must carry `borrowed` + `created`.
    let first = json_report(
        fixture
            .cli(&["container", "peer", "up", "--detach", "--json"])
            .expect("first peer up"),
    );
    validate_payload(&first, UP_SCHEMA);
    let volumes = first["volumes"].as_array().expect("volumes array");
    assert_eq!(volumes.len(), 1, "{volumes:?}");
    assert_eq!(volumes[0]["service"], "db");
    assert_eq!(volumes[0]["ownership"], "borrowed");
    assert_eq!(volumes[0]["disposition"], "created");
    let borrowed_name = volumes[0]["name"].as_str().unwrap().to_owned();

    // Down keeps volumes; second up must report `borrowed` + `reused`.
    fixture.down();
    let second = json_report(
        fixture
            .cli(&["container", "peer", "up", "--detach", "--json"])
            .expect("second peer up"),
    );
    validate_payload(&second, UP_SCHEMA);
    assert_eq!(
        second["volumes"],
        serde_json::json!([
            {
                "name": borrowed_name,
                "service": "db",
                "ownership": "borrowed",
                "disposition": "reused",
            }
        ])
    );
    fixture.down();
}

#[test]
fn require_fresh_volumes_refusal_at_gated_admission_returns_acquired_lease() {
    for mode in ["existing", "unreadable"] {
        let fixture = LeaseFixture::managed("");
        install_volume_fixture(
            &fixture,
            &[(
                "app",
                "services:\n  app:\n    image: example:one\n    volumes:\n      - db-data:/var/lib/postgresql/data\nvolumes:\n  db-data: {}\n",
            )],
        );
        // Call #1 to `volume ls --quiet` runs during pre-handover and passes.
        // Call #2 runs inside gated admission AFTER `reserve_up_lease`.
        fs::write(fixture.state.join("record-leases-on-ls-2"), "").unwrap();
        if mode == "existing" {
            fs::write(fixture.state.join("create-db-on-ls-2"), "").unwrap();
        } else {
            fs::write(fixture.state.join("fail-volume-ls-2"), "").unwrap();
        }

        let err = fixture
            .cli(&[
                "container",
                "dev",
                "up",
                "--detach",
                "--require-fresh-volumes",
                "--json",
            ])
            .expect_err("gated admission must refuse");
        let msg = refusal_cause(&err);
        assert!(msg.contains("db-data"), "{mode}: {msg}");
        let acquired = fs::read_to_string(fixture.state.join("leases-at-admission"))
            .expect("gated admission must have run after lease acquisition");
        assert!(
            !acquired.trim().is_empty(),
            "{mode}: expected an acquired Barge lease at gated admission"
        );
        assert_eq!(
            fixture.leases(),
            Vec::new(),
            "{mode}: acquired lease must be returned on refusal"
        );
        assert!(
            !fixture.state.join("up-compose").exists(),
            "{mode}: Compose must not run"
        );
        assert!(
            !fs::read_to_string(fixture.state.join("args.log"))
                .unwrap_or_default()
                .contains("volume create"),
            "{mode}: no volume may be created"
        );
    }
}
