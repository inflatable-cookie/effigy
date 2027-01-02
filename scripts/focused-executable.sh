#!/bin/sh
# Run one test selector with this checkout's own Effigy binary.
#
# A lib or integration test that runs a task step invoking Effigy is not the
# Effigy CLI itself: the runner refuses to re-exec a `deps/<test>` binary, so
# the nested invocation reads `EFFIGY_EXECUTABLE` and otherwise fails late,
# inside custody, with a relative path. Since effigy#1499, Effigy also sets
# `EFFIGY_EXECUTABLE` to its own path for plain shell steps and host test
# suites, so keeping an inherited value would let an installed Effigy steer a
# nested test away from this checkout's build (effigy#1522). This wrapper
# ignores any inherited `EFFIGY_EXECUTABLE`, builds this checkout's uplifted
# CLI once through the repository's Oxide route if it is missing (effigy#946),
# and exports `target/debug/effigy` for the wrapped command.
set -eu

script=$0
case $script in
  /*) ;;
  *) script=$PWD/$script ;;
esac
root=$(CDPATH= cd -- "$(dirname -- "$script")/.." 2>/dev/null && pwd) || root=
if [ -z "$root" ] || [ ! -f "$root/Cargo.toml" ]; then
  echo "focused-executable: cannot find the checkout root from '$0'" >&2
  exit 2
fi
executable=$root/target/debug/effigy
if [ ! -x "$executable" ]; then
  echo "focused-executable: building this checkout's CLI once so a nested Effigy invocation re-execs it, not a test-harness binary" >&2
  sh "$root/scripts/oxide-selector.sh" build --bin effigy
fi
if [ ! -x "$executable" ]; then
  echo "focused-executable: $executable is not built." >&2
  echo "Build this checkout's CLI once ('oxide build --bin effigy', which uplifts it to target/debug/effigy)." >&2
  exit 2
fi
EFFIGY_EXECUTABLE=$executable
export EFFIGY_EXECUTABLE
exec "$@"
