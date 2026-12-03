//! Lifecycle proofs through Effigy's adapter. A fake `colima` on PATH drives
//! Barge's lifecycle, and these tests check that Effigy's managed inputs and its
//! adoption rules reach it: a running managed profile is reused without a
//! restart, a no-change check touches nothing, and a recovery reports each phase.
//! Barge's own suite owns the lifecycle rules themselves.

use super::*;
use crate::policy::model::test_policy;

    const MANAGED_PROFILE_FAKE_COLIMA: &str = r#"#!/bin/sh
set -eu
root="$EFFIGY_MANAGED_PROFILE_FIXTURE"
printf '%s\n' "$*" >> "$root/colima-calls"
case "$1" in
  status)
    if [ -f "$root/runtime-empty" ]; then
      printf 'error retrieving current runtime: empty value\n' >&2
      exit 1
    elif [ -f "$root/status-unknown" ]; then
      printf 'status unavailable\n' >&2
      exit 1
    elif [ -f "$root/running" ]; then
      printf 'INFO[0000] colima is running\n'
    else
      printf 'time="now" level=fatal msg="colima [profile=effigy] is not running"\n'
      exit 1
    fi
    ;;
  list)
    if [ -f "$root/listed" ]; then
      if [ -f "$root/running" ]; then state=Running; else state=Stopped; fi
      if [ -f "$root/under-floor" ]; then memory=2147483648; disk=1073741824
      elif [ -f "$root/small" ]; then memory=8589934592; disk=1073741824
      else memory=34359738368; disk=322122547200; fi
      if [ -f "$root/release-profile" ]; then profile=effigy-release; else profile=effigy; fi
      printf '{"name":"%s","status":"%s","cpus":2,"memory":%s,"disk":%s}\n' "$profile" "$state" "$memory" "$disk"
    fi
    ;;
  start)
    printf '%s\n' "$PWD" "${TMPDIR-unset}" "${TMP-unset}" "${TEMP-unset}" "$PATH" "$HOME" "$COLIMA_HOME" "$SSH_AUTH_SOCK" > "$root/start-env"
    if [ -f "$root/degraded-start" ]; then
      rm -f "$root/degraded-start"
      : > "$root/running"; : > "$root/listed"; : > "$root/units-stopped"
      printf '%s\n' '[fatal] error starting vm: VM is DEGRADED' 'ln: /run/host-services/ssh-auth.sock: No such file or directory' >&2
      exit 1
    fi
    : > "$root/running"; : > "$root/listed"; printf 'started\n' ;;
  stop)
    if [ -f "$root/pause-on-stop" ]; then
      : > "$root/stop-entered"
      n=0
      while [ ! -f "$root/release-stop" ] && [ "$n" -lt 250 ]; do
        n=$((n + 1))
        sleep 0.02
      done
    fi
    if [ ! -f "$root/stop-stays-running" ]; then rm -f "$root/running"; fi; printf 'stopped\n' ;;
  nerdctl)
    if [ -f "$root/units-stopped" ] && printf '%s\n' "$*" | grep -q -- ' info$'; then
      printf 'containerd is not running\n' >&2
      exit 1
    fi
    if [ -f "$root/offline" ]; then
      printf '%s\n' 'failed to solve: rust:1.88-bookworm: failed to resolve source metadata for docker.io/library/rust:1.88-bookworm: dial tcp: lookup registry-1.docker.io on 192.168.5.3:53: read udp: connection refused' >&2
      exit 1
    fi
    if printf '%s\n' "$*" | grep -q -- '-- ps -q'; then
      if [ -f "$root/ps-fails" ]; then
        printf 'containerd unavailable\n' >&2
        exit 1
      fi
      if [ -f "$root/ps-running" ]; then
        printf 'abc123def456\n'
      fi
    fi
    exit 0
    ;;
  ssh)
    # Scripted guest: the repair and unit-start commands are answered from
    # fixture state and never executed, so no real /run path is touched.
    case "$*" in
      *ssh-auth.sock*)
        if [ -f "$root/no-live-agent" ]; then printf 'no-live-agent\n'; exit 0; fi
        printf 'repaired /tmp/ssh-fixture/agent.1\n'; exit 0 ;;
      *systemctl*start*containerd*)
        rm -f "$root/units-stopped"; printf 'units started\n'; exit 0 ;;
      *buildctl*)
        if [ -f "$root/units-stopped" ]; then printf 'buildkitd unavailable\n' >&2; exit 1; fi
        exit 0 ;;
      *before*)
        # Health-check pidfile prune: Barge reads before/after counts from stdout.
        printf 'before 0\nafter 0\n'; exit 0 ;;
      *) exit 0 ;;
    esac ;;
  *) printf 'unexpected colima invocation: %s\n' "$*" >&2; exit 1 ;;
esac
"#;

    struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl EnvRestore {
        fn set(vars: &[(&'static str, std::ffi::OsString)]) -> Self {
            let saved = vars
                .iter()
                .map(|(key, _)| (*key, std::env::var_os(key)))
                .collect();
            for (key, value) in vars {
                unsafe {
                    std::env::set_var(key, value);
                }
            }
            Self(saved)
        }
    }

    impl Drop for EnvRestore {
        fn drop(&mut self) {
            for (key, value) in self.0.drain(..) {
                match value {
                    Some(value) => unsafe {
                        std::env::set_var(key, value);
                    },
                    None => unsafe {
                        std::env::remove_var(key);
                    },
                }
            }
        }
    }

    struct ManagedProfileFixture {
        _dir: tempfile::TempDir,
        root: std::path::PathBuf,
        home: std::path::PathBuf,
        _env: EnvRestore,
    }

    impl ManagedProfileFixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = dir.path().canonicalize().expect("canonical fixture");
            let bin = root.join("bin");
            let home = root.join("home");
            std::fs::create_dir_all(&bin).expect("mkdir bin");
            std::fs::create_dir_all(&home).expect("mkdir home");
            let colima = bin.join("colima");
            std::fs::write(&colima, MANAGED_PROFILE_FAKE_COLIMA).expect("write fake colima");
            let mut permissions = std::fs::metadata(&colima).expect("metadata").permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
            std::fs::set_permissions(&colima, permissions).expect("chmod fake colima");
            let path = format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let env = EnvRestore::set(&[
                ("PATH", path.into()),
                ("HOME", home.clone().into_os_string()),
                ("COLIMA_HOME", home.join(".colima").into_os_string()),
                ("SSH_AUTH_SOCK", "fixture-agent".into()),
                ("TMPDIR", root.clone().into_os_string()),
                ("TMP", root.clone().into_os_string()),
                ("TEMP", root.clone().into_os_string()),
                ("EFFIGY_COMPOSE_BACKEND", "colima".into()),
                (
                    "EFFIGY_MANAGED_PROFILE_FIXTURE",
                    root.clone().into_os_string(),
                ),
                ("EFFIGY_INTERNAL_HOST_MEMORY_BYTES", "137438953472".into()),
            ]);
            Self {
                _dir: dir,
                root,
                home,
                _env: env,
            }
        }

        fn policy(&self) -> EffectiveContainerPolicy {
            let mut policy = test_policy(&self.root);
            policy.repo_root = self.root.clone();
            policy
        }

        fn state(&self, name: &str) {
            std::fs::write(self.root.join(name), "").expect("fixture state");
        }

        fn has_state(&self, name: &str) -> bool {
            self.root.join(name).is_file()
        }

        fn write_colima_config(&self, body: &str) {
            self.write_colima_profile_config("effigy", body);
        }

        fn write_colima_profile_config(&self, name: &str, body: &str) {
            let profile = self.root.join("home/.colima").join(name);
            std::fs::create_dir_all(&profile).expect("mkdir profile");
            std::fs::write(profile.join("colima.yaml"), body).expect("write colima config");
        }

        fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.root.join("colima-calls"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

    }

    #[test]
    fn managed_profile_lifecycle_creates_starts_warns_then_reuses() {
        let _lock = crate::test_env_lock();
        let fixture = ManagedProfileFixture::new();
        let policy = fixture.policy();
        const MANAGED_START: &str = "start --profile effigy --runtime containerd --ssh-agent --memory 32 --mount-inotify=false --dns 1.1.1.1 --dns 8.8.8.8";

        // Phase 1: an absent profile is created with the managed arguments.
        let report = ensure_colima_running_report(&policy, &fixture.root).expect("create profile");
        assert!(report.started);
        assert!(report.profile_created_or_restarted);
        assert!(fixture.has_state("running"));
        let calls = fixture.calls();
        assert!(
            calls.contains(&MANAGED_START.to_owned()),
            "the create start carries the managed runtime, memory and dns arguments: {calls:#?}"
        );
        assert!(
            !calls.iter().any(|call| call.starts_with("stop ")),
            "a missing profile is created, never stopped: {calls:#?}"
        );

        // Phase 2: a stopped profile is started, not recreated.
        std::fs::remove_file(fixture.root.join("running")).expect("stop the profile");
        let report = ensure_colima_running_report(&policy, &fixture.root).expect("start profile");
        assert!(report.started);
        assert!(!report.profile_created_or_restarted);
        assert!(fixture.has_state("running"));
        let calls = fixture.calls();
        let starts: Vec<_> = calls
            .iter()
            .filter(|call| call.starts_with("start "))
            .collect();
        assert_eq!(starts, [MANAGED_START, MANAGED_START], "{calls:#?}");
        assert!(
            !calls.iter().any(|call| call.starts_with("stop ")),
            "a stopped profile is started, never stopped or recreated: {calls:#?}"
        );

        // Phase 3: a drifted running profile is never stopped or restarted,
        // and its config is rewritten to the managed settings so the
        // operator's own `colima restart effigy` applies them.
        fixture.write_colima_config("forwardAgent: false\n");
        let report = ensure_colima_running_report(&policy, &fixture.root).expect("reuse profile");
        assert!(!report.started);
        assert!(!report.profile_created_or_restarted);
        let config = std::fs::read_to_string(fixture.home.join(".colima/effigy/colima.yaml"))
            .expect("managed config");
        assert!(config.contains("forwardAgent: true"), "{config}");

        // Phase 4: with the config now aligned, a further ensure reuses the
        // running profile without a restart.
        let report = ensure_colima_running_report(&policy, &fixture.root).expect("reuse profile");
        assert!(!report.started);
        assert!(!report.profile_created_or_restarted);

        // Across the whole lifecycle only the two starts ran: create, then
        // the stopped-profile start. Nothing was ever stopped or restarted.
        let calls = fixture.calls();
        let starts: Vec<_> = calls
            .iter()
            .filter(|call| call.starts_with("start "))
            .collect();
        assert_eq!(starts, [MANAGED_START, MANAGED_START], "{calls:#?}");
        assert!(
            !calls.iter().any(|call| call.starts_with("stop ")),
            "the shared profile is never stopped: {calls:#?}"
        );
    }

    #[test]
    fn colima_runtime_repair_and_reset_stop_gracefully_and_report_phases() {
        let _lock = crate::test_env_lock();
        let fixture = ManagedProfileFixture::new();
        fixture.state("listed");
        fixture.state("running");
        let policy = fixture.policy();

        // Phase 1: explicit repair and reset stop gracefully, never forced.
        recover_colima_runtime(&policy, &fixture.root).expect("repair profile");
        reset_colima_runtime(&policy, &fixture.root).expect("reset profile");
        let calls = fixture.calls();
        assert_eq!(
            calls
                .iter()
                .filter(|call| *call == "stop --profile effigy")
                .count(),
            2,
            "{calls:#?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("--force")),
            "{calls:#?}"
        );
        assert!(!fixture.has_state("running"));

        // Phase 2: the same flows report each phase they put in flight.
        fixture.state("running");
        let mut recovered = Vec::new();
        recover_colima_runtime_with_progress(&policy, &fixture.root, &mut |phase| {
            recovered.push(phase)
        })
        .expect("repair profile");
        assert_eq!(
            recovered,
            vec![
                ColimaRecoveryPhase::Stopping,
                ColimaRecoveryPhase::TerminatingProcesses,
                ColimaRecoveryPhase::VerifyingStopped,
                ColimaRecoveryPhase::Configuring,
                ColimaRecoveryPhase::Restarting,
                ColimaRecoveryPhase::VerifyingHealth,
            ],
            "configuration preparation is its own phase, before the start"
        );
        fixture.state("running");
        let mut reset = Vec::new();
        reset_colima_runtime_with_progress(&policy, &fixture.root, &mut |phase| reset.push(phase))
            .expect("reset profile");
        assert_eq!(
            reset,
            vec![
                ColimaRecoveryPhase::Stopping,
                ColimaRecoveryPhase::TerminatingProcesses,
                ColimaRecoveryPhase::VerifyingStopped,
            ]
        );
    }

    #[test]
    fn no_change_verifies_without_touching_anything() {
        use crate::exec::ContainerExecError;
        let _lock = crate::test_env_lock();
        let fixture = ManagedProfileFixture::new();
        let policy = fixture.policy();
        let no_change_refusal = |error: ContainerExecError, reason: &str| match error {
            ContainerExecError::Failure {
                command,
                code,
                stdout,
                stderr,
            } => {
                assert_eq!(command, "Colima profile no-change check");
                assert_eq!(code, None);
                assert!(stdout.is_empty());
                assert!(
                    stderr.starts_with(&format!("Colima profile `effigy` {reason}\n")),
                    "expected summary line first, got: {stderr}"
                );
                assert!(
                    stderr.contains("no-change mode refuses to start, create, restart, rewrite or unit-start the shared profile"),
                    "expected refusal explanation, got: {stderr}"
                );
                assert!(
                    stderr.contains("\nnext: "),
                    "expected next line, got: {stderr}"
                );
            }
            other => panic!("expected the no-change refusal, got {other}"),
        };

        // Phase 1: an absent profile is refused without starting it.
        let absent = verify_runtime_backend_no_change(&policy, &fixture.root)
            .expect_err("absent profile refuses");
        no_change_refusal(absent, "is not running");

        // Phase 2: a listed-but-stopped profile is refused the same way.
        fixture.state("listed");
        let stopped = verify_runtime_backend_no_change(&policy, &fixture.root)
            .expect_err("stopped profile refuses");
        no_change_refusal(stopped, "is not running");
        assert!(!fixture.has_state("running"));

        // Phase 3: a configured running profile is reused without any write.
        fixture.state("running");
        fixture.write_colima_config("forwardAgent: true\n");
        let report =
            verify_runtime_backend_no_change(&policy, &fixture.root).expect("reuse profile");
        assert_eq!(report, ColimaEnsureReport::default());
        let config = std::fs::read_to_string(fixture.home.join(".colima/effigy/colima.yaml"))
            .expect("managed config");
        assert_eq!(config, "forwardAgent: true\n");

        // Phase 4: drifted managed settings are refused without rewriting them.
        fixture.write_colima_config("forwardAgent: false\n");
        let error = verify_runtime_backend_no_change(&policy, &fixture.root)
            .expect_err("drifted settings refuse");
        no_change_refusal(error, "has managed settings that differ from the declared plan");
        let config = std::fs::read_to_string(fixture.home.join(".colima/effigy/colima.yaml"))
            .expect("unchanged config");
        assert_eq!(
            config, "forwardAgent: false\n",
            "no-change never rewrites settings"
        );

        // Across all four phases nothing was started, stopped, restarted or deleted.
        let calls = fixture.calls();
        assert!(
            !calls.iter().any(|call| call.starts_with("start ")
                || call.starts_with("stop ")
                || call.starts_with("restart ")
                || call.starts_with("delete ")),
            "no-change never starts or creates the profile: {calls:#?}"
        );
    }

    /// A fake Docker CLI double that records the arguments it receives and
    /// answers the liveness probe from a fixture marker file.

    #[test]
    fn interactive_idle_running_managed_profile_migrates_mount_inotify_false() {
        let _lock = crate::test_env_lock();
        let fixture = ManagedProfileFixture::new();
        fixture.state("listed");
        fixture.state("running");
        fixture.write_colima_config("memory: 32\nforwardAgent: true\nmountInotify: true\n");
        let policy = fixture.policy();

        let (report, _guard) = ensure_colima_profile(
            &policy,
            &fixture.root,
            ColimaAdviceMode::Interactive,
        )
        .expect("idle running profile should migrate");

        assert!(report.started);
        assert!(!report.profile_created_or_restarted);
        let calls = fixture.calls();
        assert_eq!(calls.len(), 7, "{calls:#?}");
        assert_eq!(
            &calls[..6],
            [
                "status --profile effigy",
                "nerdctl --profile effigy -- ps -q",
                "stop --profile effigy",
                "start --profile effigy --runtime containerd --ssh-agent --memory 32 --mount-inotify=false --dns 1.1.1.1 --dns 8.8.8.8",
                "nerdctl --profile effigy -- info",
                "ssh --profile effigy -- sudo -n buildctl debug workers",
            ],
            "{calls:#?}"
        );
        assert!(
            calls[6].starts_with("ssh --profile effigy -- sudo -n sh -c "),
            "{calls:#?}"
        );
        assert_eq!(
            crate::colima_profile_mount_inotify("effigy"),
            Some(false),
            "colima.yaml must be rewritten to mountInotify: false"
        );
        let recorded = std::fs::read_to_string(fixture.root.join("start-env"))
            .expect("recorded start environment");
        assert_eq!(
            recorded.lines().next(),
            Some(fixture.home.to_str().unwrap()),
            "migrated start must use neutral $HOME"
        );
    }
