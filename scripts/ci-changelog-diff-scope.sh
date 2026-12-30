#!/usr/bin/env bash
#
# ci-changelog-diff-scope.sh — do the changelog job's diff gates have a diff to
# read on this run (#14170)?
#
# Why: a release may dispatch ci.yml on a branch that points at a commit main
#   already contains. The diff against main is then empty by definition, and the
#   scan floor in check_changelog_fragment.sh and `check_content.py bump`
#   refuses it, so a full green run could not end green.
# What: prints `run_diff_gates=false` only when the event is workflow_dispatch
#   and git proves that HEAD is contained in BASE. Every other event, and every
#   answer git cannot give (missing ref, shallow history, git error), prints
#   `run_diff_gates=true`. The gates and their scan floor are unchanged.
# Test: scripts/ci-gate-selftest.sh (`changelog diff scope:` cases)
#
# Usage: EVENT_NAME=<event> [BASE=origin/main] scripts/ci-changelog-diff-scope.sh
# Exit: 0; the answer is in the output, and in $GITHUB_OUTPUT when that is set.

set -uo pipefail

BASE="${BASE:-origin/main}"

answer() {
  echo "changelog diff gates: $2" >&2
  echo "run_diff_gates=$1"
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    echo "run_diff_gates=$1" >> "$GITHUB_OUTPUT"
  fi
  exit 0
}

[ "${EVENT_NAME:-}" = "workflow_dispatch" ] ||
  answer true "run: event '${EVENT_NAME:-unset}' is not workflow_dispatch"
[ "$(git rev-parse --is-shallow-repository 2>/dev/null)" = "false" ] ||
  answer true "run: shallow or unreadable history, containment in ${BASE} is unknown"

git merge-base --is-ancestor HEAD "$BASE"
case $? in
  0) answer false "skipped: HEAD is already contained in ${BASE}, so there is no diff to check" ;;
  1) answer true "run: HEAD is not contained in ${BASE}" ;;
  *) answer true "run: git cannot compare HEAD with ${BASE}" ;;
esac
