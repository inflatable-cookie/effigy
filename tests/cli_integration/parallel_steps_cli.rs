//! The `parallel` run step through the real binary: what overlaps, how many at
//! once, how output and failures are reported, who is admitted, and that no
//! member outlives its run.

#![cfg(unix)]

use effigy_test_support::process::{FixtureCommandExt, OwnedChild};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

/// `$1` joins the running set, waits until a second member is running unless
/// an overlap was already seen, then leaves. Serial execution exits 9.
const OVERLAP: &str = r#"
echo "+$1" >> events
touch "running/$1"
tries=0
while [ "$(ls running | wc -l)" -lt 2 ] && [ ! -e overlapped ]; do
  tries=$((tries + 1)); [ "$tries" -ge 600 ] && exit 9; sleep 0.05
done
touch overlapped
sleep 0.5
rm "running/$1"
echo "-$1" >> events
"#;

const STEP: &str = r#"
echo "+$1" >> events
sleep 0.2
echo "-$1" >> events
"#;

/// Starts a descendant of its own, records both pids and waits for it.
const LINGER: &str = r#"
sleep 120 &
echo "$$ $!" > "$1.tmp" && mv "$1.tmp" "$1.pids"
wait
"#;

struct Fixture {
    _home: effigy_test_support::Fixture,
    home: PathBuf,
    _repo: effigy_test_support::Fixture,
    repo: PathBuf,
}

impl Fixture {
    fn new(manifest: &str) -> Self {
        let home = effigy_test_support::Fixture::short_home("par-").expect("home");
        let repo = effigy_test_support::Fixture::workspace("effigy-parallel-").expect("repo");
        fs::write(repo.path().join("effigy.toml"), manifest).expect("manifest");
        fs::write(repo.path().join("overlap.sh"), OVERLAP).expect("overlap script");
        fs::write(repo.path().join("step.sh"), STEP).expect("step script");
        fs::write(repo.path().join("linger.sh"), LINGER).expect("linger script");
        fs::create_dir(repo.path().join("running")).expect("running dir");
        Self {
            home: home.path().to_path_buf(),
            _home: home,
            repo: repo.path().to_path_buf(),
            _repo: repo,
        }
    }

    fn effigy(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_effigy"));
        command
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("NO_COLOR", "1")
            .env_remove("EFFIGY_TASK_CONCURRENCY")
            .env_remove("EFFIGY_ADMISSION_HOOK")
            .env_remove("EFFIGY_ADMISSION_HOOK_TIMEOUT_MS")
            .env_remove("EFFIGY_ADMITTED")
            .env_remove("EFFIGY_LOCK_WAIT_MS")
            .env_remove("EFFIGY_MANAGED_RUN_TOKEN")
            .env_remove("EFFIGY_CUSTODY_NONCE")
            .env_remove("EFFIGY_RUN_DEADLINE_MS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.effigy(args)
            .output_owned()
            .expect("effigy runs and its helpers exit")
    }

    /// The event log as `+name` and `-name` entries.
    fn events(&self) -> Vec<String> {
        fs::read_to_string(self.repo.join("events"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn most_in_flight(&self) -> usize {
        let (mut now, mut most) = (0_usize, 0);
        for event in self.events() {
            if event.starts_with('+') {
                now += 1;
                most = most.max(now);
            } else {
                now = now.saturating_sub(1);
            }
        }
        most
    }

    fn exists(&self, name: &str) -> bool {
        self.repo.join(name).exists()
    }

    fn pids(&self, name: &str) -> Vec<i32> {
        fs::read_to_string(self.repo.join(format!("{name}.pids")))
            .expect("recorded pids")
            .split_whitespace()
            .map(|pid| pid.parse().expect("pid"))
            .collect()
    }
}

fn text(output: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_exit(child: &mut OwnedChild) -> ExitStatus {
    let mut status = None;
    wait_until("effigy to exit", || {
        status = child.try_wait().expect("try_wait");
        status.is_some()
    });
    status.expect("exit status")
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the recorded pid still exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn assert_all_gone(fixture: &Fixture, names: &[&str]) {
    for name in names {
        for pid in fixture.pids(name) {
            wait_until(&format!("member {name} pid {pid} to be gone"), || {
                !alive(pid)
            });
        }
    }
}

const SEQUENTIAL: &str = r#"
[tasks.qa]
run = ["sh step.sh a", "sh step.sh b", "sh step.sh c"]
"#;

#[test]
fn a_sequence_without_a_parallel_step_stays_strictly_sequential() {
    let fixture = Fixture::new(SEQUENTIAL);
    // The host bound opts nothing in: it only lowers a declared bound.
    let output = fixture
        .effigy(&["qa"])
        .env("EFFIGY_TASK_CONCURRENCY", "8")
        .output_owned()
        .expect("run");
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(fixture.events(), ["+a", "-a", "+b", "-b", "+c", "-c"]);
}

const BOUNDED: &str = r#"
[tasks.qa]
run = [{ parallel = [
  "sh overlap.sh a",
  { task = "member:b" },
  { run = "sh overlap.sh c", id = "third" },
  "task:member:d d",
], concurrency = 2 }]

[tasks."member:b"]
run = "sh overlap.sh b"

[tasks."member:d"]
run = "sh overlap.sh {args}"
"#;

#[test]
fn members_overlap_and_never_exceed_the_declared_bound() {
    let fixture = Fixture::new(BOUNDED);
    let output = fixture.run(&["qa"]);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(fixture.events().len(), 8, "{:?}", fixture.events());
    assert_eq!(fixture.most_in_flight(), 2, "{:?}", fixture.events());
    let stdout = String::from_utf8_lossy(&output.stdout);
    for heading in [
        "==> qa [1/4] sh overlap.sh a: passed in",
        "==> qa [2/4] member:b: passed in",
        "==> qa [3/4] third: passed in",
        "==> qa [4/4] member:d d: passed in",
        "==> qa parallel step passed: 4 passed, 0 failed, 0 cancelled, 0 not started",
    ] {
        assert!(stdout.contains(heading), "{heading}\n{}", text(&output));
    }
}

const CAPPED: &str = r#"
[tasks.qa]
run = [{ parallel = ["sh overlap.sh a", "sh overlap.sh b", "sh overlap.sh c", "sh overlap.sh d"], concurrency = 4 }]

[tasks.serial]
run = [{ parallel = ["sh step.sh a", "sh step.sh b", "sh step.sh c"], concurrency = 3 }]

[tasks.shares]
run = [{ parallel = ["echo share=$EFFIGY_TASK_CONCURRENCY", "echo share=$EFFIGY_TASK_CONCURRENCY"], concurrency = 2 }]
"#;

#[test]
fn the_host_bound_lowers_the_declared_bound_and_is_shared_with_members() {
    let fixture = Fixture::new(CAPPED);
    let with_bound = |bound: &str, task: &str| {
        fixture
            .effigy(&[task])
            .env("EFFIGY_TASK_CONCURRENCY", bound)
            .output_owned()
            .expect("run")
    };

    let output = with_bound("2", "qa");
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(fixture.most_in_flight(), 2, "{:?}", fixture.events());

    fs::remove_file(fixture.repo.join("events")).expect("reset events");
    let output = with_bound("1", "serial");
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(fixture.events(), ["+a", "-a", "+b", "-b", "+c", "-c"]);

    let output = with_bound("7", "shares");
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .matches("share=3\n")
            .count(),
        2,
        "two members split a host bound of seven: {}",
        text(&output)
    );

    fs::remove_file(fixture.repo.join("events")).expect("reset events");
    let output = with_bound("none", "serial");
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("EFFIGY_TASK_CONCURRENCY"),
        "{}",
        text(&output)
    );
    assert!(fixture.events().is_empty(), "nothing ran");
}

/// Both members print on both streams, taking turns through marker files so
/// their writes would interleave if either stream were relayed as it arrived.
const CHATTY: &str = r#"
[tasks.qa]
run = [{ parallel = [
  { id = "left", run = "for i in 1 2 3; do echo left-out-$i; echo left-err-$i >&2; touch left.$i; while [ ! -e right.$i ]; do sleep 0.02; done; done" },
  { id = "right", run = "for i in 1 2 3; do while [ ! -e left.$i ]; do sleep 0.02; done; echo right-out-$i; echo right-err-$i >&2; touch right.$i; done" },
], concurrency = 2 }]
"#;

#[test]
fn each_members_output_is_one_labelled_block() {
    let fixture = Fixture::new(CHATTY);
    let output = fixture.run(&["qa"]);
    assert!(output.status.success(), "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    for member in ["left", "right"] {
        let heading = stdout
            .lines()
            .position(|line| line.contains(&format!("] {member}: passed in ")))
            .unwrap_or_else(|| panic!("no heading for {member}: {}", text(&output)));
        let block = stdout.lines().skip(heading + 1).take(6).collect::<Vec<_>>();
        assert_eq!(block.len(), 6, "{}", text(&output));
        assert!(
            block
                .iter()
                .all(|line| line.starts_with(&format!("{member}-"))),
            "{member}'s block holds another member's line: {block:?}\n{}",
            text(&output)
        );
    }
}

const FAILING: &str = r#"
[tasks.qa]
run = [
  { parallel = [
    { id = "first", run = "echo first-broke; exit 3" },
    { id = "second", run = "echo second-fine; touch second.ran" },
    { id = "third", task = "broken" },
    { id = "fourth", run = "echo fourth-fine; touch fourth.ran" },
  ], concurrency = 2 },
  "touch after.ran",
]

[tasks.broken]
run = "echo third-broke >&2; exit 4"
"#;

#[test]
fn every_member_runs_and_each_failure_is_summarised_with_its_code_and_output() {
    let fixture = Fixture::new(FAILING);
    let output = fixture.run(&["qa"]);
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    assert!(fixture.exists("second.ran") && fixture.exists("fourth.ran"));
    assert!(
        !fixture.exists("after.ran"),
        "a failed group ends the sequence"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let summary = stdout
        .split_once("==> qa parallel step failed: 2 passed, 2 failed, 0 cancelled, 0 not started")
        .unwrap_or_else(|| panic!("no summary: {}", text(&output)))
        .1;
    for expected in [
        "==> qa [1/4] first: failed with exit code 3\nfirst-broke\n",
        "==> qa [3/4] third: failed with exit code 4\n",
        "third-broke",
    ] {
        assert!(summary.contains(expected), "{expected}\n{}", text(&output));
    }
    assert_eq!(
        stdout.matches("first-broke").count(),
        1,
        "a failure's output appears once: {}",
        text(&output)
    );
}

#[test]
fn machine_output_records_each_members_state_code_and_output() {
    let fixture = Fixture::new(FAILING);
    let output = fixture.run(&["--json", "qa"]);
    assert_eq!(output.status.code(), Some(3), "{}", text(&output));
    let envelope: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{}", text(&output)));
    let step = find_step(&envelope).unwrap_or_else(|| panic!("no group step: {envelope:#}"));
    assert_eq!(step["exit_code"], 3, "{step:#}");
    let group = &step["parallel"];
    assert_eq!(group["effective_concurrency"], 2, "{group:#}");
    assert_eq!(group["fail_fast"], false, "{group:#}");
    let members = group["members"].as_array().expect("members");
    let facts = members
        .iter()
        .map(|member| {
            (
                member["member"].as_str().unwrap_or_default(),
                member["state"].as_str().unwrap_or_default(),
                member["exit_code"].as_i64(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        facts,
        [
            ("first", "failed", Some(3)),
            ("second", "passed", Some(0)),
            ("third", "failed", Some(4)),
            ("fourth", "passed", Some(0)),
        ]
    );
    assert_eq!(members[0]["stdout"], "first-broke\n");
    assert!(members[2]["stderr"]
        .as_str()
        .is_some_and(|stderr| stderr.contains("third-broke")));
}

/// The first object carrying a `parallel` record, wherever the envelope puts it.
fn find_step(value: &serde_json::Value) -> Option<&serde_json::Value> {
    match value {
        serde_json::Value::Object(object) => {
            if object
                .get("parallel")
                .is_some_and(|group| group.is_object())
            {
                return Some(value);
            }
            object.values().find_map(find_step)
        }
        serde_json::Value::Array(values) => values.iter().find_map(find_step),
        _ => None,
    }
}

const FAIL_FAST: &str = r#"
[tasks.qa]
run = [{ parallel = [
  { id = "breaks", run = "while [ ! -e shell.pids ] || [ ! -e nested.pids ]; do sleep 0.02; done; echo breaking; exit 5" },
  { id = "shell", run = "sh linger.sh shell" },
  { id = "nested", task = "lingers" },
  { id = "queued", run = "touch queued.ran" },
], concurrency = 3, fail_fast = true }]

[tasks.lingers]
run = "sh linger.sh nested"
"#;

#[test]
fn fail_fast_stops_the_other_members_and_leaves_no_process_behind() {
    let fixture = Fixture::new(FAIL_FAST);
    let mut child = fixture.effigy(&["qa"]).spawn_owned().expect("spawn");
    let status = wait_exit(&mut child);
    let output = child.wait_with_output().expect("output");
    assert_eq!(status.code(), Some(5), "{}", text(&output));
    assert!(!fixture.exists("queued.ran"), "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "==> qa parallel step failed: 0 passed, 1 failed, 2 cancelled, 1 not started",
        "==> qa [1/4] breaks: failed with exit code 5\nbreaking\n",
        "==> qa [2/4] shell: cancelled",
        "==> qa [3/4] nested: cancelled",
        "==> qa [4/4] queued: not started",
    ] {
        assert!(stdout.contains(expected), "{expected}\n{}", text(&output));
    }
    assert_all_gone(&fixture, &["shell", "nested"]);
}

const LINGERING: &str = r#"
[tasks.qa]
run = [
  { parallel = [
    { id = "shell", run = "sh linger.sh shell" },
    { id = "nested", task = "lingers" },
    { id = "queued", run = "touch queued.ran" },
  ], concurrency = 2 },
  "touch after.ran",
]

[tasks.lingers]
run = "sh linger.sh nested"
"#;

#[test]
fn a_signal_stops_every_member_and_starts_no_more() {
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let fixture = Fixture::new(LINGERING);
        let mut child = fixture.effigy(&["qa"]).spawn_owned().expect("spawn");
        wait_until("both members to start", || {
            fixture.exists("shell.pids") && fixture.exists("nested.pids")
        });
        // SAFETY: signals the Effigy process this test started.
        assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        let status = wait_exit(&mut child);
        let output = child.wait_with_output().expect("output");
        assert_eq!(status.code(), Some(128 + signal), "{}", text(&output));
        assert!(!fixture.exists("queued.ran"), "{}", text(&output));
        assert!(!fixture.exists("after.ran"), "{}", text(&output));
        assert_all_gone(&fixture, &["shell", "nested"]);
    }
}

#[test]
fn a_run_stop_request_stops_every_member() {
    let fixture = Fixture::new(LINGERING);
    let mut child = fixture
        .effigy(&["--run-id", "par-stop", "qa"])
        .spawn_owned()
        .expect("spawn");
    wait_until("both members to start", || {
        fixture.exists("shell.pids") && fixture.exists("nested.pids")
    });
    let stop = fixture.run(&["run", "stop", "par-stop"]);
    let status = wait_exit(&mut child);
    let output = child.wait_with_output().expect("output");
    assert!(stop.status.success(), "{}", text(&stop));
    assert!(!status.success(), "{}", text(&output));
    assert!(!fixture.exists("queued.ran"), "{}", text(&output));
    assert!(!fixture.exists("after.ran"), "{}", text(&output));
    assert_all_gone(&fixture, &["shell", "nested"]);
}

#[test]
fn many_task_members_share_one_checkout_journal() {
    let members = (0..24)
        .map(|index| format!("{{ task = \"proof:{index}\" }}"))
        .collect::<Vec<_>>()
        .join(", ");
    let tasks = (0..24)
        .map(|index| format!("[tasks.\"proof:{index}\"]\nrun = \"touch ran.{index}\"\n"))
        .collect::<String>();
    let fixture = Fixture::new(&format!(
        "[tasks.qa]\nrun = [{{ parallel = [{members}], concurrency = 8 }}]\n{tasks}"
    ));
    let output = fixture.run(&["qa"]);
    assert!(output.status.success(), "{}", text(&output));
    for index in 0..24 {
        assert!(fixture.exists(&format!("ran.{index}")), "{}", text(&output));
    }
}

#[test]
fn a_killed_owner_leaves_no_member_behind() {
    let fixture = Fixture::new(LINGERING);
    let mut child = fixture.effigy(&["qa"]).spawn_owned().expect("spawn");
    wait_until("both members to start", || {
        fixture.exists("shell.pids") && fixture.exists("nested.pids")
    });
    child.kill().expect("kill the owner");
    wait_exit(&mut child);
    assert_all_gone(&fixture, &["shell", "nested"]);
}

#[test]
fn a_group_time_limit_ends_its_members_with_the_timeout_code() {
    let fixture = Fixture::new(
        r#"
[tasks.qa]
run = [{ parallel = ["sh linger.sh slow"], concurrency = 1, timeout_ms = 2000 }]
"#,
    );
    let output = fixture.run(&["qa"]);
    assert_eq!(output.status.code(), Some(124), "{}", text(&output));
    assert_all_gone(&fixture, &["slow"]);
}

const ORDERED: &str = r#"
[tasks.qa]
run = [
  "sh step.sh setup",
  { parallel = [
    { run = "sh overlap.sh a; echo $SHARED $OWN > a.env", env = { OWN = "mine" } },
    "sh overlap.sh b; echo $SHARED ${OWN:-unset} > b.env",
  ], concurrency = 2, env = { SHARED = "group" } },
  "echo $SHARED ${OWN:-unset} > after.env",
  { task = "teardown" },
]

[tasks.teardown]
run = "sh step.sh teardown"
"#;

#[test]
fn steps_around_a_group_keep_their_order_and_member_environment_stays_its_own() {
    let fixture = Fixture::new(ORDERED);
    let output = fixture.run(&["qa"]);
    assert!(output.status.success(), "{}", text(&output));
    let events = fixture.events();
    assert_eq!(events.len(), 8, "{events:?}");
    assert_eq!(events[..2], ["+setup", "-setup"], "{events:?}");
    assert_eq!(events[6..], ["+teardown", "-teardown"], "{events:?}");
    assert_eq!(fixture.most_in_flight(), 2, "{events:?}");
    let read = |name: &str| fs::read_to_string(fixture.repo.join(name)).expect(name);
    assert_eq!(read("a.env"), "group mine\n");
    assert_eq!(read("b.env"), "group unset\n");
    assert_eq!(read("after.env"), "group unset\n");
}

const HEAVY: &str = r#"
[tasks.qa]
run = [
  "true",
  { parallel = [{ task = "proof:a" }, { task = "proof:b" }, { task = "wrapped" }], concurrency = 3 },
]

[tasks."proof:a"]
admission = "heavy"
run = "echo ran-a"

[tasks."proof:b"]
admission = "heavy"
run = "echo ran-b"

[tasks."proof:c"]
admission = "heavy"
run = "echo ran-c"

[tasks.wrapped]
run = [{ task = "proof:c" }]
"#;

#[test]
fn a_composed_task_with_heavy_members_is_admitted_once() {
    let fixture = Fixture::new(HEAVY);
    let hook = fixture.repo.join("hook.sh");
    fs::write(
        &hook,
        "echo \"$EFFIGY_ADMISSION_REQUEST\" >> hook.log\necho admit\nexec sleep 120\n",
    )
    .expect("hook");
    let output = fixture
        .effigy(&["qa"])
        .env("EFFIGY_ADMISSION_HOOK", "exec sh hook.sh")
        .output_owned()
        .expect("run");
    assert!(output.status.success(), "{}", text(&output));
    let requests = fs::read_to_string(fixture.repo.join("hook.log")).expect("hook log");
    assert_eq!(requests.lines().count(), 1, "{requests}");
    assert!(requests.contains("\"task\":\"qa\""), "{requests}");
    for proof in ["ran-a", "ran-b", "ran-c"] {
        assert!(
            String::from_utf8_lossy(&output.stdout).contains(proof),
            "{}",
            text(&output)
        );
    }
}

#[test]
fn a_plan_reports_the_groups_bound_members_and_admission_without_running() {
    let fixture = Fixture::new(HEAVY);
    let output = fixture
        .effigy(&["--json", "qa", "--plan"])
        .env("EFFIGY_TASK_CONCURRENCY", "2")
        .output_owned()
        .expect("plan");
    assert!(output.status.success(), "{}", text(&output));
    let envelope: serde_json::Value =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|_| panic!("{}", text(&output)));
    let plan = &envelope["result"];
    assert_eq!(plan["admission"], "heavy", "{plan:#}");
    assert_eq!(
        plan["parallel"][0],
        serde_json::json!({
            "index": 1,
            "step": "2",
            "concurrency": 3,
            "host_concurrency": 2,
            "effective_concurrency": 2,
            "fail_fast": false,
            "members": [
                {"index": 0, "member": "proof:a", "kind": "task", "target": "proof:a"},
                {"index": 1, "member": "proof:b", "kind": "task", "target": "proof:b"},
                {"index": 2, "member": "wrapped", "kind": "task", "target": "wrapped"},
            ],
        }),
        "{plan:#}"
    );

    let output = fixture.run(&["qa", "--plan"]);
    assert!(output.status.success(), "{}", text(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(
            "Parallel: step 2/2, 3 members, up to 3 at a time (declared 3), fail_fast false\n  proof:a: task proof:a\n"
        ),
        "{}",
        text(&output)
    );
    assert!(
        !fixture.exists(".effigy/state/kernel.db"),
        "a plan starts no run"
    );
}

#[test]
fn a_malformed_group_is_refused_before_any_step_runs() {
    let fixture = Fixture::new(
        r#"
[tasks.qa]
run = ["touch before.ran", { parallel = ["true"] }]
"#,
    );
    let output = fixture.run(&["qa"]);
    assert!(!output.status.success(), "{}", text(&output));
    assert!(
        text(&output).contains("needs `concurrency = <N>`"),
        "{}",
        text(&output)
    );
    assert!(!fixture.exists("before.ran"), "{}", text(&output));
}

#[test]
fn members_that_need_the_same_lock_are_refused_before_any_step_runs() {
    for (members, expected) in [
        (
            r#"{ task = "proof a" }, { task = "wrapped" }"#,
            "members 1 and 2 both run task `proof`",
        ),
        (
            r#"{ task = "locked:a" }, { task = "locked:b" }"#,
            "members 1 and 2 both take lock `db`",
        ),
    ] {
        let fixture = Fixture::new(&format!(
            r#"
[tasks.qa]
run = ["touch before.ran", {{ parallel = [{members}], concurrency = 2 }}]

[tasks.proof]
run = "true"

[tasks.wrapped]
run = [{{ task = "proof b" }}]

[tasks."locked:a"]
lock = "db"
run = "true"

[tasks."locked:b"]
lock = "db"
run = "true"
"#
        ));
        let output = fixture.run(&["qa"]);
        assert!(!output.status.success(), "{}", text(&output));
        assert!(text(&output).contains(expected), "{}", text(&output));
        assert!(!fixture.exists("before.ran"), "{}", text(&output));
    }
}
