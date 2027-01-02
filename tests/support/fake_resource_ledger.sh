#!/bin/sh
# The container runtime of the retire and down tests, installed as both
# `colima` and `docker`. It keeps containers, volumes and networks as rows in
# `<fixture>/runtime`, answers the three listings retirement reads, records
# every call, and refuses to delete a name that is marked in use.
set -u
program="${0##*/}"
state="${0%/bin/*}/runtime"
printf '%s %s\n' "$program" "$*" >> "$state/calls.log"
case "$program" in
  colima)
    case "${1:-}" in
      list) if [ -f "$state/colima" ]; then cat "$state/colima"; fi ;;
      status) printf 'Running\n' ;;
      ssh) printf 'worker:containerd\n' ;;
      nerdctl)
        shift
        profile=effigy
        while [ "$#" -gt 0 ]; do
          case "$1" in
            --profile) profile="$2"; shift 2 ;;
            --) shift; break ;;
            *) shift ;;
          esac
        done
        EFFIGY_TEST_RUNTIME_PROFILE="$profile" docker "$@"
        exit $?
        ;;
    esac
    exit 0
    ;;
esac
case "$*" in
  "ps -a "*)
    if [ -f "$state/fail-ps" ]; then
      printf 'daemon unreachable\n' >&2
      exit 1
    fi
    awk -F'|' -v profile="${EFFIGY_TEST_RUNTIME_PROFILE:-}" 'NF && ($9 == profile) { print $1 "\t" $2 "\t" $3 "\t" $4 "\t" $5 "\t" $6 "\t" $7 "\t" $8 "\t" $11 "\t" $12 "\t" $13 }' "$state/containers" 2>/dev/null
    ;;
  "ps --all"*|"ps -a"|"version"*|"info"*)
    if [ -f "$state/fail-ps" ]; then
      printf 'daemon unreachable\n' >&2
      exit 1
    fi
    exit 0
    ;;
  "volume ls"*)
    if [ -f "$state/fail-volume-ls" ]; then
      printf 'volume listing failed\n' >&2
      exit 1
    fi
    cut -d'|' -f1 "$state/volumes" 2>/dev/null
    ;;
  "volume inspect "*)
    shift
    first=1
    printf '['
    for name in "$@"; do
      line=$(grep "^$name|" "$state/volumes" 2>/dev/null | head -1)
      [ -n "$line" ] || continue
      project=$(printf '%s' "$line" | cut -d'|' -f2)
      checkout=$(printf '%s' "$line" | cut -d'|' -f3)
      repo=$(printf '%s' "$line" | cut -d'|' -f4)
      scope=$(printf '%s' "$line" | cut -d'|' -f5)
      persist=$(printf '%s' "$line" | cut -d'|' -f6)
      labels=""
      if [ -n "$project" ]; then
        labels="$labels,\"com.docker.compose.project\":\"$project\""
        if [ -n "$checkout$repo" ]; then
          labels="$labels,\"com.effigy.project\":\"$project\""
        fi
      fi
      [ -n "$checkout" ] && labels="$labels,\"com.effigy.checkout\":\"$checkout\""
      [ -n "$repo" ] && labels="$labels,\"com.effigy.repo-root\":\"$repo\""
      [ -n "$scope" ] && labels="$labels,\"com.effigy.scope\":\"$scope\""
      [ -n "$persist" ] && labels="$labels,\"com.effigy.persist\":\"$persist\""
      [ $first -eq 0 ] && printf ','
      first=0
      printf '{"Name":"%s","Labels":{%s}}' "$name" "$(printf '%s' "$labels" | sed 's/^,//')"
    done
    printf ']\n'
    ;;
  "network ls"*)
    project=""
    for arg in "$@"; do
      case "$arg" in
        label=com.docker.compose.project=*) project="${arg#label=com.docker.compose.project=}" ;;
      esac
    done
    if [ -z "$project" ]; then
      cut -d'|' -f1 "$state/networks" 2>/dev/null
    else
      sed -n "s/^\([^|]*\)|$project\$/\1/p" "$state/networks" 2>/dev/null
    fi
    ;;
  "stop "*)
    # `stop [-t <seconds>] <name>...`: every named container stops.
    shift
    if [ "${1:-}" = "-t" ]; then shift 2; fi
    for name in "$@"; do
      grep -vx "$name" "$state/running" > "$state/running.tmp" 2>/dev/null || true
      mv "$state/running.tmp" "$state/running" 2>/dev/null || true
    done
    ;;
  "rm -f "*)
    # `rm -f [-v] <name>...`: each name is removed or refused on its own, and a
    # refusal fails the command after the others have gone, as the runtime does.
    # `-v` also drops anonymous volumes associated with the removed containers.
    shift 2
    remove_anon=0
    if [ "${1:-}" = "-v" ]; then
      remove_anon=1
      shift
    fi
    status=0
    for name in "$@"; do
      # A kill of a running `restart: unless-stopped` container is an exit the
      # runtime undoes: the container comes back under the same name.
      if grep -qx "$name" "$state/running" 2>/dev/null && grep -qx "$name" "$state/unless-stopped" 2>/dev/null; then
        printf '%s\n' "$name" >> "$state/restarts"
        continue
      fi
      if grep -qx "$name" "$state/locked" 2>/dev/null; then
        printf 'container removal failed\n' >&2
        status=1
        continue
      fi
      grep -v "^$name|" "$state/containers" > "$state/containers.tmp" 2>/dev/null || true
      mv "$state/containers.tmp" "$state/containers" 2>/dev/null || true
      if [ "$remove_anon" -eq 1 ] && [ -f "$state/anon_volumes" ]; then
        grep -v "^$name|" "$state/anon_volumes" > "$state/anon_volumes.tmp" 2>/dev/null || true
        mv "$state/anon_volumes.tmp" "$state/anon_volumes" 2>/dev/null || true
      fi
    done
    exit $status
    ;;
  "volume rm "*)
    shift 2
    status=0
    for name in "$@"; do
      if grep -qx "$name" "$state/locked" 2>/dev/null; then
        printf 'Error response from daemon: remove %s: volume is in use\n' "$name" >&2
        status=1
        continue
      fi
      grep -v "^$name|" "$state/volumes" > "$state/volumes.tmp" 2>/dev/null || true
      mv "$state/volumes.tmp" "$state/volumes" 2>/dev/null || true
    done
    exit $status
    ;;
  "network rm "*)
    shift 2
    status=0
    for name in "$@"; do
      if grep -qx "$name" "$state/locked" 2>/dev/null; then
        printf 'network removal failed\n' >&2
        status=1
        continue
      fi
      grep -v "^$name|" "$state/networks" > "$state/networks.tmp" 2>/dev/null || true
      mv "$state/networks.tmp" "$state/networks" 2>/dev/null || true
    done
    exit $status
    ;;
esac
exit 0
