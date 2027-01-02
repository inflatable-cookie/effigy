#!/bin/sh
# One fake container runtime for the whole-command tests. `FakeContainers`
# installs it as both `colima` and `docker`; the file `backend` beside the
# fixture names the one that answers. The other refuses every call, so a
# command that reaches the wrong backend fails instead of passing quietly.
set -eu
program="${0##*/}"
root="${0%/bin/*}"
printf "%s %s\n" "$(/bin/date +%s)" "$*" >> "$root/$program-args.log"
if [ "$program" != "$(/bin/cat "$root/backend")" ]; then
  printf "unexpected %s invocation: %s\n" "$program" "$*" >&2
  exit 1
fi

check_runtime_secret_files() {
  if [ -n "${EFFIGY_TEST_RUNTIME_SECRET_DIR:-}" ]; then
    test -z "${DATABASE_URL+x}"
    test -s "$EFFIGY_TEST_RUNTIME_SECRET_DIR/runtime.env"
    test -s "$EFFIGY_TEST_RUNTIME_SECRET_DIR/runtime.json"
    printf 'runtime files ready\n' >> "$EFFIGY_TEST_RUNTIME_SECRET_READ"
  fi
}

if [ "$program" = colima ]; then
  case "${1:-}" in
    status)
      if [ -f "$root/colima-running" ]; then printf "Running\n"; else printf "Stopped\n"; fi
      exit 0
      ;;
    start)
      if [ -n "${EFFIGY_TEST_COLIMA_START_DELAY_SECS:-}" ]; then
        sleep "$EFFIGY_TEST_COLIMA_START_DELAY_SECS" &
        startup_pid=$!
        kill -0 "$startup_pid"
        printf "%s\n" "$startup_pid" > "$root/colima-startup.tmp"
        mv "$root/colima-startup.tmp" "$root/colima-startup.pid"
        wait "$startup_pid"
      fi
      : > "$root/colima-running"
      printf "started\n"
      exit 0
      ;;
    ssh)
      printf "worker:containerd\n"
      exit 0
      ;;
  esac
  case "$*" in
    *"nerdctl --profile "*) ;;
    *)
      printf "unexpected colima invocation: %s\n" "$*" >&2
      exit 1
      ;;
  esac
fi

# Park a command until the test releases it.
if [ -n "${EFFIGY_TEST_IDLE_BARRIERS:-}" ]; then
  case " $* " in
    *" exec "*idle-test*) phase=exec ;;
    *" down --remove-orphans "*) phase=down ;;
    *) phase= ;;
  esac
  if [ -n "$phase" ]; then
    : > "$EFFIGY_TEST_IDLE_BARRIERS/$phase.started"
    while [ ! -f "$EFFIGY_TEST_IDLE_BARRIERS/$phase.release" ]; do sleep 0.02; done
  fi
fi

subcmd=""
for arg in "$@"; do
  case "$arg" in
    up|down|ps|logs|exec|kill|run|volume|info|start|inspect|update)
      subcmd="$arg"
      break
      ;;
  esac
done
case "$subcmd" in
  up)
    check_runtime_secret_files
    # Acowtancy #756's race: nerdctl's restart manager settled a container
    # between Compose's create and start when the file it was handed named a
    # restart policy, and Compose reported the create as failed.
    if [ -n "${EFFIGY_TEST_RACE_ON_RENDERED_RESTART:-}" ]; then
      race_file=""
      race_pending=0
      for race_arg in "$@"; do
        if [ "$race_pending" = 1 ]; then
          race_file="$race_arg"
          race_pending=0
          continue
        fi
        if [ "$race_arg" = "-f" ] || [ "$race_arg" = "--file" ]; then race_pending=1; fi
      done
      if [ -n "$race_file" ] && /usr/bin/grep -q "restart:" "$race_file"; then
        printf 'OCI runtime start failed: cannot start a container that has stopped\n' >&2
        exit 1
      fi
    fi
    : > "$root/service-running"
    printf "compose-up\n"
    ;;
  info)
    printf "containerd: ready\n"
    ;;
  ps)
    if [ -f "$root/service-tracked" ] && [ ! -f "$root/service-running" ]; then
      exit 0
    fi
    case "$*" in
      *"--format"*)
        row_project="fixture-web-dev"
        for arg in "$@"; do
          case "$arg" in
            label=com.docker.compose.project=*)
              row_project="${arg#label=com.docker.compose.project=}"
              ;;
            -p|--project-name)
              row_project_pending=1
              ;;
            *)
              if [ "${row_project_pending:-0}" = 1 ]; then
                row_project="$arg"
                row_project_pending=0
              fi
              ;;
          esac
        done
        case "$*" in
          *"{{.ID}}"*"{{.Status}}"*)
            printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\tUp 10 seconds\tFalse\t%s\t\t\n' "$root"
            ;;
          *"{{.ID}}"*)
            printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\t%s\t%s\t\t\n' "$row_project" "$root"
            ;;
          *)
            printf "%s-app-1\tUp 10 seconds\t0.0.0.0:8080->80/tcp\t%s\t%s\tapp\tFalse\n" "$row_project" "$row_project" "$root"
            ;;
        esac
        ;;
      *)
        printf "NAME                STATUS\napp                 running\n"
        ;;
    esac
    ;;
  inspect)
    queried=""
    for arg in "$@"; do
      queried="$arg"
    done
    inspected="${queried#/}"
    if [ "$inspected" = "fixture-web-dev-app-1" ] || [ "$inspected" = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" ]; then
      /bin/cat "$root/owned-container-inspect.json"
    else
      row_project="${inspected%-app-1}"
      /usr/bin/sed "s/fixture-web-dev-app-1/${queried}/g; s/fixture-web-dev/${row_project}/g" "$root/owned-container-inspect.json"
    fi
    ;;
  start)
    printf "started\n"
    ;;
  logs)
    case "$*" in
      *"--follow"*)
        if [ -n "${EFFIGY_TEST_ORPHAN_FILE:-}" ]; then
          sh -c 'trap "" TERM INT; sleep 1.5; printf orphaned > "$EFFIGY_TEST_ORPHAN_FILE"' &
        fi
        if [ -n "${EFFIGY_TEST_LOG_SETTLED_FILE:-}" ]; then
          sleep 3600 &
          owned_log_child=$!
          trap 'set +e; kill -TERM "$owned_log_child"; wait "$owned_log_child"; child_exit=$?; printf "pid=%s exit=%s positively_waited\n" "$owned_log_child" "$child_exit" > "$EFFIGY_TEST_LOG_SETTLED_FILE"; exit 0' TERM INT
        fi
        : > "$root/log-follow.marker"
        while true; do
          sleep 1
        done
        ;;
      *)
        printf "app log line\n"
        ;;
    esac
    ;;
  exec)
    case "$*" in
      *"uname -m"*)
        printf "x86_64\n"
        ;;
      *"id -u"*"id -g"*)
        printf "501\n20\n"
        ;;
      *"id -u"*)
        printf "501\n"
        ;;
      *"id -g"*)
        printf "20\n"
        ;;
      *effigy-named-volume-mounts*)
        record=0
        for arg in "$@"; do
          if [ "$arg" = effigy-named-volume-mounts ]; then record=1; continue; fi
          if [ "$record" -eq 1 ]; then printf "1 0 0:1 / %s rw - ext4 /dev/vdb rw\n" "$arg"; fi
        done
        ;;
      *effigy-perm-inspect-batch*)
        record=0
        for arg in "$@"; do
          if [ "$arg" = effigy-perm-inspect-batch ]; then record=1; continue; fi
          if [ "$record" -eq 1 ]; then
            case "$arg" in
              */.cargo-build-lock) printf "file 501 20 644\n" ;;
              *) printf "dir 501 20 755\n" ;;
            esac
          fi
        done
        ;;
      *effigy-perm-find-batch*)
        record=0
        skip=2
        for arg in "$@"; do
          if [ "$arg" = effigy-perm-find-batch ]; then record=1; continue; fi
          if [ "$record" -eq 1 ]; then
            if [ "$skip" -gt 0 ]; then skip=$((skip - 1)); else printf "clean\n"; fi
          fi
        done
        ;;
      *effigy-perm-access-batch*)
        record=0
        directory=0
        for arg in "$@"; do
          if [ "$arg" = effigy-perm-access-batch ]; then record=1; continue; fi
          if [ "$record" -eq 1 ]; then
            if [ "$directory" -eq 0 ]; then directory=1; else printf "ready\n"; directory=0; fi
          fi
        done
        ;;
      *effigy-perm-mkdir-batch*)
        ;;
      *"find -P"*)
        ;;
      *)
        if [ -n "${EFFIGY_TEST_EXEC_REMOTE:-}" ]; then
          prev1=""
          prev2=""
          prev3=""
          for arg in "$@"; do
            if [ "$prev2" = "barge-stop" ]; then
              sh -c "$prev3" "barge-stop" "$prev1" "$arg"
              exit $?
            fi
            prev3="$prev2"
            prev2="$prev1"
            prev1="$arg"
          done
          last_arg="$prev1"
          case "$last_arg" in
            kill\ -TERM*|alive\(\)*)
              sh -c "$last_arg"
              ;;
            *)
              done_marker="$root/remote-done/exec-$$.done"
              EFFIGY_FIXTURE_PROCESS_OWNER="$root" \
              EFFIGY_FIXTURE_PROCESS_DONE="$done_marker" \
              EFFIGY_FIXTURE_PROCESS_SCRIPT="$last_arg" \
              "$EFFIGY_TEST_EXEC_REMOTE" --ignored --exact support::fixture_remote_process_child --nocapture >"$root/remote-done/exec-$$.log" 2>&1 &
              i=0
              while [ ! -f "$done_marker" ] && [ "$i" -lt 1500 ]; do
                sleep 0.2
                i=$((i + 1))
              done
              exit 0
              ;;
          esac
          exit 0
        fi
        if [ -n "${EFFIGY_TEST_EXEC_STDOUT:-}" ]; then
          printf "%s" "$EFFIGY_TEST_EXEC_STDOUT"
        else
          printf "exec-ok\n"
        fi
        if [ -n "${EFFIGY_TEST_EXEC_STDERR:-}" ]; then
          printf "%s" "$EFFIGY_TEST_EXEC_STDERR" >&2
        fi
        exit "${EFFIGY_TEST_EXEC_EXIT:-0}"
        ;;
    esac
    ;;
  down)
    rm -f "$root/service-running"
    if [ -n "${EFFIGY_TEST_DOWN_DELAY_SECS:-}" ]; then
      sleep "$EFFIGY_TEST_DOWN_DELAY_SECS"
    fi
    printf "compose-down\n"
    ;;
  kill)
    printf "compose-kill\n"
    ;;
  update)
    printf "updated\n"
    ;;
  run)
    case "$*" in
      *" czf "*)
        output_dir=""
        output_file=""
        for arg in "$@"; do
          case "$arg" in
            *:/output)
              output_dir="${arg%:/output}"
              ;;
            /output/*)
              output_file="${arg#/output/}"
              ;;
          esac
        done
        : > "$output_dir/$output_file"
        printf "export-ok\n"
        ;;
      *" xzf "*)
        printf "import-ok\n"
        ;;
      *)
        printf "unexpected $program run invocation: %s\n" "$*" >&2
        exit 1
        ;;
    esac
    ;;
  volume)
    case " $*" in
      *" volume ls "*)
        suffix='\tlocal\t'
        case "$*" in *" --quiet") suffix='' ;; esac
        for name in fixture-web-dev-app-node-modules fixture-web-dev-app-pnpm-store fixture-web-dev-db-data \
          "$root/.fake-created-volumes"/*; do
          case "$name" in
            /*) [ -f "$name" ] || continue ;;
          esac
          printf "%s$suffix\n" "${name##*/}"
        done
        ;;
      *" volume create "*)
        mkdir -p "$root/.fake-created-volumes"
        labels_json=''
        label_sep=''
        expect_label=0
        vol_name=''
        for arg in "$@"; do
          if [ "$expect_label" -eq 1 ]; then
            lkey="${arg%%=*}"
            lval="${arg#*=}"
            labels_json="${labels_json}${label_sep}\"${lkey}\":\"${lval}\""
            label_sep=','
            expect_label=0
            continue
          fi
          case "$arg" in
            --label)
              expect_label=1
              ;;
            *)
              vol_name="$arg"
              ;;
          esac
        done
        if [ -n "$vol_name" ]; then
          printf '{"Name":"%s","Labels":{%s},"Mountpoint":"/var/lib/docker/volumes/%s/_data","UsageData":{"Size":0}}' "$vol_name" "$labels_json" "$vol_name" > "$root/.fake-created-volumes/$vol_name"
        fi
        ;;
      *" volume inspect "*)
        printf '['
        separator=''
        for arg in "$@"; do
          case "$arg" in
            fixture-web-dev-db-data) size=4096 ;;
            fixture-web-dev-app-node-modules) size=1024 ;;
            fixture-web-dev-app-pnpm-store) size=2048 ;;
            *)
              if [ -f "$root/.fake-created-volumes/$arg" ]; then
                printf '%s' "$separator"
                /bin/cat "$root/.fake-created-volumes/$arg"
                separator=','
              fi
              continue
              ;;
          esac
          printf '%s{"Name":"%s","Labels":{"com.effigy.managed":"true","com.effigy.project":"fixture-web-dev","com.effigy.volume-name":"%s"},"Mountpoint":"/var/lib/docker/volumes/%s/_data","UsageData":{"Size":%s}}' "$separator" "$arg" "$arg" "$arg" "$size"
          separator=','
        done
        printf ']\n'
        ;;
      *)
        printf "unexpected $program volume invocation: %s\n" "$*" >&2
        exit 1
        ;;
    esac
    ;;
  *)
    printf "unexpected $program invocation: %s\n" "$*" >&2
    exit 1
    ;;
esac
