#!/usr/bin/env bash
#
# check_changelog_release_window_selftest.sh — the two changelog gates must
# agree on a same-commit `--merge` assembly (issue #6695).
#
# Why: `scripts/check_changelog_fragment.sh` demanded a fragment file and
#   `scripts/check-changelog-assembled.sh` demanded that no fragment survive, so
#   a source fix landing between a release cut and its publish could not satisfy
#   both. Running `assemble-changelog.sh <crate> <version> --merge` — which is
#   what clears the assembled gate — consumes the fragment the same commit
#   added, leaving a diff with a CHANGELOG.md bullet and no changelog.d path at
#   all. The fragment gate read that as an omission. Observed 2026-09-02 on
#   branch fix/prepublish-doc-links-20260902 (ffe03c23c): assembled gate PASS
#   for trusty-common and trusty-mpm, fragment gate EXIT=1 for both.
#
#   Neither the contradiction nor its fix had a test. This is it.
#
# What: builds a throwaway git repo carrying the exact shape — one crate whose
#   0.1.1 section is cut but not yet tagged — and asserts both gates' verdicts
#   on each branch shape.
#
#   Cases:
#     merge-window-passes-both   the branch changes src, writes a fragment and
#                                folds it in with `--merge`. BOTH gates pass.
#                                This is the case that goes red against the
#                                pre-#6695 fragment gate.
#     tagged-section-rejected    the same tree once crate-a-v0.1.1 exists. That
#                                section is released history, so a bullet
#                                written into it is a back-dated record, not
#                                evidence, and the gate still fails.
#     no-tags-refused            the same tree in a checkout carrying NO tags.
#                                Whether 0.1.1 shipped cannot be established
#                                there, and an unknown fact is not an
#                                exemption — the gate refuses.
#     reword-only-fails          a real src change plus a cosmetic reword of a
#                                bullet the cut section ALREADY carried. That
#                                produces a `+` bullet line inside the section
#                                and describes nothing that changed; a fold
#                                only ADDS, so it must fail.
#     stranded-fragment-fails    a hand-written bullet while another fragment
#                                sits unconsumed in changelog.d/. The assembled
#                                gate rejects that state, so the fragment gate
#                                must too — the two agree in BOTH directions.
#     bullet-outside-cut-fails   a bullet added under the older `## [0.1.0]`
#                                section is not a record of the pending cut.
#     no-record-still-fails      a source change with no changelog record at all
#                                still fails. The fix must not weaken the gate.
#
#   Backport cases (#13183): a branch cut from the old tag crate-a-v0.1.0, so
#   its new `## [0.1.2]` section is absent at the merge base.
#     backport-section-passes    src fix + fragment, then a fresh assembly that
#                                consumes it. Passes; red before #13183.
#     backport-reworded-fails    the assembled bullet then hand-edited.
#     backport-no-fragment-fails a hand-written section, no fragment at all.
#     backport-mixed-fails       one assembled bullet plus one hand-written.
#     backport-{star,plus,numbered,prose}-line-fails
#                                the same with a `*`, `+`, `1.` or prose line.
#     backport-merge-head-passes the good shape with HEAD = a PR merge commit.
#     backport-tagged-fails      crate-a-v0.1.2 already exists.
#     backport-shallow-refused   a shallow repository: history unreadable.
#
#   #14531: a large diff must yield the same verdict 50 times. A fresh cut
#   can include main's pending notes alongside a recorded branch fix. Main's
#   notes alone cannot cover a source edit, and every line still needs proof.
#   About 32 KB of consumed notes must not stall Bash 3.2, and a consumed note
#   with no body proves nothing.
#
# Test: this IS the test. Run directly:
#   bash scripts/check_changelog_release_window_selftest.sh
#
# Portability: bash 3.2 (macOS system bash) and bash 5 (Linux CI). POSIX tools
#   only. Same constraints as the scripts under test.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/changelog-window-selftest.XXXXXX")"
trap 'rm -rf "$TMP_ROOT"' EXIT

REPO="$TMP_ROOT/repo"
GATE="scripts/check_changelog_fragment.sh"
ASSEMBLED="scripts/check-changelog-assembled.sh"
fail=0

g() { git -C "$REPO" "$@"; }

# ---------------------------------------------------------------------------
# Fixture: one crate, a release cut that wrote `## [0.1.1]` and consumed the
# fragments behind it, and an earlier tag so the "has this shipped" probe has
# tags to read.
# ---------------------------------------------------------------------------
mkdir -p "$REPO/scripts/lib"
cp "$SCRIPT_DIR/check_changelog_fragment.sh" "$REPO/scripts/"
cp "$SCRIPT_DIR/assemble-changelog.sh" "$REPO/scripts/"
cp "$SCRIPT_DIR/check-changelog-assembled.sh" "$REPO/scripts/"
cp "$SCRIPT_DIR/lib/source_class.sh" "$REPO/scripts/lib/"
cp "$SCRIPT_DIR/lib/crate_lookup.sh" "$REPO/scripts/lib/"

CRATE="$REPO/crates/crate-a"
mkdir -p "$CRATE/src" "$CRATE/changelog.d"
printf 'pub fn v() -> u32 { 1 }\n' >"$CRATE/src/lib.rs"
printf '[package]\nname = "crate-a"\nversion = "0.1.0"\n' >"$CRATE/Cargo.toml"
printf 'Placeholder keeping changelog.d/ tracked between releases.\n' \
  >"$CRATE/changelog.d/README.md"
cat >"$CRATE/CHANGELOG.md" <<'EOF'
# Changelog

Format follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

---

## [0.1.0] — 2026-08-01

### Added

- initial release
EOF

g init -q -b main
g config user.email selftest@example.invalid
g config user.name "changelog release-window self-test"
g add -A
g commit -qm "M0: crate-a 0.1.0"
M0="$(g rev-parse HEAD)"
g tag crate-a-v0.1.0

# The release cut (#6693's shape): version bumped, section written, fragments
# consumed. Nothing is tagged yet — this is the window the fix is about.
printf '[package]\nname = "crate-a"\nversion = "0.1.1"\n' >"$CRATE/Cargo.toml"
python3 - "$CRATE/CHANGELOG.md" <<'PY'
import sys
p = sys.argv[1]
s = open(p).read()
cut = """## [0.1.1] — 2026-09-01

### Fixed

- the bullet the release cut assembled

"""
s = s.replace("## [0.1.0]", cut + "## [0.1.0]")
open(p, "w").write(s)
PY
g add -A
g commit -qm "M1: cut crate-a 0.1.1 (section written, not yet tagged)"

# ---------------------------------------------------------------------------
# assert_gate: name, expected exit status, ERE the output must match.
# ---------------------------------------------------------------------------
assert_gate() {
  local name="$1" want_rc="$2" want_re="$3" out rc=0
  # Capture, then match. NOT `... | grep -q`: under `set -o pipefail` the gate's
  # own (expected) non-zero exit becomes the pipeline's status even when grep
  # matched, so every rejection assertion would read as a miss.
  out="$(cd "$REPO" && CHANGELOG_GATE_BASE=main bash "$GATE" 2>&1)" || rc=$?
  if [ "$rc" -ne "$want_rc" ]; then
    echo "FAIL: $name -> exit $rc (expected $want_rc)" >&2
    printf '%s\n' "$out" | sed 's/^/       /' >&2
    fail=1
    return
  fi
  if [ -n "$want_re" ] && ! grep -qE "$want_re" <<<"$out"; then
    echo "FAIL: $name -> exit $rc as expected, but output does not match /$want_re/" >&2
    printf '%s\n' "$out" | sed 's/^/       /' >&2
    fail=1
    return
  fi
  echo "PASS: $name -> exit $rc${want_re:+, matched /$want_re/}"
}

# ---------------------------------------------------------------------------
# assert_assembled: name, expected exit status. Runs the OTHER gate on the same
# tree — the point of #6695 is that the two verdicts agree.
# ---------------------------------------------------------------------------
assert_assembled() {
  local name="$1" want_rc="$2" version="${3:-0.1.1}" out rc=0
  out="$(cd "$REPO" && bash "$ASSEMBLED" crate-a "$version" 2>&1)" || rc=$?
  if [ "$rc" -ne "$want_rc" ]; then
    echo "FAIL: $name -> exit $rc (expected $want_rc)" >&2
    printf '%s\n' "$out" | sed 's/^/       /' >&2
    fail=1
    return
  fi
  echo "PASS: $name -> exit $rc"
}

reset_branch() {
  g checkout -q main
  g branch -q -D pr 2>/dev/null || true
  g checkout -q -b pr
}

# ---------------------------------------------------------------------------
# 1. THE #6695 DEFECT. A source fix in the release window writes its fragment
#    and folds it in with --merge, which is the ONLY way to clear the assembled
#    gate. Both gates must pass. Against the pre-fix script this case reports
#    "FAIL crate-a: crates/crate-a/src/** changed with no changelog record".
# ---------------------------------------------------------------------------
reset_branch
printf 'pub fn v() -> u32 { 2 }\n' >"$CRATE/src/lib.rs"
printf 'Fixed\n\n- a user-visible fix landing inside the release window\n' \
  >"$CRATE/changelog.d/6695-window-fix.md"
(cd "$REPO" && bash scripts/assemble-changelog.sh crate-a 0.1.1 --merge >/dev/null)
g add -A
g commit -qm "PR: src fix + fragment, folded into [0.1.1] by --merge"

# The diff shape this turns on: a CHANGELOG.md bullet and NO changelog.d path,
# because the fragment was added and consumed in the same commit. Assert it, so
# a future fixture drift cannot quietly test a different (easier) shape.
if [ -n "$(g diff --name-only main HEAD -- crates/crate-a/changelog.d/)" ]; then
  echo "FAIL: fixture drift — the branch diff still carries a changelog.d path," >&2
  echo "      so it is not the ffe03c23c shape this test exists for." >&2
  fail=1
fi

assert_gate merge-window-passes-both 0 \
  "OK   crate-a: bullet folded into the cut '## \[0\.1\.1\]' section"
assert_assembled merge-window-assembled-agrees 0

# ---------------------------------------------------------------------------
# 2. NOT A BLANK CHEQUE. Once 0.1.1 is tagged, that section is released
#    history and a bullet written into it back-dates the change.
# ---------------------------------------------------------------------------
g tag crate-a-v0.1.1
assert_gate tagged-section-rejected 1 'is already tagged'
g tag -d crate-a-v0.1.1 >/dev/null

# ---------------------------------------------------------------------------
# 3. AN UNKNOWN FACT IS NOT AN EXEMPTION. With no tags in the checkout the gate
#    cannot tell a pending cut from released history, so it refuses. HEAD is
#    still the good fold from case 1 — the missing tags are the only difference.
# ---------------------------------------------------------------------------
g tag -d crate-a-v0.1.0 >/dev/null
assert_gate no-tags-refused 1 'this checkout has no tags'
g tag crate-a-v0.1.0 "$M0"

# ---------------------------------------------------------------------------
# 4. A REWORD IS NOT A RECORD. Rewording a bullet the cut section already
#    carried puts a `+` bullet line inside that section, which is what the
#    first cut of this evidence path tested for — and it let a real src change
#    through describing nothing. A fold only ADDS.
# ---------------------------------------------------------------------------
reset_branch
printf 'pub fn v() -> u32 { 7 }\n' >"$CRATE/src/lib.rs"
python3 - "$CRATE/CHANGELOG.md" <<'PY'
import sys
p = sys.argv[1]
s = open(p).read()
s = s.replace("- the bullet the release cut assembled",
              "- the bullet the release cut assembled, reworded cosmetically")
open(p, "w").write(s)
PY
g add -A
g commit -qm "PR: src fix + a cosmetic reword of the cut section's own bullet"
assert_gate reword-only-fails 1 'was edited or removed'

# ---------------------------------------------------------------------------
# 5. THE OTHER DIRECTION. A hand-written bullet while a fragment still sits
#    unconsumed is the state the assembled gate fails on, so this gate must
#    fail it too.
# ---------------------------------------------------------------------------
reset_branch
printf 'pub fn v() -> u32 { 3 }\n' >"$CRATE/src/lib.rs"
printf 'Fixed\n\n- somebody else pending work\n' >"$CRATE/changelog.d/9000-other.md"
g add -A
g commit -qm "PR: another crate-a fragment left pending"
g checkout -q main
g merge -q --ff-only pr
reset_branch
printf 'pub fn v() -> u32 { 4 }\n' >"$CRATE/src/lib.rs"
python3 - "$CRATE/CHANGELOG.md" <<'PY'
import sys
p = sys.argv[1]
s = open(p).read()
s = s.replace("- the bullet the release cut assembled",
              "- the bullet the release cut assembled\n- a bullet typed in by hand")
open(p, "w").write(s)
PY
g add -A
g commit -qm "PR: src fix + hand-written bullet, fragment left stranded"
assert_gate stranded-fragment-fails 1 'check-changelog-assembled.sh still rejects'
assert_assembled stranded-fragment-assembled-agrees 1

# Put the fixture back on a clean cut for the remaining cases.
g checkout -q main
g rm -q "crates/crate-a/changelog.d/9000-other.md"
g commit -qm "M2: drop the stranded fragment"

# ---------------------------------------------------------------------------
# 6. THE SECTION MATTERS. A bullet under the previous, already-shipped section
#    records nothing about the cut about to be published.
# ---------------------------------------------------------------------------
reset_branch
printf 'pub fn v() -> u32 { 5 }\n' >"$CRATE/src/lib.rs"
python3 - "$CRATE/CHANGELOG.md" <<'PY'
import sys
p = sys.argv[1]
s = open(p).read()
s = s.replace("- initial release", "- initial release\n- a bullet in the wrong section")
open(p, "w").write(s)
PY
g add -A
g commit -qm "PR: src fix + bullet under the old [0.1.0] section"
assert_gate bullet-outside-cut-fails 1 'carries no bullet this branch added'

# ---------------------------------------------------------------------------
# 7. STILL A GATE. No record at all must still fail.
# ---------------------------------------------------------------------------
reset_branch
printf 'pub fn v() -> u32 { 6 }\n' >"$CRATE/src/lib.rs"
g add -A
g commit -qm "PR: src fix with no changelog record"
assert_gate no-record-still-fails 1 \
  'FAIL crate-a: crates/crate-a/src/\*\* changed with no changelog record'

# ---------------------------------------------------------------------------
# 8. #13183 BACKPORT. A release branch cut from the old tag opens its own
#    `## [0.1.2]` section, absent at the merge base. It passes only when every
#    bullet came from a fragment committed and consumed on the branch.
# ---------------------------------------------------------------------------
replace_in() {
  python3 -c 'import sys
p, old, new = sys.argv[1:4]
s = open(p).read()
assert old in s, "fixture drift: %r not in %s" % (old, p)
open(p, "w").write(s.replace(old, new))' "$@"
}

# The good shape: a src fix commit carrying its fragment, then a release commit
# that bumps the version and assembles (consumes) it into a fresh section.
backport_branch() {
  g checkout -q main
  g branch -q -D bp 2>/dev/null || true
  g checkout -q -b bp "$M0"
  printf 'pub fn v() -> u32 { 12 }\n' >"$CRATE/src/lib.rs"
  printf 'Fixed\n\n- a fix backported onto the 0.1 line\n' \
    >"$CRATE/changelog.d/13183-backport-fix.md"
  g add -A
  g commit -qm "BP: src fix + fragment"
  printf '[package]\nname = "crate-a"\nversion = "0.1.2"\n' >"$CRATE/Cargo.toml"
  (cd "$REPO" && bash scripts/assemble-changelog.sh crate-a 0.1.2 >/dev/null 2>&1)
  g add -A
  g commit -qm "BP: release 0.1.2 (fragment consumed into a new section)"
}

backport_branch
assert_gate backport-section-passes 0 \
  "OK   crate-a: bullet folded into the cut '## \[0\.1\.2\]' section"
assert_assembled backport-assembled-agrees 0 0.1.2

# Shallow: mark the root commit as a shallow boundary. The merge base still
# resolves, so the refusal comes from the fragment-history read, not earlier.
printf '%s\n' "$M0" >"$REPO/.git/shallow"
assert_gate backport-shallow-refused 1 'cannot be read in full'
rm -f "$REPO/.git/shallow"

g tag crate-a-v0.1.2
assert_gate backport-tagged-fails 1 'is already tagged'
g tag -d crate-a-v0.1.2 >/dev/null

replace_in "$CRATE/CHANGELOG.md" "- a fix backported onto the 0.1 line" \
  "- a fix backported onto the 0.1 line, reworded by hand"
g commit -qam "BP: hand-edit the assembled bullet"
assert_gate backport-reworded-fails 1 'carries a line no fragment consumed'

backport_branch
replace_in "$CRATE/CHANGELOG.md" "- a fix backported onto the 0.1 line" \
  "- a fix backported onto the 0.1 line
- a bullet typed in by hand"
g commit -qam "BP: add a hand-written bullet beside the assembled one"
assert_gate backport-mixed-fails 1 'held: - a bullet typed in by hand'

# A hand-written line beside the assembled bullet fails whatever its list
# marker, and so does bare prose: every non-heading line must be proven.
for row in 'star|* a star item typed in by hand' \
  'plus|+ a plus item typed in by hand' \
  'numbered|1. a numbered item typed in by hand' \
  'prose|a prose line typed in by hand'; do
  backport_branch
  replace_in "$CRATE/CHANGELOG.md" "- a fix backported onto the 0.1 line" \
    "- a fix backported onto the 0.1 line
${row#*|}"
  g commit -qam "BP: hand-written ${row%%|*} line beside the assembled bullet"
  assert_gate "backport-${row%%|*}-line-fails" 1 "held: .*a ${row%%|*} "
done

# A PR run checks out GitHub's merge commit: first parent main, second parent
# the branch, tree the branch's. A path-limited log simplifies that merge to its
# TREESAME main side unless it runs with --full-history.
backport_branch
PR_MERGE="$(g commit-tree "bp^{tree}" -p main -p bp -m "Merge bp into main")"
g checkout -q --detach "$PR_MERGE"
assert_gate backport-merge-head-passes 0 \
  "OK   crate-a: bullet folded into the cut '## \[0\.1\.2\]' section"
g checkout -q bp

g checkout -q main
g branch -q -D bp
g checkout -q -b bp "$M0"
printf 'pub fn v() -> u32 { 13 }\n' >"$CRATE/src/lib.rs"
printf '[package]\nname = "crate-a"\nversion = "0.1.2"\n' >"$CRATE/Cargo.toml"
replace_in "$CRATE/CHANGELOG.md" "## [0.1.0]" "## [0.1.2] — 2026-12-16

### Fixed

- a section written by hand with no fragment

## [0.1.0]"
g add -A
g commit -qm "BP: src fix + hand-written new section, no fragment"
assert_gate backport-no-fragment-fails 1 'no crates/crate-a/changelog.d/\*\.md fragment was committed'

# #14531: put the match early, with more than a pipe buffer left for git
# diff to write. A grep that exits on the match can make git die of SIGPIPE.
reset_branch
printf 'pub fn v() -> u32 { 14 }\n' >"$CRATE/src/lib.rs"
{
  printf 'Fixed\n\n- a fix with a long explanation\n'
  awk 'BEGIN { for (i = 1; i <= 10000; i++) print "  More detail about the release window fix", i }'
} >"$CRATE/changelog.d/14531-large.md"
(cd "$REPO" && bash scripts/assemble-changelog.sh crate-a 0.1.1 --merge >/dev/null)
g add -A
g commit -qm "PR: fold a long entry into the open release"
hits=0
for ((i = 0; i < 50; i++)); do
  if out="$(cd "$REPO" && CHANGELOG_GATE_BASE=main bash "$GATE" 2>&1)" &&
    [[ "$out" == *"OK   crate-a: bullet folded into the cut"* ]]; then
    hits=$((hits + 1))
  fi
done
if [[ "$hits" -eq 50 ]]; then
  echo "PASS: large-diff-entry -> $hits/50"
else
  echo "FAIL: large-diff-entry -> $hits/50 (expected 50/50)" >&2
  fail=1
fi

# #14531: the release branch consumes both main's pending notes and its own.
g checkout -q main
printf 'Added\n\n- a feature from main\n  with a continuation\n' >"$CRATE/changelog.d/100-feature.md"
printf 'Fixed\n\n- a fix from main\n' >"$CRATE/changelog.d/101-fix.md"
g add -A
g commit -qm "main: two pending notes"

cut_release() {
  replace_in "$CRATE/Cargo.toml" '0.1.1' '0.1.2'
  (cd "$REPO" && bash scripts/assemble-changelog.sh crate-a 0.1.2 >/dev/null)
  g add -A
  g commit -qm "Release 0.1.2"
}

reset_branch
printf 'pub fn v() -> u32 { 15 }\n' >"$CRATE/src/lib.rs"
printf 'Fixed\n\n- a fix on the release branch\n' >"$CRATE/changelog.d/14531-fix.md"
g add -A
g commit -qm "PR: source fix with its own note"
cut_release
assert_gate release-main-and-branch-notes-pass 0 "bullet folded into the cut '## \[0\.1\.2\]' section"

replace_in "$CRATE/CHANGELOG.md" "- a feature from main" "- an invented entry
- a feature from main"
g commit -qam "PR: insert a line no note held"
assert_gate release-unproven-line-fails 1 'held: - an invented entry'

# Deleting a branch note is insufficient if its bullet never reaches the cut.
g checkout -q HEAD^ -- crates/crate-a/CHANGELOG.md
replace_in "$CRATE/CHANGELOG.md" "- a fix on the release branch" ""
g commit -qam "PR: leave only main's bullets in the release"
assert_gate release-branch-bullet-missing-fails 1 'FAIL crate-a: .* changed with no changelog record'

reset_branch
printf 'pub fn v() -> u32 { 16 }\n' >"$CRATE/src/lib.rs"
cut_release
assert_gate release-main-notes-only-fails 1 'FAIL crate-a: .* changed with no changelog record'

# #14531: about 32 KB of consumed notes. Run the gate with the shell that runs
# this test, and let SIGALRM end a stalled one, so a regression fails here.
reset_branch
printf 'pub fn v() -> u32 { 17 }\n' >"$CRATE/src/lib.rs"
awk 'BEGIN {
  print "Fixed\n"
  for (i = 1; i <= 32; i++) {
    printf "- long note %d", i
    for (j = 1; j <= 200; j++) printf " word"
    print ""
  }
}' >"$CRATE/changelog.d/14531-long.md"
g add -A
g commit -qm "PR: source fix with 32 KB of notes"
cut_release
rc=0
out="$(cd "$REPO" && CHANGELOG_GATE_BASE=main \
  perl -e 'alarm 30; exec @ARGV or die "exec: $!"' "$BASH" "$GATE" 2>&1)" || rc=$?
if [[ "$rc" -eq 0 && "$out" == *"OK   crate-a: bullet folded into the cut"* ]]; then
  echo "PASS: release-long-notes-finish -> exit 0 within 30 s (bash $BASH_VERSION)"
else
  echo "FAIL: release-long-notes-finish -> exit $rc (142 = stopped after 30 s)" >&2
  printf '%s\n' "$out" | sed 's/^/       /' >&2
  fail=1
fi

# A consumed note with a category and no body is an empty record.
g checkout -q main
g branch -q -D bp
g checkout -q -b bp "$M0"
printf 'pub fn v() -> u32 { 18 }\n' >"$CRATE/src/lib.rs"
printf 'Fixed\n\n  \n\t\n' >"$CRATE/changelog.d/14531-empty.md"
g add -A
g commit -qm "BP: src fix + a note with no body"
g rm -q crates/crate-a/changelog.d/14531-empty.md
replace_in "$CRATE/Cargo.toml" '0.1.0' '0.1.2'
replace_in "$CRATE/CHANGELOG.md" "## [0.1.0]" "## [0.1.2] — 2026-12-27

### Fixed

- a bullet the empty note never held

## [0.1.0]"
g add -A
g commit -qm "BP: consume the empty note"
assert_gate release-empty-note-fails 1 'no crates/crate-a/changelog.d/\*\.md fragment was committed'

echo
if [ "$fail" -ne 0 ]; then
  echo "check_changelog_release_window_selftest: FAILED — the two changelog gates" >&2
  echo "  do not agree on a same-commit --merge assembly (issue #6695)." >&2
  exit 1
fi
echo "check_changelog_release_window_selftest: all release-window cases passed."
