#!/usr/bin/env bash
# Regression for effigy#1329: the vault-validation wrapper's root becomes HOME
# and TMPDIR, and a fixture home inside it must fit a minimal home plus an
# absolute `control.sock` in the 103-byte Unix socket budget. That caps the
# wrapper root at 84 bytes (103 - 13 for `/control.sock` - 6 for a minimal
# `/e1234` home). Under a long managed run root the old descriptive template
# name pushed the root over that cap, so every short-home fixture was refused
# at creation. This fixture runs the real wrapper under a managed root padded
# to the longest length whose minimal validation root still fits (75 bytes:
# 75 + `/e.XXXXXX` = 84) and proves isolation, an actual socket bind, the
# Oxide pool pass-through, and cleanup on success and on failure.
set -u

here=$(cd "$(dirname "$0")/../.." && pwd -P)
wrapper="$here/tests/scripts/vault-validation.sh"

fails=0
fail() { echo "FAIL: $*" >&2; fails=$((fails + 1)); }
ok() { echo "ok: $*"; }

[ -f "$wrapper" ] || fail "vault-validation wrapper not found at $wrapper"

run_tmpdir=${TMPDIR:-/tmp}
while [ "$run_tmpdir" != "/" ] && [ "${run_tmpdir%/}" != "$run_tmpdir" ]; do
  run_tmpdir=${run_tmpdir%/}
done

target=75
root_max=84
long_root=$run_tmpdir
created=
if [ "${#run_tmpdir}" -gt "$target" ]; then
  fail "managed TMPDIR $run_tmpdir is ${#run_tmpdir} bytes; even a minimal validation root exceeds the ${root_max}-byte budget"
elif [ "${#run_tmpdir}" -lt "$target" ]; then
  filler_len=$((target - ${#run_tmpdir} - 1))
  attempt=0
  while [ "$attempt" -lt 100 ]; do
    attempt=$((attempt + 1))
    seed="d$$_${attempt}_${RANDOM}"
    filler=$seed
    while [ "${#filler}" -lt "$filler_len" ]; do
      filler="${filler}d"
    done
    filler=$(printf '%s' "$filler" | cut -c1-"$filler_len")
    candidate="$run_tmpdir/$filler"
    if mkdir "$candidate" 2>/dev/null; then
      long_root=$candidate
      created=1
      break
    fi
  done
  [ -n "$created" ] || fail "could not create a padded managed root under $run_tmpdir"
fi

cleanup() {
  if [ -n "$created" ]; then
    rm -rf "$long_root"
  fi
}
probe_file=""
cleanup_probe() {
  if [ -n "$probe_file" ]; then
    rm -f "$probe_file"
  fi
}
trap 'cleanup; cleanup_probe' EXIT HUP INT TERM

if [ "$fails" -eq 0 ]; then
  [ "${#long_root}" -eq "$target" ] || fail "padded root $long_root is ${#long_root} bytes, expected $target"
fi

probe_file=$(mktemp "${TMPDIR:-/tmp}/e.XXXXXX") || fail "could not create the probe script"
cat >"$probe_file" <<'PROBE'
set -u
fail() { echo "FAIL: $*" >&2; exit 1; }
[ "$HOME" = "$TMPDIR" ] || fail "HOME ($HOME) != TMPDIR ($TMPDIR)"
case "$HOME" in
  "$VAULT_LONG_ROOT"/*) ;;
  *) fail "HOME $HOME is not inside the managed root $VAULT_LONG_ROOT" ;;
esac
[ "${#HOME}" -le 84 ] || fail "validation root $HOME is ${#HOME} bytes, over the 84-byte short-home root budget"
base=${HOME##*/}
[ "${#base}" -le 8 ] || fail "validation root basename $base is over the minimal 8 bytes"
[ "${OXIDE_POOL:-}" = "$VAULT_EXPECTED_POOL" ] || fail "OXIDE_POOL was not passed through unchanged"
[ -n "${CARGO_HOME:-}" ] || fail "CARGO_HOME is unset"
[ -n "${RUSTUP_HOME:-}" ] || fail "RUSTUP_HOME is unset"
mkdir "$HOME/e1234" || fail "could not create the minimal fixture home"
python3 -c 'import socket, sys; s = socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.close()' \
  "$HOME/e1234/control.sock" || fail "could not bind an absolute control.sock inside the minimal home"
printf 'sentinel\n' >"$HOME/sentinel" || fail "could not write the isolation sentinel"
[ ! -e "$VAULT_REAL_HOME/sentinel" ] || fail "sentinel escaped into the real HOME"
echo "VAULT_ROOT=$HOME"
PROBE

extract_root() {
  printf '%s\n' "$1" | sed -n 's/^VAULT_ROOT=//p' | tail -n 1
}

if [ "$fails" -eq 0 ]; then
  out=$(VAULT_LONG_ROOT="$long_root" VAULT_EXPECTED_POOL="fixture-pool-sentinel" \
    VAULT_REAL_HOME="$HOME" OXIDE_POOL="fixture-pool-sentinel" \
    TMPDIR="$long_root" bash "$wrapper" bash "$probe_file" 2>&1)
  status=$?
  if [ "$status" -ne 0 ]; then
    fail "wrapper probe under $long_root exited $status: $out"
  else
    ok "minimal short home binds control.sock under a ${#long_root}-byte managed root"
  fi
  root=$(extract_root "$out")
  if [ -z "$root" ]; then
    fail "wrapper probe did not report its root"
  elif [ -e "$root" ]; then
    fail "validation root $root survived a successful run"
  else
    ok "validation root is removed after a successful run"
  fi
fi

if [ "$fails" -eq 0 ]; then
  out=$(TMPDIR="$long_root" bash "$wrapper" bash -c 'echo "VAULT_ROOT=$HOME"; exit 7' 2>&1)
  status=$?
  [ "$status" -eq 7 ] || fail "wrapper turned a failing inner command into exit $status, expected 7"
  root=$(extract_root "$out")
  if [ -z "$root" ]; then
    fail "failing wrapper run did not report its root"
  elif [ -e "$root" ]; then
    fail "validation root $root survived a failing run"
  else
    ok "validation root is removed after a failing run and its exit code survives"
  fi
fi

if [ "$fails" -ne 0 ]; then
  echo "$fails vault-validation check(s) failed" >&2
  exit 1
fi
echo "all vault-validation checks passed"
