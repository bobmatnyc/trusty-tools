#!/usr/bin/env bash
#
# check-ci-parity.sh — the pre-publish gate's "green CI for this exact commit"
# check (pre-publish.yml, job `ci-parity`). See #11486, #9626.
#
# Why: the gate used to read the whole CI run's `status`. That run stays
#   `in_progress` for minutes after the test shards finish (rustdoc links,
#   the `CI gate` roll-up, the red-main notifier), so a dispatch made once the
#   shards settled still failed "dispatched too early" (run 44365083664).
# What: lists the ci.yml runs for SHA, excluding this workflow's own run
#   (SELF_RUN_ID), and reads their jobs. A run counts green when every job in
#   REQUIRED_JOBS concluded `success` and no other job concluded red. The list
#   holds the CI jobs pre-publish does not re-run itself (tests, clippy, MSRV,
#   fmt); never "CI gate", which would bring the #11486 wait back. Fails
#   closed: an API read that fails, no run, a pending, missing, skipped or
#   cancelled required job, or any red job is a failure. Jobs still running
#   that are not required are listed as a warning, not waited on.
#   #14170: a push to main skips the full tests, so a push run alone never
#   passes here. A nightly run or a dispatch on SHA does.
#   #14243: only push, workflow_dispatch and schedule runs count. They run the
#   ci.yml of SHA on the tree of SHA; a pull_request or merge_group run may not.
#   #14243: REQUIRE_WHOLE_RUN=true (content-release.yml) also requires the run
#   itself to be completed with conclusion `success`; a running job is pending.
# Test: scripts/check-ci-parity-selftest.sh
#
# Usage: SHA=<sha> GITHUB_REPOSITORY=<owner/repo> [SELF_RUN_ID=<id>] \
#          [REQUIRE_WHOLE_RUN=true] ./scripts/check-ci-parity.sh
# Exit: 0 green; 1 anything else.

set -uo pipefail
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$(dirname "${BASH_SOURCE[0]}")" || exit 2 # #14249

# Exact ci.yml job `name:` values; the selftest fails if one drifts.
REQUIRED_JOBS=("Rust tests (pre-publish gate)" "Clippy" "MSRV check" "Format check")
REQUIRED_JSON="$(printf '%s\n' "${REQUIRED_JOBS[@]}" | jq -R . | jq -s -c .)"
REQUIRED_LABEL="$(printf '%s\n' "${REQUIRED_JOBS[@]}" | paste -sd ',' -)"
: "${SHA:?SHA is required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
SELF_RUN_ID="${SELF_RUN_ID:-${GITHUB_RUN_ID:-0}}"
REQUIRE_WHOLE_RUN="${REQUIRE_WHOLE_RUN:-false}"
DISPATCH_HINT="A push to main does not run the full tests: dispatch CI on this exact commit (gh workflow run ci.yml --ref <branch or tag at ${SHA}>), wait for it, then re-run. See docs/reference/release-workflow.md, step 4a."

die() {
  echo "::error::$*"
  exit 1
}

echo "Looking for a CI workflow run against ${SHA} (excluding run ${SELF_RUN_ID})"

# #9626: scoped to ci.yml; a repo-wide list missed the CI run on release SHAs.
if ! raw="$(gh api --paginate \
  "repos/${GITHUB_REPOSITORY}/actions/workflows/ci.yml/runs?head_sha=${SHA}&per_page=100" \
  --jq '.workflow_runs[] | {id, name, event, head_sha, status, conclusion}')"; then
  die "Could not list CI runs for ${SHA}; the gate cannot count, so it fails."
fi
# #11486: never count this workflow's own run. #14243: nor a run of another
# commit, should the answer hold one in spite of the head_sha query.
if ! runs="$(printf '%s' "${raw}" | jq -s --argjson self "${SELF_RUN_ID}" --arg sha "${SHA}" \
  '[.[] | select(.head_sha == $sha and .name == "CI" and .id != $self and (.event | IN("push", "workflow_dispatch", "schedule")))]')"; then
  die "Could not parse the CI run list for ${SHA}; the gate cannot count, so it fails."
fi
echo "CI runs for this SHA: ${runs}"

count="$(printf '%s' "${runs}" | jq 'length')"
if [ "${count}" -eq 0 ]; then
  die "No CI workflow run exists for ${SHA} (only push, dispatch and nightly runs count). The nextest shards have never executed against this tree, so nothing here can claim they passed. ${DISPATCH_HINT}"
fi

green=0
pending=0
red=0
for id in $(printf '%s' "${runs}" | jq -r '.[].id'); do
  run_status="$(printf '%s' "${runs}" | jq -r --argjson id "${id}" '.[] | select(.id == $id) | .status')"
  run_conclusion="$(printf '%s' "${runs}" | jq -r --argjson id "${id}" '.[] | select(.id == $id) | .conclusion')"
  if ! jobs_raw="$(gh api --paginate \
    "repos/${GITHUB_REPOSITORY}/actions/runs/${id}/jobs?per_page=100" \
    --jq '.jobs[] | {name, status, conclusion}')"; then
    die "Could not list jobs for CI run ${id} at ${SHA}; the gate cannot count, so it fails."
  fi
  if ! jobs="$(printf '%s' "${jobs_raw}" | jq -s '.')"; then
    die "Could not parse jobs for CI run ${id} at ${SHA}; the gate cannot count, so it fails."
  fi

  bad="$(printf '%s' "${jobs}" | jq -r '[.[] | select(.status == "completed"
      and (.conclusion | IN("failure", "cancelled", "timed_out", "startup_failure", "action_required")))
      | "\(.name)=\(.conclusion)"] | join(", ")')"
  # Per required job: success | pending | absent | <conclusions>.
  states="$(printf '%s' "${jobs}" | jq -r --argjson req "${REQUIRED_JSON}" '
    . as $jobs | $req[] | . as $n | [$jobs[] | select(.name == $n)]
    | if length == 0 then "absent"
      elif any(.[]; .status == "completed" and .conclusion == "success") then "success"
      elif any(.[]; .status != "completed") then "pending"
      else (map(.conclusion // "none") | join(",")) end
    | "\($n)=\(.)"')"
  waiting="$(printf '%s\n' "${states}" | grep -E '=(pending)$' || true)"
  if [ "${run_status}" != "completed" ]; then
    waiting="${waiting}$(printf '%s\n' "${states}" | grep -E '=absent$' || true)"
  fi
  failed="$(printf '%s\n' "${states}" | grep -vE '=(success|pending)$' || true)"
  if [ "${run_status}" != "completed" ]; then
    failed="$(printf '%s\n' "${failed}" | grep -vE '=absent$' || true)"
  fi
  running="$(printf '%s' "${jobs}" | jq -r --argjson req "${REQUIRED_JSON}" \
    '[.[] | select(.status != "completed" and (.name | IN($req[]) | not)) | .name] | join(", ")')"

  if [ -n "${bad}" ]; then
    echo "::error::CI run ${id}: red job(s): ${bad}"
    red=$((red + 1))
  elif [ -n "${failed}" ]; then
    echo "::error::CI run ${id} (run ${run_status}): required job(s) not green: $(printf '%s' "${failed}" | paste -sd ';' -). A missing, skipped or cancelled required job proves nothing."
    red=$((red + 1))
  elif [ -n "${waiting}" ]; then
    echo "CI run ${id}: required job(s) not finished: $(printf '%s' "${waiting}" | paste -sd ';' -)"
    pending=$((pending + 1))
  # #14243: a content release needs the whole run, not only the required jobs.
  elif [ "${REQUIRE_WHOLE_RUN}" = "true" ] && [ "${run_status}" != "completed" ]; then
    echo "CI run ${id}: the run is ${run_status}, not completed: ${running:-no job listed}"
    pending=$((pending + 1))
  elif [ "${REQUIRE_WHOLE_RUN}" = "true" ] && [ "${run_conclusion}" != "success" ]; then
    echo "::error::CI run ${id}: the run concluded ${run_conclusion}, not success"
    red=$((red + 1))
  else
    echo "CI run ${id}: every required job succeeded (${REQUIRED_LABEL})"
    if [ -n "${running}" ]; then
      echo "::warning::CI run ${id}: not waited on, still running: ${running}"
    fi
    green=$((green + 1))
  fi
done

if [ "${green}" -gt 0 ]; then
  echo "OK — ${green} green CI run(s) for ${SHA}"
  exit 0
fi
if [ "${pending}" -gt 0 ]; then
  die "CI for ${SHA} has not finished its required jobs (${REQUIRED_LABEL})$([ "${REQUIRE_WHOLE_RUN}" != "true" ] || echo ", or the rest of the run") — ${pending} run(s) still pending. This gate is dispatched too early; wait for them to settle, then re-run. Nothing here is red, but nothing has been proved either."
fi
die "No CI run for ${SHA} has every required job green (${REQUIRED_LABEL}) (${red} red). A release gate cannot pass over a red CI. ${DISPATCH_HINT}"
