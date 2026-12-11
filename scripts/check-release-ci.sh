#!/bin/sh

# The release's hosted CI gate: exactly one `workflow_dispatch` run of each
# hosted CI workflow, `ci.yml` and `ci-macos.yml`, for the exact candidate.
#
# A gate is an ordinary repo task, so the runner tells it which commit to
# prove (`EFFIGY_RELEASE_COMMIT`, contract 054 §3). Run by hand, the work
# tree's HEAD is that commit. A work tree that moved away from the candidate
# refuses: proving another commit's CI would attach that evidence to this
# candidate.
#
# Never the newest run on the ref: a sibling dispatch — another branch's
# promotion, an operator's re-dispatch, a re-run — is a different run, and
# accepting it would certify a workflow this release did not start. Zero or
# several matches refuse and name the candidates, so the operator dispatches
# once and re-runs the gate.

set -eu

head_sha="$(git rev-parse HEAD)"
candidate_sha="${EFFIGY_RELEASE_COMMIT:-$head_sha}"
if [ "$head_sha" != "$candidate_sha" ]; then
  echo "release blocked: the work tree HEAD is $head_sha, not release candidate $candidate_sha" >&2
  echo "check out the candidate commit before running this gate" >&2
  exit 1
fi
# One line per run: "<databaseId> <headSha> <status> <conclusion>-or-dash <url>".
# `--commit` and `--event` already narrow the query; the gate re-checks the SHA.
verify_workflow() {
  workflow="$1"
  runs="$(
    gh run list \
      --workflow "$workflow" \
      --branch main \
      --commit "$candidate_sha" \
      --event workflow_dispatch \
      --limit 20 \
      --json databaseId,headSha,status,conclusion,url \
      --jq '.[] | "\(.databaseId) \(.headSha) \(.status) \(if (.conclusion // "") == "" then "-" else .conclusion end) \(.url)"'
  )"

  if [ -z "$runs" ]; then
    echo "release blocked: no workflow_dispatch run of $workflow exists for candidate commit $candidate_sha" >&2
    echo "dispatch $workflow on main for this exact commit, wait for success, then retry" >&2
    return 1
  fi

  count="$(printf '%s\n' "$runs" | wc -l | tr -d ' ')"
  if [ "$count" -ne 1 ]; then
    echo "release blocked: $count workflow_dispatch runs of $workflow exist for candidate commit $candidate_sha, so this release cannot tell which run it started" >&2
    echo "candidate runs:" >&2
    printf '%s\n' "$runs" | while read -r run_id run_sha run_status run_conclusion run_url; do
      printf '  run #%s %s (%s/%s)\n' "$run_id" "$run_url" "$run_status" "$run_conclusion" >&2
    done
    echo "wait for the other dispatch to finish, or re-dispatch once and retry when only this release's run is live" >&2
    return 1
  fi

  # The fields carry no spaces, so word splitting reads them back.
  # shellcheck disable=SC2086
  set -- $runs
  run_id="$1"
  run_sha="$2"
  run_status="$3"
  run_conclusion="$4"
  run_url="$5"

  if [ "$run_sha" != "$candidate_sha" ]; then
    echo "release blocked: hosted CI run #$run_id is for commit $run_sha, not candidate commit $candidate_sha (workflow $workflow)" >&2
    return 1
  fi
  if [ "$run_status" != "completed" ]; then
    if { [ "$run_status" = queued ] || [ "$run_status" = in_progress ]; } && [ "${EFFIGY_RELEASE_NO_WAIT:-0}" != 1 ]; then
      echo "waiting for $workflow run #$run_id ($run_url)" >&2
      if gh run watch "$run_id" --exit-status; then
        echo "$workflow is green for candidate commit $candidate_sha (run #$run_id $run_url)"
        return 0
      fi
      echo "release blocked: hosted CI run #$run_id of $workflow did not complete successfully" >&2
      return 1
    fi
    echo "release blocked: hosted CI run #$run_id of $workflow for candidate commit $candidate_sha is $run_status, not completed" >&2
    echo "wait for $run_url, then retry" >&2
    return 1
  fi
  if [ "$run_conclusion" != "success" ]; then
    echo "release blocked: hosted CI run #$run_id of $workflow for candidate commit $candidate_sha concluded $run_conclusion" >&2
    return 1
  fi

  echo "$workflow is green for candidate commit $candidate_sha (run #$run_id $run_url)"
}

verify_workflow ci.yml
verify_workflow ci-macos.yml
