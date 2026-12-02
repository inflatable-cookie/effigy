//! End managed exec groups using current label ownership and a full runtime ID.
//! Teardown must not require exec readiness, published ports, or an inspect
//! snapshot of a container that may already have disappeared.

use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

use super::colima_runtime::run_runtime_command_capture_for_policy_with_absolute_deadline;
use super::implementation::{owned_service_listing_args, ContainerExecError, OwnershipContext};
use crate::EffectiveContainerPolicy;

/// Teardown authority comes from current labels for every project container,
/// including stopped services. An empty listing is an already-gone stack.
pub fn verify_owned_stack_for_shutdown(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
) -> Result<(), ContainerExecError> {
    let ownership = OwnershipContext::resolve(repo_root, policy)?;
    let args = ["ps".to_owned(), "--all".to_owned(), "--no-trunc".to_owned(),
        "--filter".to_owned(), format!("label=com.docker.compose.project={}", policy.project_name),
        "--format".to_owned(),
        "{{.ID}}\t{{.Label \"com.docker.compose.project\"}}\t{{.Label \"com.docker.compose.project.working_dir\"}}\t{{.Label \"com.effigy.checkout\"}}\t{{.Label \"com.effigy.scope\"}}".to_owned(),
    ].into_iter().map(OsString::from).collect::<Vec<_>>();
    let output = run_runtime_command_capture_for_policy_with_absolute_deadline(
        repo_root,
        policy,
        &args,
        "list managed shutdown containers",
        Instant::now() + Duration::from_secs(15),
        Duration::from_secs(15),
    )?;
    ownership.verify_shutdown_listing(policy, &output.stdout)
}

pub fn end_owned_container_process_group(
    repo_root: &Path,
    policy: &EffectiveContainerPolicy,
    pgid: u32,
) -> Result<(), ContainerExecError> {
    if pgid <= 1 {
        return Err(ContainerExecError::Failure {
            command: "end managed exec group".to_owned(),
            code: None,
            stdout: String::new(),
            stderr: format!("invalid managed exec process group {pgid}"),
        });
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let ownership = OwnershipContext::resolve(repo_root, policy)?;
    let current_id = || -> Result<Option<String>, ContainerExecError> {
        let output = run_runtime_command_capture_for_policy_with_absolute_deadline(
            repo_root,
            policy,
            &owned_service_listing_args(policy, &policy.primary_service),
            "list managed exec container",
            deadline,
            Duration::from_secs(15),
        )?;
        if output.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        ownership
            .verify_listed_service(&policy.primary_service, &output.stdout)
            .map(Some)
    };
    let Some(id) = current_id()? else {
        // No running primary means its exec processes have already ended.
        return Ok(());
    };
    let args = [
        "exec".to_owned(),
        "--user".to_owned(),
        "0".to_owned(),
        id.clone(),
        "sh".to_owned(),
        "-lc".to_owned(),
        group_stop_command(pgid),
    ]
    .into_iter()
    .map(OsString::from)
    .collect::<Vec<_>>();
    match run_runtime_command_capture_for_policy_with_absolute_deadline(
        repo_root,
        policy,
        &args,
        "end managed exec group",
        deadline,
        Duration::from_secs(15),
    ) {
        Ok(_) => Ok(()),
        Err(error) => {
            // A concurrent down may remove the proven container between ps
            // and exec. Never redirect the old PGID into its replacement.
            if current_id()?.as_deref() != Some(id.as_str()) {
                Ok(())
            } else {
                Err(error)
            }
        }
    }
}

/// The stop script for managed exec group `@PGID@`, run inside the container.
///
/// Liveness comes from the process table, not `kill -0`. An exited member its
/// parent has not reaped is a zombie, and `kill -0` still succeeds on it. A
/// workspace entrypoint such as `sleep infinity` (PID 1) never reaps, so a
/// finished group looked alive forever and its release failed. A zombie holds
/// no resources and cannot be signalled, so only non-zombie members are live.
///
/// Exit 0 means the group is proven gone. Exit 1 means it survived or could
/// not be observed, and the caller keeps custody. The script checks liveness
/// before every signal, so a group already gone is never signalled, and an
/// unobservable one is never signalled blind.
///
/// Each signal tries the group with `--` (bash), then without it: dash and
/// busybox read `--` after `-SIG` as an illegal pid, which would otherwise
/// fall through to the leader alone and leave the group running.
const GROUP_STOP_SCRIPT: &str = r#"
observe() {
  if [ -r /proc/self/stat ]; then
    for d in /proc/[0-9]*; do
      s=$(cat "$d/stat" 2>/dev/null) || continue
      rest=${s##*)}
      set -- $rest
      [ "$3" = @PGID@ ] || continue
      case "$1" in Z|X) : ;; *) return 0 ;; esac
    done
    return 1
  fi
  out=$(ps -Ao pgid=,stat=) || return 2
  [ -n "$out" ] || return 2
  set -- $out
  while [ $# -ge 2 ]; do
    g=$1 st=$2
    shift 2
    if [ "$g" = @PGID@ ]; then
      case "$st" in Z*|X*) : ;; *) return 0 ;; esac
    fi
  done
  return 1
}
check() {
  observe
  case $? in
    0) return 0 ;;
    1) exit 0 ;;
    *) printf '%s\n' 'managed exec group @PGID@ could not be observed' >&2; exit 1 ;;
  esac
}
check
kill -TERM -- -@PGID@ 2>/dev/null || kill -TERM -@PGID@ 2>/dev/null || kill -TERM @PGID@ 2>/dev/null || true
i=0
while [ "$i" -lt 12 ]; do sleep 0.25; check; i=$((i+1)); done
kill -KILL -- -@PGID@ 2>/dev/null || kill -KILL -@PGID@ 2>/dev/null || kill -KILL @PGID@ 2>/dev/null || true
i=0
while [ "$i" -lt 12 ]; do sleep 0.25; check; i=$((i+1)); done
printf '%s\n' 'managed exec group @PGID@ survived termination' >&2
exit 1
"#;

fn group_stop_command(pgid: u32) -> String {
    GROUP_STOP_SCRIPT.replace("@PGID@", &pgid.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::group_stop_command;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    fn alive(pid: i32) -> bool {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
    }

    /// Whether `pid` is still a live, non-zombie process. An unreaped zombie
    /// has exited and holds nothing, but `kill -0` still succeeds on it, and
    /// its reaping is up to the parent (an init may reap it a moment later).
    fn live(pid: i32) -> bool {
        state(pid as u32).is_some_and(|stat| !stat.starts_with('Z') && !stat.starts_with('X'))
    }

    /// The recorded leader has exited and its group lives on: the stop must
    /// reach the group under every shell a container may run, not just bash.
    #[test]
    fn group_stop_ends_a_leaderless_group_under_dash_and_sh() {
        for shell in ["/bin/sh", "/bin/dash"] {
            if !std::path::Path::new(shell).exists() {
                continue;
            }
            let output = Command::new("/bin/sh")
                .args(["-c", "sleep 60 >/dev/null 2>&1 & echo $!; sleep 60 >/dev/null 2>&1 & echo $!; echo $$"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0)
                .output()
                .expect("start group");
            let pids: Vec<i32> = String::from_utf8_lossy(&output.stdout)
                .lines()
                .filter_map(|line| line.trim().parse().ok())
                .collect();
            let (members, leader) = (&pids[..2], pids[2] as u32);
            assert!(
                members.iter().all(|pid| alive(*pid)),
                "{shell}: group started"
            );
            let stop = Command::new(shell)
                .args(["-c", &group_stop_command(leader)])
                .output()
                .expect("run stop script");
            let deadline = Instant::now() + Duration::from_secs(5);
            while members.iter().any(|pid| live(*pid)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
            for pid in members {
                if live(*pid) {
                    let _ = nix::sys::signal::kill(
                        nix::unistd::Pid::from_raw(*pid),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
            }
            assert!(
                stop.status.success(),
                "{shell}: {}",
                String::from_utf8_lossy(&stop.stderr)
            );
            assert!(
                members.iter().all(|pid| !live(*pid)),
                "{shell}: the group survived its stop"
            );
        }
    }

    /// The host's process state for `pid`, read from the table. `kill -0` cannot
    /// tell a zombie from a live process, which is the behaviour under test.
    fn state(pid: u32) -> Option<String> {
        let output = Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps");
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }

    fn wait_for_zombie(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !state(pid).is_some_and(|stat| stat.starts_with('Z')) {
            assert!(Instant::now() < deadline, "pid {pid} never became a zombie");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A member that exits and is never reaped stays a zombie of this test
    /// process, the way a workspace entrypoint that does not reap leaves it.
    fn spawn_unreaped(pgid: i32, command: &[&str]) -> std::process::Child {
        Command::new(command[0])
            .args(&command[1..])
            .process_group(pgid)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn group member")
    }

    fn run_stop(pgid: u32) -> (std::process::Output, Duration) {
        let started = Instant::now();
        let output = Command::new("/bin/sh")
            .args(["-c", &group_stop_command(pgid)])
            .output()
            .expect("run stop script");
        (output, started.elapsed())
    }

    /// A finished group whose members are unreaped zombies is proven gone. The
    /// stop must return at once, not sign or wait out its retry budget. The
    /// `kill -0` check waited about six seconds and failed here, which kept
    /// the environment held.
    #[test]
    fn group_stop_treats_a_zombie_only_group_as_exited() {
        let mut leader = spawn_unreaped(0, &["/bin/sh", "-c", "exit 0"]);
        let pgid = leader.id();
        let mut member = spawn_unreaped(pgid as i32, &["/bin/sh", "-c", "exit 0"]);
        wait_for_zombie(pgid);
        wait_for_zombie(member.id());

        let (stop, elapsed) = run_stop(pgid);
        let _ = leader.wait();
        let _ = member.wait();

        assert!(
            stop.status.success(),
            "a zombie-only group is gone: {}",
            String::from_utf8_lossy(&stop.stderr)
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "a zombie-only group must not wait out the retry budget: {elapsed:?}"
        );
    }

    /// A finished leader does not end custody while a member is still live.
    /// The stop signals the live member and finishes once it is gone.
    #[test]
    fn group_stop_signals_a_live_member_of_a_finished_leader_group() {
        let mut leader = spawn_unreaped(0, &["/bin/sh", "-c", "exit 0"]);
        let pgid = leader.id();
        let mut member = spawn_unreaped(pgid as i32, &["sleep", "60"]);
        wait_for_zombie(pgid);

        let (stop, _) = run_stop(pgid);
        // Reap the member and the leader before any assertion, so a failure
        // leaves no fixture process behind.
        let deadline = Instant::now() + Duration::from_secs(5);
        let member_status = loop {
            if let Some(status) = member.try_wait().expect("member status") {
                break Some(status);
            }
            if Instant::now() >= deadline {
                let _ = member.kill();
                let _ = member.wait();
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let _ = leader.wait();

        assert!(
            stop.status.success(),
            "the group ended: {}",
            String::from_utf8_lossy(&stop.stderr)
        );
        let member_status = member_status.expect("the live member survived the stop");
        assert!(!member_status.success(), "the member was signalled");
    }

    /// Without an observer the stop cannot prove the group gone or live, so it
    /// retains custody and signals nothing. Only macOS has no `/proc`, and its
    /// `ps` is hidden here, so the observer is unavailable.
    #[cfg(target_os = "macos")]
    #[test]
    fn group_stop_without_an_observer_retains_custody_and_signals_nothing() {
        let mut member = spawn_unreaped(0, &["sleep", "60"]);
        let pgid = member.id();

        let stop = Command::new("/bin/sh")
            .args(["-c", &group_stop_command(pgid)])
            .env("PATH", "/nonexistent")
            .output()
            .expect("run stop script");
        let still_running = state(pgid).is_some_and(|stat| !stat.starts_with('Z'));
        let _ = member.kill();
        let _ = member.wait();

        assert!(!stop.status.success(), "an unobservable group is not gone");
        assert!(
            String::from_utf8_lossy(&stop.stderr).contains("could not be observed"),
            "{}",
            String::from_utf8_lossy(&stop.stderr)
        );
        assert!(still_running, "an unobservable group was signalled");
    }
}
