use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use effigy_test_support::process::FixtureCommandExt;

use super::*;

/// The app one nested-effigy host process serves: it records its pid and, on
/// SIGTERM, takes three seconds to finish before it exits. That drain is longer
/// than the outer supervisor's escalation is comfortable with, so the stop has
/// to observe the whole closure rather than cut the workload short or call the
/// evidence inconsistent. The pid and the drain mark publish by rename, so a
/// waiter never sees an empty file in the window between creation and the
/// write reaching the filesystem (effigy#559: a loaded runner polled the
/// file's existence inside that window and read an empty pid). The QA
/// failure had no pid file; this hardening does not explain that failure.
const NESTED_EFFIGY_APP: &str = r#"
import os, signal, sys, time
pid_file, drained = sys.argv[1], sys.argv[2]
staged = pid_file + ".staged"
with open(staged, "w") as handle:
    handle.write(str(os.getpid()))
os.replace(staged, pid_file)
def stop(*_):
    time.sleep(3)
    with open(drained + ".staged", "w") as handle:
        handle.write("drained\n")
    os.replace(drained + ".staged", drained)
    sys.exit(0)
signal.signal(signal.SIGTERM, stop)
while True:
    time.sleep(1)
"#;

/// task567: every host-process log the fixture actually holds, wherever its
/// checkout materialized the runtime directory, with a bounded tail of each.
/// The plain (non-listener) supervisor writes to
/// `host-processes/<container>/<name>.log`, the managed (listener) one to
/// `host-processes/<container>/<profile>/<name>.log`; the timeout evidence
/// must name whichever exists instead of one assumed shape.
fn nested_host_process_log_evidence(fixture_root: &Path) -> String {
    let mut logs: Vec<PathBuf> = Vec::new();
    let mut stack = vec![fixture_root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        visited += 1;
        if visited > 20_000 || logs.len() > 16 {
            break;
        }
        let already_inside = dir
            .components()
            .any(|component| component.as_os_str() == "host-processes");
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                if already_inside
                    || name == "host-processes"
                    || name == ".effigy"
                    || name == "runtime"
                    || name == "home"
                    || name == "checkout"
                {
                    stack.push(path);
                }
            } else if already_inside
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(".log"))
            {
                logs.push(path);
            }
        }
    }
    if logs.is_empty() {
        return "<no host-process log exists anywhere under the fixture>".to_owned();
    }
    logs.sort();
    logs.iter()
        .map(|log| format!("{}={:?}", log.display(), bounded_tail(log, 4_000)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// task567 diagnostic: process-table rows whose command names the fixture, so
/// a supervisor or workload that is alive, zombie or gone says so itself.
fn nested_fixture_process_evidence(fixture_root: &Path) -> String {
    let Ok(output) = Command::new("ps")
        .args(["-axo", "pid=,ppid=,pgid=,stat=,command="])
        .output()
    else {
        return "<process table unreadable>".to_owned();
    };
    let root = fixture_root.display().to_string();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains(&root))
        .map(|line| line.trim().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

fn wait_for_nested_app_pid(
    pid_file: &Path,
    fixture_root: &Path,
    control: &Path,
    host_process_log: &Path,
    docker_log: &Path,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    while !pid_file.exists() {
        if Instant::now() >= deadline {
            let control_inventory = if control.is_dir() {
                let mut names: Vec<String> = fs::read_dir(control)
                    .expect("control directory")
                    .filter_map(|entry| entry.ok())
                    .map(|entry| {
                        let path = entry.path();
                        format!(
                            "{} ({} bytes)",
                            path.file_name().unwrap_or_default().to_string_lossy(),
                            entry.metadata().map(|meta| meta.len()).unwrap_or(0)
                        )
                    })
                    .collect();
                names.sort();
                names.join(", ")
            } else {
                "<absent>".to_owned()
            };
            panic!(
                "timed out waiting for the nested task's app ({}); host-process log={}\nsweep ledger={}\ncontrol directory: {control_inventory}\nbring-up adapter log={}\nhost-process logs found under the fixture:\n{}\nfixture-owned process rows:\n{}",
                pid_file.display(),
                bounded_tail(host_process_log, 8_000),
                bounded_tail(&fixture_root.join("sweep-ledger.json"), 4_000),
                bounded_tail(docker_log, 2_000),
                nested_host_process_log_evidence(fixture_root),
                nested_fixture_process_evidence(fixture_root),
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
}

/// Acow's API shape: the host process's `run` is a real nested `effigy` task,
/// so the stop crosses two custody layers - the outer supervisor's group and
/// the nested run's own workload group. The stop reports closure verified,
/// never "the evidence contradicts itself", and the workload drains rather
/// than being cut short by the requester's own window (effigy#357, #370).
#[test]
fn nested_effigy_host_process_stops_with_closure_verified() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);

    let checkout = fixture.path().join("checkout");
    init_fixture_checkout(
        &checkout,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Nested Effigy Fixture",
        "nested-effigy@example.invalid",
    );

    let control = fixture.path().join("nested-effigy-control");
    fs::create_dir(&control).expect("nested effigy control directory");
    let app = control.join("app.py");
    fs::write(&app, NESTED_EFFIGY_APP).expect("write the fixture app");
    let pid_file = control.join("app-pid");
    let drained = control.join("drained");
    let profile = "fixture";
    let task = "fixture:api";
    let task_run = format!(
        "exec python3 {} {} {}",
        toml_quote(&app.display().to_string()),
        toml_quote(&pid_file.display().to_string()),
        toml_quote(&drained.display().to_string())
    );
    // The Acow shape: the process Effigy supervises is Effigy itself.
    let host_run = format!("exec '{}' {task}", EFFIGY);
    let host_process = format!(
        "[[containers.web.host_processes]]\nname = \"api\"\nrun = {}\nrestart = \"never\"\nshutdown_grace_secs = 6\n\n",
        toml_quote(&host_run)
    );
    let task_declaration = format!(
        "[tasks.{}]\ndurable = true\nrun = {}\n",
        toml_quote(task),
        toml_quote(&task_run)
    );
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n{host_process}{task_declaration}",
        profile = toml_quote(profile),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write the nested effigy config");
    crate::compose_migration::migrate_declared(&checkout);

    let cleanup = ManagedContainerCleanup::new(
        vec![checkout.clone()],
        home,
        private_gateway,
        &foreign_ca,
        &effects,
        docker_log.clone(),
    );
    // This environment's only host process declares no listener, so the
    // runtime directory is the plain `host-processes/<container>` shape the
    // supervisor writes for it (effigy#567: the timeout evidence used to read
    // the managed `<container>/<profile>` shape and reported a log that could
    // never exist).
    let log_path = checkout
        .join(".effigy/runtime/host-processes/web")
        .join("api.log");

    // The fixture supplies its own environment, so unknown runner values
    // cannot collide with the synthetic workload's argv.
    let mut isolated = container_command(&checkout, &cleanup);
    let fixture_env: Vec<_> = isolated
        .get_envs()
        .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value.to_owned())))
        .collect();
    let up = isolated
        .env_clear()
        .envs(fixture_env)
        .env("TMPDIR", std::env::temp_dir())
        .env("TMP", std::env::temp_dir())
        .env("TEMP", std::env::temp_dir())
        .args(["up", "--detach"])
        .output_owned()
        .expect("run isolated container CLI");
    let fixture_root = fixture.path().to_path_buf();
    let up_text = format!(
        "{}{}",
        String::from_utf8_lossy(&up.stdout),
        String::from_utf8_lossy(&up.stderr)
    );
    assert!(
        up.status.success(),
        "`container web up --detach` failed: {up_text}\nlog={}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );
    wait_for_nested_app_pid(
        &pid_file,
        &fixture_root,
        &control,
        &log_path,
        &docker_log,
        Duration::from_secs(60),
    );
    let app_pid: i32 = fs::read_to_string(&pid_file)
        .expect("the app records its pid")
        .trim()
        .parse()
        .expect("the app pid is a number");

    let started = Instant::now();
    let down = run_container_cli(&checkout, &cleanup, &["down"]);
    let elapsed = started.elapsed();
    let down_text = format!(
        "{}{}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(
        down.status.success(),
        "`container web down` failed: {down_text}\nlog={}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );
    assert!(
        !down_text.contains("contradicts itself")
            && !down_text.contains("group closure unverified"),
        "a stop within its grace reports closure, not inconsistent evidence: {down_text}"
    );
    assert!(
        elapsed <= Duration::from_secs(11),
        "the stop settles within its grace plus five seconds: {elapsed:?}\n{down_text}"
    );
    assert!(
        drained.exists(),
        "the nested workload drained instead of being cut short: {down_text}\nlog={}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(app_pid), None).is_err(),
        "the nested task's app is gone after the stop"
    );
}

/// The nested proof's pid wait is its own negative control: when the nested
/// task's app never appears, the timeout must name the child and owner
/// evidence the milestone run lacked (effigy#554) — the host-process
/// supervisor's log, the sweep ledger's recorded generations, the control
/// directory and the bring-up adapter log — never a bare assumed cause.
#[test]
fn nested_app_pid_timeout_carries_child_owner_and_error_evidence() {
    let fixture = effigy_test_support::Fixture::new("g554-").expect("fixture root");
    let control = fixture.path().join("control");
    fs::create_dir(&control).expect("control directory");
    let app = control.join("app.py");
    fs::write(&app, "import os, signal\n").expect("fixture app");
    let pid_file = control.join("app-pid");
    let nested_log = fixture
        .path()
        .join("checkout/.effigy/runtime/host-processes/web/api.log");
    fs::create_dir_all(nested_log.parent().unwrap()).expect("nested log directory");
    fs::write(&nested_log, "nested supervisor evidence").expect("nested log");
    assert!(nested_host_process_log_evidence(fixture.path()).contains("nested supervisor evidence"));
    let log = fixture.path().join("api.log");
    let suffix = "[effigy host-process] started `api` (pid 50645)\n\
         [effigy host-process] `api` exited (code 1)\n";
    let padding = if suffix.len().is_multiple_of(2) {
        "x"
    } else {
        ""
    };
    let long_log = format!("{}{padding}{suffix}", "é".repeat(4_001));
    assert!(!long_log.is_char_boundary(long_log.len() - 8_000));
    fs::write(&log, long_log).expect("fixture host-process log");
    let ledger = fixture.path().join("sweep-ledger.json");
    fs::write(
        &ledger,
        r#"{"generations":[{"pid":50645,"boot":"fixture-boot"}]}"#,
    )
    .expect("fixture sweep ledger");
    let docker_log = fixture.path().join("docker-fixture.log");
    fs::write(&docker_log, "ps\ncompose up -d\n").expect("fixture adapter log");

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_nested_app_pid(
            &pid_file,
            fixture.path(),
            &control,
            &log,
            &docker_log,
            Duration::from_secs(1),
        );
    }));
    let Err(payload) = outcome else {
        panic!("a missing nested app must fail its pid wait");
    };
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
        .unwrap_or_default();
    assert!(
        message.contains("timed out waiting for the nested task's app"),
        "the timeout names its wait: {message}"
    );
    assert!(
        message.contains("`api` exited (code 1)"),
        "the timeout carries the host-process supervisor's own record: {message}"
    );
    assert!(
        message.contains("50645"),
        "the timeout carries the recorded child identity: {message}"
    );
    assert!(
        message.contains("app-pid") && message.contains("app.py"),
        "the timeout carries the control directory's state: {message}"
    );
    assert!(
        message.contains("compose up -d"),
        "the timeout carries the bring-up adapter log: {message}"
    );
}

/// A refused supervisor start must fail both activation modes and name its
/// cause. The gate reproduces a refusal deterministically; it does not claim
/// to identify the trigger behind the missing QA workload.
#[test]
fn plain_host_process_start_refusal_handles_both_activation_modes() {
    for detached in [true, false] {
        check_plain_host_process_start_refusal(detached);
    }
}

fn check_plain_host_process_start_refusal(detached: bool) {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);

    let checkout = fixture.path().join("checkout");
    init_fixture_checkout(
        &checkout,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Refusal Fixture",
        "refusal-fixture@example.invalid",
    );
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[[containers.web.host_processes]]\nname = \"api\"\nrun = \"exec sleep 1000\"\nrestart = \"never\"\n\n",
        profile = toml_quote("fixture"),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write the refusal manifest");
    crate::compose_migration::migrate_declared(&checkout);

    // The same identity work the fixture CLI performs before every run, so
    // the gate this test holds names the resource the supervisor child will
    // try to admit under.
    effigy_core::worktree_scope::prepare_checkout_token(&checkout).expect("fixture identity");
    let policy = effigy_containers::load_container_policy(&checkout, Some("web"))
        .expect("declared container policy");
    let checkout_id = effigy_containers::environment::EnvRef::for_policy(&policy)
        .expect("environment reference")
        .checkout;
    let resource =
        effigy_kernel::id::ResourceId::host_process(checkout_id, "web", "fixture", "api")
            .expect("host process resource");
    let context = effigy_kernel::ctx::OperationContext::new(
        effigy_kernel::ctx::Deadline::Open(effigy_kernel::ctx::OpenReason::DevServer),
        effigy_kernel::ctx::CancelToken::default(),
        effigy_kernel::ctx::Limits {
            capture_tail: 64 * 1024,
            log_rotate: 1 << 20,
            log_keep: 3,
            line_max: 64 * 1024,
            queue_bytes: 1 << 20,
            probe_concurrency: 1,
        },
        effigy_kernel::ctx::EffectClass::Mutate,
        effigy_kernel::ctx::Placement::Host,
    )
    .effects()
    .expect("mutate context");
    let root = effigy_kernel::root::StateRoot::checkout_effects(
        &context,
        &home,
        &effigy_kernel::location::CheckoutLocation {
            root: effigy_core::worktree_scope::checkout_root(&checkout),
        },
    )
    .expect("checkout state root");
    let _gate = effigy_kernel::gate::Gate::acquire(
        &context,
        &root,
        std::slice::from_ref(&resource),
        effigy_kernel::gate::Wait::FailFast,
    )
    .expect("hold the host process admission gate");

    let cleanup = ManagedContainerCleanup::new(
        vec![checkout.clone()],
        home,
        private_gateway,
        &foreign_ca,
        &effects,
        docker_log.clone(),
    );

    let args: &[&str] = if detached {
        &["up", "--detach"]
    } else {
        &["up"]
    };
    let up = run_container_cli(&checkout, &cleanup, args);
    let up_text = format!(
        "{}{}",
        String::from_utf8_lossy(&up.stdout),
        String::from_utf8_lossy(&up.stderr)
    );
    assert!(
        !up.status.success(),
        "a refused host-process start must fail the detached activation: {up_text}"
    );
    assert!(
        up_text.contains("host process `api`"),
        "the refusal names the host process: {up_text}"
    );
    assert!(
        up_text.contains("held"),
        "the refusal names the held admission gate as its cause: {up_text}"
    );
    if !detached {
        let log = fs::read_to_string(&docker_log).expect("docker fixture log");
        assert!(
            log.lines().any(|line| line.contains(" down")),
            "attached activation tears down compose: {log}"
        );
    }
}

/// A plain workload the kernel refuses before its first exec — a controlled
/// ambient value with no provenance whose bytes occur in the run string, so
/// the classifier marks it secret and the argv guard refuses it — must fail
/// its `up` with the redacted key-only refusal, and the same bring-up without
/// that value must start the workload for real (effigy#574). Before the
/// activation carried the refusal, the detached `up` reported success while
/// the workload settled failed; the synthetic value is unproven by policy, so
/// this control changes no classification and no guard (effigy#567 kept both).
#[test]
fn plain_host_workload_refused_before_exec_fails_up_then_a_clean_up_starts() {
    const CANARY: &str = "fixture-canary-token-7c41a9";
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), &effects, &foreign_ca, &mut gateway_cleanup);

    let checkout = fixture.path().join("checkout");
    init_fixture_checkout(
        &checkout,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Preflight Fixture",
        "preflight-fixture@example.invalid",
    );

    let control = fixture.path().join("preflight-control");
    fs::create_dir(&control).expect("preflight control directory");
    let pid_file = control.join("api-pid");
    // The workload records its own pid and then sleeps, so the passing phase
    // proves a genuine positive start. The canary's bytes sit in the run
    // string (a shell comment still reaches ps-visible argv), which is what
    // the refusal reproduces; the run string is identical in both phases and
    // only the ambient value changes.
    let run = format!(
        "printf '%s\\n' \"$$\" > {}; exec sleep 120 # {CANARY}",
        toml_quote(&pid_file.display().to_string())
    );
    let manifest = format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[[containers.web.host_processes]]\nname = \"api\"\nrun = {run}\nrestart = \"never\"\n\n",
        profile = toml_quote("fixture"),
        run = toml_quote(&run),
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write the preflight manifest");
    crate::compose_migration::migrate_declared(&checkout);

    let cleanup = ManagedContainerCleanup::new(
        vec![checkout.clone()],
        home,
        private_gateway,
        &foreign_ca,
        &effects,
        docker_log.clone(),
    );
    let log_path = checkout
        .join(".effigy/runtime/host-processes/web")
        .join("api.log");
    let host_log = || fs::read_to_string(&log_path).unwrap_or_default();

    // Failed before: the ambient value is unproven, its bytes occur in the
    // run string, and the bring-up must refuse instead of reporting success.
    let refused = run_container_cli_with_env(
        &checkout,
        &cleanup,
        &["up", "--detach"],
        &[("FIXTURE_AMBIENT_TOKEN", CANARY)],
    );
    let refused_text = format!(
        "{}{}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        !refused.status.success(),
        "a workload refused before its first exec must fail the bring-up: {refused_text}\nlog={}",
        host_log()
    );
    assert!(
        refused_text.contains("host process `api`"),
        "the refusal names the host process: {refused_text}"
    );
    assert!(
        refused_text
            .contains("secret in argv from classified environment key `FIXTURE_AMBIENT_TOKEN`"),
        "the refusal carries the kernel's key-only diagnostic: {refused_text}"
    );
    assert!(
        !refused_text.contains(CANARY),
        "the redacted refusal never names the synthetic value: {refused_text}"
    );
    assert!(
        !pid_file.exists(),
        "a refused workload never launched: {}",
        host_log()
    );

    // Passed after: the identical manifest without the colliding ambient
    // value starts the workload for real, and the exact owned stop settles
    // it again.
    let up = run_container_cli(&checkout, &cleanup, &["up", "--detach"]);
    let up_text = format!(
        "{}{}",
        String::from_utf8_lossy(&up.stdout),
        String::from_utf8_lossy(&up.stderr)
    );
    assert!(
        up.status.success(),
        "the clean bring-up must start its workload: {up_text}\nlog={}",
        host_log()
    );
    let fixture_root = fixture.path().to_path_buf();
    wait_for_nested_app_pid(
        &pid_file,
        &fixture_root,
        &control,
        &log_path,
        &docker_log,
        Duration::from_secs(60),
    );
    let app_pid: i32 = fs::read_to_string(&pid_file)
        .expect("the workload records its pid")
        .trim()
        .parse()
        .expect("the workload pid is a number");
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(app_pid), None).is_ok(),
        "the workload is genuinely running after the clean bring-up"
    );

    let down = run_container_cli(&checkout, &cleanup, &["down"]);
    let down_text = format!(
        "{}{}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(
        down.status.success(),
        "`container web down` failed: {down_text}\nlog={}",
        host_log()
    );
    assert!(
        !down_text.contains("contradicts itself")
            && !down_text.contains("group closure unverified"),
        "the owned stop reports verified closure: {down_text}"
    );
    assert!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(app_pid), None).is_err(),
        "the workload is gone after the owned stop: {down_text}"
    );
}

#[test]
fn independent_listeners_start_before_api_readiness() {
    independent_listener_barrier(false);
}

#[test]
fn independent_listeners_are_rolled_back_when_api_is_stopped() {
    independent_listener_barrier(true);
}

fn independent_listener_barrier(stop_api: bool) {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let release = fixture.path().join("release-api");
    let names = ["api", "dependent", "front", "admin"];
    let mut manifest = String::from(
        "[containers.web]\ndriver = \"colima\"\nprofile = \"fixture\"\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n",
    );
    for name in names {
        let mut run = String::from("printf '%s\\n' \"$$\" > \"$FIXTURE_PID_FILE\"; ");
        if name == "api" {
            run.push_str("while [ ! -f \"$FIXTURE_API_RELEASE\" ]; do sleep 0.05; done; ");
        }
        run.push_str(
            "exec \"$FIXTURE_BINARY\" --ignored --exact managed_listener_fixture_child --nocapture",
        );
        manifest.push_str(&format!(
            "\n[[containers.web.host_processes]]\nname = \"{name}\"\nrun = {}\nrestart = \"never\"\n{}\
             [containers.web.host_processes.env]\nFIXTURE_BINARY = {}\nFIXTURE_BODY = \"{name}\"\n\
             FIXTURE_PID_FILE = {}\nFIXTURE_API_RELEASE = {}\nFIXTURE_READINESS_DELAY_MS = \"0\"\n\
             FIXTURE_PREVIOUS_PORT_FILE = {}\nFIXTURE_RESTART_FILE = {}\nFIXTURE_PAUSED_FILE = {}\n\
             FIXTURE_CONTINUE_FILE = {}\nFIXTURE_READINESS_REFUSED_FILE = {}\n\
             [containers.web.host_processes.listener]\nbind = \"127.0.0.1:0\"\n\
             [containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 20\n\
             [containers.web.host_processes.listener.route]\ndomain = \"{name}.barrier.host.test\"\ntls = false\n",
            toml_quote(&run),
            if name == "dependent" { "depends_on = [\"api\"]\n" } else { "" },
            toml_quote(&std::env::current_exe().unwrap().display().to_string()),
            toml_quote(&fixture.path().join(format!("{name}.pid")).display().to_string()),
            toml_quote(&release.display().to_string()),
            toml_quote(&fixture.path().join("unused-previous-port").display().to_string()),
            toml_quote(&fixture.path().join("unused-restart").display().to_string()),
            toml_quote(&fixture.path().join("unused-paused").display().to_string()),
            toml_quote(&fixture.path().join("unused-continue").display().to_string()),
            toml_quote(&fixture.path().join(format!("{name}-refused")).display().to_string()),
        ));
    }
    let (mut cleanup, checkout, api_state) = hung_listener_scaffold(
        &fixture,
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        &manifest,
    );
    let mut up = spawn_container_cli(&checkout, &cleanup, &["up", "--detach", "--json"]);
    let up_pid = up.id();
    let route_published = |name: &str| {
        RouteTable::load(&cleanup.private_gateway)
            .unwrap()
            .lookup(&format!("{name}.barrier.host.test"))
            .is_some()
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let pid_file = |name: &str| fixture.path().join(format!("{name}.pid"));
    loop {
        if pid_file("api").exists() && route_published("front") && route_published("admin") {
            break;
        }
        assert!(
            up.try_wait().unwrap().is_none(),
            "bring-up exited with the API barrier closed"
        );
        assert!(
            Instant::now() < deadline,
            "front and admin must publish before API readiness; api={:?}, front={}, admin={}",
            host_lifecycle::read(&api_state),
            route_published("front"),
            route_published("admin")
        );
        thread::sleep(Duration::from_millis(50));
    }
    let api = read_json_file(&api_state);
    assert_eq!(api["status"], "starting");
    assert!(!route_published("api"));
    assert!(!pid_file("dependent").exists());
    assert!(!route_published("dependent"));
    assert!(
        up.try_wait().unwrap().is_none(),
        "whole stack still waits for API"
    );

    if stop_api {
        // Stop just the API's recorded run. The failed activation itself must
        // roll back the independent listeners before container down runs.
        let api_run = api["run"].as_str().expect("API supervisor run");
        assert_success(
            fixture_environment_command(&checkout, &cleanup)
                .args(["run", "stop", api_run])
                .output_owned()
                .unwrap(),
        );
        let failed = up.wait_with_output().unwrap();
        assert!(!failed.status.success(), "a cancelled bring-up must fail");
        let output = format!(
            "{}{}",
            String::from_utf8_lossy(&failed.stdout),
            String::from_utf8_lossy(&failed.stderr),
        );
        assert!(output.contains("was stopped before readiness"), "{output}");
        assert!(!pid_file("dependent").exists());
    } else {
        fs::write(&release, b"ready\n").unwrap();
        assert_success(up.wait_with_output().unwrap());
        assert!(pid_file("dependent").exists());
        for name in names {
            assert!(
                route_published(name),
                "{name} must publish before whole-stack success"
            );
        }
        assert_success(run_container_cli(&checkout, &cleanup, &["down", "--json"]));
    }

    let mut pids = Vec::new();
    for name in names {
        assert!(!route_published(name), "{name} left a route after teardown");
        if stop_api && name == "dependent" {
            continue;
        }
        let pid = fs::read_to_string(pid_file(name))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !effigy_process::process_is_running(pid),
            "{name} left child {pid} running"
        );
        pids.push((name, pid));
    }
    if stop_api {
        assert_success(run_container_cli(&checkout, &cleanup, &["down", "--json"]));
    }
    cleanup.checkouts.clear();
    stop_private_gateway(
        &mut gateway_cleanup,
        &effects,
        &foreign_ca,
        &cleanup.private_gateway,
        "listener barrier",
    );
    assert!(!effects.log.exists() || fs::read(&effects.log).unwrap().is_empty());
    println!("listener barrier cleanup: up={up_pid}, children={pids:?}");
}

/// A hung child - alive, port never opens - must not hold a bring-up: `down`
/// from a second shell stops the run and ends the wait instead of blocking on
/// the environment for its whole gate wait (effigy#370). This is the shape a
/// consumer's API takes when it waits on a database that never comes up.
#[test]
fn hung_listener_does_not_block_down_from_another_shell() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (cleanup, checkout, state_path) = hung_listener_scaffold(
        &fixture,
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        &hung_listener_manifest("hung.host.test"),
    );

    let state_now = || host_lifecycle::read(&state_path);
    let mut up = spawn_container_cli(&checkout, &cleanup, &["up", "--detach"]);
    let deadline = Instant::now() + Duration::from_secs(90);
    while state_now().is_none_or(|state| state["status"] != "starting") {
        assert!(
            Instant::now() < deadline,
            "the hung listener never published its starting generation: {:?}",
            state_now()
        );
        thread::sleep(Duration::from_millis(50));
    }

    let started = Instant::now();
    let down = run_container_cli(&checkout, &cleanup, &["down"]);
    let elapsed = started.elapsed();
    let down_text = format!(
        "{}{}",
        String::from_utf8_lossy(&down.stdout),
        String::from_utf8_lossy(&down.stderr)
    );
    assert!(
        down.status.success(),
        "`container web down` failed against a hung start: {down_text}"
    );
    assert!(
        elapsed < Duration::from_secs(60),
        "`down` waits out the environment instead of stopping the start: {elapsed:?}\n{down_text}"
    );
    assert!(
        !down_text.contains("holds its gate") && !down_text.contains("busy"),
        "the stop is taken, not refused as busy: {down_text}"
    );
    assert_eq!(
        read_json_file(&state_path)["status"],
        "stopped",
        "the waiting start settles its listener state"
    );
    // The waiting `up` saw the stop and returned instead of waiting forever.
    let status = up.wait().expect("the waiting `up` returns");
    assert!(
        !status.success(),
        "a bring-up stopped before readiness does not report success"
    );
}

/// A restart holds `Gate(Env)` for its replace step only, so its readiness wait
/// is as preemptible as `up`'s: a restart of a listener that never opens its
/// port still lets `down` from another shell settle the environment instead of
/// waiting out the restart's gate budget.
#[test]
fn hung_restart_does_not_block_down_from_another_shell() {
    let fixture = managed_host_fixture();
    let effects = HostEffectSentinels::new(fixture.path());
    let foreign_ca = fixture.path().join("foreign-ca");
    private_directory(&foreign_ca);
    let mut gateway_cleanup = GatewayCleanup::new(&effects, &foreign_ca);
    let (cleanup, checkout, state_path) = hung_listener_scaffold(
        &fixture,
        &effects,
        &foreign_ca,
        &mut gateway_cleanup,
        &hung_listener_base_manifest(),
    );

    // The environment comes up first, so the restart has a record to hold.
    let up = run_container_cli(&checkout, &cleanup, &["up", "--detach"]);
    assert!(
        up.status.success(),
        "`container web up --detach` failed: {}{}",
        String::from_utf8_lossy(&up.stdout),
        String::from_utf8_lossy(&up.stderr)
    );

    // The same environment now declares a listener that never opens its port;
    // `restart` replaces only that process.
    fs::write(
        checkout.join("effigy.toml"),
        hung_listener_manifest("hung-restart.host.test"),
    )
    .expect("declare the hung listener before the restart");
    // The rewritten manifest declares the retired `compose_file` again; the
    // checkout keeps the migration's project catalog fragments, as a migrated
    // consumer's does.
    crate::compose_migration::migrate_declared(&checkout);
    let state_now = || host_lifecycle::read(&state_path);
    let mut restart = spawn_container_cli(&checkout, &cleanup, &["restart", "api"]);
    let deadline = Instant::now() + Duration::from_secs(90);
    while state_now().is_none_or(|state| state["status"] != "starting") {
        assert!(
            Instant::now() < deadline,
            "the restarted listener never published its starting generation: {:?}",
            state_now()
        );
        thread::sleep(Duration::from_millis(50));
    }

    // `down` from this shell must be taken while the restart waits, not held
    // behind the restart's gate.
    let started = Instant::now();
    let mut down = spawn_container_cli(&checkout, &cleanup, &["down"]);
    let status = loop {
        if let Some(status) = down.try_wait().expect("poll the owned down") {
            break status;
        }
        if started.elapsed() > Duration::from_secs(60) {
            let _ = down.kill();
            panic!(
                "`container web down` waited on the restart's gate instead of stopping it: {:?}",
                started.elapsed()
            );
        }
        thread::sleep(Duration::from_millis(50));
    };
    let mut down_text = String::new();
    if let Some(mut stdout) = down.stdout.take() {
        let _ = stdout.read_to_string(&mut down_text);
    }
    if let Some(mut stderr) = down.stderr.take() {
        let _ = stderr.read_to_string(&mut down_text);
    }
    assert!(
        status.success(),
        "`container web down` failed against a hung restart: {down_text}"
    );
    assert!(
        !down_text.contains("holds its gate") && !down_text.contains("busy"),
        "the stop is taken, not refused as busy: {down_text}"
    );
    assert_eq!(
        read_json_file(&state_path)["status"],
        "stopped",
        "the waiting restart settles its listener state"
    );
    // The restart saw the stop and returned instead of waiting for readiness.
    let status = restart.wait().expect("the waiting restart returns");
    assert!(
        !status.success(),
        "a restart stopped before readiness does not report success"
    );
}

/// The environment part of a hung-listener fixture, with no host process yet.
fn hung_listener_base_manifest() -> String {
    let profile = "fixture";
    format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n",
        profile = toml_quote(profile),
    )
}

/// One host process named `api` that is a listener and never opens its port.
fn hung_listener_manifest(domain: &str) -> String {
    let profile = "fixture";
    let hung_run = "exec python3 -c 'import time\ntime.sleep(120)'";
    let listener = format!(
        "[containers.web.host_processes.listener]\nbind = \"127.0.0.1:0\"\n\n[containers.web.host_processes.listener.readiness]\npath = \"/health\"\nstatus = 200\ntimeout_secs = 60\n\n[containers.web.host_processes.listener.route]\ndomain = {}\ntls = false\n",
        toml_quote(domain)
    );
    format!(
        "[containers]\ndefault = \"web\"\n\n[containers.web]\ndriver = \"colima\"\nprofile = {profile}\ncompose_file = \"compose.yml\"\nprimary_service = \"app\"\nworking_dir = \"/workspace\"\n\n[[containers.web.host_processes]]\nname = \"api\"\nrun = {hung_run}\nrestart = \"never\"\n\n{listener}",
        profile = toml_quote(profile),
        hung_run = toml_quote(hung_run),
    )
}

/// The shared scaffold for the hung-listener proofs: the fake backend, a
/// disposable private gateway and one git checkout whose manifest is
/// `manifest`. Returns the owned cleanup, the checkout and `api`'s listener
/// state file.
fn hung_listener_scaffold(
    fixture: &effigy_test_support::Fixture,
    effects: &HostEffectSentinels,
    foreign_ca: &Path,
    gateway_cleanup: &mut GatewayCleanup<'_>,
    manifest: &str,
) -> (ManagedContainerCleanup, PathBuf, PathBuf) {
    let docker_dir = std::env::split_paths(&effects.env_path)
        .next()
        .expect("sentinel PATH directory");
    let docker_log = fixture.path().join("docker-fixture.log");
    write_fake_docker(&docker_dir.join("docker"));

    let home = fixture.path().join("home");
    private_directory(&home);
    let (private_gateway, _https_address) =
        start_managed_listener_gateway(fixture.path(), effects, foreign_ca, gateway_cleanup);

    let checkout = fixture.path().join("checkout");
    init_fixture_checkout(
        &checkout,
        "web",
        Some("services:\n  app:\n    image: fixture\n"),
        "Hung Listener Fixture",
        "hung-listener@example.invalid",
    );
    fs::write(checkout.join("effigy.toml"), manifest).expect("write the hung listener config");
    crate::compose_migration::migrate_declared(&checkout);

    let cleanup = ManagedContainerCleanup::new(
        vec![checkout.clone()],
        home,
        private_gateway,
        foreign_ca,
        effects,
        docker_log,
    );
    let state_path = host_lifecycle::path(&checkout, "web", "fixture", "api");
    (cleanup, checkout, state_path)
}
