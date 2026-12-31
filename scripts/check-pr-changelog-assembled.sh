#!/usr/bin/env bash
#
# check-pr-changelog-assembled.sh — merge-time half of the changelog-assembler
# gate (#6406). Companion to scripts/check-changelog-assembled.sh, which is the
# publish-time half wired into scripts/preflight-publish.sh CHECK 9.
#
# Why: the publish-time gate stops a bypass at the last possible moment, right
#   before `cargo publish`. This one catches the SAME shape earlier — while the
#   PR that wrote a hand-authored `## [<version>]` section is still open — so a
#   bypass never reaches main at all. #5919's six trusty-audit releases each
#   landed a PR that (by hand-editing Cargo.toml and never running
#   `scripts/assemble-changelog.sh`) either wrote no section at all, or could
#   have written one by hand while leaving the fragments it should have
#   consumed sitting untouched. This gate targets the second shape specifically
#   — the first is unreachable at PR time, because a version bump alone is not
#   evidence a release section exists yet (see the scope note below).
#
# What: for every crate whose `crates/<crate>/CHANGELOG.md` gains a NEW
#   `## [<version>]` heading in this PR (present in the diff's added lines,
#   absent from the merge base entirely), runs
#   `scripts/check-changelog-assembled.sh <crate> <version>` and fails if it
#   reports STRANDED-FRAGMENTS. A NEW heading is precisely what
#   `scripts/assemble-changelog.sh` writes when it runs for real — so a PR that
#   adds one is asserting "I cut a release", and this gate holds that PR to the
#   one guarantee a real assemble run always keeps: every fragment it folded in
#   is gone in the same commit.
#
# SCOPE, DELIBERATELY NARROW. This does NOT fire merely because a crate's
#   `Cargo.toml` version changed. `scripts/bump-version.sh --no-changelog`
#   bumps the manifest and deliberately leaves `changelog.d/` fragments pending
#   for the release cut to consume LATER — see that script's own header note,
#   "FRAGMENT CONSUMPTION IS THE RELEASE CUT'S JOB, AND ONLY ITS JOB (#5674)".
#   A gate that flagged every version bump without a same-PR CHANGELOG.md
#   section would break that supported workflow and teach people to bypass
#   this gate instead of the one it exists to catch. Requiring a NEW version
#   heading as the trigger keeps this gate silent on every in-flight bump and
#   loud only when a PR claims, in its own diff, to have assembled a release.
#
#   This narrowness means a hand-edited `Cargo.toml` version with NO CHANGELOG
#   section at all (the actual #5919 shape at the PR that introduced it) is NOT
#   caught here — nothing distinguishes that PR from a legitimate
#   `--no-changelog` bump at merge time. `scripts/check-changelog-assembled.sh`
#   run as CHECK 9 of `scripts/preflight-publish.sh` is what catches that shape,
#   at the point a version is actually tagged or published, when the ambiguity
#   is gone.
#
# WHOSE FRAGMENT (#14694). Only a fragment on the PR's OWN head can count as
#   forgotten. A pull_request run (the runner sets GITHUB_REF=refs/pull/N/merge)
#   checks out GitHub's merge of base and head, which also holds what the base
#   gained after the branch was cut; there the PR's head is the second parent.
#   Parents alone do not show this: a branch cut from main that merges another
#   branch looks the same. Everywhere else the working tree is judged whole,
#   uncommitted fragments included: locally HEAD is the PR's head, and on a
#   merge_group run it is the queue's merge commit, so base fragments count too.
#
# MERGED-IN FRAGMENTS (#14694). A release branch that merges the base takes the
#   base's newer fragments onto its own head. Such a fragment is not forgotten
#   when BOTH hold: the base's tip has it with the same content, and its path
#   appears nowhere in the history of the commit that wrote the section, that
#   commit's own tree included. The history also catches a fragment that was
#   deleted before the section was written and added again after it. A path does
#   not follow a rename, so when the section's commit left any fragment of the
#   crate in its tree, no fragment of that crate is excused.
#   The section's commit must be clear: exactly one commit on the first-parent
#   line from the base to the PR's head changes the version headings from this
#   section down, and it is not a merge. A section that was reworded in its
#   heading, moved, removed and added again, or brought in by a merge, and a
#   CHANGELOG.md with uncommitted changes, make it unclear; then every fragment
#   counts. A later edit of the section's text does not.
#   On a merge_group run nothing is excused: the queue's commit has the base in
#   its history, or brings the section in by a merge.
#
# Usage:
#   bash scripts/check-pr-changelog-assembled.sh                  # base: origin/main
#   bash scripts/check-pr-changelog-assembled.sh --base <ref>     # explicit base
#   PR_CHANGELOG_ASSEMBLED_BASE=<ref> bash scripts/check-pr-changelog-assembled.sh
#
# Exit: 0 when no crate has a new version section with stranded fragments (or
#   no crate's CHANGELOG.md changed at all); 1 when at least one does, when git
#   fails, or when the PR's own head cannot be determined; 2 usage.
#
# Test: scripts/check-pr-changelog-assembled-selftest.sh builds synthetic
#   repos with a real assemble commit (clean) and a hand-authored section that
#   left a fragment behind (stranded), and asserts both outcomes. Real merge
#   commits cover base-only, own and merged-in fragments, in CI and locally, and
#   each way the section's commit can be unclear.
#
# Portability: POSIX tools only, bash 3.2 (macOS) and bash 5 (Linux CI).

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
bash "$(dirname "${BASH_SOURCE[0]}")/lib/require_full.sh" "$REPO_ROOT" || exit 2 # #14249
cd "${REPO_ROOT}"

die() {
  echo "ERROR: check-pr-changelog-assembled: $1" >&2
  exit 1
}

BASE="${PR_CHANGELOG_ASSEMBLED_BASE:-origin/main}"
while [[ $# -gt 0 ]]; do
  case "$1" in
    --base)
      [[ $# -lt 2 ]] && {
        echo "ERROR: --base needs a ref" >&2
        exit 2
      }
      BASE="$2"
      shift 2
      ;;
    -h|--help)
      grep '^#' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "ERROR: unknown argument '$1'" >&2
      exit 2
      ;;
  esac
done

if ! MERGE_BASE="$(git merge-base "${BASE}" HEAD 2>/dev/null)"; then
  echo "ERROR: cannot find a merge base between '${BASE}' and HEAD." >&2
  echo "       Fetch the base ref first (CI must check out with fetch-depth: 0):" >&2
  echo "         git fetch origin main" >&2
  exit 1
fi

# #14694: set only on a pull_request run; see WHOSE FRAGMENT above.
PR_HEAD=""
case "${GITHUB_REF:-}" in
  refs/pull/*/merge)
    parents="$(git rev-list --parents -n 1 HEAD)" ||
      die "cannot determine the PR's own head: git rev-list failed on HEAD."
    read -r _ base_parent PR_HEAD extra <<<"$parents"
    [[ -n "$PR_HEAD" && -z "$extra" ]] ||
      die "cannot determine the PR's own head: GITHUB_REF is ${GITHUB_REF}, but HEAD is not a merge of two parents."
    git merge-base --is-ancestor "$base_parent" "$BASE" ||
      die "cannot determine the PR's own head: HEAD's first parent ${base_parent} is not on '${BASE}'."
    ;;
esac

# headings_from <rev> <changelog> <version> — the version headings from this
# section to the end of the file. They change when the section is written,
# removed, moved, or reworded in its heading. Fails when git cannot read it.
headings_from() {
  local text
  text="$(git show "$1:$2")" || return 1
  printf '%s\n' "$text" | awk -v "h=## [$3]" 'index($0, h) == 1 { on = 1 } on && /^## \[/'
}

# find_section <changelog> <version> — sets SECTION to the commit that wrote the
# section, or UNCLEAR to the reason why there is no single such commit (#14694).
find_section() {
  local tip="${PR_HEAD:-HEAD}" commits c now before parents
  SECTION="" UNCLEAR=""
  if [[ -z "$PR_HEAD" ]] && ! git diff --quiet HEAD -- "$1"; then
    UNCLEAR="CHANGELOG.md has uncommitted changes, or git cannot compare it with HEAD"
    return
  fi
  # No path here: with one, git leaves out a merge whose first parent is on the
  # base and whose file matches the merged side.
  commits="$(git rev-list --first-parent "${BASE}..${tip}" --)" || {
    UNCLEAR="git cannot list the commits of the branch"
    return
  }
  while IFS= read -r c; do
    [[ -z "$c" ]] && continue
    if ! now="$(headings_from "$c" "$1" "$2")" || ! before="$(headings_from "${c}^1" "$1" "$2")"; then
      UNCLEAR="cannot read CHANGELOG.md at ${c} and at its parent"
      return
    fi
    [[ "$now" == "$before" ]] && continue
    if [[ -n "$SECTION" ]]; then
      UNCLEAR="more than one commit wrote, moved or reworded the section: ${c} and ${SECTION}"
      return
    fi
    SECTION="$c"
  done <<<"$commits"
  if [[ -z "$SECTION" ]]; then
    UNCLEAR="no commit on the branch wrote the section"
    return
  fi
  parents="$(git rev-list --parents -n 1 "$SECTION")" || {
    UNCLEAR="git cannot read the parents of ${SECTION}"
    return
  }
  [[ "$parents" != *" "*" "* ]] || UNCLEAR="the section arrived through the merge commit ${SECTION}"
}

# blob_id <rev> <path> — the file's blob id at <rev>, empty when it is not there;
# with an empty <rev>, the id of the file in the working tree.
blob_id() {
  local entry id
  if [[ -z "$1" ]]; then
    git hash-object -- "$2"
    return
  fi
  entry="$(git ls-tree "$1" -- "$2")" || return 1
  read -r _ _ id _ <<<"$entry"
  printf '%s' "$id"
}

# why_counted <fragment> — sets WHY to the reason the fragment counts as
# forgotten, or to nothing when it only came in from the base (#14694).
why_counted() {
  local base_id own_id seen left
  base_id="$(blob_id "$BASE" "$1")" || die "cannot read ${1} on '${BASE}'."
  own_id="$(blob_id "$PR_HEAD" "$1")" || die "cannot read ${1} on the PR's own head."
  WHY=""
  if [[ -z "$base_id" || "$base_id" != "$own_id" ]]; then
    WHY="not on '${BASE}' with this content"
  elif [[ -n "$UNCLEAR" ]]; then
    WHY="the section's commit is unclear: ${UNCLEAR}"
  else
    left="$(git ls-tree --name-only "$SECTION" -- "${1%/*}/" | awk '/\.md"?$/ && !/\/README\.md$/')" ||
      die "cannot list the fragments at ${SECTION}."
    [[ -z "$left" ]] || WHY="${SECTION} wrote the section and left fragments behind"
    seen="$(git --literal-pathspecs rev-list --full-history -n 1 "$SECTION" -- "$1")" ||
      die "cannot read the history of ${1} up to ${SECTION}."
    [[ -z "$seen" ]] || WHY="already there when, or before, ${SECTION} wrote the section"
  fi
}

CHANGED="$(git diff --name-only --no-renames "${MERGE_BASE}" HEAD -- 'crates/*/CHANGELOG.md')" ||
  die "git diff ${MERGE_BASE} HEAD failed."

if [[ -z "${CHANGED//[$'\n' ]/}" ]]; then
  echo "check-pr-changelog-assembled: no crates/*/CHANGELOG.md changed — OK."
  exit 0
fi

# #14694: bash 3.2 skips a loop whose here-string cannot be written and goes on,
# so each loop below ends in `|| die`. That turns `set -e` off inside the loops:
# every step there needs its own guard.
FAIL=0
while IFS= read -r path; do
  [[ -z "$path" ]] && continue
  crate="$(printf '%s' "$path" | sed -E 's#^crates/([^/]+)/CHANGELOG\.md$#\1#')" ||
    die "cannot read the crate name in ${path}."
  [[ "$crate" == "$path" ]] && continue

  # New headings only: lines the diff ADDS that are absent from the WHOLE
  # merge-base file. A heading that already existed at the merge base (a
  # --merge run folding fragments into a stale section, #5298) is not "new"
  # even if the diff happens to touch nearby lines.
  # #7359: the `|| true` guards GREP ALONE, never the whole pipeline. A PR that
  # DELETES a crate's CHANGELOG.md produces a pure-deletion diff with no
  # `+## [` lines, so grep exits 1, pipefail propagates it, and `set -e` killed
  # this assignment before the `-z` guard below could skip the crate — the job
  # failed with NO output. Guarding the pipeline END instead would also swallow
  # a git or sed failure: the result would be empty, the `-z` guard would read
  # that as "no new headings", and the gate would go green on tool trouble.
  # Grep's no-match is the ONE nonzero exit that means "nothing to check here".
  new_headings="$(
    git diff --unified=0 --no-renames "${MERGE_BASE}" HEAD -- "$path" \
      | { grep -E '^\+## \[' || true; } \
      | sed -E 's/^\+## \[([^]]+)\].*/\1/' \
      | LC_ALL=C sort -u
  )" || die "cannot read the new headings of ${path}."
  [[ -z "$new_headings" ]] && continue

  # #7359: same narrowing here. `git show` gets its own guard because a path
  # that does not exist at the merge base is expected, not an error — that is
  # a crate whose CHANGELOG.md this PR ADDS, and it means "no prior headings".
  # sed gets no `|| true`, so a genuine sed failure still fails the gate.
  base_headings="$(
    { git show "${MERGE_BASE}:${path}" 2>/dev/null || true; } \
      | { grep -oE '^## \[[^]]+\]' || true; } \
      | sed -E 's/^## \[([^]]+)\].*/\1/'
  )" || die "cannot read the headings of ${path} at the merge base."

  while IFS= read -r version; do
    [[ -z "$version" ]] && continue
    if printf '%s\n' "$base_headings" | grep -qxF "$version"; then
      continue # already existed at the merge base — not a new section
    fi

    echo "check-pr-changelog-assembled: ${crate} gained a new '## [${version}]'" \
      "section in this PR — verifying it was assembled, not hand-written."
    out=""
    rc=0
    out="$(bash "${REPO_ROOT}/scripts/check-changelog-assembled.sh" "${crate}" "${version}" 2>&1)" || rc=$?
    # #14694: keep only what the PR's own head holds, then drop what it merely
    # merged in from the base after the section was written.
    if [[ "$rc" -eq 1 && "$out" == *STRANDED-FRAGMENTS* && "$out" != *"FAIL: NO-SECTION"* ]]; then
      where="the working tree"
      if [[ -n "$PR_HEAD" ]]; then
        where="the PR's own head ${PR_HEAD}"
        tree="$(git ls-tree --name-only "$PR_HEAD" -- "crates/${crate}/changelog.d/")" ||
          die "git ls-tree failed on the PR's own head ${PR_HEAD}."
        # `"?`: git quotes a name with special characters. Only grep's exit 1
        # means "no match"; any other failure must not read as "holds none".
        own="$(printf '%s\n' "$tree" | { grep -E '\.md"?$' || [[ $? -eq 1 ]]; } | { grep -vE '/README\.md$' || [[ $? -eq 1 ]]; })" ||
          die "cannot filter the fragments on the PR's own head ${PR_HEAD}."
        if [[ -z "$own" ]]; then
          echo "OK   ${crate} ${version}: every fragment in changelog.d/ is from the base;" \
            "the PR's own head ${PR_HEAD} holds none."
          continue
        fi
      else
        own="$(find "crates/${crate}/changelog.d" -maxdepth 1 -type f -name '*.md' ! -name 'README.md' | LC_ALL=C sort)" ||
          die "cannot list the fragments of ${crate}."
        [[ -n "$own" ]] || die "the fragments of ${crate} changed during the run."
      fi
      find_section "$path" "$version"
      counted=""
      while IFS= read -r fragment; do
        why_counted "$fragment"
        [[ -z "$WHY" ]] || counted+=$'\n'"${fragment} (${WHY})"
      done <<<"$own" || die "cannot go through the fragments of ${crate}."
      if [[ -z "$counted" ]]; then
        echo "OK   ${crate} ${version}: every fragment on the PR's own head came in from" \
          "'${BASE}' after ${SECTION} wrote the section."
        continue
      fi
      out="STRANDED-FRAGMENTS on ${where}:${counted}"
    fi
    if [[ "$rc" -ne 0 ]] && printf '%s' "$out" | grep -q 'STRANDED-FRAGMENTS'; then
      echo "FAIL ${crate} ${version}: new CHANGELOG.md section, but changelog.d/ still" >&2
      echo "     holds fragment(s) it should have consumed:" >&2
      printf '%s\n' "$out" | sed 's/^/       /' >&2
      FAIL=1
    elif [[ "$rc" -ne 0 ]]; then
      # NO-SECTION cannot fire here (the section is exactly what triggered this
      # scan), so any other nonzero exit is unexpected tool trouble, not a
      # finding this gate is designed to make. Report it rather than swallow it.
      echo "FAIL ${crate} ${version}: check-changelog-assembled.sh reported an" >&2
      echo "     unexpected failure:" >&2
      printf '%s\n' "$out" | sed 's/^/       /' >&2
      FAIL=1
    else
      echo "OK   ${crate} ${version}: assembled cleanly, no stranded fragments."
    fi
  done <<<"$new_headings" || die "cannot go through the new headings of ${path}."
done <<<"$CHANGED" || die "cannot go through the changed CHANGELOG.md files."

if [[ "$FAIL" -ne 0 ]]; then
  cat >&2 <<'EOF'

A new '## [<version>]' section in CHANGELOG.md must come from the real
assembler, never a hand-written edit:

  scripts/assemble-changelog.sh <crate-dir> <version>

which deletes every fragment it folds in as part of the SAME operation. If
fragments still exist after adding the section, either run the assembler for
real or delete the section and let the actual release cut write it (#6406).
EOF
  exit 1
fi

echo "check-pr-changelog-assembled: OK — every new CHANGELOG.md section in this PR was assembled cleanly."
exit 0
