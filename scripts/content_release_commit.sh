#!/usr/bin/env bash
#
# content_release_commit.sh — which commit content-release.yml releases (#14243).
#
# Why: a content release may name an older commit whose CI already passed, so
#   merges need not stop while CI runs on main's tip. That commit must not bring
#   its own, older gate scripts.
# What: COMMIT empty: the commit is GITHUB_SHA and the checkout stays as it is.
#   COMMIT set: refuses anything but a full lowercase 40-character sha, before any
#   other use; refuses a run off main, a shallow clone, and a commit that was never
#   main's tip (first-parent history, so a commit from inside a merged PR, with
#   its own ci.yml, does not count). Then replaces content/, and only content/,
#   with that commit's tree. scripts/ stays main's, so main's gates and packager
#   judge that content. Warns when workflow files differ, see below. Writes `sha=<commit>` to GITHUB_OUTPUT last.
# Test: scripts/check-release-evidence-selftest.sh
#
# Usage: COMMIT=<sha or empty> GITHUB_SHA=.. GITHUB_REF=.. GITHUB_OUTPUT=.. \
#          ./scripts/content_release_commit.sh      # in a full, clean checkout
#   It rewrites content/ in the current checkout: a CI step, not a local tool.
# Exit: 0 commit resolved; 1 anything else.

set -euo pipefail
export LC_ALL=C # a-f must not match capitals

die() {
  echo "::error::$*"
  exit 1
}

: "${GITHUB_SHA:?GITHUB_SHA is required}"
: "${GITHUB_REF:?GITHUB_REF is required}"
: "${GITHUB_OUTPUT:?GITHUB_OUTPUT is required}"
COMMIT="${COMMIT-}"

if [ -z "$COMMIT" ]; then
  echo "No commit named: releasing ${GITHUB_SHA}, the commit this run started on"
  echo "sha=${GITHUB_SHA}" >> "$GITHUB_OUTPUT"
  exit 0
fi

case "$COMMIT" in *[!0-9a-f]*) ok=false ;; *) ok=true ;; esac
if [ "$ok" != true ] || [ "${#COMMIT}" -ne 40 ]; then
  die "commit must be a full 40-character lowercase sha, got '${COMMIT//[!0-9A-Za-z.\/_-]/?}'"
fi
[ "$GITHUB_REF" = refs/heads/main ] \
  || die "commit ${COMMIT} can be named only in a run on main, not ${GITHUB_REF}"

cd "$(git rev-parse --show-toplevel)"
[ "$(git rev-parse HEAD)" = "$GITHUB_SHA" ] || die "the checkout is not at ${GITHUB_SHA}, so it cannot judge commit ${COMMIT}"
[ "$(git rev-parse --is-shallow-repository)" = false ] \
  || die "the clone is shallow, so it cannot prove that commit ${COMMIT} is on main's history"
history="$(git rev-list --first-parent HEAD)" \
  || die "cannot read main's history, so commit ${COMMIT} is not proven to be on it"
grep -qxF -- "$COMMIT" <<< "$history" \
  || die "commit ${COMMIT} is not on main's history: it was never main's tip"

git rm -rq -- content || die "cannot clear content/ for commit ${COMMIT}"
git checkout -q "$COMMIT" -- content || die "commit ${COMMIT} has no content/ tree"
git diff --quiet "$COMMIT" -- content || die "content/ does not equal the tree of commit ${COMMIT}"

# GitHub refuses GITHUB_TOKEN a release at a commit whose workflow files differ
# from the default branch, so say it here: a dry run never reaches that call.
git diff --quiet "$COMMIT" HEAD -- .github/workflows \
  || echo "::warning::.github/workflows differs between ${COMMIT} and ${GITHUB_SHA}: GitHub can refuse to create the release at that commit"
echo "Releasing content/ of ${COMMIT}; gates and packager are those of ${GITHUB_SHA}"
echo "sha=${COMMIT}" >> "$GITHUB_OUTPUT"
