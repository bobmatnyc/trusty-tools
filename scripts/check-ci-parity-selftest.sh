#!/usr/bin/env bash
#
# check-ci-parity-selftest.sh — fixtures for scripts/check-ci-parity.sh (#11486).
#
# Why: the pre-publish gate is only dispatched by hand, so a wrong verdict is
#   seen first on a release. These fixtures run on every PR instead.
# What: puts a stub `gh` on PATH that serves canned API pages (and applies the
#   real `--jq` filter), runs the gate once per case, and asserts the exit code
#   and the message. Covers the #11486 shape (shards done, run still in
#   progress), the self-run exclusion, and every fail-closed arm.
# Test: this file is the test; ci.yml `changes` job runs it.
#
# Usage: ./scripts/check-ci-parity-selftest.sh
# Exit: 0 when every case matches; 1 otherwise.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GATE="${REPO_ROOT}/scripts/check-ci-parity.sh"
WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT

mkdir -p "${WORK}/bin"
cat > "${WORK}/bin/gh" <<'STUB'
#!/usr/bin/env bash
# Stub: gh api [--paginate] <path> --jq <filter>. Serves ${FIX}/<key>.json.
path="" filter="."
while [ $# -gt 0 ]; do
  case "$1" in
    api|--paginate) ;;
    --jq) filter="$2"; shift ;;
    *) path="$1" ;;
  esac
  shift
done
case "${path}" in
  # Only a query for the gated commit is answered (#14243).
  */workflows/ci.yml/runs\?head_sha=abc\&*) key="runs" ;;
  */runs/*/jobs*) key="jobs-$(printf '%s' "${path}" | sed -E 's#.*/runs/([0-9]+)/jobs.*#\1#')" ;;
  *) echo "stub gh: unexpected path ${path}" >&2; exit 2 ;;
esac
if [ ! -f "${FIX}/${key}.json" ]; then
  echo "stub gh: HTTP 502 for ${path}" >&2
  exit 1
fi
jq -c "${filter}" "${FIX}/${key}.json"
STUB
chmod +x "${WORK}/bin/gh"

FAILURES=0
CASES=0

# run_case <label> <expected-exit> <expected-message-substring>
run_case() {
  CASES=$((CASES + 1))
  local out rc
  out="$(PATH="${WORK}/bin:${PATH}" FIX="${FIX}" SHA=abc GITHUB_REPOSITORY=o/r \
    SELF_RUN_ID=900 REQUIRE_WHOLE_RUN="${WHOLE:-false}" "${GATE}" 2>&1)"
  rc=$?
  if [ "${rc}" -eq "$2" ] && printf '%s' "${out}" | grep -qF -- "$3"; then
    printf '  ok   %-52s -> exit %s\n' "$1" "${rc}"
  else
    FAILURES=$((FAILURES + 1))
    echo "  FAIL: $1: expected exit $2 with '$3', got exit ${rc}:"
    printf '%s\n' "${out}" | sed 's/^/        /'
  fi
}

new_case() {
  FIX="${WORK}/$1"
  mkdir -p "${FIX}"
}
runs() { printf '{"workflow_runs":[%s]}\n' "$1" > "${FIX}/runs.json"; }
jobs() { printf '{"jobs":[%s]}\n' "$2" > "${FIX}/jobs-$1.json"; }
# run <id> <name> <status> <conclusion> [event JSON] [head_sha]
run() { printf '{"id":%s,"name":"%s","status":"%s","conclusion":%s,"event":%s,"head_sha":"%s"}' "$1" "$2" "$3" "$4" "${5:-\"workflow_dispatch\"}" "${6:-abc}"; }
job() { printf '{"name":"%s","status":"%s","conclusion":%s}' "$1" "$2" "$3"; }
REQ="Rust tests (pre-publish gate)"
# The other required jobs, all green; cases override one of them by name.
# others_green [skip-name]
others_green() {
  local out="" n
  for n in "Clippy" "MSRV check" "Format check"; do
    [ "${n}" = "${1:-}" ] && continue
    out="${out},$(job "${n}" completed '"success"')"
  done
  printf '%s' "${out}"
}
ALL_GREEN="$(job "${REQ}" completed '"success"')$(others_green)"

echo "check-ci-parity.sh"

# Name drift: every required job name in the gate must be a ci.yml `name:`.
CASES=$((CASES + 1))
names_out="$(sed -n 's/^REQUIRED_JOBS=(\(.*\))$/\1/p' "${GATE}" | grep -oE '"[^"]+"' | tr -d '"')"
if [ -z "${names_out}" ]; then
  FAILURES=$((FAILURES + 1))
  echo "  FAIL: could not read REQUIRED_JOBS from ${GATE}"
else
  drift=0
  while IFS= read -r n; do
    if ! grep -qxF "    name: ${n}" "${REPO_ROOT}/.github/workflows/ci.yml"; then
      FAILURES=$((FAILURES + 1))
      drift=1
      echo "  FAIL: required job '${n}' matches no 'name:' line in ci.yml"
    fi
  done <<< "${names_out}"
  [ "${drift}" -eq 0 ] && printf '  ok   %-52s -> %s\n' "required job names match ci.yml" "$(printf '%s' "${names_out}" | paste -sd ',' -)"
fi

# #11486: required jobs done, rustdoc and the roll-up still running -> green.
new_case early
runs "$(run 1 CI in_progress null)"
jobs 1 "${ALL_GREEN},$(job "Rustdoc intra-doc links" in_progress null),$(job "CI gate" queued null)"
run_case "required jobs green, run still in progress" 0 "OK — 1 green"

# #11486 AC1: this workflow's own run is never counted, even if it is named CI.
new_case self
runs "$(run 900 CI in_progress null),$(run 1 CI completed '"success"')"
jobs 1 "${ALL_GREEN}"
run_case "own run excluded" 0 "OK — 1 green"

new_case self-only
runs "$(run 900 CI in_progress null)"
run_case "own run is the only run -> none" 1 "No CI workflow run exists"

new_case none
runs ""
run_case "no run" 1 "No CI workflow run exists"

new_case not-ci
runs "$(run 1 "Pre-publish gate" completed '"success"')"
jobs 1 "${ALL_GREEN}"
run_case "run not named CI is rejected" 1 "No CI workflow run exists"

new_case pending
runs "$(run 1 CI in_progress null)"
jobs 1 "$(job "${REQ}" in_progress null)$(others_green)"
run_case "test job still running" 1 "dispatched too early"

new_case clippy-running
runs "$(run 1 CI in_progress null)"
jobs 1 "$(job "${REQ}" completed '"success"')$(others_green Clippy),$(job Clippy in_progress null)"
run_case "Clippy still running" 1 "Clippy=pending"

new_case msrv-red
runs "$(run 1 CI completed '"failure"')"
jobs 1 "$(job "${REQ}" completed '"success"')$(others_green "MSRV check"),$(job "MSRV check" completed '"failure"')"
run_case "MSRV red" 1 "MSRV check=failure"

new_case not-created
runs "$(run 1 CI queued null)"
jobs 1 ""
run_case "required jobs not created yet" 1 "dispatched too early"

new_case missing
runs "$(run 1 CI completed '"success"')"
jobs 1 "$(job "${REQ}" completed '"success"')$(others_green "MSRV check")"
run_case "required job missing from finished run" 1 "MSRV check=absent"

new_case skipped
runs "$(run 1 CI completed '"success"')"
jobs 1 "$(job "${REQ}" completed '"skipped"')$(others_green)"
run_case "required job skipped" 1 "=skipped"

# #14170: a push to main skips the full tests; only a full run on the same
# commit, a dispatch or the nightly, lets it through.
new_case push-only
runs "$(run 1 CI completed '"success"')"
jobs 1 "$(job "${REQ}" completed '"skipped"')$(others_green),$(job "CI gate" completed '"success"')"
run_case "green push run without the full tests" 1 "gh workflow run ci.yml --ref"

new_case push-then-dispatch
runs "$(run 1 CI completed '"success"' '"push"'),$(run 2 CI completed '"success"')"
jobs 1 "$(job "${REQ}" completed '"skipped"')$(others_green)"
jobs 2 "${ALL_GREEN}"
run_case "push run plus green dispatch on the commit" 0 "OK — 1 green"

new_case push-then-red-dispatch
runs "$(run 1 CI completed '"success"'),$(run 2 CI completed '"failure"')"
jobs 1 "$(job "${REQ}" completed '"skipped"')$(others_green)"
jobs 2 "$(job "${REQ}" completed '"failure"')$(others_green)"
run_case "push run plus red dispatch on the commit" 1 "red job(s)"

new_case cancelled
runs "$(run 1 CI completed '"cancelled"')"
jobs 1 "$(job "${REQ}" completed '"cancelled"')$(others_green)"
run_case "required job cancelled" 1 "red job(s)"

new_case other-red
runs "$(run 1 CI in_progress null)"
jobs 1 "${ALL_GREEN},$(job "Docs build" completed '"failure"')"
run_case "required green but another job red" 1 "Docs build=failure"

new_case rerun
runs "$(run 1 CI completed '"failure"'),$(run 2 CI completed '"success"')"
jobs 1 "$(job "${REQ}" completed '"failure"')$(others_green)"
jobs 2 "${ALL_GREEN}"
run_case "red run plus green re-run" 0 "OK — 1 green"

new_case runs-api-down
run_case "run list unreadable" 1 "cannot count"

new_case jobs-api-down
runs "$(run 1 CI completed '"success"')"
run_case "job list unreadable" 1 "cannot count"

# #14243: what content-release.yml asks. The whole run must be done and green,
# and every state that is not that stops.
echo "check-ci-parity.sh, REQUIRE_WHOLE_RUN=true (#14243)"
WHOLE=true

new_case whole-green
runs "$(run 1 CI completed '"success"')"
jobs 1 "${ALL_GREEN}"
run_case "whole run green" 0 "OK — 1 green"

FIX="${WORK}/early"
run_case "required jobs green, run still in progress" 1 "the run is in_progress, not completed"

new_case whole-cancelled
runs "$(run 1 CI completed '"cancelled"')"
jobs 1 "${ALL_GREEN}"
run_case "run cancelled after its required jobs" 1 "the run concluded cancelled"

FIX="${WORK}/push-only"
run_case "green push run without the shards" 1 "Rust tests (pre-publish gate)=skipped"
FIX="${WORK}/other-red"
run_case "another job red" 1 "Docs build=failure"
FIX="${WORK}/none"
run_case "no run for this commit" 1 "No CI workflow run exists for abc"
FIX="${WORK}/runs-api-down"
run_case "run list unreadable" 1 "cannot count"
FIX="${WORK}/jobs-api-down"
run_case "job list unreadable" 1 "jobs for CI run 1 at abc"

new_case bad-json
echo '<html>' > "${FIX}/runs.json"
run_case "run list is not JSON" 1 "cannot count"

new_case no-list
echo '{"message":"ok"}' > "${FIX}/runs.json"
run_case "run list has no runs field" 1 "cannot count"

# #14243: a pull_request or merge-queue run may run another ci.yml, on another
# tree, under the head_sha of a commit on main.
for event in '"pull_request"' '"merge_group"' '"dynamic"' null; do
  new_case "event-${event//\"/}"
  runs "$(run 1 CI completed '"success"' "${event}")"
  jobs 1 "${ALL_GREEN}"
  run_case "green run of event ${event}" 1 "No CI workflow run exists for abc"
done
new_case event-both
runs "$(run 1 CI completed '"success"' '"pull_request"'),$(run 2 CI completed '"success"' '"schedule"')"
jobs 1 "$(job "${REQ}" completed '"failure"')"
jobs 2 "${ALL_GREEN}"
run_case "nightly run counts, pull_request run is ignored" 0 "OK — 1 green"
new_case event-push
runs "$(run 1 CI completed '"success"' '"push"')"
jobs 1 "${ALL_GREEN}"
run_case "push run with every shard counts" 0 "OK — 1 green"

new_case other-commit
runs "$(run 1 CI completed '"success"' '"workflow_dispatch"' def)"
jobs 1 "${ALL_GREEN}"
run_case "green run of another commit" 1 "No CI workflow run exists for abc"

FIX="${WORK}/pending"
run_case "pending: names the commit" 1 "CI for abc has not finished"
FIX="${WORK}/msrv-red"
run_case "red: names the commit" 1 "No CI run for abc has every required job green"

# A PATH with every tool the gate uses except gh.
new_case no-gh
runs "$(run 1 CI completed '"success"')"
jobs 1 "${ALL_GREEN}"
mkdir -p "${WORK}/nogh"
for tool in bash env jq paste grep sed dirname git; do ln -s "$(command -v "${tool}")" "${WORK}/nogh/${tool}"; done
CASES=$((CASES + 1))
out="$(PATH="${WORK}/nogh" SHA=abc GITHUB_REPOSITORY=o/r REQUIRE_WHOLE_RUN=true "${GATE}" 2>&1)"
rc=$?
if [ "${rc}" -eq 1 ] && printf '%s' "${out}" | grep -qF "cannot count"; then
  printf '  ok   %-52s -> exit %s\n' "gh is missing" "${rc}"
else
  FAILURES=$((FAILURES + 1))
  echo "  FAIL: gh is missing: expected exit 1 with 'cannot count', got exit ${rc}: ${out}"
fi

echo
if [ "${FAILURES}" -gt 0 ]; then
  echo "check-ci-parity-selftest: ${FAILURES} of ${CASES} case(s) FAILED"
  exit 1
fi
echo "check-ci-parity-selftest: all ${CASES} cases passed"
