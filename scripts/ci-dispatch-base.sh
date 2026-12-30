#!/usr/bin/env bash
#
# ci-dispatch-base.sh — resolve the `base` input of a manual ci.yml run (#14760).
#
# Why: a release candidate must be compared with its real base, not with main.
#   The input is free text, and a bad one must fail the job, never empty a diff.
# What: takes $DISPATCH_BASE (a commit SHA, or a branch or tag name on origin),
#   fetches it, and writes `sha=<commit>` to $GITHUB_OUTPUT. It fails on any
#   other shape, on a base origin cannot supply, on a base with no history in
#   common with HEAD, and on a base that contains HEAD (nothing to compare).
# Test: scripts/ci-gate-selftest.sh (`dispatch base:` cases)

set -uo pipefail

in="${DISPATCH_BASE:-}"

fail() {
  printf '::error::dispatch base %q: %s\n' "$in" "$1" >&2
  exit 1
}

fetch() {
  git fetch --no-tags --quiet origin "$in" || fail "origin does not supply it"
}

if [[ "$in" =~ ^[0-9a-f]{40}$ ]]; then
  fetch
  rev="$in"
elif [[ "$in" =~ ^[0-9a-f]{7,39}$ ]] && git rev-parse --verify --quiet "${in}^{commit}" >/dev/null; then
  # An abbreviated SHA cannot be fetched; a full-depth checkout already has it.
  rev="$in"
elif [[ "$in" =~ ^[A-Za-z0-9][A-Za-z0-9._/-]*$ ]] && git check-ref-format --allow-onelevel "$in"; then
  fetch
  rev=FETCH_HEAD
else
  fail "not a commit SHA or a safe ref name"
fi

sha="$(git rev-parse --verify --quiet "${rev}^{commit}")" || fail "it does not name a commit"
git merge-base "$sha" HEAD >/dev/null 2>&1 || fail "it shares no history with HEAD"
git merge-base --is-ancestor HEAD "$sha"
case $? in
  0) fail "it already contains HEAD, so there is no diff to check" ;;
  1) ;;
  *) fail "git cannot compare it with HEAD" ;;
esac

echo "dispatch base: ${sha}"
echo "sha=${sha}" >>"${GITHUB_OUTPUT:-/dev/stdout}"
