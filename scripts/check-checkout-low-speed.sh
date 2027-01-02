#!/usr/bin/env bash
#
# check-checkout-low-speed.sh — every workflow behind a required check on
# `main` sets git's low-speed abort in its workflow-level `env:` (issue #14590).
#
# Why: `actions/checkout` can hang in a silent `git fetch` until the job limit
#   (10 to 60 min) cancels it. GIT_HTTP_LOW_SPEED_LIMIT=1000 with
#   GIT_HTTP_LOW_SPEED_TIME=60 aborts such a fetch in 60 s, and checkout then
#   retries it (forced-stall trial, run 53049271886). The guard only works in
#   the workflows that carry it, so a dropped or overridden line must fail CI.
# What: for each file in REQUIRED_WORKFLOWS, asserts the top-level `env:` block
#   holds `GIT_HTTP_LOW_SPEED_LIMIT: "1000"` and `GIT_HTTP_LOW_SPEED_TIME: "60"`,
#   and that the file sets neither variable anywhere else (a job or step `env:`
#   would override it). A missing file fails too.
#   REQUIRED_WORKFLOWS is the one copy of the list. It mirrors the required
#   status checks on `main`; re-derive it from
#   `gh api repos/bobmatnyc/trusty-tools/branches/main/protection` when a
#   required context is added.
#
# Usage: bash scripts/check-checkout-low-speed.sh
# Env: CHECKOUT_LOW_SPEED_WORKFLOWS_DIR overrides the directory read (fixtures).
# Exit: 0 when every listed workflow carries both values; 1 otherwise, naming
#   each file and the missing line.
# Test: scripts/check-ci-helpers-selftest.sh (`check-checkout-low-speed:` cases)
#   runs it on the live repo and on mutated copies that must fail.

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
WORKFLOWS_DIR="${CHECKOUT_LOW_SPEED_WORKFLOWS_DIR:-${REPO_ROOT}/.github/workflows}"

# Workflow file -> the required context it produces, for the failure message.
REQUIRED_WORKFLOWS=(
  "ci.yml|CI gate"
  "line-cap.yml|500-line file-size cap"
  "version-parity.yml|PR version bump vs crates.io (issue #4421)"
  "test-pointers.yml|Doc-comment pointer lint (Why/What/Test)"
  "generation-artifact-lint.yml|No leaked AI-generation / tool-call artifacts"
  "capabilities-drift.yml|tm-capabilities generated-skill drift check"
  "bundle-pr-current.yml|Architect bundle PR is current with main"
  "architect-bundle-meta.yml|Architect bundle history/provenance check"
)

EXPECTED=(
  'GIT_HTTP_LOW_SPEED_LIMIT: "1000"'
  'GIT_HTTP_LOW_SPEED_TIME: "60"'
)

# Prints the body of the top-level `env:` block: from `env:` to the next
# unindented, non-comment line.
top_env_block() {
  awk '
    /^env:[[:space:]]*$/ { inside = 1; next }
    inside && /^[^[:space:]#]/ { inside = 0 }
    inside { print }
  ' "$1"
}

status=0
for entry in "${REQUIRED_WORKFLOWS[@]}"; do
  file="${entry%%|*}"
  context="${entry#*|}"
  path="${WORKFLOWS_DIR}/${file}"
  if [ ! -f "${path}" ]; then
    echo "FAIL: ${file} (required check '${context}') is missing" >&2
    status=1
    continue
  fi
  block="$(top_env_block "${path}")"
  for line in "${EXPECTED[@]}"; do
    if ! grep -qxF "  ${line}" <<<"${block}"; then
      echo "FAIL: ${file} (required check '${context}'): workflow-level env: lacks '${line}'" >&2
      status=1
    fi
  done
  total="$(grep -cE '^[[:space:]]*GIT_HTTP_LOW_SPEED_(LIMIT|TIME)[[:space:]]*:' "${path}" || true)"
  if [ "${total}" -gt 2 ]; then
    echo "FAIL: ${file}: sets GIT_HTTP_LOW_SPEED_* ${total} times; only the workflow-level env: may set them" >&2
    status=1
  fi
done

if [ "${status}" -eq 0 ]; then
  echo "check-checkout-low-speed: all ${#REQUIRED_WORKFLOWS[@]} required workflows set the low-speed abort"
fi
exit "${status}"
