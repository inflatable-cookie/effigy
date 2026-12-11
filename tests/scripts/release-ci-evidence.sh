#!/usr/bin/env bash
# Failure-path proofs for scripts/check-release-ci.sh, the hosted-CI evidence
# verifier release publication gates on, and for the wiring that makes
# release-binaries.yml invoke it fail-closed with the validated tag commit.
# `gh` is stubbed on PATH and every repository lives in one mktemp directory
# under TMPDIR; no real checkout is written and no network is touched.
set -euo pipefail
export LC_ALL=C

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)
verifier="$repo_root/scripts/check-release-ci.sh"
workflow="$repo_root/.github/workflows/release-binaries.yml"
tmp_root=$(mktemp -d "${TMPDIR:-/tmp}/effigy-release-ci-evidence.XXXXXX")
trap 'rm -rf "$tmp_root"' EXIT

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

# The workflow must run the real verifier with the tag commit the validate
# step proved, must not swallow its failure, and must block the binary
# builds behind it. The duplicated test jobs stay gone: this evidence is
# their replacement, so a re-added job would silently resurrect the cost.
grep -Fq 'name: Verify hosted CI evidence for tag commit' "$workflow" ||
  fail 'release workflow has no hosted-CI evidence step in gates'
grep -Fq 'run: sh scripts/check-release-ci.sh' "$workflow" ||
  fail 'gates does not run the real CI evidence verifier'
grep -Fq 'EFFIGY_RELEASE_COMMIT: ${{ steps.validate.outputs.tag_commit }}' "$workflow" ||
  fail 'evidence step is not bound to the validated tag commit'
grep -Fq 'echo "tag_commit=$tag_commit" >> "$GITHUB_OUTPUT"' "$workflow" ||
  fail 'validate step does not export the tag commit the evidence step consumes'
grep -Fq 'GH_TOKEN: ${{ github.token }}' "$workflow" ||
  fail 'evidence step has no token to query hosted runs'
grep -Fq 'actions: read' "$workflow" ||
  fail 'workflow does not grant actions: read for gh run list'
grep -Fq 'needs: [gates]' "$workflow" ||
  fail 'build does not depend solely on the evidence-checking gates job'
if grep -Fq 'continue-on-error' "$workflow"; then
  fail 'release workflow swallows a step failure with continue-on-error'
fi
if grep -Eq '^  (test|shared-process|managed-lifecycle):$' "$workflow"; then
  fail 'release workflow re-runs a duplicated test job instead of trusting CI evidence'
fi

# Stub `gh`: dispatch on --workflow and emit one canned scenario per
# workflow, selected by GH_STUB_CI / GH_STUB_MACOS. Output lines match what
# the verifier's `--jq` projection produces from real `gh run list` JSON:
# "<databaseId> <headSha> <status> <conclusion-or-dash> <url>".
stub_bin="$tmp_root/bin"
mkdir -p "$stub_bin"
cat > "$stub_bin/gh" <<'STUB'
#!/bin/sh
workflow=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--workflow" ]; then workflow="$arg"; fi
  prev="$arg"
done
case "$workflow" in
  ci.yml) mode="${GH_STUB_CI:-green}" ;;
  ci-macos.yml) mode="${GH_STUB_MACOS:-green}" ;;
  *)
    echo "stub gh: unexpected workflow $workflow" >&2
    exit 9
    ;;
esac
wrong_sha="0000000000000000000000000000000000000000"
case "$mode" in
  green)
    printf '111 %s completed success https://example.test/run/111\n' "$GH_STUB_SHA"
    ;;
  failed)
    printf '111 %s completed failure https://example.test/run/111\n' "$GH_STUB_SHA"
    ;;
  pending)
    printf '111 %s in_progress - https://example.test/run/111\n' "$GH_STUB_SHA"
    ;;
  wrongsha)
    printf '111 %s completed success https://example.test/run/111\n' "$wrong_sha"
    ;;
  missing)
    ;;
  multiple)
    printf '111 %s completed success https://example.test/run/111\n' "$GH_STUB_SHA"
    printf '112 %s completed success https://example.test/run/112\n' "$GH_STUB_SHA"
    ;;
  apierr)
    echo "stub gh: simulated API failure" >&2
    exit 1
    ;;
  *)
    echo "stub gh: unknown mode $mode" >&2
    exit 9
    ;;
esac
STUB
chmod +x "$stub_bin/gh"

git_fx() {
  git -c user.name=fixture -c user.email=fixture@example.invalid -c commit.gpgsign=false "$@"
}

repo_dir="$tmp_root/repo"
mkdir -p "$repo_dir"
git_fx -C "$repo_dir" init -q -b main
printf 'fixture\n' > "$repo_dir/fixture.txt"
git_fx -C "$repo_dir" add fixture.txt
git_fx -C "$repo_dir" commit -q -m fixture
candidate_sha=$(git_fx -C "$repo_dir" rev-parse HEAD)
wrong_sha="0000000000000000000000000000000000000000"

# $1 = ci.yml stub mode, $2 = ci-macos.yml stub mode,
# $3 = candidate to bind (defaults to the fixture HEAD).
verify() {
  (
    cd "$repo_dir"
    GH_STUB_SHA="$candidate_sha" \
    GH_STUB_CI="$1" GH_STUB_MACOS="$2" \
    EFFIGY_RELEASE_COMMIT="${3:-$candidate_sha}" \
    PATH="$stub_bin:$PATH" \
    sh "$verifier"
  )
}

expect_blocked() {
  local label="$1"
  shift
  local log="$tmp_root/$label.log"
  if "$@" >"$log" 2>&1; then
    fail "$label unexpectedly passed"
  fi
  grep -Fq 'release blocked' "$log" ||
    fail "$label refused without naming the block"
}

# Green evidence for both workflows passes and names each workflow.
green_output=$(verify green green 2>&1) ||
  fail "green evidence was refused: $green_output"
printf '%s\n' "$green_output" | grep -Fq 'ci.yml is green for candidate commit' ||
  fail 'green run does not confirm ci.yml'
printf '%s\n' "$green_output" | grep -Fq 'ci-macos.yml is green for candidate commit' ||
  fail 'green run does not confirm ci-macos.yml'

expect_blocked failed-ci verify failed green
expect_blocked failed-macos verify green failed
expect_blocked missing-ci verify missing green
expect_blocked missing-macos verify green missing
expect_blocked pending-ci verify pending green
expect_blocked wrongsha-ci verify wrongsha green
expect_blocked multiple-ci verify multiple green
expect_blocked moved-tree verify green green "$wrong_sha"

# An API failure must propagate as a refusal, never as a pass.
api_log="$tmp_root/apierr.log"
if verify apierr green >"$api_log" 2>&1; then
  fail 'gh API failure unexpectedly passed'
fi
grep -Fq 'simulated API failure' "$api_log" ||
  fail 'gh API failure did not reach the operator'

printf 'release-ci-evidence: all verifier and workflow wiring checks passed\n'
