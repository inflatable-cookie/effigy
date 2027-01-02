#!/bin/sh
# The container runtime of the volume tests, installed as both `colima` and
# `docker`. Each provider knows only its own volumes, one JSON record per file
# in `<fixture>/volumes/<provider>`, and records every call, so a misrouted
# call fails the test. Nothing is forwarded and no volume is really removed.
#
# Optional files in the fixture, each for one provider:
#   colima-profiles      what `colima list --json` prints
#   <provider>-failure   a command prefix that fails
#   <provider>-in-use    the one volume that cannot be removed
#   <provider>-ps        container rows
#   <provider>-mounts    what `inspect` prints
# `on-recheck` is sourced on every container listing after the first, and
# `on-verify` on every inspection of a single volume after the first inspection.
set -eu
provider="${0##*/}"
root="${0%/bin/*}"
volumes="$root/volumes/$provider"
printf '%s %s\n' "$provider" "$*" >> "$root/calls"
if [ "$provider" = colima ]; then
    if [ "$*" = 'list --json' ]; then
        if [ -f "$root/colima-profiles" ]; then cat "$root/colima-profiles"; fi
        exit 0
    fi
    [ -f "$root/colima-profiles" ] && [ "$#" -ge 4 ] && [ "$1 $2 $3 $4" = 'nerdctl --profile effigy --' ] || exit 1
    shift 4
fi
case "$*" in
    'ps --all --format '*|'ps --format '*)
        if [ -f "$root/on-recheck" ]; then
            if [ -f "$root/seen-ps" ]; then . "$root/on-recheck"; else : > "$root/seen-ps"; fi
        fi ;;
esac
if [ -f "$root/$provider-failure" ]; then
    case "$*" in
        "$(cat "$root/$provider-failure") "*) printf 'injected %s failure\n' "$provider" >&2; exit 1 ;;
    esac
fi
case "$*" in
    'ps --all --format '*|'ps --format '*)
        if [ -f "$root/$provider-ps" ]; then cat "$root/$provider-ps"; fi ;;
    'inspect '*)
        if [ -f "$root/$provider-mounts" ]; then
            cat "$root/$provider-mounts"
        else
            printf '[{"Mounts":[]}]\n'
        fi ;;
    'volume ls --format {{.Name}}')
        ls "$volumes" ;;
    'volume inspect '*)
        shift 2
        if [ -f "$root/on-verify" ]; then
            if [ "$#" = 1 ] && [ -f "$root/seen-inspect" ]; then . "$root/on-verify"; fi
            : > "$root/seen-inspect"
        fi
        separator='['
        for name do
            printf '%s' "$separator"
            cat "$volumes/$name"
            separator=','
        done
        printf ']\n' ;;
    'volume rm '*)
        if [ -f "$root/$provider-in-use" ] && [ "$3" = "$(cat "$root/$provider-in-use")" ]; then
            printf 'Error response from daemon: remove %s: volume is in use\n' "$3" >&2
            exit 1
        fi ;;
    *) printf 'unexpected %s call: %s\n' "$provider" "$*" >&2; exit 1 ;;
esac
