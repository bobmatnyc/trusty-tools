#!/usr/bin/env bash
#
# check-pr-changelog-assembled-selftest.sh — synthetic-repo fixtures for
# scripts/check-pr-changelog-assembled.sh (issue #7439).
#
# Why: the gate's header cited this file for months while it did not exist, so
#   the coverage it claimed never ran. That is how the #7359 pipefail bug
#   shipped: a PR that DELETES a crate's CHANGELOG.md produces a pure-deletion
#   diff with no `+## [` lines, grep exits 1, pipefail propagates it, and
#   `set -e` killed the assignment before the guard below could skip the crate
#   — the job failed with no output at all. A gate whose failing AND passing
#   branches are never exercised is indistinguishable from one that checks
#   nothing, which is the same shape #6406 exists to close.
#
# What: builds a throwaway git repo per case, each with a base commit and a
#   second commit standing in for the PR, then runs the gate INSIDE that repo
#   with `--base <base-sha>` and asserts the exit status and the finding on
#   stdout/stderr. The gate resolves its own REPO_ROOT from its location and
#   shells out to `${REPO_ROOT}/scripts/check-changelog-assembled.sh`, so both
#   scripts are copied into each fixture's `scripts/` — the same copy-the-gate
#   -into-a-checkout pattern scripts/check_rustdoc_links_selftest.sh documents
#   for its own `--gate`.
#   Cases 4 and up (#14694) use real merge commits. `GITHUB_REF` is set for the
#   CI cases and removed for the local ones, because this file runs in CI too.
#
# Usage:
#   ./scripts/check-pr-changelog-assembled-selftest.sh
#   ./scripts/check-pr-changelog-assembled-selftest.sh --gate <path-to-a-copy>
#
#   --gate swaps in a different copy of the gate under test. It exists so a
#   case can be proven RED against a pre-fix gate before the fix is trusted.
#
# Exit: 0 when every case matches its expectation, 1 otherwise, 2 on usage.
#
# Test: this IS the test. Run directly:
#   ./scripts/check-pr-changelog-assembled-selftest.sh
#
# Portability: POSIX tools only, bash 3.2 (macOS) and bash 5 (Linux CI).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GATE="${SCRIPT_DIR}/check-pr-changelog-assembled.sh"
HELPER="${SCRIPT_DIR}/check-changelog-assembled.sh"

while [ $# -gt 0 ]; do
  case "$1" in
    --gate)
      [ $# -lt 2 ] && {
        echo "ERROR: --gate needs a path" >&2
        exit 2
      }
      GATE="$2"
      shift 2
      ;;
    -h | --help)
      grep '^#' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument '$1'" >&2
      exit 2
      ;;
  esac
done

[ -f "$GATE" ] || {
  echo "ERROR: gate not found: $GATE" >&2
  exit 2
}

PASSED=0
FAILED=0
WORK="$(mktemp -d "${TMPDIR:-/tmp}/pr-changelog-assembled-selftest.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

pass_case() {
  echo "  ok  $1"
  PASSED=$((PASSED + 1))
}

fail_case() {
  echo "SELF-TEST FAIL: $1" >&2
  shift
  printf '%s\n' "$@" | sed 's/^/       /' >&2
  FAILED=$((FAILED + 1))
}

# mkrepo <name> <crate-dir> <version> — prints the repo path. Creates a git repo
# holding the two gate scripts, a crate manifest, and a CHANGELOG.md with one
# already-released section, then commits it as the merge base.
mkrepo() {
  local name="$1" dir="$2" version="$3"
  local repo="${WORK}/${name}"
  mkdir -p "${repo}/scripts/lib" "${repo}/crates/${dir}/changelog.d"
  cp "$GATE" "${repo}/scripts/check-pr-changelog-assembled.sh"
  cp "$HELPER" "${repo}/scripts/check-changelog-assembled.sh"
  cp "$(dirname "$HELPER")/lib/crate_lookup.sh" "$(dirname "$HELPER")/lib/require_full.sh" "${repo}/scripts/lib/"
  printf '[package]\nname = "%s"\nversion = "%s"\nedition = "2021"\n' \
    "$dir" "$version" > "${repo}/crates/${dir}/Cargo.toml"
  echo "placeholder" > "${repo}/crates/${dir}/changelog.d/README.md"
  printf '# Changelog — %s\n\n---\n\n## [0.1.0] — 2026-01-01\n\n### Fixed\n\n- an older, already-released fix\n' \
    "$dir" > "${repo}/crates/${dir}/CHANGELOG.md"
  git -C "$repo" init -q
  git -C "$repo" add -A
  git -C "$repo" -c user.email=t@t -c user.name=t commit -qm base
  echo "$repo"
}

# commit_pr <repo> — commits the working tree as the simulated PR head.
commit_pr() {
  git -C "$1" add -A
  git -C "$1" -c user.email=t@t -c user.name=t commit -qm pr
}

# run_case <label> <expect-exit> <expect-substring|-> <repo>
run_case() {
  local label="$1" want_exit="$2" want_sub="$3" repo="$4"
  local base out rc=0
  base="$(git -C "$repo" rev-parse HEAD~1)"
  out="$(cd "$repo" && env -u GITHUB_REF bash scripts/check-pr-changelog-assembled.sh --base "$base" 2>&1)" || rc=$?
  if [ "$rc" -ne "$want_exit" ]; then
    fail_case "${label}: expected exit ${want_exit}, got ${rc}" "$out"
    return
  fi
  if [ "$want_sub" != "-" ] && ! printf '%s\n' "$out" | grep -qF -- "$want_sub"; then
    fail_case "${label}: exit ${rc} but output never said '${want_sub}'" "$out"
    return
  fi
  if [ "$want_sub" = "-" ]; then
    pass_case "${label} -> exit ${rc} (clean)"
  else
    pass_case "${label} -> exit ${rc}, reported ${want_sub}"
  fi
}

# ===========================================================================
# 1. THE #7359 REGRESSION. The PR DELETES the crate's CHANGELOG.md. The diff
#    is pure deletion, so it carries no `+## [` line and grep exits 1. The gate
#    must read that as "no new headings here" and pass, not die on pipefail
#    with no output. This is the case whose absence let the bug ship.
# ===========================================================================
repo="$(mkrepo deleted deleted-crate 0.1.0)"
rm "${repo}/crates/deleted-crate/CHANGELOG.md"
commit_pr "$repo"
run_case "PR deletes CHANGELOG.md" 0 "-" "$repo"

# ===========================================================================
# 2. THE #6406 BYPASS. The PR hand-writes a `## [99.0.0]` section while
#    changelog.d/ still holds the fragment a real assemble run would have
#    consumed and deleted. Exit 1, STRANDED-FRAGMENTS.
# ===========================================================================
repo="$(mkrepo stranded stranded-crate 99.0.0)"
printf 'Fixed\n\n- a fix nobody ever folded in\n' \
  > "${repo}/crates/stranded-crate/changelog.d/6406-stranded.md"
printf '# Changelog — stranded-crate\n\n---\n\n## [99.0.0] — 2026-01-02\n\n### Fixed\n\n- hand-written, never assembled\n\n## [0.1.0] — 2026-01-01\n\n### Fixed\n\n- an older, already-released fix\n' \
  > "${repo}/crates/stranded-crate/CHANGELOG.md"
commit_pr "$repo"
run_case "PR hand-writes a section, fragment stranded" 1 "STRANDED-FRAGMENTS" "$repo"

# ===========================================================================
# 3. The honest release cut, for contrast. The same new section, but the
#    fragment is gone in the same commit — what scripts/assemble-changelog.sh
#    always leaves behind. Without this case, a gate that failed on EVERY new
#    section would still pass cases 1 and 2.
# ===========================================================================
repo="$(mkrepo assembled assembled-crate 1.0.0)"
printf '# Changelog — assembled-crate\n\n---\n\n## [1.0.0] — 2026-01-02\n\n### Fixed\n\n- assembled for real\n\n## [0.1.0] — 2026-01-01\n\n### Fixed\n\n- an older, already-released fix\n' \
  > "${repo}/crates/assembled-crate/CHANGELOG.md"
commit_pr "$repo"
run_case "PR assembles cleanly" 0 "OK   assembled-crate 1.0.0" "$repo"

# ===========================================================================
# #14694: only a fragment on the PR's OWN head counts as forgotten. `main` and
# `rel` (the release PR) are real branches; `ci` is GitHub's merge commit.
# ===========================================================================
g() {
  local repo="$1"
  shift
  git -C "$repo" -c user.email=t@t -c user.name=t "$@"
}

FRAGS="crates/rel-crate/changelog.d"

# add_fragment <repo> <branch> <file>
add_fragment() {
  g "$1" checkout -q "$2"
  printf 'Fixed\n\n- a fix\n' > "$1/${FRAGS}/$3"
  g "$1" add -A
  g "$1" commit -qm "fragment $3"
}

# mkrelease <name> — prints the repo path. `rel` adds the section 1.0.0.
mkrelease() {
  local repo
  repo="$(mkrepo "$1" rel-crate 1.0.0)"
  g "$repo" branch -M main
  g "$repo" checkout -q -b rel
  printf '# Changelog — rel-crate\n\n---\n\n## [1.0.0] — 2026-01-02\n\n### Fixed\n\n- assembled\n\n## [0.1.0] — 2026-01-01\n\n### Fixed\n\n- an older, already-released fix\n' \
    > "${repo}/crates/rel-crate/CHANGELOG.md"
  g "$repo" commit -qam release
  echo "$repo"
}

# ci_merge <repo> — checks out what actions/checkout gives a pull_request run:
# a detached merge commit, first parent main, second parent the PR head.
ci_merge() {
  g "$1" checkout -q --detach main
  g "$1" merge -q --no-ff -m "Merge rel into main" rel
}

# run_ref <label> <ci|local> <expect-exit> <expect-substring> <absent|-> <repo> [broken-arg] [tool]
# With <broken-arg>, <tool> (default git) exits 2 when its first or second
# argument is exactly that, and runs normally otherwise.
run_ref() {
  local label="$1" mode="$2" want_exit="$3" want_sub="$4" absent="$5" repo="$6" broken="${7:-}" tool="${8:-git}"
  local out rc=0 path="$PATH"
  local ref=(env -u GITHUB_REF)
  [ "$mode" = ci ] && ref=(env GITHUB_REF=refs/pull/7/merge)
  if [ -n "$broken" ]; then
    mkdir -p "${repo}.bin"
    # shellcheck disable=SC2016 # $1, $2 and $@ expand in the stub
    printf '#!/bin/sh\nfor a in "$1" "$2"; do\n  [ "$a" = '"'%s'"' ] && { echo "fatal: stub" >&2; exit 2; }\ndone\nexec "%s" "$@"\n' \
      "$broken" "$(command -v "$tool")" > "${repo}.bin/${tool}"
    chmod +x "${repo}.bin/${tool}"
    path="${repo}.bin:${PATH}"
  fi
  out="$(cd "$repo" && PATH="$path" "${ref[@]}" bash scripts/check-pr-changelog-assembled.sh --base main 2>&1)" || rc=$?
  if [ "$rc" -ne "$want_exit" ]; then
    fail_case "${label}: expected exit ${want_exit}, got ${rc}" "$out"
  elif ! printf '%s\n' "$out" | grep -qF -- "$want_sub"; then
    fail_case "${label}: exit ${rc} but output never said '${want_sub}'" "$out"
  elif [ "$absent" != "-" ] && printf '%s\n' "$out" | grep -qF -- "$absent"; then
    fail_case "${label}: output must not name '${absent}'" "$out"
  else
    pass_case "${label} -> exit ${rc}, reported ${want_sub}"
  fi
}

# 4. main got a fragment after the branch was cut (the PR 14621 shape).
repo="$(mkrelease base-only)"
add_fragment "$repo" main 1-base.md
ci_merge "$repo"
run_ref "CI: fragment only on the base" ci 0 "OK   rel-crate 1.0.0" "-" "$repo"

# 5. The PR's own head holds the fragment.
repo="$(mkrelease own)"
add_fragment "$repo" rel 2-own.md
ci_merge "$repo"
run_ref "CI: fragment on the PR head" ci 1 "changelog.d/2-own.md" "-" "$repo"

# 6. Both kinds: only the PR's own is named.
repo="$(mkrelease both)"
add_fragment "$repo" main 1-base.md
add_fragment "$repo" rel 2-own.md
ci_merge "$repo"
run_ref "CI: both kinds, only the PR's own named" ci 1 "changelog.d/2-own.md" "1-base.md" "$repo"

# 7. The branch merged main, so its head holds main's fragment. A later base
#    fragment stays unnamed.
repo="$(mkrelease merged-main)"
add_fragment "$repo" main 1-base.md
g "$repo" checkout -q rel
g "$repo" merge -q --no-ff -m "Merge main into rel" main
add_fragment "$repo" main 3-later.md
ci_merge "$repo"
run_ref "CI: fragment merged in from main" ci 1 "changelog.d/1-base.md" "3-later.md" "$repo"

# 8-9. Local, HEAD is the branch tip: before and after it merges main.
repo="$(mkrelease local)"
add_fragment "$repo" main 1-base.md
g "$repo" checkout -q rel
run_ref "local: fragment only on the base" local 0 "OK   rel-crate 1.0.0" "-" "$repo"
g "$repo" merge -q --no-ff -m "Merge main into rel" main
run_ref "local: branch merged main" local 1 "changelog.d/1-base.md" "-" "$repo"

# 10. Local, a branch cut from main that merges the release branch. It has the
#     parents of a CI merge commit, but it IS the branch tip.
g "$repo" checkout -q rel
g "$repo" reset -q --hard HEAD~1
g "$repo" checkout -q -b recut main
g "$repo" merge -q --no-ff -m "Merge rel into recut" rel
run_ref "local: own merge with main as first parent" local 1 "changelog.d/1-base.md" "-" "$repo"

# 11. Local, the fragment is not committed yet.
repo="$(mkrelease uncommitted)"
printf 'Fixed\n\n- a fix\n' > "${repo}/${FRAGS}/4-new.md"
run_ref "local: uncommitted fragment" local 1 "changelog.d/4-new.md" "-" "$repo"

# 12-13. A pull_request run whose HEAD is not GitHub's merge commit: one parent,
#        then a branch's own merge of main (first parent not on the base).
repo="$(mkrelease no-merge)"
run_ref "CI: HEAD is not a merge commit" ci 1 "cannot determine the PR's own head" "-" "$repo"
add_fragment "$repo" main 1-base.md
g "$repo" checkout -q rel
g "$repo" merge -q --no-ff -m "Merge main into rel" main
run_ref "CI: HEAD is the branch's own merge" ci 1 "cannot determine the PR's own head" "-" "$repo"

# 14. Every git call the verdict rests on fails closed, on a repo that passes.
repo="$(mkrelease git-fails)"
add_fragment "$repo" main 1-base.md
ci_merge "$repo"
for sub in rev-list merge-base diff ls-tree; do
  run_ref "CI: git ${sub} fails" ci 1 "ERROR: " "-" "$repo" "$sub"
done

# 15. A grep fault (exit 2) in the fragment filter is not "no match". The PR's
#     own head holds a fragment, so a pass here would be a false one.
for pattern in '\.md"?$' '/README\.md$'; do
  repo="$(mkrelease "grep-fails-${#pattern}")"
  add_fragment "$repo" rel 2-own.md
  ci_merge "$repo"
  run_ref "CI: grep '${pattern}' fails" ci 1 "cannot filter the fragments" "-" "$repo" "$pattern" grep
done

echo
echo "check-pr-changelog-assembled-selftest: ${PASSED} passed, ${FAILED} failed."
[ "$FAILED" -eq 0 ]
