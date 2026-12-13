#!/usr/bin/env bash
# Keep host state and ad-hoc temporary fixtures inside one owned directory.
set -euo pipefail
# An explicit template: macOS `mktemp -d` without one ignores TMPDIR.
# The name is the shortest useful one (`e.XXXXXX`, the shell form of the
# test-support minimal `e` prefix): this root becomes HOME and TMPDIR, and a
# fixture home inside it must still fit its absolute `control.sock` in the
# 103-byte socket budget, which caps the root at 84 bytes. A managed run root
# is already long, so a descriptive template name alone pushed the root over
# that cap and every short-home fixture was refused at creation (effigy#1329).
vault_validation_root="$(mktemp -d "${TMPDIR:-/tmp}/e.XXXXXX")"
trap 'rm -rf "$vault_validation_root"' EXIT
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$vault_validation_root"
export TMPDIR="$vault_validation_root"
"$@"
