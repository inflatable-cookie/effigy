#!/bin/sh
# The command behind `effigy test` here: the whole workspace, or only the
# packages the caller names, under the guard every test selector uses and with
# this checkout's own Effigy binary for nested invocations (ignoring any
# `EFFIGY_EXECUTABLE` injected by the Effigy that started `effigy test`).
set -eu
here=$(dirname -- "$0")
packages= workspace=
for arg in "$@"; do
  case $arg in
    --) break ;;
    -p* | --package | --package=*) packages=1 ;;
    --workspace | --all) workspace=1 ;;
  esac
done
if [ -n "$packages" ] && [ -n "$workspace" ]; then
  echo "workspace-tests: name packages or the whole workspace, not both" >&2
  exit 2
fi
[ -n "$packages$workspace" ] || set -- --workspace "$@"
exec sh "$here/focused-executable.sh" sh "$here/oxide-selector.sh" nextest run "$@"
