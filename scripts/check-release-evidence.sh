#!/usr/bin/env bash
#
# check-release-evidence.sh — release.yml's stop before anything is built or
# published (#14243).
#
# Why: a pushed tag, or a dispatch with dry_run off, published without asking
#   whether the pre-publish gate was ever green at that commit.
# What: takes the checked-out commit, which is the commit release.yml builds.
#   The release tag must exist on origin and name that commit, and a green
#   pre-publish run must have gated it (scripts/lib/prepublish_evidence.sh).
#   A missing tag stops too: the release action would create it at the tip of
#   the default branch, a commit this check never saw.
#   DRY_RUN=true needs no evidence, because the publishing jobs do not run then.
#   A pending run fails; this never waits.
# Env: TAG (the release tag), DRY_RUN, GH_TOKEN (read by gh).
# Exit: 0 dry run, or evidence is green; 1 anything else.
# Test: scripts/check-release-evidence-selftest.sh.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
bash "$SCRIPT_DIR/lib/require_full.sh" "$SCRIPT_DIR" || exit 2 # #14249
# shellcheck source=lib/prepublish_evidence.sh
. "${SCRIPT_DIR}/lib/prepublish_evidence.sh" || exit 1

die() {
  echo "::error::$* Nothing is built or published."
  exit 1
}

if [ "${DRY_RUN:-}" = "true" ]; then
  echo "Dry run: no release evidence is needed, and nothing is published."
  exit 0
fi

[ -n "${TAG:-}" ] || die "No release tag was given."
sha="$(git rev-parse --verify 'HEAD^{commit}')" || die "The commit to build cannot be read."

rc=0
refs="$(git ls-remote --exit-code origin "refs/tags/${TAG}" "refs/tags/${TAG}^{}")" || rc=$?
case "${rc}" in
  0) ;;
  2) die "Tag '${TAG}' does not exist on origin, so this run cannot publish commit ${sha} under it. Push the tag first." ;;
  *) die "Tag '${TAG}' cannot be read (git ls-remote exit ${rc}), so commit ${sha} cannot be tied to it." ;;
esac
# The peeled line (^{}) exists for an annotated tag only, and names its commit.
tag_sha="$(printf '%s\n' "${refs}" | awk -v ref="refs/tags/${TAG}" '
  $2 == ref { plain = $1 }
  $2 == ref "^{}" { peeled = $1 }
  END { print (peeled != "" ? peeled : plain) }')"
[ "${tag_sha}" = "${sha}" ] \
  || die "Tag '${TAG}' points to ${tag_sha:-no commit}, but this run builds ${sha}. Dispatch with --ref ${TAG}."

if ! prepublish_evidence "${sha}" 2>&1; then
  die "Commit ${sha} (tag ${TAG}) has no readable, green 'Pre-publish gate' run; the [FAIL] line above names what is missing. Dispatch pre-publish.yml with -f sha=${sha}, wait for green, then rerun this job. See docs/reference/release-workflow.md, step 4c."
fi
echo "Commit ${sha} (tag ${TAG}) has green pre-publish evidence."
