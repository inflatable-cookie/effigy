#!/usr/bin/env bash
# Regression for effigy#1329: the vault-validation wrapper's root becomes HOME
# and TMPDIR, and a fixture home inside it must fit a minimal home plus an
# absolute `control.sock` in the 103-byte Unix socket budget. That caps the
# wrapper root at 84 bytes (103 - 13 for `/control.sock` - 6 for a minimal
# `/e1234` home). Under a long managed run root the old descriptive template
# name pushed the root over that cap, so every short-home fixture was refused
# at creation. This fixture runs the real wrapper under a managed root padded
# to the longest length whose minimal validation root still fits (75 bytes:
# 75 + `/e.XXXXXX` = 84), and again at the 74-byte boundary where no padding
# component fits at all, proving an actual socket bind, isolation, the Oxide
# pool pass-through, and cleanup on success and on failure in both cases.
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
boundary=74
made_root=
created_roots=()
cleanup_roots() {
  if [ "${#created_roots[@]}" -gt 0 ]; then
    rm -rf "${created_roots[@]}"
  fi
}
probe_file=
cleanup_probe() {
  if [ -n "$probe_file" ]; then
    rm -f "$probe_file"
  fi
}
boundary_ambient_root=
cleanup_boundary_ambient_root() {
  if [ -n "$boundary_ambient_root" ]; then
    rm -rf "$boundary_ambient_root"
  fi
}
trap 'cleanup_roots; cleanup_probe; cleanup_boundary_ambient_root' EXIT HUP INT TERM

# Set made_root to a managed root of at most `target_len` bytes: the ambient
# root itself when it is already within one byte of the target (a padding
# component cannot be zero bytes long), otherwise a fresh padded directory of
# exactly `target_len` bytes under it. Fails when the ambient root alone is
# over the target. A created root is recorded for the EXIT cleanup trap.
make_root() {
  made_root=
  local target_len=$1
  local ambient_len=${#run_tmpdir}
  if [ "$ambient_len" -gt "$target_len" ]; then
    return 1
  fi
  if [ "$target_len" -le $((ambient_len + 1)) ]; then
    made_root=$run_tmpdir
    return 0
  fi
  local filler_len=$((target_len - ambient_len - 1))
  local attempt=0
  local seed filler candidate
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
      made_root=$candidate
      created_roots+=("$candidate")
      return 0
    fi
  done
  return 1
}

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

# Run the wrapper probe under one managed root, on success and on failure.
check_wrapper() {
  local root=$1
  local label=$2
  local out status reported
  out=$(VAULT_LONG_ROOT="$root" VAULT_EXPECTED_POOL="fixture-pool-sentinel" \
    VAULT_REAL_HOME="$HOME" OXIDE_POOL="fixture-pool-sentinel" \
    TMPDIR="$root" bash "$wrapper" bash "$probe_file" 2>&1)
  status=$?
  if [ "$status" -ne 0 ]; then
    fail "$label: wrapper probe under $root exited $status: $out"
  else
    ok "$label: minimal short home binds control.sock under a ${#root}-byte managed root"
  fi
  reported=$(extract_root "$out")
  if [ -z "$reported" ]; then
    fail "$label: wrapper probe did not report its root"
  elif [ -e "$reported" ]; then
    fail "$label: validation root $reported survived a successful run"
  else
    ok "$label: validation root is removed after a successful run"
  fi

  out=$(TMPDIR="$root" bash "$wrapper" bash -c 'echo "VAULT_ROOT=$HOME"; exit 7' 2>&1)
  status=$?
  [ "$status" -eq 7 ] || fail "$label: wrapper turned a failing inner command into exit $status, expected 7"
  reported=$(extract_root "$out")
  if [ -z "$reported" ]; then
    fail "$label: failing wrapper run did not report its root"
  elif [ -e "$reported" ]; then
    fail "$label: validation root $reported survived a failing run"
  else
    ok "$label: validation root is removed after a failing run and its exit code survives"
  fi
}

main_len=0
if [ "$fails" -eq 0 ]; then
  if make_root "$target"; then
    if [ "${#made_root}" -eq "$boundary" ]; then
      check_wrapper "$made_root" "74-byte ambient root"
    else
      check_wrapper "$made_root" "padded root"
    fi
    main_len=${#made_root}
  elif [ "${#run_tmpdir}" -gt "$target" ]; then
    fail "managed TMPDIR $run_tmpdir is ${#run_tmpdir} bytes; even a minimal validation root exceeds the 84-byte budget"
    main_len=0
  else
    fail "could not create a padded managed root under $run_tmpdir"
    main_len=0
  fi
fi

# Re-run this fixture builder with a private, exact 74-byte ambient TMPDIR.
# The child enters make_root's zero-padding branch for the 75-byte target.
# VAULT_VALIDATION_TEST_REENTRY prevents it from spawning another child.
check_exact_74_byte_ambient_tmpdir() {
  if [ "${VAULT_VALIDATION_TEST_REENTRY:-}" = "1" ]; then
    return 0
  fi

  local ambient_len=${#run_tmpdir}
  local filler_len=$((boundary - ambient_len - 1))
  if [ "$filler_len" -lt 1 ]; then
    ok "private 74-byte ambient TMPDIR not formable inside a ${ambient_len}-byte ambient root; existing cases still run"
    return 0
  fi

  local attempt=0
  local filler candidate
  while [ "$attempt" -lt 100 ]; do
    attempt=$((attempt + 1))
    filler="a$$_${attempt}_${RANDOM}"
    while [ "${#filler}" -lt "$filler_len" ]; do
      filler="${filler}a"
    done
    filler=$(printf '%s' "$filler" | cut -c1-"$filler_len")
    candidate="$run_tmpdir/$filler"
    if mkdir "$candidate" 2>/dev/null; then
      boundary_ambient_root=$candidate
      break
    fi
  done

  if [ -z "$boundary_ambient_root" ]; then
    fail "could not create a private 74-byte ambient TMPDIR inside $run_tmpdir"
    return
  fi
  if [ "${#boundary_ambient_root}" -ne "$boundary" ]; then
    fail "private ambient TMPDIR is ${#boundary_ambient_root} bytes, expected $boundary"
    return
  fi

  local out status
  out=$(TMPDIR="$boundary_ambient_root" VAULT_VALIDATION_TEST_REENTRY=1 bash "$0" 2>&1)
  status=$?
  if [ "$status" -ne 0 ]; then
    fail "fixture builder with a 74-byte ambient TMPDIR exited $status: $out"
  elif [[ "$out" != *"74-byte ambient root"* ]]; then
    fail "fixture builder did not use its exact 74-byte ambient root: $out"
  else
    ok "fixture builder ran with an exact 74-byte ambient TMPDIR (zero-padding branch)"
  fi

  if [ -n "$(find "$boundary_ambient_root" -mindepth 1 -print -quit 2>/dev/null)" ]; then
    fail "fixture builder left files in its private 74-byte ambient TMPDIR"
  else
    ok "fixture builder cleaned its private 74-byte ambient TMPDIR"
  fi
}

if [ "$fails" -eq 0 ]; then
  check_exact_74_byte_ambient_tmpdir
fi

# The 74-byte boundary: the managed root is already one byte short of the
# padded target, so no padding component fits and the ambient root is used
# as-is (effigy#1347 review). Covered directly when the main root is not
# already at that length and a root of at most 74 bytes can be formed.
if [ "$fails" -eq 0 ] && [ "$main_len" != "$boundary" ]; then
  if make_root "$boundary"; then
    check_wrapper "$made_root" "boundary root"
  else
    ok "boundary root not formable from a ${#run_tmpdir}-byte ambient root; the padded scenario covers the wrapper"
  fi
fi

if [ "$fails" -ne 0 ]; then
  echo "$fails vault-validation check(s) failed" >&2
  exit 1
fi
echo "all vault-validation checks passed"
